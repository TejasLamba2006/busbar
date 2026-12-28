//! Exposing the gateway through a Cloudflare tunnel (Go `internal/tunnel`): quick and named
//! tunnels, the state and PID files, health probing, the supervising watchdog and the
//! Tailscale funnel probes it needs.

mod cloudflare;
mod cloudflared;
mod handlers;
mod health;
mod host;
mod manager;
mod net;
mod pid;
mod process;
mod state;
mod status;
mod tailscale;
mod watchdog;

#[cfg(test)]
mod cloudflared_extract_tests;
#[cfg(test)]
mod pagination_tests;
#[cfg(all(test, unix))] // the fake cloudflared is a shell script
mod quick_fallback_tests;
#[cfg(all(test, unix))] // the fake cloudflared is a shell script
mod route_tests;
#[cfg(test)]
mod state_atomic_tests;
#[cfg(test)]
mod test_support;
#[cfg(all(test, unix))] // the fake cloudflared is a shell script
mod tunnel_tests;

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, LazyLock},
};

use parking_lot::Mutex;

pub use cloudflare::{Cloudflare, CloudflareOptions};
pub use health::local_port_alive;
pub use host::{ExecFailure, Host, SystemHost};
pub use manager::{EnableResult, Error, Options, Service, ServiceConfig};
pub use net::Dns;
pub use process::{SpawnEnv, SpawnOptions, SpawnResult, extract_quick_tunnel_url};
pub use state::{MODE_AUTO, MODE_NAMED, MODE_QUICK, Paths, State, load_state};
pub use status::TunnelStatus;
pub use watchdog::{Credentials, Funnel, Gate, PortProbe, Probe, Watchdog};

pub(super) use handlers::{disable_tunnel, enable_tunnel, repair_origin, tunnel_json};

/// One service per data dir. A gateway has exactly one, so in production this is a singleton;
/// keying on the directory keeps tests that use isolated data dirs from sharing a connector.
static SERVICES: LazyLock<Mutex<HashMap<PathBuf, Arc<Service>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// The tunnel service of the gateway running on `config`.
pub fn service_for(config: &busbar_core::config::Config) -> Arc<Service> {
    SERVICES
        .lock()
        .entry(config.data_dir.clone())
        .or_insert_with(|| Service::new(ServiceConfig::new(config.data_dir.clone(), config.port)))
        .clone()
}

/// Replaces the service of its data dir, for tests that stand in a fake host.
#[cfg(test)]
pub(crate) fn install(service: Arc<Service>) {
    SERVICES
        .lock()
        .insert(service.paths().data_dir().to_owned(), service);
}
