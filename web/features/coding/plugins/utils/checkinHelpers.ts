/**
 * Pure check-in scheduling helpers for the plugin workbench.
 *
 * Zero React / Tauri / `@/` alias dependencies so the plain Node test runner
 * can load this module directly. Time-of-day calculations mirror the Rust
 * planner in `tauri/src/plugins/checkin/planner.rs` (Beijing time, UTC+8).
 */

export const DEFAULT_CHECKIN_START_TIME = '07:00';
export const DEFAULT_CHECKIN_END_TIME = '07:30';
export const DEFAULT_RETRY_DELAY_MINUTES = 30;
export const DEFAULT_MAX_RETRIES_PER_DAY = 3;
export const MIN_RETRY_DELAY_MINUTES = 5;
export const MAX_RETRY_DELAY_MINUTES = 720;
export const MIN_MAX_RETRIES_PER_DAY = 1;
export const MAX_MAX_RETRIES_PER_DAY = 20;
export const MAX_FIXED_RETRY_TIMES = 12;

const LAST_MINUTE_OF_DAY = 23 * 60 + 59;
const BEIJING_OFFSET_MS = 8 * 60 * 60 * 1000;
const HHMM_PATTERN = /^(\d{2}):(\d{2})$/;

/** Strict `HH:mm` parser; returns minutes since midnight or `null`. */
export function parseHhmm(value: string): number | null {
  if (typeof value !== 'string') {
    return null;
  }
  const match = HHMM_PATTERN.exec(value.trim());
  if (!match) {
    return null;
  }
  const hours = Number(match[1]);
  const minutes = Number(match[2]);
  if (hours > 23 || minutes > 59) {
    return null;
  }
  return hours * 60 + minutes;
}

/** Format minutes since midnight as `HH:mm`, clamped to `00:00..23:59`. */
export function formatHhmm(minutes: number): string {
  const safe = Number.isFinite(minutes) ? Math.trunc(minutes) : 0;
  const clamped = Math.max(0, Math.min(LAST_MINUTE_OF_DAY, safe));
  const hours = Math.floor(clamped / 60);
  const remainder = clamped % 60;
  return `${String(hours).padStart(2, '0')}:${String(remainder).padStart(2, '0')}`;
}

/** Normalize `HH:mm-HH:mm` / `HH:mm–HH:mm` labels for display. */
export function normalizeWindowLabel(raw: string | null | undefined): string {
  const trimmed = (raw ?? '').trim();
  if (!trimmed) {
    return '';
  }
  const match = /^(\d{2}:\d{2})\s*[-–~]\s*(\d{2}:\d{2})$/.exec(trimmed);
  return match ? `${match[1]}–${match[2]}` : trimmed;
}

/** Effective window of one channel inside a plan, as formatted `HH:mm` strings. */
export interface ResolvedCheckinWindow {
  start: string;
  end: string;
}

/**
 * Resolve one plan provider's effective window.
 *
 * A custom start keeps the plan's window duration and is clamped to `23:59`
 * (matching `planner::resolve_provider_window`). Missing / invalid plan times
 * fall back to the backend defaults (`07:00`–`07:30`) and an end earlier than
 * the start collapses to a zero-width window at the start.
 */
export function resolvePlanProviderWindow(
  startTime: string,
  endTime: string,
  customStartTime?: string | null,
): ResolvedCheckinWindow {
  const planStart = parseHhmm(startTime) ?? parseHhmm(DEFAULT_CHECKIN_START_TIME)!;
  const rawPlanEnd = parseHhmm(endTime) ?? parseHhmm(DEFAULT_CHECKIN_END_TIME)!;
  const planEnd = Math.max(rawPlanEnd, planStart);
  const duration = planEnd - planStart;
  const customStart = customStartTime
    ? parseHhmm(customStartTime)
    : null;

  if (customStart === null) {
    return { start: formatHhmm(planStart), end: formatHhmm(planEnd) };
  }
  const customEnd = Math.min(customStart + duration, LAST_MINUTE_OF_DAY);
  return { start: formatHhmm(customStart), end: formatHhmm(customEnd) };
}

/** One channel considered by the plan editor's live preview. */
export interface CheckinPreviewProviderInput {
  providerId: string;
  name?: string;
  customStartTime?: string | null;
}

export interface CheckinPreviewProvider {
  providerId: string;
  name: string;
}

/** Channels sharing one effective window in the plan editor preview. */
export interface CheckinWindowPreviewGroup {
  windowStart: string;
  windowEnd: string;
  /** Display range using an en dash, e.g. `07:00–07:30`. */
  label: string;
  providerIds: string[];
  providers: CheckinPreviewProvider[];
}

/**
 * Group selected channels by their effective check-in window, sorted by start
 * then end time. Duplicate provider ids keep their first occurrence.
 */
export function buildPlanWindowPreviewGroups(
  startTime: string,
  endTime: string,
  providers: readonly CheckinPreviewProviderInput[],
): CheckinWindowPreviewGroup[] {
  const groups = new Map<string, CheckinWindowPreviewGroup>();
  const seen = new Set<string>();

  for (const provider of providers) {
    const providerId = (provider.providerId ?? '').trim();
    if (!providerId || seen.has(providerId)) {
      continue;
    }
    seen.add(providerId);
    const window = resolvePlanProviderWindow(startTime, endTime, provider.customStartTime);
    const key = `${window.start}-${window.end}`;
    let group = groups.get(key);
    if (!group) {
      group = {
        windowStart: window.start,
        windowEnd: window.end,
        label: `${window.start}–${window.end}`,
        providerIds: [],
        providers: [],
      };
      groups.set(key, group);
    }
    const name = (provider.name ?? '').trim() || providerId;
    group.providerIds.push(providerId);
    group.providers.push({ providerId, name });
  }

  return [...groups.values()].sort(
    (left, right) =>
      left.windowStart.localeCompare(right.windowStart)
      || left.windowEnd.localeCompare(right.windowEnd),
  );
}

export interface CheckinPlanProviderLike {
  providerId: string;
  customStartTime?: string | null;
}

export interface CheckinPlanLike {
  id: string;
  name?: string;
  enabled?: boolean;
  startTime: string;
  endTime: string;
  providers: readonly CheckinPlanProviderLike[];
}

/** Where a channel currently lives when editing a different plan. */
export interface CheckinProviderPlanConflict {
  planId: string;
  planName: string;
}

/**
 * Map each requested provider id to the *other* plan that currently owns it.
 * Providers already in the edited plan are not reported.
 */
export function findProviderPlanConflicts(
  plans: readonly CheckinPlanLike[],
  editingPlanId: string | null | undefined,
  selectedProviderIds: readonly string[],
): Record<string, CheckinProviderPlanConflict> {
  const wanted = new Set(
    selectedProviderIds.map((providerId) => providerId.trim()).filter(Boolean),
  );
  if (wanted.size === 0) {
    return {};
  }
  const editingId = (editingPlanId ?? '').trim();
  const conflicts: Record<string, CheckinProviderPlanConflict> = {};
  for (const plan of plans) {
    if (editingId && plan.id === editingId) {
      continue;
    }
    for (const provider of plan.providers) {
      const providerId = (provider.providerId ?? '').trim();
      if (!providerId || !wanted.has(providerId) || conflicts[providerId]) {
        continue;
      }
      conflicts[providerId] = {
        planId: plan.id,
        planName: (plan.name ?? '').trim(),
      };
    }
  }
  return conflicts;
}

interface BeijingDateParts {
  year: string;
  month: string;
  day: string;
  hour: string;
  minute: string;
  second: string;
}

function beijingParts(iso: string | null | undefined): BeijingDateParts | null {
  if (!iso || typeof iso !== 'string') {
    return null;
  }
  const trimmed = iso.trim();
  if (!trimmed) {
    return null;
  }
  const timestamp = Date.parse(trimmed);
  if (!Number.isFinite(timestamp)) {
    return null;
  }
  const shifted = new Date(timestamp + BEIJING_OFFSET_MS);
  return {
    year: String(shifted.getUTCFullYear()).padStart(4, '0'),
    month: String(shifted.getUTCMonth() + 1).padStart(2, '0'),
    day: String(shifted.getUTCDate()).padStart(2, '0'),
    hour: String(shifted.getUTCHours()).padStart(2, '0'),
    minute: String(shifted.getUTCMinutes()).padStart(2, '0'),
    second: String(shifted.getUTCSeconds()).padStart(2, '0'),
  };
}

/** Format an RFC3339 timestamp as Beijing `MM/DD HH:mm`; invalid input -> `''`. */
export function formatBeijingShortTime(iso: string | null | undefined): string {
  const parts = beijingParts(iso);
  return parts ? `${parts.month}/${parts.day} ${parts.hour}:${parts.minute}` : '';
}

/** Format an RFC3339 timestamp as Beijing `YYYY-MM-DD HH:mm:ss`; invalid -> `''`. */
export function formatBeijingDateTime(iso: string | null | undefined): string {
  const parts = beijingParts(iso);
  if (!parts) {
    return '';
  }
  return `${parts.year}-${parts.month}-${parts.day} ${parts.hour}:${parts.minute}:${parts.second}`;
}

/** Minimal snapshot shape consumed by the accounts-page header badge. */
export interface CheckinHeaderBadgeSnapshotLike {
  config: { enabled: boolean };
  nextRunAt?: string | null;
  todayTotalAccounts: number;
  todayCompletedAccounts: number;
  todayFailedAccounts: number;
  plans: ReadonlyArray<{
    plan: { enabled: boolean };
    totalAccounts: number;
  }>;
}

export interface CheckinHeaderBadgeSummary {
  /** True when automatic execution is on and an enabled plan has accounts. */
  active: boolean;
  enabled: boolean;
  todayCompleted: number;
  todayTotal: number;
  todayFailed: number;
  nextRunAt: string | null;
  /** Beijing `MM/DD HH:mm` of `nextRunAt`, or `''`. */
  nextRunShort: string;
}

/**
 * Summarize the snapshot for the accounts-page entry button. Returns `null`
 * when no snapshot is loaded yet.
 */
export function summarizeCheckinHeaderBadge(
  snapshot: CheckinHeaderBadgeSnapshotLike | null | undefined,
): CheckinHeaderBadgeSummary | null {
  if (!snapshot) {
    return null;
  }
  const enabled = Boolean(snapshot.config?.enabled);
  const hasEnabledPlanWithAccounts = (snapshot.plans ?? []).some(
    (overview) => overview.plan?.enabled && overview.totalAccounts > 0,
  );
  const nextRunAt = snapshot.nextRunAt ?? null;
  return {
    active: enabled && hasEnabledPlanWithAccounts,
    enabled,
    todayCompleted: snapshot.todayCompletedAccounts ?? 0,
    todayTotal: snapshot.todayTotalAccounts ?? 0,
    todayFailed: snapshot.todayFailedAccounts ?? 0,
    nextRunAt,
    nextRunShort: formatBeijingShortTime(nextRunAt),
  };
}
