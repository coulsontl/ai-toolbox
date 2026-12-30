/**
 * Pure helpers behind the "add plugin channel to CLI" dialog's API key picker.
 *
 * Everything here is deterministic and dependency-free (type-only imports) so
 * it can be unit tested without React, Tauri or the Bun host.
 */

import type { PluginApiKeyView, PluginCliTarget } from '@/services/pluginsApi';

const MODEL_ROUTER_PROVIDER_ID = 'model-router';

/** Whether a single API key may be written into a CLI for this channel. */
export const isApiKeyEligibleForProvider = (
  key: Pick<PluginApiKeyView, 'enabled' | 'channelScope' | 'allowedChannelIds'>,
  providerId: string,
): boolean => {
  if (!key.enabled || key.channelScope === 'none') {
    return false;
  }
  // The model router checks restrictions against each upstream target, so any
  // enabled key with channel access is eligible when the virtual router row is
  // being added.
  if (providerId === MODEL_ROUTER_PROVIDER_ID) {
    return true;
  }
  if (key.channelScope === 'all') {
    return true;
  }
  // Legacy records without an explicit scope fall back to the allowlist: an
  // empty allowlist meant every channel.
  if (key.channelScope !== 'selected' && key.allowedChannelIds.length === 0) {
    return true;
  }
  return key.allowedChannelIds.includes(providerId);
};

/** Enabled keys that may be written into a CLI for the given channel. */
export const filterAvailableApiKeysForProvider = (
  apiKeys: PluginApiKeyView[],
  providerId: string,
  authEnabled: boolean,
): PluginApiKeyView[] => (
  authEnabled
    ? apiKeys.filter((key) => isApiKeyEligibleForProvider(key, providerId))
    : []
);

/**
 * The key selector is offered for every CLI type (gateway takeover, direct
 * plugin route and agent CLIs) as soon as auth is enabled and a target is
 * selected.
 */
export const shouldShowApiKeySelector = (
  selectedTargets: readonly Pick<PluginCliTarget, 'cliKey'>[],
  authEnabled: boolean,
): boolean => selectedTargets.length > 0 && authEnabled;

/** `apiKeyId` payload for every CLI target; empty string means placeholder. */
export const resolveAddToCliApiKeyId = (
  authEnabled: boolean,
  apiKeyId: string,
): string | null => (authEnabled ? apiKeyId || null : null);
