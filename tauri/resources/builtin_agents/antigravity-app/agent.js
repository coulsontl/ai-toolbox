// Official AI Toolbox agent package for the Antigravity desktop app.
//
// Antigravity 2.30+ reads `~/.gemini/config/config.json`; 2.15-2.29 read
// `~/.antigravity/settings.json`. Neither version reads the other file, so the
// host patches both; a file that does not exist is created and removed again on
// restore. This module is pure: it never reads or writes files outside the
// read-only `host.*` primitives used by the session exports.
//
// Official accounts are owned by the plugin host, which reads and writes the
// OS credential store entry `gemini:antigravity`; `managed` mode is implemented
// by the host.
//
// Provider rows, takeover state, global prompt presets and official accounts are
// shared with the Antigravity CLI plugin (`antigravity_cli`) through the scopes
// below, so both pages edit one set of data.

export const agent = {
  id: "antigravity_app",
  name: {
    zh: "Antigravity",
    en: "Antigravity",
  },
  icon: "antigravity",
  description: {
    zh: "Antigravity 与 Antigravity CLI 共享供应商、官方账号与全局提示词（与官方配置共享逻辑保持一致），任意一端修改或调整排序均会同步生效。",
    en: "Antigravity and Antigravity CLI share providers, official accounts, and global prompts (matching the official shared configuration), so edits and sorting changes on either side take effect on both.",
  },
  version: "1.0.0",
  storage: {
    kind: "file",
    providerScope: "agent:antigravity",
    takeoverScope: "antigravity",
    promptScope: "agent:antigravity",
    officialAccountScope: "antigravity",
  },
  providers: {
    // A provider can either reach the upstream through the local gateway
    // (`projectGateway`) or be written straight into `gateway.*`
    // (`projectDirect`). The host picks per provider: plugin-backed providers
    // and protocol conversions always go through the gateway.
    mode: "single_active",
  },
  capabilities: {
    docsUrl: "https://antigravity.google/docs/overview/",
    // The App keeps its conversation index in its own SQLite database. The
    // plugin parses it through the read-only `sessions` roots below, so no
    // shared session tool (and no plugin-specific IPC) is involved.
    previewConfig: true,
    // The common-config editor only touches the primary JSON file and hides
    // every field the gateway takeover owns.
    commonConfig: true,
    // Global prompt presets write the shared Gemini rules files below. The
    // Antigravity CLI reads the same files, so a preset applies to both the
    // desktop app and the CLI.
    prompt: true,
    officialAccounts: {
      // The host owns the Antigravity credential store; no credential paths
      // are declared here.
      mode: "managed",
      tool: "antigravity",
      conflictWithGateway: true,
    },
    providerList: {
      batchTest: true,
      dragSort: true,
    },
    // The card's model list owns add/edit/copy/delete/set-primary/drag order
    // and batch delete; the provider dialog only edits connection fields.
    models: {
      management: "full",
    },
    // detailPanel / connectivityStatus are added in later stages.
  },
  config: "~/.gemini/config/config.json",
  model: "models.defaultModelId",
  prefix: "",
  files: [
    {
      id: "main",
      path: "~/.gemini/config/config.json",
      format: "json",
      primary: true,
    },
    {
      id: "legacy",
      path: "~/.antigravity/settings.json",
      format: "json",
    },
  ],
  ui: {
    cardStyle: "codex",
    supportsModelCatalog: true,
    supportsModelFetch: true,
    supportsFailover: false,
  },
  gateway: {
    protocol: "chat",
    modelRouting: "passthrough",
    usageGroup: "antigravity",
  },
  probes: [
    {
      id: "google_login",
      kind: "file",
      path: "~/.gemini/oauth_creds.json",
    },
    // Google's documented administrator override locations.
    {
      id: "admin_settings_programdata",
      kind: "file",
      path: "%ProgramData%\\Antigravity\\admin_settings.json",
    },
    {
      id: "admin_settings_macos",
      kind: "file",
      path: "/Library/Application Support/Antigravity/admin_settings.json",
    },
    {
      id: "admin_settings_linux",
      kind: "file",
      path: "/etc/antigravity/admin_settings.json",
    },
    {
      id: "env_gateway",
      kind: "env",
      names: [
        // The six variables Google documents for the Antigravity gateway,
        // plus the two older spellings kept for compatibility.
        "AGY_LLM_GATEWAY_URL",
        "AGY_LLM_GATEWAY_API_KEY",
        "AGY_LLM_GATEWAY_WIRE_PROTOCOL",
        "AGY_LLM_GATEWAY_CA_CERT",
        "AGY_LLM_GATEWAY_MODELS",
        "AGY_LLM_GATEWAY_HEADERS",
        "AGY_LLM_GATEWAY_BASE_URL",
        "AGY_LLM_GATEWAY_KEY",
      ],
    },
    {
      id: "agy_cli",
      kind: "file",
      path: "~/.gemini/antigravity-cli/settings.json",
    },
  ],
  library: {
    // Shared global rules file: the Antigravity CLI also reads this
    // path, so prompt presets and hand-written rules stay in one place.
    instructions: "~/.gemini/config/GEMINI.md",
    instructionTargets: [
      "~/.gemini/config/GEMINI.md",
      "~/.gemini/config/AGENTS.md",
      "~/.gemini/GEMINI.md",
      "~/.gemini/AGENTS.md",
    ],
    extraRuleGlobs: ["~/.gemini/config/rules/*.md"],
    skills: "~/.gemini/antigravity/skills",
    mcp: "~/.gemini/antigravity/mcp_config.json",
    mcpFormat: "json",
    mcpField: "mcpServers",
    detectDir: "~/.gemini/antigravity",
  },
  // Read-only App conversation index. The plugin parses it through
  // `host.sqliteQuery`; the host validates the root and only accepts SELECT.
  sessions: {
    readOnly: true,
    roots: [
      {
        id: "summaries",
        kind: "sqlite",
        path: "~/.gemini/antigravity/conversation_summaries.db",
      },
    ],
  },
};

// `gateway.url` is the root the app appends `/v1/...` to. `gateway.v1` is used
// only where a complete versioned base is required (`models.listSource`).
function gatewayPatch(gateway, model) {
  return {
    set: {
      "gateway.enabled": true,
      "gateway.url": gateway.url,
      "gateway.apiKey": gateway.key,
      "gateway.wireProtocol": "openai",
      "models.listSource": `${gateway.v1}/models?format=antigravity`,
      "models.defaultModelId": model,
    },
    // The app prefers the inline model list over `listSource`; stash it in the
    // host's backup and remove it while the gateway owns model selection.
    delete: ["models.list"],
  };
}

export function projectGateway({ gateway, model, models }) {
  const defaultModelId = resolveGatewayDefaultModelId(models, model);
  return {
    files: {
      main: gatewayPatch(gateway, defaultModelId),
      legacy: gatewayPatch(gateway, defaultModelId),
    },
  };
}

// Older hosts call `connect()`; keep the alias so both entry points behave the
// same.
export const connect = projectGateway;

// `gateway.url` is the root the app appends `/v1/...` to. An OpenAI-compatible
// provider base may be stored with a version or a full endpoint, so normalize
// `https://api.example.com/v1/chat/completions` down to `https://api.example.com`.
function directGatewayUrl(baseUrl) {
  let url = String(baseUrl || "").trim();
  url = url.replace(/\/+$/, "");
  if (/\/chat\/completions$/i.test(url)) {
    url = url.slice(0, -"/chat/completions".length);
  }
  url = url.replace(/\/+$/, "");
  if (/\/v1$/i.test(url)) {
    url = url.slice(0, -"/v1".length);
  }
  return url.replace(/\/+$/, "");
}

// Antigravity's language server (2.30-2.35+) keeps only the first 32 entries
// of a remote catalog and silently drops the rest, including the model the app
// is configured to start on ("exceeded the maximum placeholder limit (32)").
const MAX_MENU_MODELS = 32;

// Keep the configured default model inside the published window: when it is
// past the cutoff, it replaces the last slot instead of being dropped.
function fitAntigravityModels(entries, defaultModelId) {
  if (entries.length <= MAX_MENU_MODELS) {
    return entries;
  }
  const kept = entries.slice(0, MAX_MENU_MODELS);
  const wanted = typeof defaultModelId === "string" ? defaultModelId.trim() : "";
  if (wanted && !kept.some((entry) => entry.modelId === wanted)) {
    const index = entries.findIndex((entry) => entry.modelId === wanted);
    if (index >= MAX_MENU_MODELS) {
      kept[MAX_MENU_MODELS - 1] = entries[index];
    }
  }
  return kept;
}

// Antigravity rejects non-gemini/gpt/claude models without a positive
// `maxTokens` and requires `maxTokens >= maxOutputTokens * 2`
// ("maxMessageTokens must be positive"). Clamp every entry to that invariant.
function antigravityModelMetrics(entry) {
  const rawMaxTokens = entry.maxTokens ?? entry.maxContextTokens;
  const maxTokens =
    typeof rawMaxTokens === "number" && Number.isFinite(rawMaxTokens) && rawMaxTokens > 0
      ? Math.max(2, Math.floor(rawMaxTokens))
      : 200000;
  const rawOutput = entry.maxOutputTokens;
  const requestedOutput =
    typeof rawOutput === "number" && Number.isFinite(rawOutput) && rawOutput > 0
      ? Math.floor(rawOutput)
      : 32000;
  return {
    maxTokens,
    maxOutputTokens: Math.max(1, Math.min(requestedOutput, Math.floor(maxTokens / 2))),
    supportsImages: Boolean(entry.supportsImages),
  };
}

// Direct mode has no effort-variant routing, so `supportsThinking` stays false
// on purpose: `true` makes Antigravity send `reasoning_effort: "low"` with no
// way to change the level at runtime.
function normalizeAntigravityModel(entry) {
  const metrics = antigravityModelMetrics(entry);
  return {
    modelId: entry.id,
    displayName: entry.name || entry.id,
    maxTokens: metrics.maxTokens,
    maxOutputTokens: metrics.maxOutputTokens,
    supportsImages: metrics.supportsImages,
    supportsThinking: false,
  };
}

// Gateway mode expands models with at least two effort levels into one
// variant per level (`<baseId>@effort-<level>`); the gateway unwraps the
// suffix back into the base model plus `reasoning_effort`. The desktop app
// only recognizes the fixed `Low/Medium/High/XHigh/Max` labels.
const EFFORT_MARKER = "@effort-";
const EFFORT_LEVELS = ["low", "medium", "high", "xhigh", "max"];
const EFFORT_LABELS = {
  low: "Low",
  medium: "Medium",
  high: "High",
  xhigh: "XHigh",
  max: "Max",
};
const EFFORT_DISPLAY_SUFFIX = /\s+\((?:low|medium|high|xhigh|max)\)\s*$/i;

function normalizeGatewayEfforts(rawEfforts, supportsThinking) {
  if (supportsThinking === false) {
    return [];
  }
  const found = new Set();
  const provided = Array.isArray(rawEfforts) ? rawEfforts : [];
  for (const value of provided) {
    if (typeof value !== "string") {
      continue;
    }
    const normalized = value.trim().toLowerCase();
    if (EFFORT_LEVELS.includes(normalized)) {
      found.add(normalized);
    }
  }
  return EFFORT_LEVELS.filter((level) => found.has(level));
}

function resolveGatewayDefaultModelId(models, defaultModel) {
  const wanted = typeof defaultModel === "string" ? defaultModel.trim() : "";
  if (!wanted) {
    return defaultModel;
  }
  const entry = (Array.isArray(models) ? models : []).find(
    (candidate) =>
      candidate && typeof candidate.id === "string" && candidate.id.trim() === wanted,
  );
  if (!entry) {
    return defaultModel;
  }
  const efforts = normalizeGatewayEfforts(entry.efforts, entry.supportsThinking);
  if (efforts.length < 2) {
    return defaultModel;
  }
  const rawDefault =
    typeof entry.defaultEffort === "string" ? entry.defaultEffort.trim().toLowerCase() : "";
  let level;
  if (efforts.includes(rawDefault)) {
    level = rawDefault;
  } else if (efforts.includes("medium")) {
    level = "medium";
  } else if (efforts.includes("high")) {
    level = "high";
  } else {
    level = efforts[0];
  }
  return `${wanted}${EFFORT_MARKER}${level}`;
}

function expandGatewayAntigravityGroup(entry) {
  if (!entry || typeof entry !== "object" || typeof entry.id !== "string") {
    return null;
  }
  const id = entry.id.trim();
  if (!id) {
    return null;
  }
  const metrics = antigravityModelMetrics(entry);
  const rawName =
    typeof entry.name === "string" && entry.name.trim() ? entry.name.trim() : id;
  const efforts = normalizeGatewayEfforts(entry.efforts, entry.supportsThinking);
  if (efforts.length >= 2) {
    const cleanName = rawName.replace(EFFORT_DISPLAY_SUFFIX, "").trim() || id;
    return {
      baseId: id,
      entries: efforts.map((level) => ({
        modelId: `${id}${EFFORT_MARKER}${level}`,
        displayName: `${cleanName} (${EFFORT_LABELS[level]})`,
        maxTokens: metrics.maxTokens,
        maxOutputTokens: metrics.maxOutputTokens,
        supportsImages: metrics.supportsImages,
        supportsThinking: true,
      })),
    };
  }
  return {
    baseId: id,
    entries: [
      {
        modelId: id,
        displayName: rawName,
        maxTokens: metrics.maxTokens,
        maxOutputTokens: metrics.maxOutputTokens,
        supportsImages: metrics.supportsImages,
        supportsThinking: false,
      },
    ],
  };
}

// Fit model groups into the 32-slot menu without splitting any model's effort
// variants. The configured default model's group is always kept whole.
function fitAntigravityModelGroups(groups, defaultBaseModelId) {
  const total = groups.reduce((sum, group) => sum + group.entries.length, 0);
  if (total <= MAX_MENU_MODELS) {
    return groups.flatMap((group) => group.entries);
  }
  const defaultGroupIndex = groups.findIndex(
    (group) =>
      group.baseId === defaultBaseModelId && group.entries.length <= MAX_MENU_MODELS,
  );
  const kept = [];
  if (defaultGroupIndex < 0) {
    for (const group of groups) {
      if (kept.length + group.entries.length > MAX_MENU_MODELS) {
        continue;
      }
      kept.push(...group.entries);
    }
    return kept;
  }
  const defaultGroup = groups[defaultGroupIndex];
  const otherBudget = MAX_MENU_MODELS - defaultGroup.entries.length;
  let otherCount = 0;
  for (let index = 0; index < groups.length; index += 1) {
    if (index === defaultGroupIndex) {
      kept.push(...defaultGroup.entries);
      continue;
    }
    const group = groups[index];
    if (otherCount + group.entries.length > otherBudget) {
      continue;
    }
    kept.push(...group.entries);
    otherCount += group.entries.length;
  }
  return kept;
}

function gatewayAntigravityModelList(models, defaultModel) {
  const defaultBaseModelId =
    typeof defaultModel === "string" ? defaultModel.trim() : "";
  const groups = (Array.isArray(models) ? models : [])
    .map(expandGatewayAntigravityGroup)
    .filter(Boolean);
  return fitAntigravityModelGroups(groups, defaultBaseModelId);
}

// Inline model catalog for the direct projection, same shape `formatModels`
// produces. An empty catalog falls back to the selected model so the app always
// has one entry to show.
function inlineModelList(models, model) {
  const source = models && models.length ? models : [{ id: model, name: model }];
  return fitAntigravityModels(source.map(normalizeAntigravityModel), model);
}

// Direct mode: the app talks to the provider's own OpenAI-compatible endpoint,
// with no local gateway in the path. `provider.apiKey` is only supplied to
// built-in packages.
export function projectDirect({ provider, model, models }) {
  const patch = {
    set: {
      "gateway.enabled": true,
      "gateway.url": directGatewayUrl(provider && provider.baseUrl),
      "gateway.apiKey": (provider && provider.apiKey) || "",
      "gateway.wireProtocol": "openai",
      // The app prefers the inline list over `listSource`, so the direct
      // projection writes the catalog and removes the gateway list source.
      "models.list": inlineModelList(models, model),
      "models.defaultModelId": model,
    },
    delete: ["models.listSource"],
  };
  return {
    files: {
      main: patch,
      legacy: patch,
    },
  };
}

export function formatModels({ models, query, defaultModel }) {
  if (!query || query.format !== "antigravity") {
    return undefined;
  }
  return { list: gatewayAntigravityModelList(models, defaultModel) };
}

// ---- Read-only App sessions -------------------------------------------------
//
// The App's `conversation_summaries.db` declares an FTS5 virtual table, but its
// shadow table `conversations_fts_content` is an ordinary table, which is what
// we read here. `c1 = -1` rows carry titles; other rows carry message bodies.
// `c8` / `c9` hold JSON offset arrays (`[[step, utf8ByteOffset], ...]`) as BLOBs,
// and the host decodes BLOBs as UTF-8; CAST keeps that explicit.

const APP_SOURCE_PREFIX = "antigravity_app:";
const CLI_SOURCE = "CORTEX_TRAJECTORY_SOURCE_CLI";
const SUMMARY_MAX_CHARS = 160;

function cleanText(value) {
  if (value === null || value === undefined) {
    return null;
  }
  const text = String(value).trim();
  return text.length > 0 ? text : null;
}

// Parses ISO timestamps (`2026-12-01 04:28:22.5768766+00:00`) and epoch
// seconds/milliseconds into milliseconds.
function parseTimestamp(value) {
  if (value === null || value === undefined) {
    return null;
  }
  if (typeof value === "number") {
    if (!Number.isFinite(value)) {
      return null;
    }
    return value < 1e12 ? Math.round(value * 1000) : Math.round(value);
  }
  const text = String(value).trim();
  if (!text) {
    return null;
  }
  if (/^\d+$/.test(text)) {
    const numeric = Number(text);
    return Math.round(numeric < 1e12 ? numeric * 1000 : numeric);
  }
  const normalized = text.replace(" ", "T");
  const direct = Date.parse(normalized);
  if (!Number.isNaN(direct)) {
    return direct;
  }
  // Date.parse does not agree on more than millisecond precision everywhere;
  // truncate the fraction and retry.
  const match = /^(\d{4}-\d{2}-\d{2})T(\d{2}:\d{2}:\d{2})(\.\d+)?(Z|[+-]\d{2}:?\d{2})?$/.exec(normalized);
  if (!match) {
    return null;
  }
  const fraction = match[3] ? match[3].slice(0, 4) : "";
  const zone = match[4] || "Z";
  const parsed = Date.parse(`${match[1]}T${match[2]}${fraction}${zone}`);
  return Number.isNaN(parsed) ? null : parsed;
}

function workspaceUriToPath(uri) {
  if (typeof uri !== "string") {
    return null;
  }
  const trimmed = uri.trim();
  if (!trimmed.startsWith("file://")) {
    return null;
  }
  const rest = trimmed.slice("file://".length);
  const hadRoot = rest.startsWith("/");
  const body = hadRoot ? rest.slice(1) : rest;
  if (!body) {
    return null;
  }
  const isDriveLetter = body.length >= 2 && /[A-Za-z]/.test(body[0]) && body[1] === ":";
  return isDriveLetter || !hadRoot ? body : `/${body}`;
}

function primaryWorkspace(raw) {
  if (raw === null || raw === undefined) {
    return null;
  }
  try {
    const value = JSON.parse(String(raw));
    if (!Array.isArray(value) || typeof value[0] !== "string") {
      return null;
    }
    return workspaceUriToPath(value[0]);
  } catch (error) {
    return null;
  }
}

function truncateSummary(text) {
  const characters = Array.from(text);
  if (characters.length <= SUMMARY_MAX_CHARS) {
    return text;
  }
  return `${characters.slice(0, SUMMARY_MAX_CHARS).join("")}...`;
}

function buildSessionMeta(row, titles) {
  const conversationId = cleanText(row.conversation_id);
  if (!conversationId) {
    return null;
  }
  let title = cleanText(row.title);
  if (!title && titles.has(conversationId)) {
    title = cleanText(titles.get(conversationId));
  }
  const preview = cleanText(row.preview);
  const summary = preview ? truncateSummary(preview) : title;
  const lastModifiedAt = parseTimestamp(row.last_modified_time);
  const lastUserInputAt = parseTimestamp(row.last_user_input_time);
  return {
    sessionId: conversationId,
    title: title,
    summary: summary,
    projectDir: primaryWorkspace(row.workspace_uris),
    createdAt: lastUserInputAt !== null ? lastUserInputAt : lastModifiedAt,
    lastActiveAt: lastModifiedAt !== null ? lastModifiedAt : lastUserInputAt,
    sourcePath: `${APP_SOURCE_PREFIX}${conversationId}`,
  };
}

function collectSessions(term, bodyHitIds) {
  let rows;
  try {
    rows = host.sqliteQuery(
      "summaries",
      // The host truncates at 2000 rows; ordering newest-first keeps that cap
      // from silently dropping the most recent conversations.
      "SELECT conversation_id, title, preview, last_modified_time, workspace_uris, last_user_input_time FROM conversation_summaries WHERE COALESCE(source, '') <> ?1 ORDER BY last_modified_time DESC LIMIT 2000",
      [CLI_SOURCE],
    );
  } catch (error) {
    // A missing/older database simply has no sessions; the host parser
    // degrades the same way instead of failing the whole panel.
    return [];
  }
  let titleRows = [];
  try {
    titleRows = host.sqliteQuery(
      "summaries",
      "SELECT CAST(c0 AS TEXT) AS c0, CAST(c10 AS TEXT) AS c10 FROM conversations_fts_content WHERE c1 = -1",
      [],
    );
  } catch (error) {
    // The FTS shadow table is optional; the summary title still wins.
  }
  const titles = new Map();
  for (const row of titleRows) {
    const id = cleanText(row.c0);
    const title = cleanText(row.c10);
    if (id && title && !titles.has(id)) {
      titles.set(id, title);
    }
  }

  const query = (term || "").toLowerCase();
  const sessions = [];
  for (const row of rows) {
    const meta = buildSessionMeta(row, titles);
    if (!meta) {
      continue;
    }
    if (query) {
      const metadataMatch = [meta.sessionId, meta.title, meta.summary, meta.projectDir].some(
        (value) => typeof value === "string" && value.toLowerCase().includes(query),
      );
      const bodyMatch = bodyHitIds ? bodyHitIds.has(meta.sessionId) : false;
      if (!metadataMatch && !bodyMatch) {
        continue;
      }
    }
    sessions.push(meta);
  }
  sessions.sort((left, right) => {
    const leftTime = left.lastActiveAt !== null ? left.lastActiveAt : left.createdAt || 0;
    const rightTime = right.lastActiveAt !== null ? right.lastActiveAt : right.createdAt || 0;
    return rightTime - leftTime;
  });
  return sessions;
}

export function listSessions({ limit, query }) {
  const maximum = Math.max(1, Math.min(2000, Number(limit) || 200));
  const term = query === null || query === undefined ? "" : String(query).trim();
  return collectSessions(term, null).slice(0, maximum);
}

export function searchSessions({ query }) {
  const term = query === null || query === undefined ? "" : String(query).trim();
  if (!term) {
    return listSessions({ limit: 200, query: "" });
  }
  let bodyRows = [];
  try {
    bodyRows = host.sqliteQuery(
      "summaries",
      "SELECT DISTINCT CAST(c0 AS TEXT) AS c0 FROM conversations_fts_content WHERE c1 >= 0 AND (instr(lower(coalesce(CAST(c13 AS TEXT), '')), lower(?1)) > 0 OR instr(lower(coalesce(CAST(c14 AS TEXT), '')), lower(?1)) > 0)",
      [term],
    );
  } catch (error) {
    // Without the FTS shadow table only metadata matches, same as the App's
    // parser falling back to a metadata scan.
  }
  const hits = new Set();
  for (const row of bodyRows) {
    const id = cleanText(row.c0);
    if (id) {
      hits.add(id);
    }
  }
  return collectSessions(term, hits).slice(0, 200);
}

function utf8CodePointByteLength(codePoint) {
  if (codePoint < 0x80) {
    return 1;
  }
  if (codePoint < 0x800) {
    return 2;
  }
  if (codePoint < 0x10000) {
    return 3;
  }
  return 4;
}

function utf8ByteLengthOfString(text) {
  let total = 0;
  for (let index = 0; index < text.length; index += 1) {
    const codePoint = text.codePointAt(index);
    total += utf8CodePointByteLength(codePoint);
    if (codePoint > 0xffff) {
      index += 1;
    }
  }
  return total;
}

// Maps UTF-8 byte offsets to JS (UTF-16) indices in one pass. A target that
// falls inside a multi-byte code point is simply absent, which is how the
// host parser treats a non-boundary offset.
function utf8IndexMap(text, targets) {
  const wanted = Array.from(new Set(targets)).sort((left, right) => left - right);
  const indexes = new Map();
  if (wanted.length === 0) {
    return indexes;
  }
  let wantedIndex = 0;
  let byteIndex = 0;
  let textIndex = 0;
  while (true) {
    while (wantedIndex < wanted.length && wanted[wantedIndex] === byteIndex) {
      indexes.set(wanted[wantedIndex], textIndex);
      wantedIndex += 1;
    }
    if (wantedIndex >= wanted.length || textIndex >= text.length) {
      break;
    }
    const codePoint = text.codePointAt(textIndex);
    byteIndex += utf8CodePointByteLength(codePoint);
    textIndex += codePoint > 0xffff ? 2 : 1;
  }
  while (wantedIndex < wanted.length && wanted[wantedIndex] === byteIndex) {
    indexes.set(wanted[wantedIndex], textIndex);
    wantedIndex += 1;
  }
  return indexes;
}

// Slices `text` by UTF-8 byte offsets without materialising a byte array.
// `indexMap` is reused across the messages of one chunk.
function utf8ByteSlice(text, startByte, endByte, indexMap) {
  if (startByte < 0 || endByte < startByte) {
    return null;
  }
  const indexes = indexMap || utf8IndexMap(text, [startByte, endByte]);
  const startIndex = indexes.get(startByte);
  const endIndex = indexes.get(endByte);
  if (startIndex === undefined || endIndex === undefined) {
    return null;
  }
  return text.slice(startIndex, endIndex);
}

function parseStepOffsets(raw) {
  const text = cleanText(raw);
  if (!text) {
    return null;
  }
  let value;
  try {
    value = JSON.parse(text);
  } catch (error) {
    return null;
  }
  if (!Array.isArray(value)) {
    return null;
  }
  const offsets = [];
  for (const item of value) {
    if (!Array.isArray(item) || item.length < 2) {
      return null;
    }
    const step = item[0];
    const offset = item[1];
    if (!Number.isInteger(step) || !Number.isInteger(offset) || offset < 0) {
      return null;
    }
    offsets.push([step, offset]);
  }
  return offsets;
}

function collectChunkEntries(chunkIndex, role, order, offsetsRaw, body, entries) {
  if (body === null || body === undefined) {
    return;
  }
  const text = String(body);
  if (!text) {
    return;
  }
  const offsets = parseStepOffsets(offsetsRaw);
  if (offsets && offsets.length > 0) {
    const totalBytes = utf8ByteLengthOfString(text);
    const boundaries = [];
    for (let index = 0; index < offsets.length; index += 1) {
      boundaries.push(offsets[index][1]);
      boundaries.push(index + 1 < offsets.length ? offsets[index + 1][1] : totalBytes);
    }
    const indexes = utf8IndexMap(text, boundaries);
    for (let index = 0; index < offsets.length; index += 1) {
      const step = offsets[index][0];
      const start = offsets[index][1];
      const end = index + 1 < offsets.length ? offsets[index + 1][1] : totalBytes;
      if (start > end) {
        continue;
      }
      const sliced = utf8ByteSlice(text, start, end, indexes);
      if (sliced === null) {
        continue;
      }
      const trimmed = sliced.trim();
      if (trimmed) {
        entries.push({ step: step, chunkIndex: chunkIndex, order: order, role: role, text: trimmed });
      }
    }
    return;
  }
  // No usable offsets: keep the whole body as one message instead of dropping
  // it, matching the App's own conversation rows.
  const trimmed = text.trim();
  if (trimmed) {
    entries.push({ step: chunkIndex, chunkIndex: chunkIndex, order: order, role: role, text: trimmed });
  }
}

export function loadSessionMessages({ sourcePath }) {
  const raw = sourcePath === null || sourcePath === undefined ? "" : String(sourcePath);
  if (!raw.startsWith(APP_SOURCE_PREFIX)) {
    return [];
  }
  const conversationId = raw.slice(APP_SOURCE_PREFIX.length).trim();
  if (!conversationId) {
    return [];
  }
  let rows;
  try {
    rows = host.sqliteQuery(
      "summaries",
      "SELECT c1, CAST(c8 AS TEXT) AS c8, CAST(c9 AS TEXT) AS c9, CAST(c13 AS TEXT) AS c13, CAST(c14 AS TEXT) AS c14 FROM conversations_fts_content WHERE c0 = ?1 AND c1 >= 0 ORDER BY c1",
      [conversationId],
    );
  } catch (error) {
    return [];
  }
  const entries = [];
  for (const row of rows) {
    const chunkIndex = Number(row.c1) || 0;
    collectChunkEntries(chunkIndex, "user", 0, row.c8, row.c13, entries);
    collectChunkEntries(chunkIndex, "assistant", 1, row.c9, row.c14, entries);
  }
  entries.sort(
    (left, right) =>
      left.step - right.step || left.order - right.order || left.chunkIndex - right.chunkIndex,
  );
  return entries.map((entry) => ({ role: entry.role, content: entry.text }));
}

export function diagnose({ probes }) {
  const found = new Set(
    (probes || []).filter((probe) => probe && probe.exists).map((probe) => probe.id),
  );
  const notices = [
    {
      level: "info",
      code: "gateway_mode_restart",
      title: {
        zh: "网关模式与 Google 登录互斥",
        en: "Gateway mode and Google sign-in are mutually exclusive",
      },
      message: {
        zh: "Antigravity 的网关配置与 Google 官方登录/官方模型不能同时使用。切换网关配置后必须重启 Antigravity 才会生效。",
        en: "Antigravity cannot use the gateway configuration and Google sign-in/official models at the same time. Restart Antigravity after changing the gateway settings.",
      },
    },
  ];
  if (found.has("google_login")) {
    notices.push({
      level: "warning",
      code: "google_login_conflict",
      title: {
        zh: "检测到 Google 登录凭据",
        en: "Google sign-in credentials detected",
      },
      message: {
        zh: "检测到 Google 登录状态。请在 Antigravity 中退出 Google 账号，再重启 Antigravity 使用网关模型。",
        en: "Google sign-in was detected. Sign out of the Google account in Antigravity, then restart the app to use gateway models.",
      },
    });
  }
  if (
    found.has("admin_settings_programdata")
    || found.has("admin_settings_macos")
    || found.has("admin_settings_linux")
  ) {
    notices.push({
      level: "warning",
      code: "admin_settings_override",
      title: {
        zh: "检测到管理员策略文件",
        en: "Administrator settings file detected",
      },
      message: {
        zh: "管理员策略文件会覆盖用户网关配置。请联系管理员允许本地网关。",
        en: "An administrator settings file overrides the user gateway configuration. Ask your administrator to allow the local gateway.",
      },
    });
  }
  if (found.has("env_gateway")) {
    notices.push({
      level: "warning",
      code: "env_override",
      title: {
        zh: "检测到环境变量覆盖",
        en: "Environment override detected",
      },
      message: {
        zh: "AGY_LLM_GATEWAY_* 环境变量优先于配置文件。使用 AI Toolbox 前请移除这些变量。",
        en: "AGY_LLM_GATEWAY_* environment variables take precedence over the config files. Remove them before using AI Toolbox.",
      },
    });
  }
  if (found.has("agy_cli")) {
    notices.push({
      level: "info",
      code: "agy_follows_gateway",
      title: {
        zh: "agy CLI 与桌面版共用配置",
        en: "The agy CLI shares the gateway configuration",
      },
      message: {
        zh: "Antigravity CLI 与桌面版共用供应商、官方账号与全局提示词；切换其中任意一处，另一端都会同步。",
        en: "Antigravity CLI and the desktop app share providers, official accounts and global prompts; changing one side updates the other.",
      },
    });
  }
  return notices;
}