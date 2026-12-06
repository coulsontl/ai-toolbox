import { invoke } from '@tauri-apps/api/core';

export type GatewayPrivacyAction = 'mask' | 'warn' | 'block';

export interface GatewayPrivacyCustomRule {
  id: string;
  name: string;
  enabled: boolean;
  kind: 'literal' | 'regex' | 'prefix';
  pattern: string;
  priority: number;
  /** Category used by action lookup and hit rows. Defaults to CUSTOM on the backend. */
  value_kind: string;
}

export interface GatewayPrivacyRules {
  builtins: string[];
  custom: GatewayPrivacyCustomRule[];
  allowlist: string[];
}

export interface GatewayPrivacyModelSettings {
  enabled: boolean;
  /** `null` means the built-in AstrLink Guard model. */
  name: string | null;
}

export type GatewayPrivacyModelState =
  | 'absent'
  | 'downloading'
  | 'runtime_missing'
  | 'ready'
  | 'error';

/** Status DTO returned by the backend (camelCase). */
export interface GatewayPrivacyModelStatus {
  model: string;
  revision: string;
  state: GatewayPrivacyModelState;
  downloadedBytes: number;
  totalBytes: number;
  error: string | null;
  runtimeAvailable: boolean;
  /** Whether this platform has a pinned managed ONNX Runtime download. */
  runtimeDownloadSupported: boolean;
}

/** One selectable model: the built-in AstrLink Guard or a plugin-provided model. */
export interface GatewayPrivacyModelEntry {
  /** `astrlink-guard` for the built-in model, `plugin:<pluginId>:<modelId>` for plugins. */
  id: string;
  name: string;
  source: 'builtin' | 'plugin';
  pluginId: string | null;
  pluginName: string | null;
  state: GatewayPrivacyModelState;
  downloadedBytes: number;
  totalBytes: number;
  runtimeAvailable: boolean;
  /**
   * Threshold used when `model_scores[id]` is absent: 0.8 for the built-in
   * model, the plugin-declared `minScore` (missing/0 -> 0.5) for plugins.
   */
  minScore?: number | null;
  /** Plugin weight path, shown for display and troubleshooting only. */
  path: string | null;
  error: string | null;
}

export interface GatewayPrivacyModelCatalog {
  models: GatewayPrivacyModelEntry[];
  /** Current `model.name` setting. */
  selected: string | null;
  errors: string[];
}

export interface GatewayPrivacySettings {
  enabled: boolean;
  rules: GatewayPrivacyRules;
  actions: Record<string, GatewayPrivacyAction>;
  words: string[];
  words_any_case: boolean;
  words_whole: boolean;
  keep_key_shape: boolean;
  notify_masked: boolean;
  model: GatewayPrivacyModelSettings;
  /** Per-model minimum confidence keyed by model name. Settings use snake_case. */
  model_scores: Record<string, number>;
  /** Target model used instead of redaction when this request would mask values. */
  route_to: string | null;
}

export interface GatewayPrivacyHit {
  placeholder: string;
  kind: string;
  rule_id: string;
  by: 'rule' | 'word' | 'known' | 'model';
  action: GatewayPrivacyAction;
  preview: string;
  original_len: number;
}

export interface GatewayPrivacyDetail {
  matched_values: number;
  restored_values: number;
  rules: Record<string, number>;
  log_redacted: boolean;
  failed: boolean;
  hits: GatewayPrivacyHit[];
  warned_values: number;
  blocked: boolean;
  /** Target model for records whose request was re-routed instead of redacted. */
  route_to?: string | null;
  /** Provider that skipped redaction for this attempt. */
  provider_skipped?: string | null;
}

export interface GatewayPrivacyPreview {
  redacted: string;
  restored: string;
  detail: GatewayPrivacyDetail;
}

export type GatewayPrivacySettingsUpdate = Partial<Pick<
  GatewayPrivacySettings,
  | 'enabled'
  | 'rules'
  | 'actions'
  | 'words'
  | 'words_any_case'
  | 'words_whole'
  | 'keep_key_shape'
  | 'notify_masked'
  | 'model'
  | 'model_scores'
  | 'route_to'
>>;

export const DEFAULT_GATEWAY_PRIVACY_MODEL = 'astrlink-guard';
export const DEFAULT_GATEWAY_PRIVACY_MODEL_SCORE = 0.8;

export const getGatewayPrivacySettings = () =>
  invoke<GatewayPrivacySettings>('proxy_gateway_get_privacy_settings');

export const updateGatewayPrivacySettings = (update: GatewayPrivacySettingsUpdate) =>
  invoke<GatewayPrivacySettings>('proxy_gateway_update_privacy_settings', { update });

export const previewGatewayPrivacy = (rules: GatewayPrivacyRules, text: string) =>
  invoke<GatewayPrivacyPreview>('proxy_gateway_preview_privacy', { rules, text });

export const previewGatewayPrivacySettings = (settings: GatewayPrivacySettings, text: string) =>
  invoke<GatewayPrivacyPreview>('proxy_gateway_preview_privacy_settings', { settings, text });

/** Opt-in, in-memory originals aligned with one request's privacy hits. */
export const revealGatewayPrivacyValues = (traceId: string) =>
  invoke<(string | null)[] | null>('proxy_gateway_reveal_privacy_values', { traceId });

export const getGatewayPrivacyModelStatus = () =>
  invoke<GatewayPrivacyModelStatus>('proxy_gateway_get_privacy_model_status');

export const getGatewayPrivacyModelCatalog = () =>
  invoke<GatewayPrivacyModelCatalog>('proxy_gateway_get_privacy_model_catalog');

export const downloadGatewayPrivacyModel = () =>
  invoke<null>('proxy_gateway_download_privacy_model');
