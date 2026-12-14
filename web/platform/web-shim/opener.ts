/** Web shim for `@tauri-apps/plugin-opener`. */

export const openUrl = async (url: string, _openWith?: string): Promise<void> => {
  if (typeof window === 'undefined') return;
  window.open(url, '_blank', 'noopener,noreferrer');
};

export const openPath = async (path: string, _openWith?: string): Promise<void> => {
  const normalized = path.replace(/\\/g, '/');
  if (/^https?:\/\//i.test(normalized)) {
    window.open(normalized, '_blank', 'noopener,noreferrer');
    return;
  }
  // Server mode has no local filesystem reveal; surface the path instead.
  if (typeof window !== 'undefined' && typeof window.alert === 'function') {
    window.alert(normalized);
  }
};

export const revealItemInDir = async (path: string | string[]): Promise<void> => {
  const target = Array.isArray(path) ? path[0] : path;
  if (!target || typeof window === 'undefined') return;
  if (typeof window.alert === 'function') {
    window.alert(target);
  }
};
