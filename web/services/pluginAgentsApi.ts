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
}

export interface AgentGatewayConfig {
  protocol: 'chat' | 'responses' | 'anthropic' | 'gemini';
  modelRouting: 'passthrough' | 'mapped';
  usageGroup?: string | null;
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
}

export interface AgentCliInfo {
  id: string;
  name: string;
  icon: string;
  description: string;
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
  isApplied: boolean;
  isDisabled: boolean;
  sortIndex: number;
  /** Magpie plugin channel this row mirrors, when it was added from the plugin center. */
  pluginProviderId?: string | null;
}

export interface AgentProviderInput {
  name: string;
  baseUrl: string;
  apiKey: string;
  apiFormat: AgentApiFormat;
  defaultModel: string;
  models: AgentModel[];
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
  baseOrigin?: string | null;
  model?: string | null;
  files: AgentTakeoverFileStatus[];
  message?: string | null;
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
  invoke<AgentCliList>('plugin_agents_list');

export const setPluginAgentEnabled = (agentId: string, enabled: boolean): Promise<AgentCliInfo> =>
  invoke<AgentCliInfo>('plugin_agents_set_enabled', { agentId, enabled });

export const listAgentProviders = (agentId: string): Promise<AgentProvider[]> =>
  invoke<AgentProvider[]>('plugin_cli_providers_list', { agentId });

export const createAgentProvider = (
  agentId: string,
  input: AgentProviderInput,
): Promise<AgentProvider> =>
  invoke<AgentProvider>('plugin_cli_provider_create', { agentId, input });

export const updateAgentProvider = (
  agentId: string,
  providerId: string,
  input: AgentProviderInput,
): Promise<AgentProvider> =>
  invoke<AgentProvider>('plugin_cli_provider_update', { agentId, providerId, input });

export const deleteAgentProvider = (agentId: string, providerId: string): Promise<void> =>
  invoke<void>('plugin_cli_provider_delete', { agentId, providerId });

export const setAgentProviderDisabled = (
  agentId: string,
  providerId: string,
  disabled: boolean,
): Promise<void> =>
  invoke<void>('plugin_cli_provider_set_disabled', { agentId, providerId, disabled });

export const reorderAgentProviders = (
  agentId: string,
  orderedIds: string[],
): Promise<void> =>
  invoke<void>('plugin_cli_providers_reorder', { agentId, orderedIds });

export const applyAgentProvider = (
  agentId: string,
  providerId: string,
): Promise<AgentTakeoverStatus> =>
  invoke<AgentTakeoverStatus>('plugin_cli_provider_apply', { agentId, providerId });

export const restoreAgentDirect = (agentId: string): Promise<AgentTakeoverStatus> =>
  invoke<AgentTakeoverStatus>('plugin_cli_restore_direct', { agentId });

export const getAgentTakeoverStatus = (agentId: string): Promise<AgentTakeoverStatus> =>
  invoke<AgentTakeoverStatus>('plugin_cli_takeover_status', { agentId });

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
  invoke<AgentDiagnosticNotice[]>('plugin_cli_diagnose', { agentId });

export const listAgentCatalogModels = (agentId: string): Promise<AgentModel[]> =>
  invoke<AgentModel[]>('plugin_cli_list_models', { agentId });

export const fetchAgentProviderModels = (
  agentId: string,
  providerId: string,
): Promise<AgentModel[]> =>
  invoke<AgentModel[]>('plugin_cli_fetch_models', { agentId, providerId });

export const testAgentProviderConnectivity = (
  agentId: string,
  input: AgentProviderConnectivityInput,
): Promise<AgentProviderConnectivityResult> =>
  invoke<AgentProviderConnectivityResult>('plugin_cli_test_connectivity', { agentId, input });
