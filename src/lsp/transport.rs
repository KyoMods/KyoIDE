use bytes::BytesMut;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::error::{KyoError, KyoResult};

/// Hard cap on a single JSON-RPC message body (32 MiB) to guard against corrupt headers.
const MAX_MESSAGE_BYTES: usize = 32 * 1024 * 1024;
const MAX_HEADER_BYTES: usize = 16 * 1024;

/// Encodes a JSON-RPC payload with the standard LSP `Content-Length` frame header.
pub fn encode_message(value: &serde_json::Value) -> KyoResult<Vec<u8>> {
    let body = serde_json::to_vec(value).map_err(|e| KyoError::Lsp {
        code: "LSP_ENCODE_FAILED",
        message: e.to_string(),
    })?;
    let header = format!("Content-Length: {}\r\n\r\n", body.len());
    let mut frame = Vec::with_capacity(header.len() + body.len());
    frame.extend_from_slice(header.as_bytes());
    frame.extend_from_slice(&body);
    Ok(frame)
}

/// Incremental JSON-RPC 2.0 `Content-Length` stream decoder.
#[derive(Debug, Default)]
pub struct LspDecoder {
    buf: BytesMut,
}

impl LspDecoder {
    pub fn new() -> Self {
        Self {
            buf: BytesMut::with_capacity(8 * 1024),
        }
    }

    pub fn push(&mut self, chunk: &[u8]) {
        self.buf.extend_from_slice(chunk);
    }

    /// Extracts and parses the next complete JSON-RPC message, or returns `Ok(None)`
    /// when more bytes are needed.
    pub fn next_message(&mut self) -> KyoResult<Option<serde_json::Value>> {
        let Some((header_end, sep_len)) = find_header_end(&self.buf) else {
            if self.buf.len() > MAX_HEADER_BYTES {
                return Err(KyoError::Lsp {
                    code: "LSP_HEADER_TOO_LARGE",
                    message: "LSP header exceeded 16 KiB without terminator".to_owned(),
                });
            }
            return Ok(None);
        };

        let header_bytes = &self.buf[..header_end];
        let header_str = std::str::from_utf8(header_bytes).map_err(|e| KyoError::Lsp {
            code: "LSP_BAD_HEADER",
            message: format!("non-UTF-8 header: {e}"),
        })?;
        let content_length = parse_content_length(header_str)?;

        let body_start = header_end + sep_len;
        let frame_len = body_start
            .checked_add(content_length)
            .ok_or_else(|| KyoError::Lsp {
                code: "LSP_BAD_LENGTH",
                message: "Content-Length overflow".to_owned(),
            })?;
        if self.buf.len() < frame_len {
            return Ok(None);
        }

        let _ = self.buf.split_to(body_start);
        let body = self.buf.split_to(content_length);
        let value = serde_json::from_slice(&body).map_err(|e| KyoError::Lsp {
            code: "LSP_INVALID_JSON",
            message: e.to_string(),
        })?;
        Ok(Some(value))
    }
}

fn find_header_end(buf: &[u8]) -> Option<(usize, usize)> {
    let mut i = 0;
    while i + 1 < buf.len() {
        if buf[i] == b'\r' && i + 3 < buf.len() && &buf[i..i + 4] == b"\r\n\r\n" {
            return Some((i, 4));
        }
        if buf[i] == b'\n' && buf[i + 1] == b'\n' {
            return Some((i, 2));
        }
        i += 1;
    }
    None
}

fn parse_content_length(header: &str) -> KyoResult<usize> {
    for line in header.lines() {
        let trimmed = line.trim();
        if let Some((name, val)) = trimmed.split_once(':')
            && name.trim().eq_ignore_ascii_case("content-length")
        {
            let len: usize = val.trim().parse().map_err(|_| KyoError::Lsp {
                code: "LSP_BAD_LENGTH",
                message: format!("invalid Content-Length value: {val}"),
            })?;
            if len > MAX_MESSAGE_BYTES {
                return Err(KyoError::Lsp {
                    code: "LSP_MESSAGE_TOO_LARGE",
                    message: format!("message length {len} exceeds 32 MiB limit"),
                });
            }
            return Ok(len);
        }
    }
    Err(KyoError::Lsp {
        code: "LSP_MISSING_LENGTH",
        message: "JSON-RPC frame missing Content-Length header".to_owned(),
    })
}

/// Reads the next framed JSON-RPC message from `reader`, returning `Ok(None)` on clean EOF.
pub async fn read_message<R: AsyncRead + Unpin>(
    reader: &mut R,
    decoder: &mut LspDecoder,
) -> KyoResult<Option<serde_json::Value>> {
    let mut scratch = [0u8; 8192];
    loop {
        if let Some(msg) = decoder.next_message()? {
            return Ok(Some(msg));
        }
        let n = reader.read(&mut scratch).await.map_err(|e| KyoError::Lsp {
            code: "LSP_READ_FAILED",
            message: e.to_string(),
        })?;
        if n == 0 {
            return Ok(None);
        }
        decoder.push(&scratch[..n]);
    }
}

/// Writes and flushes one framed JSON-RPC message to `writer`.
pub async fn write_message<W: AsyncWrite + Unpin>(
    writer: &mut W,
    value: &serde_json::Value,
) -> KyoResult<()> {
    let frame = encode_message(value)?;
    writer
        .write_all(&frame)
        .await
        .map_err(|e| KyoError::Lsp {
            code: "LSP_WRITE_FAILED",
            message: e.to_string(),
        })?;
    writer.flush().await.map_err(|e| KyoError::Lsp {
        code: "LSP_FLUSH_FAILED",
        message: e.to_string(),
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn decodes_fragmented_multibyte_utf8_and_back_to_back_frames() {
        let m1 = json!({ "jsonrpc": "2.0", "id": 1, "text": "Привет 🚀 Swift" });
        let m2 = json!({ "jsonrpc": "2.0", "method": "exit" });

        let mut stream = encode_message(&m1).expect("encode m1");
        stream.extend_from_slice(&encode_message(&m2).expect("encode m2"));

        let mut dec = LspDecoder::new();
        let mut decoded = Vec::new();
        // Feed 3 bytes at a time to split headers and multi-byte UTF-8 codepoints.
        for chunk in stream.chunks(3) {
            dec.push(chunk);
            while let Some(msg) = dec.next_message().expect("decode") {
                decoded.push(msg);
            }
        }
        assert_eq!(decoded, vec![m1, m2]);
    }

    #[test]
    fn parses_case_insensitive_header_and_lf_separator() {
        let body = r#"{"ok":true}"#;
        let raw = format!("content-length: {}\n\n{}", body.len(), body);
        let mut dec = LspDecoder::new();
        dec.push(raw.as_bytes());
        assert_eq!(dec.next_message().expect("ok"), Some(json!({ "ok": true })));
    }

    #[test]
    fn rejects_missing_content_length() {
        let mut dec = LspDecoder::new();
        dec.push(b"Content-Type: application/vscode-jsonrpc\r\n\r\n{}");
        let err = dec.next_message().expect_err("must fail");
        assert!(matches!(
            err,
            KyoError::Lsp {
                code: "LSP_MISSING_LENGTH",
                ..
            }
        ));
    }
}
