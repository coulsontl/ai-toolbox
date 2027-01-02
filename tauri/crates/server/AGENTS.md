# tauri/crates/server

## 一句话职责

- 无头 Docker/远程服务端 `ai-toolbox-server`：复用 `ai_toolbox_lib`（`headless` feature）全部后端能力，在单个进程里提供面板静态站点、受保护 RPC/SSE、面板管理员认证、单端口反向代理网关与优雅停机。
- 不包含任何桌面 GUI/托盘/WebView 代码；`ai-toolbox` lib 依赖固定 `default-features = false, features = ["headless"]`。

## Source of Truth

- 环境变量与默认值：`src/config.rs`（`ServerConfig::from_lookup` 是纯解析入口，所有默认值和校验都在这里；改变量名/默认值必须同步 `docker-compose.yml`、`.env.example`、`docs/docker-deployment.md` 与 `src/tests.rs`）。
- 启动顺序、监听器、关闭预算：`src/bootstrap.rs`。
- 启动时会除 `coding::auth_refresh::start`、插件任务/签到调度器外，一并调用 `coding::resource_refresh::start`，与桌面端共享 12 小时远端资源后台自动刷新（启动后延迟 60 秒首次检查；5 分钟内新鲜缓存与 6 小时内 `models.dev` 缓存跳过；刷新结果通过宿主事件广播）。
- 面板管理员与会话：SQLite `settings` 行的 `panel_admin` / `panel_refresh_tokens`；环境变量只在库中**没有** `panel_admin` 记录时首次播种，之后数据库是唯一事实源。
- 面板安全策略（全局 IP 白名单、管理面板安全入口、面板登录防爆破与 IP 封禁、拒访审计）：`src/security.rs` 管理内存快照与校验规则；持久化在 SQLite `settings` 行 `panel_security`（`ip_whitelist` + `panel_entry.secret` + `antiBruteForce` + `ipBans`，缺省记录不存在时不落库；零迁移，保持 `TARGET_SCHEMA_VERSION = 44`）。`GET /api/panel/security`、`PUT /api/panel/security/ip-whitelist`、`PUT /api/panel/security/panel-entry`、`GET/POST/DELETE /api/panel/security/bans`、`PUT /api/panel/security/bans/panel-policy`、`PUT /api/panel/security/bans/gateway-policy` 均为受保护面板接口。
- 面板安全应急开关：`AI_TOOLBOX_IP_WHITELIST_DISABLE`、`AI_TOOLBOX_PANEL_ENTRY_DISABLE`、`AI_TOOLBOX_IP_BAN_DISABLE`（默认 `false`，布尔解析复用 `1/true/yes/on`）；打开后面板与单端口网关预检立即放行（IP 封禁开关同时停用自动封禁计数，列表/手动/解封仍可用）。开关本身不清除 `panel_security` 行（白名单规则、入口路径与封禁记录仍保留），但 `AI_TOOLBOX_IP_WHITELIST_DISABLE=1` 时 `sync_gateway_whitelist` 会在启动与每次保存后强制清空网关侧 `PluginSettings.api_key_allowed_ips`（包括从未保存过 `panel_security` 的历史遗留值），以应急放行；与下文「网关 IP 白名单单一数据源」保持一致。
- 客户端 IP 与 HTTPS 判定：`src/trusted_proxies.rs`；未配置 `AI_TOOLBOX_TRUSTED_PROXIES` 时完全不信任 `X-Forwarded-*`，直接对端 TCP 地址即客户端 IP。
- 单端口路由分流：`src/http.rs::fallback_handler` 把 `gateway_proxy::is_gateway_path` 命中的路径转发给内部回环网关，`/health`、`/api/*`、`/_rpc/*`、`/_plugin/*` 永远不进入网关代理；`is_gateway_path` 目前包含 `/v1`、`/plugin`、`/anthropic`、`/openai`、`/grok`、`/kimi`、`/gemini`、`/antigravity`、`/claude-desktop`、`/workbuddy`、`/codebuddy`、`/jina`、`/typesafe`、`/doubao`、`/v1beta`、`/mcp`（精确 `/mcp` 与 `/mcp/...`）、`/agent`、`/dashboard`（经典查余额 `/dashboard/billing/*`）、`/chat/completions`、`/responses`、`/messages`、`/api/hello`（前缀按路径段边界匹配，避免 `/jinafoo`、`/mcpfoo`、`/dashboardfoo` 之类误命中）。**非对话接口以 `/plugin/model-router/...` 与 `/plugin/<channel_id>/...` 为主入口**；根路径 `/v1/*` 是 Magpie `<provider>/<model>` 兼容面（含 `POST /v1/videos` 与 `GET/DELETE /v1/videos/{id}`）；`/jina`、`/typesafe`、`/doubao`、`/v1beta` 前缀供单端口反代把这类网关路径直通给内部网关路由使用（实际非对话端点挂在 `/plugin/<id>/...` 下，如 `/plugin/<id>/jina/...`、`/plugin/<id>/doubao/...`）。Web 管理面板静态站点与 SPA 路由统一挂在 `/web/*`：`GET/HEAD /` 与 `/web` 返回 `302 Found` 重定向到 `/web/`（保留 query），`/web/*` 剥离 `/web` 前缀后交给 `static_files::serve_static_path`，其余未匹配的根路径返回 `404`。
- 前端静态资源：`AI_TOOLBOX_UI_DIR`（默认可执行文件同目录 `ui/`；Docker 镜像为 `/app/ui`，由 `scripts/build-web.mjs --out-dir dist-web` 构建），由 `src/http.rs` 挂载在 `/web/*` 下提供。
- 编译期嵌入资源（内置 Skill、模型/供应商目录、插件 agent 包、页面桥接 JS）来自 `tauri/src/**` 与 `tauri/resources/**`，修改后 Docker 构建的 `COPY` 列表必须包含 `tauri/src/`、`tauri/crates/rpc-macros/src/`、`tauri/crates/server/src/`、`tauri/build.rs`、`tauri/resources/`、`tauri/tauri.conf.json`、`tauri/icons/`、`cli/src/`，并同步 `touch` 列表。
- 导出暂存目录：`RuntimeCapabilities.exportStagingDir` 在服务端为 `<data_dir>/tmp/exports`（启动时创建），桌面端为 `None`；`/_rpc/download` 与 `/_rpc/asset` 仅允许白名单子目录 `tmp/uploads`、`tmp/exports`、`image`、`image-studio/assets`、`backups`、`skills` 以及 `home/skill-group-*.json`，拒绝 `plugins/keys/`、`ai-toolbox.db`、`credentials.enc`，并对 HTML/SVG asset 返回 `Content-Security-Policy: sandbox`。

## 核心设计决策（Why）

- **共享后端而不是复制业务逻辑**：所有 1000+ 命令通过 `ai-toolbox-rpc-macros` 在 headless 下展开为 `__rpc_*` 桥接，`src/rpc_http.rs` 只做 HTTP/SSE/上传下载适配；禁止在 server crate 里另写配置解析或业务实现。
- **单端口模式是默认形态**：`AI_TOOLBOX_PANEL_PORT` 未设置时，面板监听 `AI_TOOLBOX_GATEWAY_PORT`（默认 37123），内部 `proxy_gateway` 绑定 `127.0.0.1:0`，面板通过每个进程随机生成的内部 peer secret（`x-ai-toolbox-internal-peer` 头）把 `/v1/*`、`/plugin/*`、`/anthropic`、`/openai`、`/gemini`、`/jina`、`/typesafe`、`/doubao`、`/v1beta`、`/mcp`、`/dashboard`、`/api/hello` 等网关路径反向代理到回环网关；这样公网只暴露一个端口。其中非对话接口的主入口是 `/plugin/model-router/...`、`/plugin/<channel_id>/...`，根 `/v1/*` 为 Magpie `<provider>/<model>` 兼容面（含 `/v1/videos[/{id}]`），`/jina`、`/typesafe`、`/doubao`、`/v1beta` 前缀供单端口反代直通网关路由。单端口代理会在读取请求体之前先做 IP 封禁预检（`PanelSecurityState::check_gateway_ban` 与 `ApiKeyRuntime::check_ip_banned`，命中返回 429 `ip_temporarily_banned` + `Retry-After`，不读 body 不转发），再对 Fail-Closed 模式下的非回环受保护请求做轻量预认证（全局/单 Key IP 白名单 + Key；`Expired` 返回 401 `api_key_expired` 不计数，`InvalidOrMissing` 调用 `record_auth_failure`，触发新封禁时持久化并写 `security.ip_brute_force_banned` 审计）；请求体上限使用 `ProxyGatewayState::effective_max_request_body_bytes()`（`max_request_body_mb` 默认 200，范围 1..=512，`AI_TOOLBOX_MAX_REQUEST_BODY_MB` 优先），超限 413 `payload_too_large`；连接与握手设置 10 秒超时。
- **分端口模式**：`AI_TOOLBOX_PANEL_PORT` 与网关端口不同（相同值会被 `config.rs` 直接拒绝）时，面板监听 panel port，网关直接监听 `AI_TOOLBOX_HOST:AI_TOOLBOX_GATEWAY_PORT`；此时 server 的路由不再代理网关路径（命中网关路径返回 404），由部署方分别暴露两个端口。分端口模式下 `ai-toolbox-server healthcheck` 仍检查 `AI_TOOLBOX_GATEWAY_PORT` 的 `/health`（网关自身也有 `/health`）；`healthcheck` 按 `AI_TOOLBOX_HOST` 解析连接地址（通配地址回落 `127.0.0.1`，具体 IP 直连），并要求 `/health` 返回 HTTP 200 且 JSON `gatewayRunning != Some(false)`。
- **Fail-Closed**：`config.allow_no_key` 默认 false（`set_server_fail_closed(!allow_no_key)`）。来自非回环地址的受保护网关请求需要有效且启用的 API Key、全局 IP 白名单与单 Key IP 白名单：无有效 Key 一律 401 `invalid_api_key`，IP 不允许 403 `api_key_ip_forbidden`；仅 `/health` 的 `GET`/`HEAD` 以及 GET/HEAD 探针免认证（`POST /health` 受保护）。服务端 Fail-Closed 下，只要管理员创建并启用了至少一把 Key，远程请求携带该 Key 且 IP 允许即可放行，**不依赖**桌面端 `api_key_auth_enabled` 开关（通过 `ApiKeyRuntime::authenticate_configured_key` 绕过开关；桌面端开关关闭时原有 `authenticate` 行为不变）。`/mcp/plugins`（别名 `/mcp/magpie/tools`）在 Fail-Closed 或 API Key 认证开启时按密钥的 `toolScope` / `allowedToolNames` 放行：有效 `toolScope == none`（含未显式设 `toolScope` 的旧受限渠道 Key）返回 403 `api_key_tool_forbidden`，`selected` 时 `tools/list` 仅返回授权工具、`tools/call` 未授权工具返回 JSON-RPC `-32602`。只有显式 `AI_TOOLBOX_ALLOW_NO_KEY=1` 才关闭 Fail-Closed。
- **认证边界**：管理员密码用 bcrypt(cost=10)；access token 仅存内存（2h，进程重启即失效），refresh token 在 SQLite 只存 SHA-256（30d，60s 轮换宽限，宽限外重放会吊销整条 session chain）。Cookie `ai-toolbox-panel` 为 HttpOnly + SameSite=Lax，仅当直接绝对 URI 是 https 或**可信反代**发来 `X-Forwarded-Proto: https` 时加 `Secure`。登录失败按真实客户端 IP 计数并由 `PanelSecurityState` 统一记录（`panel_security.antiBruteForce`：`PanelLoginBruteForceConfig`，默认 `enabled=true`/`progressiveEnabled=true`/`exemptLoopback=true`/`failureThreshold=5`（1..=100）/`baseBanMinutes=5`（1..=1440）/`banScope="panel"`，`progressiveEnabled` 时 24h 内反复自动封禁 3 倍递增上限 1440 分钟，登录成功或手动解封重置递增级别与失败计数；`AuthState` 通过 `with_security` 与 server 共享同一 `PanelSecurityState`，`AuthTiming` 自定义非默认锁定时长/阈值时作为测试覆盖传给引擎）；未知用户名也执行等时 bcrypt 校验；修改密码错误计入同源 IP 锁定（`ChangePasswordOutcome::Locked` → HTTP 429）；内存 `panel_bans` 表超过 1024 项时清理过期/最旧记录，封禁（`panel_login` + `manual`）持久化在 `panel_security.ipBans`。环境变量播种校验明文密码 ≥ 8 位、bcrypt 哈希必须为合法 `$2a$/$2b$/$2y$`（格式/成本可解析），否则只 warn 并跳过，不写不可用记录。
- **面板安全中间件顺序**：`attach_request_context` → `enforce_panel_security`（`/health` GET/HEAD 恒放行 → 面板范围 IP 白名单 → 面板 IP 封禁检查 → 安全入口 Cookie）→ 受保护路由的 `require_panel_auth`。IP 白名单复用 `ai_toolbox_lib::plugins::api_keys::ip_filter` 归一化/匹配；覆盖面板（`all`/`panel`）时对 `/`、`/web`、`/web/*`、`/api/panel/*`、`/api/oauth`、`/api/oauth/*`、`/_rpc/*`、`/_plugin/*` 及当前激活入口路径生效，未命中返回 403 `ip_not_allowed`（安全入口 Cookie 同样覆盖这些路径，包括 `/api/oauth/*`）。面板 IP 封禁检查命中有效封禁（`scope` 覆盖面板）时返回 403 `{"error":"ip_banned","message":"..."}`：`manual` 封禁始终拦截；`panel_login` 自动封禁在 `/api/panel/login` 与 `/api/panel/change-password` 交由处理器返回 429 + `Retry-After`，`/api/panel/refresh` 在携带有效 refresh cookie（`AuthState::has_valid_refresh_token` 只读校验，不消耗/不轮换 token）时放行以便已登录管理员续期，其余面板路径仅在请求未携带有效管理员会话时拦截（防止管理员被自动反锁）；`AI_TOOLBOX_IP_BAN_DISABLE=1` 时一律放行。安全入口启用时，`GET/HEAD /<entry_path>`（区分大小写，可带尾 `/`）下发 HMAC-SHA256 Cookie `ai-toolbox-panel-entry` 并 302 到 `/web/`（保留 query）；面板路径缺少有效 Cookie 时返回 404 `not_found`；网关路径与 `/health` 永不受安全入口影响。保存白名单/入口后响应头立即签发或清除对应 Cookie（修改入口路径后旧 Cookie 立刻失效）。
- **网关 IP 白名单单一数据源**：`panel_security.ip_whitelist` 在 `enabled && scope in (all, gateway) && !AI_TOOLBOX_IP_WHITELIST_DISABLE` 时由 `sync_gateway_whitelist`（启动时与每次保存后）写入 `PluginSettings.api_key_allowed_ips` 并 `PluginManager.api_keys().refresh()`；否则清空网关白名单。`AI_TOOLBOX_IP_WHITELIST_DISABLE=1` 时无条件强制清空网关白名单（包括从未保存过 `panel_security` 时的历史 `api_key_allowed_ips`）以应急放行；仅在未设置该应急开关且从未保存过 `panel_security` 时，同步才不覆盖历史 `api_key_allowed_ips`（读取时以 `scope=gateway` 兼容展示），用户显式保存后由 `panel_security` 接管。`gateway_proxy.rs` 预检调用 `PanelSecurityState::check_gateway_ip`，被拒返回 403 `api_key_ip_forbidden` 并记审计。
- **统一 IP 封禁接口**：`http.rs` 的 `GET/POST/DELETE /api/panel/security/bans` 与 `PUT .../panel-policy`、`PUT .../gateway-policy` 合并面板 `PanelSecurityState` 封禁与网关 `ApiKeyRuntime` 封禁（按 `(ip, source)` 去重，`bannedAt` 倒序），返回 `PanelIpBanConfigResponse { disabledByEnv, currentIp, trustedProxiesConfigured, panelLogin, gatewayApi, items }` 或 `{ removed, items }`。保存面板策略写 `security.ip_ban_policy_updated`（`target=panel_login`），保存网关策略写同名审计（`target=gateway_api_key`）并调用 `ApiKeyRuntime::set_ip_ban_policy` + `persist_ip_bans`；手动封禁 `{ip,durationMinutes?,reason?}` 固定 `source=manual`、`scope=all`，目标等于当前 IP 返回 400 `would_lock_out_current_ip`，回环在豁免开启时拒绝，写 `security.ip_manual_banned`（`target=规范 IP`、`detail={durationMinutes,permanent,reason}`）；保存面板封禁后同步写入网关 `IpBruteForceGuard`（`source=manual`、`scope=all` 并 `persist_ip_bans`，失败仅 warn），使分端口模式下直连网关监听器同样拦截该 IP，`merged_ip_ban_items` 按 `(ip, source)` 去重不会重复展示；`panel_login` 自动封禁（含 `banScope=all`）不镜像到网关 guard——单端口预检由 `PanelSecurityState::check_gateway_ban` 覆盖，分端口网关直连监听器只执行网关 guard 封禁。解封/清空写 `security.ip_ban_removed`（`target=规范 IP` 或 `all`、`detail={removed,source}`/`{count}`）并同步持久化两侧；按 `source` 解封时网关侧只移除同 `source` 的封禁（`IpBruteForceGuard::unban_ip_with_source`，如 `source=manual` 不会误删同 IP 的 `gateway_api_key` 自动封禁），`removed` 按去重后的 `(ip, source)` 逻辑封禁数统计；`PanelSecurityState::remove_panel_bans` 仅在命中并移除封禁（或无 `source` 过滤）时重置失败计数与递增级别，source 不匹配时保持原状态；面板封禁在 `panel_security.ipBans`，网关封禁在 `settings/gateway_ip_bans`，零 Schema 迁移（`TARGET_SCHEMA_VERSION = 44`）。
- **面板安全审计**：`panel_setup`（`panel.setup` success/failed）、`panel_login`（`panel.login` success/failed、`panel.login_locked` locked 含 `retryAfterSecs`）、`panel_logout`（`panel.logout` success）、`change_password`（`panel.change_password` success/failed/locked）、配置变更（`security.ip_whitelist_updated`、`security.panel_entry_updated`）以及拒访（`security.ip_whitelist_denied`、`security.panel_entry_denied`）均写入 `security_audit_logs`；明文密码、Token、入口 secret 永不入账。拒访类审计按 `(event_type, client_ip)` 每 60 秒最多 1 条；节流表硬上限 1024 项：达到上限先清理过期项，仍满则跳过本次落库（防止海量不同 IPv6 导致内存增长、O(n²) 扫描与 SQLite 写放大）。
- **插件页面 CSP**：`page_server::handle_http_request(method, raw_path, external_origin)` 接收外部 origin；桌面端传 `None` 使用回环监听地址，服务端由 `src/http.rs` 根据 `AI_TOOLBOX_PUBLIC_URL` 或请求 `Host` + 可信代理 `is_https` 构造 `http(s)://<host>`，让 sandbox iframe 中 HTML 页面 CSP 明确列出页面自身 origin。
- **内置 Skill 隔离**：`coding::skills::builtin::ensure_builtin_skills` 在无 `desktop` feature 构建（Server/Docker）或显式设置 `AI_TOOLBOX_DATA_DIR` 时，跳过把内置 Skill 自动同步到宿主 `~/.agents/skills`（仍写入 `<data_dir>/skills/ai-toolbox` 中央仓库），避免写数据目录以外的文件。
- **远程 OAuth 粘贴回调**：浏览器不在服务器本机时 provider 回调 `http://localhost:<port>` 无法到达容器；`src/http.rs` 的 `POST /api/oauth/complete-url`（需面板登录）调用 `coding::oauth_relay::complete_oauth_callback_url`，严格只允许 `http://localhost|127.0.0.1:<port>/...`、拒绝凭据/片段/反斜杠/`..`/保留端口，禁用重定向、流式读取并最多保留 64 KB，对进程内等待中的 loopback 监听器重放 GET。Antigravity/ZCode 等流程会 `OAuthCallbackRegistry::register/unregister`，校验 `state` 时若命中已注册流程会严格比对端口与路径。
- **无头凭据存储**：桌面端用系统钥匙串，headless 用 `<data_dir>/plugins/keys/credentials.enc`（AES-256-GCM），主密钥优先 `AI_TOOLBOX_MASTER_KEY`（64 hex 或 base64 32 字节，无效值 fail-closed），否则读写时使用/生成 `<data_dir>/plugins/keys/master.key`（Unix `0600`）；主密钥通过临时文件 + `sync_all` + `hard_link` 原子发布，`set`/`delete` 用进程级互斥锁串行化避免更新丢失。
- **Docker 镜像形态**：`Dockerfile` 以 `debian:13-slim`（glibc 2.41）为运行时，Rust 在 `rust:1-bookworm`（glibc 2.36）上原生/交叉编译（glibc 向前兼容）；amd64 构建机交叉编译 arm64 时使用 aarch64 GNU C 工具链，不经过 QEMU。非 root 用户 `nonroot`（uid/gid 65532），`/data` 为其 home 与唯一持久卷；`/usr/local/bin/bun` 预装与 `tauri/src/plugins/bun_runtime.rs` 一致的固定版本并通过构建期 SHA-256 校验，插件宿主直接把它当 system Bun 使用。`tini` 作为 PID 1 转发 SIGTERM。镜像内包含 `/app/ui`、`/app/LICENSE`、`/app/NOTICE`、`/app/licenses` 与默认 `ENV`（`AI_TOOLBOX_DATA_DIR=/data`、`AI_TOOLBOX_HOST=0.0.0.0`、`AI_TOOLBOX_GATEWAY_PORT=37123`、`AI_TOOLBOX_UI_DIR=/app/ui`、`AI_TOOLBOX_IS_DOCKER=1`、`TZ=Asia/Shanghai`）；`rust-builder` 空桩层与真实源码层都包含 `tauri/crates/rpc-macros/src/`、`tauri/crates/server/src/`（含 `lib.rs`）与 `tauri/build.rs`。

## 关键流程

```mermaid
sequenceDiagram
  participant Client as Browser / API Client
  participant HTTP as axum server (panel listener)
  participant Auth as AuthState (SQLite)
  participant GW as proxy_gateway
  participant Lib as ai_toolbox_lib (headless)

  Client->>HTTP: GET /api/panel/status
  HTTP-->>Client: initialized / authenticated / capabilities
  Client->>HTTP: POST /api/panel/setup 或 /login
  HTTP->>Auth: bcrypt + session tokens
  Auth->>Auth: 写 panel_admin / 哈希 refresh token
  HTTP-->>Client: Set-Cookie HttpOnly SameSite=Lax
  Client->>HTTP: POST /_rpc/invoke/<command> (带 cookie/token)
  HTTP->>Lib: rpc::dispatch
  Client->>HTTP: GET /v1/...（单端口模式）
  HTTP->>GW: 注入内部 peer secret 反向代理（流式 SSE/WS）
  GW-->>Client: 流式响应
```

停机流程（`bootstrap.rs::run_shutdown_sequence`，总预算 55s）：收到 SIGTERM/SIGINT → 停止接受新 HTTP 并最多 15s 排空在途请求（超时 abort）→ 停止 proxy gateway（关闭 WebSocket、写 `model-health.json`）→ 停止插件运行时/Bun host → 清理 Control API 发现文件与 `tmp/uploads` → SQLite WAL checkpoint → 刷新日志。`docker-compose.yml` 必须保持 `stop_grace_period: 65s`，否则 Docker 默认 10s 后 SIGKILL 会跳过清理。

## 易错点与历史坑（Gotchas）

- 环境变量名/默认值变化只改 `config.rs` 会导致 compose、文档与测试漂移；`src/tests.rs::config_parses_defaults_and_env_overrides` 锁定所有变量名与默认值。`TZ` 来自镜像 `ENV`/compose（tzdata/chrono），`AI_TOOLBOX_MASTER_KEY` 由 `host/file_credentials.rs` 读取，不在 `config.rs` 中。
- **首次管理员暴露风险**：首次初始化完成前，任何能访问面板端口的人都可以抢先调用 `/api/panel/setup` 接管部署；文档、compose 与 `.env.example` 必须保留“优先绑定 `127.0.0.1` 或提前用环境变量预置管理员，再对外开放”的醒目提醒。
- `/_rpc/download` 与 `/_rpc/asset` 只允许白名单子目录（`tmp/uploads`、`tmp/exports`、`image`、`image-studio/assets`、`backups`、`skills`、`home/skill-group-*.json`）；禁止放宽到整个 `data_dir`，尤其不能提供 `plugins/keys/`、`ai-toolbox.db`、`credentials.enc`。HTML/HTM/SVG asset 必须带 `Content-Security-Policy: sandbox`；上传文件名需把 `:`、`< > " / \ | ? *` 等替换为 `_`。
- **Fail-Closed 键生效闭环**：不要恢复“必须 `api_key_auth_enabled` 开关开启才认可 Key”的逻辑；服务端 Fail-Closed 必须通过 `authenticate_configured_key` 让已启用 Key 直接生效，同时保持桌面端 `server_fail_closed=false` 行为零变化。`/mcp/plugins` 必须按 `toolScope` 拒绝无工具权限的 Key（含旧受限渠道 Key，403 `api_key_tool_forbidden`）；`is_unauthenticated_probe_request` 的 `/health` 仅限 `GET`/`HEAD`。
- 单端口网关代理的预认证必须在 `axum::body::to_bytes` 之前执行，防止未认证的 200 MB 请求体 DoS；`is_gateway_path` 必须包含 `/api/hello` 与精确 `/mcp`（连同 `/mcp/...` 一起转发并走 Fail-Closed 预认证），并覆盖非对话网关路由的前缀 `/jina`、`/typesafe`、`/doubao`、`/v1beta`（这些前缀只供单端口反代直通网关路由，避免被 404 吞掉；非对话接口的主入口仍是 `/plugin/model-router/...` 与 `/plugin/<channel_id>/...`，根 `/v1/*` 为 Magpie `<provider>/<model>` 兼容面，含 `/v1/videos[/{id}]`）；`is_gateway_path` 的回归断言在 `src/tests.rs::gateway_path_classifier_matches_expected_prefixes`。
- `handle_http_request` 的 `external_origin` 不要删：headless 下传入 `None` 会让 CSP 回落到 `http://127.0.0.1:<port>/_plugin/<token>/`，在浏览器 sandbox iframe 中页面脚本会被拦截。
- `AI_TOOLBOX_PANEL_PORT` 等于 `AI_TOOLBOX_GATEWAY_PORT` 是启动错误，不是回退到单端口；空字符串视为未设置。
- `AI_TOOLBOX_DATA_DIR` 必须在启动最早期（`bootstrap::init_data_dir_from_env`）规范化为绝对路径并写入 `app_paths` 全局状态；相对路径基于 `current_dir` 解析。
- 单端口模式的网关路径分流列表由 `gateway_proxy::is_gateway_path` 维护；新增 Magpie/网关根路由时必须同步，否则请求会返回 404 而不是转发给网关。保留面板路径（`/health`、`/api*`、`/_rpc*`、`/_plugin*`）永远不能在单端口模式被转发。Web 面板只在 `/web/*` 下提供静态资源与 SPA fallback（`GET/HEAD /`、`/web` → `302 /web/`，保留 query），未知根路径返回 404；Cookie `Path=/` 必须保持根路径，因为 `/api/panel/*` 与 `/_rpc/*` 仍挂在根路径。
- `trusted_proxies` 解析支持逗号/分号/空白分隔的 IP 或 CIDR；无效项只 warn 并忽略。前端 `web_approve` 映射为 `ControlApiApprovalMode::AlwaysAsk`，`auto_approve` 映射为自动通过；`AI_TOOLBOX_CONTROL_API_MODE` 每次启动都会覆盖数据库里的 approval_mode（`bootstrap.rs` 显式 save），所以不要只改数据库期望生效。
- 面板 IP 白名单启用时必须至少 1 条合法规则，且当 `scope` 覆盖面板时新规则必须放行当前请求 IP（或 `exempt_loopback && is_loopback_ip`），否则保存返回 400 `{ "error": "would_lock_out_current_ip", "message": "..." }`。面板登录防爆破策略范围：`failureThreshold` 1..=100、`baseBanMinutes` 1..=1440、`banScope` 仅 `panel`/`all`；网关策略范围：`threshold` 1..=10000、`windowSecs` 10..=86400、`banMinutes` 1..=43200，越界统一 400 `invalid_input`。安全入口路径 trim 并去除首尾 `/` 后须为 6–64 位 `[A-Za-z0-9_-]`，且大小写不敏感地拒绝保留前缀（`api`、`_rpc`、`_plugin`、`health`、`web`、`v1`、`v1beta`、`plugin`、`mcp`、`agent`、`anthropic`、`openai`、`grok`、`kimi`、`gemini`、`antigravity`、`workbuddy`、`codebuddy`、`claude-desktop`）。校验规则与 `web/features/auth/panelSecurityHelpers.ts` 保持一致。
- 面板安全接口与中间件错误（除登录/改密沿用原 `{ok,code,error}` 外）使用前端 `PanelSecurityError` 解析的 `{ "error": "<code>", "message": "<text>" }` 结构；不要把入口 secret 返回给前端或写入审计日志。安全入口启用后，管理员浏览器若不携带保存时下发的 `ai-toolbox-panel-entry` Cookie，连 `/api/panel/*` 也会 404。
- `AI_TOOLBOX_ADMIN_PASSWORD_HASH` 支持 `user:$2b$...` 前缀，落库前会剥掉 `user:`；必须校验为合法 bcrypt 哈希（`$2a$/$2b$/$2y$` 且可由 bcrypt 解析），明文密码至少 8 位，否则跳过种子写入；环境播种只写一次，后续改 env 不会更新已存在的管理员。修改密码接口与登录共享同源 IP 失败锁定。
- 内置 Skill / 模型目录等 `include_str!` 资源（如 `tauri/resources/builtin_skills/ai-toolbox/**`、`tauri/resources/*.json`）在编译期嵌入；Docker 构建如果漏拷 `tauri/resources/` 会直接编译失败或丢失内容。
- Rust 工作区成员（`ai-toolbox`、`ai-toolbox-server`、`ai-toolbox-rpc-macros`）与 `cli/aitoolbox` 的版本由 `scripts/sync-tauri-version.mjs` / `scripts/set-tauri-version.mjs` 同步；漏同步 `Cargo.lock` 会让 Dockerfile 的 `cargo build --locked` 失败。发布工作流用 `scripts/check-versions.mjs` 校验全部清单（含根 `package.json`）。
- 桌面端自动更新能力在 server 模式为 `supportsDesktopUpdater=false`；Docker 升级必须重建/拉取镜像并重启容器。
- 不要给 `ai-toolbox-server` 添加桌面 feature 依赖（tauri/webkit/gtk 会把镜像拖成巨大且需要 X11 库）；headless feature 必须保持零 GUI 依赖。
- `ai_toolbox_lib::rpc::dispatch` 必须保持“同步域分发 + `call_rpc`/`RpcFuture` 堆装箱”结构：每个 `__rpc_*` 处理函数都经 `#[inline(never)] call_rpc` 包成 `Pin<Box<dyn Future>>`，`dispatch` 的 Future 只保存一个胖指针（单测 `dispatch_future_stays_small` 断言 ≤ 2 KiB）。若改回在 `async fn` 中直接 `.await`，未优化的 debug 构建会把全部命令状态机内联进同一栈帧，Windows 默认 2 MiB 的 tokio worker 栈在 `POST /_rpc/invoke/plugins_install` 等命令上直接栈溢出崩溃，禁止用 `RUST_MIN_STACK` 规避。

## 跨模块依赖

- 依赖 `ai_toolbox_lib`（`tauri/src/lib.rs` 的 `headless` 构建）：`app_paths`、`db`、`plugins`、`coding::proxy_gateway`、`coding::oauth_relay`、`control_api`、`host`。
- 依赖 `ai-toolbox-rpc-macros` 生成 `__rpc_*` 桥接；headless 宏展开契约见 `tauri/crates/rpc-macros/AGENTS.md`。
- 依赖 `web/` 构建产物（`scripts/build-web.mjs`，`VITE_RUNTIME=web`）与 `tauri/resources/**` 编译期资源。
- Docker 部署契约由根目录 `Dockerfile`、`.dockerignore`、`docker-compose.yml`、`.env.example` 与 `docs/docker-deployment.md` 共同维护。
- 前端通过 `web/platform/web-shim/` 与 `/api/panel/*`、`/_rpc/*`、`SSE /_rpc/events` 消费本 crate；`RuntimeCapabilities` 字段变化需同步 `web/platform/runtimeCapabilities.ts`。

## 最小验证

- `cargo test --manifest-path tauri/Cargo.toml -p ai-toolbox-server`（配置解析、认证/锁定、trusted proxy、单/分端口路由、OAuth 重放、上传下载、面板 IP 白名单/安全入口/安全审计、IP 黑名单与防爆破全链路、网关预检封禁/过期 Key/动态请求体上限等）。
- `node --test scripts/sync-tauri-version.test.mjs scripts/check-versions.test.mjs`。
- `docker compose -f docker-compose.yml config`（校验 compose 变量插值与语法）。
- 涉及 Dockerfile 改动时至少静态核对每个 `COPY` 路径与 `include_str!` / `include_bytes!` 目标存在，并确认 `node scripts/check-versions.mjs <version>` 通过。

## 何时更新本文件

- 修改环境变量、监听/分流规则、认证或安全边界、停机流程、Dockerfile 阶段结构、镜像内运行时（Bun/glibc/uid）时，同一任务内更新本文件；跨模块通用约束同步回根 `AGENTS.md`。
