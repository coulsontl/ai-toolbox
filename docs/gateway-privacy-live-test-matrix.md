# Gateway 隐私/脱敏 Live 测试用例矩阵

状态：**待执行**（本文只定义用例与判定，不代表已实测）
适用版本：`main` 分支，隐私 P1-2 / P1-3 完成后的实现。
配套 fixture：`scripts/privacy-live-fixture/`（四协议 HTTP/JSON/SSE 本地上游，不含 WebSocket）。

---

## 1. 范围与边界

### 1.1 本矩阵要验证什么

在真实 dev 实例上，通过 CDP 驱动 UI、通过真实协议请求经过网关，验证：

- 隐私总开关关闭时，既有链路完全不受影响；
- 内置规则、自定义规则、动作、词表、白名单、`keep_key_shape` 的实际效果；
- 本地规则模型（AstrLink Guard / 插件模型）的启用、下载、严格失败、Preview/Log 只跑规则；
- Provider 级 `skip_privacy`、`route_to`、failover、`block` 优先级；
- Anthropic Messages、OpenAI Chat、OpenAI Responses、Gemini Native 四种协议的 JSON/SSE 请求与代表性跨协议转换；
- 请求详情、JSONL、原值 reveal 的观测边界；
- P1-2 模型严格失败、P1-3 `response.id` / `previous_response_id` 续接。

### 1.2 本矩阵不验证什么

- 不验证真实供应商的鉴权、限流、模型能力、计费或方言；fixture 只回显文本。
- 不验证 WebSocket（fixture 不实现）。WS 用例仅列为可选，未具备独立 WS 夹具时标 `BLOCKED`。
- 不验证 Antigravity 纳入 `supported_mvp()`；其原生路由存在，但不在本轮支撑集合。
- 不把单元测试结果当成本矩阵的 PASS 证据；每个用例必须有真实请求、fixture captures 和客户端响应。

### 1.3 入口路由与 CLI 归属

`GatewayCliKey::supported_mvp()` 有 8 个 CLI 值；隐私矩阵按 9 条入口路由覆盖（Codex 有 Responses 与 Chat 两条）：

| 入口 | CLI 归属 | 目标协议基线 |
|---|---|---|
| `/anthropic/v1/messages` | Claude Code（**禁止写 provider，live 不使用**） | Anthropic |
| `/claude-desktop/v1/messages` | Claude Desktop | Anthropic |
| `/openai/v1/responses` | Codex | OpenAI Responses |
| `/openai/v1/chat/completions` | Codex | OpenAI Chat |
| `/grok/v1/responses` | Grok | OpenAI Responses |
| `/kimi/v1/chat/completions` | Kimi | OpenAI Chat |
| `/gemini/v1beta/models/<model>:generateContent` | Gemini CLI | Gemini Native |
| `/gemini/v1beta/models/<model>:streamGenerateContent` | Gemini CLI | Gemini Native |
| `/workbuddy/v1/chat/completions` | WorkBuddy | OpenAI Chat |
| `/codebuddy/v1/chat/completions` | CodeBuddy | OpenAI Chat |

硬性约束：

- **禁止对 `claudecode` 做任何写操作**（provider create/update/apply/delete、model、config、engage/restore）。Anthropic 入口的 live 测试改走 `claude-desktop` provider；不得已必须用 Claude Code 时，只允许只读命令。
- 不允许点击“应用 / 接管”，不允许让 provider create 写入真实 CLI 配置文件。只创建 DB provider，让网关直接按 CLI 归属选到它。
- 若某个 provider 表单保存时自动应用，立即停止该组，改用隔离 OS 用户/独立配置根，或标记 `BLOCKED`；不要污染当前机器的真实 CLI 配置。

---

## 2. 环境、隔离与夹具

### 2.1 隔离变量

在项目外建运行目录，例如：

```text
D:\Temp\aitb-privacy-live-<runid>\
  data\
  control.json
  evidence\
  app.stdout.log
  app.stderr.log
  fixture.stdout.log
```

启动 app 前设置（PowerShell）：

```powershell
$root = "D:\Temp\aitb-privacy-live-<runid>"
$env:AI_TOOLBOX_DATA_DIR = Join-Path $root "data"
$env:AI_TOOLBOX_CONTROL_FILE = Join-Path $root "control.json"
$env:AI_TOOLBOX_GATEWAY_PORT = "<随机 20000-60000，且不等于 37123>"
$env:AI_TOOLBOX_CDP_PORT = "<随机空闲端口，例如 9333>"
```

要求：

- `AI_TOOLBOX_DATA_DIR` 必须是绝对路径；未设置时会落到真实 `%APPDATA%\com.ai-toolbox`，属于污染，直接判环境失败。
- `AI_TOOLBOX_CONTROL_FILE` 必须指向本次运行目录；否则 `aitoolbox` 可能读到用户真实发现文件。
- 启动前确认没有其他 dev 实例占用 Vite 5173；不能并发跑两个本矩阵实例。
- 建议用临时 `TAURI_CONFIG` 覆盖 `identifier`（如 `com.ai-toolbox.privacy-live.<runid>`）。如果启动器不支持该覆盖，记录为环境限制，但**数据目录与控制文件隔离不可省**。
- 模型下载用例需要 HTTP(S) 出口；离线时 MODEL-02 的 download/error 子项标 `BLOCKED`，其余用例不受影响。

### 2.2 启动顺序

1. 启动 fixture：

```bash
node scripts/privacy-live-fixture/server.mjs --port 0
# stdout: LISTENING <port>
```

2. 启动 app（带 CDP）：

```bash
node scripts/dev-debug.mjs
# 等 `pnpm inspect wait` 成功；冷启动可能 ~14s
```

3. 在 app 中启动 Gateway（UI 开关），确认 `gateway status` running=true。
4. 按 §2.4 创建 provider；只创建，不应用、不接管。
5. 用 `aitoolbox status --json` 确认控制面读取的是本次 `AI_TOOLBOX_CONTROL_FILE`。

### 2.3 Fixture 契约（本矩阵依赖）

控制接口：

- `GET /__health` → `{ok:true}`
- `POST /__control/reset` → 清空 captures/config
- `POST /__control/config` → 部分更新：`status`、`delayMs`、`failFirst`、`failStatus`、`sseChunkSize`、`forceSse`、`echoText`、`dropAfterChunks`
- `GET /__control/captures` → `{captures:[...]}`

capture 关键字段：`seq`、`path`、`protocol`、`headers`、`rawBody`、`body`、`businessText`、`text`、`streamRequested`、`isSse`。

协议路径：`/v1/messages`、`/v1/chat/completions`、`/v1/responses`、`/v1beta/models/<model>:generateContent|:streamGenerateContent`。

每个用例开始前执行 `POST /__control/reset`；需要 failover 时再设置 `failFirst`。fixture 的 `failFirst` 只在一次 config 生命周期内计数，重置或重新提交 `failFirst` 会归零。

### 2.4 Provider 基线

所有 provider 的 Base URL 都指向同一个 fixture，API Key 用占位值（如 `fixture-key`），模型名用 `fixture-model`；**不要带具体路径，不要用 full URL 模式**。

| Provider 别名 | CLI | 目标协议 | 用途 |
|---|---|---|---|
| `CL-AN` | Claude Desktop | Anthropic | Anthropic JSON/SSE |
| `CL-CH` | Claude Desktop | OpenAI Chat | Anthropic→Chat 转换 |
| `CX-RS` | Codex | OpenAI Responses | Responses JSON/SSE、P13、P12 |
| `CX-CH` | Codex | OpenAI Chat | Responses→Chat / Chat 入站 |
| `CX-AN` | Codex | Anthropic | Responses→Anthropic 转换 |
| `GM-GM` | Gemini CLI | Gemini Native | Gemini JSON/SSE |
| `KM-CH` | Kimi | OpenAI Chat | Chat JSON/SSE |
| `KM-RS` | Kimi | OpenAI Responses | Chat→Responses 转换 / forced SSE |
| `CX-RS-1` | Codex | OpenAI Responses | failover 第一候选 |
| `CX-RS-2` | Codex | OpenAI Responses | failover 第二候选 |

说明：

- `CL-AN` 用 Claude Desktop 而不是 Claude Code，遵守 §1.3 禁令。
- 跨协议 provider 通过 provider 的 API 格式/目标协议字段设置；如果 UI 不提供，用 provider 编辑的 `meta.apiFormat`（`anthropic_messages` / `openai_chat` / `openai_responses` / `gemini_native`）设置，仍只改 DB，不应用。
- `CX-RS-1` / `CX-RS-2` 用同一 Base URL、不同 provider id，候选顺序按卡片 `sort_index`；failover 用例前先把 `per_provider_retry_count` 和 `max_retry_count` 设为 0，避免同 provider 重试掩盖跨 provider 顺序。
- 可选路由冒烟（不计入主用例数）：`CD-AN`（Claude Desktop→`/claude-desktop`）、`GK-RS`（Grok→`/grok`）、`WB-CH`（WorkBuddy）、`CB-CH`（CodeBuddy）；各发一条带邮箱的 JSON 请求，确认路由可达、capture 路径正确。

### 2.5 清理

- 停 app、fixture，确认无残留进程；删除本次临时运行目录。
- 如果下载过模型，删除本次 data 目录即可；不要动用户真实数据目录。
- 如果创建过 provider，只删本次隔离 DB 中的记录；不要对真实 CLI 执行 restore/apply。
- 确认 `%APPDATA%\com.ai-toolbox` 与 `~/.ai-toolbox/control.json` 的 mtime/内容未变化；若变化，立即停止并报告环境污染。
- 把控制面 `approval_mode` 恢复为默认 `always_ask`（如测试中改过）。

---

## 3. 证据标准与判定

### 3.1 证据包

每个用例写入 `evidence/<CASE-ID>/`：

| 文件 | 内容 |
|---|---|
| `ui-before.png` / `ui-after.png` | 关键 UI 状态（开关、保存后、详情） |
| `request.json` | 实际发往网关的 method/path/headers/body（可脱敏测试密钥） |
| `client-response.txt` | 客户端实际收到的状态码与 body（SSE 保存原始字节） |
| `captures.json` | fixture 对该用例的完整 captures |
| `detail.json` | 请求详情（`proxy_gateway_request_log_detail` 或 UI 详情导出） |
| `jsonl-extract.json` | 按 trace_id 从 JSONL 提取的隐私/请求体片段 |
| `result.md` | PASS/FAIL/BLOCKED + 实际值 + 预期差异 |

### 3.2 统一判定

- **上游 body**：以 fixture `captures[].rawBody` 为准，不在客户端响应里猜。
- **客户端**：状态码、body/SSE 拼接文本必须与期望一致；客户端不应看到占位符（除非该用例专门验证占位符）。
- **详情**：`matched_values`、`warned_values`、`blocked`、`provider_skipped`、`route_to`、`model_used`、`model_failed`、`rules`、`hits[]` 至少检查本用例相关字段。
- **JSONL**：隐私开启且非 skip/route_to 的请求，日志副本不得出现原始敏感值；skip/route_to 不保存 body/headers。隐私关闭时日志按普通链路保存，允许原文。
- **block**：上游 captures 必须为 0；客户端 400；错误信息不得包含原值。
- **skip/route_to**：客户端拿到原文；详情不出现 hits/reveal；不保存 body/headers。
- **模型失败**：请求阶段返回 400 `privacy_request_blocked`，message 为 `privacy_model_failed: <code>`；不得重试或 failover；Preview/Log 不受影响。
- 任何“看起来对但没有 fixture capture / 客户端响应 / 详情证据”的结果，一律不算 PASS。

### 3.3 敏感值与环境

测试值全部是合成值；fixture 的 Authorization 头可以出现 `fixture-key`，报告里不要出现真实 Key。JSONL/详情导出中只能出现合成值或占位符。

---

## 4. 测试数据与公共请求

### 4.1 合成语料

| 代号 | 值 | 说明 |
|---|---|---|
| `EMAIL` | `alice@example.com` | 邮箱 |
| `EMAIL_NEG` | `git@github.com:owner/repo.git` | 非邮箱 |
| `IP4` | `192.168.1.20` | IPv4 |
| `IP_NEG` | `1.2.3.4` | 版本号样式，不应命中 |
| `APIKEY` | `sk-proj-AbCdEfGhIjKlMnOpQrStUvWx` | 凭据 |
| `JWT` | `eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.signature123456` | 凭据 |
| `PEM` | `-----BEGIN RSA PRIVATE KEY-----\nMIIBVwIBADANBgkqhkiG9w0BAQEFAASC\n-----END RSA PRIVATE KEY-----` | 私钥 |
| `PASSWORD` | `password=MySecret99` | 密码 |
| `CONN` | `postgres://alice:MySecret99@db.example:5432/app` | 连接串 |
| `PHONE` | `13800138000` | 手机号 |
| `IDCARD` | `11010519491231002X` | 身份证 |
| `BANK` | `4111 1111 1111 1111` | 银行卡 |
| `SSN` | `457-55-5462` | SSN |
| `PASSPORT` | `passport: AB1234567` | 护照 |
| `IBAN` | `DE89370400440532013000` | IBAN |
| `BIRTHDAY` | `birthday: 1990-05-20` | 生日 |
| `MAC` | `de:ad:be:ef:12:34` | MAC |
| `SERIAL` | `Serial No.: AB123456` | 序列号 |
| `USERNAME` | `/home/alice` | 用户名路径 |
| `HOSTNAME` | `hostname: build-server-01` | 主机名 |
| `BUCKET` | `s3://acme-prod-data/key.json` | 存储桶 |
| `CUSTOM` | `PROJECT-X-SECRET-42` | 自定义字面量 |
| `MODEL_PII` | `张伟` | 模型识别用姓名 |

### 4.2 请求基线

- 非流式 Responses：`POST /openai/v1/responses`，body `{"model":"fixture-model","input":"<text>"}`。
- 流式 Responses：同上，增加 `"stream":true`。
- 其他协议按 §1.3 的入口路径与对应 provider。
- 每个请求带唯一 `x-aitb-test-case: <ID>` 头，便于日志定位；fixture 不校验该头。
- SSE 客户端必须完整读取到终态（`message_stop` / `[DONE]` / `response.completed` / Gemini 最终帧）再判定；中途错误按失败记录。

### 4.3 公共前置与清理宏

- `RESET-PRIVACY`：在隐私设置中恢复默认（总开关按用例需要；内置 4 条默认开启；其余关闭；无自定义规则/词/白名单；`route_to` 空；模型关闭；`keep_key_shape` 关），保存后回读 `aitoolbox privacy settings --json` 确认。
- `RESET-FIXTURE`：`POST /__control/reset`。
- `RESET-PROVIDERS`：恢复 provider 的 `skip_privacy` 为 false、顺序/重试参数回基线。
- 每个用例结束：截图、保存证据、执行 `RESET-FIXTURE`；需要时执行 `RESET-PRIVACY`/`RESET-PROVIDERS`。

---

## 5. UI 操作配方（CDP）

- 只通过真实导航 Tab 进入页面；不要用 `location.hash` 改路由。
- 每次查询元素都过滤 `offsetParent !== null`，避免 KeepAlive 隐藏页面/旧 modal。
- antd `Select` 用 `mousedown` 打开，再点可见的 `.ant-select-item-option`；不要只 `.click()`。
- React 受控输入用原生 `HTMLInputElement.prototype.value` setter + `input` 事件；`textarea` 同理。
- 保存后必须回读设置（`aitoolbox privacy settings --json` 或 `window.__TAURI_INTERNALS__.invoke`），不能只看 UI 文案。
- 关键 UI 选择器（实现已提供）：
  - `#gateway-privacy-toggle-label`
  - `#privacy-builtin-<id>`（18 个）
  - `#privacy-keep-key-shape`
  - `#privacy-model-enable`
  - `[data-privacy-kind="<KIND>"]`
  - `[data-privacy-route-to]`
  - 规则 modal 的 Tabs：内置/模型/动作/词/自定义/白名单/测试。
- 请求详情在 Gateway → 请求记录 → 打开请求 → “数据脱敏”；“显示原值”按钮只在点击后调用 reveal。

---

## 6. 用例表

说明：P0 为发布阻断；P1 为高风险；P2 为补充。所有用例默认在隔离实例执行。

### 6.1 ENV（环境与基线）

| ID | P | 前置/操作 | 请求/检查 | 期望 | 证据/清理 |
|---|---|---|---|---|---|
| ENV-01 | P0 | 按 §2.1 启动 app，不配置隐私 | `aitoolbox status --json`；检查 data/control 路径 | running=true；dataDir/control 均在本次临时目录；本次随机端口生效，生产端口 37123 未被这次实例占用 | 保存 status/路径；清理见 §2.5 |
| ENV-02 | P0 | 启动 fixture | `/__health`、`/__control/reset`、四种协议各一条 smoke | 健康 200；reset 后 captures=0；四条请求均 200 且 captures 路径正确 | `captures.json`；RESET-FIXTURE |
| ENV-03 | P0 | 按 §2.4 创建 provider；启动 Gateway | 四个主协议各发一条无敏感文本请求 | 均 200；fixture 收到对应路径；gateway status running | provider 列表/截图；不改真实 CLI |

### 6.2 UI（真实点击与回读）

| ID | P | 前置/操作 | 期望 | 证据/清理 |
|---|---|---|---|---|
| UI-01 | P0 | 打开 Gateway 设置 → 数据脱敏；总开关 off→on→off；刷新/重进 | 状态文案对应 Disabled/Enabled；回读 `enabled` 与 UI 一致；off 后请求不产生占位符 | 截图 + settings 回读；恢复 off |
| UI-02 | P0 | 打开“管理” → 内置页；逐个切换 18 个开关两次；打开 `keep_key_shape`；保存；重开 | 4 个默认开启（credentials/private_keys/passwords/connection_strings）；email/ip 与 12 个个人项默认关；18 个开关均可切换并持久化；shape 保存后回读 true | 18 张状态截图或一项一张；回读 JSON；恢复默认 |
| UI-03 | P0 | 动作页：EMAIL=warn、PHONE=block、IP=mask、notify=on；词页添加 `ProjectX`，切换 anyCase/whole；白名单添加 `allowed@example.org`；保存 | 动作只列已启用 kind；保存后回读 actions/words/words_any_case/words_whole/allowlist/notify 一致；重开 modal 保留 | 截图 + 回读；RESET-PRIVACY |
| UI-04 | P0 | 自定义页：新增 literal/regex/prefix 各一条，填 name/value_kind/priority/pattern；保存；在“测试”页输入命中文本；再填非法 regex 保存 | 三条规则持久化；本地测试显示命中/占位符；非法 regex 返回明确校验错误且不保存；删除规则后回读消失 | 截图 + 错误文案；删除测试规则 |
| UI-05 | P1 | 模型页：查看 absent/ready/error 标签、启用开关、模型下拉、阈值滑块、下载/刷新按钮；Provider 表单查看“发送未脱敏”复选框；请求详情查看隐私块与“显示原值” | 控件可见、可操作；阈值下限 0.5、默认 0.8；skip 复选框警告文案完整；详情命中列表和 reveal 按钮符合预期 | 截图；不改真实配置 |

### 6.3 RULE（18 个内置规则逐项）

组公共前置：`RESET-PRIVACY` 后只开启目标 builtin；action=mask；模型关闭；provider=`CX-RS`；请求 `POST /openai/v1/responses`，`input="<正例> ; <反例>"`；fixture 默认回显；`RESET-FIXTURE`。
组公共期望：上游 body 中正例变为 `__AITB_PRIV_<16 hex>__`，反例保留；客户端拼接文本等于原正例+反例（已还原）；详情 `rules.<id>` 计数 ≥1，`hits[].kind` 为目标 kind；JSONL 无原始正例。证据 `evidence/RULE-xx`；清理 `RESET-PRIVACY`。

| ID | P | builtin | 正例（应命中） | 反例（应保留） | 关键期望 |
|---|---|---|---|---|---|
| RULE-01 | P0 | credentials | `Authorization: Bearer sk-proj-AbCdEfGhIjKlMnOpQrStUvWx`；`JWT` | `sk-hynix-third-quarter-profit` | hits 含 API_KEY/TOKEN；JWT 与 sk- 均遮；负例保留 |
| RULE-02 | P0 | private_keys | `PEM` | `the private key is rotated` | PEM 整块遮；普通短语保留 |
| RULE-03 | P0 | passwords | `PASSWORD` | `password: string`；`cache_key = "user_list_v1"` | 仅真实口令遮；类型说明/缓存键保留 |
| RULE-04 | P0 | connection_strings | `CONN` | `postgres://postgres:postgres@db.example/app` | 仅密码段遮；默认口令保留；用户/主机保留 |
| RULE-05 | P0 | email | `EMAIL` | `EMAIL_NEG`；`assets/icon@2x.png` | 仅邮箱遮；`git@host:path` 与文件名保留 |
| RULE-06 | P0 | ip | `IP4`；`2001:db8::1` | `IP_NEG`；`Chrome/120.0.6099.109` | IPv4/IPv6 遮；版本号样式保留 |
| RULE-07 | P1 | phone | `PHONE` | `order_id: 13912345678` | 仅裸手机号遮；订单号保留 |
| RULE-08 | P1 | id_card | `IDCARD` | `110105194912310021` | 合法校验位遮；错误校验位保留 |
| RULE-09 | P1 | bank_card | `BANK` | `4111111111111112` | Luhn 合法遮；Luhn 错误保留 |
| RULE-10 | P1 | ssn | `SSN` | `000-12-3456`；`666-12-3456` | 有效 SSN 遮；明显无效段保留 |
| RULE-11 | P1 | passport | `PASSPORT` | `passport office` | 带号码遮；普通词保留 |
| RULE-12 | P1 | iban | `IBAN` | `DE00370400440532013000` | 校验位有效遮；无效保留 |
| RULE-13 | P1 | birthday | `BIRTHDAY` | `birthday: 2099-01-01`；`1990-02-30` | 合理生日遮；未来/非法日期保留 |
| RULE-14 | P1 | mac | `MAC` | `ff:ff:ff:ff:ff:ff`；`00:00:00:00:00:00` | 普通 MAC 遮；全 F/全 0 保留 |
| RULE-15 | P1 | serial | `SERIAL` | `serial port` | 带编号遮；普通词保留 |
| RULE-16 | P2 | username | `USERNAME` | `/home/node`；`/Users/Shared` | 个人 home 遮；共享目录保留 |
| RULE-17 | P2 | hostname | `HOSTNAME` | `hostname: localhost` | 具体主机遮；localhost 保留 |
| RULE-18 | P2 | bucket | `BUCKET` | `s3://my-bucket` | 具体桶遮；过短/通名桶保留 |

> 说明：个人规则依赖校验/上下文，若负例实际被命中，记录为“规则误报”并保留证据，不要为了让用例通过而修改期望。RULE-05/06 是默认关闭的凭据类，先开启再测。

### 6.4 CUSTOM（自定义规则）

组公共：`RESET-PRIVACY`；只开启目标自定义规则；action=mask；模型关闭；provider=`CX-RS`；请求同 §6.3；证据/清理同组。

| ID | P | 前置/操作 | 请求 | 期望 |
|---|---|---|---|---|
| CUSTOM-01 | P0 | literal 规则 pattern=`PROJECT-X-SECRET-42`，priority=300，value_kind=`PROJECT_SECRET` | `prefix PROJECT-X-SECRET-42 suffix` | 整体字面量遮；同大小写变体不遮；详情 by=rule，kind=PROJECT_SECRET |
| CUSTOM-02 | P0 | regex 规则 `(?P<secret>REQ-[0-9]{6})` | `id=REQ-123456; id=REQ-12345` | 仅 `REQ-123456` 遮；命中范围是命名组；短号保留 |
| CUSTOM-03 | P1 | prefix 规则 `ghp_`；actions `GITHUB_TOKEN=warn` | `token=ghp_AbCdEfGhIjKlMnOp`；`token=ghp_short` | 长 token 整体命中但 action=warn → 上游原文、详情 warned；短 token 不命中 |
| CUSTOM-04 | P1 | 两条重叠规则：literal `SECRET-ABC123` priority=300；regex `SECRET-[A-Z0-9]+` priority=200；另加非法 regex `[` / prefix `ab` / 重复 id 三条 | `SECRET-ABC123` | 只生成一个占位符，高优先级规则胜出，详情只记一次；非法/重复规则保存返回校验错误且不落库 |

### 6.5 ACTION（动作）

组公共：`RESET-PRIVACY`；只启用 EMAIL（必要时 IP/PHONE）；provider=`CX-RS`；请求同 §6.3。

| ID | P | 配置 | 请求 | 期望 |
|---|---|---|---|---|
| ACTION-01 | P0 | EMAIL=mask | `EMAIL` | 上游占位符；客户端原文；详情 matched、action=mask；JSONL 无原文 |
| ACTION-02 | P0 | EMAIL=warn | `EMAIL` | 上游原文；客户端原文；详情 warned=1、hits action=warn；JSONL 日志副本仍为占位符（日志强制 mask） |
| ACTION-03 | P0 | EMAIL=block | `EMAIL` | 客户端 400 `privacy_request_blocked`，message 含 kind EMAIL/rule email；上游 0；详情 blocked；无原文 |
| ACTION-04 | P0 | 子请求 A：EMAIL=warn、IP=mask、PHONE=block；子请求 B：移除 block，白名单 `alice@example.com`，请求 EMAIL+IP | A：`EMAIL IP PHONE`；B：`EMAIL IP` | A：block 优先，400，0 上游；B：EMAIL 被白名单保护不遮，IP 遮；详情 B 无 EMAIL hit |

### 6.6 WORD（脱敏词与白名单）

| ID | P | 配置 | 请求 | 期望 |
|---|---|---|---|---|
| WORD-01 | P1 | words=`ProjectX`；anyCase=off；whole=off | `ProjectX projectx` | 仅 `ProjectX` 遮；`projectx` 保留 |
| WORD-02 | P1 | words=`ProjectX`；anyCase=on；whole=off | `ProjectX projectx PROJECTX` | 三种大小写都遮；详情 by=word |
| WORD-03 | P1 | words=`secretword`、`敏感词`；whole=on | `a secretword b secretwords`；`这是敏感词。这是敏感词语` | 整词边界命中 `secretword`/`敏感词`；`secretwords`/`敏感词语` 保留（按实际边界语义记录） |
| WORD-04 | P1 | words=`ProjectX`；allowlist=` ProjectX-allowed `、`Alice@Example.com`（大小写/trim 测试）；另提交空词/重复词 | `ProjectX ProjectX-allowed`；`alice@example.com`（email 规则同时开启） | 独立 `ProjectX` 仍遮；`ProjectX-allowed` 因白名单子串保护不遮；`alice@example.com` 被白名单保护；空词/重复词按实现去重或拒绝，记录实际行为；详情无对应 hit |

### 6.7 SHAPE（keep_key_shape）

| ID | P | 配置 | 请求 | 期望 |
|---|---|---|---|---|
| SHAPE-01 | P1 | `keep_key_shape=off`；credentials 开启 | `APIKEY` | 上游为纯 `__AITB_PRIV_<16>__`；客户端还原原文；详情 placeholder 无前缀 |
| SHAPE-02 | P1 | `keep_key_shape=on`；credentials 开启 | `APIKEY` | 上游保留可识别前缀（如 `sk-proj-`）+ 占位符标记；客户端仍还原完整原文；详情 placeholder 仍遮住主体 |
| SHAPE-03 | P2 | 同上；再关闭 shape；同一值发两次；打开日志 body 存储 | `APIKEY` 两次 | shape on/off 都不改变客户端还原值；同一值占位符稳定可复现；日志副本不含完整原文；未识别前缀不保留 |

### 6.8 MODEL（模型生命周期）

| ID | P | 前置/操作 | 请求/检查 | 期望 |
|---|---|---|---|---|
| MODEL-01 | P0 | 模型 off；EMAIL 开；`MODEL_PII` 姓名 | `EMAIL MODEL_PII` | 只遮 EMAIL；`MODEL_PII` 原文；详情 model_used/model_failed 均为空；无模型进程/无模型错误 |
| MODEL-02 | P0 | 初始 absent；打开模型页，点击下载；观察 downloading/进度；等待 ready；再模拟一次下载错误（临时不可达代理/断网）后重试 | UI 状态、模型文件、请求 | absent→downloading→ready；ready 后文件完整；错误时可显示 error + 重试，重试可恢复；网络不可用则本子项 BLOCKED，记录原因 |
| MODEL-03 | P1 | 模型 ready + enabled；规则全部关闭；阈值 0.8；请求 `MODEL_PII` 与 `EMAIL`；若有插件模型，再选插件模型重复一次 | `MODEL_PII`；`EMAIL` | 内置模型：至少一个命中，上游占位符，客户端还原；详情 model_used=astrlink-guard，hits by=model；阈值调高后命中减少/不变（记录实际）。插件模型 ready：model_used=`plugin:<id>:<model>`，命中/还原一致；插件权重缺失或加载失败归 P12-02 的插件分支 |
| MODEL-04 | P1 | 模型 ready + enabled；规则关闭；打开“测试”页输入 `MODEL_PII`；再发真实请求；若使用插件模型，记录插件扫描次数 | 预览 vs 请求 | 预览/local test 不触发模型（无 model hit、无 model_failed、插件扫描计数不变）；真实请求 model_used 有值；日志副本不因预览产生模型命中 |

### 6.9 P12（模型严格失败，P1-2）

组公共：EMAIL 规则开启；模型 enabled；provider=`CX-RS`；请求一条带 EMAIL 的 Responses JSON；上游预期 0 次（除 Preview/Log 子项）。模型失败后必须恢复模型文件/插件配置。

| ID | P | 触发方式 | 期望 |
|---|---|---|---|
| P12-01 | P0 | 模型文件缺失（absent，未下载） | 400 `privacy_request_blocked`，message=`privacy_model_failed: unavailable`；上游 0；不重试/failover；详情 model_failed=unavailable；Preview 仍只跑规则 |
| P12-02 | P0 | 保留原文件副本，把 `model_int8.onnx` 覆写为同尺寸垃圾；若有插件模型，另做权重缺失/插件启动失败 | 内置：400 `privacy_model_failed: load`；上游 0；详情 model_failed=load；恢复文件后 ready。插件：同样 fail-closed 为 `load`（或插件声明的更具体错误），不得回退到规则结果 |
| P12-03 | P1 | 插件 stub 在 hello 后返回错误/崩溃 | 400 `privacy_model_failed: inference`；上游 0；恢复插件后正常 |
| P12-04 | P1 | 插件 stub 单次扫描 sleep >2s | 400 `privacy_model_failed: timeout`；上游 0；恢复插件后正常 |
| P12-05 | P1 | 插件 stub 返回超过截断阈值的文本 | 400 `privacy_model_failed: truncated`；上游 0；恢复插件后正常 |
| P12-06 | P0 | 模型 unavailable；子请求 A：EMAIL=block；子请求 B：EMAIL=mask | A：400 错误含 kind EMAIL/rule email，上游 0，详情无 model_failed（begin 阶段 block 先返回）；B：400 `privacy_model_failed: unavailable`，详情 model_failed=unavailable（prepare 阶段） |

> P12-03/04/05 需要插件模型 stub；没有 stub 时标 `BLOCKED`，不能用 cargo 单测替代 live 证据。

### 6.10 SKIP（Provider 级不脱敏）

组公共：EMAIL 开启；provider=`CX-RS`（failover 用 `CX-RS-1/2`）；请求同 §6.3；skip 通过 Provider 表单复选框修改并保存。

| ID | P | 配置/步骤 | 期望 |
|---|---|---|---|
| SKIP-01 | P0 | 同一 provider：先 skip=on 发请求，再 skip=off 发请求 | on：上游原文、客户端原文、详情 provider_skipped=<provider>、matched=0、log_redacted=true、无 body/headers；off：上游占位符、客户端原文、详情正常 hits |
| SKIP-02 | P0 | skip=on；EMAIL=block | 客户端 400；上游 0；block 优先，不因 skip 放行；无原文 |
| SKIP-03 | P0 | skip=on；模型 enabled 但 absent；EMAIL 开 | 200 原文；不出现 `privacy_model_failed`；详情 provider_skipped；证明显式 skip 不运行模型 |
| SKIP-04 | P0 | `CX-RS-1` skip=on（第一）、`CX-RS-2` skip=off（第二）；重试参数=0；fixture `failFirst=1, failStatus=500`；请求 EMAIL | 200；captures[0] 原文+500，captures[1] 占位符+200；最终详情按 masked 尝试（provider_skipped 空、hits≥1）；客户端原文；无 failover 循环 |
| SKIP-05 | P0 | `CX-RS-1` skip=off（第一）、`CX-RS-2` skip=on（第二）；重试=0；fixture `failFirst=1`；请求 EMAIL | 200；captures[0] 占位符+500，captures[1] 原文+200；详情 provider_skipped=第二 provider、matched=0；客户端原文；无二次脱敏 |

### 6.11 ROUTE（route_to）

组公共：route_to 写入目标模型名（如 `route-model`）；目标模型的候选 provider 由同一 CLI 的 provider 列表决定；只用标准 HTTP/SSE；请求 EMAIL。

| ID | P | 配置/步骤 | 期望 |
|---|---|---|---|
| ROUTE-01 | P0 | A：route_to 空；B：route_to=`route-model` 但请求不含敏感值 | A：正常遮 EMAIL；B：不触发 route_to，原文发送，详情无 route_to 标记 |
| ROUTE-02 | P0 | route_to=`route-model`；`CX-RS-1/2` 两个候选都 skip=on；请求 EMAIL | 上游 model 被改写为 `route-model`，EMAIL 原文；客户端原文；详情 route_to=`route-model`，无 hits/body；JSONL 不存 body/headers |
| ROUTE-03 | P0 | 同上但 `CX-RS-2` skip=off（部分候选不满足） | 不 reroute：上游仍是原 model，EMAIL 占位符；客户端原文；详情无 route_to；证明“所有候选都 skip”才生效 |
| ROUTE-04 | P1 | 两个候选都 skip；route_to 目标；重试=0；fixture `failFirst=1, failStatus=500`；请求 EMAIL | 客户端 5xx（记录实际状态码）；captures 只有 raw 目标模型尝试；详情保留 route_to 标记；不得出现二次 masked 重试；JSONL 无原文 |
| ROUTE-05 | P1 | A：EMAIL=warn + route_to 安全目标；B：EMAIL=block + route_to 安全目标 | A：不 reroute，上游原文，详情 warned、无 route_to；B：400，上游 0，block 优先，无 route_to |
| ROUTE-06 | P1 | 目标模型无可用候选（禁用全部目标 provider）；请求 EMAIL | 不 reroute；按正常规则 mask；上游原 model 收到占位符；客户端还原；详情无 route_to；不得因目标不可用发送原文 |

### 6.12 P13（response ID 续接，P1-3）

组公共：使用 Responses provider；首轮成功响应带 `id`（fixture `resp_fixture_<seq>`）；次轮带 `previous_response_id`；首轮与次轮之间按用例切换 skip/route 与 provider。

| ID | P | 步骤 | 期望 |
|---|---|---|---|
| P13-01 | P0 | skip=on 首轮非流式 EMAIL；关闭 skip；次轮同一 provider/同一 session 发 `previous_response_id` + 无敏感文本 | 次轮 200；fixture 次轮 body 含 `previous_response_id`；请求走规则 mask；详情正常；无 history 错误 |
| P13-02 | P0 | skip=on 首轮 SSE；关闭 skip；次轮同 session 带 `previous_response_id` | 次轮 200；fixture 含 previous_response_id；SSE 字节可正常解析；observer 不改写首轮/次轮字节 |
| P13-03 | P0 | route_to 安全目标首轮非流式 EMAIL；清除 route_to/skip；次轮同 session 带 `previous_response_id` | 次轮 200；fixture 含 previous_response_id；走 masked 路由；详情无 route_to |
| P13-04 | P1 | route_to 安全目标首轮 SSE；次轮换 session；第三轮换 provider 后带首轮 response id | 次轮 400 `privacy_history_scope_mismatch`；第三轮 400 `privacy_history_missing`；两次上游 0；无原文泄漏 |

### 6.13 PROTO（协议与流式）

组公共：EMAIL 规则；action=mask；模型关闭；每个用例单独 `RESET-FIXTURE`；client 读取完整终态。

| ID | P | 入口 / Provider | 形态 | 期望 |
|---|---|---|---|---|
| PROTO-01 | P0 | `/claude-desktop/v1/messages` / `CL-AN` | JSON | fixture 收到 `/v1/messages`；EMAIL 占位；客户端 Anthropic content 还原原文 |
| PROTO-02 | P0 | 同上 | SSE | fixture `message_start..message_stop`；客户端拼接文本=原文；占位符不泄漏 |
| PROTO-03 | P0 | `/kimi/v1/chat/completions` / `KM-CH` | JSON | fixture 收到 `/v1/chat/completions`；客户端 choices 文本还原 |
| PROTO-04 | P0 | 同上 | SSE | fixture Chat SSE；客户端 delta 拼接=原文；`[DONE]` 完整 |
| PROTO-05 | P0 | `/openai/v1/responses` / `CX-RS` | JSON | fixture 收到 `/v1/responses`；客户端 output_text 还原 |
| PROTO-06 | P0 | 同上 | SSE | fixture Responses SSE；客户端拼接=原文；`response.completed` 终态 |
| PROTO-07 | P0 | `/gemini/v1beta/models/fixture-model:generateContent` / `GM-GM` | JSON | fixture 收到 Gemini 路径；客户端 parts 文本还原 |
| PROTO-08 | P0 | 同上 `:streamGenerateContent` | SSE + `sseChunkSize:1` | 占位符被任意字节拆分仍能还原；客户端拼接=原文；fixture `isSse=true` |
| PROTO-09 | P1 | `/claude-desktop/v1/messages` / `CL-CH` | JSON 跨协议 | 上游 `/v1/chat/completions`；客户端 Anthropic 结构还原；EMAIL 无泄漏 |
| PROTO-10 | P1 | `/kimi/v1/chat/completions` / `KM-RS`；`forceSse:true`，客户端非流式 | JSON（聚合） | 上游 SSE；客户端得到聚合 JSON；fixture `streamRequested=false/isSse=true`；原文还原 |
| PROTO-11 | P1 | `/openai/v1/responses` / `CX-AN` | JSON 跨协议 | 上游 `/v1/messages`；客户端 Responses 结构还原；EMAIL 无泄漏 |

> 可选路由冒烟：按 §2.4 的 5 个可选 provider 各发一条 JSON 请求，确认入口可达、capture 路径正确，不新增 case ID。

### 6.14 TURN（多轮与 known values）

| ID | P | 步骤 | 期望 |
|---|---|---|---|
| TURN-01 | P0 | 同一 EMAIL 连发两次独立请求（无 previous_response_id） | 两次上游占位符完全一致；客户端均还原；证明确定性占位符 |
| TURN-02 | P0 | 第一轮 EMAIL 非流式；第二轮带 `previous_response_id`、无敏感文本 | 第二轮 200；上游收到 previous_response_id；无 history 错误 |
| TURN-03 | P0 | 第一轮 EMAIL；第二轮换 `session_id` 请求头（或 body `metadata.session_id`）；第三轮禁用首轮 provider、改用同 CLI 的另一个 provider 后带首轮 id | 第二轮 400 `privacy_history_scope_mismatch`；第三轮 400 `privacy_history_missing`；两次上游 0 |
| TURN-04 | P1 | Responses 请求带 `tools` + 历史 `function_call.arguments` / `function_call_output.output`，参数中含 EMAIL；走 JSON 与 SSE 各一次 | 上游工具参数/工具输出中的 EMAIL 为占位符；客户端文本/工具结果还原原文；详情 hits 至少 `kind/rule_id/action` 正确（当前 `PrivacyHit` 契约没有 path 字段；若需定位到工具路径属可观测性增强）；JSONL 无原文 |

### 6.15 LOG（观测与日志）

| ID | P | 步骤 | 期望 |
|---|---|---|---|
| LOG-01 | P0 | 请求日志开、store bodies 关；发 EMAIL 请求；按 trace_id 读 JSONL/详情 | 详情有 privacy matched/hits；JSONL 有隐私元数据；无请求/上游 body；无原始 EMAIL |
| LOG-02 | P0 | 请求日志开、store request/response bodies 开；发 EMAIL 请求 | JSONL 的 request/upstream/response body 均为占位符副本，不含原始 EMAIL；`log_redacted=true`；详情可定位 |
| LOG-03 | P0 | 发 EMAIL 请求；详情点“显示原值”看到原文；重启 app/gateway；重开同一请求详情 | 首次 reveal 显示原文；重启后显示“原值已过期或不可用”；reveal 不写 JSONL/DB |

### 6.16 OFF（关闭路径回归）

| ID | P | 配置/步骤 | 期望 |
|---|---|---|---|
| OFF-01 | P0 | 总开关 off；EMAIL 规则保留；发 EMAIL 请求 | 上游原文；客户端原文；无占位符；详情无 privacy 块/无 matched；无通知；日志正常 |
| OFF-02 | P0 | 总开关 off；模型 enabled 但 absent；发 EMAIL + MODEL_PII | 200；原文；不启动模型、不报 `privacy_model_failed`；详情无 privacy |
| OFF-03 | P0 | 总开关 off；同时配置 provider skip、route_to、logs body、previous_response_id；发 EMAIL；再发空 GET `/openai/v1/models` | 上游原文、model 不变、previous_response_id 原样转发；无 provider_skipped/route_to 标记；日志按普通链路保存；空 GET 无 privacy failed |

### 6.17 CLI（aitb 控制面 Live E2E）

依据 `tauri/src/control_api/AGENTS.md` Hard Rule 15 与 Live E2E SOP：新增/修改的命令不能只靠单测。本组在隔离实例、默认 `always_ask` 下执行；`aitoolbox` 使用 `cli/target/debug/aitoolbox.exe`，并设置同一个 `AI_TOOLBOX_CONTROL_FILE`。只改 settings/privacy/gateway settings，不写 provider、不碰 `claudecode`。

| ID | P | 步骤 | 期望 |
|---|---|---|---|
| CLI-01 | P0 | `aitoolbox status --json`；`aitoolbox settings --json`；`aitoolbox privacy settings --json`；`aitoolbox gateway settings --json` | 退出码 0；settings 中 WebDAV/S3 凭据与 URL userinfo 为 `***`；privacy 返回配置原文（这是用户自己的配置，不能通用脱敏）；gateway settings 与 UI 回读一致；响应中无 token |
| CLI-02 | P0 | 默认 always_ask；用 `privacy settings --json-body` 提交一个可逆字段（如 `words_any_case`），在桌面审批弹窗点“允许”；再 GET 回读；再用 `settings` / `gateway settings` 各提交一个已知字段并回读 | 命令退出码 0；审批弹窗出现且允许后写入；GET 看到新值；恢复原值；三条命令均走既有后端命令，不出现重复解析/双写；拒绝路径不绕过审批 |
| CLI-03 | P1 | 对同一隐私写操作在审批弹窗点“拒绝”（或设置 `read_only` 后重试）；再提交未知顶层字段 | 拒绝/只读返回退出码 4，`error.code=approval_denied`/`read_only`；未知字段返回 400/退出码 5；不产生写入；恢复默认 always_ask |

> 复用性门禁同时执行：`pnpm run test:control-api-reuse` 与 `cd tauri && cargo test --lib control_api --jobs 2`。它们不能替代本组 live E2E。

### 6.18 WS（可选，fixture 不支持则 BLOCKED）

| ID | P | 步骤 | 期望 |
|---|---|---|---|
| WS-01 | P2 | 独立 WS 夹具（若有）走 Responses WS，EMAIL 规则 | 请求/响应还原正确；无原文落日志；否则 BLOCKED |
| WS-02 | P2 | WS + skip / 隐私 off | skip 原文、off 零侵入；WS 的 skip/route_to response ID 续接当前未实现，记录为已知边界 |

---

## 7. 组合策略与执行顺序

### 7.1 高风险组合覆盖

不追求全笛卡尔积；以下高风险组合必须由指定用例覆盖：

| 组合 | 覆盖用例 |
|---|---|
| 隐私 off × 模型 on/absent × 正常请求 | OFF-02、OFF-03 |
| 隐私 off × provider skip + route_to + previous_response_id | OFF-03 |
| 隐私 on × 模型 off × 四协议 JSON/SSE | PROTO-01..08、SKIP-01 |
| 隐私 on × 模型 absent × 规则请求 | P12-01 |
| 隐私 on × 模型 ready × 规则请求 | MODEL-03 |
| 隐私 on × 模型 absent × skip provider | SKIP-03 |
| 隐私 on × block × skip provider | SKIP-02 |
| 隐私 on × route_to 安全/部分/失败 | ROUTE-02/03/04 |
| 隐私 on × block × route_to | ROUTE-05 |
| skip/route × 非流式/SSE × response ID | P13-01..04 |
| warn × 上游原文 × 日志副本 | ACTION-02 |
| shape on/off × 客户端还原 | SHAPE-01/02 |

### 7.2 建议顺序（减少实例重启）

1. ENV：隔离启动、fixture、provider、Gateway。
2. CLI：`status`/`settings`/`privacy settings`/`gateway settings` 的 Live E2E（默认 always_ask）。
3. OFF：先证明关闭路径零侵入。
4. RULE：18 条内置规则（模型关闭）。
5. CUSTOM / ACTION / WORD / SHAPE。
6. PROTO / TURN / LOG（模型关闭）。
7. MODEL-02 下载；MODEL-03/04；P12 严格失败（需破坏/恢复模型文件）。
8. SKIP（含 failover）与 ROUTE。
9. P13 response ID 续接。
10. WS 可选。
11. 清理与快照核对。

### 7.3 实例分组

- **实例 A（模型关闭）**：ENV、CLI、UI、RULE、CUSTOM、ACTION、WORD、SHAPE、PROTO、TURN、LOG、OFF。
- **实例 B（模型 ready）**：MODEL-03/04。
- **实例 C（模型破坏）**：P12；测完恢复文件或直接丢弃隔离 data 目录。
- **实例 D（skip/route）**：SKIP/ROUTE/P13；需要两个候选 provider 与 failover 参数。
- 同一实例内不因单个用例重启 app；只 `RESET-FIXTURE`/`RESET-PRIVACY`/`RESET-PROVIDERS`。需要改模型文件的用例单独分组，避免污染其他结果。

### 7.4 执行 Agent 分组（避免单实例 Vite 端口冲突，串行执行）

- **A 组**：ENV、CLI、UI、OFF、PROTO、TURN、LOG（32 例）。
- **B 组**：RULE、CUSTOM、ACTION、WORD、SHAPE（33 例）。
- **C 组**：MODEL、P12、SKIP、ROUTE、P13（25 例）。

三组都使用独立隔离 data/control 目录，串行执行（同一时间只能有一个 dev 实例占用 Vite 5173）。每组结束必须停 app/fixture 并核对真实配置未变。

---

## 8. P1-2 / P1-3 专项判定

### 8.1 P1-2 模型严格失败

- 触发时机：
  - `begin` 阶段：block 动作在模型准备前直接拒绝；响应无 model_failed。
  - `prepare` 阶段：无 block 时模型失败，请求被阻断，详情记录 model_failed。
- 错误码：`unavailable` / `load` / `inference` / `timeout` / `truncated`。
- 响应：400，`error_category=privacy_request_blocked`，message=`privacy_model_failed: <code>`。
- 上游：0 次；不重试、不 failover。
- Preview / Log 副本：只跑规则，不因模型失败阻断，不写 model_failed。
- 显式 skip provider：不运行模型，模型失败不阻断；block 仍优先。由 SKIP-02/03 验证。

### 8.2 P1-3 response ID 续接

- Session 解析优先级：请求头 `session_id` / `x-ai-toolbox-session-id` / `x-session-id` / `x-conversation-id` / `chatgpt-conversation-id`；其次 body `metadata.session_id` / `metadata.conversation_id`；再次 `x-codex-turn-metadata.session_id`；最后连接级 fallback。本矩阵统一用 `session_id` 头，便于复现。
- 登记：skip/route_to 的成功响应，登记 `response.id` 或顶层 `id`；namespace=`<namespace>:<provider>:<response_id>`，session scope，30 分钟 TTL，最多 2048。
- 同 provider + 同 session：允许 `previous_response_id`；上游收到原值。
- 不同 provider：`privacy_history_missing`；不同 session：`privacy_history_scope_mismatch`。
- SSE：observer 只读转发，字节不变；空行/`[DONE]`/非 JSON 忽略；buffer 超限停止观察但不影响转发。
- 隐私关闭：不登记、不校验，`previous_response_id` 原样转发（OFF-03）。
- WebSocket：当前不登记 skip/route_to response ID；WS 用例只验证转发/隐私，不验证续接。

---

## 9. 执行记录与报告模板

每个用例记录：

```text
ID:
优先级:
结果: PASS / FAIL / BLOCKED
实际状态码:
实际上游 body（关键片段）:
客户端结果（关键片段）:
详情字段:
JSONL 结论:
证据目录:
备注/复现命令:
清理是否完成:
```

汇总：

```text
总用例: 90（+2 可选 WS）
PASS: n
FAIL: n
BLOCKED: n
按组: ENV/CLI/UI/RULE/CUSTOM/ACTION/WORD/SHAPE/MODEL/P12/SKIP/ROUTE/P13/PROTO/TURN/LOG/OFF
失败是否阻断发布:
未验证项及原因:
环境是否残留/是否污染真实配置:
```

失败处理：

- 先复现并区分“产品缺陷 / 夹具缺陷 / 用例假设错误”。
- 产品缺陷记录精确请求、状态码、captures、客户端、详情、trace_id；不在报告里粘贴真实凭据。
- 夹具缺陷修 fixture 或在用例标 BLOCKED，不修改产品期望迁就夹具。
- 同一失败不要原样重试超过一次；先分析根因。

---

## 10. 假设与待确认

1. Fixture 的四协议/控制接口按 `scripts/privacy-live-fixture/README.md` 工作；WebSocket 不在此夹具范围。
2. dev 启动器支持 `AI_TOOLBOX_DATA_DIR` / `AI_TOOLBOX_CONTROL_FILE` / `AI_TOOLBOX_GATEWAY_PORT`；`identifier` 覆盖若不可用，记录为环境限制，但数据/控制文件隔离必须成立。
3. Provider 创建只写隔离 DB，不应用/接管真实 CLI 配置；`claudecode` 写操作被禁止，Anthropic 入口改用 Claude Desktop provider。
4. 插件模型的 `inference` / `timeout` / `truncated` 需要可注入故障的插件 stub；没有 stub 时 P12-03/04/05 标 BLOCKED。
5. `supported_mvp()` 是 8 个 CLI 值；Codex 的 Responses/Chat 两条入口单独计；Antigravity 路由存在但不在本轮支撑集合，只做可选冒烟。
6. JSONL 的 `response_body` 应为脱敏后的日志副本；如果实测出现原文，按 P0 安全缺陷记录，不把它解释为“客户端本来就会看到原文”。
7. 模型下载依赖网络；离线时 MODEL-02 的下载/错误子项标 BLOCKED，其他用例继续。
8. 所有 UI 操作由执行 Agent 通过 CDP 完成；主控不直接连接 CDP/看截图，只审查证据文件与结果。
9. `PrivacyHit` 当前只有 `placeholder/kind/rule_id/by/action/preview/original_len`，没有请求路径字段；TURN-04 不应因此判脱敏功能失败。若要定位“命中发生在 system 还是 tool 参数”，需新增路径上下文（增强项）。