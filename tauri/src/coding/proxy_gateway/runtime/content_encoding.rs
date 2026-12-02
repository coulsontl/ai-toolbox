//! HTTP content-encoding helpers for the local proxy gateway.
//!
//! Incoming clients (notably Codex Desktop while signed into official auth) may
//! send compressed JSON request bodies with `Content-Encoding: zstd`. Upstream
//! responses can also arrive compressed when Accept-Encoding is not forced to
//! identity. This module owns the shared decompress path for both sides.

use super::http_io::DebugBodyStream;
use futures_util::{Stream, StreamExt};
use std::io::Read;
use std::pin::Pin;
use std::task::{Context, Poll};

pub(super) const MAX_DECOMPRESSED_BODY_BYTES: usize = 128 * 1024 * 1024;
const DECOMPRESSED_BODY_TOO_LARGE_ERROR: &str =
    "Decompressed body exceeds the maximum allowed size";

/// Split a content-encoding value into ordered codings, dropping identity/empty.
///
/// HTTP allows stacked encodings such as `gzip, zstd`. Repeated headers are
/// equivalent to comma-joining values before calling this helper.
fn split_codings(content_encoding: &str) -> Vec<&str> {
    content_encoding
        .split(',')
        .map(str::trim)
        .filter(|coding| !coding.is_empty() && !coding.eq_ignore_ascii_case("identity"))
        .collect()
}

fn is_single_supported(coding: &str) -> bool {
    matches!(
        coding.to_ascii_lowercase().as_str(),
        "gzip" | "x-gzip" | "deflate" | "br" | "zstd" | "zst"
    )
}

fn read_decoder_with_limit(
    decoder: impl Read,
    output_limit: usize,
) -> Result<Vec<u8>, std::io::Error> {
    let mut limited_decoder = decoder.take(output_limit.saturating_add(1) as u64);
    let mut decompressed = Vec::new();
    let mut buffer = [0_u8; 8192];
    loop {
        let read = limited_decoder.read(&mut buffer)?;
        if read == 0 {
            return Ok(decompressed);
        }
        if decompressed.len().saturating_add(read) > output_limit {
            return Err(decompressed_body_too_large_error());
        }
        decompressed.extend_from_slice(&buffer[..read]);
    }
}

fn decompressed_body_too_large_error() -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        DECOMPRESSED_BODY_TOO_LARGE_ERROR,
    )
}

pub(super) fn is_decompressed_body_too_large(error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::InvalidData
        && error.to_string() == DECOMPRESSED_BODY_TOO_LARGE_ERROR
}

fn decompress_single(
    coding: &str,
    body: &[u8],
    output_limit: usize,
) -> Result<Option<Vec<u8>>, std::io::Error> {
    match coding.to_ascii_lowercase().as_str() {
        "gzip" | "x-gzip" => {
            let decoder = flate2::read::GzDecoder::new(body);
            read_decoder_with_limit(decoder, output_limit).map(Some)
        }
        "deflate" => {
            // RFC 9110: deflate means zlib-wrapped. Some clients send raw deflate.
            let zlib = flate2::read::ZlibDecoder::new(body);
            match read_decoder_with_limit(zlib, output_limit) {
                Ok(decompressed) => Ok(Some(decompressed)),
                Err(error) if is_decompressed_body_too_large(&error) => Err(error),
                Err(_) => {
                    let raw = flate2::read::DeflateDecoder::new(body);
                    read_decoder_with_limit(raw, output_limit).map(Some)
                }
            }
        }
        "br" => {
            let decoder = brotli::Decompressor::new(body, 4096);
            read_decoder_with_limit(decoder, output_limit).map(Some)
        }
        "zstd" | "zst" => {
            // Codex official-login clients commonly use Compression::Zstd.
            let decoder = zstd::stream::read::Decoder::new(body)?;
            read_decoder_with_limit(decoder, output_limit).map(Some)
        }
        _ => Ok(None),
    }
}

/// Decompress body bytes for a content-encoding value, including stacked codings.
///
/// RFC 9110 §8.4 lists codings in application order, so decoding must reverse them.
/// Returns `Ok(None)` when any coding is unsupported so callers can keep the
/// original body and headers instead of half-decoding.
pub(super) fn decompress_body(
    content_encoding: &str,
    body: &[u8],
    output_limit: usize,
) -> Result<Option<Vec<u8>>, std::io::Error> {
    let codings = split_codings(content_encoding);
    if codings.is_empty() {
        return Ok(None);
    }
    if !codings.iter().all(|coding| is_single_supported(coding)) {
        return Ok(None);
    }

    let mut data: Option<Vec<u8>> = None;
    for coding in codings.iter().rev() {
        let input = data.as_deref().unwrap_or(body);
        match decompress_single(coding, input, output_limit)? {
            Some(decompressed) => data = Some(decompressed),
            None => return Ok(None),
        }
    }
    Ok(data)
}

/// Whether every non-identity coding in the value can be decompressed.
pub(super) fn is_supported_content_encoding(content_encoding: &str) -> bool {
    let codings = split_codings(content_encoding);
    !codings.is_empty() && codings.iter().all(|coding| is_single_supported(coding))
}

/// Collect content-encoding from raw header pairs, joining repeated headers.
pub(super) fn get_content_encoding_from_pairs(headers: &[(String, String)]) -> Option<String> {
    let combined = headers
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case("content-encoding"))
        .map(|(_, value)| value.trim())
        .filter(|value| !value.is_empty())
        .collect::<Vec<_>>()
        .join(", ")
        .to_ascii_lowercase();
    if split_codings(&combined).is_empty() {
        return None;
    }
    Some(combined)
}

/// Collect content-encoding from a reqwest/header map, joining repeated headers.
pub(super) fn get_content_encoding_from_header_map(
    headers: &reqwest::header::HeaderMap,
) -> Option<String> {
    let combined = headers
        .get_all(reqwest::header::CONTENT_ENCODING)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .collect::<Vec<_>>()
        .join(", ")
        .to_ascii_lowercase();
    if split_codings(&combined).is_empty() {
        return None;
    }
    Some(combined)
}

/// Decompress a body when content-encoding is present and supported.
///
/// Returns `(body, true)` after a successful decode, or `(body, false)` when no
/// encoding is present / only identity. Unsupported encodings leave the body
/// unchanged so callers can keep the original content-encoding header.
pub(super) fn maybe_decompress_encoded_body(
    content_encoding: Option<&str>,
    body: Vec<u8>,
    output_limit: usize,
) -> Result<(Vec<u8>, bool), std::io::Error> {
    let Some(encoding) = content_encoding else {
        return Ok((body, false));
    };
    match decompress_body(encoding, &body, output_limit)? {
        Some(decompressed) => Ok((decompressed, true)),
        None => Ok((body, false)),
    }
}

/// Whether a content-encoding value is exactly one gzip coding.
///
/// Privacy restoration needs text. Streaming responses are otherwise relayed
/// verbatim, so only this single coding has a decoder; stacked or unsupported
/// codings must fail closed instead of leaking unresolved placeholders.
pub(super) fn is_streaming_gzip_encoding(content_encoding: &str) -> bool {
    let codings = split_codings(content_encoding);
    codings.len() == 1 && matches!(codings[0].to_ascii_lowercase().as_str(), "gzip" | "x-gzip")
}

/// Incrementally decompress gzip members for the privacy restore path.
///
/// Member framing is parsed here instead of using `flate2::read::GzDecoder` so
/// restored frames can be emitted as soon as they are produced. Each member is
/// validated against its trailer (CRC32 and ISIZE), concatenated members are
/// decoded in order, and a missing or corrupt trailer fails the stream instead
/// of looking like a clean end of body.
pub(super) fn decode_gzip_body_stream(inner: DebugBodyStream) -> DebugBodyStream {
    decode_gzip_body_stream_with_prefix(inner, "privacy_stream_decode_failed")
}

/// Incrementally decompress a gzip body stream, tagging failures with
/// `error_prefix`.
///
/// The privacy restore path keeps `privacy_stream_decode_failed` (the writer
/// maps it to `privacy_restore_failed`). Cross-protocol / Ollama conversion has
/// no privacy mapping, so it passes `upstream_stream_decode_failed` to avoid
/// reporting a non-privacy decode failure as a privacy one.
pub(super) fn decode_gzip_body_stream_with_prefix(
    inner: DebugBodyStream,
    error_prefix: &'static str,
) -> DebugBodyStream {
    Box::pin(GzipBodyStream {
        inner,
        error_prefix,
        decompressor: flate2::Decompress::new(false),
        crc: flate2::Crc::new(),
        phase: GzipPhase::Header,
        pending: Vec::new(),
        eof: false,
        members_completed: 0,
        finished: false,
        emitted: 0,
    })
}

const GZIP_TRAILER_BYTES: usize = 8;

#[derive(Clone, Copy, PartialEq, Eq)]
enum GzipPhase {
    Header,
    Deflate,
    Trailer,
}

struct GzipBodyStream {
    inner: DebugBodyStream,
    error_prefix: &'static str,
    decompressor: flate2::Decompress,
    crc: flate2::Crc,
    phase: GzipPhase,
    pending: Vec<u8>,
    eof: bool,
    members_completed: usize,
    finished: bool,
    emitted: usize,
}

impl GzipBodyStream {
    /// Fail the stream, marking it finished so no further items are produced.
    fn fail(&mut self, detail: impl std::fmt::Display) -> Poll<Option<Result<Vec<u8>, String>>> {
        self.finished = true;
        Poll::Ready(Some(Err(format!("{}: {detail}", self.error_prefix))))
    }

    /// Pull the next upstream chunk into `pending`, or observe the transport end.
    fn fill_pending(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), String>> {
        loop {
            match self.inner.poll_next_unpin(cx) {
                Poll::Ready(Some(Ok(chunk))) => {
                    if chunk.is_empty() {
                        continue;
                    }
                    self.pending.extend_from_slice(&chunk);
                    return Poll::Ready(Ok(()));
                }
                Poll::Ready(Some(Err(error))) => {
                    self.finished = true;
                    return Poll::Ready(Err(error));
                }
                Poll::Ready(None) => {
                    self.eof = true;
                    return Poll::Ready(Ok(()));
                }
                Poll::Pending => return Poll::Pending,
            }
        }
    }
}

impl Stream for GzipBodyStream {
    type Item = Result<Vec<u8>, String>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        loop {
            if this.finished {
                return Poll::Ready(None);
            }
            match this.phase {
                GzipPhase::Header => match gzip_header_len(&this.pending) {
                    Ok(Some(header_len)) => {
                        if header_len > MAX_GZIP_HEADER_BYTES {
                            return this.fail("gzip header exceeds the limit");
                        }
                        this.pending.drain(..header_len);
                        this.decompressor.reset(false);
                        this.crc.reset();
                        this.phase = GzipPhase::Deflate;
                    }
                    Ok(None) => {
                        if this.pending.len() > MAX_GZIP_HEADER_BYTES {
                            return this.fail("gzip header exceeds the limit");
                        }
                        if this.eof {
                            if this.pending.is_empty() {
                                if this.members_completed > 0 {
                                    // Every member was decoded and verified; the
                                    // body ended exactly at a member boundary.
                                    this.finished = true;
                                    return Poll::Ready(None);
                                }
                                return this.fail("gzip stream is empty");
                            }
                            return this.fail("gzip header is truncated");
                        }
                        match this.fill_pending(cx) {
                            Poll::Ready(Ok(())) => continue,
                            Poll::Ready(Err(error)) => return Poll::Ready(Some(Err(error))),
                            Poll::Pending => return Poll::Pending,
                        }
                    }
                    Err(detail) => return this.fail(detail),
                },
                GzipPhase::Deflate => {
                    let mut output = vec![0_u8; 16 * 1024];
                    let before_in = this.decompressor.total_in();
                    let before_out = this.decompressor.total_out();
                    let status = match this.decompressor.decompress(
                        &this.pending,
                        &mut output,
                        flate2::FlushDecompress::None,
                    ) {
                        Ok(status) => status,
                        Err(error) => return this.fail(format!("gzip body is invalid: {error}")),
                    };
                    let consumed = (this.decompressor.total_in() - before_in) as usize;
                    this.pending.drain(..consumed);
                    let produced = (this.decompressor.total_out() - before_out) as usize;
                    output.truncate(produced);
                    this.crc.update(&output);
                    this.emitted = this.emitted.saturating_add(produced);
                    if this.emitted > MAX_DECOMPRESSED_BODY_BYTES {
                        return this.fail("decompressed body exceeds the maximum allowed size");
                    }
                    if status == flate2::Status::StreamEnd {
                        this.phase = GzipPhase::Trailer;
                    }
                    if !output.is_empty() {
                        return Poll::Ready(Some(Ok(output)));
                    }
                    if status == flate2::Status::StreamEnd {
                        continue;
                    }
                    // The decoder needs more input. Pending bytes it has not
                    // consumed yet are an incomplete block, so appending the
                    // next chunk is safe; at EOF the member is truncated.
                    if consumed > 0 && !this.pending.is_empty() {
                        continue;
                    }
                    if this.eof {
                        return this.fail("gzip body is truncated");
                    }
                    match this.fill_pending(cx) {
                        Poll::Ready(Ok(())) => continue,
                        Poll::Ready(Err(error)) => return Poll::Ready(Some(Err(error))),
                        Poll::Pending => return Poll::Pending,
                    }
                }
                GzipPhase::Trailer => {
                    if this.pending.len() < GZIP_TRAILER_BYTES {
                        if this.eof {
                            return this.fail("gzip trailer is truncated");
                        }
                        match this.fill_pending(cx) {
                            Poll::Ready(Ok(())) => continue,
                            Poll::Ready(Err(error)) => return Poll::Ready(Some(Err(error))),
                            Poll::Pending => return Poll::Pending,
                        }
                    }
                    let expected_crc = u32::from_le_bytes(
                        this.pending[..4]
                            .try_into()
                            .expect("checked trailer length"),
                    );
                    let expected_size = u32::from_le_bytes(
                        this.pending[4..GZIP_TRAILER_BYTES]
                            .try_into()
                            .expect("checked trailer length"),
                    );
                    if this.crc.sum() != expected_crc {
                        return this.fail("gzip trailer crc mismatch");
                    }
                    if this.crc.amount() != expected_size {
                        return this.fail("gzip trailer size mismatch");
                    }
                    this.pending.drain(..GZIP_TRAILER_BYTES);
                    this.members_completed += 1;
                    // A gzip file may concatenate members; loop back and parse
                    // the next header, or end cleanly if the body ends here.
                    this.phase = GzipPhase::Header;
                }
            }
        }
    }
}

const MAX_GZIP_HEADER_BYTES: usize = 64 * 1024;

/// Return the gzip header length, `None` while more bytes are needed.
fn gzip_header_len(data: &[u8]) -> Result<Option<usize>, &'static str> {
    if data.len() < 10 {
        return Ok(None);
    }
    if data[0] != 0x1f || data[1] != 0x8b {
        return Err("invalid gzip magic");
    }
    if data[2] != 8 {
        return Err("unsupported gzip method");
    }
    let flags = data[3];
    if flags & 0xe0 != 0 {
        return Err("unsupported gzip flags");
    }
    let mut offset = 10;
    if flags & 0x04 != 0 {
        if data.len() < offset + 2 {
            return Ok(None);
        }
        let extra_len = usize::from(u16::from_le_bytes([data[offset], data[offset + 1]]));
        offset += 2 + extra_len;
        if data.len() < offset {
            return Ok(None);
        }
    }
    for flag in [0x08, 0x10] {
        if flags & flag != 0 {
            let Some(end) = data[offset..].iter().position(|byte| *byte == 0) else {
                return Ok(None);
            };
            offset += end + 1;
        }
    }
    if flags & 0x02 != 0 {
        let crc_offset = offset;
        offset += 2;
        if data.len() < offset {
            return Ok(None);
        }
        if offset > MAX_GZIP_HEADER_BYTES {
            return Err("gzip header exceeds the limit");
        }
        // FHCRC is the low 16 bits of the CRC32 over the header bytes that
        // precede this field (RFC 1952 §2.3.1.2).
        let mut header_crc = flate2::Crc::new();
        header_crc.update(&data[..crc_offset]);
        let expected = u16::from_le_bytes([data[crc_offset], data[crc_offset + 1]]);
        if (header_crc.sum() & 0xffff) as u16 != expected {
            return Err("gzip header crc mismatch");
        }
    }
    if data.len() < offset {
        return Ok(None);
    }
    Ok(Some(offset))
}

/// Drop entity headers that become stale after body decompression.
pub(super) fn strip_decoded_entity_headers(headers: &mut Vec<(String, String)>) {
    headers.retain(|(name, _)| {
        !name.eq_ignore_ascii_case("content-encoding")
            && !name.eq_ignore_ascii_case("content-length")
            && !name.eq_ignore_ascii_case("transfer-encoding")
            && !name.eq_ignore_ascii_case("etag")
            && !name.eq_ignore_ascii_case("content-md5")
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::StreamExt;
    use reqwest::header::{HeaderMap, HeaderValue, CONTENT_ENCODING};
    use std::io::Write;

    const TEST_OUTPUT_LIMIT: usize = 1024 * 1024;

    fn gzip_test_bytes(payload: &[u8]) -> Vec<u8> {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(payload).unwrap();
        encoder.finish().unwrap()
    }

    fn gzip_with_filename(filename: Vec<u8>, payload: &[u8]) -> Vec<u8> {
        let mut encoder = flate2::GzBuilder::new()
            .filename(filename)
            .write(Vec::new(), flate2::Compression::default());
        encoder.write_all(payload).unwrap();
        encoder.finish().unwrap()
    }

    /// Rebuild a flat gzip member with an FHCRC field so both the valid and the
    /// corrupted form can be exercised; the DEFLATE payload and trailer are
    /// reused unchanged because FHCRC only covers the header.
    fn gzip_member_with_header_crc(payload: &[u8], corrupt: bool) -> Vec<u8> {
        let compressed = gzip_test_bytes(payload);
        let mut header = compressed[..10].to_vec();
        header[3] |= 0x02;
        let mut header_crc = flate2::Crc::new();
        header_crc.update(&header);
        let mut value = (header_crc.sum() & 0xffff) as u16;
        if corrupt {
            value ^= 0xffff;
        }
        let mut bytes = header;
        bytes.extend_from_slice(&value.to_le_bytes());
        bytes.extend_from_slice(&compressed[10..]);
        bytes
    }

    #[test]
    fn decompress_body_deflate_handles_zlib_wrapped_per_rfc9110() {
        let payload = br#"{"ok":true}"#;
        let mut encoder =
            flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(payload).unwrap();
        let compressed = encoder.finish().unwrap();

        let decompressed = decompress_body("deflate", &compressed, TEST_OUTPUT_LIMIT)
            .unwrap()
            .unwrap();
        assert_eq!(decompressed, payload);
    }

    #[test]
    fn decompress_body_deflate_falls_back_to_raw_stream() {
        let payload = br#"{"ok":true}"#;
        let mut encoder =
            flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(payload).unwrap();
        let compressed = encoder.finish().unwrap();

        let decompressed = decompress_body("deflate", &compressed, TEST_OUTPUT_LIMIT)
            .unwrap()
            .unwrap();
        assert_eq!(decompressed, payload);
    }

    #[test]
    fn decompress_body_gzip_and_x_gzip_roundtrip() {
        let payload = br#"{"hello":"gzip"}"#;
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(payload).unwrap();
        let compressed = encoder.finish().unwrap();

        assert_eq!(
            decompress_body("gzip", &compressed, TEST_OUTPUT_LIMIT)
                .unwrap()
                .unwrap(),
            payload
        );
        assert_eq!(
            decompress_body("x-gzip", &compressed, TEST_OUTPUT_LIMIT)
                .unwrap()
                .unwrap(),
            payload
        );
    }

    #[test]
    fn decompress_body_brotli_roundtrip() {
        let payload = br#"{"hello":"br"}"#;
        let mut compressed = Vec::new();
        brotli::BrotliCompress(
            &mut std::io::Cursor::new(payload),
            &mut compressed,
            &brotli::enc::BrotliEncoderParams::default(),
        )
        .unwrap();

        let decompressed = decompress_body("br", &compressed, TEST_OUTPUT_LIMIT)
            .unwrap()
            .unwrap();
        assert_eq!(decompressed, payload);
    }

    #[test]
    fn decompress_body_zstd_roundtrip() {
        let payload = br#"{"hello":"world","n":42}"#;
        let compressed = zstd::stream::encode_all(std::io::Cursor::new(&payload[..]), 0).unwrap();
        let decompressed = decompress_body("zstd", &compressed, TEST_OUTPUT_LIMIT)
            .unwrap()
            .unwrap();
        assert_eq!(decompressed, payload);
        assert_eq!(
            decompress_body("zst", &compressed, TEST_OUTPUT_LIMIT)
                .unwrap()
                .unwrap(),
            payload
        );
    }

    #[test]
    fn decompress_body_stacked_gzip_then_zstd_decodes_in_reverse() {
        let payload = br#"{"stacked":true}"#;
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gz.write_all(payload).unwrap();
        let gzipped = gz.finish().unwrap();
        let stacked = zstd::stream::encode_all(std::io::Cursor::new(&gzipped[..]), 0).unwrap();

        let decompressed = decompress_body("gzip, zstd", &stacked, TEST_OUTPUT_LIMIT)
            .unwrap()
            .unwrap();
        assert_eq!(decompressed, payload);
    }

    #[test]
    fn decompress_body_enforces_output_limit_for_every_supported_coding() {
        let payload = vec![b'x'; 1024];

        let mut gzip_encoder =
            flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gzip_encoder.write_all(&payload).unwrap();
        let gzip = gzip_encoder.finish().unwrap();

        let mut zlib_encoder =
            flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        zlib_encoder.write_all(&payload).unwrap();
        let zlib = zlib_encoder.finish().unwrap();

        let mut raw_deflate_encoder =
            flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
        raw_deflate_encoder.write_all(&payload).unwrap();
        let raw_deflate = raw_deflate_encoder.finish().unwrap();

        let mut brotli = Vec::new();
        brotli::BrotliCompress(
            &mut std::io::Cursor::new(&payload),
            &mut brotli,
            &brotli::enc::BrotliEncoderParams::default(),
        )
        .unwrap();

        let zstd = zstd::stream::encode_all(std::io::Cursor::new(&payload), 0).unwrap();

        for (coding, compressed) in [
            ("gzip", gzip),
            ("deflate", zlib),
            ("deflate", raw_deflate),
            ("br", brotli),
            ("zstd", zstd),
        ] {
            let error = decompress_body(coding, &compressed, 64).unwrap_err();
            assert_eq!(error.kind(), std::io::ErrorKind::InvalidData, "{coding}");
            assert_eq!(error.to_string(), DECOMPRESSED_BODY_TOO_LARGE_ERROR);
        }
    }

    #[test]
    fn decompress_body_enforces_output_limit_on_each_stacked_layer() {
        let payload = vec![b'x'; 1024];
        let mut gzip_encoder =
            flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gzip_encoder.write_all(&payload).unwrap();
        let gzip = gzip_encoder.finish().unwrap();
        let stacked = zstd::stream::encode_all(std::io::Cursor::new(&gzip), 0).unwrap();

        let error = decompress_body("gzip, zstd", &stacked, 64).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
        assert_eq!(error.to_string(), DECOMPRESSED_BODY_TOO_LARGE_ERROR);
    }

    #[test]
    fn decompress_body_stacked_with_unsupported_returns_none() {
        let result =
            decompress_body("snappy, zstd", b"\x00\x01\x02\x03", TEST_OUTPUT_LIMIT).unwrap();
        assert!(result.is_none());
    }

    #[test]
    fn decompress_body_unknown_encoding_returns_none_to_keep_headers() {
        let result = decompress_body("snappy", b"\x00\x01\x02\x03", TEST_OUTPUT_LIMIT).unwrap();
        assert!(result.is_none());
    }

    #[test]
    fn is_supported_content_encoding_matches_decompressable() {
        for encoding in [
            "gzip",
            "x-gzip",
            "deflate",
            "br",
            "zstd",
            "zst",
            "gzip, zstd",
            "GZIP",
            "Zstd",
        ] {
            assert!(
                is_supported_content_encoding(encoding),
                "{encoding} should be supported"
            );
        }
        for encoding in ["identity", "snappy", "compress", "", "gzip, snappy"] {
            assert!(
                !is_supported_content_encoding(encoding),
                "{encoding} should not be supported"
            );
        }
    }

    #[test]
    fn get_content_encoding_from_pairs_combines_repeated_headers() {
        let headers = vec![
            ("Content-Encoding".to_string(), "gzip".to_string()),
            ("content-encoding".to_string(), "zstd".to_string()),
        ];
        assert_eq!(
            get_content_encoding_from_pairs(&headers).as_deref(),
            Some("gzip, zstd")
        );
    }

    #[test]
    fn get_content_encoding_from_pairs_ignores_identity_only() {
        let headers = vec![("content-encoding".to_string(), "identity".to_string())];
        assert_eq!(get_content_encoding_from_pairs(&headers), None);
    }

    #[test]
    fn get_content_encoding_from_header_map_combines_repeated_headers() {
        let mut headers = HeaderMap::new();
        headers.append(CONTENT_ENCODING, HeaderValue::from_static("gzip"));
        headers.append(CONTENT_ENCODING, HeaderValue::from_static("zstd"));
        assert_eq!(
            get_content_encoding_from_header_map(&headers).as_deref(),
            Some("gzip, zstd")
        );
    }

    #[test]
    fn streaming_gzip_encoding_accepts_only_a_single_gzip_coding() {
        for encoding in ["gzip", "x-gzip", "GZIP", " gzip "] {
            assert!(
                is_streaming_gzip_encoding(encoding),
                "{encoding} should decode"
            );
        }
        for encoding in ["identity", "", "zstd", "br", "deflate", "gzip, zstd"] {
            assert!(
                !is_streaming_gzip_encoding(encoding),
                "{encoding} must fail closed"
            );
        }
    }

    #[tokio::test]
    async fn decode_gzip_body_stream_decompresses_fragmented_input() {
        let plaintext = concat!(
            "event: response.output_text.delta\n",
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"hello\"}\n\n",
            "data: [DONE]\n\n"
        );
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(plaintext.as_bytes()).unwrap();
        let compressed = encoder.finish().unwrap();
        let chunks = compressed
            .chunks(5)
            .map(|chunk| Ok(chunk.to_vec()))
            .collect::<Vec<_>>();
        let output = decode_gzip_body_stream(Box::pin(futures_util::stream::iter(chunks)))
            .collect::<Vec<_>>()
            .await
            .into_iter()
            .collect::<Result<Vec<_>, _>>()
            .expect("gzip stream decodes")
            .concat();
        assert_eq!(String::from_utf8(output).unwrap(), plaintext);
    }

    #[tokio::test]
    async fn decode_gzip_body_stream_reports_a_truncated_member() {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder
            .write_all(b"data: {\"type\":\"message_stop\"}\n\n")
            .unwrap();
        let compressed = encoder.finish().unwrap();
        let truncated = compressed[..compressed.len() / 2].to_vec();
        let chunks = vec![Ok(truncated)];
        let output = decode_gzip_body_stream(Box::pin(futures_util::stream::iter(chunks)))
            .collect::<Vec<_>>()
            .await;
        assert!(
            output.iter().any(|item| item
                .as_ref()
                .is_err_and(|error| error.contains("truncated"))),
            "a cut gzip member must not look like a clean EOF: {output:?}"
        );
    }

    #[tokio::test]
    async fn decode_gzip_body_stream_rejects_a_corrupt_trailer_crc() {
        let compressed = gzip_test_bytes(b"data: {\"type\":\"message_stop\"}\n\n");
        let mut corrupted = compressed;
        let crc_offset = corrupted.len() - GZIP_TRAILER_BYTES;
        corrupted[crc_offset] ^= 0xff;
        let output =
            decode_gzip_body_stream(Box::pin(futures_util::stream::iter(vec![Ok(corrupted)])))
                .collect::<Vec<_>>()
                .await;
        assert!(
            output.iter().any(|item| item
                .as_ref()
                .is_err_and(|error| error.contains("crc mismatch"))),
            "a corrupt gzip trailer must fail the stream: {output:?}"
        );
    }

    #[tokio::test]
    async fn decode_gzip_body_stream_rejects_a_corrupt_trailer_size() {
        let compressed = gzip_test_bytes(b"data: {\"type\":\"message_stop\"}\n\n");
        let mut corrupted = compressed;
        let size_offset = corrupted.len() - 4;
        corrupted[size_offset] ^= 0xff;
        let output =
            decode_gzip_body_stream(Box::pin(futures_util::stream::iter(vec![Ok(corrupted)])))
                .collect::<Vec<_>>()
                .await;
        assert!(
            output.iter().any(|item| item
                .as_ref()
                .is_err_and(|error| error.contains("size mismatch"))),
            "a corrupt gzip ISIZE must fail the stream: {output:?}"
        );
    }

    #[tokio::test]
    async fn decode_gzip_body_stream_rejects_a_missing_trailer() {
        let compressed = gzip_test_bytes(b"data: {\"type\":\"message_stop\"}\n\n");
        let without_trailer = compressed[..compressed.len() - GZIP_TRAILER_BYTES].to_vec();
        let output = decode_gzip_body_stream(Box::pin(futures_util::stream::iter(vec![Ok(
            without_trailer,
        )])))
        .collect::<Vec<_>>()
        .await;
        assert!(
            output.iter().any(|item| item
                .as_ref()
                .is_err_and(|error| error.contains("trailer is truncated"))),
            "a gzip member without its trailer must not look clean: {output:?}"
        );
    }

    #[tokio::test]
    async fn decode_gzip_body_stream_decodes_concatenated_members() {
        let mut concatenated = gzip_test_bytes(b"first\n");
        concatenated.extend_from_slice(&gzip_test_bytes(b"second\n"));
        let chunks = concatenated
            .chunks(7)
            .map(|chunk| Ok(chunk.to_vec()))
            .collect::<Vec<_>>();
        let output = decode_gzip_body_stream(Box::pin(futures_util::stream::iter(chunks)))
            .collect::<Vec<_>>()
            .await
            .into_iter()
            .collect::<Result<Vec<_>, _>>()
            .expect("concatenated gzip members decode")
            .concat();
        assert_eq!(
            String::from_utf8(output).unwrap(),
            "first\nsecond\n",
            "later gzip members must not be dropped silently"
        );
    }

    #[tokio::test]
    async fn decode_gzip_body_stream_rejects_trailing_garbage() {
        let mut garbage_suffixed = gzip_test_bytes(b"payload");
        garbage_suffixed.extend_from_slice(b"0123456789");
        let output = decode_gzip_body_stream(Box::pin(futures_util::stream::iter(vec![Ok(
            garbage_suffixed,
        )])))
        .collect::<Vec<_>>()
        .await;
        assert!(
            output.iter().any(|item| item
                .as_ref()
                .is_err_and(|error| error.contains("invalid gzip magic"))),
            "bytes after a verified member must not be ignored: {output:?}"
        );
    }

    #[tokio::test]
    async fn decode_gzip_body_stream_rejects_an_oversized_header_in_one_chunk() {
        let compressed = gzip_with_filename(vec![b'a'; 70 * 1024], b"payload");
        let output =
            decode_gzip_body_stream(Box::pin(futures_util::stream::iter(vec![Ok(compressed)])))
                .collect::<Vec<_>>()
                .await;
        assert!(
            output.iter().any(|item| item
                .as_ref()
                .is_err_and(|error| error.contains("header exceeds the limit"))),
            "a complete oversized header must not bypass the limit: {output:?}"
        );
    }

    #[tokio::test]
    async fn decode_gzip_body_stream_accepts_a_valid_header_crc() {
        let payload = b"header crc ok\n";
        let compressed = gzip_member_with_header_crc(payload, false);
        let output =
            decode_gzip_body_stream(Box::pin(futures_util::stream::iter(vec![Ok(compressed)])))
                .collect::<Vec<_>>()
                .await
                .into_iter()
                .collect::<Result<Vec<_>, _>>()
                .expect("a valid FHCRC header decodes")
                .concat();
        assert_eq!(output, payload);
    }

    #[tokio::test]
    async fn decode_gzip_body_stream_rejects_a_corrupt_header_crc() {
        let compressed = gzip_member_with_header_crc(b"header crc bad\n", true);
        let output =
            decode_gzip_body_stream(Box::pin(futures_util::stream::iter(vec![Ok(compressed)])))
                .collect::<Vec<_>>()
                .await;
        assert!(
            output.iter().any(|item| item
                .as_ref()
                .is_err_and(|error| error.contains("header crc mismatch"))),
            "a corrupt FHCRC must fail the stream: {output:?}"
        );
    }
}
