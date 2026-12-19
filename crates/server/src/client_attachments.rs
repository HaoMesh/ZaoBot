//! ZAO-03C attachment storage boundaries.
//!
//! The API accepts only a small MIME allowlist, a 10 MiB body, a caller
//! supplied SHA-256 and a server-generated object path. Uploads stream to a
//! `.part` file, verify size/hash/magic, then atomically rename. Downloads
//! are authorized per request and never expose the host path. Deletion and
//! session deletion tombstone the row and enqueue an outbox entry; physical
//! reclamation is asynchronous and idempotent.

use crate::state::AppState;
use std::path::{Component, Path, PathBuf};

pub const MAX_ATTACHMENT_BYTES: i64 = 10 * 1024 * 1024;
pub const MAX_ATTACHMENTS_PER_MESSAGE: usize = 4;
pub const PENDING_TTL_SECS: i64 = 24 * 3600;
pub const ATTACHMENTS_DIR: &str = "client-attachments";
const CLEANUP_BATCH: usize = 100;

pub const ALLOWED_MIME: &[&str] = &[
    "image/png",
    "image/jpeg",
    "image/gif",
    "image/webp",
    "application/pdf",
    "text/plain",
];

/// Normalize `Content-Type` to a bare lowercase type and require the
/// allowlist. Parameters (`; charset=...`) are accepted for text/plain.
pub fn normalize_mime(raw: &str) -> Option<&'static str> {
    let base = raw.split(';').next()?.trim().to_ascii_lowercase();
    ALLOWED_MIME.iter().copied().find(|mime| *mime == base)
}

pub fn valid_filename(raw: &str) -> bool {
    let count = raw.chars().count();
    if !(1..=120).contains(&count) || raw.trim() != raw || raw == "." || raw == ".." {
        return false;
    }
    !raw.chars()
        .any(|c| c.is_control() || c == '/' || c == '\\' || c == ':' || c == '"' || c == '\0')
}

/// Lowercase 64-hex SHA-256. The route compares this to both the declared
/// metadata and the bytes it receives.
pub fn valid_sha256(raw: &str) -> bool {
    raw.len() == 64
        && raw
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub fn object_relative_path(session_id: &str, attachment_id: &str) -> String {
    format!("{ATTACHMENTS_DIR}/{session_id}/{attachment_id}")
}

/// Resolve an outbox/DB relative object path under the data dir. Reject any
/// non-normal component (absolute paths, `..`, drive prefixes) and require
/// the fixed first directory; the API never accepts a path from clients.
pub fn safe_object_path(data_dir: &Path, relative: &str) -> Option<PathBuf> {
    let path = Path::new(relative);
    if path.is_absolute() {
        return None;
    }
    let mut components = path.components();
    match components.next() {
        Some(Component::Normal(first)) if first.to_str() == Some(ATTACHMENTS_DIR) => {}
        _ => return None,
    }
    for component in components {
        if !matches!(component, Component::Normal(_)) {
            return None;
        }
    }
    Some(data_dir.join(path))
}

/// Check only the first bytes. `text/plain` additionally gets a full UTF-8
/// check after the stream is written. Empty bodies are rejected by the size
/// check before this runs.
pub fn magic_matches(mime: &str, prefix: &[u8]) -> bool {
    match mime {
        "image/png" => prefix.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]),
        "image/jpeg" => prefix.starts_with(&[0xff, 0xd8, 0xff]),
        "image/gif" => prefix.starts_with(b"GIF87a") || prefix.starts_with(b"GIF89a"),
        "image/webp" => prefix.len() >= 12 && &prefix[0..4] == b"RIFF" && &prefix[8..12] == b"WEBP",
        "application/pdf" => prefix.starts_with(b"%PDF-"),
        "text/plain" => !prefix.is_empty() && !prefix.contains(&0),
        _ => false,
    }
}

/// RFC 5987 `Content-Disposition` with an ASCII fallback. Filenames are
/// validated before storage, so this only protects header syntax.
pub fn content_disposition(filename: &str) -> String {
    let ascii: String = filename
        .chars()
        .map(|c| {
            if c.is_ascii_graphic() && c != '"' && c != '\\' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let mut encoded = String::new();
    for byte in filename.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_' | b'~') {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    format!("attachment; filename=\"{ascii}\"; filename*=UTF-8''{encoded}")
}

/// Maintenance hook: physically remove queued objects. Missing files are a
/// success (the object may already be gone); other errors keep the outbox row
/// for the next hourly tick. Access stays closed either way because the
/// attachment row is tombstoned or cascaded.
pub fn process_cleanup(state: &AppState) -> (usize, usize) {
    let rows = match state.db.pending_client_attachment_cleanup(CLEANUP_BATCH) {
        Ok(rows) => rows,
        Err(err) => {
            tracing::warn!(error = %err, "读取附件清理 outbox 失败");
            return (0, 0);
        }
    };
    let mut cleaned = 0usize;
    let mut failed = 0usize;
    for row in rows {
        let result = match safe_object_path(&state.cfg.data_dir, &row.object_path) {
            Some(path) => match std::fs::remove_file(&path) {
                Ok(()) => Ok(()),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(err) => Err(err),
            },
            None => Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "object path 非法",
            )),
        };
        match result {
            Ok(()) => {
                if let Err(err) = state.db.complete_client_attachment_cleanup(row.id) {
                    tracing::warn!(
                        outbox = row.id,
                        attachment = %row.attachment_id,
                        error = %err,
                        "完成附件清理 outbox 失败"
                    );
                    failed += 1;
                } else {
                    cleaned += 1;
                }
            }
            Err(err) => {
                if let Err(e) = state.db.retry_client_attachment_cleanup(
                    row.id,
                    &err.to_string(),
                    zaobot_playbook::time::now_secs(),
                ) {
                    tracing::warn!(outbox = row.id, error = %e, "记录附件清理失败状态失败");
                }
                failed += 1;
            }
        }
    }
    (cleaned, failed)
}
