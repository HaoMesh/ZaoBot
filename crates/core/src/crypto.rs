//! 主密钥与 API Key 加密（AES-256-GCM）。
//!
//! 三条不可动摇的约定：
//!
//! 1. **主密钥不派生自机器指纹**。换机、改 hostname、迁移数据目录都会让
//!    已存的 key 全部失效——用户看到的是「模型突然不能用了」，却没有任何
//!    可定位的线索。所以密钥就是 32 字节随机数，落在文件里。
//! 2. **nonce 每次随机**。GCM 下 nonce 复用等于明文泄露，绝不能拿计数器
//!    或者固定值省这一下。
//! 3. **密钥文件 0600**。面板以 root 跑，这个文件是全部 API Key 的总闸。

use crate::error::{CoreError, Result};
use aes_gcm::aead::{Aead, KeyInit, OsRng};
use aes_gcm::{AeadCore, Aes256Gcm};
use std::path::Path;
use zeroize::Zeroize;

pub const KEY_LEN: usize = 32;
const NONCE_LEN: usize = 12;
/// 密文至少含 16 字节 GCM tag
const MIN_BLOB: usize = NONCE_LEN + 16;

/// 主密钥。`Debug` 故意不打印内容——它会出现在 tracing 的结构化字段里。
pub struct MasterKey {
    raw: [u8; KEY_LEN],
    cipher: Aes256Gcm,
}

impl std::fmt::Debug for MasterKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MasterKey(已隐藏)")
    }
}

/// 离开作用域时覆写内存中的密钥字节。`Aes256Gcm` 内部的密钥调度在
/// 未启用 zeroize feature 时清不掉，但 `raw` 是最容易被转储/复制的副本。
impl Drop for MasterKey {
    fn drop(&mut self) {
        self.raw.zeroize();
    }
}

impl MasterKey {
    /// 读已有密钥；不存在则生成并落盘。
    pub fn load_or_create(path: &Path) -> Result<Self> {
        if path.exists() {
            return Self::read(path);
        }

        let key = Self::generate()?;
        key.write_to(path)?;
        tracing::info!(path = %path.display(), "已生成主密钥（0600）");
        Ok(key)
    }

    /// 读已有密钥文件。文件不存在或长度不对都报错，**绝不自动创建**——
    /// 轮换流程里把空目录当成初始化会覆盖掉别人的数据目录。
    pub fn read(path: &Path) -> Result<Self> {
        let bytes = std::fs::read(path)?;
        if bytes.len() != KEY_LEN {
            return Err(CoreError::Invalid(format!(
                "主密钥 {} 长度异常：{} 字节，应为 {}。删掉它会让已保存的 API Key 全部失效",
                path.display(),
                bytes.len(),
                KEY_LEN
            )));
        }
        let mut raw = [0u8; KEY_LEN];
        raw.copy_from_slice(&bytes);
        Self::from_raw(raw)
    }

    /// 生成一个随机密钥（只在内存，不落盘）。
    pub fn generate() -> Result<Self> {
        let mut raw = [0u8; KEY_LEN];
        rand::Rng::fill(&mut rand::thread_rng(), &mut raw);
        Self::from_raw(raw)
    }

    /// 内存中的临时密钥。仅测试用；进程结束即消失。
    pub fn ephemeral() -> Result<Self> {
        Self::generate()
    }

    /// 从 32 字节原始密钥构造。用于读取旧 `master.key` 副本后重建实例。
    pub fn from_raw(raw: [u8; KEY_LEN]) -> Result<Self> {
        let cipher = Aes256Gcm::new_from_slice(&raw)
            .map_err(|_| CoreError::Invalid("主密钥长度非法".into()))?;
        Ok(Self { raw, cipher })
    }

    /// 以 0600 写回密钥文件：临时文件 → fsync → rename。
    ///
    /// rename 在同一目录内是原子的：读方要么看到旧文件，要么看到完整的新文件，
    /// 不会读到半截密钥。失败时原文件保持不变。**从不打印任何 key 字节**。
    pub fn write_to(&self, path: &Path) -> Result<()> {
        write_secret(path, &self.raw)
    }

    /// 输出 `nonce(12) || ciphertext || tag(16)`。
    pub fn encrypt(&self, plaintext: &[u8]) -> Result<Vec<u8>> {
        let nonce = Aes256Gcm::generate_nonce(&mut OsRng);
        let ct = self
            .cipher
            .encrypt(&nonce, plaintext)
            .map_err(|_| CoreError::Invalid("加密失败".into()))?;
        let mut out = Vec::with_capacity(NONCE_LEN + ct.len());
        out.extend_from_slice(nonce.as_slice());
        out.extend_from_slice(&ct);
        Ok(out)
    }

    pub fn decrypt(&self, blob: &[u8]) -> Result<Vec<u8>> {
        if blob.len() < MIN_BLOB {
            return Err(CoreError::Invalid("密文过短，可能已损坏".into()));
        }
        let (nonce_bytes, ct) = blob.split_at(NONCE_LEN);
        let nonce = aes_gcm::Nonce::from_slice(nonce_bytes);
        self.cipher
            .decrypt(nonce, ct)
            .map_err(|_| CoreError::Invalid("解密失败：主密钥与密文不匹配".into()))
    }

    pub fn encrypt_str(&self, s: &str) -> Result<Vec<u8>> {
        self.encrypt(s.as_bytes())
    }

    pub fn decrypt_str(&self, blob: &[u8]) -> Result<String> {
        let bytes = self.decrypt(blob)?;
        String::from_utf8(bytes).map_err(|_| CoreError::Invalid("解密结果不是合法 UTF-8".into()))
    }

    /// 写回密钥文件时用同一份字节，便于把文件复制到别的机器做迁移。
    pub fn export_raw(&self) -> &[u8; KEY_LEN] {
        &self.raw
    }
}

/// 0600 写入：唯一随机临时文件（`create_new` + `O_NOFOLLOW`）→ 写文件并
/// fsync → 读回校验 → rename → fsync 父目录 → 再读回目标文件校验。
///
/// 临时文件与目标同目录，rename 是原子的：读方要么看到旧文件，要么看到
/// 完整的新文件。**rename 之前的任何失败都会删除临时文件，原文件保持不变**；
/// 错误信息只含路径，绝不输出文件内容。
fn write_secret(path: &Path, data: &[u8]) -> Result<()> {
    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    std::fs::create_dir_all(parent)?;

    let file_name = path
        .file_name()
        .ok_or_else(|| CoreError::Invalid(format!("密钥路径没有文件名：{}", path.display())))?;
    let mut rand_suffix = [0u8; 16];
    rand::Rng::fill(&mut rand::thread_rng(), &mut rand_suffix);
    let tmp = parent.join(format!(
        ".{}.tmp-{}",
        file_name.to_string_lossy(),
        hex::encode(rand_suffix)
    ));

    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    }
    let mut file = opts.open(&tmp)?;

    let written = (|| -> Result<()> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // mode(0o600) 会被 umask 削弱；显式收紧到 0600。
            file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        use std::io::Write;
        file.write_all(data)?;
        file.sync_all()?;
        Ok(())
    })();
    drop(file);
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }

    // 先在临时文件上读回，确保内容不一致时原文件还没被替换。
    if let Err(e) = verify_secret_file(&tmp, data) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }

    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(write_outcome_uncertain(path, &e));
    }

    // rename 后 fsync 目录，保证断电后新名字不会“回退”成旧文件。
    #[cfg(unix)]
    fsync_dir(parent).map_err(|e| write_outcome_uncertain(path, &e))?;

    verify_secret_file(path, data).map_err(|e| write_outcome_uncertain(path, &e))
}

/// rename 发生在错误抛出之前时，调用方无法仅凭错误判断新文件是否已经就位。
/// 文案要求先比对当前 master.key 与旧 key 备份，避免把已成功的轮换误判为失败。
fn write_outcome_uncertain(path: &Path, cause: &dyn std::fmt::Display) -> CoreError {
    CoreError::Invalid(format!(
        "写入 {} 时中止（{cause}）。新 key 可能已写入：请先比对当前 master.key 与旧 key 备份；\
         若两者不同，说明轮换已成功（master.key 已是新 key），核验后再决定恢复旧 DB 或继续；\
         若两者相同，说明替换未发生，可按操作前备份恢复或重试",
        path.display()
    ))
}

/// 用 `O_NOFOLLOW` 打开并读回文件，逐字节比对。读取内容放进 `Zeroizing`，
/// 出错时只报路径，不报内容。
fn verify_secret_file(path: &Path, expected: &[u8]) -> Result<()> {
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    }
    let file = opts
        .open(path)
        .map_err(|e| CoreError::Invalid(format!("写后校验无法打开 {}：{e}", path.display())))?;
    if !file.metadata()?.is_file() {
        return Err(CoreError::Invalid(format!(
            "写后校验失败：{} 不是普通文件",
            path.display()
        )));
    }

    use std::io::Read;
    let mut got = zeroize::Zeroizing::new(Vec::with_capacity(expected.len()));
    file.take(expected.len() as u64 + 1)
        .read_to_end(&mut got)
        .map_err(|e| CoreError::Invalid(format!("写后校验读取 {} 失败：{e}", path.display())))?;
    if got.as_slice() != expected {
        return Err(CoreError::Invalid(format!(
            "写后校验失败：{} 的内容与写入不一致",
            path.display()
        )));
    }
    Ok(())
}

/// fsync 目录项。文件本身的 fsync 只保证内容落盘，rename 的新名字要靠目录
/// fsync 才会在断电后仍然存在。仅 Unix 有意义。
#[cfg(unix)]
fn fsync_dir(dir: &Path) -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let f = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_CLOEXEC)
        .open(dir)?;
    f.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_path(name: &str) -> std::path::PathBuf {
        let mut p = std::env::temp_dir();
        p.push(format!(
            "zaobot-crypto-{}-{}-{}",
            name,
            std::process::id(),
            rand_suffix()
        ));
        p
    }

    fn rand_suffix() -> u64 {
        use std::time::{SystemTime, UNIX_EPOCH};
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0)
    }

    /// 目标文件同目录下残留的本次临时文件。
    fn leftover_tmp_files(path: &Path) -> Vec<std::path::PathBuf> {
        let parent = path.parent().unwrap();
        let prefix = format!(".{}.tmp-", path.file_name().unwrap().to_string_lossy());
        std::fs::read_dir(parent)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .map(|n| n.to_string_lossy().starts_with(&prefix))
                    .unwrap_or(false)
            })
            .collect()
    }

    #[test]
    fn roundtrip_string() {
        let key = MasterKey::ephemeral().unwrap();
        let blob = key.encrypt_str("sk-deepseek-abcdefghijklmn").unwrap();
        assert_ne!(&blob[0..4], b"sk-d", "密文里不该出现明文");
        assert_eq!(
            key.decrypt_str(&blob).unwrap(),
            "sk-deepseek-abcdefghijklmn"
        );
    }

    #[test]
    fn nonce_is_random_so_ciphertext_differs() {
        let key = MasterKey::ephemeral().unwrap();
        let a = key.encrypt_str("same").unwrap();
        let b = key.encrypt_str("same").unwrap();
        assert_ne!(a, b, "同一明文两次加密必须不同（nonce 随机）");
        assert_eq!(key.decrypt_str(&a).unwrap(), key.decrypt_str(&b).unwrap());
    }

    #[test]
    fn wrong_key_cannot_decrypt() {
        let a = MasterKey::ephemeral().unwrap();
        let b = MasterKey::ephemeral().unwrap();
        let blob = a.encrypt_str("secret").unwrap();
        assert!(b.decrypt_str(&blob).is_err());
    }

    #[test]
    fn truncated_blob_is_rejected() {
        let key = MasterKey::ephemeral().unwrap();
        assert!(key.decrypt(&[0u8; 4]).is_err());
        let mut blob = key.encrypt_str("x").unwrap();
        blob.truncate(blob.len() - 1);
        assert!(key.decrypt(&blob).is_err(), "被截断的密文必须失败");
    }

    #[test]
    fn persists_and_reloads() {
        let path = tmp_path("persist");
        let k1 = MasterKey::load_or_create(&path).unwrap();
        let blob = k1.encrypt_str("token").unwrap();
        let k2 = MasterKey::load_or_create(&path).unwrap();
        assert_eq!(k2.decrypt_str(&blob).unwrap(), "token");
        assert_eq!(k1.export_raw(), k2.export_raw());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "主密钥必须 0600");
        }
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn rejects_wrong_length_key_file() {
        let path = tmp_path("short");
        std::fs::write(&path, b"tooshort").unwrap();
        assert!(MasterKey::load_or_create(&path).is_err());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn rekey_read_never_creates_a_missing_key() {
        let path = tmp_path("missing-read");
        assert!(!path.exists());
        assert!(MasterKey::read(&path).is_err(), "读取不能自动生成密钥");
        assert!(!path.exists(), "失败的读取不能留下文件");
    }

    #[test]
    fn rekey_write_to_replaces_existing_key_with_0600() {
        let path = tmp_path("write-to");
        let _ = std::fs::remove_file(&path);
        let k1 = MasterKey::generate().unwrap();
        k1.write_to(&path).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), k1.export_raw().as_slice());

        let k2 = MasterKey::generate().unwrap();
        k2.write_to(&path).unwrap();
        assert_eq!(
            std::fs::read(&path).unwrap(),
            k2.export_raw().as_slice(),
            "第二次 write_to 必须原子替换旧文件"
        );
        assert!(
            leftover_tmp_files(&path).is_empty(),
            "rename 之后不能留下临时文件：{:?}",
            leftover_tmp_files(&path)
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "write_to 必须落成 0600");
        }
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn rekey_write_to_cleans_temp_file_when_rename_fails() {
        let target = tmp_path("rename-fail");
        std::fs::create_dir_all(&target).unwrap();
        let key = MasterKey::generate().unwrap();
        assert!(
            key.write_to(&target).is_err(),
            "目标是目录时 rename 必须失败"
        );
        assert!(target.is_dir(), "失败不能破坏原目标");
        assert!(
            leftover_tmp_files(&target).is_empty(),
            "写入失败必须删除临时文件：{:?}",
            leftover_tmp_files(&target)
        );
        let _ = std::fs::remove_dir_all(&target);
    }

    #[cfg(unix)]
    #[test]
    fn rekey_write_to_failure_keeps_existing_key_file() {
        use std::os::unix::fs::PermissionsExt;

        // root 会绕过目录写权限，无法制造这个失败。
        if unsafe { libc::geteuid() } == 0 {
            return;
        }

        let dir = tmp_path("keep-old").with_extension("d");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("master.key");
        let old_bytes = [0x5au8; KEY_LEN];
        std::fs::write(&path, old_bytes).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();

        // 目录不可写：临时文件创建失败，rename 根本不会发生。
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
        let new = MasterKey::generate().unwrap();
        let attempted = new.write_to(&path);
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();

        assert!(attempted.is_err(), "不可写目录中写密钥必须失败");
        assert_eq!(
            std::fs::read(&path).unwrap(),
            old_bytes,
            "失败时原密钥文件必须逐字节保持原样"
        );
        assert!(leftover_tmp_files(&path).is_empty(), "不能留下临时文件");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn rekey_write_to_replaces_symlink_entry_without_following_it() {
        let dir = tmp_path("symlink-target").with_extension("d");
        std::fs::create_dir_all(&dir).unwrap();
        let victim = dir.join("victim");
        std::fs::write(&victim, b"do-not-touch").unwrap();
        let link = dir.join("master.key");
        std::os::unix::fs::symlink(&victim, &link).unwrap();

        let key = MasterKey::generate().unwrap();
        key.write_to(&link).unwrap();

        assert_eq!(
            std::fs::read(&victim).unwrap(),
            b"do-not-touch",
            "不能跟随符号链接写穿到其目标"
        );
        assert!(
            !std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink(),
            "rename 应把符号链接本身替换成普通密钥文件"
        );
        assert_eq!(std::fs::read(&link).unwrap(), key.export_raw().as_slice());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rekey_debug_and_errors_do_not_leak_key_bytes() {
        let key = MasterKey::generate().unwrap();
        let hexed = hex::encode(key.export_raw());
        let debug = format!("{key:?}");
        assert!(!debug.contains(&hexed), "Debug 不能出现密钥：{debug}");
        assert!(debug.contains("已隐藏"), "{debug}");

        let err = MasterKey::read(&tmp_path("does-not-exist-anywhere"))
            .unwrap_err()
            .to_string();
        assert!(!err.contains(&hexed), "错误信息不能出现密钥：{err}");
    }
}
