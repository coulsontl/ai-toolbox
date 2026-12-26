// SearchX — built-in multi-channel web search & page fetch plugin.
//
// Zero third-party dependencies: plain ESM calling the host's global fetch.
// Eight channels only: Exa, Tavily, Firecrawl, TinyFish, Keenable, SearXNG,
// Grok and a GitHub issue/PR/release reader. API keys, base URLs and channel
// switches live in the plugin's own options (`options.channels`), written by
// page.html.

const VERSION = "1.0.0";
const GITHUB_API = "https://api.github.com";
const GITHUB_USER_AGENT = `search-x/${VERSION}`;
const MAX_GITHUB_COMMENTS = 30;
const KEY_STRATEGIES = new Set(["round_robin", "random", "failover"]);

// ---- options -----------------------------------------------------------------

function isPlainObject(value) {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}

// host.js calls every function export as `fn(input, options)` while loading a
// plugin. The host input is recognised by its OpenCode-style shape so the
// exported helpers can return an inert empty hook object instead of doing work.
function isHostInput(value) {
  return (
    isPlainObject(value) &&
    "client" in value &&
    "project" in value &&
    "directory" in value &&
    !("channels" in value)
  );
}

function defaultChannelOptions() {
  return {
    exa: { enabled: false, baseUrl: "https://api.exa.ai", keys: [], strategy: "round_robin" },
    tavily: {
      enabled: false,
      baseUrl: "https://api.tavily.com",
      keys: [],
      strategy: "round_robin",
      includeRawContent: false,
    },
    firecrawl: {
      enabled: false,
      baseUrl: "https://api.firecrawl.dev",
      keys: [],
      strategy: "round_robin",
      scrapeContent: true,
    },
    tinyfish: {
      enabled: false,
      searchUrl: "https://api.search.tinyfish.ai",
      fetchUrl: "https://api.fetch.tinyfish.ai",
      keys: [],
      strategy: "round_robin",
    },
    keenable: {
      enabled: false,
      baseUrl: "https://api.keenable.ai",
      keys: [],
      strategy: "round_robin",
    },
    searxng: { enabled: false, baseUrl: "http://127.0.0.1:8080" },
    grok: {
      enabled: false,
      baseUrl: "",
      model: "grok-4.20-fast",
      keys: [],
      strategy: "round_robin",
    },
    github: { enabled: true, token: "" },
  };
}

function normalizeStrategy(value, fallback = "round_robin") {
  const strategy = typeof value === "string" ? value.trim() : "";
  return KEY_STRATEGIES.has(strategy) ? strategy : fallback;
}

function normalizeBoolean(value, fallback) {
  return typeof value === "boolean" ? value : fallback;
}

function normalizeText(value, fallback) {
  const text = typeof value === "string" ? value.trim() : "";
  return text || fallback;
}

function normalizeBaseUrl(value, fallback) {
  const text = typeof value === "string" ? value.trim().replace(/\/+$/, "") : "";
  return text || fallback;
}

function splitKeyText(text) {
  const keys = [];
  for (const part of text.split(/[,\n\r，]+/)) {
    const key = part.trim();
    if (key && !keys.includes(key)) keys.push(key);
  }
  return keys;
}

function normalizeKeys(value) {
  if (Array.isArray(value)) {
    const keys = [];
    for (const item of value) {
      if (typeof item !== "string") continue;
      for (const key of splitKeyText(item)) {
        if (!keys.includes(key)) keys.push(key);
      }
    }
    return keys;
  }
  return typeof value === "string" ? splitKeyText(value) : [];
}

export function normalizeOptions(raw) {
  if (isHostInput(raw)) return {};
  const defaults = defaultChannelOptions();
  const input = isPlainObject(raw) ? raw : {};
  const channelsInput = isPlainObject(input.channels) ? input.channels : {};
  const pick = (id) => (isPlainObject(channelsInput[id]) ? channelsInput[id] : {});
  const base = (id) => defaults[id];

  const exa = pick("exa");
  const tavily = pick("tavily");
  const firecrawl = pick("firecrawl");
  const tinyfish = pick("tinyfish");
  const keenable = pick("keenable");
  const searxng = pick("searxng");
  const grok = pick("grok");
  const github = pick("github");

  return {
    channels: {
      exa: {
        enabled: normalizeBoolean(exa.enabled, base("exa").enabled),
        baseUrl: normalizeBaseUrl(exa.baseUrl, base("exa").baseUrl),
        keys: normalizeKeys(exa.keys),
        strategy: normalizeStrategy(exa.strategy),
      },
      tavily: {
        enabled: normalizeBoolean(tavily.enabled, base("tavily").enabled),
        baseUrl: normalizeBaseUrl(tavily.baseUrl, base("tavily").baseUrl),
        keys: normalizeKeys(tavily.keys),
        strategy: normalizeStrategy(tavily.strategy),
        includeRawContent: normalizeBoolean(
          tavily.includeRawContent,
          base("tavily").includeRawContent,
        ),
      },
      firecrawl: {
        enabled: normalizeBoolean(firecrawl.enabled, base("firecrawl").enabled),
        baseUrl: normalizeBaseUrl(firecrawl.baseUrl, base("firecrawl").baseUrl),
        keys: normalizeKeys(firecrawl.keys),
        strategy: normalizeStrategy(firecrawl.strategy),
        scrapeContent: normalizeBoolean(
          firecrawl.scrapeContent,
          base("firecrawl").scrapeContent,
        ),
      },
      tinyfish: {
        enabled: normalizeBoolean(tinyfish.enabled, base("tinyfish").enabled),
        searchUrl: normalizeBaseUrl(tinyfish.searchUrl, base("tinyfish").searchUrl),
        fetchUrl: normalizeBaseUrl(tinyfish.fetchUrl, base("tinyfish").fetchUrl),
        keys: normalizeKeys(tinyfish.keys),
        strategy: normalizeStrategy(tinyfish.strategy),
      },
      keenable: {
        enabled: normalizeBoolean(keenable.enabled, base("keenable").enabled),
        baseUrl: normalizeBaseUrl(keenable.baseUrl, base("keenable").baseUrl),
        keys: normalizeKeys(keenable.keys),
        strategy: normalizeStrategy(keenable.strategy),
      },
      searxng: {
        enabled: normalizeBoolean(searxng.enabled, base("searxng").enabled),
        baseUrl: normalizeBaseUrl(searxng.baseUrl, base("searxng").baseUrl),
      },
      grok: {
        enabled: normalizeBoolean(grok.enabled, base("grok").enabled),
        baseUrl: normalizeBaseUrl(grok.baseUrl, base("grok").baseUrl),
        model: normalizeText(grok.model, base("grok").model),
        keys: normalizeKeys(grok.keys),
        strategy: normalizeStrategy(grok.strategy),
      },
      github: {
        enabled: normalizeBoolean(github.enabled, base("github").enabled),
        token: normalizeText(github.token, ""),
      },
    },
  };
}

// ---- key pool (ported from search-x keypool.rs) ------------------------------

// KeyPool keeps per-key health across calls: 401/403 disable a key, 429 cools
// down for 60s, 402/432 (quota exhausted) for an hour, and five consecutive
// transport/5xx failures cool down for five minutes. A success clears the
// failure counter and cooldown. Works with or without `new`.
export function KeyPool(keys, strategy, now = Date.now) {
  const list = (Array.isArray(keys) ? keys : []).filter(
    (key) => typeof key === "string" && key.length > 0,
  );
  const mode = normalizeStrategy(strategy);
  const clock = typeof now === "function" ? now : Date.now;
  const states = list.map((key) => ({
    key,
    disabled: false,
    cooldownUntil: 0,
    failures: 0,
  }));
  let cursor = 0;
  // Deterministic SplitMix-like 32-bit generator seeded from the clock so the
  // random strategy spreads evenly even when called rapidly in one tick.
  let rngState = ((Math.floor(Number(clock()) || 0) ^ 0x9e3779b9) >>> 0) || 1;
  const nextRandom = () => {
    rngState = (rngState + 0x9e3779b9) >>> 0;
    let value = rngState;
    value ^= value >>> 16;
    value = Math.imul(value, 0x85ebca6b) >>> 0;
    value ^= value >>> 13;
    value = Math.imul(value, 0xc2b2ae35) >>> 0;
    value ^= value >>> 16;
    return value >>> 0;
  };

  return {
    hasMultiple() {
      return states.length > 1;
    },
    next() {
      if (states.length === 0) return null;
      const nowMs = clock();
      const available = [];
      for (let index = 0; index < states.length; index += 1) {
        const state = states[index];
        if (!state.disabled && (state.cooldownUntil === 0 || state.cooldownUntil <= nowMs)) {
          available.push(index);
        }
      }
      if (available.length === 0) return null;
      let picked;
      if (mode === "failover") {
        picked = available[0];
      } else if (mode === "random") {
        picked = available[nextRandom() % available.length];
      } else {
        picked = available[cursor % available.length];
        cursor += 1;
      }
      return states[picked].key;
    },
    reportSuccess(key) {
      const state = states.find((item) => item.key === key);
      if (!state) return;
      state.failures = 0;
      state.cooldownUntil = 0;
    },
    reportFailure(key, status) {
      const state = states.find((item) => item.key === key);
      if (!state) return;
      if (status === 401 || status === 403) {
        state.disabled = true;
      } else if (status === 429) {
        state.cooldownUntil = clock() + 60_000;
      } else if (status === 402 || status === 432) {
        state.cooldownUntil = clock() + 3_600_000;
      } else {
        state.failures += 1;
        if (state.failures >= 5) {
          state.cooldownUntil = clock() + 300_000;
          state.failures = 0;
        }
      }
    },
  };
}

// ---- shared HTTP helpers -----------------------------------------------------

function channelError(channel, code, message, status) {
  const error = new Error(message);
  error.channel = channel;
  error.code = code;
  if (typeof status === "number") error.status = status;
  return error;
}

function transportError(channel, error) {
  const name = error && typeof error === "object" ? error.name : "";
  const aborted = name === "AbortError" || name === "TimeoutError";
  return channelError(
    channel,
    aborted ? "timed_out" : "transport",
    aborted ? "request timed out" : "request failed",
  );
}

// Never includes the request key or Authorization header.
function upstreamError(channel, status, body) {
  const code =
    status === 401 || status === 403
      ? "unauthorized"
      : status === 429 || status === 402 || status === 432
        ? "rate_limited"
        : "upstream";
  const snippet = typeof body === "string" ? body.slice(0, 200) : "";
  return channelError(channel, code, `upstream ${status}: ${snippet}`, status);
}

function isRetryableStatus(status) {
  return (
    status === 401
    || status === 403
    || status === 429
    || status === 402
    || status === 432
    || (status >= 500 && status <= 599)
  );
}

function normalizeLimit(count, max, fallback = 10) {
  const value = Number(count);
  if (!Number.isFinite(value) || value <= 0) return Math.min(fallback, max);
  return Math.max(1, Math.min(max, Math.trunc(value)));
}

function jsonRequest(method, headers, body) {
  return {
    method,
    headers: { "content-type": "application/json", ...headers },
    body: JSON.stringify(body),
  };
}

async function withKeyPool(channel, pool, ctx, send, options = {}) {
  const ignore403 = options.ignore403 === true;
  const maxAttempts = pool.hasMultiple() ? 2 : 1;
  const signal = ctx && ctx.abort ? ctx.abort : undefined;
  let lastError = null;

  for (let attempt = 0; attempt < maxAttempts; attempt += 1) {
    const key = pool.next();
    if (!key) {
      throw (
        lastError ||
        channelError(channel, "no_key", `no available API key for ${channel}`)
      );
    }
    let response;
    try {
      response = await send(key, signal);
    } catch (error) {
      pool.reportFailure(key, null);
      throw transportError(channel, error);
    }
    let text;
    try {
      text = await response.text();
    } catch (error) {
      pool.reportFailure(key, null);
      throw transportError(channel, error);
    }
    if (!response.ok) {
      const status = Number(response.status) || 0;
      const skipReport = ignore403 && status === 403;
      if (!skipReport) pool.reportFailure(key, status);
      const error = upstreamError(channel, status, text);
      if (!skipReport && attempt + 1 < maxAttempts && isRetryableStatus(status)) {
        lastError = error;
        continue;
      }
      throw error;
    }
    pool.reportSuccess(key);
    try {
      return text ? JSON.parse(text) : {};
    } catch {
      throw channelError(channel, "invalid_response", `${channel} returned invalid JSON`);
    }
  }
  throw lastError || channelError(channel, "timed_out", "request failed");
}

function stringField(row, key) {
  return row && typeof row[key] === "string" ? row[key] : "";
}

function recordRows(value, key) {
  const rows = value && value[key];
  return Array.isArray(rows) ? rows.filter(isPlainObject) : [];
}

// ---- Exa ---------------------------------------------------------------------

async function exaSearch(runtime, { query, count }, ctx) {
  const channel = "exa";
  const { options, pool } = runtime;
  const limit = normalizeLimit(count, 100);
  const body = {
    query: String(query ?? ""),
    numResults: limit,
    type: "auto",
    contents: { text: { maxCharacters: 3000 } },
  };
  const value = await withKeyPool(channel, pool, ctx, (key, signal) =>
    fetch(
      `${options.baseUrl}/search`,
      { ...jsonRequest("POST", { "x-api-key": key }, body), signal },
    ),
  );
  const results = [];
  for (const row of recordRows(value, "results")) {
    const url = stringField(row, "url");
    if (!url) continue;
    results.push({
      title: stringField(row, "title") || url,
      url,
      text: stringField(row, "text"),
      age: stringField(row, "publishedDate"),
    });
  }
  return results;
}

async function exaRead(runtime, { url }, ctx) {
  const channel = "exa";
  const { options, pool } = runtime;
  const value = await withKeyPool(channel, pool, ctx, (key, signal) =>
    fetch(
      `${options.baseUrl}/contents`,
      {
        ...jsonRequest("POST", { "x-api-key": key }, { urls: [url], text: { maxCharacters: 12000 } }),
        signal,
      },
    ),
  );
  for (const row of recordRows(value, "results")) {
    const pageUrl = stringField(row, "url");
    if (!pageUrl) continue;
    return {
      url: pageUrl,
      title: stringField(row, "title"),
      text: stringField(row, "text"),
    };
  }
  return { url, title: "", text: "" };
}

// ---- Tavily ------------------------------------------------------------------

async function tavilySearch(runtime, { query, count }, ctx) {
  const channel = "tavily";
  const { options, pool } = runtime;
  const body = {
    query: String(query ?? ""),
    search_depth: "basic",
    max_results: normalizeLimit(count, 20),
    include_raw_content: options.includeRawContent === true,
  };
  const value = await withKeyPool(channel, pool, ctx, (key, signal) =>
    fetch(`${options.baseUrl}/search`, {
      ...jsonRequest("POST", { Authorization: `Bearer ${key}` }, body),
      signal,
    }),
  );
  const results = [];
  for (const row of recordRows(value, "results")) {
    const url = stringField(row, "url");
    if (!url) continue;
    const rawContent = stringField(row, "raw_content");
    results.push({
      title: stringField(row, "title") || url,
      url,
      text: rawContent || stringField(row, "content"),
      age: stringField(row, "published_date"),
    });
  }
  return results;
}

async function tavilyRead(runtime, { url }, ctx) {
  const channel = "tavily";
  const { options, pool } = runtime;
  const value = await withKeyPool(channel, pool, ctx, (key, signal) =>
    fetch(`${options.baseUrl}/extract`, {
      ...jsonRequest("POST", { Authorization: `Bearer ${key}` }, { urls: [url] }),
      signal,
    }),
  );
  for (const row of recordRows(value, "results")) {
    const pageUrl = stringField(row, "url");
    if (!pageUrl) continue;
    return {
      url: pageUrl,
      title: stringField(row, "title"),
      text: stringField(row, "raw_content"),
    };
  }
  return { url, title: "", text: "" };
}

// ---- Firecrawl ---------------------------------------------------------------

async function firecrawlSearch(runtime, { query, count }, ctx) {
  const channel = "firecrawl";
  const { options, pool } = runtime;
  const body = {
    query: String(query ?? ""),
    limit: normalizeLimit(count, 100),
    sources: ["web"],
  };
  if (options.scrapeContent === true) {
    body.scrapeOptions = { formats: ["markdown"], onlyMainContent: true };
  }
  // A 403 usually means the target site or plan is restricted, not that the
  // key is invalid: never disable the key and never retry with another one.
  const value = await withKeyPool(
    channel,
    pool,
    ctx,
    (key, signal) =>
      fetch(`${options.baseUrl}/v2/search`, {
        ...jsonRequest("POST", { Authorization: `Bearer ${key}` }, body),
        signal,
      }),
    { ignore403: true },
  );
  const rows = Array.isArray(value?.data?.web)
    ? value.data.web.filter(isPlainObject)
    : recordRows(value, "data");
  const results = [];
  for (const row of rows) {
    const url = stringField(row, "url");
    if (!url) continue;
    results.push({
      title: stringField(row, "title") || url,
      url,
      text: stringField(row, "markdown") || stringField(row, "description"),
      age: stringField(row, "publishedDate"),
    });
  }
  return results;
}

async function firecrawlRead(runtime, { url }, ctx) {
  const channel = "firecrawl";
  const { options, pool } = runtime;
  const value = await withKeyPool(
    channel,
    pool,
    ctx,
    (key, signal) =>
      fetch(`${options.baseUrl}/v2/scrape`, {
        ...jsonRequest(
          "POST",
          { Authorization: `Bearer ${key}` },
          { url, formats: ["markdown"], onlyMainContent: true },
        ),
        signal,
      }),
    { ignore403: true },
  );
  return {
    url,
    title: stringField(value?.data?.metadata, "title"),
    text: stringField(value?.data, "markdown"),
  };
}

// ---- TinyFish ----------------------------------------------------------------

async function tinyfishSearch(runtime, { query, count }, ctx) {
  const channel = "tinyfish";
  const { options, pool } = runtime;
  const limit = normalizeLimit(count, 100);
  const separator = options.searchUrl.includes("?") ? "&" : "?";
  const url = `${options.searchUrl}${separator}query=${encodeURIComponent(String(query ?? ""))}`;
  const value = await withKeyPool(channel, pool, ctx, (key, signal) =>
    fetch(url, { method: "GET", headers: { "X-API-Key": key }, signal }),
  );
  const results = [];
  for (const row of recordRows(value, "results").slice(0, limit)) {
    const pageUrl = stringField(row, "url");
    if (!pageUrl) continue;
    results.push({
      title: stringField(row, "title") || pageUrl,
      url: pageUrl,
      text: stringField(row, "snippet"),
      age: stringField(row, "published_date"),
    });
  }
  return results;
}

async function tinyfishRead(runtime, { url }, ctx) {
  const channel = "tinyfish";
  const { options, pool } = runtime;
  const value = await withKeyPool(channel, pool, ctx, (key, signal) =>
    fetch(options.fetchUrl, {
      ...jsonRequest("POST", { "X-API-Key": key }, { urls: [url], format: "markdown" }),
      signal,
    }),
  );
  const rows = Array.isArray(value) ? value.filter(isPlainObject) : recordRows(value, "results");
  for (const row of rows) {
    const pageUrl = stringField(row, "url") || stringField(row, "final_url");
    if (!pageUrl) continue;
    return {
      url: pageUrl,
      title: stringField(row, "title"),
      text: stringField(row, "text"),
    };
  }
  return { url, title: "", text: "" };
}

// ---- Keenable ----------------------------------------------------------------

async function keenableSearch(runtime, { query, count }, ctx) {
  const channel = "keenable";
  const { options, pool } = runtime;
  const limit = normalizeLimit(count, 50, 10);
  const body = {
    query: String(query ?? ""),
    max_results: limit,
    mode: "pro",
    snippet_max_length: 3000,
    disable_cards: true,
  };
  const value = await withKeyPool(channel, pool, ctx, (key, signal) =>
    fetch(`${options.baseUrl}/v1/search`, {
      ...jsonRequest("POST", { "X-API-Key": key }, body),
      signal,
    }),
  );
  const results = [];
  for (const row of recordRows(value, "results")) {
    const url = stringField(row, "url");
    if (!url) continue;
    results.push({
      title: stringField(row, "title") || url,
      url,
      text: stringField(row, "snippet"),
      age: stringField(row, "published_at"),
    });
  }
  return results;
}

async function keenableRead(runtime, { url }, ctx) {
  const channel = "keenable";
  const { options, pool } = runtime;
  // Target sites behind anti-bot protection return 403 target_blocked, which
  // is a page-level failure rather than a bad key: never disable the key.
  const value = await withKeyPool(
    channel,
    pool,
    ctx,
    (key, signal) =>
      fetch(`${options.baseUrl}/v1/fetch`, {
        ...jsonRequest("POST", { "X-API-Key": key }, { urls: [url] }),
        signal,
      }),
    { ignore403: true },
  );
  const row = recordRows(value, "results")[0];
  if (row && !row.error && (!row.status || row.status === "ok")) {
    const content = stringField(row, "content");
    if (content.trim() !== "") {
      return {
        url: stringField(row, "url") || url,
        title: stringField(row, "title"),
        text: content,
      };
    }
  }
  const errObj = isPlainObject(row?.error) ? row.error : null;
  const code = stringField(errObj, "code") || stringField(row, "status") || "fetch_failed";
  const message =
    stringField(errObj, "message") ||
    stringField(errObj, "error") ||
    `Keenable fetch failed (${code})`;
  // Page-level failure: no numeric status, so host.js won't treat it as a key rejection.
  throw channelError(channel, code, message);
}

// ---- SearXNG -----------------------------------------------------------------

async function searxngSearch(options, { query, count }, ctx) {
  const channel = "searxng";
  const limit = normalizeLimit(count, 100);
  const url = `${options.baseUrl}/search?q=${encodeURIComponent(String(query ?? ""))}&format=json`;
  const signal = ctx && ctx.abort ? ctx.abort : undefined;
  let response;
  try {
    response = await fetch(url, {
      method: "GET",
      headers: { Accept: "application/json" },
      signal,
    });
  } catch (error) {
    throw transportError(channel, error);
  }
  let text;
  try {
    text = await response.text();
  } catch (error) {
    throw transportError(channel, error);
  }
  if (!response.ok) throw upstreamError(channel, response.status, text);
  let value;
  try {
    value = text ? JSON.parse(text) : {};
  } catch {
    throw channelError(channel, "invalid_response", "SearXNG returned invalid JSON");
  }
  const results = [];
  for (const row of recordRows(value, "results").slice(0, limit)) {
    const pageUrl = stringField(row, "url");
    if (!pageUrl) continue;
    results.push({
      title: stringField(row, "title") || pageUrl,
      url: pageUrl,
      text: stringField(row, "content"),
      age: stringField(row, "publishedDate"),
    });
  }
  return results;
}

// ---- Grok (OpenAI Responses compatible endpoint) -----------------------------

// Collects the synthesized answer plus every web_search_call source. The
// answer always comes first; every citation gets non-empty text.
export function parseGrokSources(value) {
  const results = [];
  const output = isPlainObject(value) && Array.isArray(value.output) ? value.output : null;
  if (!output) return results;

  const answerParts = [];
  for (const item of output) {
    if (!isPlainObject(item) || !Array.isArray(item.content)) continue;
    for (const part of item.content) {
      if (!isPlainObject(part) || typeof part.text !== "string") continue;
      const text = part.text.trim();
      if (text) answerParts.push(text);
    }
  }
  const answer = answerParts.join("\n");
  if (answer) {
    results.push({ title: "Grok 综合答案", url: "grok://answer", text: answer, age: "" });
  }

  for (const item of output) {
    if (!isPlainObject(item) || item.type !== "web_search_call") continue;
    const sources = isPlainObject(item.action) ? item.action.sources : null;
    if (!Array.isArray(sources)) continue;
    for (const source of sources) {
      if (!isPlainObject(source)) continue;
      const url = typeof source.url === "string" ? source.url : "";
      if (!url.trim()) continue;
      const trimmedTitle = typeof source.title === "string" ? source.title.trim() : "";
      const title = trimmedTitle || url;
      let snippet = "";
      for (const field of ["snippet", "description", "content", "text"]) {
        if (typeof source[field] === "string" && source[field].trim()) {
          snippet = source[field].trim();
          break;
        }
      }
      const age =
        typeof source.published_date === "string"
          ? source.published_date
          : typeof source.publishedDate === "string"
            ? source.publishedDate
            : "";
      results.push({ title, url, text: snippet || title, age });
    }
  }
  return results;
}

async function grokSearch(runtime, { query }, ctx) {
  const channel = "grok";
  const { options, pool } = runtime;
  const body = {
    model: options.model,
    input: [
      {
        role: "user",
        content: [{ type: "input_text", text: String(query ?? "") }],
      },
    ],
    tools: [{ type: "web_search" }],
  };
  const value = await withKeyPool(channel, pool, ctx, (key, signal) =>
    fetch(`${options.baseUrl}/responses`, {
      ...jsonRequest("POST", { Authorization: `Bearer ${key}` }, body),
      signal,
    }),
  );
  return parseGrokSources(value);
}

// ---- GitHub issue / PR / release reader --------------------------------------

const GITHUB_TEXT_ENCODER = new TextEncoder();

function utf8Length(value) {
  return GITHUB_TEXT_ENCODER.encode(value).length;
}

function validGithubIdentifier(value) {
  return (
    typeof value === "string" &&
    value.length > 0 &&
    value.length <= 100 &&
    value !== "." &&
    value !== ".." &&
    /^[A-Za-z0-9._-]+$/.test(value)
  );
}

function validGithubTag(value) {
  if (typeof value !== "string" || !value) return false;
  if (utf8Length(value) > 200) return false;
  if (value.includes("..")) return false;
  const lowered = value.toLowerCase();
  if (
    lowered.includes("%2e") ||
    lowered.includes("%0a") ||
    lowered.includes("%0d") ||
    lowered.includes("%5c")
  ) {
    return false;
  }
  return !/[\u0000-\u001f\u007f-\u009f?#]/.test(value);
}

function parseGithubNumber(value) {
  if (typeof value !== "string" || !/^[0-9]+$/.test(value)) return null;
  const digits = value.replace(/^0+/, "");
  if (!digits || digits.length > 16) return null;
  const number = Number(digits);
  if (!Number.isSafeInteger(number) || number <= 0) return null;
  return number;
}

// Matches only fixed github.com issue/PR/release URL shapes; the API host is
// always api.github.com, never caller-supplied.
export function parseGithubTarget(raw) {
  if (typeof raw !== "string") return null;
  let url;
  try {
    url = new URL(raw);
  } catch {
    return null;
  }
  if (url.protocol !== "https:" || url.hostname.toLowerCase() !== "github.com") return null;
  const segments = url.pathname.split("/").filter((segment) => segment !== "");
  if (segments.length < 4) return null;
  const owner = segments[0];
  const repo = segments[1];
  if (!validGithubIdentifier(owner) || !validGithubIdentifier(repo)) return null;
  const section = segments[2];
  if (section === "issues" && segments.length === 4) {
    const number = parseGithubNumber(segments[3]);
    if (number === null) return null;
    return { kind: "issue", owner, repo, number, isPr: false };
  }
  if (section === "pull" && segments.length === 4) {
    const number = parseGithubNumber(segments[3]);
    if (number === null) return null;
    return { kind: "issue", owner, repo, number, isPr: true };
  }
  if (section === "releases" && segments.length === 4 && segments[3] === "latest") {
    return { kind: "release", owner, repo, tag: null };
  }
  if (
    section === "releases" &&
    segments.length >= 5 &&
    segments[3] === "tag" &&
    segments.slice(4).every(validGithubTag)
  ) {
    const tag = segments.slice(4).join("/");
    if (utf8Length(tag) <= 200) return { kind: "release", owner, repo, tag };
  }
  return null;
}

function githubHeaders(token) {
  const headers = {
    "User-Agent": GITHUB_USER_AGENT,
    Accept: "application/vnd.github+json",
  };
  if (token) headers.Authorization = `Bearer ${token}`;
  return headers;
}

async function githubGetJson(apiUrl, options, signal, label) {
  let response;
  try {
    response = await fetch(apiUrl, { method: "GET", headers: githubHeaders(options.token), signal });
  } catch (error) {
    throw transportError("github", error);
  }
  let text;
  try {
    text = await response.text();
  } catch (error) {
    throw transportError("github", error);
  }
  if (!response.ok) throw upstreamError("github", response.status, text);
  try {
    return text ? JSON.parse(text) : {};
  } catch {
    throw channelError("github", "invalid_response", `GitHub ${label} returned invalid JSON`);
  }
}

function githubString(value, key) {
  return value && typeof value[key] === "string" ? value[key] : "";
}

function githubLogin(value, field) {
  const user = value && isPlainObject(value[field]) ? value[field] : null;
  return stringField(user, "login");
}

function parseGithubComments(value) {
  if (!Array.isArray(value)) return [];
  return value.filter(isPlainObject).map((row) => ({
    author: githubLogin(row, "user"),
    body: githubString(row, "body"),
    created_at: githubString(row, "created_at"),
  }));
}

// PR review summaries use submitted_at; empty review bodies carry no signal.
function parseGithubReviewBodies(value) {
  if (!Array.isArray(value)) return [];
  return value
    .filter(isPlainObject)
    .map((row) => ({
      author: githubLogin(row, "user"),
      body: githubString(row, "body"),
      created_at: githubString(row, "submitted_at"),
    }))
    .filter((comment) => comment.body.trim() !== "");
}

function githubIssueFromJson(value, comments, isPr) {
  const object = isPlainObject(value) ? value : {};
  const labels = Array.isArray(object.labels)
    ? object.labels
        .filter(isPlainObject)
        .map((label) => (typeof label.name === "string" ? label.name : null))
        .filter((name) => name !== null)
    : [];
  return {
    title: githubString(object, "title"),
    state: githubString(object, "state"),
    merged: typeof object.merged === "boolean" ? object.merged : null,
    author: githubLogin(object, "user"),
    body: githubString(object, "body"),
    labels,
    comments,
    total_issue_comments:
      typeof object.comments === "number" &&
      Number.isInteger(object.comments) &&
      object.comments >= 0
        ? object.comments
        : null,
    is_pr: isPr,
  };
}

function parseGithubRelease(value) {
  const object = isPlainObject(value) ? value : {};
  const tag = githubString(object, "tag_name");
  if (!tag) return null;
  return {
    tag,
    name: githubString(object, "name"),
    author: githubLogin(object, "author"),
    published_at: githubString(object, "published_at"),
    prerelease: object.prerelease === true,
    body: githubString(object, "body"),
  };
}

function renderGithubIssue(issue) {
  let out = `# ${issue.title}\n\n`;
  let mergedSuffix = "";
  if (issue.is_pr) {
    if (issue.merged === true) mergedSuffix = " (merged)";
    else if (issue.state === "closed") mergedSuffix = " (closed, not merged)";
  }
  out += `**State:** ${issue.state}${mergedSuffix}\n`;
  out += `**Author:** ${issue.author}\n`;
  if (issue.labels.length > 0) out += `**Labels:** ${issue.labels.join(", ")}\n`;
  out += `\n${issue.body}\n\n## Comments\n\n`;
  for (const comment of issue.comments.slice(0, MAX_GITHUB_COMMENTS)) {
    out += `### Comment by ${comment.author} (${comment.created_at})\n\n${comment.body}\n\n`;
  }
  if (issue.comments.length > MAX_GITHUB_COMMENTS) {
    const total = issue.total_issue_comments;
    const remaining =
      Number.isInteger(total) && total > MAX_GITHUB_COMMENTS ? total - MAX_GITHUB_COMMENTS : null;
    if (remaining !== null && !issue.is_pr) {
      out += `_还有 ${remaining} 条评论_\n`;
    } else {
      out += `_仅展示前 ${MAX_GITHUB_COMMENTS} 条评论，其余已折叠_\n`;
    }
  }
  return out;
}

function renderGithubRelease(release) {
  const title = release.name.trim() === "" ? release.tag : release.name;
  let out = `# ${title}\n\n`;
  const prerelease = release.prerelease ? " (prerelease)" : "";
  out += `**Tag:** ${release.tag}${prerelease}\n`;
  if (release.published_at !== "") out += `**Published:** ${release.published_at}\n`;
  out += `**Author:** ${release.author}\n`;
  out += `\n${release.body}\n`;
  return out;
}

async function fetchGithubIssueOrPr(target, options, signal) {
  const { owner, repo, number, isPr } = target;
  const commentsUrl = `${GITHUB_API}/repos/${owner}/${repo}/issues/${number}/comments?per_page=${MAX_GITHUB_COMMENTS + 1}`;
  if (isPr) {
    const mainUrl = `${GITHUB_API}/repos/${owner}/${repo}/pulls/${number}`;
    const reviewCommentsUrl = `${GITHUB_API}/repos/${owner}/${repo}/pulls/${number}/comments?per_page=${MAX_GITHUB_COMMENTS + 1}`;
    const reviewsUrl = `${GITHUB_API}/repos/${owner}/${repo}/pulls/${number}/reviews?per_page=${MAX_GITHUB_COMMENTS + 1}`;
    const [mainOutcome, conversationOutcome, reviewCommentsOutcome, reviewsOutcome] =
      await Promise.allSettled([
        githubGetJson(mainUrl, options, signal, "pull"),
        githubGetJson(commentsUrl, options, signal, "comments"),
        githubGetJson(reviewCommentsUrl, options, signal, "review comments"),
        githubGetJson(reviewsUrl, options, signal, "reviews"),
      ]);
    if (mainOutcome.status === "rejected") throw mainOutcome.reason;
    const comments = [];
    if (conversationOutcome.status === "fulfilled") {
      comments.push(...parseGithubComments(conversationOutcome.value));
    }
    // Review comments and reviews are supplementary: failures degrade to none.
    if (reviewCommentsOutcome.status === "fulfilled") {
      comments.push(...parseGithubComments(reviewCommentsOutcome.value));
    }
    if (reviewsOutcome.status === "fulfilled") {
      comments.push(...parseGithubReviewBodies(reviewsOutcome.value));
    }
    comments.sort((left, right) =>
      left.created_at < right.created_at ? -1 : left.created_at > right.created_at ? 1 : 0,
    );
    return githubIssueFromJson(mainOutcome.value, comments, true);
  }
  const mainUrl = `${GITHUB_API}/repos/${owner}/${repo}/issues/${number}`;
  const [mainOutcome, conversationOutcome] = await Promise.allSettled([
    githubGetJson(mainUrl, options, signal, "issue"),
    githubGetJson(commentsUrl, options, signal, "comments"),
  ]);
  if (mainOutcome.status === "rejected") throw mainOutcome.reason;
  const comments =
    conversationOutcome.status === "fulfilled"
      ? parseGithubComments(conversationOutcome.value)
      : [];
  return githubIssueFromJson(mainOutcome.value, comments, false);
}

async function fetchGithubRelease(target, options, signal) {
  const { owner, repo, tag } = target;
  const apiUrl =
    tag === null || tag === undefined
      ? `${GITHUB_API}/repos/${owner}/${repo}/releases/latest`
      : // Slashes in a tag stay a single encoded path segment.
        `${GITHUB_API}/repos/${owner}/${repo}/releases/tags/${tag.split("/").join("%2F")}`;
  const value = await githubGetJson(apiUrl, options, signal, "release");
  const release = parseGithubRelease(value);
  if (!release) {
    throw channelError("github", "invalid_response", "GitHub release response is missing tag_name");
  }
  return release;
}

async function githubRead(options, input, ctx) {
  const url = typeof input?.url === "string" ? input.url : "";
  const target = parseGithubTarget(url);
  if (!target) {
    // Prefix lets search_hub treat a non-GitHub URL as "not my job" and fall
    // through to the ordinary page-reading channels without an error.
    throw new Error("unsupported: not a GitHub issue/PR/release URL");
  }
  const signal = ctx && ctx.abort ? ctx.abort : undefined;
  if (target.kind === "issue") {
    const issue = await fetchGithubIssueOrPr(target, options, signal);
    return {
      url,
      title: issue.title === "" ? url : issue.title,
      text: renderGithubIssue(issue),
    };
  }
  const release = await fetchGithubRelease(target, options, signal);
  return {
    url,
    title: release.name.trim() === "" ? release.tag : release.name,
    text: renderGithubRelease(release),
  };
}

// ---- search hook assembly ----------------------------------------------------

// Builds the `{search: {...}}` hook map from the plugin's saved options. Only
// enabled channels with complete configuration are registered. Missing or
// empty options keep the defaults (anonymous GitHub reading); host.js calling
// this helper as a plugin function passes its host input and gets an inert
// `{}`.
export function createSearchHandlers(rawOptions) {
  if (isHostInput(rawOptions)) return {};
  if (rawOptions !== undefined && rawOptions !== null && !isPlainObject(rawOptions)) return {};
  if (
    isPlainObject(rawOptions) &&
    rawOptions.channels !== undefined &&
    !isPlainObject(rawOptions.channels)
  ) {
    return {};
  }
  const channels = normalizeOptions(rawOptions).channels;
  const search = {};
  // One key pool per channel per loaded plugin instance, so disable/cooldown
  // state survives across search requests as in search-x's long-lived process.
  const pooled = (id) => ({
    options: channels[id],
    pool: KeyPool(channels[id].keys, channels[id].strategy),
  });

  if (channels.exa.enabled && channels.exa.keys.length > 0) {
    const runtime = pooled("exa");
    search.exa = {
      name: "Exa",
      execute: (input, ctx) => exaSearch(runtime, input || {}, ctx),
      read: (input, ctx) => exaRead(runtime, input || {}, ctx),
    };
  }
  if (channels.tavily.enabled && channels.tavily.keys.length > 0) {
    const runtime = pooled("tavily");
    search.tavily = {
      name: "Tavily",
      execute: (input, ctx) => tavilySearch(runtime, input || {}, ctx),
      read: (input, ctx) => tavilyRead(runtime, input || {}, ctx),
    };
  }
  if (channels.firecrawl.enabled && channels.firecrawl.keys.length > 0) {
    const runtime = pooled("firecrawl");
    search.firecrawl = {
      name: "Firecrawl",
      execute: (input, ctx) => firecrawlSearch(runtime, input || {}, ctx),
      read: (input, ctx) => firecrawlRead(runtime, input || {}, ctx),
    };
  }
  if (channels.tinyfish.enabled && channels.tinyfish.keys.length > 0) {
    const runtime = pooled("tinyfish");
    search.tinyfish = {
      name: "TinyFish",
      execute: (input, ctx) => tinyfishSearch(runtime, input || {}, ctx),
      read: (input, ctx) => tinyfishRead(runtime, input || {}, ctx),
    };
  }
  if (channels.keenable.enabled && channels.keenable.keys.length > 0) {
    const runtime = pooled("keenable");
    search.keenable = {
      name: "Keenable",
      execute: (input, ctx) => keenableSearch(runtime, input || {}, ctx),
      read: (input, ctx) => keenableRead(runtime, input || {}, ctx),
    };
  }
  if (channels.searxng.enabled && channels.searxng.baseUrl) {
    const options = channels.searxng;
    search.searxng = {
      name: "SearXNG",
      keyOptional: true,
      url: true,
      defaultModes: ["full"],
      execute: (input, ctx) => searxngSearch(options, input || {}, ctx),
    };
  }
  if (channels.grok.enabled && channels.grok.baseUrl && channels.grok.keys.length > 0) {
    const runtime = pooled("grok");
    search.grok = {
      name: "Grok",
      url: true,
      defaultFallbackOnly: true,
      execute: (input, ctx) => grokSearch(runtime, input || {}, ctx),
    };
  }
  if (channels.github.enabled !== false) {
    search.github = {
      name: "GitHub",
      keyOptional: true,
      readPriority: true,
      read: (input, ctx) => githubRead(channels.github, input || {}, ctx),
    };
  }
  return search;
}

export default async function searchXPlugin(_input, rawOptions) {
  return { search: createSearchHandlers(rawOptions) };
}
