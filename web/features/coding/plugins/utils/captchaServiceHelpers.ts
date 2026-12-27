/**
 * Pure helpers for the CF auto-solve service configuration modal.
 *
 * The modal manages an ordered list of solving services, each with its own
 * request templates and JSONPath result parsing for Turnstile, full-page
 * Cloudflare clearance and connection probe. Zero React/Tauri runtime
 * dependencies so the plain Node test runner can load this module directly.
 */

import type {
  PluginTaskCaptchaActionConfig,
  PluginTaskCaptchaKeyValue,
  PluginTaskCaptchaPollConfig,
  PluginTaskCaptchaProbeConfig,
  PluginTaskCaptchaProbeParseConfig,
  PluginTaskCaptchaRequestTemplate,
  PluginTaskCaptchaResultParseConfig,
  PluginTaskCaptchaService,
  PluginTaskCaptchaServicePatch,
  PluginTaskCaptchaServicePreset,
} from '../../../../services/pluginsApi';

export const MAX_CAPTCHA_SERVICES = 20;
export const DEFAULT_CAPTCHA_TIMEOUT_SECS = 60;
export const MIN_CAPTCHA_TIMEOUT_SECS = 10;
export const MAX_CAPTCHA_TIMEOUT_SECS = 180;
export const DEFAULT_CAPTCHA_POLL_INTERVAL_MS = 1000;
export const MIN_CAPTCHA_POLL_INTERVAL_MS = 100;
export const MAX_CAPTCHA_POLL_INTERVAL_MS = 10000;
export const CAPTCHA_HTTP_METHODS = ['GET', 'POST', 'PUT', 'PATCH', 'DELETE', 'HEAD'] as const;
export const CAPTCHA_BODY_TYPES = ['none', 'json', 'form', 'raw'] as const;
export const CAPTCHA_ALLOWED_VARIABLES = [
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
] as const;

export type CaptchaHttpMethod = (typeof CAPTCHA_HTTP_METHODS)[number];
export type CaptchaBodyType = (typeof CAPTCHA_BODY_TYPES)[number];
export type CaptchaCapability = 'turnstile' | 'cfClearance' | 'probe';

/**
 * Editable draft for one solving service. It mirrors the wire shape and adds
 * the transient API-key editing fields (the backend never returns plaintext).
 */
export interface CaptchaServiceDraft {
  id: string;
  name: string;
  preset: PluginTaskCaptchaServicePreset;
  enabled: boolean;
  baseUrl: string;
  apiKey: string;
  clearApiKey: boolean;
  hasApiKey: boolean;
  timeoutSecs: number;
  turnstile: PluginTaskCaptchaActionConfig;
  cfClearance: PluginTaskCaptchaActionConfig;
  probe: PluginTaskCaptchaProbeConfig;
}

export type CaptchaServiceValidationIssueCode =
  | 'nameRequired'
  | 'baseUrlInvalid'
  | 'timeoutInvalid'
  | 'noCapabilityEnabled'
  | 'submitUrlRequired'
  | 'jsonBodyInvalid'
  | 'pollIntervalInvalid'
  | 'pollUrlRequired'
  | 'pollTaskIdPathsRequired'
  | 'tokenPathsRequired'
  | 'cookieValuePathsRequired'
  | 'probeUrlRequired'
  | 'unknownVariable'
  | 'apiKeyRequired';

export interface CaptchaServiceValidationIssue {
  code: CaptchaServiceValidationIssueCode;
  /** Capability the issue belongs to when it is capability-scoped. */
  capability?: CaptchaCapability;
  /** Dotted field hint inside the service draft, e.g. `turnstile.submit.url`. */
  field?: string;
  /** Unknown placeholder name for `unknownVariable` issues. */
  variable?: string;
}

const ACCEPT_JSON_HEADER = (): PluginTaskCaptchaKeyValue => ({
  name: 'Accept',
  value: 'application/json',
});

const TURNSTILE_SUBMIT_BODY = JSON.stringify(
  {
    url: '{{url}}',
    sitekey: '{{sitekey}}',
    timeout: '{{timeout}}',
    action: '{{action}}',
    cdata: '{{cdata}}',
    proxy: '{{proxy}}',
  },
  null,
  2,
);

const CF_CLEARANCE_SUBMIT_BODY = JSON.stringify(
  {
    url: '{{url}}',
    timeout: '{{timeout}}',
    proxy: '{{proxy}}',
  },
  null,
  2,
);

const FLARESOLVERR_SUBMIT_BODY = JSON.stringify(
  {
    cmd: 'request.get',
    url: '{{url}}',
    maxTimeout: '{{timeoutMs}}',
    returnOnlyCookies: true,
    proxy: {
      url: '{{proxyOrigin}}',
      username: '{{proxyUsername}}',
      password: '{{proxyPassword}}',
    },
  },
  null,
  2,
);

const cloneKeyValues = (
  rows: readonly PluginTaskCaptchaKeyValue[] | undefined,
): PluginTaskCaptchaKeyValue[] =>
  Array.isArray(rows)
    ? rows.map((row) => ({
      name: typeof row?.name === 'string' ? row.name : '',
      value: typeof row?.value === 'string' ? row.value : '',
    }))
    : [];

const cloneTemplate = (
  template: PluginTaskCaptchaRequestTemplate | undefined,
  fallback: PluginTaskCaptchaRequestTemplate,
): PluginTaskCaptchaRequestTemplate => {
  if (!template || typeof template !== 'object') {
    return cloneTemplate(fallback, fallback);
  }
  const method = CAPTCHA_HTTP_METHODS.includes(template.method as CaptchaHttpMethod)
    ? template.method
    : fallback.method;
  const bodyType = CAPTCHA_BODY_TYPES.includes(template.bodyType as CaptchaBodyType)
    ? template.bodyType
    : fallback.bodyType;
  return {
    method,
    url: typeof template.url === 'string' ? template.url : fallback.url,
    headers: Array.isArray(template.headers)
      ? cloneKeyValues(template.headers)
      : cloneKeyValues(fallback.headers),
    query: Array.isArray(template.query)
      ? cloneKeyValues(template.query)
      : cloneKeyValues(fallback.query),
    bodyType,
    body: typeof template.body === 'string' ? template.body : fallback.body,
  };
};

const cloneStringList = (value: unknown, fallback: readonly string[]): string[] =>
  Array.isArray(value)
    ? value.map((item) => String(item ?? ''))
    : [...fallback];

const cloneResultParse = (
  parse: PluginTaskCaptchaResultParseConfig | undefined,
  fallback: PluginTaskCaptchaResultParseConfig,
): PluginTaskCaptchaResultParseConfig => ({
  taskIdPaths: cloneStringList(parse?.taskIdPaths, fallback.taskIdPaths),
  statusPaths: cloneStringList(parse?.statusPaths, fallback.statusPaths),
  successStatusValues: cloneStringList(parse?.successStatusValues, fallback.successStatusValues),
  failureStatusValues: cloneStringList(parse?.failureStatusValues, fallback.failureStatusValues),
  errorFlagPaths: cloneStringList(parse?.errorFlagPaths, fallback.errorFlagPaths),
  successFlagPaths: cloneStringList(parse?.successFlagPaths, fallback.successFlagPaths),
  successFlagValues: cloneStringList(parse?.successFlagValues, fallback.successFlagValues),
  errorCodePaths: cloneStringList(parse?.errorCodePaths, fallback.errorCodePaths),
  errorMessagePaths: cloneStringList(parse?.errorMessagePaths, fallback.errorMessagePaths),
  tokenPaths: cloneStringList(parse?.tokenPaths, fallback.tokenPaths),
  userAgentPaths: cloneStringList(parse?.userAgentPaths, fallback.userAgentPaths),
  cookieValuePaths: cloneStringList(parse?.cookieValuePaths, fallback.cookieValuePaths),
  cookieNamePaths: cloneStringList(parse?.cookieNamePaths, fallback.cookieNamePaths),
  cookieDomainPaths: cloneStringList(parse?.cookieDomainPaths, fallback.cookieDomainPaths),
  cookiePathPaths: cloneStringList(parse?.cookiePathPaths, fallback.cookiePathPaths),
  cookieHttpOnlyPaths: cloneStringList(parse?.cookieHttpOnlyPaths, fallback.cookieHttpOnlyPaths),
  cookieSecurePaths: cloneStringList(parse?.cookieSecurePaths, fallback.cookieSecurePaths),
  proxyPaths: cloneStringList(parse?.proxyPaths, fallback.proxyPaths),
});

const cloneAction = (
  action: PluginTaskCaptchaActionConfig | undefined,
  fallback: PluginTaskCaptchaActionConfig,
): PluginTaskCaptchaActionConfig => ({
  enabled: typeof action?.enabled === 'boolean' ? action.enabled : fallback.enabled,
  submit: cloneTemplate(action?.submit, fallback.submit),
  poll: {
    enabled: typeof action?.poll?.enabled === 'boolean' ? action.poll.enabled : fallback.poll.enabled,
    intervalMs: Number.isFinite(action?.poll?.intervalMs)
      ? Number(action?.poll?.intervalMs)
      : fallback.poll.intervalMs,
    request: cloneTemplate(action?.poll?.request, fallback.poll.request),
  },
  parse: cloneResultParse(action?.parse, fallback.parse),
});

const cloneProbeParse = (
  parse: PluginTaskCaptchaProbeParseConfig | undefined,
  fallback: PluginTaskCaptchaProbeParseConfig,
): PluginTaskCaptchaProbeParseConfig => ({
  errorFlagPaths: cloneStringList(parse?.errorFlagPaths, fallback.errorFlagPaths),
  successFlagPaths: cloneStringList(parse?.successFlagPaths, fallback.successFlagPaths),
  successFlagValues: cloneStringList(parse?.successFlagValues, fallback.successFlagValues),
  errorCodePaths: cloneStringList(parse?.errorCodePaths, fallback.errorCodePaths),
  errorMessagePaths: cloneStringList(parse?.errorMessagePaths, fallback.errorMessagePaths),
  balancePaths: cloneStringList(parse?.balancePaths, fallback.balancePaths),
  quotaTotalPaths: cloneStringList(parse?.quotaTotalPaths, fallback.quotaTotalPaths),
  quotaUsedPaths: cloneStringList(parse?.quotaUsedPaths, fallback.quotaUsedPaths),
  dailyLimitPaths: cloneStringList(parse?.dailyLimitPaths, fallback.dailyLimitPaths),
  dailyUsedPaths: cloneStringList(parse?.dailyUsedPaths, fallback.dailyUsedPaths),
});

const cloneProbe = (
  probe: PluginTaskCaptchaProbeConfig | undefined,
  fallback: PluginTaskCaptchaProbeConfig,
): PluginTaskCaptchaProbeConfig => ({
  enabled: typeof probe?.enabled === 'boolean' ? probe.enabled : fallback.enabled,
  request: cloneTemplate(probe?.request, fallback.request),
  parse: cloneProbeParse(probe?.parse, fallback.parse),
});

const buildActionPoll = (request: PluginTaskCaptchaRequestTemplate): PluginTaskCaptchaPollConfig => ({
  enabled: true,
  intervalMs: DEFAULT_CAPTCHA_POLL_INTERVAL_MS,
  request,
});

const buildDisabledPoll = (): PluginTaskCaptchaPollConfig => ({
  enabled: false,
  intervalMs: DEFAULT_CAPTCHA_POLL_INTERVAL_MS,
  request: {
    method: 'GET',
    url: '',
    headers: [],
    query: [],
    bodyType: 'none',
    body: '',
  },
});

const buildFlareSolverrSubmit = (): PluginTaskCaptchaRequestTemplate => ({
  method: 'POST',
  url: '{{baseUrl}}/v1',
  headers: [],
  query: [],
  bodyType: 'json',
  body: FLARESOLVERR_SUBMIT_BODY,
});

const buildFlareSolverrResultParse = (tokenPaths: string[]): PluginTaskCaptchaResultParseConfig => ({
  taskIdPaths: [],
  statusPaths: [],
  successStatusValues: [],
  failureStatusValues: [],
  errorFlagPaths: [],
  successFlagPaths: ['$.status'],
  successFlagValues: ['ok'],
  errorCodePaths: [],
  errorMessagePaths: ['$.message', '$.error'],
  tokenPaths,
  userAgentPaths: ['$.solution.userAgent'],
  cookieValuePaths: ["$.solution.cookies[?@.name=='cf_clearance'].value"],
  cookieNamePaths: ["$.solution.cookies[?@.name=='cf_clearance'].name"],
  cookieDomainPaths: ["$.solution.cookies[?@.name=='cf_clearance'].domain"],
  cookiePathPaths: ["$.solution.cookies[?@.name=='cf_clearance'].path"],
  cookieHttpOnlyPaths: ["$.solution.cookies[?@.name=='cf_clearance'].httpOnly"],
  cookieSecurePaths: ["$.solution.cookies[?@.name=='cf_clearance'].secure"],
  proxyPaths: [],
});

const buildTurnstileParse = (): PluginTaskCaptchaResultParseConfig => ({
  taskIdPaths: ['$.taskId'],
  statusPaths: ['$.status'],
  successStatusValues: ['ready', 'success', 'completed'],
  failureStatusValues: ['failed', 'error'],
  errorFlagPaths: ['$.errorId'],
  successFlagPaths: [],
  successFlagValues: [],
  errorCodePaths: ['$.errorCode'],
  errorMessagePaths: ['$.errorDescription'],
  tokenPaths: ['$.solution.token', '$.solution.value'],
  userAgentPaths: ['$.solution.userAgent', '$.solution.user_agent', '$.user_agent', '$.userAgent'],
  cookieValuePaths: ['$.solution.cf_clearance.value'],
  cookieNamePaths: ['$.solution.cf_clearance.name'],
  cookieDomainPaths: ['$.solution.cf_clearance.domain'],
  cookiePathPaths: ['$.solution.cf_clearance.path'],
  cookieHttpOnlyPaths: ['$.solution.cf_clearance.httpOnly', '$.solution.cf_clearance.http_only'],
  cookieSecurePaths: ['$.solution.cf_clearance.secure'],
  proxyPaths: [],
});

const buildCfClearanceParse = (): PluginTaskCaptchaResultParseConfig => ({
  taskIdPaths: ['$.taskId'],
  statusPaths: ['$.status'],
  successStatusValues: ['ready', 'success', 'completed'],
  failureStatusValues: ['failed', 'error'],
  errorFlagPaths: ['$.errorId'],
  successFlagPaths: [],
  successFlagValues: [],
  errorCodePaths: ['$.errorCode'],
  errorMessagePaths: ['$.errorDescription'],
  tokenPaths: [],
  userAgentPaths: ['$.user_agent', '$.userAgent', '$.solution.userAgent', '$.solution.user_agent'],
  cookieValuePaths: ['$.solution.cf_clearance.value', '$.solution.value'],
  cookieNamePaths: ['$.solution.cf_clearance.name', '$.solution.name'],
  cookieDomainPaths: ['$.solution.cf_clearance.domain', '$.solution.domain'],
  cookiePathPaths: ['$.solution.cf_clearance.path', '$.solution.path'],
  cookieHttpOnlyPaths: [
    '$.solution.cf_clearance.httpOnly',
    '$.solution.cf_clearance.http_only',
    '$.solution.httpOnly',
    '$.solution.http_only',
  ],
  cookieSecurePaths: ['$.solution.cf_clearance.secure', '$.solution.secure'],
  proxyPaths: ['$.proxy', '$.solution.proxy'],
});

const buildProbeParse = (): PluginTaskCaptchaProbeParseConfig => ({
  errorFlagPaths: ['$.errorId'],
  successFlagPaths: [],
  successFlagValues: [],
  errorCodePaths: ['$.errorCode'],
  errorMessagePaths: ['$.errorDescription'],
  balancePaths: ['$.balance'],
  quotaTotalPaths: ['$.quota_total', '$.quotaTotal'],
  quotaUsedPaths: ['$.quota_used', '$.quotaUsed'],
  dailyLimitPaths: ['$.daily_limit', '$.dailyLimit'],
  dailyUsedPaths: ['$.daily_used', '$.dailyUsed'],
});

const buildTurnstileSubmit = (
  baseUrlTemplate: string,
): PluginTaskCaptchaRequestTemplate => ({
  method: 'POST',
  url: `${baseUrlTemplate}/turnstile`,
  headers: [],
  query: [],
  bodyType: 'json',
  body: TURNSTILE_SUBMIT_BODY,
});

const buildCfClearanceSubmit = (
  baseUrlTemplate: string,
): PluginTaskCaptchaRequestTemplate => ({
  method: 'POST',
  url: `${baseUrlTemplate}/cf_clearance`,
  headers: [],
  query: [],
  bodyType: 'json',
  body: CF_CLEARANCE_SUBMIT_BODY,
});

const buildResultPollRequest = (
  baseUrlTemplate: string,
): PluginTaskCaptchaRequestTemplate => ({
  method: 'GET',
  url: `${baseUrlTemplate}/result`,
  headers: [ACCEPT_JSON_HEADER()],
  query: [{ name: 'id', value: '{{taskId}}' }],
  bodyType: 'none',
  body: '',
});

const buildProbeRequest = (
  baseUrlTemplate: string,
): PluginTaskCaptchaRequestTemplate => ({
  method: 'GET',
  url: `${baseUrlTemplate}/balance`,
  headers: [ACCEPT_JSON_HEADER()],
  query: [],
  bodyType: 'none',
  body: '',
});

/**
 * Clean custom-service skeleton: Turnstile enabled, full-page CF and probe
 * disabled, POST JSON templates without provider-specific headers.
 */
export function createCustomCaptchaServiceDraft(
  id: string,
  defaultName?: string,
): CaptchaServiceDraft {
  const baseUrlTemplate = '{{baseUrl}}';
  return {
    id,
    name: defaultName ?? '自定义求解服务',
    preset: 'custom',
    enabled: true,
    baseUrl: '',
    apiKey: '',
    clearApiKey: false,
    hasApiKey: false,
    timeoutSecs: DEFAULT_CAPTCHA_TIMEOUT_SECS,
    turnstile: {
      enabled: true,
      submit: buildTurnstileSubmit(baseUrlTemplate),
      poll: buildActionPoll(buildResultPollRequest(baseUrlTemplate)),
      parse: buildTurnstileParse(),
    },
    cfClearance: {
      enabled: false,
      submit: buildCfClearanceSubmit(baseUrlTemplate),
      poll: buildActionPoll(buildResultPollRequest(baseUrlTemplate)),
      parse: buildCfClearanceParse(),
    },
    probe: {
      enabled: false,
      request: buildProbeRequest(baseUrlTemplate),
      parse: buildProbeParse(),
    },
  };
}

/**
 * Built-in FlareSolverr (self-hosted) draft: full-page cf_clearance solving is
 * enabled by default and talks to the synchronous `/v1` API, so polling is off.
 * Turnstile stays disabled by default but is pre-filled with the same template;
 * the `/health` probe is enabled and needs no API token.
 */
export function createFlareSolverrCaptchaServiceDraft(
  id: string,
  defaultName?: string,
): CaptchaServiceDraft {
  return {
    id,
    name: defaultName ?? 'FlareSolverr（自部署）',
    preset: 'flaresolverr',
    enabled: true,
    baseUrl: 'http://127.0.0.1:8191',
    apiKey: '',
    clearApiKey: false,
    hasApiKey: false,
    timeoutSecs: DEFAULT_CAPTCHA_TIMEOUT_SECS,
    turnstile: {
      enabled: false,
      submit: buildFlareSolverrSubmit(),
      poll: buildDisabledPoll(),
      parse: buildFlareSolverrResultParse(['$.solution.turnstile_token']),
    },
    cfClearance: {
      enabled: true,
      submit: buildFlareSolverrSubmit(),
      poll: buildDisabledPoll(),
      parse: buildFlareSolverrResultParse([]),
    },
    probe: {
      enabled: true,
      request: {
        method: 'GET',
        url: '{{baseUrl}}/health',
        headers: [ACCEPT_JSON_HEADER()],
        query: [],
        bodyType: 'none',
        body: '',
      },
      parse: {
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
      },
    },
  };
}

/** Convert a backend service view into an independent editable draft. */
export function captchaServiceDraftFromView(view: PluginTaskCaptchaService): CaptchaServiceDraft {
  const preset: PluginTaskCaptchaServicePreset = view.preset === 'flaresolverr'
    ? 'flaresolverr'
    : 'custom';
  const fallback = preset === 'flaresolverr'
    ? createFlareSolverrCaptchaServiceDraft(view.id, view.name)
    : createCustomCaptchaServiceDraft(view.id, view.name);
  return {
    id: view.id,
    name: typeof view.name === 'string' ? view.name : '',
    preset,
    enabled: typeof view.enabled === 'boolean' ? view.enabled : fallback.enabled,
    baseUrl: typeof view.baseUrl === 'string' ? view.baseUrl : '',
    apiKey: '',
    clearApiKey: false,
    hasApiKey: Boolean(view.hasApiKey),
    timeoutSecs: Number.isFinite(view.timeoutSecs) ? view.timeoutSecs : DEFAULT_CAPTCHA_TIMEOUT_SECS,
    turnstile: cloneAction(view.turnstile, fallback.turnstile),
    cfClearance: cloneAction(view.cfClearance, fallback.cfClearance),
    probe: cloneProbe(view.probe, fallback.probe),
  };
}

const cleanStringList = (items: readonly string[]): string[] =>
  items.map((item) => item.trim()).filter(Boolean);

const cleanKeyValues = (rows: readonly PluginTaskCaptchaKeyValue[]): PluginTaskCaptchaKeyValue[] =>
  rows
    .map((row) => ({
      name: row.name.trim(),
      value: row.value.trim(),
    }))
    .filter((row) => row.name !== '' || row.value !== '');

const sanitizeTemplate = (
  template: PluginTaskCaptchaRequestTemplate,
): PluginTaskCaptchaRequestTemplate => ({
  method: template.method,
  url: template.url.trim(),
  headers: cleanKeyValues(template.headers),
  query: cleanKeyValues(template.query),
  bodyType: template.bodyType,
  body: template.bodyType === 'none' ? '' : template.body,
});

const sanitizeResultParse = (
  parse: PluginTaskCaptchaResultParseConfig,
): PluginTaskCaptchaResultParseConfig => ({
  taskIdPaths: cleanStringList(parse.taskIdPaths),
  statusPaths: cleanStringList(parse.statusPaths),
  successStatusValues: cleanStringList(parse.successStatusValues),
  failureStatusValues: cleanStringList(parse.failureStatusValues),
  errorFlagPaths: cleanStringList(parse.errorFlagPaths),
  successFlagPaths: cleanStringList(parse.successFlagPaths),
  successFlagValues: cleanStringList(parse.successFlagValues),
  errorCodePaths: cleanStringList(parse.errorCodePaths),
  errorMessagePaths: cleanStringList(parse.errorMessagePaths),
  tokenPaths: cleanStringList(parse.tokenPaths),
  userAgentPaths: cleanStringList(parse.userAgentPaths),
  cookieValuePaths: cleanStringList(parse.cookieValuePaths),
  cookieNamePaths: cleanStringList(parse.cookieNamePaths),
  cookieDomainPaths: cleanStringList(parse.cookieDomainPaths),
  cookiePathPaths: cleanStringList(parse.cookiePathPaths),
  cookieHttpOnlyPaths: cleanStringList(parse.cookieHttpOnlyPaths),
  cookieSecurePaths: cleanStringList(parse.cookieSecurePaths),
  proxyPaths: cleanStringList(parse.proxyPaths),
});

const sanitizeAction = (
  action: PluginTaskCaptchaActionConfig,
): PluginTaskCaptchaActionConfig => ({
  enabled: action.enabled,
  submit: sanitizeTemplate(action.submit),
  poll: {
    enabled: action.poll.enabled,
    intervalMs: action.poll.intervalMs,
    request: sanitizeTemplate(action.poll.request),
  },
  parse: sanitizeResultParse(action.parse),
});

const sanitizeProbeParse = (
  parse: PluginTaskCaptchaProbeParseConfig,
): PluginTaskCaptchaProbeParseConfig => ({
  errorFlagPaths: cleanStringList(parse.errorFlagPaths),
  successFlagPaths: cleanStringList(parse.successFlagPaths),
  successFlagValues: cleanStringList(parse.successFlagValues),
  errorCodePaths: cleanStringList(parse.errorCodePaths),
  errorMessagePaths: cleanStringList(parse.errorMessagePaths),
  balancePaths: cleanStringList(parse.balancePaths),
  quotaTotalPaths: cleanStringList(parse.quotaTotalPaths),
  quotaUsedPaths: cleanStringList(parse.quotaUsedPaths),
  dailyLimitPaths: cleanStringList(parse.dailyLimitPaths),
  dailyUsedPaths: cleanStringList(parse.dailyUsedPaths),
});

/**
 * Build the save/test patch for one service. Empty rows and empty key-value
 * entries are dropped; `includeId` keeps an existing backend id so its stored
 * encrypted API key can be preserved.
 */
export function buildCaptchaServicePatch(
  draft: CaptchaServiceDraft,
  includeId: boolean,
): PluginTaskCaptchaServicePatch {
  const patch: PluginTaskCaptchaServicePatch = {
    ...(includeId && draft.id.trim() ? { id: draft.id.trim() } : {}),
    name: draft.name.trim(),
    preset: draft.preset,
    enabled: draft.enabled,
    baseUrl: draft.baseUrl.trim(),
    timeoutSecs: draft.timeoutSecs,
    turnstile: sanitizeAction(draft.turnstile),
    cfClearance: sanitizeAction(draft.cfClearance),
    probe: {
      enabled: draft.probe.enabled,
      request: sanitizeTemplate(draft.probe.request),
      parse: sanitizeProbeParse(draft.probe.parse),
    },
  };
  const apiKey = draft.apiKey.trim();
  if (apiKey) {
    patch.apiKey = apiKey;
  } else if (draft.clearApiKey) {
    patch.clearApiKey = true;
  }
  return patch;
}

/** Move one service up or down without mutating the input list. */
export function moveCaptchaService<T>(
  list: readonly T[],
  index: number,
  direction: 'up' | 'down',
): T[] {
  const next = [...list];
  const targetIndex = direction === 'up' ? index - 1 : index + 1;
  if (
    index < 0
    || index >= next.length
    || targetIndex < 0
    || targetIndex >= next.length
  ) {
    return next;
  }
  [next[index], next[targetIndex]] = [next[targetIndex], next[index]];
  return next;
}

const ALLOWED_VARIABLE_SET = new Set<string>(CAPTCHA_ALLOWED_VARIABLES);
const TEMPLATE_VARIABLE_PATTERN = /\{\{\s*([^{}]*?)\s*\}\}/g;

const collectTemplateTexts = (template: PluginTaskCaptchaRequestTemplate): string[] => {
  const texts: string[] = [template.url];
  for (const header of template.headers) {
    texts.push(header.name, header.value);
  }
  for (const entry of template.query) {
    texts.push(entry.name, entry.value);
  }
  if (template.bodyType !== 'none') {
    texts.push(template.body);
  }
  return texts;
};

/** Return unknown `{{variable}}` placeholders in appearance order, deduplicated. */
export function findUnknownCaptchaVariables(text: string): string[] {
  const unknown: string[] = [];
  const seen = new Set<string>();
  TEMPLATE_VARIABLE_PATTERN.lastIndex = 0;
  let match: RegExpExecArray | null;
  while ((match = TEMPLATE_VARIABLE_PATTERN.exec(text)) !== null) {
    const name = match[1].trim();
    if (!name || ALLOWED_VARIABLE_SET.has(name) || seen.has(name)) {
      continue;
    }
    seen.add(name);
    unknown.push(name);
  }
  return unknown;
}

export function splitLines(raw: string): string[] {
  return raw
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter(Boolean);
}

export function joinLines(items: readonly string[]): string {
  return items.map((item) => item.trim()).filter(Boolean).join('\n');
}

export function splitCommaValues(raw: string): string[] {
  return raw
    .split(/[,，]/)
    .map((value) => value.trim())
    .filter(Boolean);
}

export function joinCommaValues(items: readonly string[]): string {
  return items.map((item) => item.trim()).filter(Boolean).join(', ');
}

/** Host summary (`host[:port]`) for list rows; `null` when the URL is unusable. */
export function summarizeServiceHost(baseUrl: string): string | null {
  const trimmed = baseUrl.trim();
  if (!trimmed) return null;
  try {
    const parsed = new URL(trimmed);
    if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') {
      return null;
    }
    return parsed.host || null;
  } catch {
    return null;
  }
}

const isValidHttpUrl = (value: string): boolean => {
  const trimmed = value.trim();
  if (!trimmed) return false;
  try {
    const parsed = new URL(trimmed);
    return (parsed.protocol === 'http:' || parsed.protocol === 'https:') && Boolean(parsed.host);
  } catch {
    return false;
  }
};

const isValidTimeout = (value: number): boolean =>
  Number.isInteger(value)
  && value >= MIN_CAPTCHA_TIMEOUT_SECS
  && value <= MAX_CAPTCHA_TIMEOUT_SECS;

const isValidPollInterval = (value: number): boolean =>
  Number.isInteger(value)
  && value >= MIN_CAPTCHA_POLL_INTERVAL_MS
  && value <= MAX_CAPTCHA_POLL_INTERVAL_MS;

const isValidJsonBody = (body: string): boolean => {
  const trimmed = body.trim();
  if (!trimmed) return false;
  try {
    JSON.parse(trimmed);
    return true;
  } catch {
    return false;
  }
};

const hasUsableApiKey = (draft: CaptchaServiceDraft): boolean =>
  draft.apiKey.trim().length > 0 || (draft.hasApiKey && !draft.clearApiKey);

const templateReferencesApiKey = (template: PluginTaskCaptchaRequestTemplate): boolean =>
  collectTemplateTexts(template).some((text) => /\{\{\s*apiKey\s*\}\}/.test(text));

interface ActiveTemplateRef {
  capability: CaptchaCapability;
  field: string;
  template: PluginTaskCaptchaRequestTemplate;
}

const collectActiveTemplates = (draft: CaptchaServiceDraft): ActiveTemplateRef[] => {
  const active: ActiveTemplateRef[] = [];
  const actionEntries: Array<[CaptchaCapability, PluginTaskCaptchaActionConfig]> = [
    ['turnstile', draft.turnstile],
    ['cfClearance', draft.cfClearance],
  ];
  for (const [capability, action] of actionEntries) {
    if (!action.enabled) continue;
    active.push({
      capability,
      field: `${capability}.submit`,
      template: action.submit,
    });
    if (action.poll.enabled) {
      active.push({
        capability,
        field: `${capability}.poll.request`,
        template: action.poll.request,
      });
    }
  }
  if (draft.probe.enabled) {
    active.push({
      capability: 'probe',
      field: 'probe.request',
      template: draft.probe.request,
    });
  }
  return active;
};

/**
 * Validate one service draft and return structured issues. Issues are
 * capability-scoped where applicable so the UI can locate and localize them.
 */
export function validateCaptchaServiceDraft(
  draft: CaptchaServiceDraft,
): CaptchaServiceValidationIssue[] {
  const issues: CaptchaServiceValidationIssue[] = [];

  if (!draft.name.trim()) {
    issues.push({ code: 'nameRequired', field: 'name' });
  }
  const baseUrl = draft.baseUrl.trim();
  if (baseUrl && !isValidHttpUrl(baseUrl)) {
    issues.push({ code: 'baseUrlInvalid', field: 'baseUrl' });
  }
  if (!isValidTimeout(draft.timeoutSecs)) {
    issues.push({ code: 'timeoutInvalid', field: 'timeoutSecs' });
  }
  if (draft.enabled && !draft.turnstile.enabled && !draft.cfClearance.enabled) {
    issues.push({ code: 'noCapabilityEnabled' });
  }

  const actionEntries: Array<[CaptchaCapability, PluginTaskCaptchaActionConfig]> = [
    ['turnstile', draft.turnstile],
    ['cfClearance', draft.cfClearance],
  ];
  for (const [capability, action] of actionEntries) {
    if (!action.enabled) continue;
    if (!action.submit.url.trim()) {
      issues.push({
        code: 'submitUrlRequired',
        capability,
        field: `${capability}.submit.url`,
      });
    }
    if (action.submit.bodyType === 'json' && !isValidJsonBody(action.submit.body)) {
      issues.push({
        code: 'jsonBodyInvalid',
        capability,
        field: `${capability}.submit.body`,
      });
    }
    if (action.poll.enabled) {
      if (!isValidPollInterval(action.poll.intervalMs)) {
        issues.push({
          code: 'pollIntervalInvalid',
          capability,
          field: `${capability}.poll.intervalMs`,
        });
      }
      if (!action.poll.request.url.trim()) {
        issues.push({
          code: 'pollUrlRequired',
          capability,
          field: `${capability}.poll.request.url`,
        });
      }
      if (cleanStringList(action.parse.taskIdPaths).length === 0) {
        issues.push({
          code: 'pollTaskIdPathsRequired',
          capability,
          field: `${capability}.parse.taskIdPaths`,
        });
      }
      if (
        action.poll.request.bodyType === 'json'
        && !isValidJsonBody(action.poll.request.body)
      ) {
        issues.push({
          code: 'jsonBodyInvalid',
          capability,
          field: `${capability}.poll.request.body`,
        });
      }
    }
    if (capability === 'turnstile' && cleanStringList(action.parse.tokenPaths).length === 0) {
      issues.push({
        code: 'tokenPathsRequired',
        capability,
        field: `${capability}.parse.tokenPaths`,
      });
    }
    if (
      capability === 'cfClearance'
      && cleanStringList(action.parse.cookieValuePaths).length === 0
    ) {
      issues.push({
        code: 'cookieValuePathsRequired',
        capability,
        field: `${capability}.parse.cookieValuePaths`,
      });
    }
  }

  if (draft.probe.enabled) {
    if (!draft.probe.request.url.trim()) {
      issues.push({
        code: 'probeUrlRequired',
        capability: 'probe',
        field: 'probe.request.url',
      });
    }
    if (draft.probe.request.bodyType === 'json' && !isValidJsonBody(draft.probe.request.body)) {
      issues.push({
        code: 'jsonBodyInvalid',
        capability: 'probe',
        field: 'probe.request.body',
      });
    }
  }

  const activeTemplates = collectActiveTemplates(draft);
  const seenUnknownVariables = new Set<string>();
  for (const entry of activeTemplates) {
    for (const text of collectTemplateTexts(entry.template)) {
      for (const variable of findUnknownCaptchaVariables(text)) {
        if (seenUnknownVariables.has(variable)) continue;
        seenUnknownVariables.add(variable);
        issues.push({
          code: 'unknownVariable',
          capability: entry.capability,
          field: entry.field,
          variable,
        });
      }
    }
  }

  if (
    draft.enabled
    && !hasUsableApiKey(draft)
    && activeTemplates.some((entry) => templateReferencesApiKey(entry.template))
  ) {
    issues.push({ code: 'apiKeyRequired' });
  }

  return issues;
}

const serializeTemplate = (template: PluginTaskCaptchaRequestTemplate): unknown => [
  template.method,
  template.url,
  template.headers.map((header) => [header.name, header.value]),
  template.query.map((entry) => [entry.name, entry.value]),
  template.bodyType,
  template.body,
];

const serializeResultParse = (parse: PluginTaskCaptchaResultParseConfig): unknown => [
  parse.taskIdPaths,
  parse.statusPaths,
  parse.successStatusValues,
  parse.failureStatusValues,
  parse.errorFlagPaths,
  parse.successFlagPaths,
  parse.successFlagValues,
  parse.errorCodePaths,
  parse.errorMessagePaths,
  parse.tokenPaths,
  parse.userAgentPaths,
  parse.cookieValuePaths,
  parse.cookieNamePaths,
  parse.cookieDomainPaths,
  parse.cookiePathPaths,
  parse.cookieHttpOnlyPaths,
  parse.cookieSecurePaths,
  parse.proxyPaths,
];

const serializeAction = (action: PluginTaskCaptchaActionConfig): unknown => [
  action.enabled,
  serializeTemplate(action.submit),
  action.poll.enabled,
  action.poll.intervalMs,
  serializeTemplate(action.poll.request),
  serializeResultParse(action.parse),
];

const serializeProbeParse = (parse: PluginTaskCaptchaProbeParseConfig): unknown => [
  parse.errorFlagPaths,
  parse.successFlagPaths,
  parse.successFlagValues,
  parse.errorCodePaths,
  parse.errorMessagePaths,
  parse.balancePaths,
  parse.quotaTotalPaths,
  parse.quotaUsedPaths,
  parse.dailyLimitPaths,
  parse.dailyUsedPaths,
];

/**
 * Stable key for every editable field of one service draft. A changed key
 * invalidates that service's test result and lets late responses be dropped.
 */
export function buildServiceDraftFeedbackKey(draft: CaptchaServiceDraft): string {
  return JSON.stringify([
    draft.id,
    draft.name,
    draft.preset,
    draft.enabled,
    draft.baseUrl,
    draft.apiKey,
    draft.clearApiKey,
    draft.hasApiKey,
    draft.timeoutSecs,
    serializeAction(draft.turnstile),
    serializeAction(draft.cfClearance),
    draft.probe.enabled,
    serializeTemplate(draft.probe.request),
    serializeProbeParse(draft.probe.parse),
  ]);
}
