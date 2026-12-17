//! Rectifiers for upstream Responses rejections.
//!
//! `opaque_state` owns the detection and rewriting of encrypted-state
//! rejections; `compaction_tool_choice` owns the summarization-turn
//! `tool_choice` retry; `optional_sampling_param` owns the single retry
//! without a rejected optional sampling parameter. All are pure body/error
//! transformations called from `upstream` right before a retry is sent.

mod compaction_tool_choice;
mod opaque_state;
mod optional_sampling_param;

pub(in crate::coding::proxy_gateway::runtime) use compaction_tool_choice::{
    build_compaction_tool_choice_retry_body, should_attempt_compaction_tool_choice_rectifier,
};
pub(in crate::coding::proxy_gateway::runtime) use opaque_state::*;
pub(in crate::coding::proxy_gateway::runtime) use optional_sampling_param::{
    rejected_optional_sampling_param, strip_optional_sampling_param,
};
