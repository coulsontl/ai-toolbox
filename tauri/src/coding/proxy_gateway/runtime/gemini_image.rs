//! Gemini `generateContent` image generation/editing bridge.
//!
//! Mirrors Magpie's `drawGemini` (`internal/gateway/draw.go`): turns an
//! OpenAI images request into a Gemini `generateContent` body, and reads the
//! image parts back out of Gemini's JSON or SSE reply.

use base64::Engine as _;
use serde_json::{json, Map, Value};

use super::multipart::{multipart_field_from_parts, parse_multipart_parts, MultipartPart};

const MAX_GENERATE_IMAGES: usize = 10;
const ASPECT_RATIOS: [&str; 10] = [
    "1:1", "2:3", "3:2", "3:4", "4:3", "4:5", "5:4", "9:16", "16:9", "21:9",
];

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct GeminiInlineImage {
    pub(super) mime_type: String,
    /// Standard base64 of the image bytes.
    pub(super) data: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct GeminiImageInput {
    pub(super) prompt: String,
    pub(super) images: Vec<GeminiInlineImage>,
    pub(super) size: Option<String>,
    pub(super) quality: Option<String>,
    /// Number of images to draw, clamped to `1..=10`.
    pub(super) n: usize,
}

impl Default for GeminiImageInput {
    fn default() -> Self {
        Self {
            prompt: String::new(),
            images: Vec::new(),
            size: None,
            quality: None,
            n: 1,
        }
    }
}

/// Parse an OpenAI `/v1/images/generations` JSON request.
pub(super) fn parse_openai_image_generation_input(
    body: &Value,
) -> Result<GeminiImageInput, String> {
    let object = body
        .as_object()
        .ok_or_else(|| "request body must be a JSON object".to_string())?;
    Ok(GeminiImageInput {
        prompt: required_prompt(object)?,
        images: Vec::new(),
        size: optional_string_field(object, "size")?,
        quality: optional_string_field(object, "quality")?,
        n: optional_image_count(object)?,
    })
}

/// Parse an OpenAI `/v1/images/edits` JSON request.
pub(super) fn parse_openai_image_edit_json_input(
    body: &Value,
) -> Result<GeminiImageInput, String> {
    let object = body
        .as_object()
        .ok_or_else(|| "request body must be a JSON object".to_string())?;
    let prompt = required_prompt(object)?;

    let mut sources = Vec::new();
    for field in ["image", "images"] {
        if let Some(value) = object.get(field) {
            collect_image_sources(value, &mut sources);
        }
    }
    let mut images = Vec::with_capacity(sources.len());
    for source in &sources {
        images.push(parse_image_source(source)?);
    }
    if images.is_empty() {
        return Err("an edit needs the image to edit".to_string());
    }
    Ok(GeminiImageInput {
        prompt,
        images,
        size: optional_string_field(object, "size")?,
        quality: optional_string_field(object, "quality")?,
        n: optional_image_count(object)?,
    })
}

/// Parse an OpenAI `/v1/images/edits` multipart request.
pub(super) fn parse_openai_image_edit_multipart_input(
    content_type: &str,
    body: &[u8],
) -> Result<GeminiImageInput, String> {
    let parts = parse_multipart_parts(content_type, body)?;
    let prompt = multipart_field_from_parts(&parts, body, "prompt")
        .filter(|prompt| !prompt.trim().is_empty())
        .ok_or_else(|| "prompt is required".to_string())?;
    let text_field = |name: &str| {
        multipart_field_from_parts(&parts, body, name)
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
    };
    let n = match text_field("n") {
        Some(raw) => {
            let parsed = raw
                .parse::<i64>()
                .map_err(|_| "n must be an integer".to_string())?;
            clamp_image_count(parsed)
        }
        None => 1,
    };
    let mut images = Vec::new();
    for part in &parts {
        let name = part.name.as_deref().unwrap_or_default();
        if name != "image" && name != "image[]" {
            continue;
        }
        let bytes = part.content(body);
        if bytes.is_empty() {
            continue;
        }
        images.push(GeminiInlineImage {
            mime_type: part_image_mime_type(part, bytes),
            data: base64::engine::general_purpose::STANDARD.encode(bytes),
        });
    }
    if images.is_empty() {
        return Err("an edit needs the image to edit".to_string());
    }
    Ok(GeminiImageInput {
        prompt,
        images,
        size: text_field("size"),
        quality: text_field("quality"),
        n,
    })
}

fn required_prompt(object: &Map<String, Value>) -> Result<String, String> {
    let prompt = object
        .get("prompt")
        .and_then(Value::as_str)
        .ok_or_else(|| "prompt is required".to_string())?;
    if prompt.trim().is_empty() {
        return Err("prompt is required".to_string());
    }
    Ok(prompt.to_string())
}

fn optional_string_field(
    object: &Map<String, Value>,
    field: &str,
) -> Result<Option<String>, String> {
    match object.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => {
            let trimmed = text.trim();
            Ok((!trimmed.is_empty()).then(|| trimmed.to_string()))
        }
        Some(_) => Err(format!("{field} must be a string")),
    }
}

fn optional_image_count(object: &Map<String, Value>) -> Result<usize, String> {
    match object.get("n") {
        None | Some(Value::Null) => Ok(1),
        Some(Value::Number(number)) => {
            let parsed = number
                .as_i64()
                .or_else(|| number.as_f64().map(|value| value as i64))
                .ok_or_else(|| "n must be an integer".to_string())?;
            Ok(clamp_image_count(parsed))
        }
        Some(Value::String(text)) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                return Ok(1);
            }
            let parsed = trimmed
                .parse::<i64>()
                .map_err(|_| "n must be an integer".to_string())?;
            Ok(clamp_image_count(parsed))
        }
        Some(_) => Err("n must be an integer".to_string()),
    }
}

fn clamp_image_count(n: i64) -> usize {
    n.clamp(1, MAX_GENERATE_IMAGES as i64) as usize
}

fn collect_image_sources(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::String(text) => out.push(text.clone()),
        Value::Array(items) => {
            for item in items {
                collect_image_sources(item, out);
            }
        }
        Value::Object(object) => {
            if let Some(url) = object
                .get("url")
                .and_then(Value::as_str)
                .filter(|url| !url.is_empty())
            {
                out.push(url.to_string());
            } else if let Some(image_url) = object.get("image_url") {
                collect_image_sources(image_url, out);
            }
        }
        _ => {}
    }
}

fn parse_image_source(source: &str) -> Result<GeminiInlineImage, String> {
    let trimmed = source.trim();
    if let Some(rest) = trimmed.strip_prefix("data:") {
        let Some((meta, data)) = rest.split_once(',') else {
            return Err("an image's data: URL must be base64".to_string());
        };
        let Some(mime_type) = meta.strip_suffix(";base64") else {
            return Err("an image's data: URL must be base64".to_string());
        };
        let decoded = decode_base64(data.trim())
            .map_err(|error| format!("an image's data: URL isn't base64: {error}"))?;
        let mime_type = mime_type.trim();
        let mime_type = if mime_type.is_empty() {
            detect_image_mime_type(&decoded)
        } else {
            mime_type
        };
        return Ok(GeminiInlineImage {
            mime_type: mime_type.to_string(),
            data: base64::engine::general_purpose::STANDARD.encode(decoded),
        });
    }
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        return Err(
            "image URLs are not supported for Gemini image models: send the image as a data: URL (base64) instead of fetching it externally"
                .to_string(),
        );
    }
    if trimmed.is_empty() {
        return Err("an image is a data: URL or a base64-encoded image".to_string());
    }
    let decoded = decode_base64(trimmed)
        .map_err(|_| "an image is a data: URL or a base64-encoded image".to_string())?;
    if decoded.is_empty() {
        return Err("an image is a data: URL or a base64-encoded image".to_string());
    }
    Ok(GeminiInlineImage {
        mime_type: detect_image_mime_type(&decoded).to_string(),
        data: base64::engine::general_purpose::STANDARD.encode(decoded),
    })
}

fn decode_base64(input: &str) -> Result<Vec<u8>, base64::DecodeError> {
    base64::engine::general_purpose::STANDARD.decode(input)
}

fn part_image_mime_type(part: &MultipartPart, bytes: &[u8]) -> String {
    if let Some(content_type) = part.content_type.as_deref() {
        let media_type = content_type
            .split(';')
            .next()
            .unwrap_or(content_type)
            .trim()
            .to_ascii_lowercase();
        if !media_type.is_empty() && media_type != "application/octet-stream" {
            return media_type;
        }
    }
    detect_image_mime_type(bytes).to_string()
}

fn detect_image_mime_type(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        "image/png"
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        "image/jpeg"
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        "image/gif"
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        "image/webp"
    } else {
        "image/png"
    }
}

/// Build the Gemini `generateContent` request body for one image call.
pub(super) fn build_gemini_generate_content_body(
    input: &GeminiImageInput,
    model_id: &str,
) -> Value {
    let aspect_ratio = input.aspect_ratio();
    let mut parts = Vec::with_capacity(input.images.len() + 1);
    parts.push(json!({
        "text": draw_prompt(&input.prompt, aspect_ratio.as_deref()),
    }));
    for image in &input.images {
        parts.push(json!({
            "inlineData": {
                "mimeType": image.mime_type,
                "data": image.data,
            },
        }));
    }

    let mut generation_config = Map::new();
    generation_config.insert(
        "responseModalities".to_string(),
        json!(["TEXT", "IMAGE"]),
    );
    let image_size = input.image_size(model_id);
    if aspect_ratio.is_some() || image_size.is_some() {
        let mut image_config = Map::new();
        if let Some(aspect_ratio) = aspect_ratio {
            image_config.insert("aspectRatio".to_string(), Value::String(aspect_ratio));
        }
        if let Some(image_size) = image_size {
            image_config.insert("imageSize".to_string(), Value::String(image_size));
        }
        generation_config.insert("imageConfig".to_string(), Value::Object(image_config));
    }

    json!({
        "contents": [{
            "role": "user",
            "parts": parts,
        }],
        "generationConfig": Value::Object(generation_config),
    })
}

fn draw_prompt(prompt: &str, aspect_ratio: Option<&str>) -> String {
    match aspect_ratio {
        Some(ratio) => format!("{prompt}\n\nAspect ratio: {ratio}."),
        None => prompt.to_string(),
    }
}

impl GeminiImageInput {
    fn aspect_ratio(&self) -> Option<String> {
        let size = self.size.as_deref()?.trim();
        if size.is_empty() || tier_of(size).is_some() {
            return None;
        }
        aspect_among(size, &ASPECT_RATIOS)
    }

    fn image_size(&self, model_id: &str) -> Option<String> {
        let size = self.size.as_deref().unwrap_or_default();
        let tier = tier_of(size)
            .map(str::to_string)
            .or_else(|| image_size_of_pixels(size))
            .or_else(|| quality_tier(self.quality.as_deref()));
        let tier = tier?;
        takes_image_size(model_id).then_some(tier)
    }
}

fn tier_of(value: &str) -> Option<&'static str> {
    match value.trim().to_ascii_uppercase().as_str() {
        "1K" => Some("1K"),
        "2K" => Some("2K"),
        "4K" => Some("4K"),
        _ => None,
    }
}

fn image_size_of_pixels(size: &str) -> Option<String> {
    let normalized = size.trim().to_ascii_lowercase();
    let (width_text, height_text) = normalized.split_once('x')?;
    let width: f64 = width_text.trim().parse().ok()?;
    let height: f64 = height_text.trim().parse().ok()?;
    if width <= 0.0 || height <= 0.0 {
        return None;
    }
    let longest = width.max(height);
    if longest > 2048.0 {
        Some("4K".to_string())
    } else if longest > 1024.0 {
        Some("2K".to_string())
    } else {
        None
    }
}

fn quality_tier(quality: Option<&str>) -> Option<String> {
    match quality?.trim().to_ascii_lowercase().as_str() {
        "low" => Some("1K".to_string()),
        "medium" => Some("2K".to_string()),
        "high" | "hd" => Some("4K".to_string()),
        _ => None,
    }
}

fn takes_image_size(model: &str) -> bool {
    let lower = model.trim().to_ascii_lowercase();
    let bare = lower.rsplit('/').next().unwrap_or(&lower);
    if bare.starts_with("gemini-2") {
        return false;
    }
    if bare.starts_with("gemini-") || bare.starts_with("nano-banana") {
        return !bare.contains("lite");
    }
    true
}

fn aspect_among(size: &str, ratios: &[&str]) -> Option<String> {
    let normalized = size.trim().to_ascii_lowercase();
    let Some((width_text, height_text)) = normalized.split_once('x') else {
        if size.contains(':') {
            return Some(size.trim().to_string());
        }
        return None;
    };
    let width: f64 = width_text.trim().parse().ok()?;
    let height: f64 = height_text.trim().parse().ok()?;
    if width <= 0.0 || height <= 0.0 {
        return None;
    }
    let mut best: Option<&str> = None;
    let mut best_distance = f64::INFINITY;
    for ratio in ratios {
        let (width_ratio, height_ratio) = ratio.split_once(':')?;
        let width_ratio: f64 = width_ratio.parse().ok()?;
        let height_ratio: f64 = height_ratio.parse().ok()?;
        let distance = ((width / height).ln() - (width_ratio / height_ratio).ln()).abs();
        if distance < best_distance {
            best = Some(ratio);
            best_distance = distance;
        }
    }
    best.map(str::to_string)
}

/// Build the Gemini `generateContent` URL for a plugin's base URL.
pub(super) fn build_gemini_image_target_url(
    base_url: &str,
    upstream_model_id: &str,
) -> String {
    let base = base_url.trim().trim_end_matches('/');
    let base = base.strip_suffix("/openai").unwrap_or(base);
    let base = base.trim_end_matches('/');
    let model = upstream_model_id.trim();
    let model = model.strip_prefix("models/").unwrap_or(model);
    format!("{base}/models/{}:generateContent", gemini_model_path(model))
}

fn gemini_model_path(model: &str) -> String {
    let segments: Vec<&str> = model.split('/').collect();
    if segments
        .iter()
        .any(|segment| segment.is_empty() || *segment == "." || *segment == "..")
    {
        return percent_encode_path_segment(model);
    }
    segments
        .iter()
        .map(|segment| percent_encode_path_segment(segment))
        .collect::<Vec<_>>()
        .join("/")
}

/// Matches Go's `url.PathEscape`: unreserved plus `$ & + : @ =` stay as-is.
fn percent_encode_path_segment(segment: &str) -> String {
    let mut encoded = String::with_capacity(segment.len());
    for byte in segment.bytes() {
        let keep = byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b'-' | b'.' | b'_' | b'~' | b'$' | b'&' | b'+' | b':' | b'@' | b'='
            );
        if keep {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct ParsedGeminiImageResult {
    pub(super) images: Vec<GeminiInlineImage>,
    pub(super) text: String,
    pub(super) input_tokens: u64,
    pub(super) output_tokens: u64,
}

#[derive(Default)]
struct GeminiResponseAccumulator {
    images: Vec<GeminiInlineImage>,
    text: String,
    input_tokens: u64,
    output_tokens: u64,
}

impl GeminiResponseAccumulator {
    fn absorb_json(&mut self, value: &Value) -> Result<(), String> {
        let Some(object) = value.as_object() else {
            return Err("Gemini response chunk is not a JSON object".to_string());
        };
        if let Some(candidates) = object.get("candidates").and_then(Value::as_array) {
            for candidate in candidates {
                let Some(parts) = candidate
                    .get("content")
                    .and_then(|content| content.get("parts"))
                    .and_then(Value::as_array)
                else {
                    continue;
                };
                for part in parts {
                    if part.get("thought").and_then(Value::as_bool) == Some(true) {
                        continue;
                    }
                    if let Some(inline) = part
                        .get("inlineData")
                        .or_else(|| part.get("inline_data"))
                        .filter(|value| !value.is_null())
                    {
                        let Some(data) = inline
                            .get("data")
                            .and_then(Value::as_str)
                            .filter(|data| !data.is_empty())
                        else {
                            continue;
                        };
                        let decoded = base64::engine::general_purpose::STANDARD
                            .decode(data)
                            .map_err(|error| format!("Gemini image isn't base64: {error}"))?;
                        let mime_type = inline
                            .get("mimeType")
                            .or_else(|| inline.get("mime_type"))
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|mime| !mime.is_empty())
                            .unwrap_or_else(|| detect_image_mime_type(&decoded))
                            .to_string();
                        self.images.push(GeminiInlineImage {
                            mime_type,
                            data: base64::engine::general_purpose::STANDARD.encode(decoded),
                        });
                    }
                    if let Some(text) = part.get("text").and_then(Value::as_str) {
                        self.text.push_str(text);
                    }
                }
            }
        }
        if let Some(usage) = object.get("usageMetadata").and_then(Value::as_object) {
            if let Some(input) = json_u64(usage.get("promptTokenCount")) {
                self.input_tokens = input;
            }
            if let Some(output) = json_u64(usage.get("candidatesTokenCount")) {
                self.output_tokens = output;
            }
        }
        Ok(())
    }

    fn finish(self) -> Result<ParsedGeminiImageResult, String> {
        if self.images.is_empty() {
            return Err("Gemini response contains no image".to_string());
        }
        Ok(ParsedGeminiImageResult {
            images: self.images,
            text: self.text.trim().to_string(),
            input_tokens: self.input_tokens,
            output_tokens: self.output_tokens,
        })
    }
}

fn json_u64(value: Option<&Value>) -> Option<u64> {
    let value = value?;
    match value {
        Value::Number(number) => number.as_u64(),
        Value::String(text) => text.trim().parse().ok(),
        _ => None,
    }
}

fn is_sse_response(content_type: &str, body: &[u8]) -> bool {
    let media_type = content_type
        .split(';')
        .next()
        .unwrap_or(content_type)
        .trim();
    if media_type.eq_ignore_ascii_case("text/event-stream") {
        return true;
    }
    let trimmed = body
        .iter()
        .position(|byte| !byte.is_ascii_whitespace())
        .map(|index| &body[index..])
        .unwrap_or(&[]);
    trimmed.starts_with(b"data:")
}

/// Parse the JSON chunks of an SSE body. Standard SSE events are separated
/// by a blank line and may split one JSON payload across several `data:`
/// lines joined with `\n`. Some non-standard upstreams omit the blank line
/// between chunks; when the joined block is not valid JSON, fall back to
/// parsing each `data:` line as its own JSON chunk.
fn parse_sse_json_chunks(body: &[u8]) -> Result<Vec<Value>, String> {
    let text = String::from_utf8_lossy(body);
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut chunks = Vec::new();
    for block in normalized.split("\n\n") {
        let data_lines: Vec<&str> = block
            .lines()
            .filter_map(|line| line.strip_prefix("data:"))
            .map(|rest| rest.strip_prefix(' ').unwrap_or(rest))
            .collect();
        if data_lines.is_empty() {
            continue;
        }
        let payload = data_lines.join("\n");
        let trimmed = payload.trim();
        if trimmed.is_empty() || trimmed == "[DONE]" {
            continue;
        }
        match serde_json::from_str::<Value>(&payload) {
            Ok(value) => chunks.push(value),
            Err(joined_error) => {
                let mut parsed_lines = Vec::new();
                for line in &data_lines {
                    let line = line.trim();
                    if line.is_empty() || line == "[DONE]" {
                        continue;
                    }
                    match serde_json::from_str::<Value>(line) {
                        Ok(value) => parsed_lines.push(value),
                        Err(_) => {
                            return Err(format!(
                                "Gemini SSE chunk is not valid JSON: {joined_error}"
                            ));
                        }
                    }
                }
                chunks.extend(parsed_lines);
            }
        }
    }
    Ok(chunks)
}

/// Read one Gemini answer (plain JSON or an SSE stream) for its images,
/// text and usage.
pub(super) fn parse_gemini_image_response(
    content_type: &str,
    body: &[u8],
) -> Result<ParsedGeminiImageResult, String> {
    let mut accumulator = GeminiResponseAccumulator::default();
    if is_sse_response(content_type, body) {
        let chunks = parse_sse_json_chunks(body)?;
        if chunks.is_empty() {
            return Err("Gemini SSE response contains no data events".to_string());
        }
        for value in &chunks {
            accumulator.absorb_json(value)?;
        }
    } else {
        let value: Value = serde_json::from_slice(body)
            .map_err(|error| format!("Gemini response is not valid JSON: {error}"))?;
        accumulator.absorb_json(&value)?;
    }
    accumulator.finish()
}

/// Build the OpenAI `/v1/images/*` response from one or more Gemini answers.
pub(super) fn build_openai_images_response(results: &[ParsedGeminiImageResult]) -> Value {
    let mut data = Vec::new();
    let mut input_tokens = 0_u64;
    let mut output_tokens = 0_u64;
    for result in results {
        input_tokens += result.input_tokens;
        output_tokens += result.output_tokens;
        for image in &result.images {
            let mut entry = Map::new();
            entry.insert("b64_json".to_string(), Value::String(image.data.clone()));
            if !result.text.is_empty() {
                entry.insert(
                    "revised_prompt".to_string(),
                    Value::String(result.text.clone()),
                );
            }
            data.push(Value::Object(entry));
        }
    }
    json!({
        "created": chrono::Utc::now().timestamp(),
        "data": data,
        "usage": {
            "input_tokens": input_tokens,
            "output_tokens": output_tokens,
            "total_tokens": input_tokens + output_tokens,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_png_bytes() -> Vec<u8> {
        vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 1, 2, 3]
    }

    fn sample_jpeg_bytes() -> Vec<u8> {
        vec![0xFF, 0xD8, 0xFF, 0xE0, 4, 5, 6]
    }

    #[test]
    fn generation_request_parses_prompt_size_quality_and_n() {
        let input = parse_openai_image_generation_input(&json!({
            "model": "gemini-3-pro-image-preview",
            "prompt": "a cat",
            "size": "1536x1024",
            "quality": "high",
            "n": 3,
        }))
        .unwrap();
        assert_eq!(input.prompt, "a cat");
        assert!(input.images.is_empty());
        assert_eq!(input.size.as_deref(), Some("1536x1024"));
        assert_eq!(input.quality.as_deref(), Some("high"));
        assert_eq!(input.n, 3);

        let defaults = parse_openai_image_generation_input(&json!({"prompt": "x"})).unwrap();
        assert_eq!(defaults.n, 1);
        assert_eq!(defaults.size, None);

        let clamped = parse_openai_image_generation_input(&json!({"prompt": "x", "n": 99})).unwrap();
        assert_eq!(clamped.n, 10);
        let clamped_low =
            parse_openai_image_generation_input(&json!({"prompt": "x", "n": 0})).unwrap();
        assert_eq!(clamped_low.n, 1);

        assert!(parse_openai_image_generation_input(&json!({})).is_err());
        assert!(parse_openai_image_generation_input(&json!({"prompt": "  "})).is_err());
    }

    #[test]
    fn edit_json_reads_data_urls_base64_and_image_arrays() {
        let png = sample_png_bytes();
        let png_base64 = base64::engine::general_purpose::STANDARD.encode(&png);
        let input = parse_openai_image_edit_json_input(&json!({
            "prompt": "edit it",
            "images": [
                format!("data:image/png;base64,{png_base64}"),
                {"image_url": {"url": format!("data:image/jpeg;base64,{}", base64::engine::general_purpose::STANDARD.encode(sample_jpeg_bytes()))}},
            ],
        }))
        .unwrap();
        assert_eq!(input.images.len(), 2);
        assert_eq!(input.images[0].mime_type, "image/png");
        assert_eq!(input.images[0].data, png_base64);
        assert_eq!(input.images[1].mime_type, "image/jpeg");
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(&input.images[1].data)
                .unwrap(),
            sample_jpeg_bytes()
        );

        // Plain base64 is accepted and its MIME type is sniffed.
        let plain = parse_openai_image_edit_json_input(&json!({
            "prompt": "edit",
            "image": png_base64,
        }))
        .unwrap();
        assert_eq!(plain.images.len(), 1);
        assert_eq!(plain.images[0].mime_type, "image/png");

        // Remote URLs are refused instead of fetched.
        let error = parse_openai_image_edit_json_input(&json!({
            "prompt": "edit",
            "image": "https://example.com/cat.png",
        }))
        .unwrap_err();
        assert!(error.contains("not supported"));

        let error = parse_openai_image_edit_json_input(&json!({"prompt": "edit"})).unwrap_err();
        assert!(error.contains("needs the image"));
    }

    #[test]
    fn edit_multipart_reads_text_fields_and_image_parts() {
        let boundary = "test-boundary";
        let png = sample_png_bytes();
        let jpeg = sample_jpeg_bytes();
        let mut body = Vec::new();
        let mut push_text_part = |name: &str, value: &str| {
            body.extend_from_slice(
                format!(
                    "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
                )
                .as_bytes(),
            );
        };
        push_text_part("prompt", "make it blue");
        push_text_part("size", "16:9");
        push_text_part("quality", "high");
        push_text_part("n", "4");

        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"image\"; filename=\"a.png\"\r\nContent-Type: image/png\r\n\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(&png);
        body.extend_from_slice(b"\r\n");

        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"image[]\"; filename=\"b.bin\"\r\nContent-Type: application/octet-stream\r\n\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(&jpeg);
        body.extend_from_slice(b"\r\n");
        body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());

        let content_type = format!("multipart/form-data; boundary={boundary}");
        let input = parse_openai_image_edit_multipart_input(&content_type, &body).unwrap();
        assert_eq!(input.prompt, "make it blue");
        assert_eq!(input.size.as_deref(), Some("16:9"));
        assert_eq!(input.quality.as_deref(), Some("high"));
        assert_eq!(input.n, 4);
        assert_eq!(input.images.len(), 2);
        assert_eq!(input.images[0].mime_type, "image/png");
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(&input.images[0].data)
                .unwrap(),
            png
        );
        // application/octet-stream falls back to the JPEG magic bytes.
        assert_eq!(input.images[1].mime_type, "image/jpeg");
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(&input.images[1].data)
                .unwrap(),
            jpeg
        );
    }

    #[test]
    fn generate_content_body_carries_parts_and_image_config() {
        let input = GeminiImageInput {
            prompt: "a cat".to_string(),
            images: vec![GeminiInlineImage {
                mime_type: "image/png".to_string(),
                data: "AAAA".to_string(),
            }],
            size: Some("1536x1024".to_string()),
            quality: None,
            n: 1,
        };
        let body = build_gemini_generate_content_body(&input, "gemini-3-pro-image-preview");
        assert_eq!(body["contents"][0]["role"], "user");
        let parts = body["contents"][0]["parts"].as_array().unwrap();
        assert_eq!(parts[0]["text"], "a cat\n\nAspect ratio: 3:2.");
        assert_eq!(
            parts[1]["inlineData"],
            json!({"mimeType": "image/png", "data": "AAAA"})
        );
        assert_eq!(
            body["generationConfig"]["responseModalities"],
            json!(["TEXT", "IMAGE"])
        );
        assert_eq!(
            body["generationConfig"]["imageConfig"],
            json!({"aspectRatio": "3:2", "imageSize": "2K"})
        );

        // Gemini 2.x does not take imageSize; only the ratio goes out.
        let legacy = build_gemini_generate_content_body(&input, "gemini-2.5-flash-image");
        assert_eq!(
            legacy["generationConfig"]["imageConfig"],
            json!({"aspectRatio": "3:2"})
        );

        // A Lite model takes the ratio alone too.
        let lite = build_gemini_generate_content_body(&input, "gemini-3.1-flash-lite-image");
        assert_eq!(
            lite["generationConfig"]["imageConfig"],
            json!({"aspectRatio": "3:2"})
        );

        // Tier-as-size: ratio none, imageSize from the size.
        let mut tier_input = input.clone();
        tier_input.size = Some("4K".to_string());
        let tiered = build_gemini_generate_content_body(&tier_input, "gemini-3-pro-image-preview");
        let text = tiered["contents"][0]["parts"][0]["text"].as_str().unwrap();
        assert_eq!(text, "a cat");
        assert_eq!(
            tiered["generationConfig"]["imageConfig"],
            json!({"imageSize": "4K"})
        );

        // Quality seeds imageSize when the size asks for none.
        let mut quality_input = input.clone();
        quality_input.size = None;
        quality_input.quality = Some("medium".to_string());
        let qualified = build_gemini_generate_content_body(&quality_input, "gemini-3-pro-image-preview");
        assert_eq!(
            qualified["generationConfig"]["imageConfig"],
            json!({"imageSize": "2K"})
        );

        // No size/quality -> no imageConfig key.
        let mut bare_input = input;
        bare_input.size = None;
        bare_input.images.clear();
        let bare = build_gemini_generate_content_body(&bare_input, "gemini-3-pro-image-preview");
        assert!(bare["generationConfig"].get("imageConfig").is_none());
        assert_eq!(bare["contents"][0]["parts"][0]["text"], "a cat");
    }

    #[test]
    fn target_url_strips_trailing_slash_openai_and_models_prefix() {
        assert_eq!(
            build_gemini_image_target_url("https://generativelanguage.googleapis.com/v1beta/", "gemini-3-pro-image-preview"),
            "https://generativelanguage.googleapis.com/v1beta/models/gemini-3-pro-image-preview:generateContent"
        );
        assert_eq!(
            build_gemini_image_target_url("https://generativelanguage.googleapis.com/v1beta/openai", "models/gemini-3-pro-image-preview"),
            "https://generativelanguage.googleapis.com/v1beta/models/gemini-3-pro-image-preview:generateContent"
        );
        assert_eq!(
            build_gemini_image_target_url("https://proxy.example.com/v1beta/openai/", "publishers/google/models/gemini-image"),
            "https://proxy.example.com/v1beta/models/publishers/google/models/gemini-image:generateContent"
        );
        // A malformed path segment escapes the whole model name like Go.
        assert_eq!(
            build_gemini_image_target_url("https://example.com/v1beta", "../evil"),
            "https://example.com/v1beta/models/..%2Fevil:generateContent"
        );
    }

    #[test]
    fn gemini_response_reads_images_text_usage_and_skips_thoughts() {
        let png = sample_png_bytes();
        let png_base64 = base64::engine::general_purpose::STANDARD.encode(&png);
        let body = json!({
            "candidates": [{
                "content": {
                    "parts": [
                        {"text": "thinking", "thought": true},
                        {"text": "drawn "},
                        {"inlineData": {"mimeType": "image/png", "data": png_base64}},
                        {"inline_data": {"mime_type": "image/jpeg", "data": base64::engine::general_purpose::STANDARD.encode(sample_jpeg_bytes())}},
                        {"text": "done"},
                    ],
                },
            }],
            "usageMetadata": {"promptTokenCount": 12, "candidatesTokenCount": 34},
        });
        let parsed = parse_gemini_image_response(
            "application/json",
            &serde_json::to_vec(&body).unwrap(),
        )
        .unwrap();
        assert_eq!(parsed.images.len(), 2);
        assert_eq!(parsed.images[0].mime_type, "image/png");
        assert_eq!(parsed.images[0].data, png_base64);
        assert_eq!(parsed.images[1].mime_type, "image/jpeg");
        assert_eq!(parsed.text, "drawn done");
        assert_eq!(parsed.input_tokens, 12);
        assert_eq!(parsed.output_tokens, 34);

        // A response without an image is an error.
        let no_image = json!({"candidates": [{"content": {"parts": [{"text": "no"}]}}]});
        let error = parse_gemini_image_response(
            "application/json",
            &serde_json::to_vec(&no_image).unwrap(),
        )
        .unwrap_err();
        assert!(error.contains("contains no image"));

        // Invalid base64 in an image part is an error.
        let bad = json!({"candidates": [{"content": {"parts": [{"inlineData": {"mimeType": "image/png", "data": "***"}}]}}]});
        assert!(parse_gemini_image_response(
            "application/json",
            &serde_json::to_vec(&bad).unwrap()
        )
        .is_err());
    }

    #[test]
    fn gemini_sse_response_accumulates_chunks() {
        let png_base64 = base64::engine::general_purpose::STANDARD.encode(sample_png_bytes());
        let sse = format!(
            "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
            json!({"candidates": [{"content": {"parts": [{"text": "part1 "}]}}]}),
            json!({
                "candidates": [{"content": {"parts": [
                    {"text": "part2"},
                    {"inlineData": {"mimeType": "image/png", "data": png_base64}},
                ]}}],
                "usageMetadata": {"promptTokenCount": 5, "candidatesTokenCount": 7},
            })
        );
        let parsed = parse_gemini_image_response("text/event-stream; charset=utf-8", sse.as_bytes())
            .unwrap();
        assert_eq!(parsed.images.len(), 1);
        assert_eq!(parsed.text, "part1 part2");
        assert_eq!(parsed.input_tokens, 5);
        assert_eq!(parsed.output_tokens, 7);

        // SSE is also recognized by its data: prefix without a content type.
        let prefixed = format!("data: {}", json!({"candidates": [{"content": {"parts": [{"inlineData": {"mimeType": "image/png", "data": png_base64}}]}}]}));
        let parsed = parse_gemini_image_response("application/json", prefixed.as_bytes()).unwrap();
        assert_eq!(parsed.images.len(), 1);

        let error = parse_gemini_image_response("text/event-stream", b"data: \n\n").unwrap_err();
        assert!(error.contains("no data events"));
    }

    #[test]
    fn gemini_sse_response_supports_multiline_data_events() {
        let png_base64 = base64::engine::general_purpose::STANDARD.encode(sample_png_bytes());
        let chunk = serde_json::to_string_pretty(&json!({
            "candidates": [{
                "content": {
                    "parts": [
                        {"text": "multi "},
                        {"inlineData": {"mimeType": "image/png", "data": png_base64}},
                    ],
                },
            }],
            "usageMetadata": {"promptTokenCount": 2, "candidatesTokenCount": 3},
        }))
        .unwrap();
        // One standard SSE event whose JSON spans several `data:` lines,
        // with CRLF line endings.
        let data_lines = chunk
            .lines()
            .map(|line| format!("data: {line}"))
            .collect::<Vec<_>>()
            .join("\r\n");
        let sse = format!("{data_lines}\r\n\r\n");
        let parsed = parse_gemini_image_response("text/event-stream", sse.as_bytes()).unwrap();
        assert_eq!(parsed.images.len(), 1);
        assert_eq!(parsed.text, "multi");
        assert_eq!(parsed.input_tokens, 2);
        assert_eq!(parsed.output_tokens, 3);

        // Invalid JSON still fails instead of silently dropping events.
        let error = parse_gemini_image_response(
            "text/event-stream",
            b"data: {\"candidates\": [\n\ndata: [DONE]\n\n",
        )
        .unwrap_err();
        assert!(error.contains("not valid JSON"));
    }

    #[test]
    fn gemini_sse_response_accepts_consecutive_data_lines_without_blank_separator() {
        let png_base64 = base64::engine::general_purpose::STANDARD.encode(sample_png_bytes());
        let sse = format!(
            "data: {}\ndata: {}\ndata: [DONE]\n",
            json!({"candidates": [{"content": {"parts": [{"text": "first "}]}}]}),
            json!({
                "candidates": [{"content": {"parts": [
                    {"text": "second"},
                    {"inlineData": {"mimeType": "image/png", "data": png_base64}},
                ]}}],
                "usageMetadata": {"promptTokenCount": 4, "candidatesTokenCount": 5},
            })
        );
        let parsed =
            parse_gemini_image_response("text/event-stream", sse.as_bytes()).unwrap();
        assert_eq!(parsed.images.len(), 1);
        assert_eq!(parsed.text, "first second");
        assert_eq!(parsed.input_tokens, 4);
        assert_eq!(parsed.output_tokens, 5);
    }

    #[test]
    fn openai_images_response_combines_results() {
        let first = ParsedGeminiImageResult {
            images: vec![GeminiInlineImage {
                mime_type: "image/png".to_string(),
                data: "AAA".to_string(),
            }],
            text: "revised".to_string(),
            input_tokens: 10,
            output_tokens: 20,
        };
        let second = ParsedGeminiImageResult {
            images: vec![
                GeminiInlineImage {
                    mime_type: "image/png".to_string(),
                    data: "BBB".to_string(),
                },
                GeminiInlineImage {
                    mime_type: "image/jpeg".to_string(),
                    data: "CCC".to_string(),
                },
            ],
            text: String::new(),
            input_tokens: 3,
            output_tokens: 4,
        };
        let response = build_openai_images_response(&[first, second]);
        assert!(response["created"].as_i64().is_some());
        let data = response["data"].as_array().unwrap();
        assert_eq!(data.len(), 3);
        assert_eq!(data[0]["b64_json"], "AAA");
        assert_eq!(data[0]["revised_prompt"], "revised");
        assert_eq!(data[1]["b64_json"], "BBB");
        assert!(data[1].get("revised_prompt").is_none());
        assert_eq!(data[2]["b64_json"], "CCC");
        assert_eq!(
            response["usage"],
            json!({"input_tokens": 13, "output_tokens": 24, "total_tokens": 37})
        );
    }
}
