/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';

import {
  resolveDesktopAppRestartConfirmation,
  shouldConfirmDesktopAppRestart,
  shouldOfferDesktopAppRestart,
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

test('confirms a standalone restart only while running and confirmation is enabled', () => {
  assert.equal(shouldConfirmDesktopAppRestart({ running: true }, true), true);
  assert.equal(shouldConfirmDesktopAppRestart({ running: true }, false), false);
  // A closed app is simply launched; there is no conversation to interrupt.
  assert.equal(shouldConfirmDesktopAppRestart({ running: false }, true), false);
  assert.equal(shouldConfirmDesktopAppRestart(null, true), false);
});

test('mixed holder prompts keep confirmation for background holders', () => {
  // Codex daemon / Antigravity CLI always need confirmation, even after the
  // user turned off desktop app confirmation.
  assert.equal(
    resolveDesktopAppRestartConfirmation(
      { hasBackgroundHolder: true, hasDesktopApp: false },
      true,
    ),
    'confirm',
  );
  assert.equal(
    resolveDesktopAppRestartConfirmation(
      { hasBackgroundHolder: true, hasDesktopApp: false },
      false,
    ),
    'confirm',
  );
  // With both running, the checkbox is offered while the preference is on.
  assert.equal(
    resolveDesktopAppRestartConfirmation(
      { hasBackgroundHolder: true, hasDesktopApp: true },
      true,
    ),
    'confirm-with-dont-ask',
  );
  assert.equal(
    resolveDesktopAppRestartConfirmation(
      { hasBackgroundHolder: true, hasDesktopApp: true },
      false,
    ),
    'confirm',
  );
});

test('desktop-only holders skip confirmation after opting out', () => {
  assert.equal(
    resolveDesktopAppRestartConfirmation(
      { hasBackgroundHolder: false, hasDesktopApp: true },
      true,
    ),
    'confirm-with-dont-ask',
  );
  assert.equal(
    resolveDesktopAppRestartConfirmation(
      { hasBackgroundHolder: false, hasDesktopApp: true },
      false,
    ),
    'direct',
  );
  assert.equal(
    resolveDesktopAppRestartConfirmation(
      { hasBackgroundHolder: false, hasDesktopApp: false },
      true,
    ),
    'direct',
  );
});
