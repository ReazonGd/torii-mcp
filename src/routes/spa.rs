use axum::{
    body::Body,
    extract::Request,
    http::{
        HeaderValue, StatusCode,
        header::{CACHE_CONTROL, CONTENT_TYPE},
    },
    response::{IntoResponse, Response},
};
use mime_guess::from_path;
use rust_embed::Embed;

#[derive(Embed)]
#[folder = "fe/build"]
pub struct WebFiles;

#[doc = "Serve an embedded frontend asset or fall back to index.html for client-side routes."]
pub async fn spa_handler(request: Request) -> Response {
    let path = request.uri().path();

    let asset_path = if path == "/" {
        "index.html"
    } else {
        path.strip_prefix('/').unwrap_or(path)
    };

    if let Some(content) = WebFiles::get(asset_path) {
        let mime = from_path(asset_path).first_or_octet_stream();

        let mut response = Response::new(Body::from(content.data));

        response.headers_mut().insert(
            CONTENT_TYPE,
            HeaderValue::from_str(mime.as_ref()).expect("valid MIME type"),
        );

        let cache_control =
            if asset_path.starts_with("assets/") || asset_path.starts_with("_app/immutable/") {
                "public, max-age=31536000, immutable"
            } else {
                "no-cache"
            };

        response
            .headers_mut()
            .insert(CACHE_CONTROL, HeaderValue::from_static(cache_control));

        return response;
    }

    if let Some(index) = WebFiles::get("index.html") {
        let mut response = Response::new(Body::from(index.data));

        response
            .headers_mut()
            .insert(CONTENT_TYPE, HeaderValue::from_static("text/html"));

        response
            .headers_mut()
            .insert(CACHE_CONTROL, HeaderValue::from_static("no-cache"));

        return response;
    }

    StatusCode::NOT_FOUND.into_response()
}
