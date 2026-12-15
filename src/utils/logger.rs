use std::io::{IsTerminal, stderr};

use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};

#[doc = "Install a stderr tracing subscriber so stdout stays reserved for MCP stdio traffic."]
pub fn prepare_log() {
    let ansi = std::env::var_os("NO_COLOR").is_none() && stderr().is_terminal();

    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));

    tracing_subscriber::registry()
        .with(
            tracing_subscriber::fmt::layer()
                .with_ansi(ansi)
                .with_writer(stderr),
        )
        .with(filter)
        .init();
}
