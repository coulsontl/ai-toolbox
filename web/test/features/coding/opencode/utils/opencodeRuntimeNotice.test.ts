/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';

import {
  describeOpenCodeRuntimeHolders,
  resolveOpenCodeRuntimeRestartAction,
  shouldPromptOpenCodeRuntimeRestart,
} from '../../../../../features/coding/opencode/utils/opencodeRuntimeNotice.ts';

test('prompts when any holder is running', () => {
  assert.equal(
    shouldPromptOpenCodeRuntimeRestart({
      running: true,
      holders: ['service'],
      serviceUrl: 'http://127.0.0.1:4096',
    }),
    true,
  );
  assert.equal(
    shouldPromptOpenCodeRuntimeRestart({ running: true, holders: ['desktopApp'] }),
    true,
  );
  assert.equal(
    shouldPromptOpenCodeRuntimeRestart({
      running: true,
      holders: ['service', 'desktopApp'],
    }),
    true,
  );
});

test('stays silent when nothing is running', () => {
  assert.equal(
    shouldPromptOpenCodeRuntimeRestart({ running: false, holders: [] }),
    false,
  );
});

test('stays silent when the probe is missing or failed', () => {
  // The write succeeded; a failed probe is not evidence of stale settings, and
  // prompting here would turn a backend hiccup into user-facing noise.
  assert.equal(shouldPromptOpenCodeRuntimeRestart(null), false);
  assert.equal(shouldPromptOpenCodeRuntimeRestart(undefined), false);
});

test('the mode decides the action once a holder is running', () => {
  assert.equal(
    resolveOpenCodeRuntimeRestartAction({ running: true, holders: ['service'] }, 'prompt'),
    'prompt',
  );
  assert.equal(
    resolveOpenCodeRuntimeRestartAction({ running: true, holders: ['service'] }, 'auto'),
    'auto',
  );
  assert.equal(
    resolveOpenCodeRuntimeRestartAction({ running: true, holders: ['service'] }, 'off'),
    'none',
  );
});

test('no action in any mode when nothing holds the config', () => {
  assert.equal(
    resolveOpenCodeRuntimeRestartAction({ running: false, holders: [] }, 'prompt'),
    'none',
  );
  assert.equal(
    resolveOpenCodeRuntimeRestartAction({ running: false, holders: [] }, 'auto'),
    'none',
  );
  assert.equal(
    resolveOpenCodeRuntimeRestartAction({ running: false, holders: [] }, 'off'),
    'none',
  );
});

test('a failed probe stays silent in every mode', () => {
  // Even `auto` must not act on a probe that never answered: there is nothing
  // to restart, and a backend hiccup must not look like a holder.
  assert.equal(resolveOpenCodeRuntimeRestartAction(null, 'prompt'), 'none');
  assert.equal(resolveOpenCodeRuntimeRestartAction(null, 'auto'), 'none');
  assert.equal(resolveOpenCodeRuntimeRestartAction(undefined, 'auto'), 'none');
});

test('describes each holder kind so the prompt can tell them apart', () => {
  assert.deepEqual(describeOpenCodeRuntimeHolders([]), {
    hasService: false,
    hasDesktopApp: false,
  });
  assert.deepEqual(describeOpenCodeRuntimeHolders(['service']), {
    hasService: true,
    hasDesktopApp: false,
  });
  assert.deepEqual(describeOpenCodeRuntimeHolders(['desktopApp']), {
    hasService: false,
    hasDesktopApp: true,
  });
  assert.deepEqual(describeOpenCodeRuntimeHolders(['service', 'desktopApp']), {
    hasService: true,
    hasDesktopApp: true,
  });
});
