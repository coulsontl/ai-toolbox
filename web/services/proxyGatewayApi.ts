import { invoke } from '@tauri-apps/api/core';
import type { GatewayPrivacyDetail } from './gatewayPrivacyApi';
import type { ConnectivityTestResponse } from './opencodeApi';

export type GatewayCliKey =
  | 'claude'
  | 'codex'
  | 'grok'
  | 'kimi'
  | 'gemini'
  | 'antigravity'
  | 'opencode'
  | 'claude_desktop'
  // Takeover keys for the WorkBuddy family. Deliberately spelled differently
  // from the native-session keys so gateway-served requests stay distinguishable
  // in the usage table; the backend maps both back to the same reported tool.
  | 'workbuddy_desktop'
  | 'codebuddy_cli';
export type GatewayPricingModelSource = 'upstream' | 'requested';
export type GatewayProxyMode = 'single' | 'failover' | 'aggregate';
export type GatewayAggregateNamingMode = 'site_model' | 'model_at_site' | 'model_only';

/**
 * Aggregate-mode routing config. Every selected site becomes a candidate and
 * each request is routed by the model name the CLI asked for: the generated
 * model list exposes `<site_id><separator><model>` and the gateway strips that
 * prefix before forwarding. Mirrors the backend `AggregateManifestConfig`.
 */
export interface GatewayAggregateConfig {
  /** Selected site ids in display order, which is also the fallback order. */
  provider_ids: string[];
  /** Separator between site id and model name. Defaults to `.`. */
  separator: string;
  /** Optional selected-site aliases used in aggregate slugs and labels. */
  aliases?: Record<string, string>;
  /** Template used to name each selected `(site, model)` pair. */
  naming?: GatewayAggregateNamingMode;
  /**
   * Whether a request may fail over to another selected site when the site its
   * slug names fails.
   *
   * Absent means the backend default, which refuses cross-site failover: the
   * request fails instead of spending another site's balance.
   */
  cross_site_failover?: boolean;
  /**
   * Bare upstream model names promoted into Codex's visible model list, in
   * tick order. Unticked names remain addressable through hidden aliases.
   * Absent or empty keeps the legacy behavior of promoting none while still
   * publishing every declared bare name as a hidden alias.
   */
  subagent_exposed_models?: string[];
  /**
   * Codex `[agents]` defaults this aggregate takeover owns, if any.
   *
   * Aggregate mode replaces the model list, so a bare-name default such as
   * `gpt-5.6-luna` resolves through the published catalog. Absent when the
   * takeover wrote no `[agents]` keys, which is also how the restore knows to
   * leave the user's own settings alone.
   */
  subagent?: {
    model?: string;
    reasoning_effort?: string;
  };
}

/**
 * One bare model name available to the aggregate catalog's programmable
 * aliases, with the site that declares it.
 */
export interface GatewayAggregateBareModel {
  model: string;
  provider_id: string;
  provider_name: string;
}

/**
 * Read-only catalog view behind the aggregate drawer's exposure block.
 *
 * `entries` are bare names the generated catalog currently publishes, whether
 * visible or hidden. `bare_models` is the full universe the selected sites
 * declare, which supplies candidates before engagement and after selection
 * changes. Older backends omit it, hence the fallback in
 * `resolveSubagentExposureCandidates`.
 */
export interface GatewaySubagentCatalog {
  cli_key: GatewayCliKey;
  aggregate_mode: boolean;
  entries: GatewayAggregateBareModel[];
  bare_models?: GatewayAggregateBareModel[];
}

/** Default separator between site id and upstream model name in aggregate mode. */
export const DEFAULT_AGGREGATE_SEPARATOR = '.';

export interface AppProxyConfig {
  streaming_first_byte_timeout_secs?: number | null;
  streaming_idle_timeout_secs?: number | null;
  non_streaming_timeout_secs?: number | null;
  per_provider_retry_count?: number | null;
  max_retry_count?: number | null;
  retry_interval_secs?: number | null;
  cost_multiplier?: string | null;
  pricing_model_source?: GatewayPricingModelSource | string | null;
}

export interface GatewayPricingConfig {
  cost_multiplier: string;
  pricing_model_source: GatewayPricingModelSource;
}

/**
 * Long-context price override for one model. Applies when a single request's
 * prompt tokens strictly exceed `over_tokens`; omitted/null price fields
 * inherit the model's base price.
 */
export interface ModelPricingContextTier {
  over_tokens: number;
  input_cost_per_million?: string | null;
  output_cost_per_million?: string | null;
  cache_read_cost_per_million?: string | null;
  cache_creation_cost_per_million?: string | null;
}

export interface ModelPricing {
  model_id: string;
  display_name: string;
  input_cost_per_million: string;
  output_cost_per_million: string;
  cache_read_cost_per_million: string;
  cache_creation_cost_per_million: string;
  context_tiers?: ModelPricingContextTier[];
}

/** One remote price source the backend touched, in attempt order. */
export interface ModelPricingSyncAttempt {
  url: string;
  /** `null` for the source that succeeded. */
  error: string | null;
}

export interface ModelPricingSyncResult {
  inserted_count: number;
  /** Source that produced the rows, i.e. the last entry of `attempts`. */
  source_url: string;
  attempts: ModelPricingSyncAttempt[];
}

export interface ProxyGatewaySettings {
  enabled_on_startup: boolean;
  listen_host: string;
  listen_port: number;
  port_auto_select: boolean;
  wsl_host: string;
  enabled_cli_keys: GatewayCliKey[];
  /** Opt in to Codex Responses WebSocket; defaults to false for existing settings. */
  codex_websocket_enabled: boolean;
  /**
   * Offer Codex remote-compaction v2 turns to the upstream natively first.
   * Defaults to true for existing settings; when off, the Gateway summarizes
   * every compaction turn itself without probing the upstream.
   */
  codex_compaction_native_passthrough_enabled: boolean;
  request_log_enabled: boolean;
  request_log_level: string;
  metrics_enabled: boolean;
  /** Whether locally imported CLI session usage shows up in stats and requests. */
  session_usage_enabled: boolean;
  /**
   * Seconds between background local-session scans. Backend default is 30 and
   * the accepted range is 5–3600; older backend snapshots omit it.
   */
  session_usage_sync_interval_secs?: number;
  /** Show selected-range Token usage in the macOS/Linux status bar; hidden on Windows. */
  show_usage_in_status_bar: boolean;
  /** Skip candidates whose model catalog does not list the requested model (issue #414). */
  skip_undeclared_models: boolean;
  /**
   * Claude Code Auto mode: write `env.CLAUDE_CODE_AUTO_MODE_SERVER = "0"` into
   * a taken-over settings.json so Auto mode uses the client-side local
   * classifier. Ignored when the user already set the key, for direct official
   * Anthropic candidates, and while server-side safeguards are enabled.
   */
  claude_auto_mode_force_local_classifier: boolean;
  /** Claude Code Auto mode: evaluate `dangerous_tool_use` with the guard model. */
  claude_safeguards_enabled: boolean;
  /** Guard model: `<channel_id>/<model>`, a model-route name, or a bare model id. */
  claude_safeguards_classifier_model: string;
  /** Per-call guard model timeout in seconds (backend range 5..=120, default 20). */
  claude_safeguards_timeout_secs: number;
  store_request_body: boolean;
  store_headers: boolean;
  store_response_body: boolean;
  thinking_rectifier_enabled: boolean;
  responses_encrypted_content_rectifier_enabled: boolean;
  thinking_budget_rectifier_enabled: boolean;
  cache_injection_enabled: boolean;
  lossy_rejection_enabled: boolean;
  streaming_first_byte_timeout_secs: number;
  streaming_idle_timeout_secs: number;
  non_streaming_timeout_secs: number;
  /** Maximum accepted request body size in MiB (1..=512, default 200). */
  max_request_body_mb: number;
  log_retention_days: number;
  log_max_dir_size_mb: number;
  log_max_body_size_kb: number;
  per_provider_retry_count: number;
  max_retry_count: number;
  retry_interval_secs: number;
  /** Per-request budget (seconds) for automatic HTTP 429 wait-and-retry; 0 disables it. */
  rate_limit_retry_budget_secs: number;
  /** Comma-separated HTTP status codes/ranges, e.g. "400,401,429,500-599". */
  retryable_status_codes: string;
  app_configs: Partial<Record<GatewayCliKey, AppProxyConfig>>;
  model_failure_score_threshold: number;
  model_failure_window_seconds: number;
  model_base_cooldown_seconds: number;
  model_max_cooldown_seconds: number;
  half_open_success_required: number;
}

/** Compact default matching historical gateway retry status behavior. */
export const DEFAULT_RETRYABLE_STATUS_CODES = '400-404,408,429,500-599';

export interface ProxyGatewayStatus {
  running: boolean;
  base_url: string | null;
  listen_host: string;
  listen_port: number | null;
  active_connections: number;
  requests_per_minute: number;
  requests_per_minute_by_cli: Partial<Record<GatewayCliKey, number>>;
  last_error: string | null;
  /** Effective request body limit (MiB) when `AI_TOOLBOX_MAX_REQUEST_BODY_MB` overrides it. */
  max_request_body_mb_env_override?: number | null;
}

export interface GatewayFailoverEvent {
  cli_key: GatewayCliKey;
  from_provider_id: string;
  from_provider_name: string | null;
  to_provider_id: string;
  to_provider_name: string | null;
}

export interface ProxyGatewayPortCheckInput {
  listen_host: string;
  listen_port: number;
}

export interface ProxyGatewayPortCheckResult {
  available: boolean;
  listen_host: string;
  listen_port: number;
}

export interface ProxyGatewayHealthCheckResult {
  ok: boolean;
  status_code: number | null;
  error: string | null;
}

export interface GatewayConnectivityTestRequest {
  cliKey: GatewayCliKey;
  providerId: string;
  prompt: string;
  stream?: boolean;
  modelIds: string[];
  timeoutSecs?: number;
  /** Send a tiny test image so the relayed upstream must actually read it. */
  visionProbe?: boolean;
}

export type GatewayCliTakeoverState =
  | 'direct'
  | 'takeover_applied'
  | 'gateway_stopped'
  | 'outdated_origin'
  | 'drifted'
  | 'no_proxy_provider'
  | 'restore_unavailable'
  | 'unsupported'
  | 'error';

export type GatewayCliStatusDot = 'gray' | 'green' | 'orange' | 'red';

export interface GatewayManagedTarget {
  kind: string;
  path: string;
  existed: boolean;
}

export interface ProviderPriorityEntry {
  provider_id: string;
  label: string;
}

export interface GatewayCliTakeoverStatus {
  cli_key: GatewayCliKey;
  state: GatewayCliTakeoverState;
  dot: GatewayCliStatusDot;
  can_takeover: boolean;
  can_restore_direct: boolean;
  gateway_origin: string | null;
  runtime_root: string | null;
  managed_targets: GatewayManagedTarget[];
  mode: GatewayProxyMode | null;
  primary_provider_id: string | null;
  /** Present only for aggregate-mode manifests; absent for single/failover. */
  aggregate?: GatewayAggregateConfig | null;
  provider_priorities: ProviderPriorityEntry[];
  message: string | null;
}

export interface ProxyGatewayStopPreflight {
  allowed: boolean;
  blocking_cli_takeovers: GatewayCliTakeoverStatus[];
  message: string | null;
}

export interface ProxyGatewayRequestLogListInput {
  limit?: number | null;
}

/** Transport a gateway request actually used. */
export type GatewayRequestTransport = 'http' | 'websocket';

/**
 * Request kind carried by gateway live rows and logs. `model_list` is accepted
 * as a superset value for forward compatibility; the backend currently reports
 * model-list traffic as a plain `request`, so the request view also derives it
 * from the HTTP method and path.
 */
export type GatewayRequestKind =
  | 'request'
  | 'websocket_handshake'
  | 'websocket_warmup'
  | 'model_list';

/** Forwarding stage of an in-flight gateway request. */
export type GatewayLiveRequestPhase = 'connecting' | 'waiting' | 'streaming' | 'retrying';

/**
 * One request currently passing through the gateway.
 *
 * Live rows never carry usage, cost or a final status: those only exist after
 * the request lands in the request log. `started_at_ms` and
 * `phase_started_at_ms` are epoch milliseconds so the list can tick elapsed
 * time locally without re-fetching.
 */
export interface GatewayLiveRequestItem {
  trace_id: string;
  cli_key: GatewayUsageTool | null;
  app_type: string;
  provider_id: string | null;
  provider_name: string | null;
  route_name: string;
  method: string;
  path: string;
  requested_model: string | null;
  upstream_model: string | null;
  upstream_model_name?: string | null;
  reasoning_effort: string | null;
  service_tier: string | null;
  request_kind: GatewayRequestKind;
  transport: GatewayRequestTransport;
  phase: GatewayLiveRequestPhase;
  started_at_ms: number;
  phase_started_at_ms: number;
  first_token_ms: number | null;
  attempt_count: number;
  is_streaming: boolean;
  /** Optional source/audit fields supplied by server-mode gateways. */
  client_ip?: string | null;
  user_agent?: string | null;
  auth_outcome?: string | null;
  api_key_name?: string | null;
}

export interface GatewayRequestLogFilters {
  data_source?: 'proxy' | 'session' | null;
  cli_key?: GatewayUsageToolFilter | null;
  provider_name?: string | null;
  model?: string | null;
  status_code?: number | null;
  start_date?: number | null;
  end_date?: number | null;
  /** When true, backend excludes GET/HEAD model-list requests from the result set. */
  exclude_model_list?: boolean | null;
  /**
   * When true, surface only failed requests. A request counts as failed when
   * its HTTP status is non-2xx/3xx, or its recorded stream outcome is
   * incomplete/failed/canceled — so a 200 whose stream never delivered a
   * terminal event to the client is no longer hidden as a clean success.
   */
  only_failed?: boolean | null;
  /** Case-insensitive fuzzy search across source IP and API key name. */
  search?: string | null;
}

export interface GatewayPaginatedRequestLogs {
  data: GatewayRequestLogItem[];
  total: number;
  page: number;
  page_size: number;
}

export interface GatewayRequestLogItem {
  transport?: 'http' | 'websocket';
  request_kind?: 'request' | 'websocket_handshake' | 'websocket_warmup';
  /**
   * Canonical kinds of native/hosted tools the upstream actually invoked.
   * Empty means "nothing observed" — legacy rows, imported session usage and
   * locally rejected requests were never inspected — so it must never render
   * as "no tool was used".
   */
  native_tools_used?: string[];
  stream_outcome?: 'completed' | 'failed' | 'incomplete' | 'canceled' | null;
  usage_metadata?: SessionUsageMetadata | null;
  extra_tokens?: number;
  trace_id: string;
  data_source: string;
  cli_key: GatewayUsageTool;
  /** `agent:<id>` for plugin CLIs, else absent. */
  app_type?: string | null;
  /** Codex auxiliary task this request serves; absent on ordinary turns. */
  aux_task?: GatewayAuxTaskKind | null;
  /** `explicit` / `main` / `auto_kept` / `auto_fallback` / `none`. */
  aux_route_source?: GatewayAuxRouteSource | null;
  route_name?: string | null;
  method?: string | null;
  path?: string | null;
  provider_id: string;
  provider_name: string | null;
  requested_model: string | null;
  upstream_model_id: string;
  upstream_model_name?: string | null;
  reasoning_effort: string | null;
  /** Billed premium service tier ('fast' / 'ultrafast'), else null. */
  service_tier: string | null;
  /**
   * On a Codex remote compaction v2 turn: `native` when the upstream wrote the
   * `compaction` item, `fallback` when a pass-through attempt was refused and
   * the gateway summarized instead, `simulated` when the target protocol could
   * never serve the turn natively in the first place. Null on every other
   * request.
   */
  compaction_mode: string | null;
  status_code: number;
  success: boolean;
  error_message: string | null;
  error_category: string | null;
  created_at: string;
  duration_ms: number;
  input_tokens: number;
  output_tokens: number;
  cache_read_tokens: number;
  cache_creation_tokens: number;
  total_tokens: number;
  total_cost_usd: string;
  /** Context-length pricing tier that produced the cost, e.g. "272000". */
  pricing_tier?: string | null;
  is_streaming: boolean;
  first_token_ms: number | null;
  detail_file?: string | null;
  detail_offset?: number | null;
  /** Optional source/audit fields supplied by server-mode gateways. */
  client_ip?: string | null;
  user_agent?: string | null;
  auth_outcome?: string | null;
  api_key_name?: string | null;
  api_key_id?: string | null;
}

export interface GatewayUsageSummary {
  total_requests: number;
  total_cost_usd: string;
  total_input_tokens: number;
  total_output_tokens: number;
  total_cache_read_tokens: number;
  total_cache_creation_tokens: number;
  success_rate: number;
  total_tokens: number;
}

export interface GatewayUsageSummaryByCli {
  cli_key: GatewayUsageTool;
  /** `agent:<id>` for plugin CLIs, else absent. */
  app_type?: string | null;
  summary: GatewayUsageSummary;
}

export interface GatewayUsageTrendPoint {
  date: string;
  request_count: number;
  total_cost_usd: string;
  total_tokens: number;
  input_tokens: number;
  output_tokens: number;
  cache_read_tokens: number;
  cache_creation_tokens: number;
}

export interface GatewayProviderStats {
  cli_key: GatewayUsageTool;
  /** `agent:<id>` for plugin CLIs, else absent. */
  app_type?: string | null;
  provider_id: string;
  provider_name: string | null;
  request_count: number;
  total_tokens: number;
  total_cost_usd: string;
  success_rate: number;
  avg_latency_ms: number | null;
  cache_hit_rate: number | null;
}

/**
 * One project the local CLIs worked in. Only imported session usage carries a
 * working directory, so proxy traffic never appears here; an empty
 * `project_path` is the "unknown project" bucket.
 */
export interface GatewayProjectStats {
  project_path: string;
  session_count: number;
  request_count: number;
  total_tokens: number;
  total_cost_usd: string;
  top_model: string | null;
  cli_keys: GatewayUsageTool[];
  /**
   * Every CLI that worked in this project, deduped and sorted by the backend.
   * Built-in tools use `cli_key.as_str()`; plugin CLIs use `agent:<id>`.
   * Absent on older backends; fall back to `cli_keys`.
   */
  app_types?: string[];
  last_active: string | null;
}

export type GatewayModelStatsGroupBy = 'requested' | 'upstream';

/** One upstream (channel + model) slice of a requested-model statistics row. */
export interface GatewayModelUpstreamBreakdown {
  provider_id: string;
  provider_name?: string | null;
  upstream_model_id: string;
  upstream_model_name?: string | null;
  request_count: number;
  total_tokens: number;
  total_cost_usd: string;
}

export interface GatewayModelStats {
  cli_key: GatewayUsageTool;
  /** `agent:<id>` for plugin CLIs, else absent. */
  app_type?: string | null;
  model: string;
  /** Human-readable alias for `model` when the model catalog declares one. */
  model_display_name?: string | null;
  /** Per-channel/upstream split of a `requested`-grouped row. */
  upstream_breakdown?: GatewayModelUpstreamBreakdown[];
  request_count: number;
  total_tokens: number;
  total_cost_usd: string;
  success_rate: number | null;
  avg_latency_ms: number | null;
  cache_hit_rate: number | null;
  /** Whether `model_pricing` can price this model id at all (backend matcher). */
  has_pricing: boolean;
  /** The per-million prices the backend's matcher resolved, when any. */
  pricing?: ModelPricing | null;
}

/** Compact Codex auxiliary-task kind persisted with a gateway request. */
export type GatewayAuxTaskKind =
  | 'other'
  | 'title'
  | 'description'
  | 'summary'
  | 'prediction'
  | 'memory'
  | 'auto_review';

/** How the auxiliary model was chosen for the final upstream attempt. */
export type GatewayAuxRouteSource =
  | 'explicit'
  | 'main'
  | 'auto_kept'
  | 'auto_fallback'
  | 'none';

/** Detail-only auxiliary-routing context; absent on ordinary turns. */
export interface GatewayAuxiliaryMetadata {
  configured_mode?: 'auto' | 'main' | 'model' | null;
  raw_kind?: string | null;
  target_protocol?: string | null;
  shaped: boolean;
  route_applied: boolean;
  route_error?: string | null;
}

export interface GatewayRequestLogSummary {
  transport?: 'http' | 'websocket';
  request_kind?: 'request' | 'websocket_handshake' | 'websocket_warmup';
  stream_outcome?: 'completed' | 'failed' | 'incomplete' | 'canceled' | null;
  usage_metadata?: SessionUsageMetadata | null;
  trace_id: string;
  data_source?: string | null;
  started_at: string;
  ended_at: string;
  cli_key: GatewayUsageTool | null;
  /** Codex auxiliary task this request serves; absent on ordinary turns. */
  aux_task?: GatewayAuxTaskKind | null;
  /** `explicit` / `main` / `auto_kept` / `auto_fallback` / `none`. */
  aux_route_source?: GatewayAuxRouteSource | null;
  route_name: string;
  method: string;
  path: string;
  provider_id: string | null;
  provider_name: string | null;
  requested_model: string | null;
  upstream_model_id: string | null;
  upstream_model_name?: string | null;
  reasoning_effort?: string | null;
  /** Billed premium service tier ('fast' / 'ultrafast'), else null. */
  service_tier?: string | null;
  /** `native` / `fallback` / `simulated` on a Codex remote compaction v2 turn, else null. */
  compaction_mode?: string | null;
  upstream_url: string | null;
  status_code: number | null;
  upstream_status_code: number | null;
  success: boolean;
  error_category: string | null;
  error_message: string | null;
  duration_ms: number;
  attempt_count: number;
  total_attempt_count: number;
  failover: boolean;
  input_tokens: number | null;
  output_tokens: number | null;
  cache_read_tokens: number | null;
  cache_creation_tokens: number | null;
  total_tokens: number | null;
  request_body_bytes: number;
  response_body_bytes: number;
  /** Pricing table row that priced this request, when a tier was selected. */
  pricing_model?: string | null;
  /** Context-length pricing tier that produced the cost, e.g. "272000". */
  pricing_tier?: string | null;
  is_streaming: boolean;
  first_token_ms: number | null;
  /** Optional source/audit fields supplied by server-mode gateways. */
  client_ip?: string | null;
  user_agent?: string | null;
  auth_outcome?: string | null;
  api_key_name?: string | null;
  api_key_id?: string | null;
}

export interface GatewayProviderAttempt {
  provider_id: string | null;
  provider_name: string | null;
  upstream_model_id: string | null;
  upstream_model_name?: string | null;
  status_code: number | null;
  success: boolean;
  error_category: string | null;
  error_message: string | null;
  attempt_count: number;
  total_attempt_count: number;
  /** Detail-only timing; absent on rows written before this field existed. */
  started_at?: string | null;
  /** Detail-only attempt duration, including the streaming first-chunk check. */
  duration_ms?: number | null;
  /** Wait performed before this attempt, if any. */
  retry_wait_ms?: number | null;
  /** Whether this attempt's channel was selected via model-router session stickiness. */
  sticky_hit?: boolean | null;
}

/**
 * One native/hosted tool seen on the request. Detail-only: the list endpoint
 * reads the compact SQLite summary, which never carries these markers.
 */
export interface GatewayNativeToolRecord {
  /** Canonical kind shared by every protocol (`web_search`, `mcp`, …). */
  kind: string;
  declared: boolean;
  forwarded: boolean;
  used: boolean;
}

/** One gateway-side rewrite applied to the outbound request. Detail-only. */
export interface GatewayRequestRewrite {
  kind: string;
  detail?: string | null;
}

export interface GatewayRequestLogDetail extends GatewayRequestLogSummary {
  privacy?: GatewayPrivacyDetail | null;
  auxiliary?: GatewayAuxiliaryMetadata | null;
  native_tools?: GatewayNativeToolRecord[];
  rewrites?: GatewayRequestRewrite[];
  websocket?: {
    connection_id: string;
    response_id: string | null;
    stream_id: string | null;
    previous_response_id: string | null;
    event_type: string | null;
    handshake_status: number;
    upstream_handshake_status: number | null;
    error_status: number | null;
    fallback_reason: string | null;
    handshake_attempts?: GatewayProviderAttempt[];
    close_code?: number | null;
    close_reason?: string | null;
    close_initiator?: string | null;
    last_event_type?: string | null;
    last_event_elapsed_ms?: number | null;
  } | null;
  request_headers: Record<string, string> | null;
  request_body: string | null;
  upstream_request_body: string | null;
  /** Redacted headers actually sent upstream; absent on older logs and session rows. */
  upstream_request_headers?: Record<string, string> | null;
  /** Final request body after provider-level plugin rewrites; absent when no plugin ran. */
  plugin_request_body?: string | null;
  response_headers: Record<string, string> | null;
  upstream_response_body: string | null;
  response_body: string | null;
  provider_attempts: GatewayProviderAttempt[];
}

export type ModelHealthStateKind = 'healthy' | 'degraded' | 'cooling_down' | 'probing';
export type GatewayModelHealthScope = 'model' | 'provider';

export interface GatewayModelHealthItem {
  scope: GatewayModelHealthScope;
  cli_key: GatewayCliKey;
  provider_id: string;
  provider_name: string | null;
  upstream_model_id: string | null;
  state: ModelHealthStateKind;
  failure_score: number;
  consecutive_open_count: number;
  half_open_success_count: number;
  next_retry_at: string | null;
  last_failure_at: string | null;
  last_error_category: string | null;
}

export type GatewaySessionImportCli = 'all' | GatewayUsageTool;

export interface GatewaySessionUsageImportInput {
  cli_key: GatewaySessionImportCli;
}

export interface GatewaySessionUsageImportResult {
  scanned_files: number;
  parsed_records: number;
  inserted_records: number;
  updated_records: number;
  skipped_records: number;
  failed_files: number;
}

export interface DataSourceBreakdownInput {
  cli_key?: GatewayUsageToolFilter | null;
  start_unix_secs?: number | null;
  end_unix_secs?: number | null;
}

export interface DataSourceBreakdownItem {
  data_source: string;
  request_count: number;
}

export const getProxyGatewaySettings = async (): Promise<ProxyGatewaySettings> => {
  return invoke<ProxyGatewaySettings>('proxy_gateway_get_settings');
};

export const updateProxyGatewaySettings = async (
  settings: ProxyGatewaySettings
): Promise<ProxyGatewaySettings> => {
  return invoke<ProxyGatewaySettings>('proxy_gateway_update_settings', { settings });
};

const normalizeGatewayPricingModelSource = (
  value: string | null | undefined
): GatewayPricingModelSource => {
  return value === 'requested' || value === 'request' ? 'requested' : 'upstream';
};

const getGatewayPricingConfigFromSettings = (
  settings: ProxyGatewaySettings,
  cliKey: GatewayCliKey
): GatewayPricingConfig => {
  const appConfig = settings.app_configs?.[cliKey];
  return {
    cost_multiplier: appConfig?.cost_multiplier?.trim() || '1.0',
    pricing_model_source: normalizeGatewayPricingModelSource(appConfig?.pricing_model_source),
  };
};

export const getModelPricingList = async (): Promise<ModelPricing[]> => {
  return invoke<ModelPricing[]>('get_model_pricing_list');
};

export const upsertModelPricing = async (pricing: ModelPricing): Promise<ModelPricing> => {
  return invoke<ModelPricing>('upsert_model_pricing', { pricing });
};

export const deleteModelPricing = async (modelId: string): Promise<void> => {
  return invoke<void>('delete_model_pricing', { modelId });
};

export const fetchRemoteModelPricing = async (): Promise<ModelPricingSyncResult> => {
  return invoke<ModelPricingSyncResult>('fetch_remote_model_pricing');
};

/**
 * Startup sync of the official price list. Failure is non-fatal and stays out of
 * the UI: the bundled list is already seeded, and the manual sync button in the
 * pricing modal surfaces errors with an actionable message.
 */
export const syncRemoteModelPricingInBackground = async (): Promise<void> => {
  try {
    await fetchRemoteModelPricing();
  } catch (error) {
    console.warn('[gateway] remote model pricing sync failed', error);
  }
};

export const getGatewayPricingConfig = async (
  cliKey: GatewayCliKey
): Promise<GatewayPricingConfig> => {
  const settings = await getProxyGatewaySettings();
  return getGatewayPricingConfigFromSettings(settings, cliKey);
};

export const saveGatewayPricingConfig = async (
  cliKey: GatewayCliKey,
  config: GatewayPricingConfig
): Promise<GatewayPricingConfig> => {
  const settings = await getProxyGatewaySettings();
  const nextSettings: ProxyGatewaySettings = {
    ...settings,
    app_configs: {
      ...(settings.app_configs ?? {}),
      [cliKey]: {
        ...(settings.app_configs?.[cliKey] ?? {}),
        cost_multiplier: config.cost_multiplier.trim(),
        pricing_model_source: config.pricing_model_source,
      },
    },
  };
  const savedSettings = await updateProxyGatewaySettings(nextSettings);
  return getGatewayPricingConfigFromSettings(savedSettings, cliKey);
};

export const startProxyGateway = async (
  settings?: ProxyGatewaySettings
): Promise<ProxyGatewayStatus> => {
  return invoke<ProxyGatewayStatus>('proxy_gateway_start', { settings: settings ?? null });
};

export const stopProxyGateway = async (): Promise<ProxyGatewayStatus> => {
  return invoke<ProxyGatewayStatus>('proxy_gateway_stop');
};

export const restartProxyGateway = async (): Promise<ProxyGatewayStatus> => {
  return invoke<ProxyGatewayStatus>('proxy_gateway_restart');
};

export const getProxyGatewayStatus = async (): Promise<ProxyGatewayStatus> => {
  return invoke<ProxyGatewayStatus>('proxy_gateway_status');
};

export const checkProxyGatewayHealth = async (): Promise<ProxyGatewayHealthCheckResult> => {
  return invoke<ProxyGatewayHealthCheckResult>('proxy_gateway_health_check');
};

export const testGatewayProviderModelConnectivity = async (
  request: GatewayConnectivityTestRequest
): Promise<ConnectivityTestResponse> => {
  return invoke<ConnectivityTestResponse>('proxy_gateway_test_provider_model_connectivity', { request });
};

export const checkProxyGatewayPortAvailable = async (
  input: ProxyGatewayPortCheckInput
): Promise<ProxyGatewayPortCheckResult> => {
  return invoke<ProxyGatewayPortCheckResult>('proxy_gateway_check_port_available', { input });
};

/**
 * CLIs the gateway can take over (backend `GatewayCliKey::supported_mvp()`).
 *
 * Narrower than `GATEWAY_USAGE_TOOLS`: usage collection does not imply the
 * gateway can rewrite the CLI's config and convert its protocol. Provider
 * forms use this to grey out protocol selectors that only work via the
 * gateway.
 */
export const getProxyGatewaySupportedCliKeys = async (): Promise<GatewayCliKey[]> => {
  return invoke<GatewayCliKey[]>('proxy_gateway_supported_cli_keys');
};

export const getProxyGatewayCliStatuses = async (): Promise<GatewayCliTakeoverStatus[]> => {
  return invoke<GatewayCliTakeoverStatus[]>('proxy_gateway_cli_statuses');
};

export const getProxyGatewayCliStatus = async (
  cliKey: GatewayCliKey
): Promise<GatewayCliTakeoverStatus> => {
  return invoke<GatewayCliTakeoverStatus>('proxy_gateway_cli_status', { cliKey });
};

export const engageProxyGatewaySingle = async (
  cliKey: GatewayCliKey,
  providerId: string
): Promise<GatewayCliTakeoverStatus> => {
  return invoke<GatewayCliTakeoverStatus>('proxy_gateway_engage_single', { cliKey, providerId });
};

export const engageProxyGatewayFailover = async (
  cliKey: GatewayCliKey
): Promise<GatewayCliTakeoverStatus> => {
  return invoke<GatewayCliTakeoverStatus>('proxy_gateway_engage_failover', { cliKey });
};

export const engageProxyGatewayAggregate = async (
  cliKey: GatewayCliKey,
  providerIds: string[],
  separator: string,
  aliases?: Record<string, string>,
  naming: GatewayAggregateNamingMode = 'site_model',
  subagentModel?: string,
  subagentReasoningEffort?: string,
  crossSiteFailover?: boolean,
  subagentExposedModels?: string[],
): Promise<GatewayCliTakeoverStatus> => {
  return invoke<GatewayCliTakeoverStatus>('proxy_gateway_engage_aggregate', {
    cliKey,
    providerIds,
    separator,
    aliases: aliases ?? {},
    naming,
    subagentModel,
    subagentReasoningEffort,
    crossSiteFailover: crossSiteFailover ?? false,
    // Always a concrete set: an empty array is the backend's "publish every
    // bare model" default and is exactly what "expose all" sends.
    subagentExposedModels: subagentExposedModels ?? [],
  });
};

/**
 * Read the saved aggregate draft: the site selection the settings page shows
 * while aggregate mode is not engaged.
 */
export const getProxyGatewayAggregateDraft = async (
  cliKey: GatewayCliKey,
): Promise<GatewayAggregateConfig | null> => {
  return invoke<GatewayAggregateConfig | null>('proxy_gateway_aggregate_draft', { cliKey });
};

  /**
   * Read bare-name entries in the aggregate catalog, plus the full universe the
   * selected sites declare.
   *
   * Read-only and local-only: it reads the engaged manifest or draft selection,
   * the generated catalog file and the selected providers' declared models.
   */
export const getProxyGatewaySubagentCatalog = async (
  cliKey: GatewayCliKey,
  providerIds?: string[],
): Promise<GatewaySubagentCatalog> => {
  const args = providerIds === undefined ? { cliKey } : { cliKey, providerIds };
  return invoke<GatewaySubagentCatalog>('proxy_gateway_subagent_catalog', args);
};

/**
 * Persist the aggregate draft without engaging the mode, so the selection
 * survives closing the editor. No CLI runtime config is rewritten and the
 * gateway does not have to be running.
 */
export const saveProxyGatewayAggregateDraft = async (
  cliKey: GatewayCliKey,
  providerIds: string[],
  separator: string,
  aliases?: Record<string, string>,
  naming: GatewayAggregateNamingMode = 'site_model',
  crossSiteFailover?: boolean,
  subagentExposedModels?: string[],
): Promise<GatewayAggregateConfig> => {
  return invoke<GatewayAggregateConfig>('proxy_gateway_save_aggregate_draft', {
    cliKey,
    providerIds,
    separator,
    aliases: aliases ?? {},
    naming,
    crossSiteFailover: crossSiteFailover ?? false,
    subagentExposedModels: subagentExposedModels ?? [],
  });
};

export const disengageProxyGatewayFailover = async (
  cliKey: GatewayCliKey
): Promise<GatewayCliTakeoverStatus> => {
  return invoke<GatewayCliTakeoverStatus>('proxy_gateway_disengage_failover', { cliKey });
};

export const restoreProxyGatewayCliDirect = async (
  cliKey: GatewayCliKey
): Promise<GatewayCliTakeoverStatus> => {
  return invoke<GatewayCliTakeoverStatus>('proxy_gateway_restore_cli_direct', { cliKey });
};

export const switchProxyGatewayPrimaryProvider = async (
  cliKey: GatewayCliKey,
  providerId: string
): Promise<GatewayCliTakeoverStatus> => {
  return invoke<GatewayCliTakeoverStatus>('proxy_gateway_switch_primary_provider', { cliKey, providerId });
};

export const preflightStopProxyGateway = async (): Promise<ProxyGatewayStopPreflight> => {
  return invoke<ProxyGatewayStopPreflight>('proxy_gateway_stop_preflight');
};

export const listProxyGatewayRequestLogs = async (
  filters: GatewayRequestLogFilters = {},
  page = 0,
  pageSize = 20,
  input: ProxyGatewayRequestLogListInput | null = null
): Promise<GatewayPaginatedRequestLogs> => {
  return invoke<GatewayPaginatedRequestLogs>('proxy_gateway_request_logs', {
    filters,
    page,
    pageSize,
    input,
  });
};

/**
 * Snapshot of every request currently in flight. The backend also pushes the
 * same shape on `gateway-live-requests-changed`; the command exists so a fresh
 * mount does not have to wait for the next change event.
 */
export const getProxyGatewayLiveRequests = async (): Promise<GatewayLiveRequestItem[]> => {
  return invoke<GatewayLiveRequestItem[]>('proxy_gateway_live_requests');
};

export const getProxyGatewayRequestLogDetail = async (
  traceId: string
): Promise<GatewayRequestLogDetail | null> => {
  return invoke<GatewayRequestLogDetail | null>('proxy_gateway_request_log_detail', { traceId });
};

export const exportProxyGatewayRequestLogDetail = async (
  traceId: string,
  exportPath: string
): Promise<void> => {
  return invoke<void>('proxy_gateway_export_request_log_detail', { traceId, exportPath });
};

export const getProxyGatewayUsageSummary = async (
  startDate?: number,
  endDate?: number,
  cliKey?: GatewayUsageToolFilter
): Promise<GatewayUsageSummary> => {
  return invoke<GatewayUsageSummary>('proxy_gateway_usage_summary', {
    startDate: startDate ?? null,
    endDate: endDate ?? null,
    cliKey: cliKey ?? null,
  });
};

export const getProxyGatewayUsageSummaryByCli = async (
  startDate?: number,
  endDate?: number
): Promise<GatewayUsageSummaryByCli[]> => {
  return invoke<GatewayUsageSummaryByCli[]>('proxy_gateway_usage_summary_by_cli', {
    startDate: startDate ?? null,
    endDate: endDate ?? null,
  });
};

export const getProxyGatewayUsageTrends = async (
  startDate?: number,
  endDate?: number,
  cliKey?: GatewayUsageToolFilter
): Promise<GatewayUsageTrendPoint[]> => {
  return invoke<GatewayUsageTrendPoint[]>('proxy_gateway_usage_trends', {
    startDate: startDate ?? null,
    endDate: endDate ?? null,
    cliKey: cliKey ?? null,
  });
};

export const getProxyGatewayProviderStats = async (
  startDate?: number,
  endDate?: number,
  cliKey?: GatewayUsageToolFilter
): Promise<GatewayProviderStats[]> => {
  return invoke<GatewayProviderStats[]>('proxy_gateway_provider_stats', {
    startDate: startDate ?? null,
    endDate: endDate ?? null,
    cliKey: cliKey ?? null,
  });
};

export const getProxyGatewayProjectStats = async (
  startDate?: number,
  endDate?: number,
  cliKey?: GatewayUsageToolFilter
): Promise<GatewayProjectStats[]> => {
  return invoke<GatewayProjectStats[]>('proxy_gateway_project_stats', {
    startDate: startDate ?? null,
    endDate: endDate ?? null,
    cliKey: cliKey ?? null,
  });
};

export const getProxyGatewayModelStats = async (
  startDate?: number,
  endDate?: number,
  cliKey?: GatewayUsageToolFilter,
  groupBy?: GatewayModelStatsGroupBy
): Promise<GatewayModelStats[]> => {
  return invoke<GatewayModelStats[]>('proxy_gateway_model_stats', {
    startDate: startDate ?? null,
    endDate: endDate ?? null,
    cliKey: cliKey ?? null,
    groupBy: groupBy ?? null,
  });
};

/**
 * Plugin CLIs that recorded usage, in their display order (installed first).
 * Uninstalled plugins with history are still returned so their rows stay
 * filterable and named by their agent id.
 */
export const getProxyGatewayUsageTools = async (): Promise<GatewayDynamicUsageTool[]> => {
  return invoke<GatewayDynamicUsageTool[]>('proxy_gateway_usage_tools');
};

export const importProxyGatewaySessionUsage = async (
  input: GatewaySessionUsageImportInput
): Promise<GatewaySessionUsageImportResult> => {
  return invoke<GatewaySessionUsageImportResult>('proxy_gateway_import_session_usage', { input });
};

/**
 * Backup, clear and re-import session usage from the CLI transcripts. The
 * backend refuses to run when a CLI's sources resolve to nothing but imported
 * rows exist, so an unmounted root cannot wipe history.
 */
export const rebuildProxyGatewaySessionUsage = async (
  input: GatewaySessionUsageImportInput
): Promise<GatewaySessionUsageImportResult> => {
  return invoke<GatewaySessionUsageImportResult>('proxy_gateway_rebuild_session_usage', { input });
};

export type GatewaySessionRebuildPhase =
  | 'backing_up'
  | 'clearing'
  | 'scanning_files'
  | 'importing_files'
  | 'reconcile_late_rows'
  | 'retire_desktop_records'
  | 'reconcile_costs'
  | 'rollup_and_prune'
  | 'done'
  | 'failed';

export interface GatewaySessionRebuildProgress {
  phase: GatewaySessionRebuildPhase;
  total_files: number;
  processed_files: number;
  inserted_records: number;
  updated_records: number;
  skipped_records: number;
  failed_files: number;
  started_at: string;
  finished_at: string | null;
  error: string | null;
}

/**
 * Starts a rebuild in the background and returns at once. Poll
 * `getProxyGatewaySessionRebuildProgress` while it runs; the final counts land
 * in the same snapshot.
 *
 * The progress lives in the backend, so a view that unmounts (tab switch)
 * still sees the running task when it mounts again. A finished snapshot is
 * returned exactly once, which is what lets a remount report the outcome
 * without repeating it on every later visit.
 */
export const startProxyGatewaySessionRebuild = async (
  input: GatewaySessionUsageImportInput
): Promise<void> => {
  return invoke<void>('proxy_gateway_start_session_usage_rebuild', { input });
};

export const getProxyGatewaySessionRebuildProgress = async (): Promise<GatewaySessionRebuildProgress | null> => {
  return invoke<GatewaySessionRebuildProgress | null>('proxy_gateway_session_usage_rebuild_progress');
};

export const getProxyGatewayDataSourceBreakdown = async (
  input: DataSourceBreakdownInput = {}
): Promise<DataSourceBreakdownItem[]> => {
  return invoke<DataSourceBreakdownItem[]>('proxy_gateway_data_source_breakdown', {
    input: {
      cli_key: input.cli_key ?? null,
      start_unix_secs: input.start_unix_secs ?? null,
      end_unix_secs: input.end_unix_secs ?? null,
    },
  });
};

export const listProxyGatewayModelHealthEntries = async (): Promise<GatewayModelHealthItem[]> => {
  return invoke<GatewayModelHealthItem[]>('proxy_gateway_model_health_entries');
};

/** Collecting local usage does not enable proxy takeover for a tool. */
export type GatewayUsageTool =
  | GatewayCliKey
  | 'pi'
  | 'oh_my_pi'
  | 'omo_native'
  | 'dsh'
  | 'hermes'
  | 'openclaw'
  | 'kimi_cli'
  | 'zcode'
  | 'mimocode'
  | 'prime_agent'
  | 'devin'
  | 'musecode'
  | 'cmdcode'
  | 'qwencode'
  | 'workbuddy'
  | 'workbuddy_ai'
  | 'codebuddy'
  | 'minimax'
  | 'qoder_ide'
  | 'qoder_ide_cn'
  | 'qodercli'
  | 'qodercli_cn'
  /** Built-in usage tool for `/plugin/*` and Magpie root `/v1/*` direct requests. */
  | 'plugin'
  /** Plugin CLI agents without a manifest `usageGroup` (`app_type = agent:<id>`). */
  | 'agent';

/**
 * A CLI filter value: a built-in usage tool or the exact plugin key
 * `agent:<id>`. Plugin keys are free-form here because the backend accepts any
 * key the usage store recorded, not just the ones currently installed.
 */
export type GatewayUsageToolFilter = GatewayUsageTool | `agent:${string}`;

/** One plugin CLI the usage store knows about, installed or not. */
export interface GatewayDynamicUsageTool {
  key: string;
  agent_id: string;
  name: string;
  zh_name?: string | null;
  en_name?: string | null;
  installed: boolean;
  has_usage: boolean;
}

export const GATEWAY_USAGE_TOOLS: readonly GatewayUsageTool[] = [
  'claude', 'claude_desktop', 'codex', 'grok', 'kimi', 'gemini', 'antigravity', 'opencode',
  'pi', 'oh_my_pi', 'omo_native', 'dsh', 'hermes', 'openclaw', 'kimi_cli', 'zcode',
  'mimocode', 'prime_agent', 'devin', 'musecode', 'cmdcode', 'qwencode',
  'workbuddy', 'workbuddy_ai', 'codebuddy', 'minimax',
  'qoder_ide', 'qoder_ide_cn', 'qodercli', 'qodercli_cn', 'plugin', 'agent',
];

export interface SessionUsageMetadata {
  granularity: 'request' | 'turn' | 'session';
  native_provider?: string | null;
  call_count?: number | null;
  reported_total_tokens?: number | null;
  incomplete: boolean;
  cost_source?: string | null;
  window_start?: number | null;
  window_end?: number | null;
}
