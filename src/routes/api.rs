use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
};
use futures::stream::{self, Stream};
use serde::Serialize;

use crate::auth::inbound::JwtValidator;
use crate::auth::outbound::AuthRegistry;
use crate::config::{Config, InboundAuthMode, OutboundAuthKind, redact_value};
use crate::mcp::session::{Session, SessionRegistry};

#[doc = "Shared state for API and OAuth routes."]
#[derive(Clone)]
pub struct ApiState {
    #[doc = "Loaded application configuration."]
    pub config: Arc<Config>,
    #[doc = "Inbound JWT validator when OAuth mode is enabled."]
    pub jwt: Option<JwtValidator>,
    #[doc = "Outbound OAuth registry."]
    pub auth: AuthRegistry,
    #[doc = "Active downstream proxy sessions."]
    pub sessions: SessionRegistry,
}

#[doc = "Status response for the frontend console."]
#[derive(Debug, Serialize)]
pub struct StatusResponse {
    name: String,
    version: String,
    upstreams: usize,
    active_sessions: usize,
    auth_mode: String,
    transports: TransportStatus,
}

#[doc = "Enabled inbound transports."]
#[derive(Debug, Serialize)]
pub struct TransportStatus {
    stdio: bool,
    http: bool,
    unix: bool,
    tcp: bool,
}

#[doc = "Return proxy status."]
pub async fn status(State(state): State<ApiState>) -> Json<StatusResponse> {
    let auth_mode = match state.config.server.auth.mode {
        InboundAuthMode::None => "none",
        InboundAuthMode::Bearer => "bearer",
        InboundAuthMode::Oauth => "oauth",
    };
    Json(StatusResponse {
        name: state.config.torii.name.clone(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        upstreams: state.config.upstreams.len(),
        active_sessions: state.sessions.active_sessions().len(),
        auth_mode: auth_mode.to_string(),
        transports: TransportStatus {
            stdio: state.config.server.stdio.enabled,
            http: state.config.server.http.enabled,
            unix: state.config.server.unix.enabled,
            tcp: state.config.server.tcp.enabled,
        },
    })
}

#[doc = "Per-upstream state for the console."]
#[derive(Debug, Serialize)]
pub struct UpstreamStatus {
    pub id: String,
    pub transport: String,
    pub enabled: bool,
    pub auth: String,
    pub authorized: bool,
    pub needs_auth: bool,
    pub status: String,
    pub tools: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

async fn build_upstream_status(
    state: &ApiState,
    id: &str,
    config: &crate::config::UpstreamConfig,
) -> UpstreamStatus {
    let auth = match config.auth {
        OutboundAuthKind::None => "none",
        OutboundAuthKind::Bearer => "bearer",
        OutboundAuthKind::Oauth => "oauth",
    };
    let authorized = if config.auth == OutboundAuthKind::Oauth {
        state.auth.has_credentials(id).await
    } else {
        true
    };
    let runtime = state.auth.runtime_state(id, config).await;
    let mut tools = runtime.tools;
    if tools == 0 {
        for (_, session) in state.sessions.active_sessions() {
            if let Some(catalog) = session.catalog_snapshot()
                && let Some(count) = catalog.upstream_tool_counts().get(id)
            {
                tools = *count;
                break;
            }
        }
    }
    UpstreamStatus {
        id: id.to_string(),
        transport: config.transport.as_str().to_string(),
        enabled: config.enabled,
        auth: auth.to_string(),
        authorized,
        needs_auth: runtime.needs_auth,
        status: runtime.status,
        tools,
        last_error: runtime.last_error,
    }
}

#[doc = "Return a summary of every configured upstream."]
pub async fn list_upstreams(State(state): State<ApiState>) -> Json<Vec<UpstreamStatus>> {
    let mut upstreams = Vec::with_capacity(state.config.upstreams.len());
    for (id, config) in &state.config.upstreams {
        upstreams.push(build_upstream_status(&state, id, config).await);
    }
    Json(upstreams)
}

#[doc = "Response carrying an authorization URL."]
#[derive(Debug, Serialize)]
pub struct AuthorizeResponse {
    pub url: String,
}

#[doc = "Start outbound OAuth for an upstream and return the authorization URL."]
pub async fn authorize(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let Some(config) = state.config.upstreams.get(&id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({
                "error": format!("unknown upstream `{id}`")
            })),
        )
            .into_response();
    };
    if config.auth != OutboundAuthKind::Oauth {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": "upstream auth is not oauth"
            })),
        )
            .into_response();
    }

    let default_redirect = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .map(|host| format!("http://{host}/oauth/callback"))
        .unwrap_or_else(|| format!("http://{}/oauth/callback", state.config.server.http.bind));

    match state
        .auth
        .start_flow_with_redirect(&id, config, None, Some(&default_redirect))
        .await
    {
        Ok(url) => (StatusCode::OK, Json(AuthorizeResponse { url })).into_response(),
        Err(error) => (
            StatusCode::BAD_GATEWAY,
            Json(serde_json::json!({
                "error": error.to_string()
            })),
        )
            .into_response(),
    }
}

#[doc = "Clear outbound OAuth credentials for an upstream."]
pub async fn logout(State(state): State<ApiState>, Path(id): Path<String>) -> Response {
    if !state.config.upstreams.contains_key(&id) {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({
                "error": format!("unknown upstream `{id}`")
            })),
        )
            .into_response();
    }

    match state.auth.clear_credentials(&id).await {
        Ok(()) => {
            state.sessions.disconnect_upstream(&id).await;
            (StatusCode::NO_CONTENT, ()).into_response()
        }
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({
                "error": error.to_string()
            })),
        )
            .into_response(),
    }
}

#[doc = "Force reconnect for an upstream across active sessions or via a probe connection."]
pub async fn reconnect(State(state): State<ApiState>, Path(id): Path<String>) -> Response {
    let Some(config) = state.config.upstreams.get(&id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({
                "error": format!("unknown upstream `{id}`")
            })),
        )
            .into_response();
    };
    if !config.enabled {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": "upstream is disabled"
            })),
        )
            .into_response();
    }

    let errors = state.sessions.reconnect_upstream(&id).await;
    if !errors.is_empty() {
        return (
            StatusCode::BAD_GATEWAY,
            Json(serde_json::json!({
                "error": errors[0].to_string()
            })),
        )
            .into_response();
    }

    if state.sessions.active_sessions().is_empty() {
        let probe = Session::with_auth(
            state.config.clone(),
            tokio_util::sync::CancellationToken::new(),
            state.auth.clone(),
        );
        let result = match probe.upstream(&id).await {
            Ok(connection) => match connection.list_all_tools().await {
                Ok(tools) => {
                    state.auth.record_ready(&id, tools.len()).await;
                    Ok(())
                }
                Err(error) => Err(error),
            },
            Err(error) => Err(error),
        };
        probe.close().await;
        if let Err(error) = result {
            return (
                StatusCode::BAD_GATEWAY,
                Json(serde_json::json!({
                    "error": error.to_string()
                })),
            )
                .into_response();
        }
    }

    (
        StatusCode::OK,
        Json(build_upstream_status(&state, &id, config).await),
    )
        .into_response()
}

#[doc = "Return the effective redacted configuration."]
pub async fn config_summary(State(state): State<ApiState>) -> Json<serde_json::Value> {
    let toml_str = toml::Value::try_from(state.config.as_ref())
        .map(|mut value| {
            redact_value(&mut value);
            toml::to_string_pretty(&value).unwrap_or_default()
        })
        .unwrap_or_default();
    Json(serde_json::json!({ "config": toml_str }))
}

#[doc = "Stream live proxy and OAuth events as Server-Sent Events."]
pub async fn events(
    State(state): State<ApiState>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let receiver = state.auth.subscribe();
    let stream = stream::unfold(receiver, |mut receiver| async move {
        loop {
            match receiver.recv().await {
                Ok(event) => {
                    let payload = serde_json::to_string(&event).unwrap_or_default();
                    let sse_event = Event::default().event("proxy").data(payload);
                    return Some((Ok(sse_event), receiver));
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => return None,
            }
        }
    });
    Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
}
