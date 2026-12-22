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
use tokio::sync::RwLock;
use tracing::{debug, warn};

use crate::auth::inbound::JwtValidator;
use crate::auth::outbound::AuthRegistry;
use crate::config::{Config, ExposeKind, InboundAuthMode, OutboundAuthKind, redact_value};
use crate::mcp::catalog::Catalog;
use crate::mcp::error::ProxyError;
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
    #[doc = "Catalog snapshot used by the management console."]
    pub catalog_cache: Arc<RwLock<Option<Arc<Catalog>>>>,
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

    let active_sessions = state.sessions.active_sessions();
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

    if !active_sessions.is_empty() {
        if let Some(snapshot) = active_sessions
            .iter()
            .find_map(|(_, session)| session.catalog_snapshot())
        {
            *state.catalog_cache.write().await = Some(snapshot);
        }
    } else {
        let probe = Session::with_auth_and_catalog_fallback(
            state.config.clone(),
            tokio_util::sync::CancellationToken::new(),
            state.auth.clone(),
            state.catalog_cache.clone(),
        );
        let result: Result<(), ProxyError> = async {
            let connection = probe.upstream(&id).await?;
            let tools = connection.list_all_tools().await?;
            debug!(upstream_id = %id, tools = tools.len(), "probed upstream catalog");
            state.auth.record_ready(&id, tools.len()).await;

            let mut merged = {
                let guard = state.catalog_cache.read().await;
                guard
                    .as_ref()
                    .map(|current| current.as_ref().clone())
                    .unwrap_or_default()
            };
            merged.remove_upstream(&id);

            if config.exposes(ExposeKind::Tools) {
                for tool in tools {
                    if let Err(error) = merged.insert_tool(&id, config, tool) {
                        warn!(upstream_id = %id, error = %error, "skipping catalog tool");
                    }
                }
            }
            if config.exposes(ExposeKind::Prompts)
                && let Ok(prompts) = connection.list_all_prompts().await
            {
                for prompt in prompts {
                    if let Err(error) = merged.insert_prompt(&id, config, prompt) {
                        warn!(upstream_id = %id, error = %error, "skipping catalog prompt");
                    }
                }
            }
            if config.exposes(ExposeKind::Resources)
                && let Ok(resources) = connection.list_all_resources().await
            {
                for resource in resources {
                    if let Err(error) = merged.insert_resource(&id, config, resource) {
                        warn!(upstream_id = %id, error = %error, "skipping catalog resource");
                    }
                }
            }
            if config.exposes(ExposeKind::Resources)
                && let Ok(templates) = connection.list_all_resource_templates().await
            {
                for template in templates {
                    if let Err(error) = merged.insert_resource_template(&id, config, template) {
                        warn!(
                            upstream_id = %id,
                            error = %error,
                            "skipping catalog resource template"
                        );
                    }
                }
            }

            debug!(
                upstream_id = %id,
                tools = merged.tool_routes().count(),
                prompts = merged.prompt_routes().count(),
                resources = merged.resource_routes().count(),
                resource_templates = merged.resource_template_routes().count(),
                "console catalog cache updated"
            );
            *state.catalog_cache.write().await = Some(Arc::new(merged));
            Ok(())
        }
        .await;
        if let Err(error) = &result {
            warn!(upstream_id = %id, error = %error, "upstream reconnect probe failed");
            probe.handle_upstream_error(&id, error).await;
        }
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

#[doc = "Catalog item for an exposed tool."]
#[derive(Debug, Serialize)]
pub struct CatalogToolItem {
    pub exposed_name: String,
    pub upstream_id: String,
    pub original_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[doc = "Catalog item for an exposed prompt."]
#[derive(Debug, Serialize)]
pub struct CatalogPromptItem {
    pub exposed_name: String,
    pub upstream_id: String,
    pub original_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[doc = "Catalog item for an exposed resource."]
#[derive(Debug, Serialize)]
pub struct CatalogResourceItem {
    pub exposed_uri: String,
    pub upstream_id: String,
    pub original_uri: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[doc = "Catalog item for an exposed resource template."]
#[derive(Debug, Serialize)]
pub struct CatalogResourceTemplateItem {
    pub exposed_uri_template: String,
    pub upstream_id: String,
    pub original_uri_template: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[doc = "Aggregated catalog snapshot for the console."]
#[derive(Debug, Serialize)]
pub struct CatalogResponse {
    pub tools: Vec<CatalogToolItem>,
    pub prompts: Vec<CatalogPromptItem>,
    pub resources: Vec<CatalogResourceItem>,
    pub resource_templates: Vec<CatalogResourceTemplateItem>,
}

#[doc = "Return the aggregated catalog from an active session or console cache."]
pub async fn catalog(State(state): State<ApiState>) -> Json<CatalogResponse> {
    let active_snapshot = state
        .sessions
        .active_sessions()
        .into_iter()
        .find_map(|(_, session)| session.catalog_snapshot());
    let snapshot = match active_snapshot {
        Some(catalog) => Some(catalog),
        None => state.catalog_cache.read().await.clone(),
    };

    let Some(catalog) = snapshot else {
        return Json(CatalogResponse {
            tools: Vec::new(),
            prompts: Vec::new(),
            resources: Vec::new(),
            resource_templates: Vec::new(),
        });
    };

    let tools = catalog
        .tool_routes()
        .map(|route| CatalogToolItem {
            exposed_name: route.tool.name.to_string(),
            upstream_id: route.upstream_id.clone(),
            original_name: route.original_name.clone(),
            description: route
                .tool
                .description
                .as_ref()
                .map(|value| value.to_string()),
        })
        .collect();

    let prompts = catalog
        .prompt_routes()
        .map(|route| CatalogPromptItem {
            exposed_name: route.prompt.name.clone(),
            upstream_id: route.upstream_id.clone(),
            original_name: route.original_name.clone(),
            description: route.prompt.description.clone(),
        })
        .collect();

    let resources = catalog
        .resource_routes()
        .map(|route| CatalogResourceItem {
            exposed_uri: route.resource.uri.clone(),
            upstream_id: route.upstream_id.clone(),
            original_uri: route.original_uri.clone(),
            name: route.resource.name.clone(),
            description: route.resource.description.clone(),
        })
        .collect();

    let resource_templates = catalog
        .resource_template_routes()
        .map(|route| CatalogResourceTemplateItem {
            exposed_uri_template: route.template.uri_template.clone(),
            upstream_id: route.upstream_id.clone(),
            original_uri_template: route.original_uri_template.clone(),
            name: route.template.name.clone(),
            description: route.template.description.clone(),
        })
        .collect();

    Json(CatalogResponse {
        tools,
        prompts,
        resources,
        resource_templates,
    })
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
