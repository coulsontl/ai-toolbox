/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';

import {
  DEFAULT_CHECKIN_END_TIME,
  DEFAULT_CHECKIN_START_TIME,
  buildPlanWindowPreviewGroups,
  findProviderPlanConflicts,
  formatBeijingDateTime,
  formatBeijingShortTime,
  formatHhmm,
  normalizeWindowLabel,
  parseHhmm,
  resolvePlanProviderWindow,
  summarizeCheckinHeaderBadge,
} from '../../../../../features/coding/plugins/utils/checkinHelpers.ts';

test('parseHhmm accepts strict HH:mm values and rejects malformed input', () => {
  assert.equal(parseHhmm('07:00'), 420);
  assert.equal(parseHhmm('00:00'), 0);
  assert.equal(parseHhmm('23:59'), 1439);
  assert.equal(parseHhmm(' 12:30 '), 750);
  assert.equal(parseHhmm('7:00'), null);
  assert.equal(parseHhmm('07:0'), null);
  assert.equal(parseHhmm('24:00'), null);
  assert.equal(parseHhmm('07:60'), null);
  assert.equal(parseHhmm('12-30'), null);
  assert.equal(parseHhmm('noon'), null);
  assert.equal(parseHhmm(''), null);
});

test('formatHhmm pads values and clamps to the last minute of the day', () => {
  assert.equal(formatHhmm(0), '00:00');
  assert.equal(formatHhmm(420), '07:00');
  assert.equal(formatHhmm(1439), '23:59');
  assert.equal(formatHhmm(5000), '23:59');
  assert.equal(formatHhmm(-20), '00:00');
  assert.equal(formatHhmm(Number.NaN), '00:00');
});

test('resolvePlanProviderWindow matches backend duration and clamping rules', () => {
  assert.equal(DEFAULT_CHECKIN_START_TIME, '07:00');
  assert.equal(DEFAULT_CHECKIN_END_TIME, '07:30');

  assert.deepEqual(resolvePlanProviderWindow('07:00', '07:30'), {
    start: '07:00',
    end: '07:30',
  });
  // A custom start keeps the plan's window duration.
  assert.deepEqual(resolvePlanProviderWindow('07:00', '07:30', '09:15'), {
    start: '09:15',
    end: '09:45',
  });
  // Clamped to 23:59 near midnight.
  assert.deepEqual(resolvePlanProviderWindow('07:00', '07:30', '23:45'), {
    start: '23:45',
    end: '23:59',
  });
  // Empty / invalid custom values fall back to the plan window.
  assert.deepEqual(resolvePlanProviderWindow('07:00', '07:30', ''), {
    start: '07:00',
    end: '07:30',
  });
  assert.deepEqual(resolvePlanProviderWindow('07:00', '07:30', 'bad'), {
    start: '07:00',
    end: '07:30',
  });
  // Zero-width plan windows stay a single fixed time.
  assert.deepEqual(resolvePlanProviderWindow('08:00', '08:00', '10:00'), {
    start: '10:00',
    end: '10:00',
  });
  // Invalid plan times fall back to 07:00-07:30; inverted ranges collapse.
  assert.deepEqual(resolvePlanProviderWindow('bad', 'bad'), {
    start: '07:00',
    end: '07:30',
  });
  assert.deepEqual(resolvePlanProviderWindow('09:00', '08:00'), {
    start: '09:00',
    end: '09:00',
  });
});

test('normalizeWindowLabel converts backend ranges to en dash display', () => {
  assert.equal(normalizeWindowLabel('07:00-07:30'), '07:00–07:30');
  assert.equal(normalizeWindowLabel('07:00–07:30'), '07:00–07:30');
  assert.equal(normalizeWindowLabel('  '), '');
  assert.equal(normalizeWindowLabel(null), '');
  assert.equal(normalizeWindowLabel('custom'), 'custom');
});

test('buildPlanWindowPreviewGroups groups selected channels by effective window', () => {
  const providers = [
    { providerId: 'beta', name: 'Beta', customStartTime: '09:15' },
    { providerId: 'alpha', name: 'Alpha', customStartTime: null },
    { providerId: 'gamma', customStartTime: '09:15' },
    { providerId: 'alpha', name: 'Alpha duplicate' },
    { providerId: 'delta', name: 'Delta', customStartTime: '09:10' },
  ];

  const groups = buildPlanWindowPreviewGroups('07:00', '07:30', providers);
  assert.deepEqual(groups, [
    {
      windowStart: '07:00',
      windowEnd: '07:30',
      label: '07:00–07:30',
      providerIds: ['alpha'],
      providers: [{ providerId: 'alpha', name: 'Alpha' }],
    },
    {
      windowStart: '09:10',
      windowEnd: '09:40',
      label: '09:10–09:40',
      providerIds: ['delta'],
      providers: [{ providerId: 'delta', name: 'Delta' }],
    },
    {
      windowStart: '09:15',
      windowEnd: '09:45',
      label: '09:15–09:45',
      providerIds: ['beta', 'gamma'],
      providers: [
        { providerId: 'beta', name: 'Beta' },
        { providerId: 'gamma', name: 'gamma' },
      ],
    },
  ]);
});

test('buildPlanWindowPreviewGroups keeps a zero-width window in one group', () => {
  const groups = buildPlanWindowPreviewGroups('08:00', '08:00', [
    { providerId: 'one', name: 'One' },
    { providerId: 'two', name: 'Two', customStartTime: '08:00' },
  ]);
  assert.equal(groups.length, 1);
  assert.equal(groups[0].label, '08:00–08:00');
  assert.deepEqual(groups[0].providerIds, ['one', 'two']);
  assert.deepEqual(buildPlanWindowPreviewGroups('07:00', '07:30', []), []);
});

test('findProviderPlanConflicts reports owners from other plans only', () => {
  const plans = [
    {
      id: 'plan-a',
      name: '清晨计划',
      startTime: '07:00',
      endTime: '07:30',
      providers: [{ providerId: 'alpha' }, { providerId: 'beta', customStartTime: '08:00' }],
    },
    {
      id: 'plan-b',
      name: '',
      startTime: '12:00',
      endTime: '12:30',
      providers: [{ providerId: 'gamma' }],
    },
  ];

  // Editing plan-a: alpha / beta are already ours, only gamma conflicts.
  assert.deepEqual(
    findProviderPlanConflicts(plans, 'plan-a', ['alpha', 'beta', 'gamma', 'delta']),
    { gamma: { planId: 'plan-b', planName: '' } },
  );

  // Creating a new plan: every selected provider currently lives elsewhere.
  assert.deepEqual(
    findProviderPlanConflicts(plans, null, [' alpha ', 'beta', 'gamma', 'missing']),
    {
      alpha: { planId: 'plan-a', planName: '清晨计划' },
      beta: { planId: 'plan-a', planName: '清晨计划' },
      gamma: { planId: 'plan-b', planName: '' },
    },
  );

  assert.deepEqual(findProviderPlanConflicts(plans, null, []), {});
});

test('formatBeijingShortTime and formatBeijingDateTime use UTC+8 regardless of local zone', () => {
  assert.equal(formatBeijingShortTime('2026-12-19T07:05:00+08:00'), '12/19 07:05');
  // 23:30 UTC is already the next day in Beijing.
  assert.equal(formatBeijingShortTime('2026-12-19T23:30:00Z'), '12/20 07:30');
  assert.equal(formatBeijingDateTime('2026-12-19T23:30:09Z'), '2026-12-20 07:30:09');
  assert.equal(formatBeijingShortTime(null), '');
  assert.equal(formatBeijingShortTime(''), '');
  assert.equal(formatBeijingShortTime('not-a-date'), '');
  assert.equal(formatBeijingDateTime(undefined), '');
});

test('summarizeCheckinHeaderBadge reports progress, next run and active state', () => {
  assert.equal(summarizeCheckinHeaderBadge(null), null);

  const activeSnapshot = {
    config: { enabled: true },
    nextRunAt: '2026-12-19T07:14:30+08:00',
    todayTotalAccounts: 4,
    todayCompletedAccounts: 2,
    todayFailedAccounts: 1,
    plans: [
      { plan: { enabled: true }, totalAccounts: 3 },
      { plan: { enabled: false }, totalAccounts: 1 },
    ],
  };
  assert.deepEqual(summarizeCheckinHeaderBadge(activeSnapshot), {
    active: true,
    enabled: true,
    todayCompleted: 2,
    todayTotal: 4,
    todayFailed: 1,
    nextRunAt: '2026-12-19T07:14:30+08:00',
    nextRunShort: '12/19 07:14',
  });

  const pausedSnapshot = {
    ...activeSnapshot,
    config: { enabled: false },
    nextRunAt: null,
  };
  assert.deepEqual(summarizeCheckinHeaderBadge(pausedSnapshot), {
    active: false,
    enabled: false,
    todayCompleted: 2,
    todayTotal: 4,
    todayFailed: 1,
    nextRunAt: null,
    nextRunShort: '',
  });

  const noAccountsSnapshot = {
    ...activeSnapshot,
    plans: [{ plan: { enabled: true }, totalAccounts: 0 }],
  };
  const noAccountsSummary = summarizeCheckinHeaderBadge(noAccountsSnapshot);
  assert.equal(noAccountsSummary?.enabled, true);
  assert.equal(noAccountsSummary?.active, false);

  const disabledPlanSnapshot = {
    ...activeSnapshot,
    plans: [{ plan: { enabled: false }, totalAccounts: 5 }],
  };
  assert.equal(summarizeCheckinHeaderBadge(disabledPlanSnapshot)?.active, false);
});
