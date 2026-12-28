use chrono::{DateTime, Utc};
use parking_lot::{Condvar, Mutex};
use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

/// Deletes rows past the retention window.
pub trait RetentionStore: Send + Sync {
    fn delete_older_than(&self, cutoff: DateTime<Utc>) -> Result<i64, String>;
}

struct Inner {
    store: Arc<dyn RetentionStore>,
    retention: chrono::Duration,
    interval: Duration,
    stop: Mutex<bool>,
    wake: Condvar,
}

/// Prunes the audit table on a timer. Retention is the operator's data-lifecycle
/// call: zero keeps everything and no sweeper exists.
pub struct Sweeper {
    inner: Arc<Inner>,
    done: Mutex<Option<mpsc::Receiver<()>>>,
}

impl Sweeper {
    /// `None` when retention is not positive.
    pub fn new(store: Arc<dyn RetentionStore>, retention: Duration) -> Option<Self> {
        if retention.is_zero() {
            return None;
        }
        Some(Self {
            inner: Arc::new(Inner {
                store,
                retention: chrono::Duration::from_std(retention).ok()?,
                interval: Duration::from_secs(3600),
                stop: Mutex::new(false),
                wake: Condvar::new(),
            }),
            done: Mutex::new(None),
        })
    }

    /// Sweep now and then hourly until [`Sweeper::stop`].
    pub fn start(&self) {
        let inner = self.inner.clone();
        let (tx, rx) = mpsc::channel();
        *self.done.lock() = Some(rx);
        std::thread::spawn(move || {
            loop {
                sweep(&inner);
                let mut stop = inner.stop.lock();
                if !*stop {
                    inner.wake.wait_for(&mut stop, inner.interval);
                }
                if *stop {
                    break;
                }
            }
            let _ = tx.send(());
        });
    }

    pub fn stop(&self, deadline: Duration) {
        *self.inner.stop.lock() = true;
        self.inner.wake.notify_all();
        if let Some(rx) = self.done.lock().take() {
            let _ = rx.recv_timeout(deadline);
        }
    }

    /// One pass: delete everything older than the retention window.
    pub fn sweep(&self) {
        sweep(&self.inner);
    }
}

fn sweep(inner: &Inner) {
    match inner.store.delete_older_than(Utc::now() - inner.retention) {
        Err(err) => tracing::warn!(%err, "audit retention sweep failed"),
        Ok(n) if n > 0 => tracing::info!(deleted = n, "audit retention sweep"),
        Ok(_) => {}
    }
}
