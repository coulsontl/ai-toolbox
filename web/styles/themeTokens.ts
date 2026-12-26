import { theme as antdTheme } from 'antd';
import type { ThemeConfig } from 'antd';

/**
 * Single TypeScript source of truth for the refined theme tokens.
 *
 * Keep every value here in sync with the CSS custom properties in
 * `web/App.css` (`:root` and `[data-theme='dark']`). Ant Design themes,
 * standalone entry points and tests all read from this module instead of
 * duplicating literal colors, radii, heights or font stacks.
 */

// Keep these stacks identical to --font-sans / --font-mono in web/App.css.
export const THEME_FONT_SANS =
  "-apple-system, BlinkMacSystemFont, 'SF Pro Text', 'Segoe UI Variable Text', 'Segoe UI', 'Microsoft YaHei UI', 'Microsoft YaHei', system-ui, sans-serif";
export const THEME_FONT_MONO =
  "'Cascadia Mono', ui-monospace, 'SF Mono', Menlo, Consolas, 'Microsoft YaHei UI', 'Microsoft YaHei', monospace";

export const THEME_PALETTE = {
  light: {
    bgBase: '#ffffff',
    bgContainer: '#ffffff',
    bgLayout: '#f4f4f6',
    bgElevated: '#f9f9fb',
    // Modal/Drawer container surface: pure white in light so inner elevated
    // section cards and tonal headers read against it; dark keeps the elevated
    // surface so dialogs lift off the darker canvas.
    bgDialog: '#ffffff',
    bgHover: '#f1f1f4',
    bgSelected: '#eef5ff',
    textPrimary: '#1c1c21',
    textSecondary: '#4b4b53',
    textTertiary: '#68686f',
    border: '#e3e3e8',
    borderSecondary: '#d4d4dc',
    // Resting border shared by buttons, inputs, selects and filter triggers.
    borderControl: '#e3e3e8',
    primary: '#1890ff',
    primaryBtn: '#096dd9',
    primaryBtnHover: '#0958d9',
    primaryBtnActive: '#0050b3',
    windowBgRgb: { r: 255, g: 255, b: 255 },
  },
  dark: {
    bgBase: '#1a1a1e',
    bgContainer: '#232327',
    bgLayout: '#1a1a1e',
    bgElevated: '#2a2a30',
    bgDialog: '#2a2a30',
    bgHover: '#323238',
    bgSelected: '#142235',
    textPrimary: '#ededf1',
    textSecondary: '#b9b9c1',
    textTertiary: '#94949f',
    border: '#333339',
    borderSecondary: '#42424b',
    // Resting border shared by buttons, inputs, selects and filter triggers.
    borderControl: '#333339',
    primary: '#177ddc',
    primaryBtn: '#1668dc',
    primaryBtnHover: '#1554ad',
    primaryBtnActive: '#15417e',
    windowBgRgb: { r: 35, g: 35, b: 39 },
  },
};

export const THEME_RADIUS = {
  sm: 5,
  controlSm: 6,
  control: 7,
  table: 8,
  card: 12,
  modal: 12,
};

export const THEME_CONTROL_HEIGHT = {
  sm: 24,
  inputSm: 26,
  md: 28,
  lg: 32,
};

export const THEME_SWITCH_TOKENS = {
  trackHeight: 19,
  trackMinWidth: 32,
  trackPadding: 2,
  handleSize: 15,
  trackHeightSM: 16,
  trackMinWidthSM: 28,
  handleSizeSM: 12,
};

export function getWindowBackgroundRgb(
  resolvedTheme: 'light' | 'dark',
): { r: number; g: number; b: number } {
  return THEME_PALETTE[resolvedTheme].windowBgRgb;
}

export function buildAntdTheme(resolvedTheme: 'light' | 'dark'): ThemeConfig {
  const palette = THEME_PALETTE[resolvedTheme];
  const isDark = resolvedTheme === 'dark';

  return {
    algorithm: isDark ? antdTheme.darkAlgorithm : antdTheme.defaultAlgorithm,
    token: {
      // The seed stays #1890ff in both modes; darkAlgorithm derives the dark
      // colorPrimary (#177ddc) consumed by Switch tracks, selected borders and
      // focus rings without shifting the brand primary.
      colorPrimary: THEME_PALETTE.light.primary,
      fontFamily: THEME_FONT_SANS,
      fontFamilyCode: THEME_FONT_MONO,
      fontSize: 13,
      borderRadius: THEME_RADIUS.control,
      borderRadiusSM: THEME_RADIUS.sm,
      borderRadiusLG: THEME_RADIUS.card,
      controlHeight: THEME_CONTROL_HEIGHT.md,
      controlHeightSM: THEME_CONTROL_HEIGHT.sm,
      controlHeightLG: THEME_CONTROL_HEIGHT.lg,
      colorBgLayout: palette.bgLayout,
      colorBgContainer: palette.bgContainer,
      colorBgElevated: palette.bgElevated,
      colorBorder: palette.border,
      colorBorderSecondary: palette.borderSecondary,
      colorText: palette.textPrimary,
      colorTextSecondary: palette.textSecondary,
      colorTextTertiary: palette.textTertiary,
    },
    components: {
      Button: {
        // Button-level primary only: keeps `<Button type="primary">` in step
        // with `AppButton variant="primary"` (white-text contrast 5.00:1
        // light / 5.19:1 dark) without shifting the global colorPrimary used
        // by Switch tracks, selected borders and focus rings.
        colorPrimary: palette.primaryBtn,
        colorPrimaryHover: palette.primaryBtnHover,
        colorPrimaryActive: palette.primaryBtnActive,
        controlHeight: THEME_CONTROL_HEIGHT.md,
        controlHeightSM: THEME_CONTROL_HEIGHT.sm,
        controlHeightLG: THEME_CONTROL_HEIGHT.lg,
        contentFontSize: 12,
        contentFontSizeSM: 12,
        contentFontSizeLG: 13,
        borderRadius: THEME_RADIUS.control,
        borderRadiusSM: THEME_RADIUS.controlSm,
        primaryShadow: 'none',
        defaultShadow: isDark ? 'none' : '0 1px 1px rgba(0, 0, 0, 0.04)',
      },
      Form: {
        // Compact baseline shared by every antd Form (antd default is 24px).
        // Feature modules must not re-declare `.ant-form-item` row spacing.
        itemMarginBottom: 14,
      },
      Input: {
        controlHeight: THEME_CONTROL_HEIGHT.md,
        controlHeightSM: THEME_CONTROL_HEIGHT.inputSm,
        borderRadius: THEME_RADIUS.control,
        borderRadiusSM: THEME_RADIUS.controlSm,
        fontSize: 12.5,
        inputFontSize: 12.5,
      },
      InputNumber: {
        controlHeight: THEME_CONTROL_HEIGHT.md,
        controlHeightSM: THEME_CONTROL_HEIGHT.inputSm,
        borderRadius: THEME_RADIUS.control,
        borderRadiusSM: THEME_RADIUS.controlSm,
        fontSize: 12.5,
        inputFontSize: 12.5,
      },
      Select: {
        controlHeight: THEME_CONTROL_HEIGHT.md,
        controlHeightSM: THEME_CONTROL_HEIGHT.inputSm,
        borderRadius: THEME_RADIUS.control,
        borderRadiusSM: THEME_RADIUS.controlSm,
        fontSize: 12.5,
        optionFontSize: 12.5,
        // Mirrors the refined dropdown item states (the dark overrides in
        // App.css) through antd tokens so both themes share the palette.
        optionActiveBg: palette.bgHover,
        optionSelectedBg: palette.bgSelected,
        // Select/AutoComplete option lists float on the dialog surface so
        // light-mode option lists are pure white instead of #f9f9fb.
        colorBgElevated: palette.bgDialog,
      },
      Dropdown: {
        // Dropdown menus are option lists too: keep them on the dialog surface.
        colorBgElevated: palette.bgDialog,
      },
      Popover: {
        // Popovers host filter/option panels; share the white floating surface.
        colorBgElevated: palette.bgDialog,
      },
      DatePicker: {
        // Date/Time picker panels are floating option pickers as well.
        colorBgElevated: palette.bgDialog,
      },
      Switch: {
        ...THEME_SWITCH_TOKENS,
      },
      Card: {
        borderRadiusLG: THEME_RADIUS.card,
        headerFontSize: 14,
      },
      Descriptions: {
        // Bordered descriptions live inside modals/cards; keep their four
        // corners at the 8px inner-surface radius instead of 12px.
        borderRadiusLG: THEME_RADIUS.table,
      },
      Table: {
        fontSize: 12.5,
        // Tables sit inside 12px cards; derive the table radius from 8px so
        // embedded tables stay proportionate to their container.
        headerBorderRadius: THEME_RADIUS.table,
      },
      Tag: {
        borderRadiusSM: THEME_RADIUS.sm,
      },
      Modal: {
        borderRadiusLG: THEME_RADIUS.modal,
        titleFontSize: 15,
        // Modal defaults contentBg to colorBgElevated; point it at the dialog
        // surface so light modals are white while elevated stays #f9f9fb.
        contentBg: palette.bgDialog,
      },
      Drawer: {
        // Drawer styles read the alias token directly, so override it per
        // component to share the Modal dialog surface.
        colorBgElevated: palette.bgDialog,
      },
    },
  };
}
