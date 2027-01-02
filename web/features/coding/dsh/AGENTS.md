# DSH 前端模块说明

## 一句话职责

- `dsh/` 页面负责 DeepSeek Harness 的**可视化编辑面**：默认模型、供应商（route）、凭据、全局提示词、其他配置与会话浏览。

## Source of Truth

- 唯一读入口是 `readDshRuntimeConfig()`（后端 `read_dsh_runtime_config`），页面不推导、不缓存、不合成派生状态。
- `runtimeConfig.configPath` 是**当前写入层**：dsh 0.1.7+ 为 `profiles/<profile>/cordis.patch.yml`，否则是 legacy `settings.yaml`。页面不要假设文件名；预览 Tab 标题、保存提示、迁移说明都以 `profile` / `settingsYamlPath` / `migratedFromSettings` 为准。
- `runtimeConfig.profile` 是后端实际选中的 profile（固定值 → `desktop` → `web` → 最新）。顶部 `配置 Profile` 选择器把用户选择写进 `dsh_settings_config.profile`：`''` 表示恢复自动检测，省略 `profile` 字段则保留原固定值（这是 `saveDshSettingsConfig` 的三态契约，不要改成 `null` 即清空）。`profiles.length === 0` 时（legacy 层）隐藏选择器。
- `migratedFromSettings === true` 时页面顶部显示迁移说明（`components/DshMigrationNotice.tsx`）：`settings.yaml` 已被导入 `configPath` 并改名为 `settingsYamlPath + '.imported'`，旧文件不再生效。**这条说明可关闭、且记住关闭状态**（localStorage `dsh.migrationNoticeDismissedPath`，存的是它宣告的那个补丁路径）：迁移是一次性事件，常驻横幅会从「信息」变成「家具」；按路径而不是布尔记住，是为了 pin 另一个已迁移 profile 时能重新提示一次。**说明抽成独立组件而不是内联在页面里**，因为 `DshPage` 挂了 30+ 个 IPC 命令、夹具无法挂载，而「× 到底渲不渲染」完全由这几个 props 决定——夹具抄一份 props 会与页面漂移。**antd 6 的 `closable` 必须是 `{ closeIcon: …, onClose }`**：对象形式只有在带 `closeIcon` / `closeText` 时才算「可关闭」，裸 `{ onClose }` **一个 × 都不渲染**（`Alert.js` 的 `isClosable`），文字改成 `title`（不是 `message` + `description`），否则又变回两行横幅。原 `test:dsh-migration-notice` 夹具（7 项，含「点掉后重挂载仍然隐藏」，已验证「去掉 `closeIcon` 会红」）已随 `6d41c854` 移除，改为真实应用手工验收。
- 所有写命令（保存默认模型 / 供应商 / 凭据 / 其他配置）**都返回整份新的 `DshRuntimeConfig`**。页面必须用返回值整体替换 state（`setRuntimeConfig(nextConfig)` 后再 `setOtherSettings(nextConfig.otherSettings || {})`），不要只做局部 patch——后端才是文件内容的事实源，本地 patch 会与磁盘漂移。
- `runtimeConfig.providers` 里**包含没有配置文件条目的 route**：后端把 `agent-default-model.provider` 也并进 key 集合。此时 `provider.provider === undefined`（无条目），与"有条目但内容为空对象"是两种语义，删除与保存分支都依赖这个区别。
- 模型记录一律经 `getDshModelRecords()` 三层回退取得：显式 `models` → 适配器内置目录（`modelSource === 'builtin'` 时的 `builtinModels`）→ 空。不要在组件里另写一套回退，否则卡片显示、拉取模型、连通性测试三处会看到不同的模型集合。
- `provider.apiKey` 是后端从 `.credentials.yaml` 解析出的**真实密钥**（`records["llm-pi-ai/<route>"]` 优先，回退 `apiKeyEnv` 指向的 ref）。前端只用于只读回填与收藏备份。卡片上的 `MASKED_CREDENTIAL` 是"已配置但后端未回传值"的占位符，**不是值**，任何写回路径都不得使用它。
- `credentialsContent`（配置预览弹窗）含真实密钥，只读展示。

## 核心设计决策（Why）

- 本页是**配置文件型** tab：没有 `createdAt`，排序模式用 `PROVIDER_SORT_MODES_BASIC`，最近使用只在"设为默认模型"成功后由页面 `noteProviderUsed` 记录（窗口路径），托盘路径由后端内部记录。**漏掉这个调用会让"最近使用"排序在本页永远不更新**——DB 型 tab 靠后端 apply 汇聚函数兜底，本页没有那个兜底点。
- 删除支持三种 scope：`credential` / `provider` / `both`。`handleDeleteSupplier` 先分流：只有**同时**有凭据和 provider 配置才弹 scope 选择框，否则直接按唯一存在的部分删除。
- 批量删除必须走 `buildDshProviderDeletionPlan`：一个 `apiKeyEnv` 可被多个渠道共享，plan 负责算出"删到哪个渠道才轮到删 ref"，并在**删除前**一次性快照全部凭据交给 `backupProvidersBeforeDelete`。禁止在循环里一边删除一边读下一条的凭据状态——前一次删除会改变后一次的 `credentialExists`。回归见 `web/test/features/coding/dsh/utils/providerDeletion.test.ts`。
- 导入顺序固定为**先 provider 再 credential**。反过来（先写 Key）在 provider 落盘失败时会留下无人引用的孤立 credential，而 UI 上所有删除入口都挂在 provider 卡片上，用户无法清理它。
- `buildDshCredentialRef` 的 base 取 `providerId`（ASCII slug）而非 `name`：CJK 显示名会被折叠成同一条下划线串，导致多个中文渠道共用同一个 ref 互相覆盖。回归见 `web/test/features/coding/dsh/utils/importMapping.test.ts`。
- 内置渠道在编辑时**隐藏且不写** `displayName` / `api`：这两个值由适配器 catalog 决定，保存路径会主动 `delete` 它们。不要"顺手补上"，写进去会与 catalog 打架。**新增时同样适用**：`providerKey` 命中 `builtinProviders` 的 key 就走 catalog-owned 分支（`isCatalogOwnedSaveTarget`），否则新增表单默认的 `openai-completions` 会把 Google 等厂商的原生协议覆盖掉。
- 内置 route 的 `api` / `baseURL` 可能只存在于 catalog（`catalogApi` / `catalogBaseUrl`）。卡片、拉取模型、连通性测试、模型编辑必须使用 `getDshEffectiveApi` / `getDshEffectiveBaseUrl`（override 优先、catalog 兜底）；只读 `provider.provider.api` 会让 Gemini 被当成 OpenAI 兼容渠道。复制内置 route 时，副本是新 key、必须自己声明 `api`：仅当 catalog 协议属于 `DSH_API_OPTIONS`（三种兼容协议）时才预填 `api`/`baseURL`，Google 等原生协议不能写成显式 `api`（上游会拒绝），副本需用户另选兼容协议与端点。
- `authHeader` 是历史遗留键（dsh 没有这个概念），保存供应商时无条件删除。

## 关键流程

```mermaid
sequenceDiagram
  participant Page as DshPage
  participant Api as dshApi
  participant Cmd as dsh::commands
  participant File as settings.yaml / .credentials.yaml

  Page->>Api: readDshRuntimeConfig()
  Api->>Cmd: read_dsh_runtime_config
  Cmd->>File: 读 YAML + 解析凭据
  Cmd-->>Page: DshRuntimeConfig(整份)
  Page->>Api: saveDshModelsProvider / saveDshCredential
  Api->>Cmd: 写盘(provider 先, credential 后)
  Cmd-->>Page: 新的 DshRuntimeConfig
  Page->>Page: setRuntimeConfig + setOtherSettings
  Page->>Page: refreshTrayMenu()
```

## 易错点与历史坑（Gotchas）

- **默认模型保存带请求代次守卫**（`modelSettingsSaveSeqRef`）：连续切换 provider/model 时只有最后一次响应会写回 state 与提示。新增同类"表单即改即存"逻辑必须沿用这个模式，否则慢响应会把新值覆盖回旧值。
- `handleModelSettingsChange` 有两个短路，改这段时必须保留：① 切换 `defaultProvider` 时，只有新 provider **声明了** `modelIds`（非空）且当前默认模型不在其中才清空 `defaultModel`——空列表表示"未声明"，不能当成"没有这个模型"；② 三个字段与 `runtimeConfig.modelSettings` 完全相同时直接 `return`，避免表单挂载/回填时触发一次无意义的写盘与托盘刷新。
- `reasoningEffortOptions` 取自所选模型的 `reasoningEfforts` 键集合，模型未声明时回退 `low/medium/high`。不要写死成固定列表，否则模型新增的等级（如 `max`）无法选择。
- `reasoningEfforts` 的 `null` 清洗出现在两处（拉取模型 `buildFetchedDshModel` 与保存模型 `handleSaveDshModel`）：共享的 `buildPiThinkingLevelMapFromPreset` 会给预设不支持的等级填 `null`，直接落盘会让 dsh 以为该等级可用。两处都必须过滤 `null` / `undefined` / `''`。
- `DSH_KNOWN_MODEL_FIELDS` 是模型字段白名单：保存时先删除所有不在表内的键，再合并 `extraParams` 编辑器的内容。**新增模型字段必须同步加进这个集合**，否则用户填的值会被"额外参数"编辑器当成未知键洗掉；反过来，从集合里删键前要确认它不是后端 schema 的字段。上游 `llm-pi-ai` 的合法模型字段是 `id` / `name` / `contextWindow` / `maxTokens` / `input` / `reasoningEfforts` / `compat`；`input` 与 `compat` 分别由 `showInputTypes` 和 `showCompat` 两个编辑器维护，保存时空值必须 `delete` 而不是写空数组/空对象。
- 模型弹窗刻意 `showReasoning={false}`（表单不提供开关）但仍通过 `initialValues` 传入 `reasoning`，`handleSaveDshModel` 会保留它。不要因为"表单里看不见"就把它从白名单里移除，那会在保存时静默清空已存的 `reasoning: true`。同理 `showCost={false}`，cost 由 handler 自己从 `nextModel.cost` 重建。`reasoning` / `cost` 不是上游 schema 字段（schemastery 对未知键透传），保留是为了不洗掉历史数据。
- 删除模型（单个 / 批量 / 连通性测试移除）后，如果被删的正是默认模型，必须再调一次 `saveDshModelSettings` 把 `model` 清空并同步 `modelForm`。三处删除路径都要做，漏一处会留下指向不存在模型的默认值。
- 其他配置（Other Settings）是失焦自动保存：保存前必须过 `otherSettingsValid`，非对象（数组/标量）一律按 `{}` 处理。托管键（`llm-pi-ai`、`agent-default-model`）由后端保留不回写文件，**前端不需要也不应该自己剔除**。**profile 层上该编辑器被后端冻结**（`otherSettings` 恒为 `{}`），页面必须按 `runtimeConfig.profile` 渲染 `dsh.profile.otherSettingsFrozen*` 说明而不是空编辑器——否则用户会以为配置被清空并尝试重新输入。
- `agentInstructionsEnabled` 的作用域必须如实呈现：启用只写 home 级 `cordis.patch.yml`，只对 dsh tui / headless 等 base profile 生效；Web 会话的 agent-instructions 由 per-session agent preset 决定，本开关既不反映也不控制它。同一句 `dsh.agentInstructions.scopeNote` 在**两个位置**渲染（未启用时的 Alert description、已启用时的提示行），"一个事实一个 key"是有意的，不要拆成两句或只改一处。
- 「打开 Web UI」是两阶段回退：`openDshWebUi()` 抛错才弹 Modal；Modal 的 `'initial'` 阶段启动 `dsh web`，启动失败再切到 `'npx'` 阶段（okText 同时换成"使用 npx 启动"）。npx 阶段再失败就只报错并关闭。不要把它简化成一次调用。
- 几乎所有写操作成功后都要 `refreshTrayMenu()`：托盘 provider 菜单是另一条独立消费路径，不刷新会显示陈旧状态。
- 「设为默认模型」除了 `saveDshModelSettings` 还要同步 `modelForm` 的三个字段，否则表单显示与 `runtimeConfig` 不一致，下一次 `onValuesChange` 会拿旧值去比较并触发一次多余保存。

- **页面容器的间距规则（2026-10-22 修）**：`.pageContent` 只写 `display: block`，**不要 `flex` + `gap`**——`CodingPageHeader` 自带 `marginBottom: 16`，容器再加 16px 的 gap 会让页头与第一个区块之间变成 32px（OpenCode 2026-10-19、pi / oh_my_pi / dsh / hermes 2026-10-22 各犯一次）。间距一律由区块类 `.dshSection { margin-bottom: 16px; }` 自带，使 `block` 布局下的 margin 折叠生效。任何时刻改 `.pageContent` / 区块类都要在真实应用手工量页头→首区块与区块→区块，必须都是 16px（原 `test:page-rhythm` 夹具已随 `6d41c854` 移除）。层级同理：`styles.xxx` 在 CSS Modules 里少一个键只得到 `undefined`，元素会渲染成 `class=""`——改名后跑 `pnpm run test:css-module-classes`。
## 跨模块依赖

- 后端 `dsh::*` 命令（`web/services/dshApi.ts` 一一对应）。**settings.yaml / .credentials.yaml 的 YAML 语义、凭据版本化布局、会话产物命名规则、cordis patch 适配都不在本文件重复**，见 `tauri/src/coding/dsh/AGENTS.md`。
- 共享层：`shared/providerList`（搜索/排序/批量/收藏备份）、`shared/providerShare`、`shared/prompt`（`dshPromptApi`）、`shared/sessionManager`（`tool="dsh"`）、`shared/useRootDirectoryConfig` + `shared/RootDirectoryModal`。
- **页面外壳与卡片全部走共享组件**（2026-10-22 迁移）：页头 `CodingPageHeader`（`configPathKind="directory"`——`rootPathInfo.path` 是配置**目录**，真正的写入层在里面；`extraActions` 放「同步模型」「打开 Web UI」与**配置 Profile 选择器**）、供应商区 `ProviderListSection`、卡片 `OpenCodeStyleCard`（薄映射层 `components/DshProviderCard.tsx`）、卡片视图 `ProviderCompactCard` + `ProviderModelSection`、编辑弹窗 `components/DshProviderFormModal.tsx`（横向布局，因此被 `verify-form-modal-layout` 覆盖）。模型编辑弹窗复用共享 `ModelFormModal`，统一使用默认纵排 `MODEL_FORM_LAYOUT` 与 `MODEL_FORM_MODAL_WIDTH`（720），不再传 `horizontal` 与 `STANDARD_FORM_MODAL_WIDTH`；高级设置折叠区统一使用共享 `ProviderConfigCollapse`。dsh 有 per-provider 模型目录、没有 provider 级「应用」（默认指针在 `agent-default-model`），所以是 OpenCode 式。**卡片视图必须自己传 `detail.secondaryActions`**：格子只带「更多」菜单，编辑 / 复制 / 分享 / 删除只在详情侧栏里；没有用户层记录的目录型渠道只不传删除 handler（编辑 / 复制 / 分享始终传），删除按钮因此不渲染。
- **catalog 路由的删除/拖拽看「用户层有没有记录」，不看 `isBuiltin`**：删除资格是 `!isDefault && (有凭据 || 有 providers.<route> 条目)`；拖拽与模型重排还要求 `providers.<route>` 条目（只有凭据、没有配置行时没有可写的位子）。`llm-pi-ai.providers.<route>` 或 `.credentials.yaml` 里的凭据属于用户层；完全没有用户层记录的目录型渠道不渲染删除与把手。默认指针仍按全仓规则置灰删除按钮（`deleteDisabledReason`）。**单删与批量删除都必须走 `buildDshProviderDeletionPlan`**：一个 `apiKeyEnv` 可被多个渠道共享，只有最后一个引用被删除时才删 ref；单删直接调 `deleteDshCredential` 会静默破坏其它渠道。编辑 / 复制 / 分享与模型区的添加 / 编辑 / 复制 / 删除**都保留**——在内置 route 上写一份显式 `models` 列表正是覆盖 catalog 的方式，整套只读会让这个能力没法用。**不要**按 `isBuiltin` 一刀切隐藏删除/拖拽：上游 dsh 的 `removable` 判据是「用户层有 `providers.<route>` 且 base 层没有」，catalog 里的 route id 不等于 base 层配置；截图中的 `deepseek` 就是这种「catalog route + 用户自定义 Base URL/Key」的组合。卡片用 `nameTags` 陈述「内置 · 适配器默认模型」与 `apiKeyEnv`，而不是把它们拼进 Base URL（那是伪造 URL，见 OpenClaw/Hermes 的先例）。
- **「这个 route 是否由适配器目录托管」只问 `isCatalogOwnedRoute(provider, copy)`**（`utils/providerConfig.ts`）。弹窗用它决定是否隐藏「显示名称 / API 类型」，页面用它决定保存时是否 `delete` 这两个键——两处曾各写一份条件，只有弹窗那份漏了 `copy`，于是**复制一个内置渠道会得到一个既没有名字也没有协议的 route**。**复制出来的 route 是新 key，目录里没有它，所以它总是拥有这两个字段**。新增路径没有 `DshRuntimeProviderView`，所以由同一个 `isCatalogOwnedSaveTarget(provider, copy, providerKey, builtinProviders)` 统一判断：弹窗用它决定显示哪些字段，页面用它决定保存时是否 `delete` 这两个键。回归：`web/test/features/coding/dsh/utils/isCatalogOwnedRoute.test.ts`。
- **新增供应商的 `providerKey` 是可搜索 AutoComplete**（必须用共享 `ImeSafeAutoComplete`，macOS WKWebView 下裸 antd AutoComplete 会打断中文 IME），选项来自后端 `builtinProviders`（带 `api` / `baseUrl` / `auth` / `hasBuiltinModels`）；只有「用户层有配置或凭据」的 route 才从建议里隐藏，仅作为默认指针存在的 route 仍应可选。选中内置厂商后：隐藏「显示名称 / API 类型」、Base URL 只作为可选覆盖（留空用 catalog 默认）、`auth` 为 `oauth-only` / `extra-env` 时显示警告。不要在前端硬编码厂商名单或 Base URL；都从后端元数据来。
- **非 catalog 路由同时接入共享「渠道预设 + API 类型」行（`ProviderChannelPresetRow`）**：新建/编辑自定义路由时可在顶部从共享 `gateway_provider_profiles`（`codex` 切片，过滤为 DSH 支持的三种协议）快速选择内置渠道自动填充 `api`、`baseUrl`、`displayName`，并在新建时自动生成不与 `builtinProviders` 及已有 `configuredProviderKeys` 冲突的 `providerKey`（例如选 `DeepSeek / Anthropic` 时避开 catalog-owned 的 `deepseek` 生成 `deepseek-anthropic-messages`，防止保存时被 `isCatalogOwnedSaveTarget` 清掉 `api`/`displayName`）及预置推荐模型；高级设置（`modelOverrides`）通过 `ProviderFormSections` + `ProviderConfigCollapse` 呈现。
- **供应商拖拽是「把手 + 行为 + 存取」三件套**：顺序就是配置文件里 providers 字典的键序，拖动调后端 `reorder_dsh_providers`。`build_provider_views` 必须跟随该字典序（悬空的默认 provider 排最后），**不要用 `BTreeSet` 重建**；写盘按序列化文本比较变化。没有配置行的 route（`provider.provider === undefined`）不参与拖拽。
- 事件：`config-changed`、`TRAY_CONFIG_REFRESH_EVENT`（托盘刷新回灌 `loadConfig(true)`）。
- 收藏 provider 走 `favoriteProviders` 的 `dsh` source 前缀；payload 形如 `{ providerKey, credential?, modelsProvider }`，凭据与 route 一起存，重导入时两份都要重放。

## 典型变更场景（按需）

- 新增供应商字段：同时检查 `components/DshProviderFormModal.tsx` 的字段与回填、`handleSaveProviderModal` 的 `setOptionalStringField`/删除分支、内置渠道的"不写"名单、分享快照（`onShare` 的 `settingsConfig`）、收藏 payload 五处。
- 新增内置厂商或改 catalog 元数据：同时检查 `web/types/dsh.ts`、`providerConfig.ts` 的有效值 helper、`getDshEffectiveApi` / `getDshEffectiveBaseUrl` 的所有读取点（卡片、`fetchModelsProviderInfo`、`connectivityInfo`、`handleFetchModelsSuccess`、模型弹窗 `npmType`），以及 `scripts/generate-dsh-provider-resources.mjs` 的 `PROVIDER_KEYS`。
- 改凭据相关逻辑：同时检查 `credentialRefFromProviderKey`、`buildDshCredentialRef`、批量删除 plan、收藏备份、导入顺序（provider 先）四处一致性。
- 改模型字段：先确认是否要进 `DSH_KNOWN_MODEL_FIELDS`，再检查 `ModelFormModal` 的 `show*` 开关与 `extractDshExtraParams` 的边界。

## 最小验证

- 打开本页：能读到当前配置目录与供应商列表；配置目录为空时显示空态而不是报错。
- 保存一个自定义供应商（含 API Key）后：当前写入层（legacy `settings.yaml` 或 `profiles/<profile>/cordis.patch.yml`）的 `llm-pi-ai.providers.<route>` 与 `.credentials.yaml` 同时更新，其余 section / patch 行与未知键逐字未变。
- 切换 `配置 Profile` 后：`configPath`、供应商列表、默认模型与预览内容都来自新 profile；选「自动检测」后 DB 固定值被清除。
- 迁移过的配置目录：顶部出现迁移说明，`其他配置` 区域显示冻结说明而非 JSON 编辑器。
- 编辑一个**内置**渠道后：`displayName` / `api` 未被写入该 route。
- 新增一个内置厂商（如 `google`）并填 API Key：写入的 route 只有 `apiKeyEnv`（没有 `api` / `displayName`），`.credentials.yaml` 有对应 ref；卡片显示 Google 原生模型，默认模型下拉能选 Gemini 模型；拉取模型 / 连通性测试使用 `google-generative-ai` 与官方 Base URL。
- 一个带用户层配置/凭据的内置 catalog 渠道（如 `deepseek`）：删除与拖拽可用；若它是默认渠道，删除按钮置灰并提示「该渠道已设为默认，不可删除」；完全没有用户层记录的目录型渠道不显示删除和把手。
- 两个渠道共享同一 `apiKeyEnv` 时批量删除其一：ref 保留、凭据不丢；两个都删时只删一次 ref，且两份收藏都保留原密钥。
- 删除默认供应商的当前默认模型：默认模型被清空，表单与托盘同步。
- 连续快速切换默认模型：只有最后一次结果生效，中途响应不回滚 state。
