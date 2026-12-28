# Gateway Provider 兼容细节

本文记录 Proxy Gateway 逐 provider/channel 的 wire 兼容事实，覆盖当前源码可证实的入参兼容、出参兼容、触发条件、默认行为、开关和回归测试。

本文不是架构主文档。协议转换架构、统一 IR、SSE 生命周期、runtime/transformer/pipeline/side store 边界、参考项目同步流程和 baseline commit 仍以 [`docs/gateway-protocol-conversion.md`](gateway-protocol-conversion.md) 为准。后续同步 `../cc-switch` 或 `../axonhub` 时，先按架构主文档读取 baseline 和参考项目查询入口；如果吸收结果改变 provider/channel 兼容事实，再同步更新本文。

本文只写当前实现能证明的行为。参考项目已有但 AI Toolbox 还没有实现的能力，不能在本文写成“已支持”。

## 1. 事实源与触发模型

### 1.1 方向术语

- 请求侧：客户端 CLI -> Gateway -> 上游 provider。
- 响应侧：上游 provider -> Gateway -> 客户端 CLI。
- source protocol：Gateway 从入站 route 推导出的客户端协议。
- target protocol：Gateway 从 provider effective meta/settings 推导出的上游协议。
- 同协议直通：source protocol 与 target protocol 相同，不创建 `ConversionRoute`，不调用结构转换器；runtime 仍会执行 URL/header/auth、模型名、provider body、stream filter、rectifier 等兼容。
- 跨协议转换：source protocol 与 target protocol 不同，先由 `transformer` 做公共协议结构转换，再由 runtime 对最终上游 body 做 provider 兼容。

### 1.2 生产触发不是 `compat` 字段

`tauri/resources/gateway_provider_profiles.json` 里的 `compat` 字段是 catalog 描述和 schema 校验材料。`tauri/src/coding/proxy_gateway/provider_profiles.rs::SUPPORTED_COMPAT_RULES` 使用 `CompatRuleRegistration` 为每个 tag 静态登记 `runtime_owner + test_name`：catalog 校验要求登记证据完整，测试会检查 tag 唯一且 owner/test 符号实际存在。生产请求仍不会因为某个 profile 声明了 `compat` 字符串就直接执行兼容逻辑，runtime 也不能把这些 tag 当作动态规则引擎。

真正触发来自 runtime 解析后的 effective meta：

- `providerType` / `provider_type`
- `apiFormat` / `api_format`
- `apiKeyField` / `api_key_field`
- `reasoningField` / `reasoning_field`
- `defaultMaxTokens` / `default_max_tokens`
- `codexChatReasoning` / `codex_chat_reasoning`
- `imageInputPolicy` / `image_input_policy`
- `textOnlyModels` / `text_only_models`
- `imageCapableModels` / `image_capable_models`
- `allowTextOnlyModelHeuristic` / `allow_text_only_model_heuristic`
- provider record `category` legacy fallback

源码入口：`tauri/src/coding/proxy_gateway/runtime/providers.rs::provider_meta_from_record()`。

### 1.3 `gatewayProfile` 动态解析

内置渠道保存的是 `data.meta.gatewayProfile={tool,profileId,endpointId}` 引用。runtime 每次读取 provider 时从当前 `gateway_provider_profiles.json` 动态解析 profile/endpoint：

- `providerType` 来自 profile。
- `apiFormat` 来自 endpoint，决定 `UpstreamProvider.target_protocol`。
- `apiKeyField`、`reasoningField`、`defaultMaxTokens`、图片策略字段优先 endpoint，再 fallback profile。
- profile 中的 `codexChatReasoning` 只在原生 CLI 路由且 `gatewayProfile.tool == "codex"` 时解析；Claude/Grok/Gemini 不从 profile 解析这个 Codex-only 字段，插件 Agent provider（`/agent/<id>/*`）即使声明 `tool: "codex"` 也不注入该字段（保持 `None`）；后续 fallback inference 仍可由明确 effective `providerType/apiFormat` 触发。
- 原生 CLI 路由：`gatewayProfile.tool` 必须匹配当前 CLI（`gateway_profile_tool_for_cli`；Kimi 无 tool，不解析）；不匹配时忽略引用，继续使用 legacy meta。
- 插件 Agent provider（`/agent/<id>/*`，记录位于 `cli_provider` 的 `agent:<id>` scope）：入站借用的 `GatewayCliKey` 只选择协议管线，`runtime/providers.rs::load_agent_candidate_providers()` 通过 `provider_meta_from_record_inner(..., allow_reference_tool=true)` 按记录声明的 `gatewayProfile.tool`（trim + 小写）解析，且该 tool 必须通过 `provider_profiles::is_supported_profile_tool()` 的 `SUPPORTED_PROFILE_TOOLS`（`claude` / `codex` / `grok` / `gemini`）白名单校验；空值、`kimi`、`unknown` 或未列入白名单的 `claude_desktop` 一律忽略引用并保留 legacy meta。解析复用上面的 `providerType/apiFormat/apiKeyField/reasoningField/defaultMaxTokens/图片策略` 字段规则，但不注入 `codexChatReasoning`；`UpstreamProvider.target_protocol` 仍由 `AgentProviderRecord.api_format` 决定。effective meta 与记录覆盖项还要与原生 CLI 同样透传：`metadata.api_key_field` 传给 `auth_strategy_for_target_protocol()`，Anthropic target 按 `anthropic_platform_uses_bearer_auth(&metadata)`（如 LongCat）切到 Bearer；`metadata.is_full_url` 传给 `normalize_provider_base_url(record.base_url, metadata.is_full_url)`；`metadata.model_rewrites` 进入 `model_mapping.rewrite_rules`。
- profile/endpoint 缺失或解析失败时保留 legacy meta；如果最终 `providerType` 仍为空，fallback 到 provider record 的 `category`。
- `profileId`、`tool`、`endpointId` 是 reference-only provider 的持久化稳定 ID。远端 catalog 激活前必须保留上一份有效 catalog 中已有的 profile、受支持 tool 和 endpoint ID；允许新增 ID 和修改非 ID 元数据，删除/rename 会拒绝激活并保留上一份有效 catalog。不兼容 cache 回退 bundled defaults；breaking rename 必须先提供 alias 或 migration。

源码入口：`runtime/providers.rs::apply_gateway_profile_reference_with_mode()`（原生 CLI 走 `apply_gateway_profile_reference()`，Agent provider 走 `load_agent_candidate_providers()`）、`provider_profiles.rs::is_supported_profile_tool()` 与 `validate_gateway_provider_profile_compatibility()`。回归：`agent_provider_resolves_gateway_profile_reference_across_borrowed_cli_key`、`agent_provider_resolves_profile_endpoint_compat_fields`、`agent_provider_ignores_unsupported_gateway_profile_tool`、`agent_provider_longcat_anthropic_profile_uses_bearer_auth`、`agent_provider_applies_api_key_field_is_full_url_and_model_rewrites`、`supported_profile_tool_whitelist_matches_verified_catalog_tools`。

### 1.4 target protocol 推导

供应商分享导入保留实际上游协议和 API-key/Bearer 认证语义；有匹配目标 endpoint 时保存 `gatewayProfile` 引用，不复制 profile 派生兼容快照。没有匹配 endpoint 时，只有通用协议可表达的连接才能降为 custom；依赖特殊 adapter 的 native 目标在预览阶段拒绝。OpenCode 与原生 Anthropic/Google SDK 的版本路径适配归分享配置层，不改变 runtime URL/IR/SSE 职责。入口及回归见 `coding/deeplink/importer.rs`、`tauri/tests/coding/deeplink/provider_transfer.rs` 与 [`deep-link-import.md`](deep-link-import.md)。

- Claude Code / Claude Desktop：effective `apiFormat` -> settings `api_format/apiFormat` -> `openrouter_compat_mode=true` -> 默认 `AnthropicMessages`。
- Codex：effective `apiFormat` -> settings `api_format/apiFormat` -> `config.toml` 的 `wire_api/api_format` -> base URL 是否 `/chat/completions` -> 默认 `OpenAiResponses`。
- Grok：effective `apiFormat` -> selected model `api_backend` -> 默认 `OpenAiChat`。
- Kimi：effective meta `apiFormat` -> 默认 `OpenAiChat`；不从接管后的客户端协议推断真实上游。
- Gemini：effective `apiFormat` -> settings `api_format/apiFormat` -> 默认 `GeminiNative`。
- Copilot：请求级动态特例。模型名先剥 `[1M]`/`[1m]`、trim、取最后一个 `/` 后的片段、trim 并转小写；以 `mai-` 或 `grok-` 开头时本次请求切到 `OpenAiResponses`；否则若以 `gpt-` 开头、取前缀连续 ASCII 数字得到 major 且 `major >= 5`、且不是 `gpt-5-mini` 时切到 `OpenAiResponses`；其余（包括 `gpt-5-mini` 及非 GPT 模型）走 `OpenAiChat`。这只改变本次 effective provider，不改 provider 记录。回归：`copilot_responses_model_rules_include_mai_grok_and_provider_prefixes`、`copilot_model_uses_responses_api_matches_axonhub_rule`。

源码入口：`runtime/providers.rs`、`runtime/upstream.rs::effective_upstream_provider_for_request()`。

### 1.5 source protocol 和 conversion route

`runtime/upstream.rs::source_protocol_from_route()` 当前规则：

| CLI/route | 条件 | source protocol |
|---|---|---|
| Claude Code / Claude Desktop | `/v1/messages` 或 `/messages` | `AnthropicMessages` |
| Codex | `/v1/chat/completions` | `OpenAiChat` |
| Codex | `/v1/responses`、`/v1/responses/compact` | `OpenAiResponses` |
| Grok | `/v1/responses` | `OpenAiResponses` |
| Kimi | `/v1/chat/completions` | `OpenAiChat` |
| Gemini | path 包含 `:generateContent` 或 `:streamGenerateContent` | `GeminiNative` |

这里列出经过 `runtime/routes.rs` 实际可达的 forwarded path；source helper 中不带 `/v1` 的内部别名不扩大公开入口，例如 `/openai/responses` 当前不可达。`runtime/upstream.rs::conversion_route()` 只在 `source_protocol != provider.target_protocol` 时创建 `ConversionRoute`。同协议路径不进入 transformer。

Grok 还有 `/grok/v1` 的本地探测路由；正式模型请求当前只接受 `/grok/v1/responses`。`/grok/v1/chat/completions` 和 `/grok/v1/responses/compact` 会在 `runtime/routes.rs::match_gateway_route()` 被拒绝，不能按 Codex 的 source path 推导规则理解成 Grok 可达接口。

Claude Desktop 使用独立 `/claude-desktop` 前缀和自己的 provider 表，共用 Anthropic 入站语义。Kimi 的正式入口为 `/kimi/v1/chat/completions`；六类受支持 CLI 与所有有效模型入口的隐私覆盖见 §7.2。旧版 `/openai/v1/completions` 继续走 runtime 专用兼容，其 JSON/SSE 有效内容包含 `choices[].text`。

### 1.6 Responses streamed compaction 边界

- Responses -> Responses：同协议 identity route 不创建 `ConversionRoute`，原始 SSE 字节直接透传，因此 `compaction` / `compaction_summary` 保真，但不经过 `StreamKernel`。
- Responses -> OpenAI Chat / Anthropic Messages / Gemini Native：目标协议没有 Responses compaction 原生表示，普通 stream kernel 忽略该 item；同一流中的 text、tool、usage 和 terminal 事件仍需继续转换。
- OpenAI Chat / Anthropic / Gemini -> Responses：source 协议没有 compaction 语义，不能凭空恢复。
- `/responses/compact` 是 runtime 专项 facade；非流 JSON 中显式可达的 compaction helper 继续保留。两者都不能用来宣称普通 SSE kernel 支持跨协议 compaction roundtrip。

测试：`responses_identity_stream_preserves_compaction_bytes_without_kernel`、`responses_stream_drops_compaction_for_chat_without_losing_text`。

#### 1.6.1 Codex remote compaction v2

v2 与 legacy `/responses/compact` 是两代不同协议，识别边界刻意互斥（`runtime/compat/codex_remote_compaction.rs`）：v2 认普通 `/responses`（WS 为普通 `response.create` 帧）里 `input[]` 的 `compaction_trigger`，legacy 端点仍归 `codex_responses_compact.rs`。

| 环节 | 行为 |
|---|---|
| 服务顺序 | **原生优先，失败才自封装**（issue #416）：Responses 目标先把 `compaction_trigger` 原样转发——上游自己回了 `compaction` 项就原样回给 Codex；回的不是（普通 assistant 消息，或 400/422 拒绝该 item）才改写这一轮、重发一次、自行封装。判据是「目标是 Responses 协议」且「该 provider 配置此前没拒绝过」，并受默认开启的 `codex_compaction_native_passthrough_enabled` 控制（旧配置缺字段仍开启）；关闭后 HTTP/WS 均直接模拟。只有普通回复/明确拒绝才记在易失的、按 provider 配置指纹分区的记忆里（重启或改配置即重新探测），避免每次压缩都先把整段会话发出去一次注定失败。HTTP 与 WS 的 failed/incomplete 仍可走一次摘要重试，但不得记为不支持原生；WS 在重试重置 summary 前保留该判定 |
| 原生成功判据 | `is_native_compaction_response` 仅在响应可解析、`status` 缺省或等于 `completed`、且 `output` 数组至少含一个带非空 `encrypted_content` 的 compaction 项（`compaction` / `compaction_summary` / `context_compaction` 共用 `is_compaction_item_type` 识别）时为真；允许 `output` 同时伴随 `message` / `reasoning` 输出项，不再要求 `output.len() == 1`（对齐 cc-switch `8b57c574d`）。`failed` / `incomplete` / `cancelled` 即使带密文也判非原生，空/纯空白密文或无 compaction 项同样回退自封装 |
| 触发信号 | `input[]` 含 `{"type":"compaction_trigger"}`。**不是** `x-codex-turn-metadata.request_kind == "compaction"`——本地 checkpoint 压缩也带该元数据，其响应必须保持普通 assistant 摘要 |
| 摘要请求 | 剥离 trigger 与 `response_format`/`stop`/`previous_response_id`，替换 `instructions` 为专用摘要指令，末尾追加产出指令，HTTP 侧再置 `stream:false`。**原生 Responses 目标**保留 `tools`，仅当共享 `codex_responses::request_has_tools` 判定存在可调用工具（顶层非空 `tools`，或 `input[]` 中 `additional_tools` / `tool_search_output` carrier 携带非空 `tools`）时置 `tool_choice:"none"`（回放历史里的 call 条目引用这些定义，部分上游拒绝“有调用历史、无工具定义”，cc-switch #7976）；`tools: []`、缺失/`null` 或仅空 carrier 视为无工具，删除 `tool_choice` 与 `parallel_tool_calls`，不再发 `tool_choice:"none"`（对齐 cc-switch `8b57c574d`）。转换型 Chat/Anthropic 目标仍整组删除 `tools`/`tool_choice`/`parallel_tool_calls`，与 cc-switch 转换路径一致。原生第三方目标因 `tool_choice:"none"` 收到 400 时，`build_compaction_tool_choice_retry_body` 仅在 `request_has_tools` 为真且当前 `tool_choice == "none"` 时去掉该字段对同 provider 再试一次（cc-switch `compaction_retry_without_tool_choice`，Kimi For Coding 实测；HTTP 原生回退与直接摘要两条挂载点都覆盖）；无可用工具或其它 `tool_choice` 不改写、直接拒绝整流；WS 路径没有这条重试 |
| 摘要抽取 | HTTP 按结构识别四种目标协议（Responses / Chat / Anthropic / Gemini），不依赖声明的 target protocol；WS 从上游 delta 事件重组 |
| 失败处理 | 摘要为空、`finish_reason == length`、上游 error 或封装失败时一律失败该轮，**不伪造 item**：Codex 把返回的 item 当作整段对话历史安装，占位文本等于静默丢弃上下文。HTTP 侧按上游类错误收尾（502 `upstream_forward_failed` + `GatewayFailureKind::EmptyResponse`，**不是** 400 —— 上游给了 2xx 却没给可用摘要，责任在上游，400 会让 Codex 丢掉这一轮的重试）；WS 侧转发上游自己的终态，让 Codex 按 error code 分类重试。该规则同样覆盖「上游**成功**但摘要不可用」——`response.completed` 不带文本、`response.incomplete` 截断——此时转发上游终态会让 Codex 报自己的 `expected exactly one compaction output item`，这是刻意的：比塞一个伪造上下文好 |
| HTTP 响应形态 | 合成好的 item 跟随客户端声明成形：流式客户端拿到 5 事件 SSE，非流式客户端拿到同一 response 的 JSON。Codex 恒为流式，非流分支实际不可达，但重渲染必须按 `request_declares_streaming` 门控，否则非流式调用方收到 `text/event-stream` 外壳却解析不出 body |
| identity 路由 | v2 走 Responses 同协议直通时同样先透传 trigger，**改写只发生在回退那一次**。`build_upstream_body_for_provider` 对无 `conversion_route` 的请求本就会解析再重发 JSON，所以两种改写都就地做，不需要为它造转换路由。两个方向都易回归且模块单测看不出来，靠集成测试钉住：原生项被原样转发（`a_responses_target_relays_the_upstreams_own_item`）、被拒之后确实改写了（`identity_responses_compaction_is_rewritten_and_sealed`） |
| `encrypted_content` | AES-256-GCM（自识别前缀 `ai-toolbox-compact-v1:`），每次封装新 nonce。解开失败按“非本 Gateway 生成”原样保留，绝不报错。**不能**退回 base64：该字段随 Codex 历史落 rollout 文件与日志 |
| 后续轮次 | 回传的本地 capsule 解回带标题的 `user`/`input_text` 可读上下文；`compaction` / `compaction_summary` / `context_compaction` 三种 item 类型共用 `compat::codex_remote_compaction` 的同一识别与消息构造，别家或官方写的 compaction item 原样保留 |
| WS 传输 | 只覆盖 Responses 直通（需协议转换的 provider 握手前已 `426`）。帧是**裸 JSON**（无 `event:`/`data:` 外壳）。终态前**不转发任何上游帧**（原生项要原样回放、其余要连同缓存帧一起丢掉再重发摘要，两者都必须先读全；透传 delta 也会把摘要明文送上线路）。终态时三选一：**原生回放**缓存帧、在同一条 socket 上**重发摘要**、或**合成 5 帧**（上游自己的 `response.completed` 丢弃）。仅当摘要不可用时改为转发上游终态 |

Codex 侧门控：只有 `name == "OpenAI"`（或 Azure）的 provider 默认启用 v2（`codex-rs/model-provider/src/capabilities.rs`），纯字符串比较，与 `base_url` 无关；`[features] remote_compaction_v2 = false` 是 no-op。接管时写 `capabilities.remote_compaction = "v2"` 可为第三方 provider 打开。

测试：纯函数层 `the_legacy_compact_endpoint_is_not_claimed`、`local_checkpoint_metadata_is_not_remote_compaction`、`the_summary_comes_out_of_every_target_protocol`、`the_compaction_stream_has_exactly_one_done_item`、`the_websocket_frames_are_bare_json_with_one_compaction_item`、`usage_survives_from_every_upstream_shape`、`completed_ciphertext_compaction_item_counts_as_native`、`the_summary_request_with_empty_tools_drops_tool_choice`、`the_summary_request_with_input_tool_carriers_forces_tool_choice_none`、`the_summary_request_with_empty_input_tools_is_toolless`；整流器单测 `retry_drops_tool_choice_when_top_level_tools_are_declared`、`retry_drops_tool_choice_when_input_carries_tools`、`retry_is_refused_when_no_callable_tools_are_declared`；WS relay 层 `websocket_compaction_turn_is_summarized_and_replaced`、`websocket_compaction_turn_keeps_an_incremental_delta`、`websocket_compaction_failure_is_forwarded_not_synthesized`、`websocket_empty_summary_forwards_the_upstream_terminal`、`websocket_truncated_summary_forwards_the_upstream_terminal`、`websocket_native_compaction_item_is_replayed_verbatim`；HTTP 挂载层（真网关 + stub 上游）`tauri/tests/coding/proxy_gateway/codex_remote_compaction_http.rs` 的 `a_responses_target_relays_the_upstreams_own_item`、`a_reply_without_a_compaction_item_is_retried_as_a_summary`、`an_upstream_that_rejects_the_trigger_is_retried_as_a_summary`、`a_rate_limited_attempt_is_not_retried`、`a_refused_native_attempt_is_not_offered_again`、`identity_responses_compaction_is_rewritten_and_sealed`、`a_non_streaming_client_still_gets_one_compaction_item`、`a_replayed_capsule_becomes_readable_context_upstream`、`an_empty_summary_fails_instead_of_faking_an_item`。挂载层必须有集成测试：纯函数全对但接线错（identity 路由没改写、非流客户端被塞 SSE、回放没展开 capsule）单测看不出来。**回退的四种边界各要一个用例**：2xx 无 item、400 拒绝（都触发一次重发）、429（不该重发）、已记住拒绝（第二次压缩只发一次请求）。

### 1.7 跨协议终态 envelope 索引

详细状态机见架构主文档 §10 / §18。本表只索引 source terminal 到四个 target 的默认 wire，便于 provider/channel 审查检索：

| Source terminal | Anthropic target | Chat target | Responses target | Gemini target | Runtime health / failover |
|---|---|---|---|---|---|
| Responses `failed` / `status=failed` | `event:error` / JSON `{type:"error",error:{...}}`；保留 message/type/code；**禁止** `message_stop` / `end_turn` | SSE/JSON `{error:{message,type,code}}`；**禁止** `finish_reason=error` + `[DONE]` | `response.failed` | Gemini error envelope；**禁止** `finishReason=STOP` | 视为失败，可 retry/failover |
| Responses `incomplete` / `length` | 正常 finish（`max_tokens` 等） | `finish_reason=length` | **`event: response.incomplete` + `status=incomplete` + `incomplete_details`**（入站/聚合/健康判定同时兼容历史 `response.completed` + `status=incomplete`） | `finishReason=MAX_TOKENS` | 已送达的合法终态不扣 health；仅未送达终态的 EOF 截断扣 `EmptyResponse`（`!stream_terminal_delivered`） |
| Responses `cancelled` / `canceled` | 当前跨协议仍可能 best-effort 正常 finish（无 1:1 cancellation terminal）；**runtime 侧保持 health-neutral，不 retry/failover** | 非官方 `finish_reason=cancelled` bridge 仍存在 | `response.cancelled` + `status=canceled` | 可能 `STOP` best-effort | 合法终态，不扣 health |

测试锚点：`responses_failed_stream_to_anthropic_emits_error_not_message_stop`、`responses_failed_stream_to_chat_emits_error_envelope`、`responses_failed_stream_to_gemini_emits_error_not_stop`、`responses_failed_json_to_*`。

## 2. 通用请求侧兼容

请求 body 的事实源是 `runtime/upstream.rs::build_upstream_body_for_provider()` 和 `runtime/middleware.rs`。当前顺序：

1. 解析入站 JSON。
2. 构造 request-scoped pipeline：`OutboundAdapterCompatMiddleware`、`BillingHeaderCchMiddleware`、必要时 `EnsureMaxTokensMiddleware`。
3. 运行 inbound middleware。`BillingHeaderCchMiddleware` 会从 Claude Code system 文本开头剥离动态 `x-anthropic-billing-header:` / `cch=...` 并保存到 `PipelineContext.billing_cch`。
4. 如果是 Codex Responses 转 Chat/Anthropic，转换前用 `CodexHistoryStore` 补回上一轮缺失的 call item。
5. 只在存在 conversion route 时执行有损检测；默认放过并写 `X-Transformer-Lossy`，用户开启 `lossy_rejection_enabled` 后才拒绝，且 `X-Allow-Lossy: true` 可绕过。
6. 写入或改写最终上游 `model`：先查 provider 精确模型改写规则（2.6），未命中再走各 CLI family/default 映射，最终剥离 `[1M]` / `[1m]`。
7. Gemini source 转非 Gemini target 且 route streaming 时写 `stream=true`。
8. thinking rectifier 重试路径才清理推理回放状态。Claude 入站仍执行 `strip_thinking_blocks`；新增覆盖 `target_protocol=AnthropicMessages` 且 `source_protocol=OpenAiResponses` 的路径（Codex→Anthropic 桥接，含 agent 路由），转换前整条删除 `input[].type=reasoning`，并在 target 为 Anthropic 时删除顶层 `reasoning` 配置（否则不可关闭 thinking 的模型会在重试重建时本地转换失败）。识别上，Claude 路径保留原有 `invalid request` 宽兜底；Responses→Anthropic 路径只接受 encrypted-state 与标准 thinking/signature 固定措辞。正常请求不会预先删除 thinking/reasoning。
9. `/responses/compact` 走 compact 专项 compat；Codex remote compaction v2 的 `compaction_trigger` 轮次按原生开关/协议/拒绝记忆决定原样探测或改写摘要（见 §1.6.1），不走 compact facade；Responses source 转 Chat/Anthropic 时，在展开自家 `compaction` capsule 之后、协议转换之前，把剩余外源 `compaction` / `compaction_summary` / `context_compaction` item 中带可回放正文的项替换为说明性 user 消息（见 §2.11）；普通跨协议请求调用 `convert_request_body_with_context()`；同协议请求直通当前 body。
10. target Gemini 时可由 `GeminiShadowStore` 回放上一轮带 `thoughtSignature` 的 model functionCall。
11. target OpenAI Responses 时执行 `prompt_cache_key` fallback（含 GPT-6.2/6.3 指令提升与稳定前缀 hash cache key，见 §2.3）。
12. target OpenAI Chat 时先缓存被 strip 前的 `prompt_cache_key`，再跑 provider pipeline。
13. target OpenAI Chat 后置 `prompt_cache_key` allowlist reinject。
14. xAI native Responses passthrough gate 命中时执行 namespace flatten 和 sanitize（并先按 provider default/声明模型做未知模型回退，见 §5.2）；Copilot `grok-*` 与 OpenCode Go `muse-*` 的 native Responses 复用同一 namespace flatten/restore 管线（见 §5.2、§5.17）。
15. target Anthropic 且 `cache_injection_enabled=true` 时注入 cache_control（`runtime/cache_injector.rs`）。注入必须先做 `normalize_message_contents` + `sanitize_unsupported_cache_controls`，再按 Anthropic 的 4 断点上限裁剪（先丢最早的 message 断点，再丢最早的 tools/system 断点）；结构断点只在缺失时补，且按剩余预算补（tools 优先于 system，总数绝不越过 4 个上限），message anchor 只在客户端一个断点都没给时才规划。planner 标最新可缓存消息，`messages.len() >= 4` 且预算有余时再标倒数第 2 条 `user` 消息（cc-switch `b9263a80`），不使用距末尾 20 block 的窗口锚点；客户端已自规划的断点位置跨轮稳定，重新规划会让前缀 hash 每轮变化、每次请求都付满额 cache write（AxonHub `7444f537`）。回归：`preserves_client_structural_breakpoints_and_fills_message_anchors`、`continuous_tool_loop_anchors_latest_and_prior_user`、`short_history_below_four_messages_only_marks_latest_message`、`long_history_ending_with_assistant_marks_latest_assistant_and_second_last_user`、`does_not_duplicate_when_latest_fallback_lands_on_prior_user`、`skips_prior_user_when_only_one_budget_slot_remains`、`latest_and_prior_user_skip_thinking_redacted_thinking_and_empty_text`、`keeps_client_message_breakpoints_without_replanning`、`trims_excess_client_breakpoints_deterministically`、`keeps_structural_anchors_within_breakpoint_limit`、`keeps_string_system_untouched_when_budget_is_spent`。

### 2.1 outbound adapter 顺序

`runtime/upstream.rs::apply_outbound_adapter_compat_value()` 当前顺序：

1. `filter_private_outbound_fields()` 递归移除 `_` 开头内部字段，但在 JSON Schema `properties`、`patternProperties`、`definitions`、`$defs` 下保留属性名。
2. 用 `ProviderBodyCompat::from_provider_meta()` 识别 provider 方言；用 `ReasoningFieldPolicy::from_provider_meta()` 计算 OpenAI Chat assistant reasoning 字段策略；读取 explicit `codexChatReasoning`，缺失时按明确 effective providerType/apiFormat 做 inference（仅 target Chat 可能得到配置）。
3. target `OpenAiResponses` 时：先执行 `apply_responses_provider_reasoning_effort_compat`（Anthropic 来源 `thinking: disabled` 产生的 `reasoning.effort=none/off` 清理，以及显式识别厂商的 `reasoning.effort` 映射/裁剪；见 §6），再执行 Responses 的 `persistent → disabled` 归一并把它交给后续模型 clamp；随后先把 GPT-6.2/6.3 顶层 `instructions` 提升为输入数组首条 `developer` 消息（无 `previous_response_id` 且模型为 `gpt-6.2-sol` / `gpt-6.2-astra` / `gpt-6.3-astra` 时；见 §2.3）；再按显式 provider/已知模型门控剥离 Codex hosted `web_search` 工具（见 §2.2）。
4. provider body compat before generic：`OpenAiChat` 的 Moonshot/Kimi 分支执行 `JSON Schema → json_object`、固定采样剥离与 `$ref` 兄弟节点包装（不再回填 tool reasoning，见 §5.4），MiMo 分支保留 `reasoning_content` 回填；`OpenAiResponses` 的 DeepSeek 分支执行 `apply_deepseek_responses_reasoning_summary_fallback`（无信封、无 `content`/密文的 summary-only reasoning 项转写为 `content: [{"type":"reasoning_text",...}]` 并清空 `summary`，见 §5.3）；`AnthropicMessages` 的 DeepSeek/MiMo 分支规范化 tool thinking 历史，Moonshot/Kimi 保持原样（见 §5.3、§5.4、§5.12）。
5. target `OpenAiChat` 时执行 Codex Chat reasoning 配置。
6. target `OpenAiChat` 时执行通用第三方 Chat 兼容清理（`normalize_openai_chat_for_provider_compat`：删 `verbosity`/`prompt_cache_key`、按 DeepSeek / xAI `grok-4.5+`·`grok-build-*`（`should_preserve_chat_reasoning_effort` 识别）/ 显式 `preserveReasoningEffort` / reasoning 配置决定是否保留顶层 `reasoning_effort`（显式 `false` 仍优先）；清洗 tools/messages、合并 system）。只有解析后的上游模型是 Gemini 时保留 `extra_content`/`extraContent` 中的 Google `thought_signature`（伪造的 `ai-toolbox.sig.*` 仍剥离），见 §2.2。
7. 有 conversion route 且 source 不是 `GeminiNative` 时清理无 tools 的 tool controls（Chat/Responses：`tool_choice`、`parallel_tool_calls`；Anthropic：`tool_choice`）；Anthropic target 且 `tool_choice` 强制 tool_use 时移除顶层 `thinking`。
8. provider body compat after generic（仅 target `OpenAiChat` 生效：LongCat content array 归一）；target `OpenAiChat` 时接着执行 `gemini_chat_schema::apply_chat_tool_schema_compat()`（Gemini 模型 enum 适配与 `encrypted` 关键字清理），再执行 `fill_gemini_thought_signature_fallback()`（仅 Gemini 3+ 模型，见 §2.2）。
9. target `OpenAiChat` 时执行 reasoning field policy（`reasoning` / `reasoning_content` / `none`），再执行 DeepSeek final reasoning gate。
10. target `OpenAiChat` 或 `OpenAiResponses` 时执行模型级 reasoning effort 归一（`normalize_outbound_reasoning_effort_for_model`，见 §6）。
11. 执行预测式图片/多模态兼容策略。
12. Ollama target 且 target Chat 时最后投影到 Ollama `/api/chat` wire format。

同协议原生 Responses 直通（source/target 均为 `OpenAiResponses`、无 conversion route、provider 非 `CodexOfficial`）在 provider pipeline/outbound adapter 完成之后、发送前执行 `apply_third_party_native_responses_passthrough_if_needed`：先把 `input[]` 最新 `configuration_update.reasoning.effort` 同步到顶层 `reasoning.effort` 再剥离该 item、剥离无 `encrypted_content` 的网关合成 reasoning item id、无可用工具时剥离 `tool_choice`/`parallel_tool_calls`，再做孤儿工具输出/严格历史/arguments 去重修复（详见 §5.1）。Responses → Chat/Anthropic/Gemini 跨协议转换则在 `build_upstream_body_for_provider_with_reasoning_effort` 序列化前做同一 effort 同步，使会话中途修改 effort 与顶层写入一致。

### 2.2 OpenAI Chat 通用兼容

`normalize_openai_chat_for_provider_compat()` 是发往 OpenAI Chat-compatible provider 前的通用清理：

- 删除顶层 `verbosity`、`prompt_cache_key`。
- 非 DeepSeek 且没有显式或 inferred `codexChatReasoning` 要保留 effort 时删除 `reasoning_effort`。自定义（未识别 vendor）Chat provider 可由用户显式 `meta.preserveReasoningEffort=true` 保留顶层 effort（Codex 供应商表单的「透传推理强度」开关，默认开、保存后生效；issue #412）。显式 `false` 强制删除，覆盖 vendor 推断；provider 记录带 `gatewayProfile` 引用时该字段被清空，由 profile 的 `codexChatReasoning` 决定。
- Antigravity agent 路由的 effort 变体解包（`/agent/antigravity_app|antigravity_cli/...`，`POST`）：在 middleware、隐私处理、provider 选择与 model-router 路由查询之前，若请求 JSON body 顶层 `model` 匹配 `<base>@effort-<level>`（`<base>` 非空；`<level>` 大小写不敏感地归一化为 `low`/`medium`/`high`/`xhigh`/`max` 之一），runtime 改写为 `model=<base>` 并写入顶层 `reasoning_effort=<level>`，同时只在运行时标记该请求携带显式 effort，不注入任何额外 HTTP header。OpenAI Chat 兼容清理阶段，`provider_meta.preserve_reasoning_effort` 未显式设置时该标记使 `reasoning_effort` 保留（即使自定义 Chat provider 默认会删除），仍继续走后续 `codexChatReasoning` 映射与模型 clamp；显式 `preserveReasoningEffort=false` 仍优先并删除该字段。非 Antigravity 路由、非 `POST`、无后缀 model 或非法 level 完全不被改写。回归：`antigravity_effort_variant_unwraps_for_chat_upstream_and_preserves_effort`、`antigravity_effort_variant_respects_explicit_preserve_false`、`antigravity_effort_variant_converts_to_gemini_native_xhigh`、`antigravity_effort_variant_unwraps_before_model_router_lookup`、`antigravity_effort_unwrap_leaves_other_routes_and_plain_models_unchanged`。
- 过滤 tools，只保留 `type=function` 且有 `function.name` 的工具，移除 `response_custom_tool`。
- `developer` role 改成 `system`。
- system content parts 压成 string。
- 多个 system 合并到首条；Anthropic Messages 来源（Claude Code）例外：只合并前导连续块，块之后的 system/developer 保持原 index、role 降级为 `user`（`InstructionPlacement`，见 `docs/gateway-protocol-conversion.md` §19.7 F-15）。另有与来源无关的独立原位 developer notice 例外（`<command_sessions>` 与 `<current_time_reminder>`，cc-switch `dfc189fd8` / `b29d60af5`）：整段正文恰为一个独立 XML 块且消息仅含单一非空文本块的 `system`/`developer`——`<command_sessions>…</command_sessions>`（Codex 0.174+ 后台命令状态快照，Refs #10394）与 `<current_time_reminder>…</current_time_reminder>`（Codex persistent mode 时间提示，#10649），由 `shared/system_messages.rs::is_in_place_developer_notice`（组合 `is_command_sessions_snapshot` / `is_current_time_reminder`，经 `is_whole_xml_tag_block` 要求整段匹配且正文不含对应 `tag_end`）识别，`standalone_in_place_developer_notice` 仅允许单一非空文本块——即使在 `MergeToHead` 模式下也不并入首条 system：前一条是 `tool`（字符串 content）时以空行追加到其尾部，否则原位改为 `user` 文本消息（`place_chat_in_place_developer_notice`）；若处于会话最前、紧跟带非空 `tool_calls` 的 `assistant`（不拆开调用与结果）或与其它指令/媒体混在同一消息，则回退并入 system。Anthropic 出站与 Gemini target（`systemInstruction` 除外并原位保留为独立 user turn）同样复用该判定，详见 `docs/gateway-protocol-conversion.md` §19.7 F-15。
- tool call arguments 空值补 `"{}"`。
- 删除 Google 私有 `thought_signature/thoughtSignature`：顶层非空 `thought_signature`/`thoughtSignature` 与 `google` 对象中的非空签名总是删除；`extra_content`/`extraContent` 中的 Google 签名仅在解析后的上游模型是 Gemini（模型 tail 大小写不敏感以 `gemini` 开头）时保留，但其中伪造的 `ai-toolbox.sig.*` 签名仍删除，非 Gemini 模型则整段删除；`extra_fields`/`extraFields` 内层 `extra_content`/`extraContent` 的 Google 签名总是删除（回归：`outbound_adapter_preserves_gemini_thought_signatures_and_fills_missing_fallback`、`chat_tool_call_extra_content_roundtrips_through_responses_and_chat_paths`、`responses_tool_call_extra_content_roundtrips_for_function_and_custom_items`）。
- Gemini 3+ Chat 工具调用签名回退：`fill_gemini_thought_signature_fallback()` 只对数字 major >= 3 的 Gemini 模型生效（支持 relay 前缀、大小写不敏感；`gemini-3.8-flash`、`gemini-4-argon`、`gemini-10` 命中，`gemini-2.5-pro`、`gemma-*` 不命中）。在最后一条 `user` 消息之后的每个 assistant 消息中，检查其首个 `tool_calls[0]` 是否已有非空 `extra_content.google.thought_signature`；缺失时补 `extra_content.google.thought_signature = "skip_thought_signature_validator"`（已有签名保留，并行批次的后续调用不动，损坏的 `extra_content`/`google` 结构会修复为 object）。非 Gemini 3+ 模型 body 字节不变。回归：`detects_gemini_models_and_numeric_version_threshold`、`gemini_fallback_fills_first_call_of_each_current_turn_step`、`gemini_fallback_skips_non_gemini_3_models_without_touching_body`、`gemini_fallback_accepts_relay_prefixes_and_repairs_bad_extra_content`。
- Codex hosted `web_search` 工具剥离（仅 target Responses，位于 provider body compat before generic 之前）：`should_strip_codex_hosted_web_search()` 对 `CodexOfficial` 返回 false；对 `Copilot`、`Mimo`、`Longcat`、`Ollama` 返回 true；对归一化后的显式 `providerType`（trim、lowercase、`_` → `-`）`stepfun`、`teleai`、`xfyun`、`qianfan` 返回 true；对模型 tail 大小写不敏感以 `gemini`、`mimo`、`longcat`、`qwen3-coder` 开头返回 true；其余保持原样。`strip_codex_hosted_web_search()` 删除 `tools` 中 `type=="web_search"` 的项；若 `tools` 因此为空则删除 `tools` 键；若 `tool_choice` 是指向 `web_search` 的对象，或工具清空后仍存在 `tool_choice`，一并删除 `tool_choice`。回归：`codex_hosted_web_search_is_stripped_only_for_explicit_providers_and_known_models`。范围边界（FIX-35）：显式 provider/模型前缀剥离门控已全部落地；`ProviderGatewayMeta` 的 `web_search` 配置开关字段未在本次扩展，不按 URL/host 对自定义供应商猜测拒收，后续按需补配置开关。
- 历史非法工具调用由公共 Chat writer 折叠：`transformer/openai/chat.rs::llm_request_to_chat()` 调用 `preserve_invalid_tool_calls_as_text()`，把 `function.arguments` 不是合法 JSON object 的历史 assistant `tool_calls` 改成 assistant 文本说明并移除其对应 `role:"tool"` 结果（对应结果正文并入该 assistant 的说明文本）；合法历史字节不变，重复执行幂等。回归：`chat_preserve_invalid_tool_calls_folds_malformed_history_and_is_idempotent`、`chat_preserve_invalid_tool_calls_reused_call_id_belongs_to_valid_call`、`responses_invalid_tool_arguments_fold_into_chat_text_history`。
- 删除不支持 tool call 及对应 tool result。
- 删除空 assistant message。

- 工具 schema 适配（cc-switch `1963028e`）：在 provider body compat after generic 之后执行 `runtime/compat/gemini_chat_schema.rs::apply_chat_tool_schema_compat()`。解析后的上游模型为 Gemini（允许 relay 前缀、大小写不敏感）时，删除 schema 节点上的非字符串 `enum`：`type:"string"` 节点保留字符串成员；非字符串节点删除 `enum`，并把 `Allowed values: ...` 追加到 `description`。所有 Chat 目标的工具 schema 都删除 Codex multi-agent v2 的非标准 `encrypted` 关键字。递归只进入 schema 关键字，不进入 `default` / `examples` / `const`，也不改参数名；除 `encrypted` 清理外，其它模型与不含 `encrypted` 的 schema 保持字节不变（含 `encrypted` 的 schema 升级后首次请求会有一次性前缀变化）。这是 schema-shape 变换，不是供应商身份推断：不改变路由、认证、header 或协议方言，providerType 门控规则继续适用。回归：`gemini_chat_schema` 模块用例与 `chat_tool_schema_compat_reaches_the_outbound_adapter_for_gemini`。

这些是 runtime provider compat，不属于 transformer roundtrip 语义。

跨协议 `tool_choice` 的通用保真规则属于 transformer，不在本层：OpenAI `allowed_tools`（Chat 嵌套 `allowed_tools.mode/tools`、Responses 顶层 `mode`/`tools`）按 `ToolChoice::AllowedTools` 保留 mode 与工具子集，Chat/Responses writer 各写回本协议形态，非 function selector（如 MCP `server_label`）原样转发；Anthropic/Gemini target 没有白名单形态，只保留 mode（AxonHub `d5237439`，细节与回归见 `docs/gateway-protocol-conversion.md` §19.4）。本层的 `remove_tool_controls_without_tools`（无 tools 时清空 `tool_choice`）与 §5.5 的 Z.ai `force_tool_choice_auto` 仍按各自既有触发条件优先，不被该保真规则改写。

Responses source 转 Chat 时有两条有意区分的 transformer 输入形态：custom-only 请求保留 `responses_custom_tool` Chat 兼容扩展，到本层再按第三方 Chat wire 能力过滤；请求包含 `tool_search`、namespace、历史 `tool_search_output` 或 `additional_tools` carrier 时，transformer 使用 request-scoped Codex context，提前把这些扩展和同请求 custom tool 投影成普通 Chat function，本层不会再把它们当成 `response_custom_tool` 删除。两条路径都必须保留现有回归，不能无条件构造完整 Codex context 把 custom-only roundtrip 静默降级成普通 function。

Responses source 转 Anthropic Messages 时始终构造完整 Codex context 并无条件改写历史，不再按 `tools` 是否为空门控：即使 `tools: []`（例如 Codex 本地上下文压缩或 remote compaction v2 续轮），历史 `custom_tool_call` / `custom_tool_call_output` 仍改写为携带 `{"input": ...}` 的 function call、namespace 工具名展平为 `namespace__tool`、超过 64 字符的长名称按稳定 hash 消歧；`tools` 非空时 function-only 也走同一路径。`tools: []` 且无 `tool_search_call` / `tool_search_output` / `additional_tools` carrier 时 context 为空：不写入 `request.tools`、`ConversionContext.codex_tool_context` 保持 `None`，仅凭空 context 完成上述历史改写。function、namespace 内 function/custom、顶层 custom、`tool_search` 和 carrier 加载的工具统一注册，投影为普通 Anthropic function tools（`tool_search` 用 `{query,limit?}` 包装，custom 用 `{input:string}` 包装，原始定义写入 description），历史 call/output 和具名 `tool_choice` 同步改写 flat name。Anthropic outbound `tool_call_to_anthropic` 对 `TOOL_TYPE_RESPONSES_CUSTOM_TOOL` 或携带 `response_custom_tool_call` 的 tool call 直接把原始文本输入包装为 `{"input": raw}` 对象（不再当作 JSON 参数解析），覆盖 legacy `/responses/compact` 转 Anthropic 等不经过 Codex 历史改写的路径；普通 function call 的 `tool_arguments_value` 解析/修复/回退语义不变。JSON/SSE 返回转回 Responses 时恢复原生 `tool_search_call`（`execution:"client"`、对象 arguments）、`custom_tool_call`（原始 input、可选 namespace）或带 namespace 的 `function_call`。声明、历史 call/output 和 carrier 内的 `tool_search` 都必须带 client execution；显式 server/未知 `execution` 或缺失 `call_id` 本地报错，缺失 execution 按已核对的 Codex 客户端行为视为 client；hosted tool 继续按既有边界过滤并记录 `native_tool_filtered`；`native_tool_filtered` 的声明扫描同时覆盖顶层 `tools` 与 `input[]` 的 `additional_tools` / `tool_search_output` carrier，避免 Responses Lite 的 carrier hosted tool 被静默丢弃。回归：`responses_to_anthropic_empty_tools_wraps_custom_tool_call_input_as_object`、`responses_to_anthropic_empty_tools_keeps_namespace_and_long_tool_names`、`responses_to_anthropic_declared_custom_tool_does_not_double_wrap_input`、`responses_compact_to_anthropic_wraps_custom_tool_call_input_as_object`、`tool_call_to_anthropic_wraps_responses_custom_tool_input_as_object`、`responses_to_anthropic_empty_tools_wraps_custom_tool_call_as_object`、`an_anthropic_target_compacts_history_containing_custom_tool_call`。

Responses source 转 Gemini Native 时仍只为 namespace function 生成 namespace-only context。namespace child 声明使用与 Chat 相同的 `flatten_namespace_tool_name()` 投影为普通 function；历史 `function_call` 与具名 `tool_choice` 同步改写 flat name，namespace 类型 choice 降为 `auto`；JSON/SSE 工具调用转回 Responses 时恢复原 `namespace` 与子工具名。最终 flat name 与顶层 function/custom 或其它 namespace child 重名时在本地 fail closed，不向上游发送重复工具声明。该行为是所有 Responses→Anthropic/Gemini 转换的通用 wire 兼容，不受 providerType 开关控制。

Responses source 的并行工具批次在 transformer 入站统一归并（issue #352，架构文档 §8.4），不依赖 `providerType`：连续 function/custom 调用与调用前、中、后的 assistant commentary/reasoning 输出同一条 assistant，随后逐条输出所有结果。非 assistant 消息、工具结果、raw item 与 compaction 边界不跨越；原始 call ID、参数和结果正文保留，不补造缺失结果。namespace/tool search 的 context 路径和 custom-only 的原有扩展路径共用该规则，custom-only 最终 wire 过滤仍沿用上面的既有边界。

这保证 Kimi/Moonshot、GLM/Z.ai 和普通 custom Chat 上游收到合法工具消息序列，包括上游 SSE 在工具调用之后才发出文本的情况；Bailian 的 provider-local 合并 helper 继续保留原触发条件，不代替公共 Responses 转换。`parallel_tool_calls=false` 不能删除或拆散已存在的历史并行批次。回归见 `tauri/tests/coding/proxy_gateway/parallel_tools.rs`、`parallel_tools_matrix.rs`、`parallel_tools_http.rs`：完整协议矩阵和真实 HTTP 后续请求核验最终 wire、完整/部分历史、JSON/SSE/强制聚合、历史缓存和正文日志关闭/截断。

Gemini 的通用工具语义见架构文档 §8.5：同批结果归为一个 user content；入站显式 ID 优先，无 ID 的同名结果按待完成调用逐个匹配；只为缺失调用 ID 生成唯一的本地身份。合成 ID 不回传 Gemini，移除前按调用顺序排列结果并保持媒体归属；普通 Gemini 原生 ID 及对应结果提交顺序保留。Gemini source SSE 和 forced SSE 聚合共用按原生 ID 合并快照的 helper，不能按函数名或 chunk 内位置覆盖并行调用。

### 2.3 prompt cache

- OpenAI Responses target：最终 body 没有非空 `prompt_cache_key` 时，按以下优先级 fallback；显式值不覆盖：
  1. GPT-6.2/6.3 稳定前缀 key（仅模型 tail 为 `gpt-6.2-sol` / `gpt-6.2-astra` / `gpt-6.3-astra`、无 `previous_response_id`、且 provider kind 不是 `CodexOfficial` / `Copilot` / `Xai`）：先执行指令提升（见下），再对 `b"ai-toolbox:responses-pck:v1\0"` + bare model + `tools` 数组的递归键排序规范 JSON（缺失/空为 `[]`）+ 首条 `developer` 输入消息的非空文本（string 直接取，array 拼接非空文本 part 以 `\n` 连接，按 UTF-8 安全截断至 4096 字节）做 SHA-256，取前 16 字节 lowercase hex 生成 `aitb-pck-<32hex>`。`tools` 为空且无首条 developer 文本时不生成。
  2. `gateway_session_id_hint(request, &value)` 提供的稳定 session 线索。
- GPT-6.2/6.3 指令提升（target Responses，位于 outbound adapter 与 prompt_cache_key fallback 两处）：仅当解析后的模型 tail 为 `gpt-6.2-sol` / `gpt-6.2-astra` / `gpt-6.3-astra`、无 `previous_response_id` 且顶层 `instructions` 为非空字符串时，把 `instructions` 写成 `input` 数组第 0 条的 `message`（`role:"developer"`；CodexOfficial 的 `content` 直接是字符串，其它 provider 为 `[{"type":"input_text","text":...}]`），并从顶层删除 `instructions`。按 `input` 原形态保留用户输入：数组在首位插入；字符串包装成标准 user message（CodexOfficial `content` 为原字符串，其它 provider 为 `[{"type":"input_text","text":...}]`）；单个对象保留为第二项；缺失或 `null` 时新建 `[developer]`；其它非预期标量类型不改写请求也不删除 `instructions`。
- OpenAI Chat target：默认 strip `prompt_cache_key`；只有 allowlist providerType 才 reinject，当前包括 `openai`、`openai-chat`、`kimi`、`kimi-coding`、`moonshot`、`moonshot-v1`、`moonshot-coding`。优先使用 explicit pre-strip key，其次 session hint；没有线索不写默认值或随机值。

测试：`responses_prompt_cache_key_falls_back_to_session_header`、`responses_prompt_cache_key_keeps_explicit_request_value`、`chat_prompt_cache_key_strips_by_default_without_allowlist`、`chat_prompt_cache_key_reinjects_explicit_for_allowlisted_provider`、`chat_prompt_cache_key_reinjects_session_when_allowlisted_and_no_explicit`、`gpt_62_responses_lifts_instructions_and_injects_stable_prompt_cache_key`。

### 2.4 图片/多模态兼容

发送前预测式替换由 provider meta 或 model catalog 显式能力驱动：

- `imageInputPolicy=strip/replace/text_only/unsupported` -> 替换图片块为 `[Unsupported Image]`。
- `preserve/keep/vision/multimodal/image/images` -> 保留。
- `imageCapableModels` 优先保留。
- `textOnlyModels` -> 替换。
- model catalog 里的 `supportsImage=false`、`vision=false`、`attachment=false`、`modalities.input` 不含 `image` 等会触发替换。
- Agent provider（`/agent/<id>/...`，记录位于 `cli_provider` 的 `agent:<id>` scope）把模型能力放在 `models[]` 而不是 `settings_config.modelCatalog`。`runtime/providers.rs::load_agent_candidate_providers()` 只把显式 `supports_images == true` 的模型投影为 `settings_config.modelCatalog.models[].supportsImage = true` 后交给 `provider_meta_from_record_inner(..., allow_reference_tool=true)`，进入 `image_capable_models`；默认 `false`（未知/旧记录）省略该字段，不强行加入 `text_only_models`，避免对未勾选视觉能力的模型静默剥离图片。同一路径还按记录声明的白名单 `gatewayProfile.tool` 解析内置渠道的 `providerType`/`reasoningField` 等 effective meta，且不注入 Codex-only `codex_chat_reasoning`（详见 §1.3）；`metadata.api_key_field`、`metadata.is_full_url`、`metadata.model_rewrites` 也按原生 CLI 口径进入 `auth_strategy`（含 `anthropic_platform_uses_bearer_auth`）、`is_full_url` 与 `model_mapping.rewrite_rules`。回归 `agent_provider_models_reach_the_predictive_image_policy`、`agent_provider_resolves_gateway_profile_reference_across_borrowed_cli_key`、`agent_provider_longcat_anthropic_profile_uses_bearer_auth`、`agent_provider_applies_api_key_field_is_full_url_and_model_rewrites`。
- `allowTextOnlyModelHeuristic=true` 才启用模型名启发式；默认不猜。
- 启发式 exact tails 包含 `glm-5.1`、`glm-5.2`（以及 `GLM-5.2[1M]` / `vendor/GLM-5.2` 归一化后的 tail）；不能用 `glm-5.2` 前缀，避免误伤多模态 `glm-5.2v`。

上游错误后的反应式 rectifier：

- 在 HTTP 400/415/422/501 时尝试同 provider 重试；HTTP 404 仅保留一个窄分支：除 OpenRouter 风格的图片能力拒收原话外不作为媒体整流触发条件。`should_rectify_unsupported_media(404, body)` 仅当错误文本（小写）包含 `no endpoints found that support image input` 时返回 true（OpenRouter 将无支持图片输入的 endpoint 报成 404）；其它 404 仍按普通 not-found 进入失败/ failover 语义。
- 触发条件二选一：
  1. 错误文本明确 image/media/vision/attachment unsupported；
  2. 自证性 text-only 短语 `only support text` / `only supports text` / `text only` / `text-only`（无需提到 image；覆盖火山 `Model only support text input`），或 GLM 中文校验错 `content.type 参数非法` + `取值范围 ['text']`（cc-switch `4a0baf69`）。
- 替换 OpenAI/Anthropic image/image_url、Responses `input_image`、Gemini image `inlineData/fileData` 为 `[Unsupported Image]`，并替换 user/assistant 中的非图片媒体 `file` / `input_file` / `input_audio` / `document` 为 `[Unsupported Media]`（预测式纯文本模型与反应式重试共用）。
- 保留 `cache_control`。

测试：`unsupported_media_rectifier_*`、`predictive_media_policy_*`、`agent_provider_models_reach_the_predictive_image_policy`、`known_text_only_model_matches_glm_5_2_exact_tail_not_multimodal_variant`、`predictive_media_policy_replaces_images_for_glm_5_2_when_heuristic_enabled`、`glm_chinese_text_only_error_and_non_image_media_stripping`、`openrouter_404_media_rectifier_matches_only_unsupported_image_endpoint_wording`。

### 2.5 middleware

- `BillingHeaderCchMiddleware`：request inbound 剥离 Claude Code 动态 billing CCH；target Anthropic 时在 outbound body 和 client-facing JSON/SSE reverse 阶段回填，非 Anthropic target 不泄漏。
- `EnsureMaxTokensMiddleware`：只有 provider meta 显式 `defaultMaxTokens > 0` 时加入。按 target 协议写或截断：
  - Anthropic：`max_tokens`
  - OpenAI Responses：`max_output_tokens`
  - Gemini：`generationConfig.maxOutputTokens`
  - OpenAI Chat：`max_completion_tokens` 优先，否则 `max_tokens`

测试：`provider_pipeline_caps_default_max_tokens_in_upstream_body`、`provider_pipeline_strips_billing_cch_for_non_anthropic_target`、`provider_pipeline_restores_billing_cch_for_anthropic_target`。

### 2.6 用户自定义精确模型改写（model rewrites，issue #321）

触发条件：

- provider `data.meta.modelRewrites`（snake/camel 双兼容）是非空 `ModelRewriteRule` 数组，每项 `{ from, to }`；读取侧过滤 `from`/`to` 空白的规则，空数组视为未配置。
- 不是指定 `provider_override_id` 的连通性测试（连通性测试保留用户点选模型）。
- 与 family/default 映射不同，该规则**在所有代理模式生效**：single 模式 CLI 透传模型命中规则时同样改写。
- 聚合模式（`mode = "aggregate"`）按模型名是否自带站点身份区分：命中**已发布 slug 表**（`AggregateSlugEntry.slug`）或解析出 `<site><sep><model>` / `<model><sep><site>` 前缀的请求已经指定了精确上游模型，**跳过本规则**；其余裸模型名（用户手填的模型 id）与其他模式一样命中本规则。判据是「是否命中 slug 表/前缀」而不是「有没有分隔符」——`model_only` 模式下已发布的 slug 本身就没有分隔符（如 `m#2`），它同样算 explicit 并跳过本规则，只有既不是 slug 也不是前缀的模型名（`AggregateRoute.explicit = false`）才走本规则。聚合模式始终不进入 per-CLI family/default/auto-review 映射。

匹配与改写语义：

- 精确匹配：请求模型先剥 `[1M]`/`[1m]` 上下文标记，再按 trim + 大小写不敏感与 `from` 相等比较；不支持通配/前缀/正则。
- 命中后上游模型为 `to` trim 并剥 `[1M]` 后的值，且不再进入各 CLI 的 family/default/auto-review 映射。
- 未命中进入既有 per-CLI 逻辑：Claude family（failover）、Codex default_model/auto_review（failover）、Grok default、ClaudeDesktop family、Kimi default（failover）、Gemini/OpenCode 透传。
- 只改写请求方向，不改回上游响应模型。请求摘要同时记录 `requested_model`（改写前）与 `upstream_model_id`（改写后），成本按改写后真实模型计价。
- Gemini 双路径覆盖：跨协议转 Gemini target 时 path 由 `gemini_native_forwarded_path(upstream_model_id)` 重建；Gemini CLI 入站直通 Gemini target 时 `gemini_forwarded_path_for_provider` 用 resolved 模型替换 `models/<model>` 段（Gemini 的模型在 URL path 而非 body），`models/` 无模型段的 path（模型列表等）原样保留。
- 已知边界：Copilot provider 的 warmup 请求降级（`effective_upstream_model_id_for_request`）发生在本规则之后，命中 warmup 检测时会把改写结果覆盖为 `warmup_model`；这是 Copilot 专项适配的既有层次，不由本规则改变。

各 CLI 优先级：exact 规则 > per-CLI family/default/auto-review 映射 > single 透传。用户配置的规则在 single 和 failover 下都生效——这是与“仅 failover 生效”门控的有意差异：issue #321 的场景是 Codex 单渠道代理下仍会请求被中转站禁用的内置小模型（对话标题模型），只有 all-mode 规则才能覆盖。

源码：

- `types.rs::ModelRewriteRule` / `ProviderGatewayMeta.model_rewrites`
- `runtime/providers.rs::model_rewrites_from_meta()` / `model_rewrite_rules_from_meta()`
- `runtime/upstream.rs::resolve_upstream_model_id()` / `resolve_model_rewrite_rule()`（聚合模式的裸模型名分支复用后者）

测试：

- `provider_meta_reads_model_rewrites_and_filters_blank_rules`
- `provider_meta_reads_snake_case_model_rewrites_and_defaults_to_none`
- `codex_single_exact_rewrite_rule_applies`
- `aggregate_bare_model_still_honours_rewrite_rules_but_explicit_slug_does_not`
- `codex_failover_exact_rewrite_rule_wins_over_default_model`
- `codex_failover_exact_rewrite_rule_wins_over_auto_review_model`
- `model_rewrite_rule_matches_case_insensitively_after_trim`
- `model_rewrite_rule_strips_one_m_marker_from_match_and_target`
- `model_rewrite_rule_skipped_for_connectivity_test`
- `claude_single_exact_rewrite_rule_applies_before_passthrough`
- `claude_failover_unmatched_rule_still_uses_family_mapping`
- `gemini_exact_rewrite_rule_applies`
- `gemini_forwarded_path_applies_resolved_model_segment`
- `gemini_forwarded_path_strips_one_m_marker_from_resolved_model`
- `gemini_forwarded_path_without_model_segment_unchanged`
- `resolved_rewrite_model_reaches_upstream_body_and_gemini_path`

前端：

- 共享编辑器 `web/features/coding/shared/providerModelRewrites/`（`ModelRewritesCollapse` + `modelRewritesUtils`），挂载在 Codex/Claude/Grok/Kimi/Gemini/ClaudeDesktop 的 provider 表单；official 渠道保存时强制清空。切换 gateway profile 时 `modelRewrites` 保留（`mergeGatewayProfileReferenceIntoMeta` 的 delete 白名单不含该 key）。
- 前端测试：`web/test/features/coding/shared/providerModelRewrites/modelRewritesUtils.test.ts`。

### 2.7 Codex failover auto-review 模型映射

触发条件：

- CLI 必须是 Codex。
- Gateway manifest 必须处于 `failover` 模式，并且不是指定 `provider_override_id` 的连通性测试。
- 请求 header `x-openai-subagent` 去空白后等于 `guardian` 或 `auto_review`（大小写不敏感）。

模型选择顺序：

1. auto-review/guardian 请求按当前候选 provider 解析模型，优先使用该 provider 的 `settingsConfig.autoReviewModelOverride` / `auto_review_model_override`。
2. 顶层 override 缺失或为空白时，兼容旧数据里的 `settingsConfig.modelCatalog.models[].autoReviewModelOverride` / `auto_review_model_override`，取首个非空值。
3. 仍未命中时回退该候选 provider 的 `default_model`。
4. 再没有时透传客户端请求里的 `model`。

主会话请求不读取 auto-review override；Codex failover 主会话仍只使用当前候选 provider 的 `default_model`。Codex `single` 模式下 auto-review/guardian 与主会话一样透传请求模型。所有分支最终都会剥离模型名中的 `[1M]` / `[1m]` 上下文标记。

默认模型来源仍是 provider `settings_config.config` 中 Codex `config.toml` 的 `[chat].model`，没有时回退根级 `model`。`modelCatalog` 只用于 legacy auto-review override 兼容，不能当作 Codex 主会话默认模型来源。

源码：

- `runtime/providers.rs::provider_from_record()`
- `runtime/providers.rs::codex_auto_review_model_from_settings()`
- `runtime/providers.rs::codex_auto_review_model_from_catalog()`
- `runtime/upstream.rs::is_codex_auto_review_request()`
- `runtime/upstream.rs::resolve_upstream_model_id()`

测试：

- `codex_provider_loads_default_model_from_config_toml`
- `codex_provider_loads_auto_review_model_from_model_catalog_legacy`
- `codex_provider_top_level_auto_review_overrides_model_catalog_legacy`
- `codex_provider_blank_auto_review_override_falls_back_to_catalog_then_none`
- `codex_failover_auto_review_uses_channel_auto_review_model`
- `codex_failover_auto_review_falls_back_to_channel_default_model`
- `codex_failover_auto_review_both_none_passthroughs_requested_model`
- `codex_failover_auto_review_header_value_auto_review_is_recognized`
- `codex_failover_main_session_ignores_auto_review_model`
- `codex_single_auto_review_preserves_requested_model`

### 2.8 最终思考强度的日志观测（issue #332）

`runtime/observability.rs::final_upstream_reasoning_effort()` 读取最终 attempt 的请求体快照；不改写出站 body，也不反向使用客户端原始值。根据响应携带的实际 `target_protocol` 选择对应字段，再对非空字符串 trim/lowercase；不能将其它协议遗留字段当作实际出站 effort：

| 目标协议 | 出站字段 |
|---|---|
| OpenAI Chat | 优先 `reasoning_effort`，回退该协议的 OpenRouter 方言 `reasoning.effort` |
| OpenAI Responses | 优先 `input[]` 最后一条非空 `configuration_update.reasoning.effort`，否则仅 `reasoning.effort` |
| Anthropic Messages | 仅 `output_config.effort` |
| Gemini Native | `generationConfig.thinkingConfig.thinkingLevel`，或对应 snake_case 表示 |
| 未知 | 不推断，返回空值 |

只记录明确发送的 effort；原生 `none` 等字符串保留原意，boolean thinking 开关和 `budget_tokens` 不猜成 low/high。若 provider 兼容或 rectifier 删除了 effort，则该次记录为空，不能回退到客户端原字段或模型名后缀。无上游 URL/响应快照的本地 schema 拒绝也不记录该字段；实际上游错误响应不因失败而丢失 effort。此信息独立于正文保存开关，SQLite 摘要和 JSONL summary 使用同一结果。

Responses 目标（仅该协议）在展示层把最终上游 body 的 `reasoning.effort="disabled"` 归一记为 `persistent`（Codex 的 persistent 档位在线上就写作 `disabled`，openai/codex#40799）；这只是展示/统计值，出站 wire body 不被改写。Chat 目标的 `reasoning_effort="disabled"` / `reasoning.effort="disabled"` 仍记为 `disabled`。在途行 `runtime/live_requests.rs::LiveRequestBodyHints::extract` 按 `forwarded_path`（去 query）区分请求路径：`/v1/responses` 与 `/v1/responses/compact` 上 `/reasoning/effort="disabled"` 同样归一为 `persistent`，`/v1/chat/completions`、Anthropic、Gemini 路径保留原值（Responses 路径上的顶层 `reasoning_effort` 也不归一）。自 2026-12-28 起，Responses 目标与在途路径还会优先读取最终上游/原始请求 body `input[]` 中最后一条非空 `configuration_update.reasoning.effort`（trim/lowercase，`disabled` 同样展示为 `persistent`），空更新才回退顶层 `reasoning.effort`；仅 `target_protocol == OpenAiResponses` 或 Responses 路径生效，无上游快照的本地 schema 拒绝仍返回空值。回归：`final_effort_prefers_latest_configuration_update_effort`、`body_hints_prefer_latest_configuration_update_effort`、`third_party_native_responses_compat_syncs_mid_session_effort`、`mid_session_effort_updates_reach_every_converted_upstream`。回归：`final_effort_reads_explicit_upstream_dialects_without_inference`、`body_hints_normalize_responses_disabled_effort_to_persistent`。

Copilot 的 warmup 模型和 Chat/Responses 动态 target 在每次 attempt 的发送入口前统一解析，连接失败和本地拒绝继续使用同一份 effective provider。首包失败/空响应包装继承原 response 的 target，不能用供应商默认 API 格式覆盖。

回归：`runtime/observability.rs::tests::final_effort_reads_explicit_upstream_dialects_without_inference`、`final_effort_ignores_fields_from_other_protocols`、`final_effort_round_trips_with_body_storage_disabled_and_metrics_only`，以及 `runtime.rs` 的同协议 Messages（含冲突协议字段）、Messages → Responses 真实转发和 `copilot_failed_requests_keep_effective_protocol_and_effort`（空响应、流式首包失败、连接失败）测试。更完整的指标范围见 [架构文档](gateway-protocol-conversion.md) §11.4 和 [Gateway 模块约束](../tauri/src/coding/proxy_gateway/AGENTS.md)。

### 2.9 按模型速度档改写（model service tiers，issue #414）

背景：Codex 的模型目录里声明 `service_tiers` 只是「该模型支持哪些档」的**声明**，Codex 桌面端不选就不发 `service_tier`。同一渠道上不同模型的取舍不同（例如某模型 tps 低必须走 Fast，另一模型开 Fast 又过贵），所以需要网关按模型把「没指定档位」的请求补成指定档。

触发条件：

- provider `data.meta.modelServiceTiers`（snake/camel 双兼容）是非空 `ModelServiceTierRule` 数组，每项 `{ model, serviceTier }`；读取侧丢掉模型名空白或档位不可识别的行，空数组视为未配置。
- 目标是 OpenAI Chat / Responses（`service_tier` 只在 OpenAI 族协议里是有效字段）。Anthropic Messages / Gemini Native 目标静默跳过。
- 匹配键是**最终上游模型**（`upstream_model_id`，即模型改写与聚合路由解析之后的值），归一化与 `modelRewrites` 一致：剥 `[1M]` + trim + 大小写不敏感 exact。聚合模式下命中已发布 slug 或 `<site><sep><model>` 前缀的请求解析出的真实模型同样参与匹配。
- 请求体当前的 `service_tier` **不是**可识别的高级档（`priority` / `fast` / `ultrafast`）时才写入。CLI 自己显式选的档位永远优先，本规则只补「没选」的情况。

改写语义：

- 写入的是**规范化后的线上值**（`priority` = Fast / `ultrafast`），不是配置里的字面拼写：`fast` 会被归一成 `priority`，因为 OpenAI 请求侧只认 `priority`（字面 `fast` 判 unsupported tier），Codex 自身也做同样的归一。
- 执行位置是 `build_upstream_body_for_provider` 的最后一步（协议转换与 outbound pipeline 之后、cache 注入之前），所以注入的档位与真正发往上游的 body 一致。
- 与 `modelRewrites` 的差异：① 匹配改写后的上游模型而非请求模型；② **不**跳过连通性测试（档位不影响「被测的是哪个模型」这一语义）；③ 不需要 `allow_provider_model_mapping` 门控。
- 计费联动：改写发生在 `observability::final_upstream_service_tier` 读数之前，所以改写出的档位会按 provider `data.meta` 的 `fastCostMultiplier` / `ultrafastCostMultiplier` 计价（未配置即只记录档位、不加价）。

源码：

- `types.rs::ModelServiceTierRule` / `ProviderGatewayMeta.model_service_tiers`
- `runtime/providers.rs::model_service_tiers_from_meta()`
- `runtime/upstream.rs::resolve_service_tier_override()` / `apply_model_service_tier_override()`，调用点在 `build_upstream_body_for_provider()`

测试：

- `provider_meta_reads_model_service_tiers_and_drops_unknown_tiers`
- `provider_meta_reads_snake_case_model_service_tiers_and_defaults_to_none`
- `forced_service_tier_fills_a_request_that_asked_for_standard`
- `forced_service_tier_fills_a_request_that_omitted_the_tier`
- `forced_service_tier_keeps_the_clis_own_premium_choice`
- `forced_service_tier_skips_models_without_a_rule_and_non_openai_targets`
- `forced_service_tier_matches_trim_case_insensitively_after_stripping_one_m`

前端：

- 共享编辑器 `web/features/coding/shared/providerServiceTiers/`（`ServiceTierOverridesCollapse` + `serviceTierOverridesUtils`），经 `ProviderFormSections` 的 `showModelServiceTiers` 挂载，当前只在 Codex provider 表单接线；official 渠道保存时强制清空。切换 gateway profile 时该 key 保留（`mergeGatewayProfileReferenceIntoMeta` 的 delete 白名单不含它）。

### 2.10 Claude auto-mode 安全分类器重试环本地拦截

背景：Claude Code 的 auto-mode 安全分类器不可用时，会把失败的分类器 tool_result 回填给模型并重试；连续三轮都失败时每轮只会重放同样的历史并持续消耗 token。`runtime/compat/classifier_guard.rs` 在转发前识别这一精确形状并本地返回 400，不发送上游请求。

触发条件（`classifier_retry_loop(body)`）：

- 本地前置校验：非 agent 路由、CLI 为 Claude 或 ClaudeDesktop、POST、`forwarded_path` 以 `/messages` 结尾、source protocol 为 `AnthropicMessages`、body 可解析为 JSON。调用点在 `runtime/upstream.rs` 的路由入口处理阶段，先于任何上游请求；同一 helper 也在 `forward_plugin_inference` 顶部执行，覆盖 `/plugin/<channel>/v1/messages` 与 Magpie 根路由 `POST /v1/messages`（在 middleware/privacy/provider 选择之前）。
- body 的 `tools` 必须是非空数组。
- 从 `messages` 末尾反向扫描：连续出现至少 3 组「assistant 消息 + 紧随其后的失败 user 轮」；每个 user 消息的 `content` 必须是非空数组且每个 block 都是 `type=="tool_result"`、`is_error==true`，且其 `content` 是包含目标文案的字符串或含匹配 `type=="text"` block 的数组；匹配文案为 `is temporarily unavailable, so auto mode cannot determine the safety of ` 或 `The auto mode classifier is temporarily unavailable, so `。
- 同一 user 轮内的并行多个失败 `tool_result` 只计为一轮；新的 user 消息、成功结果或任何非分类器错误会重置/中断计数；非 assistant/user 角色或非数组 content 立即返回 false。

本地响应：HTTP 400 JSON envelope（`privacy_error_value` 按入站协议成形），`error.code = "classifier_loop_detected"`，`error.message = CLASSIFIER_LOOP_MESSAGE`，请求记录 `error_category = "classifier_loop_detected"`，不扣 provider 健康。

回归：`classifier_guard.rs` 模块单测 `stops_after_three_failed_turns`、`a_new_user_message_or_success_resets_the_streak`、`classifier_calls_and_other_tool_errors_are_not_blocked`、`parallel_tool_failures_count_as_one_turn`、`recognizes_text_blocks_but_not_successful_or_mixed_results`；集成测试 `tauri/tests/coding/proxy_gateway/rectifier_http.rs::claude_classifier_loop_is_rejected_locally_without_upstream_request` 与 `plugin_anthropic_and_magpie_classifier_loops_are_rejected_locally_without_upstream_request`（确认上游未收到请求）。

### 2.11 外源 Responses compaction 跨协议回放

- 仅 Responses source 转换为 Chat 或 Anthropic 时生效：在展开自家 remote compaction capsule（`remote_compaction.expands_capsules()`）之后、`convert_request_body_with_context()` 之前，`replace_foreign_compaction_items_for_conversion()` 扫描 `input[]`，对仍剩余的 `compaction` / `compaction_summary` / `context_compaction` 项：若 `compaction_item_replay_text()` 能抽出可回放正文，则整项替换为同一条说明性 user 消息（`compaction_context_message`）；无法抽出正文的项保持原样交给 transformer。
- 自家 capsule 已在更早步骤展开为可读上下文；Responses→Responses 原生直通完全不经过该函数，压缩项及密文原样保留；Responses→Gemini 不属于此替换路径。
- 回归：`foreign_compaction_is_replayed_as_user_message_only_for_non_responses_conversions`。

### 2.12 Claude Code Auto mode 上游兼容与本地分类器适配

`runtime/compat/claude_auto_mode.rs` 负责 Claude Code Auto mode 扩展到第三方/跨协议上游时的 wire 兼容；服务端 Guard Model（`claude_safeguards_enabled=true`）的请求/响应编排见 [`gateway-protocol-conversion.md`](gateway-protocol-conversion.md) §14.9。两者都属于 runtime 层，不进入 `transformer/`。

**目标剥离（未开启服务端 Guard Model 时）**：

- 调用点：只在 `source_protocol == AiProtocol::AnthropicMessages` 时生效。请求 body 在 `runtime/upstream.rs::build_upstream_body_for_provider_with_reasoning_effort()` 解析入站 JSON 之后、pipeline/observations 之前调用 `should_strip_server_safeguards_for_target(provider, target_protocol, upstream_model_id)` 决定是否剥离；请求头在 `build_upstream_headers_for_route()` → `build_upstream_headers_with_preserved_goog_api_client_for_source()` 末尾以同一函数（`upstream_model_id` 取最终上游 body 或原始 body 的 `model`）决定是否剥离 `anthropic-beta`（`build_upstream_headers()` 为兼容入口）。开启服务端 Guard Model 时，`claude_safeguards.rs::prepare_safeguard_plan()` 已先对主请求剥离 `dangerous_tool_use` 与 `dangerous-tool-use-*` beta，本层不再产生变化。
- 判定（任一命中即返回 `true`）：`target_protocol != AiProtocol::AnthropicMessages`；`provider.plugin_provider.is_some()`；`ProviderBodyCompat::from_provider_meta(Some(&provider.meta), target_protocol).is_some()`（Bedrock/Vertex/Copilot 等特殊平台）；上游模型不是 Claude 模型（`is_claude_model_id`：剥 `[1M]`/`[1m]` 后缀、取最后一个 `/` 之后的 tail、转小写并把 `.`/`_` 归一为 `-`，检查是否包含 `claude`）。无 `provider` 的测试入口按 `target_protocol != AnthropicMessages || !is_claude_model_id(upstream_model_id)` 同口径判定。
- 改写：body 用 `strip_dangerous_tool_use_safeguards()` 只移除 `safeguards[]` 中 `type == "dangerous_tool_use"` 的条目，保留未知 safeguard 类型，数组被清空时删除顶层 `safeguards` 键；header 用 `strip_dangerous_tool_use_beta_from_headers()`（或 `HeaderMap` + preserved vec 的 `strip_dangerous_tool_use_beta_from_header_map()`）从每个 `anthropic-beta` 值中移除大小写不敏感的 `dangerous-tool-use-*` token，保留其它 beta token（以 `, ` 重连），token 全部移除时删除该 header（两条 header 路径保持 `HeaderMap` 与 preserved vec 一致）。
- 原生 Anthropic Claude 通道（非插件、非 `ProviderBodyCompat` 特殊平台、`target_protocol == AnthropicMessages`、上游模型含 `claude`）保持 `safeguards` 与 `dangerous-tool-use-*` beta 原样透传。

**客户端本地分类器请求适配**：

- 识别条件（`is_claude_local_classifier_request`）：`tools` 缺失、`null` 或空数组；`system`（字符串或 text block 数组）包含 `<block>` 或 `<severity>`；`messages` 中至少一条 `role == "user"` 消息的 content（字符串或任一 text block）去前导空白后以 `<transcript>` 开头。普通请求不命中。
- 改写（`adapt_claude_local_classifier_body`）：仅对非原生 Claude 目标生效（`target_protocol != AnthropicMessages || !is_claude_model_id(upstream_model_id)`，`upstream_model_id` 为映射后的上游模型）。`max_tokens` 为整数且 `0 < max_tokens < 2048` 时追加 `2048`（`CLASSIFIER_REASONING_ROOM`）；目标协议不是 `AnthropicMessages` 且 body 没有显式 reasoning 控制（`thinking`、`reasoning_effort`、`output_config.effort` 均缺失或为 `null`）时写入 `thinking: {"type":"disabled"}`。该改写位于协议转换之前；原生 Anthropic Claude 目标不改写 `max_tokens` 也不注入 `thinking`。
- 源码：`runtime/compat/claude_auto_mode.rs`、`runtime/upstream.rs::build_upstream_body_for_provider_with_reasoning_effort()`、`runtime/upstream.rs::build_upstream_headers_for_route()` → `build_upstream_headers_with_preserved_goog_api_client_for_source()`（`build_upstream_headers()` 兼容入口）。

测试：

- 模块单测（`runtime/compat/claude_auto_mode.rs::tests`）：`beta_token_matching_is_case_insensitive`、`strip_beta_headers_keeps_other_tokens_and_drops_empty_header`、`strip_beta_header_map_matches_vec_helper`、`strip_safeguards_keeps_unknown_types_and_removes_empty_key`、`should_strip_for_non_compatible_targets_only`、`detects_local_classifier_shape_only`、`adapts_max_tokens_only_for_non_claude_or_cross_protocol`、`explicit_reasoning_control_is_not_overridden`。
- HTTP 集成（`tauri/tests/coding/proxy_gateway/claude_safeguards_http.rs`）：`guard_disabled_strips_non_claude_target_and_expands_local_classifier_tokens`（未开 Guard Model 时非 Claude Anthropic 目标剥离 `safeguards` 与 beta header，并把本地分类器 `max_tokens=64` 扩为 `64 + 2048`）、`guard_disabled_keeps_safeguards_for_native_claude_target`（原生 Claude 目标保留 `safeguards`、`dangerous-tool-use-*` beta 与原始 `max_tokens`）。同文件其余 `guard_*` 用例覆盖服务端 Guard Model，见架构主文档 §14.9。

## 3. 通用响应侧兼容

响应事实源是 `runtime/upstream.rs::build_gateway_response()`。

### 3.1 streaming 判定

`should_stream_response()` 只对 2xx/3xx 生效：

1. `Content-Type: text/event-stream` 优先进入 SSE 路径。
2. 明确非 SSE Content-Type，例如 `application/json`，不走 SSE wrapper，即使 request body 写了 `stream:true`。
3. 缺少 Content-Type 时，才 fallback 到 request `stream:true` 或 Gemini route streaming。
4. Ollama `application/x-ndjson` / `application/x-json-stream` 或请求显式 `stream:true`（修复 `ollama.com` 返回 `application/json` 的 NDJSON 流，AxonHub `9aca39c0`）进入 Ollama NDJSON -> Chat SSE 转换，只对 Ollama provider_kind 生效。

非流式客户端路径（`aggregate_sse_stream_for_non_streaming_client()`）采用「前缀嗅探 + 立即切流式聚合」：仅保留有限前缀（`MAX_DECOMPRESSED_BODY_BYTES` 上限）判断是否为完整 JSON object；一旦首个非空白字节不是 `{`，或前缀超过嗅探窗口，立即把已缓冲前缀与剩余流 `chain` 后交给对应的 `aggregate_*_sse_stream()` 边读边聚合，不再把整条流无界缓存进 `chunks`。若流自然结束且 trim 后以 `{` 开头并能解析为完整 JSON object，则跳过 SSE 聚合直接原样返回该 JSON（即使上游 `Content-Type` 是 `text/event-stream`）；完整 JSON 路径的 raw body 快照始终受 `raw_body_limit` 约束。回归：`sse_aggregation_returns_complete_json_object_with_sse_content_type`、`sse_aggregation_streams_event_prefixed_body_and_oversized_json_candidate`（单测）、`tauri/tests/coding/proxy_gateway/rectifier_http.rs::responses_json_body_with_sse_content_type_is_preserved`（集成）。

### 3.2 SSE wrapper 顺序

当前流式路径顺序（未标注的包装器都只在非 content-encoded 文本流上执行）：

1. Copilot Responses 稳定 item id 包装器（`runtime/compat/copilot_responses.rs::wrap_copilot_responses_stable_item_id_sse_stream`；仅 HTTP 2xx、provider kind 为 Copilot、target `OpenAiResponses` 且非 content-encoded）：按 `output_index` 记录首个非空 item id，把后续 `response.output_item.added` / `response.output_item.done` 的 `item.id`、同 `output_index` 事件的 `item_id` 以及 `response.output[].id` 统一改写为首次出现的 id；`response.created` 重置映射；保留 framing（含裸 `\r`/`\r\r`）、`[DONE]`、非法 JSON、空行/注释块，未完成事件缓冲上限 64 MiB。模块回归：`stabilizes_item_ids_across_lifecycle_events`、`resets_on_response_created_and_preserves_invalid_json`、`rewrites_bare_cr_events_with_double_cr_delimiters_across_chunks`。
2. 第三方 native Responses（非 `CodexOfficial`）迟到工具参数补全适配器（`runtime/compat/codex_responses.rs::wrap_late_arguments_repair_sse_stream`，仅在 HTTP 2xx 且空 `done` 早于增量时暂存补齐）。
3. xAI native Responses / 复用路径的 2xx 恢复（`wrap_namespace_restore_sse_stream`：namespace restore + 完成态 `function_call` 整浮点参数转整数；仅当 2xx 且 namespace restore map 非空，或 xAI native Responses 无转换路由，或 Copilot `grok-*` target Responses）。
4. Gemini shadow record。
5. Bailian OpenAI Chat SSE filter。
6. xAI/Grok OpenAI Chat SSE filter。
7. Ollama NDJSON -> OpenAI Chat SSE。
8. protocol SSE conversion。
9. Codex Responses SSE record（按客户端 session/thread 头隔离作用域）。
10. request-scoped reverse pipeline middleware。
11. Grok Build Responses 必需字段与 `sequence_number` 包装器（`runtime/compat/grok_responses.rs::wrap_grok_responses_sse_stream`；`should_fill_grok_responses_required_fields` 仅要求 HTTP 2xx、CLI 为 Grok、source `OpenAiResponses`——不再要求 target 为 `OpenAiResponses` 或无 conversion route；非流路径同样对最终客户端 JSON 执行 `ensure_required_fields_in_json_body`，覆盖 Grok Responses → Chat 等跨协议转换）：递归补齐缺失字段——`type=="output_text"` 的 `annotations: []`、`type=="function_call"` 或事件 `type=="response.function_call_arguments.done"` 的 `arguments: ""`，已有值绝不覆盖；为带字符串 `type` 的 JSON 事件补齐逐流严格递增的 `sequence_number`（从 0 开始；已有数值保留并让计数器推进到 `existing+1` 之后，不回退/不复用）；无变化的块原字节返回，保留 `[DONE]`、非法 JSON、空行/注释块与 framing（含裸 `\r`/`\r\r`），未完成事件缓冲上限 64 MiB。非流 JSON 路径与强制 SSE 聚合后的 Grok 响应同样由 `ensure_required_fields_in_json_body()` 补齐字段（非法 JSON 原样返回）。模块回归：`adds_required_fields_recursively_without_overwriting`、`sequence_numbers_fill_gaps_and_follow_upstream_numbers`、`sse_wrapper_fills_fields_sequences_and_preserves_framing`、`sse_wrapper_handles_bare_cr_events_with_double_cr_delimiters_across_chunks`、`json_body_fills_fields_and_preserves_invalid_json`；集成回归：`tauri/tests/coding/proxy_gateway/rectifier_http.rs::grok_native_responses_fills_missing_fields_and_sequence_numbers`、`grok_responses_to_chat_non_stream_conversion_fills_output_text_annotations`。
12. 客户端写入前：Claude / Claude Desktop 的成功 Anthropic Messages SSE `model` 回写（`runtime/compat/anthropic_response_model.rs`；不比较网关转发的上游模型，仅当响应体中的 `model` 与请求模型不同时才改写字节；保留 event/id/retry/comment 与换行风格，不含 `"model"` 的事件原字节透传；非 identity `Content-Encoding` 的流跳过该包装器）。

provider raw stream filter 必须发生在 protocol SSE conversion 之前。

跨协议转换回 Anthropic 客户端时，`message_start.usage.input_tokens` 是请求级估算（`transformer/llm/estimate.rs`，口径见 `docs/gateway-protocol-conversion.md` §9/§10），没有估算时回退 1；它只影响这一帧，最终 `message_delta` 仍是上游真实计数，usage 记录与隐私脱敏都会剥掉该帧 usage。Chat 上游的空对象、全 `null` 或全零 `usage`（包括 `choices:[]` usage-only 占位）不能触发终态，必须等至少一个正计数或正常 EOF。

`write_streaming_body` 在非二进制且客户端未断开时，流循环结束后无论是否已见终态都会调用 `usage_collector.drain_terminal()` 观察残余 block（末尾缺少空行的最后一个 SSE event），再读取 collector 状态并 `finish` 合并尾部 `usageMetadata`；因此 Gemini 尾部 `usageMetadata` / `error` / `finishReason` 不丢失。Gemini 协议流（客户端 `source_protocol == GeminiNative` 且 SSE 明文非二进制）在 HTTP 200 后收到 SSE `error` envelope 时以错误 code 记请求状态（无有效 4xx/5xx code 记 502）、`error_category=upstream_stream_error`、note=`HTTP 200 / SSE {code}` 或 `HTTP 200 / SSE error`；上游自然 EOF（非客户端断开/传输错误/超时，且未丢弃超限事件）且仅发 thought parts、无正文/tool call/非空 `finishReason`/`blockReason`/`error` 时记 502 `stream_incomplete`、`HTTP 200 / SSE ended without finishReason`；Gemini CLI 已收集 billable usage 的两类情况仍保持 200/Completed 以保护 session import 去重（Agy/其它 Gemini 客户端或 Agy 带 usage 仍失败）。这两种失败不向客户端追加合成错误事件，客户端收到字节保持不变；Gemini `FINISH_REASON_UNSPECIFIED` 按未给出 `finishReason` 处理（cc-switch `6da6f679f` / `7d5eaa6df`）。回归：`usage_parser.rs::sse_usage_collector_tracks_gemini_thought_only_and_error_envelopes` / `sse_usage_collector_drains_unterminated_gemini_terminal_for_existing_callers`，`runtime/http_io.rs::gemini_sse_error_after_http_200_is_logged_as_failed_with_error_info` / `gemini_unterminated_last_sse_event_is_read_for_usage_error_and_finish` / `gemini_thought_only_early_close_logs_502_with_unchanged_client_bytes` / `gemini_other_streams_without_finish_reason_are_not_thought_only_failures` / `gemini_thought_only_client_disconnect_is_not_marked_502`。

StreamKernel 与本轮涉及的 runtime SSE 包装器（`wrap_late_arguments_repair_sse_stream`、`wrap_namespace_restore_sse_stream`、`wrap_copilot_responses_stable_item_id_sse_stream`、`wrap_grok_responses_sse_stream`、Anthropic model 回写包装器、pipeline 反向包装器 `wrap_pipeline_outbound_sse_stream`）的未完成事件缓冲受 `transformer/sse.rs::MAX_SSE_EVENT_BYTES`（64 MiB）约束：StreamKernel 以目标协议错误事件终止；这些 wrapper 在排空完整事件后检查未完成缓冲，超限时把错误排在已解析事件之后并以各自 `Err(String)` 形态终止，避免 writer 在首个错误处丢弃已排队的完整事件。provider 专用的 Bailian/xAI Chat raw filter 使用各自的既有缓冲，不在该上限内。完整但超限的单事件仍走既有解析路径。

非 identity `Content-Encoding` 的流式响应（上游忽略 `Accept-Encoding: identity`，或自定义头覆盖了它）按路径区分处理：
- **隐私关闭 + 同协议直通**：不做解压，跳过上述全部文本 SSE 包装器与记录器、跳过首块语义探测，原字节连同 `Content-Encoding` 透传；writer 不向压缩流追加明文错误事件，干净 EOF 记为 Completed（TTFT 回退首 chunk、usage 留空）。
- **隐私关闭 + 跨协议转换或 Ollama NDJSON→Chat SSE**：上游为 `gzip` / `x-gzip` 时，先经 `runtime/content_encoding.rs::decode_gzip_body_stream_with_prefix(..., "upstream_stream_decode_failed")` 有界流式解压（逐 member 校验 CRC32/ISIZE 尾部并支持串联 member，尾部缺失或损坏必须报错）并删除 `Content-Encoding`/`ETag`/`Content-MD5`，再建立 `snapshot_response_stream`（保证 `upstream_response_body` 落明文）并进入 Ollama adapter / 跨协议转换；其它不支持编码（`zstd`/`br`/`deflate` 等）无法安全流式转换，网关删除实体校验头并在首块送达客户端前以 502 `upstream_stream_first_chunk_failed` fail-closed（回归见 `tests/coding/proxy_gateway/compressed_sse_http.rs`）。
- **隐私开启**：`gzip` / `x-gzip` 必须先由 `runtime/content_encoding.rs::decode_gzip_body_stream`（前缀 `"privacy_stream_decode_failed"`，映射 `privacy_restore_failed`）有界流式解压、删除实体头，再进入 SSE 占位符还原与后续转换；其它编码在首个 body 字节前 fail-closed。不能把压缩字节直接交给还原器（UTF-8 失败会破坏直通），也不能跳过还原（请求侧占位符会泄漏），回归 `privacy_restores_a_gzip_compressed_sse_stream`。
- 非流式路径与 SSE 聚合路径（非流客户端、compaction、aux）先解压并删除实体头再解析/转换，不支持的编码 fail-closed；不把压缩字节送进任何文本转换器或聚合器。

`write_streaming_body` 的 `first_token_ms` 是语义首输出时间：只有首个真正携带模型输出的 SSE 事件才计时（`runtime/first_output.rs::FirstOutputProbe`），Anthropic 的 `message_start` / `ping` / 空 `content_block_start`、Responses 的 `response.created` 与非工具 `output_item.added`、usage-only chunk 等生命周期帧不计入；Chat 的 role-only delta 计入；非 SSE 流仍按首 chunk；退化扁平 SSE 回退首 chunk。Codex Responses WebSocket 的投递帧复用同一值判定（`value_starts_output`），不再以 `response.created` 首帧计时。前端对 `success === false` 的请求不展示 TPS。

Codex history 与 Gemini shadow 的旁路 SSE 记录器也遵循同一 SSE 分帧不变量：当缓冲区同时出现 `\n\n` 和 `\r\n\r\n` 时，必须消费物理位置更早的 delimiter，不能因固定换行优先级把多个 provider event 合并。裸 `\r` / `\r\r` / `\r\r\n` 分帧与拆行统一复用 `transformer/sse.rs` 共享 helper（`find_sse_block_delimiter*`、`split_sse_lines`、`split_first_sse_line`），并贯通 Copilot/Grok/Codex/xAI Responses 包装器、`GeminiShadowStore`、`usage_parser` 与 upstream SSE 解析。回归测试为两个 side store 模块中的 `takes_physically_earliest_sse_delimiter`，以及 `gemini_shadow.rs::records_bare_cr_sse_stream_with_double_cr_delimiters`、`copilot_responses.rs::rewrites_bare_cr_events_with_double_cr_delimiters_across_chunks`、`grok_responses.rs::sse_wrapper_handles_bare_cr_events_with_double_cr_delimiters_across_chunks`、`codex_responses.rs::late_arguments_repair_handles_bare_cr_events_with_double_cr_delimiters`、`usage_parser.rs::bare_cr_and_double_cr_blocks_are_framed_and_classified_across_chunks`、`transformer/sse.rs::shared_block_delimiter_helper_handles_cr_framing_and_complete_tail`。reverse pipeline 的 `rewrite_sse_block_with_outbound_stream` 以及 `first_output.rs::FirstOutputProbe` 也使用同一共享 finder 与 `split_sse_lines`（支持全部 8 种 delimiter 与裸 `\r` / `\r\r` 分帧，并保留原 delimiter/framing），回归 `rewrite_sse_block_handles_bare_cr_and_mixed_delimiters_with_outbound_stream`、`bare_cr_and_mixed_delimiters_detect_first_output`。

### 3.3 非流 JSON 顺序

非流 JSON 路径：

1. Ollama 2xx/3xx JSON 先转 OpenAI Chat JSON。
2. compact success/error 走 compact 专项转换。
3. protocol response/error conversion。
4. xAI native Responses 2xx restore。
5. reverse pipeline response middleware。
6. 用最终 body 和原始 upstream body 共同做 failure/empty response 分类。

Responses 非流 response output 中的多个 `reasoning` item 由 transformer 按出现顺序合并 summary 文本，最后一个有效 `encrypted_content` 作为 provider-local signature；runtime 只负责后续 provider wire 兼容，不覆盖该公共 IR 语义。回归测试：`responses_response_accumulates_multiple_reasoning_items`。

客户端写入阶段（`runtime/http_io.rs::write_response`）对 Claude / Claude Desktop 的成功 Anthropic Messages 响应做 `model` 回写：不比较网关转发的上游模型，只要客户端可见 JSON 的顶层 `model` / `message.model` 与请求模型不同就改成请求模型（中继可能在无映射时归一化模型名）；改写后更新 `response_body_bytes` 并删除失效的 `Content-Length` / `ETag` / `Content-MD5`，由 writer 重新计算长度。上游请求、usage 与定价仍使用真实上游模型。SSE 同一行为见 §3.2。

### 3.4 rectifier 默认行为

当前 `ProxyGatewaySettings` 默认：

| 设置 | 默认 | 行为 |
|---|---:|---|
| `thinking_rectifier_enabled` | `true` | Claude 入站 4xx，或 `target_protocol=AnthropicMessages` 且 `source_protocol=OpenAiResponses`（Codex→Anthropic 桥接）4xx thinking/signature/加密推理状态兼容错误（与 Responses 加密状态整流共用 `message_reports_unreadable_encrypted_state`，含 Bedrock `invalid encrypted reasoning` 与跨账号/跨供应商 `created for/under a different` 拒收文案）后，清理 thinking/signature；Responses 源在转换前整条删除 `input[].type=reasoning`，同 provider 重试一次且不扣健康 |
| `responses_encrypted_content_rectifier_enabled` | `true` | OpenAI Responses target（含 Codex 与 Claude→Responses）非 compact 路径在 4xx、HTTP 500/502 中仅限自证型加密状态拒绝（结构化 `invalid_encrypted_content` / `param=encrypted_content`，或自证的加密状态无法验证/解密、固定原话加密函数输出 `Encrypted function output content could not be decrypted or decoded.`；泛化 5xx 不触发）、HTTP 200 SSE 首包前（含 Model Router target 与 `/plugin/<channel>` 直连端点）、或 2xx 非流式 JSON 失败信封（`status:failed/cancelled` / `error`）中收到不透明状态拒绝（`encrypted_content` / 加密函数输出无法验证解密、Bedrock `invalid encrypted reasoning`（直出/LiteLLM 包装 JSON 或纯文本，不单凭笼统 `validation_error` 触发）、跨账号/跨供应商 `created for/under a different` 拒收文案、Azure 跨资源（`different ... resource` 仍优先走清空 id 分支）、`array_above_max_length`、`Expected an ID that begins with`、xAI `invalid-argument` 的 `Could not decode the compaction blob` / `Could not decrypt the provided encrypted_content` 固定措辞）时，整条删除所有 `input[].type=reasoning`、清理外源非 `item_reference` 顶层 `id`（保留 `call_id`）并同 provider 重试一次且不扣健康；Claude→Responses 路径优先走本整流器而非 Claude thinking rectifier（避免误走其 `invalid request` 宽兜底并丢失顶层 `reasoning` 配置）；SSE 首包/语义探测的生命周期守卫把 `response.created` / `response.in_progress` / `response.queued` / `response.content_part.added` / `response.reasoning_summary_part.added`、空 `output_item.added`，以及无实质内容的 `response.reasoning_summary_part.done` / `done` 事件视为非实质输出，不提前提交成功；`array_above_max_length` 仅当请求确实带非空 `reasoning.content` 时触发。2xx 失败信封若带 `Content-Encoding`（gzip/deflate/br）先按 4xx 同规则解压、剥离实体头后再检测，回落 `Buffered` 的 body 必须是已解压明文。压缩条目在错误点名 compaction（官方报 `item cmp_...` 时由 `runtime/rectifier/opaque_state.rs::message_names_compaction` 按 `compaction` 或 `item cmp_` 匹配并置 `replace_compaction`；仅点名 `item rs_...` 保持不替换，cc-switch `34b2d9603`，Refs #10459）或 target 非官方时替换为可读文本（自家 capsule 解出摘要、别家密文换占位、无载荷删除）；`compaction` / `compaction_summary` / `context_compaction` 三种别名与发送前展开共用 `codex_remote_compaction` 的同一识别/消息构造，不各自分叉。第三方 400/422 且请求含无法识别的 compaction 时只替换压缩条目并保留推理链。函数输出和历史 `agent_message` 中的加密片段换占位；末尾当前 `agent_message`（子 agent 任务）保留，若是唯一不可读状态则返回本地终态 400 `unreadable_encrypted_agent_task`（不扣健康、不重试、不 failover；2xx 信封、4xx 路径和 SSE 首包整流返回 `Ok(None)` 三条路径一致）。携带历史 reasoning 的加密子 agent 任务在剥 reasoning 重试后再次被拒，同样立即 400 终态（RECT-023），不再重试或 failover。重建正文（尤其解包自家 capsule 后）会还原明文，所有整流重试在发送前必须再次执行 `privacy.prepare`，失败按本地 `RequestSchema` 收尾并 `privacy.fail()`。`invalid_id_prefix` 只删前缀不匹配 id、保留 `previous_response_id`，Azure 跨资源才清空全部 id。compaction-only 兜底只替换压缩条目。任意 Responses target 发送前剥离 `encrypted_content` 为 `ai-toolbox.sig.*` 的内部签名 reasoning（原生 `gAAAA...` 密文与无密文 reasoning 保留），官方 Codex target 另清理无密文 reasoning 和前缀不匹配 id；Codex 同协议 Responses WebSocket（开启 `codex_websocket_enabled`）按轮复用本整流器：只对携带不透明状态的普通轮次暂存输出前生命周期帧，收到自证型拒绝后在同连接重发一次整流正文，已输出实质内容后不重试，RECT-023 显式本地 400 与健康豁免，失败尝试的密文进入同一负缓存供后续轮次预剥离，详见 §7.1 |
| `thinking_budget_rectifier_enabled` | `true` | Anthropic target 非流 4xx 遇到 `budget_tokens < 1024` 预算约束，或上游拒绝 `thinking.type="disabled"` 时，修正预算或移除 disabled `thinking` 并同 provider 重试一次。disabled 拒收词表（`runtime/thinking_budget.rs::should_rectify_thinking_disabled`）覆盖：`requires adaptive thinking` + `omit thinking or use`（Claude 5.x 等仅支持 adaptive thinking 的模型，cc-switch `a0df1eabe` #10460），以及同时命中 `(thinking \| reasoning)`、`disabled` 与 `not allowed` / `requires adaptive thinking` / `mandatory` / `cannot be disabled` / `can not be disabled` 的文案（含 MiniMax-M3.1-Flash 与 OpenRouter `Reasoning is mandatory ... cannot be disabled`，cc-switch `3a2559217` #10446）；触发范围为全部 `target_protocol == AnthropicMessages`（含 OpenRouter 与 Claude Desktop），无关的 thinking/reasoning 拒收不触发。回归：`detects_openrouter_mandatory_reasoning_rejection`、`detects_claude_adaptive_thinking_required_rejections`、`skips_unrelated_thinking_and_reasoning_rejections` |
| `cache_injection_enabled` | `false` | target Anthropic 时才注入 cache_control |
| `lossy_rejection_enabled` | `false` | 有损转换默认放过并写 warning；显式开启后才硬拒绝 |

xAI native Responses passthrough 不是用户开关控制，而是严格自动门控，详见 5.2。

### 3.4.1 Responses 可选采样参数拒收的一次性整流

非配置开关的独立 rectifier（`runtime/rectifier/optional_sampling_param.rs`）：

- 仅 target `OpenAiResponses` 且上游返回 HTTP 400 或 422 时，才尝试识别并同 provider 重试一次；不限于 Claude source。
- 错误正文必须不超过 64 KiB 且是结构化 JSON `{error:{param,code,type,message}}`；`param` 只能是 `temperature` 或 `top_p`。
- 明确值/范围类错误永不触发：`code` 为 `invalid_value` / `invalid_parameter_value` / `invalid_enum_value` / `unsupported_value` 时返回 None；`message` 含 `value`/`values`/`range`/`between`/`minimum`/`maximum`/`min`/`max` 单词、`must be`、`only the default` 或 `only 1` 等值限定词时也不触发。
- 仅在自证参数本身不受支持时触发：`code` 为 `unsupported_parameter` / `unknown_parameter` / `unrecognized_parameter`；或 `error.type` 同时含 `unsupported` 与 `parameter` 且不含 `value`；或 `message` 含 `unsupported parameter` / `unknown parameter` / `parameter is not supported` / `parameter not supported` 且无上述值限定词。
- 命中后用 `strip_optional_sampling_param()` 只删除被拒的那一个顶层字段（另一个采样字段保留），经 `execute_rectified_retry(..., false)` 同 provider 重试一次，不叠加其它整流器。
- 回归：模块单测 `accepts_explicit_unsupported_parameter_codes_and_messages`、`rejects_value_range_and_unrelated_errors`、`strips_only_the_rejected_top_level_field`；集成测试 `tauri/tests/coding/proxy_gateway/rectifier_http.rs::claude_responses_optional_sampling_param_retry_removes_only_rejected_field`。

### 3.5 响应读取与传输保护

- 非 2xx 错误正文读取超时上限 10 秒：非流路径按 `body_read_timeout_secs = max(1)` 计算正常超时，成功响应使用该正常值；非成功状态读取错误正文时使用 `min(10)` 秒上限。HeaderPreserving 路径的 `bytes_with_timeout(Some(timeout))` 取调用方超时与内部 body budget 的较小值，超时错误映射为 `GatewayFailureKind::Timeout` 并保留 `Timed out reading upstream response body` 前缀（不再忽略调用方上限、也不阻塞 60s/600s）。若等待正文超时且匹配 `error_body_read_timeout()`（超时类的 `Timed out reading upstream response body` / `Timed out reading plugin response body`），不把原始非 2xx 重新分类为连接错误：置空错误正文、记录 `error_body_read_timed_out`、保留原始 HTTP status 与响应头；超时时不保存上游正文快照。rectifier 候选缓冲分支同样用 `max(1).min(10)` 秒，超时后返回保留原 status 与空正文的缓冲响应，而不是返回传输错误。回归：`timeout_helpers_recognize_body_read_timeouts_without_reclassifying_connection_errors`、`bytes_with_timeout_honors_caller_deadline_over_long_body_timeout`、`header_preserving_body_read_honors_caller_timeout_and_degrade_preserves_status`。Codex remote compaction passthrough 的 400/422 非 SSE 错误体也使用 `max(1).min(10)` 读取上限并在超时时跳过解压、降级为空 body（保留原 status/headers 继续摘要重试；2xx 保持完整非流超时），回归 `codex_compaction_passthrough_stalled_400_and_422_error_bodies_degrade_to_summary_retry`。
- 已写出 POST 请求体不做透明重放：header-preserving fallback 判定 `header_preserving_fallback_allowed(method, request_body_written, has_custom_proxy)` 仅在无 custom proxy 且（方法为安全方法，或请求体尚未写出）时允许回退到全局客户端重发一次；对已写出 body 的 POST 等不安全方法不再重放，避免上游重复处理。回归：`header_preserving_fallback_never_replays_written_unsafe_methods`。HeaderPreserving 外层总超时按请求体是否已写出区分阶段（写出前 `PreWrite`、写出后 `PostWrite`，经 `body_written` 标志），已写出的 POST 不得误判为可回退重放；回归 `timeout_after_request_body_write_is_post_write`。
- ChatGPT 官方后端请求压缩回退是“不透明重放”的显式例外：仅对最终 URL 严格为 `https://chatgpt.com/backend-api/codex/responses` 的 POST 且最终 body ≥64 KiB 的请求启用 zstd；压缩请求收到 415 或裸 400 压缩拒绝时用原始明文 body/headers 重发一次（不是重放已执行请求），并通过客户端 session/thread key 记住后续明文；普通 400/401/413/429/500 及非压缩拒绝不重发。见 §5.1 与 `runtime/request_compression.rs`。
- 非流 2xx 协议失败信封（顶层 `error`、裸 `status:"failed"`、顶层 `type:"error"`、字符串 `error`、嵌套 `response.error` 或缺失 message）统一按 `UpstreamBadRequest` 处理：`forward_to_upstream`、`forward_model_router_targets` 与 `send_resolved_endpoint_request` 三入口改写成 HTTP 502 `{"error":{"type","message"}}`（优先从 `upstream_response_body` 提取上游 type/message，缺失 message 回退 `response generation failed`），保留 `upstream_status_code=Some(original)`、请求/响应快照与 attempt/failover 元数据；按原状态与 `UpstreamBadRequest` 判定 retry/failover，但跳过 health 扣分及 Model Router `record_failure`。回归 `codex_to_anthropic_non_stream_2xx_failure_envelope_returns_502`、`claude_to_responses_non_stream_2xx_failure_envelope_returns_502`、`direct_plugin_non_stream_2xx_failure_envelope_becomes_502`、`model_router_non_stream_2xx_failure_envelope_returns_502_without_health_penalty`、`model_router_non_stream_2xx_failure_envelope_fails_over_without_router_failure_penalty`。

## 4. 当前 profile 概览

以下由当前 `tauri/resources/gateway_provider_profiles.json` 抽取。`*` 表示该 tool 的默认 endpoint。

| profile | providerType | compat 声明 | 当前 endpoint 摘要 |
|---|---|---|---|
| `deepseek` | `deepseek` | DeepSeek Chat/Anthropic | Claude `anthropic*`/`openai_chat`；Codex/Gemini/Grok `openai_responses*`/`openai_chat`/`anthropic_messages` |
| `zai_cn` / `zai_en` | `zai` | Z.ai Chat | Claude `anthropic*`/`openai_chat`；Codex `openai_responses*`/`openai_chat`/`anthropic_messages`；Gemini/Grok `openai_chat*`/`anthropic_messages` |
| `doubao` | `doubao` | Doubao metadata | Claude `anthropic*`/`openai_responses`；Codex/Gemini/Grok `openai_responses*`/`anthropic_messages` |
| `bailian` / `bailian_coding` | `bailian` | Bailian tool merge/SSE filter | Claude `anthropic*`/`openai_responses`；Codex/Gemini/Grok `openai_responses*`/`anthropic_messages` |
| `moonshot` / `kimi_coding` | `moonshot` | Moonshot Chat/Anthropic | Claude `anthropic*`/`openai_chat`；Codex/Gemini/Grok `openai_chat*`/`anthropic_messages` |
| `modelscope` | `modelscope` | remove metadata | Claude `anthropic*`/`openai_chat`；Codex/Gemini/Grok `openai_chat*`/`anthropic_messages` |
| `longcat` | `longcat` | Chat content array | Claude `anthropic*`/`openai_responses`；Codex/Gemini/Grok `openai_responses*`/`anthropic_messages` |
| `mimo` / `mimo_token_plan` | `mimo` | Anthropic tool thinking | Claude `anthropic*`/`openai_responses`；Codex/Gemini/Grok `openai_responses*`/`anthropic_messages` |
| `openrouter` | `openrouter` | reasoning object/field | Claude/Codex/Gemini/Grok 都是 `openai_chat*` |
| `siliconflow_cn` / `siliconflow_en` | `siliconflow` | Codex Chat `enable_thinking` | Codex/Gemini/Grok `openai_chat*` |
| `stepfun_cn` / `stepfun_ai` | `stepfun` | Codex Chat low/high effort | Codex/Gemini/Grok `openai_chat*` |
| `minimax_cn` / `minimax_global` | `minimax` | Codex Chat `reasoning_split` | Claude `anthropic*`/`openai_chat`；Codex/Gemini/Grok `openai_chat*`/`anthropic_messages` |
| `ollama` | `ollama` | Ollama `/api/chat` | Claude/Codex/Gemini/Grok 都是 `openai_chat*` |
| `github_copilot` | `github_copilot` | Copilot headers/token/dynamic route | Codex/Gemini/Grok `openai_chat*`，runtime 可请求级切 Responses |
| `xai` | `xai` | xAI Chat/Responses | Codex `openai_chat*` + `openai_responses`；Gemini/Grok `openai_chat*` |

注意：

- 有些 profile 当前默认 endpoint 不是 OpenAI Chat，但 runtime 仍存在 Chat 兼容分支；只有 provider target protocol 实际为 Chat 时才会触发。
- SiliconFlow、StepFun、MiniMax 没有独立 `ProviderBodyCompat` 分支；它们的当前兼容主要通过 Codex Chat reasoning meta/inference 和通用 Chat transformer/parser 覆盖。

## 5. 逐 provider/channel 兼容

### 5.1 OpenAI-like 与 Codex official

触发条件：

- 普通 OpenAI-like Chat/Responses 走通用 target protocol 兼容。
- Codex official adapter 触发于 `providerType=codex|openai-codex|chatgpt-codex|codex-official` 且 target protocol 为 `OpenAiResponses`。
- `category=official` provider 仍不参与 Gateway 候选；Codex official adapter 不改变这个安全边界。

请求侧：

- Codex official Responses body 强制 `stream=true`、`store=false`、`parallel_tool_calls=true`。
- 移除 `max_tokens`、`max_completion_tokens`、`max_output_tokens`、`temperature`、`top_p`、`metadata`、`user`（Chat 侧客户端可能带顶层 `user`，ChatGPT Codex 后端对该字段返回 400；AxonHub `147e6791`）。`max_output_tokens`、`temperature`、`top_p` 同样不被 ChatGPT Codex 后端接受；跨协议转换（Chat/Anthropic → Responses）后再进入该 compat 也必须剥离，且 `build_provider_pipeline` 对 CodexOfficial 的 Responses 目标跳过 `EnsureMaxTokensMiddleware` 以免被重新加回。回归 `provider_body_compat_codex_official_responses_forces_required_fields`、`codex_official_compat_strips_max_output_tokens_from_converted_sources`、`codex_official_responses_compat_strips_sampling_and_fills_instructions_tools`。
- 缺失时补齐默认 `instructions: ""` 与 `tools: []`；客户端已有的非空 `instructions` 或 `tools` 原样保留。
- 确保 `include` 包含 `reasoning.encrypted_content`。
- 确保 `reasoning.summary="auto"`。
- headers 补 `Accept: text/event-stream`。
- 缺 `Originator` 时写 `Originator: ai-toolbox`。
- 缺 `Session_id` 时从 header `session_id` 或 header `x-codex-turn-metadata` JSON 中的 `session_id` 推导（不读 body `session_id`）。
- 保留客户端已有 `Originator`、`Session_id`、`Chatgpt-Account-Id`。
- 缺 `Chatgpt-Account-Id` 时尽力从 bearer JWT payload 的 OpenAI/ChatGPT account claim 解析。
- 非 `CodexOfficial` 的 Codex 第三方 provider：`build_upstream_headers` 对第三方 OpenAI Responses/Chat 剥离 ChatGPT 身份头（`chatgpt-account-id`、`openai-organization`、`openai-project`、`version`、`x-oai-*`、`x-openai-*`、`x-responsesapi-*`，保留 `session_id` 与 `x-codex-turn-state`）；当目标协议是 `AnthropicMessages`（Codex → Anthropic）时，通过 `is_codex_client_fingerprint_header` 进一步剥离 Codex 客户端指纹与会话头（`session_id`、`session-id`、`thread-id`、`conversation_id`、`x-client-request-id`、`originator`、`openai-beta` 及 `x-codex-*`、`x-stainless-*` 前缀，保留 `user-agent`/`content-type`，cc-switch `6e53984ca`）。同协议原生 Responses 走 `runtime/compat/codex_responses.rs` 清理 Codex 0.163+/0.167+ OpenAI 私有字段、将孤儿 `function_call_output` / `custom_tool_call_output`（缺 `call_id`，或自包含请求中找不到前序 call）降级为 user 消息并延迟出并行工具批次、延后批次内交错的 developer/system notice、对 Moonshot/DeepSeek/Doubao（以及 Kimi 模型）修复工具批次内的空 assistant 与中插 assistant、去重历史 `function_call.arguments` 的重复 JSON 键，并在 2xx SSE 上挂载迟到工具参数补全流适配器。
- 非 `CodexOfficial` 的原生 Responses 直通（source/target 均为 `OpenAiResponses`、conversion route 为空）执行 `runtime/compat/codex_responses.rs::apply_third_party_native_responses_request_compat`：在既有私有字段清理、孤儿 tool output 降级/分组、严格工具历史修复与重复 arguments 去重之外，新增 `drop_auto_tool_choice_without_tools`——仅当 `tool_choice == "auto"` 且共享 `request_has_tools` 判定无可用工具（顶层 `tools` 缺失/null/空数组，且 `input[]` 中没有携带非空 `tools` 的 `additional_tools` / `tool_search_output` carrier）时删除 `tool_choice` 与 `parallel_tool_calls`；有可调用工具、`tool_choice` 为 `none`/其它值或缺失时请求字节不变（cc-switch `56ac21cf1` / #10850）。`request_has_tools` 同时供 compaction 摘要请求与 `compaction_tool_choice` 整流器复用；DeepSeek 原生明文 `reasoning.content` 不被该兼容层改写。回归：`drop_auto_tool_choice_without_tools_only_removes_default_choice_when_no_tools`、`third_party_native_responses_compat_drops_auto_tool_choice_without_tools`、`third_party_native_responses_compat_preserves_deepseek_plaintext_reasoning`。
- 同一第三方原生 Responses compat 链在 `configuration_update` 剥离前调用 `sync_codex_configuration_update_effort` 把最新非空 `configuration_update.reasoning.effort` 同步到顶层 `reasoning.effort`（保留 `summary`/`context` 等字段；Responses wire 归一后 `persistent` 为 `disabled`；`CodexOfficial` 路径保留 `configuration_update` 且不覆盖顶层初始 effort）；`strip_converted_reasoning_ids` 仅移除无 `encrypted_content` 且 id 属于网关合成形状（`rs_<response>_<digits>`、`rs_resp_*`、`reasoning_<digits>`）的 reasoning item 的 `id`，保留真实上游 id、带密文项与所有非 reasoning item（cc-switch `faaabf99e`/`866a655f7`/`d46474021`）。Responses → Chat/Anthropic/Gemini 转换在序列化前同步同一最新 effort，`persistent`/`disabled` 沿用既有转换归一化。回归：`codex_configuration_update_effort_reads_last_non_empty_update`、`strip_codex_openai_only_fields_syncs_configuration_update_effort`、`sync_configuration_update_helper_preserves_other_reasoning_fields`、`third_party_native_responses_compat_syncs_mid_session_effort`、`third_party_native_responses_pipeline_syncs_and_strips_configuration_update`、`mid_session_effort_updates_reach_every_converted_upstream`、`strip_converted_reasoning_ids_drops_gateway_ids_and_preserves_native_items`。
- ChatGPT 官方后端大请求体压缩（cc-switch `6aa60364a`）：`runtime/request_compression.rs` + `runtime/upstream.rs::send_request_with_chatgpt_compression` 仅当最终上游 URL 为 `https://chatgpt.com/backend-api/codex/responses`（POST、scheme https、host 大小写不敏感、path 精确匹配）且最终 body（脱敏/改写后）≥64 KiB、无现成 `Content-Encoding`、会话未记忆明文时，用 zstd level 3 压缩并设置 `Content-Encoding: zstd`（>1 MiB 放阻塞线程池；同时维护 header-preserving raw 的 `PreservedHeader` 与 `HeaderMap`、移除旧 `Content-Length`）；遇 415 或裸 400 压缩拒绝（`{"detail":"Bad Request"}` 或错误字段含 `content-encoding`/`body_encoding`/`zstd`/`decompress` 标志）自动改发明文重发一次，仅明文成功时按客户端 session/thread key 在进程内有界内存记住（上限 1024），后续同会话跳过压缩；普通 400/401/413/429/500 与明文重试失败不记忆；第三方上游、`/responses/compact` 与 plugin host 发送不压缩。回归：`only_chatgpt_responses_endpoint_is_compressed`、`compression_rejections_are_distinguished_from_ordinary_errors`、`plain_session_memory_is_keyed_by_client_session`、`zstd_roundtrip_preserves_bytes_for_small_and_offloaded_sizes`、`zstd_body_returns_none_when_compression_does_not_shrink`、`compression_headers_add_zstd_to_map_and_preserved_headers`、`compression_session_key_reads_client_headers_and_metadata_only`、`chatgpt_compression_compresses_large_body_and_roundtrips`、`chatgpt_compression_skips_small_already_encoded_and_unlisted_requests`、`chatgpt_compression_rejection_resends_plain_and_remembers_session`、`chatgpt_compression_plain_retry_failure_keeps_compressing`、`chatgpt_compression_ordinary_errors_are_returned_untouched`。
- 重试边界：HTTP `401`/`402`/`403`（`GatewayFailureKind::Auth`）跳过同 provider 重试（`can_retry_current_provider` 返回 `false`），直接 failover 到下一候选。

响应侧：

- 官方 Codex 上游可能被强制流式。客户端非流时 runtime 聚合 Responses SSE 为 Responses JSON，再按需要做 response conversion。
- 聚合必须等待 terminal event；缺 terminal event 按连接错误进入 retry/failover。
- issue #318 的部分 Codex 镜像中转站导出体包含无 `\n\n` 的单行空格分隔 SSE，以及 `codex.rate_limits` / `codex.response.metadata` / `codex.event.balance` 自定义事件；不能凭 HTTP 200、非零 usage 或上游扣费推断成功。`response.reasoning_summary_part.done` 等中间事件里的 item `status=incomplete` 不能提前结束流，但真实 failed/canceled/error 必须保留。
- 无实际 reverse 改写时，出站 pipeline 直接按原 chunk 透传，不等待 SSE 分隔符或 EOF，避免把持续上游数据误计为空闲。需要 CCH 回填的 Anthropic reverse 路径仍按帧改写，遇到 transport error 要先冲刷已读尾部。真正上游停流的 `stream_idle_timeout` 不属于这项兼容。
- 终态/usage collector 按完整事件跨任意网络分片拼接，约 256 KiB 扫描并释放完成事件，单个未完成事件的硬上限为 16 MiB；未闭合 JSON 中的伪 `event:` / `data:` 不得被当成新事件。终态只从实际送达的字节确认，关闭正文日志或截断日志不能改变判定；详见架构主文档的 #318 专项边界。标准分隔符包住的退化扁平事件也必须走 usage fallback，不能只补 terminal 而丢计费数据。
- 回归：`usage_parser.rs::large_terminal_event_survives_every_network_chunk_size` / `partial_flattened_json_does_not_classify_quoted_field_tokens` / `bare_cr_and_double_cr_blocks_are_framed_and_classified_across_chunks`，`runtime/http_io.rs::large_flattened_terminal_reaches_client_independently_of_body_logging` / `charged_200_stream_keeps_real_non_success_terminal_outcomes`，以及 `runtime/upstream.rs` 的 `reverse_sse_*`。补充回归：`flattened_events_with_a_final_blank_line_keep_usage`、`terminal_in_failed_write_is_not_counted_as_delivered`。
- 同一批中转站的 chunked framing 也可能不规范（终止 chunk 缺失、chunk size 行异常、连接提前断开），触发 hyper body 解码层在流中途报错（reqwest 路径统一显示 `error decoding response body`；header-preserving/hyper-util 路径显示 `error reading a body from connection` / `connection closed before message completed`）。`runtime/http_io.rs::is_demotable_stream_body_error()` 会把这类错误 demote 成干净流 EOF，不再注入合成 error event 破坏客户端已收到的流；成败仍按终态事件是否送达判定。这不是 provider 专属规则，对所有上游生效；见架构主文档「流中途 body 解码错误 demote 为干净 EOF」。

源码：

- `runtime/upstream.rs::apply_codex_official_responses_body_compat()`
- `runtime/upstream.rs::inject_codex_official_headers()`
- `runtime/upstream.rs::aggregate_sse_stream_for_non_streaming_client()`

测试：

- `provider_body_compat_codex_official_responses_forces_required_fields`
- `codex_official_headers_set_originator_accept_and_session`
- `codex_official_headers_preserve_client_originator_and_session`
- `codex_official_headers_derive_account_id_from_jwt_when_missing`
- `codex_official_sse_aggregate_*`

### 5.2 xAI / Grok

触发条件：

- Chat 兼容：`providerType=xai|x-ai|grok`，通常 target OpenAI Chat。
- native Responses passthrough：必须同时满足：
  - source protocol 是 `OpenAiResponses`
  - conversion route 为 `None`
  - target protocol 是 `OpenAiResponses`
  - provider kind 是 Xai，即 effective `providerType=xai|x-ai|grok`
- `compat` 里的 `xai_responses_passthrough` 只是 catalog 登记，不是生产开关。

请求侧，OpenAI Chat：

- 对 `grok-4` 删除 `reasoning_effort`、`presence_penalty`、`frequency_penalty`、`stop`。
- 对 `grok-3` / `grok-3-mini`、`grok-build-*` 以及其余所有 `grok-4*` 推理模型（排除含 `non-reasoning` 的型号，AxonHub `eb020516`）在 xAI 字段清理阶段只删除 `presence_penalty`、`frequency_penalty`、`stop`（不移除 `reasoning_effort`）；最终顶层 `reasoning_effort` 的保留由随后的通用 Chat 清理与下一跳 `should_preserve_chat_reasoning_effort` 门控决定。
- `grok-4.5+`（`grok-4.<minor>` 且数字 minor >= 5，含 `xai/grok-4.5`、`grok-4.6`、`grok-4.10` 等前缀/版本写法）与 `grok-build-*` 由 `xai_chat_model_supports_reasoning_effort` 识别，并由 `should_preserve_chat_reasoning_effort` 在通用 Chat 清理中放行顶层 `reasoning_effort`（随后模型级 clamp 对非 GPT 模型透传 `max`）；显式 `preserveReasoningEffort=false` 仍优先删除，覆盖上述默认放行（cc-switch）。
- 支持 `xai/grok-*` 前缀归一后判断。

请求侧，native Responses：

- 未知请求模型回退（`rewrite_xai_unknown_request_model`，在 xAI sanitize 之前执行；`apply_xai_responses_passthrough_with_model_fallback` 负责串起两步）：若 provider default model（`upstream_default_model`）缺失/空白则不改写；请求 `model` 非空且（与 default 大小写不敏感相等、或最后一个 `/` 段以 `grok` 开头且大小写不敏感、或在 `provider.meta.declared_models` 中大小写不敏感命中）时保留原值；否则（缺失、空白或未知 OpenAI/角色/CJK 名称）改写为 provider default model。xAI native Responses 与 Copilot `grok-*` Responses 路径共用该入口。回归：`xai_responses.rs::rewrite_xai_unknown_request_model_cases`、`passthrough_with_model_fallback_rewrites_then_sanitizes`、`upstream.rs::xai_responses_passthrough_rewrites_unknown_model_with_provider_default`。
- 从原始 namespace tools 建 request-local restore map。
- namespace children function 提升为顶层 function，名称使用 `flatten_namespace_tool_name()`。
- 同步改写 input history 的 `function_call.name/namespace`。
- namespace `tool_choice` 降为 `"auto"`；其它指向 namespace child 的 choice 改写为 flat name。
- flat name 与顶层 function/custom 或其它 namespace child 冲突时 fail closed，返回本地 RequestSchema。
- 删除顶层 `prompt_cache_retention`、`safety_identifier`，并过滤 `include` 中的 `output.encrypted_content`（空数组时删除 `include`）。
- 对 `grok-4.5` 清理 presence/frequency penalty、stop。
- 递归删除 `external_web_access`。
- `input[].type=additional_tools` 提升到顶层 `tools` 并去重，carrier item 从 input 删除。
- reasoning item 的 `content:null` 删除 content。
- tools 只保留 allowlist：`function`、`web_search`、`x_search`、`image_generation`、`collections_search`、`file_search`、`code_execution`、`code_interpreter`、`mcp`、`shell`。
- `tool_choice` 指向被删除/unsupported tool 时删除；强制托管搜索 `tool_choice:{"type":"web_search"}`（含跨协议转 xAI Responses）改写为 `"required"` 并仅保留 `web_search` 工具（无存活 `web_search` 时一并删除，cc-switch `5ba95160`）。
- 折叠含非 object 分支的根级 `oneOf`/`anyOf` function 参数 schema（多 object 分支 `required` 取交集），对 `automation_update` 强制安全 object schema 与 `strict:false`。
- 递归将 Codex multi-agent `agent_message` 项改写为普通 `user` `message`（展开 `encrypted_content` 为 `input_text`）。

复用路径（原生 Responses 直通且 target/source 均为 Responses、无 conversion route）：

- Copilot 且解析后模型 tail 以 `grok-` 开头：使用完整 xAI sanitize + namespace flatten/restore（含未知模型回退；不改变动态 target 选择），回归 `copilot_grok_native_responses_uses_xai_sanitize_and_restore_map`。
- OpenCode Go（`providerType=opencode-go|opencodego|opencode-zen`）且模型 tail 大小写不敏感以 `muse-` 开头：只执行与 xAI 相同的 request namespace flatten（namespace children 提升为顶层 flat function、历史 `function_call.name/namespace` 同步改写、冲突 fail closed），保留 request restore map 在 2xx JSON/SSE 上恢复 namespace；不执行 xAI 字段清理（如 `safety_identifier` / `prompt_cache_retention` 保留），其它模型（如 `other-model`、`gpt-5`）body 字节不变。回归：`opencode_muse_native_responses_flattens_namespaces_without_xai_sanitize`。

响应侧：

- xAI Chat SSE filter 丢弃 choices 中全是空 delta、无 finish_reason、无 usage 的 chunk。
- native Responses JSON/SSE 只在 HTTP 2xx 恢复 function_call namespace，并对完成态 `function_call` / `function_call_arguments.done` 的整浮点参数改写为整数（含 `>= 2^64` 守卫，跳过 `*.delta`）；3xx/4xx/5xx 不恢复。
- SSE restore 对 `[DONE]` 原样透传。
- Grok Build 原样透传及跨协议转换时的 Responses 必需字段/sequence 补齐独立于 xAI sanitize，见 §3.2 第 11 步（非流转换 JSON 补齐 `output_text.annotations: []`，已有值不覆盖）。

开关/默认：

- native Responses 兼容是默认自动严格门控，不是用户开关。

源码：

- `runtime/compat/xai_responses.rs`
- `runtime/upstream.rs::should_apply_xai_responses_passthrough()`
- `runtime/upstream.rs::apply_xai_responses_passthrough_if_needed()`
- `runtime/upstream.rs::maybe_filter_xai_openai_chat_sse_stream()`

测试：

- `xai_responses_passthrough_gate_accepts_xai_provider_aliases`
- `xai_responses_passthrough_gate_requires_explicit_responses_source`
- `xai_responses_passthrough_scrubs_native_responses_body`
- `xai_responses_passthrough_skips_non_xai_provider`
- `xai_responses_passthrough_rewrites_unknown_model_with_provider_default`
- `xai_stream_filter_drops_empty_delta_chunks`
- `provider_body_compat_xai_chat_strips_model_specific_unsupported_fields`
- `provider_body_compat_xai_chat_preserves_grok_45_and_grok_build_reasoning_effort`（含 `grok-4.5` / `grok-4.6` / `grok-4.10` / `grok-build-1` 前缀归一、`max` 透传与显式 `preserveReasoningEffort=false` 覆盖）
- `runtime/compat/xai_responses.rs` 内 namespace flatten/restore/sanitize 单测（含 `rewrite_xai_unknown_request_model_cases`、`passthrough_with_model_fallback_rewrites_then_sanitizes`）
- `copilot_grok_native_responses_uses_xai_sanitize_and_restore_map`、`opencode_muse_native_responses_flattens_namespaces_without_xai_sanitize`

### 5.3 DeepSeek

触发条件：

- `providerType=deepseek`。
- Chat、Anthropic target 和 legacy Completion path 各有不同 runtime 分支。
- profile `deepseek` 的 Codex/Gemini/Grok 默认 endpoint 自 2026-08-01 切到 `openai_responses`（官方新增 Responses API 支持），保留 `openai_chat` 与 `anthropic_messages` 作可选 fallback。Responses target 走 OpenAI Responses 直通；除通用 Responses 清理外只执行 DeepSeek 专属的 `apply_deepseek_responses_reasoning_summary_fallback`（见下），不新增独立协议转换；compat 规则 `deepseek_json_schema`/`deepseek_thinking`/`deepseek_disabled_strip_effort` 仍仅作用于 `openaiChat`/`anthropicMessages`。
- `openai_responses` endpoint 的 `baseUrl` 用官方值 `https://api.deepseek.com`（不带 `/v1`，与 DeepSeek 官方 Codex 接入脚本一致）。DeepSeek 服务端对 `/responses` 与 `/v1/responses` 双路径兼容，Codex/Grok CLI 直连按 `base_url + /responses` 可直接命中；走网关时 `build_target_url`（`runtime/routes.rs`）对 OpenAiResponses 固定拼 `/v1/responses` 也能命中。内置官方渠道的 baseUrl 由 profile 提供且已验证可用，因此 Codex/Grok 表单的 `/v1` 软确认对内置 endpoint 跳过（仅对自定义手填地址保留）。
- Codex provider 生成 `ai-toolbox-codex-model-catalog.json` 时，`wire_api="responses"`（native Responses）且 `base_url` 命中 `deepseek.com` 的渠道镜像内置的 DeepSeek 官方 models.json（`tauri/resources/codex_deepseek_catalog_template.json`：freeform `apply_patch`、GPT-5 harness base_instructions、low/high/max reasoning、1m context），不套 neutral 模板的 image/text_and_image 声明；用户显式 `displayName` / `contextWindow` 仍优先，未知模型克隆官方旗舰条目。非 `deepseek.com` host 或非 Responses target（chat/anthropic）仍用 neutral 模板。实现在 `codex/commands.rs`，不进入 runtime/transformer。
- Codex catalog：`deepseek.com` native `/responses` 渠道的 vendor mirror 把 `supports_search_tool` 设为 `false`（DeepSeek Responses API 无 `tool_search`，Codex 会据此把 MCP 工具藏在 tool_search 后面导致调不到；参考 cc-switch `5a040348`）。neutral 模板保留 `true`，因为跨协议目标由网关展平 `tool_search`/namespace 后下发。

请求侧，OpenAI Chat：

- `response_format.type=json_schema` 降为 `json_object`，移除 `json_schema`。
- 按 `reasoning_effort` 写 `thinking.type=enabled|disabled`。
- disabled 时移除 `reasoning_effort` 并清理 assistant reasoning 字段。
- enabled 时 effort 映射：`minimal/low -> low`、`medium/high/xhigh -> high`、`max/ultra/persistent -> max`（cc-switch `2122f7da`）。
- 原生 Responses 路径走 `codex_responses::repair_strict_tool_history`，清理空助手文本并将工具批次内插入的助手说明提到批次首个调用之前。
- 有 tool_calls 的 assistant 历史保留/回填 `reasoning_content`；无 tool_calls 的 assistant 历史移除 `reasoning_content` 和 `reasoning`。

请求侧，Anthropic target：

- 规范化 assistant tool_use 历史 thinking：删除 signature，空 thinking 补 `"tool call"`，`redacted_thinking` 转普通占位 thinking，无 thinking 时插入 `thinking:"tool call"`。
- `thinking.type=disabled` 时删除 `output_config.effort`，必要时删除空 `output_config`，并删除 `reasoning_effort`。

请求侧，OpenAI Responses target（reasoning 回传双层保障）：

- **公共 transformer 层：版本化 reasoning item 信封（Anthropic ↔ Responses，JSON 与 SSE）**。DeepSeek Responses 的明文 reasoning 位于 `reasoning.content: [{"type":"reasoning_text","text":...}]`（cc-switch `24da83eca` / #8140），而 Anthropic `thinking` 块只能通过 `signature`（或 `redacted_thinking.data`）携带不透明回放状态，空签名在真实 Anthropic 上游不可用。`transformer/shared/signature.rs` 定义前缀 `ai-toolbox.openai-reasoning.v1:`（`OPENAI_RESPONSES_REASONING_ITEM_MARKER`）与 IR metadata key `openai_responses_reasoning_item`（`OPENAI_RESPONSES_REASONING_ITEM_METADATA_KEY`），提供 `encode_responses_reasoning_item` / `decode_responses_reasoning_item` / `sanitize_responses_reasoning_item`：
  - 信封只保留白名单字段 `type` / `id` / `summary` / `content` / `encrypted_content`；输出专用字段（如 `status`）在编码和解码时都被剥离；`encrypted_content` 为非空字符串时属 OpenAI 密文形态，明文 `content` 被丢弃，不携带 `encrypted_content` 时保留 DeepSeek 明文 `content` 作为回放载荷。`decode_responses_reasoning_item` 对旧信封重新套用同一白名单。
  - 非流 Responses 输出（`transformer/openai/responses/response.rs::responses_response_to_llm`）在 reasoning item 带非空 `encrypted_content` 或非空 `content` 时把信封写入 message metadata；流式聚合/增量（`transformer/stream.rs`）在 reasoning item 同一条件下发出 `UnifiedStreamEvent::ReasoningEnvelope { envelope, encrypted }`，Anthropic 目标据此生成 `signature_delta`（仅密文无摘要时生成空 `thinking` 块承载签名）。
  - Anthropic 输出（`transformer/anthropic/inbound.rs::llm_response_to_anthropic`）把信封写入 `thinking.signature`；可见 reasoning 文本照常写入 `thinking`，仅有密文且无可见摘要时写出 `thinking: ""` + 信封签名。Anthropic 入站解析历史时，带该前缀的 `signature` / `data` 只有能通过 `decode_responses_reasoning_item` 校验才存入 metadata，`reasoning_signature` 与 `redacted_reasoning_content` 保持为空；损坏信封（前缀命中但 base64/JSON/类型非法）安全丢弃，不回落为 Anthropic 原生签名或 `redacted_thinking`，对 Claude 与非 Claude `/anthropic` 端点均不泄漏。
  - 信封不是原生签名：`guess_signature_provider` 对该前缀固定返回 `Unknown`，`decode_signature_for`（Anthropic/Gemini/OpenAiResponses）与 `responses_encrypted_content_from_signature` 均拒绝它；历史中的信封也不会被发往真实 Anthropic 或 Gemini 上游（Gemini 转换不读取该 metadata，`thoughtSignature` 不会出现信封或密文），只有 Responses 出站经 `responses_reasoning_item_from_message` 优先恢复信封（再用 `sanitize_responses_reasoning_item` 清洗）。
  - Responses 回放（`transformer/openai/responses/shared.rs`）对 `role == "tool"` 消息先输出其 reasoning 项再输出工具结果；assistant 历史中由信封恢复出的 reasoning 项只有在同一 assistant 还输出后续 message 内容或 tool call 时才写入，否则丢弃，避免无后续项的孤立 reasoning 触发上游 `reasoning item without its required following item` 400；非信封的普通 IR reasoning-only 历史保持既有往返行为。
- **runtime 层：DeepSeek Responses 无信封 summary-only 兜底**。`runtime/upstream.rs::apply_openai_responses_provider_body_compat` 对 `ProviderBodyCompat::DeepSeek` 先于 Codex official 分支调用 `apply_deepseek_responses_reasoning_summary_fallback`：遍历 `input[]` 中 `type == "reasoning"` 的项，跳过带非空 `encrypted_content` 或已有非空 `content` 的项（含信封恢复项与原生直通内容）；仅当 `summary` 为可提取非空文本（拼接 `summary_text` / `reasoning_text` / `text` part）时写入 `content: [{"type":"reasoning_text","text":...}]` 并清空 `summary`；纯空白或未知 part 不改写。非 DeepSeek provider、custom/未识别渠道及原始 `summary` 形态保持字节不变；原生 Responses 直通已有 `reasoning.content` 不被改写。回归：`third_party_native_responses_compat_preserves_deepseek_plaintext_reasoning`、`deepseek_responses_moves_summary_reasoning_to_content_without_touching_native_content`、`every_responses_target_strips_ai_toolbox_signed_reasoning_items`（断言 DeepSeek 把 summary-only 明文转为 `content`，非 DeepSeek 保持原 summary）。
- 回归（transformer 信封与往返）：`transformer/shared/signature.rs` 的 `responses_reasoning_item_envelope_round_trips_and_strips_output_only_fields`、`responses_reasoning_item_envelope_keeps_deepseek_plaintext_content`、`responses_reasoning_item_envelope_requires_reasoning_type`、`responses_reasoning_item_envelope_stays_out_of_native_signatures`；`transformer/anthropic/inbound.rs` 的 `corrupted_responses_reasoning_envelope_is_dropped_not_replayed_as_signature`、`corrupted_responses_reasoning_envelope_is_dropped_for_non_claude_endpoints`、`valid_responses_reasoning_envelope_stays_in_metadata_but_not_as_signature`；`transformer/kernel_tests.rs` 的 `responses_encrypted_reasoning_roundtrips_through_anthropic_json_and_sse`、`responses_encrypted_only_reasoning_roundtrips_through_anthropic_json_and_sse`、`openai_reasoning_envelope_history_is_hidden_from_anthropic_and_gemini_upstreams`、`responses_request_drops_orphan_reasoning_from_reasoning_only_assistant_history`、`deepseek_responses_plaintext_reasoning_content_converts_to_anthropic_and_replays`、`responses_response_encrypted_content_roundtrips_and_does_not_leak`。

请求侧，legacy Completion：

- Codex/OpenAI `/v1/completions` 或 `/completions` + DeepSeek provider 改写 URL 到 `/beta/completions`。
- 该路径跳过 Chat body adapter，不进入 transformer 聊天矩阵。

响应侧：

- 没有 DeepSeek 专用 response wrapper；走通用 response conversion、failure classification、usage parser。

源码：

- `runtime/upstream.rs::apply_openai_chat_provider_body_compat_before_generic()`
- `runtime/upstream.rs::apply_anthropic_provider_body_compat()`
- `runtime/upstream.rs::is_deepseek_legacy_completion_forward()`

测试：

- `provider_body_compat_deepseek_chat_rewrites_json_schema_thinking_and_custom_tools`
- `provider_body_compat_deepseek_chat_preserves_reasoning_with_tool_calls_and_strips_without`
- `provider_body_compat_deepseek_anthropic_disabled_thinking_strips_effort_fields`
- `provider_body_compat_anthropic_reasoning_vendor_normalizes_tool_thinking_history`（DeepSeek 与 MiMo 正样本）
- `deepseek_responses_plaintext_reasoning_content_converts_to_anthropic_and_replays`
- `deepseek_responses_moves_summary_reasoning_to_content_without_touching_native_content`
- `third_party_native_responses_compat_preserves_deepseek_plaintext_reasoning`
- `every_responses_target_strips_ai_toolbox_signed_reasoning_items`
- `deepseek_chat_provider_keeps_max_effort_for_real_model_name`
- `deepseek_legacy_completion_route_uses_beta_path`
- `deepseek_legacy_completion_body_skips_chat_adapter`
- `deepseek_host_native_catalog_mirrors_official_entries`
- `non_deepseek_or_non_native_provider_keeps_neutral_template`

### 5.4 Moonshot / Kimi

触发条件：

- `providerType=moonshot|kimi`。

请求侧：

- OpenAI Chat target：`response_format.type=json_schema` 降为 `json_object`；对 `kimi-k2.6`、`kimi-k2.7-code*`、`kimi-k3*` 移除固定采样参数 `temperature`/`top_p`/`presence_penalty`/`frequency_penalty`（AxonHub `10ae626f`）；**不再**为缺失 `reasoning_content` 的 assistant tool_calls 历史回填 `"tool call"` 占位（cc-switch `c8262476`）。
- OpenAI Chat target 的 Moonshot/Kimi JSON Schema `$ref` 兄弟节点包装（before generic 阶段调用 `runtime/compat/gemini_chat_schema.rs::wrap_moonshot_ref_siblings_in_chat_tools()`）：只处理 `tools[].function.parameters`；只沿 schema 关键字递归（不进入 `default` / `examples` / `enum` / `const` 数据值和未知关键字）；当节点含字符串 `$ref` 且对象键数 >1（存在兄弟关键字）时，把 `$ref` 移入 `allOf`（已有 `allOf` 数组则追加 `{"$ref": ...}`，否则新建数组），兄弟关键字保留在原节点；裸 `$ref` 节点和已含 `allOf` 的节点处理幂等，重复执行不再变化。回归：模块单测 `moonshot_wraps_ref_siblings_in_properties_and_defs`、`moonshot_leaves_bare_refs_and_ref_free_schemas_untouched`、`moonshot_appends_ref_to_existing_all_of_and_handles_root_ref`、`moonshot_does_not_enter_data_values_or_unknown_keywords`、`moonshot_only_rewrites_chat_tool_function_parameters`；上游回归 `moonshot_chat_wraps_ref_siblings_into_all_of`。
- 原生 Responses target：走 `codex_responses::repair_strict_tool_history` 修复工具批次内的空助手消息与中插说明。
- Anthropic target：**不再**规范化 assistant tool_use 历史 thinking（不注入占位 thinking、不剥离 `thinking.signature`、不改写 `redacted_thinking`；请求历史保持原样，cc-switch `c8262476`）；`runtime/upstream.rs::normalize_anthropic_tool_thinking_history` 现仅对 `ProviderBodyCompat::DeepSeek | Mimo` 生效。
- Codex -> Chat reasoning 矩阵可用 `thinking` + `reasoning_content`。
- OpenAI Chat `prompt_cache_key` 对 `kimi` / `moonshot` allowlist provider 可 reinject。

响应侧：

- Moonshot/Kimi Anthropic-compatible usage 解析按 provider-aware 规则处理 `cached_tokens` 和可能的负 input token 折扣；该逻辑属于 usage/cost 兼容，不在 transformer。
- Kimi CLI 接管的 OpenAI Chat 兼容 usage 解析除 `prompt_tokens_details.cached_tokens` 外，还会防御性读取 Moonshot 风格顶层 `usage.cached_tokens` 作为 `cache_read_tokens`，并按仓库统一语义把 `prompt_tokens` 当 cache-inclusive 总数扣减 fresh input。该路径仅对 `GatewayCliKey::Kimi` 生效；Codex/Grok/OpenCode 不读顶层 `cached_tokens`，保持共享 `openai_usage` 行为不变（`usage_parser.rs` 的 `openai_usage_with_extra_cache_read_paths`）。

测试：

- `provider_compat_moonshot_rewrites_schema_without_tool_reasoning_backfill`
- `provider_body_compat_moonshot_anthropic_preserves_tool_thinking_history`
- `provider_body_compat_anthropic_reasoning_vendor_normalizes_tool_thinking_history`（正向规范化现仅覆盖 DeepSeek / MiMo，见 §5.3、§5.12）
- `chat_prompt_cache_key_reinjects_explicit_for_allowlisted_provider`
- `parses_kimi_moonshot_style_top_level_cached_tokens`
- `non_kimi_openai_usage_ignores_top_level_cached_tokens`

### 5.5 Z.ai / GLM / 智谱

触发条件：

- `providerType=zai|zhipu|glm|chatglm|bigmodel|big-model`。

端点（官方按 CLI 拆成三条互不通用的路径，内置 profile `zai_cn` / `zai_en` 与之对齐）：

- Claude Code：`/api/anthropic`（Anthropic Messages，`claude` 默认 endpoint `anthropic`）。
- 通用 OpenAI Chat：`/api/coding/paas/v4`（`codex`/`gemini`/`grok` 的历史 endpoint `openai_chat`）。
- Codex：`/api/v1`（OpenAI Responses，CN `https://open.bigmodel.cn/api/v1`、EN `https://api.z.ai/api/v1`），是 `codex` 的默认 endpoint `openai_responses`。官方 Codex 接入文档（`docs.bigmodel.cn/cn/coding-plan/tool/codex.md`）要求 `wire_api = "responses"`，并用 Codex catalog 形状的 `model_catalog_json`。
- 内置 `openai_responses` endpoint 的模型目录是 `glm-5.3`（1M 上下文，默认模型）和 `glm-5-turbo`（200k）。用户已保存的旧 provider 仍持有 `endpointId=openai_chat` 引用，runtime 按引用解析，不会自动迁移到新默认 endpoint。
- 同一个 `/api/v1` 前缀还提供 Codex catalog 形状的模型列表 `GET /models`（`{"models":[{"slug":...}]}`）；模型发现必须识别该 schema（`tauri/src/coding/open_code/models_api.rs::parse_generic_models_response`，模块规则见 `tauri/src/coding/open_code/AGENTS.md`）。
- issue #381 的两处现象都来自这里的错配：Codex 用 Chat endpoint 让网关做 Responses -> Chat 转换时「模型测试」失败；改成 `/api/v1` 后「获取模型」又因 catalog schema 不被 `fetch_provider_models` 识别而报 `Failed to parse models response`。

请求侧，OpenAI Chat：

- JSON Schema response_format 降为 `json_object`。
- `metadata.user_id/request_id` 提升为顶层字段。
- 无 request_id 时生成 `req_<timestamp>`。
- 有 `tool_choice` 时强制为 `auto`。
- 按 `reasoning_effort` 写 `thinking.type`。
- Codex -> Chat reasoning 矩阵可写 `thinking`。
- **待处理（需要跨层方案）**：AxonHub `834eea2b` 的 GLM-5.2+ `reasoning_effort` 与 GLM-5.3 恒开思考（其 #2314）。本仓 Z.ai Chat 的 `thinking.type` 有两个写入点：`runtime/upstream.rs::apply_zai_openai_chat_thinking_compat`（body compat 层）与 Codex -> Chat reasoning 矩阵 `apply_codex_chat_reasoning_config`（有 provider meta 时后者会在 `reasoning_enabled == false` 时清 `reasoning_effort`、写 `reasoning.effort`/`thinking_param`，可能覆盖前者）。只改 body compat 层会让“有 provider meta”与“无 provider meta”两条路径分叉，本轮完整回退、不落地半成品；吸收必须在 reasoning 矩阵内统一决定 `thinking.type` 的最终值，并补 GLM-5.2+/5.3 与 GLM-4.x 的档位回归。结论记录见 `docs/gateway-protocol-conversion.md` 的 2026-09-22 AxonHub 条目。

响应侧：

- 没有专用 response wrapper；走通用 response conversion。

测试：

- `provider_body_compat_zai_chat_moves_metadata_and_forces_auto_tool_choice`

### 5.6 Doubao / Volces

触发条件：

- `providerType=doubao|doubaoseed|doubao-seed|volces`。

请求侧：

- OpenAI Chat target：`metadata.user_id/request_id` 提升，缺 request_id 时生成；按 `reasoning_effort` 写 `thinking.type`。通用 Chat 清理之后顶层 `reasoning_effort` 不直传。
- OpenAI Responses target：删除 `metadata`。Codex 原生 Responses 历史走 `codex_responses` 兼容：孤儿 `function_call_output` / `custom_tool_call_output`（`call_id` 缺失，或自包含请求中找不到前序 call）降级为带标记的 user 消息，并延迟到打开的并行工具批次结束之后；Kimi 模型（以及所有 Doubao 模型）还会删除工具批次内的空 assistant 文本，并把中插 assistant 说明提到该批次首个调用之前。带 `previous_response_id` 的增量请求保留非空 call id，避免误伤服务端历史配对。

响应侧：

- 没有 Doubao 专用 response wrapper。

注意：

- 当前 profile 默认多为 Anthropic 或 Responses endpoint；Chat branch 只有实际 target 为 OpenAI Chat 时触发。
- 火山提供两个 profile：`doubao`（按量付费，Codex `openai_responses` 走 `/api/v3`）和 `doubao_coding_plan`（Coding Plan，Codex `openai_responses` 走 `/api/coding/v3`）。Coding Plan 必须使用 `/api/coding/v3` 和带点的模型名（如 `deepseek-v4.1-flash`、`ark-code-latest`）；`/api/v3` 不消耗套餐额度，且使用配套的版本化模型名（如 `deepseek-v4-1-flash-261017`）。两者的 API Key 与计费链路不通用，混用会得到 `InvalidParameter` 等上游错误。

测试：

- `provider_body_compat_doubao_chat_extracts_metadata_and_generates_request_id`
- `doubao_native_responses_body_repairs_kimi_tool_history`
- `doubao_kimi_history_drops_empty_assistant_between_call_and_output`
- `rewrite_orphan_tool_outputs_downgrades_unknown_call_ids_and_custom_outputs`
- `normalize_tool_output_grouping_defers_orphan_placeholder_between_parallel_outputs`

### 5.7 Bailian / DashScope / Qwen / Aliyun

触发条件：

- `providerType=bailian|dashscope|aliyun`。

请求侧，OpenAI Chat：

- 合并连续 assistant tool-call-only message。
- 有 side-effect 字段的 message 不合并，避免丢失 provider 附加语义。
- Codex -> Chat reasoning 矩阵可写 `enable_thinking`。

响应侧，OpenAI Chat SSE：

- 只在 target OpenAI Chat 且 provider kind Bailian 时启用 raw stream filter。
- 见到 `tool_calls` 后，后续文本 delta 先缓冲，在 finish 前作为独立 text delta 重发，避免 tool call 后文本顺序问题。
- 如果某个 tool call 已累计非空 arguments，上游再发 `{}` 参数片段时改为空字符串，避免重复空 args 污染已累计参数。

注意：

- 当前 profile 默认多为 Anthropic 或 Responses endpoint；Chat branch 只有实际 target 为 OpenAI Chat 时触发。
- SSE filter 必须保持在 runtime raw upstream SSE adapter，不能下沉到 transformer。

测试：

- `provider_body_compat_bailian_chat_merges_consecutive_tool_call_messages`
- `provider_body_compat_bailian_keeps_tool_call_messages_with_side_effect_fields`
- `bailian_stream_filter_buffers_text_after_tool_calls_until_finish`
- `bailian_stream_filter_drops_duplicate_empty_tool_arguments`

### 5.8 OpenRouter

触发条件：

- `providerType=openrouter|open-router`，通常 target OpenAI Chat。

请求侧：

- 顶层 `reasoning_effort` 移到 `reasoning.effort`。
- effort 映射：`max/xhigh/ultra/persistent -> xhigh`；`high/medium/low/minimal` 保留；`none/off/disabled -> none`。
- 默认 reasoning field policy 为 `reasoning`，除非 meta 显式覆盖。
- Codex -> Chat reasoning 矩阵使用 `reasoning.effort`。
- OpenRouter 在 `reasoningField=none` / disabled thinking 时仍会剥离 assistant reasoning 字段；“其它 none”仅对显式 disabled 成立，不是默认对所有非 OpenRouter 路径都 none。

响应侧：

- OpenAI Chat assistant 历史 reasoning 字段按 `reasoning` 策略输出/保留。

测试：

- `provider_body_compat_openrouter_moves_reasoning_effort_to_reasoning_object`
- `provider_body_compat_openai_chat_applies_reasoning_field_policy`
- `codex_chat_reasoning_config_maps_openrouter_effort_object`

### 5.9 SiliconFlow

触发条件：

- 当前没有 `ProviderBodyCompat::SiliconFlow`。
- 兼容由 `codexChatReasoning` explicit meta 或 `infer_codex_chat_reasoning_config()` 在明确 effective `providerType=siliconflow` 且 target OpenAI Chat 时触发。

请求侧：

- Codex -> Chat reasoning 写 `enable_thinking`。
- 不传 effort。
- output reasoning 期望为 `reasoning_content`。

响应侧：

- 由通用 OpenAI Chat transformer/parser 提取 `reasoning_content`。

注意：

- Gemini/Grok/Claude endpoint 不会从 profile 解析 Codex-only `codexChatReasoning` 字段；但如果最终 target 是 OpenAI Chat，且 effective `providerType` 明确为 `siliconflow`，runtime fallback inference 仍会触发 `enable_thinking` 兼容。区别是：显式 profile 配置只来自 Codex endpoint，fallback inference 来自明确 providerType/apiFormat，不来自模型名猜测。

测试：

- `codex_chat_reasoning_config_strips_effort_for_thinking_only_provider`
- `codex_chat_reasoning_custom_qwen_model_does_not_infer_provider_compat`
- `provider_compat_siliconflow_uses_enable_thinking_without_reasoning_effort`

### 5.10 StepFun

触发条件：

- 当前没有 `ProviderBodyCompat::StepFun`。
- 兼容由 `codexChatReasoning` 或明确 effective `providerType=stepfun` 的 inference 触发。

请求侧：

- `thinkingParam=none`。
- `effortParam=reasoning_effort`。
- `effortValueMode` 按模型分档：`step-3.5-flash-2603` 用 `low_high`（`minimal/low -> low`，其它 -> `high`）；`step-3.7-flash` 与 `step-5` 用 `passthrough`（low/medium/high 原样下发，套 `low_high` 会把 medium 塌成 high）；无后缀 `step-3.5-flash` 与其它 step 模型不下发 effort。
- `supportsEffort` 仅在模型含 `2603`、`step-3.7-flash` 或 `step-5` 时为真；`step-5` 支持 low/medium/high/xhigh/max 并走 `passthrough` 原样下发（cc-switch `57faa2102`）。模型名只在已识别 providerType 为 StepFun 后用于能力细分；自定义 provider 不会因为模型名包含 stepfun/2603 自动套规则（参考项目 `haystack.contains("step-3.5-flash-2603")` 的聚合渠道分支明确不吸收）。
- target `OpenAiResponses` 时，已识别 `providerType=stepfun` 同样受 `apply_responses_provider_reasoning_effort_compat` 约束：2603 走 `low_high` 映射（如 `max -> high`），`step-3.7-flash` / `step-5` 的 `reasoning.effort` 原样保留，无后缀 `step-3.5-flash` 删除 effort（`reasoning` 为空则一并删除）；`reasoning.effort="disabled"` 永不删除。

响应侧：

- 走通用 Chat。

测试：

- `codex_chat_reasoning_custom_provider_model_names_do_not_infer_provider_compat`
- `provider_compat_stepfun_uses_per_model_effort_tiers`
- `responses_recognized_vendor_effort_rules_apply_only_to_known_providers`（含 StepFun Responses 分支）
- `codex_chat_reasoning_explicit_meta_overrides_inference`

### 5.11 MiniMax

触发条件：

- 当前没有 `ProviderBodyCompat::MiniMax`。
- 兼容由 `codexChatReasoning` 或明确 effective `providerType=minimax` 的 inference 触发。

请求侧：

- Codex -> Chat reasoning 写 `reasoning_split`。
- output format 声明为 `reasoning_details`。

响应侧：

- OpenAI Chat transformer/parser 已能提取 `reasoning_details`。

注意：

- text-only 图片预测启发式名单包含 MiniMax 相关模型前缀，但只有 `allowTextOnlyModelHeuristic=true` 时启用。
- 如 MiniMax endpoint 未来需要额外 body 字段清理，应新增 runtime adapter 和测试，不能只改 profile compat 描述。

测试：

- `codex_chat_reasoning_custom_provider_model_names_do_not_infer_provider_compat`
- `provider_compat_minimax_uses_reasoning_split_and_reasoning_details_output`

### 5.12 MiMo

触发条件：

- `providerType=mimo|xiaomimimo|xiaomi-mimo`。

请求侧：

- OpenAI Chat target：assistant tool_call 缺 `reasoning_content` 时补 `"tool call"`。
- Anthropic target：规范化 assistant tool_use 历史 thinking。
- Codex -> Chat reasoning 矩阵可写 `thinking` + `reasoning_content`。

响应侧：

- 没有专用 response wrapper。

测试：

- `provider_body_compat_anthropic_reasoning_vendor_normalizes_tool_thinking_history`（正向规范化样例现使用 DeepSeek 与 MiMo，覆盖 `providerType` 为 `deepseek` / `mimo` 的 Anthropic tool thinking 历史）
- `provider_body_compat_moonshot_anthropic_preserves_tool_thinking_history`（Moonshot/Kimi 负向回归：Anthropic tool thinking 历史原样保留）
- `provider_compat_mimo_alias_backfills_missing_tool_reasoning_content`

### 5.13 LongCat

触发条件：

- body compat 的 canonical `providerType=longcat`；当前内置 profile 只生成该值。
- `providerType` 归一化会把 `long_cat` / `long-cat` 统一为 `longcat`；OpenAI Chat 的 LongCat content-array body compat 与 Anthropic platform/auth 都识别这些别名。

请求侧：

- OpenAI Chat target after generic：所有 message `content` 归一为 array。
- string -> text part。
- null/none -> empty text。
- object -> array[object]。
- 其它类型 -> text。
- Anthropic target 作为 `AnthropicPlatform::LongCat`，使用 Bearer auth，并按非 Direct/非 Bedrock 平台过滤 native web_search。

响应侧：

- 没有专用 response wrapper。

测试：

- `provider_body_compat_longcat_chat_forces_message_content_arrays`

### 5.14 ModelScope

触发条件：

- `providerType=modelscope|model-scope`。

请求侧：

- OpenAI Chat target：删除 `metadata`。
- OpenAI Responses target：删除 `metadata`。
- Codex -> Chat reasoning inferred 配置：平台明确为 ModelScope（providerType/apiFormat 含 `modelscope`）时，`supports_thinking=true`、`supports_effort=false`，`thinking_param="enable_thinking"`，不写顶层 `reasoning_effort`，output 期望 `reasoning_content`（与 SiliconFlow/Qwen 族同形）。即请求同时带 `reasoning_effort` 和 thinking 意图时，只写 `enable_thinking: true` 并剥掉 effort。回归：`provider_reasoning_config_matrix_covers_modelscope_opencode_mistral`。

响应侧：

- 没有专用 response wrapper。
- 每帧全零 `usage` 占位由 Chat stream 解析统一忽略，不视为最终用量；`choices:[]` 的零值 usage-only chunk 不能提前终结目标协议。

测试：

- `provider_compat_modelscope_removes_metadata_for_chat_and_responses`
- `provider_body_compat_detects_canonical_provider_type_aliases`
- `provider_reasoning_config_matrix_covers_modelscope_opencode_mistral`

### 5.15 Anthropic Direct / Bedrock / Vertex

触发条件：

- target protocol 必须是 `AnthropicMessages`。
- `providerType=bedrock|anthropic-bedrock|aws-bedrock` -> Bedrock。
- `providerType=vertex|anthropic-vertex|claude-vertex` -> Anthropic Vertex。
- `providerType=anthropic|claude|direct|claude-code` -> Direct Anthropic。
- `providerType=longcat|long-cat` -> LongCat platform。

请求侧，header/path/auth：

- Bedrock URL 使用 `/model/{model}/invoke` 或 `/model/{model}/invoke-with-response-stream`。
- Vertex URL 使用 base URL 中 project/location 前缀拼 `publishers/anthropic/models/{model}:rawPredict` 或 `:streamRawPredict`。
- Bedrock header/body version 为 `bedrock-2023-05-31`。
- Vertex header/body version 为 `vertex-2023-10-16`。
- Direct Anthropic 默认 `anthropic-version: 2023-06-01`。
- Bedrock/LongCat 使用 Bearer auth；Direct Anthropic 默认 `x-api-key`。

请求侧，body：

- Bedrock body 写 `anthropic_version=bedrock-2023-05-31`，移除 `model` 和 `stream`。
- Vertex body 写 `anthropic_version=vertex-2023-10-16`。
- Direct Anthropic body 含 native `web_search` tool 时注入 `anthropic-beta: web-search-2025-03-05` header。
- Bedrock native `web_search` 通过 body `anthropic_beta=["web-search-2025-03-05"]`。
- Vertex/LongCat/普通非 Direct、非 Bedrock 平台过滤 native web_search tool。

请求侧，thinking 形态按 Claude 代际分流（issue #437，实现位于 transformer `shared/thinking_config.rs`，不是 provider 兼容层）：

- **非 Claude 模型名一律保持旧写法**：DeepSeek / GLM / Kimi / MiMo 等中转的 `/anthropic` 兼容端点模仿的是旧版 Messages API，不能被当成新版 Claude。判断条件是 `is_claude_model_id(model)`（模型 id 含 `claude`），不含就属于这一类；同时无签名 reasoning 剥离与无签名工具历史关闭 thinking 的降级门控也仅对 Claude 模型生效，非 Claude `/anthropic` 端点保留无签名 thinking 块且在工具续轮继续开启 thinking。
- 目标模型匹配旧模型白名单（`LEGACY_THINKING_BUDGET_MODEL_MARKERS`，覆盖 4.5 及更早、以及 2.x/Instant）时，`reasoning_effort` 写 `thinking.type=enabled` + `budget_tokens`；`none` 写 `disabled`。
- 其余所有 Claude 模型（4.6 起，含未来新 id）写 `thinking.type=adaptive` + `display=summarized` + `output_config.effort`；`none` 改为只写 `output_config.effort=low` 并省略 `thinking`（`EffortOnly`），因为 5.5 / 5.6 代拒绝 `disabled`；`adjust_thinking_plan_for_unsigned_history` 绝不把 `EffortOnly` 改写成 `Disabled`。
- `opus-5-6` / `sonnet-5-6`（经 `canonical_model_id` 兼容点号、斜杠与 `[1m]` 形态）已加入不可关闭思考白名单 `anthropic_thinking_cannot_be_disabled`（与 `fable-5` / `mythos-5` / `opus-5-5` / `sonnet-5-5` 同列）与允许无签名工具历史白名单 `anthropic_accepts_unsigned_tool_history`（与 `opus-5-5` / `sonnet-5-5` / `fable-5-2` 同列；更早 Fable/Mythos 仍 fail closed），继续写 adaptive thinking 且不会因无签名工具历史被降级关闭（cc-switch `da8ed8d18`）。回归：`claude_5_6_models_keep_adaptive_thinking_and_accept_unsigned_tool_history`。
- `none` / `off` / `disabled` 在 `normalize_reasoning_effort` 中仍是同一语义的线上别名（Chat / Anthropic 来源自身的 `disabled` 仍表示关闭思考）。Responses 来源的 `reasoning.effort="disabled"` 是 Codex `persistent` 档位的线上写法（openai/codex#40799），Responses 入站 transformer（`openai/responses/request.rs::responses_request_to_llm`）会把它归一为 IR `persistent`；`persistent` 在 Anthropic 目标上按最强档处理：adaptive 模型写 `output_config.effort="max"`（4.6 系仍受代际上限约束写 `high`），legacy 与非 Claude `/anthropic` 模型走最大 budget（与 `max` 同档），不再当作关闭思考。Anthropic 入站 `output_config.effort="persistent"` 也映射为同一 IR 档；恒等 Anthropic 直通时，runtime outbound adapter 把字面 `output_config.effort="persistent"` 改写为模型最高可接受 effort（`strongest_anthropic_effort`：4.6 系 `high`，其它 `max`），不改 `thinking` 结构。
- **开启 thinking 时剥离采样参数**：Anthropic 出站只要最终 `thinking_plan` 启用思考（`Budget` 或 `Adaptive`），即剥离 `temperature` 与 `top_p`（Anthropic 端点会因两者并存报 400）；`Disabled`、`EffortOnly` 或未启用思考时照常透传。
- **消息规范化**：Anthropic 出站会合并相邻同 role 消息（`user` 保持 `tool_result` 在文本/图片前、`assistant` 保持 `thinking`/`redacted_thinking` 在前）并裁剪末尾 assistant 文本块的尾随空白。
- `xhigh` 在 4.6 上降级为 `high`（该代尚不支持），`minimal` 一律收敛为 `low`。
- 只影响跨协议转换（Codex/Grok/Gemini/Kimi -> Anthropic）；Claude Code 自身发起的同协议请求直通，不经过这段改写。

响应侧：

- 没有平台专用 response wrapper；走 Anthropic response/SSE conversion 和通用 failure classification。
- Claude / Claude Desktop 客户的成功 Anthropic Messages 响应在写回客户端前回写 `model`（cc-switch `50473613`，issue #10108）：不比较网关转发的上游模型，只要客户端可见 JSON/SSE 的顶层 `model` 与 `message.model` 与请求模型不同就改成请求模型；上游请求、usage 与定价仍用真实模型。非流改写后更新 `response_body_bytes` 并由 writer 重算 `Content-Length`，删除 `ETag` / `Content-MD5`；SSE 保留 framing，压缩流跳过。实现：`runtime/compat/anthropic_response_model.rs`。

测试：

- `anthropic_bedrock_provider_uses_model_invoke_path_and_version_header`
- `anthropic_bedrock_body_clears_model_and_stream`
- `anthropic_direct_web_search_adds_beta_header`
- `anthropic_vertex_filters_native_web_search_tool`
- `anthropic_vertex_provider_uses_raw_predict_path_and_version_header`
- `openai_reasoning_effort_maps_to_adaptive_thinking_on_claude_4_6_and_later`（transformer kernel；覆盖 issue #437 的 adaptive 写法与 4.6 的 `xhigh` 降级）
- `openai_reasoning_effort_maps_to_anthropic_budget_tokens_on_legacy_models`（4.5 及更早仍走旧式 budget）
- `claude_5_6_models_keep_adaptive_thinking_and_accept_unsigned_tool_history`
- `disabling_thinking_on_claude_5_omits_the_field_instead_of_sending_disabled`
- `disabled_reasoning_effort_plans_like_none_on_legacy_and_adaptive_models`（仅覆盖 Chat/Anthropic 来源的 `disabled` 语义；Responses 来源的 `disabled` 在入站归一为 `persistent`，见上）
- `persistent_reasoning_effort_maps_like_max_on_both_generations`

### 5.16 Gemini Direct / Vertex

触发条件：

- Gemini Native target 由 provider target protocol 决定。
- Gemini Vertex body compat 来自 `providerType=vertex|googlevertex|google-vertex|geminivertex|gemini-vertex`，并且 `target_protocol` 必须是 `GeminiNative`；相同 `vertex` 字符串在 `AnthropicMessages` target 下归类为 Anthropic Vertex，`google-vertex` 在 Chat/Anthropic target 下不归类为 Gemini Vertex。

请求侧：

- target Gemini + streaming 自动补 `alt=sse`。
- Gemini API version 从 provider base URL 推断，支持 `v1` / `v1beta` / `v1alpha`；Gemini 原生 URL 归一化与 base URL full endpoint 剥离见 §7。
- Gemini source 转非 Gemini target 时过滤 `alt=sse` 和 `key=` query。
- Gemini Vertex target 删除 `contents[].parts[].functionCall.id` 和 `functionResponse.id`；删除前依据同轮原生调用 ID 排列 functionResponse，匿名结果再匹配尚未被显式 ID 占用的同名调用位置，不能把已移除合成 ID 的结果统一排到末尾。Gemini 2.x 后随 marker/inline media 与 Gemini 3.x nested media 必须随各自结果一起移动。同名工具逆序完成时，直接删 ID 会交换结果归属。该规则仅由 `GeminiVertex` provider compat 触发，普通 Gemini 保留原生 ID 与结果提交顺序。
- `thinkingConfig` 能力矩阵（`transformer/gemini/convert.rs::gemini_thinking_control()`，按模型名数字 major 版本判定，不再依赖字符串前缀猜测）：
  - 模型 tail 归一化为 lowercase 最后一个 `/` 片段并剥 `gemini-`；非聊天模型（`-` 分段含 `image`、`tts`、`live`、`audio`、`transcribe`、`translate`、`embedding`、`imagen`）以及本身带 thinking level 后缀的 relay alias（`-minimal`、`-low`、`-medium`、`-high`、`-xhigh`、`-max`、`-none`、`-off`、`-nothinking`、`-no-thinking`）不写 `thinkingConfig`。
  - major >= 3（Gemini 3.x 及未来数字 major，例如 `gemini-3.8-flash`、`gemini-4-argon`、`gemini-4-neon`、`gemini-10`）写 `thinkingLevel`：`minimal` 仅对 `flash-lite*` 或 (3,0)/(3,6) 的 `flash*` 允许；`medium` 对 3.0 `pro*` 不允许（此时降为 `high`）；其它 3.x 均允许 `minimal`/`medium`；`xhigh` 仅对 major >= 4 且 family 以 `neon`/`hydrogen` 开头的模型可用（例如 `gemini-4-neon`、`gemini-4.1-neon`、`gemini-4-hydrogen`），其它模型降为 `high`。effort / budget 到 level 的映射：`none`/`off`/`disabled`/`minimal`/`min` → 允许则 `minimal` 否则 `low`；`low` → `low`；`medium` → 允许则 `medium` 否则 `high`；`xhigh`/`extra_high` → 允许则 `xhigh` 否则 `high`；`high`/`max`/`ultra`/`persistent` → `high`；无显式 effort 时按 budget：`<=0` → `minimal`/`low`，`<=4096` → `low`，`<=10240` → `medium`/`high`，`>10240` → `high`。Gemini 入站 `thinkingLevel="persistent"` 映射为 IR `persistent`；`persistent` 经 `reasoning_effort_to_budget_tokens` 取最大 budget（2.5 受 24576 上限与 `off` 约束，3.x 输出 `thinkingLevel="high"` 且 `includeThoughts=true`）。恒等 Gemini 直通时，runtime outbound adapter 把 camelCase `generationConfig.thinkingConfig.thinkingLevel` 或 snake_case `generation_config.thinking_config.thinking_level` 的字面 `persistent` 改写为 `high`。
  - Gemini 2.5：`pro*` 使用 budget 模式（关闭时 `off=128`），`flash*` 使用 budget 模式（关闭时 `off=0`）；其它版本或 family（如 `gemini-2.0-*`、`gemma-*`）不写 `thinkingConfig`。
  - `is_gemini_3_or_newer_model` 与 Gemini 3+ Chat 签名回退使用同一数字 major >= 3 判定。回归：`kernel_tests.rs::gemini_thinking_config_capability_matrix_and_newer_versions`、`kernel_tests.rs::gemini_4_neon_and_hydrogen_accept_xhigh_while_other_models_downgrade`。
- Anthropic `document` 内容块转 Gemini Native（`transformer/anthropic/inbound.rs::anthropic_document_to_llm_part()` + `transformer/gemini/convert.rs::gemini_document_media_part()`）：`source.type=="text"` 保持文本文档转 text；`source.type=="base64"` 生成 data URL `data:{media_type|application/pdf};base64,{data}`，Gemini 出站转 `inlineData {mimeType,data}`；`source.type=="url"` 保留 URL 与可选 `media_type`，Gemini 出站转 `fileData {mimeType,fileUri}`（`mimeType` 可为空字符串）；`cache_control` 保留；document media 在 media plan 之前从 user content / tool result 中抽出并按顺序附加到输出 parts。有损检测 `shared/lossy.rs::is_anthropic_content_block_lossy_for_target()` 递归检查 `tool_result.content` 数组内嵌 part，只对目标 `GeminiNative` 把 base64/url document 视为无损；目标 Chat / Responses 仍按嵌套路径 `/messages/{i}/content/{j}/content/{k}` 标记为有损（text document 三目标均不报有损）。非 Gemini 出站的安全兜底：Chat `llm_message_to_chat()` 与 Responses `append_llm_message_as_responses_input()` 的 tool 输出先剥离 IR `document` part——剩余全为 text 时合并为纯文本、空则 `""`、其它情况仅序列化安全剩余 part，避免内部 `DocumentUrl` JSON/base64 倾倒入 tool output；不含 document part 时行为逐字节不变。回归：`kernel_tests.rs::anthropic_base64_and_url_documents_convert_to_gemini_media_parts`、`kernel_tests.rs::anthropic_tool_result_documents_stay_out_of_chat_and_responses_tool_output`、`shared/lossy.rs::allows_anthropic_base64_and_url_documents_for_gemini_native_only`、`shared/lossy.rs::detects_nested_tool_result_documents_for_non_gemini_targets`。
- Gemini 工具参数整流（request-scoped hints，仅 `route.source == AnthropicMessages && route.target == GeminiNative`）：`transformer/kernel.rs::convert_request_value_with_context()` 从原始 Anthropic `tools[]` 的 `name` 与 `input_schema.properties` 键 / `required` 抽取 `GeminiToolSchemaHint { expected_keys, required_keys }`，存入 `ConversionContext.gemini_tool_schema_hints`；响应路径在非流 `gemini_response_to_llm_with_hints()` 与流式 `SourceStreamState.gemini_tool_schema_hints` 复用同一 `rectify_gemini_tool_call_args()`。规则（hint 缺失、args 非 object/空、expected_keys 空均不处理）：
  1. 期望参数含 `skill` 且 args 缺 `skill` 时，把 `name` 重命名为 `skill`；
  2. 期望参数不含 `parameters` 时，从 `parameters` object 中取出缺失的期望键（单元素数组解包为标量）写入 args 顶层，取出任意键后删除 `parameters`；
  3. 仅当所有 `required_keys` 已存在时，若 args 只剩一个非期望键，把它重命名为首个缺失 required key（当 `expected_keys.len()==1 && args.len()==1` 时重命名为唯一 expected key）；
  4. 其它情况保持原参数不变。没有 hints（或非 Anthropic→Gemini 上下文）时 Gemini args 字节保持不变。
  回归：`kernel_tests.rs::gemini_tool_call_args_are_rectified_in_non_stream_response`、`gemini_tool_call_args_are_rectified_in_stream_response`。

响应侧：

- target Gemini 的原始 SSE 可被 `GeminiShadowStore` 旁路记录，用于后续 reliable session 的 thoughtSignature shadow 回放（会话键与签名缓存边界见 `docs/gateway-protocol-conversion.md` §13.2）。`DEFAULT_GEMINI_THOUGHT_SIGNATURE` 与 `GEMINI_SKIP_THOUGHT_SIGNATURE` 占位签名视为缺失：录制不缓存占位，补签只替换缺失/占位且不覆盖已有真实签名，文本/functionCall 合并复制签名也过滤占位；回归 `backfill_replaces_placeholder_thought_signature_with_recorded_real_signature`、`backfill_never_overwrites_an_existing_real_signature`、`placeholder_thought_signature_is_not_cached_from_json_or_sse`、`sse_stream_preserves_repeated_prefix_text_tokens`。
- Gemini response/SSE 的协议结构转换由 transformer 处理。工具快照只在非空原生 ID 相同时合并；无 ID 的独立调用逐次保留，不能按函数名 deduplicate。正常 SSE 暂存工具快照、持续输出文本/reasoning，在终态输出完整工具参数；非流客户端的 forced SSE 由 runtime 聚合，复用同一纯协议 helper。回归：`gemini_sse_aggregate_*`、`outbound_adapter_*vertex*` 及 `tauri/tests/coding/proxy_gateway/`。
- Gemini SSE 日志与尾包：`SseUsageCollector` 跟踪仅 thought parts 状态、SSE error code 与超限事件丢弃；流结束 `drain_terminal` 读取无末尾空行的最后 event（尾部 usageMetadata/error/finishReason 不丢），`FINISH_REASON_UNSPECIFIED` 视为未给出 finishReason。HTTP 200 后 SSE error envelope 以合法错误 code 记失败（无合法 code 记 502）并保留错误信息；上游自然 EOF 仅发 thought 且无 finishReason 时记 502 `HTTP 200 / SSE ended without finishReason`；Gemini CLI 已记录 billable usage 的两类行保持 200/Completed 以免 session import 重复计数，Agy/其它 Gemini 客户端仍失败；客户端字节保持不变（cc-switch `6da6f679f`/`7d5eaa6df`）。回归：`usage_parser.rs::sse_usage_collector_tracks_gemini_thought_only_and_error_envelopes` / `sse_usage_collector_drains_unterminated_gemini_terminal_for_existing_callers`，`runtime/http_io.rs::gemini_sse_error_after_http_200_is_logged_as_failed_with_error_info` / `gemini_unterminated_last_sse_event_is_read_for_usage_error_and_finish` / `gemini_thought_only_early_close_logs_502_with_unchanged_client_bytes` / `gemini_other_streams_without_finish_reason_are_not_thought_only_failures` / `gemini_thought_only_client_disconnect_is_not_marked_502`。
- Gemini forced SSE 文本按累计快照差分：`GeminiSseAggregate` 按 `thought` 标记分别累计可见文本与 reasoning 文本；每个 text part 的 `text` 视为当前累计快照，若新快照严格更长且以已累计文本为前缀，只输出新增后缀 delta，否则原样输出整段快照并重置累计值（`gemini_cumulative_text_delta()`）；同 `thought` 类型的连续文本合并到 `parts` 中最后一个同类型 text part 并更新其 `thoughtSignature`，切换 signal 时新建 part。`functionCall` 按原生 ID 合并且 args 对象做键合并（无 ID 的独立调用逐次保留）。保留 fail-closed（无 terminal finishReason 且无 blocked promptFeedback 视为连接失败）。回归：`gemini_sse_aggregate_cumulative_text_appends_only_new_suffix`。

测试：

- `outbound_adapter_strips_gemini_function_ids_for_vertex`
- `gemini_vertex_provider_kind_requires_gemini_native_target`
- `conversion_route_rewrites_claude_to_gemini_native_generate_content_path`
- `conversion_route_rewrites_claude_to_gemini_native_streaming_path_and_query`
- `gemini_thinking_config_capability_matrix_and_newer_versions`
- `anthropic_base64_and_url_documents_convert_to_gemini_media_parts`
- `anthropic_tool_result_documents_stay_out_of_chat_and_responses_tool_output`
- `allows_anthropic_base64_and_url_documents_for_gemini_native_only`
- `detects_nested_tool_result_documents_for_non_gemini_targets`
- `gemini_tool_call_args_are_rectified_in_non_stream_response`
- `gemini_tool_call_args_are_rectified_in_stream_response`
- `gemini_sse_aggregate_cumulative_text_appends_only_new_suffix`

### 5.17 GitHub Copilot

触发条件：

- `providerType=copilot|github-copilot|githubcopilot`。

请求侧，target protocol：

- 模型名先剥 `[1M]`/`[1m]`、trim、取最后一个 `/` 后的片段、trim 并转小写；以 `mai-` 或 `grok-` 开头 -> OpenAI Responses；否则以 `gpt-` 开头、取连续 ASCII 数字 major 且 `major >= 5`、不是 `gpt-5-mini` -> OpenAI Responses；其余（包括 `gpt-5-mini` 与非 GPT 模型）-> OpenAI Chat。回归 `copilot_responses_model_rules_include_mai_grok_and_provider_prefixes`、`copilot_model_uses_responses_api_matches_axonhub_rule`。
- warmup 降级到 `DEFAULT_COPILOT_WARMUP_MODEL`（`gpt-5-mini`）必须严格匹配单 token 探针形状（`should_downgrade_copilot_warmup_request`）：provider 是 Copilot；请求头含 `anthropic-beta`；body 可解析；`max_tokens == 1`；不是 compact 请求；body 推导的 initiator 为 `user`；`tools` 缺失或为空；`messages` 恰好 1 条且其 `content` 必须是字符串 `"."`。Claude Code 带临时缓存的 `/model` 校验探针 `[{"type":"text","text":"Hi","cache_control":{"type":"ephemeral"}}]` 不再降级，按其真实模型转发（cc-switch `d4e8b7cf6` / #10726）。其它任何形态都不降级。回归 `copilot_warmup_requires_exact_single_token_probe_shape`。

请求侧，token/header：

- API key field 是 GitHub-token-like，或 token 前缀为 `ghp_`、`github_pat_`、`gho_`、`ghu_`、`ghs_`、`ghr_` 时，先 exchange 到 Copilot bearer token。
- raw Copilot token 直接 Bearer。
- exchange endpoint 是 `https://api.github.com/copilot_internal/v2/token`。
- 结果按 token hash 缓存到过期前 5 分钟。
- 注入/覆盖 fingerprint headers：
  - `Editor-Version`
  - `Editor-Plugin-Version`
  - `User-Agent`
  - `Copilot-Integration-Id`
  - `Openai-Intent`
  - `X-Github-Api-Version`
  - `X-Vscode-User-Agent-Library-Version`
- body 有图片时写 `Copilot-Vision-Request: true`。
- 按 body/header 计算 `X-Initiator`：body 含 `input`（数组，或单个 object 按单条 item 处理）时严格从 Responses `input` 反向扫描判定，不套用 Claude compact/subagent 启发式（`copilot_initiator_from_responses_input()`）：从末尾向前，item `type` 为 `function_call_output` / `custom_tool_call_output` / `tool_search_output` / `tool_result` 或以 `_call_output` 结尾 -> `"agent"`；`role=="user"` -> `"user"`；`role` 为 `assistant`/`system`/`developer` 跳过继续向前；`type` 为 `reasoning`/`function_call`/`custom_tool_call`/`tool_search_call` 跳过；未知且无 role -> `"user"`；全无命中默认 `"user"`。body 无 `input` 时，先走 compact/subagent 启发式，再按 Chat `messages` 反向扫描：末尾 tool -> `"agent"`，user 且 content 含 `[Tool result for ` 标记 -> `"agent"`，其它 user -> `"user"`，其它角色 -> `"agent"`，无消息 -> `"user"`。回归 `copilot_responses_initiator_reverse_scans_input_without_claude_heuristics`。
- subagent 写 `X-Interaction-Type: conversation-subagent`。
- 基于 session/body 生成确定性 interaction/request/task ids。

请求侧，body：

- Claude 4.x Copilot model id 归一化，覆盖 date/dash/dot 和 `[1M]` 形态。
- Chat target 删除 assistant content 中 `thinking` / `redacted_thinking`，并删除顶层 `stop`（cc-switch `56df6513`）。
- Chat 响应与 SSE/聚合识别 Copilot `reasoning_text` 字段（并豁免首包空响应误判）。
- Chat orphan tool message 降级成 user 文本 `[Tool result for ...]`。
- Responses orphan `function_call_output` 降级成 user message。
- Responses `function_call` item `id=call_id`；缺 name 时 name=`function`。
- Anthropic Messages body 进入 Copilot adapter 前/时执行 `merge_copilot_tool_results_in_value()`（Anthropic source 转换后的 `messages`）：阶段一在每个 user 消息中，若 content 数组同时含 `tool_result` 与 `text` block，则把 text block 吸收进 tool_result——两者数量相等时按出现顺序 zip 追加到对应 tool_result，否则全部追加到最后一个 tool_result；追加时空白 text 忽略，tool_result 原 content 为字符串则 `+\n+text`，为数组则 push `{type:"text",text}`，其它类型改为字符串；阶段二把连续且只含 `tool_result` block 的 user 消息合并为一条 user 消息。回归 `copilot_merge_tool_results_absorbs_text_and_merges_consecutive_tool_turns`、`copilot_anthropic_upstream_body_merges_tool_results_through_adapter`。
- Copilot 动态路由到 Responses 的 `grok-*` 模型使用 xAI native Responses 的 namespace flatten + sanitize + restore（见 §5.2），回归 `copilot_grok_native_responses_uses_xai_sanitize_and_restore_map`。

响应侧：

- 没有专用 response wrapper；动态 route 后按 target protocol 的通用 response conversion。
- target `OpenAiResponses` 的 2xx SSE 挂载 `runtime/compat/copilot_responses.rs::wrap_copilot_responses_stable_item_id_sse_stream`（顺序与细节见 §3.2 第 1 步）：按 `output_index` 稳定 item id，避免同一输出项在 `output_item.added` / `delta` 事件 / `output_item.done` / `response.output[]` 中使用不同 id。

注意：

- 不包含 GitHub device-code 登录 UI、账号存储或 live model list fallback。
- Copilot profile 必须保存 origin base URL，不能 fixed full URL 到 `/chat/completions`，否则会绕过动态 `/responses` path。

测试：

- `copilot_model_uses_responses_api_matches_axonhub_rule`
- `copilot_responses_model_rules_include_mai_grok_and_provider_prefixes`
- `copilot_effective_provider_switches_chat_and_responses_by_model`
- `copilot_warmup_downgrades_model_before_route_selection`
- `copilot_warmup_does_not_downgrade_tool_or_agent_requests`
- `copilot_warmup_requires_exact_single_token_probe_shape`
- `copilot_token_exchange_detection_is_explicit_or_github_token_shaped`
- `copilot_token_exchange_sends_github_token_and_caches_response`
- `copilot_openai_chat_body_normalizes_model_and_sanitizes_orphan_tool_message`
- `copilot_responses_body_normalizes_function_item_ids_and_orphan_outputs`
- `copilot_headers_override_forwarded_fingerprint_and_infer_agent_turn`
- `copilot_headers_detect_compact_subagent_and_vision`
- `copilot_merge_tool_results_absorbs_text_and_merges_consecutive_tool_turns`
- `copilot_anthropic_upstream_body_merges_tool_results_through_adapter`
- `copilot_responses_initiator_reverse_scans_input_without_claude_heuristics`
- `copilot_grok_native_responses_uses_xai_sanitize_and_restore_map`
- `runtime/compat/copilot_responses.rs::stabilizes_item_ids_across_lifecycle_events`、`resets_on_response_created_and_preserves_invalid_json`

### 5.18 Ollama

触发条件：

- `providerType=ollama|ollama-chat|ollamachat` 且 target OpenAI Chat。
- 或 `data.meta.apiFormat=ollama/chat` 且 target OpenAI Chat。

请求侧：

- Gateway target protocol 仍视作 OpenAI Chat，不新增第五种 transformer 协议。
- 上游 URL 使用 `/api/chat`，并剥离 base URL 尾部 `/v1`。
- 最后一步把 OpenAI Chat body 投影为 Ollama wire format：
  - `model`
  - `messages[].role/content`
  - `tools` 及 assistant 历史 `tool_calls`；合法 function arguments JSON 字符串解码为对象，不用空对象静默覆盖无法解析的原参数
  - 已有消息 `name/tool_name` 保留为 Ollama `tool_name`
  - `image_url` data URL 去前缀放 `images[]`
  - 普通 URL 原样放 `images[]`
  - reasoning field -> `thinking`
  - `temperature/top_p/top_k/seed/frequency_penalty/presence_penalty/max_tokens/max_completion_tokens` -> `options`（AxonHub `c5795678`）
  - `max_*` -> `options.num_predict`
  - `stop` -> `options.stop` array
  - `response_format=json_object` -> `"json"`
  - `response_format=json_schema` -> schema object；若 `schema` 缺失或为 `null` 则回退 `"json"`（AxonHub `b182e60e`）
  - `stream` 缺省 false；请求 `stream:true` 时附加 `Accept: application/x-ndjson`（AxonHub `9aca39c0`）

响应侧：

- 非流 Ollama JSON 先转 OpenAI Chat response。
- Ollama NDJSON / x-json-stream 先转 OpenAI Chat SSE，再进入 protocol SSE conversion。
- usage、done_reason、tool_calls、thinking 都在 Ollama adapter 中归一到 Chat 形态。工具参数对象序列化为 Chat JSON 字符串；缺少调用 ID 时生成当前响应内稳定的 `call_ollama_<index>`，流式多个调用依次分配 index。工具轮正常结束写 `finish_reason:tool_calls`，达到长度上限仍优先保留 `length`。
- 最终用量使用 Chat `choices:[]` usage-only 事件；转换到 Gemini 时必须等 usage 或正常 EOF 后再发唯一 finish，不能把真实 token 用量丢掉。仅真实 `done` 才发送正常终态；非空 error 或缺 done 的 EOF 进入流错误，不自动补成功 `[DONE]`。

测试：

- `ollama_chat_url_uses_api_chat_and_strips_v1_base_suffix`
- `ollama_body_compat_converts_openai_chat_request_shape`
- `ollama_json_response_converts_to_openai_chat_response`
- `ollama_ndjson_stream_converts_to_openai_chat_sse`
- `runtime/websocket/privacy_matrix_tests.rs::privacy_all_cli_entries_restore_ollama_json_and_ndjson`：七入口、JSON/NDJSON、开关两态，校验出站工具定义/历史、客户端文本/工具参数与精确 token 用量
- `privacy_ollama_stream_failures_do_not_deliver_a_success_terminal`：显式 error 与截断 EOF
- `transformer/kernel_tests.rs::chat_stream_to_gemini_waits_for_usage_only_chunk_before_finish`：晚到用量与唯一终态

### 5.19 Custom / legacy provider

触发条件：

- 没有 `gatewayProfile`，或 profile 解析失败/不匹配，runtime 使用 legacy meta。
- 如果 legacy meta 也没有 `providerType`，fallback 到 provider record `category`。

请求侧：

- 仍执行通用 source/target protocol 转换、header/auth、URL/path、Chat 通用清理、tool controls 清理、prompt cache 默认策略、lossy 策略、predictive media policy 等。
- 不会仅凭模型名或 Base URL 猜 DeepSeek/Qwen/GLM/MiniMax/MiMo/StepFun 等供应商方言。

响应侧：

- 走通用 response conversion、streaming 判断、failure/empty response classification。

注意：

- 如果用户希望 custom provider 获得内置供应商方言，应通过内置 profile endpoint 或显式 legacy meta 选择该兼容行为，而不是依赖模型名。

测试：

- `codex_chat_reasoning_custom_deepseek_model_does_not_infer_provider_compat`
- `codex_chat_reasoning_custom_qwen_model_does_not_infer_provider_compat`
- `codex_chat_reasoning_custom_provider_model_names_do_not_infer_provider_compat`

### 5.20 OpenCode Zen / OpenCode Go / Mistral 等推理方言

这些渠道没有独立的 `ProviderBodyCompat` 分支，兼容由明确 effective `providerType`/`apiFormat` 的 Codex→Chat reasoning inference 与 reasoning field policy 触发（不按模型名或 URL 猜测）：

- OpenCode（providerType/apiFormat 含 `opencode`，含 `opencode-go` / `opencode-zen`）：target Chat 时 `supports_thinking=true`、`supports_effort=true`、`thinking_param="none"`（不写开关字段）、`effort_param="reasoning_effort"`（顶层）、`effort_value_mode="zen"`、`output_format="reasoning_content"`。`zen` 模式当前没有专属裁剪表，走默认透传映射：`reasoning_effort` 按调用方传入值下发（例如 `high` 保持 `high`）。**已知边界**：按模型 `reasoningLevels` 裁剪尚未落地（审计 FIX-32 已注明），不能在本文声称已支持。
- OpenCode Muse 的 native Responses namespace flatten/restore 见 §5.2。
- Mistral（providerType/apiFormat 含 `mistral`）：target Chat 时 Codex→Chat reasoning inference 返回 `supports_thinking=false`、`supports_effort=false`、`thinking_param="none"`、`effort_param="none"`、`effort_value_mode=None`、`output_format="auto"`，不写 `reasoning_effort` / `thinking` / `enable_thinking`，并清理 assistant 历史的 `reasoning_content` / `reasoning`；`ReasoningFieldPolicy::from_provider_meta()` 对归一化 `providerType`（lowercase、去 `_`/`-`）为 `mistral` 时默认返回 `ReasoningFieldPolicy::None`，除非 meta 显式配置 `reasoningField` 覆盖（显式值始终优先）。
- ModelScope 推理配置见 §5.14。
- 回归：`provider_reasoning_config_matrix_covers_modelscope_opencode_mistral`（同时断言 Mistral 的 `ReasoningFieldPolicy::None` 与历史 reasoning 字段剥离）、`provider_body_compat_openai_chat_applies_reasoning_field_policy`。

## 6. Codex Chat reasoning 矩阵

该矩阵只对 target OpenAI Chat 生效，入口是 `runtime/upstream.rs::apply_codex_chat_reasoning_config()` 和 `infer_codex_chat_reasoning_config()`。

优先级：

1. explicit `meta.codexChatReasoning/codex_chat_reasoning`。
2. 缺 explicit 时，根据明确 effective `providerType/apiFormat` fallback。
3. 自定义 provider 不能因为 body `model` 字符串像某供应商而触发 fallback。
4. 模型名只允许在已识别 provider 内做能力细分，例如 StepFun 的 `2603`（low_high 收敛）与 `step-3.7-flash` / `step-5`（passthrough）。

当前支持：

| 模式 | 出站字段 |
|---|---|
| `thinkingParam=thinking` | `thinking:{type:enabled|disabled}` |
| `enable_thinking` | `enable_thinking: true/false` |
| `reasoning_split` | `reasoning_split: true/false` |
| `none` | 不写 thinking 参数 |
| `effortParam=reasoning_effort` | 写顶层 `reasoning_effort` |
| `effortParam=reasoning.effort` | 写 `reasoning.effort` |

disabled 行为：

- disabled 时删除顶层 `reasoning_effort`。
- 如果 effortParam 是 `reasoning.effort`，写 `reasoning:{effort:none}`。
- `supportsEffort=false` 时删除 `reasoning_effort`。
- Codex 客户端的 `persistent` 档位在发出请求前已映射为线上值 `reasoning.effort="disabled"`（openai/codex#40799）。网关的语义与 wire 规则：
  - **原生 Responses 直通**：wire 上的 `reasoning.effort="disabled"` 原样保留（上游持续工作行为由 Codex 处理）；仅展示层（observability / live hints）把它记为 `persistent`。
  - **Responses 来源转换到 Chat / Anthropic / Gemini**：入站 transformer 把 `disabled` 归一为 IR `persistent`，按各目标最强档输出（Chat→`persistent` 语义标记，由 runtime outbound adapter 解析为 `max`，再经模型 clamp：GPT 家族按 `gpt-*` ladder 得 `max`/`xhigh`/`high`，非 GPT 模型透传 `max`；Anthropic adaptive `max`/4.6 `high`/legacy 最大 budget；Gemini 3.x `high`/2.5 最大 budget），不再当作关闭思考。
  - **任意客户端字面 `persistent`**：Responses 目标出站归一为 `reasoning.effort="disabled"`（包括既有 `input[]` `configuration_update` 项内的 `reasoning.effort`；网关不新建/合成 `configuration_update`）；Chat / Anthropic / Gemini 目标按目标最强档发送（Anthropic 恒等直通改写 `output_config.effort` 为模型最高可接受 effort，Gemini 恒等直通改写 `thinkingLevel` 为 `high`）。
  - **Chat / Anthropic / Gemini 来源自身的 `disabled`**：语义不变（Chat `disabled` 视为关闭思考/无 effort；Anthropic `thinking.type="disabled"` 仍关闭 thinking；Gemini `thinkingBudget=0` 仍 `none`）。网关不得把 `none`/`off` 等其它档位改写成 `disabled`；仅 `persistent`（或展示层的 Responses `disabled`）归一为 Responses 的 `disabled`。
  - 放置顺序：Responses 的 `persistent → disabled` 发生在 `normalize_outbound_reasoning_effort_for_model` 之前，模型 clamp 看到的是 `disabled`。

effort 映射：

- `deepseek`：`minimal/low -> low`、`medium/high/xhigh -> high`、`max/ultra/persistent -> max`（`map_deepseek_reasoning_effort` 同）。
- `low_high`：`minimal/low -> low`，其它（含 `persistent`）-> `high`。
- `openrouter`：`max/xhigh/ultra/persistent -> xhigh`，`high/medium/low/minimal` 保留，其它 none（`map_openrouter_reasoning_effort` 同）。
- `zen`：OpenCode/OpenCode Zen 当前无专属裁剪表，走默认透传映射（传入值原样下发；`persistent` 按 passthrough 映射为 `max`）；按模型 `reasoningLevels` 裁剪尚未实现（FIX-32）。
- `passthrough`：支持 `minimal/low/medium/high/xhigh/max`，`ultra` 原样透传，`persistent -> max`（不把 `persistent` 原样透传给 Chat）。
- 通用自定义 Chat provider（无 provider meta / 无 `codexChatReasoning`）：字面 `persistent`（顶层 `reasoning_effort` 或 `reasoning.effort`）不会被通用 Chat 清理删除，最终经模型 clamp 输出：`gpt-*` 家族按 ladder 得 `max`（GPT-5.6+ 裸名及 `sol`/`terra`/`luna`/`astra`，如 `gpt-6.3-astra`）/`xhigh`/`high`，**非 GPT 模型（如 DeepSeek/Kimi/Qwen/Step-5）透传 `max`**；其它 effort 仍需显式 `preserveReasoningEffort=true` 才保留。
- xAI Chat 的 `grok-4.5+`（`grok-4.<minor >= 5>`）与 `grok-build-*` 由 `should_preserve_chat_reasoning_effort` 单独放行顶层 `reasoning_effort`（不依赖 `codexChatReasoning`），显式 `preserveReasoningEffort=false` 仍优先；处理顺序为 `strip_xai_unsupported_openai_chat_fields` 保留该字段、通用清理保留、最终模型 clamp 对非 GPT 模型透传 `max`（见 §5.2）。

inferred provider：

- OpenRouter -> `reasoning.effort`，openrouter mode。
- SiliconFlow -> `enable_thinking`，不支持 effort，output `reasoning_content`。
- DeepSeek -> `thinking`，支持 effort，deepseek mode。
- StepFun -> 只有 provider 已识别后按模型分档：模型含 `2603` 用 low_high 收敛，`step-3.7-flash` 与 `step-5` 用 passthrough，其余不发 effort（`step-5` cc-switch `57faa2102`）。
- Kimi/Moonshot -> `thinking`，不支持 effort，output `reasoning_content`。
- GLM/Z.ai/Zhipu -> `thinking`，不支持 effort。
- Qwen/DashScope/Bailian -> `enable_thinking`。
- ModelScope -> `enable_thinking`，不支持 effort，output `reasoning_content`。
- OpenCode / OpenCode Go / OpenCode Zen -> `thinking_param=none`，顶层 `reasoning_effort`，`effort_value_mode=zen`（当前透传），output `reasoning_content`。
- Mistral -> 不支持 thinking/effort，`thinking_param=none`、`effort_param=none`，output `auto`，并清理历史 reasoning 字段。
- MiniMax -> `reasoning_split`，output `reasoning_details`。
- MiMo -> `thinking`。

模型级 effort 裁剪与已知非推理模型过滤（`normalize_outbound_reasoning_effort_for_model`，在 outbound adapter 中对 target `OpenAiChat` 与 `OpenAiResponses` 都执行，晚于 reasoning field policy / DeepSeek final gate）：

- 归一化模型名 `bare_model = model_tail_lowercase(model)`：剥 `[1M]`/`[1m]`、trim、取最后一个 `/` 之后的片段、trim、转小写；空值直接返回。
- 已知非推理模型（`is_known_non_reasoning_effort_model`）：`chatgpt-4*`、`llama*`，以及 `gpt-<数字>` 且 major < 5（例如 `gpt-4o`、`gpt-3.5-turbo`）；`gpt-oss-*` 有意不匹配。命中时删除顶层 `reasoning_effort`，删除 `reasoning.effort`，若 `reasoning` 对象因此为空则删除 `reasoning`，但保留 `reasoning` 中其它键（如 `summary`）。
- 其它模型对 `reasoning_effort` 与 `reasoning.effort` 分别执行同一裁剪：trim+lowercase；`none`/`off`/`disabled` 原样保留；未知档位值原样保留；有效档位 `minimal`/`low`/`medium`/`high`/`xhigh`/`max`/`ultra`/`persistent`：
  - `gpt-5-pro` 或以 `gpt-5-pro-` 开头：任意有效档位（含 `persistent`）一律收敛为 `high`；
  - `ultra` 与 `persistent` 先按 `max` 同档处理，再进入下面的 `max` 规则（不原样透传 `ultra` 或 `persistent`）；
  - `max` 的降档仅对 `bare_model` 以 `gpt-` 开头的模型生效：`supports_max_reasoning_effort_for_bare_model()` 为真时保留 `max`（variant 必须属于 `""` / `sol` / `terra` / `luna` / `astra`，version 按 `major.minor` 解析后满足 `major > 5 || (major == 5 && minor >= 6)`，例如 `gpt-5.6-sol`、`gpt-6.2-astra`、`gpt-6.3-astra`），为假时降为 `xhigh`（例如 `gpt-5.5`、`gpt-5.6-codex`）；**非 `gpt-*` 模型（DeepSeek / Kimi / Qwen / Step-5 等）不降档，`max` 原样透传**；
  - bare 以 `gpt-` 开头且以 `-pro` 结尾或包含 `-pro-`，且裁剪结果为 `low` 时提升为 `medium`（例如 `gpt-5.4-pro` 的 `low -> medium`、`max -> xhigh`）。
- 该裁剪同时作用于 `reasoning_effort` 与 `reasoning.effort`，不修改 `reasoning.summary` 等其它字段。Codex Chat reasoning effort 映射同样识别 `ultra`：passthrough 保留 `ultra`，DeepSeek 映射为 `max`，OpenRouter 映射为 `xhigh`（`map_deepseek_reasoning_effort` / `map_openrouter_reasoning_effort` 一致）；`persistent` 在 passthrough（含无 mode / `zen`）映射为 `max`，DeepSeek 映射为 `max`，OpenRouter 映射为 `xhigh`，`low_high` 落入 `high`。回归：`outbound_reasoning_effort_clamps_by_target_model`、`non_gpt_models_keep_max_reasoning_effort_tier`、`deepseek_chat_provider_keeps_max_effort_for_real_model_name`、`codex_chat_reasoning_effort_maps_ultra_tier`、`chat_target_maps_literal_persistent_effort_to_strongest_tier`、`chat_provider_configs_map_persistent_effort_per_effort_value_mode`、`responses_target_normalizes_literal_persistent_effort_to_disabled`、`responses_disabled_effort_resolves_after_conversion_to_chat_and_anthropic`、`anthropic_and_gemini_identity_requests_resolve_literal_persistent_effort`、`chat_and_anthropic_disabled_effort_semantics_stay_unchanged`、`responses_disabled_and_literal_persistent_efforts_resolve_to_strongest_targets`、`chat_anthropic_and_gemini_persistent_effort_normalizes_to_responses_disabled`、`chat_and_anthropic_disabled_effort_keeps_disable_semantics`。

Responses 目标的厂商 effort 规划（`runtime/upstream.rs::apply_responses_provider_reasoning_effort_compat`，target `OpenAiResponses` 时在 outbound adapter 开头、字面 `persistent → disabled` 归一与模型 clamp 之前执行）：

- 该规则只处理 `reasoning.effort`（`reasoning` 对象内）；顶层 `reasoning_effort` 由通用清理/模型级裁剪按各自规则处理，不在此处映射。
- Anthropic 来源（`conversion_route.source == AnthropicMessages`）且 provider 不是 `CodexOfficial`：`reasoning.effort` 为 `none` 或 `off`（trim + 大小写不敏感）时删除该字段；同级 `reasoning.summary` 等保留，`reasoning` 变空才删除整个对象。其它来源（如 Chat → Responses）的 `none` 保留；`CodexOfficial` 保持自己的 wire 值。回归：`responses_anthropic_disabled_thinking_removes_none_and_off_effort`。
- 已识别厂商复用 `infer_vendor_reasoning_config`（与 Chat 推理矩阵共享，只按显式 effective `providerType` / `apiFormat` 平台匹配；custom、未识别渠道与 `CodexOfficial` 返回 `None`，不执行厂商映射/删除；上面的 Anthropic 来源 `none`/`off` 清理仍适用于非 `CodexOfficial` 渠道）：
  - `reasoning.effort` 为字面 `disabled`（trim、大小写不敏感）时立即返回，**永不删除或重映射** Codex `persistent` 的线上拼写（DeepSeek、thinking-only 厂商等所有已识别 provider 均如此）。
  - `supportsEffort=false` 厂商（Moonshot/Kimi、GLM/Zhipu/Z.ai、DashScope/Qwen/Bailian、MiniMax、MiMo、SiliconFlow、ModelScope、Mistral）：删除 `reasoning.effort`，`reasoning` 为空则删除对象（保留 `summary` 等）。
  - `supportsEffort=true` 厂商按 `effortValueMode` 规划：`deepseek` 用 `map_deepseek_reasoning_effort`（`minimal/low -> low`、`medium/high/xhigh -> high`、`max/ultra/persistent -> max`）；`openrouter` 用 `map_openrouter_reasoning_effort`（`max/xhigh/ultra/persistent -> xhigh`，其余按映射）；`low_high` 用 `map_codex_chat_reasoning_effort`（StepFun `2603` 等，`max -> high`）；`passthrough`（StepFun `step-3.7-flash` / `step-5`）与 `zen`（OpenCode）不映射、保持原值。
  - StepFun 无后缀 `step-3.5-flash` 因 `supportsEffort=false` 删除 effort；Moonshot/Kimi 等 thinking-only 厂商同样删除 `reasoning.effort`。回归：`responses_recognized_vendor_effort_rules_apply_only_to_known_providers`。

默认 reasoning field 额外漏记行为：

- 未显式配置时默认 `reasoning_content`；`providerType=openrouter|nanogpt`（及常见别名）默认 `reasoning`；归一化后为 `mistral` 时默认 `none`（`ReasoningFieldPolicy::None`，清除 assistant 历史 `reasoning` / `reasoning_content`）。显式 `meta.reasoningField` 始终优先于上述推断。
- `long_cat` / `long-cat` 归一化后等效 `longcat`。
- 未知 `providerType` 的 Anthropic target 默认按 Direct 语义处理（注入 Direct 风格 `anthropic-version` / web_search beta 规则），而不是 silently no-op。

测试：

- `codex_chat_reasoning_config_maps_deepseek_effort_and_thinking`
- `codex_chat_reasoning_config_maps_openrouter_effort_object`
- `codex_chat_reasoning_config_strips_effort_for_thinking_only_provider`
- `codex_chat_reasoning_infers_deepseek_without_explicit_meta`
- `codex_chat_reasoning_custom_deepseek_model_does_not_infer_provider_compat`
- `codex_chat_reasoning_infers_openrouter_platform_before_model`
- `codex_chat_reasoning_custom_qwen_model_does_not_infer_provider_compat`
- `codex_chat_reasoning_custom_provider_model_names_do_not_infer_provider_compat`
- `codex_chat_reasoning_explicit_meta_overrides_inference`
- `provider_compat_siliconflow_uses_enable_thinking_without_reasoning_effort`
- `provider_compat_stepfun_uses_per_model_effort_tiers`
- `provider_compat_minimax_uses_reasoning_split_and_reasoning_details_output`
- `provider_reasoning_config_matrix_covers_modelscope_opencode_mistral`
- `outbound_reasoning_effort_clamps_by_target_model`
- `non_gpt_models_keep_max_reasoning_effort_tier`
- `responses_anthropic_disabled_thinking_removes_none_and_off_effort`
- `responses_recognized_vendor_effort_rules_apply_only_to_known_providers`
- `deepseek_chat_provider_keeps_max_effort_for_real_model_name`
- `provider_body_compat_xai_chat_preserves_grok_45_and_grok_build_reasoning_effort`
- `codex_chat_reasoning_config_maps_disabled_effort_to_disabled_thinking`
- `codex_official_responses_compat_preserves_disabled_reasoning_effort`
- `third_party_native_responses_passthrough_keeps_disabled_reasoning_effort`

## 7. Header、path、auth 兼容

通用规则：

- 入站 `authorization`、`x-api-key`、`x-goog-api-key`、`x-goog-api-client` 等不会直接透传为上游 auth；runtime 重新按 provider auth strategy 注入。
- `ProviderAuthStrategy`：
  - Anthropic API key -> `x-api-key`
  - Bearer -> `Authorization: Bearer ...`
  - Google API key -> `x-goog-api-key`
  - Google OAuth -> Bearer + `x-goog-api-client: GeminiCLI/1.0`
- 例外（Antigravity agent 路由）：`/agent/antigravity_app|antigravity_cli/...` 且上游 `auth_strategy != GoogleOAuth` 时，入站 `x-goog-api-client` 原样转发（Google Enterprise Gateway 要求该归因头）；`GoogleOAuth` 仍跳过入站值并注入 `GeminiCLI/1.0`。其它路由与 provider 行为不变。
- converted route query 过滤 `beta=...`。
- Gemini source 转非 Gemini target 时过滤 `alt=sse` 和 `key=...`。
- target Gemini + streaming 自动补 `alt=sse`。
- provider full URL：`is_full_url=true` 或 base URL suffix `##` 时只 merge query，不追加默认 path。
- provider 级自定义请求头覆盖（升级自 issue #294 的自定义 User-Agent，对齐 axonhub 的 header override operations）：
  - provider `data.meta.customHeaders`（snake/camel 双兼容）是一个 `CustomHeaderOverride` 数组，每项 `{ op, name, value, from, to }`，`op` 取 `set / delete / rename / copy` 四种之一（其余 op 静默跳过）：
    - `set`：大小写不敏感删除转发自客户端的 `name`，再注入唯一的 `value`（即原自定义 UA 的语义，UA 预设现在以 `set User-Agent` 行插入）。
    - `delete`：大小写不敏感删除 `name`。
    - `rename`：取 `from` 的全部值，删除 `from`，再逐个追加到 `to`。
    - `copy`：取 `from` 的全部值，逐个追加到 `to`（保留 `from`）。
  - `build_upstream_headers` 在 inject 链最末尾（`inject_copilot_headers` 之后）调用 `inject_custom_headers` 逐项应用，故覆盖优先级最高；未配置时保留客户端原请求头。
  - 校验用 `parse_header_override_name`（`HeaderName::from_bytes`）与 `parse_header_override_value`（`http::HeaderValue::from_str` 字节规则：可见 ASCII / 非 ASCII / `\t` 合法，其余控制字符非法），非法 name/value 运行时静默跳过不阻断请求；前端 `headerValidation`（`isValidHeaderName` RFC 7230 token 规则 + `isValidHeaderValue` 字节规则）与之对齐并给非阻断红字提示。
  - Copilot provider 避让：`ProviderBodyCompat::Copilot` 判定命中时，凡 `name`/`from`/`to` 落入 `COPILOT_MANAGED_HEADERS`（含 `user-agent` 等指纹头）的操作整条跳过，指纹 UA（`GitHubCopilotChat/0.38.2`）由 `inject_copilot_headers` 独占管理，不可被覆盖。
  - OpenCode Go provider（显式 `providerType=opencode-go|opencodego|opencode-zen`，不按 URL 猜测）：缺少 `x-opencode-session` 时按以下顺序推导会话 ID：先查请求头 `x-opencode-session`、`x-claude-code-session-id`、`session_id`、`session-id`、`x-session-id`、`x-openai-conversation-id`、`conversation_id`、`conversation-id`；再依次查原始 `request.body`（优先）与转换后的 `upstream_body` 的 `gateway_session_id_hint` 及 `prompt_cache_key` / `metadata.user_id`（避免跨协议转换丢失稳定会话/缓存键）；都无线索时回退内容哈希 SHA-256：优先仅哈希去除 `cache_control` 后的首条 `user` 消息（不混入易变的 `system`/`instructions`），仅在完全没有 `user` 消息时回退 `system`/`instructions`；仍无可用内容才生成随机 `ses_` ID。缺 `User-Agent` 时补 `ai-toolbox`（cc-switch `243cd9a9`）。回归：`opencode_go_session_id_prefers_stable_headers_and_request_body_metadata`、`opencode_go_session_id_hash_fallback_ignores_volatile_system_with_first_user`。
  - `HeaderMap` 与 preserved vec 必须同时移除旧值，保证 header-preserving 裸客户端只写出预期条数；rename/copy 的多值用 `append_preserved_header_value`（append 语义）追加，避免 `insert` 丢值。
  - 连通性测试（`connectivity_test.rs`）走 `route_request_with_options` -> `build_upstream_headers`，自动继承 custom headers，可在表单内预验上游请求头白名单。它也覆盖 target protocol 与 CLI 原生协议一致的直通 provider，并在结果里回报 client `statusCode`/`statusText` 与真实 `upstreamStatusCode`/`upstreamUrl`（网关合成 502 时保留真实上游状态）。
  - 切换网关 profile 时 `customHeaders` 保留（`mergeGatewayProfileReferenceIntoMeta` 的 delete 白名单不含该 key），与 billing 字段同等待遇。
  - 模型列表探测（`fetch_provider_models`）与直连连通性测试不经过转发链，所以普通 provider 的前端调用方要把同一份 `set` 行转成扁平 `headers` 随请求发送（`customHeadersUtils.getEffectiveCustomHeaders` / `getEffectiveCustomHeadersFromMeta`）：表单用当前编辑态（未保存也生效），已保存页面用 provider meta。`delete` / `rename` / `copy` 对全新请求没有作用对象，不参与转换；无覆写时请求保持不变。这样按 UA 白名单放行的上游不会出现“网关转发能用、拉取模型/直连探测 403”（issue #474）。
  - 自定义渠道（`custom_channels`）的探测链路不走上述前端扁平化：后端先构建默认请求头（Authorization / anthropic-version / Content-Type 等），再由 `custom_channels::apply_header_overrides_to_vec` 执行全部 `set`/`delete`/`rename`/`copy`，最后统一写入 `HeaderMap`。名字匹配大小写不敏感，`set authorization` 会替换默认 `Authorization` 而不是追加重复头；`rename`/`copy` 替换目标头。因此 4 种 header op 在推理、模型拉取和连通性测试三条链路上语义一致。
  - 旧 `data.meta.customUserAgent`（字符串）已下线；读取侧在 `provider_meta_from_record` 做只读回退——若 `customHeaders` 缺失而 `customUserAgent` 存在，合成一行 `set User-Agent`。前端 `getCustomHeadersFromMeta` 同样回退旧字段以便用户查看/清理。写入侧只写 `customHeaders`，且 `mergeCustomHeadersIntoMeta` 同时删除旧 `customUserAgent`/`custom_user_agent` 与 `custom_headers`，故保存后旧 key 不再落盘。

特殊 path：

- DeepSeek legacy completion -> `/beta/completions`。
- Ollama -> `/api/chat`，剥离 base URL 尾部 `/v1`。
- Anthropic Bedrock -> `/model/{model}/invoke` 或 `/invoke-with-response-stream`。
- Anthropic Vertex -> `/publishers/anthropic/models/{model}:rawPredict` 或 `:streamRawPredict`。
- Copilot -> 按本次 dynamic target 选择 `/chat/completions`、`/responses` 或 `/responses/compact`。
- 通用 URL 拼接与版本段去重：`build_target_url`（以及同语义的 `coding/open_code/models_api.rs::join_connectivity_url`、`plugins/custom_channels.rs::join_probe_url`）保留 `v1beta` / `v1alpha` 分支；当 base URL 的 path 末段严格匹配 `v<1+位 ASCII 数字>`（大小写不敏感的 `v`/`V`，如 `/v2`、`/api/v3`、`/api/coding/paas/v4`；不匹配 `/v`、`/v2ray`、`/api/anthropic`、`/api/compatible`、`/coding`；无 path 的纯 host 不视为版本段）且转发路径为 `/v1` 或 `/v1/...` 时，剥离转发路径前导 `/v1` 再拼接。
- Base URL 末尾完整 endpoint 后缀剥离（`runtime/routes.rs::strip_full_endpoint_suffix_from_base_path()`，在 `build_target_url` 解析 base URL 后、版本段去重之前对 trim 尾部 `/` 的 base path 执行）：按最长优先顺序（`/claude/v1/messages` 先于 `/v1/messages`）大小写不敏感地剥掉末尾一个 `BASE_URL_FULL_ENDPOINT_SUFFIXES` 成员——`/v1/messages/count_tokens`、`/v1/responses/compact`、`/messages/count_tokens`、`/v1/chat/completions`、`/claude/v1/messages`、`/responses/compact`、`/chat/completions`、`/v1/responses`、`/v1/messages`、`/responses`，并保留其前的前缀（例如 `https://opencode.ai/zen/go/v1/chat/completions` + `/v1/messages` 得到 `https://opencode.ai/zen/go/v1/messages`；`/API/V1/Chat/Completions/` 保留 `/API` 前缀后拼转发路径；`/api/v1/messages` 保留 `/api`；`/claude/v1/messages` 作为完整 endpoint 后缀会先被剥离，自愈 base 最终为 `/v1/messages`；`/v1/messages` 与 `/v1/chat/completions` 自愈不重复）。回归：`build_target_url_strips_full_endpoint_suffixes_from_base_path`。
- Gemini Native URL 归一化（`runtime/routes.rs::resolve_gemini_native_url()`）：模型 id 经 `normalize_gemini_model_id()` 剥一个前导 `/` 再剥一个 `models/`（`//models/...` 只剥一层）；base path 经 `normalize_gemini_base_path()` 去掉尾部 `/`，去掉根级或 OpenAI 兼容后缀（`/v1beta/openai/chat/completions`、`/v1/openai/chat/completions`、`/v1beta/openai/responses`、`/v1/openai/responses`、`/openai/chat/completions`、`/openai/responses`、`/v1beta/openai`、`/v1/openai`、`/openai`、`/v1beta/models`、`/v1/models`、`/v1alpha/models`、`/models`、`/v1beta`、`/v1alpha`、`/v1`），或在 `/v1beta/models/`、`/v1/models/`、`/v1alpha/models/`、`/models/` 首次出现处截断，只保留自定义代理前缀（如 `/google/v1beta/openai/chat/completions` → `/google`；`/custom/path` 不变）。重建 canonical `/{api_version}/models/{model}:{generateContent|streamGenerateContent}`（api_version 空回退 `v1beta`），streaming 默认补 `alt=sse`（extra query 或 base URL 自带任意大小写 `alt` 参数时均不重复），合并 base 与 endpoint/extra query，删 fragment。`is_full_url=true` 时先经 `should_normalize_gemini_full_url()` 判断：空路径或 `/`、结构化 `/models/<模型>:generateContent|:streamGenerateContent`（含 relay host）、OpenAI 兼容 chat/responses endpoint，以及 Google host（`generativelanguage.googleapis.com`、`aiplatform.googleapis.com`、`*-aiplatform.googleapis.com`）上的 `/v1beta`、`/v1beta/models`、`/v1beta/openai`、`/v1`、`/v1/models`、`/models`、`/v1/openai`、`/openai` 才归一化；Vertex publisher 路径（`/projects/.../locations/.../publishers/google/models/*:action`）与不透明 relay 路径（如 `/custom/generate-content`、`/custom/models/invoke`、`/custom/v1`、lookalike host `aiplatform.example.com/v1`）原样保留配置 path，仅合并 query（streaming 追加 `alt=sse`，base URL 已有 `alt` 时同样不重复）。回归：`normalize_gemini_model_id_cases`、`normalize_gemini_base_path_cases`、`should_normalize_gemini_full_url_cases`、`resolve_gemini_native_url_builds_and_normalizes_endpoints`、`resolve_gemini_native_url_preserves_opaque_and_vertex_full_urls`，以及 `gemini_native_resolver_normalizes_model_and_structured_full_url`。仅当存在 conversion route 或转发 path 为 `:generateContent`/`:streamGenerateContent` 时才使用该 resolver；`:countTokens`/`:embedContent`/`:batchEmbedContents` 与 GET models 等非生成端点保留原 path/action，不被改写成生成 URL（回归 `gemini_native_non_generate_endpoints_keep_original_action_and_path`）。
- 插件 provider（`plugin_provider.is_some()` 且未命中 `is_full_url` / `custom_path`）：遵循 OpenCode / AI SDK / Magpie 基址契约，插件声明的 `base_url` 已是最终 API 根（如 WorkBuddy `https://copilot.tencent.com/v2`、`https://copilot.tencent.com/v1`，或 `https://api.githubcopilot.com`）；转发前剥离前导 `/v1`（Gemini target 额外剥离 `/v1beta` / `/v1alpha` / `/v1`）后直接拼到 `base_url` 之后，不再追加额外版本段，query 沿用 `converted_route_query` / 原始 query，并保留合并 `base_url` 自带 query。`build_plugin_target_url` 若发现 `base_url` path 已以待拼接的 `relative_path` 结尾（大小写不敏感、带 `/` 边界，例如 `magpie-bohr` 的 `.../chat/completions?tag=...`），不再重复追加该后缀，并继续合并 `base_url` query 与请求 query；仅共享前缀（如 base 止于 `/v1`、后缀 `/responses`）仍正常追加。回归：`build_target_url_dedups_generic_api_version_segments`、`plugin_provider_target_url_follows_the_ai_sdk_base_url_contract`、`plugin_provider_gemini_target_url_strips_the_version_segment`、`plugin_provider_target_url_handles_base_boundaries_and_queries`、`plugin_provider_cross_protocol_targets_match_the_base_url_contract`、`plugin_target_url_does_not_duplicate_an_existing_endpoint_suffix`、`join_connectivity_url_dedups_generic_api_version_segments`、`join_probe_url_dedups_generic_api_version_segments`。
- 插件直连 models 路由：`GET /plugin/<id>/v1/models` 与 `/v1beta/models` 只读 `PluginProviderRow`（`list_plugin_provider_rows` + `find_plugin_provider_row`），不依赖 `base_url`、不做端点解析，也不启动 Bun（回归 `plugin_model_catalog_ignores_an_empty_provider_api_base`）。推理请求的端点由 `resolve_plugin_provider_endpoint_for_account` 解析，优先采纳已启用且已登录账号的 `loader.baseURL`（宿主 `load` RPC），再依次回退 `model.url` → `row.api` → `loader.has_fetch` 占位 `https://plugin.invalid`；非 HTTP(S) 自定义 scheme 的静态 URL（如 `agy://local`）仅在插件提供 `loader.fetch` 时采用，未登录时按无静态基址报 `is not signed in and declares no static API base URL`，已登录但无 `fetch` 报 `declares non-HTTP base URL ... without a plugin fetch handler`；仅当存在已启用且已登录账号且静态基址为空、宿主已运行、或对应 `row.spec` 是已启用安装插件时才询问宿主。回归：`loader_base_url_wins_over_model_url_and_provider_api`、`anthropic_loader_base_gets_v1_when_the_model_url_does`、`empty_base_errors_distinguish_missing_sign_in`、`non_http_model_url_requires_sign_in_or_custom_fetch`、`cold_start_static_provider_with_uninstalled_spec_stays_on_the_static_base`、`only_enabled_installed_plugins_trigger_the_loader_rpc`、`disabled_accounts_never_supply_a_loader_base_url`。

### 7.0 自定义渠道端点与 custom path

- 端点集合：渠道主协议（`protocol` + `base_url`）恒为第一项；`endpoints` 中与主协议相同的覆盖项会替换主端点 base URL 并贡献自己的 path，其余覆盖项按配置顺序追加；覆盖项 base URL 留空时继承主 base URL。
- 选择顺序（`resolve_custom_channel_endpoint` / `select_custom_channel_endpoint`）：先按启用的 `modelProtocols` 规则把候选端点收窄到声明的协议（规则内协议顺序即优先级）；若请求入站协议与某候选端点精确一致，直接同协议直通（`ConversionRoute=None`）；否则使用候选集合第一项（规则命中时）或主协议端点，再走既有跨协议转换。禁用规则不参与收窄；启用的模型规则引用已移除的端点时保存会失败，禁用规则保留为草稿，不会静默删除规则。
- `custom_path`：协议覆盖项的 `path` 会替换该协议的主推理路径（不再追加默认 `/v1/messages`、`/v1/responses`、`/v1/chat/completions` 或 Gemini 默认 path），`{model}` 在发送前展开为实际上游模型 id；path 可携带自己的 `?query`，与本次请求 query 合并（path query 在前）。
- 子动作保留（`runtime/upstream.rs::pinned_provider_path`）：Anthropic 的 `/v1/messages/count_tokens`、OpenAI Responses 的 `/v1/responses/compact` 等子路由后缀会追加到 custom path 之后，custom path 已包含该后缀时不重复；Gemini 若 custom path 含 `:generateContent` / `:streamGenerateContent` / `:countTokens` / `:embedContent` / `:batchEmbedContents` 之一，会替换为本次请求的实际 action，不含 action 的 vendor 自定义 path 保持原样。主推理路径（无子动作）行为不变，`build_target_url` 的版本段去重继续生效。
- 鉴权：同协议直通与探测、模型拉取、连通性测试使用同一套修正——Anthropic 用 `x-api-key`（不再发送 `Authorization: Bearer`），Gemini 用 `x-goog-api-key`（URL `?key=` 可同时保留），`openai-chat` / `openai-responses` 保持 Bearer；用户 `headerOverrides` 最后执行，可覆盖默认头。
- 探测命令 `plugins_detect_custom_channel_endpoints` 是只读操作（不写数据库），并发探测四种协议；Control API `POST /v1/plugins/custom-channels/:id/detect-endpoints` 只接受存量渠道 `id` 和可选 `model`，其它字段（`baseUrl`、`apiKey`、`protocol` 等）一律拒绝——避免用已保存的凭据探测任意 URL，或把调用方提供的 key 发往别处。Tauri 命令面向未保存表单时可接受 `baseUrl` / `apiKey`，但探测本身不落盘。

### 7.1 Codex 同协议 Responses WebSocket

传输与逐轮统计边界见架构主文档 §16.1；本节只约束实际上游 wire 行为。

| 条件 | 握手行为 |
|---|---|
| Gateway 聚合模式 | Codex 接管配置投影 `supports_websockets=false`，客户端在建连前选择 HTTP Responses/SSE；若仍发起 WS，Gateway 本地返回 `426`，不联系上游。聚合 WS 暂不支持，这是明确技术债。 |
| Gateway single/failover 模式且 `codex_websocket_enabled=false`（默认值，旧配置缺字段同样关闭） | 接管配置投影 `supports_websockets=false`，客户端在建连前选择 HTTP/SSE；若仍发起 WS，加载 provider 前本地 `426`，不发起上游 WS；在途上游握手返回后再次检查，仍关闭则不升级下游 |
| Gateway single/failover 模式且 effective target 是 Chat / Anthropic / Gemini，或 Copilot 按模型动态选协议 | 本地 `426`，不尝试上游 WS；由 Codex 发 HTTP 请求进入原转换链路 |
| Gateway single/failover 模式且原始 Codex provider 表的 `supports_websockets=false` | 本地 `426`；接管配置中的本机能力声明不覆盖此上游判断 |
| Gateway single/failover 模式且 Responses provider 的能力为 true 或未配置 | 使用实际 URL/认证发起上游握手，有效 `101` 后才升级下游 |
| Gateway single/failover 模式且上游返回非升级的 2xx/3xx，或 `404/405/426/501` | 返回 `426`，详情保留实际上游状态；重定向在 HTTP 路径处理 |
| Gateway single/failover 模式且上游返回 `401/403/429` 等真实错误 | 保留实际错误，不伪装成“不支持 WS”；沿用 retryable status / provider retry / total retry 设置，预算耗尽保留最后实际失败 |
| Gateway single/failover 模式且上游 `101` 的 Accept key、Upgrade/Connection、extensions/subprotocol 不合法 | `502`，不向下游写出 `101` |

- 下列上游握手与逐轮兼容规则仅适用于 single/failover；聚合模式在本地拒绝 WS，不进入这些上游握手步骤。路径和 query 复用既有 `build_provider_target_url`；普通 Responses Base URL、`##` RawURL 和 `is_full_url` 语义一致。HTTP(S) 用于升级请求，详情以 WS(S) URL 标识传输。
- 认证和 provider 自定义 Headers 先走 `build_upstream_headers`。随后由 WS 层重新生成 Connection/Upgrade、Sec-WebSocket-Key/Version，移除客户端 Sec-WebSocket-*、body framing、Host/Accept 等冲突字段；不请求压缩扩展或 subprotocol。客户端/provider 已给出的 OpenAI-Beta 保留，缺省才注入 `responses_websockets=2026-02-06`。
- 使用专门的全局 HTTP client builder，显式 rustls、HTTP/1.1、无重定向、无总响应超时，保留用户的 direct/system/custom proxy。连接首包、逐轮 idle、写入/flush 和服务停止分别控制生命周期，不能套用普通 HTTP 的 30 秒整次请求超时。
- 每个 `response.create` 的 model 改写复用 single/failover 规则、`[1M]` 清理及同协议 provider pipeline；去掉 HTTP 专属 `stream/background`，保留 `type/generate/stream_id/previous_response_id/event_id`。xAI native Responses namespace 恢复表按轮隔离。首版不做 WS 内协议转换、provider 切换或生成重放。
- Codex remote compaction v2 的轮次（`input[]` 含 `compaction_trigger`）同样走 WS，但上游事件被消费而非转发：终态时按上游是否写了自己的 `compaction` 项三选一——原样回放缓存帧（原生）、在同一条 socket 上再发一个摘要 `response.create`（被拒）、或按 delta 重组摘要后合成恰好一个 `compaction` item 并以 5 个裸 JSON 帧发出（摘要模式，上游自己的 `response.completed` 丢弃）。`previous_response_id` 原样保留，不替 Codex 决定 full 还是 delta。细节见 §1.6.1。
- 握手时没有模型，只能过滤 provider 级冷却；不能用猜测模型跳过渠道或更新模型健康。每轮生成的健康判定基于实际上游模型和已送达终态；合法 Incomplete/Canceled、客户端取消和预热不当作上游模型故障。
- `response.failed` / error event 仍以 WS 事件送给客户端，业务行的 HTTP status 保持空值，详情单独保留事件 error status。握手尝试只记录在连接 metadata；业务请求的尝试数不被它放大。
- 上游把连接锁到首个成功轮次的模型时（New API 系的 `lockedModel`），同一连接上的换模型请求会被上游以 400 `invalid_request` 拒绝，而 Codex 视该 code 为终结性错误。该 code 与其它 400 共用，只能按 `error.message` 文本匹配；命中时 Gateway 改写为 Codex 可重连的 `websocket_connection_limit_reached`、保留上游 message 并关闭连接，让 Codex 的重试握手拿到新连接；该轮记为 `websocket_model_locked` 且不扣模型健康。其余 400 原样透传，连接保持。
- 当 `responses_encrypted_content_rectifier_enabled=true` 时，每个非预热、非 compaction 的普通 `response.create` 若出站明文 body 携带不透明状态（`body_carries_opaque_state`：`reasoning`、compaction 条目类型、非空 `encrypted_content` / `encrypted_function_args`、`function_call_output` / `custom_tool_call_output` 的 `output[]` 或 `agent_message` 的 `content[]` 内含加密 part、或非 `item_reference` 且带 `id` 的条目），先发送原请求并暂存输出前的生命周期帧（`response.created` / `response.in_progress` / `response.queued` 等 `websocket_event_has_meaningful_content` 为 false 的帧，上限 64 帧或 256 KiB，超限即冲刷提交；无实质输出且未终态的帧才暂存，请求不带不透明状态时保持零缓冲直接透传）。收到 `response.failed` 或 `error` 失败终态（排除 model lock）且命中自证型不透明状态拒绝时：失败帧与已暂存帧都不发给客户端、不终结 turn、不扣健康；首次失败按与 HTTP 相同的规则（非 `CodexOfficial` target 置 `replace_compaction`、写 `InvalidResponsesCipherStore` 负缓存）剥离不透明状态，并对重建后的正文重新执行 `privacy.prepare`（失败按本地 400 `privacy_request_blocked` / `request_schema` 收尾并 `privacy.fail()`），随后在同一条上游 socket 上重发一次 `response.create`（保留 `type` / `stream_id`，`awaiting_new_response_id` 接纳新 response id，重建 `EventRestorer`）；若重建返回 `Ok(None)` 且本轮输入末尾是加密子 agent 任务，或重试后被再次拒绝且当前输入仍是加密子 agent 任务，直接向客户端发送显式 WS 400 错误帧（`code=unreadable_encrypted_agent_task`，RECT-023），以 `request_schema` 终结且不扣模型健康；其他重建失败/重试后拒绝则退出暂存并冲刷已暂存帧 + 当前失败帧按原逻辑结束。已收到实质输出（或非失败终态）即提交并关闭暂存，此后的失败不再重试。
- 只有一个在途暂存 turn 时，无 `stream_id`/`response_id` 的上游 `error` 帧若命中不透明状态拒绝，归属到该唯一 turn 走上述整流/终止流程，而不是按 `connection_error` 断开连接；未命中拒绝的未归属 `error` 帧仍保持原有连接错误语义。暂存上限与内存占用计入 `PendingTurn::memory_bytes`；连接异常断开/超时走既有 `finish_all`，不泄露已暂存的残缺生命周期帧。
- 后续轮次发送前由 `prepare_websocket_request_with_model` 在开关开启时调用 `strip_known_invalid_responses_ciphers` 预剥离同一 provider 配置身份下已知失效的 reasoning 密文（保留其他未失效 reasoning），上游一次通过无需重试；开关关闭时不预剥离、不暂存、不重试，拒绝帧原样透传。

single/failover 模式下，网关总开关与 provider 的原始 `supports_websockets` 能力判断同时生效。接管投影的 `supports_websockets` 是 `mode != aggregate && codex_websocket_enabled` 的合取（issue #426）：总开关关闭时投影 `false`，让 Codex 建连前就选 HTTP/SSE，而不是每会话先撞一次 `426`。切换总开关立即重投影该受管字段，不重新接管、不改 manifest/备份，也不重启网关；聚合模式恒投影 `false`，不因该总开关开启而启用 WS。关闭总开关后已有连接空闲时关闭，在途轮次继续按既有 usage/终态规则结算；开启不会解除 Codex 当前会话已经记住的 HTTP fallback，需要新会话或重启客户端再试。切换开关不影响 HTTP/SSE 的协议转换和数据脱敏设置。

内置人格引擎在每轮入站 `response.create` 帧上、`privacy.begin` 之前接入（协议固定 `AiProtocol::OpenAiResponses`，target key 用 `GatewayRoute::persona_target_key`，模型取帧内 `model`，子 agent 判定复用 `gateway_hook_kind`）；改写后的 body 同时写回解析后的帧 `value`，保证辅助 HTTP 轮次重建的正文与主 WS 轮次一致。引擎停用只付一次原子读，不解析也不复制帧。命中时在请求观测里记 `REWRITE_BUILTIN_PERSONA`（详情为 persona 名称）；辅助轮次的标记随 `PendingTurn` 存活到 HTTP 完成后再合并。

关键实现：`runtime/websocket.rs`、`runtime/upstream.rs::prepare_websocket_request`、`runtime/upstream.rs::websocket_event_has_meaningful_content`、`runtime/rectifier/opaque_state.rs::body_carries_opaque_state`、`runtime/compat/codex_remote_compaction.rs`、`provider_protocol.rs::codex_supports_websockets_from_config`、`cli_proxy/mod.rs::patch_codex_config`、`cli_proxy/mod.rs::reproject_codex_websocket_capability`（开关变化时的单字段重投影）、`http_client.rs::client_websocket_handshake`。回归：`runtime/websocket/tests.rs`、`runtime/websocket/lifecycle_tests.rs`、`runtime/websocket/settings_tests.rs`、`settings.rs::websocket_setting_defaults_to_off_and_round_trips_without_resetting_other_settings`、`provider_protocol.rs::websocket_capability_uses_the_selected_provider_table`、`cli_proxy/mod.rs::codex_takeover_writes_mode_specific_websocket_capability_and_restores_original`、`cli_proxy/mod.rs::codex_websocket_setting_reprojection_follows_the_gate_and_skips_aggregate`、`cli_proxy/mod.rs::codex_websocket_reprojection_skips_untaken_over_and_missing_configs`、`cli_proxy/mod.rs::codex_websocket_reprojection_uses_the_managed_provider_not_the_active_one`、`websocket_compaction_turn_is_summarized_and_replaced`、`websocket_compaction_turn_keeps_an_incremental_delta`、`upstream_model_lock_error_is_rewritten_and_closes_the_connection`、`a_locked_model_turn_does_not_penalize_model_health`、`an_unrelated_400_error_is_forwarded_unchanged`、`websocket_opaque_state_rejection_retries_once_without_reasoning_and_caches_cipher`、`websocket_unscoped_error_frame_for_single_pending_turn_triggers_opaque_rectifier`、`websocket_encrypted_sub_agent_task_returns_terminal_unreadable_error_without_health_penalty`、`websocket_opaque_rectifier_disabled_forwards_rejection_unchanged`、`websocket_opaque_rectifier_does_not_retry_after_meaningful_output`、`websocket_privacy_restore_failure_during_opaque_holding_terminates_immediately`、`websocket_opaque_state_retry_resets_discarded_attempt_usage_and_envelope_id`。

### 7.2 数据脱敏与渠道兼容（issue #347）

数据脱敏默认关闭，独立于 provider profile；没有渠道隐式默认启用。入口是网关设置页的“数据脱敏”，详细边界见 [`gateway-data-redaction.md`](gateway-data-redaction.md)。

- Claude Code、Claude Desktop、Codex、Grok、Kimi、Gemini 六类当前受支持 CLI 共用 HTTP 保护入口；single/failover 的 Codex Responses WS 也按轮接入保护。聚合模式使用 HTTP/SSE。其他工具手动调用有效模型路由时同样执行。不依赖 User-Agent，也不能把 OpenCode 等 Session 统计支持误写成自动接管支持。
- Provider 级 `skip_privacy`（前端 `meta.skipPrivacy`）按实际 attempt 生效：该 provider 接收未脱敏正文，响应不还原；`privacy.begin` 仍在选择 provider 前执行，`block` 始终优先。failover 混用 skip/masked provider 时只按最终 attempt 结算；跳过请求的详情不保存正文和请求头，只记录 `privacy.provider_skipped`，错误摘要走规则脱敏。
- `route_to`（数据脱敏设置）在规则/模型确实会 mask 且目标模型所有可能候选 provider 都 `skip_privacy` 时改写请求模型并跳过脱敏；任一候选不安全或聚合解析失败时保持原路由。model router 候选不再一律拒绝：按 `get_model_route_by_model_id` 展开该目标模型的已启用 route 与全部启用 targets，路由不存在、route 禁用或无启用 target 即不安全；每个 target 渠道必须显式 `skip_privacy`（自定义渠道先确认 `CustomChannelRecord` 存在且启用，再查 backing provider 元数据；插件渠道默认非 skip），任一 target 缺失/未启用/未标记即回退原路由。非聚合模式的普通 CLI 候选按声明的模型目录过滤（未声明目录的 provider 无法排除，仍参与检查）。它不改变协议转换、鉴权、健康计分或 failover 顺序，只影响本次请求选择的模型/provider；WS 与 agent 路由首版不适用。
- 出站请求先做 provider 的 body/header/path/auth 兼容，再在消息、工具参数/结果和说明文本里替换敏感值；认证 Header、模型/工具身份、关联 ID、媒体和不透明密文不按普通业务文本改写。业务对象里的 `name`/`url` 不能按裸字段名豁免。
- SSE、JSON 和 single/failover 同协议 Responses WS 在既有响应兼容/namespace 回转之后还原占位符。原始历史记录仍在还原之前，不将客户端还原副本写回 provider side store。
- 各协议的 JSON 文本工具结果统一解码并扫描业务字段；Responses namespace 内嵌工具的描述/schema 也参与处理，名称、namespace、关联 ID 与 Ollama `tool_name` 不变。Gemini response schema 和 Ollama `format` 中的描述/示例参与扫描，`type/format/required` 等控制信息不改。流式工具参数支持多层 JSON 和 Unicode 转义。
- Responses 工具结果 `output[]`、Gemini `functionResponse.parts` 和 Anthropic content 数组按 block 处理，图片/inlineData、Ollama `images[]`、redacted thinking 保持不透明；Anthropic 纯文本文档 data、title/context 仍扫描。
- Anthropic/Gemini 真实签名绑定对象不能静默修改；需要替换或还原时明确拒绝。Gemini functionCall 的默认兼容占位签名复用 transformer 的 `DEFAULT_GEMINI_THOUGHT_SIGNATURE` 识别，不代表真实绑定，也不豁免 thinking 文本或其他签名。Gemini thought/text/function 分通道，连续相同 delta 不能被累计前缀兼容逻辑吞掉。`GeminiShadowStore` 同样把占位签名视为缺失并允许真实签名替换，但绝不覆盖已有真实签名，录制侧不缓存占位签名。此约束不改现有 thinking/encrypted-content 整流开关。
- 启用隐私不改变 WS 的协议能力判定，也不会将已建立连接上的处理错误伪装成握手 426。未知正文/二进制事件和不完整占位符产生本地失败，provider 健康不扣分，已收到 usage 仍保留。
- WS 保护状态按轮次固定；关掉开关仍需拦截受保护旧轮次的重复事件。开启时，没有待处理请求的正文事件同样不能绕过关联检查。
- 本地 HTTP 隐私错误按入站协议格式化：OpenAI `error.message/type/code`、Anthropic 顶层 `type:error`、Gemini 数字 code/status；非法 JSON、请求签名拒绝和响应还原失败都保持客户端可解析的 envelope。
- 完全关闭后的新请求沿用既有兼容链路；旧上游历史不会被改写。引用过期映射或其它 provider 的 `previous_response_id` 需要新建会话。
- 回归包括 `privacy/tests.rs`、`runtime/websocket/privacy_tests.rs`、`runtime/websocket/privacy_matrix_tests.rs`：七入口 × 四种目标协议 × 开关两态 × JSON/SSE/HTTP 强制 SSE 聚合，以及本节 Ollama、legacy completion、协议错误和开启保护后的 single/failover WS 426→HTTP 往返。

### 7.3 本地监听安全边界：浏览器来源守卫与自环检测

本地网关入站与出站 URL 校验共用 `to_canonical()` 归一 IPv4-mapped IPv6 地址（`::ffff:127.0.0.1` 视为 loopback）。

浏览器来源守卫（`runtime.rs::check_local_browser_guard()`，入站请求路由前执行）：

- `/health` 豁免。
- 任一请求头为非空 `Origin` 时返回 403 `browser_origin_rejected`；`Sec-Fetch-Site` 值为 `cross-site`（去空白、大小写不敏感）同样返回 403 并记录 `error_category = "browser_origin_rejected"`。不检查 `User-Agent`，不依赖同源/同 host 判断。
- `Host` 校验：`is_allowed_gateway_host()` 放行合法 IP 字面量、`localhost`/`*.localhost`/`*.local`/`*.internal` 和配置的 `configured_host`；仅在监听地址确实是 loopback 时拒绝其余公网域名。`is_loopback_listener = listen_addr.is_none_or(|addr| addr.ip().to_canonical().is_loopback())`，因此绑定 `0.0.0.0`（通配监听，`is_loopback()` 为 false）时接受公网/反向代理 `Host`，保留 split-port 反向代理部署；没有"对端必须同 host"的 peer 限制。纯 IPv4-mapped loopback（`[::ffff:127.0.0.1]`）经 `to_canonical()` 判为 loopback 并拒绝公网 `Host`。回归：`browser_guard_treats_ipv4_mapped_loopback_as_loopback_and_keeps_wildcard_public_hosts`。

自环检测（`self_loop.rs`，避免 provider base URL 指向网关自身形成递归请求）：

- `is_listener_address(target, listener)`：两侧先 `to_canonical()`；相等为真；loopback listener 匹配 loopback 或 unspecified target；unspecified listener（如 `0.0.0.0`）匹配 loopback、unspecified 或可本地绑定的接口地址（`UdpSocket::bind((target, 0)).is_ok()`）；其它为假。
- `url_matches_listener(url, listen_addr)`：端口必须等于监听端口；`localhost` / `*.localhost` 匹配 canonical loopback 或 unspecified listener；IP 字面量走 `is_listener_address`；域名同步阶段不判自环。
- `ensure_url_not_self_loopback_async()`：先跑同步守卫；端口不同直接放行且不做 DNS；空白 host、IP 字面量、`localhost`/`*.localhost` 不再解析；同端口域名才异步 `tokio::net::lookup_host((host, listen_port))`，任一解析地址命中 listener 即返回 `self_loopback_error(listen_addr)`——错误消息只暴露监听端口，不回显 URL、host 或 key。`/plugin/<id>` 路由的本地自引用豁免仍只在提取 helper 中按 listener 地址/端口/路径前缀判定，不扩大到普通 provider URL。
- 回归：`matches_ipv4_mapped_addresses_and_wildcard_listener_interface_ips`、`async_guard_checks_dns_aliases_only_for_matching_ports`、`ensure_not_self_loopback_blocks_listener_and_allows_other_ports`。

## 8. 维护流程

新增或调整 provider/channel 兼容时，按以下步骤：

1. 先读 [`docs/gateway-protocol-conversion.md`](gateway-protocol-conversion.md)，确认架构边界、参考项目 baseline、查询入口和同步流程。
2. 再读本文，确认当前 provider 的触发条件、入参/出参兼容、默认行为、开关和测试。
3. 读取最近的模块级 `AGENTS.md`：
   - `tauri/src/coding/proxy_gateway/AGENTS.md`
   - `tauri/src/coding/proxy_gateway/transformer/AGENTS.md`
4. 如果改的是 profile/channel 身份，更新 `tauri/resources/gateway_provider_profiles.json`、`provider_profiles.rs` 白名单和 profile resolver 测试。
5. 如果改的是 body/header/path/auth/stream filter/rectifier，放在 runtime provider compat、middleware、side store 或 upstream 编排；不要把 provider type/base URL/API key/model catalog 传进 transformer。
6. 如果改的是 provider-agnostic 公共协议结构，才改 transformer。
7. 补最贴近用户路径的回归测试，尤其包含 custom provider 不误触发的负例。
8. 代码或测试改完后：
   - provider/channel 细节变了，必须更新本文。
   - 架构、IR、SSE 生命周期、pipeline/side store、参考项目 baseline 或同步结论变了，必须更新架构主文档。
   - 跨边界改动同时更新两份文档。
9. 只改本文时，至少运行陈旧表述搜索和 `git diff --check`，并人工核对源码路径和测试名称仍存在。

参考项目同步时，本文不单独维护 baseline commit；baseline、远端、目标 ref、查询入口和吸收日志归架构主文档。吸收后的 provider/channel wire 事实、开关和测试索引必须落到本文。
