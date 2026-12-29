use std::time::Duration;

use tokio_util::sync::CancellationToken;

use crate::build::backend::ParsedCompilerDiagnostic;
use crate::device::manager::DeviceWatchEvent;
use crate::lsp::client::{LspStatus, UiDiagnostic};
use crate::lsp::registry::LspAvailability;
use crate::platform::environment::EnvCapabilities;
use crate::types::{BuildPhase, HostPath, LogEntry, ToastMessage};
use crate::vm::controller::VmLifecycleState;

pub const MAX_BATCH_ENTRIES: usize = 512;
pub const DEFAULT_BATCH_INTERVAL: Duration = Duration::from_millis(24);

/// Events pushed from Tokio background workers into the GPUI foreground thread
/// over an executor-agnostic `flume` channel.
#[derive(Debug, Clone)]
pub enum UiEvent {
    BuildLogBatch { entries: Vec<LogEntry>, dropped: u64 },
    SyslogBatch { entries: Vec<LogEntry>, dropped: u64 },
    VmLogBatch { entries: Vec<LogEntry>, dropped: u64 },
    BuildStateChanged(BuildPhase),
    DeviceEvent(DeviceWatchEvent),
    VmStateChanged(VmLifecycleState),
    EnvCapabilitiesUpdated(EnvCapabilities),
    CompilerDiagnostic(ParsedCompilerDiagnostic),
    LspStatusChanged(LspStatus),
    LspServerStatusChanged {
        server_id: &'static str,
        status: LspStatus,
    },
    LspDocumentServerChanged {
        path: HostPath,
        server_id: Option<&'static str>,
    },
    LspServersProbed(Vec<LspAvailability>),
    LspDiagnosticsUpdated {
        path: HostPath,
        diagnostics: Vec<UiDiagnostic>,
    },
    FileTreeChanged(Vec<HostPath>),
    Toast(ToastMessage),
}

/// Coalesces a high-frequency `LogEntry` stream on Tokio into batches flushed every
/// `interval` (default 24 ms) or when `MAX_BATCH_ENTRIES` (512) entries accumulate.
/// Drops oldest incoming entries beyond the bounded upstream channel without stalling producers.
pub async fn run_log_batcher<F>(
    rx: flume::Receiver<LogEntry>,
    ui_tx: flume::Sender<UiEvent>,
    interval: Duration,
    cancel: CancellationToken,
    wrap: F,
) where
    F: Fn(Vec<LogEntry>, u64) -> UiEvent + Send + 'static,
{
    let mut ticker = tokio::time::interval(interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut pending: Vec<LogEntry> = Vec::with_capacity(64);
    let mut dropped: u64 = 0;

    loop {
        tokio::select! {
            _ = cancel.cancelled() => {
                if !pending.is_empty() {
                    let _ = ui_tx.try_send(wrap(std::mem::take(&mut pending), dropped));
                }
                break;
            }
            _ = ticker.tick() => {
                let mut channel_closed = false;
                while pending.len() < MAX_BATCH_ENTRIES {
                    match rx.try_recv() {
                        Ok(item) => pending.push(item),
                        Err(flume::TryRecvError::Empty) => break,
                        Err(flume::TryRecvError::Disconnected) => {
                            channel_closed = true;
                            break;
                        }
                    }
                }
                if !pending.is_empty() {
                    let batch = std::mem::take(&mut pending);
                    match ui_tx.try_send(wrap(batch, dropped)) {
                        Ok(()) => {
                            dropped = 0;
                        }
                        Err(flume::TrySendError::Full(UiEvent::SyslogBatch { entries, .. }))
                        | Err(flume::TrySendError::Full(UiEvent::BuildLogBatch { entries, .. }))
                        | Err(flume::TrySendError::Full(UiEvent::VmLogBatch { entries, .. })) => {
                            dropped = dropped.saturating_add(entries.len() as u64);
                        }
                        Err(flume::TrySendError::Full(_)) => {}
                        Err(flume::TrySendError::Disconnected(_)) => break,
                    }
                }
                if channel_closed {
                    break;
                }
            }
        }
    }
}
