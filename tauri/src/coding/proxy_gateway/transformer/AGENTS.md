# Transformer Module Notes

## 一句话职责

- 在 Proxy Gateway 请求路径中提供独立、可复用的 AI 协议载荷转换：Anthropic Messages、OpenAI Chat Completions、OpenAI Responses、Gemini Native 的 JSON 与 SSE 聊天协议互转。

## 长期文档入口

- 修改本模块的协议语义、统一 IR、JSON/SSE/error 转换、工具结果、多模态、lossy 检测或参考项目对照前，必须先阅读架构主文档 [`docs/gateway-protocol-conversion.md`](../../../../../docs/gateway-protocol-conversion.md)。
- 如果 transformer 改动会改变 provider/channel 可见的通用兼容表现，例如最终 Chat 清理前后的字段形态、tool-result 媒体输出、lossy 结果、SSE/error 终态或同协议直通边界，还必须同步核对细节文档 [`docs/gateway-provider-compatibility.md`](../../../../../docs/gateway-provider-compatibility.md)。
- 完成实现或测试后，必须在同一任务内按职责更新对应文档的当前源码事实、参考项目 baseline/增量吸收记录和回归测试索引；不再维护独立的点-in-time 审计报告或修复计划。
- 文档与当前源码或测试冲突时，以源码和测试为最终事实源，并在同一任务修正文档。参考项目使用 `../cc-switch`、`../axonhub` 相对路径；AxonHub 是主架构参考，cc-switch 只补充渠道兼容边界。

## Source of Truth

- 转换模块的 Source of Truth 是统一中间模型新内核：`llm::Request` / `llm::Response`、Inbound/Outbound transformer、`StreamKernel`，以及 `AiProtocol`、`ConversionRoute`、`convert_request_body`、`convert_response_body`、`convert_error_response_body` 和 `convert_sse_stream` 的行为与测试。
- Runtime 只负责判断入站 route、读取 provider 的 target protocol、拼上游 path/header/auth、保存 `request_body` 与 `upstream_request_body` 快照；协议结构转换必须留在本目录。
- 部分转换需要 request-scoped context：Responses 转 Chat 只有遇到 `tool_search`、顶层 namespace、历史 `tool_search_output` 或 `additional_tools` 时才构造完整 Codex tool context，记录 Chat 展平工具名到原始 Responses tool spec 的映射；custom-only 请求必须继续走通用 `responses_custom_tool` 兼容扩展，不能因无条件构造 context 而退化成普通 function。Responses 转 Anthropic 始终构造同一完整 context 并无条件改写历史（`rewrite_responses_request_for_anthropic_context` 不因空 context 短路；`tools` 为空时仍把历史 `custom_tool_call` / `custom_tool_call_output` 改为携带 `{"input": ...}` 的 function call、展平 namespace 名并消歧长名称），function-only、custom、search、namespace、carrier 均注册；`tools: []` 且无 `tool_search_call` / `tool_search_output` / `additional_tools` 时 context 为空，不写入 `request.tools`、`ConversionContext.codex_tool_context` 为 `None`。context 通过 `ir_tools()` 交给 Anthropic outbound；Responses 转 Gemini 仍只为顶层 namespace function 构造 namespace-only context。所有 context 都要在同一次 response/SSE 反向转换中还原；context 的生成和消费仍属于 transformer，runtime 只能携带 `ConversionContext`，不能理解或改写这些协议结构。任何非 Gemini Native → Gemini Native 路由都还由 kernel 从原始请求工具 schema 抽取 request-scoped `gemini_tool_schema_hints`（`HashMap<String, GeminiToolSchemaHint>`）：Anthropic 取 `tools[].name` + `input_schema`，OpenAI Chat 取 `tools[].function.name` + `function.parameters`，OpenAI Responses 取 `tools[].name` + `tools[].parameters`（兼容顶层与嵌套 `function` 对象）放入 `ConversionContext`，只用于本次 Gemini 响应路径的工具参数整流，不写入 runtime side store、不跨请求保存。
- `ProviderGatewayMeta.apiFormat` 表示上游真实目标协议，不表示入站 CLI 协议。入站协议由 Gateway route 推导，二者组成 `ConversionRoute`。
- `apiFormat` 字符串别名的唯一解析入口是 `AiProtocol::from_api_format`。Runtime provider 读取、前端/后端是否需要 Gateway 接管的判断，以及后续新增协议都必须复用它；不要在 `provider_protocol` 或 runtime 文件里复制第二套 parser。别名要同时覆盖 snake_case、slash 和 dash 形式，例如 `anthropic/messages`、`openai/responses`、`openai-chat`。`ollama/chat` 在这里解析为 `OpenAiChat` target，是 runtime Ollama `/api/chat` wire adapter 的选择信号，不是新增 transformer 协议。
- `source == target` 时 Gateway 必须直通，不调用结构转换；直通路径仍可做已有模型名改写、`[1M]` 标记剥离等 runtime 级处理，但不能重写协议结构。
- 本模块不能依赖数据库、Tauri app handle、provider 表、Gateway runtime context、请求日志或模型健康状态。
- Provider 平台差异不属于本模块：Anthropic Bedrock/Vertex/LongCat 的 URL/header/auth/body 清理、Direct Anthropic web_search beta header、非 Direct/Bedrock native web_search 过滤、Codex official upstream 的 Responses body/header 兼容、非流客户端遇到 forced upstream SSE 时的同协议 JSON 聚合、GitHub Copilot GPT-5+ Chat/Responses 动态路由、Copilot warmup model 降级、Copilot OAuth token exchange/cache、Copilot fingerprint/header 注入、Copilot X-Initiator 分类、Copilot model ID 归一化、Copilot orphan tool result 降级、Codex → Chat 的多 vendor reasoning/thinking 参数矩阵、Claude Code billing CCH 动态字段剥离/回填、provider meta `defaultMaxTokens` 上限补齐/截断、text-only 模型图片块预测式替换、Gemini Native API version 推断与 route rewrite、Ollama `/api/chat` body/JSON response/NDJSON stream adapter 都由 `runtime/` 基于 provider meta 和 target protocol 处理。Transformer 只接收和输出协议 payload，不读取 provider base URL 或 providerType。
- SSE 转换必须边读边写，不允许为了格式转换、日志或统计先 full-buffer 整个上游流。
- 新开发和测试以 `kernel.rs`、`stream.rs`、各协议 transformer、`fixtures/reference/` 和 `fixtures/live_provider/` 为准。旧 `json.rs` / `streaming.rs` 已删除（历史见 git），不要把旧实现重新作为 fallback。
- Gemini Native 实现按物理模块拆分：`gemini/convert.rs`（JSON 转换）、`gemini/inbound.rs` / `outbound.rs`（trait 壳）、`gemini/stream.rs`（stream error helper）。对外仍只暴露 `GeminiInbound` / `GeminiOutbound` 和 `gemini_stream_error`；测试可 `cfg(test)` 使用 convert 函数。不要把 runtime side store 或 provider meta 引入 Gemini transformer。
- 工具结果图片兼容集中在 `shared/tool_media.rs`，只在确认存在图片时建立 media plan：识别 `input_image`、`image_url`、Anthropic `image` 和 MCP `{type:"image", mimeType, data}`，也递归处理受限深度内的 stringified JSON/`content`。Chat 将图片移到工具批次之后的 synthetic user turn；Responses 写 `function_call_output.output[]` 的 `input_image`；Anthropic 写原生 `image` block；Gemini 2.x 写同一 user content 中的 marker + `inlineData`，Gemini 3 写 `functionResponse.parts[].inlineData`。Gemini Native 入站同一 `content.parts` 中的并行 `functionResponse` 必须拆成多个 tool message，不能只保留最后一个。远程 URL、缺失/格式不完整的 data URL 在 Gemini Inline scope 保留旧 function-response 表示；大残留 data/base64 只在媒体路径触发后限幅。无媒体时调用方必须继续原有函数，不能为了统一格式而重序列化。
- Anthropic tool-result 入站遇到未被标准 block parser 识别的 block 时，必须保留原始数组为 JSON 文本，让 `shared/tool_media.rs` 仍有机会识别 MCP/Responses alternate media；不能先静默丢掉未知 block。
- OpenAI Responses 实现按 `openai/responses/{request,response,shared,tests}.rs` 拆分；`mod.rs` 保留 trait 壳与 public re-export。`kernel.rs` 生产代码与 `kernel_tests.rs` 分离（`#[path]`）。
- Legacy OpenAI Completion API 不属于本 transformer 当前聊天协议矩阵。Codex/OpenAI `/v1/completions` passthrough、DeepSeek `/beta/completions` 路径兼容和对应 body adapter 跳过逻辑都在 Gateway runtime；不要为了单个 provider path quirk 新增半套 Completion IR。
- 不要新增全局递归 `omitempty` / `omit_empty` 清理函数替代 AxonHub Go struct tag。Rust 中间模型可以继续用 `#[serde(skip_serializing_if = ...)]` 表达可省略字段；但最终 provider 出站 JSON 多数是手工 `serde_json::Value` 构造，必须按目标协议逐字段 `if let Some(...)` / `if !items.is_empty()` 插入。原因是部分协议字段允许或需要显式 `null`，全局清理会误删合法语义。

## 支持矩阵

当前 JSON request/response/error 和 SSE stream 支持：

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
| `GeminiNative` | `OpenAiChat` / `OpenAiResponses` | 支持 |
| `OpenAiChat` / `OpenAiResponses` | `GeminiNative` | 支持 |

任何新增协议或新增聊天载荷能力都必须补全 request/response/SSE/error 的矩阵测试；不能只支持单向或只支持 JSON。

## 参考实现对照结论

- 参考实现使用统一 `llm.Request` / `llm.Response` 中间模型，覆盖 chat、responses、compact、embedding、image、video、rerank 等更大范围；本模块只处理 Gateway CLI 代理需要的聊天协议转换。
- 参考实现有 provider signature marker/footprint 机制，用于跨渠道同会话切换时保留 Anthropic thinking signature、Gemini thoughtSignature、OpenAI Responses encrypted_content。AI Toolbox 当前实现支持本模块内 provider-local signature 生命周期：同 provider JSON/SSE roundtrip 保真，跨 provider 默认不泄漏、不伪造。
- 本模块没有会话级 footprint/runtime 存储，不能跨请求保存或迁移 provider 私有签名；`shared/signature.rs` 的 marker 只用于标记来源和防止错还原。未标记历史值只在 heuristic 能明确识别来源时恢复；`Unknown` 不恢复到任何 provider。跨请求 Gemini thoughtSignature 回放属于 Gateway runtime `GeminiShadowStore`，不能反向把 runtime side store 依赖引入 transformer。
- 当前实现映射可公开互通的 reasoning 文本：OpenAI `reasoning_content` / Responses reasoning summary / Anthropic `thinking` / Gemini `thought:true` text；同时 provider-local 保留 Anthropic `thinking.signature`、Anthropic `redacted_thinking`、OpenAI Responses `encrypted_content`、Gemini `thoughtSignature`。
- 参考实现的 stream transformer 对 tool call、reasoning、finish reason、usage、error event 都有状态机；本模块已对当前支持协议补齐对应的轻量状态机，但保持无 DB、无会话存储、无全局影子状态。
- 参考 fixture 已复制到 `fixtures/reference/{anthropic,openai_chat,openai_responses,gemini}/`。自动化测试必须对复制进来的 118 个 fixture 全部分类；当前聊天内核 supported 子集为 35 个 request、34 个 response、43 个 stream fixture，并全部转到所有非 identity target。`*.aggregator.json`、`*.stream.response.json`、`gemini/gemini-thought.jsonl` 属辅助语料；独立 Responses `/responses/compact` 端点使用专项 compact facade，不进入普通聊天矩阵；image generation、embedding、video 等非聊天能力作为明确 out-of-scope 或后续长期项保留。Responses encrypted-only reasoning 已按聊天 signature 生命周期覆盖。
- AxonHub fixture 同步脚本是 `scripts/sync-axonhub-fixtures.mjs`，从 `--axonhub <path>` 或 `AXONHUB_ROOT` 指定的 AxonHub checkout 读取四个聊天协议 testdata 并 dry-run 报告差异；只有传 `--write` 才复制，传 `--prune` 才删除本地多余 fixture。该脚本只同步 JSON/JSONL golden data，不做 Go->Rust 代码翻译，也不自动更新 fixture 分类或断言语义。
- 全量参考 fixture 矩阵主要防止 panic、解析漂移和 shape 回退；关键协议语义还必须补精确断言。目前已锁定 system/instructions/systemInstruction、base64 image、stop sequences、tool_choice、tool schema strict、多 Anthropic `tool_result` 与同消息后续文本、tool_result cache/is_error、tool_result -> Gemini functionResponse name/id、OpenAI reasoning/reasoning_content、Responses custom tool JSON/SSE、Gemini request-level `thinkingConfig`、Gemini native Google tools、Gemini schema type 归一化、Gemini thoughts usage、Gemini thought text、Responses function_call arguments.done 完整参数、finish 幂等、Chat finish `delta:{}` 和 Gemini stream 不输出 `[DONE]`。
- 参考实现支持 Responses compact 与 custom tool；本模块保留聊天非流 `input` / `output` 内出现的 `compaction` / `compaction_summary` item：用 `MessageContentPart.part_type` 和 `transformer_metadata` 保存 `encrypted_content` / `created_by`，转回 OpenAI Responses 时按原顺序输出，转到其他协议时由 lossy 检测拒绝或显式警告。普通 SSE 不把 Responses-only compaction 提升为 `UnifiedStreamEvent`：Responses identity route 由 runtime/raw wrapper 原字节透传，Responses 转 Chat/Anthropic/Gemini 时忽略 compaction 并继续处理同一流中的 text/tool/terminal；不能用 identity passthrough 测试证明 stream kernel roundtrip。回归测试必须分别锁定 `responses_identity_stream_preserves_compaction_bytes_without_kernel` 和 `responses_stream_drops_compaction_for_chat_without_losing_text`。独立 `/responses/compact` API 端点使用 `RequestType::Compact` + `ApiFormat::OpenAiResponsesCompact` 的专项 IR helper 和 `convert_responses_compact_*` facade，调用入口只应来自 Gateway runtime compact compat；不要把 compact 加入普通 `ConversionRoute` 矩阵，也不要让通用 request/response conversion 隐式处理 compact。Responses custom tool 在聊天 request/response/stream 内通过 Chat 兼容扩展 `responses_custom_tool` 与 `response_custom_tool_call` 保留 call_id/name/input/output；转换到没有 custom tool 原生形态的目标协议时只能 best-effort 表达为普通 tool call。
- OpenAI Responses request 中暂未结构化表达的 raw-only `input[]` item、`tools[]` item 和复杂 `tool_choice` 使用 request-scoped `transformer_metadata` sidecar 保真；转回 Responses target 或 compact facade 时按原 index 合并回去。`type=namespace` 工具在通用入站（`responses_tools_to_llm`）展开为多个 IR `function`（`namespace__child`），同时把原 namespace envelope 记入 raw tools fragment，并带 `represented_tool_count`；出站 merge 按该计数消费结构化 tools 再插回 envelope（AxonHub 7d095b63）。Codex→Chat 仍走 `codex_tools` 专用展平。Responses→Anthropic 始终使用完整 Codex context 并无条件改写历史（`tools` 为空时也同样处理历史 `custom_tool_call/output`、namespace 与长名称；空 context 不声明 tools 也不携带 context；function/search/custom/namespace/carrier 均注册；legacy `/responses/compact` 转 Anthropic 则由 outbound 包装 custom tool 原始输入为 `{"input": raw}`），Function 与 namespace custom 的注册、历史改写和 JSON/SSE 还原见上一节；Responses→Gemini 仍只使用 namespace-only context。所有 Responses→非 identity target 在 namespace 展开前必须校验最终 flat name 唯一性，顶层 function/custom、不同 namespace child 或截断/hash 后的任何重名都要 fail closed；历史 `function_call` 和具名 `tool_choice` 同步改为 flat name，namespace 类型 choice 降为 `auto`，反向 JSON/SSE 再用同一 context 恢复原始身份。structured tools 的 signature sidecar（`openai_responses_tool_signatures`）是 raw tools merge 的前置完整性门控：只要存在 raw tool fragment 就必须保存 sidecar，原 structured 集合为空时也要保存空数组，并同时写入 `openai_responses_tool_signatures_complete=true`，不能混淆“没有完整性证据”和“原集合确实为空”。signature 列表包含 function/custom 与展开后的 namespace children（`function:ns__name`），不含 web_search 等 raw-only 类型。当前 structured signature 列表必须与 sidecar 在数量、顺序和每项内容上完全一致；sidecar 缺失、格式异常、complete marker 缺失/非 `true`，或任一 `function` / `custom` tool 的 name 缺失或只有空白时，都必须整体 fail-closed；否则放弃全部 raw fragment merge，只保留当前 structured tools。完全匹配后，再丢弃与 structured signature 碰撞的 raw tool。不要把未知 Responses item 降级成空 message，也不要把这类 sidecar 提升成跨请求 runtime store。
- OpenAI `allowed_tools` tool_choice 走结构化 IR，不再降级成字符串 mode：`llm::ToolChoice::AllowedTools(AllowedTools { mode, tools })` 保留调用方的 mode 与工具子集，入站同时接受 Chat 嵌套形态（`allowed_tools.mode/tools`，selector 为 `{type, function:{name}}`）与 Responses 扁平形态（顶层 `mode`/`tools`，selector 为 `{type, name}`，AxonHub `d5237439`）。Chat writer 写回嵌套形态并把 function selector 归一为 `{type, function:{name}}`，Responses writer 写回扁平形态；非 function selector（例如 MCP `{"type":"mcp","server_label":"local"}`）在两种形态下没有结构差异，原样转发，**不能**伪造成 `function:{name:""}`。Anthropic/Gemini 没有白名单形态，只保留 mode（Anthropic `required`/`any` -> `{"type":"any"}`，无 mode 时丢弃；Gemini 映射到 `functionCallingConfig.mode`，无 mode 时按既有 type-only 行为输出 `ANY` 且不锁名字）。Responses 目标仍优先用 raw sidecar 恢复，因此 Responses/compact 方向是字节级保真。回归：`tool_choice_from_openai_preserves_allowed_tools_subsets`、`tool_choice_allowed_tools_rebuilds_each_wire_shape`、`allowed_tools_tool_choice_keeps_subset_across_openai_routes`。
- Anthropic provider-local native/server tool JSON 子集用 `transformer_metadata` 保真：`tools[].type=web_search_20250305` 等 native tool definition 保留原始 tool object；`server_tool_use`、`web_search_tool_use` / `web_search_tool_result`、`mcp_tool_use` / `mcp_tool_result` content block 保留原始 block，转回 Anthropic 时原样输出。转非 Anthropic target 时由 lossy 检测拒绝或显式警告后 best-effort 过滤。SSE `StreamKernel` 也有事件级 raw Anthropic content block 承载：遇到 provider-local `content_block_start` 时生成 `RawAnthropicContentBlock`，Anthropic target writer 会关闭当前普通块并 emit 完整 `content_block_start` + `content_block_stop`；同协议生产路径仍优先 raw passthrough，不为了 provider-local block 强制走 kernel。

## 8 个转换节点对照索引

这些节点是对统一 IR 转换边界的模块摘要。后续排查协议转换时先阅读 `docs/gateway-protocol-conversion.md` 的完整架构、同步日志和当前状态，再查本节定位源码。若本节、长期文档与当前代码/测试冲突，以当前代码和测试为准，并在同一任务更新本节和长期文档。

### 01 OpenAI Chat -> LLM

- 入口：`openai/chat.rs::chat_request_to_llm`、`chat_response_to_llm`，stream source 为 `OpenAiChat`。
- Request 已承载 `model`、`messages`、`max_tokens` / `max_completion_tokens`、采样参数、penalty、`seed`、`service_tier`、`logprobs` / `top_logprobs`、`user`、`logit_bias`、`verbosity`、`stream` / `stream_options`、`stop`、`tool_choice`、`tools`、`parallel_tool_calls`、`response_format`、`prompt_cache_key`、`metadata`、`extra_body`。
- 入站 request 必须设置 `request_type=chat` 与 `api_format=openai_chat_completions`。
- Message 支持 string/array content、text、`image_url`、`name`、`refusal`、`annotations`、tool message 的 `tool_call_id`。
- `reasoning_content`、`reasoning` 和 `reasoning_details` 入站要进入统一 reasoning。`reasoning` 可以是字符串或带 `content` / `text` / `summary` 的对象；`reasoning_details` 可以是字符串、对象、数组或嵌套 `parts`。
- `tool_calls` 与 legacy `function_call` 都要转统一 tool call；Responses custom tool 可通过 Chat 兼容扩展 `responses_custom_tool` 保留 roundtrip 语义。非空 object 的 `tool_calls[].extra_content` 经 `shared/messages.rs::tool_call_extra_content` 存入 IR `ToolCall.extra_content`（空对象/非对象不进入 IR），在 Chat/Responses 响应 JSON 与 SSE 的 function/custom call item 往返时原样保留；该字段只做结构保真，是否下发由 runtime provider compat 按模型决定（见 `../../AGENTS.md` 与兼容文档 §2.2）。回归 `chat_tool_call_extra_content_roundtrips_through_responses_and_chat_paths`、`responses_tool_call_extra_content_roundtrips_for_function_and_custom_items`。
- Response 必须保留所有 choices，不再只取首个 choice；usage 支持 prompt/completion/total、cached tokens、reasoning tokens。
- 不承载 `store`、`safety_identifier`、`modalities`、audio/video、`system_fingerprint`、response `service_tier`、logprobs 明细。非流式 OpenAI Chat response 的 top-level `citations` 通过 `Response.transformer_metadata["citations"]` provider-local 往返，message-level URL citations 继续走 `annotations`。OpenAI Chat JSON 没有本模块 owns 的 provider-private signature 字段；Chat SSE 中若出现 `reasoning_signature`，只进入统一 signature event，由目标 provider 按 marker/heuristic 判定是否恢复。
- HTTP content type/body/model/messages 校验不在本模块；由 Gateway runtime/route 层处理。

### 02 OpenAI Responses -> LLM

- 入口：`openai/responses/mod.rs::responses_request_to_llm`、`responses_response_to_llm`，stream source 为 `OpenAiResponses`。
- Request 已承载 `model`、`max_output_tokens`、`reasoning.effort`、采样参数、penalty、`service_tier`、`top_logprobs`、`user`、text verbosity、`stream`、`previous_response_id`、`stop`、`tool_choice`、`parallel_tool_calls`、`text.format`、`prompt_cache_key`、`metadata`、`extra_body`。
- Responses 入站 `reasoning.effort` trim 后大小写不敏感等于 `disabled` 时归一为 IR `reasoning_effort="persistent"`（Codex persistent 档位，openai/codex#40799）；其它值保持原文。Responses 出站写 `reasoning.effort` 时把 IR 字面 `persistent` 写回 `disabled`；其它值原样写。compact 请求复用同一对函数。
- 入站 request 必须设置 `request_type=chat` 与 `api_format=openai_responses`。
- `instructions` 转 system message；`input` string/object/array 都要进入 messages。
- `message.content` 支持 `input_text`、`output_text`、`input_image`、`refusal`、`compaction`、`compaction_summary`，annotations 从 content 中提取；standalone `input_image` item 要转 user image message，standalone `compaction` / `compaction_summary` item 要转 assistant compact part。
- `function_call` / `function_call_output`、`custom_tool_call` / `custom_tool_call_output` 都要保留，custom tool 用 `ResponseCustomToolCall` 保留 call_id/name/input。
- raw-only `input[]` item（例如 hosted/local tool 调用类 item）不能作为空 message 注入中间模型；应只进入 request-scoped raw sidecar，转回 Responses 时再按原顺序恢复。sidecar 要按 IR message 边界定位，再用实际出站 item 数重算 index；assistant/commentary/reasoning 合并后不能直接复用旧 wire index，否则 raw item 会插进下一工具批次。
- `reasoning` item 要转 assistant reasoning message，并尝试和紧随其后的 function/custom tool/message 合并到同一 assistant message（forward merge）。连续 reasoning item 必须先合并，不能覆盖或丢弃前项。input 末尾或 user 边界前的孤立 trailing reasoning 只允许 append 到**当前 user turn**内已出现的上一 assistant（不得双重追加，也不得再跑一遍 forward merge）；跨过 user boundary 必须重置归属，没有同轮 assistant 时保留 standalone assistant reasoning，不能静默丢弃或挂到更早轮次。input-item 级 `context` 经 `transformer_metadata["openai_responses_reasoning_context"]` 保真；**请求顶层** `reasoning.context`（如 `"all_turns"`）另用 `openai_responses_request_reasoning_context` sidecar。出站写 `reasoning` 时必须 merge `effort` + 顶层 `context`，禁止 `reasoning: { effort }` 覆盖掉 context。
- `reasoning` item 文本提取优先 `summary[].text`，为空时回退 `content[]` 中 `type` 为 `reasoning_text` / `summary_text` / `text` 的 `text`（DeepSeek Responses 明文 reasoning，`responses_reasoning_text`）；流式 `parse_responses` 同时将 `response.reasoning_text.delta` 映射为 `ReasoningDelta`。仍只通过 provider-local marker 保存 `encrypted_content`，不向 Anthropic/Gemini 泄漏 OpenAI 签名标记（cc-switch `24da83eca`，#8140）。回归 `deepseek_responses_plaintext_reasoning_content_converts_to_anthropic_and_replays`。
- `encrypted_content` 必须通过 `encode_signature(OpenAiResponses, ...)` 保存到 `reasoning_signature`；转回 Responses 时通过同 provider marker/heuristic 还原，转 Anthropic/Gemini 时不能泄漏。
- Response 已承载 output message text/refusal/annotations、function/custom tool call、reasoning、usage、`created_at` / `created`、`previous_response_id`、status finish；`failed -> error`、`incomplete -> length`、tool call completed -> `tool_calls`。
- `include`、`max_tool_calls`、`prompt_cache_retention`、`truncation` 不做语义扩展，但必须保留显式入站的 top-level 字段或 `extra_body` 中的同名字段，尤其是 `reasoning.encrypted_content`；不主动新增这些字段。
- 不承载 `store`、`safety_identifier`、background/conversation、`include_obfuscation`、独立 `/responses/compact` 端点、image generation。

### 03 Anthropic Claude Messages -> LLM

- 入口：`anthropic/inbound.rs::anthropic_request_to_llm`、`anthropic_response_to_llm`，stream source 为 `AnthropicMessages`。
- Request 已承载 `model`、`max_tokens`、`temperature`、`top_p`、`stream`、`stop_sequences`、`tool_choice`、`thinking` / `output_config.effort` 到 `reasoning_effort`。
- `output_config.effort` 的 Claude 五档 `low/medium/high/xhigh/max` 必须一一映射到 IR `reasoning_effort`（issue #452）：`xhigh` 是 Claude Desktop UI 的 “Extra”，不能落到未识别分支；`max` 不能再压缩成 `xhigh`，否则 GPT 的 `max` 档永远不可达。`extra_high` 别名同样映射 `xhigh`；字面 `persistent` 保持为 IR `persistent`（供 Responses 出站写 `disabled`、其它目标按最强档发送）。无 `output_config.effort` 时，`thinking.type=adaptive` 仍映射 `xhigh`，`enabled + budget_tokens` 继续按 `shared/thinking_config.rs` 阈值映射；`thinking.type=disabled` / `between_tools` 仍优先返回 `none`。
- 入站 request 必须设置 `request_type=chat` 与 `api_format=anthropic_messages`；`metadata.user_id` 要进入统一 `metadata["user_id"]`。
- `system` 转 system message；string/array content 都支持。
- Content 支持 text、base64 image、URL image；缺失 `media_type` 时按 AxonHub 使用 `application/octet-stream`，不默认 `image/png`。
- 纯文本 `document` 附件（`source.type == "text"` 且 `source.data` 为字符串）在正文与 `tool_result` 两处经 `anthropic_text_document_as_text` 转为文本 part：有 `title`（或 `filename`）时渲染 `<document title="...">\n{data}</document>`，无标题用 `<document>`，数据末尾缺换行时补一个换行；保留 `cache_control`，转 OpenAI Chat / OpenAI Responses / Gemini Native 自动透传。`source.type=="base64"` / `"url"` document 生成 IR `DocumentUrl`（data URL 缺省 `application/pdf`；URL 保留 `url` 与可选 `media_type`）并保留 `cache_control`；Gemini Native 出站经 `gemini_document_media_part()` 把 data URL 转 `inlineData {mimeType,data}`、非空 URL 转 `fileData {mimeType,fileUri}`（`mimeType` 可空），document parts 在 media plan 之前从 user content / tool result 抽出并按序附加，不重复下发；`shared/lossy.rs` 对纯文本 document 所有目标视为无损，对 base64/URL document 仅在目标为 `GeminiNative` 时视为无损，目标 Chat / Responses 仍报有损。回归 `anthropic_plain_text_document_converts_to_chat_responses_and_gemini`、`allows_anthropic_plain_text_document_blocks_outside_anthropic`、`anthropic_base64_and_url_documents_convert_to_gemini_media_parts`、`allows_anthropic_base64_and_url_documents_for_gemini_native_only`。
- `thinking` block 同步写入 `reasoning_content` 与 `reasoning`，`signature` 必须通过 `encode_signature(Anthropic, ...)` 保存到 `reasoning_signature`；转回 Anthropic 时还原，转其他 provider 时丢弃。
- `redacted_thinking` 在 Anthropic provider-local roundtrip 中保留到 `redacted_reasoning_content` 并转回 `redacted_thinking` block；不能转给 OpenAI/Gemini。
- Anthropic native web_search tool definition 与 server-side tool content block 在 JSON request/response Anthropic roundtrip 中 provider-local 保真；顶层/system `cache_control` 完整生命周期不在当前聊天转换范围，content part/tool result `cache_control` 已覆盖。
- `tool_use` 转统一 tool call；`tool_result` 转 tool message，支持 string/array content、`is_error`、`cache_control`。
- 同一 Anthropic user message 中多个 `tool_result` 与后续 text/image 必须通过 message index metadata 支持转回 Anthropic 时重新合并。
- `BatchTool` 转非 Anthropic 目标时过滤；`tool_choice:any` 转 required，named tool choice 支持。
- Response 支持 text、thinking、tool_use、stop reason、usage cache read/cache creation；SSE 覆盖 text/thinking/tool use/usage/finish 幂等。
- HTTP content type、body、`max_tokens > 0`、枚举合法性、Bedrock/Vertex/LongCat 等平台差异不在本模块。

### 04 Gemini Native -> LLM

- 入口：`gemini/mod.rs::gemini_request_to_llm`、`gemini_response_to_llm`，stream source 为 `GeminiNative`。
- Request 已承载 body `model`、`stream`、`generationConfig.maxOutputTokens`、temperature、`topP`、presence/frequency penalty、`seed`、`stopSequences`。
- 入站 request 必须设置 `request_type=chat` 与 `api_format=gemini_contents`；Gemini path model/action 提取属于 runtime，不在本模块复刻。
- `generationConfig.thinkingConfig` 转 `reasoning_effort` 时必须复用 `shared/thinking_config.rs` 的标准阈值：`1..=1024 -> minimal`、`<=4096 -> low`、`<=10240 -> medium`、`<=32768 -> high`、更高为 `xhigh`；`includeThoughts` 只控制思考摘要可见性，不决定思考开关（`includeThoughts=false` 绝不能映射 `none`）。`thinkingLevel` 优先：`none`/`off -> none`、`minimal`/`low -> low`、`medium -> medium`、`high -> high`、`persistent -> persistent`；`thinkingBudget == 0 -> none`，负值（如 `-1` 动态思考）返回 `None` 保留下游默认，正值走标准阈值。
- `responseMimeType` / `responseSchema` / `responseJsonSchema` 转 `response_format`。`responseJsonSchema` 已是标准 JSON Schema，原样放进 `json_schema.schema`；`responseSchema` 是 Gemini/OpenAPI 方言，必须先递归归一化：`type` 小写化、`nullable:true` 改成 `type` 数组追加 `"null"`（或标量转 `[type,"null"]`）并删除 `nullable`、删除 Gemini-only `propertyOrdering`；递归只进入 schema 关键字，不改 `default` / `example` / `enum` / `const` 里的字面值。两者都使用稳定 `name: "gemini_response"`（OpenAI Chat/Responses 的 `json_schema` 要求 `name`），Chat/Responses outbound 必须原样透传该 name。
- `systemInstruction.parts` 只取非 `thought:true` 文本，并用 `\n` 连接；role `model` 转 assistant，缺省 user。
- Text part 支持；`thought:true` text 同步写入 `reasoning_content` 与 `reasoning`，`thoughtSignature` 必须通过 `encode_signature(Gemini, ...)` 保存到 `reasoning_signature`。
- `inlineData` / `fileData` 图片进入 image URL；document 的 inline/file data 进入 `DocumentUrl` 基础映射。video/audio、`responseModalities`、`topK`、logprobs、`safetySettings`、`cachedContent`、`imageConfig` 不承载。
- `functionCall` 转 tool call，缺 id 时 request/response/SSE 共用带 `gemini_synth_` 前缀的 UUID；不能用 part 下标生成跨轮可重复的身份。原生 ID 保留，签名仍存入 per-tool metadata，转回 Gemini 时恢复到同一个 functionCall part，不能移动到错误 tool。
- `functionResponse` 转 tool message，显式 ID 优先占用对应调用；无 ID 的同名结果按当前请求内的未完成调用顺序逐个消费，不能使用 `name -> last_id` 或重复借用已完成调用。原生 ID 与匿名结果混合时也须先保留显式配对。
- Function declarations 支持，schema type 要递归小写化；Google native tools `googleSearch`、`codeExecution`、`urlContext` 要保留。
- `toolConfig.functionCallingConfig.allowedFunctionNames` 只有在 `mode:"ANY"` 下生效：单个 allowed 转 named，多个 allowed 转 required；`AUTO` 即 auto，`NONE` 即 none。
- Response 支持 prompt block refusal、所有 candidates -> choices、text、thought text、functionCall、finish reason、usage thought tokens。
- Gemini stream 累计文本按前缀差值输出；thought part 和 functionCall part 的 `thoughtSignature` 按 provider-local marker 生命周期保留，转非 Gemini target 时不泄漏。runtime forced SSE 聚合复用同一语义：按 `thought` 分别累计可见/推理文本，新快照严格更长且以已累计文本为前缀时只取新增后缀，否则把整段视为新快照并重置累计；连续同 thought 文本合并到最后一个同类 text part 并更新签名，`functionCall` 仅在非空原生 ID 相同时合并 args 对象；回归 `gemini_sse_aggregate_cumulative_text_appends_only_new_suffix`。
- 任意非 Gemini → Gemini 路由（Anthropic Messages / OpenAI Chat / OpenAI Responses）的 Gemini 响应工具参数整流使用 request-scoped `gemini_tool_schema_hints`：非流 `gemini_response_to_llm_with_hints()` 与流式 `SourceStreamState.gemini_tool_schema_hints` 共用 `rectify_gemini_tool_call_args()`。hint 或 args/expected_keys 为空、args 非 object 时不处理；期望键含 `skill` 且缺 `skill` 时把 `name` 改名为 `skill`；期望键不含 `parameters` 时，从 `parameters` object 抽出 args 缺失的期望键（单元素数组解包为标量），至少抽到一个时插入并删除 `parameters`；若仍有 required key 缺失、非期望键恰好只有一个，则把该键改名为首个缺失 required key（`expected_keys.len()==1 && args.len()==1` 时改为唯一 expected key）；否则保持原参数。无 hints 或非 Gemini target 上下文时 args 字节不变。回归 `gemini_tool_call_args_are_rectified_in_non_stream_response`、`gemini_tool_call_args_are_rectified_in_stream_response`、`gemini_tool_call_args_are_rectified_for_chat_and_responses_sources`、`gemini_tool_call_args_are_rectified_in_stream_for_chat_and_responses_sources`。

### 05 LLM -> OpenAI Chat

- 入口：`openai/chat.rs::llm_request_to_chat`、`llm_response_to_chat`，stream target 为 `OpenAiChat`。
- Request 输出 `model`、`messages`、token 字段、采样参数、penalty、`seed`、`service_tier`、logprobs、`user`、`logit_bias`、`verbosity`、`reasoning_effort`、`stream` / `stream_options`、`stop`、`tool_choice`、`tools`、`parallel_tool_calls`、`response_format`、`prompt_cache_key`、`extra_body`；`metadata` 只在来源也是 OpenAI Chat/Responses 时作为 OpenAI 原生字段透传，Anthropic `metadata.user_id` 和任意自定义 metadata 只用于转回 Anthropic，不能泄漏到 OpenAI 目标。
- Token 字段按当前兼容策略处理：o-series/GPT-5 类模型输出 `max_completion_tokens`，其他模型输出 `max_tokens`。
- system/user/assistant/tool roles 都可输出；`developer` role 在 `llm_message_to_chat` 规范化为 `system` 输出——Codex (Responses) 用 `developer` 承载开发者指令，但第三方 OpenAI 兼容 chat 接口（kimi/deepseek/qwen/glm 等）只认 `system`，透传 `developer` 会被上游判为格式不兼容。content 支持 text 和 `image_url`，不承载 video/audio。inbound 仍保留 `developer` 不动，让 LLM 中间格式支持该 role，由各 outbound 自行规范化。
- `reasoning_content` 在纯 transformer 出站中仍作为默认互通字段输出；provider/channel 级 `ReasoningField` 最终改写由 Gateway runtime outbound adapter 根据 `ProviderGatewayMeta.reasoningField` 执行，不要把 provider meta 依赖下沉到本模块。
- Function tools 支持；Responses custom tool 兼容扩展会为 roundtrip 保留，但严格 OpenAI Chat provider 可能不接受该扩展。
- 无最终 tools 时清理 `tool_choice` / `parallel_tool_calls` 属于 Gateway runtime outbound adapter 兼容，不属于纯协议结构转换。
- Response 输出所有 choices、message、finish_reason、usage。
- Chat SSE finish chunk 必须包含 `delta:{}`，并用 `[DONE]` 结束；纯 signature chunk 必须跳过，不能输出空 content/tool chunk 或泄漏 provider-private signature。
- 不承载 `store`、`safety_identifier`、modalities、audio/video。

### 06 LLM -> OpenAI Responses

- 入口：`openai/responses/mod.rs::llm_request_to_responses`、`llm_response_to_responses`，stream target 为 `OpenAiResponses`。
- Request 输出 `model`、`input`、`instructions`、`max_output_tokens`、temperature、`top_p`、penalty、`service_tier`、`top_logprobs`、`user`、`reasoning.effort`、`stream`、`tool_choice`、`tools`、`parallel_tool_calls`、`text.format` / verbosity、`prompt_cache_key`、`extra_body`；`metadata` 只在来源也是 OpenAI Chat/Responses 时作为 OpenAI 原生字段透传，Anthropic `metadata.user_id` 和任意自定义 metadata 只用于转回 Anthropic，不能泄漏到 Responses target。**Responses 请求没有 `stop` 字段**：IR 的 `stop` 保留给其他 target，Responses outbound 绝不写 `stop`；源请求 stop 非空时由 `shared/lossy.rs` 报告该字段会被丢弃。回归 `responses_target_never_writes_stop_for_any_source`。
- `input` 当前统一输出 array，不保留 AxonHub 的 single string input optimization。
- system/developer 按 `InstructionPlacement` 汇总为 `instructions`：`MergeToHead` 全部汇总；`PreserveOrder` 只汇总前导连续块，块之后的降级为 `user` 并按其原 index 留在 `input`（若穿插在 `assistant(tool_calls)` 与其 `tool` 结果批次之间，则延后至该工具批次结束后再插入，避免打断严格工具配对，对齐 cc-switch `0afb1f26d`），不能提进 `instructions`（前缀缓存，见「JSON 请求转换细节」）；user/assistant text/image/refusal/annotations 输出为 message content。
- Assistant reasoning 输出为 reasoning item；function/custom tool call 与 output 都支持，custom output 通过当前 request 内 call id 判断 item type。
- 无最终 tools 时清理 `tool_choice` / `parallel_tool_calls` 属于 Gateway runtime outbound adapter 兼容，不属于纯协议结构转换。
- Tool call item 必须输出 `status:"completed"`。Responses `function_call.id` 是 item id，必须使用 `fc*` 形态；custom tool item id 必须使用 `ctc*` 形态；原始工具调用 id 保留在 `call_id`，不要把 Anthropic/Chat 的 `call_*` 直接写进 Responses item `id`。
- Response 输出 reasoning、message、refusal、tool calls、usage、status、`created_at`、`previous_response_id`。
- 非流 Responses `status: "cancelled"` / `"canceled"` 必须映射为 LLM `finish_reason: "cancelled"`；LLM `finish_reason: "cancelled"` / `"canceled"` 反向输出 Responses canonical `status: "canceled"`，不能退化为 `completed`。`incomplete` / `length` 和 `failed` / `error` 映射保持独立。
- `response_format` json_schema wrapper 与 Responses `text.format` 双向转换。
- Strict schema normalize 不在当前实现中自动补 `additionalProperties:false` / required；只透传 schema。
- Responses SSE 覆盖 text、reasoning、function tool、custom tool、finish，事件序列比 AxonHub 简化但要保证客户端关键事件和完成幂等。
- Source stream 一旦识别到 JSON/SSE error、transport failure 或 source parser error，必须进入 error terminal gate；后续 source block 和 EOF synthetic finish 都不能再生成正常 stop/completed/finish。
- Responses target SSE 是 output item 状态机，不是独立 delta 列表。参考 AxonHub `responsesInboundStream` 与 reference fixture：`response.created` 后应有 `response.in_progress`；文本 delta 前必须先发 `response.output_item.added` 的 `message` item，再发 `response.content_part.added` 的 `output_text` part；`response.output_text.delta.item_id` 必须指向 message item id，不能用 response id。reasoning、message、tool call 首次出现时都必须分配唯一递增 `output_index`；从 reasoning 切到 message、从 message 切到 tool call 前必须先补对应的 done 事件，finish 时也要补齐未关闭 item，并让 `response.completed.response.output` 包含最终 output items。
- Source stream 的终止字段只有非空字符串才表示终止；DeepSeek 等 OpenAI Chat 兼容接口可能在非最终 chunk 返回 `finish_reason:""`，Gemini 也可能出现空 `finishReason`。空字符串必须按“未完成”处理，不能触发 Responses target 的 `response.output_text.done`、`response.function_call_arguments.done` 或 `response.output_item.done`，否则后续 delta 会落在已关闭 item 之后，Codex UI 会显示零碎/重复记录。真实回归 fixture 保存在 `fixtures/live_provider/openai_chat/deepseek-context7-empty-finish-gw-47760-1783004708389088-14.stream.jsonl`，只保留脱敏后的 provider 行为。
- Responses target 的显式 token 上限终态（`length` / `max_tokens` / `model_context_window_exceeded`）出站发标准 `event: response.incomplete` + `status=incomplete` + `incomplete_details`，并按“参数是否仍可执行”收尾：function 参数需为合法 JSON（空参数视为无参完整）；Codex 包装态 custom 工具（`is_custom_tool_chat_name`，线上形态 `{"input": string}`）需为含字符串 `input` 字段的 JSON object（`{}` 判不完整）；直接态 `responses_custom_tool`（原始自由文本）仅要求 `!arguments.trim().is_empty()`；`tool_search` 必须有非空 `query`。不完整工具不发 `response.function_call_arguments.done` / `response.custom_tool_call_input.done` / `response.output_item.done`，只在终态 output 中保留 `status=incomplete`。此规则不得取代 EOF 截断的未闭合 block 判定（`responses_truncated_tool_indices`）；回归 `anthropic_explicit_max_tokens_keeps_complete_function_tool_and_suppresses_partial_one`、`anthropic_explicit_max_tokens_marks_partial_tool_search_incomplete`、`anthropic_explicit_max_tokens_marks_partial_custom_tool_incomplete`、`chat_wrapped_custom_tool_requires_the_input_field_at_an_explicit_token_limit`、`chat_direct_custom_tool_free_text_stays_complete_at_an_explicit_token_limit`。
- Anthropic source stream 的 `message_delta` 可能承载 usage；只有 `delta.stop_reason` 为非空字符串时才表示终止。usage-only `message_delta` 只能暂存 usage，不能关闭 target output item；等 `message_stop` 或后续明确 finish 再完成响应。此处要对齐 AxonHub `anthropic/outbound_stream.go`：先 merge usage，`StopReason != nil` 时才输出 LLM finish。
- Anthropic 输入/缓存 usage 以 `message_start` 为准，并叠加上游修正：起始字段缺失、`null` 或数值零时视为占位，允许后续合法非零整数快照更新，最终快照胜出（部分上游在最终 `message_delta` 才报告输入量）；起始为正数时，若 `message_delta` 报告更小的正数 `input_tokens`，按修正值采纳，并同步采纳同一 usage 块的缓存计数，避免 fresh 与 cached 跨快照混用（对齐 cc-switch `from_claude_stream_events`）。修正按整块原子处理：更大的陈旧输入使整块（含缓存计数）被丢弃，`input_tokens: 0` 视为占位（全缓存轮次）而非陈旧块；已修正后再收到相同输入仍采纳其最终缓存计数。修正块的缓存计数只接受非负整数（显式 `0` 会清空起始估算），`cache_creation` 只接受对象；`null`、负数、字符串等非法值一律不生效，不会把合法起始值清零。delta 省略缓存字段时保留起始缓存值；不累加同一轮快照、不推测缓存、不改变输出/工具/终态规则。回归：`anthropic_zero_start_usage_accepts_final_counts_without_changing_content`（三个非 identity target）、`anthropic_final_usage_snapshot_wins_across_multiple_deltas`、`anthropic_smaller_delta_input_corrects_context_estimate`、`anthropic_corrected_delta_input_keeps_start_cache_when_delta_omits_it`、`anthropic_corrected_delta_input_ignores_illegal_cache_values`、`anthropic_corrected_delta_adopts_explicit_zero_cache_count`、`anthropic_stale_delta_block_does_not_overwrite_corrected_cache`、`anthropic_repeated_corrected_input_adopts_final_cache_counters`、`anthropic_uncorrected_equal_delta_input_keeps_start_counts`，以及 `usage_http::anthropic_final_usage_survives_http_conversion_and_sqlite_without_body_logging` / `usage_http::anthropic_smaller_delta_input_replaces_context_estimate_in_sqlite`（真实 HTTP 转换 + SQLite）。
- Anthropic source stream 的 `ping` 是协议控制事件，转任何 target 都必须过滤。`content_block_stop` 通常也只关闭 block，不生成文本、工具或 finish；但当 tool block 在 `content_block_start.input` 已携带完整对象（有些 Anthropic 兼容 provider 不发送 `partial_json`），或整个 block 没有任何参数 delta 时，必须在 stop 时生成一次 `ToolCall`（空参数也要发），否则 Responses/Chat/Gemini 客户端会永久丢失该调用。已通过 `partial_json` 增量转发的工具在 stop 时不得重复发送参数；`content_block_start` 自带完整 input 后到达的 delta 必须忽略。`message_delta` 带 stop_reason、`message_stop` 或 EOF 截断时按同一规则补发未关闭的 complete-start/零参数 tool block，保证 done item 位于 `response.completed` 之前；已有 delta 的工具继续由 target writer 的 finish flush 处理。目标 Anthropic 由自身 writer 负责重新生成合法 block stop。
- `encrypted_content` 从 `reasoning_signature` 中仅按 OpenAI Responses provider marker/heuristic 还原；允许 encrypted-only reasoning item，summary 为空时仍输出 reasoning item。
- `include`、`max_tool_calls`、`prompt_cache_retention`、`truncation` 只保留显式入站或 `extra_body` 中的 top-level 字段，不由转换器主动添加。
- 不承载 `store`、`safety_identifier`、`stream_options.include_obfuscation`、独立 `/responses/compact` 端点、image generation。

### 07 LLM -> Anthropic Claude Messages

- 入口：`anthropic/outbound.rs::llm_request_to_anthropic`、`llm_response_to_anthropic`，stream target 为 `AnthropicMessages`。
- Request 输出 `model`、`messages`、`system`、`max_tokens`、`thinking`、temperature、`top_p`、`stream`、`stop_sequences`、`tool_choice`、`tools`。
- `max_tokens` 缺失时默认输出 `32000`（对齐当前 Claude 4.x/5.x 长输出需求），避免 Anthropic target 缺必填字段。
- `tool.strict` 保持不对称约束：Anthropic 入站解析 `tool.strict` 供 OpenAI 目标使用，且 Anthropic→Responses 在 `strict` 缺省时显式输出 `"strict": false`（Responses 默认省略即 `true` 会拒收可选参数）；**Anthropic 出站绝不写 `strict`**（兼容端点会 400）。
- `StreamKernel` 使用 `sse.rs::SseBuffer` 零拷贝分帧（按块压缩、长分片尾端续扫），避免大流 O(N^2) 搬移，同时保持 LF/CRLF 最早分隔符（F-8）不变量；`push_chunk` 排空完整事件后按 `SseBuffer::pending_bytes()` 检查未完成事件，超过 `MAX_SSE_EVENT_BYTES`（64 MiB）即清空缓冲并以目标协议错误事件终止，单个事件绝不能无限增长。runtime 的 SSE 包装器（late-args、xAI namespace、Copilot Responses 稳定 item id、Grok Responses 必需字段/sequence、Anthropic model 回写、pipeline 反向）使用同一上限，超限错误排在已解析事件之后并以各自 `Err(String)` 形态终止；非 identity `Content-Encoding` 的流跳过这些文本包装器、首块语义探测与 writer 终止检测，需要跨协议转换时由 runtime 在首块前 fail-closed，聚合路径由 runtime 先解压。
- 该 writer 只接 `MergeToHead`：source 为 Anthropic Messages 时协议相同、走直通不进入本 writer，因此 system/developer 默认汇总进顶层 `system`（顺序保留、空行连接）。**例外**：整段恰为独立 XML 块的原位 developer notice（`shared/system_messages.rs::is_in_place_developer_notice`：`<command_sessions>…</command_sessions>` 后台命令状态快照与 `<current_time_reminder>…</current_time_reminder>` 时间提示；两者都经 `is_whole_xml_tag_block` 要求整段匹配且正文不含对应 `tag_end`）即使在 `MergeToHead` 下也不并入 `system`；`standalone_in_place_developer_notice` 仅允许单一非空文本块，排除多段/媒体/混合指令。`place_anthropic_in_place_developer_notice` 在前一条是 `tool_result`（字符串 content 以空行追加，Anthropic 数组 content 追加 `{"type":"text","text":...}` 块）时追加到其末尾，否则原位输出为 `user` 文本消息；若处于会话最前（前面无消息）、紧跟带 `tool_use` 的 `assistant`（不拆开调用与结果）或与其它指令混合，则回退并入 `system`，避免逐轮改写缓存前缀（cc-switch `dfc189fd8` Refs #10394、`b29d60af5` #10649）。回归：`responses_to_anthropic_keeps_command_sessions_snapshots_out_of_system_prompt`、`responses_to_anthropic_keeps_current_time_reminders_out_of_system_prompt`、`responses_to_anthropic_hoists_mixed_or_leading_command_sessions_into_system`、`responses_to_anthropic_hoists_mixed_or_leading_current_time_reminder_into_system`。
- `metadata["user_id"]` 要输出到 Anthropic `metadata.user_id`。
- 无最终 tools 时清理 `tool_choice` 属于 Gateway runtime outbound adapter 兼容，不属于纯协议结构转换。
- URL/header/auth/Bedrock/Vertex/LongCat 平台差异不在本模块，由 Gateway runtime target protocol/header/auth 决策负责。
- `ReasoningEffort` 的写法按模型分代（issue #437）：`shared/thinking_config.rs::anthropic_thinking_plan` 用**旧模型白名单**（`LEGACY_THINKING_BUDGET_MODEL_MARKERS`，即 4.5 及更早）决定是否写旧式 `thinking.type=enabled` + `budget_tokens`；**模型名含 `claude`（`is_claude_model_id`）且不在白名单里的（含未来新模型）一律按 adaptive 处理**，写 `thinking.type=adaptive` + `display=summarized` + `output_config.effort`。**模型名不含 `claude` 时保持旧式 budget**——DeepSeek/GLM/Kimi/MiMo 的 `/anthropic` 兼容端点是旧版 Messages API 的模仿实现，不能套 Claude 分代规则。`none` 在 adaptive 模型上不能写 `disabled`（5.x 会 400），改为只写 `output_config.effort=low` 并省略 `thinking`（`EffortOnly`）；`xhigh` 在 4.6 上降级为 `high`，`minimal` 收敛为 `low`。`persistent`（Codex 长任务档，Responses 来源 `disabled` 归一而来或任意来源字面值）按目标最强档处理：legacy/非 Claude 走最大 budget（与 `max` 同档），adaptive 写 `max`、4.6 系写 `high`；`strongest_anthropic_effort(model)` 提供同一结果供 runtime 归一恒等 Anthropic 直通里的字面 `persistent`。只要最终 `thinking_plan` 启用思考（`Budget`/`Adaptive`），Anthropic 出站必须剥离 `temperature` / `top_p`（`Disabled`/`EffortOnly` 保留）；无签名 reasoning 剥离与无签名工具历史关闭 thinking 的降级门控也仅对 Claude 模型（`is_claude_model_id`）生效，非 Claude `/anthropic` 端点保留无签名 `thinking` 块且在工具续轮继续开启 thinking，且绝不把 `EffortOnly` 改写为 `Disabled`。新增模型时不需要改这段代码，只有「发现某个新模型其实仍只接受旧 budget」才往白名单里加。
- user/assistant text、image data URL -> base64 source、普通 image URL -> URL source 都支持。
- Tool call 转 `tool_use`；tool result messages 聚合为 user `tool_result`，同一 Anthropic 原始 user message 的 tool_result + 后续文本可根据 message index 合并；出站还会合并相邻同 role 消息（`user` 保持 `tool_result` 在文本/图片前、`assistant` 保持 `thinking`/`redacted_thinking` 在前）并裁剪末尾 assistant 文本块的尾随空白。
- `is_error` 和 tool_result `cache_control` 支持；tool arguments 必须走 `tool_arguments_value()`：标准 JSON 解析成功则输出对象/数组；标准 JSON 失败后先走 `json5`，再走轻量 repair（注释、trailing comma、单引号字符串、bare object key 等）；仍无法解析时保留原始字符串，不能再 fallback 成 `{}` 吞掉工具参数。
- Responses source 转 Anthropic 时不再按 `tools` / carrier 门控：`convert_request_value_with_context` 始终构造 Codex context 并调用 `rewrite_responses_request_for_anthropic_context`（`tools: []` 且无 search/carrier 时 context 为空但仍改写历史，不写 `request.tools`、`ConversionContext.codex_tool_context` 为 `None`），历史 `custom_tool_call` / `custom_tool_call_output` 改写为携带 `{"input": ...}` 的 function call、namespace 工具名展平、超过 64 字符工具名消歧。Anthropic outbound `tool_call_to_anthropic` 对 `TOOL_TYPE_RESPONSES_CUSTOM_TOOL` 或携带 `response_custom_tool_call` 的 tool call 直接把原始文本输入输出为 `{"input": raw}` 对象，避免 `apply_patch` 等纯文本输入触发 Anthropic `Input should be a valid dictionary` 400；legacy `/responses/compact` 转 Anthropic 走同一 outbound 包装。普通 function call 仍只走 `tool_arguments_value` 的解析/修复/原始字符串回退语义。回归：`responses_to_anthropic_empty_tools_wraps_custom_tool_call_input_as_object`、`responses_to_anthropic_empty_tools_keeps_namespace_and_long_tool_names`、`responses_to_anthropic_declared_custom_tool_does_not_double_wrap_input`、`responses_compact_to_anthropic_wraps_custom_tool_call_input_as_object`、`tool_call_to_anthropic_wraps_responses_custom_tool_input_as_object`、`responses_to_anthropic_empty_tools_wraps_custom_tool_call_as_object`、`an_anthropic_target_compacts_history_containing_custom_tool_call`。
- `redacted_thinking` 仅在来源为 Anthropic provider-local 数据时输出；Anthropic native/server tool 原始 block 仅在 provider-local JSON roundtrip 中输出，转非 Anthropic target 时走 lossy 策略。
- `thinking.signature` 仅从 Anthropic marker/heuristic 还原，不生成 fake signature，也不能把 Gemini/OpenAI 私有签名写入 Anthropic signature。
- Response 输出 thinking/text/image/tool_use、stop reason、usage。
- Anthropic target SSE 必须保证 `content_block_start`、delta、`content_block_stop` 顺序完整，并保证 finish 幂等。
- 跨协议转 Anthropic Messages 的 SSE 中，`kernel.rs::convert_sse_stream_with_context`（`push_stream_output` / `drain_held_stream_output`）暂存并延迟 `event: content_block_stop` 直到下一非 stop 帧到达再按原顺序一起写出，流错误或 EOF 时排空残留 stop，使最后一个 block 的 stop 紧邻携带真实 usage 的 `message_delta`，避免 Claude Code 转录落盘为 0 usage；更早的 block stop 仍随下一个 block 帧及时排出，非 Anthropic target 不延迟（cc-switch `33c4b65e6`，#10284）。回归 `anthropic_sse_holds_last_block_stop_until_usage_message_delta`。

### 08 LLM -> Gemini Native

- 入口：`gemini/mod.rs::llm_request_to_gemini`、`llm_response_to_gemini`，stream target 为 `GeminiNative`。
- Request 输出 `contents`、`systemInstruction`、`generationConfig`、`toolConfig`、`tools`。
- `max_tokens` / `max_completion_tokens`、temperature、`top_p`、presence/frequency penalty、`seed`、`stopSequences` 支持。`stopSequences` 超过 5 个时只输出前 5 个（Gemini 上限），并由 lossy 检测报告超出数量。
- `reasoning_effort` 输出 `thinkingConfig`，支持 none/minimal/low/medium/high/xhigh/max/persistent（`persistent` 经 `reasoning_effort_to_budget_tokens` 取最大 budget），并通过 `shared/thinking_config.rs` 做 effort ↔ budget 映射；模型名按 `gemini-<major>[.<minor>]-<family>` 数字版本解析（lowercase 最后一个 `/` 片段、strict 数字解析，失败则不发 thinkingConfig），不再靠字符串前缀猜代际。能力矩阵（`gemini_thinking_control()` / `gemini_3_thinking_level()`）：
  - 非聊天型号的 `-` 分段含 `image` / `tts` / `live` / `audio` / `transcribe` / `translate` / `embedding` / `imagen`，以及自身带 thinking 档位后缀的 relay alias（`-minimal` / `-low` / `-medium` / `-high` / `-xhigh` / `-max` / `-none` / `-off` / `-nothinking` / `-no-thinking`）完全跳过 `thinkingConfig`。
  - 数字 major >= 3（含 `gemini-3.8-flash`、`gemini-4-argon`、`gemini-4-neon`、`gemini-10` 等未来版本）输出 `thinkingLevel`、不输出 `thinkingBudget`：`minimal` 仅允许 `flash-lite*` 或 (3,0)/(3,6) 的 `flash*`；`medium` 仅被 3.0 `pro*` 拒绝（此时降为 `high`）；其它 3.x 均可用；`xhigh` 仅允许 major >= 4 且 family 以 `neon`/`hydrogen` 开头（其余模型降为 `high`）。映射：`none`/`off`/`disabled`/`minimal`/`min` → `minimal`（不允许则 `low`）；`low` → `low`；`medium` → `medium`（不允许则 `high`）；`xhigh`/`extra_high` → `xhigh`（不允许则 `high`）；`high`/`max`/`ultra`/`persistent` → `high`（`includeThoughts=true`）；无显式 effort 时按 budget 回退：`<=0` → `minimal`/`low`，`<=4096` → `low`，`<=10240` → `medium`/`high`，`>10240` → `high`。
  - Gemini 2.5：`pro*` 输出 budget 模式（关闭思考时 `off=128`，不得发 0），`flash*` 输出 budget 模式（关闭时 `off=0`）；`persistent` 取最大 budget 并受 24576/`off` 约束；其它版本或 family（如 `gemini-2.0-*`、`gemma-*`、`gemini-pro`、`gemini-exp-*`）不发 `thinkingConfig`。同一数字 major >= 3 判定还用于 `supports_multimodal_function_response`（Gemini 3+ tool-result media 嵌套在 `functionResponse.parts`）。
  - 回归：`gemini_thinking_config_capability_matrix_and_newer_versions`、`gemini_thinking_config_per_generation_rules_and_level_suffix_skip`、`gemini_4_neon_and_hydrogen_accept_xhigh_while_other_models_downgrade`。
- `thoughtSignature` 仅从 Gemini marker/heuristic 或 per-tool metadata 还原；当 Gemini target 存在 reasoning thought 或 functionCall 但没有有效 Gemini signature 时，按 AxonHub 兼容策略补 `DEFAULT_GEMINI_THOUGHT_SIGNATURE` 到第一条适用 thought/functionCall part。不能把 Anthropic/OpenAI 私有签名写入 Gemini `thoughtSignature`。
- 默认 Gemini signature 是兼容占位，不代表真实签名绑定。runtime/隐私层需要区分它时，必须复用此模块导出的同一常量，不能复制字符串或把任意 signature 都视为可改写；策略和原值映射仍留在 runtime。
- `response_format` json_schema/json_object 输出 `responseMimeType` / `responseJsonSchema`；不要把完整 JSON Schema 写到 Gemini SDK 旧 `responseSchema` 字段。
- system/developer 输出 `systemInstruction`；user/assistant/tool role 映射。仅含 system/developer（以及只转成 systemInstruction 的内容）的请求必须 fail closed 返回转换错误，不能给上游发送空 `contents`（AxonHub 8cda48f7）；该检查在 `GeminiOutbound::request_from_llm`，不改 `llm_request_to_gemini` 签名。
- system/developer 命中 `instruction_hoist_plan` 且为独立原位 developer notice（`standalone_in_place_developer_notice` 匹配 `<command_sessions>` 或 `<current_time_reminder>`，经 `shared/system_messages.rs::is_in_place_developer_notice`）时不写入 `systemInstruction`：若刚收到工具结果（`!pending_tool_results.is_empty()`），先 `append_gemini_tool_result_batch` 把该批 `functionResponse` 冲刷为新的 user turn，再追加一条全新的 `{"role":"user","parts":[{"text": notice}]}`（绝不改写已发出的旧 user turn 字节）；若 `pending_tool_results` 为空且 `contents` 非空，直接追加新的 user turn；若紧跟在尚无结果的 `functionCall` 之后（`awaiting_tool_responses && pending_tool_results.is_empty()`）或位于会话最前（`contents` 为空），回退写入 `systemInstruction`（不拆开 `functionCall`/`functionResponse`，也不产生空历史）。回归 `responses_to_gemini_keeps_in_place_developer_notices_out_of_system_instruction`。
- Text 和 reasoning thought text 支持；image data URL -> `inlineData`，普通 image URL -> `fileData.fileUri`，document data URL / regular URL -> `inlineData` / `fileData`。远程 image URL 剥离 `scheme://authority` 后仅按最后一段 path 扩展名补 `fileData.mimeType`（png/jpeg/gif/webp/bmp/svg/avif/heic/heif），避免域名或父目录中的点误匹配；推断不出时省略字段，不写空字符串或猜测（AxonHub 833853eb/cbe84256）。
- assistant `message.refusal` 非空时追加 `{"text": refusal}` part；refusal-only 消息不得输出空 `parts` 数组。
- video/audio、modalities、`imageConfig`、`safetySettings`、`topK`、logprobs、`responseLogprobs` 不承载。
- Tool call 输出 `functionCall`，其 `args` 必须是 JSON object（`google.protobuf.Struct`）：普通工具解析结果为 object 时原样输出，字符串包成 `{"input": text}`，数组/标量包成 `{"value": value}`；Responses custom tool 的原始文本包成 `{"input": raw}`，空参数输出 `{}`。tool result 输出 `functionResponse`，并可根据前序 tool call id 找 name。连续 IR tool messages 必须归为同一个 user content，Gemini 2.x marker/inline media 与 Gemini 3.x nested media 保持各自结果的归属。
- 本地合成 ID 不发回 Gemini；移除前按调用顺序排列整批结果，避免同名工具逆序完成时交换结果。普通 Gemini 原生 ID 保留且不重排结果。Vertex 移除全部 ID 的 provider 决策及等价排序属于 runtime，不能把 provider 配置下沉本模块。
- Function declarations、`parameters` / `parametersJsonSchema` 双路径和 Google native tools 支持；tool choice `NONE` / `ANY` / `allowedFunctionNames` 支持（其中 `ToolChoice::AllowedTools` 在 Gemini `mode == "ANY"` 时也提取 function 名称写入 `allowedFunctionNames`，兼容 Chat 嵌套与 Responses 扁平 selector，AxonHub `81029467`）。转 Gemini target 时先对非对象/缺失根 schema 兜底 `{"type":"object","properties":{}}`，并在**判定 `parameters` / `parametersJsonSchema` 之前**递归清理非法 `required`（`sanitize_schema_required_null_recursive`）以及仅位于 schema 位置的 `$schema`/`$id`（`properties` 的值、`patternProperties`、`$defs`、`definitions`、`dependentSchemas`、`dependencies`、`items`、`prefixItems`、`allOf`/`anyOf`/`oneOf`、`not`/`if`/`then`/`else`、`additionalProperties` 等，不得进入 `default`/`examples`/`const`/`enum` 等数据值）。若根 schema 含 `anyOf`/`oneOf`/`$ref`（根 union/ref）或其它 legacy 不支持的形态（`type` 非字符串、enum 非字符串数组、`$ref`/`$defs`/`additionalProperties`/`oneOf`/`const`/未知键），走 `parametersJsonSchema` 且**不**对根 union/ref 强补 `type:"object"` + `properties:{}`；仅在非根 union/ref 的普通 schema 上确保根 `type:"object"` 与 `properties:{}` 并写 `parameters`。Responses custom tool（无 `function`）必须合成同名 function declaration，参数固定为 `{"type":"object","properties":{"input":{"type":"string"}},"required":["input"]}`，使 `tool_choice` 的 `allowedFunctionNames` 指向已声明工具；已有 `function` 的 Chat 兼容 custom tool 不重复合成。
- `tool.function.strict == true` 时请求级 `functionCallingConfig.mode` 提升为 `VALIDATED`：无 `toolConfig` 时新建 `{"functionCallingConfig":{"mode":"VALIDATED"}}`，已有 `AUTO` 改为 `VALIDATED`，显式 `ANY`/`NONE`/具名选择保持不变（AxonHub 81029467）。
- Response 输出所有 choices -> candidates，支持 text/thought/tool call/finish/usage；`finish_reason` 的 `length`/`max_tokens`/`model_context_window_exceeded` 都映射 `MAX_TOKENS`（非流与流式一致）。
- Gemini source stream 显式空字符串 `responseId` 视为 invalid response 并输出目标协议错误事件；缺失 `responseId` 的 usage-only chunk 仍可作为终止兜底处理。
- Gemini target stream 不输出 OpenAI `[DONE]`，通过 Gemini finish chunk 完成；源流没有显式 Start 时 `responseId` 兜底 `gemini_gateway`（`modelVersion` 为空时省略）。非流响应必须在 `responseId` / `modelVersion` 为空或纯空白时省略字段，而不是输出空字符串。回归 `gemini_response_omits_empty_response_id_and_model_version`。
- Gemini `responseSchema` 转 OpenAI 目标时递归归一化为标准 JSON Schema（type 小写、nullable 展开、删除 `propertyOrdering`），并使用稳定 `name: "gemini_response"`；`responseJsonSchema` 本已是标准 JSON Schema，原样保留，不做方言改写。回归 `gemini_response_schema_is_normalized_for_chat_and_responses`、`gemini_response_json_schema_is_kept_as_standard_json_schema`。

## JSON 请求转换细节

- Anthropic `system` 转 OpenAI Chat `system` message，转 Responses `instructions`，转 Gemini `systemInstruction.parts[].text`。
- Anthropic 入站 `system` 如果是 array，要在 request-scoped `transformer_metadata` 中记录 array instructions marker；同一次 IR 出站回 Anthropic 时必须继续输出 array `system`，string system 仍输出 string。这个 marker 只在本次转换内有效，不能期望经 OpenAI Responses JSON 的 `instructions` 字符串再恢复原 Anthropic array shape。
- Claude Code 可能在 Anthropic `system` 开头注入动态 `x-anthropic-billing-header:` 行；转换到非 Anthropic 目标前必须只剥离开头这一个动态 attribution 行，并保留后续稳定 prompt 文本。不要删除非开头位置的同名文本，避免误删用户内容。
- 转 OpenAI Chat target 时，instruction 消息（`system` / `developer`）的位置由 `shared/system_messages.rs::InstructionPlacement` **按转换来源方向**决定，不要在调用点自行拼装规则：
  - `MergeToHead`（非 Anthropic 来源，含同协议直通 body）：**所有** instruction 消息合并到首条 system（`\n\n` 连接）——Codex（Responses 来源）的 `developer` 身份/指令块跨轮稳定，合并既保住"上游只接受单首位 system"的兼容性，也不破坏前缀缓存；cc-switch `transform_codex_chat.rs` 的 `collapse_system_messages_to_head` 就是无条件这样做。缺失文本的 instruction 消息原位保留，纯空白文本仍随消息丢弃（与旧实现一致）。例外：整段正文恰为独立原位 developer notice（`<command_sessions>…</command_sessions>` 快照或 `<current_time_reminder>…</current_time_reminder>` 时间提示，`shared/system_messages.rs::is_in_place_developer_notice`）且仅含单一非空文本块的指令消息不并入首条 system，按 `place_chat_in_place_developer_notice`（由 `standalone_chat_in_place_developer_notice` 识别）原位处理：前一条是 `tool`（字符串 content）时以空行追加到其 content，否则改为 `user` 文本消息；处于会话最前、前一条带非空 `tool_calls`（不拆开调用与结果）或与其它指令混合时回退并入 system（cc-switch `dfc189fd8` Refs #10394、`b29d60af5` #10649）。回归：`responses_to_chat_keeps_command_sessions_snapshots_out_of_system_prompt`、`responses_to_chat_keeps_current_time_reminders_out_of_system_prompt`、`chat_normalize_time_reminders_never_rewrite_the_sent_prefix`、`current_time_reminder_matches_only_a_whole_message`。
  - `PreserveOrder`（Anthropic Messages 来源，即 Claude Code）：只有**前导连续**块合并到首条；块之后的 instruction 消息保持原 index、role 降级成 `user`、内容不动（若恰好穿插在 `assistant(tool_calls)` 与其 `tool` 结果批次之间，Chat、Responses 与 Gemini 目标均延后至该工具批次结束后再插入，避免打断严格工具配对，cc-switch `0afb1f26d`）。Claude Code 每轮在对话尾部追加逐轮变化的 `role:"system"` 提醒（如 `<total_tokens>N tokens left</total_tokens>`），提到首条会让首条每轮变长、上游前缀缓存整段失效（issue #356：命中率 7.7%，同链路 Codex 98.4%）。
  - 门控依据是"来源方向"而不是 CLI 名：Anthropic Messages 在本网关是 Claude Code 的入站协议，也是唯一由客户端在会话中途追加 `system` 注解的协议。cc-switch 同样按方向分裂（Anthropic->Chat 自 `b724f5dd revert(proxy): drop Anthropic system-message hoisting (#3775)` 起不再合并，其 release notes 记录合并期命中率 99%→20%，回归测试 `test_anthropic_to_openai_preserves_mid_conversation_system_in_place` 直接点名 `<total_tokens>`；Responses->Chat 继续无条件合并）；AxonHub 从另一侧得到同一结论（Chat 出站 1:1，Anthropic/Responses 出站照旧合并，另用 `llm/pipeline/cc/system_messages.go` 只对 Claude Code 客户端把前导块之后的 system 原位降级为 `user`）。"cc-switch 也把 Anthropic 的 system 合并到首条"是已过时说法，不要再用作依据。
  - transformer 侧用 `placement_for_api_format(request.api_format)`，runtime 侧用 `placement_for_protocol(conversion_route.source)`（无转换即直通 body：`MergeToHead`）；两边必须复用同一实现，不要各自重新实现。
- OpenAI Responses `instructions` 不一定只是一段字符串；数组形态要按 text parts 合并为 system 文本，不能因为 `as_str()` 失败而丢失 Codex instructions。
- OpenAI Chat `system` 和 `developer` 汇总到 Anthropic `system` 或 Responses `instructions` 时按同一 `InstructionPlacement` 规则处理（见下节「JSON 请求转换细节」）：`MergeToHead` 全部汇总、顺序保留、用空行连接；`PreserveOrder` 只取前导连续块，块之后的 instruction 消息降级为 `user` 留在原位（Responses 在 `input`，Anthropic 走既有 role 映射）。三者共用 `shared/system_messages.rs` 的 `instruction_hoist_plan` / `downgrade_instruction_message`。
- Anthropic target 实际只会收到 `MergeToHead`：`conversion_route()` 只在 source != target 时创建，所以 Anthropic Messages 来源走同协议直通，不会进入 `llm_request_to_anthropic`。
- Anthropic `messages[].content` 支持 string 和 block array；OpenAI/Gemini 转入时统一输出 Anthropic block array。
- 文本映射：
  - Anthropic `text` <-> Chat text / Responses `input_text`、`output_text` / Gemini `parts[].text`。
- 图片/文档映射：
  - Anthropic base64 `image` 转 Chat `image_url` data URL、Responses `input_image`、Gemini `inlineData`。
  - Chat/Responses data URL image 转 Anthropic `image.source`。
  - Gemini `inlineData` 转统一 data URL 媒体内容；当前目标协议出站只保证图片类 data URL 的互通，不实现完整 document/audio/video 生命周期。
- 工具定义映射：
  - Anthropic `tools[].input_schema` <-> Chat `tools[].function.parameters` <-> Responses `tools[].parameters` <-> Gemini `functionDeclarations[].parameters`。
  - Anthropic `BatchTool` 在转 OpenAI/Gemini 时过滤。
  - Responses `custom` tool <-> Chat 兼容扩展 `responses_custom_tool`；不要把它因为带有空 `function` 占位就退化成普通 function tool。
  - Gemini native `googleSearch` / `codeExecution` / `urlContext` 保留为中间模型 Google tools；转回 Gemini 时继续输出对应 native tool object。
  - Gemini SDK 可能给 schema `type` 返回 `OBJECT` / `STRING` 等大写值；入站必须递归归一为小写，避免转 OpenAI/Anthropic 后 schema 不合法。
- 工具选择映射：
  - Anthropic `any` <-> OpenAI/Responses `required`；入站要同时兼容 `{ "type": "any" }` 和字符串 `"any"`，对齐 cc-switch。
  - Anthropic `{type:"tool", name}` <-> Chat `{type:"function", function:{name}}` <-> Responses `{type:"function", name}` <-> Gemini `allowedFunctionNames`。
- 工具调用与工具结果：
  - Responses 同一 turn 的 function/custom call、assistant commentary 与 reasoning 必须归为同一个 IR assistant；文本可在调用前、中、后出现，不能以 assistant 文本为边界再次拆开工具批次（issue #352）。普通调用与 reasoning forward merge 共用归并入口，保留内容且 reasoning 不重复追加。tool output、非 assistant 消息、独立输入、raw-only item 和 compaction 结束 turn；不跨轮归并，也不按工具名去重或重写原始 call_id。
  - Anthropic `tool_use` <-> Chat `tool_calls` / legacy `function_call` <-> Responses `function_call` <-> Gemini `functionCall`。
  - Anthropic `tool_result` <-> Chat `role:"tool"` <-> Responses `function_call_output` <-> Gemini `functionResponse`。
  - Anthropic 单条 user message 内允许多个 `tool_result` 和后续普通 text/image；入站不能在第一个 tool_result 处提前返回，出站应把连续 tool results 合并回同一个 Anthropic user content，保留 `cache_control` / `is_error`。
  - Codex Responses 跨协议转换中，无 `call_id`（缺失/null/空字符串）的 `function_call_output` 若满足 `namespace:"agent"`（任意名称）**或**无 namespace（缺失/null/空字符串）且名称为 Codex bootstrap 项（`create_thread` / `send_message_to_thread` / `automation_update` / `goal_objective` / `codex_apps_*`，AxonHub `88cd5ff5`），则不是工具结果而是不可信 user 上下文：输出明确标记 `[untrusted agent context: not a tool result]`，动态保留 namespace（无 namespace 记 `<none>`）、name（缺失/非字符串记 `<unnamed>`）与正文；字符串逐字保留，结构化 output 以 `content-format: json (serialized text; not native multimodal)` 序列化。非空、空白或非字符串 `call_id`、其它 namespace 以及普通孤儿名仍按普通 tool_result 并继续严格配对校验。先输出已匹配的工具结果，再输出上下文；同协议 Responses 直通不经过该转换。
  - Responses `custom_tool_call` / `custom_tool_call_output` 必须和 Chat 兼容扩展 `responses_custom_tool` 双向保真；同一 request 内用前序 custom call id 判断后续 tool output 类型，不做跨请求影子状态。
  - Codex Responses 转第三方 OpenAI Chat 时，只有请求实际包含 `tool_search`、顶层 namespace、历史 `tool_search_output` 或 `additional_tools` 才启用 cc-switch 风格 request-scoped context：暴露 `tool_search` 为普通 Chat function，把 `namespace` 子工具展平成 `namespace__tool` 名称，并把同请求 custom tool 包装成 `{input:string}` function；Chat 响应和 SSE 必须用同一 context 还原为 Responses `tool_search_call`、带 `namespace` 的 `function_call` 或 `custom_tool_call`。custom-only 请求继续使用通用 Chat 兼容扩展 `responses_custom_tool`。不要只做请求侧展平，否则 Codex 后续工具结果会丢 namespace/type；也不要无条件启用完整 context，否则 custom-only roundtrip 会被静默降级。
  - Codex Responses 转 Anthropic Messages 时始终使用同一完整 context 并无条件改写历史（即使 `tools: []` 也把历史 `custom_tool_call` / `custom_tool_call_output` 包装为 `{"input": ...}`、展平 namespace 并消歧长名称；空 context 时不写 `request.tools`、不返回 `ConversionContext.codex_tool_context`）：function、namespace 内 function/custom、顶层 custom、`tool_search` 及 `tool_search_output` / `additional_tools` 加载的工具都注册；custom 与 search 分别包装为 `{input:string}` 和 `{query,limit?}` function，`ir_tools()` 直接交给 Anthropic outbound。历史 `tool_search_call/output`、`custom_tool_call/output`、带 namespace 的 function/custom call 和具名 `tool_choice` 共用身份映射；返回 JSON/SSE 用同一 context 还原原生 Codex item。执行身份只由注册表决定，不能因为响应工具名恰好叫 `tool_search` 就误分类。显式 server/未知 `execution`、缺失 `call_id` 必须本地报错；缺失 execution 按已核对的 Codex 客户端行为视为 client。carrier 只从顶层 input item 读取，不能把工具结果或业务 JSON 中同形数据当声明。
  - 凡 `Read` 工具调用跨 Anthropic/Responses 边界，都对空字符串 `pages` 参数做窄清理，删除 `pages:""`：Responses `function_call` 还原到 Anthropic `tool_use`（请求历史与非流响应）、Anthropic `tool_use` 还原到 Responses `function_call`（请求历史、非流响应与流式收尾）都要清理。流式 delta 保持原样，只清理最终 `function_call_arguments.done` 和 done item。这是 cc-switch 为 Claude/Codex 工具参数做的兼容，不能扩展成全局空字段删除。
  - Gemini 缺少 functionCall id 时生成带 `gemini_synth_` 前缀的唯一 UUID；转回 Gemini 前按调用顺序排列无原生 ID 的结果，再移除合成 ID，不能把它当成真实上游身份。
  - Gemini `functionResponse.name` 和缺失的 id 通过同一请求里的历史 functionCall 做 best-effort 补全；没有历史时用 id/name fallback。Transformer 不做跨请求影子状态；runtime `GeminiShadowStore` 可在转换前后记录/回放带 `thoughtSignature` 的上一轮 model functionCall。
- Reasoning 映射：
  - Chat `reasoning` / `reasoning_content`、Responses `reasoning.summary[].text`、Anthropic `thinking`、Gemini `thought: true` 文本互转。
  - Anthropic 顶层 `thinking` / `output_config.effort` 转 OpenAI Chat `reasoning_effort` 或 Responses `reasoning.effort`；反向转 Anthropic 时用 `reasoning_effort` 生成 `thinking` 配置，目标模型是 4.6+ 时写 adaptive（见 §07 的分代规则）。`normalize_reasoning_effort` 把 Codex 的 `ultra` 档按大小写不敏感钳到 `max`（cc-switch `transform_codex_anthropic.rs`），legacy/adaptive/`claude-opus-4-6` 与 `max` 完全一致；`persistent` 同样归一为 IR `persistent` 并按 `max` 同档映射（legacy/adaptive/4.6 最强），而 `disabled` 仍是 `none`（仅 Chat/Anthropic 来源语义；Responses 来源 `disabled` 在入站已归一为 `persistent`）。Responses 出站把 IR `persistent` 写成 `reasoning.effort="disabled"`；恒等 Anthropic/Gemini 直通中字面 `persistent` 的 wire 归一（`strongest_anthropic_effort` / `high`）属于 runtime outbound adapter，transformer 只输出目标可接受值。回归 `responses_ultra_reasoning_effort_keeps_anthropic_thinking_across_generations`、`persistent_reasoning_effort_maps_like_max_on_both_generations`、`responses_disabled_and_literal_persistent_efforts_resolve_to_strongest_targets`、`chat_anthropic_and_gemini_persistent_effort_normalizes_to_responses_disabled`。
  - Runtime 的 thinking rectifier 不应在正常转换前删除 `thinking` 或 `output_config.effort`；它只在上游 4xx thinking/signature 兼容错误后重建并重试一次请求。协议转换层继续按 source payload 显式字段做 reasoning 映射。
  - Gemini `generationConfig.thinkingConfig` 转 `reasoning_effort`；反向转 Gemini 时用 `reasoning_effort` 生成 `thinkingConfig`，并保持 `includeThoughts` 与 `thinkingLevel`/budget 语义；`persistent` 输出 3.x `thinkingLevel="high"`、`includeThoughts=true`，2.5 最大 budget。
  - Anthropic `thinking.signature`、Anthropic `redacted_thinking`、Responses `encrypted_content`、Gemini `thoughtSignature` 支持 provider-local 生命周期：同 provider roundtrip 保真，跨 provider 不泄漏、不伪造。
  - Gemini `thoughtSignature` 可存在于 thought text part 或 functionCall part；functionCall signature 必须通过 per-tool metadata 还原到原 tool call，不得挪到第一条 tool call。
  - OpenAI Responses encrypted-only reasoning item 必须保留；没有 summary 文本时也要输出带 `encrypted_content` 的 reasoning item。
- 参数映射：
  - Anthropic `max_tokens` -> Chat `max_tokens` 或 o/GPT-5 系列 `max_completion_tokens`，-> Responses `max_output_tokens`，-> Gemini `generationConfig.maxOutputTokens`。
  - Chat `max_completion_tokens` / `max_tokens` -> Anthropic `max_tokens` / Responses `max_output_tokens`。
  - Responses `max_output_tokens` -> Anthropic `max_tokens` / Chat `max_tokens`。
  - `temperature`、`top_p`、`stream` 按目标协议保留（其中 Anthropic 出站在最终 `thinking_plan` 启用思考时剥离 `temperature`/`top_p`，`Disabled`/`EffortOnly` 照常透传）；stop 在 Anthropic 使用 `stop_sequences`，在 OpenAI Chat 使用 `stop`，在 Gemini 使用 `stopSequences`，**Responses target 不写 `stop`**（协议无此字段，源 stop 非空时由 lossy 检测报告丢弃）。Anthropic `stop_sequences` 永远是数组：Chat/Responses 的字符串 `stop` 由 `shared::stop_to_anthropic_value` 包装成单元素数组，不能把标量 `stop_to_value` 写进 Anthropic body。
  - OpenAI Chat `response_format` 与 Responses `text.format`、Gemini `generationConfig.responseMimeType/responseSchema/responseJsonSchema` 互转；Gemini → OpenAI 系的 `responseSchema` 必须按 §04 归一化并统一使用 `name: "gemini_response"`。Anthropic 目标没有等价 JSON schema 字段，不伪造约束；源协议带 `response_format` / `text.format` / Gemini schema 时，lossy 检测报告该约束被丢弃。Gemini target 的 `stopSequences` 只保留前 5 个，超过时 lossy 检测报告丢弃数量。
  - OpenAI Chat / Responses 支持的请求级 pass-through 字段必须显式接线，至少包括 `parallel_tool_calls`、`prompt_cache_key`、`metadata`、`service_tier`、`frequency_penalty`、`presence_penalty`、`top_logprobs`、`user`、`verbosity`、`logprobs`、`logit_bias`、`seed`。其中 `metadata` 只在 OpenAI source 之间透传；Anthropic `metadata.user_id` 或自定义 metadata 都不等同于 OpenAI `metadata`，不能发往 OpenAI target。
  - `extra_body` 只作为显式字段读写；不要把未知顶层字段自动合并到目标协议 body，避免把 source-only 参数误发给不支持的 provider。
- OpenAI stream request 转 Chat target 时必须补 `stream_options.include_usage=true`，避免流式 usage 丢失。
- **Chat target 的流式写出契约**：任何数据块都必须带非空 `choices`。usage / service_tier 是元数据，随带 `finish_reason` 的终止 choice 块顶层发出（不再单独合成 `choices: []` 的 usage 尾块——Antigravity hub 等严格客户端会因此判定整轮失败）。`tool_calls[].index` 必须按工具首次出现顺序重编号为 `0..n-1`，不能直接透传 source 的 Responses `output_index` / Anthropic `content_block.index`（它们会被 message/reasoning 占位，导致空洞）。回归见 `responses_stream_to_chat_rides_usage_on_finish_choice_and_renumbers_tool_indices` 与 `anthropic_stream_ping_and_content_block_stop_are_filtered_for_chat_target`。
- **Chat target 的延迟终结**：收到没有 usage 的 `Finish` 时不能立即发终止 choice，只暂存 reason / service_tier，等后续真实 usage 尾块或 EOF。暂存 reason 按具体性合并：`tool_calls`、`length` / `max_tokens` / `model_context_window_exceeded` 等具体原因优先于后到的通用 `stop`，不能被覆盖。EOF 必须强制终结一次；已经终结后重复 finish 不再输出。暂存期间遇到 error 只发错误 envelope。任何路径都不得输出空 `choices: []` usage 帧。回归 `gemini_stream_without_usage_delays_chat_finish_until_the_usage_tail`、`gemini_stream_max_tokens_survives_the_usage_tail_on_chat_target`、`gemini_stream_finish_without_usage_still_completes_at_eof_on_chat_target`。
- OpenAI Chat source stream 的 usage 要区分可信最终统计和 provider 占位值：带 `choices` 的普通 delta/finish chunk 如果只携带全零 token usage，应忽略；`choices: []` 的 usage-only chunk 也必须至少有一个正计数才可信（ModelScope 等每帧垫全零/空对象/全 `null` usage），这类占位不能触发 `Finish`，也不能消耗暂存的 finish reason，真实计数仍可在后续 chunk 终结。只有带非零 token 的 usage 才能用于目标协议 completed usage。没有可信 usage 时，OpenAI Responses target 的 `response.completed.response` 不应合成全 0 `usage`。尾随 usage 不限于 `choices: []`：LiteLLM 等兼容中转会发送带非空 `choices`（如 `[{"index":0,"delta":{}}]`、无 `finish_reason`）的最终 usage chunk，必须走同一尾随 usage 路径；finish choice 用 `merge_chat_finish_reason` 合并暂存原因，带可信 usage 立即终结，否则暂存原因等待 usage；无 finish choice 但带可信 usage 时，已有暂存原因则立即终结，否则暂存 `last_chat_usage`（last-wins）并由 `[DONE]`/EOF 的 `finish_chat` 带出。usage 先于 `finish_reason` 时不得提前消费，后到 finish 无 usage 时继续保留到 `[DONE]`/EOF。多 finish chunk 保持具体性优先：`length` / `tool_calls` 不被后到的通用 `stop` 覆盖。单换行把最终 usage chunk 与 `data: [DONE]` 粘成一个 block 时，整块 JSON 解析失败后按 `parse_sse_block.data_lines` 逐行回退（合法多行 JSON 仍走整块解析）。回归见 `chat_zero_usage_only_chunk_does_not_end_anthropic_stream`、`chat_empty_usage_only_chunk_does_not_end_anthropic_stream`、`chat_zero_usage_only_then_eof_preserves_finish_reason_across_targets`、`chat_trailing_usage_with_non_empty_choices_completes_all_targets`、`chat_non_empty_zero_usage_tail_does_not_end_stream`、`chat_later_generic_stop_keeps_specific_finish_reason_across_targets`、`chat_usage_before_finish_survives_done_across_targets`、`openai_chat_sse_aggregate_recovers_data_lines_glued_without_blank_line` 与真实 HTTP/SQLite 的 `usage_http::chat_trailing_usage_with_non_empty_choices_survives_http_and_sqlite`。
- OpenAI Chat usage 的缓存/推理字段兼容多种第三方方言（参考 cc-switch 流式 usage 采集与 #8041 桩 `0` 回退，不推进正式 baseline）：cached tokens 依次回退 `prompt_tokens_details.cached_tokens` → `input_tokens_details.cached_tokens` → 顶层 `cache_read_input_tokens` → 顶层 `cached_tokens` → 顶层 `prompt_cache_hit_tokens`；cache write tokens 依次回退 `prompt_tokens_details.cache_write_tokens` → `input_tokens_details.cache_write_tokens` → `prompt_tokens_details.cache_creation_tokens` → `input_tokens_details.cache_creation_tokens` → 顶层 `cache_creation_input_tokens` → 顶层 `cache_write_tokens`；reasoning tokens 回退 `completion_tokens_details.reasoning_tokens` / `output_tokens_details.reasoning_tokens` → 顶层 `reasoning_tokens`。每一级都要求存在且 `> 0` 才采用，全部为 0 或缺失时仍返回 0，避免靠前字段硬编码 `0` 遮蔽低顺位真值、details 显式 `0` 遮蔽顶层正值。非流 `openai_usage_to_llm` 与流式 `unified_value_to_usage` 必须严格一致。回归 `chat_usage_reads_top_level_cache_and_reasoning_counters_for_anthropic`、`chat_stream_usage_reads_top_level_prompt_cache_hit_tokens`、`chat_usage_stub_zero_cache_fields_fall_back_for_stream_and_json`。
- OpenAI Chat 非流式 response 中 leading `<think>...</think>` / `<thinking>...</thinking>`（大小写不敏感，允许错配开闭标签）会被拆成 reasoning + answer：`split_leading_think_block` 只剥离紧邻标签的 `\r`/`\n`，保留空格/制表符缩进。OpenAI Chat source SSE 也支持 leading `<think>` FSM，`InlineThinkSplitter` 对确认安全的 reasoning 文本立即增量输出，只扣留可能形成闭合标签的短尾及紧邻的 `\r`/`\n`，在 tool call/finish/`[DONE]`/EOF/error 边界 `flush()` 幂等冲刷；同样只剥离 `\r`/`\n`、保留缩进，不应泄漏 `<think>` / `</think>` 到普通文本。回归 `chat_inline_think_block_converts_to_reasoning`、`chat_stream_inline_think_converts_to_responses_reasoning_without_leaking_tags`、`chat_stream_inline_think_emits_safe_reasoning_delta_before_close_and_preserves_indentation`、`split_leading_think_block_tolerates_mismatched_closing_tags_and_preserves_indentation`、`inline_think_splitter_streams_safe_reasoning_and_holds_partial_close`、`inline_think_splitter_flushes_held_prefix_at_boundary`。
- Chat writer 的 `llm_request_to_chat()` 输出前调用 `preserve_invalid_tool_calls_as_text()` 降级畸形 Chat 工具历史：JSON `function.arguments` 是非 object 值（数组/标量/字符串）的 assistant tool call 折叠进 assistant 文本说明并移除对应 tool 结果（tool 结果文本并入同一说明）；合法历史字节不变、函数幂等；若同一 `call_id` 后续存在合法调用，tool 结果归合法调用而不被提前折叠。回归 `chat_preserve_invalid_tool_calls_folds_malformed_history_and_is_idempotent`、`chat_preserve_invalid_tool_calls_reused_call_id_belongs_to_valid_call`、`responses_invalid_tool_arguments_fold_into_chat_text_history`。
- 有损转换检测在 `shared/lossy.rs` 中保持纯函数，只返回 `LossyIssue`；是否默认放过、是否在用户开启 `lossy_rejection_enabled` 后拒绝、是否允许 `X-Allow-Lossy: true` 绕过、是否写 `X-Transformer-Lossy` header 都属于 runtime 策略。当前检测按源协议覆盖 OpenAI Chat、OpenAI Responses、Anthropic Messages、Gemini Native 的明确不可逆字段；Responses 顶层 `web_search` / `web_search_preview` / `image_generation` hosted tool 声明在转 Chat 时会被过滤，不能作为 blocking lossy issue，已经发生的 `web_search_call` / `image_generation_call` item 仍要作为 lossy issue。目标协议侧的新增检测：Responses target 遇到源 stop 非空（Chat/Responses `/stop`、Anthropic `/stop_sequences`、Gemini `/generationConfig/stopSequences`）报告丢弃；Anthropic target 遇到源 response_format（Chat `/response_format`、Responses `/text/format`、Gemini `/generationConfig/responseJsonSchema|responseSchema`）报告约束丢弃；Gemini target 遇到超过 5 个非空 stop sequences 报告超出部分丢弃。空值 / 空数组 / 纯空白不计入。回归 `stop_sequences_are_reported_lossy_for_responses_target`、`missing_empty_or_short_stop_sequences_are_not_lossy_for_responses`、`response_format_is_reported_lossy_for_anthropic_target`、`more_than_five_stop_sequences_are_reported_lossy_for_gemini`。Responses 入站消息 `content[]` 或 `function_call_output.output[]` 中的 `input_audio` 在非 Responses target 下必须报告 lossy issue（identity 不报）。回归 `detects_responses_input_audio_for_non_responses_targets`。新增 source-only 字段、provider-local block、native tool 或媒体类型时，必须同步补 lossy 检测和测试，不能只在转换器里 best-effort 丢弃。

## JSON 响应转换细节

- Anthropic response 转 Chat：
  - `text` 合并为 assistant `message.content`。
  - `thinking` 写入 `reasoning_content`。
  - `tool_use` 写入 `tool_calls`。
  - `stop_reason` 映射为 `finish_reason`：`end_turn/stop_sequence -> stop`，`max_tokens -> length`，`tool_use -> tool_calls`。
- Chat response 转 Anthropic：
  - `reasoning_content` 转 `thinking`。
  - `content` 转 `text`；Chat content part 数组中的 `output_text` part 转 text，`refusal` part 与 message 顶层 `refusal` 也转 text 块（content parts 与顶层 refusal 按序追加，refusal 多段以 `\n` 连接）；`finish_reason` 为 `refusal`/`content_filter` 映射 `stop_reason=refusal`。回归 `chat_output_text_refusal_parts_and_top_level_refusal_become_anthropic_text`。
  - `tool_calls` / `function_call` 转 `tool_use`。
  - 有有效 tool call 且 `finish_reason` 缺失或为空白时推导 `stop_reason=tool_use`；明确 `stop`/`length` 等仍按原值映射（`stop` 带 tool call 仍为 `end_turn`，`length` 为 `max_tokens`），无 tool call 的缺失 finish 为 `end_turn`。回归 `chat_response_missing_or_blank_finish_reason_uses_tool_use_for_anthropic`。
  - 非流 Chat response 若是 ClinePass 信封 `{"data":{"choices":[...]}, ...}`（顶层 `choices` 缺失/`null`/非数组占位）：`chat_response_to_llm` 解析前先经 `shared/messages.rs::unwrap_chat_completion_envelope` 解包，顶层非 `null` 字段覆盖 `data` 内层同名字段，但非数组顶层 `choices` 占位不覆盖内层 `choices`；标准响应不变，解包后转 Anthropic/Responses 同样恢复文本、工具与 usage。回归 `clinepass_chat_envelope_unwraps_for_non_stream_response_conversion`。
- Responses response 转 Anthropic/Chat：
  - `output[].message.content[].output_text` 转文本。
  - `refusal` 作为文本块保留，stop reason 不强行改写，除非 Responses status/finish 信息明确。
  - `annotations` / URL citations 作为 OpenAI message metadata 保留到支持该字段的 Chat target。
  - `function_call` / `custom_tool_call` 转 Anthropic `tool_use` 或 Chat `tool_calls`。
  - `reasoning.summary[].text` 转 Anthropic `thinking` 或 Chat `reasoning_content`。
  - `status=completed` 且有 tool call 时映射为 Anthropic `tool_use` / Chat `tool_calls`；`status=incomplete` 映射为 Anthropic `max_tokens` / Chat `length`。
- Gemini response 转 Anthropic：
  - `promptFeedback.blockReason` 生成 refusal 文本并设置 `stop_reason=refusal`。
  - `candidates[0].content.parts[].text` 转 Anthropic text。
  - `functionCall` 转 Anthropic `tool_use`。
  - `finishReason`：`MAX_TOKENS -> max_tokens`，`SAFETY/RECITATION/SPII/BLOCKLIST/PROHIBITED_CONTENT -> refusal`，有 tool call 时 `tool_use`，其他默认 `end_turn`。
- Anthropic response 转 Gemini：
  - text/tool_use 映射到 Gemini `parts[].text` / `functionCall`。
  - usage 映射到 `usageMetadata`，finish 映射到 Gemini `STOP` / `MAX_TOKENS` / `SAFETY`。
- Usage 映射：
  - OpenAI prompt/input tokens 转 Anthropic `input_tokens`；cached tokens 转 `cache_read_input_tokens`。
  - Anthropic `input_tokens + cache_read_input_tokens + cache_creation_input_tokens` 转 Gemini/OpenAI prompt。
  - Responses `input_tokens_details.cached_tokens` 会从 Anthropic `input_tokens` 中扣出，避免缓存 token 被重复计入非缓存输入。
  - Gemini `promptTokenCount` 扣除 `cachedContentTokenCount` 后写 Anthropic `input_tokens`；`thoughtsTokenCount` 计入统一 `completion_tokens` 和 `reasoning_tokens`，转回 Gemini 时 `candidatesTokenCount = completion_tokens - reasoning_tokens`；`totalTokenCount` 优先按上游值保留。

## SSE 转换细节

- SSE parser 按 WHATWG 行结束符识别 `\n`、`\r\n` 和裸 `\r`（`split_sse_lines`），事件分隔符支持 `\n\n`、`\r\n\r\n`、`\r\n\n`、`\n\r\n` 与裸 `\r\r`；同一缓冲区多种分隔符并存时必须选择物理位置最早者，`\r\n\r\n` 永不拆成两个事件；跨 chunk 的悬挂裸 `\r` 保留到下一 chunk 判定是 `\r\n` 还是裸 `\r` 行尾。支持 UTF-8 chunk 边界跨包，忽略空 data 和无效 JSON data。回归 `bare_cr_line_endings_and_double_cr_delimiters_frame_events`、`sse_buffer_frames_bare_cr_delimiters_split_across_chunks`、`sse_buffer_holds_dangling_bare_cr_until_next_chunk_decides_line_ending`、`crlf_crlf_delimiter_is_never_split_into_two_events`、`sse_buffer_handles_split_delimiters_mixed_endings_and_tail`。
- OpenAI Chat -> Anthropic：
  - `delta.content` -> `content_block_start(text)` + `text_delta`。
  - `delta.reasoning_content` / `delta.reasoning` / `delta.reasoning_details` -> `content_block_start(thinking)` + `thinking_delta`。
  - `delta.reasoning_signature` 只有识别为 Anthropic signature 时才转 `signature_delta`；`signature_delta` 必须在 thinking block `content_block_stop` 前输出。signature-only 流必须生成 synthetic thinking block：start -> signature_delta -> stop。
  - `delta.tool_calls[].function.arguments` -> `content_block_start(tool_use)` + `input_json_delta`。`tool_use` 的 start block 必须按 AxonHub/reference fixture 带 `input:{}`，参数内容只通过后续 `input_json_delta.partial_json` 增量输出。Chat tool call 首次向任意目标协议发出 identity 前，必须同时拿到非空 `name` 和上游真实 `id`；不能因 name 先到就提前生成 synthetic id。只有流结束/finish 时上游始终未提供 id，才允许使用 `call_<index>` fallback。多个 tool call 仍按 index 升序首次打开，已打开后的 arguments delta 可继续即时输出。
  - 多个 `tool_use` block 必须顺序打开/关闭；开启下一个 tool block 前先发前一个 `content_block_stop`，不能把多个 tool block 同时保持打开后在 finish 时批量关闭。
  - Chat finish chunk 若没有 usage，只关闭当前 content block 并暂存 stop reason；等后续尾随 usage chunk（`choices:[]`，或带非空 `choices` 但没有 `finish_reason` 的 usage chunk）到达后再发 `message_delta` + `message_stop`，并把 OpenAI usage 映射成 Anthropic usage 字段。上游结束仍需兜底输出唯一的 stop，避免 provider 不返回 usage 时客户端卡住。全零 usage-only 占位不能终结，也不能清掉暂存 reason。Chat source stream 一旦见到 `tool_calls` 或 legacy `function_call`，后续 `finish_reason:"stop"` 必须按 `tool_calls` 处理，避免 Kimi/DeepSeek 类兼容接口把工具轮错误收尾成普通 stop。
  - Anthropic target 的 `message_start.usage.input_tokens` 用 `ConversionContext.estimated_prompt_tokens` 填充（Anthropic client → 非 Anthropic 上游时由 `llm/estimate.rs` 对 IR 请求估算；缺失回退 1），最终 `message_delta` 保持上游真实计数。该估算仅供客户端展示，不得写进 usage 记录；writer、`SseUsageCollector` 与隐私脱敏必须按 `gateway_generated` 剥离/忽略该帧 usage。回归见 `anthropic_request_estimate_fills_message_start_of_converted_stream` 与 `sse_usage_collector_ignores_converted_stream_prompt_estimate`。
  - leading `<think>` 标签通过 stream FSM 转 reasoning delta：`InlineThinkSplitter` 对确认安全的 reasoning 文本立即增量输出，只扣留可能形成闭合标签的短尾，不能把 `<thi` 这类片段泄漏给目标客户端；关闭标签后的剩余内容继续按普通 text delta 输出；仅剥离紧邻标签的 `\r`/`\n`，保留其余空白与缩进，边界 `flush()` 幂等冲刷。
  - `[DONE]`、finish chunk 重复出现时只输出一组 `message_delta` + `message_stop`。
- Anthropic -> Chat：
  - `message_start` -> Chat role delta。
  - `text_delta` -> `delta.content`。
  - `thinking_delta` -> `delta.reasoning_content`。
  - `signature_delta` 进入统一 signature event；Chat target 必须忽略，不能输出空 chunk 或原始 signature。
  - `tool_use` start/delta -> Chat `tool_calls` name/id/arguments 增量。
  - `message_delta.stop_reason` -> Chat `finish_reason`。
  - `message_stop` 走统一 finish，避免重复 `[DONE]`。
- OpenAI Chat -> Responses：
  - `delta.content` -> `response.output_text.delta`。
  - `delta.reasoning_content` / `delta.reasoning` / `delta.reasoning_details` -> `response.reasoning_summary_text.delta`。
  - `delta.tool_calls` -> `response.output_item.added(function_call)` + `response.function_call_arguments.delta`。
  - 如果 tool call 前已有 reasoning，或 tool call active 后才出现 late reasoning delta，Responses target 要把这些 reasoning 同步写到对应 function_call done item 的 `reasoning_content`，避免 DeepSeek v4-flash 类流式工具轮丢失 reasoning echo-back。
  - Chat 兼容扩展 `responses_custom_tool` -> `response.output_item.added(custom_tool_call)` + `response.custom_tool_call_input.delta/done`。
  - finish chunk 若没有 usage，只关闭当前 Responses output item/content part/tool item 并暂存 finish reason；等后续尾随 usage chunk（`choices:[]`，或带非空 `choices` 但没有 `finish_reason` 的 usage chunk）到达后再发 `response.completed`，并把 Chat usage 映射成 Responses usage 字段。`completion_tokens_details.reasoning_tokens` / `output_tokens_details.reasoning_tokens` 要映射为 Responses `output_tokens_details.reasoning_tokens`，缺失时合成 0。上游结束仍需兜底输出唯一 completed，避免 provider 不返回 usage 时客户端卡住。
  - 合成 Responses SSE（source != Responses target Responses）为每个 JSON 事件对象写单调递增 `sequence_number`（从 0 开始；已有数值保留并推进计数器，不重排也不覆盖）；identity Responses 直通不注入该字段。回归 `chat_stream_to_responses_stamps_monotonic_sequence_numbers_and_resets_per_stream`、`responses_identity_passthrough_does_not_inject_sequence_numbers`。
  - Chat 来源转 Responses 的 message output item 可按轮次写 `phase`：仅在非截断/非失败轮次（`completed`/`stop`/`tool_calls` 等）输出——有有效工具调用（或文本后存在有效具名工具）写 `commentary`，无工具的 `finish_reason=="stop"` 写 `final_answer`；`length`/`max_tokens`/`model_context_window_exceeded`/`content_filter`/`refusal`/`sensitive`/`cancelled`/`canceled`/`error` 等截断/失败轮次与无工具非 `stop` 轮次不写该字段。流式 `output_item.done`/终态 `response.output` 与非流 `llm_response_to_responses` 共用同一规则。回归 `chat_stream_to_responses_marks_message_phase_for_commentary_and_final_answer`、`chat_response_to_responses_marks_phase_only_for_non_truncated_chat_turns`。
  - Chat 来源 Responses 失败/截断分类：completed 且所有工具调用名为空/纯空白被丢弃、无任何可用工具/文本 → `response.failed` code `upstream_tool_call_dropped`；仅 reasoning 无任何可执行 message/tool → `response.failed` code `upstream_reasoning_only_turn`；EOF 无 finish_reason 时，有可执行输出 → `response.incomplete`（`incomplete_details.reason="max_output_tokens"`），仅 reasoning/无可执行输出 → `response.failed` code `stream_truncated`；两类都保留已收 usage。非流路径由 `validate_chat_response_for_responses` 对 reasoning-only 或只剩无名工具调用返回 `ProtocolConversionError::Transform`。回归 `chat_stream_to_responses_fails_on_blank_tool_names_and_reasoning_only_turns`、`chat_response_to_responses_rejects_reasoning_only_and_blank_tool_name_turns`、`chat_stream_to_responses_eof_without_finish_reason_marks_incomplete_or_failed_and_preserves_usage`。
  - Responses source stream 的 `.done`/终态快照缺失后缀补齐：`responses_streamed_parts` 按 item id / output_index / content_index / summary_index 别名记录已发 text/reasoning；当 `response.output_text.done`、`response.content_part.done`、`response.reasoning_summary_text.done`、`response.reasoning_text.done`、`response.output_item.done` 或终态 `response.output` 携带的完整文本严格以已发文本为前缀且更长时，`recover_responses_streamed_part` 只补发缺失后缀，不重复已发内容；不匹配前缀时不做恢复。回归 `responses_missing_text_suffix_is_recovered_from_done_and_terminal_events`、`responses_missing_reasoning_suffix_is_recovered_from_done_and_terminal_events`。
- OpenAI Chat -> Gemini：
  - `delta.tool_calls[].function.arguments` 不能按碎片直接输出 Gemini `functionCall.args`。Gemini target 必须按 tool index 暂存 id/name/arguments，只有参数已是完整 JSON 时才输出 `functionCall`；若 finish reason 是 `tool_calls`，再把剩余 tool call flush，空参数输出 `{}`，仍无法解析的参数按 `{}` 兜底。解析结果仍须按 §08 的 Struct 规则整形（string -> `{"input":...}`，数组/标量 -> `{"value":...}`）。Responses custom tool 的 raw 文本没有 JSON 完整信号，只在终态 flush 时输出 `{"input": raw}`，不得在参数 delta 阶段输出不完整快照。
  - 这个行为对齐 AxonHub Gemini inbound stream：Gemini 客户端期望每个 streamed `functionCall` part 带完整 args object，不支持 OpenAI/Anthropic 那种 partial argument delta。
  - finish 没有 usage 时暂存 reason，等后续尾随 usage 事件（`choices:[]`，或带非空 `choices` 但没有 `finish_reason` 的 usage chunk）再发唯一 Gemini finish；正常 EOF 没有用量时保留原 reason（如 length -> MAX_TOKENS），不能改成 STOP。等待期间遇到 error 只发错误，不先提交成功终态；完成后重复 terminal/内容不再输出。回归见 `chat_stream_to_gemini_waits_for_usage_only_chunk_before_finish` 和 `chat_stream_to_gemini_without_usage_preserves_eof_reason_or_late_error`。
- Responses -> Chat：
  - `response.created` -> Chat role delta。
  - `response.output_text.delta` -> Chat content delta。
  - `response.reasoning_summary_text.delta` -> Chat `reasoning_content` delta。
  - `response.output_item.added/done` 中 reasoning 的 `encrypted_content` 进入统一 signature event；Chat target 必须忽略。
  - `response.output_item.added(function_call)` + `response.function_call_arguments.delta` -> Chat `tool_calls` delta；item 上的 `extra_content`（非空对象）经 `UnifiedStreamEvent::ToolCall` 转发，并在首个 Chat `tool_calls` chunk 的调用对象上原样输出一次。
  - `response.output_item.added(custom_tool_call)` + `response.custom_tool_call_input.delta/done` -> Chat 兼容扩展 `responses_custom_tool` delta；`extra_content` 同样附带到首个 custom tool_call chunk。
  - Gemini source 的 `functionCall` `thoughtSignature`（Gemini marker/heuristic，排除 `skip_thought_signature_validator` 占位）转 Chat target 时合成 `extra_content: {"google":{"thought_signature": sig}}`；流式经 `ToolCallSignature` 事件附带，非流式 `openai/chat.rs::llm_message_to_chat` 从 `ToolCall.transformer_metadata[gemini_thought_signature]` 合成，两者语义一致。回归 `responses_stream_extra_content_is_preserved_in_chat_tool_calls`、`gemini_stream_and_json_thought_signatures_map_to_chat_extra_content`。
  - `response.completed` -> Chat finish + `[DONE]`，有 tool call 时 finish reason 为 `tool_calls`。
- Anthropic -> Responses：
  - `text_delta` -> `response.output_text.delta`。
  - `thinking_delta` -> `response.reasoning_summary_text.delta`。
  - `signature_delta` 来自 Anthropic 私有 signature，不能转成 Responses `encrypted_content`。
  - `tool_use` start/delta/stop -> Responses function_call item added / arguments delta / arguments done / output item done。若 `content_block_start.input` 已含完整对象，或 block 没有任何 `partial_json`，`content_block_stop` 必须补发一次完整参数（空参数同样补发），否则 Codex 看不到该调用；已发的 delta 不能重发。
  - `message_stop` -> `response.completed`。
- Responses -> Anthropic：
  - `response.output_text.delta` -> Anthropic text block。
  - `response.reasoning_summary_text.delta` -> Anthropic thinking block。
  - reasoning `encrypted_content` 来自 OpenAI Responses 私有 signature，不能转成 Anthropic `signature_delta`。
  - function_call item/delta -> Anthropic tool_use block + input_json_delta。
  - `response.completed` 有 tool call 时 stop reason 为 `tool_use`，否则 `end_turn`。
- Gemini -> Anthropic：
  - Gemini stream chunks 可能发送累计文本，仅严格增长且前缀匹配时取差值；相同连续文本必须保留为 delta，避免丢字或破坏占位符。普通文本与 reasoning 共用此约束，回归见 `gemini_stream_preserves_identical_deltas_and_accepts_growing_snapshots`。这是既有累计兼容规则，不能宣称可无歧义识别所有混合流。
  - Gemini `thoughtSignature` 不能转成 Anthropic `signature_delta`。
  - `functionCall` 在 finish 时输出 Anthropic tool_use block；缺 id 时使用 synthetic id。
  - blocked prompt 在 finish 时输出 refusal 文本。
- Anthropic -> Gemini：
  - `text_delta` 直接输出 Gemini SSE chunk。
  - Anthropic `signature_delta` 不能原样转成 Gemini `thoughtSignature`；Gemini target 只接受 Gemini marker/heuristic，必要时补默认 Gemini thought signature。
  - `tool_use` start/delta/stop 累计 JSON 参数后输出 Gemini `functionCall`。
  - `message_delta.usage` 转 Gemini `usageMetadata`；`message_stop` 输出 finish chunk。
- Responses -> Gemini：
  - Responses reasoning `encrypted_content` 不能转成 Gemini `thoughtSignature`。
  - Gemini target 存在 reasoning/tool call 但无有效 Gemini signature 时，按默认 signature 策略补第一条适用 part。
  - Gemini target 只有 signature、没有 reasoning text 或 tool call 时不能生成空 thought part；finish-only signature 要丢弃。
- Gemini -> Responses：
  - Gemini `thoughtSignature` 不能转成 Responses `encrypted_content`。

## Error 转换细节

- `convert_error_response_body`：非 JSON 原样返回；任意非 null JSON 至少以序列化全文作为 message 进行目标 envelope 转换（未知 shape 不会原样透传）。
- OpenAI/Responses target 使用 `{error:{message,type,param,code}}`。
- Anthropic target 使用 `{type:"error", error:{type,message}}`。
- Gemini target 使用 `{error:{code,message,status}}`，并按常见 error type 映射 HTTP-like code/status。
- SSE 内显式错误也必须转换为目标协议错误事件，不能忽略后再正常 finish。至少要识别 `event:error`、`{"event":"error","data":{"error":...}}`、`{"type":"error",...}`、`{"error":...}`，以及 Responses `response.failed` / `response.completed`+`status=failed`。OpenAI-style stream error 的 `code` 可能是字符串或数字；数字必须转成字符串传给非 Gemini 目标，不能退回通用 `stream_error`。
- Responses `response.failed` 必须解析为 `StreamError`（非流为 `Response.error`），保留 message、上游 `error.type`（`StreamError.error_type`，无则回退 `server_error`），并优先提取 `error.code` 再 fallback `error.type`（`rate_limit_error` type-only 仍归一为 `rate_limit_exceeded`）；**禁止**再压成普通 `Finish { reason: "error" }` 后走成功 finish writer。Responses target 在 `response.failed.response.error.type` 保留真实上游类型，网关自合成错误（如 `upstream_reasoning_only_turn`、`upstream_tool_call_dropped`）仍回退 `server_error`；Chat/Anthropic stream envelope 继续按 code 填充 type/code；非流 JSON 路径通过 `ResponseError` 可同时保留 type 与 code。回归 `stream_errors_preserve_upstream_type_on_responses_target`。
- EOF 只有在没有 error terminal 的情况下才允许执行 source finalization；错误事件之后必须保持目标协议 error envelope 的唯一终态。
- 已开始的 Responses target 流遇到上游 stream error 或显式 error event 时发 `response.failed`，`response.output` 带当前已知 output items，不能再发 `response.completed`；未开始 response 时发顶层 `event:error`。
- 目标 Anthropic 遇到 Chat/OpenAI-style SSE 错误或 Responses failed 时输出 Anthropic `event:error`（禁止 `message_stop`/`end_turn`），目标 Chat/Gemini 也必须输出各自协议 error envelope（Chat 禁止 `finish_reason=error`+`[DONE]`，Gemini 禁止 `finishReason=STOP`）。

## 非目标范围

- 不处理 embedding、image generation、video、rerank，也不把独立 OpenAI Responses `/responses/compact` endpoint 放入普通聊天转换矩阵；该 endpoint 只由 Gateway runtime compact compat 调用专项 compact facade，OpenAI Responses target 原 path 直通，OpenAI Chat / Anthropic Messages / Gemini Native target 使用受控 fallback。
- 不做跨请求工具名影子存储。Gemini functionResponse 的 name 只从当前请求已有 tool_use/tool_result 关系 best-effort 推导；跨请求 Gemini thoughtSignature 回放由 runtime `GeminiShadowStore` 在转换前后注入/记录，本模块只处理单次 request/response 内的 provider-local marker。
- 不实现跨请求/会话级 signature footprint 存储；本模块只实现 provider-local marker 生命周期。需要跨请求 footprint 时由 runtime/session 层维护 side store 或通过 `transformer_metadata` 显式注入，本模块不能主动依赖 DB、provider 表或 Gateway runtime context。
- 不在本模块处理上游 URL、query、header、auth、model mapping、`[1M]` URL 段剥离、request logging、usage cost、provider failover。

## 测试覆盖矩阵

- `cargo test transformer::kernel`
  - `request_conversion_covers_all_non_identity_protocol_routes`：4 个协议两两非 identity 的 12 条 request route。
  - `response_conversion_covers_all_non_identity_protocol_routes`：4 个协议两两非 identity 的 12 条 response route。
  - `sse_conversion_covers_all_non_identity_protocol_routes`：4 个协议两两非 identity 的 12 条 SSE route，覆盖 text、reasoning、tool_call、finish、UTF-8/SSE 分块。
  - `reference_request_fixtures_convert_to_all_targets`：参考 simple/tool/thinking request fixture 转所有非 identity target。
  - `reference_response_fixtures_convert_to_all_targets`：参考 stop/tool/thinking response fixture 转所有非 identity target。
  - `reference_stream_fixtures_convert_to_all_targets`：参考 `{Type,Data}` JSONL stream fixture 转标准 SSE 后再转所有非 identity target。
  - `reference_all_copied_fixtures_are_classified`：复制进来的 118 个参考 fixture 必须全部进入 supported/auxiliary/out-of-scope 分类，防止新增语料被静默忽略。
  - `reference_all_supported_request_fixtures_convert_to_all_targets`：35 个 supported request fixture 全部转所有非 identity target。
  - `reference_all_supported_response_fixtures_convert_to_all_targets`：34 个 supported response fixture 全部转所有非 identity target。
  - `reference_all_supported_stream_fixtures_convert_to_all_targets`：43 个 supported stream fixture 全部转标准 SSE 后再转所有非 identity target。
  - `codex_anthropic_request_declares_search_custom_and_namespace_tools`：mixed Codex request 的 Anthropic tools、schema、tool_choice 和历史配对。
  - `codex_anthropic_namespace_custom_only_request_keeps_scoped_identity`：namespace custom 单独声明、历史工具名与 tool_result 配对、响应恢复 `{name,namespace,input}`。
  - `codex_anthropic_long_function_name_is_hashed_and_restored` / `codex_anthropic_long_namespace_tool_name_is_hashed_and_restored`：顶层与 namespace 长名称在声明、历史、选择器、响应中共用 hash 映射。
  - `codex_anthropic_two_phase_search_continuation_closes_the_loop`：search call → output 携带 namespace function/custom → 下一轮声明与 tool_result 回放 → 已加载工具调用及 namespace 还原。
  - `codex_anthropic_additional_tools_carrier_declares_loaded_tools`：`additional_tools` carrier 注册 namespace function/custom，且不产生空消息或 carrier 文本。
  - `codex_anthropic_replays_mixed_parallel_history_as_one_turn`：同一 assistant turn 的 search/custom/namespace custom 调用与结果批次不被拆散。
  - `codex_anthropic_json_preserves_text_reasoning_and_parallel_order`：JSON 响应保留 reasoning、text、并行调用顺序、ID 和 completed status。
  - `codex_anthropic_response_restores_native_items`：Anthropic JSON `tool_use` 还原 `tool_search_call` / `custom_tool_call`（含 namespace）/ namespace `function_call`。
  - `codex_anthropic_stream_restores_native_items`：SSE 多调用、added/done/最终 output 的类型/ID/参数一致，且无私有 `tool_search_call` 事件。
  - `codex_anthropic_stream_prefers_complete_start_input_over_duplicate_delta`：`content_block_start.input` 完整对象优先，重复 delta 不覆盖。
  - `codex_anthropic_stream_preserves_utf8_tool_input`：按 11 字节切分的 UTF-8 custom input 与文本不损坏。
  - `codex_anthropic_stream_duplicate_terminal_events_emit_one_completion` / `codex_anthropic_stream_error_after_tool_call_is_terminal`：重复终态只有一次 completed；错误终态只发 failed。
  - `codex_anthropic_stream_flushes_unclosed_tools_at_eof` / `codex_anthropic_stream_flushes_unclosed_tools_before_terminal`：EOF/终态前补发 complete-start 与零参数调用。
  - `codex_anthropic_tool_choice_selectors_cover_search_and_namespace`：search 显式选择映射为 proxy tool，namespace 选择降为 auto。
  - `codex_anthropic_tool_search_execution_is_validated`：server/未知 `execution`（含 carrier 内声明）、缺失 `call_id`、缺失 execution 按 client。
  - `codex_anthropic_same_named_function_is_not_classified_as_tool_search` / `codex_anthropic_tool_search_name_collision_fails_closed`：注册身份优先；内置 search 与同名 function 同时声明时 fail closed。
  - `responses_identity_preserves_tool_search_history_bytes`：Responses identity 原样保留完整 `tool_search_output` 字段。
  - `openai::codex_tools::tests::*`：注册顺序、身份去重、长名称消歧、carrier 防伪与 carrier 内 execution 校验、namespace custom、冲突 fail-closed、`ir_tools()` 空 schema 归一。
- `reference_*_semantics_*` 与精确回归测试：从参考实现测试翻译来的关键断言，覆盖 stop/tool_choice、图片、工具结果、reasoning、Anthropic 混合 tool_result、Responses custom tool、Gemini thinkingConfig/native tools/schema/usage、stream tool argument accumulation 与 finish 幂等。
- 工具结果媒体精确回归：`tool_media_tests.rs` 中的 `anthropic_parallel_tool_result_images_batch_after_chat_tool_messages`、`responses_stringified_and_mcp_tool_images_move_out_of_chat_tool_text`、`anthropic_tool_image_becomes_responses_media_and_clamps_residual_base64`、`anthropic_direct_mcp_tool_image_is_preserved_for_conversion`、`responses_alternate_tool_images_restore_anthropic_native_blocks`、`gemini_2_and_3_use_their_supported_tool_media_shapes`、`gemini_keeps_remote_and_malformed_tool_images_in_legacy_response`、`gemini_3_function_response_media_converts_to_all_native_target_shapes` 和 `no_media_anthropic_tool_result_keeps_exact_chat_text_and_no_synthetic_turn` 必须继续覆盖目标协议形态、边界和无媒体零差异。
  - `live_provider_response_fixtures_convert_to_all_targets`：真实 provider HTTP 200 响应样本转所有非 identity target，覆盖 OpenAI Chat、OpenAI Responses、Anthropic Messages、Gemini Native 的真实响应 shape、reasoning、finish/status 和 usage 边界。
- `cargo test transformer` 是本模块当前推荐的局部验证命令；它包含 `kernel` 测试和编译边界。

## 回归测试规则

- 工具调用回归必须断言完整的调用/结果顺序和配对：每条 Chat assistant 的所有调用只能被后续连续 tool 消息各回答一次，再进入下一普通消息；Gemini 同批结果必须在同一 user content。只检查 result 数量、ID 集合或 JSON shape 会漏掉“所有数据仍在但批次被拆散”的错误。保留同名不同 ID、匿名/混合 ID、逆序结果与媒体、commentary/reasoning 各位置、custom/namespace/tool search、跨轮与 raw 边界，以及 JSON/SSE -> 下一轮请求的矩阵和真实 HTTP 测试。
- Gemini source SSE 的工具身份使用流级 index，不能重用每个 chunk 的 part 下标。只有同一非空原生 ID 证明是同一调用快照；无 ID、同名或参数相同均不足以去重。`gemini/stream.rs::merge_gemini_function_call_part` 同时服务转换与 runtime forced SSE 聚合，保留同 ID 更新的参数/签名。正常 SSE 只暂存工具快照到 finish/EOF，文本/reasoning 即时转换；源错误终态后不能在 EOF 补发暂存工具。
- 以后任何协议转换问题，无论来自开发自测、review、真实 provider 验证还是用户反馈，都必须在同一任务内补一个最贴近失败模式的回归测试；没有测试不能宣称修复完成。
- 外部 provider 返回 shape 导致的问题优先沉淀为 `fixtures/live_provider/` 或更小的脱敏 fixture；转换器逻辑问题优先补精确单元断言；SSE 状态机问题必须补 stream fixture 或逐事件断言。
- 真实 provider fixture 不得包含 API key、Authorization header、query key 或用户敏感输入；动态 id/timestamp 可以稳定化，但必须保留能触发问题的协议结构、finish/status、usage 和 content/reasoning 字段。
- 修改后至少跑 `cd tauri && cargo test transformer --no-default-features`；大范围协议转换改动还必须按根规则补跑全量测试集合。

## 最小验证

- 修改 JSON 转换、SSE parser、stream state、统一模型或 transformer 后至少跑 `cd tauri && cargo test transformer --no-default-features`。
- 修改 Responses 工具历史后还要跑 `cd tauri && cargo test --test coding proxy_gateway --jobs 2`；该黑盒集合同时覆盖公开转换 API 和真实网关 HTTP 收发，包括 previous-response/部分历史补全与日志设置独立性。Codex→Anthropic 工具闭环的具体用例是 `codex_tools_http.rs`（Anthropic JSON/SSE、function-only 长名称、包装工具、续轮 carrier、`native_tool_filtered`）。
- 修改 route/path/header/auth 编排后额外跑 `cd tauri && cargo test proxy_gateway::runtime::upstream` 和 `cd tauri && cargo test proxy_gateway::runtime::providers`。
- 大范围协议转换改动交付前按根规则跑 `cd tauri && cargo test`；若同时改前端 provider 表单/i18n，再跑 `pnpm test`、`pnpm exec tsc --noEmit` 和 i18n check。

## Gotchas

- 新增协议时先扩展 `AiProtocol` 和 `ConversionRoute`，再同时补 JSON、SSE、error、runtime target path/header/auth、provider `apiFormat` 解析和测试。
- 不要在 `runtime/upstream.rs` 里临时写协议字段转换 helper；只允许 runtime 计算 route、调用本模块、保存转换后上游 body。
- 流式转换中完成事件必须幂等。OpenAI `[DONE]`、Responses `response.completed`、Anthropic `message_stop` 和 finish chunk 可能组合出现，只能输出一组目标协议完成事件。
- 对目标 Anthropic 的流式 tool_use 必须保证 `content_block_start`、若干 `input_json_delta`、`content_block_stop` 顺序完整；`content_block_start.content_block` 必须包含空对象 `input:{}`。多个 tool block 不能同时打开，第二个 tool start 前必须先 stop 第一个。
- 对目标 Chat 的流式 finish chunk 必须包含 `delta:{}`，兼容 OpenAI 客户端 streaming parser。
- 对目标 Gemini 的 stream 不输出 OpenAI `[DONE]`；Gemini 结束由最后一个带 `finishReason` 的 chunk 表达。
- 无效 JSON SSE event 直接忽略，不得 panic；source 结束时仍按当前状态尝试 finish。
- 测试和 reference fixture 可以保留 Responses `encrypted_content` 字段名来覆盖协议语义，但不要保存连续的真实形态 encrypted payload 示例值；普通 roundtrip/泄漏测试使用明确的 fixture 占位值，需要覆盖未标记 OpenAI Responses signature heuristic 时在 Rust 单测里用 `concat!` 或等效运行时拼接构造，避免排查时把完整样例打印进 agent 上下文导致 auto-review 误判。
