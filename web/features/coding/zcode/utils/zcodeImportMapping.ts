import type { CcSwitchProviderCandidate } from '@/services/ccSwitchApi';
import type { OpenCodeAllApiHubProvider } from '@/services/opencodeApi';
import type { ZcodeSettingsConfig } from '@/types/zcode';
import { findPresetModelById } from '../../../../constants/presetModels.ts';

import { buildZcodeModelRowFromPreset, preferredPresetNpmTypes } from './zcodeModelFields.ts';
import { buildZcodeProviderId } from './zcodeSettingsConfig.ts';

/** Env keys CC Switch Claude providers use to configure models. */
const CC_SWITCH_MODEL_ENV_KEYS = [
  'ANTHROPIC_MODEL',
  'ANTHROPIC_DEFAULT_SONNET_MODEL',
  'ANTHROPIC_DEFAULT_OPUS_MODEL',
  'ANTHROPIC_DEFAULT_HAIKU_MODEL',
  'CLAUDE_CODE_SUBAGENT_MODEL',
  'ANTHROPIC_CUSTOM_MODEL_OPTION',
];

/** Claude context markers such as `[1m]` / `[200k]` are not part of the preset id. */
const CLAUDE_CONTEXT_MARKER_RE = /\s*\[(?:1m|200k)\]$/i;

/**
 * Looks up the preset for a CC Switch model id. A configured id may carry a
 * Claude context marker (`claude-sonnet-4-6[1m]`); the marker is stripped only
 * for the preset lookup so the stored row keeps the original id.
 */
function findCcSwitchPresetModel(modelId: string, preferredNpm?: string) {
  const directMatch = findPresetModelById(modelId, preferredNpm);
  if (directMatch) {
    return directMatch;
  }
  const strippedModelId = modelId.replace(CLAUDE_CONTEXT_MARKER_RE, '').trim();
  if (!strippedModelId || strippedModelId === modelId) {
    return undefined;
  }
  return findPresetModelById(strippedModelId, preferredNpm);
}

/** Collect every configured model id from the candidate env (order preserved, trimmed). */
function collectEnvModelIds(env: Record<string, unknown>): string[] {
  const seen = new Set<string>();
  const modelIds: string[] = [];
  for (const key of CC_SWITCH_MODEL_ENV_KEYS) {
    const value = env[key];
    if (typeof value !== 'string') {
      continue;
    }
    const modelId = value.trim();
    if (!modelId || seen.has(modelId)) {
      continue;
    }
    seen.add(modelId);
    modelIds.push(modelId);
  }
  return modelIds;
}

/**
 * A provider pulled from an external source, reduced to what ZCode stores.
 *
 * Every import source carries the same three facts in a different envelope
 * (CC Switch nests them under `env`, All API Hub under `providerConfig.options`),
 * so each extractor ends here and one builder owns the ZCode shape.
 */
export interface ZcodeImportedProvider {
  name: string;
  /** API format the source speaks; ZCode stores this verbatim. */
  apiType: string;
  baseUrl?: string;
  apiKey?: string;
  notes?: string;
  /** Model ids configured by the source, in order (CC Switch Claude env). */
  modelIds?: string[];
}

/**
 * CC Switch's `settingsConfig` is a Claude-format blob whose credentials live
 * under `env`. Returns `null` when it holds neither endpoint nor key — nothing
 * usable to import.
 */
export function extractZcodeProviderFromCcSwitch(
  candidate: CcSwitchProviderCandidate,
): ZcodeImportedProvider | null {
  let env: Record<string, unknown> = {};
  try {
    const settings =
      typeof candidate.settingsConfig === 'string'
        ? JSON.parse(candidate.settingsConfig)
        : candidate.settingsConfig;
    if (settings?.env && typeof settings.env === 'object') {
      env = settings.env as Record<string, unknown>;
    }
  } catch {
    return null;
  }

  const baseUrl = typeof env.ANTHROPIC_BASE_URL === 'string' ? env.ANTHROPIC_BASE_URL : undefined;
  const apiKey =
    (typeof env.ANTHROPIC_AUTH_TOKEN === 'string' ? env.ANTHROPIC_AUTH_TOKEN : undefined) ||
    (typeof env.ANTHROPIC_API_KEY === 'string' ? env.ANTHROPIC_API_KEY : undefined);
  if (!baseUrl && !apiKey) {
    return null;
  }

  const modelIds = collectEnvModelIds(env);

  return {
    name: candidate.name,
    // CC Switch only stores Claude-shaped providers, and its blob carries no
    // format field — Anthropic Messages is what these are.
    apiType: 'anthropic-messages',
    baseUrl,
    apiKey,
    notes: candidate.notes,
    ...(modelIds.length > 0 ? { modelIds } : {}),
  };
}

/** All API Hub exposes an OpenAI-compatible endpoint plus its key. */
export function extractZcodeProviderFromAllApiHub(
  item: OpenCodeAllApiHubProvider,
): ZcodeImportedProvider | null {
  const options = item.providerConfig?.options ?? {};
  const baseUrl = typeof options.baseURL === 'string' ? options.baseURL.trim() : '';
  const apiKey = typeof options.apiKey === 'string' ? options.apiKey.trim() : '';
  if (!baseUrl && !apiKey) {
    return null;
  }

  return {
    name: item.name,
    // All API Hub aggregates OpenAI-compatible relays; an unknown format would
    // be rejected, so this is the format to assume.
    apiType: 'openai-chat-completions',
    ...(baseUrl ? { baseUrl } : {}),
    ...(apiKey ? { apiKey } : {}),
  };
}

/**
 * Builds the provider's stored `settingsConfig`.
 *
 * Both import sources hand over an endpoint and a key, never a catalog, so the
 * model list starts empty and the user fills it with 获取模型 — the same place
 * every other CLI's import leaves them.
 *
 * The provider id is derived from the name here so the row's identity is known
 * before it is written: the backend reuses it as the row id (with a uniqueness
 * suffix when the name is taken), which is what keeps "set as default" able to
 * find the registry entry. The backend still fills a blank id as a guard for
 * rows whose settings predate this.
 */
export function buildZcodeSettingsConfigFromImport(imported: ZcodeImportedProvider): string {
  const preferredNpmType = preferredPresetNpmTypes(imported.apiType)[0];
  const models = (imported.modelIds ?? []).map((modelId, index) => ({
    ...buildZcodeModelRowFromPreset(
      modelId,
      'smart',
      findCcSwitchPresetModel(modelId, preferredNpmType),
    ),
    // The first row becomes the provider default so the imported provider is
    // immediately usable (same rule as the model form).
    isDefault: index === 0,
  }));
  const settings: ZcodeSettingsConfig = {
    providerId: buildZcodeProviderId(imported.name),
    providerName: imported.name,
    config: {
      access: {
        type: 'api-key',
        ...(imported.apiKey ? { apiKey: imported.apiKey } : {}),
      },
      api: {
        type: imported.apiType,
        ...(imported.baseUrl ? { baseUrl: imported.baseUrl } : {}),
      },
    },
    models,
  };

  return JSON.stringify(settings);
}