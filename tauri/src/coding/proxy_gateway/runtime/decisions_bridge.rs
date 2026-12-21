//! Pure protocol bridges between OpenAI's Decisions API (`/v1/decisions`)
//! and TypeSafe's System One API (`/v1/systemone`).
//!
//! Mirrors Magpie's `gateway/decisions_systemone.go` and
//! `provider/decisions_wire.go`. Every function here is a pure JSON
//! transformation: no I/O, no global state, no network.
//!
//! What has no counterpart is refused with an error naming it, never
//! dropped: a tool call or its output, an image where the model takes none,
//! an image in a question's instructions, a field the other API lacks.
//! Prompt-cache hints and `safety_identifier` change no answer and System One
//! has no place for them, so they alone go unsent.

use std::collections::{HashMap, HashSet};

use serde_json::{json, Map, Value};

/// Decisions fields that go unsent to System One: hints that change no answer.
const DECISIONS_UNSENT_FIELDS: [&str; 3] =
    ["prompt_cache_key", "prompt_cache_options", "safety_identifier"];

/// System One request fields that OpenAI's Decisions API has a place for.
const SYSTEM_ONE_FIELDS: [&str; 4] = ["model", "state", "questions", "images"];

/// Whether `body` looks like a System One request rather than a Decisions
/// request: no `input`, and either a `state` or a `questions` object.
pub(super) fn is_system_one_shaped_body(body: &Value) -> bool {
    if body.get("input").is_some() {
        return false;
    }
    body.get("state").is_some() || body.get("questions").is_some_and(Value::is_object)
}

/// One Decisions question as it went to System One, so its answer can come
/// back in Decisions' shape.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct DecisionQuestionSpec {
    /// The caller's name for it; `None` when it named none.
    pub(super) name: Option<String>,
    /// Its name in System One's `questions`.
    pub(super) key: String,
    /// `predicate`, `choice` or `score`.
    pub(super) kind: String,
    /// A choice's keys or a score's labels, in order.
    pub(super) order: Vec<String>,
    /// A choice's criteria, each its typed value (string or boolean).
    pub(super) values: HashMap<String, Value>,
}

enum ImageSink<'a> {
    /// Question instructions: no image part is allowed at all.
    Forbidden,
    /// Message content: `data:` URLs are collected when the target takes
    /// images.
    Message {
        images: &'a mut Vec<String>,
        supports_images: bool,
        target: &'a str,
    },
}

/// A Decisions request as System One asks it, and its questions in order.
pub(super) fn decisions_to_system_one_request(
    body: &Value,
    requested_model: &str,
    supports_images: bool,
) -> Result<(Value, Vec<DecisionQuestionSpec>), String> {
    let object = body
        .as_object()
        .ok_or_else(|| "\"input\" is neither text nor a list of messages".to_string())?;

    let mut sorted_keys: Vec<&str> = object.keys().map(String::as_str).collect();
    sorted_keys.sort();
    for key in sorted_keys {
        if key != "model"
            && key != "input"
            && key != "questions"
            && !DECISIONS_UNSENT_FIELDS.contains(&key)
        {
            return Err(format!(
                "\"{key}\" has no counterpart in System One, which {requested_model} answers"
            ));
        }
    }

    let mut images = Vec::new();
    let state = decisions_state(
        object.get("input"),
        &mut images,
        supports_images,
        requested_model,
    )?;

    let raw_questions = match object.get("questions").and_then(Value::as_array) {
        Some(questions) if !questions.is_empty() => questions,
        _ => return Err("\"questions\" is a list of 1 to 400 questions".to_string()),
    };

    struct ParsedQuestion {
        kind: String,
        name: Option<String>,
        instructions: Value,
        choices: Vec<Value>,
        levels: Vec<Value>,
    }

    let mut asks = Vec::with_capacity(raw_questions.len());
    let mut named: HashSet<String> = HashSet::new();
    for (index, raw_question) in raw_questions.iter().enumerate() {
        let question = raw_question.as_object().ok_or_else(|| {
            format!("questions[{index}] is not a question: it must be a JSON object")
        })?;
        let kind = optional_question_string(question, "type")
            .map_err(|error| format!("questions[{index}] is not a question: {error}"))?
            .unwrap_or_default();
        let name = optional_question_string(question, "name")
            .map_err(|error| format!("questions[{index}] is not a question: {error}"))?;
        if let Some(name) = &name {
            if !named.insert(name.clone()) {
                return Err(format!(
                    "questions[{index}]: two questions are named {:?}, and System One asks each by its name",
                    name
                ));
            }
        }
        let instructions = question.get("instructions").cloned().unwrap_or(Value::Null);
        let choices = parse_choice_entries(question.get("choices"), index)?;
        let levels = parse_score_levels(question.get("levels"), index)?;
        asks.push(ParsedQuestion {
            kind,
            name,
            instructions,
            choices,
            levels,
        });
    }

    let mut specs: Vec<DecisionQuestionSpec> = Vec::with_capacity(asks.len());
    let mut system_questions = Map::new();
    for (index, question) in asks.into_iter().enumerate() {
        let key = match &question.name {
            Some(name) => name.clone(),
            None => {
                // An unnamed question is named for System One, avoiding every
                // name the caller chose.
                let mut suffix = index + 1;
                loop {
                    let candidate = format!("question_{suffix}");
                    if named.insert(candidate.clone()) {
                        break candidate;
                    }
                    suffix += 1;
                }
            }
        };
        let (instructions, refusal) = decisions_text(
            Some(&question.instructions),
            &format!("questions[{index}].instructions"),
            ImageSink::Forbidden,
        )?;
        if !refusal.is_empty() {
            return Err(format!(
                "questions[{index}].instructions has a refusal part, which only an assistant's message has"
            ));
        }

        let mut order = Vec::new();
        let mut values = HashMap::new();
        let system_question = match question.kind.as_str() {
            "predicate" => json!({
                "type": "noul",
                "instructions": instructions,
            }),
            "choice" => {
                let mut criteria = Map::new();
                for (choice_index, raw_choice) in question.choices.iter().enumerate() {
                    let choice = raw_choice.as_object().ok_or_else(|| {
                        format!("questions[{index}].choices[{choice_index}] is not a JSON object")
                    })?;
                    let raw_value = choice.get("value").unwrap_or(&Value::Null);
                    let (choice_key, typed_value) = match raw_value {
                        Value::String(text) => (text.clone(), Value::String(text.clone())),
                        Value::Bool(on) => (on.to_string(), Value::Bool(*on)),
                        _ => {
                            return Err(format!(
                                "questions[{index}].choices[{choice_index}].value is neither a string nor a boolean"
                            ));
                        }
                    };
                    if values.contains_key(&choice_key) {
                        return Err(format!(
                            "questions[{index}].choices[{choice_index}]: {choice_key:?} is there twice (as a string and as a boolean), and System One names a choice by its text alone"
                        ));
                    }
                    let description = match choice.get("description") {
                        None | Some(Value::Null) => Value::Null,
                        Some(Value::String(text)) => Value::String(text.clone()),
                        Some(_) => {
                            return Err(format!(
                                "questions[{index}].choices[{choice_index}].description must be a string"
                            ));
                        }
                    };
                    criteria.insert(choice_key.clone(), description);
                    order.push(choice_key.clone());
                    values.insert(choice_key, typed_value);
                }
                json!({
                    "type": "choice",
                    "instructions": instructions,
                    "criteria": criteria,
                })
            }
            "score" => {
                let mut criteria = Vec::with_capacity(question.levels.len());
                for raw_level in &question.levels {
                    let label = raw_level
                        .get("label")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let description = raw_level
                        .get("description")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    order.push(label.to_string());
                    if description.is_empty() {
                        criteria.push(Value::String(label.to_string()));
                    } else {
                        criteria.push(Value::String(format!("{label}: {description}")));
                    }
                }
                json!({
                    "type": "score",
                    "instructions": instructions,
                    "criteria": criteria,
                })
            }
            other => {
                return Err(format!(
                    "questions[{index}] is a {other:?} question, which System One has no counterpart for (it asks predicate, choice and score)"
                ));
            }
        };
        system_questions.insert(key.clone(), system_question);
        specs.push(DecisionQuestionSpec {
            name: question.name,
            key,
            kind: question.kind,
            order,
            values,
        });
    }

    let mut out = Map::new();
    out.insert(
        "model".to_string(),
        Value::String(requested_model.to_string()),
    );
    out.insert("state".to_string(), state);
    out.insert("questions".to_string(), Value::Object(system_questions));
    if !images.is_empty() {
        out.insert(
            "images".to_string(),
            Value::Array(images.into_iter().map(Value::String).collect()),
        );
    }
    Ok((Value::Object(out), specs))
}

fn optional_question_string(
    question: &Map<String, Value>,
    field: &str,
) -> Result<Option<String>, String> {
    match question.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(format!("{field} must be a string")),
    }
}

fn parse_choice_entries(
    raw: Option<&Value>,
    question_index: usize,
) -> Result<Vec<Value>, String> {
    match raw {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => Ok(items.clone()),
        Some(_) => Err(format!(
            "questions[{question_index}] is not a question: choices must be a list"
        )),
    }
}

fn parse_score_levels(raw: Option<&Value>, question_index: usize) -> Result<Vec<Value>, String> {
    match raw {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => {
            for (level_index, item) in items.iter().enumerate() {
                let Some(level) = item.as_object() else {
                    return Err(format!(
                        "questions[{question_index}] is not a question: levels[{level_index}] must be a JSON object"
                    ));
                };
                for field in ["label", "description"] {
                    match level.get(field) {
                        None | Some(Value::Null) | Some(Value::String(_)) => {}
                        Some(_) => {
                            return Err(format!(
                                "questions[{question_index}] is not a question: levels[{level_index}].{field} must be a string"
                            ));
                        }
                    }
                }
            }
            Ok(items.clone())
        }
        Some(_) => Err(format!(
            "questions[{question_index}] is not a question: levels must be a list"
        )),
    }
}

fn decisions_state(
    input: Option<&Value>,
    images: &mut Vec<String>,
    supports_images: bool,
    target: &str,
) -> Result<Value, String> {
    match input {
        Some(Value::String(text)) => Ok(Value::String(text.clone())),
        // JSON `null` unmarshals into Go's string without an error, leaving
        // the empty string behind.
        Some(Value::Null) => Ok(Value::String(String::new())),
        Some(Value::Array(items)) => {
            let mut messages = Vec::with_capacity(items.len());
            for (index, item) in items.iter().enumerate() {
                let Some(item) = item.as_object() else {
                    return Err(
                        "\"input\" is neither text nor a list of messages".to_string()
                    );
                };
                let item_type = item
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if !item_type.is_empty() && item_type != "message" {
                    return Err(format!(
                        "input[{index}] is a {item_type}, which System One has no counterpart for: it is asked a state, not a conversation's tool calls and their outputs"
                    ));
                }
                let role = item
                    .get("role")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if role.is_empty() {
                    return Err(format!("input[{index}] is a message with no role"));
                }
                let (content, refusal) = decisions_text(
                    item.get("content"),
                    &format!("input[{index}].content"),
                    ImageSink::Message {
                        images: &mut *images,
                        supports_images,
                        target,
                    },
                )?;
                let mut message = Map::new();
                message.insert("role".to_string(), Value::String(role.to_string()));
                message.insert("content".to_string(), Value::String(content));
                if !refusal.is_empty() {
                    message.insert("refusal".to_string(), Value::String(refusal));
                }
                messages.push(Value::Object(message));
            }
            let mut state = Map::new();
            state.insert("messages".to_string(), Value::Array(messages));
            Ok(Value::Object(state))
        }
        _ => Err("\"input\" is neither text nor a list of messages".to_string()),
    }
}

fn decisions_text(
    raw: Option<&Value>,
    where_label: &str,
    image_sink: ImageSink<'_>,
) -> Result<(String, String), String> {
    let Some(raw) = raw.filter(|value| !value.is_null()) else {
        return Ok((String::new(), String::new()));
    };
    if let Value::String(text) = raw {
        return Ok((text.clone(), String::new()));
    }
    let Some(parts) = raw.as_array() else {
        return Err(format!(
            "{where_label} is neither text nor a list of parts"
        ));
    };
    let mut text_parts = Vec::new();
    let mut refused_parts = Vec::new();
    let mut image_sink = image_sink;
    for (index, part) in parts.iter().enumerate() {
        let at = format!("{where_label}[{index}]");
        let Some(part) = part.as_object() else {
            return Err(format!("{at} is not a part object"));
        };
        let part_type = part.get("type").and_then(Value::as_str).unwrap_or_default();
        match part_type {
            "input_text" | "output_text" => {
                if let Some(text) = part.get("text").and_then(Value::as_str) {
                    text_parts.push(text.to_string());
                }
            }
            "refusal" => {
                if let Some(refusal) = part.get("refusal").and_then(Value::as_str) {
                    refused_parts.push(refusal.to_string());
                }
            }
            "input_json" => {
                let data = part
                    .get("data")
                    .ok_or_else(|| format!("{at} is input_json with no JSON data"))?;
                let compact = serde_json::to_string(data)
                    .map_err(|_| format!("{at} is input_json with no JSON data"))?;
                text_parts.push(compact);
            }
            "input_image" => match &mut image_sink {
                ImageSink::Forbidden => {
                    return Err(format!(
                        "{at} is an image (input_image), which System One has no counterpart for in a question's instructions"
                    ));
                }
                ImageSink::Message {
                    images,
                    supports_images,
                    target,
                } => {
                    if !*supports_images {
                        return Err(format!(
                            "{at} is an image (input_image), which {target} can't take: System One takes images only for models that accept them"
                        ));
                    }
                    let url = image_url_from_value(part.get("image_url"));
                    let url = url.trim();
                    if url.is_empty() {
                        return Err(format!("{at} is an image (input_image) with no image_url"));
                    }
                    if !url.starts_with("data:") {
                        return Err(format!(
                            "{at} is an image at a URL; System One takes an image only as a data: URL"
                        ));
                    }
                    images.push(url.to_string());
                }
            },
            other => {
                return Err(format!(
                    "{at} is a {other:?} part, which System One has no counterpart for"
                ));
            }
        }
    }
    Ok((text_parts.join("\n"), refused_parts.join("\n")))
}

fn image_url_from_value(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Object(object)) => object
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        _ => String::new(),
    }
}

/// A System One answer as Decisions answers it: each question's answer in
/// their order, with a refusal for one System One left out or answered
/// unreadably.
pub(super) fn system_one_to_decisions_response(
    body: &[u8],
    specs: &[DecisionQuestionSpec],
    requested_model: &str,
) -> Result<Vec<u8>, String> {
    let preview: String = String::from_utf8_lossy(body).chars().take(200).collect();
    let invalid_answer =
        || format!("{requested_model}'s answer is not a System One answer: {preview}");
    let value: Value = serde_json::from_slice(body).map_err(|_| invalid_answer())?;
    let object = value.as_object().ok_or_else(invalid_answer)?;

    let model = match object.get("model") {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(_) => return Err(invalid_answer()),
    };
    let raw_answers = object
        .get("answers")
        .and_then(Value::as_object)
        .ok_or_else(invalid_answer)?;
    let (input_tokens, output_tokens) = match object.get("usage") {
        None | Some(Value::Null) => (0_i64, 0_i64),
        Some(Value::Object(usage)) => {
            let input = parse_json_int_field(usage.get("input_tokens"))
                .ok_or_else(invalid_answer)?;
            let output = parse_json_int_field(usage.get("output_tokens"))
                .ok_or_else(invalid_answer)?;
            (input, output)
        }
        Some(_) => return Err(invalid_answer()),
    };

    let mut answers = Vec::with_capacity(specs.len());
    for spec in specs {
        let name = spec
            .name
            .as_ref()
            .map(|name| Value::String(name.clone()))
            .unwrap_or(Value::Null);
        let refused = json!({"type": "refusal", "name": name});
        let Some(parsed) = raw_answers
            .get(&spec.key)
            .and_then(parse_system_one_question_answer)
        else {
            answers.push(refused);
            continue;
        };
        let confidence = parsed.confidence.unwrap_or_else(|| {
            system_one_probabilities_confidence(&parsed.probabilities)
        });
        match spec.kind.as_str() {
            "predicate" => {
                let Some(probability) = parsed.noul.or(parsed.probability) else {
                    answers.push(refused);
                    continue;
                };
                answers.push(json!({
                    "type": "predicate",
                    "name": name,
                    "probability": probability,
                }));
            }
            "choice" => {
                let said = match &parsed.choice {
                    Some(Value::String(text)) => text.clone(),
                    Some(Value::Bool(on)) => on.to_string(),
                    Some(Value::Null) => String::new(),
                    Some(_) | None => {
                        answers.push(refused);
                        continue;
                    }
                };
                let Some(choice_value) = spec.values.get(&said) else {
                    return Err(format!(
                        "{requested_model} answered {} with {said:?}, which is none of its choices",
                        spec.key
                    ));
                };
                let mut probabilities = Vec::new();
                for key in &spec.order {
                    if let (Some(probability), Some(value)) =
                        (parsed.probabilities.get(key), spec.values.get(key))
                    {
                        probabilities.push(json!({
                            "value": value,
                            "probability": probability,
                        }));
                    }
                }
                answers.push(json!({
                    "type": "choice",
                    "name": name,
                    "choice": choice_value,
                    "confidence": confidence,
                    "probabilities": probabilities,
                }));
            }
            "score" => {
                let Some(score) = parsed.score else {
                    answers.push(refused);
                    continue;
                };
                let mut probabilities = Vec::new();
                for (level_index, label) in spec.order.iter().enumerate() {
                    let index_key = level_index.to_string();
                    for key in [index_key.as_str(), label.as_str()] {
                        if let Some(probability) = parsed.probabilities.get(key) {
                            probabilities.push(json!({
                                "label": label,
                                "value": level_index,
                                "probability": probability,
                            }));
                            break;
                        }
                    }
                }
                answers.push(json!({
                    "type": "score",
                    "name": name,
                    "score": score,
                    "confidence": confidence,
                    "probabilities": probabilities,
                }));
            }
            _ => {}
        }
    }

    let model = if model.is_empty() {
        requested_model.to_string()
    } else {
        model
    };
    let result = json!({
        "model": model,
        "answers": answers,
        "usage": {
            "input_tokens": input_tokens,
            "input_tokens_details": {
                "cached_tokens": 0,
                "cache_write_tokens": 0,
            },
            "output_tokens": output_tokens,
            "output_tokens_details": {
                "reasoning_tokens": 0,
            },
            "total_tokens": input_tokens + output_tokens,
        },
    });
    serde_json::to_vec(&result)
        .map_err(|error| format!("failed to serialize decisions response: {error}"))
}

struct SystemOneQuestionAnswer {
    choice: Option<Value>,
    score: Option<f64>,
    confidence: Option<f64>,
    probabilities: HashMap<String, f64>,
    noul: Option<f64>,
    probability: Option<f64>,
}

fn parse_system_one_question_answer(value: &Value) -> Option<SystemOneQuestionAnswer> {
    let object = value.as_object()?;
    let optional_number = |field: &str| -> Option<Option<f64>> {
        match object.get(field) {
            None | Some(Value::Null) => Some(None),
            Some(value) => value.as_f64().map(Some),
        }
    };
    let score = optional_number("score")?;
    let confidence = optional_number("confidence")?;
    let noul = optional_number("noul")?;
    let probability = optional_number("probability")?;
    let probabilities = match object.get("probabilities") {
        None | Some(Value::Null) => HashMap::new(),
        Some(Value::Object(entries)) => {
            let mut probabilities = HashMap::with_capacity(entries.len());
            for (key, value) in entries {
                probabilities.insert(key.clone(), value.as_f64()?);
            }
            probabilities
        }
        Some(_) => return None,
    };
    let choice = object.get("choice").cloned();
    Some(SystemOneQuestionAnswer {
        choice,
        score,
        confidence,
        probabilities,
        noul,
        probability,
    })
}

fn system_one_probabilities_confidence(probabilities: &HashMap<String, f64>) -> f64 {
    let mut top = 0.0_f64;
    let count = probabilities.len();
    for value in probabilities.values() {
        top = top.max(*value);
    }
    if count < 2 {
        return 1.0;
    }
    let confidence = (top - 1.0 / count as f64) / (1.0 - 1.0 / count as f64);
    confidence.max(0.0)
}

fn parse_json_int_field(value: Option<&Value>) -> Option<i64> {
    match value {
        None | Some(Value::Null) => Some(0),
        Some(Value::Number(number)) => number.as_i64(),
        Some(_) => None,
    }
}

/// A System One request as OpenAI's Decisions API asks it, and its
/// questions' names in order (Decisions answers in that order).
pub(super) fn system_one_to_decisions_request(
    body: &Value,
) -> Result<(Value, Vec<String>), String> {
    let object = body
        .as_object()
        .ok_or_else(|| "not a System One request".to_string())?;

    let mut sorted_keys: Vec<&str> = object.keys().map(String::as_str).collect();
    sorted_keys.sort();
    for key in sorted_keys {
        if !SYSTEM_ONE_FIELDS.contains(&key) {
            return Err(format!(
                "\"{key}\" has no counterpart in OpenAI's Decisions API, which the model answers"
            ));
        }
    }

    let images: Vec<String> = match object.get("images") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) => {
            let mut images = Vec::with_capacity(items.len());
            for item in items {
                let Some(url) = item.as_str() else {
                    return Err("\"images\" is a list of image URLs".to_string());
                };
                images.push(url.to_string());
            }
            images
        }
        Some(_) => return Err("\"images\" is a list of image URLs".to_string()),
    };

    let Some(state) = object.get("state") else {
        return Err(
            "a System One request with no state: Decisions asks its questions of an input"
                .to_string(),
        );
    };

    let mut parts = Vec::new();
    let mut text_state: Option<String> = None;
    match state {
        Value::String(text) => {
            parts.push(json!({"type": "input_text", "text": text}));
            text_state = Some(text.clone());
        }
        Value::Null => {
            // JSON `null` unmarshals into Go's string without an error.
            parts.push(json!({"type": "input_text", "text": ""}));
            text_state = Some(String::new());
        }
        Value::Object(_) => {
            parts.push(json!({"type": "input_json", "data": state}));
        }
        Value::Array(items) if !items.is_empty() && items.iter().all(Value::is_object) => {
            parts.push(json!({"type": "input_json", "data": state}));
        }
        other => {
            let compact = serde_json::to_string(other)
                .map_err(|error| format!("failed to compact state: {error}"))?;
            parts.push(json!({"type": "input_text", "text": compact}));
        }
    }
    for image in &images {
        parts.push(json!({"type": "input_image", "image_url": image}));
    }
    let input = match &text_state {
        Some(text) if images.is_empty() && !text.is_empty() => Value::String(text.clone()),
        _ => json!([{
            "type": "message",
            "role": "user",
            "content": parts,
        }]),
    };

    let Some(questions) = object.get("questions").and_then(Value::as_object) else {
        return Err("\"questions\" is an object of questions by name".to_string());
    };
    if questions.is_empty() {
        return Err("\"questions\" is an object of questions by name".to_string());
    }

    let mut keys = Vec::with_capacity(questions.len());
    let mut question_list = Vec::with_capacity(questions.len());
    for (key, raw_question) in questions {
        let Some(question) = raw_question.as_object() else {
            return Err(format!("questions.{key} is not a question"));
        };
        let question_type = match question.get("type") {
            None | Some(Value::Null) => "",
            Some(Value::String(text)) => text.as_str(),
            Some(_) => return Err(format!("questions.{key} is not a question")),
        };
        let instructions = match question.get("instructions") {
            None | Some(Value::Null) => "",
            Some(Value::String(text)) => text.as_str(),
            Some(_) => return Err(format!("questions.{key} is not a question")),
        };
        let options = question
            .get("criteria")
            .or_else(|| question.get("choices"));
        let mut decision_question = Map::new();
        decision_question.insert("name".to_string(), Value::String(key.clone()));
        decision_question.insert(
            "instructions".to_string(),
            Value::String(instructions.to_string()),
        );
        match question_type {
            "noul" | "boolean" => {
                decision_question.insert(
                    "type".to_string(),
                    Value::String("predicate".to_string()),
                );
            }
            "choice" => {
                let (names, descriptions) = parse_criteria_of(options)
                    .map_err(|error| format!("questions.{key}: {error}"))?;
                let choices = names
                    .iter()
                    .zip(descriptions.iter())
                    .map(|(name, description)| {
                        let mut choice = Map::new();
                        choice.insert("value".to_string(), Value::String(name.clone()));
                        if !description.is_empty() {
                            choice.insert(
                                "description".to_string(),
                                Value::String(description.clone()),
                            );
                        }
                        Value::Object(choice)
                    })
                    .collect::<Vec<_>>();
                decision_question
                    .insert("type".to_string(), Value::String("choice".to_string()));
                decision_question.insert("choices".to_string(), Value::Array(choices));
            }
            "score" => {
                let (names, descriptions) = parse_criteria_of(options)
                    .map_err(|error| format!("questions.{key}: {error}"))?;
                let levels = names
                    .iter()
                    .zip(descriptions.iter())
                    .map(|(name, description)| {
                        let mut level = Map::new();
                        level.insert("label".to_string(), Value::String(name.clone()));
                        if !description.is_empty() {
                            level.insert(
                                "description".to_string(),
                                Value::String(description.clone()),
                            );
                        }
                        Value::Object(level)
                    })
                    .collect::<Vec<_>>();
                decision_question
                    .insert("type".to_string(), Value::String("score".to_string()));
                decision_question.insert("levels".to_string(), Value::Array(levels));
            }
            other => {
                return Err(format!(
                    "questions.{key} is a {other:?} question, which OpenAI's Decisions API has no counterpart for (it asks predicate, choice and score)"
                ));
            }
        }
        keys.push(key.clone());
        question_list.push(Value::Object(decision_question));
    }

    let mut out = Map::new();
    out.insert(
        "model".to_string(),
        object.get("model").cloned().unwrap_or(Value::Null),
    );
    out.insert("input".to_string(), input);
    out.insert("questions".to_string(), Value::Array(question_list));
    Ok((Value::Object(out), keys))
}

fn parse_criteria_of(options: Option<&Value>) -> Result<(Vec<String>, Vec<String>), String> {
    const NEITHER: &str = "its criteria are neither a list of names nor an object of them";
    let Some(options) = options else {
        return Err(NEITHER.to_string());
    };
    if let Value::Array(items) = options {
        if !items.is_empty() && items.iter().all(Value::is_string) {
            let names = items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect::<Vec<_>>();
            let descriptions = vec![String::new(); names.len()];
            return Ok((names, descriptions));
        }
    }
    if let Value::Object(entries) = options {
        if entries.is_empty() {
            return Err(NEITHER.to_string());
        }
        let mut names = Vec::with_capacity(entries.len());
        let mut descriptions = Vec::with_capacity(entries.len());
        for (name, value) in entries {
            names.push(name.clone());
            let description = match value {
                Value::Null => String::new(),
                Value::String(text) => text.clone(),
                other => serde_json::to_string(other)
                    .map_err(|error| format!("failed to compact criterion: {error}"))?,
            };
            descriptions.push(description);
        }
        return Ok((names, descriptions));
    }
    Err(NEITHER.to_string())
}

/// A Decisions answer as System One gives it: each answer under its
/// question's name (`keys`, the questions in the order asked), preserving
/// the model and usage's input and output tokens.
pub(super) fn decisions_to_system_one_response(
    body: &[u8],
    keys: &[String],
) -> Result<Vec<u8>, String> {
    let preview: String = String::from_utf8_lossy(body).chars().take(200).collect();
    let invalid_answer = || format!("the answer is not a Decisions answer: {preview}");
    let value: Value = serde_json::from_slice(body).map_err(|_| invalid_answer())?;
    let object = value.as_object().ok_or_else(invalid_answer)?;

    let model = match object.get("model") {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(_) => return Err(invalid_answer()),
    };
    let raw_answers = object
        .get("answers")
        .and_then(Value::as_array)
        .ok_or_else(invalid_answer)?;
    let (input_tokens, output_tokens) = match object.get("usage") {
        None | Some(Value::Null) => (0_i64, 0_i64),
        Some(Value::Object(usage)) => {
            let input = parse_json_int_field(usage.get("input_tokens"))
                .ok_or_else(invalid_answer)?;
            let output = parse_json_int_field(usage.get("output_tokens"))
                .ok_or_else(invalid_answer)?;
            (input, output)
        }
        Some(_) => return Err(invalid_answer()),
    };

    let mut answers = Map::new();
    let empty_answer = Map::new();
    for (index, raw_answer) in raw_answers.iter().enumerate() {
        // Go switches `null` array elements into a zero-value answer struct;
        // mirror that with an empty object so a null entry is a `{"type": ""}`
        // answer instead of failing the whole response.
        let answer_object = match raw_answer {
            Value::Null => &empty_answer,
            other => other.as_object().ok_or_else(invalid_answer)?,
        };
        let answer = parse_decisions_answer(answer_object).ok_or_else(invalid_answer)?;
        let name = match answer.name {
            Some(name) => name,
            None if index < keys.len() => keys[index].clone(),
            None => String::new(),
        };
        let answer_value = match answer.answer_type.as_str() {
            "predicate" => json!({
                "type": "noul",
                "noul": answer.probability,
            }),
            "choice" => {
                let mut probabilities = Map::new();
                for entry in &answer.probabilities {
                    probabilities.insert(
                        decisions_value_text(entry.value.as_ref()),
                        json!(entry.probability),
                    );
                }
                json!({
                    "type": "choice",
                    "choice": decisions_value_text(answer.choice.as_ref()),
                    "confidence": answer.confidence,
                    "probabilities": probabilities,
                })
            }
            "score" => {
                let mut probabilities = Map::new();
                for entry in &answer.probabilities {
                    probabilities.insert(entry.label.clone(), json!(entry.probability));
                }
                json!({
                    "type": "score",
                    "score": answer.score,
                    "confidence": answer.confidence,
                    "probabilities": probabilities,
                })
            }
            other => json!({"type": other}),
        };
        answers.insert(name, answer_value);
    }

    let result = json!({
        "model": model,
        "answers": answers,
        "usage": {
            "input_tokens": input_tokens,
            "output_tokens": output_tokens,
        },
    });
    serde_json::to_vec(&result)
        .map_err(|error| format!("failed to serialize System One response: {error}"))
}

struct DecisionsAnswerEntry {
    answer_type: String,
    name: Option<String>,
    probability: f64,
    choice: Option<Value>,
    score: f64,
    confidence: f64,
    probabilities: Vec<DecisionProbabilityEntry>,
}

struct DecisionProbabilityEntry {
    value: Option<Value>,
    label: String,
    probability: f64,
}

fn parse_decisions_answer(object: &Map<String, Value>) -> Option<DecisionsAnswerEntry> {
    let answer_type = match object.get("type") {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(_) => return None,
    };
    let name = match object.get("name") {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) => Some(text.clone()),
        Some(_) => return None,
    };
    let optional_number = |field: &str| -> Option<f64> {
        match object.get(field) {
            None | Some(Value::Null) => Some(0.0),
            Some(value) => value.as_f64(),
        }
    };
    let probability = optional_number("probability")?;
    let score = optional_number("score")?;
    let confidence = optional_number("confidence")?;
    let choice = object.get("choice").cloned();
    let mut probabilities = Vec::new();
    match object.get("probabilities") {
        None | Some(Value::Null) => {}
        Some(Value::Array(items)) => {
            for item in items {
                let entry = item.as_object()?;
                let value = entry.get("value").cloned();
                let label = match entry.get("label") {
                    None | Some(Value::Null) => String::new(),
                    Some(Value::String(text)) => text.clone(),
                    Some(_) => return None,
                };
                let probability = match entry.get("probability") {
                    None | Some(Value::Null) => 0.0,
                    Some(value) => value.as_f64()?,
                };
                probabilities.push(DecisionProbabilityEntry {
                    value,
                    label,
                    probability,
                });
            }
        }
        Some(_) => return None,
    }
    Some(DecisionsAnswerEntry {
        answer_type,
        name,
        probability,
        choice,
        score,
        confidence,
        probabilities,
    })
}

fn decisions_value_text(value: Option<&Value>) -> String {
    match value {
        None => String::new(),
        Some(Value::Null) => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(other) => serde_json::to_string(other).unwrap_or_default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_one_shaped_body_detection() {
        assert!(is_system_one_shaped_body(&json!({"state": "hello"})));
        assert!(is_system_one_shaped_body(&json!({"questions": {"a": {}}})));
        assert!(is_system_one_shaped_body(&json!({
            "state": "hello",
            "questions": [],
        })));
        assert!(!is_system_one_shaped_body(&json!({
            "input": "hello",
            "questions": {"a": {}},
        })));
        assert!(!is_system_one_shaped_body(&json!({"model": "x"})));
        assert!(!is_system_one_shaped_body(&json!({"questions": []})));
        assert!(!is_system_one_shaped_body(&json!({
            "input": "hello",
            "state": "hello",
        })));
    }

    #[test]
    fn decisions_request_becomes_a_system_one_request() {
        let body = json!({
            "model": "decider",
            "input": "is this safe?",
            "prompt_cache_key": "cache-1",
            "questions": [
                {
                    "type": "predicate",
                    "name": "safe",
                    "instructions": [{"type": "input_text", "text": "is it safe"}],
                },
                {
                    "type": "choice",
                    "instructions": "pick one",
                    "choices": [
                        {"value": "yes", "description": "it is"},
                        {"value": false},
                    ],
                },
                {
                    "type": "score",
                    "instructions": "how sure",
                    "levels": [
                        {"label": "low"},
                        {"label": "high", "description": "very sure"},
                    ],
                },
            ],
        });
        let (out, specs) =
            decisions_to_system_one_request(&body, "decider", false).unwrap();
        assert_eq!(out["model"], "decider");
        assert_eq!(out["state"], "is this safe?");
        assert!(out.get("images").is_none());
        assert_eq!(out["questions"]["safe"]["type"], "noul");
        assert_eq!(
            out["questions"]["safe"]["instructions"],
            "is it safe"
        );

        // The unnamed choice question is named question_2 (index + 1), and
        // the unnamed score question question_3.
        assert_eq!(out["questions"]["question_2"]["type"], "choice");
        assert_eq!(
            out["questions"]["question_2"]["criteria"],
            json!({"yes": "it is", "false": null})
        );
        assert_eq!(out["questions"]["question_3"]["type"], "score");
        assert_eq!(
            out["questions"]["question_3"]["criteria"],
            json!(["low", "high: very sure"])
        );

        assert_eq!(specs.len(), 3);
        assert_eq!(specs[0].name.as_deref(), Some("safe"));
        assert_eq!(specs[0].key, "safe");
        assert_eq!(specs[1].name, None);
        assert_eq!(specs[1].key, "question_2");
        assert_eq!(specs[1].order, vec!["yes".to_string(), "false".to_string()]);
        assert_eq!(specs[1].values.get("yes"), Some(&json!("yes")));
        assert_eq!(specs[1].values.get("false"), Some(&json!(false)));
        assert_eq!(specs[2].order, vec!["low".to_string(), "high".to_string()]);
    }

    #[test]
    fn unnamed_question_names_avoid_explicit_names() {
        let body = json!({
            "model": "decider",
            "input": "x",
            "questions": [
                {"type": "predicate", "name": "question_2", "instructions": "a"},
                {"type": "predicate", "instructions": "b"},
                {"type": "predicate", "instructions": "c"},
            ],
        });
        let (out, specs) =
            decisions_to_system_one_request(&body, "decider", false).unwrap();
        assert_eq!(specs[0].key, "question_2");
        // index 1 starts at question_2 (taken) then question_3.
        assert_eq!(specs[1].key, "question_3");
        assert_eq!(specs[2].key, "question_4");
        assert!(out["questions"].get("question_3").is_some());
    }

    #[test]
    fn decisions_messages_become_a_system_one_state() {
        let body = json!({
            "model": "decider",
            "input": [
                {
                    "type": "message",
                    "role": "user",
                    "content": [
                        {"type": "input_text", "text": "hello"},
                        {"type": "input_image", "image_url": "data:image/png;base64,AAAA"},
                    ],
                },
                {
                    "role": "assistant",
                    "content": [
                        {"type": "output_text", "text": "hi"},
                        {"type": "refusal", "refusal": "no"},
                    ],
                },
            ],
            "questions": [{"type": "predicate", "name": "ok", "instructions": "ok?"}],
        });
        let (out, _) =
            decisions_to_system_one_request(&body, "decider", true).unwrap();
        assert_eq!(
            out["state"],
            json!({
                "messages": [
                    {
                        "role": "user",
                        "content": "hello",
                    },
                    {
                        "role": "assistant",
                        "content": "hi",
                        "refusal": "no",
                    },
                ]
            })
        );
        assert_eq!(
            out["images"],
            json!(["data:image/png;base64,AAAA"])
        );

        let error =
            decisions_to_system_one_request(&body, "decider", false).unwrap_err();
        assert!(error.contains("which decider can't take"));
    }

    #[test]
    fn decisions_refuse_untranslatable_parts_and_fields() {
        let request = |body: Value| {
            decisions_to_system_one_request(&body, "decider", false).unwrap_err()
        };
        let questions = json!([{"type": "predicate", "name": "q", "instructions": "ok?"}]);

        let error = request(json!({
            "model": "decider",
            "input": "x",
            "tools": [],
            "questions": questions,
        }));
        assert!(error.contains("\"tools\" has no counterpart"));

        let error = request(json!({
            "model": "decider",
            "input": [{"type": "function_call_output", "role": "user"}],
            "questions": questions,
        }));
        assert!(error.contains("input[0] is a function_call_output"));

        let error = request(json!({
            "model": "decider",
            "input": [{"role": "user", "content": [{"type": "input_image", "image_url": "https://example.com/a.png"}]}],
            "questions": questions,
        }));
        assert!(error.contains("which decider can't take"));

        let error = request(json!({
            "model": "decider",
            "input": "x",
            "questions": [{"type": "predicate", "name": "q", "instructions": [{"type": "input_image", "image_url": "data:image/png;base64,AAAA"}]}],
        }));
        assert!(error.contains("no counterpart for in a question's instructions"));

        let error = request(json!({
            "model": "decider",
            "input": "x",
            "questions": [{"type": "predicate", "name": "q", "instructions": [{"type": "refusal", "refusal": "no"}]}],
        }));
        assert!(error.contains("refusal part"));

        let error = request(json!({
            "model": "decider",
            "input": [{"role": "user", "content": "x"}],
            "questions": [
                {"type": "predicate", "name": "q", "instructions": "ok?"},
                {"type": "predicate", "name": "q", "instructions": "ok?"},
            ],
        }));
        assert!(error.contains("two questions are named"));

        let error = request(json!({
            "model": "decider",
            "input": "x",
            "questions": [{"type": "unknown", "name": "q", "instructions": "ok?"}],
        }));
        assert!(error.contains("no counterpart for"));

        let error = request(json!({
            "model": "decider",
            "input": "x",
            "questions": [{"type": "choice", "name": "q", "instructions": "ok?", "choices": [{"value": 1}]}],
        }));
        assert!(error.contains("neither a string nor a boolean"));

        let error = request(json!({
            "model": "decider",
            "input": "x",
            "questions": [{"type": "choice", "name": "q", "instructions": "ok?", "choices": [{"value": "true"}, {"value": true}]}],
        }));
        assert!(error.contains("is there twice"));

        let error = request(json!({
            "model": "decider",
            "input": "x",
            "questions": [],
        }));
        assert!(error.contains("\"questions\" is a list of 1 to 400 questions"));
    }

    #[test]
    fn decisions_input_json_and_image_urls_translate() {
        let body = json!({
            "model": "decider",
            "input": [{
                "role": "user",
                "content": [
                    {"type": "input_json", "data": {"a": 1}},
                    {"type": "input_image", "image_url": {"url": "data:image/jpeg;base64,BBBB"}},
                ],
            }],
            "questions": [{"type": "predicate", "name": "q", "instructions": "ok?"}],
        });
        let (out, _) =
            decisions_to_system_one_request(&body, "decider", true).unwrap();
        assert_eq!(
            out["state"],
            json!({"messages": [{"role": "user", "content": "{\"a\":1}"}]})
        );
        assert_eq!(out["images"], json!(["data:image/jpeg;base64,BBBB"]));
        // Only data: URLs are accepted.
        let mut remote = body.clone();
        remote["input"][0]["content"][1]["image_url"] = json!("https://example.com/x.png");
        let error = decisions_to_system_one_request(&remote, "decider", true).unwrap_err();
        assert!(error.contains("data: URL"));
    }

    #[test]
    fn system_one_response_becomes_decisions_answers_in_order() {
        let request_body = json!({
            "model": "decider",
            "input": "x",
            "questions": [
                {"type": "predicate", "name": "p", "instructions": "p?"},
                {"type": "choice", "name": "c", "instructions": "c?",
                 "choices": [{"value": "yes"}, {"value": false}]},
                {"type": "score", "name": "s", "instructions": "s?",
                 "levels": [{"label": "low"}, {"label": "high"}]},
                {"type": "predicate", "name": "missing", "instructions": "m?"},
            ],
        });
        let (_, specs) = decisions_to_system_one_request(&request_body, "decider", false).unwrap();
        let response = json!({
            "model": "system-one-model",
            "answers": {
                "p": {"noul": 0.8},
                "c": {"choice": false, "probabilities": {"yes": 0.25, "false": 0.75}},
                "s": {"score": 1.0, "probabilities": {"0": 0.25, "high": 0.75}},
                "missing": "not an object",
            },
            "usage": {"input_tokens": 10, "output_tokens": 5},
        });
        let bytes = system_one_to_decisions_response(
            serde_json::to_vec(&response).unwrap().as_slice(),
            &specs,
            "requested-model",
        )
        .unwrap();
        let out: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(out["model"], "system-one-model");
        assert_eq!(out["usage"]["input_tokens"], 10);
        assert_eq!(out["usage"]["output_tokens"], 5);
        assert_eq!(
            out["usage"]["input_tokens_details"],
            json!({"cached_tokens": 0, "cache_write_tokens": 0})
        );
        assert_eq!(
            out["usage"]["output_tokens_details"],
            json!({"reasoning_tokens": 0})
        );
        assert_eq!(out["usage"]["total_tokens"], 15);

        let answers = out["answers"].as_array().unwrap();
        assert_eq!(answers.len(), 4);
        assert_eq!(
            answers[0],
            json!({"type": "predicate", "name": "p", "probability": 0.8})
        );
        assert_eq!(
            answers[1],
            json!({
                "type": "choice",
                "name": "c",
                "choice": false,
                "confidence": 0.5,
                "probabilities": [
                    {"value": "yes", "probability": 0.25},
                    {"value": false, "probability": 0.75},
                ],
            })
        );
        assert_eq!(
            answers[2],
            json!({
                "type": "score",
                "name": "s",
                "score": 1.0,
                "confidence": 0.5,
                "probabilities": [
                    {"label": "low", "value": 0, "probability": 0.25},
                    {"label": "high", "value": 1, "probability": 0.75},
                ],
            })
        );
        assert_eq!(
            answers[3],
            json!({"type": "refusal", "name": "missing"})
        );
    }

    #[test]
    fn system_one_response_falls_back_to_the_requested_model_and_checks_choice() {
        let (_, specs) = decisions_to_system_one_request(
            &json!({
                "model": "decider",
                "input": "x",
                "questions": [{"type": "choice", "name": "c", "instructions": "c?",
                               "choices": [{"value": "yes"}]}],
            }),
            "decider",
            false,
        )
        .unwrap();
        let bytes = system_one_to_decisions_response(
            br#"{"answers": {"c": {"choice": "maybe"}}}"#,
            &specs,
            "requested-model",
        )
        .unwrap_err();
        assert!(bytes.contains("which is none of its choices"));

        let bytes = system_one_to_decisions_response(
            br#"{"answers": {"c": {"choice": "yes"}}}"#,
            &specs,
            "requested-model",
        )
        .unwrap();
        let out: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(out["model"], "requested-model");
        assert_eq!(out["answers"][0]["choice"], "yes");
        // No probabilities -> one choice, confidence 1.
        assert_eq!(out["answers"][0]["confidence"], 1.0);
        assert!(system_one_to_decisions_response(b"not json", &specs, "m").is_err());
        assert!(system_one_to_decisions_response(b"{}", &specs, "m").is_err());
    }

    #[test]
    fn system_one_request_becomes_a_decisions_request() {
        let body = json!({
            "model": "gpt-6-luna",
            "state": "is this safe?",
            "questions": {
                "safe": {"type": "noul", "instructions": "safe?"},
                "kind": {"type": "choice", "instructions": "which?",
                         "criteria": {"a": "first", "b": null}},
                "rank": {"type": "score", "instructions": "how?",
                         "criteria": ["low", "high"]},
            },
        });
        let (out, keys) = system_one_to_decisions_request(&body).unwrap();
        assert_eq!(keys, vec!["safe".to_string(), "kind".to_string(), "rank".to_string()]);
        assert_eq!(out["model"], "gpt-6-luna");
        assert_eq!(out["input"], "is this safe?");
        let questions = out["questions"].as_array().unwrap();
        assert_eq!(
            questions[0],
            json!({"name": "safe", "instructions": "safe?", "type": "predicate"})
        );
        assert_eq!(
            questions[1],
            json!({
                "name": "kind",
                "instructions": "which?",
                "type": "choice",
                "choices": [
                    {"value": "a", "description": "first"},
                    {"value": "b"},
                ],
            })
        );
        assert_eq!(
            questions[2],
            json!({
                "name": "rank",
                "instructions": "how?",
                "type": "score",
                "levels": [
                    {"label": "low"},
                    {"label": "high"},
                ],
            })
        );
    }

    #[test]
    fn system_one_state_and_images_combine_into_a_message_input() {
        let body = json!({
            "model": "gpt-6-luna",
            "state": {"a": 1, "b": [2]},
            "images": ["data:image/png;base64,AAAA", "https://example.com/a.png"],
            "questions": {"q": {"type": "boolean", "instructions": "ok?"}},
        });
        let (out, _) = system_one_to_decisions_request(&body).unwrap();
        assert_eq!(
            out["input"],
            json!([{
                "type": "message",
                "role": "user",
                "content": [
                    {"type": "input_json", "data": {"a": 1, "b": [2]}},
                    {"type": "input_image", "image_url": "data:image/png;base64,AAAA"},
                    {"type": "input_image", "image_url": "https://example.com/a.png"},
                ],
            }])
        );
        assert_eq!(out["questions"][0]["type"], "predicate");

        // A list of state texts falls back to compact JSON text.
        let body = json!({
            "model": "gpt-6-luna",
            "state": ["plain", {"a": 1}],
            "questions": {"q": {"type": "boolean", "instructions": "ok?"}},
        });
        let (out, _) = system_one_to_decisions_request(&body).unwrap();
        let content = &out["input"][0]["content"][0];
        assert_eq!(content["type"], "input_text");
        assert_eq!(content["text"], r#"["plain",{"a":1}]"#);

        // A non-empty state string without images is passed as the bare input.
        let body = json!({
            "model": "gpt-6-luna",
            "state": "hello",
            "questions": {"q": {"type": "boolean", "instructions": "ok?"}},
        });
        let (out, _) = system_one_to_decisions_request(&body).unwrap();
        assert_eq!(out["input"], "hello");
    }

    #[test]
    fn system_one_requests_refuse_untranslatable_inputs() {
        let error = system_one_to_decisions_request(&json!({
            "model": "gpt-6-luna",
            "state": "x",
            "questions": {"q": {"type": "boolean", "instructions": "ok?"}},
            "mystery": true,
        }))
        .unwrap_err();
        assert!(error.contains("\"mystery\" has no counterpart"));

        let error = system_one_to_decisions_request(&json!({
            "model": "gpt-6-luna",
            "questions": {"q": {"type": "boolean", "instructions": "ok?"}},
        }))
        .unwrap_err();
        assert!(error.contains("a System One request with no state"));

        let error = system_one_to_decisions_request(&json!({
            "model": "gpt-6-luna",
            "state": "x",
            "images": "nope",
            "questions": {"q": {"type": "boolean", "instructions": "ok?"}},
        }))
        .unwrap_err();
        assert!(error.contains("\"images\" is a list of image URLs"));

        let error = system_one_to_decisions_request(&json!({
            "model": "gpt-6-luna",
            "state": "x",
            "questions": {},
        }))
        .unwrap_err();
        assert!(error.contains("\"questions\" is an object of questions by name"));

        let error = system_one_to_decisions_request(&json!({
            "model": "gpt-6-luna",
            "state": "x",
            "questions": {"q": {"type": "weird", "instructions": "ok?"}},
        }))
        .unwrap_err();
        assert!(error.contains("no counterpart for"));

        let error = system_one_to_decisions_request(&json!({
            "model": "gpt-6-luna",
            "state": "x",
            "questions": {"q": {"type": "choice", "instructions": "ok?"}},
        }))
        .unwrap_err();
        assert!(error.contains("its criteria are neither a list of names nor an object of them"));

        let error = system_one_to_decisions_request(&json!({
            "model": "gpt-6-luna",
            "state": "x",
            "questions": {"q": {"type": "choice", "instructions": "ok?", "choices": [1, 2]}},
        }))
        .unwrap_err();
        assert!(error.contains("its criteria are neither a list of names nor an object of them"));
    }

    #[test]
    fn decisions_response_becomes_a_system_one_response() {
        let body = json!({
            "model": "gpt-6-luna",
            "answers": [
                {"type": "predicate", "name": "p", "probability": 0.9},
                {"type": "choice", "choice": false, "confidence": 0.75,
                 "probabilities": [{"value": "yes", "probability": 0.25}, {"value": false, "probability": 0.75}]},
                {"type": "score", "score": 0.5, "confidence": 0.6,
                 "probabilities": [{"label": "low", "probability": 0.4}, {"label": "high", "probability": 0.6}]},
                {"type": "refusal"},
            ],
            "usage": {"input_tokens": 7, "output_tokens": 3},
        });
        let bytes = decisions_to_system_one_response(
            &serde_json::to_vec(&body).unwrap(),
            &["p".to_string(), "c".to_string(), "s".to_string(), "r".to_string()],
        )
        .unwrap();
        let out: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(out["model"], "gpt-6-luna");
        assert_eq!(out["usage"], json!({"input_tokens": 7, "output_tokens": 3}));
        assert_eq!(out["answers"]["p"], json!({"type": "noul", "noul": 0.9}));
        assert_eq!(
            out["answers"]["c"],
            json!({
                "type": "choice",
                "choice": "false",
                "confidence": 0.75,
                "probabilities": {"yes": 0.25, "false": 0.75},
            })
        );
        assert_eq!(
            out["answers"]["s"],
            json!({
                "type": "score",
                "score": 0.5,
                "confidence": 0.6,
                "probabilities": {"low": 0.4, "high": 0.6},
            })
        );
        // An answer without a name falls back to the question at its index.
        assert_eq!(out["answers"]["r"], json!({"type": "refusal"}));
    }

    #[test]
    fn decisions_response_requires_an_answers_array() {
        assert!(decisions_to_system_one_response(b"not json", &[]).is_err());
        assert!(decisions_to_system_one_response(br#"{"model": "x"}"#, &[]).is_err());
        assert!(decisions_to_system_one_response(
            br#"{"model": "x", "answers": null}"#,
            &[]
        )
        .is_err());
        assert!(decisions_to_system_one_response(
            br#"{"model": "x", "answers": [], "usage": {"input_tokens": "bad"}}"#,
            &[]
        )
        .is_err());
    }

    #[test]
    fn decisions_null_answers_and_values_become_zero_values() {
        assert_eq!(decisions_value_text(Some(&Value::Null)), "");
        assert_eq!(decisions_value_text(None), "");
        assert_eq!(decisions_value_text(Some(&json!("text"))), "text");
        assert_eq!(decisions_value_text(Some(&json!(false))), "false");

        let body = json!({
            "model": "gpt-6-luna",
            "answers": [
                null,
                {
                    "type": "choice",
                    "choice": null,
                    "confidence": 0.75,
                    "probabilities": [
                        {"value": null, "probability": 0.25},
                        {"value": false, "probability": 0.75},
                    ],
                },
            ],
            "usage": {"input_tokens": 4, "output_tokens": 2},
        });
        let bytes = decisions_to_system_one_response(
            &serde_json::to_vec(&body).unwrap(),
            &["first".to_string(), "second".to_string()],
        )
        .unwrap();
        let out: Value = serde_json::from_slice(&bytes).unwrap();
        // A null answer behaves like Go's zero-value answer struct and is
        // stored under the question at that index with an empty type.
        assert_eq!(out["answers"]["first"], json!({"type": ""}));
        // null choice and null probability value render as empty strings,
        // matching Go's `text(json.RawMessage)`.
        assert_eq!(
            out["answers"]["second"],
            json!({
                "type": "choice",
                "choice": "",
                "confidence": 0.75,
                "probabilities": {"": 0.25, "false": 0.75},
            })
        );
        assert_eq!(out["usage"], json!({"input_tokens": 4, "output_tokens": 2}));
    }
}
