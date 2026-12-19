//! ZAO-03B restart recovery over a real subprocess server.
//!
//! The parent seeds a temporary database with one queued and one running v1
//! run plus a leftover old-Web active lock, then starts this test binary as a
//! child server. The child uses the production startup order:
//! `Db::open -> recover_orphan_runs -> recover_orphan_client_runs ->
//! AppState::new -> build_router -> bind/listen`. The parent verifies through
//! HTTP that the runs are terminal, then kills the child and confirms the
//! persistent locks are gone. Recovery never resumes model/tool work.

use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, BufReader};
use zaobot_core::db::{ClientActiveOutcome, NewClientDeviceToken, NewClientRunRequest};
use zaobot_server::device_auth as da;

const CHILD_ENV: &str = "ZAOBOT_TEST_CLIENT_RESTART_DATA_DIR";
const CHILD_CLIENT_VERSION: &str = "1.0.0";

fn child_config(data_dir: PathBuf) -> zaobot_core::Config {
    let mut cfg = zaobot_core::config::test_config("client-restart-child");
    cfg.data_dir = data_dir;
    cfg.port = 0;
    cfg.bind = "127.0.0.1".into();
    cfg
}

fn install_for(tag: &str) -> String {
    let hash = zaobot_core::auth::hash_token(tag);
    format!("00000000-0000-4000-8000-{}", &hash[..12])
}

fn seed_device(db: &zaobot_core::Db, uid: i64, tag: &str) -> String {
    let pairing_id = format!("pair_{tag}");
    let code = format!("code-{tag}");
    let secret = "claim-secret-value";
    let base = zaobot_playbook::time::now_secs();
    let install = install_for(tag);
    db.create_client_pairing(
        &pairing_id,
        uid,
        "Mac",
        &zaobot_core::auth::hash_token(&code),
        base,
        base + 600,
    )
    .unwrap();
    assert!(matches!(
        db.claim_client_pairing(
            &pairing_id,
            &zaobot_core::auth::hash_token(&code),
            base + 1,
            "127.0.0.1",
            &format!("dev_{tag}"),
            &zaobot_core::auth::hash_token(secret),
            &install,
            &[7u8; 32],
            "Mac",
            "desktop",
            "1.0.0",
            "sha256:test",
        )
        .unwrap(),
        zaobot_core::db::ClientPairingClaimOutcome::Claimed(_)
    ));
    db.approve_client_pairing(uid, &pairing_id, base + 2, "challenge-1", base + 302)
        .unwrap();
    let (access, access_hash) = da::generate_device_token(da::ACCESS_TOKEN_PREFIX);
    let (_refresh, refresh_hash) = da::generate_device_token(da::REFRESH_TOKEN_PREFIX);
    let access_row = NewClientDeviceToken {
        id: da::token_id(),
        token_hash: access_hash,
        kind: "access".into(),
        scopes_json: "[\"bot.chat\"]".into(),
        issued_at: base + 3,
        expires_at: base + 3 + da::ACCESS_TTL_SECS,
    };
    let refresh_row = NewClientDeviceToken {
        id: da::token_id(),
        token_hash: refresh_hash,
        kind: "refresh".into(),
        scopes_json: "[\"bot.chat\"]".into(),
        issued_at: base + 3,
        expires_at: base + 3 + da::REFRESH_TTL_SECS,
    };
    db.exchange_client_pairing(
        &pairing_id,
        &zaobot_core::auth::hash_token(secret),
        "challenge-1",
        base + 3,
        "127.0.0.1",
        &da::family_id(),
        &access_row,
        &refresh_row,
        |_, _| true,
    )
    .unwrap();
    access
}

mod client_restart {
    use super::*;

    /// Child server. Without the env var this is a no-op so normal test runs do
    /// not recurse.
    #[tokio::test]
    async fn child_server() {
        let Ok(data_dir) = std::env::var(CHILD_ENV) else {
            return;
        };
        let cfg = child_config(PathBuf::from(data_dir));
        cfg.ensure_dirs().unwrap();
        let db = zaobot_core::Db::open(&cfg.db_path()).unwrap();
        // Production startup order.
        db.recover_orphan_runs().unwrap();
        db.recover_orphan_client_runs().unwrap();
        let state = zaobot_server::state::AppState::new(cfg, db).unwrap();
        let app = zaobot_server::build_router(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        println!("READY {addr}");
        use std::io::Write;
        std::io::stdout().flush().unwrap();
        axum::serve(listener, app).await.unwrap();
    }

    #[tokio::test]
    async fn client_restart_recovers_orphan_runs_without_resuming() {
        let data_dir = std::env::temp_dir().join(format!(
            "zaobot-client-restart-{}-{}",
            std::process::id(),
            zaobot_core::auth::generate_token()
        ));
        let cfg = child_config(data_dir.clone());
        cfg.ensure_dirs().unwrap();

        let (access, queued_run, running_run, queued_session, running_session) = {
            let db = zaobot_core::Db::open(&cfg.db_path()).unwrap();
            let uid = db
                .create_user(
                    "admin",
                    &zaobot_core::auth::hash_password("Admin-12345").unwrap(),
                    false,
                )
                .unwrap();
            let bot = db.ensure_default_bot(uid).unwrap();
            let access = seed_device(&db, uid, "restart");

            let queued_session = db
                .create_agent_session_for_bot(uid, "排队", None, &bot.id)
                .unwrap();
            let queued_req = NewClientRunRequest {
                user_id: uid,
                bot_id: &bot.id,
                session_id: Some(&queued_session.id),
                title: None,
                content: "排队消息",
                client_message_id: "cm_restart_q",
                permission: "read",
                idempotency_key: "restart-key-q",
                request_fingerprint: "fp-restart-q",
                device_id: None,
                attachments: &[],
                now: 1_000,
            };
            let zaobot_core::db::ClientSendOutcome::Created {
                run: queued_run, ..
            } = db.send_client_message_run(&queued_req).unwrap()
            else {
                panic!("queued run not created");
            };

            let running_session = db
                .create_agent_session_for_bot(uid, "运行中", None, &bot.id)
                .unwrap();
            let running_req = NewClientRunRequest {
                user_id: uid,
                bot_id: &bot.id,
                session_id: Some(&running_session.id),
                title: None,
                content: "运行消息",
                client_message_id: "cm_restart_r",
                permission: "read",
                idempotency_key: "restart-key-r",
                request_fingerprint: "fp-restart-r",
                device_id: None,
                attachments: &[],
                now: 1_001,
            };
            let zaobot_core::db::ClientSendOutcome::Created {
                run: running_run, ..
            } = db.send_client_message_run(&running_req).unwrap()
            else {
                panic!("running send failed");
            };
            db.mark_client_run_started(&running_run.id).unwrap();

            // A leftover old-Web lock must also be cleared by startup.
            let web_session = db
                .create_agent_session_for_bot(uid, "Web 锁", None, &bot.id)
                .unwrap();
            assert!(matches!(
                db.acquire_web_client_session_active(
                    &web_session.id,
                    uid,
                    &bot.id,
                    "web:c_restart",
                    1_002
                )
                .unwrap(),
                ClientActiveOutcome::Acquired
            ));
            (
                access,
                queued_run.id,
                running_run.id,
                queued_session.id,
                running_session.id,
            )
        };

        let exe = std::env::current_exe().unwrap();
        let mut child = tokio::process::Command::new(exe)
            .args(["--exact", "client_restart::child_server", "--nocapture"])
            .env(CHILD_ENV, data_dir.to_string_lossy().to_string())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();

        let stdout = child.stdout.take().unwrap();
        let mut lines = BufReader::new(stdout).lines();
        let ready = tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                match lines.next_line().await {
                    Ok(Some(line)) if line.starts_with("READY ") => {
                        return Ok(line["READY ".len()..].to_string());
                    }
                    Ok(Some(_)) => continue,
                    Ok(None) => return Err("child stdout closed before READY".to_string()),
                    Err(e) => return Err(format!("child stdout error: {e}")),
                }
            }
        })
        .await;
        let addr = match ready {
            Ok(Ok(addr)) => addr,
            other => {
                let _ = child.kill().await;
                panic!("child server did not become ready: {other:?}");
            }
        };

        let base = format!("http://{addr}");
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap();
        let auth = format!("Bearer {access}");

        let resp = client
            .get(format!("{base}/api/v1/runs/{queued_run}"))
            .header("authorization", &auth)
            .header("x-zao-client-version", CHILD_CLIENT_VERSION)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), reqwest::StatusCode::OK);
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["item"]["status"], "cancelled", "{body}");
        assert!(body["item"]["finished_at"].is_number(), "{body}");

        let resp = client
            .get(format!("{base}/api/v1/runs/{running_run}"))
            .header("authorization", &auth)
            .header("x-zao-client-version", CHILD_CLIENT_VERSION)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), reqwest::StatusCode::OK);
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["item"]["status"], "interrupted", "{body}");

        let resp = client
            .get(format!(
                "{base}/api/v1/runs/{running_run}/events?after=0&limit=500"
            ))
            .header("authorization", &auth)
            .header("x-zao-client-version", CHILD_CLIENT_VERSION)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), reqwest::StatusCode::OK);
        let body: serde_json::Value = resp.json().await.unwrap();
        let items = body["items"].as_array().unwrap();
        assert_eq!(
            items.last().unwrap()["type"],
            "run.interrupted",
            "重启恢复必须补终态事件"
        );

        let _ = child.kill().await;
        let _ = child.wait().await;

        // No leftover active locks, no resumed work; sessions and terminal runs
        // remain readable.
        let db = zaobot_core::Db::open(&cfg.db_path()).unwrap();
        let active: i64 = db
            .conn()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM client_session_active", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(active, 0, "重启后不得残留会话准入锁");
        assert!(
            db.client_session_active_run_id(&queued_session)
                .unwrap()
                .is_none()
        );
        assert!(
            db.client_session_active_run_id(&running_session)
                .unwrap()
                .is_none()
        );
        assert!(db.get_client_run_any(&queued_run).unwrap().is_some());
        assert!(db.get_client_run_any(&running_run).unwrap().is_some());

        let _ = std::fs::remove_dir_all(&data_dir);
    }
}
