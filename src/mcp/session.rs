use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, RwLock, Weak};
use std::time::{Duration, Instant};

use rmcp::ErrorData as McpError;
#[allow(deprecated)]
use rmcp::model::{
    CreateMessageRequestParams, CreateMessageResult, ElicitRequestParams, ElicitResult,
    InitializeRequestParams, ListRootsResult, LoggingMessageNotificationParam,
    ProgressNotificationParam,
};
use rmcp::service::{NotificationContext, RequestContext, RoleClient, RoleServer};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};
use uuid::Uuid;

use crate::auth::outbound::AuthRegistry;
use crate::config::{Config, ExposeKind, RestartPolicy, StartupMode};

use super::catalog::Catalog;
use super::connect::connect_running_with_service;
use super::error::{ProxyError, Result};
use super::upstream::{UpstreamConnection, client_info};

const REFRESH_TOOLS: u8 = 1;
const REFRESH_PROMPTS: u8 = 2;
const REFRESH_RESOURCES: u8 = 4;

#[doc = "Tracks active downstream proxy sessions for cross-session actions and idle reaping."]
#[derive(Clone, Default)]
pub struct SessionRegistry {
    sessions: Arc<RwLock<HashMap<Uuid, Arc<Session>>>>,
}

impl SessionRegistry {
    #[doc = "Create an empty session registry."]
    pub fn new() -> Self {
        Self::default()
    }

    #[doc = "Register a session and return its identifier."]
    pub fn register(&self, session: Arc<Session>) -> Uuid {
        let id = Uuid::new_v4();
        self.sessions
            .write()
            .expect("session registry lock poisoned")
            .insert(id, session);
        id
    }

    #[doc = "Remove and close a registered session."]
    pub async fn unregister(&self, id: Uuid) {
        let removed = self
            .sessions
            .write()
            .expect("session registry lock poisoned")
            .remove(&id);
        if let Some(session) = removed {
            session.close().await;
        }
    }

    #[doc = "Return a snapshot of active sessions."]
    pub fn active_sessions(&self) -> Vec<(Uuid, Arc<Session>)> {
        let guard = self
            .sessions
            .read()
            .expect("session registry lock poisoned");
        guard
            .iter()
            .filter(|(_, session)| !session.shutdown_token().is_cancelled())
            .map(|(id, session)| (*id, session.clone()))
            .collect()
    }

    #[doc = "Reconnect the named upstream across all active sessions."]
    pub async fn reconnect_upstream(&self, upstream_id: &str) -> Vec<ProxyError> {
        let sessions = self.active_sessions();
        let mut errors = Vec::new();
        for (_, session) in sessions {
            if let Err(error) = session.reconnect_upstream(upstream_id).await {
                errors.push(error);
            }
        }
        errors
    }

    #[doc = "Disconnect the named upstream across all active sessions."]
    pub async fn disconnect_upstream(&self, upstream_id: &str) {
        let sessions = self.active_sessions();
        for (_, session) in sessions {
            session.disconnect_upstream(upstream_id).await;
        }
    }

    #[doc = "Close and remove sessions that have been idle longer than max_idle."]
    pub async fn reap_idle(&self, max_idle: Duration) -> usize {
        let expired: Vec<(Uuid, Arc<Session>)> = {
            let mut guard = self
                .sessions
                .write()
                .expect("session registry lock poisoned");
            let ids: Vec<Uuid> = guard
                .iter()
                .filter(|(_, session)| {
                    session.shutdown_token().is_cancelled() || session.idle_duration() >= max_idle
                })
                .map(|(id, _)| *id)
                .collect();
            let mut removed = Vec::with_capacity(ids.len());
            for id in ids {
                if let Some(session) = guard.remove(&id) {
                    removed.push((id, session));
                }
            }
            removed
        };

        let count = expired.len();
        for (_, session) in expired {
            session.shutdown_token().cancel();
            session.close().await;
        }
        count
    }

    #[doc = "Close every registered session during shutdown."]
    pub async fn close_all(&self) {
        let all: Vec<Arc<Session>> = {
            let mut guard = self
                .sessions
                .write()
                .expect("session registry lock poisoned");
            guard.drain().map(|(_, session)| session).collect()
        };
        for session in all {
            session.close().await;
        }
    }
}

#[doc = "Per-downstream-session proxy state."]
pub struct Session {
    config: Arc<Config>,
    server_name: String,
    shutdown: CancellationToken,
    auth: Option<AuthRegistry>,
    downstream_peers: std::sync::RwLock<Vec<rmcp::service::Peer<RoleServer>>>,
    downstream_info: OnceLock<InitializeRequestParams>,
    upstreams: Mutex<HashMap<String, Arc<UpstreamConnection<SessionClientHandlerWithInfo>>>>,
    connect_locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    reconnect_attempts: Mutex<HashMap<String, u32>>,
    catalog: RwLock<Option<Arc<Catalog>>>,
    catalog_lock: Mutex<()>,
    last_activity: std::sync::Mutex<Instant>,
    refresh_pending: Mutex<u8>,
    refresh_scheduled: AtomicBool,
    catalog_fallback: Arc<tokio::sync::RwLock<Option<Arc<Catalog>>>>,
}

impl Session {
    #[doc = "Create a new session state."]
    pub fn new(config: Arc<Config>, shutdown: CancellationToken) -> Arc<Self> {
        Arc::new(Self {
            server_name: config.torii.name.clone(),
            config,
            shutdown,
            auth: None,
            downstream_peers: std::sync::RwLock::new(Vec::new()),
            downstream_info: OnceLock::new(),
            upstreams: Mutex::new(HashMap::new()),
            connect_locks: Mutex::new(HashMap::new()),
            reconnect_attempts: Mutex::new(HashMap::new()),
            catalog: RwLock::new(None),
            catalog_lock: Mutex::new(()),
            last_activity: std::sync::Mutex::new(Instant::now()),
            refresh_pending: Mutex::new(0),
            refresh_scheduled: AtomicBool::new(false),
            catalog_fallback: Arc::new(tokio::sync::RwLock::new(None)),
        })
    }

    #[doc = "Create a new session state with an outbound OAuth registry."]
    pub fn with_auth(
        config: Arc<Config>,
        shutdown: CancellationToken,
        auth: AuthRegistry,
    ) -> Arc<Self> {
        Self::with_auth_and_catalog_fallback(
            config,
            shutdown,
            auth,
            Arc::new(tokio::sync::RwLock::new(None)),
        )
    }

    #[doc = "Create a new session state with an outbound OAuth registry and a shared catalog fallback."]
    pub fn with_auth_and_catalog_fallback(
        config: Arc<Config>,
        shutdown: CancellationToken,
        auth: AuthRegistry,
        catalog_fallback: Arc<tokio::sync::RwLock<Option<Arc<Catalog>>>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            server_name: config.torii.name.clone(),
            config,
            shutdown,
            auth: Some(auth),
            downstream_peers: std::sync::RwLock::new(Vec::new()),
            downstream_info: OnceLock::new(),
            upstreams: Mutex::new(HashMap::new()),
            connect_locks: Mutex::new(HashMap::new()),
            reconnect_attempts: Mutex::new(HashMap::new()),
            catalog: RwLock::new(None),
            catalog_lock: Mutex::new(()),
            last_activity: std::sync::Mutex::new(Instant::now()),
            refresh_pending: Mutex::new(0),
            refresh_scheduled: AtomicBool::new(false),
            catalog_fallback,
        })
    }

    #[doc = "Record recent downstream activity for idle session tracking."]
    pub fn touch(&self) {
        if let Ok(mut guard) = self.last_activity.lock() {
            *guard = Instant::now();
        }
    }

    #[doc = "Return elapsed time since the last recorded session activity."]
    pub fn idle_duration(&self) -> Duration {
        self.last_activity
            .lock()
            .map(|guard| guard.elapsed())
            .unwrap_or_default()
    }

    #[doc = "Store the downstream peer handle after initialization."]
    pub fn set_downstream_peer(&self, peer: rmcp::service::Peer<RoleServer>) {
        let mut peers = self
            .downstream_peers
            .write()
            .expect("downstream_peers lock poisoned");
        if self.config.proxy.isolation == crate::config::IsolationMode::Session {
            peers.clear();
        }
        peers.push(peer);
    }

    #[doc = "Store downstream initialization parameters."]
    pub fn set_downstream_info(&self, info: InitializeRequestParams) {
        let _ = self.downstream_info.set(info);
    }

    #[doc = "Return downstream initialization parameters if known."]
    pub fn downstream_info(&self) -> Option<&InitializeRequestParams> {
        self.downstream_info.get()
    }

    #[doc = "Return the downstream peer if available."]
    pub fn downstream_peer(&self) -> Option<rmcp::service::Peer<RoleServer>> {
        self.downstream_peers
            .read()
            .expect("downstream_peers lock poisoned")
            .last()
            .cloned()
    }

    #[doc = "Return all registered downstream peers."]
    pub fn downstream_peers(&self) -> Vec<rmcp::service::Peer<RoleServer>> {
        self.downstream_peers
            .read()
            .expect("downstream_peers lock poisoned")
            .clone()
    }

    #[doc = "Return the outbound OAuth registry if configured."]
    pub fn auth(&self) -> Option<&AuthRegistry> {
        self.auth.as_ref()
    }

    #[doc = "Return the shutdown token for this session."]
    pub fn shutdown_token(&self) -> CancellationToken {
        self.shutdown.clone()
    }

    #[doc = "Return the current catalog snapshot if it has already been built."]
    pub fn catalog_snapshot(&self) -> Option<Arc<Catalog>> {
        self.catalog.read().expect("catalog lock poisoned").clone()
    }

    #[doc = "Invalidate the cached catalog snapshot."]
    pub fn invalidate_catalog(&self) {
        *self.catalog.write().expect("catalog lock poisoned") = None;
    }

    #[doc = "Remove a cached upstream connection."]
    pub async fn remove_upstream(&self, upstream_id: &str) {
        let removed = self.upstreams.lock().await.remove(upstream_id);
        if let Some(connection) = removed {
            tokio::spawn(async move {
                connection.close().await;
            });
        }
    }

    pub(crate) async fn handle_upstream_error(&self, upstream_id: &str, error: &ProxyError) {
        if let Some(challenge) = auth_challenge(error) {
            let is_oauth = self
                .config
                .upstreams
                .get(upstream_id)
                .is_some_and(|config| config.auth == crate::config::OutboundAuthKind::Oauth);
            if is_oauth {
                self.remove_upstream(upstream_id).await;
                self.invalidate_catalog();
                if let Some(auth) = &self.auth {
                    auth.record_auth_required(upstream_id, challenge).await;
                }
                return;
            }
        }
        if let Some(auth) = &self.auth {
            auth.record_error(upstream_id, error.to_string()).await;
        }
    }

    #[doc = "Connect all enabled upstreams configured with eager startup."]
    pub fn warm_up_eager(self: &Arc<Self>) {
        for (id, config) in &self.config.upstreams {
            if config.enabled && config.startup == StartupMode::Eager {
                let session = self.clone();
                let id = id.clone();
                tokio::spawn(async move {
                    let _ = session.upstream(&id).await;
                });
            }
        }
    }

    #[doc = "Reconnect a single upstream and notify the downstream peer of catalog changes."]
    pub async fn reconnect_upstream(self: &Arc<Self>, upstream_id: &str) -> Result<()> {
        self.remove_upstream(upstream_id).await;
        self.reconnect_attempts.lock().await.remove(upstream_id);
        self.invalidate_catalog();

        let result: Result<()> = async {
            let connection = self.upstream(upstream_id).await?;
            let tools = connection.list_all_tools().await?;
            debug!(upstream_id = %upstream_id, tools = tools.len(), "reconnected upstream");
            if let Some(auth) = &self.auth {
                auth.record_ready(upstream_id, tools.len()).await;
            }
            if let Err(error) = self.catalog().await {
                warn!(
                    upstream_id = %upstream_id,
                    error = %error,
                    "catalog rebuild after reconnect failed"
                );
            }
            self.notify_all_lists_changed().await;
            Ok(())
        }
        .await;
        if let Err(error) = &result {
            warn!(upstream_id = %upstream_id, error = %error, "upstream reconnect failed");
        }
        result
    }

    #[doc = "Disconnect a single upstream and notify the downstream peer of catalog changes."]
    pub async fn disconnect_upstream(&self, upstream_id: &str) {
        self.remove_upstream(upstream_id).await;
        self.invalidate_catalog();
        self.notify_all_lists_changed().await;
    }

    #[doc = "Return the configured tool exposure mode."]
    pub fn tool_mode(&self) -> crate::config::ToolMode {
        self.config.proxy.tool_mode
    }

    async fn notify_all_lists_changed(&self) {
        for peer in self.downstream_peers() {
            if self.config.proxy.tool_mode == crate::config::ToolMode::Direct {
                let _ = peer.notify_tool_list_changed().await;
            }
            let _ = peer.notify_prompt_list_changed().await;
            let _ = peer.notify_resource_list_changed().await;
        }
    }

    #[doc = "Schedule a debounced catalog invalidation and list-changed notification."]
    pub fn schedule_list_refresh(self: &Arc<Self>, flag: u8) {
        self.invalidate_catalog();
        let debounce_ms = self.config.proxy.list_refresh_debounce_ms;
        let session = self.clone();
        tokio::spawn(async move {
            {
                let mut pending = session.refresh_pending.lock().await;
                *pending |= flag;
            }
            if session.refresh_scheduled.swap(true, Ordering::AcqRel) {
                return;
            }
            if debounce_ms > 0 {
                tokio::time::sleep(Duration::from_millis(debounce_ms)).await;
            }
            session.refresh_scheduled.store(false, Ordering::Release);
            let flags = {
                let mut pending = session.refresh_pending.lock().await;
                let value = *pending;
                *pending = 0;
                value
            };
            for peer in session.downstream_peers() {
                if flags & REFRESH_TOOLS != 0
                    && session.config.proxy.tool_mode == crate::config::ToolMode::Direct
                {
                    let _ = peer.notify_tool_list_changed().await;
                }
                if flags & REFRESH_PROMPTS != 0 {
                    let _ = peer.notify_prompt_list_changed().await;
                }
                if flags & REFRESH_RESOURCES != 0 {
                    let _ = peer.notify_resource_list_changed().await;
                }
            }
        });
    }

    #[doc = "Return the current catalog snapshot, building it when needed."]
    pub async fn catalog(self: &Arc<Self>) -> Result<Arc<Catalog>> {
        self.touch();
        if let Some(catalog) = self.catalog.read().expect("catalog lock poisoned").clone() {
            return Ok(catalog);
        }

        let _guard = self.catalog_lock.lock().await;
        if let Some(catalog) = self.catalog.read().expect("catalog lock poisoned").clone() {
            return Ok(catalog);
        }

        let catalog = Arc::new(self.build_catalog().await?);
        *self.catalog.write().expect("catalog lock poisoned") = Some(catalog.clone());
        Ok(catalog)
    }

    #[doc = "Return a catalog for discovery without connecting upstreams when a shared cache exists."]
    pub async fn catalog_for_discovery(self: &Arc<Self>) -> Result<Arc<Catalog>> {
        self.touch();
        if let Some(catalog) = self.catalog.read().expect("catalog lock poisoned").clone() {
            return Ok(catalog);
        }
        if let Some(fallback) = self.catalog_fallback.read().await.clone() {
            return Ok(fallback);
        }
        self.catalog().await
    }

    async fn connect_lock(&self, upstream_id: &str) -> Arc<Mutex<()>> {
        let mut locks = self.connect_locks.lock().await;
        locks
            .entry(upstream_id.to_string())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }

    #[doc = "Return or establish a connection to the named upstream."]
    pub async fn upstream(
        self: &Arc<Self>,
        upstream_id: &str,
    ) -> Result<Arc<UpstreamConnection<SessionClientHandlerWithInfo>>> {
        self.touch();
        let connect_lock = self.connect_lock(upstream_id).await;
        let _connect_guard = connect_lock.lock().await;

        let existing_closed = {
            let map = self.upstreams.lock().await;
            match map.get(upstream_id) {
                Some(existing) if !existing.is_closed() => return Ok(existing.clone()),
                Some(_) => true,
                None => false,
            }
        };

        let config = self
            .config
            .upstreams
            .get(upstream_id)
            .cloned()
            .ok_or_else(|| ProxyError::UnknownUpstream {
                name: upstream_id.to_string(),
            })?;

        if !config.enabled {
            return Err(ProxyError::UpstreamUnavailable {
                upstream: upstream_id.to_string(),
                message: "upstream is disabled".to_string(),
            });
        }

        let closed_connection = if existing_closed {
            self.upstreams.lock().await.remove(upstream_id)
        } else {
            None
        };

        if closed_connection.is_some() && config.restart == RestartPolicy::Never {
            if let Some(connection) = closed_connection {
                tokio::spawn(async move {
                    connection.close().await;
                });
            }
            return Err(ProxyError::UpstreamUnavailable {
                upstream: upstream_id.to_string(),
                message: "upstream is closed and restart policy is never".to_string(),
            });
        }

        if closed_connection.is_some() {
            let attempt = {
                let mut attempts = self.reconnect_attempts.lock().await;
                let entry = attempts.entry(upstream_id.to_string()).or_insert(0);
                let current = *entry;
                *entry = current.saturating_add(1);
                current
            };
            let backoff_ms = 250u64.saturating_mul(1u64 << attempt.min(4)).min(5000);
            tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
            if let Some(connection) = closed_connection {
                tokio::spawn(async move {
                    connection.close().await;
                });
            }
        }

        let session = self.clone();
        let upstream_id_owned = upstream_id.to_string();
        let handler = SessionClientHandler {
            session: Arc::downgrade(&session),
        };
        let info = client_info(session.downstream_info(), &session.server_name);
        let handler = handler.with_info(info);
        let startup = Duration::from_secs(config.startup_timeout_secs.max(1));
        let connect = connect_running_with_service(
            &upstream_id_owned,
            &config,
            session.shutdown.child_token(),
            session.auth.as_ref(),
            handler,
        );
        let running = match tokio::time::timeout(startup, connect).await {
            Ok(Ok(running)) => running,
            Ok(Err(error)) => {
                self.handle_upstream_error(&upstream_id_owned, &error).await;
                return Err(error);
            }
            Err(_) => {
                let error = ProxyError::Timeout {
                    operation: format!("connect upstream `{upstream_id_owned}`"),
                    timeout_secs: startup.as_secs().max(1),
                };
                self.handle_upstream_error(&upstream_id_owned, &error).await;
                return Err(error);
            }
        };

        self.reconnect_attempts
            .lock()
            .await
            .remove(&upstream_id_owned);

        let connection = Arc::new(UpstreamConnection::new(
            upstream_id_owned.clone(),
            running,
            &config,
        ));

        let replaced = {
            let mut map = self.upstreams.lock().await;
            map.insert(upstream_id_owned, connection.clone())
        };
        if let Some(old) = replaced {
            tokio::spawn(async move {
                old.close().await;
            });
        }
        Ok(connection)
    }

    async fn build_catalog(self: &Arc<Self>) -> Result<Catalog> {
        let mut catalog = Catalog::new();
        let mut failures: Vec<ProxyError> = Vec::new();

        let upstreams: Vec<(String, crate::config::UpstreamConfig)> = self
            .config
            .upstreams
            .iter()
            .filter(|(_, config)| config.enabled)
            .map(|(id, config)| (id.clone(), config.clone()))
            .collect();

        let mut joins = Vec::with_capacity(upstreams.len());
        for (id, config) in upstreams {
            let session = self.clone();
            joins.push(tokio::spawn(async move {
                debug!(upstream_id = %id, "building upstream catalog");
                if let Some(auth) = session.auth() {
                    let state = auth.runtime_state(&id, &config).await;
                    if state.needs_auth && config.auth == crate::config::OutboundAuthKind::Oauth {
                        session.remove_upstream(&id).await;
                        return Err(ProxyError::UpstreamUnavailable {
                            upstream: id.clone(),
                            message: "authorization required".to_string(),
                        });
                    }
                }
                let result: Result<_> = async {
                    let connection = session.upstream(&id).await?;

                    let tools = if config.exposes(ExposeKind::Tools) {
                        connection.list_all_tools().await?
                    } else {
                        Vec::new()
                    };
                    let prompts = if config.exposes(ExposeKind::Prompts) {
                        match connection.list_all_prompts().await {
                            Ok(items) => items,
                            Err(error) if is_method_not_found(&error) => Vec::new(),
                            Err(error) => {
                                warn!(upstream_id = %id, error = %error, "skipping prompt listing");
                                Vec::new()
                            }
                        }
                    } else {
                        Vec::new()
                    };
                    let resources = if config.exposes(ExposeKind::Resources) {
                        match connection.list_all_resources().await {
                            Ok(items) => items,
                            Err(error) if is_method_not_found(&error) => Vec::new(),
                            Err(error) => {
                                warn!(upstream_id = %id, error = %error, "skipping resource listing");
                                Vec::new()
                            }
                        }
                    } else {
                        Vec::new()
                    };
                    let resource_templates = if config.exposes(ExposeKind::Resources) {
                        match connection.list_all_resource_templates().await {
                            Ok(items) => items,
                            Err(error) if is_method_not_found(&error) => Vec::new(),
                            Err(error) => {
                                warn!(upstream_id = %id, error = %error, "skipping resource template listing");
                                Vec::new()
                            }
                        }
                    } else {
                        Vec::new()
                    };

                    debug!(
                        upstream_id = %id,
                        tools = tools.len(),
                        prompts = prompts.len(),
                        resources = resources.len(),
                        resource_templates = resource_templates.len(),
                        "upstream catalog items listed"
                    );
                    if let Some(auth) = session.auth() {
                        auth.record_ready(&id, tools.len()).await;
                    }

                    Ok((config, tools, prompts, resources, resource_templates))
                }
                .await;

                match result {
                    Ok((config, tools, prompts, resources, resource_templates)) => {
                        Ok((id, config, tools, prompts, resources, resource_templates))
                    }
                    Err(error) => {
                        warn!(upstream_id = %id, error = %error, "skipping upstream catalog");
                        session.handle_upstream_error(&id, &error).await;
                        Err(error)
                    }
                }
            }));
        }

        for join in joins {
            match join.await {
                Ok(Ok((id, config, tools, prompts, resources, resource_templates))) => {
                    for tool in tools {
                        if let Err(error) = catalog.insert_tool(&id, &config, tool) {
                            warn!(upstream_id = %id, error = %error, "skipping catalog tool");
                            if self.config.proxy.strict_catalog {
                                return Err(error);
                            }
                            failures.push(error);
                        }
                    }
                    for prompt in prompts {
                        if let Err(error) = catalog.insert_prompt(&id, &config, prompt) {
                            warn!(upstream_id = %id, error = %error, "skipping catalog prompt");
                            if self.config.proxy.strict_catalog {
                                return Err(error);
                            }
                            failures.push(error);
                        }
                    }
                    for resource in resources {
                        if let Err(error) = catalog.insert_resource(&id, &config, resource) {
                            warn!(upstream_id = %id, error = %error, "skipping catalog resource");
                            if self.config.proxy.strict_catalog {
                                return Err(error);
                            }
                            failures.push(error);
                        }
                    }
                    for template in resource_templates {
                        if let Err(error) = catalog.insert_resource_template(&id, &config, template)
                        {
                            warn!(
                                upstream_id = %id,
                                error = %error,
                                "skipping catalog resource template"
                            );
                            if self.config.proxy.strict_catalog {
                                return Err(error);
                            }
                            failures.push(error);
                        }
                    }
                }
                Ok(Err(error)) => {
                    if self.config.proxy.strict_catalog {
                        return Err(error);
                    }
                    let upstream_id = match &error {
                        ProxyError::Upstream { upstream, .. }
                        | ProxyError::UpstreamUnavailable { upstream, .. }
                        | ProxyError::UnknownUpstream { name: upstream }
                        | ProxyError::InvalidConfig { upstream, .. } => Some(upstream.clone()),
                        _ => None,
                    };
                    let mut used_fallback = false;
                    if let Some(upstream_id) = upstream_id {
                        let is_oauth =
                            self.config
                                .upstreams
                                .get(&upstream_id)
                                .is_some_and(|config| {
                                    config.auth == crate::config::OutboundAuthKind::Oauth
                                });
                        let needs_auth = if is_oauth {
                            if let Some(auth) = &self.auth {
                                auth.runtime_state(
                                    &upstream_id,
                                    self.config
                                        .upstreams
                                        .get(&upstream_id)
                                        .expect("upstream config"),
                                )
                                .await
                                .needs_auth
                            } else {
                                false
                            }
                        } else {
                            false
                        };
                        if !needs_auth {
                            let fallback = self.catalog_fallback.read().await.clone();
                            if let Some(fallback) = fallback
                                && fallback.has_upstream(&upstream_id)
                            {
                                catalog.copy_upstream_from(&fallback, &upstream_id);
                                warn!(upstream_id = %upstream_id, error = %error, "using cached catalog for upstream after listing failure");
                                used_fallback = true;
                            }
                        }
                    }
                    if !used_fallback {
                        failures.push(error);
                    }
                }
                Err(error) => {
                    let error = ProxyError::Internal(format!("catalog task failed: {error}"));
                    warn!(error = %error, "skipping failed catalog task");
                    if self.config.proxy.strict_catalog {
                        return Err(error);
                    }
                    failures.push(error);
                }
            }
        }

        debug!(
            tools = catalog.tool_routes().count(),
            prompts = catalog.prompt_routes().count(),
            resources = catalog.resource_routes().count(),
            resource_templates = catalog.resource_template_routes().count(),
            skipped = failures.len(),
            "catalog built"
        );
        let mut fallback = self.catalog_fallback.write().await;
        let mut merged = fallback
            .as_ref()
            .map(|current| current.as_ref().clone())
            .unwrap_or_default();
        for upstream_id in self.config.upstreams.keys() {
            if catalog.has_upstream(upstream_id) {
                merged.remove_upstream(upstream_id);
                merged.copy_upstream_from(&catalog, upstream_id);
            }
        }
        *fallback = Some(Arc::new(merged));
        Ok(catalog)
    }

    #[doc = "Close all upstream connections owned by this session."]
    pub async fn close(&self) {
        let connections: Vec<Arc<UpstreamConnection<SessionClientHandlerWithInfo>>> = {
            let mut map = self.upstreams.lock().await;
            let values = map.values().cloned().collect();
            map.clear();
            values
        };
        for connection in connections {
            connection.close().await;
        }
    }
}

fn is_method_not_found(error: &ProxyError) -> bool {
    match error {
        ProxyError::Upstream {
            source: rmcp::service::ServiceError::McpError(data),
            ..
        } => data.code == rmcp::model::ErrorCode(-32601),
        _ => false,
    }
}

fn auth_challenge(error: &ProxyError) -> Option<Option<String>> {
    match error {
        ProxyError::Upstream { source, .. } if source.is_authorization_required() => {
            Some(source.auth_challenge().map(str::to_string))
        }
        ProxyError::Upstream { source, .. } => {
            if let Some(challenge) = source.auth_challenge() {
                return Some(Some(challenge.to_string()));
            }
            let message = source.to_string().to_ascii_lowercase();
            if message.contains("oauth authorization required")
                || message.contains("token refresh not possible")
                || message.contains("re-authorization required")
                || message.contains("authorization required")
                || message.contains("http 401")
                || message.contains("http 403")
            {
                return Some(None);
            }
            None
        }
        ProxyError::UpstreamUnavailable { message, .. } => {
            let lower = message.to_ascii_lowercase();
            if lower.contains("oauth authorization required")
                || lower.contains("token refresh not possible")
                || lower.contains("re-authorization required")
                || lower.contains("authorization required")
                || lower.contains("http 401")
                || lower.contains("http 403")
            {
                Some(None)
            } else {
                None
            }
        }
        _ => None,
    }
}

#[doc = "Client handler that forwards upstream-initiated requests to the downstream session."]
#[derive(Clone)]
pub struct SessionClientHandler {
    session: Weak<Session>,
}

#[doc = "Client handler with a captured handshake info snapshot."]
#[derive(Clone)]
pub struct SessionClientHandlerWithInfo {
    inner: SessionClientHandler,
    info: InitializeRequestParams,
}

impl SessionClientHandler {
    fn with_info(self, info: InitializeRequestParams) -> SessionClientHandlerWithInfo {
        SessionClientHandlerWithInfo { inner: self, info }
    }

    fn downstream_peer(&self) -> Option<rmcp::service::Peer<RoleServer>> {
        self.session
            .upgrade()
            .and_then(|session| session.downstream_peer())
    }
}

impl rmcp::handler::client::ClientHandler for SessionClientHandlerWithInfo {
    fn get_info(&self) -> InitializeRequestParams {
        self.info.clone()
    }

    #[allow(deprecated)]
    async fn create_message(
        &self,
        params: CreateMessageRequestParams,
        _context: RequestContext<RoleClient>,
    ) -> std::result::Result<CreateMessageResult, McpError> {
        let Some(peer) = self.inner.downstream_peer() else {
            return Err(McpError::internal_error(
                "downstream peer is not available",
                None,
            ));
        };
        peer.create_message(params)
            .await
            .map_err(super::error::service_error)
    }

    async fn create_elicitation(
        &self,
        request: ElicitRequestParams,
        _context: RequestContext<RoleClient>,
    ) -> std::result::Result<ElicitResult, McpError> {
        let Some(peer) = self.inner.downstream_peer() else {
            return Err(McpError::internal_error(
                "downstream peer is not available",
                None,
            ));
        };
        peer.create_elicitation(request)
            .await
            .map_err(super::error::service_error)
    }

    #[allow(deprecated)]
    async fn list_roots(
        &self,
        _context: RequestContext<RoleClient>,
    ) -> std::result::Result<ListRootsResult, McpError> {
        let Some(peer) = self.inner.downstream_peer() else {
            return Err(McpError::internal_error(
                "downstream peer is not available",
                None,
            ));
        };
        peer.list_roots().await.map_err(super::error::service_error)
    }

    async fn on_progress(
        &self,
        params: ProgressNotificationParam,
        _context: NotificationContext<RoleClient>,
    ) {
        let Some(peer) = self.inner.downstream_peer() else {
            return;
        };
        let _ = peer.notify_progress(params).await;
    }

    #[allow(deprecated)]
    async fn on_logging_message(
        &self,
        params: LoggingMessageNotificationParam,
        _context: NotificationContext<RoleClient>,
    ) {
        let Some(peer) = self.inner.downstream_peer() else {
            return;
        };
        let _ = peer.notify_logging_message(params).await;
    }

    async fn on_tool_list_changed(&self, _context: NotificationContext<RoleClient>) {
        if let Some(session) = self.inner.session.upgrade() {
            session.schedule_list_refresh(REFRESH_TOOLS);
        }
    }

    async fn on_prompt_list_changed(&self, _context: NotificationContext<RoleClient>) {
        if let Some(session) = self.inner.session.upgrade() {
            session.schedule_list_refresh(REFRESH_PROMPTS);
        }
    }

    async fn on_resource_list_changed(&self, _context: NotificationContext<RoleClient>) {
        if let Some(session) = self.inner.session.upgrade() {
            session.schedule_list_refresh(REFRESH_RESOURCES);
        }
    }

    async fn on_resource_updated(
        &self,
        params: rmcp::model::ResourceUpdatedNotificationParam,
        _context: NotificationContext<RoleClient>,
    ) {
        if let Some(peer) = self.inner.downstream_peer() {
            let _ = peer.notify_resource_updated(params).await;
        }
    }
}
