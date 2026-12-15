/** Web shim for `@tauri-apps/plugin-dialog`. */
import { uploadFileToServer, allocateStagedSavePath } from './download';

export interface DialogFilter {
  name: string;
  extensions: string[];
}
export interface OpenDialogOptions {
  title?: string;
  filters?: DialogFilter[];
  defaultPath?: string;
  multiple?: boolean;
  directory?: boolean;
  recursive?: boolean;
  canCreateDirectories?: boolean;
}
export interface SaveDialogOptions {
  title?: string;
  filters?: DialogFilter[];
  defaultPath?: string;
  canCreateDirectories?: boolean;
}
export interface MessageDialogOptions {
  title?: string;
  kind?: 'info' | 'warning' | 'error';
  okLabel?: string;
  cancelLabel?: string;
}
export type OpenDialogReturn<T extends OpenDialogOptions> = T['directory'] extends true
  ? T['multiple'] extends true
    ? string[] | null
    : string | null
  : T['multiple'] extends true
    ? string[] | null
    : string | null;

const pickFilesFromBrowser = (options: Pick<OpenDialogOptions, 'multiple' | 'filters' | 'title'>): Promise<File[]> => {
  return new Promise((resolve, reject) => {
    if (typeof document === 'undefined') {
      reject(new Error('File dialog is unavailable in this environment'));
      return;
    }
    const input = document.createElement('input');
    input.type = 'file';
    input.style.position = 'fixed';
    input.style.left = '-9999px';
    if (options.multiple) input.multiple = true;
    if (options.title) input.title = options.title;
    if (options.filters && options.filters.length > 0) {
      const extensions = options.filters.flatMap((filter) =>
        filter.extensions.map((ext) => ext.replace(/^\./, '')),
      );
      if (extensions.length > 0) {
        input.accept = extensions.map((ext) => `.${ext}`).join(',');
      }
    }
    let settled = false;
    let focusFallbackTimer: number | null = null;

    function cleanup() {
      if (focusFallbackTimer !== null && typeof window !== 'undefined') {
        window.clearTimeout(focusFallbackTimer);
        focusFallbackTimer = null;
      }
      if (typeof window !== 'undefined') {
        window.removeEventListener('focus', handleWindowFocus);
      }
      input.remove();
    }

    function finish(files: File[]) {
      if (settled) return;
      settled = true;
      cleanup();
      resolve(files);
    }

    // Some browsers never fire `change` or `cancel` when the picker closes
    // without a selection. Once the window regains focus, wait briefly for a
    // late `change` event, then resolve as cancelled.
    function handleWindowFocus() {
      if (settled || typeof window === 'undefined') return;
      if (focusFallbackTimer !== null) {
        window.clearTimeout(focusFallbackTimer);
      }
      focusFallbackTimer = window.setTimeout(() => {
        focusFallbackTimer = null;
        if (!settled) {
          finish([]);
        }
      }, 300);
    }

    input.addEventListener('change', () => {
      finish(Array.from(input.files ?? []));
    });
    input.addEventListener('cancel', () => {
      finish([]);
    });
    document.body.appendChild(input);
    if (typeof window !== 'undefined') {
      window.addEventListener('focus', handleWindowFocus);
    }
    input.click();
  });
};

export const open = async <T extends OpenDialogOptions = OpenDialogOptions>(
  options: T = {} as T,
): Promise<OpenDialogReturn<T>> => {
  if (options.directory) {
    if (typeof window === 'undefined' || typeof window.prompt !== 'function') {
      return null as unknown as OpenDialogReturn<T>;
    }
    const input = window.prompt(
      options.title || '输入服务器容器内目录路径',
      options.defaultPath || '',
    );
    if (!input || !input.trim()) {
      return null as unknown as OpenDialogReturn<T>;
    }
    return (options.multiple ? [input.trim()] : input.trim()) as OpenDialogReturn<T>;
  }

  const files = await pickFilesFromBrowser(options);
  if (files.length === 0) {
    return null as unknown as OpenDialogReturn<T>;
  }
  const uploads = await Promise.all(files.map((file) => uploadFileToServer(file)));
  const paths = uploads.map((item) => item.path);
  if (options.multiple) {
    return paths as OpenDialogReturn<T>;
  }
  return paths[0] as OpenDialogReturn<T>;
};

export const save = async (options: SaveDialogOptions = {}): Promise<string | null> => {
  const suggested = options.defaultPath || options.title || 'download';
  const { path } = allocateStagedSavePath(suggested);
  return path;
};

export const message = async (
  text: string,
  options: MessageDialogOptions = {},
): Promise<void> => {
  if (typeof window !== 'undefined' && typeof window.alert === 'function') {
    window.alert(text);
    return;
  }
  console.log(`[${options.kind ?? 'info'}] ${text}`);
};

export const ask = async (text: string, options: MessageDialogOptions = {}): Promise<boolean> => {
  if (typeof window !== 'undefined' && typeof window.confirm === 'function') {
    return window.confirm(text);
  }
  console.log(`[${options.kind ?? 'question'}] ${text}`);
  return false;
};

export const confirm = async (
  text: string,
  options: MessageDialogOptions = {},
): Promise<boolean> => ask(text, options);
