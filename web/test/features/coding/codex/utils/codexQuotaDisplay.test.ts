/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';
import type { TFunction } from 'i18next';

import {
  buildOfficialAccountResetLine,
  buildOfficialAccountResetSummary,
  formatOfficialAccountCredits,
  formatQuotaResetAbsoluteText,
  formatQuotaResetRemainingText,
  formatQuotaResetText,
  formatResetCreditDate,
  formatResetCreditGroupLine,
  groupResetCreditExpiries,
  RESET_CREDIT_EXPIRING_SOON_SECONDS,
  resolveActiveResetCredits,
} from '../../../../../features/coding/codex/utils/codexQuotaDisplay.ts';
import type { CodexOfficialAccount } from '../../../../../types/codex.ts';

const NOW = 1_700_000_000;
const HOUR = 3600;
const DAY = 24 * HOUR;
const NOW_YEAR = new Date(NOW * 1000).getFullYear();

const translate = ((key: string, options?: Record<string, unknown>) => {
  switch (key) {
    case 'codex.provider.officialAccountResetLinePrefix':
      return '重置：';
    case 'codex.provider.officialAccountResetDone':
      return '已重置';
    case 'codex.provider.officialAccountWeeklyLimitLabel':
      return '周限额';
    case 'codex.provider.officialAccountMonthlyLimitLabel':
      return '月限额';
    case 'codex.provider.officialAccountResetCredits':
      return `重置卡 ${String(options?.count)} 张`;
    case 'codex.provider.officialAccountResetCreditsExpires':
      return `重置卡 ${String(options?.count)} 张（${String(options?.date)} 到期）`;
    case 'codex.provider.officialAccountResetCreditsEarliest':
      return `重置卡 ${String(options?.count)} 张（最早 ${String(options?.date)} 到期）`;
    case 'codex.provider.officialAccountResetCreditExpiresOn':
      return `${String(options?.date)} 到期`;
    case 'codex.provider.officialAccountResetCreditNoExpiry':
      return '不会过期';
    case 'codex.provider.officialAccountResetCreditCount':
      return `${String(options?.count)} 张`;
    case 'codex.provider.officialAccountCreditsUnlimited':
      return '不限量';
    case 'codex.provider.officialAccountCreditsNone':
      return '无可用积分';
    case 'codex.provider.officialAccountCreditsBalanceUnavailable':
      return `${String(options?.balance)} 积分（无可用积分）`;
    case 'codex.provider.officialAccountCreditsAvailable':
      return '可用（余额未知）';
    case 'codex.provider.officialAccountCreditsBalance':
      return `${String(options?.balance)} 积分`;
    default:
      return key;
  }
}) as unknown as TFunction;

function buildAccount(overrides: Partial<CodexOfficialAccount> = {}): CodexOfficialAccount {
  return {
    id: 'account-1',
    providerId: 'provider-1',
    name: 'account',
    kind: 'oauth',
    isApplied: false,
    isVirtual: false,
    createdAt: '2026-01-01T00:00:00Z',
    updatedAt: '2026-01-01T00:00:00Z',
    ...overrides,
  };
}

test('formatQuotaResetRemainingText keeps windows compact and drops minutes once days remain', () => {
  assert.equal(formatQuotaResetRemainingText(NOW + 3 * DAY + 5 * HOUR, { nowSeconds: NOW }), '3d 5h');
  assert.equal(formatQuotaResetRemainingText(NOW + 2 * HOUR + 13 * 60, { nowSeconds: NOW }), '2h 13m');
  assert.equal(formatQuotaResetRemainingText(NOW + 12 * 60, { nowSeconds: NOW }), '12m');
  assert.equal(formatQuotaResetRemainingText(NOW + 45, { nowSeconds: NOW }), '<1m');
});

test('formatQuotaResetRemainingText reports expired and unknown windows', () => {
  assert.equal(formatQuotaResetRemainingText(NOW - 10, { nowSeconds: NOW, expiredLabel: '已重置' }), '已重置');
  assert.equal(formatQuotaResetRemainingText(NOW - 10, { nowSeconds: NOW }), '');
  assert.equal(formatQuotaResetRemainingText(undefined, { nowSeconds: NOW }), '');
  assert.equal(formatQuotaResetRemainingText(null, { nowSeconds: NOW }), '');
});

test('formatQuotaResetAbsoluteText renders a zero padded local timestamp', () => {
  const localTimestamp = new Date(2026, 8, 18, 20, 30, 0).getTime() / 1000;
  assert.equal(formatQuotaResetAbsoluteText(localTimestamp), '09/18 20:30');
  assert.equal(formatQuotaResetAbsoluteText(undefined), '');
});

test('formatQuotaResetText combines the remaining duration with the absolute time', () => {
  const resetAt = NOW + 2 * HOUR + 13 * 60;
  assert.equal(
    formatQuotaResetText(resetAt, { nowSeconds: NOW }),
    `2h 13m (${formatQuotaResetAbsoluteText(resetAt)})`,
  );
  assert.equal(
    formatQuotaResetText(NOW - 10, { nowSeconds: NOW, expiredLabel: '已重置' }),
    '已重置',
  );
  assert.equal(formatQuotaResetText(undefined, { nowSeconds: NOW }), '');
});

test('buildOfficialAccountResetLine joins every known window and the reset credit count', () => {
  const shortResetAt = NOW + 2 * HOUR + 13 * 60;
  const weeklyResetAt = NOW + 3 * DAY + 5 * HOUR;
  const account = buildAccount({
    limitShortLabel: '5h',
    limit5hResetAt: shortResetAt,
    limitWeeklyResetAt: weeklyResetAt,
    resetCreditsAvailable: 2,
  });

  assert.equal(
    buildOfficialAccountResetLine(account, translate, NOW),
    `重置：5h 2h 13m (${formatQuotaResetAbsoluteText(shortResetAt)})`
      + ` · 周限额 3d 5h (${formatQuotaResetAbsoluteText(weeklyResetAt)})`
      + ' · 重置卡 2 张',
  );
});

test('buildOfficialAccountResetLine hides zero reset credits and unknown accounts', () => {
  assert.equal(
    buildOfficialAccountResetLine(buildAccount({ resetCreditsAvailable: 0 }), translate, NOW),
    null,
  );
  assert.equal(
    buildOfficialAccountResetLine(buildAccount({ resetCreditsExpiresAt: [] }), translate, NOW),
    null,
  );
  assert.equal(buildOfficialAccountResetLine(buildAccount(), translate, NOW), null);
});

test('buildOfficialAccountResetLine marks expired windows with the translated label', () => {
  const account = buildAccount({ limitWeeklyResetAt: NOW - 10 });

  assert.equal(
    buildOfficialAccountResetLine(account, translate, NOW),
    '重置：周限额 已重置',
  );
});

test('formatOfficialAccountCredits keeps credits separate from weekly allowance and reset cards', () => {
  const account = buildAccount({
    limitWeeklyText: '75%',
    resetCreditsAvailable: 2,
    credits: { hasCredits: true, unlimited: false, balance: 62500.25 },
  });
  assert.equal(formatOfficialAccountCredits(account, translate), '62500.25 积分');
  assert.equal(account.limitWeeklyText, '75%');
  assert.equal(buildOfficialAccountResetLine(account, translate, NOW), '重置：重置卡 2 张');
});

test('formatOfficialAccountCredits distinguishes absent, zero, unavailable and unlimited', () => {
  assert.equal(formatOfficialAccountCredits(buildAccount(), translate), null);
  assert.equal(formatOfficialAccountCredits(buildAccount({ credits: {} }), translate), null);
  assert.equal(formatOfficialAccountCredits(buildAccount({
    credits: { hasCredits: true, balance: 0 },
  }), translate), '0 积分');
  assert.equal(formatOfficialAccountCredits(buildAccount({
    credits: { hasCredits: false, balance: 123 },
  }), translate), '123 积分（无可用积分）');
  assert.equal(formatOfficialAccountCredits(buildAccount({
    credits: { hasCredits: false, unlimited: true, balance: 0 },
  }), translate), '不限量');
});

test('formatOfficialAccountCredits does not invent a balance for invalid or stale data', () => {
  for (const balance of [undefined, NaN, Infinity]) {
    assert.equal(formatOfficialAccountCredits(buildAccount({
      credits: { hasCredits: true, balance },
    }), translate), '可用（余额未知）');
  }
  assert.equal(formatOfficialAccountCredits(buildAccount({ credits: { balance: 12 } }), translate), '12 积分');
  assert.equal(formatOfficialAccountCredits(buildAccount({
    credits: { hasCredits: false, balance: -0.25 },
  }), translate), '-0.25 积分（无可用积分）');
  assert.equal(formatOfficialAccountCredits(buildAccount({
    credits: { hasCredits: false },
  }), translate), '无可用积分');
  assert.equal(formatOfficialAccountCredits(buildAccount({
    credits: { hasCredits: true, balance: -0.25 },
  }), translate), '-0.25 积分');
  assert.equal(formatOfficialAccountCredits(buildAccount({
    credits: { hasCredits: true, balance: 12 }, lastError: 'usage request failed',
  }), translate), null);
});

test('formatOfficialAccountCredits renders a count, not a raw float', () => {
  const render = (balance: number) => formatOfficialAccountCredits(
    buildAccount({ credits: { hasCredits: true, balance } }), translate,
  );
  // Floating-point artifacts and exponent notation must not reach the label.
  assert.equal(render(0.1 + 0.2), '0.3 积分');
  assert.equal(render(1e21), '1000000000000000000000 积分');
  // A count never gets thousands grouping, and -0 reads as 0.
  assert.equal(render(62500.25), '62500.25 积分');
  assert.equal(render(-0), '0 积分');
  // Fraction digits are bounded without rounding a whole balance away.
  assert.equal(render(1.005), '1.01 积分');
});

test('resolveActiveResetCredits filters expired entries live and sorts active expiries', () => {
  assert.equal(RESET_CREDIT_EXPIRING_SOON_SECONDS, 3 * DAY);
  const expiredIso = new Date((NOW - HOUR) * 1000).toISOString();
  const soonIso = new Date((NOW + 2 * DAY) * 1000).toISOString();
  const laterIso = new Date((NOW + 10 * DAY) * 1000).toISOString();
  const account = buildAccount({
    resetCreditsExpiresAt: [laterIso, expiredIso, null, 'not-a-date', soonIso],
  });

  const resolved = resolveActiveResetCredits(account, NOW);
  assert.ok(resolved);
  assert.equal(resolved.count, 4);
  assert.deepEqual(resolved.expiresAt, [soonIso, laterIso, null, 'not-a-date']);
  assert.equal(resolved.earliestExpiresAt, soonIso);
  assert.equal(resolved.expiringSoon, true);
  assert.equal(resolved.hasDetailedExpiries, true);
});

test('resolveActiveResetCredits treats three days as the expiring-soon boundary and keeps non-expiring cards', () => {
  const exactlyThreeDaysIso = new Date((NOW + 3 * DAY) * 1000).toISOString();
  const boundary = resolveActiveResetCredits(
    buildAccount({ resetCreditsExpiresAt: [exactlyThreeDaysIso] }),
    NOW,
  );
  assert.equal(boundary?.expiringSoon, false);

  const noExpiry = resolveActiveResetCredits(
    buildAccount({ resetCreditsExpiresAt: [null] }),
    NOW,
  );
  assert.ok(noExpiry);
  assert.equal(noExpiry.count, 1);
  assert.equal(noExpiry.earliestExpiresAt, null);
  assert.equal(noExpiry.expiringSoon, false);

  const allExpired = resolveActiveResetCredits(
    buildAccount({ resetCreditsExpiresAt: [new Date((NOW - HOUR) * 1000).toISOString()] }),
    NOW,
  );
  assert.ok(allExpired);
  assert.equal(allExpired.count, 0);
  assert.equal(allExpired.earliestExpiresAt, null);
  assert.equal(allExpired.expiringSoon, false);
});

test('resolveActiveResetCredits prefers the detailed array over the legacy count', () => {
  const emptyDetailed = resolveActiveResetCredits(
    buildAccount({ resetCreditsExpiresAt: [], resetCreditsAvailable: 2 }),
    NOW,
  );
  assert.deepEqual(emptyDetailed, {
    count: 0,
    expiresAt: [],
    earliestExpiresAt: null,
    expiringSoon: false,
    hasDetailedExpiries: true,
  });

  const fallback = resolveActiveResetCredits(
    buildAccount({ resetCreditsAvailable: 2 }),
    NOW,
  );
  assert.deepEqual(fallback, {
    count: 2,
    expiresAt: [],
    earliestExpiresAt: null,
    expiringSoon: false,
    hasDetailedExpiries: false,
  });

  const zeroFallback = resolveActiveResetCredits(
    buildAccount({ resetCreditsAvailable: 0 }),
    NOW,
  );
  assert.equal(zeroFallback?.count, 0);
  assert.equal(zeroFallback?.hasDetailedExpiries, false);

  for (const resetCreditsAvailable of [undefined, -1, NaN, Infinity]) {
    assert.equal(
      resolveActiveResetCredits(buildAccount({ resetCreditsAvailable }), NOW),
      null,
    );
  }
});

test('formatResetCreditDate uses local dates and adds the year only across years', () => {
  const sameYearDate = new Date(NOW_YEAR, 11, 28, 9, 0, 0);
  const nextYearDate = new Date(NOW_YEAR + 1, 0, 8, 10, 0, 0);
  assert.equal(formatResetCreditDate(sameYearDate.toISOString(), NOW), '12/28');
  assert.equal(
    formatResetCreditDate(nextYearDate.toISOString(), NOW),
    `${NOW_YEAR + 1}/01/08`,
  );
  assert.equal(formatResetCreditDate('not-a-date', NOW), '');
});

test('groupResetCreditExpiries merges same-day cards, labels cross-year dates and puts no-expiry last', () => {
  const sameDayMorning = new Date(NOW_YEAR, 11, 28, 9, 0, 0);
  const sameDayEvening = new Date(NOW_YEAR, 11, 28, 18, 30, 0);
  const nextYearDate = new Date(NOW_YEAR + 1, 0, 8, 10, 0, 0);
  const expiredIso = new Date((NOW - HOUR) * 1000).toISOString();

  const groups = groupResetCreditExpiries(
    [
      nextYearDate.toISOString(),
      sameDayEvening.toISOString(),
      null,
      sameDayMorning.toISOString(),
      'garbage',
      expiredIso,
    ],
    NOW,
  );

  assert.equal(groups.length, 3);
  const [sameDayGroup, crossYearGroup, noExpiryGroup] = groups;
  assert.equal(sameDayGroup.dateLabel, '12/28');
  assert.equal(sameDayGroup.isNoExpiry, false);
  assert.equal(sameDayGroup.count, 2);
  assert.equal(
    sameDayGroup.remainingText,
    formatQuotaResetRemainingText(Math.ceil(sameDayMorning.getTime() / 1000), { nowSeconds: NOW }),
  );
  assert.equal(sameDayGroup.expiringSoon, false);
  assert.equal(crossYearGroup.dateLabel, `${NOW_YEAR + 1}/01/08`);
  assert.equal(crossYearGroup.count, 1);
  assert.equal(noExpiryGroup.isNoExpiry, true);
  assert.equal(noExpiryGroup.dateLabel, null);
  assert.equal(noExpiryGroup.count, 2);
  assert.equal(noExpiryGroup.remainingText, '');
  assert.equal(noExpiryGroup.expiringSoon, false);
});

test('groupResetCreditExpiries marks a group expiring soon and formats grouped lines', () => {
  const soonIso = new Date((NOW + 2 * DAY + 5 * HOUR) * 1000).toISOString();
  const soonLabel = formatResetCreditDate(soonIso, NOW);
  const groups = groupResetCreditExpiries([soonIso, null], NOW);
  assert.equal(groups.length, 2);
  assert.equal(groups[0].expiringSoon, true);
  assert.equal(groups[0].dateLabel, soonLabel);
  assert.equal(groups[0].remainingText, '2d 5h');
  assert.equal(
    formatResetCreditGroupLine(groups[0], translate),
    `${soonLabel} 到期 · 2d 5h · 1 张`,
  );
  assert.equal(formatResetCreditGroupLine(groups[1], translate), '不会过期 · 1 张');
});

test('buildOfficialAccountResetSummary / line format one and multiple reset credit expiries', () => {
  const soonIso = new Date((NOW + 2 * DAY) * 1000).toISOString();
  const laterIso = new Date((NOW + 5 * DAY) * 1000).toISOString();
  const soonLabel = formatResetCreditDate(soonIso, NOW);
  const laterLabel = formatResetCreditDate(laterIso, NOW);

  const single = buildOfficialAccountResetSummary(
    buildAccount({ resetCreditsExpiresAt: [soonIso] }),
    translate,
    NOW,
  );
  assert.deepEqual(single?.windowSegments, []);
  assert.equal(single?.resetCredits?.count, 1);
  assert.equal(single?.resetCredits?.text, `重置卡 1 张（${soonLabel} 到期）`);
  assert.equal(single?.resetCredits?.expiringSoon, true);
  assert.equal(single?.resetCredits?.groups.length, 1);

  const multi = buildOfficialAccountResetSummary(
    buildAccount({ resetCreditsExpiresAt: [laterIso, soonIso] }),
    translate,
    NOW,
  );
  assert.equal(multi?.resetCredits?.count, 2);
  assert.equal(multi?.resetCredits?.text, `重置卡 2 张（最早 ${soonLabel} 到期）`);
  assert.equal(multi?.resetCredits?.expiringSoon, true);
  assert.equal(multi?.resetCredits?.groups.length, 2);
  assert.equal(multi?.resetCredits?.groups[0].dateLabel, soonLabel);
  assert.equal(multi?.resetCredits?.groups[1].dateLabel, laterLabel);

  const shortResetAt = NOW + 2 * HOUR + 13 * 60;
  const lineAccount = buildAccount({
    limitShortLabel: '5h',
    limit5hResetAt: shortResetAt,
    resetCreditsExpiresAt: [soonIso],
  });
  assert.equal(
    buildOfficialAccountResetLine(lineAccount, translate, NOW),
    `重置：5h 2h 13m (${formatQuotaResetAbsoluteText(shortResetAt)})`
      + ` · 重置卡 1 张（${soonLabel} 到期）`,
  );
});

test('buildOfficialAccountResetSummary hides zero reset cards and handles fallback or no-expiry cards', () => {
  assert.equal(
    buildOfficialAccountResetSummary(buildAccount({ resetCreditsAvailable: 0 }), translate, NOW),
    null,
  );
  assert.equal(
    buildOfficialAccountResetSummary(buildAccount({ resetCreditsExpiresAt: [] }), translate, NOW),
    null,
  );
  assert.equal(buildOfficialAccountResetSummary(buildAccount(), translate, NOW), null);

  const windowOnly = buildOfficialAccountResetSummary(
    buildAccount({ limitWeeklyResetAt: NOW + DAY, resetCreditsAvailable: 0 }),
    translate,
    NOW,
  );
  assert.equal(windowOnly?.resetCredits, null);
  assert.equal(windowOnly?.windowSegments.length, 1);
  assert.equal(
    buildOfficialAccountResetLine(
      buildAccount({ limitWeeklyResetAt: NOW + DAY, resetCreditsAvailable: 0 }),
      translate,
      NOW,
    ),
    `重置：周限额 1d (${formatQuotaResetAbsoluteText(NOW + DAY)})`,
  );

  const fallback = buildOfficialAccountResetSummary(
    buildAccount({ resetCreditsAvailable: 2 }),
    translate,
    NOW,
  );
  assert.equal(fallback?.resetCredits?.text, '重置卡 2 张');
  assert.deepEqual(fallback?.resetCredits?.groups, []);

  const noExpiry = buildOfficialAccountResetSummary(
    buildAccount({ resetCreditsExpiresAt: [null] }),
    translate,
    NOW,
  );
  assert.equal(noExpiry?.resetCredits?.text, '重置卡 1 张');
  assert.equal(noExpiry?.resetCredits?.groups.length, 1);
  assert.equal(noExpiry?.resetCredits?.groups[0].isNoExpiry, true);
});

test('buildOfficialAccountResetSummary includes monthly windows and expired labels', () => {
  const fullWindows = buildOfficialAccountResetSummary(
    buildAccount({
      limit5hResetAt: NOW + 2 * HOUR + 13 * 60,
      limitWeeklyResetAt: NOW + 3 * DAY + 5 * HOUR,
      limitMonthlyResetAt: NOW - 10,
    }),
    translate,
    NOW,
  );
  assert.equal(fullWindows?.resetCredits, null);
  assert.equal(fullWindows?.windowSegments.length, 3);
  assert.equal(fullWindows?.windowSegments[0], `5h 2h 13m (${formatQuotaResetAbsoluteText(NOW + 2 * HOUR + 13 * 60)})`);
  assert.equal(fullWindows?.windowSegments[1], `周限额 3d 5h (${formatQuotaResetAbsoluteText(NOW + 3 * DAY + 5 * HOUR)})`);
  assert.equal(fullWindows?.windowSegments[2], '月限额 已重置');
});
