use std::future::Future;
use std::time::Duration;

use gpui::{App, Global, Task};
use tokio::runtime::{Builder, Handle, Runtime};
use tokio::task::JoinHandle;

/// Owns the dedicated multi-threaded Tokio runtime isolated from GPUI's foreground executor.
/// Never call Tokio-bound async primitives directly inside GPUI `cx.spawn`; spawn them here
/// and stream results back via executor-agnostic `flume` channels.
pub struct GlobalTokio {
    runtime: Option<Runtime>,
    handle: Handle,
}

impl Global for GlobalTokio {}

impl GlobalTokio {
    pub fn init(cx: &mut App) {
        let worker_count = std::thread::available_parallelism()
            .map_or(2, |n| n.get())
            .clamp(2, 4);
        let runtime = Builder::new_multi_thread()
            .worker_threads(worker_count)
            .thread_name("kyo-tokio")
            .enable_all()
            .build()
            .expect("failed to build Tokio runtime");
        let handle = runtime.handle().clone();
        cx.set_global(Self {
            runtime: Some(runtime),
            handle,
        });
    }

    pub fn handle(cx: &App) -> Handle {
        cx.global::<Self>().handle.clone()
    }

    /// Spawns a future on the Tokio runtime and ties its lifetime to the returned GPUI `Task`.
    /// Dropping the `Task` aborts the underlying Tokio task.
    pub fn spawn<F, R>(cx: &App, fut: F) -> Task<Result<R, tokio::task::JoinError>>
    where
        F: Future<Output = R> + Send + 'static,
        R: Send + 'static,
    {
        let join: JoinHandle<R> = cx.global::<Self>().handle.spawn(fut);
        let abort_handle = join.abort_handle();
        cx.background_executor().spawn(async move {
            let _guard = AbortOnDrop(abort_handle);
            join.await
        })
    }

    pub fn spawn_detached<F>(cx: &App, fut: F) -> JoinHandle<F::Output>
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        cx.global::<Self>().handle.spawn(fut)
    }

    pub fn shutdown(&mut self) {
        if let Some(rt) = self.runtime.take() {
            rt.shutdown_timeout(Duration::from_secs(3));
        }
    }
}

struct AbortOnDrop(tokio::task::AbortHandle);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}
