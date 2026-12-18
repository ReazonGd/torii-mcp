<p align="center">
  <img src="./fe/static/favico.png" alt="torii" width="120" height="120">
</p>


# Torii MCP
Torii MCP is a MCP proxy that aggregates multiple upstream MCP servers into a single MCP endpoint.

# why

- for example when your AI is only support Oauth, but the mcp is only support stdio.
- merging your tool so dont need to enter multiple mcp configuration when using multiple agents.

## Features

- Inbound MCP transports: stdio, Streamable HTTP (`/mcp`), Unix socket (`jsonrpc`/`http`), and raw TCP JSON-RPC.
- Outbound upstream transports: stdio child process, Streamable HTTP, Unix JSON-RPC/HTTP, and TCP JSON-RPC.
- Tool and prompt routing with namespaced names (`<upstream>__<name>`), resource and URI-template routing, completion forwarding, and debounced list-changed notification forwarding.
- Outbound OAuth 2.1 (discovery, DCR, PKCE, atomic credential/state stores, transparent token refresh) and inbound authentication (`none`, static `bearer`, or JWT `oauth` resource-server validation with JWKS caching and RFC 9728 protected-resource metadata).


# Instalation

for now, this repo doesn have any releses plan. maybe in the future. 

## Run from source

```bash
# clone repo
git clone https://github.com/ReazonGd/torii-mcp

# build front end 
cd torii-mcp/fe
npm i
npm run build

# run the proxy
cd ../
cargo run

# install torii
cargo install --path .
# then run it
torii-mcp
```


Useful CLI flags:

```bash
cargo run -- --help
# check config file
cargo run -- --config ~/.config/toriimcp/torii.toml --check-config
# keep server running while the stdio close
cargo run -- --exit-on-stdio-close false
```

# Configuration

Torii configuration is file-based (.toml). first Torii will search for current directory first then the default location in user config directory (`~/.config/toriimcp/torii.toml`). config file also can be pass by argument `--config ~/.config/toriimcp/torii.toml`. [see more](./docs/configuration.md#file-location)

when file config is not exist, Torii will copy example conf ([./config/toriimcp/torii.toml.example](./config/toriimcp/torii.toml.example)) to the user config folder.

## Transports and routing

Inbound transports are configured under [server config](./docs/configuration.md#server-configuration) (`stdio`, `http`, `unix`, `tcp`).Upstreams are configured under [upstream](./docs/configuration.md#upstream) and can use `stdio`, `http`, `unix`, or `tcp` transports. Tools and prompts are exposed as namespaced names:

- `<tool_prefix|upstream_id>__<tool_name>`
- `<tool_prefix|upstream_id>__<prompt_name>`

this is example of conecting Torii to zotero mcp
```toml
[upstreams.zotero]
env = { "ZOTERO_LOCAL" = "true" }
enabled = true
transport = "stdio"
command = "zotero-mcp"
args = []
inherit_env = true
cwd = "/mnt/Documents/code/experiment/mcp-text-editor"
tool_prefix = "zotero"
```

[see full documentation](./docs/configuration.md)

# notes

yes, this repo is vibe coded.
