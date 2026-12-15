use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use axum::{
    Form, Json, Router,
    extract::State,
    http::{StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use base64::Engine;
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use rmcp::ServerHandler;
use rmcp::model::{
    CallToolRequestParams, CallToolResult, ContentBlock, ListResourceTemplatesResult,
    ListToolsResult, ReadResourceRequestParams, ReadResourceResult, ResourceContents,
    ResourceTemplate, ServerCapabilities, ServerConfig as McpServerConfig,
};
use rmcp::service::ServiceExt;
use rmcp::transport::async_rw::AsyncRwTransport;
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::{StreamableHttpServerConfig, StreamableHttpService};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::net::TcpListener;
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;
use toriilib::auth::outbound::AuthRegistry;
use toriilib::config::{
    BearerAuthConfig, Config, ConfigDirs, ExposeKind, HttpConfig, IdentityConfig,
    InboundAuthConfig, InboundAuthMode, InboundOAuthConfig, OutboundAuthKind, OutboundOAuthConfig,
    ProxyConfig, RestartPolicy, ServerConfig, UpstreamConfig, UpstreamTransport,
};
use toriilib::mcp::handler::ToriiHandler;
use toriilib::mcp::hub::Hub;
use toriilib::mcp::session::{Session, SessionRegistry};

const TEST_RSA_PEM: &str = "-----BEGIN PRIVATE KEY-----\n\
MIIEvgIBADANBgkqhkiG9w0BAQEFAASCBKgwggSkAgEAAoIBAQDKRXaseJLD/gUO\n\
A/rSAYTZtZZLfbqqZdsTQODdjZ4SShYwB+Fcowg9RKy6STumrnPOMlrXKSAbR8gX\n\
tC0VnbkZnmeRVgbbnjF0dqrLf0Z517zrJz/Ot+mgttU4fVZd6Ojgj9M/hGi8Dves\n\
+FbmVYiRRUPssLzz05Xxv5NWSNv0Mmb8VewqPZEYOMDtE7MjtJYt/i00hp1Izlkp\n\
MsHc12kzdY0KUmf/HMj8j9dPwvjv9LY37wZvCbsdIS+NM1YoxMc86hLof3boZAng\n\
WZe4IlkuZ7qE+4zRjYf/DuJlLcuUglqDHwrvx8RUkftPsR3rUXEe5n7NoSl+3Go2\n\
em5hRwvzAgMBAAECggEAMwwH0KwXQg5MAUcA2FoYyIba2M9wugs9mCTR+yf/4ha/\n\
dbyvY90jOa8otlTAEKdLQ5kSsuVGnIvnlA/dJuzop24CLjwbO/a2/XDrVrMWuq43\n\
F9OOd2GTvQMXWYvMLaQXjYDOq+ODOR6/4+/CopuofR0RcN0DurdFyr5x9R8rH3vb\n\
oysjomAUqfTlpU1WxogLERuefgb8KzXO8lbkENbH9H5BLLPnJ/53VONaipmcsb5N\n\
TlvSCfnpwZf7mdBmP8kb7NS3Rfc4RsDfHVNYKR6yfSBygLKfwWNmk6gRtVWMwumW\n\
u8/vd395Wd8qz1lp3Sm0iTuI7ADnBI1tKR/erV1tBQKBgQD26nhHbhuFlLU0OPAv\n\
vkyOrO115l8o0Mg7WbQGkVvv/kTfwWiheUKOCsFC4gF6W1ohEJsB1xy5UfdwmtOo\n\
+3jmcZpQXuZOLGgbeh0DG8IRVkBbI2cIKQcT/I3++TA4+KCyK1LYzt+2y4gk7Hom\n\
NBEgZwxE+F9c80vRPmywqwcIBwKBgQDRtoR8Jq5OkHPeZNwyXM+jX77tn5etBdWm\n\
77sPGPLd8VayPQxLN9s/LB4pWhqg1fPSIoUxhZPHqGNIX0kN45OPyGJPDXbLQzLP\n\
lk/vo1nm6GIx8WaSeuSzKNcoWuQWJm2hqmrHs8F91M+pA2TjSpIZNvUd4QXp9kWO\n\
cWy5uQDptQKBgQCEq+vBBcrH9eV/j/CO1sOwDf7x0Lzk43oTWdm/ha9OvuMnD3c2\n\
/D7kr6a0V1fP9PHyvkdrr7gBY6d+29JLBAQsXnI6KSO6cWXnDbA1EV8vjZa64cTk\n\
v5bMCHILxL1Cf2VpFppHYLEYOTiIDoB7spJZRMV08bfb6+abId2o99ypVQKBgH2F\n\
7LjPAkgeKGx2HGK8sL/OIF7kxomW03IvTdzUhxIXUVgwODqRfVbLlmYT+5pHVcBy\n\
Txz8Ih9Ah+SavARnMjy+qTE+EtvJJhGgm8oJEVenwpa4Mjf8/QTLrjUGaj1j1P0O\n\
HwnXazpg9cbpNCrjyJz1CzROKxcGBE4lT/m+ZXB9AoGBALe7c+uy3wJh9pegIoiu\n\
4Rrs1xm3nM9XUAnoDdmyJYCT+W1Iy8tyttZN33Bt1kLi5lUsPFLULRvPoqF8QwOC\n\
MB1bjHrJswTBJyjGE8tz5HUGtBYrw8zPHBn/E6wpJlimwrw6gZwjF3EmR/dsnmc5\n\
T+jW3ef1TnbHwp7NQLKOm07u\n\
-----END PRIVATE KEY-----";

const TEST_RSA_N: &str = "ykV2rHiSw_4FDgP60gGE2bWWS326qmXbE0Dg3Y2eEkoWMAfhXKMIPUSsukk7pq5zzjJa1ykgG0fIF7QtFZ25GZ5nkVYG254xdHaqy39Gede86yc_zrfpoLbVOH1WXejo4I_TP4RovA73rPhW5lWIkUVD7LC889OV8b-TVkjb9DJm_FXsKj2RGDjA7ROzI7SWLf4tNIadSM5ZKTLB3NdpM3WNClJn_xzI_I_XT8L47_S2N-8Gbwm7HSEvjTNWKMTHPOoS6H926GQJ4FmXuCJZLme6hPuM0Y2H_w7iZS3LlIJagx8K78fEVJH7T7Ed61FxHuZ-zaEpftxqNnpuYUcL8w";

fn test_dirs(root: &std::path::Path) -> ConfigDirs {
    let dirs = ConfigDirs {
        root: root.to_path_buf(),
        auth: root.join("auth"),
        state: root.join("state"),
    };
    dirs.ensure().expect("ensure dirs");
    dirs
}

#[derive(Serialize)]
struct JwtClaims {
    sub: String,
    iss: String,
    aud: String,
    exp: usize,
    nbf: usize,
    scope: String,
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn inbound_oauth_protects_api_and_mcp_while_exposing_prm_and_spa() {
    let idp_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind idp");
    let idp_addr = idp_listener.local_addr().expect("idp addr");
    let issuer = format!("http://{idp_addr}");

    let idp_app = Router::new().route(
        "/.well-known/jwks.json",
        get(|| async {
            Json(serde_json::json!({
                "keys": [{
                    "kty": "RSA",
                    "use": "sig",
                    "alg": "RS256",
                    "kid": "k1",
                    "n": TEST_RSA_N,
                    "e": "AQAB"
                }]
            }))
        }),
    );
    tokio::spawn(async move {
        let _ = axum::serve(idp_listener, idp_app).await;
    });

    let torii_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind torii");
    let torii_addr = torii_listener.local_addr().expect("torii addr");
    let resource_url = format!("http://{torii_addr}/mcp");

    let mut server = ServerConfig::default();
    server.stdio.enabled = false;
    server.unix.enabled = false;
    server.tcp.enabled = false;
    server.http = HttpConfig {
        enabled: true,
        bind: torii_addr,
        path: "/mcp".to_string(),
        allowed_hosts: vec!["127.0.0.1".to_string(), torii_addr.to_string()],
        ..HttpConfig::default()
    };
    server.auth = InboundAuthConfig {
        mode: InboundAuthMode::Oauth,
        bearer: None,
        oauth: Some(InboundOAuthConfig {
            issuer: issuer.clone(),
            audience: vec!["torii-mcp".to_string()],
            required_scopes: vec!["mcp:use".to_string()],
            resource: resource_url.clone(),
            jwks_uri: None,
            clock_skew_secs: 10,
        }),
    };

    let config = Arc::new(Config {
        torii: IdentityConfig::default(),
        server,
        upstreams: BTreeMap::new(),
        proxy: ProxyConfig::default(),
    });
    let dir = tempfile::tempdir().expect("tempdir");
    let hub = Arc::new(Hub::new(config, AuthRegistry::new(test_dirs(dir.path()))));
    let app = hub.http_router("/mcp");
    tokio::spawn(async move {
        let _ = axum::serve(torii_listener, app).await;
    });

    let client = reqwest::Client::new();
    let base = format!("http://{torii_addr}");

    let prm = client
        .get(format!("{base}/.well-known/oauth-protected-resource"))
        .send()
        .await
        .expect("prm");
    assert_eq!(prm.status(), reqwest::StatusCode::OK);
    let prm_json: serde_json::Value = prm.json().await.expect("prm json");
    assert_eq!(prm_json["resource"], resource_url);
    assert_eq!(prm_json["authorization_servers"][0], issuer);

    let spa = client.get(format!("{base}/")).send().await.expect("spa");
    assert_eq!(spa.status(), reqwest::StatusCode::OK);

    let unauth = client
        .get(format!("{base}/api/status"))
        .send()
        .await
        .expect("unauth");
    assert_eq!(unauth.status(), reqwest::StatusCode::UNAUTHORIZED);
    let www_auth = unauth
        .headers()
        .get("www-authenticate")
        .and_then(|v| v.to_str().ok())
        .expect("www-authenticate");
    assert!(www_auth.contains("resource_metadata="));
    assert!(www_auth.contains("/.well-known/oauth-protected-resource"));

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("time")
        .as_secs() as usize;
    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some("k1".to_string());
    let key = EncodingKey::from_rsa_pem(TEST_RSA_PEM.as_bytes()).expect("pem");
    let token = encode(
        &header,
        &JwtClaims {
            sub: "user-1".to_string(),
            iss: issuer,
            aud: "torii-mcp".to_string(),
            exp: now + 300,
            nbf: now - 5,
            scope: "mcp:use".to_string(),
        },
        &key,
    )
    .expect("jwt");

    let authed = client
        .get(format!("{base}/api/status"))
        .bearer_auth(&token)
        .send()
        .await
        .expect("authed");
    assert_eq!(authed.status(), reqwest::StatusCode::OK);
    let status_json: serde_json::Value = authed.json().await.expect("status json");
    assert_eq!(status_json["auth_mode"], "oauth");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn inbound_bearer_mode_enforces_token() {
    let torii_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let torii_addr = torii_listener.local_addr().expect("addr");

    let mut server = ServerConfig::default();
    server.stdio.enabled = false;
    server.unix.enabled = false;
    server.tcp.enabled = false;
    server.http = HttpConfig {
        enabled: true,
        bind: torii_addr,
        ..HttpConfig::default()
    };
    server.auth = InboundAuthConfig {
        mode: InboundAuthMode::Bearer,
        bearer: Some(BearerAuthConfig {
            token: "secret-123".to_string(),
        }),
        oauth: None,
    };

    let config = Arc::new(Config {
        torii: IdentityConfig::default(),
        server,
        upstreams: BTreeMap::new(),
        proxy: ProxyConfig::default(),
    });
    let dir = tempfile::tempdir().expect("tempdir");
    let hub = Arc::new(Hub::new(config, AuthRegistry::new(test_dirs(dir.path()))));
    let app = hub.http_router("/mcp");
    tokio::spawn(async move {
        let _ = axum::serve(torii_listener, app).await;
    });

    let client = reqwest::Client::new();
    let base = format!("http://{torii_addr}");
    assert_eq!(
        client
            .get(format!("{base}/api/status"))
            .bearer_auth("wrong")
            .send()
            .await
            .expect("wrong")
            .status(),
        reqwest::StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        client
            .get(format!("{base}/api/status"))
            .bearer_auth("secret-123")
            .send()
            .await
            .expect("ok")
            .status(),
        reqwest::StatusCode::OK
    );
}

#[derive(Clone)]
struct RemoteOAuthMcp;

impl ServerHandler for RemoteOAuthMcp {
    fn get_info(&self) -> McpServerConfig {
        McpServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(rmcp::model::Implementation::new("remote-oauth", "0.0.1"))
            .with_protocol_version(rmcp::model::ProtocolVersion::V_2025_11_25)
    }

    async fn list_tools(
        &self,
        _request: Option<rmcp::model::PaginatedRequestParams>,
        _context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<ListToolsResult, rmcp::ErrorData> {
        let tool =
            rmcp::model::Tool::new("hello", "greet via oauth", Arc::new(serde_json::Map::new()));
        Ok(ListToolsResult::with_all_items(vec![tool]))
    }

    async fn call_tool(
        &self,
        _request: CallToolRequestParams,
        _context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<rmcp::model::CallToolResponse, rmcp::ErrorData> {
        Ok(rmcp::model::CallToolResponse::Complete(
            CallToolResult::success(vec![ContentBlock::text("oauth-ok")]),
        ))
    }
}

#[derive(Clone)]
struct MockOAuthState {
    base_url: String,
    expected_token: String,
    codes: Arc<Mutex<BTreeMap<String, String>>>,
}

#[derive(Deserialize)]
struct RegisterPayload {
    redirect_uris: Vec<String>,
}

#[derive(Deserialize)]
struct TokenForm {
    code: String,
    code_verifier: String,
}

async fn mock_mcp_auth(
    State(state): State<MockOAuthState>,
    request: axum::http::Request<axum::body::Body>,
    next: Next,
) -> std::result::Result<Response, Response> {
    let provided = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "));
    if provided == Some(state.expected_token.as_str()) {
        return Ok(next.run(request).await);
    }
    let challenge = format!(
        "Bearer resource_metadata=\"{}/.well-known/oauth-protected-resource\"",
        state.base_url
    );
    Err((
        StatusCode::UNAUTHORIZED,
        [(header::WWW_AUTHENTICATE, challenge)],
    )
        .into_response())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn outbound_oauth_end_to_end_persists_credentials_and_routes_tools() {
    tokio::time::timeout(Duration::from_secs(15), async {
        let upstream_listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind upstream");
        let upstream_addr = upstream_listener.local_addr().expect("upstream addr");
        let upstream_base = format!("http://{upstream_addr}");

        let mock_state = MockOAuthState {
            base_url: upstream_base.clone(),
            expected_token: "access-token-xyz".to_string(),
            codes: Arc::new(Mutex::new(BTreeMap::new())),
        };

        let mcp_service = StreamableHttpService::new(
            || Ok(RemoteOAuthMcp),
            Arc::new(LocalSessionManager::default()),
            StreamableHttpServerConfig::default()
                .with_allowed_hosts(["127.0.0.1".to_string(), upstream_addr.to_string()]),
        );

        let protected_mcp =
            Router::new()
                .nest_service("/mcp", mcp_service)
                .layer(middleware::from_fn_with_state(
                    mock_state.clone(),
                    mock_mcp_auth,
                ));

        let upstream_app = Router::new()
            .route(
                "/.well-known/oauth-protected-resource",
                get(|State(state): State<MockOAuthState>| async move {
                    Json(serde_json::json!({
                        "resource": format!("{}/mcp", state.base_url),
                        "authorization_servers": [state.base_url],
                        "bearer_methods_supported": ["header"]
                    }))
                }),
            )
            .route(
                "/.well-known/oauth-authorization-server",
                get(|State(state): State<MockOAuthState>| async move {
                    Json(serde_json::json!({
                        "issuer": state.base_url,
                        "authorization_endpoint": format!("{}/authorize", state.base_url),
                        "token_endpoint": format!("{}/token", state.base_url),
                        "registration_endpoint": format!("{}/register", state.base_url),
                        "response_types_supported": ["code"],
                        "grant_types_supported": ["authorization_code", "refresh_token"],
                        "code_challenge_methods_supported": ["S256"],
                        "token_endpoint_auth_methods_supported": ["none"]
                    }))
                }),
            )
            .route(
                "/register",
                post(|Json(payload): Json<RegisterPayload>| async move {
                    (
                        StatusCode::CREATED,
                        Json(serde_json::json!({
                            "client_id": "dcr-client-1",
                            "redirect_uris": payload.redirect_uris
                        })),
                    )
                }),
            )
            .route(
                "/token",
                post(
                    |State(state): State<MockOAuthState>, Form(form): Form<TokenForm>| async move {
                        let challenge = state.codes.lock().await.remove(&form.code);
                        let computed = base64::engine::general_purpose::URL_SAFE_NO_PAD
                            .encode(Sha256::digest(form.code_verifier.as_bytes()));
                        if challenge.as_deref() != Some(computed.as_str()) {
                            return (
                                StatusCode::BAD_REQUEST,
                                Json(serde_json::json!({ "error": "invalid_grant" })),
                            )
                                .into_response();
                        }
                        Json(serde_json::json!({
                            "access_token": state.expected_token,
                            "token_type": "Bearer",
                            "expires_in": 3600,
                            "refresh_token": "refresh-token-1",
                            "scope": "mcp:read"
                        }))
                        .into_response()
                    },
                ),
            )
            .merge(protected_mcp)
            .with_state(mock_state.clone());

        tokio::spawn(async move {
            let _ = axum::serve(upstream_listener, upstream_app).await;
        });

        let torii_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind torii");
        let torii_addr = torii_listener.local_addr().expect("torii addr");
        let torii_base = format!("http://{torii_addr}");
        let redirect_uri = format!("{torii_base}/oauth/callback");

        let mut upstreams = BTreeMap::new();
        upstreams.insert(
            "remote".to_string(),
            UpstreamConfig {
                transport: UpstreamTransport::Http,
                url: Some(format!("{upstream_base}/mcp")),
                auth: OutboundAuthKind::Oauth,
                oauth: Some(OutboundOAuthConfig {
                    scopes: vec!["mcp:read".to_string()],
                    redirect_uri: Some(redirect_uri.clone()),
                    ..OutboundOAuthConfig::default()
                }),
                ..UpstreamConfig::default()
            },
        );

        let mut server = ServerConfig::default();
        server.stdio.enabled = false;
        server.unix.enabled = false;
        server.tcp.enabled = false;
        server.http = HttpConfig {
            enabled: true,
            bind: torii_addr,
            allowed_hosts: vec!["127.0.0.1".to_string(), torii_addr.to_string()],
            ..HttpConfig::default()
        };

        let config = Arc::new(Config {
            torii: IdentityConfig::default(),
            server,
            upstreams,
            proxy: ProxyConfig::default(),
        });
        let dir = tempfile::tempdir().expect("tempdir");
        let dirs = test_dirs(dir.path());
        let auth = AuthRegistry::new(dirs.clone());
        let hub = Arc::new(Hub::new(config.clone(), auth.clone()));
        let app = hub.http_router("/mcp");
        tokio::spawn(async move {
            let _ = axum::serve(torii_listener, app).await;
        });

        let probe_session =
            Session::with_auth(config.clone(), CancellationToken::new(), auth.clone());
        let catalog_before = probe_session.catalog().await.expect("non-strict catalog");
        assert!(catalog_before.list_tools().is_empty());

        let http = reqwest::Client::new();
        let list_before: Vec<serde_json::Value> = http
            .get(format!("{torii_base}/api/upstreams"))
            .send()
            .await
            .expect("list upstreams")
            .json()
            .await
            .expect("json");
        assert_eq!(list_before[0]["id"], "remote");
        assert_eq!(list_before[0]["authorized"], false);
        assert_eq!(list_before[0]["needs_auth"], true);

        let auth_resp: serde_json::Value = http
            .post(format!("{torii_base}/api/upstreams/remote/authorize"))
            .send()
            .await
            .expect("authorize")
            .json()
            .await
            .expect("auth json");
        let auth_url = url::Url::parse(auth_resp["url"].as_str().expect("url")).expect("parse url");
        let mut csrf_state = String::new();
        let mut code_challenge = String::new();
        for (key, value) in auth_url.query_pairs() {
            if key == "state" {
                csrf_state = value.into_owned();
            } else if key == "code_challenge" {
                code_challenge = value.into_owned();
            }
        }
        assert!(!csrf_state.is_empty());
        assert!(!code_challenge.is_empty());
        mock_state
            .codes
            .lock()
            .await
            .insert("auth-code-1".to_string(), code_challenge);

        let cb = http
            .get(format!(
                "{redirect_uri}?code=auth-code-1&state={csrf_state}&iss={}",
                urlencoding_encode(&upstream_base)
            ))
            .send()
            .await
            .expect("callback");
        assert_eq!(cb.status(), reqwest::StatusCode::OK);
        assert!(dirs.auth.join("remote.toml").exists());

        let list_after: Vec<serde_json::Value> = http
            .get(format!("{torii_base}/api/upstreams"))
            .send()
            .await
            .expect("list after")
            .json()
            .await
            .expect("json after");
        assert_eq!(list_after[0]["authorized"], true);
        assert_eq!(list_after[0]["needs_auth"], false);
        assert_eq!(list_after[0]["status"], "ready");
        assert_eq!(list_after[0]["tools"], 1);

        let restarted_auth = AuthRegistry::new(dirs);
        let restarted_session =
            Session::with_auth(config.clone(), CancellationToken::new(), restarted_auth);
        let handler = ToriiHandler::new(
            restarted_session,
            config.torii.name.clone(),
            config.torii.instructions.clone(),
        );
        let (client_stream, server_stream) = tokio::io::duplex(64 * 1024);
        let (server_read, server_write) = tokio::io::split(server_stream);
        let (client_read, client_write) = tokio::io::split(client_stream);
        let server_fut = tokio::spawn(async move {
            handler
                .serve(AsyncRwTransport::new_server(server_read, server_write))
                .await
        });
        let client =
            ().serve(AsyncRwTransport::new_client(client_read, client_write))
                .await
                .expect("serve client");
        let server_running = server_fut
            .await
            .expect("server join")
            .expect("serve server");

        let tools = client.list_all_tools().await.expect("tools");
        assert!(tools.iter().any(|t| t.name.as_ref() == "remote__hello"));

        let call = client
            .call_tool(CallToolRequestParams::new("remote__hello".to_string()))
            .await
            .expect("call tool");
        let text = call.content[0]
            .as_text()
            .map(|t| t.text.as_str())
            .expect("text");
        assert_eq!(text, "oauth-ok");

        client.cancel().await.expect("cancel client");
        server_running.cancel().await.expect("cancel server");
    })
    .await
    .expect("timeout");
}

fn urlencoding_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            use std::fmt::Write as _;
            let _ = write!(&mut out, "%{byte:02X}");
        }
    }
    out
}

#[derive(Clone)]
struct TemplateResourceServer;

impl ServerHandler for TemplateResourceServer {
    fn get_info(&self) -> McpServerConfig {
        McpServerConfig::new(ServerCapabilities::builder().enable_resources().build())
            .with_server_info(rmcp::model::Implementation::new("res-tpl", "0.0.1"))
            .with_protocol_version(rmcp::model::ProtocolVersion::V_2025_11_25)
    }

    async fn list_resource_templates(
        &self,
        _request: Option<rmcp::model::PaginatedRequestParams>,
        _context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<ListResourceTemplatesResult, rmcp::ErrorData> {
        let template: ResourceTemplate = serde_json::from_value(serde_json::json!({
            "uriTemplate": "db://users/{id}/profile",
            "name": "user_profile"
        }))
        .expect("template");
        Ok(ListResourceTemplatesResult::with_all_items(vec![template]))
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<rmcp::model::ReadResourceResponse, rmcp::ErrorData> {
        let content = ResourceContents::text(format!("profile:{}", request.uri), request.uri);
        Ok(rmcp::model::ReadResourceResponse::Complete(
            ReadResourceResult::new(vec![content]),
        ))
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn template_resolved_resource_reads_and_idle_reaper_work() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let (read, write) = tokio::io::split(stream);
                    if let Ok(running) = TemplateResourceServer
                        .serve(AsyncRwTransport::new_server(read, write))
                        .await
                    {
                        let _ = running.waiting().await;
                    }
                });
            }
        });

        let mut upstreams = BTreeMap::new();
        upstreams.insert(
            "db".to_string(),
            UpstreamConfig {
                transport: UpstreamTransport::Tcp,
                address: Some(addr),
                expose: vec![ExposeKind::Resources],
                restart: RestartPolicy::Never,
                ..UpstreamConfig::default()
            },
        );
        let config = Arc::new(Config {
            torii: IdentityConfig::default(),
            server: ServerConfig::default(),
            upstreams,
            proxy: ProxyConfig::default(),
        });

        let registry = SessionRegistry::new();
        let session = Session::new(config.clone(), CancellationToken::new());
        let _id = registry.register(session.clone());
        let handler = ToriiHandler::new(
            session.clone(),
            config.torii.name.clone(),
            config.torii.instructions.clone(),
        );

        let (client_stream, server_stream) = tokio::io::duplex(64 * 1024);
        let (server_read, server_write) = tokio::io::split(server_stream);
        let (client_read, client_write) = tokio::io::split(client_stream);
        let server_fut = tokio::spawn(async move {
            handler
                .serve(AsyncRwTransport::new_server(server_read, server_write))
                .await
        });
        let client =
            ().serve(AsyncRwTransport::new_client(client_read, client_write))
                .await
                .expect("client");
        let server_running = server_fut.await.expect("join").expect("serve");

        let read_res = client
            .read_resource(ReadResourceRequestParams::new(
                "db://users/42/profile".to_string(),
            ))
            .await
            .expect("read template resource");
        assert_eq!(read_res.contents.len(), 1);

        tokio::time::sleep(Duration::from_millis(60)).await;
        let reaped = registry.reap_idle(Duration::from_millis(20)).await;
        assert_eq!(reaped, 1);
        assert!(registry.active_sessions().is_empty());

        let _ = client.cancel().await;
        let _ = server_running.cancel().await;
    })
    .await
    .expect("timeout");
}
