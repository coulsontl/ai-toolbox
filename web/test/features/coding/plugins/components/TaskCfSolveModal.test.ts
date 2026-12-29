import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';

const readSource = (relativePath: string) =>
  readFileSync(new URL(relativePath, import.meta.url), 'utf8');

const modalSource = readSource(
  '../../../../../features/coding/plugins/components/TaskCfSolveModal.tsx',
);
const modalStyles = readSource(
  '../../../../../features/coding/plugins/components/TaskCfSolveModal.module.less',
);
const overlaysStyles = readSource(
  '../../../../../features/coding/plugins/components/TaskOverlays.module.less',
);
const pluginsApiSource = readSource('../../../../../services/pluginsApi.ts');
const modalLayoutSource = readSource('../../../../../components/common/modalLayout.ts');

test('CF auto-solve modal imports UI through @/ui and uses shared design-system controls', () => {
  assert.equal(/from ['"]antd['"]/.test(modalSource), false);
  assert.equal(/<Alert\b/.test(modalSource), false);
  assert.equal(/<Switch\b/.test(modalSource), false);
  assert.match(modalSource, /from '@\/ui'/);
  assert.match(modalSource, /\bInlineNotice\b/);
  assert.match(modalSource, /\bSegmentedTabs\b/);
  assert.match(modalSource, /<SegmentedTabs<CapabilityTab>/);
  assert.match(modalSource, /<InlineNotice\b/);
  assert.match(modalSource, /<AppSwitch\b/);
  assert.match(modalSource, /<AppButton\b/);
  assert.match(modalSource, /<AppIconButton\b/);
  assert.equal(/from ['"]@\/ui['"]/.test(modalSource), true);
  assert.equal(/<Segmented\b/.test(modalSource), false);
});

test('CF auto-solve modal uses WIDE_WORKBENCH_MODAL_WIDTH, centered modal and its own themed stylesheet', () => {
  assert.match(
    modalLayoutSource,
    /export const WIDE_WORKBENCH_MODAL_WIDTH = 'min\(1120px, 92vw\)';/,
  );
  assert.match(
    modalSource,
    /import \{ WIDE_WORKBENCH_MODAL_WIDTH \} from '@\/components\/common\/modalLayout';/,
  );
  assert.match(
    modalSource,
    /<Modal\s+open=\{open\}\s+centered\s+width=\{WIDE_WORKBENCH_MODAL_WIDTH\}/,
  );
  assert.match(modalSource, /rootClassName=\{styles\.modalRoot\}/);
  assert.match(modalSource, /styles\.layout/);
  assert.match(modalSource, /styles\.servicePane/);
  assert.match(modalSource, /styles\.editorPane/);
  assert.match(modalStyles, /\.modalRoot \{[\s\S]*?\.pluginThemeLight\(\);[\s\S]*?\}/);
  assert.match(
    modalStyles,
    /\.modalRoot \{[\s\S]*?:global\(\.ant-modal-centered\) \{\s*white-space: nowrap;\s*\}[\s\S]*?:global\(\.ant-modal-centered \.ant-modal\) \{\s*white-space: normal;\s*\}/,
  );
  assert.match(modalStyles, /:global\(\[data-theme='dark'\]\) \.modalRoot \{[\s\S]*?\.pluginThemeDark\(\);[\s\S]*?\}/);
  assert.match(modalStyles, /grid-template-columns: 276px minmax\(0, 1fr\);/);
  assert.match(modalStyles, /height: min\(600px, calc\(100vh - 280px\)\);/);
  assert.match(modalStyles, /@media \(max-width: 760px\)[\s\S]*?\.layout \{[\s\S]*?grid-template-columns: minmax\(0, 1fr\);/);
  assert.equal(modalStyles.includes('captchaModal'), false);
  assert.equal(modalStyles.includes('captchaBody'), false);
  // The old single-service modal styles in TaskOverlays are removed.
  assert.equal(overlaysStyles.includes('.captchaModal'), false);
  assert.equal(overlaysStyles.includes('.captchaBody'), false);
});

test('CF auto-solve modal lays out global rows as aligned form rows and left-aligns the footer notice', () => {
  assert.match(
    modalStyles,
    /\.fieldRow \{\s*display: grid;\s*min-width: 0;\s*grid-template-columns: 116px minmax\(0, 1fr\);/,
  );
  assert.match(
    modalStyles,
    /\.globalFieldRow \{\s*display: grid;\s*min-width: 0;\s*grid-template-columns: 72px minmax\(0, 1fr\);\s*align-items: start;\s*gap: 10px;\s*\}/,
  );
  assert.match(modalStyles, /\.globalToggleRow \{\s*align-items: center;\s*\}/);
  assert.match(modalStyles, /\.globalToggleLabel \{\s*padding-top: 0;\s*line-height: 22px;\s*\}/);
  assert.match(
    modalSource,
    /<section className=\{styles\.globalCard\}>[\s\S]*?<div className=\{combineClassNames\(styles\.globalFieldRow, styles\.globalToggleRow\)\}>\s*<span className=\{combineClassNames\(styles\.rowLabel, styles\.globalToggleLabel\)\}>\s*\{t\('plugins\.tasks\.captcha\.enabled'\)\}\s*<\/span>[\s\S]*?<AppSwitch/,
  );
  assert.match(modalSource, /className=\{styles\.toggleLine\}/);
  assert.match(
    modalSource,
    /<div className=\{styles\.globalFieldRow\}>\s*<span className=\{combineClassNames\(styles\.rowLabel, styles\.globalProxyLabel\)\}>/,
  );
  assert.match(
    modalStyles,
    /\.toggleLine \{\s*display: flex;[\s\S]*?min-height: 22px;[\s\S]*?align-items: center;[\s\S]*?gap: 8px;\s*\}/,
  );
  assert.match(modalStyles, /\.globalProxyLabel \{\s*padding-top: 5px;\s*\}/);
  assert.match(
    modalStyles,
    /@media \(max-width: 620px\) \{[\s\S]*?\.fieldRow \{\s*grid-template-columns: minmax\(0, 1fr\);\s*gap: 4px;\s*\}[\s\S]*?\.globalFieldRow \{\s*grid-template-columns: minmax\(0, 1fr\);\s*gap: 4px;\s*\}[\s\S]*?\.rowLabel,\s*\.globalProxyLabel,\s*\.globalToggleLabel \{\s*padding-top: 0;\s*text-align: left;\s*\}/,
  );
  for (const legacyClass of [
    'globalGrid',
    'globalSwitchBlock',
    'globalSwitchRow',
    'globalSwitchText',
    'globalSwitchTitle',
    'globalProxyBlock',
  ]) {
    assert.equal(modalSource.includes(legacyClass), false, `${legacyClass} should be removed from TSX`);
    assert.equal(modalStyles.includes(`.${legacyClass}`), false, `${legacyClass} should be removed from LESS`);
  }
  assert.match(modalStyles, /\.footer \{[^}]*text-align: left;[^}]*\}/);
  assert.match(modalStyles, /\.footerNotice \{[^}]*text-align: left;[^}]*\}/);
});

test('CF auto-solve modal API contract exposes per-service templates, parsing and probe types', () => {
  for (const snippet of [
    "export type PluginTaskCaptchaServicePreset = 'flaresolverr' | 'custom';",
    "export type PluginTaskCaptchaHttpMethod = 'GET' | 'POST' | 'PUT' | 'PATCH' | 'DELETE' | 'HEAD';",
    "export type PluginTaskCaptchaBodyType = 'none' | 'json' | 'form' | 'raw';",
    /export interface PluginTaskCaptchaKeyValue \{\s*name: string;\s*value: string;\s*\}/,
    /export interface PluginTaskCaptchaRequestTemplate \{\s*method: PluginTaskCaptchaHttpMethod;\s*url: string;\s*headers: PluginTaskCaptchaKeyValue\[\];\s*query: PluginTaskCaptchaKeyValue\[\];\s*bodyType: PluginTaskCaptchaBodyType;\s*body: string;\s*\}/,
    /export interface PluginTaskCaptchaPollConfig \{\s*enabled: boolean;\s*intervalMs: number;\s*request: PluginTaskCaptchaRequestTemplate;\s*\}/,
    /export interface PluginTaskCaptchaResultParseConfig \{[\s\S]*?taskIdPaths: string\[\];[\s\S]*?statusPaths: string\[\];[\s\S]*?successStatusValues: string\[\];[\s\S]*?failureStatusValues: string\[\];[\s\S]*?errorFlagPaths: string\[\];[\s\S]*?successFlagPaths: string\[\];[\s\S]*?successFlagValues: string\[\];[\s\S]*?errorCodePaths: string\[\];[\s\S]*?errorMessagePaths: string\[\];[\s\S]*?tokenPaths: string\[\];[\s\S]*?userAgentPaths: string\[\];[\s\S]*?cookieValuePaths: string\[\];[\s\S]*?cookieNamePaths: string\[\];[\s\S]*?cookieDomainPaths: string\[\];[\s\S]*?cookiePathPaths: string\[\];[\s\S]*?cookieHttpOnlyPaths: string\[\];[\s\S]*?cookieSecurePaths: string\[\];[\s\S]*?proxyPaths: string\[\];\s*\}/,
    /export interface PluginTaskCaptchaActionConfig \{\s*enabled: boolean;\s*submit: PluginTaskCaptchaRequestTemplate;\s*poll: PluginTaskCaptchaPollConfig;\s*parse: PluginTaskCaptchaResultParseConfig;\s*\}/,
    /export interface PluginTaskCaptchaProbeParseConfig \{[\s\S]*?errorFlagPaths: string\[\];[\s\S]*?successFlagPaths: string\[\];[\s\S]*?successFlagValues: string\[\];[\s\S]*?errorCodePaths: string\[\];[\s\S]*?errorMessagePaths: string\[\];[\s\S]*?balancePaths: string\[\];[\s\S]*?quotaTotalPaths: string\[\];[\s\S]*?quotaUsedPaths: string\[\];[\s\S]*?dailyLimitPaths: string\[\];[\s\S]*?dailyUsedPaths: string\[\];\s*\}/,
    /export interface PluginTaskCaptchaProbeConfig \{\s*enabled: boolean;\s*request: PluginTaskCaptchaRequestTemplate;\s*parse: PluginTaskCaptchaProbeParseConfig;\s*\}/,
    /export interface PluginTaskCaptchaService \{\s*id: string;\s*name: string;\s*preset: PluginTaskCaptchaServicePreset;\s*enabled: boolean;\s*baseUrl: string;\s*hasApiKey: boolean;\s*timeoutSecs: number;\s*turnstile: PluginTaskCaptchaActionConfig;\s*cfClearance: PluginTaskCaptchaActionConfig;\s*probe: PluginTaskCaptchaProbeConfig;\s*\}/,
    /export interface PluginTaskCaptchaServicePatch \{[\s\S]*?id\?: string;[\s\S]*?apiKey\?: string;[\s\S]*?clearApiKey\?: boolean;[\s\S]*?turnstile\?: PluginTaskCaptchaActionConfig;[\s\S]*?cfClearance\?: PluginTaskCaptchaActionConfig;[\s\S]*?probe\?: PluginTaskCaptchaProbeConfig;\s*\}/,
    /export interface PluginTaskCaptchaSettings \{\s*enabled: boolean;\s*proxySelection: ProxySelection;\s*services: PluginTaskCaptchaService\[\];\s*\}/,
    /export interface PluginTaskCaptchaSettingsPatch \{\s*enabled\?: boolean;\s*proxySelection\?: ProxySelection;\s*services\?: PluginTaskCaptchaServicePatch\[\];\s*\}/,
    /export interface PluginTaskCaptchaTestResult \{\s*ok: boolean;\s*probeSkipped\?: boolean;\s*serviceId\?: string \| null;\s*errorCode\?: string \| null;\s*message\?: string \| null;\s*balance\?: PluginTaskCaptchaBalance \| null;\s*\}/,
    'export const getPluginTaskCaptchaSettings = (): Promise<PluginTaskCaptchaSettings> =>\n  invoke<PluginTaskCaptchaSettings>(\'plugins_task_captcha_get\');',
    'export const savePluginTaskCaptchaSettings = (\n  patch: PluginTaskCaptchaSettingsPatch,\n): Promise<PluginTaskCaptchaSettings> =>\n  invoke<PluginTaskCaptchaSettings>(\'plugins_task_captcha_save\', { patch });',
    'export const testPluginTaskCaptchaSettings = (\n  serviceId?: string | null,\n  draftPatch?: PluginTaskCaptchaSettingsPatch | null,\n): Promise<PluginTaskCaptchaTestResult> =>\n  invoke<PluginTaskCaptchaTestResult>(\'plugins_task_captcha_test\', {\n    serviceId: serviceId ?? null,\n    draftPatch: draftPatch ?? null,\n  });',
  ]) {
    if (typeof snippet === 'string') {
      assert.equal(pluginsApiSource.includes(snippet), true, `missing API contract: ${snippet}`);
    } else {
      assert.match(pluginsApiSource, snippet);
    }
  }
  assert.match(pluginsApiSource, /import type \{ ProxySelection \} from '\.\/proxyPoolApi';/);
});

test('CF auto-solve modal keeps the global switch and shared connection proxy selector', () => {
  assert.match(modalSource, /import ChannelProxySelect from '\.\/ChannelProxySelect';/);
  assert.match(modalSource, /useProxyProfiles\(open\)/);
  const channelProxySelectSource = modalSource.match(/<ChannelProxySelect[\s\S]*?\/>/)?.[0] ?? '';
  assert.notEqual(channelProxySelectSource, '');
  assert.match(
    channelProxySelectSource,
    /context="task-captcha"[\s\S]*?value=\{proxySelection\}[\s\S]*?onChange=\{setProxySelection\}[\s\S]*?profiles=\{proxyProfiles\}[\s\S]*?profilesLoading=\{proxyProfilesLoading\}[\s\S]*?profilesLoadFailed=\{proxyProfilesLoadFailed\}[\s\S]*?allowedModes=\{CAPTCHA_PROXY_MODES\}/,
  );
  // Connection proxy supports every mode and protocol (system + SOCKS5 included).
  assert.equal(channelProxySelectSource.includes('allowedProtocols'), false);
  assert.equal(modalSource.includes('CAPTCHA_PROXY_PROTOCOLS'), false);
  assert.match(modalSource, /const availableProxyProfiles = React\.useMemo\(\s*\(\) => filterCaptchaProxyProfiles\(proxyProfiles\),\s*\[proxyProfiles\],\s*\);/);
  assert.match(modalSource, /proxySelection: buildCaptchaProxyPatchSelection\(proxySelection\)/);
  assert.equal(modalSource.includes('proxyPlaceholder'), false);
  assert.equal(/patch\.proxy\s*=/.test(modalSource), false);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.enabled'\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.enabledHint'\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.proxy'\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.proxyHint'\)/);
  assert.match(modalSource, /!isCaptchaProxySelectionValid\(proxySelection, availableProxyProfiles\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.proxyProfileRequired'\)/);
});

test('CF auto-solve modal manages an ordered priority service list with add, move and delete', () => {
  assert.match(modalSource, /createCustomCaptchaServiceDraft/);
  assert.match(modalSource, /createFlareSolverrCaptchaServiceDraft/);
  assert.match(modalSource, /MAX_CAPTCHA_SERVICES/);
  assert.match(modalSource, /moveCaptchaService\(current, index, direction\)/);
  assert.match(modalSource, /<Dropdown[\s\S]*?items: addServiceMenuItems[\s\S]*?handleAddService/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.serviceListTitle', \{ count: services\.length \}\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.addService'\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.addPresetFlareSolverr'\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.addCustomService'\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.serviceListEmptyTitle'\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.serviceListEmptyDescription'\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.serviceLimitReached', \{ max: MAX_CAPTCHA_SERVICES \}\)/);
  assert.match(modalSource, /className=\{styles\.serviceRank\}>\#\{index \+ 1\}</);
  assert.match(modalSource, /summarizeServiceHost\(service\.baseUrl\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.moveUp'\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.moveDown'\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.deleteService'\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.serviceInvalidHint'\)/);
  assert.match(modalSource, /const serviceIssuesById = React\.useMemo/);
  assert.match(modalSource, /validateCaptchaServiceDraft\(service\)/);
});

test('CF auto-solve modal offers only the self-hosted FlareSolverr and custom presets', () => {
  assert.match(modalSource, /createFlareSolverrCaptchaServiceDraft/);
  assert.match(modalSource, /createCustomCaptchaServiceDraft/);
  assert.equal(/pigeonw/i.test(modalSource), false);
  assert.equal(/createPigeonwCaptchaServiceDraft/.test(modalSource), false);
  assert.match(
    modalSource,
    /\{ key: 'flaresolverr', label: t\('plugins\.tasks\.captcha\.presetNameFlareSolverr'\) \},\s*\{ key: 'custom', label: t\('plugins\.tasks\.captcha\.presetNameCustom'\) \},/,
  );
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.presetNameFlareSolverr'\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.addPresetFlareSolverr'\)/);
  assert.match(
    modalSource,
    /onClick=\{\(\) => handleAddService\('flaresolverr'\)\}[\s\S]*?t\('plugins\.tasks\.captcha\.addPresetFlareSolverr'\)[\s\S]*?onClick=\{\(\) => handleAddService\('custom'\)\}[\s\S]*?t\('plugins\.tasks\.captcha\.addCustomService'\)/,
  );
  assert.match(
    modalSource,
    /preset === 'flaresolverr'\s*\?\s*createFlareSolverrCaptchaServiceDraft\(\s*id,\s*t\('plugins\.tasks\.captcha\.presetNameFlareSolverr'\),\s*\)\s*:\s*createCustomCaptchaServiceDraft/,
  );
  assert.match(modalSource, /setActiveTab\(preset === 'flaresolverr' \? 'cfClearance' : 'turnstile'\);/);
  assert.match(
    modalSource,
    /if \(preset === 'flaresolverr'\) \{\s*return t\('plugins\.tasks\.captcha\.presetBadgeFlareSolverr'\);\s*\}\s*return t\('plugins\.tasks\.captcha\.presetBadgeCustom'\);/,
  );
});

test('CF auto-solve modal renders the selected service basic fields and secret actions', () => {
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.basicSection'\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.serviceName'\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.serviceNamePlaceholder'\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.baseUrl'\)/);
  assert.match(modalSource, /placeholder=\{t\('plugins\.tasks\.captcha\.baseUrlPlaceholder'\)\}/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.baseUrlHint'\)/);
  assert.match(modalSource, /<Input\.Password/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.apiKey'\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.apiKeySavedPlaceholder'\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.apiKeyPlaceholder'\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.apiKeyHint'\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.clearSecret'\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.undoClearSecret'\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.secretClearedHint'\)/);
  assert.match(modalSource, /className=\{styles\.secretRow\}/);
  assert.match(modalSource, /className=\{styles\.secretClearedHint\}/);
  assert.match(modalSource, /MIN_CAPTCHA_TIMEOUT_SECS/);
  assert.match(modalSource, /MAX_CAPTCHA_TIMEOUT_SECS/);
  assert.match(modalSource, /<InputNumber/);
  assert.match(modalSource, /suffix=\{t\('plugins\.tasks\.captcha\.timeoutUnit'\)\}/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.timeout'\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.timeoutHint'\)/);
  assert.match(modalSource, /placeholder=\{service\.hasApiKey && !service\.clearApiKey\s*\? t\('plugins\.tasks\.captcha\.apiKeySavedPlaceholder'\)\s*: t\('plugins\.tasks\.captcha\.apiKeyPlaceholder'\)\}/);
  assert.match(modalSource, /apiKey: nextKey,\s*clearApiKey: nextKey \? false : current\.clearApiKey/);
  assert.match(modalSource, /clearApiKey: !service\.clearApiKey/);
});

test('CF auto-solve modal collapses the protocol section by default with a compact summary header', () => {
  assert.match(
    modalSource,
    /const \[protocolExpanded, setProtocolExpanded\] = React\.useState\(false\);/,
  );
  assert.match(
    modalSource,
    /React\.useEffect\(\(\) => \{\s*setProtocolExpanded\(false\);\s*\}, \[selectedServiceId\]\);/,
  );
  assert.match(
    modalSource,
    /<button\s+type="button"\s+className=\{styles\.protocolToggle\}\s+aria-expanded=\{protocolExpanded\}/,
  );
  assert.match(modalSource, /ChevronDown size=\{15\} aria-hidden="true"/);
  assert.match(modalSource, /ChevronRight size=\{15\} aria-hidden="true"/);
  assert.match(modalSource, /protocolSummaryLabels/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.protocolSummaryCfClearance'\)/);
  assert.match(modalSource, /hasProtocolIssues/);
  assert.match(modalSource, /PROTOCOL_ISSUE_CODES/);
  assert.match(modalSource, /isProtocolValidationIssue/);
  assert.match(modalSource, /<TriangleAlert size=\{13\} aria-hidden="true" \/>/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.expand'\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.collapse'\)/);
  assert.match(
    modalSource,
    /\{protocolExpanded \? \(\s*<div className=\{styles\.protocolBody\}>\s*<SegmentedTabs<CapabilityTab>\s+className=\{styles\.protocolTabs\}/,
  );
  assert.match(modalStyles, /\.protocolTabs \{[^}]*flex: 0 0 auto;[^}]*align-self: flex-start;/);
  // Collapsed content is conditionally unmounted, never hidden with CSS.
  const protocolBodyRule = modalStyles.match(/\.protocolBody \{[^}]*\}/)?.[0] ?? '';
  assert.notEqual(protocolBodyRule, '');
  assert.equal(/max-height|opacity|display:\s*none/.test(protocolBodyRule), false);
});

test('CF auto-solve modal exposes the three capability tabs, template editors, advanced fields and variable hints', () => {
  assert.match(modalSource, /type CapabilityTab = 'turnstile' \| 'cfClearance' \| 'probe';/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.protocolSection'\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.tabTurnstile'\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.tabCfClearance'\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.tabProbe'\)/);
  assert.match(modalSource, /CAPTCHA_ALLOWED_VARIABLES\.map/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.variablesLabel'\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.splitProxyHint'\)/);
  assert.equal(modalSource.includes('{`{{${variable}}}`}'), true);
  assert.match(modalSource, /CapabilityTab/);
  assert.match(modalSource, /<ActionCapabilityPanel/);
  assert.match(modalSource, /<ProbeCapabilityPanel/);
  assert.match(modalSource, /capability="turnstile"/);
  assert.match(modalSource, /capability="cfClearance"/);
  assert.match(modalSource, /capability="probe"|probe=\{service\.probe\}/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.turnstileEnableHint'\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.cfClearanceEnableHint'\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.probeEnableHint'\)/);
  assert.match(modalSource, /RequestTemplateEditor/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.requestMethod'\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.requestUrl'\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.headers'\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.query'\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.addHeader'\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.addQuery'\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.bodyType'\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.bodyTypeNone'\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.bodyTypeJson'\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.bodyTypeForm'\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.bodyTypeRaw'\)/);
  assert.match(modalSource, /CAPTCHA_HTTP_METHODS\.map/);
  assert.match(modalSource, /CAPTCHA_BODY_TYPES\.map/);
  assert.match(modalSource, /Input\.TextArea/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.pollSection'\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.pollInterval'\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.pollRequestTitle'\)/);
  assert.match(modalSource, /MIN_CAPTCHA_POLL_INTERVAL_MS/);
  assert.match(modalSource, /MAX_CAPTCHA_POLL_INTERVAL_MS/);
  assert.match(modalSource, /DEFAULT_CAPTCHA_POLL_INTERVAL_MS/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.parseSection'\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.parseHint'\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.advancedFields'\)/);
  assert.match(modalSource, /aria-expanded=\{advancedOpen\}/);
  assert.match(modalSource, /\{advancedOpen \? \(/);
  assert.match(modalSource, /joinLines|splitLines/);
  assert.match(modalSource, /joinCommaValues/);
  assert.match(modalSource, /splitCommaValues/);
  assert.match(modalSource, /parseFieldLabel\('taskIdPaths', t\)/);
  assert.match(modalSource, /parseFieldLabel\('statusPaths', t\)/);
  assert.match(modalSource, /parseFieldLabel\('tokenPaths', t\)/);
  assert.match(modalSource, /parseFieldLabel\('cookieValuePaths', t\)/);
  assert.match(modalSource, /parseFieldLabel\('userAgentPaths', t\)/);
  assert.match(modalSource, /parseFieldLabel\('proxyPaths', t\)/);
  assert.match(modalSource, /parseFieldLabel\('balancePaths', t\)/);
  assert.match(modalSource, /parseFieldLabel\('quotaTotalPaths', t\)/);
  assert.match(modalSource, /parseFieldLabel\('quotaUsedPaths', t\)/);
  assert.match(modalSource, /parseFieldLabel\('dailyLimitPaths', t\)/);
  assert.match(modalSource, /parseFieldLabel\('dailyUsedPaths', t\)/);
});

test('CF auto-solve modal tests the selected service draft per service with isolated feedback and race guards', () => {
  assert.match(modalSource, /getPluginTaskCaptchaSettings\(\)/);
  assert.match(modalSource, /const loadedServices = \(settings\.services \?\? \[\]\)\.map\(captchaServiceDraftFromView\);/);
  assert.match(modalSource, /setServices\(loadedServices\)/);
  assert.match(modalSource, /buildCaptchaServicePatch\(\s*service,\s*persistedIds\.has\(service\.id\),\s*\)/);
  assert.match(modalSource, /services: services\.map\(\(service\) => buildCaptchaServicePatch\(service, true\)\)/);
  assert.match(modalSource, /savePluginTaskCaptchaSettings\(buildSettingsPatch\(\)\)/);
  assert.match(modalSource, /const draftPatch = buildTestPatch\(\);/);
  assert.match(modalSource, /testPluginTaskCaptchaSettings\(service\.id, draftPatch\)/);
  assert.match(modalSource, /const \[testingById, setTestingById\] = React\.useState<Record<string, boolean>>\(\{\}\);/);
  assert.match(modalSource, /const \[testResults, setTestResults\] = React\.useState<Record<string, PluginTaskCaptchaTestResult>>\(\{\}\);/);
  assert.match(modalSource, /buildServiceDraftFeedbackKey\(service\)/);
  assert.match(modalSource, /const currentServiceFeedbackKeysRef = React\.useRef\(serviceFeedbackKeys\);\s*currentServiceFeedbackKeysRef\.current = serviceFeedbackKeys;/);
  assert.match(modalSource, /const requestDraftKey = currentServiceFeedbackKeysRef\.current\.get\(service\.id\)\s*\?\? buildServiceDraftFeedbackKey\(service\);/);
  assert.match(modalSource, /if \(requestSession !== sessionRef\.current\) return;\s*if \(currentServiceFeedbackKeysRef\.current\.get\(service\.id\) !== requestDraftKey\) return;\s*setTestResults\(\(current\) => \(\{ \.\.\.current, \[service\.id\]: result \}\)\);/);
  assert.match(modalSource, /if \(requestSession !== sessionRef\.current\) return;\s*if \(currentServiceFeedbackKeysRef\.current\.get\(service\.id\) !== requestDraftKey\) return;\s*setTestResults\(\(current\) => \(\{/);
  // Editing one service clears only that service's result; removed services are pruned too.
  assert.match(modalSource, /for \(const \[id, key\] of serviceFeedbackKeys\) \{\s*if \(previous\.get\(id\) !== key\) \{\s*changedIds\.add\(id\);\s*\}\s*\}/);
  assert.match(modalSource, /if \(id in next\) \{\s*delete next\[id\];\s*changed = true;\s*\}/);
  assert.match(modalSource, /className=\{styles\.testResult\}/);
  assert.match(modalSource, /setTestingById\(\(current\) => \(\{ \.\.\.current, \[service\.id\]: true \}\)\);\s*try \{\s*const result = await testPluginTaskCaptchaSettings\(service\.id, draftPatch\);/);
  assert.match(modalSource, /const isTesting = Boolean\(testingById\[service\.id\]\);/);
  assert.match(modalSource, /const testResult = testResults\[service\.id\] \?\? null;/);
  assert.match(modalSource, /loading=\{isTesting\}/);
  assert.match(modalSource, /disabled=\{testDisabled\}/);
});

test('CF auto-solve modal shows probeSkipped as an info notice instead of a success state', () => {
  assert.match(
    modalSource,
    /if \(result\.probeSkipped\) \{\s*return <InlineNotice type="info" title=\{t\('plugins\.tasks\.captcha\.probeSkipped'\)\} \/>;\s*\}\s*if \(!result\.ok\) \{/,
  );
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.probeSkipped'\)/);
  assert.equal(
    /result\.probeSkipped[\s\S]{0,120}type="success"/.test(modalSource),
    false,
  );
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
  assert.match(modalSource, /const mappedTitle = result\.errorCode \? captchaErrorTitle\(result\.errorCode, t\) : null;/);
  assert.match(modalSource, /const title = mappedTitle \?\? \(messageText \|\| t\('plugins\.tasks\.captcha\.testFailed'\)\);/);
  assert.match(modalSource, /const description = mappedTitle && messageText && messageText !== mappedTitle\s*\? messageText\s*: undefined;/);
  assert.match(modalSource, /setTestResults\(\(current\) => \(\{[\s\S]*?ok: false,[\s\S]*?serviceId: service\.id,[\s\S]*?errorCode: null,[\s\S]*?message: formatPluginError\(error\),/);
});

test('CF auto-solve modal reports probe balance, quota, daily usage and failure details', () => {
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.testSuccess'\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.testFailed'\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.balance', \{ balance: String\(balance\.balance\) \}\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.quotaUsage', \{\s*used: String\(balance\.quotaUsed\),\s*total: String\(balance\.quotaTotal\),\s*\}\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.dailyUsage', \{\s*used: String\(balance\.dailyUsed\),\s*limit: String\(balance\.dailyLimit\),\s*\}\)/);
  assert.match(modalSource, /onSaved\?\.\(saved\);/);
  assert.match(modalSource, /message\.success\(t\('plugins\.tasks\.captcha\.saveSuccess'\)\);/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.saveFailed', \{ error: formatPluginError\(error\) \}\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.loadFailed', \{ error: loadError \}\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.retry'\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.loading'\)/);
});

test('CF auto-solve modal aggregates validation, blocks save and clears stale feedback', () => {
  assert.match(modalSource, /describeValidationIssue\(issue, t\)/);
  assert.match(modalSource, /const validationSummaryItems = React\.useMemo\(\(\) => \{[\s\S]*?if \(proxyValidationMessage\) \{\s*items\.push\(proxyValidationMessage\);\s*\}[\s\S]*?for \(const service of services\) \{[\s\S]*?for \(const issue of issues\) \{\s*items\.push\(`\$\{name\}: \$\{describeValidationIssue\(issue, t\)\}`\);\s*\}\s*\}\s*return items;\s*\}, \[proxyValidationMessage, serviceIssuesById, services, t\]\);/);
  assert.match(modalSource, /isCaptchaEnabledWithoutService\(enabled, services\)/);
  assert.match(modalSource, /<InlineNotice type="warning" title=\{t\('plugins\.tasks\.captcha\.noEnabledService'\)\} \/>/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.serviceIssuesTitle'\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.validation\.capabilityRequired'\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.validation\.unknownVariable'/);
  assert.match(modalSource, /type="error"[\s\S]*?title=\{t\('plugins\.tasks\.captcha\.validationSummaryTitle'\)\}/);
  assert.match(modalSource, /const blocked = loading\s*\|\| Boolean\(loadError\)\s*\|\| proxySelectionPending\s*\|\| missingEnabledService\s*\|\| validationSummaryItems\.length > 0;/);
  assert.match(modalSource, /disabled=\{saving \|\| anyTesting \|\| blocked\}/);
  assert.match(modalSource, /buildCaptchaSettingsFeedbackKey\(\{ enabled, proxySelection, services \}\)/);
  assert.match(modalSource, /if \(previousSettingsFeedbackKeyRef\.current === settingsFeedbackKey\) \{\s*return;\s*\}\s*previousSettingsFeedbackKeyRef\.current = settingsFeedbackKey;\s*setSaveError\(null\);/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.saveFailed'/);
  assert.match(modalSource, /const proxySelectionPending = proxySelection\.mode === 'profile' && proxyProfilesLoading;/);
  for (const key of [
    'nameRequired',
    'capabilityRequired',
    'submitUrlRequired',
    'jsonBodyInvalid',
    'pollIntervalInvalid',
    'pollUrlRequired',
    'pollTaskIdPathsRequired',
    'tokenPathsRequired',
    'cookieValuePathsRequired',
    'probeUrlRequired',
    'unknownVariable',
  ]) {
    assert.match(
      modalSource,
      new RegExp(`t\\('plugins\\.tasks\\.captcha\\.validation\\.${key}'`),
      `validation copy ${key} should be referenced`,
    );
  }
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.baseUrlInvalid'\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.timeoutInvalid'\)/);
  assert.match(modalSource, /t\('plugins\.tasks\.captcha\.apiKeyRequired'\)/);
});
