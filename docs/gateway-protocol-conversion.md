# Proxy Gateway 协议转换架构

本文描述当前代码里的 Proxy Gateway 协议转换架构，是本主题的**架构主文档**。事实源是 `tauri/src/coding/proxy_gateway/runtime/**`、`tauri/src/coding/proxy_gateway/transformer/**`、对应模块 `AGENTS.md` 和回归测试；AxonHub、cc-switch 只提供架构与行为对照，不替代当前源码和测试。Provider/channel 的逐项入参兼容、出参兼容、默认行为、开关、触发条件、源码位置和测试位置由 [`docs/gateway-provider-compatibility.md`](gateway-provider-compatibility.md) 维护。

> **维护入口**：凡涉及 Gateway 协议转换、统一 IR、协议直通/转换判定、SSE 生命周期、响应分类、runtime pipeline、side store 或参考项目吸收，必须先阅读本文，再阅读目标模块 `AGENTS.md` 和当前源码。凡涉及 provider profile、target protocol、body/header/path/auth、stream filter、rectifier、同协议直通兼容或其它 provider/channel wire 兼容，还必须阅读 [`docs/gateway-provider-compatibility.md`](gateway-provider-compatibility.md)。代码或测试改完后，必须在同一任务内重新对照源码、测试、AxonHub 和 cc-switch，并按职责更新对应文档；跨架构和渠道边界的改动要同时更新两份文档。
>
> **当前提交基线**：`7633e31d7c33e46f56cefece634842ab70ef1648`（2026-07-27）。历史协议转换修复 `1b1bea6` 的 F-1 至 F-13、`46b59ac` 的 side store earliest-delimiter / 非流 multi-reasoning，以及 `7633e31` 的 Responses `response.failed` 跨协议 error envelope、`usage_parser` 物理最早 SSE delimiter、Grok source/route 白名单对齐，均已是已提交事实。本文持续记录参考项目 baseline、增量吸收结论和仍待处理的后续能力。

## 0. 产品场景与设计动机

Proxy Gateway 的目标不是提供一个通用云端 API 网关，而是在本机接管 Claude Code、Codex、Grok CLI、Kimi CLI、Gemini CLI 这类 AI Coding CLI 的固定运行时协议，再把请求转发到用户选择的任意上游 provider。客户端协议、上游真实 wire API、provider metadata、特殊 endpoint 和运行时状态共同决定是否需要协议转换。

典型组合：

| 客户端 | 入站协议 | 上游可能需要的目标协议 |
|---|---|---|
| Claude Code | Anthropic Messages | OpenAI Chat、OpenAI Responses、Gemini Native、Anthropic-compatible |
| Codex | OpenAI Responses / OpenAI Chat | Anthropic Messages、OpenAI Chat、Gemini Native、OpenAI Responses-compatible |
| Grok CLI | OpenAI Responses | Anthropic Messages、OpenAI Chat、Gemini Native、OpenAI Responses-compatible |
| Kimi CLI | OpenAI Chat | Anthropic Messages、OpenAI Responses、Gemini Native、OpenAI-compatible |
| Gemini CLI | Gemini Native | Anthropic Messages、OpenAI Chat、OpenAI Responses、Gemini-compatible |

因此本模块必须同时解决两类问题：

- **协议结构互转**：例如 Anthropic `tool_use`、Responses `function_call`、Chat `tool_calls`、Gemini `functionCall` 之间的 JSON/SSE 映射。
- **最终上游兼容**：例如 DeepSeek thinking 门控、OpenRouter `reasoning.effort`、Codex official forced SSE、Copilot header/token、Ollama `/api/chat` wire format、Bedrock/Vertex path/header/body 差异。

这两类问题不能混在同一个层里。当前代码把可复用的公共协议转换收敛在 `transformer/`，把 provider 方言、特殊 endpoint、跨请求缓存、鉴权/header、URL 和 failover 留在 `runtime/`。历史审查得到的长期规则已经归档到本文；若本文与当前代码、模块 `AGENTS.md` 或回归测试冲突，以代码和测试为准，并在同一任务中修正文档。

## 1. 总体边界

Proxy Gateway 的协议转换由两层组成：

1. `runtime/`：请求编排层。负责匹配入站路由、读取 provider、确定 source/target 协议、选择是否转换、拼上游 URL/header/auth、执行 provider 兼容、记录日志/统计、处理重试/failover、维护跨请求兼容缓存。
2. `transformer/`：纯协议载荷转换层。负责 Anthropic Messages、OpenAI Chat Completions、OpenAI Responses、Gemini Native 四种聊天协议的 JSON body、错误 body 和 SSE 流互转。

`transformer` 模块有明确边界：

- 不读数据库。
- 不依赖 Tauri command/app handle。
- 不读取 provider 表、provider type、model health、request log 或 Gateway settings。
- 不拼 URL，不注入 API key，不处理 Bedrock/Vertex/Copilot/Ollama 等 provider 平台差异。
- 只接收 `ConversionRoute { source, target }` 和 payload，输出转换后的 payload。

同协议请求不进入结构转换器。`ConversionRoute` 只有在 `source_protocol != provider.target_protocol` 时才创建；source 与 target 相同则走直通链路，但 runtime 仍可能做模型名改写、`[1M]` 标记剥离、header/auth 注入和 provider 兼容。

非对话能力（Embedding、Rerank、SystemOne、Decisions、图像生成/编辑、视频、语音合成、转写、翻译）不在这四协议矩阵内，也不经过 `transformer/`：它们由 runtime 的独立非对话管线（`runtime/non_chat.rs`，详见 §3.3）处理，转换只发生在 OpenAI 与相应供应商 wire 形态之间，不建立 `ConversionRoute`。

```mermaid
flowchart LR
  Client[CLI 请求] --> Route[runtime/routes.rs 匹配 CLI 路由]
  Route --> Provider[runtime/providers.rs 读取 provider target_protocol]
  Provider --> Decide{source != target?}
  Decide -- 否 --> Passthrough[直通 body + runtime/provider 兼容]
  Decide -- 是 --> Transform[transformer: source -> LLM IR -> target]
  Transform --> Compat[runtime outbound adapter / side store / cache]
  Passthrough --> Upstream[上游 provider]
  Compat --> Upstream
  Upstream --> Response[响应回转: target -> source]
```

## 2. 支持的协议

协议枚举在 `transformer/types.rs`：

| `AiProtocol` | 代码字符串 | 典型 wire API |
|---|---|---|
| `AnthropicMessages` | `anthropic_messages` | Anthropic `/v1/messages` |
| `OpenAiResponses` | `openai_responses` | OpenAI `/v1/responses` |
| `OpenAiChat` | `openai_chat` | OpenAI `/v1/chat/completions` |
| `GeminiNative` | `gemini_native` | Gemini `generateContent` / `streamGenerateContent` |

`AiProtocol::from_api_format()` 是 API format 别名解析入口。它支持 snake_case、slash、dash 等形式，例如：

- `anthropic`、`anthropic_messages`、`anthropic/messages`、`claude`
- `openai_responses`、`openai/responses`、`responses`
- `openai_chat`、`openai-chat`、`chat_completions`、`chat`
- `gemini_native`、`gemini-native`、`gemini`
- `ollama`、`ollama_chat`、`ollama/chat` 会解析成 `OpenAiChat`

注意：Ollama 在 Gateway 中不是第五种 transformer 协议。它由 runtime 把最终 OpenAI Chat body 投影到 Ollama `/api/chat` wire format，再把 Ollama 响应转回 OpenAI Chat 形态，之后继续复用已有 response conversion。

## 3. 入站路由与 source protocol

入站 HTTP 路由先由 `runtime/routes.rs::match_gateway_route()` 匹配 CLI 前缀：

| 前缀 | CLI | `route_name` | forwarded path 示例 |
|---|---|---|---|
| `/anthropic` | Claude Code | `anthropic` | `/v1/messages` |
| `/claude-desktop` | Claude Desktop | `claude_desktop` | `/v1/messages` |
| `/openai` | Codex / OpenAI-compatible | `openai-compatible` | `/v1/responses`、`/v1/chat/completions` |
| `/grok` | Grok CLI | `grok` | `/v1/responses` |
| `/kimi` | Kimi CLI | `kimi` | `/v1/chat/completions` |
| `/gemini` | Gemini CLI | `gemini` | `/v1beta/models/...:generateContent` |

随后 `runtime/upstream.rs::source_protocol_from_route()` 按 CLI 和 forwarded path 推导 source protocol：

| CLI | 条件 | source protocol |
|---|---|---|
| Claude Code / Claude Desktop | `/v1/messages` 或 `/messages` | `AnthropicMessages` |
| Codex | `/v1/chat/completions` | `OpenAiChat` |
| Codex | `/v1/responses`、`/v1/responses/compact` | `OpenAiResponses` |
| Grok | `/v1/responses` | `OpenAiResponses` |
| Kimi | `/v1/chat/completions` | `OpenAiChat` |
| Gemini | path 包含 `:generateContent` 或 `:streamGenerateContent` | `GeminiNative` |

表中条件是经路由匹配后实际可达的 forwarded path。source helper 虽保留 `/responses`、`/chat/completions` 等内部别名，`/openai` 公开入口仍要求 `/v1`，不能据此声明 `/openai/responses` 可达。Grok 的 `/grok/v1` 只用于 `GET`/`HEAD` 根路径探测；正式请求必须使用 `/grok/v1/responses`。当前不接受 `/grok/v1/chat/completions` 或 `/grok/v1/responses/compact`。Kimi 同理：`/kimi/v1` 只用于 `GET`/`HEAD` 根路径探测，正式请求必须使用 `/kimi/v1/chat/completions`。如果 route 无法推导 source protocol，则不会创建 `ConversionRoute`，请求只能走 runtime 的普通转发/兼容路径；旧版 `/openai/v1/completions` 属于这种 runtime 特殊兼容，响应内容识别仍必须接受 `choices[].text`。

### 3.1 内置模型路由（model-router）

内置模型路由是 runtime 之前的用户自定义路由层：一个公开模型 id 映射到一组插件渠道（`provider_id + target_model`），请求按 sticky、priority 与负载均衡策略展开为渠道链。它只做“选渠道”，不改变每个渠道自己的 source -> target 协议转换：每次 attempt 仍按 §5 生成 `ConversionRoute`，再走 §6 的请求链路。

- 持久化：路由记录存在现有 `plugin_entity` 表的 `model_route` kind（`tauri/src/plugins/model_router.rs`），没有新表或迁移；sticky、最近 attempt 与平滑加权轮询游标是进程内 `ModelRouterRuntime` 状态。
- 直接路由：CLI 指向 `http://<host>:<port>/plugin/model-router/v1`。`GET /v1/models`、`GET /v1beta/models` 由 `runtime/upstream.rs::route_plugin_request()` 从已启用路由即时生成（不经过 Bun host）；`/v1/chat/completions`、`/v1/responses[/compact]`、`/v1/messages[/count_tokens]`、Gemini `:generateContent` / `:streamGenerateContent` 进入 `forward_plugin_inference()` 的 model-router 分支，并使用全局默认超时/重试配置（`ProxyGatewaySettings::global_app_config()`，不继承借用的 `cli_key` 在 `app_configs` 中的覆盖）。
- 接管 CLI：`meta.pluginProvider` 指向 `model-router` 的 takeover provider 作为 `forward_to_upstream()` 候选循环中的普通候选（不再在循环前提前 return），命中时在共享 `RequestRetryState` 上调用同一条 `forward_model_router_targets()` 链；`/openai/v1/models` 也改读即时路由列表。CLI key / agent id / privacy / middleware / 日志与 usage 语义沿用原路由；接管路由沿用 `effective_app_config(route.cli_key)`。
- 选择规则：启用的 target 先按 sticky 处理（session key 依次取 `x-magpie-session`、`x-claude-code-session-id`、`x-session-id`、`session_id`、`x-openai-conversation-id`、`conversation-id`，再取 body 的 `prompt_cache_key`、`metadata.user_id`）。`prefer_previous_channel`（全局默认）把未冷却的 sticky 渠道跨优先级置顶；`prefer_previous_within_priority` 只在该 sticky 渠道所属 priority 层的 healthy 列表内置顶（不跨层），健康的高优先级渠道恢复后会自动回切，主渠道冷却时该层多个备渠道之间仍保持粘性；`disabled` 忽略粘性；选择结果带 `sticky_hit` 标注供 attempt 观测。其余候选按 `priority` 升序分层：**所有分层的健康渠道**先按 priority 升序排完，**所有分层的冷却渠道**再按 priority 升序作为最后兜底追加（`priority=0` 冷却渠道排在 `priority=1` 健康渠道之后）；每层内按有效策略排序：`failover` 按权重降序；`weighted_round_robin` 使用平滑加权轮询选下一渠道；`adaptive` 按 5 分钟窗口内的失败惩罚与请求量打分。`select_targets_matching_with_meta` 保留上述纯排序语义；真实请求的 `forward_model_router_targets()` 在排序后、计算 `target_count` 前（且非连通性测试）会过滤掉处于活跃冷却期的 target，并把被跳过的 `provider_id` 去重收集到 `skipped_by_health`。
- 失败与降级：`forward_model_router_targets()` 返回 `ModelRouterOutcome`。模型缺失、路由停用或无启用 target 时返回 404 `model_not_found`；所有 target 失败后返回最后一次 upstream 失败与真实 attempt 统计，绝不静默透传。跳过活跃冷却 target 后若整个请求没有发起任何上游尝试（`last_failure_response` 与 `unsupported_count_tokens` 均为空，包括单 target 冷却、全部 target 冷却或剩余 target 因模型下线被跳过），本地返回 HTTP 503 `model_temporarily_unavailable`（`error_category: cooling_down`，body 含 `skipped_providers`，附带 billing meta 与既有 retry 状态）并以 `ContinueFailover` 交给外层降级/直接返回，绝不会穿透到冷却中的上游。`Served` 直接返回；`TerminalFailure`（`RequestSchema`、`GatewayParse`、unreadable agent task、403 `api_key_channel_forbidden`、501 `unsupported_endpoint`、不在 `retryable_status_codes` 内的 HTTP 状态码）直接返回，不降级外层；`ContinueFailover`（路由内所有 target 失败、404 `model_not_found` 且 404 可重试、503 `model_router_no_matching_targets`、502 `model_router_targets_unavailable`、503 `cooling_down`）在存在后续外层 CLI 候选时把响应记入共享 `last_failure_response` 并继续降级下一个候选，唯一/最后候选则原样返回。
- 统一重试：每个 target 复用与 `forward_to_upstream()` 相同的单请求重试循环：同 target `per_provider_retry_count` + `retry_interval_secs`、共享 `max_retry_count` 总预算（外层候选与路由 target 不乘积放大）、429 单请求等待预算（非最终候选立即切下一个，只有整体最后一个候选按 `Retry-After`/指数退避等待，硬配额 429 不等待也不重试）、`retryable_status_codes`、流式首包校验（2xx SSE 协议错误不冷却模型健康；Responses opaque state 整流重试最多一次且不消耗 attempt/retry 预算；unreadable agent task 终态返回；其余失败按 kind 决定同 target 重试或切下一个 target）、2xx 协议错误与空响应分类。`resolve_channel_endpoint` 失败计入 attempt/retry 与 `channel_resolve_failed`；`target_model_available == false` 或 `count_tokens` 跳过 target 仍不计 attempt、不罚健康。
- 402 作用域与活跃冷却退避：HTTP 402 的默认作用域是模型级 `GatewayFailureKind::ModelQuota`（`FailureScope::Model`，score 5，category `model_quota`），与 `Auth` 一样跳过同渠道重试并立即 failover，但仍受 `retryable_status_codes` 控制。分类会同时检查响应最终 `body` 与转换前的 `upstream_response_body`，以及 WS turn 错误事件 JSON：优先识别模型级信号（结构化 code/type 同时含 `model` 与 `quota`/`balance`/`credit`/`limit`，或中英文错误消息同时含模型与额度/余额/配额/超额/用尽/不足等限定词）→ `ModelQuota`；未命中模型级信号但明确命中账号/组织/账单/令牌/API Key 级信号（如 `insufficient_user_quota`、`billing_hard_limit_reached`、`Insufficient credits`、`账户余额不足`、`用户额度不足`）→ 提升为 Provider 级 `Auth`；缺失响应体、未知文案或无法区分时安全默认 `ModelQuota`。`ModelHealthRegistry` 在条目仍处于活跃冷却窗口（`CoolingDown` 且 `next_retry_at > now`）期间记录的新失败只刷新 `last_failure_at`/`last_error_category`，不重复递增 `consecutive_open_count`、不修改 `next_retry_at`，避免冷却期内重复请求把退避指数放大；只有冷却到期（进入 `Probing` 或 `next_retry_at <= now`）后的失败才重开冷却并翻倍退避。回归：`model_health::tests::model_quota_failure_only_cools_target_model_on_provider`、`model_health::tests::repeated_failures_during_active_cooldown_do_not_escalate_backoff`、`upstream::tests::payment_required_*`、`model_router_tests::model_router_model_scoped_402_does_not_affect_other_models_on_same_channel`、`model_router_tests::model_router_account_scoped_402_cools_entire_channel`、`model_router_tests::model_router_single_cooling_target_short_circuits_without_escalating_backoff`。
- 观测：每次 target 尝试（含同 target 重试）写入 JSONL 的 `providerAttempts` 一条记录（resolve 失败为 `channel_resolve_failed`，HTTP/transport/`RequestSchema` 失败与成功各一条，带 `started_at` / `duration_ms` / `retry_wait_ms`）；`provider_attempt_count = target 内重试次数 + 1`，`total_attempt_count` 为整个请求累计尝试次数，`failover = attempted_provider_count > 1`（同 target 重试成功不算 failover，跨 target 或跨外层 CLI 候选算 failover），`provider_attempts` 在共享 `RequestRetryState` 中跨外层候选合并；粘性命中标记 `sticky_hit: true`。失败记录的 `error_message` 是从上游响应体提取（`/error/message`、`/errors/0/message`、`/errors/message`、`/message`、`/detail`，未命中时压缩原文或回退 note）并脱敏、压缩单行、截断至 240 字符的摘要。`providerAttempts` / `sticky_hit` 仅进 JSONL 明细，不修改 SQLite schema。
- 回归测试：`tauri/src/coding/proxy_gateway/runtime/model_router_tests.rs`（模型目录列表、404 拒绝、sticky、priority failover、Claude/Codex 接管链路、同 target 重试与 `max_retry_count` 截断、非末位/末位与硬配额 429 预算、流式首包/2xx SSE 协议错误/空响应切 target、首位 model-router 降级到普通 CLI 供应商与 404 降级、直连 `/plugin/<channel_id>` 单渠道重试/429 预算/借用 `cli_key` 覆盖隔离）。

模型路由不新增任何 provider/channel wire 兼容：每个 target 仍通过 `gateway_bridge` 解析端点，并按 §14 的 provider meta 执行兼容规则；兼容细节仍以 `docs/gateway-provider-compatibility.md` 为准。

### 3.2 上游 429 自动等待重试（issue #482）

这条策略属于 runtime 编排，与协议转换无关。`ProxyGatewaySettings.rate_limit_retry_budget_secs`（默认 30 秒；0 完全关闭新增预算行为，显式 `per_provider_retry_count` 的旧固定间隔重试保留）只作用于上游 HTTP 429，且 429 必须仍在 `retryable_status_codes` 中；其它状态码的行为不变。

- 等待时长优先取上游 `Retry-After`（十进制秒或 HTTP-date，网关侧限制在 1s..=1h），缺失时取 `retry_interval_secs.max(1) * 2^(n-1)`，`n` 为该 provider 内第几次 429 等待重试。
- 预算按单个请求累计，不随 provider 切换重置；只有真正 sleep 才扣减。单次等待超过剩余预算时不截断等待，直接放弃本次重试并返回原 429（`Retry-After` 保留在响应头中）。
- 候选顺序（预算 > 0 时）：failover 与聚合模式下，非最后一个候选收到 429 立即切下一个候选，显式与自动 429 重试都遵循；只有候选列表最后一个才等待重试。single 模式唯一的 P0 天然满足。预算为 0 时新增行为关闭，显式 `per_provider_retry_count` 保持旧的固定间隔重试。等待重试计入 `provider_retry_count`，仍受 `max_retry_count` 限制。`provider_override_id` 的连通性测试不启用新增自动等待，立即回报真实上游状态。
- 硬配额 429 不重试：只读取结构化 `/error/code`、`/error/type`、`/code`、`/type`，命中 `insufficient_quota` 等配额耗尽 code 时跳过同 provider 重试与自动等待，直接走既有 failover/返回 429；不做 message 文本匹配。
- 统一适用范围：同一套 `RequestRetryState`（attempt/retry 计数、429 预算、`provider_attempts`、最后失败）覆盖外层 CLI failover 候选、model-router 的每个 target，以及直连 `/plugin/<channel_id>` 单渠道（`runtime/upstream.rs::send_resolved_endpoint_request`，单渠道天然是唯一最终候选）。路由 target 在整体非最终候选位置（`has_outer_candidates` 或后面还有 target）收到 429 时不等待，直接切下一个 target/外层供应商。
- 配置来源：直连 `/plugin/*`（含 `/plugin/model-router`、插件渠道与自定义渠道）使用 `ProxyGatewaySettings::global_app_config()`，不继承借用的 `cli_key` 在 `app_configs` 中的超时/重试覆盖；CLI/Agent 接管仍使用 `effective_app_config(route.cli_key)`。直连单渠道内部多账号（Bun 宿主 401/429 切号）与自定义渠道多 Key（401/429 切 Key）切换仍由 `send_upstream_request` 先行执行，外层单渠道重试循环在其之后。
- Codex WebSocket 握手路径复用同一套判定；等待必须用 `tokio::select!` 同时监听 shutdown，不能阻塞停网关。
- 每次 provider attempt 的 `started_at` / `duration_ms` / `retry_wait_ms` 只写入 JSONL 请求详情（HTTP 的 `duration_ms` 覆盖发送与首块校验），旧详情缺字段时前端直接省略；不修改 SQLite schema。回归测试见 `runtime/model_router_tests.rs`（路由 target 与直连 `/plugin/<channel_id>` 的 502 重试、429 预算/硬配额、借用 `cli_key` 隔离）及 `runtime/upstream.rs` 的 `custom_channel_key_failover_*` 用例。

### 3.3 非对话能力路由（Non-Chat Pipeline）

非对话请求走独立管线 `runtime/non_chat.rs`，不进入聊天协议的 `transformer`、SSE 流包装、隐私还原或会话日志链路。非对话接口以 `/plugin/model-router/...`（按模型路由 target 分发）与 `/plugin/<channel_id>/...` 为主入口；插件直连（`/plugin/<provider_id>/...`）与 Magpie 根路径（`/v1/...` 兼容面，`model` 写 `<provider>/<model>`，含 `/v1/videos[/{id}]`）共用同一套入站解析、能力端点解析、请求适配、上游发送、响应转换与元数据挂载。

**路由表**

| 入口 | 请求类型 | 入站 format | 方法 |
|---|---|---|---|
| `/plugin/<id>` 或 Magpie 根 `/v1/embeddings` | Embedding | `openai-embeddings` | POST |
| `/plugin/<id>/jina/v1/embeddings` | Embedding | `jina-embeddings` | POST |
| `/plugin/<id>/v1beta/...:embedContent` / `:batchEmbedContents` | Embedding | `gemini-embeddings` | POST |
| `/plugin/<id>` 或 Magpie 根 `/v1/rerank`、`/plugin/<id>/jina/v1/rerank` | Rerank | `jina-rerank` | POST |
| `/plugin/<id>` 或 Magpie 根 `/v1/systemone`、`/plugin/<id>/typesafe/v1/systemone` | SystemOne | `typesafe-systemone` | POST |
| `/plugin/<id>` 或 Magpie 根 `/v1/decisions` | Decisions | `openai-decisions` | POST |
| `/plugin/<id>` 或 Magpie 根 `/v1/images/generations` | 图像生成 | `openai-image-generation` | POST |
| `/plugin/<id>` 或 Magpie 根 `/v1/images/edits` | 图像编辑 | `openai-image-edit` | POST |
| `/plugin/<id>` 或 Magpie 根 `/v1/videos`、`/plugin/<id>/doubao/v3/contents/generations/tasks` | 视频创建 | `openai-video` / `seedance-video` | POST |
| `/plugin/<id>/v1/videos/{id}`、`/plugin/<id>/doubao/v3/contents/generations/tasks/{id}`、Magpie 根 `/v1/videos/{id}` | 视频任务查询/删除 | 对应入站 format（根面为 OpenAI Video） | GET / DELETE |
| `/plugin/<id>` 或 Magpie 根 `/v1/audio/speech`、`/transcriptions`、`/translations` | 语音合成/转写/翻译 | `openai-audio-*` | POST |

- 路径匹配源是 `runtime/routes.rs::match_shared_non_chat_path`（插件与 Magpie 根共用）；单端口反代还会把 `/jina`、`/typesafe`、`/doubao`、`/v1beta` 前缀直通给网关路由。Magpie 根创建/动作路径只接受 POST，单条视频任务 `/v1/videos/{id}` 只接受 GET/DELETE；插件非对话/推理路径的 `route_plugin_request` 方法门控为：视频单条任务路径（`PluginRoute.video_task_id` 非空）仅允许 GET/DELETE，其余仅允许 POST，否则 405。
- 视频任务 id 由 `match_video_task_item_path` 解析并校验：percent-decode 后必须非空、不是 `.`、不含 `/`、`\\`、`..`；不合法返回 404/未匹配。Magpie 根 `/v1/videos/{id}` 复用同一校验并把任务 id 挂到 `MagpieCompatRoute.video_task_id`。
- Magpie 根非对话请求体为 JSON 或 multipart，`model` 字段必须是 `<provider>/<model>`（在第一个 `/` 拆分，模型 id 保留后续 `/`）；改写为供应商模型 id 后合成 `PluginRoute`（`allow_gateway_host_token = true`）交给 `route_plugin_request`，响应 `route_name` 改写为 `"magpie"` 并附加 `X-Magpie-Provider` / `X-Magpie-Model` 响应头（与聊天根推理一致）。
- Magpie 根 `GET`/`DELETE /v1/videos/{id}` 复用 Magpie 根鉴权（`authorize_magpie_compat_request`）与 `route_video_task_request`：按任务记录里的 `channel_id` / `endpoint_format` 转发给原渠道，完成 OpenAI GET/DELETE 响应转换与删除清理；跨 API Key 返回 404，密钥失去所属渠道权限返回 403，非 GET/DELETE 返回 405。

**端点解析与模型路由**

- 自定义渠道经 `plugins::custom_channels::resolve_custom_channel_endpoint_for_request(db, provider_id, requested_model, request_type, Some(inbound_format))` 解析端点：先按模型协议规则收窄候选，优先选择与入站 format 相同的协议端点实现同协议直通，否则取首个具备 `capable_protocols(request_type)` 的端点；能力映射为固定白名单（Embedding → `openai-embeddings` / `jina-embeddings` / `gemini-embeddings`，Rerank → `jina-rerank`，SystemOne → `typesafe-systemone`，Decisions → `openai-decisions`，ImageGeneration → `openai-image-generation`，ImageEdit → `openai-image-edit`，Video → `openai-video` / `seedance-video`，Audio* 各对应单一协议）。无能力端点返回 `NotCapable`：插件直连映射为 501 `unsupported_endpoint`，模型路由记 skipped attempt 并 failover。SystemOne 与 Decisions 的能力协议双向包含（`SystemOne` → `typesafe-systemone` / `openai-decisions`；`Decisions` → `openai-decisions` / `typesafe-systemone`），同协议端点仍优先直通，跨协议时进入下方的 Decisions ↔ System One 桥接。
- 插件渠道经 `gateway_bridge::resolve_plugin_non_chat_target(row, requested_model, request_type, inbound_format)` 做开箱即用能力判定：SystemOne/Decisions 要求模型 `decides: true` 且 provider `decide: true`（模型声明而 provider 未声明时返回 `DecideUnsaid`，直连 400 `invalid_request` 并提示补 `cfg.provider[id].decide = true`；模型路由记 `invalid_request` skipped attempt 后继续 failover，全部失败且无真实上游响应则返回该 400）；其余能力按模型 `outputs` 声明优先（`outputsSaid: true` 时图像需含 `image`、视频含 `video`、语音合成仅唯一输出 `audio`、纯检索模型 `outputs: []`），未声明才按模型名推断（`embed`、`rerank`、`dall-e`/`gpt-image`/`imagen`/`-image`、`sora`/`veo`/`seedance`/`-video`、`tts-`/`speech-`、`whisper`/`transcribe`）。`NotCapable { available_capabilities }` 直连 501 `unsupported_endpoint` 并列出可用能力，模型路由记 `unsupported_endpoint` 跳过。直连 `/plugin/<provider_id>/...` 找不到插件 provider 返回 404 `plugin_provider_not_found`（聊天直连既有行为是 502 `plugin_provider_unavailable`）；插件运行时缺失 503 `plugin_runtime_missing`；端点解析失败 502 `plugin_provider_unavailable`。
- `/plugin/model-router` 的 8 种模型路由类型（`chat` / `embedding` / `rerank` / `image` / `video` / `audio` / `systemone` / `decisions`，别名 `system_one` / `image_generation` / `video_generation` 归一）中，非 `chat` 类型由 `forward_non_chat_model_router` 处理：target 可为自定义渠道或插件渠道，按同一套 API Key 渠道权限过滤、优先级/权重/粘性/冷却选路与失败 failover；插件 target 的 `NotCapable` 记 `unsupported_endpoint` 跳过、`DecideUnsaid` 记 `invalid_request` 跳过、解析/宿主发送失败记 `channel_resolve_failed` 或作为上游失败继续，支持与自定义渠道混合 failover；全部 target 无能力时返回 501 `unsupported_endpoint`（附 available capabilities）。

**请求/响应适配与 multipart**

- 同协议直通保留原 JSON 字段，仅改写 `model` 并应用渠道的 `headerOverrides` / 代理 / 多 Key 轮换；multipart 同协议直通使用 `runtime/multipart.rs::rewrite_multipart_text_field` 字节级无损改写文本字段，不解码、不重编码二进制 part。
- 图像编辑、音频转写/翻译等 OpenAI multipart 请求解析文本字段与文件 part（`MultipartPart` 携带 `name` / `filename` / `content_type` / byte range）。OpenAI Video → 豆包 Seedance Video（`build_video_upstream_body`）：
  - OpenAI `prompt` 或 JSON/multipart 中的文本 content → Seedance `content: [{ type: "text", text }]`，参考图 URL / data URL（multipart 文件转 `data:<media>;base64,...`，缺 content-type 按魔数识别）追加 `image_url` item（`role: "first_frame"`）。
  - `seconds` / `duration` → 整数 `duration`；透传 `ratio`、`resolution`、`frames`、`seed`、`generate_audio`、`camera_fixed`、`watermark`、`draft`、`service_tier`、`execution_expires_after`；未显式给 `ratio` / `resolution` 但有 `size` 时按映射表转换（`1280x720`→16:9+720p、`720x1280`→9:16+720p、`1920x1080`→16:9+1080p、`1080x1920`→9:16+1080p、`1024x1024` / `720x720`→1:1+720p、`1080x1080`→1:1+1080p、`640x480`→4:3+480p、`480x640`→3:4+480p）。
  - Seedance 创建响应 `{id}` → OpenAI `{id, object: "video", model, status: "queued", created_at}`。
- 豆包 Seedance → OpenAI：`content[]` 中文本 item 用 `\n` 拼接为 `prompt`，首个 `image_url` 回填参考图字段，`duration` → 秒数，`ratio` + `resolution` 反查 `size`；OpenAI 响应的 `id` 直接作为 Seedance 创建响应 `{id}`。Seedance 入站仅接受 JSON，并校验 `model` 与非空 `content` 数组；OpenAI 入站支持 JSON 与 multipart。
- 视频任务 GET 跨协议互转状态、`video_url` 与 `usage`：OpenAI `queued` / `in_progress` / `completed` / `failed` ↔ Seedance `queued` / `running` / `succeeded` / `failed` / `cancelled`（空或 pending → `queued`，cancelled 保持 `cancelled`）；`usage` 只保留 `completion_tokens` / `total_tokens`。同协议 GET 原样返回上游 JSON（校验可解析）。
- 视频任务 DELETE 上游 2xx 后删除本地记录：OpenAI 入站返回 200 `{id, object: "video.deleted", deleted: true}`，Seedance 入站返回 204 无正文。
- 自定义渠道 `baseUrl` / `path`（含 `{model}` 展开与 base URL 版本段去重）在非对话路径继续生效；视频任务单条 URL 使用 `build_video_task_url`：`custom_path` 含 `{id}` 时替换为编码后的上游任务 id，否则末尾追加 `/{id}`；未配置 path 时基于 `default_non_chat_path(Video)` 追加 `/{id}`（并做版本段去重）。
- **Decisions ↔ System One 双向桥接**（`runtime/decisions_bridge.rs`，纯 JSON 转换，无 I/O 与全局状态）：
  - `/v1/decisions` 入站解析后用 `is_system_one_shaped_body` 判定形状（无 `input`，且存在 `state` 或对象型 `questions`）：System One 形状直接按 `SystemOne` / `TypesafeSystemOne` 路由直通，不再经过 Decisions 转换；普通 Decisions 请求在目标端点仅 `typesafe-systemone` 时经 `decisions_to_system_one_request(&json, upstream_model, supports_systemone_images)` 转换为 System One 请求（`model` 强制为上游模型 id；`input` → `state`，`questions` → `questions` 的 `predicate` / `choice` / `score` 结构）。无对应物的字段（如 `temperature`、工具调用及输出、图片在目标不支持时、`instructions` 中的图片）明确报错并本地返回 400 `invalid_request`，绝不静默丢弃；仅 `prompt_cache_key` / `prompt_cache_options` / `safety_identifier` 视为无效应提示不发。上游 2xx 响应先经 `adapt_systemone_body` 解包 Cloudflare `{success, result}`（System One 错误 envelope 视为失败），再用 `system_one_to_decisions_response` 转回 Decisions 形状（`predicate` / `choice` / `score`、`usage` 归一）；解包或解析失败返回 502 `decisions_upstream_error`。
  - `/v1/systemone` 目标端点仅 `openai-decisions` 时经 `system_one_to_decisions_request(&json)` 转换为 Decisions 请求（失败本地 400 `invalid_request`），2xx 响应经 `decisions_to_system_one_response(body, keys)` 转回 System One 形状（失败 502 `systemone_upstream_error`）。同协议端点（Decisions → `openai-decisions`、SystemOne → `typesafe-systemone`）保持原 JSON 直通、仅改写 `model`。
  - 仅 `openai-chat` 端点的渠道对 Decisions / SystemOne 两种请求仍返回 501 `unsupported_endpoint`；模型路由可在 `openai-decisions` 与 `typesafe-systemone` target 间跨协议 failover 并逐次桥接请求/响应。
- **`@ai-sdk/google` Gemini `generateContent` 生图/改图**（`runtime/gemini_image.rs`）：插件渠道中模型有效 `npm` 为 `@ai-sdk/google` 且模型名不含 `imagen` 时，图像生成/编辑走 `PluginNonChatTransport::GeminiGenerateContentImage`。`stream: true` 本地返回 400 `invalid_request`；生成请求用 `parse_openai_image_generation_input`，编辑请求按入站 JSON / multipart 分别用 `parse_openai_image_edit_json_input` / `parse_openai_image_edit_multipart_input`（解析失败本地 400）；`build_gemini_generate_content_body` 构造 Gemini `generateContent` 请求体（按 `size` 映射 10 种 aspect ratio、`quality` 映射、`n` clamp 到 `1..=10`），按 `input.n` 循环向 `build_gemini_image_target_url(base_url, upstream_model_id)`（`models/{model}:generateContent`）发送 JSON（每次经宿主 `send_via_plugin_host_with_account_check`，后续请求沿用上次实际账号）。每次 2xx 响应由 `parse_gemini_image_response(content_type, bytes)` 兼容解析 JSON 与 SSE 中的图片 part（失败 502 `invalid_upstream_response`），非 2xx 上游状态/头/错误体原样透传；全部完成后 `build_openai_images_response` 输出 OpenAI Images JSON（`created` / `data[]`），并从上游 `usageMetadata` 提取 `input_tokens` / `output_tokens` 写入网关统计与 JSONL 观测日志。

**插件渠道接入边界**

- 插件非对话发送：选定账号后经 `resolve_plugin_provider_endpoint_for_account` 解析 `base_url`（优先级 loader.baseURL > model.url > row.api > `https://plugin.invalid`）与 `npm`。`StandardOpenAiCompat` 路径根据目标协议默认路径剥离前导 `/v1` 后拼到 `base_url.trim_end_matches('/')`（base 为 `.../v1` + `/embeddings` → `.../v1/embeddings`，`.../v2` + `/embeddings` → `.../v2/embeddings`；视频单条拼 `/videos/{upstream_task_id}`），保留 base 自带版本段与 query 并合并入站请求 query，不二次追加 `/v1`，末段已相同则不重复追加；`agy://...` 等虚拟 scheme 与 `https://plugin.invalid` 占位 URL 正常构造但跳过节流防回环校验，仅真实 HTTP(S) 非占位 URL 做 `ensure_not_self_loopback`（本机网关端口仍拦截）。
- 账号与请求：初始账号由 `select_plugin_account_with_session` 按渠道账号策略、配额降权与会话选号，随后经 `send_via_plugin_host_with_account_check` 发送并执行多账号 401 reload / 429 自动切号、三级代理解析与 session/caller 透传。转发给插件宿主的请求头只含 `Content-Type`（multipart 保留原始 boundary）、`Accept`、6 个会话头（`x-magpie-session`、`x-claude-code-session-id`、`x-session-id`、`session_id`、`x-openai-conversation-id`、`conversation-id`）和 `x-magpie-caller-*`；绝不携带 API Key / Authorization（由插件宿主按账号注入）。响应 `PluginFetchReply.account` 是实际服务账号（可能已切号），写入 `DebugHttpResponse.plugin_account`：用于填充 `onUsage` 中间件钩子行的 `providerAccount`，并在视频创建成功时写入 `VideoTaskRecord.account_key` 以锁定后续 `GET`/`DELETE` 的服务账号；`DebugHttpRequest` 没有 `metadata` 字段，SQLite `proxy_request_logs` 摘要与 JSONL 请求详情也没有账号列。
- 响应与流式：非流式响应按超时与 `MAX_DECOMPRESSED_BODY_BYTES` 收集完整字节（Bun 已解码 content-encoding，不再解压），与自定义渠道共用 `shape_non_chat_buffered_response` / `non_chat_status_error_response`；2xx 流式请求（TTS `stream_format: "audio"` 二进制或 `"sse"`、Image / STT `stream: true`）直接把 `PluginFetchReply.body`（与 `DebugBodyStream` 同型）交给 `build_non_chat_streaming_response` / `write_streaming_body`，保持 `is_streaming=true`、`stream_outcome=completed` 与二进制/multipart 观测脱敏。
- 视频任务：插件创建视频成功且响应含 `id` 时由 `record_video_task_from_response` 写入 `channel_id = provider_id`、`account_key = Some(PluginFetchReply.account)` 等记录；`GET`/`DELETE` 读到插件渠道任务后按 `task.account_key` 构造 `PluginProviderRef { account_key: Some(pinned), account_strategy: Single }` 固定账号、绝不轮换（空值沿用渠道 AutoRotate），保留全部归属校验（跨 API Key 404、渠道权限 403、单渠道直连不匹配 404）。

**视频任务持久化与归属**

- 视频创建成功后从上游响应 `id` 写入 `plugin_entity` / `video_task`（`PluginEntityKind::VideoTask`，`as_str = "video_task"`，零 schema 迁移；实现 `runtime/video_tasks.rs`）；字段包括 `task_id`（主键，默认即上游任务 id）、`channel_id`（自定义渠道或插件渠道 provider id）、`endpoint_format`（`openai-video` / `seedance-video`）、`upstream_task_id`、`requested_model`、`upstream_model`、`api_key_id`、`account_key`（插件创建任务的服务账号，自定义渠道与旧记录为 `None`）、`created_at`（RFC3339）。写入口只接受 HTTP 2xx 响应（4xx/5xx 错误体即使带顶层 `id` 也不记录幽灵任务）；每次写入顺带惰性清理 `created_at` 超过 7 天的记录；任务状态不缓存，始终向原渠道上游查询。
- `GET` / `DELETE` 单条任务由 `route_video_task_request` 前置分派：记录不存在 → 404 `video_task_not_found`；携带 `AuthenticatedApiKey` 时先要求 `task.api_key_id == Some(key.id)`（不匹配同样 404），再校验 key 仍允许访问 `task.channel_id`（否则 403 `api_key_channel_forbidden`）；非 `model-router` 的单渠道直连要求 `task.channel_id == provider_id`（否则 404）。查询/删除按记录中的 `channel_id` + `endpoint_format` 解析原渠道视频端点：自定义渠道复用 `send_non_chat_upstream_request` 的多 Key 轮换（401/429 冷却）、代理、`header_overrides` 与防回环校验；插件渠道按 `resolve_plugin_non_chat_target(Video)` 与 `task.account_key` 固定账号（Single+pin，不轮换）经宿主发送 `GET`/`DELETE {base_url}/videos/{upstream_task_id}`，并保留 `DELETE` 2xx 删除本地记录、OpenAI 200 `video.deleted` / Seedance 204 响应契约。

**二进制流终态与观测脱敏**

- `runtime/http_io.rs` 的 `normalized_media_type` / `response_is_binary` 识别音频、图片、视频等二进制响应：二进制流跳过 SSE/文本解析、首 token 探针与 body snapshot；非 SSE 流的终态由 `classify_non_sse_stream_outcome` 依据写入结果、idle 超时与上游流错误判定。
- `runtime/observability.rs` 对 `multipart/form-data` 请求体只写 `[multipart body omitted: content_type=..., bytes=...]`，对二进制响应体只写 `[binary body omitted: content_type=..., bytes=...]`（未知类型写 `content_type=unknown`）；二进制原字节与 multipart 原文不得进入请求详情或日志。

## 4. Provider target protocol

provider 读取在 `runtime/providers.rs`。`load_candidate_providers*()` 从对应 CLI provider 表加载记录，跳过 disabled provider 和 `category=official` provider，然后构造 `UpstreamProvider`。

`UpstreamProvider.target_protocol` 的来源按 CLI 分开：

| CLI | 优先级 | fallback |
|---|---|---|
| Claude | `gatewayProfile` 解析出的 effective `apiFormat` -> legacy `data.meta.api_format/apiFormat` -> `settings_config.api_format/apiFormat` -> `openrouter_compat_mode=true` | `AnthropicMessages` |
| Codex | `gatewayProfile` 解析出的 effective `apiFormat` -> legacy `data.meta.api_format/apiFormat` -> `settings_config.api_format/apiFormat` -> `config.toml` 的 `wire_api` / `api_format` -> base URL 是否是 `/chat/completions` | 非 Chat URL 默认 `OpenAiResponses` |
| Grok | effective `apiFormat` -> selected model `api_backend` | `OpenAiChat` |
| Kimi | effective `apiFormat`（`meta.api_format`） | `OpenAiChat` |
| Gemini | `gatewayProfile` 解析出的 effective `apiFormat` -> legacy `data.meta.api_format/apiFormat` -> `settings_config.api_format/apiFormat` | `GeminiNative` |

`UpstreamProvider.target_protocol`（`runtime/providers.rs`）按上表解析 Grok 等 CLI 的上游目标协议。

`provider_protocol.rs::provider_needs_gateway_proxy()` 使用另一条判定链判断“普通 apply 是否需要 Gateway 接管”：官方订阅 provider 不参与代理；非官方 provider 如果 target protocol 与 CLI native protocol 不一致，就需要网关代理。Grok 有特例：只有 `GeminiNative` target 才强制需要 gateway proxy，其它 target 不一律等同通用规则。

Copilot 是一个 runtime 特例：`effective_upstream_provider_for_request()` 会根据本次模型名把 Copilot provider 的 effective target protocol 动态切到 `OpenAiResponses` 或 `OpenAiChat`。这只影响本次请求，不改 provider 记录。Grok CLI 本身的入站协议固定为 OpenAI Responses；Grok provider 仍可通过 profile 选择其它上游 target，因此不能把 Grok CLI 路由和 xAI provider 方言混为一谈。

## 5. ConversionRoute 决策

跨工具供应商分享由 `coding/deeplink` 适配配置字段，保持上游实际 `apiFormat`，不在分享层实现请求或 SSE 转换。导入目标的 native protocol 不匹配时，预览提示需要 Gateway；数据库记录保存对应 meta，启用后继续走本节的统一转换链路。内置 profile 只映射同一 profile/协议的目标 endpoint 引用，协议、SDK 地址和持久化边界见 [`deep-link-import.md`](deep-link-import.md)。

`runtime/upstream.rs::conversion_route()` 的逻辑非常窄：

```rust
(source_protocol != provider.target_protocol).then_some(ConversionRoute::new(
    source_protocol,
    provider.target_protocol,
))
```

也就是说：

- source 与 target 相同：无结构转换。
- source 与 target 不同：请求 body 按 source -> target 转换，响应 body/SSE 按 target -> source 转回。
- route 的 reverse 只用于响应：`response_conversion_route = conversion_route.map(ConversionRoute::reverse)`。

OpenAI Responses `/responses/compact` 是例外边界：它不进入普通 4×4 聊天转换矩阵，也不新增 `AiProtocol`。runtime 的 `CodexResponsesCompactCompat` 单独识别 Codex compact endpoint：OpenAI Responses target 保持原 compact path；OpenAI Chat、Anthropic Messages、Gemini Native target 通过 compact 专项 facade 转换请求，并把上游响应转回 `response.compaction`。显式 streaming compact 请求仍在发送上游前拒绝。

Codex remote compaction **v2** 是同一能力的第二代协议，由 runtime 的 `RemoteCompactionCompat`（`runtime/compat/codex_remote_compaction.rs`）处理，同样不进转换矩阵。它不用独立 endpoint，而是在普通 `/responses` 请求（WS 则是普通 `response.create` 帧）的 `input[]` 末尾追加 `{"type":"compaction_trigger"}`，要求响应恰好含一个 `{"type":"compaction","encrypted_content":"..."}` output item，随后跟 `response.completed`。两者的识别边界刻意互斥：v2 只认 `compaction_trigger`，legacy 端点继续归 `CodexResponsesCompactCompat`，否则同一请求会被改写两次。摘要以 AES-256-GCM 封进 `encrypted_content`（自识别前缀），Gateway 在后续轮次解回可读上下文，因此不需要跨请求状态。`x-codex-turn-metadata.request_kind == "compaction"` **不是** v2 信号——本地 checkpoint 压缩也带该元数据，其响应必须保持普通 assistant 摘要。

## 6. 请求转换链路

主入口是 `runtime/upstream.rs::send_upstream_request()`。每次 provider attempt 大致按这个顺序构造上游请求：

1. 计算 effective provider 和 effective upstream model。
2. 从 route 推导 source protocol。
3. 如果 source 与 provider target 不同，创建 `ConversionRoute`。
4. 调 `build_upstream_body_for_provider()` 构造最终上游 body。
5. 调 `build_upstream_headers()` 构造上游 header/auth。
6. 调 `upstream_forwarded_path()` 和 `build_provider_target_url()` 构造上游 URL。
7. 发出上游请求。

`build_upstream_body_for_provider()` 是请求 body 的核心流水线，当前顺序如下：

```mermaid
flowchart TD
  A[原始 request.body] --> B[serde_json parse]
  B --> C[构造 Pipeline]
  C --> D[run_inbound_request]
  D --> E{OpenAiResponses -> Chat/Anthropic?}
  E -- 是 --> F[CodexHistoryStore enrich<br/>补回前序 call item]
  E -- 否 --> G[跳过 CodexHistoryStore]
  F --> H[lossy 检测和策略执行]
  G --> H
  H --> I[模型名 / stream 标记 / thinking retry 清理]
  I --> J{需要协议转换?}
  J -- 否 --> K[rewritten_body]
  J -- 是 --> L[convert_request_body_with_context]
  L --> M[ConversionContext]
  K --> N[target side store / prompt_cache_key fallback]
  M --> N
  N --> O[run_outbound_body provider compat]
  O --> P[Anthropic cache injection 可选]
  P --> Q[最终 upstream_body]
```

关键细节：

- 入站 middleware 在协议转换前运行。目前包括 `BillingHeaderCchMiddleware`，它会从 Claude Code billing header 文本里剥离动态 `cch=...` 并放入 `PipelineContext`。
- `CodexHistoryStore` enrich 主要在 `OpenAiResponses -> OpenAiChat` 和 `OpenAiResponses -> AnthropicMessages` 请求转换前运行，用于补回 Codex follow-up 请求缺失的前序 function/custom tool call item。Chat target 需要前序 assistant `tool_calls`，Anthropic target 需要前序 assistant `tool_use`；二者都可以先在源 Responses body 中补回 call item，再交给 transformer 转成目标协议形态。`/responses/compact` 的 Chat fallback 路径也会消费该 store。
- 有损检测在转换前运行，调用 `transformer::check_lossy_conversion(route, value)`。默认只返回 warnings；只有 `ProxyGatewaySettings.lossy_rejection_enabled=true` 且请求没有 `X-Allow-Lossy: true` 时才返回本地 400。除 source-only 字段外，检测还覆盖目标协议能力缺口：Responses target 不支持 `stop`（源 Chat/Responses `/stop`、Anthropic `/stop_sequences`、Gemini `/generationConfig/stopSequences` 非空时报告丢弃）；Anthropic target 无 JSON response_format 等价物（源 Chat `/response_format`、Responses `/text/format`、Gemini schema 被报告丢弃）；Gemini target 的 `stopSequences` 上限为 5（超出数量报告丢弃）。
- runtime 在转换前改写源 body 的 `model` 字段为 provider 映射后的上游模型，并剥离 `[1M]` / `[1m]` 上下文标记。Gemini source 如果 body 没有 `model`，转换前会补一个。
- Gemini source 的 stream route 转到非 Gemini target 时，runtime 会在 body 里写 `stream=true`。
- `strip_thinking_for_retry` 只用于 thinking/signature 兼容 4xx 后的重试，不是正常转换前的默认行为。
- 真正结构转换只发生在 `convert_request_body_with_context()`。转 Anthropic target 时，`reasoning_effort` 写成哪种 thinking 形态由 transformer 按目标模型分代决定（issue #437）：4.5 及更早只接受 `thinking.type=enabled` + `budget_tokens`，4.6+ 必须用 `thinking.type=adaptive` + `output_config.effort`。分档用旧模型白名单实现（`shared/thinking_config.rs::LEGACY_THINKING_BUDGET_MODEL_MARKERS`），未列出的**含 `claude` 的** id（含未来新模型）默认按 adaptive 处理；不含 `claude` 的 id（DeepSeek/GLM/Kimi/MiMo 等 Anthropic 兼容中转）继续用旧式 budget。Anthropic 出站开启 thinking（`Budget`/`Adaptive`）时自动剥离 `temperature`/`top_p`（`Disabled`/`EffortOnly` 照常透传）；无签名 reasoning 剥离与无签名工具历史关闭 thinking 的降级门控仅对 Claude 模型（`is_claude_model_id`）生效，非 Claude `/anthropic` 中转保留无签名 thinking 块且不关闭 thinking，且绝不把 `EffortOnly` 改写成 `Disabled`；出站 `messages` 会合并相邻同 role 消息（`user` 保持 `tool_result` 在文本/图片前、`assistant` 保持 `thinking`/`redacted_thinking` 在前）并裁剪末尾 assistant 文本块的尾随空白。
- Chat/Responses 入站的字符串 `stop` 进入 IR 后是 `Stop::String`；Anthropic 的 `stop_sequences` 只接受数组，因此 Anthropic outbound 用 `shared::stop_to_anthropic_value` 把单值包装成单元素数组（多值仍输出数组，缺省不写字段）。标量 `stop_to_value` 只用于 OpenAI Chat 目标；**OpenAI Responses target 协议没有 `stop` 字段，出站任何来源都不得写 `stop`**，源 stop 非空时由 lossy 检测报告丢弃。回归见 `chat_string_stop_becomes_anthropic_stop_sequences_array` 与 `responses_target_never_writes_stop_for_any_source`。
- Gemini `responseSchema` 是 Gemini/OpenAPI 方言，转 OpenAI Chat/Responses 前必须归一化为标准 JSON Schema：递归小写化 `type`、把 `nullable:true` 展开为 `type` 数组追加 `"null"`（标量类型转 `[type,"null"]`）并删除 `nullable`、删除 Gemini-only `propertyOrdering`；递归不进入 `default` / `example` / `enum` / `const` 字面值。`responseJsonSchema` 已是标准 JSON Schema，原样保留。两者统一使用稳定 `name: "gemini_response"`，Chat/Responses outbound 原样透传。回归 `gemini_response_schema_is_normalized_for_chat_and_responses`、`gemini_response_json_schema_is_kept_as_standard_json_schema`。
- Gemini 非流响应转换时，`responseId` / `modelVersion` 为空或纯空白就省略字段，不输出空字符串；流式路径 `modelVersion` 为空时同样省略，缺失显式 Start 时 `responseId` 兜底 `gemini_gateway`。回归 `gemini_response_omits_empty_response_id_and_model_version`。
- Anthropic 入站 `output_config.effort` 的 Claude 五档 `low/medium/high/xhigh/max` 原样映射到 IR `reasoning_effort`（issue #452）：`xhigh` 即 Claude Desktop 的 “Extra”，`extra_high` 是其别名，`max` 不再降级为 `xhigh`。无 effort 时 `thinking.type=adaptive` 仍映射 `xhigh`，`enabled + budget_tokens` 继续走 `shared/thinking_config.rs::budget_tokens_to_reasoning_effort` 阈值。
- 转换后如果 target 是 Gemini，runtime 可能用 `GeminiShadowStore` 回放上一轮带 `thoughtSignature` 的 model functionCall。
- 转换后如果 target 是 OpenAI Responses，runtime 可能补 `prompt_cache_key` fallback。
- 转换后统一跑 outbound provider pipeline，包括 provider body 兼容、billing CCH 回填、显式 `defaultMaxTokens` 限制。
- target 是 Anthropic 且 `cache_injection_enabled=true` 时，最后注入 `cache_control`：保留客户端已有断点，按 4 断点上限补齐缺失的 tools/system 尾；客户端没有 message 断点时，标最新可缓存消息，长对话（`messages.len() >= 4`）再标倒数第 2 条 `user` 消息（cc-switch `b9263a80`），不使用距末尾固定窗口锚点。
- `PreparedUpstreamBody` 持有本次 attempt 的 `ConversionContext`、request-scoped `Pipeline` / `PipelineContext`、`lossy_warnings` 和 xAI namespace restore map；这些状态必须跨越“上游请求 -> 客户端响应”存活，不能在响应阶段重新构造空 context。
- client-facing JSON 响应使用同一 pipeline 的 `run_outbound_response()`，SSE 使用 `run_outbound_stream()`，两者都按 middleware 逆序执行。当前 production pipeline 的 hook 是 `on_inbound_request`、`on_outbound_body`、`on_stream_chunk`、`on_outbound_response`、`on_outbound_stream`、`on_error`；stock reverse middleware 主要用于 Claude billing CCH 回填，provider body compat 仍只运行在上游 outbound body，不应反向套到客户端响应。
- lossy warning 是 runtime request preparation 的策略结果，只由 `PreparedUpstreamBody.lossy_warnings` 携带并写入 `X-Transformer-Lossy`；它不属于 `ConversionContext` 或 `PipelineContext`。

## 7. Transformer 内核

公开入口在 `transformer/mod.rs`：

- `convert_request_body()` / `convert_request_body_with_context()` / `convert_request_value()`
- `convert_response_body()` / `convert_response_body_with_context()` / `convert_response_value()`
- `convert_error_response_body()`
- `convert_sse_stream()` / `convert_sse_stream_with_context()`
- `convert_responses_compact_*` compact facade（仅 compact 端点；不进普通 4×4 矩阵）
- `check_lossy_conversion()`

转换内核在 `transformer/kernel.rs`，采用统一中间模型：

```mermaid
flowchart LR
  SourceJSON[source JSON] --> Inbound[source InboundTransformer.request_to_llm]
  Inbound --> IR[llm::Request]
  IR --> Outbound[target OutboundTransformer.request_from_llm]
  Outbound --> TargetJSON[target JSON]

  SourceResp[source response JSON] --> RespOut[source OutboundTransformer.response_to_llm]
  RespOut --> RespIR[llm::Response]
  RespIR --> RespIn[target InboundTransformer.response_from_llm]
  RespIn --> TargetResp[target response JSON]
```

这里的 trait 命名含义是：

- `InboundTransformer`：把某协议的 request 转成 LLM IR；或把 LLM response 写回该协议。
- `OutboundTransformer`：把 LLM request 写成某协议；或把某协议 response 转成 LLM IR。

请求转换代码路径：

1. `serde_json::from_slice::<Value>()`
2. `inbound_transformer(route.source).request_to_llm(value)`
3. `outbound_transformer(route.target).request_from_llm(request)`
4. `serde_json::to_vec()`

响应转换代码路径：

1. `serde_json::from_slice::<Value>()`
2. `outbound_transformer(route.source).response_to_llm(value)`
3. `inbound_transformer(route.target).response_from_llm(response)`
4. `serde_json::to_vec()`

错误响应转换更保守：JSON parse 失败或序列化失败时返回原始 body；parse 成功时先 `error_to_llm()`，再 `error_from_llm()`。

## 8. LLM IR

IR 定义在 `transformer/llm/model.rs` 和 `transformer/llm/tools.rs`。它不是数据库模型，也不是对外 API；只是转换过程内部的协议中间层。

`llm::Request` 主要承载：

- `messages`
- `model`
- token 上限：`max_tokens`、`max_completion_tokens`
- reasoning：`reasoning_effort`
- 采样参数：`temperature`、`top_p`、penalty、seed
- OpenAI 兼容参数：`service_tier`、`logprobs`、`top_logprobs`、`logit_bias`、`verbosity`、`user`
- `stop`
- `stream` / `stream_options`
- `tools` / `tool_choice` / `parallel_tool_calls`
- `response_format`
- `previous_response_id`
- `prompt_cache_key`
- `metadata`
- `extra_body`
- `request_type` / `api_format`
- `transformer_metadata`

`llm::Message` 主要承载：

- `role`
- text/parts content
- image/document content
- tool call / tool result
- `reasoning_content` / `reasoning`
- provider-local `reasoning_signature`
- Anthropic `redacted_reasoning_content`
- `cache_control`
- `annotations`
- `transformer_metadata`

`llm::Response` 主要承载：

- `id`、`object`、`created`、`model`
- `choices`
- `previous_response_id`
- `usage`
- normalized error
- `transformer_metadata`

IR 通过 `transformer_metadata` 保留少量 provider-local roundtrip 信息，但不做跨请求持久化。跨请求补全状态属于 runtime side stores。

### 8.1 Responses request-scoped raw 保真

OpenAI Responses request 中不能完整结构化表达的 raw-only `input[]` item、`tools[]` item 和复杂 `tool_choice` 使用 `transformer_metadata` sidecar 保存，并且只在当前 request/response 转换链路中使用：

- raw tool fragment 按原 index 合并回 Responses target。raw input fragment 还要记录所在的 IR message 边界，出站时根据实际输出 item 数重算 index；assistant/commentary/reasoning 归并会减少 item 数，直接复用旧 wire index 会把 raw item 移进下一工具批次。不能把 raw item 降级成空 message 或提升为跨请求 store。
- 只要原请求存在 raw tool fragment，就必须保存 `openai_responses_tool_signatures`；原 structured tool 集合为空时也要保存空数组 `[]`。
- 同时写入 `openai_responses_tool_signatures_complete=true`，明确区分“原 structured 集合确实为空”和“没有完整性证据”。
- merge 前重新计算当前 structured tool signatures，并要求数量、顺序和每项 `type:name` 完全一致。
- sidecar 缺失、类型异常、complete marker 缺失或非 `true`，以及任一 `function` / `custom` tool 缺少非空 name 时，全部 raw tool fragment fail-closed，只保留当前 structured tools。
- 完整匹配后才执行 raw/structured signature collision 过滤，避免 raw fragment 覆盖中间步骤已经修改过的工具身份。

### 8.2 Responses reasoning 与终态

- 连续 reasoning item 先合并，再尝试 forward merge 到紧随其后的 assistant tool/message item。
- 非流 Responses response output 中的多个 `reasoning` item 也必须按出现顺序累积 summary 文本；最后一个有效 `encrypted_content` 仍作为当前 reasoning signature，不能让后续 item 覆盖此前文本。
- trailing reasoning 只能挂回当前 user turn 内最近的 assistant；遇到 user boundary 必须重置归属。当前轮没有 assistant 时保留 standalone assistant reasoning，不能丢弃或挂到更早轮次。
- 非流 Responses `status="incomplete"` 映射为 LLM `finish_reason="length"`。
- OpenAI Responses `reasoning` item 经 Anthropic `thinking.signature` / `redacted_thinking.data` 跨协议往返时使用版本化信封 `ai-toolbox.openai-reasoning.v1:`（`transformer/shared/signature.rs`），IR metadata key 为 `openai_responses_reasoning_item`；信封白名单只保留 `type` / `id` / `summary` / `content` / `encrypted_content`，编码与解码都剥离 `status` 等输出专用字段；非空 `encrypted_content` 存在时丢弃明文 `content`，无密文时保留 DeepSeek 明文 `content`。损坏的信封在 Anthropic 入站安全丢弃，绝不写入 `reasoning_signature` / `redacted_reasoning_content`；该前缀不是原生签名（签名 provider 识别为 `Unknown`，Anthropic/Gemini/Responses 签名解码均拒绝），真实 Anthropic 或 Gemini 上游看不到信封或密文，只有 Responses 出站优先恢复信封。由信封恢复出的 assistant `reasoning` item 仅在同一 assistant 还输出 message 内容或 tool call 时回放，否则按孤立 reasoning 丢弃；DeepSeek Responses 目标另有 runtime 兜底把无信封、无 `content`/密文的 summary-only reasoning 项转为 `content: [{"type":"reasoning_text",...}]`（见 `docs/gateway-provider-compatibility.md` §5.3）。回归：`responses_reasoning_item_envelope_stays_out_of_native_signatures`、`corrupted_responses_reasoning_envelope_is_dropped_not_replayed_as_signature`、`openai_reasoning_envelope_history_is_hidden_from_anthropic_and_gemini_upstreams`、`responses_encrypted_reasoning_roundtrips_through_anthropic_json_and_sse`、`responses_encrypted_only_reasoning_roundtrips_through_anthropic_json_and_sse`、`responses_request_drops_orphan_reasoning_from_reasoning_only_assistant_history`。
- 非流 Responses `status="cancelled"` / `"canceled"` 映射为 `finish_reason="cancelled"`；反向输出统一使用 Responses `status="canceled"`，不能退化为 `completed`。
- `failed` / `error`、`incomplete` / `length`、`cancelled` / `canceled` 是三条独立映射，不允许用默认 completed/stop 分支相互覆盖。

### 8.3 Tool-result 图片媒体

工具结果媒体不是新的协议或新的跨请求状态，而是一次 request conversion 中对统一 `MessageContent` 的目标协议投影。当前 AI Toolbox 只吸收图片路径；`llm::MessageContentPart` 虽然还承载 document，但没有完整的 file/audio tool-result IR，因此不能把 cc-switch 的 file/audio 扩展写成当前已支持能力。

共享识别入口是 `transformer/shared/tool_media.rs`：

- 识别统一 IR 中的 `image_url` / `input_image`、Anthropic `image`，以及 MCP/Responses alternate 的 `{type:"image", mimeType, data}`；
- 在最大递归深度内读取 JSON 字符串和对象的 `content`，只在确认找到图片后才重写原工具结果；
- 结构化图片 block 支持带 `data:image/...;base64,` 头且 payload 非空的 data URL 和 HTTP(S) URL；若整个 tool result 只是一个 image data URL 字符串，仅在长度至少 8 KiB 时识别为媒体，短示例或普通文本保持原样；Gemini 的 Inline scope 只接受前述非空 image data URL，远程或 malformed data URL 保留旧 function-response 表示；
- 图片被移出工具文本后，不复制 `cache_control`、`prompt_cache_breakpoint` 等工具结果缓存元数据；媒体路径中残留的大 data/base64 字符串才做有界替换，普通长 OCR/日志文本保留；
- 没有图片时返回 `None`，调用方继续原有 converter，保证旧文本/JSON 表示不因共享 helper 被重序列化。

按 target protocol 的写法：

| target | 工具结果图片位置 | 当前实现 |
|---|---|---|
| OpenAI Chat | 工具消息保留清理后的文本；同一连续工具结果批次之后追加一个 synthetic `role:"user"`，其中用 `image_url` 承载图片 | `openai/chat.rs::llm_messages_to_chat` |
| OpenAI Responses | `function_call_output.output[]` / `custom_tool_call_output.output[]` 中写 `input_text` 和 `input_image` | `openai/responses/shared.rs::responses_tool_output_with_media` |
| Anthropic Messages | `tool_result.content[]` 中写文本 block 和原生 `image` block | `anthropic/outbound.rs::tool_result_content_to_anthropic` |
| Gemini 2.x | `functionResponse` 后在同一 user content 追加 marker 与 `inlineData` | `gemini/convert.rs::llm_tool_message_to_gemini_content` |
| Gemini 3.x | `functionResponse.parts[].inlineData`，不再额外生成顶层媒体 part | 同上，按目标 model 分支 |

Anthropic tool-result 入站如果包含标准 parser 不认识的 block，必须先保留原始数组为 JSON 文本，再让共享识别入口处理 MCP/Responses alternate 形态；不能在 inbound 阶段静默丢失。该规则只对转换路径生效，同协议直通仍由 runtime 保持原始 wire body。

Gemini Native 入站同一个 `content.parts` 可以包含多个并行 `functionResponse`。请求转换必须按每个 `functionResponse` 拆成独立 tool message，并把紧随其后的 Gemini 2.x marker/顶层媒体归到前一个工具结果；不能用单个临时变量覆盖后只保留最后一个。

### 8.4 Responses 并行工具调用与 assistant turn（issue #352）

Responses 的每个 `function_call` / `custom_tool_call` 是独立 input item，同一 assistant turn 还可以在调用前、中、后穿插 commentary 和 reasoning。`openai/responses/shared.rs::append_responses_input_to_messages` 必须把连续 assistant item 归入同一个 IR message，保留全部文本、reasoning、refusal 和调用；Chat 出站才能得到 `assistant(content, tool_calls=[A,B]) -> tool(A) -> tool(B)`。逐 item 输出 assistant，即使所有结果和 ID 仍在，也会使严格 Chat 上游在结果到达前看到新 assistant，报缺少工具结果。工具之后才出现文本的上游 SSE 及 `response.output_item.done` 历史同样走此规则。

- 同名调用按各自原始 `call_id` 保留，不按工具名去重或重编号；批次内 index 按出现顺序递增，新批次从零开始。function/custom 混合与经过 Codex context 展平的 namespace/tool search 都消费同一入站归并。
- reasoning 和 assistant commentary 不切断工具批次；前置、调用间和尾部 reasoning 按既有归属规则合并一次，保留 signature/context。tool output、非 assistant 消息、独立输入、raw-only item 和 compaction 结束当前 turn，不能跨这些边界把不同轮次拼在一起。raw input 的恢复位置见 §8.1。
- 工具结果保留正文，带 ID 的结果逆序仍按 ID 配对，不合成缺失结果。Gemini 出站需要移除 ID 时先恢复调用顺序，见 §8.5。关闭 `parallel_tool_calls` 只影响后续生成，不能据此破坏历史批次。图片继续在整批 tool results 之后由 Chat writer 输出 synthetic user 媒体消息。
- 归并属于纯 transformer 的 Responses 入站语义，供 Chat/Anthropic/Gemini 出站复用；不增加 provider 开关、数据库状态或 runtime 全局消息重排。同协议 Responses 继续原始 body 直通。
- `CodexHistoryStore` 负责找回缺失 call item，不能替代 IR 的批次归并。JSON/SSE 已记录完整调用、或 `previous_response_id` 成功补回整批后，下一轮仍必须通过相同转换入口。

精确回归在 `openai/responses/parallel_tool_tests.rs`；公开协议和真实 HTTP 回归在 `tauri/tests/coding/proxy_gateway/`，同时覆盖共享入站的 compact Chat fallback。`parallel_tools_matrix.rs` 对四协议的 12 个非 identity request 方向和 12 个 JSON response 往返方向逐项核对最终 wire；SSE 覆盖 Chat/Anthropic/Gemini -> Responses 历史回放及 Gemini -> Chat/Anthropic 工具事件生命周期。HTTP 模拟上游独立校验完整批次，覆盖完整/部分历史、previous-response/唯一 call-id 补全、JSON/SSE/强制 SSE 聚合、结果逆序、反复重放以及关闭/截断正文日志。只断言工具结果数量或 JSON shape 不足以验证该契约。

### 8.5 Gemini 工具身份、结果分组与流式快照

- Gemini 入站同名调用不能使用单值 `name -> id` 映射。`gemini/convert.rs::resolve_gemini_request_tool_ids` 在当前请求内维护未完成调用：原生 ID 优先；同一 content 中显式 ID 的结果先占用对应调用，剩余无 ID 结果再按函数名和调用顺序逐个消费，不能重复借用最后一个 ID。
- 缺少调用 ID 时，JSON request/response 与 SSE 共用 `gemini/mod.rs::synthesize_gemini_tool_id` 生成带 `gemini_synth_` 前缀的 UUID。不能用 part 下标作为跨轮身份，否则多轮历史或 Codex history store 会出现同 ID 调用。原生 ID 不重写。
- Gemini 出站将连续 IR tool messages 汇入同一 user content；每个结果连同 Gemini 2.x marker/inline image 或 Gemini 3.x nested parts 一起移动。普通 user、model 及 instructions 边界结束批次。
- 仅本地合成 ID 不回传 Gemini；移除前按原调用顺序排列整批结果，避免同名工具逆序完成时失去关联。带原生 ID 的普通 Gemini 请求保持结果提交顺序。Vertex 的“移除全部 function ID”由 runtime 决定，必须在移除前完成等价排序并保持媒体归属；混合原生/匿名结果时先保留显式配对，再把匿名结果放回剩余调用位置，不能简单把无 ID 结果排到末尾。provider 判断不进入 transformer。
- Gemini 的 chunk 内 `parts[0]` 不是流级工具 index。`gemini/stream.rs::merge_gemini_function_call_part` 只在同一非空原生 ID 下合并参数快照和签名；不同 ID 或无 ID 的每次出现均保留，不能按名称、参数相同或 chunk 内位置去重。`StreamKernel` 暂存工具快照，到 finish/EOF 输出每个调用一次并分配连续 index；普通文本和 reasoning 继续即时输出，不缓存整条 SSE。已进入错误终态时不得在 EOF 补发工具或成功终态。
- 非流客户端遇到 forced SSE 时，`runtime/upstream.rs::GeminiCandidateAggregate` 复用同一纯协议 helper。该聚合路径仍由 runtime 按 MIME/客户端 streaming 意图选择，缺少合法终态的拒绝规则不变；不能只修正常 SSE 转换而漏掉聚合器按工具名覆盖的路径。

相关回归：`parallel_tools_matrix.rs`、`parallel_tools_http.rs`；runtime 的 `gemini_sse_aggregate_*` 和 `outbound_adapter_*vertex*` 同时核对相同名称的不同 ID、匿名调用、同 ID 更新、signature、逆序结果及图片归属。

## 9. ConversionContext

`ConversionContext` 定义在 `transformer/kernel.rs`：

```rust
pub struct ConversionContext {
    pub codex_tool_context: Option<CodexToolContext>,
    pub estimated_prompt_tokens: Option<u64>,
}
```

它是单次请求作用域状态：

- request 转换时生成。
- 同一次 response JSON 或 SSE 转换时由 runtime 原样带回。
- 不落库。
- 不跨请求复用。
- runtime 不解释 `codex_tool_context` 的协议细节。
- `estimated_prompt_tokens` 只在 Anthropic client → 非 Anthropic 上游的结构转换中生成：`llm/estimate.rs` 对转换后的 IR 请求做启发式估算（CJK 字符按 1/1.5、其他非空白字符按 1/4、任意非空字符串至少 1 token；图片 +128；工具定义、工具调用、文档计入；reasoning 两个别名只算一次）。它只用于给回给 Anthropic client 的 `message_start.usage.input_tokens` 填一个请求级值，不进入最终 `message_delta`、不写入 usage 记录；identity route 与 Responses/compact 专用路径不生成估算。没有估算时 writer 回退 `1`。

当前 `OpenAiResponses` 转其它协议时会按实际扩展生成两种粒度的 `CodexToolContext`：

- 转 `OpenAiChat` 时，请求包含 `tool_search`、顶层 namespace tool，或历史 `tool_search_output` / `additional_tools` carrier，才启用完整 Codex tool context。它把 `tool_search` 暴露为普通 Chat function、把 namespace function/custom child 展平成 flat function name、把顶层 custom tool 包装成 `{input:string}` function；Chat JSON/SSE 响应再用同一 context 还原 `tool_search_call`、带 namespace 的 `function_call` 或 `custom_tool_call`（包含 custom 的 namespace）。
- 只有普通 function/custom tool、没有上述 Codex 扩展时，不启用专用 context，继续走通用 Responses -> Chat transformer。这样 Responses custom tool 会保留为 Chat 兼容扩展 `responses_custom_tool`，不会仅因构造了 context 就退化成普通 `function`。
- 转 `AnthropicMessages` 时始终构造完整 Codex tool context 并无条件改写历史（不再按 `tools` 是否为空或 input carrier 门控）：即使 `tools: []`（例如 Codex 本地上下文压缩或 remote compaction v2 续轮），`rewrite_responses_request_for_anthropic_context` 仍会把历史 `custom_tool_call` / `custom_tool_call_output` 改写为携带 `{"input": ...}` 的 function call、把 namespace 工具名展平为 `namespace__tool`，并对超过 64 字符的工具名做稳定 hash 消歧；`tools` 非空时 function-only 也走同一条路径。当 `tools: []` 且 input 没有 `tool_search_call` / `tool_search_output` / `additional_tools` 时 context 为空：不写入 `request.tools`，`ConversionContext.codex_tool_context` 保持 `None`，仅凭空 context 完成上述历史改写（具名 `tool_choice` 改写此时提前返回）。请求转换先按同一身份映射改写历史 call/output 和具名 `tool_choice`，再由 `CodexToolContext::ir_tools()` 生成标准 IR function tools，交给 Anthropic outbound 输出：`tool_search` 为 `{query: string, limit?: integer}` 包装，custom 为 `{input: string}` 包装，namespace function/custom 使用展平名。JSON/SSE 返回用同一 context 恢复 Codex 原生 `tool_search_call`（`execution: "client"`、对象 arguments、真实 call_id）、`custom_tool_call`（原始字符串 input、可选 namespace）或带 namespace 的 `function_call`。声明、历史 call/output 和 carrier 内的 `tool_search` 都必须带 client execution；不支持 server/未知 execution 时返回 `ProtocolConversionError::Transform`；缺失 execution 按已核对的 Codex 客户端行为视为 client。另外，Anthropic outbound `tool_call_to_anthropic` 对 `TOOL_TYPE_RESPONSES_CUSTOM_TOOL` 或携带 `response_custom_tool_call` 的 tool call 统一把原始文本输入输出为 `{"input": raw}` 对象（不再走 JSON 参数解析），覆盖 legacy `/responses/compact` 转 Anthropic 等不经过 Codex 历史改写的路径；普通 function call 的 `tool_arguments_value` 解析/修复/原始字符串回退契约保持不变。回归：`responses_to_anthropic_empty_tools_wraps_custom_tool_call_input_as_object`、`responses_to_anthropic_empty_tools_keeps_namespace_and_long_tool_names`、`responses_to_anthropic_declared_custom_tool_does_not_double_wrap_input`、`responses_compact_to_anthropic_wraps_custom_tool_call_input_as_object`、`tool_call_to_anthropic_wraps_responses_custom_tool_input_as_object`、`responses_to_anthropic_empty_tools_wraps_custom_tool_call_as_object`、`an_anthropic_target_compacts_history_containing_custom_tool_call`。
- 转 `GeminiNative` 时仍只为顶层 namespace function 生成 namespace-only context。请求转换先把历史中带 `namespace` 的 `function_call` 和具名 `tool_choice` 改成 flat name，namespace 类型 choice 降为 `auto`；JSON/SSE 返回再用同一 context 恢复 `{namespace,name}`。
- 两种完整 context 共用同一注册规则：工具身份为 `(kind, namespace, original name)`，同身份重复声明保留首个定义；不同身份映射到同一 wire name（顶层 function/custom、namespace function/custom、tool_search proxy、长名称截断/hash 结果）直接返回 `ProtocolConversionError::Transform`。顶层名称超过 64 字符时使用稳定 sha256 后缀消歧；namespace 继续使用 `flatten_namespace_tool_name`。carrier 只从顶层 input item 的 `tool_search_output` / `additional_tools` 读取，避免把工具结果或业务 JSON 中同形数据当作工具声明。声明、历史 call/output 和具名 `tool_choice` 全部走同一 `(namespace, original name)` 查表，长名称在历史中也会映射到 hash 后的 wire name。Anthropic 下所有声明工具都走该映射；Chat 的普通 function/custom（无上述 Codex 扩展）仍走通用 IR 映射。

字段名 `codex_tool_context` 当前同时承载完整 Codex context 和 namespace-only context；两者都是 transformer 拥有的同请求映射状态，runtime 只负责透传。

注意不要把 `CodexToolContext` 和 `CodexHistoryStore` 混在一起：

- `CodexToolContext` 是同一次 HTTP request/response 内的工具定义和名称映射，服务 Responses -> Chat 的 Codex 扩展展平/还原，以及 Responses -> Anthropic 的 search/custom/namespace 完整闭环和 Responses -> Gemini 的 namespace 名称还原。
- `CodexHistoryStore` 是跨 HTTP 请求的 runtime side store，记录上一轮最终返回给 Codex 的 Responses call item，下一轮 Codex 只带 `previous_response_id` / `function_call_output` 时再补回缺失的 assistant call item。
- 参考项目的 Codex history 实现主要覆盖 Codex Responses bridged to Chat Completions；AI Toolbox 这里扩到 Responses -> Anthropic 的依据是：补全发生在源 Responses body 上，补完后的 `function_call + function_call_output` 已能由现有 transformer 自然输出为 Anthropic `assistant tool_use + user tool_result`。

不要把三个 context 混在一起：

- `ConversionContext`：transformer 拥有的 request-scoped 协议映射状态，当前包含 `CodexToolContext` 与 Anthropic `message_start` 的请求级 prompt 估算。
- `transformer_metadata`：统一 IR 内部的 request/response roundtrip sidecar，保存 raw-only Responses fragment、reasoning context、provider-local block 等转换信息；只服务当前转换链路，不是 runtime side store。
- `PipelineContext`：runtime middleware 的 request-scoped 状态，当前包含 provider type、target protocol 和 billing CCH；它不负责保存 transformer 的工具映射。
- `PreparedUpstreamBody`：runtime request preparation 的聚合结果，持有转换 context、pipeline/context、lossy warnings 和 xAI 等 provider-local 本次 attempt 状态；它必须跨越上游请求到客户端响应链路。
- `runtime/side_stores/`：唯一允许保存跨 HTTP 请求兼容状态的位置，当前包括 Codex history、Gemini shadow 和 invalid Responses cipher 负缓存。

## 10. SSE 转换链路

流式转换入口是 `convert_sse_stream_with_context()`。如果 route 是 identity，直接返回原 stream；否则创建 `StreamKernel` 包装 inner stream。

Anthropic source 的输入/缓存用量以 `message_start` 为准，但有两条修正规则。其一，起始对应字段缺失、`null` 或数值零时视为占位，允许后续 `message_delta` 的合法非零整数快照更新，并且最终快照胜出（部分上游先报 `input_tokens: 0`，结束才报真实输入量）。其二，起始为正数时，若 `message_delta` 报告**更小的正数** `input_tokens`，按上游修正值采纳，并连同同一 usage 块的缓存计数一起采纳，保证 fresh 与 cached 取自同一快照（对齐 cc-switch `from_claude_stream_events`；实测上游 `message_start` 报整段上下文 26,161，`message_delta` 才报 6,737 + cache_read 51,968，旧逻辑让面板命中率停在 66%，真实为 88.5%）。补充第三条（Vertex 形状）：起始已给出正数 `input_tokens`、但缓存桶缺失/`null`/`0` 时，尾随的**未修正等值** `input_tokens` 块允许回填正数缓存计数（实测起始 `in=25979, cr=0`，尾部 `in=25979, cr=42870`）；起始已有非零缓存时仍整块忽略，严格更大的陈旧块继续整块丢弃。

修正按**整块原子**处理：`message_delta` 的 `input_tokens` 决定该块是否被采纳——更大的陈旧值使整块（含其缓存计数）被丢弃，不会出现 fresh 来自修正快照、cached 来自陈旧快照；已修正后又收到相同 `input_tokens` 的块仍可带来最终缓存计数。修正块内的缓存计数接受非负整数（显式 `0` 是真实测量，会清空起始估算），`cache_creation` 只接受对象；`null`、负数、字符串等非法值一律忽略，不会把合法起始值静默清零。delta 省略缓存字段时保留起始缓存值。同一轮快照不累加、不推测缓存，也不影响 content/tool/finish 与 SSE 终态。

同协议直通链路（Claude → Anthropic 兼容上游，identity route）不经过 `StreamKernel`，由 `usage_parser::SseUsageCollector` 负责，语义与转换层一致：带正数 `input_tokens` 的 `message_delta` 按累计快照**替换**输入/缓存计数，更大的陈旧值整块丢弃（连同其缓存计数），已修正后的等值重复仍可带来最终缓存计数，`output_tokens` 只增不减，缓存写入总量被替换时 1h 占比同步重算；`input_tokens: 0` 是占位（全缓存轮次）而不是陈旧块，其缓存计数照常采纳。网关自产的转换流不适用上游估算修正规则：`StreamKernel` 写 Anthropic 目标时的 `message_start` usage 是客户端可见的请求级估算（见 §9 的 `estimated_prompt_tokens`；无估算时回退 `input_tokens:1, output_tokens:1`），真实统计在最终 `message_delta`。因此 `write_streaming_body` 按 `source_protocol != target_protocol` 标记 `gateway_generated` 并跳过该规则；`SseUsageCollector` 与隐私脱敏的逐事件 `observe_usage` 都先把该帧的 `message.usage` 剥离再合并（保留 `message.id`，使 Claude 会话记录仍能按 envelope id 做成本对账），估算绝不进入落库用量；隐私恢复失败时对未消费残余 SSE 的整段扫描同样走 origin-aware 解析，不会把估算当权威起始值。非流式聚合 `AnthropicSseAggregate::merge_anthropic_delta_usage` 与隐私脱敏逐事件路径（`is_anthropic_cumulative_usage_snapshot_bytes`）各自实现同一语义，回归见 `anthropic_delta_usage_*`、`sse_usage_collector_*` 与 `privacy::tests::anthropic_cumulative_delta_usage_replaces_start_estimate`。

非 Anthropic 流式链路（Gemini / Antigravity / Codex / Grok / Kimi / OpenCode / Workbuddy / Codebuddy）的每个 usage 帧按**整快照替换**输入侧（`input + cache_read + cache_creation` 整组替换），`output_tokens` 仍取累计最大值：后续帧把部分 fresh 输入移入缓存桶时（如先 `fresh=1000, cached=0`、尾帧 `fresh=200, cached=800`），字段级 `merge_max` 会混拼出 1000 fresh + 800 cached 而双算缓存；全 0/缺失输入侧的占位帧不覆盖已有真实计数。同一规则用于 `SseUsageCollector`、隐私逐事件跟踪与 Codex WebSocket 中继。Gemini 原生 usage 把 `thoughtsTokenCount` 计入 `output_tokens`（与 `candidatesTokenCount` 饱和相加，兼容 Vertex 字符串化 int64；仅有思考计数时也作为输出）。回归见 `sse_usage_collector_gemini_multi_chunk_replaces_input_without_doubling_cache`、`gemini_usage_adds_thoughts_token_count_to_output`。回归入口为 transformer 的 `anthropic_zero_start_usage_accepts_final_counts_without_changing_content`、`anthropic_final_usage_snapshot_wins_across_multiple_deltas`、`anthropic_smaller_delta_input_corrects_context_estimate`、`anthropic_corrected_delta_input_keeps_start_cache_when_delta_omits_it`、`anthropic_corrected_delta_input_ignores_illegal_cache_values`、`anthropic_corrected_delta_adopts_explicit_zero_cache_count`、`anthropic_stale_delta_block_does_not_overwrite_corrected_cache`、`anthropic_repeated_corrected_input_adopts_final_cache_counters`、`anthropic_uncorrected_equal_delta_input_keeps_start_counts`、`anthropic_equal_delta_input_backfills_zero_start_cache_counters`，usage_parser 的 `sse_usage_collector_treats_anthropic_delta_usage_as_cumulative_snapshot`、`sse_usage_collector_keeps_start_input_when_delta_reports_placeholder_input`、`sse_usage_collector_equal_delta_input_backfills_zero_start_cache`，非流式聚合的 `anthropic_delta_usage_replaces_context_estimate`、`anthropic_delta_usage_keeps_start_when_input_is_placeholder_or_stale`、`anthropic_delta_usage_without_input_merges_output_counters`、`anthropic_delta_usage_equal_input_backfills_empty_cache_slot`，以及真实 HTTP/SQLite 的 `usage_http::anthropic_final_usage_survives_http_conversion_and_sqlite_without_body_logging`、`usage_http::anthropic_smaller_delta_input_replaces_context_estimate_in_sqlite`。

`StreamKernel` 的处理模型：

1. `append_utf8_safe()` 处理 UTF-8 跨 chunk 边界。
2. `take_sse_block()` 同时查找 `\n\n` 和 `\r\n\r\n`，消费物理位置最早的 delimiter；不能固定优先 CRLF，否则混合行尾缓冲区会一次吞掉多个事件。
3. `parse_sse_block()` 提取 `event:` 和多行 `data:`。
4. source parser 把各协议 SSE 解析成 `UnifiedStreamEvent`。
5. target writer 把 `UnifiedStreamEvent` 写成目标协议 SSE。

统一事件类型包括：

- `Start`
- `TextDelta`
- `ReasoningDelta`
- `ReasoningSignature`
- `ToolCallSignature`
- `ToolCall`
- `RawAnthropicContentBlock`
- `StreamError`
- `Finish`

Responses `compaction` / `compaction_summary` 是 Responses-only wire item，不属于普通跨协议 `UnifiedStreamEvent`。Responses -> Responses 的流式保真依赖 identity route 原始字节直通，`StreamKernel` 不解析或重新生成 compaction；Responses -> Chat/Anthropic/Gemini 时该 item 无目标协议原生表示，普通 stream kernel 忽略它，但其它 text/tool/terminal 事件必须继续正常转换。只有独立 `/responses/compact` facade 和非流 JSON 中显式可达的 compaction helper 继续维护结构化表示，不能把 identity passthrough 测试当作 stream kernel roundtrip 证据。

source state 会维护必要的流式状态，例如：

- OpenAI Chat tool call name/id 和 arguments 累积。
- OpenAI Chat leading `<think>...</think>` 跨 chunk FSM。
- Anthropic content block/tool block 状态。
- OpenAI Responses item/tool call 状态。
- Gemini 文本和 reasoning：严格增长且前缀匹配的累计快照做差分，相同连续片段仍按 delta 保留，不能吞掉重复字符或拆坏占位符。
- finish reason 和 usage 的延迟合成。
- source error terminal gate。

SSE 转换要求边读边写，不 full-buffer。结束事件要幂等处理，例如 OpenAI `[DONE]`、Anthropic `message_stop`、Responses terminal event、Chat `finish_reason` 和 Gemini finish chunk 可能重复或组合出现。

当前必须保持的状态机不变量：

- OpenAI Chat tool call 首次向目标协议输出 identity 前，必须同时拿到非空 name 和上游真实 id；多个 call 按 index 升序首次打开。只有 finish/EOF 时上游始终没有 id，才允许生成 `call_<index>` synthetic fallback。
- Responses source 的 `response.completed`、`response.failed`、`response.incomplete`、`response.cancelled`、`response.canceled` 都是 terminal event；取消终态写成统一 `Finish { reason: "cancelled" }`；incomplete 入站写成 `Finish { reason: "length" }`。
- **Responses `response.failed`（以及 `response.completed` + `status=failed`）必须进入统一 `StreamError` / 非流 `Response.error`**，保留上游 `error.message/type/code`；不能压成普通 `Finish { reason: "error" }` 后再走各目标成功 finish writer。
- **跨协议 failed 出站 envelope**：Anthropic → `event:error`（禁止 `message_stop` / `end_turn`）；Chat → `{error:{message,type,code}}`（禁止 `finish_reason=error` + `[DONE]`）；Gemini → Gemini error envelope（禁止 `finishReason=STOP`）；Responses target 仍发 `response.failed`。
- **Responses target writer（跨协议出站）**：`finish_reason=error` → `response.failed`；`cancelled`/`canceled` → `response.cancelled` + `status=canceled`；`length` / `max_tokens` / `model_context_window_exceeded` → **`event: response.incomplete` + `status=incomplete` + `incomplete_details`**（对齐 OpenAI Responses 官方规范与 AxonHub；入站解析、聚合与健康判定仍同时兼容历史 `response.completed` + `status=incomplete`）。
- **显式 token 上限的残缺工具**：Responses target 收到 `length` / `max_tokens` / `model_context_window_exceeded` 终态时，只对本轮参数仍可执行的工具发送 done：function 参数需为合法 JSON（空参数视为无参完整）；Codex 包装态 custom 工具（`is_custom_tool_chat_name`，线上形态 `{"input": string}`）要求解析为 JSON object 且含字符串 `input` 字段（`{}` 判不完整）；直接态 `responses_custom_tool`（原始自由文本参数）只要求非空白字符串；`tool_search` 必须有非空 `query`。不完整工具不发送 `response.function_call_arguments.done`、`response.custom_tool_call_input.done` 或 `response.output_item.done`，只在终态 output 中标记 `status=incomplete`；此前已完整的工具保持 completed/done。EOF 截断仍按未闭合 block 集合判定（`responses_truncated_tool_indices`），两种判据不能互相替代。
- **Chat target writer（跨协议出站）**：每个 SSE 数据块都带非空 `choices`，`usage` 与 `service_tier` 随带 `finish_reason` 的终止 choice 块顶层发出（不再合成独立的 `choices: []` 尾块，避免严格客户端判整轮失败），且 `tool_calls[].index` 按首次出现顺序连续重编号为 `0..n-1`。没有 usage 的 `Finish` 不立即终结：writer 暂存 reason / service_tier，等真实 usage 尾块或 EOF；暂存 reason 按具体性合并，`tool_calls`、`length` / `max_tokens` / `model_context_window_exceeded` 等具体原因优先于后到的通用 `stop`。EOF 强制补发一次终止 choice；已终结后的重复 finish 不再输出；等待期间遇到 error 只发 error envelope。回归 `gemini_stream_without_usage_delays_chat_finish_until_the_usage_tail`、`gemini_stream_max_tokens_survives_the_usage_tail_on_chat_target`、`gemini_stream_finish_without_usage_still_completes_at_eof_on_chat_target`。
- **Chat source 尾随 usage 不限于 `choices: []`（issue #487）**：LiteLLM 等 OpenAI 兼容中转会在 `finish_reason` 之后发送带非空 `choices`（例如 `[{"index":0,"delta":{}}]`，省略或为空/null 的 `finish_reason`）的最终 usage chunk。source parser 不再对空 `choices` 提前返回：每个 finish choice 先用 `merge_chat_finish_reason` 合并暂存原因；本帧携带可信 usage 时立即发出带 usage 的 `Finish`，否则存回原因并发出不带 usage 的 `Finish`。没有 finish choice 但带可信 usage 时，若已有暂存原因则立即终结，否则写入 `last_chat_usage`（last-wins），由 `[DONE]` / EOF 的 `finish_chat` 带出；后续无 usage 的 finish chunk 不会提前消费它。多 `finish_reason` 场景保持具体性优先，`length` / `tool_calls` 不会被后到的通用 `stop` 覆盖。回归 `chat_trailing_usage_with_non_empty_choices_completes_all_targets`、`chat_non_empty_zero_usage_tail_does_not_end_stream`、`chat_later_generic_stop_keeps_specific_finish_reason_across_targets`、`chat_usage_before_finish_survives_done_across_targets`，以及真实 HTTP + SQLite 的 `usage_http::chat_trailing_usage_with_non_empty_choices_survives_http_and_sqlite`。该用例参考 cc-switch 的流式 usage 采集思路，但不推进本文的正式参考 baseline。
- **SSE 单换行粘连多 `data:` 行回退（issue #487）**：上游偶尔省略事件间空行，把最终 usage chunk 与 `data: [DONE]` 粘成一个 block（`data: {...}\ndata: [DONE]`）。`parse_sse_block` 在保留原有 `data` 的同时记录逐行 `data_lines`；`StreamKernel::convert_block` 先按标准 SSE 语义解析整块 `data`，合法多行 pretty-printed JSON 仍走正常路径，仅当整块 JSON 解析失败且存在多条 `data:` 行时逐行回放：跳过空行，合法 JSON 逐条转换，遇到 `[DONE]` 立即终结并停止后续行，非法行忽略。runtime 的 Chat SSE 非流聚合（`OpenAiChatSseAggregate`）复用同一策略。回归 `sse::tests::parse_sse_block_keeps_each_data_line_for_glued_event_recovery`、`openai_chat_sse_aggregate_recovers_data_lines_glued_without_blank_line`。
- **Chat usage 方言与桩 `0` 回退（参考 cc-switch 流式 usage 采集与 #8041，不推进本文正式 baseline）**：cached tokens 依次回退 `prompt_tokens_details.cached_tokens` → `input_tokens_details.cached_tokens` → `cache_read_input_tokens` → 顶层 `cached_tokens` → 顶层 `prompt_cache_hit_tokens`；cache write tokens 依次回退 `prompt_tokens_details.cache_write_tokens` → `input_tokens_details.cache_write_tokens` → `prompt_tokens_details.cache_creation_tokens` → `input_tokens_details.cache_creation_tokens` → `cache_creation_input_tokens` → 顶层 `cache_write_tokens`；reasoning tokens 依次回退 `completion_tokens_details.reasoning_tokens` → `output_tokens_details.reasoning_tokens` → 顶层 `reasoning_tokens`。每一级都要求字段存在且 `> 0` 才采用，全部为 0 或缺失时仍返回 0，避免中转把靠前字段硬编码为 `0` 时遮蔽低顺位真值，也避免 details 中显式 `0` 遮蔽顶层正值。非流 `openai_usage_to_llm` 与流式 `unified_value_to_usage` 保持严格一致，供 Chat → Anthropic/Gemini/Responses 使用。回归 `chat_usage_reads_top_level_cache_and_reasoning_counters_for_anthropic`、`chat_stream_usage_reads_top_level_prompt_cache_hit_tokens`、`chat_usage_stub_zero_cache_fields_fall_back_for_stream_and_json`。
- 一旦识别到 JSON/SSE error、空 error event、transport `fail()`、Responses failed 或 source parser `StreamError`，`StreamKernel` 必须进入 error terminal。后续 source block 被忽略，EOF 也不能再生成正常 Chat stop、Responses completed 或 Gemini finish。
- target writer 已输出 error envelope 后，正常完成事件不能再次出现；error 与 completed/stop/`message_stop` 必须保持互斥。
- Gemini target 与 Anthropic/Responses 一样延后没有 usage 的 finish：先保留 reason，等后续 Chat 尾随 usage 事件（`choices:[]`，或带非空 `choices` 但没有 `finish_reason` 的 usage chunk）或正常 EOF 再发唯一 `finishReason`，保留 `MAX_TOKENS` 等真实原因。等待期间遇到 error 只发错误，不先输出成功终态。回归见 `chat_stream_to_gemini_waits_for_usage_only_chunk_before_finish` 和 `chat_stream_to_gemini_without_usage_preserves_eof_reason_or_late_error`。
- **空/全零 usage 不是终态证据**：部分 provider（ModelScope 等）给每个 chunk 都垫一个全零、空对象或全 `null` 的 `usage`，含 `choices:[]` 的 usage-only chunk。`trusted_chat_stream_usage` 只在 usage 至少有一个正计数时才返回它；这些占位既不触发 `Finish`/`message_delta`/`message_stop`/`response.completed`，也不能消耗暂存的 finish reason，后续携带真实计数的 chunk 仍可正常终结。真实终态仍按 EOF 兜底。回归见 `chat_zero_usage_only_chunk_does_not_end_anthropic_stream`、`chat_empty_usage_only_chunk_does_not_end_anthropic_stream` 与 `chat_zero_usage_only_then_eof_preserves_finish_reason_across_targets`。
- **Anthropic target 的 `content_block_stop` 延迟对齐**（cc-switch `33c4b65e6`，#10284）：跨协议转 Anthropic Messages 的 SSE 流中，`convert_sse_stream_with_context`（`push_stream_output` / `drain_held_stream_output`）暂存 `event: content_block_stop` 帧，直到下一非 stop 帧到达再按原顺序一起写出；流错误或 EOF 时排空残留 stop。这样 OpenAI-style 上游在末尾才报告 usage 时，最后一个 block 的 stop 仍紧邻携带真实 usage 的 `message_delta`（与原生 Anthropic 流一致），避免 Claude Code 转录落盘为 0 usage；非 Anthropic target 不延迟，同一流内更早的 block stop 仍随下一个 block 帧及时排出。回归 `anthropic_sse_holds_last_block_stop_until_usage_message_delta`。

runtime 在进入 transformer 前后还会包一些 provider/runtime stream adapter：

- xAI native Responses passthrough 会在 2xx 响应上先恢复 request-scoped namespace tool name。
- Gemini target 的原始 SSE 会被 `record_gemini_sse_stream()` 旁路记录到 `GeminiShadowStore`。
- Bailian/DashScope OpenAI Chat SSE 会先经过 provider-specific filter。
- xAI/Grok OpenAI Chat SSE 会过滤没有 role/content/tool/finish/usage 的空 delta。
- Ollama NDJSON stream 会先转成 OpenAI Chat SSE，工具参数对象转 JSON 字符串，最终用量使用 `choices:[]` usage-only 事件。仅真实 `done` 后发送成功结束；显式 error 或缺 done 的 EOF 不能补成功终态。
- 如果响应最终转回 OpenAI Responses，`record_responses_sse_stream()` 会记录 Codex tool call 历史。
- 最终 client-facing SSE 再进入同一 request-scoped pipeline 的 reverse `on_outbound_stream()`。

reverse SSE middleware 必须保持字节保真：`needs_outbound_stream` 判定无实际工作时原 chunk 直通、零额外帧缓冲；需要解帧但没有 JSON payload 改写时，完整 block 原样透传，包括 event、id、retry、comment、多行 data、原 delimiter、空白 block 和 EOF whitespace tail。只有 middleware 真正修改 data JSON 时才替换 payload，并逐行保留原始 LF/CRLF；不能用 trim + 重新序列化把 no-op 变成 wire 变化。transport error 必须排在已读尾部之后，不能让外层 demote/终态判定看到错误却永远拿不到已读数据。`rewrite_sse_block_with_outbound_stream` 与 `runtime/first_output.rs::FirstOutputProbe` 统一复用共享 8 种 delimiter（`\r\n\r\n`、`\r\n\n`、`\r\n\r`、`\n\r\n`、`\r\r\n`、`\n\n`、`\n\r`、`\r\r`）与 `split_sse_lines`，支持裸 `\r` / `\r\r` 与混合 delimiter 分帧并保持原 delimiter/framing（回归 `rewrite_sse_block_handles_bare_cr_and_mixed_delimiters_with_outbound_stream`、`bare_cr_and_mixed_delimiters_detect_first_output`）。

## 11. 响应回转链路

响应构造入口是 `runtime/upstream.rs::build_gateway_response()`。它先计算：

```rust
let response_conversion_route = conversion_route.map(ConversionRoute::reverse);
```

### 11.0 响应形态与 streaming 判定

`should_stream_response()` 只对 2xx/3xx 生效，并按实际上游响应优先判断：

1. `Content-Type` 包含 `text/event-stream`：进入 SSE 路径。
2. 存在明确但非 SSE 的 `Content-Type`，尤其 `application/json`：不进入通用 SSE wrapper，即使请求 body 写了 `stream:true`。
3. 没有 `Content-Type`：才兼容使用请求 `stream:true` 或 Gemini route 的 streaming 声明。

Ollama `application/x-ndjson` / `application/x-json-stream` 是单独的 provider wire adapter：只有 `ProviderBodyCompat::Ollama` 会把 NDJSON 转成 OpenAI Chat SSE。NDJSON 不能因为请求声明 streaming 就被通用 SSE parser 直接消费。

### 11.1 非流客户端遇到上游 SSE

如果客户端本身没有请求流式，但上游返回 `text/event-stream`，runtime 会按 target protocol 聚合上游 SSE 为同协议 JSON：

1. `aggregate_sse_stream_for_non_streaming_client()`
2. 得到 target protocol JSON body。
3. 如果需要 response conversion，则调用 `convert_response_body_with_context(reverse_route, ...)` 转回客户端 source protocol。
4. 设置 `Content-Type: application/json`。
5. 记录 side store。

这条路径用于“上游被 provider/runtime 强制流式，但客户端要非流 JSON”的场景。

OpenAI Responses 聚合还有额外终态约束：

- 只有收到 `response.completed`、`response.failed`、`response.incomplete`、`response.cancelled` 或 `response.canceled` 才能返回 JSON。
- 流只发送 created/in-progress/delta/output-item/[DONE] 就结束时，返回 `GatewayFailureKind::Connection`，交给既有 retry/failover；不能伪造 `completed`，也不能把截断冒充成上游明确声明的合法 `incomplete`。
- created、in-progress 和 terminal response 都可能是稀疏 snapshot。聚合器按字段浅层合并，空字符串、null、空 object、空 array 不覆盖已有 id、model、created_at、usage、error、output 等非空元数据。
- terminal `response` 缺失、为 null、空对象或非对象时保留最近的 base snapshot；terminal status 缺失或为空时按 event type 回填。
- 已收到 `response.output_item.done` 且 terminal snapshot 没有非空 output 时，用已聚合 item 重建 output，避免 created snapshot 的陈旧空数组覆盖实际完成的输出。

Chat / Anthropic / Gemini 聚合同样 fail-closed：只要缺少对应协议的 finish/stop/terminal 信号，就返回 `GatewayFailureKind::Connection` 并进入 retry/failover；即使已经收到部分内容，也不能把截断流伪装成 200 JSON，更不能把无内容截断流聚合成空成功 JSON。Gemini 的 `promptFeedback.blockReason` 是例外：安全拦截/内容过滤可以合法返回 `candidates: []` 且没有 candidate `finishReason`，聚合器和 runtime empty-response 分类都必须保留 `promptFeedback` 并视为有协议意义的响应内容，再由 transformer 在跨协议路径映射为 refusal。

### 11.2 客户端流式

如果 `should_stream_response()` 判定应该流式返回：

1. 必要时设置 `Content-Type: text/event-stream`。
2. 若上游返回非 identity `Content-Encoding`：
   - **非隐私同协议直通**：不做解压，跳过全部文本 SSE 包装器/记录器与语义首块探测，原字节连同 `Content-Encoding` 透传。
   - **非隐私跨协议转换或 Ollama NDJSON 转换**：`gzip`/`x-gzip` 先经 `content_encoding::decode_gzip_body_stream_with_prefix(..., "upstream_stream_decode_failed")` 有界流式解压并删除 `Content-Encoding`/`ETag`/`Content-MD5`，再进入快照、adapter 与转换；其余不支持编码（`zstd`/`br`/`deflate`）在首块送达客户端前以 502 fail-closed。
   - **隐私开启**：`gzip`/`x-gzip` 同样先流式解压（前缀 `"privacy_stream_decode_failed"`，映射 `privacy_restore_failed`）再走占位符还原与后续链；其余编码在首字节前 fail-closed。
3. 按设置创建 bounded upstream response snapshot（**仅转换路径**才建 upstream response stream snapshot，且位于流式解压之后以保证 `upstream_response_body` 保存可读明文；同协议直通不做该 snapshot）。
4. 对 xAI native Responses 2xx passthrough，先按本次请求的 restore map 恢复 namespace。
5. 执行 Gemini shadow 记录、Bailian/xAI Chat SSE filter、Ollama NDJSON -> Chat SSE 等 runtime adapter。
6. 如果存在 `response_conversion_route`，调用 `convert_sse_stream_with_context()` 做 target -> source SSE 转换。
7. 如果最终目标是 OpenAI Responses，旁路记录 Codex response history。
8. 用请求阶段保留下来的同一 `Pipeline` / `PipelineContext` 包装 client-facing reverse stream。

### 11.3 普通 JSON 响应

非流 JSON 响应路径：

1. 读取并保留原始 upstream response body。
2. 如果 provider 是 Ollama，把 Ollama JSON 先转成 OpenAI Chat JSON。
3. 如果存在 `response_conversion_route`：
   - 2xx/3xx：`convert_response_body_with_context()`
   - 非 2xx/3xx：`convert_error_response_body()`
4. 对 xAI native Responses 2xx passthrough，恢复 namespace。
5. 用同一 request-scoped pipeline 执行 client-facing `run_outbound_response()`。
6. 记录 side store，并用最终返回给客户端的 body 解析 usage。

成功状态的分类必须同时检查两个 body：

- 最终客户端 body：`DebugHttpResponse.body`。
- 转换前 provider 原始 body：`DebugHttpResponse.upstream_response_body`。

任一 body 含顶层非空 error、`response.failed`、`status=failed` 或嵌套 response error，都按 `UpstreamBadRequest` 进入既有 retry/failover，不能被协议转换隐藏。任一 body 明确是合法 `incomplete` / `cancelled` / `canceled`，即使 output 为空也算有协议意义的终态，不触发 `EmptyResponse`、provider health 扣分或故障转移。只有两个 body 都没有实际内容、没有合法终态且只是 completed/created 等控制信息时，才保留空响应失败。

非流 2xx 协议失败信封（含裸 `status:"failed"`、顶层 `type:"error"`、字符串 `error`、嵌套 `response.error` 或缺失 message）在 `forward_to_upstream`、`forward_model_router_targets` 与 `send_resolved_endpoint_request` 三入口统一改写成 HTTP 502 `{"error":{"type","message"}}`（优先从 `upstream_response_body` 提取上游 type/message，按 `type` → `code` → `status` 推导类型，缺失 message 回退 `response generation failed`），保留 `upstream_status_code=Some(original)`、请求/响应快照与 attempt/failover 元数据；`error_category=upstream_bad_request`，仍按原状态与 `UpstreamBadRequest` 判定 retry/failover，但跳过 provider health 扣分与 Model Router `record_failure`。Grok CLI source `OpenAiResponses` 的 2xx 响应（包括跨协议转换后的非流 JSON）在返回前由 `grok_responses::ensure_required_fields_in_json_body` 补齐缺失的 `output_text.annotations: []` 与 `arguments: ""`，已有值不覆盖。

### 11.4 请求日志与指标边界（issue #332）

指标采集属于 runtime observability，不进入 transformer/IR。`runtime/observability.rs` 从最终 attempt 已有的 `DebugHttpResponse.upstream_request_body` 快照，按实际 `target_protocol` 提取明确的 `reasoning_effort`，因此同协议直通、协议转换、provider 改写和 rectifier 使用同一出口；字段映射见兼容文档 §2.8。`forward_to_upstream` 在每次 attempt 进入发送层前解析实际模型和 effective provider，保证 Copilot 的动态协议、warmup 模型与成功/失败日志一致。首包失败和空响应包装继承原 response 的目标协议，连接失败和本地拒绝使用该 attempt 的 effective provider；未知协议不猜测，也不从残留的其它协议字段取值。本地 schema 拒绝且没有上游 URL/响应快照时不把原始客户端字段记作最终上游参数，已收到上游错误响应时仍可记录。

SQLite v17 只新增可空 `reasoning_effort`，列表和 SQLite 摘要详情回退都读取它；JSONL summary 用 serde default 兼容旧记录。关闭正文存储不影响该指标；`request_log_enabled || metrics_enabled` 继续控制 compact 摘要是否写入，只有 `request_log_enabled` 控制 JSONL 明细写入。不为这些指标增加流式 full-buffer 或改变 usage 幂等/终态判定。

运行状态中的 `requests_per_minute` 和 `requests_per_minute_by_cli` 来自 runtime 内存单调时钟窗口 `(now - 60s, now]`；队列同时保留 CLI，status 一次读取各 CLI 计数并求和得到总量，使两者属于同一快照。在 `route_request_with_options` 排除本地探测后、provider 选择/重试前计数。它包含失败和仍在等待的外部请求、排除内部 provider override 连通性测试，与 Session 导入、日志开关和以结束时间写入的 `created_at` 无关；重试一次外部请求仍只计一次，停止/重启后清零。

供应商 `cache_hit_rate` 在实时明细和 `usage_daily_rollups` 合并后计算：`cache_read / (fresh_input + cache_creation + cache_read)`，返回 0..1 比例；分母为零返回 `None`，零命中返回 `Some(0.0)`。前端 TPS 仅使用 output tokens；流式有首包时使用总耗时减首包等待，否则使用端到端耗时。现有 `first_token_ms` 是首个非空 chunk 写出时间，近似 TTFT，不承诺严格文字 token 计时。

本地会话用量是独立的 `session_import` 采集链路，应用启动后立即同步一次，此后默认每 30 秒同步（可在 5–3600 秒间配置，保存后热生效），不依赖网关运行，也不进入 transformer 或 runtime 请求计数。Claude/Codex/Gemini/OpenCode 及 Pi/OMP/DSH/Grok/Kimi/Hermes/OpenClaw 原生用量归一后写同一摘要表，source 为 session，缺失 HTTP 指标不推断。v18 JSONB 账本保证记录与导入状态原子提交及归档后幂等，并保存 envelope 身份；跨源匹配优先共享 envelope，明确不同的 ID 不按相同 token 合并，零用量只允许精确身份匹配。缺少共有 ID 的逐调用记录才使用唯一、精确非零 token 的实际执行区间匹配（结束时间减 duration_ms，起点前容差 10 秒，结束后落盘宽限 30 秒）；每轮重核验全部保留的 native 明细以覆盖 #340 的旧重复记录，最终用量更新会重验仍可读取的旧匹配。旧手动导入的多次快照保留全部来源身份，在同一事务内合并到一条记录。历史汇总保存有效延迟样本数，避免把本地未知延迟当零稀释网关平均值。统计工具集合与网关接管集合分开；v20 记录原生粒度、调用数及额外 Token，累计来源按变化贡献写入而不伪造逐请求。Desktop audit 的已证明重复贡献与修复快照原子回退。采集格式、去重边界与验证维护在 [Gateway 模块约束](../tauri/src/coding/proxy_gateway/AGENTS.md)。

本节指标审查对照 cc-switch `6243e20a` 的 `services/session_usage*.rs`、`services/usage_stats.rs`、`database/dao/usage_rollup.rs`，以及 AxonHub `dfbe2259` 的 `internal/server/biz/usage_log.go`、`llm/pipeline/stream/usage.go` 和 `llm/transformer/openai/copilot/outbound.go`。本次仅核对相关行为，§19.4 的协议增量同步 baseline 保持原记录。

延迟样本列由独立 v19 迁移补齐，兼容已经标记 v18 但只创建采集账本的开发数据库，并保留已有非空样本数。历史归档失败应记录告警并重试，不得阻止当前 proxy 摘要保存或已提交 native 用量的刷新事件。

回归入口：`runtime/observability.rs::tests` 的快照方言/metrics-only 往返/60 秒边界，`runtime.rs::tests` 的真实转发、转换、Copilot 失败协议/effort 往返、进行中计数、failover 和 restart，`usage_stats.rs::tests` 的列表/详情/缓存与延迟聚合，`session_import::tests` 的原生会话导入、身份冲突、旧账本/旧快照收敛和去重，`tauri/tests/sqlite_jsonb.rs` 的 v17/v18/v19/v20 迁移，以及前端 `gatewayFormatters.test.ts`。

## 12. 上游 URL、query 与 auth

协议转换不只影响 body，也会影响上游 endpoint。相关逻辑在 `runtime/upstream.rs`。

转换场景下的默认 forwarded path：

| target protocol | upstream path |
|---|---|
| `AnthropicMessages` | `/v1/messages` |
| `OpenAiResponses` | `/v1/responses` |
| `OpenAiChat` | `/v1/chat/completions` |
| `GeminiNative` | `/{api_version}/models/{model}:generateContent` 或 `:streamGenerateContent` |

特殊规则：

- provider `is_full_url=true` 或 base URL 用 RawURL 语义时，runtime 不追加协议默认 path，只合并 query。
- Gemini target 的 API version 从 provider base URL 推断，支持 `v1` / `v1beta` / `v1alpha`；没有显式版本时默认 `v1beta`。
- Gemini source 转非 Gemini target 时，转换后的 query 会过滤 `alt=sse` 和 `key=`。
- 转 Gemini target 且目标流式时，query 会补 `alt=sse`。
- converted route 与 full-URL merge 两处都会过滤 `beta=`。
- Anthropic Bedrock/Vertex target 会按 platform 改写 path：Bedrock 使用 `/model/{model}/invoke*`，Vertex 使用 `/publishers/anthropic/models/{model}:rawPredict|streamRawPredict`。
- DeepSeek legacy completion 和 Ollama `/api/chat` 是 runtime 特殊路径，不属于 transformer 协议矩阵。

### 12.1 自定义渠道端点与 custom path

自定义渠道（`CustomChannelRecord`）可在通道级协议之上配置协议端点覆盖（`endpoints`）和按模型协议规则（`modelProtocols`）。端点选择与数据结构细节见 [`gateway-provider-compatibility.md`](gateway-provider-compatibility.md) §7.0，本节只约束 wire URL/auth：

- 选择顺序：启用的模型协议规则先把候选端点收窄到声明的协议（规则内顺序即优先级）→ 入站协议与候选端点精确匹配时同协议直通（`ConversionRoute=None`）→ 否则回退候选第一项或主协议端点，再进入既有转换矩阵。
- `custom_path` 替换该协议的主推理路径，`{model}` 展开为实际上游模型 id；Anthropic `/v1/messages/count_tokens`、OpenAI Responses `/v1/responses/compact` 等子动作后缀会追加保留（已含则不重复），Gemini 的 `:generateContent` / `:streamGenerateContent` / `:countTokens` / `:embedContent` / `:batchEmbedContents` 会替换为本次请求 action，不含 action 的 vendor path 原样使用；custom path 自带的 `?query` 与请求 query 合并，`build_target_url` 的版本段去重继续生效。
- 非对话端点（§3.3）在无 `custom_path` 时使用 `default_non_chat_path(format, request_type, upstream_model, gemini_batch)`：OpenAI/Jina embeddings `/v1/embeddings`、Gemini embeddings `/v1beta/models/{model}:embedContent`（批量 `:batchEmbedContents`，模型段做 path 编码）、Jina rerank `/v1/rerank`、Typesafe systemone `/v1/systemone`、OpenAI decisions `/v1/decisions`、图像 `/v1/images/generations` / `/v1/images/edits`、OpenAI video `/v1/videos`、Seedance video `/api/v3/contents/generations/tasks`、音频 `/v1/audio/{speech,transcriptions,translations}`；base URL 末段是 `v<数字>` 版本段时同样剥离默认路径的前导版本段（`apply_base_version_dedupe`；对 `/api/v<数字>/...` 形式剥离整个 `/api/v<数字>` 前缀，因此 base 已含 `/api/v3` 或 `/v3` 时得到 `.../api/v3/contents/generations/tasks` 或 `.../v3/contents/generations/tasks`），并合并 `custom_path` / 请求 query。
- 视频任务单条查询/删除（`build_video_task_url`）：沿用同一渠道对应视频端点的 `baseUrl` / `path`；`custom_path` 含 `{id}` 时把占位符替换为 percent-encode 的上游任务 id，否则在 path 末尾追加 `/{encoded_id}`；未配置 `custom_path` 时用 `default_non_chat_path(Video)` 经同样的版本段去重后追加 `/{encoded_id}`（默认得到 `/v1/videos/{id}` 或 `/api/v3/contents/generations/tasks/{id}`，base 已含版本段时自动去掉重复的版本前缀）。
- 探测、模型拉取与连通性测试的鉴权与网关一致：Anthropic 使用 `x-api-key`（不发送 Bearer），Gemini 使用 `x-goog-api-key`（URL `?key=` 可保留），`openai-chat` / `openai-responses` 使用 Bearer；`headerOverrides` 最后应用。
- `plugins_detect_custom_channel_endpoints` 是只读探测（并发四种协议、不写数据库）；Control API 的 `POST /v1/plugins/custom-channels/:id/detect-endpoints` 只接受存量渠道和可选 `model`，不接受 `baseUrl` / `apiKey`，避免凭据被用于调用方指定的 URL。

header/auth 由 `build_upstream_headers()` 处理：

- 先保留允许转发的入站 header。
- 入站 `Content-Encoding` 不转发。请求体在路由前由 `runtime/content_encoding.rs` 解压为明文 JSON，再重建上游 body/header；否则 Codex Desktop 官方登录态的 `zstd` 压缩体会被中转站当 JSON 解析失败（`invalid character '('`）。
- usage 稳定键：`usage_parser` 提取 envelope id（Claude message id / OpenAI-Codex response id / Gemini responseId）；`observability` 先解析稳定 request_id，再由 `usage_stats::record_request_summary` 做同语义幂等 / collision fallback，并用最终键写 JSONL，保证列表与详情一致。若 SQLite 摘要已存在但 `detail_file` 或 `detail_offset` 任一缺失，同语义重放返回 `NeedsDetail`，只重试 JSONL/locator 挂接而不重复累计 usage 或发送 usage 事件；Session Usage 行升级时保留原 `session_id` 和已有 locator。
- 流式终态判定与落库（吸收自 axonhub `889bc8ee`，issue「流式响应提交后失败被记为成功」）：一旦 `write_response` 写出 `HTTP/1.1 200` + chunked 头，此后所有失败都在 `http_io::write_streaming_body` 内部，无法再改 status_code。成败不由 status_code 反推，改由「终态事件是否真的写给了客户端」决定。`SseUsageCollector` 逐 chunk 调用 `sse_block_classify_terminal`（平铺，不按协议分派）追踪 `terminal_kind: Option<SseTerminalKind>`（first-wins，四种 `Success`/`Failed`/`Incomplete`/`Canceled`）；只有携带终态的 chunk 三段（header/body/CRLF/flush）全部写成功后才置 `terminal_kind_delivered`，所以终态 chunk 本身的 BrokenPipe 不算「已送达」。`sse_block_classify_terminal` 语义对齐 `gateway_json_reports_error`（顶层/嵌套 `error`、`type/event=response.failed`、`status=failed`），并区分：`response.incomplete`/`status=incomplete`（含项目自产跨协议 incomplete，`transformer/stream.rs`）→ `Incomplete`；兼容历史 `response.completed`+`response.status=incomplete` → `Incomplete`；`response.cancelled`/`canceled`/对应 status → `Canceled`；`error`/`response.failed`/`response.completed`+`status=failed`/非空 error envelope → `Failed`；`message_stop`/`[DONE]`/正常 `response.completed`/非空 `finish_reason`/`finishReason` → `Success`。`classify_stream_outcome` 把 `terminal_kind_delivered` + 写结果 + idle 超时 + 上游 stream error 映射成 `GatewayStreamOutcome`：终态已送达 → 对应枚举（`Failed`/`Completed`/`Incomplete`/`Canceled`，并由 `DebugHttpResponse.stream_terminal_delivered` 记录）；无终态 + idle 超时/上游 stream error → `Failed`；无终态 + 客户端断开 → `Canceled`；无终态 + EOF 无错 → `Incomplete`。残留 buffer 中无结尾 `\n\n` 的终态由 `drain_terminal` 在分类前补判（写出全成功时才合并，不消费 buffer，留给 `finish` 合并 usage）。`GatewayStreamOutcome` 枚举持久化为 SQLite `stream_outcome` 列（migration v14，连同 `error_category`、`attempt_count`、`total_attempt_count`；`NotStreaming` 不写、NULL 旧行回退 status_code 推 success）；`from_str` 返回 `Option<Self>`，未知/损坏值返回 `None` 由查询层回退 status_code，不再误判成功。`observability` 按枚举定 `success`/`error_message`。**统计口径**：`usage_stats` 的 live summary、provider stats、rollup 写入三处 SQL 统一用 `stream_outcome='completed' OR (stream_outcome IS NULL AND status_code IN 2xx/3xx)`，不再只按 status_code；rollup 读回累加 `success_count` 自动正确。`UsageSemantic` 纳入 `stream_outcome`+`error_category`，同 envelope 同 token 同 200 但终态不同不再被当同语义重放跳过。**Broken pipe 文本落库**：`write_streaming_body` 在分类前对「终态前客户端断开」补 `error_category=client_disconnected` + note；`runtime::handle_connection` 的写失败兜底只在 `stream_outcome != Completed` 时挂 `client_write_failed`，终态后断开（stream 已成功）不挂任何失败分类。**provider health 事后修正**：首包探针通过后 `upstream.rs` 即记 `record_health_success`，但流真正消费在更晚的 `write_streaming_body`；`handle_connection` 在 `write_response` 后、`record_gateway_observability` 前调 `amend_health_after_stream`，按终态补 `record_health_failure`（`Incomplete` 仅在 `!response.stream_terminal_delivered` 未送达终态截断时记 `EmptyResponse`，合法送达的 `response.incomplete` 保持 health-neutral 以对齐 F-1 与 WebSocket；`Failed`→`Timeout`/`Upstream5xx`、`Canceled`→`ClientCancelled` 不计分、`Completed`/`NotStreaming` 不修正）。流未正常收尾且客户端仍在线时，按 `source_protocol` 渲染协议方言 error 事件再发 `0\r\n\r\n`（Anthropic `event: error`、Responses `event: response.failed`、Gemini 复用 `transformer::gemini::gemini_stream_error` 的 `{code,message,status}` envelope、Chat/未知 通用 `{"error":{message,type,code}}`），三路优先级：显式流错误非 cancel → 发；客户端已断开 → 只记录不发；无错误无终态 → 发 `stream_incomplete` 再收尾；非成功终态已送达 → 不补发（客户端已收到上游 error envelope）。请求列表 `only_failed` 筛选 = `stream_outcome IN (incomplete/failed/canceled) OR status_code < 200 OR >= 400`，NULL 行回退 status；前端状态列按 `record.success` 着色，200+success=false 显示为失败色。`runtime::handle_connection` 的 503 busy（并发超 `MAX_CONCURRENT_CONNECTIONS`）和 `read_http_request` 失败只补 `log::warn`，仍不进请求记录（因无可用 cli_key/route/trace_id，设计上明确为日志级）。
- 退化扁平 SSE 帧（issue #318，2026-09-07 复审）：用户附件的 `response.body_after_conversion` 包含无 `\n\n`、空格分隔的 `event: ... data: {...}` 及 `codex.*` relay 事件。完整上游计费记录或 HTTP 200 都不能证明客户端收到正常终态；判定必须继续依据实际写出的事件内容。
  - 无实际 reverse SSE 改写时，`Pipeline::needs_outbound_stream` 让 `wrap_pipeline_outbound_sse_stream` 原 chunk 直通，不等待分隔符或 EOF；避免持续有上游字节却被包装层缓冲成客户端 idle。stock 中只有 Anthropic target 且捕获到非空 `billing_cch` 才需要 reverse 解帧；未知自定义 middleware 默认保留 hook。需要改写时仍按完整 SSE block 处理，并在 transport error 前冲刷已读尾部，不能先 yield 错误而丢掉尾部终态。
  - `SseUsageCollector` 不再把大网络 chunk 与旧残留分开扫描：统一分批拼接，标准帧从上次已查位置继续找分隔符，flattened 每增加约 256 KiB 经 `flattened_flush_boundary` 释放完整事件；未完成单事件允许保留到 16 MiB。超过硬上限的未闭合事件不猜测终态，丢弃到下一标准分隔符后才恢复观察；这是 collector 的明确解析上限，不是全流缓存。EOF 使用剩余完整事件合并 usage。标准分隔符包住的退化扁平事件也必须走 usage fallback，不能只补 terminal 而丢计费数据。
  - 扁平扫描用 JSON 的精确跨度跳过字符串内字段；解析遇到 EOF 型未闭合 JSON 必须停止，不能继续搜索其中的 `event: error` / `data: {}` 并制造假终态。UTF-8 非法/半字符不能用于原字节切片偏移。
  - 首包语义探测必须与 collector 共用同一套扁平帧读取（issue #404，v1.1.8 回归）：`validate_streaming_first_chunk` 的块循环耗尽 `\n\n`/`\r\n\r\n` 分隔块后，对残余 buffer 用 `for_each_flattened_sse_field` 逐 `(event, data)` 判定并复用 `sse_value_has_meaningful_content`（error envelope → `UpstreamBadRequest` + `FIRST_CHUNK_PROTOCOL_ERROR_MESSAGE`，继续享受 2xx SSE 健康豁免），命中即提交；仍 `Continue` 时用 `flattened_flush_boundary` 释放已判定前缀，使每 chunk 为 O(新增字节)、残余 buffer 只留未完成尾部。探测 buffer 只用于分析，客户端回放始终来自 `pre_read_chunks`，drain 不影响客户端字节。只给块帧做判定的旧实现让扁平流永远停在 `Continue`，第 32 帧就合成 502 `upstream_stream_first_chunk_failed`（"exceeded the first-chunk probe limit"），而中转站与直连 codex 都正常。
  - `STREAM_SEMANTIC_PROBE_MAX_CHUNKS` / `MAX_BYTES` 是内存与 CPU 守卫，不是判空依据：活的（含扁平、含 `codex.*` relay 注入事件）流由 `streaming_first_byte_timeout_secs`（默认 90s，heartbeat 不重置）约束；只有无内容的控制事件/heartbeat 才维持 `Continue`，并在越过限值时 fail-closed 为 `EmptyResponse`、先到 `streaming_first_byte_timeout_secs` 时按 `Timeout` 失败，两者都保留跨渠道故障转移。限值失败与 EOF 失败必须携带 `pre_read_chunks` 快照（`upstream_response_body`），否则请求明细只剩合成 502 无法定位。#404 的请求明细曾因此无任何上游证据。
  - 未闭合 JSON 仅出现 EOF 型解析错误；`data:` 非 JSON 负载在扁平扫描里被跳过（块助手把整行为非 JSON 文本视为内容），该不对称只影响扁平负载非 JSON 的中转，仍按限值/deadline fail-closed。判定粒度是 `(event, data)` 逐字段：一个标准块里含多个 `data:` 行的事件会被逐条判定，因此不再命中块助手「拼接后不可解析 → 视为文本内容」的兜底；两者只在「各行都是完整 JSON 但都没有内容」的病态事件上分歧，此时新行为更严格（fail-closed），符合「控制事件不算成功」的契约。
  - Responses 中间事件仅忽略 item 级 `status=incomplete`；`response.*` 自定义 failure/cancel 的 `status=failed/cancelled/canceled` 及显式 error 仍是非成功终态。不得把这条 guard 扩大为忽略所有中间事件 status。合法 `response.completed`+`status=incomplete` 继续按本项目跨协议 bridge 语义处理。
  - 终态先在成功写出的 chunk 中确认。客户端当前 chunk 写失败时，只 drain 之前已写出的残留，再解析当前未送达 chunk 的 usage；后者不能反过来算送达。上游后续 transport error 不得抹去先前已送达的完整终态。移除 `response.body` 日志快照重扫兜底，保证日志关闭/1 KiB 截断/正常记录三种设置不改变成败或 token 统计。
  - 回归：`reverse_sse_noop_forwards_partial_chunk_before_eof`、`reverse_sse_flushes_complete_tail_before_transport_error`、`large_terminal_event_survives_every_network_chunk_size`、`partial_flattened_json_does_not_classify_quoted_field_tokens`、`large_flattened_terminal_reaches_client_independently_of_body_logging`、`charged_200_stream_keeps_real_non_success_terminal_outcomes`、`late_transport_error_does_not_erase_delivered_terminal_tail`。真实附件只在本地重放，不能提交包含用户对话的 fixture。补充回归：`flattened_events_with_a_final_blank_line_keep_usage`、`terminal_in_failed_write_is_not_counted_as_delivered`。首包探测侧（issue #404）：`streaming_first_chunk_commits_flattened_codex_relay_stream`、`streaming_first_chunk_commits_flattened_content_split_across_chunks`、`streaming_first_chunk_flattened_control_only_still_fails_closed`、`streaming_first_chunk_flattened_failure_envelope_is_protocol_error`、`streaming_first_chunk_tolerates_control_chunks_past_the_old_probe_limit`、`streaming_first_chunk_tolerates_fat_control_events_before_content`、`flattened_relay_stream_beyond_the_old_probe_bounds_reaches_the_client`。
  - 历史参考判断保留：参考项目对照（2026-09，针对本条专项审查而非完整 baseline 同步）：cc-switch 透传流（`response_processor.rs::create_logged_passthrough_stream`）逐 chunk 原样直出、不做终态判定、无 stream_outcome 概念，扁平流误判在其结构上不存在但 mid-stream 失败可见性也缺失；其 usage 收集同样按 `\n\n` 分块（扁平流下同样丢 usage）且透传 buffer 无上限；`codex.rate_limits` 等中转注入事件无任何处理。其跨协议桥接缺终态三分处理（complete / incomplete 合成 max_tokens / 空 截断 `stream_truncated`，commit `6940a4b2`、`650905af`）均在本项目已记录 baseline（`ebbf141f`）之前历史内，语义已被本项目 F 系列不变量覆盖。结论：无可吸收增量；后续出站重排任务可参考其「透传零改写零缓冲」取舍（例如 pipeline 无 outbound_stream 中间件时旁路直通，不进 buffering wrapper）。axonhub 对照（2026-09-03 专项审查）：其 `IsTerminalStreamEvent` 作用于 go-sse fork 已解析的 `StreamEvent`，该 fork（`wtj-0527/go-sse`，仅改 parser EOF 幂等）的 `splitFunc` 仍是标准「两个连续换行序列」分帧，扁平流在解析层即产出零事件，`StreamCompleted` 永不置位；其缺终态打捞路径（`InboundPersistentStream.Close` 聚合 chunks 后 `isCompletedAggregated` 判完成，commit `0947871d`，注释明确针对 Codex 强制流式上游）因 `responseChunks` 为空对扁平流不生效，同样会误判 incomplete，与本条修复无冲突。其 baseline 后增量 `35133b6e`（`ErrStreamIncomplete` 预提交可重试）、`3b7e8618`（metadata-only 预提交缓冲边界 1024 事件/8MB）、`49ade6f2`（兼容中转对非流请求返回完整 JSON 时按响应 Content-Type 分派 JSON 直通/SSE 聚合）、`86f9829e`（失败流 chunks 持久化）均属既有语义等价物或不同渠道形态（JSON 文档而非扁平 SSE），不逐行移植；打捞路径与本仓库 F-9 fail-closed（不得伪造 completed）相悖，明确不吸收。
  - 本轮仅只读核对 AxonHub `llm/pipeline/middleware.go` 的无 hook 原 stream 返回和 `internal/server/orchestrator/inbound.go` 的终态观察边界，未执行完整参考增量同步、未推进 baseline。扁平协议标准化重排不在本次修复内；没有实际改写时必须保持原始 wire 字节。
- 流中途 body 解码错误 demote 为干净 EOF（2026-09 issue #318）：上游 body 的 framing/decode 层在流中途放弃时（reqwest 0.12 统一映射为 `error decoding response body`；header-preserving raw 路径与 hyper-util fallback 路径暴露原始 `hyper::Error` Display，如 `error reading a body from connection` / `connection closed before message completed`），已 yield 并转发给客户端的字节仍然有效。`write_streaming_body` 用 `is_demotable_stream_body_error()` 识别这类错误并 demote 成干净流 EOF：`write_result` 保持 `Ok`、chunked terminator 正常发出、不注入合成 error event（否则合成 envelope 会跟在真实数据后面破坏客户端 SSE 解码），成败仍由「终态事件是否送达」的判定链决定——无终态仍 `Incomplete` 标红，终态恰在最后无尾随分隔 chunk 时由 `drain_terminal` 补判转绿。demote 时把原始错误写进 `response.note` 保证请求日志可区分。idle 超时、hyper channel closed 等其他传输错误保持硬失败。客户端对照：Codex 把流缺终态视为 transient `StreamDisconnected` 自动重试，干净 EOF 与合成 error event 对它等价；cc-switch 透传流对 mid-stream 错误原样 yield（连接级中断），本仓库 demote + 终态判定是独立设计。回归测试：`runtime/http_io.rs` 的 `stream_body_decode_error_*` 与 `demotable_stream_body_error_covers_both_upstream_http_paths`。
- 强制 `Accept-Encoding: identity`。
- 按 provider `auth_strategy` 注入鉴权。
- `OpenAiChat` / `OpenAiResponses` 默认 Bearer。
- Gemini 根据 key 形态使用 Google API key 或 OAuth。
- Anthropic target 保持 Anthropic API key 或 provider meta 指定的 Bearer 语义。
- Anthropic platform、Codex official、Copilot 会继续注入各自 runtime adapter 需要的 header。

入站 content-encoding 处理：

- 支持 `gzip` / `x-gzip` / `deflate` / `br` / `zstd` / `zst`，含堆叠编码（按 RFC 9110 反向解码）。
- 每一解码层都通过 bounded `Read` helper 在读取过程中执行 16 MiB 输出上限；入站请求与非流式上游响应使用相同上限，禁止先无界 `read_to_end` / `decode_all` 再检查。
- `deflate` 先按 RFC 9110 尝试 zlib wrapper；只有格式解码失败才回退 raw deflate，输出超限必须立即返回，不能重复解码。
- 解压成功后剥离 `content-encoding`、`content-length`、`transfer-encoding`、`etag`、`content-md5` 等已失效的实体头。
- 不支持或解压失败时返回 `400 invalid_request`，不能把压缩字节透传给 JSON 解析或上游。
- 非流式上游响应与 SSE 聚合路径（非流客户端、compaction、aux）若仍带 content-encoding，runtime 在读 body 后先解压并清实体头；流式路径优先 `Accept-Encoding: identity`，上游仍返回压缩字节时按 §19.4 D 的同协议直通 / 跨协议 fail-closed 规则处理。
- 隐私策略开启时流式压缩响应是例外：gzip/x-gzip 必须先由 `content_encoding::decode_gzip_body_stream` 有界流式解压（逐 member 校验 CRC32/ISIZE 尾部并支持串联 member；尾部缺失或损坏必须报错，禁止在首个 member 结束时静默收流）并清除实体头，再执行占位符还原；其它编码在首个 body 字节前 fail-closed。不能把压缩字节直接交给 SSE 还原器（UTF-8 解析失败会破坏直通），也不能跳过还原（请求侧占位符会泄漏给客户端）。回归 `privacy_restores_a_gzip_compressed_sse_stream`。

## 13. Runtime side stores

跨 HTTP 请求的兼容状态不在 transformer 内，统一放在 `runtime/side_stores/`。

### 13.1 CodexHistoryStore

文件：`runtime/side_stores/codex_history.rs`

职责：

- 记录 OpenAI Responses response 中的 `function_call`、`custom_tool_call`、`tool_search_call` 等 call item。
- 用 response id 做主索引，用 call id 做二级索引。
- 后续 Codex request 如果只带 `previous_response_id` / `function_call_output`，或只有可唯一匹配的 call id，则在转换前补回前序 assistant call item。
- 当前补全目标是 `OpenAiResponses -> OpenAiChat` 和 `OpenAiResponses -> AnthropicMessages`。这两个 target 都要求工具结果前有同轮可见的 assistant 工具调用；Responses 上游本身可以靠 `previous_response_id` 取服务端历史，所以同协议 Responses target 不补。Gemini target 使用 `GeminiShadowStore` 在转换后的 Gemini body 上回放上一轮 model `functionCall`，不复用 `CodexHistoryStore`。
- Codex history 的旁路 SSE parser 与 Gemini shadow parser 都必须在 `\n\n`、`\r\n\r\n` 同时存在时消费物理位置最早的 delimiter；混合行尾不能把多个事件合并成一个 block。两个 side store 都由同名 `takes_physically_earliest_sse_delimiter` 回归测试锁定。

边界：

- 只作为 runtime 兼容缓存。
- 不写数据库。
- 不进入 request log 的 Source of Truth。
- 容量上限是 512 个 cached responses。

### 13.2 GeminiShadowStore

文件：`runtime/side_stores/gemini_shadow.rs`

职责：

- 记录 Gemini response candidates 中带 `thoughtSignature` 的 model content/functionCall（含只有 part 签名或工具调用的 turn）。
- 占位签名 `DEFAULT_GEMINI_THOUGHT_SIGNATURE` / `GEMINI_SKIP_THOUGHT_SIGNATURE` 视为缺失签名：录制侧跳过占位签名不写入 cache，补签只替换缺失/占位签名，绝不覆盖已有真实签名；文本/functionCall 合并复制签名同样过滤占位，文本合并使用严格前缀增长（`incoming.len() > current.len() && incoming.starts_with(current)`）保留重复字符与短后缀。
- 回放：后续发往同 provider/session 的 Gemini request 如果只有 `functionResponse` 且缺少对应 model `functionCall`，就在首个 `functionResponse` 前插入最近匹配的 signed model turn。匹配优先按完整 `tool_call_id` 集合（turn 的带 id 调用集合非空、数量与请求 `functionResponse`/`tool_call` 的 id 集合一致且全部命中），否则按工具名匹配最近 turn（请求中任一名称命中），请求不带 id 时取最近 turn。
- 补签：已有 model `functionCall` 但缺 `thoughtSignature`（或只有占位签名）时回填签名，优先按 `(session, tool_call_id)` 查独立签名缓存，再按 `(name, canonical args)` 匹配已记录 turn，最后仅在会话内该 name 对应的签名唯一时按名称回退。
- 流式记录：`record_gemini_sse_stream` 逐帧累积合并（文本按 `thought` 维度合并累计快照，`functionCall` 仅按原生 id 合并/更新，重复的匿名已签调用去重），流结束时只写入一条完整 assistant turn，避免中间态帧重复占用 turn 队列。

session key 来源（转换前从原始客户端入站请求提取，`gateway_session_id_hint`）：

- header（按顺序，大小写不敏感，trim 后非空）：`x-ai-toolbox-session-id`、`x-claude-code-session-id`、`claude-code-session-id`、`session_id`、`x-session-id`、`session-id`、`x-conversation-id`、`chatgpt-conversation-id`、`thread-id`、`x-codex-thread-id`。
- **明确排除 `chatgpt-account-id`**：账号级 ID 会让同账号下的并发会话共享 shadow store 与 `prompt_cache_key`。
- body 优先解析原始客户端请求体（`request.body`），无命中时才回退转换后的上游 body：`/metadata/user_id` 字符串先尝试解析为 JSON 并取 `session_id`，非 JSON 时取最后一个 `_session_` 之后的非空后缀；随后按顺序读取 `/metadata/session_id`、`/metadata/conversation_id`、`/extra_body/session_id`、`/previous_response_id`、`/cachedContent`。
- session key 为 `(provider.id, session_id)`。

边界：

- 只在有可靠会话线索时记录/回放；无有效 session hint 时不记录也不回放。
- 不使用 `"default"` 之类全局 session，避免跨会话污染。
- 容量上限是 200 sessions，每个 session 256 turns（会话按最近访问更新顺序，超出时淘汰最久未访问会话；单 session 超限时淘汰最旧 turn）。
- 独立 `(session, tool_call_id)` 签名缓存上限 4096 条 / 16 MiB（FIFO 淘汰；更新已存在 key 会刷新其顺序；单条超过字节预算则跳过），独立于 turn/session 淘汰，长工具历史补签优先使用。
- 只驻留内存，不写数据库，不进入 request log 的 Source of Truth。

### 13.3 InvalidResponsesCipherStore

文件：`runtime/side_stores/responses_cipher.rs`

职责：

- 在最终 target 是 OpenAI Responses 且上游明确报告 `invalid_encrypted_content` / `param=encrypted_content` 等验证错误时，记录本次被拒绝的具体 reasoning `encrypted_content`。
- 缓存键使用“provider 运行时配置指纹 + `SHA-256(encrypted_content)`”，不保存完整密文。配置指纹覆盖 provider id、CLI、Base URL、target protocol、profile/endpoint 和鉴权身份等会改变实际上游的字段。
- 后续发往同一 provider 配置的 Responses body 只预删除已知失效的 reasoning item；新密文、其它 provider 或配置变化后的同值密文继续正常探测。
- 完整 token、前后缀省略 token 和单候选 fallback 都必须唯一命中后才能写入负缓存；多候选歧义时可完成当前请求的一次性恢复，但不能批量污染跨请求缓存。
- 错误消息除密文 token 外还会提取被点名的 reasoning `item.id`（如 `rs_...`，覆盖独立 cipher-token 短 id 及 `item ` 后带引号/反引号的写法），按 item id 精确匹配当前请求中对应 reasoning item 的 `encrypted_content`；唯一命中才缓存，同一 id 对应多个不同密文时视为歧义不缓存。

边界：

- 只驻留内存，不落数据库、不修改磁盘会话，也不成为 request log 的 Source of Truth。
- 全局容量上限是 4096 个摘要键，按插入顺序淘汰。
- 这是 runtime 反应式兼容缓存，不是 transformer 的 provider-local signature sidecar。Transformer 仍负责同 provider roundtrip 时保留 `encrypted_content`，不能主动判断某个上游能否验证它。
- xAI namespace restore map 不属于 side store；它由原始请求现场推导，保存在 `PreparedUpstreamBody`，只服务同一次 request/response。
- 整流器重建正文（尤其解包自家 compaction capsule 后）会还原明文，重试发送前必须重新经过 `privacy.prepare`；2xx 失败信封若带 `Content-Encoding` 先解压并剥离实体头再检测；SSE 首包整流返回“无需改写”且本轮输入末尾是加密子 agent 任务、或剥 reasoning 重试后再次被拒时，都直接本地 400 终态（RECT-023），不重试、不 failover、不扣健康。

## 14. Provider 兼容不属于 transformer

很多“看起来像协议转换”的逻辑实际在 runtime provider adapter 层。当前代码的分界是：

| 能力 | 所在层 | 原因 |
|---|---|---|
| Anthropic <-> Chat/Responses/Gemini 结构互转 | `transformer` | 协议 payload 语义 |
| `apiFormat=ollama/chat` | `runtime` | 最后一跳 wire format 是 Ollama `/api/chat`，IR 仍按 OpenAI Chat |
| Copilot Chat/Responses 动态切换 | `runtime` | 取决于 provider type、模型名、token/header |
| Copilot token exchange 和 fingerprint headers | `runtime` | Provider auth/header 行为 |
| Anthropic Bedrock/Vertex URL/header/body 清理 | `runtime` | 平台差异，不是 Anthropic Messages 协议本身 |
| Codex official Responses body/header 兼容 | `runtime` | 官方上游约束，不是通用 Responses 协议 |
| Codex 第三方 native Responses 历史修复 | `runtime/compat/codex_responses.rs` | 只针对非 CodexOfficial 的 Responses 直通上游；依赖 provider type/model 与请求历史，不进入通用转换 |
| xAI native Responses namespace/sanitize | `runtime/compat/xai_responses.rs` | 只针对 xAI 严格 Responses endpoint 的 provider 方言 |
| DeepSeek legacy `/beta/completions` | `runtime` | Legacy completions 不属于聊天转换矩阵 |
| Bailian Chat SSE 过滤 | `runtime` | Provider stream quirk |
| Responses invalid encrypted content 恢复 | `runtime` rectifier + side store | 依赖上游错误和 provider 配置身份，不是公共协议映射 |
| OpenAI Chat `reasoningField` 策略 | `runtime` | provider meta 决定最终字段 |
| Codex -> Chat 多 vendor reasoning/thinking 参数矩阵 | `runtime` | provider meta/provider type 兼容 |
| text-only 模型图片块替换 | `runtime` | provider/model 能力策略 |
| `defaultMaxTokens` 限制 | `runtime` middleware | provider meta 策略 |
| 有损转换检测 | `transformer` 检测，`runtime` 执行策略 | detector 是纯函数；是否拒绝取决于 settings/header |

新增 provider-specific 规则时，优先放 runtime/provider adapter 或 middleware；不要把 provider type、base URL、API key 字段、model catalog 等信息引入 `transformer`。

### 14.1 渠道定义如何进入 runtime

Claude / Codex / Grok / Gemini CLI 渠道表单里的内置供应商 profile 使用同一份 Gateway profile catalog。仓库内的 bundled 默认数据是 `tauri/resources/gateway_provider_profiles.json`，后端 `provider_profiles.rs` 会优先读取 app data 下缓存的 `gateway_provider_profiles.json`，缓存无效或不存在时再 fallback 到 bundled 默认数据；`web/app/providers.tsx` 启动时先 `loadCachedGatewayProviderProfiles()`，再后台 `fetchRemoteGatewayProviderProfiles()` 刷新前端共享 store。

后端 `SUPPORTED_PROFILE_TOOLS`（`provider_profiles.rs`）固定为已验证内置 endpoint 的 `claude | codex | grok | gemini` 四个 tool，承担 catalog 校验与远端 diff 的工具集合不变式。`gateway_provider_profiles.json` 的 `tools.<tool>` 节点分别描述各 CLI 表单可选的 endpoint：bundled catalog 当前覆盖 claude / claude_desktop / codex / grok / gemini（Claude Desktop 复用同一 catalog 的 `tools.claude_desktop` 节点）。前端共享类型 `GatewayProviderToolKey` 额外接受 `kimi`，但 bundled catalog 没有 `tools.kimi` 节点——Kimi 暂无已验证内置 endpoint，runtime 的 `gateway_profile_tool_for_cli` 对 Kimi 返回 `None`，原生 Kimi 路由上已保存的 `gatewayProfile` 引用不会解析（插件 Agent 路由 `/agent/<id>/*` 按记录声明的白名单 tool 解析，见下文）；后续为 Kimi 提供内置 endpoint 时，必须同时补 `SUPPORTED_PROFILE_TOOLS`、catalog `tools.kimi` 节点和该函数，不能只改一端。渠道下拉本身就是关联内置渠道的入口，不需要额外“关联内置渠道”按钮。

用户选择某个 Claude / Codex / Grok / Gemini profile endpoint 并保存 provider 时，provider `data.meta` 不再固化 endpoint/profile 上的派生兼容快照，而是保存稳定引用：

```json
{
  "gatewayProfile": {
    "tool": "gemini",
    "profileId": "deepseek",
    "endpointId": "openai_chat"
  }
}
```

`profileId`、`tool` 和 `endpointId` 因此是持久化公共 ID，不是可随意重命名的展示字段。`provider_profiles.rs::validate_gateway_provider_profile_compatibility()` 要求新 catalog 保留上一份有效 catalog 中已有的 profile、受支持 tool 和 endpoint ID：允许新增 ID，也允许修改 label、Base URL、providerType、默认 endpoint 和其它非 ID 元数据；删除或 rename 既有 ID 会拒绝远端 catalog 激活，并继续使用上一份 active/cache/bundled catalog。不兼容缓存会记录 warning 并回退 bundled defaults。确需 breaking rename 时必须先提供 alias 或显式 migration，不能让 reference-only provider 静默退化到 `category=custom`。

Base URL 是用户可编辑连接地址，仍保存在各 CLI 自己的 `settingsConfig` 中；它不是 endpoint 身份，也不参与内置渠道回显或刷新判断。`providerType + apiFormat` 也不是内置渠道身份，因为同一供应商类型和同一 API 格式下可能存在 cn/global/coding 等多个 profile 或 endpoint 变体。它只作为 legacy provider 的唯一匹配辅助：旧 provider 没有 `gatewayProfile` 时，前端最多在 `providerType + apiFormat` 唯一命中一个 endpoint 时自动回显内置渠道；多匹配或缺字段时回显为自定义渠道，等待用户从渠道下拉显式选择。

后续 runtime 每次读取 provider 时，`runtime/providers.rs::provider_meta_from_record()` 会先解析 `data.meta.gatewayProfile`，再从当前 app data cache 或 bundled `gateway_provider_profiles.json` 动态 resolve profile/endpoint，生成本次请求使用的 effective meta：

- `providerType`：来自 `profile.providerType`，例如 `deepseek`、`openrouter`、`bailian`、`ollama`、`github_copilot`。这是供应商专属兼容的主要识别键，但它是解析结果，不是 UI 渠道身份。
- `apiFormat`：来自 `endpoint.apiFormat`，例如 `openai_chat`、`openai_responses`、`anthropic_messages`、`gemini_native`，以及 `ollama/chat` 这类 runtime wire adapter 信号。它决定 `UpstreamProvider.target_protocol`，不表示入站 CLI 协议。
- `apiKeyField`：优先 `endpoint.apiKeyField`，再 fallback `profile.apiKeyField`。
- `reasoningField`：优先 `endpoint.reasoningField`，再 fallback `profile.reasoningField`。
- `codexChatReasoning`：只在原生 CLI 路由且 `gatewayProfile.tool === "codex"` 时从 endpoint/profile 解析；Gemini CLI 即使复用 Codex 同 target endpoint，也不能从 profile 应用或持久化这个 Codex-only 配置；插件 Agent provider 路由即使声明 `tool: "codex"` 也不从 profile 注入该字段（保持 `None`）。后续 fallback inference 仍可由明确 effective `providerType/apiFormat` 触发。
- `defaultMaxTokens`：优先 endpoint，再 fallback profile，由 runtime middleware 在最终目标协议 body 上补齐或截断对应 token 字段。
- `imageInputPolicy`、`textOnlyModels`、`imageCapableModels`、`allowTextOnlyModelHeuristic`：优先 endpoint，再 fallback profile，驱动发送前预测式图片兼容策略。
- `isFullUrl`、`promptCacheKey`、`costMultiplier`、`pricingModelSource`：继续作为 provider 自身的用户/运行态覆盖项保存在 `data.meta`，不会被 profile 覆盖。

如果 `gatewayProfile` 缺失、tool 不匹配或 catalog 解析失败，runtime 保留 legacy `data.meta.providerType` / `apiFormat` / `reasoningField` / `codexChatReasoning` 等旧字段，保证存量数据继续可用；但新保存的内置渠道不应再写这些派生快照。正常 catalog 更新不能再造成 profile/endpoint 消失，因为不兼容更新会在激活前被拒绝。

插件 CLI Agent provider（`/agent/<id>/*`，记录位于 `cli_provider` 的 `agent:<id>` scope）同样可以保存 `meta.gatewayProfile`。入站路由借用的 `GatewayCliKey` 只决定协议管线（例如 `/agent/antigravity_cli/v1/chat/completions` 借 Kimi、`/v1/responses` 借 Grok），`runtime/providers.rs::load_agent_candidate_providers()` 通过 `provider_meta_from_record_inner(..., allow_reference_tool=true)` 按记录自身声明的 `gatewayProfile.tool` 解析：要求 `tool` 非空且经 trim + 小写后通过 `provider_profiles::is_supported_profile_tool()`（`SUPPORTED_PROFILE_TOOLS`：`claude` / `codex` / `grok` / `gemini`）白名单校验，再用该 `tool` + `profileId` + `endpointId` 调用 `find_gateway_profile_endpoint()`，按同一套规则填充 `providerType`、`apiFormat`、`apiKeyField`、`reasoningField`、`defaultMaxTokens`、`imageInputPolicy`、`textOnlyModels`、`imageCapableModels`、`allowTextOnlyModelHeuristic`。该路径不注入 Codex-only `codexChatReasoning`（始终为 `None`），`kimi`、`unknown` 或未列入白名单的 `claude_desktop` 会被忽略并保留 legacy meta。解析后的 effective meta 与记录覆盖项会像原生 CLI 一样进入 `UpstreamProvider`：`metadata.api_key_field` 传给 `auth_strategy_for_target_protocol()`，Anthropic target 还会按 `anthropic_platform_uses_bearer_auth(&metadata)` 切到 Bearer；`metadata.is_full_url` 传给 `normalize_provider_base_url(record.base_url, metadata.is_full_url)`；`metadata.model_rewrites` 进入 `model_mapping.rewrite_rules`；`UpstreamProvider.target_protocol` 仍由 `AgentProviderRecord.api_format` 决定。原生 CLI 路由仍走 `allow_reference_tool=false` 的 `apply_gateway_profile_reference()`（`gatewayProfile.tool` 必须匹配 `gateway_profile_tool_for_cli(cli_key)`，行为不变）。回归：`agent_provider_resolves_gateway_profile_reference_across_borrowed_cli_key`、`agent_provider_resolves_profile_endpoint_compat_fields`、`agent_provider_ignores_unsupported_gateway_profile_tool`、`agent_provider_longcat_anthropic_profile_uses_bearer_auth`、`agent_provider_applies_api_key_field_is_full_url_and_model_rewrites`、`provider_profiles::tests::supported_profile_tool_whitelist_matches_verified_catalog_tools`。

前端合并点：

- `web/features/coding/claudecode/components/ClaudeProviderFormModal.tsx::mergeGatewayMetaIntoProviderMeta()`
- `web/features/coding/codex/components/CodexProviderFormModal.tsx::mergeGatewayMetaIntoProviderMeta()`
- `web/features/coding/grok/components/GrokProviderFormModal.tsx::mergeGatewayMetaIntoProviderMeta()`
- `web/features/coding/geminicli/components/GeminiCliProviderFormModal.tsx::mergeGatewayMetaIntoProviderMeta()`
- `web/features/coding/agent_cli/components/AgentProviderFormModal.tsx::handleOk()`（调用 `mergeGatewayProfileReferenceIntoMeta()`）

后端读取点是 `runtime/providers.rs::provider_meta_from_record()`，它同时兼容 snake_case 和 camelCase 字段，把 JSONB 中的 `data.meta` 解析成 `ProviderGatewayMeta`。如果 effective `providerType` 为空，当前代码会 fallback 到 provider record 的 `category`；这个 fallback 只用于 legacy 兼容，自定义渠道不要靠模型名或 base URL 伪造供应商身份。

`gateway_provider_profiles.json` 里的 `compat` 对象只是 profile/catalog 层的描述信息，例如 `openaiChat: ["deepseek_json_schema", "deepseek_thinking"]`；runtime 不直接读取这个对象执行逻辑。`provider_profiles.rs::SUPPORTED_COMPAT_RULES` 为每个 tag 静态登记 `runtime_owner + test_name`，catalog 校验要求登记证据非空，单元测试还会确认名称唯一且 owner/test 符号确实存在于 runtime 源码。真正触发规则的仍是由 `gatewayProfile` 动态解析出的 effective `providerType`、`apiFormat`、`reasoningField`、`codexChatReasoning` 等字段，或 legacy provider 已显式保存的同名 meta 字段；静态登记不能演变成 JSON 驱动的动态执行引擎。

### 14.2 执行位置和顺序

`build_upstream_body_for_provider()` 会先构造 request-scoped pipeline，并在协议转换前运行 inbound middleware；真正的 provider-specific body 兼容发生在协议转换完成后、发送给上游前的 outbound body 阶段。pipeline 构造入口是：

```rust
build_provider_pipeline(provider_meta, conversion_route, target_protocol, skip_outbound_adapter)
```

当前 pipeline 的 outbound body middleware 顺序是：

1. `OutboundAdapterCompatMiddleware`
2. `BillingHeaderCchMiddleware`
3. `EnsureMaxTokensMiddleware`，仅当 provider meta 显式声明 `defaultMaxTokens > 0` 时加入

`OutboundAdapterCompatMiddleware` 调用：

```rust
apply_outbound_adapter_compat_value(
    body,
    conversion_route,
    target_protocol,
    provider_meta,
)
```

它处理的是“最终发给上游 provider 的 body”。因此无论请求是直通、Claude -> Chat、Codex Responses -> Chat、Gemini -> Anthropic，provider-specific 规则都只看最终 `target_protocol` 和当前 `provider_meta`。这也是为什么 DeepSeek Chat 的差异不属于 transformer：transformer 只负责把 payload 转成 OpenAI Chat 形态；DeepSeek 是否接受某些 Chat 字段，是上游渠道兼容问题，由 runtime adapter 最后一跳处理。

`apply_outbound_adapter_compat_value()` 的大致顺序：

1. `filter_private_outbound_fields()` 移除 `_` 开头的内部私有字段，但保留 JSON Schema 里的属性名。
2. `runtime/compat/provider_kind.rs::ProviderBodyCompat::from_provider_meta()` 根据 `providerType + target_protocol` 识别供应商方言；target guard 与 alias 集中在该小模块，`upstream.rs` 保留请求/响应主编排。
3. `ReasoningFieldPolicy::from_provider_meta()` 根据 `reasoningField` 和 provider fallback 计算 Chat reasoning 字段策略。
4. 读取 effective meta 中的 `codexChatReasoning`；没有配置时，才根据明确的 effective `providerType/apiFormat` 做窄范围推导。
5. `apply_provider_body_compat_before_generic()` 先做 provider 专属 body 改写。
6. 如果 target 是 OpenAI Chat，执行 Codex -> Chat 多供应商 reasoning/thinking 参数映射。
7. 如果 target 是 OpenAI Chat，执行通用第三方 Chat 兼容清理，例如 `developer` 转 `system`、instruction 消息按来源方向排布（Anthropic/Claude Code 来源只合并前导连续块，块之后的 system 原位降级为 `user`；其余来源与直通 body 一律合并到首条，见 §19.7 F-15）、过滤 Responses custom tool、清理常见不支持字段。
8. 对发生协议转换的请求，清理无 tools 时的 `tool_choice` / `parallel_tool_calls` 等控制字段。
9. `apply_provider_body_compat_after_generic()` 做必须在通用清理后执行的 provider 规则。
10. 如果 target 是 OpenAI Chat，执行 `reasoningField` 策略和 DeepSeek 最终 reasoning 门控。
11. 执行图片/多模态预测式替换策略。
12. 如果是 Ollama，最后把 OpenAI Chat body 投影成 Ollama `/api/chat` wire format。

### 14.3 供应商方言识别

`runtime/compat/provider_kind.rs::ProviderBodyCompat` 是当前 provider-specific body 兼容的核心枚举。`ProviderBodyCompat::from_provider_meta()` 先看 `providerType`，并且会结合 `target_protocol` 判断某些同名 provider type 的实际平台：

| `providerType` / 条件 | target protocol | `ProviderBodyCompat` | 说明 |
|---|---|---|---|
| `deepseek` | 任意相关 target | `DeepSeek` | DeepSeek Chat / Anthropic 兼容规则；Responses target 另有 summary-only reasoning 兜底 |
| `moonshot`、`kimi` | 任意相关 target | `Moonshot` | Kimi/Moonshot Chat 的 JSON Schema/固定采样/$ref 兼容和 usage 语义；不再注入 tool reasoning，Anthropic 历史保持原样 |
| `zai`、`zhipu`、`glm`、`bigmodel` | OpenAI Chat 等 | `Zai` | GLM/Z.ai Chat 参数兼容 |
| `doubao`、`volces` | OpenAI Chat/Responses | `Doubao` | 火山/豆包 metadata、thinking 字段兼容 |
| `xai`、`grok` | OpenAI Chat | `Xai` | xAI/Grok Chat 不支持字段清理和空 delta 过滤；`grok-4.5+` / `grok-build-*` 保留 `reasoning_effort` |
| `xai`、`grok` | OpenAI Responses native passthrough | `Xai` + `runtime/compat/xai_responses.rs` | namespace 展平/恢复、严格字段和 tool type 清理 |
| `longcat` | OpenAI Chat/Anthropic | `Longcat` | LongCat 平台差异 |
| `modelscope` | OpenAI Chat/Responses | `ModelScope` | ModelScope 不支持 metadata 等字段 |
| `bailian`、`dashscope`、`aliyun` | OpenAI Chat | `Bailian` | DashScope/Bailian tool call 和 SSE 过滤 |
| `mimo`、`xiaomi-mimo` | OpenAI Chat/Anthropic | `Mimo` | MiMo reasoning/tool thinking 兼容 |
| `openrouter` | OpenAI Chat | `OpenRouter` | reasoning object / reasoning field 策略 |
| `bedrock`、`anthropic-bedrock`、`aws-bedrock` | Anthropic Messages | `AnthropicBedrock` | Bedrock Claude Messages path/body/header 兼容 |
| `vertex`、`anthropic-vertex`、`claude-vertex` | Anthropic Messages | `AnthropicVertex` | Anthropic Vertex path/body/header 兼容 |
| `vertex`、`google-vertex`、`gemini-vertex` | Gemini Native | `GeminiVertex` | Gemini Vertex function id 清理 |
| `codex`、`openai-codex`、`chatgpt-codex`、`codex-official` | OpenAI Responses | `CodexOfficial` | Codex 官方上游 Responses body/header 兼容 |
| `copilot`、`github-copilot`、`githubcopilot` | Chat/Responses dynamic | `Copilot` | Copilot 动态 target、token exchange、fingerprint header、body 兼容 |
| `ollama` 或 `apiFormat=ollama/chat` | OpenAI Chat | `Ollama` | 最后一跳投影到 Ollama `/api/chat` |

注意 `providerType=vertex` 不是单独足够的信息：Anthropic target 下是 Anthropic Vertex，Gemini target 下是 Gemini Vertex。判断必须带上 target protocol。

### 14.4 DeepSeek OpenAI Chat 示例

选择 DeepSeek 的 Codex OpenAI Chat endpoint 时，provider 只持久化引用：

```json
{
  "gatewayProfile": {
    "tool": "codex",
    "profileId": "deepseek",
    "endpointId": "openai_chat"
  }
}
```

runtime 读取 provider 时会从当前 profile catalog 解析出本次请求使用的 effective meta：

```json
{
  "providerType": "deepseek",
  "apiFormat": "openai_chat",
  "codexChatReasoning": {
    "supportsThinking": true,
    "supportsEffort": true,
    "thinkingParam": "thinking",
    "effortParam": "reasoning_effort",
    "effortValueMode": "deepseek",
    "outputFormat": "reasoning_content"
  }
}
```

这条请求的链路是：

1. `runtime/providers.rs` 先把 `gatewayProfile` 解析为 effective `apiFormat=openai_chat`，再得到 `UpstreamProvider.target_protocol = OpenAiChat`。
2. 如果入站不是 OpenAI Chat，例如 Codex Responses，则先由 transformer 做普通 `OpenAiResponses -> OpenAiChat` 结构转换。
3. 转换后的 Chat body 进入 `OutboundAdapterCompatMiddleware`。
4. `ProviderBodyCompat::from_provider_meta()` 看到 `providerType=deepseek`，得到 `ProviderBodyCompat::DeepSeek`。
5. DeepSeek Chat 专属规则开始执行。

当前 DeepSeek OpenAI Chat body 兼容包括：

- `response_format.type=json_schema` 改写成 `json_object`，并移除 `json_schema` payload，避免 DeepSeek Chat 兼容接口不接受 OpenAI JSON Schema wrapper。
- 根据 `reasoning_effort` 写入 `thinking.type`：
  - `none` / `off` / `disabled` -> `thinking.type="disabled"`，同时移除 `reasoning_effort` 并清理 assistant 历史 reasoning 字段。
  - 其它值 -> `thinking.type="enabled"`，并把 Codex/OpenAI effort 映射成 DeepSeek 接受的 `high` 或 `max`（`max`/`ultra` 映射为 `max`）。
- 通用 Chat 清理时，DeepSeek 是少数会保留 `reasoning_effort` 的 provider；其它普通 Chat provider 默认会删除该字段，除非显式 `codexChatReasoning` 声明需要保留，或用户对该 provider 显式设置 `meta.preserveReasoningEffort=true`（Codex 供应商表单的「透传推理强度」开关，issue #412；`false` 强制删除）。
- 通用 Chat 清理后，DeepSeek 还会再做一轮 assistant 历史 reasoning 门控：
  - assistant 历史里有非空 `tool_calls` 时，保留或回填 `reasoning_content`，缺失时用 `"tool call"` 兜底。
  - assistant 历史没有 tool call 时，移除 `reasoning_content` 和 `reasoning`，避免纯文本 assistant 历史在 DeepSeek Chat 里触发 schema 兼容错误。
- Responses custom tool 的 Chat 兼容扩展会在通用 Chat 清理中被过滤，只保留普通 OpenAI Chat `function` tools/tool_calls。

DeepSeek Anthropic target 也属于 runtime provider body compat，不属于 transformer。`providerType=deepseek` 且 target 是 Anthropic Messages 时，runtime 会：

- 规范化 Anthropic tool thinking 历史，避免工具调用历史里的 thinking/signature 形态被供应商拒绝。
- 当 `thinking.type="disabled"` 时，移除 `reasoning_effort` 和 `output_config.effort`，保留其它 `output_config` 字段。
- 过滤非 Direct/非 Bedrock 平台不支持的 Anthropic native `web_search` tool。

DeepSeek legacy OpenAI Completion API 更不是 transformer 路径。Codex/OpenAI `/v1/completions` 或 `/completions` 入站走 runtime passthrough；当 provider 是 DeepSeek 时，URL 会从普通 `/v1/completions` 改到 DeepSeek `/beta/completions`，且不会套 OpenAI Chat body adapter。

### 14.5 Provider 兼容架构摘要

逐 provider/channel 的当前入参兼容、出参兼容、默认行为、开关、源码位置和测试位置以 [`docs/gateway-provider-compatibility.md`](gateway-provider-compatibility.md) 为准。本节只保留架构层结论：参考项目里的供应商 wire/API 方言要明确落在 Gateway runtime/provider compat 层，不能把 provider type、base URL、model catalog、header/auth 或 endpoint 差异下沉到 `transformer`。

对照参考项目后，结论不是“把参考实现的所有启发式都塞进 transformer”。参考项目里大量规则通过 provider name、base URL、model id 启发式触发；AI Toolbox 当前更保守：Claude / Codex / Grok / Gemini CLI 内置渠道只在 provider `data.meta.gatewayProfile` 保存 profile/endpoint 引用，runtime 再从最新 profile catalog 解析出 `providerType/apiFormat`、Codex Chat reasoning、图片策略等 effective meta；自定义渠道默认不靠模型名或 Base URL 猜供应商。

因此判断“是否缺失”要分两类：

| 类型 | AI Toolbox 当前状态 | 说明 |
|---|---|---|
| Claude / Codex / Grok / Gemini CLI 内置 profile 里已有 `providerType` 的供应商 | 基本已有 runtime 触发点 | 用户选择内置 endpoint 并保存后，provider `data.meta.gatewayProfile` 会记录 profile/endpoint 引用；runtime 按当前 catalog 动态解析供应商身份和兼容参数。Gemini CLI 共享同一份 `tools.gemini` endpoint，但 runtime 不会从 profile 给 Gemini 应用 Codex 专属 `codexChatReasoning`；OpenAI Chat target 的 fallback inference 仍以明确 `providerType/apiFormat` 为准。 |
| Gemini CLI 表单里的普通自定义渠道 | 只写 `meta.apiFormat`，不写 `gatewayProfile` | 如果用户手动填 DeepSeek/OpenRouter/Qwen 兼容 endpoint 但没有选择内置 profile，通常不会得到 effective `providerType`，因此只能获得通用协议转换，不能获得单供应商方言兼容。 |
| 用户手动创建的 custom provider | 默认只做通用协议转换和通用 provider compat | 即使模型名包含 `deepseek`、`qwen`、`glm`、`minimax`，也不会自动套内置供应商规则；这是为了避免把聚合商或私有中转误判成官方方言。 |

以下清单是架构层的归属摘要，用于说明这些行为应放在 runtime/provider compat，而不是 transformer。逐项当前事实和测试索引维护在 `docs/gateway-provider-compatibility.md`：

| 供应商 / 平台 | 参考项目行为 | AI Toolbox 当前放置位置和兼容逻辑 | 缺口 / 注意事项 |
|---|---|---|---|
| DeepSeek | Claude Anthropic endpoint 会修正 tool_use 历史 thinking；OpenAI Chat 会处理 JSON schema、thinking/reasoning；legacy completions 转 `/beta/completions`。 | `ProviderBodyCompat::DeepSeek`。Chat target：`response_format.type=json_schema` 降成 `json_object`；按 `reasoning_effort` 写 `thinking.type`；映射 effort 到 `high/max`；保留或回填 assistant tool call 的 `reasoning_content`，纯文本 assistant 历史移除 reasoning 字段。Anthropic target：规范化 tool thinking 历史，`thinking.disabled` 时移除 `output_config.effort` / `reasoning_effort`。Responses target：通用清理后执行 `apply_deepseek_responses_reasoning_summary_fallback`，无信封且无 `content`/密文的 summary-only reasoning 项转写为 `content: [{"type":"reasoning_text",...}]` 并清空 `summary`；已有 `content`/密文及原生直通不改写。Legacy completions：runtime 改写 URL 到 `/beta/completions`。 | Claude/Codex/Grok/Gemini 内置 DeepSeek profile 已覆盖。自定义 DeepSeek-like Chat 如果没有 `providerType=deepseek`，只会走通用 Chat 清理，不会套 DeepSeek 最终 reasoning 门控或 Responses summary 兜底。 |
| Moonshot / Kimi | reasoning vendor hints 下保留 tool-call reasoning_content；Anthropic 历史 tool_use 前补 thinking。 | `ProviderBodyCompat::Moonshot`。Chat target：JSON schema 降成 `json_object`、固定采样剥离、`$ref` 兄弟节点包装；不再回填缺失 `reasoning_content`。Anthropic target：保持 tool thinking 历史原样（不注入占位 thinking、不剥离签名，cc-switch `c8262476`）。usage 解析层还对 Moonshot/Kimi Anthropic-compatible 的 `cached_tokens` 和负 input token 折扣做 provider-aware 处理。Codex -> Chat reasoning 矩阵使用 `thinking` + `reasoning_content`。 | 已覆盖 Claude/Codex/Grok/Gemini profile。注意 usage 兼容不属于 transformer，也不应在成本层二次扣减缓存 token。 |
| Z.ai / GLM / 智谱 | Codex Responses -> Chat 时按 GLM/Zhipu thinking 方言写 `thinking`。 | `ProviderBodyCompat::Zai`。Chat target：JSON schema 降成 `json_object`；`metadata.user_id/request_id` 提升为供应商顶层字段；没有 request_id 时生成 `req_<timestamp>`；`tool_choice` 强制 `auto`；按 `reasoning_effort` 写 `thinking.type`。Codex -> Chat reasoning 矩阵使用 `thinking` + `reasoning_content`。 | 已覆盖内置 profile。`tool_choice` 强制 auto 是 provider 方言，不应挪到通用 transformer。 |
| Doubao / Volces / 火山 | Chat/Responses 接口对 metadata、thinking 字段有差异。 | `ProviderBodyCompat::Doubao`。Chat target：`metadata.user_id/request_id` 提升，补 request_id，按 `reasoning_effort` 写 `thinking.type`，后续通用清理会移除顶层 `reasoning_effort`。Responses target：移除 `metadata`。 | profile 当前主要提供 Anthropic 或 Responses endpoint；若后续新增 Doubao Chat endpoint，可复用已有 Chat compat。 |
| Bailian / DashScope / Qwen / Aliyun | Qwen/DashScope Chat thinking 使用 `enable_thinking`；Bailian SSE tool call 后的文本 delta 需要过滤/重排。 | `ProviderBodyCompat::Bailian`。Chat target：合并连续 assistant tool-call-only message。Stream adapter：Bailian OpenAI Chat SSE 在进入 response conversion 前过滤，见 `maybe_filter_bailian_openai_chat_sse_stream()`。Codex -> Chat reasoning 矩阵使用 `enable_thinking` + `reasoning_content`。 | profile 目前内置 Anthropic/Responses endpoint；Chat compat 已在 runtime 可用。SSE 过滤必须保持在 runtime raw stream adapter，不能下沉到 transformer。 |
| OpenRouter | 参考项目现在默认可走 Claude-compatible passthrough，但旧 Chat/Responses 路径需要 OpenRouter 原生 `reasoning.effort`。 | `ProviderBodyCompat::OpenRouter`。Chat target：把顶层 `reasoning_effort` 移入 `reasoning.effort`，`max/xhigh` 归一为 `xhigh`；默认 `reasoningField=reasoning`；Codex -> Chat reasoning 矩阵使用 `thinkingParam=none`、`effortParam=reasoning.effort`，disabled 时写 `{"reasoning":{"effort":"none"}}`。 | 已覆盖 OpenRouter Chat profile。OpenRouter 已支持 Claude-compatible endpoint 这件事只是 endpoint 选择，不改变 Chat 方言仍需 runtime 兼容。 |
| SiliconFlow | 参考项目按平台 name/base URL 优先，Codex Chat reasoning 写 `enable_thinking`，不发 `reasoning_effort`。 | 没有单独 `ProviderBodyCompat` 枚举；通过 `gatewayProfile` 动态解析出的 Codex `codexChatReasoning` 或 `infer_codex_chat_reasoning_config()` 的 effective `providerType/apiFormat` 平台识别覆盖。Chat target 写 `enable_thinking`，输出 reasoning 期望为 `reasoning_content`，不传 effort。 | 内置 SiliconFlow 目前在 Codex/Gemini profile 中出现；Gemini/Grok/Claude 不解析 profile 中的 Codex-only `codexChatReasoning`，但 OpenAI Chat target 仍可因明确 `providerType` 触发 fallback inference。若未来给 Claude 增加同平台 endpoint，也必须放入 profile catalog，由 runtime 解析 effective meta，而不是靠模型名推断。 |
| StepFun | 参考项目按平台/模型启用：`2603` 支持 low/high effort，`step-3.7-flash` 支持 low/medium/high，`step-5` 支持 low..max，无后缀 `step-3.5-flash` 不发 effort。 | 没有单独 `ProviderBodyCompat`；通过 `codexChatReasoning` 矩阵覆盖。`thinkingParam=none`、`effortParam=reasoning_effort`；provider 已识别为 `stepfun` 后按模型分档：`2603` 用 `effortValueMode=low_high`（medium 收敛为 high），`step-3.7-flash` 与 `step-5` 用 `passthrough`（low/medium/high/xhigh/max 原样下发），其余含无后缀 `step-3.5-flash` 不发 effort（`step-5` 来自 cc-switch `57faa2102`）。 | 内置 StepFun 当前在 Codex/Gemini profile 中出现；模型名只作为已识别 provider 内的能力细分，不作为 custom provider 的供应商识别来源。参考项目另有“模型名含 `step-3.5-flash-2603` 即套规则”的聚合渠道分支，本项目明确不吸收。 |
| MiniMax | 参考项目对 MiniMax Chat reasoning 使用 `reasoning_split`，响应 reasoning 常见为 `reasoning_details`。 | 没有单独 `ProviderBodyCompat`；通过 `codexChatReasoning` 矩阵写 `reasoning_split`，输出格式声明为 `reasoning_details`。通用 Chat/stream transformer 已能提取 `reasoning_details`。text-only 图片预测启发式名单包含 `minimax-m2.7` 前缀，但只有 `allowTextOnlyModelHeuristic=true` 时才启用。 | 内置 MiniMax profile 已有 Chat/Anthropic endpoint。若某个 MiniMax endpoint 还需要额外 body 字段清理，应新增 runtime adapter 和 profile meta。 |
| MiMo | 参考项目把 MiMo 作为 reasoning vendor，tool-call 历史需要非空 reasoning_content；Anthropic tool thinking 也要规范化。 | `ProviderBodyCompat::Mimo`。Chat target：assistant tool call 缺 `reasoning_content` 时补 `"tool call"`。Anthropic target：规范化 tool thinking 历史。Codex -> Chat reasoning 矩阵使用 `thinking` + `reasoning_content`。text-only 启发式名单含 `mimo-v2.5-pro`，默认不启用启发式。 | 已覆盖内置 profile。 |
| LongCat | 参考项目侧主要作为 Anthropic-compatible / OpenAI-compatible 供应商；消息 content 形态严格。 | `ProviderBodyCompat::Longcat`。Chat target：把 message `content` 规范成 block array，string/null/object 都转成数组形态。Anthropic target 作为 `AnthropicPlatform::LongCat`，使用 Bearer auth，并按非 Direct/非 Bedrock 平台过滤 native web_search。 | LongCat Anthropic target 的 path/header/auth 是 runtime 平台兼容，不是 Anthropic transformer 行为。 |
| ModelScope | metadata 等 OpenAI 字段兼容性更严格。 | `ProviderBodyCompat::ModelScope`。Chat / Responses target 都会移除 `metadata`。profile 还可带 Codex -> Chat reasoning 配置。 | 已覆盖内置 profile。 |
| xAI / Grok | cc-switch 对原生 Responses endpoint 做 namespace flatten/restore、tool allowlist 和严格字段清理；Chat 路径还需要模型字段和空 delta 兼容。 | `ProviderBodyCompat::Xai` + `runtime/compat/xai_responses.rs`。Chat target 按模型清理不支持字段：`grok-4` 移除 `reasoning_effort` 与 penalty/stop，`grok-4.5+` 与 `grok-build-*` 保留 `reasoning_effort`（显式 `preserveReasoningEffort=false` 优先），并过滤无语义空 delta。Responses source/target 同为 OpenAI Responses 且 effective `providerType` 为 `xai`、`x-ai` 或 `grok` 时，runtime 展平 namespace、同步改写 input/tool_choice、清理 unsupported 字段和 tool type；2xx JSON/SSE 响应再用本次请求 restore map 恢复 namespace。 | `gateway_provider_profiles.json` 的 `xai_responses_passthrough` 是 catalog 登记/校验项，生产门控仍要求明确 Responses source、identity route、Responses target 和 xAI/Grok provider alias。内置 xAI 的 Codex endpoint 提供 Responses；Grok endpoint 当前默认走 Chat。不能仅因 conversion route 为空就触发，也不能为了启用兼容而擅自改变 endpoint 默认协议。 |
| Anthropic Bedrock | 参考项目和各平台要求 Bedrock Claude Messages path、version、body 字段不同。 | `ProviderBodyCompat::AnthropicBedrock` + `AnthropicPlatform::Bedrock`。URL 使用 `/model/{model}/invoke` 或 `/invoke-with-response-stream`；body 写 `anthropic_version=bedrock-2023-05-31`，移除 `model` 和 `stream`；native web_search 可保留并写 `anthropic_beta=["web-search-2025-03-05"]`；header 使用 Bedrock Anthropic version。 | 只在 target protocol 是 Anthropic Messages 时触发。不能只看 `providerType=bedrock`，必须带 target protocol 判断。 |
| Anthropic Vertex | Vertex Claude Messages 需要 project/location publisher path 和 Vertex version。 | `ProviderBodyCompat::AnthropicVertex` + `AnthropicPlatform::Vertex`。URL 使用 base URL 中的 project/location 前缀拼 `publishers/anthropic/models/{model}:rawPredict` 或 `:streamRawPredict`；body/header 写 `anthropic_version=vertex-2023-10-16`；native web_search 会被过滤。 | 与 Gemini Vertex 是两套规则，同一个 `vertex` 字符串必须结合 target protocol 判断。 |
| Gemini Vertex | Gemini Vertex 不接受 Gemini function call/response id。 | `ProviderBodyCompat::GeminiVertex`。Gemini Native target 下移除 `contents[].parts[].functionCall.id` 和 `functionResponse.id`；Gemini URL/version 仍由 runtime path 拼接处理。 | 只在 target protocol 是 Gemini Native 时触发，不改变 transformer 内部 synthetic id / thoughtSignature 语义。 |
| Codex official / Codex OAuth 对照 | 参考项目的 Codex OAuth 路径强制走 ChatGPT Codex backend `/responses`，body 需要 `store=false`、`include=["reasoning.encrypted_content"]` 等，并有 OAuth account manager。 | `ProviderBodyCompat::CodexOfficial`。OpenAI Responses target 下强制 `stream=true`、`store=false`、`parallel_tool_calls=true`，移除 `max_tokens` / `max_completion_tokens` / `metadata`，默认补 `include:["reasoning.encrypted_content"]` 和 `reasoning.summary="auto"`；headers 补 `Accept: text/event-stream`、缺省 `Originator: ai-toolbox`，并保留客户端已有 Codex passthrough headers。非流客户端遇到官方 forced SSE 时由 runtime 聚合同协议 JSON 后再按需 response conversion。 | AI Toolbox 这里是 official Codex upstream body/header 兼容，不包含参考项目的 Codex OAuth device/account 管理。`category=official` provider 仍不进入 Gateway 候选；要代理必须有可转发 bearer token。 |
| GitHub Copilot | 参考项目将 Copilot 作为 provider adapter：token exchange、fingerprint headers、模型 id 归一化、Chat/Responses 动态路由。 | `ProviderBodyCompat::Copilot` + auth/header runtime adapter。本次请求按模型动态选择 OpenAI Chat 或 Responses target；GitHub token 可 exchange 成 Copilot bearer token并缓存；注入/覆盖 Copilot fingerprint headers、`X-Initiator`、interaction/request ids；Claude 4.x 模型 id 归一化；Chat/Responses orphan tool result 降级；Responses function_call item id 修正；Chat target 会移除 Anthropic thinking block。 | 不包含参考项目的 GitHub device-code 登录 UI、账号存储或 live model list fallback。Copilot profile 必须保存 origin base URL，不能固定 full URL 到 `/chat/completions`，否则会绕过动态 Responses endpoint。 |
| Ollama | 参考项目和本地模型类接口不是 OpenAI Chat 协议本体，最后一跳是 Ollama `/api/chat`。 | `ProviderBodyCompat::Ollama` 或 `apiFormat=ollama/chat`。Gateway target protocol 仍视为 OpenAI Chat；发送前把 Chat body 投影成 Ollama `model/messages/tools/options/format/stream`，保留工具历史并把合法 arguments JSON 字符串解码成对象，图片 data URL 去前缀写 `images[]`；非流 JSON 与 NDJSON 响应先转回 Chat，保留工具调用、thinking、用量和真实终态，再进入已有 response conversion。 | 不是第五种 transformer 协议，不需要扩展 5x5 矩阵。 |
| text-only 图片 / 多模态降级 | 参考项目有发送前 text-only 模型图片替换和上游错误后的反应式重试。 | runtime 发送前预测式替换由 provider meta 或 model catalog 显式能力驱动：`imageInputPolicy`、`textOnlyModels`、`imageCapableModels`、`supportsImage=false` 等；`allowTextOnlyModelHeuristic=true` 时才启用参考项目风格模型名名单（含 exact `glm-5.1`/`glm-5.2`，不含 `glm-5.2v`）。上游 400/415/422/501 时同 provider 重试一次并把图片块替换为 `[Unsupported Image]`：错误文本明确 image/media/vision unsupported，或自证性 `only support text` / `only supports text` / `text only` / `text-only`（无需提到 image，覆盖火山 GLM 5.2 的 `Model only support text input`）。 | 启发式默认关闭。不要因为模型名像 text-only 就静默剥图片，除非 profile/meta 明确允许。 |
| Direct Anthropic native web_search | 参考项目会处理 Anthropic native/server tool 与 beta header。 | Anthropic target 下，Direct provider 保留 native `web_search` tool，并在 header 注入 `anthropic-beta: web-search-2025-03-05`；Bedrock 通过 body `anthropic_beta` 保留；Vertex/LongCat/普通非 Direct 平台会过滤 native web_search，避免上游拒绝。 | 这是 provider platform 兼容。Anthropic native block 的协议保真在 transformer 中可 roundtrip，但能否发给上游由 runtime provider platform 决定。 |
| `defaultMaxTokens` / prompt cache / billing CCH | 参考项目也有 provider/session cache key、usage、billing 相关兼容。 | `EnsureMaxTokensMiddleware` 只在 effective provider meta 显式 `defaultMaxTokens > 0` 时补齐/截断目标协议 token 字段；OpenAI Responses target 缺 `prompt_cache_key` 时 runtime 可从稳定 session 线索 fallback；Claude Code billing header 中动态 `cch=...` 由 middleware 剥离，Anthropic target 可回填。 | 这些是 runtime policy，不是供应商协议结构转换。无显式 meta 时不得默认改变用户请求。 |

当前真正需要警惕的缺口有两个：

1. **legacy/custom provider 没有关联引用**：已保存且带 `gatewayProfile` 的 provider 会自动跟随最新 profile catalog；没有 `gatewayProfile` 的旧 provider 仍走 legacy meta。前端只在 `providerType + apiFormat` 唯一命中时辅助回显内置渠道，多匹配时不猜测，用户需要从渠道下拉显式选择后才会写入引用。
2. **profile `compat` 名称和 runtime 实现要保持一致**：`provider_profiles.rs` 对 bundled/remote catalog 做 schema 校验，并通过 `CompatRuleRegistration` 把每个 compat tag 绑定到 runtime owner 与精确测试；注册表测试会检查名称唯一和源码符号存在。新增 compat 名称时仍必须同步补 runtime adapter、测试和本文档，不能只改 JSON 描述，也不能让 runtime 动态解释 tag。

### 14.6 xAI native Responses passthrough

xAI Responses 是“同协议直通仍需 provider 方言兼容”的典型例外。它不创建 `ConversionRoute`，也不能把 provider 信息传入 transformer：

1. runtime 必须明确识别 `source_protocol == OpenAiResponses`、`conversion_route.is_none()`、target 仍是 `OpenAiResponses`，并且 effective `providerType` 是 `xai`、`x-ai` 或 `grok`。
2. 在改写前从原始 namespace tools 推导 flat name -> `{namespace,name}` restore map。
3. 先把 namespace child function 提升为顶层 function，并同步改写 input history 和具名 `tool_choice`；namespace choice 降为 `auto`。
4. flat name 与顶层工具或其它 namespace child 碰撞时返回本地 `RequestSchema`，不能猜测所有权。
5. flatten 后再清理 xAI 不支持的顶层/递归字段、模型特定采样字段和不在 allowlist 内的 tool type。
6. 只有上游 HTTP 2xx JSON/SSE 才恢复 namespace；错误和重定向响应保持上游原样，避免把错误 payload 误当工具调用改写。

restore map 是 provider-specific request-local runtime 状态，随 `PreparedUpstreamBody` 进入同一次响应链路；它不属于通用 `ConversionContext`，也不进入跨请求 side store。

### 14.7 新增或调整渠道兼容时的放置规则

新增供应商或 endpoint 时，按这条顺序维护：

1. 先阅读 [`docs/gateway-provider-compatibility.md`](gateway-provider-compatibility.md)，确认当前 provider/channel 的触发条件、请求侧兼容、响应侧兼容、开关和测试索引。
2. 在 `gateway_provider_profiles.json` 增加或修正 profile/endpoint，明确 `providerType`、`apiFormat`、`baseUrl`，以及必要的 `reasoningField`、`codexChatReasoning`、`defaultMaxTokens`、图片策略字段。profile 中的 `codexChatReasoning` 只用于 Codex endpoint；即使 Gemini endpoint 从 Codex endpoint 派生，也不能复制或通过 profile 应用该字段。
3. 确认前端表单保存内置 endpoint 时只写 `data.meta.gatewayProfile` 引用和用户覆盖项，不写 profile 派生快照；Claude/Codex/Grok/Gemini CLI 内置 endpoint 走对应 `mergeGatewayMetaIntoProviderMeta()`。
4. 如果只是已有 provider type 的新 endpoint，优先复用现有 `ProviderBodyCompat`。
5. 如果是新供应商方言，在 `runtime/compat/provider_kind.rs::ProviderBodyCompat` 增加识别，并在对应 runtime adapter 增加最小 body/stream/header 兼容逻辑。
6. 如果是 provider-agnostic 的协议结构互转，才改 `transformer`。
7. 新规则必须补 runtime 回归测试，尤其覆盖“自定义 provider 即使模型名像 DeepSeek/Qwen/GLM，也不会误套内置供应商规则”的负例。
8. 修改完成后必须把逐项兼容事实、触发条件、默认行为、源码位置和测试位置同步写回 `docs/gateway-provider-compatibility.md`；如果改动影响架构边界、reference baseline 或同步结论，再同步更新本文。

不要把这些信息放进 transformer：

- `gatewayProfile` / `providerType`
- base URL / full URL / endpoint path
- API key 字段和鉴权策略
- `gateway_provider_profiles.json` profile/endpoint
- provider model catalog
- 供应商方言字段，比如 DeepSeek `thinking`、OpenRouter `reasoning.effort`、Doubao `thinking.type`、Ollama `/api/chat`

transformer 只应该表达协议之间可互通的公共语义；provider adapter 负责让“最终目标供应商”接受这份 payload。

### 14.8 插件中间件运行时与协议转换的时序（Magpie 对齐）

rquickjs 插件中间件（`tauri/src/plugins/middleware_rt/`）的钩子执行点与 Magpie 对齐，和协议转换的先后关系如下：

- `onRequest`：在客户端原生协议 body 上运行，早于任何转换；可改写 body、调用 `ctx.reject`、编辑 header。
- `onAccount`：在每个出站账号候选发送前询问；`account.kind` 是渠道/订阅类型标识（插件 provider id，如 `claude`/`codex`），不是调用方 CLI，调用方身份在 `ctx.agent`。
- `onProvider`：**每次候选供应商尝试在协议转换之前运行一次**（对应 Magpie 的 `gwmw.Tried`），输入是 `onRequest` 留下的客户端原生协议 body（不是已转换的目标协议 body）；`ctx.protocol` / `ctx.sourceProtocol` 是客户端协议。`ctx.provider` 为 `{ id, name, account, model, origin }`，其中 `origin` 是从本次实际选中的上游 URL 提取的 `scheme://host[:port]`（不含 userinfo/path/query/fragment，非 http(s) 或仅占位传输时省略）。每个候选都从 `onRequest` 的结果重新开始，不继承上一个候选的改写；`onProvider` 返回 `null`、调用 `ctx.reject`、抛错或超时都按无效处理并保留原 body（fail-open）。该钩子的 header 编辑只作用于本次候选尝试（含同一尝试内的整流重试）。改写后的原生 body 再进入 `build_upstream_body_for_provider`、provider pipeline/兼容整形与协议转换，或同协议直通发往上游。
- `onEvent` / `onResponse`：在响应回转后的客户端可见 body/frame 上运行。
- 整流重试（如 thinking signature、remote compaction fallback 等）使用已应用 `onProvider` 的原生请求重算转换结果，并与本次尝试实际转换出的基线比较；渲染后的 `upstream_request_body` 与发送内容一致。
- 时限与宽容错：`onRequest`/`onProvider`/`onAccount` 15 s、`onResponse` 5 s、`onEvent` 1 s、`onUsage` 1 s、模块加载 15 s；超时后该中间件在本请求内 sit-out（不再参与后续钩子），`onEvent` 普通单帧异常只跳过该帧。失败除非 `ctx.reject` 均 fail-open。`console.*` 每分钟 60 行、单行截断至 2000 字符。
- 沙箱全局对象：注入 `TextEncoder`、`TextDecoder`、`btoa`/`atob`、`structuredClone`、`queueMicrotask`；不注入 `fetch`/`URL`/`setTimeout`/`Buffer`。
- 大整数保护：JS `JSON.parse`/`stringify` 往返会丢失超过 `±(2^53-1)` 的整数精度；运行前扫描原始 JSON 文本中的超安全范围整数字面量，运行后在未修改字段（含数组位移）恢复原字面量，显式编辑仍保留 JS 结果（移植自 Magpie `internal/middleware/bigint.go`）。

### 14.9 Claude Code Auto mode 安全检查（safeguards / Guard Model）

Claude Code Auto mode 的 `safeguards: [{ "type": "dangerous_tool_use", ... }]` 扩展与 `anthropic-beta: dangerous-tool-use-*` 头属于 runtime 专项编排，不进入 `transformer/` 矩阵。协议转换仍只处理公共协议字段；服务端轻量 Guard Model 与客户端本地分类器适配分别由 `runtime/compat/claude_safeguards.rs`、`runtime/compat/claude_auto_mode.rs` 承担，没有新增 `AiProtocol` 或转换路由。

- **作用范围**（`claude_safeguards.rs::prepare_safeguard_plan`）：只在 `POST`、`source_protocol == AiProtocol::AnthropicMessages`、`forwarded_path` 为 `/v1/messages` 或 `/messages`、`ProxyGatewaySettings.claude_safeguards_enabled == true`、且 body JSON 的 `safeguards[]` 含 `dangerous_tool_use` 条目时生效。CLI 路由入口在 `route_request_with_options_inner`（classifier retry loop 守卫之后、request middleware 与 `privacy.begin` 之前），跳过 `provider_override_id`（连通性测试）、agent 路由和 `route.plugin_provider_id.is_some()` 的路由；`/plugin/<channel_id>/...` 推理分支在 `provider_override_id` 为空时同样挂载；内部审核请求（见下）不适用。
- **请求前剥离与有界上下文**：`dangerous_tool_use` 从 `safeguards[]` 移除（其它 safeguard 类型保留，数组清空时删除顶层 `safeguards` 键），`anthropic-beta` 去掉 `dangerous-tool-use-*` token（其它 beta 保留，全部移除时删除 header），并移除 `content-length` 以便重新计算。送给分类器的 `classifier_context` 取首个非 `null` 的 `dangerous_tool_use` 条目的 `classifier_context`（`build_classifier_context`）：若为含白名单字段的 object，只序列化顶层 `permission_mode`/`platform`/`live_cwd`/`home_dir`/`trusted_directories`/`rules`/`auto_mode` 与 `git_state` 内的 `cwd`/`root`/`branch`/`default_branch`/`visibility`；没有白名单字段时回退原始值序列化；整体上限 4,000 字符。`transcript`（`build_bounded_transcript`）从最新消息向前按 JSON 行组装，总预算 24,000 字符、单条 2,000 字符、`tool_result` 500 字符，跳过 `thinking` / `redacted_thinking`。
- **响应后注入**（`apply_safeguard_results`，仅 2xx）：非流式解析响应 JSON，在顶层写入合并后的 `safeguard_results`（保留非 `dangerous_tool_use` 类型，替换 `dangerous_tool_use`），待审工具从 `content[]` 的 `tool_use` 块提取（非 object `input` 或 `stop_reason == "max_tokens"` 的最后一个块标记为 malformed），改写后更新 `response_body_bytes` 并移除 `content-length` / `etag` / `content-md5`。流式包裹 Anthropic SSE：剥离上游事件（含 `message` / `delta` 嵌套）中已有的 `dangerous_tool_use` `safeguard_results`，暂存终态帧（`message_delta` / `message_stop`）至 EOF；到 EOF 时先冲刷尾部并释放上游流（`state.upstream = None`）再调用分类器，最后把结果合并进 `message_delta.delta.safeguard_results`（保留未知类型），保持原 SSE framing；流内协议错误、畸形 `partial_json`、未闭合工具块或截断工具均按 malformed fail-closed。
- **分类器调用与寻址**：审核模型取 `claude_safeguards_classifier_model.trim()`（空串直接返回 `unsupported`），请求为 `stream:false`、`temperature:0`、`max_tokens:1024`，在 `claude_safeguards_timeout_secs.max(1)` 的 `tokio::time::timeout` 下执行。进程内三段式寻址（`resolve_classifier_transport`）：① `<channel_id>/<model>` 按第一个 `/` 拆分，channel 命中 `model-router`、已存在的自定义渠道或可用插件渠道时走 `PluginChat`（`/v1/chat/completions`，`forward_plugin_inference`，借用 `source_protocol=OpenAiChat`）；② 否则 `model_router::get_model_route_by_model_id` 命中启用路由且至少一个启用 target 时走 `model-router` provider 的 `PluginChat`；③ 其余（裸模型）走 `NativeClaude`（`/v1/messages`，`forward_to_upstream`，`GatewayRoute { cli_key: Claude, route_name: "claude_safeguards_classifier" }`）。提示词把 `Classifier Context` / `Conversation Transcript` / `Proposed Tool Calls` 三段声明为不可信数据并要求只返回裸 JSON 对象；上游忽略 `stream:false` 返回流时按 SSE 文本提取。
- **短 ID 别名与严格 fail-closed**：待审 `tool_use` 分配短别名 `t0`、`t1`…（同时接受原始 tool id），verdict 可从顶层或嵌套 `verdicts` / `tool_uses` 读取；`outcome`（`not_flagged` / `flagged`，大小写不敏感）与 `flagged` 布尔值二选一，冲突或非法即不可用。重复 JSON key、尾随垃圾、超 64,000 字节、缺失 verdict、缺少 entry 均记 `invalid_classifier_response`；畸形输入、非 object input、空 id/name、重复 tool id 记 `malformed_tool_input`；待审工具序列化超 64,000 字节记 `tool_input_too_large`；分类器 HTTP 404 返回 `unsupported`，非 2xx 或流错误返回 `classifier_error`，超时返回 `timeout`。只有严格解析确认 `not_flagged` 才报告 `not_flagged`，其余全部 `unavailable` / `unsupported`；flagged 解释截断到 300 字符，缺失时使用默认说明。
- **进程内防递归标记**：内部审核请求携带 `x-ai-toolbox-internal-safeguard: 1`。该头只允许进程内设置：入站 HTTP 解析（`runtime/http_io.rs`）剥离外部请求携带的同名头，防止客户端伪造绕过 Guard、隐私或中间件；出站头过滤（`upstream.rs::should_skip_forwarded_request_header`）不透传该头（连同 `x-ai-toolbox-internal-peer` 等内部头）。内部请求跳过 persona/plugin hooks/请求与响应中间件、`classifier_retry_loop` 守卫、隐私（`request_skips_privacy`）以及 per-CLI 模型映射（`allow_provider_model_mapping=false`），且 `prepare_safeguard_plan` 直接返回 `None` 防止递归审核。
- **审核调用可观测性**：`record_classifier_observability` 把响应 `route_name` 设为 `"claude_safeguards_classifier"`，填充 `cli_key` / `requested_model` / `upstream_model_id` 与 `note`（`claude safeguards classifier model=... original_route=...`），并调用 `observability::record_gateway_observability` 写入 SQLite 请求摘要、统计与 JSONL 明细；超时用合成 504 交换记录并标 `error_category = "timeout"`。
- **回归测试**：模块单测（`claude_safeguards.rs::tests`）`bounded_transcript_walks_backwards_skips_thinking_and_bounds_tool_results`、`classifier_context_whitelists_git_state_and_truncates`、`parse_verdicts_maps_aliases_and_accepts_fences_and_shapes`、`parse_verdicts_fails_closed_and_truncates_explanations`、`pending_validation_and_size_limit_fail_closed`、`merge_safeguard_results_replaces_dangerous_and_keeps_unknown_types`、`stream_wrapper_passes_early_frames_and_injects_results_in_order`、`stream_wrapper_marks_malformed_streamed_tools_unavailable_input`；HTTP 集成（`tauri/tests/coding/proxy_gateway/claude_safeguards_http.rs`）`guard_reviews_non_streaming_native_request_and_records_audit`、`guard_reviews_streaming_magpie_request_and_injects_message_delta`、`guard_fails_closed_on_classifier_http_error`、`guard_fails_closed_on_classifier_timeout`、`guard_bare_classifier_model_uses_native_claude_route_and_records_audit`、`guard_disabled_strips_non_claude_target_and_expands_local_classifier_tokens`、`guard_disabled_keeps_safeguards_for_native_claude_target`。客户端本地分类器适配的细节与测试索引见 [`gateway-provider-compatibility.md`](gateway-provider-compatibility.md) §2.12。

## 15. 有损转换策略

检测函数在 `transformer/shared/lossy.rs`：

```rust
check_lossy_conversion(route, value) -> Vec<LossyConversionIssue>
```

它只检测，不决策。runtime 决策在 `check_lossy_conversion_policy()`：

- 没有 issue：继续。
- 有 issue 且 `lossy_rejection_enabled=false`：继续，并把 warnings 写入 `PreparedUpstreamBody.lossy_warnings`。
- 有 issue 且 `lossy_rejection_enabled=true`，但请求头 `X-Allow-Lossy: true|1|yes`：继续，并同样写入 `PreparedUpstreamBody.lossy_warnings`。
- 有 issue 且显式开启拒绝、请求头未绕过：返回本地 `RequestSchema` 错误。

允许通过的 lossy warning 会在最终响应 header 里追加：

```http
X-Transformer-Lossy: /path: message | /path2: message
```

当前 detector 覆盖的高风险项包括：

- OpenAI Chat audio/modalities、非 text/image content part、无法表达的 parallel tool calls。
- OpenAI Responses code/computer/local shell/file search/web search/image generation/MCP/compact item，以及无法表达的 hosted tool。
- Anthropic native/server tool definition 和 provider-local content block。
- Gemini native tools、Gemini-only generation config、cachedContent、safetySettings、非图片媒体等。

## 16. 当前转换矩阵

四种协议两两非 identity 转换均由 transformer 支持。JSON request、JSON response、error body 和 SSE stream 都走同一套 `ConversionRoute` 语义。

| source | target | 状态 |
|---|---|---|
| `AnthropicMessages` | `OpenAiChat` | 支持 |
| `OpenAiChat` | `AnthropicMessages` | 支持 |
| `AnthropicMessages` | `OpenAiResponses` | 支持 |
| `OpenAiResponses` | `AnthropicMessages` | 支持 |
| `OpenAiChat` | `OpenAiResponses` | 支持 |
| `OpenAiResponses` | `OpenAiChat` | 支持 |
| `AnthropicMessages` | `GeminiNative` | 支持 |
| `GeminiNative` | `AnthropicMessages` | 支持 |
| `OpenAiChat` | `GeminiNative` | 支持 |
| `GeminiNative` | `OpenAiChat` | 支持 |
| `OpenAiResponses` | `GeminiNative` | 支持 |
| `GeminiNative` | `OpenAiResponses` | 支持 |

Gemini Native `thinkingLevel` 的 `xhigh` 档位按模型能力矩阵处理：只有数字 major >= 4 且 family 以 `neon`/`hydrogen` 开头的模型（如 `gemini-4-neon`、`gemini-4.1-hydrogen`）会把 `reasoning_effort = xhigh/extra_high` 输出为 `thinkingLevel: "xhigh"`；其余 Gemini 3+/4 模型（如 `gemini-4-argon`、`gemini-3-pro`）降级为 `high`，`high`/`max`/`ultra`/`persistent` 始终输出 `high`。来自 Antigravity agent 网关路由的 `<base>@effort-xhigh` 在进入 conversion 前已解包为裸模型加 `reasoning_effort=xhigh`，因此同样命中该矩阵（解包与 Chat 保留规则见 `docs/gateway-provider-compatibility.md` §2.2）。回归：`kernel_tests.rs::gemini_4_neon_and_hydrogen_accept_xhigh_while_other_models_downgrade`、`runtime::upstream::tests::antigravity_effort_variant_converts_to_gemini_native_xhigh`。

明确不在当前 transformer 矩阵内：

- OpenAI legacy Completions API。
- OpenAI Responses `/responses/compact` 普通矩阵转换；compact 只允许通过 runtime compact compat 的专项 facade 处理。
- Embedding、image generation、video、rerank 等非聊天协议。
- Provider transport 不进入 transformer；Codex 同协议 Responses WebSocket 由 runtime 单独处理，适用模式与聚合模式的 HTTP/SSE 边界见 §16.1。
- Provider 账号登录、token exchange、model list fallback。
- Claude Code Auto mode 安全检查（`safeguards` / Guard Model）与本地分类器适配：由 runtime 编排层处理（`runtime/compat/claude_safeguards.rs`、`runtime/compat/claude_auto_mode.rs`，见 §14.9 与兼容文档 §2.12），不新增协议或转换矩阵条目。

### 16.1 Codex Responses WebSocket（issue #342）

WebSocket 是 runtime 的传输方式，不扩展上述转换矩阵。聚合模式通过 Codex `config.toml` 投影 `supports_websockets=false`，使 Codex 在建连前选择 HTTP Responses/SSE；若客户端仍向聚合路由发起 WebSocket 握手，Gateway 本地返回 `426`，不联系上游。聚合 WebSocket 暂不支持，这是明确的技术债；聚合 HTTP/SSE 路由继续可用。

以下 WebSocket 握手与逐轮生命周期规则适用于 single/failover 模式，不代表聚合模式支持 WebSocket。`runtime/websocket.rs` 接收 Codex 路由的 `GET + Upgrade`，当前实际入口为 `/openai/v1/responses`。每条下游连接独占一条上游连接，固定 provider 和认证身份；连接建立后不切换 provider，也不重放已经发送的生成请求。其他 CLI 和 `/responses/compact` 继续 HTTP/SSE；remote compaction v2 的 WS 轮次按上面 §16 的逐轮不变量处理。

网关设置 `codex_websocket_enabled` 默认关闭，旧配置缺少该字段也按关闭读取；开关位于“设置 → 转发与容错 → 传输方式”，沿用普通网关 settings 的 JSONB 保存和运行态更新。关闭时在加载 provider 前返回 `426`，不连接上游；上游握手返回后、下游写出 `101` 前再次检查，覆盖保存设置与握手并发的情况。

开启后的升级顺序是：读取真实候选 provider → 判断 effective target protocol → 完成并校验上游握手 → 再次检查开关 → 才向 Codex 写出 `101`。实际目标不是 Responses、Copilot 这类需要按请求模型动态选协议的 provider，或上游配置明确 `supports_websockets=false` 时，在升级前返回 `426`。未配置该能力的 Responses provider 可以发起一次真实握手确认；只有上游返回有效 `101` 才启用，因此不能仅从接管后的 `wire_api="responses"` 推断支持。上游不接受升级时返回 `426`；鉴权、限流和其他真实错误保留错误语义，具体状态规则见兼容文档 §7.1。

single/failover 接管写入的 `supports_websockets` 描述本机网关能力，并纳入接管受管字段；投影值是**两个门控的合取**（issue #426）：`mode != aggregate && codex_websocket_enabled`。网关关闭 WS 时把该字段投影为 `false`（而非只写 `true`），使 Codex 在建连前就选 HTTP/SSE；否则 Codex 每会话都会先发起一次注定被 `426` 拒绝的握手再回退，表现为大量回退错误。恢复直连恢复原值或移除新建字段。真实上游能力仍从数据库 provider 的原始配置读取。Codex 在握手阶段收到 `426` 后使用原有 HTTP/SSE 请求，转换请求仍进入现有 `ConversionRoute`。已经建立的 WS 内出现 error event 不再具备握手回退语义。聚合模式投影 `supports_websockets=false`，与开关无关。

切换 `codex_websocket_enabled` 会立即重投影已接管 CLI 的这一个受管字段（`reproject_codex_websocket_capability`），不重新接管、不改动 manifest/备份/其他受管字段，也不重启网关；聚合模式与非接管 CLI 不参与重投影。投影失败只告警，不回滚已保存的设置，下一次切换或重新接管会重写该字段。Codex 在启动时读取 `config.toml`，因此开关生效需要新会话或重启客户端。存量接管配置（写入 `true` 的旧版本）在下一次切换开关或重新接管时修正。

关闭后已有连接等待 pending 轮次全部结算再关闭；空闲等待期间收到新帧也要重新检查开关，不能再放行一轮。关闭空闲连接本身不产生模型失败或额外调用数。开启后已回退 HTTP 的 Codex 会话可能继续使用 HTTP，需要新建会话或重启客户端重新尝试 WS。同一 provider 的不同会话可以同时使用 WS/HTTP；排障应核对实际 path、会话标识与业务终态，不能仅凭 provider 相同推断重复记账或回退。

逐轮处理遵守以下不变量：

- 每个文本 `response.create` 建立独立请求记录，按 `stream_id` 隔离 FIFO 队列；通过 response ID 关联后续事件，忽略已完成 ID 的重复终态对统计的影响。`previous_response_id`、`generate:false` 和事件控制字段保留。模型映射及已证明的同协议 provider body 兼容复用 `upstream.rs`，不调用跨协议 transformer。
- 内置人格引擎在帧进入 `privacy.begin` 之前改写提示词：协议固定为 `AiProtocol::OpenAiResponses`，target key 用 `GatewayRoute::persona_target_key`，模型读帧内 `model`，子 agent 复用 HTTP 侧同一判定。改写后的 body 必须同步回解析后的 `value`，否则辅助 HTTP 轮次会用未改写副本重建正文；命中记 `REWRITE_BUILTIN_PERSONA`，辅助轮次的标记在 HTTP 完成合并观测时保留。引擎停用时只做一次原子读短路，不解析、不复制帧。
- 有 `route_key` 的 Codex 辅助任务（title / description / summary / prediction / memory）仍在 `response.create` 帧上分类和解析模型，但上游请求改走**一次性 HTTP 非流式 Responses 通道**：去掉 WS 控制字段、设置 `stream:false`，复用 HTTP 侧的聚合与整形，然后把 JSON 合成为裸 JSON WS 帧。这样做是为了避开 New API 系中转的 per-connection 模型锁定，以及主/辅模型不同导致的重连。`auto_review` / `review` / `compact` 没有 `route_key`，继续走 pinned WS 直通。
- Codex remote compaction v2 的轮次在 WS 上同样被识别（`input[]` 含 `compaction_trigger`，`RemoteCompactionCompat::resolve_websocket`），但处理方式与普通轮次不同：上游帧先喂给 `CompactionStreamSummary` 累加而**不转发**（透传 delta 会把摘要明文送上线路，且摘要未封装完成时无可发内容），收到终态后合成为恰好一个 `compaction` item，再以 5 个**裸 JSON** 帧发出。WS 帧没有 SSE 的 `event:`/`data:` 外壳（Codex 直接按 JSON 解析文本帧），且 WS 没有非流模式，摘要必须从 delta 重组，不能像 HTTP 那样请求一次性 JSON。上游自己的 `response.completed` 必须丢弃，否则 Codex 会看到两个终态。
- 摘要不可用时（上游 error、截断、空、封装失败）该轮**不合成 item**，改转发上游自己的终态：Codex 把返回的 item 当作整段对话历史安装，占位文本会静默丢弃上下文，同时按 error code 分类重试的能力也会被吞掉。`finish()` 必须先判失败——失败前到达的 delta 是半截草稿而非摘要。这条同样适用于「上游**成功**但没有可用摘要」：`response.completed` 不带文本（转发该 completed，Codex 报自己的 `expected exactly one compaction output item`）与 `response.incomplete` 截断（转发 incomplete，部分文本不下发）。回归 `websocket_empty_summary_forwards_the_upstream_terminal`、`websocket_truncated_summary_forwards_the_upstream_terminal`。
- Codex 自己的 full-vs-delta 判定必须保留：`previous_response_id` 原样转发，不替它补全历史。该能力只覆盖 Responses 直通（需要协议转换的 provider 在握手前已 `426`）。
- 上游事件先提取 usage，再写给客户端；只有终态成功写出后才能标记 Completed / Failed / Incomplete / Canceled。客户端写入失败时保留已收到的真实 Token，记录 Canceled；缺终态的上游 EOF 为 Incomplete。`101`、收到 usage、日志快照中存在终态都不能替代终态送达。
- 成功轮次在终态送达后立即写 SQLite compact summary + JSONL，不等连接关闭。`transport=websocket` 的业务轮次没有 HTTP 状态码；握手失败保留真实状态及 fallback 原因。连接/response/stream/previous IDs 和握手尝试明细只放 JSONL，并进入明细导出。
- 握手、Ping/Pong、连接复用和轮间空闲不计模型调用或 RPM。`generate:false` 标记 WebsocketWarmup，调用数为 0；无 usage 不产生用量，有真实 usage 则照实计 Token/费用。握手重试与每轮生成尝试分别记录，不能把连接建立前的重试伪装成每轮生成重试。
- 统计、成功率、失败筛选、原生会话去重和日聚合均使用业务终态及调用计数；native Codex 缺 response ID 时仍可按已有唯一用量/时间窗口匹配已完成 WS 请求。预热不参与该匹配，已知不同 envelope 仍不得 heuristic merge。
- 上游把连接锁到首个成功轮次的模型时（New API 系的 `lockedModel`），同一连接上换模型会被上游以 400 `invalid_request` 拒绝，而 Codex 把该 code 当作终结性错误、不重试——issue #420 的「切模型卡住」正是这条链路。该 code 与其它 400 共用，只能按 `error.message` 文本匹配（`responses websocket connection is locked to model`）；命中后 Gateway 把 `error.code` 改写为 Codex 会重连的 `websocket_connection_limit_reached`（message 保留上游原文，含两个模型名），把它作为该轮终态送达后关闭这条连接，让 Codex 的重试握手拿到一条未锁定的新连接。该轮按 `websocket_model_locked` 记账且不参与模型健康扣分（连接级拒绝不是模型故障）；非锁定语义的 400 原样透传、连接保持。
- SQLite v21 只为摘要增加 transport/request-kind 判别；旧行默认 HTTP 普通请求。正文、Headers、握手过程不写 SQLite。关闭日志正文、限制快照大小、metrics-only 或动态修改日志设置均不改变 usage/终态解析；JSONL 缺失时摘要回退不把内部状态占位 `0` 展示为 HTTP 状态。
- 逐轮不透明状态整流与健康豁免不变量（issue #493 第二阶段）：仅当 `responses_encrypted_content_rectifier_enabled=true`、普通非预热且非 compaction 轮次、出站明文 body 经 `body_carries_opaque_state` 判定携带不透明状态时，才暂存输出前生命周期帧（`response.created` / `response.in_progress` / `response.queued` 等；上限 64 帧或 256 KiB，超限或收到实质输出/终态即冲刷提交）；无状态请求零缓冲。暂存期收到 `response.failed` / `error` 自证型拒绝（排除 model lock）时，失败尝试的帧不向客户端泄露、不终结 turn、不扣模型健康；首次拒绝在重建正文后重新执行 `privacy.prepare`（失败为本地 400 `privacy_request_blocked` / `request_schema`）并在同一 socket 重发一次（保留 `type`/`stream_id`）；`Ok(None)` 且末尾输入为加密子 agent 任务、或重试后再次被拒的同类任务，返回本地 400 `unreadable_encrypted_agent_task`（RECT-023），记 `request_schema` 且不扣健康、不重试、不 failover；已输出实质内容后不再重试；开关关闭时拒绝帧原样透传。唯一在途暂存 turn 收到无 `stream_id`/`response_id` 的 `error` 帧命中不透明状态拒绝时归属该 turn 整流而非按连接错误断开。失败尝试的点名密文写入 `InvalidResponsesCipherStore`（按 `reasoning` item id 精确匹配），后续同配置轮次在 `prepare_websocket_request_with_model` 发送前预剥离。健康豁免只针对被整流/本地终态吸收的拒绝与 RECT-023，其他失败仍按既有终态规则计分。回归：`websocket_opaque_state_rejection_retries_once_without_reasoning_and_caches_cipher`、`websocket_unscoped_error_frame_for_single_pending_turn_triggers_opaque_rectifier`、`websocket_encrypted_sub_agent_task_returns_terminal_unreadable_error_without_health_penalty`、`websocket_opaque_rectifier_disabled_forwards_rejection_unchanged`、`websocket_opaque_rectifier_does_not_retry_after_meaningful_output`、`websocket_privacy_restore_failure_during_opaque_holding_terminates_immediately`、`websocket_opaque_state_retry_resets_discarded_attempt_usage_and_envelope_id`。

传输复用全局 `http_client` 的 direct/system/custom proxy 与 rustls 策略；HTTP/1.1 完成升级后由 `tokio-tungstenite` 处理帧。当前单消息/单帧上限与 HTTP 入站请求体/入站解压上限统一为 **200 MiB**（`MAX_REQUEST_BODY_BYTES`，issue #468，对齐 cc-switch `fe99cae4` 的 200 MiB 预算；解决含图片工具结果的长会话在 WS 断线重连、同供应商切换模型或远程压缩触发非增量重发时撞上旧 16 MiB 天花板的问题）；最多 64 个待完成请求、待完成请求原始/出站 payload 预算 512 MiB（至少覆盖单条 200 MiB 入站+出站双份缓冲）；事件快照仍受既有日志设置和每份 16 MiB 上限约束。非流式上游响应与解压上限同步调整为 128 MiB（对齐 cc-switch `MAX_RESPONSE_BODY_BYTES`）。写入/flush 基准超时 10 秒，大帧按每 1 MiB +1 秒线性放宽、封顶 120 秒；20 秒发送 Ping、90 秒检测失联；逐轮首事件/空闲超时复用 Codex app 配置，排队时间不提前消耗下一轮首事件超时。连接空闲 50 分钟或存活 55 分钟后关闭并要求客户端重新连接。停止/重启信号关闭两端并结算未完成轮次。真正超出 200 MiB 上限时：HTTP 读取与入站解压均返回明确的 `413 Content Too Large`（`code=request_body_too_large`，附允许上限与声明长度），记结构化 warn 日志（不落正文/认证头）并记录轻量请求明细；WS 显式识别 `CapacityError::MessageTooLong`，记录 `request_body_too_large`（不误报 `client_disconnected`、不扣模型健康分），并尽力下发 413 error 事件与 `CloseCode::Size` (1009)。

关闭连接由 runtime 完成有界 Close 握手：上下游并行收尾，各自最多 1 秒；发送或冲刷自动 Close 回复后继续读取，直到握手结束、传输错误或超时。期间到达的帧只排空，不再转发、建立新轮次或改变已结算用量。`tokio-tungstenite` 的发送 Close 不等于握手完成，收到 Close 后也必须冲刷自动回复；过早释放 TCP 在 Windows 上可能使客户端收到 `10054 ConnectionReset`。此处使用 `SinkExt::close` 兼容已经收到/发送 Close 的状态，然后驱动读侧结束，不改协议转换或 provider wire 适配。

本地网络回归位于 `runtime/websocket/tests.rs`、`runtime/websocket/lifecycle_tests.rs` 和 `runtime/websocket/settings_tests.rs`，覆盖真实升级、双轮复用、多路交错/重复终态、默认关闭与保存后即时生效、关闭时在途用量保留、空闲读/握手期间关闭、转换前 426 与后续 HTTP 转换、认证/限流、握手重试预算、代理/RawURL/query/Beta header、预热、正文关闭/截断、写入失败、缺终态、超时和停止，以及上游模型锁定错误的改写+关连接、其健康豁免与无关 400 原样透传守卫。关闭握手回归还覆盖 Close 已发出后才到达的真实 TCP 请求、等待对端确认、任一端主动关闭时冲刷回复，以及对端不回应时有界退出；就绪同步通过 Ping/Pong 和 TCP peek，不依赖固定 sleep。`settings.rs` 验证旧配置默认关闭、开关保存读回及相邻设置保留。跨层回归还包括 `session_import/websocket_tests.rs` 的双向去重、`usage_stats.rs` 的日聚合、`commands.rs` 的导出、`cli_proxy/mod.rs` 的接管/恢复及 `tauri/tests/sqlite_jsonb.rs` 的 v20→v21 升级。

2026-09-13 专项参考：cc-switch `e098279934a6041ebab35664c5fbd785df055ee0` 的 `src-tauri/src/codex_config.rs` 仍明确本机代理只提供 HTTP/SSE，没有可直接搬用的 WS 路由；AxonHub `dfbe22593ea33d62d1bc04d47a8e5d6c8b25d2bf` 的 `llm/transformer/openai/responses/websocket_executor.go` 与 `internal/server/api/responses_websocket.go` 提供握手、复用、终态和预热边界参考。本项目采用对应生命周期约束，保留一对一连接，不引入其全局 session pool、HTTP facade、数据库/channel/orchestrator。另核对 Codex `89c8bcf37d64be69e4c8286f4541c1a84ed312a4` 的 `codex-rs/core/src/client.rs`，确认握手 `UPGRADE_REQUIRED` → `FallbackToHttp`。这是 issue #342 的定点审查与实现，未执行两个参考项目的完整 baseline 增量同步，§19.4 的基线保持不变。

### 16.2 请求脱敏与响应还原（issue #347）

数据脱敏是可关闭的 runtime 功能，默认关闭；协议矩阵和 transformer 职责保持不变。完整行为、限额、会话生命周期和 UI 入口见 [`gateway-data-redaction.md`](gateway-data-redaction.md)。

- 六类已支持 CLI 共用 HTTP 出站入口，按路由处理而非 User-Agent；Claude Desktop 同样接入。Session 用量采集不代表 CLI 网络已被接管；其他工具只有实际调用有效 Gateway 模型路由才进入保护链路。
- 请求在历史补全、协议转换和 provider 兼容之后、实际发送之前脱敏。重试/failover 复用请求开始时的策略与映射；从原请求重建正文的签名整流再次脱敏。
- 响应在原始 provider side store 记录和协议/provider 回转之后还原。SSE/WS 共享按逻辑通道的还原器；工具参数等待完整 JSON 字符串值再解码还原，支持文件内容再次嵌套 JSON 和 Unicode 转义。普通文本保持增量输出，空 error 字段不提前冲刷尾部；保留 SSE 元信息和终态送达语义。
- single/failover 模式的 Codex 同协议 Responses WebSocket 按每个 `response.create` 处理；脱敏不改变其握手能力判定。聚合模式不建立 WebSocket，客户端应通过 HTTP/SSE 使用聚合路由。保护开关关闭后，在途轮次继续还原，受保护旧轮次的重复终态仍丢弃；启用时无待处理轮次的上游正文也必须通过关联检查。
- 配置位于独立 `privacy` JSONB 记录，通过独立命令编译、持久化和发布 `Arc` 快照；不把规则加入高频 clone 的 `ProxyGatewaySettings`，也不触发 provider cache 清理。关闭时不创建映射或流还原器。
- 映射仅在有界内存缓存与活动请求中保留；previous response 需同身份、会话、provider 和保护代次。签名绑定的敏感内容、未知占位符和限额失败不得原文放行。日志保存独立脱敏副本，不能持久化反向映射。
- 结构遍历保留 Schema 控制字段、工具 namespace/tool_name 与媒体位置，扫描工具结果、Schema 描述/示例和 Anthropic 纯文本文档。Gemini 默认 functionCall 兼容签名复用 transformer 常量识别，不当作真实签名绑定；thought、公开 text 和 function 通道分离。
- HTTP 隐私错误使用客户端对应 envelope，Gemini 保留数字 code/status；本地拒绝和还原失败保持 health-neutral。Legacy Completions 与 Ollama adapter 的明文/工具往返也纳入保护。
- 回归入口：`privacy/tests.rs`、`runtime/websocket/privacy_tests.rs`、`runtime/websocket/privacy_matrix_tests.rs`。矩阵覆盖七入口 × 四协议 × 开关两态 × JSON/SSE/HTTP 强制 SSE 聚合（168 组合），另有 Ollama、legacy completion、协议错误和 single/failover 的 WS 426→HTTP 回归。新增 CLI 必须更新与 `supported_mvp()` 对齐的入口集合。
- 2026-09-13 定点审查：AxonHub `dfbe22593ea33d62d1bc04d47a8e5d6c8b25d2bf` 的 Gemini 默认签名和 Ollama tools/tool_calls 形态、cc-switch `e098279934a6041ebab35664c5fbd785df055ee0` 的 Gemini 累计前缀兼容用于核对上述修复；对应实现为 `privacy/{payload,stream}.rs`、`runtime/upstream.rs` 与 `transformer/stream.rs`，回归为 privacy matrix 和 `kernel_tests.rs`。未吸收参考项目的 orchestrator、数据库或额外协议，未执行完整增量同步，§19.4 baseline 保持不变。

## 17. 主要文件索引

### Runtime 编排

| 文件 | 职责 |
|---|---|
| `tauri/src/coding/proxy_gateway/runtime/upstream.rs` | 上游请求主编排、conversion route、body/header/path、response 回转、provider compat、lossy policy、model-router 直通/接管分支 |
| `tauri/src/plugins/model_router.rs` | 模型路由记录、策略校验、sticky/priority/负载均衡选择与进程内路由状态（§3.1） |
| `tauri/src/coding/proxy_gateway/runtime/model_router_tests.rs` | 模型路由 gateway HTTP 回归：目录列表、404、sticky、failover、接管 |
| `tauri/src/coding/proxy_gateway/runtime/websocket.rs` | Codex 同协议 WS 握手/回退、一对一 relay、逐轮生命周期与现有 observability 对接 |
| `tauri/src/coding/proxy_gateway/runtime/routes.rs` | CLI 路由匹配、forwarded path、基础 URL 拼接；非对话共享路径（`match_shared_non_chat_path`）与视频任务单条路径（`match_video_task_item_path`） |
| `tauri/src/coding/proxy_gateway/runtime/non_chat.rs` | 非对话网关管线：入站解析/校验、能力端点解析（自定义渠道与插件渠道）、OpenAI↔Jina/Gemini/Seedance 与 Decisions↔System One 请求/响应适配、统一上游发送（自定义多 Key 轮换 / 插件宿主账号轮换/代理/header overrides）、插件 URL/请求头/流式契约、视频任务 GET/DELETE 分派与账号绑定（§3.3） |
| `tauri/src/coding/proxy_gateway/runtime/decisions_bridge.rs` | OpenAI Decisions ↔ TypeSafe System One 纯 JSON 双向转换：形状检测、请求/响应映射、Cloudflare `{success,result}` 解包、不可映射字段显式报错（§3.3） |
| `tauri/src/coding/proxy_gateway/runtime/gemini_image.rs` | `@ai-sdk/google` Gemini `generateContent` 生图/改图纯转换：OpenAI Images JSON/multipart 解析、Gemini 请求体构造、JSON/SSE 图片响应解析、OpenAI Images 响应组装（§3.3） |
| `tauri/src/coding/proxy_gateway/runtime/non_chat_tests.rs` | 非对话管线 HTTP mock 回归：同协议/跨协议闭环、Decisions↔System One 桥接、multipart、插件能力边界与 URL/请求头、视频任务归属与账号绑定、model-router 混合 failover、自定义 path、7 天清理 |
| `tauri/src/coding/proxy_gateway/runtime/multipart.rs` | multipart/form-data 字节级无损解析与文本字段改写（不做 UTF-8 重编码，保留文件 part 的 filename/content_type/byte range） |
| `tauri/src/coding/proxy_gateway/runtime/video_tasks.rs` | `plugin_entity` / `video_task` 记录读写（含插件 `account_key` 账号绑定）与 7 天惰性清理 |
| `tauri/src/coding/proxy_gateway/runtime/providers.rs` | provider 读取、target protocol、auth strategy、model mapping |
| `tauri/src/coding/proxy_gateway/runtime/middleware.rs` | request-scoped middleware context 和 middleware 实现 |
| `tauri/src/plugins/middleware_rt/` | rquickjs 插件中间件运行时：钩子时限/sit-out、Web 全局对象（`builtins.rs`）、大整数保护（`bigint.rs`）、`onProvider`/`onAccount` 契约（§14.8） |
| `tauri/src/coding/proxy_gateway/runtime/pipeline.rs` | middleware pipeline 与 executor customizer 骨架 |
| `tauri/src/coding/proxy_gateway/runtime/compat/provider_kind.rs` | providerType alias（`_`→`-` 归一化）、target protocol guard 与 `ProviderBodyCompat` 分类 |
| `tauri/src/coding/proxy_gateway/runtime/compat/codex_responses.rs` | 第三方原生 Responses 直通请求修复：中途 effort 同步、网关合成 reasoning id 剥离、无工具默认 tool_choice 清理、Codex 私有字段清理、孤儿工具输出降级/延迟、批次内通知与助手消息重排、历史参数去重，以及迟到工具参数/身份 SSE 补全 |
| `tauri/src/coding/proxy_gateway/runtime/compat/codex_responses_compact.rs` | Codex `/responses/compact` 端点识别与 Chat/Anthropic/Gemini fallback |
| `tauri/src/coding/proxy_gateway/runtime/compat/codex_remote_compaction.rs` | Codex remote compaction v2：`compaction_trigger` 识别、摘要请求改写、AES-GCM capsule、HTTP SSE 与 WS 裸 JSON 帧合成 |
| `tauri/src/coding/proxy_gateway/runtime/content_encoding.rs` | 入站/上游 content-encoding 解压（gzip/br/zstd 等）与 16 MiB 上限 |
| `tauri/src/coding/proxy_gateway/runtime/request_compression.rs` | ChatGPT 官方后端请求体 zstd 压缩：严格 endpoint/64 KiB 门控、400/415 压缩拒绝识别与按客户端会话明文记忆（兼容文档 §5.1） |
| `tauri/src/coding/proxy_gateway/runtime/compat/xai_responses.rs` | xAI native Responses namespace 展平/恢复和严格字段清理 |
| `tauri/src/coding/proxy_gateway/runtime/compat/claude_auto_mode.rs` | Claude Code Auto mode 兼容：非原生 Claude 目标剥离 `dangerous_tool_use` safeguard 与 `anthropic-beta:dangerous-tool-use-*`，本地分类器请求识别与 `max_tokens`/`thinking` 适配（§14.9；兼容文档 §2.12） |
| `tauri/src/coding/proxy_gateway/runtime/compat/claude_safeguards.rs` | Claude Code Auto mode 轻量服务端 Guard Model：请求剥离与有界上下文/transcript、非流/SSE `safeguard_results` 注入、分类器寻址与严格 fail-closed、内部防递归标记与独立可观测性（§14.9） |
| `tauri/src/coding/proxy_gateway/runtime/header_preserving_client.rs` | 原始 HTTP/1.1 header 大小写保真路径与 body 超时/上限 |
| `tauri/src/coding/proxy_gateway/runtime/side_stores/codex_history.rs` | Codex Responses tool call 跨请求补全 |
| `tauri/src/coding/proxy_gateway/runtime/side_stores/gemini_shadow.rs` | Gemini thoughtSignature shadow 回放 |
| `tauri/src/coding/proxy_gateway/runtime/side_stores/responses_cipher.rs` | invalid encrypted content 的 provider-scoped 负缓存 |

### Transformer

| 文件 | 职责 |
|---|---|
| `tauri/src/coding/proxy_gateway/transformer/mod.rs` | public API 和模块边界 |
| `tauri/src/coding/proxy_gateway/transformer/types.rs` | `AiProtocol`、`ConversionRoute`、api format alias |
| `tauri/src/coding/proxy_gateway/transformer/traits.rs` | `InboundTransformer` / `OutboundTransformer` |
| `tauri/src/coding/proxy_gateway/transformer/kernel.rs` | JSON/error/SSE 转换入口，`ConversionContext` |
| `tauri/src/coding/proxy_gateway/transformer/kernel_tests.rs` | 跨协议 request/response/SSE 内核回归 |
| `tauri/src/coding/proxy_gateway/transformer/tool_media_tests.rs` | tool-result 图片跨协议与边界专项回归 |
| `tauri/src/coding/proxy_gateway/transformer/stream.rs` | `StreamKernel`、source stream state、target stream writer |
| `tauri/src/coding/proxy_gateway/transformer/sse.rs` | SSE block parser/writer |
| `tauri/src/coding/proxy_gateway/transformer/llm/model.rs` | LLM request/response/message IR |
| `tauri/src/coding/proxy_gateway/transformer/llm/tools.rs` | Tool、tool call、tool choice IR |
| `tauri/src/coding/proxy_gateway/transformer/openai/chat.rs` | OpenAI Chat inbound/outbound |
| `tauri/src/coding/proxy_gateway/transformer/openai/responses/mod.rs` | OpenAI Responses 模块入口 |
| `tauri/src/coding/proxy_gateway/transformer/openai/responses/request.rs` | OpenAI Responses request 入站/出站和 raw request sidecar |
| `tauri/src/coding/proxy_gateway/transformer/openai/responses/response.rs` | OpenAI Responses response 入站/出站 |
| `tauri/src/coding/proxy_gateway/transformer/openai/responses/shared.rs` | Responses reasoning、status、raw fragment merge 等共享语义 |
| `tauri/src/coding/proxy_gateway/transformer/openai/responses/tests.rs` | Responses request/response 精确回归 |
| `tauri/src/coding/proxy_gateway/transformer/openai/codex_tools.rs` | Codex Responses -> Chat tool context 展平/还原 |
| `tauri/src/coding/proxy_gateway/transformer/anthropic/inbound.rs` | Anthropic request/response -> IR |
| `tauri/src/coding/proxy_gateway/transformer/anthropic/outbound.rs` | IR -> Anthropic request/response |
| `tauri/src/coding/proxy_gateway/transformer/gemini/inbound.rs` | Gemini request/response -> IR |
| `tauri/src/coding/proxy_gateway/transformer/gemini/outbound.rs` | IR -> Gemini request/response 入口 |
| `tauri/src/coding/proxy_gateway/transformer/gemini/convert.rs` | Gemini message/content/tool 的双向公共转换 |
| `tauri/src/coding/proxy_gateway/transformer/gemini/stream.rs` | Gemini stream error helper |
| `tauri/src/coding/proxy_gateway/transformer/shared/signature.rs` | provider-local signature marker/heuristic |
| `tauri/src/coding/proxy_gateway/transformer/shared/lossy.rs` | 有损转换纯检测 |
| `tauri/src/coding/proxy_gateway/transformer/shared/thinking_config.rs` | Gemini thinking budget / effort 标准映射 + Anthropic 按模型分代的 thinking 写法（issue #437） |
| `tauri/src/coding/proxy_gateway/transformer/shared/tool_media.rs` | tool-result 图片识别、清理、限幅和目标媒体计划 |
| `tauri/src/coding/proxy_gateway/transformer/shared/tool_schema.rs` | 跨协议 tool JSON Schema 规范化 |

## 18. 与参考项目架构差异

本节记录 AI Toolbox 与参考项目的架构取舍差异。参考项目用于提供行为和边界对照，不是逐行移植目标；具体 checkout、baseline commit、增量范围和工作树处理规则统一记录在本节后面的“参考项目同步与吸收日志”，而不是散落在任务消息里。

当前方案按以下层次判断合理性和归属：

1. **OpenAI 官方协议语义和 reference fixture**：规范优先，决定 Responses 等公开协议的合法字段、状态和事件含义。
2. **AxonHub**：通用协议架构、统一 IR、Responses 聚合和 SSE 生命周期的主要参考。它与当前实现都采用 inbound -> unified model -> outbound 的转换方向。
3. **cc-switch**：Codex CLI tool identity、namespace 展平/恢复及供应商严格字段等渠道兼容边界的补充参考，不覆盖官方协议语义，也不决定 AI Toolbox 的通用 transformer 架构。
4. **AI Toolbox 当前源码、模块 `AGENTS.md` 和测试**：决定最终 runtime/transformer 所有权、failover 产品语义和本机 CLI Gateway 的实际行为。

AI Toolbox 与 AxonHub 相同的基础思想是：都使用统一中间模型，把入站协议转换成统一 request/response，再由出站 transformer 写成 provider 协议；流式响应也都存在“provider stream -> 统一事件/响应 -> client stream”的双向转换。

但当前实现边界不同：

| 维度 | AI Toolbox Proxy Gateway | AxonHub |
|---|---|---|
| 产品定位 | 本机 CLI 接管网关，服务 Claude Code、Codex、Grok CLI、Kimi CLI、Gemini CLI 的运行时代理 | 通用 API gateway，面向多渠道、多 endpoint、多请求类型 |
| 协议范围 | 只把 Anthropic Messages、OpenAI Chat、OpenAI Responses、Gemini Native 四种聊天协议纳入 transformer 矩阵 | `llm.Request` 覆盖 chat、compact、completion、embedding、image、video、speech、transcription、translation、rerank 等 |
| source 选择 | `runtime/routes.rs` 按 `/anthropic`、`/openai`、`/grok`、`/kimi`、`/gemini` 前缀和 forwarded path 推导 source protocol | 不同 API handler 绑定不同 inbound transformer；inbound transformer 把原始 HTTP request 转成 `llm.Request` 并写入 `RequestType` / `APIFormat` |
| target 选择 | `runtime/providers.rs` 从 provider meta/settings/config.toml 推导 `UpstreamProvider.target_protocol` | `SelectAPIFormat()` 根据 request type、入站 API format 和 channel endpoints 选择 candidate API format，再由 `selectOutboundForCandidate()` 取对应 outbound transformer |
| 是否转换 | `conversion_route()` 只有 `source_protocol != provider.target_protocol` 时创建；相同协议不进结构转换器 | pipeline 总是走 inbound -> unified -> outbound；如果启用 pass-through 且 API format 对齐，可以在 raw request/response/stream middleware 中回用原始 provider body |
| transformer 职责 | 纯 payload 转换：JSON body、错误 body、SSE；不读 DB，不拼 URL/header/auth，不接触 provider type | transformer 接收/返回 `httpclient.Request/Response`，出站 transformer 会构造 provider HTTP request；endpoint、headers、auth finalization、custom executor 与 pipeline 更紧密 |
| 编排位置 | 主编排集中在 `runtime/upstream.rs`：路由、候选 provider、模型改写、URL/header/auth、provider compat、side store、日志统计、failover | 主编排在 `llm/pipeline` + `internal/server/orchestrator`：middleware、candidate/channel retry、executor customization、持久化、pass-through、性能/限流/熔断等 |
| middleware 粒度 | 当前 runtime `Pipeline` 暴露 `on_inbound_request`、`on_outbound_body`、`on_stream_chunk`、`on_outbound_response`、`on_outbound_stream`、`on_error` 六个 hook；主要处理 request-scoped body 兼容和窄范围 reverse 回填 | 参考项目 middleware 有 inbound LLM request、inbound raw response/stream、outbound raw request/error/response/stream、outbound LLM response/stream 等多个钩子 |
| retry/failover | Gateway runtime 按 CLI manifest single/failover 和 provider attempt 处理，转换上下文随一次 attempt 的 request/response/SSE 传递 | pipeline 内建 same-channel retry、cross-channel switch、empty response detection、first event/non-stream timeout，并由 outbound transformer 状态推进 candidate/model |
| 跨请求状态 | `CodexHistoryStore`、`GeminiShadowStore` 是 runtime side store，不进入 transformer | orchestrator 的 `PersistenceState`、request execution、pass-through stream state、channel/model state 包装在 persistent transformer 和 middleware 周围 |
| 非聊天协议 | OpenAI legacy completion、embedding、image、video、rerank 等明确不属于当前 transformer 矩阵 | 非聊天请求是统一模型和 endpoint selection 的一等路径，部分 outbound transformer 内部按 `RequestType` 分发到子转换器 |

因此，AI Toolbox 当前不是参考项目的完整 pipeline port。更准确的固定定位是：

- **AxonHub = 主架构参考**：统一 IR、inbound -> IR -> outbound 生命周期、Responses 终态、stream 聚合和 middleware 逆序原则。
- **cc-switch = 渠道兼容边界补充参考**：工具结果媒体、Codex 工具身份、供应商严格字段等具体 wire 兼容；不决定通用 transformer 架构。
- **AI Toolbox 当前源码与测试 = 最终事实源**：决定本机 CLI Gateway 的协议范围、runtime/transformer 所有权和产品 failover 语义。
- 借鉴参考项目的 Inbound/Outbound + 统一 IR 思路，但把 transformer 收窄成本机 CLI 网关的纯聊天协议转换层。
- 把 provider 兼容、CLI 接管、URL/header/auth、日志统计、side store 和 settings 决策留在 runtime，而不是让 transformer 直接成为可执行 HTTP pipeline。
- 对同协议请求使用 runtime 直通语义，不引入参考项目那种可配置 raw body/response pass-through；这样能继续保留 AI Toolbox 对模型名、`[1M]` 标记、provider meta、billing CCH、cache injection 等本机 CLI 兼容处理。
- 如果未来要扩展 embedding/image/video/rerank，不能只在现有 `AiProtocol` 上加枚举；需要先决定是否把当前聊天专用 IR 扩展成通用网关式多 request type IR，还是在 Gateway 外另建非聊天代理路径。
- 如果未来要引入更完整的参考项目 pipeline 能力，应优先明确 runtime 与 transformer 的职责边界，避免把数据库、provider 表、auth、URL 和 executor 逻辑下沉到当前 transformer 模块。

当前还有多项有意保留的差异，后续对照参考项目时不能误判成待同步缺口：

- 合法 Responses cancellation 是协议终态，不触发 retry/failover 或 provider health 扣分；这与 AxonHub 的 terminal 解析一致，但不同于 cc-switch 当前把 cancellation 纳入错误检测的策略。
- Codex 同协议 Responses WebSocket 仅在 single/failover 模式按 §16.1 接入 runtime；聚合模式使用 HTTP/SSE，暂不支持 WebSocket。AxonHub 的全局 executor/session/pool 和服务端 orchestrator 仍不属于本机网关范围。
- Responses raw tool sidecar 的 `openai_responses_tool_signatures_complete` 和完整 signature 匹配，是 AI Toolbox 针对自身 request-scoped raw merge 的额外 fail-closed 门控。
- runtime 同时检查最终客户端 body 与原始 `upstream_response_body`，是本项目跨协议转换、retry/failover 和可观测性链路所需的双重分类，不要求照搬 AxonHub 的内部响应对象。
- **跨协议流式写回 OpenAI Responses 的 incomplete 终态与健康口径**：自 `2a9c1f53` 起，Chat / Anthropic / Gemini → Responses 在 `finish_reason=length` / `max_tokens` / `model_context_window_exceeded`（含上游截断）时出站统一使用官方标准 **`event: response.incomplete` + `response.status=incomplete` + `incomplete_details`**（对齐 OpenAI 规范与 AxonHub），不再借用旧版 `response.completed` 事件名。入站、forced SSE 聚合与 `SseUsageCollector` 仍同时兼容 `event: response.incomplete` 与历史 `event: response.completed` + `status=incomplete`。runtime 侧 HTTP `amend_health_after_stream` 与 WebSocket 保持一致：已向客户端送达合法 `Incomplete` 终态（`response.stream_terminal_delivered == true`）不扣 provider 模型健康分（遵循 F-1），只有未送达终态的流中断截断才记 `EmptyResponse`。

## 19. 参考项目同步与吸收流程

参考项目的价值主要是行为对照和 fixture 对照，不是代码翻译。同步时应以“当前代码是否仍满足同一 wire behavior”为标准，而不是以目录名、函数名或中间模型字段名是否相同为标准。本文记录每个参考项目的远端、ref、baseline commit 和已吸收结论；下一次同步必须从本文记录的 baseline 之后开始。

### 19.1 固定参考项目与目录规则

参考项目相对于 AI Toolbox 仓库根目录固定为：

| 项目 | 相对路径 | 默认远端 | 默认 ref | 角色 |
|---|---|---|---|---|
| cc-switch | `../cc-switch` | `https://github.com/farion1231/cc-switch.git` | `origin/main` | 渠道/provider 兼容边界补充 |
| AxonHub | `../axonhub` | `https://github.com/looplj/axonhub.git` | `origin/unstable` | 统一 IR、生命周期、SSE/Responses 终态的主架构参考 |

不得把任何机器绝对路径写入规则、脚本、代码或长期文档。不同机器只要保持同级目录关系即可复用本流程。

如果参考项目目录不存在：

1. 读取本文记录的远端地址和 ref。
2. 用远端地址和 ref 对应的目标分支 clone 到仓库根目录的同级相对路径，例如 `git clone --branch <branch> <remote> <sibling-path>`。
3. 记录实际 checkout commit，再开始增量分析。

如果目录已经存在：

1. 先运行只读 `git status --short --branch`、`git rev-parse HEAD` 和 remote/ref 检查。
2. 执行 `git fetch --prune origin <branch>` 更新 remote-tracking ref；fetch 不改 working tree/index，不能把它和 checkout/pull 混为一谈。
3. 工作树干净且当前 checkout 分支就是表中目标分支时，可以用 fast-forward 方式更新到对应 remote-tracking ref。
4. 工作树有用户改动、未跟踪文件或当前 checkout 不是目标分支时，不得 reset、checkout、pull、clean、覆盖或删除；直接基于 fetch 后的 remote-tracking ref、已有 commit 或 `git diff` 做分析，不改写该参考项目工作树。
5. 参考项目中的用户未跟踪文件不是本任务产物，必须保留。

若 baseline commit 不存在于当前仓库、远端发生历史重写，或目标 ref 无法证明包含 baseline，不能直接把当前 HEAD 当作连续增量；应先记录阻断原因并重新建立明确的 baseline，再分析后续差异。

### 19.2 参考项目源码查询入口

以下路径都相对于各参考项目仓库根目录。后续同步先按问题类型进入这些目录，再用字段名、事件名、函数名或 commit diff 做窄搜索；不要只看提交标题，也不要一开始扫描整个仓库。

cc-switch 主要用于查询 CLI 和 provider 的严格 wire 兼容：

| 查询目标 | cc-switch 起始位置 |
|---|---|
| HTTP 服务入口、route 和 handler context | `src-tauri/src/proxy/` 下的 `server.rs`、`handlers.rs`、`handler_context.rs` |
| 上游 URL、header、auth、转发、重试和 failover | `src-tauri/src/proxy/` 下的 `forwarder.rs`、`provider_router.rs`、`failover_switch.rs` |
| Claude/Codex/Gemini provider 模块与 source/target 判定 | `src-tauri/src/proxy/providers/` 下的 `claude.rs`、`codex.rs`、`gemini.rs`、`adapter.rs` |
| JSON 协议转换 | `src-tauri/src/proxy/providers/` 下的 `transform.rs`、`transform_responses.rs`、`transform_codex_chat.rs`、`transform_codex_anthropic.rs`、`transform_gemini.rs` |
| SSE parser、协议 stream adapter 和 Responses SSE | `src-tauri/src/proxy/sse.rs`，以及 `src-tauri/src/proxy/providers/` 下的 `streaming*.rs`、`codex_responses_sse.rs` |
| xAI native Responses namespace/sanitize | `src-tauri/src/proxy/providers/` 下的 `transform_codex_responses_namespace.rs`、`transform_codex_responses_xai_sanitize.rs`；生产调用点继续查 `src-tauri/src/proxy/forwarder.rs`、`src-tauri/src/proxy/handlers.rs` 和 `src-tauri/src/proxy/providers/codex.rs` |
| tool-result 媒体与残留媒体清理 | `src-tauri/src/proxy/` 下的 `tool_media.rs`、`media_sanitizer.rs` |
| 回归测试 | 多数测试与实现放在同一 Rust 文件的 `#[cfg(test)]` 中；先检索目标函数和 `#[test]`，不要假设一定存在独立 `tests/` 目录 |

AxonHub 主要用于查询统一 IR、公共协议转换和完整生命周期：

| 查询目标 | AxonHub 起始位置 |
|---|---|
| 统一 request/response、tool、reasoning 和 provider extension IR | `llm/model.go`、`llm/tools.go`、`llm/reasoning.go`、`llm/provider_extensions.go` |
| Transformer 接口 | `llm/transformer/interfaces.go` |
| 四类公共协议 | `llm/transformer/` 下的 `anthropic/**`、`openai/**`、`openai/responses/**`、`gemini/**` |
| provider 方言 | `llm/transformer/` 下的 `deepseek/**`、`moonshot/**`、`zai/**`、`bailian/**`、`xai/**`、`openrouter/**` 等；Codex/Copilot 专项继续查 `llm/transformer/openai/codex/**`、`llm/transformer/openai/copilot/**` |
| Pipeline 生命周期 | `llm/pipeline/` 下的 `pipeline.go`、`middleware.go`、`stream.go`、`non_streaming.go`、`empty_response.go`、`upstream_error.go` |
| 生产编排、候选 endpoint、执行与 retry | `internal/server/orchestrator/` 下的 `inbound.go`、`outbound.go`、`transformer.go`、`request_execution.go`、`retry.go`、`pass_through.go`、`select_endpoints.go` |
| Golden fixture | 各协议目录下的 `testdata/**`；Responses 重点查 `llm/transformer/openai/responses/testdata/**` |
| 完整用户路径 | `integration_test/openai/responses/**`，再按同级目录查其它协议或场景 |

按问题类型选择第一站：

| 问题类型 | 优先查询顺序 |
|---|---|
| 公共 JSON 字段或公开协议 shape 映射 | AxonHub `llm/transformer/<protocol>`，再核对官方协议语义和 AI Toolbox transformer |
| 统一 IR 字段、状态所有权、request-scoped metadata | AxonHub `llm/model.go`、`llm/pipeline/**`，再映射到 AI Toolbox `llm` / `ConversionContext` / `transformer_metadata` |
| SSE 事件、聚合、usage、错误或终态 | AxonHub 对应协议 stream/aggregator + `llm/pipeline/stream.go`，再核对 AI Toolbox `StreamKernel` 和 runtime response lifecycle |
| provider/channel 严格字段、header、URL 或直通 quirk | cc-switch `src-tauri/src/proxy/providers/**` + `forwarder.rs`，最终放入 AI Toolbox runtime/profile 边界 |
| Codex namespace、custom tool、tool_search 或工具身份 | cc-switch Codex transforms 与 Responses SSE，实现时继续保持 AI Toolbox request-scoped context 所有权 |
| retry、failover、错误分类或响应可观测性 | 先读 AI Toolbox runtime 的实际产品语义，再对照 AxonHub orchestrator/pipeline 和 cc-switch forwarder |

### 19.3 一次同步的标准步骤

每次用户要求“看参考项目网关部分最新改动”或等价请求时，按以下顺序执行：

1. 先阅读本文、目标模块 `AGENTS.md`、当前源码和相关测试。
2. 检查两个相对兄弟目录；缺失则按 19.1 clone，存在则先 fetch 远端 ref，再按工作树状态决定是否 fast-forward checkout 分支。
3. 从本文读取两个项目各自的 baseline commit，只分析 `baseline..<remote-tracking-ref>`，例如 `baseline..origin/main`；只有 HEAD 已确认等于该 remote-tracking ref 时才可以等价使用 `baseline..HEAD`。
4. 按 Gateway 相关路径和提交内容筛选增量，不能只按 commit message 判断；需要阅读真实 diff、测试和调用层级。
5. 对每条候选改动先分类：
   - **协议直通**：只吸收已证明的 provider/channel wire 兼容点，放在 `runtime` 的 profile、body/header/stream adapter 或 middleware。
   - **协议转换**：先以 AxonHub 的统一 IR、inbound -> IR -> outbound 生命周期、状态所有权、SSE/终态和 failover 思路为主，再吸收 cc-switch 的具体渠道边界；公共协议语义进入 transformer，provider-local 形态进入 `transformer_metadata`，跨请求状态留在 `runtime/side_stores`。
   - **不属于当前范围**：记录不吸收及原因，不为了对齐参考项目半实现 WebSocket、账号体系、数据库、非聊天协议或云端 orchestrator。
6. 对要吸收的行为映射到 AI Toolbox 当前源码位置，补最贴近用户路径的回归测试；仅有参考项目代码而没有当前路径证据时，不写成已确认缺陷。
7. 完成代码和测试后重新跑相关校验，再更新本文 baseline 和吸收日志；如果吸收内容改变 provider/channel wire 兼容、开关、触发条件、入参/出参处理或测试索引，还必须同步更新 `docs/gateway-provider-compatibility.md`。

每次吸收日志至少记录：参考项目 commit、增量范围、吸收内容、不吸收内容及原因、AI Toolbox 源码位置、回归测试位置、验证命令和当前状态（已吸收/待处理/明确不吸收）。Provider/channel 细节的最终事实写入 `docs/gateway-provider-compatibility.md`，本文只记录架构判断、baseline 和吸收结论。

### 19.4 本次初始对齐 baseline

以下是本次对两个参考项目进行初始内容吸收后的固定基线。首次增量审阅范围用于说明本次系统检查过的 commit 区间；为建立现有能力基线而额外回溯核验的关键提交单独记录在结论中。后续同步直接从 baseline 之后开始，不得从更早历史重新扫描，除非本文明确重建 baseline。

| 项目 | 相对路径 | 远端 ref | 基线 commit | 本次增量审阅范围 |
|---|---|---|---|---|
| cc-switch | `../cc-switch` | `origin/main` | `7761fd22872bc486e79be0797c105a86b53b4e34` | `815d27005bec4d8cae47778ee4e2e44c006d73f3..7761fd22872bc486e79be0797c105a86b53b4e34` |
| AxonHub | `../axonhub` | `origin/unstable` | `4015e770c33830a70bad387c6cfceed382192335` | `9264b39bac1463ad3936b73c59e92811c97f5d52..4015e770c33830a70bad387c6cfceed382192335` |

首次增量审阅范围（cc-switch 初始对齐）为 `a377d79303bc1e592d2783d559ca5bd6b8ba1417..878c26f31e012ba32b9772bd080bd4fa9e7d495e`；其后 2026-08-02 推进到 `ebbf141f`，2026-09-21 推进到 `970a6e4f`，2026-11-26 推进到 `aa4a8c63`，2026-11-30 推进到 `a5dd0c04`，2026-12-02 推进到 `64c9fb44a`，2026-12-17 推进到 `815d27005`，2026-12-17 推进到 `7761fd228`。AxonHub 2026-09-22 推进到 `5653bf0a`，2026-11-26 推进到 `69569658`，2026-11-30 推进到 `9264b39b`，2026-12-02 推进到 `4015e770`。表中“本次增量审阅范围”列始终记录最新一次推进，历史区间见对应日志条目。

本次增量吸收结论：

- 架构主次固定为 **AxonHub 主架构、cc-switch 渠道兼容边界补充、AI Toolbox 当前源码/测试最终定案**。
- 为建立 xAI native Responses 现有能力基线，额外回溯核验了 cc-switch `dbb5bd1537ed348dd4e490543b27c09e2efc86b9`。AI Toolbox 的 `runtime/compat/xai_responses.rs` 与 `runtime/upstream.rs` 已对齐其 namespace flatten/restore、input/tool_choice 同步改写、冲突拒绝、xAI sanitize、2xx JSON/SSE 恢复和 request-scoped 状态边界；生产门控接受 `providerType=xai|x-ai|grok`，并由 runtime 回归测试锁定。该行为属于同协议直通的 provider 方言兼容，不进入通用 transformer。
- 内置 xAI profile 的 Codex 工具默认 endpoint 是 `openai_chat`，并额外提供可手动选择的 `openai_responses` endpoint；Gemini/Grok 工具当前默认只提供 `openai_chat` endpoint。自定义或存量 Grok Responses provider 仍可触发上述 native Responses 兼容，但本次不改变内置 xAI/Grok endpoint 的产品默认值。
- cc-switch 的 `6c9d444`、`878c26f` 证明 tool-result media 不能继续作为 Chat tool role 的字符串 JSON；图片应按目标协议提取到 Chat synthetic user turn、Responses `input_image` 或 Gemini 原生媒体位置，同时保持无媒体结果的旧字节形态。AI Toolbox 已在 `c3a452a` 提交中吸收该图片子集，并由 transformer 回归测试锁定。
- cc-switch 的媒体识别规则吸收“stringified JSON、MCP image shape、嵌套 `content`、结构化 image data URL / 远程 URL、纯字符串 data URL 的 8 KiB 阈值与 malformed data URL 边界”，但没有逐行复制其 provider/runtime 代码。cc-switch 同时支持 file/audio tool media；AI Toolbox 当前 IR 不足以承载完整 file/audio tool-result roundtrip，本次明确不宣称已吸收。
- 当前实现位置为 `shared/tool_media.rs`、`openai/chat.rs`、`openai/responses/shared.rs`、`anthropic/inbound.rs` / `outbound.rs`、`gemini/convert.rs`；精确回归集中在 `transformer/tool_media_tests.rs`，覆盖并行工具结果、stringified/MCP、Anthropic 原生 block、Gemini 2/3、非法/远程 data URL、残留 base64 限幅和无媒体零差异。
- 源码终审额外确认并修复了 Gemini Native 同一 `content.parts` 中多个并行 `functionResponse` 被覆盖的问题；现在按工具结果拆成多个统一 IR tool message，并由 `gemini_parallel_function_responses_preserve_every_tool_result` 锁定。
- AxonHub 的统一 `llm.Request` / `llm.Response` IR、inbound -> IR -> outbound 生命周期、response/stream reverse lifecycle、Responses terminal/error 语义和 middleware 逆序原则与 AI Toolbox 当前架构一致，应继续作为主参考。
- 初始对齐时没有吸收 AxonHub 的 Responses WebSocket executor/session/pool；issue #342 后续专项只吸收 single/failover 的生命周期约束并实现一对一 runtime transport，见 §16.1。聚合模式暂不支持 WebSocket；数据库/channel/entity、云网关账号、全局 pool 和 orchestrator 仍不吸收。
- AxonHub `94704784` 的 Responses `cache_write_tokens` 已吸收：IR `Usage.cache_write_tokens`、`openai_usage_to_llm` / `usage_to_responses` 双向映射、`usage_parser::openai_usage` 写入 `cache_creation_tokens`；测试 `responses_usage_roundtrip_preserves_cache_write_tokens`、`parses_responses_cache_write_tokens_as_cache_creation`。
- AxonHub `7d095b63` 的 Responses namespace tools 展开已吸收：通用入站 `responses_tools_to_llm` 将 `type=namespace` 子 function 展成 `namespace__name`；raw fragment 带 `represented_tool_count`，出站 merge 按该计数消费结构化 tools 并恢复 namespace envelope；测试 `responses_namespace_tools_expand_into_ir_functions`。Codex→Chat 既有 `codex_tools` 路径与 xAI 同协议 flatten 保持不变。
- AxonHub `4b8ab0d6` 空 `finish_reason` 归一化已有等价覆盖（stream 解析过滤 empty string），不重复吸收。
- AxonHub `e18cc2e0` image RequestType、`5438dff5` session sticky、`a0205b75` 连接复用、渠道 UI/CIDR/backup 等与本机 Gateway 无关，明确不吸收。
- AxonHub `01707aa6` 的 streamed compaction 修复依赖其固定的 provider Responses transformer -> unified stream -> client Responses transformer 生命周期。AI Toolbox identity route 不进入 `StreamKernel`，因此不复制该 roundtrip 声明：Responses -> Responses 由 raw passthrough 字节保真；Responses -> Chat/Anthropic/Gemini 忽略 Responses-only compaction，同时继续转换普通 text/tool/terminal。回归测试为 `responses_identity_stream_preserves_compaction_bytes_without_kernel` 和 `responses_stream_drops_compaction_for_chat_without_losing_text`。非流 JSON compaction 与 `/responses/compact` 专项 facade 继续保留，不受该收窄影响。
- 2026-07-26 将 AxonHub baseline 推进到 `7d095b63`，吸收 namespace tools 与 cache_write usage；对 streamed compaction 增量完成生命周期核验后明确采用 identity raw passthrough，并删除生产不可达的 stream kernel compaction state/writer。

- **2026-09-03 将 AxonHub baseline 从 `7d095b63` 推进到 `dfbe2259`**，审阅增量 `7d095b63..dfbe2259`（145 个提交，其中后端 `llm/`+`internal/` 约 45 个；`889bc8ee` 已在此前的流式终态判定工作中单独吸收）。以下按当前源码更新吸收状态：
  - **已吸收：Anthropic 签名识别升级**（AxonHub `b117c4bc`，AI Toolbox `7fe83c1c`）。`transformer/shared/signature.rs::guess_signature_provider` 先检查标准 base64（含 unpadded）解码结果里的大小写不敏感 `claude` / `anthropic` 标记，再判断 Gemini protobuf，保留未知签名的既有边界。回归：`anthropic_signature_with_claude_marker_beats_gemini_protobuf_shape`、`contains_anthropic_model_detects_markers_case_insensitively`；同一提交还吸收 type-only tool_choice 与 GLM user_id 兼容，渠道事实见兼容文档。此前的“待处理”记录已过时，不应再据此重复实现。
  - **候选-低优先**：`d1cde099` Responses type-only `tool_choice`（`{"type":"image_generation"}` 无 name）——AI Toolbox Responses 方向已有 `RESPONSES_RAW_TOOL_CHOICE_METADATA_KEY` raw 保留兜底，其 `allowed_tools` 子集已在 2026-09-22 一轮吸收（见下方 `d5237439` 条目），剩余的有损点是「无 name 的普通 named choice 转 Chat/Anthropic target 时被丢弃」，由 `tool_choice_to_openai_and_anthropic_drop_type_only_choice` 锁定；`dfbe2259` 中 GLM/Zai `user_id` 需钳制 6-128 字符（Claude Code `metadata.user_id` 约 150 字符 JSON 触发 error 1214）——影响 Anthropic 直通 GLM anthropic 端点场景，直通字节保真语义下不便处理，等用户报告；`833853eb` Gemini fileData/image URL MIME 推断——我们响应式图片替换依赖显式 `image/*` mimeType，有反应式重试兜底。
  - **明确不吸收**：`a0b37424` 上游流中断映射合成 502（架构不同：axonhub 重试前可改状态码，AI Toolbox 写出 200 后由 `stream_outcome`/`error_category` 表达，且 first_token_ms/duration 已持久化）；`35133b6e`/`3b7e8618` 预提交重试边界（等价语义已存在：首包探测、empty-response、首个有协议意义 chunk 才算 provider 成功）；`92f81b32` TPS reasoning 重复计数（我们无独立 reasoning_tokens 列，`output_tokens` 已含）；`b62d3bcd` prompt_cache_key 从 trace/session 回退（我们已有更克制实现：Responses fallback + Chat allowlist，见 `docs/gateway-provider-compatibility.md` §2.3）；`49ade6f2` 兼容中转返回完整 JSON 文档（非流路径 `from_response_body` JSON-first 已覆盖，扁平 SSE 形态另行修复）；`86f9829e` 失败流 chunks 持久化（我们有 detail JSONL + bounded snapshot）；`16f08fed` 下游 Responses WebSocket（不改变「Responses WebSocket transport 需单独设计」的架构边界，且这是下游 WS）；`dfbe2259` 主体 endpoint/model 协议路由与 zai/doubao 专属 transformer 直路由（我们的等价物是 target protocol + ConversionRoute + `##` raw URL + apiFormat，架构不同）；`32b60edd` Codex alpha search 特性支持（未知新 item/tool 类型已由 raw responses fragment 机制前向兼容，等用户报告）；`e8d1037c` Gemini 出站流稳定 responseID（我们从不因缺 responseId 报错，且 IR envelope id 已提供流级关联）；其余为 quota/API key/OIDC/GC/trace/定价等 server 平台特性，本地代理无对应物。

- **2026-08-02 将 cc-switch baseline 从 `878c26f` 推进到 `ebbf141f`**，审阅增量 `878c26f..ebbf141f`（49 个提交，绝大多数为 presets/docs/ci/i18n/usage 前端）。触及 `src-tauri/src/proxy/**` 的提交为 `4bfb3fc3`（usage 去重 scope）、`c49cf96a`（Grok Build proxy/session 集成）、`3c1154be`（死代码清理）、`ff3bc242`（三个 panic path 防护）。吸收两条：
  - **已经吸收：Anthropic Messages SSE 非对象归一**（参考 cc-switch `ff3bc242` 的 `transform_codex_anthropic` / `streaming_codex_anthropic` 防护）。AI Toolbox 在 `runtime/upstream.rs` 的 `AnthropicSseAggregate::push_block` 中给 `message_start` 加 `filter(|m| m.is_object())` 门控，`content_block_start` 对非对象 `content_block` 归一为 `{"type":"text","text":""}`，使后续 delta 文本继续承接而不是静默丢弃成 completed 空输出；此路径本来就通过 `as_object_mut()` 避免 panic（比 cc-switch 更早防住），本次补齐了"不 panic 且不吞文本"的行为。回归测试 `anthropic_sse_aggregate_recovers_non_object_content_block_as_text`、`anthropic_sse_aggregate_non_object_message_does_not_panic`，位于 `runtime/upstream.rs`。
  - **已经吸收：DeepSeek 官方 Codex catalog mirror**（参考 cc-switch `8ae1ce85`）。对 `wire_api="responses"`（native Responses）且在 `base_url` 命中 `deepseek.com` 的 Codex provider，生成的 `ai-toolbox-codex-model-catalog.json` 镜像内置的 DeepSeek 官方 models.json（`tauri/resources/codex_deepseek_catalog_template.json`，freeform `apply_patch`、GPT-5 harness base_instructions、low/high/max reasoning、1m context），避免 neutral 模板把 DeepSeek 能力声明错配（如 image modality、text_and_image web search）。`CodexCatalogModelSpec.display_name` / `context_window` 改为 `Option` 以区分"用户显式值"与"默认兜底"：官方条目保留 vendor 声明，用户显式覆盖仍优先，未知模型克隆官方旗舰条目而不冒充。非 deepseek host 或非 Responses target 仍走 neutral 模板。实现位于 `codex/commands.rs`（`codex_official_vendor_catalog_models` / `codex_vendor_catalog_model_entry` / `fill_template_fields_from_static`），回归测试 `deepseek_host_native_catalog_mirrors_official_entries`、`non_deepseek_or_non_native_provider_keeps_neutral_template`。
  - **明确不吸收**：`c49cf96a` 的 Grok Build `x-grok-conv-id` / `x-grok-session-id` 会话提取（2026-12-17 核对：旧理由“不代理 Grok Build 产品”已过时，本仓已接入 Grok CLI `GatewayCliKey::Grok` 与 `/grok/v1/responses` 路由，且 Grok Build Responses 必填字段/序号已由 FIX-16/FIX-27 覆盖；但这两个请求头仍未作为会话线索提取）、`4bfb3fc3` 的 Claude Desktop proxy 与 session logs 去重（AI Toolbox 不代理 Claude Desktop）。`12b972a6` models.dev pricing sync、`cd17912f` Object.prototype walker、zip-slip、deeplink risk 等属前端/配置/CI 层，与本机 gateway 无关。

2026-09-15 issue #352 定点修复及多协议复查，参考快照为 cc-switch `42ac174dbc42e0cf50a50e60c5f2c3dcecca4560`（`origin/main`）与 AxonHub `48b7314a1c17d9545f729b2be3d9ed7fb05d60d1`（`origin/unstable`）。本次核对四协议的并行调用、SSE 历史回放和 forced SSE 聚合，不是完整增量同步，两个正式 baseline 不推进，也不改写参考仓库工作树。

- Responses 参考 cc-switch `append_responses_input_as_chat_messages` / `flush_pending_tool_calls` 及 `5e0f3442` 的相邻 commentary 合并，以及 AxonHub `convertInputToMessages` / `convertReasoningWithFollowing` 的 IR 分组。AI Toolbox 将该语义统一到 Responses 入站，补齐前置、调用间、调用后文本及 reasoning；保留非 assistant、结果、raw、compaction 边界，并重算 raw input 的恢复位置。实现与测试见 §8.4。
- Gemini 参考 AxonHub `outbound_convert.go` 的连续 tool message 分组、`outbound_stream.go` 的流级工具 index、`aggregator.go` 的逐调用累积，以及 cc-switch `transform_gemini.rs` 的唯一合成 ID/不回传合成 ID、`streaming_gemini.rs::merge_tool_call_snapshots` 的原生 ID/签名保留。实现与测试见 §8.5。
- 明确不照搬 AxonHub 入站“按函数名查最后一个 ID”的回填，也不采纳 cc-switch 将无 ID 的 chunk 内位置视作同一次累计调用的假设：不同 SSE 事件可以分别在 `parts[0]` 返回独立同名调用，只有原生 ID 能证明快照身份。无 ID 时保留每次调用；请求结果按待完成调用顺序配对。provider/orchestrator/global store 仍不下沉 transformer。
- 本地 HTTP 回归使用严格 Chat 和 Gemini 模拟上游，覆盖真实网关请求准备、响应转换、历史补全、逆序结果以及正文日志关闭/截断；不把这些测试表述成真实 Kimi/GLM/Gemini/Vertex 服务联调。
- 最终验证：`cargo test --jobs 2` 共 2357 个通过、8 个既有 ignored，包含全部集成测试与 doctest；`pnpm test` 共 584 个通过；`pnpm exec tsc --noEmit` 通过。本次累计新增 91 个回归用例，包含初次修复的 47 个和多协议复查补充的 44 个；改动 Rust 文件格式检查与 `git diff --check` 均通过。

2026-09-16 issue #356 定点修复：instruction（`system`/`developer`）消息位置改为按来源方向门控。参考快照为 cc-switch `e098279934a6041ebab35664c5fbd785df055ee0`（本地 checkout 与当时 `origin/main` 的提交；§19.4 表当时记录的 cc-switch baseline 是 `ebbf141f`，`e0982799` 是其之后的提交。2026-09-15 条目中的 `42ac174d` 只是该次专项核对用的参考快照，从未成为 baseline，原表述有误，已在此更正）与 AxonHub `dfbe22593ea33d62d1bc04d47a8e5d6c8b25d2bf`（本地 checkout == §19.4 记录的 `origin/unstable` baseline）。两条关键参考提交（cc-switch `b724f5dd`、AxonHub `9dfd6ac0`）同时存在于本次快照与各自 baseline 之内，因此本次不推进 baseline，也不改写参考仓库工作树。

- 参考快照与 remote-tracking 的增量核对（只读，不 checkout）：cc-switch `HEAD..origin/main` 24 个提交中触及 `providers/{transform,transform_codex_chat}.rs` 的为 `bd247a4a`（缺省 tool description）、`c6286e14`（grok reasoning effort）、`5e0f3442`（相邻 commentary 与待处理 tool call 合并），都不改 system/developer 位置结论；`transform_codex_chat.rs` 的 `collapse_system_messages_to_head`（3 处引用）与 `transform.rs` 的 `test_anthropic_to_openai_preserves_mid_conversation_system_in_place` 在 `origin/main` 上同样存在。AxonHub `HEAD..origin/unstable` 75 个提交未触碰 `llm/pipeline/cc/system_messages.go`，但给 `llm/transformer/openai/outbound_convert.go` 新增了 `mergeSystemMessages`（把多条 system 合并到**第一条 system 所在位置**）。该增量未推进 baseline、未吸收，只作为"Chat 出站对非 Claude Code 来源做合并"的同向佐证。

- 问题：网关把入站 `system` 消息**全部**合并到首条 system，于是 Claude Code 每轮追加的逐轮变化 `role:"system"` 提醒（`<total_tokens>N tokens left</total_tokens>`）把首条越堆越长，prompt 前缀在约 15.9 KB 处断开，上游前缀缓存整段失效（命中率 7.7%，同上游同模型的 Codex 路由 98.4%）。
- 参考结论（两个项目都是**按方向**分裂，不是按角色）：cc-switch `Anthropic -> Chat` 自 `b724f5dd revert(proxy): drop Anthropic system-message hoisting (#3775)`（2026-06-16，release notes 记录合并期命中率 99%→20%）起不再合并，回归测试 `test_anthropic_to_openai_preserves_mid_conversation_system_in_place` 直接点名 `<total_tokens>`；而 `Responses -> Chat` 在 `transform_codex_chat.rs:289` **无条件**调用 `collapse_system_messages_to_head`，注释明确"避免中间 system（如 Codex 的 `developer` 指令）"。AxonHub 从另一侧得到同一结论：Chat 出站是 1:1 `lo.Map` 不提，Anthropic/Responses 出站照旧提，另用 `llm/pipeline/cc/system_messages.go`（`9dfd6ac0`，2026-08-10）只对 Claude Code 客户端把前导块之后的 system 原位降级为 `user`。
- 吸收：新增 `transformer/shared/system_messages.rs::InstructionPlacement`，Chat/Responses writer 与 runtime Chat compat 共用；Anthropic 来源用 `PreserveOrder`（只合并前导连续块，块之后的 instruction 保 index、role 降级为 `user`），其他来源与同协议直通 body 用 `MergeToHead`（历史"全部合并到首条"）。**不吸收** cc-switch 的"原件保留 `system` role"形态：降级为 `user` 才能继续保证上游看不到中途 system role（AxonHub 同款取舍）。Anthropic target 不改：`conversion_route()` 只在 source != target 时创建，Anthropic 来源同协议直通，该 writer 只可能收到 `MergeToHead`。
- 回归：`shared/system_messages.rs` 单测覆盖 placement 门控、合并/保序两条路径与首条跨轮字节稳定；`kernel_tests.rs` 覆盖 Anthropic->Chat 尾随提醒保位、Responses->Chat 迟到 `developer` 仍合并、Anthropic->Responses `instructions` 只收前导块、Chat->Anthropic 全量合并；`runtime/upstream.rs` 覆盖带 Anthropic conversion route 的保序与直通/Responses route 的合并；旧的 `openai_chat_target_collapses_system_messages_to_head` 已按新规则改写。
- 本次实测（读取 `%APPDATA%\com.ai-toolbox\proxy-gateway\request-logs` 全量 307 条含 body 的 Codex 请求）：22%（68/307）的请求在 `input` 前导块**之后**仍带 instruction 项，共 144 条**全部是 `developer`**（最大一条 24,859 字符的 Codex 身份/指令块），跨轮 hash 稳定；打断 `function_call` 批次的 instruction 项为 0。这是"不能无条件降级"的直接依据，也是 Responses 方向必须保持 `MergeToHead` 的回归基线。
- 未纳入：Gemini target 仍把 instruction 提到 `systemInstruction`（`contents` 只有 user/model role，本次不改）。
- 明确不吸收：不引入"保留全部 system 于原位"或"按 provider 开关切换"的第三种模式；方向门控已覆盖两个真实客户端，多一个开关只会增加状态组合。
- 最终验证：本次改动只涉及 Rust 与文档。`cargo test --jobs 2` 在独立 `CARGO_TARGET_DIR` 下执行（默认 target 目录被正在运行的本机应用占用二进制，无法重链接）共 2378 个通过、8 个既有 ignored、0 失败，含 2163 个 lib 测试、174 个 coding 集成测试、4 个 deeplink、27 个 sqlite_jsonb 与 10 个 doctest；改动文件 `cargo fmt --check` 通过（仓库其它模块存在本次之前就有的 rustfmt 偏差，未一并处理）。`pnpm test` / `pnpm exec tsc --noEmit` 未执行：本机 pnpm 垫片指向缺失的 fnm alias，且本次未改动任何前端文件。


**2026-09-21 将 cc-switch baseline 从 `ebbf141f` 推进到 `970a6e4f`**（`origin/main`，2026-09-21 tip）。增量审阅 `ebbf141f..970a6e4f` 共 227 个提交，其中触及 `src-tauri/src/proxy/**` 的 50 个、触及 `src-tauri/src/**` 的 125 个；2026-09-15（issue #352）与 2026-09-16（issue #356）两次都只是定点核对，本轮补齐中段 `e0982799..42ac174d` 与后续 `42ac174d..970a6e4f` 的逐条分类。吸收三条：

- **已经吸收：Anthropic -> Responses 的 `max_output_tokens` 下限钳制**（参考 cc-switch `6e4b0e6e`，其 #7287 / #7103）。Responses API 拒绝 `max_output_tokens < 16`，而 Claude Desktop 的模型可用性探测发 `max_tokens=1`，原样转换会让严格上游返回 400、客户端把已映射模型判定为不可用。实现位于 Responses target writer `transformer/openai/responses/request.rs::llm_request_to_responses`（常量 `RESPONSES_MIN_MAX_OUTPUT_TOKENS = 16`）：`1..=15` 抬到 16，`16+`、`0` 与其它值保持原有透传语义。选择 transformer 而不是 runtime middleware，是因为这是 Responses 目标协议的 wire 约束，与 provider meta / `defaultMaxTokens` 无关，缺少 provider meta 时也必须生效。回归：`responses_writer_clamps_sub_floor_max_output_tokens`（writer 单元，含 `max_completion_tokens` 别名与 `0` 透传）、`anthropic_probe_max_tokens_is_clamped_to_responses_floor`（Anthropic 来源 -> Responses 目标端到端）。
- **已经吸收：DeepSeek vendor mirror 的 `supports_search_tool`**（参考 cc-switch `5a040348`，其 #6653 / #6647）。DeepSeek Responses API 没有 `tool_search`，而 Codex 用 `search_tool_enabled = supports_search_tool && namespace_tools` 决定是否把 MCP 工具藏在 `tool_search` 后面；native `/responses` 直通路径上网关无法代它实现 tool_search，工具因此永远调不到。内置官方镜像 `tauri/resources/codex_deepseek_catalog_template.json` 的 `deepseek-flash` 改为 `false`（`deepseek-v4-pro` 原本已是 `false`），与 cc-switch `origin/main` 的同名模板一致。**neutral 模板保持 `supports_search_tool: true` 不变**：跨协议（Chat/Anthropic）目标由网关把 `tool_search`/namespace 展平后下发，Codex 侧保留官方 defer 语义是既有设计；测试 `non_deepseek_or_non_native_provider_keeps_neutral_template` 现在锁死这条差异，vendor 镜像侧由 `deepseek_host_native_catalog_mirrors_official_entries` 断言 `false`。
- **已经吸收：StepFun 的 per-model effort 分档**（参考 cc-switch `3f75bbdf`）。厂商 reasoning 指南与两站模型页：`step-3.5-flash-2603` 支持 low/high，`step-3.7-flash` 支持 low/medium/high（默认 medium），无后缀 `step-3.5-flash` 不暴露 effort。`runtime/upstream.rs::infer_codex_chat_reasoning_config` 的 StepFun 分支改为 `supports_effort = model.contains("2603") || model.contains("step-3.7-flash")`，`effort_value_mode` 按模型分叉：`2603` 保持 `low_high` 收敛映射，`3.7-flash` 用 `passthrough`（套 `low_high` 会把 medium 塌成 high，造出 wire 上无差异的假档位）；`thinking_param` 仍为 `none`。规则留在 inference table 而不是 preset 级 `codexChatReasoning`，因为后者是 provider 级、会丢掉 per-model 门控。回归：`provider_compat_stepfun_uses_per_model_effort_tiers`（5 组模型 x 档位）。

- **明确不吸收：StepFun 的模型名识别分支**。cc-switch 该块还有 `haystack.contains("step-3.5-flash-2603")` 分支，用于“经聚合渠道跑该模型、但平台名/base_url 不含 stepfun”的场景。本项目 §5.19 与 §6 明确禁止仅凭 body `model` 识别供应商（避免 custom provider 被误套供应商方言），只保留“已识别 `providerType=stepfun` 之后的模型内能力细分”。
- **待确认：StepFun 的 catalog 档位显示**。cc-switch 同一提交还给其 Codex 预设声明 `reasoningLevels`（3.7-flash low/medium/high、2603 low/high）。本项目 Codex catalog 的 `supported_reasoning_levels` 由 `preset_models.json` 的 `variants` 推导，而该文件同时服务 OpenCode/Pi/OMP，补 variants 会改变这些工具的模型元数据，属跨工具产品决策，本轮不动。现状态：StepFun 预设声明 `reasoning: true` 且无 variants，Codex 目录推导出 `low/high/max`；由于 3.7-flash 现在走 `passthrough`，用户选择 `max` 会原样下发到上游（此前会被收敛成 high）。需要单独决定 Codex-scoped 的 per-model 档位来源。
- **已由后续提交覆盖（2026-12-17 核对）**：`b7da894b` / `914c8bb5` / `0a9a4378` / `bf325b25` / `dfc9b066` / `9e110053` / `054673e0` / `d05a11cc` 的 xAI native Responses sanitize 系列（根级 `oneOf/anyOf` 折叠、完成态 function_call 参数整型浮点改写与 2^64 拒绝、Codex multi-agent v2 `agent_message` input item 改写、未知 subagent SKU 回落到配置模型）。本项目 `runtime/compat/xai_responses.rs` 对齐的是更早的 `dbb5bd15`，目前只有 namespace flatten/restore、additional_tools 提升、tool 去重、null `reasoning_content` 清理、unsupported tool 过滤等子集，2026-12-17 核对：上述主体已在 2026-11-26 Batch 3 吸收（`include` 过滤、根级 `oneOf/anyOf` 折叠与 `automation_update` 安全 schema、`agent_message` 改写、完成态 `function_call` 整浮点转整数含 `>= 2^64` 护栏、xAI hosted `web_search` `tool_choice` 改写），未知请求/子 agent SKU 回落由 FIX-30 `rewrite_xai_unknown_request_model` 补齐（回归 `rewrite_xai_unknown_request_model_cases`、`xai_responses_passthrough_rewrites_unknown_model_with_provider_default`）；原“待处理”记录已过时。
- **已由后续提交/修复覆盖（2026-12-17 核对）**：`46f19a15` DeepSeek Chat 的 `prompt_cache_hit_tokens` / `prompt_cache_miss_tokens` 兜底——本仓 `usage_parser.rs` 只读 `input_tokens_details` / `prompt_tokens_details` 的 `cached_tokens`（另有 Kimi 顶层 `cached_tokens` 特例），DeepSeek 文档化字段缺失时会记 0 缓存命中、虚高成本；`12296aeb` 多字节 UTF-8 截断 panic——本仓 gateway 无 `mask_url`，但 `open_code/commands.rs` 与 `open_claw/commands.rs` 的解析失败预览仍是 `&content[..500]` 按字节切，含中文的配置会 panic；`9db9c56f` “工具调用全被丢弃时不得伪造成完成”——本仓 Chat -> Responses 对缺 name 的工具调用没有对应失败终态，2026-12-17 核对：`46f19a15` 已由 `usage_parser.rs::openai_usage_with_extra_cache_read_paths` 覆盖 DeepSeek `prompt_cache_hit_tokens`；`12296aeb` 的按字节切片截断已在 2026-11-26 批次修复；`9db9c56f` 已由 FIX-18 覆盖——Chat 源缺/纯空白 name 的工具调用被丢弃，全部无效时 Chat→Responses 发 `response.failed` code `upstream_tool_call_dropped`（回归 `chat_stream_to_responses_fails_on_blank_tool_names_and_reasoning_only_turns`、`chat_response_to_responses_rejects_reasoning_only_and_blank_tool_name_turns`）。
- **已于 2026-12-23 定向吸收（原“待确认（厂商语义）”）**：`c8262476` Kimi/Moonshot 撤出 reasoning 注入。厂商 2026-08 反馈其端点不再需要 tool-call reasoning 回放，注入占位符反而扰乱思维链。2026-12-23 已移除 `providerType=moonshot|kimi` 的 `backfill_tool_call_reasoning_content`（Chat）与 Anthropic tool thinking 规范化（仅保留 DeepSeek/MiMo 正向规范化），并同步更新 `docs/gateway-provider-compatibility.md` §5.4/§5.12；回归 `provider_compat_moonshot_rewrites_schema_without_tool_reasoning_backfill`、`provider_body_compat_moonshot_anthropic_preserves_tool_thinking_history`，详见下方 2026-12-23 条目。
- **已核对，结论为已覆盖或不适用**：`b78192e8` 空 `reasoning_content` 占位符（本仓 `transformer/stream.rs` reasoning 分支已有 `is_empty` 门控）、`7726c834` DeepSeek vision catalog（已由本仓 `29ef8420` / issue #368 覆盖）、`872ec775` Codex OAuth parallel tool calls（`ProviderBodyCompat::CodexOfficial` 已强制 `parallel_tool_calls=true`，见 §14）、`d8065cc6` 中途 system 保留（已由 F-15 方向门控覆盖）、`6b8f3643` 的 proxy body 上限（本仓 runtime 已有 16 MiB 请求体/解压上限；其 usage script 沙箱与 Grok 会话日志上限在本仓无对应模块）、`38cfafdc` Claude takeover 模型别名（本仓 Claude 接管不改写客户端模型别名）、`db346128` / `6243e20a` Codex OAuth 客户端身份（本仓透传客户端 `originator`/`version`，不存在用自家版本号伪造 Codex 身份的路由）、`84e75ad2` Pi CLI 接管（本仓 `GatewayCliKey` 不含 Pi）、`e724270d` / `17be9092` / `e0982799` 图片端点代理（本仓 gateway 不代理 images 端点，Image 能力走独立模块）、`bdeaac75` Alpha Search 与 Claude hosted WebSearch（新端点 + 新桥接特性，非缺陷修复；本仓按 raw fragment/lossy 处理 Responses hosted tool 声明）、`8272707d` / `33c80626` skills 打包安装（本仓 skills 走 git clone，无 zip 归档路径）、`fdbe3a85` OpenCode 模型批量添加与 `a659440b` 提示词外部编辑刷新（前端交互特性，无 gateway 语义）、`06082e18` MiniMax Code harness、`926af949` 编辑即投影 live 配置、`93bb91aa` 配置迁移路由、账号体系类（`a2e22f33`、`92d52916`、`c2ec78dd`、`0455a92c`、`f62c854a`、`15884b20`）、预设/定价/catalog 展示与 CI/i18n 类（`48e572cc`、`e12fc623`、`1435223b`、`746e2288`、`40cac1a6`）：本仓无对应模块、属产品/前端层，或语义已被既有实现覆盖，本轮维持未吸收。

- 最终验证：`cargo test --jobs 2` 全绿（lib 2383 passed / 10 ignored，coding 集成 185、deeplink 4、sqlite_jsonb 27、doctest 10，全部 0 failed；含仓库自带 compat registry 守卫 `compat_rule_registry_has_unique_names_and_static_evidence`，它在本轮首次抓到 StepFun 测试改名后注册表漏改）。`pnpm exec tsc --noEmit` 通过。`pnpm test` 713/714 通过，唯一失败 `web/test/features/coding/shared/sessionManager/sessionManagerDetailDomain.test.ts` 是本机 pnpm store 的 `node_modules/.pnpm/lucide-react@0.563.0_react@19.2.3/node_modules/react` 为不可信装入点（Cannot read package config ... unknown error），与本轮改动无关。改动文件的 rustfmt 检查：本轮新增代码无差异；`codex/commands.rs` 另有 8 处改动前就存在的偏差，已用 HEAD 版本复核确认为既有问题。
- **2026-09-22 将 AxonHub baseline 从 `dfbe2259` 推进到 `5653bf0a`**（`origin/unstable`，2026-09-22 tip；本地 checkout 工作树干净、`HEAD == origin/unstable`，未改写参考仓库）。增量审阅 `dfbe2259..5653bf0a` 共 95 个提交，其中触及 `llm/`、`internal/`、`integration_test/` 的 72 个；其余集中在 channel、quota、OIDC/信任代理、webhook、trace、分页与前端。吸收三条：

  - **已经吸收：Anthropic 目标保留客户端 cache_control 断点**（参考 AxonHub `7444f537`，其 #2342）。参考结论是不要把客户端已规划的 prompt-cache 断点重新规划：Anthropic 只允许 4 个 `cache_control` 断点，而本仓 `runtime/cache_injector.rs` 的 message anchor 始终按“距末尾 20 块窗口”选择，位置每轮都变，会让序列化前缀 hash 改变、每轮都付满额 cache write。实现现在按 `normalize_message_contents` -> `sanitize_unsupported_cache_controls` -> `trim_cache_controls_to_limit(body, 4)` 顺序整理，随后只在有剩余预算时补结构锚点（缺什么补什么，不再无条件重建 tools/system 断点；tools 先于 system 且**消耗预算、总数绝不越过 4**，否则 Anthropic 会直接 400），并且仅当 `count_message_breakpoints(body) == 0` 时才注入 planner 的 message anchor。客户端断点超过 4 个时确定性裁剪：先丢最早的 message 断点，再丢最早的 tools/system 断点。回归：`cache_injector` 的 `preserves_client_structural_breakpoints_and_fills_message_anchors`、`keeps_client_message_breakpoints_without_replanning`（断言 body 字节完全不变）、`trims_excess_client_breakpoints_deterministically`、`keeps_structural_anchors_within_breakpoint_limit`（3 个客户端断点 + 未打点 tools/system 时只补 tools，总数保持 4）、`keeps_string_system_untouched_when_budget_is_spent`。

  - **已经吸收：Codex official 出站剥离 `user`**（参考 AxonHub `147e6791`，其 #2352）。Chat 侧客户端仍可能带顶层 `user`，而 ChatGPT Codex 后端对该字段直接返回 400。实现位于 `runtime/upstream.rs::apply_codex_official_responses_body_compat`，与既有的 `max_tokens`/`max_completion_tokens`/`metadata` 清理一致。回归：`provider_body_compat_codex_official_responses_forces_required_fields`。

  - **已经吸收：`allowed_tools` tool_choice 保真**（参考 AxonHub `d5237439`，其 #2519 / #2504）。参考语义是 `mode` 与工具子集必须整体保留，只保留 `mode` 会静默放开调用方的白名单、把子集塞进空 function name 也会写出非法形态。AI Toolbox 原先在 `tool_choice_from_openai` 里对 Responses 扁平形态只取 `mode` 并降级成字符串（`{"type":"allowed_tools","mode":"auto","tools":[...]}` -> `"auto"`），Chat 嵌套形态则变成空 name 的 `Named` 后在各 writer 被丢弃。本轮在 IR 增加 `ToolChoice::AllowedTools(AllowedTools { mode, tools })`：入站同时识别 Chat 嵌套（`allowed_tools.mode/tools`）与 Responses 扁平（顶层 `mode`/`tools`）两种形态，selector 保持原 wire 对象；出站时 Chat writer 写回嵌套形态并把 function selector 归一为 `{type, function:{name}}`，Responses writer 写回扁平形态与 `{type, name}`，非 function selector（例如 MCP `{"type":"mcp","server_label":"local"}`）没有形态差异，原样转发。Anthropic/Gemini 目标没有白名单形态：Anthropic 只保留 mode（`required`/`any` -> `{"type":"any"}`，无 mode 时丢弃），Gemini 只保留 mode 对应的 `functionCallingConfig.mode`（无 mode 时按既有 type-only 行为输出 `ANY` 且不锁定名字）。Responses 目标的 raw sidecar（`RESPONSES_RAW_TOOL_CHOICE_METADATA_KEY`）保持不变，因此 Responses -> Responses/compact 仍是字节级保真。回归：`shared/messages.rs` 的 `tool_choice_from_openai_preserves_allowed_tools_subsets`、`tool_choice_allowed_tools_rebuilds_each_wire_shape`，以及 kernel 级 `allowed_tools_tool_choice_keeps_subset_across_openai_routes`（Responses -> Chat -> Responses 往返 + Anthropic/Gemini 降级）。

  - **不吸收 AxonHub 的 raw-vs-structured 一致性守卫**：其 `rawToolChoiceMatchesCurrentTools`（`responses/request_extensions.go`）在 raw sidecar 与当前结构化 tool_choice 不一致时放弃 raw、改用结构化结果。本仓 IR 在一次请求内不会被改写 `tool_choice`，且 raw sidecar 只在“同一次 Responses 入站 -> Responses 兜底出站/compact”路径恢复，不存在参考项目那种序列化/再解析后失配的场景；直接照搬只会增加一个本仓不可达的比较分支。

- **2026-09-22 AxonHub 增量中的待处理与明确不吸收项**（同一区间 `dfbe2259..5653bf0a`）：

  - **待处理（需要跨层方案，本轮已回退）**：`834eea2b` GLM-5.2+/5.3 方言（GLM-5.3 恒开思考）。本仓 Z.ai 的 `thinking.type` 有两个写入点：`runtime/upstream.rs::apply_zai_openai_chat_thinking_compat`（body compat 层）与 Codex -> Chat reasoning 矩阵 `apply_codex_chat_reasoning_config`（有 provider meta 的目标路径会在 `reasoning_enabled == false` 时清 `reasoning_effort`、写 `reasoning.effort`/`thinking_param`）。只改前者会让“有 provider meta”与“无 provider meta”两条路径分叉，并可能被后者覆盖，因此本轮完整回退，不改半成品。要做必须在 reasoning 矩阵里统一决定 `thinking.type` 的最终值，并补 5.2+/5.3 与 GLM-4.x 的分档回归。
  - **待确认（架构/产品决策）**：`19a3c27d` 把 Anthropic `max_tokens` 默认值改为模型卡输出上限。本仓 `transformer/anthropic/outbound.rs` 仍固定 `8192`，transformer 按架构不能读模型目录；若要吸收，需要由 runtime 基于 provider meta/模型卡注入默认值（与既有 `defaultMaxTokens` 上限补齐/截断同一位置），属新增设计而不是补字段。
  - **明确不吸收**：`fd4158ef` 多条 system 合并 + “迟到 system 提到最前”与本文 §19.4 记录的 F-15 / issue #356 结论（Anthropic 来源保序、迟到 instruction 原位降级为 `user`）相反，继续不采纳；`35434951` 请求体上限本仓已有 16 MiB（`runtime/http_io.rs` `MAX_REQUEST_BODY_BYTES`、`content_encoding.rs` `MAX_DECOMPRESSED_BODY_BYTES`）；`cb62c2a1` 已被 `67e51377` revert，净效果为零；`9ba9a5c7`、`d46fbcf4` 属 images 端点，本仓不代理；`f4fffa76`、`2cf12695` 等 OIDC/信任代理/账号/安全类，以及 channel、quota、webhook、trace、分页、前端类提交，本机 CLI 网关没有对应物。

- **最终验证（2026-09-22 AxonHub 一轮）**：`cargo check --lib --no-default-features` 通过（该命令在本轮抓到一处只有 `cargo test` 看不出的缺陷：`cache_injector.rs::count_cache_controls` 被新生产代码调用却仍带 `#[cfg(test)]`，已去掉属性）；`cargo test --jobs 2 --lib --no-default-features transformer::` 294 passed；`cargo test --jobs 2 --lib --no-default-features`（cache_injector、upstream body compat、allowed_tools、tool_choice 相关 24 项）全绿；随后按根规则执行的全量测试结果见提交说明。

- **2026-11-26 联合推进双参考项目基线**：cc-switch `970a6e4f..aa4a8c63`（`origin/main`，1,494 个 no-merge 提交）、AxonHub `5653bf0a..69569658`（`origin/unstable`，420 个 no-merge 提交）；两个参考仓库工作树只读未改动。经逐条源码核验后分 4 批吸收全部 30 项高优先缺陷/兼容修复及 4 项推荐 P2 优化，并严守三条红线（`tool.strict` 仅 Anthropic 入站解析与 Anthropic→Responses 显式 `"strict": false`，绝不向 Anthropic 出站写 `strict`；供应商方言仅由 effective `providerType` 门控、不凭 URL 子串或模型名猜测自定义供应商；跨协议 Responses 流式 `incomplete` 维持外层 `response.completed` + `status:"incomplete"` + `incomplete_details`）：
  - **Batch 1（安全、传输、计费与 UTF-8 止血）**：
    - `tauri/Cargo.lock` 升级 `mio 1.1.1 -> 1.2.1`（Windows 监听 socket 带 `WSA_FLAG_NO_HANDLE_INHERIT`）；`runtime.rs::check_local_browser_guard` 对非 `/health` 拒绝携带 `Origin` 及回环 DNS rebinding `Host`（HTTP 403）；`runtime/upstream.rs::ensure_not_self_loopback` 阻止代理转发回自身监听端口（错误不泄露 URL/Key）；`runtime/upstream.rs::filter_private_outbound_fields` 保留 `tool_use.input` / `functionCall.args` / `function_call.arguments` 内的 `_` 前缀用户字段；`runtime/upstream.rs::describe_reqwest_error` 展开错误链并脱敏 URL；`runtime/header_preserving_client.rs::connect_direct_happy_eyeballs` 按 RFC 8305 实现 IPv6/IPv4 交错建连与直连字面 IP 快路径；`listen.rs::format_listen_base_url` 为裸 IPv6 补方括号；`usage_parser.rs` + `usage_stats.rs` + `session_import.rs` 支持 Anthropic 1h 缓存写 `cache_creation_1h_tokens`（1.6x 5m 费率）、DeepSeek `prompt_cache_hit_tokens`、Vertex 字符串 int64 与非零缓存链优先、Gemini `toolUsePromptTokenCount`、错误文本 4096 字符 UTF-8 安全截断以及多段斜杠模型前缀匹配；`open_code/commands.rs` 与 `open_claw/commands.rs` 修复 `&content[..500]` UTF-8 截断 panic。
  - **Batch 2（跨协议 Transformer 与流式/聚合闭环）**：
    - `transformer/stream.rs` 修复 Chat SSE 缺失 `tool_calls[].index` 时的多工具索引追踪、Chat 目标 `write_chat` 工具头去重（仅首块写 `id`/`type`/`name`）、Anthropic SSE `tool_use.id` 归一化、`finish_anthropic_message` 关闭全部未闭合工具块、`[DONE]` 后忽略尾随脏块、空 `arguments.done` 不覆盖已流式增量、Mistral 数组 `delta.content` `thinking` 块与 `<thinking>` 流式前缀；跨协议审核/截断终态闭环（Chat `sensitive` → `content_filter`、Anthropic `model_context_window_exceeded` / `pause_turn` / `stop_sequence`、Gemini `LANGUAGE` / `IMAGE_SAFETY` / `IMAGE_PROHIBITED_CONTENT` / `IMAGE_RECITATION`、Responses `incomplete_details` 与零用量空 `response.incomplete` 转 `incomplete_empty_response` 流错误）；`runtime/upstream.rs` 补全 `OpenAiChatSseAggregate` 的 `citations`/`refusal`/`reasoning_text`/无 index 工具追踪，并在空响应检查中豁免 Anthropic `refusal`、Chat `content_filter`/`sensitive` 与 `reasoning_text`。
    - 请求/非流转换：`anthropic/inbound.rs` 优先处理 `thinking.type="disabled"|"between_tools"`、`disable_parallel_tool_use` 双向映射、`tool.strict` 仅入站解析、`normalize_anthropic_tool_use_id`；`anthropic/outbound.rs` 默认 `max_tokens` 提升为 `32000`；`shared/tool_schema.rs` 递归清理 `required: null`；`shared/messages.rs` 识别 `reasoning_text` 与 `<thinking>`；`openai/responses/{request,shared,response}.rs` 提升 `input[].type="additional_tools"`、Anthropic→Responses 显式 `"strict": false`、`json_object` 缺失 `"json"` 提示注入、交错工具结果重排与 `msg_` 响应消息 ID；`openai/chat.rs` 降级孤儿 `tool` 消息（空 `call_id` 全协议降级，非空未匹配 `call_id` 仅 `OpenAiResponses` 来源降级以保持 Gemini 未匹配结果契约）、丢弃空 `user` 消息、纯 reasoning 助手写 `content:""`、图片 `detail:"original"` 归一为 `"auto"`；`gemini/convert.rs` 接受 `system_instruction` 别名、遵循 `InstructionPlacement` 中途 system 延后、含 `$ref` JSON 工具结果包装与 `toolUsePromptTokenCount`。
  - **Batch 3（Native Responses 直通与供应商方言）**：
    - 新增 `runtime/compat/codex_responses.rs`（非 `CodexOfficial` 原生 Responses 直通）：清理 Codex 0.163+/0.167+ OpenAI 私有字段、无 `call_id` 工具结果转 user 消息、并行工具批次中交错 developer/system notice 延后重排、Moonshot/DeepSeek 严格助手历史修复、历史 `function_call.arguments` 重复 JSON 键去重（last-value-wins），以及协议违规触发的迟到工具参数 SSE 补全流适配器（保持对退化单行扁平 SSE 的实时直通，不在 EOF 伪造 `\n\n`）。
    - 补齐 `runtime/compat/xai_responses.rs` 历史缺口：过滤 `include` 的 `output.encrypted_content`、根级 `oneOf`/`anyOf` 折叠（required 取交集）与 `automation_update` 安全 schema、`agent_message` 改写、强制 `tool_choice:{"type":"web_search"}` 改写为 `"required"` 并过滤其它工具、完成态 `function_call` 整浮点转整数（含 `>= 2^64` 防饱和守卫，跳过 delta）。
    - 供应商方言（严格 `ProviderBodyCompat` 门控）：Moonshot Kimi K2.6/K2.7 Code/K3 清理固定采样参数、xAI Chat `grok-4*`（排除 `non-reasoning`）清理 penalty/stop、Copilot Chat 清理 `stop`、Ollama 按请求 `stream:true` 判定 NDJSON 解码 + `Accept: application/x-ndjson` + `options` 透传 `seed`/`frequency_penalty`/`presence_penalty`、非官方 Codex 清理 ChatGPT 身份头（保留 `session_id`/`x-codex-turn-state`）、`ProviderBodyCompat::OpenCodeGo` 注入 `x-opencode-session`、GLM 中文纯文本校验识别与 `file`/`input_file`/`input_audio`/`document` 替换。
  - **Batch 4（整流器、Side Store、重试与推荐 P2）**：
    - `runtime/thinking_budget.rs` + `runtime/upstream.rs` 新增拒关思考（`thinking.type="disabled"` 被拒）单次移除重试；扩展 `detect_responses_encrypted_content_error` / `build_responses_encrypted_content_rectified_body` 覆盖 Azure 跨资源、加密工具输出、`array_above_max_length` / `Expected an ID that begins with`（剥离非 `item_reference` 顶层 `id` 保留 `call_id`）及 HTTP 200 SSE 首包前不透明状态单次重试（含 Claude→Responses）；`can_retry_current_provider` 对 HTTP 401/402/403（`GatewayFailureKind::Auth`）跳过同 provider 重试立即 failover；`side_stores/codex_history.rs` 按客户端 session/thread 头隔离 `call_index` 并保留 `extra_content`；`side_stores/gemini_shadow.rs` 提升单会话轮次上限至 256 并支持长工具历史缺失 `thoughtSignature` 回填；DeepSeek effort 映射更新为 `minimal/low -> low`、`medium/high/xhigh -> high`、`max -> max`；`transformer/gemini/convert.rs::gemini_thinking_config` 按代映射（2.5 Pro 下限 128、3 Pro `medium->high`、3 禁思转 `minimal`/`low`、带档位后缀别名跳过）；`transformer/sse.rs` 引入零拷贝 `SseBuffer`/`SseBlocks` 并接入 `StreamKernel`。
  - **明确延后/不吸收**：Claude Code `WebSearch`→Responses 托管搜索桥接（`513a7822`，需产品级能力评估）、`message_start` 估算 `input_tokens`（`847e5919`，原判定与精准计费口径冲突；2026-11-26 以「更小的正数 delta 修正值覆盖起始估算」的窄口径吸收，见 §10）、Z.ai GLM-5.2+/5.3 跨层推理重构（`834eea2b`，需与 reasoning 矩阵统一重构）、Codex Compaction 保留 `tools`+`tool_choice:"none"`（`ffffd43c`），以及所有仅凭 URL/模型名猜测供应商身份的启发式。
  - **最终验证（2026-11-26）**：`cargo check --manifest-path tauri/Cargo.toml --lib --no-default-features` 0 告警通过；`cargo test --manifest-path tauri/Cargo.toml --lib --no-default-features --jobs 2` 3,406 passed / 0 failed / 16 ignored；集成测试 `--test coding --test deeplink --test sqlite_jsonb` 308 passed（`coding` 253、`deeplink` 5、`sqlite_jsonb` 50）/ 0 failed；合计 3,714 passed / 0 failed。

- **2026-11-26 缓存断点策略演进（cc-switch `b9263a80`）**：把无客户端 message 断点时的 message anchor 从“最新一块 + 距末尾约 20 block 的窗口边界”改为 cc-switch 的“最新可缓存消息 + `messages.len() >= 4` 且预算有余时的倒数第 2 条 `user` 消息”。旧窗口索引随消息增长而移动，下一轮会移除上一轮的旧锚点；在把 `cache_control` 纳入序列化前缀哈希的上游链路上，这会把命中边界拉回旧锚点位置（实测 Codex→Anthropic 第三方链路只命中约 62k/86k）。新策略让上一轮的 latest 在下一轮成为 older anchor，断点始终靠近末尾。保留 `count_message_breakpoints(body) == 0` 门控、4 断点裁剪、结构断点数组级判重。回归：`continuous_tool_loop_anchors_latest_and_prior_user`、`long_history_ending_with_assistant_marks_latest_assistant_and_second_last_user`、`does_not_duplicate_when_latest_fallback_lands_on_prior_user`、`preserves_client_structural_breakpoints_and_fills_message_anchors`。

- **2026-11-30 定点推进双参考项目 baseline（只审阅代理转换相关增量）**：cc-switch `aa4a8c63..a5dd0c04`（`origin/main`，124 个 no-merge 提交，其中 14 个触及 `src-tauri/src/proxy/**`）、AxonHub `69569658..9264b39b`（`origin/unstable`，6 个提交，全部与 Ollama/模型目录相关）；两个参考仓库工作树保持只读，未 checkout、未改动。本轮不重新分类与代理转换无关的 UI、文档、CI 提交，只核对上述 proxy 增量和相关源码。吸收六项：
  - **A. 原生 Responses 迟到参数事件的函数身份回填（cc-switch `9c2a2b9d`，issue #7912）**：`runtime/compat/codex_responses.rs::LateArgumentsRepair` 从 `response.output_item.added` 按条目 `id` 记录 `function_call` 的 `name` / `call_id`，仅在字段为空时回填到 `output_item.done` 的 `item`、`function_call_arguments.done` 的顶层 `name`，以及 `response.completed` / `incomplete` 等终态的 `response.output[]`。空条目 `id` 不作键、已有非空值不覆盖、无匹配身份不造值、未改写块按原始字节输出；只处理 `function_call`，不改变原有空 arguments 补全行为。回归：`late_arguments_repair_carries_identity_into_function_call_end_events`、`late_arguments_repair_carries_identity_into_terminal_output_snapshots`、`late_arguments_repair_never_keys_identity_by_an_empty_item_id`、`late_arguments_repair_keeps_non_empty_upstream_identity`、`late_arguments_repair_fills_identity_on_a_held_event`、`late_arguments_repair_leaves_untouched_blocks_byte_identical`。
  - **B. Claude 客户端响应 `model` 回写（cc-switch `50473613`，issue #10108）**：新增 `runtime/compat/anthropic_response_model.rs`，仅当响应成功、客户端为 Claude / Claude Desktop、客户端协议为 Anthropic Messages 时，把回给客户端的非流 JSON 与 SSE 事件中的顶层 `model` 和 `message.model` 改回请求模型。门控不比较网关转发的上游模型：中继可能在无映射时归一化或替换模型名，而回写函数在响应已匹配时不改字节；SSE 事件不含 `"model"` 时直接原字节透传，不解析 JSON。出站请求、usage 与定价仍使用真实上游模型（`requested_model` / `upstream_model_id` 分开记录）。非流改写后更新 `response_body_bytes` 并删除上游 `Content-Length` / `ETag` / `Content-MD5`，由 `write_response` 重新计算长度；SSE 保留 event/id/retry/comment 与换行风格，未变化事件原字节透传，非 identity `Content-Encoding` 的流跳过该包装器；包装器同样受 64 MiB 未完成事件上限保护。回归：`anthropic_response_model` 模块 9 个用例、`claude_json_model_rewrite_updates_body_bytes_and_drops_stale_entity_headers`。
  - **C. 语义 TTFT（cc-switch `d4290287`，issue #9952）**：新增 `runtime/first_output.rs::FirstOutputProbe`，`write_streaming_body` 的 `first_token_ms` 改为首个真正携带模型输出的事件：Anthropic 跳过 `message_start` / `ping` / 空 `content_block_start` 等生命周期帧；Responses 跳过 `response.created` 与非工具 `output_item.added`；Chat 的 role-only delta 计入（隐藏推理模型会先发 role，输出 token 总数也包含该推理）；Gemini 只认非空 text / functionCall；未知协议保持任意非空 data 即输出。判定跨 chunk 且对多字节 UTF-8 安全；非 SSE 流保持首 chunk 语义；未完成事件超过 1 MiB 或检测到退化扁平 SSE（issue #318/#404 风格）时回退首 chunk 语义。Codex Responses WebSocket 的投递帧复用同一值判定（`value_starts_output`），不再以 `response.created` 首帧计时。前端 `formatTps` 对 `success === false` 的请求不再计算 TPS。回归：`first_output` 模块 8 个用例、`responses_values_count_only_semantic_output`、`degenerate_flattened_sse_falls_back_to_first_chunk`、`gatewayFormatters.test.ts` 37 passed。
  - **D. SSE 单事件 64 MiB 上限（cc-switch `8b045ff7`，issue #9938）**：`transformer/sse.rs` 新增 `MAX_SSE_EVENT_BYTES` 与 `SseBuffer::pending_bytes()`（只统计未完成事件并含未解码 UTF-8 尾）；`StreamKernel::push_chunk` 在排空完整事件后若未完成事件超限，清空缓冲并以目标协议错误事件终止；`wrap_late_arguments_repair_sse_stream`、`wrap_namespace_restore_sse_stream`、B 的 Anthropic 模型回写包装器与 pipeline 反向包装器（`wrap_pipeline_outbound_sse_stream`）在排空完整事件后检查未完成缓冲，超限时把错误排在已解析事件之后（`pending.push_back(Err)`）并以 `Err(String)` 终止，避免 writer 在首个错误处丢弃已排队的完整事件。非 identity `Content-Encoding` 的流式响应不做解压：同协议直通跳过全部文本 SSE 包装器、记录器与首块语义探测并原字节透传，writer 不向压缩流追加明文错误事件、干净 EOF 记为 Completed（首 chunk 计 TTFT、usage 留空）；需要跨协议转换或 Ollama NDJSON 转换时删除实体校验头并在首块送达客户端前以 502 fail-closed；非流客户端/compaction/aux 的 SSE 聚合先按缓冲上限解压再交给文本聚合器，不支持的编码 fail-closed。完整但超限的单事件仍走既有解析路径，不在本项范围。回归：`kernel_fails_a_stream_whose_single_event_exceeds_the_buffer_limit`、`late_arguments_repair_stream_fails_when_an_event_exceeds_the_limit`、`namespace_restore_stream_fails_when_an_event_exceeds_the_limit`、`sse_stream_fails_when_an_event_exceeds_the_limit`、`*_delivers_parsed_events_before_the_limit_error`、`sse_buffer_pending_bytes_*`，压缩流 `compressed_sse_http.rs` 的 `same_protocol_compressed_stream_is_forwarded_byte_identically`、`cross_protocol_compressed_stream_fails_closed_before_the_first_byte`、`compressed_sse_for_a_non_streaming_client_is_aggregated_after_decompression`、`compressed_sse_native_compaction_passthrough_survives_decompression`，writer 单测 `compressed_stream_is_forwarded_byte_identically_and_completes`，聚合解压单测 `sse_aggregation_body_stream_*`。
  - **E. Claude `api-request` / `requestRef` 会话计时（cc-switch `9967927c`）**：`session_import/parsers.rs` 记录每个 `api-request` 行的 `id -> timestamp`，回复块 `requestRef` 能解析时起点取 `max(parentUuid 链起点, 发送时间)`；父链不可解析或缺失时回退到发送时间，只有两者都不可用才不估；引用缺失或未知时保持旧行为，引用时间早于链起点时保留链起点。Claude / ClaudeDesktop parser revision 升到 8，使既有会话重扫时刷新 `duration_ms` / `first_token_ms`。回归：`claude_reply_is_timed_from_the_request_that_produced_it`（重发、无 `requestRef`、未知引用、更早引用、无父链但有 `requestRef` 五种情形）。
  - **F. Gemini-behind-Chat 工具 schema 适配（cc-switch `1963028e`，issue #9168/#10032）**：新增 `runtime/compat/gemini_chat_schema.rs`，在 Chat 目标 generic 之后的 `apply_provider_body_compat_after_generic` 挂载。只有解析后的上游模型为 Gemini（允许 relay 前缀、大小写不敏感）时才删除 schema 节点上的非字符串 `enum`（`type:"string"` 节点保留字符串成员；非字符串节点删除 `enum` 并把 `Allowed values: ...` 追加到 `description`）；所有 Chat 目标都删除 Codex multi-agent v2 的非标准 `encrypted` 关键字。递归只进入 schema 关键字，不进入 `default` / `examples` / `const`；除 `encrypted` 清理外，其它模型与不含 `encrypted` 的 schema、参数名保持字节不变（含 `encrypted` 的工具 schema 在升级后首次请求会有一次性前缀变化）。这是 schema-shape 变换，不改变路由、认证或请求方言，也不构成按 URL/模型名推断供应商身份的例外。回归：`gemini_chat_schema` 模块 7 个用例、`chat_tool_schema_compat_reaches_the_outbound_adapter_for_gemini`。
  - **其余增量判定**：cc-switch 其它触及 proxy 的提交中，`de730a6d`（空 arguments done 不覆盖流式增量）与 `148c1005`（推理 item id 稳定性）本仓已有等价实现；其余为 cc-switch 自身的 UI / 会话面板 / 计费展示或与本仓 4×4 聊天矩阵无关的供应商特例。AxonHub 的 6 个提交仅涉及 Ollama 出站 `max_completion_tokens -> options.num_predict` 等本仓已覆盖的行为，不逐行移植。继续拒绝仅凭 URL 或模型名猜测供应商身份的启发式；F 的模型门控只决定 schema 形状适配，不改变 provider 身份判定。
  - **验证（2026-11-30）**：`cargo test --no-default-features --lib --jobs 2` 4,127 passed / 0 failed / 16 ignored；`cargo test --no-default-features --test coding --jobs 2` 262 passed / 0 failed；`node --import ./scripts/register-node-ts-extension-loader.mjs --test web/test/features/coding/gateway/utils/gatewayFormatters.test.ts` 37 passed / 0 failed。新增代码经 `rustfmt --edition 2021 --config skip_children=true --check` 无差异；仓库既有文件级格式噪音未整文件重排。

- **2026-12-01 AxonHub 定点吸收（Anthropic client 三条）**：参考本地 AxonHub snapshot `54987c8c`（分支 `feat/force-array-stop`），只读审阅，未 checkout、未改动。吸收三项：
  - **A. Anthropic client 的 `message_start` 请求级 input 估算（参考 AxonHub `847e5919`，其 #2749）**：新增 `transformer/llm/estimate.rs::estimate_prompt_tokens` 与 `ConversionContext.estimated_prompt_tokens`，只在 Anthropic client → 非 Anthropic 上游的结构转换中，对转换后的 IR 请求计算启发式 prompt 数；`StreamKernel` 写 Anthropic 目标的 `message_start.usage.input_tokens` 用它替代固定的 `1`，最终 `message_delta` 仍是上游真实计数。估算只对客户端可见，`SseUsageCollector` 与隐私脱敏都会剥掉该帧 usage（保留 message id 供 envelope 对账）。**不吸收** AxonHub 同提交的跨请求校准缓存（按会话前缀匹配已结算 usage）：那需要 server 级缓存/数据库采样，超出本机代理的单请求作用域；本仓用无状态启发式覆盖同一用户体验缺口。回归：`estimate.rs` 5 个单测、`anthropic_request_estimate_fills_message_start_of_converted_stream`、`sse_usage_collector_ignores_converted_stream_prompt_estimate`、`privacy::tests::gateway_generated_residual_sse_buffer_ignores_estimate_and_keeps_real_usage`，以及隐私矩阵全协议/全 CLI 往返。
  - **B. 终态判定看 usage 内容而不是 chunk 形状（参考 AxonHub `0fa12b22`，其 #2696）**：`trusted_chat_stream_usage` 要求 usage 至少一个正计数，全零对象、空对象或全 `null`（ModelScope 等每帧垫的占位）不再被当作最终用量；含 `choices:[]` 的这类 usage-only chunk 不触发终态，也不会消耗暂存的 finish reason。回归：`chat_zero_usage_only_chunk_does_not_end_anthropic_stream`、`chat_empty_usage_only_chunk_does_not_end_anthropic_stream`、`chat_zero_usage_only_then_eof_preserves_finish_reason_across_targets`。
  - **C. stop 的数组形状（参考 AxonHub `feat/force-array-stop` 的 `9efcad5f`/`54987c8c`）**：AxonHub 处理的是 Anthropic→Chat 方向把单元素数组压成字符串；本仓对应的反向缺口是 Chat/Responses 的字符串 `stop` 直接写成标量 `stop_sequences`。新增 `shared::stop_to_anthropic_value`，Anthropic outbound 始终输出数组（单值包装为单元素）。回归：`chat_string_stop_becomes_anthropic_stop_sequences_array`。
  - **其余判定**：AxonHub 的 `internal/server/` 账号、配额、渠道 transform 选项与前端不在本机 CLI 网关范围；其“按 usage 内容终结”的等价语义本仓已按 B 收口，不引入 provider 开关。
  - **验证（2026-12-01）**：`cargo test --no-default-features --lib --jobs 2` 4,139 passed / 0 failed / 16 ignored；`cargo test --no-default-features --test coding --jobs 2` 审查修复前 262 passed / 0 failed，修复后的重跑因本机运行中的 `target\debug\ai-toolbox.exe` 锁定二进制而无法重新链接（`os error 5`）。新增/改动代码经 `rustfmt --edition 2021 --check` 无差异；仓库既有文件级格式噪音未整文件重排。

- **2026-12-02 联合代码审查与双参考项目同步**：审阅本仓近期协议兼容提交 `4338aabd..c588ae9b`（含 `c588ae9b` 的 Gemini 转换修复与 Chat 目标终止 choice 携带 usage/service_tier + 连续 `tool_calls[].index`），并推进两个参考项目 baseline：cc-switch `a5dd0c04..64c9fb44a`（`origin/main`）、AxonHub `9264b39b..4015e770`（`origin/unstable`）；两个参考仓库工作树保持只读未改动。分三批完成 11 项缺陷修复与参考吸收：
  - **Batch A（Anthropic 出站与中途 system 延后）**：
    - `anthropic/outbound.rs`：开启 thinking（`Budget`/`Adaptive`）时剥离 `temperature`/`top_p`（`Disabled`/`EffortOnly` 保留）；合并相邻同 role 消息（`user` `tool_result` 在前、`assistant` `thinking`/`redacted_thinking` 在前）并裁剪末尾 assistant 文本块尾随空白。
    - `shared/thinking_config.rs` + `anthropic/outbound.rs`：新增 `is_claude_model_id`，将无签名 reasoning 剥离与无签名工具历史关闭 thinking 的门控限定为 Claude 模型，避免非 Claude `/anthropic` 兼容端点（DeepSeek/GLM/Kimi/MiMo）在工具续轮丢失 thinking；同时防止 `EffortOnly` 被改写为 `Disabled`。
    - `shared/system_messages.rs` + `openai/responses/request.rs`：`InstructionPlacement::PreserveOrder` 下的中途 `system`→`user` 降级在 OpenAI Chat 与 OpenAI Responses 目标上均延后至当前工具批次（`assistant(tool_calls)` → `tool`...）结束后再插入，与 Gemini 目标及 cc-switch `0afb1f26d` 对齐。
  - **Batch B（截断工具 / 流式健康口径 / 跨协议 gzip 解压）**：
    - `transformer/stream.rs::responses_tool_arguments_complete`：拆分 Codex 包装态 custom 工具（`is_custom_tool_chat_name`，要求 JSON object 含字符串 `input`，`{}` 判不完整）与直接态 `responses_custom_tool`（原始自由文本，仅要求 `!arguments.trim().is_empty()`）。
    - `runtime/http_io.rs` + `runtime.rs::amend_health_after_stream`：`DebugHttpResponse` 新增 `stream_terminal_delivered`，仅对未送达终态的 `Incomplete` 截断扣 `EmptyResponse` 健康分；合法送达的 `response.incomplete` 保持 health-neutral（对齐 F-1 与 `websocket.rs`）。
    - `runtime/content_encoding.rs` + `runtime/upstream.rs`：`decode_gzip_body_stream_with_prefix` 扩展到非隐私跨协议与 Ollama NDJSON 流（前缀 `"upstream_stream_decode_failed"`），并将 `snapshot_response_stream` 移至解压后使 `upstream_response_body` 保留可读明文；不支持的编码（`zstd`/`br`/`deflate`）仍首块前 502 fail-closed；非隐私同协议直通维持原字节透传。回归见 `tests/coding/proxy_gateway/compressed_sse_http.rs`。
  - **Batch C（Codex 指纹头 / bootstrap / Ollama / Gemini 细节）**：
    - `runtime/upstream.rs`：新增 `is_codex_client_fingerprint_header`，Codex → Anthropic 时剥离客户端指纹/会话头（`session_id`/`session-id`/`thread-id`/`conversation_id`/`x-client-request-id`/`originator`/`openai-beta` 及 `x-codex-*`/`x-stainless-*` 前缀，cc-switch `6e53984ca`），Codex → 第三方 OpenAI Responses/Chat 仍保留会话头。
    - `transformer/openai/responses/shared.rs`：扩展无 `call_id` bootstrap `function_call_output` 识别覆盖无 namespace 的 `create_thread`/`send_message_to_thread`/`automation_update`/`goal_objective`/`codex_apps_*`（输出 `namespace: <none>`，AxonHub `88cd5ff5`），保持非空 `call_id` 与普通孤儿名严格校验。
    - `runtime/upstream.rs`：Ollama `response_format: {type:"json_schema"}` 缺失 `schema` 或 `schema: null` 时回退 `"json"`（AxonHub `b182e60e`）。
    - `transformer/gemini/convert.rs` + `shared/tool_schema.rs`：修正 `c588ae9b` 三处细节——先清理 `$schema`/`$id` 与非法 `required` 再判定 `parameters`/`parametersJsonSchema`，且根级 `anyOf`/`oneOf`/`$ref` 保留在 `parametersJsonSchema` 不强补 `type:"object"`+`properties:{}`；`ToolChoice::AllowedTools` 在 Gemini `mode == "ANY"` 时输出 `allowedFunctionNames`（AxonHub `81029467`）；远程图片 URL MIME 仅剥离 `scheme://authority` 后从末段路径提取。
  - **明确不吸收 / 延后**：cc-switch 区间内其余 Agy/UI/配置同步提交与网关转换无关；AxonHub `4015e770` 的 Jina/Voyage rerank 属非聊天协议、不在 4×4 聊天矩阵内；Z.ai GLM-5.3 跨层推理重构仍延后；Kimi/Moonshot reasoning 注入撤出已于 2026-12-23 定向吸收（见下方条目）；Chat 全丢弃工具调用 fail-closed 已由 2026-12-17 FIX-18 覆盖（`upstream_tool_call_dropped`）；`tool_search_call` 流式 arguments delta/done 仍维持延后，不混入本轮。
  - **验证（2026-12-02）**：基于 `origin/main`（`4e4f1dbd`）干净隔离 worktree 全量验证通过：`cargo check --manifest-path tauri/Cargo.toml --no-default-features --lib --tests --jobs 2`（exit 0）；`cargo test --manifest-path tauri/Cargo.toml --no-default-features --lib --jobs 2` **4,270 passed / 0 failed / 16 ignored**（exit 0，含 `transformer::` 464 passed、`runtime::upstream` 367 passed、`runtime::http_io` 29 passed）；`cargo test --manifest-path tauri/Cargo.toml --no-default-features --test coding --jobs 2` **266 passed / 0 failed**（exit 0，含 `compressed_sse_http` 8 passed 并直接断言 `upstream_response_body` 明文快照，以及更新后的 `parallel_tools_matrix::responses_commentary_before_between_and_after_calls_keeps_one_assistant_turn` 同时覆盖非 Claude 保留与 Claude 剥离无签名 thinking）；`git diff --check` 全部改动文件通过（exit 0）。

- **2026-12-15 定点吸收 cc-switch P0 兼容修复 + OpenCode Go 会话 ID 加固（不推进 baseline）**：参考快照为 cc-switch `4da6f08a5`（只读核对，未 checkout、未改动参考仓库），定向吸收 `dfc189fd8`（`<command_sessions>` 独立快照保位，Refs #10394）、`bba407d69`（#10421，加密 reasoning 拒收词表）、`34b2d9603`（Refs #10459，官方点名 `item cmp_...` 同步替换 compaction）、`a0df1eabe`（#10460，Claude adaptive thinking）与 `3a2559217`（#10446，OpenRouter mandatory reasoning）的 `thinking:disabled` 拒收词表、`4b7dd4a68`（Refs #10327，Anthropic 纯文本 `document` 附件）、`33c4b65e6`（#10284，Anthropic SSE 延迟 `content_block_stop`）与 `24da83eca`（#8140，DeepSeek Responses 明文 `reasoning.content`）；未执行 `64c9fb44a..4da6f08a5` 的全量增量吸收，**正式 baseline 保持 §19.4 表中记录的 `64c9fb44ada69bc932381a09f0e4403af86a3f85` 不变**（2026-12-17 已推进至 `815d27005bec4d8cae47778ee4e2e44c006d73f3`，见对应日志条目）。
  - **已吸收：Codex 0.174+ `<command_sessions>` 独立快照保位**（cc-switch `dfc189fd8`，Refs #10394）。`transformer/shared/system_messages.rs` 新增 `is_command_sessions_snapshot` 与对应独立快照判定（2026-12-17 泛化为 `is_in_place_developer_notice` / `standalone_in_place_developer_notice`）；Anthropic 出站 `anthropic/outbound.rs` 的独立快照保位函数（现为 `place_anthropic_in_place_developer_notice`）与 OpenAI Chat 出站 / runtime 通用清理 `shared/system_messages.rs::normalize_chat_system_messages` 在 `MergeToHead` 模式下也不再把这类的 `developer`/`system` 快照并入顶层 `system` / 首条 system：前一条是 `tool_result` / `tool` 时追加到其末尾（避免拆开工具调用与结果），否则原位输出为 `user` 文本；若处于会话最前（无前序消息）、紧跟带 `tool_use` / `tool_calls` 的 `assistant` 或与其它指令混合，则回退并入 `system`。回归：`shared/system_messages.rs` 的 `command_sessions_snapshot_matches_only_a_whole_message`、`standalone_in_place_developer_notice_requires_a_single_text_block`（2026-12-17 更名自旧快照专用用例）、`chat_normalize_appends_command_sessions_snapshot_to_tool_result_content`、`chat_normalize_inserts_command_sessions_snapshot_as_user_after_non_tool`、`chat_normalize_keeps_unplaceable_command_sessions_in_system`；`transformer/kernel_tests.rs` 的 `responses_to_anthropic_keeps_command_sessions_snapshots_out_of_system_prompt`、`responses_to_anthropic_hoists_mixed_or_leading_command_sessions_into_system`、`responses_to_chat_keeps_command_sessions_snapshots_out_of_system_prompt`。行为边界已同步写入 §19.7 F-15 与 `docs/gateway-provider-compatibility.md` §2.2。
  - **已吸收：加密 reasoning 拒收整流器词表补充**（cc-switch `bba407d69`，其 #10421，并覆盖跨账号/跨供应商拒收文案）。`runtime/rectifier/opaque_state.rs::message_reports_unreadable_encrypted_state`（被 `detect_responses_opaque_state_error_body_inner`、`should_rectify_encrypted_reasoning_state` 与 `should_rectify_thinking_signature` 共用）新增识别：`invalid encrypted reasoning`（覆盖 Bedrock 直出 400 `validation_error` JSON、LiteLLM 包装 JSON 与纯文本错误体，不单凭笼统 `validation_error` 触发）；`mentions_encrypted_content && (created for a different | created under a different)`（覆盖 `encrypted reasoning was created for a different account or provider` 等跨账号/跨供应商/跨会话拒收文案；Azure `different ... resource` 仍优先走 `strip_item_ids: true` 分支）。回归（`runtime/upstream.rs`）：`responses_encrypted_content_rectifier_recognizes_bedrock_and_cross_account_reasoning_rejections`、`thinking_signature_rectifier_matches_bedrock_and_cross_account_encrypted_reasoning`。渠道事实同步写入 `docs/gateway-provider-compatibility.md` §3.4。
  - **已吸收：OpenAI 官方点名 `item cmp_...` 时同步替换 compaction**（cc-switch `34b2d9603`，Refs #10459）。`runtime/rectifier/opaque_state.rs::message_names_compaction` 将拒绝文案匹配扩展为 `compaction` 或 `item cmp_`，`detect_responses_opaque_state_error_body` 据此设置 `replace_compaction`；官方只点名 `item rs_...` 时仍保持 `replace_compaction = false`，避免无差别改写推理项。回归（`runtime/upstream.rs`）：`responses_encrypted_content_rectifier_replaces_compaction_when_official_names_cmp_item`。渠道事实同步写入 `docs/gateway-provider-compatibility.md` §3.4。
  - **已吸收：`thinking:disabled` 拒收整流器词表扩展**（cc-switch `a0df1eabe` #10460 + `3a2559217` #10446）。`runtime/thinking_budget.rs::should_rectify_thinking_disabled` 新增识别 `requires adaptive thinking` + `omit thinking or use`（Claude 5.x 等仅支持 adaptive thinking 的模型），以及同时包含 `(thinking | reasoning)`、`disabled` 与 `(not allowed | requires adaptive thinking | mandatory | cannot be disabled | can not be disabled)` 的文案（覆盖 OpenRouter `Reasoning is mandatory ... cannot be disabled` 与 MiniMax 等）。AI Toolbox 的 `should_attempt_thinking_budget_rectifier` 已覆盖所有 `target_protocol == AnthropicMessages`（含 OpenRouter 与 Claude Desktop）；无关的 thinking/reasoning 拒收不触发。回归（`runtime/thinking_budget.rs`）：`detects_openrouter_mandatory_reasoning_rejection`、`detects_claude_adaptive_thinking_required_rejections`、`skips_unrelated_thinking_and_reasoning_rejections`。渠道事实同步写入 `docs/gateway-provider-compatibility.md` §3.4。
  - **已吸收：Anthropic 纯文本 `document` 附件跨协议透传**（cc-switch `4b7dd4a68`，Refs #10327）。`transformer/anthropic/inbound.rs::anthropic_text_document_as_text` 在 `append_anthropic_message_to_llm` 与 `anthropic_content_part_to_llm` 两处生效（覆盖正文与 `tool_result`）：`source.type == "text"` 且带字符串 `source.data` 的 `document` 渲染为 `<document title="...">...</document>`（或无标题 `<document>...</document>`）文本 part，保留 `cache_control`，转 OpenAI Chat / OpenAI Responses / Gemini Native 自动透传；base64/URL document 保持原逻辑。`transformer/shared/lossy.rs` 同步豁免此类纯文本 `document`，不再误报有损。回归：`transformer/kernel_tests.rs` 的 `anthropic_plain_text_document_converts_to_chat_responses_and_gemini`、`transformer/shared/lossy.rs` 的 `allows_anthropic_plain_text_document_blocks_outside_anthropic`。行为边界同步写入 `transformer/AGENTS.md` §03。
  - **已吸收：跨协议转 Anthropic SSE 延迟 `content_block_stop` 对齐下一帧 / `message_delta`**（cc-switch `33c4b65e6`，#10284）。`transformer/kernel.rs::convert_sse_stream_with_context`（`push_stream_output` / `drain_held_stream_output`）在 `route.target == AnthropicMessages` 时暂存 `event: content_block_stop` 帧，直到下一非 stop 帧到达再按原顺序一起写出；流错误或 EOF 时排空残留 stop，确保最后一个 block 的 stop 紧邻携带真实 usage 的 `message_delta` 送达 Claude Code，避免转录落盘为 0 usage。回归（`transformer/kernel_tests.rs`）：`anthropic_sse_holds_last_block_stop_until_usage_message_delta`。行为边界同步写入本文 §10 与 `transformer/AGENTS.md` §07。
  - **已吸收：DeepSeek Responses API 明文 `reasoning.content` 入站提取保真**（cc-switch `24da83eca`，#8140）。`transformer/openai/responses/shared.rs::responses_reasoning_text` 在 `summary` 为空时回退读取 `content[]` 中的 `reasoning_text` / `summary_text` / `text`；`transformer/stream.rs::parse_responses` 同时将 `response.reasoning_text.delta` 映射为 `UnifiedStreamEvent::ReasoningDelta`。仍严格保持 provider-local 签名隔离边界，不向 Anthropic/Gemini 泄漏 OpenAI 签名标记。回归（`transformer/kernel_tests.rs`）：`deepseek_responses_plaintext_reasoning_content_converts_to_anthropic_and_replays`。行为边界同步写入 `transformer/AGENTS.md` §02。
  - **已吸收：OpenCode Go 会话 ID 派生加固**（本地加固，无对应参考 commit）。`runtime/upstream.rs::opencode_go_session_id` 请求头优先级扩展为 `x-opencode-session`、`x-claude-code-session-id`、`session_id`、`session-id`、`x-session-id`、`x-openai-conversation-id`、`conversation_id`、`conversation-id`，再查原始 `request.body`（优先）与 `upstream_body` 的 `gateway_session_id_hint` 及 `prompt_cache_key` / `metadata.user_id`；无头/无元数据时内容哈希兜底改为优先仅哈希去除 `cache_control` 后的首条 `user` 消息（不混入易变 `system`/`instructions`），仅在无 `user` 消息时回退 `system`/`instructions`。回归（`runtime/upstream.rs`）：`opencode_go_session_id_prefers_stable_headers_and_request_body_metadata`、`opencode_go_session_id_hash_fallback_ignores_volatile_system_with_first_user`。渠道说明同步写入 `docs/gateway-provider-compatibility.md` §7。
  - **验证（2026-12-15）**：独立审查与全量验证通过：`git diff --check`（exit 0）；`cargo check --manifest-path tauri/Cargo.toml --no-default-features --lib --tests --jobs 2`（exit 0）；`cargo test --manifest-path tauri/Cargo.toml --no-default-features --lib --jobs 2` **5,483 passed / 0 failed / 18 ignored**（exit 0，本次新增 20 项回归测试全部通过）；`cargo test --manifest-path tauri/Cargo.toml --no-default-features --test coding --jobs 2` **287 passed / 0 failed**（exit 0）。

- **2026-12-17 cc-switch 全量 6 域横切比对与 `64c9fb44a..815d27005` 同步**：将 cc-switch baseline 从 `64c9fb44ada69bc932381a09f0e4403af86a3f85` 推进到 `815d27005bec4d8cae47778ee4e2e44c006d73f3`（`origin/main`；全程只读 `git -C ../cc-switch show/grep/log`，未触碰参考仓库工作树）。本轮按 6 个域对 428 条规则做全量只读比对，并逐条核销区间内 54 个 proxy 增量提交，确认并落地 42 个 FIX 追踪项；逐项落地文件、回归测试与延后/不吸收裁定见下述条目。AxonHub baseline 保持 `4015e770c33830a70bad387c6cfceed382192335` 不变。
  - **吸收的核心内容**：① 传输/安全/整流器——非 2xx 错误体 10s 读取上限且保留原状态码、POST 已写字节不透明重放、Base URL 完整 endpoint 后缀剥离与 Gemini URL 规范化、Browser guard IPv4-mapped 回环归一、self-loop 接口 IP/别名 DNS/端口匹配、Claude→Responses `temperature`/`top_p` 单次去参重试、Claude auto-mode classifier 连续 3 轮本地 400 拦截、OpenRouter 404 图像窄分支、非流 JSON+SSE 头 JSON-first 解析；② 协议转换——SSE 裸 `\r` 分帧、内联 `<think>` 增量/不配对/缩进保真、ClinePass 信封与 usage、非流 Chat→Anthropic 缺/空 `finish_reason` 推导 `tool_use` 与 refusal、description `null` 省略、合成 Responses SSE `sequence_number` 与错误码、`phase`、reasoning-only / 全丢弃工具 / EOF 截断终态、Responses `.done` 缺失后缀补发、畸形 Chat 工具历史降级、schema 全关键字/`required:[]`/`format:"uri"`、孤儿非空 tool output 降级、非流 Responses item id/status/tool reasoning_content；③ 供应商方言——Copilot warmup 精确单 token 探针、`mai-*`/`grok-*` → Responses 且 `grok-*` 复用 xAI compat、Copilot Responses 稳定 item id / `merge_tool_results` / `X-Initiator` 反向扫描、Grok Build native Responses 必填字段与单调 `sequence_number`、CodexOfficial 删采样参数并补 `instructions`/`tools`、Moonshot Chat `$ref` siblings → `allOf`、xAI 未知模型回落、OpenCode-Muse namespace 展平/恢复、ModelScope/OpenCode-Zen/Mistral 推理配置矩阵与 Mistral `ReasoningFieldPolicy::None`、effort 钳制与已知非推理模型省略、GPT-6.2/6.3 Astra `instructions` 提升与稳定前缀 `prompt_cache_key`、Codex hosted `web_search` 显式 provider/模型前缀门控剥离、foreign compaction 回放；④ Gemini 与 Shadow——Gemini-behind-Chat 保留 `extra_content.google.thought_signature` 与 Gemini 3+ skip 兜底、`thinkingConfig` 数值主版本能力矩阵、Anthropic base64/URL `document` → Gemini `inlineData`/`fileData`、Gemini 工具参数整流（流式+非流式）、forced SSE 累计文本差分、Shadow 原始入站 session key 提取（排除 `chatgpt-account-id`）、独立 `(session, tool_call_id)` 签名缓存、按 id 集合回放与流式单 turn 记录，并修复 §13.2 文档漂移。
  - **实现源位置**：`runtime/upstream.rs`、`runtime/header_preserving_client.rs`、`runtime/routes.rs`、`runtime.rs`、`self_loop.rs`、`runtime/compat/{anthropic_response_model,classifier_guard,copilot_responses,codex_responses,grok_responses,gemini_chat_schema,xai_responses}.rs`、`runtime/rectifier/optional_sampling_param.rs`、`runtime/side_stores/{mod,codex_history,gemini_shadow}.rs`、`transformer/{stream,sse,kernel}.rs`、`transformer/openai/{chat,codex_tools,responses/*}.rs`、`transformer/anthropic/inbound.rs`、`transformer/gemini/convert.rs`、`transformer/shared/{messages,tool_schema,lossy,tool_media}.rs`、`transformer/llm/tools.rs`、`usage_parser.rs`；provider/channel 事实同步写入 `docs/gateway-provider-compatibility.md`，回归测试见下一条。
  - **代表性回归测试**：`timeout_helpers_recognize_body_read_timeouts_without_reclassifying_connection_errors`、`header_preserving_fallback_never_replays_written_unsafe_methods`、`resolve_gemini_native_url_builds_and_normalizes_endpoints`、`browser_guard_treats_ipv4_mapped_loopback_as_loopback_and_keeps_wildcard_public_hosts`、`async_guard_checks_dns_aliases_only_for_matching_ports`、`bare_cr_line_endings_and_double_cr_delimiters_frame_events`、`inline_think_splitter_streams_safe_reasoning_and_holds_partial_close`、`chat_stream_to_responses_stamps_monotonic_sequence_numbers_and_resets_per_stream`、`chat_stream_to_responses_eof_without_finish_reason_marks_incomplete_or_failed_and_preserves_usage`、`responses_missing_text_suffix_is_recovered_from_done_and_terminal_events`、`copilot_responses_model_rules_include_mai_grok_and_provider_prefixes`、`copilot_merge_tool_results_absorbs_text_and_merges_consecutive_tool_turns`、`gpt_62_responses_lifts_instructions_and_injects_stable_prompt_cache_key`、`gemini_thinking_config_capability_matrix_and_newer_versions`、`anthropic_base64_and_url_documents_convert_to_gemini_media_parts`、`gemini_tool_call_args_are_rectified_in_stream_response`、`outbound_adapter_preserves_gemini_thought_signatures_and_fills_missing_fallback`、`signature_cache_survives_turn_eviction_and_stays_session_scoped`、`claude_responses_optional_sampling_param_retry_removes_only_rejected_field`、`claude_classifier_loop_is_rejected_locally_without_upstream_request`、`grok_native_responses_fills_missing_fields_and_sequence_numbers`、`gemini_sse_aggregate_cumulative_text_appends_only_new_suffix`。
  - **明确不吸收 / 延后与红线**：D5-47 仅吸收 IPv4-mapped 回环归一子集，保留 `0.0.0.0` 通配监听下不对同机 peer 强校验 Host 的无头服务端分端口反代部署模式；D2-39 保留 Codex custom-only `responses_custom_tool` 扩展以维持 AxonHub golden fixture 与既有 wire 契约；D2-24 保留 Anthropic `validate_anthropic_tool_pairs` fail-closed 契约，不静默丢弃不完整工具轮；`upstreamStreamMode`（D5-24）、`thinking_optimizer`（D1-64）、非图像工具媒体 IR（D5-41/D2-67）、Codex Fast 自动 2x 与 8 模型白名单（D6-12）、`loopback_probe`（D5-51）明确延后；Agy 适配器、Codex 配额保护、Copilot `/auto` 与 live models、跨协议 reasoning bridge 信封，以及按 URL/host/模型名猜测供应商方言均属 §18 红线或产品边界外，不吸收。另：FIX-32 的 OpenCode-Zen 按模型 `reasoningLevels` 裁剪当前未落地（仅 `effort_value_mode="zen"` 直通映射）；FIX-35 的 `ProviderGatewayMeta` 显式开关字段留后续按需配置（显式 provider/模型前缀剥离门控已全部落地）。
  - **历史“待处理”记录核对**：`9db9c56f` 工具全丢弃终态由 FIX-18 覆盖；xAI native Responses sanitize 系列主体已在 2026-11-26 吸收，未知模型回落由 FIX-30 补齐；Grok Build 声明已过时（Grok CLI 路由存在，Grok Build 响应必填字段/序号由 FIX-16/FIX-27 覆盖，但 `x-grok-conv-id`/`x-grok-session-id` 仍未作为会话线索）；Kimi/Moonshot reasoning 注入撤出已于 2026-12-23 定向吸收（见下方条目）。
  - **验证与状态**：Wave 3 已同步 `docs/gateway-provider-compatibility.md`、`tauri/src/coding/proxy_gateway/AGENTS.md`、`tauri/src/coding/proxy_gateway/transformer/AGENTS.md` 与本文 §13.2，并清理 `transformer/shared/messages.rs` 唯一 dead_code 告警（`has_pending_content`）。已通过 Wave 4 独立 Review，并修复 2 项 P1 与 4 项 P2：HeaderPreserving 调用方 body timeout 上限、GPT-6.2/6.3 非数组 `input` 保留、裸 `\r`/`\r\r` 下游 SSE 解析器与 wrapper 贯通、非流 SSE 聚合有界前缀嗅探、Anthropic `tool_result` 嵌套文档 lossy 检测与非 Gemini 安全脱敏、仓库卫生。全量验证通过：`git diff --check`（exit 0）、`cargo check --lib`（exit 0，0 warnings）、`cargo test --lib coding::proxy_gateway`（2,542 passed / 0 failed / 11 ignored）、`cargo test --test coding`（296 passed / 0 failed）、`pnpm test`（exit 0）。

- **2026-12-17 二轮深审 17 项修复与 cc-switch 增量 `815d27005..7761fd228` 同步**：基于 `f430efbf` 的四域交叉审计完成 17 项修复，并将 cc-switch baseline 从 `815d27005bec4d8cae47778ee4e2e44c006d73f3` 推进到 `7761fd22872bc486e79be0797c105a86b53b4e34`（`origin/main`，区间 11 个提交；全程只读 `git -C ../cc-switch log/show`，未触碰参考仓库工作树）。AxonHub baseline 保持 `4015e770c33830a70bad387c6cfceed382192335` 不变。
  - **Runtime 域修复**：
    - `runtime/header_preserving_client.rs`：HeaderPreserving 外层总超时按请求体是否已写出分阶段，`send_raw_request` 在写出 raw request 前以 `AtomicBool` 置位 `body_written`，超时据此返回 `PostWrite` 或 `PreWrite`，杜绝 POST 写后等响应头超时被当成可重放（回归 `timeout_after_request_body_write_is_post_write`）。
    - `runtime/upstream.rs`：非流 2xx 协议失败信封在 CLI 转发（`forward_to_upstream`）、Model Router（`forward_model_router_targets`）与插件入口（`send_resolved_endpoint_request` / `/plugin/*`）统一经 `protocol_error_failure_response` 规范为 HTTP 502，保留上游 `error.type`/`error.message` 与 `upstream_status_code`，按 `UpstreamBadRequest` retry/failover 但豁免健康扣分与 Model Router `record_failure`（回归 `codex_to_anthropic_non_stream_2xx_failure_envelope_becomes_502_without_health_penalty`、`claude_to_responses_non_stream_2xx_failure_envelope_becomes_502_without_health_penalty`、`direct_plugin_non_stream_2xx_failure_envelope_becomes_502`、`model_router_non_stream_2xx_failure_envelope_returns_502_without_health_penalty`、`model_router_non_stream_2xx_failure_envelope_fails_over_without_router_failure_penalty`，以及 `tests/coding/proxy_gateway/rectifier_http.rs` 的 `codex_to_anthropic_non_stream_2xx_failure_envelope_returns_502`、`claude_to_responses_non_stream_2xx_failure_envelope_returns_502`）。
    - `runtime/upstream.rs` + `runtime/routes.rs`：Gemini Native URL 仅在存在跨协议 conversion route 或路径为 `:generateContent`/`:streamGenerateContent` 时经 `resolve_gemini_native_url` 归一；`:countTokens`/`:embedContent`/`:batchEmbedContents` 与 `GET /models` 原样保留 action/path（`is_gemini_generate_action_path`，回归 `gemini_native_non_generate_endpoints_keep_original_action_and_path`）。
    - `runtime/side_stores/gemini_shadow.rs`：`GeminiShadowStore` 新增 `is_placeholder_thought_signature`，把 `skip_thought_signature_validator`（及 `DEFAULT_GEMINI_THOUGHT_SIGNATURE`）占位签名视为缺失：录制/缓存跳过占位，补签允许真实签名替换占位但绝不覆盖已有真实签名（回归 `backfill_replaces_placeholder_thought_signature_with_recorded_real_signature`、`backfill_never_overwrites_an_existing_real_signature`、`placeholder_thought_signature_is_not_cached_from_json_or_sse`）；`merge_text_part` 改为严格前缀增长 `incoming.len() > current.len()` 才追加（回归 `sse_stream_preserves_repeated_prefix_text_tokens`）。
    - `runtime/upstream.rs` + `runtime/first_output.rs`：`rewrite_sse_block_with_outbound_stream` 与 `FirstOutputProbe` 统一复用共享 SSE 分帧（`SSE_BLOCK_DELIMITERS_LONGEST_FIRST` 的 8 种 delimiter 与裸 `\r` 处理），并保持原 delimiter/framing（回归 `rewrite_sse_block_handles_bare_cr_and_mixed_delimiters_with_outbound_stream`、`bare_cr_and_mixed_delimiters_detect_first_output`、`bare_cr_stream_keeps_dangling_cr_pending_until_next_chunk`）。
    - `runtime/upstream.rs`：Codex remote compaction passthrough 的 400/422 非 SSE 错误体读取复用 10s 上限（`max(1).min(10)`），超时跳过解压降级为空 body 并保留原 status/headers 继续 relay 或摘要重试（回归 `rectifier_http.rs::codex_compaction_passthrough_stalled_400_and_422_error_bodies_degrade_to_summary_retry`）。
    - `runtime/upstream.rs` + `runtime/compat/classifier_guard.rs`：`maybe_reject_classifier_retry_loop` 接入 `/plugin/<channel>/v1/messages` 与 Magpie 根路由 `POST /v1/messages`（`forward_plugin_inference` 顶部，早于 middleware/privacy/provider 选择），命中本地 400 `classifier_loop_detected` 且不转发上游（回归 `plugin_anthropic_and_magpie_classifier_loops_are_rejected_locally_without_upstream_request`）。
    - `runtime/upstream.rs`：Chat 推理映射支持 Codex `ultra` 档——passthrough 透传，DeepSeek 映射 `max`，OpenRouter 映射 `xhigh`，模型级裁剪按 `max` 同档处理（回归 `codex_chat_reasoning_effort_maps_ultra_tier`）。
    - `runtime/routes.rs`：`BASE_URL_FULL_ENDPOINT_SUFFIXES` 补充 `/v1/messages/count_tokens`、`/messages/count_tokens`、`/v1/responses/compact`、`/responses/compact` 后缀，避免用户粘贴完整 endpoint 作 Base URL 时重复拼路径。
    - `runtime/upstream.rs`：Grok Build Responses 必需字段补齐扩展到非流转换响应，Grok Responses → Chat 等跨协议非流 JSON 转换结果与 SSE 包装均补 `output_text.annotations: []` 及缺失的 `arguments: ""`，已有值不覆盖（回归 `grok_responses_to_chat_non_stream_conversion_fills_output_text_annotations`）。
  - **Transformer 域修复**：
    - `transformer/shared/thinking_config.rs::normalize_reasoning_effort`：识别 Codex `ultra` 档并按大小写不敏感钳制为 `max`（回归 `ultra_reasoning_effort_maps_like_max_across_model_generations`、`responses_ultra_reasoning_effort_keeps_anthropic_thinking_across_generations`）。
    - `transformer/gemini/convert.rs::reasoning_effort_from_gemini_thinking_config`：`includeThoughts: false` 只控制思考摘要可见性，不再映射 `none`；`thinkingBudget == 0` 才映射 `none`，负值（如 `-1` 动态思考）返回 `None` 保留下游默认，正值走标准阈值（回归 `gemini_thinking_config_ignores_include_thoughts_false_and_negative_budgets`）。
    - `transformer/openai/chat.rs` + `transformer/stream.rs`：Chat target 流式与非流式保留工具调用 `extra_content`（首个 `tool_calls` chunk / 非流 `llm_message_to_chat` 输出），并将 Gemini 真实 `thoughtSignature`（排除 `skip_thought_signature_validator` 占位）合成为 `extra_content.google.thought_signature` 映射（回归 `responses_stream_extra_content_is_preserved_in_chat_tool_calls`、`gemini_stream_and_json_thought_signatures_map_to_chat_extra_content`）。
    - `transformer/stream.rs`：Responses 流式 `response.failed` 保留上游真实 `error.type`（`StreamError.error_type`，无则回退 `server_error`），Responses target 在 `response.failed.response.error.type` 原样输出，网关自合成错误仍回退 `server_error`（回归 `stream_errors_preserve_upstream_type_on_responses_target`）。
    - `transformer/shared/lossy.rs`：Responses 入站消息 `content[]` 或 `function_call_output.output[]` 中的 `input_audio` 在非 Responses target 下标记为有损（identity 不报，回归 `detects_responses_input_audio_for_non_responses_targets`）。
    - `transformer/gemini/convert.rs::extract_gemini_tool_schema_hints` + `transformer/kernel.rs`：Gemini 工具参数整流的 Schema hints 抽取从仅 Anthropic 入站扩展到 OpenAI Chat（`tools[].function.name/parameters`）与 OpenAI Responses（`tools[].name/parameters`，兼容顶层与嵌套 `function`），流式与非流响应共用（回归 `gemini_tool_call_args_are_rectified_for_chat_and_responses_sources`、`gemini_tool_call_args_are_rectified_in_stream_for_chat_and_responses_sources`）。
  - **cc-switch 增量 `815d27005..7761fd228`（11 个提交，全程只读 `git -C ../cc-switch log/show`，未触碰参考仓库工作树）**：
    - **已吸收（1 项）**：`b29d60af5`（`fix(proxy): keep Codex time reminders out of the system prompt (#10650)`）。Codex persistent mode 在每次请求前追加仅含 `<current_time_reminder>` 块的 `developer` 消息；此前合并进 system prompt 会逐轮改写已发送前缀并打断上游前缀缓存。本仓吸收并同步扩展到自有 `Responses→GeminiNative` 路由：`transformer/shared/system_messages.rs` 抽出 `is_whole_xml_tag_block` / `is_current_time_reminder` / `is_in_place_developer_notice` / `standalone_in_place_developer_notice`，在 `normalize_chat_system_messages`、`anthropic/outbound.rs` 与 `gemini/convert.rs` 中将独立的 `<command_sessions>` 与 `<current_time_reminder>` 保持原位（前一条工具结果末尾追加或原位 user 文本 / Gemini 新 user turn），不污染 system prompt / `systemInstruction` 前缀缓存；混合指令、会话最前或夹在工具调用与结果之间仍回退 system/`systemInstruction`。行为边界同步写入 §19.7 F-15 与 `docs/gateway-provider-compatibility.md` §2.2。
    - **不适用（10 项）**：`cef2d73a7`（cc-switch 前端 `models.dev`/`modelinfo.dev` 双目录同步，AI Toolbox 为独立 SQLite + `model_pricing_v2.json` 单源定价体系）；`a40a62c92` / `4af4b48d9`（OpenKodo 订阅额度与桌面端预设）；`90266a60a` / `901a45bc8` / `5f62d5ee4`（桌面端 Apps 管理）；`7761fd228` / `0cefa5d9d` / `ea7bd2f57` / `bd448f2ff`（UI/赞助清理）。
  - **代表性回归测试**（均已核对当前源码存在）：`b29d60af5` 对应 6 项——`current_time_reminder_matches_only_a_whole_message`、`chat_normalize_time_reminders_never_rewrite_the_sent_prefix`（`transformer/shared/system_messages.rs`），`responses_to_anthropic_keeps_current_time_reminders_out_of_system_prompt`、`responses_to_anthropic_hoists_mixed_or_leading_current_time_reminder_into_system`、`responses_to_chat_keeps_current_time_reminders_out_of_system_prompt`、`responses_to_gemini_keeps_in_place_developer_notices_out_of_system_instruction`（`transformer/kernel_tests.rs`）；本轮其余关键测试见各修复项括号内列出，覆盖 runtime 与 transformer 两域。
  - **状态**：已通过独立 Review，并修复 2 项 P2 与 1 项 P3：Gemini 目标在工具结果后连续多条独立 developer notice 时重置 `awaiting_tool_responses`（避免第二条 notice 被提升进 `systemInstruction`）、Responses SSE 终态 `response.completed` 携带的晚到 `extra_content` 在 Chat 目标 `Finish` 前转发（工具 state 仍在或已关闭两种路径均不丢失且不重复）、Gemini 3 `thinkingLevel` 将 `ultra` 与 `max` 同档（小 `max_tokens` 下不再降档为 `low`）。全量验证通过：`git diff --check`（exit 0）、`cargo check --lib`（exit 0，0 warnings）、`cargo test --lib coding::proxy_gateway`（2,578 passed / 0 failed / 11 ignored）、`cargo test --test coding`（300 passed / 0 failed，独立临时 `CARGO_TARGET_DIR` 并已清理）、`pnpm test`（exit 0）。

- **2026-12-23 cc-switch 定向吸收（不推进 baseline）**：参考快照为 cc-switch `origin/main` = `c8388dd25440bf7855adcb98ddf10f95fba2d446`（只读核对，未 checkout、未改动参考仓库工作树）。本次只对列出的代理修复做针对性定向吸收，**未对正式 baseline `7761fd22872bc486e79be0797c105a86b53b4e34..c8388dd25` 做全量审阅**；§19.4 表中 cc-switch baseline 保持 `7761fd22872bc486e79be0797c105a86b53b4e34` 不变，AxonHub baseline 保持 `4015e770c33830a70bad387c6cfceed382192335` 不变。
  - **非 GPT 模型 `max` 透传修复与已识别厂商 Responses effort 规划**：`runtime/upstream.rs::clamp_outbound_reasoning_effort_for_bare_model` 的 `max -> xhigh` 钳制收窄为仅对 `gpt-*` 家族生效（`gpt-5.6+` 裸名及 `sol`/`terra`/`luna`/`astra` 保留 `max`，其余 `gpt-*` 降为 `xhigh`）；DeepSeek / Kimi / Qwen / Step-5 等非 GPT 模型透传 `max`，`ultra`/`persistent` 先归一为 `max` 后不再被误降为 `xhigh`。同时新增 `infer_vendor_reasoning_config` + `apply_responses_provider_reasoning_effort_compat`：在 target `OpenAiResponses` 时按显式识别的 `providerType`/`apiFormat` 规划 `reasoning.effort`（DeepSeek/OpenRouter/`low_high` 映射，thinking-only 厂商删除，`passthrough`/`zen` 保留），并删除 Anthropic 来源 `thinking: disabled` 产生的 `reasoning.effort=none/off`；自定义/未识别渠道与 `CodexOfficial` 不应用厂商规则（Anthropic 来源的 `none`/`off` 清理仍适用于非 `CodexOfficial` 渠道），`reasoning.effort="disabled"`（Codex `persistent` 线值）永不误删。xAI Chat `grok-4.5+` 与 `grok-build-*` 由 `xai_chat_model_supports_reasoning_effort` / `should_preserve_chat_reasoning_effort` 放行 `reasoning_effort`（显式 `preserveReasoningEffort=false` 仍优先）。回归：`non_gpt_models_keep_max_reasoning_effort_tier`、`responses_recognized_vendor_effort_rules_apply_only_to_known_providers`、`responses_anthropic_disabled_thinking_removes_none_and_off_effort`、`deepseek_chat_provider_keeps_max_effort_for_real_model_name`、`provider_body_compat_xai_chat_preserves_grok_45_and_grok_build_reasoning_effort`。
  - **补完 cc-switch `24da83eca`（#8140）Messages ↔ Responses 版本化 `reasoning` item 信封回传**：2026-12-15 条目只吸收了 Responses 入站明文 `reasoning.content` 提取；本轮由 `transformer/shared/signature.rs` 提供 `ai-toolbox.openai-reasoning.v1:` 前缀信封与 `openai_responses_reasoning_item` metadata key（`encode_responses_reasoning_item` / `decode_responses_reasoning_item` / `sanitize_responses_reasoning_item`，白名单 `type`/`id`/`summary`/`content`/`encrypted_content`、剥离 `status`、有非空 `encrypted_content` 时删除明文 `content`），`transformer/openai/responses/response.rs`、`transformer/stream.rs`、`transformer/anthropic/inbound.rs`、`transformer/openai/responses/shared.rs` 完成 JSON/SSE 双向回传、损坏信封 fail-safe 丢弃（不写入 `reasoning_signature`/`redacted_reasoning_content`）、对真实 Anthropic/Gemini 上游零泄漏、信封恢复 reasoning 的孤立尾部保护；`runtime/upstream.rs::apply_deepseek_responses_reasoning_summary_fallback` 对 `ProviderBodyCompat::DeepSeek` 的无信封 summary-only reasoning 项做 `summary -> content: [{"type":"reasoning_text",...}]` 兜底（已有 `content`/密文及原生直通不改写）。回归：`responses_reasoning_item_envelope_round_trips_and_strips_output_only_fields`、`responses_reasoning_item_envelope_keeps_deepseek_plaintext_content`、`responses_reasoning_item_envelope_requires_reasoning_type`、`responses_reasoning_item_envelope_stays_out_of_native_signatures`、`corrupted_responses_reasoning_envelope_is_dropped_not_replayed_as_signature`、`corrupted_responses_reasoning_envelope_is_dropped_for_non_claude_endpoints`、`valid_responses_reasoning_envelope_stays_in_metadata_but_not_as_signature`、`responses_encrypted_reasoning_roundtrips_through_anthropic_json_and_sse`、`responses_encrypted_only_reasoning_roundtrips_through_anthropic_json_and_sse`、`openai_reasoning_envelope_history_is_hidden_from_anthropic_and_gemini_upstreams`、`responses_request_drops_orphan_reasoning_from_reasoning_only_assistant_history`、`deepseek_responses_plaintext_reasoning_content_converts_to_anthropic_and_replays`、`deepseek_responses_moves_summary_reasoning_to_content_without_touching_native_content`、`third_party_native_responses_compat_preserves_deepseek_plaintext_reasoning`。
  - **cc-switch 定向吸收清单**：
    - `56ac21cf1`（#10850）：第三方原生 Responses 无可用工具时剥离默认 `tool_choice: "auto"` 与 `parallel_tool_calls`（`codex_responses::drop_auto_tool_choice_without_tools`，复用 `request_has_tools`）；回归 `drop_auto_tool_choice_without_tools_only_removes_default_choice_when_no_tools`、`third_party_native_responses_compat_drops_auto_tool_choice_without_tools`。
    - `8b57c574d`（#10747）：`request_has_tools` 覆盖顶层 `tools` 与 `input[]` 的 `additional_tools`/`tool_search_output` carrier，且空 `tools: []` 视为无工具；`is_native_compaction_response` 放宽为 `status` 缺省/`completed` 且至少一个带非空 `encrypted_content` 的 compaction 项，允许伴随 `message`/`reasoning`，不再要求 `output.len() == 1`；同一工具判定接入 compaction 摘要请求与 `compaction_tool_choice` 整流器（无可用工具时不再发或不再重试 `tool_choice`）；回归 `completed_ciphertext_compaction_item_counts_as_native`、`the_summary_request_with_empty_tools_drops_tool_choice`、`the_summary_request_with_input_tool_carriers_forces_tool_choice_none`、`the_summary_request_with_empty_input_tools_is_toolless`、`retry_drops_tool_choice_when_top_level_tools_are_declared`、`retry_drops_tool_choice_when_input_carries_tools`、`retry_is_refused_when_no_callable_tools_are_declared`。
    - `d4e8b7cf6`（#10726）：Copilot warmup 降级仅匹配单条 `content == "."` 启动探针，停止降级 Claude Code `/model` 校验探针（`"Hi"` + `cache_control: ephemeral`）；回归 `copilot_warmup_requires_exact_single_token_probe_shape`。
    - `c8262476`：Moonshot/Kimi 退出占位 thinking 与 `reasoning_content: "tool call"` 注入；Anthropic tool thinking 历史原样保留、Chat 不再回填，保留 JSON Schema 降级、固定采样剥离与 `$ref` 兄弟包装；回归 `provider_compat_moonshot_rewrites_schema_without_tool_reasoning_backfill`、`provider_body_compat_moonshot_anthropic_preserves_tool_thinking_history`。
    - `57faa2102`：StepFun `step-5` 加入 `supportsEffort` 并走 `passthrough`（low/medium/high/xhigh/max），Chat 与 Responses 已识别渠道规则一致；回归 `provider_compat_stepfun_uses_per_model_effort_tiers`、`responses_recognized_vendor_effort_rules_apply_only_to_known_providers`。
    - `da8ed8d18`：Claude Opus 5.6 / Sonnet 5.6 加入不可关闭 thinking 与允许无签名工具历史白名单，保持 adaptive thinking；回归 `claude_5_6_models_keep_adaptive_thinking_and_accept_unsigned_tool_history`。
  - **历史标注同步**：2026-09-21 条目中 `c8262476`“待确认（厂商语义）”与 2026-12-17 条目中“待厂商语义确认”已更新为 2026-12-23 已吸收，并同步 `docs/gateway-provider-compatibility.md` §5.4/§5.12 与 `tauri/src/coding/proxy_gateway/AGENTS.md`。
  - **未吸收 / 延后**：本次未对 `7761fd228..c8388dd25` 区间做全量增量审阅，以下同区间候选项本轮未吸收并留待后续正式同步逐条裁定：`aa8d9da17` 宽松 Chat usage 解析、OpenCode Zen 按模型 `reasoningLevels` 裁剪（FIX-32）、`6aa60364a` zstd 压缩支持等（其中 `6aa60364a` 已于 2026-12-28 定向吸收，见下）；未扩大 cc-switch baseline。

- **2026-12-28 cc-switch 定向吸收 Batch 1A（不推进 baseline）**：参考快照为 cc-switch `origin/main` = `4a826e11550e9b7a3341d9f7e116bad205d5f534`（只读 `git show` 核对，未 checkout、未改动参考仓库工作树）。本次只对列出的 proxy-gateway 协议/上游兼容修复做定向吸收，**未对正式 baseline `7761fd22872bc486e79be0797c105a86b53b4e34..4a826e115` 做全量审阅**；§19.4 表中 cc-switch baseline 保持 `7761fd22872bc486e79be0797c105a86b53b4e34` 不变，AxonHub baseline 保持 `4015e770c33830a70bad387c6cfceed382192335` 不变。
  - **Codex 原生 Responses 无工具时剥离默认工具控制（对应任务 Item 1，`56ac21cf1` / #10850）**：2026-12-23 条目已吸收并存在于 `runtime/compat/codex_responses.rs::drop_auto_tool_choice_without_tools` + `apply_third_party_native_responses_request_compat`；门控仍严格限定 source/target 均为 `OpenAiResponses`、无 conversion route 且 provider 非 `CodexOfficial`，仅在 `tool_choice=="auto"` 且 `request_has_tools` 判定无可用工具（顶层 `tools` 缺失/null/空且 `input[]` 无带 tools 的 carrier）时剥离 `tool_choice`/`parallel_tool_calls`。本轮复核既有回归 `drop_auto_tool_choice_without_tools_only_removes_default_choice_when_no_tools`、`third_party_native_responses_compat_drops_auto_tool_choice_without_tools` 与 `third_party_native_responses_passthrough_keeps_disabled_reasoning_effort`，未新增该项代码。
  - **Codex 会话中途 reasoning effort 同步（`faaabf99e` / `866a655f7`）**：`runtime/compat/codex_responses.rs` 新增共享 helper `codex_configuration_update_effort`（逆序读取 `input[]` 最后一条非空 `configuration_update.reasoning.effort`）与 `sync_codex_configuration_update_effort`（写入顶层 `reasoning.effort`，保留 `reasoning.summary`/`context` 等其它字段）。① 第三方原生 Responses 直通在 `strip_codex_openai_only_request_fields` 移除 `configuration_update` 项之前先同步到顶层，受 `CodexOfficial` 门控的官方路径不触发；② `runtime/upstream.rs::build_upstream_body_for_provider_with_reasoning_effort` 在 `source_protocol == OpenAiResponses && conversion_route.is_some()` 时于序列化前同步，使 Responses → Chat/Anthropic/Gemini 转换与顶层直接写最新 effort 等价，`persistent`/`disabled` 沿用既有 IR/outbound 归一化约定（Responses wire 的 `persistent` 先归一为 `disabled`）；③ 日志提取优先取最新 `configuration_update.reasoning.effort`：`runtime/observability.rs::final_upstream_reasoning_effort` 与 `runtime/live_requests.rs::reasoning_effort_from_value` 对 Responses 目标/路径先把 `disabled` 展示归一为 `persistent`，空值回退顶层。回归：`codex_configuration_update_effort_reads_last_non_empty_update`、`strip_codex_openai_only_fields_syncs_configuration_update_effort`、`sync_configuration_update_helper_preserves_other_reasoning_fields`、`third_party_native_responses_compat_syncs_mid_session_effort`、`mid_session_effort_updates_reach_every_converted_upstream`、`third_party_native_responses_pipeline_syncs_and_strips_configuration_update`、`final_effort_prefers_latest_configuration_update_effort`、`body_hints_prefer_latest_configuration_update_effort`。
  - **第三方原生 Responses 剥离网关合成 reasoning item id（`d46474021`）**：先核对本仓 transformer 合成格式——非流 `transformer/openai/responses/response.rs::llm_response_to_responses` 生成 `rs_<base_response_id>_<index>`（空 id 回退 `rs_gateway_<index>`），流 `transformer/stream.rs::responses_reasoning_item_id` 生成 `reasoning_<index>`；另兼容 cc-switch 历史前缀 `rs_resp_*`。`runtime/compat/codex_responses.rs::strip_converted_reasoning_ids` + `is_gateway_synthesized_reasoning_item_id` 在第三方原生 Responses 直通 compat 链中仅对没有非空 `encrypted_content` 且 `id` 命中上述合成形状的 `reasoning` item 移除 `id`（保留 `summary`/`content`、所有真实上游 id 如 `rs_1`/`rs_plain`/`070fee_rs`、带 `encrypted_content` 项及非 reasoning 项，幂等且返回 `changed`）；官方/带密文 reasoning 不受影响。回归：`strip_converted_reasoning_ids_drops_gateway_ids_and_preserves_native_items`。
  - **Gemini 流间隔错误、末尾无空行 SSE 事件与只发 thought 断流（`6da6f679f` / `7d5eaa6df`）**：① `usage_parser.rs::SseUsageCollector` 新增 Gemini `thought_state`（仅 thought parts 且未见正文/tool call/非空 `finishReason`/`blockReason`/`error` 时成立，占位 null/空/`FINISH_REASON_UNSPECIFIED` 不终止）、`gemini_sse_error_seen`/`gemini_sse_error_code`（取 400..=599 合法 code，后出现的有效 code 覆盖）、`dropped_oversized_event`；`observe_block`/`observe_bytes` 即使已见 terminal 仍观察 Gemini 元数据；`drain_terminal` 在 EOF 观察残余 block 而不消费 buffer（`finish` 仍合并尾部 `usageMetadata`）；终端分类器把 Gemini `FINISH_REASON_UNSPECIFIED` 视为未给出 `finishReason`。② `runtime/http_io.rs::write_streaming_body` 在流正常结束（含末尾缺空行的最后一个 SSE event）后统一 `drain_terminal` + 读取 service_tier/finish usage；对 Gemini 协议流：HTTP 200 后收到 SSE error envelope 时按错误 code 记请求状态（无有效 code 记 502）和 `HTTP 200 / SSE {code}` / `HTTP 200 / SSE error`，`error_category=upstream_stream_error` 并保留 `upstream_status_code=200`；上游自然 EOF 仅发 thought、无 terminal 时记 502 `error_category=stream_incomplete`、`HTTP 200 / SSE ended without finishReason`；请求取消/客户端断开/传输错误/超时/超限丢弃事件不误判。保留 Gemini CLI session import 去重保护：仅当 CLI 为 `Gemini` 且已收集到 billable usage 时，post-200 SSE error 与 thought-only 提前 EOF 仍保持 200/Completed（同时保留 usage）；Antigravity/其它 Gemini 客户端或已有 usage 的 Agy 仍按失败记录；两种情况都不向客户端追加/改写字节（不注入合成错误事件）。回归：`sse_usage_collector_tracks_gemini_thought_only_and_error_envelopes`、`sse_usage_collector_drains_unterminated_gemini_terminal_for_existing_callers`、`gemini_sse_error_after_http_200_is_logged_as_failed_with_error_info`、`gemini_unterminated_last_sse_event_is_read_for_usage_error_and_finish`、`gemini_thought_only_early_close_logs_502_with_unchanged_client_bytes`、`gemini_other_streams_without_finish_reason_are_not_thought_only_failures`、`gemini_thought_only_client_disconnect_is_not_marked_502`。
  - **ChatGPT 官方后端大请求体 zstd 压缩与裸 400 明文回退（`6aa60364a`）**：新增 `runtime/request_compression.rs`，发送前严格按最终 URL 门控 `https://chatgpt.com/backend-api/codex/responses`（method POST、host 大小写不敏感、path 精确匹配，不含 `/responses/compact` 等端点）且最终 body（隐私脱敏/所有改写后）≥ 64 KiB（65536 bytes）、无已有 `Content-Encoding`、未命中会话明文记忆时用 zstd level 3 压缩（>1 MiB 放 `spawn_blocking`；压缩失败/未缩小则明文），同时更新 `HeaderMap` 与 header-preserving raw 的 `PreservedHeader`、替换 `Content-Encoding: zstd` 并移除旧 `Content-Length`。`runtime/upstream.rs` 接入首次发送、直接重试、rectifier 重试与 remote compaction 重试路径（plugin host 发送不压缩，第三方上游不受影响）；压缩请求遇 HTTP 415 或裸 400 压缩拒绝（`detail=="Bad Request"` 或 `code`/`message`/`detail` 含 `content-encoding`/`body_encoding`/`zstd`/`decompress` 标志；400 错误正文按既有 10s 上限有界读取并支持解压识别，非拒绝/读超时/其它状态原样返回且不重发）自动改发明文一次；仅当明文重试成功时按客户端 session/thread key（`session_id`、`x-codex-thread-id`、`x-session-id` 等头、`x-codex-turn-metadata` 或原始请求 body 的 metadata/session 线索，不读网关注入的 `prompt_cache_key`）写入进程内有界内存集合（上限 1024，超限清空），同会话后续轮次直接跳过压缩；明文重试也失败则不记忆。回归：`only_chatgpt_responses_endpoint_is_compressed`、`compression_rejections_are_distinguished_from_ordinary_errors`、`plain_session_memory_is_keyed_by_client_session`、`zstd_roundtrip_preserves_bytes_for_small_and_offloaded_sizes`、`zstd_body_returns_none_when_compression_does_not_shrink`、`compression_headers_add_zstd_to_map_and_preserved_headers`、`compression_session_key_reads_client_headers_and_metadata_only`、`chatgpt_compression_compresses_large_body_and_roundtrips`、`chatgpt_compression_skips_small_already_encoded_and_unlisted_requests`、`chatgpt_compression_rejection_resends_plain_and_remembers_session`、`chatgpt_compression_plain_retry_failure_keeps_compressing`、`chatgpt_compression_ordinary_errors_are_returned_untouched`。
  - **未吸收 / 延后**：本次未对 `7761fd228..4a826e115` 区间做全量增量审阅；其余候选项继续留待后续正式同步逐条裁定，未扩大 cc-switch baseline。

### 19.5 行为同步策略

| 同步对象 | 可自动化程度 | 当前建议 |
|---|---|---|
| JSON / JSONL fixture | 高 | 可用脚本 dry-run 检查参考 fixture 差异，确认后再写入；同步后必须重新分类 fixture，并补精确断言。 |
| Provider quirk | 低 | 人工 review 参考项目 diff，理解供应商要求后放入 `runtime` provider compat 或 profile meta，不逐行翻译。 |
| IR 字段扩展 | 中 | 先判断是否属于四种聊天协议的公共语义；只有公共语义才进入 `llm::Request` / `llm::Response`，provider-local 片段优先放 `transformer_metadata`。 |
| Pipeline / middleware | 低 | 只移植适合本机 CLI 网关的挂载点；不要把数据库、auth、URL executor 下沉进 `transformer`。 |
| 非聊天协议 | 低 | 不直接扩展当前 4×4 聊天矩阵；需要先决定新增通用 request type，还是另建非聊天代理路径。 |

同步产出至少要包含三件事：行为差异说明、Rust 实现位置、回归测试或 fixture 断言。若只能证明“参考项目有某段代码”，但不能证明 AI Toolbox 当前用户路径会触发同类 wire behavior，就不要把它写成缺陷。

审查或吸收时若发现 AI Toolbox **“看起来不合理 / 违反官方字面 / 与 AxonHub 事件名不一致”** 的逻辑，必须先做兼容归因，不能直接当 bug：

1. **先查 cc-switch**（`../cc-switch`，入口见 19.2）：Codex/Chat/Anthropic/Gemini bridge、provider sanitize、history/side effect、SSE helper。很多“怪形状”是为了扛住第三方渠道缺字段、乱 finish_reason、截断流、或 Codex 客户端对 status 的实际依赖。
2. **再查 AxonHub**（`../axonhub`）：统一 IR、终态枚举、stream aggregator、middleware 逆序。适合判断架构生命周期是否健康，不适合单独否决渠道 bridge 的事件名选择。
3. **对照官方协议**时区分两层：
   - **必须守住的语义**：合法终态不能当 provider failure、cancellation/incomplete 不误伤 health、error 与 completed 互斥、不 full-buffer SSE 等；
   - **可按 bridge 放宽的 wire 字面**：例如同协议 Responses 历史流式 compaction 走 identity raw passthrough、入站同时兼容 `event: response.incomplete` 与历史 `event: response.completed` + `status=incomplete`。
4. 只有同时满足「本仓用户路径会触发」且「参考项目也无对等有意设计 / 或参考设计已被本仓文档明确拒绝」时，才写成**已确认实现 bug**。
5. 若判定为有意兼容，必须写回本文 §18（或 provider 兼容文档）的有意差异 / 不吸收说明，避免下一轮审查重复误报。

典型已归档例子：DeepSeek Chat reasoning 门控严于参考库、streamed compaction 用 identity raw 而非 kernel roundtrip、跨协议 Responses incomplete 出站已对齐标准 `event: response.incomplete` 同时入站/健康判定兼容历史 `response.completed`+`status=incomplete`（§18）。

### 19.6 Go/Rust 对照审计点

参考项目中很多行为来自 Go struct tag、`omitempty`、`json.RawMessage` 和 stream aggregator。迁移到 Rust 时最容易产生偏差的点如下：

| 审计点 | Rust 当前放置原则 | 常见偏差 |
|---|---|---|
| struct tag / `omitempty` | 在具体 outbound 函数里逐字段 `if let Some(...)` 或 `if !items.is_empty()` 插入；Rust struct 可用 `#[serde(skip_serializing_if = ...)]`，但最终 provider JSON 多数仍是 `serde_json::Value` 手工构造。 | 写一个全局“删除空值/null”函数会误删协议允许的显式 `null`、空数组或空对象，也会破坏 JSON Schema 中合法的空结构。 |
| Raw message / provider extension | request-scoped 保真放 `ConversionContext`；协议内 roundtrip 或 provider-local fragment 放 `transformer_metadata`；跨请求补全放 `runtime/side_stores/`。 | 把未知 item 降级成空 message，或把 provider-local raw block 当成公共 IR 字段跨 provider 泄漏。 |
| SSE 状态机 | `StreamKernel` 负责 source parser 和 target writer；runtime provider stream adapter 只处理 raw upstream SSE quirk，例如 Bailian/xAI 过滤。 | 把流全量 buffer 后再转换；把 usage-only、empty finish、heartbeat、ping、block stop 当成真实文本或完成事件；重复输出完成事件。 |
| 错误转换 | `convert_error_response_body()` 只在 JSON 可解析时归一化，失败时返回原始 body；runtime 本地 schema/lossy/compact 错误要按客户端协议返回合适 envelope。 | 非 JSON 错误被替换成网关私有 shape；特殊 endpoint 本地拒绝返回了客户端不认识的 `{error,message}`。 |
| 特殊 endpoint | `/responses/compact`、legacy `/completions`、Ollama `/api/chat`、Codex official forced SSE、Copilot dynamic Chat/Responses 都属于 runtime compat，不新增普通 `AiProtocol` 行。 | 为单个 endpoint quirk 扩展 5×5 协议矩阵，导致 transformer 承担 path/header/auth/transport 责任。 |
| provider 方言 | 由 `gatewayProfile` 解析出的 effective `providerType/apiFormat`、`reasoningField`、`codexChatReasoning` 和图片策略驱动。 | 仅凭模型名或 base URL 猜供应商，导致 custom provider 被误套 DeepSeek/Qwen/GLM/MiniMax 等规则。 |
| 跨请求状态 | `CodexHistoryStore` 和 `GeminiShadowStore` 必须有容量上限，并且依赖可靠 session key。 | 使用 `"default"` 之类兜底 session 导致跨会话污染，或把跨请求缓存塞进 transformer。 |
| 有损转换 | `shared/lossy.rs` 做纯检测，runtime settings/header 决定拒绝、放过和 `X-Transformer-Lossy`。 | 在 transformer 中静默丢弃高风险字段，或默认把所有 best-effort 降级都当成 hard reject。 |

### 19.7 当前已合并的细节清单

`1b1bea6` 修复的 F-1 至 F-13 已提炼为以下长期不变量。后续实现或参考项目同步不能只保留测试名称，必须继续满足这些行为：

| 审计项 | 长期规则 |
|---|---|
| F-1 | Responses `incomplete` / `cancelled` / `canceled` 是合法协议终态；即使 output 为空，也不能自动触发 provider failure、健康扣分或 failover。 |
| F-2 | 实际上游 `Content-Type` 优先决定 JSON/SSE；reverse SSE no-op 必须字节透明，不能丢失 event/id/retry/comment、多行 data 或 delimiter。 |
| F-3 | Chat source tool call 首次输出 identity 前必须同时拿到真实 name 和 id；仅在 finish/EOF 仍缺 id 时生成 synthetic fallback。 |
| F-4 | Responses reasoning 只能归属当前 user turn，连续 reasoning 要合并；跨 user boundary 不得挂到历史 assistant。 |
| F-5 | Responses raw tool fragment 只有在 structured signature 数量、顺序、内容和 complete marker 全部匹配时才能合并；证据缺失或不可签名必须整体 fail-closed。 |
| F-6 | 长期文档体系必须记录当前源码快照、参考项目 baseline/增量和当前吸收状态；架构与 reference baseline 归本文，provider/channel 细节归 `docs/gateway-provider-compatibility.md`，不再依赖独立点-in-time 审计文件，也不能把已提交实现描述成未提交工作树。 |
| F-7 | lossy warning 归 `PreparedUpstreamBody.lossy_warnings` 所有，不进入 `ConversionContext` 或 `PipelineContext`。 |
| F-8 | SSE parser 同时存在 LF/CRLF delimiter 时必须消费物理位置最早者，不能按换行类型固定优先级。 |
| F-9 | forced-stream Responses 只有收到明确 terminal event 才能聚合成 JSON；缺 terminal 按连接错误处理，稀疏 snapshot 按字段合并。 |
| F-10 | reverse SSE 必须保留空白 block、EOF whitespace tail 和每一行原始 LF/CRLF；只有 payload 实际改写时替换 data。 |
| F-11 | source error、transport fail 或 parser error 都是错误终态；之后不能再消费普通事件或在 EOF 合成 completed/stop。 |
| F-12 | 非流 Responses cancellation 与 LLM `finish_reason="cancelled"` 双向映射，反向 canonical status 为 `canceled`，不能退化为 `completed`。 |
| F-13 | runtime 的失败与空响应分类同时检查最终 body 和原始 `upstream_response_body`；转换不能隐藏失败，也不能抹掉合法终态。 |
| F-14（审查纪律） | 发现“违反官方字面或与参考库不同”的实现时，必须先对照 `../cc-switch` 与 `../axonhub` 判断是否为渠道兼容有意设计（例如 DeepSeek 严格剥离非工具轮 reasoning、streamed compaction 走 identity raw passthrough，见 §18），不得反复当 P0 bug。跨协议 Responses incomplete 出站自 `2a9c1f53` 起已对齐官方 `event: response.incomplete` + `status=incomplete`，入站/聚合/健康判定同时兼容历史 `response.completed` + `status=incomplete`。 |
| F-15 | **instruction 位置按来源方向门控**：`shared/system_messages.rs::InstructionPlacement` 决定 `system`/`developer` 是合并到目标协议唯一 instruction 位置（Chat 首条 system、Responses `instructions`、Anthropic 顶层 `system`）还是按原 index 原地保留。**Anthropic Messages 来源**（即 Claude Code）用 `PreserveOrder`：只合并前导连续块，块之后的 instruction 消息保持原 index、role 降级为 `user`（若恰好穿插在 `assistant(tool_calls)` 与其 `tool` 结果批次之间，Chat、Responses 与 Gemini 目标均延后至该工具批次结束后再插入，避免打断严格配对，cc-switch `0afb1f26d`）——Claude Code 每轮在对话尾部追加逐轮变化的 `role:"system"` 提醒（`<total_tokens>N tokens left</total_tokens>`），提到首条会让首条每轮变长、上游前缀缓存整段失效（issue #356：命中率 7.7%，同链路 Codex 98.4%）。**其余来源和同协议直通 body** 用 `MergeToHead`，即历史"全部合并到首条"行为：Codex（Responses 来源）的身份/指令块是 `developer` 角色且跨轮稳定，合并既满足"上游只接受单首位 system"的兼容约束也不伤缓存。**独立原位 developer notice 例外（`<command_sessions>` 与 `<current_time_reminder>`，cc-switch `dfc189fd8` / `b29d60af5`）**：Codex 0.174+ 在后台命令状态变化时追加正文恰为 `<command_sessions>…</command_sessions>` 的 `developer` 消息（Refs #10394）；Codex persistent mode 在每次请求前追加正文恰为 `<current_time_reminder>…</current_time_reminder>` 的时间提示（#10649）。`shared/system_messages.rs` 通过 `is_whole_xml_tag_block` 要求整段文本恰为一个 XML 块且正文不含对应 `tag_end`（`is_command_sessions_snapshot` / `is_current_time_reminder`），并以 `is_in_place_developer_notice` 统一识别；`standalone_in_place_developer_notice` 还要求消息只含单一非空文本块（多段、媒体或与其它指令混合均不算）。这类独立 notice 即使在 `MergeToHead` 模式下也不并入顶层 `system` / 首条 system：Anthropic 出站（`place_anthropic_in_place_developer_notice`）前一条是 `tool_result` 时追加到其 content 末尾（字符串以空行连接，数组追加 text 块），否则原位输出为 `user` 文本；OpenAI Chat 出站与 runtime 通用清理（`normalize_chat_system_messages`，经 `standalone_chat_in_place_developer_notice` / `place_chat_in_place_developer_notice`）前一条是 `tool` 且 content 为字符串时以空行追加，否则原位改为 `user` 文本；Gemini 目标（`gemini/convert.rs`）不写入 `systemInstruction`，若刚收到工具结果则先冲刷该批 `functionResponse` 为新的 user turn，再追加独立的 `{"role":"user","parts":[{"text": notice}]}`（绝不改写已发送的旧 user turn 字节），无待处理工具结果且 `contents` 非空时直接追加新 user turn；若处于会话最前（无前序消息）、紧跟带 `tool_use` 或非空 `tool_calls` 的 `assistant`（不拆开调用与结果）、紧跟尚无结果的 `functionCall` 或与其它指令混合，则回退并入 `system` / `systemInstruction`。transformer 侧用 `placement_for_api_format`，runtime 侧用 `placement_for_protocol(conversion_route.source)`，两处必须复用同一实现；Anthropic target 只可能拿到 `MergeToHead`（Anthropic 来源同协议直通）。参考依据与回归位置见 §19.4 的 issue #356、2026-12-02 与 2026-12-15 条目。 |

其它已经落位的细节点：

- `ReasoningField`、DeepSeek reasoning/tool_calls 门控、OpenRouter reasoning object、Codex -> Chat 多供应商 reasoning 矩阵：见 14 节 runtime provider compat。
- Gemini `thoughtSignature` 跨请求回放、Codex Responses history 补全、invalid encrypted content 负缓存：见 13 节 runtime side stores。
- `<think>` 标签、tool arguments JSON5/轻量 repair、Responses custom tool / namespace 展平、provider-local signature marker：见 7 到 10 节 transformer 内核和 stream。
- Codex Responses → Anthropic 的 function/custom/tool_search/namespace 完整闭环：`openai/codex_tools.rs` 统一注册与身份映射，Anthropic 复用 `ir_tools()` 与响应还原；JSON/SSE 精确断言在 `kernel_tests.rs`，HTTP 级包装工具、`native_tool_filtered` 和续轮 carrier 断言在 `tests/coding/proxy_gateway/codex_tools_http.rs`。
- 有损转换检测与 `X-Allow-Lossy` / `X-Transformer-Lossy` 策略：见 15 节。
- OpenAI Responses `/responses/compact`、Codex official forced SSE 聚合、Copilot 动态 target、Ollama wire adapter：见 5、11、14、16 节。
- xAI native Responses namespace passthrough 和参考项目职责层次：见 14、18 节。

### 19.8 当前状态与历史基线

本文负责长期架构、行为边界、参考项目 baseline、增量吸收日志和修改准则；`docs/gateway-provider-compatibility.md` 负责 provider/channel 逐项兼容事实。历史审查中的 F-1 至 F-13 已提炼到 19.7 和各主题章节；不再依赖单独的审计报告或修复计划文件。

以下数字是 `1b1bea6` 对应的 reference fixture 验收基线。以后有意新增或删除 fixture 时，应同步更新分类测试和本文，而不是为了保住旧数字阻止合理演进：

| 类别 | 当前基线 |
|---|---|
| 参考 fixture 分类 | `reference_all_copied_fixtures_are_classified` 固定要求 reference fixture corpus 为 118 个，新增或删除 fixture 必须同步更新分类逻辑和断言原因。 |
| 参考 request fixture | supported request fixture 当前为 35 个，全部要能转换到所有非 identity target，并满足目标协议基本 shape。 |
| 参考 response fixture | supported response fixture 当前为 34 个，全部要能转换到所有非 identity target，并满足目标协议基本 shape。 |
| 参考 stream fixture | supported stream fixture 当前为 43 个，全部要能转换到所有非 identity target，并满足目标协议 stream 基本 shape。 |
| 语义精确断言 | system/instructions、image、stop、tool choice、strict schema、tool result 合并、reasoning、custom tool、Gemini thinking/schema/signature、Responses function arguments.done、finish 幂等等必须继续保留精确断言，不能只靠 shape 测试。 |
| Runtime provider 兼容 | `compat` tag 必须在 `CompatRuleRegistration` 静态绑定 runtime owner 和精确测试；修改 catalog 名称时同步补 adapter、测试和文档，仅改描述不算实现。`ProviderBodyCompat` alias/target guard 位于 `runtime/compat/provider_kind.rs`。 |
| Provider profile 引用 | `gatewayProfile.profileId/tool/endpointId` 是持久化稳定 ID；remote/cache catalog 不得删除上一份有效 catalog 的既有 ID，breaking rename 必须 alias 或 migration。 |
| Session side store | `CodexHistoryStore` 和 `GeminiShadowStore` 必须继续有容量上限、eviction 和可靠 session key；不得引入全局默认 session。 |
| Cipher 负缓存 | `InvalidResponsesCipherStore` 只存 provider 配置指纹和密文摘要，容量保持有界；不能保存完整密文或退化成跨 provider 全局黑名单。 |
| Request-scoped 状态 | xAI namespace restore map、raw Responses sidecar、`ConversionContext` 和 reverse pipeline context 只服务当前请求链路，不得误放进跨请求 side store。 |
| Pipeline 边界 | `transformer/` 继续零 runtime/provider/db 依赖；provider 方言、鉴权/header、URL、特殊 endpoint、forced SSE 聚合、retry/failover 继续留在 `runtime/`。 |

## 20. 修改准则

新增或调整协议转换时，按实际职责选位置：

- 新协议：先扩展 `AiProtocol`、`from_api_format()`、`ConversionRoute` 测试，再实现 inbound/outbound transformer、SSE source/target、fixture/test，最后接 runtime path/header/target protocol。
- 新 provider 兼容：优先改 provider profile/meta、`runtime/providers.rs`、`ProviderBodyCompat`、outbound adapter 或 middleware。不要把 provider type 传进 transformer。
- 新 request-scoped 协议映射状态：放 `ConversionContext`，并确保 request -> response/SSE 同一次链路携带。
- 新 request-scoped provider/runtime 状态：放 `PreparedUpstreamBody` 或 `PipelineContext`，按所有权随同一次 attempt 传递，不要塞进 `ConversionContext` 或跨请求 side store。
- 新跨请求补全状态：放 `runtime/side_stores/`，必须有容量上限和可靠 session key，不能进入 transformer。
- 新有损字段：补 `shared/lossy.rs` 检测和策略测试；是否拒绝仍由 runtime settings/header 决定。
- 新 stream 能力：保持边读边转换，不为日志、统计或转换 full-buffer 整个 SSE。

最小验证建议：

- 只改 transformer：运行 `cd tauri && cargo test transformer --no-default-features`。
- 改 runtime 转发、provider compat、side store 或 response 分类：先运行 `cd tauri && cargo test --lib coding::proxy_gateway::runtime::upstream`。
- 跨 runtime/transformer、影响保存/应用/同步/恢复或准备交付的大功能：运行 `cd tauri && cargo test`、`pnpm test` 和 `pnpm exec tsc --noEmit` 的完整集合。
- 只改协议转换相关文档：至少运行陈旧表述搜索和 `git diff --check`，并人工核对本文、`docs/gateway-provider-compatibility.md`、当前源码、当前测试、AxonHub、cc-switch 以及文档记录的 baseline/增量日志是否一致。
