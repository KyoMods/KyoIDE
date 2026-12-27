use std::time::Duration;

use notify_debouncer_mini::{DebouncedEventKind, new_debouncer};
use tokio_util::sync::CancellationToken;

use crate::error::{KyoError, KyoResult};
use crate::runtime::coalescer::UiEvent;
use crate::types::HostPath;

/// Watches a project root recursively with a 150ms debounce and emits
/// `UiEvent::FileTreeChanged` over `flume` without blocking the UI thread.
pub fn spawn_file_watcher(
    root: HostPath,
    ui_tx: flume::Sender<UiEvent>,
    cancel: CancellationToken,
) -> KyoResult<()> {
    let (tx, rx) = std::sync::mpsc::channel();
    let mut debouncer = new_debouncer(Duration::from_millis(150), tx).map_err(|e| {
        KyoError::Platform {
            code: "WATCH_INIT_FAILED",
            message: e.to_string(),
        }
    })?;

    debouncer
        .watcher()
        .watch(
            root.as_path(),
            notify::RecursiveMode::Recursive,
        )
        .map_err(|e| KyoError::Platform {
            code: "WATCH_ATTACH_FAILED",
            message: format!("{}: {e}", root.to_lossy_string()),
        })?;

    std::thread::Builder::new()
        .name("kyo-fs-watch".to_owned())
        .spawn(move || {
            let _keep_alive = debouncer;
            loop {
                if cancel.is_cancelled() {
                    break;
                }
                match rx.recv_timeout(Duration::from_millis(250)) {
                    Ok(Ok(events)) => {
                        let paths: Vec<HostPath> = events
                            .into_iter()
                            .filter(|e| matches!(e.kind, DebouncedEventKind::Any))
                            .map(|e| HostPath(e.path))
                            .collect();
                        if !paths.is_empty() && ui_tx.try_send(UiEvent::FileTreeChanged(paths)).is_err() {
                            break;
                        }
                    }
                    Ok(Err(err)) => {
                        tracing::debug!(%err, "file watcher error");
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        })
        .map_err(|e| KyoError::Platform {
            code: "WATCH_THREAD_FAILED",
            message: e.to_string(),
        })?;

    Ok(())
}
