# Codex 前端模块说明

## 一句话职责

- `codex/` 页面负责 Codex provider/common config、根目录管理、prompt、plugin 与导入交互。

## Source of Truth

- 根目录来源于后端 `getCodexRootPathInfo()`，并决定页面实际针对哪份 `config.toml` / `auth.json` / active global prompt 文件工作。
- provider 最终生效状态以后端应用结果为准，前端本地状态只是展示。
- prompt 管理最终作用的是当前根目录下的 Codex active global prompt 文件。后端会按 upstream 语义优先使用非空 `AGENTS.override.md`，否则使用 `AGENTS.md`。
- 历史同步入口作用于后端解析出的 Codex history source。会话管理来源为 `all` 时，历史同步这种写操作默认落到本机；当前 Codex root 本身是 WSL Direct 时只作用于该 WSL root。前端只展示后端状态和触发命令，不自行推断数据库或 session 文件格式。

## 核心设计决策（Why）

- Codex 与 Claude Code 一样使用共享根目录编辑逻辑，保证 `custom/env/shell/default` 语义一致。
- provider 导入同样先做 `sourceProviderId` 冲突判断，避免重复导入同一来源时形成歧义。
- 页面操作后需要显式 `refreshTrayMenu()`，因为托盘是另一套消费者，不能假设 React 页面重绘就等于托盘已刷新。
- provider 表单的模型获取分两条链路：官方订阅读取后端共享模型目录，自定义网关继续走通用 `fetch_provider_models`；不要让官方模式依赖 Base URL/API Key 输入。

## 关键流程

```mermaid
sequenceDiagram
  participant Page as CodexPage
  participant Api as codexApi
  participant Modal as RootDirectoryModal

  Page->>Api: getCodexRootPathInfo + load config
  Page->>Modal: edit root directory
  Modal->>Api: saveCodexCommonConfig
  Api-->>Page: reload config
  Page->>Api: refreshTrayMenu
```

## 易错点与历史坑（Gotchas）

- 不要把页面上的 root path 只当展示信息。它直接决定当前读写哪份 `config.toml` / `auth.json` / active prompt 文件。
- 导入 provider 时的冲突分支、favorite provider 备份和 tray refresh 是一组相邻语义，改一个时通常要一起检查。
- 前端表单不要引入比后端更强的 paired validation，尤其是可选字段和导入数据兼容性相关字段。
- 普通“新建 provider”和“复制已应用 provider”都应走普通创建语义，默认不自动应用；不要因为复制源当前已应用，就在提交对象或页面状态里把新记录当成已应用配置处理。
- 页面里的 `__local__` 不是普通新增 provider，而是当前生效本地配置的收编入口；当用户把它保存为正式 provider 时，产品语义是“把当前生效配置正式落库”，不是“基于当前配置再新建一个未应用草稿”。
- UI 上 `__local__` 即使后端 `isApplied=true`，也不要显示「已应用」标签、选中高亮或「应用」按钮；只保留本地来源提示。用户应通过编辑后保存收编入库，再进入正式 applied 管理语义。
- `__local__` 还没有正式 provider 数据库记录，不能进入依赖持久化 provider ID 的官方账号管理链路；页面应先让用户保存收编，再展示或调用官方账号接口。
- 官方订阅模型列表只是辅助填写 `model` 字段。账号套餐、quota 和真实可调用性以 Codex 官方账号明细/运行时请求为准，前端不应在模型下拉阶段做额外拦截。
- 获取模型后的浏览入口必须独立于当前 `model` 输入的过滤条件；未知的手填模型不能让已获取列表看起来为空。获取本身不改模型/TOML，只有显式选择才走 `handleModelChange`；关闭、切换供应商/连接和重复获取时，过期响应不得更新结果、加载态或通知。回归见 `web/test/features/coding/codex/components/CodexFetchedModels.test.ts`（Node 合约测试，不代替浏览器键盘和布局验收）。
- 官方账号额度窗口由后端解析并投影；页面只展示返回的 `5h`、weekly、monthly 明细，不根据套餐、字段顺序或文案自行推断。
- 页面粘贴导入 `auth.json` 时只把内容提交给后端保存为账号快照；运行时 `auth.json` 只有在用户点击“应用”后才会更新。
- 浏览器 OAuth 不再阻塞等待回调：`start_codex_official_account_oauth` 立即返回 `{ sessionId, authorizeUrl, expiresAt }`，由 `CodexBrowserOAuthModal` 展示授权链接并监听 `codex-auth-status`（必须按 `sessionId` 过滤）。弹窗不强制打开默认浏览器，允许复制链接到无痕窗口或其他浏览器配置文件；取消/关闭或组件卸载时，若会话尚未进入终态，必须调用 `cancel_codex_official_account_oauth` 释放本地回调监听端口；`authorized` 只提示成功并触发页面重新加载配置与托盘，`expired`/`error` 才提示错误，`cancelled` 静默。
- 额外 credits 与周额度、重置卡分开展示，不做货币兑换。`unlimited` 优先；有效余额（含零/负数）原样展示，`hasCredits=false` 时同时显示无可用积分提示；只有标志可用而余额未知时明确标未知。余额按「计数」格式化（固定小数位、不做千分位、不出现浮点误差或科学计数法），不要直接 `String(f64)`。刷新结果必须同时匹配 provider、账号及本地登录身份，旧根目录/旧列表请求和已关闭详情不应被晚到结果覆盖。
- **刷新失败只做标记，不回退数据、不进缓存**：失败结果只写到当前屏幕上的那一行（清 `credits`、记 `lastError`），额度窗口与上次成功时间保持不动，也不能写进 `officialAccountUsageResults` —— 否则点击时的旧快照会盖掉期间列表已拉到的新值，virtual 行还会把失败反复重放到后续每次 reload。缓存里只允许存在成功结果。
- **重授权错误单独本地化**：后端把不可恢复的凭证问题统一带上 `codex_reauth_required:` 前缀。前端只在展示层用 `formatCodexOfficialAccountError` 换成 `codex.provider.officialAccountReauthRequired`，**行内 `lastError` 与缓存里保存的仍是原始字符串**（reload 后仍可识别，不会被本地化文案覆盖掉标记）。其它错误（429 / 5xx / 超时 / 解析失败）保持原文，不要为它们也编一套文案。
- 官方账号卡片的额度摘要仍以百分比为主；重置信息（各窗口重置时间、剩余时长、重置卡）另起独立 10px `subMeta` 辅助行，统一走 `utils/codexQuotaDisplay.ts`。`CodexOfficialAccount.resetCreditsExpiresAt?: (string | null)[]` 存在时以后端明细为准（渲染时实时过滤已过期项、按到期升序且不过期排最后），缺失时才回退 `resetCreditsAvailable`；前端不自行请求明细或推断。列表行采用方案 A + 选项 1：`buildOfficialAccountResetSummary` 生成窗口段与重置卡摘要，0 张重置卡在列表行隐藏；有最早到期日时显示 `重置卡 N 张（最早 MM/DD 到期）`，临期（3 天内）用 `--color-status-warning` 提醒，存在到期明细时悬停 Tooltip 按本地日期分组列出到期日、剩余时长与张数。详情弹窗用 `resolveActiveResetCredits` / `groupResetCreditExpiries` / `formatResetCreditGroupLine`，0 张仍明确显示，分组明细列在下方（11px、`--color-text-secondary`，临期项用 warning 色）。剩余时长由绝对时间戳在渲染时计算，不要把相对文案落库或写进类型；列表在存在重置时间或非空到期明细时、详情弹窗在打开且账号含相关数据时，各自每 30 秒更新一次 `nowSeconds` 保持倒计时实时刷新。
- provider 模式只允许在空白新增 provider 时选择。模式入口并入表单顶部“渠道”选择行：空白新增可在“自定义/官方/内置渠道”之间切换；复制 provider 仍走创建新记录语义，但必须沿用源 provider 的 `category`；编辑已保存 provider 也必须保留既有 `category`，不要允许官方/自定义互相切换。
- 自定义模式下的内置供应商 endpoint 会填入 Base URL、API 格式和模型映射，但只锁定 API 格式，不锁定 Base URL；保存内置 endpoint 时只写 `meta.gatewayProfile={tool:"codex",profileId,endpointId}` 引用，`settingsConfig.config` 中的 `base_url` 必须使用用户当前表单里的 Base URL。切回普通“自定义”时必须清掉 `gatewayProfile`，只保留用户手动选择的 `apiFormat`；不要把 `providerType` / `apiKeyField` / `reasoningField` / `defaultMaxTokens` / 图片策略这类 profile 派生快照写进 provider meta。
- OpenAI Chat/Responses 的 Base URL 通常需要 `/v1` 后缀（例如 `https://api.openai.com/v1`）。表单只做文案提示 + 保存软确认（对齐 Grok / OpenCode）：`apiFormat` 为 `openai_chat`/`openai_responses` 且 base 去尾 `/` 后不以 `/v1` 结尾、也不是 `##` full URL 时 `Modal.confirm`；**禁止**静默自动补 `/v1`（会破坏 Anthropic 类、Gemini Native、反代前缀与 full-URL 配置）。
- Codex 原生只支持 OpenAI Responses 协议，所以表单里把 `apiFormat` 切成其它协议时必须就地警告「该渠道必须走本地网关做协议转换」，不要等用户点了应用才在卡片上看到（issue #399）。判定复用 `utils/codexGatewayProxyNeed.ts::codexApiFormatNeedsGatewayProxy`，与供应商卡片、聚合设置面板同源，不要在表单里另写 `apiFormat !== 'openai_responses'` 这类比较；官方模式不渲染协议选择器，提示必须在 `isOfficialMode` 下闭嘴，避免读到残留值误报。
- 内置供应商 endpoint 的 Gateway meta 不只包含 `providerType` / `apiFormat`。如果 profile endpoint 带 `reasoningField` 或 `codexChatReasoning`，Codex provider 表单也只保存 `gatewayProfile` 引用；runtime 每次按当前 profile catalog 动态解析 effective meta，保证 ReasoningField 和 Codex -> Chat 多 vendor reasoning/thinking 矩阵跟随内置 catalog 更新。切回官方或普通自定义时不能伪造这些 provider 专属字段。
- 直连原生 Responses 渠道的「第三方工具兼容」开关（`codexResponsesToolSafe`）只在内置/自定义渠道且 `apiFormat === 'openai_responses'` 时渲染，落库为 `meta.codexResponsesToolProfile`（`"safe"`/`"full"`）；**只有与选中 endpoint 的预设默认值不同才写该键**，相同必须删除，让预设后续更新继续生效。默认值来源是 `meta.gatewayProfile` 指向的 Codex endpoint 的 `codexResponsesToolProfile`（`doubao` / `doubao_coding_plan` = `safe`），未声明按 `full`；不要按 Base URL 推断——内置 endpoint 的 URL 允许用户修改，只有 `gatewayProfile` 引用是稳定身份。判定与读写集中在 `utils/codexResponsesToolProfile.ts`（只能 type import，供 node 单测直接加载；兼容 `native_safe` / `native` 及 snake_case 键，后端同源接受这些拼写）。`openai_chat` / Anthropic / Gemini 目标由网关展平私有工具类型，开关隐藏且保存时必须清掉旧值；`__local__` provider 也隐藏（后端固定 `Full`）。表单打开期间 remote catalog 可能刷新：未被用户触碰（`form.isFieldTouched`）的开关要跟随刷新后的预设默认值，避免把打开时的旧默认值固化成显式覆盖。
- 自定义 provider 的「透传推理强度」开关（issue #412）是**用户选择**，不是 profile 派生快照，落库为 provider meta 的 `preserveReasoningEffort` 布尔值（`false` 强制删除顶层 `reasoning_effort`，`true` 保留）。判定与读写集中在 `utils/codexReasoningPassthrough.ts`（`codexReasoningPassthroughApplies` / `readCodexPreserveReasoningEffort` / `withCodexPreserveReasoningEffort`），该模块**只能 type import**、无 `@/` 与 JSON 依赖，供 node 单测直接加载。开关只在 `!isOfficialMode && 自定义渠道 && apiFormat === 'openai_chat'` 时渲染（同协议直通与 Anthropic/Gemini 目标都不经这条 Chat 清理），默认打开；表单初始化从 meta 回显，提交时命中条件就写布尔值、否则清掉该键（选内置 profile 时 `mergeGatewayProfileReferenceIntoMeta` 也会删它，避免残留覆盖 profile 的 `codexChatReasoning`）。
- 模型目录的编辑入口已经**不再放在供应商表单里**：表单只保留渠道级字段（provider profile / API 格式 / Base URL / 模型名称）并在模型名称下给出「模型目录已移到卡片的模型列表」提示。模型的新增、编辑、复制、删除、排序与批量删除都在供应商卡片的「模型列表」折叠区完成，修改即时持久化。官方订阅模式没有模型目录。
- 卡片模型列表只在 `category === 'custom'` 且不是 `__local__` 时显示（`web/features/coding/codex/components/CodexProviderCard.tsx`）。工具栏顺序照搬 OpenCode：`批量删除 → 模型测试 → 获取模型 → 添加模型`；行内是 `设为自动审批模型 / 设为默认（主模型）/ 编辑 / 复制 / 删除`，支持拖拽排序与多选批量删除。需要长期显示的主信息只有显示名、(上游模型 ID)、`上下文限制` 与「当前主模型」标记；行操作按 `ModelItem` 既有 hover-reveal（`styles.hoverAction`）隐藏，避免高密度列表被按钮占满。
- 模型行的身份是 `codexCatalogRowKey(item)`＝`(model, displayName)`，不是上游 model id：同一个上游模型可以用不同菜单显示名重复出现。**展示用的 `(id)` 必须是上游 `item.model`**，把 rowKey 当展示 id 会渲染出粘连文本（rowKey 内含 `\u0000` 分隔符）。行操作、批量选择与拖拽都以 rowKey 为键。
- 「设为默认（主模型）」写的是 `config.toml` 的默认 `model`，不是模型目录顺序；「设为自动审批模型」写 provider 级 `settingsConfig.autoReviewModelOverride`（每次只设一个，卡片顶部显示当前值并提供清除）。两者都不冲突：目录本身只生成 `model_catalog_json`。
- 主模型的默认思考档位和 `model` 走同一个指针：只要本次操作让目录行成为/继续作为主模型，就把该行的 `defaultReasoningLevel` 投影进 `config.toml` 的顶层 `model_reasoning_effort`（由 `resolveCodexDefaultReasoningEffort` + `buildCodexSettingsConfig({ reasoningEffort })` 完成）。该行没有声明默认档位时回落到 `CODEX_FALLBACK_REASONING_EFFORT`（当前为 `xhigh`），不能用空值清掉；只有主模型 id 在目录里完全找不到时才保持 `model_reasoning_effort` 原值不动。编辑主模型行的默认档位、删除/批量删除/连通性移除导致默认模型回落到新行、以及首次采用目录第一项时都按同一规则处理；与主模型无关的目录编辑不得改写它。
- 模型目录的持久化统一走 `CodexPage.persistProviderCatalog` → `buildCodexSettingsConfig` → `utils/codexProviderCatalogSave.ts` 的 `saveCodexProviderCatalogWithGatewayReengage`。Codex 是 direct → single → failover → **aggregate** 四态，必须在 restore → save 之后回放 aggregate（`aggregateConfig`），不能照抄只支持到 failover 的 Grok helper。保存后要刷新 favorite provider 快照与托盘。
- Aggregate 保存重放前的拟议模型集必须与后端 catalog 判据一致：有效的 `modelCatalog.models[].model` 加 TOML 顶层 `model`；只有没有有效顶层 `model` 时才以 auto-review override 作为默认模型 fallback。不得把 `[chat].model` 纳入；损坏条目、非字符串或空 `model` 忽略。任一选中站点（正在编辑的 provider 除外）无法解析时，必须在 `restoreDirect`/保存前 fail closed。
- `CodexModelFormModal` 里「默认档位必须属于已勾选档位」的清理只能挂在 `reasoningLevels` Select 的 `onChange` 上，不能写成依赖 `reasoningLevels` 的 `useEffect`：打开弹窗时回填 effect 与校验 effect 在同一轮 commit 里执行，校验 effect 的闭包仍持有打开前的空 `reasoningLevels`，会把刚回填的 `defaultReasoningLevel` 立刻清成自动（已实测复现）。Grok 弹窗的 `reasoningEffort` 有同一竞态，已用同样方式修复。
- `persistProviderCatalog` 只在必要时改动 `config.toml` 的默认模型：重命名了默认行、删除了默认行、或本来没有默认模型时才写；其它模型编辑必须原样保留当前默认 `model`。删除/批量删除默认行时回落到目录第一项，目录清空则清掉默认模型。
- 「获取模型」也移到卡片，复用共享 `FetchModelsModal`（`priorityOwnedBy={['openai']}`），合并语义仍走 `importModelsIntoCatalog`：按 `orderedModelIds` 对齐顺序、只有用户明确勾选才清理、保留同一上游模型的不同菜单别名与自定义字段。发现 SDK 由 provider 存储的 API 格式推导（`anthropic_messages → @ai-sdk/anthropic`、`gemini_native → @ai-sdk/google`、其它 → `@ai-sdk/openai`）；这只是列表探测，不改写 Gateway 推理协议或已保存 Base URL。
- 新增/编辑模型走独立弹窗 `CodexModelFormModal`，字段映射 1:1 到 `CodexCatalogModel`：上游模型 ID、显示名、上下文窗口、思考档位 + 默认档位、速度等级、输入/输出模态；「选择预设模型」按渠道 SDK 分组展示（主分组 + 其他 SDK），`fillCodexCatalogModelFromPreset` 负责补齐显示名、上下文窗口、输入/输出模态与档位。预设入口只有在父层传入 `presetNpmType` 时才渲染，Codex 页必须用 `getCodexProviderSdkType(provider)`（由 provider 存储的 API 格式推导）传入；漏传会让整条「选择预设模型」链接消失，不是样式问题。**图片输入不再暴露为可编辑项**：默认就是自动（不写 `supportsImage`），只有存储里已有的显式值必须原样往返，因此弹窗用 `getFieldsValue(true)` 读值，不能让未渲染字段被丢掉。
- 内置渠道 endpoint 的目录播种仍发生在表单里选择渠道时（`setCodexCatalogModels(endpoint 目录)`）；表单保存继续通过 `getFinalSettingsConfig` 携带当前 `catalogModels` 与 `autoReviewModelOverride`，所以只改渠道字段时不会丢目录。不要用 `form.setFieldValue('modelCatalog', ...)` 伪造保存。
- `modelCatalog.models` 不是只给模型下拉用的三字段列表。`supportsImage`、`vision`、`attachment`、`modalities` 这类能力字段会被 Gateway runtime 用来判断 text-only/vision 行为，前端解析和保存规范化时必须保留显式 boolean（尤其是 `false`）和 `modalities.input/output`，不能只写回 `model/displayName/contextWindow`。
- 连通性测试（卡片头部与模型列表工具栏共用同一入口）覆盖「`config.toml` 默认模型 ∪ 目录全部上游 model id」，由 `buildCodexConnectivityModelIds` 计算；测试失败后可移除选中模型（`ProviderConnectivityTestModal` 的 `removableModelIds` + `onRemoveModels`），移除同样要回落默认模型并保留用户未删除的选择。
- “导入模型映射”复用共享 `FetchModelsModal`，按 `orderedModelIds` 对齐已有及新增映射的展示顺序；本次接口未返回的行保持相对顺序垫底。已存在判断、合并及移除必须统一对 model id 去首尾空格，但不能改写大小写；保留同一请求模型的不同菜单别名及用户自定义字段。移除只在用户明确勾选清理时执行，不能因上游模型列表波动隐式删除。Codex 通过可选的 `priorityOwnedBy={['openai']}` 置顶 openai，共享组件默认无厂商偏好。
- 导入与手动输入模型共用 `fillCodexCatalogModelFromPreset`：以模型 ID 精确匹配预设，补齐空的菜单显示名、上下文窗口、输入/输出模态、思考档位和默认档位。模态只保留 Codex 支持的 `text/image/audio`（preset 里的 `pdf/video` 等会被丢弃），已存在的显式 `modalities` 不覆盖。档位优先读取预设 variants 的 OpenAI `reasoningEffort` / Anthropic `effort` / Gemini `thinkingConfig.thinkingLevel`，仅保留 Codex 支持的档位；旧预设只声明 `reasoning=true` 时沿用手动表单的 `low/high/max` 默认。默认优先 high，且必须经 `pickCodexImplicitDefaultReasoningLevel` 兜底：`persistent` 已在 canonical 档位列表，但它是「持续工作模式」而非更深的档位，未显式设默认时不能因排在最后被当成最高档（只有全是 `persistent` 才选它）。三处档位白名单必须同步：前端 `utils/codexCatalogModels.ts` 的 `CODEX_REASONING_LEVELS`、后端 `tauri/src/coding/codex/commands.rs` 的 `CODEX_REASONING_LEVEL_DESCRIPTIONS`、插件 `tauri/src/plugins/cli_integration.rs` 的档位列表；漏一处就会静默丢掉 `persistent`。新导入行无预设名称时可用 API 名称；已有映射不补写空字段或覆盖自定义值。预设没有声明速度等级，不应据模型名称自动启用 Fast/Ultrafast；保存后重新读取必须保留已有 `serviceTiers`。
- 内置渠道的模型目录只在选择渠道时初始化；保存必须直接使用已校验的当前默认模型和 `codexCatalogModels`，不得在提交尾部重新覆盖为 endpoint 预设，也不能把用户清空的映射恢复回来。“获取模型”和“导入模型映射”都按表单当前生效的 API 格式选择发现 SDK/原生模式；这只是模型列表探测，不改写 Gateway 的推理协议或已保存 Base URL。
- Codex 的 `settingsConfig.modelCatalog` 由 `useCodexConfigState` 的 `codexCatalogModels` 状态持久化，不是普通 Form 字段。内置 endpoint 提供 `modelCatalog` 时，应同步该 hook 状态；不要用 `form.setFieldValue('modelCatalog', ...)` 伪造保存。
- Codex 的“模型名称”与“模型映射”是两份独立数据：前者是 `config.toml` 的当前默认 `model`，后者只生成 `model_catalog_json`。不得用映射第一项填充、覆盖或兜底模型名称；保存时应基于已校验的表单快照直接构建 `settingsConfig`，不要先异步 `setState` 再立即读取 hook 闭包。
- `modelCatalog.models` 不是只给模型下拉用的三字段列表。`supportsImage`、`vision`、`attachment`、`modalities` 这类能力字段会被 Gateway runtime 用来判断 text-only/vision 行为，前端解析和保存规范化时必须保留显式 boolean（尤其是 `false`）和 `modalities.input/output`，不能只写回 `model/displayName/contextWindow`。
- 「自动审批模型」仍是 provider 级单值（`settingsConfig.autoReviewModelOverride`），但 UI 已移到卡片的模型列表：每行可「设为自动审批模型」（同样是 hover 才显示），列表内容区顶部以 10px 辅助文字显示当前值并提供「清除自动审批模型」链接。后端 apply 时默认投影到 catalog 全部 entry；若默认 model 不在目录中会自动补入，确保 Codex 能读到 override。不提供应用范围选项。
- Codex 内置 Anthropic/Claude 协议 endpoint 如果没有显式 `modelCatalog`，添加供应商时应从同一渠道的 Claude endpoint 角色模型派生初始模型映射；如果 endpoint 自带 `modelCatalog`，仍以 endpoint 自身目录为准。派生逻辑只用于补齐添加表单的初始值，不能改变 Base URL 可编辑和保存用户当前输入值的语义。
- Gateway 现在是 direct → single → failover → aggregate 四态，模式判断只走 `shared/gateway/providerProtocol.ts`。single 入口在已应用 provider 卡片的“网关代理”按钮；single/failover/aggregate 接管期间必须锁定其他第三方 provider 的“应用”入口，**官方订阅卡片例外**：它改为可点击的“应用”，由后端原子执行恢复直连并切回官方登录（`switchProxyGatewayPrimaryProvider('codex', officialProvider.id)`），成功后仍要触发 daemon 提示。failover 时卡片额外显示 P0/P1 优先级，切 P0 必须先恢复直连。provider 列表折叠标题行里的接管状态胶囊和聚合模式入口是 `GatewayFailoverButton` + `GatewayAggregateButton`，两者必须共用 `shared/gateway/gatewayStatusChip.module.less` 的 chip 样式，聚合入口只在接管生效时出现，聚合生效时用主色 chip 表示当前模式。
- 前端不要假设 Codex prompt 文件名永远是 `AGENTS.md`。展示路径、删除已应用 prompt 后的刷新和同步结果都以后端返回/事件为准。
- 插件页的全部启用/全部禁用只作用于“已安装”Tab 中当前 runtime 的已安装插件，不作用于市场可安装列表；全部启用需要允许后端同时开启 plugins feature，成功后仍按现有规则提示用户重启 Codex。
- 市场添加入口与 Grok/Claude 对齐：marketplaces Tab 工具栏与空态各有“添加”按钮，打开带文本输入框的 Modal。输入框接受 git 仓库 URL / GitHub `owner/repo` 简写 / `marketplace.json` 直链 / 本地目录；“选择目录”按钮把本地目录回填到输入框（不直接提交）。提交统一走 `addCodexPluginWorkspaceRoot({ path })`，由后端识别源类型并下载/克隆；失败时 Modal 保持打开（`marketplace-add-failed`）。不要为本地目录再加单独的直选入口，避免重复。
- 历史同步入口放在会话管理区域标题栏右侧，不属于 provider 卡片或已应用 provider 菜单；同步和恢复都是高影响本地写操作，必须使用后端返回的来源、统计、备份路径和锁等待信息展示结果，恢复最新备份必须强确认。历史同步默认只修复 provider 路由，不应在 UI 文案中承诺会同步或改写 model。
- 历史同步弹窗按后端 `providerBreakdown` 展示可勾选分组，**不允许**再提供“把所有不匹配会话一把改掉”的入口。默认勾选、空选择判定、跨上游风险判定集中在纯决策模块 `utils/codexHistorySyncSelection.ts`（**只能 type import**，供 node 单测直接加载）：默认只勾 `ai_toolbox_legacy`；`official` / `other` 必须用户显式勾选，并在弹窗内和二次确认框中提示“迁移后继续对话会把历史上下文发往当前上游，加密推理内容可能无法解密”；`current` 分组不可勾；`missing` 用独立布尔项。未勾选任何分组时禁用「开始同步」，同步请求必须携带 `sourceProviders` + `includeMissingProvider`。
- 会话管理标题栏的「同步历史会话」用 `Badge` + `Tooltip` 提示旧版遗留会话：页面挂载 / 切回 / 来源变化 / 同步完成时调用 `getCodexHistoryLegacyHint`，后端是单次 500ms **只查数据库**的探测（不扫描会话文件，`sessionFileCount` 恒为 0）；Tooltip 只展示 `threadCount` 与 `providerIds`（`legacyHintTooltip` 使用 `{{threads}}` / `{{providers}}`），不要再展示“0 个文件”。前端必须捕获所有错误并静默清空提示（绝不弹错），并用请求序号防止迟到响应覆盖新状态。点击仍打开同一个 `CodexHistorySyncModal`，由默认勾选完成遗留项预选，不要额外自动改写历史。
- 无项目对话残留清理（`CodexScratchResidueModal`，issue #400）的入口与历史同步并列放在会话管理标题栏 `extra`（同一组 `size="small"` + 显式 `fontSize: 12`，因为 antd 6 small 默认 14px，且该组高度决定面板搜索栏的 `top: 48px`）。弹窗直接复用会话面板当前的 `sourceMode`（本机/WSL/全部），不另做来源切换；列表分组为工作目录 / 信任配置 / 空日期目录，行内展示完整路径与文件数，含 git 仓库的目录只展示不可勾选（后端会拒绝）。`unavailable`、`scanComplete=false` 都是"停用清理"状态而不是错误弹窗，清理前用 `modal.confirm` 二次确认，清理后重新扫描并把逐项失败/跳过留在弹窗内。**跨两个清理入口共用的决策只有两条**，都放在 `shared/sessionManager/codexCleanupPolicy.ts`（`isRemovableWorkspace`、`describeCleanupReport` + `reportCleanupOutcome`），两侧都必须调用而不是各写一份：目录能不能删的口径一旦分叉，就会出现"删除确认弹窗愿意删、残留弹窗默认勾选/不勾选"不一致；结果文案的优先级（failure > skip > success）同理。两个入口各自的**清单形状与默认勾选**仍分开：删除确认弹窗的行与默认值在 `shared/sessionManager/codexCleanupOptions.ts`（按 preview 的 workspace 聚合），残留弹窗的分组与默认值在 `codex/utils/codexScratchResidueSelection.ts`（按 rows/组），因为两者数据结构不同。该 policy 模块**只能有 type import**，且被 Codex 页引用时必须用相对路径（`../../shared/sessionManager/codexCleanupPolicy`）：`codexScratchResidueSelection` 会被 node 单测直接加载，而测试用的 loader 只解析相对说明符，`@/` 的值导入会在运行时解析失败。
- “统一 Codex 会话历史”入口属于 Codex 更多选项，不属于手动历史同步弹窗；开关行应沿用 SidebarSettingsModal 的左右布局，说明文字放在 Switch 下方。开启确认里“迁入现有官方会话历史”默认不勾，关闭确认里只有存在当前 Codex root 的迁移账本时才提供按账本恢复；Gateway 接管期间前端应禁用开关并提示先恢复直连。
- “切换第三方时保留官方登录”同样在更多选项里，但语义不同：它会影响当前已应用渠道的 live 投影，不能只写 settings store。前端必须走 `setCodexPreserveOfficialAuthOnSwitch` → 后端 `set_codex_preserve_official_auth_on_switch`，由后端重投影（未接管直接 apply；Gateway 下 restore → apply → re-engage）。不要前端自己 `saveSettings` 或拼 Gateway 开关顺序。
- “同步模型列表到 Paseo”开关默认关闭，状态存 `AppSettings.sync_codex_models_to_paseo`。切换必须调用 `setSyncCodexModelsToPaseo`（后端 `set_codex_paseo_model_sync_enabled`），由后端持久化并在开启时立即同步当前已应用渠道到本机 Paseo；返回的 `syncWarning` 用 `shared/paseoSyncWarning.ts` 映射到 `common.paseoSync.warning*` 文案。不要前端自己写 Paseo 配置文件。
- `requires_openai_auth` 由后端投影完全托管，前端**不得再默认注入**该行（issue #394）：默认模板（`useCodexConfigState` 的 `DEFAULT_CONFIG_TOML`）、`ensureCodexCustomProviderConfig`、它的字符串兜底模板、以及 All API Hub 导入模板都已移除。用户在供应商表单里用「requires_openai_auth」三态 `Select`（`settingsConfig.requiresOpenaiAuthMode` = `auto`/`keep`/`strip`，默认 `auto`）表达意图：`auto` **不写键**（absent 即 auto），只对 custom 生效，official 一律归一化为 auto。全局「切换第三方时保留官方登录」开启时该 Select **仍可选**，只把 `help` 换成 warning 文案（`requiresOpenaiAuthPreserveHint`）说明此时「自动」会移除该字段、需要账号能力（`/fast`、语音等）就选「始终写入 true」。**不要**写成 `disabled`：上游 `provider_uses_first_party_auth_path` 要求 `experimental_bearer_token.is_none()`，两个字段并存时凭据仍是 bearer 令牌、不存在 401，置灰会挡住 issue #394 这类「中转支持 OpenAI 鉴权令牌 + 要保留官方登录」的合法组合。优先级是 official > 显式 mode > preserve > 自动规则（后端 `project_codex_auth_to_runtime_config_with_mode`）。透传点必须**同步齐全**（漏任一处即静默丢回 auto，最容易漏的是每次模型目录编辑都会走的 `persistProviderCatalog`）：`buildCodexSettingsConfig`（含 `BuildCodexSettingsConfigInput`、`web/types/codex.ts` 的 `CodexSettingsConfig`）、`useCodexConfigState` 的 `parseInitialCodexState` / `CodexSettingsConfigSnapshot` / `resetFromSettingsConfig` / `getFinalSettingsConfig` / `resetCodexConfig`、`CodexPage.persistProviderCatalog`、以及两条 legacy 重建分支。
- 渠道级辅助模型（`settingsConfig.auxiliaryModels`，issue #455）是 provider 存储的用户意图，三态：缺键 = 自动、`{mode:"main"}` = 跟随渠道默认模型（`config.toml` 的 `model`/`[chat].model`）、`{mode:"model",model}` = 指定上游模型 ID。不要写 `mode:"auto"`，也不要把默认模型名快照进 `main`。所有 settingsConfig 重建点（`buildCodexSettingsConfig`、`CodexPage.persistProviderCatalog`、后端 `extract_provider_settings_for_storage`）必须原样透传；模型目录编辑、复制、导入都不能丢。原生 `[memories]` 的 `extract_model` / `consolidation_model` 仍只存在 `config.toml` 文本里，表单用 `utils/codexMemoriesModels.ts` 定向增删行、不重建 TOML；清空 = Codex 默认，不是跟随主模型；内联表、点号键、多行字符串和非法 TOML 禁用结构化编辑。网关只对 Codex 路由分类并改写模型；WebSocket 首期只记录 `route_applied=false`，不要声称已生效。表单里的「辅助模型」区块必须复用 `shared/providerConfig/ProviderConfigCollapse`，并包在 `wrapperCol={span:24}` 的 `Form.Item` 里，与计费/请求头等区块的卡片、图标、标题字号和间距保持一致；不要用 antd 原生 `Collapse ghost`。
- 记忆管理（`CodexMemoriesPanel`，issue #296）挂在 Codex 页 sidebar 第 5 分区（`codex-memories`），默认折叠（`memoriesListCollapsed` 受控，对齐 plugins 分区模式）；侧边栏导航点击该分区时必须展开。UI 形态对齐会话管理：本机/WSL 来源切换（复用 `sessionManager.sourceMode.*` 文案）、相对路径面包屑导航、左侧紧凑表格 + 右侧详情分栏。
- memories 来源切换后 `currentDir`、选中文件和批量选择必须整体重置；本机来源不可用时禁用本机选项并自动落到 WSL，必须同时更新真实 `sourceMode` 与 remembered mode，不能只从当前列表派生 effective mode，否则 WSL 读取失败清空列表时会反复切回本机并重试。异步列表仅允许当前来源/目录的最新请求更新结果，旧写操作回调不得发起跨上下文刷新；保存、重命名、删除的回显还需核对当前文件，避免旧结果覆盖新选择。手动切换来源立即使旧请求失效，同来源根目录的重复点击不得取消正在加载的请求；WSL 选项只显示 "WSL"，不带 distro 名。
- `list` 响应的 `unavailable=true` 表示请求来源在本机不存在：列表区显示“来源不可用”空态并禁用新建/打开/删除/清空入口，来源切换仍可用；不要把该状态当成加载失败弹错误。页面级 `refreshToken` 变化只刷新列表，不得重置用户的目录导航与选中状态。
- `MEMORY.md`、`memory_summary.md`、`raw_memories.md`、`rollout_summaries/*` 的详情区要显示“Codex 会自动重建”辅助提示（10px tertiary 文字）；空态必须区分“目录为空”（表格内 Empty）和“未选中文件”（详情区 Empty）两种。
- 编辑保存走 `write_codex_memory_file`：.md 预览用共享 `MarkdownPreview`，编辑统一用 `MarkdownEditor`（自带编辑/预览切换），非 .md 只读预览用 `PlainTextEditor`。文件大小/字符数显示在详情头部，不要弹窗编辑。
- 新建记忆文件必须传 `createNew: true`，由后端拒绝重名，不能复用默认覆盖保存；加载失败时来源能力尚未知，允许用户切换来源重试，不得把错误状态当成两个来源都不存在。

## 跨模块依赖

- 供应商卡片的「CLI 启动」放在 `inlineActions`（列表卡片；官方卡片只显示启动、不显示连通性，`__local__` 不显示）；卡片视图对齐 Claude：格子把 `launchAction` 传给共享 `ProviderCompactCard` 的 footer（与网关/应用同一行动作栏），详情侧栏把它放进 `primaryActions`。点击先弹目录选择，取消不启动。是否附加全权限由「更多选项」的 `codex.settings.cliLaunchFullAccess` 开关控制，存 `AppSettings.codex_cli_launch_full_access`；终端偏好复用 `AppSettings.preferred_terminal`。这是旁路启动，不改 `is_applied`，也不触发 daemon 提示（没有改写 live 配置）。

- 应用渠道 / 切换供应商后的「有进程持有旧配置」提示（issue #443）：Codex 在 app-server 启动时把 `config.toml` / `auth.json` 读进内存后一直持有，外部改写不生效。持有者有两类：CLI 后台 daemon，以及 **ChatGPT 桌面客户端**（自带 app-server；Windows/macOS/Linux 三平台都有）。**所有会改写 Codex 运行时配置的入口都必须调用 `useCodexDaemonNotice().notifyIfDaemonHoldsStaleConfig()`**（当前覆盖 7 处：`CodexPage` 的直连应用与官方账号应用，`CodexProviderCard` 的开启代理 / 应用并代理 / 恢复直连 / 网关内换渠道 / 网关中切回官方），未来新增入口漏接就会退化成 #443。判定与文案分两层：纯决策 `utils/codexDaemonNotice.ts`（`shouldPromptCodexDaemonRestart` + `describeCodexDaemonHolders`，可被 node 单测直接加载，**只能 type import**，不要在这里引 `@/services` 的值），UI 在 `hooks/useCodexDaemonNotice.tsx`。**文案必须按 `holders` 分流**：只有 daemon 用 `staleTitle`/`staleDescription` + 按钮「重启后台服务」；只有桌面客户端用 `staleTitleDesktop`/`staleDescriptionDesktop` + 按钮/确认文案「重启 ChatGPT 客户端」（`restartDesktopApp`）、成功提示 `desktopAppRestarted`。客户端没有 CLI 退出入口，所以后端做的是**结束进程 → 轮询到真正退出 → 重新拉起**（Windows 用 AUMID `shell:AppsFolder\OpenAI.Codex_2p2nqsd0c76g0!App`，macOS 用 `open -b com.openai.codex`，Linux 用 `setsid chatgpt`），前端不需要让用户手动重开，但确认弹窗仍要点明重启会中断客户端内正在进行的对话。两者都有用 `staleDescriptionBoth`。所有重启都走 `modal.confirm` 二次确认。探测失败（`getCodexDaemonStatus` 抛错）必须静默：应用本身成功了，不能把探测故障变成应用失败。**不要改用 `~/.codex/app-server-daemon/daemon.pid` 判断**——实测 pid 文件会残留而进程早已退出。
- 「更多选项」里的 `codex_daemon_restart_mode` 决定上述提示的**行为**（`prompt` 提示 / `auto` 自动重启 / `off` 都不做，默认 `prompt` 即保持旧行为）。判据统一在纯函数 `resolveCodexDaemonRestartAction(status, mode)`：**模式只在「有持有者」时才起作用**，`off` 仍必须先探测再静默返回，`auto` 在探测失败（`null`）时同样不能动手——探测没答复不等于有进程要重启。**新增模式时必须同步三处**：本文件的 `CodexDaemonRestartMode`、后端 `adapter.rs` 的 `get_codex_daemon_restart_mode` 白名单（未知值回落 `prompt`，否则设置会「看起来被记住了却无效」）、以及 `set_codex_daemon_restart_mode` 命令的入参校验（非法值必须报错而不是静默落库）。`auto` 失败要弹 error 而不是吞掉：用户选了跳过确认，但更不能让他以为新配置已生效。
- 依赖共享 `RootDirectoryModal` / `useRootDirectoryConfig`。
- 页面头部用共享 `CodingPageHeader`（`web/features/coding/shared/CodingPageHeader.tsx`），是本组件的首个消费方（2026-10-06 迁移）。文案一律走 `common.*`，没有 per-CLI 覆盖 prop（迁移时 `codex.*` 那批头部 key 已被 prune）。改头部结构时改组件，不要改回页面内联。
- 供应商列表区用共享 `ProviderListSection`（`shared/ProviderListSection.tsx`），是本组件的试点 1（2026-10-06 迁移）。Gateway 的两个胶囊（Failover + Aggregate）走 `headerExtra`；`codex.pageWarning` 比 claudecode 多一句"需重启 Codex"，这正是 hint 由调用方传而非组件硬编码的原因。
- 卡片用 `shared/providerCardVariants/CodexStyleCard`（2026-10-07 迁移），本模块只负责把 `settings_config` 映射成 `ProviderCardVariantProps`。端点/模型 Tag/masked key/备注走 `metaEntries`，连通性走 `inlineActions` 的 `InlineConnectivityButton`，官方账号折叠区走 `footer`，网关五个按钮走 `actions.gatewayActions`。映射层不得自己 `useSortable` / 自己渲染 `<Card>` / 自己写 `ManagementCheckbox`——`pnpm run test:provider-card-layout` 守护这条。
- 模型列表经 `modelSection` 转给 `CodexStyleCard`，后者再传给 `ModelListSection`（本组件的试点 2）。**Codex 的 `rowKeyOf` 不能从 display 反推**：catalog 行标识是 `model + displayName`，而 `display.name` 在无 displayName 时回退成上游 id，重建键会错位。`rowKeyByDisplay` 这个 `Map<display 对象, rowKey>` 是唯一正确来源，改模型行相关逻辑时不要绕过它。自动审批行与行级「设为自动审批模型」分别走 `modelSection.aboveList` 与 `modelSection.renderModelExtraActions`。转发本身由共享 `providerCardVariants/ProviderModelSection` 完成（Codex / OpenCode / 卡片视图侧栏共用），本模块只提供 `modelSection` 这份数据。
- 卡片布局（issue #399 的第二种呈现）已接入（2026-10-12）：`CodexProviderCard` 收 `viewMode`，`'card'` 分支渲染共享 `ProviderCompactCard`，侧栏**内容**交给它的 `detail`（抽屉本身是共享卡片的，本模块不再 import `Drawer` / `ProviderDetailPanel`）；`CodexPage` 用 `useProviderListViewPrefs('codex')` 读写偏好，列表容器换成 `ProviderCardGrid`，`SortableContext` 用 `rectSortingStrategy` + `restrictToWindowEdges`。**格子只陈述一件事**：普通 provider 是主模型（`主模型: gpt-5 (high)`，没有模型名就不出这一行），**官方渠道是「当前登录: <账号>」**（共享 key `common.officialAccount.currentLogin`，值取该账号在自己那行的 label——三家同源；取值顺序＝**应用的账号 → 否则磁盘上那份登录（`auth.json` 对应的本地行）→ 否则「未登录」**，见下条），**模型目录整块搬进侧栏**（官方/`__local__` 行本就没有目录），官方账号块也跟着进侧栏——卡片视图里官方卡片没有 `footer` 可挂它是必然的。第二行与侧栏内容都从**同一份** `providerState` / `actions` 算出来，两种布局不许各算一份。
- **官方格子的「当前登录」行在任何状态下都说话**（2026-10-14 用户报「为什么没有显示当前的账号」后定稿）：取值是 `officialAccountRows.find(isApplied) ?? officialAccountRows.find(isVirtual)`，两者都没有时明写 `common.officialAccount.currentLoginNone`（未登录），不再留空。**留空的第二行读起来是坏卡片，不是「无话可说」**——那行的位置无论说不说都被共享卡片占着（`.bodyWithAction`）。整行仍在 `showOfficialRuntimeState` 门控之内：网关代理/接管时 `auth.json` 装的是网关的凭据，那两行都不是本渠道的当前登录，于是和任何闲置渠道一样说「未登录」。**用户当时那台机器上两家都不是坏的**：Codex 应用的是 AxonHub（`codex_provider.is_applied=1`）、官方渠道闲置，`auth.json` 里那份 user@example.com 的官方登录已过期但仍被后端当作本地行列出（截图上的 `(2)` = 1 保存 + 1 本地）——格子沉默是因为规则只在「官方渠道真的在跑」时说话。
- 侧栏里的模型目录仍是**能用的管理器**（批量删除 / 模型测试 / 获取模型 / 添加模型），因为渲染的是同一个 `ProviderModelSection`；`ProviderDetailPanel` 是共享外壳，Codex 只提供 `sections`（连接信息 / 模型配置 / 目录 / 官方账号 / 备注）。**「模型配置」用的是 `codex.model.mappingTitle`（模型配置）而不是 `common.model.title`（模型列表）**：后者正是目录区自己的标题，一个侧栏里出现两个「模型列表」会把「一个绑定」读成「一份清单」。
- 依赖后端 `codex::commands` 和共享 favorite provider、All API Hub 组件、以及共享 `ImportFromCcSwitchModal`（CC Switch 只读导入；无 db 不显示按钮；Codex TOML 经白名单重建后写入）。
- 间接受 `settings/` 和 `runtime_location` 的 WSL Direct 语义影响，但页面本身只显示 path info。

## 典型变更场景（按需）

- 改根目录逻辑时：
  同时检查页面顶部 path info、modal 回填、历史同步目标和保存后 reload。
- 改 provider 删除/导入时：
  同时检查冲突处理、favorite provider 兜底和 tray refresh。
- 改会影响 live 投影的更多选项开关时：
  走专用后端命令重投影当前已应用渠道，不要只写 settings；参考「保留官方登录」。

## 最小验证

- 至少验证：修改根目录后页面重新读取到新的路径来源。
- 至少验证：导入同源 provider 冲突时有明确覆盖/副本分支。
- 改卡片布局或侧栏时，跑 `pnpm run test:codex-card-view`（真 Chromium 挂真实 `CodexPage`，81 项断言）：切换并落库、格子只有主模型、目录/账号块进侧栏、格子内拖拽回写、切回列表后目录仍在、官方格子的「当前登录」在三态下分别说什么（应用的账号 / **磁盘上那份登录与一份没在用的保存账号并存**——这是用户报缺陷时那台机器的真实形状，格子必须报「在用」的那份 / 两者都没有 → 未登录）。
- 模型目录改动运行 `pnpm test` 与 `pnpm exec tsc --noEmit`。`web/test/features/coding/codex/utils/codexCatalogModelRows.test.ts` 覆盖行身份、upsert/删除/排序、弹窗表单值往返、图片能力三态与连通性 model id 并集；`codexProviderCatalogSave.test.ts` 覆盖 single/failover/aggregate 的回放顺序。模型目录的浏览器检查是 `pnpm test:codex-model-import`：它直接挂载共享 `FetchModelsModal`（`CodexFetchedModelsModalFixture.jsx`，29 项断言），覆盖协议/SDK → `fetch_provider_models` 请求（含 Google native 的版本段与 `?key=`）、失败刷新保留旧列表、跨搜索保留勾选、清理需显式勾选、关闭弹窗后的迟到响应不得覆盖新结果。**2026-10-19 起它不再经过表单**（表单内映射 UI 已移除，旧夹具 `CodexModelImportFixture.jsx` 因失去入口而失效）；卡片工具栏本身由 `pnpm test:codex-card-view` 验证。
- 若本机存在 `~/.cc-switch/cc-switch.db`，Codex 页应出现「从 CC Switch 导入」；导入后带 `sourceProviderId=ccs:codex:...`、默认未应用；MCP-only 空壳不应进入列表。
- 改历史同步 UI 时，至少验证会话管理标题栏入口、来源切换、本机/WSL 状态弹窗、供应商分组表格的默认勾选/当前项不可勾/跨上游警告、空选择禁用同步、同步确认、恢复最新备份强确认、Session Manager 刷新触发，以及遗留会话 Badge 的静默探测与同步后消失。纯决策改动跑 `node --import ./scripts/register-node-ts-extension-loader.mjs --test web/test/features/coding/codex/utils/codexHistorySyncSelection.test.ts`。
- 改残留清理时，至少验证：标题栏两个入口都有 12px 字号且不换行、弹窗在三种来源下的空态/不可用态/停用态、含文件的工作目录默认不勾选、含 git 的目录不可勾选、二次确认后才执行、清理后有重扫结果；纯决策改动跑 `node --import ./scripts/register-node-ts-extension-loader.mjs --test web/test/features/coding/codex/utils/codexScratchResidueSelection.test.ts`。
- 改「保留官方登录」开关时，至少验证：切换后不必再手动应用渠道；store 仅在后端成功后更新；失败不误翻转 UI。
- 改统一会话历史 UI 时，至少验证开启/关闭确认弹窗、迁移/恢复结果提示、Gateway 接管禁用态和 settings store 刷新。
- 改 requires_openai_auth 三态或它的 settingsConfig 透传时，至少验证：表单选 keep/strip 保存后重新打开能回显；改一次模型目录（增删/排序）后 mode 不被重置回 auto；开启「保留官方登录」时控件仍可选、`help` 换成 warning 文案。跑 `pnpm test` 与 `pnpm exec tsc --noEmit`。
- 改「透传推理强度」开关时，至少验证：只在自定义渠道 + `openai_chat` 时显示（官方/内置 profile/其它协议隐藏）；默认打开；保存自定义 Chat provider 后重开回显，切到内置渠道后 meta 不再带该键。跑 `node --import ./scripts/register-node-ts-extension-loader.mjs --test web/test/features/coding/codex/utils/codexReasoningPassthrough.test.ts`；后端回归 `cargo test custom_chat_provider_preserve_reasoning_effort_opt_in_controls_effort`。
- 改辅助模型或原生记忆模型时，至少验证：辅助「指定模型」和原生记忆模型输入框与「模型名称」共用 `modelOptions`，既可下拉选择同一渠道已知模型、也可手输任意上游模型 ID；三态开关保存后重新打开能回显；`model → main → auto` 切换后存储里不残留旧 `model` 字段；空 `auxiliaryModels` 整体消失；渠道没有默认模型时 `main` 保存被阻止；改一次模型目录后 `auxiliaryModels` 与 `[memories]` 都不丢；清空原生记忆输入框只删对应键、保留 `[memories]` 其它键和注释。跑 `node --import ./scripts/register-node-ts-extension-loader.mjs --test web/test/features/coding/codex/utils/codexMemoriesModels.test.ts web/test/features/coding/codex/utils/codexSettingsConfig.test.ts`、`pnpm test`、`pnpm exec tsc --noEmit`、`pnpm i18n:check`、`cargo test --lib`。
