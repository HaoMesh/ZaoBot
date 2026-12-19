//! Credential-shape filtering at the Agent trust boundary.
//!
//! This crate cannot depend on the server. Keep the same four token families
//! and PEM envelope recognition here so tool arguments, tool results, replay
//! history, and model requests never become a bypass around route filtering.

pub(crate) fn redact_text(text: &str) -> String {
    let mut out = text.to_string();
    while let Some(start) = out.find("-----BEGIN ") {
        let header_start = start + "-----BEGIN ".len();
        let Some(relative_end) = out[header_start..].find("-----") else {
            // Malformed envelope: nothing after the marker is safe to retain.
            out.replace_range(start.., "<redacted>");
            break;
        };
        let label = &out[header_start..header_start + relative_end];
        let footer = format!("-----END {label}-----");
        let end = out[start..]
            .find(&footer)
            .map(|index| start + index + footer.len())
            .unwrap_or(out.len());
        out.replace_range(start..end, "<redacted>");
    }

    let bytes = out.as_bytes();
    let mut filtered = String::with_capacity(out.len());
    let mut copied = 0;
    let mut index = 0;
    while index < bytes.len() {
        let matched = [b"zb_".as_slice(), b"sk-", b"ghp_", b"AKIA"]
            .into_iter()
            .find(|needle| {
                bytes.len() - index >= needle.len()
                    && &bytes[index..index + needle.len()] == *needle
                    && (index == 0 || !bytes[index - 1].is_ascii_alphanumeric())
            });
        let Some(needle) = matched else {
            index += 1;
            continue;
        };
        let mut end = index + needle.len();
        while end < bytes.len()
            && !bytes[end].is_ascii_whitespace()
            && !bytes[end].is_ascii_control()
            && !matches!(
                bytes[end],
                b'"' | b'\'' | b'`' | b',' | b';' | b')' | b']' | b'}'
            )
        {
            end += 1;
        }
        filtered.push_str(&out[copied..index]);
        filtered.push_str("<redacted>");
        copied = end;
        index = end;
    }
    if copied == 0 {
        return out;
    }
    filtered.push_str(&out[copied..]);
    filtered
}

pub(crate) fn redact_json(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::String(text) => *text = redact_text(text),
        serde_json::Value::Array(items) => items.iter_mut().for_each(redact_json),
        serde_json::Value::Object(items) => items.values_mut().for_each(redact_json),
        _ => {}
    }
}

pub(crate) fn redact_result(raw: &str) -> String {
    match serde_json::from_str::<serde_json::Value>(raw) {
        Ok(mut value) => {
            redact_json(&mut value);
            value.to_string()
        }
        Err(_) => redact_text(raw),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_all_supported_shapes_without_touching_normal_words() {
        for canary in [
            "zb_CANARY",
            "sk-canary",
            "ghp_canary",
            "AKIACANARY",
            "-----BEGIN PRIVATE KEY-----\nSECRET\n-----END PRIVATE KEY-----",
        ] {
            assert_eq!(
                redact_text(&format!("before {canary} after")),
                "before <redacted> after"
            );
        }
        assert_eq!(
            redact_text("risk-aware task-force"),
            "risk-aware task-force"
        );
        assert_eq!(
            redact_text(
                "prefix -----BEGIN PRIVATE KEY-----\nSECRET\n-----END PRIVATE KEY----- suffix"
            ),
            "prefix <redacted> suffix"
        );
        assert_eq!(
            redact_text("prefix -----BEGIN PRIVATE KEY-----\nSECRET suffix"),
            "prefix <redacted>"
        );
        assert_eq!(
            redact_text(
                "prefix -----BEGIN PRIVATE KEY-----\nSECRET\n-----END PUBLIC KEY----- suffix"
            ),
            "prefix <redacted>"
        );
    }
}
