import type { CustomHeaderEntry } from '@/features/coding/shared/providerHeaders/customHeadersUtils';
import type { ModelRewriteEntry } from '@/features/coding/shared/providerModelRewrites/modelRewritesUtils';

export type GeminiCliProviderCategory = 'official' | 'custom' | 'third_party' | string;
export type GeminiCliApiFormat = 'gemini_native' | 'openai_chat' | 'openai_responses' | 'anthropic';

export interface GatewayProviderProfileReference {
  tool?: 'claude' | 'codex' | 'grok' | 'gemini';
  profileId: string;
  endpointId: string;
}

export interface GatewayProviderMeta {
  gatewayProfile?: GatewayProviderProfileReference;
  providerType?: string;
  apiFormat?: GeminiCliApiFormat | string;
  apiKeyField?: string;
  reasoningField?: 'reasoning_content' | 'content' | 'reasoning' | 'none' | 'all' | string;
  defaultMaxTokens?: number;
  imageInputPolicy?: 'auto' | 'preserve' | 'strip' | 'text_only' | string;
  textOnlyModels?: string[];
  imageCapableModels?: string[];
  allowTextOnlyModelHeuristic?: boolean;
  costMultiplier?: string;
  pricingModelSource?: 'upstream' | 'requested' | string;
  /** Provider-level custom request-header overrides applied by the gateway on upstream requests. */
  customHeaders?: CustomHeaderEntry[];
  /** Provider-level exact model rewrite rules applied by the gateway (issue #321). */
  modelRewrites?: ModelRewriteEntry[];
  /**
   * Forward this provider's request text without privacy redaction. Only the
   * provider that actually serves a request applies it; `block` rules still
   * take precedence. Absent means "redact as usual".
   */
  skipPrivacy?: boolean;
}

export interface GeminiCliSettingsConfig {
  env?: Record<string, string>;
  config?: Record<string, unknown>;
}

export interface GeminiCliProvider {
  id: string;
  name: string;
  category: GeminiCliProviderCategory;
  settingsConfig: string;
  sourceProviderId?: string;
  websiteUrl?: string;
  notes?: string;
  icon?: string;
  iconColor?: string;
  sortIndex?: number;
  meta?: GatewayProviderMeta;
  isApplied?: boolean;
  isDisabled?: boolean;
  createdAt: string;
  updatedAt: string;
}

export interface GeminiCliProviderInput {
  id?: string;
  name: string;
  category: GeminiCliProviderCategory;
  settingsConfig: string;
  sourceProviderId?: string;
  websiteUrl?: string;
  notes?: string;
  icon?: string;
  iconColor?: string;
  sortIndex?: number;
  meta?: GatewayProviderMeta;
  isDisabled?: boolean;
}

export type GeminiCliOfficialAccountKind = 'oauth' | 'local';

export interface GeminiCliOfficialAccount {
  id: string;
  providerId: string;
  name: string;
  kind: GeminiCliOfficialAccountKind;
  email?: string;
  authMode?: string;
  accountId?: string;
  projectId?: string;
  planType?: string;
  lastRefresh?: string;
  tokenExpiresAt?: number;
  accessTokenPreview?: string;
  refreshTokenPreview?: string;
  limitShortLabel?: string;
  limit5hText?: string;
  limitWeeklyText?: string;
  limit5hResetAt?: number;
  limitWeeklyResetAt?: number;
  lastLimitsFetchedAt?: string;
  lastError?: string;
  sortIndex?: number;
  isApplied: boolean;
  isVirtual: boolean;
  createdAt: string;
  updatedAt: string;
}

export interface GeminiCliProviderFormValues {
  name: string;
  category: GeminiCliProviderCategory;
  settingsConfig: string;
  channel?: string;
  apiFormat?: GeminiCliApiFormat;
  meta?: GatewayProviderMeta;
  notes?: string;
}

export interface GeminiCliCommonConfig {
  config: string;
  rootDir?: string | null;
  updatedAt?: string;
}

export interface GeminiCliCommonConfigInput {
  config: string;
  rootDir?: string | null;
  clearRootDir?: boolean;
}

export interface GeminiCliLocalConfigInput {
  provider?: GeminiCliProviderInput;
  commonConfig?: string;
  rootDir?: string | null;
  clearRootDir?: boolean;
}

export interface GeminiCliSettings {
  env?: Record<string, string>;
  config?: Record<string, unknown>;
}

export interface ConfigPathInfo {
  path: string;
  source: 'custom' | 'env' | 'shell' | 'default';
}
