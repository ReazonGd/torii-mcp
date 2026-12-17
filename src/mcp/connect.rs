use std::time::Duration;

use http::{HeaderName, HeaderValue};
use rmcp::model::InitializeRequestParams;
use rmcp::service::{ClientInitializeError, RoleClient, RunningService, ServiceExt};
use rmcp::transport::StreamableHttpClientTransport;
#[cfg(unix)]
use rmcp::transport::UnixSocketHttpClient;
use rmcp::transport::async_rw::AsyncRwTransport;
use rmcp::transport::auth::AuthError;
use rmcp::transport::child_process::TokioChildProcess;
use rmcp::transport::streamable_http_client::{
    StreamableHttpClientTransportConfig, StreamableHttpError,
};
use tokio::net::TcpStream;
#[cfg(unix)]
use tokio::net::UnixStream;
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

use crate::auth::outbound::AuthRegistry;
#[cfg(unix)]
use crate::config::UnixMode;
use crate::config::{OutboundAuthKind, UpstreamConfig, UpstreamTransport};

use super::error::{ProxyError, Result};
use super::upstream::{UpstreamClientHandler, UpstreamConnection, client_info};

#[doc = "Connect to an upstream MCP server and return a live connection wrapper."]
pub async fn connect_upstream(
    id: &str,
    config: &UpstreamConfig,
    downstream: Option<&InitializeRequestParams>,
    server_name: &str,
    ct: CancellationToken,
) -> Result<UpstreamConnection<UpstreamClientHandler>> {
    let info = client_info(downstream, server_name);
    let handler = UpstreamClientHandler::new(info);
    let running = connect_running_with_service(id, config, ct, None, handler).await?;
    Ok(UpstreamConnection::new(id.to_string(), running, config))
}

#[doc = "Connect to an upstream MCP server, optionally using the OAuth registry."]
pub async fn connect_running_with_service<H>(
    id: &str,
    config: &UpstreamConfig,
    ct: CancellationToken,
    auth: Option<&AuthRegistry>,
    service: H,
) -> Result<RunningService<RoleClient, H>>
where
    H: rmcp::service::Service<RoleClient> + Send + Sync + 'static,
{
    let startup = Duration::from_secs(config.startup_timeout_secs.max(1));

    let connect = async {
        match config.transport {
            UpstreamTransport::Stdio => connect_stdio(id, config, service, ct.clone()).await,
            UpstreamTransport::Http => connect_http(id, config, auth, service, ct.clone()).await,
            #[cfg(unix)]
            UpstreamTransport::Unix => connect_unix(id, config, service, ct.clone()).await,
            #[cfg(not(unix))]
            UpstreamTransport::Unix => Err(ProxyError::UnsupportedTransport {
                transport: config.transport.as_str().to_string(),
                message: "unix upstream transport is not supported on this platform".to_string(),
            }),
            UpstreamTransport::Tcp => connect_tcp(id, config, service, ct.clone()).await,
            UpstreamTransport::InMemory => Err(ProxyError::UnsupportedTransport {
                transport: config.transport.as_str().to_string(),
                message: "in-memory upstream transport is not available in this phase".to_string(),
            }),
        }
    };

    tokio::time::timeout(startup, connect)
        .await
        .map_err(|_| ProxyError::Timeout {
            operation: format!("connect upstream `{id}`"),
            timeout_secs: startup.as_secs().max(1),
        })?
}

async fn connect_stdio<H>(
    id: &str,
    config: &UpstreamConfig,
    service: H,
    ct: CancellationToken,
) -> Result<RunningService<RoleClient, H>>
where
    H: rmcp::service::Service<RoleClient> + Send + Sync + 'static,
{
    let command_name = config
        .command
        .as_deref()
        .ok_or_else(|| ProxyError::InvalidConfig {
            upstream: id.to_string(),
            message: "stdio transport requires `command`".to_string(),
        })?;

    let mut command = Command::new(command_name);
    command.args(&config.args);
    if !config.inherit_env {
        command.env_clear();
    }
    for (key, value) in &config.env {
        command.env(key, value);
    }
    if let Some(cwd) = &config.cwd {
        command.current_dir(cwd);
    }

    let transport =
        TokioChildProcess::new(command).map_err(|source| ProxyError::InvalidConfig {
            upstream: id.to_string(),
            message: format!("cannot spawn stdio child process: {source}"),
        })?;

    service
        .serve_with_ct(transport, ct)
        .await
        .map_err(|source| ProxyError::UpstreamUnavailable {
            upstream: id.to_string(),
            message: source.to_string(),
        })
}

async fn connect_http<H>(
    id: &str,
    config: &UpstreamConfig,
    auth: Option<&AuthRegistry>,
    service: H,
    ct: CancellationToken,
) -> Result<RunningService<RoleClient, H>>
where
    H: rmcp::service::Service<RoleClient> + Send + Sync + 'static,
{
    let url = config
        .url
        .as_deref()
        .ok_or_else(|| ProxyError::InvalidConfig {
            upstream: id.to_string(),
            message: "http transport requires `url`".to_string(),
        })?;

    if config.auth == OutboundAuthKind::Oauth {
        let registry = auth.ok_or_else(|| ProxyError::InvalidConfig {
            upstream: id.to_string(),
            message: "oauth auth requires an auth registry".to_string(),
        })?;
        let transport = match registry.build_oauth_transport(id, config).await {
            Ok(transport) => transport,
            Err(source) => {
                if matches!(source, AuthError::AuthorizationRequired) {
                    registry.record_auth_required(id, None).await;
                }
                return Err(ProxyError::UpstreamUnavailable {
                    upstream: id.to_string(),
                    message: source.to_string(),
                });
            }
        };
        return match service.serve_with_ct(transport, ct).await {
            Ok(running) => Ok(running),
            Err(source) => {
                if let Some(challenge) = extract_auth_challenge(&source) {
                    registry.record_auth_required(id, challenge).await;
                }
                Err(ProxyError::UpstreamUnavailable {
                    upstream: id.to_string(),
                    message: source.to_string(),
                })
            }
        };
    }

    let mut transport_config = StreamableHttpClientTransportConfig::with_uri(url.to_string());
    transport_config.allow_stateless = config.allow_stateless;

    if config.auth == OutboundAuthKind::Bearer {
        let token = config
            .bearer_token
            .as_deref()
            .ok_or_else(|| ProxyError::InvalidConfig {
                upstream: id.to_string(),
                message: "bearer auth requires `bearer_token`".to_string(),
            })?;
        let token = token.strip_prefix("Bearer ").unwrap_or(token);
        transport_config = transport_config.auth_header(token.to_string());
    }

    for (name, value) in &config.headers {
        let header_name = HeaderName::from_bytes(name.as_bytes()).map_err(|source| {
            ProxyError::InvalidConfig {
                upstream: id.to_string(),
                message: format!("invalid header name `{name}`: {source}"),
            }
        })?;
        let header_value =
            HeaderValue::from_str(value).map_err(|source| ProxyError::InvalidConfig {
                upstream: id.to_string(),
                message: format!("invalid header value for `{name}`: {source}"),
            })?;
        transport_config
            .custom_headers
            .insert(header_name, header_value);
    }

    let client = reqwest::Client::new();
    let transport = StreamableHttpClientTransport::with_client(client, transport_config);
    service
        .serve_with_ct(transport, ct)
        .await
        .map_err(|source| ProxyError::UpstreamUnavailable {
            upstream: id.to_string(),
            message: source.to_string(),
        })
}

fn extract_auth_challenge(error: &ClientInitializeError) -> Option<Option<String>> {
    let ClientInitializeError::TransportError { error, .. } = error else {
        return None;
    };
    let http_error = error
        .error
        .downcast_ref::<StreamableHttpError<reqwest::Error>>()?;
    match http_error {
        StreamableHttpError::AuthRequired(required) => {
            Some(Some(required.www_authenticate_header.clone()))
        }
        StreamableHttpError::Auth(AuthError::AuthorizationRequired) => Some(None),
        StreamableHttpError::HttpStatus(status)
            if status.status == reqwest::StatusCode::UNAUTHORIZED =>
        {
            Some(None)
        }
        _ => None,
    }
}

#[cfg(unix)]
async fn connect_unix<H>(
    id: &str,
    config: &UpstreamConfig,
    service: H,
    ct: CancellationToken,
) -> Result<RunningService<RoleClient, H>>
where
    H: rmcp::service::Service<RoleClient> + Send + Sync + 'static,
{
    let path = config
        .path
        .as_ref()
        .ok_or_else(|| ProxyError::InvalidConfig {
            upstream: id.to_string(),
            message: "unix transport requires `path`".to_string(),
        })?;

    match config.mode {
        UnixMode::JsonRpc => {
            let stream = UnixStream::connect(path).await.map_err(|source| {
                ProxyError::UpstreamUnavailable {
                    upstream: id.to_string(),
                    message: format!("cannot connect to unix socket {}: {source}", path.display()),
                }
            })?;
            let (read, write) = tokio::io::split(stream);
            let transport = AsyncRwTransport::new_client(read, write);
            service
                .serve_with_ct(transport, ct)
                .await
                .map_err(|source| ProxyError::UpstreamUnavailable {
                    upstream: id.to_string(),
                    message: source.to_string(),
                })
        }
        UnixMode::Http => {
            let path_str = path.to_string_lossy().to_string();
            let uri = config
                .url
                .clone()
                .unwrap_or_else(|| "http://localhost/mcp".to_string());
            let client = UnixSocketHttpClient::new(&path_str, &uri);
            let mut transport_config = StreamableHttpClientTransportConfig::with_uri(uri);
            transport_config.allow_stateless = config.allow_stateless;
            let transport = StreamableHttpClientTransport::with_client(client, transport_config);
            service
                .serve_with_ct(transport, ct)
                .await
                .map_err(|source| ProxyError::UpstreamUnavailable {
                    upstream: id.to_string(),
                    message: source.to_string(),
                })
        }
    }
}

async fn connect_tcp<H>(
    id: &str,
    config: &UpstreamConfig,
    service: H,
    ct: CancellationToken,
) -> Result<RunningService<RoleClient, H>>
where
    H: rmcp::service::Service<RoleClient> + Send + Sync + 'static,
{
    let address = config.address.ok_or_else(|| ProxyError::InvalidConfig {
        upstream: id.to_string(),
        message: "tcp transport requires `address`".to_string(),
    })?;

    let stream =
        TcpStream::connect(address)
            .await
            .map_err(|source| ProxyError::UpstreamUnavailable {
                upstream: id.to_string(),
                message: format!("cannot connect to tcp address {address}: {source}"),
            })?;
    let (read, write) = tokio::io::split(stream);
    let transport = AsyncRwTransport::new_client(read, write);
    service
        .serve_with_ct(transport, ct)
        .await
        .map_err(|source| ProxyError::UpstreamUnavailable {
            upstream: id.to_string(),
            message: source.to_string(),
        })
}
