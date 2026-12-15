use std::borrow::Cow;

use rmcp::ErrorData as McpError;
use rmcp::model::ErrorCode;
use rmcp::service::ServiceError;

#[doc = "Result type used by the MCP proxy layer."]
pub type Result<T> = std::result::Result<T, ProxyError>;

#[doc = "Errors produced while routing or proxying MCP requests."]
#[derive(Debug)]
pub enum ProxyError {
    #[doc = "The requested exposed tool name is not present in the catalog."]
    UnknownTool { name: String },
    #[doc = "The requested upstream identifier is not configured."]
    UnknownUpstream { name: String },
    #[doc = "The upstream configuration is invalid for the requested operation."]
    InvalidConfig { upstream: String, message: String },
    #[doc = "An exposed name exceeds the MCP name limit."]
    NameTooLong { name: String, max: usize },
    #[doc = "Two upstreams expose the same name and the collision policy is strict."]
    NameCollision {
        name: String,
        existing: String,
        incoming: String,
    },
    #[doc = "The upstream is not available."]
    UpstreamUnavailable { upstream: String, message: String },
    #[doc = "The upstream request failed at the MCP service layer."]
    Upstream {
        upstream: String,
        source: ServiceError,
    },
    #[doc = "The operation exceeded its configured timeout."]
    Timeout {
        operation: String,
        timeout_secs: u64,
    },
    #[doc = "The operation was cancelled by the downstream peer."]
    Cancelled,
    #[doc = "The transport is not supported in the current phase."]
    UnsupportedTransport { transport: String, message: String },
    #[doc = "An I/O operation failed."]
    Io(std::io::Error),
    #[doc = "An internal invariant was violated."]
    Internal(String),
}

impl std::fmt::Display for ProxyError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownTool { name } => write!(formatter, "unknown tool `{name}`"),
            Self::UnknownUpstream { name } => write!(formatter, "unknown upstream `{name}`"),
            Self::InvalidConfig { upstream, message } => {
                write!(
                    formatter,
                    "invalid upstream `{upstream}` configuration: {message}"
                )
            }
            Self::NameTooLong { name, max } => {
                write!(formatter, "exposed name `{name}` exceeds {max} characters")
            }
            Self::NameCollision {
                name,
                existing,
                incoming,
            } => write!(
                formatter,
                "name collision for `{name}` between `{existing}` and `{incoming}`"
            ),
            Self::UpstreamUnavailable { upstream, message } => {
                write!(formatter, "upstream `{upstream}` is unavailable: {message}")
            }
            Self::Upstream { upstream, source } => {
                write!(formatter, "upstream `{upstream}` request failed: {source}")
            }
            Self::Timeout {
                operation,
                timeout_secs,
            } => write!(formatter, "{operation} timed out after {timeout_secs}s"),
            Self::Cancelled => formatter.write_str("request cancelled"),
            Self::UnsupportedTransport { transport, message } => {
                write!(
                    formatter,
                    "transport `{transport}` is not supported: {message}"
                )
            }
            Self::Io(error) => error.fmt(formatter),
            Self::Internal(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for ProxyError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Upstream { source, .. } => Some(source),
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<std::io::Error> for ProxyError {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value)
    }
}

impl ProxyError {
    #[doc = "Convert the error into an MCP protocol error."]
    pub fn into_mcp(self) -> McpError {
        match self {
            Self::UnknownTool { name } => {
                McpError::invalid_params(format!("unknown tool `{name}`"), None)
            }
            Self::Cancelled => {
                McpError::new(ErrorCode(-32800), Cow::Borrowed("request cancelled"), None)
            }
            Self::Upstream { source, .. } => service_error(source),
            other => McpError::internal_error(other.to_string(), None),
        }
    }
}

#[doc = "Convert an rmcp service error into an MCP protocol error."]
pub fn service_error(error: ServiceError) -> McpError {
    match error {
        ServiceError::McpError(error) => error,
        ServiceError::Timeout { timeout } => {
            McpError::internal_error(format!("request timed out after {:?}", timeout), None)
        }
        ServiceError::Cancelled { reason } => McpError::new(
            ErrorCode(-32800),
            reason.unwrap_or_else(|| "request cancelled".to_string()),
            None,
        ),
        ServiceError::TransportClosed => {
            McpError::internal_error("upstream transport closed".to_string(), None)
        }
        ServiceError::TransportSend(error) => {
            McpError::internal_error(format!("upstream transport send failed: {error}"), None)
        }
        other => McpError::internal_error(other.to_string(), None),
    }
}
