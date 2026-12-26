---
name: AI Toolbox Design System
version: 0.2
status: source-of-truth
colors:
  primary: "#1890ff"
  onPrimary: "#ffffff"
  primaryButton: "#096dd9"
  background: "#f4f4f6"
  surface: "#ffffff"
  text: "#1c1c21"
  textSecondary: "#4b4b53"
  textTertiary: "#68686f"
typography:
  pageTitle:
    fontSize: "20px"
    fontWeight: 600
    usage: "工作台页面标题和紧凑页面头部（18–20px）。"
  sectionTitle:
    fontSize: "14px"
    fontWeight: 600
    usage: "面板、弹窗分区、设置组和表格卡片标题。"
  body:
    fontSize: "13px"
    fontWeight: 400
    usage: "默认高密度应用正文与导航项。"
  formInput:
    fontSize: "12.5px"
    fontWeight: 400
    usage: "紧凑表单输入框内容。"
  control:
    fontSize: "12px"
    fontWeight: 500
    usage: "按钮、分段切换器与紧凑搜索框文字。"
  micro:
    fontSize: "11px"
    fontWeight: 400
    usage: "微标签、分组标题、计数徽标、提示与元数据辅助文字。"
spacing:
  base: "8px"
  compactGap: "6px"
  fieldGap: "12px"
  sectionGap: "16px"
  modalPadding: "20px 24px 22px"
rounded:
  control: "7px"
  card: "12px"
  section: "16px"
  modalSection: "16px"
components:
  primaryButton:
    backgroundColor: "{colors.primaryButton}"
    textColor: "{colors.onPrimary}"
    rounded: "{rounded.control}"
    padding: "{spacing.fieldGap}"
  card:
    backgroundColor: "{colors.surface}"
    textColor: "{colors.text}"
    rounded: "{rounded.card}"
    padding: "{spacing.sectionGap}"
  modalSection:
    backgroundColor: "{colors.background}"
    textColor: "{colors.text}"
    rounded: "{rounded.modalSection}"
    padding: "{spacing.modalPadding}"
  helperText:
    backgroundColor: "{colors.surface}"
    textColor: "{colors.textTertiary}"
    rounded: "{rounded.control}"
    padding: "{spacing.compactGap}"
  secondaryText:
    backgroundColor: "{colors.surface}"
    textColor: "{colors.textSecondary}"
    rounded: "{rounded.control}"
    padding: "{spacing.compactGap}"
---

# AI Toolbox 设计系统

`DESIGN.md` 是给 AI coding agents 和开发者阅读的视觉设计系统文档。它描述 AI Toolbox 的产品调性、设计 token、布局密度、组件形态和常见 Do / Don't。

本文件不是应用运行时资源。除非某个任务明确要求建立运行时设计 token 管线，否则不要把它接入构建、主题切换、备份、同步或用户配置读写流程。

## 一句话调性

AI Toolbox 是面向长期使用的桌面端配置工作台。界面应当安静、克制、高信息密度、可靠、易扫描，服务于反复管理 Coding CLI、模型供应商、Gateway、会话、Skills、MCP、WSL/SSH、备份和图片渠道。

它不是营销站、落地页或展示型产品。不要为业务工作台创建 hero 区、大幅装饰背景、宣传式卡片组、插画主导布局或过度戏剧化的视觉效果。

## Source of Truth

- 运行时主题常量有两个共同事实源：`web/App.css` 中的亮/暗两套语义 CSS 变量，以及 `web/styles/themeTokens.ts` 中的 Ant Design 主题常量（基础 token、亮/暗表面色、字体栈、圆角与控件高度，以及 `Button / Form / Input / InputNumber / Select / Switch / Card / Descriptions / Table / Tag / Modal / Drawer` 组件 token）；`web/app/providers.tsx` 消费 `themeTokens.ts` 生成全局 `ConfigProvider` 主题。
- 亮色、暗色和 system theme 都由现有主题系统处理；新 UI 默认复用这些变量。
- AI Toolbox 的唯一默认主题是「精致冷灰画布（`--color-bg-layout`）+ 纯白卡片（`--color-bg-container`）+ 细线边框」，亮色与暗色两套 token 定义在 `web/App.css` 与 `web/styles/themeTokens.ts`。
- 弹窗与侧边栏抽屉的默认表面使用 `--color-bg-dialog`（亮色 `#ffffff`，暗色 `#2a2a30`）：Ant Design `Modal.contentBg` 与 `Drawer.colorBgElevated` 都映射到该 token。亮色下弹窗/抽屉是白底，内部的 section card 使用 `--color-bg-container` 白底（亮色 `#ffffff`，暗色 `#232327`），靠 1px 边框区分区块；不要再用 `colorBgElevated` 作为 Modal/Drawer 的容器底色。需要与弹窗/抽屉容器同色的粘性头尾条使用 `--color-bg-dialog`，不要用 `--color-bg-container` 或 `--color-bg-elevated`。
- 浮层选项列表同样使用 `--color-bg-dialog`：Ant Design `Select`（含 `AutoComplete`）、`Dropdown`、`Popover`、`DatePicker` 的 `colorBgElevated` 均映射到该 token，自绘下拉/菜单（如 `ManagementControls` 菜单）也必须用 `var(--color-bg-dialog)` 作为面板底色，亮色下所有选项列表都是纯白背景。
- 组件颜色、边框、阴影和表面都必须继续通过 `web/App.css` 的语义 CSS 变量与 Ant Design token 表达，不要在业务组件里硬编码单一亮色或暗色。
- 极淡静止阴影统一使用 `--shadow-surface`（亮色 `0 1px 2px rgba(15, 23, 42, 0.04)`，暗色 `none`），页面区块、卡片与侧边栏共用这一 token；`--shadow-card` / `--shadow-card-sm` / `--shadow-container` 是它的兼容别名。
- 按钮、输入框、下拉与筛选触发器等控件的静止边框统一使用 `--color-border-control`（亮色 `#e3e3e8`，暗色 `#333339`），输入框默认边框不要再用更深的 `--color-border-secondary`。
- 字体通过 `--font-sans` / `--font-mono` 平台字体栈变量统一提供（`themeTokens.ts` 中的字体栈常量与 `web/App.css` 逐字一致），业务样式优先使用 `var(--font-sans, ...)` / `var(--font-mono, ...)` 或继承正文，不要声明局部字体家族。
- frontmatter 只保留可被 `@google/design.md` lint 识别的核心颜色快照和组件 token；业务实现仍必须使用对应 CSS 变量和 Ant Design token，不要把这些快照硬编码进组件。快照中 `primary` 是全局品牌主色 `#1890ff`（`colorPrimary`，用于选中态、焦点环与开关轨道）；主按钮底色单独记为 `primaryButton: #096dd9`（对应 `Button.colorPrimary` 亮色值），因为白字在 `#1890ff` 上对比度仅 3.24:1，低于 `@google/design.md` lint 要求的 WCAG AA 4.5:1。
- `AGENTS.md` 负责工程规则、模块边界、数据语义和验证要求；本文件负责视觉调性、设计 token、组件形态和界面密度。
- 如果本文件与更近作用域的模块级 `AGENTS.md` 冲突，模块级文档的行为语义优先；颜色、密度、圆角、层级和组件视觉默认继续遵循本文件。

## 使用与校验

- 修改前端可见 UI 前，agent 必须先完整阅读本文件，再阅读目标模块的 `AGENTS.md` 和相关代码。
- UI 方案需要明确落到本文件的调性、布局密度、token、组件形态和 Do / Don't，不要只写“沿用现有风格”。
- 修改本文件后运行 `pnpm design:lint`。该命令使用 Google `@google/design.md` CLI 校验 `DESIGN.md` 的格式和可识别设计 token。
- 仅修改业务 UI 代码时，不强制运行 `pnpm design:lint`；但仍必须按本文件做亮色、暗色、长文本、空态、加载态和交互状态自查。

## 视觉原则

- 优先清晰和可维护，而不是新奇视觉。
- 优先紧凑但可读，而不是稀疏留白。
- 优先状态可扫读，而不是状态强打断。
- 优先一致组件语言，而不是每个模块重新发明一套样式。
- 优先真实数据和真实空态，而不是伪造图表、占位指标或装饰性内容。

避免单一色相铺满页面、装饰性渐变球、玻璃拟态背景、过大的圆角、嵌套卡片和与当前产品气质不一致的品牌化营销布局。

## 色彩

所有可见 UI 颜色必须使用现有 CSS 变量或 Ant Design token。不要在业务组件里硬编码只适用于亮色或暗色的颜色。

主色只用于少量关键位置：

- 主按钮和主操作。
- 选中态、焦点态和当前导航。
- 需要明确强调的链接或状态。

状态色必须表达真实语义：

- `success`：已连接、已启用、健康、完成、安全恢复。
- `warning`：降级、部分成功、等待、冷却中、需要关注。
- `error`：失败、阻塞、危险操作、不可用、无效输入。

不要用状态色做大面积装饰背景。状态色背景应低饱和，正文和边框必须保持足够对比度。

## 字体与文字层级

工作台界面使用紧凑、统一的文字层级，并共享 `web/App.css` 中的平台字体栈：

- `--font-sans`：`-apple-system, BlinkMacSystemFont, 'SF Pro Text', 'Segoe UI Variable Text', 'Segoe UI', 'Microsoft YaHei UI', 'Microsoft YaHei', system-ui, sans-serif`，用于界面标题、正文和控件。
- `--font-mono`：`'Cascadia Mono', ui-monospace, 'SF Mono', Menlo, Consolas, 'Microsoft YaHei UI', 'Microsoft YaHei', monospace`，用于配置、代码、模型 ID 和路径等需要对齐的文本。

统一字号标尺：

- 页面标题：`18–20px / 600`（Ant Design `Typography.Title level={4}` 级别；常规工作台页使用 20px，紧凑页头可使用 18px）
- 分区标题：`14px / 600`
- 正文与导航项：`13px / 400`
- 表单输入框：`12.5px / 400`
- 按钮、分段切换器与紧凑搜索框：`12px / 400–500`
- 微标签、分组标题、计数徽标、提示与元数据：`11px / 400–600`；计数徽标在非选中态也必须保持足够对比度，不得退化到低对比的三级文字色

不要在仪表盘、卡片、弹窗、侧栏、表格和设置面板里使用 hero 级字号。长标签优先换行或压缩布局，不要让文字覆盖邻近内容。单行截断文字的行高约束见「图标与操作」。

## 布局

AI Toolbox 的核心页面应当像工作台，而不是内容网站。

优先使用：

- 表格：请求记录、统计、历史、定价、可比较记录。
- 紧凑列表或卡片：供应商、Skills、MCP、分组管理项。
- 横向表单行：弹窗和设置分区里的常规字段。
- 分栏工作台：会话详情、主从视图、列表加详情。

不要把卡片放进卡片。页面分区应是自然布局或全宽区域；卡片只用于重复项、弹窗分区和真正需要框定的工具表面。

固定格式 UI 必须有稳定尺寸。工具栏、图标按钮、计数器、标签、卡片标题、表格单元格和加载态不应因为 hover、动态内容或文字长度导致布局跳动。

浏览长列表时，页面级工具栏应冻结在固定顶栏正下方，使用 `position: sticky` 和内容区 `top: 0`，并带不透明背景。`--content-top-offset` 只负责 `main` 的顶部留白，不要再写进 sticky `top`。冻结范围只属于当前分区或当前页；分区滚出视口后必须自动解冻。不要用 `position: fixed` 把工具栏钉死在窗口上，也不要让嵌套 Collapse、弹窗或抽屉里的工具栏再叠一层冻结栏。

## 弹窗

默认使用 Ant Design Modal 原生 chrome。不要重度覆盖 `.ant-modal-container`（Ant Design 6 的弹窗内容容器）、历史版本使用的 `.ant-modal-content`、`.ant-modal-header`、`.ant-modal-footer` 或 `.ant-modal-close`。

antd Modal 内容区本身已自带内边距（非 wireframe 模式下由 `.ant-modal-container` / 历史 `.ant-modal-content` 的 `contentPadding` 承担，`.ant-modal-body` 默认无额外 padding）。不要在 `styles.body` / `.ant-modal-body` 上再叠加一层 padding，也不要给弹窗内容外层容器重复加 padding——否则会形成双重内边距，让预览编辑器、表格等内容间距过大。同理，自身已带 padding 的容器（如 Card、编辑器、section card）内部不要再套一层带 padding 的包装。需要微调内容间距时，优先使用内容自身或子元素的 margin。

全站圆角层级固定为：Card / Modal `12px`（`Card.borderRadiusLG: 12`、`Modal.borderRadiusLG: 12`，页面级 `.ant-collapse` 卡片同为 `12px`）、Table / Descriptions `8px`（`Table.headerBorderRadius: 8`、`Descriptions.borderRadiusLG: 8`）、控件 `6–7px`（Input / Select / Button / SegmentedTabs 等 `borderRadius: 7`、`borderRadiusSM: 6`）、弹窗内 section card `16px`。不要新增其它圆角档位。

普通弹窗只做必要 body padding 调整。高弹窗依赖 `web/App.css` 中的全局 viewport-safe modal 规则（Ant Design 6 的 `.ant-modal-container`；历史版本为 `.ant-modal-content`），不要重新添加一次性的 `top` 偏移或 max-height hack。

- 标准供应商表单与主要设置弹窗的宽度统一引用 `web/components/common/modalLayout.ts` 的 `STANDARD_FORM_MODAL_WIDTH`（`min(920px, 92vw)`），禁止在各弹窗里散落硬编码像素宽度；`scripts/verify-form-modal-layout.mjs` 守护供应商弹窗必须引用该常量。
- 只读配置预览弹窗统一引用 `web/components/common/configPreviewLayout.ts` 的宽度与高度常量，并在 `<Modal>` 上开启 `centered`，不要各自写 `calc(75vh - …)` 之类的局部尺寸。
- 提示词与通用配置等编辑器类弹窗统一开启 `centered`，宽度引用 `web/components/common/modalLayout.ts` 的 `STANDARD_FORM_MODAL_WIDTH`，编辑器高度引用同一文件的 `PROMPT_EDITOR_MODAL_HEIGHT` / `PROMPT_EDITOR_MODAL_MULTI_TARGET_HEIGHT` / `COMMON_CONFIG_EDITOR_HEIGHT` / `COMMON_CONFIG_FORM_EDITOR_HEIGHT`，并给编辑器传 `resizable={false}` 让 CSS 视口高度生效；不要在弹窗里写死 320 / 400px 固定像素高度。

弹窗内普通分区使用 section card（使用 `--color-bg-container` 白底：亮色 `#ffffff`、暗色 `#232327`，靠 1px 边框区分区块；粘性头尾条仍使用 `--color-bg-dialog`）：

```less
.sectionCard {
  border: 1px solid var(--color-border);
  border-radius: 16px;
  background: var(--color-bg-container);
  padding: 18px;
  box-shadow: none;
}
```

可折叠弹窗分区必须看起来像一个完整 section，而不是多个嵌套卡片。折叠内容不能只通过 `opacity`、`max-height` 或 `overflow` 隐藏后仍保留可聚焦控件。

弹窗内（含被弹窗直接挂载的子组件）**禁止使用 Ant Design `<Alert>`**：antd `<Alert>` 在带 `description` 时会切换为 24px 巨型图标和大号内边距，显著侵占编辑器和表单的垂直空间；单行形态也偏松散。弹窗内的信息/警告/错误/成功提示条一律使用自绘紧凑组件 `web/components/common/InlineNotice`（14px `lucide-react` 图标、`padding: 8px 10px`、`border-radius: 6px`、`12px` 主文 + `11px` 辅助说明、全量使用 `var(--color-status-*)` 语义变量）。本规则由 `scripts/verify-modal-alert.mjs`（`pnpm run test:modal-alert`）机械守护。

## 表单

弹窗表单默认优先横向布局：左侧 label，右侧输入或值。**例外：模型表单 / 模型弹窗统一使用 `MODEL_FORM_LAYOUT`（`vertical`，常量在 `web/features/coding/shared/modelFormLayout.ts`）纵排**，让 JSON 编辑器、能力开关行与成对数值字段占满弹窗宽度；供应商表单仍默认横向。

紧凑字段行推荐：

```less
.formFieldRow {
  display: grid;
  grid-template-columns: 108px minmax(0, 1fr);
  gap: 12px;
  align-items: center;
}
```

窄视口可以堆叠为单列。只有单字段快速输入、超长 label 或非常窄的容器才优先使用垂直布局。

- 全站表单间距已有统一基线：全局 `ConfigProvider` 配置了 `Form.itemMarginBottom = 14`，`web/App.css` 统一了 `.ant-form-item-extra`（`margin-top: 4px; min-height: 0`）与弹窗表单末项清零。业务弹窗不要再各自重复定义 `.ant-form-item` 基础行距；确有局部差异时才在模块样式里覆写。
- `<Form.Item>` 的静态辅助说明一律使用 `extra`，禁止使用不带 `validateStatus` 的 `help`：antd 的 `help` 会动态注入负边距抵消底距导致贴死下一行，并且会屏蔽 `rules` 必填校验报错。本规则由 `scripts/verify-form-modal-layout.mjs`（`pnpm run test:form-modal-layout`）机械守护。

保存 optional 字段时，UI 不应因为视觉简化把“用户清空字段”和“字段缺失”混为一谈；具体数据语义继续遵守 `AGENTS.md` 和模块文档。

## 卡片

Provider、配置、Skills、MCP 和管理卡片应保持一致结构：

- 头部紧凑。
- 标题在前。
- metadata 紧跟标题，不要被推到最右侧形成大空隙。
- 状态和主操作容易扫读。
- 重复卡片默认使用 `var(--color-border-card)` 和 `var(--shadow-surface)`。
- 列表卡片（antd `Card` / `.ant-collapse` 卡片）圆角为 `12px`（`Card.borderRadiusLG: 12`）；紧凑卡片网格（`ProviderCompactCard`）为 `10px`（Skills 口径）。不要再按旧的 `8px` 卡片圆角实现或验收。

选中或已应用状态可以使用 `var(--ant-color-primary)` 强调边框。Gateway 主供应商或 failover 状态可以使用语义状态色，但必须代表真实状态。

不要把普通卡片边框改成 `var(--color-border-card-subtle)`；它对高频管理页面过弱，容易失去层级。

## 表格与日志

请求、统计、定价、历史和诊断列表应保持高密度表格或类表格布局。

亮色预览下仅页面级白底区块去掉外框；位于白底区块内部的子区块（嵌套折叠面板、卡片、表格等）继续保留边框。区块内嵌的表格保留 1px 外边框与 8px 圆角（`var(--color-border)`），本身就是独立白底表格区块的表格不额外加边框。

列表只展示摘要。大块 request body、response body、headers、完整 JSON、attempt 明细和 trace 详情应放在详情弹窗或详情面板中。

空态必须表达真实情况。没有数据就显示空态，不要造假数据填图表或列表。

## 管理页面

Skills 和 MCP 管理页面需要容纳几百项。设计时必须考虑性能、扫描效率和批量操作。

优先使用：

- 轻量原生控件和共享 management 组件。
- 搜索、分组、筛选、选择模式和批量操作。
- 虚拟滚动或稳定网格尺寸。
- 高密度卡片和清晰 metadata。

避免在高频列表控件中过度使用重型 Ant Design 组合件。复杂弹窗、表单和表格可以继续使用 Ant Design。

## Gateway 页面

Gateway 是运维型工作台，不是装饰性报表。

使用紧凑 Tab、状态 badge、高密度表格和明确的错误/健康文案。failover、usage-log-recorded 等后台事件只应静默刷新数据，不应弹全局 notification 打断用户。

Gateway 辅助说明文字统一使用 `font-size: 11px` 和 `var(--color-text-secondary)`（不要再使用 `10px` / `var(--color-text-tertiary)` 的旧口径）。

## 会话详情

会话详情是 workbench。使用结构化导航、紧凑消息渲染、清晰工具块、搜索和滚动定位。

普通 user/assistant 文本应保持轻量。tool、thinking、system、summary、image、unknown 等块可以使用紧凑 renderer card。

不要把每条消息都渲染成大型编号日志卡片。不要把工具卡片包在普通文本气泡里。

## 图标与操作

### 按钮密度与文字留白

高信息密度不等于把按钮压扁。按钮高度以共享控件基线为准：

- **紧凑工具条 / 卡片操作**：`26–28px` 高，`padding: 0 10px`，`border-radius: 6–7px`，文字 `12px / 20px`（`500` 字重），图标与文字间距 `6px`。统一使用 `AppButton`（`sm 26px` / `md 28px` / `lg 30px`）与 `AppIconButton`（`26×26px` / `28×28px`），不要在 feature 样式里手写重复的 `.actionButton` / `.iconButton`。
- **常规表单 / 弹窗按钮**：高度 `28px`（Ant Design 全局 `controlHeight: 28`，`Button.controlHeight: 28`，`contentFontSize: 12`）。弹窗底部主次按钮使用 antd 默认 `28px` `<Button>`，或 `AppButton size="lg"`（`30px`）；不要再写 `30–32px` 旧基线。
- `size="small"` 只用于确实受表格行高或密集工具栏约束的操作；任何尺寸下都不要把过大的文字塞进过矮的按钮，若字形贴近上下边框应增大按钮或减小字号（按钮文字统一 `12px`）。
- “添加规则”“添加条目”等次级操作默认按内容宽度展示、靠近所属列表；不要因为父容器是纵向 flex 就拉伸为整行细长边框按钮。只有真正需要整行点击的选择项、移动端主操作等场景才使用全宽按钮。
- “管理规则”“查看详情”等分区入口优先使用小图标配文字的轻量按钮，保留 hover、键盘 focus 和 disabled 状态；不必全部包成普通灰边框按钮。
- 删除、更多等图标操作使用 `AppIconButton` 保持 `26×26px` / `28×28px` 的稳定命中区域。hover 不改变宽高、padding 或字重，避免布局跳动。
- 圆角、颜色、边框和交互状态继续复用现有主题 token，不增加装饰性渐变或阴影。不要为单个页面覆盖整站 Ant Design 按钮样式。

固定选项的下拉框必须容纳最长选项文字、箭头和内边距，例如“正则表达式”不能显示成“正则表…”。优先给控件足够的最小宽度，窄窗口再换行排列；省略号只用于长度不可预测的数据值，并提供完整内容的查看方式。

同一字段的标题与辅助说明放在同一文字组，内部使用 2–4px 间距；字段组之间才使用 8–12px 间距。不要将说明拆成独立布局行后重复叠加 section gap，造成标题和说明脱离。

操作区下方的说明属于独立内容组，与上方按钮或工具栏保留 8–12px 的外部间距，默认使用 12px。按钮内部 padding 不能替代这段间距；也不能套用标题与副标题之间的 2–4px。尤其要检查 Tabs 内容末尾的按钮与 Tabs 外说明，二者不在同一个 gap 容器内时需显式设置间距，不能让说明紧贴按钮边框。

验收除检查“不溢出”外，还要在真实父级设置分区或工具栏中检查按钮文字留白、固定标签完整显示、内容宽度按钮、亮暗主题和窄窗口；孤立组件截图不能代替真实容器检查。

常见操作使用 `lucide-react` 图标：保存、下载、刷新、搜索、关闭、复制、展开、收起、设置、撤销、重做等。

图标按钮需要可理解的 tooltip。只有在命令不清晰或危险操作时才使用文字按钮补充语义。

不要为常见工具操作手写 SVG。

### 设置项与紧凑工具条控件尺寸（分段切换器 / 紧凑输入框 / 齐平工具按钮）

设置行、卡片工具栏和列表过滤区统一使用下面这套紧凑尺寸，确保 `Segmented`、搜索框和次级按钮并排时视觉齐平：

- **分段切换器（Segmented，用于设置行二选一/多选一、列表视图/分类切换）**：统一使用共享组件 `web/components/common/SegmentedTabs`（`ManagementSegmented` 为其向后兼容的薄包装，仅用于管理页旧调用点；新代码直接使用 `SegmentedTabs`），**全仓禁止新增 antd `<Segmented>`**。`GatewayPage` 顶栏右上角的视图切换器是自绘的 `34px` `.tabButton`（`GatewayPage.module.less`），不属于 antd `<Segmented>`，不要把它当作使用 antd `<Segmented>` 的例外。分段切换器**不加外边框**，靠比页面/卡片底面深一阶的实感滑槽区分轮廓（亮色约 6% 墨色混合底，暗色约 7% 白色混合底）；外槽 `padding: 2px`、`border-radius: 7px`（外总高 `26px`），选项 `height: 22px`、`padding: 0 10px`、`border-radius: 5px`、`font-size: 12px`、`line-height: 20px`；选中滑块用纯白/暗色抬升底 + 轻阴影与 `0.5px` 柔边，避免套双层边框。
- **紧凑搜索 / 筛选输入框（用于卡片工具栏、模型查找、列表过滤、设置行内短输入）**：参考 Magpie 紧凑规格，`height: 26px`（最大不超过 `28px`），`padding: 0 9px`，`border-radius: 7px`，`border: 1px solid var(--color-border-secondary)`（或等价柔边），`font-size: 12px`，聚焦时边框切换为主色；不要在紧凑工具条或小卡片内放置 32px/36px 大号输入框。
- **紧凑工具条次级按钮**：与分段切换器或 26px 搜索框并排在同一工具条时，保持 `height: 26–28px`、`padding: 0 10px`、`border-radius: 6–7px`、`font-size: 12px`、`line-height: 20px` 视觉齐平；独立表单、弹窗底部主次按钮使用 antd 默认 `28px` 或 `AppButton size="lg"`（`30px`）。
- **单行截断文字行高约束**：凡带 `overflow: hidden` / `text-overflow: ellipsis` 的单行文字（侧栏导航项、紧凑标签/徽章等），禁止使用 `line-height: 1`，13px 导航项行高至少 `20px`，10–12px 紧凑徽章行高至少 `16px`，防止裁切英文降部（`g/y/p/q/j`）。

### 新增/修改 UI 必选组件决策表

> 所有业务页面 UI 组件统一从 `@/ui` 导入，禁止直接 `from 'antd'`；缺能力时在 `web/ui/` 内扩展。

新增或修改任何可见 UI 前先按本表选型，不得在 feature 里另起一套控件或样式：

| 场景 | 必选实现 | 约束 / 备注 |
|---|---|---|
| 紧凑工具条 / 卡片操作按钮 | `AppButton` / `AppIconButton`（`web/components/common/AppButton`） | 禁止手写重复的 `.actionButton` / `.iconButton`；`AppButton` 三档 `sm 26px` / `md 28px` / `lg 30px`，`AppIconButton` `26×26px` / `28×28px` |
| 独立表单 / 弹窗底部按钮 | AntD `<Button>`（默认 `28px`）或 `AppButton size="lg"`（`30px`） | 不要写 `30–32px` 旧基线，也不要为单个页面覆盖全局按钮样式 |
| 独立受控设置项开关 | `AppSwitch`（`md 32×19` / `sm 28×16`，品牌蓝） | 用于设置行、工具栏等非 `Form.Item` 场景，语义为 `role="switch"` |
| `Form.Item` 托管开关 | AntD `<Switch>` | 已由全局 token 统一尺寸为 `32×19` / `28×16` |
| 工具条 / 列表过滤 / 弹层搜索框 | `AppSearchInput`（`26px`） | 自带 IME 守卫与 `Esc` 清空；不要在紧凑工具条里放 32px/36px 输入框 |
| 外部会 `form.setFieldsValue` 回写的表单字段 | `ImeSafeInput` / `ImeSafeAutoComplete` | 只给会被外部回写的字段使用，避免 WKWebView 打断 IME 组合 |
| 普通弹窗表单输入框 | AntD `<Input>`（已统一 `28px / 12.5px`）或 `AppInput` | 普通表单字段不要无脑替换成 `ImeSafeInput` |
| 分段切换（二选一 / 多选一 / 筛选 Tab） | `SegmentedTabs`（`web/components/common/SegmentedTabs`） | 禁止导入 antd `<Segmented>`；`ManagementSegmented` 仅作管理页兼容薄包装，新代码优先 `SegmentedTabs` |
| 弹窗内提示条 | `InlineNotice`（`web/components/common/InlineNotice`） | 禁止 antd `<Alert>`（`scripts/verify-modal-alert.mjs` 机械守护） |
| 字体 / 颜色 / 圆角 | `var(--font-sans)` / `var(--font-mono)` / `var(--color-*)` / `var(--ant-*)` | 禁止硬编码亮暗色和未定义变量（如 `--color-text`、`--font-family-mono`） |

### 共享基础控件（`web/components/common/`）

跨页面复用的紧凑控件统一从 `web/components/common/` 引入，不要在 feature 里重新实现一套尺寸、圆角或状态样式。控件尺寸参考 Magpie 的精致紧凑基线，激活色与焦点色必须继续使用 AI Toolbox 品牌蓝 `var(--ant-color-primary, var(--color-primary))`，不得硬编码单一亮/暗色。

- **`SegmentedTabs`**：全仓紧凑分段切换器的唯一实现（`ManagementSegmented` 只是管理页兼容薄包装；全仓禁止新增 antd `<Segmented>`）。外槽 `26px` 高、选项 `22px` 高、`12px / 20px` 文字；支持 `ArrowLeft` / `ArrowRight` 循环切换、`Home` / `End` 跳到首尾未禁用项，并配合 roving `tabIndex` 移动焦点；非选中计数徽标使用 `var(--color-text-secondary)` 保证小字号可读。
- **`AppSwitch`**：设置项开关，语义为 `role="switch"` + `aria-checked`。尺寸分 `md`（`32×19px`，滑块 `15px`）与 `sm`（`28×16px`，滑块 `12px`）；关闭轨道使用 `var(--color-border-secondary)`（暗色为 `color-mix(in srgb, #ffffff 18%, var(--color-bg-container))`），开启轨道与焦点态使用品牌蓝；支持 `disabled`（`opacity: 0.48`）与 `loading`（滑块内微旋点并阻止点击）。
- **`AppButton` / `AppIconButton`**：紧凑工具条、设置行和卡片操作按钮。`AppButton` 支持 `default` / `primary` / `subtle` / `ghost` / `danger` 五种 variant，以及 `sm`（`26px`）/ `md`（`28px`）/ `lg`（`30px`）三档高度；统一 `12px / 20px`、`500` 字重、`white-space: nowrap`，默认带极轻的 `default` 表面与细边框，按下时 `scale(0.98)`。`AppIconButton` 保持 `26×26px` / `28×28px` 稳定命中区域，支持 `ghost` / `default`、`danger` 与 `loading`，未传 `aria-label` 时自动回退到 `title`。独立表单和弹窗底部主次按钮使用 antd 默认 `28px` `<Button>` 或 `AppButton size="lg"`（`30px`）。
- **`AppInput` / `AppSearchInput`**：紧凑输入框与工具条搜索框，统一 `7px` 圆角、`1px` 细边框，聚焦时边框切换为品牌蓝并叠加 `0 0 0 2px color-mix(in srgb, var(--ant-color-primary, var(--color-primary)) 16%, transparent)`。`AppInput` 支持 `sm`（`26px` / `12px`）与 `md`（`28px` / `12.5px`）、`prefix` / `suffix`、`allowClear` 与 `invalid`；`AppSearchInput` 默认 `sm`，自带 `14px` `Search` 图标、有值时的 `X` 清除按钮以及轻量 IME composition 守卫（组合期间不向外部上报 preedit，`compositionend` 时提交一次）。
- **`InlineNotice`**：弹窗及其直接挂载子组件内的唯一紧凑提示条，取代 antd `<Alert>`；尺寸与语义颜色见「弹窗」。

## 可访问性

亮色、暗色和 system theme 下都必须可读。重要状态不能只靠颜色表达。

焦点态必须可见。不要移除 outline，除非提供同等清晰的 token-based focus style。

折叠内容里的交互控件不能在隐藏状态继续被键盘聚焦。

长文本、长模型名、长路径、长供应商名和长错误信息必须在容器内稳定处理，不能覆盖相邻内容。

## Do

- 使用 `var(--color-*)` 和 Ant Design token。
- 使用 CSS Modules + Less。
- 使用紧凑、稳定、可扫读的布局。
- 让 metadata 靠近标题。
- 弹窗表单默认横向布局；模型表单统一纵排（`MODEL_FORM_LAYOUT`）。
- 分段切换只用 `SegmentedTabs`，弹窗内提示只用 `InlineNotice`。
- 同时检查亮色和暗色主题。
- 用真实空态表达无数据。
- UI 文案保持短、准、操作性强。

## Don't

- 不要在 feature 样式里硬编码浅色或暗色颜色。
- 不要为工作台页面做 landing page 或 hero 区。
- 不要使用装饰性渐变球、bokeh、玻璃拟态背景。
- 不要卡片套卡片。
- 不要用过大的圆角和松散留白稀释信息密度。
- 不要为单个页面引入一套新的视觉系统。
- 不要为了局部差异新增全局 Ant Design 配置。
- 不要让文字重叠、关键状态被截断或动态内容导致布局跳动。
