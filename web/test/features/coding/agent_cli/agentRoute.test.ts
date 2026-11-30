/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';

import {
  agentIdFromPathname,
  resolveAgentId,
} from '../../../../features/coding/agent_cli/utils/agentRoute.ts';

test('agentIdFromPathname reads the id from a plugin agent route', () => {
  assert.equal(agentIdFromPathname('/coding/agent/antigravity_app'), 'antigravity_app');
  assert.equal(agentIdFromPathname('/coding/agent/foo/extra'), 'foo');
  assert.equal(agentIdFromPathname('/coding/agent/a%20b'), 'a b');
});

test('agentIdFromPathname returns an empty id outside plugin agent routes', () => {
  assert.equal(agentIdFromPathname('/coding/antigravity'), '');
  assert.equal(agentIdFromPathname('/coding/agent/'), '');
  assert.equal(agentIdFromPathname('/coding/agent'), '');
});

test('resolveAgentId keeps the previous agent while another tab is active', () => {
  // KeepAlive leaves the page mounted; switching to the native agy tab must
  // not turn its agent-scoped services into `agent:` with an empty id.
  assert.equal(resolveAgentId('/coding/antigravity', 'antigravity_app'), 'antigravity_app');
  assert.equal(resolveAgentId('/coding/codex', 'antigravity_app'), 'antigravity_app');
  assert.equal(resolveAgentId('/coding/antigravity', ''), '');
});

test('resolveAgentId follows a real switch between plugin agents', () => {
  assert.equal(resolveAgentId('/coding/agent/other_agent', 'antigravity_app'), 'other_agent');
  assert.equal(resolveAgentId('/coding/agent/antigravity_app', ''), 'antigravity_app');
});
