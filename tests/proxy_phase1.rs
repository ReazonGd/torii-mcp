use std::collections::BTreeMap;
use std::sync::Arc;

use rmcp::model::{
    CallToolRequestParams, CallToolResult, ContentBlock, ListToolsResult, ServerCapabilities,
    ServerConfig as McpServerConfig,
};
use rmcp::service::ServiceExt;
use rmcp::{ServerHandler, transport::async_rw::AsyncRwTransport};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use toriilib::config::{
    Config, ExposeKind, IdentityConfig, ProxyConfig, ServerConfig, UpstreamConfig,
    UpstreamTransport,
};
use toriilib::mcp::handler::ToriiHandler;
use toriilib::mcp::session::Session;

#[derive(Clone)]
struct DummyServer {
    name: String,
    tool_name: String,
}

impl ServerHandler for DummyServer {
    fn get_info(&self) -> McpServerConfig {
        McpServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(rmcp::model::Implementation::new(self.name.clone(), "0.0.1"))
            .with_protocol_version(rmcp::model::ProtocolVersion::V_2025_11_25)
    }

    async fn list_tools(
        &self,
        _request: Option<rmcp::model::PaginatedRequestParams>,
        _context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<ListToolsResult, rmcp::ErrorData> {
        let tool = rmcp::model::Tool::new(
            self.tool_name.clone(),
            "dummy tool",
            Arc::new(serde_json::Map::new()),
        );
        Ok(ListToolsResult::with_all_items(vec![tool]))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<rmcp::model::CallToolResponse, rmcp::ErrorData> {
        let arg = request
            .arguments
            .as_ref()
            .and_then(|map| map.get("value"))
            .and_then(|value| value.as_str())
            .unwrap_or("none");
        Ok(rmcp::model::CallToolResponse::Complete(
            CallToolResult::success(vec![ContentBlock::text(format!(
                "{}:{arg}",
                self.tool_name
            ))]),
        ))
    }
}

async fn spawn_upstream(name: &str, tool_name: &str) -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let name = name.to_string();
    let tool_name = tool_name.to_string();
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let name = name.clone();
            let tool_name = tool_name.clone();
            tokio::spawn(async move {
                let (read, write) = tokio::io::split(stream);
                let transport = AsyncRwTransport::new_server(read, write);
                let service = DummyServer { name, tool_name };
                if let Ok(running) = service.serve(transport).await {
                    let _ = running.waiting().await;
                }
            });
        }
    });
    addr
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn aggregates_two_upstreams_and_routes_calls() {
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        let addr_a = spawn_upstream("alpha", "search").await;
        let addr_b = spawn_upstream("beta", "echo").await;

        let mut upstreams = BTreeMap::new();
        upstreams.insert(
            "alpha".to_string(),
            UpstreamConfig {
                transport: UpstreamTransport::Tcp,
                address: Some(addr_a),
                ..UpstreamConfig::default()
            },
        );
        upstreams.insert(
            "beta".to_string(),
            UpstreamConfig {
                transport: UpstreamTransport::Tcp,
                address: Some(addr_b),
                ..UpstreamConfig::default()
            },
        );

        let config = Arc::new(Config {
            torii: IdentityConfig::default(),
            server: ServerConfig::default(),
            upstreams,
            proxy: ProxyConfig::default(),
        });

        let session = Session::new(config.clone(), CancellationToken::new());
        let handler = ToriiHandler::new(
            session,
            config.torii.name.clone(),
            config.torii.instructions.clone(),
        );

        let (client_stream, server_stream) = tokio::io::duplex(64 * 1024);
        let (server_read, server_write) = tokio::io::split(server_stream);
        let server_transport = AsyncRwTransport::new_server(server_read, server_write);
        let (client_read, client_write) = tokio::io::split(client_stream);
        let client_transport = AsyncRwTransport::new_client(client_read, client_write);

        let server_fut = tokio::spawn(async move { handler.serve(server_transport).await });
        let client = ().serve(client_transport).await.expect("serve client");
        let server = server_fut
            .await
            .expect("server join")
            .expect("serve server");

        let tools = client.list_all_tools().await.expect("list tools");
        let names: Vec<String> = tools.into_iter().map(|t| t.name.to_string()).collect();
        assert!(names.contains(&"alpha__search".to_string()));
        assert!(names.contains(&"beta__echo".to_string()));

        let mut args = serde_json::Map::new();
        args.insert(
            "value".to_string(),
            serde_json::Value::String("ok".to_string()),
        );
        let mut request = CallToolRequestParams::new("alpha__search".to_string());
        request.arguments = Some(args);
        let result = client.call_tool(request).await.expect("call tool");

        let text = result
            .content
            .first()
            .and_then(|c| c.as_text())
            .map(|t| t.text.clone())
            .unwrap_or_default();
        assert_eq!(text, "search:ok");

        let err = client
            .call_tool(CallToolRequestParams::new("missing__tool".to_string()))
            .await
            .expect_err("unknown tool");
        let message = err.to_string();
        assert!(
            message.contains("unknown tool")
                || message.contains("invalid params")
                || message.contains("Invalid params")
        );

        client.cancel().await.expect("cancel client");
        server.cancel().await.expect("cancel server");
    })
    .await
    .expect("test timed out");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dummy_upstream_works() {
    let addr = spawn_upstream("alpha", "search").await;
    let stream = tokio::net::TcpStream::connect(addr).await.expect("connect");
    let (read, write) = tokio::io::split(stream);
    let transport = AsyncRwTransport::new_client(read, write);
    let client = ().serve(transport).await.expect("client serve");
    let tools = client.list_all_tools().await.expect("tools");
    assert_eq!(tools.len(), 1);
    client.cancel().await.expect("cancel");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_catalog_builds() {
    let addr_a = spawn_upstream("alpha", "search").await;
    let mut upstreams = BTreeMap::new();
    upstreams.insert(
        "alpha".to_string(),
        UpstreamConfig {
            transport: UpstreamTransport::Tcp,
            address: Some(addr_a),
            ..UpstreamConfig::default()
        },
    );
    let config = Arc::new(Config {
        torii: IdentityConfig::default(),
        server: ServerConfig::default(),
        upstreams,
        proxy: ProxyConfig::default(),
    });
    let session = Session::new(config.clone(), CancellationToken::new());
    let catalog = tokio::time::timeout(std::time::Duration::from_secs(10), session.catalog())
        .await
        .expect("catalog timeout")
        .expect("catalog");
    let names: Vec<String> = catalog
        .list_tools()
        .into_iter()
        .map(|t| t.name.to_string())
        .collect();
    assert!(names.contains(&"alpha__search".to_string()));
}

#[derive(Clone)]
struct DummyPromptServer;

impl ServerHandler for DummyPromptServer {
    fn get_info(&self) -> McpServerConfig {
        McpServerConfig::new(ServerCapabilities::builder().enable_prompts().build())
            .with_server_info(rmcp::model::Implementation::new("prompt", "0.0.1"))
            .with_protocol_version(rmcp::model::ProtocolVersion::V_2025_11_25)
    }

    async fn list_prompts(
        &self,
        _request: Option<rmcp::model::PaginatedRequestParams>,
        _context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<rmcp::model::ListPromptsResult, rmcp::ErrorData> {
        let prompt: rmcp::model::Prompt = serde_json::from_value(serde_json::json!({
            "name": "hello",
            "description": "hello prompt"
        }))
        .expect("prompt");
        Ok(rmcp::model::ListPromptsResult::with_all_items(vec![prompt]))
    }

    async fn get_prompt(
        &self,
        request: rmcp::model::GetPromptRequestParams,
        _context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<rmcp::model::GetPromptResponse, rmcp::ErrorData> {
        let name = request.name;
        let result: rmcp::model::GetPromptResult = serde_json::from_value(serde_json::json!({
            "description": "ok",
            "messages": [
                {"role": "user", "content": {"type": "text", "text": format!("hi {name}")}}
            ]
        }))
        .expect("prompt result");
        Ok(rmcp::model::GetPromptResponse::Complete(result))
    }
}

async fn spawn_prompt_upstream() -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let (read, write) = tokio::io::split(stream);
                let transport = AsyncRwTransport::new_server(read, write);
                if let Ok(running) = DummyPromptServer.serve(transport).await {
                    let _ = running.waiting().await;
                }
            });
        }
    });
    addr
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn aggregates_prompts() {
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        let addr = spawn_prompt_upstream().await;
        let mut upstreams = BTreeMap::new();
        upstreams.insert(
            "p".to_string(),
            UpstreamConfig {
                transport: UpstreamTransport::Tcp,
                address: Some(addr),
                expose: vec![ExposeKind::Prompts],
                ..UpstreamConfig::default()
            },
        );
        let config = Arc::new(Config {
            torii: IdentityConfig::default(),
            server: ServerConfig::default(),
            upstreams,
            proxy: ProxyConfig::default(),
        });
        let session = Session::new(config.clone(), CancellationToken::new());
        let handler = ToriiHandler::new(
            session,
            config.torii.name.clone(),
            config.torii.instructions.clone(),
        );
        let (client_stream, server_stream) = tokio::io::duplex(64 * 1024);
        let (server_read, server_write) = tokio::io::split(server_stream);
        let server_transport = AsyncRwTransport::new_server(server_read, server_write);
        let (client_read, client_write) = tokio::io::split(client_stream);
        let client_transport = AsyncRwTransport::new_client(client_read, client_write);
        let server_fut = tokio::spawn(async move { handler.serve(server_transport).await });
        let client = ().serve(client_transport).await.expect("serve client");
        let server = server_fut
            .await
            .expect("server join")
            .expect("serve server");

        let prompts = client.list_all_prompts().await.expect("list prompts");
        assert!(prompts.iter().any(|p| p.name == "p__hello"));

        let result = client
            .get_prompt(rmcp::model::GetPromptRequestParams::new("p__hello"))
            .await
            .expect("get prompt");
        assert_eq!(result.messages.len(), 1);

        client.cancel().await.expect("cancel client");
        server.cancel().await.expect("cancel server");
    })
    .await
    .expect("timeout");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stdio_child_upstream_works() {
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        let script = r#"
import sys, json
for line in sys.stdin:
    line=line.strip()
    if not line:
        continue
    msg=json.loads(line)
    method=msg.get("method")
    msg_id=msg.get("id")
    if method == "initialize":
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":msg_id,"result":{"protocolVersion":"2025-11-25","capabilities":{"tools":{}},"serverInfo":{"name":"dummy-stdio","version":"0.0.1"}}}) + "\n")
        sys.stdout.flush()
    elif method == "notifications/initialized":
        pass
    elif method == "tools/list":
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":msg_id,"result":{"tools":[{"name":"ping","description":"Ping","inputSchema":{"type":"object","properties":{"name":{"type":"string"}}}}]}}) + "\n")
        sys.stdout.flush()
    elif method == "tools/call":
        name=(msg.get("params") or {}).get("arguments",{}).get("name","world")
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":msg_id,"result":{"content":[{"type":"text","text":f"pong:{name}"}]}}) + "\n")
        sys.stdout.flush()
    elif msg_id is not None:
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":msg_id,"error":{"code":-32601,"message":"not found"}}) + "\n")
        sys.stdout.flush()
"#;
        let dir = std::env::temp_dir().join(format!("torii-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let script_path = dir.join("dummy_stdio.py");
        std::fs::write(&script_path, script).expect("write script");

        let mut upstreams = BTreeMap::new();
        upstreams.insert(
            "child".to_string(),
            UpstreamConfig {
                transport: UpstreamTransport::Stdio,
                command: Some("python3".to_string()),
                args: vec!["-u".to_string(), script_path.display().to_string()],
                ..UpstreamConfig::default()
            },
        );
        let config = Arc::new(Config {
            torii: IdentityConfig::default(),
            server: ServerConfig::default(),
            upstreams,
            proxy: ProxyConfig::default(),
        });
        let session = Session::new(config.clone(), CancellationToken::new());
        let handler = ToriiHandler::new(
            session,
            config.torii.name.clone(),
            config.torii.instructions.clone(),
        );
        let (client_stream, server_stream) = tokio::io::duplex(64 * 1024);
        let (server_read, server_write) = tokio::io::split(server_stream);
        let server_transport = AsyncRwTransport::new_server(server_read, server_write);
        let (client_read, client_write) = tokio::io::split(client_stream);
        let client_transport = AsyncRwTransport::new_client(client_read, client_write);
        let server_fut = tokio::spawn(async move { handler.serve(server_transport).await });
        let client = ().serve(client_transport).await.expect("serve client");
        let server = server_fut
            .await
            .expect("server join")
            .expect("serve server");

        let tools = client.list_all_tools().await.expect("list tools");
        assert!(tools.iter().any(|tool| tool.name.as_ref() == "child__ping"));

        let mut request = rmcp::model::CallToolRequestParams::new("child__ping".to_string());
        request.arguments = serde_json::json!({"name":"torii"}).as_object().cloned();
        let result = client.call_tool(request).await.expect("call");
        let text = result.content[0]
            .as_text()
            .map(|t| t.text.as_str())
            .expect("text");
        assert_eq!(text, "pong:torii");

        client.cancel().await.expect("cancel client");
        server.cancel().await.expect("cancel server");
        let _ = std::fs::remove_dir_all(&dir);
    })
    .await
    .expect("timeout");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sessions_are_isolated() {
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        let addr = spawn_upstream("alpha", "search").await;
        let mut upstreams = BTreeMap::new();
        upstreams.insert(
            "alpha".to_string(),
            UpstreamConfig {
                transport: UpstreamTransport::Tcp,
                address: Some(addr),
                ..UpstreamConfig::default()
            },
        );
        let config = Arc::new(Config {
            torii: IdentityConfig::default(),
            server: ServerConfig::default(),
            upstreams,
            proxy: ProxyConfig::default(),
        });

        let s1 = Session::new(config.clone(), CancellationToken::new());
        let s2 = Session::new(config.clone(), CancellationToken::new());
        let c1 = s1.catalog().await.expect("catalog 1");
        let c2 = s2.catalog().await.expect("catalog 2");
        assert!(c1.get_tool("alpha__search").is_some());
        assert!(c2.get_tool("alpha__search").is_some());
        assert!(!Arc::ptr_eq(&c1, &c2));
    })
    .await
    .expect("timeout");
}
