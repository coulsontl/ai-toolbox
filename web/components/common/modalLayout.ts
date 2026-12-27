/**
 * Shared widths and heights for standard desktop workbench modals.
 *
 * Provider forms, settings modals and editor modals import these constants
 * instead of hardcoding per-file pixel sizes, so resizing stays a single-line
 * change.
 */
export const STANDARD_FORM_MODAL_WIDTH = 'min(920px, 92vw)';

/**
 * Wider modal width for two-column workbench modals (priority list on the
 * left, detail editor on the right) that need more horizontal room than the
 * standard form width.
 */
export const WIDE_WORKBENCH_MODAL_WIDTH = 'min(1120px, 92vw)';

/**
 * Viewport-aware editor heights for modal-hosted editors (MarkdownEditor /
 * JsonEditor / TomlEditor). Pair them with `resizable={false}` so the CSS
 * height string is honored directly and the modal body does not need its own
 * scrollbar.
 */

/** Single-file global prompt modal and OpenCode agent prompt modal. */
export const PROMPT_EDITOR_MODAL_HEIGHT = 'max(360px, calc(100vh - 300px))';

/** Global prompt modal with the extra target-file selector row. */
export const PROMPT_EDITOR_MODAL_MULTI_TARGET_HEIGHT = 'max(360px, calc(100vh - 348px))';

/** Common-config modal whose body is just the editor plus notices. */
export const COMMON_CONFIG_EDITOR_HEIGHT = 'max(360px, calc(100vh - 280px))';

/** Common-config modal with extra form controls above/alongside the editor (e.g. Kimi). */
export const COMMON_CONFIG_FORM_EDITOR_HEIGHT = 'max(320px, calc(100vh - 360px))';
