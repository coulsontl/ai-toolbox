/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';

import {
  extractHermesProviderFromCcSwitch,
  parseCcSwitchEnv,
} from '../../../../../features/coding/hermes/utils/importMapping.ts';
import { updatePresetModels, type PresetModel } from '../../../../../constants/presetModels.ts';
import type { CcSwitchProviderCandidate } from '../../../../../services/ccSwitchApi.ts';

const presetFixtures: Record<string, PresetModel[]> = {
  '@ai-sdk/anthropic': [
    {
      id: 'claude-sonnet-4-6',
      name: 'Claude Sonnet 4.6',
      contextLimit: 200000,
      outputLimit: 64000,
      reasoning: true,
    },
    {
      id: 'claude-opus-4-8',
      name: 'Claude Opus 4.8',
      contextLimit: 1000000,
      outputLimit: 128000,
      reasoning: true,
    },
  ],
};

updatePresetModels(presetFixtures);

const candidate = (
  settingsConfig: string | Record<string, unknown>
): CcSwitchProviderCandidate =>
  ({
    providerId: 'ccs:claude:deepseek',
    rawId: 'deepseek',
    name: 'DeepSeek',
    appType: 'claude',
    settingsConfig,
    extraSettingsConfig: '{}',
    sourceProviderId: 'ccs:claude:deepseek',
  }) as CcSwitchProviderCandidate;

test('extractHermesProviderFromCcSwitch maps env to provider fields', () => {
  const provider = extractHermesProviderFromCcSwitch(
    candidate({
      env: {
        ANTHROPIC_BASE_URL: 'https://api.deepseek.com',
        ANTHROPIC_AUTH_TOKEN: 'sk-test',
      },
    })
  );
  assert.deepEqual(provider, {
    api_mode: 'anthropic',
    base_url: 'https://api.deepseek.com',
    api_key: 'sk-test',
    models: [],
    display_name: 'DeepSeek',
  });
});

test('extractHermesProviderFromCcSwitch falls back to ANTHROPIC_API_KEY', () => {
  const provider = extractHermesProviderFromCcSwitch(
    candidate({
      env: { ANTHROPIC_BASE_URL: 'https://api.deepseek.com', ANTHROPIC_API_KEY: 'sk-alt' },
    })
  );
  assert.equal(provider?.api_key, 'sk-alt');
});

test('extractHermesProviderFromCcSwitch returns null without base url or key', () => {
  assert.equal(extractHermesProviderFromCcSwitch(candidate({ env: {} })), null);
  assert.equal(extractHermesProviderFromCcSwitch(candidate('{ invalid !!')), null);
});

test('extractHermesProviderFromCcSwitch builds enriched models from env model ids', () => {
  const provider = extractHermesProviderFromCcSwitch(
    candidate({
      env: {
        ANTHROPIC_BASE_URL: 'https://api.deepseek.com',
        ANTHROPIC_AUTH_TOKEN: 'sk-test',
        ANTHROPIC_MODEL: 'claude-sonnet-4-6',
        ANTHROPIC_DEFAULT_SONNET_MODEL: ' claude-sonnet-4-6 ',
        ANTHROPIC_DEFAULT_OPUS_MODEL: 'claude-opus-4-8[1m]',
        ANTHROPIC_DEFAULT_HAIKU_MODEL: '  ',
        CLAUDE_CODE_SUBAGENT_MODEL: 'unknown-model',
        ANTHROPIC_CUSTOM_MODEL_OPTION: 'claude-sonnet-4-6',
      },
    })
  );
  assert.deepEqual(provider?.models, [
    {
      id: 'claude-sonnet-4-6',
      name: 'Claude Sonnet 4.6',
      context_length: 200000,
      max_tokens: 64000,
      reasoning: true,
    },
    {
      id: 'claude-opus-4-8[1m]',
      name: 'Claude Opus 4.8',
      context_length: 1000000,
      max_tokens: 128000,
      reasoning: true,
    },
    {
      id: 'unknown-model',
      name: 'unknown-model',
    },
  ]);
});

test('parseCcSwitchEnv accepts a JSON string settings_config', () => {
  const env = parseCcSwitchEnv(
    candidate('{"env":{"ANTHROPIC_BASE_URL":"https://x"}}')
  );
  assert.deepEqual(env, { ANTHROPIC_BASE_URL: 'https://x' });
});