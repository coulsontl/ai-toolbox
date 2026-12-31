# AI Toolbox Docker / Headless 部署与容器内操作

本文面向使用 Docker / Headless 形态（`ai-toolbox-server`）的用户与 AI Agent。服务端与桌面端共享同一套 Rust 后端（`headless` feature 编译），但 Docker 镜像不包含 Tauri GUI、系统托盘、自动更新、本机 CLI 接管与 WSL 能力。运行时配置以 `tauri/crates/server/src/config.rs`、镜像 `Dockerfile` 与 `docker-compose.yml` 为准。

## 1. 形态与镜像构成

- 运行时镜像基于 `debian:13-slim`（glibc 2.41）；PID 1 为 `tini`，负责转发 `SIGTERM`。
- 容器以非 root 用户 `nonroot`（`uid=65532`、`gid=65532`，`HOME=/data/home`）运行，唯一持久卷为 `/data`。所有 XDG 目录与 `HOME` 都在 `/data` 下，不写入容器可写层。
- 镜像内置：
  - `/usr/local/bin/ai-toolbox-server`：零 GUI 依赖的无头服务端，单进程提供面板静态站点、受保护 RPC/SSE、面板管理员认证与单端口反向代理网关，并执行优雅停机。
  - `/usr/local/bin/aitoolbox`：与桌面端同源的 CLI 客户端，在容器内操作本机 Control API。
  - `/usr/local/bin/bun`：固定版本 `1.4.2`，构建时强制校验 SHA-256（`amd64` 为 `bun-linux-x64-baseline.zip`，`arm64` 为 `bun-linux-aarch64.zip`）；插件宿主识别为系统 Bun，不联网下载。
  - `/usr/local/bin/node` / `npm` / `npx`：固定版本 `Node.js 24.24.0`（来自 `node:24.24.0-trixie-slim`，与 `debian:13-slim` 同 glibc）；镜像设置 `NPM_CONFIG_CACHE=/data/cache/npm` 与 `NPM_CONFIG_UPDATE_NOTIFIER=false`。
  - 系统 `python3` + `python3-venv`（提供 `/usr/local/bin/python` 软链）：插件与 MCP server 的真实系统 Python 与虚拟环境，避免首次运行下载解释器。
  - `/usr/local/bin/uv` 与 `/usr/local/bin/uvx`：固定版本 `0.13.7`（来自 `ghcr.io/astral-sh/uv:0.13.7`），用于 Python 工具链。
  - 系统 `git` 与 `openssh-client`：支持 Git / monorepo 子目录插件安装、`git ls-remote` 更新检查与源码刷新、Skills 的 Git 拉取，以及 `git+ssh://` / SSH 同步所需的 OpenSSH 客户端。
  - `/app/ui`：浏览器面板静态资源；`/app/LICENSE`、`/app/NOTICE`、`/app/licenses`。
- 多阶段构建：`node:22-bookworm-slim` 构建前端（corepack + pnpm），`rust:1-bookworm` 构建服务端与 CLI（`amd64 → arm64` 使用 aarch64 交叉工具链，不经 QEMU），`debian:13-slim` 拉取并校验 Bun，`node:24.24.0-trixie-slim` 提供运行期 `node` / `npm` / `npx`，`ghcr.io/astral-sh/uv:0.13.7` 提供运行期 `uv` / `uvx`，运行期 `debian:13-slim` 安装系统 `python3` + `python3-venv`。bookworm（glibc 2.36）构建的二进制在 debian:13（glibc 2.41）上向前兼容。
- 所有持久状态都在 `/data`：SQLite 主库、日志、插件包与运行态、凭据、网关数据、Skills 中央仓库、缓存、`HOME` 等。
- **Git 来源的凭据与主机校验**：容器以 `nonroot` 运行（`HOME=/data/home`）。HTTP(S) 与 `git+http(s)://` URL 禁止嵌入用户名、密码或 Token，需使用系统 git credential helper 或 SSH key；`git+http://` 明文传输仅限可信内网。使用 `git+ssh://` 时需预先在 `/data/home/.ssh/known_hosts` 配置已知主机指纹——Git 非交互运行默认带 `GIT_SSH_COMMAND="ssh -o BatchMode=yes"` 严格校验主机指纹，不会弹出交互确认；相关私钥与 `known_hosts` 建议放在 `/data/home/.ssh/`（位于 `/data` 卷内，注意归属 `65532:65532` 且私钥权限收紧）。

## 2. 快速部署与端口拓扑

### 2.1 快速启动（单端口，默认）

```bash
# 1. 准备数据目录并交给容器内 nonroot 用户
mkdir -p data
sudo chown -R 65532:65532 data

# 2. 准备环境变量（按需编辑 .env）
cp .env.example .env

# 3. 构建并启动
docker compose up -d --build

# 4. 查看状态与日志
docker compose ps
docker compose logs -f ai-toolbox
```

> **数据目录权限是必须步骤**：如果让 Docker 自动创建 `./data`，目录会归 root 所有，容器内 uid 65532 无法创建 SQLite、日志等文件而启动失败。已有数据目录升级后也要保持 `chown -R 65532:65532 data`。

预构建多架构镜像（`linux/amd64` / `linux/arm64`，发版时由 GitHub Actions 自动构建）：不想本地构建时，可将 `docker-compose.yml` 的 `image:` 改为 `ghcr.io/coulsontl/ai-toolbox:latest`（或 `:beta`、`:<version>`；Docker Hub 启用后为 `<DOCKERHUB_USERNAME>/ai-toolbox:latest` / `:beta`），注释 `build:` 段后执行 `docker compose pull && docker compose up -d`（`data` 目录仍需先 `chown -R 65532:65532`）。正式版 tag 为 `<version>`、`v<version>`、`<major>.<minor>`、`<major>`、`latest`、`beta`；手动滚动的 Beta 版只写 `<version>` 与 `beta`，不会移动 `latest`；`beta` 由正式版与滚动 Beta 共同更新，始终指向最近一次发布的镜像。Docker Hub 发布需在仓库 Secrets 配置 `DOCKERHUB_USERNAME` 与 `DOCKERHUB_PASSWORD`（值为 Docker Hub Personal Access Token，同时兼容旧名 `DOCKERHUB_TOKEN`）；未配置时仅发布到 GHCR。

默认单端口拓扑：

- 面板：`http://<主机IP>:37123/web/`（访问根路径 `/` 或 `/web` 会 `302` 跳转到 `/web/` 并保留查询串；仅 `GET`/`HEAD`，其它方法返回 404）
- 网关：`http://<主机IP>:37123/v1`（OpenAI 兼容；其他协议与插件入口见面板展示，如 `/plugin/<id>/...`、`/anthropic`、`/v1beta`）
- 面板与网关共用 `AI_TOOLBOX_GATEWAY_PORT`（默认 `37123`）。面板进程把网关路径（`/v1/*`、`/plugin/*`、`/anthropic`、`/openai`、`/grok`、`/kimi`、`/gemini`、`/antigravity`、`/claude-desktop`、`/workbuddy`、`/codebuddy`、`/jina`、`/typesafe`、`/doubao`、`/v1beta`、精确 `/mcp` 与 `/mcp/*`（如 `/mcp/plugins`）、`/agent`、`/dashboard`（含经典查余额路径 `/dashboard/billing/*`）、`/chat/completions`、`/responses`、`/messages`、`/api/hello` 等）反向代理到只监听 `127.0.0.1` 随机端口的内部网关。面板静态资源统一挂在 `/web/*` 下，`/v1/magpie`、`/mcp` 等根路径不会被面板 SPA 占用。面板监听与内部网关监听分离，热重启网关不会中断面板访问。
- **非对话接口入口**：embeddings、rerank、systemone、decisions、图像、音频与视频等非对话接口以 `/plugin/model-router/...` 与 `/plugin/<channel_id>/...` 为主入口（视频任务单条路径同样是 `/plugin/<channel_id>/v1/videos/{id}` 或 `/plugin/<channel_id>/doubao/v3/contents/generations/tasks/{id}`）。根路径 `/v1/*` 是 Magpie `<provider>/<model>` 兼容面，包含 `/v1/videos`（`model` 写 `<provider>/<model>`）与 `/v1/videos/{id}`（`GET`/`DELETE`）。`/jina`、`/typesafe`、`/doubao`、`/v1beta` 前缀供单端口反代把这类网关路径直通给内部网关路由使用，避免被面板 SPA fallback 吞掉。
- 单端口代理在读取请求体前先执行 IP 封禁预检（命中返回 429 `ip_temporarily_banned` + `Retry-After`，永久封禁不带该头）与 Fail-Closed 轻量预认证（全局 IP 白名单 + API Key）；请求体上限由 `ProxyGatewaySettings.max_request_body_mb` 控制（默认 200，范围 1..=512），环境变量 `AI_TOOLBOX_MAX_REQUEST_BODY_MB` 优先并实时生效，单端口代理预读超限返回 413 `payload_too_large`，转发到内部网关后由网关自身拒绝时返回 413 `request_body_too_large`（错误体为 `{ "error": { "code": "request_body_too_large", ... } }`）。

### 2.2 分端口（面板与网关分开暴露）

适用于只把网关端口暴露公网、面板留在内网或本机的场景：

1. 在 `.env` 设置 `AI_TOOLBOX_PANEL_PORT=37124`。该值必须与 `AI_TOOLBOX_GATEWAY_PORT` 不同，否则启动失败。
2. 在 `docker-compose.yml` 的 `ports:` 中取消面板端口映射的注释（示例中可写成 `127.0.0.1:37124:37124` 仅绑定宿主回环）。
3. 执行 `docker compose up -d` 重建容器。

分端口模式下：

- 管理面板（`/web/*` 界面、`/api/*`、`/_rpc/*`、`/_plugin/*`）监听面板端口，由管理员登录保护；访问 `/` 或 `/web` 同样 `302` 跳转到 `/web/`；
- 网关只在 `AI_TOOLBOX_GATEWAY_PORT`（默认 `37123`），由 API Key 保护；
- 面板端口不再转发网关路径，访问面板端口上的网关路径会返回 404，属预期行为。

### 2.3 健康检查

镜像内置 `HEALTHCHECK`（`--interval=30s --timeout=5s --start-period=15s --retries=3`），执行 `/usr/local/bin/ai-toolbox-server healthcheck`：

- 连接地址按 `AI_TOOLBOX_HOST` 解析：空或 `localhost` 用 `127.0.0.1`；`0.0.0.0`/`::` 通配地址回落 `127.0.0.1`；具体 IP 直连该地址。端口取 `AI_TOOLBOX_GATEWAY_PORT`（默认 `37123`）。
- 请求 `GET /health`，要求 HTTP 200 且 JSON 中 `gatewayRunning != false`，单次超时 5 秒。
- 分端口模式下检查的是网关端口的 `/health`；即使面板正常，网关未运行（`gatewayRunning=false`）仍会 unhealthy。

### 2.4 插件页面独立入口（可选，用于逐插件 `allow-same-origin`）

默认单端口 / 分端口部署中，插件页面 `/_plugin/*` 与主管理面板同源（相对路径），无头模式下逐插件页面策略的 `allow-same-origin` 会被**前后端双重硬拒绝**（服务端 `PUT /v1/plugins/:id/page-policy` 开启 `allowSameOrigin: true` 返回 400，页面打开时 `effectiveAllowSameOrigin` 强制为 `false`），以防止插件页面携带面板 Cookie 或访问同源 `/_rpc`。要让无头部署中的插件页面与主面板异源、从而安全启用逐插件 `allow-same-origin`，需配置以下两个变量之一（或同时配置）：

- **`AI_TOOLBOX_PLUGIN_PORT`**：为 `/_plugin/*` 启动独立监听端口。该端口只挂载 `/_plugin/*`（页面文件、页面服务代理与桥接），其它路径一律返回 404；不暴露 `/_rpc`、`/api/panel`、静态面板或网关路由。设置后，主面板/网关端口不再提供 `/_plugin/*`。必须与 `AI_TOOLBOX_GATEWAY_PORT` 和 `AI_TOOLBOX_PANEL_PORT` 不同，否则启动失败。仅配置端口时，插件页面 URL 按请求 `Host` + 端口自动生成（例如请求 `Host: toolbox.example.com` 时得到 `http://toolbox.example.com:<PLUGIN_PORT>/_plugin/...`；经 TLS 反代时按 `X-Forwarded-Proto` 推导 `https`），因此反向代理必须正确传递 `Host` 与 `X-Forwarded-Proto`（并配置 `AI_TOOLBOX_TRUSTED_PROXIES`）。
- **`AI_TOOLBOX_PLUGIN_ORIGIN`**：声明浏览器可见的插件页面外部 origin（例如 `https://plugins.example.com`）。必须是严格的 `http(s)` origin（无路径、查询、片段、凭据，可带尾部 `/`），非法值导致启动失败；若同时设置 `AI_TOOLBOX_PUBLIC_URL`，其 origin 必须与 `AI_TOOLBOX_PLUGIN_ORIGIN` 不同，否则启动失败。配置后插件页面 URL 直接使用该 origin；`isolatedOrigin` 以它与面板 origin（`AI_TOOLBOX_PUBLIC_URL` 的 origin 或当前请求 origin）是否不同判定。

两者都不配置（单端口同源）时，`plugin page-policy get <id>` 的 `isolatedOrigin=false`、`isolatedOriginReason` 会提示需要配置 `AI_TOOLBOX_PLUGIN_PORT` 或异源 `AI_TOOLBOX_PLUGIN_ORIGIN`。逐插件 `allow-same-origin` 仍需用户通过 `aitoolbox plugin page-policy set <pluginId> --allow-same-origin true`（或桌面插件详情）显式批准，默认 `false`；`allowExternalCsp` 同样默认 `false`，见 `references/plugins.md` §5.5.1。

Docker Compose 配置片段示例（独立插件端口 + 反代外部 origin 二选一）：

```yaml
services:
  ai-toolbox:
    ports:
      - "${AI_TOOLBOX_GATEWAY_PORT:-37123}:${AI_TOOLBOX_GATEWAY_PORT:-37123}"
      # 独立插件页面端口（可选）：与网关/面板端口不同，需在防火墙/反代放行
      - "${AI_TOOLBOX_PLUGIN_PORT:-37125}:${AI_TOOLBOX_PLUGIN_PORT:-37125}"
    environment:
      # 方案 A：仅用独立端口；反代需正确传递 Host 与 X-Forwarded-Proto
      AI_TOOLBOX_PLUGIN_PORT: ${AI_TOOLBOX_PLUGIN_PORT:-37125}
      # 方案 B：使用与 AI_TOOLBOX_PUBLIC_URL 异源的外部插件域名（配置后优先于端口推导 URL）
      # AI_TOOLBOX_PLUGIN_ORIGIN: https://plugins.example.com
      # 若经反向代理终止 TLS，把反代对端 IP/CIDR 加入可信代理白名单
      AI_TOOLBOX_TRUSTED_PROXIES: ${AI_TOOLBOX_TRUSTED_PROXIES:-}
```

> 独立监听器绑定 `AI_TOOLBOX_HOST`（默认 `0.0.0.0`），容器内无需额外用户或目录；它只负责 `/_plugin/*`，`/_rpc`、`/api/panel`、面板静态资源与网关路由仍只在主端口提供。使用 `AI_TOOLBOX_PLUGIN_ORIGIN` 时，外部域名需反向代理到插件监听端口（若同时配置 `AI_TOOLBOX_PLUGIN_PORT`）或面板端口（未配置独立端口时，主端口仍承载 `/_plugin/*`）。

## 3. 环境变量完整对照表

`docker-compose.yml` 的 `environment:` 已透传下表中 15 个常用变量；`AI_TOOLBOX_PLUGIN_PORT`、`AI_TOOLBOX_PLUGIN_ORIGIN`、`AI_TOOLBOX_IP_WHITELIST_DISABLE`、`AI_TOOLBOX_PANEL_ENTRY_DISABLE`、`AI_TOOLBOX_IP_BAN_DISABLE`、`AI_TOOLBOX_MAX_REQUEST_BODY_MB` 目前未写入 compose 且 `.env.example` 也未列出，使用 Compose 时需手动把对应 `- KEY: ${KEY:-}` 行加入 `environment:`（仅写进 `.env` 不会注入容器），或改用 `docker run -e`。`config.rs` 是服务端运行时变量名、解析规则与默认值的唯一事实源；`AI_TOOLBOX_MASTER_KEY` 由 `host/file_credentials.rs` 读取；`TZ` 由镜像 `ENV` / compose 提供并被 tzdata/chrono 读取。

| 变量 | 默认值 | 说明 |
|---|---|---|
| `AI_TOOLBOX_DATA_DIR` | `/data`（镜像 `ENV` / compose 默认） | 数据根目录（SQLite、日志、插件、凭据、缓存、Skills 都在这里）；必须是可写目录。镜像内固定挂载 `/data`；未设置时回落到进程解析出的数据目录。 |
| `AI_TOOLBOX_HOST` | `0.0.0.0`（镜像 `ENV` 默认） | 容器内监听地址（IP，或 `localhost`）；保持 `0.0.0.0`，否则宿主端口映射无法访问。 |
| `AI_TOOLBOX_GATEWAY_PORT` | `37123`（镜像 `ENV` 默认） | 网关端口；单端口模式下同时承载管理面板。必须是 1–65535 的端口号。 |
| `AI_TOOLBOX_PANEL_PORT` | 空 | 留空为单端口模式；设置后启用分端口，值必须与 `AI_TOOLBOX_GATEWAY_PORT` 不同。 |
| `AI_TOOLBOX_PLUGIN_PORT` | 空 | 可选的独立插件页面监听端口，必须与 `AI_TOOLBOX_GATEWAY_PORT` 和 `AI_TOOLBOX_PANEL_PORT` 不同（否则启动失败）。设置后独立监听器只提供 `/_plugin/*`（不暴露 `/_rpc`、`/api/panel`、静态面板或网关路由），主面板/网关端口不再提供 `/_plugin/*`；仅配置端口时插件页面 URL 按请求 `Host` + 端口生成。无头模式下该独立端口与主面板异源，可用于逐插件 `allow-same-origin`。 |
| `AI_TOOLBOX_PLUGIN_ORIGIN` | 空 | 可选的外部插件页面 origin（如 `https://plugins.example.com`）。必须是严格 `http(s)` origin（无路径、查询、凭据，可带尾部 `/`），非法值导致启动失败；若同时设置 `AI_TOOLBOX_PUBLIC_URL`，两者 origin 必须不同，否则启动失败。配置后插件页面 URL 使用该 origin，并视为与主面板异源。 |
| `AI_TOOLBOX_UI_DIR` | `/app/ui`（镜像 `ENV` 默认） | 面板静态资源目录（镜像构建产物）；未设置时回落到可执行文件同级的 `ui` 目录。 |
| `AI_TOOLBOX_PUBLIC_URL` | 空 | 对外访问地址（含协议，可带子路径，例如 `https://toolbox.example.com`），用于面板展示外部网关/MCP/插件端点与插件页面 CSP 外部 origin。 |
| `AI_TOOLBOX_IS_DOCKER` | `1`（镜像 `ENV`；未设置时检测 `/.dockerenv`） | 标记 Docker 运行形态，前端据此显示 Docker 升级提示；布尔值非法时回落到 `/.dockerenv` 检测。 |
| `AI_TOOLBOX_ADMIN_USER` | 空 | 首次播种的面板管理员用户名；仅在数据库没有 `panel_admin` 记录时生效。 |
| `AI_TOOLBOX_ADMIN_PASSWORD` | 空 | 首次播种的明文密码（至少 8 位，不足 8 位会被跳过并告警）；启动时自动转为 bcrypt 哈希，库中只存哈希。 |
| `AI_TOOLBOX_ADMIN_PASSWORD_HASH` | 空 | 首次播种的 bcrypt 哈希（必须以 `$2a$` / `$2b$` / `$2y$` 开头且格式、成本合法，支持 `user:$2b$...` 前缀）；无效哈希会被跳过并告警；与明文密码二选一。 |
| `AI_TOOLBOX_ALLOW_NO_KEY` | `0`（false） | Fail-Closed 开关。`0` 时来自非回环地址的受保护网关请求必须携带有效且已启用的 API Key 并通过全局/单 Key IP 白名单，否则 401/403；仅在完全可信内网才设 `1`。布尔值非法时按 `false`。 |
| `AI_TOOLBOX_IP_WHITELIST_DISABLE` | `0`（false） | 应急开关：设为 `1`/`true`/`yes`/`on` 时临时停用面板中配置的全局 IP 白名单（面板与网关范围同时放行，`GET /api/panel/security` 返回 `ipWhitelist.disabledByEnv: true`），不改动 `panel_security` 里的白名单配置；但启动时的网关白名单同步会把 `api_key_allowed_ips` 清空并持久化：若已保存过 `panel_security`，移除该变量重启后会按面板白名单重新同步恢复；若从未保存过 `panel_security`，原先在 API 密钥页配置的旧全局白名单会被清空且不会自动恢复，需重新填写。 |
| `AI_TOOLBOX_PANEL_ENTRY_DISABLE` | `0`（false） | 应急开关：设为 `1`/`true`/`yes`/`on` 时临时停用管理面板安全入口（无需入口路径与 Cookie 即可访问 `/web/` 与面板接口，`GET /api/panel/security` 返回 `panelEntry.disabledByEnv: true`），不改动数据库里的配置；移除该变量并重启即恢复。 |
| `AI_TOOLBOX_IP_BAN_DISABLE` | `0`（false） | 应急开关：设为 `1`/`true`/`yes`/`on` 时临时停用面板与网关的全部 IP 封禁拦截，并停止自动封禁计数（列表/手动封禁/解封仍可用，`GET /api/panel/security/bans` 返回 `disabledByEnv: true`），不改动数据库里的封禁与策略配置；移除该变量并重启即恢复。 |
| `AI_TOOLBOX_MAX_REQUEST_BODY_MB` | 空 | 网关与单端口代理的请求体上限（MiB），优先于已保存的 `maxRequestBodyMb`（默认 200，clamp 到 1..=512），实时生效且不写库；空值或非数字忽略。 |
| `AI_TOOLBOX_TRUSTED_PROXIES` | 空 | 可信反向代理白名单，逗号/分号/空格分隔的 IP 或 CIDR。只有来自白名单对端的 `X-Forwarded-For` / `X-Forwarded-Proto` 才会被信任；无效条目会被忽略并告警。 |
| `AI_TOOLBOX_CONTROL_API_MODE` | `read_only` | 容器内本机 Control API 审批策略：`read_only`（也接受 `readonly`）、`web_approve`（`web-approve`，写操作在面板审批）、`auto_approve`（`auto-approve`，自动通过所有写操作，风险高）；其他值会导致启动失败。 |
| `AI_TOOLBOX_MASTER_KEY` | 空 | 可选的无头凭据加密主密钥，64 位 hex 或 base64 编码的 32 字节。留空时自动使用/生成 `/data/plugins/keys/master.key`；填了无效值会 fail-closed 拒绝凭据读写。 |
| `TZ` | `Asia/Shanghai`（镜像 `ENV` / compose） | 进程时区，影响按天切分的日志/报表、定时任务等。不在 `config.rs` 中解析，由 tzdata/chrono 读取。 |

其他约定与内部变量：

- `AI_TOOLBOX_CONTROL_FILE`（默认 `$HOME/.ai-toolbox/control.json`）：`aitoolbox` CLI 读取的 Control API 发现文件路径；容器内 `HOME=/data/home`，默认即 `/data/home/.ai-toolbox/control.json`，一般无需设置。
- `AI_TOOLBOX_PLUGINS_DATA_DIR`、`AI_TOOLBOX_GATEWAY_HOST_TOKEN`、`MAGPIE_ADDR`：由服务端启动 Bun 插件宿主时自动注入子进程，**不要**在 `.env` 中手动设置。
- 布尔型变量（`AI_TOOLBOX_IS_DOCKER`、`AI_TOOLBOX_ALLOW_NO_KEY`、`AI_TOOLBOX_IP_WHITELIST_DISABLE`、`AI_TOOLBOX_PANEL_ENTRY_DISABLE`、`AI_TOOLBOX_IP_BAN_DISABLE`）接受 `1/true/yes/on` 与 `0/false/no/off`（大小写不敏感）。

## 4. 安全边界与认证

### 4.1 首次管理员注册与环境变量播种

> ⚠️ **首次管理员注册公网暴露风险提醒**：在面板完成首次管理员注册（或环境变量预置管理员）之前，任何能访问面板端口的人都可以抢先调用 `POST /api/panel/setup` 创建管理员账号并接管整个部署。首次初始化完成前不要将面板端口直接暴露到公网：
> - 优先将端口只绑定宿主回环，例如单端口临时使用 `127.0.0.1:37123:37123`，或分端口仅暴露网关、面板使用 `127.0.0.1:37124:37124`；
> - 也可以在首次启动前通过 `AI_TOOLBOX_ADMIN_USER` + `AI_TOOLBOX_ADMIN_PASSWORD`（至少 8 位）或 `AI_TOOLBOX_ADMIN_PASSWORD_HASH` 预置管理员；
> - 确认管理员已初始化并成功登录验证后，再对外开放面板端口（建议配合 HTTPS 反代与 `AI_TOOLBOX_TRUSTED_PROXIES`）。

- 默认方式：首次打开面板（任意路径）显示「初始化管理员账号」，填写用户名与至少 8 位密码后创建；`POST /api/panel/setup` 只能成功一次，之后再次调用返回 `already_initialized`。
- 无人值守播种：仅在 SQLite 中还没有 `panel_admin` 记录且提供了非空 `AI_TOOLBOX_ADMIN_USER` 时执行一次；之后**数据库是唯一事实源**，再改环境变量不会覆盖已有管理员。
- 播种校验：用户名超过 64 字符、密码为空或不足 8 位、bcrypt 哈希不是合法 `$2a$`/`$2b$`/`$2y$` 格式（支持 `user:$2b$...` 前缀）时会跳过播种并在日志打印警告，不会写入不可用记录。
- 管理员密码使用 bcrypt（cost 10）存储，只保存在容器卷 `/data/ai-toolbox.db`，不会同步到桌面端。
- 修改密码入口在面板「设置 → 安全设置 → 管理员账号与安全」；改密会吊销其它会话链，只保留当前会话。当前密码错误同样计入同源 IP 失败锁定。忘记密码只能通过恢复备份或手工清理 `settings` 中的 `panel_admin` 记录后重新初始化（操作前先备份 `/data`）。

### 4.2 会话 Cookie 与登录保护

- 登录成功后设置 `ai-toolbox-panel` Cookie：`HttpOnly; SameSite=Lax; Path=/`，有效期 30 天。只有直接绝对 URI 为 `https`，或请求来自 `AI_TOOLBOX_TRUSTED_PROXIES` 白名单且携带 `X-Forwarded-Proto: https` 时才附加 `Secure`。
- 单 Cookie 双段轮换：Access Token 只保存在进程内存（2 小时 TTL），**重启容器后需要重新登录**；Refresh Token 在 SQLite 中只保存 SHA-256 哈希（30 天 TTL），有 60 秒轮换宽限，宽限外重放会吊销整条会话链。
- 同一真实客户端 IP 默认连续 5 次登录失败会被锁定 5 分钟（HTTP 429 + `Retry-After`）；策略可在面板「IP 黑名单与防爆破」中配置（`panelLogin`：`enabled`、`progressiveEnabled`、`exemptLoopback`、`failureThreshold` 1..=100 默认 5、`baseBanMinutes` 1..=1440 默认 5、`banScope` `panel`/`all` 默认 `panel`）。开启 `progressiveEnabled` 时 24 小时内反复触发自动封禁按 3 倍递增（上限 1440 分钟），登录成功或管理员手动解封会重置递增级别与失败计数；不存在的用户名也会执行等时 bcrypt 校验，避免通过响应时间枚举账号；修改密码错误同样计入该 IP 锁定；回环地址在 `exemptLoopback` 开启时永不计数/封禁；内存跟踪表超过 1024 条时会自动清理过期/最旧记录，自动封禁与手动封禁持久化在 `panel_security.ipBans` 中，重启保留未过期条目。

### 4.3 反向代理与 `AI_TOOLBOX_TRUSTED_PROXIES`

- 默认留空：服务端**完全不信任** `X-Forwarded-For`、`X-Forwarded-Proto`，直接 TCP 对端地址就是客户端 IP。
- 只有直接对端 IP 命中 `AI_TOOLBOX_TRUSTED_PROXIES` 时，才会从右向左解析 `X-Forwarded-For` 得到真实客户端 IP，并信任 `X-Forwarded-Proto: https` 来给 Cookie 加 `Secure`。
- 登录失败锁定按解析后的真实客户端 IP 计数。如果反代后未配置可信代理，所有登录请求看起来都来自反代地址（如 Docker 网桥 IP），攻击者容易把管理员一起锁住。把反代对端地址加入白名单，例如用 `docker network inspect` 确认网桥地址后填具体 IP/CIDR。不要填 `0.0.0.0/0` 或过宽网段，否则客户端可伪造 `X-Forwarded-For` 绕过按 IP 锁定与审计。
- 公网部署请在反代层启用 HTTPS，并正确传递 `Host`、`X-Forwarded-For`、`X-Forwarded-Proto`；SSE（`/_rpc/events`）与长连接/流式响应需要关闭反代缓冲（服务端已返回 `X-Accel-Buffering: no`）。
- 设置 `AI_TOOLBOX_PUBLIC_URL` 为外部地址（可带子路径）后，面板展示的网关、MCP、插件端点会自动改写为外部地址。

### 4.4 Server Fail-Closed 网关鉴权

- `AI_TOOLBOX_ALLOW_NO_KEY` 默认 `0`。未设置为 `1` 时，来自**非回环地址**的受保护网关请求（`/health` 的 `GET`/`HEAD` 无认证探针例外，`POST /health` 仍受保护）必须携带有效且**已启用**的 `sk-atb-...` API Key，并通过全局与单 Key 来源 IP 白名单：
  - 没有任何启用的 API Key 时，非本机网关请求返回 HTTP 401（`error: invalid_api_key`），启动日志会打印 `Gateway Fail-Closed protection is active` 提示；
  - 管理员在面板的 Plugins / API 密钥页面创建并启用至少一把 Key 后，携带该有效 Key 且通过 IP 白名单的远程请求即可放行——即使桌面端的 `api_key_auth_enabled` 开关尚未手动打开（仅服务端 Fail-Closed 模式如此，桌面端行为保持不变）；
  - 缺失/无效/停用的 Key 返回 401 `invalid_api_key`；来源 IP 不在全局或该 Key 白名单返回 403 `api_key_ip_forbidden`。
- 单端口网关代理会在读取请求体之前先检查 IP 封禁（命中返回 429 `{ "error": "ip_temporarily_banned", ... }` + `Retry-After`，永久封禁不带该头，不读请求体也不转发内部网关）、全局网关 IP 白名单（未命中返回 403 `api_key_ip_forbidden` 并写 `security.ip_whitelist_denied` 审计）与上述轻量预认证；过期 Key 返回 401 `api_key_expired` 且**不**计入暴力枚举失败，缺失/无效/停用 Key 返回 401 `invalid_api_key` 并计入网关失败窗口（默认 15 分钟内超过 100 次封禁 60 分钟，策略可经 `/api/panel/security/bans/gateway-policy` 配置，触发新封禁时写 `security.ip_brute_force_banned` 审计并持久化到 `settings/gateway_ip_bans`）；请求体上限为动态生效值（`max_request_body_mb` 默认 200，`AI_TOOLBOX_MAX_REQUEST_BODY_MB` 优先），单端口代理预读超限返回 413 `payload_too_large`，内部网关自身拒绝时返回 413 `request_body_too_large`；单端口模式下 `/api/hello` 也会交给网关处理。
- **MCP 渠道作用域**：`/mcp/plugins`（兼容别名 `/mcp/magpie/tools`）会暴露所有渠道的插件工具。当 Fail-Closed 或 API Key 认证开启时，仅允许不限制渠道的全局 Key（`allowed_channel_ids` 为空）访问；携带渠道受限 Key 的请求返回 403 `api_key_channel_forbidden`。
- **经典 OpenAI 查余额接口**：网关本地与单端口反代提供 `GET`/`HEAD` 的 `/v1/dashboard/billing/subscription`、`/dashboard/billing/subscription`、`/plugin/model-router/v1/dashboard/billing/subscription` 以及对应 `.../billing/usage`（忽略末尾 `/`，其它方法 405）。始终要求有效且已启用的已配置 API Key（即使全局验证开关关闭；过期 401 `api_key_expired`，封禁 429，非回环受全局与单 Key IP 白名单 403 约束），但不检查渠道范围、模型白名单、限流与配额；`subscription` 返回密钥额度上限与 `accessUntil`（密钥过期 Unix 秒，未设 0），`usage` 支持 `start_date`/`end_date`（`YYYY-MM-DD`）并按明细与日汇总合并成本返回美分 `total_usage`；这两类路由不写入请求日志/统计。
- 客户端访问网关时使用 `Authorization: Bearer <API Key>` 或对应 provider 的认证头；不同协议入口（`/v1`、`/anthropic`、`/plugin/<id>/...`）共用同一套 Key 体系。
- 只有确实不需要网关鉴权的纯内网环境才考虑设置 `AI_TOOLBOX_ALLOW_NO_KEY=1`。

### 4.5 全局 IP 白名单与管理面板安全入口

入口在面板「设置 → 安全设置 → 面板与访问安全」（同页还包含「IP 黑名单与防爆破」，见 §4.6；安全设置是 server 模式下的独立设置菜单，内含「管理员账号与安全」与「面板与访问安全」）。配置保存在 SQLite `settings` 的 `panel_security` 记录中（随 `/data` 持久化），相关接口均需管理员会话：

- `GET /api/panel/security`：返回 `{ currentIp, trustedProxiesConfigured, ipWhitelist: { enabled, exemptLoopback, scope, rules, disabledByEnv }, panelEntry: { enabled, entryPath, disabledByEnv } }`。
- `PUT /api/panel/security/ip-whitelist`：保存全局 IP 白名单 `{ enabled, exemptLoopback, scope, rules: [{ cidr, remark? }] }`；写 `security.ip_whitelist_updated` 审计，并在保存后同步网关白名单。
- `PUT /api/panel/security/panel-entry`：保存管理面板安全入口 `{ enabled, entryPath }`；写 `security.panel_entry_updated` 审计，响应附带当前入口 Cookie（关闭或清空时下发清除 Cookie）。

**全局 IP 白名单**：

- 支持单 IP 与 CIDR 规则（自动归一化为网络地址、去重，备注最长 128 字符）；作用范围 `scope` 为 `all`（面板 + 网关）、`panel`（仅管理面板）或 `gateway`（仅网关）；`exemptLoopback` 开启时回环地址始终放行。启用时必须至少有一条合法规则，且作用范围包含面板时新规则必须放行当前请求来源 IP，否则返回 HTTP 400 `{ "error": "would_lock_out_current_ip" }` 防止误锁；回环豁免同样参与该预检。
- 面板范围（`/`、`/web`、`/web/*`、`/api/panel/*`、`/api/oauth/*`、`/_rpc/*`、`/_plugin/*` 及当前安全入口路径）未命中时返回 403 `{ "error": "ip_not_allowed" }`，并写拒访审计 `security.ip_whitelist_denied`（`detail={scope:"panel"}`）。
- 网关范围在单端口预检中未命中时返回 403 `{ "error": "api_key_ip_forbidden" }`，并写 `security.ip_whitelist_denied`（`detail={scope:"gateway"}`）；同时会同步到插件 API Key 的全局来源白名单 `api_key_allowed_ips`（保存后立即同步，启动时也会按 `panel_security` 同步一次），二者共用同一份数据源。`/health` 的 `GET`/`HEAD` 始终不受白名单、安全入口与封禁拦截。
- 应急解除：设置 `AI_TOOLBOX_IP_WHITELIST_DISABLE=1`（也接受 `true`/`yes`/`on`）并重启，面板与网关范围立即放行；`panel_security` 配置不被改动，但网关 `api_key_allowed_ips` 会被清空并持久化——已保存过 `panel_security` 时移除变量重启会按面板白名单重新同步；从未保存过 `panel_security` 时，原先在 API 密钥页配置的旧全局白名单不会自动恢复，需重新填写。

**管理面板安全入口**：

- 启用后需先访问 `/<entry_path>` 或 `/<entry_path>/`（GET/HEAD，路径区分大小写）：服务端返回 `302` 跳转到 `/web/`（保留查询串）并下发 `HttpOnly; SameSite=Lax; Path=/` 的 `ai-toolbox-panel-entry` Cookie（HTTPS 或可信反代 `X-Forwarded-Proto: https` 时带 `Secure`）。Cookie 值是该入口路径的 128 位 HMAC 令牌，修改入口路径或吊销后旧 Cookie 立即失效。
- `entryPath` 规范化（去首尾空白与 `/`）后必须是 6–64 位 `[A-Za-z0-9_-]`，且不能等于保留名称（大小写不敏感）：`api`、`_rpc`、`_plugin`、`health`、`web`、`v1`、`v1beta`、`plugin`、`mcp`、`agent`、`anthropic`、`openai`、`grok`、`kimi`、`gemini`、`antigravity`、`workbuddy`、`codebuddy`、`claude-desktop`；启用时路径必填，非法值返回 400 `invalid_input`。
- 启用且未携带有效 Cookie 时，访问 `/`、`/web`、`/web/*`、`/api/panel/*`、`/api/oauth/*`、`/_rpc/*`、`/_plugin/*` 一律返回 404 `{ "error": "not_found" }`，并写 `security.panel_entry_denied` 拒访审计。网关路径（`/v1/*`、`/v1beta/*`、`/plugin/*`、以及精确 `/mcp` 与 `/mcp/*`、`/agent/*` 等）与 `/health` 永远不受安全入口影响。
- 应急解除：设置 `AI_TOOLBOX_PANEL_ENTRY_DISABLE=1`（也接受 `true`/`yes`/`on`）并重启，无需入口路径与 Cookie 即可访问面板；不改动数据库配置，移除变量并重启即恢复。

**安全审计**：

- 以下事件写入主库 `/data/ai-toolbox.db` 的 `security_audit_logs` 表（v44 迁移，滚动保留最新 5000 行）：面板初始化/登录（成功、失败、锁定）/登出/改密（`panel.setup`、`panel.login`、`panel.login_locked`、`panel.logout`、`panel.change_password`），IP 白名单与安全入口变更（`security.ip_whitelist_updated`、`security.panel_entry_updated`），拒访（`security.ip_whitelist_denied`、`security.panel_entry_denied`），IP 封禁策略/手动封禁/解封/清空与网关自动封禁（`security.ip_ban_policy_updated`、`security.ip_manual_banned`、`security.ip_ban_removed`、`security.ip_brute_force_banned`），以及 Control API L1/L2 审批决策（`control_api.approval`）。不记录明文密码、Token 或入口 secret。
- 拒访类事件按 `(event_type, client_ip)` 每 60 秒最多记录一条（节流表硬上限 1024 条，超出丢弃新键），避免扫描器刷爆数据库。

### 4.6 IP 黑名单与防爆破（面板与网关共享）

面板「设置 → 安全设置 → 面板与访问安全 → IP 黑名单与防爆破」使用受保护接口 `/api/panel/security/bans`（以下均需管理员会话）：

- `GET /api/panel/security/bans`：返回 `{ disabledByEnv, currentIp, trustedProxiesConfigured, panelLogin, gatewayApi, items }`；`items` 合并面板封禁（`panel_login`、`manual`）与网关封禁（`gateway_api_key`、`manual`），按 `(ip, source)` 去重并按 `bannedAt` 倒序。持久化位置：面板策略与封禁在 SQLite `settings/panel_security`（`antiBruteForce`、`ipBans`），网关策略与封禁在 `settings/gateway_ip_bans`，零 Schema 迁移（保持 v44）；重启保留未过期封禁。
- `PUT /api/panel/security/bans/panel-policy`：保存面板登录防爆破策略（范围校验，越界 400 `invalid_input`），写 `security.ip_ban_policy_updated` 审计（`target=panel_login`）。`panelLogin.banScope=panel` 时自动封禁只拦截面板；`all` 时同时覆盖网关预检。
- `PUT /api/panel/security/bans/gateway-policy`：保存网关 API 暴力枚举策略（`enabled`、`threshold` 1..=10000、`windowSecs` 10..=86400、`banMinutes` 1..=43200、`exemptLoopback`），热更新并持久化，写 `security.ip_ban_policy_updated` 审计（`target=gateway_api_key`）。
- `POST /api/panel/security/bans`：手动封禁 `{ ip, durationMinutes?, reason? }`；`durationMinutes` 缺省、null 或 0 为永久；`source=manual`、`scope=all`（面板与网关同时生效）；目标 IP 等于当前管理员来源 IP 返回 400 `{ "error": "would_lock_out_current_ip" }` 防自锁；回环地址在豁免开启时拒绝；写 `security.ip_manual_banned` 审计（`target=规范 IP`，`detail={durationMinutes,permanent,reason}`）。
- `DELETE /api/panel/security/bans`：请求体 `{ "all": true }` 同时清空面板与网关封禁并持久化，写 `security.ip_ban_removed`（`target=all`、`detail={count}`）；或 `{ ip, source? }` 按来源解除面板封禁（`panel_login`/`manual` 匹配）并重置该 IP 失败窗口与递增级别，`source` 为空、`manual` 或 `gateway_api_key` 时同步解除网关封禁，返回 `{ removed, items }` 并写 `security.ip_ban_removed`（`target=规范 IP`）。
- 拦截语义：面板命中有效封禁时返回 403 `{ "error": "ip_banned", "message": "..." }`；其中 `panel_login` 自动封禁在 `/api/panel/login` 与 `/api/panel/change-password` 仍由处理器返回 429 + `Retry-After`，且**不会**拦截已携带有效管理员会话的自动封禁请求（避免管理员自锁），手动封禁则始终拦截。网关非探活请求命中任一有效封禁（含 `manual` 与 `banScope=all` 的 `panel_login` 封禁）时在读取请求体前返回 429 `ip_temporarily_banned` + `Retry-After`。
- 应急解除：设置 `AI_TOOLBOX_IP_BAN_DISABLE=1` 后所有封禁不再拦截且停止自动封禁计数（列表、手动封禁与解封仍可用，`disabledByEnv=true`），不改数据库配置；移除该变量并重启即恢复。

### 4.7 插件页面隔离与页面策略

- 无头单端口/分端口默认拓扑下，插件页面 `/_plugin/*` 与主管理面板同源：iframe 固定使用 `sandbox allow-scripts`（opaque origin），`connect-src` 只放行页面自身与 token 作用域服务代理，页面无法读取面板 Cookie 或调用同源 `/_rpc`。逐插件的 `allow-same-origin` 在此形态下被前后端双重硬拒绝（服务端 `PUT page-policy` 返回 400；页面打开时 `effectiveAllowSameOrigin` 强制为 `false`），不要尝试绕过。
- 配置 `AI_TOOLBOX_PLUGIN_PORT` 或与 `AI_TOOLBOX_PUBLIC_URL` 异源的 `AI_TOOLBOX_PLUGIN_ORIGIN` 后，插件页面由独立端口/域名提供，与主面板异源；此时用户可通过 `aitoolbox plugin page-policy set <pluginId> --allow-same-origin true`（或桌面插件详情）逐插件开启 `allow-same-origin`。开启后页面服务代理仍只接受 `Origin` 为空、`null` 或与插件页面 origin 完全一致的请求，其它来源 403；iframe 的 `frame-ancestors` 仅允许 `'self'` 与主面板 origin。
- 页面外链源（`aiToolbox.pageCsp` 的 `scriptSrc` / `connectSrc` / `imgSrc` / `frameSrc`）默认不进入 CSP，需用户通过 `--allow-external-csp true` 显式批准；升级或重装新增了未批准源时 `allowExternalCsp` 自动重置为 `false` 需重新审阅。
- 任何页面策略变更（`plugin page-policy set`）都会立即吊销该插件全部旧页面 token，下次打开页面按新 CSP / sandbox 重签；插件启停、重载或入口/服务端口/CSP/策略变化同样会撤销旧 token。
- 独立插件监听端口只挂载 `/_plugin/*`，不暴露 `/_rpc`、`/api/panel`、静态面板或网关路由；它仍使用同一套页面 token 校验（128 位 HMAC），不要把面板端口直接当作插件端口使用。
- 统一通知的内部通道 `POST /v1/magpie/notify` 只在网关主端口提供，且仅限本机回环 + `X-AI-Toolbox-Host-Token`（Bun 宿主注入），普通 API Key、远程连接与反代外部请求不可用，也不写请求日志/统计。
- 普通 `magpie.page` 页面进入 `page.service` 模式后不提供 `extension.tasks` / `extension.channels` / `extension.gateway` / `extension.notify` Bridge（`page.service` 页面只面向 Magpie 兼容根路由）；`fs` / `sqlite` / `net` / `process` / `tray` / `webview` 等扩展 Bridge 仅在扩展 Tab（`aiToolbox.tabs`）可用。

## 5. 容器内操作 `aitoolbox`

```bash
docker exec ai-toolbox aitoolbox status --json
docker exec ai-toolbox aitoolbox --help
```

- 镜像内置 `/usr/local/bin/aitoolbox`；容器内 `HOME=/data/home`，Control API 只监听容器内 `127.0.0.1`，发现文件默认 `/data/home/.ai-toolbox/control.json`（`0600`）。
- 宿主机上的 `aitoolbox` 无法直接访问容器的回环控制面：请通过 `docker exec ai-toolbox aitoolbox ...` 进入容器执行，或使用面板。不要读取、打印或提交发现文件中的 token。
- 审批策略由 `AI_TOOLBOX_CONTROL_API_MODE` 控制：默认 `read_only`（仅允许只读命令；写操作返回 `read_only`、退出码 4）；`web_approve` 在面板弹出审批；`auto_approve` 自动批准所有写操作，仅限可信环境。
- 完整命令树、授权风险等级与退出码见 `references/control-cli.md`。

## 6. Docker 模式与桌面端差异

- **模块与本地 CLI**：服务端默认可见模块为 `skills`、`mcp`、`gateway`、`plugins`、`image`、`ssh`；16 个本机 CLI Tab（Claude Code / Codex / OpenCode 等）与 WSL 默认隐藏。容器镜像不包含这些本地 CLI，不能做本机 CLI 接管；可在「设置 → 通用设置 → 模块显示」手动开启 CLI Tab，作为配置库与 SSH 同步源使用。
- **WSL 与 SSH**：`supportsWsl=false`，不支持 WSL；SSH 远端同步保留，为手动同步模型（点击「立即同步」或切换 active connection 才同步）。容器内 `~` 展开为 `/data/home`；若使用 `private_key_path`，请把私钥放在 `/data` 内或另行挂载到容器可读路径；远端需支持 POSIX Shell（远端 Windows `cmd.exe`/PowerShell 会在写入前拒绝）。
- **无系统钥匙串与凭据加密**：无头环境没有系统钥匙串，需要凭据库的密钥使用 AES-256-GCM 加密文件 `/data/plugins/keys/credentials.enc`；主密钥优先取 `AI_TOOLBOX_MASTER_KEY`（64 位 hex 或 base64 编码的 32 字节，无效值 fail-closed），否则自动使用/生成 `/data/plugins/keys/master.key`。生产部署推荐外置 `AI_TOOLBOX_MASTER_KEY`，避免主密钥与密文同卷保存；恢复数据时必须使用同一主密钥。
- **内置 Skill**：内置 `ai-toolbox` Skill 随二进制嵌入并写入 Skills 中央仓库（默认 `/data/skills/ai-toolbox`）；headless 构建或设置了 `AI_TOOLBOX_DATA_DIR` 的隔离目录不会自动写入宿主机 `~/.agents/skills`，仍可在面板中自行勾选要同步的工具目标。
- **远程 OAuth**：浏览器运行在用户自己的电脑上，授权后跳转的 `http://localhost:<port>/...` 指向浏览器本机而非服务器。请复制浏览器地址栏中的完整回调 URL，提交到「设置 → 安全设置 → 管理员账号与安全」中的「远程 OAuth 回调助手」（Codex 浏览器 OAuth 弹窗与插件登录弹窗内也有同样入口）。只接受 `http://localhost:<port>/...` 或 `http://127.0.0.1:<port>/...`，拒绝用户名/密码、片段、反斜杠、NUL、`..` 路径段与保留端口（面板/网关/Control API），禁止重定向，超时 15 秒，响应体最多保留 64 KB；等待中的回调流程 15 分钟内有效。支持 Codex 浏览器 OAuth、Gemini CLI、Antigravity 以及插件托管的 OAuth 登录。
- **导出与本地备份**：无头环境没有原生保存对话框，服务端将导出文件暂存到 `/data/tmp/exports`（通过 `capabilities.exportStagingDir` 暴露给前端），由浏览器通过 `/_rpc/download` 下载。`/_rpc/download` 与 `/_rpc/asset` 只允许读取数据目录白名单子目录（`tmp/uploads`、`tmp/exports`、`image`、`image-studio/assets`、`backups`、`skills` 以及 `home/skill-group-*.json`），不会提供 `plugins/keys/`、`ai-toolbox.db`、`credentials.enc` 等敏感文件（返回 403）；作为 asset 返回的 `.html`/`.htm`/`.svg` 会附带 `Content-Security-Policy: sandbox`；上传文件名中的 `:`、`<`、`>`、`"`、`\`、`|`、`?`、`*` 等 Windows 非法字符会被替换为 `_`。备份加密密码也保存在 `/data/plugins/keys/credentials.enc`，请连同主密钥一起安全保存。
- **其他桌面能力**：无托盘、自动启动、保持唤醒、迷你浏览器、原生目录/文件对话框与本机 CLI 接管；`supportsDesktopUpdater=false`，面板不提供进程内自动更新。
- **无头下不可用的插件扩展能力**：系统托盘菜单（`aiToolbox.tray` 与 `window.aiToolbox.tray.setItems` / `getItems`）与隔离原生 Webview（`window.aiToolbox.webview.*`）在无头/Docker 模式返回 `unsupported_in_headless` 错误（`tray.clear()` 为 no-op）；插件页面应捕获该错误并降级，不要依赖这两类能力。

## 7. 优雅停机、升级与排障

### 7.1 优雅停机

- PID 1 为 `tini`，负责把 `SIGTERM` 转发给 `ai-toolbox-server`。进程内停机预算 55 秒：停止接收新 HTTP 连接并最多等待 15 秒排空在途请求 → 停止网关（关闭 WebSocket 并刷新 model-health）→ 停止插件运行时（定时任务、Reader worker、Bun 宿主）→ 清理临时文件与 Control API 发现文件 → SQLite WAL checkpoint。
- `docker-compose.yml` 中的 `stop_grace_period: 65s` 必须保留；否则 Docker 默认 10 秒后会 `SIGKILL`。

### 7.2 升级

- 容器内不支持桌面端那种进程内自动更新（`supportsDesktopUpdater=false`）；不要尝试在容器内替换二进制文件后期待持久生效。
- 预构建远程镜像（GHCR `ghcr.io/coulsontl/ai-toolbox` 或启用后的 Docker Hub `<DOCKERHUB_USERNAME>/ai-toolbox`）：将 compose 的 `image:` 指向 `:latest`（正式版）、`:beta`（最新发布镜像，正式版与滚动测试版都会更新）或固定 `:<version>`（便于回滚）并注释 `build:` 段；升级前先备份 `/data`，然后：

  ```bash
  docker compose pull
  docker compose up -d
  docker compose ps
  ```

- 本地源码构建：

  ```bash
  git pull
  docker compose build --pull
  docker compose up -d
  ```

- 建议保留上一版镜像 tag 以便回滚；升级前备份数据卷。镜像的 `amd64` 与 `arm64` 二进制共享同一数据格式。

### 7.3 常见排障

- **启动失败 / 数据目录不可写**：查看 `docker compose logs ai-toolbox`；出现 `Permission denied` 或 `Failed to create data directory` 时执行 `sudo chown -R 65532:65532 data` 后 `docker compose restart`。确认 `./data` 不是只读挂载；SELinux 环境必要时给挂载加 `:Z` 或调整策略。
- **面板或端口访问不通**：单端口模式确认映射了 `AI_TOOLBOX_GATEWAY_PORT`（默认 `37123`）且 `AI_TOOLBOX_HOST=0.0.0.0`；分端口模式确认同时映射了面板端口与网关端口且两者不同，查看日志是否有 `Failed to bind panel listener` 或配置校验错误；可用 `curl -fsS http://127.0.0.1:37123/health` 或 `docker exec ai-toolbox /usr/local/bin/ai-toolbox-server healthcheck; echo $?` 检查。
- **健康检查一直 unhealthy**：`healthcheck` 按 `AI_TOOLBOX_HOST` 解析地址并访问 `${AI_TOOLBOX_GATEWAY_PORT:-37123}/health`，要求 HTTP 200 且 `gatewayRunning != false`；只改宿主端口映射而不改容器内端口会导致不一致。首次初始化或大数据量恢复可能超过 `start_period`；分端口模式下检查网关 `/health` 与 `/data/logs/server.log`。
- **提示未初始化 / 环境变量播种没生效**：播种只在数据库不存在 `panel_admin` 记录时执行一次；已有管理员后修改环境变量不会生效。用户名超过 64 字符、密码不足 8 位、bcrypt 哈希不合法都会跳过并记录警告。公开暴露面板前先完成注册或预置管理员（见 §4.1）。
- **登录被锁定 `too_many_attempts`**：默认同一真实客户端 IP 连续 5 次失败锁定 5 分钟，响应带 `Retry-After`；可在面板「IP 黑名单与防爆破」调整阈值/基础分钟/递增/作用范围，等待到期或由管理员解除封禁；反代后若未配置 `AI_TOOLBOX_TRUSTED_PROXIES`，所有用户共享反代对端 IP 会互相触发锁定；重启容器后仍无法登录通常是 Access Token 内存态失效，需要重新登录（预期行为）；面板返回 `ip_banned` 时检查「IP 黑名单与防爆破」或临时设置 `AI_TOOLBOX_IP_BAN_DISABLE=1`。
- **HTTPS 反代后 Cookie 没有 `Secure` 或登录态异常**：把反代对端 IP/CIDR 写入 `AI_TOOLBOX_TRUSTED_PROXIES`，让反代传递 `X-Forwarded-Proto: https`；检查 `AI_TOOLBOX_PUBLIC_URL` 与子路径反向代理是否保留路径前缀。
- **网关请求返回 401/403/429/413**：默认 Fail-Closed，先确认面板中至少有一把**已启用**的 API Key 且请求正确携带 `Authorization: Bearer <key>`（仅非回环来源要求 Key，本机回环请求默认放行）；缺失/无效/停用返回 401 `invalid_api_key`，过期 Key 返回 401 `api_key_expired`（不计入暴力枚举），IP 不在全局或单 Key 白名单返回 403 `api_key_ip_forbidden`；429 `ip_temporarily_banned` 表示来源 IP 被封禁（面板「设置 → 安全设置 → 面板与访问安全 → IP 黑名单与防爆破」或 `AI_TOOLBOX_IP_BAN_DISABLE=1`）；413 `payload_too_large`（单端口代理预读）或 `request_body_too_large`（内部网关）表示超出 `max_request_body_mb` 或 `AI_TOOLBOX_MAX_REQUEST_BODY_MB`；请求 `/mcp/plugins` 或 `/mcp/magpie/tools` 返回 403 `api_key_channel_forbidden` 表示使用了渠道受限 Key，应改用不带渠道限制的全局 Key；`/health` 仅 `GET`/`HEAD` 免 Key，`POST /health` 受保护；不要在公网设置 `AI_TOOLBOX_ALLOW_NO_KEY=1`。
- **远程 OAuth 回调失败**：确认粘贴的是完整回调 URL、来自当前仍在等待的登录流程（15 分钟有效）且主机是 `localhost` 或 `127.0.0.1`；不要粘贴 `0.0.0.0`、局域网 IP、`https://` 或带用户信息的 URL；若回调端口被保留端口（面板、网关、Control API）占用会被拒绝，需重新发起登录并使用工具给出的回调端口。
- **Bun / 插件安装失败**：`docker exec ai-toolbox /usr/local/bin/bun --version` 应为 `1.4.2`；检查 `/data/plugins/keys/` 权限与主密钥（无效 `AI_TOOLBOX_MASTER_KEY` 会导致凭据读写失败并记录错误）；确认容器具备出站网络/代理访问 npm registry 与官方 dist 分支；插件运行态与缓存都在 `/data/plugins`，确认磁盘空间充足。
- **Git / monorepo 插件安装或更新失败**：先执行 `docker exec ai-toolbox git --version` 与 `docker exec ai-toolbox ssh -V` 确认 `git` 与 `openssh-client` 可用；检查容器出站网络/代理与内网 Git 服务连通性；`git+http://` 仅用于可信内网，优先使用 `git+https://`；HTTP(S) URL 禁止嵌入凭据，请改用 git credential helper 或 SSH key；`git+ssh://` 失败时确认私钥和 `/data/home/.ssh/known_hosts` 已就绪（默认 `BatchMode=yes` 严格校验主机指纹且不交互询问）。Git 子目录插件物化在 `/data/plugins/git-plugins/`，确认 `/data` 归属 `65532:65532` 且磁盘空间充足。
- **SSH 同步失败**：确认远端为 Linux/macOS 且使用 POSIX Shell（远端 Windows OpenSSH 默认 `cmd.exe`/PowerShell 会被明确拒绝）；检查容器到远端的网络连通性、用户名/认证方式/私钥；使用 `private_key_path` 时确认文件存在于容器内（`~` = `/data/home`）且可读；远端权限不足会记录在同步结果/警告中。
- **备份恢复后凭据不可用**：检查 `AI_TOOLBOX_MASTER_KEY` 是否与备份时一致，或 `/data/plugins/keys/master.key` 是否随备份一起恢复；主密钥缺失/不匹配时凭据读取 fail-closed，不会自动覆盖生成新密钥导致旧数据丢失。
- **Docker 构建失败**：网络受限时传 `--build-arg HTTP_PROXY=... --build-arg HTTPS_PROXY=...`；Bun 下载慢或 GitHub 不可达时用 `BUN_DOWNLOAD_BASE` 指向可信镜像源（校验和仍必须匹配固定值）；`rust-builder` 仅支持 `amd64 → amd64`、`amd64 → arm64`、`arm64 → arm64`；修改 Cargo 版本但未同步锁文件时运行 `node scripts/sync-tauri-version.mjs`，否则 `cargo build --locked` 会失败。
- **数据卷与备份**：全部跨重启状态在 `/data`（`ai-toolbox.db`、`logs/`、`tmp/`、`plugins/`、`proxy-gateway/`、`skills/`、`image-studio/`、`cache/`、`home/`、`config/`、`xdg-data/`、`state/` 等）。整卷冷备份前先 `docker compose stop`，用 `tar` 打包 `data` 后 `docker compose start`；不要在容器运行时直接只复制 `ai-toolbox.db`（可能含未 checkpoint 的 WAL），热备至少同时复制 `.db` / `.db-wal` / `.db-shm` 或使用面板的应用内备份。`/data` 含管理员密码哈希、API Key、插件/官方账号凭据、SSH 私钥与加密主密钥，请限制宿主机 `./data` 目录权限，备份文件按敏感数据保管。
- **插件页面 `allow-same-origin` 被拒或 `plugin page-policy set` 返回 400**：无头单端口或 `AI_TOOLBOX_PLUGIN_ORIGIN` 与 `AI_TOOLBOX_PUBLIC_URL` 同源时 `isolatedOrigin=false`，服务端会拒绝开启 `allowSameOrigin`；先用 `docker exec ai-toolbox aitoolbox plugin page-policy get <id> --json` 查看 `isolatedOrigin` / `isolatedOriginReason`，再按 §2.4 配置 `AI_TOOLBOX_PLUGIN_PORT`（并映射该端口）或异源 `AI_TOOLBOX_PLUGIN_ORIGIN` 后重启容器。若配置了 `AI_TOOLBOX_PLUGIN_PORT` 但页面打不开或 URL 端口错误，检查反向代理是否保留 `Host`、传递 `X-Forwarded-Proto` 且把 `AI_TOOLBOX_TRUSTED_PROXIES` 配成反代对端地址；出现 `Failed to bind plugin page listener` 说明端口被占用或与网关/面板端口冲突。
- **`/v1/magpie/notify` 返回 403/401**：该内部通知通道只接受本机回环连接 + Bun 宿主注入的 `X-AI-Toolbox-Host-Token`，普通用户 API Key、远程连接或经反代从外部访问都不可用（403 `forbidden`；服务端 Fail-Closed 下非回环且无有效 Key 的请求会先在鉴权层返回 401）。插件通知失败时检查插件是否启用并声明 `tasks:notify`、任务实例是否打开「允许通知」，以及 `aitoolbox plugin host-status`。
