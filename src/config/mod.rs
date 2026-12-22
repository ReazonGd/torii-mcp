#[doc = "Inbound and outbound authentication configuration."]
pub mod auth;
#[doc = "Inbound server and transport configuration."]
pub mod server;
#[doc = "Upstream server configuration."]
pub mod upstream;

pub use auth::*;
pub use server::*;
pub use upstream::*;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::utils::paths;

#[doc = "Identity advertised during the MCP initialization handshake."]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct IdentityConfig {
    #[doc = "Server name reported to downstream clients."]
    pub name: String,
    #[doc = "Instructions reported to downstream clients."]
    pub instructions: Option<String>,
}

impl Default for IdentityConfig {
    fn default() -> Self {
        Self {
            name: "torii-mcp".to_string(),
            instructions: Some(
                "Aggregated MCP proxy. Tool and prompt names use the <upstream>__<name> format."
                    .to_string(),
            ),
        }
    }
}

#[doc = "Isolation strategy for upstream connections."]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum IsolationMode {
    #[doc = "Every downstream session owns its own set of upstream connections."]
    #[default]
    Session,
    #[doc = "All downstream sessions share one set of upstream connections."]
    Shared,
}

#[doc = "Strategy for exposing upstream tools to downstream clients."]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolMode {
    #[doc = "Expose every namespaced upstream tool directly in tools/list."]
    #[default]
    Direct,
    #[doc = "Expose a fixed set of meta-tools for discovery and dispatch."]
    Meta,
}

#[doc = "Global proxy behavior."]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct ProxyConfig {
    #[doc = "Isolation strategy for upstream connections."]
    pub isolation: IsolationMode,
    #[doc = "Strategy for exposing upstream tools to downstream clients."]
    pub tool_mode: ToolMode,
    #[doc = "Debounce interval for upstream list-changed notifications."]
    pub list_refresh_debounce_ms: u64,
    #[doc = "Idle session timeout in seconds; zero disables reaping."]
    pub session_idle_timeout_secs: u64,
    #[doc = "Fail catalog requests when any upstream fails to answer."]
    pub strict_catalog: bool,
}

impl Default for ProxyConfig {
    fn default() -> Self {
        Self {
            isolation: IsolationMode::Session,
            tool_mode: ToolMode::Direct,
            list_refresh_debounce_ms: 250,
            session_idle_timeout_secs: 0,
            strict_catalog: false,
        }
    }
}

#[doc = "Root configuration document."]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[doc = "Identity and instructions advertised to downstream clients."]
    #[serde(default)]
    pub torii: IdentityConfig,
    #[doc = "Inbound listeners and authentication."]
    #[serde(default)]
    pub server: ServerConfig,
    #[doc = "Upstream MCP servers keyed by stable identifier."]
    #[serde(default)]
    pub upstreams: BTreeMap<String, UpstreamConfig>,
    #[doc = "Global proxy behavior."]
    #[serde(default)]
    pub proxy: ProxyConfig,
}

#[doc = "Directories derived from the location of the configuration file."]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigDirs {
    #[doc = "Directory that contains the configuration file."]
    pub root: PathBuf,
    #[doc = "Directory that contains persisted upstream credentials."]
    pub auth: PathBuf,
    #[doc = "Directory that contains transient authorization state."]
    pub state: PathBuf,
}

impl ConfigDirs {
    #[doc = "Derive the managed directories from a configuration file path."]
    pub fn from_config_path(path: &Path) -> Self {
        let root = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .map_or_else(|| PathBuf::from("."), Path::to_path_buf);

        Self {
            auth: root.join("auth"),
            state: root.join("state"),
            root,
        }
    }

    #[doc = "Create the managed directories with restrictive permissions."]
    pub fn ensure(&self) -> std::io::Result<()> {
        for directory in [&self.root, &self.auth, &self.state] {
            std::fs::create_dir_all(directory)?;

            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700))?;
            }
        }

        Ok(())
    }
}

#[doc = "A single configuration validation problem."]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidationIssue {
    #[doc = "Dotted path of the offending field."]
    pub path: String,
    #[doc = "Human readable explanation."]
    pub message: String,
}

impl ValidationIssue {
    #[doc = "Create a validation issue."]
    pub fn new(path: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            message: message.into(),
        }
    }
}

impl std::fmt::Display for ValidationIssue {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}: {}", self.path, self.message)
    }
}

#[doc = "Configuration loading and validation failure."]
#[derive(Debug)]
pub enum ConfigError {
    #[doc = "No configuration file could be located."]
    Discovery(paths::ConfigDiscoveryError),
    #[doc = "The configuration file could not be read."]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
    #[doc = "The configuration file is not valid TOML or does not match the schema."]
    Parse { path: PathBuf, message: String },
    #[doc = "A value expansion expression failed."]
    Expansion { location: String, message: String },
    #[doc = "The normalized configuration could not be serialized."]
    Serialize { path: PathBuf, message: String },
    #[doc = "The configuration parsed but violates a semantic rule."]
    Invalid {
        path: PathBuf,
        issues: Vec<ValidationIssue>,
    },
}

impl std::fmt::Display for ConfigError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Discovery(error) => error.fmt(formatter),
            Self::Read { path, source } => {
                write!(formatter, "cannot read {}: {source}", path.display())
            }
            Self::Parse { path, message } => {
                write!(
                    formatter,
                    "invalid configuration in {}: {message}",
                    path.display()
                )
            }
            Self::Expansion { location, message } => {
                write!(formatter, "cannot expand value at {location}: {message}")
            }
            Self::Serialize { path, message } => write!(
                formatter,
                "cannot serialize normalized configuration for {}: {message}",
                path.display()
            ),
            Self::Invalid { path, issues } => {
                writeln!(formatter, "invalid configuration in {}:", path.display())?;
                for issue in issues {
                    writeln!(formatter, "  {issue}")?;
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for ConfigError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Discovery(error) => Some(error),
            Self::Read { source, .. } => Some(source),
            _ => None,
        }
    }
}

#[doc = "A configuration document together with its resolved location."]
#[derive(Debug, Clone)]
pub struct LoadedConfig {
    #[doc = "Path of the loaded configuration file."]
    pub path: PathBuf,
    #[doc = "Managed directories derived from the configuration location."]
    pub dirs: ConfigDirs,
    #[doc = "Parsed and validated configuration."]
    pub config: Config,
}

impl LoadedConfig {
    #[doc = "Discover, read, expand, parse, and validate the configuration file."]
    pub fn load(explicit: Option<&Path>) -> Result<Self, ConfigError> {
        let path = paths::discover_config(explicit).map_err(ConfigError::Discovery)?;
        Self::from_path(path)
    }

    #[doc = "Read, expand, parse, and validate a specific configuration file."]
    pub fn from_path(path: PathBuf) -> Result<Self, ConfigError> {
        let raw = std::fs::read_to_string(&path).map_err(|source| ConfigError::Read {
            path: path.clone(),
            source,
        })?;

        Self::from_source(&raw, path)
    }

    fn from_source(raw: &str, path: PathBuf) -> Result<Self, ConfigError> {
        let mut value: toml::Value = toml::from_str(raw).map_err(|source| ConfigError::Parse {
            path: path.clone(),
            message: source.to_string(),
        })?;

        let dirs = ConfigDirs::from_config_path(&path);
        expand_value(&mut value, &dirs.root, "")?;

        let config: Config =
            value
                .try_into()
                .map_err(|source: toml::de::Error| ConfigError::Parse {
                    path: path.clone(),
                    message: source.to_string(),
                })?;

        let issues = config.validate();
        if !issues.is_empty() {
            return Err(ConfigError::Invalid { path, issues });
        }

        Ok(Self { path, dirs, config })
    }

    #[doc = "Serialize the normalized configuration with secret values redacted."]
    pub fn redacted_toml(&self) -> Result<String, ConfigError> {
        let mut value =
            toml::Value::try_from(&self.config).map_err(|source| ConfigError::Serialize {
                path: self.path.clone(),
                message: source.to_string(),
            })?;

        redact_value(&mut value);

        toml::to_string_pretty(&value).map_err(|source| ConfigError::Serialize {
            path: self.path.clone(),
            message: source.to_string(),
        })
    }
}

impl Config {
    #[doc = "Collect every semantic validation problem in the document."]
    pub fn validate(&self) -> Vec<ValidationIssue> {
        Validator::default().check(self)
    }
}

#[derive(Default)]
struct Validator {
    issues: Vec<ValidationIssue>,
}

impl Validator {
    fn check(mut self, config: &Config) -> Vec<ValidationIssue> {
        self.check_identity(config);
        self.check_server(&config.server);
        self.check_upstreams(config);
        self.issues
    }

    fn push(&mut self, path: impl Into<String>, message: impl Into<String>) {
        self.issues.push(ValidationIssue::new(path, message));
    }

    fn check_identity(&mut self, config: &Config) {
        if config.torii.name.trim().is_empty() {
            self.push("torii.name", "must not be empty");
        }
    }

    fn check_server(&mut self, server: &ServerConfig) {
        if server.enabled_transport_count() == 0 {
            self.push(
                "server",
                "at least one inbound transport must be enabled: stdio, http, unix, or tcp",
            );
        }

        if !server.http.path.starts_with('/') {
            self.push("server.http.path", "must start with '/'");
        }

        if server.http.path.contains(char::is_whitespace) {
            self.push("server.http.path", "must not contain whitespace");
        }

        for (index, host) in server.http.allowed_hosts.iter().enumerate() {
            if host.trim().is_empty() {
                self.push(
                    format!("server.http.allowed_hosts[{index}]"),
                    "must not be empty",
                );
            }
        }

        for (index, origin) in server.http.allowed_origins.iter().enumerate() {
            if let Err(error) = url::Url::parse(origin) {
                self.push(
                    format!("server.http.allowed_origins[{index}]"),
                    format!("is not a valid URL: {error}"),
                );
            }
        }

        if server.unix.enabled {
            if server.unix.path.as_os_str().is_empty() {
                self.push("server.unix.path", "must not be empty");
            }

            if !cfg!(unix) {
                self.push(
                    "server.unix.enabled",
                    "Unix sockets are not supported on this platform",
                );
            }
        }

        self.check_inbound_auth(&server.auth);
    }

    fn check_inbound_auth(&mut self, auth: &InboundAuthConfig) {
        match auth.mode {
            InboundAuthMode::None => {}
            InboundAuthMode::Bearer => match &auth.bearer {
                None => self.push(
                    "server.auth.bearer",
                    "is required when server.auth.mode is bearer",
                ),
                Some(bearer) => {
                    if bearer.token.trim().is_empty() {
                        self.push("server.auth.bearer.token", "must not be empty");
                    }
                }
            },
            InboundAuthMode::Oauth => match &auth.oauth {
                None => self.push(
                    "server.auth.oauth",
                    "is required when server.auth.mode is oauth",
                ),
                Some(oauth) => {
                    self.check_url("server.auth.oauth.issuer", &oauth.issuer);
                    self.check_url("server.auth.oauth.resource", &oauth.resource);

                    if oauth.audience.is_empty() {
                        self.push("server.auth.oauth.audience", "must not be empty");
                    }

                    for (index, audience) in oauth.audience.iter().enumerate() {
                        if audience.trim().is_empty() {
                            self.push(
                                format!("server.auth.oauth.audience[{index}]"),
                                "must not be empty",
                            );
                        }
                    }

                    for (index, scope) in oauth.required_scopes.iter().enumerate() {
                        if scope.trim().is_empty() {
                            self.push(
                                format!("server.auth.oauth.required_scopes[{index}]"),
                                "must not be empty",
                            );
                        }
                    }

                    if let Some(uri) = &oauth.jwks_uri {
                        self.check_url("server.auth.oauth.jwks_uri", uri);
                    }

                    if oauth.clock_skew_secs > 300 {
                        self.push(
                            "server.auth.oauth.clock_skew_secs",
                            "must not exceed 300 seconds",
                        );
                    }
                }
            },
        }
    }

    fn check_upstreams(&mut self, config: &Config) {
        let mut prefixes: BTreeMap<String, String> = BTreeMap::new();

        for (id, upstream) in &config.upstreams {
            let base = format!("upstreams.{id}");

            if id.is_empty() {
                self.push(base.to_string(), "upstream identifier must not be empty");
            } else if id.len() > 64 {
                self.push(
                    format!("upstreams.{id}"),
                    "upstream identifier must be at most 64 characters",
                );
            } else if !is_identifier(id) {
                self.push(
                    format!("upstreams.{id}"),
                    "upstream identifier may only contain letters, digits, '.', '_', and '-'",
                );
            }

            self.check_upstream_transport(&base, upstream);
            self.check_upstream_auth(&base, upstream);

            if upstream.request_timeout_secs == 0 {
                self.push(
                    format!("{base}.request_timeout_secs"),
                    "must be greater than zero",
                );
            }

            if upstream.startup_timeout_secs == 0 {
                self.push(
                    format!("{base}.startup_timeout_secs"),
                    "must be greater than zero",
                );
            }

            if upstream.max_concurrent_requests == 0 {
                self.push(
                    format!("{base}.max_concurrent_requests"),
                    "must be greater than zero",
                );
            }

            let prefix = upstream.effective_prefix(id);

            if prefix.is_empty() {
                self.push(format!("{base}.tool_prefix"), "must not be empty");
            } else if prefix.len() > 100 {
                self.push(
                    format!("{base}.tool_prefix"),
                    "must be at most 100 characters",
                );
            } else if !is_identifier(prefix) {
                self.push(
                    format!("{base}.tool_prefix"),
                    "may only contain letters, digits, '.', '_', and '-'",
                );
            }

            if upstream.enabled
                && let Some(other) = prefixes.insert(prefix.to_string(), id.clone())
            {
                self.push(
                    format!("{base}.tool_prefix"),
                    format!("duplicates the prefix used by upstream `{other}`"),
                );
            }
        }
    }

    fn check_upstream_transport(&mut self, base: &str, upstream: &UpstreamConfig) {
        match upstream.transport {
            UpstreamTransport::Stdio => {
                match upstream.command.as_deref() {
                    None => self.push(
                        format!("{base}.command"),
                        "is required when transport is stdio",
                    ),
                    Some(command) if command.trim().is_empty() => {
                        self.push(format!("{base}.command"), "must not be empty");
                    }
                    Some(_) => {}
                }

                self.reject_present(base, "url", upstream.url.is_some());
                self.reject_present(base, "path", upstream.path.is_some());
                self.reject_present(base, "address", upstream.address.is_some());
                self.reject_present(base, "headers", !upstream.headers.is_empty());
            }
            UpstreamTransport::Http => {
                match upstream.url.as_deref() {
                    None => self.push(format!("{base}.url"), "is required when transport is http"),
                    Some(url) => self.check_url(&format!("{base}.url"), url),
                }

                self.reject_present(base, "command", upstream.command.is_some());
                self.reject_present(base, "args", !upstream.args.is_empty());
                self.reject_present(base, "env", !upstream.env.is_empty());
                self.reject_present(base, "cwd", upstream.cwd.is_some());
                self.reject_present(base, "path", upstream.path.is_some());
                self.reject_present(base, "address", upstream.address.is_some());
            }
            UpstreamTransport::Unix => {
                if !cfg!(unix) {
                    self.push(
                        format!("{base}.transport"),
                        "Unix sockets are not supported on this platform",
                    );
                }
                if upstream.path.is_none() {
                    self.push(format!("{base}.path"), "is required when transport is unix");
                }

                self.reject_present(base, "command", upstream.command.is_some());
                self.reject_present(base, "args", !upstream.args.is_empty());
                self.reject_present(base, "env", !upstream.env.is_empty());
                self.reject_present(base, "cwd", upstream.cwd.is_some());
                self.reject_present(base, "url", upstream.url.is_some());
                self.reject_present(base, "address", upstream.address.is_some());
            }
            UpstreamTransport::Tcp => {
                if upstream.address.is_none() {
                    self.push(
                        format!("{base}.address"),
                        "is required when transport is tcp",
                    );
                }

                self.reject_present(base, "command", upstream.command.is_some());
                self.reject_present(base, "args", !upstream.args.is_empty());
                self.reject_present(base, "env", !upstream.env.is_empty());
                self.reject_present(base, "cwd", upstream.cwd.is_some());
                self.reject_present(base, "url", upstream.url.is_some());
                self.reject_present(base, "path", upstream.path.is_some());
            }
            UpstreamTransport::InMemory => {
                self.reject_present(base, "command", upstream.command.is_some());
                self.reject_present(base, "url", upstream.url.is_some());
                self.reject_present(base, "path", upstream.path.is_some());
                self.reject_present(base, "address", upstream.address.is_some());
            }
        }
    }

    fn check_upstream_auth(&mut self, base: &str, upstream: &UpstreamConfig) {
        match upstream.auth {
            OutboundAuthKind::None => {
                if upstream.bearer_token.is_some() {
                    self.push(
                        format!("{base}.bearer_token"),
                        "is only valid when auth is bearer",
                    );
                }

                if upstream.oauth.is_some() {
                    self.push(format!("{base}.oauth"), "is only valid when auth is oauth");
                }
            }
            OutboundAuthKind::Bearer => {
                match upstream.bearer_token.as_deref() {
                    None => self.push(
                        format!("{base}.bearer_token"),
                        "is required when auth is bearer",
                    ),
                    Some(token) if token.trim().is_empty() => {
                        self.push(format!("{base}.bearer_token"), "must not be empty");
                    }
                    Some(_) => {}
                }

                if upstream.oauth.is_some() {
                    self.push(format!("{base}.oauth"), "is only valid when auth is oauth");
                }
            }
            OutboundAuthKind::Oauth => {
                if upstream.bearer_token.is_some() {
                    self.push(
                        format!("{base}.bearer_token"),
                        "is only valid when auth is bearer",
                    );
                }

                if let Some(oauth) = &upstream.oauth {
                    for (index, scope) in oauth.scopes.iter().enumerate() {
                        if scope.trim().is_empty() {
                            self.push(format!("{base}.oauth.scopes[{index}]"), "must not be empty");
                        }
                    }

                    if let Some(uri) = &oauth.redirect_uri {
                        self.check_url(&format!("{base}.oauth.redirect_uri"), uri);
                    }

                    if let Some(resource) = &oauth.resource {
                        self.check_url(&format!("{base}.oauth.resource"), resource);
                    }
                }
            }
        }
    }

    fn reject_present(&mut self, base: &str, field: &str, present: bool) {
        if present {
            self.push(
                format!("{base}.{field}"),
                "is not valid for the selected transport",
            );
        }
    }

    fn check_url(&mut self, path: &str, value: &str) {
        match url::Url::parse(value) {
            Ok(parsed) => {
                if !matches!(parsed.scheme(), "http" | "https") {
                    self.push(path, "must use the http or https scheme");
                }
            }
            Err(error) => self.push(path, format!("is not a valid URL: {error}")),
        }
    }
}

fn is_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-')
        })
}

#[doc = "Expand environment and file expressions in every string value."]
pub fn expand_value(
    value: &mut toml::Value,
    base: &Path,
    location: &str,
) -> Result<(), ConfigError> {
    expand_value_with(value, base, location, &|name| std::env::var(name).ok())
}

fn expand_value_with<F>(
    value: &mut toml::Value,
    base: &Path,
    location: &str,
    environment: &F,
) -> Result<(), ConfigError>
where
    F: Fn(&str) -> Option<String>,
{
    match value {
        toml::Value::String(text) => {
            *text = expand_string_with(text, base, location, environment)?;
        }
        toml::Value::Array(items) => {
            for (index, item) in items.iter_mut().enumerate() {
                expand_value_with(item, base, &format!("{location}[{index}]"), environment)?;
            }
        }
        toml::Value::Table(table) => {
            for (key, child) in table.iter_mut() {
                let child_location = if location.is_empty() {
                    key.clone()
                } else {
                    format!("{location}.{key}")
                };
                expand_value_with(child, base, &child_location, environment)?;
            }
        }
        _ => {}
    }

    Ok(())
}

fn expand_string_with<F>(
    input: &str,
    base: &Path,
    location: &str,
    environment: &F,
) -> Result<String, ConfigError>
where
    F: Fn(&str) -> Option<String>,
{
    let mut output = String::with_capacity(input.len());
    let mut rest = input;

    while let Some(start) = rest.find("${") {
        output.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find('}') else {
            return Err(ConfigError::Expansion {
                location: location.to_string(),
                message: "unterminated expression; expected a closing '}'".to_string(),
            });
        };

        let expression = &after[..end];
        output.push_str(&resolve_expression(
            expression,
            base,
            location,
            environment,
        )?);
        rest = &after[end + 1..];
    }

    output.push_str(rest);
    Ok(output)
}

fn resolve_expression<F>(
    expression: &str,
    base: &Path,
    location: &str,
    environment: &F,
) -> Result<String, ConfigError>
where
    F: Fn(&str) -> Option<String>,
{
    if let Some(name) = expression.strip_prefix("env:") {
        if name.is_empty() {
            return Err(ConfigError::Expansion {
                location: location.to_string(),
                message: "environment variable name must not be empty".to_string(),
            });
        }

        return environment(name).ok_or_else(|| ConfigError::Expansion {
            location: location.to_string(),
            message: format!("environment variable `{name}` is not set"),
        });
    }

    if let Some(path) = expression.strip_prefix("file:") {
        if path.is_empty() {
            return Err(ConfigError::Expansion {
                location: location.to_string(),
                message: "file path must not be empty".to_string(),
            });
        }

        let path = Path::new(path);
        let resolved = if path.is_absolute() {
            path.to_path_buf()
        } else {
            base.join(path)
        };

        let contents =
            std::fs::read_to_string(&resolved).map_err(|source| ConfigError::Expansion {
                location: location.to_string(),
                message: format!("cannot read {}: {source}", resolved.display()),
            })?;

        return Ok(contents.trim_end_matches(['\r', '\n']).to_string());
    }

    Err(ConfigError::Expansion {
        location: location.to_string(),
        message: format!(
            "unknown expression `${{{expression}}}`; expected ${{env:NAME}} or ${{file:PATH}}"
        ),
    })
}

#[doc = "Redact secret fields inside a parsed TOML configuration tree."]
pub fn redact_value(value: &mut toml::Value) {
    match value {
        toml::Value::Table(table) => {
            for (key, child) in table.iter_mut() {
                if is_secret_key(key) {
                    *child = toml::Value::String("***".to_string());
                } else {
                    redact_value(child);
                }
            }
        }
        toml::Value::Array(items) => {
            for item in items {
                redact_value(item);
            }
        }
        _ => {}
    }
}

fn is_secret_key(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    key.contains("token")
        || key.contains("secret")
        || key.contains("password")
        || key.contains("api_key")
        || key.contains("apikey")
        || key.contains("authorization")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn load(source: &str) -> Result<LoadedConfig, ConfigError> {
        LoadedConfig::from_source(source, PathBuf::from("/tmp/torii-test/torii.toml"))
    }

    fn minimal() -> &'static str {
        r#"
[torii]
name = "test"

[server.stdio]
enabled = true

[server.http]
enabled = false

[server.unix]
enabled = false

[server.tcp]
enabled = false
"#
    }

    #[test]
    fn minimal_configuration_loads() {
        let loaded = load(minimal()).expect("configuration loads");
        assert_eq!(loaded.config.torii.name, "test");
        assert_eq!(
            loaded.config.server.exit_on_stdio_close,
            ExitOnStdioClose::True
        );
    }

    #[test]
    fn unknown_fields_are_rejected() {
        let source = minimal().replace("name = \"test\"", "name = \"test\"\nunknown = true");
        let error = load(&source).expect_err("configuration fails");
        let text = error.to_string();
        assert!(text.contains("unknown"), "{text}");
    }

    #[test]
    fn missing_transport_is_rejected() {
        let source = r#"
[upstreams.example]
command = "example"
"#;
        let error = load(source).expect_err("configuration fails");
        assert!(error.to_string().contains("transport"), "{error}");
    }

    #[test]
    fn stdio_upstream_requires_a_command() {
        let source = format!(
            "{}\n[upstreams.example]\ntransport = \"stdio\"\n",
            minimal()
        );
        let error = load(&source).expect_err("configuration fails");
        let text = error.to_string();
        assert!(text.contains("upstreams.example.command"), "{text}");
    }

    #[test]
    fn duplicate_prefixes_are_rejected() {
        let source = format!(
            "{}\n[upstreams.one]\ntransport = \"stdio\"\ncommand = \"one\"\ntool_prefix = \"shared\"\n\n[upstreams.two]\ntransport = \"stdio\"\ncommand = \"two\"\ntool_prefix = \"shared\"\n",
            minimal()
        );
        let error = load(&source).expect_err("configuration fails");
        let text = error.to_string();
        assert!(text.contains("duplicates the prefix"), "{text}");
    }

    #[test]
    fn environment_expansion_uses_the_environment() {
        let mut value = toml::Value::String("${env:TORII_TEST_VALUE}".to_string());
        expand_value_with(&mut value, Path::new("/tmp"), "test", &|name| {
            (name == "TORII_TEST_VALUE").then(|| "resolved".to_string())
        })
        .expect("expansion succeeds");

        assert_eq!(value.as_str(), Some("resolved"));
    }

    #[test]
    fn missing_environment_variable_is_an_error() {
        let mut value = toml::Value::String("${env:TORII_TEST_MISSING}".to_string());
        let error = expand_value_with(&mut value, Path::new("/tmp"), "test", &|_| None)
            .expect_err("expansion fails");

        let text = error.to_string();
        assert!(text.contains("TORII_TEST_MISSING"), "{text}");
    }

    #[test]
    fn file_expansion_trims_the_trailing_newline() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let secret = directory.path().join("secret.txt");
        std::fs::write(&secret, "value\n").expect("write secret");

        let mut value = toml::Value::String(format!("pre-{}-${{file:{}}}", "x", secret.display()));
        expand_value(&mut value, directory.path(), "test").expect("expansion succeeds");

        assert_eq!(value.as_str(), Some("pre-x-value"));
    }

    #[test]
    fn unknown_expression_is_an_error() {
        let mut value = toml::Value::String("${unknown:thing}".to_string());
        let error =
            expand_value(&mut value, Path::new("/tmp"), "test").expect_err("expansion fails");
        assert!(error.to_string().contains("unknown expression"), "{error}");
    }

    #[test]
    fn normalized_configuration_round_trips() {
        let source = r#"
[torii]
name = "round-trip"
instructions = "hello"

[server]
exit_on_stdio_close = "auto"
shutdown_timeout_secs = 3

[server.http]
enabled = true
bind = "127.0.0.1:9000"
path = "/mcp"
allowed_hosts = ["localhost"]
allowed_origins = ["http://localhost:5173"]
json_response = true
sse_keep_alive_secs = 10

[server.unix]
enabled = false

[server.tcp]
enabled = false

[upstreams.filesystem]
transport = "stdio"
command = "npx"
args = ["-y", "server"]
env = { NODE_NO_WARNINGS = "1" }
expose = ["tools", "prompts"]
restart = "always"
startup = "eager"

[upstreams.docs]
transport = "http"
url = "https://example.com/mcp"
auth = "oauth"

[upstreams.docs.oauth]
scopes = ["read"]

[proxy]
list_refresh_debounce_ms = 10
strict_catalog = true
"#;

        let first = load(source).expect("configuration loads");
        let printed = first.redacted_toml().expect("configuration prints");
        let second = load(&printed).expect("printed configuration loads");

        assert_eq!(first.config, second.config);
    }

    #[test]
    fn redaction_hides_secret_values() {
        let source = r#"
[server.auth]
mode = "bearer"

[server.auth.bearer]
token = "super-secret-value"

[upstreams.remote]
transport = "http"
url = "https://example.com/mcp"
auth = "bearer"
bearer_token = "another-secret"
"#;

        let loaded = load(source).expect("configuration loads");
        let printed = loaded.redacted_toml().expect("configuration prints");

        assert!(!printed.contains("super-secret-value"), "{printed}");
        assert!(!printed.contains("another-secret"), "{printed}");
        assert!(printed.contains("***"), "{printed}");
    }

    #[test]
    fn transport_specific_fields_are_rejected() {
        let source = format!(
            "{}\n[upstreams.one]\ntransport = \"stdio\"\ncommand = \"one\"\nurl = \"https://example.com\"\n",
            minimal()
        );
        let error = load(&source).expect_err("configuration fails");
        assert!(error.to_string().contains("upstreams.one.url"), "{error}");
    }

    #[test]
    fn exit_on_stdio_close_accepts_booleans_and_auto() {
        for (value, expected) in [
            ("false", ExitOnStdioClose::False),
            ("true", ExitOnStdioClose::True),
            ("\"auto\"", ExitOnStdioClose::Auto),
        ] {
            let source = format!("{}\n", minimal()).replace(
                "name = \"test\"",
                &format!("name = \"test\"\n[server]\nexit_on_stdio_close = {value}"),
            );
            let loaded = load(&source).expect("configuration loads");
            assert_eq!(loaded.config.server.exit_on_stdio_close, expected);
        }
    }
}
