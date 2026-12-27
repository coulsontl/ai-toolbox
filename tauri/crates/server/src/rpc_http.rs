//! HTTP bridge for `/_rpc/*`: JSON-RPC invoke, SSE events, upload/download/asset.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use axum::body::Body;
use axum::extract::{Extension, Multipart, Path as AxumPath, Query, State};
use axum::response::Response;
use bytes::Bytes;
use http::header::{CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_TYPE};
use http::{HeaderMap, StatusCode};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::http::{json_error, json_response, request_host_origin};
use crate::state::{AppState, ClientRequestContext};

pub const MAX_UPLOAD_BYTES: usize = 100 * 1024 * 1024;
pub const MAX_UPLOAD_BODY_BYTES: usize = MAX_UPLOAD_BYTES + 1024 * 1024;
const SSE_HEARTBEAT_SECS: u64 = 25;
const FILE_STREAM_CHUNK_BYTES: usize = 64 * 1024;

pub async fn invoke_command(
    State(state): State<AppState>,
    AxumPath(command): AxumPath<String>,
    Extension(request_context): Extension<ClientRequestContext>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let args = if body.is_empty() {
        json!({})
    } else {
        match serde_json::from_slice::<Value>(&body) {
            Ok(value) => value,
            Err(error) => {
                return json_error(
                    StatusCode::BAD_REQUEST,
                    "bad_request",
                    format!("Invalid JSON request body: {error}"),
                )
            }
        }
    };
    let request_origin = request_host_origin(&headers, Some(&request_context));
    let result = ai_toolbox_lib::plugins::page_server::with_request_origin(
        request_origin,
        ai_toolbox_lib::rpc::dispatch(&state.app, &command, args),
    )
    .await;
    match result {
        Ok(data) => json_response(StatusCode::OK, json!({ "ok": true, "data": data })),
        Err(error) => json_response(
            StatusCode::OK,
            json!({
                "ok": false,
                "code": error.code,
                "error": error.message,
            }),
        ),
    }
}

pub async fn events(State(state): State<AppState>) -> Response {
    let mut event_receiver = state.app.event_bus().subscribe();
    let mut shutdown_receiver = state.shutdown_receiver();
    let (sender, receiver) = tokio::sync::mpsc::channel::<Bytes>(128);

    tokio::spawn(async move {
        if sender
            .send(Bytes::from_static(b": connected\n\n"))
            .await
            .is_err()
        {
            return;
        }
        let mut heartbeat = tokio::time::interval_at(
            tokio::time::Instant::now() + Duration::from_secs(SSE_HEARTBEAT_SECS),
            Duration::from_secs(SSE_HEARTBEAT_SECS),
        );
        loop {
            if *shutdown_receiver.borrow() {
                break;
            }
            tokio::select! {
                event = event_receiver.recv() => {
                    match event {
                        Ok(host_event) => {
                            let event_name = sanitize_sse_event_name(&host_event.event);
                            let payload = match serde_json::to_string(&host_event.payload) {
                                Ok(text) => text,
                                Err(error) => {
                                    log::debug!("Skipping SSE event with unserializable payload: {error}");
                                    continue;
                                }
                            };
                            let frame = format!("event: {event_name}\ndata: {payload}\n\n");
                            if sender.send(Bytes::from(frame)).await.is_err() {
                                break;
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                            log::debug!("SSE event subscriber lagged; skipped {skipped} events");
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    }
                }
                _ = heartbeat.tick() => {
                    if sender.send(Bytes::from_static(b": ping\n\n")).await.is_err() {
                        break;
                    }
                }
                changed = shutdown_receiver.changed() => {
                    if changed.is_err() || *shutdown_receiver.borrow() {
                        break;
                    }
                }
            }
        }
    });

    let stream = futures_util::stream::unfold(receiver, |mut receiver| async move {
        receiver
            .recv()
            .await
            .map(|chunk| (Ok::<Bytes, std::io::Error>(chunk), receiver))
    });
    Response::builder()
        .status(StatusCode::OK)
        .header(CONTENT_TYPE, "text/event-stream")
        .header(CACHE_CONTROL, "no-cache, no-transform")
        .header("X-Accel-Buffering", "no")
        .header(http::header::CONNECTION, "keep-alive")
        .body(Body::from_stream(stream))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

fn sanitize_sse_event_name(name: &str) -> String {
    name.chars()
        .map(|ch| if ch == '\n' || ch == '\r' { ' ' } else { ch })
        .collect()
}

pub async fn upload(State(state): State<AppState>, mut multipart: Multipart) -> Response {
    loop {
        let field = match multipart.next_field().await {
            Ok(Some(field)) => field,
            Ok(None) => break,
            Err(error) => {
                return json_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_multipart",
                    format!("Invalid multipart upload: {error}"),
                )
            }
        };
        if field.name() != Some("file") {
            continue;
        }
        let original_name = field
            .file_name()
            .map(str::to_string)
            .unwrap_or_else(|| "upload".to_string());
        let safe_name = sanitize_upload_name(&original_name);
        if let Err(error) = tokio::fs::create_dir_all(&state.uploads_dir).await {
            return json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "upload_failed",
                format!("Failed to prepare upload directory: {error}"),
            );
        }
        let target_path = state
            .uploads_dir
            .join(format!("{}-{}", uuid::Uuid::new_v4(), safe_name));
        let mut file = match tokio::fs::File::create(&target_path).await {
            Ok(file) => file,
            Err(error) => {
                return json_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "upload_failed",
                    format!("Failed to create upload file: {error}"),
                )
            }
        };
        let mut field = field;
        let mut size: u64 = 0;
        loop {
            match field.chunk().await {
                Ok(Some(chunk)) => {
                    size = size.saturating_add(chunk.len() as u64);
                    if size > MAX_UPLOAD_BYTES as u64 {
                        drop(file);
                        let _ = tokio::fs::remove_file(&target_path).await;
                        return json_error(
                            StatusCode::PAYLOAD_TOO_LARGE,
                            "payload_too_large",
                            format!("Upload exceeds the maximum size of {MAX_UPLOAD_BYTES} bytes"),
                        );
                    }
                    if let Err(error) = file.write_all(&chunk).await {
                        drop(file);
                        let _ = tokio::fs::remove_file(&target_path).await;
                        return json_error(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            "upload_failed",
                            format!("Failed to write upload file: {error}"),
                        );
                    }
                }
                Ok(None) => break,
                Err(error) => {
                    drop(file);
                    let _ = tokio::fs::remove_file(&target_path).await;
                    return json_error(
                        StatusCode::BAD_REQUEST,
                        "upload_failed",
                        format!("Failed to read upload field: {error}"),
                    );
                }
            }
        }
        if let Err(error) = file.flush().await {
            drop(file);
            let _ = tokio::fs::remove_file(&target_path).await;
            return json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "upload_failed",
                format!("Failed to flush upload file: {error}"),
            );
        }
        drop(file);
        let response_path = target_path.to_string_lossy().to_string();
        return json_response(
            StatusCode::OK,
            json!({
                "ok": true,
                "path": response_path,
                "name": safe_name,
                "size": size,
            }),
        );
    }
    json_error(
        StatusCode::BAD_REQUEST,
        "missing_file",
        "Multipart upload must include a `file` field",
    )
}

fn sanitize_upload_name(raw: &str) -> String {
    let basename = raw.rsplit(['/', '\\']).next().unwrap_or("");
    let cleaned: String = basename
        .chars()
        .map(|ch| {
            if ch.is_control() || matches!(ch, ':' | '<' | '>' | '"' | '/' | '\\' | '|' | '?' | '*') {
                '_'
            } else {
                ch
            }
        })
        .collect();
    let trimmed = cleaned.trim();
    let mut result = if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        "upload".to_string()
    } else {
        trimmed.to_string()
    };
    if result.chars().count() > 200 {
        result = result.chars().take(200).collect();
    }
    result
}

pub async fn download(
    State(state): State<AppState>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    serve_confined_file(&state, query, true).await
}

pub async fn asset(
    State(state): State<AppState>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    serve_confined_file(&state, query, false).await
}

async fn serve_confined_file(
    state: &AppState,
    query: HashMap<String, String>,
    attachment: bool,
) -> Response {
    let Some(requested_path) = query
        .get("path")
        .map(String::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return json_error(
            StatusCode::BAD_REQUEST,
            "missing_path",
            "Query parameter `path` is required",
        );
    };
    let resolved = match resolve_confined_file(&state.config.data_dir, requested_path).await {
        Ok(path) => path,
        Err(ConfineError::BadRequest(message)) => {
            return json_error(StatusCode::BAD_REQUEST, "bad_request", message)
        }
        Err(ConfineError::Forbidden) => {
            return json_error(
                StatusCode::FORBIDDEN,
                "forbidden",
                "Requested path is outside the allowed data directories",
            )
        }
        Err(ConfineError::NotFound) => {
            return json_error(StatusCode::NOT_FOUND, "not_found", "File not found")
        }
    };
    let metadata = match tokio::fs::metadata(&resolved).await {
        Ok(metadata) if metadata.is_file() => metadata,
        _ => return json_error(StatusCode::NOT_FOUND, "not_found", "File not found"),
    };
    let file = match tokio::fs::File::open(&resolved).await {
        Ok(file) => file,
        Err(_) => return json_error(StatusCode::NOT_FOUND, "not_found", "File not found"),
    };
    let file_name = resolved
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("download");
    let content_type = if attachment {
        "application/octet-stream".to_string()
    } else {
        crate::static_files::content_type_for_path(&resolved).to_string()
    };
    let mut builder = Response::builder()
        .status(StatusCode::OK)
        .header(CONTENT_TYPE, content_type)
        .header(CONTENT_LENGTH, metadata.len().to_string())
        .header("X-Content-Type-Options", "nosniff");
    if attachment {
        builder = builder.header(CONTENT_DISPOSITION, content_disposition_attachment(file_name));
    } else if is_script_capable_asset(&resolved) {
        // HTML/SVG assets are user-controlled files inside the data dir; run
        // them in an opaque-origin sandbox so they cannot touch the panel.
        builder = builder.header("Content-Security-Policy", "sandbox");
    }
    match builder.body(stream_file(file)) {
        Ok(response) => response,
        Err(_) => json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "response_failed",
            "Failed to build file response",
        ),
    }
}

fn stream_file(file: tokio::fs::File) -> Body {
    let stream = futures_util::stream::unfold(file, |mut file| async move {
        let mut buffer = vec![0u8; FILE_STREAM_CHUNK_BYTES];
        match file.read(&mut buffer).await {
            Ok(0) => None,
            Ok(bytes_read) => {
                buffer.truncate(bytes_read);
                Some((Ok::<Bytes, std::io::Error>(Bytes::from(buffer)), file))
            }
            Err(error) => Some((Err(error), file)),
        }
    });
    Body::from_stream(stream)
}

fn is_script_capable_asset(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            matches!(
                extension.to_ascii_lowercase().as_str(),
                "html" | "htm" | "svg"
            )
        })
}

fn content_disposition_attachment(file_name: &str) -> String {
    let fallback: String = file_name
        .chars()
        .map(|ch| {
            if ch.is_ascii_graphic() && ch != '"' && ch != '\\' && ch != ';' {
                ch
            } else {
                '_'
            }
        })
        .collect();
    let fallback = if fallback.is_empty() {
        "download".to_string()
    } else {
        fallback
    };
    let encoded = percent_encoding::utf8_percent_encode(
        file_name,
        percent_encoding::NON_ALPHANUMERIC,
    );
    format!("attachment; filename=\"{fallback}\"; filename*=UTF-8''{encoded}")
}

#[derive(Debug)]
enum ConfineError {
    BadRequest(String),
    Forbidden,
    NotFound,
}

async fn resolve_confined_file(
    data_dir: &Path,
    requested_path: &str,
) -> Result<PathBuf, ConfineError> {
    if requested_path.contains('\0') {
        return Err(ConfineError::BadRequest(
            "Path contains a NUL byte".to_string(),
        ));
    }
    let root = tokio::fs::canonicalize(data_dir)
        .await
        .map_err(|_| ConfineError::NotFound)?;
    let input_path = Path::new(requested_path);
    let candidate = if input_path.is_absolute() {
        input_path.to_path_buf()
    } else {
        root.join(input_path)
    };
    let normalized = lexical_normalize(&candidate).ok_or(ConfineError::Forbidden)?;
    if !path_is_within_lexical(&root, &normalized) {
        return Err(ConfineError::Forbidden);
    }
    let canonical = tokio::fs::canonicalize(&normalized)
        .await
        .map_err(|_| ConfineError::NotFound)?;
    if !path_is_within_lexical(&root, &canonical) {
        return Err(ConfineError::Forbidden);
    }
    let metadata = tokio::fs::metadata(&canonical)
        .await
        .map_err(|_| ConfineError::NotFound)?;
    if !metadata.is_file() {
        return Err(ConfineError::NotFound);
    }
    if !is_allowed_download_path(&root, &canonical).await {
        return Err(ConfineError::Forbidden);
    }
    Ok(canonical)
}

/// Readable subdirectories of the data directory for `/_rpc/download` and
/// `/_rpc/asset`. The credential store (`plugins/keys`), database and other
/// secrets outside this whitelist are never served.
const ALLOWED_DOWNLOAD_SUBDIRS: [&str; 6] = [
    "tmp/uploads",
    "tmp/exports",
    "image",
    "image-studio/assets",
    "backups",
    "skills",
];

async fn is_allowed_download_path(root: &Path, canonical: &Path) -> bool {
    for relative in ALLOWED_DOWNLOAD_SUBDIRS {
        let allowed_root = root.join(relative);
        let Ok(canonical_allowed_root) = tokio::fs::canonicalize(&allowed_root).await else {
            continue;
        };
        if !path_is_within_lexical(root, &canonical_allowed_root) {
            continue;
        }
        if path_is_within_lexical(&canonical_allowed_root, canonical) {
            return true;
        }
    }
    let home_root = root.join("home");
    if let Ok(canonical_home) = tokio::fs::canonicalize(&home_root).await {
        if path_is_within_lexical(root, &canonical_home) {
            let parent_is_home = canonical
                .parent()
                .is_some_and(|parent| path_is_within_lexical(&canonical_home, parent));
            if parent_is_home {
                if let Some(file_name) = canonical.file_name().and_then(|name| name.to_str()) {
                    if file_name.starts_with("skill-group-")
                        && file_name.ends_with(".json")
                        && file_name.len() > "skill-group-.json".len()
                    {
                        return true;
                    }
                }
            }
        }
    }
    false
}


fn strip_verbatim_prefix(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        let text = path.to_string_lossy();
        if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = text.strip_prefix(r"\\?\") {
            return PathBuf::from(rest);
        }
    }
    path.to_path_buf()
}

fn path_is_within_lexical(root: &Path, candidate: &Path) -> bool {
    let root = strip_verbatim_prefix(root);
    let candidate = strip_verbatim_prefix(candidate);
    let root_components: Vec<_> = root.components().collect();
    let candidate_components: Vec<_> = candidate.components().collect();
    if candidate_components.len() < root_components.len() {
        return false;
    }
    root_components
        .iter()
        .zip(candidate_components.iter())
        .all(|(root_component, candidate_component)| {
            let root_text = root_component.as_os_str().to_string_lossy();
            let candidate_text = candidate_component.as_os_str().to_string_lossy();
            if cfg!(windows) {
                root_text.eq_ignore_ascii_case(&candidate_text)
            } else {
                root_text == candidate_text
            }
        })
}

fn lexical_normalize(path: &Path) -> Option<PathBuf> {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => normalized.push(prefix.as_os_str()),
            Component::RootDir => normalized.push(Path::new(std::path::MAIN_SEPARATOR_STR)),
            Component::CurDir => {}
            Component::ParentDir => {
                if !normalized.pop() {
                    return None;
                }
            }
            Component::Normal(part) => normalized.push(part),
        }
    }
    Some(normalized)
}
