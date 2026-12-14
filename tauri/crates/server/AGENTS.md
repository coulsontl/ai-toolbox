# tauri/crates/server

## 一句话职责

- 无头 Docker/远程服务端 `ai-toolbox-server`：复用 `ai_toolbox_lib`（`headless` feature）全部后端能力，在单个进程里提供面板静态站点、受保护 RPC/SSE、面板管理员认证、单端口反向代理网关与优雅停机。
- 不包含任何桌面 GUI/托盘/WebView 代码；`ai-toolbox` lib 依赖固定 `default-features = false, features = ["headless"]`。

## Source of Truth

- 环境变量与默认值：`src/config.rs`（`ServerConfig::from_lookup` 是纯解析入口，所有默认值和校验都在这里；改变量名/默认值必须同步 `docker-compose.yml`、`.env.example`、`docs/docker-deployment.md` 与 `src/tests.rs`）。
- 启动顺序、监听器、关闭预算：`src/bootstrap.rs`。
- 面板管理员与会话：SQLite `settings` 行的 `panel_admin` / `panel_refresh_tokens`；环境变量只在库中**没有** `panel_admin` 记录时首次播种，之后数据库是唯一事实源。
- 客户端 IP 与 HTTPS 判定：`src/trusted_proxies.rs`；未配置 `AI_TOOLBOX_TRUSTED_PROXIES` 时完全不信任 `X-Forwarded-*`，直接对端 TCP 地址即客户端 IP。
- 单端口路由分流：`src/http.rs::fallback_handler` 把 `gateway_proxy::is_gateway_path` 命中的路径转发给内部回环网关，`/health`、`/api/*`、`/_rpc/*`、`/_plugin/*` 永远不进入网关代理。
- 前端静态资源：`AI_TOOLBOX_UI_DIR`（默认可执行文件同目录 `ui/`；Docker 镜像为 `/app/ui`，由 `scripts/build-web.mjs --out-dir dist-web` 构建）。
- 编译期嵌入资源（内置 Skill、模型/供应商目录、插件 agent 包、页面桥接 JS）来自 `tauri/src/**` 与 `tauri/resources/**`，修改后 Docker 构建必须重新包含这些目录。

## 核心设计决策（Why）

- **共享后端而不是复制业务逻辑**：所有 1000+ 命令通过 `ai-toolbox-rpc-macros` 在 headless 下展开为 `__rpc_*` 桥接，`src/rpc_http.rs` 只做 HTTP/SSE/上传下载适配；禁止在 server crate 里另写配置解析或业务实现。
- **单端口模式是默认形态**：`AI_TOOLBOX_PANEL_PORT` 未设置时，面板监听 `AI_TOOLBOX_GATEWAY_PORT`（默认 37123），内部 `proxy_gateway` 绑定 `127.0.0.1:0`，面板通过每个进程随机生成的内部 peer secret（`x-ai-toolbox-internal-peer` 头）把 `/v1/*`、`/plugin/*`、`/anthropic`、`/openai`、`/gemini`、`/mcp` 等网关路径反向代理到回环网关；这样公网只暴露一个端口。
- **分端口模式**：`AI_TOOLBOX_PANEL_PORT` 与网关端口不同（相同值会被 `config.rs` 直接拒绝）时，面板监听 panel port，网关直接监听 `AI_TOOLBOX_HOST:AI_TOOLBOX_GATEWAY_PORT`；此时 server 的路由不再代理网关路径（命中网关路径返回 404），由部署方分别暴露两个端口。分端口模式下 `ai-toolbox-server healthcheck` 仍检查 `AI_TOOLBOX_GATEWAY_PORT` 的 `/health`（网关自身也有 `/health`）。
- **Fail-Closed**：`config.allow_no_key` 默认 false；网关在没有任何启用 API Key 时一律 401，面板创建第一把启用的 Key 后恢复。只有显式 `AI_TOOLBOX_ALLOW_NO_KEY=1` 才关闭。
- **认证边界**：管理员密码用 bcrypt(cost=10)；access token 仅存内存（2h，进程重启即失效），refresh token 在 SQLite 只存 SHA-256（30d，60s 轮换宽限，宽限外重放会吊销整条 session chain）。Cookie `ai-toolbox-panel` 为 HttpOnly + SameSite=Lax，仅当直接绝对 URI 是 https 或**可信反代**发来 `X-Forwarded-Proto: https` 时加 `Secure`。登录失败按真实客户端 IP 计数，5 次锁 5 分钟。
- **远程 OAuth 粘贴回调**：浏览器不在服务器本机时 provider 回调 `http://localhost:<port>` 无法到达容器；`src/http.rs` 的 `POST /api/oauth/complete-url`（需面板登录）调用 `coding::oauth_relay::complete_oauth_callback_url`，严格只允许 `http://localhost|127.0.0.1:<port>/...`、拒绝凭据/片段/反斜杠/`..`/保留端口，禁用重定向并对进程内等待中的 loopback 监听器重放 GET。
- **无头凭据存储**：桌面端用系统钥匙串，headless 用 `<data_dir>/plugins/keys/credentials.enc`（AES-256-GCM），主密钥优先 `AI_TOOLBOX_MASTER_KEY`（64 hex 或 base64 32 字节，无效值 fail-closed），否则读写时使用/生成 `<data_dir>/plugins/keys/master.key`（Unix `0600`）。
- **Docker 镜像形态**：`Dockerfile` 以 `debian:13-slim`（glibc 2.41）为运行时，Rust 在 `rust:1-bookworm`（glibc 2.36）上原生/交叉编译（glibc 向前兼容）；amd64 构建机交叉编译 arm64 时使用 aarch64 GNU C 工具链，不经过 QEMU。非 root 用户 `nonroot`（uid/gid 65532），`/data` 为其 home 与唯一持久卷；`/usr/local/bin/bun` 预装与 `tauri/src/plugins/bun_runtime.rs` 一致的固定版本并通过构建期 SHA-256 校验，插件宿主直接把它当 system Bun 使用。`tini` 作为 PID 1 转发 SIGTERM。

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

- 环境变量名/默认值变化只改 `config.rs` 会导致 compose、文档与测试漂移；`src/tests.rs::config_parses_defaults_and_env_overrides` 锁定所有变量名与默认值。
- `AI_TOOLBOX_PANEL_PORT` 等于 `AI_TOOLBOX_GATEWAY_PORT` 是启动错误，不是回退到单端口；空字符串视为未设置。
- `AI_TOOLBOX_DATA_DIR` 必须在启动最早期（`bootstrap::init_data_dir_from_env`）规范化为绝对路径并写入 `app_paths` 全局状态；相对路径基于 `current_dir` 解析。
- 单端口模式的网关路径分流列表由 `gateway_proxy::is_gateway_path` 维护；新增 Magpie/网关根路由时必须同步，否则会被 SPA fallback 吞掉。保留面板路径（`/health`、`/api*`、`/_rpc*`、`/_plugin*`）永远不能在单端口模式被转发。
- `trusted_proxies` 解析支持逗号/分号/空白分隔的 IP 或 CIDR；无效项只 warn 并忽略。前端 `web_approve` 映射为 `ControlApiApprovalMode::AlwaysAsk`，`auto_approve` 映射为自动通过；`AI_TOOLBOX_CONTROL_API_MODE` 每次启动都会覆盖数据库里的 approval_mode（`bootstrap.rs` 显式 save），所以不要只改数据库期望生效。
- `AI_TOOLBOX_ADMIN_PASSWORD_HASH` 支持 `user:$2b$...` 前缀，落库前会剥掉 `user:`；环境播种只写一次，后续改 env 不会更新已存在的管理员。
- 内置 Skill / 模型目录等 `include_str!` 资源（如 `tauri/resources/builtin_skills/ai-toolbox/**`、`tauri/resources/*.json`）在编译期嵌入；Docker 构建如果漏拷 `tauri/resources/` 会直接编译失败或丢失内容。
- Rust 工作区成员（`ai-toolbox`、`ai-toolbox-server`、`ai-toolbox-rpc-macros`）与 `cli/aitoolbox` 的版本由 `scripts/sync-tauri-version.mjs` / `scripts/set-tauri-version.mjs` 同步；漏同步 `Cargo.lock` 会让 Dockerfile 的 `cargo build --locked` 失败。发布工作流用 `scripts/check-versions.mjs` 校验全部清单。
- 桌面端自动更新能力在 server 模式为 `supportsDesktopUpdater=false`；Docker 升级必须重建/拉取镜像并重启容器。
- 不要给 `ai-toolbox-server` 添加桌面 feature 依赖（tauri/webkit/gtk 会把镜像拖成巨大且需要 X11 库）；headless feature 必须保持零 GUI 依赖。

## 跨模块依赖

- 依赖 `ai_toolbox_lib`（`tauri/src/lib.rs` 的 `headless` 构建）：`app_paths`、`db`、`plugins`、`coding::proxy_gateway`、`coding::oauth_relay`、`control_api`、`host`。
- 依赖 `ai-toolbox-rpc-macros` 生成 `__rpc_*` 桥接；headless 宏展开契约见 `tauri/crates/rpc-macros/AGENTS.md`。
- 依赖 `web/` 构建产物（`scripts/build-web.mjs`，`VITE_RUNTIME=web`）与 `tauri/resources/**` 编译期资源。
- Docker 部署契约由根目录 `Dockerfile`、`.dockerignore`、`docker-compose.yml`、`.env.example` 与 `docs/docker-deployment.md` 共同维护。
- 前端通过 `web/platform/web-shim/` 与 `/api/panel/*`、`/_rpc/*`、`SSE /_rpc/events` 消费本 crate；`RuntimeCapabilities` 字段变化需同步 `web/platform/runtimeCapabilities.ts`。

## 最小验证

- `cargo test --manifest-path tauri/Cargo.toml -p ai-toolbox-server`（配置解析、认证/锁定、trusted proxy、单/分端口路由、OAuth 重放、上传下载等）。
- `node --test scripts/sync-tauri-version.test.mjs scripts/check-versions.test.mjs`。
- `docker compose -f docker-compose.yml config`（校验 compose 变量插值与语法）。
- 涉及 Dockerfile 改动时至少静态核对每个 `COPY` 路径与 `include_str!` / `include_bytes!` 目标存在，并确认 `node scripts/check-versions.mjs <version>` 通过。

## 何时更新本文件

- 修改环境变量、监听/分流规则、认证或安全边界、停机流程、Dockerfile 阶段结构、镜像内运行时（Bun/glibc/uid）时，同一任务内更新本文件；跨模块通用约束同步回根 `AGENTS.md`。
