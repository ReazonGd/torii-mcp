#[doc = "Catalog construction for aggregated MCP surface."]
pub mod catalog;
#[doc = "Upstream connection establishment."]
pub mod connect;
#[doc = "Proxy-layer error types."]
pub mod error;
#[doc = "Downstream MCP server handler."]
pub mod handler;
#[doc = "Listener and session hub."]
pub mod hub;
#[doc = "Meta-tool definitions and dispatch helpers."]
pub mod meta;
#[doc = "Tool and prompt naming helpers."]
pub mod names;
#[doc = "Per-downstream-session state."]
pub mod session;
#[doc = "Live upstream connection wrapper."]
pub mod upstream;
