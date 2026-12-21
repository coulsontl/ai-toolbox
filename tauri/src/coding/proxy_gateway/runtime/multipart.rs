//! Byte-exact `multipart/form-data` parsing for non-chat gateway endpoints.
//!
//! Only small text fields (`model`, `prompt`, `stream`, ...) are read or
//! rewritten. Binary file parts are never decoded as UTF-8 and rewriting a
//! text field copies every other byte of the request body unchanged, including
//! the original boundary and part headers.

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct MultipartPart {
    pub(super) name: Option<String>,
    pub(super) filename: Option<String>,
    pub(super) content_type: Option<String>,
    pub(super) content_start: usize,
    pub(super) content_end: usize,
}

impl MultipartPart {
    pub(super) fn content<'a>(&self, body: &'a [u8]) -> &'a [u8] {
        &body[self.content_start..self.content_end]
    }
}

pub(super) fn is_multipart_form_data(content_type: &str) -> bool {
    normalized_media_type(content_type) == "multipart/form-data"
}

fn normalized_media_type(content_type: &str) -> String {
    content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
}

fn split_semicolon_segments(input: &str) -> Vec<&str> {
    let mut segments = Vec::new();
    let mut start = 0usize;
    let mut in_quotes = false;
    let mut escaped = false;
    for (index, character) in input.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match character {
            '\\' if in_quotes => escaped = true,
            '"' => in_quotes = !in_quotes,
            ';' if !in_quotes => {
                segments.push(&input[start..index]);
                start = index + 1;
            }
            _ => {}
        }
    }
    segments.push(&input[start..]);
    segments
}

fn unquote_parameter_value(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        let inner = &trimmed[1..trimmed.len() - 1];
        let mut unquoted = String::with_capacity(inner.len());
        let mut characters = inner.chars();
        while let Some(character) = characters.next() {
            if character == '\\' {
                if let Some(next) = characters.next() {
                    unquoted.push(next);
                }
            } else {
                unquoted.push(character);
            }
        }
        unquoted
    } else {
        trimmed.to_string()
    }
}

fn header_parameter<'a>(header_value: &'a str, parameter_name: &str) -> Option<String> {
    split_semicolon_segments(header_value)
        .into_iter()
        .skip(1)
        .find_map(|segment| {
            let (name, value) = segment.split_once('=')?;
            if name.trim().eq_ignore_ascii_case(parameter_name) {
                Some(unquote_parameter_value(value))
            } else {
                None
            }
        })
}

/// Extract the multipart boundary from a `Content-Type` header.
pub(super) fn extract_boundary(content_type: &str) -> Result<String, String> {
    if !is_multipart_form_data(content_type) {
        return Err("Content-Type must be multipart/form-data".to_string());
    }
    let boundary = header_parameter(content_type, "boundary")
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            "multipart Content-Type is missing a non-empty boundary parameter".to_string()
        })?;
    if boundary.bytes().any(|byte| byte == b'\r' || byte == b'\n' || byte == 0) {
        return Err("multipart boundary contains invalid control characters".to_string());
    }
    Ok(boundary)
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn delimiter_line_is_valid(after: &[u8]) -> bool {
    if after.starts_with(b"--") {
        return true;
    }
    let mut offset = 0usize;
    while offset < after.len() && matches!(after[offset], b' ' | b'\t') {
        offset += 1;
    }
    after
        .get(offset)
        .is_some_and(|byte| matches!(byte, b'\r' | b'\n'))
}

fn find_next_boundary(body: &[u8], delimiter: &[u8], from: usize) -> Option<usize> {
    let mut search_from = from;
    while search_from <= body.len() {
        let relative = find_subslice(&body[search_from..], delimiter)?;
        let index = search_from + relative;
        let preceded_by_newline = index == 0 || body[index - 1] == b'\n';
        let after = &body[index + delimiter.len()..];
        if preceded_by_newline && delimiter_line_is_valid(after) {
            return Some(index);
        }
        search_from = index + 1;
    }
    None
}

/// Find the end of a part's headers. Returns `(header_bytes_len, separator_len)`
/// where the header bytes are `bytes[..header_bytes_len]` and the separator
/// (blank line) is `bytes[header_bytes_len..header_bytes_len + separator_len]`.
fn find_header_terminator(bytes: &[u8]) -> Option<(usize, usize)> {
    let mut line_start = 0usize;
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] == b'\n' {
            let line_end = if index > line_start && bytes[index - 1] == b'\r' {
                index - 1
            } else {
                index
            };
            if line_end == line_start {
                return Some((line_start, index + 1 - line_start));
            }
            line_start = index + 1;
        }
        index += 1;
    }
    None
}

fn extract_part_name(header_text: &str) -> Option<String> {
    header_text.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        if name.trim().eq_ignore_ascii_case("content-disposition") {
            header_parameter(value, "name").filter(|name| !name.is_empty())
        } else {
            None
        }
    })
}

fn extract_part_filename(header_text: &str) -> Option<String> {
    header_text.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        if name.trim().eq_ignore_ascii_case("content-disposition") {
            header_parameter(value, "filename").filter(|filename| !filename.is_empty())
        } else {
            None
        }
    })
}

fn extract_part_content_type(header_text: &str) -> Option<String> {
    header_text.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        if name.trim().eq_ignore_ascii_case("content-type") {
            let value = value.trim();
            (!value.is_empty()).then(|| value.to_string())
        } else {
            None
        }
    })
}

fn skip_line_ending(body: &[u8], offset: usize) -> Option<usize> {
    if body[offset..].starts_with(b"\r\n") {
        Some(offset + 2)
    } else if body.get(offset) == Some(&b'\n') {
        Some(offset + 1)
    } else {
        None
    }
}

/// Parse a multipart body into part name and content byte ranges.
pub(super) fn parse_multipart_parts(
    content_type: &str,
    body: &[u8],
) -> Result<Vec<MultipartPart>, String> {
    let boundary = extract_boundary(content_type)?;
    if body.is_empty() {
        return Err("multipart request body is empty".to_string());
    }
    let mut delimiter = b"--".to_vec();
    delimiter.extend_from_slice(boundary.as_bytes());
    let first_boundary = find_next_boundary(body, &delimiter, 0)
        .ok_or_else(|| "multipart request body is missing the opening boundary".to_string())?;

    let mut offset = first_boundary + delimiter.len();
    if body[offset..].starts_with(b"--") {
        return Ok(Vec::new());
    }
    while offset < body.len() && matches!(body[offset], b' ' | b'\t') {
        offset += 1;
    }
    offset = skip_line_ending(body, offset)
        .ok_or_else(|| "multipart boundary is not followed by a line break".to_string())?;

    let mut parts = Vec::new();
    loop {
        if offset >= body.len() {
            return Err("multipart request body is missing the closing boundary".to_string());
        }
        let (header_bytes_len, separator_len) = find_header_terminator(&body[offset..])
            .ok_or_else(|| "multipart part is missing its header terminator".to_string())?;
        let header_bytes = &body[offset..offset + header_bytes_len];
        let header_text = std::str::from_utf8(header_bytes)
            .map_err(|_| "multipart part headers are not valid UTF-8".to_string())?;
        let name = extract_part_name(header_text);
        let filename = extract_part_filename(header_text);
        let content_type = extract_part_content_type(header_text);
        let content_start = offset + header_bytes_len + separator_len;

        let boundary_index = find_next_boundary(body, &delimiter, content_start)
            .ok_or_else(|| "multipart request body is missing the closing boundary".to_string())?;
        let content_end = if boundary_index > content_start {
            if boundary_index >= content_start + 2
                && &body[boundary_index - 2..boundary_index] == b"\r\n"
            {
                boundary_index - 2
            } else if body[boundary_index - 1] == b'\n' {
                boundary_index - 1
            } else {
                boundary_index
            }
        } else {
            content_start
        };
        let content_end = content_end.max(content_start);
        parts.push(MultipartPart {
            name,
            filename,
            content_type,
            content_start,
            content_end,
        });

        let delimiter_end = boundary_index + delimiter.len();
        let after_delimiter = &body[delimiter_end..];
        if after_delimiter.starts_with(b"--") {
            return Ok(parts);
        }
        let mut next_offset = delimiter_end;
        while next_offset < body.len() && matches!(body[next_offset], b' ' | b'\t') {
            next_offset += 1;
        }
        offset = skip_line_ending(body, next_offset)
            .ok_or_else(|| "invalid multipart boundary line terminator".to_string())?;
    }
}

pub(super) fn multipart_field_from_parts(
    parts: &[MultipartPart],
    body: &[u8],
    field_name: &str,
) -> Option<String> {
    parts
        .iter()
        .find(|part| part.name.as_deref() == Some(field_name))
        .and_then(|part| std::str::from_utf8(part.content(body)).ok())
        .map(str::to_string)
}

pub(super) fn multipart_has_non_empty_part(
    parts: &[MultipartPart],
    body: &[u8],
    field_names: &[&str],
) -> bool {
    parts.iter().any(|part| {
        part.name
            .as_deref()
            .is_some_and(|name| field_names.contains(&name))
            && !part.content(body).is_empty()
    })
}

/// Read a text field from a `multipart/form-data` request body.
#[allow(dead_code)]
pub(super) fn extract_multipart_field(
    content_type: &str,
    body: &[u8],
    field_name: &str,
) -> Option<String> {
    let parts = parse_multipart_parts(content_type, body).ok()?;
    multipart_field_from_parts(&parts, body, field_name)
}

/// Whether the body contains a non-empty part with one of `field_names`.
#[allow(dead_code)]
pub(super) fn multipart_has_part(
    content_type: &str,
    body: &[u8],
    field_names: &[&str],
) -> bool {
    let Ok(parts) = parse_multipart_parts(content_type, body) else {
        return false;
    };
    multipart_has_non_empty_part(&parts, body, field_names)
}

/// Replace one text field's content in place, copying every other byte of the
/// multipart body unchanged. Returns `None` when the body is invalid or the
/// field is missing.
pub(super) fn rewrite_multipart_text_field(
    content_type: &str,
    body: &[u8],
    field_name: &str,
    new_value: &str,
) -> Option<Vec<u8>> {
    let parts = parse_multipart_parts(content_type, body).ok()?;
    let part = parts
        .iter()
        .find(|part| part.name.as_deref() == Some(field_name))?;
    std::str::from_utf8(part.content(body)).ok()?;
    let value_bytes = new_value.as_bytes();
    let mut rewritten =
        Vec::with_capacity(body.len() + value_bytes.len());
    rewritten.extend_from_slice(&body[..part.content_start]);
    rewritten.extend_from_slice(value_bytes);
    rewritten.extend_from_slice(&body[part.content_end..]);
    Some(rewritten)
}
