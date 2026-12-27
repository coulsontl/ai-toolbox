import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';

const readSource = (relativePath: string) =>
  readFileSync(new URL(relativePath, import.meta.url), 'utf8');

const modalSource = readSource(
  '../../../../../features/coding/plugins/components/TaskCfSolveModal.tsx',
);
const overlaysStyles = readSource(
  '../../../../../features/coding/plugins/components/TaskOverlays.module.less',
);
const pluginsApiSource = readSource('../../../../../services/pluginsApi.ts');

test('CF auto-solve modal imports UI through @/ui and never uses antd Alert or standalone Switch', () => {
  assert.equal(/from ['"]antd['"]/.test(modalSource), false);
  assert.equal(/<Alert\b/.test(modalSource), false);
  assert.match(modalSource, /from '@\/ui'/);
  assert.match(modalSource, /import InlineNotice from '@\/components\/common\/InlineNotice';/);
  assert.match(modalSource, /<InlineNotice\b/);
  assert.match(modalSource, /<AppSwitch\b/);
  assert.equal(/<Switch\b/.test(modalSource), false);
});

test('CF auto-solve modal loads, tests and saves through captcha commands with patch payloads', () => {
  assert.match(
    pluginsApiSource,
    /declaresNotify\?: boolean;\s*declaresCaptcha\?: boolean;/,
  );
  assert.match(
    pluginsApiSource,
    /export const getPluginTaskCaptchaSettings = \(\): Promise<PluginTaskCaptchaSettings> =>\s*invoke<PluginTaskCaptchaSettings>\('plugins_task_captcha_get'\);/,
  );
  assert.match(
    pluginsApiSource,
    /export const savePluginTaskCaptchaSettings = \(\s*patch: PluginTaskCaptchaSettingsPatch,\s*\): Promise<PluginTaskCaptchaSettings> =>\s*invoke<PluginTaskCaptchaSettings>\('plugins_task_captcha_save', \{ patch \}\);/,
  );
  assert.match(
    pluginsApiSource,
    /export const testPluginTaskCaptchaSettings = \(\s*draftPatch\?: PluginTaskCaptchaSettingsPatch \| null,\s*\): Promise<PluginTaskCaptchaTestResult> =>\s*invoke<PluginTaskCaptchaTestResult>\('plugins_task_captcha_test', \{\s*draftPatch: draftPatch \?\? null,\s*\}\);/,
  );

  assert.match(modalSource, /getPluginTaskCaptchaSettings\(\)/);
  assert.match(modalSource, /savePluginTaskCaptchaSettings\(buildPatch\(\)\)/);
  assert.match(modalSource, /testPluginTaskCaptchaSettings\(buildPatch\(\)\)/);
  assert.match(
    modalSource,
    /if \(trimmedApiKey\) \{\s*patch\.apiKey = trimmedApiKey;\s*\} else if \(clearApiKey\) \{\s*patch\.clearApiKey = true;\s*\}/,
  );
});

test('CF auto-solve modal exposes the five settings fields, secret actions and validation', () => {
  assert.match(
    modalSource,
    /interface TaskCfSolveModalProps \{\s*open: boolean;\s*onClose: \(\) => void;\s*onSaved\?: \(settings: PluginTaskCaptchaSettings\) => void;\s*\}/,
  );
  assert.match(
    modalSource,
    /rootClassName=\{`\$\{styles\.modalRoot\} \$\{styles\.captchaModal\}`\}/,
  );
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.title'\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.serviceSection'\)/);

  // Enabled switch + hint.
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.enabled'\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.enabledHint'\)/);
  assert.match(modalSource, /<AppSwitch[\s\S]*?checked=\{enabled\}[\s\S]*?onChange=\{setEnabled\}/);

  // Service URL.
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.baseUrl'\)/);
  assert.match(modalSource, /placeholder=\{t\('plugins\.tasks\.captcha\.baseUrlPlaceholder'\)\}/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.baseUrlHint'\)/);

  // API token with saved/cleared placeholders and clear/undo actions.
  assert.match(modalSource, /<Input\.Password/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.apiKey'\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.apiKeySavedPlaceholder'\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.apiKeyPlaceholder'\)/);
  assert.match(
    modalSource,
    /placeholder=\{hasApiKey && !clearApiKey\s*\?\s*t\('plugins\.tasks\.captcha\.apiKeySavedPlaceholder'\)\s*:\s*t\('plugins\.tasks\.captcha\.apiKeyPlaceholder'\)\}/,
  );
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.apiKeyHint'\)/);
  assert.match(modalSource, /className=\{styles\.secretRow\}/);
  assert.match(modalSource, /className=\{styles\.secretClearedHint\}/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.clearSecret'\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.undoClearSecret'\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.secretClearedHint'\)/);
  assert.match(modalSource, /setClearApiKey\(\(current\) => !current\)/);
  assert.match(modalSource, /if \(event\.target\.value\) setClearApiKey\(false\)/);

  // Timeout.
  assert.match(modalSource, /const DEFAULT_TIMEOUT_SECS = 60;/);
  assert.match(modalSource, /const MIN_TIMEOUT_SECS = 10;/);
  assert.match(modalSource, /const MAX_TIMEOUT_SECS = 180;/);
  assert.match(modalSource, /<InputNumber/);
  assert.match(modalSource, /min=\{MIN_TIMEOUT_SECS\}/);
  assert.match(modalSource, /max=\{MAX_TIMEOUT_SECS\}/);
  assert.match(modalSource, /suffix=\{t\('plugins\.tasks\.captcha\.timeoutUnit'\)\}/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.timeout'\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.timeoutHint'\)/);

  // Outbound proxy is picked from the app proxy pool.
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.proxy'\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.proxyHint'\)/);
  assert.equal(modalSource.includes('proxyPlaceholder'), false);

  // Client validation messages.
  for (const key of [
    'baseUrlRequired',
    'baseUrlInvalid',
    'timeoutInvalid',
    'apiKeyRequired',
    'proxyProfileRequired',
  ]) {
    assert.match(
      modalSource,
      new RegExp(`t\\('plugins\\.tasks\\.captcha\\.${key}'\\)`),
      `validation copy ${key} should be referenced`,
    );
  }
  assert.match(modalSource, /const HTTP_URL_PATTERN = \/\^https\?:\\\/\\\/\[\^\\s\/\]\+\/i;/);
  assert.match(
    modalSource,
    /if \(isCaptchaApiKeyMissing\(\{\s*enabled,\s*hasSavedApiKey: hasApiKey,\s*apiKeyInput: apiKey,\s*clearSavedApiKey: clearApiKey,\s*\}\)\) \{\s*messages\.push\(t\('plugins\.tasks\.captcha\.apiKeyRequired'\)\);\s*\}/,
  );
});

test('CF auto-solve modal clears stale feedback on draft change and discards stale responses', () => {
  assert.match(
    modalSource,
    /const draftFeedbackKey = React\.useMemo\(\s*\(\) => buildCaptchaDraftFeedbackKey\(\{\s*enabled,\s*baseUrl,\s*apiKey,\s*clearApiKey,\s*timeoutSecs,\s*proxySelection,\s*\}\),\s*\[apiKey, baseUrl, clearApiKey, enabled, proxySelection, timeoutSecs\],\s*\);/,
  );
  // Any draft edit always clears old feedback, even while a request is in flight.
  assert.match(
    modalSource,
    /React\.useEffect\(\(\) => \{\s*if \(lastDraftFeedbackKeyRef\.current === draftFeedbackKey\) \{\s*return;\s*\}\s*lastDraftFeedbackKeyRef\.current = draftFeedbackKey;\s*setTestResult\(null\);\s*setSaveError\(null\);\s*\}, \[draftFeedbackKey\]\);/,
  );
  assert.equal(
    /if \(saving \|\| testing\) \{\s*return;\s*\}\s*setTestResult/.test(modalSource),
    false,
  );
  // Latest rendered key is readable synchronously by in-flight async handlers.
  assert.match(
    modalSource,
    /const currentDraftFeedbackKeyRef = React\.useRef\(draftFeedbackKey\);\s*currentDraftFeedbackKeyRef\.current = draftFeedbackKey;/,
  );
  assert.match(modalSource, /const requestDraftKey = currentDraftFeedbackKeyRef\.current;/);
  // Test success and failure both drop results for a draft that has changed.
  assert.match(
    modalSource,
    /const result = await testPluginTaskCaptchaSettings\(buildPatch\(\)\);\s*if \(requestDraftKey !== currentDraftFeedbackKeyRef\.current\) \{\s*return;\s*\}\s*setTestResult\(result\);/,
  );
  assert.match(
    modalSource,
    /catch \(error\) \{\s*if \(requestDraftKey !== currentDraftFeedbackKeyRef\.current\) \{\s*return;\s*\}\s*setTestResult\(\{ ok: false, errorCode: null, message: formatPluginError\(error\), balance: null \}\);/,
  );
  // Save errors are dropped when the draft changed while saving.
  assert.match(
    modalSource,
    /catch \(error\) \{\s*if \(requestDraftKey !== currentDraftFeedbackKeyRef\.current\) \{\s*return;\s*\}\s*setSaveError\(t\('plugins\.tasks\.captcha\.saveFailed', \{ error: formatPluginError\(error\) \}\)\);/,
  );
});

test('CF auto-solve settings contract carries proxySelection and drops the free-form proxy string', () => {
  const captchaSettingsInterface = pluginsApiSource.match(
    /export interface PluginTaskCaptchaSettings \{[\s\S]*?\n\}/,
  )?.[0] ?? '';
  const captchaPatchInterface = pluginsApiSource.match(
    /export interface PluginTaskCaptchaSettingsPatch \{[\s\S]*?\n\}/,
  )?.[0] ?? '';

  assert.match(captchaSettingsInterface, /proxySelection: ProxySelection;/);
  assert.equal(captchaSettingsInterface.includes('proxy: string;'), false);
  assert.match(captchaPatchInterface, /proxySelection\?: ProxySelection;/);
  assert.equal(captchaPatchInterface.includes('proxy?: string;'), false);
  assert.match(pluginsApiSource, /import type \{ ProxySelection \} from '\.\/proxyPoolApi';/);
});

test('CF auto-solve modal loads and submits the selected proxy profile instead of a URL', () => {
  assert.match(
    modalSource,
    /import ChannelProxySelect from '\.\/ChannelProxySelect';/,
  );
  assert.match(modalSource, /useProxyProfiles\(open\)/);
  assert.match(
    modalSource,
    /const \[proxySelection, setProxySelection\] = React\.useState<ProxySelection>\(\{ mode: 'inherit' \}\);/,
  );
  assert.match(
    modalSource,
    /setProxySelection\(normalizeCaptchaProxySelection\(settings\.proxySelection\)\);/,
  );
  assert.match(
    modalSource,
    /<ChannelProxySelect[\s\S]*?context="task-captcha"[\s\S]*?profiles=\{proxyProfiles\}[\s\S]*?profilesLoading=\{proxyProfilesLoading\}[\s\S]*?profilesLoadFailed=\{proxyProfilesLoadFailed\}[\s\S]*?allowedModes=\{CAPTCHA_PROXY_MODES\}[\s\S]*?allowedProtocols=\{CAPTCHA_PROXY_PROTOCOLS\}/,
  );
  assert.match(
    modalSource,
    /proxySelection: buildCaptchaProxyPatchSelection\(proxySelection\),/,
  );
  assert.match(
    modalSource,
    /const availableProxyProfiles = React\.useMemo\(\s*\(\) => filterCaptchaProxyProfiles\(proxyProfiles\),\s*\[proxyProfiles\],\s*\);/,
  );

  // The old free-form field and its URL validation are gone.
  assert.equal(/settings\.proxy\b/.test(modalSource), false);
  assert.equal(/patch\.proxy\s*=/.test(modalSource), false);
  assert.equal(modalSource.includes("t('plugins.tasks.captcha.proxyInvalid')"), false);
  assert.equal(/setProxy\(/.test(modalSource), false);
});

test('CF auto-solve modal validates profile mode locally before test or save', () => {
  assert.match(
    modalSource,
    /!isCaptchaProxySelectionValid\(proxySelection, availableProxyProfiles\)/,
  );
  assert.match(
    modalSource,
    /messages\.push\(t\('plugins\.tasks\.captcha\.proxyProfileRequired'\)\);/,
  );
  assert.match(
    modalSource,
    /const proxySelectionPending = proxySelection\.mode === 'profile' && proxyProfilesLoading;/,
  );
  assert.match(
    modalSource,
    /const blocked = loading\s*\|\| Boolean\(loadError\)\s*\|\| proxySelectionPending\s*\|\| validationMessages\.length > 0;/,
  );
  assert.match(modalSource, /if \(testing \|\| saving \|\| validationMessages\.length > 0\) return;/);
  assert.match(modalSource, /if \(saving \|\| testing \|\| validationMessages\.length > 0\) return;/);
});

test('CF auto-solve modal maps every known service error code to localized copy', () => {
  const errorCodes = [
    ['ERROR_KEY_DOES_NOT_EXIST', 'keyDoesNotExist'],
    ['ERROR_KEY_DENIED_ACCESS', 'keyDeniedAccess'],
    ['ERROR_ACCOUNT_EXPIRED', 'accountExpired'],
    ['ERROR_ZERO_BALANCE', 'zeroBalance'],
    ['ERROR_DAILY_LIMIT', 'dailyLimit'],
    ['ERROR_RATE_LIMIT', 'rateLimit'],
    ['ERROR_CONCURRENCY_LIMIT', 'concurrencyLimit'],
    ['ERROR_NO_SLOT_AVAILABLE', 'noSlotAvailable'],
    ['ERROR_SERVICE_UNAVAILABLE', 'serviceUnavailable'],
    ['ERROR_WRONG_PAGEURL', 'wrongPageUrl'],
    ['ERROR_WRONG_CAPTCHA_ID', 'wrongCaptchaId'],
    ['ERROR_PROXY_REQUIRED', 'proxyRequired'],
    ['ERROR_CF_CLEARANCE_FAILED', 'cfClearanceFailed'],
    ['ERROR_TIMEOUT', 'timeout'],
    ['ERROR_CAPTCHA_UNSOLVABLE', 'captchaUnsolvable'],
  ];
  for (const [errorCode, key] of errorCodes) {
    assert.match(
      modalSource,
      new RegExp(
        `case '${errorCode}':\\s*return t\\('plugins\\.tasks\\.captcha\\.errors\\.${key}'\\);`,
      ),
      `${errorCode} should map to plugins.tasks.captcha.errors.${key}`,
    );
  }
  assert.match(
    modalSource,
    /const mappedTitle = testResult\.errorCode \? captchaErrorTitle\(testResult\.errorCode\) : null;/,
  );
  assert.match(
    modalSource,
    /const title = mappedTitle \?\? \(message \|\| t\('plugins\.tasks\.captcha\.testFailed'\)\);/,
  );
  assert.match(
    modalSource,
    /const description = mappedTitle && message && message !== mappedTitle \? message : undefined;/,
  );
});

test('CF auto-solve modal reports probe balance, daily usage and failure details', () => {
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.testSuccess'\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.testFailed'\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.balance', \{ balance: String\(balance\.balance\) \}\)/);
  assert.match(
    modalSource,
    /if \(\s*balance\.dailyLimit !== null && balance\.dailyLimit !== undefined\s*&& balance\.dailyUsed !== null && balance\.dailyUsed !== undefined\s*\) \{\s*parts\.push\(t\('plugins\.tasks\.captcha\.dailyUsage', \{\s*used: String\(balance\.dailyUsed\),\s*limit: String\(balance\.dailyLimit\),\s*\}\)\);\s*\}/,
  );
  assert.match(
    modalSource,
    /setTestResult\(\{ ok: false, errorCode: null, message: formatPluginError\(error\), balance: null \}\);/,
  );
  assert.match(modalSource, /onSaved\?\.\(saved\);/);
  assert.match(modalSource, /message\.success\(t\('plugins\.tasks\.captcha\.saveSuccess'\)\);/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.saveFailed', \{ error: formatPluginError\(error\) \}\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.loadFailed', \{ error: loadError \}\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.retry'\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.loading'\)/);
});

test('CF auto-solve modal styles are defined with the 640px width and referenced by the component', () => {
  assert.match(
    overlaysStyles,
    /\.captchaModal :global\(\.ant-modal\) \{[\s\S]*?width: min\(640px, 92vw\) !important;[\s\S]*?\}/,
  );
  assert.match(
    overlaysStyles,
    /\.captchaBody \{[\s\S]*?display: flex;[\s\S]*?max-height: min\(640px, calc\(100vh - 170px\)\);[\s\S]*?overflow-y: auto;[\s\S]*?\}/,
  );
  assert.match(modalSource, /styles\.captchaModal/);
  assert.match(modalSource, /styles\.captchaBody/);
});
