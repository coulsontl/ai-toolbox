/**
 * Pure helpers that keep plugin-backed provider rows and account badges in
 * sync with the installed plugin list.
 *
 * Zero React, Tauri, JSON or `@/` alias runtime dependencies (type-only
 * imports are erased) so the plain Node test runner can load this module.
 */

import type {
  InstalledPluginRecord,
  PluginAccountSummary,
  PluginProviderRow,
} from '../../../../services/pluginsApi';

const CUSTOM_CHANNEL_ID_PREFIX = 'custom-';
const CUSTOM_CHANNEL_PLUGIN_SPEC = 'builtin:custom-channel';

export function isCustomProviderRow(
  provider: Pick<PluginProviderRow, 'id' | 'spec'>,
): boolean {
  const spec = provider.spec?.trim();
  if (spec) {
    return spec === CUSTOM_CHANNEL_PLUGIN_SPEC;
  }
  return provider.id.startsWith(CUSTOM_CHANNEL_ID_PREFIX);
}

function collectEnabledProviderPluginSpecs(
  installedPlugins: readonly InstalledPluginRecord[],
): Set<string> {
  const specs = new Set<string>();
  for (const plugin of installedPlugins) {
    if (!plugin.enabled || !plugin.hasProviderEntry) {
      continue;
    }
    const spec = plugin.spec?.trim();
    if (spec) {
      specs.add(spec);
    }
  }
  return specs;
}

/**
 * Drop provider rows whose plugin is disabled or no longer installed, while
 * keeping user-defined custom channels and returning the original array when
 * nothing changes so React can skip re-rendering.
 */
export function pruneDisabledPluginProviders(
  providers: PluginProviderRow[],
  installedPlugins: InstalledPluginRecord[],
  installedPluginsLoaded: boolean,
): PluginProviderRow[] {
  if (!installedPluginsLoaded) {
    return providers;
  }
  const enabledSpecs = collectEnabledProviderPluginSpecs(installedPlugins);
  let changed = false;
  const next: PluginProviderRow[] = [];
  for (const provider of providers) {
    if (isCustomProviderRow(provider)) {
      next.push(provider);
      continue;
    }
    const spec = provider.spec?.trim();
    if (spec && enabledSpecs.has(spec)) {
      next.push(provider);
      continue;
    }
    changed = true;
  }
  return changed ? next : providers;
}

/**
 * Drop API-key channel options that belong to disabled or uninstalled
 * plugins. Custom channels are always kept. Returns the original reference
 * when no option is removed.
 */
export function pruneDisabledApiKeyChannelOptions<
  T extends { source: 'plugin' | 'custom'; pluginSpec?: string },
>(
  options: T[],
  installedPlugins: InstalledPluginRecord[],
  installedPluginsLoaded: boolean,
): T[] {
  if (!installedPluginsLoaded) {
    return options;
  }
  const enabledSpecs = collectEnabledProviderPluginSpecs(installedPlugins);
  const next = options.filter((option) => {
    if (option.source === 'custom') {
      return true;
    }
    if (enabledSpecs.size === 0) {
      return false;
    }
    const spec = option.pluginSpec?.trim();
    if (!spec) {
      // Older cached options may not carry a plugin spec; keep them while at
      // least one provider plugin is enabled so they can be refreshed.
      return true;
    }
    return enabledSpecs.has(spec);
  });
  return next.length === options.length ? options : next;
}

/**
 * Count plugin accounts whose provider is still provided by an enabled
 * plugin, ignoring accounts left behind in `plugin-auth.json` by disabled or
 * uninstalled plugins.
 */
export function countActivePluginAccounts(
  accounts: PluginAccountSummary[],
  activePluginProviders: Pick<PluginProviderRow, 'id'>[],
): number {
  if (accounts.length === 0 || activePluginProviders.length === 0) {
    return 0;
  }
  const activeIds = new Set(activePluginProviders.map((provider) => provider.id));
  let count = 0;
  for (const account of accounts) {
    if (activeIds.has(account.provider)) {
      count += 1;
    }
  }
  return count;
}

/**
 * Fallback plugin-account count derived from the installed plugin manifests,
 * used before the accounts view reports its exact active-plugin provider list.
 * Counts all signed-in accounts (including disabled account entries) that
 * belong to enabled plugins, excluding leftover accounts from disabled or
 * uninstalled plugins.
 */
export function countFallbackPluginAccountsFromInstalled(
  accounts: PluginAccountSummary[],
  installedPlugins: InstalledPluginRecord[],
  installedPluginsLoaded: boolean,
): number {
  if (!installedPluginsLoaded) {
    return accounts.length;
  }
  const enabledProviderPlugins = installedPlugins.filter(
    (plugin) => plugin.enabled && plugin.hasProviderEntry,
  );
  if (enabledProviderPlugins.length === 0) {
    return 0;
  }
  const enabledIds = new Set<string>();
  let allEnabledDeclareProviders = true;
  for (const plugin of enabledProviderPlugins) {
    const declared = (plugin.providers ?? [])
      .map((providerId) => providerId.trim())
      .filter(Boolean);
    if (declared.length === 0) {
      allEnabledDeclareProviders = false;
      continue;
    }
    for (const providerId of declared) {
      enabledIds.add(providerId);
    }
  }
  if (allEnabledDeclareProviders) {
    return accounts.filter((account) => enabledIds.has(account.provider)).length;
  }
  const disabledOnlyIds = new Set<string>();
  for (const plugin of installedPlugins) {
    if (plugin.enabled) {
      continue;
    }
    for (const rawProviderId of plugin.providers ?? []) {
      const providerId = rawProviderId.trim();
      if (providerId && !enabledIds.has(providerId)) {
        disabledOnlyIds.add(providerId);
      }
    }
  }
  return accounts.filter((account) => !disabledOnlyIds.has(account.provider)).length;
}

/**
 * Serialize async refreshes with a single trailing coalescing slot.
 *
 * At most one `execute` runs at a time. Calls arriving while it is in flight
 * merge their options into the pending slot and share one promise for the next
 * trailing execution, so no trigger is dropped while bursts still collapse to
 * at most one extra run.
 */
export function createCoalescedAsyncRunner<TOptions, TResult>(
  execute: (options: TOptions) => Promise<TResult>,
  mergeOptions: (pending: TOptions, incoming: TOptions) => TOptions,
): (options: TOptions) => Promise<TResult> {
  interface PendingExecution {
    options: TOptions;
    promise: Promise<TResult>;
    resolve: (value: TResult | PromiseLike<TResult>) => void;
    reject: (reason?: unknown) => void;
  }
  let inFlight = false;
  let pending: PendingExecution | null = null;

  const start = (options: TOptions): Promise<TResult> => {
    inFlight = true;
    let execution: Promise<TResult>;
    try {
      execution = Promise.resolve(execute(options));
    } catch (error) {
      execution = Promise.reject(error);
    }
    return execution.finally(() => {
      inFlight = false;
      if (!pending) {
        return;
      }
      const next = pending;
      pending = null;
      start(next.options).then(next.resolve, next.reject);
    });
  };

  return (options: TOptions): Promise<TResult> => {
    if (!inFlight) {
      return start(options);
    }
    if (pending) {
      pending.options = mergeOptions(pending.options, options);
      return pending.promise;
    }
    let resolve!: (value: TResult | PromiseLike<TResult>) => void;
    let reject!: (reason?: unknown) => void;
    const promise = new Promise<TResult>((res, rej) => {
      resolve = res;
      reject = rej;
    });
    pending = { options, promise, resolve, reject };
    return promise;
  };
}
