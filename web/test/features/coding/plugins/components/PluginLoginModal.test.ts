import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';

const modalSource = readFileSync(
  new URL('../../../../../features/coding/plugins/components/PluginLoginModal.tsx', import.meta.url),
  'utf8',
);

test('prompt continue only blocks missing select values and passes raw input to plugin validate', () => {
  assert.match(
    modalSource,
    /if \(isSelectPromptMissing\(prompt\.type, promptValue\)\) \{\s*setValidationError\(t\('plugins\.loginModal\.promptRequired'\)\);\s*return;\s*\}/,
  );
  assert.match(
    modalSource,
    /const validation = await loginPluginValidate\(\s*provider\.id,\s*String\(methodIndex\),\s*prompt\.key,\s*promptValue,\s*\);/,
  );
  assert.match(modalSource, /const nextInputs = \{ \.\.\.inputs, \[prompt\.key\]: promptValue \};/);
});

test('oauth waiting copy falls back to neutral completing text when no authorization URL is returned', () => {
  assert.match(
    modalSource,
    /hasAuthorizationUrl\(oauthState\.url\)\s*\?\s*t\('plugins\.loginModal\.waiting'\)\s*:\s*t\('plugins\.loginModal\.completing'\)/,
  );
});

test('successful sign-in reports the provider display name before refreshing', () => {
  assert.match(
    modalSource,
    /const providerDisplayName = provider\?\.name\?\.trim\(\) \|\| provider\?\.id \|\| '';/,
  );
  assert.match(
    modalSource,
    /const finishLogin = \(\) => \{\s*message\.success\(\s*providerDisplayName\s*\?\s*t\('plugins\.loginModal\.loginSuccessWithProvider', \{ provider: providerDisplayName \}\)\s*:\s*t\('plugins\.loginModal\.loginSuccess'\),\s*\);\s*onSignedIn\(\);\s*\};/,
  );
});

test('operational failures report inline error and global toast while field validation stays inline', () => {
  assert.match(
    modalSource,
    /const reportLoginFailure = \(reason: string\) => \{\s*setError\(reason\);\s*message\.error\(t\('plugins\.loginModal\.loginFailed', \{ error: reason \}\)\);\s*\};/,
  );
  assert.match(
    modalSource,
    /reportLoginFailure\(completion\.error \?\? t\('plugins\.loginModal\.loginFailedNoReason'\)\);/,
  );
  assert.match(
    modalSource,
    /reportLoginFailure\(result\.error \?\? t\('plugins\.loginModal\.oauthUnsupported'\)\);/,
  );
  assert.match(modalSource, /reportLoginFailure\(t\('plugins\.loginModal\.oauthUnsupported'\)\);/);
  assert.match(modalSource, /reportLoginFailure\(formatPluginError\(loginError\)\);/);
  assert.match(modalSource, /reportLoginFailure\(formatPluginError\(promptError\)\);/);
  assert.match(modalSource, /reportLoginFailure\(formatPluginError\(callbackError\)\);/);
  assert.match(modalSource, /reportLoginFailure\(t\('plugins\.loginModal\.importEmpty'\)\);/);
  assert.match(
    modalSource,
    /if \(!oauthCode\.trim\(\)\) \{\s*setError\(t\('plugins\.loginModal\.codeRequired'\)\);\s*return;\s*\}/,
  );
  assert.match(
    modalSource,
    /if \(!apiKeyValue\.trim\(\)\) \{\s*setError\(t\('plugins\.loginModal\.apiKeyRequired'\)\);\s*return;\s*\}/,
  );
  assert.match(
    modalSource,
    /if \(validation\.error\) \{\s*setValidationError\(validation\.error\);\s*return;\s*\}/,
  );
});

test('import results report a summary toast and closing after success still refreshes', () => {
  assert.match(
    modalSource,
    /t\('plugins\.loginModal\.importToastSummary', \{\s*provider: providerDisplayName,\s*added,\s*updated,\s*failed,\s*\}\)/,
  );
  assert.match(
    modalSource,
    /if \(failed === 0\) \{\s*message\.success\(summary\);\s*\} else if \(added \+ updated > 0\) \{\s*message\.warning\(summary\);\s*\} else \{\s*message\.error\(summary\);\s*\}/,
  );
  assert.match(modalSource, /const importCommittedRef = React\.useRef\(false\);/);
  assert.match(
    modalSource,
    /if \(added \+ updated > 0\) \{[^}]*importCommittedRef\.current = true;/,
  );
  assert.match(
    modalSource,
    /if \(importCommittedRef\.current\) \{\s*importCommittedRef\.current = false;\s*onSignedIn\(\);\s*\}\s*onClose\(\);/,
  );
  assert.match(
    modalSource,
    /const handleImportDone = \(\) => \{\s*importCommittedRef\.current = false;\s*onSignedIn\(\);\s*\};/,
  );
  assert.match(
    modalSource,
    /React\.useEffect\(\(\) => \{[^}]*importCommittedRef\.current = false;\s*if \(!open\) return;/,
  );
  // Backing out of import results clears the UI list but must keep the owed refresh flag.
  assert.match(
    modalSource,
    /const resetToMethods = \(\) => \{[\s\S]*?setImportResults\(\[\]\);[\s\S]*?setError\(null\);\s*\};/,
  );
  assert.doesNotMatch(
    /const resetToMethods = \(\) => \{[\s\S]*?\};/.exec(modalSource)?.[0] ?? '',
    /importCommittedRef/,
  );
});

test('provider risk notice renders plain text with the plugin note or localized default', () => {
  assert.match(
    modalSource,
    /const riskNoticeText = provider\?\.risk === true\s*\?\s*\(provider\.riskNote\?\.trim\(\) \|\| t\('plugins\.accounts\.risk\.defaultNote'\)\)\s*:\s*'';/,
  );
  assert.match(
    modalSource,
    /provider\?\.risk === true \? \(\s*<InlineNotice\s+type="warning"\s+title=\{t\('plugins\.accounts\.risk\.title'\)\}\s+description=\{riskNoticeText\}\s*\/>\s*\) : null\}/,
  );
  assert.match(modalSource, /InlineNotice/);
  assert.doesNotMatch(modalSource, /dangerouslySetInnerHTML/);
});

test('api key form links to the provider keys page through the domain confirmation', () => {
  assert.match(modalSource, /const keysUrlLink = resolveProviderKeysUrl\(provider\?\.keysUrl\);/);
  assert.match(
    modalSource,
    /onClick=\{\(\) => confirmOpenExternalLink\(keysUrlLink, t\)\}/,
  );
  assert.match(modalSource, /t\('plugins\.loginModal\.getKey'\)/);
});

test('login attempts pass the encoded proxy override to authorize, api-key and import commands', () => {
  assert.match(
    modalSource,
    /const proxyOverride = encodeLoginProxyOverride\(proxySelection\);/,
  );
  assert.match(
    modalSource,
    /const completion = await loginPluginApiKey\(\s*provider\.id,\s*String\(index\),\s*currentInputs,\s*keyless \? null : key \|\| null,\s*null,\s*proxyOverride,\s*\);/,
  );
  assert.match(
    modalSource,
    /const result = await loginPluginAuthorize\(\s*provider\.id,\s*String\(index\),\s*currentInputs,\s*null,\s*proxyOverride,\s*\);/,
  );
  assert.match(
    modalSource,
    /const response = await loginPluginImportFiles\(provider\.id, texts, proxyOverride\);/,
  );
  assert.match(modalSource, /setProxySelection\(\{ mode: 'inherit' \}\);/);
});
