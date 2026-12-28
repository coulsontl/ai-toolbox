# AGENTS.md - AI Toolbox Development Guide

This document provides essential information for AI coding agents working on this project.

## Communication Language

与用户的所有对话必须使用**中文**，包括问题澄清、方案说明、进度反馈和结果总结。代码注释和 commit message 仍使用英文。

## Module Documentation

主要功能模块可以在自身目录下放置 `AGENTS.md`，用于记录该模块的 `Source of Truth`、设计决策、关键流程、易错点和最小验证。修改模块代码前，如果目标目录或更近的父目录存在模块级 `AGENTS.md`，必须先阅读。

### Hard Rules

1. 修改任何模块目录下的文件前，若该模块目录或更近的父目录存在 `AGENTS.md`，必须先读，再设计或实现。
2. 当一次改动引入新的非显而易见设计决策、修复未来高概率复发的问题、或重构跨文件关键流程时，应在同一任务内同步更新对应模块的 `AGENTS.md`。
3. 根 `AGENTS.md` 只保留全局规则。模块专属内容应下沉到对应模块目录下的 `AGENTS.md`。
4. 模块级 `AGENTS.md` 只写高价值信息：`Source of Truth`、`Why`、`关键流程`、`Gotchas`、`最小验证`。不要写文件清单、类型定义、API 清单、数据库字段表、或可被代码直接证明的事实。
5. 当根与模块 `AGENTS.md` 冲突时，以作用域更近、语义更具体的文档为准。
6. 新增模块级 `AGENTS.md` 时，需在本节索引中同一任务内补上入口。
7. 模块级 `AGENTS.md` 建设处于迁移期时，根 `AGENTS.md` 中已有的高价值信息只能补充重组，不能因为下沉而删弱；确认模块文档已完整覆盖前，不要移除根中的对应规则。
8. 后续开发中，只要遇到值得长期沉淀的知识、用户反复强调的约束、或已经复发/高风险复发的坑点，必须在同一任务内及时写回对应模块的 `AGENTS.md`，不能等“下次再整理”。
9. 如果某条经验已经上升为跨模块通用规则、全局架构约束、或多个模块都会反复踩到的铁律，应同步写回根 `AGENTS.md`，而不是只埋在单个模块文档里。
10. 数据库相关经验默认按全局规则处理，优先写回根 `AGENTS.md`；只有某条数据库约束严格局限于单一模块时，才在对应模块 `AGENTS.md` 补充模块特有语义。
11. 仓库内用于给 agent 阅读的模块文档 `AGENTS.md` 不是应用运行时资源；本地开发 watcher 和类似热重载链路应尽量忽略它们，避免把文档编辑误当成代码改动。
12. 不要把上一条误用到产品运行时 prompt 文件上。当前仓库里的 OpenCode / Codex 运行时 prompt 文件名就是 `AGENTS.md`，Claude Code 运行时 prompt 文件名是 `CLAUDE.md`；它们属于真实业务数据，备份、恢复、WSL/SSH 同步和页面交互都依赖这些文件，不能按“仅 agent 文档”排除。
13. 修改 `web/**` 中任何可见 UI、样式、布局、组件视觉、交互密度、空态、图标、颜色、字号、间距或弹窗表单前，必须先完整阅读根目录 `DESIGN.md`。没有读取 `DESIGN.md` 就不得设计方案、不得写前端 UI 代码、不得声称遵循项目设计系统。
14. 新增或修改 CLI 供应商卡片时，必须使用 `web/features/coding/shared/providerCardVariants/` 中已固定的三种样式之一，不得再新建 per-CLI 卡片布局。**「卡片视图」（`shared/providerCardView/`）不是第四种样式**：三种样式按 provider 模型形状选型（语义差异），卡片视图按用户选的显示密度切换（呈现差异），映射层把同一份 `providerCardState` / `actions` 喂给两者。选型依据是该 CLI 的 provider 模型形状（是否有模型目录、是否有单一 active provider），不是个人偏好；三种样式的适用条件写在 `providerCardVariants/index.ts` 的表里。共享卡片的通用改动（间距、按钮、拖拽、选中态）改在变体组件内，一处生效于所有使用该样式的 CLI；只在某个 CLI 卡片里改这些会让样式重新分叉。**本规则由 `scripts/verify-provider-card-layout.mjs`（`pnpm run test:provider-card-layout`）机械守护**：每个 `*ProviderCard.tsx` 都不得自己 `useSortable` / 自己渲染 `<Card>` / 自己写 `ManagementCheckbox`；`PENDING_MIGRATION` 已于 2026-10-20 清空（最后三家 claudedesktop / geminicli / grok 迁完），此后新出现的未迁移文件直接报错。
15. **`aitoolbox` CLI / Control API zero-duplicate-flow iron law.** `tauri/src/control_api/` and `cli/` are adapters, never a second implementation. Do not re-implement config parsing/writing (JSON/JSONC/TOML/YAML, merge vs replace, secret preservation), provider create/update/apply or model add/delete/set-default semantics, gateway takeover orchestration (restore → write → re-engage, aggregate replay), self-loop/base-URL checks, provider-family channel hashing, or credential storage/IO there. Call the existing backend Service or Tauri command instead. If the only complete implementation currently lives in the frontend, first sink it into Rust and expose it from both sides (for example `proxy_gateway::provider_switch::{apply_or_switch_provider, with_gateway_reattach, begin_provider_write, finish_provider_write}`), then let both the desktop page and the control API call that one path. Never feed a redacted DTO (`***` placeholders) into an internal business function; redaction belongs at the response boundary only, and raw credentials are read from the source of truth inside the backend. Any new or changed control-plane command must update the built-in `ai-toolbox` Skill (`tauri/resources/builtin_skills/ai-toolbox/`) in the same change, and the change must pass `pnpm run test:control-api-reuse` plus the route contract tests (`cargo test --lib control_api`). **This rule is mechanically guarded by `scripts/verify-control-api-reuse.mjs`**: it forbids direct file writes in control-plane files (except the PATH installer and discovery writer), forbids TOML/YAML parsing or merging inside `tauri/src/control_api/` outside the response-boundary redactor, forbids bypassing `provider_switch` for the six gateway-managed CLIs, forbids duplicate family-hash/SHA-256 implementations, and fails when `cli/src/args.rs` and the built-in Skill disagree in either direction. Real-app behavior is part of the contract: every new or changed `aitoolbox` command must also pass the Live E2E SOP in `tauri/src/control_api/AGENTS.md` against a running debug app, using the built-in Skill. Unit tests alone cannot prove approval prompts, takeover re-engagement, backups, or config side effects.
16. **弹窗内禁止使用 Ant Design `<Alert>`。** 所有弹窗文件（`*Modal*.tsx` / `*Dialog*.tsx` / `modals/**`）、其他组件中 `<Modal>...</Modal>` 内联区域以及被弹窗直接挂载的子组件，均不得使用 antd `<Alert>`（其带 `description` 形态图标与内边距过大，破坏工作台紧凑密度），一律使用自绘紧凑提示条 `web/components/common/InlineNotice`。**本规则由 `scripts/verify-modal-alert.mjs`（`pnpm run test:modal-alert`，已纳入 `pnpm test`）机械守护**，新增任何弹窗内 antd `<Alert>` 都会直接报错。
17. **插件能力变更必须同步内置 Skill。** 凡新增、修改或移除插件体系能力（插件类型、`package.json` 清单字段、权限、`window.aiToolbox` Bridge API、宿主能力或工作台交互），必须在同一任务内同步更新内置 `ai-toolbox` Skill（`tauri/resources/builtin_skills/ai-toolbox/SKILL.md` 与 `tauri/resources/builtin_skills/ai-toolbox/references/plugins.md`），确保用户与 Agent 看到的开发/使用文档与后端实际能力一致。只改 Rust / 前端而不同步 Skill 视为任务未完成。**本规则由 `scripts/verify-builtin-skill-sync.mjs`（`pnpm run test:builtin-skill-sync`，已纳入 `pnpm test`）机械守护**：它从源码动态提取 `/v1/plugins/` 保留命名空间与全部定时任务端点、`window.aiToolbox` 扩展命名空间方法、插件权限 scope、`fields[].type` 与 `TaskRunner` 枚举，逐项校验 `references/control-cli.md` §5 与 `references/plugins.md` §8/§8.8 的文档覆盖；脚本内置正反自测，漏更任一项都会非零退出。
18. **弹窗尺寸常量与表单间距统一基线。** 标准供应商表单与主要设置弹窗宽度统一引用 `web/components/common/modalLayout.ts` 的 `STANDARD_FORM_MODAL_WIDTH`（`min(920px, 92vw)`），只读配置预览弹窗统一引用 `web/components/common/configPreviewLayout.ts` 常量并开启 `centered`，不得在各弹窗散落硬编码像素宽度或 `calc(75vh - …)` 高度。全局 `ConfigProvider`（`web/app/providers.tsx`）已配置 `Form.itemMarginBottom = 14`，`web/App.css` 已配置 `.ant-form-item-extra` / `.ant-form-item-explain-error` 与弹窗表单末项清零，业务弹窗不要再重复写 `.ant-form-item` 基础行距。`<Form.Item>` 的静态辅助说明一律使用 `extra`，禁止使用不带 `validateStatus` 的 `help`（antd 会动态注入负边距把说明贴死在下一行，且会屏蔽 `rules` 必填校验报错）。**本规则由 `scripts/verify-form-modal-layout.mjs`（`pnpm run test:form-modal-layout`，已纳入 `pnpm test`）机械守护**：扫描 `web/features/coding/**` 下的 `*ProviderFormModal.tsx` / `*ProviderModal.tsx` / `*ModelFormModal.tsx` / `*ModelModal.tsx` 与共享 `web/components/common/ModelFormModal/index.tsx`（豁免项以脚本内注释为准），校验每个受管弹窗只声明一种布局、同一家族（provider 横向 / model 纵排 `MODEL_FORM_LAYOUT`）内布局一致、非横向布局不得带 `labelCol` / `wrapperCol`、成对字段必须共处 `MODEL_FORM_PAIR_STYLE` / `MODEL_FORM_TRIPLE_STYLE` 网格、禁止不带 `validateStatus` 的静态 `help=`，并要求供应商弹窗引用 `STANDARD_FORM_MODAL_WIDTH`。该脚本**不扫描**其它弹窗（模型定价、配置路径、备份设置、隐私规则等），这些弹窗仍必须人工遵守本规则与 `DESIGN.md` 的尺寸常量。
19. **共享基础控件与主题常量单一事实源。** 所有业务页面与功能模块的 UI 组件统一从 `@/ui` 导入，禁止直接 `from 'antd'` / `from 'antd/...'`；缺少能力时在 `web/ui/` 内扩展，不要绕过网关。所有新增或修改的 `web/**` 可见 UI 必须按 `DESIGN.md` 的「新增/修改 UI 必选组件决策表」选型：紧凑工具条 / 卡片操作优先 `AppButton` / `AppIconButton`，独立受控设置项开关用 `AppSwitch`，工具条 / 列表过滤 / 弹层搜索用 `AppSearchInput`，会被外部 `form.setFieldsValue` 回写的表单字段用 `ImeSafeInput` / `ImeSafeAutoComplete`，分段切换只用 `web/components/common/SegmentedTabs`（全仓禁止引入 antd `<Segmented>`；`ManagementSegmented` 仅为管理页兼容薄包装），弹窗内提示条只用 `InlineNotice`（禁止 antd `<Alert>`）。颜色、字体栈与圆角必须消费 `web/App.css` + `web/styles/themeTokens.ts` 定义的 `var(--color-*)` / `var(--ant-*)` / `var(--font-sans)` / `var(--font-mono)` 变量，禁止硬编码单一亮/暗色、局部等宽或无衬线字体栈，也禁止使用未定义变量（如 `--color-text`、`--font-family-mono`）。**本规则由 `scripts/verify-design-system.mjs`（`pnpm run test:design-system`，已纳入 `pnpm test` 与 `.husky/pre-commit` 的 `web/` 条件检查）机械守护**：禁止 `web/**` 样式中的裸 `#hex` 颜色与裸 `font-family`、截断文本的 `line-height: 1`、未定义变量与 antd v5 失效选择器、`<Input.Search` / `Segmented` / 手写 segmented 类名、新增独立 `<Switch>`（同时检查 `antd` 与 `@/ui` 两个来源，基线只减不增），校验通用配置 / 提示词 / 配置预览弹窗使用共享宽度常量或 `Modal` 的 `preset` 并开启居中，并通过规则 8 校验 `@/ui` 单一出口：仅 `web/ui/**`、`web/styles/themeTokens.ts`、`web/app/providers.tsx`、`web/app/RecoveryApp.tsx`、`web/features/auth/PanelAuthGate.tsx` 与 `web/components/common/**` 为永久允许直接导入 `antd` 的边界，其余业务层与布局层统一通过 `@/ui` 导入（0 直接导入 `antd`）；`scripts/legacy-antd-imports-baseline.json` 已清零为 `[]`，规则 8 永久 0 容忍，不得再向基线新增条目。

### Template

- `docs/module-agents-template.md`：模块级 `AGENTS.md` 模板。新增模块文档时先复制，再删除不适用小节。

### Index

| 模块目录 | 说明 |
|---------|------|
| `tauri/src/coding/` | Coding 域共享规则：runtime location、事件驱动托盘、WSL Direct、跨工具 CLI/路径语义 |
| `tauri/src/coding/deeplink/` | 供应商跨工具分享、通用连接适配、确认导入与原有保存链路 |
| `tauri/src/coding/auth_refresh/` | 官方账号 OAuth 共享调度：启动首次 + 周期 ensure_fresh（Grok/Codex/Gemini） |
| `tauri/src/coding/claude_code/` | Claude Code 后端配置、prompt、plugin、MCP 与 WSL 同步约束 |
| `tauri/src/coding/codex/` | Codex 后端配置、auth/config.toml、prompt、plugin 与 WSL 同步约束 |
| `tauri/src/coding/claude_desktop/` | Claude Desktop 3P profile 配置（deploymentMode+configLibrary+_meta）、Direct 应用、快照回滚与恢复官方；网关接管由 proxy_gateway 的 GatewayCliKey::ClaudeDesktop 驱动 |
| `tauri/src/coding/workbuddy_family/` | WorkBuddy 桌面版与 CodeBuddy Code 共用的引擎契约：`models.json` 形状与 `availableModels` 三态、渠道聚合、原子写与容错解析 |
| `tauri/src/coding/workbuddy/` | WorkBuddy 桌面版（`~/.workbuddy`）后端：配置根、`models.json` 渠道命令 |
| `tauri/src/coding/codebuddy/` | CodeBuddy Code CLI（`~/.codebuddy`）后端：配置根、共享 `models.json` 渠道、`CODEBUDDY.md` 预案、`settings.json` 只读、`.mcp.json` 优先级 |
| `tauri/src/coding/hermes/` | Hermes Agent 运行时 config.yaml 的 custom_providers/模型/MCP 可视化与同步 |
| `tauri/src/coding/grok/` | Grok CLI 后端 provider、config/auth、官方账号、prompt、plugin 与同步约束 |
| `tauri/src/coding/kimi/` | Kimi Code CLI 后端 provider、config/credentials、官方账号、prompt 与同步约束 |
| `tauri/src/coding/gemini_cli/` | Gemini CLI 后端配置、env/settings、prompt、usage、tray 与 WSL/SSH/备份同步约束 |
| `tauri/src/coding/mcp/` | MCP Server 后端存储、工具配置同步、导入导出与 WSL 联动 |
| `tauri/src/coding/open_code/` | OpenCode 后端配置文件、provider、prompt、tray 与 WSL 同步约束 |
| `tauri/src/coding/open_claw/` | OpenClaw 后端配置文件与 WSL 同步约束 |
| `tauri/src/coding/paseo/` | Paseo 模型列表同步：`agents.providers.claude.models` / `agents.providers.codex.models` 的构建、原子 patch、本机/WSL/SSH 写入与 daemon reload |
| `tauri/src/coding/oh_my_openagent/` | Oh My OpenAgent 后端配置、临时本地态、应用链路与 OpenCode WSL 联动 |
| `tauri/src/coding/oh_my_opencode_slim/` | Oh My OpenCode Slim 后端配置、临时本地态、应用链路与 OpenCode WSL 联动 |
| `tauri/src/coding/oh_my_pi/` | Oh My Pi 运行时根目录、models.yml provider、config.yml 设置、subagent 集中配置方案(agents/*.md)、Codex 原生订阅(agent.db 账号/切换/额度)与本地 MCP/Skills 路径边界 |
| `tauri/src/coding/omo_native/` | OmO Native 后端：`[native]` 块 JSONC 原地补丁、引擎 `models.json`/`auth.json` provider、全局提示词（`AGENTS.md`）与托盘方案切换 |
| `tauri/src/coding/proxy_gateway/` | 本机代理网关、CLI 接管 manifest、配置备份恢复与模型级健康/日志文件 |
| `tauri/src/coding/proxy_gateway/transformer/` | 网关协议转换独立模块：Anthropic/OpenAI Chat/OpenAI Responses/Gemini Native JSON 与 SSE 互转 |
| `tauri/src/coding/session_manager/` | 会话浏览、详情、重命名、导入导出与运行时路径解析 |
| `tauri/src/coding/skills/` | Skills 中央仓库、导入发现、同步、托盘和 WSL/SSH 相关链路 |
| `tauri/src/coding/tools/` | Skills/MCP 共用工具适配、检测与自定义工具存储 |
| `tauri/src/coding/wsl/` | WSL 同步配置、自动同步监听、WSL Direct 状态消费 |
| `tauri/src/coding/ssh/` | SSH 连接、文件映射、手动同步、MCP/Skills 远端同步 |
| `tauri/src/coding/zcode/` | ZCode provider 注册表（`v2/provider_config.json`）、官方账号快照切换与 OAuth 登录、全局提示词与托盘/会话接入 |
| `tauri/resources/` | 编译期嵌入的模型默认数据资源：`preset_models.json`/`models.dev.json` 的来源、顺序语义与缓存边界 |
| `web/features/coding/claudecode/` | Claude Code 前端页面、根目录配置、provider 与 prompt 交互 |
| `web/features/coding/claudedesktop/` | Claude Desktop 前端页面、provider/模型映射与通用配置交互（卡片与页头走共享 `ClaudeStyleCard` / `ProviderCompactCard` / `CodingPageHeader` / `ProviderListSection`） |
| `web/features/coding/dsh/` | DSH 前端页面、runtime 配置整份替换语义、凭证共享与删除计划、模型字段白名单 |
| `web/features/coding/hermes/` | Hermes 前端页面、custom_providers 与模型设置交互（复用 pi 样式） |
| `web/features/coding/shared/modelsJson/` | `models.json` 两个消费方（WorkBuddy 桌面 / CodeBuddy CLI）共用的渠道区块、卡片映射与模型弹窗；两侧页面只写自己的配置根与提示词部分（渠道无存储顺序，故无拖拽） |
| `web/features/coding/workbuddy/` | WorkBuddy 桌面版页面：配置根、渠道列表（OpenCode 样式） |
| `web/features/coding/codebuddy/` | CodeBuddy Code CLI 页面：配置根、渠道列表（OpenCode 样式）、`CODEBUDDY.md` 全局提示词、`settings.json` 只读预览 |
| `web/features/coding/pi/` | Pi 前端页面、provider/models、extensions 与导入映射 |
| `web/features/coding/oh_my_pi/` | Oh My Pi 前端页面、models.yml provider、Codex 订阅卡片（官方账号共享组件的 embedded 宿主）、subagent 方案与 OMP 语义诊断（复用 pi 样式） |
| `web/features/coding/omo_native/` | OmO Native 前端页面（供应商 / 内建渠道 / 扩展 / 全局提示词 / 其他配置（`omo.jsonc` / `settings.json`）/ 会话管理）、`models.json` provider 映射与插件版 OMO 的边界 |
| `web/features/coding/zcode/` | ZCode 前端页面、provider/模型、官方账号与 OAuth 登录、通用配置与导入 |
| `web/features/coding/shared/providerCardVariants/` | 三种固定供应商卡片样式（Claude/Codex/OpenCode）的单一实现，各 CLI 按 provider 模型形状选用；由 `scripts/verify-provider-card-layout.mjs` 守护。`ProviderModelSection` 是 `modelSection.*` → `ModelListSection` 的唯一映射（样式卡片与卡片视图侧栏共用） |
| `web/features/coding/shared/providerCardView/` | 紧凑卡片网格视图：同一批数据的另一种呈现密度（由布局偏好切换），不是第四种卡片样式；与三种样式共用 accent、「更多」菜单与底部两个主按钮的渲染函数。`ProviderDetailPanel` 是详情侧栏的共享外壳，内容（`sections`）由各 CLI 的映射层提供 |
| `web/features/coding/shared/officialAccounts/` | 官方账号区块（标题 → 说明 → 账号行：切换/保存/刷新/详情/删除）的单一实现。各 CLI 只写「自家账号记录 → `OfficialAccountRowView`」的映射，宿主由调用方挑（`embedded`＝供应商卡片内 / `standalone`＝自持卡片）；登录入口是插槽，不是开关。由 `scripts/verify-official-accounts-shared.mjs` 守护 |
| `web/features/coding/codex/` | Codex 前端页面、根目录配置、provider 与 prompt 交互 |
| `web/features/coding/grok/` | Grok CLI 前端页面、根目录配置、provider、官方账号、plugin、prompt 与 session 交互 |
| `web/features/coding/geminicli/` | Gemini CLI 前端页面、根目录配置、provider、prompt、usage 与 session 交互 |
| `web/features/coding/kimi/` | Kimi Code CLI 前端页面、根目录配置、provider、官方账号、prompt 与通用配置交互 |
| `web/features/coding/gateway/` | Gateway 前端页面、统计/明细/设置 Tab、顶部入口与 visibleTabs 可见性 |
| `web/features/coding/plugins/` | 插件中心前端工作台（已安装/渠道账号/市场注册/运行时日志）、顶栏入口、16 个内置 CLI 与动态 agent 的共享卡片扩展与网关门控 |
| `web/features/coding/image/` | Image 前端页面、工作台、渠道管理、历史与结果交互 |
| `web/features/coding/mcp/` | MCP 前端页面、服务器管理、导入流程与工具同步交互 |
| `web/features/coding/opencode/` | OpenCode 前端页面、配置路径、provider、prompt 与模型刷新交互 |
| `web/features/coding/openclaw/` | OpenClaw 前端页面、配置路径、provider 与配置文件交互 |
| `web/features/coding/shared/` | coding 共享前端语义：根目录弹窗、全局 prompt、favorite provider、会话面板、连通性测试 |
| `web/features/coding/skills/` | Skills 前端页面、中央仓库视角、分组展示与批量同步交互 |
| `web/features/shared/deepLink/` | `aitoolbox://` 深链接前端两侧：导入确认弹窗与分享链接生成（URL 格式事实源在后端 `deeplink/parser.rs`） |
| `web/features/settings/` | WSL/SSH 设置页、同步入口、moduleStatuses 消费和 UI 边界 |
| `web/components/common/` | 共享编辑器与基础交互组件的性能和正确性约束 |
| `web/ui/` | 业务 UI 统一出口 `@/ui`、`Modal` / `Tooltip` 默认封装、三层导出策略与直调 `antd` 边界 |
| `web/components/common/FieldHelp/` | 字段说明问号：纯字符串文案的分段/列表/粗体/行内代码解析与 Tooltip 渲染，供各 CLI 表单复用 |
| `tauri/src/db/` | SQLite JSONB 存储层：schema/迁移、读改写语义、change hook 与备份拷贝边界 |
| `tauri/src/host/` | 桌面/无头共用宿主抽象：运行时能力、无头 `AppHandle`/事件总线、文件加密凭据与 `async_runtime` 别名 |
| `tauri/crates/rpc-macros/` | 命令过程宏：桌面展开原生 Tauri 命令，headless 展开 `__rpc_*` JSON 桥接函数 |
| `tauri/crates/server/` | 无头 Docker/远程服务端 `ai-toolbox-server`：环境变量配置、面板认证、单端口/分端口监听、反向代理与优雅停机 |
| `tauri/src/settings/` | 应用设置存储、adapter 全量替换语义、CLI 路径覆盖与托盘联动 |
| `tauri/src/settings/backup/` | 备份恢复（本地/WebDAV/GitHub-Gitee 仓库）、可选加密、自动备份与恢复后续链路 |
| `tauri/src/plugins/` | Magpie 兼容插件宿主：SQLite v38 `plugin_entity`、多市场源注册、按需 Bun Provider 宿主、`rquickjs` 网关中间件与 16 个内置 CLI + 动态 agent CLI 集成桥接 |
| `tauri/src/plugins/antigravity_accounts/` | Antigravity App/CLI 共享官方账号驱动：`gemini:antigravity` 凭据库、OAuth PKCE 回调、Cloud Code 额度刷新与共享账号作用域 |
| `tauri/src/control_api/` | 本机 Agent 控制面：loopback HTTP、Bearer 鉴权、L0/L1/L2 授权弹窗、按 CLI 复用既有命令、凭据脱敏与 `aitoolbox` 安装 |
| `tauri/src/coding/image/` | Image 后端渠道配置、任务、资产落盘、图片 API 调用与备份联动 |

后续新增模块级 `AGENTS.md` 时，继续在此表追加，不在根文档其他位置零散登记。

## Local Control API / aitoolbox

- 控制面只监听 `127.0.0.1:0`，所有请求必须带随机 Bearer Token；`Host` / `Origin` 防护不得放宽。Token 只在私有发现文件和内存中，HTTP 响应、前端设置页、审批弹窗与日志都不得出现明文。
- 所有 `control_api_*` Tauri 命令必须走 `control_api::invoke_handler`（`#[inline(never)]`），不要合并进 `lib.rs` 根 `generate_handler!`；原因与 `plugins_*` 相同（Windows MSVC 1 MiB 主线程栈）。
- 写操作必须经过 `approve_write` 的 L1/L2 分级与 `ApprovalHub`；默认 `always_ask`。不要在路由层绕过授权，也不要放宽 gateway stop 的接管保护。
- 控制面不实现第二套 CLI 配置解析器：provider/model/config/prompt 操作必须调用既有 Tauri 命令（`app.state::<T>()`）。公开响应统一走 `redact`，PATCH 必须保留未传的 Key；TOML/YAML 中的 `***` 不得写回。
- `cli/` 中的 `aitoolbox` 是独立 crate，只通过发现文件 + HTTP 访问控制面；退出码 `0/2/3/4/5` 是 Agent 契约。

## Gateway 协议转换维护入口

Gateway 协议转换采用双文档维护：

- `docs/gateway-protocol-conversion.md` 是架构主文档，负责协议转换架构、统一 IR、SSE 生命周期、响应分类、runtime pipeline、side store、参考项目同步流程和 baseline commit。
- `docs/gateway-provider-compatibility.md` 是 provider/channel 兼容细节文档，负责通用兼容点、逐渠道入参/出参兼容、默认行为、开关、触发条件、源码位置和测试位置。

修改以下内容前，必须先完整阅读 `docs/gateway-protocol-conversion.md`，再阅读目标目录最近的模块级 `AGENTS.md` 和当前源码/测试：

- `tauri/src/coding/proxy_gateway/transformer/**` 的协议转换、统一 IR、JSON/SSE/error 语义；
- `tauri/src/coding/proxy_gateway/runtime/**` 的 source/target route、响应分类、pipeline、side store、failover 或 fixture；
- 协议直通/转换判定、参考项目同步、baseline 或吸收结论。

如果修改 provider profile、target protocol、body/header/path/auth、stream filter、rectifier、同协议直通兼容、Codex Chat reasoning、图片/多模态策略、prompt cache、default max tokens、xAI native Responses 或其它 provider/channel wire 兼容，还必须同时完整阅读 `docs/gateway-provider-compatibility.md`。

完成代码或测试修改后，必须在同一任务内按职责更新对应文档；跨架构和渠道边界的改动要同时更新两份文档。文档更新不能留到后续任务。文档与源码或测试冲突时，以当前源码和测试为最终事实源，并立即修正文档。

参考项目固定使用仓库根目录的相对兄弟路径，不得写死任何机器绝对路径：

- `../cc-switch`：渠道/provider 兼容边界补充参考；
- `../axonhub`：统一 IR、转换生命周期、SSE/Responses 终态和 pipeline 的主架构参考。

执行参考项目同步时，先读取架构主文档中的上一次 baseline commit，再检查同级目录是否存在。目录不存在时，按文档记录的远端地址和目标分支 clone 到同级目录；目录存在时先检查工作树，保留用户未提交改动，不得 reset、checkout 覆盖或清理无关文件。`git fetch` 只更新 remote-tracking ref，可以在工作树脏时执行；只有工作树干净且当前 checkout 分支就是文档指定目标分支时，才允许 fast-forward 到 remote-tracking ref。其它情况直接基于 fetch 后的 remote-tracking ref 分析，不能为了更新 baseline 改写用户工作树。只分析 `baseline..<remote-tracking-ref>` 的增量，并在吸收完成后把参考项目 commit、增量范围、吸收/不吸收结论、AI Toolbox 实现位置和回归测试位置写回架构主文档；如果吸收内容改变 provider/channel 兼容事实，还必须同步更新 `docs/gateway-provider-compatibility.md`。

协议直通只补充已证明的渠道/provider wire 兼容点；涉及协议转换时，先按文档确定 AxonHub 主架构和 AI Toolbox 当前职责边界，再吸收 cc-switch 的具体渠道兼容行为，不逐行搬运参考项目实现，也不把数据库、鉴权、URL、executor 或跨请求状态下沉到 transformer。

工具结果媒体属于协议转换边界时，必须保持“有媒体才改写、无媒体沿用旧表示”的不变量：Chat tool message 不能承载原生图片时，把识别出的图片移到同一工具批次之后的 synthetic user turn；Responses 使用 `input_image`，Anthropic 使用原生 `image` block，Gemini 按 2.x/3.x 支持的 `functionResponse` 形态输出。媒体识别和目标协议映射必须以架构主文档、当前源码和回归测试为准，不能只复制参考项目的 helper。

## OpenCode 代际判定

- 「本机 OpenCode 是 V1 还是 V2」由用户在 OpenCode 页面声明的迁移开关决定，状态源是当前配置路径旁的 `openvode_v1.<ext>`（`open_code::v2_migration::is_active`）。它同时决定**配置文件形态**（1.x 顶层 `provider` / `mcp.<name>` 对 2.x 的 `providers` / `mcp.servers`）、**会话存储**（`session` / `message` / `part` 对 `session_v2` / `session_message`）和 **MCP 文件同步**的写入位置。
- 升级过的 `opencode.db` 会两套表并存，所以不要因为 `session_v2` 表存在就自动切换会话模式，也不要在一种模式下改动另一套表；会话管理读哪一代只认这个开关（`session_manager/AGENTS.md`）。
- 唯一例外是 Gateway 的本地用量采集：它只有数据库文件、拿不到配置路径，按文件自身的 `session_v2` 表判定活跃库。这是刻意保留的第二条口径，两侧都不要为了“统一”改成对方的规则（`proxy_gateway/AGENTS.md`）。
- OpenCode 2.x 的会话导入/导出走 `opencode session export|import --standalone`（`--standalone` 起私有 server，避免与用户的共享后台服务抢固定端口；1.x 的 `export`/`import` 仍在顶层）。V2 模式下应用会把 1.x 格式的载荷升级成 2.x transfer schema；CLI 拒绝时失败信息会提示切换 V2 开关。

## Design System

- 根目录 `DESIGN.md` 是 AI Toolbox 的视觉设计系统 Source of Truth，给 AI coding agents 阅读，不是应用运行时资源。
- 任何前端 UI 相关任务都必须先读 `DESIGN.md`，再读目标模块 `AGENTS.md`，最后再设计或实现。只读模块 `AGENTS.md`、只看现有代码、或凭通用审美直接改 UI，都不合格。
- 如果无法读取 `DESIGN.md`，必须先停下来说明阻塞；不能继续设计 UI、不能写样式、不能用“保持现有风格”作为替代。
- `AGENTS.md` 负责工程规则、模块边界、行为语义和验证要求；`DESIGN.md` 负责视觉调性、设计 token、组件形态、布局密度和 Do / Don't。
- 当 `DESIGN.md` 与模块级 `AGENTS.md` 冲突时，以更具体的模块行为约束为准；颜色、密度、圆角、层级和组件视觉默认继续遵循 `DESIGN.md`。
- 本地开发 watcher、热重载、备份、恢复、WSL/SSH 同步和产品运行时 prompt 链路不要把根目录 `DESIGN.md` 当成业务数据处理。

### How To Use `DESIGN.md`

1. **读取顺序**：涉及 `web/**` 可见 UI 时，先完整阅读根目录 `DESIGN.md`，再阅读目标目录最近的模块级 `AGENTS.md`，最后阅读相关实现文件。
2. **方案阶段**：UI 方案必须显式映射到 `DESIGN.md` 中的调性、布局密度、颜色/token、字体层级、组件形态和 Do / Don't；不能只写“参考现有风格”。
3. **实现阶段**：颜色、边框、阴影、圆角、间距、状态色和主题适配优先使用 `DESIGN.md` 指向的 `web/App.css` CSS 变量、`web/styles/themeTokens.ts` 与 Ant Design token；不要在 feature 代码里新增一套局部视觉系统。
4. **冲突处理**：如果 `DESIGN.md` 与模块级 `AGENTS.md` 或现有业务语义冲突，先保留更具体的模块行为约束，并在结果说明中指出视觉规则如何取舍；不要静默覆盖模块语义。
5. **验收检查**：完成 UI 改动后，至少自查亮色、暗色、system theme、长文本、空态、加载态、hover/active/disabled/selected 状态，以及是否出现卡片套卡片、硬编码颜色或布局跳动。
6. **维护校验**：修改 `DESIGN.md` 本身时，必须运行 `pnpm design:lint`。该命令封装 Google `@google/design.md` CLI 的 `designmd lint DESIGN.md`，用于检查 DESIGN.md 格式、frontmatter token 和可被工具识别的设计规范问题。仅修改业务 UI 代码时不强制运行它，除非同时改了 `DESIGN.md`。

## Project Overview

AI Toolbox is a cross-platform desktop application built with:
- **Frontend**: React 19 + TypeScript 5 + Ant Design 6 + Vite 7
- **Backend**: Tauri 2.x + Rust
- **Database**: embedded SQLite JSONB (`SqliteDbState`) is the only primary store; the historical SurrealDB import code has been removed, and legacy SurrealDB-only backups are explicitly rejected on restore
- **Package Manager**: pnpm

## Directory Structure

```
ai-toolbox/
├── web/                    # Frontend source code
│   ├── app/                # App entry, routes, providers
│   ├── components/         # Shared components
│   ├── features/           # Feature modules
│   │   ├── coding/         # Coding tools (claudecode, codex, opencode, skills)
│   │   ├── daily/          # Daily notes
│   │   └── settings/       # App settings
│   ├── stores/             # Zustand state stores
│   ├── i18n/               # i18next localization
│   ├── constants/          # Module configurations
│   ├── hooks/              # Global hooks
│   ├── services/           # API services
│   └── types/              # Global type definitions
├── tauri/                  # Rust backend
│   ├── src/                # Rust source
│   │   ├── coding/         # Coding modules (claude_code, codex, open_code, skills)
│   │   ├── control_api/    # Local Agent Control API (loopback HTTP + approvals)
│   │   └── settings/       # Settings modules
│   └── Cargo.toml          # Rust dependencies
├── cli/                    # Standalone `aitoolbox` CLI (no Tauri dependency)
└── package.json            # Frontend dependencies
```

## Build & Development Commands

### Frontend (pnpm)

```bash
# Install dependencies
pnpm install

# Start development server (frontend only)
pnpm dev

# Build frontend for production
pnpm build

# Type check
pnpm tsc --noEmit

# Lint the agent-readable design system
pnpm design:lint
```

### Tauri (Full App)

```bash
# Start full app in development mode
pnpm tauri dev

# Build production app
pnpm tauri build
```

### Rust (Backend)

```bash
# Check Rust code
cd tauri && cargo check

# Build Rust in release mode
cd tauri && cargo build --release

# Format Rust code
cd tauri && cargo fmt

# Lint Rust code
cd tauri && cargo clippy
```

### Standalone CLI (`aitoolbox`)

```bash
# Build and test the loopback control-plane client
cd cli && cargo build --release
cd cli && cargo test --offline
```

### Testing

```bash
# Frontend tests
pnpm test

# Run single test file
node --test web/test/path/to/test.test.ts

# Rust tests
cd tauri && cargo test

# Run single Rust test
cd tauri && cargo test test_name

# Control API / plugin / aitoolbox focused suites
cd tauri && cargo test --lib control_api --jobs 2
cd tauri && cargo test --lib plugins:: --jobs 2
cd cli && cargo test --offline
```

### Test Execution Rules

- 对跨模块、跨层、会影响“保存/应用/同步/恢复/导入导出/配置落盘”的**大功能迭代**，不要只跑针对性测试；在交付前必须补跑当前仓库可用的全量测试集合。
- 当前仓库前端测试统一通过 `pnpm test` 执行；该脚本会先运行 `pnpm run design:lint` 与 `pnpm run test:scripts`，再运行各静态守卫（`test:web` / `test:form-modal-layout` / `test:provider-card-layout` / `test:css-module-classes` / `test:official-accounts-shared` / `test:modal-alert` / `test:control-api-reuse` / `test:builtin-skill-sync` / `test:headless-rpc-parity`），其中 `test:web` 会发现并运行 `web/test/**` 下的 `.test.ts` / `.spec.ts` / `.test.mjs` 文件。
- `node:test.run()` 会先发送各文件的 `test:summary`，不能用第一个 summary 决定整套测试成败。测试入口必须等事件流结束，并让任何 `test:fail` 设置非零退出码；用“首文件成功、后续文件失败”的子进程回归验证，避免本地和 CI 假通过。
- `run-web-tests.mjs` 结束时会按测试事件里的 `file` 字段校验每个发现的测试文件都产生过测试点。Node 22 + Windows 下实测出现过同一命令一次 543 个用例、一次 554 个且都 exit 0：某个测试文件被静默跳过但仍报全绿。这类守卫触发时是 runner/子进程调度问题，必须保留失败输出排查，不能靠重跑掩盖；不要移除该守卫或 `test:fail` 的退出码逻辑。
- 前端测试文件必须放在 `web/test/` 下，并镜像对应功能目录结构；不要把 `.test.ts` 文件继续与实现文件并排放在 `web/features/**`、`web/components/**` 等源码目录里。
  - 例如：`web/features/coding/opencode/components/foo.ts` 对应测试应放在 `web/test/features/coding/opencode/components/foo.test.ts`
- Rust 测试保持分层约定：
  - 依赖模块私有实现的单元测试，继续放在 `tauri/src/**` 的 `#[cfg(test)]` / `#[test]` 中
  - 面向公开行为或黑盒回归的集成测试，放在 `tauri/tests/**`，并按功能镜像组织目录与 fixtures
- Windows 上 Rust 集成测试二进制也需要 common-controls v6 manifest；`tauri/build.rs` 会给 test targets 注入该 manifest，避免 `tauri-plugin-dialog` / `TaskDialogIndirect` 在 `cargo test` 启动阶段弹出入口点错误。单元测试还会在 `cfg(test)` 下避免链接 dialog 插件本身。不要移除这两处处理，除非同时验证 `cargo test` 不再弹系统错误框。
- 当前仓库全量校验的最小集合是：
  - `pnpm test`
  - `cd tauri && cargo test`
  - `pnpm exec tsc --noEmit`
- 发版相关 GitHub Actions 仍必须跑同一套全量测试闸门；为缩短整体耗时，打包 job 可以与测试 job 并行，但发布收尾、更新元数据或对外宣布可用必须依赖测试与打包全部成功。
- GitHub Actions cache 有分支/tag 作用域隔离。不同 release tag 之间不能互相恢复缓存；发版 workflow 不要使用 Rust target cache，即使是 restore-only，也避免旧缓存恢复失败直接阻断打包。
- 如果本轮改动直接影响前端构建入口、路由、公共组件、i18n 资源、Vite/TS 配置，且成本可接受，还应额外跑：
  - `pnpm build`
- 如果全量测试中存在**与本轮改动无关的既有失败**，不要跳过不报；需要在结果总结里明确写出：
  - 跑了哪些命令
  - 哪些通过
  - 哪些失败
  - 失败是否为本轮新增
  - 失败定位到的文件或测试名
- 如果本轮只改一个非常局部的点，但用户明确要求“全量测试”或“完整验证”，仍然按上面的全量集合执行，而不是自行降级为 smoke test。
- macOS 本地全量 `cargo test` 有两个已知环境失败，不是代码回归：`tray::tests::skills_section_*` 会因 muda 要求 `Menu`/`MenuChild` 只能在主线程创建而 panic（CI/Linux 不受影响）；另外 `coding::codex::official_accounts::tests::browser_oauth_callback_rejects_invalid_state` 在全量高并行下偶发 flaky，单测重跑可通过。判断是否为既有失败时，用 `git worktree` 检出干净 HEAD 单跑同一测试对比，不要直接归因为本轮改动。
- 涉及真实 CLI 的 session 导入导出往返测试（如 opencode round trip）在 macOS 上会遇到 `/var` -> `/private/var` symlink realpath 差异；断言前必须用 `normalize_test_path` + `ai-toolbox-session-manager-` marker 对 `path`/`directory` 等临时目录字段做归一化，不能直接比较原始绝对路径。
- Windows 本地 `cargo test` 的 doctest 段偶发 `error[E0460]: found possibly newer version of crate 'windows'`（可伴随 `memory allocation of ... failed`、`failed to mmap ... os error 1455` / `页面文件太小`）：rustdoc 加载到损坏/半写状态的 rlib 元数据所致，常见诱因是 ① 并发构建写同一 target（其它 `cargo run`/`cargo build` 与测试共用 `tauri/target`）；② 本机或沙箱存在进程级 commit 配额时，默认高并行度的全量 `cargo test` 会让 rustdoc mmap 整个依赖图超限（物理内存再空闲也会报 1455）。自愈顺序：先 `cargo clean -p windows && cargo test --doc`（只重编 windows 相关产物，约 1-2 分钟）；若全量仍在 doctest 段复现 mmap/E0460，改用 `cargo test --jobs 2`（限并行后已验证稳定通过）或错开其它 cargo 构建进程。另一个 Windows 特有失败是 `failed to remove file target\debug\ai-toolbox.exe`：exe 被正在运行的进程锁定（如其它 `cargo run` 启动的应用）。cargo 的 `test` 系列命令（包括显式 `--test <name>` / `--lib --tests`）总会把 bin 纳入构建计划，lib 变更后 bin 必须重链，因此不能靠缩小 target 范围绕过；也不必杀掉用户正在使用的应用——Windows 允许重命名运行中的 exe，先 `mv target/debug/ai-toolbox.exe target/debug/ai-toolbox.exe.locked-by-running-app`（运行中进程的句柄仍指向旧文件，应用不受影响），cargo 即可重新链接出新 exe，全量测试照常执行；改名产物可在应用退出后删除。若全量 `cargo test` 仅 doctest 段失败而其余套件全过，应先按上述自愈流程处理，不要误判为本轮代码回归。还有一个 Windows lib 单元测试二进制的入口点失败：`exit code: 0xc0000139 (STATUS_ENTRYPOINT_NOT_FOUND)`，表现为测试二进制启动即崩、`dumpbin /imports` 显示静态导入与可用 baseline 完全一致、但 `RT_MANIFEST`（type 24）资源缺失 → common-controls v6 未激活 → 被链接进来的 `tauri-plugin-dialog` 的 `TaskDialogIndirect` 在 comctl32 v5 中无法解析。`tauri/build.rs` 的 `embed_windows_test_manifest` 本应经 `/MANIFEST:EMBED /MANIFESTINPUT:<OUT_DIR>/ai-toolbox-test.manifest` 注入该资源；全量 `cargo clean` 后的全新构建偶发不嵌入、而增量构建稳定嵌入（manifest 文件与 `cargo:rustc-link-arg-tests` 参数均存在却仍不嵌入，疑似 MSVC `link.exe` 在全新链接时的 arg 顺序或本机安全软件干扰）。判别与自愈：用 `git worktree` 检出干净 HEAD 单跑同一 `cargo test --lib` 对比——若 baseline 通过而本轮失败、且二进制确缺 `RT_MANIFEST`，先 `touch tauri/build.rs` 强制 build script 重跑、再增量 `cargo test --lib`（已验证通过）；不要把这种 fresh-build manifest 缺失误判为源码回归——影响测试二进制的 `#[cfg(not(test))]` 分支不参与测试编译，逻辑上不可能改变测试二进制链接图。
- 新增或修复高价值回归时，应优先补**最贴近用户路径**的自动化用例；不要只补实现细节测试而漏掉“表单提交 -> 持久化 -> 再读取”这类关键往返语义。

### Live Page Inspection (styles and runtime logic)

Styles and layout cannot be verified by reading source: CSS Modules hash class names, antd injects its CSS-in-JS at runtime, and the cascade decides what actually wins. Never ask the user to paste HTML/CSS, and do not build a throwaway test page — attach to the running app instead.

```bash
pnpm dev:debug                 # tauri dev with WebView2 CDP on 9223 (auto-increments if taken)
pnpm inspect <command> [args]  # from another terminal
```

- Commands: `wait`, `snapshot`, `rules`, `computed`, `vars`, `box`, `overlaps`, `a11y`, `diff`, `screenshot`, `console`, `eval`.
- `pnpm inspect rules <selector>` is the one to reach for first on a style bug: it returns the matched selectors **with source file and line**, which is how a hashed class (`_header_d1am0_38`) maps back to `styles.module.less:38`. Read the file at that location; do not infer the cascade by hand.
- Distinguish the two failure shapes before investigating: an empty `#root` **that never fills** means React failed to mount (check `console` for a `TypeError`); a non-empty `#root` with wrong visuals is a style/layout problem (`rules` / `box` / `overlaps`).
- **A cold start legitimately takes ~14s and is not a blank screen.** Measured on this repo: window opens at 1s on `about:blank`, navigates at 5s, `#root` stays empty while Vite transforms 1500+ modules, renders at 14s. Never call `Page.navigate` or `Page.reload` during that window — it interrupts the webview's own first navigation and, if retried, turns a normal 14s load into a genuinely blank window (this shipped once). `scripts/dev-debug.mjs` therefore only injects the debug port and does not touch the page; observe passively with `pnpm inspect wait`.
- `CSS.enable` is expensive on this page (~1400 antd `<style>` nodes) and needs up to 120s on a cold run; do not enable the DOM/CSS domains for commands that only read computed styles.
- Do not hard-kill the dev process tree to restart it: the app can come back white. Stop it normally, or let `scripts/dev-debug.mjs` sweep on Ctrl+C.

#### Driving the live page (navigation, clicks, inputs)

`eval` is the only command that mutates state; `pnpm inspect` has no click/type subcommands. Everything below goes through `eval` and is written for this app's two quirks.

**Never navigate by assigning `location.hash`.** The app is a SPA whose routes come from React Router; `location.hash = '#/coding/codex'` changes the URL without mounting the route, so the page keeps rendering the old module and you debug the wrong screen. Click the real navigation control instead — the top tab bar holds them:

```bash
pnpm inspect eval "(async () => {
  const tab = [...document.querySelectorAll('.ant-tabs-tab')]
    .find(t => /Codex/.test(t.textContent));
  tab.click();
  await new Promise(r => setTimeout(r, 2000));   // route + data load
  return JSON.stringify({ path: location.pathname });
})()"
```

Tab labels are the module names (`OpenCode`, `Claude Code`, `Codex`, `DeepSeekdsh`, …), not route paths.

**Filter for visibility on every query — this is the one that silently wastes the most time.** `KeepAliveOutlet` keeps every visited page mounted and hides the inactive ones with `display: none`, and antd portals a modal's DOM somewhere else in the tree. So `document.querySelector('.ant-modal')` returns *a* modal, just not the visible one: you read another page's stale content, conclude a feature did not render, and start "fixing" working code. I hit exactly this twice on the Codex "More Options" modal (it kept returning OpenCode's copy) before filtering:

```bash
pnpm inspect eval "(() => {
  const visible = (el) => el && el.offsetParent !== null;   // display:none ancestors => null
  const modals = [...document.querySelectorAll('.ant-modal')].filter(visible);
  return JSON.stringify(modals.map(m => m.querySelector('.ant-modal-title')?.textContent.trim()));
})()"
```

Use `offsetParent` rather than reading `getComputedStyle` up the chain: it is one property, and it is null for anything under a `display: none` ancestor. Apply it to every list (`button`, `.ant-modal`, `.ant-select-dropdown`, …) before you pick from it.

**Identify targets by text, not by nth-child.** Class names are hashed and order shifts with state. Match on trimmed `textContent` (exact for buttons, a regex for tabs/options) and filter for visibility in the same pass:

```bash
pnpm inspect eval "(() => {
  const visible = (el) => el && el.offsetParent !== null;
  const btn = [...document.querySelectorAll('button')]
    .find(b => b.textContent.trim() === '更多选项' && visible(b));
  btn.click();
})()"
```

**antd `Select` needs `mousedown`, not `click`.** A bare `.click()` on the control leaves the dropdown shut. Dispatch `mousedown` on `.ant-select`, then read `.ant-select-item-option` from the *visible* `.ant-select-dropdown`:

```bash
pnpm inspect eval "(() => {
  const visible = (el) => el && el.offsetParent !== null;
  document.querySelector('.ant-select').dispatchEvent(
    new MouseEvent('mousedown', { bubbles: true }));
})()"
# then, in a second eval: click the visible .ant-select-item-option whose text matches
```

**React-controlled inputs need the native value setter.** Assigning `input.value = 'x'` updates the DOM but React never sees it, so state and UI silently disagree. Go through the prototype setter and dispatch `input`:

```bash
pnpm inspect eval "(() => {
  const input = document.querySelector('input');   // filter for visibility first
  const setValue = Object.getOwnPropertyDescriptor(
    window.HTMLInputElement.prototype, 'value').set;
  setValue.call(input, 'AxonHub');
  input.dispatchEvent(new Event('input', { bubbles: true }));
})()"
```

**Assert on the real state, not just the UI.** After driving a control, read what actually persisted — `window.__TAURI_INTERNALS__.invoke('<command>', …)` calls the same backend commands the UI does, so `get_settings` confirms a write landed rather than the control merely *looking* changed. That is how the stale-modal trap above was caught.

**Restore what you changed.** Driving the live app touches the user's real configuration. Put settings back and close what you opened before finishing; a debug session that leaves the app re-configured is worse than no verification.

## Code Style Guidelines

### TypeScript/React

#### Ant Design 6 Notes

- Ant Design 官方中文组件文档入口优先使用 `https://ant.design/components/<component>-cn`；本仓库当前可参考的新组件入口包括 `https://ant.design/components/border-beam-cn`。
- `BorderBeam` 是 Ant Design 6.4.0 起提供的装饰性边框流光组件，用于强调少量关键容器或高亮状态；不要用它替代普通卡片、表单、Modal section 或高密度列表里的常规 `border` 样式。
- 使用 `BorderBeam` 前必须先确认交互价值：如果只是普通信息分组，继续使用 `border: 1px solid var(--color-border)` 和现有 section/card 样式；如果用于长期动画效果，还要考虑 `prefers-reduced-motion` 或等效降级。
- `https://ant.design/components/_util-cn` 不是视觉组件页，主要记录公开 TypeScript 工具类型：`GetRef`、`GetProps`、`GetProp`。当需要抽取 antd 组件的 ref、props 或单个 prop 类型时，优先从 `antd` 导入这些类型，不要引用 `antd/es/**/_util` 内部路径，也不要手写重复类型。
- `ConfigProvider` 的全局配置入口在 `web/app/providers.tsx`：它通过 `web/styles/themeTokens.ts` 集中配置 `locale`、亮暗主题 `algorithm`、全局 `token` 以及 `Button / Form / Input / InputNumber / Select / Switch / Card / Descriptions / Table / Tag / Modal` 组件 token。新增全局 antd 配置时优先改 `themeTokens.ts`，业务页面不得另建第二层 `ConfigProvider` 覆写全局主题。
- `ConfigProvider` 的 `theme.components`、组件默认配置、`componentSize`、`variant`、`warning`、`getPopupContainer` 等能力只有在出现跨页面重复需求时才全局化；单个页面的视觉差异仍应局部处理，避免全局副作用。
- 静态 `Modal` / `message` / `notification` 默认拿不到 React context。当前仓库优先使用 `<App>` + `App.useApp()`；只有无法进入 React 组件树的静态调用，才考虑 `ConfigProvider.config({ holderRender })` 这类全局静态方法配置。

#### Imports Order
1. React and React-related imports
2. Third-party libraries (antd, react-router-dom, etc.)
3. Internal aliases (`@/...`)
4. Relative imports
5. Style imports (`.less`, `.css`)

```typescript
// Example
import React from 'react';
import { Layout, Tabs } from 'antd';
import { useNavigate } from 'react-router-dom';
import { useTranslation } from 'react-i18next';
import { MODULES } from '@/constants';
import { useAppStore } from '@/stores';
import styles from './styles.module.less';
```

#### Naming Conventions
- **Components**: PascalCase (`MainLayout.tsx`)
- **Hooks**: camelCase with `use` prefix (`useAppStore.ts`)
- **Stores**: camelCase with `Store` suffix (`appStore.ts`)
- **Services**: camelCase with `Service` suffix (`noteService.ts`)
- **Types/Interfaces**: PascalCase (`interface AppState {}`)
- **Constants**: SCREAMING_SNAKE_CASE for values, PascalCase for configs

#### Component Structure
```typescript
import React from 'react';

interface Props {
  // Props interface
}

const ComponentName: React.FC<Props> = ({ prop1, prop2 }) => {
  // Hooks first
  const { t } = useTranslation();
  const navigate = useNavigate();
  
  // State and derived values
  const [state, setState] = React.useState();
  
  // Effects
  React.useEffect(() => {}, []);
  
  // Handlers
  const handleClick = () => {};
  
  // Render
  return <div />;
};

export default ComponentName;
```

#### Zustand Stores

Use Zustand without persistence middleware - all data must go through the service layer to the backend database:

```typescript
interface SettingsState {
  settings: AppSettings | null;
  initSettings: () => Promise<void>;
  updateSettings: (settings: AppSettings) => Promise<void>;
}

export const useSettingsStore = create<SettingsState>()((set) => ({
  settings: null,

  initSettings: async () => {
    const settings = await getSettings(); // Call service API
    set({ settings });
  },

  updateSettings: async (newSettings) => {
    await saveSettings(newSettings); // Save to database
    set({ settings: newSettings });
  },
}));
```

**Never use persist middleware** - all persistent data must be stored in the backend database via Tauri commands.

#### Config File Saves

An editor that owns only part of a config file must never rebuild the whole file from a long-lived page's in-memory copy: the fields it hides are written by other surfaces (the MCP page, the tray, deep-link imports, backup restore), and those write the file directly. Re-read the file at save time and merge onto it with `pickConfigSaveBase()` (`web/features/coding/shared/configSaveBase.ts`), or send only the edited slice to a backend command that reads the file first. Merging onto a stale copy silently reverts another surface's write — that is issue #406 (OpenCode/OpenClaw "其他配置" blur saves dropping a freshly added MCP server). Same rule for the editor's own state: when another surface writes the file, refresh the page state (subscribe to its event) or the stale editor text will be saved back.

#### Path Aliases
Use `@/` for imports from `web/` directory:
```typescript
import { useAppStore } from '@/stores';
import { MODULES } from '@/constants';
```

### Rust

#### Naming Conventions
- **Functions/Methods**: snake_case
- **Structs/Enums**: PascalCase
- **Constants**: SCREAMING_SNAKE_CASE
- **Modules**: snake_case

#### Tauri Commands
```rust
#[tauri::command]
fn command_name(param: &str) -> Result<ReturnType, String> {
    // Implementation
    Ok(result)
}
```

#### Error Handling
- Use `thiserror` for custom errors
- Return `Result<T, String>` for Tauri commands
- Use `?` operator for error propagation
- Startup database compatibility errors must not fall through to `panic!`. When SQLite `user_version` is newer than `TARGET_SCHEMA_VERSION`, enter the DB-free recovery screen instead of trying to downgrade or crashing. Its native close button must exit, not hide to a tray that this startup branch never creates.
- `frontend-ready` 属于 `web/app/App.tsx` 的公共启动握手，必须覆盖正常和 recovery 两种分支，不依赖数据库初始化；Linux watchdog 遇到主动进入轻量模式应停止，不能把主动释放 WebView 当成白屏重启。
- Mini Browser 的嵌入页地址由后端 `EMBEDDED_URLS` 缓存提供：`open_window_infos` 对嵌入页故意不调用阻塞的 `webview.url()`，因此必须在 `on_page_load` 每次提交导航时更新缓存；只在 open/navigate 时写入会让页签地址、`lastUrl` 与会话恢复永远停在初始 URL。回归：`cargo test --lib mini_browser`。

#### Package-Managed Updates

- Scoop 安装识别必须同时支持默认 `scoop/apps` 布局和 `SCOOP` / `SCOOP_GLOBAL` 自定义根目录，按路径分隔边界匹配；此类安装既不下发内置安装器 payload，也不得通过 `install_update` 绕过检查执行 NSIS 升级。
- Linux 上 `dpkg` 托管的安装（`/usr/...` 且 `dpkg -S` 命中，即 `.deb` 安装）同样不下发内置安装器 payload，`install_update` 也必须拒绝（前端退回"打开下载页"）。这是结构性约束，不是保守策略：`latest.json` 的 `linux-x86_64` 只有 AppImage 一种 payload（`tauri-plugin-updater` 没有 deb 专用 target key），而插件按**运行中的可执行文件**而不是 payload 选择安装策略——`/usr` 下被 dpkg 托管的二进制会走它的 `install_deb` 分支，然后用 `InvalidUpdaterFormat` 拒掉这个 AppImage。即使另外发布 deb payload 也救不回来：`install_deb` 依赖 `pkexec` / `zenity` / `kdialog` 或交互式终端 `sudo` 提权，纯 GUI 会话（WSL 尤其）一个都没有。给 deb 用户的可行动作只有"重装新 .deb"或"改用 AppImage"。
- 自动更新失败的原因必须能被用户取回。`install_update` 的失败串要交给 `log`（target 归属 `ai_toolbox*`）并透传到 UI 弹窗；`setup_logging` 里 `WriteLogger` 的 `add_filter_allow_str("tauri_plugin_updater")` 是刻意的 allowlist 条目，改动日志配置时不要删掉它，否则插件侧的安装失败在日志文件里同样不可见，更新问题又会退化成只有一句"自动更新失败"的 issue（#383）。

#### Rolling Beta Update Channel

- Beta 发布走固定 tag `beta`（永远 prerelease，资产每轮覆盖）：`gh workflow run release.yml` 零输入即发滚动 beta，版本号 `<最新正式+1 patch>-beta.<YYMMDD><字母>`（北京时间，`.9` 逐段进位），由 `scripts/next-beta-version.mjs` 计算、`scripts/set-tauri-version.mjs` 构建前注入（版本号不进仓库，仓库 `tauri.conf.json` 永远只写正式版本）。YYMMDD 打头保证字典序=时间序，不要“优化”成 MMDD 或时间戳到秒的格式——semver 对字母数字标识符按 ASCII 比，跨月会判反。
- 客户端双通道（`update.rs`）：`receive_beta_updates` 开关开启后，check 并行拉正式与 beta 两份 `latest.json` 并 semver 取大者；安装前重新选通道并用 `updater_builder().endpoints([胜出通道])` 指定唯一 endpoint（插件 endpoint 是 failover 不是 newest-wins）。发布与填文案的完整流程见 skill `release-notes`（仓库内 `.agents/skills/release-notes`，由本机工具链提供；该目录不进仓库，新 clone 需自行准备）。
- **恢复屏必须能强制走 beta**：`receive_beta_updates` 存在 SQLite 里，而恢复屏的唯一成因正是 SQLite 打不开（`user_version` 过新），所以正常路径在该屏**永远判不到 beta**。如果只修 check，「已是最新」之后既无按钮、`install_update` 也会以 `No update available` 失败（安装前会重新选通道），而 `/releases/latest` 又排除预发布——三条出路全死。因此 `check_for_updates` / `install_update` 都带 `force_beta: Option<bool>`（Tauri 2 对缺失的 `Option` 参数返回 `None`，老调用方不受影响），由恢复屏「尝试 Beta 版」按钮显式置真，且该 flag 必须原样贯穿 retry 与 install。`force_beta` 下 beta 拉取失败要**返回错误**而不是降级成正式版候选，否则会把「没有别的可试」谎报成「已是最新」。回归：`web/test/app/recoveryBetaChannel.test.ts`。
- 同一时刻只允许一轮滚动 beta。`release.yml` 的 `concurrency` 使用 `cancel-in-progress: true`：新的手动派发会直接取消上一轮，不排队等待。被取消的轮次可能留下半套资产，但新一轮会复用同一个 draft、把 body 重置为 `Built from commit <sha>`，并在发布前按版本号清掉不属于本轮版本的旧资产；取消轮次的 `mark-beta-failed` 以 `!cancelled()` 跳过，避免把新一轮标成失败。手动派发前仍先查 `gh run list --workflow=release.yml`，若 `in_progress` 的 run 与 `origin/main` 是同一发布意图（同一 `head_sha`）则接管它，避免无意义地取消后重跑。
- 构建失败时 `assemble-latest-json` 整个 job 不会运行（`needs` 不满足），所以失败收尾是独立的 `mark-beta-failed` job：它把失败与 run 链接写回 release body 并保持 draft。draft 的资产 URL 对客户端返回 404，也就是“beta 静默停止更新”，因此失败轮必须留下可读的原因，不要把这段删掉。
- `scripts/next-beta-version.mjs` 里“读不到 beta release”和“GitHub API 失败”必须分开：前者返回 `null` 才会退回字母 `a`，后者必须抛错。把 API 失败也吞成 `null` 会在已有 `b` 之后重新算出 `a`，与已发布版本号撞车。
- `build` job 刻意不设 `timeout-minutes`：冷缓存下 Windows/macOS 打包可能远超常规耗时，超时会把正常的慢构建误杀成失败轮。`test`、`create-release`、`assemble-latest-json` 仍有超时，避免卡死占住 release。
- `aitoolbox` CLI 作为 Tauri `externalBin` sidecar 随安装包分发：先在 `Inject rolling beta version` 之后编译 `cli/`（保证 `aitoolbox --version` 与桌面版本一致），再按 `<triple>` 后缀放进 `tauri/binaries/`，并用 `--config` 合并只含 `bundle.externalBin` 的临时配置；仓库里的 `tauri.conf.json` 不静态写 `externalBin`，否则本地 `cargo test` / CI test job 会找不到 sidecar。**`--config` 必须用绝对路径**：tauri-action 按 `projectPath`（`tauri/`）解析相对路径，而 `pnpm tauri` 启动 CLI 时的 cwd 是仓库根（pnpm 会向上找到定义脚本的 `package.json`），相对路径无法同时满足两者。sidecar 在 Windows 安装目录、macOS `Contents/MacOS`、Linux `/usr/bin`（deb/rpm/AppImage）都与主程序同级，`find_cli_binary()` 直接命中。

#### HTTP / TLS Compatibility

- 后端发起 HTTPS 请求时，默认优先复用仓库里的全局 `http_client`，不要在业务模块里随手 new 一个默认 `reqwest::Client`。
- 当前仓库的全局 `http_client` 需要显式使用 `rustls` TLS 后端；不要回退到 Windows Schannel / native-tls 默认行为。
- 原因不是“风格统一”，而是实战兼容性：某些机器上 `reqwest + Schannel` 会在 TLS 建连阶段直接报 `SEC_E_NO_CREDENTIALS` / “安全包中没有可用的凭证”，表现为浏览器、Node、curl 正常，但 Rust `send()` 在真正发出业务请求前就失败。
- 如果新增特殊 HTTP client（自定义 timeout、禁压缩、直连、HTTP/1 only 等），也必须在同一 builder 链路里显式保留 `use_rustls_tls()`，不要只复制 timeout / proxy / compression 配置而漏掉 TLS 后端。
- `reqwest::ClientBuilder::timeout()` is a **total** timeout that covers the entire response body download. Never use it (or the default 30s `client()` / `client_with_timeout()`) for large or slow bodies such as the models.dev catalog; use `http_client::client_with_connect_and_read_timeout` (connect timeout + per-read idle timeout that resets on every read, no total timeout) instead.
- `reqwest` `Response::bytes()` / `.json()` report body read failures as `Kind::Decode`, whose `Display` is always the opaque `error decoding response body` and omits the underlying cause. User-facing errors must expand the `std::error::Error::source()` chain and distinguish "failed to read response body" from "failed to parse JSON".
- The backend `reqwest` build has `gzip`, `brotli`, `deflate`, and `zstd` auto-decoding enabled, so default clients transparently decode compressed responses. Clients that must forward raw compressed bodies/headers (gateway upstream/non-chat pass-through, image commands, plugins channel usage, plugin extension/sandbox fetch proxies, plugin manager/Bun downloads, the updater installer, and every `*_no_compression` helper) must keep using `*_no_compression` or explicit `.no_gzip().no_brotli().no_zstd().no_deflate()`; never use a default client for pass-through.

#### Linux AppImage WebView Compatibility

- 排查 Linux AppImage 卡顿时，以运行进程 `/proc/<pid>/maps` 中实际加载的 WebKitGTK / JavaScriptCore 路径和对应库版本为准；`pacman -Q webkit2gtk-4.1` 只说明宿主版本，AppImage 可能仍加载包内旧版本。渲染 workaround 的实际生效值优先看启动日志和 WebKit 子进程环境：主进程启动后通过 `set_var` 添加的变量不一定出现在 `/proc/<pid>/environ` 中，不能因为主进程中查不到就判定未设置。线程 CPU/I/O 异常与渲染兼容问题分别取证，不能仅凭进程总 CPU 或线程名认定具体业务函数。
- 新版 Fedora/Arch/CachyOS 等发行版上，AppImage 内置的 Wayland/EGL/GBM 相关库可能与宿主 Mesa/Wayland ABI 冲突，导致 WebKitGTK webview 白屏或 EGL 初始化崩溃；这不是前端资源缺失，也不应只靠升级 Tauri 来判断解决。
- AppImage + Wayland 的启动级兼容处理必须发生在 Tauri/WebKitGTK 初始化之前；优先用系统 `libwayland-client.so.0` 做一次性 `LD_PRELOAD` re-exec，再继续走 WebKitGTK GPU/DMABuf fallback level。
- 系统 `libwayland-client.so.0` 搜索路径必须覆盖常见 x86_64 和 aarch64 Debian/Ubuntu multiarch 路径，不能只写 `/usr/lib64` 或 x86_64 专用路径。
- 不要覆盖用户显式设置的 `LD_PRELOAD`，并且必须有 sentinel 环境变量防止重启循环；`AI_TOOLBOX_DISABLE_WAYLAND_WEBVIEW_WORKAROUND=1` 应禁用这类启动兼容处理。
- Linux 发版如果新增或调整 AppImage 兼容策略，应同时确认 release workflow 的 Linux 产物覆盖 Fedora 用户可安装的 `rpm`，而不是只发布 `deb` 和 `AppImage`。
- WebKitGTK 2.50+ 的 Skia 线程化渲染管线在 Wayland（尤其 AMD + KDE）上会引发滚动掉帧和「聚焦输入框冻结 UI」；应用版本对这类问题不可检测（界面能显示，watchdog 的 frontend-ready 超时/EGL 失败都不触发），只能靠预设级别规避（issue #301）。规避效果与 GPU 驱动强相关，呈分档态势：AMD 集显（Radeon 780M / radeonsi）下只有 `level 2` 即 `WEBKIT_DISABLE_GPU_PROCESS=1`（关 GPU 进程走软件合成）能消除冻结，`level 1 + WEBKIT_SKIA_GPU_PAINTING_THREADS=0` 干净环境仍卡死；Intel 集显（Iris Xe / iris）下 `level 0 + WEBKIT_SKIA_GPU_PAINTING_THREADS=0`（保留 GPU 进程、仅 Skia 单线程绘制）即可消除冻结且不牺牲 GPU 加速。即 `WEBKIT_SKIA_GPU_PAINTING_THREADS=0` 是有效的轻量规避，但仅对 Intel 路径完整修复，AMD 仍需 Level 2 兜底；固化时若按驱动分档（Intel 默认走 Skia 单线程、AMD 默认走 Level 2），可让 Intel 用户保留更流畅的 GPU 合成。同类先例：psysonic#342、tauri-apps/tauri#9088。
- 上述是历史环境的规避结论，不能据 GPU 品牌保证 Level 2 在任意构建都有效，也不能把级别越高视作越流畅。本机 Arch/KDE Wayland + AMD Phoenix + 1.2.1 AppImage（内置 WebKitGTK 2.50.4）的真实页面对照中，Level 1/2 的滚动 rAF 间隔约 239/251 ms，Level 0 约 16 ms，聚焦也未复现长停顿；因此调整默认级别前必须用实际安装包、同页面/视口、滚动与聚焦路径做对照。rAF 衡量回调间隔，不等于显示器实际呈现帧率；同时独立检查后台负载，不能用降级开关掩盖慢 SQL。
- 默认的兼容模式下，Release 构建的 Wayland 会话（所有安装方式）和 AppImage 仍以 min level 1（禁 DMABUF renderer）启动；本机显式选择性能模式后以 level 0 探索，白屏/EGL watchdog 仍可回退。WSLg 默认 level 4 与显式环境覆盖优先级不变。机器专属偏好由 `linux_webview.rs` 在 GTK/SQLite 初始化前读默认 bootstrap 根目录的 `linux_webview_rendering.json`，不进入数据库备份或 CLI 同步；失败级别同时绑定 app 版本和渲染模式，切换模式不会误用另一模式的历史降级。启动日志必须记录实际加载的 WebKitGTK 版本/库路径和生效开关。用户若在启动环境里预置了 `WEBKIT_DISABLE_DMABUF_RENDERER` / `WEBKIT_DISABLE_GPU_PROCESS` / `WEBKIT_DISABLE_COMPOSITING_MODE` / `GDK_BACKEND`，应用不会覆盖这些值，此时必须把 `environment_override` 置真并提示，否则会显示「已切换到性能模式」而实际渲染路径没变。偏好文件的保存走临时文件 + 改名，读取时截断、未知枚举值或缺字段都按兼容优先处理：配置损坏只能退回默认渲染，不能让设置界面永久报错且没有恢复出口。 Linux 重启先释放旧进程的单实例 D-Bus 名称，再启动新进程；应用内重启只清除当前进程注入且未被改写的渲染变量，保留用户显式变量；AppImage 重启优先使用原安装包，避免依赖旧进程退出后失效的挂载路径。
- 持久化 level 文件（`wayland_webview_workaround_level`）是 JSON 记录，绑定写入时的 app 版本；版本不一致或旧版纯数字格式一律按默认处理。这样应用升级后自动重新探索级别，避免旧 WebKitGTK 回归触发的降级永久拖累新版本，也让系统 WebKitGTK 修复后能回到更高渲染路径。相关纯函数挂 `#[cfg(any(target_os = "linux", test))]` 以便在 Windows 上单测版本重置语义。

#### Async Runtime Safety

- **Never call `tauri::async_runtime::block_on()` or `tokio::runtime::Handle::block_on()` inside any async call chain.**
  This includes Tauri commands, startup tasks spawned by `tauri::async_runtime::spawn`, event listeners, background sync tasks, and any helper that may be reached from those paths.
- If a sync Rust helper needs database-backed or other async-derived data, do not hide the async query inside the sync helper. Provide a parallel `*_async` function and make async call sites use it directly.
- When reviewing a sync helper that internally queries the database with `block_on`, treat it as **sync-boundary only**. Before reusing it, first verify whether the caller may run under Tokio/Tauri async runtime.
- Thread-affine OS resources must be created and released on the same owning thread. A `Mutex` or separate `spawn_blocking` calls only provide synchronization, not thread affinity. For example, Windows `SetThreadExecutionState` requests must stay on one dedicated worker for both startup restore and later IPC changes; async callers should await a channel response instead of moving the guard across runtime threads.
- For path/config resolution utilities, prefer this rule:
  sync callers use `*_sync` or pure sync helpers; async callers use `*_async`; do not mix them.
- If you fix a high-value engineering pitfall that is likely to recur, you should also update this `AGENTS.md` in the same task so the rule becomes part of repo workflow guidance.
- For cross-platform restore or backup flows that normalize on-disk directory names, do not only fix extracted file paths. Any persisted metadata still used by later sync, tray, WSL, or SSH flows, such as `skill.name` and `central_path`, must be normalized in the same task or a startup migration before those flows run.
- When a settings/status API returns the primary config plus derived diagnostic metadata, do not let best-effort metadata resolution break the primary read path. For example, WSL/SSH `module_statuses`, tray visibility hints, or runtime-location summaries must degrade gracefully with logs instead of making the whole settings payload fail.

#### Optional Field And Compatibility Rules

- For optional config fields, do not use simple truthy checks like `if (values.someField) { ... }` when saving edited data. This collapses "user intentionally cleared the field" into "field was absent" and leaves stale values behind.
- When a form edits persisted data that already allows partial optional structures, the form layer must not be stricter than the storage model unless a migration is handled in the same task.
- Before adding paired validation such as "both filled or both empty", first verify backend types, existing imported data, restore flows, and edit flows. If stored data already permits one-sided values, blocking save in the form is a regression.
- When removing or clearing provider-derived env/config keys, explicitly clean known keys before merging newly selected values. Do not assume omission in the new payload will delete old values automatically.
- For tools whose runtime config file mixes AI Toolbox-managed fields with runtime-owned fields, rewrites must follow the same semantics as Claude Code settings writes: remove the previous AI Toolbox-managed fields first, then write the new managed fields. Do not preserve previous managed fields by default.
- When a database update immediately reapplies managed configuration to runtime files, capture the previous database record before overwriting it and pass that snapshot into cleanup explicitly. Re-querying the applied row after `put`/`update` returns the new record, so removed model keys, renamed fields, and cleared sections cannot be identified and will remain stale on disk.
- For third-party config nodes that AI Toolbox does not fully own, preserve unknown fields and legal schema shapes across read -> write round trips. If a field allows multiple valid forms such as `string | tuple`, `bool | object`, or `string | string[]`, do not normalize it to a narrower shape unless the task explicitly migrates user data and tests that migration.
- In Claude Code `settings.json`, explicitly preserve runtime-owned top-level fields such as `enabledPlugins`, `extraKnownMarketplaces`, and `hooks` during provider/common-config rewrites. These fields are not the same thing as AI Toolbox-managed provider/common config.
- For Claude plugin runtime JSON files such as `known_marketplaces.json`, never deserialize into a partial Rust struct and then serialize the whole file back. If AI Toolbox only owns one field like `autoUpdateEnabled`, patch that field in the raw JSON object and preserve all CLI-owned fields verbatim.
- In Codex `config.toml`, explicitly preserve runtime-owned sections such as `mcp_servers`, `features`, `plugins`, and `projects` during provider/common-config rewrites. These sections are not the same thing as AI Toolbox-managed provider/common config. `projects` is Codex's own directory trust map (`[projects."<dir>"] trust_level`) and is only ever touched by the explicitly requested project-less chat cleanup (`coding::codex::scratch_workspace`).
- In Codex `auth.json`, do not full-overwrite runtime-owned OAuth fields when switching providers. AI Toolbox may manage `OPENAI_API_KEY`, but fields such as `auth_mode`, `tokens`, and `last_refresh` belong to Codex runtime login state and must be preserved unless the task explicitly migrates or clears them.

#### Batch Mutation Rules

- 批量修改或删除必须沿用单项操作的保护条件；默认项、已应用项、只读项和关联记录限制不能因为入口是“全选”而被绕过。选择控件、全选集合和实际执行应消费同一资格判断，确认弹窗打开后资格变化也要在执行前重新核对。
- 依赖备份的批量删除必须先完成整批备份，再执行任何删除；备份失败应中止并明确提示失败项目。部分删除失败后重新读取真实状态，只清理已删除或不再可操作的选择，不能把失败当成功退出并清空未处理项。
- 覆盖配置时不能在目标保存成功前改写唯一的导入来源。主保存失败与保存成功后的辅助备份失败应分别呈现，不能丢失源配置或把已经完成的保存报告成整体失败。

### Modal Implementation Notes

弹窗、分区、横向字段和卡片视觉规范统一写在根目录 `DESIGN.md`。这里仅保留会影响实现正确性的工程规则。

- 普通 Ant Design `<Modal>` 居中由 `ConfigProvider` 和全局 `web/App.css` 处理；静态 `Modal.confirm/info/error/success/warning` 通过 `ConfigProvider.config({ holderRender })` 取得同一上下文。
- 高弹窗必须依赖 `web/App.css` 的 viewport-safe modal 规则：`.ant-modal-wrap` 使用 `--ai-modal-viewport-block-gap` 和 `--ai-modal-viewport-inline-gap`，modal body 内部滚动。不要重新添加 per-modal `top` 偏移或一次性 max-height hack。
- Ant Design 6 当前 Modal 内容容器使用 `.ant-modal-container`；全局 viewport-safe 规则需同时覆盖历史 `.ant-modal-content` 与该容器。只保留旧 selector 会让高弹窗 footer 溢出视口；浏览器验收须检查 footer 可见且 body 内滚动，不能只检查横向不溢出。
- 真正全屏弹窗可通过 `rootClassName` 或 `wrapClassName` 将 `--ai-modal-viewport-block-gap` / `--ai-modal-viewport-inline-gap` 设为 `0px`，并明确接管内部滚动。
- 弹窗内使用 `<Collapse>` 做 section 时，必须传 `bordered={false}` 或 `ghost`，否则 Ant Design CSS-in-JS 的默认白色 header/content 和边框会覆盖模块样式。
- 自定义 collapse section 时，`.ant-collapse-content` 和 `.ant-collapse-content-box` 都需要显式设置 `background: transparent !important`，避免默认 `colorBgContainer` 破坏 section 背景。
- 折叠内容不能只通过 `opacity`、`max-height` 或 `overflow` 视觉隐藏后继续保留可聚焦控件；收起态必须避免键盘焦点进入隐藏内容。
- 覆盖 antd Collapse 的全局类时，选择器必须**比 antd 运行时注入的规则更具体**：antd 的 CSS-in-JS 在渲染时才注入 `<style>`（排在 `App.css` 之后），同优先级平局一律判给它。例如它会给 header 注入 `.ant-collapse > .ant-collapse-item > .ant-collapse-header { position: relative }`，所以 App.css 里冻结 header 的规则用重复类名（`.ant-collapse-header.ant-collapse-header`）拿到更高优先级，不要为了"简化"退回单类名——退回去 header 就不会冻结了（页面级工具栏是模块类名，不受影响）。同理 header 圆角也要压过 antd：单 item 卡片同时命中 `:first-child` 与 `:last-child`，后者的 `border-radius: 0 0 8px 8px` 胜出，App.css 用更高优先级显式把 header 圆角对齐卡片半径。优先用重复类名而不是 `!important`，因为 `!important` 会连"嵌套/弹层内 header 回到 `static`"的解冻规则一起压掉。
- 页面级工具栏冻结必须用 `position: sticky` 配对解冻，不要用 `position: fixed`。`--content-top-offset` 只作为 `main` 的 `padding-top`；sticky 的 `top` 相对这块已垫过的内容区是 `0`，不要再叠一次 offset，否则顶栏下方会空出一截。二级栏（筛选栏、搜索栏）要钉在外层栏正下方，offset 必须等于外层栏的**实测**高度，不能写死常量：外层栏高度由内容决定（换行、多语言、字号都会变），Gateway 用 `--gateway-header-height`（GatewayPage 用 ResizeObserver 发布）承载这个高度。所属 Collapse/页面滚出视口后必须自动解冻。全局 `.ant-collapse` 的 `overflow` 必须是 `clip`，不能是 `hidden` 也不能是 `visible`：`hidden` 让卡片变成滚动容器、sticky 直接失效（这就是工具栏会跟着滚走的原因）；`visible` 则丢掉卡片的圆角裁剪，而页面级卡片都是单 item（同时命中 antd 的 `:first-child` 与 `:last-child`，后者的 `border-radius: 0 0 8px 8px` 胜出），header 的不透明背景会在卡片圆角外画出直角。`clip` 只裁剪、不产生滚动容器。展开/收起动画的裁剪依赖 antd 打在 `.ant-collapse-panel` 上的 `.ant-motion-collapse { overflow: hidden }`，被卡片面板规则里的 `overflow: visible` 压掉后必须为 motion class 单独补回，否则正文会在动画期间溢出。嵌套 Collapse、Modal、Drawer 内的 header 必须保持 `position: static`，避免叠两层冻结栏。Skills/MCP 工具栏、会话搜索栏、Gateway/Image 顶栏、侧栏导航都走同一套规则。冻结栏只加 `position` / `top` / `z-index` / 不透明背景这四类声明，不要再加 `box-shadow: 0 1px 0 …` 分隔线或 `padding: 8px 0` 这类装饰：冻结不能改变页面原本的间距，也不能画出未冻结时不存在的边线（用户决定，`web/test/components/layout/stickyToolbar.test.ts` 守护）。
- 复用现有 modal 表单模式时，保留 `<div className={styles.content}>` 和 `className={styles.form}` 这类已有结构，避免 alert、form item、输入框边距在同类弹窗中漂移。
- antd Modal/Drawer default to z-index 1000 (`token.zIndexPopupBase`). Explicit z-index ladder: 1050 is only `SkillConflictModal`; 1100 = page-level sibling modals that must cover the default Drawer (`PluginInstallModal`, `PluginProviderTestModal`, `CheckinOrchestrationModal`, `OpenCodeAgentPromptModal`); 1200 = modals opened from inside a 1100 sibling modal (`CheckinPlanEditorModal`); 1300 = app-level global modals (`ControlApiApprovalModal`, `UpdateProgressModal`, `ProviderTransferModal`); antd static / `App.useApp().modal.confirm` is fixed at 2000, and message (2010) / notification (2050) always sit on top. A modal opened while another modal/drawer is open but rendered as a sibling node (outside the parent `<Modal>` / `<Drawer>` JSX children) cannot inherit `ZIndexContext` and must set an explicit higher zIndex; modals rendered inside the parent Modal children inherit automatically (+100). antd portal containers stay mounted in `body` after first open (`autoDestroy: false`), so stacking of equal z-index portals depends on first-open order and must not be relied on.

### Styling

- Use CSS Modules with Less (`.module.less`)
- Class naming: camelCase in Less files
- Use CSS variables and Ant Design tokens defined by `DESIGN.md`; do not hardcode colors, shadows, radius, spacing, or one-off visual systems in business components.
- Keep visual rules in `DESIGN.md` unless the rule is specifically about implementation mechanics, data semantics, or module ownership.

### Theme System (Dark Mode)

AI Toolbox supports light, dark, and system theme. Visual token usage is defined in `DESIGN.md`; this section only documents the implementation architecture and non-negotiable engineering constraints.

#### Theme Architecture

1. **Theme Store** (`web/stores/themeStore.ts`):
   - Manages theme mode: `'light'`, `'dark'`, or `'system'`
   - Automatically syncs with system theme when mode is `'system'`
   - Persists preference to database

2. **Theme Provider** (`web/app/providers.tsx`):
   - Applies Ant Design theme algorithm (`darkAlgorithm` or `defaultAlgorithm`)
   - Sets `data-theme` attribute on `document.documentElement`
   - Updates window background color for native titlebar

3. **CSS Variables** (`web/App.css`):
   - Defines theme-aware CSS variables
   - All custom variables automatically switch when `data-theme` attribute changes

#### Theme Rules

- UI colors, borders, shadows, radius and spacing must use `DESIGN.md` tokens, `web/App.css` CSS variables, `web/styles/themeTokens.ts`, or Ant Design tokens. Never hardcode light-only or dark-only values in business components.
- Theme-specific overrides must use `[data-theme="dark"]` / `[data-theme="light"]` selectors. Do not use `@media (prefers-color-scheme: dark)` for app theme styling, because the app supports an explicit user-selected theme mode.
- Inline styles are acceptable only when the component API requires them; values must still come from CSS variables or Ant Design tokens.
- Images and icons that assume a light background must be checked in dark mode and adjusted through existing icon assets, tokenized colors, or scoped filters.

#### Accessing Theme in TypeScript

```typescript
import { useThemeStore } from '@/stores/themeStore';

const MyComponent = () => {
  const { mode, resolvedTheme } = useThemeStore();
  // mode: 'light' | 'dark' | 'system'
  // resolvedTheme: 'light' | 'dark' (computed value)

  // Prefer CSS variables for colors; use resolvedTheme only when rendering logic differs.
};
```

#### Testing Theme Support

When implementing new components or features, test light, dark, and system theme. Check hover, active, disabled, selected, loading, and empty states, and search for accidental hardcoded color literals in changed UI files.

### Internationalization

- All user-facing text must use i18next
- Translation keys in `web/i18n/locales/`
- Use nested keys: `modules.daily`, `settings.language`
- Before adding, updating, deleting, checking, or looking up translation keys, use `scripts/i18n-keys.mjs` instead of manually reading or editing the full locale JSON files.
  - `pnpm i18n:check` verifies statically used keys exist in every locale and locale key sets stay aligned.
  - `pnpm i18n:set-key <key> --zh-CN "中文" --en-US "English" --write` adds a key to every locale; use `--allow-overwrite` only when intentionally replacing existing copy.
  - `pnpm run` forwards arguments through a shell, so locale copy containing backticks (`` `AGENTS.md` ``) or `$` gets command-substituted and silently corrupted (e.g. `本地 \`AGENTS.md\` 文件` becomes `本地  文件`). When passing copy that contains backticks / `$`, call `node scripts/i18n-keys.mjs set-key ...` directly (or spawn it without a shell) instead of `pnpm i18n:set-key`, then verify the stored value.
  - `pnpm i18n:find-text <text>` finds keys by translated copy.
  - `pnpm i18n:find-key <key-or-prefix>` shows locale values and static usage locations.
  - `pnpm i18n:prune --prefix <key-prefix> --write` removes high-confidence unused keys only inside the explicit prefix; do not run broad prune without a prefix.
- Do not patch `web/i18n/locales/*.json` directly for ordinary add/update/delete work. If `scripts/i18n-keys.mjs` cannot perform the needed i18n edit, extend the script first in the same task, then use the script command and run `pnpm i18n:check`.
- `pnpm test` includes the i18n key coverage test. If it fails, fix missing or mismatched locale keys rather than suppressing the check.
- `scripts/i18n-keys.mjs` writes locale files through a directory lock plus temp-file `rename`. On Windows, Defender / the search indexer can briefly hold the target (or lock directory) open and fail the rename with `EPERM`/`EACCES`; the script retries those codes within the lock timeout. Do not remove that retry or replace `rename` with a direct `writeFile` (a reader in another process would observe a half-written locale). The concurrent `set-key` test in `web/test/i18n/i18nKeysScript.test.ts` prints child stderr in its assertion message; use it, not the bare exit-code diff, when diagnosing failures.

```typescript
const { t } = useTranslation();
<span>{t('modules.daily')}</span>
```

## Feature Module Structure

Each feature in `web/features/` follows this pattern:

```
features/
└── feature-name/
    ├── components/     # Feature-specific components
    ├── hooks/          # Feature-specific hooks
    ├── services/       # Tauri command wrappers
    ├── stores/         # Feature state
    ├── types/          # Feature types
    ├── pages/          # Page components
    └── index.ts        # Public exports
```

## Key Configuration Files

| File | Purpose |
|------|---------|
| `tsconfig.json` | TypeScript config with path aliases |
| `vite.config.ts` | Vite build config, dev server on port 5173 |
| `tauri/tauri.conf.json` | Tauri app config |
| `tauri/Cargo.toml` | Rust dependencies |

## Important Notes

1. **Strict TypeScript**: `noUnusedLocals` and `noUnusedParameters` are enabled
2. **Database**: Uses embedded SQLite JSONB (`SqliteDbState`) as the only primary local database; the historical SurrealDB import code has been removed, and legacy SurrealDB-only backups are explicitly rejected on restore
3. **i18n**: Supports `zh-CN` and `en-US`
4. **Theme**: Full dark mode / light mode / system theme support implemented; visual token rules live in `DESIGN.md`, and implementation mechanics are summarized in the Theme System section above
5. **Dev Server**: Runs on `http://127.0.0.1:5173`

## SQLite JSONB Database Notes

- 唯一主数据库是嵌入式 SQLite JSONB（`SqliteDbState`）。新增或改造的持久化路径必须直接读写 `SqliteDbState`，禁止新增双写路径。
- SQLite 表结构统一遵循 `id + data(JSONB) + created_at + updated_at`，业务字段放在 JSONB `data` 中；新增/删除普通业务字段不需要 schema migration，adapter 负责默认值与兼容读取。
- 启动阶段不再检测旧库迁移状态，也不会临时打开 SurrealDB；直接打开 SQLite。
- 打开 SQLite 文件后必须先用 `PRAGMA user_version` 做只读兼容检查；如果版本高于当前 `TARGET_SCHEMA_VERSION`，立即显示阻塞错误并退出，不要继续设置 WAL、跑 health probe、seed 数据或迁移。
- 对真实文件数据库执行 schema 升级前，必须先创建迁移前 SQLite 快照；快照失败时应阻断升级，避免在没有回退点的情况下修改用户数据库。
- 历史 SurrealDB 导入代码已移除；旧 SurrealDB-only 备份在恢复时显式报错拦截。
- 迁移失败不能写完成标记；不完整 SQLite 文件需要清理，下次启动重试。连续 3 次失败后应向用户展示 `migration.log` 路径。
- 备份恢复以 SQLite 单文件 `sqlite/ai-toolbox.db` 与 `db_manifest.json` 为准；旧 SurrealDB-only 备份在恢复时显式报错拦截，不再导入；新备份不要再包含旧 SurrealDB 快照作为事实源。
- 跨表状态切换（如 applied flag）必须在 SQLite 事务或 helper 组合内完成；单表 applied 切换优先用 `db_update_applied_status`，不能在业务层逐条 `db_patch_where_bool` 后再单独 patch 目标记录。
- 合并后的共享表（`cli_provider` / `cli_official_account` / `cli_config` / `relay_entity` / `skill_entity` / `mcp_entity` / `sync_entity` / `image_entity`）靠 `DbTable` 变体自带的作用域（`cli_key` / `kind`）隔离行，helper 一律自动加谓词，调用方不得绕过 helper 手写 SQL。这一层不是可选的：`db_update_applied_status` 会清空**整个作用域**的 applied 后再置位，作用域丢失会把其它 CLI 的选中状态一起清掉，且不产生任何错误。新增 CLI 只加 `schema::Cli` 一行，不建表、不写迁移；已发布迁移里的旧表名必须保持字符串字面量，改成新表名会让老库升级时凭空建空表并丢数据。
- 更新带 `CHECK (json_valid(data, 4))` 的 JSONB 列时，SQL 结果必须仍是 JSONB：SQLite 的 `json_set` / `json_insert` / `json_remove` / `json_replace` 即使输入是 JSONB 也返回 TEXT，会触发 CHECK 失败并阻断启动；应改用对应的 `jsonb_set` / `jsonb_insert` / `jsonb_remove` / `jsonb_replace`，或在外层包 `jsonb(...)`。迁移测试的建表语句必须复制生产 CHECK，不能再用无约束的简化表，否则这类错误在测试里不可见。
- 同一 JSONB 记录同时承载用户配置和后台诊断时，各写入方只更新自己负责的字段；表单保存不能回写旧快照里的 `last_sync_*`。局部更新用 `db_patch_fields`，读改写全过程放在同一次 `with_conn` 内，不能分两次获取连接，否则并发状态更新会丢失相邻字段（WSL/SSH 同步警告曾因此受影响）。
- 高频去重/导入查询的 `EXPLAIN QUERY PLAN` 显示 `SEARCH ... USING INDEX` 不代表常数时间：主键前缀范围里仍可能是该 CLI 的全部历史，再逐行拼接列比较时，每条未命中记录都会重扫这个范围。必须用接近真实历史规模的连续未命中查询量化，并核对过滤索引实际覆盖的候选集合或批次级缓存；不能只用空库、命中首行或出现 `SEARCH` 验收性能。全局单连接锁还会把这类后台长查询的影响放大到其它读写，CPU 忙而物理磁盘读取为零也可能是在反复读页缓存。
- 兼容记录的懒迁移也必须把存在检查、旧值读取和新记录写入放在同一事务内；读取与保存共用迁移入口，避免首次保存早于首次读取时丢失旧凭据，也避免迁移覆盖并发保存的新记录。
- 少数独立物理表（如 Gateway `model_pricing`）使用官方默认数据补齐时，必须优先保护用户已有行；默认 seed / 远端同步只能用 `INSERT OR IGNORE` 这类增量插入语义，不能覆盖用户自定义值。唯一例外是带四列旧值守卫的 `repair_known_outdated_pricing`：只有整行仍精确等于旧默认值时才更新内置定价，用户手改过的行保持不动。
- 列式统计表新增指标时，必须覆盖实际写入、列表/聚合查询、摘要详情回退和旧数据兼容链路；未知/未采集与有效的 `0` 应明确区分。没有本期采集或消费需求的指标不预埋占位列；迁移测试必须验证已有行保留和可重复升级，不能只检查空库新列存在。
- 已经被实际运行的开发版本执行过的 schema migration 也视为已发布契约，不能往同一个版本号继续追加列或表并期待旧库重跑。应新增更高版本的幂等迁移；回归必须从“user_version 已是旧迁移版本、但缺少后来补入的字段”开始，不能把版本号降到更早来掩盖漏升级。兼容字段已存在时保留原值；真实文件库修复仍须先创建 SQLite 快照。
- 历史汇总/保留期裁剪属于维护任务，失败不得阻止新业务记录落库，也不得把已经提交的导入结果报告成整体失败或丢弃变更事件。维护失败应记录日志、保留原始行并限频重试；新业务写入本身的失败仍须准确返回。
- 增量导入外部记录时，导入账本/游标必须与对应业务行在同一 SQLite 事务提交；明细归档后仍保留已处理身份，不能因原明细不存在而重新计入历史。日聚合累加与删除原明细也必须原子提交，删除失败不能留下已累加的汇总。合并有测量和未测量的数据源时，平均值必须保留独立的有效样本数，不能把未知值按零计入分母；SQL 加权平均应显式使用浮点除法，避免归档前后整数截断改变结果。
- 外部用量的“记录条数”“模型调用数”和“统计粒度”必须分开：回合/累计记录不能用 `COUNT(*)` 冒充请求数，缺少调用数时不推算；超出已知 Token 分类的原生总量差额独立保留，不套用普通输入价格。修正已归档贡献必须有已保存的精确贡献快照，旧账本缺少贡献时只处理能整组严格对账的汇总；回退、修复快照和账本标记同事务提交，不能清空汇总重算或凭文件消失扣减。
- 用量验收必须使用真实模型 ID（含渠道包装、版本/日期后缀）和实际价格表验证成本，不能用空价格表下 Token 正确、导入幂等代替金额校验。未定价与明确零价格不同；后补缺失估算只能修改成本和审计快照，不能重复导入 Token/调用数，也不能随当前价格调整重算已定价的历史费用。
- 累计用量来源必须区分缺价、已估算和明确的实际零费用/套餐内用量。缺价期间保留未定价贡献，后补价格只计入这部分；后来收到原生累计金额时，以它与已计入金额的差额修正，不能叠加全额。明确零价也要持久化已定价状态，避免下一次价格变化又补算旧用量。

## Skills / WSL / SSH Quick Notes

迁移期说明：本节原有规则继续保留，不能弱化。实际修改代码时，还应同时阅读模块级文档：
- `tauri/src/coding/skills/AGENTS.md`
- `tauri/src/coding/wsl/AGENTS.md`
- `tauri/src/coding/ssh/AGENTS.md`
- `web/features/settings/AGENTS.md`

- Skills 的**唯一源目录**是中央仓库 `central_repo_path`。不要把 Claude/Codex/OpenCode/OpenClaw 当前运行时的 skills 目录当作同步源；这些目录只是目标目录或运行时消费目录。
- `skills_sync_to_tool` 的职责是：把中央仓库内容同步到工具运行时目录。这个运行时目录可能是普通本机路径，也可能因为模块配置目录位于 WSL 而解析成 `\\\\wsl.localhost\\...` UNC 路径。
- WSL `skills` 自动同步和 SSH `skills` 自动同步都不是复用文件映射。它们各自有独立链路，但**源端仍然是中央仓库**，不是工具当前目录。
- WSL 直连模块要特别区分“源目录”和“目标目录”：
  - 源目录仍是中央仓库。
  - 工具目标目录可能已经是 WSL 运行时目录。
  - UI 中为了可读性把路径显示成 WSL/UNC 形式，并不代表同步链路改成了从该显示路径取源。
- 处理 Skills 的 WSL 自动同步时，不要把“当前运行时路径不是 WSL UNC”误判成“没有 WSL 目标目录”。
  - 对 Claude/Codex/OpenCode/OpenClaw 这 4 个内置工具，如果当前运行时路径是本机 Windows 默认/自定义路径，WSL skills 目标仍应回退到各自默认 Linux 目录，如 `~/.claude/skills`、`~/.codex/skills`、`~/.config/opencode/skills`、`~/.openclaw/skills`。
  - 只有真正的 WSL Direct 场景，才应优先根据 UNC 运行时路径动态解析目标目录。
- 排查 “更新 Skill 后哪里没同步” 时，优先按这三个层次拆分：
  - 中央仓库内容是否已更新。
  - 本地工具运行时目录是否因为路径变化触发了重新同步。
  - `skills-changed` 后的 WSL/SSH 后续链路是否执行，以及它们各自写入的是哪个远端目标目录。
- 工具 skills 目录不能通过真实路径解析成中央仓库自身或其子目录。同步前必须按 symlink 解析后的路径拒绝 `source == target`、target 在 source 内、source 在 target 内；否则当 `~/.tool/skills` 父目录被 symlink 到中央仓库时，同步某个 Skill 会把中央源删掉或写成 self symlink。

## 4 Tabs WSL Direct Notes

迁移期说明：本节原有规则继续保留，不能弱化。实际修改这 4 个 tab 或设置页联动时，还应同时阅读模块级文档：
- `tauri/src/coding/AGENTS.md`
- `tauri/src/coding/wsl/AGENTS.md`
- `tauri/src/coding/ssh/AGENTS.md`
- `web/features/coding/shared/AGENTS.md`
- `web/features/settings/AGENTS.md`

- 适用范围：OpenCode、Claude Code、Codex、OpenClaw 这 4 个配置页。
- 先区分两个概念：
  - `source` 表示当前配置路径来自哪里，取值是 `custom` / `env` / `shell` / `default`。
  - `is_wsl_direct` 表示当前**生效路径**是否是 `\\\\wsl.localhost\\...` 这类 WSL UNC 路径。
  - 这两个维度彼此独立。最常见的组合就是 `source=custom` 且 `is_wsl_direct=true`。
- 4 个 tab 的“自定义配置”并不完全同类：
  - OpenCode、OpenClaw 保存的是**配置文件路径**。
  - Claude Code、Codex 保存的是**配置根目录**，后续再在该目录下派生 `settings.json`、`config.toml`、`CLAUDE.md`、`AGENTS.md`、`skills` 等路径。
- 后端对这 4 个 tab 的 WSL 判定统一走 `runtime_location`：
  - 先按各模块自己的优先级解析“当前生效路径”。
  - 如果该路径能被解析为 WSL UNC 路径，就标记为 `WslDirect`，并产出 `distro`、`linux_path`、`linux_user_root` 等元数据。
  - 前端和 WSL/SSH 设置页消费的 `moduleStatuses` 就来自这一步，而不是直接看页面上的 `pathInfo.source`。
- 当前生效路径的优先级规则如下：
  - OpenCode：应用内 `config_path` > 环境变量 `OPENCODE_CONFIG` > shell 配置 > 默认配置文件路径。
  - Claude Code：应用内 `root_dir` > 环境变量 `CLAUDE_CONFIG_DIR` > shell 配置 > 默认根目录。
  - Codex：应用内 `root_dir` > 环境变量 `CODEX_HOME` > shell 配置 > 默认根目录。
  - OpenClaw：应用内 `config_path` > 默认配置文件路径。
- 一旦 4 个 tab 的生效路径是 WSL UNC，后续派生路径都会跟着切换到同一份 WSL 运行时位置：
  - OpenCode/OpenClaw 这类“文件路径模块”会基于该配置文件所在位置继续推导 prompt、plugins、skills 等目录。
  - Claude/Codex 这类“根目录模块”会在该根目录下继续推导配置文件、prompt、auth、skills 路径。
  - `get_tool_skills_path_async` 也会基于这个运行时位置，把 4 个内置工具的 skills 目标解析成对应的 WSL UNC 路径。
- 前端页面当前的展示逻辑也要单独理解：
  - 4 个 tab 顶部路径行显示的 tag 只反映 `source`，不会单独显示一个 “WSL” tag。
  - 所以“绿色 custom tag + 完整 `\\\\wsl.localhost\\...` 路径”是当前预期，不代表状态丢失。
  - Claude/Codex 的通用 `RootDirectoryModal`、OpenCode 的 `ConfigPathModal`、OpenClaw 的 `OpenClawConfigPathModal` 打开时，只会把 `source === custom` 的当前值回填到输入框。
- WSL/SSH 设置页对这份状态的消费也不同：
  - WSL Sync 设置页会读取 `moduleStatuses`，把 `is_wsl_direct` 的模块 tab 置灰并显示 tooltip，同时手动 WSL 同步时也会把这些模块加入 `skipModules`。
  - SSH Sync 设置页当前不会禁用这些模块；它只会用 `moduleStatuses` 把左侧“本地路径”改写成完整 UNC 显示，真正同步仍走后端动态解析。
- 和这 4 个 tab 联动时最容易误判的点：
  - 不要把 `source === custom` 当成 “一定是 WSL”。
  - 也不要把 `moduleStatuses.is_wsl_direct` 反推成 “一定来自应用内自定义路径”，因为它也可能来自 env 或 shell。
  - 排查问题时要分开看“页面展示的 source/path”“runtime_location 的 WSL 判定”“WSL/SSH 设置页消费到的 moduleStatuses”，这三层不是同一个状态对象。
- **CLI 调用规则必须单独遵守**：
- 对 OpenCode、Claude Code、Codex、OpenClaw 这 4 个 tab，只要后端需要调用对应工具 CLI，禁止直接假设 `Command::new("<tool>")` 总能工作。
  - 必须先通过对应的 `runtime_location::*_runtime_location_async` 解析当前运行时。
  - 如果运行时是本机路径，才直接调用本机 CLI。
  - 如果运行时是 `WslDirect`，必须改成 `wsl -d <distro> --exec ...` 执行，并把传给 CLI 的配置路径、数据路径、导入导出文件路径、工作目录等参数转换成 Linux 路径。
  - 纯文件读写可以继续直接访问 `\\\\wsl.localhost\\...` UNC 路径；但“文件 I/O 可用”不代表“CLI 也可以直接吃 UNC 路径”。
  - 新增 CLI 能力时，要同时检查这 4 个 tab 是否存在同类调用点，避免只在当前模块修补。
  - 对 Claude Code、Codex、OpenCode、OpenClaw 这类用户自行安装的 CLI，不要在 GUI 进程里直接依赖 `PATH` 做 `Command::new("<tool>")`。macOS 从 Dock/Finder/Spotlight 启动时常拿不到 shell PATH；新增 CLI 调用时，必须优先解析已知安装路径或显式配置路径，再回退到 PATH。
  - 有 CLI 的 tab（opencode/claudecode/grok/pi/oh_my_pi/hermes/dsh/openclaw）的“更多选项”支持用户手动指定本机 CLI 路径；保存前会执行 `--version`/`-v`/`version` 校验，打开“更多选项”时每次重新探测并显示版本。本机 CLI 解析统一经 `tauri/src/coding/cli_resolver.rs` 的手动覆盖注册表优先使用该路径（文件不存在时回退自动发现）。改动 CLI 调用时不要绕过该注册表直接 `Command::new("<tool>")`。

## Data Storage Architecture

### Application Data Directory Bootstrap

- 应用自身的数据根目录统一经 `app_paths::resolved_data_dir()` 读取；瞬时缓存统一经 `resolved_cache_dir()`。两者在进程首次访问时一起冻结，设置页保存只改变下次启动目录，禁止单独重读 bootstrap 让某个缓存提前切换。
- `app_paths.json` 是启动主库前所需的唯一目录覆盖配置，固定留在平台默认应用数据目录，不放 SQLite、不随覆盖目录移动、也不由数据库备份恢复覆盖。保存必须先验证目标目录可创建/可写，再同目录原子替换 bootstrap；失败保留旧设置。选中默认目录等同清除覆盖。
- `AI_TOOLBOX_DATA_DIR` 是隔离测试启动器的显式进程级数据目录覆盖：设置后必须直接使用该绝对路径并忽略 bootstrap override，且 bootstrap 文件仍固定在平台默认目录，不能因为 env 改变而移进隔离目录（否则隔离实例内残留的 `app_paths.json` 能把进程重定向回生产数据）。未设置 env 时维持原有 bootstrap 语义。
- 自定义目录不能只替换 Rust 的 `app_data_dir()` 调用：同时检查 Tauri asset protocol scope、WebView profile、恢复标记的读写、网关 manifest 和缓存路径。默认 data/cache 路径必须与当前 Tauri resolver 保持一致，用 MockRuntime 回归验证；不改变外部 CLI 的目录解析规则。
- 更改应用数据目录前必须先恢复所有 Gateway CLI 直连；接管 manifest 与原始备份不自动迁移。目录保存和完整的 Gateway 接管/切换编排共用互斥，待重启期间禁止新增接管，避免丢失原始恢复依据。
- “备份 → 切目录 → 重启 → 恢复”只迁移备份包实际覆盖的数据，不是整个目录的镜像迁移；独立自定义的 Skills 中央仓库和外部工具目录仍遵循各自设置。

**IMPORTANT**: All data storage and retrieval must go through the service layer API and interact directly with the backend SQLite JSONB database (`SqliteDbState`). The historical SurrealDB import code has been removed; legacy SurrealDB-only backups are explicitly rejected on restore.

### DO NOT use localStorage

- **Never** use `localStorage` or `zustand/persist` for data that needs to be persisted
- **Never** sync data from localStorage to database - this pattern is not allowed
- All persistent data must be stored directly in the backend database via Tauri commands

### Correct Data Flow

```
┌─────────────┐     ┌──────────────────┐     ┌─────────────────┐     ┌──────────────┐
│  Component  │ ──► │  Service Layer   │ ──► │  Tauri Command  │ ──► │ SQLite JSONB │
│  (React)    │ ◄── │  (web/services/) │ ◄── │  (Rust)         │ ◄── │  (Database)  │
└─────────────┘     └──────────────────┘     └─────────────────┘     └──────────────┘
```

### Service Layer Structure

All API services are located in `web/services/`:

```typescript
// web/services/settingsApi.ts
import { invoke } from '@tauri-apps/api/core';

export const getSettings = async (): Promise<AppSettings> => {
  return await invoke<AppSettings>('get_settings');
};

export const saveSettings = async (settings: AppSettings): Promise<void> => {
  await invoke('save_settings', { settings });
};
```

### Backend Command Pattern

All Tauri commands interacting with persisted JSON records must follow the **Adapter Pattern**. Production persistence paths should use `SqliteDbState` plus `db_helpers`/JSONB helpers; the historical SurrealDB import code has been removed.

#### 1. Database Naming Convention
- **Database Fields**: Must use `snake_case`.
- **Rust Structs**: Use `snake_case`.
- **Do NOT** use `#[serde(rename_all = "camelCase")]` for database records.

#### 2. Adapter Layer (Required)
Always implement an adapter layer to decouple Rust structs from database records. This handles missing fields and type mismatches robustly.

```rust
// adapter.rs
use serde_json::Value;
use super::types::AppSettings;

pub fn from_db_value(value: Value) -> AppSettings {
    AppSettings {
        // Robust extraction with defaults
        language: value.get("language")
            .and_then(|v| v.as_str())
            .unwrap_or("en-US")
            .to_string(),
        // ... other fields with default values
    }
}

pub fn to_db_value(settings: &AppSettings) -> Value {
    serde_json::to_value(settings).unwrap_or(json!({}))
}
```

#### 3. Persistence Pattern (SQLite JSONB)
主数据库读写必须直接走 SQLite：

- 普通记录优先使用 `SqliteDbState` + `db_helpers::{db_get, db_list, db_put, db_create, db_delete}`。
- 单例记录使用固定 ID，例如 `settings/app`、`cli_config` 里的 `common`、`global`。这些字面量在多个 CLI 之间重复，唯一性由 `(cli_key, kind, id)` 复合主键保证。
- 写入 `data` 前仍然走 adapter，把业务结构转为 `serde_json::Value`；读取后由 adapter 补默认值。
- SQLite helper 返回的 `Value` 已注入干净字符串 `id`，不要再按 SurrealDB `Thing` 或 `table:id` 处理。
- 新建普通记录优先用 `db_create(conn, DbTable::X, &payload)`；需要手动 ID 时使用 `db_new_id()`，单例记录使用固定 ID。
- 局部更新用 `db_patch_fields`；批量谓词更新若影响互斥状态必须包在 `db_transaction` 或使用专用 helper。需要原子更新多张表时用 `db_transaction`。
- 表名必须来自 `DbTable` 或经过 identifier 校验，不要拼接未经校验的外部输入。
- 历史 SurrealDB 导入代码已移除；业务模块、Tauri command、store、tray、backup、WSL/SSH 同步路径都不能新增 SurrealQL。

```rust
#[tauri::command]
pub async fn get_settings(
    state: tauri::State<'_, SqliteDbState>,
) -> Result<AppSettings, String> {
    settings::store::load_settings_from_sqlite_state(&state)
}

#[tauri::command]
pub async fn save_settings(
    state: tauri::State<'_, SqliteDbState>,
    settings: AppSettings,
) -> Result<(), String> {
    settings::store::save_settings_to_sqlite_state(&state, &settings)
}
```

### Benefits of Direct Database Access

1. **Performance**: SQLite JSONB is embedded, single-file, and fast for this app's local data scale
2. **Consistency**: Single source of truth for all data
3. **Backup**: Database files can be backed up/restored as a whole
4. **No Sync Issues**: Avoids complex synchronization between localStorage and database

---

## System Tray Menu Integration

### Overview

The system tray menu provides quick access to configuration selections without opening the main window. When configurations are changed (either from the main window or the tray menu), the tray menu must stay in sync.

Directly below the "Open Main Window" entry, the menu carries one read-only usage line (`tray_usage.rs`): all CLIs combined for the gateway statistics page's currently selected range, formatted `{title}  {tokens} ({cost})` with M/B units and a cost suffix that is omitted when it rounds to `$0.00`. Clicking it opens the window on `/gateway/statistics`. Below it, while the Plugins tab is enabled (`visible_tabs` contains `"plugins"`), a `插件：渠道与账号` / `Plugins: Channels & Accounts` entry opens `/plugins/accounts`; disabling the tab removes the entry on the next tray rebuild. The entry is a plain text item with no chevron: native menu items only get a right-aligned arrow by becoming a submenu, which would cost the one-click navigation, and a hand-appended text arrow does not line up with the submenu arrows. Both entries sit at the top of the menu, not in the bottom group with lightweight mode and quit, so navigation is visible without scrolling past every CLI section. Rules that are easy to break:
- The range is the persisted `AppSettings.gateway_usage_range`, written by the statistics page via `save_gateway_usage_range` (single-key patch, never a full settings save). Relative presets store only the preset name; the backend re-resolves the window from the local clock each rebuild, so "today" never freezes.
- `usage_range.rs` must stay semantically identical to the frontend `resolveGatewayUsageRange` (local time zone, Monday-start weeks, last month = previous calendar month).
- A failed summary read omits the item entirely; never render a failed read as `0M`.
- The usage lookup is awaited **before** the first menu handle is created in `refresh_tray_menus_inner`: menu handles are `!Send`, and holding one across that await makes every `spawn(refresh_tray_menus)` caller fail to compile.
- Tray page navigation is one channel: `navigate_from_tray` emits `tray-navigate` with the target route, and the frontend `MainLayout` listener calls `navigate(route)`. In lightweight mode the click must record the route in the pending slot before rebuilding the webview; the new page drains it through `take_pending_tray_navigation` because the live event races the listener mount. Keep the pending value as a route string rather than a per-entry boolean so another tray shortcut does not add a parallel pending flag.
- `MainLayout` must cache the in-flight pending read in the module-level `pendingTrayNavigationPromise`. React StrictMode mounts the effect twice in development; without the cache the first mount consumes the one-shot route and is then disposed before its navigation lands, while the second mount reads `null` and the window falls back to the restored coding tab.

### Event-Driven Architecture

All configuration changes use the `config-changed` Tauri event to synchronize state:

| Source | Event Payload | Tray Refresh | Page Reload |
|--------|---------------|--------------|-------------|
| Main Window | `"window"` | ✅ | ❌ |
| Tray Menu | `"tray"` | ✅ | ✅ |

### Backend Implementation

#### 1. Internal Function Pattern

All modules should implement an internal function `apply_config_internal` that handles configuration saving and event emission:

```rust
// commands.rs
pub async fn apply_config_internal<R: tauri::Runtime>(
    state: tauri::State<'_, SqliteDbState>,
    app: &tauri::AppHandle<R>,
    config: ModuleConfig,
    from_tray: bool,
) -> Result<(), String> {
    // 1. Save configuration to file/database
    save_config_to_file(state, &config).await?;

    // 2. Update database state if needed
    update_db_state(state, &config).await?;

    // 3. Emit event based on source
    let payload = if from_tray { "tray" } else { "window" };
    let _ = app.emit("config-changed", payload);

    Ok(())
}
```

#### 2. Tauri Command (Main Window)

The Tauri command called by the frontend passes `from_tray: false`:

```rust
#[tauri::command]
pub async fn save_module_config(
    state: tauri::State<'_, SqliteDbState>,
    app: tauri::AppHandle,
    config: ModuleConfig,
) -> Result<(), String> {
    apply_config_internal(state, &app, config, false).await
}
```

#### 3. Tray Support Module

The tray support module calls with `from_tray: true`:

```rust
// tray_support.rs
pub async fn apply_module_selection<R: Runtime>(
    app: &AppHandle<R>,
    selection_id: &str,
) -> Result<(), String> {
    let state = app.state::<SqliteDbState>();

    // Build config from selection
    let config = build_config_from_selection(&state, selection_id)?;

    // Apply with from_tray: true
    super::commands::apply_config_internal(&state, app, config, true).await?;

    Ok(())
}
```

#### 4. Global Event Listener (lib.rs)

The main entry point registers a global listener that refreshes the tray menu on any `config-changed` event:

```rust
// lib.rs
let app_handle_clone = app_handle.clone();
tauri::async_runtime::spawn(async move {
    let value = app_handle_clone.clone();
    let value_for_closure = value.clone();
    let listener = value.listen("config-changed", move |_event| {
        let app = value_for_closure.app_handle().clone();
        let _ = tauri::async_runtime::spawn(async move {
            let _ = tray::refresh_tray_menus(&app);
        });
    });
    let _ = listener;
});
```

### Frontend Implementation

#### 1. Event Listener (providers.tsx)

The app's main provider listens for `config-changed` events and triggers a page reload only for tray menu changes:

```typescript
// web/app/providers.tsx
use { listen } from '@tauri-apps/api/event';

React.useEffect(() => {
  const setupListener = async () => {
    unlisten = await listen<string>('config-changed', (event) => {
      const configType = event.payload;
      // Only reload page when change comes from tray menu
      if (configType === 'tray') {
        window.location.reload();
      }
      // Changes from main window only refresh the tray menu (handled by backend)
    });
  };
  setupListener();
  return () => { if (unlisten) unlisten(); };
}, []);
```

### Tray Support Module Structure

Each coding module with tray integration should have:

```
tauri/src/coding/{module_name}/
├── commands.rs          # Tauri commands + apply_config_internal
├── tray_support.rs      # Tray-specific functions
├── adapter.rs           # DB value adapters
└── types.rs             # Type definitions
```

### Tray Support Module Functions

The `tray_support.rs` must export:

```rust
// Data structures
pub struct TrayData {
    pub title: String,           // Section title
    pub items: Vec<TrayItem>,    // Selection items
}

pub struct TrayItem {
    pub id: String,              // Unique identifier
    pub display_name: String,    // Display text
    pub is_selected: bool,       // Current selection state
}

// Required functions
pub async fn get_{module}_tray_data<R: Runtime>(app: &AppHandle<R>)
    -> Result<TrayData, String>;

pub async fn apply_{module}_selection<R: Runtime>(app: &AppHandle<R>, id: &str)
    -> Result<(), String>;
```

### Menu Refresh Function

The `tray.rs` module exports:

```rust
pub async fn refresh_tray_menus<R: Runtime>(app: &AppHandle<R>)
    -> Result<(), String> {
    // 1. Fetch data from all modules
    let module_data = module_tray::get_module_tray_data(app).await?;

    // 2. Build menu items with checkmarks
    let items = build_menu_items(app, &module_data)?;

    // 3. Update tray menu
    let tray = app.state::<tauri::tray::TrayIcon>();
    tray.set_menu(Some(menu))?;

    Ok(())
}
```

### File Structure

```
tauri/src/
├── tray.rs                    # Main tray menu builder
├── lib.rs                     # Global event listener setup
└── coding/
    └── {module}/
        ├── commands.rs        # apply_config_internal + Tauri commands
        ├── tray_support.rs    # Tray data fetching + apply functions
        ├── adapter.rs
        └── types.rs

web/
├── app/
│   └── providers.tsx          # config-changed event listener
└── services/
    └── {module}Api.ts         # Backend API wrappers
```

### Implementation Checklist for New Tray Integration

> 本节只覆盖托盘。接入一个全新 CLI 工具时，完整流程见 `docs/new-cli-onboarding-sop.md`。

1. **Backend** (`tauri/src/coding/{module}/`):
   - [ ] Add `apply_config_internal` function with `from_tray` parameter
   - [ ] Implement Tauri command for main window (calls with `false`)
   - [ ] Implement tray support functions:
     - `get_{module}_tray_data()` - returns current selections
     - `apply_{module}_selection()` - handles tray menu selection (calls with `true`)
   - [ ] Emit `config-changed` event with `"window"` or `"tray"` payload

2. **Frontend** (`web/app/providers.tsx`):
   - [ ] Ensure `config-changed` event listener reloads page only for `"tray"` payload

3. **Main Entry** (`tauri/src/lib.rs`):
   - [ ] Global listener already exists - no changes needed

---

## Lightweight Mode

Lightweight mode (modeled after cc-switch) destroys the main WebView window to release frontend memory while the Rust backend (tray, gateway, schedulers) keeps running. Core implementation lives in `tauri/src/lightweight.rs`; the window builder is `build_main_window` in `tauri/src/lib.rs`.

- **Silent-failure rule (highest recurrence risk)**: whenever adding a new backend entry point that needs the main window (new tray menu item, event callback, deep-link handler, second-instance action, protocol handler, etc.), it MUST handle lightweight mode first by calling `lightweight::wake_main_window(app, "<source>")` — the single asynchronous wake path that serializes with native webview creation, waits for a queued lightweight teardown to settle, and rebuilds/shows/focuses the main window. A bare `if let Some(window) = app.get_webview_window("main")` silently does nothing while in lightweight mode — same failure class as the Tab/Page-Key allowlist omissions. Never create a webview synchronously inside a main-thread callback on Windows (single-instance / deep-link `WM_COPYDATA` deadlocks); `wake_main_window` spawns the rebuild through `spawn_blocking` for that reason. Current covered entry points: tray "show" item, tray lightweight toggle, single-instance callback, macOS `RunEvent::Reopen`, deep-link `focus_main_window`, Control API approval `focus_main_window`.
- **ExitRequested semantics**: the run loop prevents exit only when `code.is_none() && is_lightweight_mode()` (Tauri reports "no alive window" after `destroy()` as an automatic `ExitRequested` with no code). Do NOT widen this to all `code: None` events — `minimize_to_tray_on_close=false` still means "close window exits the app".
- Settings: `start_lightweight` (during `setup()` enter lightweight mode directly via `enter_lightweight_mode_at_startup` without creating the main window; no geometry is saved) and `lightweight_on_close` (CloseRequested destroys instead of hiding; only effective while `minimize_to_tray_on_close` is true, mirrored by the frontend `disabled` state). The tray `CheckMenuItem` checked state follows `is_lightweight_mode()` via full menu rebuilds.
- Window placement persistence: `tauri-plugin-window-state` saves position, size and maximized state to `app_config_dir/.window-state.json` (defaults to `%APPDATA%\com.ai-toolbox` on Windows; it deliberately does NOT follow a custom `app_paths` data dir). The plugin restores on every `window_ready`, covering startup, lightweight rebuilds and mini-browser windows. Its flags are `POSITION | SIZE | MAXIMIZED` — **`VISIBLE` must stay OFF**: with it the plugin calls `show()`/`set_focus()` during restore, bypassing `start_minimized` / `start_lightweight` and the deferred show after DB init. This is regression-tested in `window_geometry_tests`. `SAVED_GEOMETRY` still serves the same-process lightweight rebuild; the plugin cache tracks move/resize live and wins on the next `window_ready`, so the two agree.
- **Save before hiding or destroying the window.** Tauri runs the app-level `CloseRequested` handler before window-level plugin listeners, and both the close-to-tray handler and the tray lightweight toggle may destroy the window in between. Without an explicit `AppHandleExt::save_window_state` call while the window is alive, the plugin's own listener reads a destroyed window and the saved size/maximized flag stays stale (position may still look right because `Moved` updated the cache live). `lightweight_on_close` and the tray toggle therefore persist first; `start_lightweight` must not persist because its never-shown window would overwrite the previous state. Caveat: `save_window_state` iterates `webview_windows()`, which excludes the main window while it hosts embedded mini-browser webviews — move/resize still track, but the maximized flag is not refreshed in that state.
- First launch (no saved state) uses 1200×800 clamped to the primary monitor's `work_area()` minus a conservative title-bar/border allowance and centered inside it (not the full monitor rect), so the taskbar cannot cover the bottom edge. The allowance only shapes the no-state default; the plugin still restores the exact saved size. `build_main_window` keeps `center()` only as the no-monitor fallback.
- Entering lightweight mode must set its exit-guard flag and reset deep-link frontend readiness before destroying the window. Restore both flags if destruction fails; after a successful rebuild the newly attached frontend listener drains the pending link once. Backend event-listener readiness never survives WebView destruction.
- The last active coding tab IS restored on both window rebuild (lightweight-mode exit) and app restart: `AppSettings.current_sub_tab` is persisted on every tab click (`appStore.setCurrentSubTab`) and consumed by MainLayout's redirect effect via `resolveInitialTabPath` in `web/app/routeMatching.ts`. Even though `currentSubTab` looks write-only inside `appStore`, it is load-bearing — do not remove it. Cold-boot detection is route-based ("pathname matches no entry in `PAGE_ROUTES`"), because the main window always boots at `/index.html` (`WebviewUrl::default()` = `App("index.html")`), NOT `/`; gating restore on `location.pathname === '/'` silently never fires (this bug shipped once). A saved key that is hidden or no longer visible falls back to the first visible tab.

---

## OpenCode Configuration Format

迁移期说明：本节原有规则继续保留，不能弱化。实际修改 OpenCode 配置、tray 或页面交互时，还应同时阅读模块级文档：
- `tauri/src/coding/open_code/AGENTS.md`
- `web/features/coding/opencode/AGENTS.md`

### Model Selection

- OpenCode 的 `model` / `small_model` 都使用 `provider_id/model_id` 格式，例如 `openai/gpt-4o`。
- tray 选择模型时，必须沿用同一格式写回配置；不能在 tray 或页面层把它降成裸 `model_id`。
- tray 改动属于真实配置写入，不是纯展示切换；它会发出 `config-changed` 的 `"tray"` payload，并触发前端 reload。
- 具体 tray 展示、过滤和选中态细节见：
  - `tauri/src/coding/open_code/AGENTS.md`
  - `web/features/coding/opencode/AGENTS.md`

### Provider Import Semantics

- 详细 Why / Gotcha / 历史语义已迁到：
  - `tauri/src/coding/open_code/AGENTS.md`
  - `web/features/coding/opencode/AGENTS.md`
  - `web/features/coding/shared/AGENTS.md`
- 根文档只保留关键事实：
  - `favorite provider` / `导入我使用过的供应商` 不是 OpenCode 当前配置的镜像。
  - 它的产品语义是“使用过的供应商历史库 + 诊断缓存”。
  - 需要读取“当前 OpenCode provider”时，应直接读当前配置文件，而不是复用 favorite provider 库。

---

## HTTP Client Guidelines

All HTTP requests in the Rust backend MUST use the unified `http_client` module to ensure proxy settings are respected.

### Usage

```rust
use crate::http_client;
use crate::db::SqliteDbState;

// Standard request (30s timeout, auto proxy)
let client = http_client::client(&state).await?;

// Custom timeout
let client = http_client::client_with_timeout(&state, 60).await?;

// Bypass proxy (special cases only)
let client = http_client::create_client_no_proxy(30)?;

// Get proxy URL directly (for non-HTTP use cases like git)
let proxy_url = http_client::get_proxy_from_settings(&state).await?;
// Returns empty string if not configured
```

### Rules

1. **NEVER** use `reqwest::Client::new()` or `reqwest::Client::builder()` directly
2. **ALWAYS** use `http_client::client()` for requests that should respect proxy settings
3. Use `http_client::create_client_no_proxy()` only when you explicitly need to bypass proxy
4. **For non-HTTP proxy needs** (e.g., git operations, external CLI tools): Use `http_client::get_proxy_from_settings()` to retrieve the proxy URL and apply it appropriately (e.g., set environment variables like `HTTP_PROXY`/`HTTPS_PROXY`)

### Supported Proxy Formats

- HTTP: `http://proxy.example.com:8080`
- HTTP with auth: `http://user:pass@proxy.example.com:8080`
- SOCKS5: `socks5://proxy.example.com:1080`
- SOCKS5 with auth: `socks5://user:pass@proxy.example.com:1080`

### Files Using http_client

- `tauri/src/update.rs` - Update checking
- `tauri/src/settings/backup/webdav.rs` - WebDAV operations
- `tauri/src/coding/open_code/models_api.rs` - Provider model fetching
- `tauri/src/coding/skills/installer.rs` - Git operations proxy
- `tauri/src/coding/skills/commands.rs` - Git operations proxy

## Tab / Page-Key Allowlist Rules

> 新增 CLI 工具的完整分阶段流程（含本节的清单、上游调研、托盘/同步/备份/Gateway/会话各阶段与历史踩坑汇编）见 `docs/new-cli-onboarding-sop.md`。本节是规则，那份是操作手册。

Several places hardcode a list of tab or page/module keys. Adding a new tab without updating every such list can silently drop stored values or force the module into the wrong sync set. This has caused repeated cross-module regressions.

- Recurrence 1 (sidebar show/hide): `tauri/src/settings/adapter.rs` `get_sidebar_hidden_by_page` used a 7-key allowlist; new tabs (claudedesktop/hermes/dsh/oh_my_pi) were dropped on every `get_settings`, so the "hide sidebar" toggle reset after restart. Fix: read every boolean key in the stored map instead of an allowlist.
- Recurrence 2 (WSL/SSH file sync): `web/features/settings/hooks/useWSLSync.ts` / `useSSHSync.ts` `TAB_TO_MODULE` only had 7 entries; new tabs mapped to `undefined`, were dropped by `.filter(Boolean)`, and were force-pushed into `skipModules` — their config files were silently never synced to the remote. Fix: map every coding tab in `TAB_TO_MODULE` and keep `ALL_CODING_MODULES`/`ALL_MODULE_KEYS` complete.
- Recurrence 3 (issue #331, duplicate WSL sync): dsh/Hermes accepted WSL UNC config roots and resolved file mappings from them, but were absent from `runtime_location` statuses. File/MCP sync then passed `//wsl.localhost/...` to Linux `cp`. Fix: register both modules using their existing directory resolvers, refresh the cache after root saves, and derive file/MCP/Skills Direct skips from the shared backend status. First-enable sync must not trust an old frontend status snapshot.

### Authority Sources

Two distinct key sets — do not conflate:

- Sidebar-only (14 keys, coding tools only): `SIDEBAR_PAGE_KEYS` in `web/services/settingsApi.ts`, mirrored by `default_sidebar_hidden_by_page` in `tauri/src/settings/types.rs`. Order: opencode, claudecode, claudedesktop, codex, grok, geminicli, zcode, kimi, openclaw, pi, oh_my_pi, omo_native, hermes, dsh.
- visible_tabs full set (includes non-coding tools like gateway/image/ssh/wsl): `CURRENT_DEFAULT_VISIBLE_TABS` in `tauri/src/settings/adapter.rs`, mirrored by `AppSettings::default().visible_tabs` in `tauri/src/settings/types.rs` and by `defaultSettings.visible_tabs` in `web/services/settingsApi.ts`.

### When Adding or Changing a Tab

- Update the relevant authority source **and every downstream list**. Lists to re-check (grep the tab key string repo-wide, this list is not exhaustive): `web/constants/modules.tsx` `MODULES` subTabs（侧边栏显示的唯一入口——`visible_tabs` 里有但 `MODULES` 没有时 tab 会静默不显示，本次 kimi 集成即踩到此坑）, `web/features/settings/pages/GeneralSettingsPage.tsx` `CODING_TABS`（设置页「模块显示」的**左侧**那行 chip，也是拖拽排序基准；漏了会让该 tab 在设置页完全不可见、无法开关或排序，kimi 再次踩到。右侧 `OTHER_TABS` 只放非 coding 模块，新增 CLI 不要动它）, `tauri/src/settings/types.rs` `AppSettings::default()` (visible_tabs + default_sidebar_hidden_by_page), `tauri/src/coding/runtime_location.rs` `MODULE_KEYS`, `tauri/src/coding/reapply_applied_runtime.rs` `ALL_WSL_FILE_MODULES`, `tauri/src/settings/backup/utils.rs` `ALWAYS_BACKUP_CLI_TOOLS`/`OPTIONAL_BACKUP_CLI_TOOLS`, `tauri/src/tray.rs` section builders, frontend `useWSLSync.ts`/`useSSHSync.ts`/`*SyncModal.tsx` `TAB_TO_MODULE`/`MODULE_TO_TAB`/`ALL_*`, `FileMappingModal`/`SSHFileMappingModal` module dropdowns, and the Gateway frontend CLI lists（`GatewayStatisticsView.tsx` `cliOptions`、`GatewayRequestsView.tsx` 请求筛选、`ModelPricingModal.tsx` `pricingCliKeys`、`web/features/settings/pages/GatewaySettingsPanel.tsx` `CLI_OPTIONS`、`shared/gateway/providerProfiles.ts` `normalizeGatewayProviderTool`——kimi 集成时统计页筛选/定价弹窗/normalize 三处漏注册，统计页看不到 kimi），以及 Gateway 后端 usage 读路径映射（`usage_stats.rs` 的 `cli_key_from_app_type` 和 `load_provider_names`——漏注册会让该 CLI 已落库的请求行在列表/统计查询里被静默丢弃，kimi 再次踩到）。
- A new default-visible tab must update `CURRENT_DEFAULT_VISIBLE_TABS` (full-replace migration baseline) plus `AppSettings::default().visible_tabs` in `tauri/src/settings/types.rs` and the frontend mirror `defaultSettings.visible_tabs` in `web/services/settingsApi.ts` (reused by `web/stores/settingsStore.ts`), plus the `visible_tabs_*` migration test expectations. Custom-order users are intentionally **not** force-inserted newly added tabs (see the comment in `adapter.rs`); they surface new tabs only through the full-replace baseline.
- Regression tests for this class of bug must assert that a newly added key round-trips its stored value through the full read path, not just that the default is present.
- Do not silently truncate coverage. If a list intentionally excludes some keys (e.g. a historical `PRE_*` migration baseline snapshot, or a tool that has no MCP config), leave a comment saying so.
- A module whose effective config root can be a WSL UNC path must participate in shared runtime-location status and refresh that status after directory changes, even if its directory precedence is implemented by its own reusable resolver. Test save -> read status -> sync skip -> switch back to local as one lifecycle. Fixed-path GUI-config tools (e.g. claudedesktop) do not need registration solely because they have a tab.
