/** Web shim for `@tauri-apps/api/app`. */
import { getCachedRuntimeCapabilities } from '../runtimeCapabilities';

export const getVersion = async (): Promise<string> =>
  getCachedRuntimeCapabilities().appVersion || '';

export const getName = async (): Promise<string> => 'ai-toolbox';

export const getTauriVersion = async (): Promise<string> => '';

export const hide = async (): Promise<void> => {};
export const show = async (): Promise<void> => {};
