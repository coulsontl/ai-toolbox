/**
 * Interface zoom helpers shared by the desktop settings UI and the embedded
 * native webview coordinate mapping.
 */

export const DEFAULT_UI_ZOOM = 100;
export const MIN_UI_ZOOM = 80;
export const MAX_UI_ZOOM = 150;
export const UI_ZOOM_OPTIONS = [
  80, 85, 90, 95, 100, 105, 110, 115, 120, 125, 130, 135, 140, 145, 150,
] as const;

/** Normalize a persisted or requested zoom percentage into an integer in range. */
export const normalizeUiZoom = (value: unknown): number => {
  if (typeof value !== 'number' || !Number.isFinite(value) || value <= 0) {
    return DEFAULT_UI_ZOOM;
  }
  const rounded = Math.round(value);
  return Math.min(MAX_UI_ZOOM, Math.max(MIN_UI_ZOOM, rounded));
};

/** Dropdown values: the presets plus the current value when it is not one of them. */
export const getUiZoomSelectValues = (currentZoom: number): number[] => {
  const normalized = normalizeUiZoom(currentZoom);
  if ((UI_ZOOM_OPTIONS as readonly number[]).includes(normalized)) {
    return [...UI_ZOOM_OPTIONS];
  }
  return [...UI_ZOOM_OPTIONS, normalized].sort((left, right) => left - right);
};

/**
 * CSS height that keeps the macOS overlay drag bar at `baseHeight` physical
 * pixels regardless of page zoom.
 */
export const resolveMacDragBarHeight = (uiZoom: number, baseHeight = 28): number =>
  Math.ceil((baseHeight * 100) / normalizeUiZoom(uiZoom));

/**
 * CSS-to-physical pixel scale for embedded native webviews.
 *
 * WebView2 (Windows) already folds page zoom into `window.devicePixelRatio`,
 * while WKWebView / WebKitGTK keep it separate, so the zoom factor must be
 * applied only on those platforms.
 */
export const resolveCssToPhysicalScale = (
  devicePixelRatio: number,
  uiZoom: number,
  platformName: string,
): number => {
  if (!Number.isFinite(devicePixelRatio) || devicePixelRatio <= 0) {
    return devicePixelRatio;
  }
  if (platformName.toLowerCase() === 'windows') {
    return devicePixelRatio;
  }
  return devicePixelRatio * (normalizeUiZoom(uiZoom) / 100);
};
