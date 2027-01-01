# Settings 前端模块说明

## 一句话职责

- `web/features/settings/` 负责应用设置页、WSL Sync、SSH Sync 以及备份恢复相关前端交互。

## Source of Truth

- 设置页的持久化数据主来源是后端 Tauri 命令和 SQLite JSONB，不允许前端自己持久化到 localStorage。
- 命名代理池与选择事实源：`web/services/proxyPoolApi.ts` 封装 `list_proxy_profiles` / `save_proxy_profile` / `delete_proxy_profile` / `toggle_proxy_profile` / `test_proxy_profile` / `test_proxy_draft` / `save_proxy_test_url` / `get_proxy_profile_references`；全局代理模式保存于 `AppSettings.proxy_mode`（`system` / `direct` / `custom`）与 `active_proxy_id`（`custom` 时指向代理 profile，改名或删除后允许后端返回空并由 UI 警告）。`proxy_url` 字段继续保留给旧契约，但不再作为代理池 UI 的输入源。`settingsStore.setGlobalProxy(mode, activeProxyId)` 一次全量保存两个字段，失败回滚；`useProxyProfiles` 为渠道/账户/登录选择器提供共享读取与错误标记。纯函数（URL 解析、地址格式化、登录覆盖编码、徽章文案）在 `utils/proxyPoolHelpers.ts`，由 `web/test/features/settings/utils/proxyPoolHelpers.test.ts` 回归。
- 「Agent 集成（本地控制）」的设置事实源是独立 `settings` 行 `control_api`（`control_api_get_settings` / `control_api_save_settings`），不是 `AppSettings`。不要把它并进全量 `save_settings`；前端只持有 camelCase 状态与 snake_case 设置字段，永远不接触 Bearer Token。
- WSL/SSH 设置页中的 `moduleStatuses` 来自后端统一计算，不是前端基于路径字符串自己推导。
- WSL 与 SSH 虽然都会消费 `moduleStatuses`，但 skip 规则不同：WSL 会基于 `isWslDirect` 构造 `skipModules`，SSH 只会按可见模块构造 `skipModules`，不会因为 `isWslDirect` 禁用模块。
- 同步结果、进度和警告都来自事件：`wsl-config-changed`、`wsl-sync-completed`、`wsl-sync-progress`、`ssh-config-changed`、`ssh-sync-completed`、`ssh-sync-progress`。
- Skills 同步警告只保留同步结束后持久化的 `status.lastSyncWarnings`，在 WSL/SSH 弹窗内以灰色小字常驻展示；后端仍会发 `wsl-sync-warning` / `ssh-sync-warning` 事件，但设置页不再用黄色实时 `Alert` 展示。同一工具下多个“技能路径未托管”的警告会在后端合并成一句（`skillsForeignPathKeptMany`），前端翻译模式必须支持该格式。警告文案经 `syncMessageTranslator` 的正则模式翻译，新增后端警告格式时必须同步补翻译模式和 i18n key。
- WSL 的持久化警告不只来自 Skills：后端已把文件/MCP/Onboarding 的非致命问题也并入同一次 `lastSyncWarnings` 快照，因此 WSL 侧该字段的标题是「上次同步警告」（`settings.wsl.lastSyncWarnings`），SSH 侧仍只承载 Skills 警告。不要把 WSL 文案改回「上次 Skills 同步警告」。
- Claude Onboarding 同步失败属于 warning 而非 error（issue #449）：后端把它 push 进 `warnings`，前端经 `Onboarding sync: …` 前缀进入 `onboardingSyncFailed`，再由 `onboardingSyncParseFailed` / `onboardingSyncNotObject` 拆出 distro、目标路径和“原文件未修改”。文案必须保留“其余同步结果不受影响”的语义，不能写成整轮同步失败。
- 同一段 claude.json 诊断有两条到达路径：onboarding 同步用 `Onboarding sync: ` 包装，MCP 同步用 `Claude Code: ` 包装后又套进旧的 `WSL ~/.claude.json 同步已跳过：…` 句子。`translateClaudeJsonWarning` 必须同时接受这两种前缀（并且整体解析先于通用的 `"; "` 拆串），否则中文界面会嵌进一整段英文。`Claude plugins metadata rewrite` 属于 best-effort，走 warning 通道而不是 error，否则同一次同步会同时显示成功图标和红色错误横幅。
- 网关设置「转发与容错」分区新增「Claude Code 自动模式」子组（实际分区为 `resilience`，`GatewaySettingsPanel.tsx`）：独立开关「强制本地分类器」、服务端 Guard Model 开关、可搜索分组下拉 + 手填审核模型、超时输入。四类模型候选源（模型路由 / 插件渠道 / 自定义渠道 / Claude Code 渠道）首次进入该分区时用 `Promise.allSettled` 并行加载，单个源失败静默降级为空组，不阻塞手填与保存；模型候选构建、模型校验（≤256 字符且无控制字符）与超时解析（5–120 秒）的纯函数与常量统一收口在 `web/features/coding/gateway/utils/claudeAutoModeOptions.ts`（`buildClaudeSafeguardsModelGroups` / `validateClaudeSafeguardsModel` / `parseClaudeSafeguardsTimeout`），不要在组件内重复实现。开启服务端 Guard Model 但审核模型为空时必须展示自绘 `InlineNotice` 警告（禁止 antd `<Alert>`），后端此时会 fail-closed 返回 `unsupported`。回归测试在 `web/test/features/coding/gateway/utils/claudeAutoModeOptions.test.ts`（覆盖四类源降级、过滤/去重/稳定排序、模型校验与超时解析）。

## 核心设计决策（Why）

- WSL 和 SSH 前端看起来相似，但产品语义不同：WSL 有自动同步和 WSL Direct 跳过逻辑；SSH 当前以手动同步为主。
- 默认 mappings 的初始化放在 hook 里做一次性补全，避免后端返回空映射后页面无法操作。
- WSL/SSH 模块 tab 的可见性依赖 `visibleTabs`，这样同步 UI 和主功能页的启用范围保持一致。
- 应用设置页（`/settings`）与网关设置 Tab 共用 `web/components/layout/SettingsSplitLayout` 的左右分类外壳：应用页用 `variant="page"` 并依赖路由 `contentPadding: 'none'` 自己滚动右侧；网关设置用 `variant="embedded"`，左侧导航按 `--gateway-header-height` 粘性定位并撑到视口底部，避免与 `GatewayPage` 顶栏形成双滚动条，也避免短页面留下孤立的侧栏色块；应用页与网关设置两种 variant 的侧栏都是悬浮圆角卡片且撑到视口底部，应用页侧栏留出 20px 顶部 / 24px 左侧 / 24px 底部外边距，顶部与右侧内容卡片对齐。导航可收起为图标栏（窄屏自动恢复横向胶囊条），收起按钮固定在该栏顶部 header（与插件中心 `PluginSidebar` 一致，不再放底部），header 还显示调用方传入的纯文字 `title`（不放品牌图标，与插件中心一致）；网关侧栏标题用 `gateway.page.tabs.settings`（「设置」），避免与 `GatewayPage` 顶栏的「网关」重复；选中态同样复用插件中心的柔和 accent 底 + 主色蓝字（暗色模式用半透明 accent 底），不要再改回实心主色底 + 白字。新增分类只扩展两侧的 `items` 与右侧内容，不要各写一份侧栏样式。侧栏外壳、标题栏与菜单项原语已收口至共享 `web/components/layout/SidebarRail`（`SidebarRail` + `SidebarRailItem`），由 `SettingsSplitLayout`、`SectionSidebarLayout` 与插件中心 `PluginSidebar` 共用；修改视觉基线只改这一处，不要在消费方复制导航项样式或再覆盖 antd `<Menu>`。
- `/settings` 的分类状态写入 `?section=`（`general | security | modules | agent | network | data | about`），菜单顺序为通用设置 → 安全设置 → 模块显示 → Agent 集成 → 网络代理 → 数据与备份 → 关于与更新；其中「安全设置」（`security`）仅 server 模式（`capabilities.runtimeMode === 'server'`）显示，桌面端访问 `?section=security` 会回落到 `general`，分区可见性与解析逻辑由 `web/features/settings/utils/settingsSections.ts` 的 `getVisibleSettingsSections` / `resolveSettingsSection` 提供（回归见 `web/test/features/settings/utils/settingsSections.test.ts`）。同时保留旧的 `?section=gateway` → `/gateway/settings` 重定向。网络代理是独立分类 `network`（不再重定向到 `data`，也不再嵌在「数据与备份」卡片底部），由 `components/NetworkProxySettings.tsx` 渲染「全局应用代理」+「代理列表」：全局模式 `system` / `direct` / `profile` 映射为 `setGlobalProxy('system'|'direct'|'custom', id)`，列表支持搜索、协议筛选、单个/全部测试、启停、编辑与删除引用检查（删除前 `getProxyProfileReferences`，有引用时在确认弹窗中列出全局/渠道/账户）；新增/编辑弹窗 `ProxyProfileEditorModal` 用原生 Modal + `InlineNotice`（禁止 antd `<Alert>`），顶部粘贴 URL 自动解析填充，支持保存前 `testProxyDraft` 测试延迟。`BackupSettingsModal`、`RemoteBackupRestoreModal`、`PluginRestoreConflictModal`、`UpdateProgressModal` 必须挂在 `SettingsSplitLayout` 外侧，切换分类不得卸载或打断备份/恢复/更新。恢复冲突弹窗内的提示条使用 `InlineNotice`，禁止 antd `<Alert>`。网关设置切换分类前必须先 `flushSave`，把 200ms debounce 内未落盘的改动立即提交。

## 关键流程

```mermaid
sequenceDiagram
  participant Modal as WSL/SSH Modal
  participant Hook as useWSLSync/useSSHSync
  participant Cmd as Tauri Commands
  participant Events as Tauri Events

  Modal->>Hook: save config / sync now
  Hook->>Cmd: wslSaveConfig / sshSaveConfig / wslSync / sshSync
  Cmd-->>Events: emit config/sync events
  Events-->>Hook: reload config/status/progress
  Hook-->>Modal: re-render latest state
```

## 易错点与历史坑（Gotchas）

- 网络代理的协议支持 `http` / `https` / `socks5`（粘贴解析时 `socks5h://` 归一为 `socks5`），IPv6 地址显示时需加方括号；`formatProxySelectionBadge` 需兼容已删除、已停用的 profile 与 `profile` 模式缺失 `proxyId`，不得在界面显示原始 `undefined` 或崩溃。全局模式选择 profile 时若没有任何启用代理，前端只提示并保持原模式，不提交 `custom` 空选择。`get_proxy_profile_references` 返回扁平字符串列表（全局引用为 `Global settings`，渠道为渠道名/provider id，账户为 `provider / account`），删除确认弹窗据此区分全局、渠道与账户引用；`test_proxy_profile` 返回带 `lastTest` 的更新后 profile，`delete_proxy_profile` 返回剩余池快照，前端直接以其更新列表。代理列表表格已接入共享 `web/components/common/TableColumnResize/`（`useResizableColumns` / `ResizableTableHeaderCell` / `computeResizableTableScrollX`，`localStorage` key `ai-toolbox:settings-network-proxies:column-widths`，仅存纯 UI 列宽偏好，不影响后端代理配置事实源）。「数据与备份」分区的数据备份摘要表格（`GeneralSettingsPage.tsx`，`bordered` 表格）同样接入共享 `TableColumnResize`（`localStorage` key `ai-toolbox:settings-backup-summary:column-widths`，仅存纯 UI 列宽偏好，不影响后端备份配置事实源）；`bordered` 表格用 `ColumnResizeHandle` 的 `data-resizing` 标记在静止态隐藏多余分隔竖线、hover 或拖拽时高亮主色条，避免与表格单元格边框形成双竖线。
- SSH/WSL 设置页和恢复确认弹窗中的 host-local 提示是行为契约的一部分：`settings.ssh.hostLocalFieldsHint`、`settings.wsl.hostLocalFieldsHint`、`settings.backupSettings.hostLocalFieldsRestoreHint` 必须与后端 `host_local_config.rs` 的字段清单一致。改字段范围时同步更新这三条文案和英文翻译，避免用户以为 hooks（含 Codex）/statusLine/Codex notify/projects 会随同步或跨平台恢复复制。SSH/WSL 提示必须注明只对单文件映射生效：目录/pattern 映射不参与 host-local 合并。
- Linux 渲染偏好走独立的启动配置命令，不进入全量 `AppSettings`。界面必须区分已保存模式和当前进程模式：保存后保留“下次启动生效”和重启入口，失败不切换已保存选项；环境变量覆盖时禁用选择并说明原因，性能模式启动失败后的兼容回退也要显示。组件只在 Linux 挂载，不增加其它平台的启动读取。

- 备份设置三渠道（local/webdav/repository）保存走统一入口 `saveBackupSettingsUnified` → 后端 `save_backup_settings`（只 patch 备份字段 + 同事务更新 `settings:backup_repository`）。不要改回两次全量 `save_settings` 或把仓库 Token 放进 AppSettings payload；保存失败要展示后端错误、保留草稿并禁用重复提交。
- `BackupSettingsModal` 保存时 `validateFields()` 只返回当前挂载的表单项：webdav/repository 的 Form.Item 按渠道条件渲染，缺渠道的值必须从 `form.getFieldsValue(true)`（打开时 setFieldsValue 过的保留值）取，再兜底到打开时加载的 store 值（`loadedRepositoryConfig`）；直接用 `validateFields()` 返回值会得到 undefined 导致崩溃或静默清空已存连接。保存后的 store 同步走 `settingsStoreUtils.ts::backupSettingsStatePatch`——**新增保存字段时必须同时补这个 patch**（曾漏掉 autoBackup 三参数导致弹窗重开读旧值、再保存覆盖新值）。「备份插件内容」开关 `backupPluginsEnabled` 按同一规则接入；关闭后仅打包数据库记录与密钥，插件内容不进出备份包，但插件密钥始终随包以保证 SQLite 密文可解密。
- 仓库草稿仅在选择仓库渠道保存时提交为修改；本地/WebDAV 保存使用已加载连接，后端也必须保留自己的当前仓库记录，忽略隐藏的半填或过期草稿。仓库加载完成前禁用保存与编辑，加载失败不允许用默认空草稿清空旧连接；关闭弹窗后忽略未完成加载的返回。已配置仓库的空 directory 表示根目录，不能用 truthy 默认值替换。
- 切换 GitHub/Gitee 时立即清空输入中的 Token，已保存状态也只对原平台有效；后端仍须拒绝跨平台复用已存 Token。清空前端输入并不能替代后端校验。
- 备份加密密码只在设置弹窗内出现：提交非空才写入本机系统凭据库，保存成功或关闭后立即从 state 清空；前端只能看到 `has_password` + `password_known` 状态。`password_known=false` 表示本机凭据库读不到（显示"未知"态，不能显示"未设置"）。恢复时后端先读凭据库（凭据库读失败也按 `passwordRequired` 返回，用户仍可手动输密码），前端据此在同一选择上弹密码框重试，取消必须保证零恢复写入。
- 远端备份列表（WebDAV/仓库）共用 `RemoteBackupRestoreModal`，只消费统一 `BackupFileInfo`（filename/size/encrypted + 仓库条目的 sha）；文件名解析统一走 `utils/backupFilename.ts`（镜像后端契约，支持两类历史命名、新唯一标识与 `.zip`/`.zip.enc`，含多字节 legacy 前缀）。不要在组件里写只匹配 `.zip` 的正则或各自的解析规则；仓库删除/恢复必须带列表返回的 sha。
- 本地恢复文件选择器同时接受 `.zip` 与 `.zip.enc`（扩展名过滤器 `['zip', 'enc']`），真实格式由后端按文件头判断，与当前是否启用加密无关。
- `ScrollFadeHint` 用 callback ref 取得实际 `.ant-modal-body`，`afterOpenChange` 在复用未销毁的 Modal 时重新绑定。提示使用零高度 sticky 锚点加向上绘制的伪元素，必须放在表单 flex 分组之外，避免 gap 或提示自身新增滚动高度；使用主题阴影变量、`pointer-events: none` 和 `aria-hidden`，到底或无溢出时隐藏。验收首次打开、异步加载、重新打开、缩放、亮暗/system、中英文长标签及 footer 可见性。
- 数据目录设置区必须分别呈现本进程 `effective/is_custom` 与下次启动 `next_start/restart_required`；不能用保存的 override 标记当前目录，也不能把“稍后重启”说成撤销保存。待生效状态常驻提供重启和撤销入口。目录选择、保存和重置须互斥；后端保存成功响应直接返回最新状态，失败保留当前路径并呈现具体错误。
- 自定义数据目录只切换应用自己的数据根目录，不自动迁移数据，不覆盖外部 CLI/独立 Skills 路径。迁移引导要先恢复 Gateway 直连，并明确备份范围；重启失败要保留待生效状态且可重试。

- WSL 设置页里 `isWslDirect` 模块需要禁用相关映射编辑和手动同步入口；SSH 设置页不要照抄这套禁用逻辑。
- dsh/Hermes 也消费同一 `moduleStatuses`，不能因工具自行解析配置目录而漏掉 Direct 状态。保存/清除目录会发出 `wsl-config-changed` 刷新设置页；后端在同步开始时仍会重读 Direct 集合，首次启用不能依赖 UI 快照。
- SSH 设置页可以显示 WSL UNC 本地路径，但这只是展示优化，不代表 SSH 模块也具备 WSL 那套自动同步语义。
- SSH「测试连接」结果现在带 `isRoot`（仅 POSIX 远端探测；null/undefined 表示未知），Claude Code Tab 内的 root 权限修正开关存 `SSHSyncConfig.claudeRootPermissionFix`（SQLite），不要用 localStorage；保存走 `ssh_set_claude_root_permission_fix` 单字段 patch，不要用全量 `sshSaveConfig`（会重写映射并可能触发重连）。该开关默认关闭；它只影响同步后远端 Claude settings 副本的 `permissions.defaultMode`/危险字段，不影响本机文件。
- SSH 连接测试结果带 `shellKind`；非 `posix` 时弹窗必须显示明确的不支持警告。前端提示只是辅助，后端 `do_full_sync` 写入前的 Shell 预检才是最终防线。
- 启用 SSH 开关只建立连接，不再自动触发全量同步；用户必须手动点击「立即同步」。不要在 `ssh_save_config` 里加回启用即同步逻辑（切换 active connection 仍会同步一次）。
- SSH/WSL 弹窗里持久化的 `lastSyncWarnings` 使用灰色小字 + 左侧细竖线（与 `autoSyncHint` 一致），不要改回大块黄色 `Alert`；同步过程中的黄色实时 `syncWarning` Alert 已移除，不要重新加回。
- `skipModules` 在两个页面里的来源不同。WSL 的 `skipModules` 包含 WSL Direct 模块，SSH 的 `skipModules` 只反映当前不可见模块；不要把一边的 hook 逻辑复制到另一边。
- `visibleTabs` 现在可能包含 `gateway`、`image` 和 `miniBrowser`。它们只控制顶栏 `网关` / `Image` / `浏览器` 入口是否显示，不是可同步 runtime 模块；WSL/SSH 的 `skipModules`、模块状态和 mappings 仍只围绕 coding runtime（OpenCode / Claude Code / Codex / Grok CLI / OpenClaw / Gemini CLI）+ WSL/SSH 自身语义，不要把 `gateway`、`image` 或 `miniBrowser` 塞进去。
- 原生 Antigravity**前端 Tab** 已移除，`CODING_TABS`、`SIDEBAR_PAGE_KEYS`、`visible_tabs` 默认值以及 WSL/SSH 的 `TAB_TO_MODULE` / `ALL_CODING_MODULES` / `ALL_MODULE_KEYS` / mapping 下拉都不再包含 `antigravity`；不要因为恢复旧代码把它加回任一清单。旧数据库里遗留的 `antigravity` 键由 `normalizeSidebarHiddenByPage` 按已知 key 集合过滤，不需要迁移，也不能让旧值导致崩溃。
- “模块显示”左侧的编码工具 chips 还包含当前活跃的 `agent_cli` 插件 Tab（`usePluginAgentTabs()`，与顶栏 `MainLayout` 同源）。插件 chip 始终为激活态、只能拖拽排序、点击文字区跳转 `/plugins`；若右侧「插件」入口被隐藏，则只用 `message.info(settings.tabVisibility.pluginsEntryHiddenHint)` 提示，不越权改写 `visibleTabs`。顺序统一由 `web/utils/codingTabOrder.ts` 的纯函数维护：`buildCodingTabOrder` 生成完整 chip 列表，`rebuildVisibleTabsAfterCodingReorder` / `rebuildVisibleTabsAfterCodingToggle` 重建 `visibleTabs`。`visibleTabs` 里的 `agent:*` / `tab:*` / `page:*` 条目只是排序槽位：插件临时停用时保留，重新启用后回到原槽位；未排序的活跃插件追加到末尾，不会因开关内置 Tab 被强行写入。
- “模块显示 → 左侧”还包含 `PLUGIN_SHORTCUT_TABS`（`pluginAccounts` / `pluginRoutes` / `pluginPersonas` / `pluginTasks`，默认关闭，可像内置 CLI Tab 一样开关与拖拽；`PLUGIN_SHORTCUT_SUB_TABS` 的 path 为 `/plugins/tab/accounts` / `/plugins/tab/routes` / `/plugins/tab/personas` / `/plugins/tab/tasks`）与 `GATEWAY_SHORTCUT_TABS`（`gatewayStatistics` / `gatewayRequests`，默认关闭，可像内置 CLI Tab 一样开关与拖拽；`GATEWAY_SHORTCUT_SUB_TABS` 的 path 为 `/gateway/tab/statistics` / `/gateway/tab/requests`；三处重建统一传 `LEFT_TOGGLEABLE_TABS = [...CODING_TABS, ...PLUGIN_SHORTCUT_TABS, ...GATEWAY_SHORTCUT_TABS]`；这些 key 不进入右侧工具栏默认顺序、后端默认 `visible_tabs` 或 WSL/SSH 同步模块集合）以及 `usePluginPages()` 提供且已开启顶部显示的插件页面（`isPluginPageTabKey(key)` 渲染为激活插件芯片，点击文字区跳转到插件中心管理路径 `getPluginsCustomPagePath` 即 `/plugins/page/:pluginId/:pageId`（`pluginPagePathByKey` 按 `getPluginPageTabKey(page)` 映射），方便在页头操作「顶部显示」开关；右侧「插件」入口隐藏时沿用 `pluginsEntryHiddenHint` 提示、不跳转；排序模式可与其他 Tab 自由拖拽，tooltip 用 `settings.tabVisibility.pluginPageTabHint`）。这些顶部左侧 Tab 走 `/plugins/tab/*`、`/gateway/tab/*` 独立路由，与插件中心/网关管理路径 `/plugins/accounts`、`/plugins/routes`、`/plugins/personas`、`/plugins/page/...`、`/gateway/statistics`、`/gateway/requests`、`/gateway/settings` 分离（管理路径由右上角「插件」/「网关」按钮承载高亮，不在左侧 Tab 高亮）。插件页面芯片关闭由对应页面顶部的「顶部显示」开关完成，不在设置页直接移除。
- “模块显示”右侧那一行（`GeneralSettingsPage.tsx::defaultRightTabs`）的默认 chips 顺序和顶栏工具条统一由 `web/utils/toolbarCollapse.ts::getRightToolbarOrder(isWindows)` 提供：`ssh, (wsl), skills, mcp, miniBrowser, gateway, plugins, image`。右侧行现在和左侧一样受 `reorderMode` 控制、可拖拽排序：使用独立的 `<DndContext>` + `<SortableContext items={orderedRightTabs}>`，拖拽结果以 `right_toolbar_order`（默认 `[]` = 默认顺序）持久化；顶栏用 `resolveRightToolbarOrder(isWindows, rightToolbarOrder)` 解析渲染顺序，所以常驻区和收起区都跟随拖拽结果，未排序的老库顺序不会跳变。保存时必须走 `mergeRightToolbarOrder(newOrder, rightToolbarOrder, isWindows)`，保留另一平台保存过的 `wsl` 等已知跨平台 key。`handleOtherTabToggle` 只负责可见性 append/remove（以及隐藏时清理收起标记），不参与排序。`skills` / `mcp` 也纳入 `visible_tabs`（前端默认值包含它们），同时控制顶栏入口和 `/skills`、`/mcp` 路由的驱逐；`设置` 是唯一永久常驻的右侧入口。`miniBrowser` 是**可选开通**项：它只控制 `MainLayout` 里的内置浏览器入口，没有自己的路由，也**不能**加进后端默认 `visible_tabs`（`tauri/src/settings/types.rs`）或 `adapter.rs` 的历史默认基线——历史默认只用于“整份匹配就全量替换”，一旦写进基线，用户显式关掉的浏览器入口会在下次读取时被加回来。默认不显示由「两边默认值都不含该 key」保证，边界回归见 `web/test/components/layout/MainLayout/index.test.ts`。
- “模块显示 / 右侧”下方的「收起」行（方案 A）只列出当前已开启显示的右侧模块，点击切换 `collapsed_toolbar_tabs`，由顶栏把所有命中项收进常驻组左侧的隐藏组；顶栏启动默认收起（展开状态不持久化），无收起项时不渲染折叠按钮。隐藏一个已收起的右侧模块时必须用 `setToolbarTabVisibility(nextVisible, removeCollapsedTab(...))` **一次**保存可见性和收起标记，避免两次并发全量 `saveSettings` 互相覆盖；单独切换收起状态才用 `setCollapsedToolbarTabs`。
- 主导航布局由 `AppSettings.nav_layout`（`'top'` 默认顶部标签栏 / `'left'` 左侧导航栏）与 `AppSettings.left_nav_collapsed`（`false` 展开文字 / `true` 仅显示图标）持久化；前端镜像为 `settingsStore.navLayout` / `leftNavCollapsed`，写入走 `setNavLayout` / `setLeftNavCollapsed`（乐观更新，失败回滚）。`nav_layout === 'left'` 且当前路由有 app header 时，`MainLayout` 不渲染顶部 56px 导航栏，改为渲染 `LeftNavSidebar`（展开 192px / 收起 56px）并把 `--content-top-offset` 降为 `DRAG_BAR_HEIGHT`（macOS 侧栏顶部预留拖拽区）。左栏复用同一份主标签图标、`visibleTabs`、拖拽顺序与 `collapsed_toolbar_tabs`「收起」分区：收起项在底部组成可折叠组（折叠容器位于双向上箭头切换按钮上方，默认折叠且不持久化，隐藏容器带 `aria-hidden` + `inert`；切换按钮展开态复用 `.navItem` 行显示「展开/收起」文案，收起态为圆形图标按钮并用带数量的 Tooltip 说明）；设置入口常驻最底部，主导航在 `isNonTabPage` 时不高亮。左侧栏顶部折叠/展开按钮直接读写同一字段（设置页不再提供该选项）；`navLayout === 'top'` 时保持原顶栏行为，`secondary` 无顶栏路由不渲染左侧栏。
- 同步文案翻译要走 `syncMessageTranslator`，不要在组件里硬编码后端错误文本。
- SSH/WSL 的「自定义 Skills/MCP 同步范围」默认关闭，保持原有全量 Skills/MCP 同步行为；用户在弹窗主设置区手动开启后，配置存 `SSHSyncConfig` / `WSLSyncConfig` 的统一开关 `skillsSyncFilterEnabled` 以及各自范围字段 `skillsSyncMode`/`skillsSyncIds`、`mcpSyncMode`（默认 `'all'`）/`mcpSyncIds`（默认 `[]`）。开启后 Tabs 才在 `all` 之后显示 `skills` 和 `mcp` 两个标签页并自动切到 `skills`；关闭开关保留历史 mode/ids 但隐藏两个 Tab；若当前停在 `skills` 或 `mcp` Tab（包括外部配置事件关闭开关），必须回退到首个可见模块 Tab。开启/关闭与 Skills 范围变更走独立 patch 命令（`ssh_set_skills_sync_filter` / `wsl_set_skills_sync_filter`，总开关也经该命令持久化），MCP 范围变更走 `ssh_set_mcp_sync_filter` / `wsl_set_mcp_sync_filter`（参数 `mode`、`serverIds`），不要用全量 `saveConfig`（会重写映射并可能触发重连）；前端用 `useSyncScopeFilter` 做乐观更新，Skills（含总开关）与 MCP 各有一条独立串行队列，互不阻塞，各自失败只回滚自己的字段并 `message.error`，外部 config 快照按各自 pending 数采纳、不覆盖飞行中的乐观更新。`skills` 或 `mcp` Tab 激活时同时隐藏「重置」文件映射按钮和 Tabs 下方 `autoSyncHint`。共享 UI `SyncScopePanel`（`kind: 'skills' | 'mcp'`）与 `SyncScopeTabLabel` 被两个弹窗复用，禁止复制第二份面板；Skills 复用 `getManagedSkills` / `getSkillGroups`，MCP 复用 `listMcpServers` / `getMcpGroups`，MCP 按 `user_group` 文本匹配 `group.name`（未知非空 `user_group` 也收集为分组选项，空/空白归为未分组）并展示 `stdio`/`http`/`sse` 类型 Tag；弹窗内禁止使用 antd `<Alert>`（错误提示用 `InlineNotice`）。
- 控制面授权弹窗 `ControlApiApprovalModal` 挂在 `providers.tsx` 全局（必须始终监听 `control-api-approval-request` / `control-api-approval-expired`），不能只在设置页挂载；否则用户在任意 Tab 都可能错过 CLI 的授权请求。设置卡片只负责开关、策略、发现文件路径和 `aitoolbox` 安装状态，不显示 Token，也不直接调用 HTTP。
- 控制面写设置后后端会热启停监听：关闭开关必须真正停止服务并删除发现文件；重新开启失败时要显示错误并刷新状态，不能假装保存成功。
- Skills 目标既可能是链接，也可能是带归属标记的复制目录；警告统一称“同步目标”，翻译解析仍兼容已持久化的旧“链接”警告。
- Skills 警告需要先按完整文案解析，再处理通用的 `; ` 错误拼接；技能名/路径本身允许分号和引号，命令诊断可能包含换行，不能先拆分或使用不匹配换行的表达式。`lastSyncWarnings` 表示最近一次 Skills 同步，普通文件/MCP 同步不清空它；实时警告 Alert 移除后，旧的实时警告清理逻辑可以保留但不再有可见影响。
- 设置项如果同时有数据库偏好和系统副作用（例如开机自启），用户偏好必须先落库，系统调用失败不能阻止偏好保存。一个用户动作需要联动多个字段时，应构造一次 settings payload 保存，避免多个异步全量保存互相覆盖。
- 界面缩放（`AppSettings.ui_zoom`，整数百分比 80–150、默认 100）仅在桌面端（`capabilities.supportsWindowZoom`）的「通用设置 → 外观」渲染，Web/Docker 端隐藏，不提供全局快捷键。保存走专用 `set_ui_zoom` 单字段命令（`settingsApi.setUiZoom`），`settingsStore.setUiZoom` 乐观更新并在失败时回滚；纯函数（归一化、下拉候选、macOS 拖拽条高度补偿、内嵌原生 Webview 物理缩放换算）收口在 `web/utils/uiZoom.ts`，由 `web/test/utils/uiZoom.test.ts` 回归。
- 防休眠开关的完整“读取偏好 → 保存 → 应用系统状态”流程必须串行执行。`save_settings` 保存后会等待托盘刷新，而合并刷新可能让后发请求先返回；不能只依靠后端系统调用互斥来保证最后一次操作生效。操作期间显示 loading/disabled，失败后解除忙碌状态并允许重试。
- 防休眠开关显示持久化偏好；系统应用失败时保留已保存的偏好，单独显示可访问的行内错误，不能让 rejected Promise 静默消失，也不能把尚未保存的值显示成已保存。启动恢复失败必须记录后端日志；系统资源的线程归属遵守根文档的 Async Runtime Safety 规则。
- Gateway 设置页会按 `appProxyConfigKeys` 判断每 CLI 的 `app_configs` 是否为空。后续给 `AppProxyConfig` 增加字段时必须同步更新这个 key 集合，否则设置页清空超时/重试字段时可能误删相邻功能保存的配置。
- Gateway 设置页的每 CLI 超时/重试卡片（`CLI_OPTIONS`）**只列能真正被接管的 CLI**，不要按 `GatewayCliKey::supported_mvp()` 或 `GATEWAY_USAGE_TOOLS` 铺开。这些字段是「网关代理某 CLI 流量时」的覆盖值，接管不了的 CLI 填了也不会被读取：Antigravity 没有接管实现（`cli_proxy::is_supported_cli` 不含它），WorkBuddy / CodeBuddy 后端可接管但前端没有 engage 入口（`GatewayFailoverButton` 只挂在 claude / claude_desktop / codex / grok / kimi / gemini 六个页面）。这三张卡片曾长期显示恒定的「暂不支持」/「无可代理渠道」，2026-11-01 按要求删除。`app_configs` 里已存的对应条目不会因此丢失——保存走的是整份 `draftSettings`，读回来的全量对象原样回写。将来给某个 CLI 补上 engage 入口时，再把它加回 `CLI_OPTIONS`。
- Gateway 的“数据脱敏”分区委托 gateway 模块组件处理，使用独立 privacy 配置命令；不能放进此页普通 settings 的全量自动保存 payload。它现在与监听字段共用侧栏的「监听与脱敏」tab（`settings.gateway.sections.listenPrivacy`），右侧仍渲染为独立卡片，只是删掉了单独的侧栏项；切换 tab 时 `flushSave` 只提交监听草稿，脱敏开关保持即时保存。开关和规则分别更新，本地预览不启用实际流量处理，详细规则见 `web/features/coding/gateway/AGENTS.md`。
- Gateway 设置页的 `ProxyGatewaySettings` 运行态开关必须和后端字段同步暴露；例如 `lossy_rejection_enabled` 是用户控制“有损转换是否直接 400”的开关，默认关闭，UI 放在“转发与容错 / 请求整流”里 `Thinking budget 修正` 下方。
- Codex WebSocket 总开关位于“转发与容错 / 传输方式”，默认关闭，沿用普通网关 settings 的自动保存；保存期间禁用操作，后端保存响应作为持久化状态。说明需保留“关闭后新连接走 HTTP/SSE、已有连接空闲后关闭；开启后新建 Codex 会话或重启客户端重试”的边界，不能把开关开启描述成所有请求强制 WS，也不能通过切换开关改写 CLI 接管配置。
- Gateway 的 Claude Thinking 整流和 OpenAI Responses `encrypted_content` 恢复是两个独立运行态开关：前者只控制 `thinking_rectifier_enabled`，后者只控制 `responses_encrypted_content_rectifier_enabled`。新增恢复策略时不能借用名称或说明仅覆盖其他协议的既有开关。
- 网关设置「转发与容错」的请求体上限 `max_request_body_mb`（1–512 MB，默认 200 MB）走普通自动保存链路；`getProxyGatewayStatus()` 返回 `max_request_body_mb_env_override != null` 时，输入框显示被环境变量 `AI_TOOLBOX_MAX_REQUEST_BODY_MB` 覆盖的值并禁用编辑，同时用 `InlineNotice type="info"` 提示（禁止 antd `<Alert>`），避免保存旧草稿覆盖或假装可改。
- 网关设置「聚合模式」卡片顶部有一条常驻自绘提醒（`role="note"`，无标题、不可关闭、不记忆状态、无论聚合是否启用都显示），引导多渠道用户使用插件的「渠道与账号」/「模型路由」（文案键 `gateway.aggregate.recommend.*`）。提醒放在 `GatewaySettingsPanel` 的 aggregate 分支而不是 `GatewayAggregateSettings`（后者被 Codex 页聚合设置抽屉复用）；两个跳转按钮仅在 `visibleTabs` 包含 `plugins` 时渲染，避免被 `/plugins/*` 路由守卫驱逐。
- 本地/WebDAV restore 成功后，前端内存 store、路由可见性和模块缓存都可能与新数据库不一致；成功弹窗必须强制用户重启/刷新应用，不能提供可关闭后继续使用旧内存态的路径。
- 插件恢复冲突会话是一次性的：`complete_pending_restore` 无论成功或失败都会消费并删除后端暂存。前端失败分支也必须关闭 `PluginRestoreConflictModal`、展示后端错误并让用户重新发起恢复，不能用已失效的 `sessionToken` 反复重试；用户取消走 `cancel_pending_restore`，非致命失败只 `console.warn`。

## 跨模块依赖

- 依赖 `@/services/wslSyncApi`、`@/services/sshSyncApi` 和对应 hooks。
- 依赖 `useSettingsStore().visibleTabs` 来决定哪些模块应出现在同步 UI 中。
- 与 coding runtime 页面共享 `moduleStatuses` 语义，但不共享同一状态对象实例。

## 典型变更场景（按需）

- 改 WSL/SSH 交互时：
  先确认是状态语义变化还是纯 UI 调整，避免把 WSL 行为误复制到 SSH。
- 改 `moduleStatuses` 消费时：
  同时检查 WSL modal 的置灰、tooltip、`skipModules`，以及 SSH modal 的 UNC 展示是否仍符合当前产品语义。
- 新增同步事件时：
  同时更新 hook 监听和结果提示翻译。

## 最小验证

- 备份设置回归：原 `test:backup-settings`（`scripts/verify-backup-settings.mjs`，40 项断言）已随 `6d41c854` 移除。Node 侧覆盖见 `web/test/features/settings/utils/backupFilename.test.ts` 与 `web/test/services/backupApi.test.ts`（通过 `pnpm run test:web` / `pnpm test`）；真实设置表单、三渠道保存往返、自动备份回显、加载前禁止保存、Token 平台切换、失败保留密码草稿、目录条目的排除正则，以及零额外滚动高度的渐变需在真实应用中手工验收。**排除正则的前端检查只拦 Rust 不兼容语法**（`rustRegexCompat.ts` 的 `findRustRegexIncompatibility`），结构错误（如 `[`、`*a`）故意放给后端编译器——所以前端断言必须用 `\1` 这类 Rust 拒绝、JS 接受的构造，用 `[` 会误判为前端该拦。HTTP/SQLite/系统凭据的后端行为必须另跑 Rust 回归，不能把前端 mock 当成真实远端验证。
- 代理池纯函数回归：`web/test/features/settings/utils/proxyPoolHelpers.test.ts`（URL 解析/拒绝、IPv6 格式化、登录覆盖编码、徽章缺失/停用兜底）。修改代理解析或选择语义时必须同步该测试并通过 `pnpm run test:web`。
- Skills 警告翻译回归位于 `web/test/features/settings/utils/syncMessageTranslator.test.ts`；同步 UI 需验证有警告完成后的单次展示，以及下一次无警告同步后提示清空。
- 防休眠改动验证 `web/test/stores/keepAwakeSettings.test.ts` 和 Rust `keep_awake::tests` / `keep_awake_preference_round_trips_and_old_records_default_to_disabled`；覆盖连续开关、保存失败、系统失败后重试、跨线程释放和旧配置的默认值。
- 至少验证：打开设置页能正常加载 config、status 和默认 mappings。
- 至少验证：WSL Direct 模块在 WSL 设置页被置灰，但在 SSH 设置页仅改变本地路径显示。
- 至少验证：默认设置下顶栏没有内置浏览器入口；在“模块显示 / 右侧”打开 `浏览器` 后入口出现，关闭后消失，且开关状态在重启后保持。
- 至少验证：手动点击 Sync Now 时能看到进度和完成状态更新。
