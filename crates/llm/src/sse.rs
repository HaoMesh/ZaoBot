//! SSE 帧解码。
//!
//! 不用现成库的原因：国内中转站和自建网关的实现五花八门——
//! 有的用 `\r\n\r\n` 分帧，有的不发 `[DONE]`，有的在 `data:` 后不加空格，
//! 有的把多行 data 拼成一行。自己写 80 行比调试别人的抽象快。
//!
//! 关键点：按**字节**缓冲，不按 String 切。中文占 3 字节，
//! 一个 chunk 正好切在字符中间时，先转 String 会得到乱码或 panic。

#[derive(Debug, Clone)]
pub struct Frame {
    pub event: Option<String>,
    pub data: String,
}

#[derive(Debug, Default)]
pub struct SseDecoder {
    buf: Vec<u8>,
}

impl SseDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    /// 喂入任意长度的字节块，吐出已经完整的帧。
    pub fn push(&mut self, chunk: &[u8]) -> Vec<Frame> {
        self.buf.extend_from_slice(chunk);
        let mut out = Vec::new();
        while let Some((pos, sep_len)) = find_boundary(&self.buf) {
            let raw: Vec<u8> = self.buf.drain(..pos + sep_len).collect();
            if let Some(frame) = parse_frame(&raw[..pos]) {
                out.push(frame);
            }
        }
        out
    }

    /// 流结束时冲刷残留（有些端点最后一个帧没有尾随空行）。
    pub fn finish(&mut self) -> Option<Frame> {
        if self.buf.is_empty() {
            return None;
        }
        let raw = std::mem::take(&mut self.buf);
        parse_frame(&raw)
    }
}

fn parse_frame(raw: &[u8]) -> Option<Frame> {
    let text = std::str::from_utf8(raw).ok()?;
    let mut event = None;
    let mut data_lines: Vec<&str> = Vec::new();

    for line in text.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.is_empty() || line.starts_with(':') {
            continue;
        }
        if let Some(rest) = line.strip_prefix("event:") {
            event = Some(rest.trim_start().to_string());
        } else if let Some(rest) = line.strip_prefix("data:") {
            // 规范：冒号后可有一个空格，去掉恰好一个
            let v = rest.strip_prefix(' ').unwrap_or(rest);
            data_lines.push(v);
        }
    }

    if data_lines.is_empty() {
        return None;
    }
    Some(Frame {
        event,
        data: data_lines.join("\n"),
    })
}

fn find_boundary(buf: &[u8]) -> Option<(usize, usize)> {
    let crlf = find(buf, b"\r\n\r\n").map(|p| (p, 4));
    let lf = find(buf, b"\n\n").map(|p| (p, 2));
    match (crlf, lf) {
        (Some(a), Some(b)) => Some(if a.0 <= b.0 { a } else { b }),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_on_double_newline() {
        let mut d = SseDecoder::new();
        let frames = d.push(b"data: {\"a\":1}\n\ndata: {\"a\":2}\n\n");
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].data, "{\"a\":1}");
    }

    #[test]
    fn splits_on_crlf() {
        let mut d = SseDecoder::new();
        let frames = d.push(b"data: hello\r\n\r\n");
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].data, "hello");
    }

    #[test]
    fn survives_split_multibyte() {
        let payload = "data: 中文\n\n".as_bytes();
        let mut d = SseDecoder::new();
        // 故意切在汉字中间的字节位置
        let cut = "data: 中".len() - 1;
        assert!(d.push(&payload[..cut]).is_empty());
        let frames = d.push(&payload[cut..]);
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].data, "中文");
    }

    #[test]
    fn keeps_event_name() {
        let mut d = SseDecoder::new();
        let frames = d.push(b"event: message_stop\ndata: {}\n\n");
        assert_eq!(frames[0].event.as_deref(), Some("message_stop"));
    }

    #[test]
    fn flushes_tail_without_trailing_blank_line() {
        let mut d = SseDecoder::new();
        assert!(d.push(b"data: tail").is_empty());
        assert_eq!(d.finish().unwrap().data, "tail");
    }
}
