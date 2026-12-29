use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Duration;

use lsp_types::{
    CompletionItem, Hover, Location, Position, TextDocumentContentChangeEvent, TextDocumentSyncKind,
    TextEdit,
};
use tokio_util::sync::CancellationToken;

use crate::editor::logos::LogosSourceMap;
use crate::editor::syntax::LanguageId;
use crate::lsp::builtin;
use crate::lsp::client::{LspClient, LspNotification, LspStatus, StdioLspClient};
use crate::lsp::compile_db::{self, CompileDbResolution};
use crate::lsp::diagnostics::DiagnosticStore;
use crate::lsp::registry::{
    LspAvailability, LspServerKind, probe_all_servers, select_server_for_compile_db,
    select_server_for_language,
};
use crate::platform::environment::BuildEnvironment;
use crate::runtime::coalescer::UiEvent;
use crate::types::HostPath;

const RESTART_BACKOFF_SECS: [u64; 3] = [1, 3, 8];

#[derive(Debug, Clone)]
pub struct OpenDocSnapshot {
    pub language: LanguageId,
    pub language_id: String,
    pub version: i32,
    pub text: String,
    pub logos_map: Option<LogosSourceMap>,
}

pub enum LspCmd {
    DidOpen {
        path: HostPath,
        language: LanguageId,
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
    Format {
        path: HostPath,
        tab_size: u32,
        reply: flume::Sender<Vec<TextEdit>>,
    },
    ReloadConfig {
        enabled: bool,
        overrides: BTreeMap<String, String>,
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

struct ServerSlot {
    client: Arc<StdioLspClient>,
    status: LspStatus,
    restarts: u32,
    restart_deadline: Option<tokio::time::Instant>,
}

struct ServerNotif {
    kind: LspServerKind,
    notif: LspNotification,
}

pub struct LspCoordinatorConfig {
    pub workspace_root: HostPath,
    pub env: Arc<dyn BuildEnvironment>,
    pub legacy_sourcekit_binary: Option<String>,
    pub theos_path: Option<String>,
    pub enabled: bool,
    pub overrides: BTreeMap<String, String>,
    pub ui_tx: flume::Sender<UiEvent>,
    pub cancel: CancellationToken,
}

/// Spawns the workspace-scoped multi-language LSP coordinator on the caller's Tokio runtime.
/// Starts servers lazily on first opened file for each language, supports crash auto-restart
/// with exponential backoff (`1s`, `3s`, `8s`, max 3 attempts), replays `didOpen`, and filters
/// Logos directive parser errors via `LogosSourceMap`.
pub fn spawn_lsp_coordinator(cfg: LspCoordinatorConfig) -> LspCoordinatorHandle {
    let (cmd_tx, cmd_rx) = flume::bounded::<LspCmd>(256);
    let handle = LspCoordinatorHandle {
        cmd_tx,
        cancel: cfg.cancel.clone(),
    };

    tokio::spawn(run_coordinator(cfg, cmd_rx));

    handle
}

async fn run_coordinator(cfg: LspCoordinatorConfig, cmd_rx: flume::Receiver<LspCmd>) {
    let LspCoordinatorConfig {
        workspace_root,
        env,
        legacy_sourcekit_binary,
        theos_path,
        mut enabled,
        mut overrides,
        ui_tx,
        cancel,
    } = cfg;
    let (notif_tx, notif_rx) = flume::bounded::<ServerNotif>(512);
    let mut compile_db_dir = resolve_compile_db_dir(&workspace_root, theos_path.as_deref(), env.is_wsl()).await;
    let mut available: Vec<LspAvailability> =
        probe_all_servers(env.as_ref(), &overrides, legacy_sourcekit_binary.as_deref(), cancel.clone())
            .await;
    let _ = ui_tx
        .send_async(UiEvent::LspServersProbed(available.clone()))
        .await;

    let mut servers: HashMap<LspServerKind, ServerSlot> = HashMap::new();
    let mut open_docs: HashMap<HostPath, OpenDocSnapshot> = HashMap::new();
    let mut doc_server: HashMap<HostPath, LspServerKind> = HashMap::new();
    let mut store = DiagnosticStore::new();

    let mut tick = tokio::time::interval(Duration::from_millis(250));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            _ = cancel.cancelled() => {
                shutdown_all(&mut servers, &ui_tx).await;
                break;
            }
            _ = tick.tick() => {
                let now = tokio::time::Instant::now();
                let due: Vec<LspServerKind> = servers
                    .iter()
                    .filter(|(_, s)| s.restart_deadline.is_some_and(|d| now >= d))
                    .map(|(k, _)| *k)
                    .collect();
                for kind in due {
                    if let Some(slot) = servers.get_mut(&kind) {
                        slot.restart_deadline = None;
                        let _ = slot.client.shutdown().await;
                        let (srv_tx, srv_rx) = flume::bounded::<LspNotification>(128);
                        forward_notifications(kind, srv_rx, notif_tx.clone());
                        match slot.client.start(&workspace_root, srv_tx, cancel.clone()).await {
                            Ok(()) => {
                                slot.status = LspStatus::Ready;
                                let _ = ui_tx.send_async(UiEvent::LspServerStatusChanged {
                                    server_id: kind.spec().id,
                                    status: LspStatus::Ready,
                                }).await;
                                let _ = ui_tx.send_async(UiEvent::LspStatusChanged(LspStatus::Ready)).await;
                                for (path, snap) in &open_docs {
                                    if doc_server.get(path) == Some(&kind) {
                                        let _ = slot.client.did_open(
                                            path,
                                            &snap.language_id,
                                            snap.version,
                                            snap.text.clone(),
                                        ).await;
                                    }
                                }
                            }
                            Err(err) => {
                                tracing::warn!(%err, server = kind.spec().id, "LSP restart failed");
                                slot.status = LspStatus::Crashed {
                                    restarts: slot.restarts,
                                    last_error: Some("restart failed"),
                                };
                                let _ = ui_tx.send_async(UiEvent::LspServerStatusChanged {
                                    server_id: kind.spec().id,
                                    status: slot.status,
                                }).await;
                                if (slot.restarts as usize) < RESTART_BACKOFF_SECS.len() {
                                    let delay = RESTART_BACKOFF_SECS[slot.restarts as usize];
                                    slot.restarts += 1;
                                    slot.restart_deadline = Some(tokio::time::Instant::now() + Duration::from_secs(delay));
                                }
                            }
                        }
                    }
                }
            }
            Ok(msg) = notif_rx.recv_async() => {
                match msg.notif {
                    LspNotification::StatusChanged(new_status) => {
                        if let Some(slot) = servers.get_mut(&msg.kind) {
                            if let LspStatus::Crashed { last_error, .. } = new_status {
                                slot.status = LspStatus::Crashed {
                                    restarts: slot.restarts,
                                    last_error,
                                };
                                if (slot.restarts as usize) < RESTART_BACKOFF_SECS.len() {
                                    let delay = RESTART_BACKOFF_SECS[slot.restarts as usize];
                                    slot.restarts += 1;
                                    slot.restart_deadline = Some(tokio::time::Instant::now() + Duration::from_secs(delay));
                                }
                                let _ = ui_tx.send_async(UiEvent::LspServerStatusChanged {
                                    server_id: msg.kind.spec().id,
                                    status: slot.status,
                                }).await;
                            } else {
                                slot.status = new_status;
                                let _ = ui_tx.send_async(UiEvent::LspServerStatusChanged {
                                    server_id: msg.kind.spec().id,
                                    status: new_status,
                                }).await;
                                let _ = ui_tx.send_async(UiEvent::LspStatusChanged(new_status)).await;
                            }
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
                    LspCmd::DidOpen { path, language, language_id, version, text, logos_map } => {
                        if let Some(ref map) = logos_map {
                            store.update_logos_map(path.clone(), map.clone());
                        }
                        open_docs.insert(
                            path.clone(),
                            OpenDocSnapshot {
                                language,
                                language_id: language_id.clone(),
                                version,
                                text: text.clone(),
                                logos_map,
                            },
                        );
                        if !enabled {
                            continue;
                        }
                        let Some((kind, binary)) =
                            pick_server(language, &available, compile_db_dir.as_ref())
                        else {
                            // Fall back to the zero-dependency built-in LSP engine.
                            let _ = ui_tx.send_async(UiEvent::LspDocumentServerChanged {
                                path: path.clone(),
                                server_id: Some(builtin::BUILTIN_SERVER_ID),
                            }).await;
                            let _ = ui_tx.send_async(UiEvent::LspServerStatusChanged {
                                server_id: builtin::BUILTIN_SERVER_ID,
                                status: LspStatus::Ready,
                            }).await;
                            let _ = ui_tx.send_async(UiEvent::LspStatusChanged(LspStatus::Ready)).await;
                            let items = builtin::diagnose(&path, language, &text);
                            let filtered = store.publish(path.clone(), items);
                            let _ = ui_tx
                                .send_async(UiEvent::LspDiagnosticsUpdated {
                                    path,
                                    diagnostics: filtered,
                                })
                                .await;
                            continue;
                        };
                        doc_server.insert(path.clone(), kind);
                        let _ = ui_tx.send_async(UiEvent::LspDocumentServerChanged {
                            path: path.clone(),
                            server_id: Some(kind.spec().id),
                        }).await;
                        let start_ctx = ServerStartCtx {
                            env: &env,
                            workspace_root: &workspace_root,
                            compile_db_dir: compile_db_dir.as_ref(),
                            notif_tx: &notif_tx,
                            ui_tx: &ui_tx,
                            cancel: &cancel,
                        };
                        let slot = ensure_server_started(kind, binary, &mut servers, &start_ctx).await;
                        if let Some(slot) = slot && slot.status == LspStatus::Ready {
                            let _ = slot.client.did_open(&path, &language_id, version, text).await;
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
                        if let Some(kind) = doc_server.get(&path)
                            && let Some(slot) = servers.get(kind)
                            && slot.status == LspStatus::Ready
                        {
                            let changes = if slot.client.sync_kind() == TextDocumentSyncKind::INCREMENTAL && !incremental.is_empty() {
                                incremental
                            } else {
                                vec![TextDocumentContentChangeEvent {
                                    range: None,
                                    range_length: None,
                                    text: full_text,
                                }]
                            };
                            let _ = slot.client.did_change(&path, version, changes).await;
                        } else if enabled && let Some(snap) = open_docs.get(&path) {
                            let items = builtin::diagnose(&path, snap.language, &snap.text);
                            let filtered = store.publish(path.clone(), items);
                            let _ = ui_tx
                                .send_async(UiEvent::LspDiagnosticsUpdated {
                                    path,
                                    diagnostics: filtered,
                                })
                                .await;
                        }
                    }
                    LspCmd::DidSave { path } => {
                        if let Some(kind) = doc_server.get(&path)
                            && let Some(slot) = servers.get(kind)
                            && slot.status == LspStatus::Ready
                        {
                            let _ = slot.client.did_save(&path).await;
                        }
                    }
                    LspCmd::DidClose { path } => {
                        open_docs.remove(&path);
                        store.remove_file(&path);
                        if let Some(kind) = doc_server.remove(&path)
                            && let Some(slot) = servers.get(&kind)
                            && slot.status == LspStatus::Ready
                        {
                            let _ = slot.client.did_close(&path).await;
                        }
                        let _ = ui_tx
                            .send_async(UiEvent::LspDocumentServerChanged {
                                path: path.clone(),
                                server_id: None,
                            })
                            .await;
                        let _ = ui_tx
                            .send_async(UiEvent::LspDiagnosticsUpdated {
                                path,
                                diagnostics: Vec::new(),
                            })
                            .await;
                    }
                    LspCmd::Completion { path, position, reply } => {
                        let client = doc_server
                            .get(&path)
                            .and_then(|k| servers.get(k))
                            .filter(|s| s.status == LspStatus::Ready)
                            .map(|s| Arc::clone(&s.client));
                        if let Some(c) = client {
                            tokio::spawn(async move {
                                let items = c.completion(&path, position).await.unwrap_or_default();
                                let _ = reply.send_async(items).await;
                            });
                        } else if enabled && let Some(snap) = open_docs.get(&path) {
                            let items = builtin::complete(snap.language, &snap.text, position);
                            let _ = reply.send_async(items).await;
                        } else {
                            let _ = reply.send_async(Vec::new()).await;
                        }
                    }
                    LspCmd::Hover { path, position, reply } => {
                        let client = doc_server
                            .get(&path)
                            .and_then(|k| servers.get(k))
                            .filter(|s| s.status == LspStatus::Ready)
                            .map(|s| Arc::clone(&s.client));
                        if let Some(c) = client {
                            tokio::spawn(async move {
                                let hover = c.hover(&path, position).await.ok().flatten();
                                let _ = reply.send_async(hover).await;
                            });
                        } else if enabled && let Some(snap) = open_docs.get(&path) {
                            let hover = builtin::hover(snap.language, &snap.text, position);
                            let _ = reply.send_async(hover).await;
                        } else {
                            let _ = reply.send_async(None).await;
                        }
                    }
                    LspCmd::GotoDefinition { path, position, reply } => {
                        let client = doc_server
                            .get(&path)
                            .and_then(|k| servers.get(k))
                            .filter(|s| s.status == LspStatus::Ready)
                            .map(|s| Arc::clone(&s.client));
                        if let Some(c) = client {
                            tokio::spawn(async move {
                                let locs = c.goto_definition(&path, position).await.unwrap_or_default();
                                let _ = reply.send_async(locs).await;
                            });
                        } else if enabled && let Some(snap) = open_docs.get(&path) {
                            let locs = builtin::goto_definition(&path, &snap.text, position);
                            let _ = reply.send_async(locs).await;
                        } else {
                            let _ = reply.send_async(Vec::new()).await;
                        }
                    }
                    LspCmd::Format { path, tab_size, reply } => {
                        let client = doc_server
                            .get(&path)
                            .and_then(|k| servers.get(k))
                            .filter(|s| s.status == LspStatus::Ready)
                            .map(|s| Arc::clone(&s.client));
                        if let Some(c) = client {
                            tokio::spawn(async move {
                                let edits = c.format(&path, tab_size).await.unwrap_or_default();
                                let _ = reply.send_async(edits).await;
                            });
                        } else if enabled && let Some(snap) = open_docs.get(&path) {
                            let edits = builtin::format(snap.language, &snap.text);
                            let _ = reply.send_async(edits).await;
                        } else {
                            let _ = reply.send_async(Vec::new()).await;
                        }
                    }
                    LspCmd::ReloadConfig { enabled: next_en, overrides: next_ov } => {
                        enabled = next_en;
                        overrides = next_ov;
                        shutdown_all(&mut servers, &ui_tx).await;
                        doc_server.clear();
                        compile_db_dir =
                            resolve_compile_db_dir(&workspace_root, theos_path.as_deref(), env.is_wsl()).await;
                        available = probe_all_servers(
                            env.as_ref(),
                            &overrides,
                            legacy_sourcekit_binary.as_deref(),
                            cancel.clone(),
                        ).await;
                        let _ = ui_tx.send_async(UiEvent::LspServersProbed(available.clone())).await;
                        if enabled {
                            for (path, snap) in &open_docs {
                                if let Some((kind, binary)) =
                                    pick_server(snap.language, &available, compile_db_dir.as_ref())
                                {
                                    doc_server.insert(path.clone(), kind);
                                    let _ = ui_tx.send_async(UiEvent::LspDocumentServerChanged {
                                        path: path.clone(),
                                        server_id: Some(kind.spec().id),
                                    }).await;
                                    let start_ctx = ServerStartCtx {
                                        env: &env,
                                        workspace_root: &workspace_root,
                                        compile_db_dir: compile_db_dir.as_ref(),
                                        notif_tx: &notif_tx,
                                        ui_tx: &ui_tx,
                                        cancel: &cancel,
                                    };
                                    let slot = ensure_server_started(kind, binary, &mut servers, &start_ctx).await;
                                    if let Some(slot) = slot && slot.status == LspStatus::Ready {
                                        let _ = slot.client.did_open(
                                            path,
                                            &snap.language_id,
                                            snap.version,
                                            snap.text.clone(),
                                        ).await;
                                    }
                                } else {
                                    let _ = ui_tx.send_async(UiEvent::LspDocumentServerChanged {
                                        path: path.clone(),
                                        server_id: Some(builtin::BUILTIN_SERVER_ID),
                                    }).await;
                                }
                            }
                        }
                    }
                    LspCmd::Shutdown => {
                        shutdown_all(&mut servers, &ui_tx).await;
                        break;
                    }
                }
            }
            else => break,
        }
    }
}

fn forward_notifications(
    kind: LspServerKind,
    rx: flume::Receiver<LspNotification>,
    tx: flume::Sender<ServerNotif>,
) {
    tokio::spawn(async move {
        while let Ok(notif) = rx.recv_async().await {
            if tx.send_async(ServerNotif { kind, notif }).await.is_err() {
                break;
            }
        }
    });
}

fn pick_server(
    lang: LanguageId,
    available: &[LspAvailability],
    compile_db_dir: Option<&HostPath>,
) -> Option<(LspServerKind, String)> {
    if compile_db_dir.is_some() {
        select_server_for_compile_db(lang, available)
    } else {
        select_server_for_language(lang, available)
    }
}

async fn resolve_compile_db_dir(
    workspace_root: &HostPath,
    theos_path: Option<&str>,
    is_wsl: bool,
) -> Option<HostPath> {
    if is_wsl {
        return None;
    }
    let root = workspace_root.clone();
    let theos = theos_path.map(str::to_owned);
    let resolution = tokio::task::spawn_blocking(move || {
        compile_db::prepare_compile_db(&root, theos.as_deref())
    })
    .await
    .ok()
    .flatten()?;
    match &resolution {
        CompileDbResolution::Synthesized {
            dir,
            sdk_path,
            target,
            entry_count,
        } => {
            tracing::info!(
                db_dir = %dir.to_lossy_string(),
                sdk = %sdk_path.to_lossy_string(),
                %target,
                entries = entry_count,
                "synthesized compile_commands.json for iOS C-family LSP"
            );
        }
        CompileDbResolution::Existing { dir } => {
            tracing::info!(
                db_dir = %dir.to_lossy_string(),
                "using existing workspace compile_commands.json"
            );
        }
        CompileDbResolution::UserClangdConfig => {
            tracing::info!("detected workspace .clangd; leaving clangd flags untouched");
        }
    }
    resolution.clangd_dir().cloned()
}

struct ServerStartCtx<'a> {
    env: &'a Arc<dyn BuildEnvironment>,
    workspace_root: &'a HostPath,
    compile_db_dir: Option<&'a HostPath>,
    notif_tx: &'a flume::Sender<ServerNotif>,
    ui_tx: &'a flume::Sender<UiEvent>,
    cancel: &'a CancellationToken,
}

async fn ensure_server_started<'a>(
    kind: LspServerKind,
    binary: String,
    servers: &'a mut HashMap<LspServerKind, ServerSlot>,
    ctx: &ServerStartCtx<'_>,
) -> Option<&'a mut ServerSlot> {
    if let std::collections::hash_map::Entry::Vacant(entry) = servers.entry(kind) {
        let mut args: Vec<String> = kind
            .args_for_binary(&binary)
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        if kind == LspServerKind::Clangd
            && let Some(db_dir) = ctx.compile_db_dir
        {
            args.push(format!("--compile-commands-dir={}", db_dir.to_lossy_string()));
        }
        let client = Arc::new(StdioLspClient::new_with_spec(
            Arc::clone(ctx.env),
            kind.spec().id,
            binary,
            args,
        ));
        let (srv_tx, srv_rx) = flume::bounded::<LspNotification>(256);
        forward_notifications(kind, srv_rx, ctx.notif_tx.clone());
        let status = match client
            .start(ctx.workspace_root, srv_tx, ctx.cancel.clone())
            .await
        {
            Ok(()) => LspStatus::Ready,
            Err(err) => {
                tracing::info!(%err, server = kind.spec().id, "LSP server did not start");
                match err {
                    crate::error::KyoError::Lsp {
                        code: "LSP_UNAVAILABLE",
                        ..
                    } => LspStatus::Unavailable,
                    _ => LspStatus::Crashed {
                        restarts: 0,
                        last_error: Some("startup failed"),
                    },
                }
            }
        };
        let _ = ctx
            .ui_tx
            .send_async(UiEvent::LspServerStatusChanged {
                server_id: kind.spec().id,
                status,
            })
            .await;
        let _ = ctx.ui_tx.send_async(UiEvent::LspStatusChanged(status)).await;
        entry.insert(ServerSlot {
            client,
            status,
            restarts: 0,
            restart_deadline: None,
        });
    }
    servers.get_mut(&kind)
}

async fn shutdown_all(
    servers: &mut HashMap<LspServerKind, ServerSlot>,
    ui_tx: &flume::Sender<UiEvent>,
) {
    for (kind, slot) in servers.drain() {
        let _ = slot.client.shutdown().await;
        let _ = ui_tx.try_send(UiEvent::LspServerStatusChanged {
            server_id: kind.spec().id,
            status: LspStatus::Stopped,
        });
    }
    let _ = ui_tx.try_send(UiEvent::LspStatusChanged(LspStatus::Stopped));
}
