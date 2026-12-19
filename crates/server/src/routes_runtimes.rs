//! 运行环境接口（ADR-025 §1.5）：只读状态 + 可安装性。
//!
//! ```text
//! GET /api/runtimes → { distro, items: [docker|php|node|nginx 的 status + installable], hints }
//! GET /api/runtimes/php/extensions?version=8.2
//!   → { available, version, binary, note, modules, zend_modules, ini }
//! GET /api/runtimes/php/extension-catalog?version=8.2
//!   → { version, family, supported, note, items: [{ id, label, package, module, modules,
//!       installed, enabled, can_install, can_toggle, can_remove }] }
//! ```
//!
//! PHP 扩展接口只回答「当前 CLI 加载了哪些模块、用了哪些 ini」：固定 argv 跑
//! `php<version> -m` / `--ini`（失败回退 `php`），5 秒超时、512 KiB 输出上限；
//! 命令失败返回 200 + `available=false`，不 500。
//!
//! 扩展目录接口（ADR-043）是只读的：`dpkg-query -W`（Debian/Ubuntu）与
//! `php<version> -m` 都用固定 argv，30 秒超时、512 KiB 输出上限；探测失败把
//! `installed` / `enabled` 如实写成 `null`，不 500。RHEL 系首批只读：包名与
//! `/etc/php.d` 语义因发行版而异，接口返回 `installed: null` + 说明，所有
//! `can_*` 为 false，不把版本化包名误判成「未安装」。
//!
//! PHP 扩展的写入口只有内置剧本 `php_extension`（动作 `php_extension`）：
//! install / enable / disable / remove 全部走固定目录与固定 argv，由
//! `/api/playbooks/{id}/run` 执行——确认门、串行锁、审计、报告只有一套。
//!
//! **没有其它写端点。** 安装运行时是内置剧本 `runtime_docker` / `runtime_php` /
//! `runtime_node` / `runtime_nginx`（动作 `runtime_install`）。
//!
//! 非 root 下读不到 Docker daemon 或 `/etc/php` 是正常情况：探测把失败写进
//! 各段 `notes`，接口返回空状态 + 顶层 hint，**不返回 500**。

use crate::auth::AuthUser;
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;
use axum::Json;
use axum::extract::{Query, State};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::time::Duration;
use zaobot_playbook::runtimes::{self, DistroFamily, OsRelease, Runtime, StatusReport};
use zaobot_tools::{CmdOutput, CmdSpec, ToolError};

pub async fn show(State(state): State<AppState>, AuthUser(_): AuthUser) -> ApiResult<Json<Value>> {
    let (os, os_note) = match OsRelease::read_system() {
        Ok(os) => (os, None),
        Err(e) => (OsRelease::unknown(), Some(e)),
    };
    let data_dir = state.cfg.data_dir.to_string_lossy().into_owned();
    let status = runtimes::probe_status(&state.runner, &data_dir).await;
    Ok(Json(view_for(&os, &status, os_note.as_deref())))
}

/// 把发行版与三段状态拼成接口视图。抽成纯函数是为了能测「未知发行版」——
/// 测试机只提供一个 `/etc/os-release`，不能为了一个分发分支去改宿主。
fn view_for(os: &OsRelease, status: &StatusReport, os_note: Option<&str>) -> Value {
    let family = os.family();
    let mut hints = Vec::new();
    if let Some(note) = os_note {
        hints.push(note.to_string());
    }
    if family == DistroFamily::Unknown {
        hints.push(format!(
            "未知发行版「{}」：面板拒绝自动安装运行时（Docker/PHP/Node/Nginx）。",
            os.display()
        ));
    }
    hints.push(
        "状态来自只读探测；非 root 下可能读不到 docker daemon 或 /etc/php，\
         空结果不等于未安装。安装需要面板以 root 运行，并且只通过 runtime_* 剧本执行。"
            .to_string(),
    );

    let items: Vec<Value> = Runtime::ALL
        .iter()
        .map(|runtime| {
            let installable = runtimes::installable(os, *runtime);
            let status = match runtime {
                Runtime::Docker => serde_json::to_value(&status.docker).unwrap_or(Value::Null),
                Runtime::Php => serde_json::to_value(&status.php).unwrap_or(Value::Null),
                Runtime::Node => serde_json::to_value(&status.node).unwrap_or(Value::Null),
                Runtime::Nginx => serde_json::to_value(&status.nginx).unwrap_or(Value::Null),
            };
            json!({
                "runtime": runtime.as_str(),
                "label": runtime.label(),
                "status": status,
                "installable": installable,
            })
        })
        .collect();

    json!({
        "distro": {
            "id": os.id,
            "version_id": os.version_id,
            "pretty_name": os.pretty_name,
            "family": family.as_str(),
            "supported": family != DistroFamily::Unknown,
        },
        "items": items,
        "hints": hints,
        "source": "probe",
    })
}

// ── PHP 扩展只读视图（C38-01）────────────────────────────────────────────

/// 单条 php 命令的超时。`php -m` / `--ini` 正常在毫秒级返回。
const PHP_EXT_TIMEOUT: Duration = Duration::from_secs(5);
/// 单条命令的 stdout / stderr 上限；与执行器默认值一致，显式写出来便于测试。
const PHP_EXT_MAX_OUTPUT: usize = 512 * 1024;
/// 错误说明给前端的最大长度；完整 stderr 可能几十 KB。
const PHP_EXT_NOTE_MAX: usize = 200;
/// `--ini` 里的路径截断上限（字符，不是字节）。
const PHP_EXT_PATH_MAX: usize = 300;
/// 回退说明里嵌入首个失败原因的截断上限，避免 note 过长。
const PHP_EXT_REASON_MAX: usize = 160;

#[derive(Debug, Default, Deserialize)]
pub struct PhpExtensionsQuery {
    #[serde(default)]
    pub version: Option<String>,
}

/// `php -m` 的分段结果。字段顺序稳定：先出现先保留，重复项丢弃。
#[derive(Debug, Default, PartialEq, Eq)]
struct PhpModules {
    modules: Vec<String>,
    zend_modules: Vec<String>,
}

/// `php --ini` 的两个关键路径。`(none)` 与缺失都归一成 None。
#[derive(Debug, Default, PartialEq, Eq)]
struct PhpIni {
    loaded: Option<String>,
    scan_dir: Option<String>,
}

/// 只接受 `^\d{1,2}\.\d{1,2}$`。手写判断而不是引正则：字符集很小，
/// 也顺便保证拼出来的 `php<version>` 只含 ASCII 数字与一个点。
fn valid_php_version(raw: &str) -> bool {
    let Some((major, minor)) = raw.split_once('.') else {
        return false;
    };
    !major.is_empty()
        && !minor.is_empty()
        && major.len() <= 2
        && minor.len() <= 2
        && major.bytes().all(|b| b.is_ascii_digit())
        && minor.bytes().all(|b| b.is_ascii_digit())
}

/// 按 `[PHP Modules]` / `[Zend Modules]` 分段解析 `php -m`。
/// 段标题、空行与其它 `[...]` 行都忽略；模块名 trim、去重、保序。
fn parse_php_modules(stdout: &str) -> PhpModules {
    #[derive(Clone, Copy)]
    enum Section {
        Php,
        Zend,
    }

    let mut section: Option<Section> = None;
    let mut out = PhpModules::default();
    for raw in stdout.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            let title = line[1..line.len() - 1].trim();
            section = match title {
                "PHP Modules" => Some(Section::Php),
                "Zend Modules" => Some(Section::Zend),
                // `[ ]` 一类占位行：忽略，但不改变当前段。
                "" => continue,
                // 未知段：结束当前段，避免把别的段内容算进 PHP/Zend。
                _ => None,
            };
            continue;
        }
        let Some(current) = section else {
            continue;
        };
        let bucket = match current {
            Section::Php => &mut out.modules,
            Section::Zend => &mut out.zend_modules,
        };
        if !bucket.iter().any(|existing| existing == line) {
            bucket.push(line.to_string());
        }
    }
    out
}

/// 解析 `php --ini` 的 `Loaded Configuration File:` /
/// `Scan for additional .ini files in:`（php -i 的 `=>` 形式也兼容）。
fn parse_php_ini(stdout: &str) -> PhpIni {
    let mut out = PhpIni::default();
    for raw in stdout.lines() {
        let line = raw.trim();
        if let Some(value) = ini_field(line, "Loaded Configuration File") {
            out.loaded = ini_value(value);
        }
        if let Some(value) = ini_field(line, "Scan this dir for additional .ini files")
            .or_else(|| ini_field(line, "Scan for additional .ini files in"))
        {
            out.scan_dir = ini_value(value);
        }
    }
    out
}

/// 匹配 `键:` 或 `键 =>`，返回冒号后的值。
fn ini_field<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let rest = line.strip_prefix(key)?.trim_start();
    rest.strip_prefix(':')
        .or_else(|| rest.strip_prefix("=>"))
        .map(str::trim)
}

fn ini_value(raw: &str) -> Option<String> {
    let value = raw.trim();
    if value.is_empty() || value == "(none)" {
        None
    } else {
        Some(clip_chars(value, PHP_EXT_PATH_MAX))
    }
}

/// 按字符截断，超出时用省略号收尾，保证结果不超过 `max` 个字符。
fn clip_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    if max == 0 {
        return String::new();
    }
    let mut out: String = text.chars().take(max - 1).collect();
    out.push('…');
    out
}

/// 固定 argv 执行一条 php 命令：不经 shell，显式固定 locale、超时与输出上限。
async fn run_php(state: &AppState, program: &str, arg: &str) -> Result<CmdOutput, ToolError> {
    state
        .runner
        .exec(
            CmdSpec::new(program)
                .arg(arg)
                .env("LC_ALL", "C")
                .env("LANG", "C")
                .timeout(PHP_EXT_TIMEOUT)
                .max_output(PHP_EXT_MAX_OUTPUT),
        )
        .await
}

/// 把一次失败（非零退出或执行器错误）说成一行人话。
fn failure_reason(program: &str, arg: &str, result: &Result<CmdOutput, ToolError>) -> String {
    match result {
        Ok(out) => {
            let detail = [out.stderr.trim(), out.stdout.trim()]
                .into_iter()
                .find(|text| !text.is_empty())
                .unwrap_or("");
            if detail.is_empty() {
                format!("{program} {arg} 返回退出码 {}", out.code)
            } else {
                format!("{program} {arg} 返回退出码 {}：{detail}", out.code)
            }
        }
        Err(err) => err.to_string(),
    }
}

/// PHP 扩展只读视图。
///
/// 优先 `php<version> -m`；该 binary 不可用（未安装或非零退出）时回退到
/// `php -m`（RHEL 单版本布局），并在 `binary` / `note` 如实说明。两条都失败
/// 仍是 200 + `available=false`：机器没装 PHP、非 root 或命令超时都不是
/// 面板内部错误。`--ini` 失败只让 `ini` 为空，不影响 `available`。
pub async fn php_extensions(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
    Query(query): Query<PhpExtensionsQuery>,
) -> ApiResult<Json<Value>> {
    let version = query.version.unwrap_or_default();
    if !valid_php_version(&version) {
        // 不回显原始输入：超长或奇怪的 version 只得到一句固定说明。
        return Err(ApiError::BadRequest(
            "version 必须是形如 8.2 的 PHP 版本号（两位主版本.两位次版本）".into(),
        ));
    }

    let versioned = format!("php{version}");
    let (binary, output, mut note) = match run_php(&state, &versioned, "-m").await {
        Ok(out) if out.success() => (versioned, out, None),
        first => {
            let first_reason = failure_reason(&versioned, "-m", &first);
            match run_php(&state, "php", "-m").await {
                Ok(out) if out.success() => {
                    let reason = clip_chars(&first_reason, PHP_EXT_REASON_MAX);
                    (
                        "php".to_string(),
                        out,
                        Some(format!("未找到 {versioned}，回退到 php；{reason}")),
                    )
                }
                _second => {
                    // 契约：note 取首个失败原因（clip 200）。第二个失败只说明
                    // 「确实两条路都不通」，不必再挤进同一条 note。
                    return Ok(Json(json!({
                        "available": false,
                        "version": version,
                        "binary": Value::Null,
                        "note": clip_chars(&first_reason, PHP_EXT_NOTE_MAX),
                        "modules": [],
                        "zend_modules": [],
                        "ini": { "loaded": Value::Null, "scan_dir": Value::Null },
                    })));
                }
            }
        }
    };

    let modules = parse_php_modules(&output.stdout);
    let (ini, ini_note) = match run_php(&state, &binary, "--ini").await {
        Ok(out) if out.success() => (parse_php_ini(&out.stdout), None),
        failed => {
            let reason = failure_reason(&binary, "--ini", &failed);
            (
                PhpIni::default(),
                Some(clip_chars(
                    &format!("{binary} --ini 不可用：{reason}"),
                    PHP_EXT_NOTE_MAX,
                )),
            )
        }
    };
    // 回退说明优先保留；只在没有别的 note 时补 ini 失败说明。
    if note.is_none() {
        note = ini_note;
    }

    Ok(Json(json!({
        "available": true,
        "version": version,
        "binary": binary,
        "note": note,
        "modules": modules.modules,
        "zend_modules": modules.zend_modules,
        "ini": {
            "loaded": ini.loaded,
            "scan_dir": ini.scan_dir,
        },
    })))
}

// ── PHP 扩展目录（ADR-043）────────────────────────────────────────────

/// 包名查询的超时：`dpkg-query -W` 正常在毫秒级返回。
const PHP_EXT_CATALOG_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Default, Deserialize)]
pub struct PhpExtensionCatalogQuery {
    #[serde(default)]
    pub version: Option<String>,
}

/// 只读目录接口：固定目录 + 已安装包 + `php<version> -m` 的加载状态。
///
/// - 版本先校验；非法值直接 400，不执行任何命令。
/// - Debian/Ubuntu 用 `dpkg-query -W -f=${Package}\n` 读已安装包；
///   RHEL/未知发行版不跑包查询：RHEL 的扩展包名不是 `php<version>-<suffix>`，
///   把版本化包名判成「未安装」会误导用户，所以 `installed` 如实为 null。
/// - `php<version> -m` 失败只让 `enabled` 为 null，不把「读不到」写成「未加载」。
/// - 任何探测失败都不返回 500。
pub async fn php_extension_catalog(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
    Query(query): Query<PhpExtensionCatalogQuery>,
) -> ApiResult<Json<Value>> {
    let version = query.version.unwrap_or_default();
    if !valid_php_version(&version) {
        return Err(ApiError::BadRequest(
            "version 必须是形如 8.2 的 PHP 版本号（两位主版本.两位次版本）".into(),
        ));
    }

    let (os, mut notes) = match OsRelease::read_system() {
        Ok(os) => (os, Vec::new()),
        Err(e) => (OsRelease::unknown(), vec![e]),
    };
    let family = os.family();
    let supported = matches!(family, DistroFamily::Debian | DistroFamily::Ubuntu);

    let installed = if supported {
        match installed_package_names(&state, family).await {
            Ok(names) => Some(names),
            Err(e) => {
                notes.push(clip_chars(&e, PHP_EXT_NOTE_MAX));
                None
            }
        }
    } else {
        None
    };

    let binary = format!("php{version}");
    let php_m_output = match run_php(&state, &binary, "-m").await {
        Ok(out) if out.success() => Some(out.stdout),
        failed => {
            notes.push(clip_chars(
                &format!(
                    "{binary} -m 不可用：{}",
                    failure_reason(&binary, "-m", &failed)
                ),
                PHP_EXT_NOTE_MAX,
            ));
            None
        }
    };

    Ok(Json(extension_catalog_view(
        &os,
        &version,
        installed.as_ref(),
        php_m_output.as_deref(),
        notes,
    )))
}

/// Debian/Ubuntu 的已安装包名集合。命令与参数固定，不经 shell。
async fn installed_package_names(
    state: &AppState,
    family: DistroFamily,
) -> Result<BTreeSet<String>, String> {
    if !matches!(family, DistroFamily::Debian | DistroFamily::Ubuntu) {
        return Err("当前发行版不查询版本化的 PHP 扩展包名".into());
    }
    let spec = CmdSpec::new("dpkg-query")
        .arg("-W")
        .arg("-f=${Package}\\n")
        .timeout(PHP_EXT_CATALOG_TIMEOUT)
        .max_output(PHP_EXT_MAX_OUTPUT);
    let out = state
        .runner
        .exec(spec)
        .await
        .map_err(|e| format!("读取已安装包失败：{e}"))?;
    if !out.success() {
        let detail = [out.stderr.trim(), out.stdout.trim()]
            .into_iter()
            .find(|text| !text.is_empty())
            .unwrap_or("");
        return Err(if detail.is_empty() {
            format!("dpkg-query -W 返回退出码 {}", out.code)
        } else {
            clip_chars(
                &format!("dpkg-query -W 返回退出码 {}：{detail}", out.code),
                PHP_EXT_NOTE_MAX,
            )
        });
    }
    Ok(out
        .stdout
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect())
}

/// 把发行版、已安装包集合与 `php -m` 输出拼成目录视图。抽成纯函数，便于
/// 固定测试 RHEL/未知发行版——测试机只有一个 `/etc/os-release`。
fn extension_catalog_view(
    os: &OsRelease,
    version: &str,
    installed: Option<&BTreeSet<String>>,
    php_m_output: Option<&str>,
    notes: Vec<String>,
) -> Value {
    let family = os.family();
    let supported = matches!(family, DistroFamily::Debian | DistroFamily::Ubuntu);
    let mut notes = notes;
    match family {
        DistroFamily::Debian | DistroFamily::Ubuntu => {}
        DistroFamily::Rhel => notes.push(
            "RHEL 系首批只读：扩展随系统包管理，包名（php-<suffix> / Remi）与 /etc/php.d \
             的启停语义因发行版而异；面板不执行安装/启停，也未把版本化包名当作未安装。"
                .to_string(),
        ),
        DistroFamily::Unknown => notes.push(format!(
            "未知发行版「{}」：PHP 扩展目录只读，未查询已安装包。",
            os.display()
        )),
    }

    let items: Vec<Value> = runtimes::PHP_EXTENSION_CATALOG
        .iter()
        .map(|spec| {
            // Debian/Ubuntu 的包名带 PHP 版本；RHEL/未知只给通用参考名，
            // 且不声称已安装/未安装。
            let package = match family {
                DistroFamily::Debian | DistroFamily::Ubuntu => {
                    format!("php{version}-{}", spec.package)
                }
                _ => format!("php-{}", spec.package),
            };
            let installed_state = installed.map(|names| names.contains(&package));
            let enabled_state = php_m_output.map(|text| runtimes::php_extension_loaded(spec, text));
            json!({
                "id": spec.id,
                "label": spec.label,
                "package": package,
                "module": spec.modules.join(" / "),
                "modules": spec.modules,
                "installed": installed_state,
                "enabled": enabled_state,
                "can_install": supported && installed_state == Some(false),
                "can_toggle": supported && installed_state == Some(true),
                "can_remove": supported && installed_state == Some(true),
            })
        })
        .collect();

    json!({
        "version": version,
        "family": family.as_str(),
        "supported": supported,
        "note": if notes.is_empty() { Value::Null } else { json!(notes.join("；")) },
        "items": items,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use std::collections::BTreeMap;
    use std::sync::Arc;
    use tower::ServiceExt;
    use zaobot_core::config::test_config;
    use zaobot_core::model::Identity;
    use zaobot_tools::{CmdOutput, CommandRunner, MockRunner};

    fn auth() -> AuthUser {
        AuthUser(Identity {
            user_id: 1,
            username: "admin".into(),
            must_change_password: false,
        })
    }

    fn state(name: &str, runner: Arc<dyn CommandRunner>) -> AppState {
        let cfg = test_config(name);
        cfg.ensure_dirs().unwrap();
        let db = zaobot_core::Db::open_memory().unwrap();
        AppState::for_test(cfg, db).with_runner(runner)
    }

    fn probe_runner() -> Arc<dyn CommandRunner> {
        Arc::new(
            MockRunner::new()
                .stub_args(
                    "docker",
                    &["--version"],
                    CmdOutput::ok("Docker version 27.3.1, build abcdef\n"),
                )
                .stub_args("docker", &["version"], CmdOutput::ok("27.3.1\n"))
                .stub_args("docker", &["compose", "version"], CmdOutput::ok("2.29.7\n"))
                .stub_args(
                    "php",
                    &["-v"],
                    CmdOutput::ok("PHP 8.2.20 (cli) (built: smoke)\n"),
                )
                .stub_args("php-fpm", &["-v"], CmdOutput::ok("PHP 8.2.20 (fpm-fcgi)\n"))
                .stub_args("ls", &["-1", "/etc/php"], CmdOutput::ok("8.2\n"))
                .stub_args(
                    "systemctl",
                    &["is-active", "php8.2-fpm"],
                    CmdOutput::ok("active\n"),
                )
                .stub_args(
                    "ls",
                    &["-1", "/run/php"],
                    CmdOutput::ok("php8.2-fpm.sock\n"),
                )
                .stub_args(
                    "nginx",
                    &["-v"],
                    CmdOutput {
                        code: 0,
                        stdout: String::new(),
                        stderr: "nginx version: nginx/1.24.0\n".into(),
                    },
                )
                .stub_args(
                    "systemctl",
                    &["is-active", "nginx"],
                    CmdOutput::ok("active\n"),
                ),
        )
    }

    #[tokio::test]
    async fn runtimes_route_returns_four_sections_and_installable() {
        let st = state("runtimes-three", probe_runner());
        let data = st.cfg.data_dir.join("runtimes/node/22.11.0/bin");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join("node"), b"").unwrap();

        let Json(v) = show(State(st), auth()).await.unwrap();
        let items = v["items"].as_array().unwrap();
        assert_eq!(items.len(), 4);
        assert_eq!(items[0]["runtime"], "docker");
        assert_eq!(items[0]["status"]["daemon_running"], true);
        assert_eq!(items[0]["installable"]["playbook"], "runtime_docker");
        assert_eq!(items[1]["runtime"], "php");
        assert_eq!(items[1]["status"]["versions"][0]["version"], "8.2");
        assert_eq!(items[1]["installable"]["playbook"], "runtime_php");
        // 路由测试跟随测试机的 /etc/os-release：Debian 13 上多版本可用，
        // Ubuntu/其它发行版上不可用。只断言两条分支各自的形状，避免把
        // 某一台测试机的发行版写死成发布门禁的前提（installable 的分支
        // 语义由 zaobot-playbook 的纯函数测试覆盖）。
        let multi = &items[1]["installable"]["multi_version"];
        let supported = multi["supported"].as_bool().unwrap();
        if supported {
            assert!(
                items[1]["installable"]["versions"]
                    .as_array()
                    .unwrap()
                    .len()
                    >= 5
            );
            assert!(multi["note"].as_str().unwrap().contains("SURY"));
        } else {
            assert!(multi["note"].as_str().unwrap().contains("只支持 Debian"));
        }
        assert_eq!(items[2]["runtime"], "node");
        assert_eq!(items[2]["status"]["versions"][0]["version"], "22.11.0");
        assert_eq!(
            items[2]["installable"]["versions"],
            json!(["22.11.0", "20.18.1"])
        );
        assert_eq!(items[2]["installable"]["default_version"], "22.11.0");
        assert_eq!(items[3]["runtime"], "nginx");
        assert_eq!(items[3]["status"]["installed"], true);
        assert_eq!(items[3]["status"]["version"], "1.24.0");
        assert_eq!(items[3]["status"]["running"], true);
        assert_eq!(items[3]["installable"]["playbook"], "runtime_nginx");
        assert_eq!(items[3]["installable"]["versions"], json!([]));
        assert_eq!(items[3]["installable"]["supported"], true);
        assert!(v["distro"]["id"].is_string());
        assert!(!v["distro"]["family"].as_str().unwrap_or("").is_empty());
        assert!(
            v["hints"]
                .as_array()
                .unwrap()
                .iter()
                .any(|hint| hint.as_str().unwrap().contains("非 root"))
        );
    }

    #[tokio::test]
    async fn runtimes_route_without_permission_returns_empty_with_hint() {
        let st = state("runtimes-empty", Arc::new(MockRunner::new()));
        let Json(v) = show(State(st), auth()).await.unwrap();
        let items = v["items"].as_array().unwrap();
        assert_eq!(items.len(), 4);
        for item in items {
            assert_eq!(item["status"]["installed"], false, "{item}");
        }
        assert!(
            v["hints"]
                .as_array()
                .unwrap()
                .iter()
                .any(|hint| hint.as_str().unwrap().contains("非 root")),
            "{}",
            v["hints"]
        );
        assert_eq!(v["source"], "probe");
    }

    #[test]
    fn view_for_unknown_distro_marks_every_installable_unsupported() {
        let os =
            OsRelease::parse("ID=alpine\nVERSION_ID=\"3.20\"\nPRETTY_NAME=\"Alpine Linux 3.20\"\n");
        let v = view_for(&os, &StatusReport::default(), None);
        assert_eq!(v["distro"]["supported"], false);
        for item in v["items"].as_array().unwrap() {
            assert_eq!(
                item["installable"]["supported"], false,
                "未知发行版不该可安装：{item}"
            );
            assert!(
                item["installable"]["reason"]
                    .as_str()
                    .unwrap()
                    .contains("未知发行版"),
                "{item}"
            );
        }
        assert_eq!(
            v["items"][2]["installable"]["versions"],
            json!(["22.11.0", "20.18.1"]),
            "即使不支持，Node 的可选版本仍要展示"
        );
        assert_eq!(v["items"][3]["runtime"], "nginx");
        assert_eq!(v["items"][3]["installable"]["supported"], false);
        assert_eq!(v["items"][3]["installable"]["versions"], json!([]));
        assert!(
            v["items"][3]["installable"]["reason"]
                .as_str()
                .unwrap()
                .contains("未知发行版")
        );
    }

    #[tokio::test]
    async fn runtimes_route_requires_login() {
        let app = crate::build_router(state("runtimes-auth", Arc::new(MockRunner::new())));
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/runtimes")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    /// 安装走统一剧本接口：预演也落 `playbook_run` 审计（含剧本 id）。
    ///
    /// 这里刻意只做预演：测试机不能真的装宿主包，而审计路径与真跑相同
    /// （`run_body` 的 finalize 不看 dry）。没有专用 `runtime_install` 审计行，
    /// 是因为 `routes_playbook.rs` 不在本任务的可改文件里；统一审计的 detail
    /// 带剧本 id（runtime_docker），报告里带动作名（runtime_install）。
    #[tokio::test]
    async fn runtime_install_run_is_audited_through_the_playbook_runner() {
        let st = state("runtimes-audit", Arc::new(MockRunner::new()));
        let pb = zaobot_playbook::builtin::get("runtime_docker").unwrap();
        let started = crate::routes_playbook::start_run(
            &st,
            crate::routes_playbook::RunRequest {
                bot_id: None,
                pb: &pb,
                params: BTreeMap::new(),
                dry: true,
                username: "admin",
                ip: "127.0.0.1",
                trigger: "manual",
                reauth: crate::routes_playbook::ReauthProof::NotRequired,
            },
        )
        .unwrap();
        let rec = crate::routes_playbook::await_done(&st, started)
            .await
            .unwrap();
        assert_eq!(rec.status, "dry_run", "{rec:?}");

        let audits = st.db.recent_audit(20).unwrap();
        let entry = audits
            .iter()
            .find(|a| a.action == "playbook_run")
            .expect("剧本执行必须落审计");
        let detail = entry.detail.clone().unwrap_or_default();
        assert!(detail.contains("runtime_docker"), "{detail}");
        assert!(detail.contains("dry=true"), "{detail}");
    }

    // ── C38-01：PHP 扩展只读视图 ─────────────────────────────────────────

    const PHP_MODULES_OUT: &str = "\
[PHP Modules]
Core
ctype
curl
json

[Zend Modules]
Zend OPcache
";
    const PHP_INI_OUT: &str = "\
Configuration File (php.ini) Path: /etc/php/8.2/cli
Loaded Configuration File:         /etc/php/8.2/cli/php.ini
Scan for additional .ini files in: /etc/php/8.2/cli/conf.d
Additional .ini files parsed:      /etc/php/8.2/cli/conf.d/10-opcache.ini,
";
    const PHP_EXT_TOKEN: &str = "c38-01-php-extensions-token";
    const PHP_EXT_COOKIE: &str = "zaobot_sid=c38-01-php-extensions-token";

    /// 带一个有效会话的 state：跳过登录接口，只测路由与解析。
    fn authed_state(name: &str, runner: Arc<dyn CommandRunner>) -> (AppState, zaobot_core::Db) {
        let cfg = test_config(name);
        cfg.ensure_dirs().unwrap();
        let db = zaobot_core::Db::open_memory().unwrap();
        let user_id = db.create_user("admin", "not-a-real-hash", false).unwrap();
        db.create_session(
            user_id,
            &zaobot_core::auth::hash_token(PHP_EXT_TOKEN),
            3600,
            None,
            None,
        )
        .unwrap();
        (AppState::for_test(cfg, db.clone()).with_runner(runner), db)
    }

    async fn get_json(app: &axum::Router, uri: &str, authed: bool) -> (StatusCode, String, Value) {
        let mut builder = Request::builder().uri(uri);
        if authed {
            builder = builder.header(axum::http::header::COOKIE, PHP_EXT_COOKIE);
        }
        let resp = app
            .clone()
            .oneshot(builder.body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let value = serde_json::from_str(&text).unwrap_or(Value::Null);
        (status, text, value)
    }

    #[test]
    fn php_extensions_parse_modules_standard_sections_dedupes_and_keeps_order() {
        let parsed = parse_php_modules(
            "preamble\n[PHP Modules]\nCore\nctype\ncurl\n\nCore\n[Zend Modules]\nZend OPcache\nZend OPcache\n",
        );
        assert_eq!(parsed.modules, vec!["Core", "ctype", "curl"]);
        assert_eq!(parsed.zend_modules, vec!["Zend OPcache"], "重复项应去重");
    }

    #[test]
    fn php_extensions_parse_modules_without_zend_and_ignores_noise_lines() {
        let parsed = parse_php_modules(
            "[PHP Modules]\n  Core  \n\n[ ]\nctype\n[Other Section]\nnot-a-module\n",
        );
        assert_eq!(
            parsed.modules,
            vec!["Core", "ctype"],
            "占位/未知段行忽略，模块 trim"
        );
        assert!(parsed.zend_modules.is_empty(), "缺少 Zend 段时为空");
    }

    #[test]
    fn php_extensions_parse_ini_loaded_scan_and_none() {
        let ini = parse_php_ini(
            "Configuration File (php.ini) Path: /etc/php\n\
             Loaded Configuration File:         /etc/php/8.2/cli/php.ini\n\
             Scan for additional .ini files in: /etc/php/8.2/cli/conf.d\n",
        );
        assert_eq!(
            ini.loaded.as_deref(),
            Some("/etc/php/8.2/cli/php.ini"),
            "Loaded Configuration File 应被识别"
        );
        assert_eq!(
            ini.scan_dir.as_deref(),
            Some("/etc/php/8.2/cli/conf.d"),
            "--ini 的 Scan for 写法应被识别"
        );

        let none = parse_php_ini(
            "Loaded Configuration File: (none)\n\
             Scan this dir for additional .ini files => (none)\n",
        );
        assert_eq!(none, PhpIni::default(), "(none) 归一成 None");

        let long = "/x".repeat(400);
        let ini = parse_php_ini(&format!("Loaded Configuration File: {long}\n"));
        assert!(
            ini.loaded.unwrap().chars().count() <= 300,
            "路径应截断到 300 字符"
        );

        let php_i = parse_php_ini(
            "Loaded Configuration File => /etc/php.ini\n\
             Scan this dir for additional .ini files => /etc/php.d\n",
        );
        assert_eq!(php_i.loaded.as_deref(), Some("/etc/php.ini"));
        assert_eq!(php_i.scan_dir.as_deref(), Some("/etc/php.d"));
    }

    #[tokio::test]
    async fn php_extensions_route_returns_modules_zend_and_ini_read_only() {
        let mock = Arc::new(
            MockRunner::new()
                .stub_args("php8.2", &["-m"], CmdOutput::ok(PHP_MODULES_OUT))
                .stub_args("php8.2", &["--ini"], CmdOutput::ok(PHP_INI_OUT)),
        );
        let (st, db) = authed_state("php-ext-ok", mock.clone());
        let app = crate::build_router(st);

        let (status, _, v) = get_json(&app, "/api/runtimes/php/extensions?version=8.2", true).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["available"], true);
        assert_eq!(v["version"], "8.2");
        assert_eq!(v["binary"], "php8.2");
        assert_eq!(v["note"], Value::Null);
        assert_eq!(v["modules"], json!(["Core", "ctype", "curl", "json"]));
        assert_eq!(v["zend_modules"], json!(["Zend OPcache"]));
        assert_eq!(v["ini"]["loaded"], "/etc/php/8.2/cli/php.ini");
        assert_eq!(v["ini"]["scan_dir"], "/etc/php/8.2/cli/conf.d");

        // 固定 argv + 5 秒超时 + 512 KiB，且不经过 shell。
        let specs = mock.specs();
        assert_eq!(specs.len(), 2, "{specs:?}");
        assert_eq!(specs[0].program, "php8.2");
        assert_eq!(specs[0].args, vec!["-m"]);
        assert_eq!(specs[1].program, "php8.2");
        assert_eq!(specs[1].args, vec!["--ini"]);
        for spec in &specs {
            assert_eq!(spec.timeout, Duration::from_secs(5));
            assert_eq!(spec.max_output, 512 * 1024);
            assert!(
                spec.env.iter().any(|(k, v)| k == "LC_ALL" && v == "C"),
                "必须固定 LC_ALL=C：{spec:?}"
            );
            assert!(
                spec.env.iter().any(|(k, v)| k == "LANG" && v == "C"),
                "必须固定 LANG=C：{spec:?}"
            );
            assert!(
                !matches!(spec.program.as_str(), "sh" | "bash" | "cmd"),
                "不得经过 shell：{spec:?}"
            );
        }
        assert_eq!(
            mock.calls(),
            vec!["php8.2 -m", "php8.2 --ini"],
            "只允许固定 argv"
        );
        assert!(db.recent_audit(20).unwrap().is_empty(), "只读接口不写审计");
    }

    #[tokio::test]
    async fn php_extensions_rejects_invalid_versions_before_any_command() {
        let mock = Arc::new(MockRunner::new());
        let (st, _) = authed_state("php-ext-invalid", mock.clone());
        let app = crate::build_router(st);
        let long = "9".repeat(4096);
        let cases = vec![
            "/api/runtimes/php/extensions?version=8".to_string(),
            "/api/runtimes/php/extensions?version=8.2.1".to_string(),
            "/api/runtimes/php/extensions?version=../../bin/sh".to_string(),
            "/api/runtimes/php/extensions?version=%20".to_string(),
            "/api/runtimes/php/extensions?version=".to_string(),
            "/api/runtimes/php/extensions".to_string(),
            format!("/api/runtimes/php/extensions?version={long}"),
        ];
        for uri in cases {
            let (status, text, _) = get_json(&app, &uri, true).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}：{text}");
            assert!(!text.contains(&long), "超长输入不得回显：{uri}");
        }
        assert!(
            mock.calls().is_empty(),
            "非法 version 不得调用任何 php 命令：{:?}",
            mock.calls()
        );
    }

    #[tokio::test]
    async fn php_extensions_falls_back_to_plain_php_and_says_so() {
        let mock = Arc::new(
            MockRunner::new()
                .stub_args("php", &["-m"], CmdOutput::ok(PHP_MODULES_OUT))
                .stub_args("php", &["--ini"], CmdOutput::ok(PHP_INI_OUT)),
        );
        let (st, _) = authed_state("php-ext-fallback", mock.clone());
        let app = crate::build_router(st);

        let (status, _, v) = get_json(&app, "/api/runtimes/php/extensions?version=8.2", true).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["available"], true);
        assert_eq!(v["binary"], "php", "回退时必须如实说明 binary");
        assert_eq!(v["modules"], json!(["Core", "ctype", "curl", "json"]));
        let note = v["note"].as_str().unwrap();
        assert!(note.contains("未找到 php8.2"), "{note}");
        assert!(note.contains("回退到 php"), "{note}");
        assert_eq!(
            mock.calls(),
            vec!["php8.2 -m", "php -m", "php --ini"],
            "先试 php8.2，失败后再回退"
        );
        let specs = mock.specs();
        assert_eq!(specs.len(), 3);
        assert!(specs.iter().all(|s| s.timeout == Duration::from_secs(5)));
        assert!(specs.iter().all(|s| s.max_output == 512 * 1024));
    }

    #[tokio::test]
    async fn php_extensions_both_binaries_missing_returns_200_with_note() {
        let (st, _) = authed_state("php-ext-missing", Arc::new(MockRunner::new()));
        let app = crate::build_router(st);

        let (status, _, v) = get_json(&app, "/api/runtimes/php/extensions?version=8.2", true).await;
        assert_eq!(status, StatusCode::OK, "命令失败不得变成 500：{v}");
        assert_eq!(v["available"], false);
        assert_eq!(v["version"], "8.2");
        assert_eq!(v["binary"], Value::Null);
        assert_eq!(v["modules"], json!([]));
        assert_eq!(v["zend_modules"], json!([]));
        assert_eq!(v["ini"]["loaded"], Value::Null);
        assert_eq!(v["ini"]["scan_dir"], Value::Null);
        let note = v["note"].as_str().unwrap();
        assert!(note.contains("php8.2"), "note 应说明首个失败原因：{note}");
        assert!(
            note.chars().count() <= PHP_EXT_NOTE_MAX,
            "note 未裁剪：{} 字符",
            note.chars().count()
        );
    }

    #[tokio::test]
    async fn php_extensions_ini_failure_keeps_modules_available() {
        let mock = Arc::new(
            MockRunner::new()
                .stub_args("php8.2", &["-m"], CmdOutput::ok(PHP_MODULES_OUT))
                .stub_args("php8.2", &["--ini"], CmdOutput::fail(1, "cannot read ini")),
        );
        let (st, _) = authed_state("php-ext-ini-fail", mock);
        let app = crate::build_router(st);

        let (status, _, v) = get_json(&app, "/api/runtimes/php/extensions?version=8.2", true).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["available"], true, "--ini 失败不影响 available");
        assert_eq!(v["modules"], json!(["Core", "ctype", "curl", "json"]));
        assert_eq!(v["ini"]["loaded"], Value::Null);
        assert_eq!(v["ini"]["scan_dir"], Value::Null);
        assert!(
            v["note"].as_str().unwrap_or_default().contains("--ini"),
            "应说明 ini 不可用：{v}"
        );
    }

    #[tokio::test]
    async fn php_extensions_requires_login() {
        let st = state("php-ext-auth", Arc::new(MockRunner::new()));
        let app = crate::build_router(st);
        for uri in [
            "/api/runtimes/php/extensions?version=8.2",
            "/api/runtimes/php/extensions",
        ] {
            let resp = app
                .clone()
                .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "{uri}");
        }
    }

    // ── ADR-043：PHP 扩展目录 ─────────────────────────────────────────

    const CATALOG_PHP_M_OUT: &str = "\
[PHP Modules]
bcmath
curl
dom
json
mysqli
pdo_mysql
simplexml
xml
xmlreader
xmlwriter

[Zend Modules]
Zend OPcache
";

    #[tokio::test]
    async fn php_extension_catalog_route_reports_installed_and_enabled() {
        let mock = Arc::new(
            MockRunner::new()
                .stub_args(
                    "dpkg-query",
                    &["-W", "-f=${Package}\\n"],
                    CmdOutput::ok("php8.2-bcmath\nphp8.2-mysql\nphp8.2-opcache\n"),
                )
                .stub_args("php8.2", &["-m"], CmdOutput::ok(CATALOG_PHP_M_OUT)),
        );
        let (st, _) = authed_state("php-ext-catalog-ok", mock.clone());
        let app = crate::build_router(st);

        let (status, text, v) = get_json(
            &app,
            "/api/runtimes/php/extension-catalog?version=8.2",
            true,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert_eq!(v["version"], "8.2");
        let items = v["items"].as_array().unwrap();
        assert_eq!(items.len(), 10);
        let ids: Vec<&str> = items
            .iter()
            .map(|item| item["id"].as_str().unwrap())
            .collect();
        assert_eq!(
            ids,
            vec![
                "bcmath", "curl", "gd", "intl", "mbstring", "mysql", "opcache", "soap", "xml",
                "zip"
            ]
        );

        // 测试机的 /etc/os-release 决定 supported；Debian/Ubuntu 上断言逐项状态，
        // 其他发行版只断言「不猜测」的只读形状。
        let family = OsRelease::read_system()
            .map(|os| os.family())
            .unwrap_or(DistroFamily::Unknown);
        let supported = matches!(family, DistroFamily::Debian | DistroFamily::Ubuntu);
        assert_eq!(v["supported"], supported);
        assert_eq!(v["family"], family.as_str());

        if supported {
            assert_eq!(v["note"], Value::Null);
            let by_id = |id: &str| items.iter().find(|item| item["id"] == id).unwrap();
            let bcmath = by_id("bcmath");
            assert_eq!(bcmath["package"], "php8.2-bcmath");
            assert_eq!(bcmath["module"], "bcmath");
            assert_eq!(bcmath["modules"], json!(["bcmath"]));
            assert_eq!(bcmath["installed"], true);
            assert_eq!(bcmath["enabled"], true);
            assert_eq!(bcmath["can_install"], false);
            assert_eq!(bcmath["can_toggle"], true);
            assert_eq!(bcmath["can_remove"], true);

            let curl = by_id("curl");
            assert_eq!(curl["installed"], false, "未在 dpkg 列表里");
            assert_eq!(curl["enabled"], true, "php -m 已加载");
            assert_eq!(curl["can_install"], true);
            assert_eq!(curl["can_toggle"], false);
            assert_eq!(curl["can_remove"], false);

            let mysql = by_id("mysql");
            assert_eq!(mysql["package"], "php8.2-mysql");
            assert_eq!(mysql["module"], "mysqli / pdo_mysql");
            assert_eq!(mysql["modules"], json!(["mysqli", "pdo_mysql"]));
            assert_eq!(mysql["installed"], true);
            assert_eq!(mysql["enabled"], true);

            let opcache = by_id("opcache");
            assert_eq!(opcache["installed"], true);
            assert_eq!(opcache["enabled"], true, "probe 接受 Zend OPcache");
            assert_eq!(opcache["module"], "opcache");

            let zip = by_id("zip");
            assert_eq!(zip["installed"], false);
            assert_eq!(zip["enabled"], false);
            assert_eq!(zip["can_install"], true);
        } else {
            assert!(v["note"].is_string(), "只读发行版必须给出说明：{v}");
            for item in items {
                assert_eq!(item["installed"], Value::Null, "{item}");
                assert!(
                    item["enabled"].is_boolean() || item["enabled"].is_null(),
                    "{item}"
                );
                assert_eq!(item["can_install"], false, "{item}");
                assert_eq!(item["can_toggle"], false, "{item}");
                assert_eq!(item["can_remove"], false, "{item}");
            }
        }

        // 固定 argv、30s/512KiB 包查询与 5s/512KiB php -m，不经 shell。
        let specs = mock.specs();
        let php_spec = specs
            .iter()
            .find(|spec| spec.program == "php8.2")
            .expect("必须调用 php8.2 -m");
        assert_eq!(php_spec.args, vec!["-m"]);
        assert_eq!(php_spec.timeout, Duration::from_secs(5));
        assert_eq!(php_spec.max_output, 512 * 1024);
        if supported {
            let dpkg = specs
                .iter()
                .find(|spec| spec.program == "dpkg-query")
                .expect("Debian/Ubuntu 必须查询 dpkg");
            assert_eq!(dpkg.args, vec!["-W", "-f=${Package}\\n"]);
            assert_eq!(dpkg.timeout, Duration::from_secs(30));
            assert_eq!(dpkg.max_output, 512 * 1024);
            assert_eq!(specs.len(), 2, "只允许两条只读命令：{specs:?}");
        }
        for spec in &specs {
            assert!(
                !matches!(spec.program.as_str(), "sh" | "bash" | "cmd"),
                "不得经过 shell：{spec:?}"
            );
        }
    }

    #[tokio::test]
    async fn php_extension_catalog_route_returns_null_statuses_on_probe_failures() {
        // dpkg 失败 + php -m 没有桩：两者都必须写成 null，接口仍是 200。
        let mock = Arc::new(MockRunner::new().stub_args(
            "dpkg-query",
            &["-W"],
            CmdOutput::fail(1, "dpkg database unavailable"),
        ));
        let (st, _) = authed_state("php-ext-catalog-fail", mock);
        let app = crate::build_router(st);

        let (status, text, v) = get_json(
            &app,
            "/api/runtimes/php/extension-catalog?version=8.2",
            true,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "探测失败不得变成 500：{text}");
        let items = v["items"].as_array().unwrap();
        assert_eq!(items.len(), 10);
        for item in items {
            assert_eq!(item["installed"], Value::Null, "{item}");
            assert_eq!(item["enabled"], Value::Null, "{item}");
            assert_eq!(item["can_install"], false, "{item}");
            assert_eq!(item["can_toggle"], false, "{item}");
            assert_eq!(item["can_remove"], false, "{item}");
        }
        assert!(v["note"].is_string(), "失败原因要写进 note：{v}");
        assert!(
            v["note"].as_str().unwrap().contains("php8.2 -m"),
            "{}",
            v["note"]
        );
    }

    #[tokio::test]
    async fn php_extension_catalog_rejects_invalid_versions_before_any_command() {
        let mock = Arc::new(MockRunner::new());
        let (st, _) = authed_state("php-ext-catalog-invalid", mock.clone());
        let app = crate::build_router(st);
        let long = "9".repeat(4096);
        let cases = vec![
            "/api/runtimes/php/extension-catalog?version=8".to_string(),
            "/api/runtimes/php/extension-catalog?version=8.2.1".to_string(),
            "/api/runtimes/php/extension-catalog?version=../../bin/sh".to_string(),
            "/api/runtimes/php/extension-catalog?version=%20".to_string(),
            "/api/runtimes/php/extension-catalog?version=".to_string(),
            "/api/runtimes/php/extension-catalog".to_string(),
            format!("/api/runtimes/php/extension-catalog?version={long}"),
        ];
        for uri in cases {
            let (status, text, _) = get_json(&app, &uri, true).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}：{text}");
            assert!(!text.contains(&long), "超长输入不得回显：{uri}");
        }
        assert!(
            mock.calls().is_empty(),
            "非法 version 不得调用任何命令：{:?}",
            mock.calls()
        );
    }

    #[tokio::test]
    async fn php_extension_catalog_requires_login() {
        let st = state("php-ext-catalog-auth", Arc::new(MockRunner::new()));
        let app = crate::build_router(st);
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/runtimes/php/extension-catalog?version=8.2")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    fn catalog_os(id: &str, likes: &str) -> OsRelease {
        OsRelease::parse(&format!(
            "ID={id}\nVERSION_ID=\"12\"\nID_LIKE=\"{likes}\"\nPRETTY_NAME=\"{id} 12\"\n"
        ))
    }

    #[test]
    fn php_extension_catalog_view_computes_can_flags_from_probes() {
        let os = catalog_os("debian", "");
        let installed: BTreeSet<String> = ["php8.2-bcmath", "php8.2-mysql"]
            .into_iter()
            .map(str::to_string)
            .collect();
        let v = extension_catalog_view(
            &os,
            "8.2",
            Some(&installed),
            Some("[PHP Modules]\nbcmath\nmysqli\n"),
            Vec::new(),
        );
        assert_eq!(v["family"], "debian");
        assert_eq!(v["supported"], true);
        assert_eq!(v["note"], Value::Null);
        let items = v["items"].as_array().unwrap();
        let by_id = |id: &str| items.iter().find(|item| item["id"] == id).unwrap();

        let bcmath = by_id("bcmath");
        assert_eq!(bcmath["installed"], true);
        assert_eq!(bcmath["enabled"], true);
        assert_eq!(bcmath["can_install"], false);
        assert_eq!(bcmath["can_toggle"], true);
        assert_eq!(bcmath["can_remove"], true);

        let mysql = by_id("mysql");
        assert_eq!(mysql["installed"], true);
        assert_eq!(mysql["enabled"], true);
        assert_eq!(mysql["can_toggle"], true);

        let gd = by_id("gd");
        assert_eq!(gd["installed"], false);
        assert_eq!(gd["enabled"], false);
        assert_eq!(gd["can_install"], true);
        assert_eq!(gd["can_toggle"], false);
        assert_eq!(gd["can_remove"], false);

        // enabled 未知时 can_* 仍只看 installed。
        let v = extension_catalog_view(&os, "8.2", Some(&installed), None, Vec::new());
        assert_eq!(v["items"][0]["enabled"], Value::Null);
        assert_eq!(v["items"][0]["can_toggle"], true);
    }

    #[test]
    fn php_extension_catalog_view_is_read_only_on_rhel_and_unknown() {
        let rhel = catalog_os("rocky", "rhel centos fedora");
        let v = extension_catalog_view(&rhel, "8.2", None, None, Vec::new());
        assert_eq!(v["family"], "rhel");
        assert_eq!(v["supported"], false);
        assert!(
            v["note"].as_str().unwrap().contains("只读"),
            "{}",
            v["note"]
        );
        for item in v["items"].as_array().unwrap() {
            assert_eq!(item["installed"], Value::Null, "RHEL 不猜包状态：{item}");
            assert_eq!(
                item["package"].as_str().unwrap(),
                format!("php-{}", item["id"].as_str().unwrap()),
                "RHEL 不展示版本化包名：{item}"
            );
            assert_eq!(item["can_install"], false, "{item}");
            assert_eq!(item["can_toggle"], false, "{item}");
            assert_eq!(item["can_remove"], false, "{item}");
        }

        let unknown = catalog_os("alpine", "");
        let v = extension_catalog_view(&unknown, "8.2", None, None, Vec::new());
        assert_eq!(v["family"], "unknown");
        assert_eq!(v["supported"], false);
        assert!(
            v["note"].as_str().unwrap().contains("未知发行版"),
            "{}",
            v["note"]
        );
        for item in v["items"].as_array().unwrap() {
            assert_eq!(item["installed"], Value::Null);
            assert_eq!(item["can_install"], false);
        }
    }
}
