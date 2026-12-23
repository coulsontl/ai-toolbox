pub const THINKING_BUDGET_MINIMAL: i64 = 1_024;
pub const THINKING_BUDGET_LOW: i64 = 4_096;
pub const THINKING_BUDGET_MEDIUM: i64 = 10_240;
pub const THINKING_BUDGET_HIGH: i64 = 32_768;

pub fn reasoning_effort_to_budget_tokens(effort: &str, max_tokens: Option<i64>) -> Option<i64> {
    match normalize_reasoning_effort(effort).as_deref() {
        Some("none") => Some(0),
        Some("minimal") => Some(THINKING_BUDGET_MINIMAL),
        Some("low") => Some(THINKING_BUDGET_LOW),
        Some("medium") => Some(THINKING_BUDGET_MEDIUM),
        Some("high") => Some(THINKING_BUDGET_HIGH),
        Some("xhigh" | "max" | "persistent") => Some(max_tokens.unwrap_or(THINKING_BUDGET_HIGH)),
        _ => None,
    }
}

pub fn budget_tokens_to_reasoning_effort(budget_tokens: i64) -> &'static str {
    if budget_tokens <= 0 {
        "none"
    } else if budget_tokens <= THINKING_BUDGET_MINIMAL {
        "minimal"
    } else if budget_tokens <= THINKING_BUDGET_LOW {
        "low"
    } else if budget_tokens <= THINKING_BUDGET_MEDIUM {
        "medium"
    } else if budget_tokens <= THINKING_BUDGET_HIGH {
        "high"
    } else {
        "xhigh"
    }
}

pub fn normalize_reasoning_effort(value: &str) -> Option<String> {
    let normalized = value.trim().to_ascii_lowercase().replace('-', "_");
    match normalized.as_str() {
        "none" | "off" | "disabled" => Some("none".to_string()),
        "minimal" | "min" => Some("minimal".to_string()),
        "low" => Some("low".to_string()),
        "medium" => Some("medium".to_string()),
        "high" => Some("high".to_string()),
        "xhigh" | "extra_high" => Some("xhigh".to_string()),
        // Codex's `ultra` tier is the highest reasoning level; clamp it to
        // Anthropic's highest accepted effort (`max`), matching cc-switch
        // `transform_codex_anthropic.rs`. `persistent` is Codex's long-task
        // tier and stays distinct in the IR so Responses targets can spell it
        // `disabled`; every other target maps it to its strongest tier.
        "max" | "ultra" => Some("max".to_string()),
        "persistent" => Some("persistent".to_string()),
        _ => None,
    }
}

/// How an Anthropic Messages target has to spell the thinking configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AnthropicThinkingPlan {
    /// `thinking: {type: "disabled"}` — the model accepts an explicit off switch.
    Disabled,
    /// Legacy manual thinking: `thinking: {type: "enabled", budget_tokens}`.
    Budget { budget_tokens: i64 },
    /// `thinking: {type: "adaptive"}` plus `output_config.effort`.
    Adaptive { effort: &'static str },
    /// Only `output_config.effort`, leaving `thinking` out of the request.
    /// The 5.x generation rejects `disabled`, and omitting the field is the one
    /// spelling every adaptive model accepts.
    EffortOnly { effort: &'static str },
}

/// Claude models that still require the legacy `enabled` + `budget_tokens`
/// pair, i.e. the 4.5 generation and older.
///
/// This is deliberately an allowlist of the *old* spellings: every Claude id
/// that is not listed here is treated as adaptive thinking. Claude 4.6 replaced
/// manual budgets with `thinking.type=adaptive` + `output_config.effort`, and
/// 4.7+ answer 400 to the legacy pair (issue #437). Keeping the list on the
/// legacy side means a newly released Claude model works without touching this
/// code. Non-Claude ids never reach this list: `uses_legacy_thinking_budget`
/// answers for them first.
const LEGACY_THINKING_BUDGET_MODEL_MARKERS: &[&str] = &[
    "claude-1",           // claude-instant-1, claude-1.x
    "claude-2",           // claude-2.0 / claude-2.1
    "claude-3",           // claude-3-7-sonnet, claude-3-5-haiku, ...
    "claude-instant",     // claude-instant-1.2
    "claude-opus-4-2025", // claude-opus-4-20250514 (the 4.0 release)
    "claude-opus-4-0",    // alias of claude-opus-4-20250514
    "claude-opus-4-1",
    "claude-opus-4-5",
    "claude-sonnet-4-2025", // claude-sonnet-4-20250514
    "claude-sonnet-4-0",
    "claude-sonnet-4-5",
    "claude-haiku-4-5",
];

/// Lowercases the id and folds the `.` / `_` spellings relays like to use
/// (`claude-sonnet-4.6`, `claude_opus_4_5`) onto the canonical hyphen form.
fn canonical_model_id(model: &str) -> String {
    model.trim().to_ascii_lowercase().replace(['.', '_'], "-")
}

/// Whether `model` names a Claude model.
///
/// Anthropic's own models enforce the signed thinking-history rules; non-Claude
/// `/anthropic` compatibility endpoints (DeepSeek/GLM/Kimi/MiMo) only imitate
/// the Messages API, so callers must not apply Claude-only constraints to them.
pub fn is_claude_model_id(model: &str) -> bool {
    canonical_model_id(model).contains("claude")
}

fn uses_legacy_thinking_budget(model: &str) -> bool {
    // Non-Claude models reach an Anthropic target through relays that imitate
    // the older Messages API (DeepSeek/GLM/Kimi `/anthropic` endpoints). They
    // are not part of the Claude generation split, so keep the long-standing
    // budget spelling rather than guessing that they accept `adaptive`.
    if !is_claude_model_id(model) {
        return true;
    }
    let normalized = canonical_model_id(model);
    LEGACY_THINKING_BUDGET_MODEL_MARKERS
        .iter()
        .any(|marker| normalized.contains(marker))
}

/// Translates an OpenAI-style reasoning effort into the thinking fields an
/// Anthropic Messages upstream expects for `model`.
///
/// `None` means the effort was not understood, so no thinking field is written
/// (the same silent skip the budget mapping always had).
pub fn anthropic_thinking_plan(
    model: &str,
    reasoning_effort: &str,
    max_tokens: i64,
) -> Option<AnthropicThinkingPlan> {
    let effort = normalize_reasoning_effort(reasoning_effort)?;
    if uses_legacy_thinking_budget(model) {
        if effort == "none" {
            return Some(AnthropicThinkingPlan::Disabled);
        }
        return reasoning_effort_to_budget_tokens(&effort, Some(max_tokens))
            .map(|budget_tokens| AnthropicThinkingPlan::Budget { budget_tokens });
    }

    // Asking for "no thinking" on an adaptive model can only lower the effort:
    // 5.x models reject `disabled`, and omitting `thinking` is accepted by all
    // of them (it means "adaptive", or "off" on 4.7/4.8).
    if effort == "none" {
        return Some(AnthropicThinkingPlan::EffortOnly { effort: "low" });
    }
    Some(AnthropicThinkingPlan::Adaptive {
        effort: adaptive_effort(&effort, supports_xhigh_effort(model)),
    })
}

/// Reserves half of the caller's output ceiling for the visible answer.
///
/// Anthropic requires `max_tokens > thinking.budget_tokens` and a thinking
/// budget of at least 1024 tokens. Clamping here (instead of raising
/// `max_tokens`) keeps an explicit ceiling intact; when the remaining budget
/// is below the floor, the only legal representation is disabled thinking.
pub fn clamp_anthropic_thinking_plan(
    plan: AnthropicThinkingPlan,
    max_tokens: i64,
) -> AnthropicThinkingPlan {
    match plan {
        AnthropicThinkingPlan::Budget { budget_tokens } => {
            let budget_tokens = budget_tokens.min(max_tokens / 2);
            if budget_tokens < THINKING_BUDGET_MINIMAL {
                AnthropicThinkingPlan::Disabled
            } else {
                AnthropicThinkingPlan::Budget { budget_tokens }
            }
        }
        other => other,
    }
}

/// Models that reject `thinking: {type: "disabled"}` at every effort level,
/// so a forced `tool_choice` cannot be combined with a legal thinking config.
pub fn anthropic_thinking_cannot_be_disabled(model: &str) -> bool {
    let normalized = canonical_model_id(model);
    [
        "fable-5",
        "mythos-5",
        "opus-5-5",
        "sonnet-5-5",
        "opus-5-6",
        "sonnet-5-6",
    ]
    .iter()
    .any(|marker| normalized.contains(marker))
}

/// Adaptive-only models that accept a replayed tool turn without a thinking
/// block (adaptive thinking may skip thinking before a tool call), so unsigned
/// tool history keeps adaptive thinking instead of having to disable it.
///
/// Mirrors cc-switch `accepts_unsigned_tool_history`: Opus 5.5 / 5.6, Sonnet
/// 5.5 / 5.6 and Fable 5.2 only; earlier Fable / Mythos generations keep
/// failing closed.
pub fn anthropic_accepts_unsigned_tool_history(model: &str) -> bool {
    let normalized = canonical_model_id(model);
    [
        "opus-5-5",
        "sonnet-5-5",
        "opus-5-6",
        "sonnet-5-6",
    ]
    .iter()
    .any(|marker| normalized.contains(marker))
        // `fable-5-2` is also a prefix of dated Fable 5 snapshots such as
        // `fable-5-20260609`, so require a non-digit after the minor version.
        || normalized
            .match_indices("fable-5-2")
            .any(|(at, needle)| {
                !normalized[at + needle.len()..].starts_with(|c: char| c.is_ascii_digit())
            })
}

/// Anthropic accepts `low`/`medium`/`high`/`xhigh`/`max`; `minimal` collapses
/// to `low`, and `xhigh`/`max` fall back to `high` on models that do not list
/// the levels above `high`. Codex's `persistent` is treated like `max`.
fn adaptive_effort(effort: &str, supports_xhigh: bool) -> &'static str {
    match effort {
        "medium" => "medium",
        "high" => "high",
        "xhigh" if supports_xhigh => "xhigh",
        "xhigh" => "high",
        "max" | "persistent" if supports_xhigh => "max",
        "max" | "persistent" => "high",
        _ => "low",
    }
}

/// Highest thinking effort an Anthropic Messages model accepts: `high` on the
/// 4.6 generation (which predates `xhigh`/`max`), `max` everywhere else.
pub fn strongest_anthropic_effort(model: &str) -> &'static str {
    adaptive_effort("max", supports_xhigh_effort(model))
}

/// Claude 4.6 is adaptive but predates the effort levels above `high`
/// (`xhigh`, `max`), and Codex defaults to `xhigh`, so this one pair needs an
/// explicit cap.
fn supports_xhigh_effort(model: &str) -> bool {
    let normalized = canonical_model_id(model);
    !(normalized.contains("claude-opus-4-6") || normalized.contains("claude-sonnet-4-6"))
}

#[cfg(test)]
mod thinking_plan_tests {
    use super::*;

    fn plan(model: &str, effort: &str) -> Option<AnthropicThinkingPlan> {
        anthropic_thinking_plan(model, effort, 64_000)
    }

    #[test]
    fn adaptive_models_never_get_a_legacy_thinking_pair() {
        for model in [
            "claude-opus-5-5",
            "claude-sonnet-5-5",
            "claude-fable-5-1",
            "claude-haiku-5-5",
            "claude-opus-4-7",
            // A Claude id that does not exist yet: new generations must work
            // without touching the legacy allowlist.
            "claude-opus-7-0",
        ] {
            assert_eq!(
                plan(model, "medium"),
                Some(AnthropicThinkingPlan::Adaptive { effort: "medium" }),
                "{model}"
            );
        }
    }

    #[test]
    fn pre_claude_3_ids_count_as_legacy() {
        for model in ["claude-instant-1.2", "claude-2.1", "claude-1.x"] {
            assert!(
                matches!(
                    plan(model, "high"),
                    Some(AnthropicThinkingPlan::Budget { .. })
                ),
                "{model}"
            );
        }
    }

    #[test]
    fn non_claude_relays_keep_the_budget_spelling() {
        // DeepSeek/GLM/Kimi expose Anthropic-compatible endpoints that imitate
        // the older Messages API; they must not receive `adaptive`.
        for model in [
            "deepseek-v4-pro",
            "glm-5.3",
            "kimi-k2.8",
            "some-private-alias",
        ] {
            assert!(
                matches!(
                    plan(model, "high"),
                    Some(AnthropicThinkingPlan::Budget { .. })
                ),
                "{model}"
            );
        }
    }

    #[test]
    fn no_thinking_on_an_adaptive_model_only_lowers_the_effort() {
        for model in ["claude-opus-5-5", "claude-opus-4-7", "claude-haiku-5-5"] {
            assert_eq!(
                plan(model, "none"),
                Some(AnthropicThinkingPlan::EffortOnly { effort: "low" }),
                "{model}"
            );
        }
    }

    #[test]
    fn xhigh_falls_back_on_models_that_do_not_list_it() {
        assert_eq!(
            plan("claude-opus-4-6", "xhigh"),
            Some(AnthropicThinkingPlan::Adaptive { effort: "high" })
        );
        assert_eq!(
            plan("claude-opus-4-7", "xhigh"),
            Some(AnthropicThinkingPlan::Adaptive { effort: "xhigh" })
        );
    }

    #[test]
    fn max_falls_back_like_xhigh_on_models_that_do_not_list_it() {
        // 4.6 predates the levels above `high` entirely, so `max` must cap to
        // `high` just like `xhigh` instead of being forwarded verbatim.
        assert_eq!(
            plan("claude-opus-4-6", "max"),
            Some(AnthropicThinkingPlan::Adaptive { effort: "high" })
        );
        assert_eq!(
            plan("claude-sonnet-4.6", "max"),
            Some(AnthropicThinkingPlan::Adaptive { effort: "high" })
        );
        assert_eq!(
            plan("claude-opus-4-7", "max"),
            Some(AnthropicThinkingPlan::Adaptive { effort: "max" })
        );
    }

    #[test]
    fn legacy_models_keep_the_budget_mapping() {
        assert_eq!(
            plan("claude-sonnet-4-5-20250929", "medium"),
            Some(AnthropicThinkingPlan::Budget {
                budget_tokens: 10_240
            })
        );
        assert_eq!(
            plan("claude-opus-4-5-20251101", "none"),
            Some(AnthropicThinkingPlan::Disabled)
        );
        assert_eq!(
            plan("claude-3-7-sonnet-latest", "low"),
            Some(AnthropicThinkingPlan::Budget {
                budget_tokens: 4_096
            })
        );
        // The 4.0-generation alias must stay on the budget spelling like the
        // dated form and its sonnet twin already do.
        assert!(matches!(
            plan("claude-opus-4-0", "high"),
            Some(AnthropicThinkingPlan::Budget { .. })
        ));
    }

    #[test]
    fn vendor_prefixed_ids_still_resolve_their_generation() {
        assert_eq!(
            plan("us.anthropic.claude-opus-4-7", "high"),
            Some(AnthropicThinkingPlan::Adaptive { effort: "high" })
        );
        assert_eq!(
            plan("gemini-claude-opus-4-5-thinking", "high"),
            Some(AnthropicThinkingPlan::Budget {
                budget_tokens: 32_768
            })
        );
    }

    /// `none` / `off` / `disabled` are the "no thinking" aliases for Chat and
    /// Anthropic sources. Responses source `disabled` is Codex's `persistent`
    /// tier and is normalized to `persistent` by the Responses inbound
    /// transformer, so it never reaches this helper as `disabled`.
    #[test]
    fn disabled_reasoning_effort_plans_like_none_on_legacy_and_adaptive_models() {
        for model in ["claude-sonnet-4-5-20250929", "claude-opus-5-5"] {
            assert_eq!(plan(model, "disabled"), plan(model, "none"), "{model}");
        }
        assert_eq!(
            plan("claude-sonnet-4-5-20250929", "disabled"),
            Some(AnthropicThinkingPlan::Disabled)
        );
        assert_eq!(
            plan("claude-opus-5-5", "disabled"),
            Some(AnthropicThinkingPlan::EffortOnly { effort: "low" })
        );
    }

    #[test]
    fn ultra_reasoning_effort_maps_like_max_across_model_generations() {
        assert_eq!(
            normalize_reasoning_effort("ULTRA"),
            Some("max".to_string())
        );
        assert_eq!(normalize_reasoning_effort("ultra"), Some("max".to_string()));
        for model in ["claude-sonnet-4-5", "claude-opus-5-5", "claude-opus-4-6"] {
            assert_eq!(
                plan(model, "ultra"),
                plan(model, "max"),
                "{model} ultra must plan like max"
            );
        }
        assert_eq!(
            plan("claude-sonnet-4-5-20250929", "ultra"),
            Some(AnthropicThinkingPlan::Budget {
                budget_tokens: 64_000
            })
        );
        assert_eq!(
            plan("claude-opus-5-5", "ultra"),
            Some(AnthropicThinkingPlan::Adaptive { effort: "max" })
        );
        assert_eq!(
            plan("claude-opus-4-6", "ultra"),
            Some(AnthropicThinkingPlan::Adaptive { effort: "high" })
        );
        assert_eq!(
            reasoning_effort_to_budget_tokens("ultra", Some(64_000)),
            Some(64_000)
        );
    }

    #[test]
    fn persistent_reasoning_effort_maps_like_max_on_both_generations() {
        assert_eq!(
            normalize_reasoning_effort("PERSISTENT"),
            Some("persistent".to_string())
        );
        assert_eq!(
            normalize_reasoning_effort("disabled"),
            Some("none".to_string())
        );
        assert_eq!(
            reasoning_effort_to_budget_tokens("persistent", Some(64_000)),
            Some(64_000)
        );
        assert_eq!(
            reasoning_effort_to_budget_tokens("persistent", None),
            Some(THINKING_BUDGET_HIGH)
        );
        for model in ["claude-sonnet-4-5-20250929", "claude-opus-5-5", "claude-opus-4-6"] {
            assert_eq!(
                plan(model, "persistent"),
                plan(model, "max"),
                "{model} persistent must plan like max"
            );
        }
        assert_eq!(
            plan("claude-sonnet-4-5-20250929", "persistent"),
            Some(AnthropicThinkingPlan::Budget {
                budget_tokens: 64_000
            })
        );
        assert_eq!(
            plan("claude-opus-5-5", "persistent"),
            Some(AnthropicThinkingPlan::Adaptive { effort: "max" })
        );
        assert_eq!(
            plan("claude-opus-4-6", "persistent"),
            Some(AnthropicThinkingPlan::Adaptive { effort: "high" })
        );
        assert_eq!(strongest_anthropic_effort("claude-opus-4-6"), "high");
        assert_eq!(strongest_anthropic_effort("claude-sonnet-4.6"), "high");
        assert_eq!(strongest_anthropic_effort("claude-opus-5-5"), "max");
        assert_eq!(strongest_anthropic_effort("claude-sonnet-4-5"), "max");
    }

    #[test]
    fn unknown_efforts_write_no_thinking_field() {
        assert_eq!(plan("claude-opus-5-5", "turbo"), None);
        assert_eq!(plan("claude-sonnet-4-5-20250929", "turbo"), None);
    }

    #[test]
    fn extra_high_maps_like_xhigh_on_both_paths() {
        // Adaptive: the alias must not fall through to the "low" arm.
        assert_eq!(
            plan("claude-opus-5-5", "extra_high"),
            Some(AnthropicThinkingPlan::Adaptive { effort: "xhigh" })
        );
        assert_eq!(
            plan("claude-opus-4-6", "extra_high"),
            Some(AnthropicThinkingPlan::Adaptive { effort: "high" })
        );
        // Legacy: the alias must map to the same budget as `xhigh`, not None.
        assert_eq!(
            plan("claude-sonnet-4-5", "extra_high"),
            plan("claude-sonnet-4-5", "xhigh")
        );
    }

    #[test]
    fn dotted_and_underscored_spellings_resolve_like_the_canonical_id() {
        assert_eq!(
            plan("claude-sonnet-4.5", "medium"),
            Some(AnthropicThinkingPlan::Budget {
                budget_tokens: 10_240
            })
        );
        assert_eq!(
            plan("claude-opus-4.6", "xhigh"),
            Some(AnthropicThinkingPlan::Adaptive { effort: "high" })
        );
        assert_eq!(
            plan("claude_opus_4_5", "none"),
            Some(AnthropicThinkingPlan::Disabled)
        );
    }

    #[test]
    fn budget_plan_reserves_half_the_explicit_output_ceiling() {
        assert_eq!(
            clamp_anthropic_thinking_plan(
                AnthropicThinkingPlan::Budget {
                    budget_tokens: 32_768
                },
                4_096,
            ),
            AnthropicThinkingPlan::Budget {
                budget_tokens: 2_048
            }
        );
        assert_eq!(
            clamp_anthropic_thinking_plan(
                AnthropicThinkingPlan::Budget {
                    budget_tokens: 32_768
                },
                32_000,
            ),
            AnthropicThinkingPlan::Budget {
                budget_tokens: 16_000
            }
        );
    }

    #[test]
    fn tiny_output_ceiling_disables_legacy_thinking() {
        assert_eq!(
            clamp_anthropic_thinking_plan(
                AnthropicThinkingPlan::Budget {
                    budget_tokens: 32_768
                },
                2_047,
            ),
            AnthropicThinkingPlan::Disabled
        );
        assert_eq!(
            clamp_anthropic_thinking_plan(
                AnthropicThinkingPlan::Budget {
                    budget_tokens: 32_768
                },
                0,
            ),
            AnthropicThinkingPlan::Disabled
        );
    }

    #[test]
    fn adaptive_plans_are_not_clamped_by_the_output_ceiling() {
        assert_eq!(
            clamp_anthropic_thinking_plan(
                AnthropicThinkingPlan::Adaptive { effort: "high" },
                4_096,
            ),
            AnthropicThinkingPlan::Adaptive { effort: "high" }
        );
        assert_eq!(
            clamp_anthropic_thinking_plan(
                AnthropicThinkingPlan::EffortOnly { effort: "low" },
                1_024,
            ),
            AnthropicThinkingPlan::EffortOnly { effort: "low" }
        );
    }

    #[test]
    fn recognizes_models_that_accept_unsigned_tool_history() {
        for model in [
            "claude-opus-5-5",
            "claude-opus-5-5[1m]",
            "claude-sonnet-5-5",
            "claude-fable-5-2",
            "claude-fable-5.2",
        ] {
            assert!(anthropic_accepts_unsigned_tool_history(model), "{model}");
        }
        for model in [
            "claude-fable-5",
            "claude-fable-5-1",
            // Dated Fable 5 snapshots start with `fable-5-2` but are a
            // different (older) generation.
            "claude-fable-5-20260609",
            "claude-mythos-5",
            "claude-sonnet-5",
            "claude-opus-4-7",
            "deepseek-v4-pro",
        ] {
            assert!(!anthropic_accepts_unsigned_tool_history(model), "{model}");
        }
    }

    #[test]
    fn recognizes_models_that_reject_disabled_thinking() {
        for model in [
            "claude-fable-5",
            "claude-fable-5-2",
            "claude-mythos-5",
            "claude-opus-5-5",
            "claude-sonnet-5-5",
        ] {
            assert!(anthropic_thinking_cannot_be_disabled(model), "{model}");
        }
        for model in ["claude-opus-4-6", "claude-sonnet-5", "deepseek-v4-pro"] {
            assert!(!anthropic_thinking_cannot_be_disabled(model), "{model}");
        }
    }

    #[test]
    fn claude_5_6_models_keep_adaptive_thinking_and_accept_unsigned_tool_history() {
        for model in [
            "claude-opus-5-6",
            "anthropic/claude-opus-5.6",
            "claude-sonnet-5-6",
            "claude-sonnet-5.6[1m]",
        ] {
            assert!(anthropic_thinking_cannot_be_disabled(model), "{model}");
            assert!(anthropic_accepts_unsigned_tool_history(model), "{model}");
        }
    }
}
