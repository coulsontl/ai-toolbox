import assert from 'node:assert/strict';
import test from 'node:test';

import {
  privacyModelScore,
  privacyModelSelectValue,
  selectedPrivacyModelId,
  withPrivacyModelScore,
  withPrivacyModelSelected,
} from '../../../../../features/coding/gateway/utils/gatewayPrivacyModel.ts';
import type { GatewayPrivacyPolicyDraft } from '../../../../../features/coding/gateway/utils/gatewayPrivacyDraft.ts';
import type { GatewayPrivacyModelSettings } from '../../../../../services/gatewayPrivacyApi.ts';

const baseDraft: GatewayPrivacyPolicyDraft = {
  rules: { builtins: ['credentials'], custom: [], allowlist: [] },
  actions: {},
  words: [],
  words_any_case: false,
  words_whole: false,
  keep_key_shape: false,
  notify_masked: false,
  model: { enabled: true, name: null },
  model_scores: {},
  route_to: null,
};

const modelWithName = (name: string | null): GatewayPrivacyModelSettings => ({
  enabled: true,
  name,
});

test('a null model name means the built-in model', () => {
  assert.equal(selectedPrivacyModelId(modelWithName(null)), 'astrlink-guard');
  assert.equal(privacyModelSelectValue(modelWithName(null)), 'astrlink-guard');
});

test('blank model names fall back to the built-in model', () => {
  assert.equal(selectedPrivacyModelId(modelWithName('')), 'astrlink-guard');
  assert.equal(selectedPrivacyModelId(modelWithName('   ')), 'astrlink-guard');
});

test('plugin ids survive selection and are trimmed for display', () => {
  assert.equal(
    selectedPrivacyModelId(modelWithName('plugin:demo:guard')),
    'plugin:demo:guard',
  );
  assert.equal(
    privacyModelSelectValue(modelWithName(' plugin:demo:guard ')),
    'plugin:demo:guard',
  );
});

test('scores are looked up per model with a 0.8 default', () => {
  assert.equal(privacyModelScore({ 'astrlink-guard': 0.9 }, 'astrlink-guard'), 0.9);
  assert.equal(privacyModelScore({ 'plugin:demo:guard': 0.6 }, 'plugin:demo:guard'), 0.6);
  assert.equal(privacyModelScore({}, 'astrlink-guard'), 0.8);
  assert.equal(privacyModelScore({ 'astrlink-guard': 0 }, 'astrlink-guard'), 0);
});

test('a catalog default applies until the user saves a score', () => {
  assert.equal(privacyModelScore({}, 'plugin:demo:guard', 0.5), 0.5);
  assert.equal(privacyModelScore({ 'plugin:demo:guard': 0.7 }, 'plugin:demo:guard', 0.5), 0.7);
});

test('selecting the built-in model stores null and keeps the switch state', () => {
  const next = withPrivacyModelSelected(
    { ...baseDraft, model: { enabled: true, name: 'plugin:demo:guard' } },
    'astrlink-guard',
  );

  assert.deepEqual(next.model, { enabled: true, name: null });
  assert.equal(baseDraft.model.name, null);
});

test('selecting a plugin model stores its full id', () => {
  const next = withPrivacyModelSelected(baseDraft, 'plugin:demo:guard');

  assert.deepEqual(next.model, { enabled: true, name: 'plugin:demo:guard' });
  assert.equal(baseDraft.model.name, null);
});

test('score updates only touch the addressed model', () => {
  const draft: GatewayPrivacyPolicyDraft = {
    ...baseDraft,
    model_scores: { 'astrlink-guard': 0.9, 'plugin:demo:guard': 0.7 },
  };
  const next = withPrivacyModelScore(draft, 'plugin:demo:guard', 0.6);

  assert.deepEqual(next.model_scores, {
    'astrlink-guard': 0.9,
    'plugin:demo:guard': 0.6,
  });
  assert.deepEqual(draft.model_scores, {
    'astrlink-guard': 0.9,
    'plugin:demo:guard': 0.7,
  });
});
