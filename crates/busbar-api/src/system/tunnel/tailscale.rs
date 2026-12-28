//! Tailscale probes the watchdog needs (Go `tailscale.go`).
//!
//! Kept beside the watchdog rather than in the dashboard handler so recovery can reach them
//! without the HTTP surface; both must agree or the dashboard shows one state while the
//! watchdog acts on another.

use std::time::Duration;

use serde::Deserialize;

use super::host::Host;

pub const ERR_NO_TAILSCALE: &str = "tailscale binary not found";
pub const ERR_FUNNEL_NOT_ENABLED: &str = "tailscale funnel is not enabled on this tailnet";

/// The subset of `tailscale status --json` these probes need.
#[derive(Deserialize)]
struct StatusJson {
    #[serde(rename = "BackendState", default)]
    backend_state: String,
}

/// Whether the daemon is running and logged in. A logged-out daemon reads as down on purpose:
/// a funnel cannot be established against it, and recovery would retry forever against a node
/// that needs a human.
pub async fn daemon_up(host: &dyn Host) -> bool {
    let Some(bin) = host.tailscale_bin() else {
        return false;
    };
    let args = ["status".to_owned(), "--json".to_owned()];
    let Ok(out) = host
        .tailscale_exec(&bin, &args, Duration::from_secs(5))
        .await
    else {
        return false;
    };
    serde_json::from_slice::<StatusJson>(&out).is_ok_and(|st| st.backend_state == "Running")
}

/// Whether the funnel is currently serving. `funnel status` exits 0 with an empty list when
/// nothing is served, so the output is read rather than the exit code trusted.
pub async fn funnel_up(host: &dyn Host) -> bool {
    let Some(bin) = host.tailscale_bin() else {
        return false;
    };
    let args = ["funnel".to_owned(), "status".to_owned()];
    host.tailscale_exec(&bin, &args, Duration::from_secs(10))
        .await
        .is_ok_and(|out| String::from_utf8_lossy(&out).to_lowercase().contains("https://"))
}

/// Establishes the funnel for `port`; `--bg` returns once it is up.
pub async fn start_funnel(host: &dyn Host, port: u16) -> Result<(), String> {
    let bin = host
        .tailscale_bin()
        .ok_or_else(|| ERR_NO_TAILSCALE.to_owned())?;
    let args = ["funnel".to_owned(), "--bg".to_owned(), port.to_string()];
    match host
        .tailscale_exec(&bin, &args, Duration::from_secs(25))
        .await
    {
        Err(failure) => {
            let output = failure.output.trim();
            Err(format!(
                "tailscale: {}",
                if output.is_empty() {
                    &failure.error
                } else {
                    output
                }
            ))
        }
        Ok(out) if String::from_utf8_lossy(&out).contains("Funnel is not enabled") => {
            Err(ERR_FUNNEL_NOT_ENABLED.to_owned())
        }
        Ok(_) => Ok(()),
    }
}
