import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';

const readSource = (relativePath: string) =>
  readFileSync(new URL(relativePath, import.meta.url), 'utf8');

const modalSource = readSource(
  '../../../../../features/coding/plugins/components/ExtensionGrantsModal.tsx',
);
const installedSource = readSource(
  '../../../../../features/coding/plugins/components/InstalledPluginsView.tsx',
);
const pageFrameSource = readSource(
  '../../../../../features/coding/plugins/components/PluginPageFrame.tsx',
);
const extensionTabSource = readSource(
  '../../../../../features/coding/plugins/components/ExtensionTabFrame.tsx',
);
const panelSlotSource = readSource(
  '../../../../../features/coding/plugins/components/PluginPanelSlot.tsx',
);
const gatewayWidgetSource = readSource(
  '../../../../../features/coding/gateway/components/GatewayPluginWidgetFrame.tsx',
);

test('extension grants modal loads page policy concurrently with filesystem data and saves switches', () => {
  assert.match(modalSource, /getPluginPagePolicy\(plugin\.id\)/);
  assert.match(modalSource, /savePluginPagePolicy\(plugin\.id, patch\)/);
  assert.match(modalSource, /Promise\.allSettled\(\[\s*showFsSection\s*\?/);
  assert.match(modalSource, /message\.success\(t\('plugins\.grants\.pagePolicySaved'\)\);/);
  assert.match(
    modalSource,
    /t\('plugins\.grants\.pagePolicySaveFailed', \{\s*error: formatPluginError\(saveError\),\s*\}\)/,
  );
  assert.match(
    modalSource,
    /const handleSavePagePolicy = async \(\s*patch: PluginPagePolicyPatch,\s*key: PagePolicySwitchKey,\s*\) => \{/,
  );
});

test('page policy section lists declared csp sources and gates the switches', () => {
  for (const key of [
    'pageCspTitle',
    'pageCspEmpty',
    'cspScriptSrc',
    'cspConnectSrc',
    'cspImgSrc',
    'cspFrameSrc',
    'allowExternalCsp',
    'allowExternalCspHint',
    'allowExternalCspDisabledHint',
    'allowSameOrigin',
    'allowSameOriginHint',
    'allowSameOriginDisabledHint',
  ]) {
    assert.match(
      modalSource,
      new RegExp(`t\\('plugins\\.grants\\.${key}'\\)`),
      `missing literal i18n key plugins.grants.${key}`,
    );
  }
  assert.match(modalSource, /pagePolicy\.pageCsp\?\.scriptSrc \?\? \[\]/);
  assert.match(modalSource, /pagePolicy\.pageCsp\?\.connectSrc \?\? \[\]/);
  assert.match(modalSource, /pagePolicy\.pageCsp\?\.imgSrc \?\? \[\]/);
  assert.match(modalSource, /pagePolicy\.pageCsp\?\.frameSrc \?\? \[\]/);
  assert.match(modalSource, /disabled=\{!pagePolicy\.hasDeclaredPageCsp \|\| policyBusy !== null\}/);
  assert.match(modalSource, /disabled=\{!pagePolicy\.isolatedOrigin \|\| policyBusy !== null\}/);
  assert.match(
    modalSource,
    /pagePolicy\.hasDeclaredPageCsp\s*\? t\('plugins\.grants\.allowExternalCspHint'\)\s*: t\('plugins\.grants\.allowExternalCspDisabledHint'\)/,
  );
  assert.match(
    modalSource,
    /pagePolicy\.isolatedOrigin \? null : \(\s*<InlineNotice\s+type="info"\s+title=\{t\('plugins\.grants\.allowSameOriginDisabledHint'\)\}/,
  );
});

test('page policy switches use the shared AppSwitch and the modal never uses antd Alert', () => {
  assert.equal(/<Alert\b/.test(modalSource), false);
  assert.equal(/from ['"]antd['"]/.test(modalSource), false);
  assert.match(
    modalSource,
    /import \{ App, AppSwitch, InlineNotice, Modal, Spin \} from '@\/ui';/,
  );
  assert.match(modalSource, /<AppSwitch\s+size="sm"\s+checked=\{pagePolicy\.allowExternalCsp\}/);
  assert.match(modalSource, /<AppSwitch\s+size="sm"\s+checked=\{pagePolicy\.allowSameOrigin\}/);
});

test('page-only plugins hide filesystem empty sections while fs-only plugins keep the legacy title', () => {
  assert.match(modalSource, /const showFsSection = plugin \? hasPluginFsAccess\(plugin\) : false;/);
  assert.match(modalSource, /const showPagePolicy = plugin \? hasPluginPagePolicy\(plugin\) : false;/);
  assert.match(modalSource, /\{showFsSection \? \(\s*<>/);
  assert.match(modalSource, /\{showPagePolicy && pagePolicy \? \(/);
  assert.match(modalSource, /t\('plugins\.grants\.pageTitle', \{ name: pluginName \}\)/);
  assert.match(modalSource, /t\('plugins\.grants\.fullTitle', \{ name: pluginName \}\)/);
  assert.match(modalSource, /t\('plugins\.grants\.pageIntro'\)/);
  assert.match(modalSource, /t\('plugins\.grants\.fullIntro'\)/);
});

test('installed plugin rows expose the permission entry for page surfaces and declared csp', () => {
  assert.match(installedSource, /const hasFsAccess = hasPluginFsAccess\(plugin\);/);
  assert.match(installedSource, /const hasPagePolicy = hasPluginPagePolicy\(plugin\);/);
  assert.match(installedSource, /const hasPermissionEntry = hasFsAccess \|\| hasPagePolicy;/);
  assert.match(installedSource, /\{hasPermissionEntry \? \(/);
  assert.match(installedSource, /t\('plugins\.installed\.actions\.permissions'\)/);
  assert.match(installedSource, /t\('plugins\.installed\.actions\.grants'\)/);
});

const frameSources = [
  ['PluginPageFrame', pageFrameSource],
  ['ExtensionTabFrame', extensionTabSource],
  ['PluginPanelSlot', panelSlotSource],
  ['GatewayPluginWidgetFrame', gatewayWidgetSource],
] as const;

test('every plugin frame forwards extension.notify.send and applies the isolated origin policy', () => {
  for (const [name, source] of frameSources) {
    assert.match(
      source,
      /import \{ handleExtensionNotifyBridgeRequest \} from '[^']*extensionNotifyBridge';/,
      `${name} imports the notify bridge helper`,
    );
    assert.match(
      source,
      /handleExtensionNotifyBridgeRequest\(/,
      `${name} forwards notify requests`,
    );
    assert.match(
      source,
      /resolvePluginPageFrameOriginPolicy\(/,
      `${name} derives the frame origin policy`,
    );
    assert.match(
      source,
      /frameOriginPolicy\.targetOrigin/,
      `${name} pins replies to the frame origin policy`,
    );
  }
  assert.match(
    pageFrameSource,
    /expectedEntryOrigin: frameOriginPolicy\.allowSameOrigin\s*\? frameOriginPolicy\.eventOrigin\s*: null,/,
  );
  assert.match(
    pageFrameSource,
    /sandbox=\{serviceTarget\?\.kind === 'loopback' \|\| frameOriginPolicy\.allowSameOrigin\s*\? 'allow-scripts allow-same-origin'\s*: 'allow-scripts'\}/,
  );
  for (const [name, source] of frameSources.slice(1)) {
    assert.match(
      source,
      /frameOriginPolicy\.allowSameOrigin && event\.origin !== frameOriginPolicy\.eventOrigin/,
      `${name} validates the isolated event origin`,
    );
    assert.match(
      source,
      /sandbox=\{frameOriginPolicy\.allowSameOrigin\s*\? 'allow-scripts allow-same-origin'\s*: 'allow-scripts'\}/,
      `${name} switches sandbox dynamically`,
    );
    assert.equal(/'[*]'/.test(source), false, `${name} must not postMessage to wildcard`);
  }
});
