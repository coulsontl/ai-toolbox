/**
 * Shared viewport-aware dimensions for read-only config preview modals.
 *
 * Paired with `centered` on Ant Design `<Modal>` and the global
 * `.ant-modal-content { max-height: calc(100vh - 48px) }` rule in
 * `web/App.css`, these heights fill almost the entire viewport without
 * triggering an outer modal-body scrollbar.
 */
export const CONFIG_PREVIEW_MODAL_WIDTH = 'min(1000px, 92vw)';
/** Editor height for single-pane preview modals (no Tabs header). */
export const CONFIG_PREVIEW_EDITOR_HEIGHT = 'max(360px, calc(100vh - 150px))';
/** Editor height for tabbed preview modals. */
export const CONFIG_PREVIEW_TABS_EDITOR_HEIGHT = 'max(360px, calc(100vh - 210px))';
/** Editor height for tabbed preview modals with an extra 1-line hint above the editor. */
export const CONFIG_PREVIEW_TABS_HINT_EDITOR_HEIGHT = 'max(340px, calc(100vh - 234px))';
