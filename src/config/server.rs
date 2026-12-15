use std::net::SocketAddr;
use std::path::PathBuf;
use std::str::FromStr;

use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::auth::InboundAuthConfig;

#[doc = "Lifecycle behavior when the downstream stdio peer closes."]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ExitOnStdioClose {
    #[doc = "Keep serving other transports and keep upstream connections open."]
    #[default]
    False,
    #[doc = "Shut the whole process down."]
    True,
    #[doc = "Shut down only when stdio is the sole enabled inbound transport."]
    Auto,
}

impl ExitOnStdioClose {
    #[doc = "Return the configuration spelling of the value."]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::False => "false",
            Self::True => "true",
            Self::Auto => "auto",
        }
    }

    #[doc = "Return whether the process should exit when stdio closes."]
    pub fn should_exit(self, stdio_is_only_transport: bool) -> bool {
        match self {
            Self::False => false,
            Self::True => true,
            Self::Auto => stdio_is_only_transport,
        }
    }
}

impl std::fmt::Display for ExitOnStdioClose {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl FromStr for ExitOnStdioClose {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.trim().to_ascii_lowercase().as_str() {
            "false" | "no" | "never" => Ok(Self::False),
            "true" | "yes" | "always" => Ok(Self::True),
            "auto" => Ok(Self::Auto),
            other => Err(format!(
                "invalid value `{other}`; expected false, true, or auto"
            )),
        }
    }
}

impl Serialize for ExitOnStdioClose {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match self {
            Self::True => serializer.serialize_bool(true),
            Self::False => serializer.serialize_bool(false),
            Self::Auto => serializer.serialize_str("auto"),
        }
    }
}

impl<'de> Deserialize<'de> for ExitOnStdioClose {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct ExitVisitor;

        impl Visitor<'_> for ExitVisitor {
            type Value = ExitOnStdioClose;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a boolean or one of auto, true, false")
            }

            fn visit_bool<E>(self, value: bool) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                Ok(if value {
                    ExitOnStdioClose::True
                } else {
                    ExitOnStdioClose::False
                })
            }

            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                value.parse().map_err(E::custom)
            }
        }

        deserializer.deserialize_any(ExitVisitor)
    }
}

#[doc = "Inbound server configuration."]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct ServerConfig {
    #[doc = "Grace period for listeners and sessions during shutdown."]
    pub shutdown_timeout_secs: u64,
    #[doc = "Lifecycle behavior when the downstream stdio peer closes."]
    pub exit_on_stdio_close: ExitOnStdioClose,
    #[doc = "Standard input and output listener."]
    pub stdio: StdioConfig,
    #[doc = "Streamable HTTP listener."]
    pub http: HttpConfig,
    #[doc = "Unix socket listener."]
    pub unix: UnixConfig,
    #[doc = "Raw TCP listener using newline-delimited JSON-RPC."]
    pub tcp: TcpConfig,
    #[doc = "Inbound authentication."]
    pub auth: InboundAuthConfig,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            shutdown_timeout_secs: 5,
            exit_on_stdio_close: ExitOnStdioClose::False,
            stdio: StdioConfig::default(),
            http: HttpConfig::default(),
            unix: UnixConfig::default(),
            tcp: TcpConfig::default(),
            auth: InboundAuthConfig::default(),
        }
    }
}

impl ServerConfig {
    #[doc = "Return whether more than one inbound transport is enabled."]
    pub fn enabled_transport_count(&self) -> usize {
        [
            self.stdio.enabled,
            self.http.enabled,
            self.unix.enabled,
            self.tcp.enabled,
        ]
        .into_iter()
        .filter(|enabled| *enabled)
        .count()
    }
}

#[doc = "Stdio listener configuration."]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct StdioConfig {
    #[doc = "Whether the stdio listener is started."]
    pub enabled: bool,
}

impl Default for StdioConfig {
    fn default() -> Self {
        Self { enabled: true }
    }
}

#[doc = "Streamable HTTP listener configuration."]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct HttpConfig {
    #[doc = "Whether the HTTP listener is started."]
    pub enabled: bool,
    #[doc = "Bind address for the HTTP listener."]
    pub bind: SocketAddr,
    #[doc = "Path that serves the MCP endpoint."]
    pub path: String,
    #[doc = "Host header values accepted by the endpoint."]
    pub allowed_hosts: Vec<String>,
    #[doc = "Origin header values accepted by the endpoint."]
    pub allowed_origins: Vec<String>,
    #[doc = "Return application/json instead of event streams where possible."]
    pub json_response: bool,
    #[doc = "Enable the legacy session identifier flow of streamable HTTP."]
    pub legacy_session_mode: bool,
    #[doc = "Keep-alive interval for server-sent event streams."]
    pub sse_keep_alive_secs: u64,
}

impl Default for HttpConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            bind: default_http_bind(),
            path: "/mcp".to_string(),
            allowed_hosts: default_allowed_hosts(),
            allowed_origins: Vec::new(),
            json_response: false,
            legacy_session_mode: false,
            sse_keep_alive_secs: 30,
        }
    }
}

fn default_http_bind() -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], 8080))
}

fn default_allowed_hosts() -> Vec<String> {
    vec!["localhost".to_string(), "127.0.0.1".to_string()]
}

#[doc = "Framing used on a Unix socket listener."]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum UnixMode {
    #[doc = "Newline-delimited JSON-RPC frames."]
    #[default]
    JsonRpc,
    #[doc = "Streamable HTTP over the Unix socket."]
    Http,
}

impl UnixMode {
    #[doc = "Return the configuration spelling of the mode."]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::JsonRpc => "jsonrpc",
            Self::Http => "http",
        }
    }
}

#[doc = "Unix socket listener configuration."]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct UnixConfig {
    #[doc = "Whether the Unix socket listener is started."]
    pub enabled: bool,
    #[doc = "Filesystem path of the socket."]
    pub path: PathBuf,
    #[doc = "Framing used on the socket."]
    pub mode: UnixMode,
}

impl Default for UnixConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            path: PathBuf::from("/tmp/torii-mcp.sock"),
            mode: UnixMode::JsonRpc,
        }
    }
}

#[doc = "Raw TCP listener configuration."]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct TcpConfig {
    #[doc = "Whether the TCP listener is started."]
    pub enabled: bool,
    #[doc = "Bind address for the TCP listener."]
    pub bind: SocketAddr,
}

impl Default for TcpConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            bind: SocketAddr::from(([127, 0, 0, 1], 8765)),
        }
    }
}
