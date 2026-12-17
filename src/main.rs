use std::path::PathBuf;
use std::sync::Arc;

use clap::Parser;
use toriilib::auth::outbound::AuthRegistry;
use toriilib::config::{ExitOnStdioClose, LoadedConfig};
use toriilib::mcp::hub::Hub;
use toriilib::utils::logger::prepare_log;
use tracing::info;

#[derive(Debug, Parser)]
#[command(
    name = "torii-mcp",
    version,
    about = "Aggregated MCP proxy with OAuth on both sides"
)]
struct Cli {
    #[arg(long, value_name = "PATH")]
    config: Option<PathBuf>,
    #[arg(long)]
    check_config: bool,
    #[arg(long, value_name = "MODE", value_parser = parse_exit_on_stdio_close)]
    exit_on_stdio_close: Option<ExitOnStdioClose>,
}

fn parse_exit_on_stdio_close(value: &str) -> Result<ExitOnStdioClose, String> {
    value.parse()
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let _ = dotenvy::dotenv();
    let cli = Cli::parse();

    let mut bootstrapped: Option<PathBuf> = None;
    let mut loaded = match LoadedConfig::load(cli.config.as_deref()) {
        Ok(loaded) => loaded,
        Err(toriilib::config::ConfigError::Discovery(
            toriilib::utils::paths::ConfigDiscoveryError::NotFound { .. },
        )) if cli.config.is_none()
            && std::env::var_os(toriilib::utils::paths::CONFIG_ENV).is_none() =>
        {
            let (path, created) = toriilib::utils::paths::bootstrap_default_config()?;
            if created {
                eprintln!("created default config: {}", path.display());
                bootstrapped = Some(path.clone());
            }
            LoadedConfig::load(Some(path.as_path()))?
        }
        Err(error) => return Err(error.into()),
    };

    if let Some(mode) = cli.exit_on_stdio_close {
        loaded.config.server.exit_on_stdio_close = mode;
    }

    if cli.check_config {
        print!("{}", loaded.redacted_toml()?);
        return Ok(());
    }

    prepare_log();
    loaded.dirs.ensure()?;

    if let Some(path) = bootstrapped {
        info!(path = %path.display(), "created default config");
    }

    info!(
        path = %loaded.path.display(),
        name = %loaded.config.torii.name,
        upstreams = loaded.config.upstreams.len(),
        exit_on_stdio_close = %loaded.config.server.exit_on_stdio_close,
        "configuration loaded"
    );

    info!(
        stdio = loaded.config.server.stdio.enabled,
        http = loaded.config.server.http.enabled,
        unix = loaded.config.server.unix.enabled,
        tcp = loaded.config.server.tcp.enabled,
        "inbound transports"
    );

    let auth = AuthRegistry::new(loaded.dirs.clone());
    let hub = Arc::new(Hub::new(Arc::new(loaded.config), auth));
    hub.run().await
}
