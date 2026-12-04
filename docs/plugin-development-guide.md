# AI Toolbox 插件开发指南

本文档面向 **AI Toolbox 插件作者**，完整说明当前支持的全部插件类型、清单规范、运行时契约、安全沙箱、持久化存储与本地调试方式。

AI Toolbox 的插件体系兼容 [Magpie](https://github.com/magpie-community) 插件规范及 OpenCode v1 `auth` 插件格式，并在自定义页面方向上提供多页扩展（`magpie.pages`）、菜单动作（`magpie.actions`）、内嵌面板（`magpie.panels`）、异步网关钩子（`magpie.hooks`）、插件工具到 Streamable HTTP MCP（`/mcp/plugins`）与轻量级隔离持久化存储（`storage:kv` / `storage:files`）。

> 本指南的核心内容同样内嵌于 AI Toolbox 的内置 **`ai-toolbox` Skill**（Skills Tab 内置项，默认同步到 Universal 目录并随应用版本自动更新），方便 AI Coding Agent 在开发插件时直接查阅。

---

## 1. 插件类型总览

一个插件（npm 包、`github:owner/repo`、本机目录或单个 `*.middleware.js` / `*.middleware.mjs` / `*.gateway.js` / `*.gateway.mjs` 文件）可以提供以下一种或多种能力：

| 类型 | `kind` | 运行引擎 | 启动时机 | 典型用途 |
|---|---|---|---|---|
| **Provider 渠道插件** | `provider` | 按需 Bun 单子进程（`1.4.2` + SHA-256 校验） | 仅在安装/使用 Provider 插件时按需下载并启动 | 接入第三方订阅/OAuth 渠道、多账号额度/签到、自动续期、模型发现与流式转发 |
| **Gateway 中间件插件** | `middleware` | 进程内 `rquickjs`（QuickJS-NG 沙箱） | 零外部依赖，网关热路径按需执行 | 请求改写、参数覆盖、模型重定向、系统提示词注入、敏感词过滤、SSE 帧改写、`onAccount` 账号过滤、用量观测 |
| **Gateway 异步钩子** | `middleware` | 按需 Bun 宿主内窄版异步钩子 | 首次请求或 `gatewayStates` 诊断时按需启动 | `onRequest` / `onResponse` 观测与请求改写、`onSignIn` 登录失效通知、跨步骤诊断 |
| **自定义页面插件** | `page` | 按需本机静态微服务器（`127.0.0.1:0`）+ 沙箱 `<iframe>` | **纯页面插件不启动 Bun**；仅当插件含代码入口（`main`/`exports`）且页面声明 `service` 时按需拉起 Bun | 在「插件中心」左侧菜单注册自定义页面（数据看板、分享卡片、工具页、内嵌 Chat 等） |
| **菜单动作 / 内嵌面板** | 随页面 / `panels` | 宿主菜单 + 页面 Bridge / 沙箱 `<iframe>` | 页面打开或宿主插槽渲染时 | 从渠道/Agent 菜单打开插件页；在渠道或设置页嵌入轻量面板 |
| **插件工具（MCP）** | 随 Provider 入口 | 按需 Bun 宿主 + 网关 MCP 服务端 | 首次 `tools/list` / `tools/call` 时按需启动 | 把插件 `tool` 钩子暴露给任意 Agent |
| **复合插件** | `both` / 任意类型 + `pages` | 按需组合 | 各自独立按需触发 | Provider 插件顺带提供统计/设置页，或同时提供 Provider、Middleware 与工具 |

> **如何接入 CLI**：Provider 插件登录账号后，用户可在「插件中心 → 渠道与账号 → 添加到 CLI」或任意支持的 CLI Tab 中点击「从插件导入」，一键同步到 **16 个 Coding CLI**（Claude Code、Claude Desktop、Codex、Grok、Kimi、Gemini CLI 走网关接管并支持单账号/自动轮询策略；ZCode、WorkBuddy、CodeBuddy、OpenCode、OpenClaw、Pi、Oh My Pi、OMO Native、Hermes、DSH 走直连插件路由并固定自动轮询；Antigravity CLI 仅支持 Google 官方 OAuth，不支持自定义供应商）。同时本机网关自动暴露：
> - `GET /plugin/<provider_id>/v1/models`、`GET /plugin/<provider_id>/v1beta/models`
> - `POST /plugin/<provider_id>/v1/chat/completions`
> - `POST /plugin/<provider_id>/v1/responses`、`POST /plugin/<provider_id>/v1/responses/compact`
> - `POST /plugin/<provider_id>/v1/messages`、`POST /plugin/<provider_id>/v1/messages/count_tokens`
> - `POST /plugin/<provider_id>/v1beta/...:generateContent` / `:streamGenerateContent`

### 1.1 能力矩阵与兼容性提示

安装时宿主会探测并持久化 `contributions`：`hasHooks` / `hooksEntry`、`hasPanels`、`hasActions`、`hasReplaces`、`hasAgent`、`hasPrivacyModels` 与 `unsupportedFeatures`。

- `hooks`、`panels`、`actions` 与合法 `magpie.privacyModels` launcher 已接入宿主。
- `replaces`、`agent` 仍属本版本不消费的能力，会按固定顺序进入 `unsupportedFeatures`；`privacyModels` 只有在非空声明无法解析成 `{command,args}` launcher 时才进入该列表。
- 安装成功但存在 `unsupportedFeatures` 时，插件中心显示 warning 胶囊并逐项提示，不会静默失效。
- 如果包只声明了未消费能力、又没有 provider/middleware/hooks/page/panel 入口，安装失败并在错误信息里点名这些能力。

---

## 2. 安装来源与本地调试

在「插件中心 → 安装插件」弹窗中支持 4 种输入：

1. **npm 包名**：`@scope/pkg`、`@scope/pkg@1.2.3`、`my-plugin`
2. **GitHub 仓库**：`github:owner/repo` 或 `github:owner/repo#branch`
3. **本机插件目录**：绝对路径（如 `D:\dev\my-plugin`、`/Users/me/my-plugin`）或 `file://` URL
   - 本机目录为**原地引用**，AI Toolbox 不会复制或删除你的源码目录；
   - 修改 `package.json` 或页面 HTML/JS 后，点击侧边栏底部的刷新按钮或页面顶栏的「重新加载」即可生效；
   - **纯页面插件与纯中间件插件走本机目录安装时完全不依赖 Bun**。
4. **单文件中间件**：直接传入 `*.middleware.js`、`*.middleware.mjs`、`*.gateway.js` 或 `*.gateway.mjs` 文件路径（网关进程内 `rquickjs`）。
5. **单文件异步钩子**：直接传入 `*.hooks.js`、`*.hooks.mjs`、`*.hooks.ts` 或 `*.hooks.mts` 文件路径（按需 Bun 宿主）。两类后缀绝不重叠。

---

## 3. 自定义页面插件（`magpie.page` / `magpie.pages`）

自定义页面插件会在「插件中心」可折叠左侧菜单栏的「**插件页面**」分组中注册入口；右侧区域提供 `42px` 轻上下文栏，下方 **100% 全画布**渲染你的 HTML 页面。

### 3.1 `package.json` 声明

**单页（100% 兼容 Magpie 社区规范）：**

```json
{
  "name": "@your-scope/page-demo",
  "version": "0.1.0",
  "description": "Demo custom page plugin",
  "magpie": {
    "icon": "page/icon.svg",
    "summary": {
      "zh": "示例自定义页面插件",
      "en": "Demo custom page plugin"
    },
    "permissions": [
      "usage:summary",
      "usage:day",
      "providers:list",
      "storage:kv",
      "storage:files"
    ],
    "page": {
      "title": "Demo Page",
      "titles": {
        "zh": "示例页面",
        "en": "Demo Page"
      },
      "file": "page/index.html",
      "icon": "page/icon.svg",
      "keepAlive": false
    }
  }
}
```

**多页扩展（AI Toolbox 支持单个插件在左侧注册多个菜单项）：**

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
        "icon": "pages/overview/icon.svg",
        "keepAlive": true
      },
      {
        "id": "tools",
        "title": "Tools",
        "titles": { "zh": "实用工具", "en": "Tools" },
        "file": "pages/tools/index.html"
      }
    ]
  }
}
```

#### 字段说明

| 字段 | 必填 | 说明 |
|---|---|---|
| `id` | 否 | `magpie.page` 默认为 `"default"`；`magpie.pages` 未填时自动从标题/文件名生成唯一 slug |
| `title` | 建议 | 默认标题（无匹配语言时展示） |
| `titles` | 否 | 按语言码映射（如 `zh` / `zh-CN` / `en`） |
| `file` | **是** | 相对插件根目录的 `.html` / `.htm` 路径，禁止绝对路径或 `..` 逃逸 |
| `icon` | 否 | 相对插件根目录的图标文件（支持 `.svg`/`.png`/`.jpg`/`.jpeg`/`.webp`/`.ico`，最大 `256 KiB`）。不填时自动按品牌名匹配内置图标，再无匹配则在左侧栏渲染**圆角方框 + 菜单首字**（折叠后只留该单图标 + Tooltip） |
| `keepAlive` | 否 | 默认 `false`（切换管理 Tab 或切离 `/plugins` 后保留状态，后台闲置 **10 分钟**自动回收释放内存并吊销静态 Token）；设为 `true` 则持续保活直到插件禁用/卸载 |
| `service` | 否 | 可选 `{ "port": 18080, "option": "port" }`。**仅对包含 `main`/`exports` 宿主入口的插件生效**（纯页面插件会被安全门禁强制忽略，防止任意探测本机端口）；生效时 CSP 额外放行 `http://127.0.0.1:<port>` 与 `ws://127.0.0.1:<port>`，打开页面时按需拉起 Bun 宿主 |

#### 菜单动作（`magpie.actions`）

动作必须由带页面的插件声明，触发后会打开插件页面：

```json
{
  "magpie": {
    "page": { "title": "Demo", "file": "page/index.html" },
    "actions": [
      { "id": "open-dashboard", "menu": "provider", "title": "Open dashboard", "titles": { "zh": "打开看板" } }
    ]
  }
}
```

- `id` 必须匹配 `^[a-z0-9][a-z0-9-]{0,39}$`，重复 id 只保留第一条；`menu` 只接受 `provider` / `agent`；最多 8 条。
- 当前宿主在渠道头部派发 `menu: "provider"` 的动作；页面通过 `magpie.onAction(fn)` 接收 `{ id, provider }` 或 `{ id, agent: { id, name } }`。
- 动作只在该页面完成 Bridge 握手后派发；重新打开页面不会重放旧动作。

#### 内嵌面板（`magpie.panels`）

```json
{
  "magpie": {
    "panels": [
      { "id": "provider-status", "slot": "provider", "title": "Status", "file": "panels/status.html" }
    ]
  }
}
```

- `slot` 只接受 `provider` / `settings` / `usage` / `agents`；当前宿主挂载 `provider`（渠道头部）与 `settings`（插件运行时设置页）。
- `file` 必须是插件根目录内的 `.html` / `.htm`；未填 `id` 时生成 `<slot>-<序号>`；最多 8 个面板。
- 面板没有本地服务（CSP `connect-src 'none'`），token 作用域为 `panel:<panel_id>`；Bridge 自动上报文档高度，宿主把面板高度限制在 `80–720 px`、默认 `220 px`。

> **安全边界说明**：
> - 每个页面的静态根目录严格限定在 `file` 所在的父目录内；HTML 与 `.svg` 均下发严格 CSP（含显式 `http://127.0.0.1:<port>/_plugin/<token>/` 来源，兼容 macOS WKWebView 与 Windows WebView2）。
> - 页面运行在 `<iframe sandbox="allow-scripts">` 中，无法触碰 `__TAURI__`、文件系统或外网；若 iframe 内部发生自我跳转（如外链导航），宿主会立即检测并断开 Bridge 保护数据安全。
> - 兼容边界：`magpie.actions`、`magpie.panels`、`magpie.hooks` 与合法的 `magpie.privacyModels` launcher 已实现；`replaces`、`agent` 仍未消费，无法解析的 `privacyModels` 声明也会在安装记录的 `contributions.unsupportedFeatures` 中明确提示。

### 3.2 页面 Bridge API（`_magpie/bridge.js`）

在页面 HTML 中引入宿主虚拟挂载的桥接脚本（`window.aiToolboxPlugin` 为 `window.magpie` 的完整别名）：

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
        const summary = await window.magpie.read("usage:summary", { period: "7d" });

        // 需要声明 "storage:kv" 权限
        const visits = ((await window.magpie.storage.get("visits")) ?? 0) + 1;
        await window.magpie.storage.set("visits", visits);

        window.magpie.onTheme((nextTheme) => {
          console.log("Theme changed:", nextTheme.dark, nextTheme.lang);
        });

        window.magpie.onVisibility((visible) => {
          if (visible) {
            // 页面重新回到前台时刷新数据
          }
        });

        document.getElementById("app").textContent =
          `近 7 天调用 ${summary.calls} 次，访问次数 ${visits}，主题: ${theme.dark ? "暗色" : "亮色"}`;
      })();
    </script>
  </body>
</html>
```

#### 全部 Bridge 方法与属性

| API | 说明 |
|---|---|
| `await magpie.ready` | 等待宿主握手完成（超时 `10000ms`），返回 `{ dark, lang, tokens }` |
| `magpie.theme` / `magpie.onTheme(fn)` | 当前主题快照及亮/暗/系统主题或语言切换时的实时回调 |
| `magpie.visible` / `magpie.onVisibility(fn)` | 当前页面是否前台可见（切 Tab 或切离 `/plugins` 模块时均实时触发） |
| `magpie.context` | 页面上下文 `{ pluginId, pageId }` |
| `magpie.service` | 若含宿主入口且声明了 `service`，为本地服务 URL（如 `http://127.0.0.1:18080/`），否则为 `""` |
| `magpie.onAction(fn)` | 接收 `magpie.actions` 菜单动作：`{ id, provider }` 或 `{ id, agent: { id, name } }`；页面握手完成后才派发 |
| `await magpie.options.get()` / `set(obj)` | 读写当前插件自己的持久化配置对象（纯页面插件保存不会重启 Bun；保存失败会正常 reject） |
| `await magpie.read(name, params?)` | 只读查询宿主数据（需在 `magpie.permissions` 声明，见 3.3） |
| `await magpie.image.copy(png)` | 将 PNG `Blob` / `ArrayBuffer` / `Uint8Array` 或 base64/DataURL（最大 `20 MiB`、`8192×8192`）写入系统剪贴板 |
| `await magpie.image.save(png, filename?)` | 保存 PNG 到系统下载目录（自动清洗文件名、防重名覆盖），返回 `{ path }` |
| `await magpie.openPlugin(packageName)` | 唤起主窗口「安装插件」弹窗并预填包名（需用户确认，绝不静默安装） |
| `await magpie.storage.get(key)` | 读取插件私有 KV 值（不存在返回 `null`；需 `storage:kv` 权限） |
| `await magpie.storage.set(key, value)` | 写入插件私有 KV 值（JSON；需 `storage:kv` 权限） |
| `await magpie.storage.delete(key)` | 删除键并返回布尔值 `boolean`（需 `storage:kv` 权限） |
| `await magpie.storage.list(prefix?)` | 返回按字典序排序的匹配键数组 `string[]`（需 `storage:kv` 权限） |
| `await magpie.storage.clear()` | 清空当前插件全部 KV（需 `storage:kv` 权限） |
| `await magpie.files.readText(path)` | 读取私有目录 UTF-8 文本，返回 `string`（需 `storage:files` 权限） |
| `await magpie.files.writeText(path, text)` | 写入 UTF-8 文本（自动建父目录、原子写），返回 `{ size }`（需 `storage:files` 权限） |
| `await magpie.files.readBytes(path)` | 读取二进制文件，返回 standard base64 `string`（需 `storage:files` 权限） |
| `await magpie.files.writeBytes(path, base64)` | 写入 base64 二进制文件，返回 `{ size }`（需 `storage:files` 权限） |
| `await magpie.files.list(dir?)` | 列出目录条目 `Array<{ name, path, isDir, size, modifiedAt }>`（需 `storage:files` 权限） |
| `await magpie.files.stat(path)` | 返回 `{ exists, isDir, size, modifiedAt }`（需 `storage:files` 权限） |
| `await magpie.files.delete(path)` | 删除文件或子目录，返回 `boolean`（需 `storage:files` 权限） |
| `magpie.error(err)` | 主动上报致命错误触发错误边界（Bridge 自动忽略沙箱内 `localStorage`/`sessionStorage` 的 `SecurityError` 与浏览器扩展脚本错误） |

#### 自动主题变量（`--magpie-*`）

Bridge 自动同步 `document.documentElement.dataset.theme`（`"light"` / `"dark"`）、`color-scheme` 以及以下 CSS 变量，并注入低优先级 `:where()` 基础样式：

- `--magpie-bg`（页面底色）
- `--magpie-fg`（主文本色）
- `--magpie-card`（容器表面色）
- `--magpie-line`（边框分割线）
- `--magpie-muted`（次要文本色）
- `--magpie-accent` / `--magpie-accent-fg`（主强调色与前景色）
- `--magpie-font`（宿主正文字体栈）
- `--magpie-code`（宿主等宽字体栈）

### 3.3 权限白名单与持久化存储配额（`magpie.permissions`）

所有权限均在 Rust 后端强制校验，默认零权限：

| Permission | 说明与契约 |
|---|---|
| `usage:summary` | 参数 `{ period?: "today" \| "7d" \| "30d", days?: number }`；返回 Magpie 标准结构 `{ period, since, calls, errors, input, output, cacheRead, cacheWrite, cost, models: [{ model, calls, input, output, cost }] }`（附 `requests`/`totalTokens` 兼容别名） |
| `usage:day` | 参数 `{ date?: "YYYY-MM-DD", from?: "YYYY-MM-DD" \| "all", tz?: string }`；返回 Magpie 标准 `Day` 结构 `{ from, date, today, calls, errors, input, output, cacheRead, cacheWrite, reasoning, cost, unpriced, cacheUnknown, agents: [...], moreAgents?, days: [...], icons, currency, rate }`（其中 `days` 为截至查询日的 53 周热力图数据） |
| `providers:list` | 返回非敏感摘要 `Array<{ id, name, cliKey, enabled }>`（**绝不暴露任何 API Key / Token / Header / 账号凭据**） |
| `storage:kv` | 隔离存储于 `<app_data>/plugins/data/<slug>-<hash8>/kv.json`；key ≤ `256` 字符，单值 ≤ `1 MiB`，总计 ≤ `20 MiB`，原子写 + `sync_all` |
| `storage:files` | 隔离存储于 `<app_data>/plugins/data/<slug>-<hash8>/files/`；拒绝 `..` / 绝对路径 / `\` / `:` (NTFS ADS) / Windows 保留名 / 符号链接、深度 ≤ `16` 层；单文件 ≤ `20 MiB`，总计 ≤ `200 MiB` |

> **卸载数据策略**：卸载插件时**默认保留** `<app_data>/plugins/data/<slug>-<hash8>/` 防止重装丢数据；用户可在卸载确认弹窗手动勾选「同时删除该插件保存的本地数据（KV 与文件）」一并清理。

---

## 4. Gateway 中间件插件（`magpie.middleware` / `magpie.gateway`）

中间件运行在网关进程内 `rquickjs` 沙箱中，与 Magpie 中间件契约对齐。

### 4.1 声明方式

1. **单文件形式**：命名为 `*.middleware.js`、`*.middleware.mjs`、`*.gateway.js` 或 `*.gateway.mjs` 的 ESM 文件。
2. **包目录形式**：在 `package.json` 中声明 `magpie.middleware`（或别名 `magpie.gateway`）：

```json
{
  "name": "@your-scope/middleware-demo",
  "version": "0.1.0",
  "magpie": {
    "middleware": "./index.mjs",
    "summary": { "zh": "示例网关中间件", "en": "Demo gateway middleware" }
  }
}
```

### 4.2 导出 Hook 与运行契约

```js
// 可选：限定 onEvent 只拦截特定 SSE 事件名
export const events = ["content_block_delta", "message_delta"];

export function onRequest(body, ctx) {
  // ctx.protocol: "anthropic" | "chat" | "responses" | "gemini"
  // ctx.sourceProtocol: 入站来源协议；onProvider 的 ctx.protocol 是转换后的目标协议
  // ctx.agent: CLI 标识（如 "claude" / "codex" / "grok" / "gemini" 等）
  // ctx.caller: { agent, name, via }，来自 x-magpie-caller-* 或由路由合成
  // ctx.headers: 只读入站请求头（键名小写，已剔除鉴权/凭据/传输控制头）
  // ctx.model / ctx.stream / ctx.path / ctx.options / ctx.state（同一次请求内跨 Hook 共享）
  // 支持限流且自动脱敏的 console.log / console.warn / console.error / console.debug
  // 返回新对象替换 body，或调用 ctx.reject(400, "reason") 直接拒绝请求
  // ctx.setHeader / ctx.deleteHeader 在这里是请求级头改写，作用于所有上游尝试
  return body;
}

export function onProvider(body, ctx) {
  // 协议转换之后、每次尝试发送给上游前触发（ctx.provider: { id, name, account, model }）
  // 这里的 ctx.setHeader / ctx.deleteHeader 只作用于当前 attempt
  return body;
}

export function onAccount(account, ctx) {
  // account: { ref, provider, name, kind, model }
  // kind 是上游渠道/账号类型，不是调用方 CLI
  // ref 是每中间件隔离的 HMAC 匿名标识；只有返回 { skip: true } 才跳过该账号
  // 全部候选都被跳过时请求失败或切下一个供应商，不会静默回退原账号
  if (account.kind === "codex" && account.model === "blocked-model") {
    return { skip: true };
  }
}

export function onEvent(event, ctx) {
  // SSE 流式帧处理（同一流内复用已编译模块与 ctx.state，不逐帧重编译）
  // 返回新对象原地替换、返回 null 丢弃、返回 undefined 保持原样
  // 替换保留原始帧结构，不会凭空插入 event: message；: keepalive 直接透传
  return event;
}

export function onResponse(body, ctx) {
  // 非流式完整响应体改写
  return body;
}

export function onUsage(row, options) {
  // 异步用量观测回调（1024 容量队列，不阻塞主链路）
  // 常驻单 Runtime，保留模块顶层状态；row 包含 Magpie 标准字段：
  // time, operation, agent, provider, providerAccount, model, requested, served,
  // input, output, cacheRead, cacheWrite, reasoning, ms, ttftMs, status, errType,
  // kind, rejected, tries, cost
}
```

### 4.3 沙箱硬性约束

- **资源上限**：单次调用 `32 MiB` 内存、`512 KiB` 调用栈；模块加载 `1000 ms`、`onRequest`/`onProvider`/`onAccount`/`onResponse`/`onUsage` 上限 `250 ms`、`onEvent` 上限 `50 ms`。
- **禁止篡改 `stream`**：`onRequest` / `onProvider` 若新增或修改顶层 `stream` 字段，改动会被立刻回滚并计入错误统计。`onProvider` 运行在协议转换之后，`stream` 同样受保护。
- **受控请求头读取**：`ctx.headers` 是只读对象，键名统一小写；鉴权、凭据、Cookie 与传输控制头在进入 JS 前已剔除（包括 `authorization`、`x-api-key`、`x-goog-api-key`、`cookie`、`host`、`content-length`、`connection`，以及任何名字含 `token` / `secret` / `api-key` / `apikey` / `password` / `credential` / `auth` 的头）。
- **受控请求头改写**：`ctx.setHeader(name, value)` / `ctx.deleteHeader(name)` 只在 `onRequest` 与 `onProvider` 提供。`onRequest` 的改写作用于该请求的所有上游尝试；`onProvider` 的改写只作用于当前 attempt。受限头名或非法值会被拒绝并记一次 failure，钩子继续执行（fail-open）。
- **与 `chat.headers` 的区别**：Provider 插件的 `chat.headers` 由插件作者在自己的 `fetch` 中追加请求头，运行在 Bun 宿主；`ctx.setHeader` / `ctx.deleteHeader` 由网关侧 `magpie.middleware` 改写任意上游尝试的请求头，两者互不替代，也不能用来覆盖真实凭据头。
- **协议字段**：`ctx.protocol` 始终与传入该钩子的 `body` 实际协议一致；`onProvider` 在协议转换后运行，所以它看到的就是目标协议。`ctx.sourceProtocol` 是入站来源协议。
- **Fail-open**：除显式 `ctx.reject(400..599, message)` 外，超时、抛错或非法返回值均自动放行原请求。
- **仅允许包内相对 import**：无 `node_modules` 解析与网络 IO，第三方工具库请提前打包进入口文件。
- **日志**：沙箱提供限流的 `console.*`；每次调用最多 20 行、每行 2000 字符，写入前自动脱敏，「运行时与日志」面板每分钟最多 60 行。

### 4.4 `onAccount` 账号过滤

`onAccount(account, ctx)` 在网关选出候选账号后、真正发送前执行：

- `account` = `{ ref, provider, name, kind, model }`。`kind` 是上游渠道/账号类型，不是调用方 CLI；`ref` 是 16 字节 hex 的 HMAC-SHA256 匿名标识，按「中间件 + provider + 账号 key」隔离，同一账号在不同中间件里得到不同 `ref`，不能反推账号 key。
- 只有返回对象且 `skip === true` 才跳过该账号；网关继续尝试其它候选。**全部候选都被跳过时不会静默回退原选号**，请求会失败或切换到下一个供应商。
- `null` / `undefined` / 抛错 / 超时 / 其它返回值一律 fail-open。
- 401 / 429 触发的自动切号同样先经过 `onAccount`，被跳过的账号不会因重试再次被选中。
- 同一请求的后续钩子可以通过 `ctx.account` 读到这次 `onAccount` 看到的账号对象；非插件 API-Key 的普通供应商尝试会清空 `ctx.account`。
- HMAC 密钥保存在 `<app_data>/plugins/account-ref.key`（32 字节 hex，首次创建、已有绝不覆盖）；读不到时退化为本次运行的随机密钥。

### 4.5 异步 `magpie.hooks`（Bun 宿主）

单文件 `*.hooks.{js,mjs,ts,mts}`，或 `package.json` 的 `magpie.hooks`（字符串入口、`{ entry | path }` 对象、或 `true` 自动探测）。它和 `magpie.middleware` 是两套引擎：

| | `magpie.middleware` | `magpie.hooks` |
|---|---|---|
| 引擎 | 网关进程内 `rquickjs` | 按需 Bun 宿主 |
| 位置 | 请求主链路，同步 | 网关前后异步钩子 |
| 单次预算 | `250 ms`（`onEvent` `50 ms`） | `gatewayTimeoutMs` 100–30000 ms（默认 1000） |
| 整链预算 | — | 2–10 s（单钩子配置更大时按其超时，最多 30 s；不含首次启动 Bun） |
| 失败行为 | fail-open | fail-open |
| 文件后缀 | `*.middleware.js` / `*.gateway.js` | `*.hooks.*` |

```js
export function onRequest(body, ctx) {
  // ctx: { protocol, model, stream, path, agent, session, origin, kind, cwd,
  //        query, caller, options, state, signal, report }
  // origin: "local" | "remote"；kind: "subagent" | ""
  // cwd: 请求方工作目录；query: 从用户消息提取的真实查询，而不是 URL query
  // 返回对象替换请求体；返回 undefined 保持原样。
  // 顶层 stream / tools / tool_choice / function_call / functions / toolConfig / model 不允许改。
  return body;
}

export function onResponse(reply, ctx) {
  // ctx.success、ctx.request（请求体）、ctx.origin / kind / cwd / query。返回值不会被采用。
  // 用于观测、审计或外部记录；不要在这里尝试改写客户端响应。
}
```

- 遵循 Magpie 上游契约，模块必须至少导出 `onRequest` 或 `onSignIn`（宿主加载时会校验，缺失即报 `magpie.hooks exports no onRequest`）。仅需 `onResponse` 观测时，请同时导出空操作 `export function onRequest() {}`。
- `magpie.hooks` 入口必须位于插件目录内；相对路径中的反斜杠 `\` 会先规范化为 `/`，随后拒绝绝对路径、`..` 与逃逸符号链接。
- `onRequest` 的整条链预算为 2–10s（有钩子配置更大的 `gatewayTimeoutMs` 时按该钩子超时，最多 30s）；网关等待 begin 的上限为 30s。首次启动 Bun（含冷下载）在该预算之外，但会阻塞本次请求直到宿主就绪。
- `finish` / `close` 在后台执行，绝不阻塞客户端响应；`finish` 的 RPC 超时为 35s，与 `onResponse` 钩子链最大预算对齐。
- **流式 SSE 回复也会触发 `onResponse`**：网关对 SSE 正文做最多 8 MiB 的有界聚合，客户端 EOF 先返回，聚合完成后在后台调用 `onResponse`。超过上限、非 JSON 正文或早失败时退回 `close`，不会为了钩子阻塞或无限缓存。
- 每个钩子可以设置 `options.gatewayTimeoutMs`（100–30000，默认 1000）。整链预算是各钩子超时之和，clamp 2–10s；单个钩子配置超过 10s 时按它自己的超时。
- Rust 侧还会兜底回滚被改写的顶层 `stream`；`tools` / `tool_choice` / `function_call` / `functions` / `toolConfig` / `model` 的改动会被宿主拒绝并计为失败。
- 同时最多 128 个 run，闲置 15 分钟回收；`GatewayHookRun` 的 Drop 会兜底 `close`。
- `ctx.report(code, bytes?)` 只接受固定诊断码（`ready` / `empty` / `unbound` / `unauthorized` / `unavailable` / `invalid` / `skipped`）和 ≤32 KiB 的字节数；异常文本、查询、凭据不会进入诊断。
- 渠道账号返回 `401` 且带 `x-magpie-sign-in: expired` 时，按「provider + account」去重触发一次 `onSignIn({ provider, providerName, account, state: "signed-out" })`；同一账号在后续请求成功前不会重复通知，事件只含标识。
- `gatewayStates` 由宿主提供，`aitoolbox plugin hooks` 读取 `calls` / `failures` / `avgMillis` / `lastOutcome` / `lastBytes`；Bun 未运行时返回空表。
- 纯 `magpie.hooks` 包（无 provider entry）归为 middleware kind，但只会被 Bun 宿主加载，不要写成 `magpie.middleware`。

### 4.6 执行顺序、热重载与模块状态

- 中间件按已安装插件的 `sortOrder` 升序执行；没有显式排序的插件排在已排序插件之后，并保持安装顺序。可在「插件中心 → 运行时设置」拖拽，或执行 `aitoolbox plugin reorder <id>...`（`#1` 最先执行），调整后立即重载运行时。
- 本地目录插件的入口与相对 import 文件每秒最多比对一次 mtime/size，检测到变化后约 1 秒内自动热重载；`package.json` 的清单/权限/Provider 列表变化仍建议显式 reload。
- 请求钩子使用常驻 worker 运行时，模块顶层状态在运行期间跨请求保留；`onUsage` 使用单常驻 Runtime 保留顶层状态，`plugin reload` 保留仍存在插件的历史统计。
- `console.*` 日志自动脱敏并限流（单次 20 行、每行 2000 字符、面板每分钟 60 行），可在「运行时与日志」面板和 `aitoolbox plugin logs` 查看。

### 4.7 网关请求明细里的插件改写

插件相关诊断只存在于 JSONL 请求详情，不进入 SQLite 摘要：

- Body tab 最多展示三段：收到（`request_body`）、实际发出（`upstream_request_body`，整流/协议转换/中间件改写后）、插件最终发出（`plugin_request_body`，Bun 宿主捕获的 `wire_request.body`）。只有与相邻段不同才显示。
- 「请求记录」段列出改写来源：`plugin_middleware_request` / `plugin_middleware_provider` / `plugin_middleware_response`（`rquickjs` 中间件三阶段）；`plugin_provider_fetch`（宿主真实发出的 URL/headers/body 与网关构造的请求有实质差异）；异步 `magpie.hooks` 的请求改写显示为 `magpie.hooks`。
- Headers tab 的「发往上游请求头（已脱敏）」来自 `upstream_request_headers`：`authorization` / `x-api-key` / `x-goog-api-key` / `cookie` / `*_token` / `*-api-key` 等敏感头会脱敏。认证头由宿主重新注入，不参与 `plugin_provider_fetch` 的差异判定。

---

## 5. Provider 渠道插件（兼容 Magpie / OpenCode v1 `auth`）

Provider 插件跑在按需启动的 Bun 宿主子进程中（宿主进程环境自动注入 `AI_TOOLBOX_PLUGINS_DATA_DIR` 指向官方插件数据根目录）：

- `package.json` 通过 `main` 或 `exports` 导出插件模块，可在 `magpie.providers` 中声明 provider ID 列表；
- 宿主完整支持：
  - **登录方式**：`authorize`（浏览器 OAuth / Device Code）、`callback`、`apiKey`、`importFiles`；
  - **账号生命周期**：`validate`、`check`、`usage`、`checkin`、`signOut`、`refresh`（支持 `refreshLead` 与 `keepAlive`）；
  - **后台自动化**：
    - **OAuth 后台定时续期**：接入 `auth_refresh` 共享调度器（启动 90 秒首轮 + 每 15 分钟检查），只对临近过期的已启用 OAuth 插件账号按需续期（无临期账号不拉起 Bun）；
    - **可选每日自动签到**：用户在「渠道与账号」为支持 `auth.checkin` 的账号开启「自动签到」后，按自然日（优先遵循 `until`，否则按北京时间次日 0 点）自动执行一次，失败后 30 分钟低频重试；
  - **声明式选项**：`auth.options` 布尔开关会持久化到 SQLite，重启自动回显；
  - **协议映射（`npm` → 网关目标协议）**：
    - `@ai-sdk/anthropic`、`@ai-sdk/google-vertex/anthropic` → Anthropic Messages
    - `@ai-sdk/openai`、`@ai-sdk/azure` → OpenAI Responses
    - `@ai-sdk/openai-compatible`、`@ai-sdk/openrouter`、`@ai-sdk/deepseek`、`@ai-sdk/xai`、`@ai-sdk/github-copilot` → OpenAI Chat
    - `@ai-sdk/google`、`@ai-sdk/google-vertex` → Gemini Native
- **凭据隔离**：账号真实凭据保存在 `<app_data>/plugins/plugin-auth.json`（`0600` 权限，排他锁保护）；网关发送请求前自动剥离占位认证头，仅由 Bun 宿主按选中账号注入真实凭据；stdout/stderr 日志自动脱敏。

### 5.1 模型与账号保真字段

`provider.models(models, ctx)` 返回的模型可声明：

```js
{
  "my-model": {
    name: "My Model",
    api: {
      npm: "@ai-sdk/openai-compatible",
      url: "https://api.example.com/v2",
      id: "vendor-model-id",
    },
    capabilities: { output: ["text"], input: { text: true, image: true } },
    limit: { context: 128000, output: 8192 },
  },
}
```

- `api.url` 优先于 provider 的 `api` 基址；`api.id` 是厂商模型 id：当它不同于公开的 `id` 时，网关会把 `api.id` 作为真正发往上游的模型 ID（除非用户在渠道里显式配置了模型映射）；`api.npm` 优先于 provider 默认 npm。
- `capabilities.output` 未声明时视为可对话；声明后必须含 `text` 才会出现在聊天 CLI 的模型列表。非对话模型仍保留在插件模型列表，并显示「非对话」徽标，不会静默消失。
- `accounts[].models` 支持按账号返回模型列表；`auth.single: true` 表示渠道只允许一个账号；`Single` 策略下「添加到 CLI」按被固定账号的列表收窄。
- `auth.keepAlive` / `refreshLead` 决定后台续期与提前量（缺失按 15 分钟）；`auth.rotating` 表示 refresh token 一次性，不跨机器复制。
- `followAppProxy` 开启时，当前实现只透传应用设置里的**自定义 HTTP/HTTPS 代理地址**；`providers` 使用 `{ proxies: { provider: { account: proxy } } }`，`usage` / `checkin` / `check` / `keepSignedIn` 使用 `proxy` 字段。应用处于**系统代理**模式时不会被 Bun 原生读取，此时等同直连。
- 网关 `ctx.caller` 优先解析 `x-magpie-caller-agent` / `name` / `via`，否则由 CLI 路由合成；插件 `fetch` 会从 `x-magpie-session` / `x-claude-code-session-id` / `x-session-id` / `session_id` 提取 `session`。

### 5.2 账号级 401 / 429 与配额感知轮询

- `401` + `x-magpie-sign-in: expired`：宿主判定凭据失效，冷却 300 秒并在 `AutoRotate` 下切号。
- 其它 `401`：网关调用宿主 `reload` RPC 清该账号缓存后同账号重试一次；绝不重启 Bun 宿主。
- `429`：`Retry-After`（秒数或 HTTP-date，clamp 5–3600，缺失 60 秒）冷却该账号；`AutoRotate` 最多切换 4 次，全部冷却时原样返回 429。
- 配额感知选号只看已持久化 `quota`：`used` 是 0–100 的百分比，`limit` 是窗口额度数量（不是 `used` 的分母）；`used >= 100` 且未标 `aside: true`、`resetsAt` 未过的窗口，或没有窗口时 `balance <= 0`，才把该账号降权。全部耗尽时仍回退全部候选。

### 5.3 插件工具（`tool` 钩子）与 MCP

Provider 插件入口可以导出 OpenCode 的 `tool` 钩子；宿主把它们聚合为 Streamable HTTP MCP：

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

- 工具名匹配 `^[A-Za-z0-9_-]{1,48}$`，且必须有 `execute` 函数。
- `args` 支持 zod shape、zod object 或 JSON Schema。
- MCP 名称为 `<插件短名>_<工具名>`：短名去掉 scope/版本/git ref 和常见前缀/后缀，清洗到 `[A-Za-z0-9_-]`，最多 24 字节；全名最多 64 字节（UTF-8 边界截断），重名追加 `_2` / `_3`。
- 端点 `/mcp/plugins`（别名 `/mcp/magpie/tools`）支持 `initialize` / `ping` / `tools/list` / `tools/call`；notification 202、`DELETE` 204、其它方法 405，请求体上限 4 MiB。
- 这两个端点只接受本机 loopback 连接：即使网关监听 `0.0.0.0`，来自局域网的请求也会被拒绝并返回 `403 {"error":"loopback_only"}`，因为工具在 Bun 宿主内拥有本机完整能力。
- `tools/call` 在 Bun 宿主执行（55s 超时），结果包成 MCP `content` + `isError`；不经过 provider、不计 token。
- `aitoolbox plugin tools` 查看端点与工具；`aitoolbox plugin sync-tools-mcp`（L1）创建/刷新中央 `ai-toolbox-plugins` HTTP server 并触发 MCP 同步。
- 没有启用的 Provider 插件时工具表为空且不会拉起 Bun；工具拥有完整 Node 能力，只安装可信插件。

---

## 6. 图标声明与内置品牌映射

插件在 `package.json` 或市场 `registry.json` 中通过 `icon`（或 `magpie.page.icon`）声明图标，按以下优先级渲染：

1. **插件包内本地图标**（页面插件 `magpie.page.icon`）：支持 `.svg` / `.png` / `.jpg` / `.jpeg` / `.webp` / `.ico`（<= `256 KiB`）。
2. **远程或内联图片**：`https://...` 或 `data:image/...`。
3. **内置 49 个品牌图标**（按 `name + icon` 自动匹配，含彩色版与自适应亮/暗模式单色版）：
   - **AI / 模型厂商**：`claude` / `anthropic`、`openai` / `chatgpt` / `gpt-` / `codex`、`gemini` / `google`、`deepseek`、`qwen` / `tongyi` / `alibaba`、`kimi` / `moonshot`、`zhipu` / `bigmodel` / `glm`、`zai` / `z.ai` / `zcode`、`grok` / `xai`、`groq`、`mistral`、`meta` / `llama`、`minimax`、`doubao`、`bytedance`、`hunyuan` / `tencent`、`volcengine` / `ark`、`stepfun`、`xiaomi` / `mimo` / `mimocode`、`perplexity`、`cohere`、`nvidia`、`poe`
   - **网关 / 云平台**：`openrouter`、`ollama`、`siliconflow` / `siliconcloud`、`together`、`fireworks`、`bedrock` / `aws`、`vertex` / `vertexai`、`azure` / `azureai`、`huggingface`、`github`、`copilot`
   - **Coding CLI / 工具品牌**：`opencode`、`openclaw`、`antigravity`、`workbuddy`、`codebuddy`、`qoder` / `qwenwork`、`cursor`、`windsurf`、`cline`、`roocode`、`hermes`、`kiro`、`devin`、`trae`、`factory-droid` / `droid`
4. **无图标兜底**：
   - 卡片/市场列表：双字母缩写圆角徽章；
   - 左侧菜单（展开与折叠态）：**圆角方框 + 菜单标题首字**（折叠态仅留单图标 + Tooltip）。

---

## 7. 自定义插件市场源（`registry.json`）

用户可在「插件中心 → 插件市场 → 管理市场源」注册任意 HTTPS JSON 市场地址，格式与 Magpie 市场完全兼容：

```json
{
  "version": 1,
  "plugins": [
    {
      "package": "@your-org/page-usage-card",
      "name": "Usage Card",
      "kind": "page",
      "icon": "https://example.com/icon.svg",
      "community": true,
      "summary": {
        "zh": "生成每日用量分享图并复制到剪贴板",
        "en": "Generate and copy daily usage summary cards"
      }
    }
  ]
}
```

- `kind` 支持：`provider`（缺省默认）、`middleware`、`page`、`both`、`agent`；
- 多市场源自动按 `package` 合并去重；离线自动回退到本地缓存（内置源 `magpie-community` 另带编译期离线快照）。

---

## 8. CLI Agent 插件（`magpie.agent`）

CLI Agent 插件把一个 AI Toolbox 尚未原生支持的 Coding CLI 接到本机代理网关：插件只描述“配置文件在哪、写哪些 key、模型字段叫什么”，实际文件读写、备份与恢复全部由 Rust 完成。

### 8.1 声明方式

两种形态：

- 普通包：`package.json#magpie.agent` 指向入口文件（默认 `agent.js`，也可是 `*.agent.js/.mjs`）；
- 单文件包：直接把 `*.agent.js` / `*.agent.mjs` 拖进安装入口。

```js
export const agent = {
  id: "aider_like",            // ^[a-z0-9][a-z0-9_-]{0,39}$
  name: "Aider",               // 也可写 { zh: "…", en: "…" }
  icon: "aider",
  description: "Aider through the AI Toolbox gateway", // 同样支持 { zh, en }
  version: "1.0.0",
  // 契约 v2：共享作用域。两个 agent 声明同一组 scope 时共享 provider 行、
  // 接管 manifest 目录、提示词预设与官方账号快照。
  storage: {
    kind: "file",              // file | rootDir
    // rootDir / rootDirEnv 目前只作为元数据下发给前端与诊断使用；
    // 宿主不会用它改写 files[] 里声明的绝对路径。
    rootDir: "~/.aider",       // kind = rootDir 时的默认根目录
    rootDirEnv: "AIDER_HOME",  // 非空时优先于 rootDir
    providerScope: "agent:aider_family",   // 缺省 agent:<id>
    takeoverScope: "aider_family",         // 缺省 <id>，用作 agent-cli/<scope>/
    promptScope: "agent:aider_family",     // 缺省 agent:<id>
    officialAccountScope: "aider_family",  // 缺省 <id>
  },
  // gateway_only（默认）| single_active | multi_catalog
  // single_active 同时支持 projectGateway（经本地网关）与 projectDirect
  // （直接写上游），宿主按 provider 兼容性选择。multi_catalog 目前是预留
  // 模式：尚无“整本目录写入”链路，命令层会拒绝单 provider apply。
  providers: { mode: "gateway_only" },
  capabilities: {
    docsUrl: "https://aider.chat/docs/",
    providerList: { batchTest: true, dragSort: true }
  },
  config: "~/.aider.conf.yml", // 单文件简写；与 files 同时存在时 files 优先
  model: "model",              // 接管时额外写入的模型字段（可省略）
  prefix: "",                  // 写入模型 id 的前缀，例如 "openai/"
  files: [
    { id: "main", path: "~/.aider.conf.yml", format: "yaml", primary: true }
  ],
  ui: {
    cardStyle: "codex",        // codex | claude | opencode
    supportsModelCatalog: true,
    supportsModelFetch: false,
    supportsFailover: false
  },
  gateway: {
    protocol: "chat",          // chat | responses | anthropic | gemini
    modelRouting: "passthrough", // passthrough | mapped
    usageGroup: "aider"
  },
  probes: [
    { id: "login", kind: "file", path: "~/.aider/auth.json" },
    { id: "env_override", kind: "env", names: ["AIDER_GATEWAY_URL"] }
  ],
  // 可选：插件自带的只读会话解析。宿主只注入 host.sqliteQuery /
  // host.listFiles / host.readFileText 三个受控原语。
  sessions: {
    readOnly: true,
    roots: [
      { id: "store", kind: "sqlite", path: "~/.aider/sessions.db" },
      { id: "logs", kind: "dir", path: "~/.aider/logs", extensions: ["jsonl"] }
    ]
  },
  library: {
    instructions: "~/.aider/RULES.md",
    instructionTargets: ["~/.aider/RULES.md", "~/.aider/AGENTS.md"], // 多目标提示词
    extraRuleGlobs: ["~/.aider/rules/*.md"],                          // 只读扫描
    skills: "~/.aider/skills",
    mcp: "~/.aider/mcp.json",
    mcpFormat: "json",
    mcpField: "mcpServers",
    detectDir: "~/.aider"
  }
};

// 网关代理入口。`projectDirect()` 用于 single_active 的直接写入，
// 直接写供应商 endpoint；`connect` 作为旧宿主的兼容别名。
export function projectGateway({ gateway, model, base }) {
  // 返回 { files: { <fileId>: { set: {...}, delete: [...] } } }
  // 也可以返回 Magpie 的扁平 dotted-key map，落到 primary 文件。
  return {
    set: {
      "gateway.enabled": true,
      // `gateway.url` 是不带 `/v1` 的根地址；只有确实需要完整版本化
      // base（如 models.listSource）时才用 `gateway.v1`。
      "gateway.url": gateway.url,
      "gateway.apiKey": gateway.key,
    },
    delete: ["models.list"]
  };
}
export const connect = projectGateway;

export function projectDirect({ provider, model, models }) {
  return {
    set: {
      "provider.baseUrl": provider.baseUrl,
      "provider.model": model,
    },
  };
}

export function formatModels({ models }) {
  return { list: models.map((m) => ({ modelId: m.id, displayName: m.name })) };
}

export function diagnose({ probes }) {
  return [];
}

// 仅当声明了 sessions 时才会被调用。
export function listSessions({ limit, query }) { return []; }
export function loadSessionMessages({ sourcePath }) { return []; }
export function searchSessions({ query }) { return []; }
```

### 8.2 运行契约

- `agent` 定义与投影函数在进程内 `rquickjs` 沙箱执行，**禁止**直接读写文件或发网络请求；只允许包内相对 import。
- 网关代理调用 `projectGateway()`（缺失时回退 `connect()`）；`single_active` 的直接写入调用 `projectDirect()`。两者返回同样的 `files` 补丁结构。`single_active` 不强制直连：插件源的 provider、或 `api_format` 与 `gateway.protocol` 不一致（需要协议转换）的 provider 必须经网关，其余可直连。
- **明文 `apiKey` 只给内置包**：出于安全策略，第三方插件的 `projectDirect()` 只收到 `{ id, name, baseUrl, apiFormat, defaultModel }`，永远拿不到上游密钥，适用于无密钥直连或由 CLI 自己完成登录/鉴权的场景；宿主内置包（如 Antigravity）的 `projectDirect()` 会额外收到 `apiKey`，用于把渠道密钥直接写进第一方配置。`projectGateway()` 无论包来源都拿不到密钥。
- `multi_catalog` 当前为预留模式（尚无整本目录写入链路），命令层会拒绝单 provider apply；插件不要依赖它已可用。
- 声明了 `sessions` 时，宿主只会向 `listSessions` / `loadSessionMessages` / `searchSessions` 注入只读的 `host.*` 原语；`connect` / `diagnose` / `inspectAccount` 等入口永远拿不到 `host`。
- 宿主传入：

  ```js
  {
    gateway: { url: "http://127.0.0.1:<port>/agent/<id>", v1: ".../v1", key: "..." },
    model: "<prefix + 默认模型>",
    models: [],
    config: <primary 文件当前解析出的对象>,
    base: { files: { <id>: { path, exists, config } } },
    agent: { id, name, config: "<primary display path>" }
  }
  ```

- 返回 `files` 时每项支持 `set` / `merge` / `delete`；`set` 的 key 是 dotted path。未知 file id 会直接让接管失败。
- 支持格式：`json`、`jsonc`（json5）、`toml`（`toml_edit` 保留注释）、`yaml`、`env`。
- **可写文件**必须位于用户 home 内；`~`、`$HOME`、`%VAR%`、`$VAR` 会被展开，`..` 会被拒绝，指向 home 外的符号链接也会拒绝。信任边界按“声明即授权”处理：插件只能写 `files[]` 声明的路径，宿主在解析清单时和每次读写前都会重新校验。
- 路径黑名单（2026-12 收紧）：单段名拒绝 `.ssh` / `.aws` / `.gnupg` / `.kube` / `.git-credentials` / `.netrc` / `.npmrc` / `.docker` / `.bashrc` / `.zshrc` / `.profile` / `.gitconfig` / `LaunchAgents` / `LaunchDaemons` / Windows `Start Menu` / `Startup`；相对路径前缀额外拒绝 `.config/gh`、`.config/autostart`、`.claude/.credentials.json`、`.claude/settings.json`、`.codex/config.toml`、`.codex/auth.json`、`.gemini/settings.json`、`.gemini/oauth_creds.json`。Antigravity 使用的 `~/.gemini/config/config.json`、`~/.gemini/antigravity-cli/settings.json`、`~/.gemini/GEMINI.md`、`~/.gemini/antigravity/**`、`~/.antigravity/settings.json` 仍然可写。
- **只读 probes** 允许使用 home 外的绝对路径（例如管理员策略文件），同样拒绝 `..`；未知环境变量保持原样，便于跨平台路径在其它系统上自然判定为“不存在”。
- `diagnose()` 的每条 notice 使用 `title` / `message`，值可为字符串或 `{ zh, en }`，宿主界面按当前语言选择；不要把 `code` 当作标题。

### 8.3 接管与恢复

- 第一次接管把每个文件的原始值与被管理字段写入 `<app_data>/proxy-gateway/agent-cli/<takeoverScope>/manifest.json`，并把原文件备份到 `backups/`。
- 恢复只回滚被管理字段与被删除的 key，用户后来新增/修改的其它字段保留；接管时新建的文件会被删除；二次接管复用第一份备份，并保留首轮的“原本是否存在”状态与字段清单。
- **共享 takeover scope 的 manifest 是唯一的**：`restore_agent` / `agent_status` 始终按 `manifest.files` 处理全部被接管记录，而不是当前 agent 声明的 `files`。因此桌面版接管了 `main` + `legacy` 后，从 CLI 页取消应用也会把两个文件一起还原；CLI 再次接管时也不会丢掉它没声明的兄弟记录。
- **共享 scope 的兄弟会联合投影**：从任一活跃 agent 应用供应商或修改默认模型时，宿主会对同 `takeoverScope` 的所有启用兄弟分别执行其 `projectGateway()` / `projectDirect()`，按绝对路径合并补丁（调用方字段优先）后一次写入共享 manifest。因此从 Antigravity CLI 页应用或改模型，也会同步刷新桌面版的 `~/.antigravity/settings.json`。
- **备份与恢复是崩溃安全的**：首次写入若中途失败，磁盘上已有的 `backups/<id>.bak` 会原样复用，重试不会把已打补丁的内容误当成原始备份；恢复分两阶段，先还原全部文件（任一失败立即中止并保留全部 `.bak` 与 manifest，可安全重试），全部成功后才先删 `manifest.json`、再删备份与目录，避免 Windows 目录被短暂锁定时永久阻塞网关停止。
- 目标文件在接管后被外部删除时，恢复会从备份把原文件写回；接管时新建的文件视为已清理，不会把恢复卡死。
- 配置文件被外部修改后状态显示为 `drifted`，不会静默覆盖；恢复时按字段级 patch 尽量保留用户改动。
- 应用/取消应用通过插件页完成；删除已应用的 provider 或停用 agent 会先取消应用。`gateway_only` 模式应用写网关地址，取消应用恢复 agent 的官方配置（例如 Antigravity 回到 Google 登录），因此界面文案是「取消应用」而不是原生 CLI 的「恢复直连」；`single_active` 的直连投影写供应商 endpoint、不写网关地址，但同一插件也可以按 provider 兼容性切回网关代理。直连接管不阻止停止网关，状态里 `direct = true` 且不会报 `GatewayStopped`。

### 8.4 网关路由

接管后 CLI 只认识 `http://127.0.0.1:<port>/agent/<id>/v1`：

- `GET /agent/<id>/v1/models`：返回该 agent 作用域的模型目录；`?format=<id>` 会调用插件的 `formatModels()`；
- `POST /agent/<id>/v1/chat/completions|responses|messages|...`：复用网关现有协议转换与失败转移；
- 每个 provider 记录的 `api_format` 决定上游协议：`openai_chat`、`openai_responses`、`anthropic`、`gemini`，默认 `openai_chat`；
- `supportsFailover: false` 时只使用已应用的 provider；`true` 时已应用的 provider 排在最前，其余启用项作为失败转移候选；模型目录在单渠道下只发布已应用 provider 的模型，模型列表为空时回退 `default_model`；
- 用量优先归入 manifest 的 `gateway.usageGroup`（例如 Antigravity 归入 `antigravity`），未声明时归入 `agent:<id>`，不会冒充任何原生 CLI。

### 8.5 最小验证

1. 安装后打开对应 Tab，添加一个供应商并应用；
2. 检查配置文件中 `gateway.url` 指向 `/agent/<id>/v1`，`gateway.enabled` 为真；
3. 在 CLI 里发一条消息，确认网关请求日志的 app type 是 `agent:<id>`（声明了 `usageGroup` 时是该分组）；
4. 点击「取消应用」，确认原文件其余字段未变化，agent 回到官方配置。

### 8.6 能力声明与契约 v2 范围

`agent.capabilities` 全部**保守默认关闭**，旧插件不声明时页面行为不变：

| 字段 | 默认值 | 说明 |
|---|---|---|
| `docsUrl` | `null` | 页头官方文档链接 |
| `sessionTool` | `null` | 回退的会话管理 provider id；必须命中共享会话管理器已有、且实际解析该产品会话存储的工具。工具同名不等于数据同源：共享 `antigravity` 工具只读 CLI 的 `~/.gemini/antigravity-cli`。声明了顶层 `sessions` 时以前者为准（内置 Antigravity App 即走 `sessions` 的只读 `conversation_summaries.db` 解析） |
| `previewConfig` / `customizeConfig` / `commonConfig` | `false` | 配置预览（已接入，只读）/ 自定义目录（未接入）/ 通用配置（已接入） |
| `prompt` | `false` | 全局提示词预设（已接入，见下）；必须声明 `library.instructions` 或 `library.instructionTargets` |
| `officialAccounts.mode` | `"none"` | `none` / `detect` / `managed`；`managed` 已接入（声明式文件快照或 `tool: "antigravity"` 原生桥接）。命令层强制校验：`none` 拒绝所有托管操作，`detect` 只读、拒绝保存/应用/删除/登录/刷新等写操作 |
| `officialAccounts.tool` | `null` | `managed` 模式下复用的原生实现，目前支持 `antigravity` |
| `officialAccounts.storage` | `null` | `{ kind: "file", file }` 时按字节搬运凭据文件；`keyring` 只解析、未接入驱动 |
| `officialAccounts.credentials` | `[]` | `detect` 模式的凭据路径；只做 `exists()` 检测，绝不读取文件内容 |
| `officialAccounts.conflictWithGateway` | `true` | 官方账号与网关模式互斥 |
| `providerList.batchTest` | `false` | 供应商一键测试 |
| `providerList.dragSort` | `false` | 自定义排序下拖拽供应商 |
| `providerList.detailPanel` | `false` | 供应商详情面板（未接入） |
| `providerList.connectivityStatus` | `false` | 卡片连通性状态（未接入） |
| `models.management` | `"provider"` | `provider` / `full`，未知值回退 `provider`。`provider`：供应商弹窗内编辑模型 ID 列表与默认模型；`full`：弹窗只编辑连接字段，模型卡片区支持新增/编辑/复制/删除/设为主模型/拖拽排序/批量删除（内置 Antigravity 已声明 `full`） |

`name` / `description` 可写字符串或 `{ zh, en }`；对象形态会同时下发 `nameI18n` / `descriptionI18n`，宿主兜底名取 `en`（为空回退 `zh`）。未知枚举值归一化为默认值，字段类型非法时整份 `capabilities` 回退默认，插件仍可加载。

契约 v2 的其余字段全部 `#[serde(default)]`，旧包零迁移：

- **`storage`**：`kind`（`file` / `rootDir`）、`rootDir`、`rootDirEnv`，以及四个共享 scope。`providerScope` / `promptScope` 归一化为 `agent:<id>` 形式；`takeoverScope` / `officialAccountScope` 必须是文件系统安全的纯 id。命令层只通过 `provider_scope()` / `takeover_scope()` / `prompt_scope()` / `official_account_scope()` 取 scope。
- **`providers.mode`**：`gateway_only`（默认，网关接管）、`single_active`（单 provider：可直连写上游，也可按 provider 兼容性走网关代理）、`multi_catalog`（所有 provider 写入同一目录，没有单 provider applied 概念）。`gateway.protocol` 声明包写出的协议；需要协议转换的渠道必须经网关。
- **`library` 扩展**：`mcpField`、`skillsForceCopy`、`detectDir`、`instructionTargets`（多目标提示词白名单）、`extraRuleGlobs`（只读扫描的本地规则文件）。`library.skills` / `library.mcp` 会进入统一的 Skills / MCP 运行时工具注册表，并出现在系统托盘的动态 agent 区块。
- **`sessions`**：`readOnly`（默认 `true`）+ `roots[]`（`{ id, kind: "sqlite" | "dir", path, displayPath, extensions }`）。宿主只向 `listSessions` / `loadSessionMessages` / `searchSessions` 注入受控的只读 `host.sqliteQuery` / `host.listFiles` / `host.readFileText`；SQL 只接受单条 `SELECT`，BLOB 单元格按 UTF-8 解码，目录访问拒绝 `..` 与 symlink 逃逸。未声明时页面回退 `capabilities.sessionTool`。

`previewConfig` 接入后，页头出现「预览配置」：有已应用 provider 时使用与「应用」相同的投影输入，在内存中套用补丁；没有已应用 provider 时原样展示当前文件内容。预览**零写入**（不建目录、不备份、不写 manifest），网关未运行也可使用。该弹窗按文件分 Tab，是页面查看配置文件的唯一入口——页面本身不再有独立的「配置文件」区块。

`officialAccounts.mode = "managed"` 时，官方账号卡片是供应商列表成员：可登录、保存当前登录、切换（应用）、刷新、复制 token 与删除；`managed` 的两种驱动分别是声明式凭据文件快照（`storage.kind = "file"`，字节级搬运）和 `tool: "antigravity"` 原生桥接。明文 token 只通过后端剪贴板命令离开进程。`detect` 模式仍是只读卡片，只做 `exists()` 检测。

`prompt` 接入后，供应商列表下方出现共享的「全局提示词」区块：可保存多套预设、应用其中一套、禁用（清空目标文件）和拖拽排序。可写目标来自 `library.instructionTargets`（多于一个时记录带 `target_file`，页面提供目标选择），未声明时回退单一路径 `library.instructions`；切换目标时会清空旧 target 中已应用的内容。预设保存在 `cli_config` 的动态 prompt scope（`kind = "prompt"`），与原生 CLI 同表不同 scope。

`models.management = "full"` 接入后，模型列表从供应商弹窗移到卡片：「添加/编辑」使用共享 `ModelFormModal`（含「选择预设模型」入口），行上提供编辑、复制、删除、设为主模型与拖拽排序，工具栏提供批量删除。供应商弹窗保留连接字段，保存时原样保留已存的 `models` / `defaultModel`。保存已应用 provider 时由后端原子决定是否重新接管：只有有效默认模型变化才执行「取消应用 → 写 DB → 重新应用」。

当前版本**暂不支持**：

- WSL / SSH 文件同步（`sync` 目前只是声明式元数据）
- 超出接管 manifest `backups/` 的备份 / 恢复
- `customizeConfig` / `providerList.detailPanel` / `providerList.connectivityStatus`（已解析类型，页面尚未接线）
- Gateway 多渠道路由 / failover（`supportsFailover = false`）
