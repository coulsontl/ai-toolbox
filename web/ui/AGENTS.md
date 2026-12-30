# UI Export Gateway (`web/ui/`)

## 一句话职责

- 全仓业务代码唯一允许使用的 UI 组件出口 `@/ui`，并把 Ant Design 依赖收口到这一层网关内。

## Source of Truth

- `web/ui/index.ts` 是业务 UI 导出清单的唯一事实源；`web/ui/Modal.tsx`、`web/ui/Tooltip.tsx` 与 `web/ui/Drawer.tsx` 是仅有的默认行为封装。
- `web/ui/Drawer.tsx` 定义 `DEFAULT_DRAWER_Z_INDEX = 850`，为全仓 `Drawer` 提供统一默认 `zIndex`；调用方仍可显式传 `zIndex` 覆盖。`Modal` 不设默认 `zIndex`，保持 Ant Design 原生 `1000` 与 `ZIndexContext` 递增语义。
- 全仓 z-index 分层约定：`<=60` 页面吸顶/布局 → `850` Drawer → `900/950` Drawer 内浮层与嵌套弹窗 → `1000` 标准 Modal → `1050/1100/1200` 二/三级同级弹窗 → `1300` 应用级弹窗 → `2000+` 静态 `confirm` / `message` / `notification`。
- 弹窗尺寸事实源仍是 `web/components/common/modalLayout.ts` 与 `web/components/common/configPreviewLayout.ts`，`Modal` 只消费这些常量。
- 直调 `antd` 的存量例外已清零：`scripts/legacy-antd-imports-baseline.json` 当前为 `[]`（0 存量），业务层与布局层 100% 通过 `@/ui` 导入；仅下方永久边界文件允许直接导入 `antd`。

## 核心设计决策（Why）

- **三层导出策略，避免无意义套壳**：
  - Tier 1：AI Toolbox 自有强约束原语（`AppButton`、`AppSwitch`、`AppInput`、`SegmentedTabs`、`InlineNotice`、`Modal` 等）与布局常量，业务必须优先使用。
  - Tier 2：语义默认封装（`Tooltip` 默认 `mouseEnterDelay=0.25`，`Drawer` 默认 `zIndex = DEFAULT_DRAWER_Z_INDEX (850)`，`Button` / `Input` / `Select` / `Table` 等视觉由 `web/styles/themeTokens.ts` 全局统一）。只做有跨页面价值的默认值，不重复包装无差异组件。
  - Tier 3：布局、表单、反馈与低频组件的透明统一出口，保留 Ant Design 原始 API 与类型。
- 业务页面统一从 `@/ui` 导入，不直接依赖 `antd`，便于全局行为调整、按需收口与后续升级；`Modal` 用 `preset` 固化标准宽度并默认居中，减少各弹窗重复声明。
- 永久允许直接导入 `antd` 的边界仅限 `web/ui/**`、`web/styles/themeTokens.ts`、`web/app/providers.tsx`、`web/app/RecoveryApp.tsx`、`web/features/auth/PanelAuthGate.tsx` 与 `web/components/common/**`。

## 扩展规则

- 业务页面缺少组件或能力时，在本目录新增/扩展封装并从 `web/ui/index.ts` 导出，禁止业务页绕过 `@/ui` 直接 `import ... from 'antd'`。
- 新增导出优先保持透明透传；只有存在明确跨页面默认值或约束时才升级为封装，避免只为改名增加一层薄壳。
- 扩展时同步补充 `web/test/ui/index.test.ts` 的导出与行为断言。

## Gotchas

- **禁止导出 `Segmented`**：全仓统一使用 `SegmentedTabs`，`scripts/verify-design-system.mjs` 规则 5 同时检查 `antd` 与 `@/ui` 的导入。
- **Drawer 默认 `zIndex = 850` 低于 Modal 的 `1000`**：顶层同级 `Modal` 与 `Drawer` 默认 `z-index` 在 Ant Design 6 中同为 `1000`，`Modal` 先挂载进 `document.body` 时后挂载的 `Drawer` 会盖住它，因此统一把业务 `Drawer` 降到 `850`。`Drawer` 内的浮层与嵌套弹窗应落在 `900/950` 区间；不要删除 `Drawer.tsx` 的默认值或把现有显式 `zIndex`（`1050/1100/1200/1300` 等）改低。z-index 分层见上文 Source of Truth。
- **Modal-on-Modal 必须嵌套在父 `<Modal>` 内**：由父弹窗打开的子弹窗要写在父 `<Modal>` 内部（并放在父 `</Form>` 之外，避免 React Portal 合成事件向上冒泡触发表单提交），才能继承 `ZIndexContext`；如果写成同级兄弟节点且依赖 `destroyOnHidden` 的父弹窗保持打开，子弹窗会卸载或层叠错乱。仅当父弹窗会在子弹窗打开期间关闭并卸载子树时，才改用显式 `zIndex` 的同级写法。
- **`Alert` 仍受弹窗禁令约束**：`@/ui` 透传导出 `Alert` 只供非弹窗场景使用；弹窗及其直接挂载子组件必须使用 `InlineNotice`，`scripts/verify-modal-alert.mjs` 已同时拦截来自 `antd` 与 `@/ui` 的 `Alert`。
- 规则 6 的弹窗尺寸守卫同时接受显式宽度常量与 `preset="form"` / `preset="preview"`，但显式 `centered={false}` 会破坏预设约定并报错。
- `scripts/verify-design-system.mjs` 规则 8 守护 `antd` 直调边界：基线当前为空数组 `[]`，业务层与布局层 0 直接导入 `antd`；新增直调（永久边界除外）或向基线新增条目都会报错，基线若出现条目也会因迁完未移除而报错。

## 最小验证

- 修改本目录后至少运行：`pnpm exec tsc --noEmit`、`pnpm test`（含 `verify-design-system.mjs`、`verify-form-modal-layout.mjs`、`verify-modal-alert.mjs` 与 `web/test/ui/index.test.ts`）。
- 涉及构建入口或导出面变化时运行 `pnpm run build`。
