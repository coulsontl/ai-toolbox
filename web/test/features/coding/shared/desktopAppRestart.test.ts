/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';

import {
  DEFAULT_CLAUDE_DESKTOP_RESTART_MODE,
  normalizeClaudeDesktopRestartMode,
  resolveDesktopAppRestartAction,
  shouldConfirmDesktopAppRestart,
  shouldOfferDesktopAppRestart,
  type ClaudeDesktopRestartMode,
} from '../../../../features/coding/shared/desktopAppRestart/desktopAppRestart.ts';

test('offers a restart only when the desktop app is supported and installed', () => {
  assert.equal(
    shouldOfferDesktopAppRestart({ supported: true, installed: true, running: false }),
    true,
  );
  assert.equal(
    shouldOfferDesktopAppRestart({ supported: true, installed: true, running: true }),
    true,
  );
  assert.equal(
    shouldOfferDesktopAppRestart({ supported: true, installed: false, running: false }),
    false,
  );
  assert.equal(
    shouldOfferDesktopAppRestart({ supported: false, installed: true, running: true }),
    false,
  );
  assert.equal(shouldOfferDesktopAppRestart(null), false);
  assert.equal(shouldOfferDesktopAppRestart(undefined), false);
});

test('the default restart mode is prompt', () => {
  assert.equal(DEFAULT_CLAUDE_DESKTOP_RESTART_MODE, 'prompt');
});

test('normalization keeps every known mode', () => {
  for (const mode of ['prompt', 'auto', 'off'] as const) {
    assert.equal(normalizeClaudeDesktopRestartMode(mode), mode);
  }
});

test('normalization falls back to prompt for unknown values', () => {
  for (const value of [undefined, null, '', 'sometimes', true, false, 0, 1, {}, []]) {
    assert.equal(normalizeClaudeDesktopRestartMode(value), 'prompt');
  }
});

const modes: ClaudeDesktopRestartMode[] = ['prompt', 'auto', 'off'];

test('no action when the app is not running, installed or supported', () => {
  const inactiveStatuses = [
    { supported: true, installed: true, running: false },
    { supported: true, installed: false, running: true },
    { supported: false, installed: true, running: true },
  ];

  for (const status of inactiveStatuses) {
    for (const mode of modes) {
      assert.equal(resolveDesktopAppRestartAction(status, mode), 'none');
    }
  }
});

test('a failed or missing probe stays silent in every mode', () => {
  for (const mode of modes) {
    assert.equal(resolveDesktopAppRestartAction(null, mode), 'none');
    assert.equal(resolveDesktopAppRestartAction(undefined, mode), 'none');
  }
});

test('the mode decides the action once the app is running', () => {
  const runningStatus = { supported: true, installed: true, running: true };

  assert.equal(resolveDesktopAppRestartAction(runningStatus, 'prompt'), 'prompt');
  assert.equal(resolveDesktopAppRestartAction(runningStatus, 'auto'), 'auto');
  assert.equal(resolveDesktopAppRestartAction(runningStatus, 'off'), 'none');
});

test('manual restart confirms only while the app is running', () => {
  assert.equal(shouldConfirmDesktopAppRestart({ running: true }), true);
  // A closed app is simply launched; there is no conversation to interrupt.
  assert.equal(shouldConfirmDesktopAppRestart({ running: false }), false);
  assert.equal(shouldConfirmDesktopAppRestart(null), false);
  assert.equal(shouldConfirmDesktopAppRestart(undefined), false);
});
