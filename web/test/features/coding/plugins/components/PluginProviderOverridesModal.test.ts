import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';

const readSource = (relativePath: string) =>
  readFileSync(new URL(relativePath, import.meta.url), 'utf8');

const overrideModalSource = readSource(
  '../../../../../features/coding/plugins/components/CustomChannelOverrideModal.tsx',
);
const transformModalSource = readSource(
  '../../../../../features/coding/plugins/components/CustomChannelTransformModal.tsx',
);
const accountsViewSource = readSource(
  '../../../../../features/coding/plugins/components/PluginAccountsView.tsx',
);
const pluginsApiSource = readSource('../../../../../services/pluginsApi.ts');
const zhLocale = JSON.parse(
  readSource('../../../../../i18n/locales/zh-CN.json'),
) as Record<string, unknown>;
const enLocale = JSON.parse(
  readSource('../../../../../i18n/locales/en-US.json'),
) as Record<string, unknown>;

function readNestedKey(tree: Record<string, unknown>, dottedPath: string): unknown {
  return dottedPath.split('.').reduce<unknown>((current, segment) => {
    if (!current || typeof current !== 'object') {
      return undefined;
    }
    return (current as Record<string, unknown>)[segment];
  }, tree);
}

test('pluginsApi exposes provider override and transform option commands', () => {
  assert.match(
    pluginsApiSource,
    /export const setPluginProviderOverrides = \(\s*providerId: string,\s*headerOverrides: CustomHeaderOverride\[\],\s*bodyOverrides: CustomBodyOverride\[\],\s*\): Promise<PluginProviderOverridesPayload> =>\s*invoke<PluginProviderOverridesPayload>\('plugins_set_provider_overrides', \{\s*providerId,\s*headerOverrides,\s*bodyOverrides,\s*\}\);/,
  );
  assert.match(
    pluginsApiSource,
    /export const setPluginProviderTransformOptions = \(\s*providerId: string,\s*transformOptions: CustomChannelTransformOptions,\s*\): Promise<CustomChannelTransformOptions> =>\s*invoke<CustomChannelTransformOptions>\('plugins_set_provider_transform_options', \{\s*providerId,\s*transformOptions,\s*\}\);/,
  );
  assert.match(
    pluginsApiSource,
    /export interface PluginProviderOverridesPayload \{\s*headerOverrides: CustomHeaderOverride\[\];\s*bodyOverrides: CustomBodyOverride\[\];\s*\}/,
  );
  assert.match(
    pluginsApiSource,
    /headerOverrides\?: CustomHeaderOverride\[\];\s*\/\*\* Channel-level request body override rules[^*]*\*\/\s*bodyOverrides\?: CustomBodyOverride\[\];\s*\/\*\* Channel-level request transform options[^*]*\*\/\s*transformOptions\?: CustomChannelTransformOptions;/,
  );
});

test('override modal supports both custom and plugin targets with a scoped notice', () => {
  assert.match(
    overrideModalSource,
    /export interface CustomChannelOverrideTarget \{\s*id: string;\s*name: string;\s*kind: 'custom' \| 'plugin';/,
  );
  assert.match(
    overrideModalSource,
    /const targetKey = `\$\{target\.kind\}:\$\{target\.id\}`;/,
  );
  assert.match(
    overrideModalSource,
    /if \(target\.kind === 'plugin'\) \{\s*const saved = await setPluginProviderOverrides\(\s*target\.id,\s*headerPayload,\s*bodyPayload,\s*\);/,
  );
  assert.match(
    overrideModalSource,
    /const saved = await updateCustomChannel\(\{\s*id: target\.id,\s*headerOverrides: headerPayload,\s*bodyOverrides: bodyPayload,\s*\}\);/,
  );
  assert.match(
    overrideModalSource,
    /\{target\?\.kind === 'plugin' \? \(\s*<InlineNotice\s*type="info"\s*title=\{t\('plugins\.accounts\.custom\.overridesModal\.pluginNotice'\)\}\s*\/>\s*\) : null\}/,
  );
});

test('transform modal supports both custom and plugin targets with a scoped notice', () => {
  assert.match(
    transformModalSource,
    /export interface CustomChannelTransformTarget \{\s*id: string;\s*name: string;\s*kind: 'custom' \| 'plugin';\s*transformOptions\?: CustomChannelTransformOptions;/,
  );
  assert.match(
    transformModalSource,
    /const targetKey = `\$\{target\.kind\}:\$\{target\.id\}`;/,
  );
  assert.match(
    transformModalSource,
    /if \(target\.kind === 'plugin'\) \{\s*const saved = await setPluginProviderTransformOptions\(\s*target\.id,\s*transformOptions,\s*\);/,
  );
  assert.match(
    transformModalSource,
    /const saved = await updateCustomChannel\(\{\s*id: target\.id,\s*transformOptions,\s*\}\);/,
  );
  assert.match(
    transformModalSource,
    /\{target\?\.kind === 'plugin' \? \(\s*<InlineNotice\s*type="info"\s*title=\{t\('plugins\.accounts\.custom\.transformModal\.pluginNotice'\)\}\s*\/>\s*\) : null\}/,
  );
});

test('plugin channel menu exposes overrides and transform entries and syncs local rows', () => {
  assert.match(
    accountsViewSource,
    /key: 'rate-limit',\s*icon: <Gauge size=\{14\} aria-hidden="true" \/>,\s*label: t\('plugins\.accounts\.rateLimit\.menuItem'\),\s*\},\s*\{\s*key: 'overrides',\s*icon: <SlidersHorizontal size=\{14\} aria-hidden="true" \/>,\s*label: t\('plugins\.accounts\.custom\.menu\.overrides'\),\s*\},\s*\{\s*key: 'transform',\s*icon: <ArrowLeftRight size=\{14\} aria-hidden="true" \/>,\s*label: t\('plugins\.accounts\.custom\.menu\.transform'\),\s*\},/,
  );
  assert.match(
    accountsViewSource,
    /if \(key === 'overrides'\) \{\s*setOverrideTarget\(\{\s*id: provider\.id,\s*name: provider\.name \|\| provider\.id,\s*kind: 'plugin',\s*headerOverrides: provider\.headerOverrides,\s*bodyOverrides: provider\.bodyOverrides,\s*\}\);\s*return;\s*\}/,
  );
  assert.match(
    accountsViewSource,
    /if \(key === 'transform'\) \{\s*setTransformTarget\(\{\s*id: provider\.id,\s*name: provider\.name \|\| provider\.id,\s*kind: 'plugin',\s*transformOptions: provider\.transformOptions,\s*\}\);\s*return;\s*\}/,
  );
  assert.match(
    accountsViewSource,
    /const handleOverrideSaved = \(result: CustomChannelOverrideSaveResult\) => \{[\s\S]*?provider\.id === providerId\s*\? \{ \.\.\.provider, headerOverrides, bodyOverrides \}[\s\S]*?invalidatePluginProvidersCache\(\);\s*\};/,
  );
  assert.match(
    accountsViewSource,
    /const handleTransformSaved = \(result: CustomChannelTransformSaveResult\) => \{[\s\S]*?provider\.id === providerId\s*\? \{ \.\.\.provider, transformOptions \}[\s\S]*?invalidatePluginProvidersCache\(\);\s*\};/,
  );
  assert.match(
    accountsViewSource,
    /<CustomChannelOverrideModal\s*open=\{active && Boolean\(overrideTarget\)\}\s*target=\{overrideTarget\}/,
  );
  assert.match(
    accountsViewSource,
    /<CustomChannelTransformModal\s*open=\{active && Boolean\(transformTarget\)\}\s*target=\{transformTarget\}/,
  );
});

test('custom channel row action and more menu expose model management', () => {
  assert.match(
    accountsViewSource,
    /<Tooltip title=\{t\('plugins\.accounts\.custom\.manageModels'\)\}>\s*<button\s*type="button"\s*className=\{styles\.rowIconButton\}\s*aria-label=\{t\('plugins\.accounts\.custom\.manageModels'\)\}\s*onClick=\{\(\) => setModelsChannel\(customChannel\)\}\s*>\s*<Boxes size=\{14\} aria-hidden="true" \/>\s*<\/button>\s*<\/Tooltip>/,
  );
  assert.match(
    accountsViewSource,
    /\{ type: 'divider' \},\s*\{\s*key: 'models',\s*icon: <Boxes size=\{14\} aria-hidden="true" \/>,\s*label: t\('plugins\.accounts\.custom\.manageModels'\),\s*\},\s*\{\s*key: 'overrides',/,
  );
  assert.match(
    accountsViewSource,
    /case 'models':\s*setModelsChannel\(channel\);\s*break;/,
  );
});

test('plugin notice copy exists in both locales', () => {
  for (const key of [
    'plugins.accounts.custom.overridesModal.pluginNotice',
    'plugins.accounts.custom.transformModal.pluginNotice',
  ]) {
    const zhValue = readNestedKey(zhLocale, key);
    const enValue = readNestedKey(enLocale, key);
    assert.equal(typeof zhValue, 'string', `zh-CN missing ${key}`);
    assert.equal(typeof enValue, 'string', `en-US missing ${key}`);
    assert.ok((zhValue as string).trim().length > 0);
    assert.ok((enValue as string).trim().length > 0);
  }
});
