# Torii MCP

Torii MCP is a Rust MCP proxy that aggregates multiple upstream MCP servers into a single MCP endpoint.

## Features

- Config loading from `./config/toriimcp/` (or `--config` / `TORII_CONFIG` / XDG fallback) with strict validation and `${env:...}` / `${file:...}` value expansion.
- Inbound MCP transports: stdio, Streamable HTTP (`/mcp`), Unix socket (`jsonrpc`/`http`), and raw TCP JSON-RPC.
- Outbound upstream transports: stdio child process, Streamable HTTP, Unix JSON-RPC/HTTP, and TCP JSON-RPC.
- Per-session upstream isolation, eager or lazy upstream startup, reconnect backoff respecting `restart` policy, and idle session reaping.
- Tool and prompt routing with namespaced names (`<upstream>__<name>`), resource and URI-template routing, completion forwarding, and debounced list-changed notification forwarding.
- Outbound OAuth 2.1 (discovery, DCR, PKCE, `0600` atomic file credential/state stores, transparent token refresh) and inbound authentication (`none`, static `bearer`, or JWT `oauth` resource-server validation with JWKS caching and RFC 9728 protected-resource metadata).
- Embedded Svelte status and OAuth management console with `/api/status`, `/api/upstreams`, `/api/upstreams/{id}/authorize`, `/api/upstreams/{id}/auth`, `/api/upstreams/{id}/reconnect`, `/api/config`, `/api/events`, `/oauth/callback`, and `/.well-known/oauth-protected-resource`.

## Configuration

All runtime configuration lives in `config/toriimcp/`:

- `config/toriimcp/torii.toml` - main config
- `config/toriimcp/torii.toml.example` - example
- `config/toriimcp/auth/` - OAuth/token state (local)
- `config/toriimcp/state/` - runtime state (local)

See `config/toriimcp/torii.toml.example`.

## Run

```bash
cargo run -- --config ./config/toriimcp/torii.toml
```

Check config only (secrets redacted):

```bash
cargo run -- --config ./config/toriimcp/torii.toml --check-config
```

## Frontend

The `fe/` app is an OAuth and status console (configuration remains file-based in TOML).

```bash
cd fe
bun install
bun run build
```

## Verification

```bash
cargo fmt --check
cargo clippy --offline --all-targets -- -D warnings
cargo test --offline
```
