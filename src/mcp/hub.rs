#[cfg(unix)]
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::{
    Json, Router,
    extract::State,
    http::{Request, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use futures::FutureExt;
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::{StreamableHttpServerConfig, StreamableHttpService};
use tokio::net::TcpListener;
#[cfg(unix)]
use tokio::net::UnixListener;
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;
use tower_http::trace::TraceLayer;
use tracing::{error, info, warn};

use crate::auth::inbound::JwtValidator;
use crate::auth::outbound::AuthRegistry;
#[cfg(unix)]
use crate::config::UnixMode;
use crate::config::{Config, InboundAuthMode};
use crate::routes::api::{
    ApiState, authorize, catalog, config_summary, events, list_upstreams, logout, reconnect, status,
};
use crate::routes::oauth;
use crate::routes::spa::{WebFiles, spa_handler};

use super::handler::ToriiHandler;
use super::session::{Session, SessionRegistry};

#[doc = "Runtime hub that owns listeners and per-session proxy state."]
pub struct Hub {
    config: Arc<Config>,
    shutdown: CancellationToken,
    auth: AuthRegistry,
    jwt: Option<JwtValidator>,
    sessions: SessionRegistry,
    catalog_cache: Arc<RwLock<Option<Arc<super::catalog::Catalog>>>>,
    shared_session: Option<Arc<Session>>,
}

impl Hub {
    #[doc = "Create a hub from loaded configuration."]
    pub fn new(config: Arc<Config>, auth: AuthRegistry) -> Self {
        let mut jwt = None;
        if let InboundAuthMode::Oauth = config.server.auth.mode
            && let Some(oauth) = config.server.auth.oauth.as_ref()
        {
            jwt = Some(JwtValidator::new(oauth));
        }
        let shutdown = CancellationToken::new();
        let sessions = SessionRegistry::new();
        let catalog_cache = Arc::new(RwLock::new(None));
        let shared_session =
            (config.proxy.isolation == crate::config::IsolationMode::Shared).then(|| {
                let session = Session::with_auth_and_catalog_fallback(
                    config.clone(),
                    shutdown.child_token(),
                    auth.clone(),
                    catalog_cache.clone(),
                );
                let _ = sessions.register(session.clone());
                session
            });
        Self {
            config,
            shutdown,
            auth,
            jwt,
            sessions,
            catalog_cache,
            shared_session,
        }
    }

    #[doc = "Return the shutdown token."]
    pub fn shutdown_token(&self) -> CancellationToken {
        self.shutdown.clone()
    }

    #[doc = "Start all enabled inbound listeners and wait for shutdown."]
    pub async fn run(self: Arc<Self>) -> anyhow::Result<()> {
        let mut join_set = tokio::task::JoinSet::new();

        if self.config.proxy.session_idle_timeout_secs > 0 && self.shared_session.is_none() {
            let hub = self.clone();
            join_set.spawn(async move {
                hub.run_idle_reaper().await;
            });
        }

        if self.config.server.stdio.enabled {
            let hub = self.clone();
            join_set.spawn(async move {
                if let Err(error) = hub.run_stdio().await {
                    error!(%error, "stdio listener failed");
                }
            });
        }

        if self.config.server.http.enabled {
            let hub = self.clone();
            join_set.spawn(async move {
                if let Err(error) = hub.run_http().await {
                    error!(%error, "http listener failed");
                }
            });
        }

        #[cfg(unix)]
        if self.config.server.unix.enabled {
            let hub = self.clone();
            join_set.spawn(async move {
                if let Err(error) = hub.run_unix().await {
                    error!(%error, "unix listener failed");
                }
            });
        }

        if self.config.server.tcp.enabled {
            let hub = self.clone();
            join_set.spawn(async move {
                if let Err(error) = hub.run_tcp().await {
                    error!(%error, "tcp listener failed");
                }
            });
        }

        shutdown_signal(self.shutdown.clone()).await;
        self.shutdown.cancel();

        while let Some(result) = join_set.join_next().await {
            if let Err(error) = result {
                error!(%error, "listener task join failed");
            }
        }

        self.sessions.close_all().await;
        Ok(())
    }

    async fn run_idle_reaper(self: Arc<Self>) {
        let max_idle = Duration::from_secs(self.config.proxy.session_idle_timeout_secs);
        let interval_secs = (self.config.proxy.session_idle_timeout_secs / 2).clamp(1, 30);
        let mut ticker = tokio::time::interval(Duration::from_secs(interval_secs));
        loop {
            tokio::select! {
                _ = self.shutdown.cancelled() => break,
                _ = ticker.tick() => {
                    let reaped = self.sessions.reap_idle(max_idle).await;
                    if reaped > 0 {
                        info!(reaped, "closed idle downstream sessions");
                    }
                }
            }
        }
    }

    fn make_handler(&self) -> (uuid::Uuid, ToriiHandler) {
        if let Some(shared) = &self.shared_session {
            return (
                uuid::Uuid::nil(),
                ToriiHandler::new(
                    shared.clone(),
                    self.config.torii.name.clone(),
                    self.config.torii.instructions.clone(),
                ),
            );
        }
        let session = Session::with_auth_and_catalog_fallback(
            self.config.clone(),
            self.shutdown.child_token(),
            self.auth.clone(),
            self.catalog_cache.clone(),
        );
        let id = self.sessions.register(session.clone());
        let handler = ToriiHandler::new(
            session,
            self.config.torii.name.clone(),
            self.config.torii.instructions.clone(),
        );
        (id, handler)
    }

    #[doc = "Build the shared API state used by HTTP routes."]
    pub fn api_state(&self) -> ApiState {
        ApiState {
            config: self.config.clone(),
            jwt: self.jwt.clone(),
            auth: self.auth.clone(),
            sessions: self.sessions.clone(),
            catalog_cache: self.catalog_cache.clone(),
        }
    }

    #[doc = "Return the outbound OAuth registry."]
    pub fn auth(&self) -> &AuthRegistry {
        &self.auth
    }

    #[doc = "Return the active session registry."]
    pub fn sessions(&self) -> &SessionRegistry {
        &self.sessions
    }

    fn mcp_service(&self) -> StreamableHttpService<ToriiHandler, LocalSessionManager> {
        let config = self.config.clone();
        let shutdown = self.shutdown.clone();
        let auth = self.auth.clone();
        let sessions = self.sessions.clone();
        let catalog_cache = self.catalog_cache.clone();
        let shared_session = self.shared_session.clone();
        let factory = move || {
            if let Some(shared) = &shared_session {
                return Ok(ToriiHandler::new(
                    shared.clone(),
                    config.torii.name.clone(),
                    config.torii.instructions.clone(),
                ));
            }
            let session = Session::with_auth_and_catalog_fallback(
                config.clone(),
                shutdown.child_token(),
                auth.clone(),
                catalog_cache.clone(),
            );
            let _ = sessions.register(session.clone());
            Ok(ToriiHandler::new(
                session,
                config.torii.name.clone(),
                config.torii.instructions.clone(),
            ))
        };

        let mut server_config = StreamableHttpServerConfig::default();
        server_config.json_response = self.config.server.http.json_response;
        server_config.legacy_session_mode = self.config.server.http.legacy_session_mode;
        server_config.sse_keep_alive = Some(Duration::from_secs(
            self.config.server.http.sse_keep_alive_secs.max(1),
        ));
        server_config = server_config
            .with_allowed_hosts(self.config.server.http.allowed_hosts.clone())
            .with_allowed_origins(self.config.server.http.allowed_origins.clone());

        StreamableHttpService::new(
            factory,
            Arc::new(LocalSessionManager::default()),
            server_config,
        )
    }

    #[doc = "Build the Axum HTTP router serving MCP, OAuth, API, and SPA routes."]
    pub fn http_router(&self, mcp_path: &str) -> Router {
        let service = self.mcp_service();
        let api_state = self.api_state();

        let protected = Router::new()
            .route("/api/status", get(status))
            .route("/api/upstreams", get(list_upstreams))
            .route("/api/upstreams/{id}/authorize", post(authorize))
            .route("/api/upstreams/{id}/auth", delete(logout))
            .route("/api/upstreams/{id}/reconnect", post(reconnect))
            .route("/api/catalog", get(catalog))
            .route("/api/config", get(config_summary))
            .route("/api/events", get(events))
            .nest_service(mcp_path, service)
            .layer(middleware::from_fn_with_state(
                api_state.clone(),
                require_inbound_auth,
            ));

        Router::new()
            .route("/oauth/callback", get(oauth::callback))
            .route(
                "/.well-known/oauth-protected-resource",
                get(oauth::protected_resource_metadata),
            )
            .merge(protected)
            .fallback(spa_handler)
            .layer(TraceLayer::new_for_http())
            .layer(middleware::from_fn(catch_api_panic))
            .with_state(api_state)
    }

    async fn run_stdio(self: Arc<Self>) -> anyhow::Result<()> {
        info!("stdio listener started");
        let (session_id, handler) = self.make_handler();
        let transport = rmcp::transport::stdio();
        let ct = self.shutdown.child_token();

        let service = rmcp::service::serve_server_with_ct(handler, transport, ct).await?;
        let quit_reason = service.waiting().await?;
        self.sessions.unregister(session_id).await;
        info!(?quit_reason, "stdio session ended");

        let should_exit = self
            .config
            .server
            .exit_on_stdio_close
            .should_exit(self.config.server.enabled_transport_count() == 1);
        if should_exit {
            info!("shutting down after stdio close");
            self.shutdown.cancel();
        }
        Ok(())
    }

    async fn run_http(self: Arc<Self>) -> anyhow::Result<()> {
        let bind = self.config.server.http.bind;
        let path = normalize_path(&self.config.server.http.path);
        let app = self.http_router(&path);
        let listener = TcpListener::bind(bind).await?;
        if WebFiles::get("index.html").is_none() {
            error!("embedded frontend is missing; build fe before starting torii-mcp");
        }
        info!(%bind, path = %path, "http listener started");

        axum::serve(listener, app)
            .with_graceful_shutdown(self.shutdown.clone().cancelled_owned())
            .await?;
        Ok(())
    }

    #[cfg(unix)]
    async fn run_unix(self: Arc<Self>) -> anyhow::Result<()> {
        let path = self.config.server.unix.path.clone();
        match self.config.server.unix.mode {
            UnixMode::JsonRpc => self.run_unix_jsonrpc(path).await,
            UnixMode::Http => self.run_unix_http(path).await,
        }
    }

    #[cfg(unix)]
    async fn run_unix_jsonrpc(self: Arc<Self>, path: PathBuf) -> anyhow::Result<()> {
        prepare_unix_socket(&path)?;
        let listener = UnixListener::bind(&path)?;
        info!(path = %path.display(), "unix jsonrpc listener started");
        loop {
            tokio::select! {
                _ = self.shutdown.cancelled() => break,
                accepted = listener.accept() => {
                    let (stream, _) = accepted?;
                    let hub = self.clone();
                    tokio::spawn(async move {
                        let (read, write) = tokio::io::split(stream);
                        let transport = rmcp::transport::async_rw::AsyncRwTransport::new_server(read, write);
                        let (session_id, handler) = hub.make_handler();
                        match rmcp::service::serve_server_with_ct(handler, transport, hub.shutdown.child_token()).await {
                            Ok(service) => {
                                let _ = service.waiting().await;
                            }
                            Err(error) => {
                                warn!(%error, "unix jsonrpc session failed to initialize");
                            }
                        }
                        hub.sessions.unregister(session_id).await;
                    });
                }
            }
        }
        cleanup_unix_socket(&path);
        Ok(())
    }

    #[cfg(unix)]
    async fn run_unix_http(self: Arc<Self>, path: PathBuf) -> anyhow::Result<()> {
        prepare_unix_socket(&path)?;
        let listener = UnixListener::bind(&path)?;
        info!(path = %path.display(), "unix http listener started");
        let mcp_path = normalize_path(&self.config.server.http.path);
        let app = self.http_router(&mcp_path);
        axum::serve(listener, app)
            .with_graceful_shutdown(self.shutdown.clone().cancelled_owned())
            .await?;
        cleanup_unix_socket(&path);
        Ok(())
    }

    async fn run_tcp(self: Arc<Self>) -> anyhow::Result<()> {
        let bind = self.config.server.tcp.bind;
        let listener = TcpListener::bind(bind).await?;
        info!(%bind, "tcp listener started");
        loop {
            tokio::select! {
                _ = self.shutdown.cancelled() => break,
                accepted = listener.accept() => {
                    let (stream, _) = accepted?;
                    let hub = self.clone();
                    tokio::spawn(async move {
                        let (read, write) = tokio::io::split(stream);
                        let transport = rmcp::transport::async_rw::AsyncRwTransport::new_server(read, write);
                        let (session_id, handler) = hub.make_handler();
                        match rmcp::service::serve_server_with_ct(handler, transport, hub.shutdown.child_token()).await {
                            Ok(service) => {
                                let _ = service.waiting().await;
                            }
                            Err(error) => {
                                warn!(%error, "tcp session failed to initialize");
                            }
                        }
                        hub.sessions.unregister(session_id).await;
                    });
                }
            }
        }
        Ok(())
    }
}

fn normalize_path(path: &str) -> String {
    if path.is_empty() {
        "/mcp".to_string()
    } else if path.starts_with('/') {
        path.to_string()
    } else {
        format!("/{path}")
    }
}

#[cfg(unix)]
fn prepare_unix_socket(path: &PathBuf) -> std::io::Result<()> {
    if path.exists() {
        let _ = std::fs::remove_file(path);
    }
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    Ok(())
}

#[cfg(unix)]
fn cleanup_unix_socket(path: &PathBuf) {
    let _ = std::fs::remove_file(path);
}

async fn shutdown_signal(shutdown: CancellationToken) {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};

        let mut terminate = signal(SignalKind::terminate()).expect("install SIGTERM handler");
        tokio::select! {
            _ = shutdown.cancelled() => {}
            _ = tokio::signal::ctrl_c() => {}
            _ = terminate.recv() => {}
        }
    }

    #[cfg(not(unix))]
    {
        tokio::select! {
            _ = shutdown.cancelled() => {}
            _ = tokio::signal::ctrl_c() => {}
        }
    }

    info!("shutdown signal received");
}

#[doc = "Convert handler panics into logged JSON responses."]
async fn catch_api_panic(request: Request<axum::body::Body>, next: Next) -> Response {
    match std::panic::AssertUnwindSafe(next.run(request))
        .catch_unwind()
        .await
    {
        Ok(response) => response,
        Err(panic) => {
            let message = panic
                .downcast_ref::<&str>()
                .map(|value| (*value).to_string())
                .or_else(|| panic.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "unknown panic".to_string());
            error!(panic = %message, "request handler panicked");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": "internal error" })),
            )
                .into_response()
        }
    }
}

#[doc = "Enforce configured inbound authentication and attach WWW-Authenticate challenges."]
pub async fn require_inbound_auth(
    State(state): State<ApiState>,
    request: Request<axum::body::Body>,
    next: Next,
) -> std::result::Result<Response, Response> {
    match state.config.server.auth.mode {
        InboundAuthMode::None => Ok(next.run(request).await),
        InboundAuthMode::Bearer => {
            let expected = state
                .config
                .server
                .auth
                .bearer
                .as_ref()
                .map(|value| value.token.as_str())
                .unwrap_or_default();
            let provided = request
                .headers()
                .get(header::AUTHORIZATION)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.strip_prefix("Bearer "))
                .unwrap_or_default();
            if !expected.is_empty() && provided == expected {
                Ok(next.run(request).await)
            } else {
                Err((
                    StatusCode::UNAUTHORIZED,
                    [(header::WWW_AUTHENTICATE, "Bearer")],
                )
                    .into_response())
            }
        }
        InboundAuthMode::Oauth => {
            let challenge = oauth_challenge_header(&state);
            let Some(validator) = &state.jwt else {
                return Err(unauthorized_with_challenge(&challenge));
            };
            let Some(header_value) = request.headers().get(header::AUTHORIZATION) else {
                return Err(unauthorized_with_challenge(&challenge));
            };
            let Ok(header_value) = header_value.to_str() else {
                return Err(unauthorized_with_challenge(&challenge));
            };
            let Some(token) = crate::auth::inbound::bearer_token(Some(header_value)) else {
                return Err(unauthorized_with_challenge(&challenge));
            };
            match validator.verify(token).await {
                Ok(_) => Ok(next.run(request).await),
                Err(error) => {
                    warn!(%error, "inbound token rejected");
                    Err(unauthorized_with_challenge(&challenge))
                }
            }
        }
    }
}

fn oauth_challenge_header(state: &ApiState) -> String {
    if let Some(oauth) = state.config.server.auth.oauth.as_ref()
        && let Ok(parsed) = url::Url::parse(&oauth.resource)
        && let Some(host) = parsed.host_str()
    {
        let authority = match parsed.port() {
            Some(port) => format!("{host}:{port}"),
            None => host.to_string(),
        };
        return format!(
            "Bearer resource_metadata=\"{}://{}/.well-known/oauth-protected-resource\"",
            parsed.scheme(),
            authority
        );
    }
    format!(
        "Bearer resource_metadata=\"http://{}/.well-known/oauth-protected-resource\"",
        state.config.server.http.bind
    )
}

fn unauthorized_with_challenge(challenge: &str) -> Response {
    (
        StatusCode::UNAUTHORIZED,
        [(header::WWW_AUTHENTICATE, challenge.to_string())],
    )
        .into_response()
}
