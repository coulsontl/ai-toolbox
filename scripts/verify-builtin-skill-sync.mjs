/**
 * Guards the built-in `ai-toolbox` Skill against plugin-capability drift
 * (AGENTS.md Hard Rule 17).
 *
 * Every check reads the Rust/JS source of truth first and then proves the
 * matching Skill text still exists. The checks are intentionally mechanical:
 *
 * 1. Every reserved `/v1/plugins/<namespace>` route guard must be documented in
 *    `references/control-cli.md` §5, and every `/v1/plugins/tasks` endpoint the
 *    router actually dispatches must appear there with the same method/path.
 * 2. Every method of the extension namespaces on `window.aiToolbox`
 *    (`fs`, `sqlite`, `net`, `webview`, `tray`, `tasks`, `process`,
 *    `channels`, `gateway`) must be mentioned in `references/plugins.md`.
 * 3. Every permission scope the plugin runtime checks — including nested
 *    scopes such as `channels:quota:read` — must be documented in
 *    `references/plugins.md` §8.2.
 * 4. Every `fields[].type` value and every `TaskRunner` variant must be
 *    documented in `references/plugins.md` §8.8.
 *
 * The harness runs `runSelfTests()` first. Each checker is fed a complete and a
 * deliberately broken fixture, so a regex that silently stops matching fails
 * the guard instead of passing everything.
 */
import { readdir, readFile } from 'node:fs/promises';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const repoRoot = fileURLToPath(new URL('..', import.meta.url));
const pluginsRoot = path.join(repoRoot, 'tauri', 'src', 'plugins');
const controlRoot = path.join(repoRoot, 'tauri', 'src', 'control_api');
const routesPluginsPath = path.join(controlRoot, 'routes_plugins.rs');
const tasksTypesPath = path.join(pluginsRoot, 'tasks', 'types.rs');
const pageBridgePath = path.join(pluginsRoot, 'page_bridge.js');
const skillRoot = path.join(repoRoot, 'tauri', 'resources', 'builtin_skills', 'ai-toolbox');
const skillPath = path.join(skillRoot, 'SKILL.md');
const pluginsDocPath = path.join(skillRoot, 'references', 'plugins.md');
const cliDocPath = path.join(skillRoot, 'references', 'control-cli.md');

const CLI_DOC = 'tauri/resources/builtin_skills/ai-toolbox/references/control-cli.md';
const PLUGINS_DOC = 'tauri/resources/builtin_skills/ai-toolbox/references/plugins.md';
const SKILL_DOC = 'tauri/resources/builtin_skills/ai-toolbox/SKILL.md';

const BRIDGE_NAMESPACES = [
  'fs',
  'sqlite',
  'net',
  'webview',
  'tray',
  'tasks',
  'process',
  'channels',
  'gateway',
];
const PERMISSION_PREFIXES = new Set([
  'storage',
  'fs',
  'sqlite',
  'net',
  'webview',
  'tray',
  'tasks',
  'process',
  'usage',
  'providers',
  'channels',
  'gateway',
]);

function fail(file, line, text, what, fix) {
  return { file, line, text, what, fix };
}

function escapeRegExp(text) {
  return text.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
}

function lineNumber(source, index) {
  if (index < 0) {
    return 1;
  }
  return source.slice(0, index).split('\n').length;
}

async function readText(file) {
  return readFile(file, 'utf8');
}

async function collectRustFiles(dir) {
  const entries = await readdir(dir, { withFileTypes: true });
  const files = [];
  for (const entry of entries) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) {
      files.push(...(await collectRustFiles(full)));
    } else if (entry.isFile() && entry.name.endsWith('.rs')) {
      files.push(full);
    }
  }
  return files;
}

/** `## 5. ...` through the next `## 6.` */
function sectionFive(docSource) {
  const start = docSource.indexOf('## 5.');
  const end = docSource.indexOf('## 6.', start);
  if (start < 0 || end < 0) {
    return null;
  }
  return { start, text: docSource.slice(start, end) };
}

/**
 * Reserved namespace prefixes are defined by the `is_*_route` guards themselves,
 * not by a comment or a hand-maintained list. `test-runs` is implemented inline
 * in routes_plugins.rs, so it is detected from that file's literal arms.
 */
async function collectReservedNamespaces() {
  const routesSource = await readText(routesPluginsPath);
  const modules = new Set(
    [...routesSource.matchAll(/super::(routes_plugins_[a-z_]+)::is_[a-z_]+_route\s*\(/g)].map(
      match => match[1],
    ),
  );
  const namespaces = new Set();
  for (const moduleName of modules) {
    const source = await readText(path.join(controlRoot, `${moduleName}.rs`));
    const guard = source.match(/pub fn is_[a-z_]+_route\([\s\S]*?\)\s*->\s*bool\s*\{([\s\S]*?)\n\}/);
    if (!guard) {
      continue;
    }
    for (const literal of guard[1].matchAll(/"([a-z][a-z0-9-]+)"/g)) {
      // Every guard first compares segments[0] with the literal "plugins";
      // that is the router root, not a reserved namespace below it.
      if (literal[1] !== 'plugins') {
        namespaces.add(literal[1]);
      }
    }
  }
  if (/"test-runs"/.test(routesSource)) {
    namespaces.add('test-runs');
  }
  return [...namespaces].sort();
}

function missingReservedNamespaces(namespaces, endpointBlock) {
  return namespaces.filter(namespace => {
    const pattern = new RegExp(`/v1/plugins/${escapeRegExp(namespace)}(?=[/\\s?]|$)`);
    return !pattern.test(endpointBlock);
  });
}

/** Read the dispatch arms of routes_plugins_tasks.rs and rebuild their paths. */
function parseTaskEndpoints(source) {
  const dispatch = source.match(/pub async fn dispatch\([\s\S]*?\n\}/)?.[0] ?? source;
  const endpoints = [];
  const arm =
    /\(&Method::(GET|POST|PATCH|PUT|DELETE),\s*(2|3|4),\s*(?:_|Some\([^)]*\)),\s*(?:_|Some\("([a-z-]+)"\))\)\s*=>/g;
  for (const match of dispatch.matchAll(arm)) {
    const [, method, depth, tail] = match;
    let endpoint = '/v1/plugins/tasks';
    if (Number(depth) >= 3) {
      endpoint += '/:id';
    }
    if (tail) {
      endpoint += `/${tail}`;
    }
    endpoints.push({ method, path: endpoint });
  }
  const seen = new Set();
  return endpoints.filter(endpoint => {
    const key = `${endpoint.method} ${endpoint.path}`;
    if (seen.has(key)) {
      return false;
    }
    seen.add(key);
    return true;
  });
}

function missingTaskEndpoints(endpoints, endpointBlock) {
  return endpoints.filter(endpoint => {
    const pattern = new RegExp(
      `^\\s*${endpoint.method}\\s+${escapeRegExp(endpoint.path)}(?=\\s|\\?|$)`,
      'm',
    );
    return !pattern.test(endpointBlock);
  });
}

/** Brace matching that ignores braces inside strings/comments. */
function findMatchingBrace(source, openIndex) {
  let depth = 0;
  let quote = null;
  let escaped = false;
  for (let index = openIndex; index < source.length; index += 1) {
    const char = source[index];
    if (quote) {
      if (escaped) {
        escaped = false;
      } else if (char === '\\') {
        escaped = true;
      } else if (char === quote) {
        quote = null;
      }
      continue;
    }
    if (char === '"' || char === "'" || char === '`') {
      quote = char;
      continue;
    }
    if (char === '/' && source[index + 1] === '/') {
      const newline = source.indexOf('\n', index);
      if (newline === -1) {
        break;
      }
      index = newline;
      continue;
    }
    if (char === '/' && source[index + 1] === '*') {
      const end = source.indexOf('*/', index + 2);
      if (end === -1) {
        break;
      }
      index = end + 1;
      continue;
    }
    if (char === '{') {
      depth += 1;
    } else if (char === '}') {
      depth -= 1;
      if (depth === 0) {
        return index;
      }
    }
  }
  return -1;
}

/** Top-level method names of one namespace object in page_bridge.js. */
function parseBridgeApi(source) {
  const apiStart = source.indexOf('const api = {');
  if (apiStart < 0) {
    return {};
  }
  const open = source.indexOf('{', apiStart);
  const close = findMatchingBrace(source, open);
  if (close < 0) {
    return {};
  }
  const body = source.slice(open + 1, close);
  const api = {};
  for (const namespace of BRIDGE_NAMESPACES) {
    const header = new RegExp(`\\n    ${namespace}: \\{`).exec(body);
    if (!header) {
      continue;
    }
    const namespaceOpen = body.indexOf('{', header.index);
    const namespaceClose = findMatchingBrace(body, namespaceOpen);
    if (namespaceClose < 0) {
      continue;
    }
    const namespaceBody = body.slice(namespaceOpen + 1, namespaceClose);
    const methods = [
      ...namespaceBody.matchAll(/^ {6}([A-Za-z_$][\w$]*)\s*[:(]/gm),
    ].map(match => match[1]);
    api[namespace] = [...new Set(methods)].sort();
  }
  return api;
}

/**
 * Headings bound the documentation of one namespace. A generic method name
 * such as `list` only counts when it appears under an `aiToolbox.<ns>` heading.
 */
function namespaceSections(docSource, namespace) {
  const headings = [...docSource.matchAll(/^(#{2,6}) .*$/gm)];
  const sections = [];
  headings.forEach((heading, index) => {
    const start = heading.index;
    const end = index + 1 < headings.length ? headings[index + 1].index : docSource.length;
    const text = docSource.slice(start, end);
    if (text.includes(`aiToolbox.${namespace}`)) {
      sections.push(text);
    }
  });
  return sections.join('\n');
}

function missingBridgeMethods(api, docSource) {
  const missing = [];
  for (const [namespace, methods] of Object.entries(api)) {
    const scopedDoc = namespaceSections(docSource, namespace);
    for (const method of methods) {
      if (!new RegExp(`\\b${escapeRegExp(method)}\\b`).test(scopedDoc)) {
        missing.push({ namespace, method });
      }
    }
  }
  return missing;
}

function parsePermissionScopes(source) {
  const scopes = new Set();
  for (const match of source.matchAll(/"([a-z]+(?::[a-z]+)+)"/g)) {
    const scope = match[1];
    if (PERMISSION_PREFIXES.has(scope.slice(0, scope.indexOf(':')))) {
      scopes.add(scope);
    }
  }
  return [...scopes].sort();
}

async function collectPermissionScopes() {
  const scopes = new Set();
  for (const file of await collectRustFiles(pluginsRoot)) {
    const source = await readText(file);
    for (const scope of parsePermissionScopes(source)) {
      scopes.add(scope);
    }
  }
  return [...scopes].sort();
}

function missingPermissionScopes(scopes, docSource) {
  return scopes.filter(scope => !docSource.includes(`\`${scope}\``));
}

/** The 8 `fields[].type` values are the quoted literals of the validation match. */
function parseTaskFieldTypes(source) {
  const anchor = source.indexOf('field.field_type.as_str(),');
  if (anchor < 0) {
    return [];
  }
  const end = source.indexOf(') {', anchor);
  const chunk = source.slice(anchor, end === -1 ? source.length : end);
  return [...new Set([...chunk.matchAll(/"([a-z][a-z0-9]*)"/g)].map(match => match[1]))].sort();
}

function parseEnumVariants(source, name) {
  const body = source.match(new RegExp(`pub enum ${name} \\{([\\s\\S]*?)\\n\\}`))?.[1] ?? '';
  return [
    ...new Set(
      [...body.matchAll(/^ {4}([A-Z][A-Za-z0-9]*)\b/gm)].map(match =>
        match[1].toLowerCase(),
      ),
    ),
  ].sort();
}

function missingTaskVocabulary(vocabulary, docSource) {
  const missing = [];
  for (const fieldType of vocabulary.fieldTypes) {
    if (!docSource.includes(`\`${fieldType}\``)) {
      missing.push({ kind: 'fields[].type', value: fieldType });
    }
  }
  for (const runner of vocabulary.runners) {
    if (!docSource.includes(`\`${runner}\``)) {
      missing.push({ kind: 'runner', value: runner });
    }
  }
  return missing;
}

function assert(condition, message) {
  if (!condition) {
    throw new Error(`builtin Skill sync guard self-test failed: ${message}`);
  }
}

function runSelfTests() {
  const sampleBlock = [
    'GET    /v1/plugins/personas',
    'GET    /v1/plugins/persona-settings',
    'GET    /v1/plugins/readers',
    'GET    /v1/plugins/tasks',
    'GET    /v1/plugins/tasks/:id',
    'GET    /v1/plugins/tasks/:id/runs?limit=',
    'PATCH  /v1/plugins/tasks/:id',
    'POST   /v1/plugins/tasks/:id/run',
    'POST   /v1/plugins/tasks/:id/stop',
  ].join('\n');

  assert(
    missingReservedNamespaces(['personas', 'persona-settings', 'readers'], sampleBlock).length === 0,
    'documented reserved namespaces must pass',
  );
  assert(
    missingReservedNamespaces(['personas', 'model-routes'], sampleBlock).join('|') ===
      'model-routes',
    'an undocumented reserved namespace must be flagged',
  );

  const endpoints = parseTaskEndpoints(`
    match (method, segments.len(), id, tail) {
        (&Method::GET, 2, _, _) => list_tasks(context),
        (&Method::GET, 3, Some(id), _) => get_task(context, id),
        (&Method::GET, 4, Some(id), Some("runs")) => list_runs(context, id, query),
        (&Method::PATCH, 3, Some(id), _) => patch_task(context, id, body).await,
        (&Method::POST, 4, Some(id), Some("run")) => run_task(context, id).await,
        (&Method::POST, 4, Some(id), Some("stop")) => stop_task(context, id).await,
        _ => Err(task_route_error(method, segments)),
    }`);
  assert(endpoints.length === 6, 'the dispatch-arm parser must find 6 task endpoints');
  assert(
    missingTaskEndpoints(endpoints, sampleBlock).length === 0,
    'a fully documented task endpoint set must pass',
  );
  assert(
    missingTaskEndpoints([{ method: 'PATCH', path: '/v1/plugins/tasks/:id' }], sampleBlock)
      .length === 0,
    'an exact PATCH endpoint must match',
  );
  assert(
    missingTaskEndpoints([{ method: 'GET', path: '/v1/plugins/tasks' }], sampleBlock).length === 0,
    'GET /v1/plugins/tasks must not be confused with its longer paths',
  );
  assert(
    missingTaskEndpoints([{ method: 'GET', path: '/v1/plugins/tasks' }], 'GET /v1/plugins/tasks/:id')
      .length === 1,
    'a prefix-only endpoint must be flagged',
  );
  assert(
    missingTaskEndpoints([{ method: 'DELETE', path: '/v1/plugins/tasks/:id' }], sampleBlock)
      .length === 1,
    'a missing method must be flagged',
  );

  const fixtureBridge = `
  const api = {
    fs: {
      listGrants: () => call('x'),
      ghostFsMethod: () => call('y'),
    },
    tasks: {
      register: () => call('z'),
      onTrigger(fn) {},
    },
    channels: {
      listQuotas: () => call('q'),
      reportQuota: (channelId, payload) => call('r'),
    },
    gateway: {
      getSummary: (params) => call('extension.gateway.summary', params),
      onFilterChange(fn) {},
      resize(height) {},
    },
  };
`;
  const bridge = parseBridgeApi(fixtureBridge);
  assert(bridge.fs.includes('listGrants'), 'bridge parser must read fs methods');
  assert(bridge.fs.includes('ghostFsMethod'), 'bridge parser must read every fs method');
  assert(bridge.tasks.includes('onTrigger'), 'bridge parser must read method-shorthand keys');
  assert(
    bridge.channels.join('|') === 'listQuotas|reportQuota',
    'bridge parser must read every channels method',
  );
  assert(
    bridge.gateway.join('|') === 'getSummary|onFilterChange|resize',
    'bridge parser must read every gateway method',
  );
  const bridgeDoc = [
    '#### 任务 Bridge（`window.aiToolbox.tasks`）',
    '| `register(spec)` | yes |',
    '| `onTrigger(fn)` | yes |',
    '#### 文件 API（`aiToolbox.fs`）',
    '| `list` | yes |',
    '#### 渠道额度 API（`aiToolbox.channels`）',
    '| `listQuotas()` | yes |',
    '#### 网关统计 API（`aiToolbox.gateway`）',
    '| `getSummary(params)` | yes |',
  ].join('\n');
  assert(
    missingBridgeMethods({ tasks: ['register', 'ghostBridgeMethod'] }, bridgeDoc).some(
      item => item.method === 'ghostBridgeMethod',
    ),
    'an undocumented bridge method must be flagged',
  );
  assert(
    missingBridgeMethods({ fs: ['list'] }, bridgeDoc).length === 0,
    'a generic method name must count inside its own namespace section',
  );
  assert(
    missingBridgeMethods({ tasks: ['list'] }, bridgeDoc).length === 1,
    'a method documented only in another namespace section must be flagged',
  );
  assert(
    missingBridgeMethods({ channels: ['listQuotas'] }, bridgeDoc).length === 0,
    'a documented channels method must pass',
  );
  assert(
    missingBridgeMethods({ channels: ['ghostQuotaMethod'] }, bridgeDoc).some(
      item => item.namespace === 'channels' && item.method === 'ghostQuotaMethod',
    ),
    'an undocumented aiToolbox.channels method must be flagged',
  );
  assert(
    missingBridgeMethods({ gateway: ['getSummary'] }, bridgeDoc).length === 0,
    'a documented gateway method must pass',
  );
  assert(
    missingBridgeMethods({ gateway: ['ghostGatewayMethod'] }, bridgeDoc).some(
      item => item.namespace === 'gateway' && item.method === 'ghostGatewayMethod',
    ),
    'an undocumented aiToolbox.gateway method must be flagged',
  );

  const fixtureScopes = `
    const read = "channels:quota:read";
    const write = "channels:quota:write";
    const tasks = "tasks:read";
    const gateway = "gateway:stats:read";
    const ignored = "ghost:scope:read";
  `;
  assert(
    parsePermissionScopes(fixtureScopes).join('|') ===
      'channels:quota:read|channels:quota:write|gateway:stats:read|tasks:read',
    'permission parser must read nested scopes and ignore unknown prefixes',
  );
  assert(
    missingPermissionScopes(
      ['tasks:notify', 'channels:quota:write', 'ghost:scope:read'],
      '`tasks:notify` `channels:quota:write`',
    ).join('|') === 'ghost:scope:read',
    'an undocumented permission scope must be flagged',
  );
  assert(
    missingPermissionScopes(
      ['tasks:read', 'tasks:manage', 'channels:quota:read', 'channels:quota:write'],
      '`tasks:read` `tasks:manage` `channels:quota:read` `channels:quota:write`',
    ).length === 0,
    'documented permission scopes must pass',
  );
  assert(
    missingPermissionScopes(['gateway:stats:read'], '`gateway:stats:read`').length === 0,
    'a documented gateway permission scope must pass',
  );

  const fixtureTypes = `
    if !matches!(
        field.field_type.as_str(),
        "text" | "password" | "ghosttype"
    ) {
        return Err("x".to_string());
    }
`;
  const fieldTypes = parseTaskFieldTypes(fixtureTypes);
  assert(fieldTypes.includes('text') && fieldTypes.includes('ghosttype'), 'field types parse');
  const runners = parseEnumVariants(
    'pub enum TaskRunner {\n    #[default]\n    Sandbox,\n    Host,\n    Ghost,\n}',
    'TaskRunner',
  );
  assert(runners.join('|') === 'ghost|host|sandbox', 'runner variants parse');
  assert(
    missingTaskVocabulary(
      { fieldTypes: ['text', 'ghosttype'], runners: ['sandbox', 'ghostRunner'] },
      '`text` `sandbox`',
    ).length === 2,
    'undocumented field types and runners must be flagged',
  );
  assert(
    missingTaskVocabulary(
      { fieldTypes: ['text', 'password'], runners: ['sandbox', 'host', 'event'] },
      '`text` `password` `sandbox` `host` `event`',
    ).length === 0,
    'documented task vocabulary must pass',
  );
}

runSelfTests();

const [cliDoc, pluginsDoc, skillDoc, tasksTypes, pageBridge, reservedNamespaces, taskEndpoints, permissionScopes] =
  await Promise.all([
    readText(cliDocPath),
    readText(pluginsDocPath),
    readText(skillPath),
    readText(tasksTypesPath),
    readText(pageBridgePath),
    collectReservedNamespaces(),
    readFile(path.join(controlRoot, 'routes_plugins_tasks.rs'), 'utf8').then(parseTaskEndpoints),
    collectPermissionScopes(),
  ]);

const failures = [];
const five = sectionFive(cliDoc);
if (!five) {
  failures.push(
    fail(CLI_DOC, 1, '## 5.', 'missing the §5 endpoint section', 'restore the endpoint list'),
  );
} else {
  for (const namespace of missingReservedNamespaces(reservedNamespaces, five.text)) {
    failures.push(
      fail(
        CLI_DOC,
        lineNumber(cliDoc, five.start),
        `/v1/plugins/${namespace}`,
        'reserved plugin namespace is missing from §5',
        'add its endpoints to references/control-cli.md §5',
      ),
    );
  }
  for (const endpoint of missingTaskEndpoints(taskEndpoints, five.text)) {
    failures.push(
      fail(
        CLI_DOC,
        lineNumber(cliDoc, five.start),
        `${endpoint.method} ${endpoint.path}`,
        'dispatched task endpoint is missing from §5',
        'add it to references/control-cli.md §5',
      ),
    );
  }
}

const bridgeApi = parseBridgeApi(pageBridge);
if (Object.keys(bridgeApi).length === 0) {
  failures.push(
    fail(
      PLUGINS_DOC,
      1,
      'window.aiToolbox',
      'could not parse any extension namespace from page_bridge.js',
      'check the bridge parser or restore the namespaces',
    ),
  );
}
for (const { namespace, method } of missingBridgeMethods(bridgeApi, pluginsDoc)) {
  failures.push(
    fail(
      PLUGINS_DOC,
      1,
      `aiToolbox.${namespace}.${method}`,
      'Bridge method is not documented in references/plugins.md',
      'document the method (and its permission/limits) in §8',
    ),
  );
}

const missingScopes = missingPermissionScopes(permissionScopes, pluginsDoc);
if (missingScopes.length > 0) {
  for (const scope of missingScopes) {
    failures.push(
      fail(
        PLUGINS_DOC,
        1,
        scope,
        'plugin permission scope is not documented in references/plugins.md',
        'add it to the §8.2 permission table',
      ),
    );
  }
}

const vocabulary = {
  fieldTypes: parseTaskFieldTypes(tasksTypes),
  runners: parseEnumVariants(tasksTypes, 'TaskRunner'),
};
if (vocabulary.fieldTypes.length === 0 || vocabulary.runners.length === 0) {
  failures.push(
    fail(
      PLUGINS_DOC,
      1,
      'TaskRunner / fields[].type',
      'could not parse the task vocabulary from tasks/types.rs',
      'check the parser or restore the validation list / enum',
    ),
  );
}
for (const item of missingTaskVocabulary(vocabulary, pluginsDoc)) {
  failures.push(
    fail(
      PLUGINS_DOC,
      1,
      item.value,
      `${item.kind} is not documented in references/plugins.md §8.8`,
      'add it to the §8.8 task tables',
    ),
  );
}

// Keep the workflow-level entry point in sync with the detailed references.
if (!skillDoc.includes('references/plugins.md') || !skillDoc.includes('§8.8')) {
  failures.push(
    fail(
      SKILL_DOC,
      1,
      'references/plugins.md §8.8',
      'SKILL.md no longer points readers at the task reference',
      'restore the §8.8 pointer in SKILL.md',
    ),
  );
}

if (failures.length > 0) {
  console.error('Built-in Skill is out of sync with plugin capabilities (AGENTS.md Hard Rule 17).\n');
  for (const failure of failures) {
    console.error(`  ${failure.file}:${failure.line} — ${failure.what}`);
    console.error(`    ${failure.text}`);
    console.error(`    Fix: ${failure.fix}\n`);
  }
  process.exit(1);
}

console.log(
  `Built-in Skill sync check passed (${reservedNamespaces.length} reserved namespaces, ` +
    `${taskEndpoints.length} task endpoints, ${permissionScopes.length} permission scopes, ` +
    `${Object.values(bridgeApi).reduce((sum, methods) => sum + methods.length, 0)} bridge methods, ` +
    `${vocabulary.fieldTypes.length} field types, ${vocabulary.runners.length} runners; ` +
    'self-tests passed).',
);
