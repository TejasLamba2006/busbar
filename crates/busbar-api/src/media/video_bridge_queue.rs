use std::{
    future::Future,
    sync::{Arc, Mutex},
};
use tokio::sync::Semaphore;

/// Bounded extraction queue: `concurrency` run at once, at most `max_pending`
/// wait and the waiting bytes stay under `max_bytes`; anything past a bound is
/// refused immediately instead of piling up.
pub(crate) struct VideoExtractionQueue {
    slots: Arc<Semaphore>,
    #[cfg(test)]
    concurrency: usize,
    state: Mutex<(usize, usize)>,
    max_pending: usize,
    max_bytes: usize,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct CapacityExceeded;

/// Removes a waiter from the pending list when dropped, so a caller that is
/// cancelled while waiting never leaks capacity.
struct Waiter<'a> {
    queue: &'a VideoExtractionQueue,
    bytes: usize,
    armed: bool,
}
impl Waiter<'_> {
    fn leave(&mut self) {
        if std::mem::take(&mut self.armed) {
            let mut state = self.queue.lock();
            state.0 -= 1;
            state.1 -= self.bytes;
        }
    }
}
impl Drop for Waiter<'_> {
    fn drop(&mut self) {
        self.leave();
    }
}

impl VideoExtractionQueue {
    pub(crate) fn new(concurrency: usize, max_pending: usize, max_bytes: usize) -> Self {
        let concurrency = concurrency.max(1);
        Self {
            slots: Arc::new(Semaphore::new(concurrency)),
            #[cfg(test)]
            concurrency,
            state: Mutex::new((0, 0)),
            max_pending,
            max_bytes,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, (usize, usize)> {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    #[cfg(test)]
    pub(crate) fn pending_count(&self) -> usize {
        self.lock().0
    }

    #[cfg(test)]
    pub(crate) fn active_count(&self) -> usize {
        self.concurrency - self.slots.available_permits()
    }

    pub(crate) async fn run<T, F>(&self, bytes: usize, task: F) -> Result<T, CapacityExceeded>
    where
        F: Future<Output = T>,
    {
        {
            let mut state = self.lock();
            if state.0 >= self.max_pending || state.1.saturating_add(bytes) > self.max_bytes {
                return Err(CapacityExceeded);
            }
            state.0 += 1;
            state.1 += bytes;
        }
        let mut waiter = Waiter {
            queue: self,
            bytes,
            armed: true,
        };
        // The semaphore is never closed, so acquire cannot fail.
        let permit = self.slots.acquire().await.map_err(|_| CapacityExceeded)?;
        waiter.leave();
        let result = task.await;
        drop(permit);
        Ok(result)
    }
}
