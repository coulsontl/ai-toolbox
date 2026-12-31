import React from 'react';
import { getPluginModelRouterSettings } from '@/services';

/**
 * Shared cache for the model router's root-path compatibility switch.
 *
 * The gateway serves short root endpoints (`/`, `/v1`, `/v1beta`) only while
 * root compat is enabled, and provider gateway-proxy gates must recognize a
 * provider pointing at those endpoints as plugin-routed (matching the backend).
 * Instead of every CLI page fetching the model router settings, the value is
 * loaded once here and updated whenever the settings modal saves it.
 *
 * Defaults to `false` (the backend default) so behavior is unchanged until the
 * setting has been loaded or explicitly enabled.
 */
let rootCompatEnabled = false;
let rootCompatLoaded = false;
let rootCompatLoading: Promise<void> | null = null;
const listeners = new Set<() => void>();

const notifyRootCompatListeners = () => {
  listeners.forEach((listener) => listener());
};

export const getRootCompatEnabled = (): boolean => rootCompatEnabled;

export const setRootCompatEnabled = (enabled: boolean): void => {
  rootCompatLoaded = true;
  if (rootCompatEnabled === enabled) {
    return;
  }
  rootCompatEnabled = enabled;
  notifyRootCompatListeners();
};

export const ensureRootCompatLoaded = (): Promise<void> => {
  if (rootCompatLoaded) {
    return Promise.resolve();
  }
  if (!rootCompatLoading) {
    rootCompatLoading = getPluginModelRouterSettings()
      .then((settings) => {
        setRootCompatEnabled(Boolean(settings?.rootCompatEnabled));
      })
      .catch(() => {
        // Keep the safe default; a later mount retries the read.
      })
      .finally(() => {
        rootCompatLoading = null;
      });
  }
  return rootCompatLoading;
};

const subscribeRootCompat = (listener: () => void): (() => void) => {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
};

/**
 * Read the cached root-compat switch and lazily load it once on first use.
 */
export const useRootCompatEnabled = (): boolean => {
  const enabled = React.useSyncExternalStore(
    subscribeRootCompat,
    getRootCompatEnabled,
    getRootCompatEnabled,
  );
  React.useEffect(() => {
    void ensureRootCompatLoaded();
  }, []);
  return enabled;
};
