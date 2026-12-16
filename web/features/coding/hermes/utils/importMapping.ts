import type { CcSwitchProviderCandidate } from '@/services/ccSwitchApi';
import { findPresetModelById } from '../../../../constants/presetModels.ts';
import { buildFetchedHermesModel } from './hermesFetchedModels.ts';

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

/** 解析 CC Switch 候选的 `env` blob(settings_config 为 `{env:{...}}` 的 JSON 字符串)。 */
export const parseCcSwitchEnv = (
  candidate: CcSwitchProviderCandidate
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

/**
 * 把 CC Switch 的 Claude 供应商候选提取成 Hermes `custom_providers` 条目。
 * CC Switch 只携带 env blob(无 api_mode),因此按 Anthropic 形态默认 `api_mode: "anthropic"`。
 * 既无 base_url 也无 api_key 时返回 null(不可导入)。
 */
export const extractHermesProviderFromCcSwitch = (
  candidate: CcSwitchProviderCandidate
): Record<string, unknown> | null => {
  const env = parseCcSwitchEnv(candidate);
  if (!env) return null;

  const baseUrl = env.ANTHROPIC_BASE_URL as string | undefined;
  const apiKey =
    (env.ANTHROPIC_AUTH_TOKEN as string | undefined) || (env.ANTHROPIC_API_KEY as string | undefined);

  if (!baseUrl && !apiKey) return null;

  const models = collectEnvModelIds(env).map((modelId) =>
    buildFetchedHermesModel(
      { id: modelId },
      findCcSwitchPresetModel(modelId, '@ai-sdk/anthropic'),
    ),
  );

  const provider: Record<string, unknown> = {
    api_mode: 'anthropic',
    models,
  };
  if (baseUrl) provider.base_url = baseUrl;
  if (apiKey) provider.api_key = apiKey;
  // 友好显示名(与身份 key 解耦):后端对 custom providers 仍把 `name` 写为 key,
  // 这里另写 `display_name`,卡片/下拉/收藏列表据此显示渠道名而非 slug。
  if (candidate.name) provider.display_name = candidate.name;
  return provider;
};
