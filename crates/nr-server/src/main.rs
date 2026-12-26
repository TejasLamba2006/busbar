mod go_json_log;

use tracing_subscriber::prelude::*;

use go_json_log::GoJsonFormat;

fn main() {
    // SAFETY: first statement of `main`: no runtime and no other thread exist yet.
    unsafe { nr_core::config::sync_env_from_dotenv() };
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime")
        .block_on(run());
}

async fn run() {
    let console_log = nr_api::system::install_console_log();
    let registry = tracing_subscriber::registry()
        .with(nr_api::system::level_filter())
        .with(console_log.layer());
    if std::env::var("LOG_FORMAT").is_ok_and(|format| format.to_lowercase() == "json") {
        registry
            .with(
                tracing_subscriber::fmt::layer()
                    .event_format(GoJsonFormat)
                    .with_ansi(false)
                    .with_writer(|| nr_core::log::LogOutput),
            )
            .init();
    } else {
        registry
            .with(tracing_subscriber::fmt::layer().with_writer(|| nr_core::log::LogOutput))
            .init();
    }
    let code = nr_server::cli::run(std::env::args().collect()).await;
    std::process::exit(code);
}
