# WorkBuddy 前端模块说明

## 一句话职责

- `web/features/coding/workbuddy/` 是 WorkBuddy 桌面版页面：配置根目录与 `models.json` 渠道列表（含列表 / 卡片两种视图与模型增改）。

## Source of Truth

- 渠道数据来自后端 `read_workbuddy_runtime_config`（现读 `models.json` 聚合出的视图），页面**不保留第二份副本**。新增/编辑/删除后一律用命令返回值整体替换 state。
- 渠道列表、模型弹窗与 CodeBuddy 页面**共用** `web/features/coding/shared/modelsJson/`：两个产品同引擎、同文件，这一层不允许在任一页面里分叉。

## 核心设计决策（Why）

- **渠道卡片：列表布局 `OpenCodeStyleCard`，卡片布局 `ProviderCompactCard`**：`models.json` 是扁平的模型列表，没有 provider 概念，多个渠道同时可用、没有「当前生效」的那一个，所以卡片没有主操作、没有「设为默认」。两种布局是密度差异：格子只写「端点 + 模型数」，模型管理在侧栏里常开。
- **渠道级「编辑」写的是连接，不是名字**：文件里没有渠道记录，所以 ✎ 打开供应商表单的编辑态，保存时把新的端点 / key / vendor 逐条写回该渠道的每一个模型（每条的 id / name / 能力开关原样保留）。
- **预览读原文**：`read_workbuddy_models_file` 直接 `read_to_string`。用运行时视图重新 `JSON.stringify` 会丢掉没有 URL 的条目、重排字段、丢掉产品自有键——预览的意义就是「磁盘上到底是什么」。

## 关键流程

```mermaid
sequenceDiagram
  participant Page as WorkbuddyPage
  participant Cmd as workbuddy commands
  participant File as ~/.workbuddy/models.json

  Page->>Cmd: read_workbuddy_runtime_config
  Cmd->>File: ModelsDocument::load（聚合为渠道视图）
  Cmd-->>Page: FamilyRuntimeConfig
  Page->>Cmd: save_workbuddy_model(input)
  Cmd->>File: 深合并 + 原子写
  Cmd-->>Page: 新的 FamilyRuntimeConfig
```

## 易错点与历史坑（Gotchas）

- **页面外壳必须走 `SectionSidebarLayout` + `.pageContent { display: block }`**（2026-10-30 初版漏了，全仓其余 16 个 coding 页面都有）。当时还漏了 `routeConfig` 的 `contentPadding: 'compact'`，内容区退回 24px。三处都不报错。改页面外壳后需在真实应用中手工核对页头→首区块、区块→区块的 16px 节奏（原 `test:page-rhythm` 夹具已随 `6d41c854` 移除）。
- **`SidebarSettingsModal` 必须接线**（页头 `onMoreOptions` + 弹窗里的「显示侧栏」开关）。全仓 14 个 coding 页面都有；漏了它，用户把侧栏隐藏后**没有任何办法再打开**——这是个不可逆的界面状态。
- **「预览配置」必须读文件原文**（`readWorkbuddyModelsFile`），不要用运行时视图重新 `JSON.stringify`：视图会丢掉无 URL 条目、重排字段、丢产品自有键。回归：`workbuddy::commands::tests::a_saved_model_survives_the_runtime_view_and_the_raw_file_read`。
- **新增区块必须同时进三处**：DOM 上的 `data-workbuddy-sidebar-section="true"` + `data-sidebar-title`、页面顶部的 `sidebarSections` 数组、`SIDEBAR_ICON_BY_SECTION_ID` 映射。漏了第一处，侧栏点了不会滚动；漏了后两处，侧栏里没有这一项。
- **i18n 动态前缀已登记进 `scripts/i18n-keys.mjs` 的 `useRootDirectoryConfig` 保护表**。漏登记时 `i18n:check` 是**通过**的（它按保护表决定扫哪些展开式），而 `i18n:prune` 会把 `workbuddy.rootPathSource.modal.*` 整块删掉——第一次补登记就一次性暴露了 18 个缺失 key。
- `translationKeyPrefix: 'workbuddy'` 与 `sidebarHiddenByPage.workbuddy` 必须同名；从别的 CLI 复制页面时读侧最容易残留来源模块的 key。
- **页面夹具的桩必须复刻后端的真实形状与字段拼写**：`WorkbuddyProviderView.id` 必须给——卡片用 `data-provider-id` 做定位锚点，缺了它卡片仍然渲染，但「定位」静默失效；`WorkbuddyFamilyModelInput` 的字段是 camelCase。这是 2026-10-30 做真机视觉核对时踩到的。
- **`App` provider 不能省**：页面用 `App.useApp()` 取 `message`，夹具只包 `ConfigProvider` 时会抛 `t.error is not a function`。
- **连通性弹窗的「移除选中」必须传 `removableModelIds`**（issue #451，2026-11-01 补）：共享弹窗只在页面声明了可移除集合时才渲染移除按钮。WorkBuddy 的可移除集合就是当前渠道的 `models`（`models.json` 是扁平模型列表，渠道内的每个模型都是本页自己写的），`handleRemoveConnectivityModels` 直接逐个 `deleteWorkbuddyModel` 并复用返回的完整 runtime。**不要复用 `handleDeleteModels`**：它自己带一次 `Modal.confirm`，而弹窗的 `Popconfirm` 已经确认过，接上去会连问两次。

## 最小验证

- 原 `test:workbuddy-page` 浏览器夹具已随 `6d41c854` 移除，改为真实应用手工验收（亮/暗两套主题）：卡片越界、页面横向滚动、卡片套卡片、侧栏两个区块标记齐全、**「添加供应商」打开的是供应商表单且不含任何能力开关**（SOP §4.2.1）、**渠道铅笔打开的是编辑态供应商表单且端点已回填**、**卡片视图是紧凑格 + 模型管理在侧栏**。
- 原 `test:page-rhythm` 夹具（页头→首区块 16px、区块→区块 16px）已随 `6d41c854` 移除，页面节奏改为真实应用手工核对。
- `pnpm run test:provider-card-layout` / `test:css-module-classes` / `test:form-modal-layout`。
- 手工：在产品里加一条模型 → 本页能看到 → 在本页编辑另一条 → 第一条不丢；点「预览配置」看到的是 `models.json` 原文（含注释/未知键）。
