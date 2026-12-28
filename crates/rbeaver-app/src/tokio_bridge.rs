//! Dedicated multi-threaded Tokio runtime bridge for RBeaver.
//!
//! GPUI runs on the main UI thread with its own executor, whereas database drivers
//! (`tokio-postgres`, `mysql_async`) and `russh` require a Tokio runtime.
//! All network, SSH, DB, and disk I/O MUST be dispatched through [`TokioBridge`].

use std::future::Future;
use std::sync::OnceLock;

use tokio::runtime::{Builder, Handle, Runtime};
use tokio::sync::oneshot;

static TOKIO_RUNTIME: OnceLock<Runtime> = OnceLock::new();

pub struct TokioBridge;

impl TokioBridge {
    /// Initializes the global multi-threaded Tokio runtime if not already started.
    pub fn init() -> &'static Runtime {
        TOKIO_RUNTIME.get_or_init(|| {
            Builder::new_multi_thread()
                .thread_name("rbeaver-tokio-worker")
                .enable_all()
                .build()
                .expect("failed to initialize RBeaver Tokio runtime")
        })
    }

    /// Returns a [`Handle`] to the background Tokio runtime.
    #[allow(dead_code)]
    pub fn handle() -> Handle {
        Self::init().handle().clone()
    }

    /// Spawns a future onto the background Tokio runtime and returns a receiver
    /// that can be awaited inside a GPUI async task without blocking the UI thread.
    pub fn spawn<F, T>(future: F) -> oneshot::Receiver<T>
    where
        F: Future<Output = T> + Send + 'static,
        T: Send + 'static,
    {
        let (tx, rx) = oneshot::channel();
        Self::init().spawn(async move {
            let result = future.await;
            let _ = tx.send(result);
        });
        rx
    }

    /// Runs a blocking closure (such as SQLite disk I/O or OS Keyring access)
    /// on Tokio's blocking thread pool and returns a oneshot receiver.
    pub fn spawn_blocking<F, T>(f: F) -> oneshot::Receiver<T>
    where
        F: FnOnce() -> T + Send + 'static,
        T: Send + 'static,
    {
        let (tx, rx) = oneshot::channel();
        Self::init().spawn_blocking(move || {
            let result = f();
            let _ = tx.send(result);
        });
        rx
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bridge_executes_async_work_off_thread() {
        let rx = TokioBridge::spawn(async { 21 + 21 });
        let value = TokioBridge::init()
            .block_on(rx)
            .expect("oneshot channel should resolve");
        assert_eq!(value, 42);
    }
}
