# Control API 后端模块说明

## 一句话职责

- `tauri/src/control_api/` 是仅绑定 `127.0.0.1` 的本地 Agent 控制面：HTTP 路由、Bearer 鉴权、L0/L1/L2 风险分级、桌面授权等待、按 CLI 分发到既有 Tauri 命令、凭据脱敏，以及 `aitoolbox` 安装/状态命令。
- 它不重新实现任何 CLI 配置写入逻辑；所有 provider/model/config/prompt/gateway/plugin/settings 操作都通过 `app.state::<T>()` 调用既有 `#[tauri::command]` 实现。

## Source of Truth

- 控制面设置独立存于 SQLite `settings` 表的 `id = control_api` 行，**不要**并入 `settings/app`。`save_settings` 是全量替换，旧前端快照会把授权策略静默重置回默认值。
- 运行期状态（监听端口、Bearer Token、待授权请求）只在内存 `ControlApiState`；Token 同时写入发现文件 `~/.ai-toolbox/control.json`（Unix 0600），文件是 CLI 的唯一凭据来源。
- Token、明文 API Key、OAuth token、`plugin-auth.json` 永远不是 HTTP 响应、弹窗摘要或 Tauri 命令返回值的一部分。前端只看状态、设置和脱敏后的审批摘要。
- 各 CLI 的 provider/config/prompt 事实源仍是原模块：DB 接管型在 SQLite `cli_provider` / `cli_config`，文件型在各 CLI 的规范配置文件，运行时型在 `read_*_runtime_config` 返回的路径。控制面只是调用者。

## 核心设计决策（Why）

- **直接复用 Tauri 命令而不是抽服务层**：现有命令的参数就是 `tauri::State<'_, T>`，通过 `AppHandle::state::<T>()` 可以原样构造；这样 provider 归一化、self-loop 校验、备份、事件广播、WSL 同步、应用配置写入全部继承，避免复制一套易漂移的解析器。新增 CLI 能力时，先找既有命令，不要在 `cli_dispatch.rs` 重新写配置格式。
- **独立 Settings 行 + 默认 `always_ask`**：控制面默认开启但所有写操作都要桌面确认；模式包括 `always_ask` / `ask_high_risk` / `auto_approve` / `read_only`。`read_only` 直接拒绝写请求，不是靠前端隐藏按钮。
- **授权用 oneshot 而不是轮询**：`ApprovalHub` 注册 `requestId` + `oneshot::Sender<bool>`，HTTP handler `await` 同一个 channel；前端 `ControlApiApprovalModal` 调 `control_api_resolve_approval` 解阻塞。超时 408、拒绝 403，CLI 都映射为退出码 4。
- **本地插件 reload 的快速通道只限 L1**：`always_ask` + 用户开启 `auto_approve_local_plugin_reload` 时，只有本地目录来源、且风险为 L1 的 `plugin reload` 跳过弹窗；L2 永远需要确认。策略纯函数 `approval::decide` 必须保持可单测。
- **风险分级集中在路由层**：L0 只读；L1 可逆写（provider/model/config/prompt/reload/enable/restart/health reset）；L2 删除 provider、远程安装插件、卸载插件、插件更新（下载并执行新版本插件代码）、gateway start/stop/takeover。不要在 `cli_dispatch` 里偷偷执行未过 `approve_write` 的写操作。
- **发现文件是同机唯一凭据载体**：CLI 读取 URL + Token，绝不打印；桌面端只显示路径。服务停止/退出时必须删除自己 pid 的发现文件，避免下一次启动误读旧 Token。
- **HTTP 客户端独立**：`cli/` 不依赖 Tauri/WebView，使用 clap + 手写阻塞 HTTP/1.1；不要为了复用后端类型把 CLI 拖进 Tauri 依赖树。

## 复用白名单与反腐蚀（Hard Rule 15）

- **允许直接调用的层**：`coding/<cli>/commands`、`coding/config_patch`（TOML/YAML 整文件合并）、`coding/proxy_gateway::commands`、`coding/proxy_gateway::provider_switch`、`plugins::commands`/`installer`/`store`/`cli_integration`/`tasks::commands`/`channel_usage`/`checkin::commands`（预检可读 `checkin::store::load_config` 与 `checkin::planner::parse_hhmm`）、`workbuddy_family::channel`。除此之外不要在本目录新增配置解析器、模型目录合并器或凭据读写。
- **6 个网关接管型 CLI 的写入必须走 `provider_switch`**：`claudecode` / `claudedesktop` / `codex` / `grok` / `kimi` / `geminicli` 的 provider 创建、更新、应用、模型增删/默认模型、全局配置写入，都必须在 `apply_or_switch_provider`（应用）或 `with_gateway_reattach`（写源）内完成。控制面不得自己调用 restore/engage 命令拼流程；否则单测能过、真实 takeover 会被降级成 direct 或丢掉 aggregate 清单。
- **前端编排已下沉**：桌面端的 restore → save → re-engage 由 `proxy_gateway_begin_provider_write` / `proxy_gateway_finish_provider_write`（同一把 `DATA_DIR_CHANGE_LOCK` + `provider_switch_lock`）承担；TS 的 `providerSaveWithGatewayReengage` 在拿到 `gatewayCliKey` 时必须调这两个命令，不再自己串回调。新增页面直接传 `gatewayCliKey`。
- **脱敏只发生在响应边界**：`redact_value`/`redact_text`/`redact_json_string` 只用于 GET/LIST/日志/审批摘要/错误体。业务函数、canonical 捷径、provider test/fetch-models、PATCH 合并都必须从原始 DB 行或原始配置文件重新读取；公开 DTO 里的 `***` 永远不能进入写入或联网路径。
- **能力拒绝用稳定 code**：不支持的能力返回 `unsupported`（400），策略拒绝返回 `read_only`（403），两者都不能混用。CLI 的 `--json` 会原样透出 server code。
- **新命令/新路由必须同步内置 Skill**：`tauri/resources/builtin_skills/ai-toolbox/references/control-cli.md` 的命令树、`format × mode` 矩阵和退出码要与 `cli/src/args.rs` 一致，并跑 `pnpm run test:control-api-reuse`。

## Live E2E 验证 SOP（真实应用）

单测只能证明“路由调用了正确的函数”，证明不了授权弹窗、takeover 恢复/重接管、备份、WSL/SSH 同步、托盘事件这些真实副作用。任何新增或修改的 `aitoolbox` 命令（含 `aitoolbox` 参数、HTTP 路由、`cli_dispatch` 分支）在合并前，都必须按内置 Skill 对**正在运行的 debug 应用**做一轮 E2E；只跑单测不算完成。

### 1. 备份（先于任何写操作）

- 在项目外建带时间戳的备份目录，例如 `%TEMP%\aitoolbox-e2e-20261128-1530\`（macOS/Linux 用 `$TMPDIR`）。
- 备份 AI Toolbox 自己的数据：SQLite 数据库文件（含 `-wal`/`-shm`）、控制面发现文件相关设置、插件数据目录、`proxy-gateway/` 清单（`cli-proxy/*/manifest.json`、aggregate 草稿）。
- 备份本轮会触碰的每个 CLI 配置文件及其目录（Claude `~/.claude/settings.json`、Codex `~/.codex/config.toml`/`auth.json`、Gemini、Grok、Kimi 等）；保留原路径相对结构，恢复时才能核对。
- 记录测试前快照：文件 SHA-256、`aitoolbox gateway clis --json`、`aitoolbox cli list --json`、关键 provider/model 的 `aitoolbox ... --json` 输出（输出里的 `***` 原样保存即可，不要额外去取真实 Key）。

### 2. 每个用例先写四件事，再执行

| 项目 | 要求 |
| --- | --- |
| 现状 | 当前 CLI 是否被接管、主 provider、aggregate/failover 清单、配置文件路径与关键字段 |
| 预期 | 命令成功后的 DB/文件/网关/事件各应变成什么；失败时返回哪个稳定 code |
| 验证 | 用哪条 `aitoolbox` 只读命令、哪个文件 diff、哪条日志/事件来证明；不能只看退出码 |
| 回滚 | 若结果不符，先执行哪条命令/恢复哪个文件；需要用户操作时明确写出来 |

案例模板与各能力域的具体清单见 [`e2e-checklist.md`](e2e-checklist.md)。没有四要素就不要执行写命令。

### 3. 硬性禁令

- **禁止用 `claudecode` 做写测试**：`provider create/update/apply/delete`、`model add/delete/default`、`config set/extract`、`gateway engage/switch/restore` 一律不得对 `claudecode` 执行；只允许 `aitoolbox provider list/get`、`aitoolbox model list`、`aitoolbox config get`、`aitoolbox cli paths` 等只读操作。Paseo 的 Claude Code 子代理依赖这份配置，写坏会让当前会话和其他代理一起掉线。
- 其余 CLI 的写测试也要先确认没有别的 agent/用户正在使用；拿不准就先问。
- 不得用真实生产 Key 做“能不能写进去”的试验；需要新 provider 时用合成数据（见下）。

### 4. 合成数据与清理

- 没有可安全复用的数据时，创建带明显前缀的合成对象（如 `e2e-<timestamp>-provider`、模型 `e2e-model`），测试后删除；不要留下测试 provider、模型、提示词、插件或网关清单。
- 合成 provider 的 Key 用环境变量或占位值，不写入日志/提交/对话。
- 若测试必须触发真实上游请求（`provider test`/`fetch-models`），优先用本地 mock 或已知可失败的地址验证错误路径；不要把真实凭据发到外部。

### 5. 收尾（缺一不可）

1. 按备份恢复所有被改文件与 SQLite；逐项对比测试前快照（文件哈希、`gateway clis`、provider/model 列表）。
2. 删除合成数据；确认 `aitoolbox gateway clis` 回到测试前状态（该 direct 的已 restore，该接管的已按原清单重新 engage）。
3. 把控制面 `approval_mode` 重置为默认 `always_ask`（设置页或 `control_api` 设置行），避免留下 `auto_approve`。
4. 重启/刷新应用后跑 `aitoolbox status --json` 与一轮只读命令，确认发现文件、端口、权限正常。
5. 在测试记录里写清：执行了哪些用例、哪些通过、哪些未验证、备份目录位置。

### 6. 沉淀为自动化

E2E 中发现的有价值场景（真实 takeover 后的 create/update、aggregate 重接管、掩码回写、extract 读到代理配置等）必须转成自动化回归：优先 Rust 单测（纯逻辑/路由分发），其次 `cli/` 的参数/HTTP 测试，再次 `scripts/` 下的可重复脚本。只留在手工记录里的用例，下一轮会重新踩坑。

## 关键流程

```mermaid
sequenceDiagram
  participant Agent as aitoolbox / Agent
  participant Srv as hyper (127.0.0.1)
  participant Routes as routes*
  participant Gate as approve_write
  participant Cmd as existing Tauri command
  participant UI as Approval modal

  Agent->>Srv: Authorization: Bearer <token>
  Srv->>Srv: Host/Origin 校验 + 常量时间 Token 比较
  Srv->>Routes: /v1/...
  Routes->>Gate: L1/L2 写操作
  alt always_ask / ask_high_risk
    Gate->>UI: emit control-api-approval-request
    UI-->>Gate: control_api_resolve_approval(allow/deny)
  end
  Gate->>Cmd: app.state::<T>() + 既有参数
  Cmd-->>Routes: 原始结果
  Routes->>Routes: redact_value / redact_json_string
  Routes-->>Agent: JSON（无明文凭据）
```

插件写入走 `plugin_commands::*`（插件更新复用 `plugin_commands::update_plugins`，check-only 复用 `plugins_check_updates`）；CLI 写入走 `cli_dispatch::*`；Gateway 写入走 `proxy_gateway::commands::*`。三者都不绕过既有命令。

## 易错点与历史坑（Gotchas）

- **Windows 栈溢出**：所有 `control_api_*` 命令必须收口在 `control_api::invoke_handler`（`#[inline(never)]`），由 `lib.rs` 在 `generate_handler!` 大 `match` 之前转发。不要把命令合并回根 handler；Windows MSVC debug 主线程栈只有 1 MiB，会把启动打爆。
- **`public_db_provider` 的 `hasApiKey` 必须在脱敏前计算**：`hasApiKey` 本身要加入 `redact_value` 的豁免名单（`normalized == "hasapikey"`），否则会被当成 `*ApiKey` 掩码掉。不要用公开 DTO 做 PATCH 的输入；更新路径必须重新读取原始 provider（含明文 settingsConfig），再做 secret-preserving merge。
- **`settingsConfig` 是字符串**：DB provider 的 settingsConfig 在存储层是 JSON 字符串，公开 GET 返回解析后的脱敏对象，PATCH 接受对象或字符串。`merge_settings_config` 必须先把对象合并回字符串再交给 update 命令，不能把临时 `Value` 丢弃。
- **Canonical 捷径必须落到各 CLI 的类型化结构**：`baseUrl` / `apiKey` / `model` 不是通用扁平字段。ZCode 写 `providerId`/`providerName`/`config.api`/`config.access`/`models`/`defaultModelId`；Grok 写顶层 `baseUrl` + `modelCatalog.models[]` + `defaultModelKey`；Kimi 写 `providerConfigs.<key>.base_url` + `modelCatalog.models[]` + `defaultModelKey`；Codex 写 `auth.OPENAI_API_KEY` 与 TOML `config`。新增 CLI 时先对照其 settings builder/validator，否则 create 能成功但 apply 会失败。
- **脱敏是结构 + 文本双层**：JSON 先结构脱敏，TOML 用 `toml_edit::DocumentMut`、YAML 用 `serde_yaml::Value` 逐表/逐值识别（包括 inline table 里的 `http_headers = { "x-api-key" = "..." }` 和裸 `token:`），最后才退回正则覆盖任意 `*_api_key` / `*_token` / `*_secret` / `*_password`。`apiKeyEnv`、`hasApiKey`、`hasOverrideApiKey`、`hasAccessToken`、`requiresAccessToken`、token 用量计数必须豁免。任何新的 GET/LIST/日志/网关响应都要显式调用 `redact_value`，不要假设底层日志已经脱敏；`ApiError::body()` 也必须过 `redact_text`。
- **掩码不可写回**：JSON patch/replace 用 `merge_patch_preserving_secrets` / `drop_redacted` 跳过 `***` 或 null secret；TOML/YAML 交给 `coding::config_patch` 做结构化递归合并（保留未知字段/注释），replace 时含 `***` 直接 400。控制面不得再出现 `toml_edit`/`serde_yaml`（`redact.rs` 的响应边界除外），`pnpm run test:control-api-reuse` 会拦截。`canonical_string` 与 OMO 的 create/update 必须显式拒绝 `is_redacted_value`，`update_omo_provider` 必须从原始 `models.json`/`auth.json` 起合并。这是“不传 Key 保持原 Key”的另一半。
- **config get/put 的 scope 是两套存储**：ZCode 的 `scope=cli` 读写 CLI 自己的配置，默认 `common` 读写公共配置；OMO Native 的 `scope=omo` 读写 `shared_base`，默认 `settings` 写 `other_settings`；OpenCode/OpenClaw 直接读写真实配置文件。`config extract` 只有 claudecode/codex/grok/kimi/geminicli 有真实回读实现，其余必须 405，不能返回成功空对象。`extract` 读的是实时文件，必须包在 `with_gateway_reattach_api` 内；否则 takeover 期间会把网关代理配置当成用户的公共配置存回 DB。
- **读取配置不等于能写配置**：CodeBuddy 的 `settings.json` 由产品拥有，控制面 `readOnly: true`，PUT 必须拒绝；WorkBuddy 没有独立全局配置文件编辑入口，`/config` 返回只读错误，不要为对称性伪造写接口。
- **文件型 CLI 的 patch 必须保留未知字段**：OpenCode/OpenClaw/Pi/OMP/Hermes/DSH/OMO 的公开结构只是视图，写入要用模块的 `save_*` helper，不要在 `cli_dispatch` 手写整文件覆盖。
- **WorkBuddy/CodeBuddy 的 channel 身份是 `(baseUrl, apiKey)`**：channel id 由 FNV 派生；`update` 不能原地改这两项（会变成新 channel），模型编辑走 model 端点。`delete` 必须重新读取原始 channel 拿真实 key，不能使用脱敏后的 `***`。
- **Gateway 响应同样要脱敏**：status/logs/health/takeover 返回值可能包含 provider URL、header、请求体；`routes_gateway` 的每个 `to_value` 结果都要过 `redacted`。
- **`/v1/gateway/pricing*` 是全局定价的唯一写入口**：`model_pricing` 表是网关统计、请求明细、Session 估算与模型路由共用的价格事实源；控制面只适配 `get_model_pricing_list` / `upsert_model_pricing` / `delete_model_pricing` / `fetch_remote_model_pricing`，`GET /pricing/resolve` 复用 `model_router::resolve_model_route_cost`（`exact` / `fallback` 语义与编辑器一致），若命中行配置了 `context_tiers` 则响应额外带 `contextTiers`（保持原有基础价字段兼容）。`GET /pricing`（可带 `?query=`）是 L0；`PUT /pricing` 与 `POST /pricing/sync` 是 L1；`DELETE /pricing?model=`（或 `DELETE /pricing/<id>`）是 L2。`PUT` 必须在审批前用纯函数严格解析 body（snake_case + camelCase + 数值/十进制字符串，未知顶层字段与负数/非法字符直接 400）；`context_tiers` / `contextTiers` 数组元素支持 `over_tokens`/`overTokens`、`input`/`input_cost_per_million`、`output`/`output_cost_per_million`、`cache_read`/`cacheRead`/`cache_read_cost_per_million`、`cache_creation`/`cacheCreation`/`cache_write`/`cacheWrite`/`cache_creation_cost_per_million`，拒绝未知键、缺阈值、重复阈值、全空档位与非法价格，并统一复用 `pricing::normalize_context_tiers` 完成排序与校验；`DELETE` 必须先在列表中确认精确 `model_id` 存在，否则 404，避免拼错 id 也弹 L2 授权框；`sync` 只增量补齐缺失行与尚未配置分档（`context_tiers = '[]'`）的行，不覆盖用户已有定价或自定义分档。
- **`GET /v1/gateway/dedupe-diagnose` 是 L0 只读诊断**：`cliKey` 走与 `gateway logs` 相同的 `gateway_usage_tool_filter`（内置工具名/别名或 `agent:<id>`），`limit` 必须是整数并在服务端 clamp 到 `1..=100`（非数字 400，缺省 20），未知 CLI 或非法 `agent:<id>` 400。路由只调用 `proxy_gateway_diagnose_session_dedupe` 并过 `redacted`，不写数据库、不弹审批；报告不含请求/响应正文、消息、文件路径或凭据。
- **Settings 路由的脱敏边界与并发窗口**：`GET /v1/settings` 必须过 `redact_value`（`webdav.password` / `s3.access_key` / `s3.secret_key`，以及 `proxy_url` / `webdav.url` / `s3.endpoint_url` 的 URL userinfo，userinfo 只到第一个 `/`、`?`、`#`，查询值里的 `@` 不是凭据）；`PUT /v1/settings` 在授权弹窗前读取**原始** `AppSettings` 并合并一次做纯校验（未知顶层字段、类型错误、空对象先 400），`approve_write` 通过后**重新读取最新记录**、用同一 patch 再合并（`merge_settings_patch`，`***`/null 保留密钥、空串清空）再调用 `settings::commands::save_settings`；绝不能把 GET 的脱敏结果或审批前快照回写——审批最长 `approvalTimeoutSecs`（默认 60s），期间其它写入会被旧快照回退，残余窗口仅为审批后的读-合并-写。`merge_settings_patch` **只校验顶层字段名**，嵌套对象的未知键/拼写错误按 serde 语义被忽略（不会 400）。`GET /v1/privacy/settings` 是唯一不经过 `redact_value` 的读取：`words` 与自定义规则 pattern 是用户的脱敏配置，通用文本脱敏会破坏它们；对应审批摘要只能写固定文案，不能携带请求正文。`PUT /v1/gateway/settings` 同样先校验、授权后重读再合并（未知顶层字段 400），再调用既有 get/update 命令；`GET`/`PUT /v1/gateway/settings` 只接受精确路径，`/v1/gateway/settings/extra` 返回 404，不要用 tail 匹配放过多余段，也不要在路由层做归一化。
- **Stop 保护来自后端**：`gateway.stop` 在仍有 CLI 被接管时会报错；不要为了“让 CLI 成功”在路由层跳过检查。接管/恢复本身是 L2，必须弹窗。
- **Host/Origin 防护不能放宽**：只接受 `Host: 127.0.0.1:<port>` / `localhost:<port>`，任何 `Origin` 头直接 403；Bearer 比较必须常量时间。不要加入 CORS 或“开发模式例外”。
- **发现文件删除要认 pid**：`remove_discovery_file_if_owned` 只删除属于当前进程的文件；测试/多实例时不要直接 `remove_file`。
- **CLI 安装路径**：Windows 写 HKCU `Environment\Path` 时必须保留 `REG_EXPAND_SZ` 的类型与 UTF-16 编码；解码现有值要裁掉尾部 `\0`，否则最后一个 PATH 项会带空字符。不要用 `setx`（会截断）或把 PATH 写成 `REG_SZ`。Unix 安装写标记注释 + `export PATH="..."` 两行，卸载必须两行一起删（只删注释会留下死 export）。找不到 `aitoolbox` 二进制时返回明确错误，不要把应用自身复制/改名。
- **发布包的 sidecar 位置**：`aitoolbox` 以 `bundle.externalBin` 随安装包分发，Tauri 会把它放在主程序同目录（Windows 安装目录、macOS `Contents/MacOS`、Linux deb/rpm 与 AppImage 的 `usr/bin`）。`find_cli_binary()` 的「exe 同目录」候选就是这条路径，不要为了安装包再加环境变量或硬编码 `/usr/bin`。
- **已安装 CLI 的自动同步**：`sync_installed_cli_if_present()` 只在 `install_path()` 已存在时动作，**绝不**为未安装用户创建文件或修改 PATH/shell rc；启动时经 `spawn_blocking` fire-and-forget 调用，失败只 `log::warn`，不能阻塞桌面端启动。内容比较先比长度再比字节；更新走同目录临时文件 + rename（Unix 保持 `0o755`），目标被占用时返回 Err。
- **授权超时与策略切换竞态**：超时分支必须先从 hub 移除再发 `control-api-approval-expired`，否则前端允许按钮会打到一个已死的 channel。停止控制面或切到 `read_only` 时必须 `ApprovalHub::cancel_all()` 并广播 expired；前端收到 `resolved: false` 只提示过期，不要重试 resolve。
- **`POST /v1/plugins/update` 是双模式路由**：先 `parse_update_request` 严格解析（body 必须是对象；`id` 缺省/null → 全量，空串或非 string → 400；`checkOnly` 缺省/null → false，非 bool → 400），再按模式分支。`checkOnly=true` 走 `plugins_check_updates(..., Some(false))`，**不调用 `approve_write`、不写 `lastAutoUpdateCheckAt`**，是真正的 L0；其余情况走 `approve_write(RiskLevel::L2, "plugin.update", ...)`，审批通过后**重新检查插件是否仍存在**再执行（审批期间可能被卸载），避免把 404 包成 500。执行统一走 `plugin_commands::update_plugins`，不要在路由里重写安装或版本比较逻辑。设置补丁新增 `autoUpdateEnabled` / `autoUpdateIntervalHours`（整数且 ≤ `u32::MAX`，`1..=720` 由 store clamp），返回前把 `last_auto_update_check_at` 置空，时间戳始终由后端维护。
- **插件页面路由会在 reload 后过期**：`page_server.sync_enabled_plugins` 不仅检查插件启用/page 是否存在，还比较入口文件名和解析后的 `service_port`；任一变化就撤销旧 token，让下次打开重新签发。否则新清单会继续用旧目录/旧 CSP 端口服务。
- **模型路由/自定义渠道/人设是保留命名空间**：`routes_plugins_routing.rs` 与 `routes_plugins_personas.rs` 必须在 `routes_plugins::dispatch` 的通用插件 `:id` 分支之前处理 `model-routes`、`model-router`、`custom-channels`、`personas`、`persona-settings`，否则会被当成插件 id。写操作全部复用 `model_router::plugins_*` / `custom_channels::plugins_*` / `personas::plugins_persona_*`，不要在路由层解析策略、改写正文或重写校验；人设删除为 L2，其余人设写操作（upsert/reorder/import/push/settings）为 L1，预览与只读查询为 L0。
- **`/v1/plugins/api-keys` 也是保留命名空间**：`routes_plugins_api_keys.rs` 必须在 `routes_plugins::dispatch` 的通用插件 `:id` 分支前处理 `api-keys`；`auth` 是集合的固定子路径（`PUT /v1/plugins/api-keys/auth`），不是某个 key id。风险分级：`GET` 集合 / `GET :id` / `GET :id/usage` 为 L0；`PUT auth`、`PUT network`、`POST` 创建、`PUT :id`、`PUT :id/enabled` 为 L1；`POST :id/rotate` 与 `DELETE :id` 为 L2。不存在或空 id 的 404、body 形状错误（未知键、非布尔 `enabled`、空 `name`、`allowedChannelIds` / `allowedToolNames` 空串/非字符串、`channelScope` / `toolScope` 非 `"all" | "selected" | "none"`（trim 后严格小写）、非法 `range`）和范围组合矛盾（`all`/`none` 带非空列表、`selected` 列表为空；update 会与当前记录的有效范围/列表合并后再校验 `selected` 非空）的 400 都必须在 `approve_write` 之前返回，避免拼错 id 也弹授权框；组合规则复用 `plugins::api_keys::store::resolve_{create,update}_{channel,tool}_scope` 纯函数，写入只调用 `plugins::api_keys::commands::*`，不在路由层复制校验或直接写库。旧客户端不传 `channelScope` / `toolScope` / `allowedToolNames` 时保持原有 `allowedChannelIds` 语义与零迁移兼容，响应字段为非 `selected` 时对应列表为空数组。**HTTP 响应边界永不返回明文密钥**：列表与详情只有 `keyPrefix` / `keyLast4` / `keyPreview`；创建/轮换只回 `created.item`（掩码视图），没有 reveal 端点，明文只存在于桌面工作台；万一 `secretKey` 进入响应也会被 `redact_value` 掩码。**非本机访问路由**：`PUT /v1/plugins/api-keys/network`（L1，`plugin.api_key.set_network`）是集合的另一个固定子路径，必须和 `auth` 一样在 `:id` 匹配前拦截；body 只接受 `allowRemote`（布尔）与 `allowedIps`（字符串数组），空对象、未知键、非布尔、非字符串数组、空串条目或非法 IP/CIDR 都在 `approve_write` 之前返回 400；`allowRemote == Some(true)` 且当前 DB 的 `api_key_auth_enabled == false` 同样在审批前 400（不弹审批窗）。`create` / `update` 的 `allowedIps` 也必须在审批前用 `plugins::api_keys::ip_filter::normalize_and_validate_allowed_ips` 预校验并规范化，非法地址/前缀直接 400。审批通过后只调用 `plugins_set_api_key_network_access`，不在路由层写设置、监听地址或重启网关。
- **模型路由 target 条件既受掩码防回写约束，也属于响应脱敏边界**：`PUT /v1/plugins/model-routes/:id/targets/:targetId/when`（L1，`plugin.model_route.set_target_when`）的 body 必须是含 `when` 键的 JSON 对象（`null` 表示清空）；在 `approve_write` 前先检查路由与 target 是否存在（404），再用 `model_router_conditions::normalize_target_when` 预校验（非法 400），审批通过后只调用 `model_router::set_model_route_target_when`，不得直接写 SQLite 或复制校验。所有 model-routes 响应统一走 `redact_model_route_response`：先 `redact_value`，再遍历单个路由 / 路由数组 / import 结果 `routes` 的 `targets[].when.condition`，把 `request_header.<Name>` 命中 `is_secret_header_name` 的叶子 `value` 置为 `***`。`create` / `update` / `import` 的 `targets[].when` / `items[].when` 含 `***` 时必须在 `approve_write` 之前 400，禁止把脱敏读结果写回。**`PUT /v1/plugins/model-routes/:id` 提交 `targets` 是整数组替换**：未出现在数组中的 target 会被删除，数组里某条 target 省略 `when` 会清空它已有的条件门（不会保留原值）；修改单条 target 的条件优先用 `PUT /v1/plugins/model-routes/:id/targets/:targetId/when`（CLI `aitoolbox route set-when`），回传整个 `targets` 时必须先 `route get` 并完整保留每条 target 的 `when`。
- **`/v1/plugins/tasks` 是保留的插件任务命名空间**：`routes_plugins_tasks.rs` 必须在 `routes_plugins::dispatch` 的通用 `:id` 分支前匹配 `plugins/tasks`。`GET /v1/plugins/tasks`、`GET /v1/plugins/tasks/:id`、`GET /v1/plugins/tasks/:id/runs?limit=` 是 L0；`PATCH /v1/plugins/tasks/:id`（只接受 `enabled` / `schedule` / `timeoutSecs`(1..=300) / `notifyAllowed`，空对象或未知键 400）、`POST /v1/plugins/tasks/:id/run`、`POST /v1/plugins/tasks/:id/stop` 是 L1，审批摘要分别用 `plugin.task.patch` / `plugin.task.run` / `plugin.task.stop`。写操作先在库中确认任务存在（404）再 `approve_write`，审批后只调用 `plugins::tasks::commands::*`，不读写任务文件、不复制调度解析；`schedule` 先过 `tasks::cron::normalize_schedule`。`limit` 默认 30、范围 1..=200，非整数或越界 400。所有响应过 `redacted`，任务参数里的凭据字段（`secretsEnc` / 值里的 `***`）不会回显。
- **`/v1/plugins/checkin` 是自动签到编排的保留命名空间**：`routes_plugins_checkin.rs` 必须在 `routes_plugins::dispatch` 的通用 `:id` 分支前匹配 `plugins/checkin`（`is_checkin_route`）。10 条路由：`GET /v1/plugins/checkin`（L0 快照）与 `GET /v1/plugins/checkin/runs`（L0 记录）；`PUT .../enabled`（L1 `plugin.checkin.set_enabled`）、`POST .../plans` 与 `PUT .../plans/:id`（L1 `plugin.checkin.upsert_plan`）、`PUT .../plans/:id/enabled`（L1 `plugin.checkin.set_plan_enabled`）、`POST .../plans/:id/run`（L1 `plugin.checkin.run_plan`）、`PUT .../retry`（L1 `plugin.checkin.save_retry`）；`DELETE .../plans/:id`（L2 `plugin.checkin.delete_plan`）与 `DELETE .../runs`（L2 `plugin.checkin.clear_runs`）。`enabled` / `retry` / `runs` / `plans` 是集合固定子路径，先于 `:id` 匹配；已存在路径的错误方法返回 405 `method_not_allowed`，未知形状返回 404。**所有 body/query 校验与计划存在性检查必须在 `approve_write` 之前完成**：空/空白计划 id 与非存在计划 404；`enabled` body 只接受 `{ "enabled": bool }`；计划 body 只允许 `id`/`name`/`enabled`/`startTime`/`endTime`/`providers`（`PUT .../plans/:id` 强制路径 id，body id 不一致 400；未知键、非法 `HH:mm`、`endTime < startTime`、非法 `customStartTime`、空 `providerId` 均 400）；`POST .../plans/:id/run` 只接受 `{}` 或 `null`；`PUT .../retry` 必须是非空对象且只允许 `autoRetryEnabled`/`retryDelayMinutes`(5..=720)/`maxRetriesPerDay`(1..=20)/`fixedRetryEnabled`/`fixedRetryTimes`(≤12 且每项合法 `HH:mm`)，不静默 clamp，**审批通过后重读最新 `checkin::store::load_config(...).retry` 再用补丁合并传入字段**后调用 `plugins_checkin_save_retry_config`；`GET .../runs` 严格校验 `range`(all/today/7d/30d)、`provider`(兼容 `providerId`)、`source`(scheduled/retry/manual)、`outcome`(claimed/done/ineligible/inactive/captcha/action_required/failed)、`search` 非空与 `limit`(1..=1000)。路由层只调用 `plugins::checkin::commands::*`（预检读 `checkin::store::load_config`、时间校验复用 `checkin::planner::parse_hhmm`），不直接读写 SQLite/JSONL；所有响应过 `redacted`。
- **`GET /v1/plugins/test-runs` 是保留的只读集合路由**：必须在通用 `:id` 分支前匹配，直接调用 `plugins::test_runs::plugins_list_test_runs`，只解析 `kind` / `target` / `model` / `success` / `limit` 查询参数；非法 `success` / `limit` 返回 400。JSONL 的脱敏与 7 天保留由 `plugins::test_runs` 负责，路由层不要再写一套文件扫描或掩码逻辑。
- **`/v1/plugins/search` 是插件搜索聚合的保留命名空间**：`routes_plugins_search.rs` 必须在 `routes_plugins::dispatch` 的通用 `:id` 分支前匹配 `plugins/search`（`is_search_route`）。`GET /v1/plugins/search`（L0 实时清单，复用 `plugins_list_searches`）与 `GET /v1/plugins/search/config`（L0，`plugins_get_search_config`）；`PUT /v1/plugins/search/config`（L1 `plugin.search.save_config`）、`PUT /v1/plugins/search/sources/:sourceKey`（L1 `plugin.search.set_source`）、`DELETE /v1/plugins/search/cache`（L1 `plugin.search.clear_cache`）；`POST /v1/plugins/search/query` 与 `POST /v1/plugins/search/fetch` 是 L0（仅转发到 `plugins_run_web_search` / `plugins_run_web_fetch`）。已知路径的错误方法返回 405 `method_not_allowed`，未知形状（如 `/search/sources` 无 key 或多出路径段）返回 404。**所有校验必须在 `approve_write` 之前完成且不静默 clamp**：config 补丁必须是至少含 1 个已知字段的 JSON 对象，未知顶层字段 400；`defaultMode` 仅 `fast|balanced|full`（trim+小写）；`defaultLimit`/`fastLimit`/`mcpDefaultLimit` 1..=100，`fastTimeoutSecs` 1..=60，`cacheTtlSecs` 0..=86400，`cacheMaxEntries` 1..=10000，`mcpMaxResponseChars` 1000..=500000，`mcpMaxContentChars`/`mcpMaxFetchContentChars` 100..=100000，`mcpMaxQueries` 1..=10；`fetchOrder` 与 `sources` 整数组替换（允许 `[]`，`fetchOrder` trim 去重保序且空白条目 400；`sources` 每项仅 `sourceKey` 必填且 `split_once(':')` 两侧 trim 非空、`enabled`/`fallbackOnly`/`order`(0..=100000)/`timeoutSecs`(1..=120)/`modes`(每项 trim 小写须为 `fast|balanced|full`，去重保序，允许 `[]`)，未知键/重复 `sourceKey`/越界/类型错误 400，省略字段取 `PluginSearchSourceConfig::default()`）。审批前用当前 config 做试合并并经 `normalize_search_config` 校验；**审批通过后必须重新读取最新 config 再应用同一补丁**后调用 `plugins_save_search_config`（该命令保存会清空查询缓存）。源路径 `sourceKey` 同样要求 `split_once(':')` 两侧非空（兼容 `builtin:search-x:grok` 多个冒号），body 至少 1 个已知字段且仅允许 `enabled`/`fallbackOnly`/`order`/`timeoutSecs`/`modes`；审批后对已有源原地应用补丁，对新源先尝试 `search_hub::discover_sources` 找到匹配源作为基线，否则以 `order = max(order)+1`（saturating）的默认源作为基线，再 push 保存并从返回的 `saved.sources` 取更新项返回。`DELETE .../cache` 的 body 只允许 `null` 或 `{}`。`query` body 仅允许 `queries`（必填，1..=20 项非空且 ≤4000 字符）与可选 `mode`/`channels`/`limit`(1..=100)/`noCache`（均可为 null）；`fetch` body 仅允许 `urls`（必填，1..=10 项，trim 后过 `search_hub::validate_fetch_url`）与可选 `channels`。所有响应统一走 `redacted`；`sourceKey` 已在 `redact.rs::is_secret_key` 中按 `normalized == "sourcekey"` 豁免（如 `builtin:search-x:firecrawl` 的长标识保持明文，`secretKey`/未知长 `*key` 与 `X-Source-Key` HTTP header 仍保持脱敏），不要在路由层做额外恢复或绕路。
- **新增的 Provider / Account / Sort 写入路由**：`routes_plugins.rs` 中 `PUT /v1/plugins/providers/:provider/account-strategy`（L1 `plugin.provider.account_strategy`，body 仅 `strategy` 字符串，审批前经 `credential_schedule::normalize_schedule_strategy` 校验）、`PUT /v1/plugins/providers/:provider/proxy`（L1 `plugin.provider.proxy`，body 仅 `mode`(inherit|system|direct|profile，忽略大小写) 与可选 `proxyId`；`profile` 要求非空 `proxyId`，其它模式传非空 `proxyId` 400）、`PUT /v1/plugins/providers/:provider/accounts/order`（L1 `plugin.account.reorder`，body 仅 `pluginId` 与非空字符串数组 `accountKeys`）、`PUT /v1/plugins/accounts/proxy`（L1 `plugin.account.proxy`，body 需 `provider`/`account` 与同一套 proxy 字段/校验）、`PUT /v1/plugins/accounts/enabled`（L1 `plugin.account.enabled`，body 需 `account`/`pluginId`/bool `enabled`，可选 `provider`/`displayName` 可为 null）都必须先严格解析/校验（未知键、缺字段、错误类型、越界一律在审批前 400，`normalize_proxy_selection` 预校验），审批后再调用对应 `plugin_commands::plugins_set_*` / `plugins_reorder_accounts` 并 `redacted` 返回；provider/account 路径严格限定段数（provider 子路由 4 段、accounts/order 5 段、accounts 固定动作 3 段），不匹配时不要落入其它 `:id` 分支。`PUT /v1/plugins/channel-sort`（L1 `plugin.channel_sort`）与 `PUT /v1/plugins/page-sort`（L1 `plugin.page_sort`）必须在顶层早于 `:id` 匹配且仅接受精确 2 段：其它方法返回 405 `method_not_allowed`（避免 `DELETE /v1/plugins/channel-sort` 被当成卸载插件），多段路径返回 404；body 仅允许可选 `sortMode`（严格 `default|custom|name_asc|name_desc`，忽略大小写，非法 400 不静默回落）与可选 `order`（字符串数组，允许 `[]`，每项 trim 非空），两者至少提供一个，空对象/未知键 400。
- **数据源读取器命名空间同样是保留路由**：`routes_plugins_readers.rs` 必须在 `routes_plugins::dispatch` 的通用 `:id` 分支前处理 `readers`；`reader-bindings` 不再是保留命名空间（绑定概念已移除），按普通插件 id 走到 404。`GET readers`、`POST readers/runtime-probe` 是 L0；`POST readers/probe` 是 L1（`plugin.reader.probe`）。两者都必须在 `approve_write` 前严格解析：probe 的未知键、空 `pluginId`/`readerId`、只传 `toolKey` 缺 `sourceKind`、非正整数 `limit`；省略 `toolKey`/`sourceKind` 表示只做握手。提供 target 时先用 `normalize_reader_tool_key` + `normalize_reader_selector` 校验格式并走 `plugins::commands::validate_host_reader_target`——普通工具沿用宿主能力矩阵（`transcript` 仅 `qodercli`/`qodercli_cn`/`claude`/`gemini`，`dynamic_model_labels` 仅 `qodercli`/`qodercli_cn`），`agent:<id>` 仅允许 `transcript` 且必须是启用中、声明了目录会话 roots 的动态 agent；随后调用 `plugins::commands::validate_probe_reader_target` 确认插件已安装且启用、reader 存在并**精确声明**该目标（通配不算，与自动路由一致），缺失插件 404、其余非法 400。`runtime-probe` 的未知键、缺失/空 `runtime`、非 `node`/`bun` 的 runtime、非字符串 `path`（`path` 可省略/null，表示自动探测）一律在命令执行前 400，且不弹审批。所有校验失败都不得先弹审批窗。所有结果过 `redacted`，命令只调用 `plugins::commands` 的既有 reader 命令（运行时探测直接复用 `plugins_probe_reader_runtime_path`，不在路由层执行进程）；`agent:<id>` 探测由命令层把该 agent 的目录会话 roots 传给 `probe_reader_with_roots`，路由层不解析 roots。
- **`readerRuntimes` 是局部合并而不是整包替换**：`PUT /v1/plugins/settings` 只接受 `node` / `bun` / `binary` 三个键，值为非空字符串（设置）或 `null`/空串（清除）；在已存 `settings.reader_runtimes` 上逐键合并，未出现的键保留。未知键或非字符串/非 null 值在审批前 400；空对象仍算显式提供字段。当前运行时解析只读取 `node`。
- **Reader 限额设置严格校验、不静默 clamp**：`readerMaxFileSizeMb` 必须是 `0`（不限）或 `16..=4096`；`readerJobTimeoutSecs` 必须是 `0`（不限）或 `60..=7200`；`readerIdleTimeoutSecs` 必须是 `10..=600`（不允许 0，保留挂死兜底）。非整数、负数、布尔、字符串或越界值都在 `approve_write` 之前返回 400；`store::save_plugin_settings` 的归一化只兜底桌面端与旧记录，不能替代这里的严格校验。`plugin settings` 的人类输出对 `0` 标注 `unlimited`。
- **自定义渠道的脱敏边界在 `apiKeys` 与 `headerOverrides`**：控制面响应只能返回 `hasApiKey` / `apiKeyPreview(s)` / `keyCount` / `disabledKeyCount` / `disabledApiKeyPreviews` / `keyStrategy`，绝不能带明文 `apiKeys` / `disabledApiKeys`；`headerOverrides` 中 `op=set` 且 `is_secret_header_name` 命中的行，`value` 必须替换为 `***`。写请求（含 `apiKey`、`apiKeys`、`disabledApiKeys`、`headerOverrides[].value`）出现 `***` 时在 `approve_write` 之前返回 400；预览统一调用 `custom_channels::api_key_preview`，不要复制掩码逻辑。`fetch-models` / `test` 只能用已存凭据，禁止 body 覆盖 `baseUrl` / `apiKey`。
- **自定义渠道用量/额度路由（`plugins::channel_usage`）**：`GET /v1/plugins/custom-channels/usage-templates` 与 `GET /v1/plugins/custom-channels/quotas` 是集合固定子路径，必须在 `:id` 分支前匹配（其它方法 405）；`PUT /v1/plugins/custom-channels/:id/usage-config` 为 L1（action `plugin.custom_channel.usage_config`，复用 `plugins_save_custom_channel_usage_config`，响应走 `public_custom_channel_value`）；`POST /v1/plugins/custom-channels/:id/refresh-usage` 为 L0，body 只允许可选 `keyRef`（未知键、非字符串或空白校验 400）；`POST /v1/plugins/custom-channels/:id/detect-usage` 为 L0，body 复用 `validate_fetch_models_body`（传非空 `baseUrl` / `apiKey` 在授权前 400），调用 `plugins_detect_custom_channel_usage` 时固定 `base_url: None` / `api_key: None`，只用已存凭据。未知渠道 id 在审批前 404；`usage-config` 的 `apiKey` / `accessToken` 或 `pathConfig.headers` 中 secret 头值包含 `***` 时在 `approve_write` 前 400，路由层不得把 `***` 写入或送入联网路径。`public_custom_channel_value` 必须把 `usageQuery.pathConfig.headers` 中 `is_secret_header_name` 命中项的值统一置为 `***`，并用 `redacted()` 兜底；`redact_text` 保留 URL 查询参数中的 `{{apiKey}}` / `{{accessToken}}` 等占位符。所有校验、脱敏与命令复用约束与 `fetch-models` / `test` 一致。
- **`/v1/catalog/*` 只适配 models.dev 目录命令**：`routes_catalog.rs` 精确匹配 `GET /v1/catalog/status`（L0）与 `POST /v1/catalog/sync`（L1，action `catalog.sync`）；错误方法 405、多余路径段 404。`sync` 的 body 只接受 `{}` 或 `null`，任何顶层字段在 `approve_write` 前 400；审批后只调用 `preset_models::refresh_models_dev_catalog`（状态走 `preset_models::get_models_dev_catalog_status`），不在路由层发 HTTP、写文件或合并目录。同步响应只返回 `redacted(status)`（`source` / `updatedAt` / `providerCount` / `modelCount`），不要把全量 `models` 放进控制面响应；该目录与全局 `model_pricing` 解耦。
- **`/v1/skills` 只适配 Skills 命令，错误详情走 `ApiError.details`**：`routes_skills.rs` 精确匹配 `GET /v1/skills`（L0，直接调用 `coding::skills::commands::skills_get_managed_skills` 并 `redacted`）与 `POST /v1/skills/:id/update`（L1，action `skill.update`）；`/v1/skills` 非 GET、`/v1/skills/:id/update` 非 POST 返回 405 `method_not_allowed`，其它路径（`/v1/skills/:id`、多余路径段）404。update 的校验顺序固定：空/空白 id 400 `bad_request` → body 只接受 `{}` 或 `null`（未知字段/非对象 400）→ 查 Skill 不存在 404 → `source_type` 仅 `local|git|central|builtin`（否则 400 `unsupported`）→ `read_only` 预检 403 → `approve_write(RiskLevel::L1, "skill.update", "Update Skill '<name>' (<source_type>)", Some(skill_id), false)`（摘要**绝不能包含 `source_ref`**，它可能是带凭据的 URL）→ 审批后重新读取确认 Skill 仍存在（被删则 404）→ 调用 `update_managed_skill_and_notify`。无失败目标（含 `skipped`）返回 200 `redacted(UpdateResultDto)`；有目标 `status="error"` 时返回 500 `skill_sync_failed`，消息复用 `format_skill_sync_failure_message`（含 Skill 名、`content_hash`、失败数与每个 `tool: error`），完整 `UpdateResultDto` 放在 `error.details`。`ApiError` 新增 `details: Option<Value>` 与 `with_details`：`ApiError::body()` 仅在 `Some` 时输出 `error.details`（`None` 时保持原 `code`/`message`/`status` 三键，不输出 `details: null`），且 `details` 与普通响应一样先过 `redact_value`，避免目标错误消息里的凭据泄漏；目标 `error`/`target_path` 等字段都按响应边界脱敏，不要在路由层拼接内部路径或错误详情。
- **`/v1/mcp/*` 只适配 `coding::mcp::commands` 与 `mcp_store`，双层脱敏与 PATCH 重读是硬约束**：`routes_mcp.rs` 只做路由匹配与严格解析，所有读取、创建、更新、删除、工具绑定、启停、同步、扫描、导入都调用既有 MCP 命令（Server DTO 统一经 `commands::mcp_server_to_dto`），不得在路由层写文件、解析 TOML/YAML 或复制同步逻辑。路由表（已知路径的错误方法 405 `method_not_allowed`，未知形状/多余路径段 404）：`GET /v1/mcp/servers`、`GET /v1/mcp/servers/:id`、`GET /v1/mcp/tools`、`GET /v1/mcp/scan` 为 L0；`POST /v1/mcp/servers`（`mcp.server.create`）、`PATCH /v1/mcp/servers/:id`（`mcp.server.update`）、`PUT /v1/mcp/servers/:id/tools/:tool`（`mcp.server.set_tool`）、`POST /v1/mcp/servers/:id/enable`（`mcp.server.enable`）、`POST /v1/mcp/servers/:id/disable`（`mcp.server.disable`）、`POST /v1/mcp/sync`（`mcp.sync`）、`POST /v1/mcp/import`（`mcp.import`）为 L1；`DELETE /v1/mcp/servers/:id`（`mcp.server.delete`）为 L2。写请求必须在 `approve_write` 之前完成严格校验：空 id 400、不存在 404、`read_only` 403、未知顶层字段或同义 snake/camel 字段同时出现 400；`create`/`update` 顶层只接受 `name`、`server_type`/`serverType`、`server_config`/`serverConfig`、`enabled_tools`/`enabledTools`、`description`、`tags`、`timeout`；`server_type` 仅 `stdio`/`http`/`sse`（大小写不敏感并归一为小写）；合并后的 `server_config` 必须是 JSON 对象，`stdio` 要求非空字符串 `command`，`http`/`sse` 要求非空字符串 `url`；`enabled_tools`/`tools` 逐项 trim、去重保序并校验必须存在于 `get_mcp_runtime_tools` 返回的运行时工具中；`timeout` 为正整数；`POST` 的 `server_config` 任意层级含 `***` 时在授权前 400；`PUT .../tools/:tool` 的 body 只接受 `{ "enabled": bool }`，Server 被禁用或工具未知时在授权前 400；`enable` 只接受 `restorePrevious` 与 `tools`，两者冲突（`restorePrevious: true` 且 `tools` 非空）400；`sync` 只接受可选非空 `tool` 并校验运行时工具存在；`import` 只接受 `toolKey`（兼容 `tool_key`）、`enabledTools`（兼容 `enabled_tools`）、`followCcSwitchMarks`（兼容 `follow_cc_switch_marks`），合成来源（`cc_switch`、`plugin::`、`antigravity_plugin::`、`antigravity_wsl_mcp::`）跳过静态工具表校验。审批摘要只含操作、Server 名称、类型和工具键，**绝不包含 `server_config`**。**响应脱敏必须是两层**：`redact_mcp_server_value` / `redact_mcp_server_config` 先调用 `redact_value`（覆盖 `env` 密钥、URL userinfo 等），再遍历 `server_config.headers` 与 `server_config.http_headers`，把命中 `is_secret_header_name` 的非空值统一置为 `***`（覆盖 `Authorization`、`X-API-Key`、`X-Key`、`Proxy-Authorization` 等短值），`bearer_token_env_var` 与 `X-Trace` 等普通项保持可读；`GET /v1/mcp/servers`、`GET /v1/mcp/servers/:id` 及写操作返回的 DTO 都走 `redact_mcp_server_value`，`GET /v1/mcp/scan` 的每个 `servers[].server_config` 也必须走同一个 `redact_mcp_server_config`，不能只在 `redacted` 兜底处脱敏。**`PATCH /v1/mcp/servers/:id` 必须重读原始行再合并**：授权前先读取当前原始 `McpServer`，用 `merge_patch_preserving_secrets` 做一次试合并并按有效 `server_type` 校验（无效补丁 400，不弹审批窗）；审批通过后重新读取最新原始行，再用同一补丁调用 `merge_patch_preserving_secrets`（`***`、省略键以及 secret 键上的 `null` 保留旧密文，`""` 清空），禁止把脱敏 DTO 或审批前快照回写。`mcp_update_server` 会无条件执行 `server.timeout = input.timeout`，因此路由层必须实现 `timeout` 三态：省略沿用最新原始行的 `timeout`，显式 `null` 清空，正整数设置；`description` 省略保留、字符串更新（允许 `""`）、`null` 返回 400。`mcp enable` 的恢复同步结果 `syncResults` 以及 `mcp sync` 的 `results` 中任意一项 `success=false` 时返回 500 `mcp_sync_failed`，完整载荷放在 `error.details`；由于 `ApiError::body()` 只做通用 `redact_value`，进入 `details` 前必须先完成 MCP 专用双层脱敏。`McpSyncResultDto` 携带可选的 `server_id` / `server_name`（`skip_serializing_if = "Option::is_none"` 保持向后兼容），供 CLI 输出标识来源 Server；新增测试须用隔离临时目录的 `custom_tool`，不触碰宿主机真实工具配置。

## 跨模块依赖

- 依赖 `db/`（`SqliteDbState`、`DbTable::Settings`）、`coding/<cli>/commands` 与 `types`、`coding/proxy_gateway/{commands,types,privacy}`、`plugins/{commands,store,installer,model_router,custom_channels,tasks,checkin}`、`settings::{commands,types}`（`/v1/settings` 只做适配）、`coding/skills/builtin.rs`（内置技能嵌入 `references/control-cli.md`）、`app_paths::resolved_data_dir`。
- 被 `lib.rs` 托管（`ControlApiState` + `start_if_enabled` + `RunEvent::Exit` 清理）并转发 `control_api_*` 命令。
- 前端契约：`web/services/controlApi.ts`、`web/features/settings/components/ControlApiSettingsCard.tsx`、`web/components/common/ControlApiApprovalModal.tsx`。字段名（settings snake_case，status camelCase）是公开契约，改动要同步前端与 `references/control-cli.md`。
- `aitoolbox`（`cli/`）消费发现文件和 HTTP 契约；退出码 0/2/3/4/5 是 Agent 依赖的稳定接口，不要改语义。

## 最小验证

- `cd tauri && cargo test --lib control_api --jobs 2`
- `cd tauri && cargo test --lib plugins:: --jobs 2`（插件路由复用回归）
- `cd tauri && cargo check`
- `cd cli && cargo test --offline`
- `pnpm run test:control-api-reuse`（含脚本自检）
- 手工：设置页开关 → `aitoolbox status --json`；创建 provider 触发弹窗 → 拒绝看退出码 4 → 允许后 GET 确认已写入；`GET` 响应中搜索真实 Key 确认不存在；`aitoolbox config get` 的掩码原样 PATCH 后 GET 确认 Key 未变。涉及写操作的完整回归按上面的 Live E2E SOP 执行。
