/**
 * Plugin CLI agent API.
 *
 * Every command here is registered through `plugins::invoke_handler`; the
 * records mirror the Rust DTOs field for field.
 */

import { invoke } from '@tauri-apps/api/core';

export type AgentCardStyle = 'codex' | 'claude' | 'opencode';

export interface AgentUi {
  cardStyle: AgentCardStyle;
  supportsModelCatalog: boolean;
  supportsModelFetch: boolean;
  supportsFailover: boolean;
  /**
   * `null`/omitted shows the top CLI tab when `files` is non-empty and hides it
   * for usage-only collectors. `false` hides the tab even when placeholder
   * `config`/`files` are declared.
   */
  showTab?: boolean | null;
}

export interface AgentGatewayConfig {
  protocol: 'chat' | 'responses' | 'anthropic' | 'gemini';
  modelRouting: 'passthrough' | 'mapped';
  usageGroup?: string | null;
}

/** `file` (individual state files) or `rootDir` (one CLI home directory). */
export type AgentStorageKind = 'file' | 'rootDir';

export interface AgentStorageConfig {
  kind: AgentStorageKind;
  /** Default root directory; supports `~`, `$VAR`, `%VAR%`. */
  rootDir?: string | null;
  /** Environment variable overriding `rootDir` when non-empty. */
  rootDirEnv?: string | null;
  /** Shared provider scope; unset means `agent:<id>`. */
  providerScope?: string | null;
  /** Shared takeover manifest scope; unset means `<id>`. */
  takeoverScope?: string | null;
  /** Shared prompt-preset scope; unset means `agent:<id>`. */
  promptScope?: string | null;
  /** Shared official-account scope; unset means `<id>`. */
  officialAccountScope?: string | null;
}

/** How the CLI consumes providers. */
export type AgentProviderMode = 'gateway_only' | 'single_active' | 'multi_catalog';

export interface AgentProvidersConfig {
  mode: AgentProviderMode;
}

export interface AgentSyncFileSpec {
  id: string;
  path: string;
  isDirectory: boolean;
  isMcp: boolean;
  sensitive: boolean;
  excludeFromSync: boolean;
}

/** Declarative backup/sync metadata (not used by the takeover engine yet). */
export interface AgentSyncConfig {
  backupMode: 'none' | 'optional' | 'always';
  files: AgentSyncFileSpec[];
}

export interface AgentFileInfo {
  id: string;
  /** Package spelling (may contain `~` or environment variables). */
  path: string;
  /** Absolute path resolved by the host; use this for "open folder". */
  resolvedPath: string;
  format: string;
  exists: boolean;
  primary: boolean;
}

export interface AgentProbeInfo {
  id: string;
  kind: string;
  target: string;
  exists: boolean;
}

export interface AgentLibrary {
  instructions?: string | null;
  mcp?: string | null;
  mcpFormat?: string | null;
  skills?: string | null;
  /** MCP server map field when it is not `mcpServers`. */
  mcpField?: string | null;
  /** Copy skill directories instead of linking them. */
  skillsForceCopy?: boolean;
  /** Directory used as the Skills/MCP installed probe. */
  detectDir?: string | null;
  /** Multiple writable global-rule files (layered CLIs). */
  instructionTargets?: string[];
  /** Read-only globs scanned for local rule files. */
  extraRuleGlobs?: string[];
}

export type AgentOfficialAccountsMode = 'none' | 'detect' | 'managed';
export type AgentModelManagement = 'provider' | 'full';

/** Declarative managed-account storage (`file` snapshots or an OS keyring). */
export interface AgentOfficialAccountStorage {
  kind: 'file' | 'keyring' | string;
  /** Live credential file for `kind: 'file'` (supports `~` / env vars). */
  file?: string | null;
  service?: string | null;
  account?: string | null;
  target?: string | null;
}

export interface AgentOfficialAccountsCapability {
  mode?: AgentOfficialAccountsMode;
  /** Native implementation reused in `managed` mode (currently `antigravity`). */
  tool?: string | null;
  credentials?: string[];
  /** Declarative snapshot storage; takes precedence over `tool`. */
  storage?: AgentOfficialAccountStorage | null;
  conflictWithGateway?: boolean;
}

/** One quota window of an official account, as published by the driver. */
export interface AgentOfficialQuotaBucket {
  id: string;
  label: string;
  family: string;
  window: '5h' | 'weekly' | 'other' | string;
  remainingPercent: number;
  resetAt?: string | null;
}

/** One managed official account row, independent of any one CLI. */
export interface AgentOfficialAccount {
  id: string;
  name: string;
  email?: string | null;
  projectId?: string | null;
  planType?: string | null;
  isApplied: boolean;
  isVirtual: boolean;
  canRefresh: boolean;
  canLogin: boolean;
  /** Free-form user note (main / backup / region); display only. */
  note?: string | null;
  /** Structured quota windows; preferred over the legacy text fields. */
  quotaBuckets?: AgentOfficialQuotaBucket[] | null;
  /** When the quota snapshot was last fetched from the official service. */
  lastLimitsFetchedAt?: string | null;
  limit5hText?: string | null;
  limit5hResetAt?: string | null;
  limitWeeklyText?: string | null;
  limitWeeklyResetAt?: string | null;
  limitShortLabel?: string | null;
  lastError?: string | null;
  accessTokenPreview?: string | null;
  refreshTokenPreview?: string | null;
  tokenExpiresAt?: string | null;
  updatedAt?: string | null;
}

/** Result of switching the live sign-in to a saved account. */
export interface AgentOfficialApplyResult {
  /** The Antigravity desktop app is running and needs a restart to pick it up. */
  desktopRunning: boolean;
  /**
   * A running `agy` / `agy acp` process keeps the old account and can write it
   * back into the system credential store when its token auto-renews.
   */
  cliRunning: boolean;
  /** An old-process hook ran before the credential write and left no `agy` behind. */
  cliStopped?: boolean;
  /** The desktop app was stopped before the write and relaunched afterwards. */
  desktopRestarted?: boolean;
}

/** Live Antigravity process state, used by the manual status/restart commands. */
export interface AntigravityProcessStatus {
  cliRunning: boolean;
  desktopRunning: boolean;
}

/** Outcome of a manual stop/restart of the running Antigravity processes. */
export interface AntigravityProcessRestartResult {
  cliStopped: boolean;
  desktopRestarted: boolean;
  cliRunning: boolean;
  /** `false` when the desktop app was restarted: the relaunched instance is clean. */
  desktopRunning: boolean;
}

/** Official login flow opened by the backend. */
export interface AgentOfficialLoginStart {
  flowId: string;
  surface: 'acp' | 'terminal' | 'desktop';
  authUrl?: string | null;
  expiresIn: number;
  alreadySignedIn: boolean;
}

/** Declared session roots summary. Full roots stay in the backend. */
export interface AgentSessionsInfo {
  readOnly: boolean;
  hasRoots: boolean;
  /** `sessions.usage.enabled` with at least one resolved root. */
  usageEnabled?: boolean;
}

export interface AgentProviderListCapability {
  batchTest?: boolean;
  dragSort?: boolean;
  detailPanel?: boolean;
  connectivityStatus?: boolean;
}

export interface AgentModelCapability {
  management?: AgentModelManagement;
}

/** Manifest-declared page capabilities; omitted fields stay disabled. */
export interface AgentCapabilities {
  docsUrl?: string | null;
  /**
   * Shared session-manager tool id. It must parse this agent's own store:
   * `antigravity` is the Antigravity CLI store, not the desktop App's.
   */
  sessionTool?: string | null;
  previewConfig?: boolean;
  customizeConfig?: boolean;
  commonConfig?: boolean;
  prompt?: boolean;
  officialAccounts?: AgentOfficialAccountsCapability;
  providerList?: AgentProviderListCapability;
  models?: AgentModelCapability;
}

export interface AgentCliInfo {
  id: string;
  name: string;
  nameI18n?: AgentLocalizedText | null;
  icon: string;
  description: string;
  descriptionI18n?: AgentLocalizedText | null;
  capabilities?: AgentCapabilities;
  version: string;
  notice: string;
  source: 'builtin' | 'plugin';
  pluginId?: string | null;
  enabled: boolean;
  ui: AgentUi;
  gateway: AgentGatewayConfig;
  files: AgentFileInfo[];
  probes: AgentProbeInfo[];
  library?: AgentLibrary | null;
  storage: AgentStorageConfig;
  providers: AgentProvidersConfig;
  sync?: AgentSyncConfig | null;
  /** Declared session roots summary; `null` when the package declares none. */
  sessions?: AgentSessionsInfo | null;
  /** Whether the agent exposes an interactive top-level CLI tab. */
  hasCliTab?: boolean;
  /** Sort position of the official-account card inside the provider list. */
  officialAccountIndex: number;
}

export interface AgentLoadError {
  source: string;
  message: string;
}

export interface AgentCliList {
  agents: AgentCliInfo[];
  errors: AgentLoadError[];
}

export interface AgentModel {
  id: string;
  name: string;
  maxContextTokens?: number | null;
  maxOutputTokens?: number | null;
  supportsImages: boolean;
  supportsThinking: boolean;
  /** Supported reasoning effort levels (subset of low/medium/high/xhigh/max). */
  reasoningEfforts?: string[];
  /** Default reasoning effort level (must belong to reasoningEfforts when non-empty). */
  defaultEffort?: string | null;
  /** CLI-specific fields the runtime stores verbatim. */
  extra?: Record<string, unknown> | null;
}

/** Wire protocol of one agent provider's upstream. */
export type AgentApiFormat = 'openai_chat' | 'openai_responses' | 'anthropic' | 'gemini';

export interface AgentProvider {
  id: string;
  name: string;
  baseUrl: string;
  apiKey: string;
  apiFormat: AgentApiFormat;
  defaultModel: string;
  models: AgentModel[];
  /** Free-form user note; display only, never used for routing. */
  notes: string;
  isApplied: boolean;
  isDisabled: boolean;
  sortIndex: number;
  /** Magpie plugin channel this row mirrors, when it was added from the plugin center. */
  pluginProviderId?: string | null;
  createdAt?: string | null;
  updatedAt?: string | null;
  /** Gateway settings (billing / headers / rewrites). `null` means "not set". */
  meta?: Record<string, unknown> | null;
}

export interface AgentProviderInput {
  name: string;
  baseUrl: string;
  apiKey: string;
  apiFormat: AgentApiFormat;
  defaultModel: string;
  models: AgentModel[];
  notes?: string;
  /**
   * `undefined` keeps the stored metadata; `null` clears it. The provider dialog
   * sends the merged object so gateway sections can be edited without dropping
   * unrelated keys.
   */
  meta?: Record<string, unknown> | null;
}

/** Mirrors `AgentTakeoverState` (`snake_case` on the wire). */
export type AgentTakeoverState =
  | 'not_taken_over'
  | 'takeover_applied'
  | 'gateway_stopped'
  | 'outdated_origin'
  | 'drifted'
  | 'restore_unavailable';

export interface AgentTakeoverFileStatus {
  id: string;
  path: string;
  format: string;
  exists: boolean;
  backupAvailable: boolean;
  drifted: boolean;
}

export interface AgentTakeoverStatus {
  agentId: string;
  state: AgentTakeoverState;
  canRestoreDirect: boolean;
  /**
   * The current takeover wrote the provider's own endpoint (a `single_active`
   * direct apply) instead of the local gateway address. Absent on older
   * backends, which is read as "not direct".
   */
  direct?: boolean;
  /** Whether the local proxy gateway is running; gates the proxy buttons. */
  gatewayRunning?: boolean;
  baseOrigin?: string | null;
  model?: string | null;
  files: AgentTakeoverFileStatus[];
  message?: string | null;
}

/** Result of the atomic provider save. */
export interface AgentProviderSaveResult {
  provider: AgentProvider;
  /** Present only when the save forced a re-takeover. */
  status?: AgentTakeoverStatus | null;
  reengaged: boolean;
}

/** One config file as `connect()` would leave it; never written to disk. */
export interface AgentConfigPreview {
  fileId: string;
  /** Manifest spelling, may contain `~`. */
  path: string;
  format: string;
  content: string;
  exists: boolean;
}

export interface AgentCredentialStatus {
  /** Manifest spelling, may contain `~`. */
  path: string;
  exists: boolean;
}

export interface AgentOfficialAccountsStatus {
  mode: AgentOfficialAccountsMode;
  signedIn: boolean;
  credentials: AgentCredentialStatus[];
  conflictWithGateway: boolean;
}

export interface AgentProviderConnectivityInput {
  providerId?: string | null;
  baseUrl?: string | null;
  apiKey?: string | null;
  apiFormat?: AgentApiFormat | null;
  model?: string | null;
}

export interface AgentProviderConnectivityResult {
  ok: boolean;
  statusCode?: number | null;
  latencyMs: number;
  message: string;
}

export const listPluginAgents = (): Promise<AgentCliList> =>
  invoke<AgentCliList>('plugins_agents_list');

export const setPluginAgentEnabled = (agentId: string, enabled: boolean): Promise<AgentCliInfo> =>
  invoke<AgentCliInfo>('plugins_agents_set_enabled', { agentId, enabled });

/** Install a built-in agent from the plugin market; installing also enables it. */
export const installPluginAgent = (agentId: string): Promise<AgentCliInfo> =>
  invoke<AgentCliInfo>('plugins_agents_install', { agentId });

/** Uninstall a built-in agent without deleting its providers or accounts. */
export const uninstallPluginAgent = (agentId: string): Promise<void> =>
  invoke<void>('plugins_agents_uninstall', { agentId });

/** Persist where the official-account card sits inside the provider list. */
export const setPluginAgentOfficialAccountIndex = (
  agentId: string,
  index: number,
): Promise<void> =>
  invoke<void>('plugins_agents_set_official_account_index', { agentId, index });

export const listAgentProviders = (agentId: string): Promise<AgentProvider[]> =>
  invoke<AgentProvider[]>('plugins_cli_providers_list', { agentId });

export const createAgentProvider = (
  agentId: string,
  input: AgentProviderInput,
): Promise<AgentProvider> =>
  invoke<AgentProvider>('plugins_cli_provider_create', { agentId, input });

export const updateAgentProvider = (
  agentId: string,
  providerId: string,
  input: AgentProviderInput,
): Promise<AgentProvider> =>
  invoke<AgentProvider>('plugins_cli_provider_update', { agentId, providerId, input });

/**
 * Atomic save used by the agent provider page.
 *
 * `providerId === null` creates a row; otherwise the existing row is updated.
 * While the agent is taken over, the backend unapplies, writes and re-applies
 * only when the effective default model changes, so the frontend never
 * orchestrates restore → write → apply itself.
 */
export const saveAgentProvider = (
  agentId: string,
  providerId: string | null,
  input: AgentProviderInput,
): Promise<AgentProviderSaveResult> =>
  invoke<AgentProviderSaveResult>('plugins_cli_provider_save', { agentId, providerId, input });

export const deleteAgentProvider = (agentId: string, providerId: string): Promise<void> =>
  invoke<void>('plugins_cli_provider_delete', { agentId, providerId });

export const setAgentProviderDisabled = (
  agentId: string,
  providerId: string,
  disabled: boolean,
): Promise<void> =>
  invoke<void>('plugins_cli_provider_set_disabled', { agentId, providerId, disabled });

export const reorderAgentProviders = (
  agentId: string,
  orderedIds: string[],
): Promise<void> =>
  invoke<void>('plugins_cli_providers_reorder', { agentId, orderedIds });

export const applyAgentProvider = (
  agentId: string,
  providerId: string,
  /**
   * `true` writes the local gateway address (gateway proxy), `false` writes the
   * provider's own endpoint (direct). Omit to let the backend decide from the
   * manifest's `providers.mode`.
   */
  useGateway?: boolean,
): Promise<AgentTakeoverStatus> =>
  invoke<AgentTakeoverStatus>('plugins_cli_provider_apply', { agentId, providerId, useGateway });

export const restoreAgentDirect = (agentId: string): Promise<AgentTakeoverStatus> =>
  invoke<AgentTakeoverStatus>('plugins_cli_restore_direct', { agentId });

export const getAgentTakeoverStatus = (agentId: string): Promise<AgentTakeoverStatus> =>
  invoke<AgentTakeoverStatus>('plugins_cli_takeover_status', { agentId });

/** Read-only preview of what applying the current provider would write. */
export const previewAgentConfig = (agentId: string): Promise<AgentConfigPreview[]> =>
  invoke<AgentConfigPreview[]>('plugins_cli_preview_config', { agentId });

/** Existence-only official-account detection; never reads credential contents. */
export const getAgentOfficialAccountsStatus = (
  agentId: string,
): Promise<AgentOfficialAccountsStatus> =>
  invoke<AgentOfficialAccountsStatus>('plugins_cli_official_accounts_status', { agentId });

/**
 * Managed official accounts, whatever storage the manifest declares.
 *
 * Tokens never enter the page: the copy command writes the token straight to
 * the system clipboard, and list rows only carry masked previews.
 */
export const listAgentOfficialAccounts = (
  agentId: string,
): Promise<AgentOfficialAccount[]> =>
  invoke<AgentOfficialAccount[]>('plugins_cli_official_accounts_list', { agentId });

/** Adopt the live local credential as a saved, applied account. */
export const saveAgentOfficialLocalAccount = (
  agentId: string,
): Promise<AgentOfficialAccount> =>
  invoke<AgentOfficialAccount>('plugins_cli_official_accounts_save_local', { agentId });

export const applyAgentOfficialAccount = (
  agentId: string,
  accountId: string,
): Promise<AgentOfficialApplyResult> =>
  invoke<AgentOfficialApplyResult>('plugins_cli_official_accounts_apply', { agentId, accountId });

export const deleteAgentOfficialAccount = (
  agentId: string,
  accountId: string,
): Promise<void> =>
  invoke<void>('plugins_cli_official_accounts_delete', { agentId, accountId });

export const refreshAgentOfficialAccount = (
  agentId: string,
  accountId: string,
  force = true,
): Promise<AgentOfficialAccount> =>
  invoke<AgentOfficialAccount>('plugins_cli_official_accounts_refresh', {
    agentId,
    accountId,
    force,
  });

/** Start the CLI's official login flow (only drivers that support it). */
export const startAgentOfficialAccountLogin = (
  agentId: string,
): Promise<AgentOfficialLoginStart> =>
  invoke<AgentOfficialLoginStart>('plugins_cli_official_accounts_login_start', { agentId });

export const pollAgentOfficialAccountLogin = (
  agentId: string,
  flowId: string,
): Promise<AgentOfficialAccount | null> =>
  invoke<AgentOfficialAccount | null>('plugins_cli_official_accounts_login_poll', {
    agentId,
    flowId,
  });

export const submitAgentOfficialAccountLogin = (
  agentId: string,
  flowId: string,
  value: string,
): Promise<void> =>
  invoke<void>('plugins_cli_official_accounts_login_submit', { agentId, flowId, value });

export const cancelAgentOfficialAccountLogin = (
  agentId: string,
  flowId: string,
): Promise<boolean> =>
  invoke<boolean>('plugins_cli_official_accounts_login_cancel', { agentId, flowId });

export const reopenAgentOfficialAccountLogin = (
  agentId: string,
  flowId: string,
): Promise<void> =>
  invoke<void>('plugins_cli_official_accounts_login_reopen', { agentId, flowId });

/** Match a pasted authorization callback against the running login flow. */
export const detectAgentOfficialAccountLoginClipboard = (
  agentId: string,
  flowId: string,
): Promise<string | null> =>
  invoke<string | null>('plugins_cli_official_accounts_login_detect_clipboard', {
    agentId,
    flowId,
  });

/** Persist the user-maintained note / plan label; `null` clears the field. */
export const updateAgentOfficialAccountMeta = (
  agentId: string,
  accountId: string,
  note: string | null,
  planType: string | null,
): Promise<AgentOfficialAccount> =>
  invoke<AgentOfficialAccount>('plugins_cli_official_accounts_update_meta', {
    agentId,
    accountId,
    note,
    planType,
  });

/** Backend clipboard copy; the token value never reaches this page. */
export const copyAgentOfficialAccountToken = (
  agentId: string,
  accountId: string,
  tokenKind: 'access' | 'refresh',
): Promise<void> =>
  invoke<void>('plugins_cli_official_accounts_copy_token', {
    agentId,
    accountId,
    tokenKind,
  });

/** Probe whether old `agy` / Antigravity desktop processes are still running. */
export const getAntigravityProcessStatus = (
  agentId: string,
): Promise<AntigravityProcessStatus> =>
  invoke<AntigravityProcessStatus>('plugins_cli_antigravity_process_status', { agentId });

/** End old `agy` processes and restart the desktop app. */
export const restartAntigravityProcesses = (
  agentId: string,
): Promise<AntigravityProcessRestartResult> =>
  invoke<AntigravityProcessRestartResult>('plugins_cli_antigravity_restart_processes', {
    agentId,
  });

/** Primary config file with every gateway-managed field hidden. */
export interface AgentCommonConfig {
  fileId: string;
  /** Manifest spelling, may contain `~`. */
  path: string;
  format: string;
  value: unknown;
}

export const getAgentCommonConfig = (agentId: string): Promise<AgentCommonConfig> =>
  invoke<AgentCommonConfig>('plugins_cli_common_config_get', { agentId });

export const saveAgentCommonConfig = (agentId: string, value: unknown): Promise<void> =>
  invoke<void>('plugins_cli_common_config_save', { agentId, value });

/** A notice text, either already localized or keyed by language. */
export type AgentLocalizedText =
  | string
  | {
      zh?: string;
      en?: string;
    };

export interface AgentDiagnosticNotice {
  level: 'info' | 'warning' | 'error';
  code: string;
  /** Optional heading. Never render `code` as the heading. */
  title?: AgentLocalizedText;
  message: AgentLocalizedText;
}

export const diagnoseAgent = (agentId: string): Promise<AgentDiagnosticNotice[]> =>
  invoke<AgentDiagnosticNotice[]>('plugins_cli_diagnose', { agentId });

export const listAgentCatalogModels = (agentId: string): Promise<AgentModel[]> =>
  invoke<AgentModel[]>('plugins_cli_list_models', { agentId });

export const testAgentProviderConnectivity = (
  agentId: string,
  input: AgentProviderConnectivityInput,
): Promise<AgentProviderConnectivityResult> =>
  invoke<AgentProviderConnectivityResult>('plugins_cli_test_connectivity', { agentId, input });

/** Agent-scoped prompt preset row (mirrors `AgentPromptConfigDto`). */
export interface AgentPromptConfigDto {
  id: string;
  name: string;
  content: string;
  /** Manifest spelling of the written rule file. */
  targetFile?: string | null;
  isApplied: boolean;
  sortIndex?: number | null;
  createdAt?: string | null;
  updatedAt?: string | null;
}

/** One local rule file found under the declared targets / globs. */
export interface AgentPromptLocalFile {
  /** Manifest spelling. */
  path: string;
  resolvedPath: string;
  exists: boolean;
  /** Whether this file is one of the writable prompt targets. */
  isTarget: boolean;
}

/** Read-only local rule files for the prompt section. */
export const listAgentLocalRuleFiles = (agentId: string): Promise<AgentPromptLocalFile[]> =>
  invoke<AgentPromptLocalFile[]>('plugins_cli_prompt_local_files', { agentId });
