/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';

import {
  DEFAULT_ANTIGRAVITY_PROCESS_RESTART_MODE,
  normalizeAntigravityProcessRestartMode,
  resolveAntigravityProcessRestartAction,
  type AntigravityProcessRestartMode,
} from '../../utils/antigravityProcessRestartMode.ts';

test('the default mode is prompt', () => {
  assert.equal(DEFAULT_ANTIGRAVITY_PROCESS_RESTART_MODE, 'prompt');
});

test('normalization keeps every known mode', () => {
  for (const mode of ['prompt', 'auto', 'off'] as const) {
    assert.equal(normalizeAntigravityProcessRestartMode(mode), mode);
  }
});

test('normalization falls back to prompt for unknown values', () => {
  for (const value of [undefined, null, '', 'sometimes', true, false, 0, 1, {}, []]) {
    assert.equal(normalizeAntigravityProcessRestartMode(value), 'prompt');
  }
});

const modes: AntigravityProcessRestartMode[] = ['prompt', 'auto', 'off'];

test('no action when neither process is running', () => {
  const idle = { cliRunning: false, desktopRunning: false };
  for (const mode of modes) {
    assert.equal(resolveAntigravityProcessRestartAction(idle, mode), 'none');
  }
});

test('a failed or missing probe stays silent in every mode', () => {
  for (const mode of modes) {
    assert.equal(resolveAntigravityProcessRestartAction(null, mode), 'none');
    assert.equal(resolveAntigravityProcessRestartAction(undefined, mode), 'none');
  }
});

test('the mode decides the action once a process is running', () => {
  const runningStatuses = [
    { cliRunning: true, desktopRunning: false },
    { cliRunning: false, desktopRunning: true },
    { cliRunning: true, desktopRunning: true },
  ];

  for (const status of runningStatuses) {
    assert.equal(resolveAntigravityProcessRestartAction(status, 'prompt'), 'prompt');
    assert.equal(resolveAntigravityProcessRestartAction(status, 'auto'), 'auto');
    assert.equal(resolveAntigravityProcessRestartAction(status, 'off'), 'none');
  }
});
