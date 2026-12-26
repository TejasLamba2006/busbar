//! Async fetch pacing with FIFO slot reservation and additive jitter.

use crate::clock::{Clock, SystemClock};
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use thiserror::Error;
use tokio::time::sleep;

/// Cancellation while waiting for a reserved slot.
#[derive(Debug, Error)]
#[error("fetchgate acquire cancelled")]
pub struct AcquireCancelled;

/// Serializes reservations; reservations remain consumed even if caller cancels.
pub struct Gate {
    next: Mutex<Instant>,
    gap: Duration,
    jitter: Duration,
    clock: Arc<dyn Clock>,
}
impl Gate {
    /// Creates gate with system monotonic clock.
    pub fn new(min_gap: Duration, max_jitter: Duration) -> Self {
        Self::with_clock(min_gap, max_jitter, Arc::new(SystemClock))
    }
    /// Creates gate with injectable clock.
    pub fn with_clock(min_gap: Duration, max_jitter: Duration, clock: Arc<dyn Clock>) -> Self {
        let now = clock.now();
        Self {
            next: Mutex::new(now),
            gap: min_gap,
            jitter: max_jitter,
            clock,
        }
    }
    fn reserve_at(&self) -> (Instant, Instant) {
        let mut next = self.next.lock().unwrap_or_else(|error| error.into_inner());
        let now = self.clock.now();
        let start = (*next).max(now);
        let extra = if self.jitter.is_zero() {
            Duration::ZERO
        } else {
            let cap = self.jitter.as_nanos().min(u64::MAX as u128) as u64;
            Duration::from_nanos(rand::random_range(0..=cap))
        };
        *next = start + self.gap + extra;
        (start, now)
    }
    /// Acquires next slot; cancellation does not roll back its reservation.
    pub async fn acquire(
        &self,
        shutdown: Option<&mut tokio::sync::watch::Receiver<bool>>,
    ) -> Result<(), AcquireCancelled> {
        let (start, now) = self.reserve_at();
        let wait = start.saturating_duration_since(now);
        if wait.is_zero() {
            return Ok(());
        }
        match shutdown {
            Some(receiver) => tokio::select! {
                _ = sleep(wait) => Ok(()),
                _ = receiver.changed() => Err(AcquireCancelled),
            },
            None => {
                sleep(wait).await;
                Ok(())
            }
        }
    }
    /// Reserves next slot and returns promised start and reservation time.
    pub fn reserve(&self) -> (Instant, Instant) {
        self.reserve_at()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    struct FakeClock {
        origin: Instant,
        seconds: AtomicU64,
    }
    impl Clock for FakeClock {
        fn now(&self) -> Instant {
            self.origin + Duration::from_secs(self.seconds.load(Ordering::SeqCst))
        }
    }
    #[test]
    fn idle_and_floor_reservations_are_correct() {
        let clock = Arc::new(FakeClock {
            origin: Instant::now(),
            seconds: AtomicU64::new(0),
        });
        let gate = Gate::with_clock(Duration::from_millis(40), Duration::ZERO, clock.clone());
        let first = gate.reserve();
        let second = gate.reserve();
        assert!(first.0 <= first.1);
        assert_eq!(second.0.duration_since(first.0), Duration::from_millis(40));
        clock.seconds.store(1, Ordering::SeqCst);
        let third = gate.reserve();
        assert!(third.0 <= third.1);
    }
    #[tokio::test]
    async fn concurrent_acquire_cancels_after_consuming_slot() {
        let gate = Arc::new(Gate::new(Duration::from_millis(100), Duration::ZERO));
        assert!(gate.acquire(None).await.is_ok());
        let (tx, rx) = tokio::sync::watch::channel(false);
        let waiter = gate.clone();
        let task = tokio::spawn(async move {
            let mut rx = rx;
            waiter.acquire(Some(&mut rx)).await
        });
        tokio::time::sleep(Duration::from_millis(10)).await;
        tx.send(true).unwrap();
        assert!(task.await.unwrap().is_err());
        let (start, now) = gate.reserve();
        assert!(start.duration_since(now) >= Duration::from_millis(100));
    }
}
