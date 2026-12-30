use super::provider_profiles;
use super::self_loop;
use super::transformer::AiProtocol;
use super::types::GatewayCliKey;
use serde_json::Value;
use std::net::SocketAddr;
use toml_edit::{DocumentMut, Item};

/// Tool key used by `GatewayProviderProfileReference.tool`, when the CLI has a
/// verified built-in endpoint catalog.
pub(crate) fn gateway_profile_tool_for_cli(cli_key: GatewayCliKey) -> Option<&'static str> {
    match cli_key {
        GatewayCliKey::Claude => Some("claude"),
        GatewayCliKey::ClaudeDesktop => Some("claude_desktop"),
        GatewayCliKey::Codex => Some("codex"),
        GatewayCliKey::Grok => Some("grok"),
        // Kimi has no verified built-in endpoint catalog yet
        // (`SUPPORTED_PROFILE_TOOLS` and `gateway_provider_profiles.json`
        // both exclude it), so a stored `gatewayProfile` reference must not
        // resolve. Add it here together with the catalog once endpoints are
        // verified.
        GatewayCliKey::Kimi => None,
        GatewayCliKey::Gemini => Some("gemini"),
        GatewayCliKey::Antigravity => Some("antigravity"),
        // No verified built-in endpoint catalog for either product, so a stored
        // `gatewayProfile` reference must not resolve (same reasoning as Kimi).
        GatewayCliKey::Workbuddy | GatewayCliKey::Codebuddy => None,
        GatewayCliKey::OpenCode => None,
    }
}

/// Claude 代际别名：客户端按这个名字查自己的模型表，网关再按家族关键字映射到上游。
pub(crate) const CLAUDE_SONNET_ALIAS: &str = "claude-sonnet-5";
pub(crate) const CLAUDE_OPUS_ALIAS: &str = "claude-opus-5";
pub(crate) const CLAUDE_FABLE_ALIAS: &str = "claude-fable-5";

/// 代际别名 + 上游小版本 -> 客户端目录 id 的映射表。
/// 每项：(代际别名, 家族前缀, 小版本号, 目录 id)。
/// 上游配成 5.5 / 5.6 时，客户端必须看到对应的小版本目录 id，否则会按代际别名
/// 选错输出上限与思考参数；映射表里的代际键保持不变，旧请求仍按家族关键字路由。
const POINT_RELEASE_CLIENT_IDS: &[(&str, &str, &str, &str)] = &[
    (CLAUDE_OPUS_ALIAS, "opus-5", "6", "claude-opus-5-6"),
    (CLAUDE_OPUS_ALIAS, "opus-5", "5", "claude-opus-5-5"),
    (CLAUDE_SONNET_ALIAS, "sonnet-5", "6", "claude-sonnet-5-6"),
    (CLAUDE_SONNET_ALIAS, "sonnet-5", "5", "claude-sonnet-5-5"),
    (CLAUDE_FABLE_ALIAS, "fable-5", "2", "claude-fable-5-2"),
    (CLAUDE_FABLE_ALIAS, "fable-5", "1", "claude-fable-5-1"),
];

fn strip_one_m_context_suffix(model: &str) -> &str {
    let trimmed = model.trim_end();
    const MARKER: &[u8] = b"[1m]";
    if trimmed.len() >= MARKER.len()
        && trimmed.as_bytes()[trimmed.len() - MARKER.len()..].eq_ignore_ascii_case(MARKER)
    {
        trimmed[..trimmed.len() - MARKER.len()].trim_end()
    } else {
        trimmed
    }
}

/// 上游模型指向代际别名更新的小版本时，返回客户端目录里对应的模型 id。
/// 上游 id 的分隔符各家不同（`.` / `-`、带供应商前缀、带日期），按版本号匹配。
pub(crate) fn point_release_client_id(family_alias: &str, upstream: &str) -> Option<&'static str> {
    let id = strip_one_m_context_suffix(upstream).to_ascii_lowercase();
    POINT_RELEASE_CLIENT_IDS
        .iter()
        .filter(|(alias, _, _, _)| *alias == family_alias)
        .find(|(_, stem, minor, _)| {
            ['.', '-'].iter().any(|separator| {
                let needle = format!("{stem}{separator}{minor}");
                id.find(&needle).is_some_and(|at| {
                    let rest = &id[at + needle.len()..];
                    !rest.starts_with(|c: char| c.is_ascii_digit() || c == '.')
                })
            })
        })
        .map(|(_, _, _, client_id)| *client_id)
}

/// 把上游模型换算成要写给客户端的模型 id；没有对应的小版本目录 id 时保留代际别名。
pub(crate) fn client_alias_for_upstream<'a>(default_alias: &'a str, upstream: &str) -> &'a str {
    point_release_client_id(default_alias, upstream).unwrap_or(default_alias)
}

pub(crate) fn native_cli_protocol(cli_key: GatewayCliKey) -> Option<AiProtocol> {
    match cli_key {
        GatewayCliKey::Claude | GatewayCliKey::ClaudeDesktop => Some(AiProtocol::AnthropicMessages),
        GatewayCliKey::Codex => Some(AiProtocol::OpenAiResponses),
        GatewayCliKey::Grok => Some(AiProtocol::OpenAiResponses),
        GatewayCliKey::Kimi => Some(AiProtocol::OpenAiChat),
        // Both products send OpenAI Chat requests: their custom model entries
        // point at a full `.../v1/chat/completions` URL (verified against the
        // real CLI and the desktop app's validator).
        GatewayCliKey::Workbuddy | GatewayCliKey::Codebuddy => Some(AiProtocol::OpenAiChat),
        GatewayCliKey::Gemini | GatewayCliKey::Antigravity => Some(AiProtocol::GeminiNative),
        GatewayCliKey::OpenCode => None,
    }
}

#[allow(dead_code)]
pub(crate) fn provider_needs_gateway_proxy(
    cli_key: GatewayCliKey,
    category: &str,
    meta: Option<&Value>,
    settings_config: &str,
) -> bool {
    provider_needs_gateway_proxy_with_addrs(cli_key, category, meta, settings_config, &[])
}

pub(crate) fn provider_needs_gateway_proxy_with_addrs(
    cli_key: GatewayCliKey,
    category: &str,
    meta: Option<&Value>,
    settings_config: &str,
    gateway_addrs: &[SocketAddr],
) -> bool {
    provider_needs_gateway_proxy_with_addrs_and_root_compat(
        cli_key,
        category,
        meta,
        settings_config,
        gateway_addrs,
        false,
    )
}

/// Root-compat aware variant of [`provider_needs_gateway_proxy_with_addrs`].
/// With the switch enabled, a local gateway root path (`/`, `/v1`, `/v1beta`)
/// counts as a plugin-backed model-router endpoint and therefore needs the
/// gateway's in-process dispatch.
pub(crate) fn provider_needs_gateway_proxy_with_addrs_and_root_compat(
    cli_key: GatewayCliKey,
    category: &str,
    meta: Option<&Value>,
    settings_config: &str,
    gateway_addrs: &[SocketAddr],
    root_compat_enabled: bool,
) -> bool {
    if category.trim().eq_ignore_ascii_case("official") {
        return false;
    }

    // A plugin-backed provider always needs the gateway: its upstream transport
    // only exists inside the gateway's plugin bridge, so a "direct" config
    // would point the CLI at an endpoint nothing serves. A `/plugin/` endpoint
    // only counts when it belongs to this gateway (or, without known gateway
    // addresses, to a loopback host).
    if provider_has_plugin_marker(meta, settings_config, gateway_addrs, root_compat_enabled) {
        return true;
    }

    // Grok CLI natively supports responses, chat_completions and messages, but
    // not Gemini Native. Gemini endpoints still require Gateway conversion.
    if cli_key == GatewayCliKey::Grok {
        return provider_target_protocol(cli_key, meta, settings_config)
            == AiProtocol::GeminiNative;
    }

    let Some(native_protocol) = native_cli_protocol(cli_key) else {
        return false;
    };
    if provider_target_protocol(cli_key, meta, settings_config) != native_protocol {
        return true;
    }
    // Claude Desktop's model menu only accepts claude-safe route ids. When a
    // provider's upstream model names carry [1m] markers or are non-claude ids
    // needing route mapping, Direct mode cannot be written and the local
    // gateway must perform the upstream mapping. Mirrors the frontend
    // hasNonClaudeModelIds check on the provider card.
    if cli_key == GatewayCliKey::ClaudeDesktop {
        let settings_value = serde_json::from_str::<Value>(settings_config).unwrap_or(Value::Null);
        if crate::coding::claude_desktop::config_writer::has_routing_models(
            meta,
            Some(&settings_value),
        ) {
            return true;
        }
    }
    false
}

/// True when the provider row is served by a plugin bridge.
///
/// The DB marker lives at `meta.pluginProvider` (camelCase from the Rust DTO,
/// snake_case in older rows). File-config CLIs have no provider row, so their
/// marker is the gateway endpoint `/plugin/<provider_id>` written into a base
/// URL — checked recursively because each CLI stores it in a different field.
fn provider_has_plugin_marker(
    meta: Option<&Value>,
    settings_config: &str,
    gateway_addrs: &[SocketAddr],
    root_compat_enabled: bool,
) -> bool {
    if let Some(meta) = meta {
        let reference = meta
            .get("pluginProvider")
            .or_else(|| meta.get("plugin_provider"))
            .and_then(Value::as_object);
        if let Some(reference) = reference {
            let plugin_spec = reference
                .get("pluginSpec")
                .or_else(|| reference.get("plugin_spec"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim();
            let provider_id = reference
                .get("providerId")
                .or_else(|| reference.get("provider_id"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim();
            if !plugin_spec.is_empty() && !provider_id.is_empty() {
                return true;
            }
        }
    }

    let settings = serde_json::from_str::<Value>(settings_config).unwrap_or(Value::Null);
    value_has_plugin_route(&settings, gateway_addrs, root_compat_enabled)
}

fn value_has_plugin_route(
    value: &Value,
    gateway_addrs: &[SocketAddr],
    root_compat_enabled: bool,
) -> bool {
    match value {
        Value::String(text) => {
            if gateway_addrs.is_empty() {
                self_loop::is_loopback_plugin_route_url_with_root_compat(
                    text,
                    root_compat_enabled,
                )
            } else {
                self_loop::extract_local_gateway_plugin_provider_id_with_root_compat(
                    text,
                    gateway_addrs,
                    root_compat_enabled,
                )
                .is_some()
            }
        }
        Value::Array(items) => items
            .iter()
            .any(|item| value_has_plugin_route(item, gateway_addrs, root_compat_enabled)),
        Value::Object(map) => map
            .values()
            .any(|value| value_has_plugin_route(value, gateway_addrs, root_compat_enabled)),
        _ => false,
    }
}

fn provider_target_protocol(
    cli_key: GatewayCliKey,
    meta: Option<&Value>,
    settings_config: &str,
) -> AiProtocol {
    let settings = serde_json::from_str::<Value>(settings_config).unwrap_or(Value::Null);
    match cli_key {
        GatewayCliKey::Claude => protocol_from_meta_or_settings(cli_key, meta, &settings)
            .or_else(|| {
                settings
                    .get("openrouter_compat_mode")
                    .and_then(json_bool_value)
                    .filter(|enabled| *enabled)
                    .map(|_| AiProtocol::OpenAiChat)
            })
            .unwrap_or(AiProtocol::AnthropicMessages),
        GatewayCliKey::Codex => protocol_from_meta_or_settings(cli_key, meta, &settings)
            .or_else(|| {
                settings
                    .get("config")
                    .and_then(Value::as_str)
                    .and_then(codex_wire_api_from_config)
                    .and_then(|value| AiProtocol::from_api_format(&value))
            })
            .unwrap_or_else(|| {
                let base_url = settings
                    .get("config")
                    .and_then(Value::as_str)
                    .and_then(codex_base_url_from_config);
                if base_url.as_deref().is_some_and(is_chat_completions_url) {
                    AiProtocol::OpenAiChat
                } else {
                    AiProtocol::OpenAiResponses
                }
            }),
        GatewayCliKey::Grok => protocol_from_meta_or_settings(cli_key, meta, &settings)
            .or_else(|| {
                settings
                    .get("config")
                    .and_then(Value::as_str)
                    .and_then(grok_api_backend_from_config)
                    .and_then(|value| AiProtocol::from_api_format(&value))
            })
            .unwrap_or(AiProtocol::OpenAiChat),
        GatewayCliKey::Kimi => {
            protocol_from_meta_or_settings(cli_key, meta, &settings)
                .unwrap_or(AiProtocol::OpenAiChat)
        }
        GatewayCliKey::ClaudeDesktop => {
            protocol_from_meta_or_settings(cli_key, meta, &settings)
                .unwrap_or(AiProtocol::AnthropicMessages)
        }
        GatewayCliKey::Gemini | GatewayCliKey::Antigravity => {
            protocol_from_meta_or_settings(cli_key, meta, &settings)
                .unwrap_or(AiProtocol::GeminiNative)
        }
        GatewayCliKey::Workbuddy | GatewayCliKey::Codebuddy => {
            protocol_from_meta_or_settings(cli_key, meta, &settings)
                .unwrap_or(AiProtocol::OpenAiChat)
        }
        GatewayCliKey::OpenCode => AiProtocol::OpenAiResponses,
    }
}

pub(crate) fn grok_api_backend_from_config(config_toml: &str) -> Option<String> {
    let document = config_toml.trim().parse::<DocumentMut>().ok()?;
    let root = document.as_table();
    let default_model = root
        .get("models")
        .and_then(Item::as_table)
        .and_then(|models| toml_string(models, "default"));
    let model_tables = root.get("model").and_then(Item::as_table)?;
    default_model
        .as_deref()
        .and_then(|key| model_tables.get(key))
        .and_then(Item::as_table)
        .and_then(|model| toml_string(model, "api_backend"))
        .or_else(|| {
            model_tables.iter().find_map(|(_, item)| {
                item.as_table()
                    .and_then(|model| toml_string(model, "api_backend"))
            })
        })
}

fn protocol_from_meta_or_settings(
    cli_key: GatewayCliKey,
    meta: Option<&Value>,
    settings: &Value,
) -> Option<AiProtocol> {
    // A built-in preset reference wins: the provider form deletes
    // `meta.apiFormat` when the user picks a preset endpoint, and the stored
    // TOML can still carry the previous endpoint's `wire_api`. Without this
    // the backend would disagree with the frontend about a preset that speaks
    // a different protocol (for example Doubao's `anthropic_messages` Codex
    // endpoint).
    // Map each candidate individually: an unrecognized preset value must fall
    // through to the next source, matching `firstGatewayApiFormat` on the
    // frontend instead of turning into `None` for the whole chain.
    let to_protocol = |value: String| AiProtocol::from_api_format(&value);
    gateway_profile_api_format_from_meta(cli_key, meta)
        .and_then(to_protocol)
        .or_else(|| {
            meta.and_then(|value| json_string_compat(value, "api_format", "apiFormat"))
                .and_then(to_protocol)
        })
        .or_else(|| json_value_string(settings, "api_format").and_then(to_protocol))
        .or_else(|| json_value_string(settings, "apiFormat").and_then(to_protocol))
}

/// `apiFormat` declared by the preset endpoint a provider references through
/// `meta.gatewayProfile`.
fn gateway_profile_api_format_from_meta(
    cli_key: GatewayCliKey,
    meta: Option<&Value>,
) -> Option<String> {
    let meta = meta?;
    let tool = gateway_profile_tool_for_cli(cli_key)?;
    let reference = meta
        .get("gateway_profile")
        .or_else(|| meta.get("gatewayProfile"))?;
    let profile_id = json_string_compat(reference, "profile_id", "profileId")?;
    let endpoint_id = json_string_compat(reference, "endpoint_id", "endpointId")?;
    if let Some(reference_tool) = reference.get("tool").and_then(Value::as_str) {
        let reference_tool = reference_tool.trim();
        if !reference_tool.is_empty() && !reference_tool.eq_ignore_ascii_case(tool) {
            return None;
        }
    }
    let catalog = provider_profiles::load_gateway_provider_profiles_for_runtime()?;
    let (_profile, endpoint) = provider_profiles::find_gateway_profile_endpoint(
        &catalog,
        tool,
        &profile_id,
        &endpoint_id,
    )?;
    json_value_string(endpoint, "apiFormat")
}

pub(crate) fn codex_wire_api_from_config(config_toml: &str) -> Option<String> {
    let document = config_toml.trim().parse::<DocumentMut>().ok()?;
    let root = document.as_table();
    selected_codex_provider_table(root)
        .and_then(|provider| {
            toml_string(provider, "wire_api").or_else(|| toml_string(provider, "api_format"))
        })
        .or_else(|| toml_string(root, "wire_api"))
        .or_else(|| toml_string(root, "api_format"))
        .or_else(|| {
            codex_provider_tables(root).and_then(|providers| {
                providers.iter().find_map(|(_, item)| {
                    item.as_table().and_then(|provider| {
                        toml_string(provider, "wire_api")
                            .or_else(|| toml_string(provider, "api_format"))
                    })
                })
            })
        })
}

pub(crate) fn codex_base_url_from_config(config_toml: &str) -> Option<String> {
    let document = config_toml.trim().parse::<DocumentMut>().ok()?;
    let root = document.as_table();
    selected_codex_provider_table(root)
        .and_then(|provider| toml_string(provider, "base_url"))
        .or_else(|| toml_string(root, "base_url"))
        .or_else(|| {
            codex_provider_tables(root).and_then(|providers| {
                providers.iter().find_map(|(_, item)| {
                    item.as_table()
                        .and_then(|provider| toml_string(provider, "base_url"))
                })
            })
        })
}

/// Default model from a Codex provider's stored `config.toml` fragment.
/// `[chat].model` is kept for compatibility with older provider editor output.
pub(crate) fn codex_model_from_config(config_toml: &str) -> Option<String> {
    let document = config_toml.trim().parse::<DocumentMut>().ok()?;
    let root = document.as_table();
    root.get("chat")
        .and_then(Item::as_table)
        .and_then(|chat| toml_string(chat, "model"))
        .or_else(|| toml_string(root, "model"))
}

fn codex_provider_tables(root: &toml_edit::Table) -> Option<&toml_edit::Table> {
    root.get("model_providers").and_then(Item::as_table)
}

pub(crate) fn codex_supports_websockets_from_config(config_toml: &str) -> Option<bool> {
    let document = config_toml.trim().parse::<DocumentMut>().ok()?;
    let root = document.as_table();
    let provider = selected_codex_provider_table(root).or_else(|| {
        let providers = codex_provider_tables(root)?;
        (providers.len() == 1)
            .then(|| providers.iter().next()?.1.as_table())
            .flatten()
    })?;
    provider.get("supports_websockets").and_then(Item::as_bool)
}

fn selected_codex_provider_table(root: &toml_edit::Table) -> Option<&toml_edit::Table> {
    let provider_name = root
        .get("model_provider")
        .and_then(Item::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())?;
    codex_provider_tables(root)?
        .get(provider_name)
        .and_then(Item::as_table)
}

fn toml_string(table: &toml_edit::Table, key: &str) -> Option<String> {
    table
        .get(key)
        .and_then(Item::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn is_chat_completions_url(url: &str) -> bool {
    let normalized = url.trim_end_matches('/').to_ascii_lowercase();
    normalized.ends_with("/chat/completions") || normalized.contains("/chat/completions?")
}

pub(crate) fn json_string_compat(
    value: &Value,
    snake_key: &str,
    camel_key: &str,
) -> Option<String> {
    value
        .get(snake_key)
        .or_else(|| value.get(camel_key))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

pub(crate) fn json_value_string(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

pub(crate) fn json_bool_value(value: &Value) -> Option<bool> {
    match value {
        Value::Bool(value) => Some(*value),
        Value::Number(value) => value.as_i64().map(|value| value != 0),
        Value::String(value) => {
            let normalized = value.trim().to_ascii_lowercase();
            if normalized.is_empty() {
                None
            } else {
                Some(matches!(normalized.as_str(), "true" | "1" | "yes" | "on"))
            }
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn point_release_client_ids_cover_5_5_5_6_and_fable() {
        for (alias, upstream, client) in [
            (CLAUDE_OPUS_ALIAS, "claude-opus-5.6", "claude-opus-5-6"),
            (CLAUDE_OPUS_ALIAS, "claude-opus-5-6[1M]", "claude-opus-5-6"),
            (
                CLAUDE_OPUS_ALIAS,
                "anthropic/claude-opus-5-6-20261221",
                "claude-opus-5-6",
            ),
            (CLAUDE_OPUS_ALIAS, "claude-opus-5.5", "claude-opus-5-5"),
            (CLAUDE_OPUS_ALIAS, "claude-opus-5-5", "claude-opus-5-5"),
            (
                CLAUDE_SONNET_ALIAS,
                "claude-sonnet-5.6",
                "claude-sonnet-5-6",
            ),
            (CLAUDE_SONNET_ALIAS, "claude-sonnet-5-6", "claude-sonnet-5-6"),
            (
                CLAUDE_SONNET_ALIAS,
                "anthropic/claude-sonnet-5.6",
                "claude-sonnet-5-6",
            ),
            (
                CLAUDE_SONNET_ALIAS,
                "claude-sonnet-5-6-20261221",
                "claude-sonnet-5-6",
            ),
            (
                CLAUDE_SONNET_ALIAS,
                "claude-sonnet-5.5",
                "claude-sonnet-5-5",
            ),
            (CLAUDE_FABLE_ALIAS, "claude-fable-5.2[1M]", "claude-fable-5-2"),
            (CLAUDE_FABLE_ALIAS, "claude-fable-5-1", "claude-fable-5-1"),
        ] {
            assert_eq!(
                client_alias_for_upstream(alias, upstream),
                client,
                "{alias} -> {upstream}"
            );
        }
    }

    #[test]
    fn point_release_client_ids_keep_generation_aliases_for_other_versions() {
        for (alias, upstream) in [
            (CLAUDE_OPUS_ALIAS, "claude-opus-5"),
            (CLAUDE_OPUS_ALIAS, "claude-opus-5.55"),
            (CLAUDE_OPUS_ALIAS, "claude-opus-4.5"),
            (CLAUDE_OPUS_ALIAS, "glm-5.2"),
            (CLAUDE_SONNET_ALIAS, "claude-sonnet-5"),
            (CLAUDE_SONNET_ALIAS, "claude-sonnet-5.65"),
            (CLAUDE_SONNET_ALIAS, "claude-opus-5.6"),
            (CLAUDE_FABLE_ALIAS, "claude-fable-5"),
            (CLAUDE_FABLE_ALIAS, "claude-fable-5-20260609"),
            (CLAUDE_FABLE_ALIAS, "claude-fable-5.25"),
            (CLAUDE_FABLE_ALIAS, "claude-fable-5.5"),
        ] {
            assert_eq!(
                client_alias_for_upstream(alias, upstream),
                alias,
                "{alias} -> {upstream}"
            );
        }
    }

    #[test]
    fn websocket_capability_uses_the_selected_provider_table() {
        assert_eq!(codex_supports_websockets_from_config("model_provider = 'active'\n[model_providers.other]\nsupports_websockets = true\n[model_providers.active]\nsupports_websockets = false"), Some(false));
        assert_eq!(
            codex_supports_websockets_from_config(
                "[model_providers.only]\nsupports_websockets = true"
            ),
            Some(true)
        );
        assert_eq!(codex_supports_websockets_from_config("[model_providers.first]\nsupports_websockets = true\n[model_providers.second]\nsupports_websockets = false"), None);
        assert_eq!(
            codex_supports_websockets_from_config(
                "model_provider = 'active'\n[model_providers.active]\nwire_api = 'responses'"
            ),
            None
        );
    }

    #[test]
    fn claude_openai_chat_provider_needs_gateway_proxy() {
        assert!(provider_needs_gateway_proxy(
            GatewayCliKey::Claude,
            "custom",
            Some(&json!({ "apiFormat": "openai_chat" })),
            "{}",
        ));
    }

    #[test]
    fn claude_anthropic_provider_does_not_need_gateway_proxy() {
        assert!(!provider_needs_gateway_proxy(
            GatewayCliKey::Claude,
            "custom",
            Some(&json!({ "apiFormat": "anthropic" })),
            "{}",
        ));
    }

    #[test]
    fn codex_anthropic_provider_needs_gateway_proxy() {
        assert!(provider_needs_gateway_proxy(
            GatewayCliKey::Codex,
            "custom",
            Some(&json!({ "apiFormat": "anthropic_messages" })),
            "{}",
        ));
    }

    #[test]
    fn codex_responses_provider_does_not_need_gateway_proxy() {
        assert!(!provider_needs_gateway_proxy(
            GatewayCliKey::Codex,
            "custom",
            Some(&json!({ "apiFormat": "openai_responses" })),
            "{}",
        ));
    }

    #[test]
    fn codex_preset_anthropic_endpoint_needs_gateway_proxy() {
        // The form deletes `meta.apiFormat` for preset endpoints and the
        // template TOML keeps `wire_api = "responses"`, so the preset
        // reference must decide the protocol on its own.
        let settings = json!({
            "config": "model_provider = \"custom\"\n[model_providers.custom]\nwire_api = \"responses\""
        })
        .to_string();
        assert!(provider_needs_gateway_proxy(
            GatewayCliKey::Codex,
            "custom",
            Some(&json!({
                "gatewayProfile": {
                    "tool": "codex",
                    "profileId": "doubao",
                    "endpointId": "anthropic_messages"
                }
            })),
            &settings,
        ));
    }

    #[test]
    fn codex_preset_responses_endpoint_overrides_stale_wire_api() {
        let settings = json!({
            "config": "model_provider = \"custom\"\n[model_providers.custom]\nwire_api = \"chat\""
        })
        .to_string();
        assert!(!provider_needs_gateway_proxy(
            GatewayCliKey::Codex,
            "custom",
            Some(&json!({
                "gatewayProfile": {
                    "tool": "codex",
                    "profileId": "doubao",
                    "endpointId": "openai_responses"
                }
            })),
            &settings,
        ));
    }

    #[test]
    fn grok_native_protocol_variants_do_not_require_gateway_proxy() {
        for api_backend in ["responses", "chat_completions", "messages"] {
            let settings = json!({
                "config": format!(
                    "[models]\ndefault = \"custom\"\n[model.custom]\napi_backend = \"{api_backend}\"\n"
                )
            });
            assert!(!provider_needs_gateway_proxy(
                GatewayCliKey::Grok,
                "custom",
                None,
                &settings.to_string(),
            ));
        }
        assert!(provider_needs_gateway_proxy(
            GatewayCliKey::Grok,
            "custom",
            Some(&json!({ "apiFormat": "gemini_native" })),
            "{}",
        ));
    }

    #[test]
    fn grok_api_backend_comes_from_selected_model() {
        let config = r#"
[models]
default = "selected"
[model.first]
api_backend = "responses"
[model.selected]
api_backend = "messages"
"#;
        assert_eq!(
            grok_api_backend_from_config(config).as_deref(),
            Some("messages")
        );
    }

    #[test]
    fn codex_selected_provider_fields_drive_protocol_and_base_url() {
        let config = r#"
model_provider = "chat"
wire_api = "responses"
base_url = "https://legacy.example.com/v1"

[model_providers.responses]
wire_api = "responses"
base_url = "https://responses.example.com/v1"

[model_providers.chat]
wire_api = "chat"
base_url = "https://chat.example.com/v1/chat/completions"
"#;

        assert_eq!(codex_wire_api_from_config(config).as_deref(), Some("chat"));
        assert_eq!(
            codex_base_url_from_config(config).as_deref(),
            Some("https://chat.example.com/v1/chat/completions")
        );
        assert!(provider_needs_gateway_proxy(
            GatewayCliKey::Codex,
            "custom",
            None,
            &serde_json::json!({ "config": config }).to_string(),
        ));
    }

    #[test]
    fn codex_root_fields_remain_supported_for_legacy_configs() {
        let config = r#"
wire_api = "chat"
base_url = "https://legacy.example.com/v1/chat/completions"
"#;

        assert_eq!(codex_wire_api_from_config(config).as_deref(), Some("chat"));
        assert_eq!(
            codex_base_url_from_config(config).as_deref(),
            Some("https://legacy.example.com/v1/chat/completions")
        );
    }

    #[test]
    fn codex_model_from_config_reads_chat_model_before_root_model() {
        let config = r#"
model = "deepseek-v4-flash"
model_provider = "custom"
[chat]
model = "qwen3-coder"
[model_providers.custom]
base_url = "https://api.deepseek.com/v1"
"#;
        assert_eq!(
            codex_model_from_config(config).as_deref(),
            Some("qwen3-coder")
        );
    }

    #[test]
    fn codex_model_from_config_falls_back_to_root_model() {
        let config = r#"
model = "deepseek-v4-flash"
model_provider = "custom"
[model_providers.custom]
base_url = "https://api.deepseek.com/v1"
"#;
        assert_eq!(
            codex_model_from_config(config).as_deref(),
            Some("deepseek-v4-flash")
        );
    }

    #[test]
    fn codex_model_from_config_ignores_missing_and_empty_model() {
        assert_eq!(codex_model_from_config("base_url = \"https://x\"\n"), None);
        assert_eq!(codex_model_from_config("model = \"  \"\n"), None);
        assert_eq!(codex_model_from_config("[chat]\nmodel = \"  \"\n"), None);
    }

    #[test]
    fn slash_api_format_aliases_are_supported() {
        assert!(!provider_needs_gateway_proxy(
            GatewayCliKey::Claude,
            "custom",
            Some(&json!({ "apiFormat": "anthropic/messages" })),
            "{}",
        ));
        assert!(!provider_needs_gateway_proxy(
            GatewayCliKey::Codex,
            "custom",
            Some(&json!({ "apiFormat": "openai/responses" })),
            "{}",
        ));
    }

    #[test]
    fn official_provider_does_not_need_gateway_proxy() {
        assert!(!provider_needs_gateway_proxy(
            GatewayCliKey::Codex,
            "official",
            Some(&json!({ "apiFormat": "anthropic_messages" })),
            "{}",
        ));
    }

    #[test]
    fn claude_desktop_anthropic_with_1m_marker_needs_gateway_proxy() {
        let settings = json!({
            "env": { "ANTHROPIC_DEFAULT_SONNET_MODEL": "claude-opus-5[1M]" }
        })
        .to_string();
        assert!(provider_needs_gateway_proxy(
            GatewayCliKey::ClaudeDesktop,
            "custom",
            None,
            &settings,
        ));
    }

    #[test]
    fn claude_desktop_anthropic_with_non_claude_model_needs_gateway_proxy() {
        let settings = json!({
            "env": { "ANTHROPIC_DEFAULT_SONNET_MODEL": "deepseek-v4" }
        })
        .to_string();
        assert!(provider_needs_gateway_proxy(
            GatewayCliKey::ClaudeDesktop,
            "custom",
            None,
            &settings,
        ));
    }

    #[test]
    fn claude_desktop_anthropic_with_safe_model_does_not_need_gateway_proxy() {
        let settings = json!({
            "env": { "ANTHROPIC_DEFAULT_SONNET_MODEL": "claude-sonnet-5" }
        })
        .to_string();
        assert!(!provider_needs_gateway_proxy(
            GatewayCliKey::ClaudeDesktop,
            "custom",
            None,
            &settings,
        ));
    }

    #[test]
    fn remote_plugin_urls_do_not_require_gateway_proxy() {
        let addrs: Vec<SocketAddr> = vec!["127.0.0.1:37123".parse().unwrap()];
        let settings = |url: &str| {
            json!({ "env": { "ANTHROPIC_BASE_URL": url } }).to_string()
        };

        for remote in [
            "http://192.0.2.10:37123/plugin/model-router",
            "http://192.0.2.10:37123/plugin/demo/v1",
            "http://127.0.0.1:47123/plugin/model-router",
            "https://example.com/plugin/model-router",
        ] {
            assert!(
                !provider_needs_gateway_proxy_with_addrs(
                    GatewayCliKey::Claude,
                    "custom",
                    None,
                    &settings(remote),
                    &addrs,
                ),
                "{remote} must not be treated as a local plugin route"
            );
        }

        assert!(provider_needs_gateway_proxy_with_addrs(
            GatewayCliKey::Claude,
            "custom",
            None,
            &settings("http://127.0.0.1:37123/plugin/model-router"),
            &addrs,
        ));

        // Without known gateway addresses only loopback hosts are accepted.
        assert!(!provider_needs_gateway_proxy(
            GatewayCliKey::Claude,
            "custom",
            None,
            &settings("http://192.0.2.10:37123/plugin/model-router"),
        ));
        assert!(!provider_needs_gateway_proxy(
            GatewayCliKey::Claude,
            "custom",
            None,
            &settings("http://192.0.2.10:37123/plugin/demo/v1"),
        ));
        assert!(provider_needs_gateway_proxy(
            GatewayCliKey::Claude,
            "custom",
            None,
            &settings("http://127.0.0.1:47123/plugin/model-router"),
        ));

        // Nested URL fields follow the same rule.
        let nested_remote = json!({
            "providerConfigs": {
                "managed:kimi-code": {
                    "base_url": "http://192.0.2.10:37123/plugin/model-router"
                }
            }
        })
        .to_string();
        assert!(!provider_needs_gateway_proxy_with_addrs(
            GatewayCliKey::Kimi,
            "custom",
            None,
            &nested_remote,
            &addrs,
        ));

        // A pluginProvider metadata marker still forces the gateway regardless
        // of the base URL.
        assert!(provider_needs_gateway_proxy_with_addrs(
            GatewayCliKey::Claude,
            "custom",
            Some(&json!({
                "pluginProvider": { "providerId": "p", "pluginSpec": "demo" }
            })),
            &settings("https://api.example.com/v1"),
            &addrs,
        ));
    }

    #[test]
    fn root_compat_short_root_urls_need_the_gateway_proxy() {
        let addrs: Vec<SocketAddr> = vec!["127.0.0.1:37123".parse().unwrap()];
        let claude = |url: &str| json!({ "env": { "ANTHROPIC_BASE_URL": url } }).to_string();

        for url in [
            "http://127.0.0.1:37123",
            "http://127.0.0.1:37123/v1",
            "http://127.0.0.1:37123/v1beta",
        ] {
            assert!(
                !provider_needs_gateway_proxy_with_addrs(
                    GatewayCliKey::Claude,
                    "custom",
                    None,
                    &claude(url),
                    &addrs,
                ),
                "{url}: disabled switch keeps the historical direct mode"
            );
            assert!(
                provider_needs_gateway_proxy_with_addrs_and_root_compat(
                    GatewayCliKey::Claude,
                    "custom",
                    None,
                    &claude(url),
                    &addrs,
                    true,
                ),
                "{url}: enabled switch treats the local root path as model-router"
            );
        }

        for rejected in [
            "http://127.0.0.1:37123/anthropic",
            "http://127.0.0.1:37123/openai/v1",
            "http://127.0.0.1:37123/v1/chat/completions",
            "http://127.0.0.1:37123/mcp",
            "http://192.0.2.10:37123/v1",
        ] {
            assert!(
                !provider_needs_gateway_proxy_with_addrs_and_root_compat(
                    GatewayCliKey::Claude,
                    "custom",
                    None,
                    &claude(rejected),
                    &addrs,
                    true,
                ),
                "{rejected}"
            );
        }

        // Without known gateway addresses, loopback-hosted root paths count.
        assert!(provider_needs_gateway_proxy_with_addrs_and_root_compat(
            GatewayCliKey::Claude,
            "custom",
            None,
            &claude("http://localhost:47123/v1beta"),
            &[],
            true,
        ));
        assert!(!provider_needs_gateway_proxy_with_addrs_and_root_compat(
            GatewayCliKey::Claude,
            "custom",
            None,
            &claude("http://localhost:47123/v1beta"),
            &[],
            false,
        ));
    }
}
