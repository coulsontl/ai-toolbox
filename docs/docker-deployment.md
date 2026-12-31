# AI Toolbox Docker 部署指南

本文档说明如何用 Docker / Docker Compose 部署 AI Toolbox 的无头服务端 `ai-toolbox-server`，包括单端口与分端口、环境变量、安全边界、内置 Bun 与 Magpie 插件、远程 OAuth 回调、SSH 同步、数据卷备份和故障排查。

> 桌面端与 Docker 服务端共享同一套 Rust 后端（`headless` feature 编译），但 Docker 形态不包含 Tauri GUI、托盘、自动更新和本机 CLI 接管能力。

---

## 1. 架构说明

镜像采用多阶段构建，运行时镜像只包含必需组件：

| 阶段 | 基础镜像 | 作用 |
|---|---|---|
| `web-builder` | `node:22-bookworm-slim` | 启用 corepack 按 `package.json#packageManager` 使用 pnpm，`pnpm install --frozen-lockfile` 后由 `scripts/build-web.mjs --out-dir dist-web` 构建浏览器面板静态资源。 |
| `rust-builder` | `rust:1-bookworm` | 在构建机原生架构（`$BUILDPLATFORM`）编译 `ai-toolbox-server`（`tauri/` 工作区）与 `aitoolbox` CLI（`cli/` 独立 crate）。构建 `amd64 → arm64` 时安装 `aarch64-unknown-linux-gnu` target 与 `gcc-aarch64-linux-gnu` 工具链交叉编译，不经过 QEMU。先以空桩源码（含 `tauri/crates/server/src/lib.rs` 与 `tauri/build.rs` 空桩）编译整棵依赖树作为缓存层，再 COPY 真实源码 `tauri/src/`、`tauri/crates/rpc-macros/src/`、`tauri/crates/server/src/`、`tauri/build.rs`、`tauri/resources/`、`tauri/tauri.conf.json`、`tauri/icons/`、`cli/src/` 并用 `touch` 刷新时间戳后重编。 |
| `bun-fetcher` | `debian:13-slim` | 按目标架构下载与 `tauri/src/plugins/bun_runtime.rs` 一致的固定版本 Bun（`1.4.2`），强制 `sha256sum -c` 校验后解压出 `bun` 二进制。 |
| `node-runtime` | `node:24.24.0-trixie-slim` | 提供与运行时同代 glibc（Trixie）的 Node.js 24 素材（`node` 与 `/usr/local/lib/node_modules/npm`）；不加 `--platform=$BUILDPLATFORM`，由 `runtime` 阶段按目标架构（`amd64`/`arm64`）COPY 原生二进制。固定到精确小版本（`24.24.0`）以稳定 layer digest，避免 Node 小版本浮动导致整层重拉。 |
| `uv-runtime` | `ghcr.io/astral-sh/uv:0.13.7` | 提供固定版本的 `uv`/`uvx` 二进制，按目标架构叠加进 `runtime` 阶段。 |
| `runtime` | `debian:13-slim`（glibc 2.41） | 安装 `ca-certificates curl tzdata tini python3 python3-venv`，创建非 root 用户 `nonroot`（uid=65532, gid=65532，home `/data/home`），先通过 `COPY --link` 依次叠加 `node`/`npm`/`npx`（来自 `node-runtime`）、`uv`/`uvx`（来自 `uv-runtime`）与 `bun`（来自 `bun-fetcher`）四个稳定运行时层，再建立 `/usr/local/bin/python` → `/usr/bin/python3` 符号链接，最后放入常变的应用层：`ai-toolbox-server`、`aitoolbox`、`/app/ui`、`/app/LICENSE`、`/app/NOTICE`、`/app/licenses`。 |

关键设计点：

- **glibc 向前兼容**：运行时有 glibc 2.41，而 Rust 二进制在 bookworm（glibc 2.36）上构建，保证在 `debian:13-slim` 上正常运行；将来基础镜像换代时不要随意把 builder 升到更高 glibc 世代。
- **非 root 运行**：容器以 `nonroot`（65532:65532）运行，唯一持久卷为 `/data`。`HOME` 与所有 XDG 目录都指向 `/data` 下的子目录，避免写入容器可写层。
- **优雅停机**：PID 1 是 `tini`，负责转发 SIGTERM。进程内停机预算 55 秒（最多 15 秒排空 HTTP 请求 → 停网关 → 停插件/Bun 宿主 → 清理临时文件与 Control API 发现文件 → SQLite WAL checkpoint）。`docker-compose.yml` 中 `stop_grace_period: 65s` 必须保留，否则 Docker 默认 10 秒后会 SIGKILL。
- **端口模型**：
  - 默认单端口：管理面板与网关共用 `AI_TOOLBOX_GATEWAY_PORT`（默认 `37123`）。面板内部把 `/v1/*`、`/plugin/*`、`/anthropic`、`/openai`、`/gemini`、精确 `/mcp` 与 `/mcp/*`、`/dashboard`（含经典查余额路径 `/dashboard/billing/*`）等网关路径反向代理到只监听 `127.0.0.1` 的随机内部端口；管理面板静态页面挂在 `/web/*` 下，访问根路径 `/` 或 `/web` 会 `302` 跳转到 `/web/`（保留查询串，仅 `GET`/`HEAD`，其它方法返回 404）。
  - 可选分端口：设置 `AI_TOOLBOX_PANEL_PORT`（如 `37124`）后，管理面板（界面、`/api/*`、`/_rpc/*`、`/_plugin/*`）监听该端口，`AI_TOOLBOX_GATEWAY_PORT` 只承载网关。`AI_TOOLBOX_PANEL_PORT` 不能等于网关端口，否则启动失败。
- **预装 Bun**：`/usr/local/bin/bun` 为固定版本 `1.4.2`，插件宿主探测到系统 Bun 版本 ≥ 要求版本后直接使用，不联网下载；无需额外挂载或手动安装 Bun。
- **内置 Python / Node / uv 运行时**：`runtime` 阶段除 Bun 外还内置 `python3`/`python`/`python3-venv`（系统 apt 包，含 `venv` 与 `ensurepip`）、`node`/`npm`/`npx`（来自 `node:24.24.0-trixie-slim`）与 `uv`/`uvx`（来自 `ghcr.io/astral-sh/uv:0.13.7`）；npm 缓存（`NPM_CONFIG_CACHE=/data/cache/npm`，并关闭更新提示）与 uv 缓存（复用 `XDG_CACHE_HOME=/data/cache`、`XDG_DATA_HOME=/data/xdg-data`）以及 Python 虚拟环境均落在 `/data` 持久卷内，社区插件（如需要 Python `venv` 安装 `curl_cffi`）与 MCP 服务器开箱即用，无需首次运行时联网下载解释器。
- **增量拉取的分层设计**：`bun`、`node`、`npm`、`uv`/`uvx` 均通过 `COPY --link` 作为独立稳定 blob 层位于应用层之前，应用二进制的 `COPY` 不带 `--link` 因而不会让前面的运行时层失效；发布流程在 `docker-build` job 中启用 `SOURCE_DATE_EPOCH=0` 并在 buildx 输出中追加 `rewrite-timestamp=true`，把 `COPY --link` 生成的父目录时间戳钳制到固定 epoch，避免缓存冷启动产出新 digest。因此后续版本升级通常只增量拉取变更的应用二进制（`ai-toolbox-server`、`aitoolbox`）与前端静态资源（`/app/ui`）层。

---

## 2. 快速启动

### 2.1 单端口（推荐默认）

```bash
# 1. 准备数据目录并交给容器内 nonroot 用户
mkdir -p data
sudo chown -R 65532:65532 data

# 2. 准备环境变量（按需编辑 .env）
cp .env.example .env

# 3. 构建并启动
docker compose up -d --build

# 4. 查看日志与健康状态
docker compose logs -f ai-toolbox
docker compose ps
```

- 面板地址：`http://<主机IP>:37123/web/`（访问根路径 `/` 或 `/web` 会 `302` 跳转到 `/web/` 并保留查询串）
- 网关地址：`http://<主机IP>:37123/v1`（OpenAI 兼容；部分插件/协议端点挂在 `/plugin/<id>/...`、`/anthropic` 等路径，经典查余额接口同时提供 `/v1/dashboard/billing/*` 与 `/dashboard/billing/*`）
- 健康检查：容器内置 `HEALTHCHECK`，执行 `/usr/local/bin/ai-toolbox-server healthcheck`（按 `AI_TOOLBOX_HOST` 解析连接地址，`0.0.0.0`/`::` 通配地址回落到 `127.0.0.1`，具体 IP 直连该地址；请求 `/health` 并要求 HTTP 200 且 `gatewayRunning != false`）。

> **数据目录权限是必须步骤**：如果把 `./data` 交给 Docker 自动创建，目录归 `root` 所有，容器内 uid 65532 将无法创建 SQLite、日志等文件而启动失败。已有数据目录升级后也要保持 `chown -R 65532:65532 data`。

不想在本地从源码构建时，可以直接拉取预构建多架构镜像，见 2.2。

### 2.2 直接拉取预构建镜像（GHCR / Docker Hub）

GitHub Actions 发版时会自动构建并发布 `linux/amd64` 与 `linux/arm64` 多架构镜像（实现与 Secret 配置见 2.5）：

- GHCR（始终可用）：`ghcr.io/coulsontl/ai-toolbox`
- Docker Hub（配置 `DOCKERHUB_USERNAME` / `DOCKERHUB_PASSWORD` 后可用，同时兼容旧 Secret 名 `DOCKERHUB_TOKEN`）：`<DOCKERHUB_USERNAME>/ai-toolbox`（或 `DOCKERHUB_REPO` 指定的仓库名）

使用预构建镜像时，数据目录权限与 `.env` 准备步骤与本地构建完全相同：

```bash
# 1. 准备数据目录并交给容器内 nonroot 用户
mkdir -p data
sudo chown -R 65532:65532 data

# 2. 准备环境变量（按需编辑 .env）
cp .env.example .env

# 3. 将 docker-compose.yml 中的 image: ai-toolbox:local 改为目标镜像，
#    并注释掉 build: 段，例如：
#      image: ghcr.io/coulsontl/ai-toolbox:latest
#      # image: <DOCKERHUB_USERNAME>/ai-toolbox:latest
#      # image: ghcr.io/coulsontl/ai-toolbox:beta

# 4. 拉取并启动（Docker 会按当前主机架构自动选择 amd64 / arm64 镜像）
docker compose pull
docker compose up -d
```

也可以单独拉取或核对架构清单：

```bash
docker pull ghcr.io/coulsontl/ai-toolbox:latest
# Docker Hub 启用后：
docker pull <DOCKERHUB_USERNAME>/ai-toolbox:latest

docker buildx imagetools inspect ghcr.io/coulsontl/ai-toolbox:latest
```

镜像 Tag 规则：

| 发布类型 | 触发方式 | 镜像 Tag |
|---|---|---|
| 正式版 | 推送 `vX.Y.Z` tag | `X.Y.Z`、`vX.Y.Z`、`X.Y`、`X`、`latest`、`beta`（例如 `1.2.6` 会生成 `1.2.6`、`v1.2.6`、`1.2`、`1`、`latest`、`beta`） |
| 滚动 Beta 版 | 手动运行 `release.yml`（`workflow_dispatch`） | `<version>`、`beta`（例如 `1.2.7-beta.3`、`beta`） |

滚动 Beta 版本绝不会写入 `latest` 或任何正式版 tag，`latest` 始终指向最新正式版。`beta` 由正式版与滚动 Beta 共同写入，始终指向最近一次发布的镜像（可能是正式版，也可能是 Beta）；正式版发布后到下一次滚动 Beta 之前，`beta` 与 `latest` 指向同一镜像。GHCR 与 Docker Hub（启用时）发布完全相同的 tag 与多架构 manifest list。

### 2.3 分端口（把面板和网关分开暴露）

适用于只想暴露网关端口给公网、面板只留在内网或本机的场景：

1. 在 `.env` 中设置：

   ```dotenv
   AI_TOOLBOX_PANEL_PORT=37124
   ```

2. 在 `docker-compose.yml` 的 `ports:` 中取消第二个端口的注释（其中示例为仅绑定宿主回环）：

   ```yaml
   ports:
     - "${AI_TOOLBOX_GATEWAY_PORT:-37123}:${AI_TOOLBOX_GATEWAY_PORT:-37123}"             # 网关，可暴露公网
     - "127.0.0.1:${AI_TOOLBOX_PANEL_PORT:-37124}:${AI_TOOLBOX_PANEL_PORT:-37124}"       # 面板，仅宿主本机可访问
   ```

3. 重启：

   ```bash
   docker compose up -d
   ```

此时：

- 网关在 `http://<主机IP>:37123`（`/v1/*` 等）由 API Key 保护；
- 面板在 `http://<主机IP>:37124/web/`（或仅宿主 `http://127.0.0.1:37124/web/`；访问根路径 `/` 或 `/web` 会 `302` 跳转到 `/web/` 并保留查询串），由管理员登录保护；
- 分端口模式下 server 不再把网关路径从面板端口转发到网关，面板路由上的网关路径会返回 404，这是预期行为。

### 2.4 多架构构建与镜像分发

本地 `docker compose build` 默认按当前宿主架构构建。需要同时产出 `linux/amd64` 与 `linux/arm64` 镜像时：

```bash
docker buildx build --platform linux/amd64,linux/arm64 \
  -t <你的镜像仓库>/ai-toolbox:<tag> \
  --push .
```

如果构建环境需要代理或使用 Bun 下载镜像源，可传入构建参数：

```bash
docker buildx build \
  --build-arg HTTP_PROXY=http://host.docker.internal:7890 \
  --build-arg HTTPS_PROXY=http://host.docker.internal:7890 \
  --build-arg BUN_DOWNLOAD_BASE=https://your-mirror.example/bun/releases/download \
  -t ai-toolbox:local .
```

Bun 的 asset 名与 SHA-256 必须与 `tauri/src/plugins/bun_runtime.rs` 保持一致（镜像内已固定校验）：

| 目标架构 | Bun asset | SHA-256 |
|---|---|---|
| `amd64` | `bun-linux-x64-baseline.zip` | `c678040f14fe0440eb839d37cbd0ce4c051a32da72806ac97de6a6aab6bf728f` |
| `arm64` | `bun-linux-aarch64.zip` | `54328bbc2d9c8e0c9f892c544d66c57a83b84139e34909e5ee81758f1ac8fda7` |

镜像内默认 `BUN_VERSION=1.4.2`；升级应用导致 Bun 版本变化时，需要同步修改 `bun_runtime.rs` 的版本/校验值、`Dockerfile` 与文档。

### 2.5 GitHub Actions 自动发布与 Docker Hub Secret 配置

`.github/workflows/release.yml` 在正式版 tag 推送（`v*`，排除 beta）与手动 `workflow_dispatch` 滚动 beta 时自动构建并推送多架构 Docker 镜像：

1. `docker-build` 与桌面端 `build` / `test` 并行启动，按 matrix 原生构建 `linux/amd64`（`ubuntu-latest`）与 `linux/arm64`（`ubuntu-24.04-arm`；公开仓库免费原生 ARM64 runner，无需 QEMU 或交叉编译），以 `push-by-digest` 方式分别推送到 GHCR 与启用时的 Docker Hub，并上传 digest artifact。该 job 固定 `SOURCE_DATE_EPOCH: 0`，镜像输出启用 `rewrite-timestamp=true`，以稳定 `COPY --link` 运行时层的 digest，后续升级仅增量拉取变更的应用二进制与前端静态资源层。
2. `docker-merge` 等待双架构构建完成且 `test` 通过后运行，使用 `docker buildx imagetools create` 把两个架构的 digest 合并为多架构 manifest list，按 2.2 的规则打上全部 tags，并通过 `docker buildx imagetools inspect` 确认包含 `linux/amd64` 与 `linux/arm64`；Actions Summary 会输出本次发布的全部 `docker pull` 命令。
3. GHCR 使用 GitHub 内置 `GITHUB_TOKEN`（需要 workflow 的 `packages: write` 权限）自动登录并推送，无需额外配置。
4. 推送到 Docker Hub 需要在仓库 `Settings → Secrets and variables → Actions` 中配置：

   - Secret `DOCKERHUB_USERNAME`：Docker Hub 用户名（用于镜像名时会转为小写）。
   - Secret `DOCKERHUB_PASSWORD`：Docker Hub Personal Access Token（建议授予 Read & Write 权限，不要使用登录密码）；同时兼容旧 Secret 名 `DOCKERHUB_TOKEN`（两者任选其一，工作流优先读取 `DOCKERHUB_PASSWORD`）。
   - 可选 Variable `DOCKERHUB_REPO`：Docker Hub 仓库名，默认 `ai-toolbox`。

   两个 Secret 任一缺失时工作流不会失败：自动跳过 Docker Hub 登录与推送，仅发布到 GHCR，并在日志中打印 notice；补齐 Secret 后重新发版即可同时发布到 `docker.io/<username>/<repo>`。

---

## 3. 环境变量总表

### 3.1 服务端运行时变量

`tauri/crates/server/src/config.rs` 是服务端运行时变量名、解析规则与默认值的唯一事实源；`AI_TOOLBOX_DATA_DIR`、`AI_TOOLBOX_UI_DIR`、`AI_TOOLBOX_HOST`、`AI_TOOLBOX_GATEWAY_PORT`、`AI_TOOLBOX_IS_DOCKER`、`TZ` 在镜像 `Dockerfile` 的 `ENV` 中另有相同默认值；`TZ` 由镜像 `ENV` / `docker-compose.yml` 提供并被 tzdata/chrono 读取（不在 `config.rs` 中解析）；`AI_TOOLBOX_MASTER_KEY` 由 `tauri/src/host/file_credentials.rs` 读取。`docker-compose.yml` 的 `environment:` 透传了下表中的 15 个常用变量；`AI_TOOLBOX_PLUGIN_PORT`、`AI_TOOLBOX_PLUGIN_ORIGIN`、`AI_TOOLBOX_IP_WHITELIST_DISABLE`、`AI_TOOLBOX_PANEL_ENTRY_DISABLE`、`AI_TOOLBOX_IP_BAN_DISABLE`、`AI_TOOLBOX_MAX_REQUEST_BODY_MB` 未写入 compose（`.env.example` 也未列出），使用 Compose 时需手动在 `environment:` 中补充对应 `- KEY: ${KEY:-}` 行（仅写进 `.env` 不会注入容器），或改用 `docker run -e` 传入。

| 变量 | 默认值 | 说明 |
|---|---|---|
| `TZ` | `Asia/Shanghai`（镜像 `ENV TZ` 与 compose 提供） | 进程时区，影响按天切分的日志/报表、定时任务等。非中国区部署可设 `UTC` 等。 |
| `AI_TOOLBOX_DATA_DIR` | `/data`（镜像 `ENV` 与 compose 默认） | 数据根目录（SQLite、日志、插件、缓存都在这里）。必须是可写目录，镜像内固定为 `/data`。 |
| `AI_TOOLBOX_HOST` | `0.0.0.0`（镜像 `ENV` 默认） | 容器内监听地址。保持 `0.0.0.0`，否则宿主端口映射无法访问。 |
| `AI_TOOLBOX_GATEWAY_PORT` | `37123`（镜像 `ENV` 默认） | 网关端口；单端口模式下也同时承载管理面板。 |
| `AI_TOOLBOX_PANEL_PORT` | 空 | 留空为单端口模式。设置后启用分端口，值必须与 `AI_TOOLBOX_GATEWAY_PORT` 不同。 |
| `AI_TOOLBOX_PLUGIN_PORT` | 空 | 可选的独立插件页面监听端口，必须与 `AI_TOOLBOX_GATEWAY_PORT` 和 `AI_TOOLBOX_PANEL_PORT` 不同（否则启动失败）。设置后独立监听器只提供 `/_plugin/*`（不暴露 `/_rpc`、`/api/panel`、静态面板或网关路由），主面板/网关端口不再提供 `/_plugin/*`；仅配置端口时插件页面 URL 按请求 `Host` + 端口生成（反代需正确传递 `Host` 与 `X-Forwarded-Proto`）。无头模式下该独立端口与主面板异源，可用于逐插件 `allow-same-origin`。 |
| `AI_TOOLBOX_PLUGIN_ORIGIN` | 空 | 可选的外部插件页面 origin（如 `https://plugins.example.com`）。必须是严格 `http(s)` origin（无路径、查询、凭据，可带尾部 `/`），非法值导致启动失败；若同时设置 `AI_TOOLBOX_PUBLIC_URL`，两者 origin 必须不同，否则启动失败。配置后插件页面 URL 使用该 origin，并视为与主面板异源。 |
| `AI_TOOLBOX_UI_DIR` | `/app/ui`（镜像 `ENV` 默认） | 面板静态资源目录（镜像构建产物）。 |
| `AI_TOOLBOX_PUBLIC_URL` | 空 | 对外访问地址（含协议，可带子路径），用于面板展示外部网关/MCP/插件端点与插件页面 CSP 外部 origin。例如 `https://toolbox.example.com`。 |
| `AI_TOOLBOX_IS_DOCKER` | `1`（镜像 `ENV`；未设置时检测 `/.dockerenv`） | 标记 Docker 运行形态，前端据此显示 Docker 升级提示。 |
| `AI_TOOLBOX_ADMIN_USER` | 空 | 首次播种的面板管理员用户名；仅在数据库还没有管理员记录时生效。 |
| `AI_TOOLBOX_ADMIN_PASSWORD` | 空 | 首次播种的明文密码（至少 8 位，不足 8 位会被跳过并告警），启动时自动转 bcrypt 哈希，库中只存哈希。 |
| `AI_TOOLBOX_ADMIN_PASSWORD_HASH` | 空 | 首次播种的 bcrypt 哈希（必须以 `$2a$` / `$2b$` / `$2y$` 开头且格式、成本合法，支持 `user:$2b$...` 前缀）；无效哈希会被跳过并告警；与明文密码二选一。 |
| `AI_TOOLBOX_ALLOW_NO_KEY` | `0`（false） | Fail-Closed 开关。`0` 时来自非回环地址的受保护网关请求必须携带有效且已启用的 API Key 并通过 IP 白名单，否则 401/403；仅在完全可信内网才设 `1`。 |
| `AI_TOOLBOX_TRUSTED_PROXIES` | 空 | 可信反向代理白名单，逗号/分号/空格分隔的 IP 或 CIDR。只有来自白名单对端的 `X-Forwarded-For` / `X-Forwarded-Proto` 才会被信任。 |
| `AI_TOOLBOX_IP_WHITELIST_DISABLE` | `0`（false） | 应急开关：设为 `1`/`true`/`yes`/`on` 时临时停用面板中配置的全局 IP 白名单（面板与网关范围同时放行，`GET /api/panel/security` 返回 `ipWhitelist.disabledByEnv: true`），不改动 `panel_security` 里的白名单配置；但启动时的网关白名单同步会把 `api_key_allowed_ips` 清空并持久化：若已保存过 `panel_security`，移除该变量重启后会按面板白名单重新同步恢复；若从未保存过 `panel_security`，原先在 API 密钥页配置的旧全局白名单会被清空且不会自动恢复，需重新填写。 |
| `AI_TOOLBOX_PANEL_ENTRY_DISABLE` | `0`（false） | 应急开关：设为 `1`/`true`/`yes`/`on` 时临时停用管理面板安全入口（无需入口路径与 Cookie 即可访问 `/web/` 与面板接口，`GET /api/panel/security` 返回 `panelEntry.disabledByEnv: true`），不改动数据库里的配置；移除该变量并重启即恢复。 |
| `AI_TOOLBOX_IP_BAN_DISABLE` | `0`（false） | 应急开关：设为 `1`/`true`/`yes`/`on` 时临时停用面板与网关的全部 IP 封禁拦截，并停止自动封禁计数（列表、手动封禁与解封仍可用，`GET /api/panel/security/bans` 返回 `disabledByEnv: true`），不改动数据库里的封禁与策略配置；移除该变量并重启即恢复。 |
| `AI_TOOLBOX_MAX_REQUEST_BODY_MB` | 空 | 网关与单端口代理请求体上限（MiB），优先于已保存的 `maxRequestBodyMb`（默认 200，clamp 到 1..=512），实时生效且不写库；空值或非数字忽略。 |
| `AI_TOOLBOX_CONTROL_API_MODE` | `read_only` | 容器内本机 Control API 的审批策略：`read_only`（只读）、`web_approve`（写操作在面板审批）、`auto_approve`（自动通过，风险高）。 |
| `AI_TOOLBOX_MASTER_KEY` | 空 | 可选的无头凭据加密主密钥，64 位 hex 或 base64 编码的 32 字节。留空时自动使用/生成 `/data/plugins/keys/master.key`；填了无效值会 fail-closed 拒绝凭据读写。 |

其他说明：

- `AI_TOOLBOX_CONTROL_FILE`（默认 `$HOME/.ai-toolbox/control.json`）：`aitoolbox` CLI 读取 Control API 发现文件的路径；容器内 `HOME=/data/home`，默认即 `/data/home/.ai-toolbox/control.json`。一般无需设置。
- `AI_TOOLBOX_ONNXRUNTIME_PATH`：可选的本地脱敏模型 ONNX Runtime 动态库路径（库层变量，不是服务端配置）。
- `AI_TOOLBOX_PLUGINS_DATA_DIR`、`AI_TOOLBOX_GATEWAY_HOST_TOKEN`、`MAGPIE_ADDR`：由服务端启动 Bun 插件宿主时自动注入子进程，**不要**在 `.env` 里手动设置。

### 3.2 构建参数（仅 `docker build` / `buildx`）

| 参数 | 默认值 | 说明 |
|---|---|---|
| `HTTP_PROXY` / `HTTPS_PROXY` | 空 | 构建阶段拉依赖/源码/下载 Bun 走代理。 |
| `BUN_VERSION` | `1.4.2` | 下载的 Bun 版本；必须与 `bun_runtime.rs` 常量一致。 |
| `BUN_DOWNLOAD_BASE` | `https://github.com/oven-sh/bun/releases/download` | Bun 下载基地址，可替换为镜像站；最终 URL 为 `<base>/bun-v<version>/<asset>`。 |

---

## 4. 首次注册管理员与安全边界

### 4.1 首次初始化

> ⚠️ **首次管理员注册公网暴露风险提醒**：在面板完成首次管理员注册之前，任何能访问面板端口的人都可以抢先调用 `POST /api/panel/setup` 创建管理员账号并接管整个部署。因此在首次初始化完成前不要将面板端口直接暴露到公网：
> - 优先将端口只绑定到宿主回环，例如单端口先用 `127.0.0.1:37123:37123`（或分端口场景），或仅暴露网关端口、面板使用 `127.0.0.1:${AI_TOOLBOX_PANEL_PORT:-37124}:${AI_TOOLBOX_PANEL_PORT:-37124}`；
> - 也可以在首次启动前通过 `AI_TOOLBOX_ADMIN_USER` + `AI_TOOLBOX_ADMIN_PASSWORD`（至少 8 位）或 `AI_TOOLBOX_ADMIN_PASSWORD_HASH` 预置管理员；
> - 确认管理员已初始化并成功登录验证后，再对外开放面板端口（建议配合 HTTPS 反代与 `AI_TOOLBOX_TRUSTED_PROXIES`）。

- 默认方式：首次打开面板（`/web/` 下的任意面板路由）会显示「初始化管理员账号」，填写用户名与至少 8 位密码后点击「创建管理员并进入」，该请求只能成功一次；之后再次调用返回 `already_initialized`。
- 无人值守方式：在首次启动前通过 `AI_TOOLBOX_ADMIN_USER` + `AI_TOOLBOX_ADMIN_PASSWORD`（至少 8 位）或 `AI_TOOLBOX_ADMIN_PASSWORD_HASH`（合法 bcrypt 哈希）播种。播种只在 SQLite 中还没有 `panel_admin` 记录时执行；之后**数据库是唯一事实源**，再改环境变量不会覆盖已有管理员。密码过短或哈希格式无效时会跳过播种并在日志打印警告，不会写入不可用记录。
- 修改密码：登录后进入「设置 → 安全设置 → 管理员账号与安全」修改密码，改密会吊销其它会话链，只保留当前会话。修改密码时当前密码错误同样计入同源 IP 失败锁定（5 次锁定 5 分钟，HTTP 429）。如果同时忘记管理员密码，只能通过恢复备份或手工清理 `settings` 中的 `panel_admin` 记录后重新初始化（操作前先备份 `/data`）。
- Docker 模式下管理员凭据只保存在容器卷 `/data/ai-toolbox.db` 中，不会同步到桌面端。

### 4.2 会话与登录保护

- 管理员密码使用 bcrypt（cost 10）存储。
- 登录成功后设置 `ai-toolbox-panel` Cookie：`HttpOnly; SameSite=Lax; Path=/`，有效期 30 天。只有直接绝对 URI 为 `https`，或请求来自 `AI_TOOLBOX_TRUSTED_PROXIES` 白名单内且携带 `X-Forwarded-Proto: https` 时才附加 `Secure`。
- Access Token 只保存在进程内存（2 小时 TTL），**重启容器后面板需要重新登录**；Refresh Token 在 SQLite 中只存 SHA-256 哈希（30 天 TTL），60 秒轮换宽限，宽限外重放会吊销整条会话链。
- 同一真实客户端 IP 默认连续 5 次登录失败会被锁定 5 分钟（HTTP 429 + `Retry-After`）；策略可在面板「设置 → 安全设置 → 面板与访问安全 → IP 黑名单与防爆破」中配置（`panelLogin`：`enabled`、`progressiveEnabled`、`exemptLoopback`、`failureThreshold` 1..=100 默认 5、`baseBanMinutes` 1..=1440 默认 5、`banScope` `panel`/`all` 默认 `panel`）。开启 `progressiveEnabled` 时 24 小时内反复触发自动封禁按 3 倍递增（上限 1440 分钟），登录成功或管理员手动解封会重置递增级别与失败计数；不存在的用户名也会执行等时 bcrypt 校验，避免通过响应时间枚举账号。修改密码错误同样计入该 IP 的锁定；回环地址在 `exemptLoopback` 开启时永不计数/封禁；内存跟踪表超过 1024 条时会自动清理过期/最旧记录，自动封禁与手动封禁持久化在 SQLite `panel_security.ipBans` 中，重启保留未过期条目。

### 4.3 Fail-Closed 网关保护

- `AI_TOOLBOX_ALLOW_NO_KEY` 默认 `0`。此时来自**非回环地址**的受保护网关请求（`/health` 的无认证探针仅限 `GET`/`HEAD`）必须携带有效且**已启用**的 API Key，并通过全局与单 Key 来源 IP 白名单：
  - 没有任何启用的 API Key 时，非本机网关请求返回 HTTP 401（`error: invalid_api_key`），启动日志会打印 Fail-Closed 提示；
  - 管理员在面板的 Plugins / API 密钥页面创建并启用至少一把 Key 后，远程请求只要携带该有效 Key 且通过 IP 白名单即可放行——即使桌面端的 `api_key_auth_enabled` 开关尚未手动打开（仅服务端 Fail-Closed 模式如此，桌面端行为保持不变）；
  - 缺失/无效/停用的 Key 返回 401 `invalid_api_key`；来源 IP 不在全局或该 Key 白名单返回 403 `api_key_ip_forbidden`；
  - 单端口网关代理会在读取请求体之前先执行 IP 封禁预检（命中返回 429 `{ "error": "ip_temporarily_banned", ... }` + `Retry-After`，永久封禁不带该头，不读取请求体也不转发内部网关）、全局网关 IP 白名单预检（未命中返回 403 `api_key_ip_forbidden` 并写 `security.ip_whitelist_denied` 审计），再执行上述轻量预认证，避免未认证大包耗尽内存；过期 Key 返回 401 `api_key_expired` 且**不**计入暴力枚举失败，缺失/无效/停用 Key 返回 401 `invalid_api_key` 并计入网关失败窗口（默认 15 分钟内超过 100 次封禁 60 分钟，策略可经 `/api/panel/security/bans/gateway-policy` 配置，触发新封禁时写 `security.ip_brute_force_banned` 审计并持久化到 `settings/gateway_ip_bans`）。请求体上限动态生效（`ProxyGatewaySettings.max_request_body_mb` 默认 200，范围 1..=512；`AI_TOOLBOX_MAX_REQUEST_BODY_MB` 优先），单端口代理预读超限返回 413 `payload_too_large`，内部网关自身拒绝时返回 413 `request_body_too_large`。
- **经典 OpenAI 查余额接口**：网关本地与单端口反代提供 `GET`/`HEAD` 的 `/v1/dashboard/billing/subscription`、`/dashboard/billing/subscription`、`/plugin/model-router/v1/dashboard/billing/subscription` 以及对应 `.../billing/usage`（忽略末尾 `/`，其它方法 405）。始终要求有效且已启用的已配置 API Key（即使全局验证开关关闭；过期 401 `api_key_expired`，封禁 429，非回环受全局与单 Key IP 白名单 403 约束），但不检查渠道范围、模型白名单、限流与配额；`subscription` 返回密钥额度上限（未设 `100000000.0`）与 `accessUntil`（密钥过期 Unix 秒，未设 0），`usage` 支持 `start_date`/`end_date`（`YYYY-MM-DD`，本地整日，非法或逆序 400）并按明细与日汇总合并成本返回美分 `total_usage`；这两类路由不写入请求日志/统计。
- **MCP 渠道作用域**：`/mcp/plugins`（兼容别名 `/mcp/magpie/tools`）会暴露所有渠道的插件工具。当 Fail-Closed 或 API Key 认证开启时，仅允许不限制渠道的全局 Key（`allowed_channel_ids` 为空）访问；携带渠道受限 Key 的请求返回 403 `api_key_channel_forbidden`。根路径 `/mcp` 是网关的工具 MCP 端点，与 `/mcp/plugins` 一样走 Fail-Closed 预认证；面板页面统一在 `/web/*` 下（如 `/web/mcp`），不再占用根路径 `/mcp`。
- 只有确实不需要网关鉴权的纯内网环境才考虑设置 `AI_TOOLBOX_ALLOW_NO_KEY=1`。
- 客户端访问网关时使用 `Authorization: Bearer <API Key>` 或对应 provider 的认证头；不同协议入口（`/v1`、`/anthropic`、`/plugin/<id>/...`）共用同一套 Key 体系。

### 4.4 IP 白名单与反向代理（`TRUSTED_PROXIES`）

这里有三层不同的边界，不要混淆：

1. **可信反向代理白名单 `AI_TOOLBOX_TRUSTED_PROXIES`**
   - 默认留空：服务端**完全不信任** `X-Forwarded-For`、`X-Forwarded-Proto`，直接 TCP 对端地址就是客户端 IP。
   - 只有对端 IP 命中白名单时，才会从右向左解析 `X-Forwarded-For` 得到真实客户端 IP，并信任 `X-Forwarded-Proto: https` 来给 Cookie 加 `Secure`。
   - 登录失败锁定按解析后的真实客户端 IP 计数。如果没有配置可信代理，所有经反代进来的登录请求看起来都来自反代地址（如 Docker 网桥网关 IP），攻击者容易把管理员一起锁住。
   - 不要盲目填 `0.0.0.0/0` 或过宽网段，否则客户端可以伪造 `X-Forwarded-For` 绕过按 IP 的锁定与审计。例如宿主机 Nginx 反代到 Docker 容器时，用容器看到的宿主机网桥地址（常见 `172.16.0.0/12` 中的具体网桥 IP 或 Docker 网络网关地址，请用 `docker network inspect` 确认）。
2. **插件 API Key 来源 IP 白名单**
   - 在面板 Plugins 页的 API 密钥设置中，可为全局或单把 Key 配置允许的来源 IP / CIDR 网段，用于限制非本机来源访问网关/插件路由；本机 `127.0.0.1 / ::1` 始终放行，保存后热生效。
   - 桌面端“允许非本机访问”开关决定网关是否监听非回环地址；服务端模式下由 `AI_TOOLBOX_HOST` + 端口决定监听（单端口内部网关始终只监听 `127.0.0.1`），并由服务端 Fail-Closed 保护远程网关请求：创建并启用 API Key 后，携带有效 Key 且通过 IP 白名单的远程请求即可通过，无需额外打开桌面端 `api_key_auth_enabled` 开关。
3. **宿主机防火墙 / 端口绑定**
   - 分端口模式下把面板端口映射为 `127.0.0.1:37124:37124` 即可只在宿主机本地访问面板。
   - 公网部署请在反代层启用 HTTPS，并正确传递 `Host`、`X-Forwarded-For`、`X-Forwarded-Proto`；SSE（`/_rpc/events`）与长连接/SSE 流式响应需要关闭反代缓冲（服务端已返回 `X-Accel-Buffering: no`）。
   - 同时设置 `AI_TOOLBOX_PUBLIC_URL` 为外部地址（可带子路径），面板展示的网关、MCP、插件端点会自动改写为外部地址。

### 4.5 面板安全入口与全局 IP 白名单（服务器模式）

安全设置是 server 模式下的独立设置菜单「设置 → 安全设置」，内含「管理员账号与安全」与「面板与访问安全」。在「面板与访问安全」中可配置全局 IP 白名单、管理面板安全入口（同页的「IP 黑名单与防爆破」见 4.6），配置保存在 SQLite `settings` 的 `panel_security` 记录中（随 `/data` 持久化），受保护接口均需管理员会话：

- `GET /api/panel/security`：返回 `{ currentIp, trustedProxiesConfigured, ipWhitelist: { enabled, exemptLoopback, scope, rules, disabledByEnv }, panelEntry: { enabled, entryPath, disabledByEnv } }`。
- `PUT /api/panel/security/ip-whitelist`：保存全局 IP 白名单 `{ enabled, exemptLoopback, scope, rules: [{ cidr, remark? }] }`，写 `security.ip_whitelist_updated` 审计并同步网关白名单。
- `PUT /api/panel/security/panel-entry`：保存管理面板安全入口 `{ enabled, entryPath }`，写 `security.panel_entry_updated` 审计，响应附带当前入口 Cookie（关闭或清空时下发清除 Cookie）。

- **全局 IP 白名单**：支持单 IP 与 CIDR 规则（自动归一化、去重，备注最长 128 字符），可选择作用范围 `all`（面板 + 网关）、`panel`（仅管理面板）或 `gateway`（仅网关）；`exempt_loopback` 开启时回环地址始终放行。启用时必须至少有一条合法规则，并且当作用范围包含面板时，新规则必须放行当前请求来源 IP，否则接口返回 HTTP 400 `{ "error": "would_lock_out_current_ip" }` 防止误锁（回环豁免同样参与预检）。面板范围（`/`、`/web`、`/web/*`、`/api/panel/*`、`/api/oauth/*`、`/_rpc/*`、`/_plugin/*` 与当前入口路径）未命中时返回 403 `{ "error": "ip_not_allowed" }` 并写 `security.ip_whitelist_denied` 审计；网关范围在单端口预检中未命中返回 403 `api_key_ip_forbidden` 并写同一审计（`detail={scope:"gateway"}`），并同步到插件 API Key 的全局来源白名单（`api_key_allowed_ips`），二者共用同一份数据源。`/health` 的 `GET`/`HEAD` 不受白名单、安全入口与封禁拦截。
- **管理面板安全入口**：启用后需先访问 `/<entry_path>` 或 `/<entry_path>/`（`GET`/`HEAD`，区分大小写，规范化后 6–64 位 `[A-Za-z0-9_-]`，不能使用 `api`、`_rpc`、`_plugin`、`health`、`web`、`v1`、`v1beta`、`plugin`、`mcp`、`agent`、`anthropic`、`openai`、`grok`、`kimi`、`gemini`、`antigravity`、`workbuddy`、`codebuddy`、`claude-desktop` 等保留名称，大小写不敏感）。访问入口路径会返回 302 跳转到 `/web/`（保留 query）并下发 `HttpOnly; SameSite=Lax; Path=/` 的 `ai-toolbox-panel-entry` Cookie（HTTPS 或可信反代 `X-Forwarded-Proto: https` 时带 `Secure`；Cookie 为入口路径的 128 位 HMAC 令牌）。未携带有效 Cookie 访问 `/`、`/web`、`/web/*`、`/api/panel/*`、`/api/oauth/*`、`/_rpc/*`、`/_plugin/*` 一律返回 404 `{ "error": "not_found" }` 并写 `security.panel_entry_denied` 审计。修改入口路径后旧 Cookie 立即失效。网关路径（`/v1/*`、`/v1beta/*`、`/plugin/*`、精确 `/mcp` 与 `/mcp/*`、`/agent/*` 等）与 `/health` 永远不受安全入口影响。
- **应急解除**：若配置失误导致自己被挡在面板外，可在容器环境变量中设置 `AI_TOOLBOX_IP_WHITELIST_DISABLE=1` 或 `AI_TOOLBOX_PANEL_ENTRY_DISABLE=1` 并重启容器，立即绕过对应保护。两者都不改动 `panel_security` 里的配置；但 `AI_TOOLBOX_IP_WHITELIST_DISABLE=1` 会同步把网关全局白名单 `api_key_allowed_ips` 清空并持久化——已保存过 `panel_security` 时移除变量重启会按面板白名单重新同步，从未保存过 `panel_security` 时原先在 API 密钥页配置的旧全局白名单不会自动恢复，需重新填写。修复配置后移除变量重启即可恢复。
- **安全审计**：面板初始化/登录（成功、失败、锁定）/登出/改密，IP 白名单与安全入口变更、面板与网关拒访，IP 封禁策略/手动封禁/解封/清空与网关自动封禁，以及 Control API L1/L2 审批决策（`control_api.approval`）都会写入主库 `/data/ai-toolbox.db` 的 `security_audit_logs` 表（v44 迁移，滚动保留最新 5000 行；不记录明文密码、Token 或入口 secret）。拒访类事件按 `(event_type, client_ip)` 每 60 秒最多记录一条（节流表硬上限 1024 条），避免扫描器刷爆数据库。

### 4.6 IP 黑名单与防爆破（面板与网关共享）

面板「设置 → 安全设置 → 面板与访问安全 → IP 黑名单与防爆破」通过受保护接口 `/api/panel/security/bans` 统一管理两类封禁（以下接口均需管理员会话，数据随 `/data` 持久化，零 Schema 迁移，保持 `TARGET_SCHEMA_VERSION = 44`）：

- **数据存储**：面板登录策略与封禁保存在 SQLite `settings/panel_security`（`antiBruteForce`、`ipBans`）；网关 API 策略与封禁保存在 `settings/gateway_ip_bans`（`PersistedGatewayIpBanState { config, bans }`）；启动时加载未过期条目，重启保留封禁与策略。
- **`GET /api/panel/security/bans`**：返回 `{ disabledByEnv, currentIp, trustedProxiesConfigured, panelLogin, gatewayApi, items }`；`items` 合并面板封禁（`panel_login`、`manual`）与网关封禁（`gateway_api_key`、`manual`），按 `(ip, source)` 去重并按 `bannedAt` 倒序；条目字段为 `ip`、`source`、`scope`、`reason?`、`failureCount`、`bannedAt`、`expiresAt?`、`remainingSecs?`、`permanent`。
- **`PUT /api/panel/security/bans/panel-policy`**：保存面板登录防爆破策略（`enabled`、`progressiveEnabled`、`exemptLoopback`、`failureThreshold` 1..=100、`baseBanMinutes` 1..=1440、`banScope` `panel`/`all`），越界返回 400 `invalid_input`，写 `security.ip_ban_policy_updated` 审计（`target=panel_login`）。默认 5 次失败锁 5 分钟，`progressiveEnabled` 时 24 小时内反复自动封禁按 3 倍递增（上限 1440 分钟），成功登录或手动解封重置递增级别与失败计数。
- **`PUT /api/panel/security/bans/gateway-policy`**：保存网关 API 暴力枚举策略（`enabled`、`threshold` 1..=10000、`windowSecs` 10..=86400、`banMinutes` 1..=43200、`exemptLoopback`），热更新并持久化，写 `security.ip_ban_policy_updated` 审计（`target=gateway_api_key`）；默认 15 分钟窗口内认证失败超过 100 次封禁 60 分钟，过期密钥 401 `api_key_expired` 不计数。
- **`POST /api/panel/security/bans`**：手动封禁 `{ ip, durationMinutes?, reason? }`；`durationMinutes` 缺省、null 或 0 表示永久，`source=manual`、`scope=all`（面板与网关同时生效）；目标 IP 等于当前管理员来源 IP 返回 400 `{ "error": "would_lock_out_current_ip" }` 防自锁；回环地址在豁免开启时拒绝；写 `security.ip_manual_banned` 审计（`target=规范 IP`，`detail={durationMinutes,permanent,reason}`）。
- **`DELETE /api/panel/security/bans`**：`{ "all": true }` 同时清空面板与网关封禁并持久化，写 `security.ip_ban_removed`（`target=all`、`detail={count}`）；`{ ip, source? }` 按来源解除面板封禁并重置该 IP 失败窗口与递增级别，`source` 为空、`manual` 或 `gateway_api_key` 时同步解除网关封禁，返回 `{ removed, items }` 并写 `security.ip_ban_removed`（`target=规范 IP`）。
- **拦截语义**：面板命中有效封禁时返回 403 `{ "error": "ip_banned", "message": "..." }`；`panel_login` 自动封禁在 `/api/panel/login` 与 `/api/panel/change-password` 仍返回 429 + `Retry-After`，且不会拦截携带有效管理员会话的自动封禁请求（防止管理员被自动反锁），手动封禁则始终拦截。网关非探活请求命中任一有效封禁（含 `manual` 与 `banScope=all` 的 `panel_login` 封禁）时，在读取请求体前返回 429 `ip_temporarily_banned` + `Retry-After`。
- **应急解除**：设置 `AI_TOOLBOX_IP_BAN_DISABLE=1` 后所有封禁不再拦截且停止自动封禁计数（列表、手动封禁与解封仍可用，`disabledByEnv=true`），不改数据库配置；移除该变量并重启即恢复。

### 4.7 插件页面独立入口（可选）

默认单端口 / 分端口部署中，插件页面 `/_plugin/*` 与主管理面板同源。无头模式下逐插件页面策略的 `allow-same-origin` 会被前后端双重硬拒绝（`PUT /v1/plugins/:id/page-policy` 开启 `allowSameOrigin: true` 返回 400，页面打开时 `effectiveAllowSameOrigin` 强制为 `false`），以防插件页面携带面板 Cookie 或访问同源 `/_rpc`。要让无头部署中的插件页面与主面板异源、从而安全启用逐插件 `allow-same-origin`，需配置以下两个变量之一（或同时配置）：

- **`AI_TOOLBOX_PLUGIN_PORT`**：为 `/_plugin/*` 启动独立监听端口（必须与网关/面板端口不同）；该端口只挂载 `/_plugin/*`，其它路径（包括 `/_rpc`、`/api/panel`、静态面板与网关路由）一律返回 404，设置后主端口不再提供 `/_plugin/*`。仅配置端口时插件页面 URL 按请求 `Host` + 端口生成（经 TLS 反代时按 `X-Forwarded-Proto` 推导 `https`），反代需正确传递 `Host` 与 `X-Forwarded-Proto` 并配置 `AI_TOOLBOX_TRUSTED_PROXIES`。
- **`AI_TOOLBOX_PLUGIN_ORIGIN`**：声明浏览器可见的插件页面外部 origin（例如 `https://plugins.example.com`）。必须是严格 `http(s)` origin（无路径、查询、片段、凭据，可带尾部 `/`）；非法值或与 `AI_TOOLBOX_PUBLIC_URL` 同源会导致启动失败。配置后插件页面 URL 使用该 origin，`isolatedOrigin` 以它与面板 origin 是否不同判定。

两者都不配置时 `aitoolbox plugin page-policy get <id>` 返回 `isolatedOrigin=false` 并给出原因。即使异源，逐插件 `allow-same-origin`（以及 `allowExternalCsp`）仍默认 `false`，需用户显式执行 `aitoolbox plugin page-policy set <pluginId> --allow-same-origin true`（或桌面插件详情）批准；变更策略立即吊销该插件全部旧页面 token。详见内置 `ai-toolbox` Skill 的 `references/docker.md` §2.4 / §4.7。

---

## 5. 内置 Bun 与 Magpie 插件

### 5.1 内置 Bun

- 镜像构建时 `bun-fetcher` 按目标架构下载 Bun `1.4.2` 并强制校验 SHA-256，最终放在 `/usr/local/bin/bun`（权限 755）。
- 插件宿主 `tauri/src/plugins/bun_runtime.rs` 的解析顺序是：用户手填路径 → 托管目录 `<app_data>/plugins/runtimes/bun/<version>/<asset>/bun` → PATH/常见目录中的 `bun`。
- 系统 Bun 版本必须 ≥ `BUN_VERSION`（当前 `1.4.2`）。镜像内置的 Bun 版本精确匹配，因此会被识别为 `system` 来源直接使用，**不会**在首次启动插件时再去 GitHub 下载。
- 如果用户在插件设置里手动填了一个不可用的 Bun 路径，回退逻辑会继续尝试托管目录和系统 Bun；可以用以下命令确认容器内 Bun 状态：

  ```bash
  docker exec ai-toolbox /usr/local/bin/bun --version
  # 预期输出 1.4.2
  ```

- 插件运行时宿主与插件包都位于 `/data/plugins` 下，随 `/data` 持久化。

### 5.2 Magpie 兼容插件

- 服务端内置 `magpie-community` 市场源（迁移时预置，离线兜底快照来自编译期嵌入的 `tauri/resources/magpie_market_fallback.json`），可在面板「Plugins」页浏览、安装、启用插件。
- 插件安装/更新按市场源从 npm 或官方 dist 分支拉取（npm 包走 Bun workspace `<app_data>/plugins/packages`）；需要容器具备出站网络访问能力。
- Provider 插件运行在按需启动的 Bun 宿主子进程中；网关中间件（`rquickjs`）、插件 `tool` 钩子（`/mcp/plugins`）、插件自定义页面（`magpie.page` / `magpie.pages` / `magpie.panels`）都复用同一套后端与数据目录。
- 插件账号凭据保存在 `/data/plugins/plugin-auth.json`（0600 权限，经跨进程锁写入）；插件私有数据位于 `/data/plugins/data/<slug>-<hash>/`；网关插件工具端点为 `/mcp/plugins`（兼容别名 `/mcp/magpie/tools`）。
- 无头环境没有系统钥匙串：插件官方账号等需要凭据库的密钥使用 `/data/plugins/keys/credentials.enc` 加密文件存储（主密钥见第 3 节 `AI_TOOLBOX_MASTER_KEY` 与 `/data/plugins/keys/master.key`）。
- 备份/恢复插件数据时，请整体备份 `/data`，不要只拷 SQLite 而漏掉 `/data/plugins`。

---

## 6. 远程 OAuth：粘贴回调 URL 登录

在 Docker/远程部署中，浏览器运行在用户自己的电脑上，而 OAuth 授权完成后浏览器会被重定向到 `http://localhost:<port>/...`。这个 `localhost` 是浏览器所在机器，不是服务器容器，因此页面通常打不开（连接被拒绝）。服务端提供了“粘贴回调 URL”兜底：

支持范围：Codex 浏览器 OAuth、Gemini CLI、Antigravity 以及插件托管的 OAuth 登录（只要回调监听在本机回环）。

操作步骤：

1. 在面板中发起对应账号的 OAuth 登录（例如官方账号登录、Codex 浏览器授权或插件登录弹窗）。
2. 在浏览器完成账号授权。浏览器跳转到 `http://localhost:<port>/...?...` 失败后，**复制地址栏中的完整回调 URL**（必须包含协议、端口、路径和查询参数如 `state`、`code`）。
3. 回到面板，在出现了「OAuth 回调助手 / 粘贴回调 URL」区域的地方（服务端模式下可见于：登录面板的「设置 → 安全设置 → 管理员账号与安全」、Codex 浏览器 OAuth 弹窗、插件登录弹窗），粘贴完整 URL 并提交。
4. 服务端会校验该 URL 并把它重放到进程内正在等待的回调监听器，面板显示成功或失败原因；成功后登录流程继续完成。

安全与排错要点：

- 只接受 `http://localhost:<port>/...` 或 `http://127.0.0.1:<port>/...`，拒绝包含用户名密码、片段、反斜杠、NUL、`..` 路径段的 URL，并拒绝网关/Control API/面板等保留端口，禁止重定向，超时 15 秒，响应体以流式读取并最多保留 64 KB，避免被当成 SSRF 跳板或被大响应拖垮。
- Antigravity 与 ZCode 等流程会把 OAuth `state` 注册到进程内待完成回调表，并在流程结束/取消时注销；校验 URL 中的 `state` 若命中已注册流程，会严格比对绑定的回调端口（若已知）与回调路径，不匹配直接拒绝。
- 等待中的回调流程有 15 分钟有效期（`PENDING_TTL`），超时后请重新发起 OAuth 登录。
- 如果提示端口或回调路径与当前等待的流程不匹配，说明粘贴的 URL 来自旧流程或错误工具，请重新发起授权并复制最新 URL。
- 回调 URL 只应粘贴回自己控制的面板；它包含一次性的授权码/state，不要发到聊天群或工单里。
- 该接口要求已登录面板（Cookie 或面板 Token），未登录请求会被拒绝。

---

## 7. SSH 远端同步与客户端接入

### 7.1 服务端模式下的 SSH 同步

- 服务端模式默认可见模块是 `skills`、`mcp`、`gateway`、`plugins`、`image`、`ssh`；本地 CLI 配置页（Claude Code/Codex 等）默认隐藏（可在设置里手动显示），且容器镜像不包含这些本地 CLI，不能做本机 CLI 接管。
- **不支持 WSL**（`supportsWsl=false`），SSH 仍保留；SSH 是手动同步模型：启用/选择连接不会自动全量同步，点击「立即同步」或切换 active connection 才同步。
- 同步方向是“容器内本地源 → 远端 SSH 主机”：
  - SSH 连接配置（地址、端口、用户名、认证方式、私钥内容或私钥路径等）保存在 SQLite `/data/ai-toolbox.db` 中，随 `/data` 持久化；请保护数据卷与备份文件。
  - 容器内 `HOME=/data/home`，`~` 展开为 `/data/home`（位于持久卷 `/data` 内）。如果把 `private_key_path` 指向文件，请把密钥放在 `/data` 内（例如 `/data/home/.ssh/id_ed25519`）或另行挂载到容器可读路径。
  - 容器需要具备访问远端 SSH 主机的出站网络；服务端使用内置的纯 Rust SSH 客户端，不依赖镜像内的 `ssh` 命令。
  - 远端只支持 POSIX Shell（Linux / macOS）；远端是 Windows `cmd.exe`/PowerShell 时会在写入任何文件前报错停止。
- 普通文件映射、MCP 配置和 Skills 中央仓库（默认 `/data/skills`）各有独立同步链路；Skills 会按工具规则创建链接或副本，并保留未托管路径的警告信息在 SSH 设置中。
- 同步设置、映射、状态与警告都保存在 SQLite 中；插件相关目录同步默认排除 `.git`、`node_modules`、`.venv` 等大目录。

### 7.2 客户端与 API 接入

- **浏览器**：访问 `http://<主机>:<端口>/web/`（单端口用 37123；分端口面板用 37124；访问根路径 `/` 会 `302` 跳转到 `/web/`），首次初始化管理员后登录。
- **OpenAI 兼容客户端**：Base URL 填 `http://<主机>:37123/v1`（或 `AI_TOOLBOX_PUBLIC_URL` + `/v1`），API Key 使用面板中创建的密钥。Anthropic / Gemini / 各插件自定义通道按面板对应页面显示的端点填写（例如模型路由插件入口通常为 `/plugin/model-router/v1`，Anthropic 风格在插件根路径，Gemini 原生在 `/v1beta`）。
- **公网/反代部署**：设置 `AI_TOOLBOX_PUBLIC_URL=https://your.domain[/subpath]`，面板会自动把本机地址改写为该公网地址；反代需要转发 `X-Forwarded-For` / `X-Forwarded-Proto` 并按第 4.4 节配置 `AI_TOOLBOX_TRUSTED_PROXIES`，WebSocket 与 SSE 需要关闭缓冲。
- **容器内 CLI**：镜像同时构建了 `aitoolbox` CLI，可在容器内操作本机 Control API：

  ```bash
  docker exec -it ai-toolbox aitoolbox status
  docker exec -it ai-toolbox aitoolbox --help
  ```

  Control API 只监听容器内 `127.0.0.1`，发现文件是 `/data/home/.ai-toolbox/control.json`（`0600`）。宿主机上的 `aitoolbox` 无法直接访问容器的回环控制面；如需从宿主机调用请进入容器执行，或按需使用面板。`AI_TOOLBOX_CONTROL_API_MODE` 控制写操作审批：默认 `read_only` 只允许读操作；`web_approve` 会在面板弹出审批；`auto_approve` 自动批准所有写操作，仅限可信环境。

---

## 8. 数据卷 `/data` 结构与备份恢复

### 8.1 目录结构

所有需要跨重启保留的状态都在 `/data`（`AI_TOOLBOX_DATA_DIR`）：

| 路径 | 内容 |
|---|---|
| `/data/ai-toolbox.db`（及运行期 `-wal`/`-shm`） | SQLite 主库：设置、供应商、MCP、Skills、插件清单、SSH 配置、面板管理员、会话、网关数据等。 |
| `/data/logs/server.log` | 服务端文件日志（同时输出到容器 stderr，可 `docker compose logs` 查看）。 |
| `/data/tmp/uploads` | RPC 上传临时目录，优雅停机时清理。 |
| `/data/tmp/exports` | 服务端 `dialog.save()` 导出暂存目录（通过 `capabilities.exportStagingDir` 暴露给前端），`/_rpc/download` 可下载其中文件，优雅停机时清理。 |
| `/data/plugins/` | 插件包与运行态：`packages/`、`plugin-auth.json`、`data/`、`runtime-host/`、`runtimes/bun/`（仅在回退托管下载时出现）、`agents/builtin/`、`cache/`、`test-runs/`、`extension-grants.json` 等。 |
| `/data/plugins/keys/` | 无头凭据加密文件 `credentials.enc` 与自动生成的主密钥 `master.key`。 |
| `/data/proxy-gateway/` | 网关运行态：`cli-proxy/<cli>/manifest.json` 与接管备份、`state/model-health.json`、`state/privacy-key`、`privacy-models/`、`request-logs/` 等。 |
| `/data/skills/` | Skills 中央仓库默认目录（若在设置中自定义了其他路径则以其为准）。 |
| `/data/image-studio/` | Image 模块渠道、任务与 `assets/` 图片资源。 |
| `/data/cache/` | 模型目录、定价、供应商配置等缓存数据。 |
| `/data/home/` | `HOME`，含 `.ai-toolbox/control.json`、可能的 `~/.ssh` 等用户目录内容（位于同一卷内）。 |
| `/data/config/`、`/data/xdg-data/`、`/data/state/` | `XDG_CONFIG_HOME`、`XDG_DATA_HOME`、`XDG_STATE_HOME`。 |

> 数据卷中包含管理员密码哈希、API Key、插件/官方账号凭据、SSH 私钥与加密主密钥，请限制宿主机 `./data` 目录权限（仅部署用户可读），备份文件同样按敏感数据处理。
>
> `/_rpc/download` 与 `/_rpc/asset` 只允许读取数据目录白名单子目录（`tmp/uploads`、`tmp/exports`、`image`、`image-studio/assets`、`backups`、`skills` 以及 `home/skill-group-*.json`），不会提供 `plugins/keys/`、`ai-toolbox.db`、`credentials.enc` 等敏感文件（返回 403）；作为 asset 返回的 `.html`/`.htm`/`.svg` 会附带 `Content-Security-Policy: sandbox`。上传文件名中的 `:`、`<`、`>`、`"`、`\`、`|`、`?`、`*` 等 Windows 非法字符会被替换为 `_`。

### 8.2 备份

**方式一：应用内备份（推荐日常使用）**

- 面板「设置 → 备份」支持本地路径、WebDAV、GitHub/Gitee 私有仓库备份与自动备份；SQLite 快照使用 `VACUUM INTO` 生成紧凑一致快照。
- 无头环境没有系统钥匙串，若使用备份加密，加密密码保存在 `/data/plugins/keys/credentials.enc`；请连同主密钥（`master.key` 或 `AI_TOOLBOX_MASTER_KEY`）一起安全保存，否则加密备份无法解密。
- 本地备份路径请设置在 `/data` 内（或确保容器内可写）才能被持久化。

**方式二：整卷冷备份**

```bash
# 先优雅停止，触发 SQLite WAL checkpoint 并确保无写入
docker compose stop

# 打包数据卷（保留权限位）
sudo tar czf ai-toolbox-data-$(date +%F-%H%M%S).tar.gz data

# 重新启动
docker compose start
```

不要在容器运行时直接复制 `ai-toolbox.db`（可能包含未 checkpoint 的 WAL）。若要热备，至少同时复制 `ai-toolbox.db`、`ai-toolbox.db-wal`、`ai-toolbox.db-shm`，或者使用应用内备份。

### 8.3 恢复

```bash
docker compose down

# 先保留现有数据以防误操作
sudo mv data data.before-restore

# 解压备份得到 data/（或手动重建目录并拷贝内容）
sudo tar xzf ai-toolbox-data-2026-01-01-120000.tar.gz

# 确保容器内 nonroot 用户可写
sudo chown -R 65532:65532 data

docker compose up -d
```

- 使用 `AI_TOOLBOX_MASTER_KEY` 注入主密钥的部署，恢复后必须使用同一主密钥环境变量；若换用新密钥，已加密的 `credentials.enc` 将无法解密（读取会 fail-closed，不会静默覆盖）。
- 如果更换服务器/架构，数据目录可直接迁移；镜像的 `amd64` 与 `arm64` 二进制共享同一数据格式。

---

## 9. 升级与故障排查

### 9.1 升级

- 使用预构建远程镜像（先将 `docker-compose.yml` 的 `image:` 指向目标镜像并注释 `build:` 段，见 2.2）：

  ```bash
  # 升级前先备份 /data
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

- 面板不提供桌面端那种进程内自动更新（`supportsDesktopUpdater=false`），设置页会提示 Docker 升级方式；不要尝试在容器内替换二进制文件后期待持久生效。
- 升级前确认版本同步检查通过（发布/构建流程）：

  ```bash
  node scripts/sync-tauri-version.mjs
  node scripts/check-versions.mjs "$(node -p "require('./tauri/tauri.conf.json').version")"
  ```

- 建议保留上一版镜像 tag 以便回滚；回滚时通常仍需兼容旧数据（升级前备份可在必要时回滚数据）。

### 9.2 常见故障

**容器启动失败 / 数据目录不可写**

```bash
docker compose logs ai-toolbox
# 若出现 Permission denied 或 Failed to create data directory
sudo chown -R 65532:65532 data
docker compose restart
```

确认 `./data` 所在文件系统没有被挂载为只读，也没有 SELinux 拒绝（必要时给挂载加 `:Z` 或调整策略）。

**无法访问面板 / 端口不通**

- 单端口模式下确认映射了 `AI_TOOLBOX_GATEWAY_PORT`（默认 37123）且 `AI_TOOLBOX_HOST=0.0.0.0`。
- 分端口模式下确认同时映射了面板端口与网关端口，且 `AI_TOOLBOX_PANEL_PORT != AI_TOOLBOX_GATEWAY_PORT`；查看日志是否有 `Failed to bind panel listener` 或配置校验错误。
- 使用 `curl -fsS http://127.0.0.1:37123/health` 或 `docker exec ai-toolbox /usr/local/bin/ai-toolbox-server healthcheck; echo $?` 检查健康状态。

**健康检查一直 unhealthy**

- `healthcheck` 按 `AI_TOOLBOX_HOST` 解析连接地址（`0.0.0.0`/`::` 回落 `127.0.0.1`，具体 IP 直连该地址）访问 `${AI_TOOLBOX_GATEWAY_PORT:-37123}/health`，要求 HTTP 200 且 JSON 中 `gatewayRunning != false`；确认配置与进程实际监听端口一致（若只改了宿主侧端口映射而不改容器内端口，检查容器内默认 37123）。
- 启动大数据量恢复或首次初始化可能需要超过 `start_period`，可先看日志确认是否仍在启动；若端口冲突或数据库损坏，日志会给出明确错误。
- 分端口模式下健康检查检查的是网关端口的 `/health`；即使面板端口正常，网关未启动（`gatewayRunning=false`）也会 unhealthy，请查看 `/data/logs/server.log`。

**面板提示未初始化 / 环境变量播种没生效**

- 环境变量播种只在数据库中不存在 `panel_admin` 记录时执行一次；已有管理员后修改 `AI_TOOLBOX_ADMIN_USER` / `AI_TOOLBOX_ADMIN_PASSWORD` 不会生效（这是安全设计）。
- 用户名超过 64 字符、密码为空或不足 8 位、bcrypt 哈希不是合法 `$2a$/$2b$/$2y$` 格式（支持 `user:$2b$...` 前缀）时，播种会跳过并在日志记录警告，不会写入不可用管理员记录。
- 首次打开面板即可直接走「初始化管理员账号」流程；公开暴露面板前请先完成注册或预置管理员（见 4.1 风险提醒）。

**登录被锁定 `too_many_attempts`**

- 默认同一真实客户端 IP 连续 5 次失败会锁定 5 分钟，响应带 `Retry-After`；策略与递增规则可在面板「IP 黑名单与防爆破」中调整，等待到期或由管理员在面板解除封禁；登录成功或手动解封会重置递增级别。
- 在反向代理后面时，如果没有配置 `AI_TOOLBOX_TRUSTED_PROXIES`，所有用户共享反代对端 IP，会互相触发锁定；请把反代地址加入白名单并确认反代正确传递 `X-Forwarded-For`。
- 刷新页面仍无法登录且重启容器后恢复，通常是 Access Token 内存态失效（重启后需重新登录，属预期）；若是 IP 被封禁导致面板返回 403 `ip_banned`，由管理员在「IP 黑名单与防爆破」解封，或用 `AI_TOOLBOX_IP_BAN_DISABLE=1` 临时放行后重启修复。

**HTTPS 反代后 Cookie 没有 `Secure` 或登录态异常**

- 把反代对端 IP/CIDR 写入 `AI_TOOLBOX_TRUSTED_PROXIES`，并让反代传递 `X-Forwarded-Proto: https`。
- 检查 `AI_TOOLBOX_PUBLIC_URL` 是否正确；如使用子路径反代，确认反代保留了路径前缀并转发到面板。

**网关请求返回 401/403**

- 默认 Fail-Closed：先确认面板中至少有一把**已启用**的 API Key，且请求 `Authorization: Bearer <key>` 正确；仅从非回环地址访问时才会要求 Key（本机回环请求默认放行）。
- Fail-Closed 模式下只要存在已启用 Key，携带有效 Key 且通过 IP 白名单的远程请求即可放行，不需额外打开桌面端 `api_key_auth_enabled` 开关；缺失/无效/停用 Key 返回 401 `invalid_api_key`，过期 Key 返回 401 `api_key_expired`（不计入暴力枚举），IP 不在全局或单 Key 白名单返回 403 `api_key_ip_forbidden`。
- 返回 429 `ip_temporarily_banned`（带 `Retry-After`）表示来源 IP 处于有效封禁（网关暴力枚举、面板 `manual` 封禁或 `banScope=all` 的 `panel_login` 封禁），可在面板「IP 黑名单与防爆破」解除，或用 `AI_TOOLBOX_IP_BAN_DISABLE=1` 临时放行；返回 413 `payload_too_large`（单端口代理预读）或 `request_body_too_large`（内部网关）表示请求体超过 `max_request_body_mb` 或 `AI_TOOLBOX_MAX_REQUEST_BODY_MB` 上限。
- 请求 `/mcp/plugins` 或 `/mcp/magpie/tools` 返回 403 `api_key_channel_forbidden`：这是渠道受限的 Key，MCP 全量工具入口只允许不带渠道限制的全局 Key。
- `/health` 仅 `GET`/`HEAD` 无需 Key，`POST /health` 属于受保护路径；单端口模式下 `/api/hello` 也会交给网关处理。
- 检查日志是否有 `Gateway Fail-Closed protection is active` 提示；不要为了省事在公网设置 `AI_TOOLBOX_ALLOW_NO_KEY=1`。

**远程 OAuth 回调失败**

- 确认粘贴的是完整回调 URL、来自当前仍在等待的登录流程（15 分钟有效），且主机是 `localhost` 或 `127.0.0.1`。
- 不要粘贴 `0.0.0.0`、局域网 IP、`https://` 或带用户信息的 URL；确认端口/路径与面板提示一致。
- 若回调端口被保留端口（面板、网关、Control API）占用，服务端会拒绝重放；重新发起登录并使用工具给出的回调端口。

**Bun / 插件安装失败**

- 在容器内检查 `/usr/local/bin/bun --version` 是否为 `1.4.2`，权限是否可执行。
- 检查 `/data/plugins/keys/` 权限与主密钥；如果设置了无效的 `AI_TOOLBOX_MASTER_KEY`，凭据读写会失败并记录错误。
- 插件安装需要访问 npm registry 或官方 dist 分支（GitHub），确认容器出站网络/代理可用；插件日志可在面板 Plugins 页的运行时日志查看。
- 插件下载与安装路径都在 `/data/plugins`，确认磁盘空间充足。

**SSH 同步失败**

- 确认远端为 Linux/macOS 且使用 POSIX Shell（远端 Windows OpenSSH 默认 `cmd.exe`/PowerShell 会被明确拒绝）。
- 检查容器到远端主机的网络连通性、用户名/认证方式/私钥；若使用 `private_key_path`，确认文件存在于容器内（`~` = `/data/home`）且权限可读。
- 首次同步按映射创建目录；若远端权限不足会记录在同步结果/警告中，查看 SSH 页面的错误详情与警告。

**备份恢复后凭据不可用**

- 检查 `AI_TOOLBOX_MASTER_KEY` 是否与备份时一致，或 `/data/plugins/keys/master.key` 是否随备份一起恢复；主密钥缺失/不匹配时凭据读取会失败，不会自动覆盖生成新密钥导致旧数据丢失。

**Docker 构建失败**

- 网络受限：通过 `--build-arg HTTP_PROXY=... --build-arg HTTPS_PROXY=...` 传入代理；Bun 下载慢或 GitHub 不可达时使用 `BUN_DOWNLOAD_BASE` 指向可信镜像源，但校验和仍必须匹配固定值。
- 目标架构不支持：`rust-builder` 只允许 `amd64 → amd64`、`amd64 → arm64`、`arm64 → arm64`，其它组合会在早期直接失败。
- 修改了 Cargo 版本但未同步锁文件：运行 `node scripts/sync-tauri-version.mjs`（会同时更新工作区里所有 crate 的 `Cargo.toml`、`Cargo.lock` 条目与根 `package.json`），否则 `cargo build --locked` 会失败；`scripts/check-versions.mjs <expected-version>` 校验 `tauri/tauri.conf.json` 与全部 Tauri/Cargo 清单及锁文件条目，PR CI 会以根 `package.json` 的版本作为期望值核对。
- 注意 `.dockerignore` 保持 `tauri/resources/`、`licenses/`、`LICENSE`、`NOTICE`、`web/`、`scripts/build-web.mjs`、`package.json`、`pnpm-lock.yaml`、`tauri/crates/rpc-macros/src/`、`tauri/crates/server/src/` 在构建上下文内；新增编译期 `include_str!`/`include_bytes!` 文件时同步检查 Dockerfile 真实源码层的 COPY 列表（`tauri/src/`、`tauri/crates/rpc-macros/src/`、`tauri/crates/server/src/`、`tauri/build.rs`、`tauri/resources/`、`tauri/tauri.conf.json`、`tauri/icons/`、`cli/src/`）及对应的 `touch` 列表。
