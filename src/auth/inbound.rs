use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use jsonwebtoken::jwk::JwkSet;
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode};
use serde::Deserialize;
use tokio::sync::RwLock;

use crate::config::InboundOAuthConfig;

#[doc = "Decoded token subject and scopes exposed to downstream handlers."]
#[derive(Debug, Clone)]
pub struct Principal {
    #[doc = "Token subject identifier."]
    pub subject: String,
    #[doc = "Granted scopes parsed from the token."]
    pub scopes: Vec<String>,
}

#[doc = "Error produced while validating an inbound access token."]
#[derive(Debug)]
pub enum VerifyError {
    #[doc = "The Authorization header is missing or malformed."]
    MissingBearer,
    #[doc = "The token failed cryptographic or claim validation."]
    Invalid(String),
    #[doc = "The identity provider's JWKS could not be reached."]
    Provider(String),
}

impl std::fmt::Display for VerifyError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingBearer => formatter.write_str("missing or malformed bearer token"),
            Self::Invalid(message) => write!(formatter, "invalid token: {message}"),
            Self::Provider(message) => {
                write!(formatter, "identity provider unavailable: {message}")
            }
        }
    }
}

impl std::error::Error for VerifyError {}

#[doc = "Claims read from an access token for validation and principal construction."]
#[derive(Deserialize)]
struct Claims {
    #[serde(rename = "sub")]
    subject: String,
    #[serde(default)]
    scope: Option<String>,
    #[serde(default)]
    scp: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct DiscoveryDocument {
    jwks_uri: Option<String>,
}

#[doc = "Cached signing keys fetched from an identity provider JWKS endpoint."]
#[derive(Clone)]
struct KeyCache {
    keys: Vec<(String, DecodingKey)>,
    expires_at: Instant,
}

#[doc = "Validates JWTs against an external identity provider JWKS with key caching."]
#[derive(Clone)]
pub struct JwtValidator {
    issuer: String,
    audience: Vec<String>,
    required_scopes: Vec<String>,
    configured_jwks_uri: Option<String>,
    resolved_jwks_uri: Arc<RwLock<Option<String>>>,
    algorithms: Vec<Algorithm>,
    leeway: u64,
    http: reqwest::Client,
    cache: Arc<RwLock<Option<KeyCache>>>,
}

impl JwtValidator {
    #[doc = "Build a validator from resource-server configuration."]
    pub fn new(config: &InboundOAuthConfig) -> Self {
        let algorithms = vec![
            Algorithm::RS256,
            Algorithm::RS384,
            Algorithm::RS512,
            Algorithm::ES256,
            Algorithm::ES384,
        ];
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            issuer: config.issuer.clone(),
            audience: config.audience.clone(),
            required_scopes: config.required_scopes.clone(),
            configured_jwks_uri: config.jwks_uri.clone(),
            resolved_jwks_uri: Arc::new(RwLock::new(config.jwks_uri.clone())),
            algorithms,
            leeway: config.clock_skew_secs,
            http,
            cache: Arc::new(RwLock::new(None)),
        }
    }

    #[doc = "Validate an access token and return its principal."]
    pub async fn verify(&self, token: &str) -> Result<Principal, VerifyError> {
        let header = jsonwebtoken::decode_header(token)
            .map_err(|error| VerifyError::Invalid(format!("malformed header: {error}")))?;
        if !self.algorithms.contains(&header.alg) {
            return Err(VerifyError::Invalid(format!(
                "algorithm {:?} is not allowed",
                header.alg
            )));
        }

        let key = self.key_for(&header).await?;

        let mut validation = Validation::new(header.alg);
        validation.validate_exp = true;
        validation.validate_nbf = true;
        validation.leeway = self.leeway;
        validation.set_issuer(&[self.issuer.as_str()]);
        validation.set_audience(&self.audience);

        let data = decode::<Claims>(token, &key, &validation)
            .map_err(|error| VerifyError::Invalid(error.to_string()))?;

        let scopes = collect_scopes(data.claims.scope.as_deref(), data.claims.scp.as_deref());
        if !self.scopes_satisfied(&scopes) {
            return Err(VerifyError::Invalid(
                "required scopes are missing".to_string(),
            ));
        }

        Ok(Principal {
            subject: data.claims.subject,
            scopes,
        })
    }

    fn scopes_satisfied(&self, granted: &[String]) -> bool {
        if self.required_scopes.is_empty() {
            return true;
        }
        let granted_set: HashSet<&str> = granted.iter().map(String::as_str).collect();
        self.required_scopes
            .iter()
            .all(|scope| granted_set.contains(scope.as_str()))
    }

    async fn key_for(&self, header: &jsonwebtoken::Header) -> Result<DecodingKey, VerifyError> {
        let now = Instant::now();
        let candidate = {
            let cache = self.cache.read().await;
            cache.as_ref().and_then(|cache| {
                (now < cache.expires_at).then(|| find_key(&cache.keys, header.kid.as_deref()))
            })
        };
        if let Some(Some(key)) = candidate {
            return Ok(key.clone());
        }

        let keys = self.refresh_keys().await?;
        if let Some(key) = find_key(&keys, header.kid.as_deref()) {
            return Ok(key.clone());
        }
        Err(VerifyError::Invalid(format!(
            "no signing key matches kid {:?}",
            header.kid
        )))
    }

    async fn jwks_uri(&self) -> String {
        if let Some(uri) = &self.configured_jwks_uri {
            return uri.clone();
        }
        if let Some(cached) = self.resolved_jwks_uri.read().await.clone() {
            return cached;
        }

        let base = self.issuer.trim_end_matches('/');
        for suffix in [
            "/.well-known/openid-configuration",
            "/.well-known/oauth-authorization-server",
        ] {
            let discovery_url = format!("{base}{suffix}");
            if let Ok(response) = self.http.get(&discovery_url).send().await
                && response.status().is_success()
                && let Ok(doc) = response.json::<DiscoveryDocument>().await
                && let Some(uri) = doc.jwks_uri
                && !uri.trim().is_empty()
            {
                *self.resolved_jwks_uri.write().await = Some(uri.clone());
                return uri;
            }
        }

        let fallback = format!("{base}/.well-known/jwks.json");
        *self.resolved_jwks_uri.write().await = Some(fallback.clone());
        fallback
    }

    async fn refresh_keys(&self) -> Result<Vec<(String, DecodingKey)>, VerifyError> {
        let uri = self.jwks_uri().await;
        let response = self
            .http
            .get(&uri)
            .send()
            .await
            .map_err(|error| VerifyError::Provider(format!("jwks fetch failed: {error}")))?;
        if !response.status().is_success() {
            return Err(VerifyError::Provider(format!(
                "jwks endpoint returned {}",
                response.status()
            )));
        }
        let jwks: JwkSet = response
            .json()
            .await
            .map_err(|error| VerifyError::Provider(format!("jwks parse failed: {error}")))?;

        let keys = jwks
            .keys
            .into_iter()
            .filter_map(|jwk| {
                let kid = jwk.common.key_id.clone().unwrap_or_default();
                DecodingKey::from_jwk(&jwk).ok().map(|key| (kid, key))
            })
            .collect::<Vec<_>>();

        if keys.is_empty() {
            return Err(VerifyError::Provider(
                "jwks endpoint returned no usable keys".to_string(),
            ));
        }

        let mut cache = self.cache.write().await;
        *cache = Some(KeyCache {
            keys: keys.clone(),
            expires_at: Instant::now() + Duration::from_secs(300),
        });
        Ok(keys)
    }
}

fn collect_scopes(scope: Option<&str>, scp: Option<&[String]>) -> Vec<String> {
    let mut scopes = Vec::new();
    if let Some(scope) = scope {
        for item in scope.split_whitespace() {
            if !item.is_empty() {
                scopes.push(item.to_string());
            }
        }
    }
    if let Some(scp) = scp {
        for item in scp {
            if !item.trim().is_empty() && !scopes.iter().any(|existing| existing == item) {
                scopes.push(item.clone());
            }
        }
    }
    scopes
}

fn find_key(keys: &[(String, DecodingKey)], kid: Option<&str>) -> Option<DecodingKey> {
    if let Some(kid) = kid {
        return keys
            .iter()
            .find(|(candidate, _)| candidate == kid)
            .map(|(_, key)| key.clone());
    }
    keys.first().map(|(_, key)| key.clone())
}

#[doc = "Extract the bearer token from an Authorization header value."]
pub fn bearer_token(header_value: Option<&str>) -> Option<&str> {
    header_value?.strip_prefix("Bearer ")?.trim().into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Json, Router, extract::State, routing::get};
    use base64::Engine;
    use jsonwebtoken::{EncodingKey, Header, encode};
    use serde::Serialize;

    const KEY1_PEM: &str = "-----BEGIN PRIVATE KEY-----\n\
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

    const KEY1_N: &str = "ykV2rHiSw_4FDgP60gGE2bWWS326qmXbE0Dg3Y2eEkoWMAfhXKMIPUSsukk7pq5zzjJa1ykgG0fIF7QtFZ25GZ5nkVYG254xdHaqy39Gede86yc_zrfpoLbVOH1WXejo4I_TP4RovA73rPhW5lWIkUVD7LC889OV8b-TVkjb9DJm_FXsKj2RGDjA7ROzI7SWLf4tNIadSM5ZKTLB3NdpM3WNClJn_xzI_I_XT8L47_S2N-8Gbwm7HSEvjTNWKMTHPOoS6H926GQJ4FmXuCJZLme6hPuM0Y2H_w7iZS3LlIJagx8K78fEVJH7T7Ed61FxHuZ-zaEpftxqNnpuYUcL8w";

    const KEY2_PEM: &str = "-----BEGIN PRIVATE KEY-----\n\
MIIEvwIBADANBgkqhkiG9w0BAQEFAASCBKkwggSlAgEAAoIBAQClYhM1EpcEmCFY\n\
nb5LKrUi7spX1+awgLw8G9y5xqoba1ZDox//pHPNw13HPDSU1ljiERaqZElar7Ry\n\
1P23t/A4FgITV4uHC91WppslqyyWJp/KTf5mW8ysyrSb9r0e/8jxcxToNX4wc2SN\n\
Wsi4aqA1d73wBnZYY6eRaiu8/Nktl3oBcxAR6Bra1FjnCnp/A0XA9PgWXQxUdotM\n\
LxHxrc1um6f6Cro6Akqg3EymOk/0F/OVUcX9k1mOvp0249xvL85saJxWy0YxpuEi\n\
jj6v9lRjI2G+PEfjhrdXmSJKoF8LvC5Sf6GdUpRfWdJDpN5Auz59tWZSHj7dq5Z6\n\
nN0O5MUtAgMBAAECggEAHmR6YqW2ro+1ixc8Fgy0aoXHFiMVYCjcTtCQ/OwDLVRJ\n\
r1beRcjnRjBJvtgz0olcnrjkuS4CZAHHr9WwBa/uG6SBv6O2Prxhse+eseq14Ccb\n\
dN5l6tIieDutOr86jKSVfTe4px7TgJxoJWkCW4+uvvyxIVfSrlYsAHdqL8oosC2r\n\
Fnp9ICZ/dA3HbtTMbkSzKOlJmZSFkuiutjWllHxmBJbek13AWuGCG9u2SVYw4iw0\n\
KA7w8qyAbzfz3ImTVYvfIHu6fJqVdk3NC6XsccFUTwsrBl3rhJInT7PdD2r5xXxb\n\
WM7k/UDzBNN8A4awSwOremi9mxYpDlaPkt4Ho5bdUQKBgQDdoNIRBf4wYrmBYKoW\n\
oo/qZBR2fYK13QF7lnCNyHrpl8/vcbQAF3sSCt824NsRWg4YIunyTqh5iddMLVlZ\n\
lAsjof8OE1bAOXOiwlJVB9MbWwsoWWLDAfjSSceCjjtixXBfHw0MI/dQidBgCpVY\n\
g9Bs486Gj43kOrLIoagdsM5lnQKBgQC/CC/hkSn5NYADwCqN2cJMGqO8TZ7dr+bq\n\
azrEM7Ma6cY6Xm0KgBlsmg1inBwQ66YAPDTYOWk08+rRFoTi61CGXzNxveHJnQHM\n\
6yxo8Y4EHNMq9z7AoEjaXCthvL6TJN+4wFTbSSORoqEMg3Om4dLQ1ZQKLKVnqUF9\n\
hJQr5xIQ0QKBgQCN/6pYKeTRD5AXqt2PnxxiazkJKiWDbFS04JDA5wCJhjE+EzXn\n\
ESRTTQ/zU2JI3dBF+qi2DVu4c260aiHjWQ1CCVsno5BjnOvQDn096cOCtXSSp6K1\n\
mx/XbFod9g9qm2ICMBzl+G1O9t3Bi0Zg7iOugM8kO/oHjuxZy+mxDEVRqQKBgQCy\n\
Wu55Z5MMvcqbtdsFPX6Ol4Cv2risugKacysW7D4YrpMJBAhCeX9DSkGdA6ugkKMY\n\
LR4ZkuCLNADU3nWLd7BjBJd/Zo1cM17u99Mq1/yEEnWF8/l+1yet18gZJKO5tf+6\n\
+rc/VXYEDxbWHBTqhoTRvdbN+QklU311t0awBrlzQQKBgQC77ESykwYg8BMMfJpl\n\
kRScNgnHkagW2VddldRwUjo3BrBCaAFeGMqlp//hlAknLAjepGZbRzVxRrCNbI+L\n\
gpENRVAaZyYDDLIjcrLGvPee7fJesvsSO11rS0S4xRmPY0DMkcgLgXhUiWcOhbHc\n\
y+fQyKM0yi37MmA8wyFUZIVshQ==\n\
-----END PRIVATE KEY-----";

    const KEY2_N: &str = "pWITNRKXBJghWJ2-Syq1Iu7KV9fmsIC8PBvcucaqG2tWQ6Mf_6RzzcNdxzw0lNZY4hEWqmRJWq-0ctT9t7fwOBYCE1eLhwvdVqabJassliafyk3-ZlvMrMq0m_a9Hv_I8XMU6DV-MHNkjVrIuGqgNXe98AZ2WGOnkWorvPzZLZd6AXMQEega2tRY5wp6fwNFwPT4Fl0MVHaLTC8R8a3Nbpun-gq6OgJKoNxMpjpP9BfzlVHF_ZNZjr6dNuPcby_ObGicVstGMabhIo4-r_ZUYyNhvjxH44a3V5kiSqBfC7wuUn-hnVKUX1nSQ6TeQLs-fbVmUh4-3auWepzdDuTFLQ";

    #[derive(Serialize)]
    struct TestClaims {
        sub: String,
        iss: String,
        aud: String,
        exp: usize,
        nbf: usize,
        #[serde(skip_serializing_if = "Option::is_none")]
        scope: Option<String>,
    }

    type SharedKeys = Arc<RwLock<Vec<(&'static str, &'static str)>>>;

    async fn spawn_jwks_server(active_keys: SharedKeys) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("addr");
        let app = Router::new()
            .route(
                "/.well-known/jwks.json",
                get(|State(keys): State<SharedKeys>| async move {
                    let list = keys.read().await;
                    let entries: Vec<serde_json::Value> = list
                        .iter()
                        .map(|(kid, n)| {
                            serde_json::json!({
                                "kty": "RSA",
                                "use": "sig",
                                "alg": "RS256",
                                "kid": kid,
                                "n": n,
                                "e": "AQAB"
                            })
                        })
                        .collect();
                    Json(serde_json::json!({ "keys": entries }))
                }),
            )
            .with_state(active_keys);
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        format!("http://{addr}")
    }

    fn sign_rs256(kid: &str, pem: &str, claims: &TestClaims) -> String {
        let mut header = Header::new(Algorithm::RS256);
        header.kid = Some(kid.to_string());
        let key = EncodingKey::from_rsa_pem(pem.as_bytes()).expect("rsa pem");
        encode(&header, claims, &key).expect("encode jwt")
    }

    fn now_secs() -> usize {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("time")
            .as_secs() as usize
    }

    #[tokio::test]
    async fn validates_tokens_and_rejects_invalid_claims_or_algorithms() {
        let keys = Arc::new(RwLock::new(vec![("kid-1", KEY1_N)]));
        let issuer = spawn_jwks_server(keys.clone()).await;
        let validator = JwtValidator::new(&InboundOAuthConfig {
            issuer: issuer.clone(),
            audience: vec!["torii-mcp".to_string()],
            required_scopes: vec!["mcp:use".to_string()],
            resource: "http://127.0.0.1:8080/mcp".to_string(),
            jwks_uri: None,
            clock_skew_secs: 5,
        });

        let now = now_secs();
        let valid = sign_rs256(
            "kid-1",
            KEY1_PEM,
            &TestClaims {
                sub: "user-42".to_string(),
                iss: issuer.clone(),
                aud: "torii-mcp".to_string(),
                exp: now + 300,
                nbf: now - 10,
                scope: Some("openid mcp:use".to_string()),
            },
        );
        let principal = validator.verify(&valid).await.expect("valid token");
        assert_eq!(principal.subject, "user-42");

        let expired = sign_rs256(
            "kid-1",
            KEY1_PEM,
            &TestClaims {
                sub: "user-42".to_string(),
                iss: issuer.clone(),
                aud: "torii-mcp".to_string(),
                exp: now.saturating_sub(120),
                nbf: now.saturating_sub(240),
                scope: Some("mcp:use".to_string()),
            },
        );
        assert!(matches!(
            validator.verify(&expired).await,
            Err(VerifyError::Invalid(_))
        ));

        let wrong_aud = sign_rs256(
            "kid-1",
            KEY1_PEM,
            &TestClaims {
                sub: "user-42".to_string(),
                iss: issuer.clone(),
                aud: "other-api".to_string(),
                exp: now + 300,
                nbf: now - 10,
                scope: Some("mcp:use".to_string()),
            },
        );
        assert!(matches!(
            validator.verify(&wrong_aud).await,
            Err(VerifyError::Invalid(_))
        ));

        let wrong_scope = sign_rs256(
            "kid-1",
            KEY1_PEM,
            &TestClaims {
                sub: "user-42".to_string(),
                iss: issuer.clone(),
                aud: "torii-mcp".to_string(),
                exp: now + 300,
                nbf: now - 10,
                scope: Some("mcp:read".to_string()),
            },
        );
        assert!(matches!(
            validator.verify(&wrong_scope).await,
            Err(VerifyError::Invalid(_))
        ));

        let wrong_iss = sign_rs256(
            "kid-1",
            KEY1_PEM,
            &TestClaims {
                sub: "user-42".to_string(),
                iss: "https://wrong.example.com".to_string(),
                aud: "torii-mcp".to_string(),
                exp: now + 300,
                nbf: now - 10,
                scope: Some("mcp:use".to_string()),
            },
        );
        assert!(matches!(
            validator.verify(&wrong_iss).await,
            Err(VerifyError::Invalid(_))
        ));

        let hs256_token = encode(
            &Header::new(Algorithm::HS256),
            &TestClaims {
                sub: "user-42".to_string(),
                iss: issuer.clone(),
                aud: "torii-mcp".to_string(),
                exp: now + 300,
                nbf: now - 10,
                scope: Some("mcp:use".to_string()),
            },
            &EncodingKey::from_secret(b"secret"),
        )
        .expect("hs256");
        assert!(matches!(
            validator.verify(&hs256_token).await,
            Err(VerifyError::Invalid(_))
        ));

        let alg_none_header = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(br#"{"alg":"none","typ":"JWT"}"#);
        let alg_none_payload = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(
            serde_json::to_vec(&TestClaims {
                sub: "user-42".to_string(),
                iss: issuer.clone(),
                aud: "torii-mcp".to_string(),
                exp: now + 300,
                nbf: now - 10,
                scope: Some("mcp:use".to_string()),
            })
            .expect("payload"),
        );
        let alg_none_token = format!("{alg_none_header}.{alg_none_payload}.");
        assert!(matches!(
            validator.verify(&alg_none_token).await,
            Err(VerifyError::Invalid(_))
        ));

        *keys.write().await = vec![("kid-2", KEY2_N)];
        let rotated = sign_rs256(
            "kid-2",
            KEY2_PEM,
            &TestClaims {
                sub: "user-99".to_string(),
                iss: issuer,
                aud: "torii-mcp".to_string(),
                exp: now + 300,
                nbf: now - 10,
                scope: Some("mcp:use".to_string()),
            },
        );
        let rotated_principal = validator
            .verify(&rotated)
            .await
            .expect("rotated key succeeds");
        assert_eq!(rotated_principal.subject, "user-99");
    }
}
