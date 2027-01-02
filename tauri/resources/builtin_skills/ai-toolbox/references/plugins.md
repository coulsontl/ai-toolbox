# 插件使用与开发手册

AI Toolbox 的插件体系兼容 [Magpie](https://github.com/magpie-community) 规范与 OpenCode v1 `auth` 插件格式。一个插件包可以只提供一种能力，也可以同时提供多种能力。安装时宿主会探测并持久化一份能力矩阵（`contributions`），其中本版本尚未消费的能力会明确列在 `unsupportedFeatures` 中，不会静默失效。

## 1. 插件类型

| 类型 | 声明位置 | 运行方式 | 典型用途 |
| --- | --- | --- | --- |
| Provider 渠道插件 | `magpie.providers` + `auth` hook（可选 `search` hook） | 按需启动 Bun 子进程 | 第三方订阅 / OAuth 渠道、多账号、额度、签到与账号卡片动作（`auth.action`）、模型发现、模型标签（`magpie.tag`）、流式转发；导出 `search` hook 时还提供网络搜索 / 读页源 |
| Gateway 中间件插件 | `magpie.middleware` | 网关进程内 `rquickjs` 沙箱 | 请求改写、模型重定向、系统提示词注入、受控请求头读写、SSE 帧改写、`onAccount` 账号过滤、用量观测；可导出网关路由策略 `strategies` |
| 隐私规则包 | `magpie.privacyRules` | 数据脱敏运行时的插件 launcher（`pf-serve` 协议，无权重、按需启动） | 为数据脱敏增加规则分类与占位符标签（如统一社会信用代码、车牌），在「Gateway → 设置 → 数据脱敏」按分类开关生效 |
| Gateway 异步钩子 | `magpie.hooks` 或 `*.hooks.{js,mjs,ts,mts}` | 按需 Bun 宿主内异步钩子 | `onRequest` / `onResponse` 观测与请求改写、`onSignIn` 登录失效通知、跨步骤诊断 |
| 自定义页面插件 | `magpie.page` / `magpie.pages` | 本机静态服务 + 沙箱 iframe | 数据看板、分享卡片、工具页、内嵌 Chat |
| 菜单动作 | `magpie.actions` | 宿主菜单 + 插件页面 Bridge | 从渠道/Agent 菜单打开插件页面并携带动作 |
| 内嵌面板 | `magpie.panels` | 宿主页面插槽 + 沙箱 iframe | 在渠道或设置页里嵌入轻量信息面板 |
| CLI Agent 插件（`magpie.agent`） | `magpie.agent`（包内入口 JS，或单文件 `*.agent.js` / `*.agent.mjs`） | 按需 `rquickjs` 只读沙箱，不依赖 Bun | 把 AI Toolbox 未原生接入的 CLI 接入供应商/模型/网关接管；声明 `sessions` 后还提供会话浏览与用量采集，并可与 `aiToolbox.readers` 组合 |
| 扩展插件（Extension，`kind: "extension"`） | `aiToolbox.tabs[]` + `aiToolbox.gatewayWidgets[]` + `aiToolbox.readers[]` + `aiToolbox.tray` + `aiToolbox.tasks[]` | Tab / 网关组件 / 托盘 / sandbox·event 任务：宿主进程内，不依赖 Bun；host 任务按需启动 Bun；Reader：短命 sidecar worker（`node` / `bun` / `binary`），单作业串行 | 自定义全屏顶栏工作台 Tab；网关首页自定义画布组件（`gatewayWidgets`，配合 `window.aiToolbox.gateway` 只读统计 Bridge 与筛选同步）；系统托盘快捷菜单（静态清单 + 运行时覆盖）；插件定时任务（`sandbox` / `event` / `host` 三种 runner）；私有 KV/文件、授权目录读写、只读 SQLite、域名白名单 HTTP、隔离原生子 Webview；只读枚举与读取 CLI 的本地会话转录、标签目录（覆盖内置 CLI 与声明了目录会话根的动态 `agent:<id>`） |
| 插件工具（MCP） | Provider 插件入口导出的 `tool` 钩子 | 按需 Bun 宿主 + 网关 MCP 服务端 | 把插件工具通过 Streamable HTTP MCP 提供给任意 Agent |
| 复合插件 | 上述任意组合 | 按需组合 | Provider + 页面、Provider + 中间件 + 工具等 |

纯页面、纯 panel、纯扩展插件（`aiToolbox.tabs` / `aiToolbox.gatewayWidgets` / `aiToolbox.tray` / `aiToolbox.tasks`，以及 `runtime` 为 `node` / `binary` 的 `aiToolbox.readers`）、只声明 `magpie.privacyRules` / 合法 `magpie.privacyModels` launcher 的包、`magpie.agent` CLI Agent 插件和只读 `rquickjs` 中间件不依赖 Bun。Provider 插件、异步 `magpie.hooks`、插件 `tool` 钩子与 `search` 搜索/读页源、`runtime: "bun"` 的 Reader，以及声明了 `service` 且包含宿主入口的页面才会按需启动 Bun；规则包 launcher 由数据脱敏运行时按需启动，不走 Bun。`aiToolbox.tasks` 中只有 `runner: "host"` 的任务会在到期或手动触发时按需调用 Bun；纯 `sandbox` / `event` 任务既不启动也不下载 Bun。

### 1.1 包清单识别与能力发现

宿主安装探测只解析 `package.json` 的 8 个顶层字段：`name`、`version`、`description`、`main`、`exports`、`keywords`、`magpie`、`aiToolbox`。其它 npm 字段不会进入插件清单（`dependencies` / `optionalDependencies` 仅在 Git 来源物化时用于决定是否执行 `bun install`；`type` 由 Bun 自身解析）。

| 清单声明 | 解析规则 |
| --- | --- |
| `main` / `exports` | 任一非空即视为带宿主入口（Bun 宿主按 §3.10 的入口解析顺序加载） |
| `magpie.providers` | 插件声明的 Provider ID 列表：字符串数组，或 `{ [providerId]: { risk?, localFolder? } }` 对象（元数据只在对象形态声明）。`risk`: `true` 或 ≤300 字符纯文本（连续空白折叠为单空格，含控制字符或 Unicode 格式字符时仍提示但不显示备注；超长截断为 299 字符 + `…`），安装写入 `providerRisks`，渠道详情与登录弹窗以 warning 提示展示；`localFolder`: 仅 `=== true` 生效，安装写入 `localFolderProviders`，该渠道只允许本机直连（见 §2.4）；其它值忽略。 |
| `magpie.middleware` / `magpie.gateway` | 字符串入口、`{ entry \| path }` 对象或 `true`（仅标记存在）；入口按 `magpie.middleware` → `magpie.gateway` → 包内自动发现的第一个文件 取第一个非空值。两者任一出现都算 `hasMiddleware` |
| `magpie.hooks` | 字符串入口、`{ entry \| path }` 对象或 `true`（自动发现第一个 `*.hooks.*`）；`magpie.hooks` 或包内 `*.hooks.*` 都算 `hasHooks` |
| `magpie.agent` | 包内入口 JS，或单文件 `*.agent.js` / `*.agent.mjs` |
| `magpie.page` / `magpie.pages` | 页面声明（`magpie.pages` 非空时优先于 `magpie.page`）；`file` 或 `entry` 指向插件目录内的 `.html` / `.htm` |
| `magpie.name` | 插件展示名；缺省回退 `package.json` 的 `name` |
| `magpie.summary` | 多语言摘要（`{ zh, en }`）；缺省回退 `description` 作为 `en` |
| `magpie.options` | 插件级配置对象，安装时写入 `record.options` 作为初值（见下）；`gatewayTimeoutMs` 在用户未保存开关值时作为 `magpie.hooks` 的默认单钩子超时（100–30000 ms，见 §4.5） |
| `magpie.privacyRules` / `magpie.privacyModels` | 见 §3.9 |
| `keywords` | 含 `magpie-page` 时，带宿主入口的页面包仍归类为 Page（否则带宿主入口的页面包归类为 Provider 或两者）；`pi-package` 用于识别 Pi 扩展包 |

**包内自动发现**：`find_file_with_suffix` 按文件名排序取第一个匹配文件；中间件后缀为 `.middleware.js` / `.middleware.mjs` / `.gateway.js` / `.gateway.mjs`，异步钩子后缀为 `.hooks.js` / `.hooks.mjs` / `.hooks.ts` / `.hooks.mts`。单文件插件（直接安装 `.js`/`.mjs`/`.ts`/`.mts` 文件）只接受上述中间件、hooks 或 `*.agent.js` / `*.agent.mjs` 后缀，其它后缀拒绝安装。

**插件级 options（`magpie.options`）**：`magpie.options` 是对象，安装时写入 `record.options` 作为初值。用 `aitoolbox plugin options <id>` 读取、`aitoolbox plugin options <id> --set '<JSON 对象>'` 整体替换（L1，`PUT /v1/plugins/:id/options`，body `{ options }`）；插件页面通过 `magpie.options.get()` / `magpie.options.set(obj)` 读写同一份数据（`set` 的 compact JSON ≤ 1 MiB）。Provider 插件函数第二参数 `pluginOptions` 就是这份 options（见 §3.10）；`input.magpie.option(provider, key)` / `input.magpie.options(provider)` 读的是 `auth.options` 声明的开关值（见 §3.2），两者不是同一份数据。

**页面 id 规则**：`magpie.page` 省略 `id` 时为 `default`；`magpie.pages[]` 省略 `id` 时取 `title` 的 slug（小写字母/数字/`-`，其它字符折成 `-`，去首尾 `-`，≤64 字符），`title` 为空取入口文件名去扩展名，再为空取 `page`；重复 id 自动追加 `-2` / `-3`…；`icon` 无法解析时只记录 warn 并忽略图标，不阻塞安装；`magpie.page` 的 `service` 仅在包带宿主入口时解析。

**Pi 扩展包**：满足以下任一条件的包按 Pi coding agent 扩展/包加载：`package.json` 含对象型 `pi` 字段、`keywords` 含 `pi-package`、`dependencies` / `peerDependencies` 含 `@earendil-works/pi-coding-agent`（或旧 scope `@mariozechner/pi-coding-agent`），或单文件入口 `import` 了 pi 包。Pi 扩展注册的 provider 会被转换为与 OpenCode 插件等价的 `auth` / `provider` / `loader` 钩子（登录态仍存 `plugin-auth.json`，OAuth 账号 `{ type: "oauth", refresh, access, expires, … }`、API Key `{ type: "api", key }`）；请求以 Anthropic Messages 进入上游、以 Anthropic 事件返回；扩展注册的其它能力（命令、工具、渲染器、事件处理器）不参与。`pi.js` 把 Anthropic `tool_result` 块转换为 Pi `toolResult` 时，`toolName` 按 `tool_use_id` 查对应工具名，找不到时回退 `"tool"`（不会让整条结果因缺名失败）。

## 2. 安装、市场与 CLI 接入

### 2.1 安装来源

在「插件中心 → 安装插件」中支持：

1. npm 包名：`@scope/pkg`、`@scope/pkg@1.2.3`、`my-plugin`
2. GitHub 仓库：`github:owner/repo`（未锁定，更新检查与后台自动更新会读取 `HEAD/package.json` 的 `version`）或 `github:owner/repo#branch`（带 `#ref` 视为锁定版本，检查跳过，仅显式单插件更新按原 spec 重装）
3. **Git 仓库与 Monorepo 子目录**：语法为 `#<ref>:<subdir>`，省略 ref 时写作 `#:<subdir>`。支持 `github:owner/repo#main:plugins/foo`、`owner/repo#:plugins/foo`、`gitlab:`、`bitbucket:`、`git+https://`、`git+http://`（明文传输仅限可信内网）、`git+ssh://`、`git://`，以及路径以 `.git` 结尾的自建 `http(s)://...git#ref:subdir`（自动归一化为 `git+http(s)://...`）。
   - 凭据边界：HTTP(S) 与 `git+http(s)://` 严禁在 URL 中嵌入用户名、密码或 Token（入口直接拒绝），请使用系统 git credential helper 或 SSH key；`git+ssh://` 允许 `user@` 但拒绝密码，非交互模式下默认校验 `known_hosts`（`BatchMode=yes`）。
   - 物化与依赖：通过系统 `git` 浅克隆后校验子目录边界与 symlink 安全（子目录内任何符号链接都会被拒绝），把子目录复制到 `<app_data>/plugins/git-plugins/<slug-hash>/`（不含 `.git`）。仅当 `package.json` 声明 `dependencies` / `optionalDependencies` 时执行 `bun install --ignore-scripts --production`（零依赖插件跳过 Bun）；不支持 `workspace:` 协议依赖。安装记录的 `sourceType` 为 `"git"`。
   - 更新检测：安装时写入 `.ai-toolbox-git.json` 记录 `commitSha`。检查更新通过 `git ls-remote` 对比远端 commit SHA：仅 7–64 位十六进制 commit SHA 视为 pinned 跳过；分支（如 `#main:subdir`）、标签与 `#:subdir` 默认分支支持检查更新与后台自动更新。显式单插件更新即使 commit 未变也会重新拉取并刷新源码。
   - 兼容说明：不带 `:subdir` 的旧 npm / GitHub 来源继续走原有 Bun workspace 路径，行为不变。
4. 本机插件目录：绝对路径或 `file://` URL。本机目录是原地引用，AI Toolbox 不复制、不删除源码。
5. 单文件中间件：`*.middleware.js`、`*.middleware.mjs`、`*.gateway.js`、`*.gateway.mjs`，在网关进程内 `rquickjs` 沙箱运行。
6. 单文件异步钩子：`*.hooks.js`、`*.hooks.mjs`、`*.hooks.ts`、`*.hooks.mts`，在 Bun 宿主内运行；后缀与中间件、`magpie.gateway` 绝不重叠。
7. 单文件 CLI Agent：`*.agent.js`、`*.agent.mjs`，在 `rquickjs` 只读沙箱运行（见 §7.5）。

插件包、dist 清单/tgz、市场 registry 与 Bun 归档都使用同一套下载策略：先请求官方直连地址，失败最多重试 3 次（间隔 500ms / 1.5s）；只有 HTTP 429/5xx 与 timeout / connect / request / body / decode 错误会重试，其它 4xx、非法 JSON、超大响应与完整性校验失败会立即结束该源的直连重试。直连最终失败且设置里配置了 `update_github_mirror` 时，改用镜像地址再试最多 2 次——即使直连返回的是非法 JSON，只要配置了镜像仍会按兜底尝试镜像一次。dist 响应会校验响应 host（固定官方 host 或配置镜像的 origin），dist tgz 必须通过 `sha512`，Bun 归档必须匹配编译期固定的 SHA-256；任何校验失败都不安装。日志与错误消息里的镜像 URL 会经 `redact_url_userinfo` 去掉 `user:pass@`，网络错误保留完整 source 链但不会包含可能带凭据的 URL。

GitHub 插件版本探测请求 `https://raw.githubusercontent.com/{owner}/{repo}/HEAD/package.json`（10 秒超时、响应上限 1 MiB），只接受非空 `version` 字符串；直连失败按上述同一策略重试（429/5xx 与 timeout/connect/request/body/decode），最终失败且配置了 `update_github_mirror` 时经 `apply_update_github_mirror` 走镜像兜底，日志与错误中的镜像 URL 同样脱敏。

### 2.2 多市场注册

「插件中心 → 插件市场 → 管理市场源」可以注册任意 HTTPS JSON 地址。市场格式与 Magpie 兼容：

```json
{
  "version": 1,
  "plugins": [
    {
      "package": "@your-org/provider-demo",
      "name": "Demo Provider",
      "kind": "provider",
      "icon": "openai",
      "providers": ["demo"],
      "summary": { "zh": "接入示例渠道", "en": "Connect the demo provider" }
    },
    {
      "package": "@your-org/page-demo",
      "name": "Demo Page",
      "kind": "page",
      "icon": "https://example.com/icon.svg",
      "community": true,
      "summary": { "zh": "示例页面插件", "en": "Demo page plugin" }
    }
  ]
}
```

- `kind` 支持 `provider`、`middleware`（含 `hooks` 别名）、`both`、`page`、`agent`、`extension`、`privacy` 与 `tools`；缺省按 `provider` 处理。`privacy`（隐私规则包 / 模型）归为扩展插件 `PluginKind::Extension`，`tools`（仅导出工具 / 宿主入口的包）归为 Provider 并保留 Bun 入口；扩展插件（自定义顶栏 Tab / 数据源读取器）使用 `extension`；旧的 `reader` 分类名不再识别。
- 多个市场源包含同一个 `package` 时会合并去重，并记录所有来源。
- 网络失败时回退到各市场源的本地缓存；内置 `magpie-community` 还有编译期离线兜底。
- 已启用市场源的缓存 TTL 为 6 小时：后台 pass 只刷新 `lastSyncedAt` 缺失/非法或超过 6 小时的源，没有到期源时不创建 HTTP 客户端、不发请求。刷新成功更新 `pluginCount` / `lastSyncedAt` 并清空 `lastError`，同时广播 `plugin-markets-updated` 事件（payload `{ "marketIds": [...] }`）；刷新失败保留旧缓存与原 `lastSyncedAt`（仅记录 `lastError`），同一源失败后 30 分钟内不再重试，成功后清除退避。手动刷新与首次拉取失败同样不会更新 `lastSyncedAt`。

### 2.3 渠道账号与 16 个 CLI

Provider 插件登录后，可以在「插件中心 → 渠道与账号 → 添加到 CLI」同步到以下 16 个 CLI：

Claude Code、Claude Desktop、Codex、Grok、Kimi、Gemini CLI、ZCode、WorkBuddy、CodeBuddy、OpenCode、OpenClaw、Pi、Oh My Pi、OMO Native、Hermes、DSH。

也可以在对应 CLI Tab 中点击「从插件导入」。Antigravity App/CLI 通过内置插件 Agent 页面管理，走动态 `agent:<id>` CLI target，不在上述静态 CLI 列表中。

账号能力包括：

- 浏览器 OAuth / Device Code、回调、API Key、从本地 CLI 文件导入登录。
- 额度查询、重置倒计时、每日签到。
- OAuth 后台自动续期；续期失败会标记账号，不会静默使用过期凭据。
- 多账号轮询、账号级 401 刷新、429 冷却与配额感知选号由网关负责，插件只需要提供账号级 `fetch` / 模型 / 用量能力。
- `auth.single: true` 表示渠道只允许一个账号；界面会禁用再次登录入口，避免创建第二个账号。
- `provider.models` 可以按账号返回不同模型列表（`accounts[].models`）；`Single` 策略下，“添加到 CLI”会按被固定账号的模型列表收窄。
- `auth.rotating: true` 表示 refresh token 是一次性的；宿主不会把该登录态复制到其他机器。

渠道级请求覆盖与转换选项（纯 Rust 网关侧，在请求进入 Bun 插件宿主之前生效，不改 `host.js`）：

- **存储**：`PluginSettings.provider_header_overrides`（`HashMap<provider_id, Vec<CustomHeaderOverride>>`）、`provider_body_overrides`（`HashMap<provider_id, Vec<CustomBodyOverride>>`）、`provider_transform_options`（`HashMap<provider_id, CustomTransformOptions>`），均为 `#[serde(default)]` 零迁移字段；通用 `save_plugin_settings` 无条件保留它们。由 `store::set_provider_overrides` / `store::set_provider_transform_options` 独占写入（归一化后为空则删除该 provider 键），`store::get_provider_request_overlays` 一次读取三项；`plugins_list_providers` 的每行通过 `attach_provider_settings` 合并 `headerOverrides` / `bodyOverrides` / `transformOptions`（缺省为 `[]` / `[]` / 全默认对象），不进入 60 秒原始列表缓存。命令 `plugins_set_provider_overrides` 与 `plugins_set_provider_transform_options` 写入后清空 Provider 列表缓存。Control API 响应边界上，`GET /v1/plugins/providers`（含 `refresh_models`）每行与 `GET` / `PUT /v1/plugins/settings` 的 `providerHeaderOverrides` 中，鉴权命名头（`Authorization`、`X-Api-Key`、`Cookie` 等由 `is_secret_header_name` 判定）的 `set` 值统一掩码为 `***`，非鉴权头保持明文；显式配置的认证头覆盖在运行时照常生效（不被拒绝或过滤），只是读取时脱敏，把 `***` 回写会被 400 拒绝。卸载插件时会清理该插件独占 Provider 的请求覆盖与转换选项，避免后续复用同一 provider id 时残留。
- **校验与归一化**：直接复用 `plugins/custom_channels.rs` 的 `normalize_header_overrides` / `normalize_body_overrides` / `normalize_transform_options`（与自定义渠道同一套语义）：header 行 trim、小写 `op`，仅保留 `set`（需 `name` + `value`）、`delete`（需 `name`）、`rename` / `copy`（需 `from` + `to`）；body 行 trim，只接受 `set` / `set_if_absent` / `delete` / `rename` / `copy` / `array_append` / `array_prepend` / `array_insert` / `array_remove`，缺少必需 `path` / `from` / `to` / `match.path` / `match.eq` 报错；transform 映射 trim 并丢弃空行，重复 `from`（大小写不敏感）报错。`CustomTransformOptions` 字段为 `forceArrayInstructions` / `forceArrayInputs` / `forceArrayStop` / `replaceDeveloperRoleWithSystem`（布尔）与 `reasoningEffortMapping`（`[{ from, to }]`）。
- **运行时生效**：对话请求在 `runtime/upstream.rs` 解析出插件端点后、`apply_custom_channel_body_overlays` 与 `build_upstream_headers_for_route` 之前合并覆盖到 `provider.meta`（`header_overrides` 非空时写入/合并 `custom_headers`；`body_overrides` 非空时写 `body_overrides`；`transform_options` 非空时写 `transform_options`，且 `reasoningEffortMapping` 非空时同时置 `preserve_reasoning_effort = Some(true)`）；之后照常经 `inject_custom_headers`、`apply_custom_channel_body_overlays`、`apply_custom_transform_options` 在 `send_via_plugin_host_with_account_check` 前生效，重试沿用同一份头与 body。非对话共享端点（`runtime/non_chat.rs` 的标准插件分支与 Gemini 生图分支）在宿主发送前对 JSON body 应用 `apply_custom_body_overrides`（multipart 跳过）、对 header 应用 `apply_header_overrides_to_vec`（大小写不敏感替换/删除/改名语义与自定义渠道一致）；视频任务创建分支只应用 header 覆盖。Provider 连通性测试（`plugins/provider_test.rs`）在 `build_probe_request` 之后、`send_via_plugin_host` 之前按 `transformOptions` → `bodyOverrides` → `headerOverrides` 顺序改写探针请求，`request_headers` / `request_body` 留痕反映改写后的内容。
- **CLI 接管合并顺序**：若插件渠道已被 CLI 接管且 provider 记录自带 `customHeaders`，渠道级 `headerOverrides` 作为基线排在前面，CLI provider 级 `customHeaders` 追加在后（后者覆盖同名头）；重复应用保持幂等（已以渠道级列表开头时不重复拼接）。读取覆盖失败时只 `log::warn!` 并降级为空覆盖，不阻断请求。
- **Control API / CLI**：`PUT /v1/plugins/providers/:provider/overrides`（L1，`plugin.provider.overrides`，body 仅 `headerOverrides` / `bodyOverrides`，至少一项，省略项保留已存值，`[]` 清空，header `value` 含 `***` 拒绝，响应中鉴权命名头值掩码为 `***`；审批通过后会重新读取已存覆盖再合并，避免弹窗期间对另一侧字段的并发修改被回滚）与 `PUT /v1/plugins/providers/:provider/transform-options`（L1，`plugin.provider.transform_options`，body 仅上述 5 个字段，映射项仅 `from` / `to`，空对象清空）；`GET /v1/plugins/providers` 每行与 `GET` / `PUT /v1/plugins/settings` 的 `providerHeaderOverrides` 同样对鉴权命名头的 `set` 值显示 `***`，显式认证头 override 仍在运行时透传生效；CLI 对应 `aitoolbox plugin provider-overrides <provider> (--json-body <path|-> | --clear)` 与 `aitoolbox plugin provider-transform-options <provider> (--json-body <path|-> | --clear)`。

### 2.4 外部客户端直连

不需要经过 CLI 接管，外部客户端也可以直接访问本机网关的插件路由：

```text
http://127.0.0.1:<gateway_port>/plugin/<provider_id>/v1
```

同时支持：

```text
/plugin/<provider_id>/v1/chat/completions
/plugin/<provider_id>/v1/responses
/plugin/<provider_id>/v1/messages
/plugin/<provider_id>/v1beta/...
```

网关会自动做跨协议转换，并使用该 Provider 账号的凭据与多账号轮询。

除对话协议外，**非对话接口以 `/plugin/model-router/...` 与 `/plugin/<channel_id>/...` 为主入口**：`/plugin/<provider_id>` 提供非对话能力路由（共享路径：`/v1/embeddings`、`/v1/rerank`、`/v1/systemone`、`/v1/decisions`、`/v1/images/generations`、`/v1/images/edits`、`/v1/audio/speech`、`/v1/audio/transcriptions`、`/v1/audio/translations`、`/v1/videos`，以及 Jina `/jina/v1/embeddings`、`/jina/v1/rerank`、Typesafe `/typesafe/v1/systemone`、Gemini `/v1beta/models/{model}:embedContent|batchEmbedContents`、豆包 Seedance `/doubao/v3/contents/generations/tasks`），`/plugin/model-router` 则按模型路由 target 分发同一批能力。它们不进入聊天转换器：创建/动作类端点只接受 `POST`，视频任务单条路径（`/v1/videos/{id}`、`/doubao/v3/contents/generations/tasks/{id}`）只接受 `GET`/`DELETE`，其它方法返回 405。**自定义渠道与插件渠道都支持这批非对话能力**：自定义渠道按配置的能力协议端点解析（同协议直通，Decisions ↔ System One 双向桥接，OpenAI Video ↔ Seedance 双向适配）；插件渠道按 Magpie 原生元数据开箱即用判定（模型 `serves` 优先，其次 `capabilities.output` / 名字推断；决策模型 `decides: true` 与 provider 配置 `decide: true`，见 §3.3；`@ai-sdk/google` 非 imagen 模型走 Gemini `generateContent` 生图/改图）。插件渠道找不到 provider 返回 404 `plugin_provider_not_found`，模型不具备对应能力返回 501 `unsupported_endpoint`（附可用能力），`decides` 但未声明 `decide` 返回 400 `invalid_request`；`/plugin/model-router` 可在自定义渠道与插件渠道 target 间混合 failover（无能力或 `decide` 缺失的 target 记录 skipped attempt 后继续）。视频任务记录存 SQLite `plugin_entity` 的 `video_task` kind，零迁移、7 天惰性清理；插件创建的任务会绑定实际服务的账号 `account_key`，后续查询/删除固定该账号（Single，不轮换）；非本密钥任务或跨渠道直连返回 404，密钥失去所属渠道权限返回 403。

**`localFolder` 本机直连门控**：清单 `magpie.providers.<id>.localFolder: true` 的渠道只服务本机直连请求。`is_direct_local_caller` 要求来源地址为本机回环（含 IPv4-mapped，或网关进程内 `peer_ip` 缺失）且没有任何非空转发头（`x-forwarded-for` / `x-real-ip` / `forwarded` / `cf-connecting-ip` / `true-client-ip`）；非直连调用方的单渠道对话、单渠道非对话与视频任务查询/删除返回 403 `local_folder_only`（message `This plugin channel runs a local folder on this computer and only allows direct local requests.`）；`/plugin/model-router` 对话与非对话路由会跳过该 target 并记录 `skipped_by_local_folder`（不冷却账号、不记健康失败），若整条路由只因此被跳过且无其它失败，返回 403 `local_folder_only`（message `This model route only offers local-folder channels, which only allow direct local requests.`）。

根路径 `/v1/*` 是 Magpie `<provider>/<model>` 兼容面（含非对话根路径与 `/v1/videos[/{id}]`，见 §5.10）；单端口部署时反代把 `/jina`、`/typesafe`、`/doubao`、`/v1beta` 前缀直通给网关路由使用。声明 `page.service` 的页面插件还可以使用 Magpie 兼容根路由（`/v1/models`、`/v1/chat/completions`、`/v1/responses`、`/v1/messages`、`/v1/magpie/quotas`、`/v1/magpie/route` 以及共享非对话根路径），详见 §5.10。该面只聚合插件渠道与自定义渠道，鉴权与远端访问规则与 `/plugin/*` 一致。全局模型路由设置 `rootCompatEnabled=true`（默认 `false`，见 §5.10 根路径兼容模式）时，短根路径 `/v1/*`、`/v1beta/*` 改由内置模型路由承接，`POST /mcp` 等同 `/mcp/plugins`。

### 2.5 API 密钥（网关鉴权）

「插件中心 → API 密钥」工作台管理外部客户端访问本机网关 `/plugin/<provider>` 路由时使用的密钥。它**默认关闭**：开关关闭时这些路由不校验任何密钥，保持历史行为；打开后，模型列表与推理请求必须携带该工作台生成的 `sk-atb-` 密钥，`GET`/`HEAD` 探活端点仍不校验密钥。

- 桌面端创建/轮换时立即展示，也可随时通过行内「查看 / 复制」重新读取完整密钥；列表与详情默认只显示 `sk-atb-••••••••<last4>` 掩码。Control API 与 `aitoolbox` CLI 无 reveal 端点且绝不返回明文。
- 每条密钥可单独启用/停用。验证开关关闭时，密钥状态显示为未激活，新增与启停开关不可用，但记录与用量仍可查看；单条密钥停用后不参与验证。验证开启时，需要鉴权的端点对缺失、未知或停用的密钥统一返回 401 `invalid_api_key`，不区分具体原因（避免枚举）。
- **非本机访问默认关闭**：网关只监听 `127.0.0.1`。打开「允许非本机访问」后监听切到 `0.0.0.0`（运行中的网关会热重启），关闭后切回回环。该开关**强绑定密钥验证**：验证关闭时不能打开（服务端在授权前拒绝）；反过来关闭验证时，后端会自动关闭非本机访问并把监听切回 `127.0.0.1`，避免开放无鉴权的 `/plugin/*` 模型列表与推理路由。
- **来源 IP 白名单分两层**：全局白名单作用于所有远程连接，单条密钥还可以有自己的 `allowedIps`；任一层为空表示不额外限制，**回环连接始终豁免**，白名单配置错误不会把本机锁在外面。非本机来源不在全局白名单或该密钥白名单内，返回 403 `api_key_ip_forbidden`。IP 支持单个地址与 CIDR，主机位会规范化为网络地址，非法值在授权前 400。
- **非本机路由隔离**：即使监听 `0.0.0.0`，非本机来源也只能访问 `/plugin/*` 路由（模型列表、推理与探活端点），且必须先开启密钥验证；验证关闭时返回 403 `remote_auth_required`。普通 provider 路由、WebSocket 升级等仍返回 403 `remote_route_forbidden`；`GET /health` 对任何来源都返回 200；插件工具 MCP 端点（`/mcp/plugins`、`/mcp/magpie/tools`）只接受回环连接，非本机来源返回 403 `loopback_only`。`/plugin/<provider>` 的 `GET`/`HEAD` 探活端点不校验密钥，但仍受全局 IP 白名单限制。控制面（`127.0.0.1` 的 Control API）不随网关监听地址变化。
- `allowedChannelIds` 限定密钥可调用的渠道；省略或空列表表示全部渠道。直连 `/plugin/<provider>/...` 的模型列表与推理路由（`GET`/`HEAD` 探活端点除外）调用未授权渠道返回 403 `api_key_channel_forbidden`。视频任务单条路径（`/v1/videos/{id}`、`/doubao/v3/contents/generations/tasks/{id}`）按创建任务的 API Key id 与所属渠道校验归属：其它密钥访问返回 404 `video_task_not_found`（不暴露任务是否存在），密钥仍归属该任务但已失去所属渠道权限时返回 403 `api_key_channel_forbidden`，单渠道直连访问其它渠道任务返回 404。内置模型路由（`/plugin/model-router`）同样按密钥过滤 target：当路由存在满足请求条件的启用 target、但最终没有可调用 target（例如全部 target 都被密钥的渠道限制排除）时返回 403 `api_key_channel_forbidden`；路由没有满足请求条件的 target 时返回 503 `model_router_no_matching_targets`，完全没有启用的 target 时返回 502 `model_router_targets_unavailable`。`GET /plugin/model-router/v1/models` 也只返回至少有一个启用且渠道可用的 target 在允许渠道内的路由。
- 每条密钥统计请求数、成功数、输入/输出/缓存读/缓存写 token 与费用，支持今日/近 7 天/近 30 天/全部窗口，并按模型与渠道拆分。数据来自网关请求明细与每日汇总，删除密钥不会删除历史用量。
- 「添加到 CLI」的 `link-cli` body 可选 `apiKeyId`：选择一条已启用的密钥后，所有 CLI 类型（直连型、网关接管型与动态 `agent:<id>`）都会写入该密钥的真实值；省略时沿用历史 `PLUGIN_API_KEY` 占位符。网关接管路径在验证开启（或服务端 fail-closed 的非本机访问）时按记录中的密钥执行鉴权、渠道范围、限流/总额度与用量归因，占位符（`ai-toolbox-plugin` / `plugin-managed` / `ai-toolbox-gateway`）保持历史免密钥放行；刷新模型保留已写入的真实密钥。验证开启时，桌面端只列出允许该渠道的已启用密钥（模型路由虚拟渠道除外）；直接用 `--json-body` 传 `apiKeyId` 时后端只校验密钥已启用、不校验渠道覆盖，因此不覆盖该渠道的密钥会在实际调用时 403 `api_key_channel_forbidden`。
- 对应 CLI 为 `aitoolbox plugin api-keys list|get|auth|network|create|update|enable|disable|rotate|delete|usage|limit-status|reset-rate-limit|ip-bans`：`network` 用 `--allow-remote true|false`、`--allow-ip <IP_OR_CIDR>`（可重复）与 `--clear-ips` 管理非本机访问和全局白名单；`create` / `update` 的 `--allow-ip` 管理单密钥白名单，`update` 的 `--clear-ips` 清空。验证开关、非本机访问/白名单、创建、更新、启停、重置限流计数、IP 封禁策略/手动封禁/解封/清空是 L1，轮换与删除是 L2。
- **密钥过期与模型白名单**（零迁移，`PluginApiKeyRecord` / `PluginApiKeyView` / Control API 新增 `expiresAt` 与 `allowedModels`）：`expiresAt` 为 UTC RFC3339 字符串（`normalize_expires_at` 校验并秒精度规范化），过期密钥在需要鉴权的任意入口返回 401 `api_key_expired`（`authOutcome=rejected_expired_key`、`apiKeyName` 快照，**不**计入 IP 暴力枚举失败）；`allowedModels` 是模型规则数组（trim、转小写、保序去重；以 `*` 结尾按前缀匹配，其余精确匹配；请求模型含 `/` 时完整串或首个 `/` 后的裸模型名任一命中即可，空数组表示不限制），不在白名单的直连 `/plugin/*`、根兼容 `/v1/*` `/v1beta/*`、Magpie 根推理/非对话、接管路由（model-router 与插件/自定义渠道候选）以及视频任务访问返回 403 `api_key_model_forbidden`（`authOutcome=rejected_model`，不扣配额/不占并发槽/不挂 `api_key_id`）；各模型目录（`/plugin/*/v1/models`、`/plugin/model-router/v1/models` 与 `/v1beta/models`、根兼容 `/v1/models` `/v1beta/models`、Magpie `/v1/models`、接管 `/openai/v1/models`）按该密钥白名单过滤条目。CLI 对应 `--expires-at <RFC3339>`、`--allowed-models <MODEL>`（可重复/逗号分隔），`update` 另有 `--clear-expires-at` 与 `--clear-allowed-models`。
- **按 IP 暴力枚举封禁与手动封禁**：封禁策略可配置且持久化（`GatewayBruteForceConfig` camelCase：`enabled`、`threshold`、`windowSecs`、`banMinutes`、`exemptLoopback`；默认启用、豁免回环，阈值 1..=10000 默认 100、窗口 10..=86400 秒默认 900、封禁 1..=43200 分钟默认 60）。默认策略下非回环来源在 15 分钟滑动窗口内认证失败超过 100 次（第 101 次）触发封禁 60 分钟；触发后 `IpBanEntry`（camelCase：`ip`、`source`、`scope`、`reason?`、`failureCount`、`bannedAt`、`expiresAt?`、`remainingSecs?`、`permanent`）带 `source=gateway_api_key`、`scope=gateway`。封禁期间鉴权入口（`/plugin/*`、接管路径、tools MCP、Magpie 根路由、服务端 fail-closed 网关预检与查余额接口）对非探活请求直接返回 429 `ip_temporarily_banned` + `Retry-After`（永久封禁不带）与 `{ error, message, retry_after_secs }`（`authOutcome=rejected_ip_banned`），首次触发写 `security.ip_brute_force_banned` 审计（`client_ip`、`outcome=blocked`、`detail={failureCount,banSecs,windowSecs}`）；回环地址默认永不计数/封禁，过期密钥 401 `api_key_expired` 不计数。管理端通过 Tauri/RPC 命令 `plugins_list_ip_bans`、`plugins_get_ip_ban_policy`、`plugins_save_ip_ban_policy`（校验越界返回明确错误、热更新策略并持久化，写 `security.ip_ban_policy_updated`，`target=gateway_api_key`）、`plugins_add_manual_ip_ban`（输入 `{ ip, durationMinutes?, reason? }`；`durationMinutes` 缺省、null 或 0 表示永久封禁；reason 去首尾空白、截断 200 字符、空值为 null；拒绝非法 IP 与回环地址；`source=manual`、`scope=gateway`，写 `security.ip_manual_banned`，`target=规范 IP`，`detail={durationMinutes,permanent,reason}`）、`plugins_unban_ip`（成功写 `security.ip_ban_removed`，`target=规范 IP`）、`plugins_clear_ip_bans`（`target=all`、`detail={count}`）查看/配置/手动封禁/解封/清空，变更后 emit `plugins-api-keys-changed`。策略与未过期封禁持久化在 SQLite `settings` 行 `gateway_ip_bans`（`PersistedGatewayIpBanState { config, bans }`），启动时由 `PluginManager::new` 加载，重启保留未过期封禁；普通单次 401 失败只在内存中计数，只有保存策略、触发封禁、手动封禁、解封与清空时才写库。应急变量 `AI_TOOLBOX_IP_BAN_DISABLE=1`（也接受 `true`/`yes`/`on`）会临时停用封禁拦截并停止自动封禁计数（列表/解封/清空仍可用），移除后恢复。Control API 提供 `GET/POST/DELETE /v1/plugins/api-keys/ip-bans` 与 `PUT /v1/plugins/api-keys/ip-bans/policy`（`ip-bans` 是集合固定子路径，不落入密钥 `:id`；`BAN`/`UNBAN` 用 JSON body 传 IP，规避 IPv6 冒号转义；所有写路由在 `approve_write` 前完成字段白名单、类型、IP/回环、互斥与范围校验，再调用上述命令）。对应 CLI 为 `aitoolbox plugin api-keys ip-bans list|policy|ban|unban|clear`：`policy` 支持 `--enabled` / `--threshold` / `--window-secs` / `--ban-minutes` / `--exempt-loopback` 或 `--json-body`；`ban <IP>` 默认 60 分钟，`--permanent` 发送 `durationMinutes: 0`（与 `--duration-minutes` 互斥），可选 `--reason`；`unban <IP>` 与 `clear` 使用同一 `DELETE` 端点；`--yes` 仅为非交互脚本接受，桌面审批仍会弹出。
- **经典 OpenAI 自助查余额接口**：网关本地提供 `GET`/`HEAD` 的 `/v1/dashboard/billing/subscription`、`/dashboard/billing/subscription`、`/plugin/model-router/v1/dashboard/billing/subscription` 与对应 `.../billing/usage`（忽略末尾 `/`；其它方法 405）。始终要求有效已配置 API Key（即使全局验证开关关闭；过期 401 `api_key_expired`，封禁 429，非回环受全局与单密钥 IP 白名单 403 约束），但不检查 `channelScope`、`allowedModels`、限流与配额；subscription 返回密钥额度上限（`maxTotalCostUsd`，未设 `100000000.0`）与 `accessUntil`（密钥过期 Unix 秒，未设 0），usage 支持 `start_date`/`end_date`（`YYYY-MM-DD`，本地整日，非法或逆序 400）并按明细+日汇总合并成本返回美分 `total_usage`（`cost_usd * 100` 保留 4 位小数）；这两类路由不写入请求日志/统计。
- **网关请求体上限可配**：`ProxyGatewaySettings.max_request_body_mb`（`maxRequestBodyMb`，默认 200，保存/加载 clamp 到 1..=512）；`AI_TOOLBOX_MAX_REQUEST_BODY_MB` 环境变量优先于设置并实时生效（`ProxyGatewayStatus.max_request_body_mb_env_override` 暴露覆盖值，`ProxyGatewayState::effective_max_request_body_bytes` 统一计算字节上限）。`runtime::handle_connection` 按生效上限同时约束 HTTP 入站读取与 `Content-Encoding` 解压，超限返回 413 `request_body_too_large`。

## 3. 编写 Provider 插件

最小可运行结构：

```text
my-provider-plugin/
├── package.json
└── index.js
```

`package.json`：

```json
{
  "name": "my-provider-plugin",
  "version": "0.1.0",
  "type": "module",
  "main": "index.js",
  "magpie": {
    "providers": ["my-provider"],
    "icon": "openai",
    "summary": {
      "zh": "接入 my-provider 的示例插件",
      "en": "Example plugin for my-provider"
    }
  }
}
```

`index.js`：

```js
export default async function plugin(input) {
  return {
    auth: {
      provider: "my-provider",

      // 每个账号请求前执行一次，返回 fetch 需要的连接信息。
      async loader(getAuth) {
        const auth = await getAuth();
        return {
          baseURL: "https://api.example.com/v1",
          apiKey: auth.key ?? auth.access,
          headers: { "x-client": "ai-toolbox" },
        };
      },

      methods: [
        { type: "api", label: "API Key" },
        {
          type: "oauth",
          label: "浏览器登录",
          authorize(inputs, { signal }) {
            return {
              url: "https://example.com/oauth/authorize?client_id=...",
              method: "code",
              instructions: "登录后把回调地址中的 code 粘贴回来。",
              async callback(code, { signal }) {
                // 这里用 code 换取 token。
                return {
                  type: "success",
                  access: "access-token",
                  refresh: "refresh-token",
                  expires: Date.now() + 3600_000,
                };
              },
            };
          },
        },
      ],

      // auth.options 会渲染为「渠道与账号」里的开关并持久化。
      options: [
        {
          key: "fast_mode",
          label: "Fast mode",
          description: "使用低延迟线路",
          default: false,
        },
      ],

      // 可选：额度查询。
      async usage(getAuth, provider) {
        const auth = await getAuth();
        return {
          plan: "Pro",
          windows: [
            {
              name: "Weekly",
              used: 42,
              resetsAt: "2026-12-01T00:00:00Z",
            },
          ],
        };
      },

      // 可选：每日签到。
      async checkin(getAuth, provider) {
        return { outcome: "claimed", credit: 10, message: "签到成功" };
      },
    },

    // Provider hook 负责模型发现。返回 id -> 模型 的对象。
    provider: {
      id: "my-provider",
      async models(models, ctx) {
        return {
          "example-model": {
            name: "Example Model",
            api: { npm: "@ai-sdk/openai-compatible" },
            limit: { context: 128000, output: 8192 },
            capabilities: {
              reasoning: true,
              tool_call: true,
              modalities: { input: ["text"], output: ["text"] },
            },
          },
        };
      },
    },
  };
}
```

要点：

- 插件函数签名为 `(input, pluginOptions)`：`input` 是 OpenCode 兼容对象（`client` / `project` / `directory` / `worktree` / `experimental_workspace` / `serverUrl` / `$` / `magpie`），`pluginOptions` 是插件级 `magpie.options`（见 §1.1）。完整说明、入口解析与 `config` / `chat.headers` 钩子见 §3.10。
- `auth.loader(getAuth, provider)` 返回的 `baseURL` / `apiKey` / `headers` / `fetch` 决定上游请求怎么发；`auth.refresh` / `refreshLead` / `keepAlive` 决定后台续期（见 §3.11）。
- `provider.models(models, ctx)` 返回模型表；`ctx = { auth, signal }`，`api.npm` 决定目标协议，回退约定与超时见 §3.3。
- `auth.methods` 的元素类型为 `api` 或 `oauth`。`api` 方法可以只用内置 Key 输入框；声明 `prompts` + `authorize` 时可以自己追问多个字段；`oauth` 的 `authorize` / `callback` / `save` 规则见 §3.11。
- `magpie.providers` 是插件声明的 provider ID 列表（也可为 `{ [id]: { risk?, localFolder? } }` 对象形态，见 §1.1）；`auth.provider` 是其中实际负责登录的 ID。
- `auth.usage` 的 `windows` 只返回真实额度窗口；窗口之间的视觉分隔（模型组竖线）由宿主按实际换行绘制，不要返回 `{ name: "│" }` 之类的伪窗口——它会污染额度快照，并在 `windows` 非空时挡住基于 `balance` 的耗尽判断。
- `windows[]` 的额度优先用结构化 `amount` / `limit` / `unit` 表达；`display` 是宿主无法格式化额度时的兜底文本，不是与结构化额度并排显示的补充文案。宿主已经有结构化额度时不会再显示 `display`，不要用 `display` 重复同一份数字。
- 不要手工修改 `plugin-auth.json`。凭据以 `0600` 权限保存在应用数据目录，日志会自动脱敏。
- 完整可运行的 Provider 示例（含 `prompts`、`authorize` / `callback`、`refresh`、`provider.models` 的 `ctx` 与 `fellBack`）见 §3.12。

### 3.1 `npm` 与协议映射

| 模型声明的 `npm` | 网关目标协议 |
| --- | --- |
| `@ai-sdk/anthropic`、`@ai-sdk/google-vertex/anthropic` | Anthropic Messages |
| `@ai-sdk/openai`、`@ai-sdk/azure` | OpenAI Responses |
| `@ai-sdk/openai-compatible`、`@ai-sdk/openrouter`、`@ai-sdk/deepseek`、`@ai-sdk/xai`、`@ai-sdk/github-copilot` | OpenAI Chat |
| `@ai-sdk/google`、`@ai-sdk/google-vertex` | Gemini Native |

模型级 `api.npm` 优先于 provider 默认 `npm`；模型级 `api.url` 优先于 provider 的 `api` 基址。`npm` 值可以用逗号、分号或空格分隔多个包，宿主取第一个非空项。非对话请求中，插件 provider 的 `base_url` 已是 API 根（如 `.../v1` 或 `.../v2`），网关会剥离非对话默认路径前导 `/v1` 后拼接（不再二次追加 `/v1`）；`@ai-sdk/google` 且模型名不含 `imagen` 的图像生成/编辑模型走 Gemini `models/{model}:generateContent`（仅支持非流式 JSON/multipart 生图/改图，返回 OpenAI Images JSON），其余非对话能力走同一 `base_url` 下的标准 OpenAI 兼容路径（`/embeddings`、`/rerank`、`/systemone`、`/images/generations`、`/images/edits`、`/videos`、`/audio/...`）。

### 3.2 `auth.options`

每个选项：

```js
{
  key: "fast_mode",          // ^[A-Za-z0-9_-]{1,40}$
  label: "Fast mode",        // 必填，≤60 字符
  description: "低延迟线路",  // 可选，≤300 字符
  default: false,            // 可选，仅 === true 视为默认开启
  confirm: "确认文案",        // 可选，≤300 字符
  labels: { "zh": "快速模式" },
  descriptions: { "zh": "使用低延迟线路" },
  confirms: { "zh": "确认文案" },
  filtersModels: true,       // 仅 === true 生效：开启时可能改变模型列表
  placement: "top",          // 仅 "top" 生效（画在账号下方、Routing 上方）；其它值或省略放在模型列表下方
}
```

约束（`host.js::optionsOf`）：最多 `MAX_OPTIONS = 16` 个；`key` 必须匹配 `^[A-Za-z0-9_-]{1,40}$`，重复 key 只保留第一个；缺少 `key` 或清洗后为空的 `label` 的条目被丢弃；`labels` / `descriptions` / `confirms` 是语言代码到文案的映射（语言代码 1–16 字符、最多 16 项，值分别截断到 60 / 300 / 300 字符，空值忽略）；`default` / `filtersModels` 只在严格等于 `true` 时保留；`placement` 只接受 `"top"`。选项以 Off/On 开关显示在渠道编辑器中，用户值持久化在 provider options 中。

插件通过 `input.magpie.option(providerId, key)` 读取用户值，`input.magpie.options(providerId)` 读取该 provider 全部选项的当前值（用户未设置时取声明的 `default`）。

### 3.3 模型、Provider 与账号保真字段

`provider.models(models, ctx)` 返回的每个模型除了 `name` / `limit` / `capabilities`，还可以声明以下字段；宿主会透传给网关与「添加到 CLI」链路：

```js
{
  "my-model": {
    name: "My Model",
    api: {
      npm: "@ai-sdk/openai-compatible",
      url: "https://api.example.com/v2", // 模型级基址，覆盖 provider 的 api
      id: "vendor-model-id",             // 厂商模型 id，当与 key 不同时使用
    },
    capabilities: {
      output: ["text"],                  // 声明输出类型；不声明视为可对话
      input: { text: true, image: true },
    },
    limit: { context: 128000, input: 128000, output: 8192 },
    maxContext: 200000,                  // 厂商提供的最长窗口（区别于 limit.context）
  },
}
```

**`provider.models(models, ctx)` 钩子契约**：

- `models` 是宿主已构建好的 provider 模型表副本（含默认与账号已有信息），钩子返回完整的新表；`ctx = { auth, signal }`，`auth` 是该账号凭据副本（到期时宿主已先续期），`signal` 在列表超时或调用方取消时中止。
- 回退约定：钩子尝试请求厂商却失败、把传入的 `models` 原样返回时，宿主判定为 fallback；钩子也可以返回一张自己构建的表并给它打上 `Symbol.for("magpie.fellBack")` 为 `true` 的标记来显式声明回退（宿主保留旧列表并报告 `fellBack` / `listError`）。抛错同样按 fallback 处理；抛错带 `signIn: "expired"` 时会把账号标记为失效，`signIn` 为 `kept` / `renewed` 时只记录事件。`strict` 模式（移动校验）下抛错直接失败。
- 模型列表超时 15 秒（`listMillis = 15000`）；超时后钩子迟到的结果不会被采用。
- 返回表中 `status === "deprecated"` 的模型会被过滤，不进入模型列表与账号模型 id 列表。

**模型元数据字段**（宿主透传到渠道列表、模型路由与「添加到 CLI」）：

| 字段 | 含义 | 宿主/网关行为 |
| --- | --- | --- |
| `name` | 模型显示名 | 必填 |
| `api.url` | 模型自己的 API 基址 | 优先于 provider 的 `api` 基址 |
| `api.id` | 厂商自己的模型 id | 与公开 `id` 不同时作为真正发往上游的模型 ID（用户显式模型映射优先）；缺省等于模型 key |
| `api.npm` | 模型使用的 AI SDK 包 | 优先于 provider 默认 npm，决定目标协议 |
| `serves` | 模型用途：`"embedding"` \| `"rerank"` | 宿主 trim + 小写归一化，只接受这两个值（其它值视为未声明）；声明后视为非对话模型：`model_supports_chat` 返回 false（不进入聊天 CLI 模型列表），连通性测试与非对话路由优先按 `serves` 判定（embedding/rerank 优先于 `outputs` 与名字推断，网关分别为 `model_supports_embedding` / `model_supports_rerank`） |
| `limit.context` / `limit.input` / `limit.output` | 上下文 / 输入 / 输出 token 上限 | `limit.input` 透传为 `input`，未声明为 0 |
| `maxContext` | 厂商提供的最长窗口（正整数） | 区别于 `limit.context`，透传为 `maxContext` |
| `capabilities.reasoning` | 推理模型 | 透传为 `reasoning` |
| `capabilities.tool_call` | 工具调用 | 归一化到 `capabilities.toolcall` |
| `capabilities.input.image` | 是否接受图片输入 | 透传 `image`，并用 `imageSaid` 标记是否显式声明 |
| `capabilities.input` / `capabilities.output` | 输入/输出模态（`modalities` 或 `{ text, image, audio, video, … }` 布尔对象） | 归一化为 `inputs` / `inputsSaid` / `outputs` / `outputsSaid`；非对话能力优先按声明判定（见下） |
| `capabilities.temperature` / `temperature` | 是否接受 temperature/top_p | `temperature` 透传为布尔（未声明不发送） |
| `capabilities.output` / `outputsSaid` | 模型输出类型 | 未声明时视为可对话；声明后必须包含 `text` 才会出现在聊天 CLI 的模型列表（除外：模型声明 `serves` 为 `embedding` / `rerank` 时视为非对话）。非对话能力优先按声明判定：`outputsSaid` 为真时含 `image` 可生图/改图、含 `video` 可生成视频、唯一输出为 `audio` 才是语音合成、纯检索模型声明空输出（`{ text: false }`）；`serves` 优先于 `outputs` 与名字推断；均未声明时才按模型名推断 |
| `decides`（模型级） | 模型是决策模型（回答 System One） | System One / Decisions 路由要求模型 `decides: true` 且 provider 配置 `decide: true`；模型标了而 provider 未声明时请求返回 400 `invalid_request` 并提示补 provider 的 `decide: true` |
| `searches` | 模型自己能联网搜索（纯文本提问） | 仅 `=== true` 透传为 `searches` |
| `searchTool` | 上游在该模型上支持客户端提供的搜索工具（Anthropic / Responses API） | 仅 `=== true` 透传为 `searchTool` |
| `tag` | 模型标签（同 `input.magpie.tag` 清洗规则，≤16 字符） | 透传为 `tag` |
| `former` | 旧模型 id 列表（声明 variants 前身） | 过滤空串与自身 id 后透传为 `former` |
| `also` | 厂商同时提供的其它 AI SDK 包（字符串数组） | 过滤空串后透传为 `also` |
| `variants` | 模型变体表 | 宿主只透传键名列表 `variants: string[]` |
| `cost` | 模型价格对象 | 原样透传 |
| `free` | 是否免费 | 仅 `=== true` 透传为 `free` |
| `rate` / `rateWas` | 每次请求消耗的额度倍率（数字或 `"x0.03"` / `"0.5×"` 形式） | 解析为正数透传，读不出或 ≤0 为 0 |
| `fast` | 请求 `service_tier=priority` 时是否走快速通道 | 仅 `=== true` 透传为 `fast` |
| `serviceTiers` | 厂商支持的 service tier（`["priority"]` 或 `[{ id }]`） | 去重后透传为 `serviceTiers` |
| `release_date` | 发布日期 | 透传为 `released` |
| `status` | 模型状态 | `"deprecated"` 的模型被过滤 |
| `accounts[].models` | 每个账号可用的模型 | `Single` 策略下按固定账号的列表收窄 |

**Provider 与账号字段**（`auth` 钩子与 provider 配置，不是模型字段）：

| 字段 | 含义 | 宿主/网关行为 |
| --- | --- | --- |
| `auth.single` | 渠道只允许一个账号 | 界面禁用再次登录 |
| `auth.keepAlive` / `auth.refreshLead` | 后台续期开关与提前量（ms，默认 5 分钟，上限 24 小时） | 宿主报告 `renews` / `renewLead`，后台调度按提前量续期；`keepAlive: false` 关闭后台续期（见 §3.11） |
| `auth.rotating` | refresh token 一次性 | 不跨机器复制登录态 |
| `auth.maxConcurrency` / `magpie.maxConcurrency` | 每个账号的并发请求数（正整数，≤1000） | 宿主报告 `maxConcurrency`；用户设置优先 |
| `auth.maxAccounts` / `magpie.maxAccounts` | 同时服务的账号数（正整数，≤1000） | 宿主报告 `maxAccounts`；用户设置优先 |
| `auth.icon` / `magpie.icon` | 渠道图标（`https://` 或 `data:image/`，≤ 1.5 MiB） | `auth.icon` 优先于 `magpie.icon`；`package.json` 相对图片路径由安装探测转 `data:` URL |
| `auth.import` / `auth.importFrom` / `auth.importFroms` | 从文件导入账号 | 见 §3.11 |
| `auth.cli` | 厂商 CLI 的检测与安装 | 见 §3.11 |
| `auth.calls` | 查询厂商侧在应用外产生的调用 | 见 §3.11 |
| `auth.usageCmdOnly` | 用量读取是否支持 `usageCmdOnly` | 宿主报告 `usageCmdOnly` |
| provider 配置 `decide: true` | 插件真实提供 `POST {baseURL}/systemone` | 写在 `config` 钩子返回的 provider 配置里（`cfg.provider[providerId].decide = true`） |
| provider 配置 `website` | 渠道官网 | 写在 `config` 钩子的 provider 配置里；宿主只保留绝对 `https://` 且带主机名的 URL（`websiteOf`），前端再校验无 userinfo 且 ≤2048 字符，渠道详情头部以「官网」外链展示（点击前用确认弹窗展示目标域名与链接，用户确认后才打开系统浏览器） |
| `auth.keysUrl` / provider 配置 `keysUrl` | 获取 API Key 的页面 | `auth` 钩子字段优先于 `config` 钩子的 provider 配置；仅保留绝对 `http(s)://`、有主机名、无 username/password 且 ≤2048 字符的 URL（`keysUrlOf`），登录弹窗在 API Key 输入框下方显示「获取密钥」按钮（同样先确认域名再打开） |
| `magpie.providers.<id>.risk` | 渠道风险提示（见 §1.1） | 安装记录 `providerRisks` → 渠道行 `risk: true` 与 `riskNote`；前端渠道详情抽屉与登录弹窗以 warning `InlineNotice` 展示（备注为空显示默认提示） |
| `magpie.providers.<id>.localFolder` | 渠道仅限本机直连（见 §2.4） | 安装记录 `localFolderProviders` → 渠道行 `localFolder: true`；非直连调用方访问返回 403 `local_folder_only`，model-router 跳过该 target |

`outputsSaid` 是宿主根据插件是否真的声明了 `capabilities.output` 生成的布尔值。**非对话模型不会静默消失**：它们在插件的模型列表里仍可见，只是不会进入聊天 CLI 的模型下拉。Provider 的 `decide: true` 写在插件配置钩子返回的 provider 配置里（`cfg.provider[providerId].decide = true`），表示插件真实提供 `POST {baseURL}/systemone`；模型级 `decides: true` 只声明这是一个决策模型。网关按照这两个字段做非对话能力判定，模型输出类型优先于名字推断；`@ai-sdk/google` 的图像模型按 Gemini `generateContent` 生图/改图，其余插件模型走标准 OpenAI 兼容非对话路径。插件请求由 Bun 宿主注入账号凭据，网关不向插件转发 API Key，仅转发 `Content-Type`、`Accept`、会话头与 caller 头。

### 3.4 代理、`caller` 与 `session` 透传

- 应用设置 `followAppProxy` 开启时，插件宿主的市场/npm 请求与 Provider 请求会走应用代理。当前实现只透传**自定义 HTTP/HTTPS 代理地址**；应用处于**系统代理**模式时 Bun 不会原生读取，等同直连。`providers` RPC 按 `{ proxies: { [providerId]: { [account]: proxyUrl } } }` 传入；`usage` / `checkin` / `check` / `keepSignedIn` 用单值 `proxy` 字段。插件内非 fetch 的请求（WebSocket、`node:https`、外部 CLI `--proxy` 等）可用 `input.magpie.proxy(url, opts?)` 取到同一套逐请求代理地址（见 §3.6）。
- 网关把调用方身份放进 `ctx.caller`：优先解析入站 `x-magpie-caller-agent` / `x-magpie-caller-name` / `x-magpie-caller-via`（逗号分隔、百分号解码）；没有这些头时合成 `{ agent, name, via: [] }`，`agent` 是 CLI key，`name` 是 route name。
- 插件 `fetch` 会从 `x-magpie-session`、`x-claude-code-session-id`、`x-session-id`、`session_id` 提取 `session`，传给 `chat.headers`；异步 `magpie.hooks` 的 `ctx.session` 使用同一组头。

### 3.5 账号级 401 / 429 与配额感知轮询

- `401` 且响应头 `x-magpie-sign-in: expired`：宿主已判定该账号凭据失效。网关冷却该账号 300 秒；`AutoRotate` 且有其它候选时切号。**不要**把它当成可恢复的缓存陈旧。
- 其它 `401`：网关调用宿主 `reload` RPC（只清该账号的 loader/auth 缓存），同账号重试一次；**绝不重启 Bun 宿主**，否则会中断所有在途请求。
- `429`：解析 `Retry-After`（十进制秒数或 HTTP-date，clamp 5–3600 秒；缺失回落 60 秒）冷却该账号；`AutoRotate` 最多切换 4 次，全部账号都在冷却时把 429 原样返回给客户端。
- 配额感知选号只看已持久化的账号 `quota`：`used` 是 0–100 的百分比，`limit` 是窗口额度数量（不是 `used` 的分母）；任一窗口 `used >= 100` 且未标 `aside: true`、`resetsAt` 未过，或没有窗口时 `balance <= 0`，就把该账号降权。所有账号都耗尽时仍回退全部候选，坏快照不会让账号彻底不可用。

### 3.6 模型标签、负载与自发请求用量（`input.magpie` 扩展）

Bun 宿主传给插件的 `input.magpie` 除了 `option(provider, key)` / `options(provider)` 外，还提供以下 Magpie 兼容能力位与函数：

| 成员 | 说明 |
| --- | --- |
| `magpie.tag(provider, tags)` | 运行时推送模型标签：`tags` 是 `{ [modelId]: string \| null }`。字符串按单行纯文本清洗（连续空白合并为单空格、去掉控制/格式字符（含 bidi 与零宽字符）、trim、最多 16 个字符，超出截断）；`""` 表示无标签；`null` 表示恢复模型在 `provider.models` 列表里声明的标签。每次发送模型标签的完整值（不与上次拼接），最多 1000 个模型/次，返回计入的模型数。标签可早于模型出现，模型列出后显示；在本次宿主运行期间持续生效，宿主停止/崩溃/重启后清空。模型路由与「渠道与账号」模型列表读取 `tag` 时优先用推送值（`model@suffix` 形式会回退查找基础模型的推送标签），未推送时保留列表声明值。 |
| `provider.models` 模型字段 `tag` / `maxContext` / `former` / `searchTool` | `tag`（同样清洗，≤16 字符）、`maxContext`（厂商提供的最长窗口，正整数，区别于 `limit.context`）、`former`（旧模型 id 列表，声明 variants 前身）、`searchTool`（布尔，表示该模型上游支持带搜索工具的请求）。宿主把 `tag` / `maxContext` / `former` / `searchTool` 透传给渠道列表与路由。 |
| `magpie.load(provider, loads)` | 上报各模型当前忙闲度：`loads` 是 `{ [modelId]: number \| null }`，`0` 起、可超过 100 表示排队（上限 10000），`null` 表示未知/清除；最多 1000 个模型/次，返回计入数。宿主校验并发出 `load` 事件；当前 AI Toolbox 仅记录事件日志，尚未把负载值用于列表徽标或自动选路。 |
| `magpie.usage(provider, call)` | 上报插件自行发出的供应商请求（例如缓存保活）：`call = { kind, model, input?, output?, cacheRead?, cacheWrite?, status?, ms?, error?, account? }`；`kind` 匹配 `^[a-z0-9_-]{1,40}$`，`model` 为 Magpie 传给插件的模型 id（≤200）；token 为非负数（上限 1e12，取整），`status` 取整上限 999，`error` 摘要 ≤500；`account` 须是该 provider 的账号 key，缺省用 `magpie.account(provider)` 或当前请求账号/首个账号。返回 `true`。宿主校验并发出 `usage` 事件；当前 AI Toolbox 仅记录事件日志，尚未写入用量账本。 |
| `magpie.account(provider)` | 在插件函数执行作用域内返回当前正在服务的该渠道账号 key（作用域外或 provider 不匹配时原样返回传入的 id），用于把 `magpie.usage` 关联到对应账号。 |
| `magpie.proxy(url, opts?)` | 返回“此刻在这里对 `url` 发起 fetch 会使用的代理 URL”，无代理返回 `""`（async；用于 WebSocket、`node:https`、SDK 连接池或 CLI `--proxy` 等不走宿主 fetch 的请求）。`url` 可为字符串 / `URL` / `Request`：缺 scheme 时补 `https://`，`ws:` → `http:`、`wss:` → `https:`、其它非 `http(s)` scheme → `https:`；缺 `url`（`null`/`undefined`）按用户网络外任意主机查询全局代理；给了 `url` 但解析不出主机名时抛 `TypeError("magpie.proxy: <url> is no address")`。`opts.redact === true` 时把代理 URL 中的凭据替换为 `//***@`，适合写日志。 |
| `magpie.notify(title, body, data?)` | 通过用户配置的桌面通知与启用渠道发送一条通知。需要插件在 `aiToolbox.permissions`（或 `magpie.permissions`）声明 `tasks:notify`，且插件已安装并启用（未声明权限、停用或未安装返回 403 `forbidden`）。Bun 宿主经本机回环内部通道 `POST /v1/magpie/notify`（携带进程内 `X-AI-Toolbox-Host-Token`，请求体 `{ pluginSpec, title, body, data? }`）调用，不经过插件代理与对外 fetch；`title` ≤120 字符、`body` ≤2000 字符、二者不能同时为空、`data` 必须是 JSON 对象且序列化 ≤32 KiB。返回 `{ sent, channels, errors }`（`sent` 表示至少一个渠道成功；`channels` 为成功渠道名；`errors` 为 `channel: error` 列表）；校验失败或宿主不可用时 Promise reject。该路由仅限本机回环，不写请求日志/统计。 |
| 能力位 | 宿主声明支持 Magpie 扩展能力的布尔值，恒为 `true`：`cardActions`（`auth.action` 卡片动作）、`askedOnlySearches` / `chatSearches`（搜索相关能力）、`checkinActionRequired`（签到 `action_required` 结果）。**不宣告 `searchCards`**：AI Toolbox 网关尚未解码顶层 `magpie_search` chunks，插件不要发送。插件可据此启用对应逻辑，兼容只实现旧版宿主接口的插件。 |

Provider 列表还会透传 `deferredTools`、`passthrough`、`usageCmdOnly`（`auth.usageCmdOnly`）等能力声明；`models[].tag`、`maxContext`、`former`、`searchTool` 与账号 `plan` 由宿主解析到渠道行/账号 DTO。

### 3.7 账号卡片动作（`auth.action`）

用量读取（`auth.usage` 返回值）可以声明账号卡片上的操作按钮：

```js
export default async function plugin() {
  return {
    auth: {
      provider: "my-provider",
      async usage(getAuth, provider) {
        return {
          plan: "Pro",
          windows: [{ name: "Daily", used: 20, limit: 100 }],
          actions: [
            { id: "renew", label: "续期", confirm: "确认现在续期？", labels: { zh: "续期", en: "Renew" }, confirms: { zh: "确认现在续期？" } },
          ],
        };
      },
      async action(getAuth, provider, { id, signal }) {
        // id 是 usage 最近一次声明的动作 id；返回给卡片展示的结果。
        return { message: "已续期", messages: { zh: "已续期" }, url: "https://example.com/account" };
      },
    },
  };
}
```

- 只有插件导出 `auth.action` 函数时 `usage().actions` 才会被保留；最多取前 4 个合法且去重（按 `id`）的条目：`id` 匹配 `^[a-z0-9_-]{1,40}$`，`label` 非空 trim 后最多 40 字符，`confirm` 最多 300 字符，`labels` / `confirms` 是语言代码到文案的 Map（语言代码 1–16 字符、最多 16 项，值分别截断到 40 / 300 字符）。
- 宿主记录每个账号最近一次用量读取声明的动作 id 集合；执行 `auth.action(getAuth, provider, { id, signal })` 时只接受该集合中的 id（宿主启动后若尚未读取过用量，会先重新读取一次；跨插件/账号不可混用）。插件返回 `{ message?, messages?, url? }`：`message` / `messages` 截断到 300 字符，`url` 仅接受 `https://` 地址；抛错即失败并展示错误信息。
- 前端在「渠道与账号」详情抽屉的账号卡片上渲染动作按钮，`confirm` 非空时先弹二次确认；桌面端通过 `plugins_run_account_action` 调用宿主 `action` RPC。
- 这是「用户点击才执行」的写操作：插件不得在 `usage` 里自动执行；所有副作用（续期、兑换等）必须在 `auth.action` 内按 `id` 执行，并自行处理幂等与失败提示。

### 3.8 用量与签到补充语义

`auth.usage(getAuth, provider, options?)` 与 `auth.checkin(getAuth, provider)`（Magpie 兼容扩展）：

- `options` 是可选对象，宿主按需传入 `signal`、`printOnly`（用户主动刷新/打印视图，不是自动读取）、`asked`（用户主动询问）、`usageCmdOnly`（该请求应通过厂商自己的用量命令读取；仅在插件声明 `auth.usageCmdOnly` 时渠道自动读取会跳过会触发命令的逻辑，或据此调整行为）。`plugins_account_usage_with_options` / `aitoolbox` 调用方可用这些开关；普通自动读取不传 flags（此时 `options` 为 `undefined`）。
- `usage()` 可以返回 `{ notRead: true }` 表示宿主/插件**暂时无法读取**额度（例如需要用户先执行动作或命令输出不可得）：这不是错误，不写入 `error`，不会覆盖已持久化的额度快照；`error` 字段同样不会被当作有效快照落盘（`usage_snapshot_has_meaningful_data` 跳过 `error` 与 `notRead`）。只有含真实内容（窗口/余额/plan/until 等）的结果才更新 `AccountMeta.quota`。
- `auth.usage` 返回字段（宿主归一化后的类型与语义）：

| 字段 | 类型 | 说明 |
| --- | --- | --- |
| `notRead` | `true` | 暂时无法读取；不写 `error`，不覆盖已有快照 |
| `kind` | `"subscription"` \| `"plan"` \| `"balance"` | 账号用量类型；其它值丢弃（不是 `magpie.usage` 的 `call.kind`） |
| `plan` | `string` | 套餐名 |
| `until` | ISO 时间或 epoch 毫秒（< 1e11 的数字按秒） | 套餐/周期到期时间；归一化为 ISO 字符串，读不出为空串 |
| `renew` | `"auto"` \| `"off"` | 是否自动续订；其它值归一为空串 |
| `balance` | `string` | 余额文本（如 `"12.50 USD"`）；仅用于展示与耗尽判断 |
| `error` | `string` | 读取失败原因；不写入额度快照 |
| `user` | `string` | 账号在服务侧的标识 |
| `signIn` | `"expired"` \| `"kept"` \| `"renewed"` | 本次读取对登录态的含义（与模型请求的 `X-Magpie-Sign-In` 同义）；缺省时，报错要求重新登录会标记账号、正常读取会清除标记 |
| `resets` | 对象或 `null` | 账号可用的限流重置次数：`{ count, until?, byWindow?, fiveHour?, weekly?, team?, each?: [{ id?, until?, window?: "fiveHour" \| "weekly" }] }`；`team` 表示团队套餐而非个人；`each` 是尚未使用的每次重置，无 `until` 表示永不过期；`id` ≤200 字符，超长丢弃 |
| `windows[]` | 数组 | 额度窗口；`name`、`used`（0–100 百分比，可超过 100；**未提供时归一为 `null`**，表示插件没说，不是 0%）、`resetsAt`（ISO）、`startsAt`（当前窗口开始时间，ISO；缺省/无效为空串）、`resetSecs`（取整 ≥0）、`display`（无法结构化时的兜底文本）、`amount` / `limit` / `unit`（结构化额度，≥0）、`span`（窗口时长秒数）、`model`（只在模型 id 含该词时计数）、`models` / `notModels`（计数模型 id 列表；裸 id 与 `id@size` 视为同一模型）、`family`（模型自有窗口所属家族，如 `"Gemini"`）、`pool`（共享同一额度的模型组，如 `"Gemini"` / `"Claude & GPT"`；组自身窗口无 `family`，各模型窗口带 `pool`）、`aside`（用尽不阻断账号）、`runsOutAt`（ISO，额度最早丢失时间，区别于窗口重置）、`runsOut`（届时丢失的数量）、`outlasts`、`credits`（用尽后仍可透支额度）、`free`、`balance`（预付费钱包剩余，无总量时只给 `balance` 不给 `used`；路由会优先选同单位余额最多的账号）、`balanceText`、`marker`（0–100 的标记位置） |
| `actions[]` | 数组 | 账号卡片动作，仅在插件导出 `auth.action` 时保留（见 §3.7） |

- `auth.checkin` 返回字段（宿主归一化后）：

| 字段 | 类型 | 说明 |
| --- | --- | --- |
| `outcome` | `"claimed"` \| `"done"` \| `"ineligible"` \| `"inactive"` \| `"captcha"` \| `"action_required"` \| `"failed"` | 必填；缺失或未知值归一为 `failed`，`message` 变为 `the plugin answered <值>: <message>` 或 `the plugin answered <值>` |
| `credit` | `number` | 本次签到所得（非负数，缺失为 0） |
| `streak` | `number` | 连续签到天数（取整） |
| `message` | `string` | 展示给用户的说明，截断到 300 字符 |
| `until` | RFC 3339 时间或 epoch 毫秒 | 厂商自然日切换时间（如 Qoder 每日额度在 UTC+8 10:00 开放）；归一化为 ISO，非法值丢弃 |
| `signIn` | `"expired"` \| `"kept"` \| `"renewed"` | 可选；与 `usage` 同义，宿主记录 `signIn` 事件 |

- `action_required` 表示有待用户到厂商页面完成的动作，`message` 说明做什么/去哪里；宿主与 `captcha` 一样不会自动重试，并让该状态保持到北京时间次日零点（若插件给了合法 `until` 则按 `until`），直到用户手动点击「立即签到」。前端账号卡与签到结果展示对应徽标。

### 3.9 隐私规则包（`magpie.privacyRules`）

Provider / 扩展插件可以在 `package.json` 的 `magpie.privacyRules` 声明一个**无权重规则包**，为网关数据脱敏增加一组可由用户分类开关的本地检测规则（与 `magpie.privacyModels` 模型 launcher 使用同一 `pf-serve` 子进程协议）：

```json
{
  "name": "privacy-rules-demo",
  "version": "1.0.0",
  "magpie": {
    "privacyRules": {
      "command": "bin/detect",
      "args": ["serve"],
      "name": "Silencer",
      "summary": { "zh": "中文个人信息规则包" },
      "categories": [
        { "id": "uscc", "name": "统一社会信用代码", "label": "USCC", "on": true },
        { "id": "plate", "name": "车牌号", "label": "PLATE", "on": false }
      ]
    }
  }
}
```

- `command` 必须是插件目录内的**安全相对文件路径**（不能以 `/`、`\` 或盘符开头，不能含 `:`、`..`、空路径段、空白、控制字符或 shell 元字符）；启动时不经 shell，cwd 为插件目录，可执行文件解析限定在插件目录内（支持包内脚本）。
- `categories[]` 至少 1 条：`id` 匹配 `^[a-z0-9][a-z0-9_-]{0,63}$` 且包内唯一；`label` 匹配 `^[A-Z][A-Z0-9_]{0,23}$` 且唯一，同时是占位符类型（`kind`）与 launcher 在 span 中写出的标签（大小写不敏感匹配；规则包只能发出已声明的标签，其它标签被丢弃）；`name` / `summary` 可写字符串或 `{ zh, en }`，`name` 缺失回退 `label`；`on` 是该分类默认开关。
- 声明了合法 `privacyRules` 的包**优先视为规则包而不是模型**：即使同时写了 `privacyModels`，也不会出现在隐私模型选择器里，而归类为 `PluginKind::Extension`（`contributions.hasPrivacyRules = true`，`is_page_only()` 为 true，安装/启用不启动 Bun；launcher 由数据脱敏运行时在需要时启动）。
- 非法或空 `privacyRules` 声明：非空但无法解析时在 `contributions.unsupportedFeatures` 记 `privacyRules`；若包没有其它可用能力，安装失败并逐项点名。
- 运行时：分类全满的完整开关 id 为 `plugin:<package>:<categoryId>`（`<package>` 为合法 npm 包名，否则为路径哈希 `path-<16 hex>`）；设置保存在 `PrivacySettings.plugin_rule_categories`（缺失键用声明的 `on` 默认值）。每次请求只为启用的规则包构建检测源，且**只有至少一个分类开启时才会启动/调用 launcher**；全部分类关闭不会启动进程。重复的 pack id（两个安装记录同一包身份）在目录中只列一次并 fail-closed。
- 启动协议与隐私模型相同：首行 JSON hello（`device` 非空且无 `error` 才算加载成功），随后 little-endian `pf-serve` 二进制帧批量扫描；规则包无权重路径参数，单 span 只接受声明的 `label`，`min_score` 固定 0.5 门槛。缺失 launcher / 加载 / 推理 / 超时 / 截断等模型失败仍按数据脱敏的严格失败语义阻断实时请求（`privacy_model_failed: <code>`）。
- 前端「Gateway → 设置 → 数据脱敏」的规则包分区按分类渲染开关，分类默认值来自插件声明；`PrivacyModelCatalog.rulePacks` 返回已启用插件声明的规则包与分类信息。

**`pf-serve` launcher 协议（规则包与 `magpie.privacyModels` 共用）**：

1. 宿主不经 shell 启动 `command` + `args`，cwd 为插件目录：规则包的 `command` 必须是插件目录内真实存在的相对路径（解析后仍须在插件目录内，不追加参数）；`privacyModels` 的 `command` 为裸命令名时走 `PATH`，绝对路径原样使用，含 `/` 或 `\` 的相对路径相对插件目录解析并限制在目录内，模型权重路径总是追加为最后一个参数。`privacyModels` 的模型列表来自插件级 options 的 `models[]`（每项 `{ id, name, path（绝对路径）, revision?, minScore? }`，`minScore` 缺省或 0 取 0.5，显式值须在 `[0.5, 1)`）。
2. 加载超时 180 秒、空闲 10 分钟回收、失败后冷却 30 秒。
3. 子进程加载完成后在 **stdout 第一行**输出一行 JSON hello：`{ "device": "<非空>", "gpu"?, "ms"?, "gpuError"?, "error"? }`；`device` 非空且 `error` 缺失或为空才算加载成功。stderr 只保留末尾 8 KiB 且不记录、不返回。
4. 之后宿主向 stdin 写请求帧、从 stdout 读响应帧，所有整数均为 little-endian：
   - 请求帧：`u32 count`（文本条数），随后每条文本 `u32 len` + UTF-8 字节。
   - 响应帧：`u32 status`（`0` 成功；`1` 失败，随后 `u32 len` + 错误消息字节，消息上限 64 KiB）；成功时随后每条文本：`u32 span_count`，每个 span 为 `i32 start`（字节偏移）、`i32 end`、`f32 score`、`u8 label_len` + label 字节。
   - 单条文本上限 512 KiB（超限按截断失败处理、fail-closed）；一帧最多 128 条文本；单帧最多 10000 个 span；span 必须满足 `0 <= start <= end <= text.len()`。
5. 规则包的 label 只接受已声明分类的 `label`（大小写不敏感匹配，其它 label 被丢弃），`score` 低于 `minScore`（规则包固定 0.5）的 span 被丢弃；`privacyModels` 的 label 走内置类型映射。

最小可运行的规则包 launcher（`package.json` 声明 `command: "bin/detect.mjs"`、`args: []`）：

```js
#!/usr/bin/env node
import process from "node:process";

// 第一行 JSON hello；device 非空且没有 error 才算加载成功。
process.stdout.write(JSON.stringify({ device: "cpu" }) + "\n");

let buffer = Buffer.alloc(0);
process.stdin.on("data", (chunk) => {
  buffer = Buffer.concat([buffer, chunk]);
  for (;;) {
    const frame = readFrame(buffer);
    if (!frame) return; // 帧不完整，等下一块数据
    buffer = frame.rest;
    writeResponse(frame.texts);
  }
});

function readFrame(buf) {
  if (buf.length < 4) return null;
  const count = buf.readUInt32LE(0);
  let offset = 4;
  const texts = [];
  for (let i = 0; i < count; i++) {
    if (buf.length < offset + 4) return null;
    const len = buf.readUInt32LE(offset);
    offset += 4;
    if (buf.length < offset + len) return null;
    texts.push(buf.subarray(offset, offset + len).toString("utf8"));
    offset += len;
  }
  return { texts, rest: buf.subarray(offset) };
}

function writeResponse(texts) {
  const parts = [u32(0)]; // status = 0（成功）
  for (const text of texts) {
    const spans = detect(text);
    parts.push(u32(spans.length));
    for (const span of spans) {
      const meta = Buffer.alloc(13);
      meta.writeInt32LE(span.start, 0);
      meta.writeInt32LE(span.end, 4);
      meta.writeFloatLE(span.score, 8);
      meta.writeUInt8(Buffer.byteLength(span.label), 12);
      parts.push(meta, Buffer.from(span.label, "utf8"));
    }
  }
  process.stdout.write(Buffer.concat(parts));
}

function u32(value) {
  const out = Buffer.alloc(4);
  out.writeUInt32LE(value, 0);
  return out;
}

function detect(text) {
  const match = /[0-9A-HJ-NPQRTUWXY]{2}\d{6}[0-9A-HJ-NPQRTUWXY]{10}/.exec(text);
  return match ? [{ start: match.index, end: match.index + match[0].length, score: 0.9, label: "USCC" }] : [];
}
```

### 3.10 插件入口、`input` 与 `config` / `chat.headers` 钩子

**入口解析（`host.js::entries`）**：单文件插件就是该文件；包目录按以下顺序收集入口文件并去重，依次尝试 `import`，直到某个模块导出可用的插件函数（同时收集模块导出的 `tasks`）：

1. `exports["./server"]`（字符串或 `{ import | default }`）
2. `main`
3. `exports["."]`
4. `exports` 为字符串时本身
5. 包内 `index.ts` / `index.tsx` / `index.js` / `index.mjs` / `index.cjs`（存在才加入）

一个入口都没找到时加载报错 `isn't an OpenCode or magpie plugin: its package names no file to load (no main or exports in package.json, no index file)`；只有 `bin` 的包会额外提示「如果是 MCP server 请放到 Library › MCP servers」。只声明 `magpie.hooks`（或 Pi 扩展）的包可以不提供 OpenCode 入口；只导出 `tasks` 的纯任务包也可以没有插件函数。

**模块导出形态（`host.js::servers`）**：`default` 是对象且含 `server` / `id` / `tui` 时只取 `default.server`（OpenCode v1 插件）；否则取模块所有导出值中的函数（每个只取一次），以及 `{ server }` 对象里的 `server` 函数。每个函数以 `await fn(pluginInput, pluginOptions)` 调用，返回值合并进 hooks；`pluginOptions` 是插件级 `record.options`（`magpie.options` 初值，见 §1.1）。单插件加载（import + 插件函数）预算默认 20 秒（宿主可通过 `loadMillis` 调整）。

**`input` 对象成员**：

| 成员 | 说明 |
| --- | --- |
| `client.auth.set({ path: { id }, body })`（也接受 `{ id, auth }`） | 把登录态写入当前请求对应的账号（`id` 是 provider id 或账号 key）；`body` 为 `{ type: "oauth", refresh, access, expires, … }` 或 `{ type: "api", key, metadata? }`。账号在钩子运行期间被登出时不会写回；保存后触发 `auth` 事件并清空该账号的 loader 缓存 |
| `client.auth.remove({ path: { id } })` | 删除当前请求账号的登录态 |
| `client.tui.showToast({ title, message, variant? })` | 向界面发送 toast（`variant` 默认 `"info"`） |
| `client.app.log({ level?, service?, message })` | 写一条日志（`level` 默认 `"info"`，消息格式 `[service] message`） |
| `client.config.get()` | 返回当前 `config`（含各插件 `config` 钩子的结果） |
| `client.*` 其它方法 | 未实现的方法返回一个可调用、可继续取属性的 stub（Proxy），不会抛错 |
| `project` | `{ id: "magpie", worktree: directory, vcs: undefined, time: { created } }` |
| `directory` / `worktree` | 插件目录（两者为同一个值） |
| `experimental_workspace` | `{ register() {} }` |
| `serverUrl` | `new URL("http://127.0.0.1:4096")` |
| `$` | `Bun.$` |
| `magpie` | `proxy(url, opts?)` / `option(provider, key)` / `options(provider)` / `load(provider, loads)` / `tag(provider, tags)` / `usage(provider, call)` / `account(provider)` / `notify(title, body, data?)` 与能力位（恒 `true`）：`cardActions`、`askedOnlySearches`、`chatSearches`、`checkinActionRequired`（**不宣告 `searchCards`**，见 §3.6） |

**`config(config)` 钩子**：导出 `config` 函数的插件在全部插件加载完成后按插件顺序依次调用（前一个的改动是后一个的输入）；`config` 是 `{ provider: { ... } }` 的深拷贝。若插件 `auth.provider` 签入了某个 provider id，宿主在调用前会先把 `config.provider[id]` 重置为该插件自己上次的结果（或用户原值），避免多个签入同一 provider 的插件互相污染；调用后宿主记录该插件对该 provider 的配置，真正服务该 provider 的插件的配置优先。钩子抛错只记日志（`<spec>: config hook: ...`），不影响其它插件；单次调用受 20 秒加载预算约束。

```js
export default async function plugin(input) {
  return {
    config(cfg) {
      cfg.provider["my-provider"] = {
        ...(cfg.provider["my-provider"] ?? {}),
        npm: "@ai-sdk/openai-compatible",
        models: {},
        website: "https://example.com", // 可选：渠道官网（仅 https）
        keysUrl: "https://example.com/keys", // 可选：获取 API Key 页面（http(s)，无 userinfo；auth.keysUrl 优先）
        decide: false, // 插件提供 POST {baseURL}/systemone 时设为 true
      };
    },
  };
}
```

**`chat.headers(input, output)` 钩子**：每次发往上游的插件请求在 loader 之后调用，所有导出该钩子的插件按顺序执行。`input = { sessionID, agent: "build", caller?, model, provider: { source: "custom", info, options }, message: { id: "", sessionID, role: "user", time: { created }, agent: "build", model: { providerID, modelID } } }`；`output = { headers: {} }`，钩子往 `output.headers` 写字符串键值。`model` 是该模型在 `info` 中的条目；`provider.info` 是宿主为该账号构建的 provider 对象（与 `provider.models` 看到的一致），`provider.options` 是 loader 返回的 options。`caller` 仅在入站带 `x-magpie-caller-agent` 时存在（`{ agent, name, via[] }`，已百分号解码）。钩子抛错只记日志并继续。

最终上游请求头的合并顺序（后者覆盖前者）：AI SDK 认证头（按 `npm`：`@ai-sdk/anthropic` → `x-api-key`，`@ai-sdk/google` → `x-goog-api-key`，其它 → `authorization: Bearer <apiKey>`）→ `loader` 返回的 `headers` → 网关转发的入站头（`Content-Type`、`Accept`、会话头、caller 头等）→ `chat.headers` 输出。

### 3.11 `auth` 钩子完整参考

`auth.methods[]` 元素：

```js
{
  type: "api" | "oauth",     // 必填
  label: "API Key",          // 必填
  labels: { zh: "API Key" }, // 可选，多语言（语言码 ≤16 字符、最多 16 项、值 ≤300 字符）
  // 仅 api：
  placeholder: "sk-...",     // 可选，≤200 字符
  keyless: true,             // 仅当同时导出 authorize 时保留：不弹内置 Key 输入框
  // 可选：追问字段（OpenCode prompts 格式）
  prompts: [
    {
      type: "text" | "password" | "select",
      key: "endpoint",
      message: "API 基址",
      messages: { zh: "API 基址" },
      placeholder: "https://...",
      options: [{ label: "A", value: "a", hint: "", labels: {}, hints: {} }], // select 用
      when: { key: "mode", value: "custom", op: "eq" | "ne" }, // 或 condition(inputs) => boolean
      validate: (value) => (value ? null : "不能为空"),         // 返回错误文本或 null
    },
  ],
  ask: async (inputs) => nextQuestionOrNull, // 自定义提问（优先于 prompts）
  authorize(inputs, { signal }) { /* 见下 */ },
  callback(code, { signal }) { /* 仅 oauth，见下 */ },
}
```

- **`keyAsked`**（宿主推导）：`api` 方法同时有非空 `prompts` 与 `authorize` 时，宿主报告 `keyAsked: true` 并且不再额外显示内置 Key 输入框（问题里已经问了 Key）。
- **`prompts` / `ask` 时序**：宿主按声明顺序返回第一个尚未回答且条件成立的问题；`when.key` 未出现在已给答案中时条件不成立；`ask(inputs)` 返回下一个问题或 `null` 表示问完。`select` 的答案会被记入 API 登录保存的 `metadata`。
- **`authorize(inputs, { signal })`**（`oauth`）：返回 `{ url?, method?: "code" | "auto", instructions?, opened?, callback(code, { signal })? }`，或 `{ type: "failed", error }`（`error` 截断到 500 字符）。`method: "code"` 时前端展示输入框，把用户粘贴的 code 传给 `callback(code, { signal })`；`method: "auto"` 时宿主打开 `url` 并等待 `callback(undefined, { signal })`；`opened: true` 表示插件已自行打开浏览器，宿主不再打开。`inputs` 只在方法声明了 `prompts`（或 `ask`）时传入，否则为 `undefined`；`signal` 在用户取消/超时后 abort，`authorize` 与 `callback` 都在该账号的代理作用域内运行。
- **`authorize(inputs, { signal })`**（`api`）：可省略（此时使用内置 Key 输入框，`inputs` 作为 `metadata` 保存）；声明时返回 `{ type: "success", key?, refresh?, access?, expires?, metadata?, ... }` 或 `{ type: "failed", error }`。成功结果至少要能保留：结果含 `key` / `refresh` 或用户输入的 Key 之一，否则失败 `... gave no key`。
- **`callback(code, { signal })`**：返回 `{ type: "success", ... }` 或 `{ type: "failed", error }`。成功结果保存规则（`keptAs`）：含 `refresh` 或 `key` 时原样保存；只有非空 `access` 时补 `refresh: ""` 保存；什么都没有视为失败。OAuth 保存为 `{ type: "oauth", refresh, access, expires, ...其余字段 }`（`type` / `provider` 被剔除）；结果带 `provider` 字段且不是当前 provider 时，会在那个 provider 下新建账号。
- **API 保存**：`{ type: "api", key, metadata? }`，`metadata` = `select` 类问题的答案 + 结果里的 `metadata`。

**`auth.import` / `importFrom` / `importFroms`**（Magpie 扩展）：

- `auth.import(texts, { signal })`：`texts` 是用户选中文件的文本内容数组（空串过滤），返回登录结果数组或单个结果（与 `callback` / `api authorize` 的 `{ type: "success", ... }` 同形，或 `{ type: "failed", error, accountId? }`），最多取前 100 条。每条成功结果按登录保存（新账号或覆盖已有账号），返回 `{ results: [{ status: "added" | "updated" | "failed", user?, error?, provider?, account? }] }`；`user` 取结果里的账号标识（≤200 字符）。整个导入在该账号的代理作用域内运行。
- `auth.importFrom`（一句话说明要选什么文件，≤300 字符）与 `auth.importFroms`（多语言映射）用于界面提示；仅当 `auth.import` 是函数时宿主报告 `importable: true`、`importFrom`、`importFroms`。

**`auth.cli`**（Magpie 扩展）：`{ name, installed(), install({ signal }), manual? }`。`name` 必填（≤80 字符，用于「Installing {name}…」）；`installed()` 返回 Promise<boolean>；`install({ signal })` 在该账号的代理作用域内安装并 resolve 表示已就绪（可取消）；`manual` 是安装失败时展示的手动安装说明（≤300 字符）。缺少 `name` / `installed` / `install` 时宿主不报告 CLI。

**`auth.icon` / `maxConcurrency` / `maxAccounts`**（Magpie 扩展）：

- `auth.icon` 优先于 `package.json` 的 `magpie.icon`：必须是 `https://` URL 或 `data:image/` URI，长度 ≤ 1.5 MiB（`3 << 19` 字符）；宿主只校验并保存，不抓取。
- `auth.maxConcurrency` / `auth.maxAccounts`（或 `package.json` 的 `magpie.maxConcurrency` / `magpie.maxAccounts`）：正整数，上限 1000（超出截到 1000），非法或 ≤0 视为未声明（0）；用户在该 provider 上的设置优先。

**`auth.calls`**（Magpie 扩展）：`auth.calls(getAuth, provider, { since, signal })` → `{ calls: [{ rid, t, model, in, out, cache_read, cache_write, cost?, session? }] }`。`since` 是起始 epoch 毫秒（0 表示不限）；`rid` 是厂商的调用 id（宿主据此去重），`t` 是 epoch 毫秒；缺少 `rid` 或 `t` 的条目被丢弃；`in` / `out` / `cache_read` / `cache_write` 取整为非负，`cost` 仅接受 ≥0 的有限数字（否则 `null`）。钩子抛错让本次读取失败（宿主下次从同一时间重试）。

**`auth.loader` 返回与 `fetch`**：`auth.loader(getAuth, provider)` 每个账号每次登录态只运行一次（结果缓存；续期或重新登录后失效）。返回 `{ baseURL?, apiKey?, headers?, fetch? }`：

- 存储的登录态是 `api` 且返回对象没有 `apiKey` 时，宿主自动补 `apiKey: stored.key`；
- `headers` 的值经 `String()` 后合并进上游请求头（顺序见 §3.10）；
- `fetch(url, init)` 若提供则替代全局 `fetch` 发上游请求：`init = { method, headers: Headers, body, signal }`，返回标准 `Response`；宿主逐块读取 `res.body` 并流式转发（带背压与取消）；
- 上游返回 401 且响应没有 `x-magpie-sign-in` 头时：若请求开始时存储的 access token 未变且尚未到期，宿主把该账号的 `expires` 置 1（标记为到期、保持登录）并返回 `x-magpie-sign-in: kept`，让下一次请求触发续期；其它 401 按 §3.5 处理；
- `loader` / `fetch` 抛出的错误带 `signIn: "expired" | "kept" | "renewed"` 时，宿主记录 `signIn` 事件。

**`auth.refresh` / `auth.refreshLead` / `auth.keepAlive`**（Magpie 扩展）：

- `auth.refresh(auth, provider)`：`auth` 是旧登录态副本；返回要覆盖旧登录态的字段（`{ access?, refresh?, expires?, ... }`），没有可续期内容时返回 `undefined` / `null`（按本次续期失败处理但不立即重试）。抛错即失败：`e.signIn === "expired"` 表示厂商永久拒绝（账号被标记失效并发送 `signIn: "expired"` 事件）；其它错误按退避重试（首次 30 秒，每次翻倍，最多 30 分钟）。成功后合并为 `{ ...旧值, ...返回字段, type: "oauth" }`（返回里的 `type` 被忽略），并发送 `auth` 与 `signIn: "renewed"` 事件。后台保活续期时若判定凭据失效（`gone: true` 或错误文本命中 `expired` / `revoked` / `invalid_grant` / `invalid_token` / `unauthorized` 等失效关键词），还会按「provider + account」去重触发一次 `onSignIn({ state: "signed-out" })`；续期成功（`renewed: true`）清除去重标记，瞬时错误不触发（见 §4.5）。
- `auth.refreshLead`：到期前多久（毫秒）开始续期，缺省 **5 分钟**（`RENEW_LEAD = 300000`），有效值 clamp 到 `0..=24 小时`，非法值回退 5 分钟。宿主在 provider 行报告 `renews` / `renewLead`（`renewLead` 仅在 `renews` 为真时非 0）。
- `auth.keepAlive: false`：关闭后台保活（网关不会在账号无人使用时主动续期，账号可自然过期；有请求、模型列表或用量读取发现到期时仍会先续期）。宿主报告 `renews: false`、`renewLead: 0`。
- 续期时机：`loader`、`provider.models`、`usage`、`checkin`、`calls` 与 `search` 运行前，若登录态到期会先等待续期（最多等 15 秒，超时后继续用旧凭据）；同一账号同一时刻只运行一次续期（请求与后台保活共用）；多个宿主进程通过锁互斥，另一进程已续期时保留新值。
- 只有 `stored.type === "oauth"` 且 `expires` 为有效正数、且插件导出了 `auth.refresh` 时才会自动续期。

### 3.12 完整 Provider 示例

`package.json`：

```json
{
  "name": "example-provider",
  "version": "0.1.0",
  "type": "module",
  "main": "index.js",
  "magpie": {
    "name": "Example",
    "providers": ["example"],
    "icon": "openai",
    "summary": { "zh": "完整 Provider 示例", "en": "Complete provider example" },
    "options": { "endpoint": "https://api.example.com/v1" }
  }
}
```

`index.js`：

```js
// 完整 Provider 示例：API Key（prompts 追问）+ OAuth（authorize/callback）
// + 自动续期（refresh/refreshLead）+ 模型列表（ctx.auth 与 fellBack 回退）。
export default async function plugin(input, pluginOptions) {
  const baseURL = pluginOptions.endpoint || "https://api.example.com/v1";
  const bearer = (auth) => `Bearer ${auth.access ?? auth.key}`;

  return {
    // config 钩子：为 provider 声明默认协议与配置
    config(cfg) {
      cfg.provider["example"] = {
        ...(cfg.provider["example"] ?? {}),
        name: "Example",
        npm: "@ai-sdk/openai-compatible",
        api: baseURL,
        models: {},
      };
    },

    // chat.headers 钩子：给每个上游请求追加头
    "chat.headers"(ctx, output) {
      output.headers["x-example-client"] = "ai-toolbox";
    },

    auth: {
      provider: "example",
      refreshLead: 10 * 60 * 1000, // 到期前 10 分钟续期（缺省 5 分钟）
      keepAlive: true,

      methods: [
        {
          type: "api",
          label: "API Key",
          // 有 prompts + authorize：宿主不再额外弹内置 Key 输入框
          prompts: [
            { type: "text", key: "endpoint", message: "API 基址（可选）", placeholder: baseURL },
            { type: "password", key: "key", message: "API Key", validate: (v) => (v ? null : "不能为空") },
          ],
          async authorize(inputs, { signal }) {
            const res = await fetch(`${inputs.endpoint || baseURL}/me`, {
              headers: { authorization: `Bearer ${inputs.key}` },
              signal,
            });
            if (!res.ok) return { type: "failed", error: `API Key 无效（HTTP ${res.status}）` };
            const me = await res.json();
            return { type: "success", key: inputs.key, metadata: { user: me.email ?? "" } };
          },
        },
        {
          type: "oauth",
          label: "浏览器登录",
          authorize() {
            return {
              url: "https://example.com/oauth/authorize?client_id=...",
              method: "code",
              instructions: "登录后把回调地址中的 code 粘贴回来。",
              async callback(code, { signal }) {
                const res = await fetch("https://example.com/oauth/token", {
                  method: "POST",
                  headers: { "content-type": "application/json" },
                  body: JSON.stringify({ code }),
                  signal,
                });
                if (!res.ok) return { type: "failed", error: `换取 token 失败（HTTP ${res.status}）` };
                const token = await res.json();
                return {
                  type: "success",
                  access: token.access_token,
                  refresh: token.refresh_token,
                  expires: Date.now() + token.expires_in * 1000,
                };
              },
            };
          },
        },
      ],

      // 后台续期：返回要覆盖旧登录态的字段；永久失效时抛 signIn: "expired"
      async refresh(auth) {
        if (!auth.refresh) return undefined;
        const res = await fetch("https://example.com/oauth/token", {
          method: "POST",
          headers: { "content-type": "application/json" },
          body: JSON.stringify({ grant_type: "refresh_token", refresh_token: auth.refresh }),
        });
        if (res.status === 400 || res.status === 401) {
          const error = new Error("refresh token 已失效");
          error.signIn = "expired";
          throw error;
        }
        if (!res.ok) throw new Error(`续期失败（HTTP ${res.status}）`);
        const token = await res.json();
        return {
          access: token.access_token,
          refresh: token.refresh_token ?? auth.refresh,
          expires: Date.now() + token.expires_in * 1000,
        };
      },

      async loader(getAuth) {
        const auth = await getAuth();
        return {
          baseURL,
          apiKey: auth.type === "api" ? auth.key : auth.access,
          headers: { "x-example-version": "1" },
        };
      },

      options: [
        { key: "fast_mode", label: "Fast mode", description: "使用低延迟线路", default: false },
      ],

      async usage(getAuth, provider, options) {
        const auth = await getAuth();
        const res = await fetch(`${baseURL}/usage`, {
          headers: { authorization: bearer(auth) },
          signal: options?.signal,
        });
        if (!res.ok) return { error: `HTTP ${res.status}` };
        const u = await res.json();
        return {
          plan: u.plan,
          until: u.period_end,
          windows: [{ name: "Weekly", used: u.used_percent, resetsAt: u.resets_at }],
        };
      },

      async checkin(getAuth) {
        const auth = await getAuth();
        const res = await fetch(`${baseURL}/checkin`, {
          method: "POST",
          headers: { authorization: bearer(auth) },
        });
        if (!res.ok) return { outcome: "failed", message: `HTTP ${res.status}` };
        return { outcome: "claimed", credit: 10, message: "签到成功" };
      },
    },

    provider: {
      id: "example",
      async models(models, ctx) {
        try {
          const res = await fetch(`${baseURL}/models`, {
            headers: { authorization: bearer(ctx.auth) },
            signal: ctx.signal,
          });
          if (!res.ok) throw new Error(`HTTP ${res.status}`);
          const list = await res.json();
          const out = {};
          for (const m of list.data) {
            out[m.id] = {
              name: m.id,
              api: { npm: "@ai-sdk/openai-compatible" },
              limit: { context: m.context ?? 128000, output: m.output ?? 8192 },
            };
          }
          return out;
        } catch (e) {
          if (e?.name === "AbortError") throw e;
          // 显式声明回退：宿主保留旧列表，并把 listError 显示给用户
          return Object.assign(models, { [Symbol.for("magpie.fellBack")]: true });
        }
      },
    },
  };
}
```

## 4. 编写 Gateway 中间件插件

单文件形式：`redact.middleware.js`。包目录形式：

```json
{
  "name": "@your-scope/middleware-demo",
  "version": "0.1.0",
  "type": "module",
  "magpie": {
    "middleware": "./index.mjs",
    "summary": { "zh": "示例网关中间件", "en": "Demo gateway middleware" }
  }
}
```

`index.mjs`：

```js
// 可选：只让 onEvent 处理这些 SSE 事件名。
export const events = ["content_block_delta", "message_delta"];

export function onRequest(body, ctx) {
  // ctx: { protocol, sourceProtocol, model, stream, path, agent, caller,
  //        headers, options, state }
  // ctx.headers: 只读入站请求头（键名小写，已剔除鉴权/凭据/传输控制头）
  // ctx.options: 该插件保存的配置对象
  if (body.model === "blocked-model") {
    ctx.reject(400, "blocked-model is not allowed");
  }
  // 请求级头改写：对该请求的所有上游尝试生效；受控敏感头会被拒绝。
  ctx.setHeader("x-client", "ai-toolbox");
  ctx.deleteHeader("x-legacy-flag");
  return body;
}

export function onProvider(body, ctx) {
  // 每个候选供应商 attempt 在协议转换之前运行一次（Magpie 的 gwmw.Tried）。
  // body 是 onRequest 留下的客户端原生协议 body；ctx.protocol / ctx.sourceProtocol
  // 都是客户端（入站）协议；ctx.provider: { id, name, account, model, origin }
  // （origin 是实际选中上游 URL 的 scheme://host[:port]）。返回的 body 随后才进入
  // 协议转换/直通；每次候选尝试都从 onRequest 的结果重新开始。
  ctx.setHeader("x-attempt", String(ctx.provider.account));
  return body;
}

export function onAccount(account, ctx) {
  // account: { ref, provider, name, kind, model }
  // kind 是上游渠道/账号类型（不是调用方 CLI）。
  // ref 是每中间件隔离的 HMAC 匿名标识，不是账号 key，也不能反推账号。
  // 只有返回对象且 skip === true 才跳过该账号；其它返回值/抛错/超时都放行。
  // 全部候选都被跳过时请求会失败或切换到下一个供应商，不会静默回退原账号。
  if (account.kind === "codex" && account.model === "blocked-model") {
    return { skip: true };
  }
}

export function onEvent(data, ctx) {
  // data 是 SSE 帧中的 JSON data 对象。
  // 返回对象：原地替换；返回 null：丢弃该事件；返回 undefined：保持原样。
  // 替换时保留原始帧结构（不会凭空插入 event: message）；
  // `: keepalive` 注释帧直接透传，不进入 onEvent。
  if (data?.type === "content_block_delta" && data.delta?.text) {
    data.delta.text = data.delta.text.replace(/secret/gi, "***");
  }
  return data;
}

export function onResponse(body, ctx) {
  // 修改非流式完整响应体。
  return body;
}

export function onUsage(usage, ctx) {
  // 异步用量观测，不阻塞主链路；常驻 runtime 保留模块顶层状态。
  console.log("usage", usage);
}
```

### 4.1 运行契约

- 可以只导出部分 Hook；未导出的 Hook 在热路径零开销跳过。模块至少导出 `onRequest` / `onProvider` / `onAccount` / `onEvent` / `onResponse` / `onUsage` / `strategies` 之一，否则加载时报错 `Middleware exports none of ...`。
- 单次调用内存上限 `32 MiB`，调用栈 `512 KiB`。
- 时限（与 Magpie 对齐）：模块加载 `15 s`；`onRequest` / `onProvider` / `onAccount` 各 `15 s`；`onResponse` `5 s`；`onEvent` `1 s`；`onUsage` `1 s`；路由策略 `strategies` `5 s`。超时后该中间件在本请求内 sit-out（不再参与该请求后续钩子）；`onEvent` 单帧异常/超时只跳过该帧。
- **禁止篡改顶层 `stream` 字段**。`onRequest` / `onProvider` 新增或修改 `stream` 会被回滚并计入失败；`onProvider` 输入与输出都是客户端原生协议 body，`stream` 同样受保护。
- 除显式 `ctx.reject(status, message)` 外，抛错、超时或非法返回值都 fail-open，请求继续发往上游。
- 沙箱内没有 `node_modules` 解析和网络 IO，只允许包内相对 import。需要第三方库时先用 esbuild / bun build 打包进入口文件。Web 全局对象与 JSON 大整数保护见 §4.9。
- 沙箱提供限流的 `console.log` / `info` / `warn` / `error` / `debug`。每次钩子调用最多 60 行（`CONSOLE_LINE_LIMIT = 60`）、每行截断到 2000 字符，写入前自动脱敏；同一中间件全局每 60 秒最多 60 行（共享节流），写入「插件中心 → 诊断日志」页。

### 4.2 请求头读取与改写（`ctx.headers` / `ctx.setHeader` / `ctx.deleteHeader`）

- `ctx.headers` 是**只读**的入站请求头对象：键名统一小写，且鉴权、凭据、Cookie 与传输控制头在进入 JS 之前已经被剔除。不要指望能读到 `authorization`、`x-api-key`、`x-goog-api-key`、`cookie`、`host`、`content-length`、`connection` 等；任何名字含 `token` / `secret` / `api-key` / `apikey` / `password` / `credential` / `auth` 的头也不会出现。
- `ctx.setHeader(name, value)` / `ctx.deleteHeader(name)` 只在 `onRequest` 与 `onProvider` 中提供：
  - `onRequest` 的头改写是**请求级**的，会作用于该请求的每一次上游尝试。
  - `onProvider` 的头改写是**尝试级**的，只作用于当前候选供应商尝试（含同一尝试内的整流重试）；后续 failover 重试从干净的头集合重新开始，只叠加以 `onRequest` 结果为基础的新一轮 `onProvider` 改写。
  - 受限头名、非法头名或非法值不会生效，并记录一次 failure；钩子本身继续执行（fail-open），不会因此中断请求。
  - 同一钩子内先 `deleteHeader` 再 `setHeader`（或反过来）以最后一次调用为准；多个中间件按执行顺序合并。
- 这与 Provider 插件的 `chat.headers` 是两条链路：`chat.headers` 由 Provider 插件作者在自己的 `fetch` 里追加请求头，运行在 Bun 宿主；`ctx.setHeader` / `ctx.deleteHeader` 由任意 `magpie.middleware` 插件在网关侧改写发往上游的请求头，不依赖 Provider 插件，也不能覆盖凭据头。

### 4.3 `onAccount` 账号过滤

`onAccount(account, ctx)` 在网关为一次插件请求选出候选账号后、真正发送前执行：

- `account` = `{ ref, provider, name, kind, model }`。`kind` 是上游渠道/账号类型（例如该 Provider 的渠道类型），不是调用方 CLI；`ref` 是 16 字节 hex 的 HMAC-SHA256 匿名标识，按「中间件 + provider + 账号 key」隔离；同一账号在不同中间件里得到不同 `ref`，不能反推账号 key。
- 返回 `{ skip: true }` 才会跳过该账号；网关继续尝试其它候选。**全部候选都被跳过时不会静默回退原选号**，请求会失败或切换到下一个供应商。
- `null` / `undefined` / 抛错 / 超时 / 其它返回值一律 fail-open，该账号照常使用。
- 401 / 429 触发的账号切换同样先经过 `onAccount`，所以被跳过的账号不会因为自动切号再次被选中。
- 同一请求的后续钩子可以通过 `ctx.account` 读到这次 `onAccount` 看到的账号对象；非插件 API-Key 的普通供应商尝试会清空 `ctx.account`。
- HMAC 密钥保存在 `<app_data>/plugins/account-ref.key`（32 字节 hex，首次创建、已有绝不覆盖）；读不到时退化为本次运行的随机密钥，重启后旧 `ref` 会变化。

### 4.4 协议标识与 `onProvider` 时序

- `onRequest` / `onProvider` / `onEvent` / `onResponse` 的 `ctx.protocol` 与 `ctx.sourceProtocol` 都是**客户端（入站来源）协议**；这些钩子看到/处理的是客户端原生协议的 body（`onEvent` / `onResponse` 处理回转后的客户端可见响应）。
- `onProvider` **每个候选供应商尝试在协议转换之前运行一次**（对应 Magpie 的 `gwmw.Tried`）：输入是 `onRequest` 留下的客户端原生 body，而不是已转换的目标协议 body；它返回的 body 之后才进入 `build_upstream_body_for_provider`、provider 兼容整形与协议转换（或同协议直通）。每个候选尝试都从 `onRequest` 的结果重新开始，不继承上一个候选的改写。
- `ctx.provider` = `{ id, name, account, model, origin }`：`model` 是实际发往上游的模型 id；`origin` 是从本次选中的上游 URL 提取的 `scheme://host[:port]`（不含 userinfo/path/query/fragment；非 http(s) 或仅占位传输时省略）。
- `onProvider` 返回 `null`、调用 `ctx.reject`、抛错或超时都按无效处理并保留原 body（fail-open）；它的 header 编辑只作用于当前候选尝试。
- 整流重试（thinking signature、remote compaction fallback 等）使用已应用 `onProvider` 的原生请求重算转换结果，并与本次尝试实际转换出的基线比较；`upstream_request_body` 与实际发送内容一致。
- 唯一的例外是 `onAccount`：它在每个出站账号候选发送前询问（不处理 body），传入的 `ctx.protocol` 是该候选的供应商目标协议；`ctx.sourceProtocol` 仍是客户端入站协议。
- `ctx.protocol` 使用 Magpie 词表：`anthropic` / `chat` / `responses` / `gemini`（部分直通路由也可能给出来源 route name）。判断时优先用前缀或包含匹配，不要只假设某一种拼写。

### 4.5 异步 `magpie.hooks`（Bun 宿主）

单文件 `*.hooks.{js,mjs,ts,mts}`，或 `package.json` 的 `magpie.hooks`（字符串入口、`{ entry | path }` 对象、或 `true` 自动探测）。它和 `magpie.middleware` 是两套引擎：

| | `magpie.middleware` | `magpie.hooks` |
| --- | --- | --- |
| 引擎 | 网关进程内 `rquickjs` | 按需 Bun 宿主 |
| 位置 | 请求主链路，同步 | 网关前后异步钩子 |
| 单次预算 | `onRequest`/`onProvider`/`onAccount` 15 s、`onResponse` 5 s、`onEvent`/`onUsage` 1 s、加载 15 s、策略 5 s | `gatewayTimeoutMs`：用户保存值 100–300000 ms（上限 5 分钟）；未保存时读 `package.json` 的 `magpie.options.gatewayTimeoutMs`（100–30000 ms，上限 30 s）；默认 1000 ms |
| 整链预算 | — | 2–10 s（单钩子配置更大时按其超时，最大 300 s；不含首次启动 Bun） |
| 失败行为 | fail-open（超时后本请求 sit-out） | fail-open |
| 文件后缀 | `*.middleware.js` / `*.gateway.js` | `*.hooks.*` |

```js
export function onRequest(body, ctx) {
  // ctx: { protocol, model, stream, path, agent, session, origin, key, kind, cwd,
  //        query, caller, options, state, signal, report }
  // origin: "local" | "magpie-key" | "gateway-key" | "remote"；key: { id, name }（不含密钥）
  // kind: "subagent" | ""
  // cwd: 请求方工作目录；query: 从用户消息提取的真实查询，而不是 URL query
  // 返回对象替换请求体；返回 undefined 保持原样。
  // 顶层 stream / tools / tool_choice / function_call / functions / toolConfig / model 不允许改。
  return body;
}

export function onResponse(reply, ctx) {
  // ctx.success、ctx.request（请求体）、ctx.origin / kind / cwd / query。
  // 返回值不会被采用；用于观测、审计或外部记录，不要在这里改写客户端响应。
}
```

- 遵循 Magpie 上游契约，模块必须至少导出 `onRequest` 或 `onSignIn`，否则宿主加载时报 `magpie.hooks exports no onRequest`；仅需 `onResponse` 观测时，请同时导出空操作 `export function onRequest() {}`。
- `magpie.hooks` 入口必须位于插件目录内；相对路径中的反斜杠 `\` 会先规范化为 `/`，随后由 `resolve_hooks_entry` 拒绝绝对路径、`..` 与逃逸符号链接。
- `onRequest` 的整条链预算为 2–10 s（有钩子配置更大的 `gatewayTimeoutMs` 时按该钩子超时，最大 5 分钟）；网关等待 begin 的上限由 `gateway_hooks_begin_timeout()` 动态计算：`max(11 s, 整链预算 + 1 s)`（Rust 侧 `gateway_budget_ms` 与 `host.js::gatewayBudget` 同口径），`begin` / `finish` / `signIn` RPC 都使用该超时。首次启动 Bun（含冷下载）在该预算之外（`ensure_running()` 先完成），但会阻塞本次请求直到宿主就绪。
- `finish` / `close` 在后台执行，绝不阻塞客户端响应；`finish` 与 `signIn` 的 RPC 超时同样取 `gateway_hooks_begin_timeout()`，`close` 固定 5 s。
- **流式 SSE 回复也会触发 `onResponse`**：网关对 SSE 正文做最多 8 MiB 的有界聚合，客户端 EOF 先返回，聚合完成后在后台调用 `onResponse`。超过上限、非 JSON 正文或早失败时退回 `close`，不会为了钩子阻塞或缓存无限流。
- 每个钩子的超时优先级：用户保存的 `options.gatewayTimeoutMs`（整数，clamp 100–300000 ms，上限 5 分钟）→ 包清单 `magpie.options.gatewayTimeoutMs`（整数，clamp 100–30000 ms，上限 30 s；单文件钩子没有包清单）→ 默认 1000 ms。整链预算是各钩子超时之和，clamp 2–10 s；单个钩子配置超过 10 s 时按它自己的超时。
- Rust 侧还会兜底回滚被改写的顶层 `stream`；`tools` / `tool_choice` / `function_call` / `functions` / `toolConfig` / `model` 的改动会被宿主拒绝并计为失败。
- 同时最多 128 个 run，闲置 15 分钟回收；`GatewayHookRun` 的 Drop 会兜底 `close`，早退出不会泄漏 run。
- `ctx.report(code, bytes?)` 只接受固定诊断码（`ready` / `empty` / `unbound` / `unauthorized` / `unavailable` / `invalid` / `skipped`）和 ≤32 KiB 的字节数；异常文本、查询、凭据不会进入诊断。
- 渠道账号返回 `401` 且带 `x-magpie-sign-in: expired` 时，网关按「provider + account」去重触发一次 `onSignIn({ provider, providerName, account, state: "signed-out" })`；**后台 OAuth 续期失败且判定凭据失效**（`gone: true` 或错误文本命中失效关键词）也走同一 `notify_sign_in_expired_for_account` 通知路径。同一账号在后续请求成功或后台续期成功（`renewed: true`）清除去重标记前不会重复通知；只有 `has_enabled_gateway_hooks()` 为真（存在启用且 `hooksEntry` 非空的 `magpie.hooks` 插件）时才生成事件，宿主未运行时先 `ensure_running()`。事件只含标识，不含 token。`onSignIn(event, ctx)` 的 `ctx = { options, signal }`（`options` 是插件级配置副本，`signal` 在该钩子超时或整链预算耗尽时 abort）；超时或抛错只记 warn 日志，不影响其它钩子。
- 模块导出的 `events` 数组只对 `onEvent` 生效：缺省（或不是数组）表示处理全部事件；数组只保留字符串项（非字符串忽略）；空数组表示不处理任何事件。
- `gatewayStates` 由宿主提供，`aitoolbox plugin hooks` 读取 `calls` / `failures` / `avgMillis` / `lastOutcome` / `lastBytes`。Bun 未运行时返回空表，不会为了诊断启动 Bun。
- `ctx.origin` 取值为 `local`（回环直连且无转发头）、`magpie-key`（本机内部宿主令牌，如页面服务回连）、`gateway-key`（配置的插件 API 密钥认证通过，或回环请求携带了密钥但未通过认证）或 `remote`（非本机来源）；同时在合法 API 密钥认证时 `ctx.key` 为 `{ id, name }`（绝不含密钥明文），其它 origin 省略。
- `begin` 回复可能带 `quiet: true`（整条钩子链没有任何插件声明 `onResponse`，网关不保留/聚合响应正文用于回调）或 `unchanged: true`（所有 `onRequest` 输出与原请求等价，宿主不回传整个 body）；两者都是性能优化，插件无需感知。
- 纯 `magpie.hooks` 包（无 provider entry）归为 middleware kind，但只会被 Bun 宿主加载；不要把它写成 `magpie.middleware`，也不要指望 `rquickjs` 执行它。

### 4.6 执行顺序、热重载、模块状态与日志

- **执行顺序**：网关中间件按已安装插件的 `sortOrder` 升序执行；没有显式排序的插件排在已排序插件之后，并保持安装顺序。可在「插件中心 → 运行环境」拖拽，或运行 `aitoolbox plugin reorder <id>...`（`#1` 最先执行）。调整后立即重载中间件运行时，新顺序对后续请求生效。
- **热重载**：本地目录插件的入口与相对 import 文件会每秒最多一次比对 mtime/size，检测到变化后在约 1 秒内自动重载，无需手工 `plugin reload`。`package.json` 的清单/权限/Provider 列表变化仍建议显式 reload。
- **模块状态**：`onRequest` / `onProvider` / `onEvent` / `onResponse` 使用常驻 worker 运行时，模块顶层变量在同一次运行期间跨请求保留（滑动窗口、计数器、缓存可用）。`onUsage` 也常驻单 Runtime，专门保留模块顶层状态；只有超时让运行时不可用时才重建。`plugin reload` 会保留仍然存在的插件的历史统计。
- **日志**：中间件里的 `console.*` 会写入「插件中心 → 诊断日志」页（自动脱敏；每次调用最多 60 行、每行 2000 字符，同一中间件全局每 60 秒最多 60 行），诊断时先看这里和 `aitoolbox plugin logs`。
- **用量行**：`onUsage(row, options)` 的 `row` 是宿主白名单后的请求事实（不含请求体、响应体、请求头或凭据），`options` 是该中间件的持久化配置对象。`row` 字段：
  - Magpie 词表字段：`time`（epoch 毫秒）、`operation`（route name）、`agent`（CLI key，空串表示无）、`provider`、`providerAccount`（插件渠道账号 key，未命中为空串）、`model`（实际发往上游的模型 id，缺失回退 `requested`）、`requested`、`served`、`input` / `output` / `cacheRead` / `cacheWrite` / `reasoning`（当前恒 0）、`ms`、`ttftMs`（首个 token 毫秒，非流式为 0）、`status`（HTTP 状态码）、`errType`（错误分类，如 `middleware_rejected`）、`kind`（辅助任务类型，可为 `null`）、`rejected`（是否被中间件 `ctx.reject` 拒绝）、`tries`（尝试次数）、`cost`（美元费用或 `null`）。
  - 网关原生 camelCase 别名：`cliKey`、`route`、`path`（不含 query 的请求路径）、`providerId`、`providerName`、`requestedModel`、`upstreamModel`、`stream`、`success`、`durationMs`、`inputTokens`、`outputTokens`、`cacheReadTokens`、`cacheCreationTokens`、`cacheCreation1hTokens`、`totalTokens`（后五个 token 字段在未采集时为 `null`）。
  - `onUsage` 异步执行，不阻塞主链路，单次超时 1 秒；常驻 runtime 保留模块顶层状态。

### 4.7 网关请求明细里的插件改写

打开「Gateway → 请求明细」时，插件相关诊断只存在于 JSONL 详情，不进入 SQLite 摘要：

- Body tab 最多展示三段：收到（`request_body`）、实际发出（`upstream_request_body`，整流/协议转换/中间件改写后）、插件最终发出（`plugin_request_body`，Bun 宿主捕获的 `wire_request.body`）。只有与相邻段不同才显示。
- 「请求记录」段列出改写来源：`plugin_middleware_request` / `plugin_middleware_provider` / `plugin_middleware_response`（`rquickjs` 中间件三阶段）；`plugin_provider_fetch`（宿主真实发出的 URL/headers/body 与网关构造的请求有实质差异）；异步 `magpie.hooks` 的请求改写显示为 `magpie.hooks`。
- Headers tab 的「发往上游请求头（已脱敏）」来自 `upstream_request_headers`：写入前会对 `authorization` / `x-api-key` / `x-goog-api-key` / `cookie` / `*_token` / `*-api-key` 等敏感头脱敏。认证头由宿主重新注入，不参与 `plugin_provider_fetch` 的差异判定。

### 4.8 网关路由策略（`strategies`）

中间件模块可以导出网关路由策略，供模型路由的负载均衡策略选择器以 `<插件短名>/<策略名>`（如 `demo/flip`）作为 `loadBalancerStrategy` 使用：

```js
export const strategies = {
  // 函数形式，或 { order(pool, seats, options) { ... } }
  flip(pool, seats, options) {
    // pool: 路由 id（或调用方传入的池标识）
    // seats: [{ key, account, known, learns, used, soon, pace, weight, resting, tokens }]
    //        模型路由场景中 key = 规则 target id，weight = 有效权重，resting = 冷却态
    // options: 该插件的持久化配置对象（ctx.options 同源）
    // 返回 seats 的完整排序：seat 索引数组或 seat.key 数组，必须是一个排列
    return seats.map((_, index) => seats.length - 1 - index);
  },
};
```

- 支持具名导出 `strategies` 或 `default.strategies`；必须是按名称索引的普通对象（数组/函数/标量报错 `strategies isn't an object of strategies by name`）。
- 策略名只允许字母、数字、`.`、`_`、`-`，且首字符为字母或数字；每个成员必须是函数，或带 `order` 函数（或方法简写，等价）的对象。仅导出策略、没有请求钩子的中间件也可以正常加载。
- 调用形式 `order(pool, seats, options)`（或直接成员函数）。返回值必须是长度等于 `seats.length` 的数组，元素为 seat 索引或 seat 的 `key`（字符串）；重复、缺项、越界、非整数索引、未知 key 或长度不符都视为无效。只接受同步返回值（或宿主可立即结算的 thenable）；策略运行在独立 worker 运行时上，单次总时限 `5 s`，超时后重建运行时。
- 失败行为 fail-open：策略未加载、抛错、超时或返回非法排列时，调用方**保留列表原有顺序**（模型路由即默认优先级顺序），并记录一次统计失败与 warn 日志。
- 模型路由接入：路由级 `loadBalancerStrategy` 或全局 `modelRouterLoadBalancerStrategy` 可以填 `<插件短名>/<策略名>`（`is_custom_strategy_id` 校验，每段满足策略/短名规则）；策略在同一优先级层内对可用 target 排序，不改变优先级分层与冷却/健康过滤。`plugins_middleware_states` 的每条状态里 `strategies` 列出该中间件导出的完整策略 ID（`<短名>/<名>`，排序）。

### 4.9 沙箱全局对象与大整数保护

- **Web 全局对象**：`rquickjs` 沙箱注入与 Magpie（moejs）一致的运行时全局：`TextEncoder` / `TextDecoder`（UTF-8，支持 `encodeInto`、`fatal`、`ignoreBOM`）、`btoa` / `atob`、`structuredClone`、`queueMicrotask`。**有意不提供** `fetch`、`URL`、`setTimeout`、`Buffer`：沙箱没有自己的 I/O 与定时器；需要编码工具时直接使用这些全局，不要假设 Node 全局存在。
- **JSON 大整数保护**：JavaScript 的 `JSON.parse` / `JSON.stringify` 使用 IEEE-754 float64，会静默把超过 `±9007199254740991`（`Number.MAX_SAFE_INTEGER`）的整数（Snowflake ID、订单号等）舍入，即使中间件从未碰过这些字段。运行时在 `onRequest` / `onProvider` / `onEvent` 传入 JS 之前扫描原始 JSON 中的超范围整数字面量（零分配快速路径：只有连续 16 位以上数字才会深入扫描），在钩子返回后把**未被修改**的字段恢复为原始字面量（包括数组插入/重排造成的位次位移按出现顺序配对）；如果中间件显式改写了该字段，则保留 JS 写出的值。这是 Magpie `internal/middleware/bigint.go` 的直接移植。解析失败/非 JSON 输入不进入保护路径，仍走原有错误/fail-open 语义。

## 5. 编写自定义页面插件

### 5.1 单页声明

```json
{
  "name": "@your-scope/page-demo",
  "version": "0.1.0",
  "magpie": {
    "icon": "page/icon.svg",
    "summary": { "zh": "示例页面", "en": "Demo page" },
    "permissions": ["usage:summary", "usage:day", "providers:list"],
    "page": {
      "title": "Demo Page",
      "titles": { "zh": "示例页面", "en": "Demo Page" },
      "file": "page/index.html",
      "icon": "page/icon.svg",
      "keepAlive": false
    }
  }
}
```

### 5.2 多页声明

```json
{
  "magpie": {
    "permissions": ["usage:summary", "storage:kv"],
    "pages": [
      {
        "id": "overview",
        "title": "Overview",
        "titles": { "zh": "总览", "en": "Overview" },
        "file": "pages/overview/index.html",
        "keepAlive": true
      },
      {
        "id": "tools",
        "title": "Tools",
        "titles": { "zh": "工具", "en": "Tools" },
        "file": "pages/tools/index.html"
      }
    ]
  }
}
```

页面字段：

- `file`（或别名 `entry`）必填，必须是插件根目录内的 `.html` / `.htm`，禁止绝对路径和 `..`。
- `id` / `title` / `titles`：页面 id 规则见 §1.1；`title` / `titles` 是页面标题与多语言标题。
- `icon` 支持 `.svg` / `.png` / `.jpg` / `.jpeg` / `.webp` / `.ico`，最大 `256 KiB`；无法解析时只记 warn 并忽略图标。
- `keepAlive` 默认 `false`，离开后闲置 10 分钟回收；设为 `true` 时持续保活。
- `service` 可声明 `{ "port": 18080, "option": "port" }`。声明后 CSP 会放行对应 `127.0.0.1` 的 HTTP / WebSocket。页面服务通过宿主环境里的 `MAGPIE_ADDR` 定位本机网关；只有声明了 `service` 的启用插件会在网关端口变化时触发 Bun 宿主重启，详见 §5.10。多个启用插件（或同一插件多页）声明同一端口时，后到的可移动页面会自动避让到空闲回环端口（进程内固定、不写回持久化 options），见 §5.10 的 `MovedServices`。
- 静态资源根目录严格限制在入口 HTML 的父目录内。

### 5.3 页面 Bridge

```html
<!doctype html>
<html lang="zh">
  <head>
    <meta charset="utf-8" />
    <meta name="viewport" content="width=device-width, initial-scale=1" />
    <script src="_magpie/bridge.js"></script>
  </head>
  <body>
    <main id="app">Loading...</main>
    <script>
      (async () => {
        const theme = await window.magpie.ready;
        const options = await window.magpie.options.get();
        const summary = await window.magpie.read("usage:summary", { days: 7 });

        window.magpie.onTheme((nextTheme) => {
          console.log("theme", nextTheme.dark, nextTheme.lang);
        });
        window.magpie.onVisibility((visible) => {
          if (visible) {
            // 页面重新回到前台时刷新数据。
          }
        });

        document.getElementById("app").textContent =
          `最近 7 天请求数：${summary.requests}`;
      })();
    </script>
  </body>
</html>
```

`window.aiToolboxPlugin` 是 `window.magpie` 的完整别名。

全部 API：

| API | 说明 |
| --- | --- |
| `await magpie.ready` | 等待握手，返回 `{ dark, lang, tokens, wall }`；内嵌面板握手时宿主回复 `panel: true`，Bridge 给 `<html>` 设置 `data-magpie-panel`（透明底与 `--magpie-pane` 表面，见 §5.6 / §5.8） |
| `magpie.theme` | 当前主题快照（含 `wall`：宿主是否绘制壁纸/透明底） |
| `magpie.onTheme(fn)` | 主题、语言或 `wall` 变化 |
| `magpie.visible` / `magpie.onVisibility(fn)` | 页面是否在前台 |
| `magpie.context` | 按页面形态不同：普通页面 `{ pluginId, pageId }`（由 `magpie.actions` 菜单动作打开且带 provider 时额外带 `provider`）；扩展 Tab `{ pluginId, tabId }`（没有 `pageId`）；内嵌面板 `{ pluginId, panelId, slot, ...contextExtra }`；网关组件 `gatewayWidget` 为 `{ pluginId, widgetId, slot: "gateway", kind: "gateway_widget" }`，`gatewayPanel` 为 `{ pluginId, panelId, widgetId, slot: "usage", kind: "gateway_panel" }` |
| `magpie.service` | 有本地服务时为 URL，否则为空字符串 |
| `magpie.options.get()` / `options.set(obj)` | 当前插件的持久化配置（即 §1.1 的插件级 `record.options`）；`set` 的 compact JSON 超过 1 MiB 时拒绝，错误前缀 `options_too_large:`，前端 Promise reject 的 `Error` 带 `code = "options_too_large"` |
| `magpie.read(scope, params?)` | 读取宿主数据，需要声明权限（见 §5.4） |
| `magpie.copy(text)` / `magpie.text.copy(text)` | 把纯文本写入系统剪贴板（`text.copy` Bridge，UTF-8 ≤ 2 MiB；非字符串或超限返回错误） |
| `magpie.busy(active)` | 告诉宿主页面正在工作（发送 `{ event: "busy", data: { busy } }` 或兼容上游的 `method: "busy"`）；页面隐藏时宿主保留非 `keepAlive` 页面不回收，并在页头显示运行态指示，工作结束传 `false` |
| `magpie.image.copy(png)` | 写系统剪贴板，PNG 最大 20 MiB 且宽高均 ≤ 8192 px（解码前先校验尺寸）；返回 `undefined` |
| `magpie.image.save(png, filename?)` | 保存到下载目录，返回 `{ path }`；同样限制 20 MiB、≤ 8192×8192 |
| `magpie.storage.get(key)` | `async` → 任意 JSON 值（不存在为 `null`）；插件私有 KV，需要 `storage:kv`；`key` 1–256 字符 |
| `magpie.storage.set(key, value)` | `async` → `{ ok: true }`；`value` 任意可 JSON 序列化值，单个值 ≤ 1 MiB |
| `magpie.storage.delete(key)` | `async` → `boolean`（是否确实删除） |
| `magpie.storage.list(prefix?)` | `async` → `string[]`（按前缀过滤、排序后的 key 列表） |
| `magpie.storage.clear()` | `async` → `{ ok: true }` |
| `magpie.files.readText(path)` | `async` → `string`（UTF-8 文本；非 UTF-8 报错）；插件私有文件树，需要 `storage:files` |
| `magpie.files.writeText(path, content)` | `async` → `{ size }` |
| `magpie.files.readBytes(path)` | `async` → base64 `string`（整文件读取；底层另有 `size` 字段但 Bridge 只返回 `base64` 字符串） |
| `magpie.files.writeBytes(path, base64)` | `async` → `{ size }`；base64 非法报错 |
| `magpie.files.list(path?)` | `async` → `Array<{ name, path, isDir, size, modifiedAt }>`（`path` 相对插件文件根；省略/空串表示根目录；按名称排序；目录 `size` 为 0） |
| `magpie.files.stat(path)` | `async` → `{ exists, isDir, size, modifiedAt }`（不存在时 `exists: false`、`modifiedAt: null`） |
| `magpie.files.delete(path)` | `async` → `boolean`（目录递归删除） |
| `magpie.openPlugin(packageName)` | 打开安装弹窗并预填包名，仍需用户确认 |
| `await magpie.open(url)` | 请求宿主用系统浏览器打开外部链接，返回 `{ ok: true }`（`url.open` Bridge 方法，**允许不带 request id**）。要求：页面/面板已完成握手且当前可见（`!document.hidden`，页面还要求 `visible` 状态）；`url` 必须是字符串、trim 后 ≤2048 字符、绝对 `http(s)://`、有主机名、无 username/password，且 `origin` 不等于宿主窗口 origin（`validatePluginBridgeExternalUrl`）；500 ms 冷却内只允许打开一个链接。`page_bridge.js` 同时自动拦截页面内 `<a href="http(s)://...">` 且 `target="_blank"` 的未取消左键无修饰键点击并改走同一 `url.open` 通道（失败静默）。扩展 Tab（`ExtensionTabFrame`）当前未实现该能力 |
| `magpie.onAction(fn)` | 接收 `magpie.actions` 菜单动作：`{ id, provider }` 或 `{ id, agent: { id, name } }`；页面握手完成后才派发 |
| `magpie.notify.send(title, body, data?)` | 通过用户配置的桌面通知与启用渠道发送通知，需要声明 `tasks:notify`；`window.magpie` 与 `window.aiToolbox` 指向同一对象，详见 §8.4.8 |
| `magpie.error(err)` | 上报致命错误，触发错误边界与「重试」 |

**Bridge 调用超时**（`page_bridge.js::call`，默认 15 秒，超时 Promise reject `The AI Toolbox host did not answer <method>`）：

| 方法 | 超时 |
| --- | --- |
| `magpie.ready`（hello 握手） | 10 s |
| `magpie.read` / `options.get/set` / `storage.*` / `files.*` / `text.copy` / `image.copy/save` / `magpie.open` / `plugin.open` / `error` | 15 s |
| `magpie.tasks.runNow` | 330 s |
| `magpie.fs.pickDirectory` / `pickFile`、`magpie.process.launch` / `exec` | 120 s |
| `magpie.fs.list` / `readText` / `readBytes` / `writeText` / `writeBytes` / `remove`、`magpie.sqlite.query` | 60 s |
| `magpie.fs.stat` / `mkdir` / `rename` / `requestRoot`、`magpie.sqlite.tables` / `schema`、`magpie.tasks.getRuns` | 30 s |
| `magpie.net.fetch` | `timeoutMs + 5 s`（`timeoutMs` clamp 1–120 s，默认 30 s） |
| `magpie.webview.mount` / `navigate` / `reload` / `openWindow`、`magpie.tasks.register`、`magpie.notify.send` | 20 s |
| 其余 `fs` / `process` / `tray` / `webview` / `tasks` / `channels` / `gateway` 方法 | 15 s |

**各页面形态可用 Bridge 能力矩阵**（未列出的 `extension.*` 方法调用会返回 `unknown bridge method`）：

| 形态 | 可用能力 |
| --- | --- |
| 扩展 Tab（`aiToolbox.tabs`，`ExtensionTabFrame`） | 全部 `window.aiToolbox` 命名空间：`fs` / `sqlite` / `net` / `process` / `tray` / `webview` / `tasks` / `channels` / `gateway` / `notify`，以及 `storage` / `files` / `image` / `text` / `options` / `read` |
| 普通 `magpie.page` 页面（`PluginPageFrame`，非 `service` 模式） | `storage` / `files` / `image` / `text` / `options` / `read`；`tasks`（`window.aiToolbox.tasks.*`）；`channels`；`gateway`；`notify`。**不提供** `fs` / `sqlite` / `net` / `process` / `tray` / `webview` |
| 普通 `magpie.page` 页面（`page.service` 模式） | 只有 `storage` / `files` / `image` / `text` / `options` / `read` 与 Magpie 兼容根路由；`extension.tasks` / `extension.channels` / `extension.gateway` / `extension.notify` 也**不提供**（`page.service` 页面只面向 Magpie 兼容根路由） |
| 内嵌面板（`magpie.panels`，`PluginPanelSlot`） | `storage` / `files` / `image` / `text` / `options` / `read`；`channels` / `gateway` / `notify`。不提供 `tasks` 与其它 `extension.*` |
| 网关组件（`aiToolbox.gatewayWidgets`，`GatewayPluginWidgetFrame`） | `gateway`（需 `gateway:stats:read`）/ `channels` / `notify` 与 `options` / `read` 等基础 Bridge；不提供 `tasks` 与其它 `extension.*` |

无头 / Docker 模式下，`webview.*` 与 `tray.setItems` / `tray.getItems` 返回 `unsupported_in_headless` 错误（`tray.clear()` 为 no-op），详见 §8.4.4 / §8.5 与 `references/docker.md` §6。`magpie.open`（`url.open`）只在普通 `magpie.page` 页面（`PluginPageFrame`）与内嵌面板（`PluginPanelSlot`）实现；扩展 Tab（`ExtensionTabFrame`）当前未提供。

### 5.4 只读权限

| Permission | 入参 | 返回 |
| --- | --- | --- |
| `usage:summary` | `{ days?: 1..=365 }` 或 `{ period?: "today" \| "7d" \| "30d" }`（`days` 优先；都不传为 `today`；`days` 非法报错 `days must be a number between 1 and 365`，未知 `period` 报错 `No period '<x>': today, 7d or 30d`） | `{ period, since, calls, errors, input, output, cacheRead, cacheWrite, cost, models: [{ model, calls, input, output, cost }]（按 calls 降序，最多 20 条）, requests, totalTokens }`（`requests` = `calls`、`totalTokens` 为旧网关页面保留的别名；**没有** `days` 字段） |
| `usage:day` | `{ date?: "YYYY-MM-DD", from?: "YYYY-MM-DD" \| "all", tz? }`（`date` 缺省为今天且不能晚于今天；`from` 缺省等于 `date`，`all` 表示从最早记录日；`tz` 仅为兼容接受、不生效，按本机本地日分组） | `{ from, date, today, calls, errors, input, output, cacheRead, cacheWrite, reasoning, cost, unpriced, cacheUnknown, agents: [{ id, name, icon, calls, errors, input, output, cacheRead, cacheWrite, reasoning, cost, unpriced, cacheUnknown, models: [{ model, provider, providerName, icon, calls, errors, input, output, cacheRead, cacheWrite, reasoning, cost, unpriced, cacheUnknown }]（最多 12 条，超出时带 moreModels）, moreModels? }]（按 token 总量降序，最多 12 个 agent，超出时顶层带 moreAgents）, days: [{ date, calls, tokens, cost }]（截至 `date` 的 53 周热力图，只含 calls > 0 的日期）, icons, currency: "USD", rate: 1, requests, totalTokens, moreAgents? }`（**没有**顶层 `byModel` / `byProvider`；按模型拆分在 `agents[].models[]` 内） |
| `providers:list` | 无 | `Array<{ id, name, cliKey, enabled }>`，只返回非敏感摘要 |

`providers:list` 永远不会返回 API Key、Token、Header 或账号凭据。

### 5.5 存储配额

- `storage:kv`：单个值 ≤ 1 MiB，整体 ≤ 20 MiB。
- `storage:files`：单文件 ≤ 20 MiB，总量 ≤ 200 MiB。
- 路径逐段拒绝绝对路径、`..`、反斜杠、NUL、空段、盘符、Windows 保留名、超过 16 层深度和 symlink 组件。
- 页面运行在 `sandbox="allow-scripts"` iframe 中，默认 `connect-src 'none'`，不能访问 `__TAURI__`、文件系统或外网。
- 页面 HTML 的 CSP 除 `default/script/style/img/font` 外还包括：`media-src 'self' <origin>`、`frame-src 'none'`、`worker-src 'none'`、`object-src 'none'`、`form-action 'none'`、`base-uri 'none'`；`frame-ancestors` 只允许 `'self'`、Tauri 桌面窗口来源（`http://tauri.localhost` / `https://tauri.localhost` / `tauri://localhost`），当页面本身由回环地址提供时还允许 Vite 开发服务器 `http://127.0.0.1:5173` 与 `http://localhost:5173`。headless 外部部署只列 `'self'`。

#### 5.5.1 页面外链 CSP 与逐插件页面策略（`aiToolbox.pageCsp` / `pagePolicy`）

默认情况下插件页面只能加载自身文件、`connect-src` 仅限页面服务（无服务时为 `'none'`）、`frame-src 'none'`，iframe 为 `sandbox allow-scripts`（opaque origin）。需要加载外部 CDN 脚本、请求外部 API、加载外部图片或嵌入外部 iframe 时，插件可在 `package.json` 的 `aiToolbox.pageCsp` 声明外链源白名单，**但必须由用户显式批准后才生效**：

```json
{
  "aiToolbox": {
    "pageCsp": {
      "scriptSrc": ["https://cdn.example.com"],
      "connectSrc": ["https://api.example.com"],
      "imgSrc": ["https://img.example.com"],
      "frameSrc": ["https://*.example.com"]
    }
  }
}
```

- 逐插件策略 `pagePolicy` 有两个开关，默认都为 `false`：`allowExternalCsp`（把声明的 `pageCsp` 外链源合并进页面 CSP）与 `allowSameOrigin`（iframe 使用 `sandbox allow-scripts allow-same-origin`，让页面保留自身 origin）。策略存于已安装插件记录，用 `aitoolbox plugin page-policy get <pluginId>` 查看、`aitoolbox plugin page-policy set <pluginId> [--allow-external-csp true|false] [--allow-same-origin true|false]`（L1）或桌面插件详情修改；`GET/PUT /v1/plugins/:id/page-policy` 是同一控制面入口（`PUT` 的 action 为 `plugin.page_policy.save`）。
- `allowExternalCsp` 仅在插件声明了非空 `pageCsp` 时生效：开启后，`scriptSrc` 追加到 `script-src`（基础为 `'self' 'unsafe-inline' <origin>`），`connectSrc` 追加到 `connect-src`，`imgSrc` 追加到 `img-src`（基础为 `'self' data: blob: <origin>`），`frameSrc` 替换 `frame-src 'none'` 为 `frame-src <sources>`；未开启时保持锁定默认值。`pageCsp` 的字段约束与校验见 §8.1。
- 升级或重装插件时保留 `pagePolicy`，但若新清单新增了旧清单没有批准过的外链源（任一指令出现新增条目），宿主会自动把 `allowExternalCsp` 重置为 `false`，需要用户重新审阅并开启；`allowSameOrigin` 保留。
- 变更页面策略（`PUT /v1/plugins/:id/page-policy`）会立即吊销该插件全部已签发的页面 token（页面、面板、Tab、网关组件），下次打开页面按新 CSP / sandbox 重签；插件启停、重载或清单变化使入口文件、`service` 端口、外链 CSP 或 `allowSameOrigin` 变化时也会撤销旧 token。
- **桌面端 vs 无头模式的异源条件**：桌面端插件页面由独立的回环监听器提供（`http://127.0.0.1:<随机端口>`），与 Tauri 面板天然异源，因此只要用户批准 `allowSameOrigin` 就生效。无头 / Docker 单端口模式下插件页面与主面板同源（相对路径 `/_plugin/...`，页面可能携带面板 Cookie 并访问同源 `/_rpc`），此时 `allowSameOrigin` 不可用：服务端 `PUT page-policy` 尝试开启 `allowSameOrigin: true` 直接返回 400，页面打开时也会把 `effectiveAllowSameOrigin` 强制为 `false`（前后端双重硬拒绝，防止 Cookie / `/_rpc` 逃逸）。要在无头模式启用 `allow-same-origin`，必须配置 `AI_TOOLBOX_PLUGIN_PORT`（独立插件端口，与主面板异源）或与 `AI_TOOLBOX_PUBLIC_URL` 异源的 `AI_TOOLBOX_PLUGIN_ORIGIN`，详见 `references/docker.md` §2.4 / §4.7。`PluginPagePolicyView` 的 `isolatedOrigin` / `isolatedOriginReason` / `effectiveAllowSameOrigin` 会如实反映当前环境。
- 即使开启 `allowSameOrigin`，页面服务的反向代理仍只接受 `Origin` 为空、`null` 或与插件页面 origin 完全一致的请求；其它来源一律 403。

### 5.6 主题变量

Bridge 会自动设置全部 16 个 CSS 变量（`--magpie-<key>`）：

```css
:root {
  --magpie-bg: ...;            /* 页面背景 */
  --magpie-card: ...;          /* 卡片/控件底色 */
  --magpie-pane: ...;          /* 工具栏/面板表面（当前与 card 同源） */
  --magpie-fg: ...;            /* 主文本 */
  --magpie-fg-2: ...;          /* 次级文本 */
  --magpie-muted: ...;         /* 弱化文本 */
  --magpie-faint: ...;         /* 极弱文本（当前与 muted 同源） */
  --magpie-line: ...;          /* 边框/分隔线 */
  --magpie-accent: ...;        /* 主强调色 */
  --magpie-accent-soft: ...;   /* 强调色浅底（选中态） */
  --magpie-green: ...;         /* 成功色 */
  --magpie-red: ...;           /* 错误色 */
  --magpie-amber: ...;         /* 警告色 */
  --magpie-accent-fg: ...;     /* 强调色上的文字（亮色主题白、暗色主题近白） */
  --magpie-font: ...;          /* 正文字体栈 */
  --magpie-code: ...;          /* 等宽字体栈 */
}
```

同时设置 `document.documentElement.dataset.theme` 为 `light` / `dark`，并注入低优先级基础样式（`<style data-magpie="base">`，全部规则用 `:where()` 零权重）。页面应优先使用这些变量，不要硬编码亮色或暗色。

当宿主启用了壁纸/透明背景时，主题对象带 `wall: true`，Bridge 给 `<html>` 设置 `data-magpie-wall` 属性并注入 `html[data-magpie-wall], html[data-magpie-wall] > body { background: transparent; }`；页面应避免铺满不透明背景（或使用 `--magpie-bg` 的透明/半透明色）以露出宿主壁纸，并可通过 `onTheme` 响应 `wall` 变化。

内嵌面板握手时 Bridge 给 `<html>` 设置 `data-magpie-panel`：基础样式把面板根背景设为透明（`html[data-magpie-panel]`），并让 Bridge 注入的 `button` / `input, textarea, select` / `pre` 默认使用 `--magpie-pane`（回退 `--magpie-card`）作为表面色，面板无需硬编码即可融入宿主卡片表面。

### 5.7 `magpie.actions` 菜单动作

动作必须由带页面的插件声明（动作打开插件页面）。`package.json`：

```json
{
  "magpie": {
    "page": { "title": "Demo", "file": "page/index.html" },
    "actions": [
      {
        "id": "open-dashboard",
        "menu": "provider",
        "title": "Open dashboard",
        "titles": { "zh": "打开看板" }
      }
    ]
  }
}
```

- `id` 必须匹配 `^[a-z0-9][a-z0-9-]{0,39}$`；重复 id 只保留第一条。
- `menu` 只接受 `provider` / `agent`；最多 32 条。
- 宿主把动作注册到插件页面：`aitoolbox plugin actions` 返回 `{ pluginId, pluginName, pageId, id, menu, title, titles }`。
- 当前宿主在渠道头部派发 `menu: "provider"` 的动作；页面通过 `magpie.onAction(fn)` 接收 `{ id, provider }`（provider 菜单）或 `{ id, agent: { id, name } }`（agent 菜单）。动作在页面完成 Bridge 握手后才派发，页面重新打开不会重放旧动作。

### 5.8 `magpie.panels` 内嵌面板

面板是宿主页面里的沙箱 iframe，不拥有本地服务（CSP `connect-src 'none'`）：

```json
{
  "magpie": {
    "panels": [
      {
        "id": "provider-status",
        "slot": "provider",
        "title": "Status",
        "titles": { "zh": "状态" },
        "file": "panels/status.html"
      }
    ]
  }
}
```

- `slot` 只接受 `provider` / `settings` / `usage` / `agents`；当前宿主挂载 `provider`（渠道头部）与 `settings`（插件运行环境页）。
- `file` 必须是插件根目录内的 `.html` / `.htm`；相对路径中的反斜杠会先规范化为 `/`，随后拒绝绝对路径、`..` 与逃逸符号链接。
- 显式 `id` 会清洗后使用；未填时生成 `<slot>-<序号>`；最多 32 个面板。
- 面板通过同一个 Bridge 握手，`magpie.context` 包含 `{ pluginId, panelId, slot, ... }`；宿主在 hello 回复中带 `panel: true`，Bridge 因此设置 `data-magpie-panel`（透明底与 `--magpie-pane` 表面，见 §5.6），并支持 `magpie.open(url)` 打开外部链接（同 §5.3 限制）。Bridge 会自动观察文档高度并上报 `size` 事件，宿主把高度限制在 `80–720 px`、默认 `220 px`。
- 面板 token 作用域是 `panel:<panel_id>`；禁用/卸载插件会连同页面一起吊销。

### 5.9 能力矩阵与兼容性提示

安装探测结果保存在已安装记录的 `contributions`：

| 字段 | 含义 | 当前是否消费 |
| --- | --- | --- |
| `hasHooks` / `hooksEntry` | `magpie.hooks` 或 `*.hooks.*` | 是（Bun 宿主） |
| `hasPanels` | `magpie.panels` 非空 | 是 |
| `hasActions` | `magpie.actions` 非空 | 是 |
| `hasReplaces` | `magpie.page(s)[].replaces` 非空 | 否，列入 `unsupportedFeatures` |
| `hasAgent` | `magpie.agent` 非空 | 是（rquickjs agent 沙箱），不列入 `unsupportedFeatures` |
| `hasReaders` | `aiToolbox.readers` 至少一条合法声明 | 是（Reader sidecar 路由） |
| `hasTabs` | `aiToolbox.tabs` 至少一条合法声明 | 是（自定义顶栏工作台 Tab） |
| `hasGatewayWidgets` | `aiToolbox.gatewayWidgets` 至少一条合法声明 | 是（网关首页自定义画布组件） |
| `hasTray` | `aiToolbox.tray.items` 至少一条合法声明 | 是（系统托盘快捷菜单） |
| `hasPrivacyModels` | `magpie.privacyModels` 解析为合法 `{command,args}` launcher（声明了合法 `privacyRules` 时不会同时作为模型 launcher） | 合法 launcher 已消费；无法解析为 launcher 且包也没有合法 `privacyRules` 的非空声明列入 `unsupportedFeatures` |
| `hasPrivacyRules` | `magpie.privacyRules` 解析为合法规则包（`command` 为安全相对路径、至少 1 个合法分类） | 是（数据脱敏设置中的插件规则包与分类开关）；记录在安装记录 `privacyRules` 字段 |
| `unsupportedFeatures` | 本版本不消费的能力名，固定顺序 `replaces`、非法的 `privacyModels`、非法的 `privacyRules` | 只读提示 |

- 安装成功但存在 `unsupportedFeatures` 时，插件中心会显示明确 warning；这是提示而非静默失效。
- 如果包**只**声明了未消费的能力、又没有 provider/middleware/hooks/page/panel 入口，安装会失败，并在错误信息里逐项点名这些能力，而不是笼统报「不是插件」。
- `hooks` / `panels` / `actions` / `agent` / `tabs` / `gatewayWidgets` / `readers` / `tray` / 合法的 `privacyModels` launcher 与合法的 `privacyRules` 规则包已接入；不要把它们误写成不支持。`search` 能力由 Provider 插件的 `search` hook 声明，不再属于顶部 `contributions` 的 unsupported 能力。

### 5.10 页面服务（`service`）与 Magpie 兼容根路由

页面声明 `service`、且插件包带宿主入口（`main` / `exports`）时，页面服务运行在 Bun 宿主内并监听固定端口，页面 CSP 的 `connect-src` 只放行该端口。页面服务读取宿主进程环境里的 `MAGPIE_ADDR` 来定位本机网关：

- `MAGPIE_ADDR` 由网关运行时在 bind 成功后发布实际监听地址；网关停止时宿主回退到持久化设置的 `listen_port`。wildcard 绑定（`0.0.0.0` / `::`）会归一化为 `127.0.0.1`；绑定具体 IP 时沿用该地址（页面服务与网关在同一台机器）。
- 网关重启或改端口时，只有当 Bun 宿主正在运行、且存在启用 `page.service` 的插件时才会自动重启宿主；重启前先排空在途请求，旧进程最多等 2 秒释放固定端口。纯 Provider / hooks 插件不读该环境变量，不会被地址变化打断。
- `host.js` 的 `unsaid()` fetch 包装只对本机网关 origin（`127.0.0.1` / `localhost` 且端口等于 `MAGPIE_ADDR`）保留 `x-magpie-*` 内部头（session、账号等）；发往其它 origin 的请求会剥离这些头，避免泄漏给供应商。宿主启动时还会通过 `AI_TOOLBOX_GATEWAY_HOST_TOKEN` 拿到进程内令牌，`host.js` 顶层立即读取并从 `process.env` 删除；`unsaid()` 只对本机网关自动附加 `X-AI-Toolbox-Host-Token`，且请求已显式携带用户认证头（`authorization` / `x-api-key` / `api-key` / `x-goog-api-key` / `x-google-api-key`）时不附加。

**服务端口自动避让（`MovedServices`）**：多个启用且带宿主入口的插件页面（含同一插件多页）声明同一 `service.port` 时，宿主按 `compute_moved_service_ports` 计算运行期端口：没有 `service_option` 的页面不可移动，固定占用声明端口；有 `service_option` 且用户已保存有效端口值（不同于声明端口）的页面视为用户显式选择，固定占用该端口；其余页面按启用插件顺序保留声明端口，冲突的后到页面自动改绑到 `127.0.0.1:0` 分配的空闲回环端口（最多尝试 8 次，避开已占端口与冲突端口），并在当前进程内按 `(plugin_id, page_id)` 缓存（页面禁用/卸载或不再冲突时清理）。运行期端口与 options 统一由 `resolve_effective_service_port` 与 `effective_runtime_options_for_plugin` 提供：页面 CSP、`open_page` 会话 options、`open_panel_session`、页面服务路由、Bun 宿主启动时收到的插件列表与 Magpie 兼容目录（`plugins.json` 的 `options`）看到同一个临时端口。`set_page_options` 保存前经 `restore_moved_service_port_options` 把回显的临时端口恢复为存储原值（原本未设则移除该键），临时端口**绝不写回 SQLite**。

**根路径兼容模式（`rootCompatEnabled`，默认 `false`）**：全局模型路由设置 `PUT /v1/plugins/model-router/settings` 接受布尔字段 `rootCompatEnabled`（缺省保留旧值），保存后立即热生效、零 DB 迁移。开启后，网关在 `match_plugin_route` 之后、Magpie 根路由之前，用同一套插件端点表（`match_plugin_tail`）把短根路径 `/v1`、`/v1/`、`/v1beta`、`/v1beta/`（探活）、`GET /v1/models`、`POST /v1/chat/completions`、`/v1/responses`、`/v1/responses/compact`、`/v1/messages`、`/v1/messages/count_tokens`、`GET /v1beta/models`、`POST /v1beta/models/{model}:generateContent|streamGenerateContent|embedContent|batchEmbedContents` 与共享非对话端点（`/v1/embeddings` 等）作为 `model-router` 插件路由分派，完整复用 API Key 鉴权、限流、渠道范围过滤与 `api_key_id` 归因；`GET /v1/models` 只返回模型路由的启用路由列表（按 API Key 渠道范围过滤），不再返回 Magpie 的 `<provider>/<model>` 原始渠道目录；未命中路由返回 404 `model_not_found`。同时 `POST /mcp` 进入插件工具 MCP 端点（等同 `/mcp/plugins`，仍受 `toolScope` 与回环/Fail-Closed 约束）。以下路由不受开关影响：`GET /` 仍归 Web 面板，`/v1/magpie` 与 `/v1/magpie/*`（quotas / route / notify）以及带 `X-AI-Toolbox-Host-Token` 的回环请求继续走原 Magpie 根路由；非回环来源仍受原有鉴权与 `loopback_only` 约束。开关开启后，同机 CLI 的 `base_url` 指向 `http://127.0.0.1:<port>`、`/v1`、`/v1beta` 时会被 `self_loop` 识别为进程内 `model-router`（配置自环校验放行、`providers.rs` / `provider_protocol.rs` / `agent_commands.rs` / `agent_rt` 统一按插件渠道处理），而 `/anthropic`、`/openai/v1`、`/grok/v1`、`/kimi/v1`、`/gemini/v1beta`、`/agent/*`、`/mcp` 仍按原规则拦截；开关关闭时所有路径判定与历史行为完全一致。回归覆盖：`routes::tests::root_model_router_route_*`、`self_loop` 根路径用例、`model_router_tests::root_compat_*` 与 `non_chat_tests::root_compat_serves_embeddings_*`。

Magpie 兼容根路由只服务**插件渠道与自定义渠道**，6 个原生 CLI 接管渠道和 `group` / `model-router` 路由组都不参与（`rootCompatEnabled=true` 时短根路径改由模型路由承接，见上段）：

| 方法与路径 | 说明 |
| --- | --- |
| `GET/HEAD /v1/models` | 聚合模型目录。条目 `id = "<provider>/<model>"`、`owned_by = provider`、`type = "chat"`、`modalities.output` 默认 `["text"]`、`native_endpoints` 由模型 npm 或自定义渠道端点推导、`reasoning_levels` 为 `[]`。存在账号但全部停用的渠道整条隐藏；只发布可对话模型（未声明 `outputs` 或包含 `text`）；复用插件 provider 列表的 60 秒缓存。HEAD 清空 body。 |
| `POST /v1/chat/completions` | OpenAI Chat 推理；`model` 必须是 `<provider>/<model>`。 |
| `POST /v1/responses` | OpenAI Responses 推理；模型格式同上。 |
| `POST /v1/messages` | Anthropic Messages 推理；模型格式同上。 |
| `GET/HEAD /v1/magpie/quotas` | 本地启用账号列表，条目 `{ provider, user, alias, kind: "subscription" }`；只读 `plugin-auth.json` + 账号元数据，不刷新上游、不启动 Bun。 |
| `GET/HEAD /v1/magpie/route?session=<id>` | 查询最近一次带 `X-Magpie-Session` 的推理走了哪个 `provider` / `model` / `account`；进程内最多 256 条，不持久化。缺失 `session` 返回 400 `invalid_session`，未命中返回 404 `route_not_found`。 |
| `POST /v1/magpie/notify` | **内部通知通道**（仅 Bun 宿主调用）：只接受 `POST`（其它方法 405 `method_not_allowed`），仅限本机回环连接且必须携带进程内令牌 `X-AI-Toolbox-Host-Token`（缺失、错误令牌、非回环连接，或仅携带普通用户 API Key，一律 403 `forbidden`；不写请求日志/统计）。请求体只接受 `pluginSpec`（必填非空，匹配已安装插件的 spec 或 id）、可选 `taskId`、`title`、`body`、`data`（JSON 对象）；未知字段、类型错误或载荷非法（`title` ≤120、`body` ≤2000、不能同空、`data` ≤32 KiB）返回 400 `invalid_payload`；插件未安装/停用/未声明 `tasks:notify` 返回 403；`taskId` 必须属于该插件且任务 `notifyAllowed` 为真（用户关闭时返回 200 `{ sent: false, channels: [], errors: [], reason: "disabled_by_user" }`，不发送）；成功返回 200 `{ sent, channels, errors }`。 |

根面还接受与 `/plugin/<provider>/` 共享的非对话端点（`POST /v1/embeddings`、`/v1/rerank`、`/v1/systemone`、`/v1/decisions`、`/v1/images/generations`、`/v1/images/edits`、`/v1/audio/speech`、`/v1/audio/transcriptions`、`/v1/audio/translations`、`/v1/videos`）：JSON body 或 multipart 的 `model` 必须写成 `<provider>/<model>`，只接受 `POST`（非 POST 返回 405）。它同样服务插件渠道与自定义渠道：`<provider>/<model>` 命中插件渠道时走插件能力判定（`outputs` / `decides` + provider `decide`，不可用返回 501 `unsupported_endpoint` 或 400 `invalid_request`）、插件宿主发送与账号策略，Decisions/System One 可跨协议桥接，`@ai-sdk/google` 绘图走 Gemini `generateContent`；响应同样回显 `X-Magpie-Provider` / `X-Magpie-Model`。视频任务单条路径 `/v1/videos/{id}` 也支持根面 `GET`/`DELETE`：按创建任务的 API Key 归属与 `allowed_channel_ids` 校验，并按任务记录里的渠道转发与转换响应（插件渠道按 `account_key` 固定创建账号，不轮换）；非 `GET`/`DELETE` 返回 405，跨 API Key 返回 404 `video_task_not_found`，密钥失去所属渠道权限返回 403 `api_key_channel_forbidden`。

推理请求的行为：

- 模型名在第一个 `/` 拆分，模型 id 可以继续包含 `/`；缺失、任一侧为空、使用 `group` 或 `model-router`（大小写不敏感）返回 400 `invalid_model`。
- `X-Magpie-Account` 指定该 provider 的启用账号：依次按账号 key、`user`、`email`、`display_name` 精确匹配，再做一次大小写不敏感匹配。provider 有账号列表但未命中时返回 404 `account_not_found`，**绝不静默换到其他账号**；provider 没有本地账号（无密钥渠道、自定义渠道、插件运行时缺失）时该头被忽略，禁用账号不参与匹配。
- 响应回显 `X-Magpie-Provider` 与 `X-Magpie-Model: <provider>/<model>`；后者必须是请求的复合模型，而不是供应商映射后的 `upstream_model_id`。页面插件会用它和 `/v1/magpie/route` 校验路由一致性。
- 请求体改写为供应商模型 id 后复用 `/plugin/<provider>` 的完整链路：API 密钥、渠道白名单、协议转换、账号策略（钉选账号固定 `Single`，不轮换）、请求日志与用量统计。`x-magpie-account` / `x-magpie-session` / `x-ai-toolbox-host-token` 均不会转发给外部上游；其中 `x-magpie-account` 与 `x-ai-toolbox-host-token` 也不会进入插件宿主看到的请求头（`x-magpie-session` 仍留给插件宿主提取 session，绝不外泄给供应商）。
- 鉴权与远端规则同 `/plugin/*`：开启插件 API 密钥验证后，**所有**调用（含回环与远端）都必须带有效密钥；非本机来源还必须通过全局 / 单密钥 IP 白名单，否则返回 403（`remote_auth_required` / `api_key_ip_forbidden`）或 401 `invalid_api_key`。唯一例外是 Bun 宿主托管的 `page.service`：仅在本机回环、未携带显式用户密钥、且 `X-AI-Toolbox-Host-Token` 与进程内令牌匹配时免配置放行。显式用户密钥仍按正常密钥校验并受 `allowed_channel_ids` 约束；非本机连接即使带内部令牌也不放行。`POST /v1/magpie/notify` 是更严格的内部通知通道：不适用普通 API Key，必须同时满足本机回环与 `X-AI-Toolbox-Host-Token`，否则 403 `forbidden`（服务端 Fail-Closed 下非回环且无有效 Key 的请求仍可能在更早的鉴权层返回 401），且不写入请求日志/统计。读取路由只接受 GET/HEAD，推理与非对话创建只接受 POST，视频任务单条路径 `/v1/videos/{id}` 只接受 GET/DELETE，其它方法 405。
- 读取路由（目录、配额、会话路由）不写请求日志 / 统计；根推理按正常请求记录，响应 `route_name` 统一为 `"magpie"`，`app_type` 为对应 CLI key。

## 6. 插件工具与 MCP

Provider 插件的入口可以导出 OpenCode 的 `tool` 钩子；宿主会把它们聚合成一个 Streamable HTTP MCP 服务端，供任意 Agent/CLI 调用。

```js
export default async function plugin(input) {
  return {
    tool: {
      forecast: {
        description: "查询指定城市的天气",
        args: {
          type: "object",
          properties: { city: { type: "string" } },
          required: ["city"],
        },
        async execute(args, ctx) {
          return `Weather in ${args.city}`;
        },
      },
    },
  };
}
```

- `tool` 的名字必须匹配 `^[A-Za-z0-9_-]{1,48}$`；只有 `execute` 是函数的条目会被发布。
- `args` 可以是 zod shape、zod object 或 JSON Schema；zod v3/v4 会被转换成 JSON Schema，读不出的部分降级为 `{}`。
- **`execute(args, ctx)` 的 `ctx`**：`{ sessionID: "", messageID: "", callID: "", agent, directory, worktree, abort, metadata(), ...skills }`。`agent` 是调用方 CLI key（缺省空串）；`directory` / `worktree` 是插件目录；`abort` 是 `AbortSignal`，在 10 分钟工具超时或调用方取消时中止；`metadata()` 当前为空操作；声明 `skills:read` 时附加 `skills` / `skillsError` / `readSkill`（见下）。
- 宿主为每个工具生成 MCP 名 `<插件短名>_<工具名>`：
  - 短名取包名去掉 scope/版本/git ref，去掉 `middleware-` / `opencode-` / `tools-` / `page-` / `agent-` 前缀和 `-auth` 后缀，清洗到 `[A-Za-z0-9_-]`，最多 24 字节，空则 `plugin`。
  - 全名最多 64 字节，按 UTF-8 字符边界截断；重名追加 `_2` / `_3`。
- **多模态工具结果**：`execute(args, ctx)` 可以返回字符串、普通对象（JSON 序列化）、`{ output, content? }`，或 OpenCode 风格的 `{ attachments: [{ url }] }`。`content` 数组的每个元素必须是合法 MCP content part：`{ type: "text", text }`、`{ type: "image" | "audio", data (base64), mimeType }`、`resource`、`resource_link`；`text` 块会合并成工具的纯文本字段。`attachments` 中 `data:image/...;base64,...` 或 `data:audio/...;base64,...` 的 URL 会转成 image/audio part，其它忽略。`tools/call` 的 MCP 结果在有非空 content 数组时原样返回 `{ content, isError }`，否则回退为单个 text 块。因此插件可以把截图、音频等直接返回给 MCP 客户端（图片/音频只做透传，不在宿主侧再编码）。
- **`skills:read` 权限**：在 `package.json` 的 `magpie.permissions` 或 `aiToolbox.permissions` 任一数组声明 `"skills:read"`（两个命名空间都会合并，元素先 trim）后，宿主 `init` 会为该插件的工具标记 `readsSkills: true`。执行 `tools/call` 时宿主向 Rust 请求中央 Skills 仓库中**已启用** skill 的只读列表（仅列出中央仓库内真实存在 `SKILL.md` 的条目；宿主内部条目带 `file` 路径，但该路径不会交给插件），传给插件工具的 `ctx.skills`：列表读取成功时是冻结的摘要数组 `{ name, description, source, manual }[]`（`manual` 为布尔），读取失败时 `ctx.skills` 为 `null` 且 `ctx.skillsError` 给出原因（成功时 `ctx.skillsError` 为 `""`）。同时提供 `await ctx.readSkill(name)`：只接受列表中的 `name`，由宿主按内部 `file` 路径打开对应 `SKILL.md` 并返回 UTF-8 文本，单文件上限 1 MiB（超限报错）；列表读取失败或名称不在列表内时抛错；无法按路径读取其它文件。未声明 `skills:read` 的工具拿不到 `ctx.skills` / `ctx.skillsError` / `ctx.readSkill`。工具中心「MCP 工具」页对这类插件显示 `skills:read` 标记。
- MCP 端点：`http://127.0.0.1:<gateway_port>/mcp/plugins`，兼容别名 `/mcp/magpie/tools`；`rootCompatEnabled=true` 时根路径 `POST /mcp` 也进入同一端点（受相同的 `toolScope`、回环与 Fail-Closed 约束）。支持 `initialize` / `ping` / `tools/list` / `tools/call`；无 `id` 的 notification 返回 202；`DELETE` 返回 204；其它方法 405；请求体上限 4 MiB。
- 这两个端点只接受本机 loopback 连接：即使网关监听 `0.0.0.0`，局域网请求也返回 `403 {"error":"loopback_only"}`；工具在 Bun 宿主内拥有本机完整能力，不能暴露给局域网。
- `tools/call` 在 Bun 宿主里执行，超时 **10 分钟（`TOOL_TIMEOUT_MS = 600000`）**（长耗时工具、图片/音频生成可用），结果包装为 MCP `content` + `isError`（多模态见上）。这条路径不经过 provider，不计 token，也不触发网关的模型路由。
- 没有启用的 Provider 插件时，插件工具列表为空且不会拉起 Bun；`aitoolbox plugin tools` 可以只读查看端点、工具与 `mcpServerId`。
- `aitoolbox plugin sync-tools-mcp`（L1）与工具中心的「同步到 MCP」会在中央 MCP 管理里创建/刷新 `ai-toolbox-plugins` HTTP server 并触发 `mcp_sync_all`（同步到全部支持 MCP 的 CLI）；网关端口变化后重新执行或重新点击同步。
- 工具在 Bun 宿主内拥有完整 Node 能力（与 Provider 插件相同），只安装可信插件。
- **内置搜索工具**：启用插件提供搜索源（源条目带 `execute`，即 `searches: true`）或带 `read` 的读页源时，`/mcp/plugins` 的 `tools/list` 还会追加内置工具 `web_search`（有启用的可搜索源时）与 `web_fetch`（有启用的读页源时）；纯读页源（仅 `read`，如内置 SearchX 的 GitHub 抓取）不会暴露或接受 `web_search`。如果某个插件工具已经占了同名 MCP 名，则插件工具优先、不追加内置项。两者与工具中心的运行走同一搜索聚合引擎（见 §6.1），并应用 MCP 输出预算（裁剪每条结果/页面内容、从尾部丢弃结果或按页数分摊上限）；仍超出 `mcpMaxResponseChars` 时返回工具错误而不是超长结果。`web_search` 的 `queries` 数量受 `mcpMaxQueries`（默认 3）限制，默认 limit 为 `mcpDefaultLimit`（默认 8，`fast` 串行模式受 `fastLimit` 限制）；`no_cache: true` 跳过查询缓存；同一次调用的多条 `queries` 并发执行，响应顺序与请求一致。

**带 `skills:read` 与多模态返回的最小工具示例**（`package.json` 的 `magpie.permissions` 或 `aiToolbox.permissions` 含 `"skills:read"`）：

```js
const PNG_1X1 =
  "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";

export default async function plugin(input) {
  return {
    tool: {
      summarize_skill: {
        description: "读取指定 skill 的 SKILL.md，并返回文本摘要与一张示例图片",
        args: {
          type: "object",
          properties: { skill: { type: "string", description: "要读取的 skill 名称" } },
          required: ["skill"],
        },
        async execute(args, ctx) {
          if (!ctx.skills) throw new Error(`Skills 列表不可用：${ctx.skillsError}`);
          const text = await ctx.readSkill(args.skill); // 只接受 ctx.skills 中列出的 name
          const summary = `已读取 ${args.skill}（${text.length} 字符）`;
          return {
            output: summary,
            content: [
              { type: "text", text: summary },
              { type: "image", data: PNG_1X1, mimeType: "image/png" },
            ],
          };
        },
      },
    },
  };
}
```

### 6.1 搜索 / 读页 hooks、聚合引擎与工具中心

Provider / 带宿主入口的插件可以导出 `search` hook 对象，为 AI Toolbox 增加网络搜索 API 与读页能力。宿主 `init` 时 `host.js::searchList` 收集这些声明，`host.js` 提供 `search` / `read` 两个 RPC：

```js
export default async function plugin(input) {
  return {
    auth: [{ method: "oauth", /* ... */ }], // 可选：用 auth: "<provider>" 复用同插件的已登录账号
    search: {
      // id 匹配 ^[a-z0-9][a-z0-9-]{0,31}$
      brave: {
        name: "Brave Search",
        keysURL: "https://api.search.brave.com/app/keys", // https?://，可选
        keyOptional: false, // 允许无 key 调用
        key: false,         // 声明该源本身无需 API Key（host 输出 noKey: true）
        url: false,         // true 表示还需用户提供 API 基址（needURL）
        // auth: "my-provider", // 用同插件 auth hook 登录的 provider 账号（账号授权，不再用 key）
        async execute({ query, count, key, url }, ctx) {
          // 返回 [{ title, url, text?, age? }] 或 { results: [...] }；
          // age 可取 age / date，text 可取 text / content / snippet。
          return [{ title: "Example", url: "https://example.com", text: "摘要" }];
        },
        async read({ url, key, base }, ctx) {
          // base 是 execute 使用的 API 基址（声明 url 时为用户提供的地址）
          // 返回字符串，或 { title?, url?, text | content | markdown }
          return { title: "Example", text: "正文..." };
        },
      },
    },
  };
}
```

- 声明由宿主 `host.js` 校验：`id` 匹配 `^[a-z0-9][a-z0-9-]{0,31}$`，必须有 `execute` 或 `read` 函数；`name` 缺省用 `id`；`keysURL` 仅保留 `http(s)://`；`key: false` 输出 `noKey: true`（与 `keyOptional: true` 分开保留：`noKey` 表示源本身不收 Key，`keyOptional` 表示 Key 可省略；Rust 侧 `SearchSource.key_optional = key_optional || no_key`，共享「免 Key 即就绪」语义，`no_key` 单独保留给 UI）；`url: true` 在列表中显示为 `needUrl`（需要用户提供 API 基址）；导出 `execute` 则 `searches: true`（参与 web 搜索），导出 `read` 函数则 `reads: true`（读页能力）。纯读页源（只有 `read`，如内置 SearchX 的 `github`）的 `searches` 为 `false`，不参与任何模式的 `web_search`，即使被显式 `channels` 指定也会被忽略。
- 可选的源默认值：`defaultModes: ["full"]`（只参与指定模式；缺省/无合法项时为全部三种模式）、`defaultFallbackOnly: true`（未保存用户覆盖前默认仅兜底）、`readPriority: true`（未显式写入 `fetchOrder` 时读页排序排在通用 fetch 顺序前面；写入 `fetchOrder` 后尊重显式位置）。用户保存的 `PluginSearchSourceConfig` 覆盖仍然优先。
- 运行超时：每个搜索/读页调用默认 `60 s`（宿主或路由传入 `ms <= 0` 时按 60 秒），超时以错误结束（`no answer in time`）。
- **钩子 `ctx`**：`execute({ query, count, key, url }, ctx)` 与 `read({ url, key, base }, ctx)` 的 `ctx = { directory, worktree, abort }`；声明 `auth: "<provider>"` 的源额外提供 `ctx.getAuth()`（返回当前账号凭据副本，必要时先续期，续期等待计入本次超时）。`abort` 在本次调用超时（默认 60 秒）时中止。
- **读页正文截断**：读页源返回的单页正文超过 8000 字符会被截断（`ROUTER_MAX_CONTENT_CHARS = 8_000`）后参与融合与返回；单条查询超过 4000 字符（`MAX_QUERY_CHARS`）按校验拒绝。
- **上游拒绝语义**：`execute`/`read` 抛出带十进制整数 `status`（`300 <= status < 600`，如 401/402/403/429）的异常表示该 API 拒绝了当前 key/账号：宿主返回 `{ status, error, retryAfter }`（`retryAfter` 取异常上的 `retryAfter` 字符串化）而不是普通失败；路由把它记为该通道错误（错误文本带 HTTP 状态与 retry-after）。其它异常是普通通道失败。
- **`auth: "<provider id>"` 账号模式**：该 `provider` 必须由**同一插件**的 `auth` hook 签入；该搜索源不使用 key，而是使用该 provider 已启用账号列表中的账号（由宿主按搜索源的首个启用账号选择，一轮只用一个账号，不会自动切换其他账号）。`ctx.getAuth()` 返回该账号凭据副本（必要时先续期）；续期等待计入本次搜索超时。拒绝只记在搜索侧，不影响该账号用于模型请求。
- 聚合配置保存在 `PluginSettings.search_config`（只由 `store::save_search_config` / 命令 `plugins_save_search_config` 写入，通用 `save_plugin_settings` 保留），保存时 `normalize_search_config` 校验并 clamp 数值，变更路由/缓存配置会清空进程内查询缓存。默认值：`defaultMode: "balanced"`、`defaultLimit: 20`、`fastLimit: 10`、`fastTimeoutSecs: 5`、`cacheEnabled: true`、`cacheTtlSecs: 300`、`cacheMaxEntries: 500`、`mcpMaxResponseChars: 50_000`、`mcpMaxContentChars: 1_500`、`mcpMaxFetchContentChars: 10_000`、`mcpMaxQueries: 3`、`mcpDefaultLimit: 8`、`fetchOrder: []`、`sources: []`。每个新发现的源默认启用、`order` 追加在当前最大 order 之后、超时 `15 s`；`fallbackOnly` 取插件的 `defaultFallbackOnly`、`modes` 取插件 `defaultModes` 过滤合法值（无合法值时全部三种模式）；`sourceKey` 格式为 `<pluginId>:<searchId>`（插件显示 id + search id），用户覆盖按 `sourceKey` 存于 `sources[]`（`enabled` / `fallbackOnly` / `order` / `timeoutSecs` / `modes`；`timeoutSecs` clamp 1–120，`modes` 只能含 `fast` / `balanced` / `full`，重复 sourceKey 或非法 mode 报错）。`PluginSearchSourceView` 含 `searches`（默认 `true` 以兼容旧数据）、`readPriority` 与 `noKey`（默认 `false`）。
- **内置 SearchX 插件（`builtin:search-x`）**：应用内嵌官方插件 `@ai-toolbox/search-x`（`tauri/resources/builtin_plugins/search-x/`，零第三方依赖），安装时物化到 `<app_data>/plugins/builtin-plugins/search-x` 并归为 `kind = Provider`，带自定义配置页 `magpie.page.id = "config"`（`page.html`）。仅含 8 个渠道：Exa、Tavily、Firecrawl、TinyFish、Keenable（`/v1/search` 搜索与 `/v1/fetch` 读页，抓取 403 不停用 Key）、SearXNG（默认仅 full、无需 Key）、Grok（默认仅兜底、需 Base URL 与 Key）与 GitHub 专项读页（仅 `read`、`readPriority: true`、`keyOptional: true`，未配置 options 时默认匿名启用；只接受 `github.com/<owner>/<repo>` 的 issue / pull / `releases/latest` / `releases/tag/<tag>` 链接，其余 URL 抛 `unsupported: not a GitHub issue/PR/release URL` 让路由静默降级到普通读页源）。配置保存在插件 options 的 `channels.<exa|tavily|firecrawl|tinyfish|keenable|searxng|grok|github>` 下（`enabled`、`keys`、`strategy` 等），由插件自带配置页通过 `magpie.options.get/set` 读写；只有已启用且配置完整的渠道才注册到 `hooks.search`。每个渠道内置按 `search-x` 语义实现的 KeyPool（`round_robin` / `random` / `failover`；401/403 禁用，Firecrawl 与 Keenable `/v1/fetch` 的 403 除外；429 冷却 60 秒；402/432 余额耗尽冷却 1 小时；连续 5 次 5xx/网络失败冷却 5 分钟；多 Key 时对 401/402/403/429/5xx 换 Key 重试一次）。内置插件在市场中不以 `builtinAgentId` 标识，而用 `package = installSpec = "builtin:search-x"`、`kind = "provider"`，安装/卸载/刷新走 `installer` 的 `builtin` source 分支；Control API 脱敏会把 `channels.<id>.keys` 字符串数组逐项替换为 `***` 并保留数组长度。
- **三种路由模式**（对齐 `search-x`）：
  - `fast`：按 `order` 串行尝试参与 `fast` 且未标记仅兜底的主源；每次尝试超时取 `min(source.timeoutSecs, fastTimeoutSecs)`，有效 limit 为 `min(limit, fastLimit)`；首个返回至少一条有效结果的源即胜出，不再尝试后续源。源必须已启用且在自己的 `modes` 中包含 `fast` 才会参与。
  - `balanced`（默认）与 `full`：并发调用所有参与对应模式（源 `modes` 包含该模式）且非仅兜底的主源（每个源独立的 `timeoutSecs` 超时），单查询结果限制为 `limit`（clamp 1–100）；把各源结果做 **Reciprocal Rank Fusion**（`k = 60`，每条结果得分 `1/(60+rank)`，同源内重复 URL 只取首次排序）并合并：URL 先去跟踪参数/fragment（`utm_*`、`fbclid`、`gclid`、`spm` 等），再规范化去重（忽略 scheme、`www.` 前缀、尾斜杠与 fragment，保留端口/path 大小写/业务 query 参数并排序）；同一 URL 的 `sources` 取并集、`content`/`title` 取更长者、`publishedAt` 取首个非空，按降序 score 排序（同分保持首次出现顺序）。两种模式的路由逻辑相同，区别仅在源各自参与哪些模式。
  - **仅兜底（`fallbackOnly`）**：不参与主源并发/串行；仅当所有主源都失败或返回空结果时，才按 `order` 串行尝试开启该模式且启用的仅兜底源（`fast` 模式同样受 `fastTimeoutSecs` 限制），直到有结果。
  - **显式 `channels` 覆盖**：请求给出非空 `channels` 时绕过模式选择，只在列出的已启用源里并行执行（条目匹配 `sourceKey` 或仅 `searchId`，不看源 `modes`，去重）；结果仍为空时再按 `order` 串行尝试未在该列表中的启用仅兜底源。显式覆盖不受 `fastLimit` / `fastTimeoutSecs` 限制（`fast` 串行收紧只在无 `channels` 的 fast 模式生效）；单次请求最多 20 个查询。
- **查询缓存**：缓存键为 `query \x1f scope \x1f limit`（scope 为模式名或排序去重后的 channels 列表）；仅当 `cacheEnabled && !noCache` 时读取；只缓存 `results` 非空且 `errors` 为空的结果，TTL `cacheTtlSecs`、最多 `cacheMaxEntries` 条（超限淘汰最早过期项）；缓存命中时 `query.cached = true`、`elapsedMs = 0`、`channelElapsedMs` 清空。同一次搜索请求的多条 `queries` 并发执行（每条独立走缓存查询与回写），响应 `queries` 顺序与请求严格一致。`plugins_clear_search_cache`（或工具中心「清空缓存」）清空并返回 `cleared` 数。
- **读页 (`web_fetch`)**：只接受带主机的公网 `http://` / `https://` URL——同步守卫拒绝 userinfo、`localhost` / `*.localhost` / `*.local` / `*.internal` / `*.home.arpa` 等内网域名及私网/回环/链路本地/CGNAT/保留/文档/组播 IPv4 与 IPv6 字面量（含 IPv4-mapped 与 NAT64）；单次 1–10 个 URL 并发抓取，并在调用任何 `read` 源前对全部非 IP 字面量主机并发做真实 DNS 解析（5 秒超时），要求每个主机至少解析出一个地址且全部地址为公网，任一 URL 同步或 DNS 校验失败则整个请求直接返回错误。请求不带 `channels` 时，候选顺序为「未在 `fetchOrder` 显式列出的 `readPriority` 专项源（按 `order` 升序）→ `fetchOrder` 显式列出的启用可读源（可包含 `sourceKey` 或 `searchId`，按用户顺序）→ 其余未列出的普通可读源（按 `order` 升序）」；显式写入 `fetchOrder` 的 `readPriority` 源尊重其显式位置。每个 URL 依次尝试候选源（按源 `timeoutSecs` 超时）：返回空内容视为失败继续；`readPriority` 源抛出以 `unsupported:` 开头的错误（例如 GitHub 专项源收到普通网页链接）视为不适用该 URL，静默跳过并继续下一个源，仅在没有任何源成功时才汇总该错误；记录目前最长的结果，内容达到 `100` 字符即停止尝试后续源（避免 SPA 仅返回导航文本误判成功）；全部失败时页面带 `error` 字段，`content` 为空。`plugins_run_web_fetch` 不经过查询缓存，也不受 MCP 预算裁剪（预算只在 MCP `web_fetch` 工具层应用）。
- **前端工具中心**：`/plugins/tools`（侧栏「工具中心 / Tools」，`Wrench` 15px，徽标数 = 搜索源数 + 插件 MCP 工具数，静默获取，失败清零不影响页面）包含两个声明式标签页 `search`（「网络搜索」，`Globe`）与 `mcp`（「MCP 工具」，`Wrench`），由 `PluginToolsCenterView.tsx` 的 `PLUGIN_TOOL_TABS` 注册表声明，后续类型（识图 / 生图 / 语音 / 文档等）在此追加。子路由 `/plugins/tools` 与 `/plugins/tools/:toolTab`（`getPluginsToolsPath` / `getPluginsToolTabPath` / `resolvePluginToolTabFromPath`，未知 `toolTab` 回落 `search`；`/plugins/tab/tools/...` 同理解析但 `resolvePluginTopTabKeyForPath` 为 null，归右上角插件入口）；`PluginsPage` 懒挂载并按管理 Tab 保活。网络搜索页：顶部单行状态条（网关状态、`/mcp/plugins` 端点复制、同步到 MCP、测试搜索打开右侧 `Drawer`、清空缓存、刷新）；Section A 搜索源全宽紧凑表格（名称/插件、`搜索`/`读页` 能力 chip、fast/balanced/full 模式开关、仅兜底、优先级上下移、超时秒数、启用、打开插件选项与单源测试）；Section B 聚合路由/缓存/MCP 预算表单 + 保存（脏检测，保存成功清空缓存）；右侧抽屉实时运行 `web_search`（queries 多行、mode、limit、channels、noCache）与 `web_fetch`（URL 多行、channels），展示 `channelElapsedMs`、缓存命中、截断、融合结果、逐通道错误（用 `InlineNotice`，禁止 antd `<Alert>`）。搜索源行的来源 meta 区（`.sourceMetaRow`）对 `noKey: true` 的源显示紧凑「无需密钥」徽标（`.keylessBadge`，Tooltip `plugins.tools.search.noKeyHint`，文案 `plugins.tools.search.noKeyBadge`；当前不在工具中心渲染逐源 Key/URL 输入框，配置在插件自己的选项页）；`searchToolsHelpers` 另导出 `sourceIsKeyless`（`noKey === true`）、`sourceReadyWithoutKey`（`noKey || keyOptional`）与 `sourceNeedsKey` 供 UI 判断。MCP 工具页：复用 `plugins_list_tools` / `plugins_sync_tools_mcp_server`，展示工具 MCP 名、来源插件、描述与 `skills:read` 标记，端点复制与「同步到全部 CLI」。
- **Tauri IPC 契约**（`web/services/pluginsApi.ts`）：`plugins_list_searches` → `PluginSearchListingView { sources[], cacheEntries, endpointUrl, gatewayRunning, mcpServerId, mcpSynced }`（每个 source 含 `searches` / `readPriority` / `noKey` 等）；`plugins_get_search_config` / `plugins_save_search_config { config }` → `PluginSearchConfig`；`plugins_clear_search_cache` → `{ cleared }`；`plugins_run_web_search { request: { queries, mode?, channels?, limit?, noCache? } }` → `PluginWebSearchResponse { mode, queries: [{ query, results: [{ title, url, content, publishedAt?, sources, score }], channels, channelElapsedMs, cached, elapsedMs, errors: [{ channel, error }], truncated, omittedResults }], elapsedMs }`；`plugins_run_web_fetch { request: { urls, channels? } }` → `PluginWebFetchResponse { pages: [{ url, title?, content, channel?, elapsedMs, truncated, error? }], elapsedMs, truncated, omittedPages }`；`plugins_list_tools` → `PluginToolsSummaryDto { endpointUrl, aliasUrl, gatewayRunning, mcpServerId, tools[] }`；`plugins_sync_tools_mcp_server` → `serverId`。`plugins_page_bridge_set_options`（插件页面 `magpie.options.set`）保存并重载运行时后同样 emit `plugins-changed`（payload `{ id }`）。Discover 时若没有任何启用的宿主入口插件（provider / hooks / host task），`list_searches` 直接返回空表而不拉起 Bun。

## 7. 编写数据源读取器（Reader）插件

数据源读取器让插件以只读方式枚举和读取某个 CLI 保存在本机的会话转录或标签目录。它是短命、单作业的 sidecar worker：宿主启动进程，通过 stdin/stdout 的行分隔 JSON 协议发请求，作业完成后退出。纯 Reader / Tab 扩展插件不依赖 Bun；`runtime: "node"` 使用本机 Node.js，`runtime: "binary"` 直接执行包内可执行文件，只有 `runtime: "bun"` 需要 Bun。

### 7.1 清单

`package.json` 使用 `aiToolbox.readers`（不是 `magpie.readers`）：

```json
{
  "name": "my-reader-plugin",
  "version": "0.1.0",
  "aiToolbox": {
    "readers": [
      {
        "id": "qoder-transcripts",
        "protocolVersion": 1,
        "runtime": "node",
        "entry": "reader/worker.js",
        "capabilities": ["discover", "stat", "read"],
        "supports": [
          { "sourceKind": "transcript", "tools": ["qodercli", "qodercli_cn"] }
        ]
      }
    ]
  }
}
```

| 字段 | 约束 |
| --- | --- |
| `id` | `^[a-z0-9][a-z0-9-]{0,39}$`；单包最多 32 个 reader，包内唯一 |
| `protocolVersion` | 必须是 `1` |
| `runtime` | `node` / `bun` / `binary` |
| `entry` | 包内相对路径，使用 `/`；禁止绝对路径、盘符、反斜杠、`..` 与逃逸符号链接 |
| `capabilities` | `discover` / `stat` / `read` 的非空子集，至少 1 个；`range_read` 不写进清单，只能由 worker 在 `initialize` 响应里声明 |
| `supports` | 至少 1 项；`sourceKind` 匹配 `^[a-z0-9][a-z0-9_-]{0,39}$`；`tools` 声明该来源可服务的工具键，省略或空数组表示不限制 |

只有 `aiToolbox.readers`（或 `aiToolbox.tabs` / `aiToolbox.gatewayWidgets` / `aiToolbox.tray` / 合法 `magpie.privacyModels` launcher / 合法 `magpie.privacyRules` 规则包）、没有 provider / middleware / hooks / agent 入口的包会被识别为 `PluginKind::Extension`；纯合法 `magpie.privacyModels` launcher 或 `magpie.privacyRules` 规则包包同样归入 `PluginKind::Extension`（`is_page_only() == true`），安装本身不会启动或下载 Bun，运行时是否用 Bun 取决于每个 reader 声明的 `runtime`（规则包由数据脱敏运行时按需启动）。声明非法 reader 且没有其它可用能力时，安装会失败并逐条点名；混合包里的非法 reader 项会被跳过，其余能力照常安装。自定义顶栏 Tab、网关首页组件与系统托盘菜单的完整清单、Bridge API 见 §8。

### 7.2 协议 v1

宿主为每个作业启动一个 worker，`initialize` 时把声明的根目录写进 `params.roots`：

```json
{"rootId":"root-0","path":"/path/to/.qoder/projects","mode":"dir"}
```

`mode` 为 `dir` 时 `relPath` 相对该目录；为 `file` 时根本身就是一个文件。

请求与响应都是一行一个 JSON 对象，末尾带 `\n`。响应必须回显相同的 `v` 与 `id`。成功帧示例：

```json
{"v":1,"id":1,"event":"initialize","protocolVersion":1,"capabilities":["discover","stat","read"]}
{"v":1,"id":2,"event":"discover","entries":[{"rootId":"root-0","relPath":"a/b.jsonl","size":2048,"mtimeNanos":1700000000000000000}],"complete":true}
{"v":1,"id":3,"event":"stat","size":2048,"mtimeNanos":1700000000000000000}
{"v":1,"id":4,"event":"read_start","size":2048,"mtimeNanos":1700000000000000000}
{"v":1,"id":4,"event":"read_chunk","seq":0,"offset":0,"b64":"..."}
{"v":1,"id":4,"event":"read_end","totalBytes":2048,"sha256":"<hex>"}
{"v":1,"id":5,"event":"shutdown"}
```

失败帧：

```json
{"v":1,"id":2,"error":{"code":"permission_denied","message":"..."}}
```

操作与字段：

- `initialize`：参数 `{ "roots": [...] }`；响应必须带 `protocolVersion`（必须为 1）与 `capabilities`（字符串数组）。除清单声明的 `discover` / `stat` / `read` 外，worker 可额外声明 `range_read`：声明后宿主会在 `read` 请求里带 `offset` / `maxBytes`，并要求 `read_start` 回传与请求一致的 `rangeStart`（以及文件全量 `totalSize`）；未声明的旧 v1 worker 仍收到整文件读取请求，由宿主跳过前缀，无需改协议。握手预算 5 秒。
- `discover`：参数 `{ "rootId", "extensions": ["jsonl", ...], "cursor"? }`；`entries[]` 每项至少 `relPath`、`size`、`mtimeNanos`，可选 `rootId`（若给出必须与请求一致）与 `fileId`。每页最多 500 项；`complete=false` 时必须给 `nextCursor`，宿主原样回传，禁止重复游标；单次 `discover` 总计最多 50,000 项。`extensions` 只是提示，最终文件筛选仍由宿主按工具规则执行。
- `stat`：参数 `{ "rootId", "relPath" }`；响应 `size`、`mtimeNanos`，可选 `fileId`。
- `read`：参数 `{ "rootId", "relPath", "maxBytes" }`；先回 `read_start`（`size`、`mtimeNanos`、可选 `fileId`），再按顺序回若干 `read_chunk`，最后 `read_end`。`seq` 从 0 递增；`offset` 必须等于此前字节数总和；`b64` 是标准 base64，单块解码后 ≤ 64 KiB；`read_end.totalBytes` 必须等于 `read_start.size`，`sha256` 是整个文件的小写 hex SHA-256。单文件上限来自运行时设置 `readerMaxFileSizeMb`（默认 256 MiB，`0` 表示不限制）；不限制时宿主透传 `maxBytes = 9007199254740991`（`Number.MAX_SAFE_INTEGER`），worker 原有 `size > params.maxBytes` 判断可原样保留。任何不连续、超限或哈希不匹配都会让宿主终止作业。worker 在 `initialize` 声明 `range_read` 后，`read` 参数额外携带 `offset`，`maxBytes` 表示该段上限；`read_chunk.offset` 仍从 0 开始（段内相对），`read_end.totalBytes` 等于 `read_start.size`（段大小），SHA-256 也只覆盖该段；`read_start` 可回传 `totalSize`（缺省回退 `size`）与 `rangeStart`，其中 `rangeStart` 必须等于请求 `offset`，否则报 `protocol_error`。
- `progress`：可选保活帧，格式 `{ "v": 1, "id": <当前请求 id>, "event": "progress", "phase"?, "processed"?, "total"?, "message"? }`。它只刷新 `idle` 静默计时器，不延长作业总预算或调用方 `CallDeadline`；单次操作最多 1000 帧，超限按 `resource_limit` 终止。
- `shutdown`：无参数；回 `shutdown` 后 worker 应自行退出，宿主最多等待 2 秒再终止进程。

约束：

- **单作业串行、无多路复用**：同一时刻只有一个未完成请求；`read_chunk` / `read_end` 共用 `read` 请求的 `id`。不要并发读取多个文件，也不存在 credit 窗口。
- 单行（含换行）≤ 256 KiB；stderr 最多保留 32 KiB 到诊断日志。日志只写 stderr，stdout 只能输出协议帧。
- 超时：握手 5s、退出 2s 固定；空闲（帧间静默）与单作业总时长来自运行时设置 `readerIdleTimeoutSecs` / `readerJobTimeoutSecs`（默认 60s / 1800s，作业超时 `0` 表示不限制，空闲始终为 10–600s 的挂死兜底）。超时、崩溃或协议违规会终止 worker，并报 `timeout` / `worker_crashed` / `protocol_error`。
- 失败恢复：单文件超限、截断或 SHA-256 校验失败时宿主销毁旧 worker、把该文件记失败，**绝不回退宿主原生盘读**；同一作业的后续文件会按需重建干净 worker（单作业最多 3 次，`shutdown()` 或安装/禁用/重载取消后不再重建）。多 root 中单个 root 返回 `not_found` 视为空源，不影响同一工具其他有效 root；`permission_denied` 等真实失败仍会中止该工具。
- 所有宿主 I/O（SQLite `busy_timeout` / `progress_handler`、原生目录与文件读、Reader 操作）都继承调用方剩余 `CallDeadline`；插件的单页 JS 预算不会豁免宿主 I/O 的超时。
- 环境只透传 `PATH`、`HOME`、`USERPROFILE`、`SYSTEMROOT`、`TEMP`、`TMP`、`TMPDIR`、`LANG`、`LC_ALL`；cwd 是插件包根目录。worker 不会继承 API Key、token 或宿主环境变量。
- 路径边界：`relPath` 必须是正斜杠相对路径，禁止空段、`.`、`..`、绝对路径、盘符、反斜杠、控制字符与超过 1024 字节；worker 不得读取声明根之外的路径。
- 只读：除读取声明根下的文件外，不要写文件、改数据库或联网。宿主只通过 `discover` / `stat` / `read` 取数据。

错误码是稳定协议：`permission_denied`、`not_found`、`invalid_path`、`unsupported`、`protocol_error`、`resource_limit`、`timeout`、`cancelled`、`runtime_missing`、`worker_crashed`、`source_truncated`。未知 code 会被当成 `protocol_error`。

### 7.3 最小 Node worker

```js
import fs from "node:fs";
import path from "node:path";
import crypto from "node:crypto";

let roots = new Map();

process.stdin.setEncoding("utf8");
let buffer = "";
process.stdin.on("data", (chunk) => {
  buffer += chunk;
  let newline;
  while ((newline = buffer.indexOf("\n")) >= 0) {
    const line = buffer.slice(0, newline);
    buffer = buffer.slice(newline + 1);
    if (line.trim()) handle(JSON.parse(line));
  }
});

function reply(id, payload) {
  process.stdout.write(JSON.stringify({ v: 1, id, ...payload }) + "\n");
}

function handle(request) {
  const { id, op, params = {} } = request;
  try {
    if (op === "initialize") {
      roots = new Map(params.roots.map((root) => [root.rootId, root]));
      reply(id, {
        event: "initialize",
        protocolVersion: 1,
        capabilities: ["discover", "stat", "read"],
      });
    } else if (op === "discover") {
      const root = roots.get(params.rootId);
      if (!root) throw new Error("unknown root");
      const entries = [];
      walk(root.rootId, root.path, root.path, entries);
      reply(id, { event: "discover", entries, complete: true });
    } else if (op === "stat") {
      const file = resolve(params.rootId, params.relPath);
      const stat = fs.statSync(file);
      reply(id, {
        event: "stat",
        size: stat.size,
        mtimeNanos: Math.floor(stat.mtimeMs * 1_000_000),
      });
    } else if (op === "read") {
      readFile(id, params);
    } else if (op === "shutdown") {
      reply(id, { event: "shutdown" });
      process.exit(0);
    } else {
      throw new Error(`unknown op ${op}`);
    }
  } catch (error) {
    reply(id, { error: errorPayload(error) });
  }
}

function errorPayload(error) {
  const code =
    error?.code === "ENOENT"
      ? "not_found"
      : error?.code === "EACCES"
        ? "permission_denied"
        : "protocol_error";
  return { code, message: String(error?.message ?? error) };
}

function walk(rootId, rootPath, dir, entries) {
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) {
      walk(rootId, rootPath, full, entries);
    } else if (entry.isFile() && entry.name.endsWith(".jsonl")) {
      const stat = fs.statSync(full);
      entries.push({
        rootId,
        relPath: path.relative(rootPath, full).split(path.sep).join("/"),
        size: stat.size,
        mtimeNanos: Math.floor(stat.mtimeMs * 1_000_000),
      });
    }
  }
}

function resolve(rootId, relPath) {
  const root = roots.get(rootId);
  if (!root) throw new Error(`unknown root ${rootId}`);
  return path.join(root.path, ...relPath.split("/"));
}

function readFile(id, params) {
  const file = resolve(params.rootId, params.relPath);
  const data = fs.readFileSync(file);
  const stat = fs.statSync(file);
  reply(id, {
    event: "read_start",
    size: data.length,
    mtimeNanos: Math.floor(stat.mtimeMs * 1_000_000),
  });
  const chunkSize = 48 * 1024;
  for (let offset = 0, seq = 0; offset < data.length; offset += chunkSize, seq += 1) {
    reply(id, {
      event: "read_chunk",
      seq,
      offset,
      b64: data.subarray(offset, offset + chunkSize).toString("base64"),
    });
  }
  reply(id, {
    event: "read_end",
    totalBytes: data.length,
    sha256: crypto.createHash("sha256").update(data).digest("hex"),
  });
}
```

真实实现还应检查 `params.maxBytes`、跳过符号链接，并把 `discover` 分页；示例为了可读性一次性返回全部条目。

### 7.4 自动路由、探测与运行边界

- **插件启用状态是唯一开关**：启用插件的 reader 在其 `supports[].tools` 中精确声明的每个 `(toolKey, sourceKind)` 自动生效，无需也不存在单独的绑定记录。桌面「插件中心 → 运行环境 → 数据源读取器」只读展示每个 reader 的插件启用状态、运行时可用性与精确目标状态（生效 / 冲突 / 未启用 / 不支持）；CLI 用 `reader list` 查看同样的状态，`reader probe` 做一次只读握手与抽样发现（`aitoolbox reader probe --plugin-id <ID> --reader-id <ID> [--tool <TOOL_KEY> --source-kind <KIND>] [--limit <N>]`，`--limit` 是抽样发现的条目上限，默认 20，clamp 到 1–200）。
- 自动路由顺序按已安装插件的显示顺序（`sortOrder`，未设置时按安装时间）；同一目标被多个启用插件精确声明时，第一个生效，后面的标记为 `shadowed` 并给出 `shadowedByPluginId`。通配声明（`*` / `agent:*`）和空 `tools` 既不会自动接管，也不能作为 `reader probe` 的探测目标。
- 禁用插件即恢复宿主内置读取器。生效 reader 启动失败时，导入、费用核查与重建按失败处理并计入错误，**绝不回退到宿主进程读取**。
- `transcript` 是普通会话转录树，宿主按工具规则（扩展名、文件名、SHA-256 与用量解析）继续处理文件内容；reader 只负责枚举和按字节读取。当前宿主支持矩阵：
  - **内置 `transcript`**：`qodercli`、`qodercli_cn`、`claude`、`gemini`；
  - **内置 `dynamic_model_labels`**：`qodercli`、`qodercli_cn`；
  - **动态插件 CLI**：`agent:<id>` 的 `transcript`，前提是该 agent 已安装并启用，且 `sessions.roots` 至少包含一个 `kind: "dir"` 的根；`agent:<id>` 下的其他 `sourceKind` 一律拒绝。数据库型来源与需要合并多来源的工具（Hermes / OpenCode / OpenClaw / Qwen Code / Antigravity 等）仍只走宿主内置读取器。
- `supports[].tools` 匹配大小写不敏感：只有精确的工具键参与自动路由与带目标的 `reader probe`（对 `agent:<id>` 也必须写精确 id），通配 `"agent:*"` / `"*"` 与空数组均不参与自动路由，也不能作为目标被探测。
- `dynamic_model_labels` 目前只用于 Qoder CLI（`qodercli` / `qodercli_cn`）：reader 需要暴露名为 `dynamic_model_labels` 的文件根，宿主会在每个作业中读取一次 `dynamic-texts.json` 并缓存。该目标没有生效 reader 时仍由宿主直接读该文件。
- 运行时解析绝不自动下载：`node` 依次使用插件设置里的 `readerRuntimes.node` 与本机 `node`；`bun` 使用既有 Bun 运行时（`bunManualPath` / 托管目录 / PATH）；都找不到时报 `runtime_missing`。`binary` 的 `entry` 必须本身可执行。
- Reader 限额与超时是全局插件运行时设置，通过「插件中心 → 运行环境」页或 `aitoolbox plugin settings` 修改，保存后对下一次同步、重建或探测立即生效，无需重启应用：
  - `readerMaxFileSizeMb`（`--reader-max-file-mb <MB>`）：单文件上限，默认 256 MiB；`0` 表示不限制，非零只接受 16–4096。不限制时宿主向 v1 worker 透传 `maxBytes = 9007199254740991`（`Number.MAX_SAFE_INTEGER`），worker 可保留原有的 `size > params.maxBytes` 判断。
  - `readerJobTimeoutSecs`（`--reader-job-timeout-secs <SECS>`）：单次作业总时长，默认 1800 秒；`0` 表示不限制，非零只接受 60–7200。
  - `readerIdleTimeoutSecs`（`--reader-idle-timeout-secs <SECS>`）：帧间静默超时，默认 60 秒，只接受 10–600，不能为 0；它是作业总时长不限制时唯一的挂死兜底。
  - 越界值和非整数在授权弹窗前返回 400，不会静默 clamp；人类可读输出把 `0` 标注为 `unlimited`。
- `aitoolbox reader runtime-probe node|bun [--path <PATH>]` 是 L0 只读：只验证运行时可执行文件，不保存设置、不启动 worker、不写数据库。省略 `--path` 或传空串时按 reader 的真实解析顺序探测（`node` 只看系统 PATH；`bun` 走手动路径 → 应用托管目录 → 系统 PATH），以 5 秒超时执行 `<path> --version`，并清理 `NODE_OPTIONS` / `BUN_OPTIONS` / `LD_PRELOAD` / `DYLD_INSERT_LIBRARIES`。返回 `{ ok, version, resolvedPath, source, error }`，失败仍是 200 + `ok:false`。
- 一个 reader 作业只服务一个调用方；`discover` 与 `read` 返回的文件路径会经过校验和逐段拼接，worker 不能通过 `..`、绝对路径或反斜杠逃出声明根。
- **能力隔离重载**：安装、启用/禁用、卸载或修改选项时，若 Bun 宿主的 `{ plugins, options }` 签名未变，纯 Reader / 纯 Agent / 纯 rquickjs 中间件 / 纯 Page / 纯 Panel 插件变更 **0 次 Bun 重启**，在途流不中断；单插件变更只取消该插件自己的 Reader worker。Bun 确实需要重启时，先最多等待 5 秒排空在途请求，超时才强制重启；没有可服务的宿主插件时直接停止，不会拉起空宿主。

### 7.5 自定义 CLI Agent（`magpie.agent`）：接入会话浏览、用量采集与 Reader 桥接

`magpie.agent` 包可以把 AI Toolbox 尚未原生接入的 CLI 变成一个动态 CLI（运行时键 `agent:<id>`）。宿主用进程内 `rquickjs` 只执行 `agent` 定义与会话解析函数，文件读写由 Rust 完成，不依赖 Bun。声明 `sessions` 后，同一个包还能提供：

- 会话浏览：列表、详情、搜索（`listSessions` / `loadSessionMessages` / `searchSessions`）；
- 会话用量采集：把 CLI 自己记录的 token/费用导入 Gateway 账本（`collectSessionUsage`）；
- 与 `aiToolbox.readers` 组合：当日志加密或采用专有二进制格式时，用 Reader 接管目录读取。

#### 7.5.1 清单与入口

最小包结构：

```text
my-cli-agent/
├── package.json
└── agent.js
```

`package.json`：

```json
{
  "name": "my-cli-agent",
  "version": "0.1.0",
  "type": "module",
  "magpie": {
    "name": "My CLI",
    "agent": "./agent.js"
  }
}
```

- `magpie.agent` 可以是字符串，或 `{ "entry": "..." }` / `{ "path": "..." }`；必须是包内相对路径，禁止绝对路径、反斜杠和 `..`。省略路径（`true` 或空对象）时宿主自动查找 `*.agent.js` / `*.agent.mjs`。
- 单文件 `*.agent.js` / `*.agent.mjs` 也可以直接安装，本身就是完整包。
- 只有 `magpie.agent`、没有 provider / middleware / hooks / page / reader 入口的包会被识别为 `PluginKind::Agent`，安装与运行都不启动 Bun。
- 入口必须导出 `agent` 对象（`export const agent = { ... }`）。`agent.id` 必须匹配 `^[a-z0-9][a-z0-9_-]{0,39}$`；需要顶部 CLI Tab 或 provider 接管的 agent 必须声明 `agent.config` 或 `agent.files`（可指向一个真实或未来会创建的配置文件），路径必须位于用户 home 内、不含 `..`，且不能指向凭据/Shell 启动文件等受保护位置。**纯会话用量采集插件可以省略 `config` / `files`**，规则见下文。
- 修改本地插件的 `agent.js` / `package.json` 后，可用 `aitoolbox plugin reload <id>` 强制刷新已安装记录；入口文件本身的变化也会通过发现指纹在下次读取时生效。

##### 纯会话用量采集插件（无顶部 CLI Tab）

只把某个 CLI 自己的会话用量导入 Gateway，不需要供应商接管、配置写入或顶部 Tab 时，可以把包写成纯采集器：

1. **推荐写法**：直接省略 `config` / `files`，只声明 `id`、`name` 与 `sessions`，并导出 `collectSessionUsage`：

   ```json
   {
     "id": "my_usage_cli",
     "name": "My Usage CLI",
     "sessions": {
       "readOnly": true,
       "roots": [
         { "id": "logs", "kind": "dir", "path": "~/.my-usage-cli/logs", "extensions": ["jsonl"] }
       ],
       "usage": { "enabled": true, "parserRevision": 1 }
     }
   }
   ```

   宿主只在 `sessions.usage.enabled = true` 且至少一条 root 通过校验时接受这种无 `config` / `files` 的清单。这类插件**不会**出现顶部 CLI Tab，也不会出现在「将渠道添加到 CLI」弹窗与系统托盘；但会完整参与 Gateway 用量统计、请求明细的独立 `agent:<id>` 筛选、`aitoolbox gateway dedupe-diagnose --cli agent:<id>` 与 `SourceReader` 桥接，并仍在插件中心「已安装」里通过开关控制启停。
2. **兼容写法**：如果为了兼容旧版宿主保留了占位 `config` / `files`，在 `agent.ui` 显式写 `"showTab": false` 即可隐藏顶部 Tab。`ui.showTab` 缺省时，有 `files` 就显示 Tab；显式 `false` 优先于占位文件声明。
3. **分页采集示例**（完整包可直接运行；示例假设 `~/.my-usage-cli/logs/*.jsonl` 每行是一个用量对象）：

   ```js
   export const agent = {
     id: "my_usage_cli",
     name: "My Usage CLI",
     sessions: {
       readOnly: true,
       roots: [
         {
           id: "logs",
           kind: "dir",
           path: "~/.my-usage-cli/logs",
           displayPath: "~/.my-usage-cli/logs",
           extensions: ["jsonl"],
         },
       ],
       usage: { enabled: true, parserRevision: 1 },
     },
   };

   export function collectSessionUsage({ cursor, pageSize, sinceMs }) {
     const startPage = Number(cursor || 0);
     const size = Math.min(pageSize || 2000, 2000);
     const since = sinceMs == null ? 0 : sinceMs;
     const records = [];
     let page = null;
     let pageIndex = 0;

     do {
       page = host.listFilesPage("logs", "", {
         limit: 500,
         ...(page ? { cursor: page.nextCursor } : {}),
       });
       for (const file of page.entries) {
         for (let offset = 0; ; ) {
           const slice = host.readFileSlice("logs", file.relPath, {
             offset,
             maxBytes: 8 * 1024 * 1024,
           });
           if (slice === null) break;
           // 生产实现应缓存跨 slice 的不完整行，拼到下一次再解析。
           for (const line of slice.text.split("\n")) {
             if (!line.trim()) continue;
             const row = JSON.parse(line);
             if (pageIndex++ < startPage) continue;
             const createdAtMs =
               row.createdAt >= 1_000_000_000_000 ? row.createdAt : row.createdAt * 1000;
             if (createdAtMs < since) continue;
             if (records.length >= size) {
               return { records, nextCursor: String(pageIndex - 1), done: false };
             }
             records.push({
               recordId: row.id,
               sessionId: row.sessionId,
               model: row.model,
               createdAt: row.createdAt,
               inputTokens: row.inputTokens,
               outputTokens: row.outputTokens,
             });
           }
           if (slice.eof) break;
           offset = slice.nextOffset;
         }
       }
     } while (page.nextCursor);

     return { records, nextCursor: null, done: true };
   }
   ```

#### 7.5.2 `agent.sessions` 声明

```json
{
  "id": "my_cli",
  "name": "My CLI",
  "config": "~/.my-cli/config.json",
  "sessions": {
    "readOnly": true,
    "roots": [
      {
        "id": "db",
        "kind": "sqlite",
        "path": "~/.my-cli/sessions.db",
        "displayPath": "~/.my-cli/sessions.db"
      },
      {
        "id": "logs",
        "kind": "dir",
        "path": "~/.my-cli/sessions",
        "displayPath": "~/.my-cli/sessions",
        "extensions": ["jsonl"]
      }
    ],
    "usage": { "enabled": true, "parserRevision": 1 }
  }
}
```

| 字段 | 约束 |
| --- | --- |
| `readOnly` | 默认 `true`。插件 Agent 的删除/导出/导入/重命名一律不支持；`true` 时返回 `Agent CLI sessions are read-only`，`false` 时返回 `Agent CLI session writes are not supported` |
| `roots[].id` | 必填，包内唯一；就是 `host.sqliteQuery` / `host.listFiles` / `host.readFileText` 的 `rootId` |
| `roots[].kind` | `sqlite` 或 `dir` |
| `roots[].path` | 支持 `~`、`$VAR`、`${VAR}`、`%VAR%`；必须在用户 home 内，拒绝 `..`、受保护目录与 symlink 逃逸。解析失败或重复 `id` 的 root 会被静默丢弃 |
| `roots[].displayPath` | 展示用路径，默认等于 `path` |
| `roots[].extensions` | 仅 `dir` 使用；会 trim、去前导 `.`、转小写并去重。空表示不按扩展名过滤 |
| `usage.enabled` | 默认 `false`。只有至少一条 root 通过校验时才真正启用 |
| `usage.parserRevision` | 默认 `1`，最小归一到 `1`；修改它会让宿主忽略旧 `usage_session_state` 并全量重扫 |

前端只从 `AgentCliInfo.sessions` 读取 `{ readOnly, hasRoots, usageEnabled }` 摘要；完整 roots 留在后端。

#### 7.5.3 只读沙箱与宿主原语

会话函数在按需创建的 `rquickjs` 沙箱内执行，限制与网关中间件一致：

- 内存 `32 MiB`、调用栈 `512 KiB`、模块加载 `1000 ms`；
- `listSessions` / `loadSessionMessages` / `searchSessions` 每次 `2 秒`；
- `collectSessionUsage` 单页 `15 秒`；整轮同步默认总预算 `60 秒`，全量重建预扫描 `300 秒`，最多 `200` 页；
- 一次分页采集整轮复用同一个 `rquickjs` 运行时与同一个 Reader worker，插件模块顶层状态跨页保留；每页结束由宿主重新 arm 单页预算，但总预算继续累计；
- 只能相对 import 包内文件，不支持 `node_modules`（第三方依赖需先打包进入口文件），没有网络、文件系统或宿主 API；`host` 对象只在上述四个会话函数中注入，`connect` / `diagnose` 等入口看不到它。

五个只读原语：

| 原语 | 行为 |
| --- | --- |
| `host.sqliteQuery(rootId, sql, params)` | 只接受 `sqlite` root；`sql` 必须是单条 `SELECT`，拒绝 `;` 与 `ATTACH` / `PRAGMA` / `INSERT` / `UPDATE` / `DELETE` / `REPLACE` / `DROP` / `CREATE` / `ALTER` / `VACUUM`。以只读连接 + `PRAGMA query_only` 执行，单次查询 2 秒硬中断，最多 2000 行；单元格最大 2 MiB、整次回复最大 16 MiB；`params` 是字符串/数字/null 数组；BLOB 按 UTF-8 解码（非法字节为 `null`） |
| `host.listFiles(rootId, relDir, maxEntries)` | 只接受 `dir` root；返回 `{ relPath, size, modifiedMs, mtimeNanos, fileId, stamp }[]`，按 `relPath` 排序，**先排序再截断**。原生实现只列 `relDir` 当前层文件（不递归，跳过子目录与 symlink），按 `roots[].extensions` 过滤；`maxEntries` 默认且最大 2000；root 不存在返回 `[]`。该目标被生效 Reader 接管后改为按 Reader 的递归发现结果做前缀过滤 |
| `host.listFilesPage(rootId, relDir, { cursor?, limit?, recursive? })` | 只接受 `dir` root；`limit` 默认 `500`、上限 `2000`，`recursive` 默认 `true` 且跳过 symlink；返回 `{ entries, total, truncated, nextCursor }`。`cursor` 传上一页的 `nextCursor`（空串等价首轮）；`truncated:true` 表示本页之外仍有数据或扫描触顶（单次扫描最多 50,000 条），触顶时不伪造续页游标 |
| `host.readFileText(rootId, relPath, maxBytes)` | 只接受 `dir` root；返回 UTF-8 文本（非法字节按 lossy 替换），文件不存在返回 `null`；`maxBytes` 默认且最大 8 MiB |
| `host.readFileSlice(rootId, relPath, { offset?, maxBytes? })` | 只接受 `dir` root；单次最多 8 MiB；返回 `{ text, offset, bytesRead, nextOffset, totalSize, eof, truncated }`，文件不存在返回 `null`。非 EOF 切片会自动回退到完整 UTF-8 字符边界，`nextOffset` 可直接作为下一次 `offset` |

`relDir` / `relPath` 必须是相对路径，拒绝绝对路径、盘符、`..` 与根前缀；由 Reader 接管时仍由宿主做同样校验。每条文件对象统一携带 `relPath`、`size`、`modifiedMs`（数字）、`mtimeNanos`（十进制字符串，避开 JS `2^53` 精度丢失）、`fileId`（Reader 透传；原生 Unix 为 `dev:ino`，Windows 为 `null`）与 `stamp`（`"{size}:{mtimeNanos}:{fileId}"`）。

#### 7.5.4 导出函数契约

会话浏览：

- `listSessions({ limit, query })`：`limit` 会被夹到 `1–2000`。返回对象数组，字段使用 camelCase：

  | 字段 | 说明 |
  | --- | --- |
  | `sessionId` | 会话 id |
  | `title` / `summary` / `projectDir` | 可选展示字段 |
  | `createdAt` / `lastActiveAt` | Unix 毫秒 |
  | `sourcePath` | 必填且非空；详情页会把它原样传回 `loadSessionMessages`。为空的行会被丢弃 |
  | `resumeCommand` | 可选恢复命令 |

  宿主会再按 `sessionId` / `title` / `summary` / `projectDir` / `sourcePath` 做大小写不敏感包含过滤，按 `lastActiveAt`、`createdAt` 降序排序，并截断到 2000 条；`providerId` 固定为 `agent:<id>`。

- `loadSessionMessages({ sourcePath })`：`sourcePath` 是 `listSessions` 返回的原值。返回共享 `SessionMessage` 形状（camelCase）：`role`、`content` 是展示所需字段（缺失时按空串处理）；可选 `ts`、`id`、`parentId`、`messageType`、`blocks`、`model`、`usage`、`durationMs`、`costUsd`、`isSidechain`、`metadata`。缺失的消息 id 会自动补成 `agent:<id>-message-<6 位序号>`；单次最多 5000 条。
- `searchSessions({ query })`：可选导出。返回结构同 `listSessions`，宿主截断到 200 条；未导出时宿主用 `listSessions` + 元数据过滤兜底。

会话用量：

```js
export function collectSessionUsage({
  roots,
  sinceMs,
  parserRevision,
  nowMs,
  cursor,
  pageSize,
}) {}
```

- `roots`：本次声明的根描述数组，每项只有 `{ id, kind }`。
- `sinceMs`：上一轮水位（Unix 毫秒）或 `null`。首次同步、`parserRevision` 变化或上一轮未沉降时传入 `null`；插件可以忽略它并返回全部记录，宿主账本会按记录身份与指纹去重。
- `parserRevision` / `nowMs`：声明的解析器版本与当前 Unix 毫秒。
- `cursor`：分页游标，首轮为 `null`，后续把上一页返回的 `nextCursor` 原样传回。字符串或整数都接受；空串等价 `null`；超过 1024 字符或含控制字符会报错。
- `pageSize`：宿主请求的页大小，当前固定为 `2000`。插件可少返回，但单页硬上限是 `5000` 条，超出部分截断并写 warning。
- 返回值二选一：
  - **旧版数组**：直接返回记录数组，表示本轮一次性给出全部数据；数组超过 `5000` 条时截断，宿主标记 `truncated = true` 且不推进水位。
  - **推荐分页对象**：`{ records, nextCursor?, done? }`。`records` 必须是数组；`nextCursor` 是下一页游标；`done` 必须是布尔。`done:false` 时必须有 `nextCursor`；`nextCursor` 缺失且未声明完成时视为结束；重复游标、`records` 缺失或 `nextCursor` 类型非法都会直接报错。
- 整轮复用同一个 `rquickjs` 运行时与同一个 Reader worker，模块顶层缓存/计数器跨页保留。单页 JS 预算 `15 秒`，同步总预算 `60 秒`，重建预扫描总预算 `300 秒`，最多 `200` 页。
- 任一份截断（单页超 `5000`、页数达到 `200`、旧数组超 `5000`）只保留已收集记录，宿主保持 `pending = true` 且**不推进增量水位**，下一轮继续采集。字段：

  | 字段 | 约束与含义 |
  | --- | --- |
  | `recordId` | **必填**；trim 后非空、≤256 字符、不含控制字符，否则整行跳过。它决定账本 `request_id = SESSION:<app_type>:<recordId>`，必须在同一 CLI 内稳定且唯一 |
  | `sessionId` | 可选；空时回退到 `recordId` |
  | `model` | 可选；空时回退为 `unknown` |
  | `createdAt` | **必填**；Unix 秒或毫秒（`>= 1_000_000_000_000` 视为毫秒并除以 1000）；`<= 0` 的行丢弃 |
  | `inputTokens` / `outputTokens` / `cacheReadTokens` / `cacheCreationTokens` | 可选非负整数 |
  | `reportedTotalTokens` | 可选；CLI 自己报告的总 token |
  | `reportedCostUsd` | 可选；JSON 字符串或有限非负数字，归一为字符串。负数、NaN、非数字会被忽略，宿主改用 `model_pricing` 计费 |
  | `granularity` | `request`（默认）/ `turn` / `session`；未知值按 `request` |
  | `callCount` | 可选；一条记录覆盖的调用次数 |
  | `nativeProvider` | 可选，≤128 字符；上游渠道名 |
  | `projectPath` | 可选，≤4096 字符；工作目录 |
  | `durationMs` | 可选；整次调用耗时。`0` 视为未测量，并同时清空 `firstTokenMs` |
  | `firstTokenMs` | 可选；首 token 耗时；大于 `durationMs` 时丢弃 |
  | `envelopeId` | 可选，≤256 字符；用于与网关代理行精确去重 |

  宿主逐行清洗：非法行被跳过，不会让整次采集失败。

#### 7.5.5 宿主入库与 Gateway 展示

- **`app_type`**：默认 `agent:<id>`。若 `gateway.usageGroup` 指向已知内置工具（例如 `antigravity`、`workbuddy_desktop`），则沿用该共享桶；未知分组回退到 `agent:<id>`，不会冒充新内置工具。
- **账本身份**：`request_id` 强制为 `SESSION:<app_type>:<recordId>`，账本源 id 为 `<app_type>:agent_usage`。
- **共享计费与去重**：自动复用 `model_pricing`（未报 `reportedCostUsd` 时按模型价格计费）、增量水位与 `usage_session_state` 跳过已处理记录；与网关代理行按 `envelopeId` / 时间窗双向精确去重，同一次调用只保留一条。
- **三条采集链路**：60 秒后台同步、手动导入、全量重建都会覆盖「已安装 + 已启用 + `sessions.usage.enabled`」的插件 Agent。
- **独立展示与筛选**：Gateway 统计页、请求明细页按各插件 CLI 的名称独立展示；`aitoolbox gateway logs --cli agent:<id>` 精确筛选该插件，`--cli agent` 才匹配全部插件 Agent。筛选列表把已安装 Agent 排在前面（名称取 manifest），已卸载/已禁用但有历史用量的 id 排在后面，`installed=false`、名称回退为 `<id>`。
- **卸载保护**：卸载或禁用插件不会删除历史用量；统计和明细仍保留，可继续按 `<id>` 筛选。全量重建只清理内置工具与当前已启用且声明 `sessions.usage` 的插件的 `app_type`，不会误删已卸载插件的历史行与账本。重建前会先对目标插件执行一次只读采集，任一失败立即中止，不备份、不清库。
- **开关**：Gateway 设置「日志与统计」里的「本地会话统计」（`session_usage_enabled`，默认开启）关闭时，所有本地会话用量都不进入统计与请求列表；重新开启后会重新扫描（插件侧按水位或全量重新采集）。

#### 7.5.6 与 `SourceReader` 组合：加密或专有日志

当日志被加密、压缩或使用宿主无法直接读取的二进制格式时，在同一个包（或另一个插件）里声明 `aiToolbox.readers`，并在 `supports[].tools` 中**精确列出** `agent:<id>`：

```json
{
  "aiToolbox": {
    "readers": [
      {
        "id": "transcript",
        "protocolVersion": 1,
        "runtime": "node",
        "entry": "reader.js",
        "capabilities": ["discover", "stat", "read"],
        "supports": [{ "sourceKind": "transcript", "tools": ["agent:<id>"] }]
      }
    ]
  }
}
```

- 该插件**启用后自动接管**：宿主把 `host.listFiles` / `host.listFilesPage` / `host.readFileText` / `host.readFileSlice` 透明转发到 reader worker 的 `discover` / `read`；`rootId` 与 `sessions.roots[].id` 1:1 对齐。`listFilesPage` 在 Reader 的递归发现结果上做前缀过滤、排序与分页（`recursive:false` 只保留直接子项）；`readFileSlice` 在 worker 声明 `range_read` 时走段读取，否则打开整文件流后由宿主跳过前缀。`host.sqliteQuery` 仍直接读声明的 SQLite 根，不走 reader。
- 目标仍需满足宿主能力矩阵：agent 已安装并启用、`sessions.roots` 至少有一个 `kind: "dir"` 的根、`sourceKind` 为 `transcript`。reader 必须精确声明该 `agent:<id>`；`agent:*` / `*` 通配不会自动接管。
- 一次接管同时覆盖会话浏览与用量采集：`listSessions` / `loadSessionMessages` / `searchSessions` / `collectSessionUsage` 都会走同一个桥接。
- reader 的 `permission_denied` / `protocol_error` / `timeout` 等错误会直接抛给插件并让本次调用失败，**绝不回退原生磁盘读取**；`not_found` 在 `listFiles` 中映射为 `[]`、在 `listFilesPage` 中映射为空页、在 `readFileText` / `readFileSlice` 中映射为 `null`。多 root 时单个 root 的 `not_found` 只代表该源为空，不影响其他有效 root。要恢复宿主直接读取，禁用该插件即可。
- 路由每次按最新 manifest 计算，没有“过期绑定”概念；修改 `supports` 后 `aitoolbox plugin reload` 即生效。

#### 7.5.7 最小可运行示例

`agent.js`：

```js
export const agent = {
  id: "my_cli",
  name: "My CLI",
  config: "~/.my-cli/config.json",
  gateway: { protocol: "chat", modelRouting: "passthrough" },
  sessions: {
    readOnly: true,
    roots: [
      {
        id: "logs",
        kind: "dir",
        path: "~/.my-cli/sessions",
        displayPath: "~/.my-cli/sessions",
        extensions: ["jsonl"],
      },
    ],
    usage: { enabled: true, parserRevision: 1 },
  },
};

export function listSessions({ limit }) {
  const page = host.listFilesPage("logs", "", {
    limit: Math.min(limit || 500, 500),
  });
  // 真实实现应在 truncated 时继续用 nextCursor 翻页。
  return page.entries.map((file) => ({
    sessionId: file.relPath.replace(/\.jsonl$/, ""),
    title: file.relPath,
    sourcePath: file.relPath,
    lastActiveAt: file.modifiedMs,
  }));
}

export function loadSessionMessages({ sourcePath }) {
  const messages = [];
  let offset = 0;
  for (;;) {
    const slice = host.readFileSlice("logs", sourcePath, {
      offset,
      maxBytes: 1024 * 1024,
    });
    if (slice === null) return [];
    // 生产实现需要缓存最后一条不完整行，拼到下一次 slice 再解析。
    for (const line of slice.text.split("\n")) {
      if (!line.trim()) continue;
      const row = JSON.parse(line);
      messages.push({
        role: row.role,
        content: row.content,
        ts: row.ts,
        model: row.model,
      });
    }
    if (slice.eof) break;
    offset = slice.nextOffset;
  }
  return messages;
}

export function collectSessionUsage({ cursor, pageSize, sinceMs }) {
  const skip = Number(cursor || 0);
  const size = Math.min(pageSize || 2000, 2000);
  const since = sinceMs === null || sinceMs === undefined ? 0 : sinceMs;
  const records = [];
  let index = 0;

  let files = host.listFilesPage("logs", "", { limit: 500 });
  while (files) {
    for (const file of files.entries) {
      for (let offset = 0; ; ) {
        const slice = host.readFileSlice("logs", file.relPath, {
          offset,
          maxBytes: 8 * 1024 * 1024,
        });
        if (slice === null) break;
        // 生产实现必须把跨 slice 的不完整行留到下一次拼接。
        for (const line of slice.text.split("\n")) {
          if (!line.trim()) continue;
          const row = JSON.parse(line);
          if (row.type !== "usage") continue;
          if (index++ < skip) continue;
          if (records.length >= size) {
            return { records, nextCursor: String(index - 1), done: false };
          }
          const createdAtMs =
            row.createdAt >= 1_000_000_000_000
              ? row.createdAt
              : row.createdAt * 1000;
          if (createdAtMs < since) continue;
          records.push({
            recordId: row.id,
            sessionId: row.sessionId,
            model: row.model,
            createdAt: row.createdAt,
            inputTokens: row.inputTokens,
            outputTokens: row.outputTokens,
            cacheReadTokens: row.cacheReadTokens ?? null,
            cacheCreationTokens: row.cacheCreationTokens ?? null,
          });
        }
        if (slice.eof) break;
        offset = slice.nextOffset;
      }
    }
    files = files.nextCursor
      ? host.listFilesPage("logs", "", { limit: 500, cursor: files.nextCursor })
      : null;
  }
  return { records, nextCursor: null, done: true };
}
```

示例假设 `~/.my-cli/sessions/*.jsonl` 是扁平目录，每条消息/用量行是一个 JSON 对象，用量行带 `type: "usage"`。真实实现还应处理嵌套目录（`listFiles` 原生不递归；`listFilesPage` 默认递归，可用 `recursive:false` 只取直接子项）、跨切片的不完整行、解析失败的行，以及用量记录的稳定 `recordId`。

#### 7.5.8 `agent` 清单完整字段参考

`agent` 对象除 `id` / `name` / `config` / `files` / `sessions` 外还支持以下字段（全部可选，缺省值见括号）：

| 字段 | 类型 | 说明 |
| --- | --- | --- |
| `id` | `string` | 必填，`^[a-z0-9][a-z0-9_-]{0,39}$`；运行时 CLI 键为 `agent:<id>` |
| `name` / `description` | `string` 或 `{ zh, en }` | 展示名与描述（本地化对象按当前语言取，缺省回退 `id` / 空串） |
| `icon` / `notice` / `version` | `string` | 图标名、提示文案与版本；`version` 取 `package.json` 的 `version`（单文件 agent 为空串） |
| `config` | `string` | 单个配置文件路径（展开 `~` / 环境变量，必须在用户 home 内）；等价于 `files = [{ id: "config", path, format, primary: true }]` |
| `files[]` | 数组 | `{ id?（默认 file1…）, path（必填）, format?（json / jsonc / toml / yaml / env，缺省按扩展名推断）, primary?（布尔；首个 primary 或下标 0 为主文件） }`；id 必须唯一 |
| `model` | `string` | 选中的模型写入主配置文件的点分路径（如 `"model"`），即 `AgentManifest.modelKey` |
| `prefix` | `string` | 模型 id 前需要拼接的前缀（Magpie 的 `prefix`，如 `"openai/"`） |
| `ui` | 对象 | `{ cardStyle: "claude" \| "opencode" \| "codex"（其它值归一为 codex）, supportsModelCatalog（默认 true）, supportsModelFetch（默认 false）, supportsFailover（默认 false）, showTab?（缺省：有 files 时显示顶部 Tab；纯用量采集器隐藏；显式 false 始终隐藏） }` |
| `gateway` | 对象 | `{ protocol: "chat" \| "responses" \| "anthropic" \| "gemini"（默认 chat）, modelRouting: "passthrough" \| "mapped"（默认 passthrough）, usageGroup?（Gateway 统计里的分组名） }` |
| `storage` | 对象 | `{ kind: "file" \| "rootDir"（默认 file）, rootDir?（支持 ~ / $VAR / %VAR%）, rootDirEnv?（非空时覆盖 rootDir 的环境变量名）, providerScope? / promptScope?（共享 scope，缺省 `agent:<id>`，裸 id 自动补 `agent:` 前缀）, takeoverScope? / officialAccountScope?（共享 scope，缺省 `<id>`，纯 id） }` |
| `providers` | 对象 | `{ mode: "gateway_only" \| "single_active" \| "multi_catalog"（默认 gateway_only） }` |
| `probes[]` | 数组 | `{ id?（默认 probeN）, kind: "file" \| "env", path?（file 必填，支持 ~ / 环境变量）, names?（env 必填，环境变量名数组） }`；宿主自行求值，插件看不到文件内容或环境变量值 |
| `library` | 对象 | `{ instructions?（全局提示词文件）, mcp?（MCP 声明文件）, mcpFormat?, skills?（Skills 目录）, mcpField?（MCP server map 字段名，非 mcpServers 时用）, skillsForceCopy?（复制而非链接 skill 目录）, detectDir?（已安装探测目录）, instructionTargets?（多全局规则文件，非空时替换 instructions）, extraRuleGlobs?（只读 glob，仅展示） }` |
| `capabilities` | 对象 | `{ docsUrl?, sessionTool?（会话管理器 provider id，需为解析该 agent 存储布局的共享工具）, previewConfig?（默认 false）, customizeConfig?, commonConfig?, prompt?（全局提示词预设开关）, officialAccounts?（见下）, providerList?（{ batchTest, dragSort, detailPanel, connectivityStatus }）, models?（{ management: "provider" \| "full" }） }` |
| `capabilities.officialAccounts` | 对象 | `{ mode: "none" \| "detect" \| "managed"（默认 none）, tool?（当前仅 `"antigravity"` 支持）, credentials?（凭据文件路径数组，只做存在性检查）, storage?（{ kind: "file" \| "keyring", file?, service?, account?, target? }；声明 `file` 时由宿主逐字节快照凭据文件，优先于 `tool`）, conflictWithGateway?（默认 true） }` |
| `sync` | 对象 | `{ backupMode: "none" \| "optional" \| "always"（默认 optional）, files?: [{ id, path, isDirectory?, isMcp?, sensitive?, excludeFromSync? }] }`；当前宿主只记录该声明，接管引擎尚未消费 |

**`inspectAccount({ raw })`**（可选导出）：`officialAccounts.storage.kind === "file"` 时，宿主把凭据文件的原始内容作为 `raw` 传给该函数，返回值只用于账号列表展示 `{ name, email, planType, subject }`；凭据的切换与快照始终按原始字节搬运，不依赖此函数的返回值。

**提示词预设与系统托盘门控**：

- 全局提示词预设需要 `capabilities.prompt: true` **且** `library.instructions` 指向可写目标文件（`instructionTargets` 非空时作为目标列表）；两者缺一时提示词相关命令直接报错 `Agent CLI '<id>' does not declare prompt management (capabilities.prompt and library.instructions are both required)`，页面也不渲染提示词分区。预设保存在 `cli_config` 的动态 scope `agent:<id>`（或 `storage.promptScope`）。
- 系统托盘菜单按 `storage.providerScope` 读取供应商列表、按 `storage.promptScope` 读取提示词预设，复用与页面相同的核心命令；纯会话用量采集器（没有 `config` / `files` 且 `showTab` 未开启）不会出现在「将渠道添加到 CLI」弹窗与系统托盘。

## 8. 编写扩展插件（`aiToolbox.tabs` / `aiToolbox.gatewayWidgets` / `aiToolbox.readers` / `aiToolbox.tray` / `aiToolbox.tasks`）

扩展插件（`kind: "extension"`）把「自定义顶栏工作台 Tab」「网关首页自定义画布组件」「只读数据源读取器」「系统托盘快捷菜单」与「插件定时任务」统一到同一插件类型：`aiToolbox.tabs` 注册全屏工作台页面，`aiToolbox.gatewayWidgets` 注册可嵌入网关首页自定义画布的 HTML 组件（§8.4.7），`aiToolbox.readers` 声明可选的只读 sidecar 读取器（协议见 §7），`aiToolbox.tray` 在系统托盘挂一个插件自己的快捷菜单，`aiToolbox.tasks` 声明由宿主调度的定时/手动任务（§8.8）。Tab 与组件页面由宿主本机静态服务托管在沙箱 iframe 中，通过 `window.aiToolbox` Bridge 使用宿主能力；它不能直接访问文件系统、数据库或网络。

分类规则：

- 包声明了合法 `aiToolbox.tabs`、`aiToolbox.gatewayWidgets`、`aiToolbox.readers`、非空 `aiToolbox.tray.items`、合法 `aiToolbox.tasks`、合法 `magpie.privacyModels` launcher 或合法 `magpie.privacyRules` 规则包，且没有 provider / middleware / hooks / agent 入口 → `PluginKind::Extension`。纯合法 `magpie.privacyModels` launcher 或合法 `magpie.privacyRules` 规则包包同样归入 `PluginKind::Extension` 且安装不启动 Bun。即使同时声明了 `magpie.page` / `magpie.panels`，也优先归为 Extension（Tab UI 优先）。
- 包仍有 provider / middleware / hooks / agent → 保留原 kind；`tabs` / `gatewayWidgets` / `readers` / `tray` / `tasks` 作为附加能力继续生效。
- 纯 Extension 包不启动 Bun；只有 `runtime: "bun"` 的 reader 在作业启动时、或 `runner: "host"` 的任务到期/手动触发时才按需启动 Bun。非法 tab / gatewayWidgets / reader / tray / task 条目会被跳过并记录；如果包没有其它可用能力，安装失败并逐项点名错误。

### 8.1 清单与字段约束

```json
{
  "name": "my-extension",
  "version": "0.1.0",
  "type": "module",
  "aiToolbox": {
    "tabs": [
      {
        "id": "board",
        "title": "My Board",
        "titles": { "zh": "我的看板" },
        "entry": "tab/index.html",
        "icon": "tab/icon.svg",
        "keepAlive": true
      }
    ],
    "gatewayWidgets": [
      {
        "id": "usage-card",
        "title": "Usage card",
        "titles": { "zh": "用量卡片" },
        "entry": "widget/index.html",
        "replaces": ["trend"],
        "defaultSpan": "half",
        "defaultHeight": 260
      }
    ],
    "permissions": [
      "storage:kv",
      "storage:files",
      "fs:read",
      "fs:write",
      "sqlite:read",
      "net:fetch",
      "webview:embed",
      "tray:menu",
      "gateway:stats:read"
    ],
    "fsRoots": [
      {
        "id": "notes",
        "path": "~/Notes",
        "kind": "dir",
        "mode": "readwrite",
        "label": "Notes",
        "labels": { "zh": "笔记目录" },
        "reason": "读取并保存看板笔记"
      }
    ],
    "net": {
      "allowHosts": ["api.example.com", "*.example.org", "127.0.0.1"]
    },
    "tray": {
      "title": "My Board",
      "titles": { "zh": "我的看板" },
      "items": [
        { "id": "open-board", "title": "Open board", "action": "openTab", "tabId": "board" },
        { "type": "separator" },
        { "type": "check", "id": "sync", "title": "Auto sync", "checked": true,
          "action": "event" },
        { "type": "submenu", "title": "More", "children": [
          { "id": "open-settings", "title": "Settings", "action": "openWindow",
            "url": "https://example.com/settings" }
        ] }
      ]
    }
  }
}
```

`aiToolbox.tabs[]`：

| 字段 | 约束 |
| --- | --- |
| `id` | 必填；`^[a-z0-9][a-z0-9-]{0,39}$`；插件内唯一；最多 32 个 Tab |
| `title` / `titles` | `title` 为空时回退插件显示名；`titles` 是语言代码到标题的映射 |
| `entry` / `entryFile` | 必填；包内相对路径，正斜杠；必须是存在的 `.html` / `.htm`；拒绝绝对路径、`..`、反斜杠、NUL 与 symlink 逃逸 |
| `icon` / `iconFile` | 可选；包内相对路径；`svg` / `png` / `jpg` / `jpeg` / `webp` / `ico` 且不超过 256 KiB 时由宿主转成 `data:` URL，否则只保留插件图标 |
| `keepAlive` | 布尔，默认 `true`；为 `true` 时宿主切换 Tab 可保留页面状态，为 `false` 时允许离开后卸载（实际保留策略由宿主前端执行） |

`aiToolbox.gatewayWidgets[]`：

| 字段 | 约束 |
| --- | --- |
| `id` | 必填；`^[a-z0-9][a-z0-9-]{0,39}$`；插件内唯一；最多 32 个组件；重复或非法条目逐条跳过并记录 |
| `title` / `titles` | `title` 为空时回退插件显示名；`titles` 是语言代码到标题的映射 |
| `entry` / `entryFile` | 必填；包内相对路径，正斜杠；必须是存在的 `.html` / `.htm`；拒绝绝对路径、`..`、反斜杠、NUL 与 symlink 逃逸（复用页面入口校验） |
| `replaces` | 可选字符串数组；只允许 `overview` / `trend` / `breakdown` / `heatmap`；按首见顺序去重；出现非法项时该条目被跳过并记录错误 |
| `defaultSpan` | 可选；仅 `"full"`（默认）或 `"half"` |
| `defaultHeight` | 可选整数像素高度，默认 `220`，夹紧到 `80..=960` |

`aiToolbox.fsRoots[]`：

| 字段 | 约束 |
| --- | --- |
| `id` | 必填；`^[a-z0-9][a-z0-9_-]{0,39}$`；插件内唯一；最多 64 条 |
| `path` | 必填；绝对路径或以 `~` / `~/` 开头的家目录路径；不超过 4096 字节；拒绝 NUL 与控制字符；用户授权时路径必须存在 |
| `kind` | `dir`（默认）或 `file` |
| `mode` | `read`（默认）或 `readwrite` |
| `label` / `labels` / `reason` | 可选的展示文案与申请理由；`labels` 是语言代码到文案的映射 |

`aiToolbox.net.allowHosts[]`：

| 规则 | 说明 |
| --- | --- |
| 数量 | 最多 256 个；大小写不敏感并去重；非法项跳过并写 warning |
| 形式 | 裸主机名（`api.example.com`）、`*.domain` 通配、IP 字面量或 `localhost` |
| 通配 | `*.example.com` 匹配 `a.example.com` 与更深层子域，**不匹配**裸 `example.com` |
| 拒绝 | `*`、空串、带 `://` / `/` / `?` / `#` / `@` 的值，以及非法主机名 |

`aiToolbox.pageCsp`（扩展页面与 `magpie.page(s)` 页面共用，可选对象）：

| 字段 | 约束 |
| --- | --- |
| `scriptSrc` / `connectSrc` / `imgSrc` / `frameSrc` | 可选字符串数组；分别对应 `script-src` / `connect-src` / `img-src` / `frame-src` 的外部源白名单 |

- 每项只接受 `http://` 或 `https://` origin（可带尾部 `/`，会被规范化去掉并转小写）；支持 `https://*.example.com` 子域通配（仅 https）；`http` / `https` 的默认端口 80 / 443 会被省略（如 `https://cdn.example.com:443` 归一为 `https://cdn.example.com`），其它端口保留；允许 IPv4 与 `[IPv6]` 字面量。
- 拒绝 `*`、`data:`、`javascript:`、`blob:`、带路径（尾部 `/` 除外）、查询、片段、userinfo（凭据）、空白/控制字符、`;`、`,`、单双引号、反引号、`\`、`@`、`?`、`#` 以及非法主机名；`https://*` 或不带子域的 `*.` 通配同样拒绝。
- 单条指令最多 32 条（超出部分截断），去重保序；非数组、非字符串、非法条目逐条跳过并写 warning，不会使安装失败；`pageCsp` 非对象时整段忽略；未知字段忽略并写 warning。
- 声明本身不生效：需用户通过 `plugin page-policy set <id> --allow-external-csp true` 批准后才进入页面 CSP；升级或重装新增了未批准的外链源时 `allowExternalCsp` 自动重置为 `false` 需重新审阅（详见 §5.5.1）。

`aiToolbox.permissions` 会与 `magpie.permissions` 合并去重；推荐把扩展专用权限写在 `aiToolbox.permissions`。

### 8.2 权限说明

| 权限 | 开放的能力 | 关键限制 |
| --- | --- | --- |
| `storage:kv` | `magpie.storage.get/set/delete/list/clear` 私有 KV | 单值 ≤ 1 MiB，整库 ≤ 20 MiB |
| `storage:files` | `magpie.files.*` 插件私有文件树 | 单文件 ≤ 20 MiB，总量 ≤ 200 MiB |
| `fs:read` | `aiToolbox.fs` 的 `list` / `stat` / `readText` / `readBytes` | 只能访问已批准 grant；`fs:write` 也隐含读权限 |
| `fs:write` | `writeText` / `writeBytes` / `mkdir` / `rename` / `remove` | grant 必须是 `readwrite`；写入原子替换 |
| `sqlite:read` | `aiToolbox.sqlite.tables/schema/query` | 只能读 grant 内的现有 `.db` 文件；只接受 `SELECT` / `WITH ... SELECT` |
| `webview:embed` | `aiToolbox.webview.mount/setBounds/setVisible/navigate/reload/unmount/openWindow` | 只允许 `http` / `https`；每插件最多 64 个 Webview |
| `tray:menu` | `aiToolbox.tray.setItems/clear/getItems` 运行时托盘菜单 | 只允许已启用插件；静态 `aiToolbox.tray` 清单不需要此权限 |
| `net:fetch` | `aiToolbox.net.fetch` | 必须同时声明非空 `aiToolbox.net.allowHosts` |
| `process:spawn` | `aiToolbox.process.launch/exec/listGrants/revokeGrant` | 每次启动/执行都要用户弹窗确认；可记住相同路径+参数；不经过 shell；EXE 必须有执行权限 |
| `usage:summary` | `magpie.read('usage:summary')` 用量汇总 | 只读；字段见 §5.4 |
| `usage:day` | `magpie.read('usage:day')` 按日用量 | 只读；字段见 §5.4 |
| `providers:list` | `magpie.read('providers:list')` 供应商 id / 名称 / 启用状态 | 不返回 Key、token、header 或账号凭据 |
| `tasks:notify` | 沙箱任务 `ctx.notify.send`、`host` 任务 `ctx.notify.send`、Provider 插件 `input.magpie.notify` 与页面 `window.aiToolbox.notify.send`（含 `page.service` / Bun 插件经内部通道 `/v1/magpie/notify` 发起的通知）发送通知 | 需插件已启用；通知渠道与模板由用户在任务设置中启用；`host` 任务还遵守任务实例 `notifyAllowed` 开关；沙箱任务预览只写日志、不真正发送；载荷 `title` ≤120、`body` ≤2000、不能同空、`data` ≤32 KiB |
| `tasks:read` | `window.aiToolbox.tasks` 的 `list` / `get` / `getRuns` | 只返回本插件自己的任务；全部只读 |
| `tasks:manage` | `register` / `update` / `unregister` / `runNow` / `stop`（并蕴含 `tasks:read`） | 写操作；单插件动态任务上限 32 条；`unregister` 只允许删除动态任务 |
| `tasks:captcha` | 沙箱任务 `ctx.captcha.solveTurnstile` / `ctx.captcha.solveCfClearance`（等价于 `.task.js` 头部 `permissions.captcha: true`） | 宿主按优先级依次使用用户「CF 自动求解」中启用的求解服务（内置 `flaresolverr` 自部署与 `custom` 自定义预设，按服务独立开关 Turnstile / cf_clearance / probe；全部服务失败才报错）与本机连接求解服务 URL 的连接代理（全局 CF `proxySelection`，支持 `inherit` / `system` / `direct` / `profile`；任务自身出口代理和模板 `{{proxy}}` 不由此决定），密钥不暴露给脚本；需插件已安装启用、全局「CF 自动求解」已启用且至少一个服务启用并具备所需能力；预览模式拒绝且不触网；每次求解按服务实际消耗额度；不声明该权限时 `ctx.captcha` 不注入（为 `undefined`）；`.task.js` 以 `permissions.captcha: true` 声明，等价展开 `tasks:captcha`；脚本头部在导入/保存脚本时解析并写入脚本记录，运行时使用已保存记录的权限（不会重读脚本头部），修改头部权限后需在界面重新保存/导入脚本 |
| `channels:quota:read` | `window.aiToolbox.channels.listQuotas()` 读取已登录插件账号与自定义渠道的额度快照 | 只读；插件必须已启用；只返回脱敏快照，不含插件账号凭据或自定义渠道 Key |
| `channels:quota:write` | `window.aiToolbox.channels.reportQuota(channelId, payload)` 写入本插件上报的自定义渠道额度快照 | 写操作；插件必须已启用；目标自定义渠道必须存在；`source` 固定为 `plugin` + 本插件 id；payload ≤ 256 KiB、最多 64 条 item；沙箱任务需额外声明该权限 |
| `gateway:stats:read` | `window.aiToolbox.gateway` 的只读网关统计方法（`getSummary` / `getTrends` / `getProviderStats` / `getModelStats` / `getProjectStats` / `getSummaryByCli` / `getTools`） | 只读；插件必须已启用；与网关首页统计使用同一套 SQLite 统计口径；不返回凭据、请求明细或配置；`onFilterChange` / `resize` 不需要额外权限 |
| `skills:read` | 插件 `tool` 钩子执行时的 `ctx.skills`（中央 Skills 只读摘要列表，条目 `{ name, description, source, manual }`，读取失败时为 `null` 且 `ctx.skillsError` 给出原因）与 `ctx.readSkill(name)`（按内部 `file` 路径读取列表中 skill 的 `SKILL.md`，路径不交给插件） | 只读；仅列出中央仓库中已启用且 `SKILL.md` 真实存在的 skill；`readSkill` 只能打开列表内名称对应的 `SKILL.md`，单文件 ≤ 1 MiB；可写在 `magpie.permissions` 或 `aiToolbox.permissions`（两个命名空间合并，见 §6） |

`storage:*`、`usage:*`、`providers:list`、`channels:quota:*` 与 `gateway:stats:read` 沿用普通页面 Bridge；Tab 页面、网关组件页面和普通页面使用同一套权限校验。

### 8.3 目录授权：声明式与运行时选择

扩展插件获取本机文件访问权有两条路径，最终都落成同一种 grant：

**A. 声明式 `fsRoots`（推荐给固定目录）**

1. 包内声明 `aiToolbox.fsRoots`，写清 `id`、`path`（绝对路径或 `~/...`）、`kind`、`mode`、展示文案与理由。
2. 用户在以下任一入口确认：
   - Tab 页面调用 `await aiToolbox.fs.requestRoot('notes')`；宿主弹出确认框（插件名、展开后的路径、`kind`、`mode` 与申请理由），用户拒绝时 Promise 以 `User denied filesystem access` reject。
   - 插件中心的「插件详情 → 目录权限」列出 `listDeclaredRoots()` 的状态，用户逐项批准。
3. 宿主校验路径存在且类型匹配，保存规范化后的绝对路径；grant id 固定为 `declared:<id>`。重复批准同一 `id` 会替换旧 grant。
4. 声明本身不需要 `fs:*` 权限；真正调用 `fs.*` 时仍按 `fs:read` / `fs:write` 与 grant 的 `mode` 二次校验。

**B. 运行时交互选择（推荐给用户自选目录/文件）**

- `await aiToolbox.fs.pickDirectory({ mode, label, title })` 或 `pickFile(...)` 请求宿主打开原生选择框；用户选中后宿主登记 picked grant 并返回 grant 对象，取消选择时返回 `null`（页面应判空后直接返回）。
- picked grant 会持久化记住，应用重启后仍有效；同一插件 + 同一规范化路径 + 同一 `kind` 会去重复用。已有 `read` grant 再次以 `readwrite` 选择时升级，绝不降级。
- `listGrants()` 列出全部有效 grant；`revokeGrant(grantId)` 立即撤销，之后该 grant 上的所有操作都会被拒绝。

grant 形状：

```json
{
  "id": "declared:notes",
  "pluginId": "my-extension",
  "source": "declared",
  "declaredId": "notes",
  "kind": "dir",
  "mode": "readwrite",
  "path": "C:\\Users\\me\\Notes",
  "label": "Notes",
  "grantedAt": "2026-12-10T00:00:00Z"
}
```

picked grant 的 `source` 为 `"picked"`、`declaredId` 为 `null`、id 形如 `pick-<8 hex>`。全部 grant 保存在 `<app_data>/plugins/extension-grants.json`（Windows 默认 `%APPDATA%/com.ai-toolbox/plugins/`）。禁用插件不会删除 grant，但所有 `fs.*` / `sqlite.*` 调用会因插件未启用而失败；卸载时只有显式清除数据才删除该插件的 grant。

### 8.4 `window.aiToolbox` Bridge

Tab 页面先加载宿主注入的 Bridge，再等待握手完成：

```html
<script src="_magpie/bridge.js"></script>
<script>
  (async () => {
    await aiToolbox.ready; // 同 window.magpie.ready
    // 现在可以调用 aiToolbox.fs / sqlite / net / webview / tray / tasks / channels / gateway / process / notify
  })();
</script>
```

- `window.aiToolbox`、`window.aiToolboxPlugin` 与 `window.magpie` 指向同一个对象；原有 `magpie.theme`、`magpie.options`、`magpie.storage`、`magpie.files`、`magpie.read`、`magpie.onVisibility` 等全部保留。
- 所有方法返回 Promise；宿主拒绝时 Promise 以 `Error` reject，页面应自行捕获并展示。
- Tab 页面的 CSP 是 `connect-src 'none'`，直接 `fetch` / `XMLHttpRequest` / WebSocket 会被浏览器拦截；需要网络时只能走 `aiToolbox.net.fetch`。
- 页面运行在 `sandbox allow-scripts` 的 opaque origin 中，`localStorage` / `sessionStorage` 不可用；需要持久化时用 `magpie.storage`（`storage:kv`）或 `magpie.files`（`storage:files`）。
- 需要启动本机可执行文件时用 `aiToolbox.process.launch/exec`（需要 `process:spawn`，每次启动经用户弹窗确认，可记住相同路径+参数+工作目录，不经过 shell）；详见 §8.4.5。

#### 8.4.1 文件 API（`aiToolbox.fs`）

| 方法 | 参数 | 返回 |
| --- | --- | --- |
| `listGrants()` | — | `ExtensionFsGrant[]` |
| `listDeclaredRoots()` | — | `DeclaredFsRootStatus[]`，含 `exists` / `approved` / `grantId` |
| `requestRoot(declaredId)` | 声明的 root id | 用户确认后的 `ExtensionFsGrant` |
| `pickDirectory(opts)` | `{ mode: "read"\|"readwrite", label?, title? }` | 用户选择后的 `ExtensionFsGrant` |
| `pickFile(opts)` | 同上 | 用户选择后的 `ExtensionFsGrant` |
| `revokeGrant(grantId)` | grant id | `boolean` |
| `list(grantId, relPath?, opts?)` | `opts = { recursive?, limit?, cursor? }` | `{ entries, total, truncated, nextCursor }`；每个 entry 为 `{ relPath, name, isDir, size, modifiedMs }`（`relPath` 相对 grant 根，用 `/` 分隔；目录 `size` 为 0） |
| `stat(grantId, relPath?)` | 相对 grant 根的路径 | `{ exists, isDir, size, modifiedMs }` |
| `readText(grantId, relPath, opts?)` | `opts = { offset?, maxBytes? }` | `{ content, offset, bytesRead, nextOffset, totalSize, eof, truncated }` |
| `readBytes(grantId, relPath, opts?)` | 相对路径 | `{ base64, size }`；整文件读取（Bridge 会透传 `opts.offset` / `opts.maxBytes`，但后端忽略这两个字段，始终整文件读取） |
| `writeText(grantId, relPath, content)` | UTF-8 文本 | `{ size }` |
| `writeBytes(grantId, relPath, base64)` | base64 | `{ size }` |
| `mkdir(grantId, relPath)` | 目录 grant 内的相对路径 | `{ ok: true }` |
| `rename(grantId, from, to)` | 目录 grant 内的两个相对路径 | `{ ok: true }`；目标必须不存在 |
| `remove(grantId, relPath, opts?)` | `opts = { recursive? }` | `{ deleted: boolean }` |

- 目录 grant 使用相对路径；文件 grant 只接受空 `relPath`（直接指向授权文件）。目录 grant 不能越出根；file grant 不能执行 `list` / `mkdir`。
- `list` 默认 500 条、单次最多 2000 条；单次扫描最多 50,000 条，触顶时 `truncated: true`。`nextCursor` 只在还有下一页时返回。
- `readText` 单次最多 8 MiB；从任意字节偏移开始时会前进到下一个完整 UTF-8 字符边界，返回的 `offset` 是实际起始位置，`nextOffset` 可直接续读；非 UTF-8 文件拒绝。
- `readBytes` / `writeText` / `writeBytes` 单文件最多 20 MiB；写入走同目录临时文件 + `sync_all` + rename 的原子替换。
- 所有路径逐段拒绝绝对路径、`..`、`.`、反斜杠、盘符、冒号（NTFS ADS）、NUL/控制字符、空段、Windows 保留名、超过 255 字节的段与超过 16 层的深度；任何组件是 symlink 都拒绝，规范化后必须仍在 grant 根内。
- 写操作要求 `fs:write` 且 grant 为 `readwrite`；读操作接受 `fs:read` 或 `fs:write`。

#### 8.4.2 只读 SQLite API（`aiToolbox.sqlite`）

| 方法 | 参数 | 返回 |
| --- | --- | --- |
| `tables(grantId, relPath)` | 数据库文件相对路径（文件 grant 用空串） | `[{ name, kind }]`，`kind` 为 `table` / `view` |
| `schema(grantId, relPath, table)` | 表名作为参数传入 | `[{ cid, name, dataType, notNull, defaultValue, primaryKey }]` |
| `query(grantId, relPath, sql, params?, opts?)` | `opts = { limit?, timeoutMs? }` | `{ columns, rows, truncated }`，`rows` 是按列顺序的数组 |

```js
const result = await aiToolbox.sqlite.query(
  grant.id,
  "cache.db",
  "SELECT id, title FROM notes WHERE title LIKE ?1 LIMIT ?2",
  ["%todo%", 20],
  { limit: 20, timeoutMs: 5000 }
);
```

- 只接受单条 `SELECT` 或顶层 `WITH ... SELECT`；其他语句、多语句、`ATTACH` / `PRAGMA` / `INSERT` / `UPDATE` / `DELETE` / `REPLACE` / `DROP` / `CREATE` / `ALTER` / `VACUUM` / `REINDEX` / `LOAD_EXTENSION` 一律拒绝。
- 参数必须用 `?` 占位绑定；`schema` 的表名也走参数化 `pragma_table_info(?1)`，不要把表名拼进 SQL。
- 连接以 `SQLITE_OPEN_READ_ONLY | SQLITE_OPEN_NO_MUTEX` 打开，并设置 `PRAGMA query_only = ON`、2 秒 busy timeout 与 `progress_handler` 截止时间。
- `limit` 默认 1000、上限 5000；`timeoutMs` 默认 5000、限制在 1000–15000；单单元格最多 64 KiB、单次返回总量最多 4 MiB，超限置 `truncated: true`。
- 目标必须是 grant 内已存在的普通文件；不存在、目录或 symlink 都会被拒绝。需要先有 `sqlite:read` 权限。

#### 8.4.3 白名单网络 API（`aiToolbox.net.fetch`）

```js
const response = await aiToolbox.net.fetch("https://api.example.com/items?limit=10", {
  method: "POST",
  headers: { "content-type": "application/json" },
  body: { limit: 10 },        // 非字符串会 JSON.stringify
  timeoutMs: 10000,
  responseType: "text"        // 或 "base64"
});
// { status, statusText, ok, url, headers, isBinary, bodyText? | bodyBase64? }
```

- 需要 `net:fetch`，且 `aiToolbox.net.allowHosts` 不能为空；只允许 `http` / `https`，方法限 `GET` / `POST` / `PUT` / `PATCH` / `DELETE` / `HEAD`（默认 `GET`）。
- 请求宿主与最终 URL 的 host 必须命中白名单；`*.example.com` 不匹配裸 `example.com`。重定向由宿主手动跟随，最多 5 跳，**每一跳都重新校验协议与白名单**；`303` 与非 `GET`/`HEAD` 的 `301`/`302` 会改为 `GET` 并丢弃请求体。
- 请求头中的 `host`、`connection`、`content-length`、`transfer-encoding`、`proxy-authorization`、`te`、`trailer`、`upgrade` 会被丢弃；请求体与响应体各最多 10 MiB。
- 默认跟随应用的「自定义代理」设置；`localhost` / `127.0.0.1` / `::1` 始终直连，避免把本机请求绕进代理。
- `timeoutMs` 默认 30000，限制在 1000–120000；`responseType: "base64"` 强制按二进制返回，否则由 `Content-Type` 判断。

#### 8.4.4 隔离原生 Webview API（`aiToolbox.webview`）

```js
const view = await aiToolbox.webview.mount("preview", document.querySelector("#preview"), {
  url: "https://example.com/",
  profile: "default",   // 可选，默认 default
  visible: true
});

await view.navigate("https://example.com/next");
await view.setVisible(false);          // 切 Tab / 打开弹窗时避让
await view.setBounds({ x: 0, y: 0, width: 800, height: 400 });
await view.reload();
await view.unmount();
```

| 方法 | 说明 |
| --- | --- |
| `mount(slotId, elementOrRect, opts?)` | 创建或复用嵌入 Webview；`opts = { url, profile?, bounds?, visible? }`；传 DOM 元素时自动用 `ResizeObserver` + `resize`/`scroll` 节流同步矩形；返回句柄 `{ navigate, reload, setVisible, setBounds, unmount }` |
| `setBounds(slotId, rect)` | 更新矩形；`{ x, y, width, height }` |
| `setVisible(slotId, visible)` | 显示 / 隐藏 |
| `navigate(slotId, url)` | 导航到新的 `http` / `https` 地址 |
| `reload(slotId)` | 重新加载 |
| `unmount(slotId)` | 销毁嵌入 Webview 并停止矩形跟踪 |
| `openWindow(slotId, { url, title?, profile?, width?, height? })` | 打开独立插件窗口；宽默认 960（320–3840），高默认 720（240–2160） |

- `slotId` 与 `profile` 使用 `^[a-z0-9][a-z0-9_-]{0,39}$`；`profile` 省略时为 `default`。
- 每个插件最多同时存在 64 个 Webview（嵌入与独立窗口合计）；同一个 `slotId` 再次 `mount` / `openWindow` 会复用并导航，不重复计数。
- Webview 只允许 `http` / `https` 导航，重定向与 `target="_blank"` 也走同一守卫；它没有宿主页面的 Tauri 命令权限（未为插件 Webview 配置 capability），但仍是真实浏览器上下文，会自行加载远程页面与网络资源。
- 每个插件 + profile 使用独立数据目录 `<app_data>/plugins/webview-profiles/<plugin sha8>/<profile>/`，不同插件/ profile 的 Cookie、缓存与存储互不共享。
- 原生子 Webview 浮在宿主页面之上，不参与 iframe 的裁剪与滚动。宿主在 Tab 不可见、打开授权/选择对话框或其他遮罩层时会自动隐藏该 Tab 的原生 Webview；页面无需为切 Tab 自行处理，临时隐藏单个嵌入时用 `setVisible(false)`，销毁用 `unmount`。页面可通过 `magpie.visible` / `magpie.onVisibility` 暂停自己的轮询或动画。
- 插件禁用、卸载或重载时，宿主自动销毁该插件的全部嵌入与独立 Webview；不要假设跨插件生命周期的 Webview 会保留。
- 无头 / Docker 模式下没有原生 Webview：所有 `aiToolbox.webview.*` 调用（`mount` / `setBounds` / `setVisible` / `navigate` / `reload` / `unmount` / `openWindow`）返回 `unsupported_in_headless` 错误（`plugin extension native webviews are not available in headless mode`）；页面应捕获该错误并降级。

#### 8.4.5 本机进程 API（`aiToolbox.process`）

Tab 页面可以请求宿主启动本机可执行文件（`launch`）或执行一次并收集输出（`exec`）。该能力需要声明 `process:spawn`（写在 `aiToolbox.permissions` 或 `magpie.permissions`）；每次启动/执行都要先由宿主解析目标并弹窗向用户确认（已记住的相同组合除外），用户可勾选「记住相同路径 + 参数 + 工作目录」，之后同一组合不再重复弹窗。

```js
await aiToolbox.ready;

// 1) 显式路径：启动用户指定的本机程序，不等待退出
await aiToolbox.process.launch({ path: "C:\\Tools\\FanDesk.exe" });

// 2) grant 相对路径：执行已授权目录内的可执行文件并读取输出
const grants = await aiToolbox.fs.listGrants();
const notesGrant = grants.find((item) => item.declaredId === "notes");
const result = await aiToolbox.process.exec({
  grantId: notesGrant.id,
  relPath: "tools/convert.exe",
  args: ["--input", "board.png", "--output", "board.webp"],
  cwdGrantId: notesGrant.id,
  cwdRelPath: "out",
  timeoutMs: 30000,
  reason: "导出看板图片"
});
console.log(result.exitCode, result.stdout);
```

**方法**

| 方法 | 参数 | 返回 |
| --- | --- | --- |
| `launch(opts)` | `opts` 见下表 | 进程已创建即 resolve，不等待退出 |
| `exec(opts)` | 同上 | 进程结束或超时后 resolve |
| `listGrants()` | — | `ProcessGrant[]`，当前插件的全部进程授权 |
| `revokeGrant(grantId)` | 进程授权 id | `{ revoked: boolean }`；撤销后同一组合再次调用会重新弹窗 |

`opts` 字段：

| 字段 | 约束 |
| --- | --- |
| `path` | 显式可执行文件路径，支持 `~/`；必须是已存在的普通文件，宿主保存 canonical 绝对路径；与 `grantId` + `relPath` 二选一 |
| `grantId` | 文件系统 grant id（同 `aiToolbox.fs`）；必须已由用户批准且属于当前插件 |
| `relPath` | 相对 grant 根的可执行文件路径；逐段校验，拒绝 `..`、绝对路径、盘符、反斜杠与 symlink 逃逸；文件 grant 只能传空串 |
| `args` | 字符串数组，默认 `[]`；最多 64 项，单项 ≤ 4096 字节，禁止 NUL；按数组直接传给进程，不拼接命令行字符串 |
| `cwd` | 显式工作目录，支持 `~/`；必须是已存在的目录；与 `cwdGrantId` / `cwdRelPath` 二选一；全部省略时为可执行文件父目录 |
| `cwdGrantId` / `cwdRelPath` | 用文件系统 grant 的相对路径指定工作目录，路径边界校验同 `relPath` |
| `timeoutMs` | 仅 `exec`：默认 15000，超出 1000–60000 会被 clamp；超时后终止进程并返回 `timedOut: true` |
| `reason` | 可选；显示在确认弹窗里的申请理由，超过 500 字符会截断 |
| `mode` | 由宿主按调用的方法自动设为 `"launch"` / `"exec"`；页面传入会被忽略，不要依赖它 |

**返回结构**

`launch` 在进程创建成功后立即返回：

```json
{
  "launched": true,
  "pid": 20816,
  "elevated": false
}
```

`exec` 在进程结束或超时后返回：

```json
{
  "exitCode": 0,
  "stdout": "...",
  "stderr": "",
  "timedOut": false
}
```

- `launch` 以 detached 子进程启动，stdin / stdout / stderr 均为空，不等待退出也不捕获输出。
- `pid` 在 UAC 提权路径下为 `null`（`ShellExecuteW` 不返回进程句柄）；`elevated: true` 表示这次启动走了提权路径。
- `exitCode` 在进程被信号终止或超时时为 `null`；`timedOut: true` 表示超时后已终止进程。
- `exec` 的 stdout / stderr 各最多保留 256 KiB，超出部分直接被丢弃（不会报错，也没有截断标记）。
- `exec` 在 Windows 上以 `CREATE_NO_WINDOW` 启动，避免弹出控制台窗口；`exec` 不做 UAC 回退（提权进程无法重定向输出），需要提权的程序请用 `launch`。

**两段式审批**

1. 页面调用 `launch` / `exec` 后，Bridge 先请求宿主 `prepare`：校验插件已启用且声明 `process:spawn`，解析可执行文件、参数与工作目录，并向宿主前端返回内部结构 `{ approvalToken, executablePath, args, cwd, mode, reason, alreadyApproved }`。`approvalToken` 是 32 位 hex、**120 秒内一次性有效**；相同组合已记住时 `alreadyApproved: true`，宿主跳过弹窗直接执行。
2. 需要确认时，宿主弹出确认框，展示插件名、可执行文件、参数、工作目录与 `reason`；用户可勾选「记住这个组合」。
3. 用户确认后 Bridge 调用 `confirm`，宿主再次校验令牌、插件启用状态与 `process:spawn` 权限，然后创建进程；拒绝或关闭弹窗调用 `cancel`，Promise 以 `Error` reject（`User denied process execution`），页面应捕获后正常结束。
4. 令牌过期、重复使用、跨插件使用或任何输入变化都会导致确认失败，页面需要重新调用方法、重新走审批。

**安全模型**

- **绝不经过 `cmd` / `sh`**：宿主直接 `Command::spawn`，参数按数组传递，没有 shell 展开、通配符或管道语义。
- 显式 `path` 只接受已存在的普通文件，不搜索 `PATH`、不接受目录；grant 相对路径 canonicalize 后必须仍在已批准 grant 根内，`..`、绝对路径、盘符与任何 symlink 组件一律拒绝。
- 参数最多 64 项、单项 ≤ 4096 字节且禁止 NUL；`timeoutMs` 会被 clamp 到 1000–60000（默认 15000），超时会终止进程；stdout / stderr 各最多保留 256 KiB。
- `launch` 不等待退出，也不捕获输出；需要退出码或输出时用 `exec`。
- Windows 下 `launch` 直接 spawn 返回 `ERROR_ELEVATION_REQUIRED`（错误码 740）时，宿主改用 `ShellExecuteW` 原生触发 UAC，不伪造提权，并以 `elevated: true` 标记；`exec` 不做 UAC 回退。
- 每次启动/执行（包括已记住的组合）都在 Rust 侧重新校验插件存在、`enabled` 与 `process:spawn`；禁用插件后启动/执行立即失败。

**授权管理**

- 记住的组合持久化在 `<app_data>/plugins/extension-process-grants.json`（Windows 默认 `%APPDATA%/com.ai-toolbox/plugins/`），按 `(pluginId, canonical exe, args, cwd)` 去重；`ProcessGrant`（Rust `ExtensionProcessGrant`）形如 `{ id, pluginId, executablePath, args, cwd, label, grantedAt }`，`cwd` 是批准时解析出的 canonical 工作目录（缺省即可执行文件父目录）。
- `listGrants()` 返回当前插件的全部进程授权；`revokeGrant(grantId)` 返回 `{ revoked: boolean }`，撤销后同一组合下次调用会重新弹窗。
- 禁用插件保留授权，但启动/执行调用会被拒绝；卸载时只有显式「清除数据」才会一并删除该插件的进程授权。

#### 8.4.6 渠道额度 API（`aiToolbox.channels`）

扩展 Tab / 普通页面可以通过 `window.aiToolbox.channels` 读取脱敏后的渠道额度快照，或为自定义渠道上报本插件抓取到的额度。每次调用都由 Rust 重新读取插件记录，校验插件已启用并声明对应权限；权限不足、插件禁用或目标不存在时 Promise 以 `Error` reject。

| 方法 | 权限 | 参数与返回 |
| --- | --- | --- |
| `listQuotas()` | `channels:quota:read` | 返回 `{ pluginAccounts, customChannels }`：`pluginAccounts` 是已登录插件账号的脱敏摘要，`customChannels` 是 `ChannelQuotaRecord[]`（按渠道分组，含 `channelId` / `accountScope` / `entries[]` / `updatedAt`；`entries[].source` 为 `builtin` / `path` / `plugin`，`sourcePluginId` 只在 `source = "plugin"` 时有值）。只返回仓库里已缓存且渠道仍存在的快照，不向供应商发起请求，也不启动 Bun |
| `reportQuota(channelId, payload)` | `channels:quota:write` | 为存在的自定义渠道保存一条本插件上报的额度快照并返回 `ChannelKeyQuotaSnapshot`；成功后广播 `config-changed`（`custom-channel-quotas`）。`source` 永远是 `plugin`、`sourcePluginId` 永远是当前插件 id，payload 里的 `source` / `sourcePluginId` 会被忽略 |

`reportQuota` 的 `payload`（JSON 对象，序列化后 ≤ 256 KiB）字段：

| 字段 | 约束 |
| --- | --- |
| `accountScope` | 可选布尔，默认 `false`；为 `true` 时快照按账号级存储（`keyRef` 固定为 `__account__`） |
| `keyRef` | 可选字符串：`__account__` 或 16 位 hex 的 SHA-256 前缀；省略时按账号级处理 |
| `keyPreview` | 可选字符串，≤ 64 字符；未带掩码符号（`...` / `•` / `*`）时宿主会再掩码，绝不保存原始 Key |
| `plan` / `error` | 可选字符串：`plan` ≤ 256 字符，`error` ≤ 1024 字符 |
| `ok` | 可选布尔，默认 `true`；为 `false` 时不保存 `items`，并将 `error` 记为失败原因 |
| `items` | `ok` 为真时最多 64 条；每条 `{ kind: "balance" \| "window" \| "text", label?, remaining?, used?, total?, unit?, percent?, resetsAt?, display?, isValid?, invalidMessage?, extra? }`；数值必须有限且绝对值 ≤ 1e15，`percent` clamp 到 0–100，`resetsAt` 必须是 RFC3339，文本长度均有上限（`display` 512、`extra` 512、`label` 256、`unit` 32） |

```js
await aiToolbox.ready;

// 读取所有已缓存额度（需要 channels:quota:read）
const { pluginAccounts, customChannels } = await aiToolbox.channels.listQuotas();

// 为某个自定义渠道上报本插件抓到的余额（需要 channels:quota:write）
await aiToolbox.channels.reportQuota("custom-1234", {
  keyRef: "0123456789abcdef",
  keyPreview: "sk-a...1234",
  plan: "Relay",
  items: [{ kind: "balance", label: "Balance", remaining: 3.5, unit: "USD", display: "$3.50" }],
});
```

权限必须在 `package.json` 的 `aiToolbox.permissions`（或 `magpie.permissions`）声明；`channels:quota:read` 与 `channels:quota:write` 相互独立，只读页面不要申请写权限。轮询刷新由插件自己的定时任务或页面逻辑触发，宿主不会为插件自动周期查询。

#### 8.4.7 网关统计 API（`aiToolbox.gateway`）

网关首页自定义画布上的插件组件（`aiToolbox.gatewayWidgets`）除了普通页面 Bridge 外，还可以通过 `window.aiToolbox.gateway` 读取网关统计。每次调用都由 Rust 重新读取插件记录，校验插件存在、已启用并声明 `gateway:stats:read`；底层直接调用网关首页统计使用的 `usage_stats` 查询（同一份 SQLite 明细与日 rollup、同一套时间窗与 `cliKey` 过滤、同一个本地会话用量开关），因此组件展示与网关统计页保持 100% 同口径。组件页面托管在本机静态服务的 `gateway-widget:<widgetId>` token 作用域下，插件禁用或卸载时 token 立即吊销。

| 方法 | 权限 | 参数 | 返回 |
| --- | --- | --- | --- |
| `getSummary(params?)` | `gateway:stats:read` | 可选 `{ cliKey?, startDate?, endDate? }`（日期为 Unix 秒；`cliKey` 为内置工具 key 或精确的 `agent:<id>`） | 与 `proxy_gateway_usage_summary` 相同的 `GatewayUsageSummary`（`total_requests` / `total_cost_usd` / `total_tokens` / `success_rate` 等） |
| `getTrends(params?)` | `gateway:stats:read` | 同上 | `GatewayUsageTrendPoint[]`，按时间桶升序；口径同 `proxy_gateway_usage_trends` |
| `getProviderStats(params?)` | `gateway:stats:read` | 同上 | `GatewayProviderStats[]`；口径同 `proxy_gateway_provider_stats` |
| `getModelStats(params?)` | `gateway:stats:read` | 同上，另支持 `groupBy?: "requested" \| "upstream"`（默认 `upstream`；也可写 `group_by`） | `GatewayModelStats[]`；口径同 `proxy_gateway_model_stats` |
| `getProjectStats(params?)` | `gateway:stats:read` | 同上 | `GatewayProjectStats[]`；口径同 `proxy_gateway_project_stats`（仅本地会话用量带项目路径） |
| `getSummaryByCli(params?)` | `gateway:stats:read` | 可选 `{ startDate?, endDate? }` | `GatewayUsageSummaryByCli[]`；口径同 `proxy_gateway_usage_summary_by_cli` |
| `getTools()` | `gateway:stats:read` | — | `{ builtIn: string[], dynamic: GatewayDynamicUsageTool[] }`：`builtIn` 为全部内置用量工具 key（含 `agent` 汇总桶），`dynamic` 为已安装/有历史的动态插件 CLI（`key` 为 `agent:<id>`，附 `agent_id` / `name` / `zh_name` / `en_name` / `installed` / `has_usage`） |
| `onFilterChange(fn)` | — | 回调 `fn({ cliKey, preset, startDate, endDate, refreshSeq })` | 无返回值；监听父窗口推送的 `gatewayFilter` 事件。宿主记住最近一次 filter，若 `onFilterChange` 晚于事件注册会立即补发一次 |
| `resize(height)` | — | 目标高度（CSS 像素，向上取整，非正数忽略，上限 10000） | 无返回值；向父窗口发送 `{ magpie: 1, event: "size", data: { height } }`，让网关组件框架按内容自适应高度 |

```js
await aiToolbox.ready;
// 需要 package.json 的 aiToolbox.permissions 声明 gateway:stats:read
const [summary, tools] = await Promise.all([
  aiToolbox.gateway.getSummary({ cliKey: "claude" }),
  aiToolbox.gateway.getTools(),
]);
aiToolbox.gateway.onFilterChange(({ cliKey, startDate, endDate, refreshSeq }) => {
  // 宿主筛选变化时按同一 filter 重新拉取；refreshSeq 变化表示手动刷新
  console.log(cliKey, startDate, endDate, refreshSeq);
});
aiToolbox.gateway.resize(280);
```

- `params` 可直接传 `{ cliKey, startDate, endDate, groupBy? }` 或省略/null（`groupBy` 仅 `getModelStats` 使用）；同时接受 snake_case 别名 `cli_key` / `start_date` / `end_date` / `group_by`；`cliKey` 或 `groupBy` 非法时 Promise 以 `Error` reject。
- 这些方法与宿主命令 `plugins_page_bridge_gateway_stats` 对应（`action` 分别为 `summary` / `trends` / `providerStats` / `modelStats` / `projectStats` / `summaryByCli` / `tools`）；组件列表与会话由 `plugins_list_gateway_widgets` / `plugins_open_gateway_widget` / `plugins_close_gateway_widget` 提供。
- 插件组件页面不直接访问 SQLite 或网络，同样只能通过 `window.aiToolbox` 调用宿主能力；`gateway:stats:read` 只读，不返回请求正文、凭据或渠道密钥。

#### 8.4.8 通知 API（`aiToolbox.notify`）

插件页面（普通 `magpie.page(s)` 页面、扩展 Tab、内嵌面板与网关首页组件）可以通过 `window.aiToolbox.notify.send(title, body, data?)` 经用户配置的桌面通知与启用渠道发送一条通知。`window.aiToolbox`、`window.aiToolboxPlugin` 与 `window.magpie` 指向同一对象，因此 `magpie.notify.send(...)` 等价。每次调用都会由 Rust 重新读取插件记录，校验插件已安装、已启用并声明 `tasks:notify`；未声明权限、插件停用或载荷非法时 Promise 以 `Error` reject。

| 方法 | 权限 | 参数与返回 |
| --- | --- | --- |
| `send(title, body, data?)` | `tasks:notify` | `title` / `body` 为字符串（`null`/`undefined` 归一为空串）；`data` 可选，必须是普通 JSON 对象（数组/非对象会被忽略）；返回 `{ sent: boolean, channels: string[], errors: string[] }`，与 `host` 任务及 `plugin tasks notify send` 同一返回结构 |

- 载荷校验与其它通知入口一致：`title` trim 后 ≤120 字符、`body` trim 后 ≤2000 字符、二者不能同时为空、`data` 序列化 ≤32 KiB；违反时由后端拒绝。
- 调用路径：Bridge 发送 `extension.notify.send`，前端宿主转发给 Rust 命令 `plugins_page_bridge_notify_send`，再调用 `tasks::notify::send_plugin_notification`（`event_name = "plugin"`）——与 Provider 插件的 `input.magpie.notify` 共用同一后端函数与用户通知设置，但不带 `taskId`，因此不读取任何任务实例的 `notifyAllowed` 开关。
- 通知渠道在「插件中心 → 定时任务 → 通知渠道」或 CLI `aitoolbox plugin tasks notify get|set|test` 配置；没有启用的渠道且桌面通知关闭时返回 `sent: false`，不算错误。
- 页面运行在沙箱 iframe 中，发送通知不会暴露任何渠道凭据或 URL；返回的 `channels` 只是渠道名称（如 `desktop` / `wecom`）。

### 8.5 系统托盘快捷菜单（`aiToolbox.tray` 与 `window.aiToolbox.tray`）

扩展插件可以在系统托盘挂一个自己的子菜单，让用户不打开主窗口就能触发插件动作。菜单有两种来源：

1. **静态清单**：`package.json` 的 `aiToolbox.tray`，随安装记录持久化，`plugin reload` 后按新清单重建。
2. **运行时覆盖**：声明 `tray:menu` 的 Tab 页面调用 `aiToolbox.tray.setItems(items)`。覆盖只存在进程内，应用重启或 `clear()` 后回到静态清单；空数组 `[]` 是有效覆盖，表示临时隐藏菜单。

宿主每次重建托盘都按「动态覆盖 > 静态清单」计算有效菜单，只渲染已启用且至少有一条菜单项的插件。纯 tray 包归 `kind: "extension"`，不启动 Bun。菜单标题按当前界面语言从 `tray.titles` → `tray.title` → 插件显示名选取；菜单项同理从 `item.titles` → `item.title` 选取。

#### 清单字段

```json
{
  "aiToolbox": {
    "permissions": ["tray:menu", "webview:embed"],
    "tray": {
      "title": "My Board",
      "titles": { "zh": "我的看板" },
      "items": [
        { "id": "open-board", "title": "Open board", "action": "openTab", "tabId": "board" },
        { "type": "separator" },
        { "type": "check", "id": "sync", "title": "Auto sync", "checked": true,
          "action": "event" },
        { "type": "submenu", "title": "More", "children": [
          { "id": "open-settings", "title": "Settings", "action": "openWindow",
            "url": "https://example.com/settings" }
        ] }
      ]
    }
  }
}
```

`aiToolbox.tray`：

| 字段 | 约束 |
| --- | --- |
| `title` / `titles` | 子菜单标题；`titles` 是语言代码到标题的映射，空标题回退插件显示名 |
| `items` | 菜单项数组；**含嵌套项总计最多 64 项**；最多两层（顶层 + 一级 `submenu.children`） |

`aiToolbox.tray.items[]`：

| 字段 | 约束 |
| --- | --- |
| `kind` / `type` | `item`（默认）/ `check` / `separator` / `submenu`；两个拼写等价 |
| `id` | `item` / `check` 必填；`^[a-z0-9][a-z0-9_-]{0,39}$`；同一插件内（含嵌套）唯一 |
| `title` / `titles` | 非 `separator` 必填；trim 后 1–120 字符；`titles` 按语言覆盖 |
| `enabled` | 布尔，默认 `true`；`false` 时菜单项灰显 |
| `checked` | `check` 的初始勾选态，默认 `false` |
| `action` | `openTab` / `openWindow` / `event`，默认 `event` |
| `tabId` | `openTab` 的目标 Tab；缺省用插件第一个 Tab（`tabId` 必须是已声明的 Tab） |
| `openTab` | `event` 动作是否同时拉起主窗口并导航到该 Tab，默认 `false` |
| `url` | `openWindow` 必填；只能 `http` / `https`，与 `aiToolbox.webview.openWindow` 同一套 URL 校验 |
| `profile` / `width` / `height` | `openWindow` 的可选 profile（默认 `default`）与窗口尺寸（宽 320–3840、高 240–2160） |
| `children` | 仅 `submenu` 允许；`separator` 与普通项带 `children` 会被拒绝 |

整份菜单校验失败时：混合插件只跳过托盘菜单并写 warning，其它能力照常安装；纯 tray 包安装失败并返回 `Invalid aiToolbox.tray declaration`。菜单项的 `id` 只在插件内唯一，不需要与其它插件协调。

#### 权限与生命周期

- `tray:menu` 只约束运行时 `setItems` / `clear` / `getItems`；**静态 `aiToolbox.tray` 清单不需要**该权限。
- `openWindow` 动作复用原生 Webview 宿主，因此还需要 `webview:embed`；缺少时报 `does not declare the 'webview:embed' permission`。
- 插件必须处于启用状态；禁用、卸载或重载时宿主会清除该插件的动态覆盖并立即刷新托盘。应用重启同样丢弃运行时覆盖。
- `check` 项的点击会把新勾选态写入动态覆盖（静态清单首次点击时先克隆成动态覆盖）再刷新托盘，因此重启或 `clear()` 后勾选态回到清单声明的值。

#### 三种动作

| `action` | 行为 |
| --- | --- |
| `openTab` | 拉起主窗口并导航到 `/workbench/<pluginId>/<tabId>`（`tabId` 缺省取第一个 Tab），同时向页面 emit 点击事件 |
| `openWindow` | 调用 `webview:embed` 的 `openWindow` 打开独立窗口；不导航主窗口 |
| `event` | 只向页面 emit 点击事件；`openTab: true` 时额外拉起主窗口并导航。适合后台静默投递给保活中的 Tab |

点击事件 payload（`aiToolbox.tray.onClick(fn)` 收到）：

```json
{ "seq": 12, "pluginId": "my-extension", "tabId": "board", "itemId": "sync", "checked": true }
```

- `seq` 是进程内全局递增序号，用于去重或排序；`tabId` 在未解析到 Tab 时为 `null`；`checked` 对非 `check` 项恒为 `false`。
- 事件只在插件 Tab 页面存活时才能被 `onClick` 收到（`keepAlive: true` 的 Tab 离开后仍保留）。需要确保用户看得到的动作，用 `openTab` 或 `event + openTab: true`。

#### `window.aiToolbox.tray` Bridge

| 方法 | 参数 | 返回 |
| --- | --- | --- |
| `setItems(items)` | `PluginTrayMenuItem[]`（与静态清单同一形状，最多 64 项） | 新的 `{ source: "dynamic", title, titles, items }` |
| `clear()` | — | `void`；删除动态覆盖，恢复静态清单 |
| `getItems()` | — | `{ source: "dynamic" \| "manifest" \| "none", title, titles, items }` |
| `onClick(fn)` | 点击回调 | `void`；回调参数见上面的 payload。注册前的点击会缓冲，注册后按顺序补发 |

- 无头 / Docker 模式下没有系统托盘：`setItems` / `getItems` 返回 `unsupported_in_headless` 错误（`system tray menus are not available in headless mode`），`clear()` 为 no-op；静态 `aiToolbox.tray` 清单不会渲染，`onClick` 也不会收到事件。页面应捕获该错误并降级。

```js
await aiToolbox.ready;

// 用运行时数据替换静态菜单（需要 tray:menu）
await aiToolbox.tray.setItems([
  { id: "open-board", title: "Open board", action: "openTab", tabId: "board" },
  { type: "separator" },
  { type: "check", id: "sync", title: "Auto sync", checked: true, action: "event" },
]);

aiToolbox.tray.onClick(async ({ itemId, checked }) => {
  if (itemId === "sync") {
    // 宿主已翻转并刷新勾选态；这里只需要执行副作用
    await aiToolbox.storage.set("auto-sync", checked);
  }
});

console.log(await aiToolbox.tray.getItems());
// 需要恢复 package.json 的静态菜单时：
// await aiToolbox.tray.clear();
```

### 8.6 最小可运行示例

假设清单中声明了 `notes` root（`mode: "readwrite"`）、`cache.db` 位于该目录，`api.example.com` 在 `allowHosts` 中，并已声明 `fs:read`、`fs:write`、`sqlite:read`、`net:fetch`、`webview:embed`：

```html
<!doctype html>
<html lang="zh">
<head>
  <meta charset="utf-8" />
  <title>Workspace</title>
  <script src="_magpie/bridge.js"></script>
  <style>
    body { font: 13px/1.5 system-ui, sans-serif; margin: 0; padding: 16px; }
    #preview { width: 100%; height: 320px; border: 1px solid #8884; border-radius: 8px; overflow: hidden; }
    pre { white-space: pre-wrap; }
  </style>
</head>
<body>
  <button id="pick">选择日志目录</button>
  <div id="preview"></div>
  <pre id="output"></pre>
  <script>
    (async () => {
      await aiToolbox.ready;

      const output = document.querySelector("#output");
      const print = (value) => {
        output.textContent = JSON.stringify(value, null, 2);
      };

      let grant = (await aiToolbox.fs.listGrants())
        .find((item) => item.declaredId === "notes");
      if (!grant) grant = await aiToolbox.fs.requestRoot("notes");

      print(await aiToolbox.fs.list(grant.id, "", { limit: 50 }));
      await aiToolbox.fs.writeText(grant.id, "last-run.txt", new Date().toISOString());

      document.querySelector("#pick").onclick = async () => {
        const picked = await aiToolbox.fs.pickDirectory({ mode: "read", label: "日志目录" });
        if (!picked) return;
        print(await aiToolbox.fs.list(picked.id, "", { recursive: true, limit: 100 }));
      };

      const result = await aiToolbox.sqlite.query(
        grant.id,
        "cache.db",
        "SELECT id, title FROM notes WHERE title LIKE ?1 LIMIT ?2",
        ["%todo%", 20],
        { limit: 20, timeoutMs: 5000 }
      );
      console.log("sqlite", result);

      const response = await aiToolbox.net.fetch("https://api.example.com/ping", {
        timeoutMs: 10000
      });
      console.log("net", response.status, response.bodyText);

      const view = await aiToolbox.webview.mount("preview", document.querySelector("#preview"), {
        url: "https://example.com/",
        profile: "default"
      });
      addEventListener("pagehide", () => { void view.unmount(); }, { once: true });
    })().catch((error) => {
      document.querySelector("#output").textContent = String(error);
    });
  </script>
</body>
</html>
```

**B. `aiToolbox.gatewayWidgets` 最小包**

`package.json`：

```json
{
  "name": "my-gateway-widget",
  "version": "0.1.0",
  "aiToolbox": {
    "permissions": ["gateway:stats:read"],
    "gatewayWidgets": [
      {
        "id": "today-cost",
        "title": "今日费用",
        "titles": { "zh": "今日费用" },
        "entry": "widget.html",
        "defaultSpan": "half",
        "defaultHeight": 220
      }
    ]
  }
}
```

`widget.html`：

```html
<!doctype html>
<html lang="zh">
  <head>
    <meta charset="utf-8" />
    <script src="_magpie/bridge.js"></script>
    <style>
      body { margin: 0; padding: 16px; font: 13px/1.5 var(--magpie-font); color: var(--magpie-fg); background: transparent; }
      .value { font-size: 28px; font-weight: 600; color: var(--magpie-accent); }
      .muted { color: var(--magpie-muted); }
    </style>
  </head>
  <body>
    <div>今日请求费用（USD）</div>
    <div class="value" id="cost">—</div>
    <div id="meta" class="muted"></div>
    <script>
      (async () => {
        await aiToolbox.ready;
        const cost = document.querySelector("#cost");
        const meta = document.querySelector("#meta");

        async function refresh(filter) {
          const summary = await aiToolbox.gateway.getSummary({
            cliKey: filter?.cliKey || undefined,
            startDate: filter?.startDate,
            endDate: filter?.endDate,
          });
          cost.textContent = summary.total_cost_usd ?? "0";
          meta.textContent = `请求 ${summary.total_requests ?? 0} 次`;
          aiToolbox.gateway.resize(document.documentElement.scrollHeight);
        }

        aiToolbox.gateway.onFilterChange((filter) => { void refresh(filter); });
        await refresh();
        new ResizeObserver(() => aiToolbox.gateway.resize(document.documentElement.scrollHeight))
          .observe(document.body);
      })().catch((error) => {
        document.querySelector("#cost").textContent = String(error);
      });
    </script>
  </body>
</html>
```

组件页面可用的 Bridge 只有 `gateway` / `channels` / `notify` 与基础 `options` / `read`（见 §5.3 能力矩阵）；`getSummary` 返回 `GatewayUsageSummary`（`total_requests` / `total_cost_usd` / `total_tokens` / `success_rate` 等，字段名以 `proxy_gateway_usage_summary` 为准）。

### 8.7 安全模型与验收清单

- Tab 页面是沙箱静态页面：不能直接读写磁盘、打开数据库或访问网络；一切宿主能力都经 `window.aiToolbox` 转交父窗口，并由 Rust 侧重新校验插件启用状态、权限与 grant。
- 文件访问始终限制在用户批准的 grant 内；路径校验拒绝 `..`、绝对路径、盘符、Windows 保留名与 symlink 逃逸，写入使用原子替换。
- SQLite 使用只读连接 + `query_only` + 单条 `SELECT` / `WITH ... SELECT` 白名单，参数必须绑定。
- 网络只访问声明过的 host；重定向逐跳重新校验，禁止绕过白名单。
- 原生 Webview 使用独立 profile、无宿主 Tauri 命令权限、每插件最多 64 个；禁用/卸载/重载时随插件销毁。
- 托盘菜单只渲染已启用插件的有效菜单；菜单项 id 不透明（`ext_tray_<sha8>::<seq>`），点击只能命中宿主当前登记的动作，`openWindow` 仍走 `webview:embed` 与 URL 校验。
- 页面外链与同源策略默认全部关闭：`aiToolbox.pageCsp` 只是申请，`allowExternalCsp` / `allowSameOrigin` 默认 `false`，必须由用户显式批准（`plugin page-policy set` 或桌面插件详情）；升级或重装新增未批准外链源时 `allowExternalCsp` 自动重置为 `false` 需重新审阅；变更策略立即吊销该插件全部旧页面 token。
- 无头单端口下插件页面与主面板同源，服务端保存 `allowSameOrigin: true` 直接返回 400，页面打开时 `effectiveAllowSameOrigin` 强制为 `false`（前后端双重硬拒绝，防 Cookie / `/_rpc` 逃逸）；只有桌面端独立回环端口，或无头模式配置 `AI_TOOLBOX_PLUGIN_PORT` / 与 `AI_TOOLBOX_PUBLIC_URL` 异源的 `AI_TOOLBOX_PLUGIN_ORIGIN` 时才允许开启。
- 通知通道需要 `tasks:notify` 且只发往用户配置的桌面通知与启用渠道：页面 `window.aiToolbox.notify.send`、`host` 任务 `ctx.notify.send`、Provider 插件 `input.magpie.notify` 共用同一后端与载荷上限；内部 `/v1/magpie/notify` 仅本机回环且强制 `X-AI-Toolbox-Host-Token`，普通 API Key 或远程连接不可用，不记请求日志。
- 验收顺序：
  1. `aitoolbox plugin install <本地目录> --json` → `aitoolbox plugin reload <id> --json`，确认 `plugin list --json` 中 `kind` 为 `extension`，`contributions.hasTabs` / `hasReaders` 符合预期。
  2. 主顶栏出现 Tab，打开后 `await aiToolbox.ready` 成功，页面无 CSP / 404 错误。
  3. `requestRoot` 或 `pickDirectory` 完成授权后，`list` / `readText` / `writeText` / `revokeGrant` 均按预期工作；撤销后操作应报错。
  4. `sqlite.query` 能读；把语句改成 `UPDATE` / `DELETE` / 多语句应被拒绝。
  5. `net.fetch` 能访问白名单 host；未声明的 host 应报 `not in this plugin's net.allowHosts`。
  6. 嵌入 Webview 能跟随元素缩放；切换 Tab 或打开弹窗时原生 Webview 自动隐藏、不留悬浮遮挡，离开 Tab 时页面调用 `unmount`。
  7. 托盘出现插件子菜单；点击 `openTab` 项能打开工作台并触发 `onClick`，点击 `check` 项勾选态立即翻转，`setItems([])` 后子菜单消失，`clear()` 后恢复静态清单。
  8. 禁用插件：Tab 消失、Webview 被销毁、托盘菜单立即消失，所有 `fs.*` / `sqlite.*` / `net.fetch` 调用被拒绝；重新启用并重新授权后恢复。
  9. 页面策略：声明 `aiToolbox.pageCsp` 后 `aitoolbox plugin page-policy get <id>` 能看到 `pageCsp` 且 `allowExternalCsp=false`；`plugin page-policy set <id> --allow-external-csp true` 后重新打开页面，响应 CSP 包含声明源；无头单端口模式执行 `--allow-same-origin true` 应返回 400，桌面端或配置独立插件入口后生效并吊销旧页面 token。

### 8.8 插件定时任务（`aiToolbox.tasks`）

插件定时任务有三个入口，共用同一套任务实例：`package.json` 的 `aiToolbox.tasks[]`（清单任务）、桌面端「插件中心 → 定时任务」（`/plugins/tasks`）里的「任务实例 / 任务脚本」双视图，以及 CLI `aitoolbox plugin tasks`（任务实例、脚本、通知渠道全量管理；命令树与参数见 `references/control-cli.md` §2.2）。任务实例按来源分为 `script` / `manifest` / `dynamic` 三种；只有 `dynamic` 任务由插件页面在运行时创建。

- 「任务实例」视图：搜索与来源/状态筛选、启用停用、改排期与超时、填写声明式表单、立即运行、查看/清空运行记录、配置通知渠道。`manifest` 任务由清单同步；**所有任务实例都可删除**，包括某清单任务的最后 1 条实例：删除最后 1 条会在 `PluginSettings.dismissedManifestTasks` 记录 `"{pluginId}:{pluginTaskId}"`，后续清单同步保持该模板为 0 条而不是重新创建；手动从模板新建实例或卸载插件会清除对应 dismissal。声明 `browserCapture` 的任务在桌面端还提供内置浏览器登录/手动签到、查询余额与状态（声明 `check_status` 动作时）和清除浏览器登录态入口；在 Web/Docker 无头面板（`isWebRuntime()`）中同样展示任务行的 `🌐` 按钮与任务菜单「打开站点手动签到」入口：点击后在当前浏览器的新标签页打开任务的 `http(s)` 站点（`urlField` 字段值 + `entryPath`，`entryPath` 缺省 `/console`）并弹出刷新弹窗，用户在新标签页手动登录/签到后点击「我已签到，刷新余额与状态」执行任务的 `check_status` 动作（未声明该动作时回退为 `runPluginTask`）以刷新余额、状态摘要与运行结果；Web/Docker 面板不提供「清除浏览器登录态」，配置抽屉的「内置浏览器登录获取」自动捕获按钮也仅桌面端显示。
- 「任务脚本」视图：新建/编辑 `.task.js` 单文件脚本、导入/导出 `.task.js`、可视化 ↔ 代码双向同步、沙箱试跑。试跑不写任务实例、不真实外发通知，但 `ctx.http` 仍会真实请求脚本允许的域名（见 §8.8.5 与 §8.8.9）；CLI 可用 `aitoolbox plugin tasks scripts preview --source-task-id <id>` 在后端安全复用已有任务密钥。

#### 8.8.1 三种来源与生命周期

| 来源 | 创建方式 | 关键语义 |
| --- | --- | --- |
| `script` | 在「任务脚本」创建 `.task.js`，再创建实例引用它（`scriptId`） | 实例保存自己的启用状态、排期、表单值、密钥与运行历史；编辑脚本正文/字段不会回写这些实例状态 |
| `manifest` | `package.json` 的 `aiToolbox.tasks[]`，安装或 `plugin reload` 时同步 | 按 `(pluginId, pluginTaskId)` 幂等匹配，同一任务可复制出多条独立实例（用于同一模板配置多个站点/账号）；同步时覆盖同一 `(pluginId, pluginTaskId)` 下全部实例的契约字段，仅在清单移除该任务 id 时连同运行记录与任务存储一起清理 |
| `dynamic` | 插件页面调用 `window.aiToolbox.tasks.register(spec)` | 单插件最多 32 条；只有动态任务可以 `unregister` |

`script` 任务的细节：

- 实例创建时若没有单独填写 `domains`，会把脚本当时的 `permissions.domains` 复制进实例；之后修改脚本的 `domains` 不会回写已有实例。脚本正文、字段定义与 `permissions.notify` 在每次运行时重新读取。
- 脚本被禁用（`enabled=false`）时它的实例不会运行；脚本本身的启停与通知开关在「任务脚本」编辑器或 `aitoolbox plugin tasks scripts patch` 里维护，`aitoolbox plugin tasks set` 只改任务实例。
- 删除脚本会先停止由它创建的运行中实例，再级联删除实例、运行记录与加密任务存储。

`manifest` 同步的保留/重置规则（对应 `store::sync_manifest_tasks_for_plugin`）：

| 字段 | 安装 / `plugin reload` 时 |
| --- | --- |
| `name` | 未改名的默认实例随清单 `title` 同步；用户手动改名或复制出的副本（`name_customized`）保留自定义名称，不被覆盖 |
| `description` / `runner` / `entry` / `tabId` / `timeoutSecs` / `domains` | 用清单当前值覆盖同一 `(pluginId, pluginTaskId)` 下的全部实例；`timeoutSecs` clamp 到 `1..=300`；`domains` 在任务声明自身 `domains` 时取任务级列表（允许 `"*"`），未声明时取插件当前的 `net.allowHosts` |
| `enabled` / `schedule` / `values` / `secretsEnc` / `notifyAllowed` | 保留用户值 |
| `statusSummary` / `lastRunAt` / `nextRunAt` / `lastStatus` / `lastDurationMs` / `lastMessage` / `lastError` / `createdAt` | 保留 |
| 新建任务 | `enabled = defaultEnabled`、`schedule = defaultSchedule`、`notifyAllowed = true`，表单值与密钥为空 |
| 复制实例 | 同一 `(pluginId, pluginTaskId)` 可存在多条独立实例（用于同一模板配置多个站点/账号）；`plugin reload` 同步全部实例的契约字段，仅在清单移除该任务 id 时连同运行记录与任务存储一起清理；所有实例均可删除，删除最后 1 条会写入 `dismissedManifestTasks` 防止清单同步复活 |
| 删除最后一条实例 | 删除任务记录、运行日志、任务存储与内置浏览器 Profile，并在 `PluginSettings.dismissedManifestTasks` 记录 `"{pluginId}:{pluginTaskId}"`；之后安装/重载/清单同步跳过该模板；用户手动新建同模板实例会清除 dismissal；卸载插件清除该插件的全部 dismissal |
| 清单中已删除的任务 | 删除该任务 id 下全部实例的任务记录、运行日志与任务存储（不写入 dismissal） |

清单任务在运行时的域名列表：任务在清单中声明自身 `domains` 时优先使用任务级 `domains`（允许 `"*"`，仍受沙箱 SSRF 守卫保护，会拒绝私网 / 回环地址）；未声明时沿用插件 `aiToolbox.net.allowHosts`。`aiToolbox.net.allowHosts` 本身仍不允许 `"*"`。

清单中单条任务校验失败时，该条任务跳过并记录原因；混合插件继续安装其它能力，纯任务包若没有任何合法任务则安装失败。

`dynamic` 的细节：

- `register` 创建的任务 `source = "dynamic"`。`unregister` 只接受动态任务：对 `manifest` 任务返回 `Only dynamic tasks can be unregistered; manifest task '<id>' is managed by package.json`，对 `script` 任务返回 `Only dynamic tasks can be unregistered; task '<id>' is not a dynamic task`。
- 卸载插件总会删除该插件的任务记录并尽力清理各任务的内置浏览器 Profile；是否保留运行日志与加密任务存储由卸载时的「清除数据」决定。禁用插件会停止运行中的任务，任务记录保留。

#### 8.8.2 清单字段（`aiToolbox.tasks[]`）

最多 32 条；`id` 匹配 `^[a-z0-9][a-z0-9_-]{0,39}$` 且在插件内唯一。

| 字段 | 约束 |
| --- | --- |
| `id` | 必填；`^[a-z0-9][a-z0-9_-]{0,39}$`；插件内唯一 |
| `title` / `titles` / `description` | 任务中心展示文案；`title` 为空时回退 `id`；`titles` 是语言代码到标题的映射 |
| `runner` | `sandbox` / `event` / `host` |
| `entry` | `sandbox` 必填；包内相对 `.js` / `.mjs`，≤ 256 KiB；拒绝绝对路径、`..`、反斜杠与 symlink 逃逸 |
| `tabId` | `event` 可选；接收任务回传的目标 Tab id；省略时发给该插件任一已打开的页面 |
| `defaultSchedule` | 默认排期；省略时为 `{ "kind": "cron", "expr": "0 9 * * *" }`；安装时写入任务，用户可再修改 |
| `defaultEnabled` | 默认 `true`；任务仍受插件启用状态约束 |
| `timeoutSecs` | 默认 60；`0` 归一为 60，最终 clamp 到 `1..=300` |
| `domains` | 可选字符串数组，最多 64 条；支持精确域名、`*.domain` 或 `*`（经 `normalize_domain` 校验；仍受沙箱 SSRF 守卫拒绝私网/回环）；省略时继承插件 `aiToolbox.net.allowHosts` |
| `fields[]` | 任务表单字段，最多 64 条；见 §8.8.3 |
| `actions[]` | 手动动作，最多 16 条；见 §8.8.3 |
| `statusFields[]` | 状态摘要字段，最多 16 条；见 §8.8.3 |
| `browserCapture` | 可选；声明任务级持久化内置浏览器捕获契约，见下文与 §8.8.5 |

`browserCapture` 形状（清单任务与 `.task.js` 头部均支持；动态任务不支持）：

```json
{
  "urlField": "baseUrl",
  "entryPath": "/console",
  "localStorageKeys": ["user"],
  "onCaptureAction": "sync_browser_session"
}
```

- `urlField` 必须是合法字段 key（默认 `baseUrl`），指向保存目标站点根地址的表单字段；`entryPath` 必须以 `/` 开头、≤ 256 字符且不含 `..` 或控制字符（默认 `/console`）；`localStorageKeys` 最多 16 个、每个 ≤ 64 字符且去重（默认 `[]`）；`onCaptureAction` 必须是合法动作标识（默认 `sync_browser_session`）。
- 持久化内置浏览器窗口仅桌面端可用：每个任务使用独立、持久的 WebView Profile，目录为 `<app_data>/plugins/task-browser-profiles/<sha16>`（`<sha16>` 为任务 id 的 SHA-256 前 16 位 hex；macOS 使用 `data_store_identifier` 隔离）；窗口 label 为 `task-browser-<sha16>`，不加入 Tauri capabilities，页面没有任何宿主命令权限，导航仅允许 `http` / `https`，并复用任务自身 `proxySelection` 解析出的代理。Profile 是本地可丢弃状态，**不进入备份**；删除任务、清单移除任务或卸载插件（无论是否 `purgeData`）都会尽力清理 Profile（Windows 上带短重试）。Web/Docker 无头面板没有原生 WebView，改为在用户浏览器新标签页打开同一入口 URL（`urlField` 字段值 + `entryPath`，校验规则与桌面端一致，仅允许 `http`/`https`）完成手动登录/签到，再在面板弹窗中点击刷新执行 `check_status` 动作（未声明时回退 `runPluginTask`）更新余额与状态；跳转与刷新不依赖 `plugins_tasks_browser_*` 命令或 `plugin-tasks-browser-changed` 事件。
- 用户打开内置浏览器并登录后，直接关闭窗口会自动读取目标 host 的 Cookie、`cf_clearance`、页面 `User-Agent` 与声明的 `localStorageKeys`，然后以 `ctx.browserSession` 执行 `onCaptureAction`；也可以手动触发捕获模式 `status` / `checkin` / `cookie_only`（`cookie_only` 只同步 Cookie 并验证，不执行签到）。`plugins_tasks_browser_open` 支持可选的 `draftValues` 与 `captureMode`（`status` / `cookie_only`）：配置抽屉打开时会把未保存的表单草稿与 `cookie_only` 一并传入，窗口存活期间（重复打开会更新）直接关闭窗口的自动同步也使用这份草稿与模式，因此把 `authType` 临时切到 `cookie` 未保存也能正确写回 Cookie 与 `cookieUserId`。桌面端提供 5 个命令：`plugins_tasks_browser_open`、`plugins_tasks_browser_capture`、`plugins_tasks_browser_close`、`plugins_tasks_browser_clear`、`plugins_tasks_browser_status`；捕获完成/关闭/清除会 emit `plugin-tasks-browser-changed`（payload `{ taskId, open, captured, success?, message?, error? }`）。

`defaultSchedule` 只有两种形状：

```json
{ "kind": "cron", "expr": "0 9 * * *", "timezone": "Asia/Shanghai" }
{ "kind": "interval", "minutes": 30 }
```

- `cron` 的 `expr` 必须恰好是 5 段（分 时 日 月 周）；`timezone` 可选，非空时必须是合法 IANA 时区名（如 `Asia/Shanghai`，由 `chrono-tz` 解析并规范化为标准名）。调度、`nextRunAt` 与 `cron-preview` 预览都按该 IANA 时区真实计算；省略 `timezone` 时使用本机本地时区。非法 IANA 名称（如 `Mars/Phobos`）会被拒绝。
- `interval` 的 `minutes` 必须在 `1..=43200`（30 天）内，表示固定间隔。
- `nextRunAt` 由后端计算；修改 `schedule` 或重新启用后会重算。
- 任务字段 `jitterMinutes`（`0..=60`，默认 `0`）控制调度随机偏移：`> 0` 时每次定时触发在计划时间前后随机偏移 ±N 分钟（`0` 表示准点执行）。后端同时记录名义计划时间，提前触发后会在名义时间推进到下一周期，不会重复运行；手动运行与动作运行不受偏移影响。

#### 8.8.3 表单字段、动作与状态字段

同一套 `fields[]` / `actions[]` / `statusFields[]` 形状有三种声明来源，校验严格度不同：

| 来源 | 在哪里声明 | 校验方式 | 上限（fields / actions / statusFields / domains） |
| --- | --- | --- | --- |
| `.task.js` 脚本 | 头部 JSON 注释块（见 §8.8.9） | `validate_and_normalize_script` 严格校验：非法值直接报错（`group` / `variant` / `placement` / `cooldownSeconds` / `label` 等可归一字段除外） | 64 / 16 / 16 / 32 |
| 清单任务 | `package.json` 的 `aiToolbox.tasks[]` | `parse_task` 只做轻量归一化：超限报错；`fields` / `actions` / `statusFields` 仅清洗 `key` / `id` 与 `label`、`password` 强制 `secret=true`、`secret` 清 `defaultValue`、丢弃空键与重复键；**不校验** `type` / `options` / `when` / `variant` / `placement` / `attachToField` / `cooldownSeconds` | 64 / 16 / 16 / 64 |
| 动态任务 | 页面调用 `window.aiToolbox.tasks.register(spec)`（见 §8.8.7） | 注册输入**没有** `fields` / `actions` / `statusFields`；`name` / `description` 保存时 trim 截断（`name` 为空报错）；`domains` 还必须被插件 `aiToolbox.net.allowHosts` 覆盖且插件声明 `net:fetch`；每插件最多 32 条动态任务 | — / — / — / 受 `net.allowHosts` 限制 |

`fields[].type` 只接受 8 种值（脚本严格校验；清单任务不会拒绝未知 `type`，但界面按未知类型回退文本控件）：

| `type` | 说明 |
| --- | --- |
| `text` | 单行文本 |
| `password` | 密码；会强制 `secret=true`，并丢弃 `defaultValue` |
| `textarea` | 多行文本 |
| `number` | 数字；可用 `min` / `max` / `unit` |
| `switch` | 布尔开关 |
| `select` | 下拉单选；`options` 必填 |
| `segmented` | 分段单选；`options` 必填 |
| `multiselect` | 多选；`options` 必填 |

字段通用属性：`key`、`label`、`placeholder`、`description`、`required`、`secret`、`group`、`defaultValue`、`min`、`max`、`unit`、`options`、`when`。

脚本严格校验（`validate_and_normalize_script`）下的字段约束：

- `key` 必须以字母或 `_` 开头，只含字母、数字、`_`、`-`，最长 64；保留字 `__proto__` / `prototype` / `constructor` / `signal` 会被拒绝，重复 key 也拒绝；`label` trim 截断到 80 字符，为空回退 `key`。
- `group` 只认 `basic`（默认）与 `advanced`；其它值归一为 `basic`。`advanced` 在表单里默认折叠。
- `options` 是 `[{ "value": "...", "label": "..." }]`；`select` / `segmented` / `multiselect` 至少要有一项，`value` 非空且不重复，`label` 为空时回退 `value`。
- `when` 是单条件联动 `{ "key": "<另一个字段>", "equals": "<值>" }`，`key` 必须引用已声明字段。
- `secret` 字段的值只以 AES-256-GCM 密文落盘，视图只返回 `savedSecrets[key] = true`；`ctx.form` 里是解密后的明文。

`actions[]`（脚本严格校验；清单任务只做 `id` trim、`label` trim 截断到 60 且空回退 `id`、去空去重）：

| 字段 | 约束 |
| --- | --- |
| `id` / `label` | `id` 必填且唯一（标识符规则同字段 key）；`label` trim 截断到 60 字符，为空时回退 `id` |
| `variant` | `default` / `outline` / `destructive`；省略或未知值归一为 `outline` |
| `placement` | `footer`（默认）/ `inline`；其它值归一为 `footer` |
| `attachToField` | 仅 `placement = "inline"` 时生效，必须是已声明字段；未知字段会退回 `footer` |
| `confirm` | 可选二次确认文案 |
| `cooldownSeconds` | 可选防连点秒数，超过 3600 会截到 3600 |

`statusFields[]` 只声明状态摘要的键与展示名（`key` / `label`，最多 16 条）；脚本严格校验要求 `key` 为合法标识符且唯一、`label` trim 截断到 40 字符且空回退 `key`，清单任务只做 `key` trim、`label` 截断到 40 且空回退 `key`、去空去重。任务返回的 `status` / `statusPatch` 里同名键会显示在任务卡片上。

#### 8.8.4 runner 语义

| runner | 执行位置 | 何时启动 Bun |
| --- | --- | --- |
| `sandbox` | 宿主进程内的 QuickJS-NG 沙箱 | 不启动 |
| `event` | 插件页面（扩展 Tab 或 `magpie.page`） | 不启动 |
| `host` | Bun 宿主 | 任务到期或手动触发时按需启动 |

`sandbox`：

- 每次运行创建全新的运行时：32 MiB 内存、512 KiB 栈；超时 `1..=300` 秒，超时会中断 `while (true) {}`。脚本不能访问文件系统、环境变量或宿主进程。
- 脚本可导出 `onSchedule(ctx)` / `onAction(action, ctx)`，也可以只写顶层语句；`export function` / `export const` 等写法会被归一化后执行。
- `onAction(action, ctx)` 的第 1 个参数 `action` 是**动作 id 字符串**（不是对象）；`ctx.task.action` 也是同一个字符串。
- 网络只允许 `http` / `https`，同时受任务域名 allow-list 与 SSRF 守卫约束；重定向最多 5 跳且逐跳重新校验，响应正文 ≤ 2 MiB。

`event`：

- 任务到期时向插件页面派发 `plugin-task-trigger`。`tabId` 匹配该 Tab；`tabId = null` 时该插件的所有存活页面都能收到，但只有第一个回传的结果会完成本次运行。
- 页面未打开、没有订阅者或 `timeoutSecs` 内未回传时，本次运行记为 `skipped` 且 `level = "warning"`，不会卡住调度。
- 页面通过 `window.aiToolbox.tasks.onTrigger(fn)` 接收；注册前的触发会缓冲（最多 32 条，30 秒 TTL），握手/注册完成后按 `seq` 补发。
- 回调结束后 Bridge 自动把结果回传给宿主；页面不要手工调用底层完成接口。

`host`：

- Bun 宿主执行插件模块导出的 `tasks[id]`。允许两种导出形状：
  - `export const tasks = { <id>: async (ctx, runtime) => ... }`
  - `export const tasks = { <id>: { run: async (ctx, runtime) => ... } }`
- `id` 必须匹配 `^[a-z0-9][a-z0-9_-]{0,39}$`；不合法或不含 `run` 的条目会被忽略。
- 入参：`ctx = { form, task, notify }`，`task = { id, name, pluginId, trigger, triggerTime }`；`runtime = { abort, signal, directory, worktree }`。`runtime.abort` 与 `runtime.signal` 是同一个合并后的 `AbortSignal`（`AbortSignal.any([timeout, signal])`）：超时或用户停止（`plugin tasks stop <id>` / 页面 `window.aiToolbox.tasks.stop`）任一触发都会中止；被用户停止时宿主终止在途调用，调度器把本次运行记为 `cancelled`（`status: "cancelled"`、`success: false`、`error: "The task was stopped"`），不参与失败重试与失败告警；超时仍按超时错误记 `failed`。
- `ctx.notify.send(title, body, data?)`：与 `sandbox` 的 `ctx.notify.send` 签名一致，`async` 返回 `{ sent, channels, errors }`（任务实例被用户关闭通知时返回 `{ sent: false, channels: [], errors: [], reason: "disabled_by_user" }`，不发送）。需要插件声明 `tasks:notify`；每次调用经本机回环内部通道 `POST /v1/magpie/notify`（携带进程内 `X-AI-Toolbox-Host-Token`，并自动附带当前任务 `taskId`）发送到用户配置的桌面通知与启用渠道，遵守任务实例 `notifyAllowed` 开关；载荷校验 `title` ≤120 字符、`body` ≤2000 字符、二者不能同时为空、`data` 为对象且 ≤32 KiB，未声明权限、插件停用、载荷非法或宿主不可用时 Promise reject。
- 返回值可以是字符串（作为 `message`），或对象 `{ message?, level?, output?, status? }`；`status` 是字符串到字符串的摘要 map。
- 纯任务包可以只导出 `tasks`；但 Bridge 动态注册 `runner: "host"` 仍要求插件有 provider 或 `magpie.hooks` 入口。清单任务没有这个注册期检查，运行期若插件无法被 Bun 加载则记 `failed`。

#### 8.8.5 `sandbox` 的 `ctx` API

| 成员 | 签名 | 说明 |
| --- | --- | --- |
| `ctx.form` | `Record<string, unknown>` | 合并后的表单值：字段默认值 → 已保存 `values` → 解密后的 `secrets` → 本次草稿覆盖（自定义动作） |
| `ctx.task` | `{ id, name, pluginId, trigger, action, triggerTime }` | `id` 是数据库任务 UUID；`trigger` 为 `schedule` / `manual` / `action` / `preview`；`action` 只在动作运行时存在；`triggerTime` 是本地 ISO 时间 |
| `ctx.http.request(url, init?)` | `async` → `SandboxResponse` | `init = { method?, headers?, body? }`；方法限 `GET` / `POST` / `PUT` / `PATCH` / `DELETE` / `HEAD`；`body` 非字符串会 JSON.stringify |
| `ctx.http.get(url, init?)` | `async` → `SandboxResponse` | `GET` |
| `ctx.http.post(url, body, init?)` | `async` → `SandboxResponse` | `POST`；body 是对象且未显式给 `Content-Type` 时自动加 `application/json` |
| `ctx.http.put(url, body, init?)` | `async` → `SandboxResponse` | `PUT` |
| `ctx.http.patch(url, body, init?)` | `async` → `SandboxResponse` | `PATCH` |
| `ctx.http.delete(url, init?)` | `async` → `SandboxResponse` | `DELETE` |
| `ctx.http.getText(url, init?)` | `async` → `string` | `GET` 并返回 `body` |
| `ctx.http.getJson(url, init?)` | `async` → `unknown` | `GET` 并 `JSON.parse(body)` |
| `ctx.http.postJson(url, body, init?)` | `async` → `unknown` | `POST` JSON 并解析响应 JSON |
| `ctx.storage.get(key)` | `async` → `string \| null` | 读取本任务的加密 KV |
| `ctx.storage.set(key, value)` | `async` → `void` | 写入；非字符串会 JSON.stringify |
| `ctx.storage.delete(key)` | `async` → `void` | 删除键 |
| `ctx.storage.keys()` | `async` → `string[]` | 列出键 |
| `ctx.notify.send(title, body, data?)` | `async` → `{ sent, channels?, errors?, reason?, preview? }` | 发送通知；见 §8.8.6 |
| `ctx.channels.reportQuota(channelId, payload)` | `async` → `{ reported, preview, snapshot? }` | 仅当插件声明 `channels:quota:write` 时注入；为存在的自定义渠道保存本插件上报的额度快照（`source` 固定 `plugin` + 本插件 id，payload 规则同 §8.4.6）。必须是插件自有任务（`pluginId` 非空）；试跑/预览只校验 payload 并写日志，不落盘、返回 `preview: true`；payload ≤ 256 KiB |
| `ctx.captcha.solveTurnstile(options)` / `ctx.captcha.solveCfClearance(options)` | `async` → 结果对象 | 仅当任务声明 `tasks:captcha`（`.task.js` 为 `permissions.captcha: true`）时注入；使用用户全局「CF 自动求解」设置（多求解服务按优先级兜底），见 §8.8.6「CF 自动求解（`ctx.captcha`）」 |
| `ctx.browserSession` | 只读对象或 `null` | 仅通过内置浏览器捕获动作运行时注入，其他运行（定时、手动、普通动作、预览）为 `null`；形状 `{ cookie, cfClearance, userAgent, localStorage, captureMode }`（`cookie` 为目标 host 的 Cookie 请求头，`cfClearance` 可空，`localStorage` 只含声明键，`captureMode` 为 `status` / `checkin` / `cookie_only`）；对象及其 `localStorage` 被冻结且属性不可写，脚本只能读取 |
| `ctx.crypto.md5(value)` | `string` | MD5 十六进制 |
| `ctx.crypto.sha1(value)` | `string` | SHA-1 十六进制 |
| `ctx.crypto.sha256(value)` | `string` | SHA-256 十六进制 |
| `ctx.crypto.hmacSha256(key, message)` | `string` | HMAC-SHA256 十六进制 |
| `ctx.crypto.base64Encode(value)` | `string` | Base64 编码 |
| `ctx.crypto.base64Decode(value)` | `string` | Base64 解码；非法输入抛错 |
| `ctx.crypto.randomHex(length?)` | `string` | 随机十六进制；`length` 1–64，默认 16 |
| `ctx.crypto.solvePow(prefix, difficulty, options?)` | `{ nonce, attempts, hash }` | 同步原生 PoW 求解：使 `SHA-256(prefix + nonce [+ suffix])` 的前 `difficulty` 个 bit（MSB 优先）全为 0；`difficulty` 0–256；`options` 可选：`algorithm`（仅 `"sha256"`，也接受 `"sha-256"`，大小写不敏感）、`nonceFormat`（`"hex8"` 默认 8 位零填充小写十六进制 / `"decimal"` 十进制 / `"hex"` 不定长小写十六进制）、`suffix`（默认空串，拼接在 nonce 后）、`maxAttempts`（默认 50000000，支持 0 到 JS `Number.MAX_SAFE_INTEGER`（2^53-1）的非负整数，超出报错；`0` 表示不限次数，仅受任务 `timeoutSecs` 与停止信号 `abort` 兜底；`hex8` 仍受 32 位 nonce 空间约束）；返回 `nonce`、`attempts`（实际尝试次数，从 1 开始）与 `hash`（SHA-256 十六进制）；任务停止/超时中断、次数耗尽或参数非法时抛错 |
| `ctx.sleep(ms)` | `async` → `void` | 单次最多 30 秒；任务被停止时立即抛错 |
| `ctx.log(...args)` | `void` | 追加一行 `[log] ...` 到运行输出；参数非字符串会安全序列化 |
| `console.log/info/warn/error(...args)` | `void` | 与 `ctx.log` 同一输出缓冲 |
| `fetch(url, init?)` / `sleep(ms)` | 全局函数 | 分别等价于 `ctx.http.request` / `ctx.sleep` |

`sandbox` 网络与存储边界：

- `ctx.task.trigger` 为 `preview` 表示脚本试跑：不写任务实例、不真实外发通知，但 `ctx.http` 仍按脚本 `permissions.domains` 与 SSRF 守卫**真实发起请求**；需要纯干跑时在脚本里判断 `ctx.task.trigger === "preview"` 并跳过网络调用。CLI/接口试跑可用 `sourceTaskId`（CLI `--source-task-id`）复用已有任务的保存值与解密密钥：合并顺序为字段默认值 → 源任务 `values` → 源任务解密后的 `secrets` → 本次显式 `values`，显式 `null`/空串不会清空从源任务继承的 secret 字段；解密值只存在于后端内存，不返回、不写日志。
- URL 只允许 `http` / `https`，不能带 userinfo；目标 host 必须命中任务的域名 allow-list。`*` 通配仍会先经过 SSRF 守卫，环回、私网、链路本地、未指定与组播地址一律拒绝。
- 单任务代理与代理模式：每个任务可保存 `proxySelection`（`inherit` / `system` / `direct` / `profile`），覆盖全局应用代理与插件 `followAppProxy` 设置；`inherit` 在插件 `followAppProxy=false` 时直连，否则跟随全局应用代理（全局模式为 `system` / `direct` 时不沿用残留的 `proxy_url`）；`profile` 指向「设置 → 网络代理」中的代理池 profile，所选 profile 被停用或删除时该次运行失败而不是静默降级直连。`ctx.http` 按解析后的模式构造客户端：`direct` 强制不走任何代理（忽略残留 `proxy_url`）；`custom` 经指定代理转发（`host:port` 无协议时补 `http://`，启动时把 `socks5://` 规范为 `socks5h://`，由代理端远程解析目标域名），代理与客户端构建错误经 `without_url()` 脱敏；`system` 沿用系统/环境代理，绝不消费 `settings.proxy_url`，且仍执行本机 DNS 公网预检（系统代理可能命中 `NO_PROXY` / `ProxyOverride` 或按协议回退直连，保守起见不跳过）。**仅 `custom` 模式（显式代理 URL）跳过本机 DNS 公网预检**，目标域名交由代理端解析；代理服务器本身可以是局域网或环回地址（如 `http://192.168.1.5:7890`）；但每一跳 URL 仍完整执行静态 SSRF 守卫（协议、userinfo、域名 allow-list、字面量内网/回环 IP 与 `localhost` 一律拒绝，FQDN 末尾的点会被归一后同样拦截，如 `localhost.` / `foo.localhost.` / `printer.local.`）。`direct` / `system` 或未经代理的请求仍先做本机 DNS 预检，解析地址必须全部为公网。
- 预览/试跑未提供 `sourceTaskId` 时沿用全局应用代理（同样受插件 `followAppProxy` 约束）；提供 `sourceTaskId` 时复现源任务的 `proxySelection`（与正式运行同一套解析规则）。读取或解析代理设置失败时预览降级为直连并记日志。
- 请求头里的 `host`、`connection`、`content-length`、`transfer-encoding`、`proxy-authorization`、`te`、`trailer`、`upgrade` 会被丢弃；请求体与响应体各最多 2 MiB；单次请求超时取任务超时并 clamp 到 1–60 秒。
- `303` 与非 `GET`/`HEAD` 的 `301`/`302` 会改为 `GET` 并丢弃请求体；每一跳都重新做协议、allow-list 与 SSRF 校验。
- `ctx.storage` 的 key 必须 1–128 字符；单任务最多 256 个键、总大小 256 KiB；底层文件是 AES-256-GCM 密文。只有本次运行确实写入/删除过（`storageDirty`）才在运行结束后落盘。
- `ctx.log` / `console.*` 的每一行都会经过共享 `redact_secrets` 脱敏，总输出上限 64 KiB；**它只能兜底常见凭据形态，不能替代你避免打印 `ctx.form` 里的自定义 secret**。
- `ctx.channels` 只在插件声明 `channels:quota:write` 时注入（未声明时 `ctx.channels` 为 `undefined`）。`reportQuota` 只接受插件自有任务（脚本/无插件任务会报错），目标渠道不存在会失败；试跑预览返回 `{ reported: true, preview: true }` 且不写缓存文件。

#### 8.8.6 返回值、状态与通知

`sandbox` 的 `onSchedule` / `onAction` 可以返回：

```ts
{
  message?: string;
  level?: "success" | "info" | "warning" | "error";
  status?: Record<string, unknown>;      // 推荐
  statusPatch?: Record<string, unknown>; // 兼容别名
  qrText?: string;
  qrSvg?: string;                        // 预留字段，当前 sandbox 不消费
  imageDataUrl?: string;
  patchForm?: Record<string, unknown>;
}
```

- 返回字符串等价于 `{ message: string }`；返回 `undefined` 表示成功但没有消息。
- `status` 与 `statusPatch` 都是状态摘要 map，键值会写入 `statusSummary`；两者同时存在时同名键以 `status` 为准。最多 32 项，值转成字符串（`null` 丢弃），每个值截到 200 字符。
- `message` 截到 1000 字符；`level` 只接受上表四个值，未知值忽略。
- `qrText` 最长 4096 字符；`imageDataUrl` 只接受 `data:image/png|jpeg|webp|gif;base64,` 且不超过 2 MiB；`patchForm` 最多 32 项，会在运行结束后写回实例表单值：普通字段写入 `values`，而脚本/清单声明为密钥的字段（`secret: true` 或 `type: "password"`）会先自动加密合并进任务 `secretsEnc` 并从 IPC 响应中剥离，绝不把明文密钥回传给 UI/Control API。
- `qrSvg` 存在于 `TaskExecutionOutcome` DTO 中，但当前 sandbox 返回值不读取它；需要展示二维码时返回 `qrText`，桌面端会在本地生成 SVG（不向外部服务发送）。

`event` 的 `onTrigger` 返回值：

- 字符串 → `{ success: true, status: "success", message: <string> }`。
- 对象 → 作为部分 `TaskExecutionOutcome`；Bridge 会补 `success: true` 与 `status: "success"`（除非你显式给了合法 `status`）。可返回 `message`、`level`、`status`、`statusPatch`、`qrText`、`qrSvg`、`imageDataUrl`、`patchForm`、`output`。
- 抛错 / Promise reject → `{ success: false, status: "failed", error: <message> }`；不会误记成功。
- 宿主收到后会把 `status` 限定在 `success` / `failed` / `cancelled` / `skipped`，`level` 限定在 `success` / `info` / `warning` / `error`。

通知：

- 需要在 `aiToolbox.permissions`（或 `magpie.permissions`）声明 `tasks:notify`，并在任务设置里打开「允许通知」（`notifyAllowed`）。`script` 任务还要求脚本头部 `permissions.notify = true`。
- 没有权限时 `ctx.notify.send` 抛错；用户关闭通知时 `sandbox` 返回 `{ sent: false, reason: "disabled_by_user" }` 并在输出里记一行 warn，`host` 任务返回 `{ sent: false, channels: [], errors: [], reason: "disabled_by_user" }`。
- 预览/试跑时 `ctx.notify.send` 只写一行 `Preview notification: [title] body` 到运行输出，返回 `{ sent: true, preview: true }`，**不请求任何外部通知渠道**；但脚本里的 `ctx.http` 仍会真实发请求（见 §8.8.5）。`host` 任务没有预览模式。
- 真正发送时返回 `{ sent: boolean, channels: string[], errors: string[] }`；`title` 最多 120 字符，`body` 最多 2000 字符，二者不能同时为空，`data` 为 JSON 对象且 ≤32 KiB。通知渠道在「插件中心 → 定时任务 → 通知渠道」或 CLI `aitoolbox plugin tasks notify get|set|test` 配置：桌面系统通知、企业微信、钉钉（可选加签）、自定义 Webhook（自定义 Headers）、Telegram、Bark；密钥与请求头经 AES-256-GCM 加密存储。
- 统一通知通道：除沙箱任务外，`host` 任务的 `ctx.notify.send`、Provider 插件的 `input.magpie.notify(title, body, data?)`（§3.6）与页面 `window.aiToolbox.notify.send(title, body, data?)`（§8.4.8）都复用 `tasks:notify` 权限与同一套用户通知设置，并共享相同的载荷校验与 `{ sent, channels, errors }` 返回结构；`host` 任务遵守任务实例 `notifyAllowed`，页面与 Provider 通道不读取任务实例开关。CLI 可用 `aitoolbox plugin tasks notify send --title <text> [--body <text>] [--body-stdin] [--json-body <path|->]`（L1 `plugin.task_notify.send`，`POST /v1/plugins/tasks/notify/send`）直接发送一条自定义通知。
- 企业微信与钉钉渠道支持单渠道 `messageFormat`：`markdown`（默认，发送 `{"msgtype":"markdown",...}`，内容为 `### <title>\n<body>`）或 `text`（发送 `{"msgtype":"text","text":{"content":"<title>\n<body>"}}`）。`stripMarkdown`（默认 `true`）只在 `text` 格式生效：开启时自动清理 Markdown 块标记（代码围栏、分隔线、引用、标题、列表转 `•`）、`<font>` 标签、链接/图片、强调/反引号并折叠空行；关闭时原样发送文本。其它渠道使用各自固定格式（Webhook JSON 的 `title` / `body` / `event` / `timestamp` / `source` / `data`，Telegram 的 `【title】\nbody`，Bark 的 `title` / `body` / `group` / `sound`）。

CF 自动求解（`ctx.captcha`）：

- 全局配置：定时任务页工具栏「CF 自动求解」按钮（弹窗）、CLI `aitoolbox plugin tasks captcha get|set|test` 与 `aitoolbox plugin tasks captcha service add|update|delete|reorder`，或 Control API `GET|PUT /v1/plugins/tasks/captcha`、`POST /v1/plugins/tasks/captcha/test`、`POST /v1/plugins/tasks/captcha/services`、`PATCH|DELETE /v1/plugins/tasks/captcha/services/:id`、`PUT /v1/plugins/tasks/captcha/services/reorder`。设置视图为 `{ enabled, proxySelection, services }`：`enabled` 是全局总开关，`proxySelection` 是本机连接求解服务 URL 的连接代理（JSON `{ mode, proxyId? }`，支持 `inherit` / `system` / `direct` / `profile`：`inherit` 跟随插件 `followAppProxy` 开关与应用全局代理，`system` 使用系统/环境代理，`direct` 直连，`profile` 使用所选代理 profile；所选 profile 必须存在且已启用，HTTP/HTTPS/SOCKS5 均可；该代理只承载本机到求解服务 URL 的请求，不覆盖任务自身出口代理，也不作为模板 `{{proxy}}` 变量；视图只返回 `mode` / `proxyId`，绝不返回代理 URL 或凭据），`services` 是按优先级排列的求解服务列表（`#1` 最先尝试，最多 20 个；全局 `enabled` 时必须至少一个服务启用；删除最后一个启用服务在授权前被拒绝）。每个服务字段：`id`（省略时自动生成）、`name`、`preset`（`flaresolverr` 自部署 / `custom` 自定义，默认 `custom`）、`enabled`、`baseUrl`（无空白 `http(s)://`，保存时去除末尾 `/`）、`apiKey`（AES-256-GCM 加密保存，视图只返回 `hasApiKey`，写请求可用 `clearApiKey: true` 清除，空串保留旧值）、`timeoutSecs`（`10..=180`，默认 60）、`turnstile`（`{ enabled, submit, poll, parse }`）、`cfClearance`（同结构）、`probe`（`{ enabled, request, parse }`）。三个能力（Turnstile / cf_clearance / probe）按服务独立开关；启用的服务至少需启用 Turnstile 或 cf_clearance，若启用且模板引用 `{{apiKey}}` 则必须已配置密钥。模板与自定义头部在响应中经 `redacted` 脱敏，但纯 `{{apiKey}}` 占位符保留，绝不返回明文密钥；审批摘要（save / test / service_add / service_update）只展示所有有效目标 origin（`scheme://host[:port]`，来自 baseUrl 与启用动作 submit/poll 及启用 probe 模板 URL，规范化去重，不含路径、查询、userinfo、代理或密钥）。
- 内置预设：
  - `flaresolverr`（自部署 FlareSolverr，默认 `http://127.0.0.1:8191`）：`POST {{baseUrl}}/v1`（`cmd: request.get`，`maxTimeout` 使用 `{{timeoutMs}}`，代理使用 `{{proxyOrigin}}` / `{{proxyUsername}}` / `{{proxyPassword}}`），仅启用 cf_clearance，探测 `GET {{baseUrl}}/health`，无需 API key；成功标志为 `$.status == "ok"`，cookie 从 `$.solution.cookies[?@.name=='cf_clearance']` 解析。
  - `custom`（自定义模板）：默认启用 Turnstile、关闭 cf_clearance 与 probe，无鉴权头，可自由修改请求模板、JSONPath 与各能力开关；第三方云端求解服务可通过 `custom` 预设自定义请求模板、鉴权头与 JSONPath 解析规则。
- 多服务优先级与能力：每次求解按 `services` 顺序选择第一个 `enabled` 且启用对应能力（`solveTurnstile` → `turnstile.enabled`、`solveCfClearance` → `cfClearance.enabled`）的服务；该服务失败（网络、超时、上游错误码、解析失败等）时继续尝试下一个符合条件的服务，全部失败才向脚本抛出聚合错误。`captcha test` 测试时按服务 `probe`：自定义模板默认请求 `{{baseUrl}}/balance` 并解析余额，FlareSolverr 查 `{{baseUrl}}/health`；连接测试使用合并后生效的 CF 连接代理（`proxySelection`）发起探测请求，不注入模板 `proxy_url`（`{{proxy}}` 为空）；若 probe 未启用或仅做模板/JSONPath 语法校验，响应带 `probeSkipped: true` 且不发探测请求。启用全局开关且至少一个服务启用才可调用；预览/试跑仍拒绝且不触网。
- 请求模板与变量：`submit` / `poll.request` / `probe.request` 支持 `method`、`url`、`headers`、`query`、`bodyType`（`none` / `json` / `form` / `raw`）与 `body` 字符串。可用变量：`{{baseUrl}}`、`{{apiKey}}`、`{{timeout}}`（秒）、`{{timeoutMs}}`（毫秒）、`{{proxy}}`（完整代理 URL）、`{{proxyOrigin}}`、`{{proxyProtocol}}`、`{{proxyHost}}`、`{{proxyPort}}`、`{{proxyUsername}}`、`{{proxyPassword}}`、`{{url}}`、`{{sitekey}}`、`{{action}}`、`{{cdata}}`、`{{taskId}}`。其中 `{{proxy}}` 与 `proxy*` 变量来自任务自身解析出的 HTTP/HTTPS 出口代理（`direct` / `system` / SOCKS5 为空）；全局 CF `proxySelection` 只是本机连接求解服务 URL 的连接代理，不参与模板变量。数值变量写入 JSON body 时按 JSON number 渲染；可选变量为空时，包含它的 JSON 对象键整键裁剪（若裁剪后对象为空则继续裁剪空对象），避免向上游发送空字符串或空对象。JSONPath 解析配置（`parse`）：`taskIdPaths`、`statusPaths`、`successStatusValues`、`failureStatusValues`、`errorFlagPaths`、`successFlagPaths` / `successFlagValues`、`errorCodePaths`、`errorMessagePaths`、`tokenPaths`、`userAgentPaths`、`cookieValuePaths` / `cookieNamePaths` / `cookieDomainPaths` / `cookiePathPaths` / `cookieHttpOnlyPaths` / `cookieSecurePaths`、`proxyPaths`；probe 解析用 `probe.parse` 的状态/余额路径，非法模板或 JSONPath 在保存或 `captcha test` 校验失败返回 400。
- 权限与注入：插件需在 `aiToolbox.permissions` / `magpie.permissions` 声明 `tasks:captcha`；`.task.js` 脚本在头部写 `permissions.captcha: true`（等价展开 `tasks:captcha`）：头部在导入/保存脚本时解析并写入脚本记录，运行时使用已保存记录的权限（不会重读脚本头部），修改权限后需在界面重新保存/导入脚本；清单/动态任务使用已安装插件清单声明的权限。未声明权限时 `ctx.captcha` 为 `undefined`；插件停用、全局「CF 自动求解」未启用或没有可用服务/密钥时调用抛错。宿主用全局设置与加密保存的 API 令牌发起请求，密钥不暴露给脚本。
- `await ctx.captcha.solveTurnstile({ url, sitekey, action?, cdata? })`：`url` 是需要过验证的站点页面 URL（如 `https://站点/login`），`sitekey` 是 Turnstile site key，`action` / `cdata` 可选。返回 `{ token, userAgent, cfClearance }`（`userAgent` 可能为 `null`；组合模式下 `cfClearance` 为 `{ cookie, name, value, domain, path, httpOnly, secure }` 或 `null`）。`token` 一次性、约 300 秒有效，需作为查询参数或表单字段传给目标站点（如 New API 的 `?turnstile=<token>`）。不同服务计费按其实际实现（具体扣费次数取决于所选服务的计费规则与启用的动作）。
- `await ctx.captcha.solveCfClearance({ url })`：返回 `{ cookie, name, value, domain, path, httpOnly, secure, userAgent, proxy }`，`cookie` 形如 `cf_clearance=...`。**`cf_clearance` 绑定解题出口 IP 与 User-Agent**，必须经同一出口 IP（代理）并用返回的 `userAgent` 请求目标站点，否则 403；要在自己环境复用该 cookie，需要在声明 `tasks:captcha` 的沙箱任务自身选择 HTTP/HTTPS 出口代理（任务 `proxySelection`：`inherit` / `system` / `direct` / `profile`），求解模板中的拆分代理变量（`proxyProtocol` / `proxyHost` / `proxyPort` / `proxyUsername` / `proxyPassword` / `proxyOrigin`）与 `{{proxy}}` 均从该任务自身解析出的 HTTP/HTTPS 代理取值（`direct` / `system` / SOCKS5 不传模板代理）。全局「CF 自动求解」的 `proxySelection` 只是本机连接求解服务 URL 的连接代理（`inherit` / `system` / `direct` / `profile`，支持 HTTP/HTTPS/SOCKS5），不改变任务出口；若所选 CF 连接代理 profile 在运行前被停用或删除，声明 `tasks:captcha` 且 CF 自动求解已启用的任务会以配置错误失败而不会静默直连，未声明该权限或 CF 未启用的任务不受影响。
- 任务出口与模板代理：沙箱任务自身的 `proxySelection`（经 `resolve_task_proxy` 解析）始终决定任务出口，全局「CF 自动求解」的 `proxySelection` 绝不覆盖它。只有任务声明 `tasks:captcha` 且 CF 自动求解已启用时，求解模板的 `{{proxy}}` 等变量才从任务自身解析出的 HTTP/HTTPS 代理取值（`direct` / `system` / SOCKS5 不传模板代理）；全局 CF `proxySelection` 仅用于本机连接求解服务 URL。
- 错误与预览：错误消息包含求解服务的错误码（如通用标准 `ERROR_KEY_DOES_NOT_EXIST`、`ERROR_ZERO_BALANCE`、`ERROR_PROXY_REQUIRED`、`ERROR_CAPTCHA_UNSOLVABLE`、`ERROR_TIMEOUT` 或服务自定义 `errorCodePaths`），多服务全部失败时错误聚合各服务原因，脚本用 `try/catch` 读取 `error.message`。`scripts preview` 与试跑处于预览模式，调用会被拒绝并提示保存后手动运行，不访问外部服务、不消耗额度；任务被停止时等待中的求解立即中断。运行日志与响应不包含 API key、token 或 cookie 值（token 仅返回给脚本给目标站点使用）；日志只记录求解完成的通用行。

失败重试与宿主级失败告警：

- 任务字段 `maxRetries`（`0..=5`，默认 `0`）、`retryDelayMinutes`（`1..=180`，默认 `10`）与只读计数 `consecutiveFailures` 控制失败重试。只有定时触发（`trigger = "schedule"`）的失败运行参与自动重试：失败后 `consecutiveFailures` 加 1；若任务启用、`maxRetries > 0` 且 `retryAttempts < maxRetries`，则 `retryAttempts` 加 1 并把 `nextRunAt` 设为当前时间 + `retryDelayMinutes` 分钟；否则重置 `retryAttempts` 并按正常排期计算下一次运行。成功运行会把 `consecutiveFailures` 与 `retryAttempts` 清零；手动运行、动作运行、`skipped` / `cancelled` 不参与重试，也不会推迟未来的定时排期；修改 `schedule` 或禁用任务会重置 `retryAttempts`。
- `notifyOnFailure`（默认 `true`）控制宿主级失败自动告警：当一次定时运行失败、不再重试（重试耗尽或未配置重试），且任务 `notifyAllowed` 与 `notifyOnFailure` 都为 `true` 时，宿主向桌面通知与所有启用的通知渠道发送告警。告警标题为 `Scheduled task failed: <任务名>`，正文包含脱敏并截到 300 字符的错误详情、耗时、`Consecutive failures: <N>`，若 `maxRetries > 0` 还会注明 `All <N> retries were exhausted.`；附加数据含 `taskId` / `taskName` / `status` / `consecutiveFailures` / `maxRetries` / `retryAttempt` / `durationMs`。告警发送失败只记日志，不改变任务结果。
- 调度随机偏移：`jitterMinutes`（`0..=60`，默认 `0`）让每次定时触发在计划时间前后随机偏移 ±N 分钟（如 `10` 表示 ±10 分钟），用于分散整点集中执行；`0` 表示准点执行。后端同时记录名义计划时间，提前触发后会在名义时间推进到下一周期，不会重复运行；重试延迟与手动/动作运行不加偏移。

#### 8.8.7 任务 Bridge（`window.aiToolbox.tasks`）

插件页面（扩展 Tab 与 `magpie.page` 页面）可以在运行时管理自己的动态任务。每次调用都由 Rust 重新读取插件记录，校验插件已启用、拥有对应权限，并确认目标任务的 `pluginId` 就是调用方；跨插件的任务 id 一律按不存在处理。

| 方法 | 权限 | 说明 |
| --- | --- | --- |
| `list()` | `tasks:read` | 返回本插件的 `ScheduledTaskView[]`；运行中的任务 `lastStatus = "running"` |
| `get(taskId)` | `tasks:read` | 返回单个任务；不属于本插件时返回 `null` |
| `getRuns(taskId, { limit? })` | `tasks:read` | 最近运行记录，默认 30 条；服务端上限 200，磁盘实际只保留最近 50 条 |
| `register(spec)` | `tasks:manage` | 创建一个动态任务并返回 `ScheduledTaskView` |
| `update(taskId, patch)` | `tasks:manage` | 修改 `name` / `description` / `schedule` / `timeoutSecs` / `enabled` / `notifyAllowed` / `notifyOnFailure` / `maxRetries` / `retryDelayMinutes` / `jitterMinutes` / `domains` / `values` / `secrets` / `clearSecrets` |
| `unregister(taskId)` | `tasks:manage` | 只允许删除 `source = "dynamic"` 的任务；先停止运行中的实例 |
| `runNow(taskId)` | `tasks:manage` | 立即运行一次，返回 `{ outcome, task }`；`event` 任务会等待页面回传或超时；页面侧调用超时 330 秒 |
| `stop(taskId)` | `tasks:manage` | 停止运行中的任务；空闲任务同样成功 |
| `onTrigger(fn)` | — | 接收 `event` runner 的 `taskTrigger`；注册前的触发会缓冲（最多 32 条，30 秒 TTL） |
| `onStatusChange(fn)` | — | 接收本插件任务的 `taskStatusChange` |

`register(spec)` 的字段：

| 字段 | 约束 |
| --- | --- |
| `name` | 必填；trim 后 1–100 字符 |
| `description` | 可选，最多 2000 字符 |
| `runner` | `sandbox` / `host` / `event`，默认 `event` |
| `entry` | `sandbox` 必填；必须是插件包内 `.js` / `.mjs`，≤ 256 KiB，不能逃出包根 |
| `tabId` | `event` 可选；扩展 Tab 中缺省为当前 Tab，普通页面中缺省为当前页面 id；都没有时发给该插件任一已打开页面 |
| `schedule` | 默认 `{ "kind": "cron", "expr": "0 9 * * *" }`；形状同 §8.8.2 |
| `timeoutSecs` | 默认 60，clamp 到 `1..=300` |
| `enabled` | 默认 `true` |
| `notifyAllowed` | 省略时等于「插件是否声明 `tasks:notify`」；显式 `true` 但没权限会被拒绝 |
| `domains` | 只能收窄插件的 `aiToolbox.net.allowHosts`；非空时必须同时声明 `net:fetch` |
| `values` / `secrets` | 表单值与明文密钥；密钥会被移到加密存储 |
| `pluginTaskId` | 可选；缺省由宿主生成 UUID；显式值必须匹配 `^[a-z0-9][a-z0-9_-]{0,39}$` |

动态任务的边界：

- `sandbox` 的 `entry` 必须通过包内路径校验（存在、`.js` / `.mjs`、≤ 256 KiB、拒绝绝对路径 / `..` / symlink 逃逸）。
- `host` 要求插件本身有 provider 或 `magpie.hooks` 入口；清单任务可以只导出 `tasks`。
- `domains` 只能收窄、不能扩大插件的 `aiToolbox.net.allowHosts`：未声明 `net:fetch` 或任一条不在插件允许列表内都直接拒绝；`*.example.com` 不能从精确主机 `example.com` 扩大出来，`*` 同样不能凭空扩大。
- 同一插件最多 32 条动态任务；清单任务（`aiToolbox.tasks`）不计入这个上限，也不能通过 `unregister` 删除。
- 本地目录插件的 `id` 是安装目录的绝对路径（Windows 形如 `C:\Users\me\my-plugin`）。打开插件页时用 `/workbench/${encodeURIComponent(pluginId)}/${encodeURIComponent(tabId)}`；不要把未编码的 Windows 路径手工拼进 URL。

`runNow` 的 `outcome` 与定时运行使用同一份 `TaskExecutionOutcome`；返回 `outcome.success = false` 不是 Bridge 调用失败，而是任务本身失败/跳过。需要判断「调用是否成功」时看 Promise 是否 reject。

`onTrigger` 收到的事件 payload：

```json
{
  "runId": "8f...",
  "seq": 12,
  "pluginId": "my-extension",
  "taskId": "3a...",
  "pluginTaskId": "refresh",
  "tabId": "board",
  "trigger": "schedule",
  "actionId": null,
  "params": { "account": "alice" }
}
```

- `taskId` 是数据库 UUID；`pluginTaskId` 是清单/动态任务的逻辑 id（脚本任务为 `null`）。
- `params` 是本次运行的合并表单值（含解密后的密钥）；不要把它写进日志或持久化到非加密位置。
- `trigger` 为 `schedule` / `manual` / `action` / `preview`；`actionId` 只在自定义动作运行时有值。

`onStatusChange` 收到的事件 payload：

```json
{ "pluginId": "my-extension", "taskId": "3a...", "status": "success", "change": "run", "error": null }
```

- `change` 常见值：`registered` / `saved` / `patched` / `deleted` / `duplicated` / `run` / `stop` / `runs-cleared` / `unregistered` / `notify-settings`。
- `status` 可能是 `running` / `success` / `failed` / `skipped` / `cancelled`；`error` 只在宿主启动运行失败等场景出现，通常为 `null`。
- 状态事件只在页面存活且已注册 `onStatusChange` 时送达，不做补发；需要最终状态时用 `get(taskId)` 或 `getRuns(taskId)` 兜底。

底层 `completeEvent`（Bridge 内部方法 `extension.tasks.completeEvent`）同样要求 `tasks:read`，仅作为扩展页面的兜底通道；`onTrigger` 会自动调用它，普通插件不要直接调用。

```js
await aiToolbox.ready;

if (!(await aiToolbox.tasks.list()).length) {
  await aiToolbox.tasks.register({
    name: "Refresh board",
    runner: "event",
    schedule: { kind: "cron", expr: "*/30 * * * *" },
  });
}

aiToolbox.tasks.onTrigger(async ({ taskId, params }) => {
  const data = await loadBoard(params);
  return { message: `loaded ${data.length} rows`, statusPatch: { rows: String(data.length) } };
});

aiToolbox.tasks.onStatusChange(({ taskId, status, change }) => {
  console.log(taskId, status, change);
});
```

#### 8.8.8 数据形状

`ScheduledTaskView`（`list` / `get` / `save` / `patch` / `run` 返回）：

| 字段 | 说明 |
| --- | --- |
| `id` | 数据库任务 UUID；所有 CLI / Bridge 操作使用它 |
| `source` | `script` / `manifest` / `dynamic` |
| `runner` | `sandbox` / `host` / `event` |
| `pluginId` / `pluginTaskId` / `scriptId` | 归属；脚本任务没有 `pluginId` / `pluginTaskId`，清单/动态任务没有 `scriptId` |
| `entry` / `tabId` | sandbox 入口脚本；event 目标 Tab |
| `name` / `description` | 展示文案 |
| `schedule` / `timeoutSecs` / `enabled` / `notifyAllowed` | 运行配置；`schedule.timezone` 为可选 IANA 时区名 |
| `jitterMinutes` | 调度随机偏移分钟数（`0..=60`，默认 `0`）：`> 0` 时每次定时触发在计划时间前后随机偏移 ±N 分钟，`0` 表示准点执行；后端记录名义计划时间防止提前触发后重复运行 |
| `proxySelection` | 任务级代理选择，始终存在：`{ "mode": "inherit" }`（继承全局应用代理，受插件 `followAppProxy` 约束）或 `{ "mode": "system" \| "direct" }` / `{ "mode": "profile", "proxyId": "..." }`；`inherit` 保存时归一为未设置（零迁移字段，`#[serde(default)]`） |
| `notifyOnFailure` / `maxRetries` / `retryDelayMinutes` / `consecutiveFailures` | 失败告警开关（默认 `true`）、自动重试次数（`0..=5`，默认 `0`）、重试延迟分钟（`1..=180`，默认 `10`）与连续失败计数 |
| `domains` | 当前任务允许的网络域名 |
| `values` / `savedSecrets` | 非密钥表单值；密钥只返回键存在标记 `{ "<key>": true }` |
| `statusSummary` | `status` / `statusPatch` 累积的状态摘要 |
| `lastRunAt` / `nextRunAt` / `lastStatus` / `lastDurationMs` / `lastMessage` / `lastError` | 最近运行与下一次运行信息 |
| `createdAt` / `updatedAt` | 毫秒时间戳 |

`TaskExecutionOutcome`（运行结果）：

| 字段 | 说明 |
| --- | --- |
| `success` | 布尔；`status = "success"` 时为 `true` |
| `status` | `success` / `failed` / `cancelled` / `skipped` |
| `durationMs` | 运行耗时 |
| `output` | `ctx.log` / `console` 的运行输出，已脱敏并截断 |
| `error` / `message` / `level` | 错误、消息与级别 |
| `qrText` / `qrSvg` / `imageDataUrl` | 二维码/图片附加结果；`qrSvg` 目前是 DTO 预留字段 |
| `statusPatch` / `patchForm` | 状态摘要补丁与表单回写 |

`storageDirty` / `newStorage` 是内部字段，不会序列化到运行或动作响应；任务存储由宿主在运行结束后自行落盘。

`TaskRunRecord`（运行记录）：

| 字段 | 说明 |
| --- | --- |
| `id` / `taskId` | 运行 id 与任务 UUID |
| `trigger` | `schedule` / `manual` / `action` |
| `actionId` | 动作运行的 action id；其它为 `null` |
| `startedAt` / `finishedAt` / `durationMs` | 时间信息（毫秒） |
| `status` | `success` / `failed` / `cancelled` / `skipped` |
| `level` / `message` / `error` / `output` | 与 `TaskExecutionOutcome` 对应；`output` 已脱敏并按 64 KiB 截断 |

每个任务只保留最近 50 条运行记录。

#### 8.8.9 单文件定时任务脚本（`.task.js` 与内置编辑器）

除在插件 `package.json` 中声明 `aiToolbox.tasks` 外，用户也可在「插件中心 → 定时任务 → 编写脚本任务 / 导入 `.task.js`」直接创建或导入单文件脚本任务，或通过 CLI `aitoolbox plugin tasks scripts list|get|import|parse|save|export|patch|delete|preview` 管理（命令参数见 `references/control-cli.md` §2.2）。

文件形状：

```js
/* @ai-toolbox-task-plugin
{
  "id": "demo-checkin",
  "name": "Demo check-in",
  "version": "0.1.0",
  "defaultSchedule": { "kind": "cron", "expr": "0 9 * * *" },
  "defaultTimeoutSecs": 60,
  "permissions": { "domains": ["api.example.com"], "notify": true, "captcha": true },
  "fields": [],
  "actions": [],
  "statusFields": []
}
*/

export async function onSchedule(ctx) {
  return { message: "ok" };
}
```

- 头部标记同时接受 `@ai-toolbox-task-plugin` 与 `@agent2api-task-plugin`，导出时统一写前者。
- 头部必须是文件中的 `/* ... */` 块；JSON 字符串里出现 `*/`（例如 `*/15 * * * *`）时解析器会继续尝试后续 `*/`，直到 JSON 解析成功，所以不必手工转义 cron。
- 头部字段：`id`（slug）、`name`（必需）、`version`（默认 `0.1.0`）、`description`、`icon`、`defaultSchedule`、`defaultTimeoutSecs`、`permissions.domains`、`permissions.notify`、`permissions.captcha`（布尔，默认 `false`；等价于插件级 `tasks:captcha`）、`fields`、`actions`、`statusFields`、`browserCapture`（可选；形状与校验同 §8.8.2，导出时原样写出）。
- 头部校验与限额（`validate_and_normalize_script`）：`id` 转小写后必须匹配 `^[a-z][a-z0-9-]{0,63}$`（小写字母开头，只含小写字母、数字、`-`，1–64 字符；清单任务 id 则允许数字开头与 `_`，上限 40）；`name` trim 截断到 100 字符且不能为空；`description` ≤ 2000；`version` ≤ 40（空回退 `0.1.0`）；`defaultSchedule` 需通过 `normalize_schedule`；`defaultTimeoutSecs` 必须在 `1..=300`，越界直接报错（清单任务的 `timeoutSecs` 则是 `0 → 60` 后 clamp 到 `1..=300`）；脚本正文 ≤ 256 KiB；`permissions.domains` ≤ 32 条（`aiToolbox.tasks` 清单任务为 64 条），每条经 `normalize_domain`（转小写、去 `http(s)://`、路径与端口，支持 `*` 与 `*.example.com`）并去重；`fields` ≤ 64、`actions` ≤ 16、`statusFields` ≤ 16，字段/动作/状态键的标识符校验（字母或 `_` 开头、只含字母数字 `_` `-`、≤ 64、拒绝 `__proto__` / `prototype` / `constructor` / `signal`）与 `when` 引用校验见 §8.8.3；可选 `browserCapture` 按 §8.8.2 校验（`urlField` / `onCaptureAction` 标识符合法、`entryPath` 以 `/` 开头且不含 `..`/控制字符、`localStorageKeys` ≤ 16）。
- 兼容旧格式：`defaultCron` / `defaultTimezone` / `defaultTimeout`，以及顶层 `domains` / `declaresNotify` / `declaresCaptcha`（解析时与 `permissions.captcha` 兼容）。
- 正文可导出 `onSchedule(ctx)` / `onAction(action, ctx)`，也可以直接写顶层语句；`export` 前缀会被剥离后执行。
- 导出 `.task.js` 时只写声明形状，**不会**包含任何实例表单值、密钥或运行状态；导入会重新校验并保存为新的任务脚本，不会自动创建实例（编辑器里可勾选「保存后同步创建一条默认定时任务」）。
- 内置编辑器支持可视化字段/动作/状态指标编辑、8 种控件、`options`、`when` 联动、Cron/间隔、域名与通知开关，以及「从代码同步到可视化」；试跑不会写库、不会真实发送通知，但试跑中的 `ctx.http` 会真实请求脚本白名单域名，可用 `ctx.task.trigger === "preview"` 区分。CLI/接口试跑可用 `--source-task-id` / `sourceTaskId` 在后端安全复用已有任务的加密密钥（明文不出后端）。

#### 8.8.10 最小可运行示例

**A. `aiToolbox.tasks` 扩展插件（最小）**

`package.json`：

```json
{
  "name": "my-task-extension",
  "version": "0.1.0",
  "type": "module",
  "aiToolbox": {
    "tabs": [{ "id": "board", "title": "My Board", "entry": "tab.html" }],
    "permissions": ["tasks:read", "tasks:notify"],
    "net": { "allowHosts": ["api.example.com"] },
    "tasks": [
      {
        "id": "checkin",
        "title": "Check in",
        "runner": "sandbox",
        "entry": "tasks/sandbox.js",
        "defaultSchedule": { "kind": "cron", "expr": "0 9 * * *" },
        "timeoutSecs": 60,
        "fields": [
          { "key": "account", "label": "Account", "type": "text", "required": true },
          { "key": "token", "label": "Token", "type": "password", "required": true }
        ],
        "actions": [
          { "id": "refresh", "label": "Refresh", "variant": "outline", "placement": "footer" }
        ],
        "statusFields": [{ "key": "balance", "label": "Balance" }]
      }
    ]
  }
}
```

清单的 `aiToolbox.permissions` 声明插件能力；需要在沙箱任务里调用 `ctx.captcha.solveTurnstile` / `solveCfClearance` 时加入 `"tasks:captcha"`（与 `"tasks:notify"` 同级）。

`tasks/sandbox.js`：

```js
export async function onSchedule(ctx) {
  const result = await ctx.http.postJson("https://api.example.com/checkin", {
    account: ctx.form.account,
    token: ctx.form.token,
  });
  await ctx.storage.set("lastCheckedAt", new Date().toISOString());
  return {
    message: "checked in",
    level: "success",
    status: { balance: String(result.balance ?? "") },
  };
}

export async function onAction(action, ctx) {
  if (action !== "refresh") throw new Error(`unknown action: ${action}`);
  return onSchedule(ctx);
}
```

`tab.html`（读取本插件任务）：

```html
<!doctype html>
<script src="_magpie/bridge.js"></script>
<script>
  (async () => {
    await aiToolbox.ready;
    const tasks = await aiToolbox.tasks.list(); // 需要 tasks:read
    console.log(tasks.map((task) => task.id));
  })();
</script>
```

**B. `host` runner 的任务导出（最小）**

`package.json`：

```json
{
  "name": "my-host-task",
  "version": "0.1.0",
  "type": "module",
  "main": "index.js",
  "aiToolbox": {
    "tasks": [
      {
        "id": "sync",
        "title": "Sync",
        "runner": "host",
        "defaultSchedule": { "kind": "interval", "minutes": 30 },
        "timeoutSecs": 120
      }
    ]
  }
}
```

`index.js`：

```js
export const tasks = {
  async sync(ctx, runtime) {
    if (runtime.signal.aborted) throw new Error("cancelled");
    return {
      message: `synced ${Object.keys(ctx.form).length} field(s)`,
      output: "host task finished",
      status: { lastSync: new Date().toISOString() },
    };
  },
};
```

**C. 完整 `.task.js`**

```js
/* @ai-toolbox-task-plugin
{
  "id": "demo-checkin",
  "name": "Demo check-in",
  "version": "0.1.0",
  "description": "Log in and record the balance",
  "defaultSchedule": { "kind": "cron", "expr": "0 9 * * *", "timezone": "Asia/Shanghai" },
  "defaultTimeoutSecs": 60,
  "permissions": { "domains": ["api.example.com"], "notify": true },
  "fields": [
    { "key": "account", "label": "Account", "type": "text", "required": true },
    { "key": "password", "label": "Password", "type": "password", "required": true },
    { "key": "channel", "label": "Notify", "type": "switch", "defaultValue": true, "group": "advanced" }
  ],
  "actions": [
    { "id": "refresh", "label": "Refresh", "variant": "outline", "placement": "footer" },
    { "id": "logout", "label": "Log out", "variant": "destructive", "confirm": "Clear the saved session?" }
  ],
  "statusFields": [
    { "key": "balance", "label": "Balance" },
    { "key": "lastCheckedAt", "label": "Last checked" }
  ]
}
*/

export async function onSchedule(ctx) {
  const session = await ctx.http.postJson("https://api.example.com/login", {
    account: ctx.form.account,
    password: ctx.form.password,
  });
  await ctx.storage.set("session", session.token);

  if (ctx.form.channel) {
    await ctx.notify.send("Check-in", `balance: ${session.balance}`);
  }

  return {
    message: "checked in",
    level: "success",
    status: {
      balance: String(session.balance),
      lastCheckedAt: ctx.task.triggerTime,
    },
  };
}

export async function onAction(action, ctx) {
  if (action === "refresh") return onSchedule(ctx);
  if (action === "logout") {
    await ctx.storage.delete("session");
    return { message: "session cleared", level: "info" };
  }
  throw new Error(`unknown action: ${action}`);
}
```

#### 8.8.11 安全与排障

- 运行记录会持久化 `message`、`error` 与 `output`；`ctx.log` 只做通用凭据脱敏。**不要打印 `ctx.form` 里的 `password` / 自定义 secret 字段**，也不要把它们放进 `status` 或 `output`。`patchForm` 里声明为密钥的字段会自动加密落盘并从响应剥离（见 §8.8.6），但非声明为密钥的敏感值仍会明文写入 `values`，不要把 secret 放进未声明的字段。
- 内置浏览器登录/同步失败：持久化内置浏览器仅在桌面端可用；确认任务声明了 `browserCapture`、`urlField` 对应字段已填写可访问的 `http(s)` 站点根地址、窗口已登录且目标 host 与站点一致；Profile 位于 `<app_data>/plugins/task-browser-profiles/<sha16>` 且不进备份，需要重新登录时用任务菜单「清除浏览器登录态」或 `plugins_tasks_browser_clear`。Windows 读取 Cookie 在阻塞线程执行并有超时保护，macOS 使用 `data_store_identifier` 隔离 Profile。Web/Docker 面板中若提示任务未配置有效站点地址，请在任务配置中为 `urlField`（默认 `baseUrl`）填写以 `http://` 或 `https://` 开头的站点根地址；新标签页打开后需在该浏览器中手动完成登录/签到，再回到面板弹窗点击刷新。
- `savedSecrets` 只返回键存在标记；保存时 `values` 里的 secret 字段会被自动移到加密存储，`secrets` 里的空字符串不会覆盖旧值，`clearSecrets` 才删除。桌面端/面板可按需调用 RPC `plugins_tasks_reveal_secret`（入参 `{ id, key }`，返回该任务单个已保存密钥的明文或 `null`）供用户在编辑界面点击查看；该命令**不暴露**给 Control API 与 `aitoolbox` CLI，控制面与 CLI 永远只看到 `savedSecrets: { key: true }`，绝不返回明文。
- 任务代理相关排障：显式 `profile` 任务运行失败并提示 profile 已停用/不存在时，检查「设置 → 网络代理」中该 profile 是否存在且启用；经代理访问仍被拒绝时检查目标是否为字面量内网 IP、`localhost` 或不在任务 `domains` 白名单内（仅 `custom` 显式代理 URL 模式跳过本机 DNS 预检，`system` 仍执行本机 DNS 预检，两者都不关闭静态 SSRF 守卫）；使用 `socks5://` 的代理会自动按 `socks5h://` 让代理端解析域名。
- `event` 任务记 `skipped`：确认目标页面存活、`tasks.onTrigger` 已注册、`tabId` 正确；页面未打开时等满 `timeoutSecs` 后按 `skipped`（`level=warning`）记录。
- 状态摘要为空：脚本/页面返回的对象没有 `status` / `statusPatch`，或键值被 `null` 丢弃；先在编辑器试跑里看 `outcome.statusPatch`。
- 拿 `pluginTaskId` 调用 CLI/Bridge 报 `not_found`：改用 `list --json` 里的数据库 `id`。
- 脚本保存/解析失败：检查头部标记、`*/` 闭合、`id` slug、8 种字段类型与 `options` 唯一性；解析失败时编辑器保留原代码，不要反复保存坏头部。
- 预览试跑意外访问了外部接口：`ctx.notify.send` 在试跑时只写日志，但 `ctx.http` 仍会真实请求白名单域名；需要纯干跑时在脚本里判断 `ctx.task.trigger === "preview"` 并跳过网络调用。用 `sourceTaskId` 复用任务密钥时明文只在后端内存中使用，不会返回或写日志。
- 定时失败没有自动重试或失败告警：只有 `trigger = "schedule"` 的失败参与重试，检查 `enabled`、`maxRetries`（`0..=5`）、`retryDelayMinutes`（`1..=180`）以及 `notifyAllowed` / `notifyOnFailure`（默认 `true`）；手动运行、动作运行与 `skipped` / `cancelled` 不重试。告警发送失败只记日志，不改变任务结果。
- 实际触发时间与 cron 表达式不完全一致：检查任务 `jitterMinutes`（`0..=60`，默认 `0`）；`> 0` 时每次定时触发会在计划时间前后随机偏移 ±N 分钟，需要准点执行时设为 `0`。
- 企业微信/钉钉纯文本仍出现 Markdown 符号：确认渠道 `messageFormat` 为 `text` 且 `stripMarkdown` 未被设为 `false`（默认 `true` 会清理 Markdown 与 `<font>` 标签）。
- 卸载/删除边界：卸载插件默认保留任务日志与任务存储，只有「清除数据」才删除；但内置浏览器 Profile 在删除任务、清单移除任务与卸载插件时总是被清理。删除任务脚本则总是级联删除实例、运行记录与任务存储。
- **内置任务插件 `builtin:newapi-checkin`（「New API 登录保活与签到」）**：零 Bun 依赖的内置任务插件。支持账号密码（RSA-OAEP 加密登录，绝不降级明文）、TOTP 2FA、Dashboard Auth 刷新、访问令牌、浏览器 Cookie 登录；覆盖 New API / Veloera / AnyRouter / WONG 多协议「先查后签」与退出重登兜底；支持复制任务实例管理多个站点。已接入原生 PoW 挑战（`/api/user/pow/challenge`，支持 `action=login` 与 `action=checkin`，覆盖 `/api/status` 的 `pow_mode`：`replace` / `fallback` / `supplement`；兼容英文 `pow` / `proof of work` 与中文「工作量证明 / 算力验证 / 算力校验」错误提示自动重试；挑战接口返回 401 时密码模式自动退出重登并重新挑战；远端难度超过安全上限（默认 28 bit，可在 `powCustomConfig.maxDifficulty` 调整到 0–256）时拒绝计算；`pow_mode=fallback` 在无可用 CF 求解器时自动降级使用 PoW；求解顺序始终先 Turnstile 后 PoW，Turnstile 重试后会重新获取并计算新鲜 PoW 解）。已接入 CF 自动求解（清单声明 `tasks:captcha`）：默认 `auto` 模式下常规站点签到仍先发送请求，仅在服务端明确返回 Turnstile / 人机验证拒绝时被动调用 `ctx.captcha.solveTurnstile` 并携带 `?turnstile=<token>` 重试一次，同时会按 `/api/status` 的 `pow_mode` 与高级挑战策略在首次请求前预求解 Turnstile / PoW（自动模式探测未知签到端点时会跳过预求 PoW；登录页 Turnstile 在需要时先求解）；整页 Cloudflare 挑战自动调用 `ctx.captcha.solveCfClearance` 并复用返回的 `cf_clearance` 与 `User-Agent`（Turnstile 组合返回的 `cfClearance` 也会缓存复用），非预览模式下 `cf_clearance` + `userAgent` 会持久化到任务 storage 复用（24 小时有效期，遇挑战页失效或 `clear_session` 时自动清理）；`cfClearanceMode=always` 会在首次请求前主动预求解 `cf_clearance`，`off` 则不再自动求解整页挑战。未启用、预览模式或旧版本宿主未注入 `ctx.captcha` 时保留原有错误提示并引导到「CF 自动求解」配置。高级设置新增 5 个字段：`challengeMode`（`auto` 自动按 `/api/status` 与接口提示决定 / `pow` 固定使用 PoW / `turnstile` 强制 CF Turnstile / `both` 强制 Turnstile + PoW 双校验 / `off` 禁用自动挑战）、`cfClearanceMode`（`auto` 拦截时自动求解 / `always` 首次请求前强制预先通过 CF 整页挑战 / `off` 禁用自动整页挑战）、`turnstileSiteKey`（手动覆盖 Turnstile site key，留空读取 `/api/status` 的 `turnstile_site_key`）、`powChallengePath`（自定义挑战接口路径，支持 `{{action}}` 占位符，默认 `/api/user/pow/challenge` 并自动附带 `action` 参数）、`powCustomConfig`（JSON 覆盖自定义协议字段：`method` / `requestBody` / `challengeIdPath` / `prefixPath` / `difficultyPath` / `nonceFormat` / `suffix` / `algorithm` / `submitIn` / `challengeParam` / `nonceParam` / `hashParam` / `maxAttempts` / `maxDifficulty`，其中 `method` 支持 GET/POST、`nonceFormat` 支持 `hex8` / `decimal` / `hex`、`submitIn` 支持 `query` / `body` / `header`、`maxAttempts` 为非负整数（`0` 表示不限次数，默认 50000000）、`maxDifficulty` 为 0–256 的整数、`challengeIdPath` 可留空以兼容无状态 PoW）。清单同时声明 `browserCapture`（`urlField: "baseUrl"`、`entryPath: "/console"`、`localStorageKeys: ["user"]`、`onCaptureAction: "sync_browser_session"`）：桌面端任务行提供「内置浏览器登录 / 手动签到」，登录后直接关闭窗口会自动同步 Cookie、`cf_clearance`、User-Agent 与 `localStorage.user` 并执行 `sync_browser_session`（把 Cookie 与 `cookieUserId` 写回任务，`patchForm` 中的 `cookie` 自动加密保存）；任务菜单还提供「查询余额与状态」（`check_status` 动作）与「清除浏览器登录态」。

## 9. 本地调试闭环（Agent 优先用 `aitoolbox`）

### 9.1 编写 → 安装 → 热重载 → 验收

```bash
# 1) 写代码：页面/Provider/中间件完成后，确认 package.json 清单
# 2) 安装本地目录（原地引用，不复制源码）
aitoolbox plugin install /absolute/path/to/my-plugin --json

# 3) 改完代码后热重载：重扫清单 → 刷中间件 → 同步页面服务 → 必要时重启 Bun host
aitoolbox plugin reload my-plugin-id --json
# 或只重载全部
aitoolbox plugin reload --json

# 3.1) npm / GitHub / Git 子目录插件查更新或更新（本地插件请继续用 reload）
aitoolbox plugin update --check-only --json
aitoolbox plugin update my-plugin-id --json
aitoolbox plugin update --json

# 4) 检查宿主状态
aitoolbox plugin list --json
aitoolbox plugin get my-plugin-id --json
aitoolbox plugin logs --limit 200 --json
aitoolbox plugin test-runs --limit 20 --json
aitoolbox plugin middleware --json
aitoolbox plugin settings --json
aitoolbox plugin bun-status --json
aitoolbox plugin host-status --json
aitoolbox plugin pages --json
aitoolbox plugin tools --json
aitoolbox plugin actions --json
aitoolbox plugin panels --json
aitoolbox plugin hooks --json
aitoolbox reader list --json  # 插件启用状态 + 精确目标状态（active/shadowed/disabled/unsupported）
aitoolbox reader probe --plugin-id my-plugin-id --reader-id my-reader --tool qodercli --source-kind transcript --json
aitoolbox plugin reorder my-plugin-id other-plugin-id --json  # 设置中间件顺序（L1）

# 4.1) 把插件工具暴露给其他 Agent：同步到中央 MCP 管理（L1）
aitoolbox plugin sync-tools-mcp --json

# 5) Provider 插件：检查账号 → 刷新模型 → 添加到 CLI
aitoolbox plugin providers --json
aitoolbox plugin account-check my-provider --json
aitoolbox plugin account-usage my-provider --json
aitoolbox plugin refresh-models --json
aitoolbox plugin link-cli my-provider --json-body ./link-cli.json

# 6) 跑到 CLI 侧验收
aitoolbox provider list --cli codex --json
aitoolbox provider test --cli codex --id <providerId> --json
```

`link-cli.json` 的最小形态（`pluginSpec` 必须与 `aitoolbox plugin providers --json` 里的插件 spec 一致；URL 路径 provider 与 body 的 `providerId` 不一致会 400）：

```json
{
  "cliKey": "codex",
  "pluginSpec": "@acme/ai-plugin",
  "providerId": "my-provider",
  "displayName": "My Provider",
  "accountStrategy": "auto_rotate",
  "modelIds": []
}
```

- `plugin providers` / `GET /v1/plugins/providers` 会缓存宿主 `providers` RPC 的结果 60 秒，可能返回最多约 60 秒前的模型/渠道列表；Provider 选项、自动签到、账号策略、渠道标签、渠道请求覆盖（`headerOverrides` / `bodyOverrides`）与转换选项（`transformOptions`）不进入该缓存，每次读取都会从数据库重新合并。安装/卸载/更新/启停/重载/重排插件、修改插件选项或 Provider 选项、登录/登出、保存插件设置与重启 Bun 宿主都会主动清空该缓存。需要立即重新探测时用 `aitoolbox plugin refresh-models`（L1，刷新全部）；`POST /v1/plugins/providers/<provider>/refresh-models` 同样会重建全部 Provider 的列表，不会只探测 URL 里的那一个。
- `plugin reload` 是 L1 可逆写操作。默认授权模式下会弹窗；设置页可以单独开启「本地插件重载免确认」，但只对本地目录来源生效。桌面端也可在「插件中心 → 已安装」插件行的「重载」按钮触发单个插件重载，等价于 `aitoolbox plugin reload <id>`（仅重载该插件运行时，不需要整页刷新）；内置 Agent 不显示该按钮。
- 页面清单的 `file` 或 `service.port` 改动后，旧页面 token 会被撤销；下次打开页面重新签发，不要沿用旧标签页。
- `plugin install` 本地目录是 L1；`npm` / `github:` 远程来源是 L2，每次都要用户确认。
- 改 `package.json` 的页面 / Tab / 托盘清单、`fsRoots`、`net.allowHosts`、权限、图标、Provider 列表后必须 reload，宿主才会重新探测；Tab / 托盘清单可用 `aitoolbox plugin list --json` 的 `tabs` / `tray` 与 `contributions.hasTabs` / `hasTray` 核对，目录授权状态用 §8.3 的 Bridge 或插件中心查看。运行时 `setItems` 覆盖不写数据库，reload / 禁用 / 卸载都会清掉；需要固化请改 `package.json`。
- 改 Provider / 中间件代码后，reload 会按需重启对应运行时；本地中间件文件也会在约 1 秒内自动热重载。如果模块有顶层缓存，禁用再启用或重启宿主更彻底。需要调整多个中间件的执行先后时用 `aitoolbox plugin reorder <id>...`，不要靠重装顺序。
- 纯页面插件和纯中间件插件不需要 Bun；页面服务是 `127.0.0.1` 上的按需静态服务。
- 纯 Reader / Agent / rquickjs 中间件 / Page / Panel 插件的安装、启停、卸载或选项变更不会进入 Bun 宿主的 `{ plugins, options }` 签名：宿主未运行就不启动，运行中签名不变就 0 重启、不中断在途流；只有签名变化才触发重启，并先最多等待 5 秒排空在途请求。单插件变更只取消该插件自己的 Reader worker。
- 插件 Agent 的 `collectSessionUsage` 按 `{ records, nextCursor, done }` 分页采集，整轮复用同一个 JS 模块与 Reader worker；只读采集在网关写锁之外执行，不阻塞内置 CLI 或手动同步。后台 60 秒同步在上一轮插件采集未完成时只跳过插件部分；截断轮保持 `pending` 并在下次继续。
- 插件全局设置也可用 CLI 维护：`aitoolbox plugin settings` 读取；`--bun-path` / `--clear-bun-path`、`--node-path` / `--clear-node-path`、`--npm-registry` / `--china-mirror`、`--follow-app-proxy`、`--auto-update true|false`、`--auto-update-interval <HOURS>`、`--reader-max-file-mb <MB>`（0 不限或 16–4096）、`--reader-job-timeout-secs <SECS>`（0 不限或 60–7200）、`--reader-idle-timeout-secs <SECS>`（10–600）、`--host-idle-sleep true|false`、`--host-idle-sleep-minutes <MINUTES>`（1–1440）做局部更新。只想改一个字段时不要先 GET 再整体 PUT，后端会保留未传字段；`lastAutoUpdateCheckAt` 由后端维护，不要手工写。Reader 限额保存后对下一次同步/重建/探测立即生效。
- Bun 宿主空闲自动休眠：`hostIdleSleepEnabled` 默认 `false`，`hostIdleSleepMinutes` 默认 `10`（范围 1–1440，后端 clamp；Control API 对越界或非法类型在授权前 400）。开启后宿主进程在空闲达到阈值时自动停止以释放内存，但只会在「宿主正在运行、没有在途请求、不在两步浏览器 OAuth 登录的 15 分钟宽限期内、没有启用中的 gateway hooks、没有启用中的页面常驻服务（`page.service`）」时执行；任何后续插件请求（`plugin providers` / 推理 / 工具 / 签到 / 后台续期等）都会按需透明唤醒并重新加载插件。宿主未运行时监控每 30 秒的检查不读取 SQLite。
- `plugin update --check-only` 只查询版本，不写 `lastAutoUpdateCheckAt`；实际更新会下载并执行新版本代码（L2），并保留原 `spec` / `options` / `enabled` / `installedAt` / `marketId`。检查支持 npm 与未锁定 `#ref` 的 GitHub 插件（GitHub 读取 raw `HEAD/package.json` 的 `version`，带镜像兜底）；`github:owner/repo#ref` 锁定版本、本地插件、非 GitHub Git 来源（GitLab / Bitbucket / `git+*`）与缺少 npm 包名的记录在检查/全量更新中返回 `skipped`，但单插件 apply 可按原 spec 重装（GitHub 版本未变化时消息为 `Reinstalled from source`）。全量检查包含已停用插件，更新后仍保持停用。
- 渠道级每日自动签到用 `aitoolbox plugin provider-auto-checkin <provider> --enabled true|false`；该开关与自动签到编排计划双向同步（关闭会从所有计划移除该渠道，开启会加入首个启用计划；无启用计划则启用/预置默认 `07:00–07:30` 计划）。桌面「渠道与账号」页头的「自动签到」入口可管理计划、错峰区间、失败重试与签到记录；同一套 `plugins_checkin_*` 后端也已暴露为 Control API（`/v1/plugins/checkin/*`）与 `aitoolbox plugin checkin ...` 子命令（`status` / `set-enabled` / `plan-upsert` / `plan-enable` / `plan-disable` / `plan-delete` / `plan-run` / `retry` / `runs` / `runs-clear`，写操作按 L1/L2 授权并在授权前严格校验 body/query，响应经脱敏边界返回）。渠道选项用 `aitoolbox plugin provider-options <provider> [--set '<JSON>']`。
- 渠道标签：插件渠道标签存于 `PluginSettings.provider_tags`（按 provider id 映射，空列表会删除条目），随 `plugin providers` 每行以 `tags` 返回；自定义渠道标签存于自定义渠道记录的 `tags` 字段（随 `CustomChannelView` 返回）。用 `aitoolbox plugin provider-tags <provider> (--tag <tag>... | --clear)` 设置/清空插件渠道标签（L1，`PUT /v1/plugins/providers/:provider/tags`，body `{ "tags": [...] }`），自定义渠道用 `aitoolbox channel create/update --tag <tag>... / --clear-tags` 或 `--json-body` 的 `tags`；批量管理走桌面命令 `plugins_bulk_manage_channel_tags`。标签统一 trim、去空、去重保序，单标签最多 40 字符、最多 32 个，超限或类型错误在授权前返回 400。
- 渠道请求覆盖与转换选项：用 `aitoolbox plugin provider-overrides <provider> (--json-body <path|-> | --clear)`（L1，`PUT /v1/plugins/providers/:provider/overrides`，body `{ "headerOverrides"?, "bodyOverrides"? }` 至少一项，省略项保留已存值）设置 header/body 覆盖，用 `aitoolbox plugin provider-transform-options <provider> (--json-body <path|-> | --clear)`（L1，`PUT /v1/plugins/providers/:provider/transform-options`，body 仅 `forceArrayInstructions` / `forceArrayInputs` / `forceArrayStop` / `replaceDeveloperRoleWithSystem` / `reasoningEffortMapping`）设置请求转换选项。二者在请求进入 Bun 插件宿主前生效（对话、非对话、视频任务与连通性测试一致）；`plugin providers` 每行返回 `headerOverrides` / `bodyOverrides` / `transformOptions`，写入后清空 Provider 列表缓存。配置 `reasoningEffortMapping` 时同时启用 `preserveReasoningEffort`；CLI 接管渠道若已有 provider 级 `customHeaders`，渠道级 `headerOverrides` 在前、CLI provider 级行追加在后。响应中鉴权命名头的 `set` 值显示为 `***`，写请求出现 `***` 在授权前 400。
- Bun 宿主需要复位时用 `aitoolbox plugin host-restart`（L1，可逆但有中断）；`aitoolbox plugin bun-probe <path>` 只验证一个可执行文件，不写入设置。

### 9.2 Symptom → Check 故障表

| 现象 | 优先检查 | 修复 |
| --- | --- | --- |
| 插件列表里没有刚写的插件 | `aitoolbox plugin list`；manifest `magpie` 字段是否合法；目录是否含 `package.json` | 修正 manifest 后 `aitoolbox plugin reload` |
| 页面 404 / 白屏 | `aitoolbox plugin logs`；页面 `file` 是否在插件根内、扩展名是否为 `.html` | 修正路径/文件后 reload |
| 页面 Bridge 报权限错误 | `package.json` 的 `permissions` 是否声明对应 scope | 补权限并 reload |
| 中间件完全没生效 | `aitoolbox plugin middleware` 是否显示 running；插件是否启用；`events` 导出是否过滤掉了目标事件 | 启用/reload；检查 hook 导出与事件名 |
| 中间件超时或报错 | `aitoolbox plugin logs`；单次调用是否超过对应时限（`onRequest`/`onProvider`/`onAccount` 15s、`onResponse` 5s、`onEvent`/`onUsage` 1s、加载 15s、策略 5s）或 `32 MiB` | 缩减逻辑或打包依赖；失败是 fail-open，不会中断请求；超时后该中间件在本请求内 sit-out |
| 中间件执行顺序与预期不一致 | `aitoolbox plugin list --json` 的 `sortOrder`；`plugin middleware --json` | 用 `aitoolbox plugin reorder <id>...` 明确顺序；未显式排序的插件总在已排序插件之后 |
| Provider 登录失败 | `aitoolbox plugin account-check <provider>`；OAuth 回调/设备码是否过期 | 重新登录；不要手工改 `plugin-auth.json` |
| Provider 插件提示找不到 Bun | `aitoolbox plugin bun-status`；`bunManualPath` 与实际路径 | `aitoolbox plugin bun-ensure` 或 `plugin settings --bun-path <path>`；先 `plugin bun-probe <path>` 验证 |
| Bun 宿主崩溃 / 请求一直 Pending | `aitoolbox plugin host-status`（`crashes`、`circuitOpen`）与 `plugin logs` | 修复插件代码后 `plugin reload`；必要时 `plugin host-restart` |
| Bun 宿主空闲一段时间后停止运行 | `aitoolbox plugin settings` 的 `hostIdleSleepEnabled` / `hostIdleSleepMinutes`；是否存在启用中的 gateway hooks 或页面常驻服务 | 开启空闲休眠时属正常按需休眠：下一次插件请求会自动唤醒；不需要时用 `aitoolbox plugin settings --host-idle-sleep false` 关闭 |
| 页面插件报 `invalid_model` | 请求体 `model` 是否为 `<provider>/<model>`；是否使用了 `group` / `model-router` | 改为复合模型；插件只应请求 `/v1/models` 返回过的 id |
| 页面插件报 `account_not_found` | `X-Magpie-Account` 是否指向该 provider 已启用账号的 key / user / email / display_name | 在插件账号页确认账号启用与名称；网关不会静默换号，修正选择器或让插件省略该头 |
| 开启插件 API Key 后页面插件报 401 | 请求是否来自本应用 Bun 宿主的 `page.service`；`MAGPIE_ADDR` 是否指向当前网关；插件是否显式携带了无效用户密钥 | 重开页面或 `plugin host-restart` 刷新 `MAGPIE_ADDR` / 内部令牌；显式无效密钥不会被内部令牌绕过，改正或去掉该密钥 |
| 页面插件报 `route_not_found` / `invalid_session` | 请求是否带 `X-Magpie-Session`；网关是否刚重启；session 是否已被 256 条上限淘汰 | 属正常的有界缓存行为；让插件在推理请求上携带 session，并在同一网关进程内查询 |
| 网关改端口后页面插件仍连旧端口 | `aitoolbox plugin host-status`；是否存在启用 `page.service` 的插件；`MAGPIE_ADDR` 是否已刷新 | 网关只会为此类插件自动重启宿主；必要时 `plugin host-restart` 或重开页面 |
| npm 安装插件很慢或超时 | `aitoolbox plugin settings` 的 `npmRegistry` 与 `followAppProxy` | 切国内镜像：`aitoolbox plugin settings --china-mirror true` |
| Provider 模型列表为空 | `aitoolbox plugin refresh-models`；`auth.loader` 的 baseURL/apiKey；`provider.models` 返回值 | 修正 loader 或模型 hook 后 reload |
| 模型连通性测试失败 | `aitoolbox plugin test-runs --target <id-or-name> --failed --json`；核对请求 URL/headers/body、上游响应 body 与状态码；确认模型是否声明 `serves` / `capabilities.output`（非对话模型分别探测 `/v1/embeddings` 或 `/v1/rerank`，无任何 chat/embedding/rerank 能力会直接报 `Model '...' does not declare chat, embedding or rerank capability`） | 按上游错误修正账号、模型 id、协议或渠道配置；留痕保留 7 天 |
| 非本机请求返回 403 `local_folder_only` | 渠道清单是否声明 `magpie.providers.<id>.localFolder: true`；请求来源是否为本机回环且没有 `x-forwarded-for` / `x-real-ip` / `forwarded` / `cf-connecting-ip` / `true-client-ip` 转发头；是否命中只含 localFolder 渠道的模型路由 | 改用本机直连调用；去掉多余转发头；或在路由里补充允许远程的渠道（localFolder 渠道在 model-router 中被跳过且不冷却，不会自动服务远程调用方） |
| 请求返回 503 `plugin_unavailable` | Bun 宿主返回的错误是否以 `magpie: plugin not loaded for ...` 开头（插件加载失败/未加载该 provider），或账号已登出（`... is signed out, so its request was not sent` / `not signed in to ...` / `not signed in`） | `aitoolbox plugin host-status` / `plugin logs` 查插件加载错误；`plugin reload` 或重新登录账号；该 503 不冷却账号，网关会继续 failover 到其它候选 |
| 添加到 CLI 后仍不通 | `aitoolbox provider list --cli <key>`；`aitoolbox gateway clis --json` 看目标 CLI 是否已被接管；Base URL 是否指向网关 | 直接 `aitoolbox provider test`（后端用原始凭据）；不要先 `restore`，否则会丢 aggregate 配置 |
| 请求日志里看不到插件流量 | 网关是否启动；客户端是否真的经网关；插件 Provider 是否被选中 | `aitoolbox gateway status`、`aitoolbox gateway logs` |
| 修改代码后行为没变 | 是否执行了 `aitoolbox plugin reload`；Bun host 是否被复用 | reload 指定 id；必要时 disable→enable |
| npm / GitHub 插件有新版本但没自动更新 | `aitoolbox plugin settings` 的 `autoUpdateEnabled` / `autoUpdateIntervalHours` / `lastAutoUpdateCheckAt`；插件是否 enabled；npm spec 是否锁定版本、GitHub spec 是否带 `#ref` 或不是 GitHub 来源；Bun 是否可用；GitHub 版本探测是否因直连/镜像失败而记 `lastError` | 打开自动更新或 `aitoolbox plugin update`；锁定版本改为未锁定 spec 后重装；`#ref` 改为未锁定 `github:owner/repo`；非 GitHub Git 来源用单插件 `plugin update <id>`；先 `plugin bun-ensure` |
| `plugin update` 提示 skipped | 来源是本地目录、npm 锁定版本或缺少 npm 包名、GitHub `#ref` 锁定版本，或非 GitHub Git 来源出现在检查/全量更新中 | 本地插件用 `plugin reload`；锁定版本或 `#ref` 需改 spec 后重装；非 GitHub Git 来源用单插件 `plugin update <id>` 刷新源码 |
| `plugin tools` 返回空表 | 插件是否有 Provider 入口并导出 `tool` 钩子；`execute` 是否为函数；工具名是否匹配 `^[A-Za-z0-9_-]{1,48}$` | 修正入口/工具定义后 `plugin reload` |
| MCP 客户端看不到插件工具 | 网关是否启动；配置的 URL 是否指向 `/mcp/plugins`；是否执行过 `plugin sync-tools-mcp` | 启动网关并重新 `plugin sync-tools-mcp`；`plugin tools` 核对 `gatewayRunning` 与 `mcpServerId` |
| 工具调用返回 `isError` | `plugin logs`；工具参数是否符合声明的 `args` schema；插件 `execute` 是否抛错或超过 10 分钟（600000 ms）超时；声明 `skills:read` 时看 `skillsError` / `ctx.readSkill` 是否读取失败的 `SKILL.md` | 修正参数/实现后 reload；多模态返回检查 content part 是否含合法 `type` / `data` / `mimeType` |
| 搜索无结果 / 网页抓取为空 | `/plugins/tools/search` 是否有启用源；源是否参与当前模式、是否仅兜底；`web_fetch` 是否有启用且 `reads: true` 的源；返回正文是否过短（<100 字符会继续换源） | 在工具中心调整源开关/模式/顺序或超时；检查插件 `search` hook 与账号 key（`status` 300–599 视为拒绝）；`plugin host-status` 确认 Bun 宿主 |
| 路由策略全部回落列表顺序 | 中间件是否加载（`aitoolbox plugin middleware`）；是否导出 `strategies` / `default.strategies`；策略名是否合法；返回是否为 seats 完整排列且未超 5s | 修正策略导出/返回值后 reload；查看 `plugin middleware --json` 的 `strategies` 与 `lastError` |
| 账号卡片动作缺失或失败 | 插件是否导出 `auth.action`；`usage().actions` 的 `id` / `label` 是否合法、是否超过 4 个；执行时 id 是否来自最近一次用量读取 | 修正 hook 与 id 后 reload；前端二次确认与错误信息直接展示插件抛出的错误 |
| 签到一直是 `action_required` | 插件是否在 `message` 说明去哪里完成；`until` 是否给了合法时间 | 用户到厂商页面完成动作后在账号卡点击「立即签到」；宿主不会在当日自动重试 |
| `plugin actions` / `plugin panels` 为空 | 插件是否有页面（actions 依赖页面）；`menu` / `slot` 是否在允许值内；`file` 是否存在且在插件根内 | 修正 manifest 后 reload |
| `plugin hooks` 返回空表 | 是否有启用插件声明 `magpie.hooks`；Bun 宿主是否正在运行 | 先 `plugin host-status`；必要时触发一次请求或 `plugin host-restart`；不要为诊断强行拉起 Bun |
| `reader list` 显示 `runtimeAvailable=false` | `runtime` 是否为 `node` / `bun` / `binary`；本机是否有对应运行时 | 安装 Node/Bun，或 `aitoolbox plugin settings --node-path <path>`；`plugin settings --clear-node-path` 恢复自动探测 |
| `reader probe` 返回 `ok:false` / 导入跳过该来源 | 看 `stage` 与 `errorCode`；`runtime_missing` 是运行时问题，`permission_denied` / `not_found` 是根路径问题，`protocol_error` 是 worker 帧格式问题；生效 reader 失败不会回退内置读取器 | 修正运行时、根路径或 worker 协议；需要恢复内置读取器时禁用该插件 |
| Reader 读取大文件报 `resource_limit`，或同步/重建长时间无进展后超时 | `aitoolbox plugin settings` 的 `readerMaxFileSizeMb` / `readerJobTimeoutSecs` / `readerIdleTimeoutSecs`；probe 的 `errorCode` | 调大 `aitoolbox plugin settings --reader-max-file-mb <MB>`（16–4096）、`--reader-job-timeout-secs <SECS>`（60–7200）或 `--reader-idle-timeout-secs <SECS>`（10–600）；保存后对下一次同步/重建/探测立即生效 |
| Reader 未自动接管 `agent:<id>` | 插件是否启用；`sessions.roots` 是否至少有一个 `kind: "dir"`；`sourceKind` 是否为 `transcript`；`supports[].tools` 是否**精确**列出 `agent:<id>`（`agent:*` / `*` 不参与自动路由）；`reader list` 的 `activeTargets` 是否显示 `shadowed` | 修正 manifest 后 `aitoolbox plugin reload` 并启用插件；先 `aitoolbox reader probe` 验证目标 |
| `collectSessionUsage` 没有采集到数据 | `sessions.usage.enabled` 是否为 `true`；是否导出 `collectSessionUsage`；每条记录是否有合法 `recordId` 与正的 `createdAt`；Gateway 设置「日志与统计 → 本地会话统计」是否开启 | 修正 manifest/函数后 reload；确认 `recordId` 非空且唯一、`createdAt` 单位正确（秒/毫秒均可）；打开「本地会话统计」后等待一次 60 秒后台同步或手动同步 |
| `collectSessionUsage` 分页卡住 / 水位不推进 | 是否原样回传 `nextCursor`；`done:false` 是否带 `nextCursor`；是否重复游标；单页是否超过 5000 条；是否超过单页 15 秒或同步 60 秒 / 重建 300 秒总预算 | 修正分页游标与页大小；截断轮宿主会保持 `pending=true` 并在下次继续，不要手工推进水位 |
| 代理行与原生行疑似重复计数 | `aitoolbox gateway dedupe-diagnose --cli <cliKey> --limit 50 --json`；看 `outcome` 与 `unmatchedReason` | `matched_*` 表示已去重；`matched_recorded` 表示账本已记录过。未匹配时按 `unmatchedReason` 与 `nearbyCandidates[].mismatchReasons`（`status_not_completed` / `model_mismatch` / `token_mismatch` / `outside_time_window` / `proxy_has_different_envelope` / `already_claimed`）修正模型名、时间或 token；`non_request_granularity` / `zero_tokens` / `unknown_model` 表示该行本身不可参与启发式匹配 |
| Reader 在单个坏文件后停止 / 后续文件全部失败 | 同步或探测日志；该作业是否已用完 3 次 worker 重建；是否已 `shutdown` 或被安装/禁用/重载取消 | 修复坏文件或 worker；后续文件会自动按需重建（单作业最多 3 次）；生效 reader 失败不会回退原生读取，禁用插件才恢复内置读取 |

### 9.3 安全边界

- 调试日志、终端输出、聊天记录里都不要出现 API Key / OAuth token / `plugin-auth.json` 明文。
- Agent 不要为了“快速验证”去直接改 `plugin-auth.json`、数据库或网关内部状态；用插件命令和授权弹窗。
- 远程插件安装前先确认来源可信；中间件在沙箱内运行，Provider 插件拥有完整 Node 能力。
- 卸载默认保留插件私有数据；只有显式 `--purge-data` 才删除 `plugins/data/<plugin>`，删除前必须让用户确认。

### 9.4 模型测试留痕（JSONL）

- 插件渠道与自定义渠道的「测试 / 连通性测试」都会把一次探测写入 `<data-dir>/plugins/test-runs/YYYY-MM-DD.jsonl`；Windows 默认 `<data-dir>` 是 `%APPDATA%/com.ai-toolbox`。
- 插件渠道探测按模型能力选择请求形态（`probe_capability`）：显式 `serves` 优先；否则可对话模型沿用原探测，否则按 rerank → embedding 回退；三者都不具备时返回错误 `Model '<model_id>' does not declare chat, embedding or rerank capability`。Embedding 探测 `POST <base>/embeddings`（body `{ model, input: "ping" }`，不要求模型声明 `api.npm` 包）；Rerank 探测 `POST <base>/rerank`（body `{ model, query: "ping", documents: ["ping"] }`）。插件 base URL 视为最终 API 根（如 `.../v1`），拼接前剥掉默认路径的前导 `/v1` 且 base 路径已以目标路径结尾时不重复追加（同 §3.1 非对话路径规则）。
- 每条记录包含 `at`、`kind`（`plugin-provider` / `custom-channel`）、`targetId` / `targetName`、`pluginSpec`、`modelId` / `upstreamModelId`、`accountKey`（插件账号标识，不是凭据）/ `keyHint`（自定义渠道 Key 掩码提示）、`success`、`statusCode`、`latencyMs`、`error`，以及脱敏后的 `request` 与 `response`（headers / body）。
- 保留 7 个自然日；读取或追加时自动清理更早的日期文件。日志不写入 SQLite，因此不会进入应用备份。
- 查询：`aitoolbox plugin test-runs`，可叠加 `--kind`、`--target`、`--model`、`--failed`、`--limit`；`--json` 返回完整结构，适合用 `jq` 继续过滤。
- 安全边界：`authorization` / `x-api-key` / `cookie` 等凭据头固定写成 `***`；URL 查询参数 `key` / `token` / `secret` 等也会被掩码；正文先经共享 `redact_secrets` 规则再按 32 KiB 截断。自定义渠道的多 Key 测试只记录掩码提示，绝不记录 Key 明文。

### 9.5 Bun 宿主运行环境（进程树、兼容目录与子进程）

- **进程树回收**：宿主自行处理整棵进程树。Windows 上把 Bun 宿主进程放进配置了 `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` 的 Job Object，终止/关闭句柄时内核回收它启动的所有子进程与 daemon；Unix 上在启动前让宿主成为新进程组组长（`process_group(0)`），停止或崩溃时向整个进程组发送 `SIGKILL`。若受限环境导致 Job Object 创建/分配失败，会安全降级为只杀直接子进程（记录 debug 日志）；宿主崩溃/主动重启/正常停止都会先回收进程树再释放句柄，避免 `unref` 启动的浏览器或本地服务成为孤儿进程。
- **Magpie 兼容目录（`<app_data>/plugins/magpie-compat`）**：Bun 宿主的 `current_dir` 就是这个目录。每次宿主启动前原子重建 `plugins.json`：按已安装记录生成 `{ "plugins": [{ "spec", "off"?, "options"?, "addedAt"? }] }`——本地来源的 `spec` 写绝对路径（便于插件比较自身路径），禁用插件带 `"off": true`，`options` 仅非空时写入，`addedAt` 来自安装时间；`library.json` 只在不存在时写入空骨架 `{ "instructions": { "agents": [] }, "mcp": [], "skills": [] }`，已有文件（插件可能修改过）保持不动。目录整体是可重建的兼容视图/脚手架，不进入应用备份；插件的真实私有数据在 `AI_TOOLBOX_PLUGINS_DATA_DIR`（`<app_data>/plugins/data`）与包目录 `packagesDir` 中，兼容目录内不要保存插件状态。
- **预加载脚本 `opens.js` 与令牌隔离**：宿主用 `bun run --preload opens.js --preload host.js` 启动，`opens.js` 还会预加载到宿主与插件自行启动的 Bun 程序。它在任何插件代码运行前读取 `MAGPIE_LOCAL_KEY`（宿主注入；另有 `AI_TOOLBOX_GATEWAY_HOST_TOKEN`，`host.js` 顶层也会读取并删除）并删除 `MAGPIE_LOCAL_KEY` / `MAGPIE_KEY` 等 Magpie 兼容名，避免插件从 `process.env` 读到或转发内部令牌。对插件自己启动的 Bun 程序，`opens.js` 通过包装 `Bun.spawn` / `Bun.spawnSync` 把 `opens.js` 预加载加到命令行（`withPreload`，已有自己的 preload 时不干预）并注入 `MAGPIE_LOCAL_KEY` 环境变量；拦截 `globalThis.fetch` 与 `node:http(s).request/get`，只在目标是本机回环且端口等于 `MAGPIE_ADDR` 网关端口时，对未显式携带用户认证头（或只带 `magpie` / `magpie-<agent>` 占位 key）的请求追加 `x-ai-toolbox-host-token`（已有真实用户认证头、其他端口/外部来源绝不带，也无法把令牌泄漏给供应商）；并保留 `unsaid()` 对本机网关的 `x-magpie-*` 头、剥离发往外部上游的 `MAGPIE_ONLY` 头。`opens.js` 还会把无实际目标的“打开”命令（`cmd /c start "" ""`、`explorer` 无路径、`open ""`、`xdg-open ""`）静默替换为 no-op，避免插件启动子进程时弹窗打开自己的目录。`host.js` 在 Windows 上垫片 `process.getuid` / `process.geteuid` 返回 `0`，兼容加载期做 POSIX 所有权检查的插件。
- **环境清理**：宿主启动时移除 `BUN_OPTIONS`、`NODE_OPTIONS`、`HTTP_PROXY` / `HTTPS_PROXY` / `ALL_PROXY` / `NO_PROXY`（大小写）以及 `MAGPIE_HTTP_PROXY` / `MAGPIE_HTTPS_PROXY` / `MAGPIE_ALL_PROXY` / `MAGPIE_NO_PROXY`、`MAGPIE_EXE`、`MAGPIE_KEY`、`MAGPIE_LOCAL_KEY`；设置 `DO_NOT_TRACK=1`、`AI_TOOLBOX_PLUGINS_DATA_DIR`、`MAGPIE_ADDR`（实际网关地址）、`AI_TOOLBOX_GATEWAY_HOST_TOKEN` / `MAGPIE_KEY` / `MAGPIE_LOCAL_KEY`（同一进程内宿主令牌）、当前可执行文件路径到 `MAGPIE_EXE`（子进程可据此调用 AI Toolbox CLI），并在解析出应用代理时设置 `MAGPIE_HTTP_PROXY` / `MAGPIE_HTTPS_PROXY` / `MAGPIE_ALL_PROXY`（以及按需透传 `MAGPIE_NO_PROXY`）供 `host.js` 做逐请求代理选择。
- **插件退出拦截（`PluginExit`）**：所有插件共享同一个 Bun 宿主进程，`host.js` 会包装 `process.exit` / `process.reallyExit` / `process.abort` / `process.execve` / `process.kill` / `process._kill`：插件代码调用它们时抛出 `PluginExit`（`err.name === "PluginExit"`、`err.plain === true`、`err.how` 记录调用形式），阻止“一个插件结束整个宿主”；`kill` 仅拦截目标为本进程 / 进程组 / `0` / `ppid` / `-1` 且信号未被进程监听（或不在忽略集合 `SIGCHLD`/`SIGCONT`/`SIGURG`/`SIGWINCH`/`SIGINFO`）的调用，其它 pid 照常转发。加载期（`whileLoading`）触发会立即让该插件加载失败（错误文案含 `called ... while loading, which would end every plugin, so it was left out`）；运行期同一事件循环轮次内被拒超过 `REFUSED_MAX = 1000` 次才走宿主自身的 `leave(1)` 退出；同一插件每 60 秒最多记录一次错误日志。宿主自身的 `leave(code)` 是唯一走后门路径（`leaving` 标志）。
- **未加载插件 / 已登出账号的请求**：`host.js` 对没有插件签入的 provider 抛 `Error("magpie: plugin not loaded for <provider>")`，对请求选中的账号已登出抛 `<provider>: this account is signed out, so its request was not sent`；`gateway_bridge` 将这类错误统一转成 503 `{ error: "plugin_unavailable", message }` 普通非 2xx 回复（不冷却账号、保留网关重试/failover），而不是把它当作宿主故障。
- **加载失败保留上次 tools / search 源（`keepNoted`）**：Bun 宿主 `init` 上报的插件列表中，带非空 `error` 的插件不覆盖既有集合——Rust 侧 `collect_loaded_plugin_sets` 从 `previous_tools` / `previous_searches` 按 `spec` 复制上一次成功加载的 `tools` 与 `search` 集合；成功加载的插件只保留本次实际导出的集合（移除的导出会被丢弃），禁用/卸载的插件不在列表中而自然消失；宿主崩溃/重启不清空缓存。
- **空闲自动休眠（默认关闭）**：`hostIdleSleepEnabled=true` 时，30 秒监控循环在宿主运行且空闲达到 `hostIdleSleepMinutes`（1–1440，默认 10）后停止 Bun 进程，释放常驻内存；后续任意插件请求（`providers` / 推理 `fetch` / 工具 / 签到 / 后台续期等）都会经 `ensure_running` 透明按需唤醒。安全门控：宿主未运行时监控直接返回且不读 SQLite；存在在途请求（`pending` 非空）、处于 `authorize` 成功后 15 分钟的 OAuth 登录宽限期（`callback` / `abort_signin` / 停止 / 重启时清除）、有启用中的 gateway hooks 或有启用中的页面常驻服务（`page.service`）时绝不停止。停止时清空 `loaded_signature` / `loaded_gateway_addr` / `model_tags` / `started_at` 并递增 `generation`，与显式 `stop_idle` 等价。

## 10. 安全与边界

- 不要把 API Key、OAuth token、`plugin-auth.json` 明文写进日志、页面或仓库。
- 页面只能读取声明过的权限；未知 scope 会被后端拒绝。
- Provider 插件与其 `tool` 钩子运行在 Bun 子进程，拥有完整 Node 能力，安装第三方插件前应确认来源可信。
- 中间件运行在 `rquickjs` 沙箱，不能访问网络、文件系统或宿主 API。
- 扩展 Tab 页面是沙箱静态页：`connect-src 'none'`，无 `localStorage`，不能直接读写磁盘或打开 SQLite；文件、数据库与网络能力只能经 `window.aiToolbox` 由宿主校验后执行。
- `aiToolbox.fs` 只能访问用户明确批准（声明式 `fsRoots` 或运行时 `pickDirectory` / `pickFile`）的 grant；撤销 grant、禁用插件或卸载都会立即阻断访问。不要诱导用户授权与插件用途无关的目录。
- `aiToolbox.net.fetch` 只访问 `aiToolbox.net.allowHosts` 中的 host；不要试图用重定向、URL userinfo 或伪造请求头绕过白名单。
- 原生 Webview 是独立 profile 的普通浏览器上下文，不继承宿主 Tauri 权限；它仍会加载远程页面资源，页面内容需自行按不可信输入处理。
- 插件卸载默认保留私有数据与目录 grant；只有显式选择清除数据才会删除 `plugins/data/<plugin>` 与 `extension-grants.json` 中该插件的记录。
- 页面外链 CSP（`aiToolbox.pageCsp`）与 `allow-same-origin` 都默认关闭，必须由用户显式批准；变更策略立即吊销旧页面 token。无头单端口同源模式下服务端与页面打开逻辑都会强制拒绝 `allow-same-origin`，不要试图通过直接改数据库或绕过 `plugin page-policy set` 来启用。
- `input.magpie.notify`、`ctx.notify.send`、`window.aiToolbox.notify.send` 只发送到用户配置的通知渠道，不返回渠道凭据；内部 `/v1/magpie/notify` 只接受本机回环 + `X-AI-Toolbox-Host-Token`，不要把该令牌转发到外部或写入日志。
