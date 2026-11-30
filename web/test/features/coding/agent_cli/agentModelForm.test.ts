/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';

import {
  agentModelNpmType,
  agentModelToFormValues,
  formValuesToAgentModel,
} from '../../../../features/coding/agent_cli/utils/agentModelForm.ts';
import type { AgentModel } from '../../../../services/pluginAgentsApi.ts';

test('agentModelToFormValues maps limits and capability booleans onto form fields', () => {
  const model: AgentModel = {
    id: 'claude-sonnet-5',
    name: 'Claude Sonnet 5',
    maxContextTokens: 200000,
    maxOutputTokens: 64000,
    supportsImages: true,
    supportsThinking: true,
  };
  assert.deepEqual(agentModelToFormValues(model), {
    id: 'claude-sonnet-5',
    name: 'Claude Sonnet 5',
    contextLimit: 200000,
    outputLimit: 64000,
    attachment: true,
    reasoning: true,
  });
});

test('agentModelToFormValues turns null limits into undefined form values', () => {
  const model: AgentModel = {
    id: 'plain',
    name: 'Plain',
    maxContextTokens: null,
    maxOutputTokens: null,
    supportsImages: false,
    supportsThinking: false,
  };
  assert.deepEqual(agentModelToFormValues(model), {
    id: 'plain',
    name: 'Plain',
    contextLimit: undefined,
    outputLimit: undefined,
    attachment: false,
    reasoning: false,
  });
});

test('formValuesToAgentModel trims values and falls back to the id for an empty name', () => {
  const model = formValuesToAgentModel({
    id: '  claude-sonnet-5  ',
    name: '   ',
    contextLimit: 200000,
    outputLimit: 64000,
    attachment: true,
    reasoning: false,
  });
  assert.deepEqual(model, {
    id: 'claude-sonnet-5',
    name: 'claude-sonnet-5',
    maxContextTokens: 200000,
    maxOutputTokens: 64000,
    supportsImages: true,
    supportsThinking: false,
  });
});

test('formValuesToAgentModel keeps a trimmed name and turns missing values into null/false', () => {
  const model = formValuesToAgentModel({
    id: 'model-a',
    name: '  Model A  ',
    contextLimit: undefined,
    outputLimit: undefined,
    reasoning: undefined,
  });
  assert.deepEqual(model, {
    id: 'model-a',
    name: 'Model A',
    maxContextTokens: null,
    maxOutputTokens: null,
    supportsImages: false,
    supportsThinking: false,
  });
});

test('formValuesToAgentModel tolerates an untouched (undefined) name field', () => {
  // The shared form's `nameRequired={false}` leaves an untouched input
  // undefined, so the mapper must not assume a string.
  const model = formValuesToAgentModel(
    { id: 'model-b' } as Parameters<typeof formValuesToAgentModel>[0],
  );
  assert.deepEqual(model, {
    id: 'model-b',
    name: 'model-b',
    maxContextTokens: null,
    maxOutputTokens: null,
    supportsImages: false,
    supportsThinking: false,
  });
});

test('agentModelNpmType picks the preset catalogue for each API format', () => {
  assert.equal(agentModelNpmType('anthropic'), '@ai-sdk/anthropic');
  assert.equal(agentModelNpmType('gemini'), '@ai-sdk/google');
  assert.equal(agentModelNpmType('openai_chat'), '@ai-sdk/openai');
  assert.equal(agentModelNpmType('openai_responses'), '@ai-sdk/openai');
});
