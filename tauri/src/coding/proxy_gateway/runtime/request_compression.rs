//! zstd request-body compression for the official ChatGPT backend endpoint.
//!
//! Codex compresses its request body when talking to ChatGPT directly; local
//! routing decodes it to rewrite JSON and must recompress on the way out, or
//! every turn re-uploads the whole history as plaintext. Compression changes
//! only the transport shape: after decompression the bytes are identical
//! (cc-switch 6aa60364a).
//!
//! There is no negotiation for request compression, so allow it only by strict
//! host + path match. Some ChatGPT backends answer valid zstd bodies with a
//! bare 400 `"Bad Request"`; that rejection is retried once uncompressed and,
//! if the plain retry succeeds, remembered for the session until restart.

use std::collections::HashSet;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use serde_json::Value;

/// Bodies smaller than this are sent plain: saved bytes do not justify another
/// rejection retry.
pub(super) const MIN_BODY_BYTES: usize = 64 * 1024;
/// Bodies above this size are compressed on the blocking thread pool.
const OFFLOAD_BODY_BYTES: usize = 1024 * 1024;
/// Same level Codex's client uses (`zstd::stream::encode_all`, level 3).
const ZSTD_LEVEL: i32 = 3;
/// Cap on reading the rejection response body.
pub(super) const REJECTION_BODY_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_PLAIN_SESSIONS: usize = 1024;

/// Sessions where compressed requests were rejected but the plain retry
/// succeeded. The rejection was caused by some history content that every
/// later turn resends, so those sessions skip compression after the fallback.
static PLAIN_SESSIONS: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Default::default);

/// Endpoints that accept zstd request bodies. Only the main Responses turn:
/// `/responses/compact`, image and search endpoints stay plaintext.
pub(super) fn accepts_zstd_request(url: &reqwest::Url) -> bool {
    url.scheme() == "https"
        && url
            .host_str()
            .is_some_and(|host| host.eq_ignore_ascii_case("chatgpt.com"))
        && url.path() == "/backend-api/codex/responses"
}

/// Whether `session_key` is remembered as needing plaintext requests.
pub(super) fn plain_session_remembered(session_key: Option<&str>) -> bool {
    let Some(session_key) = session_key.filter(|key| !key.is_empty()) else {
        return false;
    };
    PLAIN_SESSIONS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .contains(session_key)
}

/// Remember a client-provided session that needs plaintext requests.
pub(super) fn remember_plain_session(session_key: Option<&str>) {
    let Some(session_key) = session_key.filter(|key| !key.is_empty()) else {
        return;
    };
    let mut sessions = PLAIN_SESSIONS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if sessions.len() >= MAX_PLAIN_SESSIONS {
        sessions.clear();
    }
    sessions.insert(session_key.to_string());
}

/// Compress `plain` with zstd. Returns `None` when compression fails or does
/// not shrink the body, so the caller sends the original bytes.
pub(super) async fn zstd_body(plain: &[u8]) -> Option<Vec<u8>> {
    let source = plain.to_vec();
    let encode = move || zstd::stream::encode_all(std::io::Cursor::new(source), ZSTD_LEVEL);
    let encoded = if plain.len() > OFFLOAD_BODY_BYTES {
        match tokio::task::spawn_blocking(encode).await {
            Ok(encoded) => encoded,
            Err(error) => Err(std::io::Error::other(error)),
        }
    } else {
        encode()
    };
    match encoded {
        Ok(compressed) => (compressed.len() < plain.len()).then_some(compressed),
        Err(error) => {
            log::warn!(
                "Failed to compress upstream request body with zstd; sending plaintext: {error}"
            );
            None
        }
    }
}

/// Whether a 400 response body reports a rejected compressed request body.
///
/// ChatGPT's backend sometimes answers a valid zstd body with only
/// `{"detail":"Bad Request"}` while the plain body succeeds
/// (openai/codex#60594, #61489). Normal parameter errors carry a specific
/// message and are returned untouched.
pub(super) fn is_compression_rejection(body: &[u8]) -> bool {
    let Ok(body) = serde_json::from_slice::<Value>(body) else {
        return false;
    };
    if body.get("detail").and_then(Value::as_str) == Some("Bad Request") {
        return true;
    }
    let error = body.get("error").unwrap_or(&body);
    ["code", "message", "detail"]
        .iter()
        .filter_map(|field| error.get(*field).and_then(Value::as_str))
        .map(str::to_ascii_lowercase)
        .any(|text| {
            ["content-encoding", "body_encoding", "zstd", "decompress"]
                .iter()
                .any(|marker| text.contains(marker))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_chatgpt_responses_endpoint_is_compressed() {
        for url in [
            "https://chatgpt.com/backend-api/codex/responses",
            "https://chatgpt.com/backend-api/codex/responses?client_version=0.179.0",
        ] {
            let parsed = reqwest::Url::parse(url).unwrap();
            assert!(accepts_zstd_request(&parsed), "{url}");
        }
        for url in [
            "https://chatgpt.com/backend-api/codex/responses/compact",
            "https://chatgpt.com/backend-api/codex/images/generations",
            "https://chatgpt.com/backend-api/codex/alpha/search",
            "https://chatgpt.com.example.com/backend-api/codex/responses",
            "https://relay.example/backend-api/codex/responses",
            "http://chatgpt.com/backend-api/codex/responses",
            "https://api.openai.com/v1/responses",
            "https://api.anthropic.com/v1/messages",
        ] {
            let parsed = reqwest::Url::parse(url).unwrap();
            assert!(!accepts_zstd_request(&parsed), "{url}");
        }
    }

    #[test]
    fn compression_rejections_are_distinguished_from_ordinary_errors() {
        for body in [
            serde_json::json!({ "detail": "Bad Request" }),
            serde_json::json!({ "error": { "code": "request_body_encoding_invalid", "message": "bad" } }),
            serde_json::json!({ "error": { "message": "Failed to decompress request body" } }),
            serde_json::json!({ "detail": "Unsupported Content-Encoding" }),
        ] {
            assert!(
                is_compression_rejection(body.to_string().as_bytes()),
                "{body}"
            );
        }
        for body in [
            serde_json::json!({ "detail": "The model is not supported" }),
            serde_json::json!({ "error": { "code": "invalid_encrypted_content", "message": "could not be verified" } }),
            serde_json::json!({ "error": { "message": "Bad Request" } }),
            serde_json::json!("Bad Request"),
        ] {
            assert!(
                !is_compression_rejection(body.to_string().as_bytes()),
                "{body}"
            );
        }
        assert!(!is_compression_rejection(b"Bad Request"));
        assert!(!is_compression_rejection(b""));
    }

    #[test]
    fn plain_session_memory_is_keyed_by_client_session() {
        let session = "compression-test-plain-session";
        let other = "compression-test-other-session";
        assert!(!plain_session_remembered(None));
        assert!(!plain_session_remembered(Some("")));
        assert!(!plain_session_remembered(Some(session)));
        remember_plain_session(None);
        remember_plain_session(Some(""));
        remember_plain_session(Some(session));
        assert!(plain_session_remembered(Some(session)));
        assert!(!plain_session_remembered(Some(other)));
    }

    #[tokio::test]
    async fn zstd_roundtrip_preserves_bytes_for_small_and_offloaded_sizes() {
        for len in [64 * 1024, 2 * 1024 * 1024] {
            let text: String = (0..)
                .map(|n: u32| format!("line {n}\n"))
                .take(len / 8)
                .collect();
            let plain = serde_json::to_vec(&serde_json::json!({ "input": text })).unwrap();
            let compressed = zstd_body(&plain).await.expect("compressed");
            assert!(compressed.len() < plain.len());
            let decoded = zstd::stream::decode_all(std::io::Cursor::new(compressed)).unwrap();
            assert_eq!(decoded, plain);
        }
    }

    #[tokio::test]
    async fn zstd_body_returns_none_when_compression_does_not_shrink() {
        for plain in [b"{}".as_slice(), &[0u8; 8]] {
            assert!(zstd_body(plain).await.is_none());
        }
    }
}
