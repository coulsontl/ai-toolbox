/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';

import {
  hasAuthorizationUrl,
  isSelectPromptMissing,
} from '../../../../../features/coding/plugins/utils/pluginLoginHelpers.ts';

test('isSelectPromptMissing only blocks empty select prompts', () => {
  assert.equal(isSelectPromptMissing('select', ''), true);
  assert.equal(isSelectPromptMissing('select', '   '), true);
  assert.equal(isSelectPromptMissing('select', 'importModelKey'), false);
  assert.equal(isSelectPromptMissing('text', ''), false);
  assert.equal(isSelectPromptMissing('password', ''), false);
});

test('hasAuthorizationUrl is false for browser-less oauth flows', () => {
  assert.equal(hasAuthorizationUrl(''), false);
  assert.equal(hasAuthorizationUrl('   '), false);
  assert.equal(hasAuthorizationUrl(null), false);
  assert.equal(hasAuthorizationUrl(undefined), false);
  assert.equal(hasAuthorizationUrl('https://example.com/authorize'), true);
});
