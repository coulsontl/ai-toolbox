import type { CcSwitchProviderCandidate } from '@/services/ccSwitchApi';
import { findPresetModelById } from '../../../../constants/presetModels.ts';
import { buildFetchedOmpModel } from './ompFetchedModels.ts';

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

/** Parse the CC Switch Claude candidate's `env` blob (settings_config is `{env:{...}}` JSON). */
const parseCcSwitchEnv = (
  candidate: CcSwitchProviderCandidate,
): Record<string, unknown> | null => {
  try {
    const settings =
      typeof candidate.settingsConfig === 'string'
        ? JSON.parse(candidate.settingsConfig)
        : candidate.settingsConfig;
    return settings?.env && typeof settings.env === 'object' ? settings.env : {};
  } catch {
    return null;
  }
};

/** Pull the first non-empty value from the candidate env for the given keys. */
const firstEnvValue = (env: Record<string, unknown>, keys: string[]): string | undefined => {
  for (const key of keys) {
    const value = env[key];
    if (typeof value === 'string' && value.trim()) {
      return value.trim();
    }
  }
  return undefined;
};

/** Collect every configured model id from the candidate env (order preserved, trimmed). */
const collectEnvModelIds = (env: Record<string, unknown>): string[] => {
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
};

const findCcSwitchPresetModel = (
  modelId: string,
  preferredNpm = '@ai-sdk/anthropic',
) => {
  const directMatch = findPresetModelById(modelId, preferredNpm);
  if (directMatch) {
    return directMatch;
  }
  const strippedModelId = modelId.replace(CLAUDE_CONTEXT_MARKER_RE, '').trim();
  if (!strippedModelId || strippedModelId === modelId) {
    return undefined;
  }
  return findPresetModelById(strippedModelId, preferredNpm);
};

export interface OmpCcSwitchImport {
  providerKey: string;
  modelsProvider: Record<string, unknown>;
  displayName?: string;
}

/**
 * Convert a CC Switch Claude candidate into an Oh My Pi provider import record. OMP stores the
 * API key inline on the provider config (`apiKey` field), so the candidate's Anthropic env vars
 * map straight onto the modelsProvider. Returns null when the candidate carries neither base URL
 * nor key.
 */
export const extractOmpProviderFromCcSwitch = (
  candidate: CcSwitchProviderCandidate,
): OmpCcSwitchImport | null => {
  const env = parseCcSwitchEnv(candidate);
  if (!env) return null;

  const baseUrl = firstEnvValue(env, ['ANTHROPIC_BASE_URL']);
  const apiKey = firstEnvValue(env, ['ANTHROPIC_AUTH_TOKEN', 'ANTHROPIC_API_KEY']);
  const modelIds = collectEnvModelIds(env);

  if (!baseUrl && !apiKey) return null;

  const models = modelIds.map((modelId) =>
    buildFetchedOmpModel(
      { id: modelId },
      findCcSwitchPresetModel(modelId, '@ai-sdk/anthropic'),
      'anthropic-messages',
    ),
  );

  const modelsProvider: Record<string, unknown> = {
    api: 'anthropic-messages',
    models,
  };
  if (baseUrl) modelsProvider.baseUrl = baseUrl;
  if (apiKey) modelsProvider.apiKey = apiKey;

  return {
    providerKey: candidate.providerId,
    modelsProvider,
    displayName: candidate.name,
  };
};
