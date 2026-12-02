# Plugins 后端模块说明

## 一句话职责

- `tauri/src/plugins/` 是 AI Toolbox 的 Magpie 兼容插件宿主：负责插件与自定义市场源持久化、按需 Bun 运行时管理、OpenCode v1 / Magpie Provider 宿主进程、进程内 `rquickjs` 网关中间件引擎、Bun 宿主内窄版异步网关钩子（`magpie.hooks` 的 `onRequest` / `onResponse` / `onSignIn`）、插件 `tool` 钩子到本机网关 Streamable HTTP MCP 服务端（`/mcp/plugins`，兼容别名 `/mcp/magpie/tools`）与中央 MCP 同步、按需启动的插件自定义页面与面板静态服务器（`magpie.page` / `magpie.pages` / `magpie.panels`）、菜单项清单（`magpie.actions`）、插件私有持久化存储（`storage:kv` / `storage:files`）、插件 OAuth 后台续期与渠道级每日自动签到、npm 插件版本检查与后台自动更新，以及网关和 16 个内置 CLI Tab / 动态 agent Tab 的双向接入桥接。

## Source of Truth

- 插件清单、自定义市场源、Provider 选项开关（`auth.options`）、账号展示元数据与插件设置全部存于 SQLite JSONB 表 `plugin_entity`（`DbTable::PluginEntity(PluginEntityKind)`，schema `v38`）；内置市场源 `magpie-community` 在迁移时用 `INSERT OR IGNORE` 预置，允许禁用但禁止删除。插件记录里的 `pages`（`magpie.page` / `magpie.pages` 探测结果）、`actions`（`magpie.actions`）、`panels`（`magpie.panels`）与 `permissions`（`magpie.permissions`）均为 `#[serde(default)]` 新字段，旧记录零迁移兼容。
- 插件私有数据不进 SQLite：`<app_data>/plugins/data/<slug>-<sha256前8位>/` 下保存 `kv.json` 与 `files/`。目录名用确定性短哈希区分同名 slug 的不同插件，slug 仅保留 `[a-z0-9_-]` 并规避 Windows 保留名；所有读写入口都重新校验插件存在、`enabled` 与 `permissions`，绝不信任前端传入的 `pluginId`。
- 插件账号的真实 OAuth/API 凭据不在 SQLite 中，而是以 OpenCode/Magpie 兼容格式保存在 `<app_data>/plugins/plugin-auth.json`（`0600` 权限，读写必须经过 `store::acquire_auth_file_lock` 排他锁）。Tauri 命令 DTO 与诊断日志绝不返回或记录明文 `access`/`refresh`/`key`。
- 账号展示与签到元数据存于 `PluginAccountMetaRecord`（`plugin_entity` / `AccountMeta`）：除显示名、启用态、排序外，持久化 `quota` / `quota_updated_at`（`plugins_account_usage` 与 `plugins_account_check` 仅在快照含真实内容时落盘——宿主会把空响应归一化为全空对象，全空或仅 `error` 不覆盖旧快照，随 `plugins_list_accounts` 返回供前端秒开）以及全部 `#[serde(default)]` 的 `auto_checkin` 与 `last_checkin_day` / `last_checkin_until` / `last_checkin_outcome` / `last_checkin_at` / `last_checkin_message` / `last_checkin_credit` / `last_checkin_streak`，旧记录零迁移。
- 渠道级自动签到开关存于 `PluginSettings.provider_auto_checkin: HashMap<provider_id, bool>`（同样 `#[serde(default)]`，零迁移），由 `plugins_set_provider_auto_checkin` 单独写入；`store::resolve_provider_auto_checkin` 合并它和旧账号级 `auto_checkin`：显式渠道值优先，未记录的渠道只要任一账号旧标记为 `true` 就视为开启。`plugins_save_settings` 会保留该字段，避免运行时设置表单把它覆盖清空。
- 渠道级账号调度策略存于 `PluginSettings.provider_account_strategy: HashMap<provider_id, String>`（`#[serde(default)]`，零迁移），由 `plugins_set_provider_account_strategy` 单独写入、`save_plugin_settings` 同样保留；`store::resolve_provider_account_strategy` 读取并归一化，缺省为 `round_robin`。统一策略枚举与内存状态在 `plugins/credential_schedule.rs`：`sticky`（同 session 绑定 30 分钟，失效/冷却后随机改绑）、`random`、`round_robin`（旧 `AutoRotate` 行为）、`round_robin_on_success`（选中不前进，成功才前进）、`priority`（总是第一个可用）、`fixed`（当前槽可用就保持，否则前移到下一个可用）；全部候选都冷却时回退到最早恢复的候选。`PluginAccountRouter` 与自定义渠道多 Key 轮换共用同一个 `CredentialSlotRouter`；`Single` 账号策略仍固定 `account_key`，不读取渠道级策略。账号显示顺序由 `plugins_reorder_accounts` 写入 `PluginAccountMetaRecord.sort_index`（0..n），未列出的账号按原相对顺序排在后面。
- 自动更新设置同样落在 `PluginSettings`：`auto_update_enabled`（`#[serde(default)]`，默认关闭）、`auto_update_interval_hours`（serde 默认 24，`save_plugin_settings` 统一 clamp 到 `1..=720`）、`last_auto_update_check_at`（`Option<String>`，**后端独占**：只有 `store::set_last_auto_update_check_at` 能写，任何 `save_plugin_settings` / `PUT /v1/plugins/settings` 都无条件保留 DB 中的值，包括调用方传来的过期非空时间戳）。
- 市场离线兜底数据来自编译期嵌入的 `tauri/resources/magpie_market_fallback.json`；拉取失败时内置源回退到该快照，自定义源回退到各自本地缓存，并记录 `last_error`。
- CLI Tab 的插件关联事实源分两类：6 个网关接管型 DB CLI（Claude Code / Claude Desktop / Codex / Grok / Kimi / Gemini CLI）以 `cli_provider` 记录的 `data.meta.pluginProvider` 为准；10 个文件配置型 CLI（OpenCode / OpenClaw / Pi / Oh My Pi / OmO Native / Hermes / DSH / ZCode / WorkBuddy / CodeBuddy）以各模块规范配置文件中指向本机网关 `/plugin/<provider_id>/v1` 的供应商节点为准；Antigravity App/CLI 走内置 agent 包，由动态 `agent:<id>` CLI target 暴露（静态 `CLI_TARGETS` 不再包含 `antigravity`）。

## 核心设计决策（Why）

- **双引擎按需启动**：高频网关中间件（`magpie.middleware`）跑在进程内 `rquickjs`（QuickJS-NG，32 MiB 内存、512 KiB 栈、250ms/50ms 强超时中断、零外部依赖）；需要完整 Node/npm 生态与 OAuth 本地回调的 Magpie/OpenCode Provider 插件跑在按需拉起的 Bun 单子进程（`host.js`）。未安装 Provider 插件时不下载、不启动 Bun。
- **固定版本 Bun + SHA-256 校验**：探测顺序固定为 `bun_manual_path` → 托管下载目录（`<app_data>/plugins/runtimes/bun/<VERSION>/<asset>/`）→ `cli_resolver::resolve_local_cli_by_name("bun")`；自动下载强校验固定平台资产 SHA-256，防止未审二进制成为可执行代码。
- **插件 Provider 复用既有网关主链路**：`gateway_bridge` 只负责解析插件 endpoint/协议（`npm_to_ai_protocol`，模型 npm 优先于 provider 默认 npm；模型自身 `url` 优先于 provider `api`）、多账号轮询与账号级冷却切换、以及经由 Bun 宿主发送 `fetch` 返回 `UpstreamResponse::PluginStream`。协议转换（`transformer/`）、SSE 重写、usage 解析、JSONL 请求详情与 SQLite 统计全部原样复用 `proxy_gateway/runtime`。
- **能力矩阵随安装记录持久化**：`inspect_installed_package` 探测 `magpie.hooks`（字符串/对象/true 或目录下 `*.hooks.{js,mjs,ts,mts}`）、`magpie.panels` / `magpie.actions`（非空数组）、`magpie.page(s)[].replaces`（非空字符串）、`magpie.agent`（非空字符串/对象/true）与 `magpie.privacyModels`（非空数组/对象），写入 `InstalledPluginRecord.contributions`（`#[serde(default)]`，旧记录零迁移）。`hooks`、`panels`、`actions` 均已接入宿主；`unsupported_features` 只保留真正未接入的 `replaces`、`agent`、`privacyModels`（固定顺序）；`kind == Unknown` 且声明了这些能力时，安装错误必须逐项点名能力，而不是笼统报「不是插件」。
- **清单解析与 Magpie 对齐**：`magpie.actions` 只在包有页面时保留（动作打开插件页），id 必须匹配 `^[a-z0-9][a-z0-9-]{0,39}$`、菜单只接受 `provider` / `agent`、插件内重复 id 以第一条为准，上限 8；`magpie.panels` 只接受 `provider` / `settings` / `usage` / `agents` 四个 slot，`file` 必须通过 `resolve_page_entry`（存在、`.html`/`.htm`、不逃逸插件目录），非法条目逐条跳过（不阻断整包安装），显式 `id` 经清洗后使用、否则生成 `<slot>-<序号>`，上限 8。纯 panel 包（无 provider / middleware / page，但有 panels）归为 `PluginKind::Page` 且不启动 Bun。
- **Provider 字段透传保真**：`gateway_bridge` 从 `host.js::rowOf` 解析 `url` / `apiId` / `also` / `outputs` / `outputsSaid` / `accounts[].models` / `single` / `renews` / `renewLead` / `rotating`。`model_supports_chat` 是「未声明 outputs 视为可对话；声明了就必须含 `text`」的唯一判据，CLI 注入（`plugins_add_provider_to_cli` / `plugins_sync_cli_provider_models`）只发布可对话模型；`Single` 策略且插件给出账号模型列表时，再按该账号列表收窄。后台续期的 `renewLead` 只从已缓存的 provider rows 读取（缺失回落 15 分钟），**绝不为此主动启动 Bun**。
- **账号级 401 / 429 不重启宿主**：401 响应头 `x-magpie-sign-in: expired` 表示宿主已判定该账号凭据失效——冷却 300s，并在 `AutoRotate` 有其它候选时切号；其它 401 只调用宿主 `reload` RPC（`reload_account`，仅清该账号的 loader/auth 缓存）后同账号重试一次，严禁 `restart()`。429 用 `Retry-After`（十进制秒数或 HTTP-date，clamp 5s..=3600s）冷却该账号，缺失才回落 60s。
- **配额感知选号（保守降权）**：`gateway_bridge::is_quota_exhausted` 只看已持久化的 `AccountMeta.quota`：非空 `windows` 中任一窗口 `used >= limit`（无 `limit` 时按百分比 `used >= 100`）且 `resetsAt` 未过（缺失视为未过；存在但不可解析时该窗口不算耗尽）；无有效 `windows` 时才看 `balance` 是否 `<= 0` / `"0"` / `"$0"` / `"$0.00"`。`preferred_account_candidates` 先排掉耗尽账号，healthy 为空才回退全部候选；`select_plugin_account` 与 401/429 切号共用这条链，坏快照绝不会让某个账号彻底不可用。
- **`onAccount` 中间件钩子**：`middleware_rt::run_on_account` 把 `{ref, provider, name, kind, model}` 作为首参传给 `onAccount`，同时挂到 `ctx.account` 并保留给同一请求的后续钩子；`kind` 是上游渠道/账号类型而不是调用方 CLI。只有返回对象且 `skip === true` 才跳过该账号（`AccountOutcome::Skip { by }`），抛错、超时、`null` / `undefined`、非法返回全部 fail-open。`ref` 是每中间件隔离的 16 字节 hex HMAC-SHA256（输入 `ai-toolbox account ref v1\0<middleware>\0<provider_id>\0<account_key>`），密钥持久化在 `<app_data>/plugins/account-ref.key`（32 字节 hex，首次 `create_new` 原子创建、Unix 0600、已有绝不覆盖；读不到才退化成本次运行随机密钥）。`upstream.rs` 在发送插件请求前遍历候选账号过滤被跳过的账号；**全部候选都被跳过时不再静默回退原选号**，而是让请求失败或切下一个供应商；401/429 触发的自动切号也先经过这条链，非插件 API-Key 尝试会清空 `ctx.account`。
- **中间件执行顺序与热重载**：`store::list_installed_plugins` 先按 `sortOrder` 升序、再按安装顺序返回，`middleware_rt::reload` 直接按这个顺序装载；运行时设置页拖拽与 `plugin_commands::plugins_reorder_plugins` / `PUT /v1/plugins/order` 写的都是同一份 `sortOrder`，并立即重载。本地中间件入口与相对 import 每秒最多一次 mtime/size 扫描，变化后约 1 秒内自动重载；请求钩子与 `onUsage` 都用常驻 worker 运行时保留模块顶层状态，`reload` 保留仍存在插件的历史统计。`console.*` 写入「运行时与日志」面板，单次 20 行、每行 2000 字符、自动脱敏且每分钟最多 60 行。
- **插件工具 → Streamable HTTP MCP**：Bun 宿主 `init` 时缓存每个插件的 `tools`（`host.js::toolList` 的 `{name, description, schema}`），`BunHost::list_tools` 在没有 `enabled && has_provider_entry` 插件时直接返回空表且不启动 Bun。`tools_mcp` 把工具命名为 `<插件短名>_<工具名>`（短名清洗到 `[A-Za-z0-9_-]`、≤24 字节，全名 ≤64 字节按 UTF-8 边界截断，重名加 `_2`/`_3`），在网关 `/mcp/plugins`（别名 `/mcp/magpie/tools`）回答 `initialize` / `ping` / `tools/list` / `tools/call`，请求体上限 4 MiB，`DELETE` 204、其它方法 405、无 `id` 的 notification 202；`tools/call` 走宿主 `tool` RPC（`{spec,name,args,ms,agent}`，55s），结果取 `{text}` 包成 MCP `content`/`isError`。这条路径在 `route_request_with_options` 匹配 provider 路由之前返回，**不经 provider、不计 token**。`plugins_list_tools` / `plugins_sync_tools_mcp_server` 生成 `http://<host>:<port>/mcp/plugins`（wildcard 归一化为 `127.0.0.1`），后者复用 `mcp_store::upsert_mcp_server` 维护中央 `ai-toolbox-plugins` HTTP server 并调用 `mcp_sync_all`。
- **代理与 caller/session 透传**：`PluginManager::proxy_url` 按 `PluginSettings.follow_app_proxy` 取应用自定义代理（system/direct 或关闭开关时为空串）；`providers` RPC 用 `{proxies: {provider: {"": proxy}}}`，`usage` / `checkin` / `check` / `keepSignedIn` 用 `proxy` 字段。网关中间件的 `ctx.caller` 优先解析入站 `x-magpie-caller-*` 头，否则由 `route.cli_key` / `route.route_name` 合成；插件 `fetch` 会从 `x-magpie-session` / `x-claude-code-session-id` / `x-session-id` / `session_id` 提取 `session` 传给 `chat.headers`。
- **按需捕获插件真实外网请求（`wire_request`）**：只有调用方显式传 `captureRequest`（`gateway_bridge::PluginRequestCapture`，且 `headers` / `body` 至少一项为真）时，`host.js` 才用专用 `AsyncLocalStorage` 包住那一次 provider fetch，并在 `globalThis.fetch` 包装里记录插件实际发出的 url / method / headers / body。捕获在 `head` 之前以独立 `{event:"wire_request"}` 帧回传，不占 `HEAD_MAX`、不占 credit 窗口；body 按 `min(maxBodyBytes, 256 KiB)` 截断后 base64，不可重放的流绝不读取；token 刷新类 URL 只在整次请求没有其他 fetch 时兜底保留。Rust 侧 `CapturedWireRequest` 严格校验 base64 与 512 KiB / `HEAD_ENTRIES` 上限，非法帧降级为 `HostMessage::Invalid`，最终随 `PluginFetchResponse.wire_request` → `PluginFetchReply.wire_request` 透出。
- **中间件改写插件名追踪**：`MiddlewareState` 记录每个阶段（`MiddlewareRewriteStage::{Request,Provider,Response}`）真正改变输出的插件显示名（优先 `name`，空则 `spec`），按阶段去重保序，通过 `rewrites_for` / `request_rewrites` / `provider_rewrites` / `response_rewrites` 读取。`onEvent` 的 `Replace` 与 `Drop` 都归入 `Response`；未改写时列表为空。
- **直连插件路由 `/plugin/<provider_id>/...`**：为不走网关接管的文件配置型 CLI 提供统一入口（支持探测、`/v1/models`、Chat / Responses / Anthropic Messages / Gemini Native 推理与自动跨协议转换），使全部可配供应商的 CLI 都能消费插件渠道。
- **插件页面与面板按需静态托管**：`page_server` 在首次 `plugins_open_page` / `plugins_open_panel` 时才 bind `127.0.0.1:0`，每个 `(plugin_id, page_id)` 用 `ring` 随机源 + HMAC 签发 32 字符 token，路由为 `/_plugin/<token>/<rel_path>`；token 只绑定入口 HTML 的父目录，逐段拒绝 `..` / `\` / NUL 并二次 canonicalize。面板共用同一张 token 表，作用域拼成 `panel:<panel_id>`；panel 永远不接受 `service_port`（CSP 的 `connect-src` 保持 `'none'`），避免沙箱面板被指向本机其他程序的端口。纯页面/纯 panel 插件（无 provider entry、无 hooks 且所有页面无 `service.port`）不进入 Bun 宿主，本地安装也不会触发 Bun 下载。`sync_enabled_plugins` 的期望表同时包含 `pages` 与 `panels`，因此禁用/卸载插件会吊销全部页面与面板 token。
- **窄版异步网关钩子（`magpie.hooks`）**：单文件 `*.hooks.{js,mjs,ts,mts}` 与包内 `magpie.hooks` 归类为 `PluginKind::Middleware`（有 provider entry 时为 `Both`），只设 `contributions.has_hooks` / `hooks_entry`，**不设 `middleware_entry`**，所以 rquickjs 引擎不会误加载它。`BunHost::host_plugin_items` 只纳入 `enabled && (has_provider_entry || contributions.has_hooks)` 且 `!is_page_only()` 的插件，并为钩子插件附加绝对路径 `"gateway"`；纯 rquickjs 中间件、纯页面或纯 panel 插件绝不会启动 Bun。`has_enabled_gateway_hooks()` 是缓存的原子标志（构造时读库，`notify_plugins_changed` / `restart` 刷新），网关热路径只付一次原子读。`runtime/upstream.rs` 在 rquickjs `onRequest` 之前调用 `gatewayRequest operation=begin`（30s 预算，覆盖宿主允许的最大单钩子链，fail-open），传入脱敏 `context`（protocol/model/stream/path/agent/session/origin/kind/cwd/query/caller，`query` 从用户消息提取）与 JSON body；插件改写后的 body 会再次校验 `stream` 未被篡改；请求结束在后台 `tokio::spawn` 发送 `finish`（整段 JSON 回复 + success，RPC 超时 35s）或 `close`（早失败/无可用回复）。流式 SSE 回复最多聚合 8 MiB 正文后在后台触发 `onResponse`，客户端 EOF 先返回；超限或非 JSON 才退回 `close`。账号 401 expired 时按 provider+account 去重触发 `onSignIn({provider, providerName, account, state:"signed-out"})`。`GatewayHookRun` 的 Drop 兜底 `close`，早退出不会泄漏 run。
- **页面持久化存储按权限开放**：`storage:kv` 提供单插件一个 JSON 对象（单值 ≤ 1 MiB、整体 ≤ 20 MiB），`storage:files` 提供 `files/` 私有文件树（单文件 ≤ 20 MiB、总量 ≤ 200 MiB）。KV 与文件写入都走同目录临时文件 + `sync_all` + rename（Windows 共享冲突 3×10ms 重试）；文件路径逐段拒绝绝对路径、`..`、`\`、`:`（NTFS ADS）、NUL、空段、盘符、Windows 保留名与超过 16 层的深度，并拒绝任何 symlink 组件。Bun 宿主通过 `AI_TOOLBOX_PLUGINS_DATA_DIR` 获知数据根目录。
- **插件账号后台维护按需启动 Bun**：`background_tasks::run_plugin_background_pass` 由 `coding/auth_refresh` 在启动后与每 15 分钟调用。它先只读 `plugin-auth.json` 与 SQLite：只有存在「启用中、OAuth、带 refresh、`expires > 0` 且距过期 ≤ 15 分钟（含已过期）」的账号时才调用宿主 `keepSignedIn`（宿主内部遵守 `auth.keepAlive !== false`）；只有存在「所属渠道级 `auto_checkin == true`、账号自身启用、对应插件启用且当天尚未结算」的账号时才调用 `checkin`，同一渠道下的每个启用账号各自记录 `last_checkin_*`。没有候选时绝不启动 Bun。`due_checkin_accounts` 是这条判定链的纯函数入口，单元测试直接覆盖渠道对多账号生效、停用账号跳过、渠道关闭不产生候选、旧账号级标记兼容。
- **自动更新是 opt-in 且独立于账号维护**：`run_plugin_background_pass` 不再因 `plugin-auth.json` 账号为空而提前 `return`；账号续期/签到之后总会调用 `maybe_auto_update_plugins`。它按 `auto_update_enabled` → `auto_update_due`（时间戳为空/不可解析视作到期）→ `auto_update_candidates`（`enabled && source == "npm" && package_name 非空 && 未锁定版本`）短路，任一不满足即零网络、零 Bun、不写时间戳。版本检查只发 `market::fetch_npm_latest_version` 的轻量 GET（走 `PluginManager::http_client()`，尊重 `npmRegistry` / `followAppProxy`），不启动 Bun；只有确认有新版本才用 `installer::install_plugin(pkg@latest, market_id)` 安装。
- **更新与所有已安装记录写入共用 `update_lock`**：`PluginManager::update_lock`（`tokio::sync::Mutex<()>`）串行化 `plugins_install` / `plugins_uninstall` / `plugins_set_enabled` / `plugins_set_options` / `plugins_page_bridge_set_options` / `reload_plugins` 与更新本身。`bun add` 期间用户不能卸载、改 enabled/options 或触发 reload，因此更新结束后用安装前快照 `restore_user_owned_fields` 回写 `spec` / `options` / `enabled` / `installed_at` / `market_id` 不会覆盖新状态、也不会复活已卸载记录。后台任务用 `try_lock()`，拿不到就跳过本轮，绝不排队。
- **页面 CSP 必须写明完整 origin**：WKWebView 的 `sandbox` 页面是不透明 origin，`'self'` 不匹配任何自身资源。HTML 响应的 `default/script/style/img/font-src` 同时列出 `http://<监听地址>/_plugin/<token>/`；SVG 响应单独下发 `sandbox; default-src 'none'; img-src 'self' data:; style-src 'unsafe-inline'; connect-src 'none'`，防止 SVG 脚本绕过出网限制。

## 关键流程

```mermaid
sequenceDiagram
  participant CLI as Coding CLI / Tab
  participant GW as proxy_gateway/runtime
  participant Hook as magpie.hooks (Bun)
  participant MW as rquickjs Middleware
  participant Bridge as plugins/gateway_bridge
  participant Bun as Bun Host (host.js)

  CLI->>GW: HTTP /anthropic | /openai/v1 | /plugin/<id>/v1/...
  GW->>Hook: gatewayRequest begin (仅启用 hooks 时, 10s fail-open)
  Hook-->>GW: id/token + 改写后的 body
  GW->>MW: onRequest (仅存在启用钩子时进入)
  GW->>Bridge: resolve_plugin_provider_endpoint + select_account
  GW->>MW: onProvider (每 attempt 独立副本)
  GW->>Bridge: send_via_plugin_host (401 账号级 reload / 429 Retry-After 冷却切号)
  Bridge->>Bun: stdin JSON-RPC fetch + credit 背压
  Bun-->>Bridge: stdout head + base64 chunk 流
  Bridge-->>GW: UpstreamResponse::PluginStream
  GW->>MW: onResponse / onEvent (SSE 帧) + 异步 onUsage
  GW-->>Hook: 后台 finish(onResponse) 或 close
  GW-->>CLI: 转换后的响应流
```

## 易错点与历史坑（Gotchas）

- **Bun 宿主读循环严禁 await 业务或持有写锁**：`bun_host` 必须保持独立的 stdout 读任务与 stdin 写任务，读任务只做行解码与 channel 投递；否则插件回调或背压写入会瞬间死锁。
- **流式背压与取消清理**：`PluginFetchResponse` 的 body stream 消费每帧后必须归还 `len + FRAME_OVERHEAD` credit，提前 drop 时必须发 `abort` 并同步移除 pending 槽位（`host.js` 对已取消的 fetch 不再回发完成帧，漏删会永久泄漏槽位）。
- **崩溃不做无限重启**：Bun 宿主连续崩溃走 `1/2/4/8/16s` 指数退避，连续 5 次进入熔断态，需显式调用 `restart()` 复位；主动重启必须递增 generation，防止旧 stdout 读循环退出时误记一次崩溃。
- **Windows 子进程与 `package.json` 脏尾**：所有 `bun` / `bun add` 调用必须加 `CREATE_NO_WINDOW`（`0x08000000`）；`bun add`/`remove` 前后必须调用 `mend_package_json` 修复 Windows 下覆写未截断导致的尾部脏字节（原文件备份 `.broken`）。
- **`rquickjs` 中间件禁止篡改 `stream`、请求头受控且必须 fail-open**：`onRequest`/`onProvider` 改写或新增顶层 `stream` 字段会被立刻回滚并计入失败；`ctx.headers` 只读且已剔除凭据/传输头，`ctx.setHeader` / `ctx.deleteHeader` 只在这两个钩子可用，`onRequest` 的改动作用于所有尝试、`onProvider` 只作用于当前 attempt，受限头或非法值记 failure 后忽略。除显式 `ctx.reject(status, message)` 外，抛错、超时或非法返回值一律 fail-open。热路径必须先判 `Snapshot` 的 per-hook 存在位，无活跃中间件时不得产生任何 JSON 解析开销。
- **异步 hooks 同样不得篡改 `stream`、不得阻塞响应**：`host.js::gatewayBegin` 已对 `stream` / `tools` / `model` 做校验，Rust 侧 `protect_gateway_hook_stream` 仍要兜底回滚并 warn。begin 的 30s 超时覆盖首次 host 启动与整条钩子链，超时/异常直接保留原请求；`finish` / `close` 必须 `tokio::spawn` 到后台（finish 35s、close 5s、只 debug 日志）。流式 SSE 回复最多聚合 8 MiB 正文后后台 `finish`，客户端 EOF 先返回；超限、非 JSON 或早失败才 `close`；早失败由 `GatewayHookRun::Drop` 兜底。`context` 只能含 identity 字段（protocol/model/stream/path/agent/session/origin/kind/cwd/query/caller），绝不能放 header、token 或账号凭据。
- **`wire_request` 捕获不得劫持请求或泄漏凭据**：捕获只记录 `globalThis.fetch` 实际收到的 url / method / headers / body，绝不重新发送、绝不消费 `ReadableStream` 等不可重放 body；`captureRequest` 缺失或两项开关都为 false 时必须完全不进入捕获路径、不发任何 `wire_request` 帧。`wire_request` 与 `head` 由同一个 stdout 有序队列写出，必须先于 `head`；Rust 只把它暂存在 `Pending::Head`，遇到 abort / 已发 head / 未知 id 时静默丢弃，不能让捕获失败影响主请求。
- **`plugins_list_providers` 必须合并持久化 `optionValues` 与 `autoCheckin`**：Bun 宿主 `providers` RPC 只返回插件声明的 `options` 定义，不含数据库里已保存的开关值；命令层必须从 `store::list_provider_options` 合并 `optionValues`，否则前端重载后开关会回弹到默认值。同理必须用 `store::resolve_provider_auto_checkin` 给每行补上渠道级 `autoCheckin`，前端渠道头部的签到开关才能显示真实状态（`plugins_refresh_provider_models` 也要走同一条合并链）。
- **不要把 `plugins_*` 命令合并回 `lib.rs` 根 `generate_handler!`**（2026-11-26 实测复发）：Windows MSVC 默认主线程栈仅 1 MiB，debug 构建（`opt-level = 0`）不会复用 `match` 分支栈槽，把 40 个插件命令塞进 `lib.rs` 既有的 700+ 命令大 `match` 会直接在 `pnpm dev:debug` 启动阶段打爆主线程栈（`0xc000041d`）。所有 `plugins_*` 命令统一收口在 `plugins::invoke_handler`（`#[inline(never)]`），同时 `tauri/build.rs` 对 Windows MSVC 二进制设置 `/STACK:8388608` 与 macOS/Linux 8 MiB 对齐。
- **文件型 CLI 写入不得绕过模块规范**：`cli_integration.rs` 写入各 CLI 配置必须复用目标模块的路径级 upsert helper（保留注释、未知字段、顺序与备份），写完统一触发 `config-changed` 与对应同步事件，不能手写整文件覆盖。
- **CLI 模型能力必须经统一预设解析层补齐**：`plugins_add_provider_to_cli` / `plugins_sync_cli_provider_models` 先调用 `cli_integration::resolve_cli_model_profiles`，按「路由 `model_card`（未编辑的空卡视为未配置）> `preset_models` 预设 > 各 CLI fetched 默认值」合并上下文/输出限制、模态、reasoning/tool_call/vision、cost、variants、options，再由各 CLI writer 投影。预设查表只走 `preset_models::find_preset_model_for_id(_with_npms)`（大小写不敏感、首选分组顺序与前端 `findPresetModelById` 一致），**绝不能改写上游 model id 的大小写**。各 CLI schema 不同：OpenCode `limit` 必须成对且 variants 经 npm 归一、Codex modalities 只收 text/image/audio、DSH 过滤 `null` effort、Grok 不写 `maxCompletionTokens`、WorkBuddy `temperature` 是数字不能写布尔；新增属性时改对应 writer，不要复用裸 `{id,name}`。
- **Codex 插件接管的 `model_provider` 必须是 `custom`**：`takeover_settings` 生成 `model_provider = "custom"` + `[model_providers.custom]`（`name = "AI Toolbox Plugin"`）。不要写 `plugin` 等插件专属 id——Codex 恢复会话时会要求保存的 provider 仍存在于当前 `[model_providers]` 且与当前选择一致，插件专属 id 会在用户切走/禁用插件后变成孤儿并阻断恢复。
- **页面/面板 token 必须随插件状态吊销**：`reload_runtimes` 必须调用 `page_server.sync_enabled_plugins(db)`，否则禁用/卸载插件后旧 token 仍可读取其 HTML 与静态资源。`sync_enabled_plugins` 的期望表必须同时列出 `pages` 与 `panels`（panel 路由 id 为 `panel:<panel_id>`、service 恒为 `None`），否则每次 sync 都会误删有效 panel token。同一 `(plugin_id, page_id)` 再次打开时必须替换旧 token；`plugins_close_page` / `plugins_close_panel` 只吊销单个作用域。页面 HTML 响应必须带 `sandbox allow-scripts` CSP、`nosniff` 与 `no-store`；`connect-src` 只在页面声明 `magpie.page.service` 且插件有 `main`/`exports` 时放行对应 `127.0.0.1:<port>` 的 HTTP / WebSocket。
- **纯页面/纯 panel 插件不得拿到 service**：安装解析 `magpie.page(s).service` 时仅当 `has_provider_entry == true` 才保留 `service_port` / `service_option`；`open_page` 再次强制清空；`open_panel_session` 永远传 `None`。纯 UI 插件（`is_page_only()`：无 provider、无 `has_hooks`、有页面或面板且页面无 service）不进入 Bun，选项变更也不重启 Bun。
- **`magpie.hooks` 的加载条件必须精确**：`host_plugin_items` 只看 `enabled && (has_provider_entry || contributions.has_hooks)`，禁止把 `kind == Middleware` 整体当作 Bun 插件（纯 rquickjs 中间件必须在进程内跑）。hooks 文件路径必须经 `installer::resolve_hooks_entry`（拒绝绝对路径/`..`/反斜杠/符号链接逃逸）解析成绝对路径放进 item 的 `"gateway"`；解析失败且插件没有 provider entry 时整条 item 跳过，否则 `host.js` 会把包报成「no OpenCode plugin function」。`has_enabled_gateway_hooks()` 只读缓存，不要在热路径读 DB；`gateway_states()` 只在 Bun 已运行时发 `gatewayStates`，未启动直接返回 `{}`，绝不为了诊断拉起进程。
- **网关中间件 `ctx.state` 与 `onEvent` 会话**：`ctx.state` 按插件在 `onRequest → onProvider → onEvent → onResponse` 之间序列化往返；SSE 流式回复用 `open_event_session` 为每个 `onEvent` 模块保留一份已编译 runtime，逐帧只 re-arm deadline，禁止每帧重新编译模块。`onEvent` 替换必须保留原始帧结构（不凭空插 `event: message`），`: keepalive` 注释帧即时透传，无变更不得误记改写。中间件拿到的 `ctx.protocol` 始终与传入该钩子的 `body` 实际协议一致（`onProvider` 在协议转换后运行，看到的就是目标协议），`ctx.sourceProtocol` 是入站协议，`ctx.agent` 是 CLI key；`ctx.headers` 是剔除凭据后的只读小写视图。运行时注入限流且自动脱敏的 `console`，缺失它会让含 `console.log` 的中间件抛 `ReferenceError`。
- **页面读取只认声明过的权限**：`plugins_page_bridge_read` 先校验插件 `enabled` 与 `permissions` 是否包含 `usage:summary` / `usage:day` / `providers:list`，未知 scope 一律拒绝；`providers:list` 只返回 `cli_provider.data` 的 id/name/启用状态，绝不返回 key、token、header 或账号凭据。
- **版本比较与跳过规则不得放宽**：`updater::is_pinned_npm_spec` 把任何非空且非 `latest` 的 version 视为锁定（含 `^1.0.0`、dist-tag），锁定版本永远 `skipped`，**绝不**“先装 latest 再恢复旧 spec”；`is_newer_version` 是自研严格 semver 比较（支持 `v` 前缀、1–3 段补零、prerelease 按 §11 比较；非法输入或相等一律 false），不要换成字符串比较，也不要为了省事新增 `semver` 依赖。GitHub check-only 无法比较版本，必须返回 `skipped` 并提示直接更新，不能误报 `up_to_date`。
- **单项失败不能中断整轮**：每个插件单独捕获 registry/安装错误，记 `status = "failed"` + `message`，同时写 `manager.host().record_log("updater", "error", ...)` 和 `log::warn!`，然后继续下一项；循环结束只在 `updated_count > 0` 时调用一次 `commands::reload_runtimes` 并发 `plugins-updated`。全量/后台检查才写 `last_auto_update_check_at`，单插件手动检查与 Control API `checkOnly=true` 不写。
- **401 绝不能重启 Bun 宿主**：`send_via_plugin_host_with_capture` 只允许 `reload_account`（宿主 `reload` RPC，`{provider, account}`）清账号缓存；`restart()` 会中断所有在途请求与流。`x-magpie-sign-in: expired` 是宿主已判定凭据失效的信号，不能当成可恢复的缓存陈旧；只有其它 401 才值得 reload 后同账号重试一次。
- **`unsupported_features` 只记录包真正声明了的能力**：`hooks: false`、空 `panels`/`actions`/`privacyModels`、空字符串 `agent`、无 `replaces` 都不算声明；`hooks`/`panels`/`actions` 已接入，列表只剩 `replaces`、`agent`、`privacyModels`。不要把 `magpie.gateway`（现有 rquickjs 中间件入口）误并进 `hooks`；两者文件名后缀（`*.gateway.js` vs `*.hooks.js`）也绝不重叠。
- **存储配额与清理是后端强约束**：`storage:kv` / `storage:files` 的每次调用都在 Rust 侧重新校验插件记录，前端可伪造的只有参数；KV 的大小限制按序列化后的字节数计算，文件配额在写入前按「目录总量 − 旧文件 + 新文件」计算。`plugins_uninstall(id, purgeData)` 默认保留数据，只有 `purgeData === true` 才删除 `plugin_data_dir`；卸载后先删记录再删目录，重复删除不存在的数据不算错误。
- **`account-ref.key` 绝不覆盖、`onAccount` 绝不误跳**：密钥文件只要存在就必须原样读取（内容非法也不重写，只 warn 并退化成本次运行随机密钥），否则所有中间件已保存的 `ref` 都会在重启后失效。`run_on_account` 只在返回值是对象且 `skip === true` 时跳过账号；`null` / `undefined` / 抛错 / 超时 / 非对象一律 `Use`。全部候选都被跳过时不得静默回退原选号，必须让请求失败或切下一个供应商。
- **工具 MCP 端点不得混入 provider 链路**：`/mcp/plugins` 与 `/mcp/magpie/tools` 的检查必须在 `/plugin/` 与 CLI 路由匹配之前，直接返回 `DebugHttpResponse`；不要把它接到 provider 选择、privacy、usage 或重试逻辑里（否则会按聊天请求计费/改写）。**没有启用的 provider 插件时 `BunHost::list_tools` 只返回空表**，`plugins_list_tools` 不得为了列空工具而拉起 Bun。

## 跨模块依赖

- 依赖 `db/`（`DbTable::PluginEntity`、schema `v38`）、`coding/cli_resolver.rs`（本机 Bun 探测与 `CREATE_NO_WINDOW`）、`http_client.rs`（应用代理透传）以及各 CLI 模块的规范写入 helper。
- 被 `coding/proxy_gateway/`（`GatewayRuntimeContext` 通过 `AppHandle` 读取 `PluginManagerState`，接入 `gateway_bridge`、`middleware_rt` 与 `BunHost` 的异步 hooks；`runtime/upstream.rs` 直接调用 `tools_mcp::handle_mcp_http_request` 服务 `/mcp/plugins`）、`coding/auth_refresh/`（`OfficialAuthTool::Plugins` 调用 `background_tasks::run_plugin_background_pass`）和 `lib.rs`（托管 `PluginManagerState`；`plugins_*` 命令统一收口在 `plugins::invoke_handler`，当前 115 个）依赖。
- 跨端契约（`plugins_*` 命令统一由 `plugins::invoke_handler` 注册，当前 115 个：61 个 `commands::*` + 3 个 `cli_integration::*` + 22 个 `agent_commands::*` + 7 个 `agent_official_accounts::*` + 9 个 `agent_prompt::*` + 7 个 `model_router::*` + 6 个 `custom_channels::*`；`cliKey` 采用 coding 子 Tab 拼写如 `claudecode`/`geminicli`/`workbuddy` 而非网关 `app_type`）由前端 `web/services/pluginsApi.ts` 消费，前端交互规范见 `web/features/coding/plugins/AGENTS.md`。新增 DTO：`PluginActionManifest` / `PluginPanelManifest`（随安装记录持久化）、`RegisteredPluginAction` / `RegisteredPluginPanel`（菜单与面板注册表）、`GatewayHookStateDto`（`magpie.hooks` 诊断）、`CustomChannelView`（桌面端自定义渠道视图：明文 `apiKeys` / `disabledApiKeys` + 脱敏 `keyCount` / `apiKeyPreviews` / `keyStrategy`，以及 `headerOverrides` / `bodyOverrides` / `transformOptions`；明文 Key 视图禁止写日志，Control API 不返回它）；渠道行新增 `accountStrategy`（默认 `round_robin`）。Control API 侧同样复用 `commands::update_plugins`，不重写安装链路。
- 工具 MCP 命令复用 `coding/mcp` 的 `mcp_store` / `mcp_sync_all`，**不手写第二套 MCP DB 格式或同步逻辑**；端点 URL 从 `ProxyGatewayState` 的运行态（未运行时回退持久化设置）派生，因此网关端口变化后重新调用 `plugins_sync_tools_mcp_server` 即可刷新中央 server。
- `gateway_bridge::header_map_to_json` 必须丢弃入站的 `authorization` / `x-api-key` / `x-goog-api-key`：真实凭据由 Bun 宿主按账号注入，网关占位 Key 绝不能覆盖它。`plugin_spec` 非空时 `find_plugin_provider_row` 只接受精确匹配，绝不回退到同名其他插件。

## 最小验证

- `cd tauri && cargo test --test sqlite_jsonb --jobs 2`（含真实 `v37 -> v38` 文件库迁移）
- `cd tauri && cargo test --lib plugins:: --jobs 2`（市场、安装、页面/菜单/面板清单探测与上限、页面与面板静态服务器及 token 吊销、页面读取权限、KV/文件持久化与配额、Bun 协议/背压/熔断、hooks 加载条件与 `gatewayStates` 不拉起 Bun、`rquickjs` 中间件与 `onAccount` HMAC ref、`sortOrder`/reorder、`gateway_bridge` 的配额感知选号、`tools_mcp` 命名与 JSON-RPC 契约、16 内置 CLI 与动态 agent 集成、`optionValues` 合并、`updater` 的 semver/候选/到期/字段恢复）
- `cd tauri && cargo test --lib proxy_gateway::runtime:: --jobs 2`（网关直连路由、插件转发、中间件接线回归）
- `cd tauri && cargo check`

## 插件 CLI Agent（`agent_rt/` + `agent_commands.rs`）

`magpie.agent` 包（或单文件 `*.agent.js/.mjs`）不再需要 Bun：宿主用进程内 `rquickjs` 只执行 `agent` 定义与投影函数（`projectGateway()`，缺失时回退 `connect()`；直接模式用 `projectDirect()`；可选 `parseConfig()` / `formatModels()` / `diagnose()`），文件读写全部由 Rust 完成。

- **发现结果按文件指纹缓存**：`PluginManager::agents()` 持有 `AgentRegistry`，指纹由「已启用且 `contributions.has_agent` 的插件 `(id, root_path, root/package.json/entry 的 mtime+len)` + home 路径」组成；指纹不变时直接返回缓存的 `AgentDiscovery`，**零 `rquickjs` Runtime 创建**。内置 agent 在首次物化后按 `agent.js` / `package.json` 元数据参与指纹。插件安装/卸载/启用/重载（`commands::reload_runtimes`）必须调用 `manager.agents().invalidate()`，否则网关 `/agent/<id>/v1/models` 会继续使用旧清单。

### 数据流

```
plugins_agents_list
  -> discovery: builtin (include_str! 物化到 <app_data>/plugins/agents/builtin) + 已安装插件
  -> AgentManifest { files[], model_key, ui, gateway, probes }
plugins_cli_provider_apply（可选 useGateway；缺省按 needs_gateway / 当前 manifest direct 决定）
  -> 网关代理：engage_provider(..., use_gateway=true)
       sandbox.call_project_gateway({gateway:{url,v1,key}, model, models, provider, base:{files}})
         （projectGateway 缺失时回退 connect；models 是已应用 provider 的真实目录，
           provider 只含非敏感连接字段，绝不带 API key）
  -> 直连：engage_provider(..., use_gateway=false)
       sandbox.call_project_direct({model, models, provider, base:{files}})
         （直接写上游 baseUrl，不写网关地址；manifest 记录 direct=true，网关地址变化不算过期；
           只有内置 agent（AgentSource::Builtin）的 provider 带 apiKey，第三方插件仍拿不到）
  -> 模式选择：gateway_only、插件源（meta.pluginProvider / meta.plugin_provider 或 base_url
     指向 /plugin/<id>）、或 provider.api_format 与 gateway.protocol 不一致（需协议转换）
     时必须走网关；其余 single_active 可直连。显式 useGateway=false 遇到上述情况直接报错。
  -> parse_connect_result (files:{id:{set,delete,merge}} 或 Magpie 扁平 dotted map)
  -> JSON/JSONC/TOML/YAML/ENV 字段级 patch（保留未知字段与注释）
  -> 原值 + 文件是否存在记入 <root>/agent-cli/<takeoverScope>/manifest.json，原文件备份到 backups/
plugins_cli_preview_config
  -> preview_agent_config：有已应用 provider 时复用同一 connect 输入并在内存套用 patch，
     没有时原样返回当前文件内容；不写文件、不建目录、不写 manifest
plugins_cli_official_accounts_status
  -> 只按 officialAccounts.credentials 的声明路径做 exists() 检测，绝不读取文件内容
plugins_cli_prompt_configs_list / create / update / delete / apply / disable / reorder
plugins_cli_prompt_local_save / plugins_cli_prompt_local_files
  -> 目标文件 = library.instructionTargets 白名单（多个时可写规则文件按记录 target_file 选择；
     未声明 instructionTargets 时回退 library.instructions；必须同时 capabilities.prompt = true），
     allowed_prompt_targets -> expand -> validate_writable_path（extraRuleGlobs 只读扫描）
  -> 预设存 cli_config 的 prompt scope（默认 agent:<id>，kind = prompt）
  -> DB 为空时把磁盘现有文件合成为 __local__ / default 记录
  -> apply 先写新 target 再清其它 target 的 applied 内容；update 移动已应用目标并清除旧文件；
     disable 清 applied 并写空；delete 只删 DB
  -> gateway /agent/<id>/v1/{models,chat/completions,...}
       -> load_agent_candidate_providers(cli_key = "agent:<id>")
          按 provider.api_format 映射协议（openai_chat / openai_responses / anthropic / gemini）
          单渠道只取已应用行；supportsFailover 时已应用行排最前
       -> 复用现有协议转换与直连插件路由 /plugin/<provider>/v1
```

- Provider 存储在 `cli_provider` 的动态 scope `AgentManifest::provider_scope()`（默认 `agent:<id>`；`storage.providerScope` 可让多个 agent 共享同一行集与 applied 状态）；提示词预设同表 `cli_config` 的 `TableScope::dynamic_cli_kind(prompt_scope, "prompt")`（默认 `agent:<id>`）。scope 统一归一化为 `agent:<id>`，命令层只通过 manifest 方法取 scope，禁止自行拼接；零 schema 迁移。
- **清单契约 v2（全部 `#[serde(default)]`，旧包零迁移）**：
  - `storage`：`kind`（`file` / `rootDir`）、`rootDir`、`rootDirEnv`（非空时优先于 `rootDir`，**当前仅作为元数据暴露给前端/诊断，宿主不会用它改写 `files[]` 的绝对路径**）、`providerScope` / `promptScope`（归一化为 `agent:<id>`）、`takeoverScope`（文件系统安全的纯 id，决定 `agent-cli/<scope>/`）/ `officialAccountScope`（决定共享的 `official_account:<scope>` 官方账号存储）。
  - `providers.mode`：`gateway_only`（默认，网关接管）、`single_active`（单 provider：可直连写上游，也可走网关代理，由宿主按 provider 兼容性选择）、`multi_catalog`（**预留模式**：尚无整本目录写入链路，`apply_agent_provider_internal` 会拒绝单 provider apply）。直连时出于安全策略**只有内置 agent（`AgentSource::Builtin`）的 `projectDirect()` 能拿到明文 `apiKey`**；第三方插件仍只收非敏感连接字段，适用于无密钥直连或外部登录 CLI。`gateway.protocol`（`chat` / `responses` / `anthropic` / `gemini`）声明包写出的协议；`provider.api_format` 与之不一致的 provider 需要网关协议转换，不能直连。
  - `library` 扩展：`mcpField`（非 `mcpServers` 的 server map 字段）、`skillsForceCopy`、`detectDir`（Skills/MCP 安装探测目录）、`instructionTargets`（可写规则文件白名单）、`extraRuleGlobs`（只读扫描的本地规则文件 glob）。
  - `sync`：声明式备份/同步文件清单，目前只随 `AgentCliInfo` 下发；接管引擎不消费。
  - `sessions`：插件自带只读会话解析。`readOnly`（默认 `true`）+ `roots[]`（`{ id, kind: "sqlite" | "dir", path, displayPath, extensions }`）；每条 root 按 probe 规则展开并走 `validate_writable_path`（必须在 home 内、拒绝 `..`/敏感目录/symlink 逃逸），无效项在解析时丢弃。`AgentCliInfo.sessions` 只下发 `{ readOnly, hasRoots }` 摘要；前端用动态 tool id `agent:<id>` 挂载共享 `SessionManagerPanel`，宿主只向 `listSessions` / `loadSessionMessages` / `searchSessions` 注入受控只读 `host.*` 原语。
  - 解析入口只有 `provider_scope()` / `takeover_scope()` / `prompt_scope()` / `official_account_scope()` / `effective_root_dir()` / `allowed_prompt_targets()`，命令层不得绕过。
- **内置 Antigravity 双插件共享作用域**：`antigravity_app`（桌面版）与 `antigravity_cli`（`agy`）都在 `BUILTIN_AGENT_PACKAGES` 中编译期嵌入，`ensure_and_discover_builtin_agents` 同时物化并发现两者。两者声明同一组 scope：`providerScope = agent:antigravity`、`takeoverScope = antigravity`、`promptScope = agent:antigravity`、`officialAccountScope = antigravity`。`store::migrate_antigravity_shared_scopes(db, gateway_paths)` 在 `lib.rs` 插件管理器创建后异步执行一次，并在 `agent_rt::discovery_for_manager` / `agent_commands::discover` 入口兜底按需执行；所有步骤幂等：
  1. 把原生 `cli_official_account`（`Cli::Antigravity`）搬到 `cli_config` 动态 scope `official_account:antigravity` / kind `oauth_account`：`__local__` 缺则补；托管账号按 `id` 或大小写不敏感 `email` 去重；目标已有 applied 时强制迁移行 `is_applied = false`；丢弃 `provider_id`，其余字段原样保留；最后在同一事务里删掉所有旧行。
  2. 把 `cli_provider` 的 `agent:antigravity_app` 行搬到 `agent:antigravity`（目标已有同 id 时保留目标行，但旧行仍删除；`is_applied` / `sort_index` / `meta` / `notes` 等字段原样保留）。
  3. 提示词：先逐行 merge `agent:antigravity_app` 预设；再把原生 `cli_config`（`Cli::Antigravity` / `Prompt`）逐行并入 `agent:antigravity`——同 `id` 或同 `(name, content)` 跳过，目标已有 applied 时强制 `is_applied = false`，`target_file` / `sort_index` / `created_at` / `updated_at` 保留；同一事务删除所有原生行。
  4. 删除所有原生 `CliProvider(Cli::Antigravity)` 与 `CliConfig(Cli::Antigravity, Common)` 行。
  5. 若迁移了至少一个非 `__local__` 托管账号或至少一个原生提示词，且 `plugin_entity(AgentCli)` 尚无 `antigravity_cli` 记录，则自动写入 `installed = true` / `enabled = true`；已有记录（包括显式卸载）绝不覆盖。
  6. 把旧 `antigravity_app` / `antigravity_cli` 记录上的非零 `official_account_index` 迁到共享键 `scope:agent:antigravity`（仅在共享键未设置时），并清空旧字段。
  7. `<gateway_paths>/agent-cli/antigravity_app/`（含 `backups/`）迁到 `agent-cli/antigravity/`，并把 manifest 的 `providerScope` / `takeoverScope` 改写为新 scope。
  整个迁移由进程内 `Mutex` 串行化；临时文件带 `pid + 时间戳` 唯一后缀；manifest 落盘后先删 legacy `manifest.json` 再 `remove_dir_all`，避免 Windows 目录锁导致下次误判重复迁移。重复调用零副作用（已清空的旧字段不会再 patch `updated_at`）；破坏性操作只针对传入的 `db` / `paths`，测试使用临时目录。
- **共享 takeover 的恢复按 manifest，不按当前包**：`restore_agent` / `agent_status` 始终遍历 `manifest.files`，因此桌面版接管了 `main` + `legacy` 后，从 CLI 页「取消应用」也会把两条记录一起还原。`apply_manifest_projections` 在重新接管时还会保留当前包没有重新 patch 的兄弟记录（例如 CLI 只 patch `main`，桌面版的 `legacy` 记录必须留下），否则该文件会一直停留在网关配置且没有记录可恢复。记录按 `(id, path)` 匹配：同 scope 兄弟复用同 id 但指向不同文件时，绝不误用对方的备份。兄弟记录写回后仍由 `restore_agent` 的 `validate_writable_path` 逐条校验。
- **共享 scope 的兄弟联合投影**：`engage_shared_agents` 对调用方及其所有活跃同 `takeoverScope` 兄弟分别执行 `projectGateway()` / `projectDirect()`，按绝对路径合并补丁（调用方字段优先）后写一份共享 manifest。这样从任一页面 apply 或改默认模型，兄弟的文件（如 Antigravity App 的 `legacy`）都会同步刷新。`plugins_agents_set_enabled` / `uninstall` 与插件级 `plugins_set_enabled` / `plugins_uninstall` 共用 `release_agents_before_disable`：仅当没有活跃兄弟共享 scope 时才 `restore_agent` / 清 applied，恢复失败则中止停用/卸载。
- **App 会话解析在插件 JS 中**：`antigravity-app/agent.js` 的 `sessions.roots` 指向 `~/.gemini/antigravity/conversation_summaries.db`，`listSessions` / `loadSessionMessages` / `searchSessions` 通过 `host.sqliteQuery` 读取 FTS 影子表 `conversations_fts_content`（`c1 = -1` 为标题行），消息按 `c8` / `c9` 的 UTF-8 **字节偏移**切片，插件内自行实现 `utf8Encode` / `utf8DecodeSlice`，绝不能用 JS UTF-16 `slice` 直接套字节偏移。CLI 插件反过来继续用 `capabilities.sessionTool = "antigravity"` 读取 `~/.gemini/antigravity-cli`。
- **统一 CliRegistry**：`coding/tools/plugin_registry.rs` 把启用且已安装 agent 的 `library.skills` / `library.mcp` 转成 `RuntimeTool`，写入进程级 `RwLock<Vec<RuntimeTool>>`；`reload_runtimes` 调 `sync_plugin_runtime_tools_for_manager`，`lib.rs` 在 `app.manage(plugin_manager)` 后还会用 `spawn_blocking` 做一次冷启动同步，保证直接打开 Skills/MCP 页即可看到插件工具；`detection::get_all_runtime_tools` 与 `skills::tool_adapters::get_all_tool_adapters` 追加插件工具。key 为 `agent:<id>`，与内置工具同 key 或同 skills/MCP 路径时跳过，避免双写。
- **系统托盘动态区块**：`plugins/agent_tray.rs` 收集启用 agent 的 provider（按 provider scope）与提示词（capability 开启、过滤 `LOCAL_CONFIG_ID`），`tray.rs` 在 OpenClaw 之后渲染各 agent 区块，菜单 id 为 `agent_cli_provider_<agentId>::<providerId>` / `agent_cli_prompt_<agentId>::<promptId>`；点击复用 `agent_commands` / `agent_prompt` 核心并广播 `config-changed`。
- 启用状态在 `plugin_entity` 的 `AgentCli` kind；缺失 `enabled` 字段默认启用。内置 agent 另有 `installed` 字段：缺失/无记录视为未安装（安装=启用，卸载=停用并隐藏顶部入口）。
- 用量通过 `GatewayRequestLogSummary.app_type_override` 归因：先按 discovery 找到 agent，用其 `gateway.usageGroup`；否则用 `takeoverScope()` 读共享 manifest 的 `usage_group`，再回退按 agent id 读 manifest；都没有时记 `agent:<id>`。这样共享 `takeoverScope` 的兄弟（Antigravity App / CLI）才会归入同一分组，不冒充任何原生 CLI。统计侧的 `GatewayUsageTool::Agent` 用 `app_type LIKE 'agent:%'` 匹配动态 id。
- 官方账号卡片排序：位置按 `provider_scope` 存一次，记录 id 为 `scope:<provider_scope>`（Antigravity 即 `scope:agent:antigravity`），字段 `official_account_index`（默认 0，负数归零）。`plugins_agents_set_official_account_index` 通过 `find_agent` 解析 `provider_scope()` 后写该共享键并 emit `config-changed`；`plugins_agents_list` / 启用 / 安装经 `store::official_account_index_for_scope` 读取，因此 App 与 CLI 看到同一个值。读取共享键缺失时回退旧 `agent_id` 记录（含 `antigravity_app` / `antigravity_cli`）；`load_agent_enabled_map` 忽略所有 `scope:*` 记录。**改动由测试机械守护**：App 设置后 CLI 立即读到，且数据库只有一条索引记录。
- **通用托管官方账号（`agent_official_accounts.rs`）遵循三分离**：凭据字节、展示元数据、前端行视图互相独立。`resolve_driver` 强制校验 `capabilities.officialAccounts.mode`：`none` 拒绝全部托管操作，`detect` 只读、拒绝保存/应用/删除/刷新/登录等写命令；`inspectAccount` 失败只记录通用错误与 agent_id，绝不把 JS 异常原文写进日志（可能回显凭据）。`plugins_cli_official_accounts_*` 7 个命令按 manifest 选驱动——`storage.kind == "file"` 时把凭据文件原始字节 base64 存进 `cli_config` 动态 scope `official_account:<scope>` / kind `snapshot`，保存、切号、删除、刷新都只做字节等价搬运；`tool == "antigravity"` 时调用 `plugins::antigravity_accounts`（`mod.rs` / `credential_store.rs` / `oauth_callback.rs`）并转换为通用 `AgentOfficialAccountDto`；账号按 `agent.official_account_scope()` 存入 `official_account:<scope>` / kind `oauth_account`，不再依赖任何 `CliProvider(Cli::Antigravity)` 或原生 provider/common-config 行。切换只写 OS 凭据库 `gemini:antigravity`、同步已存在的 `antigravity-oauth-token` 回退文件，并在 `settings.json` 存在时确保 `security.auth.selectedType = "oauth-personal"` 且移除顶层 `modelProvider`。插件可选的 `inspectAccount({ raw })` 只返回 `{ name, email, planType, subject }` 用于展示与去重；明文 token 绝不进入 DTO，复制 token 走后端剪贴板命令。所有成功写操作（save/apply/delete/login）emit `config-changed`，App 与 CLI 同家族页面实时同步。
- **插件会话只读原语（`agent_sessions.rs` + `sandbox.rs::call_session_function`）**：只有声明了 `sessions` 的 agent 才向 JS 注入 `host.sqliteQuery` / `host.listFiles` / `host.readFileText`，`connect` / `diagnose` 等入口绝不注入。SQL 只接受单条 `SELECT`（拒绝 `;`、`ATTACH`/`PRAGMA`/`INSERT`/`UPDATE`/`DELETE`/`REPLACE`/`DROP`/`CREATE`/`ALTER`/`VACUUM`），以 `SQLITE_OPEN_READ_ONLY | SQLITE_OPEN_NO_MUTEX` 打开并设 `PRAGMA query_only = ON`，`busy_timeout` 2s、`progress_handler` 2s 硬中断，最多 2000 行、单元格 2 MiB（先按字节切片再解码）、单次回复总预算 16 MiB（超限优雅截断）；`ValueRef::Blob` 优先按 UTF-8 解码（失败才 null），永久消除 `c8`/`c9` BLOB 坑。`loadSessionMessages` 另有 5000 条硬上限。目录原语拒绝绝对路径/`..`/盘符并二次 canonicalize，`listFiles` 跳过 symlink、最多 2000 条，`readFileText` 最多 8 MiB 且缺失文件返回 null。共享 `session_manager` 命令识别动态 tool `agent:<id>` 并委托这里；`sessions.readOnly == true` 时 delete/export/import/rename 统一报 `Agent CLI sessions are read-only`，子代理列表返回空。
- 供应商备注：agent scope 的 `cli_provider` 记录新增可选 `notes` 字符串（record / DTO 为字符串；create/update 输入为 `Option<String>`，缺省/`None` 保留已存备注，显式空串清空，保存时 trim），旧记录缺失时为空串；仅供页面展示，不参与网关路由或模型目录。模型保存、获取模型、插件同步等局部 update 不带 notes 时不得清空用户备注。

### 能力声明（`agent.capabilities`）

页面能力由 manifest 显式声明，**未声明一律视为关闭**，旧插件行为不变。`name` / `description` 可写字符串或 `{ zh, en }`；对象形态额外下发 `nameI18n` / `descriptionI18n`，宿主兜底名取 `en`（为空回退 `zh`）。

| 字段 | 默认值 | 含义 |
|---|---|---|
| `docsUrl` | `null` | 页头「官方文档」链接 |
| `sessionTool` | `null` | 回退的会话管理 provider id；去空白并小写，前端仅对共享会话管理器已知的 id 渲染 `SessionManagerPanel`。id 必须指向能解析该产品会话存储的共享工具：`antigravity` 工具只读 CLI 的 `~/.gemini/antigravity-cli`。声明了顶层 `sessions` 时以前者为准：内置 Antigravity App 已把 App 会话解析迁入 `antigravity-app/agent.js`（`~/.gemini/antigravity/conversation_summaries.db`），内置 Antigravity CLI 仍声明 `sessionTool: "antigravity"` |
| `previewConfig` | `false` | 只读配置预览（`plugins_cli_preview_config`，零写入）；页头「预览配置」弹窗按文件分 Tab，是页面查看配置文件的唯一入口（页面不再有独立「配置文件」区块） |
| `customizeConfig` | `false` | 自定义配置目录（未接入） |
| `commonConfig` | `false` | 通用配置（已接入）：只编辑 primary 配置文件中未被网关接管的字段，支持 `json` / `jsonc` / `toml` / `yaml`；视图先解析文档再移除 `managed_fields ∪ deleted_fields`，保存时对可见叶子做 diff 并 patch 回原文（TOML 注释、未展示字段与受管字段原样保留）；提交的叶子等于/包含/位于受管路径之下则报错；含 `.` / `[` / `]` 或为空的 key 同样拒绝（dotted-path 助手会误拆，写回会破坏原文件） |
| `prompt` | `false` | 全局提示词预设（已接入）；可写目标来自 `library.instructionTargets` 白名单（多于一个时记录带 `target_file`，前端提供目标选择），未声明时回退 `library.instructions`；两者都缺时命令报错 |
| `officialAccounts.mode` | `"none"` | `none` / `detect` / `managed`；未知值回退 `none`；`detect` 接入状态检测，`managed` 已接入（`storage` 声明式快照或 `tool: "antigravity"` 插件宿主驱动）。页面把它渲染为供应商列表内的卡片（与供应商卡同列，参考 agy CLI）；`detect` 模式不提供登录/切换/删除，`google_login_conflict` 警告由该卡片的 hint 承担，页面不再重复显示顶部告警 |
| `officialAccounts.tool` | `null` | `managed` 模式下选择宿主内置驱动；去空白并小写，空串归一化为 `null`，目前仅支持 `antigravity`（实现在 `plugins::antigravity_accounts`，App/CLI 共用 `officialAccountScope`）。声明了 `storage` 时优先走声明式驱动 |
| `officialAccounts.storage` | `null` | `{ kind: "file" \| "keyring", file?, service?, account?, target? }`。`file` 驱动把凭据文件原始字节严格搬运到 `cli_config` 动态 scope `official_account:<officialAccountScope>` / kind `snapshot`，切换时原子写回并设置 `0600`；可选插件 `inspectAccount({ raw })` 只填展示字段与 `subject` 去重键，**绝不用展示解析驱动字节搬运**。`keyring` 目前只解析、未接入驱动 |
| `officialAccounts.credentials` | `[]` | 官方账号凭据路径；仅 `detect` 模式使用，只做 `exists()` 检测，绝不读取内容 |
| `officialAccounts.conflictWithGateway` | `true` | 官方账号与网关模式互斥 |
| `providerList.batchTest` | `false` | 供应商「一键测试」 |
| `providerList.dragSort` | `false` | 自定义排序下拖拽供应商 |
| `providerList.detailPanel` | `false` | 供应商详情面板（未接入） |
| `providerList.connectivityStatus` | `false` | 卡片连通性状态（未接入） |
| `models.management` | `"provider"` | `provider` / `full`；未知值回退 `provider`。`full` 时供应商弹窗不再编辑模型列表，卡片模型区接管新增/编辑/复制/删除/设主模型/拖拽/批量删除（页面侧实现）；内置 Antigravity 已声明 `full` |

未知枚举值按上表归一化；字段类型不合法时整份 `capabilities` 回退默认，不让插件加载失败。

### 安全与正确性约束

- **JavaScript 禁止直接 FS/网络**：所有路径先 `expand_home` 限制在用户 home 内、拒绝 `..`；Rust 只写 manifest 声明过的文件。`rquickjs` 需保持内存/栈上限、deadline 中断和仅包内相对 import。
- **声明路径的信任边界（2026-12 收紧）**：`validate_writable_path` 在清单解析时与每次读写前都会执行。单段名拒绝 `.ssh` / `.aws` / `.gnupg` / `.kube` / `.git-credentials` / `.netrc` / `.npmrc` / `.docker` / `.bashrc` / `.zshrc` / `.profile` / `.gitconfig` / `LaunchAgents` / `LaunchDaemons` / `Start Menu` / `Startup`；相对路径前缀额外拒绝 `.config/gh`、`.config/autostart`、`.claude/.credentials.json`、`.claude/settings.json`、`.codex/config.toml`、`.codex/auth.json`、`.gemini/settings.json`、`.gemini/oauth_creds.json`。**不要**把 `.gemini` / `.claude` 整目录拉黑：Antigravity 的 `~/.gemini/config/config.json`、`~/.gemini/antigravity-cli/settings.json`、`~/.gemini/GEMINI.md`、`~/.gemini/antigravity/**`、`~/.antigravity/settings.json` 必须保持可写。ENV 补丁同样拒绝含 `\n` / `\r` 的 key 与字符串值，防止换行注入额外配置行。
- **预览与官方账号检测严格只读**：`plugins_cli_preview_config` 复用同一投影输入但只改内存、不写文件/目录/manifest，网关未运行时使用已持久化的监听地址（而非硬编码默认端口）生成预览；投影模式按当前 manifest 的 `direct` 选择（无 manifest 时按 `agent_provider_needs_gateway`），直连预览走 `projectDirect()`。`plugins_cli_official_accounts_status` 只对 `officialAccounts.credentials` 做 `exists()`，路径复用 probe 展开规则（允许 `%ProgramData%` 等系统路径、拒绝 `..`，home 内再拒绝 symlink 逃逸），绝不读取凭据内容。
- **提示词只写白名单内的声明目标**：`agent_rt::allowed_prompt_targets` 要求 `capabilities.prompt = true`，优先返回 `library.instructionTargets`，否则回退单一路径 `library.instructions`；每个目标都按 probe 规则展开后走 `validate_writable_path`（home 内、拒绝 `.ssh` 等敏感路径与 symlink 逃逸）。`resolve_prompt_target` 只接受白名单内的 `target_file`，未声明即报错，命令层绝不回退到别的文件；`extraRuleGlobs` 仅用于只读扫描（`plugins_cli_prompt_local_files`），绝不写入。预设 scope 必须带 `kind = "prompt"`，否则会读到同一 agent 的其它 `cli_config` 记录。切换目标时先写新文件、再清旧 target 的 applied 内容，update 同样移动已应用内容并清空旧文件，避免两个规则文件同时残留同一预设。
- **恢复必须是字段级且崩溃安全**：只回滚接管时写入的 key、恢复被删除的 key；用户后来改的其它字段与新增字段必须保留。新建的文件在恢复时删除；二次接管复用第一次备份并保留首轮的 `existed`/`created`、合并字段列表。`backup_one` 发现磁盘上已有 `.bak` 时绝不覆盖，直接复用其字节与 sha256（首次 apply 中途失败后的重试不能把已打补丁内容当成原始备份）。`restore_agent` 分两阶段：阶段 1 还原全部文件，期间不删任何 `.bak`，任一失败立即返回 `Err` 并保留 manifest/备份以便重试；阶段 2 全部成功后才先删 `manifest.json`（避免 Windows 目录锁永久阻塞 `stop_preflight`），再删各 `.bak` 与目录。目标文件被外部删除时从备份写回，`created` 视为已清理，不能让恢复永久失败。字段级回滚不清理因此变空的父对象（例如直接模式新建的 `provider` 容器），这是既有语义，CLI 均可接受。
- **直接/代理双模复用同一套接管机制**：`engage_shared_agents(..., use_gateway)` 显式选择投影，`single_active` 可以在直连与网关代理之间来回切换而不丢状态：manifest 写 `direct`，原官方 `.bak` 始终复用首次接管的字节，最终 `restore_agent` 能完整还原官方配置。`deleted_fields` 只记录**本次投影**删除的键（`managed_fields` 仍累积历史 ∪ 本次 set/delete），否则从直连（删 `models.listSource`）切到代理（写回它）会立刻误报 `Drifted`。`multi_catalog` 尚无整本目录写入链路，命令层拒绝单 provider apply。`agent_status` 对 direct manifest 不比较网关 origin（`outdated_origin` 不适用），也不因网关停止报 `GatewayStopped`；`AgentTakeoverStatus.direct` / `gatewayRunning` 随状态下发，`blocks_gateway_stop()` 对 direct 恒为 false，`blocking_agent_takeovers` 只收集 `enabled && !direct`。restore / uninstall / 删除 provider 的恢复路径完全一致。
- **共享 scope 的互操作**：`providerScope` / `promptScope` 归一化为 `agent:<id>` 后，`agent:<foo>`、`foo` 两种拼写必须得到同一 scope；takeover / official-account scope 只接受文件系统安全的纯 id（会被用作目录名），非法值回退默认值而不是让整份清单加载失败。共享 provider scope 的 agent 看到同一批 provider 与同一 `is_applied` 行。
- **接管/恢复/删除必须维护 applied 状态**：删除或停用已应用 provider 前先 `restore_agent`，否则用户会留下指向已失效 provider 的配置。停止网关的 preflight 同时检查 `blocking_agent_takeovers`（只含网关代理态，直连态不阻止停止网关）。
- **保存与重接管是原子编排**：`plugins_cli_provider_save`（内部 `save_agent_provider_internal`）分三种情况：新增 / 未应用或未接管 / 已应用且接管中。已应用且接管中时按当前 `status.direct` 处理：**直连态**下 `default_model` / `base_url` / `api_key` / `api_format` / `models` 任一变化，或保存后 `agent_provider_needs_gateway` 变为 true，就走 `restore_agent → 写 DB → engage`；仍可直连时重走直连（不要求网关运行），变为需要网关时重新走代理（要求网关运行）。**代理态**下只有**有效默认模型**（`default_model`，空则取 `models.first().id`）变化才重走代理接管。网关未运行（仅代理目标）、新有效模型为空或 `status.can_restore_direct` 为假时必须在写盘/写库前直接报错（fail-closed，绝不破坏已有接管）。其余修改只更新 DB，**不调用 `restore_agent`、不要求网关运行**。旧的 `plugins_cli_provider_update` 委托同一函数并只返回 provider DTO；apply / restore / delete / setDisabled 成功后都清网关 provider cache。
- **供应商扩展字段透传**：agent provider record 新增 `created_at` / `updated_at` / `meta`，模型记录新增 `extra`（全部 `#[serde(default)]`，旧记录零迁移）。`meta` 由 `runtime/providers.rs::load_agent_candidate_providers` 复用 `provider_meta_from_record` 解析为 `ProviderGatewayMeta`，因此插件渠道同样支持 `customHeaders` / `modelRewrites` / `costMultiplier` 等网关元数据；`meta: None` 的更新保留旧值，显式值覆盖。
- **路径显示与真实路径分开**：`AgentFileSpec.display_path` 用于前端展示 `~/...`，`path` 是展开后的绝对路径；不要把 display path 传给文件 API。
- **连通性测试复用共享引擎**：`plugins_cli_test_connectivity` 不再手写 HTTP，而是按 `provider.api_format` 映射 `ConnectivityApiFormat`（`anthropic` / `openai_responses` / `gemini` / `openai_chat`）后调用 `coding/open_code/models_api.rs::run_connectivity_test_for_model`；`provider.meta.customHeaders` 的 `set` 行并入探测请求头。前端响应结构（`AgentProviderConnectivityResult`）保持不变。
- **`agent:<id>` 不得被小写化**：`agent_id_from_cli_key` 保留大小写，`normalize_cli_key` 只处理 16 个静态 CLI key；agent 分支必须在 normalize 之前识别。
- **插件中心的 agent 目标**：`plugins_list_cli_targets` 追加 agent（mode `agent_cli`）；内置 agent 还必须已安装（`plugin_entity` kind=`agent_cli` 的 `installed` 字段，缺失/无记录视为未安装）且启用，第三方 agent 包只看启用状态。安装状态与启用状态都存 `plugin_entity` kind=`agent_cli`：`plugins_agents_install` 安装=写入 `installed`/`enabled` 为 true；`plugins_agents_uninstall` 卸载=先恢复接管、清除 applied，再写 `installed`/`enabled` 为 false。市场 Agent 页只展示内置 agent。`plugins_add_provider_to_cli` / `plugins_sync_cli_provider_models` 用 `plugin_provider_id` 幂等 upsert agent scope 的 provider，base_url 指向 `/plugin/<provider_id>/v1`。
- **命令注册**：全部 `plugins_agents_*` / `plugins_cli_*` 命令仍然收口在 `plugins::invoke_handler`，不要加进 `lib.rs` 根 handler（Windows 1 MiB 栈）。
- **前端路由只有一个 KeepAlive 实例**：`/coding/agent/:agentId` 的页面按 `location.pathname` 解析 id，不要依赖 `useParams`；切换 agent 时同一实例重新加载。动态 Tab 来自 `plugins_list_cli_targets`，监听 `config-changed` / `plugins-updated` 刷新。

### 最小验证

- `cd tauri && cargo test --lib plugins:: --jobs 2`
- `cd tauri && cargo test --lib plugins::agent_official_accounts --jobs 2`（文件快照生命周期、字节等价切号、已应用删除保护、`inspectAccount` 去重）
- `cd tauri && cargo test --lib plugins::agent_sessions --jobs 2`（SQL 只读拦截、BLOB UTF-8 解码、目录逃逸拒绝、`listSessions`/`loadSessionMessages` 端到端）
- `cd tauri && cargo test --lib coding::session_manager --jobs 2`
- `cd tauri && cargo test --lib plugins::custom_channels --jobs 2`
- `cd tauri && cargo test --lib proxy_gateway:: --jobs 2`
- `pnpm exec tsc --noEmit && pnpm run test:official-accounts-shared && pnpm run i18n:check`

## 自定义渠道（`custom_channels.rs`）

`custom-<uuid>` / `builtin:custom-channel` 是用户自建的 OpenAI / Anthropic / Gemini 上游，不依赖任何 Bun 包或插件包。

- 记录存 `plugin_entity` 的 `CustomChannel` kind（`as_str = "custom_channel"`），零迁移；id 固定为 `custom-` + uuid simple 形式，只含 `[a-z0-9-]`。`is_custom_provider(provider_id, plugin_spec)` 的判据是：非空 `plugin_spec` 必须精确等于 `builtin:custom-channel`；否则仅当 id 以 `custom-` 开头。
- 4 种协议与网关映射：`openai-chat` → `@ai-sdk/openai-compatible` / `AiProtocol::OpenAiChat` / `Bearer`；`openai-responses` → `@ai-sdk/openai` / `OpenAiResponses` / `Bearer`；`anthropic` → `@ai-sdk/anthropic` / `AnthropicMessages` / `AnthropicApiKey`；`gemini` → `@ai-sdk/google` / `GeminiNative` / `GoogleApiKey`。
- 校验：name 去空白非空；protocol trim+lower 后必须是 4 种之一；base_url 去掉末尾斜杠后必须是带 host 的 http/https URL，且命中本机网关监听地址并走 `/plugin/` 的一律拒绝（`self_loop::extract_plugin_provider_id_from_gateway_url`，防止自环/跨渠道链路循环）；`apiKey` 经 `parse_api_keys` 按 ASCII/全角逗号与换行切分、trim、去空、按首见顺序去重，创建时解析结果不能为空，更新时 None 或空串保留旧 Key 列表；`keyStrategy` 走统一策略校验（默认 `round_robin`）；models 去空白、拒绝空 id、按 id 去重保序、`apiId == id` 归一为空串。
- **多 Key 与调度**：`CustomChannelRecord` 保留首个 Key 到 `apiKey`（旧记录零迁移），新写入同时落 `apiKeys` 全量列表与 `keyStrategy`；`effective_api_keys()` 对旧记录回退解析 `apiKey`。`disabledApiKeys`（`#[serde(default)]`，零迁移）保存用户在 Key Management 里停用的 Key：`active_api_keys()` = 有效 Key 去掉停用项（若过滤后为空则回退全部，防止脏记录把渠道锁死），网关端点、模型拉取与连通性测试一律只用 active key。`CustomChannelView` 为桌面端显式返回明文 `apiKeys`（存储顺序）与 `disabledApiKeys`（只含仍存在的 Key），同时保留 `hasApiKey` / `apiKeyPreview` / `keyCount` / `apiKeyPreviews` / `keyStrategy`；该明文视图**绝不写日志**，Control API 的脱敏逻辑不改。更新时 `apiKeys: Option<Vec<String>>` 走 trim/去空/保序去重并替换列表（`apiKey = first`）；`disabledApiKeys` 会裁剪到最终 Key 列表，且任何更新都不允许把所有 Key 都停用（`disabled.len() >= keys.len()` 直接报错）；替换 Key 后自动清理失效的停用项。`CustomChannelEndpoint` 携带 active `apiKeys` + `keyStrategy`，网关用 `custom_channels::select_custom_channel_key`（模块级 `CredentialSlotRouter`，按 provider_id 隔离）在发送前选 Key；多 Key 渠道遇到 HTTP 401/429 时冷却当前 Key（401 为 300s，429 取 `Retry-After`、缺失 60s，5s..=3600s clamp），在同一请求内最多切换 `len.min(4)` 次后返回最终响应；成功（< 400）调用 `record_custom_channel_key_success`，使 `round_robin_on_success` 前进、`sticky` 续期。该链路完全不需要 `PluginManagerState`/Bun。
- **高级覆盖（`headerOverrides` / `bodyOverrides` / `transformOptions`）**：三个字段都是 `#[serde(default)]` 零迁移，随 `CustomChannelView` 原样返回。写入时 `headerOverrides` 只接受 `set`/`delete`/`rename`/`copy` 并丢弃字段不全的行；`bodyOverrides` 的 9 种 op（`set`/`set_if_absent`/`delete`/`rename`/`copy`/`array_append`/`array_prepend`/`array_insert`/`array_remove`）遇到未知 op 或缺少 path/from/to/match 直接报错；`transformOptions` trim 映射值、丢弃空行并拒绝大小写不敏感的重复 `from`。执行语义全部是纯函数（`apply_custom_transform_options` / `apply_custom_body_overrides` / `effective_set_headers`），在 runtime 与模型探测间共用：`transformOptions` 负责把 Chat/Responses/Anthropic 的字符串 `system`/`instructions`/`input`/`stop`/`stop_sequences` 和 `messages[].content` 数组化、把 `developer` 角色改成 `system`、按映射改写 `reasoning_effort` / `reasoning.effort` / `output_config.effort` / `generationConfig.thinkingConfig.thinkingLevel`；`bodyOverrides` 用点分路径在**协议转换后的最终 upstream body** 上按序执行（缺失父对象可创建、无法执行的 op 静默跳过），随后才进入隐私占位、日志与请求头构造。`headerOverrides` 进入 `ProviderGatewayMeta.customHeaders`，由既有 `inject_custom_headers` 在请求头注入链最后执行；`bodyOverrides` / `transformOptions` 进入新增的 `ProviderGatewayMeta.bodyOverrides` / `transformOptions`（camelCase 双拼写兼容），只有自定义渠道会填。三条零 Bun 链路（模型路由 target、`/plugin/<id>` 直连、`meta.pluginProvider` 接管）只要最终走到 `send_upstream_request` 就自动生效。
- 6 个命令（`plugins_{list,create,update,delete}_custom_channel`、`plugins_fetch_custom_channel_models`、`plugins_test_custom_channel_model`）全部收口在 `plugins::invoke_handler` / `plugins/mod.rs`，禁止进 `lib.rs`；create/update/delete 成功 emit `config-changed`。`referencedRouteCount` 实时统计 `ModelRoute.targets[].providerId` 引用数。
- **三条网关链路均不触碰 `PluginManagerState::host()`**，`resolve_channel_endpoint` 命中自定义渠道时只读 DB，构造原生 `UpstreamProvider`（`plugin_provider: None`、真实 base_url/api_key、协议对应 `auth_strategy`、`is_full_url: false`）：
  1. 模型路由 target（`forward_model_router_targets`）：每个 target 先经 `resolve_channel_endpoint`，`DirectHttp` 直接交给 `send_model_router_target_request`；`upstream_model_id` 取 target 模型在渠道记录里的 `apiId`，否则 `target_model`。
  2. 直连 `/plugin/<custom_id>/...`：`v1/models` / `v1beta/models` 在 `plugin_manager.is_none()` 早退之前按渠道 models 生成列表；推理在 privacy/middleware 之后、manager 判空之前分流，非 Anthropic 协议的 `count_tokens` 返回 501。
  3. 网关接管 `meta.pluginProvider`（`send_upstream_request`）：在插件 runtime 判空之前先查自定义渠道，覆写 provider 字段、清空 plugin_endpoint/plugin_account 与 `middleware_state` 账号上下文，然后走原生 `send_request_once`；`reference.providerId` 用于解析渠道记录的 `apiId`。
- CLI 集成：`plugins_add_provider_to_cli` / `plugins_sync_cli_provider_models` 在 `is_model_router` 之后识别 `is_custom`，跳过 `list_plugin_provider_rows`（不拉起 Bun），改用 `custom_channels::provider_row_for_cli`（渠道必须存在且启用、至少一个模型），`account_key = None`；虚拟 `PluginProviderRow` 的 `spec = builtin:custom-channel`、`npm = protocol_npm(protocol)`，模型带 `outputsSaid = true` / `outputs = ["text"]`，因此 `resolve_cli_model_profiles` 会自动补齐预设能力。
- 回归测试：`plugins::custom_channels`（CRUD、校验、脱敏、引用统计、端点解析、provider row、模型拉取/连通性）、`plugins::cli_integration`（自定义渠道 takeover/file CLI 的 add/sync 与预设补齐）、`coding::proxy_gateway::runtime::upstream`（无 manager 的直连模型列表、模型路由 target 分流、接管原生 HTTP + 鉴权头）。

## 内置模型路由（`model_router.rs`）

`model-router` / `builtin:model-router` 是内置网关插件 provider，不对应任何 Bun 包。

- 路由记录存 `plugin_entity` 的 `ModelRoute` kind（`as_str = "model_route"`），零迁移；公开模型 id 去空白后唯一，target 的 `provider_id` 禁止指向 `model-router` 自身，权重归一到 `1..=1000`。
- 路由卡的 `reasoningEfforts`（`PluginModelRouteCard.reasoning_efforts`，`#[serde(default)]`，零迁移，旧记录为空列表）在 `normalize_model_card` 中 trim + 小写、只保留 `none/minimal/low/medium/high/xhigh/max` 并按首见顺序去重；非空同样视为「已配置」（`is_unconfigured_route_card`）。`resolve_cli_model_profiles` 用它替换 `profile.variants`：与预设键同名（忽略大小写）的变体对象原样复用，其余生成 `{reasoningEffort: level}`，从而流入 OpenCode `variants`、Codex `reasoningLevels`、Grok `reasoningEfforts`、Pi/DSH `thinkingLevelMap` / `reasoningEfforts`、OMP `thinking`；声明档位同时把该模型的 `reasoning` 视为开启。
- 7 个命令（`plugins_model_routes_*` / `plugins_model_router_*`）收口在 `plugins::invoke_handler`，禁止进 `lib.rs`。
- 路由策略字段（`loadBalancerStrategy` / `stickyMode` / `stickyTtlSecs`）只由 `store::set_model_router_settings` 写入；通用 `save_plugin_settings` 必须保留 DB 中的旧值，否则设置页整包保存会覆盖策略。
- `plugins_add_provider_to_cli` / `plugins_sync_cli_provider_models` 对 `model-router` 使用由已启用路由生成的虚拟 `PluginProviderRow`，不启动 Bun；没有已启用路由时报「请先在模型路由中至少启用一个模型」。
- `PluginManager::model_router()` 持有进程内 sticky / attempt / 平滑加权轮询状态；路由记录本身仍以 SQLite 为准。
- 网关直通/接管细节见 [`docs/gateway-protocol-conversion.md`](../../../../docs/gateway-protocol-conversion.md) §3.1，回归测试在 `coding/proxy_gateway/runtime/model_router_tests.rs`。
