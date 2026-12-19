//! 类型化的 Docker CLI 只读查询层。
//!
//! 没有 HTTP 客户端、没有 socket、没有 shell：所有交互都是
//! `CommandRunner::exec(CmdSpec)` 的一个 argv 数组加一个超时（ADR-015 决策一）。
//! 容器名、镜像引用、项目名都先过 newtype，非法输入在解析期就被拒绝。
//!
//! 这个 crate 不知道「面板」「剧本」「Agent」，只依赖 `zaobot-tools` 的 runner；
//! 也不依赖 `crates/discover`——`bin` 固定是 `"docker"`，能不能用由
//! `detect()` 跑 `docker --version` 判定。
//!
//! 除 `env_count` 外，环境变量的值永远不会离开这个 crate。

pub mod error;
pub mod parse;
pub mod types;

pub use error::DockerError;
pub use types::{
    ComposeProject, Container, ContainerDetail, ContainerLogInfo, ContainerName, ContainerStats,
    DaemonInfo, DfEntry, DfReport, Image, ImageId, ImageRef, MountInfo, Network, NetworkName,
    PortBinding, ProjectName, ResourceUsage, Volume, VolumeName,
};

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use zaobot_tools::{CmdOutput, CmdSpec, CommandRunner};

/// 单次查询的输出上限：512 KB（ADR-015 决策四）。超限的截断由 runner 负责，
/// 它会在 stdout 末尾追加一行「…（输出被截断，原始 N 字节）」；本 crate
/// 不自己截断、也不解析这一行。
pub const MAX_OUTPUT: usize = 512 * 1024;

/// compose 项目日志的上限：256 KiB。编排工作台里只是一栏，比单容器日志
/// 更紧；截断提示同样由 runner 追加，原样返回。
const COMPOSE_LOGS_MAX_OUTPUT: usize = 256 * 1024;

/// `docker ps` 等列表命令的一行一个 JSON。
const DOCKER_FORMAT: &str = "{{json .}}";

/// 卷 / 网络占用关系的固定格式：容器名、挂载来源、网络名，tab 分隔。
const RESOURCE_USAGE_FORMAT: &str = "{{.Names}}\t{{.Mounts}}\t{{.Networks}}";

const QUERY_TIMEOUT: Duration = Duration::from_secs(10);
/// `system df` 要扫全部层，慢；ADR-015 给 30 秒。
const DF_TIMEOUT: Duration = Duration::from_secs(30);
/// `stats --no-stream` 要采样两次。
const STATS_TIMEOUT: Duration = Duration::from_secs(20);
const LOGS_TIMEOUT: Duration = Duration::from_secs(10);

/// 目录来源最多看 500 个直接子项。项目数远小于这个数；上限只是防止有人在
/// compose 根下塞进几十万个目录时把接口拖住。
const MAX_COMPOSE_DIRS: usize = 500;

/// 扫描 `<compose_root>` 的直接子项，找出面板登记过的项目。
///
/// 只认同时满足这些条件的目录：
/// - 是真实目录（`symlink_metadata`，软链目录不算）
/// - 目录名通过 `ProjectName::parse`
/// - 目录内有无符号链接的普通文件 `compose.yaml`
///
/// `compose_root` 不存在或读不了时当作没有——第二来源不能把整个接口弄失败，
/// 只留一条 warn。读目录是同步 IO，条目很少，直接做。
fn compose_dir_sources(zaobot_compose_root: &str) -> Vec<ProjectName> {
    let entries = match std::fs::read_dir(Path::new(zaobot_compose_root)) {
        Ok(entries) => entries,
        Err(err) => {
            tracing::warn!(
                root = zaobot_compose_root,
                %err,
                "读取 compose 根失败，项目清单只含容器标签来源"
            );
            return Vec::new();
        }
    };

    let mut out = Vec::new();
    for entry in entries.flatten().take(MAX_COMPOSE_DIRS) {
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.is_dir() {
            continue;
        }
        let Some(raw) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let Ok(name) = ProjectName::parse(raw) else {
            continue;
        };
        let Ok(yaml) = std::fs::symlink_metadata(path.join("compose.yaml")) else {
            continue;
        };
        if !yaml.is_file() {
            continue;
        }
        out.push(name);
    }
    out
}

/// 读 `/etc/docker/daemon.json` 的 `registry-mirrors`（只读，不写宿主配置）。
/// 文件不存在、读不了或格式不对 → 空数组，不报错也不返回任何凭据。
pub fn read_registry_mirrors(path: &Path) -> Vec<String> {
    match std::fs::read_to_string(path) {
        Ok(text) => parse::parse_registry_mirrors(&text),
        Err(_) => Vec::new(),
    }
}

/// `docker login` / `docker logout` 的调用上限。
///
/// 登录要访问 registry（可能跨公网、等 2FA/限流），给 30 秒；输出只有几行
/// 状态文本，64 KiB 足够，同时保证失败时不会把整段无关输出带回响应。
const AUTH_TIMEOUT: Duration = Duration::from_secs(30);
const AUTH_MAX_OUTPUT: usize = 64 * 1024;

/// 一个 docker CLI 客户端。
pub struct DockerClient {
    runner: Arc<dyn CommandRunner>,
    /// 探测到的二进制。本 crate 固定用 `"docker"`，保留字段是为了
    /// 以后支持非标准安装路径时不用改所有调用点。
    bin: String,
}

impl DockerClient {
    /// 探测 docker。`docker --version` 跑不起来就是 `NotInstalled`，不 panic。
    pub async fn detect(runner: Arc<dyn CommandRunner>) -> Result<Self, DockerError> {
        let client = Self {
            runner,
            bin: "docker".to_string(),
        };
        match client
            .exec(vec!["--version".to_string()], QUERY_TIMEOUT)
            .await
        {
            Ok(_) => Ok(client),
            Err(_) => Err(DockerError::NotInstalled),
        }
    }

    /// `docker --version` 的完整输出（已去掉首尾空白）。
    pub async fn version(&self) -> Result<String, DockerError> {
        let out = self
            .exec(vec!["--version".to_string()], QUERY_TIMEOUT)
            .await?;
        Ok(out.stdout.trim().to_string())
    }

    /// `docker login <host> --username <username> --password-stdin`。
    ///
    /// **口令只走 stdin**（末尾补一个换行，符合 `--password-stdin` 的约定），
    /// argv 固定且不含口令；host / username 的合法性由调用方在进入这里之前
    /// 校验。没有 shell，非零退出按 docker 的 stderr 分类。
    pub async fn login(
        &self,
        host: &str,
        username: &str,
        password: &str,
    ) -> Result<(), DockerError> {
        let spec = CmdSpec::new(self.bin.clone())
            .args(vec![
                "login".to_string(),
                host.to_string(),
                "--username".to_string(),
                username.to_string(),
                "--password-stdin".to_string(),
            ])
            .stdin(format!("{password}\n").into_bytes())
            .timeout(AUTH_TIMEOUT)
            .max_output(AUTH_MAX_OUTPUT);
        match self.runner.exec(spec).await {
            Ok(out) if out.success() => Ok(()),
            Ok(out) => Err(DockerError::from_stderr(out.code, &out.stderr)),
            Err(err) => Err(DockerError::from_tool_error(err)),
        }
    }

    /// `docker logout <host>`：让 docker CLI 删除该 registry 的本地凭据。
    /// argv 固定，不需要 stdin。
    pub async fn logout(&self, host: &str) -> Result<(), DockerError> {
        let spec = CmdSpec::new(self.bin.clone())
            .args(vec!["logout".to_string(), host.to_string()])
            .timeout(AUTH_TIMEOUT)
            .max_output(AUTH_MAX_OUTPUT);
        match self.runner.exec(spec).await {
            Ok(out) if out.success() => Ok(()),
            Ok(out) => Err(DockerError::from_stderr(out.code, &out.stderr)),
            Err(err) => Err(DockerError::from_tool_error(err)),
        }
    }

    pub async fn list_containers(&self, all: bool) -> Result<Vec<Container>, DockerError> {
        let mut args = vec!["ps".to_string()];
        if all {
            args.push("-a".to_string());
        }
        args.push("--format".to_string());
        args.push(DOCKER_FORMAT.to_string());
        let out = self.exec(args, QUERY_TIMEOUT).await?;
        parse::parse_containers(&out.stdout)
    }

    pub async fn inspect(&self, name: &ContainerName) -> Result<ContainerDetail, DockerError> {
        let out = self
            .exec(
                vec!["inspect".to_string(), name.as_str().to_string()],
                QUERY_TIMEOUT,
            )
            .await?;
        parse::parse_inspect(&out.stdout)
    }

    pub async fn stats(&self, name: &ContainerName) -> Result<ContainerStats, DockerError> {
        let out = self
            .exec(
                vec![
                    "stats".to_string(),
                    "--no-stream".to_string(),
                    "--format".to_string(),
                    DOCKER_FORMAT.to_string(),
                    name.as_str().to_string(),
                ],
                STATS_TIMEOUT,
            )
            .await?;
        parse::parse_stats(&out.stdout)
    }

    /// 日志原样返回。runner 超限时追加的截断提示也原样交给上层展示——
    /// 这里不解析、不二次截断。
    pub async fn logs(&self, name: &ContainerName, tail: u32) -> Result<String, DockerError> {
        let out = self
            .exec(
                vec![
                    "logs".to_string(),
                    "--tail".to_string(),
                    tail.to_string(),
                    "--timestamps".to_string(),
                    name.as_str().to_string(),
                ],
                LOGS_TIMEOUT,
            )
            .await?;
        Ok(out.stdout)
    }

    /// 容器的日志驱动与日志文件路径。日志中心的「清空容器日志」靠它判断
    /// 是不是 `json-file`、以及要截断哪个文件。
    ///
    /// 两个字段用 tab 分隔，argv 固定；容器名在进入这里之前已过 `ContainerName`。
    pub async fn log_info(&self, name: &ContainerName) -> Result<ContainerLogInfo, DockerError> {
        let out = self
            .exec(
                vec![
                    "inspect".to_string(),
                    "--format".to_string(),
                    "{{.HostConfig.LogConfig.Type}}\t{{.LogPath}}".to_string(),
                    name.as_str().to_string(),
                ],
                QUERY_TIMEOUT,
            )
            .await?;
        parse::parse_log_info(&out.stdout)
    }

    pub async fn list_images(&self) -> Result<Vec<Image>, DockerError> {
        let out = self
            .exec(
                vec![
                    "image".to_string(),
                    "ls".to_string(),
                    "--format".to_string(),
                    DOCKER_FORMAT.to_string(),
                ],
                QUERY_TIMEOUT,
            )
            .await?;
        parse::parse_images(&out.stdout)
    }

    pub async fn list_volumes(&self) -> Result<Vec<Volume>, DockerError> {
        let out = self
            .exec(
                vec![
                    "volume".to_string(),
                    "ls".to_string(),
                    "--format".to_string(),
                    DOCKER_FORMAT.to_string(),
                ],
                QUERY_TIMEOUT,
            )
            .await?;
        parse::parse_volumes(&out.stdout)
    }

    pub async fn list_networks(&self) -> Result<Vec<Network>, DockerError> {
        let out = self
            .exec(
                vec![
                    "network".to_string(),
                    "ls".to_string(),
                    "--format".to_string(),
                    DOCKER_FORMAT.to_string(),
                ],
                QUERY_TIMEOUT,
            )
            .await?;
        parse::parse_networks(&out.stdout)
    }

    /// 命名卷与网络被哪些容器使用（**含已停止容器**：`ps -a`）。
    ///
    /// 固定 argv，无用户输入拼进格式化模板。`.Mounts` 里的 bind 源是宿主
    /// 路径，不会匹配卷名；调用方仍需按 `volume ls` / `network ls` 的实际
    /// 清单过滤，避免把容器侧的孤儿名字当成存在的对象。
    pub async fn container_resources(&self) -> Result<ResourceUsage, DockerError> {
        let out = self
            .exec(
                vec![
                    "ps".to_string(),
                    "-a".to_string(),
                    "--format".to_string(),
                    RESOURCE_USAGE_FORMAT.to_string(),
                ],
                QUERY_TIMEOUT,
            )
            .await?;
        Ok(parse::parse_resource_usage(&out.stdout))
    }

    /// `docker info` 的只读摘要（版本、存储驱动、日志驱动、cgroup 驱动）。
    ///
    /// 用 `--format '{{json .}}'`：结构化输出比解析人类可读的 INFO 列表稳定。
    /// daemon 可达性由这个调用本身暴露（连不上会得到 `DaemonUnavailable`）。
    pub async fn daemon_info(&self) -> Result<DaemonInfo, DockerError> {
        let out = self
            .exec(
                vec![
                    "info".to_string(),
                    "--format".to_string(),
                    DOCKER_FORMAT.to_string(),
                ],
                QUERY_TIMEOUT,
            )
            .await?;
        Ok(parse::parse_daemon_info(&out.stdout))
    }

    pub async fn system_df(&self) -> Result<DfReport, DockerError> {
        let out = self
            .exec(
                vec![
                    "system".to_string(),
                    "df".to_string(),
                    "--format".to_string(),
                    DOCKER_FORMAT.to_string(),
                ],
                DF_TIMEOUT,
            )
            .await?;
        parse::parse_df(&out.stdout)
    }

    /// compose 项目清单。两个来源：容器标签（第一来源）与面板目录
    /// `<compose_root>/<name>/compose.yaml`（第二来源，见 ADR-015 决策三）。
    /// 标签来源优先；`zaobot_compose_root` 同时用于判定 managed。
    pub async fn compose_projects(
        &self,
        zaobot_compose_root: &str,
    ) -> Result<Vec<ComposeProject>, DockerError> {
        let containers = self.list_containers(true).await?;
        let from_labels = parse::aggregate_compose(&containers, zaobot_compose_root);
        let from_dirs = compose_dir_sources(zaobot_compose_root);
        Ok(parse::merge_compose_sources(
            from_labels,
            from_dirs,
            zaobot_compose_root,
        ))
    }

    /// compose 项目的聚合日志：固定 argv
    /// `docker compose -p <name> logs --no-color --tail <N>`，不经 shell。
    /// `--no-color` 防止 ANSI 转义混进响应；输出上限固定 256 KiB。
    pub async fn compose_logs(&self, name: &ProjectName, tail: u32) -> Result<String, DockerError> {
        let out = self
            .exec_with_limit(
                vec![
                    "compose".to_string(),
                    "-p".to_string(),
                    name.as_str().to_string(),
                    "logs".to_string(),
                    "--no-color".to_string(),
                    "--tail".to_string(),
                    tail.to_string(),
                ],
                LOGS_TIMEOUT,
                COMPOSE_LOGS_MAX_OUTPUT,
            )
            .await?;
        Ok(out.stdout)
    }

    /// 统一出口：argv、超时、上限只在这一处拼。
    async fn exec(&self, args: Vec<String>, timeout: Duration) -> Result<CmdOutput, DockerError> {
        self.exec_with_limit(args, timeout, MAX_OUTPUT).await
    }

    /// 同 [`Self::exec`]，但输出上限由调用方指定（compose 项目日志 256 KiB）。
    async fn exec_with_limit(
        &self,
        args: Vec<String>,
        timeout: Duration,
        max_output: usize,
    ) -> Result<CmdOutput, DockerError> {
        let spec = CmdSpec::new(self.bin.clone())
            .args(args)
            .timeout(timeout)
            .max_output(max_output);
        match self.runner.exec(spec).await {
            Ok(out) if out.success() => Ok(out),
            Ok(out) => Err(DockerError::from_stderr(out.code, &out.stderr)),
            Err(err) => Err(DockerError::from_tool_error(err)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zaobot_tools::MockRunner;

    fn client(mock: &Arc<MockRunner>) -> DockerClient {
        DockerClient {
            runner: mock.clone(),
            bin: "docker".into(),
        }
    }

    fn container_line(name: &str, project: Option<&str>) -> String {
        let labels = project
            .map(|p| {
                format!(
                    "com.docker.compose.project={p},com.docker.compose.service=svc,com.docker.compose.project.working_dir=/var/lib/zaobot/compose/{p}"
                )
            })
            .unwrap_or_default();
        format!(
            r#"{{"Names":"{name}","Image":"img","State":"running","Status":"Up","Ports":"","CreatedAt":"now","Labels":"{labels}"}}"#
        )
    }

    fn container_line_at(name: &str, project: &str, working_dir: &str) -> String {
        // Windows 的临时目录带反斜杠；直接拼进 JSON 会变成非法转义。
        let working_dir = working_dir.replace('\\', "\\\\");
        format!(
            r#"{{"Names":"{name}","Image":"img","State":"running","Status":"Up","Ports":"","CreatedAt":"now","Labels":"com.docker.compose.project={project},com.docker.compose.service=svc,com.docker.compose.project.working_dir={working_dir}"}}"#
        )
    }

    fn temp_compose_root(tag: &str) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!(
            "zaobot-docker-compose-{tag}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        root
    }

    fn make_project_dir(root: &Path, name: &str) {
        let dir = root.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("compose.yaml"), "services: {}\n").unwrap();
    }

    #[tokio::test]
    async fn detect_succeeds_when_version_works() {
        let mock = Arc::new(MockRunner::new().stub_args(
            "docker",
            &["--version"],
            CmdOutput::ok("Docker version 27.3.1, build abc\n"),
        ));
        assert!(DockerClient::detect(mock.clone()).await.is_ok());
        let specs = mock.specs();
        assert_eq!(specs[0].args, vec!["--version"]);
        assert_eq!(specs[0].timeout, Duration::from_secs(10));
        assert_eq!(specs[0].max_output, MAX_OUTPUT);
    }

    #[tokio::test]
    async fn detect_failure_is_not_installed() {
        // 没有给 docker 打桩：执行器给 Unavailable。
        let mock = Arc::new(MockRunner::new());
        assert!(matches!(
            DockerClient::detect(mock).await,
            Err(DockerError::NotInstalled)
        ));

        let mock = Arc::new(MockRunner::new().stub_args(
            "docker",
            &["--version"],
            CmdOutput::fail(127, "docker: command not found"),
        ));
        assert!(matches!(
            DockerClient::detect(mock).await,
            Err(DockerError::NotInstalled)
        ));
    }

    #[tokio::test]
    async fn version_returns_trimmed_text() {
        let mock = Arc::new(MockRunner::new().stub_args(
            "docker",
            &["--version"],
            CmdOutput::ok("Docker version 27.3.1, build abc\n"),
        ));
        let client = client(&mock);
        assert_eq!(
            client.version().await.unwrap(),
            "Docker version 27.3.1, build abc"
        );
    }

    #[tokio::test]
    async fn login_puts_password_only_on_stdin() {
        let mock = Arc::new(MockRunner::new().stub_args(
            "docker",
            &["login"],
            CmdOutput::ok("Login Succeeded\n"),
        ));
        let client = client(&mock);
        client
            .login("registry.example.com:5000", "deploy", "p@ss w0rd!\n?")
            .await
            .unwrap();

        let specs = mock.specs();
        assert_eq!(specs.len(), 1);
        assert_eq!(
            specs[0].args,
            vec![
                "login",
                "registry.example.com:5000",
                "--username",
                "deploy",
                "--password-stdin",
            ]
        );
        assert!(
            specs[0].args.iter().all(|arg| !arg.contains("p@ss w0rd")),
            "口令不能出现在 argv：{:?}",
            specs[0].args
        );
        assert_eq!(
            specs[0].stdin.as_deref(),
            Some(b"p@ss w0rd!\n?\n".as_slice()),
            "stdin 必须恰好是口令 + 一个换行"
        );
        assert_eq!(specs[0].timeout, Duration::from_secs(30));
        assert_eq!(specs[0].max_output, AUTH_MAX_OUTPUT);
    }

    #[tokio::test]
    async fn login_failure_maps_to_bounded_docker_error_without_password() {
        let mock = Arc::new(MockRunner::new().stub_args(
            "docker",
            &["login"],
            CmdOutput::fail(
                1,
                "Error response from daemon: unauthorized: incorrect username or password\n",
            ),
        ));
        let client = client(&mock);
        let err = client
            .login("ghcr.io", "deploy", "do-not-leak-me")
            .await
            .unwrap_err();
        match &err {
            DockerError::Command { code, stderr } => {
                assert_eq!(*code, 1);
                assert!(stderr.contains("unauthorized"), "{stderr}");
            }
            other => panic!("应归类为 Command：{other:?}"),
        }
        assert!(!err.to_string().contains("do-not-leak-me"));
    }

    #[tokio::test]
    async fn logout_uses_fixed_argv_without_stdin() {
        let mock = Arc::new(MockRunner::new().stub_args(
            "docker",
            &["logout"],
            CmdOutput::ok("Removing login credentials for ghcr.io\n"),
        ));
        let client = client(&mock);
        client.logout("ghcr.io:5000").await.unwrap();

        let specs = mock.specs();
        assert_eq!(specs.len(), 1);
        assert_eq!(specs[0].args, vec!["logout", "ghcr.io:5000"]);
        assert!(specs[0].stdin.is_none(), "logout 不喂 stdin");
        assert_eq!(specs[0].timeout, Duration::from_secs(30));
        assert_eq!(specs[0].max_output, AUTH_MAX_OUTPUT);
    }

    #[tokio::test]
    async fn logout_failure_is_reported() {
        let mock = Arc::new(MockRunner::new().stub_args(
            "docker",
            &["logout"],
            CmdOutput::fail(1, "error logging out: permission denied"),
        ));
        let client = client(&mock);
        assert!(client.logout("ghcr.io").await.is_err());
    }

    #[tokio::test]
    async fn list_containers_uses_expected_argv() {
        let mock = Arc::new(MockRunner::new().stub_args(
            "docker",
            &["ps"],
            CmdOutput::ok(format!("{}\n", container_line("web-1", None))),
        ));
        let client = client(&mock);
        let list = client.list_containers(false).await.unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, "web-1");

        let specs = mock.specs();
        assert_eq!(specs[0].args, vec!["ps", "--format", "{{json .}}"]);
        assert_eq!(specs[0].program, "docker");
        assert_eq!(specs[0].timeout, Duration::from_secs(10));
        assert_eq!(specs[0].max_output, MAX_OUTPUT);
    }

    #[tokio::test]
    async fn list_containers_all_adds_dash_a() {
        let mock = Arc::new(MockRunner::new().stub_args("docker", &["ps"], CmdOutput::ok("")));
        let client = client(&mock);
        client.list_containers(true).await.unwrap();
        assert_eq!(
            mock.specs()[0].args,
            vec!["ps", "-a", "--format", "{{json .}}"]
        );
    }

    #[tokio::test]
    async fn inspect_passes_name_as_separate_argv() {
        let mock = Arc::new(MockRunner::new().stub_args(
            "docker",
            &["inspect"],
            CmdOutput::ok(r#"[{"Id":"abc","Name":"/web-1","Config":{"Image":"img"}}]"#),
        ));
        let client = client(&mock);
        let name = ContainerName::parse("web-1").unwrap();
        let detail = client.inspect(&name).await.unwrap();
        assert_eq!(detail.id, "abc");
        assert_eq!(detail.name, "web-1");

        let spec = &mock.specs()[0];
        assert_eq!(spec.args, vec!["inspect", "web-1"]);
        assert_eq!(spec.timeout, Duration::from_secs(10));
        assert_eq!(spec.max_output, MAX_OUTPUT);
    }

    #[tokio::test]
    async fn stats_uses_twenty_second_timeout() {
        let mock = Arc::new(MockRunner::new().stub_args(
            "docker",
            &["stats"],
            CmdOutput::ok(r#"{"CPUPerc":"0.12%","PIDs":"12"}"#),
        ));
        let client = client(&mock);
        let name = ContainerName::parse("web-1").unwrap();
        let stats = client.stats(&name).await.unwrap();
        assert_eq!(stats.cpu_percent, Some(0.12));

        let spec = &mock.specs()[0];
        assert_eq!(
            spec.args,
            vec!["stats", "--no-stream", "--format", "{{json .}}", "web-1"]
        );
        assert_eq!(spec.timeout, Duration::from_secs(20));
        assert_eq!(spec.max_output, MAX_OUTPUT);
    }

    #[tokio::test]
    async fn logs_returns_stdout_verbatim() {
        let raw = "2024-05-01T10:00:00Z line one\n…（输出被截断，原始 900000 字节）";
        let mock = Arc::new(MockRunner::new().stub_args("docker", &["logs"], CmdOutput::ok(raw)));
        let client = client(&mock);
        let name = ContainerName::parse("web-1").unwrap();
        assert_eq!(client.logs(&name, 200).await.unwrap(), raw);

        let spec = &mock.specs()[0];
        assert_eq!(
            spec.args,
            vec!["logs", "--tail", "200", "--timestamps", "web-1"]
        );
        assert_eq!(spec.timeout, Duration::from_secs(10));
        assert_eq!(spec.max_output, MAX_OUTPUT);
    }

    #[tokio::test]
    async fn log_info_uses_fixed_inspect_format() {
        let mock = Arc::new(MockRunner::new().stub_args(
            "docker",
            &["inspect"],
            CmdOutput::ok("json-file\t/var/lib/docker/containers/abc/abc-json.log\n"),
        ));
        let client = client(&mock);
        let name = ContainerName::parse("web-1").unwrap();
        let info = client.log_info(&name).await.unwrap();
        assert_eq!(info.driver, "json-file");
        assert_eq!(
            info.path.as_deref(),
            Some("/var/lib/docker/containers/abc/abc-json.log")
        );

        let spec = &mock.specs()[0];
        assert_eq!(
            spec.args,
            vec![
                "inspect",
                "--format",
                "{{.HostConfig.LogConfig.Type}}\t{{.LogPath}}",
                "web-1"
            ]
        );
        assert_eq!(spec.timeout, Duration::from_secs(10));
        assert_eq!(spec.max_output, MAX_OUTPUT);
    }

    #[tokio::test]
    async fn log_info_without_a_path_yields_none() {
        let mock = Arc::new(MockRunner::new().stub_args(
            "docker",
            &["inspect"],
            CmdOutput::ok("local\t\n"),
        ));
        let client = client(&mock);
        let name = ContainerName::parse("web-1").unwrap();
        let info = client.log_info(&name).await.unwrap();
        assert_eq!(info.driver, "local");
        assert!(info.path.is_none());
    }

    #[tokio::test]
    async fn image_volume_network_and_df_calls_have_correct_limits() {
        let mock = Arc::new(
            MockRunner::new()
                .stub_args("docker", &["image"], CmdOutput::ok(""))
                .stub_args("docker", &["volume"], CmdOutput::ok(""))
                .stub_args("docker", &["network"], CmdOutput::ok(""))
                .stub_args(
                    "docker",
                    &["system", "df"],
                    CmdOutput::ok(r#"{"Type":"Images","TotalCount":"1","Size":"0B"}"#),
                ),
        );
        let client = client(&mock);
        assert!(client.list_images().await.unwrap().is_empty());
        assert!(client.list_volumes().await.unwrap().is_empty());
        assert!(client.list_networks().await.unwrap().is_empty());
        assert_eq!(client.system_df().await.unwrap().entries.len(), 1);

        let specs = mock.specs();
        assert_eq!(specs.len(), 4);
        assert_eq!(specs[0].args, vec!["image", "ls", "--format", "{{json .}}"]);
        assert_eq!(
            specs[1].args,
            vec!["volume", "ls", "--format", "{{json .}}"]
        );
        assert_eq!(
            specs[2].args,
            vec!["network", "ls", "--format", "{{json .}}"]
        );
        assert_eq!(
            specs[3].args,
            vec!["system", "df", "--format", "{{json .}}"]
        );
        for spec in &specs[..3] {
            assert_eq!(spec.timeout, Duration::from_secs(10));
            assert_eq!(spec.max_output, MAX_OUTPUT);
        }
        assert_eq!(specs[3].timeout, Duration::from_secs(30));
        assert_eq!(specs[3].max_output, MAX_OUTPUT);
    }

    #[tokio::test]
    async fn container_resources_uses_fixed_all_containers_format() {
        let stdout = concat!(
            "web-1\tdata\tbridge,frontend\n",
            "old-1\tdata,logs\tfrontend\n",
            "broken line without tabs\n",
        );
        let mock = Arc::new(MockRunner::new().stub_args("docker", &["ps"], CmdOutput::ok(stdout)));
        let client = client(&mock);
        let usage = client.container_resources().await.unwrap();
        assert_eq!(usage.volumes["data"], vec!["old-1", "web-1"]);
        assert_eq!(usage.volumes["logs"], vec!["old-1"]);
        assert_eq!(usage.networks["frontend"], vec!["old-1", "web-1"]);

        let spec = &mock.specs()[0];
        assert_eq!(
            spec.args,
            vec![
                "ps",
                "-a",
                "--format",
                "{{.Names}}\t{{.Mounts}}\t{{.Networks}}"
            ]
        );
        assert_eq!(spec.timeout, Duration::from_secs(10));
        assert_eq!(spec.max_output, MAX_OUTPUT);
    }

    #[tokio::test]
    async fn compose_projects_reads_all_containers() {
        let stdout = format!(
            "{}\n{}\n",
            container_line("shop-web-1", Some("shop")),
            container_line("ext-db-1", Some("ext")),
        );
        // 外部项目的工作目录不在面板根下；把它改成 /srv 才能验证 managed。
        let stdout = stdout.replace(
            "com.docker.compose.project.working_dir=/var/lib/zaobot/compose/ext",
            "com.docker.compose.project.working_dir=/srv/ext",
        );
        let mock = Arc::new(MockRunner::new().stub_args("docker", &["ps"], CmdOutput::ok(stdout)));
        let client = client(&mock);
        let projects = client
            .compose_projects("/var/lib/zaobot/compose")
            .await
            .unwrap();
        assert_eq!(projects.len(), 2);
        let shop = projects.iter().find(|p| p.name.as_str() == "shop").unwrap();
        assert!(shop.managed);
        let ext = projects.iter().find(|p| p.name.as_str() == "ext").unwrap();
        assert!(!ext.managed);

        let spec = &mock.specs()[0];
        assert_eq!(spec.args, vec!["ps", "-a", "--format", "{{json .}}"]);
        assert_eq!(spec.timeout, Duration::from_secs(10));
    }

    #[tokio::test]
    async fn compose_projects_includes_stopped_zaobot_projects_from_directories() {
        let root = temp_compose_root("dirs");
        make_project_dir(&root, "shop");
        // 没有 compose.yaml、名字不合规的目录都不算项目。
        std::fs::create_dir_all(root.join("empty")).unwrap();
        make_project_dir(&root, "Bad Name");

        let mock = Arc::new(MockRunner::new().stub_args("docker", &["ps"], CmdOutput::ok("")));
        let client = client(&mock);
        let projects = client
            .compose_projects(root.to_str().unwrap())
            .await
            .unwrap();

        assert_eq!(projects.len(), 1);
        let shop = &projects[0];
        assert_eq!(shop.name.as_str(), "shop");
        assert!(shop.managed, "面板目录里的项目是自管的");
        assert_eq!(shop.container_count, 0);
        assert_eq!(shop.running_count, 0);
        assert!(shop.services.is_empty());
        let expected_file = format!("{}/shop/compose.yaml", root.display());
        assert_eq!(shop.file.as_deref(), Some(expected_file.as_str()));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn compose_projects_merge_keeps_one_row_when_labels_and_directory_agree() {
        let root = temp_compose_root("merge");
        make_project_dir(&root, "shop");
        let dir = root.join("shop");
        let line = container_line_at("shop-web-1", "shop", dir.to_str().unwrap());
        let mock = Arc::new(MockRunner::new().stub_args("docker", &["ps"], CmdOutput::ok(line)));
        let client = client(&mock);
        let projects = client
            .compose_projects(root.to_str().unwrap())
            .await
            .unwrap();

        assert_eq!(projects.len(), 1, "同名项目只能出现一条");
        assert!(projects[0].managed);
        assert_eq!(projects[0].container_count, 1, "计数来自标签来源");
        assert_eq!(projects[0].services, vec!["svc"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn compose_projects_without_a_root_equals_label_source_only() {
        let root = temp_compose_root("missing");
        assert!(!root.exists(), "这个用例要的是「根不存在」");
        let line = container_line_at("shop-web-1", "shop", root.join("shop").to_str().unwrap());
        let mock = Arc::new(MockRunner::new().stub_args(
            "docker",
            &["ps"],
            CmdOutput::ok(format!("{line}\n")),
        ));
        let client = client(&mock);
        let projects = client
            .compose_projects(root.to_str().unwrap())
            .await
            .unwrap();
        assert_eq!(projects.len(), 1);
        assert_eq!(projects[0].name.as_str(), "shop");
        assert!(projects[0].managed);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn compose_projects_ignores_symlinked_directories_and_yaml_files() {
        let root = temp_compose_root("links");
        let outside = temp_compose_root("links-outside");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("compose.yaml"), "services: {}\n").unwrap();

        // 软链目录：不跟随
        std::os::unix::fs::symlink(&outside, root.join("linked-dir")).unwrap();
        // 目录是真的，但 compose.yaml 是软链：不算
        let yaml_link_dir = root.join("linked-yaml");
        std::fs::create_dir_all(&yaml_link_dir).unwrap();
        std::os::unix::fs::symlink(
            outside.join("compose.yaml"),
            yaml_link_dir.join("compose.yaml"),
        )
        .unwrap();
        // 正常目录作为对照
        make_project_dir(&root, "real");

        let mock = Arc::new(MockRunner::new().stub_args("docker", &["ps"], CmdOutput::ok("")));
        let client = client(&mock);
        let projects = client
            .compose_projects(root.to_str().unwrap())
            .await
            .unwrap();
        let names: Vec<&str> = projects.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, vec!["real"]);
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
    }

    #[tokio::test]
    async fn compose_logs_uses_fixed_argv_and_256k_output_cap() {
        let raw = "web-1  | listening on :8000\ndb-1  | ready\n";
        let mock =
            Arc::new(MockRunner::new().stub_args("docker", &["compose"], CmdOutput::ok(raw)));
        let client = client(&mock);
        let name = ProjectName::parse("shop").unwrap();
        assert_eq!(client.compose_logs(&name, 200).await.unwrap(), raw);

        let spec = &mock.specs()[0];
        assert_eq!(spec.program, "docker");
        assert_eq!(
            spec.args,
            vec![
                "compose",
                "-p",
                "shop",
                "logs",
                "--no-color",
                "--tail",
                "200"
            ]
        );
        assert_eq!(spec.timeout, Duration::from_secs(10));
        assert_eq!(spec.max_output, COMPOSE_LOGS_MAX_OUTPUT);
    }

    #[tokio::test]
    async fn compose_logs_maps_daemon_unavailable() {
        let mock = Arc::new(MockRunner::new().stub_args(
            "docker",
            &["compose"],
            CmdOutput::fail(
                1,
                "Cannot connect to the Docker daemon at unix:///var/run/docker.sock. Is the docker daemon running?",
            ),
        ));
        let client = client(&mock);
        let name = ProjectName::parse("shop").unwrap();
        assert!(matches!(
            client.compose_logs(&name, 20).await,
            Err(DockerError::DaemonUnavailable(_))
        ));
    }

    #[tokio::test]
    async fn daemon_info_uses_json_format_and_parses_fields() {
        let mock = Arc::new(MockRunner::new().stub_args(
            "docker",
            &["info"],
            CmdOutput::ok(
                r#"{"ServerVersion":"27.3.1","Driver":"overlay2","LoggingDriver":"json-file","CgroupDriver":"systemd"}"#,
            ),
        ));
        let client = client(&mock);
        let info = client.daemon_info().await.unwrap();
        assert_eq!(info.version, "27.3.1");
        assert_eq!(info.storage_driver, "overlay2");
        assert_eq!(info.logging_driver, "json-file");
        assert_eq!(info.cgroup_driver, "systemd");
        assert_eq!(mock.specs()[0].args, vec!["info", "--format", "{{json .}}"]);
    }

    #[test]
    fn read_registry_mirrors_missing_file_is_empty() {
        let missing = std::env::temp_dir().join(format!(
            "zaobot-docker-missing-daemon-{}.json",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&missing);
        assert!(read_registry_mirrors(&missing).is_empty());
    }

    #[test]
    fn read_registry_mirrors_reads_the_file() {
        let path =
            std::env::temp_dir().join(format!("zaobot-docker-daemon-{}.json", std::process::id()));
        std::fs::write(
            &path,
            r#"{"registry-mirrors":["https://mirror.example.com"]}"#,
        )
        .unwrap();
        assert_eq!(
            read_registry_mirrors(&path),
            vec!["https://mirror.example.com"]
        );
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn nonzero_exit_becomes_docker_error() {
        let mock = Arc::new(MockRunner::new().stub_args(
            "docker",
            &["ps"],
            CmdOutput::fail(
                1,
                "Cannot connect to the Docker daemon at unix:///var/run/docker.sock. Is the docker daemon running?",
            ),
        ));
        let client = client(&mock);
        assert!(matches!(
            client.list_containers(true).await,
            Err(DockerError::DaemonUnavailable(_))
        ));
    }

    #[tokio::test]
    async fn every_call_is_docker_plus_separate_args() {
        let mock = Arc::new(
            MockRunner::new()
                .stub_args("docker", &["ps"], CmdOutput::ok(""))
                .stub_args("docker", &["inspect"], CmdOutput::ok("[]"))
                .stub_args("docker", &["logs"], CmdOutput::ok("")),
        );
        let client = client(&mock);
        let name = ContainerName::parse("web-1").unwrap();
        let _ = client.list_containers(true).await;
        let _ = client.inspect(&name).await;
        let _ = client.logs(&name, 10).await;

        for spec in mock.specs() {
            assert_eq!(spec.program, "docker");
            assert!(
                spec.args.iter().all(|arg| !arg.contains("sh -c")),
                "argv 里出现了 shell：{:?}",
                spec.args
            );
            assert_eq!(spec.max_output, MAX_OUTPUT);
        }
    }
}
