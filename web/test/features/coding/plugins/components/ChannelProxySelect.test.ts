import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';

const selectSource = readFileSync(
  new URL('../../../../../features/coding/plugins/components/ChannelProxySelect.tsx', import.meta.url),
  'utf8',
);

test('ChannelProxySelect keeps all modes and protocols selectable by default', () => {
  assert.match(selectSource, /allowedModes\?: readonly ProxySelectionMode\[\];/);
  assert.match(selectSource, /allowedProtocols\?: readonly ProxyProtocol\[\];/);
  assert.match(selectSource, /selectProxySelectionModes\(allowedModes\)/);
  assert.match(selectSource, /selectEnabledProxyProfiles\(profileList, allowedProtocols\)/);
});

test('ChannelProxySelect renders only the caller-allowed modes in canonical order', () => {
  assert.match(
    selectSource,
    /const modeChoices = React\.useMemo\(\s*\(\) => selectProxySelectionModes\(allowedModes\),\s*\[allowedModes\],\s*\);/,
  );
  assert.match(
    selectSource,
    /case 'system':\s*return \{ value: modeChoice, label: t\('plugins\.channelProxy\.modeSystem'\) \};\s*case 'direct':\s*return \{ value: modeChoice, label: t\('plugins\.channelProxy\.modeDirect'\) \};\s*case 'profile':[\s\S]*?case 'inherit':\s*default:\s*return \{ value: modeChoice, label: inheritLabel \};/,
  );
});

test('ChannelProxySelect supports the CF captcha inherit label and incompatible-profile hint', () => {
  assert.match(
    selectSource,
    /context === 'task-captcha'\s*\?\s*t\('plugins\.tasks\.captcha\.proxyModeInherit'\)/,
  );
  assert.match(
    selectSource,
    /hasEnabledProfile\s*\?\s*t\('plugins\.channelProxy\.noCompatibleProfiles'\)/,
  );
});
