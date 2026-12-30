/**
 * Pure helpers behind the model router sticky-session dialog.
 *
 * Everything here is deterministic and dependency-free (type-only `@/`
 * imports) so it can be unit tested without React, Tauri or the gateway.
 */

import type { ModelRouterStickySessionView } from '@/services';

const DEFAULT_SESSION_KEY_MAX_LENGTH = 12;

function padTwoDigits(value: number): string {
  return String(value).padStart(2, '0');
}

/**
 * Format the remaining stickiness lifetime as total minutes and seconds
 * (`MM:SS`, e.g. `29:45` or `332:52` for more than an hour).
 */
export function formatStickyCountdown(remainingSecs: number): string {
  const safeSecs = Number.isFinite(remainingSecs)
    ? Math.max(0, Math.floor(remainingSecs))
    : 0;
  const minutes = Math.floor(safeSecs / 60);
  const seconds = safeSecs % 60;
  return `${padTwoDigits(minutes)}:${padTwoDigits(seconds)}`;
}

/** Shorten a session key to `maxLen` leading characters plus an ellipsis. */
export function truncateSessionKey(
  sessionKey: string,
  maxLen: number = DEFAULT_SESSION_KEY_MAX_LENGTH,
): string {
  const limit = Number.isFinite(maxLen)
    ? Math.max(1, Math.floor(maxLen))
    : DEFAULT_SESSION_KEY_MAX_LENGTH;
  if (sessionKey.length <= limit) {
    return sessionKey;
  }
  return `${sessionKey.slice(0, limit)}...`;
}

/** Format a `lastUsedAt` epoch timestamp in local time as `YYYY/MM/DD HH:mm:ss`. */
export function formatStickyLastUsedTime(timestampMs: number): string {
  if (!Number.isFinite(timestampMs) || timestampMs <= 0) {
    return '—';
  }
  const date = new Date(timestampMs);
  if (Number.isNaN(date.getTime())) {
    return '—';
  }
  return `${date.getFullYear()}/${padTwoDigits(date.getMonth() + 1)}/${
    padTwoDigits(date.getDate())
  } ${padTwoDigits(date.getHours())}:${padTwoDigits(date.getMinutes())}:${
    padTwoDigits(date.getSeconds())
  }`;
}

function buildStickySearchHaystack(session: ModelRouterStickySessionView): string {
  return [
    session.modelId,
    session.modelDisplayName,
    session.providerId,
    session.providerName,
    session.targetModel,
    session.accountKey,
    session.accountDisplayName,
    session.apiKeyId,
    session.apiKeyName,
    session.sessionSource,
    session.sessionKey,
  ]
    .filter((value): value is string => typeof value === 'string' && value.length > 0)
    .join('\n')
    .toLowerCase();
}

/** Case-insensitive substring filter over model, channel, account, key and source. */
export function filterStickySessions(
  sessions: ModelRouterStickySessionView[],
  query: string,
): ModelRouterStickySessionView[] {
  const needle = query.trim().toLowerCase();
  if (needle.length === 0) {
    return sessions;
  }
  return sessions.filter((session) => buildStickySearchHaystack(session).includes(needle));
}

/**
 * Resolve the two-line title of a sticky binding card.
 *
 * When the binding carries an account (display name or key), the account is the
 * primary line and `channel · upstream model` moves to the secondary line;
 * otherwise `channel · upstream model` is the primary line.
 */
export function resolveStickyDisplayTitle(
  session: ModelRouterStickySessionView,
): { primary: string; secondary: string | null } {
  const channelLabel = session.providerName.trim() || session.providerId.trim();
  const channelAndModel = [channelLabel, session.targetModel.trim()]
    .filter((part) => part.length > 0)
    .join(' · ') || '—';
  const accountLabel = session.accountDisplayName?.trim() || session.accountKey?.trim() || '';
  if (accountLabel.length > 0) {
    return { primary: accountLabel, secondary: channelAndModel };
  }
  return { primary: channelAndModel, secondary: null };
}
