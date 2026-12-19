//! 压缩与解压。走系统 `tar` / `zip` / `gzip` / `7z`，不引压缩库。
//!
//! 支持 tar（未压缩）、tar.gz/tgz、tar.bz2/tbz2、tar.xz/txz、tar.zst/tzst、
//! 单文件 gzip（.gz）、zip、7z。tar 各变体共用 GNU tar；zst 需要系统的
//! `zstd`，7z 需要 `7z` / `7zz` / `7za` 之一，缺工具时明确报「未安装」。
//!
//! 解压的安全校验**先于任何写盘**：先列条目（有界读，32 MB 上限），
//! 逐条校验，只把通过校验的条目名单交给 tar / unzip / 7z。软链、硬链接、
//! 设备、管道条目一律跳过并报告——不允许「先全部解出来再删软链」。
//!
//! 列的清单一旦出现 runner 的截断标记，整包拒绝：对一份被截断的清单
//! 做安全校验等于后半个包没检查。7z 的 `-slt` 清单同样按「解析不了就
//! 整包拒绝」处理。
//!
//! 7z 的命令行白名单是「条目名单文件 + 独立暂存目录」：7z 只会把名单
//! 里的条目解到目标目录下的暂存目录，逐条核对产物与清单完全一致后，
//! 才由本模块自己 rename 进目标目录。多解出任何一条（通配符误匹配、
//! 软链、设备、清单篡改）都整包拒绝并清掉暂存目录，不让未校验的条目
//! 落进目标目录。
//!
//! 单文件 gzip 没有条目清单，只虚拟出一条「去掉 .gz 的文件」；解压时
//! 用 `gzip -l` 报告的大小做上限，`gzip -dc | head -c <上限+1>` 写出，
//! 实际大小与报告值不一致就整包拒绝（挡住谎报大小的压缩炸弹）。

use crate::policy::FORBIDDEN_MESSAGE;
use crate::{FileError, FileSystem, command_error, io_err, random_hex8};
use serde::Serialize;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;
use zaobot_tools::{CmdOutput, CmdSpec};

/// 条目数上限（ADR-016 决策六）。
pub const MAX_ENTRIES: usize = 100_000;
/// 解压总量上限 10 GB。
pub const MAX_TOTAL_BYTES: u64 = 10 * 1024 * 1024 * 1024;
/// 单条目（以整包压缩大小估算）压缩比上限。
pub const MAX_RATIO: u64 = 1000;
/// 列条目的输出上限：10 万条清单远超 512 KB。
pub const LIST_MAX_OUTPUT: usize = 32 * 1024 * 1024;

/// 对外文案里的格式全集。API 错误与「不支持的归档」共用这一份。
pub const SUPPORTED_FORMATS: &str =
    "tar / tar.gz / tgz / tar.bz2 / tbz2 / tar.xz / txz / tar.zst / tzst / gz / zip / 7z";

/// 缺工具时一并给出的原因。
pub const FORMAT_TOOL_HINT: &str = "tar.zst 需要系统安装 zstd；7z 需要 7z / 7zz / 7za";

const LIST_TIMEOUT: Duration = Duration::from_secs(120);
const WORK_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// `crates/tools` runner 在输出超限时追加的那一行。
const TRUNCATION_MARK: &str = "输出被截断";

/// 7z 可执行文件的候选名，按顺序探测。
const SEVEN_ZIP_CANDIDATES: [&str; 3] = ["7z", "7zz", "7za"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// 未压缩的 tar。
    Tar,
    TarGz,
    TarBz2,
    TarXz,
    /// 需要系统的 `zstd`（GNU tar 的 `--zstd`）。
    TarZst,
    /// 单文件 gzip（不是 tar.gz）。
    Gz,
    Zip,
    /// 需要 `7z` / `7zz` / `7za` 之一。
    SevenZ,
}

impl Format {
    pub fn from_path(path: &Path) -> Option<Self> {
        let name = path.file_name()?.to_string_lossy().to_lowercase();
        // 顺序即优先级：`.tar.gz` 必须先于 `.gz`。
        const SUFFIXES: [(&str, Format); 12] = [
            (".tar.gz", Format::TarGz),
            (".tgz", Format::TarGz),
            (".tar.bz2", Format::TarBz2),
            (".tbz2", Format::TarBz2),
            (".tar.xz", Format::TarXz),
            (".txz", Format::TarXz),
            (".tar.zst", Format::TarZst),
            (".tzst", Format::TarZst),
            (".tar", Format::Tar),
            (".zip", Format::Zip),
            (".7z", Format::SevenZ),
            (".gz", Format::Gz),
        ];
        SUFFIXES
            .iter()
            .find(|(suffix, _)| name.ends_with(suffix))
            .map(|(_, format)| *format)
    }

    /// tar 家族（含压缩变体）。
    pub fn is_tar(self) -> bool {
        matches!(
            self,
            Self::Tar | Self::TarGz | Self::TarBz2 | Self::TarXz | Self::TarZst
        )
    }
}

#[derive(Debug, Clone, Default)]
pub struct ExtractOpts {
    /// 默认遇到同名文件跳过（列进 `skipped`），勾了覆盖才替换。
    pub overwrite: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct ExtractReport {
    pub files: u64,
    pub bytes: u64,
    pub skipped: Vec<String>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    File,
    Dir,
    Symlink,
    HardLink,
    Device,
    Pipe,
    Other,
}

impl Kind {
    /// 只有普通文件与目录会落盘。
    fn lands(self) -> bool {
        matches!(self, Self::File | Self::Dir)
    }
}

#[derive(Debug, Clone)]
struct ArchiveEntry {
    /// 解码后的真实名字（tar 的转义只存在于清单里）。
    name: String,
    kind: Kind,
    size: u64,
}

struct Plan {
    include: Vec<ArchiveEntry>,
    skipped: Vec<String>,
    files: u64,
    bytes: u64,
}

impl FileSystem {
    /// 压缩。先写 `<dest>.zaobot-tmp-<8 hex>`，成功才 rename。
    /// `dest` 落在任一 `source` 之内 → 拒绝（把自己打进自己）。
    pub async fn compress(
        &self,
        sources: &[PathBuf],
        dest: &Path,
        format: Format,
    ) -> Result<(), FileError> {
        if sources.is_empty() {
            return Err(FileError::Io("没有要压缩的路径".into()));
        }
        let dst = self.policy().classify(dest)?;
        self.ensure_writable(&dst.access)?;

        let mut srcs = Vec::new();
        for source in sources {
            let resolved = self.policy().classify(source)?;
            if resolved.access.is_forbidden() {
                return Err(FileError::Forbidden(FORBIDDEN_MESSAGE.into()));
            }
            if fs::symlink_metadata(&resolved.real).is_err() {
                return Err(FileError::NotFound(source.display().to_string()));
            }
            srcs.push(resolved.real);
        }
        for source in &srcs {
            if dst.real.starts_with(source) {
                return Err(FileError::Io(format!(
                    "压缩目标不能放在源路径之内：{}",
                    dest.display()
                )));
            }
        }
        if format == Format::Gz {
            // 单文件 gzip：一个普通文件 → 一个 `.gz`。目录/软链/设备都不行。
            if srcs.len() != 1 {
                return Err(FileError::Io(
                    "gz 只能压缩单个文件（单文件 gzip；多个文件请用 tar.gz / zip）".into(),
                ));
            }
            let src = &srcs[0];
            let meta = fs::symlink_metadata(src).map_err(|err| io_err(src, &err))?;
            if !meta.is_file() {
                return Err(FileError::Io(format!(
                    "gz 只能压缩单个普通文件：{}",
                    src.display()
                )));
            }
            let dest_name = dst
                .real
                .file_name()
                .map(|n| n.to_string_lossy().to_lowercase())
                .unwrap_or_default();
            if !dest_name.ends_with(".gz") {
                return Err(FileError::Io(format!(
                    "gz 压缩的目标文件名必须以 .gz 结尾：{}",
                    dest.display()
                )));
            }
            // 避免造出一个以后被当成 tar.gz 的文件。
            if dest_name.ends_with(".tar.gz") || dest_name.ends_with(".tgz") {
                return Err(FileError::Io(format!(
                    "gz 单文件压缩的目标名不能以 .tar.gz / .tgz 结尾：{}",
                    dest.display()
                )));
            }
        }
        let dir = dst
            .real
            .parent()
            .ok_or_else(|| FileError::NotFound(dst.real.display().to_string()))?;
        if !dir.is_dir() {
            return Err(FileError::NotFound(format!(
                "{}（父目录不存在）",
                dir.display()
            )));
        }

        let mut temp = dst.real.as_os_str().to_os_string();
        temp.push(format!(".zaobot-tmp-{}", random_hex8()));
        let temp = PathBuf::from(temp);

        let common = common_parent(&srcs);
        let mut names = Vec::with_capacity(srcs.len());
        for source in &srcs {
            let rel = source
                .strip_prefix(&common)
                .map_err(|_| FileError::Io(format!("无法计算相对路径：{}", source.display())))?;
            let rel = rel.to_string_lossy().into_owned();
            if rel.is_empty() {
                return Err(FileError::Io("不能压缩根目录".into()));
            }
            names.push(rel);
        }

        let result = self.run_compress(format, &temp, &common, &names).await;
        match result {
            Ok(()) => fs::rename(&temp, &dst.real).map_err(|err| {
                let _ = fs::remove_file(&temp);
                io_err(&dst.real, &err)
            }),
            Err(err) => {
                let _ = fs::remove_file(&temp);
                Err(err)
            }
        }
    }

    /// 解压。安全校验先于写盘；解压后再扫一遍越界产物。
    pub async fn extract(
        &self,
        archive: &Path,
        dest_dir: &Path,
        opts: ExtractOpts,
    ) -> Result<ExtractReport, FileError> {
        let arch = self.policy().classify(archive)?;
        if arch.access.is_forbidden() {
            return Err(FileError::Forbidden(FORBIDDEN_MESSAGE.into()));
        }
        let meta = fs::metadata(&arch.real).map_err(|e| io_err(archive, &e))?;
        if !meta.is_file() {
            return Err(FileError::NotFound(format!(
                "{}（不是归档文件）",
                archive.display()
            )));
        }
        let archive_size = meta.len();
        let format = Format::from_path(&arch.real).ok_or_else(|| {
            FileError::Io(format!(
                "不支持的归档格式（支持 {SUPPORTED_FORMATS}；{FORMAT_TOOL_HINT}）"
            ))
        })?;

        // 1. 列条目（只读）。
        let entries = self.list_entries(format, &arch.real).await?;
        check_limits(&entries, archive_size)?;

        // 2. 目标目录策略。
        let dst = self.policy().classify(dest_dir)?;
        self.ensure_writable(&dst.access)?;

        // 3. 计划：这里判定每一条去留，还没有写任何东西。
        let plan = build_plan(&entries, format, &dst.real, opts.overwrite)?;
        let mut skipped = plan.skipped;

        // 4. 建目标目录、记下解压前已有的路径（越界扫描要区分「我们的产物」）。
        fs::create_dir_all(&dst.real).map_err(|e| io_err(&dst.real, &e))?;
        let dest_real = fs::canonicalize(&dst.real).map_err(|e| io_err(&dst.real, &e))?;
        let preexisting = collect_paths(&dest_real);

        // 5. 只把通过校验的名单交给 tar / unzip。
        let extract_result = if plan.include.is_empty() {
            Ok(())
        } else {
            self.run_extract(
                format,
                &arch.real,
                &dest_real,
                &plan.include,
                opts.overwrite,
            )
            .await
        };

        // 6. 第二道：越界扫描（命令行失败也要扫，再一起报）。
        let (offenders, warnings) = scan_escapes(&dest_real, &preexisting);
        if !offenders.is_empty() {
            let first = offenders
                .first()
                .map(|p| p.display().to_string())
                .unwrap_or_default();
            for path in &offenders {
                remove_offender(path);
            }
            skipped.push(first.clone());
            return Err(FileError::Forbidden(format!(
                "解压产物越界：{first}（已删除越界产物）"
            )));
        }
        extract_result?;

        Ok(ExtractReport {
            files: plan.files,
            bytes: plan.bytes,
            skipped,
            warnings,
        })
    }

    async fn list_entries(
        &self,
        format: Format,
        archive: &Path,
    ) -> Result<Vec<ArchiveEntry>, FileError> {
        match format {
            Format::Tar | Format::TarGz | Format::TarBz2 | Format::TarXz | Format::TarZst => {
                self.list_tar(format, archive).await
            }
            Format::Zip => self.list_zip(archive).await,
            Format::Gz => self.list_gz(archive).await,
            Format::SevenZ => self.list_7z(archive).await,
        }
    }

    async fn list_tar(
        &self,
        format: Format,
        archive: &Path,
    ) -> Result<Vec<ArchiveEntry>, FileError> {
        if format == Format::TarZst {
            self.require_zstd().await?;
        }
        let archive = archive.to_string_lossy().into_owned();
        let list_flag = tar_short_flag(format, 't').expect("tar 家族都有列表 flag");
        let verbose_flag = tar_verbose_flag(format).expect("tar 家族都有详细列表 flag");

        let mut list_args = tar_base_args(format);
        list_args.push(list_flag.to_string());
        list_args.push(archive.clone());
        list_args.push("--quoting-style=escape".into());
        let names_out = self.exec("tar", list_args, LIST_TIMEOUT).await?;
        expect_success(&names_out)?;
        reject_if_truncated(&names_out.stdout)?;

        let mut verbose_args = tar_base_args(format);
        verbose_args.push(verbose_flag.to_string());
        verbose_args.push(archive);
        verbose_args.push("--numeric-owner".into());
        verbose_args.push("--quoting-style=escape".into());
        let verbose = self.exec("tar", verbose_args, LIST_TIMEOUT).await?;
        expect_success(&verbose)?;
        reject_if_truncated(&verbose.stdout)?;

        let mut names: Vec<String> = Vec::new();
        for line in names_out.stdout.lines() {
            let decoded = unescape_tar_name(line).ok_or_else(|| parse_err("tar 条目名"))?;
            names.push(decoded);
        }
        let meta = parse_tar_verbose(&verbose.stdout).ok_or_else(|| parse_err("tar 条目属性"))?;
        if names.len() != meta.len() {
            return Err(parse_err("tar 清单行数"));
        }
        Ok(names
            .into_iter()
            .zip(meta)
            .map(|(name, (kind, size))| ArchiveEntry { name, kind, size })
            .collect())
    }

    async fn list_zip(&self, archive: &Path) -> Result<Vec<ArchiveEntry>, FileError> {
        let archive = archive.to_string_lossy().into_owned();
        let names = self
            .exec(
                "unzip",
                vec!["-Z".into(), "-1".into(), archive.clone()],
                LIST_TIMEOUT,
            )
            .await?;
        expect_success(&names)?;
        reject_if_truncated(&names.stdout)?;

        let info = self
            .exec(
                "unzip",
                vec!["-Z".into(), "-l".into(), archive],
                LIST_TIMEOUT,
            )
            .await?;
        expect_success(&info)?;
        reject_if_truncated(&info.stdout)?;

        let names: Vec<String> = names.stdout.lines().map(str::to_string).collect();
        let meta = parse_zipinfo(&info.stdout).ok_or_else(|| parse_err("unzip 条目属性"))?;
        if names.len() != meta.len() {
            return Err(parse_err("unzip 清单行数"));
        }
        Ok(names
            .into_iter()
            .zip(meta)
            .map(|(name, (kind, size))| ArchiveEntry { name, kind, size })
            .collect())
    }

    /// 单文件 gzip：没有真正的条目清单，只虚拟一条「去掉 .gz 的文件」。
    /// 大小取 `gzip -l` 的报告值；解析不了就整包拒绝（不能拿 0 当大小）。
    async fn list_gz(&self, archive: &Path) -> Result<Vec<ArchiveEntry>, FileError> {
        self.require_gzip().await?;
        let archive_text = archive.to_string_lossy().into_owned();
        let out = self
            .exec(
                "gzip",
                vec!["-l".into(), "--".into(), archive_text],
                LIST_TIMEOUT,
            )
            .await?;
        expect_success(&out)?;
        reject_if_truncated(&out.stdout)?;
        let size =
            parse_gzip_list(&out.stdout).ok_or_else(|| parse_err("gzip 条目大小（gzip -l）"))?;

        let file_name = archive
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .filter(|name| name.to_lowercase().ends_with(".gz"))
            .ok_or_else(|| parse_err("gzip 归档名"))?;
        // `.gz` 是 ASCII 后缀，按字节截掉后仍是合法 UTF-8 前缀。
        let stem = &file_name[..file_name.len() - 3];
        if stem.is_empty() || stem.contains('\0') {
            return Err(parse_err("gzip 条目名"));
        }
        Ok(vec![ArchiveEntry {
            name: stem.to_string(),
            kind: Kind::File,
            size,
        }])
    }

    /// 7z 的 `-slt` 清单。解析不了就整包拒绝——`-slt` 的字段是逐行
    /// `Key = Value`，没有转义，只有严格解析才能防止「文件名伪造字段」。
    async fn list_7z(&self, archive: &Path) -> Result<Vec<ArchiveEntry>, FileError> {
        let program = self.seven_zip_program().await?;
        let archive = archive.to_string_lossy().into_owned();
        let out = self
            .exec(
                program,
                vec!["l".into(), "-slt".into(), archive],
                LIST_TIMEOUT,
            )
            .await?;
        expect_success(&out)?;
        reject_if_truncated(&out.stdout)?;
        parse_7z_slt(&out.stdout).ok_or_else(|| parse_err("7z 条目清单（-slt）"))
    }

    async fn run_compress(
        &self,
        format: Format,
        temp: &Path,
        cwd: &Path,
        names: &[String],
    ) -> Result<(), FileError> {
        let temp = temp.to_string_lossy().into_owned();
        let out = match format {
            Format::Tar | Format::TarGz | Format::TarBz2 | Format::TarXz | Format::TarZst => {
                if format == Format::TarZst {
                    self.require_zstd().await?;
                }
                let create_flag = tar_short_flag(format, 'c').expect("tar 家族都有创建 flag");
                let mut stdin = Vec::new();
                for name in names {
                    stdin.extend_from_slice(name.as_bytes());
                    stdin.push(0);
                }
                let mut args = tar_base_args(format);
                args.extend([
                    "--null".to_string(),
                    "--verbatim-files-from".to_string(),
                    create_flag.to_string(),
                    temp.clone(),
                    "-T".to_string(),
                    "-".to_string(),
                ]);
                let spec = CmdSpec::new("tar")
                    .args(args)
                    .stdin(stdin)
                    .cwd(cwd)
                    .timeout(WORK_TIMEOUT)
                    .max_output(LIST_MAX_OUTPUT)
                    .env("LC_ALL", "C");
                self.run(spec).await?
            }
            Format::Zip => {
                if names.iter().any(|n| n.contains(['*', '?', '['])) {
                    return Err(FileError::Io(
                        "zip 压缩暂不支持文件名里的通配字符（* ? [）".into(),
                    ));
                }
                let mut args = vec!["-r".to_string(), "-q".to_string(), temp];
                for name in names {
                    if name.starts_with('-') {
                        args.push(format!("./{name}"));
                    } else {
                        args.push(name.clone());
                    }
                }
                let spec = CmdSpec::new("zip")
                    .args(args)
                    .cwd(cwd)
                    .timeout(WORK_TIMEOUT)
                    .max_output(LIST_MAX_OUTPUT)
                    .env("LC_ALL", "C");
                self.run(spec).await?
            }
            Format::Gz => {
                self.require_gzip().await?;
                // `compress` 已经保证只有一个普通文件、目标是 `.gz`。
                let Some(name) = names.first() else {
                    return Err(FileError::Io("gz 只能压缩单个文件".into()));
                };
                let source = cwd.join(name).to_string_lossy().into_owned();
                // gzip 写 stdout 是二进制，不能经 runner 的 String 捕获，
                // 所以交给 sh 重定向到临时文件；路径走位置参数，不拼进脚本。
                let spec = CmdSpec::new("sh")
                    .args(vec![
                        "-c".to_string(),
                        r#"exec gzip -c -- "$1" > "$2""#.to_string(),
                        "sh".to_string(),
                        source,
                        temp.clone(),
                    ])
                    .timeout(WORK_TIMEOUT)
                    .max_output(LIST_MAX_OUTPUT)
                    .env("LC_ALL", "C");
                self.run(spec).await?
            }
            Format::SevenZ => {
                let program = self.seven_zip_program().await?;
                if names.iter().any(|n| n.contains(['*', '?', '['])) {
                    return Err(FileError::Io(
                        "7z 压缩暂不支持文件名里的通配字符（* ? [）".into(),
                    ));
                }
                let mut args = vec![
                    "a".to_string(),
                    "-t7z".to_string(),
                    "-y".to_string(),
                    temp.clone(),
                    "--".to_string(),
                ];
                args.extend(names.iter().cloned());
                let spec = CmdSpec::new(program)
                    .args(args)
                    .cwd(cwd)
                    .timeout(WORK_TIMEOUT)
                    .max_output(LIST_MAX_OUTPUT)
                    .env("LC_ALL", "C");
                self.run(spec).await?
            }
        };
        expect_success(&out)
    }

    async fn run_extract(
        &self,
        format: Format,
        archive: &Path,
        dest: &Path,
        include: &[ArchiveEntry],
        overwrite: bool,
    ) -> Result<(), FileError> {
        let archive_text = archive.to_string_lossy().into_owned();
        let dest_text = dest.to_string_lossy().into_owned();
        let out = match format {
            Format::Tar | Format::TarGz | Format::TarBz2 | Format::TarXz | Format::TarZst => {
                if format == Format::TarZst {
                    self.require_zstd().await?;
                }
                let extract_flag = tar_short_flag(format, 'x').expect("tar 家族都有解压 flag");
                let mut stdin = Vec::new();
                for entry in include {
                    stdin.extend_from_slice(entry.name.as_bytes());
                    stdin.push(0);
                }
                let mut args = tar_base_args(format);
                args.extend([
                    "--no-same-owner".to_string(),
                    "--no-overwrite-dir".to_string(),
                    "--null".to_string(),
                    "--verbatim-files-from".to_string(),
                    extract_flag.to_string(),
                    archive_text.clone(),
                    "-C".to_string(),
                    dest_text.clone(),
                    "-T".to_string(),
                    "-".to_string(),
                ]);
                let spec = CmdSpec::new("tar")
                    .args(args)
                    .stdin(stdin)
                    .timeout(WORK_TIMEOUT)
                    .max_output(LIST_MAX_OUTPUT)
                    .env("LC_ALL", "C");
                self.run(spec).await?
            }
            Format::Zip => {
                let overwrite_flag = if overwrite { "-o" } else { "-n" };
                let mut args = vec![
                    "-q".to_string(),
                    overwrite_flag.to_string(),
                    "-d".to_string(),
                    dest_text,
                    archive_text,
                ];
                for entry in include {
                    args.push(entry.name.clone());
                }
                let spec = CmdSpec::new("unzip")
                    .args(args)
                    .timeout(WORK_TIMEOUT)
                    .max_output(LIST_MAX_OUTPUT)
                    .env("LC_ALL", "C");
                self.run(spec).await?
            }
            Format::Gz => return self.extract_gz(archive, dest, include).await,
            Format::SevenZ => return self.extract_7z(archive, dest, include, overwrite).await,
        };
        expect_success(&out)
    }

    /// 单文件 gzip 解压：`gzip -dc | head -c <报告大小 + 1>` 写到目标目录
    /// 里的临时文件，实际大小与 `gzip -l` 报告不一致就整包拒绝。
    /// `head` 的上限保证最多只写「校验过的字节数 + 1」，谎报大小的
    /// 压缩炸弹也撑不爆磁盘。
    async fn extract_gz(
        &self,
        archive: &Path,
        dest: &Path,
        include: &[ArchiveEntry],
    ) -> Result<(), FileError> {
        self.require_gzip().await?;
        let Some(entry) = include.first() else {
            return Ok(());
        };
        let clean = clean_relative(&entry.name)
            .ok_or_else(|| FileError::Forbidden(format!("归档里有非法条目：{}", entry.name)))?;
        let temp = dest.join(format!(".zaobot-gz-{}", random_hex8()));
        let cap = entry.size.saturating_add(1);
        let spec = CmdSpec::new("sh")
            .args(vec![
                "-c".to_string(),
                r#"gzip -dc -- "$1" | head -c "$2" > "$3""#.to_string(),
                "sh".to_string(),
                archive.to_string_lossy().into_owned(),
                cap.to_string(),
                temp.to_string_lossy().into_owned(),
            ])
            .timeout(WORK_TIMEOUT)
            .max_output(LIST_MAX_OUTPUT)
            .env("LC_ALL", "C");
        let cleanup = |err: FileError| {
            let _ = fs::remove_file(&temp);
            err
        };
        let out = match self.run(spec).await {
            Ok(out) => out,
            Err(err) => return Err(cleanup(err)),
        };
        if !out.success() {
            return Err(cleanup(FileError::Command {
                code: out.code,
                stderr: out.stderr.clone(),
            }));
        }
        let meta = match fs::symlink_metadata(&temp) {
            Ok(meta) => meta,
            Err(err) => return Err(cleanup(io_err(&temp, &err))),
        };
        if !meta.is_file() || meta.file_type().is_symlink() {
            return Err(cleanup(FileError::Io(
                "gzip 解压产物不是普通文件，整包拒绝".into(),
            )));
        }
        let actual = meta.len();
        if actual > entry.size {
            return Err(cleanup(FileError::TooLarge {
                size: actual,
                max: entry.size,
            }));
        }
        if actual != entry.size {
            return Err(cleanup(FileError::Io(format!(
                "gzip 实际解压大小与清单不符（{actual} / {} 字节），整包拒绝",
                entry.size
            ))));
        }
        let target = dest.join(&clean);
        fs::rename(&temp, &target).map_err(|err| {
            let _ = fs::remove_file(&temp);
            io_err(&target, &err)
        })
    }

    /// 7z 解压：先解到目标目录下的独立暂存目录，逐条核对产物与白名单
    /// 完全一致，再由我们自己 rename 进目标目录。任何多出来的条目
    /// （通配符误匹配、软链、设备、清单篡改）都整包拒绝。
    async fn extract_7z(
        &self,
        archive: &Path,
        dest: &Path,
        include: &[ArchiveEntry],
        overwrite: bool,
    ) -> Result<(), FileError> {
        let program = self.seven_zip_program().await?;
        let staging = dest.join(format!(".zaobot-7z-{}", random_hex8()));
        // create_dir 而不是 create_dir_all：同名路径（哪怕是指向别处的软链）
        // 已存在就直接失败，不跟随。
        fs::create_dir(&staging).map_err(|err| io_err(&staging, &err))?;
        let result = self
            .extract_7z_inner(program, archive, dest, &staging, include, overwrite)
            .await;
        let _ = fs::remove_dir_all(&staging);
        result
    }

    async fn extract_7z_inner(
        &self,
        program: &str,
        archive: &Path,
        dest: &Path,
        staging: &Path,
        include: &[ArchiveEntry],
        overwrite: bool,
    ) -> Result<(), FileError> {
        let out_dir = staging.join("out");
        fs::create_dir(&out_dir).map_err(|err| io_err(&out_dir, &err))?;
        let list_path = staging.join("names.txt");

        let mut list = String::new();
        let mut expected: Vec<(PathBuf, bool)> = Vec::with_capacity(include.len());
        for entry in include {
            if entry.name.contains(['\n', '\r']) || entry.name.contains('\\') {
                return Err(FileError::Forbidden(format!(
                    "7z 条目名无法安全传递，整包拒绝：{}",
                    entry.name
                )));
            }
            let clean = clean_relative(&entry.name)
                .ok_or_else(|| FileError::Forbidden(format!("归档里有非法条目：{}", entry.name)))?;
            list.push_str(&entry.name);
            list.push('\n');
            expected.push((clean, entry.kind == Kind::Dir));
        }
        fs::write(&list_path, list).map_err(|err| io_err(&list_path, &err))?;

        let args = vec![
            "x".to_string(),
            archive.to_string_lossy().into_owned(),
            "-y".to_string(),
            "-bd".to_string(),
            format!("-o{}", out_dir.to_string_lossy()),
            format!("-i@{}", list_path.to_string_lossy()),
        ];
        let spec = CmdSpec::new(program)
            .args(args)
            .timeout(WORK_TIMEOUT)
            .max_output(LIST_MAX_OUTPUT)
            .env("LC_ALL", "C");
        let out = self.run(spec).await?;
        expect_success(&out)?;

        verify_staged_tree(&out_dir, &expected)?;

        for entry in include {
            let clean = clean_relative(&entry.name)
                .ok_or_else(|| FileError::Forbidden(format!("归档里有非法条目：{}", entry.name)))?;
            let src = out_dir.join(&clean);
            let target = dest.join(&clean);
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent).map_err(|err| io_err(parent, &err))?;
            }
            match entry.kind {
                Kind::Dir => {
                    // 目标目录里已经有同名目录：合并，不覆盖元数据。
                    if fs::symlink_metadata(&target).is_ok_and(|meta| meta.is_dir()) {
                        continue;
                    }
                    fs::rename(&src, &target).map_err(|err| io_err(&target, &err))?;
                }
                Kind::File => {
                    // build_plan 已跳过「不覆盖且已存在」的条目；这里只为
                    // 勾了覆盖的情况清掉旧文件（绝不 remove_dir_all）。
                    if overwrite {
                        if let Ok(meta) = fs::symlink_metadata(&target) {
                            if meta.is_dir() {
                                return Err(FileError::Forbidden(format!(
                                    "目标目录里已有同名目录：{}",
                                    target.display()
                                )));
                            }
                            fs::remove_file(&target).map_err(|err| io_err(&target, &err))?;
                        }
                    }
                    fs::rename(&src, &target).map_err(|err| io_err(&target, &err))?;
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// gzip 存在性探测：缺工具时明确报「未安装 gzip」，不要让 sh 里
    /// 的 127 变成一句看不懂的命令失败。
    async fn require_gzip(&self) -> Result<(), FileError> {
        match self
            .exec("gzip", vec!["--version".into()], LIST_TIMEOUT)
            .await
        {
            Ok(_) => Ok(()),
            Err(FileError::Unavailable(_)) => Err(FileError::Unavailable("未安装 gzip".into())),
            Err(err) => Err(err),
        }
    }

    /// GNU tar 的 `--zstd` 调用系统的 `zstd`；缺了就在解压前明确拒绝。
    async fn require_zstd(&self) -> Result<(), FileError> {
        match self
            .exec("zstd", vec!["--version".into()], LIST_TIMEOUT)
            .await
        {
            Ok(_) => Ok(()),
            Err(FileError::Unavailable(_)) => {
                Err(FileError::Unavailable("未安装 zstd（tar.zst 需要）".into()))
            }
            Err(err) => Err(err),
        }
    }

    /// 探测 7z / 7zz / 7za。都不可用时给一条能看懂的「未安装 7z」。
    async fn seven_zip_program(&self) -> Result<&'static str, FileError> {
        for program in SEVEN_ZIP_CANDIDATES {
            match self.exec(program, vec!["i".into()], LIST_TIMEOUT).await {
                Ok(out) if out.success() => return Ok(program),
                Ok(_) => continue,
                Err(FileError::Unavailable(_)) => continue,
                Err(err) => return Err(err),
            }
        }
        Err(FileError::Unavailable(
            "未安装 7z（7z / 7zz / 7za 均不可用，无法处理 .7z）".into(),
        ))
    }

    async fn exec(
        &self,
        program: &str,
        args: Vec<String>,
        timeout: Duration,
    ) -> Result<CmdOutput, FileError> {
        let spec = CmdSpec::new(program)
            .args(args)
            .timeout(timeout)
            .max_output(LIST_MAX_OUTPUT)
            .env("LC_ALL", "C");
        self.run(spec).await
    }

    async fn run(&self, spec: CmdSpec) -> Result<CmdOutput, FileError> {
        let program = spec.program.clone();
        self.runner()
            .exec(spec)
            .await
            .map_err(|err| command_error(&program, err))
    }
}

/// 整包拒绝的条件：清单被 runner 截断，或者命令行失败。
fn reject_if_truncated(stdout: &str) -> Result<(), FileError> {
    if stdout.contains(TRUNCATION_MARK) {
        return Err(FileError::Io(
            "归档条目清单被截断（条目过多），整包拒绝".into(),
        ));
    }
    Ok(())
}

fn expect_success(out: &CmdOutput) -> Result<(), FileError> {
    if out.success() {
        return Ok(());
    }
    Err(FileError::Command {
        code: out.code,
        stderr: out.stderr.clone(),
    })
}

fn parse_err(what: &str) -> FileError {
    FileError::Io(format!("{what}解析失败，整包拒绝"))
}

/// tar 家族共用的前置参数：zst 要显式 `--zstd`（GNU tar 的 `-a` 看后缀，
/// 临时文件名没有 `.zst` 后缀，不能靠它）。
fn tar_base_args(format: Format) -> Vec<String> {
    let mut args = Vec::new();
    if format == Format::TarZst {
        args.push("--zstd".to_string());
    }
    args
}

/// tar 的短选项：`action` 是 `'c'`（创建）/ `'t'`（列表）/ `'x'`（解压）。
/// 返回 `None` 表示不是 tar 家族（或 action 不适用）。
fn tar_short_flag(format: Format, action: char) -> Option<&'static str> {
    let flag = match (format, action) {
        (Format::Tar, 'c') => "-cf",
        (Format::Tar, 't') => "-tf",
        (Format::Tar, 'x') => "-xf",
        (Format::TarGz, 'c') => "-czf",
        (Format::TarGz, 't') => "-tzf",
        (Format::TarGz, 'x') => "-xzf",
        (Format::TarBz2, 'c') => "-cjf",
        (Format::TarBz2, 't') => "-tjf",
        (Format::TarBz2, 'x') => "-xjf",
        (Format::TarXz, 'c') => "-cJf",
        (Format::TarXz, 't') => "-tJf",
        (Format::TarXz, 'x') => "-xJf",
        (Format::TarZst, 'c') => "-cf",
        (Format::TarZst, 't') => "-tf",
        (Format::TarZst, 'x') => "-xf",
        _ => return None,
    };
    Some(flag)
}

/// `tar -tv?f` 的短选项（详细列表）。
fn tar_verbose_flag(format: Format) -> Option<&'static str> {
    match format {
        Format::Tar => Some("-tvf"),
        Format::TarGz => Some("-tvzf"),
        Format::TarBz2 => Some("-tvjf"),
        Format::TarXz => Some("-tvJf"),
        Format::TarZst => Some("-tvf"),
        _ => None,
    }
}

/// `gzip -l` 的大小行：`compressed uncompressed ratio name`。只取第二列；
/// GNU gzip 对多成员/大于 4 GiB 的文件可能报不准，解压时的实际大小
/// 比对会兜底，所以这里解析不了（或没有数字）就整包拒绝。
fn parse_gzip_list(out: &str) -> Option<u64> {
    let line = out.lines().rev().find(|line| !line.trim().is_empty())?;
    let mut fields = line.split_whitespace();
    let _compressed = fields.next()?;
    fields.next()?.parse::<u64>().ok()
}

/// 7z `-slt` 的清单：先找到 `----------` 分隔行（之前是归档自身属性），
/// 之后按空行分块，每块是 `Key = Value`。
///
/// 解析规矩（宁可拒绝）：
/// - 同一块里同名 key 出现两次 → 拒绝（文件名里带换行伪造字段的典型形态）；
/// - `Path` 必须恰好一个；`Size` 必须能解析（目录缺省为 0）；
/// - 未知 key 忽略（7-Zip 各版本会多出不同字段），但不参与判定。
///
/// 真正的兜底在解压阶段：只有本清单里的名字会被交给 7z，且解出来的
/// 产物必须与清单逐条一致，否则整包拒绝。
fn parse_7z_slt(out: &str) -> Option<Vec<ArchiveEntry>> {
    let mut lines = out.lines().skip_while(|line| !is_7z_separator(line));
    // 吃掉分隔行本身。
    lines.next()?;

    let mut entries = Vec::new();
    let mut block: Vec<(&str, &str)> = Vec::new();
    for line in lines.chain(std::iter::once("")) {
        if line.trim().is_empty() {
            if block.is_empty() {
                continue;
            }
            entries.push(parse_7z_block(&block)?);
            block.clear();
            continue;
        }
        let (key, value) = line.split_once('=')?;
        let key = key.trim();
        if key.is_empty() {
            return None;
        }
        // Path 的值只去掉分隔用的那一个空格，保留文件名自身的尾随空格。
        let value = value.strip_prefix(' ').unwrap_or(value);
        block.push((key, value));
    }
    Some(entries)
}

fn is_7z_separator(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.len() >= 3 && trimmed.chars().all(|c| c == '-')
}

fn parse_7z_block(fields: &[(&str, &str)]) -> Option<ArchiveEntry> {
    let mut seen: HashSet<&str> = HashSet::new();
    let mut path: Option<&str> = None;
    let mut size: Option<&str> = None;
    let mut folder: Option<bool> = None;
    let mut attributes: Option<&str> = None;
    for (key, value) in fields {
        if !seen.insert(*key) {
            return None;
        }
        match *key {
            "Path" => path = Some(value),
            "Size" => size = Some(value),
            "Folder" => folder = Some(value.trim() == "+"),
            "Attributes" => attributes = Some(value),
            _ => {}
        }
    }
    let name = path?;
    if name.is_empty() || name.contains('\0') {
        return None;
    }
    let kind = seven_zip_kind(attributes, folder);
    let size = match size {
        Some(raw) => raw.trim().parse::<u64>().ok()?,
        // 目录可以没有 Size；普通文件没有大小就无法做总量/压缩比校验。
        None if kind == Kind::Dir => 0,
        None => return None,
    };
    Some(ArchiveEntry {
        name: name.to_string(),
        kind,
        size,
    })
}

/// 7z 条目的类型。Unix mode（`Attributes = A -rw-r--r--` 的第二段）最可靠；
/// 没有 mode 时退回 Windows 属性（`DI` = 目录）与 `Folder = +`。
fn seven_zip_kind(attributes: Option<&str>, folder: Option<bool>) -> Kind {
    if let Some(attrs) = attributes {
        if let Some(mode) = attrs.split_whitespace().find(|tok| is_unix_mode(tok)) {
            return kind_from_mode(mode.chars().next().unwrap_or('-'));
        }
        if attrs
            .split_whitespace()
            .next()
            .is_some_and(|tok| tok.contains('D'))
        {
            return Kind::Dir;
        }
    }
    match folder {
        Some(true) => Kind::Dir,
        _ => Kind::File,
    }
}

fn is_unix_mode(token: &str) -> bool {
    let mut chars = token.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    token.len() == 10
        && matches!(first, '-' | 'd' | 'l' | 'b' | 'c' | 'p' | 's')
        && chars.all(|c| matches!(c, 'r' | 'w' | 'x' | 's' | 'S' | 't' | 'T' | '-'))
}

fn kind_from_mode(first: char) -> Kind {
    match first {
        '-' => Kind::File,
        'd' => Kind::Dir,
        'l' => Kind::Symlink,
        'h' => Kind::HardLink,
        'b' | 'c' => Kind::Device,
        'p' | 's' => Kind::Pipe,
        _ => Kind::Other,
    }
}

/// 核对 7z 暂存目录：产物必须**恰好**是白名单里的普通文件/目录（外加
/// 它们隐式需要的父目录）。软链、设备、管道、任何多出来的路径都拒绝。
fn verify_staged_tree(root: &Path, expected: &[(PathBuf, bool)]) -> Result<(), FileError> {
    let mut dirs: HashSet<PathBuf> = HashSet::new();
    let mut files: HashSet<PathBuf> = HashSet::new();
    collect_staged(root, root, &mut dirs, &mut files)?;

    let expected_dirs: HashSet<&PathBuf> = expected
        .iter()
        .filter(|(_, is_dir)| *is_dir)
        .map(|(path, _)| path)
        .collect();
    let expected_files: HashSet<&PathBuf> = expected
        .iter()
        .filter(|(_, is_dir)| !*is_dir)
        .map(|(path, _)| path)
        .collect();
    let mut allowed_ancestors: HashSet<PathBuf> = HashSet::new();
    for (path, _) in expected {
        for ancestor in path.ancestors().skip(1) {
            if !ancestor.as_os_str().is_empty() {
                allowed_ancestors.insert(ancestor.to_path_buf());
            }
        }
    }

    let unexpected = |path: &Path| {
        FileError::Forbidden(format!(
            "7z 解出的条目与校验清单不符，整包拒绝：{}",
            path.display()
        ))
    };
    for dir in &dirs {
        if !expected_dirs.contains(dir) && !allowed_ancestors.contains(dir) {
            return Err(unexpected(dir));
        }
    }
    for file in &files {
        if !expected_files.contains(file) {
            return Err(unexpected(file));
        }
    }
    for (path, is_dir) in expected {
        let found = if *is_dir {
            dirs.contains(path)
        } else {
            files.contains(path)
        };
        if !found {
            return Err(FileError::Io(format!(
                "7z 没有解出校验通过的条目（{}），整包拒绝",
                path.display()
            )));
        }
    }
    Ok(())
}

fn collect_staged(
    dir: &Path,
    root: &Path,
    dirs: &mut HashSet<PathBuf>,
    files: &mut HashSet<PathBuf>,
) -> Result<(), FileError> {
    let iter = fs::read_dir(dir).map_err(|err| io_err(dir, &err))?;
    for entry in iter {
        let entry = entry.map_err(|err| io_err(dir, &err))?;
        let path = entry.path();
        let rel = path
            .strip_prefix(root)
            .map_err(|_| FileError::Io(format!("暂存目录里的路径异常：{}", path.display())))?
            .to_path_buf();
        let meta = fs::symlink_metadata(&path).map_err(|err| io_err(&path, &err))?;
        if meta.file_type().is_symlink() {
            return Err(FileError::Forbidden(format!(
                "7z 解出了软链，整包拒绝：{}",
                rel.display()
            )));
        }
        if meta.is_dir() {
            dirs.insert(rel);
            collect_staged(&path, root, dirs, files)?;
        } else if meta.file_type().is_file() {
            files.insert(rel);
        } else {
            return Err(FileError::Forbidden(format!(
                "7z 解出了非普通文件，整包拒绝：{}",
                rel.display()
            )));
        }
    }
    Ok(())
}

/// GNU tar 的转义清单：`\n` / `\t` / `\\` / `\ ` / `\ooo`（按字节）。
fn unescape_tar_name(raw: &str) -> Option<String> {
    let mut out: Vec<u8> = Vec::with_capacity(raw.len());
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let byte = bytes[i];
        i += 1;
        if byte != b'\\' {
            out.push(byte);
            continue;
        }
        let esc = *bytes.get(i)?;
        i += 1;
        match esc {
            b'n' => out.push(b'\n'),
            b't' => out.push(b'\t'),
            b'r' => out.push(b'\r'),
            b'\\' => out.push(b'\\'),
            b'a' => out.push(0x07),
            b'b' => out.push(0x08),
            b'f' => out.push(0x0C),
            b'v' => out.push(0x0B),
            b' ' => out.push(b' '),
            b'?' => out.push(b'?'),
            b'0'..=b'7' => {
                let mut value = (esc - b'0') as u32;
                let mut digits = 1;
                while digits < 3 {
                    match bytes.get(i) {
                        Some(&next) if next.is_ascii_digit() && next < b'8' => {
                            value = value * 8 + (next - b'0') as u32;
                            i += 1;
                            digits += 1;
                        }
                        _ => break,
                    }
                }
                out.push(value as u8);
            }
            _ => return None,
        }
    }
    String::from_utf8(out).ok()
}

/// `tar -tvzf` 的前三个空白分隔字段：mode / owner / size。名字可能有
/// 空格，但这里只取前三段，不碰名字。
fn parse_tar_verbose(out: &str) -> Option<Vec<(Kind, u64)>> {
    let mut rows = Vec::new();
    for line in out.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let mut tokens = line.split_whitespace();
        let mode = tokens.next()?;
        let _owner = tokens.next()?;
        let size = tokens.next()?.parse::<u64>().ok()?;
        rows.push((kind_from_mode(mode.chars().next()?), size));
    }
    Some(rows)
}

/// `unzip -Z -l` 的条目行：只认 10 字符的 mode 开头那一列。
fn parse_zipinfo(out: &str) -> Option<Vec<(Kind, u64)>> {
    let mut rows = Vec::new();
    for line in out.lines() {
        let mut tokens = line.split_whitespace();
        let Some(mode) = tokens.next() else {
            continue;
        };
        if mode.len() != 10 {
            continue;
        }
        let kind = kind_from_mode(mode.chars().next()?);
        let _version = tokens.next()?;
        let _os = tokens.next()?;
        let size = tokens.next()?.parse::<u64>().ok()?;
        rows.push((kind, size));
    }
    Some(rows)
}

fn check_limits(entries: &[ArchiveEntry], archive_size: u64) -> Result<(), FileError> {
    if entries.len() > MAX_ENTRIES {
        return Err(FileError::TooLarge {
            size: entries.len() as u64,
            max: MAX_ENTRIES as u64,
        });
    }
    let mut total: u64 = 0;
    for entry in entries {
        if entry.kind.lands() {
            total = total.saturating_add(entry.size);
        }
    }
    if total > MAX_TOTAL_BYTES {
        return Err(FileError::TooLarge {
            size: total,
            max: MAX_TOTAL_BYTES,
        });
    }
    // 估算：单条目解压后大小 / 整包压缩大小。是保守下限，
    // 够把「1 KB 解出 10 TB」这一类挡在解压之前。
    let budget = archive_size.max(1).saturating_mul(MAX_RATIO);
    if total > budget {
        return Err(FileError::TooLarge {
            size: total,
            max: budget,
        });
    }
    Ok(())
}

/// 只接受相对、无 `..` 的名字。返回规范化后的相对路径。
fn clean_relative(name: &str) -> Option<PathBuf> {
    if name.is_empty() || name.contains('\0') {
        return None;
    }
    if Path::new(name).is_absolute() {
        return None;
    }
    let mut out = PathBuf::new();
    for part in name.split('/') {
        match part {
            "" | "." => {}
            ".." => return None,
            normal => out.push(normal),
        }
    }
    if out.as_os_str().is_empty() {
        None
    } else {
        Some(out)
    }
}

fn blocked_ancestor(clean: &Path, blocked: &HashSet<PathBuf>) -> bool {
    let mut prefix = PathBuf::new();
    let parts: Vec<_> = clean.components().collect();
    for comp in parts.iter().take(parts.len().saturating_sub(1)) {
        prefix.push(comp.as_os_str());
        if blocked.contains(&prefix) {
            return true;
        }
    }
    false
}

/// 目标目录里已经存在的软链（或非目录）挡在前面时不落这一条。
fn has_unsafe_ancestor(dest: &Path, clean: &Path) -> bool {
    let parts: Vec<_> = clean.components().collect();
    let mut prefix = dest.to_path_buf();
    for comp in parts.iter().take(parts.len().saturating_sub(1)) {
        prefix.push(comp.as_os_str());
        match fs::symlink_metadata(&prefix) {
            Ok(meta) if meta.file_type().is_symlink() => return true,
            Ok(meta) if !meta.is_dir() => return true,
            Ok(_) => {}
            Err(_) => break, // 后面的父目录还不存在，安全
        }
    }
    false
}

/// 条目名能否安全地交给解压命令。
///
/// - `unzip` / 7z 的成员参数按通配模式解释：名字里有 `* ? [` 就跳过，
///   不猜它匹配到什么（保守起见也覆盖 `[`，即使某些版本没有字符类）。
/// - 7z 的白名单走 `-i@清单`（每行一条）：换行、回车、反斜杠无法可靠
///   表达（反斜杠在 Windows 是分隔符，在 Unix 是普通字符），一律跳过。
/// - tar 用 `--verbatim-files-from` + NUL 分隔，名字原样传递，不限制。
fn command_safe_name(format: Format, name: &str) -> bool {
    match format {
        Format::Zip => !name.contains(['*', '?', '[']) && !name.starts_with('-'),
        Format::SevenZ => !name.contains(['*', '?', '[', '\n', '\r', '\\']),
        _ => true,
    }
}

fn build_plan(
    entries: &[ArchiveEntry],
    format: Format,
    dest: &Path,
    overwrite: bool,
) -> Result<Plan, FileError> {
    // 第一遍：名字合法性，以及「哪些条目不落盘 / 哪些目录有孩子」的集合。
    let mut blocked: HashSet<PathBuf> = HashSet::new();
    let mut has_children: HashSet<PathBuf> = HashSet::new();
    let mut parsed: Vec<(&ArchiveEntry, PathBuf)> = Vec::with_capacity(entries.len());
    for entry in entries {
        let clean = clean_relative(&entry.name)
            .ok_or_else(|| FileError::Forbidden(format!("归档里有非法条目：{}", entry.name)))?;
        if !entry.kind.lands() {
            blocked.insert(clean.clone());
        }
        // 目录名不能直接交给 tar / unzip：它们会递归取出目录下的所有条目，
        // 把被跳过的软链也带进来。只交叶子；父目录由文件路径隐式创建。
        let mut prefix = PathBuf::new();
        for comp in clean.components() {
            if !prefix.as_os_str().is_empty() {
                has_children.insert(prefix.clone());
            }
            prefix.push(comp.as_os_str());
        }
        parsed.push((entry, clean));
    }
    // 「普通文件还有孩子」在正常文件系统里不可能出现；它通常意味着清单
    // 把一个软链（或别的非目录）误报成了文件。这种条目连同它的孩子一起
    // 跳过，避免先落一个软链、再经它把文件写到目标目录外。
    for (entry, clean) in &parsed {
        if entry.kind == Kind::File && has_children.contains(clean) {
            blocked.insert(clean.clone());
        }
    }

    let mut plan = Plan {
        include: Vec::new(),
        skipped: Vec::new(),
        files: 0,
        bytes: 0,
    };
    for (entry, clean) in parsed {
        if !entry.kind.lands() {
            plan.skipped.push(entry.name.clone());
            continue;
        }
        if blocked_ancestor(&clean, &blocked) {
            plan.skipped.push(entry.name.clone());
            continue;
        }
        if entry.kind == Kind::File && has_children.contains(&clean) {
            plan.skipped.push(entry.name.clone());
            continue;
        }
        if has_unsafe_ancestor(dest, &clean) {
            plan.skipped.push(entry.name.clone());
            continue;
        }
        if !command_safe_name(format, &entry.name) {
            plan.skipped.push(entry.name.clone());
            continue;
        }
        let target = dest.join(&clean);
        let existing = fs::symlink_metadata(&target).ok();
        match entry.kind {
            Kind::Dir => {
                if existing.as_ref().is_some_and(|meta| !meta.is_dir()) {
                    plan.skipped.push(entry.name.clone());
                    continue;
                }
                if has_children.contains(&clean) {
                    // 有孩子的目录不直接交给命令；文件路径会隐式创建它。
                    continue;
                }
                plan.include.push(entry.clone());
            }
            Kind::File => {
                if let Some(meta) = &existing {
                    if meta.is_dir() {
                        plan.skipped.push(entry.name.clone());
                        continue;
                    }
                    if !overwrite {
                        plan.skipped.push(entry.name.clone());
                        continue;
                    }
                }
                plan.files += 1;
                plan.bytes += entry.size;
                plan.include.push(entry.clone());
            }
            _ => {}
        }
    }
    // 深路径先交：GNU tar 若先处理目录再处理它下面的文件，会报
    // 「Not found in archive」并返回 2。
    plan.include
        .sort_by_key(|entry| std::cmp::Reverse(Path::new(&entry.name).components().count()));
    Ok(plan)
}

/// 解压前已有的所有路径（lexical），越界扫描用它区分「我们的产物」。
fn collect_paths(root: &Path) -> HashSet<PathBuf> {
    let mut set = HashSet::new();
    walk_paths(root, &mut set);
    set
}

fn walk_paths(dir: &Path, set: &mut HashSet<PathBuf>) {
    let Ok(iter) = fs::read_dir(dir) else {
        return;
    };
    for entry in iter.flatten() {
        let path = entry.path();
        set.insert(path.clone());
        if fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir()) {
            walk_paths(&path, set);
        }
    }
}

/// 扫 dest 下每个路径解析后的真实落点。新出现且指向外面的删掉；
/// 解压前就存在的外部软链只记 warning（不是我们的产物，不能删）。
fn scan_escapes(root: &Path, preexisting: &HashSet<PathBuf>) -> (Vec<PathBuf>, Vec<String>) {
    let mut offenders = Vec::new();
    let mut warnings = Vec::new();
    scan_dir(root, root, preexisting, &mut offenders, &mut warnings);
    offenders.sort_by_key(|a| std::cmp::Reverse(a.components().count()));
    (offenders, warnings)
}

fn scan_dir(
    dir: &Path,
    root: &Path,
    preexisting: &HashSet<PathBuf>,
    offenders: &mut Vec<PathBuf>,
    warnings: &mut Vec<String>,
) {
    let Ok(iter) = fs::read_dir(dir) else {
        return;
    };
    for entry in iter.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        match path.canonicalize() {
            Ok(real) if !real.starts_with(root) => {
                if preexisting.contains(&path) {
                    warnings.push(format!("目标目录里原有的路径指向外部：{}", path.display()));
                } else {
                    offenders.push(path.clone());
                }
            }
            _ => {}
        }
        if meta.is_dir() {
            scan_dir(&path, root, preexisting, offenders, warnings);
        }
    }
}

fn remove_offender(path: &Path) {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return;
    };
    let _ = if meta.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    };
}

/// 所有源的最长公共父目录。压缩时以它为 cwd，归档里只存相对名。
fn common_parent(paths: &[PathBuf]) -> PathBuf {
    let mut common = paths
        .first()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("/"));
    while !paths.iter().all(|p| p.starts_with(&common)) {
        if !common.pop() {
            return PathBuf::from("/");
        }
    }
    if common.as_os_str().is_empty() {
        PathBuf::from("/")
    } else {
        common
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use std::process::{Command, Stdio};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};
    use zaobot_tools::MockRunner;

    fn temp_dir(tag: &str) -> PathBuf {
        static N: AtomicU32 = AtomicU32::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!(
            "zaobot-files-archive-{tag}-{}-{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    fn fs_with(data: &Path) -> FileSystem {
        FileSystem::new(data.to_path_buf(), vec![]).unwrap()
    }

    fn fs_mock(data: &Path, runner: MockRunner) -> FileSystem {
        fs_with(data).with_runner(Arc::new(runner))
    }

    fn have(program: &str) -> bool {
        let arg = if program == "tar" { "--version" } else { "-v" };
        have_arg(program, arg)
    }

    fn have_arg(program: &str, arg: &str) -> bool {
        Command::new(program)
            .arg(arg)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }

    fn have_7z() -> Option<&'static str> {
        ["7z", "7zz", "7za"]
            .into_iter()
            .find(|program| have_arg(program, "i"))
    }

    fn tar_stubs(names: &str, verbose: &str) -> MockRunner {
        MockRunner::new()
            .stub_args("tar", &["-tzf"], CmdOutput::ok(names))
            .stub_args("tar", &["-tvzf"], CmdOutput::ok(verbose))
    }

    fn dummy_archive(dir: &Path, name: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, b"not really an archive").unwrap();
        path
    }

    // ── 纯函数 ─────────────────────────────────────────────────────────

    #[test]
    fn format_detection_is_case_insensitive_and_explicit() {
        for (name, want) in [
            ("/tmp/a.tar", Some(Format::Tar)),
            ("/tmp/A.TAR", Some(Format::Tar)),
            ("/tmp/a.tar.gz", Some(Format::TarGz)),
            ("/tmp/a.TGZ", Some(Format::TarGz)),
            ("/tmp/a.tar.bz2", Some(Format::TarBz2)),
            ("/tmp/a.TBZ2", Some(Format::TarBz2)),
            ("/tmp/a.tar.xz", Some(Format::TarXz)),
            ("/tmp/a.TXZ", Some(Format::TarXz)),
            ("/tmp/a.tar.zst", Some(Format::TarZst)),
            ("/tmp/a.TZST", Some(Format::TarZst)),
            ("/tmp/a.gz", Some(Format::Gz)),
            ("/tmp/a.GZ", Some(Format::Gz)),
            ("/tmp/a.zip", Some(Format::Zip)),
            ("/tmp/a.7z", Some(Format::SevenZ)),
            ("/tmp/a.7Z", Some(Format::SevenZ)),
            // 单文件 bz2/xz/zst 不在支持范围内，不能误判成 tar 变体。
            ("/tmp/a.bz2", None),
            ("/tmp/a.xz", None),
            ("/tmp/a.zst", None),
            ("/tmp/a.txt", None),
            ("/tmp/a.tgz.bak", None),
        ] {
            assert_eq!(Format::from_path(Path::new(name)), want, "{name}");
        }
    }

    #[test]
    fn tar_family_flags_cover_every_variant() {
        for format in [
            Format::Tar,
            Format::TarGz,
            Format::TarBz2,
            Format::TarXz,
            Format::TarZst,
        ] {
            assert!(format.is_tar());
            assert!(tar_short_flag(format, 'c').is_some());
            assert!(tar_short_flag(format, 't').is_some());
            assert!(tar_short_flag(format, 'x').is_some());
            assert!(tar_verbose_flag(format).is_some());
        }
        for format in [Format::Gz, Format::Zip, Format::SevenZ] {
            assert!(!format.is_tar());
            assert!(tar_short_flag(format, 't').is_none());
            assert!(tar_verbose_flag(format).is_none());
        }
    }

    #[test]
    fn relative_names_reject_absolute_and_dotdot() {
        assert_eq!(clean_relative("a/b.txt"), Some(PathBuf::from("a/b.txt")));
        assert_eq!(clean_relative("./a"), Some(PathBuf::from("a")));
        assert_eq!(clean_relative("a//b"), Some(PathBuf::from("a/b")));
        assert_eq!(clean_relative("/etc/cron.d/x"), None);
        assert_eq!(clean_relative("../evil"), None);
        assert_eq!(clean_relative("a/../../evil"), None);
        assert_eq!(clean_relative(".."), None);
        assert_eq!(clean_relative(""), None);
        assert_eq!(clean_relative("."), None);
    }

    #[test]
    fn tar_escaping_is_undone_for_odd_names() {
        assert_eq!(unescape_tar_name("plain.txt").unwrap(), "plain.txt");
        assert_eq!(unescape_tar_name("a\\ b").unwrap(), "a b");
        assert_eq!(unescape_tar_name("a\\nb").unwrap(), "a\nb");
        assert_eq!(unescape_tar_name("tab\\there").unwrap(), "tab\there");
        assert_eq!(unescape_tar_name("back\\\\slash").unwrap(), "back\\slash");
        assert_eq!(
            unescape_tar_name("\\344\\270\\255").unwrap(),
            "中",
            "八进制转义按字节拼回 UTF-8"
        );
        assert_eq!(unescape_tar_name("中文.txt").unwrap(), "中文.txt");
    }

    #[test]
    fn unknown_tar_escape_is_rejected_not_guessed() {
        assert!(unescape_tar_name("a\\qb").is_none());
        assert!(unescape_tar_name("trailing\\").is_none());
    }

    #[test]
    fn tar_verbose_parsing_takes_type_and_size_only() {
        let out = "\
-rw-r--r-- 0/0 12 2024-01-01 00:00 plain.txt
drwxr-xr-x 0/0 0 2024-01-01 00:00 dir/
lrwxrwxrwx 0/0 9 2024-01-01 00:00 link -> /etc/passwd
hrw-r--r-- 0/0 0 2024-01-01 00:00 hard
brw-rw---- 0/0 0 2024-01-01 00:00 dev
prw-r--r-- 0/0 0 2024-01-01 00:00 fifo
";
        let rows = parse_tar_verbose(out).unwrap();
        assert_eq!(
            rows,
            vec![
                (Kind::File, 12),
                (Kind::Dir, 0),
                (Kind::Symlink, 9),
                (Kind::HardLink, 0),
                (Kind::Device, 0),
                (Kind::Pipe, 0),
            ]
        );
        assert!(parse_tar_verbose("nonsense line here").is_none());
    }

    #[test]
    fn zipinfo_parsing_skips_headers_and_reads_modes() {
        let out = "\
Archive:  a.zip
Zip file size: 123 bytes, number of entries: 2
-rw-r--r--  3.0 unx       10 tx defN 24-Jan-01 00:00 file.txt
lrwxrwxrwx  3.0 unx        5 tx stor 24-Jan-01 00:00 link
---------                     -------
2 files, 15 bytes uncompressed
";
        let rows = parse_zipinfo(out).unwrap();
        assert_eq!(rows, vec![(Kind::File, 10), (Kind::Symlink, 5)]);
        assert!(parse_zipinfo("-rw-r--r-- 3.0 unx ??? tx defN x y z").is_none());
    }

    #[test]
    fn limits_reject_entry_count_total_and_ratio() {
        let many: Vec<ArchiveEntry> = (0..=MAX_ENTRIES)
            .map(|i| ArchiveEntry {
                name: format!("f{i}"),
                kind: Kind::File,
                size: 1,
            })
            .collect();
        assert_eq!(
            check_limits(&many, u64::MAX).unwrap_err().kind(),
            "too_large"
        );

        let huge = vec![ArchiveEntry {
            name: "big".into(),
            kind: Kind::File,
            size: MAX_TOTAL_BYTES + 1,
        }];
        assert_eq!(
            check_limits(&huge, u64::MAX).unwrap_err().kind(),
            "too_large"
        );

        let bomb = vec![ArchiveEntry {
            name: "bomb".into(),
            kind: Kind::File,
            size: 200_000,
        }];
        assert_eq!(check_limits(&bomb, 100).unwrap_err().kind(), "too_large");
        assert!(check_limits(&bomb, 100_000).is_ok());
    }

    #[test]
    fn common_parent_finds_the_shared_directory() {
        let a = PathBuf::from("/tmp/x/a");
        let b = PathBuf::from("/tmp/x/b");
        assert_eq!(common_parent(&[a.clone(), b]), PathBuf::from("/tmp/x"));
        assert_eq!(common_parent(&[a]), PathBuf::from("/tmp/x"));
    }

    #[test]
    fn gzip_list_parsing_takes_the_uncompressed_column() {
        let out = "\
         compressed        uncompressed  ratio uncompressed_name
                 29                   3 -66.7% one
";
        assert_eq!(parse_gzip_list(out), Some(3));
        assert_eq!(parse_gzip_list("  30  0 0.0% empty\n"), Some(0));
        assert_eq!(parse_gzip_list(""), None);
        assert_eq!(
            parse_gzip_list("gzip: bad.gz: unexpected end of file"),
            None
        );
        assert_eq!(parse_gzip_list("  10  -1 0.0% x\n"), None);
    }

    #[test]
    fn seven_zip_listing_parses_windows_and_unix_entries() {
        let out = "\
7-Zip (z) 26.06 (x64) : Copyright (c) 1999-2026 Igor Pavlov : 2026-11-06

Listing archive: tree.7z

--
Path = tree.7z
Type = 7z
Physical Size = 209
Headers Size = 192

----------
Path = tree
Size = 0
Packed Size = 0
Attributes = DI
CRC =
Encrypted = -
Method =
Block =

Path = tree/a.txt
Size = 6
Packed Size = 17
Attributes = A -rw-r--r--
CRC = 363A3020
Encrypted = -
Method = LZMA2:12
Block = 0

Path = tree/link
Size = 11
Packed Size = 11
Attributes = A lrwxrwxrwx
CRC = 291FB90A
Encrypted = -
Method = Copy
Block = 0

Path = tree/pipe
Size = 0
Packed Size = 0
Attributes = A prw-r--r--
CRC =
Encrypted = -
Method =
Block =
";
        let entries = parse_7z_slt(out).unwrap();
        assert_eq!(entries.len(), 4);
        assert_eq!(entries[0].name, "tree");
        assert_eq!(entries[0].kind, Kind::Dir);
        assert_eq!(entries[0].size, 0);
        assert_eq!(entries[1].name, "tree/a.txt");
        assert_eq!(entries[1].kind, Kind::File);
        assert_eq!(entries[1].size, 6);
        assert_eq!(entries[2].kind, Kind::Symlink);
        assert_eq!(entries[3].kind, Kind::Pipe);
    }

    #[test]
    fn seven_zip_listing_keeps_spaces_in_names_and_rejects_ambiguity() {
        let ok = "\
----------
Path = a = b.txt
Size = 1
Packed Size = 1
Attributes = A -rw-r--r--

Path = lead
Size = 2
Packed Size = 2
Attributes = A -rw-r--r--
";
        let entries = parse_7z_slt(ok).unwrap();
        assert_eq!(entries[0].name, "a = b.txt");
        assert_eq!(entries[1].name, "lead");

        // 没有分隔行：分不清归档自身属性与条目，整包拒绝。
        assert!(parse_7z_slt("Path = a\nSize = 1\n").is_none());
        // 文件名里带换行伪造字段 → 同名 key 出现两次 → 拒绝。
        let injected = "\
----------
Path = evil
Size = 1
Size = 1
Attributes = A -rw-r--r--
";
        assert!(parse_7z_slt(injected).is_none());
        // 普通文件没有 Size：无法做总量/压缩比校验 → 拒绝。
        let no_size = "\
----------
Path = a
Attributes = A -rw-r--r--
";
        assert!(parse_7z_slt(no_size).is_none());
        // 目录没有 Size 可以按 0 处理。
        let dir = "\
----------
Path = d
Attributes = DI
";
        let entries = parse_7z_slt(dir).unwrap();
        assert_eq!(entries[0].kind, Kind::Dir);
        assert_eq!(entries[0].size, 0);
    }

    #[test]
    fn seven_zip_plan_skips_links_globs_and_backslashes() {
        let dest = temp_dir("plan-7z");
        let entries = vec![
            ArchiveEntry {
                name: "link".into(),
                kind: Kind::Symlink,
                size: 10,
            },
            ArchiveEntry {
                name: "back\\slash.txt".into(),
                kind: Kind::File,
                size: 1,
            },
            ArchiveEntry {
                name: "glob*.txt".into(),
                kind: Kind::File,
                size: 1,
            },
            ArchiveEntry {
                name: "ok.txt".into(),
                kind: Kind::File,
                size: 1,
            },
        ];
        let plan = build_plan(&entries, Format::SevenZ, &dest, false).unwrap();
        assert_eq!(plan.include.len(), 1);
        assert_eq!(plan.include[0].name, "ok.txt");
        assert_eq!(plan.skipped.len(), 3);
        let _ = std::fs::remove_dir_all(&dest);
    }

    #[test]
    fn a_file_that_has_children_blocks_itself_and_the_children() {
        // 正常文件系统里普通文件不可能有孩子；这是「软链被误报成文件」的
        // 典型形态，必须连同孩子一起跳过，不能先落软链再经它写出去。
        let dest = temp_dir("plan-file-children");
        let entries = vec![
            ArchiveEntry {
                name: "a".into(),
                kind: Kind::File,
                size: 1,
            },
            ArchiveEntry {
                name: "a/b.txt".into(),
                kind: Kind::File,
                size: 1,
            },
        ];
        let plan = build_plan(&entries, Format::SevenZ, &dest, false).unwrap();
        assert!(plan.include.is_empty(), "{:?}", plan.include);
        assert_eq!(plan.skipped.len(), 2);
        let _ = std::fs::remove_dir_all(&dest);
    }

    #[test]
    fn staged_tree_must_match_the_whitelist_exactly() {
        let root = temp_dir("staged-7z");
        std::fs::create_dir_all(root.join("src/sub")).unwrap();
        std::fs::write(root.join("src/a.txt"), "a").unwrap();
        std::fs::write(root.join("src/sub/b.txt"), "b").unwrap();

        let expected = vec![
            (PathBuf::from("src/a.txt"), false),
            (PathBuf::from("src/sub/b.txt"), false),
        ];
        verify_staged_tree(&root, &expected).unwrap();

        // 多出来一个未校验文件 → 拒绝。
        std::fs::write(root.join("src/extra"), "x").unwrap();
        let err = verify_staged_tree(&root, &expected).unwrap_err();
        assert_eq!(err.kind(), "forbidden");
        assert!(err.to_string().contains("extra"), "{err}");
        std::fs::remove_file(root.join("src/extra")).unwrap();

        // 清单里的文件没解出来 → 拒绝（用空目录，避免先撞上多余条目）。
        let empty = temp_dir("staged-7z-missing");
        let missing = vec![(PathBuf::from("a.txt"), false)];
        let err = verify_staged_tree(&empty, &missing).unwrap_err();
        assert!(err.to_string().contains("没有解出"), "{err}");
        let _ = std::fs::remove_dir_all(&empty);

        // 软链 → 拒绝。
        symlink("/etc/passwd", root.join("src/link")).unwrap();
        let err = verify_staged_tree(&root, &expected).unwrap_err();
        assert_eq!(err.kind(), "forbidden");
        assert!(err.to_string().contains("软链"), "{err}");

        let _ = std::fs::remove_dir_all(&root);
    }

    // ── 压缩（真实命令）───────────────────────────────────────────────

    #[test]
    fn tar_round_trip_keeps_content() {
        if !have("tar") {
            eprintln!("跳过：未安装 tar");
            return;
        }
        let data = temp_dir("data-rt");
        let work = temp_dir("work-rt");
        let fs = fs_with(&data);
        let src = work.join("tree");
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::write(src.join("a.txt"), "hello tar\n").unwrap();
        std::fs::write(src.join("sub/b.txt"), "nested\n").unwrap();
        let archive = work.join("out.tar.gz");

        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(fs.compress(std::slice::from_ref(&src), &archive, Format::TarGz))
            .unwrap();
        assert!(archive.is_file());
        let dest = work.join("extracted");
        let report = rt
            .block_on(fs.extract(&archive, &dest, ExtractOpts { overwrite: false }))
            .unwrap();
        assert_eq!(report.files, 2);
        assert_eq!(
            std::fs::read_to_string(dest.join("tree/a.txt")).unwrap(),
            "hello tar\n"
        );
        assert_eq!(
            std::fs::read_to_string(dest.join("tree/sub/b.txt")).unwrap(),
            "nested\n"
        );
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn tar_round_trip_handles_newline_space_and_chinese_names() {
        if !have("tar") {
            eprintln!("跳过：未安装 tar");
            return;
        }
        let data = temp_dir("data-odd");
        let work = temp_dir("work-odd");
        let fs = fs_with(&data);
        let src = work.join("odd");
        std::fs::create_dir_all(&src).unwrap();
        for name in ["a b.txt", "line\nbreak.txt", "中文.txt"] {
            std::fs::write(src.join(name), name.as_bytes()).unwrap();
        }
        let archive = work.join("odd.tar.gz");
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(fs.compress(std::slice::from_ref(&src), &archive, Format::TarGz))
            .unwrap();
        let dest = work.join("out");
        rt.block_on(fs.extract(&archive, &dest, ExtractOpts::default()))
            .unwrap();
        for name in ["a b.txt", "line\nbreak.txt", "中文.txt"] {
            assert!(dest.join("odd").join(name).is_file(), "{name:?} 没有解出来");
        }
        assert_eq!(
            std::fs::read(dest.join("odd/line\nbreak.txt")).unwrap(),
            b"line\nbreak.txt"
        );
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn compress_destination_inside_a_source_is_refused() {
        let data = temp_dir("data-self");
        let work = temp_dir("work-self");
        let fs = fs_with(&data);
        let src = work.join("dir");
        std::fs::create_dir(&src).unwrap();
        let dest = src.join("inside.tar.gz");
        let rt = tokio::runtime::Runtime::new().unwrap();
        let err = rt
            .block_on(fs.compress(std::slice::from_ref(&src), &dest, Format::TarGz))
            .unwrap_err();
        assert!(err.to_string().contains("之内"), "{err}");
        assert!(!dest.exists());
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn compress_missing_source_is_not_found() {
        let data = temp_dir("data-missing");
        let work = temp_dir("work-missing");
        let fs = fs_with(&data);
        let rt = tokio::runtime::Runtime::new().unwrap();
        let err = rt
            .block_on(fs.compress(&[work.join("nope")], &work.join("x.tar.gz"), Format::TarGz))
            .unwrap_err();
        assert_eq!(err.kind(), "not_found");
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn compress_without_the_tool_reports_unavailable_and_leaves_no_temp() {
        let data = temp_dir("data-notool");
        let work = temp_dir("work-notool");
        // MockRunner 没打桩 → Unavailable。
        let fs = fs_mock(&data, MockRunner::new());
        let src = work.join("a.txt");
        std::fs::write(&src, "x").unwrap();
        let dest = work.join("a.tar.gz");
        let rt = tokio::runtime::Runtime::new().unwrap();
        let err = rt
            .block_on(fs.compress(&[src], &dest, Format::TarGz))
            .unwrap_err();
        assert_eq!(err.kind(), "unavailable");
        assert_eq!(err.to_string(), "未安装 tar");
        let leftovers: Vec<String> = std::fs::read_dir(&work)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains(".zaobot-tmp-"))
            .collect();
        assert!(leftovers.is_empty(), "失败后不该留半截包：{leftovers:?}");
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn zip_missing_reports_the_documented_message() {
        let data = temp_dir("data-nozip");
        let work = temp_dir("work-nozip");
        let fs = fs_mock(&data, MockRunner::new());
        let src = work.join("a.txt");
        std::fs::write(&src, "x").unwrap();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let err = rt
            .block_on(fs.compress(&[src], &work.join("a.zip"), Format::Zip))
            .unwrap_err();
        assert_eq!(err.kind(), "unavailable");
        assert_eq!(err.to_string(), "未安装 zip");
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn zip_round_trip_when_zip_is_installed() {
        if !have("zip") || !have("unzip") {
            eprintln!("跳过：未安装 zip");
            return;
        }
        let data = temp_dir("data-zip");
        let work = temp_dir("work-zip");
        let fs = fs_with(&data);
        let src = work.join("tree");
        std::fs::create_dir(&src).unwrap();
        std::fs::write(src.join("a.txt"), "zip content").unwrap();
        let archive = work.join("out.zip");
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(fs.compress(&[src], &archive, Format::Zip))
            .unwrap();
        let dest = work.join("unpacked");
        let report = rt
            .block_on(fs.extract(&archive, &dest, ExtractOpts::default()))
            .unwrap();
        assert_eq!(report.files, 1);
        assert_eq!(
            std::fs::read_to_string(dest.join("tree/a.txt")).unwrap(),
            "zip content"
        );
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    /// 每个 tar 变体都压缩/解压往返一次；压缩工具缺失的变体跳过。
    #[test]
    fn tar_variants_round_trip() {
        if !have("tar") {
            eprintln!("跳过：未安装 tar");
            return;
        }
        let cases: [(Format, &str, Option<&str>); 5] = [
            (Format::Tar, "out.tar", None),
            (Format::TarGz, "out.tar.gz", None),
            (Format::TarBz2, "out.tar.bz2", Some("bzip2")),
            (Format::TarXz, "out.tar.xz", Some("xz")),
            (Format::TarZst, "out.tar.zst", Some("zstd")),
        ];
        for (format, archive_name, tool) in cases {
            if let Some(tool) = tool {
                if !have_arg(tool, "--version") {
                    eprintln!("跳过 {archive_name}：未安装 {tool}");
                    continue;
                }
            }
            let data = temp_dir("data-tarvar");
            let work = temp_dir("work-tarvar");
            let fs = fs_with(&data);
            let src = work.join("tree");
            std::fs::create_dir_all(src.join("sub")).unwrap();
            std::fs::write(src.join("a.txt"), "hello").unwrap();
            std::fs::write(src.join("sub/b.txt"), "nested").unwrap();
            let archive = work.join(archive_name);
            let rt = tokio::runtime::Runtime::new().unwrap();
            rt.block_on(fs.compress(std::slice::from_ref(&src), &archive, format))
                .unwrap();
            assert!(archive.is_file(), "{archive_name} 没有生成");
            let dest = work.join("out");
            let report = rt
                .block_on(fs.extract(&archive, &dest, ExtractOpts::default()))
                .unwrap();
            assert_eq!(report.files, 2, "{archive_name}");
            assert_eq!(
                std::fs::read_to_string(dest.join("tree/a.txt")).unwrap(),
                "hello",
                "{archive_name}"
            );
            assert_eq!(
                std::fs::read_to_string(dest.join("tree/sub/b.txt")).unwrap(),
                "nested",
                "{archive_name}"
            );
            assert_eq!(
                Format::from_path(&archive),
                Some(format),
                "{archive_name} 的扩展名要能被识别"
            );
            let _ = std::fs::remove_dir_all(&data);
            let _ = std::fs::remove_dir_all(&work);
        }
    }

    #[test]
    fn gzip_single_file_round_trip() {
        if !have_arg("gzip", "--version") {
            eprintln!("跳过：未安装 gzip");
            return;
        }
        let data = temp_dir("data-gz");
        let work = temp_dir("work-gz");
        let fs = fs_with(&data);
        let src = work.join("note.txt");
        std::fs::write(&src, "hello gzip\n").unwrap();
        let archive = work.join("note.txt.gz");
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(fs.compress(std::slice::from_ref(&src), &archive, Format::Gz))
            .unwrap();
        let magic = std::fs::read(&archive).unwrap();
        assert_eq!(&magic[..2], &[0x1f, 0x8b], "不是 gzip 文件");

        let dest = work.join("out");
        let report = rt
            .block_on(fs.extract(&archive, &dest, ExtractOpts::default()))
            .unwrap();
        assert_eq!(report.files, 1);
        assert_eq!(report.bytes, 11);
        assert_eq!(
            std::fs::read_to_string(dest.join("note.txt")).unwrap(),
            "hello gzip\n",
            "解压结果要去掉 .gz"
        );
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn gzip_refuses_multiple_sources_and_non_gz_destinations() {
        let data = temp_dir("data-gz-bad");
        let work = temp_dir("work-gz-bad");
        let fs = fs_with(&data);
        let a = work.join("a.txt");
        let b = work.join("b.txt");
        std::fs::write(&a, "a").unwrap();
        std::fs::write(&b, "b").unwrap();
        let rt = tokio::runtime::Runtime::new().unwrap();

        let err = rt
            .block_on(fs.compress(&[a.clone(), b], &work.join("x.gz"), Format::Gz))
            .unwrap_err();
        assert_eq!(err.kind(), "io");
        assert!(err.to_string().contains("单个"), "{err}");
        assert!(!work.join("x.gz").exists());

        let err = rt
            .block_on(fs.compress(std::slice::from_ref(&a), &work.join("x.tar"), Format::Gz))
            .unwrap_err();
        assert!(err.to_string().contains(".gz"), "{err}");
        assert!(!work.join("x.tar").exists());

        let err = rt
            .block_on(fs.compress(std::slice::from_ref(&a), &work.join("x.tar.gz"), Format::Gz))
            .unwrap_err();
        assert!(err.to_string().contains(".tar.gz"), "{err}");

        let dir = work.join("dir");
        std::fs::create_dir(&dir).unwrap();
        let err = rt
            .block_on(fs.compress(&[dir], &work.join("dir.gz"), Format::Gz))
            .unwrap_err();
        assert!(err.to_string().contains("普通文件"), "{err}");

        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn gzip_missing_reports_unavailable_and_leaves_no_temp() {
        let data = temp_dir("data-nogz");
        let work = temp_dir("work-nogz");
        let fs = fs_mock(&data, MockRunner::new());
        let src = work.join("a.txt");
        std::fs::write(&src, "x").unwrap();
        let dest = work.join("a.txt.gz");
        let rt = tokio::runtime::Runtime::new().unwrap();
        let err = rt
            .block_on(fs.compress(&[src], &dest, Format::Gz))
            .unwrap_err();
        assert_eq!(err.kind(), "unavailable");
        assert_eq!(err.to_string(), "未安装 gzip");
        assert!(!dest.exists());
        let leftovers: Vec<String> = std::fs::read_dir(&work)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains(".zaobot-tmp-"))
            .collect();
        assert!(leftovers.is_empty(), "失败后不该留半截包：{leftovers:?}");
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn gzip_reported_size_is_checked_before_extraction() {
        let data = temp_dir("data-gzbomb");
        let work = temp_dir("work-gzbomb");
        // 20 字节的归档，gzip -l 报 5000 万字节：压缩比远超 1000:1。
        let runner = MockRunner::new()
            .stub_args("gzip", &["--version"], CmdOutput::ok("gzip 1.12"))
            .stub_args(
                "gzip",
                &["-l"],
                CmdOutput::ok(
                    "         compressed        uncompressed  ratio uncompressed_name\n\
                                     20            50000000  -1.0% bomb\n",
                ),
            );
        let fs = fs_mock(&data, runner);
        let archive = dummy_archive(&work, "bomb.gz");
        let rt = tokio::runtime::Runtime::new().unwrap();
        let err = rt
            .block_on(fs.extract(&archive, &work.join("out"), ExtractOpts::default()))
            .unwrap_err();
        assert_eq!(err.kind(), "too_large");
        assert!(!work.join("out").exists(), "校验没过就不该建目标目录");
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn gzip_rejects_a_corrupt_trailer() {
        if !have_arg("gzip", "--version") {
            eprintln!("跳过：未安装 gzip");
            return;
        }
        // 把尾部 ISIZE 改掉：GNU gzip -l 会直接报 length error。无论
        // 是清单阶段还是解压阶段发现，都不能把内容解出来。
        let data = temp_dir("data-gzbad");
        let work = temp_dir("work-gzbad");
        let raw = work.join("raw.txt");
        std::fs::write(&raw, "hello\n").unwrap();
        let archive = work.join("fake.gz");
        let status = Command::new("gzip")
            .arg("-c")
            .arg(&raw)
            .stdout(std::fs::File::create(&archive).unwrap())
            .status()
            .unwrap();
        assert!(status.success());
        let mut bytes = std::fs::read(&archive).unwrap();
        let len = bytes.len();
        bytes[len - 4..].copy_from_slice(&10u32.to_le_bytes());
        std::fs::write(&archive, &bytes).unwrap();

        let fs = fs_with(&data);
        let rt = tokio::runtime::Runtime::new().unwrap();
        let err = rt
            .block_on(fs.extract(&archive, &work.join("out"), ExtractOpts::default()))
            .unwrap_err();
        assert_eq!(err.kind(), "command_failed", "{err}");
        assert!(!work.join("out").exists());
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn zstd_missing_reports_unavailable_for_tar_zst() {
        let data = temp_dir("data-nozstd");
        let work = temp_dir("work-nozstd");
        let fs = fs_mock(&data, MockRunner::new());
        let src = work.join("a.txt");
        std::fs::write(&src, "x").unwrap();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let err = rt
            .block_on(fs.compress(&[src], &work.join("a.tar.zst"), Format::TarZst))
            .unwrap_err();
        assert_eq!(err.kind(), "unavailable");
        assert!(err.to_string().contains("未安装 zstd"), "{err}");

        let archive = dummy_archive(&work, "a.tar.zst");
        let err = rt
            .block_on(fs.extract(&archive, &work.join("out"), ExtractOpts::default()))
            .unwrap_err();
        assert_eq!(err.kind(), "unavailable");
        assert!(err.to_string().contains("未安装 zstd"), "{err}");
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn seven_zip_missing_reports_unavailable() {
        let data = temp_dir("data-no7z");
        let work = temp_dir("work-no7z");
        let fs = fs_mock(&data, MockRunner::new());
        let src = work.join("a.txt");
        std::fs::write(&src, "x").unwrap();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let err = rt
            .block_on(fs.compress(&[src], &work.join("a.7z"), Format::SevenZ))
            .unwrap_err();
        assert_eq!(err.kind(), "unavailable");
        assert!(err.to_string().contains("未安装 7z"), "{err}");

        let archive = dummy_archive(&work, "a.7z");
        let err = rt
            .block_on(fs.extract(&archive, &work.join("out"), ExtractOpts::default()))
            .unwrap_err();
        assert_eq!(err.kind(), "unavailable");
        assert!(err.to_string().contains("未安装 7z"), "{err}");
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    fn seven_zip_listing_stub(listing: &str) -> MockRunner {
        MockRunner::new()
            .stub_args("7z", &["i"], CmdOutput::ok(""))
            .stub_args("7z", &["l"], CmdOutput::ok(listing))
    }

    #[test]
    fn seven_zip_rejects_parent_traversal_and_absolute_paths() {
        for evil in ["../evil", "/etc/cron.d/pwn"] {
            let data = temp_dir("data-7zevil");
            let work = temp_dir("work-7zevil");
            let listing = format!(
                "----------
Path = {evil}
Size = 10
Packed Size = 10
Attributes = A -rw-r--r--
"
            );
            let fs = fs_mock(&data, seven_zip_listing_stub(&listing));
            let archive = dummy_archive(&work, "evil.7z");
            let rt = tokio::runtime::Runtime::new().unwrap();
            let err = rt
                .block_on(fs.extract(&archive, &work.join("out"), ExtractOpts::default()))
                .unwrap_err();
            assert_eq!(err.kind(), "forbidden", "{evil}");
            assert!(err.to_string().contains(evil), "{err}");
            let _ = std::fs::remove_dir_all(&data);
            let _ = std::fs::remove_dir_all(&work);
        }
    }

    #[test]
    fn seven_zip_round_trip_and_symlink_skip_when_installed() {
        let Some(program) = have_7z() else {
            eprintln!("跳过：未安装 7z / 7zz / 7za");
            return;
        };
        let data = temp_dir("data-7z");
        let work = temp_dir("work-7z");
        let fs = fs_with(&data);
        let src = work.join("tree");
        std::fs::create_dir(&src).unwrap();
        std::fs::write(src.join("a.txt"), "hello 7z").unwrap();
        let archive = work.join("tree.7z");
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(fs.compress(std::slice::from_ref(&src), &archive, Format::SevenZ))
            .unwrap();
        let dest = work.join("out");
        let report = rt
            .block_on(fs.extract(&archive, &dest, ExtractOpts::default()))
            .unwrap();
        assert_eq!(report.files, 1);
        assert_eq!(
            std::fs::read_to_string(dest.join("tree/a.txt")).unwrap(),
            "hello 7z"
        );
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);

        // 用 -snl 造一个「软链存成软链」的包，解压时必须跳过软链、
        // 只落普通文件。
        let data = temp_dir("data-7zlink");
        let work = temp_dir("work-7zlink");
        let fs = fs_with(&data);
        let stage = work.join("stage");
        let outside = work.join("outside");
        std::fs::create_dir_all(&stage).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(stage.join("aaa.txt"), "aaa").unwrap();
        symlink(&outside, stage.join("lnk")).unwrap();
        let archive = work.join("links.7z");
        let status = Command::new(program)
            .args(["a", "-snl", "-t7z"])
            .arg(&archive)
            .arg("--")
            .arg("stage")
            .current_dir(&work)
            .status()
            .unwrap();
        assert!(status.success(), "构造 7z 软链包失败");
        let dest = work.join("out");
        let report = rt
            .block_on(fs.extract(&archive, &dest, ExtractOpts::default()))
            .unwrap();
        assert!(!dest.join("stage/lnk").exists(), "软链不该被解出来");
        assert!(
            report.skipped.iter().any(|s| s.ends_with("lnk")),
            "{:?}",
            report.skipped
        );
        assert_eq!(report.files, 1);
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    // ── 解压安全（MockRunner）────────────────────────────────────────

    #[test]
    fn truncated_listing_rejects_whole_archive() {
        let data = temp_dir("data-trunc");
        let work = temp_dir("work-trunc");
        let names = "a.txt\n…（输出被截断，原始 33554432 字节）\n";
        let runner = MockRunner::new().stub_args("tar", &["-tzf"], CmdOutput::ok(names));
        let fs = fs_mock(&data, runner);
        let archive = dummy_archive(&work, "a.tar.gz");
        let dest = work.join("out");
        let rt = tokio::runtime::Runtime::new().unwrap();
        let err = rt
            .block_on(fs.extract(&archive, &dest, ExtractOpts::default()))
            .unwrap_err();
        assert_eq!(err.kind(), "io");
        assert!(err.to_string().contains("截断"), "{err}");
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn extract_rejects_parent_traversal() {
        let data = temp_dir("data-evil");
        let work = temp_dir("work-evil");
        let runner = tar_stubs("../evil\n", "-rw-r--r-- 0/0 10 2024-01-01 00:00 ../evil\n");
        let fs = fs_mock(&data, runner);
        let archive = dummy_archive(&work, "evil.tar.gz");
        let rt = tokio::runtime::Runtime::new().unwrap();
        let err = rt
            .block_on(fs.extract(&archive, &work.join("out"), ExtractOpts::default()))
            .unwrap_err();
        assert_eq!(err.kind(), "forbidden");
        assert!(err.to_string().contains("../evil"), "{err}");
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn extract_rejects_absolute_paths() {
        let data = temp_dir("data-abs");
        let work = temp_dir("work-abs");
        let runner = tar_stubs(
            "/etc/cron.d/pwn\n",
            "-rw-r--r-- 0/0 1 2024-01-01 00:00 /etc/cron.d/pwn\n",
        );
        let fs = fs_mock(&data, runner);
        let archive = dummy_archive(&work, "abs.tar.gz");
        let rt = tokio::runtime::Runtime::new().unwrap();
        let err = rt
            .block_on(fs.extract(&archive, &work.join("out"), ExtractOpts::default()))
            .unwrap_err();
        assert_eq!(err.kind(), "forbidden");
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn extract_skips_symlink_hardlink_device_and_pipe_entries() {
        let data = temp_dir("data-skip");
        let work = temp_dir("work-skip");
        let names = "link\nhard\ndev\nfifo\n";
        let verbose = "\
lrwxrwxrwx 0/0 9 2024-01-01 00:00 link
hrw-r--r-- 0/0 0 2024-01-01 00:00 hard
brw-rw---- 0/0 0 2024-01-01 00:00 dev
prw-r--r-- 0/0 0 2024-01-01 00:00 fifo
";
        let fs = fs_mock(&data, tar_stubs(names, verbose));
        let archive = dummy_archive(&work, "skip.tar.gz");
        let rt = tokio::runtime::Runtime::new().unwrap();
        let report = rt
            .block_on(fs.extract(&archive, &work.join("out"), ExtractOpts::default()))
            .unwrap();
        assert_eq!(report.files, 0);
        assert_eq!(report.skipped.len(), 4);
        for name in ["link", "hard", "dev", "fifo"] {
            assert!(report.skipped.iter().any(|s| s == name), "{name} 未报告");
        }
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn extract_rejects_a_listing_that_does_not_parse() {
        let data = temp_dir("data-parse");
        let work = temp_dir("work-parse");
        let runner = tar_stubs("a.txt\n", "not a tar listing\n");
        let fs = fs_mock(&data, runner);
        let archive = dummy_archive(&work, "bad.tar.gz");
        let rt = tokio::runtime::Runtime::new().unwrap();
        let err = rt
            .block_on(fs.extract(&archive, &work.join("out"), ExtractOpts::default()))
            .unwrap_err();
        assert_eq!(err.kind(), "io");
        assert!(err.to_string().contains("解析失败"), "{err}");
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn entry_count_mismatch_between_name_and_verbose_lists_is_rejected() {
        let data = temp_dir("data-count");
        let work = temp_dir("work-count");
        let runner = tar_stubs(
            "a.txt\nb.txt\n",
            "-rw-r--r-- 0/0 1 2024-01-01 00:00 a.txt\n",
        );
        let fs = fs_mock(&data, runner);
        let archive = dummy_archive(&work, "count.tar.gz");
        let rt = tokio::runtime::Runtime::new().unwrap();
        let err = rt
            .block_on(fs.extract(&archive, &work.join("out"), ExtractOpts::default()))
            .unwrap_err();
        assert!(err.to_string().contains("行数"), "{err}");
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn zip_symlink_mode_is_skipped() {
        let data = temp_dir("data-zlink");
        let work = temp_dir("work-zlink");
        let names = "lnk\nfile.txt\n";
        let info = "\
Archive:  x.zip
Zip file size: 1 bytes, number of entries: 2
lrwxrwxrwx  3.0 unx        5 tx stor 24-Jan-01 00:00 lnk
-rw-r--r--  3.0 unx        1 tx defN 24-Jan-01 00:00 file.txt
---------                     -------
2 files, 6 bytes uncompressed
";
        let runner = MockRunner::new()
            .stub_args("unzip", &["-Z", "-1"], CmdOutput::ok(names))
            .stub_args("unzip", &["-Z", "-l"], CmdOutput::ok(info))
            .stub_ok("unzip", "");
        let fs = fs_mock(&data, runner);
        let archive = dummy_archive(&work, "x.zip");
        let rt = tokio::runtime::Runtime::new().unwrap();
        let report = rt
            .block_on(fs.extract(&archive, &work.join("out"), ExtractOpts::default()))
            .unwrap();
        assert_eq!(report.files, 1);
        assert!(report.skipped.iter().any(|s| s == "lnk"));
        assert!(!report.skipped.iter().any(|s| s == "file.txt"));
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn zip_member_names_with_glob_characters_are_skipped_not_guessed() {
        let data = temp_dir("data-zglob");
        let work = temp_dir("work-zglob");
        let names = "a[1].txt\n";
        let info = "\
-rw-r--r--  3.0 unx        1 tx defN 24-Jan-01 00:00 a[1].txt
";
        let runner = MockRunner::new()
            .stub_args("unzip", &["-Z", "-1"], CmdOutput::ok(names))
            .stub_args("unzip", &["-Z", "-l"], CmdOutput::ok(info))
            .stub_ok("unzip", "");
        let fs = fs_mock(&data, runner);
        let archive = dummy_archive(&work, "g.zip");
        let rt = tokio::runtime::Runtime::new().unwrap();
        let report = rt
            .block_on(fs.extract(&archive, &work.join("out"), ExtractOpts::default()))
            .unwrap();
        assert_eq!(report.files, 0);
        assert!(report.skipped.iter().any(|s| s == "a[1].txt"));
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    // ── 解压安全（真实 tar）──────────────────────────────────────────

    #[test]
    fn real_tar_skips_symlink_and_hardlink_entries() {
        if !have("tar") {
            eprintln!("跳过：未安装 tar");
            return;
        }
        let data = temp_dir("data-links");
        let work = temp_dir("work-links");
        let fs = fs_with(&data);
        let src = work.join("src");
        let outside = work.join("outside");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(src.join("aaa.txt"), "aaa").unwrap();
        std::fs::hard_link(src.join("aaa.txt"), src.join("zzz-hard")).unwrap();
        symlink(&outside, src.join("lnk")).unwrap();
        let archive = work.join("links.tar.gz");
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(fs.compress(&[src], &archive, Format::TarGz))
            .unwrap();
        let dest = work.join("out");
        let report = rt
            .block_on(fs.extract(&archive, &dest, ExtractOpts::default()))
            .unwrap();
        assert!(!dest.join("src/lnk").exists(), "软链不该被解出来");
        assert!(report.skipped.iter().any(|s| s.ends_with("lnk")));
        assert_eq!(report.files, 1, "硬链接只落一个普通文件");
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn real_tar_cannot_write_through_an_archive_symlink() {
        if !have("tar") {
            eprintln!("跳过：未安装 tar");
            return;
        }
        let data = temp_dir("data-through");
        let work = temp_dir("work-through");
        let fs = fs_with(&data);
        let stage = work.join("stage");
        let outside = work.join("outside");
        std::fs::create_dir_all(&stage).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("evil"), "evil").unwrap();
        symlink(&outside, stage.join("lnk")).unwrap();
        // 经软链真的写一个文件出来，再把「软链 + 经软链的文件」显式打进包。
        std::fs::write(stage.join("lnk/evil"), "evil").unwrap();
        let archive = work.join("evil.tar.gz");
        let status = Command::new("tar")
            .args(["--no-recursion", "-czf"])
            .arg(&archive)
            .arg("-C")
            .arg(&stage)
            .arg("lnk")
            .arg("lnk/evil")
            .status()
            .unwrap();
        assert!(status.success(), "构造恶意包失败");

        let dest = work.join("out");
        let report = rt_block(fs.extract(&archive, &dest, ExtractOpts::default()));
        assert!(report.skipped.iter().any(|s| s == "lnk"));
        assert!(
            report.skipped.iter().any(|s| s == "lnk/evil"),
            "经软链写入的条目也要跳过：{:?}",
            report.skipped
        );
        assert!(!dest.join("lnk").exists());
        assert!(outside.join("evil").exists());
        assert!(!dest.join("lnk/evil").exists());
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn preexisting_symlink_in_destination_blocks_entries_under_it() {
        if !have("tar") {
            eprintln!("跳过：未安装 tar");
            return;
        }
        let data = temp_dir("data-prelink");
        let work = temp_dir("work-prelink");
        let fs = fs_with(&data);
        let stage = work.join("stage");
        let stage_outside = work.join("stage-outside");
        std::fs::create_dir_all(&stage).unwrap();
        std::fs::create_dir_all(&stage_outside).unwrap();
        std::fs::write(stage_outside.join("evil"), "evil").unwrap();
        symlink(&stage_outside, stage.join("lnk")).unwrap();
        std::fs::write(stage.join("lnk/evil"), "evil").unwrap();
        let archive = work.join("pre.tar.gz");
        let status = Command::new("tar")
            .args(["--no-recursion", "-czf"])
            .arg(&archive)
            .arg("-C")
            .arg(&stage)
            .arg("lnk")
            .arg("lnk/evil")
            .status()
            .unwrap();
        assert!(status.success());

        let dest = work.join("out");
        let dest_outside = work.join("dest-outside");
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::create_dir_all(&dest_outside).unwrap();
        symlink(&dest_outside, dest.join("lnk")).unwrap();
        let report = rt_block(fs.extract(&archive, &dest, ExtractOpts::default()));
        assert!(report.skipped.iter().any(|s| s == "lnk/evil"));
        assert!(
            report.warnings.iter().any(|w| w.contains("lnk")),
            "{:?}",
            report.warnings
        );
        assert!(
            std::fs::read_dir(&dest_outside).unwrap().next().is_none(),
            "不能经目标目录里的软链写出去"
        );
        assert!(dest.join("lnk").exists());
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn real_tar_keeps_empty_directories() {
        if !have("tar") {
            eprintln!("跳过：未安装 tar");
            return;
        }
        let data = temp_dir("data-empty");
        let work = temp_dir("work-empty");
        let fs = fs_with(&data);
        let src = work.join("src");
        std::fs::create_dir_all(src.join("empty")).unwrap();
        std::fs::write(src.join("a.txt"), "a").unwrap();
        let archive = work.join("empty.tar.gz");
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(fs.compress(&[src], &archive, Format::TarGz))
            .unwrap();
        let dest = work.join("out");
        let report = rt
            .block_on(fs.extract(&archive, &dest, ExtractOpts::default()))
            .unwrap();
        assert_eq!(report.files, 1);
        assert!(dest.join("src/empty").is_dir(), "空目录要落盘");
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn extract_without_overwrite_skips_existing_files() {
        if !have("tar") {
            eprintln!("跳过：未安装 tar");
            return;
        }
        let data = temp_dir("data-ovr");
        let work = temp_dir("work-ovr");
        let fs = fs_with(&data);
        let src = work.join("src");
        std::fs::create_dir(&src).unwrap();
        std::fs::write(src.join("a.txt"), "from archive").unwrap();
        let archive = work.join("a.tar.gz");
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(fs.compress(&[src], &archive, Format::TarGz))
            .unwrap();

        let dest = work.join("out");
        std::fs::create_dir_all(dest.join("src")).unwrap();
        std::fs::write(dest.join("src/a.txt"), "keep me").unwrap();
        let report = rt
            .block_on(fs.extract(&archive, &dest, ExtractOpts { overwrite: false }))
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(dest.join("src/a.txt")).unwrap(),
            "keep me"
        );
        assert!(report.skipped.iter().any(|s| s == "src/a.txt"));
        assert_eq!(report.files, 0);

        let report = rt
            .block_on(fs.extract(&archive, &dest, ExtractOpts { overwrite: true }))
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(dest.join("src/a.txt")).unwrap(),
            "from archive"
        );
        assert_eq!(report.files, 1);
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    // ── 越界扫描 ─────────────────────────────────────────────────────

    #[test]
    fn escape_scan_flags_a_symlink_that_points_outside() {
        let work = temp_dir("work-scan");
        let outside = temp_dir("outside-scan");
        let root = work.join("dest");
        std::fs::create_dir_all(&root).unwrap();
        symlink(&outside, root.join("lnk")).unwrap();
        let (offenders, warnings) = scan_escapes(&root, &HashSet::new());
        assert_eq!(offenders.len(), 1);
        assert!(warnings.is_empty());
        let _ = std::fs::remove_dir_all(&work);
        let _ = std::fs::remove_dir_all(&outside);
    }

    #[test]
    fn escape_scan_reports_preexisting_links_as_warnings_only() {
        let work = temp_dir("work-scan2");
        let outside = temp_dir("outside-scan2");
        let root = work.join("dest");
        std::fs::create_dir_all(&root).unwrap();
        let link = root.join("lnk");
        symlink(&outside, &link).unwrap();
        let preexisting: HashSet<PathBuf> = [link.clone()].into_iter().collect();
        let (offenders, warnings) = scan_escapes(&root, &preexisting);
        assert!(offenders.is_empty(), "原有软链不是我们的产物");
        assert_eq!(warnings.len(), 1);
        assert!(link.exists());
        let _ = std::fs::remove_dir_all(&work);
        let _ = std::fs::remove_dir_all(&outside);
    }

    fn rt_block<T>(future: impl std::future::Future<Output = Result<T, FileError>>) -> T {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(future).unwrap()
    }
}
