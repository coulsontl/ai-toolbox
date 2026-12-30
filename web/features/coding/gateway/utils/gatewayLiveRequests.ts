import type {
  GatewayLiveRequestItem,
  GatewayLiveRequestPhase,
  GatewayRequestLogFilters,
  GatewayRequestLogItem,
} from '@/services';
import type { GatewayRequestRangeSelection } from './gatewayFormatters';
import { gatewayRequestDisplayKind, resolveGatewayRequestRange } from './gatewayFormatters';

/** Allowed bounds for the local-session scan interval (backend contract). */
export const SESSION_USAGE_SYNC_INTERVAL_MIN_SECS = 5;
export const SESSION_USAGE_SYNC_INTERVAL_MAX_SECS = 3600;
export const DEFAULT_SESSION_USAGE_SYNC_INTERVAL_SECS = 30;
export const SESSION_USAGE_SYNC_INTERVAL_PRESETS = [15, 30, 60, 120, 300] as const;

/**
 * One table row: either an in-flight live request or a persisted log row.
 *
 * The discriminant keeps `trace_id` at the top level, so `rowKey="trace_id"`
 * stays stable when the live row is replaced by its logged counterpart.
 */
export type GatewayRequestTableRow =
  | { kind: 'live'; trace_id: string; live: GatewayLiveRequestItem }
  | { kind: 'logged'; trace_id: string; logged: GatewayRequestLogItem };

/**
 * A live row can only be compared against filters that describe a finished
 * request. Session-source rows, failure-only views and concrete HTTP status
 * filters have no live counterpart — the request has not produced a status or
 * outcome yet — so the live list is empty while such a filter is active.
 */
const liveFiltersAreInapplicable = (filters: GatewayRequestLogFilters) =>
  filters.data_source === 'session'
  || filters.only_failed === true
  || filters.status_code != null;

const isModelListRequest = (request: GatewayLiveRequestItem) =>
  request.request_kind === 'model_list'
  || gatewayRequestDisplayKind({
    request_kind: request.request_kind,
    method: request.method,
    path: request.path,
    requested_model: request.requested_model,
    upstream_model_id: request.upstream_model,
  }) === 'modelList';

/**
 * Match the CLI filter against both live identities: plugin CLIs carry their
 * exact `agent:<id>` key in `app_type` while `cli_key` is the umbrella `agent`
 * value; some takeover spellings differ from the usage spelling, so `cli_key`
 * stays a valid fallback for built-in tools.
 */
const liveRequestMatchesCli = (request: GatewayLiveRequestItem, cliKey: string) =>
  request.app_type?.trim() === cliKey || request.cli_key === cliKey;

const includesNormalized = (haystack: string, needle: string) =>
  haystack.toLowerCase().includes(needle);

/**
 * Apply the request-list filters to the live snapshot.
 *
 * `appliedRange` is resolved again on every call so relative presets follow the
 * clock; a fixed historical range (yesterday / last week / a past custom end)
 * never contains a request that just started.
 */
export const filterLiveRequests = (
  liveRequests: readonly GatewayLiveRequestItem[],
  filters: GatewayRequestLogFilters,
  appliedRange: GatewayRequestRangeSelection,
  nowMs = Date.now(),
): GatewayLiveRequestItem[] => {
  if (liveFiltersAreInapplicable(filters)) {
    return [];
  }

  const { start_date: startDate, end_date: endDate } = resolveGatewayRequestRange(
    appliedRange,
    nowMs,
  );
  const providerQuery = filters.provider_name?.trim().toLowerCase() ?? '';
  const modelQuery = filters.model?.trim().toLowerCase() ?? '';
  const searchQuery = filters.search?.trim().toLowerCase() ?? '';

  return liveRequests.filter((request) => {
    const startedAtSecs = Math.floor(request.started_at_ms / 1000);
    if (startDate != null && startedAtSecs < startDate) {
      return false;
    }
    if (endDate != null && startedAtSecs > endDate) {
      return false;
    }
    if (filters.exclude_model_list === true && isModelListRequest(request)) {
      return false;
    }
    if (filters.cli_key && !liveRequestMatchesCli(request, filters.cli_key)) {
      return false;
    }
    if (providerQuery) {
      const providerText = `${request.provider_name ?? ''}\n${request.provider_id ?? ''}`;
      if (!includesNormalized(providerText, providerQuery)) {
        return false;
      }
    }
    if (modelQuery) {
      const modelText = `${request.requested_model ?? ''}\n${request.upstream_model ?? ''}`;
      if (!includesNormalized(modelText, modelQuery)) {
        return false;
      }
    }
    if (searchQuery) {
      const searchText = `${request.client_ip ?? ''}\n${request.api_key_name ?? ''}`;
      if (!includesNormalized(searchText, searchQuery)) {
        return false;
      }
    }
    return true;
  });
};

/**
 * Merge live rows into the first page of the logged list.
 *
 * Only page 1 may contain live rows: the live snapshot is not paginated, so
 * showing it above page 2+ would claim those rows sort into that page. A live
 * row whose `trace_id` already appears in the logged page is dropped — the
 * request just finished and its final row is authoritative.
 */
export const mergeLiveAndLoggedRequests = (
  liveRequests: readonly GatewayLiveRequestItem[],
  loggedItems: readonly GatewayRequestLogItem[],
  page: number,
): GatewayRequestTableRow[] => {
  const loggedRows: GatewayRequestTableRow[] = loggedItems.map((logged) => ({
    kind: 'logged',
    trace_id: logged.trace_id,
    logged,
  }));
  if (page !== 1 || liveRequests.length === 0) {
    return loggedRows;
  }

  const loggedTraceIds = new Set(loggedItems.map((logged) => logged.trace_id));
  const liveRows: GatewayRequestTableRow[] = liveRequests
    .filter((live) => !loggedTraceIds.has(live.trace_id))
    .slice()
    .sort((left, right) => right.started_at_ms - left.started_at_ms)
    .map((live) => ({ kind: 'live', trace_id: live.trace_id, live }));

  return [...liveRows, ...loggedRows];
};

/**
 * Elapsed time for an in-flight row: `Ns` under a minute, then `Nm Ns`.
 * Sub-second waits still read as `1s`, matching the reference implementation.
 */
export const formatLiveElapsedDuration = (startedAtMs: number, nowMs: number): string => {
  if (!Number.isFinite(startedAtMs) || !Number.isFinite(nowMs)) {
    return '-';
  }
  const elapsedSeconds = Math.max(1, Math.floor(Math.max(0, nowMs - startedAtMs) / 1000));
  if (elapsedSeconds < 60) {
    return `${elapsedSeconds}s`;
  }
  return `${Math.floor(elapsedSeconds / 60)}m ${elapsedSeconds % 60}s`;
};

/**
 * i18n key for a live phase label. Literal keys keep `pnpm run i18n:check`
 * able to see every key; do not build them with string concatenation.
 */
export const gatewayLivePhaseLabelKey = (phase: GatewayLiveRequestPhase): string => {
  switch (phase) {
    case 'connecting':
      return 'gateway.page.requests.livePhase.connecting';
    case 'waiting':
      return 'gateway.page.requests.livePhase.waiting';
    case 'streaming':
      return 'gateway.page.requests.livePhase.streaming';
    case 'retrying':
      return 'gateway.page.requests.livePhase.retrying';
    default:
      return 'gateway.page.requests.livePhase.connecting';
  }
};

/** i18n key for the phase tooltip that explains what the stage is doing. */
export const gatewayLivePhaseHintKey = (phase: GatewayLiveRequestPhase): string => {
  switch (phase) {
    case 'connecting':
      return 'gateway.page.requests.livePhaseHint.connecting';
    case 'waiting':
      return 'gateway.page.requests.livePhaseHint.waiting';
    case 'streaming':
      return 'gateway.page.requests.livePhaseHint.streaming';
    case 'retrying':
      return 'gateway.page.requests.livePhaseHint.retrying';
    default:
      return 'gateway.page.requests.livePhaseHint.connecting';
  }
};

const clampSessionSyncInterval = (seconds: number): number | null => {
  if (!Number.isFinite(seconds)) {
    return null;
  }
  return Math.min(
    SESSION_USAGE_SYNC_INTERVAL_MAX_SECS,
    Math.max(SESSION_USAGE_SYNC_INTERVAL_MIN_SECS, Math.trunc(seconds)),
  );
};

/**
 * Parse the free-form scan-interval input.
 *
 * Accepts plain digits or a trailing `s` / `秒`, clamps positive integers into
 * 5–3600, and returns `null` for anything that is not a positive integer so
 * the caller can restore its last valid value. An empty input restores
 * `fallback` (the saved value).
 */
export const parseSessionSyncIntervalSecs = (
  rawInput: string,
  fallback: number,
): number | null => {
  const trimmed = rawInput.trim();
  if (!trimmed) {
    return clampSessionSyncInterval(fallback);
  }
  const match = /^(\d+)\s*(?:s|秒)?$/i.exec(trimmed);
  if (!match) {
    return null;
  }
  const seconds = Number(match[1]);
  if (!Number.isSafeInteger(seconds) || seconds <= 0) {
    return null;
  }
  return clampSessionSyncInterval(seconds);
};
