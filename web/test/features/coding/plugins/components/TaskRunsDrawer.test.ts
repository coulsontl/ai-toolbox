import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';

const runsDrawerSource = readFileSync(
  new URL(
    '../../../../../features/coding/plugins/components/TaskRunsDrawer.tsx',
    import.meta.url,
  ),
  'utf8',
);

const configDrawerSource = readFileSync(
  new URL(
    '../../../../../features/coding/plugins/components/TaskConfigDrawer.tsx',
    import.meta.url,
  ),
  'utf8',
);

test('runs drawer shares the same 720px width as the config drawer', () => {
  assert.match(runsDrawerSource, /<Drawer\s+open=\{open && Boolean\(task\)\}\s+size=\{720\}/);
  assert.doesNotMatch(runsDrawerSource, /size=\{640\}/);
  assert.match(configDrawerSource, /<Drawer\s+open=\{open\}\s+size=\{720\}/);
});
