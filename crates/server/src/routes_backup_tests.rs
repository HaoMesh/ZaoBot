use super::*;
use crate::build_router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use serde_json::Value;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use tower::ServiceExt;
use zaobot_core::Db;

const PASSWORD: &str = "Admin-12345";
const PASSPHRASE: &str = "correct horse battery staple";

struct Fixture {
    app: axum::Router,
    st: AppState,
    cookie: String,
    data: PathBuf,
}

async fn fixture(name: &str) -> Fixture {
    let cfg = zaobot_core::config::test_config(name);
    cfg.ensure_dirs().unwrap();
    let db = Db::open(&cfg.db_path()).unwrap();
    db.create_user(
        "admin",
        &zaobot_core::auth::hash_password(PASSWORD).unwrap(),
        false,
    )
    .unwrap();
    let data = cfg.data_dir.clone();
    let st = AppState::new(cfg, db).unwrap();
    let app = build_router(st.clone());
    let cookie = login(&app).await;
    Fixture {
        app,
        st,
        cookie,
        data,
    }
}

async fn login(app: &axum::Router) -> String {
    let body = json!({ "username": "admin", "password": PASSWORD });
    let req = Request::builder()
        .method("POST")
        .uri("/api/auth/login")
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    resp.headers()
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string()
}

async fn call(
    app: &axum::Router,
    method: &str,
    uri: &str,
    cookie: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("cookie", cookie);
    let body = match body {
        Some(value) => {
            builder = builder.header("content-type", "application/json");
            Body::from(value.to_string())
        }
        None => Body::empty(),
    };
    let resp = app
        .clone()
        .oneshot(builder.body(body).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    };
    (status, value)
}

async fn call_bytes(app: &axum::Router, uri: &str, cookie: &str) -> (StatusCode, Vec<u8>) {
    let req = Request::builder()
        .method("GET")
        .uri(uri)
        .header("cookie", cookie)
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 32 * 1024 * 1024)
        .await
        .unwrap()
        .to_vec();
    (status, bytes)
}

fn backup_files(f: &Fixture) -> Vec<String> {
    let dir = ensure_backup_dir(&f.data).unwrap();
    let mut files: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .flatten()
        .filter_map(|e| e.file_name().to_str().map(str::to_string))
        .filter(|n| n.starts_with(FILE_PREFIX) && n.ends_with(FILE_SUFFIX))
        .collect();
    files.sort();
    files
}

fn cleanup(f: &Fixture) {
    if let Ok(dir) = ensure_backup_dir(&f.data) {
        let _ = fs::remove_dir_all(dir);
    }
    let _ = fs::remove_dir_all(&f.data);
}

async fn create(f: &Fixture, password: &str, passphrase: &str) -> (StatusCode, Value) {
    call(
        &f.app,
        "POST",
        "/api/backups",
        &f.cookie,
        Some(json!({ "password": password, "passphrase": passphrase })),
    )
    .await
}

#[tokio::test]
async fn create_list_verify_download_delete_round_trip() {
    let f = fixture("routes-backup-roundtrip").await;
    let before = backup_files(&f);
    assert!(before.is_empty());

    let (status, body) = create(&f, PASSWORD, PASSPHRASE).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let file = body["file"].as_str().unwrap().to_string();
    assert!(file.starts_with(FILE_PREFIX) && file.ends_with(FILE_SUFFIX));
    assert_eq!(body["encrypted"], true);
    assert!(body["total_files"].as_u64().unwrap() >= 2);
    let dir = ensure_backup_dir(&f.data).unwrap();
    let path = dir.join(&file);
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(fs::read(&path).unwrap().starts_with(b"ZAOBOT01"));

    let (status, listed) = call(&f.app, "GET", "/api/backups", &f.cookie, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listed["dir"].as_str(), Some(dir.to_string_lossy().as_ref()));
    assert_eq!(listed["items"].as_array().unwrap().len(), 1);
    assert_eq!(listed["items"][0]["file"], file);

    let (status, inspected) = call(
        &f.app,
        "POST",
        &format!("/api/backups/{file}/verify"),
        &f.cookie,
        Some(json!({ "password": PASSWORD, "passphrase": PASSPHRASE })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{inspected}");
    assert_eq!(inspected["schema_version"], body["schema_version"]);
    assert_eq!(inspected["total_files"], body["total_files"]);
    assert_eq!(inspected["encrypted"], true);
    assert!(
        inspected["counts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["name"] == "zaobot.db")
    );

    let (status, ticket_body) = call(
        &f.app,
        "POST",
        &format!("/api/backups/{file}/download"),
        &f.cookie,
        Some(json!({ "password": PASSWORD })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{ticket_body}");
    let url = ticket_body["url"].as_str().unwrap().to_string();
    let (status, bytes) = call_bytes(&f.app, &url, &f.cookie).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, fs::read(&path).unwrap());

    /* 下载票据一次性：同一个 URL 第二次必须失败。 */
    let (status, _) = call_bytes(&f.app, &url, &f.cookie).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, deleted) = call(
        &f.app,
        "DELETE",
        &format!("/api/backups/{file}"),
        &f.cookie,
        Some(json!({ "password": PASSWORD, "confirm": file })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{deleted}");
    assert!(!path.exists());
    assert!(backup_files(&f).is_empty());
    cleanup(&f);
}

#[tokio::test]
async fn create_requires_current_password_and_verify_rejects_wrong_passphrase() {
    let f = fixture("routes-backup-reauth").await;

    let (status, body) = create(&f, "", PASSPHRASE).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["code"], "reauth_required");
    assert!(backup_files(&f).is_empty());

    let (status, body) = create(&f, "wrong-password", PASSPHRASE).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["code"], "reauth_failed");
    assert!(backup_files(&f).is_empty());

    let (status, body) = create(&f, PASSWORD, "short").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        body["error"].as_str().unwrap().contains("口令太短"),
        "{body}"
    );
    assert!(backup_files(&f).is_empty());

    let (_, created) = create(&f, PASSWORD, PASSPHRASE).await;
    let file = created["file"].as_str().unwrap();

    // 校验会解密并解包，与创建一样必须先过当前密码。
    let (status, body) = call(
        &f.app,
        "POST",
        &format!("/api/backups/{file}/verify"),
        &f.cookie,
        Some(json!({ "passphrase": PASSPHRASE })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["code"], "reauth_required", "{body}");

    let (status, body) = call(
        &f.app,
        "POST",
        &format!("/api/backups/{file}/verify"),
        &f.cookie,
        Some(json!({ "password": "wrong-password", "passphrase": PASSPHRASE })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["code"], "reauth_failed", "{body}");

    let (status, body) = call(
        &f.app,
        "POST",
        &format!("/api/backups/{file}/verify"),
        &f.cookie,
        Some(json!({ "password": PASSWORD, "passphrase": "totally-wrong-passphrase" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body["error"].as_str().unwrap().contains("校验失败"),
        "{body}"
    );
    assert!(ensure_backup_dir(&f.data).unwrap().join(file).exists());

    cleanup(&f);
}

#[tokio::test]
async fn verify_rejects_empty_passphrase_for_encrypted_archive() {
    let f = fixture("routes-backup-verify-empty-pass").await;

    // 加密归档要求口令 ≥8 字节：空口令在探测到 ZAOBOTENC 后直接 400。
    let (_, created) = create(&f, PASSWORD, PASSPHRASE).await;
    let encrypted = created["file"].as_str().unwrap();
    let (status, body) = call(
        &f.app,
        "POST",
        &format!("/api/backups/{encrypted}/verify"),
        &f.cookie,
        Some(json!({ "password": PASSWORD, "passphrase": "" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body["error"].as_str().unwrap().contains("口令"), "{body}");

    cleanup(&f);
}

#[tokio::test]
async fn list_ignores_unrelated_files_symlinks_and_invalid_names() {
    let f = fixture("routes-backup-list").await;
    let dir = ensure_backup_dir(&f.data).unwrap();
    fs::write(dir.join("notes.txt"), b"no").unwrap();
    fs::write(dir.join("zaobot-backup-fake.txt"), b"no").unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(
            dir.join("notes.txt"),
            dir.join("zaobot-backup-link.zaobotbackup"),
        )
        .unwrap();
    }

    let (status, listed) = call(&f.app, "GET", "/api/backups", &f.cookie, None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(listed["items"].as_array().unwrap().is_empty(), "{listed}");
    assert_eq!(listed["truncated"], false);

    let (status, _) = call(
        &f.app,
        "DELETE",
        "/api/backups/notes.txt",
        &f.cookie,
        Some(json!({ "password": PASSWORD, "confirm": "notes.txt" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(dir.join("notes.txt").exists());
    cleanup(&f);
}

#[tokio::test]
// 这里故意在 await 前后一直持有 `backup_gate`，模拟「已有备份任务在跑」的并发状态；
// 锁只在测试线程内使用，被调用的 create 在抢锁前就返回 429，不会真的去等这把锁。
#[allow(clippy::await_holding_lock)]
async fn delete_requires_matching_confirm_and_download_requires_ticket() {
    let f = fixture("routes-backup-delete").await;
    let (_, created) = create(&f, PASSWORD, PASSPHRASE).await;
    let file = created["file"].as_str().unwrap().to_string();

    let (status, body) = call(
        &f.app,
        "DELETE",
        &format!("/api/backups/{file}"),
        &f.cookie,
        Some(json!({ "password": PASSWORD, "confirm": "other.zaobotbackup" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"].as_str().unwrap().contains("不一致"));
    assert!(ensure_backup_dir(&f.data).unwrap().join(&file).exists());

    let (status, _) = call_bytes(&f.app, &format!("/api/backups/{file}/download"), &f.cookie).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, body) = call(
        &f.app,
        "POST",
        &format!("/api/backups/{file}/download"),
        &f.cookie,
        Some(json!({ "password": "" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["code"], "reauth_required");

    /* 并发闸：已有备份任务时不再启动第二个。 */
    let guard = f.st.backup_gate.lock().unwrap();
    let (status, body) = create(&f, PASSWORD, PASSPHRASE).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
    assert!(
        body["error"].as_str().unwrap().contains("已有备份"),
        "{body}"
    );
    drop(guard);

    cleanup(&f);
}
