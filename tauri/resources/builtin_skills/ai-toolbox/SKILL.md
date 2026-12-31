---
name: ai-toolbox
description: AI Toolbox 桌面应用与 Docker / Headless 部署（ai-toolbox-server）的内置使用指南与 Agent 行动手册。当用户提到 AI Toolbox、aitoolbox 命令、docker exec aitoolbox、本地控制 API / control API、Coding CLI 供应商与模型配置、Proxy Gateway 接管或故障切换、Magpie 插件、Skills/MCP 同步、WSL/SSH 同步、Docker / Headless 部署、备份恢复、Arch Linux 安装（.deb 转 pkg 的 debtap 转换）时，先读本技能。也适用于排障：aitoolbox 退出码 3/4/5、approval_denied、approval_timeout、read_only、unsupported、gateway 端口占用、Docker 容器无法启动/健康检查失败或插件模型连不通。
---

# AI Toolbox 使用指南

AI Toolbox 是面向 AI 编程工具的个人配置工作台。它把分散在各 CLI 里的供应商、模型、提示词、Skills、MCP 和会话集中到一处管理，并可在本机启动统一代理网关。

本技能是随应用版本发布的内置文档，只读且不可删除。**Agent 优先通过 `aitoolbox` 操作 AI Toolbox**，不要直接改数据库、受管配置文件或内部 IPC。

## 1. Agent 行动 SOP

### 1.1 先确认控制面可用

```bash
aitoolbox status --json
```

- 返回 `running: true` 才继续。
- 退出码 `3` 表示应用没启动、控制面被关闭或令牌失效。请用户在「设置 → Agent 集成（本地控制）」中启用；默认不要读取/复制发现文件里的 token，只有本机找不到任何 `aitoolbox` 二进制时，才按 §3.9 的受限降级方式在内存中读取。
- Docker / Headless 部署下，CLI 与发现文件都在容器内：用 `docker exec ai-toolbox aitoolbox status --json`，发现文件为 `/data/home/.ai-toolbox/control.json`（只监听容器内 `127.0.0.1`）；宿主机上的 `aitoolbox` 无法直达容器回环控制面。详见 §3.12 与 `references/docker.md`。
- 需要完整命令树、退出码与 `cliKey` 枚举时，读 `references/control-cli.md`。

### 1.2 再确认能力边界

```bash
aitoolbox cli list --json
```

关注目标 CLI 的 `providerCrud`、`modelCrud`、`config`、`configReadOnly`、`prompts`、`apply`、`test`。`--cli` 只接受 `aitoolbox cli list --json` 返回的 16 个内置 `cliKey` 及其别名；Antigravity 已改为动态 `agent:` 插件，不是静态 `cliKey`。CodeBuddy 的全局配置只读；WorkBuddy 没有全局配置文件；OpenClaw / WorkBuddy 没有提示词方案。返回 `unsupported` 是能力边界，换 CLI 或换命令，不要当成授权失败重试。

### 1.3 通过 `aitoolbox` 执行并验收

- 查询：`aitoolbox provider list --cli codex --json`、`aitoolbox config get --cli codex --json`、`aitoolbox cli paths --cli codex --json` 等。
- 写入：新增/修改供应商 → `apply` → `provider test`；改全局配置 → `config set` 后再 `config get` 核对；提示词 → `prompt apply` 后检查 `isApplied`。
- 网关：`gateway status` / `gateway clis` → `engage` 或 `switch` → `gateway logs --only-failed`；停止前先 `restore`。原生会话与网关代理行疑似重复计数时，用 `gateway dedupe-diagnose [--cli <cliKey>] [--limit <1..=100>]` 做 L0 只读排查。
- 已被网关接管的 CLI 不要手工 `restore` 再改供应商：直接 `provider update` / `provider apply` / `model add`，后端会恢复直连、写入、再按原模式重新接管。
- 插件：`plugin install`（支持本地路径、npm 包、GitHub / Git 仓库，以及 `#ref:subdir` / `#:subdir` monorepo 子目录；HTTP(S) URL 禁止嵌入凭据，`git+http://` 仅用于可信内网）→ `plugin reload [id]` → `plugin logs` / `plugin middleware` / `plugin accounts` → `plugin link-cli`；npm、GitHub 与 Git 子目录插件检查或升级用 `plugin update [id] [--check-only]`（Git 子目录通过 `git ls-remote` 对比 commit SHA，仅 7–64 位十六进制 commit SHA 视为 pinned 跳过；单插件 apply 强制重拉刷新）；中间件执行顺序用 `plugin reorder <id>...`（`#1` 最先执行）；渠道标签用 `plugin provider-tags <provider> (--tag <tag>... | --clear)` 设置或清空（`plugin providers` 每行带 `tags`）；渠道/账号模型测试的请求与回复留痕用 `plugin test-runs [--kind ...] [--target ...] [--failed]`；插件市场条目（含 `builtin:*` 官方内置插件）用 `plugin market [--market-id <ID>] [--search <TEXT>] [--kind <KIND>]` 只读浏览（L0，`GET /v1/plugins/market`，不会触发写授权）。搜索聚合（路由模式、缓存、MCP 预算、fetch order 与逐源开关/模式/超时）用 `aitoolbox plugin search list|config|source|clear-cache|query|fetch` 配置或做 L0 实时测试；渠道限流（插件 Provider 与自定义渠道统一）用 `aitoolbox plugin rate-limit list|get|set|reset` 查看实时状态、设置 RPM/RPH/RPD/TPM 与并发/排队上限或重置计数（`GET /v1/plugins/rate-limits` 为 L0，`PUT` / `reset` 为 L1 需授权，响应脱敏；自定义渠道也可在创建/更新时通过 `rateLimit` 字段配置同一套限流）；渠道账号策略、渠道/账号代理、账号启停与重排、渠道/页面列表排序分别用 `aitoolbox plugin provider-account-strategy` / `provider-proxy` / `account-proxy` / `account-enable` / `account-disable` / `account-reorder` / `channel-sort` / `page-sort`，全部经控制面写入，不要直接改 SQLite。纯扩展（reader / tab / sandbox·event 任务）/ Agent / rquickjs 中间件 / Page / Panel 插件的安装、启停、卸载或选项变更不进入 Bun 宿主签名，通常 0 重启且不中断在途流；Bun 确需重启时先最多等待 5 秒排空。`aiToolbox.tasks` 声明的 `runner: "host"` 任务只在到期/手动触发时按需调用 Bun。
- 插件模型能力与渠道元数据：模型可声明 `serves: "embedding" | "rerank"`（宿主归一化为小写，其它值忽略）——这类非对话模型不进对话 / CLI 模型列表，非对话路由与连通性测试优先按 `serves` 判定（否则回退 `capabilities.output` 与模型名推断）；连通性测试对 chat 发聊天探针，对 embedding / rerank 分别探测 `POST <base>/embeddings`（body `{ model, input: "ping" }`）与 `POST <base>/rerank`（body `{ model, query: "ping", documents: ["ping"] }`），非对话探测不要求声明 `api.npm`。`magpie.providers` 可声明对象元数据：`risk`（`true` 或 ≤300 字纯文本，渠道详情与登录弹窗以 warning 提示展示）与 `localFolder: true`（渠道只允许本机回环直连：要求来源为回环且无非空 `x-forwarded-for` / `x-real-ip` / `forwarded` / `cf-connecting-ip` / `true-client-ip` 头；非直连访问单渠道或视频任务返回 403 `local_folder_only`，模型路由跳过该 target 且整条路由仅因此被跳过时同样 403 `local_folder_only`，跳过不冷却渠道、不记健康失败）。Provider 还可声明 `website`（仅 `https://`）与 `keysUrl`（`http(s)://`，无 userinfo），桌面端在详情抽屉 / 登录弹窗展示官网与「获取密钥」入口，打开前弹出目标域名确认。Provider 插件的 `input.magpie` 提供 `proxy(url, opts?)`（返回此刻对某 URL 发起 fetch 会使用的代理 URL，无代理返回空串；`opts.redact === true` 时把凭据替换为 `//***@`）；能力位不再宣告 `searchCards`。
- 插件与 Bun 下载：dist 索引、dist tgz、市场 registry 与 Bun 归档都先走官方直连，最多 3 次（失败间隔 500ms / 1.5s）；只有 HTTP 429/5xx 与超时、连接、请求/响应体、解码错误会重试，其它 4xx 与校验/解析错误会结束该源的重试。直连失败后，若设置里配置了 GitHub 镜像，就用镜像再试最多 2 次（直连返回非法 JSON 时同样会尝试镜像兜底）。dist 响应会校验 host（官方或配置镜像的 origin），tgz 必须通过 `sha512`，Bun 归档必须匹配固定 SHA-256；日志与错误中的镜像 URL 会去掉 `user:pass@`，网络错误保留完整根因链但不包含 URL。`plugin install` / `plugin update` 报下载失败时，先检查网络与镜像设置，不要绕过校验手工放入未验证文件。
- 插件网关 API 密钥：`aitoolbox plugin api-keys list|get|auth|network|create|update|enable|disable|rotate|delete|usage|limit-status|reset-rate-limit|ip-bans` 管理桌面「插件 → API 密钥」工作台。验证默认关闭（网关不校验密钥）；`auth --enabled true` 打开后 `/plugin/<provider>` 的模型列表与推理路由必须携带有效 `sk-atb-...` 密钥（`GET`/`HEAD` 探活端点除外）。允许非本机访问用 `network --allow-remote true`：它**强绑定开启验证**（验证关闭时服务端在授权前 400），并把网关监听切到 `0.0.0.0:<port>`；关闭验证时后端会自动把 `allowRemote` 归零并切回 `127.0.0.1`。`network` 用 `--allow-ip` / `--clear-ips` 管理全局来源 IP/CIDR 白名单；`create` / `update` 用 `--allow-ip` 设置单密钥白名单，`update --clear-ips` 清空；回环连接始终豁免。非本机来源只能访问 `/plugin/*`（验证关闭时 403 `remote_auth_required`）；`GET /health` 对任何来源都返回 200，插件工具 MCP 端点仅限回环（非本机 403 `loopback_only`），其他网关路由（普通 provider 路由、WebSocket 升级）一律 403 `remote_route_forbidden`；控制面本身仍只绑定 `127.0.0.1`。创建/轮换只返回掩码预览，完整明文只在桌面端显示；`--channel` 限定密钥可用的渠道（直连路由越权返回 403 `api_key_channel_forbidden`）；内置模型路由也按键过滤 target（全部被排除时同样 403 `api_key_channel_forbidden`），`/plugin/model-router/v1/models` 只列出允许渠道内的路由；`usage` 查看请求数/Token/费用。单密钥限流与总额度用 `create` / `update` 的 `--rpm` / `--rph` / `--rpd` / `--tpm` / `--max-concurrent` / `--queue-size` / `--queue-timeout-ms` / `--window-mode fixed|sliding`（没有 `--rps`）、`--max-total-cost-usd` 与 `--max-total-requests` 设置，`update` 用 `--clear-rate-limit` / `--clear-max-total-cost-usd` / `--clear-max-total-requests` 清除；`limit-status <id>`（L0）查看实时计数与额度进度，`reset-rate-limit <id>`（L1，`plugin.api_key.reset_rate_limit`）重置限流计数；过期时间与模型白名单用 `--expires-at <RFC3339>`、`--allowed-models <MODEL>`（支持 `prefix*` 前缀匹配）设置，`update` 用 `--clear-expires-at` / `--clear-allowed-models` 清除（过期密钥 401 `api_key_expired` 不计入暴力枚举，模型越界 403 `api_key_model_forbidden`）。按 IP 暴力枚举封禁与手动封禁用 `ip-bans list|policy|ban|unban|clear` 管理（`list` L0，其余 L1；默认 15 分钟内超过 100 次失败封禁 60 分钟，封禁期间非探活网关请求 429 `ip_temporarily_banned` + `Retry-After`）；经典查余额接口为 `GET`/`HEAD` `/v1/dashboard/billing/{subscription,usage}`、`/dashboard/billing/*` 与 `/plugin/model-router/v1/dashboard/billing/*`。
- Magpie 页面插件兼容根路由：启用 `page.service` 的插件（例如 `@magpie-community/page-fingerprint`）把页面里的模型请求直接发到本机网关根路径 `/v1/models`、`/v1/chat/completions`、`/v1/responses`、`/v1/messages`，账号与路由查询用 `/v1/magpie/quotas`、`/v1/magpie/route?session=`。根路径只聚合**插件渠道与自定义渠道**，不会接管 6 个原生 CLI 渠道；模型 id 必须写成 `<provider>/<model>`，缺少 `/`、任一侧为空、`group` 或 `model-router` 返回 400 `invalid_model`。`X-Magpie-Account` 用于钉选该渠道的启用账号，未命中返回 404 `account_not_found`，网关绝不静默换号。开启插件 API Key 验证后，根路由的**所有**调用（含回环）都必须带有效密钥；唯一例外是由本应用 Bun 宿主托管的 `page.service`——它经进程内一次性令牌 `X-AI-Toolbox-Host-Token` 免配置访问，且仅在本机回环、未显式携带用户密钥时生效；非本机连接与显式携带的无效用户密钥仍返回 401，用户密钥仍受渠道白名单约束。模型目录复用插件 provider 列表的 60 秒缓存；`/v1/magpie/quotas` 只读本地账号快照，不会向供应商刷新，也不会启动 Bun；根推理在请求日志/统计里记 `route_name = "magpie"`。根路径还支持共享非对话端点（`POST /v1/embeddings`、`/v1/rerank`、`/v1/systemone`、`/v1/decisions`、`/v1/images/generations`、`/v1/images/edits`、`/v1/audio/speech|transcriptions|translations`、`/v1/videos` 及 `GET/DELETE /v1/videos/{id}`），同样要求 `model` 为 `<provider>/<model>` 并聚合插件渠道与自定义渠道；插件渠道按元数据能力判定，`@ai-sdk/google` 图像模型走 Gemini `generateContent` 生图/改图；插件视频任务按创建时的服务账号 `account_key` 固定账号查询/删除。
- 页面服务与网关端口：Bun 宿主启动时会把当前网关地址写入子进程的 `MAGPIE_ADDR`，页面服务据此回连；网关停止时回退到持久化监听端口。网关端口变化只在「宿主运行中且存在启用 `page.service` 的插件」时自动重启宿主（先排空在途请求，旧进程最多等 2 秒释放端口），纯 Provider / hooks 插件不受影响。页面插件报连不上网关时，先确认 `aitoolbox plugin host-status` 与网关当前端口，必要时 `plugin host-restart`。多个页面声明相同 `service_port` 或端口被占用时，后端按 `MovedServices` 自动避让到空闲回环端口：临时端口只在进程内固定并同时用于页面/CSP/宿主启动，不写回 SQLite（页面设置持久化仍保存用户原值；重启后可能重新分配）。
- 页面桥外部链接与内嵌面板：`magpie.open(url)`（页面/面板 Bridge `url.open`）只允许已完成 `hello` 握手且当前可见的页面或内嵌面板打开外部 `http(s)` 链接（无 userinfo、非宿主同源、trim 后 ≤2048 字符、同一 frame 500 ms 冷却），`page_bridge.js` 会自动拦截 `<a target="_blank">` 外部 `http(s)` 链接的普通左键点击并改走同一通道；扩展 Tab 未实现该方法。内嵌面板（`magpie.panels`）的 `hello` 应答带 `panel: true`，`page_bridge.js` 据此设置 `data-magpie-panel` 并让页面表面使用 `--magpie-pane`（回退 `--magpie-card`）与透明底色，使面板融入宿主抽屉/区块。
- 插件运行环境：`plugin settings`（Bun 路径、npm registry、是否跟随应用代理、自动更新开关/间隔、Reader 单文件上限/任务总超时/单步静默超时）、`plugin bun-status` / `plugin bun-ensure` / `plugin bun-probe <path>`、`plugin host-status` / `plugin host-restart`、`plugin pages`（自定义页面清单）。Reader 限额用 `--reader-max-file-mb` / `--reader-job-timeout-secs` / `--reader-idle-timeout-secs` 设置：文件上限与任务总超时的 `0` 表示不限制（idle 超时仍兜底），idle 只接受 10–600 秒；保存后下一次同步或探测立即生效。单个文件超限/损坏只会让该文件失败，后续文件按需重建干净 worker（单作业最多 3 次），不会回退原生磁盘读取；单插件变更只取消该插件自己的 Reader worker。
- 插件扩展与诊断：`plugin tools`（Provider 插件 `tool` 钩子导出的工具 + 网关 MCP 端点）、`plugin sync-tools-mcp`（同步到中央 MCP 管理，L1）、`plugin actions` / `plugin panels`（菜单动作与内嵌面板）、`plugin hooks`（异步 `magpie.hooks` 诊断；`gatewayTimeoutMs` 用户保存上限 300000 ms，未保存时读取插件 `package.json` 的 `magpie.options.gatewayTimeoutMs`（上限 30000 ms），默认 1000 ms；网关 begin/finish/signIn 按插件超时动态计算等待预算，首次启动 Bun 不计入；后台 OAuth 续期失效也会触发 `onSignIn` 并由宿主去重）。
- CLI Agent 插件（`magpie.agent`）：用 `sessions.roots` + `sessions.usage`（导出 `collectSessionUsage`）把全新 CLI 的会话浏览与用量采集接入；支持纯会话用量采集模式（省略 `config` / `files`，或在 `agent.ui` 写 `showTab: false`），不新增顶部 CLI Tab，但仍参与 Gateway 统计与 `agent:<id>` 筛选。动态 CLI 键为 `agent:<id>`，Gateway 统计/明细会按插件名称独立展示，可用 `aitoolbox gateway logs --cli agent:<id>` 精确筛选，卸载插件不删历史账本。日志加密或为专有格式时，可声明 `aiToolbox.readers` 并在 `supports[].tools` 中精确列出 `agent:<id>`，插件启用后自动接管会话浏览与用量采集；reader 出错不会回退原生磁盘。`collectSessionUsage` 支持 `cursor` / `pageSize` 分页（返回 `{ records, nextCursor?, done? }` 或兼容旧数组），整轮复用同一个 JS 模块与 Reader worker；宿主原语新增 `host.listFilesPage` 与 `host.readFileSlice`，文件对象带 `mtimeNanos`（十进制字符串）与 `stamp`，适合分段读取超大 JSONL。开发与字段细节见 `references/plugins.md` §7.5。
- 数据源读取器：`aitoolbox reader list|probe|runtime-probe` 查看 `aiToolbox.readers` 声明的只读 sidecar worker。插件的启用状态就是唯一开关：启用后，其 `supports[].tools` 中精确声明的 `(toolKey, sourceKind)` 自动生效，`*` / `agent:*` 通配不会自动接管；多个启用插件声明同一目标时按已安装顺序先到先得，后来的显示为冲突（`shadowed`）；禁用插件即恢复内置读取。导入、费用核查与会话浏览都走生效的 reader，启动失败不会回退内置读取器。`reader probe` 会握手并可选抽样 `discover`，失败常以 `ok:false` + `errorCode` 返回；`reader runtime-probe node|bun [--path <PATH>]` 在保存前验证运行时可执行文件（5 秒内执行 `--version`），失败同样以 `ok:false` 返回。Node 路径用 `plugin settings --node-path <PATH>` / `--clear-node-path` 设置。
- 扩展插件（`kind: "extension"`，`aiToolbox.tabs` / `aiToolbox.gatewayWidgets` / `aiToolbox.readers` / `aiToolbox.tray` / `aiToolbox.tasks`）：同一个插件包可以在主顶栏注册全屏自定义工作台 Tab（`aiToolbox.tabs`，最多 32 个，`keepAlive` 默认 `true`），在网关首页自定义画布注册 HTML 组件（`aiToolbox.gatewayWidgets`，最多 32 个，支持 `replaces`、`defaultSpan`、`defaultHeight`；组件页面可通过 `window.aiToolbox.gateway` 在声明 `gateway:stats:read` 后只读查询与网关首页同口径的统计，并用 `onFilterChange` / `resize` 跟随宿主筛选与高度），组合只读数据源读取器，在系统托盘挂一个插件自己的快捷菜单（`aiToolbox.tray`，最多 64 项；声明 `tray:menu` 后可用 `window.aiToolbox.tray.setItems/clear/getItems/onClick` 在运行时替换），并声明由宿主调度的定时/手动任务（`aiToolbox.tasks`，最多 32 条；`sandbox` / `event` / `host` 三种 runner，只有 `host` 会按需启动 Bun；`sandbox` 与 `host` 任务的 `ctx.notify.send`、页面 `window.aiToolbox.notify.send` 与 Provider 插件 `input.magpie.notify` 统一需要 `tasks:notify` 权限并共用用户通知渠道）。页面可用 `window.aiToolbox.tasks` 管理自己的动态任务（`list` / `get` / `getRuns` 需 `tasks:read`，`register` / `update` / `unregister` / `runNow` / `stop` 需 `tasks:manage`；单插件动态任务上限 32 条），`event` 任务通过 `tasks.onTrigger` 接收并自动回传结果。Tab 页面运行在宿主本机静态服务 + 沙箱 iframe 中，通过 `window.aiToolbox` Bridge 使用私有 KV/文件（`storage:kv` / `storage:files`）、经用户授权的本机文件读写（`aiToolbox.fsRoots`，最多 64 条；`fs:read` / `fs:write`；支持声明式预设根与运行时选目录/文件）、只读 SQLite（`aiToolbox.sqlite` / `sqlite:read`）、域名白名单外部 HTTP（`aiToolbox.net.fetch` / `net:fetch`，`allowHosts` 最多 256 个）、隔离的原生子 Webview 嵌入/独立窗口（`aiToolbox.webview` / `webview:embed`，每插件最多 64 个）、本机可执行文件启动/执行（`window.aiToolbox.process` / `process:spawn`：每次启动需用户逐次确认或记住相同组合，不经过 shell，Windows 提权走 UAC）以及渠道额度快照（`window.aiToolbox.channels`：`listQuotas` 需 `channels:quota:read`，`reportQuota` 需 `channels:quota:write`；沙箱任务可用 `ctx.channels.reportQuota`，同样需 `channels:quota:write`）。页面可声明 `aiToolbox.pageCsp`（`scriptSrc` / `connectSrc` / `imgSrc` / `frameSrc` 四个外链源数组，每项只接受 `http(s)` origin 或 `https://*.domain` 通配，单指令最多 32 条，拒绝 `*`、`data:`、`javascript:`、路径与凭据）申请外链源白名单，但默认不生效，需用户通过 `aitoolbox plugin page-policy set <id> --allow-external-csp true` 批准后才进入页面 CSP；逐插件的 `allow-same-origin` 同样默认关闭（`pagePolicy` 由 `plugin page-policy get|set` 管理），桌面端插件页面天然与面板异源，无头模式必须配置 `AI_TOOLBOX_PLUGIN_PORT` 或与 `AI_TOOLBOX_PUBLIC_URL` 异源的 `AI_TOOLBOX_PLUGIN_ORIGIN` 才允许开启，单端口同源下前后端双重硬拒绝（防 Cookie / `/_rpc` 逃逸）。**Bridge 可用范围**：`window.aiToolbox.fs` / `sqlite` / `net` / `process` / `tray` / `webview` 等扩展 Bridge 只在扩展 Tab（`aiToolbox.tabs`）里可用；普通 `magpie.page` 页面只有 `tasks`（非 `service` 模式）/ `channels` / `gateway` / `notify`，内嵌面板与网关组件只有 `channels` / `gateway` / `notify`，页面进入 `page.service` 模式后连普通页面的 `tasks` / `channels` / `gateway` / `notify` 也不提供；无头/Docker 下原生 Webview（`webview.*`）与托盘 `tray.setItems` / `tray.getItems` 返回 `unsupported_in_headless`（`tray.clear()` 为 no-op）。纯扩展包不启动 Bun；完整清单、权限、目录授权、托盘菜单、定时任务与 Bridge API 见 `references/plugins.md` §8。
- 定时任务操作：`aitoolbox plugin tasks` 已支持完整定时任务管理：任务实例 `list|get|create|set|delete|duplicate|run|stop|action|runs|runs-clear|cron-preview`、单文件脚本 `scripts list|get|import|parse|save|export|patch|delete|preview`、多渠道通知 `notify get|set|test|send`、CF 自动求解配置、连通性测试与多服务管理 `captcha get|set|test` / `captcha service add|update|delete|reorder`（内置 `flaresolverr` 自部署与 `custom` 自定义预设；服务按优先级兜底并各自独立开关 Turnstile / cf_clearance / probe。`captcha get` 是 L0，返回 `{ enabled, proxySelection, services[] }`，只含 `hasApiKey` 与每个服务配置（纯 `{{apiKey}}` 占位符保留，明文密钥永不回显）；`captcha set` 只改全局开关与连接代理：`--proxy-mode inherit|system|direct|profile` 与 `--proxy-profile-id <ID>`（`proxySelection` 仅用于本机连接求解服务 URL 的连接代理，不覆盖任务出口代理，也不作为模板 `{{proxy}}` 变量；支持 HTTP/HTTPS/SOCKS5 profile），绝不接受代理 URL 或凭据参数；`captcha service add/update` 的 API 密钥只能通过 `--api-key-env`、`--api-key-stdin` 或 `--json-body` 传入，没有明文 `--api-key` 参数；`service update` 的 `--clear-api-key` 与显式密钥来源互斥，`service delete` 在全局启用时删除最后一个启用服务会在授权前 400，`service reorder` 必须列出全部服务 id；`captcha test` 支持 `--service-id` 与可选 `--json-body` 草稿补丁，测试单个服务探测端点（按服务 probe 模板，如自定义模板 `{{baseUrl}}/balance`、FlareSolverr `{{baseUrl}}/health`），不扣额度、不落库；任务自身的出口代理由任务级 `proxySelection` 决定，声明 `tasks:captcha` 且 CF 已启用时模板 `{{proxy}}` 等变量只取任务自身解析出的 HTTP/HTTPS 代理（`direct`/`system`/SOCKS5 不传模板代理），需要 `cf_clearance` 出口一致时应在任务自身选择 HTTP/HTTPS 代理；若所选 CF 连接代理 profile 被停用或删除，声明 `tasks:captcha` 且 CF 已启用的任务运行与 `captcha test` 会报配置错误，未声明或未启用的任务不构建求解客户端、不受影响）。`aitoolbox plugin tasks list --json` 返回的 `id` 是宿主数据库 UUID，所有任务实例命令与 `window.aiToolbox.tasks` 都传它；`pluginTaskId` 只是清单/动态任务的逻辑标识，拿来当参数会 `not_found`。密钥只能通过 `--secret-env KEY=ENV`、`--secret-stdin KEY` 或 `--json-body` 传入，绝不放进 argv；`--secret-stdin` 与 `--json-body -` 不能同时读 stdin。`plugin tasks run` / `action` 与 `scripts preview` 的本地 socket 超时至少 330 秒；`run` 的退出码 `0` 只代表请求完成，必须看 `outcome.status` / `outcome.success`（`skipped` / `failed` 同样是 0）。`schedule.timezone` 已由 `chrono-tz` 按真 IANA 时区计算调度与 `cron-preview` 预览；任务支持调度随机偏移（`--jitter-minutes 0..=60` / `jitterMinutes`，在计划时间前后随机偏移 ±N 分钟，`0` 表示准点执行；后端记录名义计划时间，提前触发后不会在名义时间重复运行）与失败自动重试（`maxRetries` 0..=5、`retryDelayMinutes` 1..=180、`consecutiveFailures`），重试耗尽且 `notifyAllowed` / `notifyOnFailure` 允许时由宿主发送失败告警。`scripts preview` 不落库、不真实外发通知，但 `ctx.http` 会真实请求脚本白名单域名；可用 `--source-task-id` 在后端安全复用已有任务的加密密钥（明文不出后端），脚本用 `ctx.task.trigger === "preview"` 区分试跑。企业微信/钉钉单渠道可用 `messageFormat: "text"` 发送纯文本，并用 `stripMarkdown`（默认 `true`）清理 Markdown 与 `<font>` 标签。`plugin tasks notify send --title <text> [--body <text>] [--body-stdin] [--json-body <path|->]` 经用户已配置的桌面通知与启用渠道发送自定义通知（L1 `plugin.task_notify.send`）：`--body` 与 `--body-stdin` 互斥、`--body-stdin` 与 `--json-body -` 互斥（都读 stdin），`--json-body` 作为基础对象并由显式 `--title` / `--body` / `--body-stdin` 覆盖同名字段，合并后 `title`/`body` 不能同时为空（本地退出码 2）；服务端校验 `title` ≤120 字符、`body` ≤2000 字符、`data` 为对象且序列化 ≤32 KiB，返回 `{ sent, channels, errors }`。插件统一通知通道：页面 `window.aiToolbox.notify.send(title, body, data?)`、`host` 任务 `ctx.notify.send(title, body, data?)`（遵守任务实例 `notifyAllowed` 开关）与 Provider 插件 `input.magpie.notify(title, body, data?)` 均复用 `tasks:notify` 权限和同一套用户通知设置，`host` / Provider 通道走本机回环内部接口 `/v1/magpie/notify`（携带 `X-AI-Toolbox-Host-Token`，非回环或缺失/错误令牌一律 403，不记请求日志）。沙箱任务通知需要脚本或插件声明 `tasks:notify`；新建清单任务默认 `notifyAllowed=true`，但用户在任务设置里关掉或试跑时 `ctx.notify.send` 只写日志、不真实外发。沙箱任务还可通过 `ctx.captcha.solveTurnstile` / `ctx.captcha.solveCfClearance` 使用用户配置的「CF 自动求解」服务：需插件声明 `tasks:captcha` 或 `.task.js` 头部 `permissions.captcha: true`；预览模式拒绝且不触网；整页 `cf_clearance` 绑定解题出口 IP 与 User-Agent，需要在声明 `tasks:captcha` 的沙箱任务自身选择 HTTP/HTTPS 出口代理（任务 `proxySelection`：`inherit` / `system` / `direct` / `profile`），求解模板的 `{{proxy}}` 等变量只从该任务自身代理推导（`direct` / `system` / SOCKS5 不传模板代理）；「CF 自动求解」的 `proxySelection` 只是本机连接求解服务 URL 的连接代理（`inherit` / `system` / `direct` / `profile`，支持 HTTP/HTTPS/SOCKS5），不改变任务出口；内置 `newapi-checkin` 已自动接入。`.task.js` 可在「任务脚本」与内置编辑器之间双向编辑（可视化 ↔ 代码），导出后再导入即可复用；完整字段、`ctx` API 与示例见 `references/plugins.md` §8.8（统一通知通道见 §3.6 / §5.10 / §8.4.8），完整命令参数与风险分级见 `references/control-cli.md` §2.2 / §4。
- 模型路由与自定义渠道：`aitoolbox route list|get|create|update|enable|disable|delete|import|set-when|settings|sticky-list|sticky-rebind|sticky-delete|sticky-clear` 管理内置 `model-router`（公开模型 id → 多渠道 target，支持优先级/权重/粘性/条件路由，`modelType` 支持 `chat|embedding|rerank|image|video|audio|systemone|decisions` 8 种；非对话路由 target 可为自定义渠道或插件渠道，支持混合 failover，插件能力按 `outputs`/`decides`+`decide` 判定，Decisions↔SystemOne 跨协议桥接、`@ai-sdk/google` 生图走 Gemini `generateContent`；`route settings` 的 `rootCompatEnabled=true` 时根路径 `/v1/*`、`/v1beta/*` 改由内置模型路由承接，`POST /mcp` 等同 `/mcp/plugins`）；`aitoolbox channel list|get|create|update|delete|fetch-models|detect-endpoints|test|usage-templates|quotas|usage-config|refresh-usage|detect-usage` 管理 17 种协议（4 种对话 + 13 种非对话：embeddings / rerank / systemone / decisions / image / video / audio）的自定义上游及其用量/额度查询；`create` / `update` 支持 `--tag <tag>`（可重复）、`--clear-tags` 与 `--json-body` 的 `tags` 字符串数组，`--json-body` 还支持 `endpoints`（按协议覆盖 baseUrl/path）与 `modelProtocols`（按模型收窄可用协议），`detect-endpoints` 用已存凭据只读探测 4 种对话协议是否可用。用量查询：`usage-templates` / `quotas` / `refresh-usage` / `detect-usage` 是 L0（只读或仅刷新本机额度缓存，只用已存凭据，不写配置），`usage-config <id>` 是 L1 局部更新用量查询配置（`***` 不得回写）。`route set-when` 按请求内容（token 量、流式、图片/文档、请求格式、推理档位、本地时段、请求头）筛选 target，敏感请求头条件值在响应中显示为 `***`。`route sticky-list` 是 L0（查看活跃粘性会话），`sticky-rebind` / `sticky-delete` / `sticky-clear` 是 L1。删除是 L2；渠道 API Key 只走 `--api-key-env`、`--api-key-stdin` 或 `--json-body`，不要写进 argv。
- 全局模型定价：`aitoolbox pricing list|resolve|set|delete|sync`。全局 `model_pricing` 表是**全系统唯一的价格事实源**，网关统计、请求明细、本地 Session 估算、模型路由以及 Pi / OMP / OMO Native / OpenClaw 等同步共用这一份定价；模型路由的 `modelCard` 只描述模型能力，不存独立价格副本。`list` / `resolve` 是 L0（`resolve` 会显示命中行与 `exact` / `fallback`），`set` / `sync` 是 L1，`delete` 是 L2。
- 模型目录：`aitoolbox catalog status|sync`。`status`（L0）查看当前 `models.dev` 动态目录的来源（`cache` / `bundled`）、更新时间与供应商/模型规模；`sync`（L1）同步最新 `models.dev` 动态目录并热刷新预设索引。该目录与全局 `model_pricing` 解耦，不会覆盖 L1 精校预设或价格表；导入供应商/拉取模型时仍自动按模型 ID 补齐能力预设。
- Skills：`aitoolbox skills list`（L0）查看已托管 Skill、来源与各工具目标状态；`aitoolbox skills update <id>`（L1）从源更新单个 Skill 并同步受影响工具，返回 `content_changed` 与每目标 `targets[]`。部分目标失败时退出码 5、`error.code=skill_sync_failed`，完整结果在 `error.details`；按 `targets[].error` 修复后重跑同一条命令即可自动重试失败目标。
- MCP：`aitoolbox mcp list|get|tools|scan`（L0）查看 Server、可用工具与可导入来源；`mcp create` / `mcp update <id>` / `mcp delete <id>` / `mcp enable-tool` / `mcp disable-tool` / `mcp enable` / `mcp disable` / `mcp sync` / `mcp import` 管理 Server 与同步（除 `delete` 为 L2 外均为 L1）。`server_config` 的 env / headers / secret 只能通过 `--json-body` 传入，不要放进 argv；`create` / `update` 的 `--timeout` 是 MCP Server 自身的 OpenCode 毫秒超时（`McpServer.timeout`，单位 ms），本地请求超时写在 `mcp` 之前（例如 `aitoolbox --timeout 300 mcp create --json-body server.json --timeout 60000`）。`mcp sync` 或 `mcp enable` 的恢复同步有失败目标时退出码 5、`error.code=mcp_sync_failed`，完整详情在 `error.details`；响应里的 `***` 是掩码，`update` 省略或传 `***` 会保留旧 secret。完整参数与脱敏规则见 `references/control-cli.md` §2.16。
- 人设：`aitoolbox persona list|get|create|update|delete|use|mode|enable|disable|settings|import|push|targets` 管理系统提示词。`persona use <id>` 切换激活人设并默认打开引擎（`--no-enable` 只切换）；`persona delete` 是 L2；`persona push <id> --cli <key>` 把正文写入各 CLI 的提示词方案。完整参数见 `references/control-cli.md` §2.10。
- 设置：`aitoolbox settings` 读取/局部更新应用设置（GET 会把 WebDAV/S3 凭据与 URL userinfo 遮成 `***`），`aitoolbox privacy settings` 读取/局部更新网关数据脱敏配置；写操作均为 L1，未知顶层字段、类型错误或空对象返回 400。
- 前端页面存储：`aitoolbox ui-storage list|get|set|delete|clear`（别名 `local-storage`）查看、修改、删除和清除前端页面 `window.localStorage` 中的纯前端偏好（表格列宽、列显隐、分页条数、筛选与侧栏折叠等，例如 `ai-toolbox:gateway-requests:column-widths`、`ai-toolbox:plugin-accounts:column-widths`）；`list` / `get` 为 L0，`set` / `delete` 为 L1，`clear`（`--prefix` 或 `--all` 恰好一个）为 L2。`set` 的 `--value` / `--value-stdin` / `--json-value` 恰好给一个（`--json-value` 本地校验 JSON 并紧凑序列化）；`get` 不存在的 key 返回 404 `not_found`（退出码 5）。所有子命令都依赖活跃的前端窗口/面板：未打开、5 秒内无应答或事件派发失败时返回 503 `ui_unavailable`（退出码 5，不是授权失败也不是应用未启动；无头 / Docker 部署没有可操作的前端页面）；响应经脱敏边界返回，value 中的凭据形态文本显示为 `***`。写入或清除后用 `get --json` 核对；完整参数与示例见 `references/control-cli.md` §2.17。
- Docker / Headless 部署中，以上命令在容器内执行：`docker exec ai-toolbox aitoolbox <command> ...`；审批策略由 `AI_TOOLBOX_CONTROL_API_MODE` 控制，默认 `read_only`（写操作返回 `read_only`、退出码 4），可设为 `web_approve`（写操作在面板审批）或 `auto_approve`（仅限可信环境）。
- 每次写操作后做一次只读核对，不要只相信退出码。

### 1.4 授权与失败处理

- 默认授权模式是「每次都询问」：L1 可逆写入和 L2 高风险操作都会在桌面弹窗等待用户点击。
- 退出码 `4` 表示用户拒绝、授权超时、本地等待超时、只读模式或能力不支持。看 `--json` 的 `error.code`：`approval_denied` / `approval_timeout` / `request_timeout` / `read_only` / `unsupported`。**不要循环重试、不要换端口/换命令绕过，也不要说“已经完成”。** 向用户说明具体原因，等待新指示。`request_timeout` 是 CLI 的 `--timeout` 先到期（常见于还在等授权），把 `--timeout` 调到 `approvalTimeoutSecs` 以上再试，不要当成应用没启动。
- 退出码 `5` 是执行错误（`bad_request`、`not_found`、`conflict`、`method_not_allowed`、`internal_error`、`ui_unavailable`）：读取 stderr 或 `--json` 错误体，修正参数/目标后重试一次；仍失败就报告事实。`ui_unavailable`（HTTP 503，`ui-storage` 系列）表示当前没有活跃的前端窗口/面板可执行 `window.localStorage` 操作（或页面 5 秒内未应答），先打开 AI Toolbox 窗口/面板再试，不要当成应用未启动或授权失败，也不要绕过控制面直接改前端存储。
- 写操作默认等待桌面授权，`--timeout` 默认 120 秒，必须大于设置页的 `approvalTimeoutSecs`（默认 60 秒）。
- API Key 只通过 `--api-key-env` 或 `--api-key-stdin` 传入；不要把 Key 放进 argv、日志、聊天记录或提交。

### 1.5 绝对不要做

- 不要直接读写 SQLite、`~/.ai-toolbox/control.json`、`plugin-auth.json` 或各 CLI 的受管配置文件来绕过授权。唯一例外是 §3.9 的受限降级：仅在内存中读取发现文件的 `url`/`token` 发起临时排障请求，不写回、不回显。
- 不要读取、打印或提交用户的 API Key、OAuth token、Cookie 或私钥明文。
- 不要把发现文件里的 token 写进 URL、环境变量示例、脚本或仓库。
- 不要在用户未确认的情况下卸载插件、删除供应商、停止网关或切换到 `auto_approve`。

## 2. 核心能力速览

| 能力 | 能做什么 | 用户通常在哪里操作 |
| --- | --- | --- |
| Coding CLI 配置管理 | 统一管理 16 个内置 Coding CLI 与动态插件 Agent 的供应商、模型、官方账号、全局提示词、插件和根目录 | 左侧对应 CLI 的 Tab，或 `aitoolbox` |
| Proxy Gateway | 在本机启动多协议代理网关，接管 Claude Code / Claude Desktop / Codex / Grok / Kimi / Gemini CLI / OpenCode / WorkBuddy / CodeBuddy 等客户端，做协议转换、故障切换、请求日志和用量统计 | `Gateway` Tab，或 `aitoolbox gateway` |
| 数据脱敏 | 在请求发往上游前把密钥、个人信息和自定义词替换为确定性占位符，响应再还原；支持内置规则、字面量/正则/前缀规则、脱敏词、本地模型、插件模型、Provider 跳过与 `route_to` | `Gateway` → 设置 → 数据脱敏，或 `aitoolbox privacy settings` |
| Skills 中央仓库 | 从 Git 仓库或本地目录安装 Skill，保存在中央仓库，再按工具同步；支持 Universal 公共目录、自动发现、分组、标签和批量操作；可用 `aitoolbox skills list` / `aitoolbox skills update <id>` 查询与单条更新 | `Skills` Tab，或 `aitoolbox skills` |
| MCP 管理 | 集中维护 MCP Server，导入导出、分组、收藏，并同步到多个支持 MCP 的工具 | `MCP` Tab，或 `aitoolbox mcp` |
| 会话管理 | 浏览、搜索、重命名、导入、导出和删除各 CLI 的会话记录；插件 Agent（`agent:<id>`）通过 `magpie.agent` 的 `sessions` 提供只读浏览，动态 CLI 会出现在筛选列表 | 各 CLI Tab 的会话区或 `Session` 入口 |
| WSL / SSH 同步 | 把本机配置、MCP 和 Skills 同步到 WSL 或远程 SSH 主机 | `Settings` → WSL / SSH |
| 备份恢复 | 本地、WebDAV、GitHub/Gitee 私有仓库备份，可加密、可自动执行 | `Settings` → 备份 |
| 插件体系 | 安装、重载、检查更新和升级 Magpie / OpenCode 兼容插件；Provider 渠道（多账号、额度、签到、自动签到编排（计划/错峰/失败重试/记录，可用 `aitoolbox plugin checkin` 与 `/v1/plugins/checkin/*` 管理）、模型发现、模型标签 `magpie.tag`、账号卡片动作 `auth.action`、模型流式转发）、可排序的 `rquickjs` 网关中间件（含 `onProvider`/`onAccount`、路由策略 `strategies`、Web 全局对象与大整数保护）、异步 `magpie.hooks`、`search` 搜索/读页 hooks、`tool` 钩子到本机 MCP、自定义页面 / `magpie.actions` / `magpie.panels`、CLI Agent 插件（`magpie.agent`，含 `sessions` 会话浏览与 `sessions.usage` 用量采集）、扩展插件（`kind: "extension"`：自定义顶栏工作台 Tab `aiToolbox.tabs`、网关首页自定义画布组件 `aiToolbox.gatewayWidgets` 与只读统计 Bridge `window.aiToolbox.gateway`（需 `gateway:stats:read`）、系统托盘快捷菜单 `aiToolbox.tray`、私有 KV/文件、声明式或交互式目录授权文件读写、只读 SQLite、域名白名单外部 HTTP、隔离原生子 Webview，以及 `aiToolbox.readers` 只读数据源读取器）、隐私规则包 `magpie.privacyRules`（pf-serve 规则包，按分类开关生效）、插件定时任务（`aiToolbox.tasks`、`.task.js` 单文件脚本与内置编辑器、多渠道通知、CF 自动求解 `ctx.captcha`（多服务优先级兜底，FlareSolverr / 自定义预设））、统一通知通道（页面 `window.aiToolbox.notify.send`、`host` 任务 `ctx.notify.send` 与 Provider 插件 `input.magpie.notify` 均复用 `tasks:notify` 权限和同一套通知渠道）与逐插件页面策略（`aiToolbox.pageCsp` 外链白名单需用户批准，`allow-same-origin` 默认关闭、无头模式需独立插件入口），并用能力矩阵提示未支持项 | `Plugins` / 插件中心，或 `aitoolbox plugin` / `aitoolbox reader` |
| 插件工具中心 | 集中管理启用插件声明的网络搜索/读页源与插件 MCP 工具：搜索源能力（搜索/读页）、参与模式、仅兜底、优先级与超时；fast / balanced / full 路由、RRF 融合、查询缓存与 MCP 输出预算；`/mcp/plugins` 端点复制与同步到全部 CLI；插件工具的 `skills:read` 标记；右侧抽屉实时测试 `web_search` / `web_fetch` | 插件中心 → 工具中心（`/plugins/tools`），或 `aitoolbox plugin search` |
| 插件 API 密钥 | 为网关 `/plugin/<provider>` 路由生成可停用的 `sk-atb-...` 密钥：全局验证开关（默认关闭）、可选非本机访问（监听 `0.0.0.0`，强绑定验证）、全局与单密钥两级来源 IP/CIDR 白名单、限定渠道、按密钥限流与总额度（`rateLimit` / `maxTotalCostUsd` / `maxTotalRequests`，`limit-status` / `reset-rate-limit`）、过期时间与模型白名单（`expiresAt` / `allowedModels`，越界 403 `api_key_model_forbidden`）、按 IP 暴力枚举封禁与手动封禁（`ip-bans`）、按密钥统计请求数/Token/费用、轮换与删除；完整明文只在桌面端显示 | 插件中心 → API 密钥，或 `aitoolbox plugin api-keys` |
| 模型路由 | 把一个公开模型 id 映射到多条上游渠道 target，支持优先级、权重、粘性会话（`sticky-list` 查看，`sticky-rebind` / `sticky-delete` / `sticky-clear` 管理）、根路径兼容 `rootCompatEnabled`（`/v1/*`、`/v1beta/*`、`POST /mcp`）、条件路由（token/模态/请求头/时段等）与自适应/加权轮询/故障切换策略 | 插件中心的模型路由，或 `aitoolbox route` |
| 全局模型定价 | 统一维护每百万 token 的输入/输出/缓存读写价格；网关统计、请求明细、Session 估算与模型路由共用同一份定价 | Gateway 的模型定价，或 `aitoolbox pricing` |
| 模型目录（models.dev） | 独立于应用版本从 `models.dev` 更新全量模型目录；导入 CC Switch / DeepLink / OpenCode 供应商及拉取模型时自动按模型 ID 补齐能力预设 | `设置 → 数据`，或 `aitoolbox catalog` |
| 自定义渠道 | 直接配置 17 种协议的兼容上游：4 种对话（OpenAI Chat/Responses、Anthropic、Gemini）与 13 种非对话（OpenAI/Jina/Gemini embeddings、Jina rerank、Typesafe SystemOne、OpenAI decisions、图像生成/编辑、OpenAI/Seedance 视频、音频 speech/transcriptions/translations；SystemOne 与 Decisions 支持跨协议桥接），支持多 Key 轮换、header/body 覆盖、按协议的端点覆盖（`endpoints`）、按模型的协议收窄（`modelProtocols`）、对话端点自动探测与模型发现/测试，以及用量/余额查询模板与额度快照（`channels:quota:read` / `channels:quota:write`） | 插件中心的自定义渠道，或 `aitoolbox channel` |
| 人设 | 保存可编辑的系统提示词，启用后在网关请求中替换/追加（replace/strict/append/off），可从 GitHub / 本地目录 / agent-purge 导入并推送到各 CLI 的提示词方案 | 插件中心的人设页面，或 `aitoolbox persona` |
| 本地控制 API | 让本机 Agent 通过 `127.0.0.1` + Bearer Token 调用同一套配置能力，写操作默认弹窗授权 | `Settings` → Agent 集成 |
| 前端页面存储 | 查看、修改、删除和清除前端页面 `window.localStorage` 中的纯前端偏好（表格列宽、列显隐、分页条数、筛选与侧栏折叠等）；依赖活跃前端窗口/面板，未打开或 5 秒无应答时返回 `ui_unavailable` | 直接在页面上拖拽/操作（自动保存），或 `aitoolbox ui-storage` |
| Docker / Headless 部署 | 零 GUI 依赖的 `ai-toolbox-server` 容器形态：单容器提供浏览器面板、OpenAI 兼容代理网关、内置 Bun 与 `aitoolbox` CLI，单卷 `/data`；默认单端口 `37123`，可选分端口 | 浏览器访问面板，或 `docker exec ai-toolbox aitoolbox`；见 `references/docker.md` |
| 系统托盘 | 不打开主窗口即可切换常用供应商、模型、提示词、MCP 和 Skills | 托盘菜单 |
| 深链接 | 通过 `aitoolbox://` 导入或分享供应商配置 | 浏览器 / 聊天应用 |

前端页面存储速览（依赖活跃的前端窗口/面板，未打开时返回 503 `ui_unavailable`；写入/清除后用 `get` 核对）：

```bash
aitoolbox ui-storage list --prefix "ai-toolbox:" --keys-only        # 前端偏好键与大小（L0）
aitoolbox ui-storage get "ai-toolbox:gateway-requests:column-widths" --json  # 读取列宽等偏好（L0）
aitoolbox ui-storage set "ai-toolbox:gateway-requests:column-widths" --json-value '{"time":240,"model":180}'  # 用 JSON 值改写（L1；也支持 --value / --value-stdin）
aitoolbox ui-storage delete "ai-toolbox:gateway-requests:column-widths"  # 删除单个键，恢复默认列宽（L1）
aitoolbox ui-storage clear --prefix "ai-toolbox:"                   # 按前缀清除（L2；--all 清空全部）
```

插件扩展命令速览：

```bash
aitoolbox plugin market [--market-id <ID>] [--search <TEXT>] [--kind <KIND>]  # 只读浏览插件市场条目（含官方内置插件；L0）
aitoolbox plugin tools           # Provider 插件导出的工具 + 网关 MCP 端点（/mcp/plugins）；工具中心 `/plugins/tools` 提供同一列表与实时测试
aitoolbox plugin sync-tools-mcp  # 创建/刷新中央 MCP server ai-toolbox-plugins（L1）
aitoolbox plugin actions         # magpie.actions 菜单动作
aitoolbox plugin panels          # magpie.panels 内嵌面板
aitoolbox plugin hooks           # 异步 magpie.hooks 诊断（calls/failures/avgMillis）
aitoolbox plugin tasks list|get|create|set|delete|duplicate|run|stop|action|runs|runs-clear|cron-preview  # 定时任务实例（密钥只走 --secret-env / --secret-stdin / --json-body）
aitoolbox plugin tasks scripts list|get|import|parse|save|export|patch|delete|preview  # .task.js 脚本管理与试跑（preview 的 ctx.http 会真实请求）
aitoolbox plugin tasks notify get|set|test|send  # 多渠道通知配置、单渠道测试与自定义发送（L1；send 支持 --title/--body/--body-stdin/--json-body，--body 与 --body-stdin 互斥）
aitoolbox plugin tasks notify send --title "Deploy" --body "All jobs passed"  # 经桌面通知与启用渠道发送自定义通知（L1，plugin.task_notify.send；也可用 --body-stdin 或 --json-body）
aitoolbox plugin tasks captcha get|set|test  # CF 自动求解全局配置与服务测试（get 为 L0；set 只改 --enabled / --proxy-mode inherit|system|direct|profile（连接求解服务 URL 的连接代理）/ --proxy-profile-id / --json-body；test 支持 --service-id 与 --json-body 草稿）
aitoolbox plugin tasks captcha service add --preset flaresolverr  # 新增求解服务（预设 flaresolverr|custom；密钥只走 --api-key-env / --api-key-stdin / --json-body，L1）
aitoolbox plugin tasks captcha service update <id> --name Primary  # 更新单个服务字段（--clear-api-key 与显式密钥来源互斥；body id 不一致 400，L1）
aitoolbox plugin tasks captcha service delete <id>  # 删除求解服务（L2；全局启用时不能删除最后一个启用服务）
aitoolbox plugin tasks captcha service reorder <id1> <id2>  # 按优先级重排全部服务（必须列出全部服务 id，L1）
aitoolbox plugin page-policy get <pluginId>  # 查看单插件页面外链 CSP 声明与 allow-same-origin 策略（L0）
aitoolbox plugin page-policy set <pluginId> --allow-external-csp true --allow-same-origin false  # 更新页面策略（L1，plugin.page_policy.save；至少传一个开关，无头单端口拒绝开启 allow-same-origin）
aitoolbox plugin reorder <id>... # 设置插件/中间件执行顺序（L1，#1 最先执行）
aitoolbox plugin provider-tags <provider> --tag cn --tag gpt  # 设置渠道标签（--clear 清空，L1）
aitoolbox plugin search list     # 搜索聚合源、缓存与 /mcp/plugins 端点状态（L0）
aitoolbox plugin search config   # 搜索路由/缓存/MCP 预算配置（GET；带修改参数或 --json-body 为 L1）
aitoolbox plugin search query "rust"  # 实时测试 web_search（L0，socket 超时下限 180s）
aitoolbox plugin provider-account-strategy demo --strategy sticky  # 渠道账号策略（L1）
aitoolbox plugin provider-proxy demo --mode system  # 渠道代理（L1；account-proxy 设账号级覆盖）
aitoolbox plugin provider-overrides demo --json-body overrides.json  # 渠道请求头/请求体覆盖（L1；--clear 清空，在 Bun 宿主前生效）
aitoolbox plugin provider-transform-options demo --json-body transform.json  # 渠道请求转换选项（L1；--clear 清空，reasoning 映射同步启用 preserveReasoningEffort）
aitoolbox plugin channel-sort --mode name_asc  # 插件渠道列表排序（L1；page-sort 设页面排序）
aitoolbox plugin api-keys list   # 网关 API 密钥：验证开关、非本机监听、IP 白名单、掩码预览、限流/额度与用量（L0）
aitoolbox plugin api-keys network --allow-remote true --allow-ip 192.0.2.0/24  # 允许局域网访问（需先开启验证，L1）
aitoolbox plugin api-keys create --name limited --rpm 60 --max-concurrent 4 --max-total-cost-usd 10 --max-total-requests 1000  # 创建带限流与总额度的密钥（L1；没有 --rps，update 支持 --clear-rate-limit / --clear-max-total-cost-usd / --clear-max-total-requests）
aitoolbox plugin api-keys limit-status <id>  # 查看单密钥实时限流计数与额度进度（L0，GET /v1/plugins/api-keys/:id/rate-limit）
aitoolbox plugin api-keys reset-rate-limit <id>  # 重置单密钥限流计数（L1，plugin.api_key.reset_rate_limit）
aitoolbox plugin checkin status  # 自动签到编排快照：今日进度、下次执行、计划与补签规则（L0）
aitoolbox plugin checkin plan-upsert --name Morning --start 07:00 --end 07:30 --provider demo=07:10  # 创建/更新签到计划（带 --id 为更新，L1）
aitoolbox plugin checkin runs --range today --outcome failed  # 签到记录（L0；runs-clear 为 L2）
aitoolbox reader list            # 读取器、插件启用状态、运行时与精确目标状态（L0）
aitoolbox reader probe --plugin-id <id> --reader-id <reader> --tool qodercli --source-kind transcript  # 只读探测（L1）
aitoolbox reader runtime-probe node --path <PATH>  # 保存前验证 Node.js 可执行文件（L0）
aitoolbox gateway logs --cli agent:<id>  # 按单个插件 Agent 筛选请求明细
aitoolbox gateway dedupe-diagnose --cli <cliKey> --limit 20  # 原生会话与代理行去重诊断（L0）
```

`magpie.agent` 插件把新 CLI 变成动态 `agent:<id>`：`sessions.roots` 声明可读的 `sqlite` / `dir` 根，`listSessions` / `loadSessionMessages` / `searchSessions` 提供会话浏览，`sessions.usage.enabled = true` + `collectSessionUsage` 把用量导入 Gateway 账本。纯会话用量采集插件可以省略 `config` / `files`（需启用 `sessions.usage` 且至少一条有效 root），或用 `ui.showTab: false` 隐藏占位配置带来的顶部 Tab；这类插件不新增顶部 CLI Tab、不出现在「添加到 CLI」和系统托盘，但仍参与 Gateway 统计、请求明细筛选与 `SourceReader` 桥接。Gateway 统计、请求明细和 `gateway logs` 按每个插件 CLI 独立展示与筛选；卸载插件保留历史用量。日志加密或专有格式时，声明 `aiToolbox.readers` 并在 `supports[].tools` 中精确列出 `agent:<id>` 目标，启用该插件后 `host.listFiles` / `host.listFilesPage` / `host.readFileText` / `host.readFileSlice` 会透明转到生效的 reader。`collectSessionUsage` 分页整轮复用同一个 `rquickjs` 运行时与 Reader worker，单页同步预算 15 秒、整轮 60 秒（重建预扫描 300 秒），任何截断都保持账本 `pending` 不推进水位。完整清单、宿主原语、字段表与最小可运行示例见 `references/plugins.md` §7 与 §7.5。

模型路由与自定义渠道速览：

```bash
aitoolbox route list            # 公开模型 id → 渠道 target
aitoolbox route set-when <id> --target <targetId> --cond prompt_tokens:lt:4000 --cond request_header.User-Agent:contains:claude
aitoolbox route settings        # 全局负载均衡/粘性策略（GET）
aitoolbox channel list          # 自定义渠道（Key 只显示掩码与计数）
aitoolbox channel fetch-models <id>  # 用已存凭据拉取上游模型（L0）
aitoolbox channel detect-endpoints <id> [--model <id>]  # 探测 4 种对话协议是否可用（L0）
aitoolbox channel update <id> --tag cn --tag gpt  # 设置渠道标签（--clear-tags 清空，L1）
aitoolbox channel update <id> --endpoint seedance-video@https://ark.example.com/api/v3=/contents/generations/tasks  # 整体替换端点覆盖（--endpoint 可重复，--clear-endpoints 清空，L1）
aitoolbox channel usage-templates  # 内置用量查询模板（L0）
aitoolbox channel quotas        # 本机缓存的额度快照（L0）
aitoolbox channel detect-usage <id>  # 探测适合的用量模板（L0，只用已存凭据）
aitoolbox channel refresh-usage <id> [--key-ref <ref>]  # 刷新额度快照缓存（L0，只用已存凭据）
aitoolbox channel usage-config <id> --json-body config.json  # 更新用量查询配置（L1）
```

条件路由用 `targets[].when` 表达：`--cond <field>:<op>:<value>` 可重复（`--logic and|or` 组合），`--clear` 清空，`--json-body` 提交完整 `when`。敏感请求头条件（如 `request_header.Authorization`）在响应中脱敏为 `***`，不能回写。删除路由/渠道是 L2；`channel create/update` 的 Key 只能通过 `--api-key-env`、`--api-key-stdin` 或 `--json-body` 传入。端点覆盖（`endpoints`）可用 `--endpoint <protocol>[@<baseUrl>][=<path>]`（可重复，`--clear-endpoints` 清空）或 `--json-body` 提交，模型协议规则（`modelProtocols`）通过 `--json-body` 提交；覆盖协议可使用全部 17 种协议，更新时是整体替换、省略保留原值；`channel detect-endpoints` 只读探测 4 种对话协议，不写配置也不触发授权。

全局模型定价速览（`model_pricing` 是全系统唯一价格事实源；模型路由 `modelCard` 不存价格副本）：

```bash
aitoolbox pricing list [--query <text>]  # 全局价格表（L0）
aitoolbox pricing resolve <modelId>      # 命中行与 exact/fallback（L0）
aitoolbox pricing set --model-id <modelId> --input <USD> --output <USD>  # 新增/修改（L1）
aitoolbox pricing delete <modelId>       # 删除一行（L2）
aitoolbox pricing sync                   # 增量补齐官方价格，不覆盖已有行（L1）
```

模型目录速览（与全局模型定价解耦）：

```bash
aitoolbox catalog status                 # 当前 models.dev 目录来源/时间/规模（L0）
aitoolbox catalog sync                   # 同步最新 models.dev 目录并热刷新预设索引（L1）
```

MCP 速览（`server_config` 里的 env / headers 等 secret 只走 `--json-body`，不要放进 argv）：

```bash
aitoolbox mcp list                                # Server 列表（secret 显示为 ***，L0）
aitoolbox mcp get <id>                            # 单个 Server 详情与 sync 状态（L0）
aitoolbox mcp tools                               # 支持 MCP 的工具（L0）
aitoolbox mcp scan                                # 扫描可导入的 MCP Server（L0）
aitoolbox mcp create --name demo --type stdio --command npx --arg -y --arg pkg --tool codex  # 简单 stdio（L1）
aitoolbox mcp create --json-body server.json      # env / headers / secret 走 JSON（flags 覆盖同名字段）
aitoolbox mcp update <id> --json-body patch.json  # *** 或省略的 secret 保留原值（L1）
aitoolbox mcp enable-tool <id> --tool codex       # 绑定工具（L1，disable-tool 解除绑定）
aitoolbox mcp enable <id> --restore-previous      # 重新启用并恢复禁用前的工具绑定（L1）
aitoolbox mcp disable <id>                        # 从所有工具移除（L1）
aitoolbox mcp sync --tool codex                   # 同步到指定工具或全部（L1；失败退出码 5 mcp_sync_failed）
aitoolbox mcp import --tool codex --target-tool claude_code  # 从工具配置导入（L1）
aitoolbox mcp delete <id>                         # 删除 MCP Server（L2）
```

安装插件时返回的 `contributions.unsupportedFeatures` 会列出本版本尚未消费的能力：目前只有 `replaces`，以及**无法解析为合法 launcher / rule pack 的非空** `privacyModels`、`privacyRules` 声明。合法的 `magpie.privacyModels` launcher、`magpie.privacyRules` 规则包（在数据脱敏设置中按分类开关控制，规则包插件归为 `PluginKind::Extension` 且安装不启动 Bun）与 `magpie.agent` 已消费；只声明合法 `magpie.privacyModels` launcher（无 provider / middleware / hooks / agent 入口）的包归类为扩展插件（`PluginKind::Extension`），安装不启动 Bun。这是明确提示，不是静默失效。市场 listing 的 `kind` 中 `privacy` 归为扩展、`tools` 归为 Provider。扩展插件的网关首页组件 `aiToolbox.gatewayWidgets[]` 已接入（记录在 `contributions.hasGatewayWidgets`），供网关首页自定义画布展示。开发细节见 `references/plugins.md`。

## 3. 常用操作

### 3.1 新增或切换供应商

1. 打开目标 CLI 的 Tab，例如 `Claude Code`、`Codex`、`OpenCode`。
2. 点击「添加供应商」，填写名称、Base URL、API Key 和模型。
3. 保存后在供应商卡片上点击「启用 / 应用」，AI Toolbox 会按该 CLI 的原生配置格式写入，并保留未知字段。
4. 需要跨工具复用时，用供应商卡片的分享/深链接功能，而不是手工复制多份配置。

用 `aitoolbox` 时：

```bash
aitoolbox provider create --cli codex --name "Demo" --base-url https://api.example.com/v1 --model demo-model --api-key-env DEMO_KEY
aitoolbox provider apply --cli codex --id <providerId>
aitoolbox provider test --cli codex --id <providerId>
```

注意：

- 每个 CLI 的配置路径和文件格式不同，不要用同一段 JSON/TOML 到处粘贴。
- 配置根目录可在对应 Tab 的根目录设置中修改；保存后依赖该路径的 Skills/MCP 目标也会跟着重算。
- 官方账号与自定义供应商是两条链路：官方账号负责 OAuth/额度，自定义供应商负责 Base URL/API Key。
- Codex 自定义供应商可用 `provider create` / `provider update --model-discovery true|false` 开关按供应商的上游模型自动发现（直连与单站点网关生效，聚合模式仍用静态模型目录；官方订阅、其他 CLI 或非布尔值会在授权前被 400 拒绝，缺省即关闭）。
- GET 返回里的 `***` 是凭据掩码。PATCH 不传 `apiKey` 时会保留原 Key；把掩码原样回传也不会覆盖真实值。

### 3.2 开启 Gateway 接管与跨协议转换

1. 打开 `Gateway` Tab，确认监听端口（默认 `37123`）和启动状态。
2. 在「接管 / 应用」区域选择要接管的 CLI。接管后，该 CLI 的请求会先进入本机网关。
3. 在供应商上配置目标协议。网关的聊天转换器支持四类协议的互转：
   - Anthropic Messages：`/v1/messages`
   - OpenAI Chat Completions：`/v1/chat/completions`
   - OpenAI Responses：`/v1/responses`
   - Gemini Native：`/v1beta/...`（非生成类 `:embedContent` / `:batchEmbedContents` 归入非对话嵌入路由）
4. 外部客户端也可以直接调用网关，不需要经过 CLI 接管。除对话协议外，`/plugin/<id>/...`、`/plugin/model-router/...` 与 Magpie 根路径还提供非对话能力路由（embeddings、rerank、systemone、decisions、图像生成/编辑、音视频生成与视频任务查询/删除）；它们走独立的非对话管线，同时服务自定义渠道（能力协议端点、SystemOne↔Decisions 桥接、OpenAI↔Seedance 视频适配）与插件渠道（能力判定优先看模型 `serves: "embedding" | "rerank"`，其次 `capabilities.output` / 模型名推断，再结合 `decides` 与 provider `decide` 元数据；`@ai-sdk/google` 非 imagen 图像模型走 Gemini `generateContent` 生图/改图，视频任务按创建账号固定；声明 `localFolder: true` 的插件渠道仅允许本机直连，非直连由网关返回 403 `local_folder_only`，模型路由跳过该 target 不冷却），不进入聊天转换器。详见 `references/plugins.md` §2.4 与 `references/control-cli.md` §2.9。
5. 请求日志和用量统计在 `Gateway` 的统计/明细页查看；后台事件只静默刷新数据。

客户端连接网关时，Base URL 通常填写：

```text
http://127.0.0.1:37123
```

Anthropic 风格客户端使用 `http://127.0.0.1:37123/v1/messages`；OpenAI 风格客户端使用 `/v1` 或 `/v1/chat/completions`；Gemini 风格客户端使用 `/v1beta`。

用 `aitoolbox` 时：`aitoolbox gateway status`、`aitoolbox gateway clis --json`、`aitoolbox gateway engage --cli codex --mode failover`、`aitoolbox gateway switch --cli codex --provider <id>`、`aitoolbox gateway logs --only-failed`。`gateway clis` 的 `mode`/`primaryProviderId`/`aggregate` 是当前接管的事实源；切换主 Provider 用 `switch`，不会丢 aggregate 配置。`stop` 前必须先 `restore` 所有被接管的 CLI。外部客户端直接调用 `/plugin/<provider>` 时，如果用户在「插件 → API 密钥」打开了验证，就必须带 `Authorization: Bearer sk-atb-...`（也接受 `x-api-key` / `api-key` 或 Gemini 风格 `?key=`）；密钥限定渠道时只能访问允许的渠道，停用的密钥一律 401。

页面型 Provider 插件还会通过 Magpie 兼容根路由访问网关：`GET/HEAD /v1/models` 聚合插件渠道与自定义渠道（条目 id 为 `<provider>/<model>`），三种推理路径要求请求体 `model` 使用同一复合格式，并在响应里回显 `X-Magpie-Provider` 与 `X-Magpie-Model`；`/v1/magpie/quotas` 与 `/v1/magpie/route?session=` 提供只读的账号列表与最近路由查询。这些路由同样受插件 API 密钥与来源 IP 白名单保护；开启验证后回环调用也必须带密钥，只有 Bun 宿主托管的 `page.service` 可用内部令牌 `X-AI-Toolbox-Host-Token` 免配置访问（显式用户密钥仍按渠道白名单校验）。原生 CLI 接管渠道不参与；只读端点不写入请求日志/统计，只有根推理会按正常 Gateway 请求计费（`route_name = "magpie"`）。

### 3.3 官方账号切换与额度查看

- 官方账号在对应 CLI Tab 的官方账号区域管理，可登录、刷新、切换、删除。
- 额度查询是只读操作，不会替你刷新令牌或自动换号。
- 不同 CLI 的额度窗口不同（5 小时、周、月等）；页面展示的是供应商实际返回的结果，失败时保持未知，不伪造余额。
- 切换账号后，已经启动的会话可能需要重启才能读取新凭据。

### 3.4 Skills 中央仓库与 Universal 同步

- Skills 的事实源是「中央仓库」，不是某个工具的运行时目录。默认在应用数据目录下的 `skills/`，可在 `Skills` 设置里修改。
- Universal（`shared_agents`）对应 `~/.agents/skills`，是 agentskills.io 风格的跨工具公共目录；Cline、Warp、Kimi 等工具也会读取它。
- 安装 Skill 后，在卡片底部的工具图标处点击即可同步或取消同步；`+` 菜单可添加更多工具。
- 同步模式由 AI Toolbox 自动选择：优先符号链接，Windows 无权限时退回目录接合点，Cursor / Antigravity CLI / Antigravity Global 等不支持链接的工具强制复制。
- 复制模式的目标不会自动跟随中央仓库更新。中央仓库内容更新后，需要让 AI Toolbox 重新同步该工具（更新链路会自动重拷已启用工具）。
- 自动发现每 60 秒扫描一次配置的来源目录，只把「本轮新纳管」的 Skill 分发到目标工具；不会把用户手动取消的工具绑定重新加回来。
- 分组、备注、标签是 AI Toolbox 内部元数据，不写入 `SKILL.md`，也不触发工具同步。
- 内置技能 `ai-toolbox` 随应用发布，不可删除、不可编辑，但可以自由取消 Universal 或任意工具的同步。
- Docker / Headless 构建或设置了 `AI_TOOLBOX_DATA_DIR` 的隔离数据目录不会自动把内置 Skill 写入宿主机 `~/.agents/skills`，它只落在数据目录内的 Skills 中央仓库（容器默认 `/data/skills/ai-toolbox`）；需要时可手动勾选同步目标或作为 SSH 同步源。
- 用 `aitoolbox` 查看与更新单个 Skill：

```bash
aitoolbox skills list --json
aitoolbox skills update <id> --json
```

- 部分失败排查：`skills update` 退出码 5 且 `--json` 的 `error.code` 为 `skill_sync_failed` 时，中央仓库内容已经刷新；`error.message` 列出失败的工具与原因，`error.details.targets[]` 给出每个目标的 `mode` / `status` / `target_path` / `error`。修复对应工具目录或权限后重跑同一条命令即可——即使 `content_changed=false`，之前 `status="error"` 的目标也会被重试并在成功后清除错误；`status="skipped"`（如工具未安装）不是失败。

### 3.5 MCP 管理

- 在 `MCP` Tab 添加 Server，可选择传输方式（stdio / HTTP / SSE）和启动命令或 URL。
- 保存后按工具同步；各工具的 MCP 配置文件和字段名不同，AI Toolbox 负责转换。
- 导入/导出和分组只作用于管理元数据，不会删除工具目录里的外部 MCP 配置。

### 3.6 WSL / SSH 同步

- WSL 同步由 `skills-changed` 等事件触发，把中央仓库内容同步到 WSL 侧的 `~/.ai-toolbox/skills`，再按工具策略维护副本或链接。
- SSH 同步是独立链路，不走文件映射；它把配置、MCP 和 Skills 同步到远端统一目录。
- 对于已经在 WSL 内直接运行的 CLI（WSL Direct），不要再用 Windows 侧路径重复写入其 Skills 目录。
- 远端目标清理失败时，AI Toolbox 会保留中央条目并记录 warning，下次同步重试。

### 3.7 备份与恢复

- 备份入口在 `Settings` → 备份；支持本地目录、WebDAV、GitHub/Gitee 私有仓库。
- 可以选择备份项、排除敏感文件，并设置加密口令。桌面端加密口令保存在系统凭据库，不写进备份文件；Docker / Headless 等无系统钥匙串环境改用 AES-256-GCM 加密文件 `/data/plugins/keys/credentials.enc`，请连同主密钥（`AI_TOOLBOX_MASTER_KEY` 或 `/data/plugins/keys/master.key`）一起安全保存，否则加密备份无法解密。
- Docker / Headless 环境没有原生保存对话框，导出与本地备份通过服务端暂存目录 `/data/tmp/exports` 与浏览器下载完成（`/_rpc/download` 只开放白名单子目录，会拒绝 `plugins/keys/`、`ai-toolbox.db`、`credentials.enc` 等敏感文件）。
- 备份是「配置与元数据」备份，不是所有工具运行时目录的完整镜像。
- 恢复后建议重启应用，让托盘、WSL/SSH 和网关重新读取配置。
- 跨机器恢复时，路径会尽量按 `~/...`、`%APPDATA%/...` 这类可迁移形式解析；旧机器的绝对用户路径不保证可用。

### 3.8 本地控制面与 `aitoolbox`

- 默认开启，只监听 `127.0.0.1:0`（随机端口），令牌写入私有 `control.json`；设置页只显示状态、策略和安装入口，**永远不显示 token**。
- 默认「每次都询问」：写操作会在桌面弹窗等待用户确认；`approvalTimeoutSecs` 默认 60 秒（可设 15–300），CLI 的 `--timeout` 要大于它。
- 安装：设置页「Agent 集成 → aitoolbox 命令行 → 安装到 PATH」，或直接运行仓库构建出的 `aitoolbox`。安装后重开终端；`command not found` 通常是 PATH 未刷新，`unknown subcommand` 通常是旧二进制，重新安装即可。安装过一次后，桌面端升级会在启动时自动把已安装的 `aitoolbox` 同步为新版本，不需要每次升级后重新安装。
- Docker / Headless 部署中，镜像已内置 `/usr/local/bin/aitoolbox`；Control API 只监听容器内 `127.0.0.1`，在容器内执行 `docker exec ai-toolbox aitoolbox status --json` 等命令。审批策略由 `AI_TOOLBOX_CONTROL_API_MODE` 控制：默认 `read_only` 仅允许只读，`web_approve` 在面板弹出审批，`auto_approve` 自动通过所有写操作（仅限可信环境）。
- 常用命令与退出码见 §1 和 `references/control-cli.md`，这里不再重复。

### 3.9 本机没有 `aitoolbox` 命令时

`command not found` 只说明命令不在 PATH 中，不代表控制面没启动，也不要先让用户重装应用。按以下顺序处理：

1. **先按常见落点直接用绝对路径调用**（不修改 PATH）：
   - Windows：`%LOCALAPPDATA%\AI Toolbox\bin\aitoolbox.exe`；或桌面端可执行文件同目录的 `aitoolbox.exe`。
   - macOS：`~/.local/bin/aitoolbox`；或 `/Applications/AI Toolbox.app/Contents/MacOS/aitoolbox`。
   - Linux：`~/.local/bin/aitoolbox`；或 `/usr/bin/aitoolbox`。
   - Docker / Headless 容器：镜像内为 `/usr/local/bin/aitoolbox`，通常在宿主机用 `docker exec ai-toolbox aitoolbox status --json` 调用；发现文件位于 `/data/home/.ai-toolbox/control.json`，宿主机 CLI 不能直接访问容器回环控制面。
   - 本地开发仓：`cli/target/release/aitoolbox`、`cli/target/debug/aitoolbox`（Windows 带 `.exe`）。

   找到后先用 `<绝对路径> status --json` 验证，后续命令沿用同一路径。
2. **只是 PATH 未刷新时**：请用户在桌面端「设置 → Agent 集成（本地控制）」点一次「安装 aitoolbox 到 PATH」，然后重开终端。安装成功后，以后升级桌面端会自动同步更新已安装的 `aitoolbox`，无需重复安装。
3. **本机确实找不到任何 `aitoolbox` 二进制时**，才使用受限降级：仅在内存中读取发现文件（默认 `~/.ai-toolbox/control.json`，可用 `AI_TOOLBOX_CONTROL_FILE` 覆盖）中的 `url` 与 `token`；发现文件没有独立的 `port` 字段，端口从 `url`（`http://127.0.0.1:<port>`）解析。然后直接请求 `http://127.0.0.1:<port>/v1/...`，带上 `Authorization: Bearer <token>`。
   - **严禁打印、回显、写日志或提交 token 明文**，也不要把 token 放进 URL、argv、环境变量示例或脚本；用一次性脚本从文件读取并只发送请求头。
   - 不要带 `Origin` 请求头（会被 403），`Host` 必须是 `127.0.0.1:<port>` 或 `localhost:<port>`。
   - 该方式只用于临时排障，长期使用仍应安装 `aitoolbox`。

### 3.10 数据脱敏：操作与排查

数据脱敏在 **Gateway → 设置 → 数据脱敏** 中启用。它只处理经过本机网关的请求，不修改 CLI 原始配置或上游已保存的历史。

**配置项**
- 总开关：关闭时 `begin` 直接返回，不解析正文、不跑规则/模型、不生成占位符、不发通知；`provider skip` 与 `route_to` 也不会生效。
- 内置规则：凭据/私钥/密码/连接串/邮箱/IP 与 12 类个人信息；个人信息规则默认关闭，需要逐项开启。
- 自定义规则：`literal` 精确文本、`regex` Rust 正则、`prefix` 前缀 + 至少 8 个 `A-Za-z0-9_-` 字符（可出现在文本任意位置，前缀本身 3–64 字符）。优先级高的先匹配，重叠只替换一次。
- 类别动作：`mask` 替换为确定性占位符 `__AITB_PRIV_<16 hex>__`；`warn` 保留原文但记录命中；`block` 在请求发往任何 Provider 前拒绝。`block` 优先于 `warn`/`mask`。
- 脱敏词：普通词、任意大小写、整词三种模式；与自定义规则共用命中列表。
- 白名单：精确值、trim 后 ASCII 小写比较，按子串保护；当前**不支持通配符**。
- `keep_key_shape`：只对 `API_KEY` 生效，保留 `sk-`、`ghp_` 等可识别前缀，后半段仍是占位符。
- 本地模型：内置 AstrLink Guard 或插件提供的 `pf-serve` 模型；`minScore` 默认 0.8，下限 0.5。请求详情会记录 `model_used` / `model_failed`。
- 命中提醒：开启后每个发生 mask 的请求最多弹一条系统通知，只含数量/类别，不含 preview、规则 id 或原值；它不是可查询的历史。
- Provider 级“不脱敏”：该 Provider 收到原文，请求详情不保存 body/headers；`block` 仍然优先。
- `route_to`：只有预扫描确认会 mask、且目标模型的所有候选 Provider 都“不脱敏”时才按原文转发；首版仅标准 HTTP，不改写 WS/Agent/插件路由。

**查看命中与排查**
1. **请求详情（首选）**：Gateway →「请求记录」→ 点开请求 →「数据脱敏」。可看到 `matched_values`、`restored_values`、`rules`、`hits[]`（kind、action、by、rule_id、preview、original_len、placeholder）。个人信息/词表 preview 只保留第 1 个字符；密钥类只在长度 ≥16 时保留最多 4 个非随机前缀字符，**永不保留尾部**。
2. **原值对照**：只有点击「显示原值」才调用 `proxy_gateway_reveal_privacy_values(trace_id)`。原值只存在内存：30 分钟、最多 256 个请求、总量 4 MiB、单值 64 KiB；应用/网关重启或超时后显示“原值已过期或不可用”。它不写 JSONL、SQLite、应用日志或导出文件。
3. **JSONL 明细**：请求日志开启时，每条请求追加到 `<data-dir>/proxy-gateway/request-logs/YYYY-MM-DD.jsonl`；Windows 默认 `<data-dir>` 是 `%APPDATA%\com.ai-toolbox`。用 `rg '"trace_id":"<id>"'` 或 `jq -c 'select(.detail.summary.trace_id=="<id>") | .detail.privacy'` 查看。`request_log_enabled` 默认开启；`store_request_body`/`store_headers` 默认关闭，只影响正文/头，隐私命中元数据仍会写入。
4. **没有记录**：确认请求日志未关闭；请求是否走了 provider skip / `route_to`（这两类不存 body/headers，只显示 `provider_skipped` / `route_to`）；是否被 `block`（请求没有发往上游，详情标失败）；是否是 GET/HEAD 空 body 等不参与脱敏的请求。
5. **没有命中**：检查规则是否启用、动作是否为 `warn`/`block`、值是否被白名单保护、字段/协议是否参与扫描；模型请求看 `model_failed`（`unavailable`=模型不可用/未下载，`load`=加载失败，`inference`=推理或崩溃，`timeout`=2 秒预算超时，`truncated`=文本过大）。插件模型还要检查插件启用、权重路径、launcher 和 `aitoolbox plugin logs`。
6. **模型失败的当前边界**：模型启用后，模型失败（`unavailable` / `load` / `inference` / `timeout` / `truncated`）会**阻断实时请求**，返回 400 `privacy_request_blocked`，message 为 `privacy_model_failed: <code>`；不会降级到规则结果继续发送。预览与日志副本仍只跑规则。显式 `skip_privacy` 的 provider 是 unmasked 路由，不运行模型，因此模型失败不阻断它，但 `block` 仍优先。如果模型保护是硬要求，先确认模型状态为 ready 且插件权重可读；否则关闭模型，或接受未就绪期间的请求阻断。
7. **CLI 排查**：`aitoolbox privacy settings --json` 是 L0，返回的 `words`/规则是配置原文，不会遮罩，禁止写日志或发外部；`--json-body` 写操作是 L1，`read_only` 返回 403/退出码 4，审批拒绝/超时也是退出码 4。错误码以 `privacy_` 开头通常是配置校验失败（如非法正则、规则 id 重复、prefix 长度越界）。
8. **安全提醒**：`aitoolbox settings` 的 GET 会遮罩 WebDAV/S3 凭据与 URL userinfo；不要拿 GET 结果直接回写。隐私 GET 刻意不脱敏，因为它是用户自己的脱敏配置。
9. **下一轮报 `privacy_history_missing` / `privacy_history_scope_mismatch`**：确认上一轮与当前轮是否同一 Provider、同一会话，且未超过 30 分钟/2,048 条限制。provider skip 与生效的 `route_to` 在标准 HTTP（含 SSE）成功响应中会按实际 Provider 登记 response ID；WebSocket 的 skip/route_to 暂不登记，换 Provider 或换会话也会按既有规则拒绝。

### 3.11 插件定时任务

入口：插件中心 → 定时任务（`/plugins/tasks`）。页内用「任务实例 / 任务脚本」双视图切换：

- **任务实例**：按来源筛选（`script` 脚本任务 / `manifest` 插件清单 / `dynamic` 插件动态），可启用/停用、改排期与超时、填写声明式表单、立即运行、查看运行记录、配置通知渠道。`manifest` 任务由插件 `package.json` 同步，名称/说明/runner/entry/tabId/timeoutSecs/domains 随清单刷新，用户改过的启用状态、排期、表单值、密钥与运行历史保留；所有实例（包括某清单任务的最后 1 条）都可删除，删除最后 1 条会在 `PluginSettings.dismissedManifestTasks` 记录 dismissal，使后续清单同步保持该模板为 0 条而不是重新创建，手动从模板新建实例或卸载插件会清除 dismissal。
- **任务脚本**：新建/编辑 `.task.js` 单文件脚本，支持「可视化界面 ↔ 脚本代码」双向同步、导入/导出 `.task.js` 与沙箱试跑。试跑不落库、不真实外发通知；新建时可勾选「保存后同步创建一条默认定时任务」。

三种来源：

- `script`：先在「任务脚本」创建 `.task.js`，再创建实例引用它。编辑脚本正文或字段会在下一次运行时生效，但**不会**自动覆盖已有实例的启用状态、排期、表单值或密钥；删除脚本会级联删除由它创建的实例及其运行记录、任务存储。
- `manifest`：`package.json` 的 `aiToolbox.tasks[]`，安装/`plugin reload` 时幂等同步；清单里删掉的任务会连同运行记录与任务存储一起删除，`dynamic` 任务不受影响。
- `dynamic`：插件页面通过 `window.aiToolbox.tasks.register` 创建，只有这类任务可以 `unregister`；`manifest` 任务会提示由 `package.json` 管理，`script` 任务会提示不是动态任务。

- **CLI / Agent 操作**：`aitoolbox plugin tasks` 覆盖任务实例、`.task.js` 脚本与通知渠道的完整管理，命令树与参数见 `references/control-cli.md` §2.2；密钥只走 `--secret-env` / `--secret-stdin` / `--json-body`。真 IANA 时区、失败重试与宿主级失败告警、脚本预览的 `sourceTaskId` 密钥复用与 `ctx.http` 真实请求、企业微信/钉钉纯文本格式等细节见 `references/plugins.md` §8.8。
- **原生 PoW 求解**：沙箱任务脚本可用同步 `ctx.crypto.solvePow(prefix, difficulty, options?)`（`difficulty` 0–256，MSB 优先）在 Rust 侧搜索 `nonce`，使 `SHA-256(prefix + nonce [+ suffix])` 的前 `difficulty` 个 bit 全为 0，返回 `{ nonce, attempts, hash }`。`options` 可选：`algorithm`（仅 `"sha256"`，也接受 `"sha-256"`，大小写不敏感）、`nonceFormat`（`"hex8"` 默认 8 位零填充小写十六进制、`"decimal"` 十进制、`"hex"` 不定长小写十六进制）、`suffix`（拼接在 nonce 之后的字符串）与 `maxAttempts`（默认 50000000，支持 0 到 JS `Number.MAX_SAFE_INTEGER`（2^53-1）的非负整数，超出报错；`0` 表示不限次数，仅受任务 `timeoutSecs` 与停止信号 `abort` 兜底；`hex8` 仍受 32 位 nonce 空间约束）；任务停止/超时中断、尝试次数耗尽或参数非法时抛错。
- **内置任务插件 `builtin:newapi-checkin`**：内置的「New API 登录保活与签到」沙箱任务插件，覆盖 New API / Veloera / AnyRouter / WONG 多协议「先查后签」、账号密码 / TOTP 2FA / RSA-OAEP / 访问令牌 / Cookie 登录与退出重登兜底，并接入原生 PoW 与 CF 自动求解（Turnstile / `cf_clearance`）：支持 `pow_mode` 的 `replace` / `fallback` / `supplement`、中文/英文 PoW 错误重试与 401 自动重登，可通过 `challengeMode`、`cfClearanceMode`、`turnstileSiteKey`、`powChallengePath`、`powCustomConfig` 高级策略覆盖自动挑战行为。字段与协议细节见 `references/plugins.md` §8.8.11。

安全提醒：`ctx.form` 里的 `password` / `secret` 字段是解密后的明文，**不要把 secret 字段写进 `ctx.log` / `console` / 返回的 `message` 或 `status`**——运行记录的 `output` 与消息会持久化到磁盘。`ctx.log` 会做通用凭据脱敏，但不能替代你自己避免打印自定义 secret。完整字段、`ctx` API、返回值与示例见 `references/plugins.md` §8.8。

### 3.12 Docker / Headless 部署与容器内操作

Docker / Headless 形态使用零 GUI 依赖的 `ai-toolbox-server`（基于 `debian:13-slim`，`tini` 作 PID 1，`nonroot` 65532:65532，内置固定版本 Bun `1.4.2`、Node.js `24.24.0`（`node` / `npm` / `npx`，镜像源 `node:24.24.0-trixie-slim`）、系统 Python 3（含 `venv`，提供 `/usr/local/bin/python` 软链）、`uv` / `uvx 0.13.7`（`ghcr.io/astral-sh/uv:0.13.7`）、`git` / `openssh-client` 与 `aitoolbox` CLI，单卷 `/data`）。完整说明、环境变量对照表、安全边界与排障见 `references/docker.md`。

- 快速启动：`mkdir -p data && sudo chown -R 65532:65532 data` → `cp .env.example .env` → `docker compose up -d --build`。默认单端口 `37123` 同时服务面板与网关（面板静态资源挂在 `/web/`，访问 `/` 或 `/web` 会 `302` 跳转到 `/web/`；面板内部把网关路径反向代理到只监听 `127.0.0.1` 的内部端口，热重启网关不掉面板）；设置 `AI_TOOLBOX_PANEL_PORT=37124` 可启用分端口，公网只暴露网关端口。插件页面独立入口（可选）：设置 `AI_TOOLBOX_PLUGIN_PORT`（必须与网关/面板端口不同）或与 `AI_TOOLBOX_PUBLIC_URL` 异源的 `AI_TOOLBOX_PLUGIN_ORIGIN` 后，`/_plugin/*` 由独立监听器提供（只挂载 `/_plugin/*`，不暴露 `/_rpc`、`/api/panel`、静态面板或网关路由）；无头模式下只有此时才能逐插件启用 `allow-same-origin`（单端口同源下前后端双重拒绝），详见 `references/docker.md` §2.4 / §4.7。面板「设置 → 安全设置」提供独立安全菜单（「管理员账号与安全」与「面板与访问安全」：全局 IP 白名单、管理面板安全入口、IP 黑名单与防爆破），应急变量 `AI_TOOLBOX_IP_WHITELIST_DISABLE` / `AI_TOOLBOX_PANEL_ENTRY_DISABLE` / `AI_TOOLBOX_IP_BAN_DISABLE`（其中 `AI_TOOLBOX_IP_WHITELIST_DISABLE` 会清空并持久化网关 `api_key_allowed_ips`）语义见 `references/docker.md` §4.5–§4.6。
- 首次管理员：默认在面板登录页注册（`POST /api/panel/setup` 只能成功一次）；也可用 `AI_TOOLBOX_ADMIN_USER` + `AI_TOOLBOX_ADMIN_PASSWORD`（≥8 位）或合法 bcrypt 哈希 `AI_TOOLBOX_ADMIN_PASSWORD_HASH` 首次播种，仅在库中无 `panel_admin` 记录时生效，之后以数据库为准；初始化完成前不要把面板暴露公网。
- Server Fail-Closed：`AI_TOOLBOX_ALLOW_NO_KEY` 默认 `0`，非回环来源的受保护网关/MCP 请求必须携带有效且已启用的 `sk-atb-...` Key（在面板创建并启用第一把 Key 即可放行）；`/mcp/plugins` 只允许不带渠道限制的全局 Key，渠道受限 Key 返回 `403 api_key_channel_forbidden`。
- 反向代理必须配置 `AI_TOOLBOX_TRUSTED_PROXIES`（填写反代对端的具体 IP/CIDR），否则所有请求看起来都来自反代地址，容易触发按 IP 的 5 次失败锁定（5 分钟）；默认 Cookie 会话使用单 Cookie 双段轮换，宽限外重放会吊销整条会话链，重启容器后需重新登录。
- 容器内操作：`docker exec ai-toolbox aitoolbox status --json`；Control API 只监听容器内 `127.0.0.1`，发现文件位于 `/data/home/.ai-toolbox/control.json`；`AI_TOOLBOX_CONTROL_API_MODE` 默认 `read_only`，可选 `web_approve` / `auto_approve`。
- 与桌面端差异：默认隐藏 16 个本机 CLI Tab 与 WSL（可在「设置 → 通用设置 → 模块显示」手动开启 CLI Tab 作为配置库与 SSH 同步源）；无系统钥匙串时使用 AES-256-GCM 加密文件凭据 `/data/plugins/keys/credentials.enc`（生产推荐外置 `AI_TOOLBOX_MASTER_KEY`）；内置 Skill 在容器/隔离目录不写宿主机 `~/.agents/skills`；远程 OAuth 用「远程 OAuth 回调助手」提交 `http://localhost:<port>/...` 回调 URL 完成登录；导出与本地备份通过浏览器下载完成（`/_rpc/download` 严格白名单保护 `master.key` / `ai-toolbox.db`）；容器内无桌面自更新，升级需拉取新镜像重建容器。
- 优雅停机：`SIGTERM` 55 秒预算（排空 HTTP → 停网关 → 停插件/Bun 宿主 → 清理临时文件与发现文件 → SQLite WAL checkpoint），Compose 需保留 `stop_grace_period: 65s`；健康检查 `ai-toolbox-server healthcheck` 校验 `/health` 返回 HTTP 200 且 `gatewayRunning != false`。

### 3.13 Linux / Arch Linux 安装：将 `.deb` 转化为 Arch `.pkg.tar.zst`（Issue #197）

Arch Linux 上可用 `debtap` 把发布页提供的 `.deb` 转换为 Arch 可安装包。以下用 `<version>` 表示目标版本号，并以 `0.9.2` 为例：

1. 安装 `debtap`：

   ```bash
   paru -S debtap
   ```

2. 转换 `.deb`（前面的 Packager / License 提示一路回车使用默认值即可）：

   ```bash
   debtap -U AI.Toolbox_<version>_amd64.deb
   ```

   以 `0.9.2` 为例：

   ```bash
   debtap -U AI.Toolbox_0.9.2_amd64.deb
   ```

3. **关键步骤**：当提示是否编辑 `.PKGINFO` 和 `.INSTALL` 时，选择编辑器打开 `.PKGINFO`，**将依赖中的 `gtk` 删除，保留 `gtk3`**，保存并退出；`.INSTALL` 保持默认即可。
4. 安装生成的包：

   ```bash
   sudo pacman -U ai-toolbox-<version>-1-x86_64.pkg.tar.zst
   ```

   `0.9.2` 对应 `sudo pacman -U ai-toolbox-0.9.2-1-x86_64.pkg.tar.zst`。若 `debtap` 输出的文件名与示例略有差异，以终端提示的实际文件名为准。

### 3.14 插件工具中心（`/plugins/tools`）

入口：插件中心 → 工具中心（侧栏 `Wrench` 图标，徽标 = 搜索源数 + 插件 MCP 工具数）。含两个声明式标签页，后续工具类型（识图 / 生图 / 语音 / 文档等）在 `PLUGIN_TOOL_TABS` 注册扩展：

- **网络搜索**（`/plugins/tools/search`）：列出来自已启用插件的 `hooks.search` 源（`<pluginId>:<searchId>`），展示搜索/读页能力（纯读页源如内置 SearchX 的 GitHub 抓取 `searches: false`，不参与 `web_search`；声明 `key: false` 的源无需 API Key，来源行显示「无需密钥」徽标）、参与模式（fast / balanced / full）、仅兜底、优先级、超时与启停；下方配置聚合路由默认模式与 limit、fast limit / timeout、查询缓存（TTL / 最大条目）、MCP 输出预算与读页源顺序（fetch order）。顶部状态条提供网关状态、`/mcp/plugins` 端点复制、「同步到 MCP」（创建/刷新中央 `ai-toolbox-plugins` server 并同步到全部 CLI）、「清空缓存」、「刷新」与「测试搜索」；测试抽屉可实时运行 `web_search`（多查询、模式、渠道覆盖、limit、no_cache）与 `web_fetch`（1–10 个 URL），展示每通道耗时、缓存命中、截断、融合结果与逐通道错误。保存配置会校验并规范化（非法值 clamp），并清空进程内查询缓存。应用内置 `SearchX` 插件（`builtin:search-x`，来自插件市场置顶的内置 listing）：安装后在已安装插件中打开其配置页即可配置 Exa / Tavily / Firecrawl / TinyFish / Keenable / SearXNG / Grok / GitHub 共 8 个渠道；插件从 `options.channels.<id>.keys` 读取多 Key 并内置轮询/随机/故障转移 KeyPool，GitHub 只在 options 未配置时仍默认匿名抓取；页面保存 options 后同样广播 `plugins-changed` 刷新工具中心与插件列表。
- **MCP 工具**（`/plugins/tools/mcp`）：列出来自插件 `tool` 钩子的工具（MCP 名、来源插件、描述；对声明 `skills:read` 的插件显示标记），提供 `/mcp/plugins` 端点复制与「同步到全部 CLI」。同一端点在存在启用的搜索源 / 读页源时还会暴露内置 `web_search` / `web_fetch` 工具（插件工具同名时插件工具优先）。

搜索源来自 Provider / 带宿主入口插件的 `search` hook：`{ search: { <id>: { name, keysURL?, key?: false, keyOptional?, url?, auth?, defaultModes?, defaultFallbackOnly?, readPriority?, execute, read? } } }`，`id` 匹配 `^[a-z0-9][a-z0-9-]{0,31}$`；`key: false` 表示该源本身无需 API Key（列表输出 `noKey: true`，与 `keyOptional` 分开保留：两者都使源无需 Key 即可就绪，工具中心对 `noKey` 源显示「无需密钥」徽标（当前工具中心不渲染逐源 Key/URL 输入框））；`execute({query,count,key,url}, ctx)` 返回 `[{title,url,text?,age?}]` 或 `{results:[...]}`，`read({url,key,base}, ctx)` 返回页面文本或 `{title?,url?,text|content|markdown}`；仅导出 `read` 的纯读页源 `searches: false`，不参与 `web_search`；`defaultModes` / `defaultFallbackOnly` / `readPriority` 作为未配置源时的默认参与模式 / 默认仅兜底 / 读页优先；抛出带数字 `status`（300–599）的异常表示上游拒绝对该 key / 账号的请求（`retryAfter` 透传）；`auth: "<provider id>"` 使用同一插件已登录的该渠道账号（`ctx.getAuth()`），搜索拒绝只让账号在搜索侧休息。默认超时 60 秒。路由与缓存口径与 `search-x` 对齐：`fast` 按顺序串行尝试主源、命中首个有效结果即停并受 `fastTimeoutSecs` / `fastLimit` 限制；`balanced` / `full` 并发查询所有参与模式的主源并用 RRF（k=60，URL 规范化后去重）融合；全部主源失败时按顺序尝试仅兜底源；显式 `channels` 覆盖模式与源集合；同一次 `web_search` 的多条 `queries` 并发执行，结果 `queries` 顺序与请求严格一致、逐 query 命中/回写查询缓存。`web_fetch` 的候选顺序：显式 `channels` 优先；否则未在 `fetchOrder` 显式列出的 `readPriority` 专项源（如 GitHub，按 order）优先于通用 `fetchOrder`，再尝试其余普通可读源（显式写入 `fetchOrder` 的 `readPriority` 源尊重其显式位置）；每个 URL 依次尝试支持 `read` 的源，`readPriority` 源抛 `unsupported:` 时静默跳过，内容为空或短于 100 字符视为抽取失败换下一个源。调用任何 `read` 源前会对全部 URL 做公网校验：仅 `http`/`https` 且拒绝 userinfo、`localhost` / `*.localhost` / `*.local` / `*.internal` / `*.home.arpa` 及非公网 IPv4/IPv6 字面量，非字面量主机还会实时 DNS 解析（5 秒超时）并要求全部解析地址为公网，任一 URL 校验失败整个请求直接报错。完整字段与示例见 `references/plugins.md` §6.1。

搜索/读页权限与边界：`web_fetch` 只接受带主机的公网 `http://` / `https://` URL——拒绝 userinfo、`localhost` / `*.localhost` / `*.local` / `*.internal` / `*.home.arpa` 等内网域名及私网/回环/链路本地/CGNAT/保留/文档/组播 IPv4 与 IPv6 字面量（含 IPv4-mapped 与 NAT64），并对非字面量主机实时 DNS 解析校验全部地址均为公网（任一失败整个请求直接报错，不会调用任何 `read` 源）；插件搜索源本身在 Bun 宿主中运行，拥有与 Provider 插件相同的 Node 能力；MCP 端点的输出预算会裁剪内容并从尾部丢弃结果，`web_search` / `web_fetch` 不会绕过预算把超长正文灌入模型上下文。搜索源与配置保存在 `PluginSettings.search_config`，只由 `plugins_save_search_config` 写入；Agent 应通过 `aitoolbox plugin search list|config|source|clear-cache` 读取或修改同一份配置（写入为 L1，保存后清空查询缓存），并用 `aitoolbox plugin search query|fetch` 做 L0 实时测试，不要直接改 SQLite。

## 4. 常见问题排查

### 4.1 网关启动失败或端口占用

- 先确认 `Gateway` 页面显示的监听端口是否被其他进程占用。Windows 可用 `netstat -ano | findstr :37123`，macOS/Linux 可用 `lsof -i :37123`。
- 如果端口被占用，修改 Gateway 监听端口后重启网关。
- 检查是否有防火墙/安全软件拦截 `127.0.0.1` 本地监听。
- 看 Gateway 的运行日志和请求明细；后台的 usage 记录事件只刷新数据，不代表失败。
- 若同一模型调用同时出现在原生会话和网关代理行，先用 `aitoolbox gateway dedupe-diagnose --cli <cliKey> --limit 50 --json` 看 `outcome` 与 `unmatchedReason`；`matched_*` 表示已按 envelope 或启发式去重，`proxy_mismatch` 时按 `nearbyCandidates[].mismatchReasons` 修正模型名、token 或时间窗。
- 接管后 CLI 报 401/403 时，先确认对应供应商的 Key 和 Base URL，再确认网关是否真的启动。
- `gateway stop` 报「仍有 CLI 被接管」时，先 `aitoolbox gateway restore --cli <key>`，不要强杀进程。

### 4.2 插件里的模型连不通

- 在插件中心打开对应 Provider，先确认账号状态为已登录。
- 点「检查 / 连通性测试」，确认模型列表能拉到；或 `aitoolbox plugin account-check <provider>`。
- 插件模型连通性测试支持 chat、embedding 与 rerank：类型由 `serves` 优先判定，其次对话能力，再按模型 ID / 名称推断；embedding 与 rerank 会自动改为探测 `POST <base>/embeddings` 与 `POST <base>/rerank`，不要求声明 `api.npm`。若模型既不具备对话能力也无法推断为 embedding / rerank，测试会直接返回错误而不发起探测。
- 测试失败时用 `aitoolbox plugin test-runs --target <渠道 id 或名称> --failed --json` 查看留痕：请求 URL/headers/body、上游响应 body、状态码与延迟都在里面；日志保留 7 天，凭据已脱敏，正文按 32 KiB 截断。
- 插件 Agent 用量长时间停在旧水位：检查 `collectSessionUsage` 是否按 `nextCursor` 分页、`done:false` 是否带游标、单页是否超过 5000 条；截断轮会保持 `pending` 并在下一次 60 秒同步继续，不要手工改账本或水位。
- Provider 插件依赖 Bun：先 `aitoolbox plugin bun-status` 看是否可用；不可用时 `aitoolbox plugin bun-ensure`，或设置 `--bun-path` / 用 `plugin bun-probe <path>` 验证手填路径。
- Bun 宿主异常（崩溃、熔断、请求卡住）时看 `aitoolbox plugin host-status` 与 `aitoolbox plugin logs`；确需复位再用 `aitoolbox plugin host-restart`（会中断进行中的插件请求）。
- 如果 Provider 插件声明的模型 `npm` 与上游协议不匹配，网关会按声明的协议转发；检查 `npm` 映射是否正确：
  - `@ai-sdk/anthropic` → Anthropic Messages
  - `@ai-sdk/openai` → OpenAI Responses
  - `@ai-sdk/openai-compatible` / `@ai-sdk/openrouter` / `@ai-sdk/deepseek` / `@ai-sdk/xai` → OpenAI Chat
  - `@ai-sdk/google` / `@ai-sdk/google-vertex` → Gemini Native
- 插件渠道非对话能力开箱即用：网关按 Magpie 原生元数据判定——模型 `serves: "embedding" | "rerank"` 优先给出互斥的嵌入 / rerank 能力；未声明时由模型 `capabilities.output`（`outputsSaid: true` 时按声明，否则按模型名 / 名称推断）决定图像/视频/语音/嵌入/rerank 能力；SystemOne / Decisions 要求模型 `decides: true` 且 provider 配置 `decide: true`（缺失时返回 400 `invalid_request` 并提示补 `decide`）；不可用能力返回 501 `unsupported_endpoint` 并列出 available capabilities。插件 `base_url` 已是 API 根（如 `.../v1`、`.../v2`），非对话路径会剥离默认路径前导 `/v1` 后拼接，不二次追加 `/v1`；`@ai-sdk/google`（模型名不含 `imagen`）的图像生成/编辑走 Gemini `models/{model}:generateContent`（返回 OpenAI Images JSON，不支持 `stream: true`）。插件请求由 Bun 宿主注入账号凭据，网关只转发 `Content-Type`、`Accept`、会话头与 caller 头；多账号 401 reload / 429 自动切号同样生效。`PluginFetchReply.account` 写入 `DebugHttpResponse.plugin_account`，用于 `onUsage` 中间件钩子行的 `providerAccount`，并在视频创建成功时写入 `VideoTaskRecord.account_key` 以锁定后续 `GET`/`DELETE` 服务账号。
- OAuth 账号过期时，先让插件后台续期或重新登录；不要手工改 `plugin-auth.json`。
- 只有「添加到 CLI」后仍不通，检查该 CLI 是否已被网关接管，以及它是否读取了正确的配置文件。
- 页面插件报 `invalid_model`：请求体 `model` 不是 `<provider>/<model>`，或使用了 `group` / `model-router`；报 `account_not_found` 表示 `X-Magpie-Account` 指定的账号不存在或已停用——网关按设计不会自动换号，请在插件账号页确认启用状态与账号名。
- 页面插件报 `route_not_found` / `invalid_session`：`/v1/magpie/route` 只记得最近 256 个带 `X-Magpie-Session` 的推理请求且不持久化，重启网关、超过容量或请求没带 session 时查不到属正常。网关重启后页面仍打旧端口时，重开页面或执行 `plugin host-restart` 让宿主重新读取 `MAGPIE_ADDR`。
- **`event` 任务总是 `skipped`**：页面没打开、没有订阅者或未在 `timeoutSecs` 内回传。确认 `tasks.onTrigger` 已注册、目标 `tabId` 的 Tab 存活（`keepAlive` 可保留页面）、`plugin-task-trigger` 没有因导航/重载丢失；手动 `plugin tasks run <id>` 复现时最多等 300 秒。
- **状态摘要一直为空**：脚本/页面返回的对象里没有可用的 `status`（或兼容的 `statusPatch`），或返回的键不在 `statusFields` 中；值会转成字符串，`null` 被丢弃，最多保留 32 项。先在编辑器试跑里看 `outcome.statusPatch`。
- **拿 `pluginTaskId` 调用 CLI/Bridge 报 `not_found`**：`plugin tasks get|runs|set|delete|duplicate|run|stop|action|runs-clear` 和 Bridge 都只接受 `plugin tasks list --json` 里的数据库 `id`（UUID）；`pluginTaskId` 只是清单/动态任务的逻辑标识。脚本操作（`plugin tasks scripts ...`）使用脚本 `id`，不是任务实例 UUID。
- **脚本保存/解析失败**：`.task.js` 必须以 `/* @ai-toolbox-task-plugin`（或 `@agent2api-task-plugin`）开头、JSON 头部以 `*/` 结束；`id` 要匹配 slug 规则，字段类型只能是 8 种，`select` / `segmented` / `multiselect` 必须有非空且不重复的 `options`。编辑器解析失败会保留原代码并提示，不要反复保存坏头部；可先用「从代码同步到可视化」定位错误。
- **账号卡片动作 / 签到只提示不代操作**：`auth.usage` 返回的 `actions` 只在插件导出 `auth.action` 时保留（最多 4 个，去重、label ≤40、confirm ≤300），用户点击后宿主调用 `auth.action(getAuth, provider, { id, signal })` 并校验 `id` 来自该账号最近一次用量读取；返回的 `url` 只接受 `https`。签到 outcome 为 `action_required` 时表示有待用户到厂商页面完成的动作，宿主按北京时间次日零点（或插件给的 `until`）保持该状态直到用户手动「立即签到」；`captcha` 同样不会自动重试。`usage` 返回 `notRead: true` 表示宿主/插件暂时无法读取额度，不是错误，不会覆盖已持久化快照；`usageCmdOnly` 渠道自动读取不会调用会执行外部命令的用量逻辑；`usage` 顶层 `kind`（`subscription` | `plan` | `balance`，其它值丢弃）与窗口 `startsAt` 会随用量透传给前端。排查时先看账号卡片提示与 `aitoolbox plugin logs`，不要手工改 `plugin-auth.json`。
- **插件工具调用失败 / 超时**：`tools/call` 在 Bun 宿主内运行，单次上限 10 分钟（600000 ms），结果以 MCP content 数组返回，支持 `text` / `image` / `audio` / `resource` / `resource_link` 多模态块（来自工具返回的 `content` 数组、`output` 或 OpenCode 的 `attachments` data URL）。声明 `skills:read` 的插件工具会在 `ctx.skills` 收到中央 Skills 仓库中已启用 skill 的只读列表（`name` / `description` / `source` / `manual`），并通过 `ctx.readSkill(name)` 读取该 skill 的 `SKILL.md`（≤1 MiB），不能读其它文件；列表读取失败时 `ctx.skillsError` 给出原因。工具报错通常是插件自身的 JS 异常或超时，检查插件日志与 `skills:read` 权限声明。
- **搜索无结果 / 网页抓取为空**：确认有启用的插件声明了 `hooks.search` 与 `search` 元数据（`/plugins/tools/search` 列出源）；检查源是否启用、是否参与当前模式、是否被标为仅兜底（主源全部失败才会尝试）；`fast` 模式串行尝试且受 `fastTimeoutSecs` 与 `fastLimit` 限制；显式 `channels` 覆盖会绕开模式。抓取页失败时确认至少一个启用源声明了 `read`，且返回正文超过 100 字符（过短会被视为抽取失败继续尝试下一个源）。插件抛出的 `status` 300–599 被视为 key/账号被拒，检查插件账号与密钥；搜索源运行在 Bun 宿主，先 `aitoolbox plugin host-status` 确认宿主健康。
- **中间件路由策略 `strategies` 全部回落到列表顺序**：策略函数返回 `undefined`、抛错、超时（5 秒）或没有返回 seats 的完整排列（索引或 key）都会 fail-open 回列表顺序并记入失败；确认模块导出 `strategies`（或 `default.strategies`）对象、名称只含字母数字与 `. _ -` 且以字母数字开头；模型路由策略 ID 必须是 `<插件短名>/<策略名>`，且对应插件已启用并加载。
- **隐私规则包未生效**：确认 `magpie.privacyRules` 的 `command` 是插件目录内的安全相对路径（无 `..`、无 shell 元字符）、分类 `id` / `label` 合法且不重复；安装记录会显示 `contributions.hasPrivacyRules`。规则包只在数据脱敏设置中对应分类开启时启动（按 `pf-serve` 协议，权重为空；重复 pack id 会 fail-closed），关闭全部分类不会启动规则包进程。模型失败（`unavailable` / `load` / `inference` / `timeout` / `truncated`）仍按 §3.10 阻断实时请求。
- **请求返回 403 `local_folder_only`**：该渠道声明了 `magpie.providers.<id>.localFolder: true`，只接受本机回环直连——确认调用方是本机回环且没有 `x-forwarded-for` / `x-real-ip` / `forwarded` / `cf-connecting-ip` / `true-client-ip` 非空转发头；反向代理或局域网访问会被拒绝。模型路由会跳过该 target 且不冷却渠道；整条路由只含此类渠道时返回同一错误（message 为 `This model route only offers local-folder channels, which only allow direct local requests.`），单渠道 / 视频任务的 message 为 `This plugin channel runs a local folder on this computer and only allows direct local requests.`。
- **请求返回 503 `plugin_unavailable`**：Bun 宿主无法路由请求，常见于插件未加载（`magpie: plugin not loaded for ...`）或所选账号已登出（`... is signed out, so its request was not sent`）。网关把它作为普通 503 走重试 / failover 且不冷却账号；检查 `aitoolbox plugin host-status` 与 `aitoolbox plugin logs`，确认插件已启用并加载（必要时 `aitoolbox plugin reload <id>`），已登出账号重新登录。OAuth 后台续期失效也会触发 `onSignIn` 通知，请求成功或续期恢复后清除该账号的去重标记。
- **插件被拦截退出或加载失败**：宿主拦截插件里的 `process.exit` / `process.kill`（`PluginExit`），加载期调用会立即失败并提示 `called ... while loading, which would end every plugin, so it was left out`，运行期同一轮次被拒超过 1000 次会退出宿主；应从插件代码移除这类退出调用。单次加载失败时宿主保留该插件上次成功缓存的 `tools` 与 `search` 源（`keepNoted`），修好后 `plugin reload <id>` 即可恢复；禁用或卸载插件会移除其缓存。
- **搜索源无需密钥**：声明 `key: false` 的源在列表中输出 `noKey: true`，工具中心来源行显示「无需密钥」徽标；`keyOptional` 只表示 Key 可选。两者都无需配置即可就绪，但只有 `noKey` 展示该徽标。

### 4.3 控制面 / aitoolbox 不工作

- `command not found`：`aitoolbox` 未安装或 PATH 未刷新；`unknown subcommand` / 参数与文档不一致：旧二进制，重新安装后重跑 `aitoolbox status --json`。
- `aitoolbox status` 退出码 `3`：应用未启动、控制面关闭或发现文件失效。先在设置里确认「启用本地控制 API」为开，再看 `url` 是否非空。
- 退出码 `4` 按 `--json` 的 `error.code` 处理：`approval_denied` / `approval_timeout` 等待用户，`request_timeout` 把 `--timeout` 调到 `approvalTimeoutSecs` 以上再试，`read_only` 请用户改授权模式，`unsupported` 换能力；**统一不要重试轰炸**。
- 退出码 `5`：看 `error.code`（`bad_request`、`not_found`、`conflict`、`method_not_allowed`、`internal_error`、`ui_unavailable`），修正目标后重试一次；`skill_sync_failed` 看 `error.details.targets[]` 修复目标后重跑会只重试失败目标；`ui_unavailable` 表示当前没有活跃的前端页面可执行 `localStorage` 操作（打开窗口/面板后重试）。
- 出现 `Host` / `Origin` 403 是安全防护，不要尝试伪造请求头；用 `aitoolbox` 或本机工具访问。
- 发现文件路径以设置页显示为准；不要 `cat` 它，也不要把内容粘到聊天里。只有 §3.9 的受限降级才在内存中读取 `url`/`token`，且不回显。
- Docker / Headless 部署：宿主机上 `aitoolbox status` 退出码 `3` 时，改用 `docker exec ai-toolbox aitoolbox status --json`（容器内发现文件为 `/data/home/.ai-toolbox/control.json`）；写操作返回 `read_only`（退出码 4）是 `AI_TOOLBOX_CONTROL_API_MODE=read_only` 的预期行为，可改 `web_approve`（在面板审批）或 `auto_approve`（仅限可信环境）。容器启动、端口、健康检查与 Fail-Closed 401/403 排障见 `references/docker.md`。

### 4.4 Windows 路径与 WSL Direct

- Windows 上路径比较不区分大小写；配置里统一使用正斜杠，运行时再转换。
- 当某个 CLI 的配置根被设置成 `\\wsl.localhost\...` 时，它的 Skills 目标也会解析为 WSL UNC 路径，但同步源仍然是中央仓库。
- 「WSL Direct」表示该 CLI 直接在 WSL 内运行，AI Toolbox 不应再通过 Windows 侧路径维护同一个目录。
- 遇到 `Path does not exist` 或 UNC 写入失败，先确认 WSL 发行版正在运行、路径存在，并且当前用户有权限。

### 4.5 配置路径自定义

- 每个 CLI 的根目录可以在对应 Tab 修改；Skills 的中央仓库路径在 `Skills` 设置里修改。
- 修改前先确认新路径可读写；路径迁移会做源/目标重叠校验，不允许把仓库复制到自身内部。
- 配置路径变更后，依赖它的 Skills/MCP 目标会重新解析；旧目标可能留下 warning，不会静默删除用户文件。
- 不要把中央仓库设置成某个工具的运行时目录，除非你明确知道两者是同一个物理目录。

### 4.6 备份与恢复的边界

- 备份不包含：正在运行的进程状态、系统凭据库明文、临时缓存、Git 克隆缓存。
- 恢复不会自动改写第三方工具的运行时目录；它恢复的是 AI Toolbox 管理的配置和元数据。
- 恢复后如果某个 Skill 显示来源 warning，按提示手动恢复源目录或重新安装，AI Toolbox 不会自动重建用户内容。
- 加密备份必须使用同一口令恢复；口令丢失无法找回。

## 5. 给 AI Agent 的操作原则

- 先 `aitoolbox status --json`，再 `aitoolbox cli list --json`；不确定字段时先 GET 观察现状。
- 优先使用 `aitoolbox` 的现有命令和原生 helper；不要凭记忆猜字段，不要直接写数据库或受管文件。
- 任何写工具目录的操作都要先确认「源是中央仓库 / 配置源」，不要把工具运行时目录当成源。
- 不要打印或提交用户的 API Key、OAuth token、`plugin-auth.json` 明文或发现文件 token；发现文件 token 只允许在 §3.9 的降级场景中于内存内使用。
- 修改配置前先备份目标文件；优先使用各 CLI 的原生写入 helper，保留未知字段、注释和顺序。
- 遇到授权弹窗，等待用户决定；用户拒绝后不要用其他路径绕过。
- 遇到不确定的行为，先在 UI 里复现并查看 Gateway 日志/请求明细，再定位到后端模块。

## 6. 参考文档

- `references/control-cli.md`：`aitoolbox` 完整命令树、`cliKey`/scope 枚举、授权风险等级、退出码与安全红线。
- `references/plugins.md`：插件类型、清单、Bridge API、中间件沙箱、Provider 宿主、市场 `registry.json` 与本地热调试闭环。扩展插件（`kind: "extension"`：自定义顶栏工作台 Tab、网关首页自定义画布组件 `aiToolbox.gatewayWidgets` 及 `window.aiToolbox.gateway` 统计 Bridge（§8.4.7）、系统托盘快捷菜单、文件 / SQLite / 网络 / 原生 Webview）见 §8；数据源读取器见 §7；`magpie.agent` CLI Agent（会话浏览、用量采集与 Reader 桥接）见 §7.5；插件工具与搜索/读页聚合（`hooks.search`、`web_search` / `web_fetch`、`skills:read`、多模态 MCP）见 §6；`magpie.privacyRules` 规则包见 §3.9；中间件路由策略 `strategies`、沙箱全局对象与大整数保护见 §4.8 / §4.9。
- `references/docker.md`：Docker / Headless 部署（`ai-toolbox-server`）的镜像构成、单端口/分端口拓扑、21 个环境变量对照表、插件页面独立入口（`AI_TOOLBOX_PLUGIN_PORT` / `AI_TOOLBOX_PLUGIN_ORIGIN`）与页面隔离策略、首次管理员与 Fail-Closed 鉴权、全局 IP 白名单/管理面板安全入口/IP 黑名单防爆破与安全审计、容器内 `aitoolbox` 操作、Docker 与桌面端差异、优雅停机、升级与常见排障。
