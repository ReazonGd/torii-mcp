# Configuration

## File Location

Torii resolves configuration in this order:

1. `--config <PATH>` (CLI flag)
2. `TORII_CONFIG` environment variable
3. Walk-up search from the current directory for `config/toriimcp/torii.toml`
4. XDG default: `$XDG_CONFIG_HOME/toriimcp/torii.toml` (normally `~/.config/toriimcp/torii.toml`)

If no config is found during default discovery (steps 3 and 4 miss), Torii will copy example conf ([../config/toriimcp/torii.toml.example](../config/toriimcp/torii.toml.example)) to the user config folder.

## General rules

- Format: TOML.
- Unknown fields are rejected (`deny_unknown_fields` is enabled on config sections).
- Strings support value expansion before parsing/validation:
  - `${env:NAME}` - replaced with the environment variable value; error if missing/empty name.
  - `${file:PATH}` - replaced with file contents; relative paths are resolved from the config directory; trailing CR/LF is trimmed.
  - Unknown expressions like `${foo}` are errors.
  - Expansion is single-pass over string values.

## Top-level structure
--torii.toml--\
[[torii]](#torii-name-and-description)\
[[server]](#general-server-server)\
[[server.stdio]](#server-stdio-serverstdio)\
[[server.http]](#server-http-serverhttp)\
[[server.unix]](#server-unix-serverunix)\
[[server.tcp]](#server-tcp-servertcp)\
[[server.auth]](#server-auth-serverauth)\
[[proxy]](#proxy-proxy)\
[[upstreams.\<id\>]](#upsteam-upstreamsid)\
--END--


## Server configuration

these bellow is possible value. the `*` mean that field is required. 

### Torii name and description `[torii]`

| Field | Type | Default | Description |
|---|---|---|---|
| `name`* | string | `"torii-mcp"` | Server name exposed by Torii. Must not be empty. |
| `instructions` | string or omitted | omitted | Optional instructions exposed by the MCP server. |

### General server `[server]`

| Field | Type | Default | Description |
|---|---|---|---|
| `shutdown_timeout_secs` | integer | `5` | Grace period for listeners/sessions during shutdown. Must be > 0. |
| `exit_on_stdio_close` | bool or `"auto"` | `true` | Behavior when downstream stdio closes. `false` keeps serving; `true` shuts down process; `"auto"` shuts down only when stdio is the only enabled inbound transport. Also accepts `yes/no/never/always` in string form. |

there are 4 server inbound: stdio, http, Unix, and tcp. Torii need at least one inbound transport must be enabled.

#### Server STDIO `[server.stdio]`

| Field | Type | Default | Description |
|---|---|---|---|
| `enabled` | bool | `true` | Start the stdio MCP listener. |

#### Server Unix `[server.unix]`

Unix sockets are supported only on Unix platforms. If `server.unix.enabled = true` on a non-Unix platform, config validation fails with `server.unix.enabled: Unix sockets are not supported on this platform` and Torii does not start. There is no fallback to another inbound transport.

| Field | Type | Default | Description |
|---|---|---|---|
| `enabled` | bool | `true` | Start the Unix socket listener. |
| `path` | path string | `"/tmp/torii-mcp.sock"` | Socket path. Must not be empty when enabled. |
| `mode` | `"jsonrpc"` \| `"http"` | `"jsonrpc"` | Socket framing. `jsonrpc` = newline-delimited JSON-RPC; `http` = streamable HTTP over Unix socket. |

#### Server tcp `[server.tcp]`

| Field | Type | Default | Description |
|---|---|---|---|
| `enabled` | bool | `true` | Start the TCP JSON-RPC listener. |
| `bind` | socket address string | `"127.0.0.1:8765"` | Bind address. |

#### Server HTTP `[server.http]`

| Field | Type | Default | Description |
|---|---|---|---|
| `enabled` | bool | `true` | Start the HTTP listener. |
| `bind` | socket address string | `"127.0.0.1:8080"` | Bind address (example uses `127.0.0.1:8081`). |
| `path` | string | `"/mcp"` | MCP endpoint path. Must start with `/` and contain no whitespace. |
| `allowed_hosts` | string array | `["localhost", "127.0.0.1"]` | Allowed `Host` header values. Must not be empty when HTTP is enabled. |
| `allowed_origins` | string array | `[]` | Allowed `Origin` header values. Optional. |
| `json_response` | bool | `false` | Prefer JSON responses where supported by streamable HTTP transport. |
| `legacy_session_mode` | bool | `false` | Enable legacy session identifier flow. |
| `sse_keep_alive_secs` | integer | `30` | SSE keep-alive interval. Must be > 0 when HTTP is enabled. |

#### Server Auth `[server.auth]`

required enable `[server.http]` 

| Field | Type | Default | Description |
|---|---|---|---|
| `mode` | `"none"` \| `"bearer"` \| `"oauth"` | `"none"` | Inbound authentication mode. |


##### Server Auth Bearer `[server.auth.bearer]`

required `[server.auth]` mode to be `"bearer"`.    
| Field | Type | Default | Description |
|---|---|---|---|
| `token`* | string | required | Static bearer token expected in `Authorization: Bearer <token>`. Must not be empty. |

##### Server Auth oauth `[server.auth.oauth]`

required `[server.auth]` mode to be `"oauth"`. 

Inbound OAuth uses JWT validation as a resource server (Torii does not issue tokens)

| Field | Type | Default | Description |
|---|---|---|---|
| `issuer`* | string (URL) | required | Expected token issuer (`http`/`https`). |
| `audience`* | string array | required | Accepted audiences. Must not be empty. |
| `required_scopes` | string array | `[]` | Scopes that must be present in the token. |
| `resource`* | string (URL) | required | Resource identifier advertised in protected-resource metadata. |
| `jwks_uri` | string (URL) or omitted | omitted | Explicit JWKS URI; discovered from issuer when omitted. |
| `clock_skew_secs` | integer | `30` | Allowed clock skew for JWT time claims. |

**Example if using auth0 as issuer**
```toml
[server.auth]
mode = "oauth"

[server.auth.oauth]
issuer = "https://<myapp>.au.auth0.com/"
audience = ["https://<myapp>/mcp"]
resource = "https://<myapp>/mcp"
clock_skew_secs = 30
```

### Proxy `[proxy]`

| Field | Type | Default | Description |
|---|---|---|---|
| `isolation` | `"session" \| "shared"` | `"session"` | `"session"` isolates upstream connections per downstream session; `"shared"` reuses one upstream pool across all clients. |
| `tool_mode` | `"direct" \| "meta"` | `"direct"` | `"direct"` exposes all namespaced upstream tools; `"meta"` exposes `torii_search_tools`, `torii_describe_tool`, and `torii_call_tool`. |
| `list_refresh_debounce_ms` | integer | `250` | Debounce for upstream list-change refresh/notifications. |
| `session_idle_timeout_secs` | integer | `0` | Idle session timeout. `0` disables idle reaping. |
| `strict_catalog` | bool | `false` | When `true`, catalog build fails on upstream errors; when `false`, unavailable upstreams can be skipped with warnings. |

## Logging

Logs are written to stderr because stdout is reserved for MCP stdio traffic. The `RUST_LOG` environment variable controls the filter, and `.env` values are loaded before logging starts. Without `RUST_LOG`, the level is `info`.

The library log target is `toriilib`; the binary target is `torii-mcp`. Use targeted filters to inspect catalog diagnostics:

```bash
RUST_LOG=toriilib=debug,rmcp=debug torii-mcp --config /path/to/torii.toml
```

`debug` logs show per-upstream tool/prompt/resource counts, reconnect probes, and catalog build results. `warn` logs identify upstreams skipped because listing failed, or items rejected because of a name-too-long error or a collision. With `proxy.strict_catalog = true`, those failures fail the catalog request instead of being skipped.

## Upsteam `[upstreams.<id>]`

The map key `<id>` is the upstream identifier. It must not be empty and may contain only ASCII letters/digits plus `.`, `_`, `-`.

| Field | Type | Default | Description |
|---|---|---|---|
| `enabled` | bool | `true` | Whether the upstream is active. |
| `transport` | `"stdio"` \| `"http"` \| `"unix"` \| `"tcp"` \| `"in-memory"` | `"stdio"` | Upstream transport. `in-memory` is reserved/not implemented in V1. |
| `command` | string or omitted | omitted | Required for `stdio`. Executable to launch. |
| `args` | string array | `[]` | Arguments for stdio child process. |
| `env` | string map | `{}` | Environment variables for stdio child process. Values support `${env:...}` / `${file:...}` expansion. |
| `inherit_env` | bool | `false` | Inherit Torii process environment for stdio child. |
| `cwd` | path string or omitted | omitted | Working directory for stdio child process. |
| `url` | string (URL) or omitted | omitted | Required for `http`. Streamable HTTP endpoint URL. |
| `headers` | string map | `{}` | Static HTTP headers for `http` transport. |
| `auth` | `"none"` \| `"bearer"` \| `"oauth"` | `"none"` | Outbound auth mode. |
| `bearer_token` | string or omitted | omitted | Required when outbound `auth = "bearer"`. |
| `allow_stateless` | bool | `true` | For HTTP transport, allow servers that do not issue session IDs. |
| `path` | path string or omitted | omitted | Required for `unix`. Socket path. |
| `mode` | `"jsonrpc"` \| `"http"` | `"jsonrpc"` | Unix socket framing for `unix` transport. |
| `address` | socket address or omitted | omitted | Required for `tcp`. Upstream TCP address. |
| `tool_prefix` | string or omitted | omitted | Prefix used for namespacing tools/prompts; defaults to upstream ID. Must follow identifier rules. |
| `expose` | array of `"tools"`, `"resources"`, `"prompts"` | `["tools","resources","prompts"]` | Capability families exposed from this upstream. Must not be empty. |
| `restart` | `"never"` \| `"on-failure"` \| `"always"` | `"on-failure"` | Reconnect/restart policy after upstream close/failure. |
| `startup` | `"eager"` \| `"lazy"` | `"lazy"` | When to connect upstream. |
| `request_timeout_secs` | integer | `60` | Per-request timeout. Must be > 0. |
| `startup_timeout_secs` | integer | `30` | Connect/initialize timeout. Must be > 0. |
| `max_concurrent_requests` | integer | `16` | Max concurrent requests to this upstream. Must be > 0. |
| `tool_name_too_long` | `"error"` \| `"truncate"` | `"error"` | Behavior when namespaced name exceeds 128 chars. `truncate` appends a stable hash suffix. |
| `on_collision` | `"error"` \| `"first-wins"` \| `"skip"` | `"error"` | Behavior when two upstreams expose the same namespaced name. |

### Outbound OAuth table (`[upstreams.<id>.oauth]`)

Used when `auth = "oauth"`.

| Field | Type | Default | Description |
|---|---|---|---|
| `scopes` | string array | `[]` | Scopes requested during authorization. |
| `client_id` | string or omitted | omitted | Static client ID. If omitted, dynamic registration may be used. |
| `client_secret` | string or omitted | omitted | Static client secret (confidential client). |
| `redirect_uri` | string or omitted | omitted | Redirect URI for OAuth callback. |
| `application_type` | string or omitted | omitted | Client application type for dynamic registration. |
| `resource` | string or omitted | omitted | Resource indicator for authorization request. |
| `extra_auth_params` | table of string key/value | `{}` | Additional query parameters appended to the authorization URL (for example Google `access_type = "offline"` and `prompt = "consent"`). |

## example

### Minimal Example

```toml
[torii]
name = "torii-mcp"

[server.http]
bind = "127.0.0.1:8081"
path = "/mcp"

[upstreams.filesystem]
transport = "stdio"
command = "npx"
args = ["-y", "@modelcontextprotocol/server-filesystem", "."]
tool_prefix = "filesystem"
```

### Outbound Http Example

```toml
[upstreams.nelson]
enabled = true
transport = "http"
url = "http://localhost:8766/mcp"
tool_prefix = "nelson"
```

### Outbound Oauth Example

```toml
[upstreams.notion]
enabled = true
transport = "http"
url = "https://mcp.notion.com/mcp"
auth = "oauth"
tool_prefix = "notion"

[upstreams.notion.oauth]
redirect_uri = "https://<mydomain/tunnel>/oauth/callback"
```

open web dashboard to connect to mcp.

### Outbound STDIO

```toml
[upstreams.zotero]
env = { "ZOTERO_LOCAL" = "true" }
enabled = true
transport = "stdio"
command = "zotero-mcp"
args = []
inherit_env = true
tool_prefix = "zotero"
```