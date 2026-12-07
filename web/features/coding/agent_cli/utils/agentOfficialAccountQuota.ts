import type {
  AgentOfficialAccount,
  AgentOfficialQuotaBucket,
} from '../../../../services/pluginAgentsApi';

/**
 * Effective quota display for one official account.
 *
 * `restoredLocally` flags mean "the reset time passed while this window was
 * still published as exhausted, so the UI shows it as refilled without asking
 * the server". The row appends an "estimated reset" suffix when one of these is
 * set, so the user can tell a local inference from a server-reported value.
 */
export interface ResolvedOfficialAccountQuota {
  limit5hDisplay?: string;
  limitWeeklyDisplay?: string;
  hasLocallyRestored5h: boolean;
  hasLocallyRestoredWeekly: boolean;
}

type QuotaWindowPeriod = '5h' | 'weekly';
type OtherQuotaWindowPeriod = 'other';
type NormalizedWindowPeriod = QuotaWindowPeriod | OtherQuotaWindowPeriod;

/**
 * Per-family weekly state. Antigravity's caps are linked: while a family's
 * weekly window is exhausted and has not reached its reset time, that family's
 * 5h window stays blocked even after its own reset timestamp passes.
 */
interface FamilyWeeklyState {
  activeExhausted: boolean;
  expiredAndRestored: boolean;
}

/**
 * Reset values arrive in two shapes: epoch seconds as a string (the legacy
 * fields, and native drivers) or RFC3339 (structured buckets). Digit-only
 * values follow the same convention as `agentOfficialAccountDetails.ts`.
 */
function parseResetTimeMs(value?: string | null): number | null {
  const trimmed = value?.trim();
  if (!trimmed) {
    return null;
  }
  if (/^\d+$/.test(trimmed)) {
    const seconds = Number(trimmed);
    return Number.isFinite(seconds) && seconds > 0 ? seconds * 1000 : null;
  }
  const parsed = Date.parse(trimmed);
  return Number.isFinite(parsed) && parsed > 0 ? parsed : null;
}

function isResetExpired(value: string | null | undefined, nowMs: number): boolean {
  const resetMs = parseResetTimeMs(value);
  return resetMs !== null && resetMs <= nowMs;
}

function normalizeWindow(value: string): NormalizedWindowPeriod {
  const normalized = value.trim().toLowerCase();
  if (normalized === '5h') {
    return '5h';
  }
  if (normalized === 'weekly') {
    return 'weekly';
  }
  return 'other';
}

/** Families the quota service publishes today; the aliases are its historic spellings. */
function normalizeFamily(value: string): string {
  const normalized = value.trim().toLowerCase();
  if (normalized === '3p') {
    return 'claude';
  }
  if (normalized === 'gemini-carbon' || normalized === 'gemini-carbon-wtu') {
    return 'carbon';
  }
  return normalized;
}

function normalizePercent(value: number): number {
  if (!Number.isFinite(value)) {
    return 0;
  }
  return Math.min(100, Math.max(0, Math.round(value)));
}

function formatBucketDisplay(bucket: AgentOfficialQuotaBucket, percent: number): string {
  const label = bucket.label?.trim();
  return label ? `${label} ${percent}%` : `${percent}%`;
}

/** Legacy texts aggregate families, e.g. `Gemini 0% · Claude 100%`. */
function textShowsZeroRemaining(text?: string | null): boolean {
  return Boolean(text && /(^|[^\d])0\s*%/.test(text));
}

function emptyQuota(): ResolvedOfficialAccountQuota {
  return { hasLocallyRestored5h: false, hasLocallyRestoredWeekly: false };
}

/**
 * Expired legacy windows are inferred from the reset timestamps alone; the
 * text is kept verbatim until its reset time has passed.
 */
function resolveLegacyQuota(
  account: AgentOfficialAccount,
  nowMs: number,
): ResolvedOfficialAccountQuota {
  const result = emptyQuota();
  const fiveHourText = account.limit5hText?.trim();
  const weeklyText = account.limitWeeklyText?.trim();
  const fiveHourResetExpired = isResetExpired(account.limit5hResetAt, nowMs);
  const weeklyResetExpired = isResetExpired(account.limitWeeklyResetAt, nowMs);
  // "0% and no passed reset time" reads as an active weekly cap. The legacy
  // texts cannot attribute a percentage to one family, so any explicit 0%
  // among the published families blocks the 5h window; this is the fallback
  // path for accounts whose driver does not publish structured buckets.
  const weeklyExhaustedActive = !weeklyResetExpired && textShowsZeroRemaining(weeklyText);

  if (weeklyText) {
    if (weeklyResetExpired) {
      result.limitWeeklyDisplay = '100%';
      result.hasLocallyRestoredWeekly = true;
    } else {
      result.limitWeeklyDisplay = weeklyText;
    }
  }

  if (fiveHourText) {
    if (!weeklyExhaustedActive && fiveHourResetExpired) {
      result.limit5hDisplay = '100%';
      result.hasLocallyRestored5h = true;
    } else {
      result.limit5hDisplay = fiveHourText;
    }
  }

  return result;
}

function resolveBucketQuota(
  buckets: AgentOfficialQuotaBucket[],
  nowMs: number,
  account: AgentOfficialAccount,
): ResolvedOfficialAccountQuota {
  const weeklyStates = new Map<string, FamilyWeeklyState>();
  const weeklyStateFor = (family: string): FamilyWeeklyState => {
    let state = weeklyStates.get(family);
    if (!state) {
      state = { activeExhausted: false, expiredAndRestored: false };
      weeklyStates.set(family, state);
    }
    return state;
  };

  // Pass 1: classify each family's weekly window as either still-exhausted or
  // already past its reset time. Both facts feed the 5h gating below.
  for (const bucket of buckets) {
    if (normalizeWindow(bucket.window) !== 'weekly') {
      continue;
    }
    const state = weeklyStateFor(normalizeFamily(bucket.family));
    const resetExpired = isResetExpired(bucket.resetAt, nowMs);
    if (resetExpired) {
      state.expiredAndRestored = true;
    } else if (normalizePercent(bucket.remainingPercent) <= 0) {
      state.activeExhausted = true;
    }
  }

  const fiveHourLines: string[] = [];
  const weeklyLines: string[] = [];
  let hasLocallyRestored5h = false;
  let hasLocallyRestoredWeekly = false;

  // Pass 2: apply the linked-window rule and format each visible window.
  for (const bucket of buckets) {
    const window = normalizeWindow(bucket.window);
    if (window === 'other') {
      continue;
    }
    const state = weeklyStates.get(normalizeFamily(bucket.family))
      ?? { activeExhausted: false, expiredAndRestored: false };
    const resetExpired = isResetExpired(bucket.resetAt, nowMs);
    const percent = normalizePercent(bucket.remainingPercent);

    if (window === 'weekly') {
      if (resetExpired && percent < 100) {
        weeklyLines.push(formatBucketDisplay(bucket, 100));
        hasLocallyRestoredWeekly = true;
      } else {
        weeklyLines.push(formatBucketDisplay(bucket, percent));
      }
      continue;
    }

    if (state.activeExhausted) {
      // The weekly cap is still active: do not unlock this family's 5h window.
      fiveHourLines.push(formatBucketDisplay(bucket, percent));
      continue;
    }

    // A 5h bucket without its own reset timestamp is unblocked once the
    // family's weekly window has reset and the bucket is still at 0%.
    const unblockedByWeeklyReset = state.expiredAndRestored
      && parseResetTimeMs(bucket.resetAt) === null
      && percent <= 0;
    if ((resetExpired && percent < 100) || unblockedByWeeklyReset) {
      fiveHourLines.push(formatBucketDisplay(bucket, 100));
      hasLocallyRestored5h = true;
    } else {
      fiveHourLines.push(formatBucketDisplay(bucket, percent));
    }
  }

  const result = emptyQuota();
  result.hasLocallyRestored5h = hasLocallyRestored5h;
  result.hasLocallyRestoredWeekly = hasLocallyRestoredWeekly;
  if (fiveHourLines.length > 0) {
    result.limit5hDisplay = fiveHourLines.join(' · ');
  }
  if (weeklyLines.length > 0) {
    result.limitWeeklyDisplay = weeklyLines.join(' · ');
  }

  // Structured buckets can carry only unrelated windows (or none at 5h/weekly);
  // keep whatever the legacy fields still know instead of showing nothing.
  if (!result.limit5hDisplay && !result.limitWeeklyDisplay) {
    return resolveLegacyQuota(account, nowMs);
  }
  return result;
}

/**
 * Resolves what the account rows and the details modal should show, applying
 * the local "reset time passed → refilled" rule without asking the server.
 *
 * Structured `quotaBuckets` take precedence because they preserve the family
 * association required by the 5h/weekly link. The legacy text + reset fields
 * are a fallback for drivers that have not published buckets yet.
 */
export function resolveEffectiveOfficialAccountQuota(
  account: AgentOfficialAccount,
  nowMs = Date.now(),
): ResolvedOfficialAccountQuota {
  const buckets = (account.quotaBuckets ?? []).filter(
    (bucket) => normalizeWindow(bucket.window) !== 'other',
  );
  if (buckets.length > 0) {
    return resolveBucketQuota(buckets, nowMs, account);
  }
  return resolveLegacyQuota(account, nowMs);
}
