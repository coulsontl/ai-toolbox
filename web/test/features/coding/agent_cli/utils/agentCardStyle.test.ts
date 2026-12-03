/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';

import { resolveAgentCardStyle } from '../../../../../features/coding/agent_cli/utils/agentCardStyle.ts';

/**
 * `OpenCodeStyleCard` deliberately has no header apply/gateway actions, so an
 * `opencode` declaration is only usable for `multi_catalog`. The two apply
 * modes fall back to the Codex style, which owns those header actions.
 */
test('multi_catalog keeps the declared opencode style', () => {
  assert.equal(resolveAgentCardStyle('opencode', 'multi_catalog'), 'opencode');
});

test('opencode falls back to the codex style under the apply modes', () => {
  assert.equal(resolveAgentCardStyle('opencode', 'single_active'), 'codex');
  assert.equal(resolveAgentCardStyle('opencode', 'gateway_only'), 'codex');
});

test('claude and codex declarations are never rewritten', () => {
  for (const mode of ['gateway_only', 'single_active', 'multi_catalog'] as const) {
    assert.equal(resolveAgentCardStyle('claude', mode), 'claude');
    assert.equal(resolveAgentCardStyle('codex', mode), 'codex');
  }
});
