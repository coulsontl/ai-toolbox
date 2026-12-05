# Gateway / 插件页「人格管理」Live 测试矩阵

状态：**待执行**（本文只定义用例与判定，不代表已实测）
适用版本：`main` 分支，`plugins/personas.rs` + `PluginPersonasView` 当前实现。
配套 fixture：`scripts/privacy-live-fixture/`（网关改写验证用；人格本身不依赖脱敏）。

---

## 1. 范围与边界

### 1.1 要验证什么

在真实隔离 dev 实例上，用 CDP 驱动插件页的「人格」Tab，验证：

- 人格引擎 enable/disable、托盘显示、active persona、apply target、mode、scope、overrides、skip subagents；
- 新建/编辑/删除/排序/搜索/刷新/侧栏计数；
- Import（Markdown / 本地目录 / agent-purge / GitHub）、预览、push 到 CLI；
- `aitoolbox persona` 全部子命令（list/get/create/update/delete/use/mode/enable/disable/settings/import/push/targets）；
- 网关请求的真实改写：Anthropic / Chat / Responses / Gemini 的 replace / strict / append / off；
- 通过 WSL 临时根目录验证 CLI prompt 写入，**不碰 Windows 宿主的真实 CLI 配置**。

### 1.2 不验证什么

- 不验证真实 CLI 启动后的模型行为；只验证 prompt 文件/预设与网关 body。
- 不验证 GitHub 内容质量；GitHub import 只验证流程与结果，网络不可用时标 `BLOCKED`。
- 不验证托盘菜单的视觉/点击（仅验证 `showInTray` 设置持久化与引擎联动；实际托盘可选）。
- 不验证插件 Agent 自身的模型行为；仅验证 `agent:<id>` prompt target 的存在/推送（若已安装）。

### 1.3 安全红线

- **禁止对 `claudecode` 做 provider/配置/prompt 写测试**（Paseo 的 Claude Code 子 Agent 依赖它；即使 root 指向 WSL 也不要 push 到 `claudecode`）；Anthropic 网关用例用 `/claude-desktop/v1/messages` + Claude Desktop provider。
- **所有 CLI prompt 写入只落到 WSL 临时根目录**；测试前后对宿主 `~/.claude/CLAUDE.md`、`~/.codex/AGENTS.md`、`~/.gemini/GEMINI.md`、`~/.grok/AGENTS.md` 等做 SHA-256 对照，任何变化即污染，停止测试。
- 不点击“应用/接管”provider，不写真实 CLI 配置文件；只改隔离 data 目录里的 CLI root。
- 合成数据、临时 run 目录放项目外；不 commit/push。

---

## 2. 环境与隔离

### 2.1 Windows 侧

与隐私矩阵相同：独立 `AI_TOOLBOX_DATA_DIR`、`AI_TOOLBOX_CONTROL_FILE`、`AI_TOOLBOX_GATEWAY_PORT`、`AI_TOOLBOX_CDP_PORT`；单实例；`node scripts/dev-debug.mjs`；`pnpm inspect` 通过 CDP 操作。

### 2.2 WSL 侧临时根

使用 Debian：

```bash
wsl -d Debian -e bash -lc 'mkdir -p /tmp/aitb-persona-live-<runid>/{claude,codex,gemini,grok,opencode}'
```

Windows UNC：

```text
\\wsl.localhost\Debian\tmp\aitb-persona-live-<runid>\codex
\\wsl.localhost\Debian\tmp\aitb-persona-live-<runid>\gemini
\\wsl.localhost\Debian\tmp\aitb-persona-live-<runid>\claude
\\wsl.localhost\Debian\tmp\aitb-persona-live-<runid>\grok
```

在 CLI 页把对应 CLI 的根目录改到上述 UNC（只改隔离实例的 DB，不应用 provider）；若页面不便操作，用该 CLI 的控制面配置接口传 `rootDir`（只改 root，不写 provider）。不要用会顺带写 provider 的整包配置命令。验证：

```bash
wsl -d Debian -e bash -lc 'cat /tmp/aitb-persona-live-<runid>/codex/AGENTS.md'
```

如果某个 CLI 不接受 UNC root，记录该 target 为 `BLOCKED`，不要回退到宿主 `~` 目录。`persona targets --kind prompt` 里的 `targetFile` 是默认/展示路径；实际写入由该 CLI 的 root 决定，所以断言以 WSL 文件为准。

### 2.3 宿主快照

测试前记录以下文件的 SHA-256（存在才记录）：

```text
~/.claude/CLAUDE.md
~/.codex/AGENTS.md
~/.gemini/GEMINI.md
~/.grok/AGENTS.md
~/.kimi/AGENTS.md
~/.config/opencode/AGENTS.md
```

测试后逐项对比；`SAFE-01` 不通过则整轮测试作废。

### 2.4 网关/provider 基线

人格改写验证需要 provider；按隐私矩阵 §2.4 的思路，只创建隔离 DB provider，不应用：

- `CL-AN`：Claude Desktop，目标 Anthropic；
- `CX-RS`：Codex，目标 Responses；
- `KM-CH`：Kimi，目标 Chat；
- `GM-GM`：Gemini CLI，目标 Gemini。

不使用 `claudecode` provider。创建方式参考隐私矩阵 §2.4：通过隔离实例的 Tauri/控制面调用 `create_codex_provider`、`create_kimi_provider`、`create_gemini_cli_provider`、`create_claude_desktop_provider`，`settingsConfig` 指向 fixture，`meta.apiFormat` 设为目标协议；只写 DB，不点“应用/接管”。

隔离 data dir 可能从宿主 CLI 配置自动导入 official/default provider（Kimi、Gemini、Claude Desktop 等），它们的 `sortIndex` 可能排在 fixture provider 前面。创建 fixture provider 后，必须在**隔离 DB** 里禁用这些 official 行（或把 fixture provider 排到更前），防止网关回退到真实上游；记录禁用前后列表，不要读取/输出其中的凭据。实测已 applied 的 Kimi/provider 不能被禁用（返回 `The applied ... provider cannot be disabled`），此时只能把 fixture provider 的 `sortIndex` 调到更小并确认失败时不回退。

---

## 3. 证据标准

每个用例写 `evidence/<ID>/`：

| 文件 | 内容 |
|---|---|
| `ui-*.png` | 关键 UI 状态（保存前后、drawer/modal、结果） |
| `settings.json` | `aitoolbox persona settings --json` / 列表回读 |
| `personas.json` | `aitoolbox persona list --json` / `get` |
| `request.json` + `captures.json` | 网关请求与 fixture 实际收到的 body |
| `prompt-list.json` | `aitoolbox prompt list --cli <key> --json` |
| `wsl-files.txt` | WSL 临时根的文件路径/内容/SHA |
| `host-hashes.txt` | 宿主 CLI 文件测试前后 SHA-256 |
| `result.md` | PASS/FAIL/BLOCKED + 实际值 + 差异 |

判定：UI 必须真实点击并回读；网关断言以 fixture `captures[].rawBody` 为准；prompt 断言以 WSL 文件 + prompt 预设列表为准；不能只看 UI toast。

---

## 4. 测试数据

- `P1`：`-- Persona One --`，body `PERSONA_ONE_BODY`，id `persona-one`。
- `P2`：`-- Persona Two --`，body `PERSONA_TWO_BODY`，id `persona-two`。
- `P3`：`-- Persona Three --`，body `PERSONA_THREE_BODY`，id `persona-three`。
- `HOST`：宿主 system 示例（多行，避免整行被身份过滤误删）：
  `You are Claude.\nKeep this host note.`（用于 replace/strict 对照）。
- `TOOL`：`tools:[{"type":"function","function":{"name":"demo"}}]`（验证 tools 不被改）。
- 长文本 `LONG = "L".repeat(9700)`（Grok 9600 截断）。
- Markdown import 样本：

```markdown
---
id: imported-persona
name: Imported Persona
description: imported from markdown
order: 7
harness: [codex*, claude]
model: ["fixture-model"]
---
IMPORTED_BODY
```

- 本地目录样本：两个 `.md`（一个合法、一个 `README.md`、一个非法空 body），验证 imported/skipped/errors。

---

## 5. UI 操作配方

- 插件中心 →「人格」Tab；页面标题/按钮按文案匹配，查询必须过滤 `offsetParent !== null`。
- 顶部控件：`enable` 开关、`tray` 开关、active persona `Select`、applyTarget 分段按钮、mode 分段按钮、scope pill。
- 抽屉：scope mode 单选/按钮、scope targets 复选框、append position、skipSubagents、showInTray、overrides、applyTarget、syncPromptClis、Save/Cancel。
- 编辑器：id/name/description/body、advanced sortOrder/harness/model、frontmatter apply、Save / Save & Activate、Delete、Push、Preview。
- Import：GitHub / Local / Markdown 三个 Tab；overwrite 复选框；结果区 imported/skipped/errors。
- Push：目标复选、Select All / Clear All、结果列表；Grok 超限警告。
- Preview：protocol/mode/appendPosition 三个 Select、样本 JSON textarea、Use builtin sample、before/after JSON。
- antd Select 用 `mousedown`；受控输入用原生 setter；保存后回读 `aitoolbox persona settings --json`。

---

## 6. 用例表

### 6.1 ENV（环境）

| ID | P | 操作 | 期望 | 证据/清理 |
|---|---|---|---|---|
| ENV-01 | P0 | 隔离启动 app；确认 data/control/端口；启动 Gateway | 使用临时 data/control；生产配置未变；gateway running | status/路径；§2.3 |
| ENV-02 | P0 | WSL 建临时根；按 §2.4 创建 provider；建 `CL-AN/CX-RS/KM-CH/GM-GM` | provider 只写隔离 DB；不应用/不接管；宿主 CLI 文件哈希不变 | provider 列表；host-hashes |
| ENV-03 | P0 | 记录宿主 CLI 文件哈希；打开插件中心人格 Tab | 页面可加载；personas/settings 返回；无错误 | 截图/JSON；SAFE-01 |

### 6.2 UI（真实点击）

| ID | P | 操作 | 期望 |
|---|---|---|---|
| UI-01 | P0 | 切换 enable off/on；切换 tray on/off；刷新/重进 | 引擎开关持久化；tray 在引擎关闭时禁用/不可用；回读 settings 一致 |
| UI-02 | P0 | active Select 切换 P1/P2；applyTarget 切 gateway_only / gateway_and_prompts；mode 切 replace/strict/append/off | 每次保存成功；回读 activePersonaId/applyTarget/defaultMode；mode 按钮 aria-pressed 正确 |
| UI-03 | P0 | 打开 scope drawer；scope mode all→include→exclude；勾选/取消 codex、kimi 等 target；Save；重开 | 设置持久化；summary 更新；未选/已选 target 状态正确；不写 prompt 文件（gateway_only） |
| UI-04 | P0 | 新建：ID `ui-persona`、name、description、body；advanced 填 order/harness/model；Save；再 Save & Activate | 列表出现新项；字段回读一致；Save & Activate 后 active 变为该项；dirty/saved 状态正确 |
| UI-05 | P0 | 编辑 P1 的 name/body；观察 dirty；Save；搜索 `persona-two`；点刷新；看侧栏计数 | 保存后列表/侧栏更新；搜索过滤 name/id/description；刷新不丢草稿；搜索无结果显示空态 |
| UI-06 | P0 | 尝试删除最后一个人格；再创建第二个人格后删除当前激活人格 | 最后一个人格删除按钮禁用/提示；删除激活人格后 active 回退 neutral 或第一个剩余；列表更新 |
| UI-07 | P1 | 编辑 body；点 Preview；切换 protocol 四种、mode 四种、appendPosition；修改样本 JSON；点 Use builtin sample | before/after 变化；appendPosition 仅 append 可编辑；非法 JSON 显示错误；预览不保存、不改 active |
| UI-08 | P1 | 打开 Import：Local Tab 选本地临时目录（含合法/README/空 body 文件）；Markdown Tab 粘贴 frontmatter 样本；切换 overwrite | 结果区 imported/skipped/errors/total 计数合理；合法项入列表；README 跳过；空 body 归 skipped 且 reason=提示词正文为空（实现如此，不是 error）；关闭重开 modal 会清空上次结果并重新检测 |
| UI-09 | P1 | 打开 Push；查看 builtin/agent 分组；Select All/Clear All；选择 WSL root 对应的 target（不要选 claudecode） | 目标列表显示 targetFile/layer/maxChars/note；Grok 超限显示警告；取消/关闭不写入 |
| UI-10 | P1 | Scope drawer 设置 overrides（codex→P2/strict、kimi→P3/append）；设置 syncPromptClis；保存；重新打开 | overrides/syncPromptClis 持久化；stale target 警告/清理按钮按实际出现；applyTarget=gateway_only 时不写 prompt |

### 6.3 CRUD（数据与校验）

组公共：`persona list/get`；写操作走 UI/CLI；每个写操作后回读。

| ID | P | 步骤 | 期望 |
|---|---|---|---|
| CRUD-01 | P0 | list；get P1；get 不存在 id | list 含 P1/P2；get 字段完整；不存在返回 404/`not_found` |
| CRUD-02 | P0 | create 合法；create 重复 id；create 空 body；create 非法 id（含 `..`、`active`、超长） | 合法创建成功；重复返回 409 conflict；空 body/非法 id 返回校验错误且不落库 |
| CRUD-03 | P0 | update 只传 name；再只传 body；GET | 未传字段保留原值；body 更新；id 不被 URL/body 冲突改掉 |
| CRUD-04 | P1 | 用 HTTP `PUT /v1/plugins/personas/order`（`{"ids":[P2,P1,...]}`）重排；重开列表 | 顺序持久化；重复/未知 id 被忽略、未列出的已有人格按原顺序排在后面（实现不是报错）；列表/侧栏顺序一致。注意：没有 `persona reorder` CLI 子命令，也没有 UI 拖拽 |
| CRUD-05 | P0 | 创建 P3 并在 overrides 指向它；删除 P3；再删除 active P1 | overrides 中的 P3 被清理；删除 active 后回退 neutral/第一个，并清理 overrides；gateway_and_prompts 下同步回落后的人设 |
| CRUD-06 | P0 | 删除最后一个人格；删除不存在 id | 最后一个人格删除被拒绝（UI 禁用 + CLI 错误）；不存在返回 404；不误删。实测最后一项走 HTTP 500 `internal_error`（CLI exit 5），拒绝正确但语义应为 4xx（改进项） |

### 6.4 SCOPE（作用域/覆盖/子代理）

| ID | P | 步骤 | 期望 |
|---|---|---|---|
| SCOPE-01 | P0 | scopeMode=all；active=P1；请求 codex 与 kimi | 两个 target 都被改写（fixture body 均含 P1） |
| SCOPE-02 | P0 | scopeMode=include；scopeTargets=[codex]；请求 codex/kimi | codex 改写；kimi 不改写（fixture 无 persona） |
| SCOPE-03 | P0 | scopeMode=exclude；scopeTargets=[codex]；请求 codex/kimi | codex 不改写；kimi 改写 |
| SCOPE-04 | P0 | overrides codex→P2/strict；active=P1；请求 codex/kimi | codex 用 P2+strict；kimi 用 active P1 + default mode；override 优先于 active/harness |
| SCOPE-05 | P0 | skipSubagents=true；发普通请求与带 `x-openai-subagent: collab_spawn` / `x-claude-code-agent-id` 的请求 | 普通请求改写；subagent 请求不改写；关闭 skip 后 subagent 也改写 |
| SCOPE-06 | P1 | appendPosition prepend/append；scopeTargets include 含 stale 键；syncPromptClis 设置/清空 | append 模式位置正确；stale 键在 drawer 显示并可清理；清空 syncPromptClis 后不再自动写入 |

### 6.5 PREVIEW（纯内存预览）

| ID | P | 步骤 | 期望 |
|---|---|---|---|
| PREVIEW-01 | P0 | protocol 依次 anthropic/openai_chat/openai_responses/gemini | before/after 结构对应各协议；changed=true；不写 settings/gateway |
| PREVIEW-02 | P0 | mode replace/strict/append/off | replace 去身份行+前置；strict 只留人设；append 按位置；off before==after/changed=false |
| PREVIEW-03 | P0 | append 模式 prepend vs append | 人设块在 system/instructions 的前/后位置正确 |
| PREVIEW-04 | P1 | 空 body；非法样本 JSON；非对象 JSON | 明确错误提示；不调用后端写；after 为空/无结果 |
| PREVIEW-05 | P1 | 预览前后读 settings/personas/host files | 完全无变化；不触发 prompt 同步；无 WSL 写入 |

### 6.6 IMPORT

| ID | P | 步骤 | 期望 |
|---|---|---|---|
| IMPORT-01 | P0 | Markdown Tab 粘贴 frontmatter 样本，导入 | 创建 imported-persona；body/name/description/order/harness/model 正确；结果 created=1 |
| IMPORT-02 | P0 | Local Tab 选择含合法/README/空 body 的目录 | 合法创建；README 跳过；空 body 归 skipped 且 reason=提示词正文为空；skipped 不使整个命令失败 |
| IMPORT-03 | P0 | 同 id 再导入 overwrite=false；再 overwrite=true | false 进 skipped 且不覆盖；true 更新内容 |
| IMPORT-04 | P1 | frontmatter 含 id/name/title/description/order/harness/model；无 frontmatter 文件 | 元数据正确；无 frontmatter 用文件名派生 id/name；非法 id 被拒绝 |
| IMPORT-05 | P2 | GitHub 导入默认仓库/镜像/自定义 source | 网络可用时返回 imported/skipped/errors；不可用标 BLOCKED；mirror 设置持久化/可清除 |
| IMPORT-06 | P1 | **启动 app 前**设置 `AGENT_PURGE_HOME` 指向临时 personas 目录；打开 Local Tab 检测并导入 | 检测显示存在/数量；导入条目正确；未设置/空目录显示缺失/空提示 |
| IMPORT-07 | P1 | 清空 mirror；非法 GitHub URL；重复导入；覆盖 active persona | mirror 清空；URL 错误明确；覆盖 active 时按 applyTarget 同步 WSL prompt（P-A 只验 personas/settings 回读，prompt 同步由 P-B PUSH-07 统一验证） |

### 6.7 PUSH（CLI prompt 写入，WSL）

组公共：CLI roots 指向 §2.2 WSL 临时目录；宿主哈希已记录；推送后验证 WSL 文件与 `aitoolbox prompt list`。

> 若隔离环境已安装/启用了插件 Agent，追加验证 `persona push <id> --cli agent:<id>`（不进上表计数；未安装则标 BLOCKED）。

| ID | P | 步骤 | 期望 |
|---|---|---|---|
| PUSH-01 | P0 | `persona targets --kind prompt`；UI Push 目标列表 | 包含 builtin 与已安装 Agent；targetFile/layer/maxChars/note 展示；Grok maxChars=9600 |
| PUSH-02 | P0 | push P1 到 geminicli、kimi（roots 均 WSL 临时；**不碰 claudecode**；codex 留给 PUSH-03 做首次备份） | 每个 WSL 目标文件出现 P1 的 body（不是预设名）；`persona targets --kind prompt`/`prompt list` 出现预设 `Persona: <P1 name>`；宿主对应文件哈希不变；结果 success=true/action=created |
| PUSH-03 | P0 | 在 WSL codex 根预置手写 `AGENTS.md`；首次 push P1 | 创建 `Original Local Backup` 预设但**不应用**，内容为手写原文；`Persona: <P1 name>` 预设被创建并应用，WSL 文件内容变为 P1 body |
| PUSH-04 | P0 | 修改 P1 body 后再次 push 到 codex | 同名预设更新（action=updated）而非重复创建；WSL 文件内容更新；宿主不变 |
| PUSH-05 | P0 | 用 9700 字 body push 到 grok（WSL root） | WSL 文件内容按 UTF-8 字符边界截到 9600；结果 message 注明 truncated；其他 target 不受影响 |
| PUSH-06 | P1 | 同时 push 到合法 codex 与不存在 distro/不可写 target | 合法 target success；失败 target success=false/action=failed；整体不 panic、不中断其他 target |
| PUSH-07 | P1 | applyTarget=gateway_and_prompts；syncPromptClis=[codex,geminicli]；active 切 P1/P2 | 切换/改 body 自动写 WSL 对应文件；applyTarget=gateway_only 时不再写；清空 sync 后不写 |

### 6.8 CLI（`aitoolbox persona`）

组公共：隔离控制文件；默认 `always_ask`；L1/L2 通过 CDP 点击审批；写后 GET 回读；不写 `claudecode` provider。

| ID | P | 命令/步骤 | 期望 |
|---|---|---|---|
| CLI-01 | P0 | `persona list --json`；`get <id>`；`targets --kind prompt`；`targets --kind gateway` | 退出码 0；list/get 字段完整；不存在 get 返回 error.code=`not_found`（CLI 退出码 5）；prompt targets 含 `targetFile/layer/maxChars/note`，gateway targets 含 `takenOver`；无 token |
| CLI-02 | P0 | `persona create`（`--body` 或 `--file`）；重复 create；`persona update` 局部字段 | 成功/409/字段保留符合契约；审批弹窗出现并允许；写后 GET 一致 |
| CLI-03 | P0 | `persona use <id> --no-enable`；`persona use <id>`；`persona mode append`；`persona enable/disable` | no-enable 只切 active；use 打开引擎；mode 只改 defaultMode；enable/disable 只改 enabled |
| CLI-04 | P0 | `persona settings --json-body` 局部更新；`--sync-prompt-clis ""`；`--github-mirror ""`；未知字段 | 局部生效；空串清空列表/镜像；GET 一致。实测未知顶层字段被静默忽略（200），与“期望 400”不一致；是否改成严格拒绝待产品确认 |
| CLI-05 | P1 | `persona import --kind markdown --file <path>`；`persona import --kind local_dir --dir <path>`；overwrite=false/true | imported/skipped/errors 计数正确；overwrite 语义正确；审批通过 |
| CLI-06 | P1 | `persona push <id> --cli codex --cli geminicli`（WSL roots） | 结果两项 success；WSL 文件/prompt list 更新；宿主哈希不变 |
| CLI-07 | P1 | `persona delete <id>` 删除激活/最后一项；拒绝审批 | 激活删除回退/清理；最后一项拒绝；拒绝审批退出码 4 `approval_denied`；不误写 |

### 6.9 GATEWAY（真实改写）

组公共：persona enabled；provider 按 §2.4；fixture 默认回显；请求使用各协议入口；断言 `captures[].rawBody`。G-12 会临时给 P1/P2/P3 写 harness/model；结束后清空这些字段或删除临时人格，避免影响后续自动匹配。

| ID | P | 设置/请求 | 期望 |
|---|---|---|---|
| G-01 | P0 | Responses；active P1；mode replace；宿主 `instructions="You are Claude.\nKeep this host note."` | instructions = P1 前置 + `Keep this host note.`（只删除 `You are Claude.` 那一行；`strip_identity` 按行过滤，整行匹配才会删）；tools/model/stream 不变 |
| G-02 | P0 | 同上；mode strict | instructions 只含 P1；host note 删除；非文本/工具字段保留 |
| G-03 | P0 | 同上；mode append；appendPosition=prepend | P1 在 host 前；host 原文保留 |
| G-04 | P0 | 同上；mode append；appendPosition=append | P1 在 host 后 |
| G-05 | P0 | mode off；engine disable；两子请求 | 两种都不改写，fixture body 与原始一致 |
| G-06 | P0 | Chat；messages 含 system 与 developer；mode replace | 首个系统消息被改写；developer 内容保留（实测被并入 system，作为独立 role 不保留，属网关归一化）；tools 不变 |
| G-07 | P0 | Anthropic；system 为块数组，其中一个 text 块带 `cache_control`；mode replace | 文本块去身份行（按行）+前置 P1；原 text 块的 `cache_control` 仍在；tool 块保留 |
| G-08 | P0 | Anthropic；mode strict | 仅 P1 文本块 + 非文本块；cache_control 保留在 P1 块上（按实际） |
| G-09 | P0 | Gemini；systemInstruction 与 system_instruction 两种键；mode replace | 对应键的 parts 前置 P1；其他 parts/tools 保留 |
| G-10 | P0 | scope all/include/exclude 三组；codex/kimi 两 target | 只有 include 命中或 exclude 未命中的 target 被改写；未命中 body 不变 |
| G-11 | P0 | overrides codex→P2/strict；active P1；codex/kimi | codex 用 P2 strict；kimi 用 P1 default；override 优先 |
| G-12 | P0 | ① P1/P2 都设 harness=`codex*`，P2 sortOrder 更小；② 再加 P3 设 model=`fixture-model`；分别请求；再发 `x-openai-subagent: collab_spawn`；skipSubagents 开/关 | ① 同分 harness 按 sortOrder 选 P2（再按 id）；② model 得分 4 > harness 2，选 P3；skipSubagents 开时 subagent 请求不改写，关时按普通请求改写 |
| G-13 | P1 | 发 `/kimi/v1/chat/completions`，带 `x-magpie-caller-agent: codex`；同时 overrides codex→P2/strict | 目标键被 header 覆盖为 codex，使用 P2+strict；不带 header 时仍按 kimi/P1 处理 |

### 6.10 SAFE（环境安全）

| ID | P | 检查 | 期望 |
|---|---|---|---|
| SAFE-01 | P0 | 对比 §2.3 宿主文件 SHA-256 | 全部不变；任何变化即 FAIL/停止 |
| SAFE-02 | P0 | 停 app/fixture；检查残留进程、临时 WSL/Windows 目录、真实 `%APPDATA%\com.ai-toolbox` | 无残留；真实数据 mtime 不变；审批模式回到 always_ask |

---

## 7. 执行顺序与分组

1. ENV + WSL 临时根 + 宿主快照 + provider/Gateway。
2. UI（含 CRUD/Scope/Preview/Import 入口）。
3. PUSH（WSL roots；先做 backup/更新/截断，再做 partial failure）。
4. CLI（含审批、settings、import、push、delete）；结束后恢复 `active=P1`、引擎开启、mode/scope 基线。
5. GATEWAY（四协议 × 模式 × scope/override/harness）。
6. SAFE + 清理。

建议拆成两个串行 Agent（避免 Vite 5173 冲突）：

- **P-A**：ENV、UI、CRUD、SCOPE、PREVIEW、IMPORT（37 例：3+10+6+6+5+7）。
- **P-B**：PUSH、CLI、GATEWAY、SAFE（29 例：7+7+13+2）。

两组都使用独立隔离 data/control 目录；同一时间只跑一个 dev 实例。

---

## 8. 判定与报告模板

每个用例记录：

```text
ID:
结果: PASS / FAIL / BLOCKED
UI 操作:
实际 settings/personas:
实际 fixture body 关键字段:
WSL 文件/prompt list:
宿主哈希:
证据目录:
备注/复现:
清理:
```

汇总：

```text
总用例: 66
PASS/FAIL/BLOCKED:
按组: ENV/UI/CRUD/SCOPE/PREVIEW/IMPORT/PUSH/CLI/GATEWAY/SAFE
宿主 CLI 文件是否变化:
WSL 临时目录是否清理:
未验证项及原因:
```

失败处理：

- 先判断是否是“目标/上下文不明确”而不是子 Agent 偏差；如果是，补清晰目标后重试一次。
- 产品缺陷记录精确请求/响应/fixture body/prompt 文件；不修产品、不改期望迁就实现。
- WSL 写入失败先确认 UNC/root 是否被应用接受，再标记 BLOCKED；不要回退到宿主 `~`。
- 同一失败不原样重试超过一次；先分析根因。

---

## 9. 假设与待确认

1. 隔离 dev 实例可以设置每个 CLI 的根目录到 `\\wsl.localhost\Debian\...`；若某 CLI 不接受 UNC，记录 BLOCKED。
2. `persona push` 的 prompt 写入确实使用 CLI root，而不是硬编码宿主 `~`；若实测写宿主，立即停止并判 P0 安全问题。
3. Agent prompt target（`agent:<id>`）只在已安装/启用对应插件 Agent 时出现；不安装时仅验证 builtin targets。
4. GitHub import 依赖网络；离线时 IMPORT-05 标 BLOCKED，其余导入用例用本地/Markdown。
5. 托盘的实际菜单不纳入断言；只验证 `showInTray` 设置与引擎联动。
6. 人格改写不会修改 `tools` / `model` / `stream`；若发现被改，按产品缺陷记录。