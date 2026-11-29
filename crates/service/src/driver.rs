use std::{
    future::Future,
    sync::{mpsc, Arc},
    time::Duration,
};
use tokio::{
    runtime::{Builder, Handle, Runtime},
    sync::Semaphore,
};

/// UI-native callers wait on their own worker. The network executor keeps running even when
/// no FFI call is active; neither a registry handle nor a per-server lock is held here.
pub(crate) struct Driver {
    runtime: Option<Runtime>,
    pub handle: Handle,
    permits: Arc<Semaphore>,
}

impl Driver {
    pub fn new() -> Result<Self, String> {
        let runtime = Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("connector-network")
            .enable_all()
            .build()
            .map_err(|_| "networkWorkerUnavailable".to_owned())?;
        Ok(Self {
            handle: runtime.handle().clone(),
            runtime: Some(runtime),
            permits: Arc::new(Semaphore::new(32)),
        })
    }

    pub fn run<F, T>(&self, future: F) -> Result<T, i32>
    where
        F: Future<Output = T> + Send + 'static,
        T: Send + 'static,
    {
        if Handle::try_current().is_ok_and(|h| h.id() == self.handle.id()) {
            return Err(-6);
        }
        let permit = self.permits.clone().try_acquire_owned().map_err(|_| -6)?;
        let (send, receive) = mpsc::sync_channel(1);
        let task = self.handle.spawn(async move {
            let _permit = permit;
            let _ = send.send(future.await);
        });
        receive.recv_timeout(Duration::from_secs(65)).map_err(|_| {
            task.abort();
            -3
        })
    }
}

impl Drop for Driver {
    fn drop(&mut self) {
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}
