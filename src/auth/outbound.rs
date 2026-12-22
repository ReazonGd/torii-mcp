use std::collections::HashMap;
use std::sync::Arc;

use rmcp::transport::auth::{
    AuthClient, AuthError, AuthorizationCallback, AuthorizationManager, AuthorizationRequest,
    CredentialStore, OAuthClientConfig, OAuthState,
};
use rmcp::transport::streamable_http_client::{
    StreamableHttpClientTransport, StreamableHttpClientTransportConfig,
};
use serde::Serialize;
use tokio::sync::{Mutex, RwLock, broadcast};

use crate::config::{ConfigDirs, OutboundAuthKind, UpstreamConfig};

use super::store::{FileCredentialStore, FileStateStore};

#[doc = "Runtime status of an upstream connection."]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct UpstreamRuntimeState {
    #[doc = "Lifecycle state label such as idle, ready, needs_auth, error, or disabled."]
    pub status: String,
    #[doc = "Whether the upstream is waiting on outbound OAuth authorization."]
    pub needs_auth: bool,
    #[doc = "Most recent WWW-Authenticate challenge observed from the upstream."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_challenge: Option<String>,
    #[doc = "Most recent connection or request error message."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[doc = "Number of tools last reported by this upstream."]
    pub tools: usize,
}

#[doc = "Event broadcast to live frontend status subscribers."]
#[derive(Debug, Clone, Serialize)]
pub struct ProxyEvent {
    #[doc = "Event kind identifier."]
    pub kind: String,
    #[doc = "Upstream identifier associated with the event, when applicable."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upstream_id: Option<String>,
    #[doc = "Human-readable event summary."]
    pub message: String,
}

#[doc = "Per-upstream interactive OAuth authorization flow."]
pub struct FlowState {
    state_machine: OAuthState,
}

#[doc = "Registry that coordinates outbound OAuth authorization flows and upstream status."]
#[derive(Clone)]
pub struct AuthRegistry {
    dirs: ConfigDirs,
    flows: Arc<Mutex<HashMap<String, FlowState>>>,
    csrf_to_upstream: Arc<Mutex<HashMap<String, String>>>,
    runtime: Arc<RwLock<HashMap<String, UpstreamRuntimeState>>>,
    events: broadcast::Sender<ProxyEvent>,
}

impl AuthRegistry {
    #[doc = "Create an empty registry rooted at the given configuration directories."]
    pub fn new(dirs: ConfigDirs) -> Self {
        let state_store = FileStateStore::new(dirs.state.clone());
        state_store.prune(600);
        let (events, _) = broadcast::channel(128);
        Self {
            dirs,
            flows: Arc::new(Mutex::new(HashMap::new())),
            csrf_to_upstream: Arc::new(Mutex::new(HashMap::new())),
            runtime: Arc::new(RwLock::new(HashMap::new())),
            events,
        }
    }

    #[doc = "Subscribe to live proxy status and OAuth events."]
    pub fn subscribe(&self) -> broadcast::Receiver<ProxyEvent> {
        self.events.subscribe()
    }

    #[doc = "Publish an event to live status subscribers."]
    pub fn emit_event(
        &self,
        kind: impl Into<String>,
        upstream_id: Option<String>,
        message: impl Into<String>,
    ) {
        let _ = self.events.send(ProxyEvent {
            kind: kind.into(),
            upstream_id,
            message: message.into(),
        });
    }

    #[doc = "Resolve the effective redirect URI for an upstream."]
    fn redirect_uri(config: &UpstreamConfig, default_redirect_uri: Option<&str>) -> String {
        config
            .oauth
            .as_ref()
            .and_then(|oauth| oauth.redirect_uri.clone())
            .or_else(|| default_redirect_uri.map(str::to_string))
            .unwrap_or_else(|| "http://127.0.0.1:8080/oauth/callback".to_string())
    }

    #[doc = "Credential store path for an upstream."]
    pub fn credential_store(&self, upstream_id: &str) -> FileCredentialStore {
        FileCredentialStore::new(self.dirs.auth.join(format!("{upstream_id}.toml")))
    }

    #[doc = "State store rooted at the configured state directory."]
    pub fn state_store(&self) -> FileStateStore {
        FileStateStore::new(self.dirs.state.clone())
    }

    #[doc = "Record that an upstream requires OAuth authorization with an optional challenge."]
    pub async fn record_auth_required(&self, upstream_id: &str, challenge: Option<String>) {
        let changed = {
            let mut map = self.runtime.write().await;
            let entry = map.entry(upstream_id.to_string()).or_default();
            let previous = entry.clone();
            entry.status = "needs_auth".to_string();
            entry.needs_auth = true;
            if challenge.is_some() {
                entry.last_challenge = challenge;
            }
            entry.last_error = Some("authorization required".to_string());
            previous != *entry
        };
        if changed {
            self.emit_event(
                "upstream_needs_auth",
                Some(upstream_id.to_string()),
                format!("upstream `{upstream_id}` requires authorization"),
            );
        }
    }

    #[doc = "Record that an upstream connected and contributed tools."]
    pub async fn record_ready(&self, upstream_id: &str, tools: usize) {
        let changed = {
            let mut map = self.runtime.write().await;
            let entry = map.entry(upstream_id.to_string()).or_default();
            let previous = entry.clone();
            entry.status = "ready".to_string();
            entry.needs_auth = false;
            entry.last_challenge = None;
            entry.last_error = None;
            entry.tools = tools;
            previous != *entry
        };
        if changed {
            self.emit_event(
                "upstream_ready",
                Some(upstream_id.to_string()),
                format!("upstream `{upstream_id}` is ready ({tools} tools)"),
            );
        }
    }

    #[doc = "Record a connection or catalog failure for an upstream."]
    pub async fn record_error(&self, upstream_id: &str, message: impl Into<String>) {
        let message = message.into();
        let changed = {
            let mut map = self.runtime.write().await;
            let entry = map.entry(upstream_id.to_string()).or_default();
            let previous = entry.clone();
            if !entry.needs_auth {
                entry.status = "error".to_string();
            }
            entry.last_error = Some(message.clone());
            previous != *entry
        };
        if changed {
            self.emit_event(
                "upstream_error",
                Some(upstream_id.to_string()),
                format!("upstream `{upstream_id}` error: {message}"),
            );
        }
    }

    #[doc = "Return the last known runtime state for an upstream."]
    pub async fn runtime_state(
        &self,
        upstream_id: &str,
        config: &UpstreamConfig,
    ) -> UpstreamRuntimeState {
        let state = self.runtime.read().await.get(upstream_id).cloned();
        match state {
            Some(mut current) => {
                if !config.enabled {
                    current.status = "disabled".to_string();
                } else if current.status.is_empty() {
                    current.status = "idle".to_string();
                }
                current
            }
            None => {
                let status = if !config.enabled {
                    "disabled".to_string()
                } else if config.auth == OutboundAuthKind::Oauth
                    && !self.has_credentials(upstream_id).await
                {
                    "needs_auth".to_string()
                } else {
                    "idle".to_string()
                };
                let needs_auth = config.enabled
                    && config.auth == OutboundAuthKind::Oauth
                    && !self.has_credentials(upstream_id).await;
                UpstreamRuntimeState {
                    status,
                    needs_auth,
                    last_challenge: None,
                    last_error: None,
                    tools: 0,
                }
            }
        }
    }

    #[doc = "Build an authorized HTTP transport for an OAuth upstream using persisted credentials."]
    pub async fn build_oauth_transport(
        &self,
        upstream_id: &str,
        config: &UpstreamConfig,
    ) -> Result<StreamableHttpClientTransport<AuthClient<reqwest::Client>>, AuthError> {
        let url = config.url.as_deref().ok_or_else(|| {
            AuthError::AuthorizationFailed("http transport requires `url`".to_string())
        })?;

        let mut manager = manager_for(url).await?;
        manager.set_credential_store(self.credential_store(upstream_id));
        manager.set_state_store(self.state_store());
        let has_creds = manager.initialize_from_store().await?;
        if has_creds
            && let Some(oauth) = &config.oauth
            && let Some(secret) = &oauth.client_secret
            && let Ok((client_id, _)) = manager.get_credentials().await
        {
            let client_config = OAuthClientConfig::new(client_id, Self::redirect_uri(config, None))
                .with_client_secret(secret.clone());
            let _ = manager.configure_client(client_config);
        }

        let http_client = reqwest::Client::new();
        let auth_client = AuthClient::new(http_client, manager);

        let mut transport_config = StreamableHttpClientTransportConfig::with_uri(url.to_string());
        transport_config.allow_stateless = config.allow_stateless;
        for (name, value) in &config.headers {
            let header_name = http::HeaderName::from_bytes(name.as_bytes()).map_err(|source| {
                AuthError::AuthorizationFailed(format!("invalid header name `{name}`: {source}"))
            })?;
            let header_value = http::HeaderValue::from_str(value).map_err(|source| {
                AuthError::AuthorizationFailed(format!(
                    "invalid header value for `{name}`: {source}"
                ))
            })?;
            transport_config
                .custom_headers
                .insert(header_name, header_value);
        }

        Ok(StreamableHttpClientTransport::with_client(
            auth_client,
            transport_config,
        ))
    }

    #[doc = "Start an authorization flow and return the URL the user must open."]
    pub async fn start_flow(
        &self,
        upstream_id: &str,
        config: &UpstreamConfig,
        challenge: Option<String>,
    ) -> Result<String, AuthError> {
        self.start_flow_with_redirect(upstream_id, config, challenge, None)
            .await
    }

    #[doc = "Start an authorization flow with an optional default redirect URI fallback."]
    pub async fn start_flow_with_redirect(
        &self,
        upstream_id: &str,
        config: &UpstreamConfig,
        challenge: Option<String>,
        default_redirect_uri: Option<&str>,
    ) -> Result<String, AuthError> {
        if config.auth != OutboundAuthKind::Oauth {
            return Err(AuthError::AuthorizationFailed(
                "upstream auth is not oauth".to_string(),
            ));
        }
        let oauth = config.oauth.clone().unwrap_or_default();
        let target_url = config.url.as_deref().ok_or_else(|| {
            AuthError::AuthorizationFailed("http transport requires `url`".to_string())
        })?;
        let redirect_uri = Self::redirect_uri(config, default_redirect_uri);
        let effective_challenge = match challenge {
            Some(value) => Some(value),
            None => self
                .runtime
                .read()
                .await
                .get(upstream_id)
                .and_then(|state| state.last_challenge.clone()),
        };

        let mut manager = manager_for(target_url).await?;
        manager.set_credential_store(self.credential_store(upstream_id));
        manager.set_state_store(self.state_store());

        let mut request = AuthorizationRequest::new(redirect_uri)
            .with_client_name("torii-mcp")
            .with_scopes(oauth.scopes.clone());
        if let Some(client_id) = &oauth.client_id {
            request = request.with_preregistered_client(client_id.clone());
        }
        if let Some(secret) = &oauth.client_secret {
            request = request.with_client_secret(secret.clone());
        }
        if let Some(application_type) = &oauth.application_type {
            request = request.with_application_type(application_type.clone());
        }
        if let Some(challenge) = effective_challenge {
            request = request.with_challenge(challenge);
        }

        let mut state_machine = OAuthState::Unauthorized(manager);
        state_machine.start_authorization(request).await?;
        let mut url = state_machine.get_authorization_url().await?;
        if !oauth.extra_auth_params.is_empty() {
            let mut parsed = url::Url::parse(&url).map_err(|source| {
                AuthError::AuthorizationFailed(format!("invalid authorization url: {source}"))
            })?;
            {
                let mut pairs = parsed.query_pairs_mut();
                for (name, value) in &oauth.extra_auth_params {
                    pairs.append_pair(name, value);
                }
            }
            url = parsed.into();
        }

        if let Some(csrf_token) = extract_state_param(&url) {
            self.csrf_to_upstream
                .lock()
                .await
                .insert(csrf_token, upstream_id.to_string());
        }

        let flow = FlowState { state_machine };
        self.flows
            .lock()
            .await
            .insert(upstream_id.to_string(), flow);

        self.emit_event(
            "oauth_started",
            Some(upstream_id.to_string()),
            format!("authorization started for `{upstream_id}`"),
        );

        Ok(url)
    }

    #[doc = "Complete an authorization flow for an explicit upstream from its callback URL."]
    pub async fn complete_flow(
        &self,
        upstream_id: &str,
        callback_url: &str,
    ) -> Result<(), AuthError> {
        let mut flow = self.flows.lock().await.remove(upstream_id).ok_or_else(|| {
            AuthError::InternalError(format!("no pending flow for `{upstream_id}`"))
        })?;

        let result = flow.state_machine.handle_callback_url(callback_url).await;
        if let Ok(callback) = AuthorizationCallback::from_redirect_url(callback_url) {
            self.csrf_to_upstream
                .lock()
                .await
                .remove(&callback.csrf_token);
        }
        result?;

        let mut map = self.runtime.write().await;
        let entry = map.entry(upstream_id.to_string()).or_default();
        entry.needs_auth = false;
        entry.last_challenge = None;
        entry.last_error = None;
        if entry.status == "needs_auth" || entry.status.is_empty() {
            entry.status = "idle".to_string();
        }
        drop(map);

        self.emit_event(
            "oauth_completed",
            Some(upstream_id.to_string()),
            format!("authorization completed for `{upstream_id}`"),
        );
        Ok(())
    }

    #[doc = "Complete an authorization flow from an OAuth callback URL using its state token."]
    pub async fn complete_callback_url(&self, callback_url: &str) -> Result<String, AuthError> {
        let callback = AuthorizationCallback::from_redirect_url(callback_url)?;
        let upstream_id = self
            .csrf_to_upstream
            .lock()
            .await
            .remove(&callback.csrf_token)
            .ok_or_else(|| {
                AuthError::InternalError("unknown or expired OAuth state parameter".to_string())
            })?;
        self.complete_flow(&upstream_id, callback_url).await?;
        Ok(upstream_id)
    }

    #[doc = "Clear persisted credentials for an upstream."]
    pub async fn clear_credentials(&self, upstream_id: &str) -> Result<(), AuthError> {
        let _ = self.flows.lock().await.remove(upstream_id);
        self.csrf_to_upstream
            .lock()
            .await
            .retain(|_, value| value != upstream_id);
        self.credential_store(upstream_id).clear().await?;
        let mut map = self.runtime.write().await;
        if let Some(entry) = map.get_mut(upstream_id) {
            entry.needs_auth = true;
            entry.status = "needs_auth".to_string();
            entry.tools = 0;
        }
        drop(map);
        self.emit_event(
            "oauth_cleared",
            Some(upstream_id.to_string()),
            format!("cleared credentials for `{upstream_id}`"),
        );
        Ok(())
    }

    #[doc = "Return whether the upstream has persisted credentials."]
    pub async fn has_credentials(&self, upstream_id: &str) -> bool {
        matches!(self.credential_store(upstream_id).load().await, Ok(Some(_)))
    }
}

async fn manager_for(base_url: &str) -> Result<AuthorizationManager, AuthError> {
    AuthorizationManager::new_allowing_private_addresses(base_url).await
}

fn extract_state_param(authorization_url: &str) -> Option<String> {
    let parsed = url::Url::parse(authorization_url).ok()?;
    parsed
        .query_pairs()
        .find(|(key, _)| key == "state")
        .map(|(_, value)| value.into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::broadcast::error::TryRecvError;

    fn registry() -> AuthRegistry {
        let root = tempfile::tempdir().expect("tempdir").keep();
        AuthRegistry::new(ConfigDirs {
            root: root.clone(),
            auth: root.join("auth"),
            state: root.join("state"),
        })
    }

    #[tokio::test]
    async fn record_ready_only_emits_when_state_changes() {
        let registry = registry();
        let mut receiver = registry.subscribe();

        registry.record_ready("alpha", 2).await;
        assert_eq!(
            receiver.try_recv().expect("first event").kind,
            "upstream_ready"
        );

        registry.record_ready("alpha", 2).await;
        assert!(matches!(receiver.try_recv(), Err(TryRecvError::Empty)));

        registry.record_ready("alpha", 3).await;
        assert_eq!(
            receiver.try_recv().expect("changed event").kind,
            "upstream_ready"
        );
    }

    #[tokio::test]
    async fn record_error_only_emits_when_state_changes() {
        let registry = registry();
        let mut receiver = registry.subscribe();

        registry.record_error("alpha", "boom").await;
        assert_eq!(
            receiver.try_recv().expect("first event").kind,
            "upstream_error"
        );

        registry.record_error("alpha", "boom").await;
        assert!(matches!(receiver.try_recv(), Err(TryRecvError::Empty)));
    }
}
