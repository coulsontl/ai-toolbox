/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';

import {
  buildCaptchaDraftFeedbackKey,
  isCaptchaApiKeyMissing,
  type CaptchaDraftFeedbackSnapshot,
} from '../../../../../features/coding/plugins/utils/captchaSettingsHelpers.ts';

test('isCaptchaApiKeyMissing requires a usable key only while enabled', () => {
  // Enabled with no saved key and an empty input.
  assert.equal(
    isCaptchaApiKeyMissing({
      enabled: true,
      hasSavedApiKey: false,
      apiKeyInput: '',
      clearSavedApiKey: false,
    }),
    true,
  );
  // Whitespace-only input counts as empty.
  assert.equal(
    isCaptchaApiKeyMissing({
      enabled: true,
      hasSavedApiKey: false,
      apiKeyInput: '   ',
      clearSavedApiKey: false,
    }),
    true,
  );
  // Saved key kept and input left blank is valid.
  assert.equal(
    isCaptchaApiKeyMissing({
      enabled: true,
      hasSavedApiKey: true,
      apiKeyInput: '',
      clearSavedApiKey: false,
    }),
    false,
  );
  // Saved key + clear toggled + blank input must require a new key.
  assert.equal(
    isCaptchaApiKeyMissing({
      enabled: true,
      hasSavedApiKey: true,
      apiKeyInput: '',
      clearSavedApiKey: true,
    }),
    true,
  );
  // Clearing a saved key is fine when a replacement key is typed.
  assert.equal(
    isCaptchaApiKeyMissing({
      enabled: true,
      hasSavedApiKey: true,
      apiKeyInput: ' new-key ',
      clearSavedApiKey: true,
    }),
    false,
  );
  // Disabled drafts never require a key.
  assert.equal(
    isCaptchaApiKeyMissing({
      enabled: false,
      hasSavedApiKey: false,
      apiKeyInput: '',
      clearSavedApiKey: false,
    }),
    false,
  );
  assert.equal(
    isCaptchaApiKeyMissing({
      enabled: false,
      hasSavedApiKey: true,
      apiKeyInput: '',
      clearSavedApiKey: true,
    }),
    false,
  );
  // No saved key but a new key is typed.
  assert.equal(
    isCaptchaApiKeyMissing({
      enabled: true,
      hasSavedApiKey: false,
      apiKeyInput: 'new-key',
      clearSavedApiKey: false,
    }),
    false,
  );
});

const baseSnapshot: CaptchaDraftFeedbackSnapshot = {
  enabled: true,
  baseUrl: 'https://captcha.example.com',
  apiKey: '',
  clearApiKey: false,
  timeoutSecs: 60,
  proxySelection: { mode: 'inherit', proxyId: null },
};

test('buildCaptchaDraftFeedbackKey stays stable for identical drafts', () => {
  const baseKey = buildCaptchaDraftFeedbackKey(baseSnapshot);
  const equivalent = buildCaptchaDraftFeedbackKey({
    ...baseSnapshot,
    proxySelection: { mode: 'inherit', proxyId: null },
  });
  assert.equal(equivalent, baseKey);
  assert.equal(buildCaptchaDraftFeedbackKey(baseSnapshot), baseKey);
});

test('buildCaptchaDraftFeedbackKey changes when any feedback-relevant field changes', () => {
  const baseKey = buildCaptchaDraftFeedbackKey(baseSnapshot);
  const variations: CaptchaDraftFeedbackSnapshot[] = [
    { ...baseSnapshot, enabled: false },
    { ...baseSnapshot, baseUrl: 'https://other.example.com' },
    { ...baseSnapshot, apiKey: 'sk-new' },
    { ...baseSnapshot, clearApiKey: true },
    { ...baseSnapshot, timeoutSecs: 90 },
    { ...baseSnapshot, timeoutSecs: null },
    { ...baseSnapshot, proxySelection: { mode: 'direct', proxyId: null } },
    { ...baseSnapshot, proxySelection: { mode: 'profile', proxyId: 'proxy-1' } },
  ];
  for (const variation of variations) {
    assert.notEqual(
      buildCaptchaDraftFeedbackKey(variation),
      baseKey,
      `expected a different key for ${JSON.stringify(variation)}`,
    );
  }
});

test('buildCaptchaDraftFeedbackKey distinguishes profile ids', () => {
  const first = buildCaptchaDraftFeedbackKey({
    ...baseSnapshot,
    proxySelection: { mode: 'profile', proxyId: 'proxy-1' },
  });
  const second = buildCaptchaDraftFeedbackKey({
    ...baseSnapshot,
    proxySelection: { mode: 'profile', proxyId: 'proxy-2' },
  });
  const missing = buildCaptchaDraftFeedbackKey({
    ...baseSnapshot,
    proxySelection: { mode: 'profile', proxyId: null },
  });
  assert.notEqual(first, second);
  assert.notEqual(first, missing);
});
