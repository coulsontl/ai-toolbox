use super::anthropic::{AnthropicInbound, AnthropicOutbound};
use super::error::ProtocolConversionError;
use super::gemini::{
    extract_gemini_tool_schema_hints, gemini_response_to_llm_with_hints, GeminiInbound,
    GeminiOutbound, GeminiToolSchemaHint,
};
use super::llm::estimate_prompt_tokens;
use super::openai::chat::{
    validate_chat_response_for_responses, OpenAiChatInbound, OpenAiChatOutbound,
};
use super::openai::codex_tools::{
    apply_codex_tool_context_to_chat_request, build_codex_tool_context_from_request,
    build_namespace_tool_context_from_request, request_requires_codex_tool_context,
    rewrite_response_with_codex_tool_context, rewrite_responses_request_for_anthropic_context,
    rewrite_responses_request_for_chat_context, rewrite_responses_request_for_namespace_context,
    rewrite_responses_tool_choice_for_codex_context, validate_responses_namespace_tool_names,
    CodexToolContext,
};
use super::openai::responses::{
    llm_request_to_responses_compact, llm_response_to_responses_compact,
    responses_compact_request_to_llm, responses_compact_response_to_llm, OpenAiResponsesInbound,
    OpenAiResponsesOutbound,
};
use super::stream::StreamKernel;
use super::traits::{InboundTransformer, OutboundTransformer};
use super::types::{AiProtocol, ConversionRoute};
use futures_util::{stream, Stream, StreamExt};
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::pin::Pin;

pub type ConversionByteStream =
    Pin<Box<dyn Stream<Item = Result<Vec<u8>, String>> + Send + 'static>>;

#[derive(Debug, Clone, Default)]
pub struct ConversionContext {
    pub codex_tool_context: Option<CodexToolContext>,
    /// Client-visible prompt estimate for an Anthropic `message_start` when
    /// this turn was requested by an Anthropic client but converted to another
    /// upstream protocol. Upstream usage stays authoritative in the final
    /// `message_delta`, and the usage collector does not record this value.
    pub estimated_prompt_tokens: Option<u64>,
    /// Source request tool input-schema hints for rectifying Gemini tool calls
    /// on the response path of any non-Gemini -> Gemini conversion.
    pub gemini_tool_schema_hints: HashMap<String, GeminiToolSchemaHint>,
}

impl ConversionContext {
    pub fn is_empty(&self) -> bool {
        self.estimated_prompt_tokens.is_none()
            && self.gemini_tool_schema_hints.is_empty()
            && self
                .codex_tool_context
                .as_ref()
                .map(CodexToolContext::is_empty)
                .unwrap_or(true)
    }
}

pub fn convert_request_body(
    route: ConversionRoute,
    body: &[u8],
) -> Result<Vec<u8>, ProtocolConversionError> {
    if route.identity() {
        return Ok(body.to_vec());
    }
    let value = serde_json::from_slice::<Value>(body)
        .map_err(|error| ProtocolConversionError::InvalidJson(error.to_string()))?;
    let converted = convert_request_value(route, value)?;
    serde_json::to_vec(&converted)
        .map_err(|error| ProtocolConversionError::Transform(error.to_string()))
}

pub struct ConvertedRequestBody {
    pub body: Vec<u8>,
    pub context: ConversionContext,
}

pub fn convert_responses_compact_request_body_to_target(
    target: AiProtocol,
    body: &[u8],
) -> Result<ConvertedRequestBody, ProtocolConversionError> {
    let value = serde_json::from_slice::<Value>(body)
        .map_err(|error| ProtocolConversionError::InvalidJson(error.to_string()))?;
    let (converted, context) = convert_responses_compact_request_value_to_target(target, value)?;
    let body = serde_json::to_vec(&converted)
        .map_err(|error| ProtocolConversionError::Transform(error.to_string()))?;
    Ok(ConvertedRequestBody { body, context })
}

pub fn convert_responses_compact_request_value_to_target(
    target: AiProtocol,
    value: Value,
) -> Result<(Value, ConversionContext), ProtocolConversionError> {
    if target == AiProtocol::OpenAiResponses {
        let request = responses_compact_request_to_llm(value);
        return Ok((
            llm_request_to_responses_compact(request),
            ConversionContext::default(),
        ));
    }

    validate_responses_namespace_tool_names(&value)?;

    if target == AiProtocol::OpenAiChat {
        let codex_tool_context = build_codex_tool_context_from_request(&value)?;
        let request_for_chat =
            rewrite_responses_request_for_chat_context(value.clone(), &codex_tool_context);
        let request = responses_compact_request_to_llm(request_for_chat);
        let mut converted = outbound_transformer(target).request_from_llm(request)?;
        apply_codex_tool_context_to_chat_request(&mut converted, &value, &codex_tool_context);
        let context = (!codex_tool_context.is_empty()).then_some(codex_tool_context);
        return Ok((
            converted,
            ConversionContext {
                codex_tool_context: context,
                ..ConversionContext::default()
            },
        ));
    }

    let namespace_tool_context = build_namespace_tool_context_from_request(&value)?;
    let request_value =
        rewrite_responses_request_for_namespace_context(value, &namespace_tool_context);
    let request = responses_compact_request_to_llm(request_value);
    let converted = outbound_transformer(target).request_from_llm(request)?;
    let context = (!namespace_tool_context.is_empty()).then_some(namespace_tool_context);
    Ok((
        converted,
        ConversionContext {
            codex_tool_context: context,
            ..ConversionContext::default()
        },
    ))
}

pub fn convert_target_response_body_to_responses_compact(
    source: AiProtocol,
    body: &[u8],
    context: Option<&ConversionContext>,
) -> Result<Vec<u8>, ProtocolConversionError> {
    let value = serde_json::from_slice::<Value>(body)
        .map_err(|error| ProtocolConversionError::InvalidJson(error.to_string()))?;
    let converted = convert_target_response_value_to_responses_compact(source, value, context)?;
    serde_json::to_vec(&converted)
        .map_err(|error| ProtocolConversionError::Transform(error.to_string()))
}

pub fn convert_target_response_value_to_responses_compact(
    source: AiProtocol,
    value: Value,
    context: Option<&ConversionContext>,
) -> Result<Value, ProtocolConversionError> {
    let response = if source == AiProtocol::OpenAiResponses {
        responses_compact_response_to_llm(value)
    } else {
        outbound_transformer(source).response_to_llm(value)?
    };
    let mut converted = llm_response_to_responses_compact(response);
    if let Some(codex_tool_context) = context.and_then(|context| {
        context
            .codex_tool_context
            .as_ref()
            .filter(|tool_context| !tool_context.is_empty())
    }) {
        rewrite_response_with_codex_tool_context(&mut converted, codex_tool_context);
    }
    Ok(converted)
}

pub fn convert_request_body_with_context(
    route: ConversionRoute,
    body: &[u8],
) -> Result<ConvertedRequestBody, ProtocolConversionError> {
    if route.identity() {
        return Ok(ConvertedRequestBody {
            body: body.to_vec(),
            context: ConversionContext::default(),
        });
    }
    let value = serde_json::from_slice::<Value>(body)
        .map_err(|error| ProtocolConversionError::InvalidJson(error.to_string()))?;
    let (converted, context) = convert_request_value_with_context(route, value)?;
    let body = serde_json::to_vec(&converted)
        .map_err(|error| ProtocolConversionError::Transform(error.to_string()))?;
    Ok(ConvertedRequestBody { body, context })
}

pub fn convert_response_body(
    route: ConversionRoute,
    body: &[u8],
) -> Result<Vec<u8>, ProtocolConversionError> {
    if route.identity() {
        return Ok(body.to_vec());
    }
    let value = serde_json::from_slice::<Value>(body)
        .map_err(|error| ProtocolConversionError::InvalidJson(error.to_string()))?;
    let converted = convert_response_value(route, value)?;
    serde_json::to_vec(&converted)
        .map_err(|error| ProtocolConversionError::Transform(error.to_string()))
}

pub fn convert_response_body_with_context(
    route: ConversionRoute,
    body: &[u8],
    context: Option<&ConversionContext>,
) -> Result<Vec<u8>, ProtocolConversionError> {
    if route.identity() {
        return Ok(body.to_vec());
    }
    let value = serde_json::from_slice::<Value>(body)
        .map_err(|error| ProtocolConversionError::InvalidJson(error.to_string()))?;
    let converted = convert_response_value_with_context(route, value, context)?;
    serde_json::to_vec(&converted)
        .map_err(|error| ProtocolConversionError::Transform(error.to_string()))
}

pub fn convert_error_response_body(route: ConversionRoute, body: &[u8]) -> Vec<u8> {
    if route.identity() {
        return body.to_vec();
    }
    let Ok(value) = serde_json::from_slice::<Value>(body) else {
        return body.to_vec();
    };
    let normalized = outbound_transformer(route.source).error_to_llm(value);
    let converted = inbound_transformer(route.target).error_from_llm(normalized);
    serde_json::to_vec(&converted).unwrap_or_else(|_| body.to_vec())
}

pub fn convert_request_value(
    route: ConversionRoute,
    value: Value,
) -> Result<Value, ProtocolConversionError> {
    convert_request_value_with_context(route, value).map(|(converted, _)| converted)
}

pub fn convert_request_value_with_context(
    route: ConversionRoute,
    value: Value,
) -> Result<(Value, ConversionContext), ProtocolConversionError> {
    if route.identity() {
        return Ok((value, ConversionContext::default()));
    }
    if route.source == AiProtocol::OpenAiResponses
        && route.target == AiProtocol::OpenAiChat
        && request_requires_codex_tool_context(&value)
    {
        let codex_tool_context = build_codex_tool_context_from_request(&value)?;
        let request_for_chat =
            rewrite_responses_request_for_chat_context(value.clone(), &codex_tool_context);
        let request = inbound_transformer(route.source).request_to_llm(request_for_chat)?;
        let mut converted = outbound_transformer(route.target).request_from_llm(request)?;
        apply_codex_tool_context_to_chat_request(&mut converted, &value, &codex_tool_context);
        let context = (!codex_tool_context.is_empty()).then_some(codex_tool_context);
        return Ok((
            converted,
            ConversionContext {
                codex_tool_context: context,
                ..ConversionContext::default()
            },
        ));
    }
    if route.source == AiProtocol::OpenAiResponses && route.target == AiProtocol::AnthropicMessages
    {
        let codex_tool_context = build_codex_tool_context_from_request(&value)?;
        let request_for_anthropic =
            rewrite_responses_request_for_anthropic_context(value, &codex_tool_context);
        let request_for_anthropic = rewrite_responses_tool_choice_for_codex_context(
            request_for_anthropic,
            &codex_tool_context,
        );
        let mut request =
            inbound_transformer(route.source).request_to_llm(request_for_anthropic)?;
        if !codex_tool_context.is_empty() {
            request.tools = codex_tool_context.ir_tools();
        }
        let converted = outbound_transformer(route.target).request_from_llm(request)?;
        let context = (!codex_tool_context.is_empty()).then_some(codex_tool_context);
        return Ok((
            converted,
            ConversionContext {
                codex_tool_context: context,
                ..ConversionContext::default()
            },
        ));
    }
    if route.source == AiProtocol::OpenAiResponses {
        let gemini_tool_schema_hints = (route.target == AiProtocol::GeminiNative)
            .then(|| extract_gemini_tool_schema_hints(route.source, &value))
            .unwrap_or_default();
        let namespace_tool_context = build_namespace_tool_context_from_request(&value)?;
        let request_value =
            rewrite_responses_request_for_namespace_context(value, &namespace_tool_context);
        let request = inbound_transformer(route.source).request_to_llm(request_value)?;
        let converted = outbound_transformer(route.target).request_from_llm(request)?;
        let context = (!namespace_tool_context.is_empty()).then_some(namespace_tool_context);
        return Ok((
            converted,
            ConversionContext {
                codex_tool_context: context,
                gemini_tool_schema_hints,
                ..ConversionContext::default()
            },
        ));
    }
    let gemini_tool_schema_hints = (route.source != AiProtocol::GeminiNative
        && route.target == AiProtocol::GeminiNative)
        .then(|| extract_gemini_tool_schema_hints(route.source, &value))
        .unwrap_or_default();
    let request = inbound_transformer(route.source).request_to_llm(value)?;
    // An Anthropic client reads the prompt count from `message_start`, which is
    // written before an OpenAI-style upstream reports its trailing usage. The
    // estimate fills that frame; the final delta keeps the upstream's counts.
    let estimated_prompt_tokens = (route.source == AiProtocol::AnthropicMessages
        && route.target != AiProtocol::AnthropicMessages)
        .then(|| estimate_prompt_tokens(&request))
        .filter(|tokens| *tokens > 0);
    let converted = outbound_transformer(route.target).request_from_llm(request)?;
    Ok((
        converted,
        ConversionContext {
            estimated_prompt_tokens,
            gemini_tool_schema_hints,
            ..ConversionContext::default()
        },
    ))
}

pub fn convert_response_value(
    route: ConversionRoute,
    value: Value,
) -> Result<Value, ProtocolConversionError> {
    convert_response_value_with_context(route, value, None)
}

pub fn convert_response_value_with_context(
    route: ConversionRoute,
    value: Value,
    context: Option<&ConversionContext>,
) -> Result<Value, ProtocolConversionError> {
    if route.identity() {
        return Ok(value);
    }
    let response = if route.source == AiProtocol::GeminiNative {
        gemini_response_to_llm_with_hints(
            value,
            context.map(|context| &context.gemini_tool_schema_hints),
        )
    } else {
        outbound_transformer(route.source).response_to_llm(value)?
    };
    if route.source == AiProtocol::OpenAiChat && route.target == AiProtocol::OpenAiResponses {
        validate_chat_response_for_responses(&response)?;
    }
    let mut converted = inbound_transformer(route.target).response_from_llm(response)?;
    if route.target == AiProtocol::OpenAiResponses {
        if let Some(codex_tool_context) = context.and_then(|context| {
            context
                .codex_tool_context
                .as_ref()
                .filter(|tool_context| !tool_context.is_empty())
        }) {
            rewrite_response_with_codex_tool_context(&mut converted, codex_tool_context);
        }
    }
    Ok(converted)
}

/// Send each `content_block_stop` frame of a converted Anthropic SSE stream
/// together with the next frame instead of on its own.
///
/// OpenAI-style upstreams report usage only when the response completes, so a
/// converted stream can emit the last block's stop long before the terminal
/// `message_delta` carrying real usage. Holding stops until the next frame
/// keeps the stop right before `message_delta` (as in native Anthropic
/// streams) while earlier stops still flush as soon as the next block starts.
fn push_stream_output(
    target: AiProtocol,
    frame: Vec<u8>,
    held: &mut VecDeque<Vec<u8>>,
    pending: &mut VecDeque<Result<Vec<u8>, String>>,
) {
    if target == AiProtocol::AnthropicMessages
        && (frame.starts_with(b"event: content_block_stop\n")
            || frame.starts_with(b"event: content_block_stop\r\n"))
    {
        held.push_back(frame);
        return;
    }
    while let Some(stopped) = held.pop_front() {
        pending.push_back(Ok(stopped));
    }
    pending.push_back(Ok(frame));
}

fn drain_held_stream_output(
    held: &mut VecDeque<Vec<u8>>,
    pending: &mut VecDeque<Result<Vec<u8>, String>>,
) {
    while let Some(stopped) = held.pop_front() {
        pending.push_back(Ok(stopped));
    }
}

pub fn convert_sse_stream(
    route: ConversionRoute,
    inner: ConversionByteStream,
) -> ConversionByteStream {
    convert_sse_stream_with_context(route, inner, None)
}

pub fn convert_sse_stream_with_context(
    route: ConversionRoute,
    inner: ConversionByteStream,
    context: Option<ConversionContext>,
) -> ConversionByteStream {
    if route.identity() {
        return inner;
    }

    struct StreamState {
        inner: ConversionByteStream,
        kernel: StreamKernel,
        pending: VecDeque<Result<Vec<u8>, String>>,
        held_block_stops: VecDeque<Vec<u8>>,
        source_finished: bool,
    }

    let state = StreamState {
        inner,
        kernel: StreamKernel::with_context(route, context.unwrap_or_default()),
        pending: VecDeque::new(),
        held_block_stops: VecDeque::new(),
        source_finished: false,
    };
    let target = route.target;

    Box::pin(stream::unfold(state, move |mut state| async move {
        loop {
            if let Some(output) = state.pending.pop_front() {
                return Some((output, state));
            }
            if state.source_finished {
                return None;
            }
            match state.inner.next().await {
                Some(Ok(chunk)) => {
                    for output in state.kernel.push_chunk(&chunk) {
                        push_stream_output(
                            target,
                            output,
                            &mut state.held_block_stops,
                            &mut state.pending,
                        );
                    }
                }
                Some(Err(error)) => {
                    state.source_finished = true;
                    for output in state.kernel.fail(&error) {
                        push_stream_output(
                            target,
                            output,
                            &mut state.held_block_stops,
                            &mut state.pending,
                        );
                    }
                    drain_held_stream_output(&mut state.held_block_stops, &mut state.pending);
                }
                None => {
                    state.source_finished = true;
                    for output in state.kernel.finish() {
                        push_stream_output(
                            target,
                            output,
                            &mut state.held_block_stops,
                            &mut state.pending,
                        );
                    }
                    drain_held_stream_output(&mut state.held_block_stops, &mut state.pending);
                }
            }
        }
    }))
}

fn inbound_transformer(protocol: AiProtocol) -> Box<dyn InboundTransformer> {
    match protocol {
        AiProtocol::AnthropicMessages => Box::new(AnthropicInbound),
        AiProtocol::OpenAiChat => Box::new(OpenAiChatInbound),
        AiProtocol::OpenAiResponses => Box::new(OpenAiResponsesInbound),
        AiProtocol::GeminiNative => Box::new(GeminiInbound),
    }
}

fn outbound_transformer(protocol: AiProtocol) -> Box<dyn OutboundTransformer> {
    match protocol {
        AiProtocol::AnthropicMessages => Box::new(AnthropicOutbound),
        AiProtocol::OpenAiChat => Box::new(OpenAiChatOutbound),
        AiProtocol::OpenAiResponses => Box::new(OpenAiResponsesOutbound),
        AiProtocol::GeminiNative => Box::new(GeminiOutbound),
    }
}

#[cfg(test)]
#[path = "kernel_tests.rs"]
mod tests;
