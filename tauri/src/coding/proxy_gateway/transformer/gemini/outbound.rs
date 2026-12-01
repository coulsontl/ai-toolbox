use super::super::error::ProtocolConversionError;
use super::super::llm::{Request, Response};
use super::super::traits::OutboundTransformer;
use super::super::types::AiProtocol;
use super::convert::{gemini_response_to_llm, llm_request_to_gemini};
use serde_json::Value;

pub struct GeminiOutbound;

impl OutboundTransformer for GeminiOutbound {
    fn protocol(&self) -> AiProtocol {
        AiProtocol::GeminiNative
    }

    fn request_from_llm(&self, request: Request) -> Result<Value, ProtocolConversionError> {
        let body = llm_request_to_gemini(request);
        // Gemini requires at least one user or model turn; system/developer
        // messages only become `systemInstruction`, so a system-only request
        // would otherwise reach upstream with empty `contents` (AxonHub
        // 8cda48f7).
        let has_turns = body
            .get("contents")
            .and_then(Value::as_array)
            .is_some_and(|contents| !contents.is_empty());
        if !has_turns {
            return Err(ProtocolConversionError::Transform(
                "Gemini contents must contain at least one user or model turn; system and developer messages are converted to systemInstruction".to_string(),
            ));
        }
        Ok(body)
    }

    fn response_to_llm(&self, body: Value) -> Result<Response, ProtocolConversionError> {
        Ok(gemini_response_to_llm(body))
    }

    fn error_to_llm(&self, error: Value) -> Value {
        error
    }
}
