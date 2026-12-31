use super::http_io::DebugHttpRequest;
use super::upstream::percent_decode;
use crate::coding::proxy_gateway::transformer::AiProtocol;
use crate::coding::proxy_gateway::types::GatewayCliKey;
use crate::plugins::custom_channels::{ChannelEndpointFormat, GatewayRequestType};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct GatewayRoute {
    pub(super) cli_key: GatewayCliKey,
    pub(super) route_name: &'static str,
    pub(super) forwarded_path: String,
    pub(super) query: Option<String>,
    /// Set for `/agent/<id>/...` routes. Provider selection reads the
    /// `agent:<id>` scope instead of the CLI table, while `cli_key` still
    /// names the protocol family whose pipeline handles the request.
    pub(super) agent_id: Option<String>,
    /// The client protocol of an `/agent/<id>/...` route. Agent routes borrow
    /// a native `cli_key` only to select the conversion pipeline; this field
    /// keeps the real source protocol independent of that borrowed identity.
    pub(super) source_protocol_override: Option<AiProtocol>,
    /// Set for `/plugin/<provider_id>/...` routes. The persona engine scopes
    /// by `plugin:<id>` rather than the borrowed `cli_key` of the conversion
    /// pipeline.
    pub(super) plugin_provider_id: Option<String>,
    /// Set when an Antigravity `@effort-<level>` model was unwrapped into a
    /// base model plus an explicit `reasoning_effort`. The OpenAI Chat compat
    /// pass must keep that client-supplied effort even for providers that
    /// would otherwise strip `reasoning_effort`.
    pub(super) preserve_explicit_reasoning_effort: bool,
}

impl GatewayRoute {
    /// The identity logs, hooks and middleware see. Agent routes must never be
    /// reported as the native CLI whose pipeline they borrow.
    pub(super) fn identity_label(&self) -> String {
        self.agent_id
            .as_deref()
            .map(|agent_id| format!("agent:{agent_id}"))
            .unwrap_or_else(|| self.cli_key.as_str().to_string())
    }

    pub(super) fn is_agent(&self) -> bool {
        self.agent_id.is_some()
    }

    /// The scope key the prompt persona engine matches against.
    ///
    /// An explicit `x-magpie-caller-agent` header wins so a caller can route
    /// its own persona; otherwise the route's own identity decides. Plugin
    /// routes must report `plugin:<provider_id>`, never the `cli_key` whose
    /// conversion pipeline they borrow (e.g. `/plugin/demo/v1/chat/completions`
    /// borrows Kimi but is not the Kimi CLI).
    pub(super) fn persona_target_key(&self, request: &DebugHttpRequest) -> String {
        if let Some(value) = request
            .headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("x-magpie-caller-agent"))
            .map(|(_, value)| value.trim())
            .filter(|value| !value.is_empty())
        {
            return super::upstream::percent_decode(value);
        }
        if let Some(agent_id) = self.agent_id.as_deref() {
            return format!("agent:{agent_id}");
        }
        if let Some(provider_id) = self.plugin_provider_id.as_deref() {
            return format!("plugin:{provider_id}");
        }
        self.cli_key.as_str().to_string()
    }
}

/// A `/agent/<id>/...` route served for a plugin CLI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct AgentRoute {
    pub(super) agent_id: String,
    pub(super) forwarded_path: String,
    pub(super) query: Option<String>,
    pub(super) kind: AgentRouteKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AgentRouteKind {
    Probe,
    Models,
    /// Google's documented telemetry ping (`/v1beta:recordTelemetry`). It is
    /// answered locally and must never reach provider selection.
    Telemetry,
    Inference {
        source_protocol: AiProtocol,
        cli_key: GatewayCliKey,
    },
}

impl AgentRoute {
    pub(super) fn into_gateway_route(self) -> GatewayRoute {
        let cli_key = match self.kind {
            AgentRouteKind::Inference { cli_key, .. } => cli_key,
            // Probes, models and telemetry never reach this path; using Chat
            // keeps the conversion total for callers that only ask for a
            // route.
            AgentRouteKind::Probe | AgentRouteKind::Models | AgentRouteKind::Telemetry => {
                GatewayCliKey::Kimi
            }
        };
        let source_protocol_override = match self.kind {
            AgentRouteKind::Inference {
                source_protocol, ..
            } => Some(source_protocol),
            AgentRouteKind::Probe | AgentRouteKind::Models | AgentRouteKind::Telemetry => None,
        };
        GatewayRoute {
            cli_key,
            route_name: "agent",
            forwarded_path: self.forwarded_path,
            query: self.query,
            agent_id: Some(self.agent_id),
            source_protocol_override,
            plugin_provider_id: None,
            preserve_explicit_reasoning_effort: false,
        }
    }
}

pub(super) fn match_agent_route(request_target: &str) -> Option<AgentRoute> {
    let (path, query) = split_request_target(request_target);
    let rest = path.strip_prefix("/agent/")?;
    let (agent_id, tail) = match rest.split_once('/') {
        Some((agent_id, tail)) => (agent_id, format!("/{tail}")),
        None => (rest, String::new()),
    };
    if agent_id.trim().is_empty() || agent_id.contains("..") {
        return None;
    }
    let (kind, forwarded_path) = match tail.as_str() {
        "" | "/" | "/v1" | "/v1/" | "/v1beta" | "/v1beta/" => (AgentRouteKind::Probe, tail.clone()),
        "/v1/models" => (AgentRouteKind::Models, tail.clone()),
        // Antigravity reports usage at `POST /v1beta:recordTelemetry`.
        tail if tail.starts_with("/v1beta:") => (AgentRouteKind::Telemetry, tail.to_string()),
        "/v1/chat/completions" => (
            AgentRouteKind::Inference {
                source_protocol: AiProtocol::OpenAiChat,
                cli_key: GatewayCliKey::Kimi,
            },
            tail.clone(),
        ),
        "/v1/responses" | "/v1/responses/compact" => (
            AgentRouteKind::Inference {
                source_protocol: AiProtocol::OpenAiResponses,
                cli_key: GatewayCliKey::Grok,
            },
            tail.clone(),
        ),
        "/v1/messages" | "/v1/messages/count_tokens" => (
            AgentRouteKind::Inference {
                source_protocol: AiProtocol::AnthropicMessages,
                cli_key: GatewayCliKey::Claude,
            },
            tail.clone(),
        ),
        tail if is_gemini_versioned_path(tail)
            && (tail.contains(":generateContent") || tail.contains(":streamGenerateContent")) =>
        {
            (
                AgentRouteKind::Inference {
                    source_protocol: AiProtocol::GeminiNative,
                    cli_key: GatewayCliKey::Gemini,
                },
                tail.to_string(),
            )
        }
        _ => return None,
    };
    Some(AgentRoute {
        agent_id: agent_id.to_string(),
        forwarded_path,
        query,
        kind,
    })
}

pub(super) fn match_gateway_route(request_target: &str) -> Option<GatewayRoute> {
    let (path, query) = split_request_target(request_target);
    match strip_cli_prefix(&path, "/claude-desktop") {
        Some(forwarded_path) => Some(GatewayRoute {
            cli_key: GatewayCliKey::ClaudeDesktop,
            route_name: "claude_desktop",
            forwarded_path,
            query,
            agent_id: None,
            source_protocol_override: None,
            preserve_explicit_reasoning_effort: false,
            plugin_provider_id: None,
        }),
        None => match strip_cli_prefix(&path, "/anthropic") {
            Some(forwarded_path) => Some(GatewayRoute {
                cli_key: GatewayCliKey::Claude,
                route_name: "anthropic",
                forwarded_path,
                query,
                agent_id: None,
                source_protocol_override: None,
                preserve_explicit_reasoning_effort: false,
                plugin_provider_id: None,
            }),
            None => match strip_cli_prefix(&path, "/openai") {
                Some(forwarded_path)
                    if forwarded_path == "/v1" || forwarded_path.starts_with("/v1/") =>
                {
                    Some(GatewayRoute {
                        cli_key: GatewayCliKey::Codex,
                        route_name: "openai-compatible",
                        forwarded_path,
                        query,
                        agent_id: None,
                        source_protocol_override: None,
                        preserve_explicit_reasoning_effort: false,
                        plugin_provider_id: None,
                    })
                }
                _ => match strip_cli_prefix(&path, "/grok") {
                    Some(forwarded_path)
                        if matches!(forwarded_path.as_str(), "/v1" | "/v1/responses") =>
                    {
                        Some(GatewayRoute {
                            cli_key: GatewayCliKey::Grok,
                            route_name: "grok",
                            forwarded_path,
                            query,
                            agent_id: None,
                            source_protocol_override: None,
                            preserve_explicit_reasoning_effort: false,
                            plugin_provider_id: None,
                        })
                    }
                    _ => match strip_cli_prefix(&path, "/kimi") {
                        Some(forwarded_path)
                            if matches!(
                                forwarded_path.as_str(),
                                "/v1" | "/v1/chat/completions"
                            ) =>
                        {
                            Some(GatewayRoute {
                                cli_key: GatewayCliKey::Kimi,
                                route_name: "kimi",
                                forwarded_path,
                                query,
                                agent_id: None,
                                source_protocol_override: None,
                                preserve_explicit_reasoning_effort: false,
                                plugin_provider_id: None,
                            })
                        }
                        _ => match strip_cli_prefix(&path, "/gemini") {
                            Some(forwarded_path) if is_gemini_versioned_path(&forwarded_path) => {
                                Some(GatewayRoute {
                                    cli_key: GatewayCliKey::Gemini,
                                    route_name: "gemini",
                                    forwarded_path,
                                    query,
                                    agent_id: None,
                                    source_protocol_override: None,
                                    preserve_explicit_reasoning_effort: false,
                                    plugin_provider_id: None,
                                })
                            }
                            _ => match strip_cli_prefix(&path, "/antigravity") {
                                Some(forwarded_path)
                                    if is_gemini_versioned_path(&forwarded_path) =>
                                {
                                    Some(GatewayRoute {
                                        cli_key: GatewayCliKey::Antigravity,
                                        route_name: "antigravity",
                                        forwarded_path,
                                        query,
                                        agent_id: None,
                                        source_protocol_override: None,
                                        preserve_explicit_reasoning_effort: false,
                                        plugin_provider_id: None,
                                    })
                                }
                                _ => match_openai_chat_route(
                                    &path,
                                    "/workbuddy",
                                    GatewayCliKey::Workbuddy,
                                    "workbuddy",
                                    query.clone(),
                                )
                                .or_else(|| {
                                    match_openai_chat_route(
                                        &path,
                                        "/codebuddy",
                                        GatewayCliKey::Codebuddy,
                                        "codebuddy",
                                        query.clone(),
                                    )
                                }),
                            },
                        },
                    },
                },
            },
        },
    }
}

/// OpenAI-Chat-only takeover routes: the WorkBuddy family serves the same two
/// paths as Kimi (a bare `/v1` probe and `/v1/chat/completions`).
fn match_openai_chat_route(
    path: &str,
    prefix: &str,
    cli_key: GatewayCliKey,
    route_name: &'static str,
    query: Option<String>,
) -> Option<GatewayRoute> {
    let forwarded_path = strip_cli_prefix(path, prefix)?;
    if !matches!(forwarded_path.as_str(), "/v1" | "/v1/chat/completions") {
        return None;
    }
    Some(GatewayRoute {
        cli_key,
        route_name,
        forwarded_path,
        query,
        agent_id: None,
        source_protocol_override: None,
        preserve_explicit_reasoning_effort: false,
        plugin_provider_id: None,
    })
}

/// A `/plugin/<provider_id>/...` request. These routes bypass CLI takeover
/// and provider selection entirely: the path names the plugin provider, and
/// the gateway only converts protocols and forwards through the plugin host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PluginRoute {
    pub(super) provider_id: String,
    pub(super) forwarded_path: String,
    pub(super) query: Option<String>,
    pub(super) kind: PluginRouteKind,
    /// An account a Magpie root request pinned with `X-Magpie-Account`.
    /// `/plugin/*` routes never set it and keep their rotation behavior.
    pub(super) account_key: Option<String>,
    /// Whether the in-process Bun host's token may stand in for a plugin API
    /// key. Only Magpie's root inference surface sets this; direct
    /// `/plugin/*` routes keep requiring a user key when authentication is on.
    pub(super) allow_gateway_host_token: bool,
    /// Decoded video task id for `/v1/videos/{id}` and
    /// `/doubao/v3/contents/generations/tasks/{id}`. `None` on every other
    /// route, including video creation paths.
    pub(super) video_task_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PluginRouteKind {
    /// Local GET/HEAD health probe (`/plugin/<id>`, `/v1`, `/v1beta`).
    Probe,
    /// A model catalog: OpenAI's `GET /v1/models` or Gemini's
    /// `GET /v1beta/models` shape.
    Models { gemini: bool },
    /// An inference path. `source_protocol` is what the client speaks and
    /// `cli_key` is the gateway CLI family whose conversion pipeline matches
    /// that source protocol.
    Inference {
        source_protocol: AiProtocol,
        cli_key: GatewayCliKey,
    },
    /// A non-chat endpoint (embeddings, rerank, systemone, decisions, image
    /// generation/edits, audio speech/transcriptions/translations).
    /// `request_type` names the capability and `inbound_format` the wire
    /// format the client used.
    NonChat {
        request_type: GatewayRequestType,
        inbound_format: ChannelEndpointFormat,
    },
}

/// Match a non-chat endpoint path shared by `/plugin/<id>` and Magpie root
/// routes.
fn match_shared_non_chat_path(
    path: &str,
) -> Option<(GatewayRequestType, ChannelEndpointFormat)> {
    match path {
        "/v1/embeddings" => Some((
            GatewayRequestType::Embedding,
            ChannelEndpointFormat::OpenAiEmbeddings,
        )),
        "/v1/rerank" => Some((GatewayRequestType::Rerank, ChannelEndpointFormat::JinaRerank)),
        "/v1/systemone" => Some((
            GatewayRequestType::SystemOne,
            ChannelEndpointFormat::TypesafeSystemOne,
        )),
        "/v1/decisions" => Some((
            GatewayRequestType::Decisions,
            ChannelEndpointFormat::OpenAiDecisions,
        )),
        "/v1/images/generations" => Some((
            GatewayRequestType::ImageGeneration,
            ChannelEndpointFormat::OpenAiImageGeneration,
        )),
        "/v1/images/edits" => Some((
            GatewayRequestType::ImageEdit,
            ChannelEndpointFormat::OpenAiImageEdit,
        )),
        "/v1/audio/speech" => Some((
            GatewayRequestType::AudioSpeech,
            ChannelEndpointFormat::OpenAiAudioSpeech,
        )),
        "/v1/audio/transcriptions" => Some((
            GatewayRequestType::AudioTranscriptions,
            ChannelEndpointFormat::OpenAiAudioTranscriptions,
        )),
        "/v1/audio/translations" => Some((
            GatewayRequestType::AudioTranslations,
            ChannelEndpointFormat::OpenAiAudioTranslations,
        )),
        "/v1/videos" => Some((
            GatewayRequestType::Video,
            ChannelEndpointFormat::OpenAiVideo,
        )),
        _ => None,
    }
}

/// Match a single video task path shared by the plugin surface:
/// `/v1/videos/{id}` (OpenAI) or
/// `/doubao/v3/contents/generations/tasks/{id}` (Seedance).
///
/// The id must be non-empty after percent-decoding and must not smuggle path
/// separators or traversal segments upstream.
fn match_video_task_item_path(
    path: &str,
) -> Option<(GatewayRequestType, ChannelEndpointFormat, String)> {
    let (prefix, inbound_format) = if path.starts_with("/v1/videos/") {
        ("/v1/videos/", ChannelEndpointFormat::OpenAiVideo)
    } else if path.starts_with("/doubao/v3/contents/generations/tasks/") {
        (
            "/doubao/v3/contents/generations/tasks/",
            ChannelEndpointFormat::SeedanceVideo,
        )
    } else {
        return None;
    };
    let raw_id = path.strip_prefix(prefix)?;
    let task_id = percent_decode(raw_id);
    if task_id.is_empty()
        || task_id == "."
        || task_id.contains('/')
        || task_id.contains('\\')
        || task_id.contains("..")
    {
        return None;
    }
    Some((GatewayRequestType::Video, inbound_format, task_id))
}

/// Match the path after a provider prefix (`/plugin/<provider_id>` removed).
///
/// Shared by the direct `/plugin/<id>/...` surface and the root compatibility
/// surface so both always accept exactly the same endpoint table. Returns the
/// route kind plus the decoded video task id for single-video-task paths.
pub(super) fn match_plugin_tail(tail: &str) -> Option<(PluginRouteKind, Option<String>)> {
    let kind = match tail {
        "" | "/" | "/v1" | "/v1/" | "/v1beta" | "/v1beta/" => PluginRouteKind::Probe,
        "/v1/models" => PluginRouteKind::Models { gemini: false },
        "/v1beta/models" => PluginRouteKind::Models { gemini: true },
        "/v1/chat/completions" => PluginRouteKind::Inference {
            source_protocol: AiProtocol::OpenAiChat,
            cli_key: GatewayCliKey::Kimi,
        },
        "/v1/responses" | "/v1/responses/compact" => PluginRouteKind::Inference {
            source_protocol: AiProtocol::OpenAiResponses,
            cli_key: GatewayCliKey::Grok,
        },
        "/v1/messages" | "/v1/messages/count_tokens" => PluginRouteKind::Inference {
            source_protocol: AiProtocol::AnthropicMessages,
            cli_key: GatewayCliKey::Claude,
        },
        "/jina/v1/embeddings" => PluginRouteKind::NonChat {
            request_type: GatewayRequestType::Embedding,
            inbound_format: ChannelEndpointFormat::JinaEmbeddings,
        },
        "/jina/v1/rerank" => PluginRouteKind::NonChat {
            request_type: GatewayRequestType::Rerank,
            inbound_format: ChannelEndpointFormat::JinaRerank,
        },
        "/typesafe/v1/systemone" => PluginRouteKind::NonChat {
            request_type: GatewayRequestType::SystemOne,
            inbound_format: ChannelEndpointFormat::TypesafeSystemOne,
        },
        "/doubao/v3/contents/generations/tasks" => PluginRouteKind::NonChat {
            request_type: GatewayRequestType::Video,
            inbound_format: ChannelEndpointFormat::SeedanceVideo,
        },
        tail if match_video_task_item_path(tail).is_some() => {
            let (request_type, inbound_format, _) =
                match_video_task_item_path(tail).expect("path matched above");
            PluginRouteKind::NonChat {
                request_type,
                inbound_format,
            }
        }
        tail if match_shared_non_chat_path(tail).is_some() => {
            let (request_type, inbound_format) =
                match_shared_non_chat_path(tail).expect("path matched above");
            PluginRouteKind::NonChat {
                request_type,
                inbound_format,
            }
        }
        tail if is_gemini_versioned_path(tail)
            && (tail.ends_with(":embedContent") || tail.ends_with(":batchEmbedContents")) =>
        {
            PluginRouteKind::NonChat {
                request_type: GatewayRequestType::Embedding,
                inbound_format: ChannelEndpointFormat::GeminiEmbeddings,
            }
        }
        tail if is_gemini_versioned_path(tail)
            && (tail.contains(":generateContent") || tail.contains(":streamGenerateContent")) =>
        {
            PluginRouteKind::Inference {
                source_protocol: AiProtocol::GeminiNative,
                cli_key: GatewayCliKey::Gemini,
            }
        }
        _ => return None,
    };
    Some((
        kind,
        match_video_task_item_path(tail).map(|(_, _, task_id)| task_id),
    ))
}

pub(super) fn match_plugin_route(request_target: &str) -> Option<PluginRoute> {
    let (path, query) = split_request_target(request_target);
    let rest = path.strip_prefix("/plugin/")?;
    let (provider_id, tail) = match rest.split_once('/') {
        Some((provider_id, tail)) => (provider_id, format!("/{tail}")),
        None => (rest, String::new()),
    };
    if provider_id.trim().is_empty() {
        return None;
    }
    let (kind, video_task_id) = match_plugin_tail(&tail)?;
    Some(PluginRoute {
        provider_id: provider_id.to_string(),
        forwarded_path: tail,
        query,
        kind,
        account_key: None,
        allow_gateway_host_token: false,
        video_task_id,
    })
}

/// Match the root compatibility surface (`/v1`, `/v1beta`, `/v1beta/models`,
/// `/v1/chat/completions`, ...) as a pure model-router plugin route.
///
/// `GET /` and `/v1/magpie/*` are deliberately excluded: the root path stays
/// with the web panel and `/v1/magpie/*` keeps its Magpie semantics. The
/// caller decides whether the switch is enabled and whether the request must
/// stay on the Magpie surface (trusted Bun host token).
pub(super) fn match_root_model_router_route(request_target: &str) -> Option<PluginRoute> {
    let (path, query) = split_request_target(request_target);
    if path.is_empty()
        || path == "/"
        || path == "/v1/magpie"
        || path.starts_with("/v1/magpie/")
    {
        return None;
    }
    let (kind, video_task_id) = match_plugin_tail(&path)?;
    Some(PluginRoute {
        provider_id: crate::plugins::model_router::MODEL_ROUTER_PROVIDER_ID.to_string(),
        forwarded_path: path,
        query,
        kind,
        account_key: None,
        allow_gateway_host_token: false,
        video_task_id,
    })
}

/// A root `/v1/*` request on the Magpie-compatible gateway surface.
///
/// Magpie's own gateway serves the model catalog, quota labels and the three
/// inference protocols at the root, with the model named
/// `<provider>/<model>` in the body. These routes are answered by, and only
/// ever target, plugin and custom channels; the native CLI takeover routes
/// keep their prefixes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct MagpieCompatRoute {
    pub(super) forwarded_path: String,
    pub(super) query: Option<String>,
    pub(super) kind: MagpieCompatRouteKind,
    /// Decoded video task id for `/v1/videos/{id}`. `None` on every other
    /// route, including video creation.
    pub(super) video_task_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MagpieCompatRouteKind {
    /// `GET`/`HEAD /v1/models`: the aggregated plugin and custom catalog.
    Models,
    /// `GET`/`HEAD /v1/magpie/quotas`: local subscription account labels.
    Quotas,
    /// `GET`/`HEAD /v1/magpie/route?session=...`: the route one session took.
    Route,
    /// `POST /v1/magpie/notify`: loopback-only notification dispatch for the
    /// Bun host, authenticated by the process-local host token.
    Notify,
    Inference {
        source_protocol: AiProtocol,
        cli_key: GatewayCliKey,
    },
    /// A root non-chat endpoint (`/v1/embeddings`, `/v1/rerank`,
    /// `/v1/systemone`, `/v1/decisions`, `/v1/images/generations`,
    /// `/v1/images/edits`, `/v1/audio/speech`, `/v1/audio/transcriptions`,
    /// `/v1/audio/translations`, `/v1/videos`) or a single video task path
    /// (`/v1/videos/{id}`).
    NonChat {
        request_type: GatewayRequestType,
        inbound_format: ChannelEndpointFormat,
    },
}

/// Classic OpenAI billing endpoints served locally for API-key self-service.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum BillingRouteKind {
    Subscription,
    Usage,
}

/// A matched billing route with its raw query string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct BillingRoute {
    pub(super) kind: BillingRouteKind,
    pub(super) query: Option<String>,
}

/// Match the classic OpenAI billing endpoints on every public prefix.
/// Trailing slashes are ignored.
pub(super) fn match_billing_route(request_target: &str) -> Option<BillingRoute> {
    let (path, query) = split_request_target(request_target);
    let normalized = path.trim_end_matches('/');
    let kind = match normalized {
        "/v1/dashboard/billing/subscription"
        | "/dashboard/billing/subscription"
        | "/plugin/model-router/v1/dashboard/billing/subscription" => {
            BillingRouteKind::Subscription
        }
        "/v1/dashboard/billing/usage"
        | "/dashboard/billing/usage"
        | "/plugin/model-router/v1/dashboard/billing/usage" => BillingRouteKind::Usage,
        _ => return None,
    };
    Some(BillingRoute { kind, query })
}

pub(super) fn match_magpie_compat_route(request_target: &str) -> Option<MagpieCompatRoute> {
    let (path, query) = split_request_target(request_target);
    let mut video_task_id = None;
    let kind = match path.as_str() {
        "/v1/models" => MagpieCompatRouteKind::Models,
        "/v1/chat/completions" => MagpieCompatRouteKind::Inference {
            source_protocol: AiProtocol::OpenAiChat,
            cli_key: GatewayCliKey::Kimi,
        },
        "/v1/responses" => MagpieCompatRouteKind::Inference {
            source_protocol: AiProtocol::OpenAiResponses,
            cli_key: GatewayCliKey::Grok,
        },
        "/v1/messages" => MagpieCompatRouteKind::Inference {
            source_protocol: AiProtocol::AnthropicMessages,
            cli_key: GatewayCliKey::Claude,
        },
        "/v1/magpie/quotas" => MagpieCompatRouteKind::Quotas,
        "/v1/magpie/route" => MagpieCompatRouteKind::Route,
        "/v1/magpie/notify" => MagpieCompatRouteKind::Notify,
        other if other.starts_with("/v1/videos/") => {
            let (request_type, inbound_format, task_id) = match_video_task_item_path(other)?;
            video_task_id = Some(task_id);
            MagpieCompatRouteKind::NonChat {
                request_type,
                inbound_format,
            }
        }
        other => match match_shared_non_chat_path(other) {
            Some((request_type, inbound_format)) => MagpieCompatRouteKind::NonChat {
                request_type,
                inbound_format,
            },
            None => return None,
        },
    };
    Some(MagpieCompatRoute {
        forwarded_path: path,
        query,
        kind,
        video_task_id,
    })
}

#[cfg(test)]
mod openai_chat_route_tests {
    use super::*;

    #[test]
    fn family_routes_accept_probe_and_chat_only() {
        for (prefix, cli_key, name) in [
            ("/workbuddy", GatewayCliKey::Workbuddy, "workbuddy"),
            ("/codebuddy", GatewayCliKey::Codebuddy, "codebuddy"),
        ] {
            // Drive the public entry point: it is what splits the query off
            // before `strip_cli_prefix` sees the path.
            let probe = match_gateway_route(&format!("{prefix}/v1")).expect("probe route");
            assert_eq!(probe.cli_key, cli_key);
            assert_eq!(probe.route_name, name);
            assert_eq!(probe.forwarded_path, "/v1");

            let chat = match_gateway_route(&format!("{prefix}/v1/chat/completions?trace=1"))
                .expect("chat route");
            assert_eq!(chat.cli_key, cli_key);
            assert_eq!(chat.forwarded_path, "/v1/chat/completions");
            assert_eq!(chat.query.as_deref(), Some("trace=1"));

            assert!(match_gateway_route(&format!("{prefix}/v1/responses")).is_none());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_desktop_route_strips_prefix_and_keeps_messages_path() {
        let route = match_gateway_route("/claude-desktop/v1/messages").expect("desktop route");
        assert_eq!(route.cli_key, GatewayCliKey::ClaudeDesktop);
        assert_eq!(route.route_name, "claude_desktop");
        assert_eq!(route.forwarded_path, "/v1/messages");

        let probe = match_gateway_route("/claude-desktop").expect("desktop probe route");
        assert_eq!(probe.cli_key, GatewayCliKey::ClaudeDesktop);
        assert_eq!(probe.forwarded_path, "/");
    }

    #[test]
    fn grok_route_accepts_probe_and_responses_only() {
        let probe = match_gateway_route("/grok/v1").expect("probe route");
        assert_eq!(probe.cli_key, GatewayCliKey::Grok);
        assert_eq!(probe.forwarded_path, "/v1");

        let responses = match_gateway_route("/grok/v1/responses?trace=1").expect("responses route");
        assert_eq!(responses.cli_key, GatewayCliKey::Grok);
        assert_eq!(responses.forwarded_path, "/v1/responses");
        assert_eq!(responses.query.as_deref(), Some("trace=1"));

        assert!(match_gateway_route("/grok/v1/chat/completions").is_none());
        assert!(match_gateway_route("/grok/v1/responses/compact").is_none());
    }

    #[test]
    fn plugin_routes_cover_the_common_client_endpoints() {
        let models = match_plugin_route("/plugin/demo/v1/models").expect("openai models");
        assert_eq!(models.kind, PluginRouteKind::Models { gemini: false });
        let gemini_models =
            match_plugin_route("/plugin/demo/v1beta/models?key=x").expect("gemini models");
        assert_eq!(gemini_models.kind, PluginRouteKind::Models { gemini: true });
        assert_eq!(gemini_models.query.as_deref(), Some("key=x"));

        for (path, protocol, cli_key) in [
            (
                "/plugin/demo/v1/responses/compact",
                AiProtocol::OpenAiResponses,
                GatewayCliKey::Grok,
            ),
            (
                "/plugin/demo/v1/messages/count_tokens",
                AiProtocol::AnthropicMessages,
                GatewayCliKey::Claude,
            ),
        ] {
            match match_plugin_route(path).expect(path).kind {
                PluginRouteKind::Inference {
                    source_protocol,
                    cli_key: route_cli,
                } => {
                    assert_eq!(source_protocol, protocol, "{path}");
                    assert_eq!(route_cli, cli_key, "{path}");
                }
                other => panic!("{path} matched {other:?}"),
            }
        }

        assert!(match_plugin_route("/plugin/demo/v1/messages/unknown").is_none());
    }

    #[test]
    fn magpie_compat_routes_cover_the_root_surface() {
        let models = match_magpie_compat_route("/v1/models?x=1").expect("models");
        assert_eq!(models.kind, MagpieCompatRouteKind::Models);
        assert_eq!(models.forwarded_path, "/v1/models");
        assert_eq!(models.query.as_deref(), Some("x=1"));

        for (path, protocol, cli_key) in [
            (
                "/v1/chat/completions",
                AiProtocol::OpenAiChat,
                GatewayCliKey::Kimi,
            ),
            (
                "/v1/responses",
                AiProtocol::OpenAiResponses,
                GatewayCliKey::Grok,
            ),
            (
                "/v1/messages",
                AiProtocol::AnthropicMessages,
                GatewayCliKey::Claude,
            ),
        ] {
            assert_eq!(
                match_magpie_compat_route(path).expect(path).kind,
                MagpieCompatRouteKind::Inference {
                    source_protocol: protocol,
                    cli_key,
                },
                "{path}"
            );
        }

        assert_eq!(
            match_magpie_compat_route("/v1/magpie/quotas")
                .expect("quotas")
                .kind,
            MagpieCompatRouteKind::Quotas
        );
        assert_eq!(
            match_magpie_compat_route("/v1/magpie/route?session=fp-1")
                .expect("route")
                .query
                .as_deref(),
            Some("session=fp-1")
        );
        assert_eq!(
            match_magpie_compat_route("/v1/magpie/notify")
                .expect("notify")
                .kind,
            MagpieCompatRouteKind::Notify
        );

        assert!(match_magpie_compat_route("/v1/responses/compact").is_none());
        assert!(match_magpie_compat_route("/v1/messages/count_tokens").is_none());
        assert!(match_magpie_compat_route("/openai/v1/models").is_none());
        assert!(match_magpie_compat_route("/plugin/demo/v1/models").is_none());
        assert!(match_magpie_compat_route("/v1").is_none());
    }

    #[test]
    fn plugin_routes_cover_non_chat_endpoints() {
        for (path, request_type, inbound_format) in [
            (
                "/plugin/demo/v1/embeddings",
                GatewayRequestType::Embedding,
                ChannelEndpointFormat::OpenAiEmbeddings,
            ),
            (
                "/plugin/demo/jina/v1/embeddings",
                GatewayRequestType::Embedding,
                ChannelEndpointFormat::JinaEmbeddings,
            ),
            (
                "/plugin/demo/v1/rerank",
                GatewayRequestType::Rerank,
                ChannelEndpointFormat::JinaRerank,
            ),
            (
                "/plugin/demo/jina/v1/rerank",
                GatewayRequestType::Rerank,
                ChannelEndpointFormat::JinaRerank,
            ),
            (
                "/plugin/demo/v1/systemone",
                GatewayRequestType::SystemOne,
                ChannelEndpointFormat::TypesafeSystemOne,
            ),
            (
                "/plugin/demo/typesafe/v1/systemone",
                GatewayRequestType::SystemOne,
                ChannelEndpointFormat::TypesafeSystemOne,
            ),
            (
                "/plugin/demo/v1/decisions",
                GatewayRequestType::Decisions,
                ChannelEndpointFormat::OpenAiDecisions,
            ),
            (
                "/plugin/demo/v1/images/generations",
                GatewayRequestType::ImageGeneration,
                ChannelEndpointFormat::OpenAiImageGeneration,
            ),
            (
                "/plugin/demo/v1/images/edits",
                GatewayRequestType::ImageEdit,
                ChannelEndpointFormat::OpenAiImageEdit,
            ),
            (
                "/plugin/demo/v1/audio/speech",
                GatewayRequestType::AudioSpeech,
                ChannelEndpointFormat::OpenAiAudioSpeech,
            ),
            (
                "/plugin/demo/v1/audio/transcriptions",
                GatewayRequestType::AudioTranscriptions,
                ChannelEndpointFormat::OpenAiAudioTranscriptions,
            ),
            (
                "/plugin/demo/v1/audio/translations",
                GatewayRequestType::AudioTranslations,
                ChannelEndpointFormat::OpenAiAudioTranslations,
            ),
            (
                "/plugin/demo/v1/videos",
                GatewayRequestType::Video,
                ChannelEndpointFormat::OpenAiVideo,
            ),
            (
                "/plugin/demo/doubao/v3/contents/generations/tasks",
                GatewayRequestType::Video,
                ChannelEndpointFormat::SeedanceVideo,
            ),
            (
                "/plugin/demo/v1beta/models/text-embedding-004:embedContent",
                GatewayRequestType::Embedding,
                ChannelEndpointFormat::GeminiEmbeddings,
            ),
            (
                "/plugin/demo/v1beta/models/text-embedding-004:batchEmbedContents?key=x",
                GatewayRequestType::Embedding,
                ChannelEndpointFormat::GeminiEmbeddings,
            ),
        ] {
            let route = match_plugin_route(path).unwrap_or_else(|| panic!("{path}"));
            assert_eq!(
                route.kind,
                PluginRouteKind::NonChat {
                    request_type,
                    inbound_format,
                },
                "{path}"
            );
        }
        // The chat surface keeps its own paths; non-chat routes never leak in.
        assert!(matches!(
            match_plugin_route("/plugin/demo/v1/chat/completions").expect("chat").kind,
            PluginRouteKind::Inference { .. }
        ));
        assert!(match_plugin_route("/plugin/demo/v1/embeddings/extra").is_none());
        assert!(match_plugin_route("/plugin/demo/v1beta/models/x:generateContent").is_some());
        assert!(match_plugin_route("/plugin/demo/v1beta/models/x:embedContents").is_none());
    }

    #[test]
    fn plugin_routes_cover_video_task_items_and_reject_bad_ids() {
        for (path, forwarded_path, inbound_format, task_id, query) in [
            (
                "/plugin/demo/v1/videos/video_123?trace=1",
                "/v1/videos/video_123",
                ChannelEndpointFormat::OpenAiVideo,
                "video_123",
                Some("trace=1"),
            ),
            (
                "/plugin/demo/doubao/v3/contents/generations/tasks/task-abc",
                "/doubao/v3/contents/generations/tasks/task-abc",
                ChannelEndpointFormat::SeedanceVideo,
                "task-abc",
                None,
            ),
        ] {
            let route = match_plugin_route(path).unwrap_or_else(|| panic!("{path}"));
            assert_eq!(
                route.kind,
                PluginRouteKind::NonChat {
                    request_type: GatewayRequestType::Video,
                    inbound_format,
                },
                "{path}"
            );
            assert_eq!(route.forwarded_path, forwarded_path);
            assert_eq!(route.video_task_id.as_deref(), Some(task_id));
            assert_eq!(route.query.as_deref(), query);
        }

        let encoded = match_plugin_route("/plugin/demo/v1/videos/task%201").expect("encoded id");
        assert_eq!(encoded.video_task_id.as_deref(), Some("task 1"));
        assert_eq!(
            match_plugin_route("/plugin/demo/v1/videos")
                .expect("create path")
                .video_task_id,
            None
        );

        for bad_path in [
            "/plugin/demo/v1/videos/",
            "/plugin/demo/doubao/v3/contents/generations/tasks/",
            "/plugin/demo/v1/videos/..",
            "/plugin/demo/v1/videos/a..b",
            "/plugin/demo/v1/videos/a%2Fb",
            "/plugin/demo/v1/videos/a/b",
            "/plugin/demo/doubao/v3/contents/generations/tasks/..%2Fsecret",
        ] {
            assert!(match_plugin_route(bad_path).is_none(), "{bad_path}");
        }
    }

    #[test]
    fn magpie_compat_routes_cover_non_chat_endpoints() {
        for (path, request_type, inbound_format) in [
            (
                "/v1/embeddings",
                GatewayRequestType::Embedding,
                ChannelEndpointFormat::OpenAiEmbeddings,
            ),
            (
                "/v1/rerank",
                GatewayRequestType::Rerank,
                ChannelEndpointFormat::JinaRerank,
            ),
            (
                "/v1/systemone",
                GatewayRequestType::SystemOne,
                ChannelEndpointFormat::TypesafeSystemOne,
            ),
            (
                "/v1/decisions",
                GatewayRequestType::Decisions,
                ChannelEndpointFormat::OpenAiDecisions,
            ),
            (
                "/v1/images/generations",
                GatewayRequestType::ImageGeneration,
                ChannelEndpointFormat::OpenAiImageGeneration,
            ),
            (
                "/v1/images/edits",
                GatewayRequestType::ImageEdit,
                ChannelEndpointFormat::OpenAiImageEdit,
            ),
            (
                "/v1/audio/speech",
                GatewayRequestType::AudioSpeech,
                ChannelEndpointFormat::OpenAiAudioSpeech,
            ),
            (
                "/v1/audio/transcriptions",
                GatewayRequestType::AudioTranscriptions,
                ChannelEndpointFormat::OpenAiAudioTranscriptions,
            ),
            (
                "/v1/audio/translations",
                GatewayRequestType::AudioTranslations,
                ChannelEndpointFormat::OpenAiAudioTranslations,
            ),
            (
                "/v1/videos",
                GatewayRequestType::Video,
                ChannelEndpointFormat::OpenAiVideo,
            ),
        ] {
            assert_eq!(
                match_magpie_compat_route(path).unwrap_or_else(|| panic!("{path}")).kind,
                MagpieCompatRouteKind::NonChat {
                    request_type,
                    inbound_format,
                },
                "{path}"
            );
        }
        let task_route =
            match_magpie_compat_route("/v1/videos/video_123?trace=1").expect("video task");
        assert_eq!(
            task_route.kind,
            MagpieCompatRouteKind::NonChat {
                request_type: GatewayRequestType::Video,
                inbound_format: ChannelEndpointFormat::OpenAiVideo,
            }
        );
        assert_eq!(task_route.video_task_id.as_deref(), Some("video_123"));
        assert_eq!(task_route.query.as_deref(), Some("trace=1"));
        let encoded = match_magpie_compat_route("/v1/videos/task%201").expect("encoded id");
        assert_eq!(encoded.video_task_id.as_deref(), Some("task 1"));
        assert_eq!(
            match_magpie_compat_route("/v1/videos")
                .expect("video create path")
                .video_task_id,
            None
        );

        assert!(match_magpie_compat_route("/v1/embeddings/extra").is_none());
        for bad_path in [
            "/v1/videos/",
            "/v1/videos/..",
            "/v1/videos/a..b",
            "/v1/videos/a%2Fb",
            "/v1/videos/a/b",
            "/doubao/v3/contents/generations/tasks/task-abc",
        ] {
            assert!(
                match_magpie_compat_route(bad_path).is_none(),
                "{bad_path}"
            );
        }
    }

    #[test]
    fn kimi_route_accepts_probe_and_chat_only() {
        let probe = match_gateway_route("/kimi/v1").expect("probe route");
        assert_eq!(probe.cli_key, GatewayCliKey::Kimi);
        assert_eq!(probe.forwarded_path, "/v1");

        let chat = match_gateway_route("/kimi/v1/chat/completions?trace=1").expect("chat route");
        assert_eq!(chat.cli_key, GatewayCliKey::Kimi);
        assert_eq!(chat.forwarded_path, "/v1/chat/completions");
        assert_eq!(chat.query.as_deref(), Some("trace=1"));

        assert!(match_gateway_route("/kimi/v1/responses").is_none());
        assert!(match_gateway_route("/kimi/v1/messages").is_none());
    }

    #[test]
    fn persona_target_key_prefers_header_then_route_identity() {
        let plugin_route =
            match_plugin_route("/plugin/demo/v1/chat/completions").expect("plugin route");
        assert_eq!(
            plugin_route.kind,
            PluginRouteKind::Inference {
                source_protocol: AiProtocol::OpenAiChat,
                cli_key: GatewayCliKey::Kimi,
            }
        );
        // `/plugin/<id>` routes borrow Kimi's chat pipeline, but the persona
        // engine must scope them by provider, not by that borrowed CLI key.
        let plugin_gateway = GatewayRoute {
            cli_key: GatewayCliKey::Kimi,
            route_name: "plugin",
            forwarded_path: plugin_route.forwarded_path.clone(),
            query: None,
            agent_id: None,
            source_protocol_override: None,
            preserve_explicit_reasoning_effort: false,
            plugin_provider_id: Some(plugin_route.provider_id.clone()),
        };
        let request = DebugHttpRequest {
            id: 1,
            method: "POST".to_string(),
            path: "/plugin/demo/v1/chat/completions".to_string(),
            headers: Vec::new(),
            body: b"{}".to_vec(),
        };
        assert_eq!(plugin_gateway.persona_target_key(&request), "plugin:demo");

        let with_header = DebugHttpRequest {
            headers: vec![(
                "X-Magpie-Caller-Agent".to_string(),
                "agent%3Afoo".to_string(),
            )],
            ..request.clone()
        };
        assert_eq!(plugin_gateway.persona_target_key(&with_header), "agent:foo");

        let native = match_gateway_route("/kimi/v1/chat/completions").expect("native route");
        assert_eq!(native.persona_target_key(&request), "kimi");

        let agent = match_agent_route("/agent/my_agent/v1/messages")
            .expect("agent route")
            .into_gateway_route();
        assert_eq!(agent.persona_target_key(&request), "agent:my_agent");
    }

    #[test]
    fn build_target_url_strips_full_endpoint_suffixes_from_base_path() {
        for (case, base, forwarded, query, expected) in [
            (
                "v1_chat_completions_base_with_messages_path",
                "https://opencode.ai/zen/go/v1/chat/completions",
                "/v1/messages",
                None,
                "https://opencode.ai/zen/go/v1/messages",
            ),
            (
                "chat_completions_base_with_messages_path",
                "https://host.example/chat/completions",
                "/v1/messages",
                None,
                "https://host.example/v1/messages",
            ),
            (
                "case_insensitive_and_trailing_slash",
                "https://host.example/API/V1/Chat/Completions/",
                "/v1/chat/completions",
                Some("trace=1"),
                "https://host.example/API/v1/chat/completions?trace=1",
            ),
            (
                "prefixed_chat_completions_base_keeps_prefix",
                "https://host.example/api/v1/chat/completions",
                "/v1/chat/completions",
                None,
                "https://host.example/api/v1/chat/completions",
            ),
            (
                "v1_messages_base_self_heals",
                "https://host.example/v1/messages",
                "/v1/messages",
                None,
                "https://host.example/v1/messages",
            ),
            (
                "claude_v1_messages_base_strips_full_endpoint_suffix",
                "https://host.example/claude/v1/messages/",
                "/v1/messages",
                None,
                "https://host.example/v1/messages",
            ),
            (
                "api_prefixed_v1_messages_base_keeps_api_prefix",
                "https://host.example/api/v1/messages",
                "/v1/messages",
                None,
                "https://host.example/api/v1/messages",
            ),
            (
                "v1_responses_base_self_heals",
                "https://host.example/v1/responses",
                "/v1/responses",
                None,
                "https://host.example/v1/responses",
            ),
            (
                "responses_base_with_v1_responses_path",
                "https://host.example/responses",
                "/v1/responses",
                None,
                "https://host.example/v1/responses",
            ),
            (
                "prefixed_v1_responses_base_keeps_prefix",
                "https://host.example/api/v1/responses",
                "/v1/responses",
                None,
                "https://host.example/api/v1/responses",
            ),
            (
                "uppercase_responses_suffix",
                "https://host.example/API/V1/Responses/",
                "/v1/responses/compact",
                None,
                "https://host.example/API/v1/responses/compact",
            ),
            (
                "v1_responses_compact_base_keeps_api_prefix",
                "https://host.example/API/v1/responses/compact",
                "/v1/responses/compact",
                None,
                "https://host.example/API/v1/responses/compact",
            ),
            (
                "responses_compact_base_with_v1_compact_path",
                "https://host.example/responses/compact",
                "/v1/responses/compact",
                None,
                "https://host.example/v1/responses/compact",
            ),
            (
                "v1_messages_count_tokens_base_keeps_api_prefix",
                "https://host.example/API/v1/messages/count_tokens",
                "/v1/messages/count_tokens",
                None,
                "https://host.example/API/v1/messages/count_tokens",
            ),
            (
                "messages_count_tokens_base_with_v1_path",
                "https://host.example/messages/count_tokens",
                "/v1/messages/count_tokens",
                None,
                "https://host.example/v1/messages/count_tokens",
            ),
            (
                "v1_messages_count_tokens_self_heals",
                "https://host.example/v1/messages/count_tokens/",
                "/v1/messages/count_tokens",
                None,
                "https://host.example/v1/messages/count_tokens",
            ),
            (
                "plain_v1_version_dedup_is_unchanged",
                "https://host.example/v1",
                "/v1/messages",
                Some("a=1"),
                "https://host.example/v1/messages?a=1",
            ),
            (
                "plain_v1beta_version_dedup_is_unchanged",
                "https://host.example/v1beta",
                "/v1beta/models/gemini:generateContent",
                None,
                "https://host.example/v1beta/models/gemini:generateContent",
            ),
            (
                "plain_v1alpha_version_dedup_is_unchanged",
                "https://host.example/v1alpha",
                "/v1alpha/models/gemini:generateContent",
                None,
                "https://host.example/v1alpha/models/gemini:generateContent",
            ),
            (
                "ordinary_prefix_join_is_unchanged",
                "https://host.example/custom",
                "/v1/messages",
                None,
                "https://host.example/custom/v1/messages",
            ),
        ] {
            assert_eq!(
                build_target_url(base, forwarded, query).unwrap().to_string(),
                expected,
                "{case}"
            );
        }
    }

    #[test]
    fn normalize_gemini_model_id_cases() {
        for (input, expected) in [
            ("models/gemini-2.5-pro", "gemini-2.5-pro"),
            ("gemini-2.5-pro", "gemini-2.5-pro"),
            ("/models/gemini-2.5-flash", "gemini-2.5-flash"),
            ("models/tunedModels/my-tuned", "tunedModels/my-tuned"),
            ("//models/gemini-2.5-flash", "/models/gemini-2.5-flash"),
            ("", ""),
        ] {
            assert_eq!(normalize_gemini_model_id(input), expected, "{input}");
        }
    }

    #[test]
    fn normalize_gemini_base_path_cases() {
        for (raw_path, expected) in [
            ("", ""),
            ("/", ""),
            ("/v1beta", ""),
            ("/v1beta/", ""),
            ("/v1", ""),
            ("/v1/", ""),
            ("/v1alpha", ""),
            ("/v1beta/openai", ""),
            ("/v1/openai", ""),
            ("/openai", ""),
            ("/v1beta/models", ""),
            ("/v1/models", ""),
            ("/models", ""),
            ("/v1beta/openai/chat/completions", ""),
            ("/v1/openai/chat/completions", ""),
            ("/openai/chat/completions", ""),
            ("/v1beta/openai/responses", ""),
            ("/v1/openai/responses", ""),
            ("/openai/responses", ""),
            ("/v1beta/models/gemini-2.5-pro:generateContent", ""),
            ("/v1/models/gemini-2.5-pro:streamGenerateContent", ""),
            ("/models/gemini-2.5-pro:generateContent", ""),
            ("/v1beta/models/", ""),
            ("/google/v1beta", "/google"),
            ("/google/v1", "/google"),
            ("/google/v1beta/models", "/google"),
            ("/google/v1/models", "/google"),
            ("/google/models", "/google"),
            ("/google/v1beta/openai", "/google"),
            ("/google/v1/openai", "/google"),
            ("/google/openai", "/google"),
            ("/google/v1beta/openai/chat/completions", "/google"),
            ("/google/v1/openai/chat/completions", "/google"),
            ("/google/openai/chat/completions", "/google"),
            ("/google/v1beta/openai/responses", "/google"),
            ("/google/v1/openai/responses", "/google"),
            ("/google/openai/responses", "/google"),
            ("/google/v1beta/models/gemini-2.5-pro:generateContent", "/google"),
            ("/google/v1/models/gemini-2.5-pro:streamGenerateContent", "/google"),
            ("/google/models/gemini-2.5-pro:generateContent", "/google"),
            ("/custom/path", "/custom/path"),
            ("/custom/path/", "/custom/path"),
        ] {
            assert_eq!(normalize_gemini_base_path(raw_path), expected, "{raw_path}");
        }
    }

    #[test]
    fn should_normalize_gemini_full_url_cases() {
        let parse = |url: &str| reqwest::Url::parse(url).unwrap();
        for url in [
            "https://generativelanguage.googleapis.com/",
            "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-pro:generateContent",
            "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-pro:streamGenerateContent",
            "https://relay.example/v1/models/gemini-2.5-pro:generateContent",
            "https://relay.example/models/gemini-2.5-pro:streamGenerateContent",
            "https://relay.example/v1beta/openai/chat/completions",
            "https://relay.example/v1beta/openai/responses",
            "https://relay.example/v1/openai/chat/completions",
            "https://relay.example/v1/openai/responses",
            "https://relay.example/openai/chat/completions",
            "https://relay.example/openai/responses",
            "https://generativelanguage.googleapis.com/v1",
            "https://generativelanguage.googleapis.com/v1beta",
            "https://generativelanguage.googleapis.com/v1beta/",
            "https://generativelanguage.googleapis.com/models",
            "https://generativelanguage.googleapis.com/v1beta/models",
            "https://generativelanguage.googleapis.com/v1beta/openai",
            "https://generativelanguage.googleapis.com/v1/openai",
            "https://generativelanguage.googleapis.com/v1/models",
            "https://us-central1-aiplatform.googleapis.com/v1",
            "https://us-central1-aiplatform.googleapis.com/v1beta",
            "https://aiplatform.googleapis.com/v1",
        ] {
            assert!(should_normalize_gemini_full_url(&parse(url)), "{url}");
        }
        for url in [
            "https://gateway.ai.cloudflare.com/v1/account/gateway/google-vertex-ai/v1/projects/project/locations/us-central1/publishers/google/models/gemini-3.1-pro-preview:streamGenerateContent",
            "https://us-central1-aiplatform.googleapis.com/v1/projects/project/locations/us-central1/publishers/google/models/gemini-2.5-pro:generateContent",
            "https://relay.example/custom/generate-content",
            "https://relay.example/custom/models/invoke",
            "https://relay.example/v1/models/invoke",
            "https://relay.example/v1beta/models/route",
            "https://relay.example/custom/v1",
            "https://relay.example/custom/v1beta",
            "https://relay.example/custom/models",
            "https://relay.example/custom/v1/models",
            "https://relay.example/custom/v1beta/models",
            "https://relay.example/custom/openai",
            "https://relay.example/custom/v1/openai",
            "https://aiplatform.example.com/v1",
            "https://notgenerativelanguage.googleapis.com/v1beta",
        ] {
            assert!(!should_normalize_gemini_full_url(&parse(url)), "{url}");
        }
    }

    #[test]
    fn resolve_gemini_native_url_builds_and_normalizes_endpoints() {
        let generate = "/v1beta/models/gemini-2.5-pro:generateContent";
        for (case, base, api_version, model, streaming, is_full_url, extra_query, expected) in [
            (
                "non_full_url_strips_version_root",
                "https://generativelanguage.googleapis.com/v1beta",
                "v1beta",
                "gemini-2.5-pro",
                false,
                false,
                None,
                format!("https://generativelanguage.googleapis.com{generate}"),
            ),
            (
                "openai_compat_base_with_custom_prefix",
                "https://proxy.example.com/google/v1beta/openai/chat/completions",
                "v1beta",
                "models/gemini-2.5-flash",
                true,
                false,
                None,
                "https://proxy.example.com/google/v1beta/models/gemini-2.5-flash:streamGenerateContent?alt=sse".to_string(),
            ),
            (
                "structured_full_url_v1beta_models_method_is_rewritten",
                "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-pro:generateContent",
                "v1beta",
                "gemini-2.5-flash",
                true,
                true,
                None,
                "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-flash:streamGenerateContent?alt=sse".to_string(),
            ),
            (
                "structured_full_url_on_relay_is_rewritten",
                "https://relay.example/v1/models/gemini-2.5-pro:generateContent",
                "v1beta",
                "gemini-2.5-flash",
                true,
                true,
                None,
                "https://relay.example/v1beta/models/gemini-2.5-flash:streamGenerateContent?alt=sse".to_string(),
            ),
            (
                "google_host_v1_suffix",
                "https://generativelanguage.googleapis.com/v1",
                "v1beta",
                "gemini-2.5-flash",
                true,
                true,
                None,
                "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-flash:streamGenerateContent?alt=sse".to_string(),
            ),
            (
                "google_host_models_suffix",
                "https://generativelanguage.googleapis.com/models",
                "v1beta",
                "gemini-2.5-flash",
                true,
                true,
                None,
                "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-flash:streamGenerateContent?alt=sse".to_string(),
            ),
            (
                "regional_aiplatform_v1_suffix",
                "https://us-central1-aiplatform.googleapis.com/v1",
                "v1beta",
                "gemini-2.5-flash",
                true,
                true,
                None,
                "https://us-central1-aiplatform.googleapis.com/v1beta/models/gemini-2.5-flash:streamGenerateContent?alt=sse".to_string(),
            ),
            (
                "non_full_url_strips_relay_v1beta_suffix",
                "https://relay.example/custom/v1beta",
                "v1beta",
                "gemini-2.5-flash",
                true,
                false,
                None,
                "https://relay.example/custom/v1beta/models/gemini-2.5-flash:streamGenerateContent?alt=sse".to_string(),
            ),
            (
                "non_full_url_strips_relay_v1_suffix",
                "https://relay.example/custom/v1",
                "v1beta",
                "gemini-2.5-flash",
                true,
                false,
                None,
                "https://relay.example/custom/v1beta/models/gemini-2.5-flash:streamGenerateContent?alt=sse".to_string(),
            ),
            (
                "api_version_and_model_are_normalized",
                "https://generativelanguage.googleapis.com/v1/",
                "/v1beta/",
                "models/gemini-2.5-pro",
                false,
                false,
                Some("key=k"),
                "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-pro:generateContent?key=k".to_string(),
            ),
            (
                "empty_api_version_defaults_to_v1beta",
                "https://generativelanguage.googleapis.com",
                "",
                "gemini-2.5-pro",
                false,
                false,
                None,
                "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-pro:generateContent".to_string(),
            ),
            (
                "base_query_and_extra_query_merge_with_alt_sse_once",
                "https://generativelanguage.googleapis.com/v1beta?base=1",
                "v1beta",
                "gemini-2.5-flash",
                true,
                false,
                Some("trace=1"),
                "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-flash:streamGenerateContent?base=1&trace=1&alt=sse".to_string(),
            ),
            (
                "caller_supplied_alt_is_not_duplicated",
                "https://generativelanguage.googleapis.com/v1beta",
                "v1beta",
                "gemini-2.5-flash",
                true,
                false,
                Some("alt=sse&trace=1"),
                "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-flash:streamGenerateContent?alt=sse&trace=1".to_string(),
            ),
            (
                "base_url_supplied_alt_is_not_duplicated",
                "https://generativelanguage.googleapis.com/v1beta?alt=sse",
                "v1beta",
                "gemini-2.5-flash",
                true,
                false,
                Some("trace=1"),
                "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-flash:streamGenerateContent?alt=sse&trace=1".to_string(),
            ),
            (
                "base_url_alt_value_is_respected",
                "https://generativelanguage.googleapis.com/v1beta?alt=json",
                "v1beta",
                "gemini-2.5-flash",
                true,
                false,
                None,
                "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-flash:streamGenerateContent?alt=json".to_string(),
            ),
            (
                "fragment_is_stripped",
                "https://generativelanguage.googleapis.com/v1beta#frag",
                "v1beta",
                "gemini-2.5-pro",
                false,
                false,
                None,
                format!("https://generativelanguage.googleapis.com{generate}"),
            ),
        ] {
            assert_eq!(
                resolve_gemini_native_url(
                    base,
                    api_version,
                    model,
                    streaming,
                    is_full_url,
                    extra_query,
                ),
                expected,
                "{case}"
            );
        }
    }

    #[test]
    fn resolve_gemini_native_url_preserves_opaque_and_vertex_full_urls() {
        for (case, base, expected) in [
            (
                "opaque_custom_path",
                "https://relay.example/custom/generate-content",
                "https://relay.example/custom/generate-content?alt=sse",
            ),
            (
                "cloudflare_vertex_ai_publisher_path",
                "https://gateway.ai.cloudflare.com/v1/account/gateway/google-vertex-ai/v1/projects/project/locations/us-central1/publishers/google/models/gemini-3.1-pro-preview:streamGenerateContent",
                "https://gateway.ai.cloudflare.com/v1/account/gateway/google-vertex-ai/v1/projects/project/locations/us-central1/publishers/google/models/gemini-3.1-pro-preview:streamGenerateContent?alt=sse",
            ),
            (
                "opaque_models_segment",
                "https://relay.example/custom/models/invoke",
                "https://relay.example/custom/models/invoke?alt=sse",
            ),
            (
                "opaque_v1_models_prefix",
                "https://relay.example/v1/models/invoke",
                "https://relay.example/v1/models/invoke?alt=sse",
            ),
            (
                "opaque_v1beta_models_prefix",
                "https://relay.example/v1beta/models/route",
                "https://relay.example/v1beta/models/route?alt=sse",
            ),
            (
                "opaque_v1_suffix",
                "https://relay.example/custom/v1",
                "https://relay.example/custom/v1?alt=sse",
            ),
            (
                "opaque_models_suffix",
                "https://relay.example/custom/models",
                "https://relay.example/custom/models?alt=sse",
            ),
            (
                "opaque_v1_models_suffix",
                "https://relay.example/custom/v1/models",
                "https://relay.example/custom/v1/models?alt=sse",
            ),
            (
                "opaque_openai_suffix_non_google",
                "https://relay.example/custom/openai",
                "https://relay.example/custom/openai?alt=sse",
            ),
            (
                "non_google_aiplatform_lookalike",
                "https://aiplatform.example.com/v1",
                "https://aiplatform.example.com/v1?alt=sse",
            ),
            (
                "opaque_bare_v1beta_suffix",
                "https://relay.example/custom/v1beta",
                "https://relay.example/custom/v1beta?alt=sse",
            ),
            (
                "opaque_v1beta_models_suffix_no_method",
                "https://relay.example/custom/v1beta/models",
                "https://relay.example/custom/v1beta/models?alt=sse",
            ),
            (
                "opaque_base_query_merges_with_alt_sse",
                "https://relay.example/custom/generate-content?key=abc",
                "https://relay.example/custom/generate-content?key=abc&alt=sse",
            ),
            (
                "opaque_base_query_alt_is_not_duplicated",
                "https://relay.example/custom/generate-content?alt=sse",
                "https://relay.example/custom/generate-content?alt=sse",
            ),
        ] {
            assert_eq!(
                resolve_gemini_native_url(
                    base,
                    "v1beta",
                    "gemini-2.5-flash",
                    true,
                    true,
                    None,
                ),
                expected,
                "{case}"
            );
        }
    }

    #[test]
    fn agent_routes_carry_the_agent_id_and_protocol_family() {
        let probe = match_agent_route("/agent/antigravity_app/v1").expect("agent probe");
        assert_eq!(probe.agent_id, "antigravity_app");
        assert_eq!(probe.kind, AgentRouteKind::Probe);

        let models = match_agent_route("/agent/antigravity_app/v1/models?format=antigravity_app")
            .expect("agent models");
        assert_eq!(models.forwarded_path, "/v1/models");
        assert_eq!(models.query.as_deref(), Some("format=antigravity_app"));
        assert_eq!(models.kind, AgentRouteKind::Models);

        let chat = match_agent_route("/agent/my_agent/v1/chat/completions").expect("agent chat");
        assert_eq!(
            chat.kind,
            AgentRouteKind::Inference {
                source_protocol: AiProtocol::OpenAiChat,
                cli_key: GatewayCliKey::Kimi,
            }
        );
        let route = chat.into_gateway_route();
        assert_eq!(route.agent_id.as_deref(), Some("my_agent"));
        assert_eq!(route.source_protocol_override, Some(AiProtocol::OpenAiChat));
        assert_eq!(route.identity_label(), "agent:my_agent");
        assert!(route.is_agent());

        let native = match_gateway_route("/kimi/v1/chat/completions").expect("native route");
        assert_eq!(native.source_protocol_override, None);
        assert_eq!(native.identity_label(), GatewayCliKey::Kimi.as_str());
        assert!(!native.is_agent());

        let messages = match_agent_route("/agent/my_agent/v1/messages").expect("agent messages");
        assert!(matches!(
            messages.kind,
            AgentRouteKind::Inference {
                source_protocol: AiProtocol::AnthropicMessages,
                ..
            }
        ));

        let telemetry = match_agent_route("/agent/antigravity_app/v1beta:recordTelemetry")
            .expect("agent telemetry");
        assert_eq!(telemetry.agent_id, "antigravity_app");
        assert_eq!(telemetry.kind, AgentRouteKind::Telemetry);
        assert_eq!(telemetry.forwarded_path, "/v1beta:recordTelemetry");
        let telemetry_with_query =
            match_agent_route("/agent/antigravity_cli/v1beta:recordTelemetry?trace=1")
                .expect("agent telemetry with query");
        assert_eq!(telemetry_with_query.kind, AgentRouteKind::Telemetry);
        assert_eq!(telemetry_with_query.query.as_deref(), Some("trace=1"));

        assert!(match_agent_route("/agent/../v1/models").is_none());
        assert!(match_agent_route("/agent/my_agent/v1/unknown").is_none());
        assert!(match_gateway_route("/agent/my_agent/v1/models").is_none());
    }

    #[test]
    fn build_target_url_dedups_generic_api_version_segments() {
        for (case, base, forwarded, query, expected) in [
            (
                "workbuddy_v2_base_with_v1_chat_path",
                "https://copilot.tencent.com/v2",
                "/v1/chat/completions",
                None,
                "https://copilot.tencent.com/v2/chat/completions",
            ),
            (
                "volces_api_v3_base_with_v1_responses_path",
                "https://ark.cn-beijing.volces.com/api/v3",
                "/v1/responses",
                None,
                "https://ark.cn-beijing.volces.com/api/v3/responses",
            ),
            (
                "zhipu_paas_v4_base_with_v1_chat_path",
                "https://open.bigmodel.cn/api/coding/paas/v4",
                "/v1/chat/completions",
                None,
                "https://open.bigmodel.cn/api/coding/paas/v4/chat/completions",
            ),
            (
                "uppercase_v2_base_still_dedups",
                "https://host.example/V2",
                "/v1/messages",
                None,
                "https://host.example/V2/messages",
            ),
            (
                "root_host_without_version_keeps_v1",
                "https://api.deepseek.com",
                "/v1/chat/completions",
                None,
                "https://api.deepseek.com/v1/chat/completions",
            ),
            (
                "pure_host_named_v2_keeps_v1",
                "http://v2",
                "/v1/chat/completions",
                None,
                "http://v2/v1/chat/completions",
            ),
            (
                "anthropic_segment_is_not_a_version",
                "https://open.bigmodel.cn/api/anthropic",
                "/v1/messages",
                None,
                "https://open.bigmodel.cn/api/anthropic/v1/messages",
            ),
            (
                "compatible_segment_is_not_a_version",
                "https://ark.cn-beijing.volces.com/api/compatible",
                "/v1/chat/completions",
                None,
                "https://ark.cn-beijing.volces.com/api/compatible/v1/chat/completions",
            ),
            (
                "coding_segment_is_not_a_version",
                "https://api.kimi.com/coding",
                "/v1/chat/completions",
                None,
                "https://api.kimi.com/coding/v1/chat/completions",
            ),
            (
                "v2ray_segment_is_not_a_version",
                "https://host.example/v2ray",
                "/v1/chat/completions",
                None,
                "https://host.example/v2ray/v1/chat/completions",
            ),
            (
                "bare_v_segment_is_not_a_version",
                "https://host.example/v",
                "/v1/chat/completions",
                None,
                "https://host.example/v/v1/chat/completions",
            ),
        ] {
            assert_eq!(
                build_target_url(base, forwarded, query)
                    .unwrap()
                    .to_string(),
                expected,
                "{case}"
            );
        }
    }

    #[test]
    fn root_model_router_route_covers_short_paths_and_excludes_reserved_ones() {
        for reserved in [
            "",
            "/",
            "/v1/magpie",
            "/v1/magpie/quotas",
            "/mcp",
            "/mcp/plugins",
            "/plugin/model-router/v1/models",
            "/v1/unknown",
        ] {
            assert!(
                match_root_model_router_route(reserved).is_none(),
                "{reserved} must not match the root model router route"
            );
        }

        for (path, forwarded) in [
            ("/v1", "/v1"),
            ("/v1/", "/v1/"),
            ("/v1beta", "/v1beta"),
            ("/v1beta/", "/v1beta/"),
        ] {
            let route = match_root_model_router_route(path).expect(path);
            assert_eq!(route.provider_id, "model-router", "{path}");
            assert_eq!(route.kind, PluginRouteKind::Probe, "{path}");
            assert_eq!(route.forwarded_path, forwarded, "{path}");
            assert_eq!(route.query, None, "{path}");
            assert_eq!(route.account_key, None, "{path}");
            assert!(!route.allow_gateway_host_token, "{path}");
        }

        let probe_with_query = match_root_model_router_route("/v1?key=abc").expect("probe query");
        assert_eq!(probe_with_query.kind, PluginRouteKind::Probe);
        assert_eq!(probe_with_query.query.as_deref(), Some("key=abc"));
    }

    #[test]
    fn root_model_router_route_matches_models_inference_and_non_chat_endpoints() {
        let models = match_root_model_router_route("/v1/models?trace=1").expect("openai models");
        assert_eq!(models.kind, PluginRouteKind::Models { gemini: false });
        assert_eq!(models.forwarded_path, "/v1/models");
        assert_eq!(models.query.as_deref(), Some("trace=1"));

        let gemini_models = match_root_model_router_route("/v1beta/models").expect("gemini models");
        assert_eq!(gemini_models.kind, PluginRouteKind::Models { gemini: true });

        for (path, protocol, cli_key) in [
            (
                "/v1/chat/completions",
                AiProtocol::OpenAiChat,
                GatewayCliKey::Kimi,
            ),
            (
                "/v1/responses",
                AiProtocol::OpenAiResponses,
                GatewayCliKey::Grok,
            ),
            (
                "/v1/responses/compact",
                AiProtocol::OpenAiResponses,
                GatewayCliKey::Grok,
            ),
            (
                "/v1/messages",
                AiProtocol::AnthropicMessages,
                GatewayCliKey::Claude,
            ),
            (
                "/v1/messages/count_tokens",
                AiProtocol::AnthropicMessages,
                GatewayCliKey::Claude,
            ),
        ] {
            match match_root_model_router_route(path).expect(path).kind {
                PluginRouteKind::Inference {
                    source_protocol,
                    cli_key: route_cli,
                } => {
                    assert_eq!(source_protocol, protocol, "{path}");
                    assert_eq!(route_cli, cli_key, "{path}");
                }
                other => panic!("{path} matched {other:?}"),
            }
        }

        let gemini_generate =
            match_root_model_router_route("/v1beta/models/gemini-2.5-pro:generateContent")
                .expect("gemini generate");
        assert!(matches!(
            gemini_generate.kind,
            PluginRouteKind::Inference {
                source_protocol: AiProtocol::GeminiNative,
                ..
            }
        ));
        let gemini_embed =
            match_root_model_router_route("/v1beta/models/text-embedding-004:embedContent")
                .expect("gemini embed");
        assert_eq!(
            gemini_embed.kind,
            PluginRouteKind::NonChat {
                request_type: GatewayRequestType::Embedding,
                inbound_format: ChannelEndpointFormat::GeminiEmbeddings,
            }
        );
        let openai_embed = match_root_model_router_route("/v1/embeddings").expect("openai embed");
        assert_eq!(
            openai_embed.kind,
            PluginRouteKind::NonChat {
                request_type: GatewayRequestType::Embedding,
                inbound_format: ChannelEndpointFormat::OpenAiEmbeddings,
            }
        );
        let video_task =
            match_root_model_router_route("/v1/videos/task-1").expect("video task item");
        assert_eq!(video_task.video_task_id.as_deref(), Some("task-1"));
    }

    #[test]
    fn billing_routes_match_subscription_and_usage_on_every_prefix() {
        for path in [
            "/v1/dashboard/billing/subscription",
            "/dashboard/billing/subscription",
            "/plugin/model-router/v1/dashboard/billing/subscription",
            "/v1/dashboard/billing/subscription/",
        ] {
            assert_eq!(
                match_billing_route(path),
                Some(BillingRoute {
                    kind: BillingRouteKind::Subscription,
                    query: None,
                }),
                "{path}"
            );
        }
        for path in [
            "/v1/dashboard/billing/usage",
            "/dashboard/billing/usage",
            "/plugin/model-router/v1/dashboard/billing/usage",
            "/dashboard/billing/usage//",
        ] {
            assert_eq!(
                match_billing_route(path),
                Some(BillingRoute {
                    kind: BillingRouteKind::Usage,
                    query: None,
                }),
                "{path}"
            );
        }
        let with_query = match_billing_route(
            "/v1/dashboard/billing/usage?start_date=2026-01-01&end_date=2026-01-31",
        )
        .expect("usage with query");
        assert_eq!(with_query.kind, BillingRouteKind::Usage);
        assert_eq!(
            with_query.query.as_deref(),
            Some("start_date=2026-01-01&end_date=2026-01-31")
        );
        let absolute = match_billing_route("http://127.0.0.1:37123/v1/dashboard/billing/usage?start_date=2026-01-01")
            .expect("absolute URL");
        assert_eq!(absolute.kind, BillingRouteKind::Usage);
        assert_eq!(absolute.query.as_deref(), Some("start_date=2026-01-01"));

        assert!(match_billing_route("/v1/dashboard/billing").is_none());
        assert!(match_billing_route("/v1/dashboard/billing/other").is_none());
        assert!(match_billing_route("/v1/billing/usage").is_none());
        assert!(match_billing_route("/plugin/other/v1/dashboard/billing/usage").is_none());
    }
}

fn is_gemini_versioned_path(path: &str) -> bool {
    matches!(path, "/v1" | "/v1beta" | "/v1alpha")
        || path.starts_with("/v1/")
        || path.starts_with("/v1beta/")
        || path.starts_with("/v1alpha/")
}

pub(super) fn split_request_target(request_target: &str) -> (String, Option<String>) {
    if let Ok(url) = reqwest::Url::parse(request_target) {
        return (url.path().to_string(), url.query().map(str::to_string));
    }

    match request_target.split_once('?') {
        Some((path, query)) => (path.to_string(), Some(query.to_string())),
        None => (request_target.to_string(), None),
    }
}

fn strip_cli_prefix(path: &str, prefix: &str) -> Option<String> {
    if path == prefix {
        return Some("/".to_string());
    }
    let rest = path.strip_prefix(prefix)?;
    if !rest.starts_with('/') {
        return None;
    }
    Some(rest.to_string())
}

/// Full endpoint suffixes a user may paste into a base URL even with the
/// "full URL" switch off. Longest / most specific first. Matched ignoring
/// ASCII case and a trailing slash on `base_path`.
const BASE_URL_FULL_ENDPOINT_SUFFIXES: [&str; 10] = [
    "/v1/messages/count_tokens",
    "/v1/responses/compact",
    "/messages/count_tokens",
    "/v1/chat/completions",
    "/claude/v1/messages",
    "/responses/compact",
    "/chat/completions",
    "/v1/responses",
    "/v1/messages",
    "/responses",
];

fn strip_full_endpoint_suffix_from_base_path(base_path: &str) -> &str {
    if base_path.is_empty() {
        return base_path;
    }
    let lower = base_path.to_ascii_lowercase();
    for suffix in BASE_URL_FULL_ENDPOINT_SUFFIXES {
        if lower.ends_with(suffix) {
            return &base_path[..base_path.len() - suffix.len()];
        }
    }
    base_path
}

/// Whether the final path segment is an API version token such as `v1`, `v2`
/// or `v4` (case-insensitive `v` followed by one or more ASCII digits).
fn has_trailing_api_version_segment(base_path: &str) -> bool {
    let last_segment = base_path.rsplit('/').next().unwrap_or_default();
    let mut chars = last_segment.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !matches!(first, 'v' | 'V') {
        return false;
    }
    let digits = chars.as_str();
    !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())
}

pub(super) fn build_target_url(
    base_url: &str,
    forwarded_path: &str,
    query: Option<&str>,
) -> Result<reqwest::Url, String> {
    let mut url = reqwest::Url::parse(base_url)
        .map_err(|error| format!("Invalid upstream base URL '{}': {error}", base_url))?;
    let base_path =
        strip_full_endpoint_suffix_from_base_path(url.path().trim_end_matches('/'));
    let forwarded_path = if has_trailing_api_version_segment(base_path)
        && (forwarded_path == "/v1" || forwarded_path.starts_with("/v1/"))
    {
        forwarded_path.strip_prefix("/v1").unwrap_or(forwarded_path)
    } else if base_path.ends_with("/v1beta") || base_path.ends_with("/v1alpha") {
        strip_leading_gemini_api_version(forwarded_path).unwrap_or(forwarded_path)
    } else {
        forwarded_path
    };

    let mut combined_path = String::new();
    combined_path.push_str(base_path);
    combined_path.push_str(forwarded_path);
    if combined_path.is_empty() {
        combined_path.push('/');
    }
    if !combined_path.starts_with('/') {
        combined_path.insert(0, '/');
    }
    url.set_path(&combined_path);
    url.set_query(query);
    Ok(url)
}


/// Normalize a Gemini model identifier to its bare form, stripping an
/// optional single leading `/` and then a single `models/` resource prefix.
pub(in crate::coding::proxy_gateway::runtime) fn normalize_gemini_model_id(
    model: &str,
) -> &str {
    let trimmed = model.strip_prefix('/').unwrap_or(model);
    trimmed.strip_prefix("models/").unwrap_or(trimmed)
}

/// Normalize the path portion of a Gemini/OpenAI-compatible base URL down to
/// the custom proxy prefix (if any) that should precede the canonical
/// `/{version}/models/{model}:{action}` endpoint.
pub(in crate::coding::proxy_gateway::runtime) fn normalize_gemini_base_path(
    raw_path: &str,
) -> String {
    let path = raw_path.trim_end_matches('/');
    if path.is_empty() || path == "/" {
        return String::new();
    }

    for marker in [
        "/v1beta/models/",
        "/v1/models/",
        "/v1alpha/models/",
        "/models/",
    ] {
        if let Some(index) = path.find(marker) {
            return normalize_gemini_path_prefix(&path[..index]);
        }
    }

    for suffix in [
        "/v1beta/openai/chat/completions",
        "/v1/openai/chat/completions",
        "/v1beta/openai/responses",
        "/v1/openai/responses",
        "/openai/chat/completions",
        "/openai/responses",
        "/v1beta/openai",
        "/v1/openai",
        "/openai",
        "/v1beta/models",
        "/v1/models",
        "/v1alpha/models",
        "/models",
        "/v1beta",
        "/v1alpha",
        "/v1",
    ] {
        if path == suffix {
            return String::new();
        }
        if let Some(prefix) = path.strip_suffix(suffix) {
            return normalize_gemini_path_prefix(prefix);
        }
    }

    path.to_string()
}

fn normalize_gemini_path_prefix(prefix: &str) -> String {
    let prefix = prefix.trim_end_matches('/');
    if prefix.is_empty() || prefix == "/" {
        String::new()
    } else {
        prefix.to_string()
    }
}

fn is_google_gemini_host(host: &str) -> bool {
    if host.is_empty() {
        return false;
    }
    let host_lower = host.to_ascii_lowercase();
    host_lower == "generativelanguage.googleapis.com"
        || host_lower == "aiplatform.googleapis.com"
        || host_lower.ends_with("-aiplatform.googleapis.com")
}

fn matches_structured_gemini_models_path(path: &str) -> bool {
    let mut cursor = path;
    while let Some(index) = cursor.find("/models/") {
        let after = &cursor[index + "/models/".len()..];
        if after.contains(":generateContent") || after.contains(":streamGenerateContent") {
            return true;
        }
        cursor = after;
    }
    false
}

/// Vertex AI endpoint paths include project/location/publisher routing before
/// `models/*:generateContent`; in full-URL mode that routing is user-provided
/// and must not be collapsed into the public Gemini `/v1beta/models/*` shape.
fn matches_vertex_ai_publisher_model_path(path: &str) -> bool {
    let Some(projects_index) = path.find("/projects/") else {
        return false;
    };
    let Some(publisher_models_index) = path.find("/publishers/google/models/") else {
        return false;
    };
    if projects_index >= publisher_models_index
        || !path[projects_index..publisher_models_index].contains("/locations/")
    {
        return false;
    }
    let after_model =
        &path[publisher_models_index + "/publishers/google/models/".len()..];
    after_model.contains(":generateContent") || after_model.contains(":streamGenerateContent")
}

/// Decide whether a full-URL Gemini base should be normalized back into the
/// canonical `/version/models/<model>:action` endpoint shape. Opaque relay
/// paths and Vertex publisher paths are preserved as-is.
pub(in crate::coding::proxy_gateway::runtime) fn should_normalize_gemini_full_url(
    url: &reqwest::Url,
) -> bool {
    let path = url.path();
    if path.is_empty() || path == "/" {
        return true;
    }
    let path = path.trim_end_matches('/');
    let on_google_host = url.host_str().is_some_and(is_google_gemini_host);

    if matches_vertex_ai_publisher_model_path(path) {
        return false;
    }

    if matches_structured_gemini_models_path(path)
        || path.ends_with("/v1beta/openai/chat/completions")
        || path.ends_with("/v1beta/openai/responses")
        || path.ends_with("/v1/openai/chat/completions")
        || path.ends_with("/v1/openai/responses")
        || path.ends_with("/openai/chat/completions")
        || path.ends_with("/openai/responses")
    {
        return true;
    }

    if on_google_host
        && (path.ends_with("/v1beta")
            || path.ends_with("/v1beta/models")
            || path.ends_with("/v1beta/openai")
            || path.ends_with("/v1")
            || path.ends_with("/v1/models")
            || path.ends_with("/models")
            || path.ends_with("/v1/openai")
            || path.ends_with("/openai"))
    {
        return true;
    }

    false
}

fn split_url_query(input: &str) -> (&str, Option<&str>) {
    input
        .split_once('?')
        .map_or((input, None), |(path, query)| (path, Some(query)))
}

fn merge_url_queries(base_query: Option<&str>, endpoint_query: Option<&str>) -> Option<String> {
    let parts: Vec<&str> = [base_query, endpoint_query]
        .into_iter()
        .flatten()
        .flat_map(|query| query.split('&'))
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect();
    (!parts.is_empty()).then(|| parts.join("&"))
}

fn split_origin_and_path(base_url: &str) -> (&str, &str) {
    let Some(scheme_sep) = base_url.find("://") else {
        return (base_url, "");
    };
    let authority_start = scheme_sep + 3;
    let Some(path_start_rel) = base_url[authority_start..].find('/') else {
        return (base_url, "");
    };
    let path_start = authority_start + path_start_rel;
    (&base_url[..path_start], &base_url[path_start..])
}

fn build_gemini_native_url(base_url: &str, endpoint: &str) -> String {
    let base_url = base_url
        .split_once('#')
        .map_or(base_url, |(base, _)| base)
        .trim_end_matches('/');
    let (base_without_query, base_query) = split_url_query(base_url);
    let (endpoint_without_query, endpoint_query) = split_url_query(endpoint);

    let endpoint_path = format!("/{}", endpoint_without_query.trim_start_matches('/'));
    let (origin, raw_path) = split_origin_and_path(base_without_query);
    let prefix_path = normalize_gemini_base_path(raw_path);

    let mut url = if prefix_path.is_empty() {
        format!("{origin}{endpoint_path}")
    } else {
        format!("{origin}{prefix_path}{endpoint_path}")
    };
    if let Some(query) = merge_url_queries(base_query, endpoint_query) {
        url.push('?');
        url.push_str(&query);
    }
    url
}

fn preserve_gemini_full_url(base_url: &str, endpoint_query: Option<&str>) -> String {
    let base_url = base_url
        .split_once('#')
        .map_or(base_url, |(base, _)| base)
        .trim_end_matches('/');
    let (base_without_query, base_query) = split_url_query(base_url);
    let mut url = base_without_query.to_string();
    if let Some(query) = merge_url_queries(base_query, endpoint_query) {
        url.push('?');
        url.push_str(&query);
    }
    url
}

/// Build the endpoint query for a Gemini Native request. Streaming requests
/// default to `alt=sse` unless the caller or the base URL already supplied an
/// `alt` parameter.
fn gemini_endpoint_query(
    streaming: bool,
    base_query: Option<&str>,
    extra_query: Option<&str>,
) -> Option<String> {
    let mut pairs: Vec<&str> = extra_query
        .into_iter()
        .flat_map(|query| query.split('&'))
        .map(str::trim)
        .filter(|pair| !pair.is_empty())
        .collect();
    if streaming {
        let has_alt = pairs
            .iter()
            .copied()
            .chain(base_query.into_iter().flat_map(|query| query.split('&')))
            .map(str::trim)
            .filter(|pair| !pair.is_empty())
            .any(|pair| {
                pair.split_once('=')
                    .map_or(pair, |(key, _)| key)
                    .eq_ignore_ascii_case("alt")
            });
        if !has_alt {
            pairs.push("alt=sse");
        }
    }
    (!pairs.is_empty()).then(|| pairs.join("&"))
}

/// Resolve the upstream URL for a Gemini Native request.
///
/// `is_full_url` mirrors the provider's full-URL switch: opaque relay and
/// Vertex publisher full URLs keep their configured path, while structured
/// Gemini/OpenAI-compat endpoints (and every non-full-URL base) are rewritten
/// to the canonical `/{api_version}/models/{model}:{action}` shape.
pub(in crate::coding::proxy_gateway::runtime) fn resolve_gemini_native_url(
    base_url: &str,
    api_version: &str,
    model: &str,
    streaming: bool,
    is_full_url: bool,
    extra_query: Option<&str>,
) -> String {
    let api_version = api_version.trim().trim_matches('/');
    let api_version = if api_version.is_empty() {
        "v1beta"
    } else {
        api_version
    };
    let action = if streaming {
        "streamGenerateContent"
    } else {
        "generateContent"
    };
    let model = normalize_gemini_model_id(model.trim());
    let endpoint_path = format!("/{api_version}/models/{model}:{action}");
    let base_without_fragment = base_url.split_once('#').map_or(base_url, |(base, _)| base);
    let (_, base_query) = split_url_query(base_without_fragment);
    let endpoint_query = gemini_endpoint_query(streaming, base_query, extra_query);

    let should_normalize = !is_full_url
        || reqwest::Url::parse(base_url)
            .ok()
            .is_some_and(|url| should_normalize_gemini_full_url(&url));
    if should_normalize {
        let endpoint = match endpoint_query.as_deref() {
            Some(query) => format!("{endpoint_path}?{query}"),
            None => endpoint_path,
        };
        build_gemini_native_url(base_url, &endpoint)
    } else {
        preserve_gemini_full_url(base_url, endpoint_query.as_deref())
    }
}

fn strip_leading_gemini_api_version(path: &str) -> Option<&str> {
    for version in ["/v1beta", "/v1alpha", "/v1"] {
        if path == version {
            return Some("");
        }
        if let Some(rest) = path.strip_prefix(version) {
            if rest.starts_with('/') {
                return Some(rest);
            }
        }
    }
    None
}
