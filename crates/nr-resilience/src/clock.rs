//! Injectable clock for deterministic time-dependent resilience logic.

use std::time::Instant;

/// Monotonic clock used by timers and state machines.
pub trait Clock: Send + Sync {
    /// Returns current monotonic instant.
    fn now(&self) -> Instant;
}

/// System monotonic clock.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
}
