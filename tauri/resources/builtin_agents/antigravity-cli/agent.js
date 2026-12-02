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
    zh: "通过 AI Toolbox 网关使用 Google Antigravity CLI（agy），与 Antigravity 桌面版互通供应商、官方账号与全局提示词。",
    en: "Google Antigravity CLI (agy) through the AI Toolbox gateway, sharing providers, official accounts and global prompts with Antigravity desktop app.",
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
    mode: "gateway_only",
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
        "AGY_LLM_GATEWAY_URL",
        "AGY_LLM_GATEWAY_BASE_URL",
        "AGY_LLM_GATEWAY_KEY",
        "AGY_LLM_GATEWAY_API_KEY",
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
export function projectGateway({ gateway, model }) {
  return {
    files: {
      main: gatewayPatch(gateway, model),
    },
  };
}

export const connect = projectGateway;

export function formatModels({ models, query }) {
  if (!query || query.format !== "antigravity") {
    return undefined;
  }
  const list = (models || []).map((model) => ({
    modelId: model.id,
    displayName: model.name || model.id,
    maxTokens: model.maxTokens ?? 200000,
    maxOutputTokens: model.maxOutputTokens ?? 32000,
    supportsImages: model.supportsImages ?? false,
    supportsThinking: model.supportsThinking ?? false,
  }));
  return { list };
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