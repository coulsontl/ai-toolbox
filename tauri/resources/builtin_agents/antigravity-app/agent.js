// Official AI Toolbox agent package for the Antigravity desktop app.
//
// Antigravity 2.30+ reads `~/.gemini/config/config.json`; 2.15-2.29 read
// `~/.antigravity/settings.json`. Neither version reads the other file, so the
// host patches both; a file that does not exist is created and removed again on
// restore. This module is pure: it never reads or writes files.
//
// Official accounts reuse the native Antigravity account storage (OS credential
// store `gemini:antigravity`); `managed` mode is implemented by the host.

export const agent = {
  id: "antigravity_app",
  name: {
    zh: "Antigravity",
    en: "Antigravity",
  },
  icon: "antigravity",
  description: {
    zh: "⚠️ 当前版本正在开发中，请勿安装。\n\n通过 AI Toolbox 网关使用 Google Antigravity 桌面版。",
    en: "⚠️ This version is still under development. Do not install it.\n\nGoogle Antigravity desktop app through the AI Toolbox gateway.",
  },
  version: "1.0.0",
  capabilities: {
    docsUrl: "https://antigravity.google/docs/overview/",
    // No `sessionTool`: the App stores sessions under `~/.gemini/antigravity`
    // (`.pb` files plus `conversation_summaries.db`), while the shared session
    // manager's `antigravity` tool only parses the CLI store
    // (`~/.gemini/antigravity-cli`). They are different data sets and the
    // shared SessionManagerPanel has no App parser, so declaring one here would
    // show the CLI's sessions on the App page.
    previewConfig: true,
    // The common-config editor only touches the primary JSON file and hides
    // every field the gateway takeover owns.
    commonConfig: true,
    // Global prompt presets write `library.instructions` below. The native
    // Antigravity CLI reads the same shared rules file, so a preset applies to
    // both the desktop app and the CLI.
    prompt: true,
    officialAccounts: {
      // The host reuses the native Antigravity account storage; no credential
      // paths are declared here.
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
        "AGY_LLM_GATEWAY_URL",
        "AGY_LLM_GATEWAY_BASE_URL",
        "AGY_LLM_GATEWAY_KEY",
        "AGY_LLM_GATEWAY_API_KEY",
      ],
    },
    {
      id: "agy_cli",
      kind: "file",
      path: "~/.gemini/antigravity-cli/settings.json",
    },
  ],
  library: {
    // Shared global rules file: the native Antigravity CLI also reads this
    // path, so prompt presets and hand-written rules stay in one place.
    instructions: "~/.gemini/config/GEMINI.md",
    mcp: null,
    mcpFormat: null,
    skills: null,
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

export function connect({ gateway, model }) {
  return {
    files: {
      main: gatewayPatch(gateway, model),
      legacy: gatewayPatch(gateway, model),
    },
  };
}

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
        zh: "agy CLI 可能共用网关配置",
        en: "The agy CLI may share the gateway configuration",
      },
      message: {
        zh: "agy CLI 可能读取同一份网关配置，因此它的请求也会经过 AI Toolbox。",
        en: "The agy CLI may share this gateway configuration, so its requests are also routed through AI Toolbox.",
      },
    });
  }
  return notices;
}
