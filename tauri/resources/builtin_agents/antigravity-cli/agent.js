// Official AI Toolbox agent package for Google Antigravity CLI (`agy`).
//
// The desktop app and the CLI share `~/.gemini/config/config.json` (gateway
// routing) and the Gemini global rules files under `~/.gemini`; provider rows,
// takeover state, prompt presets and official accounts therefore use the same
// scopes as the `antigravity_app` plugin, so either page edits one data set.
//
// `agy` has no custom-provider path of its own: the CLI reaches the local
// gateway only through the shared desktop configuration. Applying a provider
// patches `main` exactly like the desktop plugin; `cli_settings` is declared so
// the preview/backup view stays complete, but it is never rewritten.

export const agent = {
  id: "antigravity_cli",
  name: {
    zh: "Antigravity CLI",
    en: "Antigravity CLI",
  },
  icon: "antigravity",
  description: {
    zh: "Antigravity CLI 与 Antigravity 共享供应商、官方账号与全局提示词（与官方配置共享逻辑保持一致），任意一端修改或调整排序均会同步生效。",
    en: "Antigravity CLI and Antigravity share providers, official accounts, and global prompts (matching the official shared configuration), so edits and sorting changes on either side take effect on both.",
  },
  version: "1.0.0",
  storage: {
    kind: "rootDir",
    rootDir: "~/.gemini/antigravity-cli",
    rootDirEnv: "ANTIGRAVITY_CLI_HOME",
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
    // `agy` keeps its conversation store under its own root, and the shared
    // `antigravity` session tool already parses it.
    sessionTool: "antigravity",
    previewConfig: true,
    commonConfig: true,
    prompt: true,
    officialAccounts: {
      mode: "managed",
      tool: "antigravity",
      conflictWithGateway: true,
    },
    providerList: {
      batchTest: true,
      dragSort: true,
    },
    models: {
      management: "full",
    },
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
      id: "cli_settings",
      path: "~/.gemini/antigravity-cli/settings.json",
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
    {
      id: "shared_desktop_config",
      kind: "file",
      path: "~/.gemini/config/config.json",
    },
    {
      id: "antigravity_app",
      kind: "file",
      path: "~/.gemini/antigravity/conversation_summaries.db",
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
  ],
  library: {
    // The Gemini global rules files, shared with the desktop app. `agy` layers
    // every one of these paths; the first is the default preset target.
    instructions: "~/.gemini/config/GEMINI.md",
    instructionTargets: [
      "~/.gemini/config/GEMINI.md",
      "~/.gemini/config/AGENTS.md",
      "~/.gemini/GEMINI.md",
      "~/.gemini/AGENTS.md",
    ],
    extraRuleGlobs: ["~/.gemini/config/rules/*.md"],
    skills: "~/.gemini/antigravity-cli/skills",
    skillsForceCopy: true,
    mcp: "~/.gemini/config/mcp_config.json",
    mcpFormat: "json",
    mcpField: "mcpServers",
    detectDir: "~/.gemini/antigravity-cli",
  },
};

// Same shape as the desktop plugin: `gateway.url` is the root the CLI appends
// `/v1/...` to, and `models.listSource` uses the versioned base.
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
    delete: ["models.list"],
  };
}

// Only the shared `main` file is rewritten; the desktop app reads the same
// file, so applying from either page takes effect for both.
export function projectGateway({ gateway, model, models }) {
  const defaultModelId = resolveGatewayDefaultModelId(models, model);
  return {
    files: {
      main: gatewayPatch(gateway, defaultModelId),
    },
  };
}

export const connect = projectGateway;

// `gateway.url` is the root the CLI appends `/v1/...` to. Normalize an
// OpenAI-compatible provider base:
// `https://api.example.com/v1/chat/completions` -> `https://api.example.com`.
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
// of a remote catalog and silently drops the rest, including the model the CLI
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
// suffix back into the base model plus `reasoning_effort`. The app only
// recognizes the fixed `Low/Medium/High/XHigh/Max` labels.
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
// produces. An empty catalog falls back to the selected model.
function inlineModelList(models, model) {
  const source = models && models.length ? models : [{ id: model, name: model }];
  return fitAntigravityModels(source.map(normalizeAntigravityModel), model);
}

// Direct mode: `agy` reads the shared desktop config, so this writes the same
// `main` file as the desktop package. `provider.apiKey` is only supplied to
// built-in packages.
export function projectDirect({ provider, model, models }) {
  return {
    files: {
      main: {
        set: {
          "gateway.enabled": true,
          "gateway.url": directGatewayUrl(provider && provider.baseUrl),
          "gateway.apiKey": (provider && provider.apiKey) || "",
          "gateway.wireProtocol": "openai",
          "models.list": inlineModelList(models, model),
          "models.defaultModelId": model,
        },
        delete: ["models.listSource"],
      },
    },
  };
}

export function formatModels({ models, query, defaultModel }) {
  if (!query || query.format !== "antigravity") {
    return undefined;
  }
  return { list: gatewayAntigravityModelList(models, defaultModel) };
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
        zh: "Antigravity CLI 读取的网关配置与 Google 官方登录/官方模型不能同时使用。切换网关配置后请重新启动 agy。",
        en: "Antigravity CLI cannot use the gateway configuration and Google sign-in/official models at the same time. Restart agy after changing the gateway settings.",
      },
    },
  ];
  if (found.has("shared_desktop_config")) {
    notices.push({
      level: "info",
      code: "shared_desktop_config",
      title: {
        zh: "与 Antigravity 桌面版共用配置",
        en: "Shares configuration with the Antigravity desktop app",
      },
      message: {
        zh: "本页应用或取消应用会同时改写 Antigravity 桌面版读取的 ~/.gemini/config/config.json；两端的供应商、官方账号与全局提示词始终一致。",
        en: "Applying or unapplying here also rewrites ~/.gemini/config/config.json for the Antigravity desktop app; providers, official accounts and global prompts stay identical on both sides.",
      },
    });
  }
  if (found.has("google_login")) {
    notices.push({
      level: "warning",
      code: "google_login_conflict",
      title: {
        zh: "检测到 Google 登录凭据",
        en: "Google sign-in credentials detected",
      },
      message: {
        zh: "检测到 Google 登录状态。请退出 Google 账号后再使用网关模型。",
        en: "Google sign-in was detected. Sign out of the Google account before using gateway models.",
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
  if (found.has("antigravity_app")) {
    notices.push({
      level: "info",
      code: "app_sessions_available",
      title: {
        zh: "检测到 Antigravity 桌面版会话",
        en: "Antigravity desktop app sessions detected",
      },
      message: {
        zh: "Antigravity 桌面版的会话索引与本 CLI 的会话存储相互独立；本页只展示 agy 的会话。",
        en: "The desktop app's conversation index is separate from this CLI's session store; this page only lists agy sessions.",
      },
    });
  }
  return notices;
}