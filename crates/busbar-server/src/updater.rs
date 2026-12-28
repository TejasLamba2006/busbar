//! What `version` and `update` print: an npm installation never replaces its own binary.

use std::io::Write;

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

pub fn print_version(out: &mut dyn Write) -> anyhow::Result<()> {
    writeln!(out, "busbar version {CURRENT_VERSION} ({}/{})", std::env::consts::OS, std::env::consts::ARCH)?;
    run_update(out)
}

pub fn run_update(out: &mut dyn Write) -> anyhow::Result<()> {
    writeln!(out, "{}", busbar_core::config::NPM_UPDATE_MESSAGE)?;
    Ok(())
}
