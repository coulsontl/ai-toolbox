import type { AgentApiFormat, AgentModel } from '@/services/pluginAgentsApi';
import { findPresetModelById } from '../../../../constants/presetModels.ts';
import { normalizeGatewayApiFormat } from '../../shared/gateway/providerProtocol.ts';
import {
  CUSTOM_PROVIDER_ENDPOINT_KEY,
  CUSTOM_PROVIDER_PROFILE_ID,
  findGatewayProviderEndpointByReference,
  getGatewayProviderProfileReferenceFromMeta,
  toGatewayProviderEndpointKey,
  type GatewayProviderEndpointProfile,
  type GatewayProviderProfile,
  type GatewayProviderToolKey,
} from '../../shared/gateway/providerProfiles.ts';
import { agentModelNpmType, extractAgentPresetReasoningEfforts } from './agentModelForm.ts';

/**
 * The wire protocols an agent provider can speak; mirrors the backend enum
 * (`AgentApiFormat` on the wire, `AiProtocol` on the Rust side).
 */
export const API_FORMAT_VALUES: AgentApiFormat[] = [
  'openai_chat',
  'openai_responses',
  'anthropic',
  'gemini',
];

/**
 * Built-in channel presets are shared with Codex: the plugin agents reuse the
 * `codex` tool slice of the gateway provider profile catalog.
 */
export const AGENT_PROVIDER_PROFILE_TOOL: GatewayProviderToolKey = 'codex';

/** One model id per line; blank lines and duplicates are dropped. */
export function parseModelIds(value: string): string[] {
  const seen = new Set<string>();
  for (const line of value.split(/\r?\n/)) {
    const id = line.trim();
    if (id) {
      seen.add(id);
    }
  }
  return [...seen];
}

/** Map a gateway preset protocol onto the agent provider's wire format. */
export function gatewayApiFormatToAgentApiFormat(
  format?: string | null,
  fallback?: AgentApiFormat,
): AgentApiFormat {
  const normalized = normalizeGatewayApiFormat(format);
  if (normalized === 'anthropic_messages') {
    return 'anthropic';
  }
  if (normalized === 'gemini_native') {
    return 'gemini';
  }
  if (normalized === 'openai_responses') {
    return 'openai_responses';
  }
  if (normalized === 'openai_chat') {
    return 'openai_chat';
  }
  return fallback ?? 'openai_chat';
}

type GatewayCatalogModelEntry = NonNullable<
  NonNullable<GatewayProviderEndpointProfile['modelCatalog']>['models']
>[number];

/**
 * Read an explicit image capability from a catalog entry. Returns `undefined`
 * when the entry declares none of the supported flags so the preset catalog
 * can answer instead.
 */
function catalogEntrySupportsImages(entry: GatewayCatalogModelEntry): boolean | undefined {
  if (typeof entry.supportsImage === 'boolean') {
    return entry.supportsImage;
  }
  if (typeof entry.vision === 'boolean') {
    return entry.vision;
  }
  if (typeof entry.attachment === 'boolean') {
    return entry.attachment;
  }
  if (Array.isArray(entry.modalities?.input)) {
    return entry.modalities.input.includes('image');
  }
  return undefined;
}

/**
 * The Claude role endpoint whose role defaults seed a derived Anthropic
 * catalog. Prefers `defaultEndpointId`; otherwise the first endpoint that
 * declares any role model or explicit `model`.
 */
function findClaudeRoleEndpoint(
  profile: GatewayProviderProfile,
): GatewayProviderEndpointProfile | undefined {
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
}

/** Catalog entries declared by any sibling endpoint of the same profile. */
function collectSiblingCatalogEntries(
  profile: GatewayProviderProfile,
): Map<string, GatewayCatalogModelEntry> {
  const entries = new Map<string, GatewayCatalogModelEntry>();
  for (const toolProfile of Object.values(profile.tools ?? {})) {
    for (const siblingEndpoint of toolProfile?.endpoints ?? []) {
      for (const entry of siblingEndpoint.modelCatalog?.models ?? []) {
        const id = entry.model?.trim() ?? '';
        if (id && !entries.has(id)) {
          entries.set(id, entry);
        }
      }
    }
  }
  return entries;
}

/**
 * Build the agent model catalog seeded from a built-in channel endpoint.
 *
 * Catalog entries come first (deduped by model id, blanks skipped); the
 * endpoint's own `model` is appended when it is not already listed so the
 * returned `defaultModel` always names a listed model. Preset metadata fills
 * the limits, reasoning levels and image capability the catalog leaves open.
 *
 * Anthropic endpoints in the shared catalog usually carry no `model` or
 * `modelCatalog`. When such an endpoint receives the `anthropic` format and a
 * profile, the catalog is derived from the profile's Claude role defaults
 * (`primary` / `sonnet` / `opus` / `haiku` / `fable`, then the endpoint's own
 * `model`) and enriched with catalog metadata from sibling endpoints of the
 * same profile, mirroring Codex's derived Anthropic catalog.
 */
export function buildPresetAgentModels(
  endpoint: GatewayProviderEndpointProfile,
  apiFormat: AgentApiFormat,
  profile?: GatewayProviderProfile,
): { models: AgentModel[]; defaultModel: string } {
  const catalogEntries = new Map<string, GatewayCatalogModelEntry>();
  for (const entry of endpoint.modelCatalog?.models ?? []) {
    const id = entry.model?.trim() ?? '';
    if (id && !catalogEntries.has(id)) {
      catalogEntries.set(id, entry);
    }
  }
  const endpointModel = endpoint.model?.trim() ?? '';
  if (endpointModel && !catalogEntries.has(endpointModel)) {
    catalogEntries.set(endpointModel, { model: endpointModel });
  }

  let derivedPrimaryModel = '';
  if (
    catalogEntries.size === 0
    && !endpointModel
    && apiFormat === 'anthropic'
    && profile
  ) {
    const claudeEndpoint = findClaudeRoleEndpoint(profile);
    if (claudeEndpoint) {
      derivedPrimaryModel = claudeEndpoint.models?.primary?.trim() ?? '';
      const siblingEntries = collectSiblingCatalogEntries(profile);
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
        if (!id || catalogEntries.has(id)) {
          continue;
        }
        catalogEntries.set(id, siblingEntries.get(id) ?? { model: id });
      }
    }
  }

  const npmType = agentModelNpmType(apiFormat);
  const models: AgentModel[] = [...catalogEntries.entries()].map(([id, catalogEntry]) => {
    const preset = findPresetModelById(id, npmType);
    const reasoningEfforts = extractAgentPresetReasoningEfforts(preset);
    return {
      id,
      name: catalogEntry.displayName?.trim() || preset?.name?.trim() || id,
      maxContextTokens: catalogEntry.contextWindow ?? preset?.contextLimit ?? null,
      maxOutputTokens: preset?.outputLimit ?? null,
      supportsImages:
        catalogEntrySupportsImages(catalogEntry)
        ?? preset?.modalities?.input?.includes('image')
        ?? false,
      supportsThinking: preset?.reasoning === true || reasoningEfforts.length > 0,
      reasoningEfforts,
      defaultEffort: null,
    };
  });

  return {
    models,
    defaultModel: endpointModel || derivedPrimaryModel || models[0]?.id || '',
  };
}

export interface AgentProviderProfileSelection {
  providerProfileId: string;
  providerEndpointId?: string;
  endpointKey: string;
  endpoint?: GatewayProviderEndpointProfile;
  profile?: GatewayProviderProfile;
}

/**
 * Restore the channel selection for an existing provider from its explicit
 * `meta.gatewayProfile` reference. Rows without a resolvable reference stay
 * custom on purpose: inferring from `providerType` + `apiFormat` could
 * misclassify a hand-written custom provider as a built-in channel.
 */
export function resolveAgentProviderProfileSelection(
  meta?: Record<string, unknown> | null,
): AgentProviderProfileSelection {
  const reference = getGatewayProviderProfileReferenceFromMeta(meta);
  const resolved = findGatewayProviderEndpointByReference(
    reference,
    AGENT_PROVIDER_PROFILE_TOOL,
  );
  if (resolved) {
    return {
      providerProfileId: resolved.profile.id,
      providerEndpointId: resolved.endpoint.id,
      endpointKey: toGatewayProviderEndpointKey(resolved.profile.id, resolved.endpoint.id),
      endpoint: resolved.endpoint,
      profile: resolved.profile,
    };
  }
  return {
    providerProfileId: CUSTOM_PROVIDER_PROFILE_ID,
    providerEndpointId: undefined,
    endpointKey: CUSTOM_PROVIDER_ENDPOINT_KEY,
  };
}
