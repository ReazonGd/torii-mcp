#[doc = "OAuth client flows and inbound token validation."]
pub mod auth;
#[doc = "Configuration loading, validation, and value expansion."]
pub mod config;
#[doc = "MCP proxy implementation."]
pub mod mcp;
#[doc = "HTTP routes for the dashboard, API, and OAuth callbacks."]
pub mod routes;
#[doc = "Shared utilities."]
pub mod utils;

use std::sync::Arc;

#[doc = "Shared application state passed to HTTP handlers."]
#[derive(Clone)]
pub struct AppState {
    #[doc = "Loaded configuration and its resolved directories."]
    pub loaded: Arc<config::LoadedConfig>,
}
