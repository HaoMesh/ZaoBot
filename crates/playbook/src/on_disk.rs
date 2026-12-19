//! compose 内容在**磁盘上**的复检（C2c）。
//!
//! C2b 的 `compose_check` 只覆盖 `compose_apply` 刚收到的新内容；文件页仍可
//! 先把恶意 compose 写到 `<data_dir>/compose/<project>/compose.yaml`（或应用
//! 实例的 `apps/<instance>/compose.yaml`），再调用 `compose_up` / `compose_pull`
//! / `app_start` 启动。这里在执行 docker 之前把盘上的内容按同一套 A 规则
//! 重新读一遍。
//!
//! 边界与 `engine::validate_compose_args` 互补：那边管「路径在不在面板的根里」，
//! 这里管「根里的内容能不能交给 docker」。读取先过类型/大小/符号链接检查，
//! 再做 UTF-8 与控制键检查，最后交给
//! [`zaobot_appstore::safety::check_untrusted_compose`]。
//!
//! **错误里不出现 compose / .env 内容或值。** 只报第一处规则名、路径与修复
//! 提示；调用方把整段错误写进报告、审计和 UI。

use std::path::{Component, Path, PathBuf};
use zaobot_appstore::safety::{check_env_control_keys, check_untrusted_compose};

/// compose 与 `.env` 的读取上限（与 compose_apply 的参数上限一致）。
const MAX_BYTES: u64 = 256 * 1024;

/// 统一错误前缀。前端的修复提示与 server 的 `compose_check_rejected` 审计
/// 都按它识别；改动会同时影响三处，不要只改一处。
pub const REJECT_PREFIX: &str = "compose 内容复检未通过";

const COMPOSE_FIX: &str = "或用 compose_apply 重新部署";
const APP_FIX: &str = "或用 app_deploy mode=redeploy 重新部署";

fn reject(detail: &str, file: &Path, fix: &str) -> String {
    format!(
        "{REJECT_PREFIX}：{detail}。请修改 {}（或 .env）后重试，{fix}；本次未执行 docker。",
        file.display()
    )
}

/// 宿主项目的拒绝文案：面板不改写外部文件，不能提示「用 compose_apply 重新部署」
/// （那会新建一个面板项目，而不是修好原项目）。
fn reject_host(detail: &str, file: &Path) -> String {
    format!(
        "{REJECT_PREFIX}：{detail}。请修改宿主项目的 {}（或 .env）后重试；\
         面板只原地启停/拉取，不会移动或改写这些文件；本次未执行 docker。",
        file.display()
    )
}

/// 组件目录里必须只有一段名字：空、`.`、`..` 与带分隔符的都不接受。
///
/// engine 侧已经过 `ProjectName` / 实例名校验；这里是独立复检——on_disk 的
/// 信任不该依赖调用方做过什么。
fn single_component(raw: &str) -> Option<&str> {
    let raw = raw.trim();
    let mut components = Path::new(raw).components();
    match (components.next(), components.next()) {
        (Some(Component::Normal(name)), None) => name.to_str().filter(|s| !s.is_empty()),
        _ => None,
    }
}

/// 读前检查：普通文件、非软链、≤256 KB。不存在返回 `false`。
///
/// 这一步不读内容；canonicalize 的根信任在它之后、读取之前完成，避免
/// 「先把任意文件读进内存，再做包含关系判断」。
fn regular_file_check(path: &Path, what: &str) -> Result<bool, String> {
    let meta = match std::fs::symlink_metadata(path) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(format!("{what} 无法读取（{err}）")),
        Ok(meta) => meta,
    };
    if meta.file_type().is_symlink() {
        return Err(format!("{what} 是软链；面板只读取普通文件"));
    }
    if !meta.is_file() {
        return Err(format!("{what} 不是普通文件"));
    }
    if meta.len() > MAX_BYTES {
        return Err(format!("{what} 超过 256 KB"));
    }
    Ok(true)
}

fn read_utf8_text(path: &Path, what: &str) -> Result<String, String> {
    let bytes = std::fs::read(path).map_err(|err| format!("{what} 无法读取（{err}）"))?;
    String::from_utf8(bytes).map_err(|_| format!("{what} 不是 UTF-8 文本"))
}

fn canonical_dir(path: &Path, what: &str, file: &Path, fix: &str) -> Result<PathBuf, String> {
    std::fs::canonicalize(path).map_err(|err| {
        reject(
            &format!("{what} 不可用：{}（{err}）", path.display()),
            file,
            fix,
        )
    })
}

/// 复检一个 `compose_up` / `compose_pull` 要用的项目文件。
///
/// `root` 是 engine 注入的 compose 根；`project` 必须与文件所在目录同名。
/// `dry` 且文件尚不存在时返回 `Ok`（预演允许文件由前序步骤创建，engine 在
/// 前序写入命中时直接跳过本函数）；真跑与文件已存在时必须通过。
pub fn check_compose_on_disk(
    root: &str,
    project: &str,
    file: &str,
    dry: bool,
) -> Result<(), String> {
    let file_p = Path::new(file);
    let file_what = format!("compose 文件 {}", file_p.display());
    if !regular_file_check(file_p, &file_what)? {
        if dry {
            return Ok(());
        }
        // 「文件不存在」不是内容问题：不用复检前缀，也就不会进
        // `compose_check_rejected` 审计（实例没装/文件被删是另一种故障）。
        return Err(format!(
            "compose 文件不存在：{}（真跑要求文件已存在，由前一步 file_write 写入）",
            file_p.display()
        ));
    }

    let root_c = canonical_dir(Path::new(root), "compose 根", file_p, COMPOSE_FIX)?;
    let Some(project) = single_component(project) else {
        return Err(reject(
            "project 名不合法（不能为空、`.`/`..` 或带路径分隔符）",
            file_p,
            COMPOSE_FIX,
        ));
    };
    let project_dir = root_c.join(project);

    let file_c = std::fs::canonicalize(file_p).map_err(|err| {
        reject(
            &format!("compose 文件无法解析：{file}（{err}）"),
            file_p,
            COMPOSE_FIX,
        )
    })?;
    if file_c.parent() != Some(project_dir.as_path()) {
        return Err(reject(
            &format!(
                "compose 文件 canonicalize 后不在 {}/ 之下（软链逃逸？）",
                project_dir.display()
            ),
            file_p,
            COMPOSE_FIX,
        ));
    }

    let compose = read_utf8_text(file_p, &file_what)?;
    let env_path = project_dir.join(".env");
    let env_what = format!("项目 .env {}", env_path.display());
    let env = if regular_file_check(&env_path, &env_what)? {
        read_utf8_text(&env_path, &env_what)?
    } else {
        String::new()
    };
    check_env_control_keys(&env, "项目 .env").map_err(|e| reject(&e, file_p, COMPOSE_FIX))?;

    check_untrusted_compose(&compose, &project_dir, "", &[])
        .map_err(|e| reject(&e, file_p, COMPOSE_FIX))?;
    Ok(())
}

/// 复检一个宿主（非面板管理）Compose 项目的配置文件。
///
/// `allow_host` 模式下引擎已经校验过「绝对路径、已存在、父目录名 == project」；
/// 这里独立再查一遍，并沿用面板项目的同一套内容规则（`.env` 控制键 +
/// [`check_untrusted_compose`]）。没有 compose 根边界是刻意的：宿主项目本来
/// 就放在面板目录之外，但**内容规则不因 allow_host 放宽**。
pub fn check_host_compose_on_disk(project: &str, file: &str, dry: bool) -> Result<(), String> {
    let file_p = Path::new(file);
    let file_what = format!("宿主 compose 文件 {}", file_p.display());
    if !regular_file_check(file_p, &file_what)? {
        if dry {
            return Ok(());
        }
        // 与面板项目一致：「不存在」不是内容问题，不带 REJECT_PREFIX。
        return Err(format!(
            "宿主 compose 文件不存在：{}（宿主模式要求文件已存在，面板不会创建或移动它）",
            file_p.display()
        ));
    }

    let Some(project) = single_component(project) else {
        return Err(reject_host(
            "project 名不合法（不能为空、`.`/`..` 或带路径分隔符）",
            file_p,
        ));
    };
    let project_dir = file_p.parent().unwrap_or_else(|| Path::new("."));
    let parent = project_dir
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    if parent != project {
        return Err(reject_host(
            &format!("宿主 compose 文件的父目录名 `{parent}` 与 project `{project}` 不一致"),
            file_p,
        ));
    }
    // 与 engine 一致：父目录名必须是物理事实。`/srv/stack -> /etc/nginx`
    // 这类软链不能借词法目录名混过去。
    let dir_c = std::fs::canonicalize(project_dir).map_err(|err| {
        reject_host(
            &format!("宿主项目目录不可用：{}（{err}）", project_dir.display()),
            file_p,
        )
    })?;
    let dir_name = dir_c.file_name().and_then(|s| s.to_str()).unwrap_or("");
    if dir_name != project {
        return Err(reject_host(
            &format!(
                "宿主项目目录的真实名字 `{dir_name}` 与 project `{project}` 不一致\
                 （{} canonicalize 后是 {}，可能是指向别处的软链）",
                project_dir.display(),
                dir_c.display()
            ),
            file_p,
        ));
    }
    let file_c = std::fs::canonicalize(file_p).map_err(|err| {
        reject_host(
            &format!("宿主 compose 文件无法解析：{file}（{err}）"),
            file_p,
        )
    })?;
    if file_c.parent() != Some(dir_c.as_path()) {
        return Err(reject_host(
            &format!(
                "宿主 compose 文件 canonicalize 后不在 {} 里",
                dir_c.display()
            ),
            file_p,
        ));
    }

    let compose = read_utf8_text(file_p, &file_what)?;
    let env_path = project_dir.join(".env");
    let env_what = format!("宿主项目 .env {}", env_path.display());
    let env = if regular_file_check(&env_path, &env_what)? {
        read_utf8_text(&env_path, &env_what)?
    } else {
        String::new()
    };
    check_env_control_keys(&env, "宿主项目 .env").map_err(|e| reject_host(&e, file_p))?;

    check_untrusted_compose(&compose, project_dir, "", &[]).map_err(|e| reject_host(&e, file_p))?;
    Ok(())
}

/// 复检一个 `app_start` 要复用的实例文件。
///
/// 路径完全由 `data_dir` / `instance` 推导，不接受调用方给任意文件。
/// `apps` 与实例目录都必须 canonicalize 到数据目录之下；`compose.yaml`
/// 必须是实例目录里的普通文件。
pub fn check_app_on_disk(
    data_dir: &str,
    app: &str,
    instance: &str,
    dry: bool,
) -> Result<(), String> {
    let Some(instance_name) = single_component(instance) else {
        let placeholder = Path::new(data_dir)
            .join("apps")
            .join(instance)
            .join("compose.yaml");
        return Err(reject(
            "实例名不合法（不能为空、`.`/`..` 或带路径分隔符）",
            &placeholder,
            APP_FIX,
        ));
    };
    let instance_dir = Path::new(data_dir).join("apps").join(instance_name);
    let file_p = instance_dir.join("compose.yaml");
    let env_path = instance_dir.join(".env");
    let file_what = format!("实例 {instance_name}（应用 {app}）的 compose 文件");

    if !regular_file_check(&file_p, &file_what)? {
        if dry {
            return Ok(());
        }
        return Err(format!(
            "实例 {instance_name}（应用 {app}）缺少 compose.yaml：{}（实例未安装或已被移除；请先用 app_deploy 安装）",
            file_p.display()
        ));
    }

    let data_c = canonical_dir(Path::new(data_dir), "数据目录", &file_p, APP_FIX)?;
    let apps_lex = data_c.join("apps");
    let apps_c = canonical_dir(&apps_lex, "apps 目录", &file_p, APP_FIX)?;
    if apps_c != apps_lex {
        return Err(reject("apps 目录是软链或不在数据目录下", &file_p, APP_FIX));
    }
    let dir_c = canonical_dir(&instance_dir, "实例目录", &file_p, APP_FIX)?;
    if dir_c.parent() != Some(apps_c.as_path()) {
        return Err(reject(
            &format!(
                "实例目录 canonicalize 后不在 {}/ 之下（软链逃逸？）",
                apps_c.display()
            ),
            &file_p,
            APP_FIX,
        ));
    }
    // 目录名必须仍是 instance：`apps/alias -> apps/other` 这类软链不能
    // 借别名去读另一个实例的 compose。
    if dir_c.file_name().and_then(|s| s.to_str()) != Some(instance_name) {
        return Err(reject(
            "实例目录 canonicalize 后的名字与 instance 不一致（软链？）",
            &file_p,
            APP_FIX,
        ));
    }
    let file_c = std::fs::canonicalize(&file_p).map_err(|err| {
        reject(
            &format!("实例 compose 文件无法解析：{}（{err}）", file_p.display()),
            &file_p,
            APP_FIX,
        )
    })?;
    if file_c.parent() != Some(dir_c.as_path()) {
        return Err(reject(
            &format!(
                "实例 compose 文件 canonicalize 后不在 {} 里",
                dir_c.display()
            ),
            &file_p,
            APP_FIX,
        ));
    }

    let compose = read_utf8_text(&file_p, &file_what)?;
    let env_what = format!("实例 .env {}", env_path.display());
    let env = if regular_file_check(&env_path, &env_what)? {
        read_utf8_text(&env_path, &env_what)?
    } else {
        String::new()
    };
    check_env_control_keys(&env, "实例 .env").map_err(|e| reject(&e, &file_p, APP_FIX))?;

    check_untrusted_compose(&compose, &dir_c, "", &[]).map_err(|e| reject(&e, &file_p, APP_FIX))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SENTINEL: &str = "ZAOBOT-ON-DISK-SECRET-c2c-9b71";

    fn tmpdir(tag: &str) -> PathBuf {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let p = std::env::temp_dir().join(format!(
            "zaobot-on-disk-{tag}-{}-{nonce}",
            std::process::id()
        ));
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    fn pstr(p: &Path) -> String {
        p.to_str().unwrap().to_string()
    }

    fn benign() -> &'static str {
        "services:\n  app:\n    image: alpine:3.20\n"
    }

    fn evil() -> String {
        format!(
            "services:\n  app:\n    image: alpine:3.20\n    privileged: true\n    environment:\n      SECRET: {SENTINEL}\n"
        )
    }

    fn project(tag: &str, compose: &str) -> (PathBuf, PathBuf) {
        let root = tmpdir(tag);
        let dir = root.join("myapp");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("compose.yaml"), compose).unwrap();
        (root, dir)
    }

    #[test]
    fn accepts_a_benign_project_and_reads_env() {
        let (root, dir) = project("ok", benign());
        std::fs::write(dir.join(".env"), "APP_ENV=prod\n").unwrap();
        let file = dir.join("compose.yaml");
        check_compose_on_disk(&pstr(&root), "myapp", &pstr(&file), false).unwrap();
    }

    #[test]
    fn dry_allows_a_missing_file_real_does_not() {
        let root = tmpdir("missing");
        let file = root.join("myapp").join("compose.yaml");
        check_compose_on_disk(&pstr(&root), "myapp", &pstr(&file), true).unwrap();
        let err = check_compose_on_disk(&pstr(&root), "myapp", &pstr(&file), false).unwrap_err();
        assert!(!err.starts_with(REJECT_PREFIX), "缺失不是内容问题：{err}");
        assert!(err.contains("不存在"), "{err}");
        assert!(!err.contains("本次未执行 docker"), "{err}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_a_malicious_file_without_leaking_its_content() {
        let (root, dir) = project("evil", &evil());
        let file = dir.join("compose.yaml");
        let err = check_compose_on_disk(&pstr(&root), "myapp", &pstr(&file), false).unwrap_err();
        assert!(err.starts_with(REJECT_PREFIX), "{err}");
        assert!(err.contains("privileged"), "{err}");
        assert!(err.contains(&pstr(&file)), "要给出修复文件：{err}");
        assert!(err.contains("本次未执行 docker"), "{err}");
        assert!(!err.contains(SENTINEL), "错误泄露了 compose 内容：{err}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_a_project_name_mismatch() {
        let (root, _dir) = project("mismatch", benign());
        let file = root.join("other").join("compose.yaml");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, benign()).unwrap();
        let err = check_compose_on_disk(&pstr(&root), "myapp", &pstr(&file), false).unwrap_err();
        assert!(err.contains("不在"), "{err}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_project_traversal() {
        let (root, dir) = project("traversal", benign());
        let file = dir.join("compose.yaml");
        let err = check_compose_on_disk(&pstr(&root), "../etc", &pstr(&file), false).unwrap_err();
        assert!(err.contains("project 名不合法"), "{err}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_oversize_and_non_utf8_files() {
        let (root, dir) = project("size", benign());
        let file = dir.join("compose.yaml");
        std::fs::write(&file, vec![b'a'; MAX_BYTES as usize + 1]).unwrap();
        let err = check_compose_on_disk(&pstr(&root), "myapp", &pstr(&file), false).unwrap_err();
        assert!(err.contains("256 KB"), "{err}");

        std::fs::write(&file, [0xff, 0xfe, 0xfd]).unwrap();
        let err = check_compose_on_disk(&pstr(&root), "myapp", &pstr(&file), false).unwrap_err();
        assert!(err.contains("UTF-8"), "{err}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_a_directory_where_the_file_belongs() {
        let root = tmpdir("dir");
        let dir = root.join("myapp").join("compose.yaml");
        std::fs::create_dir_all(&dir).unwrap();
        let err = check_compose_on_disk(&pstr(&root), "myapp", &pstr(&dir), false).unwrap_err();
        assert!(err.contains("不是普通文件"), "{err}");
        let _ = std::fs::remove_dir_all(&root);
    }

    // ── 宿主（allow_host）项目的复检 ────────────────────────────────────

    fn host_project(tag: &str, file_name: &str, compose: &str) -> (PathBuf, PathBuf) {
        let base = tmpdir(tag);
        let dir = base.join("myapp");
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join(file_name);
        std::fs::write(&file, compose).unwrap();
        (base, file)
    }

    #[test]
    fn host_compose_accepts_an_arbitrary_config_file_name() {
        let (base, file) = host_project("host-ok", "docker-compose.prod.yml", benign());
        std::fs::write(file.parent().unwrap().join(".env"), "APP_ENV=prod\n").unwrap();
        check_host_compose_on_disk("myapp", &pstr(&file), false).unwrap();
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn host_compose_rejects_malicious_content_without_leaking_it() {
        let (base, file) = host_project("host-evil", "compose.prod.yaml", &evil());
        let err = check_host_compose_on_disk("myapp", &pstr(&file), false).unwrap_err();
        assert!(err.starts_with(REJECT_PREFIX), "{err}");
        assert!(err.contains("privileged"), "{err}");
        assert!(err.contains(&pstr(&file)), "要给出修复文件：{err}");
        assert!(
            err.contains("原地"),
            "宿主项目不能提示 compose_apply 迁移：{err}"
        );
        assert!(!err.contains(SENTINEL), "错误泄露了 compose 内容：{err}");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn host_compose_rejects_a_parent_project_mismatch() {
        let (base, file) = host_project("host-mismatch", "compose.yaml", benign());
        let err = check_host_compose_on_disk("other", &pstr(&file), false).unwrap_err();
        assert!(err.contains("父目录名"), "{err}");
        assert!(err.contains("other"), "{err}");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn host_compose_missing_file_is_not_a_content_rejection() {
        let base = tmpdir("host-missing");
        let dir = base.join("myapp");
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("compose.yaml");
        check_host_compose_on_disk("myapp", &pstr(&file), true).unwrap();
        let err = check_host_compose_on_disk("myapp", &pstr(&file), false).unwrap_err();
        assert!(!err.starts_with(REJECT_PREFIX), "缺失不是内容问题：{err}");
        assert!(err.contains("不存在"), "{err}");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn host_compose_rejects_a_symlinked_config() {
        let (base, file) = host_project("host-link", "compose.yaml", benign());
        let outside = tmpdir("host-link-outside");
        let real = outside.join("real.yaml");
        std::fs::write(&real, benign()).unwrap();
        std::fs::remove_file(&file).unwrap();
        std::os::unix::fs::symlink(&real, &file).unwrap();
        let err = check_host_compose_on_disk("myapp", &pstr(&file), false).unwrap_err();
        assert!(err.contains("软链"), "{err}");
        let _ = std::fs::remove_dir_all(&base);
        let _ = std::fs::remove_dir_all(&outside);
    }

    #[cfg(unix)]
    #[test]
    fn host_compose_rejects_a_symlinked_parent_directory() {
        let base = tmpdir("host-parent-link");
        let real = base.join("realname");
        std::fs::create_dir_all(&real).unwrap();
        let real_file = real.join("compose.yaml");
        std::fs::write(&real_file, benign()).unwrap();
        std::os::unix::fs::symlink(&real, base.join("myapp")).unwrap();
        let file = base.join("myapp").join("compose.yaml");

        for dry in [true, false] {
            let err = check_host_compose_on_disk("myapp", &pstr(&file), dry).unwrap_err();
            assert!(err.starts_with(REJECT_PREFIX), "dry={dry}: {err}");
            assert!(err.contains("真实名字"), "dry={dry}: {err}");
            assert!(err.contains("realname"), "{err}");
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlinks_for_compose_and_env() {
        let (root, dir) = project("link", benign());
        let outside = tmpdir("link-outside");
        let outside_file = outside.join("compose.yaml");
        std::fs::write(&outside_file, benign()).unwrap();
        let link = dir.join("compose.yaml.link");
        std::os::unix::fs::symlink(&outside_file, &link).unwrap();
        let err = check_compose_on_disk(&pstr(&root), "myapp", &pstr(&link), false).unwrap_err();
        assert!(err.contains("软链"), "compose 文件本身走软链要拒：{err}");

        std::fs::remove_file(dir.join("compose.yaml")).unwrap();
        std::fs::write(dir.join("compose.yaml"), benign()).unwrap();
        std::os::unix::fs::symlink(&outside_file, dir.join(".env")).unwrap();
        let err = check_compose_on_disk(
            &pstr(&root),
            "myapp",
            &pstr(&dir.join("compose.yaml")),
            false,
        )
        .unwrap_err();
        assert!(err.contains("软链"), ".env 软链要拒：{err}");
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
    }

    #[test]
    fn rejects_env_control_keys_without_leaking_values() {
        let (root, dir) = project("env-control", benign());
        let env = format!("DOCKER_HOST=tcp://{SENTINEL}\n");
        std::fs::write(dir.join(".env"), env).unwrap();
        let file = dir.join("compose.yaml");
        let err = check_compose_on_disk(&pstr(&root), "myapp", &pstr(&file), false).unwrap_err();
        assert!(err.contains("DOCKER_HOST"), "{err}");
        assert!(!err.contains(SENTINEL), "错误泄露了 .env 的值：{err}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_env_file_escapes() {
        let (root, dir) = project(
            "env-file",
            "services:\n  app:\n    image: alpine:3.20\n    env_file: ../outside.env\n",
        );
        let file = dir.join("compose.yaml");
        let err = check_compose_on_disk(&pstr(&root), "myapp", &pstr(&file), false).unwrap_err();
        assert!(err.contains("env_file"), "{err}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn app_on_disk_accepts_benign_and_dry_with_missing_file() {
        let data = tmpdir("app-ok");
        let dir = data.join("apps").join("redis-2");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("compose.yaml"), benign()).unwrap();
        std::fs::write(dir.join(".env"), "PORT=6390\n").unwrap();
        check_app_on_disk(&pstr(&data), "redis", "redis-2", false).unwrap();

        let missing = data.join("apps").join("absent");
        std::fs::create_dir_all(&missing).unwrap();
        check_app_on_disk(&pstr(&data), "redis", "absent", true).unwrap();
        let err = check_app_on_disk(&pstr(&data), "redis", "absent", false).unwrap_err();
        assert!(err.contains("缺少 compose.yaml"), "{err}");
        assert!(!err.starts_with(REJECT_PREFIX), "缺失不是内容问题：{err}");
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn app_on_disk_rejects_malicious_content_and_env_keys() {
        let data = tmpdir("app-evil");
        let dir = data.join("apps").join("redis-2");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("compose.yaml"), evil()).unwrap();
        let err = check_app_on_disk(&pstr(&data), "redis", "redis-2", false).unwrap_err();
        assert!(err.starts_with(REJECT_PREFIX), "{err}");
        assert!(err.contains("privileged"), "{err}");
        assert!(err.contains("本次未执行 docker"), "{err}");
        assert!(!err.contains(SENTINEL), "{err}");

        std::fs::write(dir.join("compose.yaml"), benign()).unwrap();
        std::fs::write(dir.join(".env"), "COMPOSE_FILE=x.yml\n").unwrap();
        let err = check_app_on_disk(&pstr(&data), "redis", "redis-2", false).unwrap_err();
        assert!(err.contains("COMPOSE_FILE"), "{err}");
        let _ = std::fs::remove_dir_all(&data);
    }

    #[cfg(unix)]
    #[test]
    fn app_on_disk_rejects_an_instance_symlink_escape() {
        let data = tmpdir("app-link");
        let outside = tmpdir("app-link-outside");
        std::fs::write(outside.join("compose.yaml"), benign()).unwrap();
        std::fs::create_dir_all(data.join("apps")).unwrap();
        std::os::unix::fs::symlink(&outside, data.join("apps").join("redis-2")).unwrap();
        let err = check_app_on_disk(&pstr(&data), "redis", "redis-2", false).unwrap_err();
        assert!(err.contains("不在"), "{err}");
        assert!(err.contains("本次未执行 docker"), "{err}");
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&outside);
    }

    #[cfg(unix)]
    #[test]
    fn app_on_disk_rejects_a_symlinked_instance_to_a_sibling() {
        let data = tmpdir("app-sibling");
        let real = data.join("apps").join("real");
        std::fs::create_dir_all(&real).unwrap();
        std::fs::write(real.join("compose.yaml"), benign()).unwrap();
        std::os::unix::fs::symlink(&real, data.join("apps").join("alias")).unwrap();
        let err = check_app_on_disk(&pstr(&data), "redis", "alias", false).unwrap_err();
        assert!(err.contains("名字与 instance 不一致"), "{err}");
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn app_on_disk_rejects_instance_traversal() {
        let data = tmpdir("app-traversal");
        std::fs::create_dir_all(&data).unwrap();
        let err = check_app_on_disk(&pstr(&data), "redis", "../etc", true).unwrap_err();
        assert!(err.contains("实例名不合法"), "{err}");
        let _ = std::fs::remove_dir_all(&data);
    }
}
