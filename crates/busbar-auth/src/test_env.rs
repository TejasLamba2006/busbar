//! Serialises tests that touch process environment variables.

use tokio::sync::{Mutex, MutexGuard};

static LOCK: Mutex<()> = Mutex::const_new(());

/// Holds the env lock and restores the touched variables on drop.
pub(crate) struct EnvGuard {
    saved: Vec<(String, Option<String>)>,
    _lock: MutexGuard<'static, ()>,
}

impl EnvGuard {
    pub(crate) async fn set(vars: &[(&str, Option<&str>)]) -> Self {
        Self::apply(LOCK.lock().await, vars)
    }

    fn apply(lock: MutexGuard<'static, ()>, vars: &[(&str, Option<&str>)]) -> Self {
        let mut guard = Self {
            saved: Vec::new(),
            _lock: lock,
        };
        for (name, value) in vars {
            guard.assign(name, *value);
        }
        guard
    }

    /// Changes one more variable while the lock is held.
    pub(crate) fn assign(&mut self, name: &str, value: Option<&str>) {
        if !self.saved.iter().any(|(saved, _)| saved == name) {
            self.saved.push((name.to_owned(), std::env::var(name).ok()));
        }
        // SAFETY: every test that touches the environment holds LOCK, so no other test thread
        // reads or writes the environment while this runs.
        unsafe {
            match value {
                Some(value) => std::env::set_var(name, value),
                None => std::env::remove_var(name),
            }
        }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        for (name, value) in self.saved.drain(..).rev() {
            // SAFETY: see `assign`; the lock is still held until the fields drop.
            unsafe {
                match value {
                    Some(value) => std::env::set_var(&name, value),
                    None => std::env::remove_var(&name),
                }
            }
        }
    }
}
