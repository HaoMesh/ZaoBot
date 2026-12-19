//! ZAOBOTENC 备份加密容器 v1（C3）。
//!
//! 容器是纯 Rust 实现的流式认证加密：Argon2id 派生 32 字节密钥，
//! AES-256-GCM 通过 RustCrypto `aead` 的 STREAM(BE32) 构造按 1 MiB 分块认证。
//! STREAM 的 counter 与 last 标志能发现重排、删除与截断；每条记录的 AAD 都是
//! 64 字节文件头，改头会直接让所有 tag 失效。
//!
//! 文件布局：
//!
//! ```text
//! header(64) + check_record(16+16) + data_record... + trailer_record(40+16)
//! ```
//!
//! check 记录（位置 0）用来在创建任何明文临时文件之前验证口令与头部；
//! trailer 是最后一条记录，携带明文总长与 SHA-256，防止「tag 都对但内容少一段」。
//!
//! 口令只从交互终端（rpassword，`/dev/tty`，不回显）或 0600 口令文件读取；
//! 不读命令行参数、不读环境变量。`Passphrase` 使用 `Zeroizing`，Debug 隐藏内容。

use crate::backup::BackupError;
use aes_gcm::aead::Payload;
use aes_gcm::aead::generic_array::GenericArray;
use aes_gcm::aead::stream::{DecryptorBE32, EncryptorBE32};
use aes_gcm::{Aes256Gcm, KeyInit};
use argon2::{Algorithm, Argon2, Params, Version};
use rand::RngCore;
use sha2::{Digest, Sha256};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use zeroize::Zeroizing;

// ---------------------------------------------------------------------------
// 容器常量
// ---------------------------------------------------------------------------

pub const MAGIC: &[u8; 8] = b"ZAOBOT01";
pub const HEADER_LEN: usize = 64;
pub const FORMAT_VERSION: u8 = 1;
pub const ALG_AES256_GCM: u8 = 1;
pub const KDF_ARGON2ID: u8 = 1;
pub const NONCE_PREFIX_LEN: usize = 7;
pub const TAG_LEN: usize = 16;
pub const CHECK_LEN: usize = 16;
pub const CHECK_RECORD_LEN: usize = CHECK_LEN + TAG_LEN;
pub const TRAILER_LEN: usize = 40;
pub const TRAILER_RECORD_LEN: usize = TRAILER_LEN + TAG_LEN;
/// 最小合法文件：头 + check + 空明文 trailer。
pub const MIN_FILE_LEN: usize = HEADER_LEN + CHECK_RECORD_LEN + TRAILER_RECORD_LEN;
pub const DEFAULT_CHUNK_SIZE: usize = 1024 * 1024;
pub const MAX_CHUNK_SIZE: usize = 1024 * 1024;

pub const MIN_PASSPHRASE_LEN: usize = 8;
pub const WEAK_PASSPHRASE_LEN: usize = 12;
pub const RECOMMENDED_PASSPHRASE_LEN: usize = 16;
pub const MAX_PASSPHRASE_BYTES: usize = 4096;

/// check 记录的固定明文。值本身不是秘密，只用来确认口令/头没被换掉。
const CHECK_MARKER: &[u8; CHECK_LEN] = b"zaobot-backup-v1";

// 解密头部时允许的 KDF 边界，必须在 Argon2 分配之前检查。
const MIN_M_COST_KIB: u32 = 8 * 1024;
const MAX_M_COST_KIB: u32 = 256 * 1024;
const MIN_T_COST: u32 = 1;
const MAX_T_COST: u32 = 6;
const MIN_P_COST: u32 = 1;
const MAX_P_COST: u32 = 4;

// ---------------------------------------------------------------------------
// 密钥派生参数与头部
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KdfParams {
    pub m_cost_kib: u32,
    pub t_cost: u32,
    pub p_cost: u32,
}

impl KdfParams {
    /// 生产参数：Argon2id 64 MiB / 3 轮 / 1 并行。
    pub const PRODUCTION: Self = Self {
        m_cost_kib: 65_536,
        t_cost: 3,
        p_cost: 1,
    };

    /// 测试参数：8 MiB / 1 轮，只用于单元测试，不写入 CLI 默认路径。
    #[cfg(test)]
    pub const FAST_FOR_TESTS: Self = Self {
        m_cost_kib: 8 * 1024,
        t_cost: 1,
        p_cost: 1,
    };

    fn validate(&self) -> Result<()> {
        if !(MIN_M_COST_KIB..=MAX_M_COST_KIB).contains(&self.m_cost_kib) {
            return Err(err(format!(
                "KDF 内存参数超出允许范围（{n} KiB；允许 8–256 MiB）",
                n = self.m_cost_kib
            )));
        }
        if !(MIN_T_COST..=MAX_T_COST).contains(&self.t_cost) {
            return Err(err(format!(
                "KDF 时间参数超出允许范围（{}；允许 1–6）",
                self.t_cost
            )));
        }
        if !(MIN_P_COST..=MAX_P_COST).contains(&self.p_cost) {
            return Err(err(format!(
                "KDF 并行参数超出允许范围（{}；允许 1–4）",
                self.p_cost
            )));
        }
        if self.m_cost_kib < 8 * self.p_cost {
            return Err(err("KDF 参数非法：内存必须至少为并行度的 8 倍"));
        }
        Ok(())
    }
}

/// 64 字节明文头部。salt/nonce 前缀可读，但整段头是所有 STREAM 记录的 AAD。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    pub m_cost_kib: u32,
    pub t_cost: u32,
    pub p_cost: u8,
    pub chunk_size: u32,
    pub salt: [u8; 16],
    pub nonce_prefix: [u8; NONCE_PREFIX_LEN],
}

impl Header {
    pub fn new(params: KdfParams, chunk_size: usize) -> Result<Self> {
        params.validate()?;
        if chunk_size == 0 || chunk_size > MAX_CHUNK_SIZE {
            return Err(err(format!(
                "加密块大小超出允许范围（{chunk_size}；允许 1–{MAX_CHUNK_SIZE} 字节）"
            )));
        }
        let mut salt = [0u8; 16];
        let mut nonce_prefix = [0u8; NONCE_PREFIX_LEN];
        let mut rng = rand::rngs::OsRng;
        rng.fill_bytes(&mut salt);
        rng.fill_bytes(&mut nonce_prefix);
        Ok(Self {
            m_cost_kib: params.m_cost_kib,
            t_cost: params.t_cost,
            p_cost: params.p_cost as u8,
            chunk_size: chunk_size as u32,
            salt,
            nonce_prefix,
        })
    }

    pub fn kdf_params(&self) -> KdfParams {
        KdfParams {
            m_cost_kib: self.m_cost_kib,
            t_cost: self.t_cost,
            p_cost: self.p_cost as u32,
        }
    }

    /// 序列化为固定 64 字节。未知字段留 0。
    pub fn encode(&self) -> [u8; HEADER_LEN] {
        let mut out = [0u8; HEADER_LEN];
        out[0..8].copy_from_slice(MAGIC);
        out[8] = FORMAT_VERSION;
        out[9] = ALG_AES256_GCM;
        out[10] = KDF_ARGON2ID;
        out[11] = 0; // flags
        out[12..16].copy_from_slice(&self.m_cost_kib.to_le_bytes());
        out[16..20].copy_from_slice(&self.t_cost.to_le_bytes());
        out[20] = self.p_cost;
        out[21] = NONCE_PREFIX_LEN as u8;
        out[22..24].copy_from_slice(&(HEADER_LEN as u16).to_le_bytes());
        out[24..28].copy_from_slice(&self.chunk_size.to_le_bytes());
        // 28..32 reserved
        out[32..48].copy_from_slice(&self.salt);
        out[48..55].copy_from_slice(&self.nonce_prefix);
        // 55..64 reserved2
        out
    }

    pub fn parse(bytes: &[u8; HEADER_LEN]) -> Result<Self> {
        if &bytes[0..8] != MAGIC {
            return Err(err("不是 ZAOBOTENC 加密备份"));
        }
        if bytes[8] != FORMAT_VERSION {
            return Err(err(format!(
                "加密备份格式版本 {} 不受支持（本程序支持 {FORMAT_VERSION}）；请升级面板",
                bytes[8]
            )));
        }
        if bytes[9] != ALG_AES256_GCM {
            return Err(err(format!(
                "不支持的加密算法 id {}（只支持 AES-256-GCM）",
                bytes[9]
            )));
        }
        if bytes[10] != KDF_ARGON2ID {
            return Err(err(format!(
                "不支持的密钥派生算法 id {}（只支持 Argon2id）",
                bytes[10]
            )));
        }
        if bytes[11] != 0 {
            return Err(err(format!(
                "加密头包含未知标志位 0x{:02x}，已拒绝",
                bytes[11]
            )));
        }
        let m_cost_kib = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]);
        let t_cost = u32::from_le_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        let p_cost = bytes[20];
        if bytes[21] as usize != NONCE_PREFIX_LEN {
            return Err(err(format!(
                "加密头 nonce 前缀长度非法（{}，期望 {NONCE_PREFIX_LEN}）",
                bytes[21]
            )));
        }
        let header_len = u16::from_le_bytes([bytes[22], bytes[23]]);
        if header_len as usize != HEADER_LEN {
            return Err(err(format!(
                "加密头长度字段非法（{header_len}，期望 {HEADER_LEN}）"
            )));
        }
        let chunk_size = u32::from_le_bytes([bytes[24], bytes[25], bytes[26], bytes[27]]);
        if chunk_size == 0 || chunk_size as usize > MAX_CHUNK_SIZE {
            return Err(err(format!(
                "加密块大小超出允许范围（{chunk_size}；允许 1–{MAX_CHUNK_SIZE} 字节）"
            )));
        }
        if bytes[28..32] != [0u8; 4] || bytes[55..64] != [0u8; 9] {
            return Err(err("加密头保留字段非零，已拒绝"));
        }
        let params = KdfParams {
            m_cost_kib,
            t_cost,
            p_cost: p_cost as u32,
        };
        params.validate()?;

        let mut salt = [0u8; 16];
        salt.copy_from_slice(&bytes[32..48]);
        let mut nonce_prefix = [0u8; NONCE_PREFIX_LEN];
        nonce_prefix.copy_from_slice(&bytes[48..55]);
        Ok(Self {
            m_cost_kib,
            t_cost,
            p_cost,
            chunk_size,
            salt,
            nonce_prefix,
        })
    }
}

// ---------------------------------------------------------------------------
// 口令
// ---------------------------------------------------------------------------

/// 口令字节。只持有 `Zeroizing` 缓冲；Debug 隐藏内容。
pub struct Passphrase {
    bytes: Zeroizing<Vec<u8>>,
    weak: bool,
}

impl Passphrase {
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self> {
        if bytes.is_empty() {
            return Err(err("口令不能为空"));
        }
        if bytes.len() < MIN_PASSPHRASE_LEN {
            return Err(err(format!(
                "口令太短：至少 {MIN_PASSPHRASE_LEN} 字节（建议 {RECOMMENDED_PASSPHRASE_LEN} 字节以上）"
            )));
        }
        if bytes.len() > MAX_PASSPHRASE_BYTES {
            return Err(err(format!("口令过长：最多 {MAX_PASSPHRASE_BYTES} 字节")));
        }
        let weak = bytes.len() < WEAK_PASSPHRASE_LEN;
        Ok(Self {
            bytes: Zeroizing::new(bytes),
            weak,
        })
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub fn is_weak(&self) -> bool {
        self.weak
    }
}

impl fmt::Debug for Passphrase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Passphrase(<已隐藏>)")
    }
}

/// 口令来源：交互终端、0600 文件，或已经在校验过的内存口令。
///
/// CLI 永远只构造 Interactive/File；Memory 供 Web 层使用——口令只在一次
/// HTTP 请求的内存里出现，不落盘、不进环境变量/命令行。
pub enum PassphraseSource {
    Interactive,
    File(PathBuf),
    Memory(Passphrase),
}

impl PassphraseSource {
    pub fn acquire_backup(self, data_dir: &Path, prompt: &dyn Prompt) -> Result<Passphrase> {
        match self {
            Self::Interactive => prompt_twice(prompt),
            Self::File(path) => read_passphrase_file(&path, data_dir),
            Self::Memory(p) => Ok(p),
        }
    }

    pub fn acquire_restore(self, data_dir: &Path, prompt: &dyn Prompt) -> Result<Passphrase> {
        match self {
            Self::Interactive => prompt_once(prompt),
            Self::File(path) => read_passphrase_file(&path, data_dir),
            Self::Memory(p) => Ok(p),
        }
    }
}

/// 可注入的终端读取，测试不依赖真实 tty。
pub trait Prompt {
    fn read_secret(&self, prompt: &str) -> Result<String>;
}

/// 真实终端：rpassword 只打开 `/dev/tty`（Unix）或控制台（Windows），
/// 不回退 stdin。没有控制终端时返回明确错误并提示 `--passphrase-file`。
pub struct TtyPrompt;

impl Prompt for TtyPrompt {
    fn read_secret(&self, prompt: &str) -> Result<String> {
        rpassword::prompt_password(prompt).map_err(prompt_error)
    }
}

fn prompt_error(e: io::Error) -> BackupError {
    err(format!(
        "无法从终端读取口令（{e}）；非交互环境请使用 --passphrase-file <PATH>（0600 文件）"
    ))
}

fn prompt_twice(prompt: &dyn Prompt) -> Result<Passphrase> {
    let first = Zeroizing::new(
        prompt
            .read_secret("输入备份口令（不回显；口令丢失后备份无法恢复）：")?
            .into_bytes(),
    );
    if first.is_empty() {
        return Err(err("口令不能为空"));
    }
    let second = Zeroizing::new(prompt.read_secret("再次输入备份口令：")?.into_bytes());
    if first.as_slice() != second.as_slice() {
        return Err(err("两次输入的口令不一致，已取消"));
    }
    let mut first = first;
    let bytes = std::mem::take(&mut *first);
    Passphrase::from_bytes(bytes)
}

fn prompt_once(prompt: &dyn Prompt) -> Result<Passphrase> {
    let raw = Zeroizing::new(prompt.read_secret("输入备份口令（不回显）：")?.into_bytes());
    if raw.is_empty() {
        return Err(err("口令不能为空"));
    }
    let mut raw = raw;
    let bytes = std::mem::take(&mut *raw);
    Passphrase::from_bytes(bytes)
}

/// 读取口令文件。
///
/// 必须是当前用户拥有的普通文件、group/other 无任何权限（0600/0400/0700 均过）、
/// 1–4096 字节；拒绝符号链接、目录、FIFO、`/dev/stdin`、`/proc/self/fd/*`。
/// 去掉一个结尾 `\n`（若前一个是 `\r` 一并去）；不做其它裁剪。
pub fn read_passphrase_file(path: &Path, data_dir: &Path) -> Result<Passphrase> {
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // O_NOFOLLOW：拒绝符号链接（也挡住检查后被替换的竞态）；
        // O_NONBLOCK：打开 FIFO 时立刻返回，随后由 fstat 拒绝，不会卡住等待写端。
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = opts.open(path).map_err(|e| {
        err(format!(
            "无法读取口令文件 {}（必须是当前用户所有的普通 0600 文件，不能是符号链接/目录/管道）：{e}",
            path.display()
        ))
    })?;
    let meta = file
        .metadata()
        .map_err(|e| err(format!("无法读取口令文件 {}：{e}", path.display())))?;
    if !meta.is_file() {
        return Err(err(format!(
            "口令文件必须是普通文件（不能是目录/管道/设备）：{}",
            path.display()
        )));
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let mode = meta.mode() & 0o777;
        if mode & 0o077 != 0 {
            return Err(err(format!(
                "口令文件权限是 {mode:o}，必须是 0600（group/other 不能有任何权限）：{}",
                path.display()
            )));
        }
        if mode & 0o400 == 0 {
            return Err(err(format!("口令文件必须对属主可读：{}", path.display())));
        }
        let euid = unsafe { libc::geteuid() };
        if meta.uid() != euid {
            return Err(err(format!(
                "口令文件属主 uid={} 与当前用户 uid={euid} 不一致：{}",
                meta.uid(),
                path.display()
            )));
        }
    }

    if meta.len() == 0 {
        return Err(err(format!("口令文件是空的：{}", path.display())));
    }
    if meta.len() > MAX_PASSPHRASE_BYTES as u64 {
        return Err(err(format!(
            "口令文件超过 {MAX_PASSPHRASE_BYTES} 字节：{}",
            path.display()
        )));
    }
    // 口令文件放在数据目录里会被下一次备份一起打走。
    if let (Ok(real), Ok(root)) = (fs::canonicalize(path), fs::canonicalize(data_dir))
        && real.starts_with(&root)
    {
        return Err(err(format!(
            "口令文件不能放在数据目录里（会被一起备份）：{}",
            path.display()
        )));
    }

    let mut bytes = Vec::new();
    file.take(MAX_PASSPHRASE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| err(format!("无法读取口令文件 {}：{e}", path.display())))?;
    if bytes.len() > MAX_PASSPHRASE_BYTES {
        return Err(err(format!(
            "口令文件超过 {MAX_PASSPHRASE_BYTES} 字节：{}",
            path.display()
        )));
    }
    if bytes.last() == Some(&b'\n') {
        bytes.pop();
        if bytes.last() == Some(&b'\r') {
            bytes.pop();
        }
    }
    let mut bytes = Zeroizing::new(bytes);
    let bytes = std::mem::take(&mut *bytes);
    Passphrase::from_bytes(bytes).map_err(|e| err(format!("口令文件 {} 无效：{e}", path.display())))
}

// ---------------------------------------------------------------------------
// 文件识别
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveKind {
    /// ZAOBOTENC 加密容器。
    Encrypted,
    /// 任何非 ZAOBOTENC 的文件；备份不再接受其他格式。
    Unknown,
}

/// 只读前 8 字节识别外层容器。restore 以这个结果为准，不看 MANIFEST。
pub fn detect_archive(path: &Path) -> Result<ArchiveKind> {
    let mut file =
        File::open(path).map_err(|e| err(format!("无法读取备份文件 {}：{e}", path.display())))?;
    let mut prefix = [0u8; 8];
    let n = read_full(&mut file, &mut prefix)
        .map_err(|e| err(format!("无法读取备份文件 {}：{e}", path.display())))?;
    Ok(if n >= 8 && &prefix == MAGIC {
        ArchiveKind::Encrypted
    } else {
        ArchiveKind::Unknown
    })
}

// ---------------------------------------------------------------------------
// 加密 / 解密
// ---------------------------------------------------------------------------

fn derive_key(passphrase: &Passphrase, header: &Header) -> Result<Zeroizing<[u8; 32]>> {
    // 头部已在 parse 中做过边界检查；这里再校验一次，确保调用方直接构造 Header
    // 时也不会把任意大参数交给 Argon2。
    header.kdf_params().validate()?;
    let params = Params::new(
        header.m_cost_kib,
        header.t_cost,
        header.p_cost as u32,
        Some(32),
    )
    .map_err(|e| err(format!("KDF 参数无效：{e}")))?;
    let argon = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let mut key = Zeroizing::new([0u8; 32]);
    argon
        .hash_password_into(passphrase.as_bytes(), &header.salt, &mut *key)
        .map_err(|e| err(format!("无法派生密钥（Argon2id）：{e}")))?;
    Ok(key)
}

fn cipher(header: &Header, passphrase: &Passphrase) -> Result<Aes256Gcm> {
    let key = derive_key(passphrase, header)?;
    Aes256Gcm::new_from_slice(&key[..]).map_err(|_| err("派生密钥长度非法"))
}

fn stream_error(what: &str) -> BackupError {
    err(format!("{what}失败：加密流内部错误"))
}

/// 流式加密：写头 → check → 数据块（每条 ≤ chunk_size）→ trailer。
/// 返回明文总字节数。调用方负责输出文件权限与失败清理。
pub fn encrypt_stream(
    reader: &mut dyn Read,
    writer: &mut dyn Write,
    passphrase: &Passphrase,
    header: &Header,
) -> Result<u64> {
    let header_bytes = header.encode();
    writer
        .write_all(&header_bytes)
        .map_err(|e| err(format!("写入加密备份失败：{e}")))?;

    let mut encryptor = EncryptorBE32::from_aead(
        cipher(header, passphrase)?,
        GenericArray::from_slice(&header.nonce_prefix),
    );
    let check = encryptor
        .encrypt_next(Payload {
            msg: &CHECK_MARKER[..],
            aad: &header_bytes,
        })
        .map_err(|_| stream_error("写入加密头"))?;
    writer
        .write_all(&check)
        .map_err(|e| err(format!("写入加密备份失败：{e}")))?;

    let chunk_size = header.chunk_size as usize;
    let mut buffer = vec![0u8; chunk_size];
    let mut total: u64 = 0;
    let mut hasher = Sha256::new();

    loop {
        let n = read_full(reader, &mut buffer).map_err(|e| {
            let _ = writer.flush();
            err(format!("读取待加密数据失败：{e}"))
        })?;
        if n == 0 {
            break;
        }
        let record = encryptor
            .encrypt_next(Payload {
                msg: &buffer[..n],
                aad: &header_bytes,
            })
            .map_err(|_| stream_error("加密数据"))?;
        writer
            .write_all(&record)
            .map_err(|e| err(format!("写入加密备份失败：{e}")))?;
        hasher.update(&buffer[..n]);
        total += n as u64;
        if n < chunk_size {
            break;
        }
    }

    let mut trailer = [0u8; TRAILER_LEN];
    trailer[0..8].copy_from_slice(&total.to_le_bytes());
    trailer[8..40].copy_from_slice(&hasher.finalize());
    let last = encryptor
        .encrypt_last(Payload {
            msg: &trailer[..],
            aad: &header_bytes,
        })
        .map_err(|_| stream_error("写入加密结尾"))?;
    writer
        .write_all(&last)
        .map_err(|e| err(format!("写入加密备份失败：{e}")))?;
    writer
        .flush()
        .map_err(|e| err(format!("写入加密备份失败：{e}")))?;
    Ok(total)
}

struct OpenedDecryptor {
    header: Header,
    header_bytes: [u8; HEADER_LEN],
    decryptor: DecryptorBE32<Aes256Gcm>,
    remaining: u64,
}

/// 读头 + 派生密钥 + 验证 check 记录。此函数成功前不会写出任何明文。
fn open_decryptor(
    reader: &mut dyn Read,
    total_len: u64,
    passphrase: &Passphrase,
) -> Result<OpenedDecryptor> {
    if total_len < MIN_FILE_LEN as u64 {
        return Err(err(format!(
            "加密备份不完整（文件只有 {total_len} 字节，最短 {MIN_FILE_LEN} 字节；可能被截断）"
        )));
    }
    let mut header_bytes = [0u8; HEADER_LEN];
    reader.read_exact(&mut header_bytes).map_err(|e| {
        if e.kind() == io::ErrorKind::UnexpectedEof {
            err("加密备份不完整（加密头被截断）")
        } else {
            err(format!("读取加密头失败：{e}"))
        }
    })?;
    let header = Header::parse(&header_bytes)?;

    let mut decryptor = DecryptorBE32::from_aead(
        cipher(&header, passphrase)?,
        GenericArray::from_slice(&header.nonce_prefix),
    );
    let mut check_record = [0u8; CHECK_RECORD_LEN];
    reader.read_exact(&mut check_record).map_err(|e| {
        if e.kind() == io::ErrorKind::UnexpectedEof {
            err("加密备份不完整（check 记录被截断）")
        } else {
            err(format!("读取加密备份失败：{e}"))
        }
    })?;
    let check = decryptor
        .decrypt_next(Payload {
            msg: &check_record,
            aad: &header_bytes,
        })
        .map_err(|_| err("口令错误或文件头损坏（check 记录校验失败）"))?;
    if check.as_slice() != CHECK_MARKER {
        return Err(err("口令错误或文件头损坏（check 记录内容不符）"));
    }

    Ok(OpenedDecryptor {
        header,
        header_bytes,
        decryptor,
        remaining: total_len - HEADER_LEN as u64 - CHECK_RECORD_LEN as u64,
    })
}

/// 解密 check 之后的记录流。错误时可能已经写出前面通过校验的块；调用方
/// （`decrypt_file`）负责删除临时文件，不留半成品。
fn decrypt_rest(
    reader: &mut dyn Read,
    writer: &mut dyn Write,
    opened: OpenedDecryptor,
) -> Result<Header> {
    let OpenedDecryptor {
        header,
        header_bytes,
        mut decryptor,
        mut remaining,
    } = opened;
    let chunk_size = header.chunk_size as usize;
    let trailer_record_len = TRAILER_RECORD_LEN as u64;

    let mut total: u64 = 0;
    let mut hasher = Sha256::new();
    let mut block: u64 = 0;
    let mut buffer = vec![0u8; chunk_size + TAG_LEN];

    loop {
        if remaining == trailer_record_len {
            let mut trailer_record = [0u8; TRAILER_RECORD_LEN];
            reader.read_exact(&mut trailer_record).map_err(|e| {
                if e.kind() == io::ErrorKind::UnexpectedEof {
                    err("加密备份不完整（结尾记录被截断）")
                } else {
                    err(format!("读取加密备份失败：{e}"))
                }
            })?;
            let trailer = decryptor
                .decrypt_last(Payload {
                    msg: &trailer_record,
                    aad: &header_bytes,
                })
                .map_err(|_| err("加密备份内容校验失败（结尾记录 tag 不符，可能被截断或篡改）"))?;
            if trailer.len() != TRAILER_LEN {
                return Err(err("加密备份结尾记录长度非法"));
            }
            let claimed_len = u64::from_le_bytes([
                trailer[0], trailer[1], trailer[2], trailer[3], trailer[4], trailer[5], trailer[6],
                trailer[7],
            ]);
            if claimed_len != total {
                return Err(err(format!(
                    "加密备份内容长度校验失败（记录 {claimed_len} 字节，实际 {total} 字节）"
                )));
            }
            if trailer[8..40] != hasher.finalize()[..] {
                return Err(err("加密备份内容 SHA-256 校验失败（可能被篡改）"));
            }
            break;
        }

        if remaining == 0 {
            return Err(err("加密备份不完整（缺少结尾记录，可能被截断）"));
        }
        if remaining < trailer_record_len {
            return Err(err("加密备份不完整（结尾记录不完整，可能被截断）"));
        }

        let data_remaining = remaining - trailer_record_len;
        if data_remaining < TAG_LEN as u64 {
            return Err(err("加密备份不完整（数据记录被截断）"));
        }
        let record_len = if data_remaining > (chunk_size + TAG_LEN) as u64 {
            chunk_size + TAG_LEN
        } else {
            data_remaining as usize
        };

        reader.read_exact(&mut buffer[..record_len]).map_err(|e| {
            if e.kind() == io::ErrorKind::UnexpectedEof {
                err("加密备份不完整（数据记录被截断）")
            } else {
                err(format!("读取加密备份失败：{e}"))
            }
        })?;
        remaining -= record_len as u64;
        block += 1;
        let plain = decryptor
            .decrypt_next(Payload {
                msg: &buffer[..record_len],
                aad: &header_bytes,
            })
            .map_err(|_| {
                err(format!(
                    "第 {block} 块校验失败（口令错误或备份被篡改/重排/截断）"
                ))
            })?;
        if plain.len() > chunk_size {
            return Err(err("加密备份数据块超过声明大小，已拒绝"));
        }
        writer
            .write_all(&plain)
            .map_err(|e| err(format!("写入解密数据失败：{e}")))?;
        hasher.update(&plain);
        total += plain.len() as u64;

        // 短记录只可能出现在 trailer 之前；若后面还有数据说明长度字段撒谎。
        if record_len < chunk_size + TAG_LEN && remaining != trailer_record_len {
            return Err(err("加密备份记录长度非法（短块后仍有数据）"));
        }
    }

    let mut extra = [0u8; 1];
    let n = reader
        .read(&mut extra)
        .map_err(|e| err(format!("读取加密备份失败：{e}")))?;
    if n != 0 {
        return Err(err("加密备份末尾有多余数据，已拒绝"));
    }
    Ok(header)
}

/// 解密到内存/任意 writer（主要给测试与小数据用）。错误口令不会写出任何字节。
#[cfg(test)]
pub fn decrypt_stream(
    reader: &mut dyn Read,
    total_len: u64,
    writer: &mut dyn Write,
    passphrase: &Passphrase,
) -> Result<Header> {
    let opened = open_decryptor(reader, total_len, passphrase)?;
    decrypt_rest(reader, writer, opened)
}

/// 解密到文件：验证 check 成功后才创建 0600 文件；任何失败删除半成品。
pub fn decrypt_file(input: &Path, output: &Path, passphrase: &Passphrase) -> Result<Header> {
    let mut reader =
        File::open(input).map_err(|e| err(format!("无法读取备份文件 {}：{e}", input.display())))?;
    let total_len = reader
        .metadata()
        .map_err(|e| err(format!("无法读取备份文件 {}：{e}", input.display())))?
        .len();
    let opened = open_decryptor(&mut reader, total_len, passphrase)?;

    let output_file = create_private_file(output)?;
    let result = {
        let mut writer = io::BufWriter::new(&output_file);
        match decrypt_rest(&mut reader, &mut writer, opened) {
            Ok(header) => writer
                .flush()
                .map(|_| header)
                .map_err(|e| err(format!("写入解密数据失败：{e}"))),
            Err(e) => Err(e),
        }
    };
    drop(output_file);
    if result.is_err() {
        let _ = fs::remove_file(output);
    }
    result
}

/// 以 0600 新建文件（已存在则失败）。用于 decrypted 临时文件。
pub fn create_private_file(path: &Path) -> Result<File> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let file = opts
        .open(path)
        .map_err(|e| err(format!("无法创建临时文件 {}：{e}", path.display())))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(|e| {
                err(format!(
                    "无法把临时文件权限设为 0600（{}）：{e}",
                    path.display()
                ))
            })?;
    }
    Ok(file)
}

fn read_full(reader: &mut dyn Read, buf: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match reader.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(filled)
}

fn err(message: impl Into<String>) -> BackupError {
    BackupError::new(message)
}

type Result<T> = std::result::Result<T, BackupError>;

// ---------------------------------------------------------------------------
// 测试
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::os::unix::fs::PermissionsExt;

    const PASS: &str = "correct horse battery staple";

    fn pass() -> Passphrase {
        Passphrase::from_bytes(PASS.as_bytes().to_vec()).unwrap()
    }

    fn other_pass() -> Passphrase {
        Passphrase::from_bytes(b"another correct passphrase".to_vec()).unwrap()
    }

    fn fast_header(chunk: usize) -> Header {
        Header::new(KdfParams::FAST_FOR_TESTS, chunk).unwrap()
    }

    fn encrypt_bytes(plain: &[u8], chunk: usize) -> Vec<u8> {
        let header = fast_header(chunk);
        let mut out = Vec::new();
        encrypt_stream(&mut &plain[..], &mut out, &pass(), &header).unwrap();
        out
    }

    fn decrypt_bytes(cipher: &[u8]) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        decrypt_stream(&mut &cipher[..], cipher.len() as u64, &mut out, &pass())?;
        Ok(out)
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "zaobot-cli-crypto-{tag}-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        dir
    }

    fn mode_of(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    fn write_file(path: &Path, content: &[u8], mode: u32) {
        fs::write(path, content).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    struct FakePrompt {
        answers: RefCell<VecDeque<Result<String>>>,
        prompts: RefCell<Vec<String>>,
    }

    impl FakePrompt {
        fn new(answers: Vec<Result<String>>) -> Self {
            Self {
                answers: RefCell::new(answers.into()),
                prompts: RefCell::new(Vec::new()),
            }
        }

        fn asked(&self) -> usize {
            self.prompts.borrow().len()
        }
    }

    impl Prompt for FakePrompt {
        fn read_secret(&self, prompt: &str) -> Result<String> {
            self.prompts.borrow_mut().push(prompt.to_string());
            self.answers
                .borrow_mut()
                .pop_front()
                .unwrap_or_else(|| Err(err("测试没有更多答案")))
        }
    }

    // ── 往返与长度 ───────────────────────────────────────────────────

    #[test]
    fn roundtrip_at_chunk_boundaries() {
        let chunk = 64usize;
        for len in [
            0usize,
            1,
            chunk - 1,
            chunk,
            chunk + 1,
            2 * chunk,
            2 * chunk + 7,
        ] {
            let plain: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
            let cipher = encrypt_bytes(&plain, chunk);
            assert!(cipher.starts_with(MAGIC));
            let mut header_bytes = [0u8; HEADER_LEN];
            header_bytes.copy_from_slice(&cipher[..HEADER_LEN]);
            assert_eq!(
                Header::parse(&header_bytes).unwrap().chunk_size as usize,
                chunk
            );
            let back = decrypt_bytes(&cipher).unwrap();
            assert_eq!(back, plain, "len={len}");
        }
    }

    #[test]
    fn fixed_header_and_layout_are_stable() {
        let header = Header {
            m_cost_kib: KdfParams::FAST_FOR_TESTS.m_cost_kib,
            t_cost: 1,
            p_cost: 1,
            chunk_size: 64,
            salt: [0x11; 16],
            nonce_prefix: [0x22; 7],
        };
        let plain = b"0123456789abcdefghijklmnopqrstuvwxyz";
        let mut cipher = Vec::new();
        encrypt_stream(&mut &plain[..], &mut cipher, &pass(), &header).unwrap();
        // 64 头 + 32 check + (36+16) 数据 + (40+16) trailer
        assert_eq!(
            cipher.len(),
            HEADER_LEN + CHECK_RECORD_LEN + 36 + TAG_LEN + TRAILER_RECORD_LEN
        );
        assert_eq!(&cipher[..HEADER_LEN], &header.encode()[..]);
        assert!(cipher.starts_with(MAGIC));
        // 明文标记不能出现在密文里
        assert!(!cipher.windows(4).any(|w| w == &b"0123"[..]));
        let mut back = Vec::new();
        decrypt_stream(&mut &cipher[..], cipher.len() as u64, &mut back, &pass()).unwrap();
        assert_eq!(back, plain);
    }

    #[test]
    fn production_kdf_params_roundtrip() {
        let header = Header::new(KdfParams::PRODUCTION, 1024).unwrap();
        let plain = vec![0x5au8; 5000];
        let mut cipher = Vec::new();
        encrypt_stream(&mut &plain[..], &mut cipher, &pass(), &header).unwrap();
        let mut back = Vec::new();
        decrypt_stream(&mut &cipher[..], cipher.len() as u64, &mut back, &pass()).unwrap();
        assert_eq!(back, plain);
    }

    // ── 口令 ─────────────────────────────────────────────────────────

    #[test]
    fn empty_and_short_passphrases_are_rejected() {
        assert!(
            Passphrase::from_bytes(Vec::new())
                .unwrap_err()
                .to_string()
                .contains("空")
        );
        for len in 1..MIN_PASSPHRASE_LEN {
            let e = Passphrase::from_bytes(vec![b'x'; len])
                .unwrap_err()
                .to_string();
            assert!(e.contains("太短"), "len={len}: {e}");
        }
        assert!(
            Passphrase::from_bytes(b"12345678".to_vec())
                .unwrap()
                .is_weak()
        );
        assert!(
            !Passphrase::from_bytes(b"123456789012".to_vec())
                .unwrap()
                .is_weak()
        );
        let long = vec![b'x'; MAX_PASSPHRASE_BYTES + 1];
        assert!(
            Passphrase::from_bytes(long)
                .unwrap_err()
                .to_string()
                .contains("过长")
        );
    }

    #[test]
    fn wrong_passphrase_fails_and_debug_hides_content() {
        let cipher = encrypt_bytes(b"secret payload", 64);
        let mut out = Vec::new();
        let every = decrypt_stream(
            &mut &cipher[..],
            cipher.len() as u64,
            &mut out,
            &other_pass(),
        )
        .unwrap_err()
        .to_string();
        assert!(
            every.contains("口令错误") || every.contains("校验失败"),
            "{every}"
        );
        assert!(!every.contains(PASS));
        assert!(!every.contains("another correct passphrase"));
        assert!(out.is_empty(), "错误口令不能写出明文");

        let debug = format!("{:?}", pass());
        assert!(!debug.contains(PASS), "{debug}");
        assert!(debug.contains("已隐藏"), "{debug}");
        let short = Passphrase::from_bytes(b"short".to_vec())
            .unwrap_err()
            .to_string();
        assert!(!short.contains("short"), "{short}");
    }

    #[test]
    fn decrypt_file_creates_0600_and_removes_output_on_error() {
        let dir = temp_dir("file");
        let cipher = encrypt_bytes(b"hello file", 64);
        let archive = dir.join("a.enc");
        write_file(&archive, &cipher, 0o600);

        let output = dir.join("plain.tar.gz");
        decrypt_file(&archive, &output, &pass()).unwrap();
        assert_eq!(mode_of(&output), 0o600);
        assert_eq!(fs::read(&output).unwrap(), b"hello file");

        let bad = dir.join("bad.enc");
        let mut tampered = cipher.clone();
        let n = tampered.len();
        tampered[n - 1] ^= 0x01;
        write_file(&bad, &tampered, 0o600);
        let bad_out = dir.join("bad.out");
        assert!(decrypt_file(&bad, &bad_out, &pass()).is_err());
        assert!(!bad_out.exists(), "失败必须删除解密临时文件");
        let _ = fs::remove_dir_all(&dir);
    }

    // ── 篡改、截断、重排 ─────────────────────────────────────────────

    #[test]
    fn bit_flips_in_every_region_fail() {
        let chunk = 64;
        let plain: Vec<u8> = (0..200).map(|i| i as u8).collect();
        let cipher = encrypt_bytes(&plain, chunk);
        let positions = [
            (8, "version"),                              // 头
            (32, "salt"),                                // 头（影响密钥与 AAD）
            (HEADER_LEN + 5, "check"),                   // check 记录
            (HEADER_LEN + CHECK_RECORD_LEN + 5, "data"), // 第一块数据
            (cipher.len() - 1, "trailer"),               // 结尾
        ];
        for (pos, label) in positions {
            let mut bad = cipher.clone();
            bad[pos] ^= 0x80;
            let out = decrypt_bytes(&bad);
            assert!(out.is_err(), "{label} 位翻转应失败");
            let msg = out.unwrap_err().to_string();
            if label == "salt" || label == "check" {
                assert!(
                    msg.contains("口令错误") || msg.contains("校验失败"),
                    "{label}: {msg}"
                );
            }
        }
    }

    #[test]
    fn truncation_at_every_segment_fails() {
        let cipher = encrypt_bytes(&[7u8; 200], 64);
        let cuts = [
            0,
            10,
            HEADER_LEN,
            HEADER_LEN + 5,
            HEADER_LEN + CHECK_RECORD_LEN,
            HEADER_LEN + CHECK_RECORD_LEN + 10,
            cipher.len() - TRAILER_RECORD_LEN,
            cipher.len() - 10,
            cipher.len() - 1,
        ];
        for cut in cuts {
            let out = decrypt_stream(&mut &cipher[..cut], cut as u64, &mut Vec::new(), &pass());
            assert!(out.is_err(), "截断到 {cut} 字节应失败");
        }
    }

    #[test]
    fn appended_bytes_and_reordered_or_deleted_blocks_fail() {
        let chunk = 16;
        let plain: Vec<u8> = (0..40).map(|i| i as u8).collect();
        let cipher = encrypt_bytes(&plain, chunk);

        let mut extra = cipher.clone();
        extra.extend_from_slice(b"extra");
        assert!(decrypt_bytes(&extra).is_err(), "追加字节应失败");

        // 两条等长的数据记录交换；check 与 trailer 位置不动。
        let rec = chunk + TAG_LEN;
        let start = HEADER_LEN + CHECK_RECORD_LEN;
        let mut swapped = cipher.clone();
        let (a, b) = (start, start + rec);
        for i in 0..rec {
            swapped.swap(a + i, b + i);
        }
        assert!(decrypt_bytes(&swapped).is_err(), "交换数据块应失败");

        let mut deleted = cipher.clone();
        deleted.drain(start + rec..start + 2 * rec);
        assert!(decrypt_bytes(&deleted).is_err(), "删除数据块应失败");
    }

    #[test]
    fn malicious_header_parameters_are_rejected_before_kdf() {
        let base = fast_header(64);
        let mut bytes = base.encode();

        type HeaderMutation = fn(&mut [u8; HEADER_LEN]);
        let cases: Vec<(&str, HeaderMutation)> = vec![
            ("magic", |b| b[0] = b'X'),
            ("version", |b| b[8] = 2),
            ("alg", |b| b[9] = 9),
            ("kdf", |b| b[10] = 9),
            ("flags", |b| b[11] = 1),
            ("m-too-small", |b| {
                b[12..16].copy_from_slice(&1024u32.to_le_bytes())
            }),
            ("m-too-large", |b| {
                b[12..16].copy_from_slice(&(300 * 1024u32).to_le_bytes())
            }),
            ("t-zero", |b| b[16..20].copy_from_slice(&0u32.to_le_bytes())),
            ("t-too-large", |b| {
                b[16..20].copy_from_slice(&7u32.to_le_bytes())
            }),
            ("p-zero", |b| b[20] = 0),
            ("p-too-large", |b| b[20] = 5),
            ("nonce-len", |b| b[21] = 8),
            ("header-len", |b| {
                b[22..24].copy_from_slice(&63u16.to_le_bytes())
            }),
            ("chunk-zero", |b| {
                b[24..28].copy_from_slice(&0u32.to_le_bytes())
            }),
            ("chunk-too-large", |b| {
                b[24..28].copy_from_slice(&(2 * 1024 * 1024u32).to_le_bytes())
            }),
            ("reserved", |b| b[28] = 1),
            ("reserved2", |b| b[60] = 1),
        ];
        for (label, mutate) in cases {
            let mut bad = bytes;
            mutate(&mut bad);
            let e = Header::parse(&bad).unwrap_err().to_string();
            assert!(!e.is_empty(), "{label}");
            // 必须在 Argon2 之前失败：直接调用 parse 即可，不进入解密。
        }
        // 合法参数仍通过
        bytes[20] = 4;
        bytes[12..16].copy_from_slice(&(64 * 1024u32).to_le_bytes());
        assert!(Header::parse(&bytes).is_ok());
    }

    // ── 口令文件 ─────────────────────────────────────────────────────

    #[test]
    fn passphrase_file_accepts_0600_and_trims_one_newline() {
        let dir = temp_dir("pwfile");
        let data = dir.join("data");
        fs::create_dir_all(&data).unwrap();
        let p = dir.join("pass");
        write_file(&p, b"file-passphrase-123\n", 0o600);
        let parsed = read_passphrase_file(&p, &data).unwrap();
        assert_eq!(parsed.as_bytes(), b"file-passphrase-123");

        write_file(&p, b"crlf-passphrase\r\n", 0o600);
        assert_eq!(
            read_passphrase_file(&p, &data).unwrap().as_bytes(),
            b"crlf-passphrase"
        );

        write_file(&p, b"two words pass\n", 0o600);
        assert_eq!(
            read_passphrase_file(&p, &data).unwrap().as_bytes(),
            b"two words pass"
        );

        write_file(&p, b"owner-read-only\n", 0o400);
        assert!(read_passphrase_file(&p, &data).is_ok());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn passphrase_file_rejects_bad_permissions_and_special_files() {
        let dir = temp_dir("pwbad");
        let data = dir.join("data");
        fs::create_dir_all(&data).unwrap();
        let p = dir.join("pass");

        write_file(&p, b"file-passphrase-123\n", 0o644);
        let e = read_passphrase_file(&p, &data).unwrap_err().to_string();
        assert!(e.contains("0600"), "{e}");
        assert!(!e.contains("file-passphrase"), "{e}");

        write_file(&p, b"file-passphrase-123\n", 0o600);
        let link = dir.join("link");
        std::os::unix::fs::symlink(&p, &link).unwrap();
        assert!(
            read_passphrase_file(&link, &data)
                .unwrap_err()
                .to_string()
                .contains("符号链接")
        );

        assert!(
            read_passphrase_file(&dir, &data)
                .unwrap_err()
                .to_string()
                .contains("普通文件")
        );

        let fifo = dir.join("fifo");
        let c = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
        let rc = unsafe { libc::mkfifo(c.as_ptr(), 0o600) };
        assert_eq!(rc, 0, "mkfifo 失败");
        assert!(
            read_passphrase_file(&fifo, &data)
                .unwrap_err()
                .to_string()
                .contains("普通文件")
        );

        // 数据目录里的口令文件会被下一次备份带走。
        let inside = data.join("pass-inside");
        write_file(&inside, b"file-passphrase-123\n", 0o600);
        let e = read_passphrase_file(&inside, &data)
            .unwrap_err()
            .to_string();
        assert!(e.contains("数据目录"), "{e}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn passphrase_file_rejects_empty_and_oversized() {
        let dir = temp_dir("pwsize");
        let data = dir.join("data");
        fs::create_dir_all(&data).unwrap();
        let p = dir.join("pass");

        write_file(&p, b"", 0o600);
        assert!(
            read_passphrase_file(&p, &data)
                .unwrap_err()
                .to_string()
                .contains("空")
        );

        write_file(&p, b"\n", 0o600);
        assert!(
            read_passphrase_file(&p, &data)
                .unwrap_err()
                .to_string()
                .contains("空")
        );

        write_file(&p, &vec![b'x'; MAX_PASSPHRASE_BYTES + 1], 0o600);
        assert!(
            read_passphrase_file(&p, &data)
                .unwrap_err()
                .to_string()
                .contains("4096")
        );

        write_file(&p, b"short\n", 0o600);
        assert!(
            read_passphrase_file(&p, &data)
                .unwrap_err()
                .to_string()
                .contains("太短")
        );
        let _ = fs::remove_dir_all(&dir);
    }

    // ── 交互 ─────────────────────────────────────────────────────────

    #[test]
    fn interactive_backup_prompts_twice_and_rejects_mismatch() {
        let dir = temp_dir("prompt");
        let data = dir.join("data");
        fs::create_dir_all(&data).unwrap();

        let prompt = FakePrompt::new(vec![
            Ok("first-passphrase".into()),
            Ok("first-passphrase".into()),
        ]);
        let p = PassphraseSource::Interactive
            .acquire_backup(&data, &prompt)
            .unwrap();
        assert_eq!(p.as_bytes(), b"first-passphrase");
        assert_eq!(prompt.asked(), 2);

        let prompt = FakePrompt::new(vec![
            Ok("first-passphrase".into()),
            Ok("second-passphrase".into()),
        ]);
        let e = PassphraseSource::Interactive
            .acquire_backup(&data, &prompt)
            .unwrap_err()
            .to_string();
        assert!(e.contains("不一致"), "{e}");
        assert_eq!(prompt.asked(), 2);

        let prompt = FakePrompt::new(vec![Ok(String::new()), Ok(String::new())]);
        let e = PassphraseSource::Interactive
            .acquire_backup(&data, &prompt)
            .unwrap_err()
            .to_string();
        assert!(e.contains("空"), "{e}");

        let prompt = FakePrompt::new(vec![Ok("restore-passphrase".into())]);
        let p = PassphraseSource::Interactive
            .acquire_restore(&data, &prompt)
            .unwrap();
        assert_eq!(p.as_bytes(), b"restore-passphrase");
        assert_eq!(prompt.asked(), 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn interactive_no_tty_error_mentions_passphrase_file() {
        let dir = temp_dir("notty");
        let data = dir.join("data");
        fs::create_dir_all(&data).unwrap();
        let prompt = FakePrompt::new(vec![Err(prompt_error(io::Error::new(
            io::ErrorKind::Unsupported,
            "no tty",
        )))]);
        let e = PassphraseSource::Interactive
            .acquire_backup(&data, &prompt)
            .unwrap_err()
            .to_string();
        assert!(e.contains("--passphrase-file"), "{e}");
        assert!(e.contains("终端"), "{e}");
        let _ = fs::remove_dir_all(&dir);
    }

    // ── 识别与残留 ───────────────────────────────────────────────────

    #[test]
    fn detects_encrypted_and_unknown_headers() {
        let dir = temp_dir("detect");
        let enc = dir.join("a.enc");
        write_file(&enc, &encrypt_bytes(b"x", 64), 0o600);
        assert_eq!(detect_archive(&enc).unwrap(), ArchiveKind::Encrypted);

        // 旧 gzip 明文头不再被识别为有效归档。
        let gz = dir.join("a.tar.gz");
        write_file(
            &gz,
            &[0x1f, 0x8b, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00],
            0o600,
        );
        assert_eq!(detect_archive(&gz).unwrap(), ArchiveKind::Unknown);

        let unknown = dir.join("x");
        write_file(&unknown, b"not a backup", 0o600);
        assert_eq!(detect_archive(&unknown).unwrap(), ArchiveKind::Unknown);

        let empty = dir.join("empty");
        write_file(&empty, b"", 0o600);
        assert_eq!(detect_archive(&empty).unwrap(), ArchiveKind::Unknown);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn failed_decrypt_leaves_no_plaintext_files() {
        let dir = temp_dir("residue");
        let plain = b"SECRET-MARKER-abcdef";
        let mut cipher = encrypt_bytes(plain, 64);
        assert!(!cipher.windows(plain.len()).any(|w| w == plain));
        let archive = dir.join("a.enc");
        // 篡改 check 记录之后的第一个数据块
        cipher[HEADER_LEN + CHECK_RECORD_LEN] ^= 0x01;
        write_file(&archive, &cipher, 0o600);
        let out = dir.join("out.tar.gz");
        assert!(decrypt_file(&archive, &out, &pass()).is_err());
        let leftovers: Vec<String> = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n == "out.tar.gz")
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
        let _ = fs::remove_dir_all(&dir);
    }
}
