use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::auth::{OutboundAuthKind, OutboundOAuthConfig};
use super::server::UnixMode;

#[doc = "Wire transport used to reach an upstream MCP server."]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum UpstreamTransport {
    #[doc = "Child process communicating over standard input and output."]
    Stdio,
    #[doc = "Streamable HTTP endpoint."]
    Http,
    #[doc = "Unix socket using JSON-RPC or HTTP framing."]
    Unix,
    #[doc = "Raw TCP socket using newline-delimited JSON-RPC."]
    Tcp,
    #[doc = "In-process transport supplied by the embedding application."]
    InMemory,
}

impl UpstreamTransport {
    #[doc = "Return the configuration spelling of the transport."]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stdio => "stdio",
            Self::Http => "http",
            Self::Unix => "unix",
            Self::Tcp => "tcp",
            Self::InMemory => "in-memory",
        }
    }
}

#[doc = "Capability families an upstream may contribute to the aggregate catalog."]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ExposeKind {
    #[doc = "Tools."]
    Tools,
    #[doc = "Resources and resource templates."]
    Resources,
    #[doc = "Prompts."]
    Prompts,
}

#[doc = "Restart policy for an upstream connection after a transport failure."]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum RestartPolicy {
    #[doc = "Never restart automatically."]
    Never,
    #[doc = "Restart after unexpected failures."]
    #[default]
    OnFailure,
    #[doc = "Always restart, including after a clean exit."]
    Always,
}

#[doc = "When an upstream connection is established."]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum StartupMode {
    #[doc = "Connect as soon as a downstream session is created."]
    Eager,
    #[doc = "Connect when the catalog is first requested."]
    #[default]
    Lazy,
}

#[doc = "Behavior when an exposed name exceeds the protocol limit."]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolNamePolicy {
    #[doc = "Reject the name and surface a configuration error."]
    #[default]
    Error,
    #[doc = "Truncate the name and append a stable hash suffix."]
    Truncate,
}

#[doc = "Behavior when two upstreams expose the same name."]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum CollisionPolicy {
    #[doc = "Fail catalog construction."]
    #[default]
    Error,
    #[doc = "Keep the first upstream that contributed the name."]
    FirstWins,
    #[doc = "Drop every colliding entry."]
    Skip,
}

#[doc = "Configuration for one upstream MCP server."]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct UpstreamConfig {
    #[doc = "Whether the upstream participates in the aggregate catalog."]
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    #[doc = "Wire transport used to reach the upstream."]
    pub transport: UpstreamTransport,
    #[doc = "Executable launched for the stdio transport."]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[doc = "Arguments passed to the stdio child process."]
    #[serde(default)]
    pub args: Vec<String>,
    #[doc = "Environment variables passed to the stdio child process."]
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[doc = "Whether the stdio child process inherits the Torii environment."]
    #[serde(default)]
    pub inherit_env: bool,
    #[doc = "Working directory for the stdio child process."]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<PathBuf>,
    #[doc = "Streamable HTTP endpoint URL."]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[doc = "Static headers sent with every HTTP request."]
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[doc = "Outbound authentication mode."]
    #[serde(default)]
    pub auth: OutboundAuthKind,
    #[doc = "Static token used when the outbound authentication mode is bearer."]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bearer_token: Option<String>,
    #[doc = "Accept HTTP servers that do not issue a session identifier."]
    #[serde(default = "default_true")]
    pub allow_stateless: bool,
    #[doc = "OAuth client details for the outbound authorization code flow."]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth: Option<OutboundOAuthConfig>,
    #[doc = "Unix socket path."]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
    #[doc = "Framing used on the Unix socket."]
    #[serde(default)]
    pub mode: UnixMode,
    #[doc = "TCP address of the upstream server."]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<SocketAddr>,
    #[doc = "Prefix applied to tools and prompts."]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_prefix: Option<String>,
    #[doc = "Capability families contributed by the upstream."]
    #[serde(default = "default_expose")]
    pub expose: Vec<ExposeKind>,
    #[doc = "Restart policy for the upstream connection."]
    #[serde(default)]
    pub restart: RestartPolicy,
    #[doc = "When the upstream connection is established."]
    #[serde(default)]
    pub startup: StartupMode,
    #[doc = "Per-request timeout in seconds."]
    #[serde(default = "default_request_timeout_secs")]
    pub request_timeout_secs: u64,
    #[doc = "Connection and initialization timeout in seconds."]
    #[serde(default = "default_startup_timeout_secs")]
    pub startup_timeout_secs: u64,
    #[doc = "Maximum concurrent requests sent to the upstream."]
    #[serde(default = "default_max_concurrent_requests")]
    pub max_concurrent_requests: usize,
    #[doc = "Behavior when an exposed name exceeds the protocol limit."]
    #[serde(default)]
    pub tool_name_too_long: ToolNamePolicy,
    #[doc = "Behavior when two upstreams expose the same name."]
    #[serde(default)]
    pub on_collision: CollisionPolicy,
}

impl Default for UpstreamConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            transport: UpstreamTransport::Stdio,
            command: None,
            args: Vec::new(),
            env: BTreeMap::new(),
            inherit_env: false,
            cwd: None,
            url: None,
            headers: BTreeMap::new(),
            auth: OutboundAuthKind::None,
            bearer_token: None,
            allow_stateless: true,
            oauth: None,
            path: None,
            mode: UnixMode::JsonRpc,
            address: None,
            tool_prefix: None,
            expose: default_expose(),
            restart: RestartPolicy::OnFailure,
            startup: StartupMode::Lazy,
            request_timeout_secs: 60,
            startup_timeout_secs: 30,
            max_concurrent_requests: 16,
            tool_name_too_long: ToolNamePolicy::Error,
            on_collision: CollisionPolicy::Error,
        }
    }
}

fn default_expose() -> Vec<ExposeKind> {
    vec![
        ExposeKind::Tools,
        ExposeKind::Resources,
        ExposeKind::Prompts,
    ]
}

fn default_enabled() -> bool {
    true
}

fn default_true() -> bool {
    true
}

fn default_request_timeout_secs() -> u64 {
    60
}

fn default_startup_timeout_secs() -> u64 {
    30
}

fn default_max_concurrent_requests() -> usize {
    16
}

impl UpstreamConfig {
    #[doc = "Return whether the upstream contributes the requested capability family."]
    pub fn exposes(&self, kind: ExposeKind) -> bool {
        self.expose.contains(&kind)
    }

    #[doc = "Return the effective tool prefix for the given upstream identifier."]
    pub fn effective_prefix<'a>(&'a self, upstream_id: &'a str) -> &'a str {
        self.tool_prefix.as_deref().unwrap_or(upstream_id)
    }
}
