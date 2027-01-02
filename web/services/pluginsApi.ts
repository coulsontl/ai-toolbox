/**
 * Plugin API Service
 *
 * Typed wrappers around the Rust plugin commands. Records cross the Tauri
 * boundary as camelCase JSON, so the interfaces below mirror the Rust DTOs
 * field for field; the provider/host payloads mirror the Bun host protocol.
 */

import { invoke } from '@tauri-apps/api/core';
import type { ProxySelection } from './proxyPoolApi';

/** The virtual plugin provider the model router is registered under. */
export const MODEL_ROUTER_PROVIDER_ID = 'model-router';

/** The built-in plugin spec backing the model router channel. */
export const MODEL_ROUTER_PLUGIN_SPEC = 'builtin:model-router';

/** The virtual plugin spec backing user-defined channels. */
export const CUSTOM_CHANNEL_PLUGIN_SPEC = 'builtin:custom-channel';

/** Custom channel ids always start with this prefix. */
export const CUSTOM_CHANNEL_ID_PREFIX = 'custom-';

export type PluginKind =
  | 'provider'
  | 'middleware'
  | 'both'
  | 'page'
  | 'agent'
  /** Host extension: custom top-bar tabs, readers and the file/net/webview bridge. */
  | 'extension'
  | 'unknown';

/** One custom page a plugin's package declares. */
export interface PluginPageManifest {
  id: string;
  title: string;
  titles: Record<string, string>;
  entryFile: string;
  iconFile?: string | null;
  keepAlive: boolean;
  servicePort?: number | null;
  serviceOption?: string | null;
}

/** One header-menu action a plugin package declares. */
export interface PluginActionManifest {
  id: string;
  /** Host surface the action attaches to; `provider` is the stable menu. */
  menu: string;
  title: string;
  titles?: Record<string, string>;
}

/** One inline panel a plugin package declares. */
export interface PluginPanelManifest {
  id: string;
  /** Host slot the panel mounts into; `provider` and `settings` are stable. */
  slot: string;
  title: string;
  titles?: Record<string, string>;
  entryFile: string;
}

/** One gateway dashboard widget a plugin package declares. */
export interface PluginGatewayWidgetManifest {
  id: string;
  title: string;
  titles: Record<string, string>;
  entryFile: string;
  /** Built-in dashboard slots this widget may replace. */
  replaces: string[];
  /** `full` or `half`. */
  defaultSpan: string;
  defaultHeight: number;
}

/** External-resource allowlist a plugin declares for its pages. */
export interface PluginPageCspDeclaration {
  scriptSrc: string[];
  connectSrc: string[];
  imgSrc: string[];
  frameSrc: string[];
}

/** User-controlled page sandbox and external-resource switches. */
export interface PluginPagePolicy {
  allowExternalCsp: boolean;
  allowSameOrigin: boolean;
}

/** Partial update payload for one plugin's page policy. */
export interface PluginPagePolicyPatch {
  allowExternalCsp?: boolean;
  allowSameOrigin?: boolean;
}

/** Resolved page policy and isolation state returned by the backend. */
export interface PluginPagePolicyView {
  pluginId: string;
  pageCsp: PluginPageCspDeclaration;
  hasDeclaredPageCsp: boolean;
  allowExternalCsp: boolean;
  allowSameOrigin: boolean;
  effectiveAllowSameOrigin: boolean;
  isolatedOrigin: boolean;
  isolatedOriginReason?: string | null;
}

/** Delivery outcome of one `extension.notify.send` bridge request. */
export interface PluginNotifySendResult {
  sent: boolean;
  channels: string[];
  errors: string[];
  reason?: string | null;
}

/**
 * What a plugin package declares beyond its provider entry. The host resolves
 * these from the package manifest; `unsupportedFeatures` lists declarations
 * this build does not consume yet, so the UI can say so instead of silently
 * pretending the whole package works.
 */
export interface PluginContributions {
  hasHooks?: boolean;
  hooksEntry?: string;
  hasPanels?: boolean;
  hasActions?: boolean;
  hasReplaces?: boolean;
  hasAgent?: boolean;
  hasPrivacyModels?: boolean;
  /** Whether the package declared a valid `magpie.privacyRules` rule pack. */
  hasPrivacyRules?: boolean;
  /** Whether the package declared at least one valid source reader. */
  hasReaders?: boolean;
  /** Whether the package declared at least one valid custom top-bar tab. */
  hasTabs?: boolean;
  /** Whether the package declared a system-tray shortcut menu. */
  hasTray?: boolean;
  unsupportedFeatures?: string[];
}

/** A localized text map, or a single English string on older records. */
export type PluginLocalizedText = Record<string, string> | string;

/** One category switch a package's `magpie.privacyRules` rule pack declares. */
export interface PluginPrivacyRuleCategory {
  id: string;
  name?: PluginLocalizedText;
  summary?: PluginLocalizedText;
  label: string;
  on?: boolean;
}

/** The validated `magpie.privacyRules` declaration stored on a plugin record. */
export interface PluginPrivacyRulesManifest {
  command: string;
  args?: string[];
  name?: PluginLocalizedText;
  summary?: PluginLocalizedText;
  categories?: PluginPrivacyRuleCategory[];
}

/** One `(sourceKind, tools)` pair a reader supports. */
export interface PluginReaderSupport {
  sourceKind: string;
  tools?: string[];
}

/** One read-only source reader a package declares under `aiToolbox.readers`. */
export interface PluginReaderManifest {
  id: string;
  protocolVersion: number;
  /** `node` | `bun` | `binary`. */
  runtime: string;
  /** Package-relative entry with forward slashes. */
  entry: string;
  capabilities: string[];
  supports: PluginReaderSupport[];
}

/** One custom top-bar tab a package declares under `aiToolbox.tabs`. */
export interface PluginTabManifest {
  /** Lower-case letters, digits and dashes. */
  id: string;
  title: string;
  titles: Record<string, string>;
  /** Package-relative HTML entry with forward slashes. */
  entryFile: string;
  iconFile?: string | null;
  keepAlive: boolean;
}

/**
 * One entry of a package's system-tray shortcut menu (`aiToolbox.tray.items[]`).
 * The static manifest and the runtime `setItems` form share this shape.
 */
export interface PluginTrayMenuItem {
  /** `item` | `check` | `separator` | `submenu`. */
  kind: string;
  id: string;
  title: string;
  titles: Record<string, string>;
  enabled: boolean;
  checked: boolean;
  /** `openTab` | `openWindow` | `event`. */
  action: string;
  tabId: string | null;
  openTab: boolean;
  url: string | null;
  profile: string | null;
  width: number | null;
  height: number | null;
  /** Nested items of a `submenu`; at most one level below the top level. */
  children: PluginTrayMenuItem[];
}

/** A package's system-tray shortcut menu (`aiToolbox.tray`). */
export interface PluginTrayManifest {
  title: string;
  titles: Record<string, string>;
  items: PluginTrayMenuItem[];
}

/**
 * The tray menu an extension plugin currently shows: a runtime `setItems`
 * override when one exists, otherwise its static manifest.
 */
export interface ExtensionTrayItemsSnapshot {
  /** `dynamic` | `manifest` | `none`. */
  source: string;
  title: string;
  titles: Record<string, string>;
  items: PluginTrayMenuItem[];
}

/**
 * One directory/file a package asks the user to approve
 * (`aiToolbox.fsRoots[]`). `path` is shown expanded by the backend.
 */
export interface PluginDeclaredFsRoot {
  id: string;
  path: string;
  /** `dir` | `file`. */
  kind: string;
  /** `read` | `readwrite`. */
  mode: string;
  label: string;
  labels?: Record<string, string>;
  reason: string;
}

/** One enabled plugin tab, ready for the host's top bar. */
export interface RegisteredPluginTab {
  pluginId: string;
  pluginName: string;
  packageName: string;
  pluginVersion: string;
  pluginIcon: string;
  tabId: string;
  title: string;
  titles: Record<string, string>;
  iconDataUrl?: string | null;
  keepAlive: boolean;
  permissions: string[];
  fsRoots: PluginDeclaredFsRoot[];
  netAllowHosts: string[];
}

/** One approved directory/file grant. */
export interface ExtensionFsGrant {
  id: string;
  pluginId: string;
  /** `declared` | `picked`. */
  source: string;
  declaredId?: string | null;
  /** `dir` | `file`. */
  kind: string;
  /** `read` | `readwrite`. */
  mode: string;
  /** Canonical absolute path at approval time. */
  path: string;
  label: string;
  grantedAt: string;
}

/** One declared root plus its live existence/approval state. */
export interface DeclaredFsRootStatus {
  id: string;
  /** Expanded absolute path, or the raw declaration when expansion fails. */
  path: string;
  /** `dir` | `file`. */
  kind: string;
  /** `read` | `readwrite`. */
  mode: string;
  label: string;
  labels?: Record<string, string>;
  reason: string;
  exists: boolean;
  approved: boolean;
  grantId?: string | null;
}

/** One `extension.fs.op` request; unused fields depend on `op`. */
export interface ExtensionFsRequest {
  op:
    | 'list'
    | 'stat'
    | 'readText'
    | 'readBytes'
    | 'writeText'
    | 'writeBytes'
    | 'mkdir'
    | 'rename'
    | 'remove';
  grantId: string;
  relPath: string;
  recursive?: boolean;
  limit?: number;
  cursor?: number;
  offset?: number;
  maxBytes?: number;
  content?: string;
  base64?: string;
  from?: string;
  to?: string;
}

/** One `extension.sqlite.op` request (read-only inside an approved grant). */
export interface ExtensionSqliteRequest {
  op: 'tables' | 'schema' | 'query';
  grantId: string;
  relPath: string;
  table?: string;
  sql?: string;
  params?: unknown[];
  limit?: number;
  timeoutMs?: number;
}

/** One `extension.net.fetch` request, restricted to `netAllowHosts`. */
export interface ExtensionNetRequest {
  url: string;
  method?: string;
  headers?: Record<string, string>;
  bodyText?: string;
  bodyBase64?: string;
  timeoutMs?: number;
  /** `text` | `base64`; when absent the content type decides. */
  responseType?: string;
}

/** One remembered `process:spawn` approval (same executable and args). */
export interface ExtensionProcessGrant {
  id: string;
  pluginId: string;
  executablePath: string;
  args: string[];
  cwd?: string | null;
  label: string;
  grantedAt: string;
}

/** One `extension.process.launch` / `extension.process.exec` prepare request. */
export interface ExtensionProcessPrepareInput {
  path?: string;
  grantId?: string;
  relPath?: string;
  args?: string[];
  cwd?: string;
  cwdGrantId?: string;
  cwdRelPath?: string;
  mode?: 'launch' | 'exec';
  timeoutMs?: number;
  reason?: string;
}

/** A prepared process launch awaiting the user's decision. */
export interface PreparedProcessRequest {
  approvalToken: string;
  executablePath: string;
  args: string[];
  cwd: string;
  mode: string;
  reason: string;
  alreadyApproved: boolean;
}

/** What a confirmed process request returns: launch pid or exec output. */
export interface ExtensionProcessRunResult {
  launched?: boolean;
  pid?: number | null;
  elevated?: boolean;
  exitCode?: number | null;
  stdout?: string;
  stderr?: string;
  timedOut?: boolean;
}

/** Native child-webview rectangle in physical pixels. */
export interface ExtensionWebviewBounds {
  x: number;
  y: number;
  width: number;
  height: number;
}

export interface MountPluginExtensionWebviewInput {
  pluginId: string;
  slotId: string;
  url: string;
  profile?: string | null;
  bounds: ExtensionWebviewBounds;
  visible?: boolean;
}

export interface PluginExtensionWebviewBoundsInput {
  pluginId: string;
  slotId: string;
  bounds: ExtensionWebviewBounds;
}

export interface PluginExtensionWebviewVisibleInput {
  pluginId: string;
  slotId: string;
  visible: boolean;
}

export interface PluginExtensionWebviewNavigateInput {
  pluginId: string;
  slotId: string;
  url: string;
}

export interface PluginExtensionWebviewOpenWindowInput {
  pluginId: string;
  slotId: string;
  url: string;
  title?: string | null;
  profile?: string | null;
  width?: number | null;
  height?: number | null;
}

/**
 * One scheduled task a plugin package declares (`aiToolbox.tasks[]`).
 *
 * The installer materializes one task instance per declaration; the task page
 * resolves its declarative form from this shape.
 */
export interface PluginTaskManifest {
  id: string;
  title: string;
  titles: Record<string, string>;
  description: string;
  runner: PluginTaskRunner;
  entry: string;
  tabId?: string | null;
  defaultSchedule: PluginTaskSchedule;
  defaultEnabled: boolean;
  timeoutSecs: number;
  /**
   * Task-level network allowlist; supports exact hosts, `*.domain` and `*`.
   * Falls back to the plugin's `aiToolbox.net.allowHosts` when omitted.
   */
  domains?: string[];
  fields: PluginTaskFieldDef[];
  actions: PluginTaskActionDef[];
  statusFields: PluginTaskStatusFieldDef[];
  browserCapture?: PluginTaskBrowserCaptureConfig | null;
}

export interface InstalledPluginRecord {
  id: string;
  spec: string;
  packageName: string;
  displayName: string;
  version: string;
  kind: PluginKind;
  enabled: boolean;
  /** `npm` | `github` | `local`. */
  sourceType: string;
  marketId?: string | null;
  localPath: string;
  middlewareEntry: string;
  hasProviderEntry: boolean;
  providers: string[];
  options: unknown;
  summary: Record<string, string>;
  icon: string;
  installedAt: string;
  updatedAt: string;
  lastError?: string | null;
  /** Pages the plugin's package declares; absent for older records. */
  pages?: PluginPageManifest[];
  /** Header actions the plugin's package declares; absent for older records. */
  actions?: PluginActionManifest[];
  /** Inline panels the plugin's package declares; absent for older records. */
  panels?: PluginPanelManifest[];
  /** Reads the plugin package asked for; absent for older records. */
  permissions?: string[];
  /** Declared capabilities and their support state; absent for older records. */
  contributions?: PluginContributions;
  /** Validated `magpie.privacyRules` rule pack; absent for older records. */
  privacyRules?: PluginPrivacyRulesManifest | null;
  /** Read-only source readers the package declares; absent for older records. */
  readers?: PluginReaderManifest[];
  /** Custom top-bar tabs the package declares; absent for older records. */
  tabs?: PluginTabManifest[];
  /** Gateway dashboard widgets the package declares; absent for older records. */
  gatewayWidgets?: PluginGatewayWidgetManifest[];
  /** External-resource allowlist declared for plugin pages; absent when undeclared. */
  pageCsp?: PluginPageCspDeclaration;
  /** Persisted page sandbox / external-resource switches; absent for older records. */
  pagePolicy?: PluginPagePolicy;
  /** System-tray shortcut menu the package declares; absent for older records. */
  tray?: PluginTrayManifest | null;
  /** Scheduled tasks the package declares (`aiToolbox.tasks`); absent for older records. */
  tasks?: PluginTaskManifest[];
  /** Directories/files the package asks the user to approve. */
  fsRoots?: PluginDeclaredFsRoot[];
  /** Hosts the package may reach through the host's network proxy. */
  netAllowHosts?: string[];
  /** Position in the host-wide plugin order; `null`/absent means unordered. */
  sortOrder?: number | null;
}

export interface MarketSourceRecord {
  id: string;
  name: string;
  url: string;
  enabled: boolean;
  /** The built-in Magpie Community source; it can be disabled, never deleted. */
  builtin: boolean;
  pluginCount: number;
  lastSyncedAt?: string | null;
  lastError?: string | null;
}

export interface MarketPluginListing {
  package: string;
  /** Install spec passed to `installPlugin`; e.g. `github:owner/repo`. Falls back to `package`. */
  installSpec?: string | null;
  name: string;
  icon: string;
  providers: string[];
  community: boolean;
  replaces?: string | null;
  kind: string;
  summary: Record<string, string>;
  marketIds: string[];
  installed: boolean;
  installedVersion?: string | null;
  latestVersion?: string | null;
  weeklyDownloads?: number | null;
  /** GitHub stars for community-discovered repositories. */
  stars?: number | null;
  /** ISO timestamp of the repository's most recent push. */
  pushedAt?: string | null;
  /** Repository owner login for community-discovered listings. */
  owner?: string | null;
  /** True when the listing was auto-discovered from GitHub and not reviewed. */
  unverified?: boolean;
  description: string;
  repository?: string | null;
  homepage?: string | null;
  license?: string | null;
  /** `false` only when npm explicitly answered 404; `null` means unknown. */
  npmPublished?: boolean | null;
  /** True when the official community dist branch provides a build npm lacks. */
  distPublished?: boolean | null;
  /** Set for host built-in agents; install them through the agent commands. */
  builtinAgentId?: string | null;
}

/** How the accounts channel table or the sidebar plugin-page list is ordered. */
export type PluginListSortMode = 'default' | 'custom' | 'name_asc' | 'name_desc';

/** Sort state returned by the dedicated channel / page sort commands. */
export interface PluginListSortState {
  sortMode: PluginListSortMode;
  order: string[];
}

export interface PluginSettings {
  /** Explicit Bun executable; empty means “find `bun` on PATH”. */
  bunManualPath: string;
  /** Automatically stop the Bun plugin host after continuous inactivity; defaults to false. */
  hostIdleSleepEnabled?: boolean;
  /** Idle duration in minutes before stopping the Bun host (1..=1440, default 10). */
  hostIdleSleepMinutes?: number;
  /** Manual reader runtime overrides keyed by runtime (`node`, `bun`, `binary`). */
  readerRuntimes?: Record<string, string>;
  /** Largest file a reader may read, in MiB. `0` means unlimited. */
  readerMaxFileSizeMb?: number;
  /** Total budget for one reader job, in seconds. `0` means unlimited. */
  readerJobTimeoutSecs?: number;
  /** Reader inter-frame silence timeout in seconds; never zero. */
  readerIdleTimeoutSecs?: number;
  npmRegistry: string;
  followAppProxy: boolean;
  /** Explicit per-channel auto check-in switches keyed by provider id. */
  providerAutoCheckin?: Record<string, boolean>;
  /** Explicit per-channel tags keyed by provider id; backend-owned snapshot. */
  readonly providerTags?: Record<string, string[]>;
  /** Explicit per-channel proxy selections keyed by provider id; backend-owned snapshot. */
  readonly providerProxies?: Record<string, ProxySelection>;
  /** Explicit per-channel rate limit configurations keyed by provider id; backend-owned snapshot. */
  readonly providerRateLimits?: Record<string, ChannelRateLimitConfig>;
  /** Background auto-update; defaults to true. */
  autoUpdateEnabled?: boolean;
  /** Hours between automatic checks; the backend clamps to 1..=720. */
  autoUpdateIntervalHours?: number;
  /** Channel table sort mode; defaults to `'default'`. */
  channelSortMode?: PluginListSortMode;
  /** Persisted custom channel order (channel ids). */
  channelOrder?: string[];
  /** Sidebar plugin-page sort mode; defaults to `'default'`. */
  pageSortMode?: PluginListSortMode;
  /** Persisted custom plugin-page order (`pluginId:pageId` keys). */
  pageOrder?: string[];
  /** Scheduled-task instance list sort mode; defaults to `'default'`. */
  taskSortMode?: PluginListSortMode;
  /** Persisted custom task instance order (task ids). */
  taskOrder?: string[];
  /** Task template & script list sort mode; defaults to `'default'`. */
  taskTemplateSortMode?: PluginListSortMode;
  /** Persisted custom template/script order (`manifest:<pluginId>:<taskId>` / `script:<scriptId>` keys). */
  taskTemplateOrder?: string[];
  /**
   * When the last full update check ran. Backend-owned: never send a value,
   * `savePluginSettings` clears it before invoking the command.
   */
  lastAutoUpdateCheckAt?: string | null;
}

/** One plugin's outcome from an update check or apply pass. */
export interface PluginUpdateItem {
  pluginId: string;
  packageName: string;
  displayName: string;
  currentVersion: string;
  latestVersion: string;
  /** `up_to_date` | `available` | `updated` | `skipped` | `failed`. */
  status: string;
  /** Skip reason, error text, or a short success note. */
  message: string;
}

export interface PluginUpdateSummary {
  checkedAt: string;
  updatedCount: number;
  availableCount: number;
  failedCount: number;
  items: PluginUpdateItem[];
}

export interface BunRuntimeStatus {
  available: boolean;
  path?: string | null;
  version?: string | null;
  /** `manual` | `managed` | `system`. */
  source?: string | null;
  expectedVersion: string;
  asset: string;
  managedPath: string;
  downloading: boolean;
  lastError?: string | null;
}

export interface BunPathProbe {
  ok: boolean;
  version?: string | null;
  error?: string | null;
}

/** Result of probing one reader runtime executable with `--version`. */
export interface ReaderRuntimePathProbe {
  ok: boolean;
  version?: string | null;
  resolvedPath?: string | null;
  /** `manual` | `system` | `managed` (when resolved). */
  source?: string | null;
  error?: string | null;
}

export interface BunHostStatus {
  running: boolean;
  pid?: number | null;
  pendingRequests: number;
  crashes: number;
  circuitOpen: boolean;
  retryInMillis: number;
  lastError?: string | null;
  startedAt?: string | null;
  logEntries: number;
}

export interface PluginRuntimeLogEntry {
  seq: number;
  at: string;
  source: string;
  level: string;
  message: string;
}

export interface MiddlewareStateView {
  pluginId: string;
  spec: string;
  name: string;
  path: string;
  hooks: string[];
  /** `null` means every event; an empty list means no event is wanted. */
  events?: string[] | null;
  calls: number;
  failures: number;
  avgMicros: number;
  lastError?: string | null;
  loadError?: string | null;
  usageRows: number;
  usageDropped: number;
}

/** One exact declared reader target and its current routing state. */
export interface ReaderTargetStatus {
  toolKey: string;
  sourceKind: string;
  /** `active` | `disabled` | `shadowed` | `unsupported`. */
  status: 'active' | 'disabled' | 'shadowed' | 'unsupported';
  /** The plugin currently owning this target when `status` is `shadowed`. */
  shadowedByPluginId?: string | null;
}

/** One reader contributed by an installed plugin, with runtime readiness. */
export interface RegisteredPluginReader {
  pluginId: string;
  pluginName: string;
  packageName: string;
  pluginVersion: string;
  pluginEnabled: boolean;
  readerId: string;
  protocolVersion: number;
  /** `node` | `bun` | `binary`. */
  runtime: string;
  entry: string;
  capabilities: string[];
  supports: PluginReaderSupport[];
  runtimeAvailable: boolean;
  runtimePath?: string | null;
  /** `manual` | `managed` | `system` | `package`. */
  runtimeSource?: string | null;
  /** Exact declared targets with their current routing state. */
  activeTargets: ReaderTargetStatus[];
}

export interface ReaderProbeInput {
  pluginId: string;
  readerId: string;
  toolKey?: string | null;
  sourceKind?: string | null;
  limit?: number | null;
}

/** One discovered file shown by a probe. */
export interface ReaderProbeEntry {
  rootId: string;
  relPath: string;
  size: number;
  modifiedNanos: number;
}

/**
 * Explicit read-only probe result. Operational failures arrive as `ok: false`
 * instead of a command rejection so the UI can show the failing stage.
 */
export interface ReaderProbeResult {
  ok: boolean;
  stage: string;
  errorCode?: string | null;
  errorMessage?: string | null;
  durationMs: number;
  protocolVersion?: number | null;
  capabilities: string[];
  runtimePath?: string | null;
  rootPaths: string[];
  discoveredCount: number;
  sampleEntries: ReaderProbeEntry[];
}

/** Credential/account scheduling strategy shared by custom channels and plugin providers. */
export type ChannelScheduleStrategy =
  | 'sticky'
  | 'random'
  | 'round_robin'
  | 'round_robin_on_success'
  | 'priority'
  | 'fixed';

export interface PluginAccountSummary {
  /** Storage key: the provider id, or `id#<slot>`. */
  account: string;
  provider: string;
  /** `oauth` or `api`. */
  authType: string;
  hasAccess: boolean;
  hasRefresh: boolean;
  hasKey: boolean;
  /** Unix milliseconds from the auth file, when it records an expiry. */
  expiresAt?: number | null;
  displayName: string;
  enabled: boolean;
  sortIndex: number;
  /** Whether the host checks this account in once each local day. */
  autoCheckin?: boolean;
  /** Local day (`YYYY-MM-DD`) of the last scheduled check-in. */
  lastCheckinDay?: string | null;
  /** Outcome reported by the last scheduled check-in, when one ran. */
  lastCheckinOutcome?: string | null;
  /** When the last scheduled check-in ran. */
  lastCheckinAt?: string | null;
  /** Short message the host attached to the last scheduled check-in. */
  lastCheckinMessage?: string | null;
  /** Last persisted quota/usage snapshot for instant rendering before live refresh. */
  quota?: PluginUsage | null;
  /** Timestamp when `quota` was last persisted. */
  quotaUpdatedAt?: string | null;
  /** Per-account proxy override; missing/inherit falls back to the provider/global proxy. */
  proxy?: ProxySelection | null;
}

export interface PluginAccountMetaRecord {
  id: string;
  pluginId: string;
  providerId: string;
  displayName: string;
  enabled: boolean;
  sortIndex: number;
  quota: unknown;
  checkin: unknown;
  updatedAt: string;
}

export interface PluginProviderOptionValue {
  providerId: string;
  options: unknown;
  updatedAt: string;
}

/** One sign-in method the plugin's `auth` hook declares. */
export interface PluginProviderMethod {
  type: string;
  label?: string;
  labels?: Record<string, string>;
  keyless?: boolean;
  keyAsked?: boolean;
  placeholder?: string;
}

/** One switch the plugin declares under `auth.options`. */
export interface PluginProviderOptionDeclaration {
  key: string;
  label: string;
  description: string;
  default: boolean;
  confirm: string;
  labels?: Record<string, string>;
  descriptions?: Record<string, string>;
  confirms?: Record<string, string>;
  filtersModels: boolean;
  placement?: string | null;
}

/** One card action a usage reading declared (`auth.action`). */
export interface PluginCardAction {
  /** Lower-case letters, digits, dashes and underscores, at most 40. */
  id: string;
  label: string;
  /** Asked before the action runs; empty when no confirmation is needed. */
  confirm: string;
  /** Localized labels keyed by language code. */
  labels?: Record<string, string>;
  /** Localized confirmations keyed by language code. */
  confirms?: Record<string, string>;
}

/** What running one card action came back with. */
export interface PluginActionRunResult {
  message: string;
  messages?: Record<string, string>;
  /** An https URL to open after the click; empty when none. */
  url?: string;
}

export interface PluginProviderModel {
  id: string;
  name: string;
  npm: string;
  url: string;
  apiId: string;
  context: number;
  input: number;
  output: number;
  /** Declared context window in tokens, when the plugin says it. */
  maxContext?: number;
  /** Older model ids this id replaced. */
  former?: string[];
  /**
   * Non-chat API the model serves instead of a conversation (`embedding` or
   * `rerank`), for models whose id does not reveal it; empty when none.
   */
  serves?: 'embedding' | 'rerank' | '';
  /** Whether the model has a search tool. */
  searchTool?: boolean;
  /** The tag the listing or `magpie.tag` gives the model; empty for none. */
  tag?: string;
  reasoning: boolean;
  image: boolean;
  imageSaid: boolean;
  inputs: string[];
  inputsSaid: boolean;
  outputs: string[];
  outputsSaid: boolean;
  temperature?: boolean;
  released: string;
  cost?: unknown;
  variants: string[];
  free: boolean;
  rate: number;
  rateWas: number;
  fast: boolean;
  serviceTiers: string[];
  decides: boolean;
  searches: boolean;
  also: string[];
}

export interface PluginProviderAccount {
  key: string;
  type: string;
  accountId: string;
  hint: string;
  models?: string[];
  /** Plan label the listing declared for this account. */
  plan?: string;
  fellBack: boolean;
  listError: string;
}

/** Which traffic bucket a channel rate limit applies to. */
export type RateLimitScope = 'channel' | 'per_credential';

/** How long-window (`rph` / `rpd`) rate limit counters reset. */
export type RateLimitWindowMode = 'fixed' | 'sliding';

/** Per-model rate limit rule layered on top of the channel default (both apply when set). */
export interface ChannelModelRateLimitRule {
  /** Models sharing this rule's limits; each model counts independently at runtime. */
  modelIds: string[];
  scope: RateLimitScope;
  windowMode: RateLimitWindowMode;
  rpm?: number | null;
  rph?: number | null;
  rpd?: number | null;
  tpm?: number | null;
  maxConcurrent?: number | null;
  queueSize?: number | null;
  queueTimeoutMs?: number | null;
}

/** Persisted rate limit configuration of one channel (plugin provider or custom channel). */
export interface ChannelRateLimitConfig {
  scope: RateLimitScope;
  windowMode: RateLimitWindowMode;
  rpm?: number | null;
  rph?: number | null;
  rpd?: number | null;
  tpm?: number | null;
  maxConcurrent?: number | null;
  queueSize?: number | null;
  queueTimeoutMs?: number | null;
  /** Optional per-model rules layered on top of the channel default (both apply when set). */
  modelRules?: ChannelModelRateLimitRule[];
}

/** Live usage of one configured rate dimension. */
export interface ChannelRateLimitDimensionStatus {
  current: number;
  limit: number;
  remaining: number;
  resetInSecs?: number | null;
  exhausted: boolean;
}

/** Live usage of one subject's concurrency limiter. */
export interface ChannelConcurrencyStatus {
  inFlight: number;
  waiting: number;
  maxConcurrent: number;
  queueSize?: number | null;
  queueTimeoutMs?: number | null;
  exhausted: boolean;
}

/** Live status of one subject (the whole channel or one account / API key). */
export interface SubjectRateLimitStatus {
  subjectKey: string;
  label?: string | null;
  exhausted: boolean;
  rpm?: ChannelRateLimitDimensionStatus | null;
  rph?: ChannelRateLimitDimensionStatus | null;
  rpd?: ChannelRateLimitDimensionStatus | null;
  tpm?: ChannelRateLimitDimensionStatus | null;
  concurrency?: ChannelConcurrencyStatus | null;
}

/** Live rate limit status of one per-model rule of a channel. */
export interface ModelRateLimitStatus {
  modelId: string;
  scope: RateLimitScope;
  windowMode: RateLimitWindowMode;
  exhausted: boolean;
  overall?: SubjectRateLimitStatus | null;
  subjects: SubjectRateLimitStatus[];
}

/** Live rate limit status of one channel. */
export interface ChannelRateLimitStatus {
  channelId: string;
  config?: ChannelRateLimitConfig | null;
  exhausted: boolean;
  overall?: SubjectRateLimitStatus | null;
  subjects: SubjectRateLimitStatus[];
  /** Per-model live statuses for configured model rules. */
  models?: ModelRateLimitStatus[];
}

/** One provider row returned by the plugin host's `providers` method. */
export interface PluginProviderRow {
  id: string;
  spec: string;
  /** Where the row came from; custom channels are projected locally. */
  kind?: 'plugin' | 'custom';
  name: string;
  /** Free-form channel tags used for filtering and downstream search. */
  tags?: string[];
  npm: string;
  api: string;
  /** Vendor homepage the plugin declared; empty when none. */
  website?: string;
  /** Page where the plugin says the vendor's API keys are made; empty when none. */
  keysUrl?: string;
  /** Whether the vendor may suspend or ban accounts used through the tool. */
  risk?: boolean;
  /** Plugin author's own risk note, cleaned and capped by the host. */
  riskNote?: string | null;
  /** Whether the vendor's tool runs only in a folder on this computer. */
  localFolder?: boolean;
  methods: PluginProviderMethod[];
  single: boolean;
  importable?: boolean;
  importFrom?: string;
  importFroms?: Record<string, string>;
  cli?: { name: string; manual?: string };
  icon: string;
  usage: boolean;
  checkin: boolean;
  calls: boolean;
  renews: boolean;
  renewLead: number;
  rotating: boolean;
  /** The plugin declared deferred tools. */
  deferredTools?: boolean;
  /** The plugin asks for passthrough handling. */
  passthrough?: boolean;
  /** Usage only reads through the provider's usage command. */
  usageCmdOnly?: boolean;
  /** Whether the provider declares card actions (`auth.action`). */
  actions?: boolean;
  options: PluginProviderOptionDeclaration[];
  /** Persisted per-provider option switches; missing entries fall back to `options[].default`. */
  optionValues?: Record<string, boolean>;
  /** Channel-level daily auto check-in switch resolved from the backend. */
  autoCheckin?: boolean;
  /** How the gateway chooses among this provider's accounts. */
  accountStrategy?: ChannelScheduleStrategy;
  /** Channel-level proxy override; missing/inherit falls back to the global proxy. */
  proxy?: ProxySelection | null;
  /** Channel-level rate limit configuration; missing/null disables limiting. */
  rateLimit?: ChannelRateLimitConfig | null;
  /** Channel-level request header override rules applied before requests enter the plugin. */
  headerOverrides?: CustomHeaderOverride[];
  /** Channel-level request body override rules applied before requests enter the plugin. */
  bodyOverrides?: CustomBodyOverride[];
  /** Channel-level request transform options applied before requests enter the plugin. */
  transformOptions?: CustomChannelTransformOptions;
  signedIn: boolean;
  authType: string;
  accountId: string;
  fellBack: boolean;
  listError: string;
  accounts: PluginProviderAccount[];
  models: PluginProviderModel[];
}

/** Saved request header/body overrides returned by `plugins_set_provider_overrides`. */
export interface PluginProviderOverridesPayload {
  headerOverrides: CustomHeaderOverride[];
  bodyOverrides: CustomBodyOverride[];
}

/** One CLI tab a plugin provider can be added to. */
export interface PluginCliTarget {
  cliKey: string;
  label: string;
  mode: 'gateway_takeover' | 'direct_plugin_route' | 'agent_cli';
  supported: boolean;
  reason?: string | null;
  /** Brand key the agent manifest declares; absent for built-in CLI tabs. */
  icon?: string | null;
}

export interface AddPluginProviderToCliInput {
  cliKey: string;
  /** The provider row's own plugin spec; npm packages are not a substitute. */
  pluginSpec?: string;
  providerId: string;
  displayName?: string;
  accountStrategy?: 'auto_rotate' | 'single';
  accountKey?: string | null;
  modelIds?: string[];
  /** Generated plugin API key to write into direct-route CLI configs. */
  apiKeyId?: string | null;
}

export interface AddPluginProviderToCliResult {
  cliKey: string;
  providerId: string;
  providerName: string;
  mode: 'gateway_takeover' | 'direct_plugin_route' | 'agent_cli';
  endpointUrl: string;
  modelCount: number;
  gatewayRunning: boolean;
}

export interface SyncPluginModelsResult {
  cliKey: string;
  cliProviderId: string;
  modelCount: number;
  added: number;
  updated: number;
}

export interface PluginLoginPromptOption {
  label: string;
  value: string;
  hint: string;
  labels?: Record<string, string>;
  hints?: Record<string, string>;
}

export interface PluginLoginPrompt {
  type: string;
  key: string;
  message: string;
  messages?: Record<string, string>;
  placeholder: string;
  options?: PluginLoginPromptOption[];
}

export interface PluginLoginPromptResponse {
  prompt: PluginLoginPrompt | null;
}

export interface PluginLoginValidateResponse {
  error: string | null;
}

export interface PluginLoginAuthorizeResult {
  ok: boolean;
  error?: string;
  session?: string;
  url?: string;
  instructions?: string;
  method?: string;
  opened?: boolean;
}

export interface PluginLoginCompletion {
  ok: boolean;
  error?: string;
  provider?: string;
  account?: string;
}

export interface PluginImportResult {
  status: string;
  user: string;
  error?: string;
  provider?: string;
  account?: string;
}

export interface PluginImportFilesResponse {
  results: PluginImportResult[];
}

export interface PluginUsageWindow {
  name: string;
  /** Percent used (0–100), `null` when the plugin did not say. */
  used: number | null;
  resetsAt: string;
  /** Start of the current window, ISO timestamp or empty when unknown. */
  startsAt?: string;
  resetSecs: number;
  display: string;
  amount: number;
  limit: number;
  unit: string;
  span: number;
  model: string;
  models: string[];
  notModels: string[];
  family: string;
  pool: string;
  aside: boolean;
  runsOutAt: string;
  runsOut: number;
  outlasts?: number;
  credits: boolean;
  free?: boolean;
  balance: number | null;
  /** The plugin's own balance text, when it gave one. */
  balanceText?: string;
  /** Marker position (0–100) a card may draw on the quota bar, or null. */
  marker?: number | null;
}

export interface PluginUsageResetList {
  count: number;
  until: string;
  byWindow: boolean;
  fiveHour: number;
  weekly: number;
  team: boolean;
  each: Array<{ id?: string; until: string; window: string }>;
}

export interface PluginUsage {
  /** The host could not read usage for this account (not an error). */
  notRead?: boolean;
  /** What the usage figures represent; missing when the plugin did not say. */
  kind?: 'subscription' | 'plan' | 'balance';
  plan: string;
  until: string;
  /** `auto` | `off` | empty. */
  renew: string;
  balance: string;
  error: string;
  user: string;
  /** `expired` | `kept` | `renewed` | empty. */
  signIn: string;
  resets: PluginUsageResetList | null;
  windows: PluginUsageWindow[];
  /** Card actions the provider's usage hook declared. */
  actions?: PluginCardAction[];
}

export interface PluginCheckinResult {
  /** `claimed` | `done` | `ineligible` | `inactive` | `captcha` | `action_required` | `failed`. */
  outcome: string;
  credit: number;
  streak: number;
  message: string;
  until: string;
}

export interface PluginAccountCheckResult {
  models: string[];
  usage: PluginUsage | null;
  refused: string;
}

// ---- check-in orchestration ------------------------------------------------

/** When a check-in channel sends result notifications. */
export type CheckinNotifyMode = 'off' | 'on_failure' | 'always';

/** One provider enrolled in a check-in plan, with an optional custom start. */
export interface CheckinPlanProvider {
  providerId: string;
  /** `HH:mm`; keeps the plan window duration and is clamped to 23:59. */
  customStartTime?: string | null;
  /** Notification trigger; missing falls back to `'off'`. */
  notifyMode?: CheckinNotifyMode;
  /**
   * Empty (or missing) notifies every enabled channel; non-empty sends only to
   * the listed channel ids (`'desktop'` targets desktop notifications). The
   * global notification settings' enabled state still applies.
   */
  notifyChannelIds?: string[];
}

/** One persisted daily check-in plan. */
export interface CheckinPlan {
  id: string;
  name: string;
  enabled: boolean;
  startTime: string;
  endTime: string;
  providers: CheckinPlanProvider[];
  lastRunAt?: string | null;
}

/** Upsert payload for one plan; missing `id` creates a plan. */
export interface CheckinPlanInput {
  id?: string | null;
  name: string;
  enabled?: boolean | null;
  startTime: string;
  endTime: string;
  providers: CheckinPlanProvider[];
}

/** Failure retry policy: delayed automatic retries and fixed daily slots. */
export interface CheckinRetryConfig {
  autoRetryEnabled: boolean;
  retryDelayMinutes: number;
  maxRetriesPerDay: number;
  fixedRetryEnabled: boolean;
  fixedRetryTimes: string[];
}

/** Singleton schedule configuration. */
export interface CheckinScheduleConfig {
  enabled: boolean;
  randomSeed: string;
  plans: CheckinPlan[];
  retry: CheckinRetryConfig;
  updatedAt: string;
}

export type CheckinSlotStatus = 'done' | 'settled' | 'failed' | 'waiting_until' | 'pending';

/** One account slot in today's schedule snapshot. */
export interface CheckinAccountSlotView {
  providerId: string;
  accountKey: string;
  displayName: string;
  planId: string;
  planName: string;
  windowStart: string;
  windowEnd: string;
  scheduledAt: string;
  scheduledTime: string;
  status: CheckinSlotStatus | string;
  lastCheckinOutcome?: string | null;
  lastCheckinAt?: string | null;
  lastCheckinMessage?: string | null;
  lastCheckinUntil?: string | null;
  retryCountToday: number;
  nextRetryAt?: string | null;
}

/** Accounts sharing one effective window inside a plan. */
export interface CheckinWindowGroupView {
  windowStart: string;
  windowEnd: string;
  providerIds: string[];
  totalAccounts: number;
  completedAccounts: number;
  failedAccounts: number;
}

/** Plan-level overview in the schedule snapshot. */
export interface CheckinPlanOverview {
  plan: CheckinPlan;
  totalAccounts: number;
  completedAccounts: number;
  failedAccounts: number;
  windows: CheckinWindowGroupView[];
  slots: CheckinAccountSlotView[];
}

/** Single source of truth for the check-in orchestration UI. */
export interface CheckinScheduleSnapshot {
  beijingDay: string;
  serverTime: string;
  config: CheckinScheduleConfig;
  nextRunAt?: string | null;
  todayTotalAccounts: number;
  todayCompletedAccounts: number;
  todayFailedAccounts: number;
  plans: CheckinPlanOverview[];
}

/** One persisted check-in run record. */
export interface CheckinRunRecord {
  id: string;
  timestamp: string;
  beijingDay: string;
  providerId: string;
  providerName: string;
  accountKey: string;
  accountDisplayName: string;
  /** `scheduled` | `retry` | `manual` | unknown future source. */
  source: 'scheduled' | 'retry' | 'manual' | string;
  planId: string;
  planName: string;
  windowLabel: string;
  outcome: string;
  credit?: number | null;
  streak?: number | null;
  message?: string | null;
}

/** Filter accepted by `plugins_checkin_list_runs`. */
export interface CheckinRunsQuery {
  range?: 'all' | 'today' | '7d' | '30d' | null;
  providerId?: string | null;
  source?: 'scheduled' | 'retry' | 'manual' | null;
  outcome?: string | null;
  search?: string | null;
  limit?: number | null;
}

/** Filtered run list; `total` counts every match before `limit`. */
export interface CheckinRunsResponse {
  items: CheckinRunRecord[];
  total: number;
}

/** Result of an immediate plan run. */
export interface RunCheckinPlanResult {
  planId: string;
  total: number;
  succeeded: number;
  failed: number;
  skipped: number;
  results: CheckinRunRecord[];
}

/** Payload emitted by the backend as `plugin-checkin-changed`. */
export interface CheckinChangedEventPayload {
  change?: 'schedule' | 'plan' | 'retry' | 'plan-run' | 'run' | 'runs-cleared' | string;
  planId?: string;
  planName?: string;
  providerId?: string;
  accountKey?: string;
  source?: string;
  outcome?: string;
  enabled?: boolean;
  deleted?: boolean;
  removed?: number;
  total?: number;
  succeeded?: number;
  failed?: number;
  skipped?: number;
}

// ---- model router ----------------------------------------------------------

/** Load-balancing strategy stored on one model route. */
export type ModelRouteLoadBalancerStrategy =
  | 'default'
  | 'adaptive'
  | 'weighted_round_robin'
  | 'failover';

/** Load-balancing strategy the router falls back to when a route says `default`. */
export type ModelRouterDefaultLoadBalancerStrategy =
  | 'adaptive'
  | 'weighted_round_robin'
  | 'failover';

/** Session stickiness stored on one model route. */
export type ModelRouteStickyMode =
  | 'default'
  | 'disabled'
  | 'prefer_previous_channel'
  | 'prefer_previous_within_priority';

/** Session stickiness the router falls back to when a route says `default`. */
export type ModelRouterDefaultStickyMode =
  | 'disabled'
  | 'prefer_previous_channel'
  | 'prefer_previous_within_priority';

/** How the conditions under one upstream rule combine. */
export type ModelRouteConditionLogic = 'and' | 'or';

/** Built-in request properties a model-route condition can inspect. */
export type ModelRouteBuiltinConditionField =
  | 'prompt_tokens'
  | 'stream'
  | 'has_image'
  | 'has_video'
  | 'has_document'
  | 'has_audio'
  | 'request_format'
  | 'reasoning_effort'
  | 'daily_time';

/** Condition field; request headers are stored as `request_header.<Name>`. */
export type ModelRouteConditionField =
  | ModelRouteBuiltinConditionField
  | `request_header.${string}`;

/** Comparison an upstream condition applies to its field and value. */
export type ModelRouteConditionOperator =
  | 'lt'
  | 'lte'
  | 'gt'
  | 'gte'
  | 'eq'
  | 'ne'
  | 'within'
  | 'not_within'
  | 'contains'
  | 'not_contains'
  | 'start_with'
  | 'end_with';

/** One condition tree node: a leaf comparison or a nested group. */
export interface ModelRouteCondition {
  type: 'condition' | 'group';
  logic?: ModelRouteConditionLogic;
  conditions?: ModelRouteCondition[];
  field?: string;
  operator?: ModelRouteConditionOperator | string;
  value?: string | number | boolean;
}

/** Optional request-condition gate attached to one upstream rule. */
export interface ModelRouteTargetWhen {
  enabled: boolean;
  condition?: ModelRouteCondition | null;
}

/** One upstream channel rule under a routed model. */
export interface ModelRouteTarget {
  id: string;
  pluginSpec: string;
  providerId: string;
  targetModel: string;
  priority: number;
  weight: number;
  enabled: boolean;
  /** Optional request-condition gate; absent on older stored rules. */
  when?: ModelRouteTargetWhen | null;
}

/** One upstream rule as written by the editor; `id` is absent for new rules. */
export interface ModelRouteTargetInput {
  id?: string | null;
  pluginSpec?: string;
  providerId: string;
  targetModel: string;
  priority?: number;
  weight?: number;
  enabled?: boolean;
  /** `null` clears a previously stored condition gate. */
  when?: ModelRouteTargetWhen | null;
}

/** Kind of model a route exposes; mirrors the Rust whitelist. */
export type ModelRouteModelType =
  | 'chat'
  | 'embedding'
  | 'rerank'
  | 'image'
  | 'video'
  | 'audio'
  | 'systemone'
  | 'decisions';

/** Capability metadata shown on the model-center card. */
export interface PluginModelRouteCard {
  contextLimit?: number | null;
  maxOutputTokens?: number | null;
  toolCall: boolean;
  vision: boolean;
  reasoning: boolean;
  /** Thinking levels this route advertises; empty means unset. */
  reasoningEfforts?: string[];
  temperature: boolean;
  inputModalities: string[];
  outputModalities: string[];
}

/** One routed model ID and its upstream rules. */
export interface PluginModelRouteRecord {
  id: string;
  modelId: string;
  developer: string;
  displayName: string;
  modelType: ModelRouteModelType;
  remark: string;
  modelCard: PluginModelRouteCard;
  enabled: boolean;
  loadBalancerStrategy: ModelRouteLoadBalancerStrategy;
  stickyMode: ModelRouteStickyMode;
  targets: ModelRouteTarget[];
  sortOrder?: number | null;
  createdAt: string;
  updatedAt: string;
}

/** Upsert payload for one routed model. */
export interface PluginModelRouteUpsertInput {
  id?: string | null;
  modelId: string;
  developer?: string;
  displayName?: string;
  modelType?: ModelRouteModelType;
  remark?: string;
  modelCard?: PluginModelRouteCard;
  enabled?: boolean;
  loadBalancerStrategy?: ModelRouteLoadBalancerStrategy;
  stickyMode?: ModelRouteStickyMode;
  /** Omit when saving model metadata only; backend preserves existing targets. */
  targets?: ModelRouteTargetInput[];
}

/** One channel model selected for bulk import. */
export interface PluginModelRouteImportItem {
  modelId: string;
  displayName?: string;
  developer?: string;
  pluginSpec?: string;
  providerId: string;
  targetModel: string;
  priority?: number;
  weight?: number;
}

/** Import outcome summary plus the route records it produced. */
export interface PluginModelRouteImportResult {
  created: number;
  updated: number;
  skipped: number;
  routes: PluginModelRouteRecord[];
}

/** Global defaults and the shared gateway endpoint of the model router. */
export interface PluginModelRouterSettings {
  loadBalancerStrategy: ModelRouterDefaultLoadBalancerStrategy;
  stickyMode: ModelRouterDefaultStickyMode;
  stickyTtlSecs: number;
  /** Serve the short root endpoints (`/v1`, `/`, `/v1beta`) alongside `/plugin/model-router/*`. */
  rootCompatEnabled: boolean;
  endpointUrl: string;
  gatewayRunning: boolean;
}

/** Editable half of {@link PluginModelRouterSettings}. */
export interface PluginModelRouterSettingsInput {
  loadBalancerStrategy: ModelRouterDefaultLoadBalancerStrategy;
  stickyMode: ModelRouterDefaultStickyMode;
  stickyTtlSecs: number;
  rootCompatEnabled?: boolean;
}

/** One channel rule a sticky session can be force-rebound to. */
export interface ModelRouterStickyRebindCandidate {
  targetId: string;
  providerId: string;
  providerName: string;
  targetModel: string;
  priority: number;
  weight: number;
  cooling: boolean;
  rateLimitExhausted: boolean;
}

/** One live sticky binding kept by the model router gateway. */
export interface ModelRouterStickySessionView {
  sessionKey: string;
  sessionSource: string;
  modelId: string;
  modelDisplayName: string;
  routeId: string | null;
  effectiveStickyMode: ModelRouterDefaultStickyMode;
  targetId: string;
  providerId: string;
  providerName: string;
  targetModel: string;
  accountKey: string | null;
  accountDisplayName: string | null;
  apiKeyId: string | null;
  apiKeyName: string | null;
  hitCount: number;
  lastUsedAt: number;
  remainingSecs: number;
  rebindCandidates: ModelRouterStickyRebindCandidate[];
}

/** Live sticky-session snapshot for the whole router or one model. */
export interface PluginModelRouterStickySnapshot {
  stickyMode: ModelRouterDefaultStickyMode;
  stickyTtlSecs: number;
  totalCount: number;
  sessions: ModelRouterStickySessionView[];
}

/** Force one sticky session onto another upstream rule. */
export interface ModelRouterStickyRebindInput {
  sessionKey: string;
  modelId: string;
  targetId: string;
}

/** Identify one sticky session. */
export interface ModelRouterStickySessionKeyInput {
  sessionKey: string;
  modelId: string;
}

// ---- plugin gateway API keys -----------------------------------------------

/** Token and cost counters for one API key. Costs arrive as decimal strings. */
export interface PluginApiKeyUsageSummary {
  requestCount: number;
  successCount: number;
  inputTokens: number;
  outputTokens: number;
  cacheReadTokens: number;
  cacheCreationTokens: number;
  totalTokens: number;
  totalCostUsd: string;
  lastUsedAt?: string | null;
}

/** Access scope of one API key along the channel or MCP tool dimension. */
export type PluginApiKeyAccessScope = 'all' | 'selected' | 'none';

/**
 * Per-key rate limit configuration. Unlike channel rate limits there is no
 * scope: the limits apply to the key itself. Zero / null fields are unlimited.
 */
export interface ApiKeyRateLimitConfig {
  windowMode?: RateLimitWindowMode;
  rpm?: number | null;
  rph?: number | null;
  rpd?: number | null;
  tpm?: number | null;
  maxConcurrent?: number | null;
  queueSize?: number | null;
  queueTimeoutMs?: number | null;
}

/** Live limit / quota status of one API key. */
export interface PluginApiKeyLimitStatus {
  apiKeyId: string;
  configured: boolean;
  exhausted: boolean;
  rateLimitConfig?: ApiKeyRateLimitConfig | null;
  rateLimit?: ChannelRateLimitStatus | null;
  totalCostUsd: string;
  maxTotalCostUsd?: string | null;
  costQuotaExhausted: boolean;
  totalRequests: number;
  maxTotalRequests?: number | null;
  requestQuotaExhausted: boolean;
}

/**
 * One frontend-facing API key row. The plaintext secret is deliberately absent:
 * it only leaves the backend on creation, rotation and the explicit reveal call.
 */
export interface PluginApiKeyView {
  id: string;
  name: string;
  remark: string;
  keyPrefix: string;
  keyLast4: string;
  keyPreview: string;
  enabled: boolean;
  /** Channel access scope; `all` ignores `allowedChannelIds`. */
  channelScope: PluginApiKeyAccessScope;
  /** Provider ids this key may use; empty means every channel. */
  allowedChannelIds: string[];
  /** MCP tool access scope; `all` ignores `allowedToolNames`. */
  toolScope: PluginApiKeyAccessScope;
  /** MCP tool names (`mcpName`) this key may call when `toolScope` is `selected`. */
  allowedToolNames: string[];
  /** Source IPs / CIDR networks this key may connect from; empty means any. */
  allowedIps: string[];
  /** ISO RFC3339 UTC expiry timestamp; missing/null means the key never expires. */
  expiresAt?: string | null;
  /** Allowed model ids or `*` prefix patterns; empty means every model. */
  allowedModels: string[];
  /** Per-key rate limit configuration; missing/null disables limiting. */
  rateLimit?: ApiKeyRateLimitConfig | null;
  /** Total cost quota in USD; missing/null/0 means unlimited. */
  maxTotalCostUsd?: string | null;
  /** Total request quota; missing/null/0 means unlimited. */
  maxTotalRequests?: number | null;
  createdAt: string;
  updatedAt: string;
  usage: PluginApiKeyUsageSummary;
}

/** `plugins_list_api_keys` payload: the global switch, network policy and keys. */
export interface PluginApiKeyListResponse {
  authEnabled: boolean;
  items: PluginApiKeyView[];
  /** Whether the gateway accepts non-local connections. */
  allowRemote: boolean;
  /** Global source IP / CIDR allowlist; empty means any remote address. */
  allowedIps: string[];
  gatewayRunning: boolean;
  /** The gateway's current (or last saved) listen host. */
  gatewayListenHost: string;
  gatewayListenPort: number;
  /** LAN addresses a client can use; filled only while `allowRemote` is on. */
  lanAddresses: string[];
}

/** Creation / rotation response; the only place a plaintext secret appears. */
export interface PluginApiKeyCreatedView {
  item: PluginApiKeyView;
  secretKey: string;
}

/** Selectable window of one key's usage detail. */
export type PluginApiKeyUsageRange = 'today' | 'last_7_days' | 'last_30_days' | 'all';

/** One grouped usage row, by model or by channel. */
export interface PluginApiKeyUsageBreakdownRow {
  /** Grouped model id or channel id. */
  id: string;
  label: string;
  requestCount: number;
  successCount: number;
  inputTokens: number;
  outputTokens: number;
  cacheReadTokens: number;
  cacheCreationTokens: number;
  totalTokens: number;
  totalCostUsd: string;
}

/** One per-tool usage row of an API key's usage detail. */
export interface PluginApiKeyToolUsageRow {
  toolName: string;
  requestCount: number;
  successCount: number;
  lastUsedAt?: string | null;
}

/** `plugins_get_api_key_usage` payload. */
export interface PluginApiKeyUsageDetail {
  apiKeyId: string;
  range: PluginApiKeyUsageRange | string;
  summary: PluginApiKeyUsageSummary;
  byModel: PluginApiKeyUsageBreakdownRow[];
  byChannel: PluginApiKeyUsageBreakdownRow[];
  /** MCP tool calls made with this key; omitted or empty for model-only keys. */
  byTool?: PluginApiKeyToolUsageRow[];
}

export interface CreatePluginApiKeyInput {
  name: string;
  remark?: string;
  /** Optional custom secret; omitted lets the backend generate a random key. */
  key?: string;
  channelScope?: PluginApiKeyAccessScope;
  allowedChannelIds?: string[];
  toolScope?: PluginApiKeyAccessScope;
  allowedToolNames?: string[];
  /** Source IPs / CIDR networks; omit or pass `[]` for no extra restriction. */
  allowedIps?: string[];
  /** ISO RFC3339 UTC expiry; omit/null means the key never expires. */
  expiresAt?: string | null;
  /** Allowed model ids or `*` patterns; omit or pass `[]` for every model. */
  allowedModels?: string[];
  /** Per-key rate limits; omit/null or an all-null object means unlimited. */
  rateLimit?: ApiKeyRateLimitConfig | null;
  /** Total cost quota in USD; omit/null/empty means unlimited. */
  maxTotalCostUsd?: string | null;
  /** Total request quota; omit/null/0 means unlimited. */
  maxTotalRequests?: number | null;
  enabled?: boolean;
}

export interface UpdatePluginApiKeyInput {
  id: string;
  name?: string;
  remark?: string;
  /** Optional new custom secret; omitted keeps the stored key. */
  key?: string;
  channelScope?: PluginApiKeyAccessScope;
  allowedChannelIds?: string[];
  toolScope?: PluginApiKeyAccessScope;
  allowedToolNames?: string[];
  /** `[]` clears a previously stored per-key allowlist. */
  allowedIps?: string[];
  /** ISO RFC3339 UTC expiry; `""` clears a stored expiry, omitted keeps it. */
  expiresAt?: string | null;
  /** `[]` clears a stored model allowlist; omitted keeps the stored list. */
  allowedModels?: string[];
  /**
   * Explicit all-null object (with `windowMode`) clears stored rate limits;
   * omitted/null keeps the stored configuration.
   */
  rateLimit?: ApiKeyRateLimitConfig | null;
  /** Empty string clears a previously stored total cost quota. */
  maxTotalCostUsd?: string | null;
  /** `0` clears a previously stored total request quota. */
  maxTotalRequests?: number | null;
  enabled?: boolean;
}

/** `plugins_set_api_key_network_access` input; absent fields keep their value. */
export interface SetPluginApiKeyNetworkAccessInput {
  allowRemote?: boolean;
  allowedIps?: string[];
}

/** One page of an installed, enabled plugin, joined with its plugin metadata. */
export interface RegisteredPluginPage {
  pluginId: string;
  pluginName: string;
  packageName: string;
  pluginVersion: string;
  pluginIcon: string;
  pageId: string;
  title: string;
  titles: Record<string, string>;
  iconDataUrl?: string | null;
  keepAlive: boolean;
  servicePort?: number | null;
  serviceOption?: string | null;
  permissions: string[];
}

/** What the host needs to mount one page: a URL the sandbox may load. */
export interface PluginPageSession {
  pluginId: string;
  pageId: string;
  url: string;
  serviceUrl?: string | null;
  options: Record<string, unknown>;
  permissions: string[];
  keepAlive: boolean;
  /** Whether the user enabled isolated-origin `allow-same-origin` for this page. */
  allowSameOrigin?: boolean;
  /** Whether the session is served from an isolated origin (not the panel origin). */
  isolatedOrigin?: boolean;
}

/** One action an installed, enabled plugin registers with the host. */
export interface RegisteredPluginAction {
  pluginId: string;
  pluginName: string;
  /** The plugin page that receives the dispatched action. */
  pageId: string;
  id: string;
  menu: string;
  title: string;
  titles: Record<string, string>;
}

/** One panel an installed, enabled plugin registers with the host. */
export interface RegisteredPluginPanel {
  pluginId: string;
  pluginName: string;
  panelId: string;
  slot: string;
  title: string;
  titles: Record<string, string>;
  permissions: string[];
}

/** Runtime counters for one async `magpie.hooks` gateway hook. */
export interface GatewayHookStateDto {
  pluginId: string;
  pluginSpec: string;
  pluginName: string;
  calls: number;
  failures: number;
  avgMillis: number;
  lastOutcome: string;
  lastBytes: number;
  lastError?: string | null;
}

// ---- installed plugins -----------------------------------------------------

export const listInstalledPlugins = (): Promise<InstalledPluginRecord[]> =>
  invoke<InstalledPluginRecord[]>('plugins_list_installed');

export const installPlugin = (
  spec: string,
  marketId?: string | null,
): Promise<InstalledPluginRecord> =>
  invoke<InstalledPluginRecord>('plugins_install', { spec, marketId: marketId ?? null });

export const uninstallPlugin = (
  id: string,
  options?: { purgeData?: boolean },
): Promise<void> =>
  invoke<void>('plugins_uninstall', { id, purgeData: options?.purgeData ?? false });

export const setPluginEnabled = (id: string, enabled: boolean): Promise<InstalledPluginRecord> =>
  invoke<InstalledPluginRecord>('plugins_set_enabled', { id, enabled });

/** Reload the runtime of one plugin (or every plugin when `id` is omitted). */
export const reloadPlugin = (id?: string): Promise<InstalledPluginRecord[]> =>
  invoke<InstalledPluginRecord[]>('plugins_reload', { id: id ?? null });

export const setPluginOptions = (id: string, options: unknown): Promise<InstalledPluginRecord> =>
  invoke<InstalledPluginRecord>('plugins_set_options', { id, options });

/** Persist the host-wide plugin order; answers the reordered records. */
export async function reorderPlugins(pluginIds: string[]): Promise<InstalledPluginRecord[]> {
  return invoke<InstalledPluginRecord[]>('plugins_reorder_plugins', { pluginIds });
}

// ---- plugin tools (Streamable HTTP MCP) ------------------------------------

/** One tool an installed plugin exposes through the shared MCP endpoint. */
export interface PluginToolDto {
  pluginId: string;
  pluginSpec: string;
  pluginName: string;
  toolName: string;
  mcpName: string;
  description: string;
  inputSchema: Record<string, unknown>;
  /** Present when the plugin declared `skills:read`; older hosts omit it. */
  readsSkills?: boolean;
}

/** The tools summary backing the installed page's MCP strip. */
export interface PluginToolsSummaryDto {
  endpointUrl: string;
  aliasUrl: string;
  gatewayRunning: boolean;
  mcpServerId: string | null;
  tools: PluginToolDto[];
}

export const listPluginTools = (): Promise<PluginToolsSummaryDto> =>
  invoke<PluginToolsSummaryDto>('plugins_list_tools');

/** Point the MCP management entry at the live tools endpoint; answers its id. */
export const syncPluginToolsMcpServer = (): Promise<string> =>
  invoke<string>('plugins_sync_tools_mcp_server');

// ---- markets ---------------------------------------------------------------

export const listPluginMarkets = (): Promise<MarketSourceRecord[]> =>
  invoke<MarketSourceRecord[]>('plugins_list_markets');

export const addPluginMarket = (name: string, url: string): Promise<MarketSourceRecord> =>
  invoke<MarketSourceRecord>('plugins_add_market', { name, url });

export const updatePluginMarket = (
  id: string,
  updates: { name?: string | null; url?: string | null; enabled?: boolean | null },
): Promise<MarketSourceRecord> =>
  invoke<MarketSourceRecord>('plugins_update_market', {
    id,
    name: updates.name ?? null,
    url: updates.url ?? null,
    enabled: updates.enabled ?? null,
  });

export const removePluginMarket = (id: string): Promise<boolean> =>
  invoke<boolean>('plugins_remove_market', { id });

export const refreshPluginMarkets = (): Promise<MarketSourceRecord[]> =>
  invoke<MarketSourceRecord[]>('plugins_refresh_markets');

export const getPluginMarketListings = (filters?: {
  search?: string | null;
  kind?: string | null;
  marketId?: string | null;
  includeNpmSearch?: boolean;
}): Promise<MarketPluginListing[]> =>
  invoke<MarketPluginListing[]>('plugins_market_listings', {
    search: filters?.search ?? null,
    kind: filters?.kind ?? null,
    marketId: filters?.marketId ?? null,
    includeNpmSearch: filters?.includeNpmSearch ?? false,
  });

// ---- settings and Bun runtime ----------------------------------------------

export const getPluginSettings = (): Promise<PluginSettings> =>
  invoke<PluginSettings>('plugins_get_settings');

/**
 * Persist plugin settings. `lastAutoUpdateCheckAt` is backend-owned, so a stale
 * snapshot must never be written back; the store keeps the DB value regardless.
 * Sort state is owned by the dedicated sort commands, so an older settings
 * snapshot must not overwrite it when saving unrelated fields either.
 */
export const savePluginSettings = (settings: PluginSettings): Promise<PluginSettings> => {
  const payload: PluginSettings = { ...settings, lastAutoUpdateCheckAt: null };
  const mutablePayload = payload as {
    -readonly [K in keyof PluginSettings]: PluginSettings[K];
  };
  delete mutablePayload.channelSortMode;
  delete mutablePayload.channelOrder;
  delete mutablePayload.pageSortMode;
  delete mutablePayload.pageOrder;
  delete mutablePayload.taskSortMode;
  delete mutablePayload.taskOrder;
  delete mutablePayload.taskTemplateSortMode;
  delete mutablePayload.taskTemplateOrder;
  delete mutablePayload.providerTags;
  delete mutablePayload.providerProxies;
  delete mutablePayload.providerRateLimits;
  return invoke<PluginSettings>('plugins_save_settings', { settings: payload });
};

/** Persist the accounts channel table sort mode and/or custom order. */
export const setPluginChannelSort = (params: {
  sortMode?: PluginListSortMode;
  order?: string[];
}): Promise<PluginListSortState> =>
  invoke<PluginListSortState>('plugins_set_channel_sort', {
    sortMode: params.sortMode ?? null,
    order: params.order ?? null,
  });

/** Persist the sidebar plugin-page sort mode and/or custom order. */
export const setPluginPageSort = (params: {
  sortMode?: PluginListSortMode;
  order?: string[];
}): Promise<PluginListSortState> =>
  invoke<PluginListSortState>('plugins_set_page_sort', {
    sortMode: params.sortMode ?? null,
    order: params.order ?? null,
  });

/** Persist the scheduled-task instance list sort mode and/or custom order. */
export const setPluginTaskSort = (params: {
  sortMode?: PluginListSortMode;
  order?: string[];
}): Promise<PluginListSortState> =>
  invoke<PluginListSortState>('plugins_set_task_sort', {
    sortMode: params.sortMode ?? null,
    order: params.order ?? null,
  });

/** Persist the task template & script list sort mode and/or custom order. */
export const setPluginTaskTemplateSort = (params: {
  sortMode?: PluginListSortMode;
  order?: string[];
}): Promise<PluginListSortState> =>
  invoke<PluginListSortState>('plugins_set_task_template_sort', {
    sortMode: params.sortMode ?? null,
    order: params.order ?? null,
  });

/** Desktop check: a full check records `lastAutoUpdateCheckAt`. */
export const checkPluginUpdates = (pluginId?: string): Promise<PluginUpdateSummary> =>
  invoke<PluginUpdateSummary>('plugins_check_updates', {
    pluginId: pluginId ?? null,
    recordCheckTime: true,
  });

export const updatePlugins = (pluginId?: string): Promise<PluginUpdateSummary> =>
  invoke<PluginUpdateSummary>('plugins_update_plugins', { pluginId: pluginId ?? null });

export const getPluginBunStatus = (): Promise<BunRuntimeStatus> =>
  invoke<BunRuntimeStatus>('plugins_bun_status');

export const ensurePluginBun = (): Promise<BunRuntimeStatus> =>
  invoke<BunRuntimeStatus>('plugins_bun_ensure');

export const probePluginBunPath = (path: string): Promise<BunPathProbe> =>
  invoke<BunPathProbe>('plugins_bun_probe_path', { path });

// ---- host and middleware runtime -------------------------------------------

export const getPluginHostStatus = (): Promise<BunHostStatus> =>
  invoke<BunHostStatus>('plugins_host_status');

export const restartPluginHost = (): Promise<BunHostStatus> =>
  invoke<BunHostStatus>('plugins_host_restart');

export const getPluginRuntimeLogs = (limit = 200): Promise<PluginRuntimeLogEntry[]> =>
  invoke<PluginRuntimeLogEntry[]>('plugins_runtime_logs', { limit });

export const clearPluginRuntimeLogs = (): Promise<void> =>
  invoke<void>('plugins_clear_runtime_logs');

// ---- tool call logs (local disk, latest 100 per tool) ----------------------

/** One MCP tool call record returned by `plugins_tool_call_logs`. */
export interface PluginToolCallLogEntry {
  /** Stable cross-restart unique id. */
  id: string;
  at: string;
  toolName: string;
  outcome: 'success' | 'error' | string;
  durationMs: number;
  apiKeyId?: string | null;
  apiKeyName?: string | null;
  callerAgent?: string | null;
  summary?: string | null;
  errorMessage?: string | null;
}

export const getPluginToolCallLogs = async (
  limit = 500,
  toolName?: string,
): Promise<PluginToolCallLogEntry[]> =>
  invoke<PluginToolCallLogEntry[]>('plugins_tool_call_logs', {
    limit,
    toolName: toolName ?? null,
  });

export const clearPluginToolCallLogs = async (toolName?: string): Promise<void> =>
  invoke<void>('plugins_clear_tool_call_logs', {
    toolName: toolName ?? null,
  });

// ---- security audit logs ---------------------------------------------------

/** Coarse audit-event groups accepted by `plugins_list_security_audit_logs`. */
export type SecurityAuditCategory = 'all' | 'panel' | 'access' | 'keys_gateway' | 'system';

/** One row returned by `plugins_list_security_audit_logs`. */
export interface SecurityAuditRecord {
  id: number;
  createdAt: number; // Unix seconds
  eventType: string;
  actor?: string | null;
  clientIp?: string | null;
  userAgent?: string | null;
  target?: string | null;
  outcome: string;
  detailJson?: string | null;
}

export const listSecurityAuditLogs = (params?: {
  limit?: number;
  category?: SecurityAuditCategory;
  search?: string;
}): Promise<SecurityAuditRecord[]> =>
  invoke<SecurityAuditRecord[]>('plugins_list_security_audit_logs', {
    limit: params?.limit,
    category: params?.category && params.category !== 'all' ? params.category : undefined,
    search: params?.search?.trim() || undefined,
  });

export const getPluginMiddlewareStates = (): Promise<MiddlewareStateView[]> =>
  invoke<MiddlewareStateView[]>('plugins_middleware_states');

// ---- read-only source readers ----------------------------------------------

/** Readers declared by installed plugins, including their runtime readiness. */
export const listPluginReaders = (): Promise<RegisteredPluginReader[]> =>
  invoke<RegisteredPluginReader[]>('plugins_list_readers');

/** Run the reader's initialize + optional discovery sample without persisting. */
export const probePluginReader = (input: ReaderProbeInput): Promise<ReaderProbeResult> =>
  invoke<ReaderProbeResult>('plugins_probe_reader', { input });

/** Validate a Node.js/Bun executable without saving it or starting a worker. */
export const probePluginReaderRuntimePath = (
  runtime: 'node' | 'bun',
  path: string,
): Promise<ReaderRuntimePathProbe> =>
  invoke<ReaderRuntimePathProbe>('plugins_probe_reader_runtime_path', { runtime, path });

// ---- providers and accounts ------------------------------------------------

export const listPluginProviders = (): Promise<PluginProviderRow[]> =>
  invoke<PluginProviderRow[]>('plugins_list_providers');

export const refreshPluginProviderModels = (): Promise<PluginProviderRow[]> =>
  invoke<PluginProviderRow[]>('plugins_refresh_provider_models');

/** Every CLI tab a provider can be handed to, with its transport mode. */
export const listPluginCliTargets = (): Promise<PluginCliTarget[]> =>
  invoke<PluginCliTarget[]>('plugins_list_cli_targets');

/** Write one plugin provider into a CLI's own provider list. */
export const addPluginProviderToCli = (
  input: AddPluginProviderToCliInput,
): Promise<AddPluginProviderToCliResult> =>
  invoke<AddPluginProviderToCliResult>('plugins_add_provider_to_cli', {
    input: { ...input, pluginSpec: input.pluginSpec ?? '' },
  });

/** Merge the plugin's current model catalog into an already-added CLI provider. */
export const syncPluginCliProviderModels = (
  cliKey: string,
  cliProviderId: string,
  pluginProviderId: string,
): Promise<SyncPluginModelsResult> =>
  invoke<SyncPluginModelsResult>('plugins_sync_cli_provider_models', {
    cliKey,
    cliProviderId,
    pluginProviderId,
  });

export const loginPluginPrompt = (
  provider: string,
  method?: string | null,
  inputs?: Record<string, unknown> | null,
): Promise<PluginLoginPromptResponse> =>
  invoke<PluginLoginPromptResponse>('plugins_login_prompt', {
    provider,
    method: method ?? null,
    inputs: inputs ?? {},
  });

export const loginPluginValidate = (
  provider: string,
  method: string | null,
  key: string,
  value: unknown,
): Promise<PluginLoginValidateResponse> =>
  invoke<PluginLoginValidateResponse>('plugins_login_validate', {
    provider,
    method,
    key,
    value,
  });

export const loginPluginAuthorize = (
  provider: string,
  method?: string | null,
  inputs?: Record<string, unknown> | null,
  account?: string | null,
  proxy?: string | null,
): Promise<PluginLoginAuthorizeResult> =>
  invoke<PluginLoginAuthorizeResult>('plugins_login_authorize', {
    provider,
    method: method ?? null,
    inputs: inputs ?? {},
    account: account ?? null,
    proxy: proxy ?? null,
  });

export const loginPluginCallback = (
  session: string,
  code?: string | null,
): Promise<PluginLoginCompletion> =>
  invoke<PluginLoginCompletion>('plugins_login_callback', { session, code: code ?? null });

export const loginPluginApiKey = (
  provider: string,
  method?: string | null,
  inputs?: Record<string, unknown> | null,
  key?: string | null,
  account?: string | null,
  proxy?: string | null,
): Promise<PluginLoginCompletion> =>
  invoke<PluginLoginCompletion>('plugins_login_api_key', {
    provider,
    method: method ?? null,
    inputs: inputs ?? {},
    key: key ?? null,
    account: account ?? null,
    proxy: proxy ?? null,
  });

export const loginPluginImportFiles = (
  provider: string,
  texts: string[],
  proxy?: string | null,
): Promise<PluginImportFilesResponse> =>
  invoke<PluginImportFilesResponse>('plugins_login_import_files', {
    provider,
    texts,
    proxy: proxy ?? null,
  });

export const cancelPluginLogin = (): Promise<number> =>
  invoke<number>('plugins_login_cancel');

export const listPluginAccounts = (): Promise<PluginAccountSummary[]> =>
  invoke<PluginAccountSummary[]>('plugins_list_accounts');

export const signOutPluginAccount = (
  provider: string,
  account?: string | null,
): Promise<unknown> =>
  invoke<unknown>('plugins_account_sign_out', { provider, account: account ?? null });

export const checkPluginAccount = (
  provider: string,
  account?: string | null,
  proxy?: string | null,
): Promise<PluginAccountCheckResult> =>
  invoke<PluginAccountCheckResult>('plugins_account_check', {
    provider,
    account: account ?? null,
    proxy: proxy ?? null,
  });

export interface PluginAccountUsageOptions {
  printOnly?: boolean;
  asked?: boolean;
  usageCmdOnly?: boolean;
}

export const getPluginAccountUsage = (
  provider: string,
  account?: string | null,
  proxy?: string | null,
  options?: PluginAccountUsageOptions,
): Promise<PluginUsage> => {
  if (options?.printOnly || options?.asked || options?.usageCmdOnly) {
    return invoke<PluginUsage>('plugins_account_usage_with_options', {
      provider,
      account: account ?? null,
      proxy: proxy ?? null,
      printOnly: options.printOnly ?? false,
      asked: options.asked ?? false,
      usageCmdOnly: options.usageCmdOnly ?? false,
    });
  }
  return invoke<PluginUsage>('plugins_account_usage', {
    provider,
    account: account ?? null,
    proxy: proxy ?? null,
  });
};

/** Run one card action (`auth.action`) a provider declared for this account. */
export const runPluginAccountAction = (
  provider: string,
  account: string | null | undefined,
  id: string,
  proxy?: string | null,
): Promise<PluginActionRunResult> =>
  invoke<PluginActionRunResult>('plugins_run_account_action', {
    provider,
    account: account ?? null,
    id,
    proxy: proxy ?? null,
  });

export const checkinPluginAccount = (
  provider: string,
  account?: string | null,
  proxy?: string | null,
): Promise<PluginCheckinResult> =>
  invoke<PluginCheckinResult>('plugins_account_checkin', {
    provider,
    account: account ?? null,
    proxy: proxy ?? null,
  });

export const setPluginAccountEnabled = (input: {
  account: string;
  pluginId: string;
  provider?: string | null;
  displayName?: string | null;
  enabled: boolean;
}): Promise<PluginAccountMetaRecord> =>
  invoke<PluginAccountMetaRecord>('plugins_account_set_enabled', {
    account: input.account,
    pluginId: input.pluginId,
    provider: input.provider ?? null,
    displayName: input.displayName ?? null,
    enabled: input.enabled,
  });

export const setPluginAccountAutoCheckin = (input: {
  account: string;
  pluginId: string;
  provider?: string | null;
  enabled: boolean;
}): Promise<PluginAccountMetaRecord> =>
  invoke<PluginAccountMetaRecord>('plugins_account_set_auto_checkin', {
    account: input.account,
    pluginId: input.pluginId,
    provider: input.provider ?? null,
    enabled: input.enabled,
  });

export const setPluginProviderOption = (
  providerId: string,
  options: Record<string, boolean>,
): Promise<PluginProviderOptionValue> =>
  invoke<PluginProviderOptionValue>('plugins_set_provider_option', { providerId, options });

/** Toggle the daily auto check-in switch of a whole channel. */
export const setPluginProviderAutoCheckin = (
  providerId: string,
  enabled: boolean,
): Promise<boolean> =>
  invoke<boolean>('plugins_set_provider_auto_checkin', { providerId, enabled });

// ---- check-in orchestration ------------------------------------------------

/** Current schedule configuration, account slots and next-run estimate. */
export const getCheckinSnapshot = (): Promise<CheckinScheduleSnapshot> =>
  invoke<CheckinScheduleSnapshot>('plugins_checkin_get_snapshot');

/** Turn the whole check-in schedule on or off. */
export const setCheckinEnabled = (enabled: boolean): Promise<CheckinScheduleConfig> =>
  invoke<CheckinScheduleConfig>('plugins_checkin_set_enabled', { enabled });

/** Create or update one plan; providers are moved out of every other plan. */
export const upsertCheckinPlan = (input: CheckinPlanInput): Promise<CheckinPlan> =>
  invoke<CheckinPlan>('plugins_checkin_upsert_plan', { input });

/** Delete one plan and resync its channels' auto check-in switches. */
export const deleteCheckinPlan = (planId: string): Promise<void> =>
  invoke<void>('plugins_checkin_delete_plan', { planId });

/** Enable or disable one plan. */
export const setCheckinPlanEnabled = (
  planId: string,
  enabled: boolean,
): Promise<CheckinPlan> =>
  invoke<CheckinPlan>('plugins_checkin_set_plan_enabled', { planId, enabled });

/** Persist the normalized retry configuration. */
export const saveCheckinRetryConfig = (
  retry: CheckinRetryConfig,
): Promise<CheckinRetryConfig> =>
  invoke<CheckinRetryConfig>('plugins_checkin_save_retry_config', { retry });

/** Run every eligible account of one plan immediately. */
export const runCheckinPlanNow = (planId: string): Promise<RunCheckinPlanResult> =>
  invoke<RunCheckinPlanResult>('plugins_checkin_run_plan_now', { planId });

/** List persisted check-in run records, newest first. */
export const listCheckinRuns = (
  query?: CheckinRunsQuery | null,
): Promise<CheckinRunsResponse> =>
  invoke<CheckinRunsResponse>('plugins_checkin_list_runs', { query: query ?? null });

/** Delete every persisted check-in run record and return the removed count. */
export const clearCheckinRuns = (): Promise<number> =>
  invoke<number>('plugins_checkin_clear_runs');

/** Persist a provider's account priority order; answers the reordered accounts. */
export const reorderPluginAccounts = (
  providerId: string,
  pluginId: string,
  accountKeys: string[],
): Promise<PluginAccountSummary[]> =>
  invoke<PluginAccountSummary[]>('plugins_reorder_accounts', {
    providerId,
    pluginId,
    accountKeys,
  });

/** Persist how the gateway picks among a provider's accounts. */
export const setPluginProviderAccountStrategy = (
  providerId: string,
  strategy: ChannelScheduleStrategy,
): Promise<ChannelScheduleStrategy> =>
  invoke<ChannelScheduleStrategy>('plugins_set_provider_account_strategy', {
    providerId,
    strategy,
  });

/** Persist free-form tags of one plugin channel; answers the normalized tags. */
export const setPluginProviderTags = (
  providerId: string,
  tags: string[],
): Promise<string[]> =>
  invoke<string[]>('plugins_set_provider_tags', { providerId, tags });

/** Persist one channel's rate limit configuration (custom channel or plugin provider). */
export const setChannelRateLimit = (
  channelId: string,
  rateLimit: ChannelRateLimitConfig | null,
): Promise<ChannelRateLimitConfig | null> =>
  invoke<ChannelRateLimitConfig | null>('plugins_set_channel_rate_limit', {
    channelId,
    rateLimit,
  });

/** Read the live rate limit status of one channel. */
export const getChannelRateLimitStatus = (
  channelId: string,
): Promise<ChannelRateLimitStatus> =>
  invoke<ChannelRateLimitStatus>('plugins_get_channel_rate_limit_status', { channelId });

/** Read live rate limit statuses for every channel with limits configured. */
export const listChannelRateLimitStatuses = (): Promise<
  Record<string, ChannelRateLimitStatus>
> =>
  invoke<Record<string, ChannelRateLimitStatus>>('plugins_list_channel_rate_limit_statuses');

/** Clear rate limit counters for one channel, or one subject when `subjectKey` is set. */
export const resetChannelRateLimit = (
  channelId: string,
  subjectKey?: string | null,
): Promise<void> =>
  invoke<void>('plugins_reset_channel_rate_limit', {
    channelId,
    subjectKey: subjectKey ?? null,
  });

/** Persist the channel-level proxy override; `null` restores inheritance. */
export const setPluginProviderProxy = (
  providerId: string,
  proxy: ProxySelection | null,
): Promise<void> =>
  invoke<void>('plugins_set_provider_proxy', { providerId, proxy });

/** Persist request header/body overrides of one plugin channel. */
export const setPluginProviderOverrides = (
  providerId: string,
  headerOverrides: CustomHeaderOverride[],
  bodyOverrides: CustomBodyOverride[],
): Promise<PluginProviderOverridesPayload> =>
  invoke<PluginProviderOverridesPayload>('plugins_set_provider_overrides', {
    providerId,
    headerOverrides,
    bodyOverrides,
  });

/** Persist request transform options of one plugin channel. */
export const setPluginProviderTransformOptions = (
  providerId: string,
  transformOptions: CustomChannelTransformOptions,
): Promise<CustomChannelTransformOptions> =>
  invoke<CustomChannelTransformOptions>('plugins_set_provider_transform_options', {
    providerId,
    transformOptions,
  });

/** Persist one account's proxy override; `null` restores channel/global inheritance. */
export const setPluginAccountProxy = (
  providerId: string,
  account: string,
  proxy: ProxySelection | null,
): Promise<void> =>
  invoke<void>('plugins_set_account_proxy', { providerId, account, proxy });

/** Patch tags on several channels in one call. */
export interface BulkManageChannelTagsInput {
  channelIds: string[];
  addTags: string[];
  removeTags: string[];
}

export interface BulkManageChannelTagsResult {
  updatedCount: number;
  customChannels: CustomChannelView[];
  providerTags: Record<string, string[]>;
}

export const bulkManageChannelTags = (
  input: BulkManageChannelTagsInput,
): Promise<BulkManageChannelTagsResult> =>
  invoke<BulkManageChannelTagsResult>('plugins_bulk_manage_channel_tags', { input });

// ---- model router ----------------------------------------------------------

export const listPluginModelRoutes = (): Promise<PluginModelRouteRecord[]> =>
  invoke<PluginModelRouteRecord[]>('plugins_model_routes_list');

export const upsertPluginModelRoute = (
  input: PluginModelRouteUpsertInput,
): Promise<PluginModelRouteRecord> =>
  invoke<PluginModelRouteRecord>('plugins_model_routes_upsert', { input });

export const deletePluginModelRoute = (id: string): Promise<boolean> =>
  invoke<boolean>('plugins_model_routes_delete', { id });

export const setPluginModelRouteEnabled = (
  id: string,
  enabled: boolean,
): Promise<PluginModelRouteRecord> =>
  invoke<PluginModelRouteRecord>('plugins_model_routes_set_enabled', { id, enabled });

/** Whether a resolved price is the model's own row or an inherited one. */
export type ModelPricingMatchKind = 'exact' | 'fallback';

/** Global `model_pricing` row the editor shows for a routed model ID. */
export interface PluginModelRouteResolvedPricing {
  /** Row that supplied the price; equals `modelId` for an exact match. */
  matchedModelId: string;
  /** `exact` for this model's own row, `fallback` for an inherited one. */
  matchKind: ModelPricingMatchKind;
  input: number;
  output: number;
  cacheRead: number;
  cacheWrite: number;
}

/**
 * Look up the global model pricing row behind a routed model ID.
 *
 * Best-effort: a miss or transport error means the model has no known global
 * price, so callers must not surface failures as form errors.
 */
export const resolvePluginModelRouteCost = (
  modelId: string,
): Promise<PluginModelRouteResolvedPricing | null> =>
  invoke<PluginModelRouteResolvedPricing | null>('plugins_model_routes_resolve_cost', { modelId });

export const importPluginModelRoutes = (
  items: PluginModelRouteImportItem[],
  mergeExisting: boolean,
): Promise<PluginModelRouteImportResult> =>
  invoke<PluginModelRouteImportResult>('plugins_model_routes_import', { items, mergeExisting });

export const getPluginModelRouterSettings = (): Promise<PluginModelRouterSettings> =>
  invoke<PluginModelRouterSettings>('plugins_model_router_get_settings');

export const savePluginModelRouterSettings = (
  input: PluginModelRouterSettingsInput,
): Promise<PluginModelRouterSettings> =>
  invoke<PluginModelRouterSettings>('plugins_model_router_save_settings', { input });

export const listPluginModelRouterStickySessions = (
  modelId?: string | null,
): Promise<PluginModelRouterStickySnapshot> =>
  invoke<PluginModelRouterStickySnapshot>('plugins_model_router_list_sticky_sessions', {
    modelId: modelId ?? null,
  });

export const rebindPluginModelRouterStickySession = (
  input: ModelRouterStickyRebindInput,
): Promise<ModelRouterStickySessionView> =>
  invoke<ModelRouterStickySessionView>('plugins_model_router_rebind_sticky_session', { input });

export const deletePluginModelRouterStickySession = (
  input: ModelRouterStickySessionKeyInput,
): Promise<boolean> =>
  invoke<boolean>('plugins_model_router_delete_sticky_session', { input });

export const clearPluginModelRouterStickySessions = (
  modelId?: string | null,
): Promise<number> =>
  invoke<number>('plugins_model_router_clear_sticky_sessions', { modelId: modelId ?? null });

// ---- plugin gateway API keys -----------------------------------------------

export const listPluginApiKeys = (): Promise<PluginApiKeyListResponse> =>
  invoke<PluginApiKeyListResponse>('plugins_list_api_keys');

export const getPluginApiKey = (id: string): Promise<PluginApiKeyView | null> =>
  invoke<PluginApiKeyView | null>('plugins_get_api_key', { id });

export const setPluginApiKeyAuthEnabled = (
  enabled: boolean,
): Promise<PluginApiKeyListResponse> =>
  invoke<PluginApiKeyListResponse>('plugins_set_api_key_auth_enabled', { enabled });

/**
 * Toggle non-local (0.0.0.0) access and/or edit the global source IP allowlist.
 * Turning remote access on/off also moves the gateway listener; a running
 * gateway is hot-restarted by the backend.
 */
export const setPluginApiKeyNetworkAccess = (
  input: SetPluginApiKeyNetworkAccessInput,
): Promise<PluginApiKeyListResponse> =>
  invoke<PluginApiKeyListResponse>('plugins_set_api_key_network_access', { input });

export const createPluginApiKey = (
  input: CreatePluginApiKeyInput,
): Promise<PluginApiKeyCreatedView> =>
  invoke<PluginApiKeyCreatedView>('plugins_create_api_key', { input });

export const updatePluginApiKey = (
  input: UpdatePluginApiKeyInput,
): Promise<PluginApiKeyView> =>
  invoke<PluginApiKeyView>('plugins_update_api_key', { input });

export const setPluginApiKeyEnabled = (
  id: string,
  enabled: boolean,
): Promise<PluginApiKeyView> =>
  invoke<PluginApiKeyView>('plugins_set_api_key_enabled', { id, enabled });

export const rotatePluginApiKey = (id: string): Promise<PluginApiKeyCreatedView> =>
  invoke<PluginApiKeyCreatedView>('plugins_rotate_api_key', { id });

export const deletePluginApiKey = (id: string): Promise<void> =>
  invoke<void>('plugins_delete_api_key', { id });

export const revealPluginApiKey = (id: string): Promise<string> =>
  invoke<string>('plugins_reveal_api_key', { id });

export const getPluginApiKeyUsage = (
  id: string,
  range?: PluginApiKeyUsageRange,
): Promise<PluginApiKeyUsageDetail> =>
  invoke<PluginApiKeyUsageDetail>('plugins_get_api_key_usage', { id, range });

/** Read the live rate limit and total quota status of one API key. */
export const getPluginApiKeyLimitStatus = (
  id: string,
): Promise<PluginApiKeyLimitStatus> =>
  invoke<PluginApiKeyLimitStatus>('plugins_get_api_key_limit_status', { id });

/** Reset the live rate limit counters of one API key. */
export const resetPluginApiKeyRateLimit = (id: string): Promise<void> =>
  invoke<void>('plugins_reset_api_key_rate_limit', { id });

// ---- IP brute-force bans ---------------------------------------------------

/** Component that recorded an IP ban. */
export type IpBanSource = 'gateway_api_key' | 'panel_login' | 'manual';

/** Scope an IP ban applies to. */
export type IpBanScope = 'panel' | 'gateway' | 'all';

/** Persisted gateway API 401 brute-force ban policy. */
export interface GatewayBruteForceConfig {
  enabled: boolean;
  /** Failed-request threshold; backend range 1..=10000, default 100. */
  threshold: number;
  /** Sliding count window in seconds; range 10..=86400, default 900. */
  windowSecs: number;
  /** Ban length in minutes; range 1..=43200, default 60. */
  banMinutes: number;
  /** Exempt loopback addresses from automatic bans. */
  exemptLoopback: boolean;
}

/** One active IP ban shared by the desktop and server runtimes. */
export interface IpBanEntry {
  ip: string;
  source: IpBanSource;
  scope: IpBanScope;
  reason?: string | null;
  failureCount: number;
  /** Unix seconds when the ban started. */
  bannedAt: number;
  /** Unix seconds when the ban expires; `null`/absent means permanent. */
  expiresAt?: number | null;
  /** Seconds left until `expiresAt`; `null`/absent means permanent. */
  remainingSecs?: number | null;
  /** Whether the ban never expires. */
  permanent: boolean;
}

/** Payload for manually banning one IP address. */
export interface AddManualIpBanInput {
  ip: string;
  /** `null`/omitted means permanent. */
  durationMinutes?: number | null;
  reason?: string | null;
}

export const listPluginIpBans = (): Promise<IpBanEntry[]> =>
  invoke<IpBanEntry[]>('plugins_list_ip_bans');

export const unbanPluginIp = (ip: string): Promise<boolean> =>
  invoke<boolean>('plugins_unban_ip', { ip });

export const clearPluginIpBans = (): Promise<number> =>
  invoke<number>('plugins_clear_ip_bans');

export const getPluginIpBanPolicy = (): Promise<GatewayBruteForceConfig> =>
  invoke<GatewayBruteForceConfig>('plugins_get_ip_ban_policy');

export const savePluginIpBanPolicy = (
  config: GatewayBruteForceConfig,
): Promise<GatewayBruteForceConfig> =>
  invoke<GatewayBruteForceConfig>('plugins_save_ip_ban_policy', { config });

export const addManualPluginIpBan = (
  input: AddManualIpBanInput,
): Promise<IpBanEntry> =>
  invoke<IpBanEntry>('plugins_add_manual_ip_ban', { input });

// ---- custom channels -------------------------------------------------------

/** Wire protocol a user-defined channel speaks upstream. */
export type CustomChannelProtocol =
  // Chat
  | 'openai-chat'
  | 'openai-responses'
  | 'anthropic'
  | 'gemini'
  // Embedding
  | 'openai-embeddings'
  | 'jina-embeddings'
  | 'gemini-embeddings'
  // Rerank
  | 'jina-rerank'
  // Decision
  | 'typesafe-systemone'
  | 'openai-decisions'
  // Image
  | 'openai-image-generation'
  | 'openai-image-edit'
  // Video
  | 'openai-video'
  | 'seedance-video'
  // Audio
  | 'openai-audio-speech'
  | 'openai-audio-transcriptions'
  | 'openai-audio-translations';

/** One per-protocol base URL / path override of a custom channel. */
export interface CustomChannelEndpointOverride {
  protocol: CustomChannelProtocol;
  baseUrl: string;
  path: string;
}

/** Protocols allowed for one model; models without an entry use the channel's set. */
export interface CustomChannelModelProtocol {
  model: string;
  protocols: CustomChannelProtocol[];
  enabled: boolean;
}

/** Optional overrides for probing a channel before its draft is saved. */
export interface DetectCustomChannelEndpointsInput {
  id?: string;
  protocol?: CustomChannelProtocol;
  baseUrl?: string;
  apiKey?: string;
  model?: string;
}

/** Why an endpoint probe succeeded or failed. */
export type CustomChannelEndpointDetectReason =
  | 'supported'
  | 'not_found'
  | 'auth_error'
  | 'rate_limited'
  | 'server_error'
  | 'unreachable'
  | 'invalid_request';

/** One protocol probe result. */
export interface DetectedCustomChannelEndpoint {
  protocol: CustomChannelProtocol;
  supported: boolean;
  statusCode: number;
  reason: CustomChannelEndpointDetectReason;
}

export interface DetectCustomChannelEndpointsResult {
  endpoints: DetectedCustomChannelEndpoint[];
}

/** One model exposed by a custom channel. */
export interface CustomChannelModel {
  /** Model ID used by clients and the model router. */
  id: string;
  name: string;
  /** Upstream model ID; falls back to `id` when empty. */
  apiId: string;
}

/** One request-header override rule of a custom channel. */
export interface CustomHeaderOverride {
  op: 'set' | 'delete' | 'rename' | 'copy';
  name: string;
  value: string;
  from: string;
  to: string;
}

/** Request-body override operations supported by the gateway. */
export type CustomBodyOverrideOp =
  | 'set'
  | 'set_if_absent'
  | 'delete'
  | 'rename'
  | 'copy'
  | 'array_append'
  | 'array_prepend'
  | 'array_insert'
  | 'array_remove';

/** Selector one `array_remove` rule matches before removing an entry. */
export interface CustomBodyOverrideMatch {
  path: string;
  eq: string;
}

/** One request-body override rule of a custom channel. */
export interface CustomBodyOverride {
  op: CustomBodyOverrideOp;
  path: string;
  value?: unknown;
  from: string;
  to: string;
  index?: number;
  match?: CustomBodyOverrideMatch;
}

/** One reasoning-effort translation rule. */
export interface ReasoningEffortMappingRule {
  from: string;
  to: string;
}

/** Protocol-normalization switches applied before a request reaches upstream. */
export interface CustomTransformOptions {
  forceArrayInstructions: boolean;
  forceArrayInputs: boolean;
  forceArrayStop: boolean;
  replaceDeveloperRoleWithSystem: boolean;
  reasoningEffortMapping: ReasoningEffortMappingRule[];
}

/** Alias used by the plugin channel override/transform contract. */
export type CustomChannelTransformOptions = CustomTransformOptions;

/** One custom channel as stored by the backend. */
export interface CustomChannelView {
  id: string;
  name: string;
  protocol: CustomChannelProtocol;
  baseUrl: string;
  hasApiKey: boolean;
  apiKeyPreview: string;
  /** Number of API keys stored for this channel. */
  keyCount: number;
  /** Masked previews of every stored key, in scheduling order. */
  apiKeyPreviews: string[];
  /** Plaintext keys, returned only to the desktop UI for editing. */
  apiKeys: string[];
  /** Keys excluded from scheduling but kept for later re-enabling. */
  disabledApiKeys: string[];
  headerOverrides: CustomHeaderOverride[];
  bodyOverrides: CustomBodyOverride[];
  transformOptions: CustomTransformOptions;
  /** Per-protocol base URL / path overrides; the backend returns an array. */
  endpoints?: CustomChannelEndpointOverride[];
  /** Per-model protocol allowlists. */
  modelProtocols?: CustomChannelModelProtocol[];
  /** How requests pick a key when several are stored. */
  keyStrategy: ChannelScheduleStrategy;
  models: CustomChannelModel[];
  /** Whether the host refreshes the model list from upstream in the background. */
  autoSyncModels: boolean;
  /** Regex that filters upstream models during auto-sync; empty syncs all. */
  autoSyncModelPattern: string;
  /** When the last automatic sync ran, when the host records it. */
  lastAutoSyncAt?: string | null;
  enabled: boolean;
  remark: string;
  /** Free-form channel tags used for filtering and downstream search. */
  tags: string[];
  /** Channel-level proxy override; missing/inherit falls back to the global proxy. */
  proxy?: ProxySelection | null;
  /** Channel-level rate limit configuration; missing/null disables limiting. */
  rateLimit?: ChannelRateLimitConfig | null;
  /** Sanitized usage-query config; absent when the channel has none. */
  usageQuery?: CustomChannelUsageQueryView | null;
  referencedRouteCount: number;
  createdAt: string;
  updatedAt: string;
}

/** Declarative request definition for the `"path"` usage-query mode. */
export interface CustomChannelUsagePathConfig {
  url: string;
  method: string;
  headers: Record<string, string>;
  body?: string | null;
  extractExpr: string;
}

/** Sanitized usage-query config returned to the desktop UI. */
export interface CustomChannelUsageQueryView {
  enabled: boolean;
  /** `"builtin"` or `"path"`. */
  mode: string;
  templateId: string;
  baseUrl?: string | null;
  hasOverrideApiKey: boolean;
  overrideApiKeyPreview: string;
  hasAccessToken: boolean;
  accessTokenPreview: string;
  userId?: string | null;
  pathConfig?: CustomChannelUsagePathConfig | null;
  timeoutSecs: number;
  autoRefreshMinutes: number;
}

/**
 * PATCH payload for a custom channel's usage query. Omitted secret fields keep
 * the stored value, while `""` clears it.
 */
export interface CustomChannelUsageConfigPatchInput {
  enabled?: boolean;
  mode?: string;
  templateId?: string;
  baseUrl?: string;
  /** Omit to keep, `""` to clear, otherwise replace. */
  apiKey?: string;
  /** Omit to keep, `""` to clear, otherwise replace. */
  accessToken?: string;
  userId?: string;
  pathConfig?: CustomChannelUsagePathConfig;
  timeoutSecs?: number;
  autoRefreshMinutes?: number;
}

export interface SaveCustomChannelUsageConfigInput
  extends CustomChannelUsageConfigPatchInput {
  channelId: string;
}

export interface RefreshCustomChannelUsageInput {
  channelId: string;
  /** Refresh one key/account snapshot; omit to refresh every active key. */
  keyRef?: string | null;
}

export interface TestCustomChannelUsageInput {
  channelId: string;
  config?: CustomChannelUsageConfigPatchInput;
  keyRef?: string | null;
  /** Plaintext key override used only for this test request. */
  apiKey?: string | null;
}

export interface DetectCustomChannelUsageInput {
  channelId: string;
  baseUrl?: string | null;
  apiKey?: string | null;
}

/** One built-in usage adapter template available for `"builtin"` mode. */
export interface BuiltinUsageTemplateMeta {
  id: string;
  /** `"balance"`, `"plan"` or `"relay"`. */
  category: string;
  label: string;
  zhLabel: string;
  description: string;
  zhDescription: string;
  accountScope: boolean;
  requiresAccessToken: boolean;
  requiresUserId: boolean;
  defaultHosts: string[];
}

/** One normalized quota row returned by any usage adapter. */
export interface ChannelQuotaItem {
  /** `"balance"`, `"window"` or `"text"`. */
  kind: string;
  label?: string | null;
  remaining?: number | null;
  used?: number | null;
  total?: number | null;
  unit?: string | null;
  percent?: number | null;
  resetsAt?: string | null;
  display?: string | null;
  isValid?: boolean | null;
  invalidMessage?: string | null;
  extra?: string | null;
}

/** Cached quota snapshot for one API key or the channel account. */
export interface ChannelKeyQuotaSnapshot {
  /** `sha256(key)[..16]`, or `"__account__"` for account-level snapshots. */
  keyRef: string;
  keyPreview: string;
  /** `"builtin"`, `"path"` or `"plugin"`. */
  source: string;
  sourcePluginId?: string | null;
  plan?: string | null;
  items: ChannelQuotaItem[];
  ok: boolean;
  stale: boolean;
  error?: string | null;
  updatedAt?: string | null;
  lastAttemptAt: string;
}

/** Cached quota snapshots for one custom channel. */
export interface ChannelQuotaRecord {
  channelId: string;
  accountScope: boolean;
  entries: ChannelKeyQuotaSnapshot[];
  updatedAt: string;
}

/** Result of running an unsaved usage-query draft once. */
export interface CustomChannelUsageTestResult {
  ok: boolean;
  mode: string;
  templateId: string;
  keyRef: string;
  keyPreview: string;
  accountScope: boolean;
  plan?: string | null;
  items: ChannelQuotaItem[];
  error?: string | null;
  rawStatus?: number | null;
  /** Redacted, size-limited raw upstream response captured for the test. */
  rawResponse?: string | null;
  origin?: string | null;
  durationMs: number;
}

/** Sanitized preview returned by a successful relay-template probe. */
export interface DetectUsagePreview {
  ok: boolean;
  plan?: string | null;
  items: ChannelQuotaItem[];
  error?: string | null;
  rawResponse?: string | null;
  origin?: string | null;
}

/** Result of auto-detecting a built-in usage template. */
export interface DetectUsageTemplateResult {
  matched: boolean;
  templateId?: string | null;
  /** `official_host`, `local_host_skipped`, `no_api_key`, `invalid_base_url`,
   *  `probe_sub2api`, `probe_newapi_token`, `not_detected` or `client_error`. */
  reason: string;
  template?: BuiltinUsageTemplateMeta | null;
  baseUrl?: string | null;
  origin?: string | null;
  preview?: DetectUsagePreview | null;
}

/** Sanitized quota snapshots merged for extension pages. */
export interface ChannelQuotasBridgeResult {
  pluginAccounts: PluginAccountSummary[];
  customChannels: ChannelQuotaRecord[];
}

/** Payload a plugin reports through `channels.reportQuota`. */
export interface PluginChannelQuotaReportInput {
  accountScope?: boolean;
  keyRef?: string;
  keyPreview?: string;
  plan?: string | null;
  items?: ChannelQuotaItem[];
  ok?: boolean;
  error?: string | null;
}

export interface CustomChannelCreateInput {
  name: string;
  protocol: CustomChannelProtocol;
  baseUrl: string;
  apiKey: string;
  models?: CustomChannelModel[];
  enabled?: boolean;
  remark?: string;
  tags?: string[];
  keyStrategy?: ChannelScheduleStrategy;
  headerOverrides?: CustomHeaderOverride[];
  bodyOverrides?: CustomBodyOverride[];
  transformOptions?: CustomTransformOptions;
  /** Per-protocol base URL / path overrides. */
  endpoints?: CustomChannelEndpointOverride[];
  /** Per-model protocol allowlists. */
  modelProtocols?: CustomChannelModelProtocol[];
  /** Persisted auto-sync switch. */
  autoSyncModels?: boolean;
  /** Persisted auto-sync regex filter. */
  autoSyncModelPattern?: string;
  /** Channel-level proxy override; inherit falls back to the global proxy. */
  proxy?: ProxySelection | null;
  /** Optional initial rate limit configuration. */
  rateLimit?: ChannelRateLimitConfig | null;
}

export interface CustomChannelUpdateInput {
  id: string;
  name?: string;
  protocol?: CustomChannelProtocol;
  baseUrl?: string;
  apiKey?: string;
  apiKeys?: string[];
  disabledApiKeys?: string[];
  models?: CustomChannelModel[];
  enabled?: boolean;
  remark?: string;
  tags?: string[];
  keyStrategy?: ChannelScheduleStrategy;
  headerOverrides?: CustomHeaderOverride[];
  bodyOverrides?: CustomBodyOverride[];
  transformOptions?: CustomTransformOptions;
  endpoints?: CustomChannelEndpointOverride[];
  modelProtocols?: CustomChannelModelProtocol[];
  autoSyncModels?: boolean;
  autoSyncModelPattern?: string;
  /** Channel-level proxy override; inherit falls back to the global proxy. */
  proxy?: ProxySelection | null;
  /**
   * Rate limit configuration. Omitted keeps the stored value; an all-empty
   * configuration clears it (the backend normalizes zero/null limits to `None`).
   */
  rateLimit?: ChannelRateLimitConfig | null;
}

export interface DeleteCustomChannelResult {
  id: string;
  referencedRouteCount: number;
}

export interface FetchCustomChannelModelsInput {
  id?: string;
  baseUrl?: string;
  protocol?: CustomChannelProtocol;
  apiKey?: string;
}

/** One merge of upstream models into a channel's supported list. */
export interface SyncCustomChannelModelsInput {
  id?: string;
  protocol?: CustomChannelProtocol;
  baseUrl?: string;
  apiKey?: string;
  /** Regex filter applied to the upstream list; empty accepts every model. */
  pattern?: string;
  /** Current draft models; manual entries are never removed. */
  existingModels?: CustomChannelModel[];
  /** `true` persists the result; the editors preview with `false`. */
  persist?: boolean;
}

export interface CustomChannelSyncModelsResult {
  fetchedCount: number;
  matchedCount: number;
  addedCount: number;
  models: CustomChannelModel[];
  channel?: CustomChannelView | null;
}

export interface TestCustomChannelModelInput {
  id?: string;
  baseUrl?: string;
  protocol?: CustomChannelProtocol;
  apiKey?: string;
  modelId: string;
  apiId?: string;
}

export interface CustomChannelModelTestResult {
  modelId: string;
  success: boolean;
  latencyMs?: number;
  error?: string;
}

export interface TestPluginProviderModelInput {
  providerId: string;
  pluginSpec?: string;
  modelId: string;
  prompt?: string;
  timeoutSecs?: number;
}

export interface PluginProviderModelTestResult {
  modelId: string;
  success: boolean;
  statusCode?: number;
  latencyMs?: number;
  error?: string;
}

export interface CustomChannelFetchedModel {
  id: string;
  name?: string | null;
  ownedBy?: string | null;
  created?: number | null;
}

export interface CustomChannelFetchModelsResponse {
  models: CustomChannelFetchedModel[];
  total: number;
}

export const listCustomChannels = (): Promise<CustomChannelView[]> =>
  invoke<CustomChannelView[]>('plugins_list_custom_channels');

export const createCustomChannel = (
  input: CustomChannelCreateInput,
): Promise<CustomChannelView> =>
  invoke<CustomChannelView>('plugins_create_custom_channel', { input });

export const updateCustomChannel = (
  input: CustomChannelUpdateInput,
): Promise<CustomChannelView> =>
  invoke<CustomChannelView>('plugins_update_custom_channel', { input });

export const deleteCustomChannel = (id: string): Promise<DeleteCustomChannelResult> =>
  invoke<DeleteCustomChannelResult>('plugins_delete_custom_channel', { id });

export const fetchCustomChannelModels = (
  input: FetchCustomChannelModelsInput,
): Promise<CustomChannelFetchModelsResponse> =>
  invoke<CustomChannelFetchModelsResponse>('plugins_fetch_custom_channel_models', { input });

export const testCustomChannelModel = (
  input: TestCustomChannelModelInput,
): Promise<CustomChannelModelTestResult> =>
  invoke<CustomChannelModelTestResult>('plugins_test_custom_channel_model', { input });

export const testPluginProviderModel = (
  input: TestPluginProviderModelInput,
): Promise<PluginProviderModelTestResult> =>
  invoke<PluginProviderModelTestResult>('plugins_test_provider_model', { input });

export const syncCustomChannelModels = (
  input: SyncCustomChannelModelsInput,
): Promise<CustomChannelSyncModelsResult> =>
  invoke<CustomChannelSyncModelsResult>('plugins_sync_custom_channel_models', { input });

/** Probe which upstream protocols a custom channel (or a draft) supports. */
export const detectCustomChannelEndpoints = (
  input: DetectCustomChannelEndpointsInput,
): Promise<DetectCustomChannelEndpointsResult> =>
  invoke<DetectCustomChannelEndpointsResult>('plugins_detect_custom_channel_endpoints', { input });

// ---- custom channel usage / quota snapshots --------------------------------

export const listCustomChannelUsageTemplates = (): Promise<BuiltinUsageTemplateMeta[]> =>
  invoke<BuiltinUsageTemplateMeta[]>('plugins_list_custom_channel_usage_templates');

export const listCustomChannelQuotas = (): Promise<ChannelQuotaRecord[]> =>
  invoke<ChannelQuotaRecord[]>('plugins_list_custom_channel_quotas');

export const saveCustomChannelUsageConfig = (
  input: SaveCustomChannelUsageConfigInput,
): Promise<CustomChannelView> =>
  invoke<CustomChannelView>('plugins_save_custom_channel_usage_config', { input });

export const refreshCustomChannelUsage = (
  input: RefreshCustomChannelUsageInput,
): Promise<ChannelQuotaRecord> =>
  invoke<ChannelQuotaRecord>('plugins_refresh_custom_channel_usage', { input });

export const testCustomChannelUsage = (
  input: TestCustomChannelUsageInput,
): Promise<CustomChannelUsageTestResult> =>
  invoke<CustomChannelUsageTestResult>('plugins_test_custom_channel_usage', { input });

export const detectCustomChannelUsage = (
  input: DetectCustomChannelUsageInput,
): Promise<DetectUsageTemplateResult> =>
  invoke<DetectUsageTemplateResult>('plugins_detect_custom_channel_usage', { input });

/** Bridge command backing `channels.listQuotas` for extension pages. */
export const listPluginPageBridgeChannelQuotas = (
  pluginId: string,
): Promise<ChannelQuotasBridgeResult> =>
  invoke<ChannelQuotasBridgeResult>('plugins_page_bridge_channels_list_quotas', { pluginId });

/** Bridge command backing `channels.reportQuota` for extension pages. */
export const reportPluginPageBridgeChannelQuota = (
  pluginId: string,
  channelId: string,
  payload: PluginChannelQuotaReportInput | Record<string, unknown>,
): Promise<ChannelKeyQuotaSnapshot> =>
  invoke<ChannelKeyQuotaSnapshot>('plugins_page_bridge_channels_report_quota', {
    pluginId,
    channelId,
    payload,
  });

// ---- custom plugin pages ---------------------------------------------------

export const listPluginPages = (): Promise<RegisteredPluginPage[]> =>
  invoke<RegisteredPluginPage[]>('plugins_list_pages');

export const openPluginPage = (
  pluginId: string,
  pageId?: string,
): Promise<PluginPageSession> =>
  invoke<PluginPageSession>('plugins_open_page', { pluginId, pageId });

/** Release the host-side token a page session holds. */
export const closePluginPage = (pluginId: string, pageId: string): Promise<void> =>
  invoke<void>('plugins_close_page', { pluginId, pageId });

/** Ask the host to deliver a desktop notification for one plugin page. */
export const sendPluginPageNotification = (
  pluginId: string,
  title?: string,
  body?: string,
  data?: Record<string, unknown>,
): Promise<PluginNotifySendResult> =>
  invoke<PluginNotifySendResult>('plugins_page_bridge_notify_send', {
    pluginId,
    title,
    body,
    data,
  });

/** Read one plugin's page sandbox / external-resource policy. */
export const getPluginPagePolicy = (pluginId: string): Promise<PluginPagePolicyView> =>
  invoke<PluginPagePolicyView>('plugins_get_page_policy', { pluginId });

/** Patch one plugin's page sandbox / external-resource policy. */
export const savePluginPagePolicy = (
  pluginId: string,
  patch: PluginPagePolicyPatch,
): Promise<PluginPagePolicyView> =>
  invoke<PluginPagePolicyView>('plugins_save_page_policy', { pluginId, patch });

// ---- extension tabs, grants, fs/sqlite/net and native webviews --------------

/** Every custom top-bar tab of an enabled plugin. */
export const listPluginTabs = (): Promise<RegisteredPluginTab[]> =>
  invoke<RegisteredPluginTab[]>('plugins_list_tabs');

export const openPluginTab = (
  pluginId: string,
  tabId: string,
): Promise<PluginPageSession> =>
  invoke<PluginPageSession>('plugins_open_tab', { pluginId, tabId });

/** Release the host-side token a tab session holds. */
export const closePluginTab = (pluginId: string, tabId: string): Promise<void> =>
  invoke<void>('plugins_close_tab', { pluginId, tabId });

export const listPluginExtensionGrants = (
  pluginId: string,
): Promise<ExtensionFsGrant[]> =>
  invoke<ExtensionFsGrant[]>('plugins_extension_list_grants', { pluginId });

export const listPluginDeclaredFsRoots = (
  pluginId: string,
): Promise<DeclaredFsRootStatus[]> =>
  invoke<DeclaredFsRootStatus[]>('plugins_extension_list_declared_roots', { pluginId });

export const approvePluginDeclaredFsRoot = (
  pluginId: string,
  declaredId: string,
): Promise<ExtensionFsGrant> =>
  invoke<ExtensionFsGrant>('plugins_extension_approve_declared_root', {
    pluginId,
    declaredId,
  });

export const registerPluginPickedFsGrant = (params: {
  pluginId: string;
  path: string;
  kind: string;
  mode: string;
  label?: string | null;
}): Promise<ExtensionFsGrant> =>
  invoke<ExtensionFsGrant>('plugins_extension_register_picked_grant', {
    pluginId: params.pluginId,
    path: params.path,
    kind: params.kind,
    mode: params.mode,
    label: params.label ?? null,
  });

export const revokePluginExtensionGrant = (
  pluginId: string,
  grantId: string,
): Promise<boolean> =>
  invoke<boolean>('plugins_extension_revoke_grant', { pluginId, grantId });

export const preparePluginExtensionProcess = (
  pluginId: string,
  request: ExtensionProcessPrepareInput,
): Promise<PreparedProcessRequest> =>
  invoke<PreparedProcessRequest>('plugins_extension_process_prepare', {
    pluginId,
    request,
  });

export const confirmPluginExtensionProcess = (
  pluginId: string,
  approvalToken: string,
  remember: boolean,
): Promise<ExtensionProcessRunResult> =>
  invoke<ExtensionProcessRunResult>('plugins_extension_process_confirm', {
    pluginId,
    approvalToken,
    remember,
  });

export const cancelPluginExtensionProcess = (
  pluginId: string,
  approvalToken: string,
): Promise<boolean> =>
  invoke<boolean>('plugins_extension_process_cancel', { pluginId, approvalToken });

export const listPluginExtensionProcessGrants = (
  pluginId: string,
): Promise<ExtensionProcessGrant[]> =>
  invoke<ExtensionProcessGrant[]>('plugins_extension_process_list_grants', { pluginId });

export const revokePluginExtensionProcessGrant = (
  pluginId: string,
  grantId: string,
): Promise<boolean> =>
  invoke<boolean>('plugins_extension_process_revoke_grant', { pluginId, grantId });

export const invokePluginExtensionFs = (
  pluginId: string,
  request: ExtensionFsRequest,
): Promise<unknown> =>
  invoke<unknown>('plugins_extension_fs_op', { pluginId, request });

export const invokePluginExtensionSqlite = (
  pluginId: string,
  request: ExtensionSqliteRequest,
): Promise<unknown> =>
  invoke<unknown>('plugins_extension_sqlite_op', { pluginId, request });

export const invokePluginExtensionNetFetch = (
  pluginId: string,
  request: ExtensionNetRequest,
): Promise<unknown> =>
  invoke<unknown>('plugins_extension_net_fetch', { pluginId, request });

export const mountPluginExtensionWebview = (
  params: MountPluginExtensionWebviewInput,
): Promise<void> =>
  invoke<void>('plugins_extension_webview_mount', {
    pluginId: params.pluginId,
    slotId: params.slotId,
    url: params.url,
    profile: params.profile ?? null,
    bounds: params.bounds,
    visible: params.visible ?? true,
  });

export const setPluginExtensionWebviewBounds = (
  params: PluginExtensionWebviewBoundsInput,
): Promise<void> =>
  invoke<void>('plugins_extension_webview_set_bounds', {
    pluginId: params.pluginId,
    slotId: params.slotId,
    bounds: params.bounds,
  });

export const setPluginExtensionWebviewVisible = (
  params: PluginExtensionWebviewVisibleInput,
): Promise<void> =>
  invoke<void>('plugins_extension_webview_set_visible', {
    pluginId: params.pluginId,
    slotId: params.slotId,
    visible: params.visible,
  });

export const navigatePluginExtensionWebview = (
  params: PluginExtensionWebviewNavigateInput,
): Promise<void> =>
  invoke<void>('plugins_extension_webview_navigate', {
    pluginId: params.pluginId,
    slotId: params.slotId,
    url: params.url,
  });

export const reloadPluginExtensionWebview = (params: {
  pluginId: string;
  slotId: string;
}): Promise<void> =>
  invoke<void>('plugins_extension_webview_reload', {
    pluginId: params.pluginId,
    slotId: params.slotId,
  });

export const destroyPluginExtensionWebview = (
  pluginId: string,
  slotId: string,
): Promise<void> =>
  invoke<void>('plugins_extension_webview_destroy', { pluginId, slotId });

export const openPluginExtensionWebviewWindow = (
  params: PluginExtensionWebviewOpenWindowInput,
): Promise<void> =>
  invoke<void>('plugins_extension_webview_open_window', {
    pluginId: params.pluginId,
    slotId: params.slotId,
    url: params.url,
    title: params.title ?? null,
    profile: params.profile ?? null,
    width: params.width ?? null,
    height: params.height ?? null,
  });

export const destroyPluginExtensionWebviewsForPlugin = (
  pluginId: string,
): Promise<void> =>
  invoke<void>('plugins_extension_webview_destroy_for_plugin', { pluginId });

/** Replace one plugin's runtime tray menu (requires `tray:menu`). */
export const setPluginExtensionTrayItems = (
  pluginId: string,
  items: PluginTrayMenuItem[],
): Promise<ExtensionTrayItemsSnapshot> =>
  invoke<ExtensionTrayItemsSnapshot>('plugins_extension_tray_set_items', {
    pluginId,
    items,
  });

/** Drop the runtime override so the static manifest is effective again. */
export const clearPluginExtensionTrayItems = (pluginId: string): Promise<void> =>
  invoke<void>('plugins_extension_tray_clear_items', { pluginId });

/** The tray menu one plugin currently shows. */
export const getPluginExtensionTrayItems = (
  pluginId: string,
): Promise<ExtensionTrayItemsSnapshot> =>
  invoke<ExtensionTrayItemsSnapshot>('plugins_extension_tray_get_items', { pluginId });

/** Run one tray item as if the user clicked it. */
export const triggerPluginExtensionTrayItem = (
  pluginId: string,
  itemId: string,
): Promise<void> =>
  invoke<void>('plugins_extension_tray_trigger_item', { pluginId, itemId });

// ---- plugin actions and inline panels --------------------------------------

export const listPluginActions = (): Promise<RegisteredPluginAction[]> =>
  invoke<RegisteredPluginAction[]>('plugins_list_actions');

export const listPluginPanels = (): Promise<RegisteredPluginPanel[]> =>
  invoke<RegisteredPluginPanel[]>('plugins_list_panels');

export const openPluginPanel = (
  pluginId: string,
  panelId: string,
): Promise<PluginPageSession> =>
  invoke<PluginPageSession>('plugins_open_panel', { pluginId, panelId });

/** Release the host-side token a panel session holds. */
export const closePluginPanel = (pluginId: string, panelId: string): Promise<void> =>
  invoke<void>('plugins_close_panel', { pluginId, panelId });

/** Counters for the async `magpie.hooks` gateway hooks that have run. */
export const getPluginGatewayHookStates = (): Promise<GatewayHookStateDto[]> =>
  invoke<GatewayHookStateDto[]>('plugins_gateway_hook_states');

/** One read a page's package declared, performed by the Rust host. */
export const readPluginPageBridge = (
  pluginId: string,
  scope: string,
  params?: Record<string, unknown>,
): Promise<unknown> =>
  invoke<unknown>('plugins_page_bridge_read', { pluginId, scope, params });

/** Persist a page's option changes; answers with the stored options. */
export const setPluginPageBridgeOptions = (
  pluginId: string,
  options: Record<string, unknown>,
): Promise<Record<string, unknown>> =>
  invoke<Record<string, unknown>>('plugins_page_bridge_set_options', { pluginId, options });

export const copyPluginPageImage = (dataBase64: string): Promise<void> =>
  invoke<void>('plugins_page_bridge_copy_image', { dataBase64 });

export const savePluginPageImage = (
  dataBase64: string,
  filename?: string,
): Promise<string> =>
  invoke<string>('plugins_page_bridge_save_image', { dataBase64, filename });

export type PluginPageKvOp = 'get' | 'set' | 'delete' | 'list' | 'clear';

export interface PluginPageKvInput {
  pluginId: string;
  op: PluginPageKvOp;
  key?: string;
  value?: unknown;
  prefix?: string;
}

export type PluginPageFilesOp =
  | 'readText'
  | 'writeText'
  | 'readBytes'
  | 'writeBytes'
  | 'list'
  | 'stat'
  | 'delete';

export interface PluginPageFilesInput {
  pluginId: string;
  op: PluginPageFilesOp;
  path?: string;
  content?: string;
}

/** One lightweight key/value call for a plugin page (permission checked in Rust). */
export const invokePluginPageKv = (input: PluginPageKvInput): Promise<unknown> =>
  invoke<unknown>('plugins_page_bridge_kv', { ...input });

// ---- prompt personas -------------------------------------------------------

/** Built-in GitHub repository the persona importer falls back to. */
export const DEFAULT_PERSONA_GITHUB_REPO = 'ZiChuanLan/some-magic';

/** What a persona does with the host system prompt. */
export type PersonaMode = 'replace' | 'strict' | 'append' | 'off';

/** Where `append` puts the persona relative to the host prompt. */
export type PersonaAppendPosition = 'prepend' | 'append';

/** Which gateway targets a persona applies to. */
export type PersonaScopeMode = 'all' | 'include' | 'exclude';

/**
 * Where the active persona takes effect.
 *
 * `gateway_only` rewrites proxied traffic at runtime and never touches CLI
 * files; `gateway_and_prompts` additionally mirrors the persona into the
 * selected CLIs' global prompt presets.
 */
export type PersonaApplyTarget = 'gateway_only' | 'gateway_and_prompts';

/** One user-editable system prompt. */
export interface PersonaRecord {
  id: string;
  name: string;
  description: string;
  body: string;
  /** `manual` | `builtin` | `file` | `agent_purge` | `github:<owner>/<repo>`. */
  source: string;
  sortOrder?: number | null;
  /**
   * Tool globs this persona matches; empty or `['*']` means any tool.
   *
   * Only specific globs (not `*`) opt into match-based automatic activation;
   * otherwise the active persona applies.
   */
  harness?: string[];
  /** Model globs this persona matches; empty or `['*']` means any model. */
  model?: string[];
  /** Unknown frontmatter keys, stored verbatim and never dropped on save. */
  extraMeta?: Record<string, unknown> | null;
  createdAt: string;
  updatedAt: string;
}

/** Per-tool persona and mode overrides keyed by gateway target key. */
export interface PersonaTargetOverride {
  personaId?: string | null;
  mode?: PersonaMode | null;
}

export interface PersonaSettings {
  enabled: boolean;
  activePersonaId?: string | null;
  defaultMode: PersonaMode;
  appendPosition: PersonaAppendPosition;
  scopeMode: PersonaScopeMode;
  scopeTargets: string[];
  /** Skip Claude Code / Codex subagent requests. */
  skipSubagents: boolean;
  /** Show the persona quick switcher in the system tray menu. */
  showInTray: boolean;
  overrides: Record<string, PersonaTargetOverride>;
  /** Runtime-only gateway rewrite, or also sync CLI global prompt presets. */
  applyTarget: PersonaApplyTarget;
  /** CLI keys whose global prompt presets follow the active persona. */
  syncPromptClis: string[];
  /** Optional `https://gh-proxy.com/...` style mirror; empty means direct. */
  githubMirror: string;
  updatedAt: string;
}

export type PersonaImportKind = 'markdown' | 'local_dir' | 'agent_purge' | 'github';

/** One persona import request; fields unused by `kind` are ignored. */
export interface PersonaImportInput {
  kind: PersonaImportKind;
  id?: string | null;
  name?: string | null;
  description?: string | null;
  rawMarkdown?: string;
  dirPath?: string;
  source?: string;
  overwrite?: boolean;
  /** `''` explicitly clears the stored mirror; omit to keep it. */
  mirror?: string | null;
  /** `true` explicitly clears the stored mirror when no new mirror is sent. */
  clearMirror?: boolean;
}

export interface PersonaImportEntry {
  id: string;
  name: string;
  /** `created` | `updated`. */
  action: string;
}

export interface PersonaImportSkip {
  file?: string | null;
  reason: string;
  id?: string | null;
  name?: string | null;
}

export interface PersonaImportError {
  file?: string | null;
  error: string;
}

export interface PersonaImportResult {
  imported: PersonaImportEntry[];
  skipped: PersonaImportSkip[];
  errors: PersonaImportError[];
  total: number;
}

/** Whether the local agent-purge persona directory exists. */
export interface AgentPurgeDetection {
  exists: boolean;
  path: string;
  count: number;
}

/** One CLI whose native prompt presets can receive a persona push. */
export interface PersonaPromptTarget {
  key: string;
  displayName: string;
  /** `builtin` | `agent`. */
  kind: string;
  /** Global prompt file the CLI actually reads, e.g. `~/.claude/CLAUDE.md`. */
  targetFile?: string;
  /** Prompt layer of the target file: `system` | `rules` | `user_context`. */
  layer?: 'system' | 'rules' | 'user_context' | string;
  /** Hard character cap of the target file; `null`/absent means unbounded. */
  maxChars?: number | null;
  /** Free-form note the backend attaches to the target. */
  note?: string;
}

/** Emitted when the automatic CLI prompt sync fails for some targets. */
export interface PersonaSyncWarningPayload {
  failed: PersonaPushCliResult[];
}

export interface PersonaPushCliResult {
  cliKey: string;
  displayName: string;
  success: boolean;
  /** `created` | `updated` | `failed`. */
  action: string;
  message: string;
}

/** One gateway target the persona engine can scope or override. */
export interface PersonaGatewayTarget {
  key: string;
  displayName: string;
  /** `cli` | `agent` | `plugin`. */
  kind: string;
  takenOver: boolean;
}

export interface PersonaPreviewInput {
  /** `anthropic` | `openai_chat` | `openai_responses` | `gemini`. */
  protocol: string;
  sampleBody: unknown;
  personaId?: string | null;
  body?: string | null;
  mode?: PersonaMode | null;
  appendPosition?: PersonaAppendPosition | null;
}

export interface PersonaPreviewResult {
  beforeBody: unknown;
  afterBody: unknown;
  changed: boolean;
  beforeChars: number;
  afterChars: number;
}

export const listPersonas = (): Promise<PersonaRecord[]> =>
  invoke<PersonaRecord[]>('plugins_persona_list');

export const getPersona = (id: string): Promise<PersonaRecord | null> =>
  invoke<PersonaRecord | null>('plugins_persona_get', { id });

/**
 * Create or update one persona.
 *
 * New personas must pass `allowOverwrite: false` so the backend rejects a
 * duplicate id instead of silently replacing it; edits pass `true`.
 */
export const upsertPersona = (
  input: PersonaRecord,
  allowOverwrite = false,
): Promise<PersonaRecord> =>
  invoke<PersonaRecord>('plugins_persona_upsert', { input, allowOverwrite });

export const deletePersona = (id: string): Promise<void> =>
  invoke<void>('plugins_persona_delete', { id });

export const deletePersonasBatch = (ids: string[]): Promise<number> =>
  invoke<number>('plugins_persona_delete_batch', { ids });

export const reorderPersonas = (ids: string[]): Promise<PersonaRecord[]> =>
  invoke<PersonaRecord[]>('plugins_persona_reorder', { ids });

export const getPersonaSettings = (): Promise<PersonaSettings> =>
  invoke<PersonaSettings>('plugins_persona_get_settings');

/**
 * Patch semantics: fields omitted from `settings` keep their stored value, so
 * UI actions must send only the fields they change (avoids clobbering
 * concurrent updates from the tray or another window).
 */
export const savePersonaSettings = (
  settings: Partial<PersonaSettings>,
): Promise<PersonaSettings> =>
  invoke<PersonaSettings>('plugins_persona_save_settings', { settings });

export const previewPersonaRewrite = (
  input: PersonaPreviewInput,
): Promise<PersonaPreviewResult> =>
  invoke<PersonaPreviewResult>('plugins_persona_preview', { input });

export const detectAgentPurgePersonas = (): Promise<AgentPurgeDetection> =>
  invoke<AgentPurgeDetection>('plugins_persona_detect_agent_purge');

export const importPersonas = (input: PersonaImportInput): Promise<PersonaImportResult> =>
  invoke<PersonaImportResult>('plugins_persona_import', { input });

export const listPersonaGatewayTargets = (): Promise<PersonaGatewayTarget[]> =>
  invoke<PersonaGatewayTarget[]>('plugins_persona_list_gateway_targets');

export const listPersonaPromptTargets = (): Promise<PersonaPromptTarget[]> =>
  invoke<PersonaPromptTarget[]>('plugins_persona_list_prompt_targets');

export const pushPersonaToClis = (
  personaId: string,
  cliKeys: string[],
): Promise<PersonaPushCliResult[]> =>
  invoke<PersonaPushCliResult[]>('plugins_persona_push_to_clis', { personaId, cliKeys });

/** One sandboxed file call for a plugin page (permission checked in Rust). */
export const invokePluginPageFiles = (input: PluginPageFilesInput): Promise<unknown> =>
  invoke<unknown>('plugins_page_bridge_files', { ...input });

// ---- scheduled-task extension ----------------------------------------------

export type PluginTaskRunner = 'sandbox' | 'host' | 'event';
export type PluginTaskSource = 'script' | 'manifest' | 'dynamic';

/** Cron (five fields, local timezone) or a fixed interval in minutes. */
export type PluginTaskSchedule =
  | { kind: 'cron'; expr: string; timezone?: string | null }
  | { kind: 'interval'; minutes: number };

export interface PluginTaskFieldOption {
  value: string;
  label: string;
}

export interface PluginTaskFieldCondition {
  key: string;
  equals: string;
}

/** One declarative form field of a task script. */
export interface PluginTaskFieldDef {
  key: string;
  label: string;
  type: string;
  placeholder?: string;
  description?: string;
  required?: boolean;
  /** Secret fields are encrypted at rest and returned as presence flags only. */
  secret?: boolean;
  group?: string;
  defaultValue?: unknown;
  min?: number | null;
  max?: number | null;
  unit?: string;
  options?: PluginTaskFieldOption[];
  when?: PluginTaskFieldCondition | null;
}

export interface PluginTaskActionDef {
  id: string;
  label: string;
  variant?: string;
  placement?: string;
  attachToField?: string | null;
  confirm?: string | null;
  cooldownSeconds?: number | null;
}

export interface PluginTaskStatusFieldDef {
  key: string;
  label: string;
}

/** Declarative contract for a task's persistent built-in browser session. */
export interface PluginTaskBrowserCaptureConfig {
  /** Form field key holding the target site base URL (default `baseUrl`). */
  urlField: string;
  /** Relative path opened in the built-in browser (default `/console`). */
  entryPath: string;
  /** `localStorage` keys captured from the target origin. */
  localStorageKeys: string[];
  /** Task action invoked automatically after the user closes the browser window. */
  onCaptureAction: string;
}

/** Status of one task's built-in browser session. */
export interface PluginTaskBrowserStatus {
  open: boolean;
  hasProfile: boolean;
  supported: boolean;
  url: string | null;
}

/** Capture mode requested from the task's built-in browser session. */
export type PluginTaskBrowserCaptureMode = 'status' | 'checkin' | 'cookie_only';

/** A local or imported single-file task script. */
export interface PluginTaskScript {
  id: string;
  name: string;
  description?: string;
  version?: string;
  enabled?: boolean;
  icon?: string;
  defaultSchedule?: PluginTaskSchedule;
  defaultTimeoutSecs?: number;
  domains?: string[];
  declaresNotify?: boolean;
  declaresCaptcha?: boolean;
  notifyAllowed?: boolean;
  fields?: PluginTaskFieldDef[];
  actions?: PluginTaskActionDef[];
  statusFields?: PluginTaskStatusFieldDef[];
  browserCapture?: PluginTaskBrowserCaptureConfig | null;
  scriptBody?: string;
  createdAt?: number;
  updatedAt?: number;
}

export interface PluginTaskFieldValues {
  [key: string]: unknown;
}

/** A persisted task instance; secrets are reduced to presence flags. */
export interface PluginTaskView {
  id: string;
  source: PluginTaskSource;
  runner: PluginTaskRunner;
  pluginId: string | null;
  pluginTaskId: string | null;
  scriptId: string | null;
  entry: string | null;
  tabId: string | null;
  name: string;
  description: string;
  schedule: PluginTaskSchedule;
  /** Random offset in minutes applied around the scheduled time; 0 disables jitter. */
  jitterMinutes?: number;
  /** Task-level proxy override; missing/inherit falls back to the app proxy. */
  proxySelection?: ProxySelection | null;
  timeoutSecs: number;
  enabled: boolean;
  notifyAllowed: boolean;
  /** Whether a failure alert is sent after retries are exhausted. */
  notifyOnFailure?: boolean;
  /** Maximum automatic retries for scheduled failures; `0` disables retries. */
  maxRetries?: number;
  /** Delay between automatic retries, in minutes. */
  retryDelayMinutes?: number;
  /** Consecutive failed runs since the last success. */
  consecutiveFailures?: number;
  domains: string[];
  values: Record<string, unknown>;
  savedSecrets: Record<string, boolean>;
  statusSummary: Record<string, string>;
  lastRunAt: number | null;
  nextRunAt: number | null;
  lastStatus: string | null;
  lastDurationMs: number | null;
  lastMessage: string | null;
  lastError: string | null;
  createdAt: number;
  updatedAt: number;
}

export interface PluginTaskUpsertInput {
  id?: string | null;
  source?: PluginTaskSource;
  runner?: PluginTaskRunner;
  pluginId?: string | null;
  pluginTaskId?: string | null;
  scriptId?: string | null;
  entry?: string | null;
  tabId?: string | null;
  name: string;
  description?: string;
  schedule?: PluginTaskSchedule;
  /** Random offset in minutes applied around the scheduled time; 0 disables jitter. */
  jitterMinutes?: number;
  /** Task-level proxy override; `inherit` restores app-proxy inheritance. */
  proxySelection?: ProxySelection | null;
  timeoutSecs?: number;
  enabled?: boolean;
  notifyAllowed?: boolean;
  notifyOnFailure?: boolean;
  maxRetries?: number;
  retryDelayMinutes?: number;
  domains?: string[];
  values?: Record<string, unknown>;
  secrets?: Record<string, string>;
  clearSecrets?: string[];
}

export interface PluginTaskPatchInput {
  name?: string;
  description?: string;
  schedule?: PluginTaskSchedule;
  /** Random offset in minutes applied around the scheduled time; 0 disables jitter. */
  jitterMinutes?: number;
  /** Task-level proxy override; `inherit` restores app-proxy inheritance. */
  proxySelection?: ProxySelection | null;
  timeoutSecs?: number;
  enabled?: boolean;
  notifyAllowed?: boolean;
  notifyOnFailure?: boolean;
  maxRetries?: number;
  retryDelayMinutes?: number;
  domains?: string[];
  values?: Record<string, unknown>;
  secrets?: Record<string, string>;
  clearSecrets?: string[];
}

/** One persisted execution trace. */
export interface PluginTaskRun {
  id: string;
  taskId: string;
  trigger: string;
  actionId?: string | null;
  startedAt: number;
  finishedAt: number;
  durationMs: number;
  status: string;
  level?: string | null;
  message?: string | null;
  error?: string | null;
  output?: string;
}

/** Uniform result every task runner returns. */
export interface PluginTaskOutcome {
  success: boolean;
  status: string;
  /** Optional on page-reported outcomes; the host fills the elapsed time. */
  durationMs?: number;
  output?: string;
  error?: string | null;
  message?: string | null;
  level?: string | null;
  qrText?: string | null;
  qrSvg?: string | null;
  imageDataUrl?: string | null;
  statusPatch?: Record<string, string> | null;
  patchForm?: Record<string, unknown> | null;
  storageDirty?: boolean;
  newStorage?: Record<string, string>;
}

export type PluginTaskNotifyChannelKind =
  | 'wecom'
  | 'dingtalk'
  | 'webhook'
  | 'telegram'
  | 'bark';

/** Message payload format for chat-style push channels. */
export type PluginTaskNotifyMessageFormat = 'markdown' | 'text';

/** One persisted push channel; secrets are never returned, only their presence. */
export interface PluginTaskNotifyChannel {
  id: string;
  kind: PluginTaskNotifyChannelKind;
  name: string;
  enabled: boolean;
  url: string;
  messageFormat?: PluginTaskNotifyMessageFormat;
  stripMarkdown?: boolean;
  hasSecret: boolean;
  hasHeaders: boolean;
  headerNames: string[];
  chatId: string;
  apiBase: string;
  hasBotToken: boolean;
  serverUrl: string;
  group: string;
  sound: string;
  hasDeviceKey: boolean;
}

export interface PluginTaskNotifyChannelPatch {
  id?: string;
  kind: PluginTaskNotifyChannelKind;
  name?: string;
  enabled?: boolean;
  url?: string;
  messageFormat?: PluginTaskNotifyMessageFormat;
  stripMarkdown?: boolean;
  secret?: string;
  clearSecret?: boolean;
  headers?: Record<string, string> | null;
  clearHeaders?: boolean;
  botToken?: string;
  clearBotToken?: boolean;
  chatId?: string;
  apiBase?: string;
  serverUrl?: string;
  deviceKey?: string;
  clearDeviceKey?: boolean;
  group?: string;
  sound?: string;
}

export interface PluginTaskNotifySettings {
  desktop: { enabled: boolean };
  channels: PluginTaskNotifyChannel[];
}

export interface PluginTaskNotifySettingsPatch {
  desktop?: { enabled?: boolean };
  channels?: PluginTaskNotifyChannelPatch[];
}

export interface PluginTaskScriptParseResult {
  script: PluginTaskScript;
  rawScript: string;
}

export interface PluginTaskScriptExportResult {
  filename: string;
  content: string;
}

export interface PluginTaskPreviewResult {
  outcome: PluginTaskOutcome;
  storage: Record<string, string>;
}

export interface PluginTaskRunResult {
  outcome: PluginTaskOutcome;
  task: PluginTaskView;
}

export interface PluginTaskCronPreview {
  valid: boolean;
  nextRuns: number[];
  error: string | null;
}

export interface PluginTaskNotifyTestResult {
  channel: string;
  ok: boolean;
  message: string | null;
}

/** One dynamic task a plugin page registers through `window.aiToolbox.tasks`. */
export interface BridgeTaskRegisterInput {
  pluginTaskId?: string | null;
  name: string;
  description?: string;
  runner?: PluginTaskRunner;
  entry?: string | null;
  tabId?: string | null;
  schedule?: PluginTaskSchedule;
  timeoutSecs?: number;
  enabled?: boolean;
  /** Omitted defaults to whether the plugin declares `tasks:notify`. */
  notifyAllowed?: boolean | null;
  domains?: string[];
  values?: Record<string, unknown>;
  secrets?: Record<string, string>;
}

// Scripts

export const listTaskScripts = (): Promise<PluginTaskScript[]> =>
  invoke<PluginTaskScript[]>('plugins_task_scripts_list');

export const getTaskScript = (id: string): Promise<PluginTaskScript | null> =>
  invoke<PluginTaskScript | null>('plugins_task_scripts_get', { id });

export const saveTaskScript = (script: PluginTaskScript): Promise<PluginTaskScript> =>
  invoke<PluginTaskScript>('plugins_task_scripts_save', { script });

export const patchTaskScript = (
  id: string,
  patch: { enabled?: boolean; notifyAllowed?: boolean },
): Promise<PluginTaskScript> =>
  invoke<PluginTaskScript>('plugins_task_scripts_patch', {
    id,
    enabled: patch.enabled ?? null,
    notifyAllowed: patch.notifyAllowed ?? null,
  });

export const deleteTaskScript = (id: string): Promise<void> =>
  invoke<void>('plugins_task_scripts_delete', { id });

export const parseTaskScript = (rawScript: string): Promise<PluginTaskScriptParseResult> =>
  invoke<PluginTaskScriptParseResult>('plugins_task_scripts_parse', { rawScript });

export const exportTaskScript = (id: string): Promise<PluginTaskScriptExportResult> =>
  invoke<PluginTaskScriptExportResult>('plugins_task_scripts_export', { id });

export const importTaskScript = (rawScript: string): Promise<PluginTaskScript> =>
  invoke<PluginTaskScript>('plugins_task_scripts_import', { rawScript });

export const previewTaskScript = (
  script: PluginTaskScript,
  actionId?: string | null,
  values?: Record<string, unknown> | null,
  storage?: Record<string, string> | null,
  sourceTaskId?: string | null,
): Promise<PluginTaskPreviewResult> =>
  invoke<PluginTaskPreviewResult>('plugins_task_scripts_preview', {
    script,
    actionId: actionId ?? null,
    values: values ?? null,
    storage: storage ?? null,
    sourceTaskId: sourceTaskId ?? null,
  });

// Task instances

export const listPluginTasks = (): Promise<PluginTaskView[]> =>
  invoke<PluginTaskView[]>('plugins_tasks_list');

export const getPluginTask = (id: string): Promise<PluginTaskView | null> =>
  invoke<PluginTaskView | null>('plugins_tasks_get', { id });

export const savePluginTask = (input: PluginTaskUpsertInput): Promise<PluginTaskView> =>
  invoke<PluginTaskView>('plugins_tasks_save', { input });

export const patchPluginTask = (
  id: string,
  patch: PluginTaskPatchInput,
): Promise<PluginTaskView> =>
  invoke<PluginTaskView>('plugins_tasks_patch', { id, patch });

/** Decrypt and return one saved task secret's plaintext for the desktop UI. */
export async function revealPluginTaskSecret(id: string, key: string): Promise<string | null> {
  return invoke<string | null>('plugins_tasks_reveal_secret', { id, key });
}

export const deletePluginTask = (id: string): Promise<void> =>
  invoke<void>('plugins_tasks_delete', { id });

export const duplicatePluginTask = (id: string): Promise<PluginTaskView> =>
  invoke<PluginTaskView>('plugins_tasks_duplicate', { id });

export const runPluginTask = (id: string): Promise<PluginTaskRunResult> =>
  invoke<PluginTaskRunResult>('plugins_tasks_run', { id });

export const stopPluginTask = (id: string): Promise<void> =>
  invoke<void>('plugins_tasks_stop', { id });

export const runPluginTaskAction = (
  id: string,
  actionId: string,
  draftValues?: Record<string, unknown> | null,
): Promise<PluginTaskRunResult> =>
  invoke<PluginTaskRunResult>('plugins_tasks_action', {
    id,
    actionId,
    draftValues: draftValues ?? null,
  });

export const listPluginTaskRuns = (
  id: string,
  limit?: number,
): Promise<PluginTaskRun[]> =>
  invoke<PluginTaskRun[]>('plugins_tasks_runs_list', { id, limit: limit ?? null });

export const clearPluginTaskRuns = (id: string): Promise<void> =>
  invoke<void>('plugins_tasks_runs_clear', { id });

export const previewPluginTaskCron = (
  expr: string,
  count?: number,
  timezone?: string | null,
): Promise<PluginTaskCronPreview> =>
  invoke<PluginTaskCronPreview>('plugins_tasks_preview_cron', {
    expr,
    count: count ?? null,
    timezone: timezone ?? null,
  });

// Task built-in browser session

export const openPluginTaskBrowser = (
  taskId: string,
  draftBaseUrl?: string | null,
  entryPath?: string | null,
  draftValues?: Record<string, unknown> | null,
  captureMode?: 'status' | 'cookie_only' | null,
): Promise<PluginTaskBrowserStatus> =>
  invoke<PluginTaskBrowserStatus>('plugins_tasks_browser_open', {
    taskId,
    draftBaseUrl: draftBaseUrl ?? null,
    entryPath: entryPath ?? null,
    draftValues: draftValues ?? null,
    captureMode: captureMode ?? null,
  });

export const capturePluginTaskBrowser = (
  taskId: string,
  mode?: PluginTaskBrowserCaptureMode | null,
  closeWindow?: boolean | null,
  draftValues?: Record<string, unknown> | null,
): Promise<PluginTaskRunResult> =>
  invoke<PluginTaskRunResult>('plugins_tasks_browser_capture', {
    taskId,
    mode: mode ?? null,
    closeWindow: closeWindow ?? null,
    draftValues: draftValues ?? null,
  });

export const closePluginTaskBrowser = (
  taskId: string,
  autoSync?: boolean | null,
): Promise<void> =>
  invoke<void>('plugins_tasks_browser_close', {
    taskId,
    autoSync: autoSync ?? null,
  });

export const clearPluginTaskBrowser = (taskId: string): Promise<void> =>
  invoke<void>('plugins_tasks_browser_clear', { taskId });

export const getPluginTaskBrowserStatus = (
  taskId: string,
): Promise<PluginTaskBrowserStatus> =>
  invoke<PluginTaskBrowserStatus>('plugins_tasks_browser_status', { taskId });

// Notification settings

export const getPluginTaskNotifySettings = (): Promise<PluginTaskNotifySettings> =>
  invoke<PluginTaskNotifySettings>('plugins_task_notify_get');

export const savePluginTaskNotifySettings = (
  patch: PluginTaskNotifySettingsPatch,
): Promise<PluginTaskNotifySettings> =>
  invoke<PluginTaskNotifySettings>('plugins_task_notify_save', { patch });

export const testPluginTaskNotifyChannel = (
  channel: string,
  channelId?: string | null,
  draftPatch?: PluginTaskNotifySettingsPatch | null,
): Promise<PluginTaskNotifyTestResult> =>
  invoke<PluginTaskNotifyTestResult>('plugins_task_notify_test', {
    channel,
    channelId: channelId ?? null,
    draftPatch: draftPatch ?? null,
  });

// Cloudflare auto-solve settings

export type PluginTaskCaptchaServicePreset = 'flaresolverr' | 'custom';
export type PluginTaskCaptchaHttpMethod = 'GET' | 'POST' | 'PUT' | 'PATCH' | 'DELETE' | 'HEAD';
export type PluginTaskCaptchaBodyType = 'none' | 'json' | 'form' | 'raw';

export interface PluginTaskCaptchaKeyValue {
  name: string;
  value: string;
}

export interface PluginTaskCaptchaRequestTemplate {
  method: PluginTaskCaptchaHttpMethod;
  url: string;
  headers: PluginTaskCaptchaKeyValue[];
  query: PluginTaskCaptchaKeyValue[];
  bodyType: PluginTaskCaptchaBodyType;
  body: string;
}

export interface PluginTaskCaptchaPollConfig {
  enabled: boolean;
  intervalMs: number;
  request: PluginTaskCaptchaRequestTemplate;
}

export interface PluginTaskCaptchaResultParseConfig {
  taskIdPaths: string[];
  statusPaths: string[];
  successStatusValues: string[];
  failureStatusValues: string[];
  errorFlagPaths: string[];
  successFlagPaths: string[];
  successFlagValues: string[];
  errorCodePaths: string[];
  errorMessagePaths: string[];
  tokenPaths: string[];
  userAgentPaths: string[];
  cookieValuePaths: string[];
  cookieNamePaths: string[];
  cookieDomainPaths: string[];
  cookiePathPaths: string[];
  cookieHttpOnlyPaths: string[];
  cookieSecurePaths: string[];
  proxyPaths: string[];
}

export interface PluginTaskCaptchaActionConfig {
  enabled: boolean;
  submit: PluginTaskCaptchaRequestTemplate;
  poll: PluginTaskCaptchaPollConfig;
  parse: PluginTaskCaptchaResultParseConfig;
}

export interface PluginTaskCaptchaProbeParseConfig {
  errorFlagPaths: string[];
  successFlagPaths: string[];
  successFlagValues: string[];
  errorCodePaths: string[];
  errorMessagePaths: string[];
  balancePaths: string[];
  quotaTotalPaths: string[];
  quotaUsedPaths: string[];
  dailyLimitPaths: string[];
  dailyUsedPaths: string[];
}

export interface PluginTaskCaptchaProbeConfig {
  enabled: boolean;
  request: PluginTaskCaptchaRequestTemplate;
  parse: PluginTaskCaptchaProbeParseConfig;
}

export interface PluginTaskCaptchaService {
  id: string;
  name: string;
  preset: PluginTaskCaptchaServicePreset;
  enabled: boolean;
  baseUrl: string;
  hasApiKey: boolean;
  timeoutSecs: number;
  turnstile: PluginTaskCaptchaActionConfig;
  cfClearance: PluginTaskCaptchaActionConfig;
  probe: PluginTaskCaptchaProbeConfig;
}

export interface PluginTaskCaptchaServicePatch {
  id?: string;
  name?: string;
  preset?: PluginTaskCaptchaServicePreset;
  enabled?: boolean;
  baseUrl?: string;
  apiKey?: string;
  clearApiKey?: boolean;
  timeoutSecs?: number;
  turnstile?: PluginTaskCaptchaActionConfig;
  cfClearance?: PluginTaskCaptchaActionConfig;
  probe?: PluginTaskCaptchaProbeConfig;
}

/** Balance summary returned by the solving service probe; all fields are optional. */
export interface PluginTaskCaptchaBalance {
  balance?: number | null;
  quotaTotal?: number | null;
  quotaUsed?: number | null;
  dailyLimit?: number | null;
  dailyUsed?: number | null;
}

export interface PluginTaskCaptchaTestResult {
  ok: boolean;
  probeSkipped?: boolean;
  serviceId?: string | null;
  errorCode?: string | null;
  message?: string | null;
  balance?: PluginTaskCaptchaBalance | null;
}

export interface PluginTaskCaptchaSettings {
  enabled: boolean;
  proxySelection: ProxySelection;
  services: PluginTaskCaptchaService[];
}

export interface PluginTaskCaptchaSettingsPatch {
  enabled?: boolean;
  proxySelection?: ProxySelection;
  services?: PluginTaskCaptchaServicePatch[];
}

export const getPluginTaskCaptchaSettings = (): Promise<PluginTaskCaptchaSettings> =>
  invoke<PluginTaskCaptchaSettings>('plugins_task_captcha_get');

export const savePluginTaskCaptchaSettings = (
  patch: PluginTaskCaptchaSettingsPatch,
): Promise<PluginTaskCaptchaSettings> =>
  invoke<PluginTaskCaptchaSettings>('plugins_task_captcha_save', { patch });

export const testPluginTaskCaptchaSettings = (
  serviceId?: string | null,
  draftPatch?: PluginTaskCaptchaSettingsPatch | null,
): Promise<PluginTaskCaptchaTestResult> =>
  invoke<PluginTaskCaptchaTestResult>('plugins_task_captcha_test', {
    serviceId: serviceId ?? null,
    draftPatch: draftPatch ?? null,
  });

// Bridge commands, used by the host frame in response to page requests.

export const listBridgePluginTasks = (pluginId: string): Promise<PluginTaskView[]> =>
  invoke<PluginTaskView[]>('plugins_bridge_tasks_list', { pluginId });

export const getBridgePluginTask = (
  pluginId: string,
  taskId: string,
): Promise<PluginTaskView | null> =>
  invoke<PluginTaskView | null>('plugins_bridge_tasks_get', { pluginId, taskId });

export const registerBridgePluginTask = (
  pluginId: string,
  spec: BridgeTaskRegisterInput,
): Promise<PluginTaskView> =>
  invoke<PluginTaskView>('plugins_bridge_tasks_register', { pluginId, spec });

export const updateBridgePluginTask = (
  pluginId: string,
  taskId: string,
  patch: PluginTaskPatchInput,
): Promise<PluginTaskView> =>
  invoke<PluginTaskView>('plugins_bridge_tasks_update', { pluginId, taskId, patch });

export const unregisterBridgePluginTask = (
  pluginId: string,
  taskId: string,
): Promise<void> =>
  invoke<void>('plugins_bridge_tasks_unregister', { pluginId, taskId });

export const runBridgePluginTask = (
  pluginId: string,
  taskId: string,
): Promise<PluginTaskRunResult> =>
  invoke<PluginTaskRunResult>('plugins_bridge_tasks_run', { pluginId, taskId });

export const stopBridgePluginTask = (
  pluginId: string,
  taskId: string,
): Promise<void> =>
  invoke<void>('plugins_bridge_tasks_stop', { pluginId, taskId });

export const listBridgePluginTaskRuns = (
  pluginId: string,
  taskId: string,
  limit?: number,
): Promise<PluginTaskRun[]> =>
  invoke<PluginTaskRun[]>('plugins_bridge_tasks_runs', {
    pluginId,
    taskId,
    limit: limit ?? null,
  });

export const completeBridgePluginTaskEvent = (
  pluginId: string,
  runId: string,
  outcome: PluginTaskOutcome,
): Promise<void> =>
  invoke<void>('plugins_bridge_tasks_complete_event', { pluginId, runId, outcome });

// ---- gateway dashboard widgets (`aiToolbox.gatewayWidgets`) ----------------

/** One gateway dashboard widget of an enabled plugin, ready for the host. */
export interface RegisteredPluginGatewayWidget {
  pluginId: string;
  pluginName: string;
  packageName: string;
  pluginVersion: string;
  pluginIcon: string;
  widgetId: string;
  title: string;
  titles: Record<string, string>;
  replaces: string[];
  defaultSpan: string;
  defaultHeight: number;
  permissions: string[];
}

export const listPluginGatewayWidgets = (): Promise<RegisteredPluginGatewayWidget[]> =>
  invoke<RegisteredPluginGatewayWidget[]>('plugins_list_gateway_widgets');

export const openPluginGatewayWidget = (
  pluginId: string,
  widgetId: string,
): Promise<PluginPageSession> =>
  invoke<PluginPageSession>('plugins_open_gateway_widget', { pluginId, widgetId });

/** Release the host-side token a gateway widget session holds. */
export const closePluginGatewayWidget = (
  pluginId: string,
  widgetId: string,
): Promise<void> =>
  invoke<void>('plugins_close_gateway_widget', { pluginId, widgetId });

/** Read-only gateway statistics bridge for dashboard widget pages. */
export const queryPluginPageBridgeGatewayStats = (
  pluginId: string,
  action: string,
  params?: Record<string, unknown> | null,
): Promise<unknown> =>
  invoke<unknown>('plugins_page_bridge_gateway_stats', {
    pluginId,
    action,
    params: params ?? null,
  });

// ---- web search & page fetch aggregation (Tools Center /plugins/tools) -----

/** Search aggregation modes shared by the router and each source. */
export type PluginSearchMode = 'fast' | 'balanced' | 'full';

/** One search/read source discovered from an installed plugin's hooks. */
export interface PluginSearchSourceView {
  sourceKey: string;
  pluginId: string;
  pluginName: string;
  searchId: string;
  name: string;
  description?: string | null;
  reads: boolean;
  /** Whether the source exports an `execute` hook; pure readers are `false`. */
  searches?: boolean;
  /** Whether this reader runs before ordinary readers for page fetches. */
  readPriority?: boolean;
  keyOptional: boolean;
  /**
   * Whether the API takes no key at all (`key: false`). Shares
   * `keyOptional`'s ready-without-a-key semantics; kept separately so the UI
   * can hide key and URL inputs and show a keyless badge.
   */
  noKey?: boolean;
  needUrl: boolean;
  keysUrl?: string | null;
  providerId?: string | null;
  enabled: boolean;
  fallbackOnly: boolean;
  order: number;
  timeoutSecs: number;
  modes: PluginSearchMode[];
}

/** Live listing the Tools Center shows in the web search tab. */
export interface PluginSearchListingView {
  sources: PluginSearchSourceView[];
  cacheEntries: number;
  endpointUrl: string;
  gatewayRunning: boolean;
  mcpServerId: string;
  mcpSynced: boolean;
}

/** Editable per-source section of the aggregation config. */
export interface PluginSearchSourceConfig {
  sourceKey: string;
  enabled: boolean;
  fallbackOnly: boolean;
  order: number;
  timeoutSecs: number;
  modes: PluginSearchMode[];
}

/** Global aggregation, cache and MCP output budget settings. */
export interface PluginSearchConfig {
  defaultMode: PluginSearchMode;
  defaultLimit: number;
  fastLimit: number;
  fastTimeoutSecs: number;
  cacheEnabled: boolean;
  cacheTtlSecs: number;
  cacheMaxEntries: number;
  mcpMaxResponseChars: number;
  mcpMaxContentChars: number;
  mcpMaxFetchContentChars: number;
  mcpMaxQueries: number;
  mcpDefaultLimit: number;
  fetchOrder: string[];
  sources: PluginSearchSourceConfig[];
}

export interface PluginWebSearchRequest {
  queries: string[];
  mode?: PluginSearchMode | null;
  channels?: string[] | null;
  limit?: number | null;
  noCache?: boolean | null;
}

export interface PluginWebSearchResult {
  title: string;
  url: string;
  content: string;
  publishedAt?: string | null;
  sources: string[];
  score: number;
}

export interface PluginWebSearchChannelError {
  channel: string;
  error: string;
}

export interface PluginWebSearchQueryResult {
  query: string;
  results: PluginWebSearchResult[];
  channels: string[];
  channelElapsedMs: Record<string, number>;
  cached: boolean;
  elapsedMs: number;
  errors: PluginWebSearchChannelError[];
  truncated: boolean;
  omittedResults: number;
}

export interface PluginWebSearchResponse {
  mode: string;
  queries: PluginWebSearchQueryResult[];
  elapsedMs: number;
}

export interface PluginWebFetchRequest {
  urls: string[];
  channels?: string[] | null;
}

export interface PluginWebFetchPage {
  url: string;
  title?: string | null;
  content: string;
  channel?: string | null;
  elapsedMs: number;
  truncated: boolean;
  error?: string | null;
}

export interface PluginWebFetchResponse {
  pages: PluginWebFetchPage[];
  elapsedMs: number;
  truncated: boolean;
  omittedPages: number;
}

export const listPluginSearches = (): Promise<PluginSearchListingView> =>
  invoke<PluginSearchListingView>('plugins_list_searches');

export const getPluginSearchConfig = (): Promise<PluginSearchConfig> =>
  invoke<PluginSearchConfig>('plugins_get_search_config');

export const savePluginSearchConfig = (config: PluginSearchConfig): Promise<PluginSearchConfig> =>
  invoke<PluginSearchConfig>('plugins_save_search_config', { config });

export const clearPluginSearchCache = (): Promise<{ cleared: number }> =>
  invoke<{ cleared: number }>('plugins_clear_search_cache');

export const runPluginWebSearch = (
  request: PluginWebSearchRequest,
): Promise<PluginWebSearchResponse> =>
  invoke<PluginWebSearchResponse>('plugins_run_web_search', { request });

export const runPluginWebFetch = (
  request: PluginWebFetchRequest,
): Promise<PluginWebFetchResponse> =>
  invoke<PluginWebFetchResponse>('plugins_run_web_fetch', { request });
