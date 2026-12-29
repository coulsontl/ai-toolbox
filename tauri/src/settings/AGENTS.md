# Settings 后端模块说明

> 备份恢复（本地/WebDAV/仓库、加密、自动备份调度）见 `backup/AGENTS.md`，本文件不重复。数据库通用规则见根 `AGENTS.md` 的「SQLite JSONB Database Notes」。

## 一句话职责

- `settings/` 负责应用级设置（外观、启动、代理、备份开关、CLI 手动路径、UI 偏好）的读写：对外是 `AppSettings`，对内是 `settings` 表里 id=`app` 的单例 JSONB 记录；命名代理池单独存于 `settings` 表的 id=`proxy_pool` 记录（`proxy_pool.rs`）。

## Source of Truth

- Linux 渲染偏好是启动期、机器专属的例外，归根级 `linux_webview.rs`：存于默认 bootstrap 数据目录的 `linux_webview_rendering.json`，在 GTK/SQLite 初始化前读取，不放进 `AppSettings`、数据库备份或 CLI 同步。自定义数据目录不搬迁它；隔离测试的 `AI_TOOLBOX_DATA_DIR` 仍覆盖其根目录。

- 权威数据是 SQLite `settings/app` 记录里的 JSONB；`AppSettings` 只是它的 Rust 投影，`adapter` 是唯一转换层（`from_db_value` 容错读取、`to_db_value` 全量序列化）。前端、托盘、各 coding 模块读到的都是这份记录。
- 记录不存在时读取返回 `AppSettings::default()`，**不会**回写；首次写入由各写入口按需创建。
- `settings` 表里还有别的 id：`proxy_pool`（命名代理池，camelCase 存储 `ProxyProfile[]` 与 `test_url`）、`backup_repository` 与 legacy `repository_sync`（备份域，见 backup 文档）。不要假设这张表只有一条记录。
- 派生/进程内状态，不是事实源：
  - `cli_resolver` 的手动 CLI 覆盖注册表——每次 `load/save` 用持久化值**整体替换**，空设置即清空；
  - 托盘菜单、窗口代理客户端、keep-awake、自动备份调度器都是读设置的消费者，不反向持有设置。
- provider 列表的排序偏好与最近使用时间不是独立表，存在同一条 app 记录的嵌套键 `provider_sort_modes` / `provider_last_used` 里（`provider_list_state.rs`）。同一批嵌套键还有布局偏好 `provider_view_modes`（`list` / `card`），三个键各有自己的 `save_provider_*` command，`get_provider_list_state` 一次返回全部。（`provider_card_subtitle_roles` 曾与之并列，2026-10-12 随「卡片第二行改为列出全部角色模型」一并删除。）
- 网关首页自定义画布布局存在同一记录的嵌套键 `gateway_dashboard_layout`（`GatewayDashboardLayout`，camelCase：`{ version: 1, widgets: GatewayDashboardWidgetConfig[] }`，最多 32 个 widget，`id` 非空唯一、`kind`/`span` 等按白名单校验，`topN` 夹紧 3..=20、`height` 夹紧 120..=960）。它由 `get_gateway_dashboard_layout` / `save_gateway_dashboard_layout` / `reset_gateway_dashboard_layout` 专属命令局部 patch 写入；**通用 `save_settings` 在写库前会把 DB 中已有的 `gateway_dashboard_layout` 覆盖回 payload，旧设置页快照不会清空布局**。旧记录缺键或值损坏时 adapter 回退默认四块（overview / trend_bar / breakdown_table / activity_heatmap）。

## 核心设计决策（Why）

- 用 adapter 而不是直接 serde：旧库、旧备份、旧版本记录必然缺字段或类型漂移，读取端要按字段兜底默认值且永不 panic；写入端始终产出完整结构。DB 键名即 Rust 字段名（snake_case），前端也按同一套名字读，**不做 camelCase 重命名**。
- 默认值分两处且刻意不同：`AppSettings::default()` 表示「从未保存过」，`adapter::from_db_value` 的缺省表示「记录存在但缺这个键」。例如 `language` 缺省是**空串**（前端据此显示「系统默认」并跟随系统语言），`current_module` 在 adapter 里是 `"coding"`、在 `Default` 里是空串。把两者「统一」会让「系统默认」选项消失或让旧记录突然被钉死在某个语言上。
- 只有整体保存，没有字段级 update 命令（少数专用命令除外）：设置是小对象，整份覆盖语义简单；代价是并发写必须由调用方串行化，且**同一记录里的所有键都必须属于 `AppSettings`**。
- 几个高频/后台写入者走 `db_patch_fields` 只动自己的嵌套键（`session_detail_filters`、`provider_sort_modes`、`provider_last_used`、`provider_view_modes`、`last_auto_backup_time`），避免「后台写时间戳时用旧快照覆盖用户正在改的表单」；备份表单保存同事务内也只 patch 自己拥有的字段。它们之所以与「全量保存」不互相覆盖，是因为各自改的是不相交的键。**这几个供应商列表偏好键尤其重要**：它们由三个不同的写入点（排序 / 最近使用 / 布局）各自 patch，合用一个 `patch_or_create_settings_field` 但键名不同——新增一个偏好时照抄这个形状，不要退回 `save_settings` 全量写。
- `visible_tabs` / `sidebar_hidden_by_page` 的历史默认兼容主体在 adapter 读取端做「一次性识别 + 全量替换」：判断依据是「当前列表逐项等于某个历史默认快照」。自定义顺序**原样保留**，也**不**给自定义列表强插新增 tab（否则用户手动关掉的 tab 会在每次重载时回来）。例外是 `plugins` / `skills` / `mcp` 这类页面对**非空自定义列表**的补入：由一次性的 DB 迁移 v39 / v41 完成（只跑一次，用户之后关闭仍然有效），见 `db/AGENTS.md`。
- `collapsed_toolbar_tabs` 与 `visible_tabs` 同属 `AppSettings`：`visible_tabs` 决定模块是否显示，`collapsed_toolbar_tabs` 只记录顶栏右侧按钮被设为「默认收起」的模块 key（前端据此渲染一键展开）。adapter 读取时**缺键返回空数组**，不做 allowlist 过滤——未知模块 key 原样保留，前端可以先于后端支持新模块。
- `right_toolbar_order` 记录顶栏右侧按钮的自定义从左到右顺序（模块 key 列表）。**空数组表示沿用内置默认顺序**，用于保护从未排序过的老用户：新增模块时不会因持久化了一份旧顺序而发生顺序跳变。读取同样不做 allowlist 过滤。
- `nav_layout` 与 `left_nav_collapsed` 记录主导航布局与左侧栏收起状态：`nav_layout` 仅接受 `"top"`（默认，顶部 tab 栏）或 `"left"`（左侧导航栏），adapter 读写两端都做白名单归一化（缺键、空串、非法值回退 `"top"`）；`left_nav_collapsed` 默认 `false`（展开文字），`true` 时左侧栏仅显示图标。
- `ui_zoom` 是桌面端主窗口的界面缩放比例，存整数百分比（默认 `100`，有效范围 `80..=150`；`0` 读取时回落默认值，越界值读写两端都经 `normalize_ui_zoom` 钳制），避免浮点误差。`set_ui_zoom` 通过 `save_ui_zoom_to_sqlite_state` 只 patch `ui_zoom` 这一个键，随后调用 `apply_main_window_zoom` 将 `zoom / 100` 应用到主窗口 webview（headless 为 no-op，`RuntimeCapabilities.supports_window_zoom` 为 `false`）；通用 `save_settings` 保存成功后也会同步应用。冷启动在 `build_main_window` 中、轻量模式唤醒重建主窗口时都会在窗口显示前按库中 `ui_zoom` 调用 `set_zoom`。不启用缩放快捷键（不开启 `zoom_hotkeys_enabled`）。

## 关键流程

```mermaid
sequenceDiagram
  participant UI as 前端 setter
  participant Api as settingsApi
  participant Cmd as settings::commands
  participant Store as settings::store
  participant DB as settings/app 记录
  participant Side as 托盘 / cli_resolver / http_client

  UI->>Api: getSettings()
  Api->>Cmd: get_settings
  Cmd->>Store: load_settings_from_sqlite_state
  Store->>DB: db_get + adapter 兜底
  Store->>Side: sync_manual_cli_overrides（替换注册表）
  UI->>Api: saveSettings(整份对象)
  Api->>Cmd: save_settings
  Cmd->>Store: save_settings_to_sqlite_state
  Store->>DB: db_put（整记录覆盖）
  Store->>Side: sync_manual_cli_overrides
  Cmd->>Side: tray::refresh_tray_menus（coalesce，失败只 warn）
```

- 核心设置模块**不发**任何 Tauri 事件（备份域的 `auto-backup-completed` / `auto-backup-failed` 见 `backup/AGENTS.md`）：设置变化对托盘的可见性靠 `save_settings` 命令内的刷新调用，不是事件广播。其它消费者（代理客户端、runtime location）都在各自使用时重新读库，没有缓存失效协议。
- 恢复流程会整库覆盖 `settings/app`；「恢复开始前先读设置」的时序规则属于备份域，见 `backup/AGENTS.md`。

## 易错点与历史坑（Gotchas）

- **`save_settings` 是全量替换**：adapter 只序列化 `AppSettings` 的字段，任何「存在 app 记录里但不在 `AppSettings` 结构里」的键都会在下次前端保存时被静默删除。新增这类键必须同时加到 `types.rs` + `adapter.rs`，否则不要放进这条记录。`gateway_dashboard_layout` 是例外中的例外：它虽在 `AppSettings` 里（保证 adapter 读写），但由专属命令独占写入，`save_settings_to_sqlite_conn` 会在 `db_put` 前用 DB 已有值覆盖它；新增类似的「专属命令所有」嵌套键时照抄 `preserve_gateway_dashboard_layout`，不要只靠前端提交最新快照。
- **前端必须提交完整对象**：`AppSettings` 没有 `#[serde(default)]`，缺字段的 payload 会让 `save_settings` 直接反序列化失败（不是静默丢数据）。前端所有 setter 的约定是 `getSettings()` → spread 改一个字段 → `saveSettings()`。`claude_desktop_restart_mode`（默认 `prompt`，白名单 `prompt` / `auto` / `off`）由 Claude Desktop 页「更多选项」写入，adapter 缺键或非法值回落 `prompt`；旧记录里遗留的 `confirm_before_desktop_app_restart` 键在读取时被忽略，下次全量保存时自然清掉。
- **读-改-写有并发窗口**：`set_manual_cli_path`、`save_provider_sort_mode`、`record_provider_last_used` 都是「先 load 再 save/patch」，且分两次取 DB 锁；两次之间插入的其它写入会被回退。新增此类命令时尽量把读写放进同一个 `with_conn` 闭包，或明确接受这个窗口。前端 `save_settings` 之间的并发由调用方串行化（如 `keepAwakeSettings` 的队列、language 保存前的 preference 重查）。
- **控制面 `/v1/settings` 也是一个全量写入口**：`control_api/routes_settings.rs` 先在授权弹窗前用 `get_settings` 读取**原始**对象并合并局部 patch，只做校验（未知顶层字段、类型错误、空对象先返回 400）；`approve_write` 通过后**重新读取最新记录**，用同一 patch 再合并（`merge_patch_preserving_secrets`，`***`/null 保留密钥、空串清空），最后调用 `save_settings`。审批等待不持有旧快照；残余并发窗口只有审批后的读-合并-写（与 `set_manual_cli_path` 属同一类），不要假设中间没有别的写入。`merge_settings_patch` 只校验顶层字段名，嵌套对象的拼写错误按 serde 语义被忽略。它的 GET 响应是脱敏视图，绝不能拿去回写；新增设置字段时不需要改路由，但字段名一旦变化会同时影响 CLI 的 `--json-body` 契约。
- **`sync_manual_cli_overrides` 是副作用，不是纯读取**：任何一次 load/save 都会用持久化值整体替换 `cli_resolver` 的进程内注册表——加载默认（空）设置会清空它。测试里依赖注册表的用例必须持 `coding::test_env::lock()`（`sync_manual_cli_overrides` 在 `cfg(test)` 下持同一把锁），详见 `coding/AGENTS.md`。
- **语言空串不是 bug**：备份表单会以 `{}` 创建 app 记录并只 patch 自己拥有的字段，所以「记录存在但没有 language」是真实形态；读成具体语言会让前端把它当成显式选择。
- **新增 tab 要同时改三处**：adapter 的 `CURRENT_DEFAULT_VISIBLE_TABS` + 一份「加入前的默认快照」常量、`default_sidebar_hidden_by_page()` 的 key 集合、前端 `settingsApi` 的 `SIDEBAR_PAGE_KEYS` / `defaultSettings`。`sidebar_hidden_by_page` 的读取**不按 allowlist 过滤**（曾因此把新页面丢掉、开关重启后复位），默认集合只是为了新库有完整键。
- **`get_session_detail_filters` 的 `None` 有语义**：表示「从未保存」，前端回落全可见；若 key 存在但嵌套布尔只写了一部分，adapter 按逐项默认（全可见）补齐，不会整块丢弃。
- **`set_auto_launch` 与 `launch_on_startup` 是两条路**：命令直接操作系统自启动项（不写库），库里的 `launch_on_startup` 只在启动时被读一次并调用 `enable_auto_launch()`（关闭时**不**主动 disable）。前端 `setLaunchOnStartup` 会同时写库、调 `setAutoLaunch`，并顺手把 `start_minimized` 一并归零——后端不做这层联动。
- **托盘读的就是这份设置**：`tray::refresh_tray_menus` 内部调 `get_settings` 取 `visible_tabs` 与 `language`，且带 coalesce（并发刷新会合并）。设置保存后如果托盘没更新，先看这里而不是找事件。
- 代理设置（`proxy_mode`/`proxy_url`/`active_proxy_id`）与 `proxy_pool` 由 `http_client` 在**每次建 client 时**重新读，改完即生效；`cli_manual_paths` 靠注册表同步即时生效；而 `minimize_to_tray_on_close`/`lightweight_on_close` 是关窗事件里现读库，`keep_computer_awake`/`start_minimized`/`start_lightweight` 只在启动时读一次。
- **多代理池与代理链路**：`AppSettings.active_proxy_id: Option<String>`（`#[serde(default)]`，adapter 缺键读成 `None`）在 `proxy_mode == "custom"` 时优先指向代理池里启用中的 profile（`to_url()` 生成含认证与 IPv6 括号的 URL），找不到或为空才回落旧 `proxy_url`。`proxy_pool` 记录首次读取时若不存在且旧设置为 custom + 非空 `proxy_url`，在同一次 `with_conn` 内自动迁移为 `"Default Proxy"` profile 并回填 `active_proxy_id`（只发生一次）。`ProxySelection`（camelCase：`inherit` / `system` / `direct` / `profile`）挂在自定义渠道与插件渠道/账号上，`http_client::resolve_proxy_selection` 按「子级选择 → 全局设置」解析，`profile` 指向停用或不存在的 profile 时返回错误而不是静默直连。Bun 宿主（只接受 HTTP/HTTPS 代理）使用 `http_client::resolve_bun_proxy_url` 时，会把 SOCKS5 代理经 `proxy_bridge.rs` 的进程内延迟启动回环 HTTP→SOCKS5 桥（`127.0.0.1:0`，RFC 1928/1929，Tunnel CONNECT + 明文 HTTP 绝对 URI 改写）转换；系统代理读取在 Windows 上优先注册表 `HKCU\...\Internet Settings`（`ProxyEnable`/`ProxyServer`，支持 `https=...;http=...`），其余平台只读环境变量。8 个代理池命令（`list_proxy_profiles` / `save_proxy_profile` / `delete_proxy_profile` / `toggle_proxy_profile` / `test_proxy_profile` / `test_proxy_draft` / `save_proxy_test_url` / `get_proxy_profile_references`）同时注册在桌面 handler 与 `rpc.rs`；`get_proxy_profile_references` 汇总全局设置、自定义渠道名、插件渠道 provider id 与插件账号 `provider / account`。

## 跨模块依赖

- 依赖 `db::helpers` + `SqliteDbState`；依赖 `tray`（保存后刷新）、`auto_launch`、`keep_awake`、`coding::cli_resolver`（注册表）、`http_client`（代理）、`proxy_bridge`（SOCKS5 桥）；`proxy_pool::get_proxy_profile_references` 会读取 `plugins::custom_channels` 与 `plugins::store` 统计引用。
- 被几乎所有后端模块依赖：`runtime_location`（`opencode_use_legacy_oh_my_config` 决定 OMO 写入目标）、`session_manager`、`proxy_gateway`、`update`、各 coding 模块的启动初始化等，都通过 `settings::store` 读。
- `control_api/routes_settings.rs` 通过 `settings::commands::{get_settings,save_settings}` 复用本模块（`/v1/settings`），不要在控制面新增第二套读写。
- 对外契约：`AppSettings` 的字段名/类型就是 DB 键与前端接口（`web/services/settingsApi.ts` 手工镜像同一套类型）；`settings::store` 的 load/save 是唯一入口，不要绕过它直接写 `settings/app`（否则注册表不同步）。
- 备份域依赖本模块：`backup/` 的生成、自动备份、恢复前决策都调用 `load_settings_from_sqlite_state`。

## 典型变更场景（按需）

- **新增设置字段**：`types.rs`（字段 + `Default`）→ `adapter.rs`（读取 + 默认值，注意「记录缺键」与「从未保存」两种语义）→ 前端 `settingsApi.ts` 类型/`defaultSettings`、`settingsStore.ts` 初始化与 setter → 如影响托盘/i18n 再补对应联动。DB 不需要迁移。
- **新增 tab / 页面**：见上文三处；同时检查托盘可见性与备份的 always/optional 分类是否需要同步（`backup/AGENTS.md` 的接入清单）。
- **改保存语义**：至少检查托盘刷新、`cli_resolver` 注册表同步、备份生成与恢复前读设置的时序，以及前端是否有 setter 依赖「整份覆盖」的假设。

## 最小验证

- `cd tauri && cargo test --lib settings --jobs 2`：覆盖 adapter 默认值与历史默认迁移、`store` 的 SQLite 往返、嵌套 patch 不覆盖其它字段、记录缺失时按需创建、`provider_list_state` 的合并与刷新语义、`gateway_dashboard_layout` 的校验/归一化、默认布局与通用 `save_settings` 保留语义。
- 手工路径：改主题/语言/可见 tab → 重启后保持；清空语言回到「系统默认」并跟随系统；托盘菜单跟随 `visible_tabs`；改代理后新建请求走新代理。
- 涉及备份域的改动跑 `cargo test --lib settings::backup --jobs 2`（见 `backup/AGENTS.md`）。
- 本轮只改文档或静态逻辑时，明确说明未做真实「改设置 → 重启 → 托盘」端到端验证。

## 何时更新本文件

- 新增/改变设置字段语义、保存语义、或发现新的并发/副作用坑时，同一任务内写回。
- 若经验对所有模块都成立（如「读-改-写要在同一连接闭包内」），同步补根 `AGENTS.md`。
