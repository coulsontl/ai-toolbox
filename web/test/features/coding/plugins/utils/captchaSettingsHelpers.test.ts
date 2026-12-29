/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';

import {
  buildCaptchaSettingsFeedbackKey,
  isCaptchaEnabledWithoutService,
  type CaptchaSettingsFeedbackSnapshot,
} from '../../../../../features/coding/plugins/utils/captchaSettingsHelpers.ts';
import { createCustomCaptchaServiceDraft } from '../../../../../features/coding/plugins/utils/captchaServiceHelpers.ts';

const buildSnapshot = (
  overrides: Partial<CaptchaSettingsFeedbackSnapshot> = {},
): CaptchaSettingsFeedbackSnapshot => ({
  enabled: true,
  proxySelection: { mode: 'inherit', proxyId: null },
  services: [createCustomCaptchaServiceDraft('draft-1', 'Custom')],
  ...overrides,
});

test('isCaptchaEnabledWithoutService requires the global switch and at least one enabled service', () => {
  assert.equal(isCaptchaEnabledWithoutService(true, []), true);
  assert.equal(isCaptchaEnabledWithoutService(true, [{ enabled: false }]), true);
  assert.equal(isCaptchaEnabledWithoutService(true, [{ enabled: false }, { enabled: true }]), false);
  assert.equal(isCaptchaEnabledWithoutService(false, []), false);
  assert.equal(isCaptchaEnabledWithoutService(false, [{ enabled: false }]), false);
});

test('buildCaptchaSettingsFeedbackKey stays stable for identical settings drafts', () => {
  const base = buildCaptchaSettingsFeedbackKey(buildSnapshot());
  assert.equal(buildCaptchaSettingsFeedbackKey(buildSnapshot()), base);
});

test('buildCaptchaSettingsFeedbackKey changes for global or service draft edits', () => {
  const base = buildCaptchaSettingsFeedbackKey(buildSnapshot());
  const service = createCustomCaptchaServiceDraft('draft-1', 'Custom');
  const editedService = {
    ...service,
    turnstile: {
      ...service.turnstile,
      submit: { ...service.turnstile.submit, url: '{{baseUrl}}/v2/turnstile' },
    },
  };

  const variations: CaptchaSettingsFeedbackSnapshot[] = [
    buildSnapshot({ enabled: false }),
    buildSnapshot({ proxySelection: { mode: 'system', proxyId: null } }),
    buildSnapshot({ proxySelection: { mode: 'direct', proxyId: null } }),
    buildSnapshot({ proxySelection: { mode: 'profile', proxyId: 'proxy-1' } }),
    buildSnapshot({ services: [] }),
    buildSnapshot({ services: [editedService] }),
  ];

  for (const variation of variations) {
    assert.notEqual(
      buildCaptchaSettingsFeedbackKey(variation),
      base,
      `expected a different key for ${JSON.stringify(variation.proxySelection)}`,
    );
  }
});

test('buildCaptchaSettingsFeedbackKey distinguishes profile ids', () => {
  const first = buildCaptchaSettingsFeedbackKey(buildSnapshot({
    proxySelection: { mode: 'profile', proxyId: 'proxy-1' },
  }));
  const second = buildCaptchaSettingsFeedbackKey(buildSnapshot({
    proxySelection: { mode: 'profile', proxyId: 'proxy-2' },
  }));
  const missing = buildCaptchaSettingsFeedbackKey(buildSnapshot({
    proxySelection: { mode: 'profile', proxyId: null },
  }));
  assert.notEqual(first, second);
  assert.notEqual(first, missing);
});
