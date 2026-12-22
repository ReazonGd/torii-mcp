use axum::{
    Json,
    extract::{RawQuery, State},
    http::StatusCode,
    response::{Html, IntoResponse, Response},
};

use crate::config::InboundAuthMode;
use crate::mcp::session::Session;

use super::api::ApiState;

#[doc = "Handle the OAuth 2.1 authorization redirect and reconnect active sessions."]
pub async fn callback(State(state): State<ApiState>, RawQuery(raw_query): RawQuery) -> Response {
    let query = raw_query.unwrap_or_default();
    let callback_url = format!("http://localhost/oauth/callback?{query}");

    if let Ok(parsed) = url::Url::parse(&callback_url) {
        let mut oauth_error: Option<String> = None;
        let mut oauth_description: Option<String> = None;
        for (key, value) in parsed.query_pairs() {
            if key == "error" {
                oauth_error = Some(value.into_owned());
            } else if key == "error_description" {
                oauth_description = Some(value.into_owned());
            }
        }
        if let Some(err) = oauth_error {
            let detail = match oauth_description {
                Some(desc) => format!("{err}: {desc}"),
                None => err,
            };
            return (
                StatusCode::BAD_REQUEST,
                Html(render_callback_page(
                    false,
                    None,
                    &format!("Authorization failed: {detail}"),
                )),
            )
                .into_response();
        }
    }

    match state.auth.complete_callback_url(&callback_url).await {
        Ok(upstream_id) => {
            let errors = state.sessions.reconnect_upstream(&upstream_id).await;
            if state.sessions.active_sessions().is_empty()
                && let Some(upstream_config) = state.config.upstreams.get(&upstream_id)
                && upstream_config.enabled
            {
                let probe = Session::with_auth_and_catalog_fallback(
                    state.config.clone(),
                    tokio_util::sync::CancellationToken::new(),
                    state.auth.clone(),
                    state.catalog_cache.clone(),
                );
                if let Ok(connection) = probe.upstream(&upstream_id).await {
                    if let Ok(tools) = connection.list_all_tools().await {
                        state.auth.record_ready(&upstream_id, tools.len()).await;
                    }
                    probe.close().await;
                }
            }
            let message = if errors.is_empty() {
                format!("Authorization succeeded for upstream `{upstream_id}`.")
            } else {
                format!(
                    "Authorization succeeded for `{upstream_id}`, but reconnect reported: {}",
                    errors[0]
                )
            };
            (
                StatusCode::OK,
                Html(render_callback_page(true, Some(&upstream_id), &message)),
            )
                .into_response()
        }
        Err(error) => (
            StatusCode::BAD_REQUEST,
            Html(render_callback_page(
                false,
                None,
                &format!("Callback failed: {error}"),
            )),
        )
            .into_response(),
    }
}

#[doc = "Serve RFC 9728 OAuth Protected Resource Metadata when inbound OAuth is active."]
pub async fn protected_resource_metadata(State(state): State<ApiState>) -> Response {
    if state.config.server.auth.mode != InboundAuthMode::Oauth {
        return StatusCode::NOT_FOUND.into_response();
    }
    let Some(oauth) = state.config.server.auth.oauth.as_ref() else {
        return StatusCode::NOT_FOUND.into_response();
    };

    (
        StatusCode::OK,
        Json(serde_json::json!({
            "resource": oauth.resource,
            "authorization_servers": [oauth.issuer],
            "scopes_supported": oauth.required_scopes,
            "bearer_methods_supported": ["header"],
        })),
    )
        .into_response()
}

fn render_callback_page(success: bool, upstream_id: Option<&str>, message: &str) -> String {
    let title = if success {
        "Authorization Complete"
    } else {
        "Authorization Error"
    };
    let escaped_message = escape_html(message);
    let upstream_json = serde_json::to_string(&upstream_id).unwrap_or_else(|_| "null".to_string());
    let ok_flag = if success { "true" } else { "false" };
    format!(
        "<!doctype html>\
<html lang=\"en\">\
<head><meta charset=\"utf-8\"><title>{title} - Torii MCP</title>\
<style>body{{font-family:system-ui,sans-serif;max-width:34rem;margin:4rem auto;padding:0 1rem;color:#0f172a;}}\
a{{color:#0f766e;}}</style></head>\
<body><h1>{title}</h1><p>{escaped_message}</p>\
<p><a href=\"/\">Return to Torii MCP console</a></p>\
<script>if(window.opener){{window.opener.postMessage({{type:\"torii-oauth-complete\",ok:{ok_flag},upstream:{upstream_json}}},\"*\");}}</script>\
</body></html>"
    )
}

fn escape_html(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => output.push_str("&amp;"),
            '<' => output.push_str("&lt;"),
            '>' => output.push_str("&gt;"),
            '"' => output.push_str("&quot;"),
            '\'' => output.push_str("&#39;"),
            _ => output.push(ch),
        }
    }
    output
}
