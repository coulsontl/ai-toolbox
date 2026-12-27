/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';

import type { PluginTaskCaptchaService } from '../../../../../services/pluginsApi.ts';
import {
  CAPTCHA_ALLOWED_VARIABLES,
  CAPTCHA_BODY_TYPES,
  CAPTCHA_HTTP_METHODS,
  DEFAULT_CAPTCHA_POLL_INTERVAL_MS,
  DEFAULT_CAPTCHA_TIMEOUT_SECS,
  MAX_CAPTCHA_POLL_INTERVAL_MS,
  MAX_CAPTCHA_SERVICES,
  MAX_CAPTCHA_TIMEOUT_SECS,
  MIN_CAPTCHA_POLL_INTERVAL_MS,
  MIN_CAPTCHA_TIMEOUT_SECS,
  buildCaptchaServicePatch,
  buildServiceDraftFeedbackKey,
  captchaServiceDraftFromView,
  createCustomCaptchaServiceDraft,
  createFlareSolverrCaptchaServiceDraft,
  findUnknownCaptchaVariables,
  joinCommaValues,
  joinLines,
  moveCaptchaService,
  splitCommaValues,
  splitLines,
  summarizeServiceHost,
  validateCaptchaServiceDraft,
} from '../../../../../features/coding/plugins/utils/captchaServiceHelpers.ts';

const issueCodes = (draft: Parameters<typeof validateCaptchaServiceDraft>[0]) =>
  validateCaptchaServiceDraft(draft).map((issue) => issue.code);

const validService = () => {
  const draft = createCustomCaptchaServiceDraft('svc-1', 'Solver');
  draft.baseUrl = 'https://solver.example.com';
  draft.cfClearance.enabled = true;
  draft.probe.enabled = true;
  draft.turnstile.submit.headers = [{ name: 'Authorization', value: 'Bearer {{apiKey}}' }];
  return draft;
};

test('captcha service constants expose the documented bounds and enums', () => {
  assert.equal(MAX_CAPTCHA_SERVICES, 20);
  assert.equal(DEFAULT_CAPTCHA_TIMEOUT_SECS, 60);
  assert.equal(MIN_CAPTCHA_TIMEOUT_SECS, 10);
  assert.equal(MAX_CAPTCHA_TIMEOUT_SECS, 180);
  assert.equal(DEFAULT_CAPTCHA_POLL_INTERVAL_MS, 1000);
  assert.equal(MIN_CAPTCHA_POLL_INTERVAL_MS, 100);
  assert.equal(MAX_CAPTCHA_POLL_INTERVAL_MS, 10000);
  assert.deepEqual([...CAPTCHA_HTTP_METHODS], ['GET', 'POST', 'PUT', 'PATCH', 'DELETE', 'HEAD']);
  assert.deepEqual([...CAPTCHA_BODY_TYPES], ['none', 'json', 'form', 'raw']);
  assert.deepEqual([...CAPTCHA_ALLOWED_VARIABLES], [
    'baseUrl',
    'apiKey',
    'timeout',
    'timeoutMs',
    'proxy',
    'proxyOrigin',
    'proxyProtocol',
    'proxyHost',
    'proxyPort',
    'proxyUsername',
    'proxyPassword',
    'url',
    'sitekey',
    'action',
    'cdata',
    'taskId',
  ]);
});

test('createCustomCaptchaServiceDraft starts with Turnstile only and a clean POST JSON skeleton', () => {
  const draft = createCustomCaptchaServiceDraft('draft-1', 'My Solver');
  assert.equal(draft.id, 'draft-1');
  assert.equal(draft.name, 'My Solver');
  assert.equal(draft.preset, 'custom');
  assert.equal(draft.enabled, true);
  assert.equal(draft.baseUrl, '');
  assert.equal(draft.timeoutSecs, 60);
  assert.equal(draft.hasApiKey, false);

  assert.equal(draft.turnstile.enabled, true);
  assert.equal(draft.cfClearance.enabled, false);
  assert.equal(draft.probe.enabled, false);
  assert.equal(draft.turnstile.submit.method, 'POST');
  assert.equal(draft.turnstile.submit.bodyType, 'json');
  assert.equal(JSON.parse(draft.turnstile.submit.body).url, '{{url}}');
  assert.deepEqual(draft.turnstile.submit.headers, []);
  assert.deepEqual(draft.turnstile.poll.request.headers, [
    { name: 'Accept', value: 'application/json' },
  ]);
  // The skeleton must not require an API key until the user references {{apiKey}}.
  assert.deepEqual(issueCodes(draft), []);
});

test('createCustomCaptchaServiceDraft uses a fallback default name', () => {
  const draft = createCustomCaptchaServiceDraft('draft-default');
  assert.ok(draft.name.trim().length > 0);
});

test('createFlareSolverrCaptchaServiceDraft builds the self-hosted synchronous preset', () => {
  const draft = createFlareSolverrCaptchaServiceDraft('fs-1', 'My FlareSolverr');
  assert.equal(draft.id, 'fs-1');
  assert.equal(draft.name, 'My FlareSolverr');
  assert.equal(draft.preset, 'flaresolverr');
  assert.equal(draft.enabled, true);
  assert.equal(draft.baseUrl, 'http://127.0.0.1:8191');
  assert.equal(draft.timeoutSecs, 60);
  assert.equal(draft.hasApiKey, false);
  assert.equal(draft.apiKey, '');
  assert.equal(draft.clearApiKey, false);

  assert.equal(draft.cfClearance.enabled, true);
  assert.equal(draft.turnstile.enabled, false);
  assert.equal(draft.probe.enabled, true);

  const expectedFlareSolverrBody = {
    cmd: 'request.get',
    url: '{{url}}',
    maxTimeout: '{{timeoutMs}}',
    returnOnlyCookies: true,
    proxy: {
      url: '{{proxyOrigin}}',
      username: '{{proxyUsername}}',
      password: '{{proxyPassword}}',
    },
  };
  for (const action of [draft.cfClearance, draft.turnstile]) {
    assert.equal(action.submit.method, 'POST');
    assert.equal(action.submit.url, '{{baseUrl}}/v1');
    assert.deepEqual(action.submit.headers, []);
    assert.deepEqual(action.submit.query, []);
    assert.equal(action.submit.bodyType, 'json');
    assert.deepEqual(JSON.parse(action.submit.body), expectedFlareSolverrBody);
    assert.equal(action.poll.enabled, false);
    assert.equal(action.poll.intervalMs, 1000);
    assert.equal(action.poll.request.method, 'GET');
    assert.equal(action.poll.request.url, '');
    assert.deepEqual(action.poll.request.headers, []);
    assert.deepEqual(action.poll.request.query, []);
    assert.equal(action.poll.request.bodyType, 'none');
    assert.equal(action.poll.request.body, '');
    assert.deepEqual(action.parse.successFlagPaths, ['$.status']);
    assert.deepEqual(action.parse.successFlagValues, ['ok']);
    assert.deepEqual(action.parse.errorMessagePaths, ['$.message', '$.error']);
    assert.deepEqual(action.parse.userAgentPaths, ['$.solution.userAgent']);
    assert.deepEqual(action.parse.cookieValuePaths, [
      "$.solution.cookies[?@.name=='cf_clearance'].value",
    ]);
    assert.deepEqual(action.parse.cookieNamePaths, [
      "$.solution.cookies[?@.name=='cf_clearance'].name",
    ]);
    assert.deepEqual(action.parse.cookieDomainPaths, [
      "$.solution.cookies[?@.name=='cf_clearance'].domain",
    ]);
    assert.deepEqual(action.parse.cookiePathPaths, [
      "$.solution.cookies[?@.name=='cf_clearance'].path",
    ]);
    assert.deepEqual(action.parse.cookieHttpOnlyPaths, [
      "$.solution.cookies[?@.name=='cf_clearance'].httpOnly",
    ]);
    assert.deepEqual(action.parse.cookieSecurePaths, [
      "$.solution.cookies[?@.name=='cf_clearance'].secure",
    ]);
    assert.deepEqual(action.parse.taskIdPaths, []);
    assert.deepEqual(action.parse.statusPaths, []);
    assert.deepEqual(action.parse.successStatusValues, []);
    assert.deepEqual(action.parse.failureStatusValues, []);
    assert.deepEqual(action.parse.errorFlagPaths, []);
    assert.deepEqual(action.parse.errorCodePaths, []);
    assert.deepEqual(action.parse.proxyPaths, []);
  }
  assert.deepEqual(draft.cfClearance.parse.tokenPaths, []);
  assert.deepEqual(draft.turnstile.parse.tokenPaths, ['$.solution.turnstile_token']);

  assert.equal(draft.probe.enabled, true);
  assert.equal(draft.probe.request.method, 'GET');
  assert.equal(draft.probe.request.url, '{{baseUrl}}/health');
  assert.deepEqual(draft.probe.request.headers, [
    { name: 'Accept', value: 'application/json' },
  ]);
  assert.deepEqual(draft.probe.request.query, []);
  assert.equal(draft.probe.request.bodyType, 'none');
  assert.equal(draft.probe.request.body, '');
  assert.deepEqual(draft.probe.parse, {
    errorFlagPaths: [],
    successFlagPaths: ['$.status'],
    successFlagValues: ['ok'],
    errorCodePaths: [],
    errorMessagePaths: ['$.message', '$.error'],
    balancePaths: [],
    quotaTotalPaths: [],
    quotaUsedPaths: [],
    dailyLimitPaths: [],
    dailyUsedPaths: [],
  });

  // No template references {{apiKey}}, so the fresh preset validates cleanly.
  assert.deepEqual(issueCodes(draft), []);
});

test('createFlareSolverrCaptchaServiceDraft uses a fallback default name', () => {
  const draft = createFlareSolverrCaptchaServiceDraft('fs-default');
  assert.equal(draft.name, 'FlareSolverr（自部署）');
  assert.deepEqual(issueCodes(draft), []);
});

test('FlareSolverr timeoutMs and proxyOrigin variables are recognized', () => {
  assert.deepEqual(findUnknownCaptchaVariables('{{timeoutMs}} {{proxyOrigin}}'), []);
  assert.deepEqual(validateCaptchaServiceDraft(
    createFlareSolverrCaptchaServiceDraft('fs-1'),
  ), []);
});

test('captchaServiceDraftFromView keeps the FlareSolverr preset', () => {
  const base = createFlareSolverrCaptchaServiceDraft('fs-1', 'FS');
  const view: PluginTaskCaptchaService = {
    id: base.id,
    name: base.name,
    preset: 'flaresolverr',
    enabled: base.enabled,
    baseUrl: base.baseUrl,
    hasApiKey: false,
    timeoutSecs: base.timeoutSecs,
    turnstile: base.turnstile,
    cfClearance: base.cfClearance,
    probe: base.probe,
  };
  const draft = captchaServiceDraftFromView(view);
  assert.equal(draft.preset, 'flaresolverr');
  assert.deepEqual(draft.cfClearance, base.cfClearance);
  assert.deepEqual(draft.turnstile, base.turnstile);
  assert.deepEqual(draft.probe, base.probe);
});

test('captchaServiceDraftFromView falls back to the custom preset for any other preset value', () => {
  const view = {
    id: 'legacy-1',
    name: 'Legacy solver',
    preset: 'legacy',
    enabled: true,
    baseUrl: 'https://legacy.example.com',
    hasApiKey: false,
    timeoutSecs: 45,
  } as unknown as PluginTaskCaptchaService;
  const draft = captchaServiceDraftFromView(view);
  const expected = createCustomCaptchaServiceDraft('legacy-1', 'Legacy solver');
  assert.equal(draft.preset, 'custom');
  assert.equal(draft.baseUrl, 'https://legacy.example.com');
  assert.equal(draft.timeoutSecs, 45);
  assert.deepEqual(draft.turnstile, expected.turnstile);
  assert.deepEqual(draft.cfClearance, expected.cfClearance);
  assert.deepEqual(draft.probe, expected.probe);
});

test('captchaServiceDraftFromView clones nested configs and resets transient secret fields', () => {
  const draftSource = createCustomCaptchaServiceDraft('svc-1', 'Solver');
  const view: PluginTaskCaptchaService = {
    id: 'svc-1',
    name: 'Solver account',
    preset: 'custom',
    enabled: false,
    baseUrl: ' https://solver.example.com ',
    hasApiKey: true,
    timeoutSecs: 90,
    turnstile: draftSource.turnstile,
    cfClearance: draftSource.cfClearance,
    probe: draftSource.probe,
  };

  const draft = captchaServiceDraftFromView(view);
  assert.equal(draft.id, 'svc-1');
  assert.equal(draft.name, 'Solver account');
  assert.equal(draft.preset, 'custom');
  assert.equal(draft.enabled, false);
  assert.equal(draft.baseUrl, ' https://solver.example.com ');
  assert.equal(draft.hasApiKey, true);
  assert.equal(draft.apiKey, '');
  assert.equal(draft.clearApiKey, false);
  assert.equal(draft.timeoutSecs, 90);
  assert.deepEqual(draft.turnstile, draftSource.turnstile);
  assert.notEqual(draft.turnstile, draftSource.turnstile);
  assert.notEqual(draft.turnstile.submit, draftSource.turnstile.submit);
  assert.notEqual(draft.turnstile.submit.headers, draftSource.turnstile.submit.headers);
  assert.notEqual(draft.turnstile.parse.tokenPaths, draftSource.turnstile.parse.tokenPaths);

  draft.turnstile.submit.url = 'changed';
  draft.turnstile.parse.tokenPaths.push('$.other');
  assert.equal(draftSource.turnstile.submit.url, '{{baseUrl}}/turnstile');
  assert.deepEqual(draftSource.turnstile.parse.tokenPaths, [
    '$.solution.token',
    '$.solution.value',
  ]);
});

test('buildCaptchaServicePatch trims values, drops empty rows and preserves ids only when asked', () => {
  const draft = validService();
  draft.id = ' svc-1 ';
  draft.name = '  My Service  ';
  draft.baseUrl = '  https://solver.example.com///  ';
  draft.apiKey = '  secret-key  ';
  draft.turnstile.submit.url = '  {{baseUrl}}/turnstile  ';
  draft.turnstile.submit.headers = [
    { name: '  ', value: '  ' },
    { name: ' Authorization ', value: ' Bearer {{apiKey}} ' },
  ];
  draft.turnstile.submit.query = [
    { name: '', value: '' },
    { name: ' id ', value: ' {{taskId}} ' },
  ];
  draft.turnstile.parse.tokenPaths = [' $.solution.token ', '', '   ', '$.solution.value'];
  draft.turnstile.parse.successFlagValues = [' true ', ''];
  draft.probe.request.headers = [{ name: '', value: '' }];
  draft.probe.parse.balancePaths = [' $.balance ', '  '];

  const withId = buildCaptchaServicePatch(draft, true);
  assert.equal(withId.id, 'svc-1');
  assert.equal(withId.name, 'My Service');
  assert.equal(withId.preset, 'custom');
  assert.equal(withId.enabled, true);
  assert.equal(withId.baseUrl, 'https://solver.example.com///');
  assert.equal(withId.timeoutSecs, 60);
  assert.equal(withId.apiKey, 'secret-key');
  assert.equal('clearApiKey' in withId, false);
  assert.equal(withId.turnstile?.submit.url, '{{baseUrl}}/turnstile');
  assert.deepEqual(withId.turnstile?.submit.headers, [
    { name: 'Authorization', value: 'Bearer {{apiKey}}' },
  ]);
  assert.deepEqual(withId.turnstile?.submit.query, [
    { name: 'id', value: '{{taskId}}' },
  ]);
  assert.deepEqual(withId.turnstile?.parse.tokenPaths, [
    '$.solution.token',
    '$.solution.value',
  ]);
  assert.deepEqual(withId.turnstile?.parse.successFlagValues, ['true']);
  assert.deepEqual(withId.probe?.request.headers, []);
  assert.deepEqual(withId.probe?.parse.balancePaths, ['$.balance']);

  const withoutId = buildCaptchaServicePatch(draft, false);
  assert.equal('id' in withoutId, false);
  assert.equal(withoutId.apiKey, 'secret-key');

  draft.apiKey = '   ';
  draft.clearApiKey = true;
  const cleared = buildCaptchaServicePatch(draft, true);
  assert.equal('apiKey' in cleared, false);
  assert.equal(cleared.clearApiKey, true);

  draft.apiKey = 'new-key';
  const replaced = buildCaptchaServicePatch(draft, true);
  assert.equal(replaced.apiKey, 'new-key');
  assert.equal('clearApiKey' in replaced, false);
});

test('buildCaptchaServicePatch normalizes body to empty when bodyType is none', () => {
  const draft = validService();
  draft.turnstile.poll.request.body = 'ignored body';
  draft.turnstile.poll.request.bodyType = 'none';
  const patch = buildCaptchaServicePatch(draft, true);
  assert.equal(patch.turnstile?.poll.request.body, '');
});

test('moveCaptchaService moves items by one step without mutating the source list', () => {
  const list = ['a', 'b', 'c'];
  assert.deepEqual(moveCaptchaService(list, 0, 'up'), ['a', 'b', 'c']);
  assert.deepEqual(moveCaptchaService(list, 2, 'down'), ['a', 'b', 'c']);
  assert.deepEqual(moveCaptchaService(list, 1, 'up'), ['b', 'a', 'c']);
  assert.deepEqual(moveCaptchaService(list, 1, 'down'), ['a', 'c', 'b']);
  assert.deepEqual(moveCaptchaService(list, 0, 'down'), ['b', 'a', 'c']);
  assert.deepEqual(moveCaptchaService(list, 2, 'up'), ['a', 'c', 'b']);
  assert.deepEqual(moveCaptchaService(list, -1, 'up'), ['a', 'b', 'c']);
  assert.deepEqual(moveCaptchaService(list, 5, 'down'), ['a', 'b', 'c']);
  assert.deepEqual(list, ['a', 'b', 'c']);
  const copy = moveCaptchaService(list, 0, 'up');
  assert.notEqual(copy, list);
});

test('captcha service validation passes for a service with a usable API key', () => {
  const draft = validService();
  assert.deepEqual(issueCodes(draft), ['apiKeyRequired']);
  draft.apiKey = 'sk-test';
  assert.deepEqual(issueCodes(draft), []);
  draft.apiKey = '';
  draft.hasApiKey = true;
  assert.deepEqual(issueCodes(draft), []);
  draft.clearApiKey = true;
  assert.deepEqual(issueCodes(draft), ['apiKeyRequired']);
  draft.enabled = false;
  assert.deepEqual(issueCodes(draft), []);
});

test('validateCaptchaServiceDraft reports structural, capability and JSON body errors', () => {
  const draft = validService();
  draft.apiKey = 'sk-test';

  draft.name = '   ';
  assert.ok(issueCodes(draft).includes('nameRequired'));
  draft.name = 'Solver';

  draft.baseUrl = 'ftp://solver.example.com';
  assert.ok(issueCodes(draft).includes('baseUrlInvalid'));
  draft.baseUrl = 'https://solver.example.com';
  assert.deepEqual(issueCodes(draft), []);
  draft.baseUrl = '';
  assert.deepEqual(issueCodes(draft), []);

  draft.timeoutSecs = 9;
  assert.ok(issueCodes(draft).includes('timeoutInvalid'));
  draft.timeoutSecs = 181;
  assert.ok(issueCodes(draft).includes('timeoutInvalid'));
  draft.timeoutSecs = 10;
  assert.ok(!issueCodes(draft).includes('timeoutInvalid'));
  draft.timeoutSecs = 60;

  draft.turnstile.enabled = false;
  draft.cfClearance.enabled = false;
  assert.ok(issueCodes(draft).includes('noCapabilityEnabled'));
  draft.enabled = false;
  assert.ok(!issueCodes(draft).includes('noCapabilityEnabled'));
  draft.enabled = true;
  draft.turnstile.enabled = true;
  draft.cfClearance.enabled = true;

  draft.turnstile.submit.url = '   ';
  assert.ok(issueCodes(draft).includes('submitUrlRequired'));
  draft.turnstile.submit.url = '{{baseUrl}}/turnstile';

  draft.turnstile.submit.body = '{ not json }';
  assert.ok(issueCodes(draft).includes('jsonBodyInvalid'));
  draft.turnstile.submit.body = '{ "url": "{{url}}" }';

  draft.cfClearance.submit.body = '';
  assert.ok(issueCodes(draft).includes('jsonBodyInvalid'));
  draft.cfClearance.submit.body = '{"url":"{{url}}"}';

  draft.turnstile.poll.intervalMs = 99;
  assert.ok(issueCodes(draft).includes('pollIntervalInvalid'));
  draft.turnstile.poll.intervalMs = 10001;
  assert.ok(issueCodes(draft).includes('pollIntervalInvalid'));
  draft.turnstile.poll.intervalMs = 100;
  assert.ok(!issueCodes(draft).includes('pollIntervalInvalid'));

  draft.turnstile.poll.request.url = '';
  assert.ok(issueCodes(draft).includes('pollUrlRequired'));
  draft.turnstile.poll.request.url = '{{baseUrl}}/result';

  draft.turnstile.parse.taskIdPaths = ['', '  '];
  assert.ok(issueCodes(draft).includes('pollTaskIdPathsRequired'));
  draft.turnstile.parse.taskIdPaths = ['$.taskId'];

  draft.turnstile.poll.request.bodyType = 'json';
  draft.turnstile.poll.request.body = '[]';
  assert.deepEqual(issueCodes(draft), []);
  draft.turnstile.poll.request.body = '{';
  assert.ok(issueCodes(draft).includes('jsonBodyInvalid'));
  draft.turnstile.poll.request.bodyType = 'none';

  draft.turnstile.parse.tokenPaths = [' '];
  assert.ok(issueCodes(draft).includes('tokenPathsRequired'));
  draft.turnstile.parse.tokenPaths = ['$.solution.token'];

  draft.cfClearance.parse.cookieValuePaths = [];
  assert.ok(issueCodes(draft).includes('cookieValuePathsRequired'));
  draft.cfClearance.parse.cookieValuePaths = ['$.solution.value'];

  draft.probe.request.url = '';
  assert.ok(issueCodes(draft).includes('probeUrlRequired'));
  draft.probe.request.url = '{{baseUrl}}/balance';

  draft.probe.request.bodyType = 'json';
  draft.probe.request.body = '';
  assert.ok(issueCodes(draft).includes('jsonBodyInvalid'));
  draft.probe.request.bodyType = 'none';

  draft.turnstile.poll.enabled = false;
  draft.turnstile.poll.intervalMs = 1;
  draft.turnstile.poll.request.url = '';
  draft.turnstile.parse.taskIdPaths = [];
  assert.deepEqual(issueCodes(draft), []);
});

test('validateCaptchaServiceDraft ignores issues inside disabled capabilities', () => {
  const draft = validService();
  draft.apiKey = 'sk-test';
  draft.cfClearance.enabled = false;
  draft.cfClearance.submit.url = '';
  draft.cfClearance.submit.body = 'broken';
  draft.cfClearance.poll.intervalMs = 1;
  draft.cfClearance.parse.cookieValuePaths = [];
  draft.cfClearance.submit.url = '{{baseUrl}}/{{unknownDisabled}}';
  draft.probe.enabled = false;
  draft.probe.request.url = '';
  assert.deepEqual(issueCodes(draft), []);
});

test('validateCaptchaServiceDraft detects unknown placeholders and requires an API key for active templates', () => {
  const draft = createCustomCaptchaServiceDraft('draft-1', 'Custom');
  draft.turnstile.submit.url = '{{baseUrl}}/{{missing}}/{{missing2}}';
  draft.turnstile.submit.headers = [{ name: 'X-Test', value: '{{ other }} {{missing}}' }];
  const issues = validateCaptchaServiceDraft(draft);
  const unknown = issues.filter((issue) => issue.code === 'unknownVariable');
  assert.deepEqual(unknown.map((issue) => issue.variable), ['missing', 'missing2', 'other']);
  assert.equal(unknown[0].capability, 'turnstile');

  draft.turnstile.submit.url = '{{baseUrl}}/turnstile';
  draft.turnstile.submit.headers = [];
  assert.deepEqual(issueCodes(draft), []);

  draft.turnstile.submit.headers = [
    { name: 'Authorization', value: 'Bearer {{ apiKey }}' },
  ];
  assert.deepEqual(issueCodes(draft), ['apiKeyRequired']);
  draft.apiKey = 'key';
  assert.deepEqual(issueCodes(draft), []);
  draft.apiKey = ' ';
  draft.hasApiKey = true;
  assert.deepEqual(issueCodes(draft), []);
  draft.clearApiKey = true;
  assert.deepEqual(issueCodes(draft), ['apiKeyRequired']);

  // Unknown variables in a body with bodyType none are ignored.
  draft.turnstile.submit.headers = [];
  draft.turnstile.submit.bodyType = 'none';
  draft.turnstile.submit.body = '{{ignored}}';
  assert.deepEqual(issueCodes(draft), []);
  draft.turnstile.submit.bodyType = 'json';
  draft.turnstile.submit.body = '{"url":"{{ignored}}"}';
  assert.deepEqual(issueCodes(draft).includes('unknownVariable'), true);
});

test('splitLines, joinLines, splitCommaValues and joinCommaValues normalize list input', () => {
  assert.deepEqual(splitLines(' $.a \r\n\n $.b \n  '), ['$.a', '$.b']);
  assert.equal(joinLines([' $.a ', '', ' $.b ']), '$.a\n$.b');
  assert.deepEqual(splitCommaValues(' ready, success，completed , '), [
    'ready',
    'success',
    'completed',
  ]);
  assert.equal(joinCommaValues([' ready ', '', 'success']), 'ready, success');
});

test('findUnknownCaptchaVariables returns deduplicated unknown names and accepts spaced allowed variables', () => {
  assert.deepEqual(
    findUnknownCaptchaVariables('{{baseUrl}}/x {{ foo }} {{foo}} {{ url }} {{bar}}'),
    ['foo', 'bar'],
  );
  assert.deepEqual(findUnknownCaptchaVariables('no placeholders here'), []);
  assert.deepEqual(findUnknownCaptchaVariables('{{}} {{ }}'), []);
});

test('summarizeServiceHost returns host summaries only for valid http(s) URLs', () => {
  assert.equal(summarizeServiceHost('https://solver.example.com'), 'solver.example.com');
  assert.equal(summarizeServiceHost(' https://solver.example.com:8443/api '), 'solver.example.com:8443');
  assert.equal(summarizeServiceHost('http://127.0.0.1:3000/path'), '127.0.0.1:3000');
  assert.equal(summarizeServiceHost('ftp://example.com'), null);
  assert.equal(summarizeServiceHost('example.com'), null);
  assert.equal(summarizeServiceHost(''), null);
  assert.equal(summarizeServiceHost('not a url'), null);
});

test('buildServiceDraftFeedbackKey changes when any service field changes', () => {
  const baseDraft = createCustomCaptchaServiceDraft('draft-1', 'Custom');
  const baseKey = buildServiceDraftFeedbackKey(baseDraft);
  assert.equal(buildServiceDraftFeedbackKey(createCustomCaptchaServiceDraft('draft-1', 'Custom')), baseKey);

  const variations = [
    { ...baseDraft, id: 'draft-2' },
    { ...baseDraft, name: 'Other' },
    { ...baseDraft, preset: 'flaresolverr' as const },
    { ...baseDraft, enabled: false },
    { ...baseDraft, baseUrl: 'https://solver.example.com' },
    { ...baseDraft, apiKey: 'sk-new' },
    { ...baseDraft, clearApiKey: true },
    { ...baseDraft, hasApiKey: true },
    { ...baseDraft, timeoutSecs: 90 },
    {
      ...baseDraft,
      turnstile: {
        ...baseDraft.turnstile,
        enabled: false,
      },
    },
    {
      ...baseDraft,
      turnstile: {
        ...baseDraft.turnstile,
        submit: { ...baseDraft.turnstile.submit, method: 'PUT' as const },
      },
    },
    {
      ...baseDraft,
      turnstile: {
        ...baseDraft.turnstile,
        submit: { ...baseDraft.turnstile.submit, url: '{{baseUrl}}/other' },
      },
    },
    {
      ...baseDraft,
      turnstile: {
        ...baseDraft.turnstile,
        submit: {
          ...baseDraft.turnstile.submit,
          headers: [{ name: 'X-Test', value: '1' }],
        },
      },
    },
    {
      ...baseDraft,
      turnstile: {
        ...baseDraft.turnstile,
        submit: {
          ...baseDraft.turnstile.submit,
          query: [{ name: 'id', value: '{{taskId}}' }],
        },
      },
    },
    {
      ...baseDraft,
      turnstile: {
        ...baseDraft.turnstile,
        submit: { ...baseDraft.turnstile.submit, bodyType: 'raw' as const, body: '' },
      },
    },
    {
      ...baseDraft,
      turnstile: {
        ...baseDraft.turnstile,
        submit: { ...baseDraft.turnstile.submit, body: '{"url":"{{url}}"}' },
      },
    },
    {
      ...baseDraft,
      turnstile: {
        ...baseDraft.turnstile,
        poll: { ...baseDraft.turnstile.poll, enabled: false },
      },
    },
    {
      ...baseDraft,
      turnstile: {
        ...baseDraft.turnstile,
        poll: { ...baseDraft.turnstile.poll, intervalMs: 2000 },
      },
    },
    {
      ...baseDraft,
      turnstile: {
        ...baseDraft.turnstile,
        poll: {
          ...baseDraft.turnstile.poll,
          request: { ...baseDraft.turnstile.poll.request, url: '{{baseUrl}}/poll' },
        },
      },
    },
    {
      ...baseDraft,
      turnstile: {
        ...baseDraft.turnstile,
        parse: { ...baseDraft.turnstile.parse, tokenPaths: ['$.solution.token'] },
      },
    },
    {
      ...baseDraft,
      turnstile: {
        ...baseDraft.turnstile,
        parse: { ...baseDraft.turnstile.parse, successStatusValues: ['ready'] },
      },
    },
    {
      ...baseDraft,
      cfClearance: {
        ...baseDraft.cfClearance,
        enabled: true,
      },
    },
    {
      ...baseDraft,
      probe: {
        ...baseDraft.probe,
        enabled: true,
      },
    },
    {
      ...baseDraft,
      probe: {
        ...baseDraft.probe,
        request: { ...baseDraft.probe.request, url: '{{baseUrl}}/probe' },
      },
    },
    {
      ...baseDraft,
      probe: {
        ...baseDraft.probe,
        parse: { ...baseDraft.probe.parse, balancePaths: ['$.credit'] },
      },
    },
  ];

  for (const variation of variations) {
    assert.notEqual(buildServiceDraftFeedbackKey(variation), baseKey);
  }
});
