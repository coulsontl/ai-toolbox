import type { CcSwitchProviderCandidate } from '@/services/ccSwitchApi';
import type { AllApiHubProviderItem } from '@/types/allApiHub';
import { findPresetModelById } from '../../../../constants/presetModels.ts';
import { buildFetchedDshModel } from './dshFetchedModels.ts';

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
const parseCcSwitchEnv = (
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

/** 把候选名/route 合成为 DSH 凭据 ref(仅保留字母数字下划线,大写)。 */
export const buildDshCredentialRef = (base: string): string =>
  `${base}_API_KEY`.replace(/[^A-Za-z0-9_]/g, '_').toUpperCase();

/**
 * 把 CC Switch 的 Claude 候选提取成 DSH provider route + 凭据写入所需信息。
 * DSH 密钥单独存 `.credentials.yaml`,因此返回 `apiKey` 与合成 `credentialRef`。
 */
export const extractDshProviderFromCcSwitch = (
  candidate: CcSwitchProviderCandidate
): { provider: Record<string, unknown>; apiKey: string | undefined; credentialRef: string } | null => {
  const env = parseCcSwitchEnv(candidate);
  if (!env) return null;

  const baseUrl = env.ANTHROPIC_BASE_URL as string | undefined;
  const apiKey =
    (env.ANTHROPIC_AUTH_TOKEN as string | undefined) || (env.ANTHROPIC_API_KEY as string | undefined);

  if (!baseUrl && !apiKey) return null;

  const models = collectEnvModelIds(env).map((modelId) =>
    buildFetchedDshModel(
      { id: modelId },
      findCcSwitchPresetModel(modelId, '@ai-sdk/anthropic'),
    ),
  );

  // 优先用 `providerId`(ASCII slug,唯一)作 credentialRef base,而非 `name`:
  // `name` 可能是 CJK 显示名(如"深度求索"),`buildDshCredentialRef` 会把非 ASCII 折叠成下划线,
  // 导致多个不同中文渠道坍缩到同一 ref 互相覆盖。`providerId` 与 handler 保存 route 时的
  // `providerKey`(candidate.providerId)同源,天然唯一,避免 credential 互相覆盖。
  const credentialRef = buildDshCredentialRef(candidate.providerId || candidate.name || 'provider');
  const provider: Record<string, unknown> = {
    api: 'anthropic-messages',
    models,
    apiKeyEnv: credentialRef,
  };
  if (baseUrl) provider.baseURL = baseUrl;
  // 友好显示名(与 route 身份 key 解耦):卡片据此显示渠道名而非 slug。
  if (candidate.name) provider.displayName = candidate.name;
  return { provider, apiKey, credentialRef };
};

/**
 * 把 All API Hub 候选转成 DSH provider route(密钥单独经 `.credentials.yaml` 写入)。
 */
export const buildDshProviderFromAllApiHub = (
  item: AllApiHubProviderItem
): { providerKey: string; provider: Record<string, unknown>; apiKey: string | undefined; credentialRef: string } => {
  const credentialRef = buildDshCredentialRef(item.providerId || item.name);
  const config = { ...item.config };
  const apiKey = (config.api_key as string | undefined) || undefined;
  delete config.api_key;
  return {
    providerKey: item.providerId,
    provider: {
      ...config,
      apiKeyEnv: credentialRef,
      // 友好显示名(item.name = {site_name} ({account_label})),与 route key 解耦。
      displayName: item.name,
    },
    apiKey,
    credentialRef,
  };
};
