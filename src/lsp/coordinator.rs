use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use lsp_types::{
    CompletionItem, Hover, Location, Position, TextDocumentContentChangeEvent, TextDocumentSyncKind,
};
use tokio_util::sync::CancellationToken;

use crate::editor::logos::LogosSourceMap;
use crate::lsp::client::{LspClient, LspNotification, LspStatus, SourceKitLspClient};
use crate::lsp::diagnostics::DiagnosticStore;
use crate::platform::environment::BuildEnvironment;
use crate::runtime::coalescer::UiEvent;
use crate::types::HostPath;

const RESTART_BACKOFF_SECS: [u64; 3] = [1, 3, 8];

#[derive(Debug, Clone)]
pub struct OpenDocSnapshot {
    pub language_id: String,
    pub version: i32,
    pub text: String,
    pub logos_map: Option<LogosSourceMap>,
}

pub enum LspCmd {
    DidOpen {
        path: HostPath,
        language_id: String,
        version: i32,
        text: String,
        logos_map: Option<LogosSourceMap>,
    },
    DidChange {
        path: HostPath,
        version: i32,
        incremental: Vec<TextDocumentContentChangeEvent>,
        full_text: String,
        logos_map: Option<LogosSourceMap>,
    },
    DidSave {
        path: HostPath,
    },
    DidClose {
        path: HostPath,
    },
    Completion {
        path: HostPath,
        position: Position,
        reply: flume::Sender<Vec<CompletionItem>>,
    },
    Hover {
        path: HostPath,
        position: Position,
        reply: flume::Sender<Option<Hover>>,
    },
    GotoDefinition {
        path: HostPath,
        position: Position,
        reply: flume::Sender<Vec<Location>>,
    },
    Shutdown,
}

#[derive(Clone)]
pub struct LspCoordinatorHandle {
    pub cmd_tx: flume::Sender<LspCmd>,
    pub cancel: CancellationToken,
}

impl LspCoordinatorHandle {
    pub fn send(&self, cmd: LspCmd) {
        let _ = self.cmd_tx.try_send(cmd);
    }

    pub fn shutdown(&self) {
        let _ = self.cmd_tx.try_send(LspCmd::Shutdown);
        self.cancel.cancel();
    }
}

/// Spawns the workspace-scoped LSP coordinator on the caller's Tokio runtime.
/// Handles auto-restart with exponential backoff (`1s`, `3s`, `8s`, max 3 attempts),
/// replays `didOpen` for active tabs after restart, and filters diagnostics via `LogosSourceMap`.
pub fn spawn_lsp_coordinator(
    workspace_root: HostPath,
    env: Arc<dyn BuildEnvironment>,
    lsp_binary: Option<String>,
    ui_tx: flume::Sender<UiEvent>,
    cancel: CancellationToken,
) -> LspCoordinatorHandle {
    let (cmd_tx, cmd_rx) = flume::bounded::<LspCmd>(256);
    let handle = LspCoordinatorHandle {
        cmd_tx,
        cancel: cancel.clone(),
    };

    tokio::spawn(run_coordinator(
        workspace_root,
        env,
        lsp_binary,
        cmd_rx,
        ui_tx,
        cancel,
    ));

    handle
}

async fn run_coordinator(
    workspace_root: HostPath,
    env: Arc<dyn BuildEnvironment>,
    lsp_binary: Option<String>,
    cmd_rx: flume::Receiver<LspCmd>,
    ui_tx: flume::Sender<UiEvent>,
    cancel: CancellationToken,
) {
    let client = Arc::new(SourceKitLspClient::new(Arc::clone(&env), lsp_binary));
    let (notify_tx, notify_rx) = flume::bounded::<LspNotification>(256);
    let mut open_docs: HashMap<HostPath, OpenDocSnapshot> = HashMap::new();
    let mut store = DiagnosticStore::new();
    let mut restarts: u32 = 0;

    let mut status = match client
        .start(&workspace_root, notify_tx.clone(), cancel.clone())
        .await
    {
        Ok(()) => LspStatus::Ready,
        Err(err) => {
            tracing::info!(%err, "sourcekit-lsp did not start");
            let unavailable = matches!(
                err,
                crate::error::KyoError::Lsp {
                    code: "LSP_UNAVAILABLE",
                    ..
                }
            );
            let st = if unavailable {
                LspStatus::Unavailable
            } else {
                LspStatus::Crashed {
                    restarts: 0,
                    last_error: Some("startup failed"),
                }
            };
            if !unavailable {
                let _ = ui_tx.send_async(UiEvent::LspStatusChanged(st)).await;
            }
            st
        }
    };

    let mut restart_deadline: Option<tokio::time::Instant> = None;

    loop {
        tokio::select! {
            _ = cancel.cancelled() => {
                let _ = client.shutdown().await;
                let _ = ui_tx.try_send(UiEvent::LspStatusChanged(LspStatus::Stopped));
                break;
            }
            _ = async {
                match restart_deadline {
                    Some(deadline) => tokio::time::sleep_until(deadline).await,
                    None => std::future::pending::<()>().await,
                }
            } => {
                restart_deadline = None;
                let _ = client.shutdown().await;
                match client.start(&workspace_root, notify_tx.clone(), cancel.clone()).await {
                    Ok(()) => {
                        status = LspStatus::Ready;
                        for (path, snap) in &open_docs {
                            let _ = client
                                .did_open(path, &snap.language_id, snap.version, snap.text.clone())
                                .await;
                        }
                    }
                    Err(err) => {
                        tracing::warn!(%err, restarts, "sourcekit-lsp restart attempt failed");
                        status = LspStatus::Crashed {
                            restarts,
                            last_error: Some("restart failed"),
                        };
                        let _ = ui_tx.send_async(UiEvent::LspStatusChanged(status)).await;
                        if (restarts as usize) < RESTART_BACKOFF_SECS.len() {
                            let delay = RESTART_BACKOFF_SECS[restarts as usize];
                            restarts += 1;
                            restart_deadline = Some(tokio::time::Instant::now() + Duration::from_secs(delay));
                        }
                    }
                }
            }
            Ok(notif) = notify_rx.recv_async() => {
                match notif {
                    LspNotification::StatusChanged(new_status) => {
                        if let LspStatus::Crashed { last_error, .. } = new_status {
                            status = LspStatus::Crashed { restarts, last_error };
                            let _ = ui_tx.send_async(UiEvent::LspStatusChanged(status)).await;
                            if (restarts as usize) < RESTART_BACKOFF_SECS.len() {
                                let delay = RESTART_BACKOFF_SECS[restarts as usize];
                                restarts += 1;
                                restart_deadline = Some(tokio::time::Instant::now() + Duration::from_secs(delay));
                            }
                        } else {
                            status = new_status;
                            let _ = ui_tx.send_async(UiEvent::LspStatusChanged(status)).await;
                        }
                    }
                    LspNotification::Diagnostics { path, items } => {
                        let filtered = store.publish(path.clone(), items);
                        let _ = ui_tx
                            .send_async(UiEvent::LspDiagnosticsUpdated {
                                path,
                                diagnostics: filtered,
                            })
                            .await;
                    }
                }
            }
            Ok(cmd) = cmd_rx.recv_async() => {
                match cmd {
                    LspCmd::DidOpen { path, language_id, version, text, logos_map } => {
                        if let Some(ref map) = logos_map {
                            store.update_logos_map(path.clone(), map.clone());
                        }
                        open_docs.insert(
                            path.clone(),
                            OpenDocSnapshot {
                                language_id: language_id.clone(),
                                version,
                                text: text.clone(),
                                logos_map,
                            },
                        );
                        if status == LspStatus::Ready {
                            let _ = client.did_open(&path, &language_id, version, text).await;
                        }
                    }
                    LspCmd::DidChange { path, version, incremental, full_text, logos_map } => {
                        if let Some(ref map) = logos_map {
                            store.update_logos_map(path.clone(), map.clone());
                        }
                        if let Some(snap) = open_docs.get_mut(&path) {
                            snap.version = version;
                            snap.text = full_text.clone();
                            snap.logos_map = logos_map;
                        }
                        if status == LspStatus::Ready {
                            let changes = if client.sync_kind() == TextDocumentSyncKind::INCREMENTAL && !incremental.is_empty() {
                                incremental
                            } else {
                                vec![TextDocumentContentChangeEvent {
                                    range: None,
                                    range_length: None,
                                    text: full_text,
                                }]
                            };
                            let _ = client.did_change(&path, version, changes).await;
                        }
                    }
                    LspCmd::DidSave { path } => {
                        if status == LspStatus::Ready {
                            let _ = client.did_save(&path).await;
                        }
                    }
                    LspCmd::DidClose { path } => {
                        open_docs.remove(&path);
                        store.remove_file(&path);
                        if status == LspStatus::Ready {
                            let _ = client.did_close(&path).await;
                        }
                        let _ = ui_tx
                            .send_async(UiEvent::LspDiagnosticsUpdated {
                                path,
                                diagnostics: Vec::new(),
                            })
                            .await;
                    }
                    LspCmd::Completion { path, position, reply } => {
                        if status == LspStatus::Ready {
                            let c = Arc::clone(&client);
                            tokio::spawn(async move {
                                let items = c.completion(&path, position).await.unwrap_or_default();
                                let _ = reply.send_async(items).await;
                            });
                        } else {
                            let _ = reply.send_async(Vec::new()).await;
                        }
                    }
                    LspCmd::Hover { path, position, reply } => {
                        if status == LspStatus::Ready {
                            let c = Arc::clone(&client);
                            tokio::spawn(async move {
                                let hover = c.hover(&path, position).await.ok().flatten();
                                let _ = reply.send_async(hover).await;
                            });
                        } else {
                            let _ = reply.send_async(None).await;
                        }
                    }
                    LspCmd::GotoDefinition { path, position, reply } => {
                        if status == LspStatus::Ready {
                            let c = Arc::clone(&client);
                            tokio::spawn(async move {
                                let locs = c.goto_definition(&path, position).await.unwrap_or_default();
                                let _ = reply.send_async(locs).await;
                            });
                        } else {
                            let _ = reply.send_async(Vec::new()).await;
                        }
                    }
                    LspCmd::Shutdown => {
                        let _ = client.shutdown().await;
                        let _ = ui_tx.try_send(UiEvent::LspStatusChanged(LspStatus::Stopped));
                        break;
                    }
                }
            }
            else => break,
        }
    }
}
