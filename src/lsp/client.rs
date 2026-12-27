use std::collections::HashMap;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use lsp_types::{
    ClientCapabilities, CompletionClientCapabilities, CompletionItem, CompletionParams,
    CompletionResponse, DiagnosticSeverity, DidChangeTextDocumentParams,
    DidCloseTextDocumentParams, DidOpenTextDocumentParams, DidSaveTextDocumentParams,
    GeneralClientCapabilities, GotoDefinitionParams, GotoDefinitionResponse, Hover,
    HoverClientCapabilities, HoverParams, InitializeParams, InitializeResult,
    InitializedParams, Location, MarkupKind, NumberOrString, Position, PositionEncodingKind,
    PublishDiagnosticsParams, Range, TextDocumentClientCapabilities,
    TextDocumentContentChangeEvent, TextDocumentIdentifier, TextDocumentItem,
    TextDocumentPositionParams, TextDocumentSyncCapability, TextDocumentSyncKind, Uri,
    VersionedTextDocumentIdentifier, WorkspaceFolder,
};
use parking_lot::Mutex as SyncMutex;
use serde_json::{Value, json};
use tokio::sync::{Mutex, mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use crate::error::{KyoError, KyoResult};
use crate::lsp::transport::{LspDecoder, read_message, write_message};
use crate::platform::environment::{BuildEnvironment, CommandSpec};
use crate::platform::path_translator::PathTranslator;
use crate::platform::process_supervisor::ProcessSupervisorHandle;
use crate::types::HostPath;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PositionEncoding {
    #[default]
    Utf16,
    Utf8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LspStatus {
    #[default]
    Stopped,
    Starting,
    Ready,
    Crashed {
        restarts: u32,
        last_error: Option<&'static str>,
    },
    Unavailable,
}

impl LspStatus {
    pub fn short_label(self) -> &'static str {
        match self {
            Self::Stopped => "LSP off",
            Self::Starting => "LSP starting",
            Self::Ready => "LSP ready",
            Self::Crashed { .. } => "LSP crashed",
            Self::Unavailable => "LSP absent",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiDiagnostic {
    pub path: HostPath,
    pub range: Range,
    pub severity: DiagnosticSeverity,
    pub source: Option<String>,
    pub code: Option<String>,
    pub message: String,
    pub suppressed_by_logos: bool,
}

#[derive(Debug, Clone)]
pub enum LspNotification {
    StatusChanged(LspStatus),
    Diagnostics {
        path: HostPath,
        items: Vec<UiDiagnostic>,
    },
}

#[async_trait]
pub trait LspClient: Send + Sync {
    fn position_encoding(&self) -> PositionEncoding;
    fn sync_kind(&self) -> TextDocumentSyncKind;
    async fn start(
        &self,
        workspace_root: &HostPath,
        notify_tx: flume::Sender<LspNotification>,
        cancel: CancellationToken,
    ) -> KyoResult<()>;
    async fn did_open(
        &self,
        path: &HostPath,
        language_id: &str,
        version: i32,
        text: String,
    ) -> KyoResult<()>;
    async fn did_change(
        &self,
        path: &HostPath,
        version: i32,
        changes: Vec<TextDocumentContentChangeEvent>,
    ) -> KyoResult<()>;
    async fn did_save(&self, path: &HostPath) -> KyoResult<()>;
    async fn did_close(&self, path: &HostPath) -> KyoResult<()>;
    async fn completion(&self, path: &HostPath, pos: Position) -> KyoResult<Vec<CompletionItem>>;
    async fn hover(&self, path: &HostPath, pos: Position) -> KyoResult<Option<Hover>>;
    async fn goto_definition(&self, path: &HostPath, pos: Position) -> KyoResult<Vec<Location>>;
    async fn format(
        &self,
        _path: &HostPath,
        _tab_size: u32,
    ) -> KyoResult<Vec<lsp_types::TextEdit>> {
        Ok(Vec::new())
    }
    async fn shutdown(&self) -> KyoResult<()>;
}

type PendingMap = Arc<SyncMutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>>;

struct LspSession {
    write_tx: mpsc::Sender<Value>,
    pending: PendingMap,
    next_id: AtomicU64,
    supervisor: Arc<ProcessSupervisorHandle>,
    session_cancel: CancellationToken,
}

impl LspSession {
    async fn notify(&self, method: &str, params: Value) -> KyoResult<()> {
        let msg = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });
        self.write_tx.send(msg).await.map_err(|_| KyoError::Lsp {
            code: "LSP_CHANNEL_CLOSED",
            message: "sourcekit-lsp transport is closed".to_owned(),
        })
    }

    async fn request(&self, method: &str, params: Value, timeout: Duration) -> KyoResult<Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().insert(id, tx);

        let msg = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        if self.write_tx.send(msg).await.is_err() {
            self.pending.lock().remove(&id);
            return Err(KyoError::Lsp {
                code: "LSP_CHANNEL_CLOSED",
                message: "sourcekit-lsp transport is closed".to_owned(),
            });
        }

        let res = tokio::time::timeout(timeout, rx).await;
        match res {
            Ok(Ok(Ok(val))) => Ok(val),
            Ok(Ok(Err(err))) => Err(KyoError::Lsp {
                code: "LSP_RPC_ERROR",
                message: err,
            }),
            Ok(Err(_)) => Err(KyoError::Lsp {
                code: "LSP_RESPONSE_DROPPED",
                message: format!("{method}: server exited before replying"),
            }),
            Err(_) => {
                self.pending.lock().remove(&id);
                Err(KyoError::Lsp {
                    code: "LSP_TIMEOUT",
                    message: format!("{method} timed out after {timeout:?}"),
                })
            }
        }
    }
}

pub struct SourceKitLspClient {
    env: Arc<dyn BuildEnvironment>,
    server_label: String,
    binary: String,
    args: Vec<String>,
    session: Mutex<Option<Arc<LspSession>>>,
    encoding: SyncMutex<PositionEncoding>,
    sync_kind: SyncMutex<TextDocumentSyncKind>,
}

/// General JSON-RPC stdio LSP client supporting any registered language server.
pub type StdioLspClient = SourceKitLspClient;

impl SourceKitLspClient {
    pub fn new(env: Arc<dyn BuildEnvironment>, binary: Option<String>) -> Self {
        Self::new_with_spec(
            env,
            "sourcekit-lsp",
            binary.unwrap_or_else(|| "sourcekit-lsp".to_owned()),
            Vec::new(),
        )
    }

    pub fn new_with_spec(
        env: Arc<dyn BuildEnvironment>,
        server_label: impl Into<String>,
        binary: String,
        args: Vec<String>,
    ) -> Self {
        Self {
            env,
            server_label: server_label.into(),
            binary,
            args,
            session: Mutex::new(None),
            encoding: SyncMutex::new(PositionEncoding::Utf16),
            sync_kind: SyncMutex::new(TextDocumentSyncKind::INCREMENTAL),
        }
    }

    pub fn server_label(&self) -> &str {
        &self.server_label
    }

    async fn active_session(&self) -> KyoResult<Arc<LspSession>> {
        self.session
            .lock()
            .await
            .clone()
            .ok_or_else(|| KyoError::Lsp {
                code: "LSP_NOT_RUNNING",
                message: "sourcekit-lsp is not running".to_owned(),
            })
    }

    fn host_path_to_env_uri(&self, path: &HostPath) -> KyoResult<Uri> {
        host_path_to_env_uri(self.env.translator(), path)
    }

    fn env_uri_to_host_uri(&self, uri: &Uri) -> KyoResult<Uri> {
        let env_url = url::Url::parse(uri.as_str()).map_err(|e| KyoError::Lsp {
            code: "LSP_BAD_URI",
            message: format!("{}: {e}", uri.as_str()),
        })?;
        let host_url = self.env.translator().env_uri_to_host_uri(&env_url)?;
        Uri::from_str(host_url.as_str()).map_err(|e| KyoError::Lsp {
            code: "LSP_BAD_URI",
            message: format!("{host_url}: {e}"),
        })
    }
}

pub fn host_path_to_env_uri(translator: &dyn PathTranslator, path: &HostPath) -> KyoResult<Uri> {
    let host_url = url::Url::from_file_path(path.as_path()).map_err(|_| KyoError::Lsp {
        code: "LSP_BAD_PATH",
        message: format!("cannot build file URI from {}", path.to_lossy_string()),
    })?;
    let env_url = translator.host_uri_to_env_uri(&host_url)?;
    Uri::from_str(env_url.as_str()).map_err(|e| KyoError::Lsp {
        code: "LSP_BAD_URI",
        message: format!("{env_url}: {e}"),
    })
}

pub fn env_uri_to_host_path(translator: &dyn PathTranslator, uri: &Uri) -> KyoResult<HostPath> {
    let env_url = url::Url::parse(uri.as_str()).map_err(|e| KyoError::Lsp {
        code: "LSP_BAD_URI",
        message: format!("{}: {e}", uri.as_str()),
    })?;
    let host_url = translator.env_uri_to_host_uri(&env_url)?;
    let path_buf = host_url.to_file_path().map_err(|_| {
        // Fallback for UNC WSL URIs (`file://wsl.localhost/...`) where `to_file_path`
        // may return Err on non-Windows hosts during unit tests.
        KyoError::Lsp {
            code: "LSP_NON_FILE_URI",
            message: format!("URI is not a local file path: {host_url}"),
        }
    })?;
    Ok(HostPath(path_buf))
}

fn host_uri_to_env_uri_string(translator: &dyn PathTranslator, host_uri: &url::Url) -> KyoResult<Uri> {
    let env_url = translator.host_uri_to_env_uri(host_uri)?;
    Uri::from_str(env_url.as_str()).map_err(|e| KyoError::Lsp {
        code: "LSP_BAD_URI",
        message: format!("{env_url}: {e}"),
    })
}

fn build_initialize_params(root_uri: Uri, root_name: String) -> InitializeParams {
    InitializeParams {
        process_id: Some(std::process::id()),
        capabilities: ClientCapabilities {
            general: Some(GeneralClientCapabilities {
                position_encodings: Some(vec![
                    PositionEncodingKind::UTF16,
                    PositionEncodingKind::UTF8,
                ]),
                ..Default::default()
            }),
            text_document: Some(TextDocumentClientCapabilities {
                completion: Some(CompletionClientCapabilities {
                    completion_item: Some(lsp_types::CompletionItemCapability {
                        snippet_support: Some(false),
                        documentation_format: Some(vec![
                            MarkupKind::PlainText,
                            MarkupKind::Markdown,
                        ]),
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
                hover: Some(HoverClientCapabilities {
                    content_format: Some(vec![MarkupKind::PlainText, MarkupKind::Markdown]),
                    ..Default::default()
                }),
                ..Default::default()
            }),
            ..Default::default()
        },
        workspace_folders: Some(vec![WorkspaceFolder {
            uri: root_uri,
            name: root_name,
        }]),
        ..Default::default()
    }
}

fn negotiate_encoding(result: &InitializeResult) -> PositionEncoding {
    match result.capabilities.position_encoding.as_ref() {
        Some(k) if *k == PositionEncodingKind::UTF8 => PositionEncoding::Utf8,
        _ => PositionEncoding::Utf16,
    }
}

fn negotiate_sync_kind(result: &InitializeResult) -> TextDocumentSyncKind {
    match &result.capabilities.text_document_sync {
        Some(TextDocumentSyncCapability::Kind(kind)) => *kind,
        Some(TextDocumentSyncCapability::Options(opts)) => opts
            .change
            .unwrap_or(TextDocumentSyncKind::INCREMENTAL),
        None => TextDocumentSyncKind::FULL,
    }
}

fn fail_all_pending(pending: &PendingMap, reason: &str) {
    let drained: Vec<_> = pending.lock().drain().collect();
    for (_, tx) in drained {
        let _ = tx.send(Err(reason.to_owned()));
    }
}

#[async_trait]
impl LspClient for SourceKitLspClient {
    fn position_encoding(&self) -> PositionEncoding {
        *self.encoding.lock()
    }

    fn sync_kind(&self) -> TextDocumentSyncKind {
        *self.sync_kind.lock()
    }

    async fn start(
        &self,
        workspace_root: &HostPath,
        notify_tx: flume::Sender<LspNotification>,
        cancel: CancellationToken,
    ) -> KyoResult<()> {
        let binary_available = if self.env.is_wsl() {
            let probe = CommandSpec::new("command").arg("-v").arg(&self.binary);
            self.env
                .run_capture(probe, Duration::from_secs(3), cancel.clone())
                .await
                .is_ok_and(|(code, _, _)| code == 0)
                || self
                    .env
                    .file_exists(&crate::types::EnvPath(self.binary.clone()), cancel.clone())
                    .await
                    .unwrap_or(false)
        } else {
            PathBuf::from(&self.binary).is_file() || which::which(&self.binary).is_ok()
        };
        if !binary_available {
            let _ = notify_tx
                .send_async(LspNotification::StatusChanged(LspStatus::Unavailable))
                .await;
            return Err(KyoError::Lsp {
                code: "LSP_UNAVAILABLE",
                message: format!("{} is not installed in the active environment", self.binary),
            });
        }

        let _ = notify_tx
            .send_async(LspNotification::StatusChanged(LspStatus::Starting))
            .await;

        let env_root = self.env.translator().host_to_env(workspace_root)?;
        let mut spec = CommandSpec::new(&self.binary);
        for arg in &self.args {
            spec.args.push(arg.clone());
        }
        spec.cwd = Some(env_root);
        spec.stdin_piped = true;

        let session_cancel = cancel.child_token();
        let raw = self.env.spawn_raw(spec, session_cancel.clone()).await?;

        let (write_tx, mut write_rx) = mpsc::channel::<Value>(256);
        let pending: PendingMap = Arc::new(SyncMutex::new(HashMap::new()));

        let mut stdin = raw.stdin;
        let writer_cancel = session_cancel.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = writer_cancel.cancelled() => break,
                    maybe_msg = write_rx.recv() => {
                        let Some(msg) = maybe_msg else { break };
                        if let Err(err) = write_message(&mut stdin, &msg).await {
                            tracing::debug!(%err, "sourcekit-lsp write failed");
                            break;
                        }
                    }
                }
            }
        });

        let mut stderr_rx = raw.stderr_rx;
        let err_label = self.server_label.clone();
        tokio::spawn(async move {
            while let Some(line) = stderr_rx.recv().await {
                tracing::debug!(server = %err_label, "{line}");
            }
        });

        let mut stdout = raw.stdout;
        let pending_reader = Arc::clone(&pending);
        let notify_reader = notify_tx.clone();
        let env_reader = Arc::clone(&self.env);
        let reader_cancel = session_cancel.clone();
        let write_tx_reader = write_tx.clone();
        tokio::spawn(async move {
            let mut decoder = LspDecoder::new();
            let mut clean_eof = false;
            loop {
                tokio::select! {
                    _ = reader_cancel.cancelled() => {
                        clean_eof = true;
                        break;
                    }
                    res = read_message(&mut stdout, &mut decoder) => {
                        match res {
                            Ok(Some(msg)) => {
                                handle_incoming_message(
                                    msg,
                                    &pending_reader,
                                    &notify_reader,
                                    env_reader.translator(),
                                    &write_tx_reader,
                                ).await;
                            }
                            Ok(None) => break,
                            Err(err) => {
                                tracing::warn!(%err, "sourcekit-lsp read error");
                                break;
                            }
                        }
                    }
                }
            }
            fail_all_pending(&pending_reader, "sourcekit-lsp disconnected");
            if !clean_eof && !reader_cancel.is_cancelled() {
                let _ = notify_reader
                    .send_async(LspNotification::StatusChanged(LspStatus::Crashed {
                        restarts: 0,
                        last_error: Some("server stream closed"),
                    }))
                    .await;
            }
        });

        let session = Arc::new(LspSession {
            write_tx,
            pending,
            next_id: AtomicU64::new(1),
            supervisor: raw.supervisor,
            session_cancel,
        });

        let root_url =
            url::Url::from_file_path(workspace_root.as_path()).map_err(|_| KyoError::Lsp {
                code: "LSP_BAD_PATH",
                message: workspace_root.to_lossy_string(),
            })?;
        let root_uri = host_uri_to_env_uri_string(self.env.translator(), &root_url)?;
        let root_name = workspace_root
            .as_path()
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Workspace".to_owned());

        let params = serde_json::to_value(build_initialize_params(root_uri, root_name)).map_err(
            |e| KyoError::Lsp {
                code: "LSP_ENCODE_FAILED",
                message: e.to_string(),
            },
        )?;

        let init_val = session
            .request("initialize", params, Duration::from_secs(20))
            .await?;
        let init_result: InitializeResult =
            serde_json::from_value(init_val).map_err(|e| KyoError::Lsp {
                code: "LSP_INIT_PARSE_FAILED",
                message: e.to_string(),
            })?;
        let encoding = negotiate_encoding(&init_result);
        let sync_kind = negotiate_sync_kind(&init_result);
        *self.encoding.lock() = encoding;
        *self.sync_kind.lock() = sync_kind;

        let initialized =
            serde_json::to_value(InitializedParams {}).unwrap_or_else(|_| json!({}));
        session.notify("initialized", initialized).await?;

        *self.session.lock().await = Some(session);
        let _ = notify_tx
            .send_async(LspNotification::StatusChanged(LspStatus::Ready))
            .await;
        Ok(())
    }

    async fn did_open(
        &self,
        path: &HostPath,
        language_id: &str,
        version: i32,
        text: String,
    ) -> KyoResult<()> {
        let session = self.active_session().await?;
        let uri = self.host_path_to_env_uri(path)?;
        let params = serde_json::to_value(DidOpenTextDocumentParams {
            text_document: TextDocumentItem {
                uri,
                language_id: language_id.to_owned(),
                version,
                text,
            },
        })
        .map_err(|e| KyoError::Lsp {
            code: "LSP_ENCODE_FAILED",
            message: e.to_string(),
        })?;
        session.notify("textDocument/didOpen", params).await
    }

    async fn did_change(
        &self,
        path: &HostPath,
        version: i32,
        changes: Vec<TextDocumentContentChangeEvent>,
    ) -> KyoResult<()> {
        let session = self.active_session().await?;
        let uri = self.host_path_to_env_uri(path)?;
        let params = serde_json::to_value(DidChangeTextDocumentParams {
            text_document: VersionedTextDocumentIdentifier { uri, version },
            content_changes: changes,
        })
        .map_err(|e| KyoError::Lsp {
            code: "LSP_ENCODE_FAILED",
            message: e.to_string(),
        })?;
        session.notify("textDocument/didChange", params).await
    }

    async fn did_save(&self, path: &HostPath) -> KyoResult<()> {
        let session = self.active_session().await?;
        let uri = self.host_path_to_env_uri(path)?;
        let params = serde_json::to_value(DidSaveTextDocumentParams {
            text_document: TextDocumentIdentifier { uri },
            text: None,
        })
        .map_err(|e| KyoError::Lsp {
            code: "LSP_ENCODE_FAILED",
            message: e.to_string(),
        })?;
        session.notify("textDocument/didSave", params).await
    }

    async fn did_close(&self, path: &HostPath) -> KyoResult<()> {
        let session = self.active_session().await?;
        let uri = self.host_path_to_env_uri(path)?;
        let params = serde_json::to_value(DidCloseTextDocumentParams {
            text_document: TextDocumentIdentifier { uri },
        })
        .map_err(|e| KyoError::Lsp {
            code: "LSP_ENCODE_FAILED",
            message: e.to_string(),
        })?;
        session.notify("textDocument/didClose", params).await
    }

    async fn completion(&self, path: &HostPath, pos: Position) -> KyoResult<Vec<CompletionItem>> {
        let session = self.active_session().await?;
        let uri = self.host_path_to_env_uri(path)?;
        let params = serde_json::to_value(CompletionParams {
            text_document_position: TextDocumentPositionParams {
                text_document: TextDocumentIdentifier { uri },
                position: pos,
            },
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
            context: None,
        })
        .map_err(|e| KyoError::Lsp {
            code: "LSP_ENCODE_FAILED",
            message: e.to_string(),
        })?;
        let val = session
            .request("textDocument/completion", params, Duration::from_secs(5))
            .await?;
        if val.is_null() {
            return Ok(Vec::new());
        }
        let parsed: CompletionResponse = serde_json::from_value(val).map_err(|e| KyoError::Lsp {
            code: "LSP_PARSE_FAILED",
            message: e.to_string(),
        })?;
        Ok(match parsed {
            CompletionResponse::Array(items) => items,
            CompletionResponse::List(list) => list.items,
        })
    }

    async fn hover(&self, path: &HostPath, pos: Position) -> KyoResult<Option<Hover>> {
        let session = self.active_session().await?;
        let uri = self.host_path_to_env_uri(path)?;
        let params = serde_json::to_value(HoverParams {
            text_document_position_params: TextDocumentPositionParams {
                text_document: TextDocumentIdentifier { uri },
                position: pos,
            },
            work_done_progress_params: Default::default(),
        })
        .map_err(|e| KyoError::Lsp {
            code: "LSP_ENCODE_FAILED",
            message: e.to_string(),
        })?;
        let val = session
            .request("textDocument/hover", params, Duration::from_secs(5))
            .await?;
        if val.is_null() {
            return Ok(None);
        }
        let hover: Hover = serde_json::from_value(val).map_err(|e| KyoError::Lsp {
            code: "LSP_PARSE_FAILED",
            message: e.to_string(),
        })?;
        Ok(Some(hover))
    }

    async fn goto_definition(&self, path: &HostPath, pos: Position) -> KyoResult<Vec<Location>> {
        let session = self.active_session().await?;
        let uri = self.host_path_to_env_uri(path)?;
        let params = serde_json::to_value(GotoDefinitionParams {
            text_document_position_params: TextDocumentPositionParams {
                text_document: TextDocumentIdentifier { uri },
                position: pos,
            },
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
        })
        .map_err(|e| KyoError::Lsp {
            code: "LSP_ENCODE_FAILED",
            message: e.to_string(),
        })?;
        let val = session
            .request("textDocument/definition", params, Duration::from_secs(5))
            .await?;
        if val.is_null() {
            return Ok(Vec::new());
        }
        let parsed: GotoDefinitionResponse =
            serde_json::from_value(val).map_err(|e| KyoError::Lsp {
                code: "LSP_PARSE_FAILED",
                message: e.to_string(),
            })?;
        let raw_locations = match parsed {
            GotoDefinitionResponse::Scalar(loc) => vec![loc],
            GotoDefinitionResponse::Array(locs) => locs,
            GotoDefinitionResponse::Link(links) => links
                .into_iter()
                .map(|l| Location {
                    uri: l.target_uri,
                    range: l.target_selection_range,
                })
                .collect(),
        };
        let mut translated = Vec::with_capacity(raw_locations.len());
        for loc in raw_locations {
            if let Ok(host_uri) = self.env_uri_to_host_uri(&loc.uri) {
                translated.push(Location {
                    uri: host_uri,
                    range: loc.range,
                });
            }
        }
        Ok(translated)
    }

    async fn format(
        &self,
        path: &HostPath,
        tab_size: u32,
    ) -> KyoResult<Vec<lsp_types::TextEdit>> {
        let session = self.active_session().await?;
        let uri = self.host_path_to_env_uri(path)?;
        let params = serde_json::to_value(lsp_types::DocumentFormattingParams {
            text_document: TextDocumentIdentifier { uri },
            options: lsp_types::FormattingOptions {
                tab_size,
                insert_spaces: true,
                ..Default::default()
            },
            work_done_progress_params: Default::default(),
        })
        .map_err(|e| KyoError::Lsp {
            code: "LSP_ENCODE_FAILED",
            message: e.to_string(),
        })?;
        let val = session
            .request("textDocument/formatting", params, Duration::from_secs(6))
            .await?;
        if val.is_null() {
            return Ok(Vec::new());
        }
        serde_json::from_value(val).map_err(|e| KyoError::Lsp {
            code: "LSP_PARSE_FAILED",
            message: e.to_string(),
        })
    }

    async fn shutdown(&self) -> KyoResult<()> {
        let Some(session) = self.session.lock().await.take() else {
            return Ok(());
        };
        let _ = session
            .request("shutdown", Value::Null, Duration::from_secs(2))
            .await;
        let _ = session.notify("exit", Value::Null).await;
        session.session_cancel.cancel();
        let _ = session
            .supervisor
            .terminate_tree(Duration::from_millis(800))
            .await;
        Ok(())
    }
}

async fn handle_incoming_message(
    msg: Value,
    pending: &PendingMap,
    notify_tx: &flume::Sender<LspNotification>,
    translator: &dyn PathTranslator,
    write_tx: &mpsc::Sender<Value>,
) {
    let has_id = msg.get("id").is_some();
    let method = msg.get("method").and_then(Value::as_str);

    // Response to one of our requests.
    if has_id && method.is_none() {
        if let Some(id) = msg.get("id").and_then(Value::as_u64)
            && let Some(tx) = pending.lock().remove(&id)
        {
            if let Some(err) = msg.get("error") {
                let text = err
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("LSP error")
                    .to_owned();
                let _ = tx.send(Err(text));
            } else {
                let result = msg.get("result").cloned().unwrap_or(Value::Null);
                let _ = tx.send(Ok(result));
            }
        }
        return;
    }

    // Server-initiated request: reply cleanly with null result so server never stalls.
    if has_id && method.is_some() {
        if let Some(id) = msg.get("id").cloned() {
            let reply = json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": Value::Null,
            });
            let _ = write_tx.send(reply).await;
        }
        return;
    }

    if method == Some("textDocument/publishDiagnostics")
        && let Some(params_val) = msg.get("params")
        && let Ok(params) = serde_json::from_value::<PublishDiagnosticsParams>(params_val.clone())
        && let Ok(path) = env_uri_to_host_path(translator, &params.uri)
    {
        let items = params
            .diagnostics
            .into_iter()
            .map(|d| UiDiagnostic {
                path: path.clone(),
                range: d.range,
                severity: d.severity.unwrap_or(DiagnosticSeverity::ERROR),
                source: d.source,
                code: d.code.map(|c| match c {
                    NumberOrString::Number(n) => n.to_string(),
                    NumberOrString::String(s) => s,
                }),
                message: d.message,
                suppressed_by_logos: false,
            })
            .collect();
        let _ = notify_tx
            .send_async(LspNotification::Diagnostics { path, items })
            .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::path_translator::WslPathTranslator;

    #[test]
    fn translates_windows_uri_roundtrip_via_wsl_translator() {
        let tr = WslPathTranslator::new("KyoLinux");
        let host = url::Url::parse("file:///C:/Users/dev/Sources/App.swift").expect("url");
        let env_uri = host_uri_to_env_uri_string(&tr, &host).expect("env uri");
        assert_eq!(env_uri.as_str(), "file:///mnt/c/Users/dev/Sources/App.swift");

        let back = tr
            .env_uri_to_host_uri(&url::Url::parse(env_uri.as_str()).expect("parse"))
            .expect("host uri");
        assert_eq!(back.as_str(), "file:///C:/Users/dev/Sources/App.swift");
    }
}
