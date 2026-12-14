import type { TFunction } from 'i18next';
import type { CodexOfficialAccount } from '@/types/codex';

const SECONDS_PER_MINUTE = 60;
const SECONDS_PER_HOUR = 60 * SECONDS_PER_MINUTE;
const SECONDS_PER_DAY = 24 * SECONDS_PER_HOUR;

/** Earliest reset-card expiry within 3 days is surfaced as a warning. */
export const RESET_CREDIT_EXPIRING_SOON_SECONDS = 3 * 24 * 60 * 60;

const NO_EXPIRY_GROUP_KEY = 'no_expiry';

const padTwoDigits = (value: number) => String(value).padStart(2, '0');

function resolveNowSeconds(nowSeconds?: number): number {
  return nowSeconds ?? Math.floor(Date.now() / 1000);
}

/** Invalid or missing strings are treated the same as a non-expiring card. */
function parseResetCreditExpiryMs(value: string | null | undefined): number | null {
  if (typeof value !== 'string' || value.trim() === '') {
    return null;
  }
  const timestampMs = Date.parse(value);
  return Number.isFinite(timestampMs) ? timestampMs : null;
}

export interface QuotaResetTextOptions {
  /** Unix seconds used as "now"; injectable so tests stay deterministic. */
  nowSeconds?: number;
  /** Text used once the reset time is already in the past. */
  expiredLabel?: string;
}

/** Local absolute reset time formatted as `MM/DD HH:mm`. */
export function formatQuotaResetAbsoluteText(resetAt?: number | null): string {
  if (!resetAt) {
    return '';
  }

  const date = new Date(resetAt * 1000);
  return `${padTwoDigits(date.getMonth() + 1)}/${padTwoDigits(date.getDate())} ${padTwoDigits(date.getHours())}:${padTwoDigits(date.getMinutes())}`;
}

/**
 * Compact remaining duration such as `3d 5h`, `2h 13m`, `12m` or `<1m`.
 * Returns the expired label once the window has reset and `''` when unknown.
 */
export function formatQuotaResetRemainingText(
  resetAt?: number | null,
  options: QuotaResetTextOptions = {},
): string {
  if (!resetAt) {
    return '';
  }

  const nowSeconds = options.nowSeconds ?? Math.floor(Date.now() / 1000);
  const diffSeconds = resetAt - nowSeconds;
  if (diffSeconds <= 0) {
    return options.expiredLabel ?? '';
  }
  if (diffSeconds < SECONDS_PER_MINUTE) {
    return '<1m';
  }

  const days = Math.floor(diffSeconds / SECONDS_PER_DAY);
  const hours = Math.floor((diffSeconds % SECONDS_PER_DAY) / SECONDS_PER_HOUR);
  const minutes = Math.floor((diffSeconds % SECONDS_PER_HOUR) / SECONDS_PER_MINUTE);

  const parts: string[] = [];
  if (days > 0) {
    parts.push(`${days}d`);
  }
  if (hours > 0) {
    parts.push(`${hours}h`);
  }
  if (minutes > 0 && days === 0) {
    parts.push(`${minutes}m`);
  }
  return parts.join(' ');
}

/** Remaining duration plus absolute time, e.g. `3d 5h (09/21 10:00)`. */
export function formatQuotaResetText(
  resetAt?: number | null,
  options: QuotaResetTextOptions = {},
): string {
  const remaining = formatQuotaResetRemainingText(resetAt, options);
  if (!remaining) {
    return '';
  }

  const absolute = formatQuotaResetAbsoluteText(resetAt);
  if (!absolute || remaining === options.expiredLabel) {
    return remaining;
  }
  return `${remaining} (${absolute})`;
}

export interface ResolvedResetCredits {
  count: number;
  /** Active expiry timestamps, ascending with non-expiring cards (`null`) last. */
  expiresAt: (string | null)[];
  /** ISO timestamp of the earliest active expiry, or `null` when none expires. */
  earliestExpiresAt: string | null;
  expiringSoon: boolean;
  /** Whether the backend supplied the per-card expiry list rather than a count. */
  hasDetailedExpiries: boolean;
}

/**
 * Resolves the currently active reset cards for display.
 *
 * `resetCreditsExpiresAt` is authoritative when present: entries already past
 * `nowSeconds` are dropped live, and the array is re-sorted so non-expiring
 * cards (`null` or unparseable) come last. Without it, fall back to the legacy
 * numeric count `resetCreditsAvailable`. Returns `null` when neither is known.
 */
export function resolveActiveResetCredits(
  account: CodexOfficialAccount,
  nowSeconds?: number,
): ResolvedResetCredits | null {
  if (Array.isArray(account.resetCreditsExpiresAt)) {
    const resolvedNowSeconds = resolveNowSeconds(nowSeconds);
    const nowMs = resolvedNowSeconds * 1000;
    const expiringSoonWindowMs = RESET_CREDIT_EXPIRING_SOON_SECONDS * 1000;
    const activeEntries = account.resetCreditsExpiresAt
      .map((value) => ({ value, timestampMs: parseResetCreditExpiryMs(value) }))
      .filter(({ timestampMs }) => timestampMs === null || timestampMs > nowMs)
      .sort((left, right) => {
        if (left.timestampMs === null && right.timestampMs === null) return 0;
        if (left.timestampMs === null) return 1;
        if (right.timestampMs === null) return -1;
        return left.timestampMs - right.timestampMs;
      });
    const earliestMs = activeEntries[0]?.timestampMs ?? null;
    return {
      count: activeEntries.length,
      expiresAt: activeEntries.map(({ value }) => value),
      earliestExpiresAt: earliestMs === null ? null : new Date(earliestMs).toISOString(),
      expiringSoon: earliestMs !== null && earliestMs - nowMs < expiringSoonWindowMs,
      hasDetailedExpiries: true,
    };
  }

  if (
    typeof account.resetCreditsAvailable === 'number'
    && Number.isFinite(account.resetCreditsAvailable)
    && account.resetCreditsAvailable >= 0
  ) {
    return {
      count: account.resetCreditsAvailable,
      expiresAt: [],
      earliestExpiresAt: null,
      expiringSoon: false,
      hasDetailedExpiries: false,
    };
  }

  return null;
}

/** Local date label: `MM/DD` in the current year, `YYYY/MM/DD` otherwise. */
export function formatResetCreditDate(iso: string, nowSeconds?: number): string {
  const timestampMs = parseResetCreditExpiryMs(iso);
  if (timestampMs === null) {
    return '';
  }
  const date = new Date(timestampMs);
  const now = new Date(resolveNowSeconds(nowSeconds) * 1000);
  const monthDay = `${padTwoDigits(date.getMonth() + 1)}/${padTwoDigits(date.getDate())}`;
  return date.getFullYear() === now.getFullYear()
    ? monthDay
    : `${date.getFullYear()}/${monthDay}`;
}

export interface ResetCreditExpiryGroup {
  key: string;
  /** Local date label (`MM/DD` or `YYYY/MM/DD`); `null` for no-expiry cards. */
  dateLabel: string | null;
  isNoExpiry: boolean;
  count: number;
  /** Compact remaining duration such as `2d 5h`; empty for no-expiry cards. */
  remainingText: string;
  expiringSoon: boolean;
}

/**
 * Groups reset-card expiries by local calendar date, merging same-day cards and
 * placing the non-expiring group last. Expired entries are dropped live.
 */
export function groupResetCreditExpiries(
  expiresAt: (string | null)[],
  nowSeconds?: number,
): ResetCreditExpiryGroup[] {
  const resolvedNowSeconds = resolveNowSeconds(nowSeconds);
  const nowMs = resolvedNowSeconds * 1000;
  const groups = new Map<string, { earliestMs: number | null; count: number }>();

  for (const value of expiresAt) {
    const timestampMs = parseResetCreditExpiryMs(value);
    if (timestampMs !== null && timestampMs <= nowMs) {
      continue;
    }
    if (timestampMs === null) {
      const existing = groups.get(NO_EXPIRY_GROUP_KEY);
      if (existing) {
        existing.count += 1;
      } else {
        groups.set(NO_EXPIRY_GROUP_KEY, { earliestMs: null, count: 1 });
      }
      continue;
    }
    const date = new Date(timestampMs);
    const key = `${date.getFullYear()}-${padTwoDigits(date.getMonth() + 1)}-${padTwoDigits(date.getDate())}`;
    const existing = groups.get(key);
    if (existing) {
      existing.count += 1;
      existing.earliestMs = Math.min(existing.earliestMs ?? timestampMs, timestampMs);
    } else {
      groups.set(key, { earliestMs: timestampMs, count: 1 });
    }
  }

  const expiringSoonWindowMs = RESET_CREDIT_EXPIRING_SOON_SECONDS * 1000;
  return [...groups.entries()]
    .sort(([, left], [, right]) => {
      if (left.earliestMs === null && right.earliestMs === null) return 0;
      if (left.earliestMs === null) return 1;
      if (right.earliestMs === null) return -1;
      return left.earliestMs - right.earliestMs;
    })
    .map(([key, { earliestMs, count }]) => {
      if (earliestMs === null) {
        return {
          key,
          dateLabel: null,
          isNoExpiry: true,
          count,
          remainingText: '',
          expiringSoon: false,
        };
      }
      return {
        key,
        dateLabel: formatResetCreditDate(new Date(earliestMs).toISOString(), resolvedNowSeconds),
        isNoExpiry: false,
        count,
        remainingText: formatQuotaResetRemainingText(
          Math.ceil(earliestMs / 1000),
          { nowSeconds: resolvedNowSeconds },
        ),
        expiringSoon: earliestMs - nowMs < expiringSoonWindowMs,
      };
    });
}

/** Compact one-line description of a grouped expiry, e.g. `10/08 到期 · 2d 5h · 1 张`. */
export function formatResetCreditGroupLine(
  group: ResetCreditExpiryGroup,
  t: TFunction,
): string {
  const parts: string[] = [];
  if (group.isNoExpiry || !group.dateLabel) {
    parts.push(t('codex.provider.officialAccountResetCreditNoExpiry'));
  } else {
    parts.push(t('codex.provider.officialAccountResetCreditExpiresOn', { date: group.dateLabel }));
  }
  if (group.remainingText) {
    parts.push(group.remainingText);
  }
  parts.push(t('codex.provider.officialAccountResetCreditCount', { count: group.count }));
  return parts.join(' · ');
}

export interface OfficialAccountResetCreditsSummary {
  count: number;
  text: string;
  expiringSoon: boolean;
  groups: ResetCreditExpiryGroup[];
}

export interface OfficialAccountResetSummary {
  /** Window resets such as `5h 2h 13m (09/18 20:30)`. */
  windowSegments: string[];
  /** `null` when no active reset cards remain (the list row hides zero cards). */
  resetCredits: OfficialAccountResetCreditsSummary | null;
}

/**
 * Structured reset summary for the official account row's compact 10px subMeta
 * line. Returns `null` when neither a reset window nor an active reset card is
 * known.
 */
export function buildOfficialAccountResetSummary(
  account: CodexOfficialAccount,
  t: TFunction,
  nowSeconds?: number,
): OfficialAccountResetSummary | null {
  const expiredLabel = t('codex.provider.officialAccountResetDone');
  const windowSegments: string[] = [];

  const appendWindow = (label: string, resetAt?: number | null) => {
    const text = formatQuotaResetText(resetAt, { expiredLabel, nowSeconds });
    if (text) {
      windowSegments.push(`${label} ${text}`);
    }
  };

  appendWindow(account.limitShortLabel || '5h', account.limit5hResetAt);
  appendWindow(t('codex.provider.officialAccountWeeklyLimitLabel'), account.limitWeeklyResetAt);
  appendWindow(t('codex.provider.officialAccountMonthlyLimitLabel'), account.limitMonthlyResetAt);

  const resolvedResetCredits = resolveActiveResetCredits(account, nowSeconds);
  let resetCredits: OfficialAccountResetCreditsSummary | null = null;
  if (resolvedResetCredits && resolvedResetCredits.count > 0) {
    const expiryDateLabel = resolvedResetCredits.earliestExpiresAt
      ? formatResetCreditDate(resolvedResetCredits.earliestExpiresAt, nowSeconds)
      : '';
    let text: string;
    if (resolvedResetCredits.earliestExpiresAt && expiryDateLabel) {
      const textKey = resolvedResetCredits.count === 1
        ? 'codex.provider.officialAccountResetCreditsExpires'
        : 'codex.provider.officialAccountResetCreditsEarliest';
      text = t(textKey, {
        count: resolvedResetCredits.count,
        date: expiryDateLabel,
      });
    } else {
      text = t('codex.provider.officialAccountResetCredits', {
        count: resolvedResetCredits.count,
      });
    }
    resetCredits = {
      count: resolvedResetCredits.count,
      text,
      expiringSoon: resolvedResetCredits.expiringSoon,
      groups: groupResetCreditExpiries(resolvedResetCredits.expiresAt, nowSeconds),
    };
  }

  if (windowSegments.length === 0 && !resetCredits) {
    return null;
  }
  return { windowSegments, resetCredits };
}

/**
 * Plain-text reset summary line (legacy/compact form). Reuses the structured
 * summary; zero reset cards are hidden here too.
 */
export function buildOfficialAccountResetLine(
  account: CodexOfficialAccount,
  t: TFunction,
  nowSeconds?: number,
): string | null {
  const summary = buildOfficialAccountResetSummary(account, t, nowSeconds);
  if (!summary) {
    return null;
  }
  const segments = [...summary.windowSegments];
  if (summary.resetCredits) {
    segments.push(summary.resetCredits.text);
  }
  if (segments.length === 0) {
    return null;
  }
  return `${t('codex.provider.officialAccountResetLinePrefix')}${segments.join(' · ')}`;
}

/**
 * A credit balance is a count, not currency: no thousands grouping, at most two
 * decimals, and no floating-point artifacts (`0.1 + 0.2`) or exponent notation
 * on the label. `en-US` is deliberate — the digits must not depend on the host
 * locale.
 */
function formatCreditsBalance(balance: number): string {
  const normalized = balance === 0 ? 0 : balance; // -0 reads as "0", not "-0"
  return normalized.toLocaleString('en-US', {
    useGrouping: false,
    maximumFractionDigits: 2,
  });
}

/** Additional credits do not alter the subscription/reset-card presentation. */
export function formatOfficialAccountCredits(
  account: CodexOfficialAccount,
  t: TFunction,
): string | null {
  const credits = account.credits;
  if (account.lastError || !credits) {
    return null;
  }
  if (credits.unlimited === true) {
    return t('codex.provider.officialAccountCreditsUnlimited');
  }
  if (typeof credits.balance === 'number' && Number.isFinite(credits.balance)) {
    // Availability is not the balance: retain even negative/contradictory values.
    const key = credits.hasCredits === false
      ? 'codex.provider.officialAccountCreditsBalanceUnavailable'
      : 'codex.provider.officialAccountCreditsBalance';
    return t(key, { balance: formatCreditsBalance(credits.balance) });
  }
  if (credits.hasCredits === false) {
    return t('codex.provider.officialAccountCreditsNone');
  }
  if (credits.hasCredits !== true) {
    return null;
  }
  return t('codex.provider.officialAccountCreditsAvailable');
}
