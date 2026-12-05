# AI Toolbox Live E2E 验证手册（草稿）

状态：**流程沉淀**；具体功能结果见各测试矩阵与当次证据目录，本文件只记录可复用的做法。
适用：Gateway 隐私/脱敏、插件页人格管理，以及后续类似的「真实 dev 实例 + CDP UI + 真实协议请求」验证。

---

## 1. 目标与原则

- **真实实例**：启动隔离 `tauri dev`，不只用单测/CLI。
- **真实 UI**：CDP 点击开关、填写字段、打开抽屉/弹窗、切换组合；查询必须过滤不可见元素。
- **真实协议**：向网关发送 Anthropic / OpenAI Chat / OpenAI Responses / Gemini 请求，fixture 记录上游实际收到的 body。
- **先枚举再执行**：先写矩阵（ID、优先级、步骤、期望、证据），再逐条跑；矩阵本身要 review。
- **证据优先**：UI 截图 + 回读 JSON + fixture capture + 文件哈希；不接受只看 toast 或子 Agent 总结。
- **安全边界**：不写真实 CLI 配置；CLI prompt 写入只落 WSL 临时根；不写 `claudecode`；不 commit/push。

---

## 2. 隔离启动清单

### 2.1 Windows 进程环境

在启动 dev 实例前设置：

```powershell
$root = "D:\Temp\aitb-live-<feature>-<runid>"
$env:AI_TOOLBOX_DATA_DIR = "$root\data"
$env:AI_TOOLBOX_CONTROL_FILE = "$root\control.json"
$env:AI_TOOLBOX_GATEWAY_PORT = "<随机 20000-60000，避开 37123>"
$env:AI_TOOLBOX_CDP_PORT = "<空闲端口>"
```

启动：

```powershell
node scripts/dev-debug.mjs
```

启动后先确认：

```powershell
aitoolbox.exe status --json
```

`dataDir` 必须是临时目录，`running=true`，`approvalMode=always_ask`。

### 2.2 单实例与端口

- Vite 默认 `5173` 且 `strictPort`，同一时间只跑一个 dev 实例；多个验证组必须串行。
- 上一轮退出后检查 Vite/tauri 子进程是否残留；残留会让下一轮启动失败。
- Gateway 端口用随机值，避免与用户真实实例冲突。

### 2.3 宿主安全快照

测试前后记录（存在才记录）：

```text
~/.claude/CLAUDE.md
~/.codex/AGENTS.md
~/.gemini/GEMINI.md
~/.grok/AGENTS.md
~/.kimi/AGENTS.md
~/.config/opencode/AGENTS.md
```

任何变化即视为污染，停止测试并排查；人格 push 测试必须额外确认 `claudecode` 未写入。

### 2.4 WSL 临时根（仅 prompt 写入）

```bash
wsl -d Debian -e bash -lc \
  'mkdir -p /tmp/aitb-persona-live-<runid>/{claude,codex,gemini,grok,kimi}'
```

Windows 侧：

```text
\\wsl.localhost\Debian\tmp\aitb-persona-live-<runid>\codex
\\wsl.localhost\Debian\tmp\aitb-persona-live-<runid>\gemini
\\wsl.localhost\Debian\tmp\aitb-persona-live-<runid>\kimi
\\wsl.localhost\Debian\tmp\aitb-persona-live-<runid>\grok
```

把对应 CLI 的 root 指到这些 UNC；只写隔离实例 DB，不应用 provider。验证文件：

```bash
wsl -d Debian -e bash -lc 'cat /tmp/aitb-persona-live-<runid>/codex/AGENTS.md'
```

若某 CLI 不接受 UNC root，标 `BLOCKED`，不要回退到宿主 `~`。

---

## 3. 本地多协议 fixture

位置：`scripts/privacy-live-fixture/`。

```bash
node scripts/privacy-live-fixture/server.mjs --port 0
# stdout: LISTENING <port>
```

能力：

- `POST /v1/messages`（Anthropic）
- `POST /v1/chat/completions`（Chat）
- `POST /v1/responses`（Responses）
- `POST /v1beta/models/<model>:generateContent|:streamGenerateContent`（Gemini）
- 控制：`/__health`、`/__control/reset`、`/__control/config`、`/__control/captures`

典型用法：

- provider 的 Base URL 填 `http://127.0.0.1:<port>`，不要带具体路径；
- `meta.apiFormat` 设为目标协议；
- API Key 用占位值；fixture 不校验认证；
- 每次断言前 `POST /__control/reset`，然后发请求，读 `captures[].rawBody`。

能力边界：无 WebSocket、无真实工具调用、无供应商语义；Responses WebSocket / compact / Ollama 等路径不可用。

---

## 4. Provider 基线（只写隔离 DB）

在隔离实例里通过 Tauri `invoke`/控制面创建：

| 别名 | CLI | 目标协议 | 用途 |
|---|---|---|---|
| `CL-AN` | Claude Desktop | `anthropic_messages` | Anthropic JSON/SSE |
| `CX-RS` | Codex | `openai_responses` | Responses |
| `KM-CH` | Kimi | `openai_chat` | Chat |
| `GM-GM` | Gemini CLI | `gemini_native` | Gemini |

原则：

- **只创建，不应用/不接管**；不写真实 CLI 配置文件。
- 不创建/修改 `claudecode` provider（Paseo 的 Claude Code 子 Agent 依赖它）。
- 隔离 data dir 可能自动导入宿主 CLI 的 official/default provider，其 `sortIndex` 可能排在 fixture 前；创建 fixture provider 后要在隔离 DB 禁用这些行（或调整顺序），避免网关回退到真实上游。不要读取/输出这些 provider 的凭据。
- Anthropic 入口用 `/claude-desktop/v1/messages` + Claude Desktop provider，不用 `/anthropic/v1/messages`。
- 创建后先用一条无敏感文本请求确认 fixture 收到对应路径，再进入功能用例。

---

## 5. CDP UI 操作配方

优先用 `scripts/inspect-page.mjs`：

```bash
node scripts/inspect-page.mjs wait
node scripts/inspect-page.mjs eval "<expression>"
node scripts/inspect-page.mjs screenshot --out evidence/ui.png
```

若需要轻量脚本，可在临时目录放一个最小 CDP 客户端（eval + screenshot）；不要提交临时工具。

### 5.1 通用规则

- 查询节点后过滤 `offsetParent !== null`，避免点到隐藏的 keep-alive 页。
- antd `Select` 先 `mousedown` 打开下拉，再点可见 option；不要只 `click()`。
- React 受控输入用原生 setter：

```js
const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set;
setter.call(input, 'value');
input.dispatchEvent(new Event('input', { bubbles: true }));
input.dispatchEvent(new Event('change', { bubbles: true }));
```

- 断言以 `window.__TAURI_INTERNALS__.invoke('<command>')` 回读为准；UI 文案只作辅助。
- 弹窗/抽屉关闭后重新打开一次，验证持久化，不只信内存状态。
- 审批弹窗：CLI 写操作在后台运行，CDP 轮询可见的“允许本次”按钮并点击；拒绝用例点“拒绝”。

### 5.2 人格页选择器

- 插件中心 →「人格」Tab。
- 顶部：enable 开关、tray 开关、active persona Select、applyTarget `aria-label`、mode `aria-pressed`、scope pill。
- 编辑器：id/name/description/body、advanced order/harness/model、Save / Save & Activate、Delete、Push、Preview。
- 抽屉：scope mode、scope targets checkbox、append position、skipSubagents、showInTray、overrides、applyTarget、syncPromptClis、stale cleanup。
- Import：GitHub / Local / Markdown Tab；Local 路径可直接填文本；Markdown 可粘贴。
- Push：目标 checkbox、Select All / Clear All、结果 success/action/message。

---

## 6. 矩阵写法

每个功能域一张 `docs/<domain>-live-test-matrix.md`，至少包含：

1. 范围/不验证项/安全红线；
2. 环境与隔离；
3. 证据标准；
4. 测试数据；
5. UI 操作配方；
6. 用例表（ID、P、步骤、期望、证据/清理）；
7. 执行顺序与分组；
8. 判定/报告模板；
9. 假设与待确认。

用例 ID 用稳定前缀（`ENV`、`UI`、`RULE`、`PUSH`、`G` 等）；矩阵改动后重新数总数，避免正文与汇总不一致。

---

## 7. 证据目录结构

```text
<root>/evidence/<CASE_ID>/
  ui-*.png
  settings.json
  personas.json
  request.json
  captures.json
  client-response.txt
  prompt-list.json
  wsl-files.txt
  host-hashes.txt
  result.md
```

每个 `result.md`：

```text
ID:
结果: PASS / FAIL / BLOCKED
UI 操作:
实际回读:
上游 capture 关键字段:
WSL 文件/prompt list:
宿主哈希:
证据:
备注/复现:
清理:
```

---

## 8. 子 Agent 派发模板

派发前先 `list_profiles`，按实际 profile 字段创建；省略 `workspaceId`（归属当前 workspace）和 `background`；`notifyOnFinish: true`。

`initialPrompt` 必须自包含：

```text
目标：执行 <矩阵路径> 的 <组> 用例。
工作目录：<绝对路径>，禁止修改主目录/其他分支。
先读：<矩阵>、<fixture README>、<control API AGENTS.md>。
隔离：<临时 data/control/端口>；单实例；不写真实 CLI 配置；不写 claudecode。
步骤：按矩阵 ID 逐条执行；真实 UI/CDP；真实网关请求；每条写 evidence。
验证：fixture rawBody、invoke 回读、WSL 文件、宿主哈希；不允许只看 toast。
禁止：改产品代码、commit/push、应用/接管 provider、并发启动第二个 dev。
交付：逐条 PASS/FAIL/BLOCKED + 实际值 + 证据路径 + 遗留问题；不要修改期望迁就实现。
```

`<组>` 必须明确边界；多个组需要不同实例时串行派发，避免 Vite 冲突。

---

## 9. 主控验收清单

- 子 Agent 交付后，主控独立查看实际 diff/新增文件/证据，不以总结代替。
- 复跑关键命令并记录退出码；至少抽检一条 UI 截图、一条 fixture capture、一条回读 JSON。
- 宿主 CLI 文件哈希全部不变；WSL 临时目录清理；真实数据目录 mtime 不变。
- 失败先判断是目标/上下文不明确还是产品缺陷；补充上下文后重试一次，不原样重复。
- 不因测试通过就自动 commit/push；提交需用户明确授权。

---

## 10. 可复用清单（当前）

| 资产 | 用途 | 状态 |
|---|---|---|
| `scripts/dev-debug.mjs` | 启 dev + WebView2 CDP | 仓库已有 |
| `scripts/inspect-page.mjs` | CDP eval/截图/样式检查 | 仓库已有 |
| `scripts/privacy-live-fixture/server.mjs` | 四协议 fixture + captures | 新增（未提交） |
| `scripts/privacy-live-fixture/smoke.mjs` | fixture 自测 | 新增（未提交） |
| 临时 `cdp.mjs` / `request.mjs` | 极简 CDP、网关请求证据 | 当次临时，可考虑沉淀 |
| `docs/*-live-test-matrix.md` | 用例矩阵 | 新增（未提交） |
| WSL 临时 root + host hash | prompt 写入安全验证 | 可复用流程 |

---

## 11. 已知坑

- `dev-debug.mjs` 退出后 Vite 可能残留并占 5173；下一轮启动前检查。
- `strip_identity` 按行过滤：身份行和普通说明在同一行时会被整行删除；测试数据应使用多行 host prompt。
- Anthropic `/anthropic/v1/messages` 属于 Claude Code 路由；禁止写 `claudecode`，改用 Claude Desktop 路由。
- `AGENT_PURGE_HOME` 是进程环境变量，必须在启动 app 前设置。
- 人格 `reorder` 只有 HTTP `PUT /v1/plugins/personas/order`，没有 CLI 子命令/UI 拖拽；重复/未知 id 被忽略而不是报错。
- `persona push` 写入的是人格 body，不是预设名；预设名固定 `Persona: <name>`，在 prompt preset 列表中查看。
- `persona push` 首次遇到手写本地 prompt 会创建 `Original Local Backup`，但不会应用它。
- Grok prompt 上限 9600 个 Unicode 字符，按 `chars()` 截断，不按字节。
- 隐私详情 `PrivacyHit` 没有请求路径字段；看到占位符但想定位到 `system`/`tool` 参数时需要额外增强，不能把“无 path”当成脱敏失败。
- 人格导入的空 body 文件是**显式 skipped**（reason=提示词正文为空），不是 errors；矩阵应把“合法/README/空 body”区分开，不要把所有非成功项都当错误。
- fixture 每次 reset 后 response id 从 `resp_fixture_1` 重新开始；跨用例重复 id 可能让请求日志 trace id 进入 collision 分支。需要独立 trace 时，在同一用例内不要 reset，或接受 collision 并仍以 captures/client 为准。
- 跨 UTC 零点写请求日志时，可能遇到日志文件轮转/查询窗口竞态（本次 LOG-02b 未查到，log02c/d 正常）；复验用新请求，不要把单次缺失直接判产品缺陷。
- Paseo 子 Agent 先报错、随后自动恢复并正常 idle 时，可能只收到第一次 `errored` 通知，恢复后的正常完成不再发通知；不要只等通知，收尾时手工查 `get_agent_status` 和 `<root>/evidence/SUMMARY.md`。
- 已 applied 的 provider（Kimi 等）可能拒绝 `isDisabled=true`；要保证 fixture 路由，需把 fixture provider 的 `sortIndex` 调到更小，并在 failover 用例中确认不会落到真实上游。
- `persona settings` 的未知顶层字段当前被静默忽略（200），不是 400；写测试时不要只靠“字段没生效”判断失败。
- Chat 协议里 system + developer 会归一化：developer 内容并入首个 system，独立 role 不保留；这是协议适配行为，不是人格改写丢失内容。