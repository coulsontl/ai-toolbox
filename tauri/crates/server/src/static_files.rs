//! Static hosting for the Vite frontend `dist/` directory (SPA fallback).

use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use axum::body::Body;
use axum::response::Response;
use http::header::{
    CACHE_CONTROL, CONTENT_LENGTH, CONTENT_TYPE, ETAG, IF_NONE_MATCH, PRAGMA,
};
use http::{HeaderMap, Method, StatusCode, Uri};
use percent_encoding::percent_decode_str;

use crate::state::AppState;

const INDEX_CACHE_CONTROL: &str = "no-store, no-cache, must-revalidate";
const ASSET_CACHE_CONTROL: &str = "public, max-age=31536000, immutable";

pub async fn serve_static(
    state: &AppState,
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
) -> Response {
    serve_static_path(state, method, uri.path(), headers).await
}

/// Serve static files or the SPA fallback for an already-stripped request
/// path (for example `/web/assets/app.js` arrives here as `/assets/app.js`).
pub async fn serve_static_path(
    state: &AppState,
    method: &Method,
    path: &str,
    headers: &HeaderMap,
) -> Response {
    if method != Method::GET && method != Method::HEAD {
        return simple_response(
            StatusCode::METHOD_NOT_ALLOWED,
            "Method Not Allowed",
            "text/plain; charset=utf-8",
            true,
        );
    }
    let head_only = method == Method::HEAD;
    let decoded = match percent_decode_str(path).decode_utf8() {
        Ok(value) => value,
        Err(_) => return simple_response(StatusCode::BAD_REQUEST, "Bad Request", "text/plain; charset=utf-8", false),
    };
    if decoded.contains('\0') || decoded.contains('\\') {
        return simple_response(StatusCode::BAD_REQUEST, "Bad Request", "text/plain; charset=utf-8", false);
    }
    let segments: Vec<&str> = decoded
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect();
    if segments
        .iter()
        .any(|segment| *segment == ".." || *segment == ".")
    {
        return simple_response(StatusCode::BAD_REQUEST, "Bad Request", "text/plain; charset=utf-8", false);
    }

    let root = match tokio::fs::canonicalize(&state.ui_dir).await {
        Ok(path) => path,
        Err(_) => return not_found(),
    };
    match tokio::fs::metadata(&root).await {
        Ok(metadata) if metadata.is_dir() => {}
        _ => return not_found(),
    }

    let is_assets = segments.first() == Some(&"assets");
    let mut relative = PathBuf::new();
    for segment in &segments {
        relative.push(segment);
    }
    let candidate = if segments.is_empty() {
        root.join("index.html")
    } else {
        root.join(&relative)
    };

    let resolved = match tokio::fs::canonicalize(&candidate).await {
        Ok(path) if path.starts_with(&root) => {
            match tokio::fs::metadata(&path).await {
                Ok(metadata) if metadata.is_file() => Some(path),
                _ => None,
            }
        }
        Ok(_) => return not_found(),
        Err(_) => None,
    };

    let (file_path, is_index) = match resolved {
        Some(path) => {
            let is_index = path.file_name().is_some_and(|name| name == "index.html");
            (path, is_index)
        }
        None => {
            if is_assets || segments.is_empty() {
                return not_found();
            }
            let index_path = root.join("index.html");
            match tokio::fs::canonicalize(&index_path).await {
                Ok(path)
                    if path.starts_with(&root)
                        && tokio::fs::metadata(&path)
                            .await
                            .is_ok_and(|metadata| metadata.is_file()) =>
                {
                    (path, true)
                }
                _ => return not_found(),
            }
        }
    };

    let metadata = match tokio::fs::metadata(&file_path).await {
        Ok(metadata) => metadata,
        Err(_) => return not_found(),
    };
    let cache_control = if is_index {
        INDEX_CACHE_CONTROL
    } else if is_assets {
        ASSET_CACHE_CONTROL
    } else {
        "public, max-age=3600"
    };
    let etag = if is_index {
        None
    } else {
        Some(compute_etag(&metadata, &file_path))
    };

    if let Some(etag_value) = etag.as_deref() {
        if header_matches_etag(headers, etag_value) {
            let mut builder = Response::builder().status(StatusCode::NOT_MODIFIED);
            builder = builder
                .header(CACHE_CONTROL, cache_control)
                .header(ETAG, etag_value);
            return builder.body(Body::empty()).unwrap_or_else(|_| not_found());
        }
    }

    let bytes = match tokio::fs::read(&file_path).await {
        Ok(bytes) => bytes,
        Err(_) => return not_found(),
    };
    let content_type = content_type_for_path(&file_path);
    let mut builder = Response::builder()
        .status(StatusCode::OK)
        .header(CONTENT_TYPE, content_type)
        .header(CONTENT_LENGTH, bytes.len().to_string())
        .header(CACHE_CONTROL, cache_control)
        .header("X-Content-Type-Options", "nosniff");
    if is_index {
        builder = builder.header(PRAGMA, "no-cache");
    }
    if let Some(etag_value) = etag {
        builder = builder.header(ETAG, etag_value);
    }
    let body = if head_only {
        Body::empty()
    } else {
        Body::from(bytes)
    };
    builder.body(body).unwrap_or_else(|_| not_found())
}

fn compute_etag(metadata: &std::fs::Metadata, path: &Path) -> String {
    let modified_nanos = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let path_hash = path.to_string_lossy().len();
    format!(
        "\"{:x}-{:x}-{:x}\"",
        metadata.len(),
        modified_nanos,
        path_hash
    )
}

fn header_matches_etag(headers: &HeaderMap, etag: &str) -> bool {
    let Some(raw) = headers
        .get(IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
    else {
        return false;
    };
    if raw.trim() == "*" {
        return true;
    }
    raw.split(',').any(|candidate| {
        let candidate = candidate.trim();
        candidate == etag || candidate.strip_prefix("W/") == Some(etag)
    })
}

pub(crate) fn content_type_for_path(path: &Path) -> &'static str {
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match extension.as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "ico" => "image/x-icon",
        "bmp" => "image/bmp",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "wasm" => "application/wasm",
        "txt" => "text/plain; charset=utf-8",
        "xml" => "application/xml; charset=utf-8",
        "webmanifest" => "application/manifest+json",
        "pdf" => "application/pdf",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        _ => "application/octet-stream",
    }
}

fn not_found() -> Response {
    simple_response(
        StatusCode::NOT_FOUND,
        "Not Found",
        "text/plain; charset=utf-8",
        false,
    )
}

fn simple_response(
    status: StatusCode,
    body_text: &'static str,
    content_type: &'static str,
    allow_get_head: bool,
) -> Response {
    let mut builder = Response::builder()
        .status(status)
        .header(CONTENT_TYPE, content_type)
        .header(CONTENT_LENGTH, body_text.len().to_string());
    if allow_get_head {
        builder = builder.header(http::header::ALLOW, "GET, HEAD");
    }
    builder
        .body(Body::from(body_text))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}
