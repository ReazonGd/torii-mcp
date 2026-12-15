use std::sync::Arc;
use std::time::Duration;

use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CompleteRequestParams, CompleteResult,
    GetPromptRequestParams, GetPromptResult, InitializeRequestParams, PaginatedRequestParams,
    ProtocolVersion, ReadResourceRequestParams, ReadResourceResult, Resource, ResourceTemplate,
};
use rmcp::service::{Peer, RoleClient, RunningService};

#[doc = "Client handler used by upstream connections."]
#[derive(Clone)]
pub struct UpstreamClientHandler {
    info: InitializeRequestParams,
}

impl UpstreamClientHandler {
    #[doc = "Create an upstream client handler with the given handshake info."]
    pub fn new(info: InitializeRequestParams) -> Self {
        Self { info }
    }
}

impl rmcp::handler::client::ClientHandler for UpstreamClientHandler {
    fn get_info(&self) -> InitializeRequestParams {
        self.info.clone()
    }
}
use tokio::sync::{Mutex, Semaphore};
use tokio_util::sync::CancellationToken;

use crate::config::UpstreamConfig;

use super::error::{ProxyError, Result};

#[doc = "Live connection to one upstream MCP server."]
pub struct UpstreamConnection<H = UpstreamClientHandler>
where
    H: rmcp::service::Service<RoleClient> + Send + Sync + 'static,
{
    id: String,
    peer: Peer<RoleClient>,
    running: Mutex<Option<RunningService<RoleClient, H>>>,
    semaphore: Arc<Semaphore>,
    request_timeout: Duration,
}

impl<H> UpstreamConnection<H>
where
    H: rmcp::service::Service<RoleClient> + Send + Sync + 'static,
{
    #[doc = "Create a connection wrapper from a running upstream service."]
    pub fn new(
        id: String,
        running: RunningService<RoleClient, H>,
        config: &UpstreamConfig,
    ) -> Self {
        let peer = running.peer().clone();
        let max = config.max_concurrent_requests.max(1);
        Self {
            id,
            peer,
            running: Mutex::new(Some(running)),
            semaphore: Arc::new(Semaphore::new(max)),
            request_timeout: Duration::from_secs(config.request_timeout_secs.max(1)),
        }
    }

    #[doc = "Return the upstream identifier."]
    pub fn id(&self) -> &str {
        &self.id
    }

    #[doc = "Return the cloned peer handle."]
    pub fn peer(&self) -> Peer<RoleClient> {
        self.peer.clone()
    }

    #[doc = "Return whether the upstream transport is closed."]
    pub fn is_closed(&self) -> bool {
        self.peer.is_transport_closed()
    }

    #[doc = "List all tools exposed by the upstream."]
    pub async fn list_all_tools(&self) -> Result<Vec<rmcp::model::Tool>> {
        let _permit = self.acquire().await?;
        let fut =
            async {
                let mut all = Vec::new();
                let mut cursor: Option<String> = None;
                loop {
                    let params = cursor.clone().map(|value| {
                        serde_json::from_value::<PaginatedRequestParams>(serde_json::json!({
                            "cursor": value
                        }))
                        .expect("valid paginated request params")
                    });
                    let result = self.peer.list_tools(params).await.map_err(|source| {
                        ProxyError::Upstream {
                            upstream: self.id.clone(),
                            source,
                        }
                    })?;
                    all.extend(result.tools);
                    cursor = result.next_cursor.clone();
                    if cursor.is_none() {
                        break;
                    }
                }
                Ok::<_, ProxyError>(all)
            };

        tokio::time::timeout(self.request_timeout, fut)
            .await
            .map_err(|_| ProxyError::Timeout {
                operation: format!("upstream `{}` tools/list", self.id),
                timeout_secs: self.request_timeout.as_secs().max(1),
            })?
    }

    #[doc = "Call a tool on the upstream, forwarding the original request parameters."]
    pub async fn call_tool(
        &self,
        params: CallToolRequestParams,
        ct: CancellationToken,
    ) -> Result<CallToolResponse> {
        let _permit = self.acquire().await?;
        let peer = self.peer.clone();
        let upstream = self.id.clone();

        let request = async move {
            peer.call_tool_once(params)
                .await
                .map_err(|source| ProxyError::Upstream { upstream, source })
        };

        tokio::select! {
            _ = ct.cancelled() => Err(ProxyError::Cancelled),
            result = tokio::time::timeout(self.request_timeout, request) => {
                result.map_err(|_| ProxyError::Timeout {
                    operation: format!("upstream `{}` tools/call", self.id),
                    timeout_secs: self.request_timeout.as_secs().max(1),
                })?
            }
        }
    }

    #[doc = "List all prompts exposed by the upstream."]
    pub async fn list_all_prompts(&self) -> Result<Vec<rmcp::model::Prompt>> {
        let _permit = self.acquire().await?;
        let fut = async {
            let mut all = Vec::new();
            let mut cursor: Option<String> = None;
            loop {
                let params = cursor.clone().map(|value| {
                    serde_json::from_value::<PaginatedRequestParams>(serde_json::json!({
                        "cursor": value
                    }))
                    .expect("valid paginated request params")
                });
                let result = self.peer.list_prompts(params).await.map_err(|source| {
                    ProxyError::Upstream {
                        upstream: self.id.clone(),
                        source,
                    }
                })?;
                all.extend(result.prompts);
                cursor = result.next_cursor.clone();
                if cursor.is_none() {
                    break;
                }
            }
            Ok::<_, ProxyError>(all)
        };
        tokio::time::timeout(self.request_timeout, fut)
            .await
            .map_err(|_| ProxyError::Timeout {
                operation: format!("upstream `{}` prompts/list", self.id),
                timeout_secs: self.request_timeout.as_secs().max(1),
            })?
    }

    #[doc = "List all resources exposed by the upstream."]
    pub async fn list_all_resources(&self) -> Result<Vec<Resource>> {
        let _permit = self.acquire().await?;
        let fut = async {
            let mut all = Vec::new();
            let mut cursor: Option<String> = None;
            loop {
                let params = cursor.clone().map(|value| {
                    serde_json::from_value::<PaginatedRequestParams>(serde_json::json!({
                        "cursor": value
                    }))
                    .expect("valid paginated request params")
                });
                let result = self.peer.list_resources(params).await.map_err(|source| {
                    ProxyError::Upstream {
                        upstream: self.id.clone(),
                        source,
                    }
                })?;
                all.extend(result.resources);
                cursor = result.next_cursor.clone();
                if cursor.is_none() {
                    break;
                }
            }
            Ok::<_, ProxyError>(all)
        };
        tokio::time::timeout(self.request_timeout, fut)
            .await
            .map_err(|_| ProxyError::Timeout {
                operation: format!("upstream `{}` resources/list", self.id),
                timeout_secs: self.request_timeout.as_secs().max(1),
            })?
    }

    #[doc = "List all resource templates exposed by the upstream."]
    pub async fn list_all_resource_templates(&self) -> Result<Vec<ResourceTemplate>> {
        let _permit = self.acquire().await?;
        let fut = async {
            let mut all = Vec::new();
            let mut cursor: Option<String> = None;
            loop {
                let params = cursor.clone().map(|value| {
                    serde_json::from_value::<PaginatedRequestParams>(serde_json::json!({
                        "cursor": value
                    }))
                    .expect("valid paginated request params")
                });
                let result = self
                    .peer
                    .list_resource_templates(params)
                    .await
                    .map_err(|source| ProxyError::Upstream {
                        upstream: self.id.clone(),
                        source,
                    })?;
                all.extend(result.resource_templates);
                cursor = result.next_cursor.clone();
                if cursor.is_none() {
                    break;
                }
            }
            Ok::<_, ProxyError>(all)
        };
        tokio::time::timeout(self.request_timeout, fut)
            .await
            .map_err(|_| ProxyError::Timeout {
                operation: format!("upstream `{}` resources/templates/list", self.id),
                timeout_secs: self.request_timeout.as_secs().max(1),
            })?
    }

    #[doc = "Get a prompt from the upstream."]
    pub async fn get_prompt(
        &self,
        params: GetPromptRequestParams,
        ct: CancellationToken,
    ) -> Result<GetPromptResult> {
        let _permit = self.acquire().await?;
        let peer = self.peer.clone();
        let upstream = self.id.clone();
        let request = async move {
            peer.get_prompt(params)
                .await
                .map_err(|source| ProxyError::Upstream { upstream, source })
        };
        tokio::select! {
            _ = ct.cancelled() => Err(ProxyError::Cancelled),
            result = tokio::time::timeout(self.request_timeout, request) => {
                result.map_err(|_| ProxyError::Timeout {
                    operation: format!("upstream `{}` prompts/get", self.id),
                    timeout_secs: self.request_timeout.as_secs().max(1),
                })?
            }
        }
    }

    #[doc = "Read a resource from the upstream."]
    pub async fn read_resource(
        &self,
        params: ReadResourceRequestParams,
        ct: CancellationToken,
    ) -> Result<ReadResourceResult> {
        let _permit = self.acquire().await?;
        let peer = self.peer.clone();
        let upstream = self.id.clone();
        let request = async move {
            peer.read_resource(params)
                .await
                .map_err(|source| ProxyError::Upstream { upstream, source })
        };
        tokio::select! {
            _ = ct.cancelled() => Err(ProxyError::Cancelled),
            result = tokio::time::timeout(self.request_timeout, request) => {
                result.map_err(|_| ProxyError::Timeout {
                    operation: format!("upstream `{}` resources/read", self.id),
                    timeout_secs: self.request_timeout.as_secs().max(1),
                })?
            }
        }
    }

    #[doc = "Complete an argument using the upstream."]
    pub async fn complete(
        &self,
        params: CompleteRequestParams,
        ct: CancellationToken,
    ) -> Result<CompleteResult> {
        let _permit = self.acquire().await?;
        let peer = self.peer.clone();
        let upstream = self.id.clone();
        let request = async move {
            peer.complete(params)
                .await
                .map_err(|source| ProxyError::Upstream { upstream, source })
        };
        tokio::select! {
            _ = ct.cancelled() => Err(ProxyError::Cancelled),
            result = tokio::time::timeout(self.request_timeout, request) => {
                result.map_err(|_| ProxyError::Timeout {
                    operation: format!("upstream `{}` completion/complete", self.id),
                    timeout_secs: self.request_timeout.as_secs().max(1),
                })?
            }
        }
    }

    #[doc = "Close the upstream service."]
    pub async fn close(&self) {
        let mut guard = self.running.lock().await;
        if let Some(mut running) = guard.take() {
            let _ = running.close().await;
        }
    }

    async fn acquire(&self) -> Result<tokio::sync::OwnedSemaphorePermit> {
        self.semaphore
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| ProxyError::UpstreamUnavailable {
                upstream: self.id.clone(),
                message: "request semaphore closed".to_string(),
            })
    }
}

#[doc = "Information needed to build an upstream client handshake."]
pub fn client_info(
    downstream: Option<&InitializeRequestParams>,
    server_name: &str,
) -> InitializeRequestParams {
    let capabilities = downstream
        .map(|params| params.capabilities.clone())
        .unwrap_or_default();

    let requested = downstream
        .map(|params| params.protocol_version.clone())
        .unwrap_or(ProtocolVersion::V_2025_11_25);
    let protocol_version =
        if requested.has_initialize() && requested <= ProtocolVersion::V_2025_11_25 {
            requested
        } else {
            ProtocolVersion::V_2025_11_25
        };

    let implementation = downstream
        .map(|params| params.client_info.clone())
        .unwrap_or_else(|| {
            rmcp::model::Implementation::new(
                server_name.to_string(),
                env!("CARGO_PKG_VERSION").to_string(),
            )
        });

    InitializeRequestParams::new(capabilities, implementation)
        .with_protocol_version(protocol_version)
}
