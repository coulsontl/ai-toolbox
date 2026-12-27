import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';

const readSource = (relativePath: string) =>
  readFileSync(new URL(relativePath, import.meta.url), 'utf8');

const testModalSource = readSource(
  '../../../../../features/coding/plugins/components/PluginProviderTestModal.tsx',
);
const installModalSource = readSource(
  '../../../../../features/coding/plugins/components/PluginInstallModal.tsx',
);
const checkinModalSource = readSource(
  '../../../../../features/coding/plugins/components/CheckinOrchestrationModal.tsx',
);
const accountsViewSource = readSource(
  '../../../../../features/coding/plugins/components/PluginAccountsView.tsx',
);
const drawerSource = readSource(
  '../../../../../features/coding/plugins/components/PluginProviderDetailDrawer.tsx',
);

/** Scan a JSX opening tag until its closing `>`, skipping `{...}` expressions. */
const extractOpeningTag = (source: string, startIndex: number): string => {
  let braceDepth = 0;
  for (let index = startIndex; index < source.length; index += 1) {
    const char = source[index];
    if (char === '{') {
      braceDepth += 1;
    } else if (char === '}') {
      braceDepth -= 1;
    } else if (char === '>' && braceDepth === 0) {
      return source.slice(startIndex, index + 1);
    }
  }
  throw new Error('unterminated <Modal opening tag');
};

const assertModalZIndexAboveDrawer = (source: string, label: string) => {
  const modalStart = source.indexOf('<Modal');
  assert.notEqual(modalStart, -1, `${label} renders an antd Modal`);
  const openingTag = extractOpeningTag(source, modalStart);
  assert.match(
    openingTag,
    /\bzIndex=\{1100\}/,
    `${label} Modal must set zIndex={1100} so it renders above the default drawer (1000)`,
  );
};

test('plugin provider test modal stays above the provider detail drawer', () => {
  assertModalZIndexAboveDrawer(testModalSource, 'PluginProviderTestModal');
  // The modal is a sibling of the drawer, so it cannot inherit the drawer's
  // ZIndexContext; the explicit zIndex is the only thing keeping it on top.
  const drawerIndex = accountsViewSource.indexOf('<PluginProviderDetailDrawer');
  const modalIndex = accountsViewSource.indexOf('<PluginProviderTestModal');
  assert.ok(drawerIndex >= 0 && modalIndex > drawerIndex);
});

test('sibling modals opened from the provider detail drawer also sit above it', () => {
  assertModalZIndexAboveDrawer(installModalSource, 'PluginInstallModal');
  assertModalZIndexAboveDrawer(checkinModalSource, 'CheckinOrchestrationModal');
});

test('modals nested inside the drawer keep inheriting the drawer z-index context', () => {
  const drawerCloseIndex = drawerSource.lastIndexOf('</Drawer>');
  assert.ok(drawerCloseIndex > 0);
  for (const nested of ['<PluginLoginModal', '<AddPluginToCliModal']) {
    const nestedIndex = drawerSource.indexOf(nested);
    assert.ok(
      nestedIndex > 0 && nestedIndex < drawerCloseIndex,
      `${nested} must stay nested inside <Drawer> to inherit ZIndexContext`,
    );
  }
});
