use super::http_io::DebugHttpRequest;
use crate::coding::proxy_gateway::transformer::AiProtocol;
use crate::coding::proxy_gateway::types::GatewayCliKey;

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
    let (kind, forwarded_path) = match tail.as_str() {
        "" | "/" | "/v1" | "/v1/" | "/v1beta" | "/v1beta/" => {
            (PluginRouteKind::Probe, tail.clone())
        }
        "/v1/models" => (PluginRouteKind::Models { gemini: false }, tail.clone()),
        "/v1beta/models" => (PluginRouteKind::Models { gemini: true }, tail.clone()),
        "/v1/chat/completions" => (
            PluginRouteKind::Inference {
                source_protocol: AiProtocol::OpenAiChat,
                cli_key: GatewayCliKey::Kimi,
            },
            tail.clone(),
        ),
        "/v1/responses" | "/v1/responses/compact" => (
            PluginRouteKind::Inference {
                source_protocol: AiProtocol::OpenAiResponses,
                cli_key: GatewayCliKey::Grok,
            },
            tail.clone(),
        ),
        "/v1/messages" | "/v1/messages/count_tokens" => (
            PluginRouteKind::Inference {
                source_protocol: AiProtocol::AnthropicMessages,
                cli_key: GatewayCliKey::Claude,
            },
            tail.clone(),
        ),
        tail if is_gemini_versioned_path(tail)
            && (tail.contains(":generateContent") || tail.contains(":streamGenerateContent")) =>
        {
            (
                PluginRouteKind::Inference {
                    source_protocol: AiProtocol::GeminiNative,
                    cli_key: GatewayCliKey::Gemini,
                },
                tail.to_string(),
            )
        }
        _ => return None,
    };
    Some(PluginRoute {
        provider_id: provider_id.to_string(),
        forwarded_path,
        query,
        kind,
        account_key: None,
        allow_gateway_host_token: false,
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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MagpieCompatRouteKind {
    /// `GET`/`HEAD /v1/models`: the aggregated plugin and custom catalog.
    Models,
    /// `GET`/`HEAD /v1/magpie/quotas`: local subscription account labels.
    Quotas,
    /// `GET`/`HEAD /v1/magpie/route?session=...`: the route one session took.
    Route,
    Inference {
        source_protocol: AiProtocol,
        cli_key: GatewayCliKey,
    },
}

pub(super) fn match_magpie_compat_route(request_target: &str) -> Option<MagpieCompatRoute> {
    let (path, query) = split_request_target(request_target);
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
        _ => return None,
    };
    Some(MagpieCompatRoute {
        forwarded_path: path,
        query,
        kind,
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

        assert!(match_magpie_compat_route("/v1/responses/compact").is_none());
        assert!(match_magpie_compat_route("/v1/messages/count_tokens").is_none());
        assert!(match_magpie_compat_route("/openai/v1/models").is_none());
        assert!(match_magpie_compat_route("/plugin/demo/v1/models").is_none());
        assert!(match_magpie_compat_route("/v1").is_none());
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
    let base_path = url.path().trim_end_matches('/');
    let forwarded_path = if has_trailing_api_version_segment(base_path)
        && (forwarded_path == "/v1" || forwarded_path.starts_with("/v1/"))
    {
        forwarded_path.strip_prefix("/v1").unwrap_or(forwarded_path)
    } else if base_path.ends_with("/v1beta") {
        strip_leading_gemini_api_version(forwarded_path).unwrap_or(forwarded_path)
    } else if base_path.ends_with("/v1alpha") {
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
