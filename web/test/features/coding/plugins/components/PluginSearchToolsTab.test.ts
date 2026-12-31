import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';

const tabSource = readFileSync(
  new URL('../../../../../features/coding/plugins/components/PluginSearchToolsTab.tsx', import.meta.url),
  'utf8',
);
const tabStyles = readFileSync(
  new URL(
    '../../../../../features/coding/plugins/components/PluginSearchToolsTab.module.less',
    import.meta.url,
  ),
  'utf8',
);

test('keyless search sources show a compact no-key badge instead of key inputs', () => {
  assert.match(tabSource, /sourceIsKeyless\(row\.view\)/);
  assert.match(tabSource, /t\('plugins\.tools\.search\.noKeyBadge'\)/);
  assert.match(tabSource, /t\('plugins\.tools\.search\.noKeyHint'\)/);
  assert.match(tabStyles, /\.keylessBadge\s*\{[\s\S]*?line-height:\s*16px;/);
  // The tab only edits routing settings; it never asks for an API key or a base URL.
  assert.doesNotMatch(tabSource, /Input\.Password/);
  assert.doesNotMatch(tabSource, /apiKeyValue|apiKeyPlaceholder/);
});
