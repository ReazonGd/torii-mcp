use std::borrow::Cow;
use std::sync::Arc;

use rmcp::ErrorData as McpError;
use rmcp::ServerHandler;
use rmcp::model::{
    CallToolRequestParams, CompleteRequestParams, CompleteResult, GetPromptRequestParams,
    Implementation, InitializeRequestParams, InitializeResult, ListPromptsResult,
    ListResourceTemplatesResult, ListResourcesResult, ListToolsResult, PaginatedRequestParams,
    ProtocolVersion, ReadResourceRequestParams, ServerCapabilities, SubscribeRequestParams, Tool,
    UnsubscribeRequestParams,
};
use rmcp::service::{RequestContext, RoleServer};

use crate::config::ToolMode;

use super::error::ProxyError;
use super::meta;
use super::session::Session;

#[doc = "Downstream MCP server handler backed by a proxy session."]
#[derive(Clone)]
pub struct ToriiHandler {
    session: Arc<Session>,
    server_name: String,
    instructions: Option<String>,
}

impl ToriiHandler {
    #[doc = "Create a handler for a downstream session."]
    pub fn new(session: Arc<Session>, server_name: String, instructions: Option<String>) -> Self {
        Self {
            session,
            server_name,
            instructions,
        }
    }

    fn server_info(&self) -> InitializeResult {
        let mut capabilities = ServerCapabilities::builder()
            .enable_tools()
            .enable_prompts()
            .enable_prompts_list_changed()
            .enable_resources()
            .enable_resources_list_changed()
            .enable_completions();
        if self.session.tool_mode() == ToolMode::Direct {
            capabilities = capabilities.enable_tool_list_changed();
        }
        let mut info = InitializeResult::new(capabilities.build())
            .with_server_info(Implementation::new(
                self.server_name.clone(),
                env!("CARGO_PKG_VERSION").to_string(),
            ))
            .with_protocol_version(ProtocolVersion::V_2025_11_25);

        if let Some(instructions) = &self.instructions {
            info = info.with_instructions(instructions.clone());
        }
        info
    }

    async fn forward_tool_call(
        &self,
        request: CallToolRequestParams,
        context: &RequestContext<RoleServer>,
    ) -> std::result::Result<rmcp::model::CallToolResponse, McpError> {
        let catalog = match self.session.tool_mode() {
            ToolMode::Direct => self.session.catalog().await.map_err(ProxyError::into_mcp)?,
            ToolMode::Meta => self
                .session
                .catalog_for_discovery()
                .await
                .map_err(ProxyError::into_mcp)?,
        };
        let exposed_name = request.name.to_string();
        let route = catalog.get_tool(&exposed_name).ok_or_else(|| {
            ProxyError::UnknownTool {
                name: exposed_name.clone(),
            }
            .into_mcp()
        })?;

        let mut forwarded = request;
        forwarded.name = route.original_name.clone().into();

        let mut meta = forwarded.meta.take().unwrap_or_default();
        if meta.get_progress_token().is_none()
            && let Some(token) = context.meta.get_progress_token()
        {
            meta.set_progress_token(token);
        }
        if meta.get_progress_token().is_some() || !meta.0.is_empty() {
            forwarded.meta = Some(meta);
        }

        let ct = context.ct.clone();
        for attempt in 0..2 {
            let upstream = self
                .session
                .upstream(&route.upstream_id)
                .await
                .map_err(ProxyError::into_mcp)?;
            let result = tokio::select! {
                _ = ct.cancelled() => Err(ProxyError::Cancelled),
                result = upstream.call_tool(forwarded.clone(), ct.clone()) => result,
            };
            match result {
                Ok(response) => return Ok(response),
                Err(error) if attempt == 0 && is_transport_closed(&error) => {
                    self.session.remove_upstream(&route.upstream_id).await;
                    self.session.invalidate_catalog();
                    continue;
                }
                Err(error) => {
                    self.session
                        .handle_upstream_error(&route.upstream_id, &error)
                        .await;
                    return Err(error.into_mcp());
                }
            }
        }

        Err(McpError::internal_error(
            "tool call retry exhausted".to_string(),
            None,
        ))
    }
}

impl ServerHandler for ToriiHandler {
    fn get_info(&self) -> InitializeResult {
        self.server_info()
    }

    fn supported_protocol_versions(&self) -> Cow<'static, [ProtocolVersion]> {
        Cow::Borrowed(ProtocolVersion::known_up_to(&ProtocolVersion::V_2025_11_25))
    }

    async fn initialize(
        &self,
        request: InitializeRequestParams,
        context: RequestContext<RoleServer>,
    ) -> std::result::Result<InitializeResult, McpError> {
        context.peer.set_peer_info(request.clone());
        self.session.set_downstream_info(request.clone());
        self.session.set_downstream_peer(context.peer.clone());
        self.negotiate_initialize(&request)
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> std::result::Result<ListToolsResult, McpError> {
        self.session.touch();
        match self.session.tool_mode() {
            ToolMode::Direct => {
                let catalog = self.session.catalog().await.map_err(ProxyError::into_mcp)?;
                Ok(ListToolsResult::with_all_items(catalog.list_tools()))
            }
            ToolMode::Meta => Ok(ListToolsResult::with_all_items(meta::list_meta_tools())),
        }
    }

    fn get_tool(&self, name: &str) -> Option<Tool> {
        match self.session.tool_mode() {
            ToolMode::Direct => {
                let catalog = self.session.catalog_snapshot()?;
                catalog.get_tool(name).map(|route| route.tool.clone())
            }
            ToolMode::Meta => meta::get_meta_tool(name),
        }
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> std::result::Result<rmcp::model::CallToolResponse, McpError> {
        self.session.touch();
        match self.session.tool_mode() {
            ToolMode::Direct => self.forward_tool_call(request, &context).await,
            ToolMode::Meta => {
                let tool_name = request.name.as_ref();
                match tool_name {
                    meta::SEARCH_TOOLS_NAME => {
                        let catalog = self
                            .session
                            .catalog_for_discovery()
                            .await
                            .map_err(ProxyError::into_mcp)?;
                        meta::execute_search_tools(&catalog, request.arguments.as_ref())
                            .map(Into::into)
                    }
                    meta::DESCRIBE_TOOL_NAME => {
                        let catalog = self
                            .session
                            .catalog_for_discovery()
                            .await
                            .map_err(ProxyError::into_mcp)?;
                        meta::execute_describe_tool(&catalog, request.arguments.as_ref())
                            .map(Into::into)
                    }
                    meta::CALL_READ_TOOL_NAME => {
                        let (target_name, target_args) =
                            meta::parse_call_tool_args(request.arguments.as_ref())?;
                        let catalog = self
                            .session
                            .catalog_for_discovery()
                            .await
                            .map_err(ProxyError::into_mcp)?;
                        meta::validate_read_only_target(&catalog, &target_name)?;
                        let mut target_request = CallToolRequestParams::new(target_name);
                        target_request.arguments = target_args;
                        target_request.meta = request.meta;
                        self.forward_tool_call(target_request, &context).await
                    }
                    meta::CALL_TOOL_NAME => {
                        let (target_name, target_args) =
                            meta::parse_call_tool_args(request.arguments.as_ref())?;
                        let mut target_request = CallToolRequestParams::new(target_name);
                        target_request.arguments = target_args;
                        target_request.meta = request.meta;
                        self.forward_tool_call(target_request, &context).await
                    }
                    _ => Err(ProxyError::UnknownTool {
                        name: tool_name.to_string(),
                    }
                    .into_mcp()),
                }
            }
        }
    }

    async fn list_prompts(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> std::result::Result<ListPromptsResult, McpError> {
        let catalog = self.session.catalog().await.map_err(ProxyError::into_mcp)?;
        Ok(ListPromptsResult::with_all_items(catalog.list_prompts()))
    }

    async fn get_prompt(
        &self,
        request: GetPromptRequestParams,
        context: RequestContext<RoleServer>,
    ) -> std::result::Result<rmcp::model::GetPromptResponse, McpError> {
        let catalog = self.session.catalog().await.map_err(ProxyError::into_mcp)?;
        let exposed_name = request.name.clone();
        let route = catalog.get_prompt(&exposed_name).ok_or_else(|| {
            McpError::invalid_params(format!("unknown prompt `{exposed_name}`"), None)
        })?;
        let upstream = self
            .session
            .upstream(&route.upstream_id)
            .await
            .map_err(ProxyError::into_mcp)?;
        let mut forwarded = request;
        forwarded.name = route.original_name.clone();
        let result = upstream.get_prompt(forwarded, context.ct.clone()).await;
        match result {
            Ok(value) => Ok(rmcp::model::GetPromptResponse::Complete(value)),
            Err(error) => {
                self.session
                    .handle_upstream_error(&route.upstream_id, &error)
                    .await;
                Err(error.into_mcp())
            }
        }
    }

    async fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> std::result::Result<ListResourcesResult, McpError> {
        let catalog = self.session.catalog().await.map_err(ProxyError::into_mcp)?;
        Ok(ListResourcesResult::with_all_items(
            catalog.list_resources(),
        ))
    }

    async fn list_resource_templates(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> std::result::Result<ListResourceTemplatesResult, McpError> {
        let catalog = self.session.catalog().await.map_err(ProxyError::into_mcp)?;
        Ok(ListResourceTemplatesResult::with_all_items(
            catalog.list_resource_templates(),
        ))
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        context: RequestContext<RoleServer>,
    ) -> std::result::Result<rmcp::model::ReadResourceResponse, McpError> {
        self.session.touch();
        let catalog = self.session.catalog().await.map_err(ProxyError::into_mcp)?;
        let uri = request.uri.clone();
        let (upstream_id, original_uri) = if let Some(route) = catalog.get_resource(&uri) {
            (route.upstream_id.clone(), route.original_uri.clone())
        } else if let Some(route) = catalog.match_resource_template(&uri) {
            (route.upstream_id.clone(), uri.clone())
        } else {
            return Err(McpError::invalid_params(
                format!("unknown resource `{uri}`"),
                None,
            ));
        };
        let upstream = self
            .session
            .upstream(&upstream_id)
            .await
            .map_err(ProxyError::into_mcp)?;
        let mut forwarded = request;
        forwarded.uri = original_uri;
        let result = upstream.read_resource(forwarded, context.ct.clone()).await;
        match result {
            Ok(value) => Ok(rmcp::model::ReadResourceResponse::Complete(value)),
            Err(error) => {
                self.session
                    .handle_upstream_error(&upstream_id, &error)
                    .await;
                Err(error.into_mcp())
            }
        }
    }

    async fn complete(
        &self,
        request: CompleteRequestParams,
        context: RequestContext<RoleServer>,
    ) -> std::result::Result<CompleteResult, McpError> {
        let catalog = self.session.catalog().await.map_err(ProxyError::into_mcp)?;
        let mut forwarded = request;
        match &mut forwarded.r#ref {
            rmcp::model::Reference::Prompt(prompt) => {
                let route = catalog.get_prompt(&prompt.name).ok_or_else(|| {
                    McpError::invalid_params(format!("unknown prompt `{}`", prompt.name), None)
                })?;
                let original = route.original_name.clone();
                let upstream_id = route.upstream_id.clone();
                prompt.name = original;
                let upstream = self
                    .session
                    .upstream(&upstream_id)
                    .await
                    .map_err(ProxyError::into_mcp)?;
                let result = upstream.complete(forwarded, context.ct.clone()).await;
                match result {
                    Ok(value) => Ok(value),
                    Err(error) => {
                        self.session
                            .handle_upstream_error(&upstream_id, &error)
                            .await;
                        Err(error.into_mcp())
                    }
                }
            }
            rmcp::model::Reference::Resource(template) => {
                let route = catalog
                    .get_resource_template(&template.uri)
                    .ok_or_else(|| {
                        McpError::invalid_params(
                            format!("unknown resource template `{}`", template.uri),
                            None,
                        )
                    })?;
                let original = route.original_uri_template.clone();
                let upstream_id = route.upstream_id.clone();
                template.uri = original;
                let upstream = self
                    .session
                    .upstream(&upstream_id)
                    .await
                    .map_err(ProxyError::into_mcp)?;
                let result = upstream.complete(forwarded, context.ct.clone()).await;
                match result {
                    Ok(value) => Ok(value),
                    Err(error) => {
                        self.session
                            .handle_upstream_error(&upstream_id, &error)
                            .await;
                        Err(error.into_mcp())
                    }
                }
            }
            _ => Err(McpError::invalid_params(
                "unsupported completion reference type".to_string(),
                None,
            )),
        }
    }

    async fn subscribe(
        &self,
        request: SubscribeRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> std::result::Result<(), McpError> {
        self.session.touch();
        let catalog = self.session.catalog().await.map_err(ProxyError::into_mcp)?;
        let uri = request.uri.clone();
        let (upstream_id, original_uri) = if let Some(route) = catalog.get_resource(&uri) {
            (route.upstream_id.clone(), route.original_uri.clone())
        } else if let Some(route) = catalog.match_resource_template(&uri) {
            (route.upstream_id.clone(), uri.clone())
        } else {
            return Err(McpError::invalid_params(
                format!("unknown resource `{uri}`"),
                None,
            ));
        };
        let upstream = self
            .session
            .upstream(&upstream_id)
            .await
            .map_err(ProxyError::into_mcp)?;
        let mut forwarded = request;
        forwarded.uri = original_uri;
        #[allow(deprecated)]
        upstream
            .peer()
            .subscribe(forwarded)
            .await
            .map_err(|source| {
                ProxyError::Upstream {
                    upstream: upstream_id,
                    source,
                }
                .into_mcp()
            })
    }

    async fn unsubscribe(
        &self,
        request: UnsubscribeRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> std::result::Result<(), McpError> {
        self.session.touch();
        let catalog = self.session.catalog().await.map_err(ProxyError::into_mcp)?;
        let uri = request.uri.clone();
        let (upstream_id, original_uri) = if let Some(route) = catalog.get_resource(&uri) {
            (route.upstream_id.clone(), route.original_uri.clone())
        } else if let Some(route) = catalog.match_resource_template(&uri) {
            (route.upstream_id.clone(), uri.clone())
        } else {
            return Err(McpError::invalid_params(
                format!("unknown resource `{uri}`"),
                None,
            ));
        };
        let upstream = self
            .session
            .upstream(&upstream_id)
            .await
            .map_err(ProxyError::into_mcp)?;
        let mut forwarded = request;
        forwarded.uri = original_uri;
        #[allow(deprecated)]
        upstream
            .peer()
            .unsubscribe(forwarded)
            .await
            .map_err(|source| {
                ProxyError::Upstream {
                    upstream: upstream_id,
                    source,
                }
                .into_mcp()
            })
    }

    fn on_initialized(
        &self,
        _context: rmcp::service::NotificationContext<RoleServer>,
    ) -> impl std::future::Future<Output = ()> + Send + '_ {
        self.session.touch();
        self.session.warm_up_eager();
        std::future::ready(())
    }
}

fn is_transport_closed(error: &ProxyError) -> bool {
    matches!(
        error,
        ProxyError::Upstream {
            source: rmcp::service::ServiceError::TransportClosed
                | rmcp::service::ServiceError::TransportSend(_),
            ..
        }
    )
}
