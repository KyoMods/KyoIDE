use std::time::Duration;

use serde_json::{Value, json};

use crate::error::{KyoError, KyoResult};

/// Lightweight QEMU Machine Protocol (QMP) client for graceful lifecycle management
/// (`qmp_capabilities` -> `query-status`, `system_powerdown`, `quit`).
pub struct QmpClient {
    socket_path: String,
}

impl QmpClient {
    pub fn new(socket_path: impl Into<String>) -> Self {
        Self {
            socket_path: socket_path.into(),
        }
    }

    pub async fn query_status(&self) -> KyoResult<String> {
        let reply = self.execute(json!({ "execute": "query-status" })).await?;
        let status = reply
            .get("return")
            .and_then(|r| r.get("status"))
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_owned();
        Ok(status)
    }

    pub async fn system_powerdown(&self) -> KyoResult<()> {
        let _ = self
            .execute(json!({ "execute": "system_powerdown" }))
            .await?;
        Ok(())
    }

    pub async fn quit(&self) -> KyoResult<()> {
        let _ = self.execute(json!({ "execute": "quit" })).await?;
        Ok(())
    }

    #[cfg(unix)]
    async fn execute(&self, command: Value) -> KyoResult<Value> {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        use tokio::net::UnixStream;

        let stream = tokio::time::timeout(
            Duration::from_secs(3),
            UnixStream::connect(&self.socket_path),
        )
        .await
        .map_err(|_| KyoError::Vm {
            code: "QMP_CONNECT_TIMEOUT",
            message: format!("Timed out connecting to QMP socket {}", self.socket_path),
        })?
        .map_err(|e| KyoError::Vm {
            code: "QMP_CONNECT_FAILED",
            message: format!("{}: {e}", self.socket_path),
        })?;

        let (read_half, mut write_half) = stream.into_split();
        let mut reader = BufReader::new(read_half);
        let mut line = String::new();

        // 1) Read greeting banner: {"QMP": ...}
        line.clear();
        tokio::time::timeout(Duration::from_secs(3), reader.read_line(&mut line))
            .await
            .map_err(|_| KyoError::Vm {
                code: "QMP_GREETING_TIMEOUT",
                message: "Timed out waiting for QMP greeting".to_owned(),
            })??;

        // 2) Negotiate capabilities.
        let mut caps_cmd = serde_json::to_vec(&json!({ "execute": "qmp_capabilities" }))
            .map_err(|e| KyoError::Vm {
                code: "QMP_ENCODE_FAILED",
                message: e.to_string(),
            })?;
        caps_cmd.push(b'\n');
        write_half.write_all(&caps_cmd).await?;
        write_half.flush().await?;
        let _ = read_qmp_reply(&mut reader).await?;

        // 3) Send actual command.
        let mut payload = serde_json::to_vec(&command).map_err(|e| KyoError::Vm {
            code: "QMP_ENCODE_FAILED",
            message: e.to_string(),
        })?;
        payload.push(b'\n');
        write_half.write_all(&payload).await?;
        write_half.flush().await?;
        read_qmp_reply(&mut reader).await
    }

    #[cfg(not(unix))]
    async fn execute(&self, _command: Value) -> KyoResult<Value> {
        Err(KyoError::Vm {
            code: "QMP_WSL_UNAVAILABLE",
            message: format!(
                "Direct Unix QMP sockets ({}) are unavailable outside Unix/WSL2.",
                self.socket_path
            ),
        })
    }
}

#[cfg(unix)]
async fn read_qmp_reply<R: tokio::io::AsyncBufRead + Unpin>(reader: &mut R) -> KyoResult<Value> {
    use tokio::io::AsyncBufReadExt;
    let mut line = String::new();
    for _ in 0..32 {
        line.clear();
        let n = tokio::time::timeout(Duration::from_secs(3), reader.read_line(&mut line))
            .await
            .map_err(|_| KyoError::Vm {
                code: "QMP_READ_TIMEOUT",
                message: "Timed out waiting for QMP response".to_owned(),
            })??;
        if n == 0 {
            return Err(KyoError::Vm {
                code: "QMP_EOF",
                message: "QMP socket closed unexpectedly".to_owned(),
            });
        }
        let val: Value = serde_json::from_str(&line).map_err(|e| KyoError::Vm {
            code: "QMP_BAD_JSON",
            message: e.to_string(),
        })?;
        // Skip asynchronous events (`{"event": ...}`).
        if val.get("event").is_some() {
            continue;
        }
        if let Some(err) = val.get("error") {
            return Err(KyoError::Vm {
                code: "QMP_ERROR",
                message: err.to_string(),
            });
        }
        return Ok(val);
    }
    Err(KyoError::Vm {
        code: "QMP_TOO_MANY_EVENTS",
        message: "Received too many QMP events without a reply".to_owned(),
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::UnixListener;

    #[tokio::test]
    async fn qmp_handshake_status_and_powerdown_against_mock_socket() {
        let dir = tempfile::tempdir().expect("tmp");
        let sock_path = dir.path().join("mock-qmp.sock");
        let listener = UnixListener::bind(&sock_path).expect("bind");

        let server = tokio::spawn(async move {
            for _ in 0..2 {
                let (stream, _) = listener.accept().await.expect("accept");
                let (r, mut w) = stream.into_split();
                let mut reader = BufReader::new(r);
                w.write_all(b"{\"QMP\":{\"version\":{}}}\n").await.expect("greet");

                let mut line = String::new();
                reader.read_line(&mut line).await.expect("caps");
                w.write_all(b"{\"return\":{}}\n").await.expect("caps ack");

                line.clear();
                reader.read_line(&mut line).await.expect("cmd");
                let cmd: Value = serde_json::from_str(&line).expect("json");
                let reply = match cmd.get("execute").and_then(Value::as_str) {
                    Some("query-status") => {
                        "{\"event\":\"RESUME\"}\n{\"return\":{\"status\":\"running\"}}\n"
                    }
                    Some("system_powerdown") => "{\"return\":{}}\n",
                    _ => "{\"error\":{\"desc\":\"unknown\"}}\n",
                };
                w.write_all(reply.as_bytes()).await.expect("reply");
            }
        });

        let client = QmpClient::new(sock_path.to_string_lossy().into_owned());
        assert_eq!(client.query_status().await.expect("status"), "running");
        client.system_powerdown().await.expect("powerdown");
        server.await.expect("server");
    }
}
