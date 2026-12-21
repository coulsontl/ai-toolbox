import {
  getClaudeConfiguredModelIds,
  parseClaudeSettingsConfig,
} from '../../claudecode/utils/claudeModelConfig';

/** Maximum length (in characters, after trim) the backend accepts for the safeguard model. */
export const CLAUDE_SAFEGUARDS_MODEL_MAX_LEN = 256;
/** Smallest accepted per-call safeguard timeout, matching the backend range 5..=120. */
export const CLAUDE_SAFEGUARDS_TIMEOUT_MIN = 5;
/** Largest accepted per-call safeguard timeout, matching the backend range 5..=120. */
export const CLAUDE_SAFEGUARDS_TIMEOUT_MAX = 120;
/** Default per-call safeguard timeout used by the backend for legacy settings. */
export const CLAUDE_SAFEGUARDS_TIMEOUT_DEFAULT = 20;

export type ClaudeSafeguardsModelGroupKey =
  | 'modelRoutes'
  | 'pluginProviders'
  | 'customChannels'
  | 'claudeProviders';

export interface ClaudeSafeguardsModelOption {
  /** Value written to `claude_safeguards_classifier_model`. */
  value: string;
  /** Human-readable dropdown label. */
  label: string;
}

export interface ClaudeSafeguardsModelGroup {
  key: ClaudeSafeguardsModelGroupKey;
  options: ClaudeSafeguardsModelOption[];
}

/** Minimal structural slice of one model route record (`PluginModelRouteRecord`). */
export interface ClaudeSafeguardsModelRouteSource {
  modelId: string;
  displayName?: string | null;
  enabled?: boolean;
}

/** Minimal structural slice of a plugin model or a custom channel model. */
export interface ClaudeSafeguardsProviderModelSource {
  id?: string | null;
  name?: string | null;
}

/** Minimal structural slice of one plugin provider row (`PluginProviderRow`). */
export interface ClaudeSafeguardsPluginProviderSource {
  id: string;
  name?: string | null;
  models?: readonly ClaudeSafeguardsProviderModelSource[];
  listError?: string | null;
}

/** Minimal structural slice of one custom channel (`CustomChannelView`). */
export interface ClaudeSafeguardsCustomChannelSource {
  id: string;
  name?: string | null;
  enabled?: boolean;
  models?: readonly ClaudeSafeguardsProviderModelSource[];
}

/** Minimal structural slice of one Claude Code provider (`ClaudeCodeProvider`). */
export interface ClaudeSafeguardsClaudeProviderSource {
  category?: string | null;
  isDisabled?: boolean;
  settingsConfig?: string;
}

/**
 * Raw data sources the grouped safeguard-model dropdown is built from.
 * Every field is optional so a failed source degrades to an empty group.
 */
export interface ClaudeSafeguardsModelSources {
  modelRoutes?: readonly ClaudeSafeguardsModelRouteSource[];
  pluginProviders?: readonly ClaudeSafeguardsPluginProviderSource[];
  customChannels?: readonly ClaudeSafeguardsCustomChannelSource[];
  claudeProviders?: readonly ClaudeSafeguardsClaudeProviderSource[];
}

export type ClaudeSafeguardsModelValidationError = 'tooLong' | 'controlChar';

const compareOptionText = (left: string, right: string): number => {
  const leftLower = left.toLowerCase();
  const rightLower = right.toLowerCase();
  if (leftLower !== rightLower) {
    return leftLower < rightLower ? -1 : 1;
  }
  if (left !== right) {
    return left < right ? -1 : 1;
  }
  return 0;
};

/**
 * Deduplicate by value (first source entry wins) and sort deterministically by
 * label, then value. Sorting avoids `localeCompare`, so the order is identical
 * across hosts and test environments.
 */
const normalizeGroupOptions = (
  options: readonly ClaudeSafeguardsModelOption[],
): ClaudeSafeguardsModelOption[] => {
  const seenValues = new Set<string>();
  const uniqueOptions: ClaudeSafeguardsModelOption[] = [];
  for (const option of options) {
    if (seenValues.has(option.value)) {
      continue;
    }
    seenValues.add(option.value);
    uniqueOptions.push(option);
  }
  return uniqueOptions.sort((left, right) => {
    const byLabel = compareOptionText(left.label, right.label);
    return byLabel !== 0 ? byLabel : compareOptionText(left.value, right.value);
  });
};

const buildModelRouteOptions = (
  routes: readonly ClaudeSafeguardsModelRouteSource[],
): ClaudeSafeguardsModelOption[] => {
  const options: ClaudeSafeguardsModelOption[] = [];
  for (const route of routes) {
    if (route.enabled !== true) {
      continue;
    }
    const modelId = route.modelId?.trim() ?? '';
    if (!modelId) {
      continue;
    }
    const displayName = route.displayName?.trim() ?? '';
    options.push({
      value: modelId,
      label: displayName && displayName !== modelId ? `${modelId} · ${displayName}` : modelId,
    });
  }
  return normalizeGroupOptions(options);
};

const buildChannelModelOptions = (
  channels: ReadonlyArray<{
    id: string;
    name?: string | null;
    models?: readonly ClaudeSafeguardsProviderModelSource[];
  }>,
): ClaudeSafeguardsModelOption[] => {
  const options: ClaudeSafeguardsModelOption[] = [];
  for (const channel of channels) {
    const channelId = channel.id?.trim() ?? '';
    if (!channelId) {
      continue;
    }
    const channelName = channel.name?.trim() || channelId;
    for (const model of channel.models ?? []) {
      const modelId = model.id?.trim() ?? '';
      if (!modelId) {
        continue;
      }
      const modelName = model.name?.trim() || modelId;
      options.push({
        value: `${channelId}/${modelId}`,
        label: `${channelName} / ${modelName}`,
      });
    }
  }
  return normalizeGroupOptions(options);
};

const buildPluginProviderOptions = (
  providers: readonly ClaudeSafeguardsPluginProviderSource[],
): ClaudeSafeguardsModelOption[] =>
  buildChannelModelOptions(providers.filter((provider) => !provider.listError?.trim()));

const buildCustomChannelOptions = (
  channels: readonly ClaudeSafeguardsCustomChannelSource[],
): ClaudeSafeguardsModelOption[] =>
  buildChannelModelOptions(channels.filter((channel) => channel.enabled === true));

const buildClaudeProviderOptions = (
  providers: readonly ClaudeSafeguardsClaudeProviderSource[],
): ClaudeSafeguardsModelOption[] => {
  const options: ClaudeSafeguardsModelOption[] = [];
  for (const provider of providers) {
    if (provider.isDisabled === true || provider.category === 'official') {
      continue;
    }
    const settingsConfig = parseClaudeSettingsConfig(provider.settingsConfig);
    // Default model + Haiku/Sonnet/Opus/Fable/Subagent/Custom, with the `[1M]`
    // context suffix stripped so the value names the real upstream model.
    const modelIds = getClaudeConfiguredModelIds(settingsConfig, {
      stripOneMMarker: true,
      includeLegacyReasoning: false,
    });
    for (const modelId of modelIds) {
      const trimmed = modelId.trim();
      if (!trimmed) {
        continue;
      }
      options.push({ value: trimmed, label: trimmed });
    }
  }
  return normalizeGroupOptions(options);
};

/**
 * Build the four grouped option lists for the safeguard-model dropdown:
 * model routes, plugin provider channels, custom channels and Claude provider
 * models. Disabled entries are filtered out, values are deduplicated within
 * and across groups, and each group is sorted deterministically so the dropdown
 * stays stable across reloads.
 *
 * Groups are ordered by backend resolution priority (model routes > plugin
 * providers > custom channels > Claude providers, matching
 * `resolve_classifier_transport`): when the same value appears in several
 * groups, only the first (highest-priority) group keeps it. Duplicate values
 * across groups would mislead users about which backend wins and trigger
 * rc-select duplicate-key ghost rows.
 */
export function buildClaudeSafeguardsModelGroups(
  sources: ClaudeSafeguardsModelSources = {},
): ClaudeSafeguardsModelGroup[] {
  const seenValues = new Set<string>();
  const keepUnseenOptions = (
    options: ClaudeSafeguardsModelOption[],
  ): ClaudeSafeguardsModelOption[] => {
    const keptOptions: ClaudeSafeguardsModelOption[] = [];
    for (const option of options) {
      if (seenValues.has(option.value)) {
        continue;
      }
      seenValues.add(option.value);
      keptOptions.push(option);
    }
    return keptOptions;
  };

  return [
    {
      key: 'modelRoutes',
      options: keepUnseenOptions(buildModelRouteOptions(sources.modelRoutes ?? [])),
    },
    {
      key: 'pluginProviders',
      options: keepUnseenOptions(buildPluginProviderOptions(sources.pluginProviders ?? [])),
    },
    {
      key: 'customChannels',
      options: keepUnseenOptions(buildCustomChannelOptions(sources.customChannels ?? [])),
    },
    {
      key: 'claudeProviders',
      options: keepUnseenOptions(buildClaudeProviderOptions(sources.claudeProviders ?? [])),
    },
  ];
}

/**
 * Validate the safeguard model ID against the backend contract: trimmed value
 * must be at most 256 characters and must not contain control characters.
 */
export function validateClaudeSafeguardsModel(
  value: string,
): ClaudeSafeguardsModelValidationError | null {
  const trimmed = value.trim();
  if (Array.from(trimmed).length > CLAUDE_SAFEGUARDS_MODEL_MAX_LEN) {
    return 'tooLong';
  }
  if (/\p{Cc}/u.test(trimmed)) {
    return 'controlChar';
  }
  return null;
}

const clampClaudeSafeguardsTimeout = (seconds: number): number => {
  if (!Number.isFinite(seconds)) {
    return CLAUDE_SAFEGUARDS_TIMEOUT_DEFAULT;
  }
  return Math.min(
    CLAUDE_SAFEGUARDS_TIMEOUT_MAX,
    Math.max(CLAUDE_SAFEGUARDS_TIMEOUT_MIN, Math.trunc(seconds)),
  );
};

/**
 * Parse the safeguard timeout input into the backend-accepted 5..=120 integer
 * range. Plain digit strings are clamped into the range; empty or non-integer
 * input restores the (clamped) fallback so the caller never saves an invalid value.
 */
export function parseClaudeSafeguardsTimeout(raw: string, fallback: number): number {
  const fallbackValue = clampClaudeSafeguardsTimeout(fallback);
  const trimmed = raw.trim();
  if (!trimmed || !/^\d+$/.test(trimmed)) {
    return fallbackValue;
  }
  const seconds = Number(trimmed);
  if (!Number.isSafeInteger(seconds)) {
    return fallbackValue;
  }
  return clampClaudeSafeguardsTimeout(seconds);
}
