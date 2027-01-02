import { normalizeGatewayApiFormat } from '../gateway/providerProtocol.ts';
import {
  CUSTOM_PROVIDER_ENDPOINT_KEY,
  CUSTOM_PROVIDER_PROFILE_ID,
  findGatewayProviderEndpoint,
  findGatewayProviderProfile,
  getGatewayProviderProfilesForTool,
  parseGatewayProviderEndpointKey,
  toGatewayProviderEndpointKey,
  type GatewayProviderEndpointProfile,
  type GatewayProviderProfile,
  type GatewayProviderToolKey,
} from '../gateway/providerProfiles.ts';

/**
 * Built-in channel presets default to the shared `codex` tool slice of the
 * gateway provider profile catalog — the same list Codex and the plugin agent
 * dialogs use.
 */
export const DEFAULT_CHANNEL_PRESET_TOOL: GatewayProviderToolKey = 'codex';

export interface ChannelPresetOption {
  value: string;
  label: string;
}

export interface ChannelPresetSelection {
  isCustom: boolean;
  profile?: GatewayProviderProfile;
  endpoint?: GatewayProviderEndpointProfile;
  endpointKey: string;
}

export interface ChannelPresetModelSeed {
  id: string;
  displayName?: string;
  contextWindow?: number;
  supportsImage?: boolean;
  vision?: boolean;
  attachment?: boolean;
  modalities?: {
    input?: string[];
    output?: string[];
  };
}

type GatewayCatalogModelEntry = NonNullable<
  NonNullable<GatewayProviderEndpointProfile['modelCatalog']>['models']
>[number];

/**
 * Channels whose credentials only exist inside the local gateway (GitHub
 * Copilot token exchange). Config-file CLIs that cannot route through the
 * gateway hide them by default.
 */
export const isGatewayOnlyChannelPreset = (
  profile: GatewayProviderProfile,
  endpoint: GatewayProviderEndpointProfile,
): boolean =>
  profile.id === 'github_copilot' || endpoint.apiKeyField === 'github_access_token';

/**
 * Options for the built-in channel selector: a leading Custom entry followed
 * by every endpoint of the selected tool slice, labelled `Profile / Endpoint`.
 */
export const buildChannelPresetOptions = (
  customLabel: string,
  options?: {
    tool?: GatewayProviderToolKey;
    includeGatewayOnly?: boolean;
    filterEndpoint?: (
      endpoint: GatewayProviderEndpointProfile,
      profile: GatewayProviderProfile,
    ) => boolean;
  },
): ChannelPresetOption[] => {
  const tool = options?.tool ?? DEFAULT_CHANNEL_PRESET_TOOL;
  const includeGatewayOnly = options?.includeGatewayOnly ?? false;
  const filterEndpoint = options?.filterEndpoint;

  const presetOptions = getGatewayProviderProfilesForTool(tool).flatMap((profile) => {
    const toolProfile = profile.tools?.[tool]
      ?? (tool === 'antigravity' ? profile.tools?.gemini : undefined);
    return (toolProfile?.endpoints ?? [])
      .filter((endpoint) => includeGatewayOnly || !isGatewayOnlyChannelPreset(profile, endpoint))
      .filter((endpoint) => (filterEndpoint ? filterEndpoint(endpoint, profile) : true))
      .map((endpoint) => ({
        value: toGatewayProviderEndpointKey(profile.id, endpoint.id),
        label: `${profile.label} / ${endpoint.label}`,
      }));
  });

  return [{ value: CUSTOM_PROVIDER_ENDPOINT_KEY, label: customLabel }, ...presetOptions];
};

/**
 * Resolve a stored selector key back to its catalog profile/endpoint. Keys
 * that are custom, missing or not present in the loaded catalog fall back to
 * Custom so the selector never shows a dangling built-in channel.
 */
export const resolveChannelPresetSelection = (
  selectionKey: string | undefined,
  tool?: GatewayProviderToolKey,
): ChannelPresetSelection => {
  const customSelection = (): ChannelPresetSelection => ({
    isCustom: true,
    endpointKey: CUSTOM_PROVIDER_ENDPOINT_KEY,
  });
  if (!selectionKey) {
    return customSelection();
  }
  const { providerProfileId, providerEndpointId } = parseGatewayProviderEndpointKey(selectionKey);
  if (providerProfileId === CUSTOM_PROVIDER_PROFILE_ID) {
    return customSelection();
  }
  const profile = findGatewayProviderProfile(providerProfileId);
  const endpoint = findGatewayProviderEndpoint(
    providerProfileId,
    tool ?? DEFAULT_CHANNEL_PRESET_TOOL,
    providerEndpointId,
  );
  if (!profile || !endpoint) {
    return customSelection();
  }
  return {
    isCustom: false,
    profile,
    endpoint,
    endpointKey: toGatewayProviderEndpointKey(profile.id, endpoint.id),
  };
};

const catalogEntryToModelSeed = (
  id: string,
  entry: GatewayCatalogModelEntry,
): ChannelPresetModelSeed => {
  const seed: ChannelPresetModelSeed = { id };
  if (entry.displayName !== undefined) {
    seed.displayName = entry.displayName;
  }
  if (entry.contextWindow !== undefined) {
    seed.contextWindow = entry.contextWindow;
  }
  if (entry.supportsImage !== undefined) {
    seed.supportsImage = entry.supportsImage;
  }
  if (entry.vision !== undefined) {
    seed.vision = entry.vision;
  }
  if (entry.attachment !== undefined) {
    seed.attachment = entry.attachment;
  }
  if (entry.modalities !== undefined) {
    seed.modalities = entry.modalities;
  }
  return seed;
};

/**
 * The Claude role endpoint whose role defaults seed a derived Anthropic
 * catalog. Prefers `defaultEndpointId`; otherwise the first endpoint that
 * declares any role model or explicit `model`.
 */
const findClaudeRoleEndpoint = (
  profile: GatewayProviderProfile,
): GatewayProviderEndpointProfile | undefined => {
  const claudeTool = profile.tools?.claude;
  const claudeEndpoints = claudeTool?.endpoints ?? [];
  if (claudeEndpoints.length === 0) {
    return undefined;
  }
  const defaultEndpointId = claudeTool?.defaultEndpointId;
  if (defaultEndpointId) {
    const preferred = claudeEndpoints.find((endpoint) => endpoint.id === defaultEndpointId);
    if (preferred) {
      return preferred;
    }
  }
  return claudeEndpoints.find((endpoint) => {
    const roleModels = Object.values(endpoint.models ?? {}).filter(
      (value): value is string => typeof value === 'string' && value.trim() !== '',
    );
    return roleModels.length > 0 || Boolean(endpoint.model?.trim());
  });
};

/** Catalog model metadata declared by any sibling endpoint of the same profile. */
const collectSiblingCatalogSeeds = (
  profile: GatewayProviderProfile,
): Map<string, ChannelPresetModelSeed> => {
  const seeds = new Map<string, ChannelPresetModelSeed>();
  for (const toolProfile of Object.values(profile.tools ?? {})) {
    for (const siblingEndpoint of toolProfile?.endpoints ?? []) {
      for (const entry of siblingEndpoint.modelCatalog?.models ?? []) {
        const id = entry.model?.trim() ?? '';
        if (id && !seeds.has(id)) {
          seeds.set(id, catalogEntryToModelSeed(id, entry));
        }
      }
    }
  }
  return seeds;
};

/**
 * Collect the model seeds a built-in channel endpoint prescribes.
 *
 * Explicit `modelCatalog` entries come first (deduped by model id, blanks
 * skipped), then the endpoint's own `model`. When an Anthropic Messages
 * endpoint carries neither and a profile is supplied, the list is derived from
 * the profile's Claude role defaults (`primary` / `sonnet` / `opus` / `haiku` /
 * `fable`, then the role endpoint's `model`) and enriched with catalog metadata
 * from sibling endpoints — the same rule the plugin agent provider form uses.
 */
export const collectChannelPresetModels = (
  endpoint: GatewayProviderEndpointProfile,
  profile?: GatewayProviderProfile,
): { models: ChannelPresetModelSeed[]; defaultModel: string } => {
  const modelsById = new Map<string, ChannelPresetModelSeed>();
  for (const entry of endpoint.modelCatalog?.models ?? []) {
    const id = entry.model?.trim() ?? '';
    if (id && !modelsById.has(id)) {
      modelsById.set(id, catalogEntryToModelSeed(id, entry));
    }
  }
  const endpointModel = endpoint.model?.trim() ?? '';
  if (endpointModel && !modelsById.has(endpointModel)) {
    modelsById.set(endpointModel, { id: endpointModel });
  }

  let derivedPrimaryModel = '';
  if (
    modelsById.size === 0
    && !endpointModel
    && normalizeGatewayApiFormat(endpoint.apiFormat) === 'anthropic_messages'
    && profile
  ) {
    const claudeEndpoint = findClaudeRoleEndpoint(profile);
    if (claudeEndpoint) {
      derivedPrimaryModel = claudeEndpoint.models?.primary?.trim() ?? '';
      const siblingSeeds = collectSiblingCatalogSeeds(profile);
      const roleModels = [
        claudeEndpoint.models?.primary,
        claudeEndpoint.models?.sonnet,
        claudeEndpoint.models?.opus,
        claudeEndpoint.models?.haiku,
        claudeEndpoint.models?.fable,
        claudeEndpoint.model,
      ];
      for (const rawModelId of roleModels) {
        const id = rawModelId?.trim() ?? '';
        if (!id || modelsById.has(id)) {
          continue;
        }
        modelsById.set(id, siblingSeeds.get(id) ?? { id });
      }
    }
  }

  const models = [...modelsById.values()];
  return {
    models,
    defaultModel: endpointModel || derivedPrimaryModel || models[0]?.id || '',
  };
};

const toLowercaseSlug = (value: string): string =>
  value
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, '-')
    .replace(/^-+|-+$/g, '');

/**
 * Build a provider key that does not collide with existing keys: the cleaned
 * base slug first, then `<slug>-<endpoint>`, then `-2`, `-3`, … suffixes.
 */
export const buildUniquePresetProviderKey = (
  baseSlug: string,
  endpointId: string,
  blockedKeys?: Iterable<string>,
): string => {
  const blocked = new Set(blockedKeys ?? []);
  const slug = toLowercaseSlug(baseSlug);
  if (!blocked.has(slug)) {
    return slug;
  }
  const baseCandidate = `${slug}-${endpointId.replace(/_/g, '-')}`;
  if (!blocked.has(baseCandidate)) {
    return baseCandidate;
  }
  let counter = 2;
  while (blocked.has(`${baseCandidate}-${counter}`)) {
    counter += 1;
  }
  return `${baseCandidate}-${counter}`;
};
