# Gateway 数据脱敏（issue #347）

## 行为与入口

默认关闭。在 **网关 → 设置** 的右列，“接管状态”与“日志与统计”之间提供“数据脱敏”。总开关自动保存；原生 Modal 提供内置规则、自定义字面量/正则、精确值白名单和本地测试。规则弹窗一次保存，不覆盖总开关；关闭时仍能编辑与测试。测试不调用模型，不保存测试文本。

启用后，用确定性占位符 `__AITB_PRIV_<16 位小写十六进制>__` 替换发往上游的敏感业务文本，并在返回客户端前还原响应文本及工具参数。占位符由持久化的 32 字节 HMAC-SHA256 密钥对原值计算，同一原值在后续轮次、重试、重启和匿名请求中得到同一 token，避免破坏 prompt cache；密钥保存在 `<gateway_root>/state/privacy-key`（Unix 权限 `0600`），不落库、不进日志。只覆盖经过本机网关的请求，不修改原始 CLI 文件或已在上游保存的历史。请求详情只展示实际命中、还原或失败的信息，不增加列表列或统计图表。

内置默认启用凭据/访问令牌、PEM/OpenSSH 私钥、密码赋值和含密码的连接串；邮箱与 IPv4 按需启用。凭据覆盖 JWT、Google、AWS、Stripe、GitLab、Hugging Face、Groq、xAI、npm、PyPI、Cloudflare、SendGrid、Ark、GitHub、Slack、OpenAI 及 `Authorization`/`Cookie` 头；`sk-hynix-...` 这类普通词组（大小写拼写均含）不会误判。密码规则支持中英文赋值，并跳过类型名、模板、环境变量、绝对路径和纯标点；`*_KEY` 形式还排除 `CACHE_KEY`/`SORT_KEY`/`PUBLIC_KEY`/`PROMPT_CACHE_KEY`/`PRIMARY_KEY`/`FOREIGN_KEY` 等常见标识符，避免把 `cache_key`、`sort_key`、`public_key` 当作凭据。连接串只替换密码，跳过同名用户、测试凭据和模板。它是明确规则驱动的文本处理，不承诺识别所有自然语言个人信息。文本规则优先级越高越先匹配，重叠范围只替换一次；自定义正则替换完整匹配，命名捕获组不会缩小替换范围。启用密码规则时，结构化业务对象的凭据字段按整个值处理。白名单在 trim + ASCII 小写后比较命中值，不使用通配符，并在整段文本中保护命中的子串；正文脱敏时白名单优先于已知值映射，前一轮已生成 token 的值也不会被赎回。

## CLI 覆盖范围

HTTP 脱敏接在所有已支持 CLI 共用的 `route_request_with_options → forward_to_upstream → send_upstream_request` 链路，不依赖 User-Agent。`GatewayCliKey::supported_mvp()` 当前的九类客户端、十种主要模型入口如下：

| 客户端 | 实际模型入口 | 客户端协议 |
|---|---|---|
| Claude Code | `/anthropic/v1/messages` | Anthropic Messages |
| Claude Desktop | `/claude-desktop/v1/messages` | Anthropic Messages |
| Codex | `/openai/v1/responses` | OpenAI Responses |
| Codex 的 Chat 兼容入口 | `/openai/v1/chat/completions` | OpenAI Chat |
| Grok CLI | `/grok/v1/responses` | OpenAI Responses |
| Kimi CLI | `/kimi/v1/chat/completions` | OpenAI Chat |
| Gemini CLI | `/gemini/v1beta/models/<model>:generateContent` / `:streamGenerateContent` | Gemini Native |
| Antigravity | `/antigravity/v1beta/models/<model>:generateContent` / `:streamGenerateContent` | Gemini Native |
| WorkBuddy | `/workbuddy/v1/chat/completions` | OpenAI Chat |
| CodeBuddy | `/codebuddy/v1/chat/completions` | OpenAI Chat |

旧版 `/openai/v1/completions` 仍走 runtime 专用兼容路径，JSON 和 SSE 的 `choices[].text` 同样还原；`/openai/v1/responses/compact` 共用 HTTP 请求/响应保护入口，会在封装胶囊前先把摘要里的占位符还原成明文，见“状态与持久化”。Codex Responses WebSocket 按轮次单独接入，见下文。`/openai/responses` 不是当前路由匹配器接受的公开入口，内部 source predicate 的路径别名不代表网络路由可达。

其他工具手动调用上述有效模型路由时，也会执行相同处理。但 OpenCode 当前没有网关自动接管入口；Pi、Hermes、Oh My Pi、DSH、OpenClaw 等出现在 Session 用量统计中，不代表其网络请求经过网关。CLI 的其他直连 provider、OAuth 请求和媒体内容不因此自动受保护。健康探测及无正文 GET/HEAD 不创建业务正文映射；请求路径与观测层使用同一判定，因此这类请求不会被误标为 `privacy.failed`。

## 处理顺序

```mermaid
flowchart LR
  A[CLI 请求] --> B[历史补全 / 协议转换 / provider 兼容]
  B --> C[请求脱敏]
  C --> D[上游模型]
  D --> E[原始历史记录 / 响应协议转换 / provider 回转]
  E --> F[响应还原]
  F --> G[CLI 与工具执行]
```

- `privacy/` 负责配置、编译规则、结构遍历、有界内存映射和事件还原；不依赖 provider 数据库解析、鉴权或 URL 构造。接线位于 runtime，不把策略下沉到 transformer，也不增加转换矩阵的协议种类。
- HTTP 在请求入口固定策略快照，在 `send_upstream_request` 完成出站兼容后替换正文。签名整流会从原请求重建正文，必须再次脱敏；其余整流从已经脱敏的出站副本派生。普通重试和 failover 复用同一请求映射。
- HTTP 响应在现有 provider/协议处理之后还原。原始 provider side store 在还原之前记录数据，不能用客户端还原副本覆盖上游历史。
- Codex 同协议 Responses WebSocket 继续使用现有连接，**不会因为启用脱敏改成 426**。每个 `response.create` 单独固定策略和逻辑事件还原器。原有不兼容协议的握手回退保持有效。
- 关闭路径只检查独立策略状态，不运行文本匹配、额外 JSON 解析/序列化，不创建映射或 SSE/WS 还原器。运行态读取只复制 `Arc`，普通 settings 不包含大规则列表。不声称绝对零耗时。

## 协议与流边界

结构遍历区分 envelope、消息、content block、工具定义、JSON Schema 和业务对象。model、role、工具名称、关联 ID 等协议身份保持不变；工具业务对象里的 `name`、`url` 等普通字段仍参与扫描。工具结果以 JSON 文本返回时先解码业务对象，确保 Claude/Chat/Responses/Gemini 的密码字段采用相同规则；Responses namespace 内嵌工具也扫描描述与 schema 文本，保留命名空间和工具名称。

Schema 的描述、示例、默认值和枚举值参与扫描，`type`、`format` 字符串、`required` 与属性名保持不变；覆盖 OpenAI response format、Gemini `generationConfig.responseSchema/responseJsonSchema` 和 Ollama 根 `format`。Ollama 消息的 `tool_name`、Responses 工具调用的 `namespace`、Gemini `toolConfig` 与 `cachedContent` 属于身份或控制字段，不能按普通文本替换。

工具参数中的 JSON 字符串先解码，再处理字符串值，最后正确转义。只有能完整解析为 JSON object/array 的字符串才按嵌套 JSON 递归；还原时同样递归，否则含引号或换行的私钥会以未转义形式写入内层字符串并破坏语法。TOML `[dependencies]`、日志前缀 `[INFO]`、shell `[ -f ]`、Rust `{ let x = 1; }` 等仅以 `{`/`[` 开头的普通文本按单层文本处理，不能当成嵌套 JSON 而拒绝请求。SSE/WS 参数分片由增量状态机逐字符还原：完整前缀立即交付，只在逻辑通道里保留可能是半个占位符或半个转义的短尾巴（上限 256 字节），因此 3 MiB 以上的工具参数也不会等到整段收齐；状态机用 JSON 前缀校验器判断当前解码值是否仍是合法对象/数组，据此决定是否需要额外一层转义，并支持参数中的 Unicode 转义占位符、跨分片转义和 UTF-16 代理对（如 `\uD83C\uDF89`，高低半对可以落在不同分片）。对象键同样是业务文本：发现完整占位符时按 JSON 字符串规则还原，未变化的键保留原始转义写法。Responses 的任意 `response.*.done`（如 `output_text`、`function_call_arguments`、`reasoning_text`、`reasoning_summary_text`）会主动冲刷对应 delta 通道的尾巴，`response.output_item.done` 冲刷全部 Responses 通道，不再等下一个 delta 或终态。`2 MiB` 只是单帧等待缓冲上限，不会因为一个长参数值而被占满。

媒体、签名、密文不是可任意改写的业务文本。Responses 工具结果 `output[]` 和 Gemini `functionResponse.parts` 按 content block 遍历，图片 URL、inlineData 和 Ollama `images[]` 保持不透明；相邻工具结果业务文本仍扫描。Anthropic `document` 的纯文本 `source.data`、标题和上下文参与扫描，base64/URL 文档源保持不透明。不扫描图片像素、音频或不透明加密内容。

请求侧的真实签名/thinking 绑定对象跳过通用规则，只把“已经在本轮映射里出现过”的明文改回它的确定性占位符，其余字节原样保留：这样签名对应的字节不变，而此前轮次被脱敏过的明文也不会以原始形式再次发往上游。响应侧（JSON、SSE、WS）的 `thinking`/`thought` 文本属于可还原内容，正常还原，不再因为带 `signature` 或 `thoughtSignature` 而把整轮变成 502。请求里的 `signature`/`thoughtSignature`/`encrypted_content` 字段本身从不改写。Gemini 跨协议 functionCall 上由转换器补充的 `DEFAULT_GEMINI_THOUGHT_SIGNATURE` 只是兼容占位，不绑定业务参数；隐私层复用同一常量识别，不能误拒绝普通工具调用。响应如果包含未知/丢失的完整占位符，不猜原值、不原样交给工具执行。

共享事件还原器按 Chat choice/tool index、Anthropic block index、Responses item/content/summary、Gemini candidate/part/内容种类分通道。Gemini 同一 part 下的 thought 与公开 text 不共享签名状态，未收齐的 thought 占位符不能通过后续省略 thought 标记绕过检查。普通文本只等待尚未完整的占位符后缀，普通 `{` 不会被当作占位符吞掉；`__AITB_PRIV_` 开头但不符合完整占位符语法的字面量按普通文本透传，只有“格式完整但映射中不存在”的 token 才产生明确错误。Anthropic `content_block_start` 与后续 `content_block_delta` 共用逻辑通道；后到的 delta 若仍持有未完成占位符，尾巴必须改挂到当前帧的当前指针，`content_block_stop` 才能找到它而不是报 `privacy_event_channel_missing`。一旦某个事件还原失败，后续事件不再发送，避免失败后继续把未还原内容交给客户端。保留事件顺序、SSE `event/id/retry`、LF/CRLF 与 UTF-8 分片；兼容已知的扁平 SSE 事件。`error: null`、空字符串或空对象不是终态，不提前冲刷分片。终态前必须完成对应通道的等待；未完成的尾巴按通道冲刷或报错，不能提前把终态算成功。

协议转换也必须保留占位符的完整字符：Gemini 相同连续文本片段按 delta 保留，仅严格增长且前缀匹配的累计快照做差分。Ollama 的工具定义、历史调用和响应工具参数在 runtime adapter 中往返；NDJSON 的用量写成 Chat `choices:[]` usage-only 事件，Gemini 回转等待真实用量或 EOF 后才发唯一终态。Ollama 显式 error 或缺少 done 的 EOF 不得合成成功结束。这些协议兼容修复在关闭脱敏时同样生效。

WebSocket 仍先记录上游 usage，再还原、发送、记录实际送达，最后完成该轮。启用期间只接受已知的 `response.create` 和不携带正文的 `response.cancel` 控制事件；未知正文、二进制正文或无法关联到请求的上游事件明确失败，待处理请求为空时也不能绕过。受保护轮次的重复终态在关闭后仍丢弃，防止旧占位符透传或消费下一轮。关闭后的新轮次沿用原有兼容行为。

## 状态与持久化

- 配置使用现有 SQLite JSONB `proxy_gateway_settings` 表内独立的 `privacy` 记录；普通配置仍用 `gateway`。全库备份/恢复随既有数据库链路处理该记录，不新增物理列。自定义字面量与白名单属于用户保存的配置，可能包含用户主动填写的敏感值；截获的请求原值不落库。
- 独立 Tauri get/update/preview 命令。更新与 start/restart 共用 manager 串行边界：合并部分更新 → 校验/编译 → 保存成功 → 发布运行态快照；不调用普通 `update_settings`，不清 provider cache。保存或校验失败不切换有效策略。
- 请求开始固定策略；已发出的 HTTP/WS 轮在关闭后仍使用原映射完成还原。切换开关创建新代次，旧轮稍后返回的 response ID 不能重新接入新代次。
- 原文到占位符的映射是进程级、跨会话共享的有界 LRU：最多 20,000 个不同原值、16 MiB 原文，命中会刷新顺序，超限按最久未用淘汰，不会因为会话切换或重启前的对话数增长而无限膨胀。会话身份（含 Codex session/turn metadata）仍用于 `previous_response_id` 的作用域校验，但不再决定 token 本身；同一原值在匿名 HTTP、不同 CLI 和重试之间都得到同一 token，这是 prompt cache 能继续命中的前提。
- `previous_response_id` 必须按 `namespace:provider:response_id` 且在同一会话作用域内找到记录。缺失、过期或换 provider 时拒绝继续引用，不猜测。最多保留 2,048 个 response ID，闲置 30 分钟过期；同一 response 的后续事件和 `previous_response_id` 校验都会刷新时间，不能按首次创建时间过期。
- 远程压缩 v2 的 `compaction` 胶囊对后续响应还原是不透明字节，因此在封装前先把摘要文本里的占位符还原成明文；下一轮展开胶囊时再经过正常的请求脱敏。HTTP 与 WebSocket 两条路径一致。
- 流式单帧等待缓冲上限 2 MiB；正则与规则数、预览输入也有限额，超限明确失败。限额处理不会退回原文发送。

应用重启、网关重启、保护模式切换或映射被 LRU 淘汰后，仅引用上游旧历史的对话可能不能还原，需要新建对话；密钥持久化只保证“同一原值仍生成同一 token”，不保存反向映射。关闭本地开关不能重写上游已保存的占位符历史。

## 日志与观测

继续遵守现有 request log、headers/body、截断和保留设置。启用时日志保存独立脱敏副本，详情带 `privacy` 元数据（命中规则 ID、不同值数量、还原次数、失败与日志标记），不保存反向映射。流式日志可以合并同一逻辑通道的片段后保存为诊断 JSON；它不等同于原始 wire 重放。截断、不完整工具 JSON 或不能安全解析的正文以省略说明替代，不能回退保存原文。日志的已知值替换只读取生产映射的只读快照，规则命中的新 token 写入临时映射：日志中发现的新值不会进入生产 LRU，也不会影响后续请求的已知值替换。

启用隐私后，所有本地提前返回（插件运行时缺失 503、provider 不可用 502、不支持的 `count_tokens` 501、请求解析/签名/还原失败等）都必须把 `privacy` 请求映射挂到响应上。观测层再做一次 fail-closed 兜底：若策略已启用但响应没有映射，则省略全部请求/上游/响应 body 与 headers，`privacy.failed=true`，错误消息和 provider attempt 文本走规则脱敏，绝不把原始错误或请求正文写进 JSONL/SQLite。无正文 GET/HEAD（如 `GET /openai/v1/models`）没有业务文本可映射，请求路径与观测层使用同一判定合法跳过，不算隐私失败。非 JSON 的上游 429/502/503 错误页（HTML/纯文本）按文本还原占位符并保留上游真实状态码；二进制错误页原样返回，不合成 502。

响应还原失败属于本地处理失败，不对 provider 健康计分。已经收到的真实 usage 与成功状态分开处理；SSE/WS 成功继续由实际送达的终态判定，HTTP 200 或解析到 usage 不能代替成功。

HTTP 本地隐私错误按客户端协议输出：OpenAI 使用 `error.message/type/code`，Anthropic 增加顶层 `type:error`，Gemini 使用数字 `error.code` 和对应 `status`。非法 JSON、完整但未知的占位符和还原失败均遵循此约定，不能用统一字符串 `error` 让客户端丢失错误详情。签名历史不再属于本地隐私错误：请求会被正常转发，响应 thinking 正常还原。

日志中已知原值的替换只匹配原始文本范围，保护已有占位符，生成的占位符不再参与替换。单字符密码等短值不能递归改写 token 前缀或使日志反复膨胀；超出匹配限额时省略正文。

## 验证与参考

核心回归位于 `privacy/tests.rs` 与 `privacy/extra_tests.rs`；真实本机 HTTP/WS 往返位于 `runtime/websocket/privacy_tests.rs` 和 `privacy_matrix_tests.rs`；观测层 fail-closed、插件提前返回和压缩胶囊另有 `runtime/observability.rs`、`runtime/upstream.rs` 的单元测试。测试创建真实 SQLite provider 配置、本机网关与模拟上游，经网络检查实际出站正文、认证、客户端文本/工具参数、用量、日志和终态，不替代真实 CLI 二进制及第三方渠道联调。本轮针对评审问题补充的回归覆盖：TOML/Bash/Rust 容器前缀非 JSON 文本、嵌套 JSON 私钥还原、流式 UTF-16 代理对、流式对象键还原、普通容器前缀与真嵌套 JSON 的转义差异、Anthropic start→delta 尾巴、白名单对已知值的优先、日志不污染生产 LRU、无正文 GET 不标隐私失败、`cache_key` 类标识符与 `SK-hynix` 误报。现有 WebSocket、协议转换、SQLite 与全量测试仍是交付门禁。

- 主矩阵：十种模型入口 × 四种目标协议 × 开启/关闭 × JSON/SSE/上游强制 SSE 聚合，共 240 个组合；入口集合必须与 `supported_mvp()` 相等。
- 隐私错误：十种入口的非法 JSON、未知占位符，共 20 个错误场景，检查协议错误结构及 provider 健康不扣分；另有 Anthropic/Gemini 的真实签名历史成功场景，验证签名块原样转发、响应 thinking 正常还原。
- Runtime 特殊协议：十入口 × Ollama JSON/NDJSON × 开启/关闭，共 40 个组合；另含旧版 Completions 四组合、Ollama error/截断流不得报成功、开启隐私时 WS 转换前 426 后继续受保护 HTTP。
- 语义回归：工具媒体与纯文本文档、schema 控制字段、namespace/tool_name 身份、Gemini 默认签名和 thought/text 通道；`transformer/kernel_tests.rs` 验证相同 delta 不丢字，以及 Gemini 晚到用量、无用量 EOF 和晚到错误的终态行为。

审查补充了确定性 HMAC 占位符与密钥文件权限、LRU 上限、跨轮次已知值、嵌套 JSON 格式保留、凭据/密码/连接串/邮箱/IP 误报、白名单大小写与子串保护、多 MiB 工具参数流式还原、Responses `*.done` 冲刷、空 error 非终态、短值日志替换、response ID TTL 刷新、自定义正则完整匹配与重叠优先级、签名 thinking 响应还原，以及 HTTP/WS 两条远程压缩胶囊的“封装前还原”回归。观测层新增 fail-closed 用例（策略启用但响应缺映射时不写 body/header），插件 503 提前返回保留映射，非 JSON 429/503 错误页按文本还原并保留真实状态。SQLite 用例覆盖部分更新保留开关与真实只读写失败；WS 往返覆盖关闭时在途还原、旧轮次重复终态及没有待处理请求时的未关联事件。浏览器检查在真实设置分区样式中验证固定选项完整显示和按钮与下方说明的外部间距。

前端夹具仍保留在 `web/test/features/coding/gateway/gatewayPrivacyBrowserChecks.mjs`（挂载真实组件、用模拟 Tauri 命令检验表单读写、保存失败、并发开关、预览过期和亮/暗/system/窄窗口）。当前 `HEAD` 的 `scripts/verify-gateway-privacy.mjs` 与 `pnpm test:gateway-privacy` 脚本已在 2API 回退中删除，本次不能把该命令作为交付门禁；Rust 后端往返测试仍是主要验证，前端夹具可在重新接线后复用。

本次参考已拉到相对兄弟目录：`../veil`（`e2a98a8`）、`../cpa-plugin-privacyfilter`（`a3db9d1`）、`../privacy-filter`（`64b8de3`）、`../maskit`（`898bdd3`）、`../CosyRedactGateway`（`b3dc290`）。吸收规则/内存映射分离和逻辑流通道的行为约束，没有复制其网关架构；AGPL 的 Maskit 只参考行为和测试。

同时定点核对 `../cc-switch`（`e0982799`）的工具流分片/累计前缀兼容，以及 `../axonhub`（`dfbe2259`）的真实终态、Gemini 默认兼容签名和 Ollama tools/tool_calls 参数形态。吸收相应协议约束，不移植其网关架构。本次不是完整参考项目增量同步，不推进协议主文档里的 baseline。
