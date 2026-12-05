# Privacy Live Fixture

用于 AI Toolbox Gateway **隐私/脱敏 live 测试**的本地多协议 fixture 服务。

它只做三件事：

1. 接收网关发往上游的四种协议请求；
2. 把请求中的业务文本原样回显到结构正确的 JSON / SSE 响应里；
3. 把每个推理请求完整保存在内存中，供控制接口读取。

> **仅用于本地测试。** 它不是真实供应商模拟器，不校验认证、不访问外网、不写请求正文到磁盘，也不模拟各家的模型行为、安全过滤、工具调用或计费细节。

---

## 快速开始

```bash
node scripts/privacy-live-fixture/server.mjs --port 0
```

启动后 stdout 只打印一行：

```text
LISTENING 43123
```

调用方应解析其中的端口。也可以指定固定端口：

```bash
node scripts/privacy-live-fixture/server.mjs --port 43123
```

- 默认绑定 `127.0.0.1`。
- `--port 0`（默认）表示随机端口。
- 只使用 Node 内置模块，无第三方依赖。
- stderr 只输出错误摘要，不打印请求正文。

健康检查：

```bash
curl http://127.0.0.1:43123/__health
# {"ok":true}
```

根路径会返回服务信息和可用端点：

```bash
curl http://127.0.0.1:43123/
```

---

## 支持的协议路径

| 协议 | 方法与路径 | `protocol` 值 |
|---|---|---|
| Anthropic Messages | `POST /v1/messages` | `anthropic_messages` |
| OpenAI Chat Completions | `POST /v1/chat/completions` | `openai_chat` |
| OpenAI Responses | `POST /v1/responses` | `openai_responses` |
| Gemini Native | `POST /v1beta/models/<model>:generateContent` | `gemini_native` |
| Gemini Native（流式） | `POST /v1beta/models/<model>:streamGenerateContent` | `gemini_native` |

补充：

- Gemini 路径同时兼容 `/v1/models/...` 与 `/v1alpha/models/...`，方便 base URL 自带版本号的配置。
- Gemini 也接受 `?alt=sse`，即使路径是 `:generateContent` 也会返回 SSE。
- OpenAI 风格模型发现：`GET /v1/models`。
- Gemini 风格模型发现：`GET /v1beta/models`。
- 其他路径返回 404。

流式判定：

- Anthropic / Chat / Responses：请求体 `stream: true`。
- Gemini：`:streamGenerateContent` 或 `?alt=sse`。
- 任一协议：控制配置 `forceSse: true` 强制返回 SSE。

---

## 控制接口

所有控制接口都只用于本地测试，**没有认证**。

### `GET /__health`

```bash
curl http://127.0.0.1:43123/__health
```

```json
{ "ok": true }
```

### `POST /__control/reset`

清空 captures、请求序号和全部 config，恢复默认值。

```bash
curl -X POST http://127.0.0.1:43123/__control/reset
```

```json
{ "ok": true }
```

### `POST /__control/config`

部分更新配置，未传字段保持不变。未知字段会被拒绝（400），避免拼写错误静默生效。

```bash
curl -X POST http://127.0.0.1:43123/__control/config \
  -H 'content-type: application/json' \
  -d '{"failFirst":1,"failStatus":503}'
```

```json
{
  "ok": true,
  "config": {
    "status": null,
    "delayMs": 0,
    "failFirst": 1,
    "failStatus": 503,
    "sseChunkSize": 0,
    "forceSse": false,
    "echoText": null,
    "dropAfterChunks": 0
  }
}
```

配置项：

| 字段 | 类型 | 默认 | 说明 |
|---|---|---|---|
| `status` | `2xx` 或 `4xx/5xx`，或 `null` | `null` | 强制 HTTP 状态。`>=400` 时返回对应协议的错误 envelope；`2xx` 时覆盖成功 JSON 的状态码。SSE 成功响应始终是 200。`3xx`、`204/205/304` 不支持。 |
| `delayMs` | `0..120000` | `0` | 在发送任何推理响应（包括错误响应）前延迟。适合测试客户端超时与 failover。控制接口和健康检查不受影响。 |
| `failFirst` | `0..100000` | `0` | 前 N 个推理请求返回 `failStatus`。`reset` 或再次提交包含 `failFirst` 的 config 会重置计数。 |
| `failStatus` | `400..599` | `503` | `failFirst` 使用的错误状态码。 |
| `sseChunkSize` | `0..1048576` | `0` | 把每个 SSE 帧按字节拆成多次写入。`0` 表示一帧一次写入。可能把 UTF-8 字符拆到两次写入中，但字节流本身仍然合法。 |
| `forceSse` | `boolean` | `false` | 即使客户端没有请求流式，也返回 SSE。capture 里的 `streamRequested` 仍记录客户端原始意图，`isSse` 记录实际响应形态。 |
| `echoText` | `string` 或 `null` | `null` | 覆盖响应里的回显文本。`null` 表示回显请求中的业务文本；字符串表示响应固定使用该文本。capture 始终保存请求文本，不受影响。 |
| `dropAfterChunks` | `0..100000` | `0` | 实际写入 N 次后直接销毁连接，用于测试“流中途断开/还原失败”。计数单位是写入次数；设置 `sseChunkSize` 后，一帧会被拆成多次写入。 |

### `GET /__control/captures`

返回内存中的全部推理请求：

```bash
curl http://127.0.0.1:43123/__control/captures
```

```json
{
  "captures": [
    {
      "seq": 1,
      "timestamp": "2026-12-05T12:00:00.000Z",
      "method": "POST",
      "path": "/v1/messages",
      "pathname": "/v1/messages",
      "protocol": "anthropic_messages",
      "headers": {
        "content-type": "application/json",
        "authorization": "Bearer fixture-key"
      },
      "rawBody": "{\"model\":\"fixture-model\",...}",
      "rawEncoding": "utf8",
      "bodyParsed": true,
      "bodyParseError": null,
      "body": { "model": "fixture-model" },
      "businessText": ["Hello alice@example.com"],
      "text": "Hello alice@example.com",
      "streamRequested": false,
      "isSse": false,
      "remoteAddress": "127.0.0.1"
    }
  ]
}
```

capture 字段说明：

| 字段 | 说明 |
|---|---|
| `seq` | 从 1 开始的请求序号。reset 后重新从 1 开始。 |
| `timestamp` | 接收请求时的 ISO 时间。 |
| `method` | 通常为 `POST`。 |
| `path` | 包含 query 的路径，例如 `/v1beta/models/gemini-x:streamGenerateContent?alt=sse`。 |
| `pathname` | 不含 query 的路径。 |
| `protocol` | `anthropic_messages` / `openai_chat` / `openai_responses` / `gemini_native`。 |
| `headers` | 请求头，key 已转小写。**可能包含测试用 API key，仅在内存中。** |
| `rawBody` | 原始请求体。合法 UTF-8 时是字符串。 |
| `rawEncoding` | `utf8` 或 `base64`。非法 UTF-8 时 `rawBody` 为 base64。 |
| `bodyParsed` | 请求体是否成功解析为 JSON。 |
| `bodyParseError` | 解析失败时的错误消息，否则为 `null`。 |
| `body` | 解析后的 JSON 对象；解析失败时是空对象。 |
| `businessText` | 按协议提取出的业务文本片段数组。 |
| `text` | `businessText` 以换行拼接后的文本，也是默认回显内容。 |
| `streamRequested` | 客户端是否请求了流式（`stream:true`、Gemini 流式路径或 `alt=sse`）。 |
| `isSse` | 本次实际响应是否为 SSE。错误响应、`failFirst`、`status>=400` 时为 `false`。 |
| `remoteAddress` | 请求来源地址。 |

说明：

- 只捕获四种推理 `POST` 请求；控制接口、健康检查、模型发现不进入 captures。
- 最多保留 5000 条，超出时丢弃最旧的一条；`seq` 继续递增。
- captures 只在内存中，进程退出即丢失。

### 业务文本提取范围

fixture 只提取“业务文本”，不把协议身份字段（模型名、role、工具名、ID）当作回显内容。

- **Anthropic**：`system`、`messages[].content` 中的 `text` / `thinking`、`tool_use.input`（序列化为 JSON 字符串）、`tool_result` 文本。
- **OpenAI Chat**：`messages[].content` 文本（字符串或多模态文本 part）、历史 `tool_calls[].function.arguments`。
- **OpenAI Responses**：`instructions`、`input` 字符串或消息 item 的文本 part、历史 function/custom tool 参数与工具输出文本。
- **Gemini Native**：`systemInstruction.parts[].text`、`contents[].parts[].text`、`functionCall.args` / `functionResponse.response`（序列化为 JSON 字符串）。

图片、音频、base64 媒体、签名、密文等不透明内容不参与回显。

---

## 响应形态

### 非流 JSON

| 协议 | 关键结构 |
|---|---|
| Anthropic | `{"type":"message","content":[{"type":"text","text":"<echo>"}],...}` |
| Chat | `{"object":"chat.completion","choices":[{"message":{"content":"<echo>"}}],...}` |
| Responses | `{"object":"response","status":"completed","output":[{"type":"message","content":[{"type":"output_text","text":"<echo>"}]}],...}` |
| Gemini | `{"candidates":[{"content":{"parts":[{"text":"<echo>"}],"role":"model"},"finishReason":"STOP"}],...}` |

### SSE

Anthropic：

```text
event: message_start
data: {"type":"message_start","message":{...}}

event: content_block_start
data: {"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}

event: content_block_delta
data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"..."}}

event: content_block_stop
data: {"type":"content_block_stop","index":0}

event: message_delta
data: {"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":1}}

event: message_stop
data: {"type":"message_stop"}
```

OpenAI Chat：

```text
data: {"object":"chat.completion.chunk","choices":[{"index":0,"delta":{"role":"assistant"}}]}

data: {"object":"chat.completion.chunk","choices":[{"index":0,"delta":{"content":"..."}}]}

data: {"object":"chat.completion.chunk","choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}

data: [DONE]
```

OpenAI Responses：

```text
event: response.created
data: {"type":"response.created","response":{"status":"in_progress",...}}

event: response.output_item.added
data: {"type":"response.output_item.added","item":{...}}

event: response.output_text.delta
data: {"type":"response.output_text.delta","delta":"..."}

event: response.completed
data: {"type":"response.completed","response":{"status":"completed",...}}
```

Gemini Native：

```text
data: {"candidates":[{"content":{"parts":[{"text":"..."}],"role":"model"},"index":0}]}

data: {"candidates":[{"content":{"parts":[{"text":"..."}],"role":"model"},"finishReason":"STOP","index":0}],"usageMetadata":{...}}
```

注意：

- 只有 Chat SSE 以 `data: [DONE]` 结束；Responses 以 `response.completed` 结束。
- 业务文本会被拆成多个 delta，客户端需要按协议拼接；拼接结果应等于原始回显文本/占位符。
- `sseChunkSize` 只影响字节级写入粒度，不改变事件内容。

---

## 把网关 provider 指向 fixture

在 AI Toolbox Gateway 里新建或编辑一个供应商：

1. **Base URL** 填 `http://127.0.0.1:<端口>`，不要带 `/v1/messages`、`/v1/chat/completions` 这类具体路径，也不要带尾部 `/`。
2. **目标协议 / API 格式** 选下面四种之一：
   - `anthropic_messages`
   - `openai_chat`
   - `openai_responses`
   - `gemini_native`
3. **API Key** 随便填一个非空值（例如 `fixture-key`）；fixture 不校验认证。
4. 不要启用 “full URL / 完整 URL” 之类的开关，除非你确实要使用完整路径；完整 URL 模式下网关不会自动追加协议默认路径。
5. 模型名可以填任意值。fixture 会从 Anthropic/Chat/Responses body 的 `model` 字段或 Gemini 路径的 `models/<model>` 段读取；模型发现接口统一广告 `fixture-model`。

网关会按 provider 的目标协议，把请求打到 fixture 的对应路径：

| fixture 实际收到的路径 | provider 目标协议 | 典型入站 CLI |
|---|---|---|
| `/v1/messages` | `anthropic_messages` | Claude Code `/anthropic/v1/messages` |
| `/v1/chat/completions` | `openai_chat` | Kimi `/kimi/v1/chat/completions`；Claude Code 转 Chat |
| `/v1/responses` | `openai_responses` | Codex `/openai/v1/responses` |
| `/v1beta/models/<model>:generateContent` | `gemini_native` | Gemini CLI `/gemini/v1beta/models/...` |

如果入站协议与 provider 目标协议不同，网关会先做协议转换；fixture 看到的始终是**目标协议**请求，回显文本则来自转换后的业务文本。

### 建议的 live 测试流程

1. 启动 fixture，记下 `LISTENING` 端口。
2. 按上面的方式配置 provider，并让某个 CLI 的流量走网关。
3. 在网关里开启数据脱敏，配置一条会命中请求正文的规则（例如邮箱）。
4. 从 CLI 发送包含敏感文本的请求。
5. 读取 `GET /__control/captures`：
   - `rawBody` / `text` 中应出现 `__AITB_PRIV_<16 hex>__`，而不是原值；
   - 不应出现被脱敏的原值。
6. 检查客户端最终收到的响应：
   - fixture 回显的是占位符；
   - 网关还原后，客户端应看到原值。
7. 用 `failFirst` + `failStatus` 验证 failover；用 `dropAfterChunks` 验证流中途断开时的还原/失败处理。

---

## failover、断流与流式测试

### failover

让前 2 个请求返回 503，之后恢复正常：

```bash
curl -X POST http://127.0.0.1:43123/__control/config \
  -H 'content-type: application/json' \
  -d '{"failFirst":2,"failStatus":503}'

curl -X POST http://127.0.0.1:43123/__control/reset
```

注意：

- `failFirst` 只对推理请求计数，不包括控制/健康/模型发现。
- 失败请求也会进入 captures，`isSse` 为 `false`。
- 再次提交包含 `failFirst` 的 config 会重置已服务计数。

### 断流

在第 3 次写入后销毁连接：

```bash
curl -X POST http://127.0.0.1:43123/__control/config \
  -H 'content-type: application/json' \
  -d '{"dropAfterChunks":3}'
```

如果同时设置 `sseChunkSize`，计数按实际写入次数而非事件帧数计算。例如：

```bash
curl -X POST http://127.0.0.1:43123/__control/config \
  -H 'content-type: application/json' \
  -d '{"sseChunkSize":8,"dropAfterChunks":4}'
```

表示每 8 字节写入一次，第 4 次写入后断开。

### 强制流式

```bash
curl -X POST http://127.0.0.1:43123/__control/config \
  -H 'content-type: application/json' \
  -d '{"forceSse":true}'
```

即使请求体没有 `stream:true`，响应也会是 SSE。适合验证“上游强制流式、客户端要非流 JSON”的聚合路径。

### 延迟

```bash
curl -X POST http://127.0.0.1:43123/__control/config \
  -H 'content-type: application/json' \
  -d '{"delayMs":1500}'
```

---

## 自测

```bash
node scripts/privacy-live-fixture/smoke.mjs
```

自测会：

- 在随机端口启动 fixture；
- 检查健康、根路径和两个模型发现接口；
- 对四种协议分别发送 JSON 与 SSE 请求，断言回显文本；
- 检查 captures 的数量、序号、路径、协议、`isSse`、原始 body 和业务文本；
- 检查 reset、`echoText`、`failFirst`/`failStatus`、`forceSse`、`sseChunkSize`、`dropAfterChunks`、`delayMs`、`status`；
- 检查非法配置与非法 JSON 请求；
- 全部通过时退出码为 `0`，否则为 `1` 并打印失败原因。

本次验证结果：

```text
12 checks passed
EXIT_CODE=0
```

---

## 已知限制

- **不支持 WebSocket。** 目前只实现 HTTP/JSON/SSE。Codex Responses WebSocket 路径不能使用这个 fixture。
- 不实现 `/v1/responses/compact`、Ollama `/api/chat`、Anthropic Bedrock/Vertex 等特殊路径；这些请求会返回 404。
- 只做文本回显，不生成工具调用、结构化输出、thinking / thoughtSignature、图片、音频或引用。
- 不校验认证、API key、请求头语义或模型名。
- 不模拟真实供应商的 token 计数；`usage` 字段是粗略估算，仅用于结构完整性。
- 不模拟安全过滤、限流、上下文窗口、供应商方言或真实错误码。
- 不支持 gzip / zstd / deflate 等压缩响应；网关默认使用 `Accept-Encoding: identity`，所以正常路径不受影响。
- 只有单个 choice / candidate，没有并行工具调用。
- `status >= 400` 时即使客户端请求流式，也返回非流错误 JSON；SSE 成功响应固定 200。
- captures 只存在内存，进程退出即丢失；最多 5000 条。
- 请求体上限 16 MiB，控制接口请求体上限 1 MiB。

---

## 安全边界

- 只绑定 `127.0.0.1`，不对局域网或公网监听。
- 控制接口没有认证；任何能访问本机端口的进程都能读取 captures、修改配置或 reset。
- captures 会保存完整请求头（可能包含测试用 API key）和请求正文，但**不写磁盘**，也不会发送到任何外部服务。
- stderr 只输出错误摘要，不输出请求正文。
- 不要把本服务暴露到不可信网络；测试完成后及时停止进程。