import assert from 'node:assert/strict';
import test from 'node:test';

import { resolveClaudeModelDisplayName } from '../../../../../features/coding/claudecode/utils/claudeModelDisplayName.ts';

test('resolveClaudeModelDisplayName prefers the alias of the matching id', () => {
  const candidates = [
    { id: 'deepseek-v4-pro', name: 'DeepSeek V4 Pro' },
    { id: 'deepseek-v4-flash', name: 'DeepSeek V4 Flash' },
  ];

  assert.equal(resolveClaudeModelDisplayName('deepseek-v4-flash', candidates), 'DeepSeek V4 Flash');
});

test('resolveClaudeModelDisplayName falls back to the id when the name is the id', () => {
  const candidates = [{ id: 'claude-sonnet-5', name: 'claude-sonnet-5' }];

  assert.equal(resolveClaudeModelDisplayName('claude-sonnet-5', candidates), 'claude-sonnet-5');
});

test('resolveClaudeModelDisplayName falls back to the id when the name is empty or missing', () => {
  const candidates = [
    { id: 'blank-name', name: '   ' },
    { id: 'missing-name' },
  ];

  assert.equal(resolveClaudeModelDisplayName('blank-name', candidates), 'blank-name');
  assert.equal(resolveClaudeModelDisplayName('missing-name', candidates), 'missing-name');
});

test('resolveClaudeModelDisplayName falls back to the id when no candidate matches', () => {
  const candidates = [{ id: 'known-model', name: 'Known Model' }];

  assert.equal(resolveClaudeModelDisplayName('unknown-model', candidates), 'unknown-model');
});

test('resolveClaudeModelDisplayName trims whitespace around the alias', () => {
  const candidates = [{ id: 'spaced-model', name: '  Spaced Model  ' }];

  assert.equal(resolveClaudeModelDisplayName('spaced-model', candidates), 'Spaced Model');
});

test('resolveClaudeModelDisplayName matches ids exactly, not case-insensitively', () => {
  const candidates = [{ id: 'Claude-Sonnet', name: 'Claude Sonnet Alias' }];

  // Ids are opaque upstream keys; a case-insensitive match would attach the
  // alias of one model to a different id.
  assert.equal(resolveClaudeModelDisplayName('claude-sonnet', candidates), 'claude-sonnet');
  assert.equal(resolveClaudeModelDisplayName('Claude-Sonnet', candidates), 'Claude Sonnet Alias');
});
