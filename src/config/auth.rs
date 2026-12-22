use serde::{Deserialize, Serialize};

#[doc = "Authentication mode applied to inbound MCP requests."]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum InboundAuthMode {
    #[doc = "No authentication is required."]
    #[default]
    None,
    #[doc = "A single static bearer token is required."]
    Bearer,
    #[doc = "JWT access tokens issued by an external identity provider are required."]
    Oauth,
}

#[doc = "Inbound authentication configuration."]
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct InboundAuthConfig {
    #[doc = "Selected authentication mode."]
    #[serde(default)]
    pub mode: InboundAuthMode,
    #[doc = "Static bearer token settings, required when mode is bearer."]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bearer: Option<BearerAuthConfig>,
    #[doc = "Resource-server settings, required when mode is oauth."]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth: Option<InboundOAuthConfig>,
}

#[doc = "Static bearer token configuration."]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BearerAuthConfig {
    #[doc = "Token value compared against the Authorization header."]
    pub token: String,
}

#[doc = "Resource-server OAuth configuration for inbound JWT validation."]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct InboundOAuthConfig {
    #[doc = "Expected token issuer."]
    pub issuer: String,
    #[doc = "Accepted token audiences."]
    pub audience: Vec<String>,
    #[doc = "Scopes that must be present on the token."]
    #[serde(default)]
    pub required_scopes: Vec<String>,
    #[doc = "Resource identifier advertised in protected resource metadata."]
    pub resource: String,
    #[doc = "Explicit JWKS location; discovered from the issuer when omitted."]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jwks_uri: Option<String>,
    #[doc = "Allowed clock skew in seconds when validating time claims."]
    #[serde(default = "default_clock_skew_secs")]
    pub clock_skew_secs: u64,
}

#[doc = "Default tolerated clock skew for JWT validation."]
pub fn default_clock_skew_secs() -> u64 {
    30
}

#[doc = "Authentication mode used when Torii connects to an upstream server."]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum OutboundAuthKind {
    #[doc = "No outbound authentication."]
    #[default]
    None,
    #[doc = "A static bearer token is sent with every request."]
    Bearer,
    #[doc = "OAuth 2.1 authorization code flow with PKCE."]
    Oauth,
}

#[doc = "Outbound OAuth client configuration for one upstream."]
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct OutboundOAuthConfig {
    #[doc = "Scopes requested during authorization."]
    #[serde(default)]
    pub scopes: Vec<String>,
    #[doc = "Static client identifier; dynamic registration is used when omitted."]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    #[doc = "Static client secret for confidential clients."]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
    #[doc = "Redirect URI registered with the authorization server."]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redirect_uri: Option<String>,
    #[doc = "Client application type used during dynamic registration."]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub application_type: Option<String>,
    #[doc = "Resource indicator requested with the authorization request."]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource: Option<String>,
    #[doc = "Additional query parameters appended to the authorization URL."]
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub extra_auth_params: std::collections::BTreeMap<String, String>,
}
