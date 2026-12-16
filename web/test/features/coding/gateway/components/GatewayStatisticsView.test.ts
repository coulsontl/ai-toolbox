import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';

const readSource = (relativePath: string) =>
  readFileSync(new URL(relativePath, import.meta.url), 'utf8');

const statisticsSource = readSource(
  '../../../../../features/coding/gateway/components/GatewayStatisticsView.tsx',
);

const sliceBetween = (source: string, startMarker: string, endMarker: string) => {
  const start = source.indexOf(startMarker);
  const end = source.indexOf(endMarker, start + startMarker.length);
  assert.ok(
    start >= 0 && end > start,
    `expected both "${startMarker}" and "${endMarker}" to exist in order`,
  );
  return source.slice(start, end);
};

test('statistics view silently refreshes plugin contributions on plugin events', () => {
  assert.match(statisticsSource, /import \{ listen \} from '@tauri-apps\/api\/event';/);

  const loader = sliceBetween(
    statisticsSource,
    'const loadPluginContributions = React.useCallback(',
    '}, []);',
  );
  assert.match(loader, /listPluginGatewayWidgets\(\)/);
  assert.match(loader, /listPluginPanels\(\)/);
  // A background refresh must never touch the dashboard layout or editor draft.
  assert.doesNotMatch(loader, /setLayout|setEditorState/);
  assert.match(loader, /if \(widgetsResult\.status === 'fulfilled'\)/);
  assert.match(loader, /if \(panelsResult\.status === 'fulfilled'\)/);

  assert.match(statisticsSource, /void loadPluginContributions\(false\);/);
  assert.match(
    statisticsSource,
    /for \(const eventName of \['plugins-changed', 'plugins-updated'\] as const\)/,
  );
  assert.match(statisticsSource, /void listen\(eventName, refreshPluginContributions\)/);
  assert.match(statisticsSource, /void loadPluginContributions\(true\);/);

  const listenerEffect = sliceBetween(
    statisticsSource,
    'const unlisteners: Array<() => void> = [];',
    '}, [loadPluginContributions]);',
  );
  assert.match(listenerEffect, /if \(disposed\) \{\s*dispose\(\);\s*return;\s*\}/);
  assert.match(
    listenerEffect,
    /for \(const dispose of unlisteners\) \{\s*dispose\(\);\s*\}/,
  );
});
