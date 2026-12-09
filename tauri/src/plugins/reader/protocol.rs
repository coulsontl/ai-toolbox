//! Wire protocol v1 between the host and a reader worker.
//!
//! Requests are one JSON object per line on the worker's stdin:
//!
//! ```json
//! {"v":1,"id":7,"op":"discover","params":{"rootId":"sessions","extensions":["jsonl"]}}
//! ```
//!
//! Every response echoes `v` and `id`. A successful response carries an
//! `event` naming the operation; streamed reads use `read_start`,
//! `read_chunk` and `read_end`. Failures use
//! `{"v":1,"id":7,"error":{"code":"permission_denied","message":"..."}}`.
//!
//! The worker may page `discover`; the host owns the page limit and the total
//! cap so a buggy worker cannot loop forever.

use base64::Engine;
use serde_json::{json, Map, Value};

use super::ReaderError;

pub const PROTOCOL_VERSION: u32 = 1;
/// One base64 chunk may decode to at most this many bytes.
pub const MAX_CHUNK_BYTES: usize = 64 * 1024;
/// One protocol line (including the newline) may be at most this large.
pub const MAX_WIRE_LINE_BYTES: usize = 256 * 1024;
/// Default per-file limit for one `read`. It mirrors
/// `PluginSettings::reader_max_file_size_mb` (256 MiB).
pub const DEFAULT_MAX_FILE_BYTES: u64 = 256 * 1024 * 1024;
/// Wire value sent as `maxBytes` when the user disabled the per-file limit.
///
/// This is `Number.MAX_SAFE_INTEGER` (2^53 - 1). A v1 worker's
/// `size > params.maxBytes` guard still runs inside JS integer precision, so
/// the check naturally passes for every real file without a protocol change.
pub const UNLIMITED_WIRE_MAX_FILE_BYTES: u64 = 9_007_199_254_740_991;
/// Entries per `discover` page (the host enforces this, not the worker).
pub const DISCOVER_PAGE_LIMIT: usize = 500;
/// Workers may emit at most this much stderr into the diagnostics log.
pub const MAX_STDERR_BYTES: usize = 32 * 1024;
/// A single `discover` may return at most this many entries in total.
pub const MAX_DISCOVERED_ENTRIES: usize = 50_000;
/// One operation may receive at most this many `progress` keep-alive frames.
///
/// A `progress` frame refreshes only the idle deadline: it never extends the
/// job budget or the caller's operation deadline, and the host fails the
/// operation once this cap is crossed so a chatty worker cannot spin forever.
pub const MAX_PROGRESS_FRAMES_PER_OP: usize = 1000;

/// Validate and normalize a source-relative path.
///
/// Rejects empty paths, absolute paths, drive letters, backslashes, `..`,
/// `.`, empty segments, control characters, NUL and paths over 1024 bytes.
pub fn validate_rel_path(rel_path: &str) -> Result<String, ReaderError> {
    if rel_path.is_empty() {
        return Err(ReaderError::invalid_path("The relative path is empty"));
    }
    if rel_path.len() > 1024 {
        return Err(ReaderError::invalid_path(
            "The relative path exceeds 1024 bytes",
        ));
    }
    let bytes = rel_path.as_bytes();
    if rel_path.starts_with('/')
        || rel_path.starts_with('\\')
        || (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
    {
        return Err(ReaderError::invalid_path(
            "Absolute paths are not allowed",
        ));
    }
    if rel_path.contains('\\') {
        return Err(ReaderError::invalid_path(
            "Backslashes are not allowed in a relative path",
        ));
    }
    if rel_path.contains('\0') || rel_path.chars().any(char::is_control) {
        return Err(ReaderError::invalid_path(
            "Control characters are not allowed in a relative path",
        ));
    }
    if rel_path
        .split('/')
        .any(|segment| segment.is_empty() || segment == "." || segment == "..")
    {
        return Err(ReaderError::invalid_path(
            "The relative path must not contain empty, '.' or '..' segments",
        ));
    }
    Ok(rel_path.to_string())
}

/// Encode one request line, including the trailing newline.
pub fn encode_request(id: u64, op: &str, params: Value) -> String {
    let mut line = serde_json::to_string(&json!({
        "v": PROTOCOL_VERSION,
        "id": id,
        "op": op,
        "params": params,
    }))
    .unwrap_or_else(|_| "{}".to_string());
    line.push('\n');
    line
}

/// One decoded worker line.
#[derive(Clone, Debug)]
pub struct WireResponse {
    pub id: u64,
    /// `initialize`, `discover`, `stat`, `read_start`, `read_chunk`,
    /// `read_end`, `shutdown`.
    pub event: Option<String>,
    /// Present instead of `event` on a failed request.
    pub error: Option<ReaderError>,
    /// The full response object, for field access.
    pub payload: Value,
}

impl WireResponse {
    pub fn field(&self, key: &str) -> Option<&Value> {
        self.payload.get(key)
    }

    pub fn require_event(&self, expected: &str) -> Result<(), ReaderError> {
        match self.event.as_deref() {
            Some(event) if event == expected => Ok(()),
            Some(event) => Err(ReaderError::protocol_error(format!(
                "Expected a '{expected}' frame but received '{event}'"
            ))),
            None => Err(ReaderError::protocol_error(format!(
                "Expected a '{expected}' frame but received an error frame"
            ))),
        }
    }
}

/// Decode one line from the worker.
///
/// `line` must already have its trailing newline removed.
pub fn decode_response(line: &str) -> Result<WireResponse, ReaderError> {
    if line.len() > MAX_WIRE_LINE_BYTES {
        return Err(ReaderError::protocol_error(format!(
            "Worker response line exceeds {MAX_WIRE_LINE_BYTES} bytes"
        )));
    }
    if line.trim().is_empty() {
        return Err(ReaderError::protocol_error(
            "Worker sent an empty response line",
        ));
    }
    let value: Value = serde_json::from_str(line)
        .map_err(|error| ReaderError::protocol_error(format!("Invalid worker JSON: {error}")))?;
    let object = value
        .as_object()
        .ok_or_else(|| ReaderError::protocol_error("Worker response must be a JSON object"))?;

    let version = object.get("v").and_then(Value::as_u64);
    if version != Some(u64::from(PROTOCOL_VERSION)) {
        return Err(ReaderError::protocol_error(format!(
            "Unsupported protocol version {:?} (expected {PROTOCOL_VERSION})",
            object.get("v")
        )));
    }
    let id = object
        .get("id")
        .and_then(Value::as_u64)
        .ok_or_else(|| ReaderError::protocol_error("Worker response is missing a numeric id"))?;

    if let Some(error) = object.get("error") {
        let error = error
            .as_object()
            .ok_or_else(|| ReaderError::protocol_error("Worker error must be an object"))?;
        let code = error
            .get("code")
            .and_then(Value::as_str)
            .ok_or_else(|| ReaderError::protocol_error("Worker error is missing its code"))?;
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("The worker reported an error");
        return Ok(WireResponse {
            id,
            event: None,
            error: Some(ReaderError::from_wire(code, message)),
            payload: value,
        });
    }

    let event = object
        .get("event")
        .and_then(Value::as_str)
        .ok_or_else(|| ReaderError::protocol_error("Worker response is missing its event"))?;
    Ok(WireResponse {
        id,
        event: Some(event.to_string()),
        error: None,
        payload: value,
    })
}

/// Read a required unsigned integer field.
pub fn require_u64(payload: &Value, key: &str) -> Result<u64, ReaderError> {
    payload
        .get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| ReaderError::protocol_error(format!("Worker frame is missing '{key}'")))
}

/// Read an opaque `discover` cursor. Workers may send it as a string or an
/// integer; both round-trip because the host echoes the same text back.
pub fn optional_cursor(payload: &Value, key: &str) -> Option<String> {
    match payload.get(key)? {
        Value::String(value) => {
            let value = value.trim();
            (!value.is_empty()).then(|| value.to_string())
        }
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

/// Read an optional string field, treating blank values as absent.
pub fn optional_string(payload: &Value, key: &str) -> Option<String> {
    payload
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

/// Read a required string field.
pub fn require_string(payload: &Value, key: &str) -> Result<String, ReaderError> {
    optional_string(payload, key)
        .ok_or_else(|| ReaderError::protocol_error(format!("Worker frame is missing '{key}'")))
}

/// Read a required string array, ignoring non-strings (callers that need
/// strictness validate the count separately).
pub fn string_array(payload: &Value, key: &str) -> Vec<String> {
    payload
        .get(key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect()
}

/// Decode a base64 read chunk, enforcing [`MAX_CHUNK_BYTES`].
pub fn decode_chunk(base64_text: &str) -> Result<Vec<u8>, ReaderError> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(base64_text)
        .map_err(|error| {
            ReaderError::protocol_error(format!("Invalid base64 read chunk: {error}"))
        })?;
    if bytes.len() > MAX_CHUNK_BYTES {
        return Err(ReaderError::resource_limit(format!(
            "Read chunk decoded to {} bytes (limit {MAX_CHUNK_BYTES})",
            bytes.len()
        )));
    }
    Ok(bytes)
}

/// Build the `read_start` payload the host expects. Used by workers/tests.
pub fn read_start_payload(size: u64, modified_nanos: u64, file_id: Option<&str>) -> Value {
    let mut object = Map::new();
    object.insert("event".to_string(), json!("read_start"));
    object.insert("size".to_string(), json!(size));
    object.insert("mtimeNanos".to_string(), json!(modified_nanos));
    if let Some(file_id) = file_id {
        object.insert("fileId".to_string(), json!(file_id));
    }
    Value::Object(object)
}
