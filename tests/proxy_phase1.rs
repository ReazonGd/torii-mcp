use std::collections::BTreeMap;
use std::sync::Arc;

use axum::{
    extract::{Path, State},
    http::StatusCode,
};
use rmcp::model::{
    CallToolRequestParams, CallToolResult, ContentBlock, ListToolsResult, ServerCapabilities,
    ServerConfig as McpServerConfig,
};
use rmcp::service::ServiceExt;
use rmcp::{ServerHandler, transport::async_rw::AsyncRwTransport};
use tokio::net::TcpListener;
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;
use toriilib::auth::outbound::AuthRegistry;
use toriilib::config::{
    Config, ConfigDirs, ExposeKind, IdentityConfig, ProxyConfig, ServerConfig, UpstreamConfig,
    UpstreamTransport,
};
use toriilib::mcp::catalog::Catalog;
use toriilib::mcp::handler::ToriiHandler;
use toriilib::mcp::session::{Session, SessionRegistry};
use toriilib::routes::api::{ApiState, catalog, reconnect};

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

#[derive(Clone)]
struct TwoToolServer;

impl ServerHandler for TwoToolServer {
    fn get_info(&self) -> McpServerConfig {
        McpServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(rmcp::model::Implementation::new(
                "two-tools".to_string(),
                "0.0.1",
            ))
            .with_protocol_version(rmcp::model::ProtocolVersion::V_2025_11_25)
    }

    async fn list_tools(
        &self,
        _request: Option<rmcp::model::PaginatedRequestParams>,
        _context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<ListToolsResult, rmcp::ErrorData> {
        let tools = vec![
            rmcp::model::Tool::new(
                "first".to_string(),
                "first tool",
                Arc::new(serde_json::Map::new()),
            ),
            rmcp::model::Tool::new(
                "second".to_string(),
                "second tool",
                Arc::new(serde_json::Map::new()),
            ),
        ];
        Ok(ListToolsResult::with_all_items(tools))
    }

    async fn call_tool(
        &self,
        _request: CallToolRequestParams,
        _context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<rmcp::model::CallToolResponse, rmcp::ErrorData> {
        Ok(rmcp::model::CallToolResponse::Complete(
            CallToolResult::success(vec![ContentBlock::text("ok".to_string())]),
        ))
    }
}

async fn spawn_two_tool_upstream() -> std::net::SocketAddr {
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
                if let Ok(running) = TwoToolServer.serve(transport).await {
                    let _ = running.waiting().await;
                }
            });
        }
    });
    addr
}

fn api_state(config: Arc<Config>) -> ApiState {
    let dir = tempfile::tempdir().expect("tempdir");
    let dirs = ConfigDirs {
        root: dir.path().to_path_buf(),
        auth: dir.path().join("auth"),
        state: dir.path().join("state"),
    };
    ApiState {
        config,
        jwt: None,
        auth: AuthRegistry::new(dirs),
        sessions: SessionRegistry::default(),
        catalog_cache: Arc::new(RwLock::new(None::<Arc<Catalog>>)),
    }
}

fn config_for(addr: std::net::SocketAddr) -> Arc<Config> {
    let mut upstreams = BTreeMap::new();
    upstreams.insert(
        "alpha".to_string(),
        UpstreamConfig {
            transport: UpstreamTransport::Tcp,
            address: Some(addr),
            ..UpstreamConfig::default()
        },
    );
    Arc::new(Config {
        torii: IdentityConfig::default(),
        server: ServerConfig::default(),
        upstreams,
        proxy: ProxyConfig::default(),
    })
}

async fn catalog_names(state: ApiState) -> Vec<String> {
    let response = catalog(State(state)).await;
    let value = serde_json::to_value(response.0).expect("catalog json");
    value["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .map(|tool| {
            tool["exposed_name"]
                .as_str()
                .expect("exposed name")
                .to_string()
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reconnect_refreshes_console_catalog_without_active_session() {
    tokio::time::timeout(std::time::Duration::from_secs(15), async {
        let addr = spawn_two_tool_upstream().await;
        let mut state = api_state(config_for(addr));

        let response = reconnect(State(state.clone()), Path("alpha".to_string())).await;
        assert_eq!(response.status(), StatusCode::OK);

        let mut names = catalog_names(state.clone()).await;
        names.sort();
        assert_eq!(names, vec!["alpha__first", "alpha__second"]);

        let second_addr = spawn_upstream("alpha", "first").await;
        state.config = config_for(second_addr);
        let response = reconnect(State(state.clone()), Path("alpha".to_string())).await;
        assert_eq!(response.status(), StatusCode::OK);

        let names = catalog_names(state).await;
        assert_eq!(names, vec!["alpha__first"]);
    })
    .await
    .expect("timeout");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reconnect_rebuilds_active_session_catalog() {
    tokio::time::timeout(std::time::Duration::from_secs(15), async {
        let addr = spawn_two_tool_upstream().await;
        let config = config_for(addr);
        let state = api_state(config.clone());
        let session = Session::new(config, CancellationToken::new());
        state.sessions.register(session.clone());

        let response = reconnect(State(state.clone()), Path("alpha".to_string())).await;
        assert_eq!(response.status(), StatusCode::OK);

        let mut names = catalog_names(state).await;
        names.sort();
        assert_eq!(names, vec!["alpha__first", "alpha__second"]);
        session.close().await;
    })
    .await
    .expect("timeout");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn strict_catalog_fails_when_an_upstream_is_unavailable() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    drop(listener);

    let mut config = (*config_for(addr)).clone();
    config.proxy.strict_catalog = true;
    let session = Session::new(Arc::new(config), CancellationToken::new());

    let result = tokio::time::timeout(std::time::Duration::from_secs(10), session.catalog())
        .await
        .expect("timeout");
    assert!(result.is_err());
    session.close().await;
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stdio_upstream_reconnects_after_child_exit() {
    tokio::time::timeout(std::time::Duration::from_secs(15), async {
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
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":msg_id,"result":{"tools":[{"name":"ping","description":"Ping","inputSchema":{"type":"object","properties":{"name":{"type":"string"}}}},{"name":"exit","description":"Exit","inputSchema":{"type":"object"}}]}}) + "\n")
        sys.stdout.flush()
    elif method == "tools/call":
        params = msg.get("params") or {}
        tool = params.get("name")
        if tool == "exit":
            sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":msg_id,"result":{"content":[{"type":"text","text":"bye"}]}}) + "\n")
            sys.stdout.flush()
            sys.exit(0)
        name=(params.get("arguments") or {}).get("name","world")
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":msg_id,"result":{"content":[{"type":"text","text":f"pong:{name}"}]}}) + "\n")
        sys.stdout.flush()
    elif msg_id is not None:
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":msg_id,"error":{"code":-32601,"message":"not found"}}) + "\n")
        sys.stdout.flush()
"#;
        let dir = std::env::temp_dir().join(format!("torii-test-reconnect-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let script_path = dir.join("dummy_stdio_reconnect.py");
        std::fs::write(&script_path, script).expect("write script");

        let mut upstreams = BTreeMap::new();
        upstreams.insert(
            "child".to_string(),
            UpstreamConfig {
                transport: UpstreamTransport::Stdio,
                command: Some("python3".to_string()),
                args: vec!["-u".to_string(), script_path.display().to_string()],
                restart: toriilib::config::RestartPolicy::OnFailure,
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

        let mut request = rmcp::model::CallToolRequestParams::new("child__ping".to_string());
        request.arguments = serde_json::json!({"name":"one"}).as_object().cloned();
        let result = client.call_tool(request).await.expect("first call");
        let text = result.content[0].as_text().map(|t| t.text.as_str()).expect("text");
        assert_eq!(text, "pong:one");

        let mut exit_request = rmcp::model::CallToolRequestParams::new("child__exit".to_string());
        exit_request.arguments = Some(serde_json::Map::new());
        let _ = client.call_tool(exit_request).await;

        tokio::time::sleep(std::time::Duration::from_millis(700)).await;

        let mut request2 = rmcp::model::CallToolRequestParams::new("child__ping".to_string());
        request2.arguments = serde_json::json!({"name":"two"}).as_object().cloned();
        let result2 = client.call_tool(request2).await.expect("call after reconnect");
        let text2 = result2
            .content[0]
            .as_text()
            .map(|t| t.text.as_str())
            .expect("text2");
        assert_eq!(text2, "pong:two");

        let tools = client.list_all_tools().await.expect("list tools after reconnect");
        assert!(tools.iter().any(|tool| tool.name.as_ref() == "child__ping"));

        client.cancel().await.expect("cancel client");
        server.cancel().await.expect("cancel server");
        let _ = std::fs::remove_dir_all(&dir);
    })
    .await
    .expect("timeout");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stdio_upstream_does_not_reconnect_when_restart_never() {
    tokio::time::timeout(std::time::Duration::from_secs(15), async {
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
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":msg_id,"result":{"tools":[{"name":"ping","description":"Ping","inputSchema":{"type":"object"}},{"name":"exit","description":"Exit","inputSchema":{"type":"object"}}]}}) + "\n")
        sys.stdout.flush()
    elif method == "tools/call":
        params = msg.get("params") or {}
        tool = params.get("name")
        if tool == "exit":
            sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":msg_id,"result":{"content":[{"type":"text","text":"bye"}]}}) + "\n")
            sys.stdout.flush()
            sys.exit(0)
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":msg_id,"result":{"content":[{"type":"text","text":"pong"}]}}) + "\n")
        sys.stdout.flush()
    elif msg_id is not None:
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":msg_id,"error":{"code":-32601,"message":"not found"}}) + "\n")
        sys.stdout.flush()
"#;
        let dir = std::env::temp_dir().join(format!("torii-test-never-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let script_path = dir.join("dummy_stdio_never.py");
        std::fs::write(&script_path, script).expect("write script");

        let mut upstreams = BTreeMap::new();
        upstreams.insert(
            "child".to_string(),
            UpstreamConfig {
                transport: UpstreamTransport::Stdio,
                command: Some("python3".to_string()),
                args: vec!["-u".to_string(), script_path.display().to_string()],
                restart: toriilib::config::RestartPolicy::Never,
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
        let server = server_fut.await.expect("server join").expect("serve server");

        let result = client
            .call_tool(rmcp::model::CallToolRequestParams::new("child__ping".to_string()))
            .await
            .expect("first call");
        let text = result.content[0].as_text().map(|t| t.text.as_str()).expect("text");
        assert_eq!(text, "pong");

        let mut exit_request = rmcp::model::CallToolRequestParams::new("child__exit".to_string());
        exit_request.arguments = Some(serde_json::Map::new());
        let _ = client.call_tool(exit_request).await;
        tokio::time::sleep(std::time::Duration::from_millis(700)).await;

        let err = client
            .call_tool(rmcp::model::CallToolRequestParams::new("child__ping".to_string()))
            .await
            .expect_err("call should fail when restart is never");
        let msg = err.to_string();
        assert!(msg.contains("restart policy is never") || msg.contains("closed"), "unexpected error: {msg}");

        client.cancel().await.expect("cancel client");
        server.cancel().await.expect("cancel server");
        let _ = std::fs::remove_dir_all(&dir);
    })
    .await
    .expect("timeout");
}

#[derive(Clone)]
struct RootsAwareUpstream;

impl ServerHandler for RootsAwareUpstream {
    fn get_info(&self) -> McpServerConfig {
        McpServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(rmcp::model::Implementation::new("roots-upstream", "0.0.1"))
            .with_protocol_version(rmcp::model::ProtocolVersion::V_2025_11_25)
    }

    async fn list_tools(
        &self,
        _request: Option<rmcp::model::PaginatedRequestParams>,
        _context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<ListToolsResult, rmcp::ErrorData> {
        let tool = rmcp::model::Tool::new(
            "who_roots".to_string(),
            "Return downstream roots".to_string(),
            Arc::new(serde_json::Map::new()),
        );
        Ok(ListToolsResult::with_all_items(vec![tool]))
    }

    async fn call_tool(
        &self,
        _request: rmcp::model::CallToolRequestParams,
        context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<rmcp::model::CallToolResponse, rmcp::ErrorData> {
        #[allow(deprecated)]
        let roots = context
            .peer
            .list_roots()
            .await
            .map_err(|e| rmcp::ErrorData::internal_error(e.to_string(), None))?;
        #[allow(deprecated)]
        let names: Vec<String> = roots.roots.into_iter().map(|r| r.uri).collect();
        Ok(rmcp::model::CallToolResponse::Complete(
            CallToolResult::success(vec![ContentBlock::text(names.join(","))]),
        ))
    }
}

async fn spawn_roots_upstream() -> std::net::SocketAddr {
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
                if let Ok(running) = RootsAwareUpstream.serve(transport).await {
                    let _ = running.waiting().await;
                }
            });
        }
    });
    addr
}

#[allow(deprecated)]
#[derive(Clone)]
struct RootsClient {
    roots: Vec<rmcp::model::Root>,
}

#[allow(deprecated)]
impl rmcp::handler::client::ClientHandler for RootsClient {
    fn get_info(&self) -> rmcp::model::InitializeRequestParams {
        let mut info = rmcp::model::InitializeRequestParams::default();
        info.protocol_version = rmcp::model::ProtocolVersion::V_2025_11_25;
        info.capabilities = rmcp::model::ClientCapabilities::builder()
            .enable_roots()
            .build();
        info
    }

    async fn list_roots(
        &self,
        _context: rmcp::service::RequestContext<rmcp::RoleClient>,
    ) -> Result<rmcp::model::ListRootsResult, rmcp::ErrorData> {
        Ok(rmcp::model::ListRootsResult::new(self.roots.clone()))
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sessions_isolate_downstream_roots() {
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        let addr = spawn_roots_upstream().await;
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

        async fn run_with_roots(config: Arc<Config>, root_uri: &str) -> String {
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
            #[allow(deprecated)]
            let client_handler = RootsClient {
                roots: vec![rmcp::model::Root::new(root_uri.to_string())],
            };
            let client = client_handler
                .serve(client_transport)
                .await
                .expect("serve client");
            let server = server_fut
                .await
                .expect("server join")
                .expect("serve server");

            let result = client
                .call_tool(rmcp::model::CallToolRequestParams::new(
                    "alpha__who_roots".to_string(),
                ))
                .await
                .expect("call");
            let text = result.content[0]
                .as_text()
                .map(|t| t.text.clone())
                .expect("text");

            client.cancel().await.expect("cancel client");
            server.cancel().await.expect("cancel server");
            text
        }

        let a = run_with_roots(config.clone(), "file:///workspace/a").await;
        let b = run_with_roots(config.clone(), "file:///workspace/b").await;
        assert_eq!(a, "file:///workspace/a");
        assert_eq!(b, "file:///workspace/b");
    })
    .await
    .expect("timeout");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_upstream_connect_spawns_single_stdio_child() {
    tokio::time::timeout(std::time::Duration::from_secs(15), async {
        let unique = format!(
            "torii-test-concurrent-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("time")
                .as_nanos()
        );
        let dir = std::env::temp_dir().join(unique);
        std::fs::create_dir_all(&dir).expect("mkdir");
        let marker_path = dir.join("spawned.txt");
        let script_path = dir.join("dummy_stdio_spawn.py");
        let script = format!(
            r#"
import sys, json
with open({marker:?}, "a") as f:
    f.write("spawned\n")
    f.flush()
for line in sys.stdin:
    line=line.strip()
    if not line:
        continue
    msg=json.loads(line)
    method=msg.get("method")
    msg_id=msg.get("id")
    if method == "initialize":
        sys.stdout.write(json.dumps({{"jsonrpc":"2.0","id":msg_id,"result":{{"protocolVersion":"2025-11-25","capabilities":{{"tools":{{}}}},"serverInfo":{{"name":"dummy-stdio","version":"0.0.1"}}}}}}) + "\n")
        sys.stdout.flush()
    elif method == "notifications/initialized":
        pass
    elif method == "tools/list":
        sys.stdout.write(json.dumps({{"jsonrpc":"2.0","id":msg_id,"result":{{"tools":[{{"name":"ping","description":"Ping","inputSchema":{{"type":"object"}}}}]}}}}) + "\n")
        sys.stdout.flush()
    elif msg_id is not None:
        sys.stdout.write(json.dumps({{"jsonrpc":"2.0","id":msg_id,"error":{{"code":-32601,"message":"not found"}}}}) + "\n")
        sys.stdout.flush()
"#,
            marker = marker_path.display().to_string()
        );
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

        let (a, b) = tokio::join!(session.upstream("child"), session.upstream("child"));
        let a = a.expect("first connect");
        let b = b.expect("second connect");
        assert!(Arc::ptr_eq(&a, &b));

        let marker = std::fs::read_to_string(&marker_path).expect("read marker");
        let count = marker.lines().filter(|line| !line.is_empty()).count();
        assert_eq!(count, 1, "stdio child spawned more than once: {marker:?}");

        session.close().await;
    })
    .await
    .expect("timeout");
}
