#[cfg(target_env = "musl")]
mod allocator;
mod go_json_log;

// Linked for the memcpy it defines.
#[cfg(all(target_env = "musl", target_arch = "x86_64"))]
use busbar_mem as _;
use tracing_subscriber::prelude::*;

use go_json_log::GoJsonFormat;

fn main() {
    #[cfg(target_env = "musl")]
    allocator::keep_memory_low();
    // SAFETY: start of `main`: no runtime and no other thread exist yet.
    unsafe { busbar_core::config::sync_env_from_dotenv() };
    // SAFETY: as above.
    if let Err(error) = unsafe { busbar_executor::egress::ensure_ca_roots() } {
        eprintln!("{error}");
        std::process::exit(1);
    }
    let mut runtime = tokio::runtime::Builder::new_multi_thread();
    #[cfg(target_env = "musl")]
    runtime
        .on_thread_park(allocator::trim_if_asked)
        .thread_keep_alive(allocator::BLOCKING_THREAD_LIFE);
    runtime
        .enable_all()
        .build()
        .expect("tokio runtime")
        .block_on(run());
}

async fn run() {
    #[cfg(target_env = "musl")]
    tokio::spawn(allocator::trim_after_load());
    let console_log = busbar_api::system::install_console_log();
    let registry = tracing_subscriber::registry()
        .with(busbar_api::system::level_filter())
        .with(console_log.layer());
    if std::env::var("LOG_FORMAT").is_ok_and(|format| format.to_lowercase() == "json") {
        registry
            .with(
                tracing_subscriber::fmt::layer()
                    .event_format(GoJsonFormat)
                    .with_ansi(false)
                    .with_writer(|| busbar_core::log::LogOutput),
            )
            .init();
    } else {
        registry
            .with(tracing_subscriber::fmt::layer().with_writer(|| busbar_core::log::LogOutput))
            .init();
    }
    let code = busbar_server::cli::run(std::env::args().collect()).await;
    std::process::exit(code);
}
