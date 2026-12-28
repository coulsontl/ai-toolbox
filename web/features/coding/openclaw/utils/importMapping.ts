import type { CcSwitchProviderCandidate } from '@/services/ccSwitchApi';
import type { OpenClawModel, OpenClawModelCost, OpenClawProviderConfig } from '@/types/openclaw';
import { findPresetModelById } from '../../../../constants/presetModels.ts';
import { normalizePiModelCost } from '../../../../utils/piModelCost.ts';
import { openClawApiToNpm } from './apiToNpm.ts';
import {
  buildFetchedOpenClawModel,
  buildOpenClawModelFromPreset,
} from './openClawFetchedModels.ts';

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

/** Parse the candidate's full settings_config object (OpenClaw native rows store it flat). */
const parseCcSwitchSettingsObject = (
  candidate: CcSwitchProviderCandidate,
): Record<string, unknown> | null => {
  try {
    const settings =
      typeof candidate.settingsConfig === 'string'
        ? JSON.parse(candidate.settingsConfig)
        : candidate.settingsConfig;
    return settings && typeof settings === 'object' && !Array.isArray(settings)
      ? (settings as Record<string, unknown>)
      : null;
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

/** Enrich one native OpenClaw model, keeping every explicit field from the candidate. */
const buildOpenClawModelFromCandidate = (
  rawModel: Record<string, unknown>,
  providerNpm: string,
): OpenClawModel | null => {
  const rawId = rawModel.id;
  if (typeof rawId !== 'string' || !rawId.trim()) {
    return null;
  }
  const explicitName = typeof rawModel.name === 'string' && rawModel.name.trim()
    ? rawModel.name
    : undefined;
  const matchedPreset = findPresetModelById(rawId, providerNpm);
  const presetModel = matchedPreset
    ? buildOpenClawModelFromPreset(matchedPreset, rawId, explicitName || rawId)
    : undefined;

  const model = { ...rawModel, id: rawId } as OpenClawModel;
  if ('cost' in rawModel) {
    const normalizedCost = normalizePiModelCost(rawModel.cost);
    if (normalizedCost !== undefined) {
      model.cost = normalizedCost as OpenClawModelCost;
    } else {
      delete model.cost;
    }
  }
  if (!model.name?.trim()) {
    model.name = presetModel?.name || rawId;
  }
  if (model.contextWindow === undefined && presetModel?.contextWindow !== undefined) {
    model.contextWindow = presetModel.contextWindow;
  }
  if (model.maxTokens === undefined && presetModel?.maxTokens !== undefined) {
    model.maxTokens = presetModel.maxTokens;
  }
  if (typeof model.reasoning !== 'boolean' && typeof presetModel?.reasoning === 'boolean') {
    model.reasoning = presetModel.reasoning;
  }
  if ((!Array.isArray(model.input) || model.input.length === 0) && presetModel?.input) {
    model.input = presetModel.input;
  }
  return model;
};

/**
 * Convert a CC Switch candidate into an OpenClaw provider config.
 *
 * - `openclaw` rows (CC Switch native): settings_config is already an OpenClaw provider object;
 *   explicit fields win and missing model capabilities are filled from the preset catalog.
 * - `claude` rows: credentials live under `env`; every configured model id becomes a model entry.
 *
 * Returns null when the candidate carries nothing usable.
 */
export const extractOpenClawProviderFromCcSwitch = (
  candidate: CcSwitchProviderCandidate,
): OpenClawProviderConfig | null => {
  if (candidate.appType === 'openclaw') {
    const settings = parseCcSwitchSettingsObject(candidate);
    if (!settings) return null;

    const api = typeof settings.api === 'string' && settings.api.trim()
      ? settings.api.trim()
      : undefined;
    const providerNpm = openClawApiToNpm(api);
    const rawModels = Array.isArray(settings.models) ? settings.models : [];
    const models: OpenClawModel[] = [];
    for (const rawModel of rawModels) {
      if (!rawModel || typeof rawModel !== 'object' || Array.isArray(rawModel)) {
        continue;
      }
      const builtModel = buildOpenClawModelFromCandidate(
        rawModel as Record<string, unknown>,
        providerNpm,
      );
      if (builtModel) {
        models.push(builtModel);
      }
    }

    const hasProviderShape = typeof settings.baseUrl === 'string'
      || typeof settings.apiKey === 'string'
      || typeof settings.api === 'string'
      || Array.isArray(settings.models)
      || (settings.headers && typeof settings.headers === 'object' && !Array.isArray(settings.headers));
    if (!hasProviderShape) return null;

    const provider: OpenClawProviderConfig = { models };
    if (typeof settings.baseUrl === 'string' && settings.baseUrl.trim()) {
      provider.baseUrl = settings.baseUrl;
    }
    if (typeof settings.apiKey === 'string' && settings.apiKey.trim()) {
      provider.apiKey = settings.apiKey;
    }
    if (api) {
      provider.api = api;
    }
    if (settings.headers && typeof settings.headers === 'object' && !Array.isArray(settings.headers)) {
      provider.headers = settings.headers as Record<string, string>;
    }
    return provider;
  }

  const env = parseCcSwitchEnv(candidate);
  if (!env) return null;

  const baseUrl = firstEnvValue(env, ['ANTHROPIC_BASE_URL']);
  const apiKey = firstEnvValue(env, ['ANTHROPIC_AUTH_TOKEN', 'ANTHROPIC_API_KEY']);
  const modelIds = collectEnvModelIds(env);

  if (!baseUrl && !apiKey) return null;

  const models = modelIds.map((modelId) =>
    buildFetchedOpenClawModel(
      { id: modelId },
      '@ai-sdk/anthropic',
      findCcSwitchPresetModel(modelId, '@ai-sdk/anthropic'),
    ),
  );

  const provider: OpenClawProviderConfig = {
    api: 'anthropic-messages',
    models,
  };
  if (baseUrl) provider.baseUrl = baseUrl;
  if (apiKey) provider.apiKey = apiKey;
  return provider;
};
