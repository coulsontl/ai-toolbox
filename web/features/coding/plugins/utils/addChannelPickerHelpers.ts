/**
 * Pure helpers behind the unified "add channel or account" picker.
 *
 * Zero React / Tauri runtime dependencies and no `@/` runtime imports so the
 * plain Node test runner can load this module directly.
 */

import type { CustomChannelView, PluginProviderRow } from '@/services';
import { CUSTOM_CHANNEL_PRESETS } from './customChannelHelpers';
import type { CustomChannelPreset } from './customChannelHelpers';

export type AddChannelPickerCategory = 'all' | 'plugin' | 'template' | 'existing';

export interface AddChannelPickerFilterInput {
  providers: readonly PluginProviderRow[];
  /** Defaults to the built-in {@link CUSTOM_CHANNEL_PRESETS}; `blank` is dropped. */
  presets?: readonly CustomChannelPreset[];
  customChannels: readonly CustomChannelView[];
  accountCountByProvider: Readonly<Record<string, number>>;
  search?: string;
  category?: AddChannelPickerCategory;
}

export interface AddChannelPickerCounts {
  all: number;
  plugin: number;
  template: number;
  existing: number;
}

export interface AddChannelPickerFilterResult {
  filteredProviders: PluginProviderRow[];
  filteredPresets: CustomChannelPreset[];
  filteredCustomChannels: CustomChannelView[];
  counts: AddChannelPickerCounts;
  showPlugins: boolean;
  showTemplates: boolean;
  showExisting: boolean;
}

/** Single-account plugin channels cannot sign in another account once one exists. */
export function isPluginProviderLoginDisabled(
  provider: Pick<PluginProviderRow, 'single'>,
  accountCount: number,
): boolean {
  return Boolean(provider.single && accountCount > 0);
}

function providerMatchesSearch(provider: PluginProviderRow, needle: string): boolean {
  if (!needle) {
    return true;
  }
  return [provider.name, provider.id, provider.spec, provider.npm]
    .join(' ')
    .toLowerCase()
    .includes(needle);
}

function presetMatchesSearch(preset: CustomChannelPreset, needle: string): boolean {
  if (!needle) {
    return true;
  }
  return [preset.label, preset.id, preset.baseUrl, preset.protocol]
    .join(' ')
    .toLowerCase()
    .includes(needle);
}

function customChannelMatchesSearch(channel: CustomChannelView, needle: string): boolean {
  if (!needle) {
    return true;
  }
  return [
    channel.name,
    channel.id,
    channel.baseUrl,
    channel.protocol,
    (channel.tags ?? []).join(' '),
  ]
    .join(' ')
    .toLowerCase()
    .includes(needle);
}

/** 0 = unsigned, 1 = multi-account plugin, 2 = single-account already signed in. */
function loginBucket(provider: PluginProviderRow, accountCount: number): number {
  if (accountCount === 0) {
    return 0;
  }
  return isPluginProviderLoginDisabled(provider, accountCount) ? 2 : 1;
}

/**
 * Filter the three picker groups by category and free-text search.
 *
 * Providers are stably bucketed so unsigned channels (hidden from the default
 * table) surface first, login-capable multi-account channels follow, and
 * single-account channels that are already signed in sit disabled at the end.
 * Counts always reflect the current search, independent of the active category.
 */
export function filterAddChannelPickerItems(
  input: AddChannelPickerFilterInput,
): AddChannelPickerFilterResult {
  const {
    providers,
    customChannels,
    accountCountByProvider,
    search = '',
    category = 'all',
    presets = CUSTOM_CHANNEL_PRESETS,
  } = input;
  const needle = search.trim().toLowerCase();

  const filteredProviders = providers
    .filter((provider) => providerMatchesSearch(provider, needle))
    .map((provider, index) => ({
      provider,
      index,
      bucket: loginBucket(provider, accountCountByProvider[provider.id] ?? 0),
    }))
    .sort((left, right) => left.bucket - right.bucket || left.index - right.index)
    .map((entry) => entry.provider);

  const filteredPresets = presets
    .filter((preset) => preset.id !== 'blank')
    .filter((preset) => presetMatchesSearch(preset, needle));

  const filteredCustomChannels = customChannels.filter((channel) =>
    customChannelMatchesSearch(channel, needle));

  const counts: AddChannelPickerCounts = {
    plugin: filteredProviders.length,
    template: filteredPresets.length,
    existing: filteredCustomChannels.length,
    all: filteredProviders.length + filteredPresets.length + filteredCustomChannels.length,
  };

  return {
    filteredProviders,
    filteredPresets,
    filteredCustomChannels,
    counts,
    showPlugins: category === 'all' || category === 'plugin',
    showTemplates: category === 'all' || category === 'template',
    showExisting: category === 'all' || category === 'existing',
  };
}
