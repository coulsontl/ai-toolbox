//! Per-logical-channel restoration shared by SSE and Responses WebSocket.
use super::payload::{self, ClosureOps};
use super::{PrivacyRequest, TOKEN_PREFIX};
use futures_util::{Stream, StreamExt};
use serde_json::Value;
use std::collections::{HashMap, HashSet, VecDeque};
use std::pin::Pin;

const MAX_BUFFER_BYTES: usize = 2 * 1024 * 1024;
/// A held tail only ever contains a partial placeholder or a partial escape.
const MAX_TAIL_BYTES: usize = 256;
type BodyStream = Pin<Box<dyn Stream<Item = Result<Vec<u8>, String>> + Send + 'static>>;

struct Fragment {
    channel: String,
    pointer: String,
    json: bool,
}

struct Tail {
    text: String,
    frame: u64,
    pointer: String,
    argument: Option<ArgumentStream>,
}

struct Frame {
    sequence: u64,
    raw: Vec<u8>,
    value: Option<Value>,
    original: Option<Value>,
    sse: bool,
    data_span: Option<(usize, usize)>,
}

impl Frame {
    fn render(self) -> Result<Vec<u8>, String> {
        if self.value == self.original {
            return Ok(self.raw);
        }
        let value = self.value.ok_or("privacy_event_invalid")?;
        if !self.sse {
            return Ok(value.to_string().into_bytes());
        }
        if let Some((start, end)) = self.data_span {
            let mut output = self.raw[..start].to_vec();
            output.extend_from_slice(value.to_string().as_bytes());
            output.extend_from_slice(&self.raw[end..]);
            return Ok(output);
        }
        let raw = std::str::from_utf8(&self.raw).map_err(|_| "privacy_event_invalid")?;
        let mut output = String::new();
        let mut wrote_data = false;
        for line in raw.split_inclusive('\n') {
            if line.starts_with("data:") {
                if !wrote_data {
                    output.push_str("data: ");
                    output.push_str(&value.to_string());
                    output.push_str(if line.ends_with("\r\n") {
                        "\r\n"
                    } else if line.ends_with('\n') {
                        "\n"
                    } else {
                        ""
                    });
                    wrote_data = true;
                }
            } else {
                output.push_str(line);
            }
        }
        Ok(output.into_bytes())
    }
}

/// Incremental restorer for a tool-arguments JSON string. It emits complete
/// prefixes immediately and holds only a few bytes that may still be an
/// unfinished placeholder or escape, so a 100 KiB file write never blocks.
struct ArgumentStream {
    in_string: bool,
    /// True when the current string is an object key.
    string_is_key: bool,
    /// Tracks whether the decoded value is itself a JSON object/array, so a
    /// restored original needs one extra escaping layer. Plain text that merely
    /// starts with `{`/`[` (TOML, shell tests, Rust blocks) stays single-layer.
    inner_json: InnerJson,
    /// A `\uD83C` half of a UTF-16 surrogate pair waits for its low half.
    pending_high_surrogate: Option<u16>,
    escaped: bool,
    unicode_remaining: u8,
    unicode_hex: String,
    decoded_tail: String,
    raw_key: String,
    containers: Vec<bool>,
    expecting_key: bool,
}

impl Default for ArgumentStream {
    fn default() -> Self {
        Self {
            in_string: false,
            string_is_key: false,
            inner_json: InnerJson::default(),
            pending_high_surrogate: None,
            escaped: false,
            unicode_remaining: 0,
            unicode_hex: String::new(),
            decoded_tail: String::new(),
            raw_key: String::new(),
            containers: Vec::new(),
            expecting_key: false,
        }
    }
}

impl ArgumentStream {
    fn in_object(&self) -> bool {
        self.containers.last().copied().unwrap_or(false)
    }

    fn push(&mut self, text: &str, request: &PrivacyRequest) -> Result<String, String> {
        let mut output = String::new();
        for character in text.chars() {
            if !self.in_string {
                match character {
                    '"' => {
                        self.in_string = true;
                        self.string_is_key = self.in_object() && self.expecting_key;
                        self.inner_json = InnerJson::default();
                        self.pending_high_surrogate = None;
                        self.decoded_tail.clear();
                        self.raw_key.clear();
                        if self.string_is_key {
                            self.raw_key.push('"');
                        } else {
                            output.push('"');
                        }
                    }
                    '{' => {
                        self.containers.push(true);
                        self.expecting_key = true;
                        output.push(character);
                    }
                    '[' => {
                        self.containers.push(false);
                        output.push(character);
                    }
                    '}' | ']' => {
                        self.containers.pop();
                        output.push(character);
                    }
                    ',' => {
                        if self.in_object() {
                            self.expecting_key = true;
                        }
                        output.push(character);
                    }
                    ':' => {
                        self.expecting_key = false;
                        output.push(character);
                    }
                    _ => output.push(character),
                }
                continue;
            }
            if self.string_is_key {
                self.raw_key.push(character);
                if character == '"' && !self.escaped {
                    self.in_string = false;
                    self.escaped = false;
                    let literal = std::mem::take(&mut self.raw_key);
                    let decoded: String = serde_json::from_str(&literal)
                        .map_err(|_| "privacy_tool_arguments_invalid: invalid JSON key")?;
                    let restored = request.restore_text(&decoded, false)?.0;
                    if restored == decoded {
                        // Preserve the exact original escape spelling when the
                        // key did not contain a placeholder.
                        output.push_str(&literal);
                    } else {
                        output.push_str(
                            &serde_json::to_string(&restored)
                                .map_err(|_| "privacy_tool_arguments_invalid: invalid JSON key")?,
                        );
                    }
                } else if character == '\\' && !self.escaped {
                    self.escaped = true;
                } else {
                    self.escaped = false;
                }
                continue;
            }
            if self.unicode_remaining > 0 {
                self.unicode_hex.push(character);
                self.unicode_remaining -= 1;
                if self.unicode_remaining == 0 {
                    let code = u32::from_str_radix(&self.unicode_hex, 16)
                        .map_err(|_| "privacy_tool_arguments_invalid: invalid unicode escape")?;
                    self.unicode_hex.clear();
                    if let Some(high) = self.pending_high_surrogate.take() {
                        if !(0xDC00..=0xDFFF).contains(&code) {
                            return Err(
                                "privacy_tool_arguments_invalid: invalid unicode surrogate pair"
                                    .into(),
                            );
                        }
                        let combined =
                            0x10000 + ((u32::from(high) - 0xD800) << 10) + (code - 0xDC00);
                        let decoded = char::from_u32(combined).ok_or(
                            "privacy_tool_arguments_invalid: invalid unicode surrogate pair",
                        )?;
                        self.push_decoded(decoded);
                        self.flush_safe(request, &mut output)?;
                    } else if (0xD800..=0xDBFF).contains(&code) {
                        // High half: wait for the following `\u` low half.
                        self.pending_high_surrogate = Some(code as u16);
                    } else if (0xDC00..=0xDFFF).contains(&code) {
                        return Err(
                            "privacy_tool_arguments_invalid: unpaired unicode surrogate".into()
                        );
                    } else {
                        let decoded = char::from_u32(code)
                            .ok_or("privacy_tool_arguments_invalid: invalid unicode escape")?;
                        self.push_decoded(decoded);
                        self.flush_safe(request, &mut output)?;
                    }
                }
                continue;
            }
            if self.escaped {
                self.escaped = false;
                if self.pending_high_surrogate.is_some() && character != 'u' {
                    return Err(
                        "privacy_tool_arguments_invalid: invalid unicode surrogate pair".into(),
                    );
                }
                match character {
                    'u' => {
                        self.unicode_remaining = 4;
                        self.unicode_hex.clear();
                    }
                    'n' => self.push_decoded('\n'),
                    'r' => self.push_decoded('\r'),
                    't' => self.push_decoded('\t'),
                    'b' => self.push_decoded('\u{0008}'),
                    'f' => self.push_decoded('\u{000c}'),
                    '"' => self.push_decoded('"'),
                    '\\' => self.push_decoded('\\'),
                    '/' => self.push_decoded('/'),
                    _ => {
                        return Err("privacy_tool_arguments_invalid: invalid escape sequence".into())
                    }
                }
                if self.unicode_remaining == 0 {
                    self.flush_safe(request, &mut output)?;
                }
                continue;
            }
            if self.pending_high_surrogate.is_some() && character != '\\' {
                return Err(
                    "privacy_tool_arguments_invalid: incomplete unicode surrogate pair".into(),
                );
            }
            match character {
                '\\' => self.escaped = true,
                '"' => {
                    self.in_string = false;
                    self.flush_all(request, &mut output)?;
                    output.push('"');
                }
                _ => {
                    self.push_decoded(character);
                    self.flush_safe(request, &mut output)?;
                }
            }
        }
        Ok(output)
    }

    /// Records decoded text and feeds the inner JSON prefix validator. A token
    /// restored in a real inner JSON string needs one extra escaping layer.
    fn push_decoded(&mut self, character: char) {
        self.inner_json.push(character);
        self.decoded_tail.push(character);
    }

    fn flush_safe(&mut self, request: &PrivacyRequest, output: &mut String) -> Result<(), String> {
        let split = complete_prefix_len(&self.decoded_tail);
        if split == 0 {
            return Ok(());
        }
        let restored = request
            .restore_text(&self.decoded_tail[..split], self.inner_json.nested())?
            .0;
        push_escaped(output, &restored);
        self.decoded_tail.drain(..split);
        if self.decoded_tail.len() > MAX_TAIL_BYTES {
            return Err("privacy_stream_buffer_limit".into());
        }
        Ok(())
    }

    fn flush_all(&mut self, request: &PrivacyRequest, output: &mut String) -> Result<(), String> {
        if self.decoded_tail.is_empty() {
            return Ok(());
        }
        let restored = request
            .restore_text(&self.decoded_tail, self.inner_json.nested())?
            .0;
        push_escaped(output, &restored);
        self.decoded_tail.clear();
        Ok(())
    }

    fn finish(&mut self, request: &PrivacyRequest) -> Result<String, String> {
        if self.in_string
            || self.escaped
            || self.unicode_remaining > 0
            || self.pending_high_surrogate.is_some()
        {
            return Err("privacy_tool_arguments_invalid: incomplete JSON string".into());
        }
        let mut output = String::new();
        self.flush_all(request, &mut output)?;
        Ok(output)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum InnerKind {
    Object,
    Array,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum InnerNumber {
    Minus,
    Zero,
    Integer,
    Dot,
    Fraction,
    Exponent,
    ExponentSign,
    ExponentDigits,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum InnerExpect {
    Value { allow_close: bool },
    Key { allow_close: bool },
    Colon,
    CommaOrEnd,
    Number(InnerNumber),
    Literal(&'static [u8], usize),
}

/// Validates a decoded string as a *prefix* of a JSON object/array. It only
/// decides whether restoring a placeholder here needs an extra string-escape
/// layer; it never rewrites anything. Plain text such as `[dependencies]`,
/// `[ -f x ]` or `{ let x = 1; }` becomes invalid before any placeholder can be
/// mistaken for an inner JSON value.
struct InnerJson {
    valid: bool,
    started: bool,
    complete: bool,
    stack: Vec<InnerKind>,
    expect: InnerExpect,
    in_string: bool,
    string_is_key: bool,
    string_escaped: bool,
    unicode_remaining: u8,
}

impl Default for InnerJson {
    fn default() -> Self {
        Self {
            valid: true,
            started: false,
            complete: false,
            stack: Vec::new(),
            expect: InnerExpect::default(),
            in_string: false,
            string_is_key: false,
            string_escaped: false,
            unicode_remaining: 0,
        }
    }
}

impl Default for InnerExpect {
    fn default() -> Self {
        Self::Value { allow_close: false }
    }
}

impl InnerJson {
    fn nested(&self) -> bool {
        self.valid && self.started
    }

    fn push(&mut self, character: char) {
        if !self.valid {
            return;
        }
        if self.complete {
            if !character.is_whitespace() {
                self.valid = false;
            }
            return;
        }
        if self.in_string {
            if self.unicode_remaining > 0 {
                self.unicode_remaining -= 1;
                return;
            }
            if self.string_escaped {
                self.string_escaped = false;
                if character == 'u' {
                    self.unicode_remaining = 4;
                }
                return;
            }
            match character {
                '\\' => self.string_escaped = true,
                '"' => {
                    self.in_string = false;
                    self.expect = if self.string_is_key {
                        InnerExpect::Colon
                    } else {
                        InnerExpect::CommaOrEnd
                    };
                }
                _ => {}
            }
            return;
        }
        match self.expect {
            InnerExpect::Value { allow_close } => {
                if character.is_whitespace() {
                    return;
                }
                if character == ']'
                    && allow_close
                    && matches!(self.stack.last(), Some(InnerKind::Array))
                {
                    self.close_container();
                    return;
                }
                self.begin_value(character);
            }
            InnerExpect::Key { allow_close } => {
                if character.is_whitespace() {
                    return;
                }
                if character == '}'
                    && allow_close
                    && matches!(self.stack.last(), Some(InnerKind::Object))
                {
                    self.close_container();
                    return;
                }
                if character == '"' {
                    self.start_string(true);
                } else {
                    self.valid = false;
                }
            }
            InnerExpect::Colon => {
                if character.is_whitespace() {
                    return;
                }
                if character == ':' {
                    self.expect = InnerExpect::Value { allow_close: false };
                } else {
                    self.valid = false;
                }
            }
            InnerExpect::CommaOrEnd => {
                if character.is_whitespace() {
                    return;
                }
                match character {
                    ',' => {
                        self.expect = match self.stack.last() {
                            Some(InnerKind::Object) => InnerExpect::Key { allow_close: false },
                            Some(InnerKind::Array) => InnerExpect::Value { allow_close: false },
                            None => {
                                self.valid = false;
                                return;
                            }
                        };
                    }
                    '}' if matches!(self.stack.last(), Some(InnerKind::Object)) => {
                        self.close_container()
                    }
                    ']' if matches!(self.stack.last(), Some(InnerKind::Array)) => {
                        self.close_container()
                    }
                    _ => self.valid = false,
                }
            }
            InnerExpect::Number(number) => match next_number(number, character) {
                NumberStep::Continue(next) => self.expect = InnerExpect::Number(next),
                NumberStep::Finish => {
                    self.expect = InnerExpect::CommaOrEnd;
                    self.push(character);
                }
                NumberStep::Invalid => self.valid = false,
            },
            InnerExpect::Literal(rest, index) => {
                if character.is_ascii() && rest.get(index) == Some(&(character as u8)) {
                    if index + 1 == rest.len() {
                        self.expect = InnerExpect::CommaOrEnd;
                    } else {
                        self.expect = InnerExpect::Literal(rest, index + 1);
                    }
                } else {
                    self.valid = false;
                }
            }
        }
    }

    fn begin_value(&mut self, character: char) {
        if !self.started {
            match character {
                '{' => {
                    self.started = true;
                    self.stack.push(InnerKind::Object);
                    self.expect = InnerExpect::Key { allow_close: true };
                }
                '[' => {
                    self.started = true;
                    self.stack.push(InnerKind::Array);
                    self.expect = InnerExpect::Value { allow_close: true };
                }
                _ => self.valid = false,
            }
            return;
        }
        match character {
            '{' => {
                self.stack.push(InnerKind::Object);
                self.expect = InnerExpect::Key { allow_close: true };
            }
            '[' => {
                self.stack.push(InnerKind::Array);
                self.expect = InnerExpect::Value { allow_close: true };
            }
            '"' => self.start_string(false),
            't' => self.expect = InnerExpect::Literal(b"true", 1),
            'f' => self.expect = InnerExpect::Literal(b"false", 1),
            'n' => self.expect = InnerExpect::Literal(b"null", 1),
            '-' => self.expect = InnerExpect::Number(InnerNumber::Minus),
            '0' => self.expect = InnerExpect::Number(InnerNumber::Zero),
            '1'..='9' => self.expect = InnerExpect::Number(InnerNumber::Integer),
            _ => self.valid = false,
        }
    }

    fn start_string(&mut self, is_key: bool) {
        self.in_string = true;
        self.string_is_key = is_key;
        self.string_escaped = false;
        self.unicode_remaining = 0;
    }

    fn close_container(&mut self) {
        self.stack.pop();
        self.expect = InnerExpect::CommaOrEnd;
        if self.stack.is_empty() {
            self.complete = true;
        }
    }
}

enum NumberStep {
    Continue(InnerNumber),
    Finish,
    Invalid,
}

fn next_number(state: InnerNumber, character: char) -> NumberStep {
    let digit = character.is_ascii_digit();
    match state {
        InnerNumber::Minus => match character {
            '0' => NumberStep::Continue(InnerNumber::Zero),
            '1'..='9' => NumberStep::Continue(InnerNumber::Integer),
            _ => NumberStep::Invalid,
        },
        InnerNumber::Zero => match character {
            '.' => NumberStep::Continue(InnerNumber::Dot),
            'e' | 'E' => NumberStep::Continue(InnerNumber::Exponent),
            _ if digit => NumberStep::Invalid,
            _ if json_delimiter(character) => NumberStep::Finish,
            _ => NumberStep::Invalid,
        },
        InnerNumber::Integer => match character {
            '0'..='9' => NumberStep::Continue(InnerNumber::Integer),
            '.' => NumberStep::Continue(InnerNumber::Dot),
            'e' | 'E' => NumberStep::Continue(InnerNumber::Exponent),
            _ if json_delimiter(character) => NumberStep::Finish,
            _ => NumberStep::Invalid,
        },
        InnerNumber::Dot => {
            if digit {
                NumberStep::Continue(InnerNumber::Fraction)
            } else {
                NumberStep::Invalid
            }
        }
        InnerNumber::Fraction => match character {
            '0'..='9' => NumberStep::Continue(InnerNumber::Fraction),
            'e' | 'E' => NumberStep::Continue(InnerNumber::Exponent),
            _ if json_delimiter(character) => NumberStep::Finish,
            _ => NumberStep::Invalid,
        },
        InnerNumber::Exponent => match character {
            '+' | '-' => NumberStep::Continue(InnerNumber::ExponentSign),
            '0'..='9' => NumberStep::Continue(InnerNumber::ExponentDigits),
            _ => NumberStep::Invalid,
        },
        InnerNumber::ExponentSign => {
            if digit {
                NumberStep::Continue(InnerNumber::ExponentDigits)
            } else {
                NumberStep::Invalid
            }
        }
        InnerNumber::ExponentDigits => match character {
            '0'..='9' => NumberStep::Continue(InnerNumber::ExponentDigits),
            _ if json_delimiter(character) => NumberStep::Finish,
            _ => NumberStep::Invalid,
        },
    }
}

fn json_delimiter(character: char) -> bool {
    character.is_whitespace() || matches!(character, ',' | ']' | '}')
}

fn push_escaped(output: &mut String, text: &str) {
    match serde_json::to_string(text) {
        Ok(encoded) => output.push_str(&encoded[1..encoded.len() - 1]),
        Err(_) => output.push_str(text),
    }
}

pub(crate) struct EventRestorer {
    request: PrivacyRequest,
    tails: HashMap<String, Tail>,
    frames: VecDeque<Frame>,
    bytes: usize,
    sequence: u64,
    argument_channels: HashSet<String>,
}

impl EventRestorer {
    pub(crate) fn new(request: PrivacyRequest) -> Self {
        Self {
            request,
            tails: HashMap::new(),
            frames: VecDeque::new(),
            bytes: 0,
            sequence: 0,
            argument_channels: HashSet::new(),
        }
    }

    pub(crate) fn push_json(&mut self, raw: &[u8]) -> Result<Vec<Vec<u8>>, String> {
        self.push(raw.to_vec(), false)
    }

    fn push(&mut self, raw: Vec<u8>, sse: bool) -> Result<Vec<Vec<u8>>, String> {
        let result = self.push_inner(raw, sse);
        if result.is_err() {
            self.request.fail();
        }
        result
    }

    fn push_inner(&mut self, raw: Vec<u8>, sse: bool) -> Result<Vec<Vec<u8>>, String> {
        // Once a frame failed to restore, no later frame may be emitted: the
        // caller has already been told the turn is broken. Usage is still
        // observed below so a failed turn keeps the upstream token counts.
        let already_failed = self.request.detail().failed;
        self.bytes = self.bytes.saturating_add(raw.len());
        if self.bytes > MAX_BUFFER_BYTES {
            return Err("privacy_stream_buffer_limit".into());
        }
        let text = std::str::from_utf8(&raw).map_err(|_| "privacy_event_invalid_utf8")?;
        let mut data = if sse {
            text.lines()
                .filter_map(|line| {
                    line.strip_prefix("data:")
                        .map(|data| data.strip_prefix(' ').unwrap_or(data))
                })
                .collect::<Vec<_>>()
                .join("\n")
        } else {
            text.to_string()
        };
        let mut data_span = None;
        if sse
            && !data.trim().eq("[DONE]")
            && (data.is_empty() || serde_json::from_str::<Value>(&data).is_err())
        {
            if let Some((start, end)) = first_data_span(&raw) {
                if text[end..].trim().is_empty() {
                    data = text[start..end].to_string();
                    data_span = Some((start, end));
                }
            }
        }
        let done = data.trim() == "[DONE]";
        let mut value = if data.is_empty() || done {
            None
        } else {
            Some(serde_json::from_str::<Value>(&data).map_err(|_| "privacy_event_invalid_json")?)
        };
        let original = value.clone();
        if value.is_some() {
            self.request.observe_usage(data.as_bytes());
        }
        if already_failed {
            return Err("privacy_restore_failed: request already failed".into());
        }
        let terminal = done
            || value.as_ref().is_some_and(|value| {
                matches!(
                    value.get("type").and_then(Value::as_str),
                    Some(
                        "message_stop"
                            | "response.completed"
                            | "response.failed"
                            | "response.incomplete"
                            | "response.cancelled"
                            | "response.canceled"
                            | "error"
                    )
                ) || value.get("error").is_some_and(|error| match error {
                    Value::Null => false,
                    Value::String(message) => !message.trim().is_empty(),
                    Value::Object(fields) => !fields.is_empty(),
                    Value::Array(items) => !items.is_empty(),
                    _ => true,
                })
            });
        self.sequence += 1;
        if let Some(value) = &mut value {
            self.request.remember_response(value);
            let mut fragments = fragments(value);
            for fragment in &mut fragments {
                if fragment.channel.starts_with("gemini:") {
                    if let Some(prefix) = fragment.channel.strip_suffix(":text") {
                        let thinking_channel = format!("{prefix}:thinking");
                        // A missing thought flag cannot turn an unfinished token
                        // into public text midway through its fragments.
                        if self.tails.contains_key(&thinking_channel) {
                            fragment.channel = thinking_channel;
                        }
                    }
                }
            }
            let strings = fragments
                .iter()
                .map(|fragment| {
                    let field = value
                        .pointer_mut(&fragment.pointer)
                        .expect("discovered fragment");
                    std::mem::replace(field, Value::Null)
                        .as_str()
                        .unwrap_or_default()
                        .to_string()
                })
                .collect::<Vec<_>>();
            self.request.transform_value(value, true)?;
            for (fragment, string) in fragments.into_iter().zip(strings) {
                let emitted = if fragment.json {
                    if self.argument_channels.len() >= 1024
                        && !self.argument_channels.contains(&fragment.channel)
                    {
                        return Err("privacy_stream_channel_limit".into());
                    }
                    self.argument_channels.insert(fragment.channel.clone());
                    let mut argument = self
                        .tails
                        .remove(&fragment.channel)
                        .and_then(|tail| tail.argument)
                        .unwrap_or_default();
                    let emitted = argument.push(&string, &self.request)?;
                    self.tails.insert(
                        fragment.channel,
                        Tail {
                            text: String::new(),
                            frame: self.sequence,
                            pointer: fragment.pointer.clone(),
                            argument: Some(argument),
                        },
                    );
                    emitted
                } else {
                    let mut combined = if let Some(tail) = self.tails.remove(&fragment.channel) {
                        tail.text + &string
                    } else {
                        string
                    };
                    let split = complete_prefix_len(&combined);
                    let restored = self.request.restore_text(&combined[..split], false)?.0;
                    if split < combined.len() {
                        combined.drain(..split);
                        // The held suffix now belongs to this fragment. Keeping
                        // the previous pointer would make flush_tails look for
                        // an old pointer in the new frame (Anthropic start→delta).
                        self.tails.insert(
                            fragment.channel,
                            Tail {
                                text: combined,
                                frame: self.sequence,
                                pointer: fragment.pointer.clone(),
                                argument: None,
                            },
                        );
                    }
                    restored
                };
                *value
                    .pointer_mut(&fragment.pointer)
                    .expect("fragment retained") = Value::String(emitted);
            }
        }
        self.frames.push_back(Frame {
            sequence: self.sequence,
            raw,
            value,
            original,
            sse,
            data_span,
        });
        if terminal {
            self.flush_tails(None)?;
        } else if let Some(value) = self
            .frames
            .back()
            .and_then(|frame| frame.value.as_ref())
            .cloned()
        {
            for (array, finish, prefix) in [
                ("choices", "finish_reason", "chat"),
                ("candidates", "finishReason", "gemini"),
            ] {
                for (position, item) in value
                    .get(array)
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .enumerate()
                {
                    if item
                        .get(finish)
                        .and_then(Value::as_str)
                        .is_some_and(|reason| !reason.is_empty())
                    {
                        let index = item
                            .get("index")
                            .and_then(Value::as_u64)
                            .unwrap_or(position as u64);
                        self.flush_tails(Some(&format!("{prefix}:{index}:")))?;
                    }
                }
            }
            match value.get("type").and_then(Value::as_str) {
                Some("content_block_stop") => {
                    self.flush_tails(Some(&format!(
                        "anthropic:{}:",
                        value
                            .get("index")
                            .and_then(Value::as_u64)
                            .unwrap_or_default()
                    )))?;
                }
                // Every Responses `*.done` event flushes the matching logical
                // channel, even when no finish reason or response.completed
                // follows. The item-level event closes all response channels.
                Some(event) if event.starts_with("response.") && event.ends_with(".done") => {
                    if let Some(prefix) = event.strip_suffix(".done") {
                        if prefix == "response.output_item" {
                            self.flush_tails(Some("responses:"))?;
                        } else {
                            self.flush_tails(Some(&format!("responses:{prefix}.delta:")))?;
                        }
                    }
                }
                _ => {}
            }
        }
        self.drain_ready()
    }

    fn flush_tails(&mut self, channel_prefix: Option<&str>) -> Result<(), String> {
        let channels = self
            .tails
            .keys()
            .filter(|channel| channel_prefix.is_none_or(|prefix| channel.starts_with(prefix)))
            .cloned()
            .collect::<Vec<_>>();
        for channel in channels {
            let Some(tail) = self.tails.remove(&channel) else {
                continue;
            };
            let remainder = if let Some(mut argument) = tail.argument {
                argument.finish(&self.request)?
            } else {
                self.request.restore_text(&tail.text, false)?.0
            };
            let field = self
                .frames
                .iter_mut()
                .find(|frame| frame.sequence == tail.frame)
                .and_then(|frame| frame.value.as_mut())
                .and_then(|value| value.pointer_mut(&tail.pointer))
                .ok_or("privacy_event_channel_missing")?;
            let string = field
                .as_str()
                .ok_or("privacy_event_channel_invalid")?
                .to_string()
                + &remainder;
            *field = Value::String(string);
        }
        Ok(())
    }

    fn drain_ready(&mut self) -> Result<Vec<Vec<u8>>, String> {
        let first_blocked = self
            .frames
            .iter()
            .filter(|frame| self.tails.values().any(|tail| tail.frame == frame.sequence))
            .map(|frame| frame.sequence)
            .min();
        let mut ready = Vec::new();
        while let Some(frame) = self.frames.front() {
            if Some(frame.sequence) == first_blocked {
                break;
            }
            let frame = self.frames.pop_front().expect("front checked");
            ready.push(frame.render()?);
        }
        self.bytes = self.frames.iter().map(|frame| frame.raw.len()).sum();
        Ok(ready)
    }

    pub(crate) fn finish(&mut self) -> Result<Vec<Vec<u8>>, String> {
        let result = self.flush_tails(None).and_then(|()| self.drain_ready());
        if result.is_err() {
            self.request.fail();
        }
        result
    }
}

/// Find only an unfinished legal token/prefix; ordinary literals and completed
/// tokens are not held.
fn complete_prefix_len(text: &str) -> usize {
    let mut offset = 0;
    while let Some(start) = super::next_placeholder_start(text, offset) {
        match super::parse_placeholder(text, start) {
            super::PlaceholderParse::Valid { end, .. } => offset = end,
            super::PlaceholderParse::Incomplete => return start,
            super::PlaceholderParse::NotPlaceholder { consumed } => {
                offset = start + consumed.max(1)
            }
        }
    }
    let remainder = &text[offset..];
    for count in (1..TOKEN_PREFIX.len()).rev() {
        if remainder.ends_with(&TOKEN_PREFIX[..count]) {
            return text.len() - count;
        }
    }
    const ESCAPED: &str = "\\_\\_AITB\\_PRIV\\_";
    for count in (1..ESCAPED.len()).rev() {
        if remainder.ends_with(&ESCAPED[..count]) {
            return text.len() - count;
        }
    }
    text.len()
}

fn fragments(value: &Value) -> Vec<Fragment> {
    let mut result = Vec::new();
    let mut add = |channel: String, pointer: String, json: bool| {
        if value.pointer(&pointer).is_some_and(Value::is_string) {
            result.push(Fragment {
                channel,
                pointer,
                json,
            });
        }
    };
    if let Some(choices) = value.get("choices").and_then(Value::as_array) {
        for (position, choice) in choices.iter().enumerate() {
            let index = choice
                .get("index")
                .and_then(Value::as_u64)
                .unwrap_or(position as u64);
            for field in ["content", "reasoning_content", "reasoning"] {
                add(
                    format!("chat:{index}:{field}"),
                    format!("/choices/{position}/delta/{field}"),
                    false,
                );
            }
            add(
                format!("chat:{index}:completion"),
                format!("/choices/{position}/text"),
                false,
            );
            if let Some(calls) = choice
                .pointer("/delta/tool_calls")
                .and_then(Value::as_array)
            {
                for (call_position, call) in calls.iter().enumerate() {
                    let call_index = call
                        .get("index")
                        .and_then(Value::as_u64)
                        .unwrap_or(call_position as u64);
                    add(format!("chat:{index}:tool:{call_index}"), format!("/choices/{position}/delta/tool_calls/{call_position}/function/arguments"), true);
                }
            }
            add(
                format!("chat:{index}:function"),
                format!("/choices/{position}/delta/function_call/arguments"),
                true,
            );
        }
    }
    let event = value
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if event == "content_block_start" {
        let index = value
            .get("index")
            .and_then(Value::as_u64)
            .unwrap_or_default();
        for field in ["text", "thinking"] {
            add(
                format!("anthropic:{index}:{field}"),
                format!("/content_block/{field}"),
                false,
            );
        }
    }
    if event == "content_block_delta" {
        let index = value
            .get("index")
            .and_then(Value::as_u64)
            .unwrap_or_default();
        for (field, json) in [("text", false), ("thinking", false), ("partial_json", true)] {
            add(
                format!("anthropic:{index}:{field}"),
                format!("/delta/{field}"),
                json,
            );
        }
    }
    if event.starts_with("response.")
        && event.ends_with(".delta")
        && value.get("delta").is_some_and(Value::is_string)
    {
        let item = value
            .get("item_id")
            .cloned()
            .unwrap_or_else(|| value.get("output_index").cloned().unwrap_or(Value::Null));
        let content = value
            .get("content_index")
            .or_else(|| value.get("summary_index"))
            .cloned()
            .unwrap_or(Value::Null);
        add(
            format!("responses:{event}:{item}:{content}"),
            "/delta".into(),
            event.contains("function_call_arguments"),
        );
    }
    if let Some(candidates) = value.get("candidates").and_then(Value::as_array) {
        for (position, candidate) in candidates.iter().enumerate() {
            let index = candidate
                .get("index")
                .and_then(Value::as_u64)
                .unwrap_or(position as u64);
            if let Some(parts) = candidate
                .pointer("/content/parts")
                .and_then(Value::as_array)
            {
                for (part, value) in parts.iter().enumerate() {
                    add(
                        gemini_part_channel(index, part, value),
                        format!("/candidates/{position}/content/parts/{part}/text"),
                        false,
                    );
                }
            }
        }
    }
    result
}

fn gemini_part_channel(candidate: u64, position: usize, part: &Value) -> String {
    let kind = if part.get("functionCall").is_some() {
        "function"
    } else if part.get("thought").and_then(Value::as_bool) == Some(true) {
        "thinking"
    } else {
        "text"
    };
    format!("gemini:{candidate}:{position}:{kind}")
}

fn frame_len(buffer: &[u8]) -> Option<usize> {
    (0..buffer.len()).find_map(|index| {
        if buffer[index..].starts_with(b"\n\n") {
            Some(index + 2)
        } else if buffer[index..].starts_with(b"\r\n\r\n") {
            Some(index + 4)
        } else {
            None
        }
    })
}

fn first_data_span(buffer: &[u8]) -> Option<(usize, usize)> {
    let start = buffer
        .windows(5)
        .enumerate()
        .find(|(index, field)| {
            *field == b"data:" && (*index == 0 || buffer[*index - 1].is_ascii_whitespace())
        })?
        .0
        + 5;
    let start = start + usize::from(buffer.get(start) == Some(&b' '));
    if buffer[start..].starts_with(b"[DONE]") {
        return Some((start, start + 6));
    }
    let mut values = serde_json::Deserializer::from_slice(&buffer[start..]).into_iter::<Value>();
    values.next()?.ok()?;
    Some((start, start + values.byte_offset()))
}

fn flattened_frame_len(buffer: &[u8]) -> Option<usize> {
    let (start, end) = first_data_span(buffer)?;
    let prefix = &buffer[..start];
    let inline_event =
        prefix.windows(6).any(|field| field == b"event:") && !prefix.contains(&b'\n');
    let remainder = buffer[end..]
        .iter()
        .position(|byte| !byte.is_ascii_whitespace())
        .map(|offset| &buffer[end + offset..])
        .unwrap_or_default();
    if inline_event
        || remainder.starts_with(b"data:")
        || remainder.starts_with(b"event:")
        || &buffer[start..end] == b"[DONE]"
    {
        Some(end)
    } else {
        None
    }
}

/// A log copy may consolidate fragments, but must never split matching across tool lanes.
/// Invalid/truncated streams are omitted by the caller instead of preserving raw text.
pub(super) fn redact_log(
    body: &[u8],
    redact: &mut dyn FnMut(&str, bool) -> Result<String, String>,
) -> Result<String, String> {
    let text = std::str::from_utf8(body).map_err(|_| "privacy_log_invalid")?;
    let sse = text.lines().any(|line| line.starts_with("data:"));
    let mut values = Vec::new();
    if sse {
        let mut remaining = body;
        while !remaining.is_empty() {
            let size = frame_len(remaining).ok_or("privacy_log_incomplete")?;
            let frame =
                std::str::from_utf8(&remaining[..size]).map_err(|_| "privacy_log_invalid")?;
            let data = frame
                .lines()
                .filter_map(|line| line.strip_prefix("data:"))
                .collect::<Vec<_>>()
                .join("\n");
            if !data.trim().is_empty() && data.trim() != "[DONE]" {
                values
                    .push(serde_json::from_str::<Value>(&data).map_err(|_| "privacy_log_invalid")?);
            }
            remaining = &remaining[size..];
        }
    } else {
        for line in text.lines().filter(|line| !line.trim().is_empty()) {
            values.push(serde_json::from_str::<Value>(line).map_err(|_| "privacy_log_invalid")?);
        }
    }
    let mut channels: HashMap<String, (usize, String, String, bool)> = HashMap::new();
    for (index, value) in values.iter_mut().enumerate() {
        for fragment in fragments(value) {
            let field = value
                .pointer_mut(&fragment.pointer)
                .ok_or("privacy_log_invalid")?;
            let string = field.as_str().unwrap_or_default();
            channels
                .entry(fragment.channel)
                .or_insert_with(|| (index, fragment.pointer, String::new(), fragment.json))
                .2
                .push_str(string);
            *field = Value::String(String::new());
        }
    }
    for (_, (index, pointer, text, json)) in channels {
        let replacement = if json {
            let mut value: Value =
                serde_json::from_str(&text).map_err(|_| "privacy_log_incomplete_arguments")?;
            let mut ops = ClosureOps::new(&mut *redact);
            payload::transform_business(&mut value, &mut ops, true)?;
            value.to_string()
        } else {
            redact(&text, false)?
        };
        *values[index]
            .pointer_mut(&pointer)
            .ok_or("privacy_log_invalid")? = Value::String(replacement);
    }
    for value in &mut values {
        let mut ops = ClosureOps::new(&mut *redact);
        payload::transform_business(value, &mut ops, true)?;
    }
    // This is a diagnostic JSON copy, not an executable wire replay.
    Ok(serde_json::json!({"privacy_log":"redacted_stream", "events":values}).to_string())
}

pub(crate) fn restore_sse_stream(inner: BodyStream, request: PrivacyRequest) -> BodyStream {
    struct State {
        inner: BodyStream,
        request: PrivacyRequest,
        restorer: EventRestorer,
        buffer: Vec<u8>,
        ready: VecDeque<Vec<u8>>,
        done: bool,
    }
    let state = State {
        inner,
        restorer: EventRestorer::new(request.clone()),
        request,
        buffer: Vec::new(),
        ready: VecDeque::new(),
        done: false,
    };
    Box::pin(futures_util::stream::try_unfold(
        state,
        |mut state| async move {
            loop {
                if let Some(bytes) = state.ready.pop_front() {
                    return Ok(Some((bytes, state)));
                }
                if state.done {
                    return Ok(None);
                }
                match state.inner.next().await {
                    Some(Ok(chunk)) => {
                        state.buffer.extend_from_slice(&chunk);
                        // Standard SSE delimiters win; flattened relay events are
                        // only a fallback when the buffer has no `\n\n` boundary.
                        while let Some(length) =
                            frame_len(&state.buffer).or_else(|| flattened_frame_len(&state.buffer))
                        {
                            let frame = state.buffer.drain(..length).collect();
                            match state.restorer.push(frame, true) {
                                Ok(messages) => state.ready.extend(messages),
                                Err(error) => {
                                    // Usage already observed in consumed frames is
                                    // kept; scan the unconsumed remainder once.
                                    if !state.buffer.is_empty() {
                                        state.request.observe_usage(&state.buffer);
                                    }
                                    return Err(error);
                                }
                            }
                        }
                        if state.buffer.len() > MAX_BUFFER_BYTES {
                            state.request.fail();
                            return Err("privacy_stream_buffer_limit".into());
                        }
                    }
                    Some(Err(error)) => return Err(error),
                    None => {
                        if !state.buffer.is_empty() {
                            let frame = std::mem::take(&mut state.buffer);
                            match state.restorer.push(frame, true) {
                                Ok(messages) => state.ready.extend(messages),
                                Err(error) => return Err(error),
                            }
                        }
                        state.ready.extend(state.restorer.finish()?);
                        state.done = true;
                    }
                }
            }
        },
    ))
}

/// Read-only SSE observer for the unmasked (`skip_privacy` / `route_to`) path.
/// It registers response IDs so the next turn's `previous_response_id` stays
/// authorized for the same provider. Chunks are forwarded byte-for-byte; a
/// parse failure, a missing ID or an oversized frame only stops observation,
/// never the stream, and never marks the request as failed.
pub(crate) fn observe_response_ids_stream(
    inner: BodyStream,
    request: PrivacyRequest,
    provider: String,
) -> BodyStream {
    struct State {
        inner: BodyStream,
        request: PrivacyRequest,
        provider: String,
        buffer: Vec<u8>,
        observing: bool,
        done: bool,
    }
    let state = State {
        inner,
        request,
        provider,
        buffer: Vec::new(),
        observing: true,
        done: false,
    };
    Box::pin(futures_util::stream::try_unfold(
        state,
        |mut state| async move {
            loop {
                if state.done {
                    return Ok(None);
                }
                match state.inner.next().await {
                    Some(Ok(chunk)) => {
                        if state.observing {
                            state.buffer.extend_from_slice(&chunk);
                            // Standard SSE delimiters win; flattened relay events
                            // are only a fallback when no `\n\n` boundary exists.
                            while let Some(length) = frame_len(&state.buffer)
                                .or_else(|| flattened_frame_len(&state.buffer))
                            {
                                let frame = state.buffer.drain(..length).collect::<Vec<u8>>();
                                observe_response_id_frame(
                                    &state.request,
                                    &state.provider,
                                    &frame,
                                );
                            }
                            if state.buffer.len() > MAX_BUFFER_BYTES {
                                state.observing = false;
                                state.buffer = Vec::new();
                            }
                        }
                        return Ok(Some((chunk, state)));
                    }
                    Some(Err(error)) => return Err(error),
                    None => {
                        if state.observing && !state.buffer.is_empty() {
                            let frame = std::mem::take(&mut state.buffer);
                            observe_response_id_frame(&state.request, &state.provider, &frame);
                        }
                        state.done = true;
                    }
                }
            }
        },
    ))
}

fn observe_response_id_frame(request: &PrivacyRequest, provider: &str, frame: &[u8]) {
    let Ok(text) = std::str::from_utf8(frame) else {
        return;
    };
    let data = text
        .lines()
        .filter_map(|line| {
            line.strip_prefix("data:")
                .map(|data| data.strip_prefix(' ').unwrap_or(data))
        })
        .collect::<Vec<_>>()
        .join("\n");
    if data.trim().is_empty() || data.trim() == "[DONE]" {
        return;
    }
    if let Ok(value) = serde_json::from_str::<Value>(&data) {
        request.remember_opaque_response(&value, provider);
    }
}
