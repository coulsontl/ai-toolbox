use serde_json::Value;

const MAX_NESTED_JSON_DEPTH: usize = 8;

/// The three text transforms a payload traversal can need. A simpler caller
/// (log redaction, SSE restore) maps all three onto one closure.
pub(super) trait TextOps {
    fn redact(&mut self, text: &str, credential: bool) -> Result<String, String>;
    fn remap_known(&mut self, text: &str) -> Result<String, String>;
    fn restore(&mut self, text: &str) -> Result<String, String>;
}

pub(super) type TransformText<'a> = dyn FnMut(&str, bool) -> Result<String, String> + 'a;

pub(super) struct ClosureOps<'a> {
    closure: &'a mut TransformText<'a>,
}

impl<'a> ClosureOps<'a> {
    pub(super) fn new(closure: &'a mut TransformText<'a>) -> Self {
        Self { closure }
    }
}

impl TextOps for ClosureOps<'_> {
    fn redact(&mut self, text: &str, credential: bool) -> Result<String, String> {
        (self.closure)(text, credential)
    }

    fn remap_known(&mut self, text: &str) -> Result<String, String> {
        (self.closure)(text, false)
    }

    fn restore(&mut self, text: &str) -> Result<String, String> {
        (self.closure)(text, false)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Shape {
    Envelope,
    Message,
    Block,
    Tool,
    Function,
    Schema,
    GenerationConfig,
    DocumentSource,
    Arguments,
    Business,
}

pub(super) fn is_binding_signature(key: &str, value: &Value) -> bool {
    value.as_str().is_some_and(|signature| {
        !signature.is_empty()
            && (key == "signature"
                || signature != super::super::transformer::DEFAULT_GEMINI_THOUGHT_SIGNATURE)
    })
}

pub(super) fn transform(
    value: &mut Value,
    ops: &mut dyn TextOps,
    restoring: bool,
) -> Result<bool, String> {
    visit(value, Shape::Envelope, ops, restoring)
}

pub(super) fn transform_business(
    value: &mut Value,
    ops: &mut dyn TextOps,
    encoded_json: bool,
) -> Result<bool, String> {
    match value {
        Value::String(value) => transform_string(value, ops, false, encoded_json, false),
        _ => visit(value, Shape::Business, ops, false),
    }
}

fn transform_string(
    value: &mut String,
    ops: &mut dyn TextOps,
    credential: bool,
    encoded_json: bool,
    restoring: bool,
) -> Result<bool, String> {
    // Whole-value credential fields must not be parsed as nested JSON: a JSON
    // literal password still has to be replaced as one value.
    if credential {
        let replacement = if restoring {
            ops.restore(value)?
        } else {
            ops.redact(value, true)?
        };
        return Ok(replace_if_changed(value, replacement));
    }
    if encoded_json {
        if serde_json::from_str::<Value>(value)
            .map(|parsed| parsed.is_object() || parsed.is_array())
            .unwrap_or(false)
        {
            if let Some(rewritten) = rewrite_json_preserving(value, ops, restoring, 0)? {
                *value = rewritten;
                return Ok(true);
            }
            return Ok(false);
        }
    }
    let replacement = if restoring {
        ops.restore(value)?
    } else {
        ops.redact(value, false)?
    };
    Ok(replace_if_changed(value, replacement))
}

fn replace_if_changed(value: &mut String, replacement: String) -> bool {
    if *value == replacement {
        false
    } else {
        *value = replacement;
        true
    }
}

fn apply_text(
    ops: &mut dyn TextOps,
    text: &str,
    credential: bool,
    restoring: bool,
) -> Result<String, String> {
    if restoring {
        ops.restore(text)
    } else {
        ops.redact(text, credential)
    }
}

/// Rewrites only the string literals of a JSON document, copying every other
/// byte verbatim. Formatting, key order and whitespace stay exactly as the
/// caller (often a `Write`/`Edit` tool payload) produced them.
fn rewrite_json_preserving(
    text: &str,
    ops: &mut dyn TextOps,
    restoring: bool,
    depth: usize,
) -> Result<Option<String>, String> {
    let mut walker = JsonWalker {
        text,
        position: 0,
        output: String::with_capacity(text.len()),
        ops,
        restoring,
        changed: false,
        depth,
    };
    walker.walk_value(None)?;
    walker.skip_whitespace();
    if walker.position != text.len() {
        return Ok(None);
    }
    Ok(walker.changed.then_some(walker.output))
}

struct JsonWalker<'a> {
    text: &'a str,
    position: usize,
    output: String,
    ops: &'a mut dyn TextOps,
    restoring: bool,
    changed: bool,
    depth: usize,
}

impl JsonWalker<'_> {
    fn skip_whitespace(&mut self) {
        while let Some(character) = self.peek() {
            if character.is_whitespace() {
                self.output.push(character);
                self.position += character.len_utf8();
            } else {
                break;
            }
        }
    }

    fn peek(&self) -> Option<char> {
        self.text[self.position..].chars().next()
    }

    fn bump(&mut self) -> Option<char> {
        let character = self.peek()?;
        self.output.push(character);
        self.position += character.len_utf8();
        Some(character)
    }

    fn walk_value(&mut self, key: Option<&str>) -> Result<(), String> {
        self.skip_whitespace();
        match self.peek() {
            Some('{') => self.walk_object(),
            Some('[') => self.walk_array(),
            Some('"') => {
                self.walk_string_literal(key, true)?;
                Ok(())
            }
            Some(_) => {
                while let Some(character) = self.peek() {
                    if character == ','
                        || character == '}'
                        || character == ']'
                        || character.is_whitespace()
                    {
                        break;
                    }
                    self.bump();
                }
                Ok(())
            }
            None => Err("privacy_payload_invalid: expected JSON".into()),
        }
    }

    fn walk_object(&mut self) -> Result<(), String> {
        self.bump();
        loop {
            self.skip_whitespace();
            match self.peek() {
                Some('}') => {
                    self.bump();
                    return Ok(());
                }
                Some('"') => {
                    let key = self.walk_string_literal(None, false)?;
                    self.skip_whitespace();
                    if self.peek() != Some(':') {
                        return Err("privacy_payload_invalid: expected JSON".into());
                    }
                    self.bump();
                    self.walk_value(key.as_deref())?;
                    self.skip_whitespace();
                    match self.peek() {
                        Some(',') => {
                            self.bump();
                        }
                        Some('}') => {
                            self.bump();
                            return Ok(());
                        }
                        _ => return Err("privacy_payload_invalid: expected JSON".into()),
                    }
                }
                _ => return Err("privacy_payload_invalid: expected JSON".into()),
            }
        }
    }

    fn walk_array(&mut self) -> Result<(), String> {
        self.bump();
        loop {
            self.skip_whitespace();
            match self.peek() {
                Some(']') => {
                    self.bump();
                    return Ok(());
                }
                Some(_) => {
                    self.walk_value(None)?;
                    self.skip_whitespace();
                    match self.peek() {
                        Some(',') => {
                            self.bump();
                        }
                        Some(']') => {
                            self.bump();
                            return Ok(());
                        }
                        _ => return Err("privacy_payload_invalid: expected JSON".into()),
                    }
                }
                None => return Err("privacy_payload_invalid: expected JSON".into()),
            }
        }
    }

    /// Returns the decoded key for object members; for values the return value
    /// is unused. The literal is copied verbatim when it did not change.
    fn walk_string_literal(
        &mut self,
        key: Option<&str>,
        is_value: bool,
    ) -> Result<Option<String>, String> {
        let start = self.position;
        self.position += 1;
        loop {
            match self.peek() {
                None => return Err("privacy_payload_invalid: unterminated string".into()),
                Some('"') => {
                    self.position += 1;
                    break;
                }
                Some('\\') => {
                    self.position += 1;
                    match self.peek() {
                        None => return Err("privacy_payload_invalid: unterminated escape".into()),
                        Some(escaped) => self.position += escaped.len_utf8(),
                    }
                }
                Some(character) => self.position += character.len_utf8(),
            }
        }
        let literal = &self.text[start..self.position];
        let decoded: String = serde_json::from_str(literal)
            .map_err(|_| "privacy_payload_invalid: invalid JSON string")?;
        let transformed = if is_value {
            let credential = key.is_some_and(credential_key);
            if credential {
                apply_text(self.ops, &decoded, true, self.restoring)?
            } else if self.depth < MAX_NESTED_JSON_DEPTH && is_json_container(&decoded) {
                // Nested JSON must be walked in both directions: restoring a
                // secret with quotes/newlines has to be escaped at the inner
                // string level or the inner document stops being valid JSON.
                rewrite_json_preserving(&decoded, self.ops, self.restoring, self.depth + 1)?
                    .unwrap_or_else(|| decoded.clone())
            } else {
                apply_text(self.ops, &decoded, false, self.restoring)?
            }
        } else {
            // Object keys are ordinary business text, never credential fields.
            apply_text(self.ops, &decoded, false, self.restoring)?
        };
        if transformed == decoded {
            self.output.push_str(literal);
        } else {
            self.changed = true;
            self.output.push_str(
                &serde_json::to_string(&transformed)
                    .map_err(|_| "privacy_payload_invalid: invalid JSON string")?,
            );
        }
        Ok(Some(decoded))
    }
}

fn is_json_container(text: &str) -> bool {
    // A plain string may start with `{`/`[` (TOML tables, shell tests, Rust
    // blocks). Only a well-formed object/array may be walked as nested JSON;
    // otherwise ordinary text handling must run instead of a hard 400.
    serde_json::from_str::<Value>(text)
        .map(|value| value.is_object() || value.is_array())
        .unwrap_or(false)
}

fn credential_key(key: &str) -> bool {
    matches!(
        key.to_ascii_lowercase().as_str(),
        "password"
            | "passwd"
            | "pwd"
            | "api_key"
            | "apikey"
            | "api-key"
            | "access_token"
            | "client_secret"
            | "private_key"
    )
}

/// Request-side signed blocks may only be reverted to the placeholders that
/// signed them. Running generic rules there would invalidate the signature, so
/// only known values are remapped and every other byte stays untouched.
fn remap_known_strings_only(value: &mut Value, ops: &mut dyn TextOps) -> Result<bool, String> {
    match value {
        Value::String(text) => {
            let replacement = ops.remap_known(text)?;
            Ok(replace_if_changed(text, replacement))
        }
        Value::Array(values) => {
            let mut changed = false;
            for value in values {
                changed |= remap_known_strings_only(value, ops)?;
            }
            Ok(changed)
        }
        Value::Object(object) => {
            let mut changed = false;
            for (key, value) in object.iter_mut() {
                if matches!(
                    key.as_str(),
                    "signature" | "thoughtSignature" | "thought_signature" | "encrypted_content"
                ) {
                    continue;
                }
                changed |= remap_known_strings_only(value, ops)?;
            }
            Ok(changed)
        }
        _ => Ok(false),
    }
}

fn visit(
    value: &mut Value,
    shape: Shape,
    ops: &mut dyn TextOps,
    restoring: bool,
) -> Result<bool, String> {
    if shape == Shape::Arguments {
        if let Value::String(arguments) = value {
            if serde_json::from_str::<Value>(arguments)
                .map(|parsed| parsed.is_object() || parsed.is_array())
                .unwrap_or(false)
            {
                if let Some(rewritten) = rewrite_json_preserving(arguments, ops, restoring, 0)? {
                    *arguments = rewritten;
                    return Ok(true);
                }
                return Ok(false);
            }
            let replacement = apply_text(ops, arguments, false, restoring)?;
            if replacement != *arguments {
                return Err(
                    "privacy_tool_arguments_invalid: expected a JSON argument string".into(),
                );
            }
            return Ok(false);
        }
        return visit(value, Shape::Business, ops, restoring);
    }
    match value {
        Value::String(_) if shape == Shape::Schema => Ok(false),
        Value::String(value) => transform_string(
            value,
            ops,
            false,
            matches!(shape, Shape::Business | Shape::Block | Shape::Message),
            restoring,
        ),
        Value::Array(values) => {
            let mut changed = false;
            for value in values {
                changed |= visit(value, shape, ops, restoring)?;
            }
            Ok(changed)
        }
        Value::Object(object) => {
            // This guard is contextual: a business object's "signature" key has no protocol meaning.
            let signed = !restoring
                && shape != Shape::Business
                && ["signature", "thoughtSignature", "thought_signature"]
                    .iter()
                    .any(|key| {
                        object
                            .get(*key)
                            .is_some_and(|value| is_binding_signature(key, value))
                    });
            let block_type = object
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            if shape == Shape::Block
                && matches!(
                    block_type.as_str(),
                    "image"
                        | "image_url"
                        | "input_image"
                        | "input_audio"
                        | "audio"
                        | "file"
                        | "input_file"
                        | "redacted_thinking"
                        | "compaction"
                )
            {
                return Ok(false);
            }
            if signed && matches!(shape, Shape::Block | Shape::Message) {
                let mut owned = Value::Object(std::mem::take(object));
                let changed = remap_known_strings_only(&mut owned, ops)?;
                if let Value::Object(restored) = owned {
                    *object = restored;
                }
                return Ok(changed);
            }
            let mut changed = false;
            for (key, value) in object.iter_mut() {
                if shape == Shape::Business {
                    if let Value::String(value) = value {
                        changed |=
                            transform_string(value, ops, credential_key(key), true, restoring)?;
                    } else {
                        changed |= visit(value, Shape::Business, ops, restoring)?;
                    }
                    continue;
                }
                let child = match shape {
                    Shape::Envelope => match key.as_str() {
                        "model"
                        | "id"
                        | "object"
                        | "type"
                        | "status"
                        | "previous_response_id"
                        | "response_id"
                        | "item_id"
                        | "call_id"
                        | "stream_id"
                        | "event_id"
                        | "prompt_cache_key"
                        | "service_tier"
                        | "store"
                        | "include"
                        | "usage"
                        | "usageMetadata"
                        | "stop"
                        | "stop_sequences"
                        | "finish_reason"
                        | "safetySettings"
                        | "toolConfig"
                        | "tool_config"
                        | "cachedContent"
                        | "cached_content"
                        | "tool_choice"
                        | "parallel_tool_calls"
                        | "reasoning" => continue,
                        "response_format" | "format" => Shape::Schema,
                        "generationConfig" | "generation_config" => Shape::GenerationConfig,
                        "text" if value.is_object() => Shape::Schema,
                        "content" if value.is_array() => Shape::Block,
                        "messages" | "message" | "delta" | "systemInstruction" | "content" => {
                            Shape::Message
                        }
                        "input" | "output" | "item" | "content_block" | "part" | "system" => {
                            Shape::Block
                        }
                        "contents" => Shape::Message,
                        "tools" | "functions" => Shape::Tool,
                        "response" | "choices" | "candidates" | "error" => Shape::Envelope,
                        "arguments" => Shape::Arguments,
                        // Metadata identities have no business-text semantics.
                        "metadata" => {
                            for (key, value) in value.as_object_mut().into_iter().flatten() {
                                if !matches!(
                                    key.as_str(),
                                    "session_id" | "conversation_id" | "user_id"
                                ) {
                                    changed |= visit(value, Shape::Business, ops, restoring)?;
                                }
                            }
                            continue;
                        }
                        _ => Shape::Business,
                    },
                    Shape::Message => match key.as_str() {
                        "id" | "role" | "name" | "tool_name" | "tool_call_id" | "type"
                        | "signature" | "thoughtSignature" | "thought_signature"
                        | "encrypted_content" | "images" => continue,
                        "content" | "parts" => Shape::Block,
                        "tool_calls" | "function_call" => Shape::Function,
                        _ => Shape::Business,
                    },
                    Shape::Block => match key.as_str() {
                        "id" | "type" | "role" | "name" | "namespace" | "call_id"
                        | "tool_use_id" | "tool_call_id" | "status" | "signature"
                        | "thoughtSignature" | "thought_signature" | "encrypted_content"
                        | "inlineData" | "inline_data" | "fileData" | "file_data" | "image_url"
                        | "server_label" | "server_name" => continue,
                        "arguments" => Shape::Arguments,
                        "source" if block_type == "document" => Shape::DocumentSource,
                        "source" => continue,
                        "tools" => Shape::Tool,
                        "output"
                            if value.is_array()
                                && matches!(
                                    block_type.as_str(),
                                    "function_call_output" | "custom_tool_call_output"
                                ) =>
                        {
                            Shape::Block
                        }
                        "input" | "args" | "output" => Shape::Business,
                        "functionCall" | "functionResponse" | "tool_calls" | "function_call" => {
                            Shape::Function
                        }
                        "content" | "parts" | "summary" => Shape::Block,
                        _ => Shape::Business,
                    },
                    Shape::Function => match key.as_str() {
                        "id" | "type" | "name" | "namespace" | "call_id" | "index" => continue,
                        "function" => Shape::Function,
                        "arguments" => Shape::Arguments,
                        "parts" => Shape::Block,
                        _ => Shape::Business,
                    },
                    Shape::Tool => match key.as_str() {
                        "name" | "type" | "strict" => continue,
                        "function" | "functionDeclarations" | "tools" => Shape::Tool,
                        "parameters" | "input_schema" | "parametersJsonSchema" => Shape::Schema,
                        "description" => Shape::Business,
                        _ => continue,
                    },
                    Shape::Schema => match key.as_str() {
                        "description" | "title" | "default" | "examples" | "example" | "const"
                        | "enum" => Shape::Business,
                        "properties" | "$defs" | "definitions" | "patternProperties" => {
                            for value in value
                                .as_object_mut()
                                .into_iter()
                                .flat_map(|object| object.values_mut())
                            {
                                changed |= visit(value, Shape::Schema, ops, restoring)?;
                            }
                            continue;
                        }
                        "items"
                        | "allOf"
                        | "anyOf"
                        | "oneOf"
                        | "not"
                        | "additionalProperties"
                        | "schema"
                        | "json_schema"
                        | "format" => Shape::Schema,
                        _ => continue,
                    },
                    Shape::GenerationConfig => match key.as_str() {
                        "responseSchema"
                        | "responseJsonSchema"
                        | "response_schema"
                        | "response_json_schema" => Shape::Schema,
                        _ => continue,
                    },
                    Shape::DocumentSource => match key.as_str() {
                        "data" if block_type == "text" => Shape::Business,
                        "content" if block_type == "content" => Shape::Block,
                        _ => continue,
                    },
                    Shape::Business | Shape::Arguments => unreachable!(),
                };
                changed |= visit(value, child, ops, restoring)?;
            }
            Ok(changed)
        }
        _ => Ok(false),
    }
}
