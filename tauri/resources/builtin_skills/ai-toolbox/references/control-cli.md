# `aitoolbox` 与本地控制面速查

`aitoolbox` 是 AI Toolbox 随应用提供的轻量命令行客户端。它只与本机 `127.0.0.1` 上的控制面通信，令牌从发现文件读取，不会打印到终端，也不需要手工复制。

## 1. 启动前检查

```bash
aitoolbox status --json
```

- 成功：返回 `enabled`、`running`、`url`、`discoveryFile`、`approvalMode` 等字段。
- 退出码 `3`：应用没启动、控制面被关闭、发现文件缺失或令牌失效。先让用户在「设置 → Agent 集成（本地控制）」中启用服务。
- 发现文件默认是 `~/.ai-toolbox/control.json`，可用 `AI_TOOLBOX_CONTROL_FILE` 或 `--control-file` 覆盖。
- **不要 `cat` 发现文件，也不要在命令、日志或提交里输出 `token`。** 正常情况只通过 `aitoolbox` 间接使用；仅在本机没有 `aitoolbox` 时按 §1.1 的受限降级处理。

全局参数：

```bash
aitoolbox [--json] [--timeout 120] [--control-file PATH] <command>
```

`--json` 输出机器可读结果；写操作默认等待桌面授权。`--timeout` 必须大于设置页的 `approvalTimeoutSecs`（默认 60 秒），否则本地 socket 会先超时、CLI 看不到真实的授权结果。120 秒是默认值；把 `--timeout` 调小不会缩短桌面弹窗，只会让 CLI 提前放弃。

Docker / Headless 部署时，Control API 只监听容器内 `127.0.0.1`，请在宿主机用 `docker exec ai-toolbox aitoolbox status --json` 调用（镜像内置 `/usr/local/bin/aitoolbox`）；发现文件位于 `/data/home/.ai-toolbox/control.json`（`0600`），宿主机上的 `aitoolbox` 无法直达容器回环控制面。`AI_TOOLBOX_CONTROL_API_MODE` 默认 `read_only`（写操作返回 `read_only`、退出码 4），可设为 `web_approve`（写操作在面板审批）或 `auto_approve`（自动通过，仅限可信环境）；完整说明见 `references/docker.md`。

### 1.1 `aitoolbox` 不在 PATH 时

`command not found` 只说明命令不在 PATH 中，不代表控制面没启动；不要先让用户重装应用。

1. 先按常见落点用绝对路径调用：
   - Windows：`%LOCALAPPDATA%\AI Toolbox\bin\aitoolbox.exe`；或桌面端安装目录同级的 `aitoolbox.exe`。
   - macOS：`~/.local/bin/aitoolbox`；或 `/Applications/AI Toolbox.app/Contents/MacOS/aitoolbox`。
   - Linux：`~/.local/bin/aitoolbox`；或 `/usr/bin/aitoolbox`。
   - 本地开发仓：`cli/target/release/aitoolbox`、`cli/target/debug/aitoolbox`（Windows 带 `.exe`）。

   找到后先跑 `<绝对路径> status --json` 验证，后续命令沿用同一路径。
2. 只是 PATH 未刷新：请用户在「设置 → Agent 集成（本地控制）」点一次「安装 aitoolbox 到 PATH」，然后重开终端。安装过一次后，桌面端升级启动时会自动同步已安装的 `aitoolbox`，不需要重复安装。`unknown subcommand` / 参数与本文不一致说明装的是旧二进制，重新安装或使用升级后自动同步的版本。
3. 本机确实找不到任何 `aitoolbox` 二进制时，才用受限降级直连控制面：
   - 仅在内存中读取发现文件（默认 `~/.ai-toolbox/control.json`，可用 `AI_TOOLBOX_CONTROL_FILE` 覆盖）的 `url` 与 `token`；文件里**没有**独立的 `port` 字段，端口从 `url`（`http://127.0.0.1:<port>`）解析。
   - 请求 `http://127.0.0.1:<port>/v1/...`，带 `Authorization: Bearer <token>`；不要带 `Origin`，`Host` 必须是 `127.0.0.1:<port>` 或 `localhost:<port>`。请求体是 JSON（没有 body 的 GET 可省略）。
   - **严禁打印、回显、写日志或提交 token 明文**；不要把 token 放进 URL、argv、环境变量示例或脚本，用一次性脚本从文件读取并只放入请求头。
   - 该方式只用于临时排障；长期使用仍应安装 `aitoolbox`。

## 2. 命令树

### 2.1 状态与能力

```bash
aitoolbox status
aitoolbox cli list
aitoolbox cli paths --cli codex
```

`cli list` 返回 16 个内置 `cliKey`（动态插件 Agent 另由 `aitoolbox plugin` 管理）及其能力：`providerCrud`、`modelCrud`、`config`、`configReadOnly`、`prompts`、`apply`、`test`、`paths`。完整矩阵见 §3；调用前先核对，不要假设所有 CLI 都支持全部端点。

### 2.2 插件

```bash
aitoolbox plugin list
aitoolbox plugin get <id>
aitoolbox plugin install <本地目录|npm 包|github:owner/repo|Git 仓库或 monorepo 子目录（#ref:subdir / #:subdir）> [--market-id <MARKET_ID>]
aitoolbox plugin reload [id]
aitoolbox plugin update [id] [--check-only]
aitoolbox plugin enable <id>
aitoolbox plugin disable <id>
aitoolbox plugin reorder <id>...
aitoolbox plugin remove <id> [--purge-data]
aitoolbox plugin options <id> [--set '{"key":"value"}']
aitoolbox plugin logs [--limit 200]
aitoolbox plugin clear-logs
aitoolbox plugin test-runs [--kind plugin-provider|custom-channel] [--target <id-or-name>] [--model <id>] [--failed] [--limit 50]
aitoolbox plugin market [--market-id <MARKET_ID>] [--search <TEXT>] [--kind <KIND>]
aitoolbox plugin middleware
aitoolbox plugin providers
aitoolbox plugin provider-options <provider> [--set '{"key":"value"}']
aitoolbox plugin provider-auto-checkin <provider> --enabled true|false
aitoolbox plugin provider-tags <provider> (--tag <tag>... | --clear)
aitoolbox plugin provider-account-strategy <provider> --strategy <sticky|random|round_robin|round_robin_on_success|priority|fixed>
aitoolbox plugin provider-proxy <provider> --mode <inherit|system|direct|profile> [--proxy-id <id>]
aitoolbox plugin provider-overrides <provider> (--json-body <path|-> | --clear)
aitoolbox plugin provider-transform-options <provider> (--json-body <path|-> | --clear)
aitoolbox plugin account-proxy <provider> --account <account> --mode <inherit|system|direct|profile> [--proxy-id <id>]
aitoolbox plugin account-enable <account> --plugin-id <pluginId> [--provider <provider>] [--display-name <name>]
aitoolbox plugin account-disable <account> --plugin-id <pluginId> [--provider <provider>] [--display-name <name>]
aitoolbox plugin account-reorder <provider> --plugin-id <pluginId> <accountKey>...
aitoolbox plugin channel-sort [--mode default|custom|name_asc|name_desc] [--order <id>]... [--clear-order]
aitoolbox plugin page-sort [--mode default|custom|name_asc|name_desc] [--order <id>]... [--clear-order]
aitoolbox plugin page-policy get <pluginId>
aitoolbox plugin page-policy set <pluginId> [--allow-external-csp true|false] [--allow-same-origin true|false]
aitoolbox plugin refresh-models
aitoolbox plugin accounts
aitoolbox plugin account-check <provider> [--account <id>] [--proxy <url>]
aitoolbox plugin account-usage <provider> [--account <id>] [--proxy <url>]
aitoolbox plugin account-checkin <provider> [--account <id>] [--proxy <url>]
aitoolbox plugin link-cli <provider> --json-body <path|->
aitoolbox plugin settings [--bun-path <PATH> | --clear-bun-path] [--node-path <PATH> | --clear-node-path] [--npm-registry <URL>] [--china-mirror true|false] [--follow-app-proxy true|false] [--auto-update true|false] [--auto-update-interval <HOURS>] [--reader-max-file-mb <MB>] [--reader-job-timeout-secs <SECS>] [--reader-idle-timeout-secs <SECS>] [--host-idle-sleep true|false] [--host-idle-sleep-minutes <MINUTES>] [--json-body <path|->]
aitoolbox plugin bun-status
aitoolbox plugin bun-ensure
aitoolbox plugin bun-probe <path>
aitoolbox plugin host-status
aitoolbox plugin host-restart
aitoolbox plugin pages
aitoolbox plugin tools
aitoolbox plugin sync-tools-mcp
aitoolbox plugin actions
aitoolbox plugin panels
aitoolbox plugin hooks
aitoolbox plugin tasks list
aitoolbox plugin tasks get <id>
aitoolbox plugin tasks create --script-id <SCRIPT_ID> --name <NAME> [--description <TEXT>] [--cron <expr> [--timezone <TZ>] | --interval <minutes>] [--timeout-secs <secs>] [--disabled] [--notify-allowed true|false] [--notify-on-failure true|false] [--max-retries <0..=5>] [--retry-delay-minutes <1..=180>] [--jitter-minutes <0..=60>] [--proxy-mode inherit|system|direct|profile] [--proxy-id <PROXY_ID>] [--domain <HOST>]... [--value <KEY=VALUE>]... [--secret-env <KEY=ENV_VAR>]... [--secret-stdin <KEY>] [--json-body <path|->]
aitoolbox plugin tasks set <id> [--enable | --disable] [--cron <expr> [--timezone <TZ>] | --interval <minutes>] [--timeout-secs <secs>] [--notify-allowed true|false] [--notify-on-failure true|false] [--max-retries <0..=5>] [--retry-delay-minutes <1..=180>] [--jitter-minutes <0..=60>] [--proxy-mode inherit|system|direct|profile] [--proxy-id <PROXY_ID>] [--name <NAME>] [--description <TEXT>] [--domain <HOST>]... [--clear-domains] [--value <KEY=VALUE>]... [--secret-env <KEY=ENV_VAR>]... [--secret-stdin <KEY>] [--clear-secret <KEY>]... [--json-body <path|->]
aitoolbox plugin tasks delete <id>
aitoolbox plugin tasks duplicate <id>
aitoolbox plugin tasks run <id>
aitoolbox plugin tasks stop <id>
aitoolbox plugin tasks action <id> <actionId> [--json-body <path|->]
aitoolbox plugin tasks runs <id> [--limit 30]
aitoolbox plugin tasks runs-clear <id>
aitoolbox plugin tasks cron-preview <expr> [--count 5] [--timezone <TZ>]
aitoolbox plugin tasks scripts list
aitoolbox plugin tasks scripts get <id>
aitoolbox plugin tasks scripts import <path|->
aitoolbox plugin tasks scripts parse <path|->
aitoolbox plugin tasks scripts save --json-body <path|->
aitoolbox plugin tasks scripts export <id> [--output <PATH>]
aitoolbox plugin tasks scripts patch <id> [--enable | --disable] [--notify-allowed true|false]
aitoolbox plugin tasks scripts delete <id>
aitoolbox plugin tasks scripts preview (--script-id <ID> | --file <path|-> | --json-body <path|->) [--action <actionId>] [--values-json <path|->] [--source-task-id <TASK_ID>]
aitoolbox plugin tasks notify get
aitoolbox plugin tasks notify set [--desktop-enabled true|false] [--json-body <path|->]
aitoolbox plugin tasks notify test --channel <desktop|wecom|dingtalk|webhook|telegram|bark> [--channel-id <ID>] [--json-body <path|->]
aitoolbox plugin tasks notify send [--title <TEXT>] [--body <TEXT> | --body-stdin] [--json-body <path|->]
aitoolbox plugin tasks captcha get
aitoolbox plugin tasks captcha set [--enabled true|false] [--proxy-mode inherit|system|direct|profile] [--proxy-profile-id <ID>] [--json-body <path|->]
aitoolbox plugin tasks captcha test [--service-id <ID>] [--json-body <path|->]
aitoolbox plugin tasks captcha service add [--preset flaresolverr|custom] [--name <NAME>] [--base-url <URL>] [--timeout-secs <SECS>] [--enabled true|false] [--api-key-env <ENV> | --api-key-stdin] [--json-body <path|->]
aitoolbox plugin tasks captcha service update <SERVICE_ID> [--name <NAME>] [--preset flaresolverr|custom] [--base-url <URL>] [--timeout-secs <SECS>] [--enabled true|false] [--clear-api-key] [--api-key-env <ENV> | --api-key-stdin] [--json-body <path|->]
aitoolbox plugin tasks captcha service delete <SERVICE_ID>
aitoolbox plugin tasks captcha service reorder <SERVICE_ID>...
aitoolbox plugin api-keys list
aitoolbox plugin api-keys get <id>
aitoolbox plugin api-keys auth --enabled true|false
aitoolbox plugin api-keys network [--allow-remote true|false] [--allow-ip <IP_OR_CIDR>]... [--clear-ips]
aitoolbox plugin api-keys create --name <name> [--remark <text>] [--channel <id>]... [--channel-scope all|selected|none] [--tool <MCP_TOOL>]... [--tool-scope all|selected|none] [--allow-ip <IP_OR_CIDR>]... [--disabled] [--max-total-cost-usd <USD>] [--max-total-requests <N>] [--expires-at <RFC3339>] [--allowed-models <MODEL>]... [--window-mode fixed|sliding] [--rpm <N>] [--rph <N>] [--rpd <N>] [--tpm <N>] [--max-concurrent <N>] [--queue-size <N>] [--queue-timeout-ms <MS>]
aitoolbox plugin api-keys update <id> [--name <name>] [--remark <text>] [--channel <id>]... [--channel-scope all|selected|none] [--clear-channels] [--tool <MCP_TOOL>]... [--tool-scope all|selected|none] [--clear-tools] [--allow-ip <IP_OR_CIDR>]... [--clear-ips] [--max-total-cost-usd <USD> | --clear-max-total-cost-usd] [--max-total-requests <N> | --clear-max-total-requests] [--expires-at <RFC3339> | --clear-expires-at] [--allowed-models <MODEL>]... [--clear-allowed-models] [--window-mode fixed|sliding] [--rpm <N>] [--rph <N>] [--rpd <N>] [--tpm <N>] [--max-concurrent <N>] [--queue-size <N>] [--queue-timeout-ms <MS>] [--clear-rate-limit]
aitoolbox plugin api-keys enable <id>
aitoolbox plugin api-keys disable <id>
aitoolbox plugin api-keys rotate <id>
aitoolbox plugin api-keys delete <id>
aitoolbox plugin api-keys usage <id> [--range today|last_7_days|last_30_days|all]
aitoolbox plugin api-keys limit-status <id>
aitoolbox plugin api-keys reset-rate-limit <id>
aitoolbox plugin api-keys ip-bans list
aitoolbox plugin api-keys ip-bans policy [--enabled true|false] [--threshold <N>] [--window-secs <SECS>] [--ban-minutes <MINS>] [--exempt-loopback true|false] [--json-body <JSON|PATH|->] [--yes]
aitoolbox plugin api-keys ip-bans ban <IP> [--duration-minutes <MINS> | --permanent] [--reason <TEXT>] [--yes]
aitoolbox plugin api-keys ip-bans unban <IP> [--yes]
aitoolbox plugin api-keys ip-bans clear [--yes]
aitoolbox plugin checkin status
aitoolbox plugin checkin set-enabled --enabled true|false
aitoolbox plugin checkin plan-upsert [--id <planId>] [--name <name>] [--start HH:mm] [--end HH:mm] [--provider <id>[=HH:mm]]... [--enabled true|false] [--json-body <path|->]
aitoolbox plugin checkin plan-enable <planId>
aitoolbox plugin checkin plan-disable <planId>
aitoolbox plugin checkin plan-delete <planId>
aitoolbox plugin checkin plan-run <planId>
aitoolbox plugin checkin retry [--auto-retry true|false] [--delay-minutes <N>] [--max-retries <N>] [--fixed-retry true|false] [--fixed-time HH:mm]... [--clear-fixed-times] [--json-body <path|->]
aitoolbox plugin checkin runs [--range all|today|7d|30d] [--provider <id>] [--source scheduled|retry|manual] [--outcome claimed|done|ineligible|inactive|captcha|action_required|failed] [--search <text>] [--limit <N>]
aitoolbox plugin checkin runs-clear
aitoolbox plugin search list
aitoolbox plugin search config [--default-mode fast|balanced|full] [--default-limit <N>] [--fast-limit <N>] [--fast-timeout-secs <SECS>] [--cache-enabled true|false] [--cache-ttl-secs <SECS>] [--cache-max-entries <N>] [--mcp-max-response-chars <N>] [--mcp-max-content-chars <N>] [--mcp-max-fetch-content-chars <N>] [--mcp-max-queries <N>] [--mcp-default-limit <N>] [--fetch-order <sourceKey>]... [--clear-fetch-order] [--json-body <path|->]
aitoolbox plugin search source <sourceKey> [--enabled true|false] [--fallback-only true|false] [--order <N>] [--timeout-secs <SECS>] [--mode fast|balanced|full]... [--clear-modes] [--json-body <path|->]
aitoolbox plugin search clear-cache
aitoolbox plugin search query <query>... [--mode fast|balanced|full] [--channel <sourceKey>]... [--limit <N>] [--no-cache]
aitoolbox plugin search fetch <url>... [--channel <sourceKey>]...
aitoolbox plugin rate-limit list
aitoolbox plugin rate-limit get <channel-id>
aitoolbox plugin rate-limit set <channel-id> [--scope channel|per_credential] [--window-mode fixed|sliding] [--rpm N] [--rph N] [--rpd N] [--tpm N] [--max-concurrent N] [--queue-size N] [--queue-timeout-ms N] [--model-rules-json <JSON>] [--clear]
aitoolbox plugin rate-limit reset <channel-id> [--subject <subject-key>]
```

- `plugin settings` 不带修改参数时是 GET，返回 `bunManualPath` / `npmRegistry` / `followAppProxy` / `providerAutoCheckin` / `readerRuntimes` / `readerMaxFileSizeMb` / `readerJobTimeoutSecs` / `readerIdleTimeoutSecs` / `hostIdleSleepEnabled` / `hostIdleSleepMinutes` / `autoUpdateEnabled` / `autoUpdateIntervalHours` / `lastAutoUpdateCheckAt` 等 `PluginSettings` 字段（GET 与 PUT 响应中的 `providerHeaderOverrides` 鉴权命名头 `set` 值统一掩码为 `***`，非鉴权头保持明文，显式认证头 override 仍在运行时生效）；带任一参数或 `--json-body` 时是 PUT，只更新传入字段（未传字段保留）。`--china-mirror true|false` 映射到 `https://registry.npmmirror.com` / `https://registry.npmjs.org`；`--clear-bun-path` 把 `bunManualPath` 置空，恢复自动探测。`--node-path <PATH>` / `--clear-node-path` 生成的补丁里 `readerRuntimes` 只含 `node` 一项；服务端按已存设置逐键合并，未提到的运行时保留。`readerRuntimes` 只接受 `node` / `bun` / `binary` 三个键，值为字符串或 `null`（空串同样清除），未知键或非字符串值返回 400。当前运行时解析读取 `node`；Bun 仍由 `bunManualPath` 与自动探测决定，`binary` reader 直接执行包内 entry。`lastAutoUpdateCheckAt` 由后端维护，`--json-body` 传入也不会覆盖；`autoUpdateIntervalHours` 由后端 clamp 到 1–720。
- Reader 限额与超时（`readerMaxFileSizeMb` / `readerJobTimeoutSecs` / `readerIdleTimeoutSecs`）是全局插件运行时设置，保存后对下一次同步、重建或探测立即生效，无需重启应用。`--reader-max-file-mb <MB>`：单文件上限，`0` 表示不限制，非零只接受 16–4096（默认 256 MiB）。`--reader-job-timeout-secs <SECS>`：单次 reader 任务总时长，`0` 表示不限制，非零只接受 60–7200（默认 1800 秒）；设为 `0` 时仍受 idle 超时保护。`--reader-idle-timeout-secs <SECS>`：单步/帧间静默超时，只接受 10–600（默认 60 秒），不允许为 0，否则会失去挂死兜底。Control API 对越界值和非整数在授权弹窗前返回 400，不会静默 clamp；`--json-body` 同样受这套校验。人类可读输出会把 `0` 标注为 `unlimited`。
- Bun 宿主空闲自动休眠（`hostIdleSleepEnabled` / `hostIdleSleepMinutes`）默认关闭，阈值默认 10 分钟、范围 1–1440 分钟（后端保存时同样 clamp）。`--host-idle-sleep true|false` 切换开关，`--host-idle-sleep-minutes <MINUTES>` 设置阈值；Control API 对越界值（0 或大于 1440）、非整数、非布尔或 `null` 在授权弹窗前返回 400，不会静默 clamp。开启后宿主空闲达到阈值且「宿主正在运行、没有在途请求、不在 OAuth 登录宽限期内、没有启用中的 gateway hooks、没有启用中的页面常驻服务」时才会停止 `bun.exe`；下一次插件列表、推理、工具、签到等任意插件请求都会按需透明唤醒。人类可读输出显示 `host idle: on|off (<N> min)`。
- `plugin reorder <id>...`（L1）按给定顺序持久化插件 `sortOrder`，同时决定网关中间件 `onRequest → onProvider → onEvent → onResponse` 的执行顺序，并立即重载运行时。至少给一个 id；重复 id、未安装 id 由后端忽略，未列出的已安装插件按原顺序排在后面。人类可读输出按新顺序打印 `#1`、`#2`…；`--json` 原样返回重排后的已安装插件记录数组。
- `plugin update` 不带 `--check-only` 时会实际下载并安装新版本（L2）。`--check-only` 只查询，不写 `lastAutoUpdateCheckAt`，不下载、不启动 Bun。版本检查覆盖 npm、未锁定 `#ref` 的 GitHub 插件与 `sourceType = "git"` 的 Git 子目录插件：GitHub 读取 `https://raw.githubusercontent.com/{owner}/{repo}/HEAD/package.json` 的 `version`（10 秒超时、1 MiB 上限，直连失败按重试策略重试，仍失败且配置了 `update_github_mirror` 时走镜像兜底）。`github:owner/repo#ref` 视为锁定版本返回 `skipped`；非 GitHub 的非子目录 Git 来源（GitLab / Bitbucket / `git+https` / `git+ssh` 且不含 `:subdir`）在检查与全量/自动更新中返回 `skipped`，但单插件 apply 仍按原 spec 刷新源码。`sourceType = "git"` 的 Git 子目录插件通过 `git ls-remote` 对比远端 commit SHA 与 `.ai-toolbox-git.json` 中的 `commitSha`：仅 `#ref` 为 7–64 位十六进制 commit SHA 时视为 pinned 返回 `skipped`，分支（如 `#main:subdir`）、标签与默认分支（`#:subdir`）可检查更新并参与后台自动更新；有新 commit 时重新拉取子目录并刷新源码，检查结果 `latestVersion` 为远端短 commit SHA；单插件 apply 即使 commit 未变也强制重拉刷新，状态为 `updated`、消息为 `Reinstalled from source`。本地插件返回 `skipped`；没有 npm 包名的记录同样 `skipped`。全量检查包含已停用插件，更新后仍保持停用；`spec` / `options` / `enabled` / `installedAt` / `marketId` 会保留。GitHub 有新版本且 apply 时通过 `bun update --ignore-scripts --no-cache` 绕过旧 `bun.lock`，安装后用 `verify_updated_version` 校验，版本未推进则回滚工作区并返回 `failed`。单插件 apply 在版本未变化或远端更旧时也会按原 spec 重装源码，状态为 `updated`、消息为 `Reinstalled from source`；全量/自动更新则保持 `up_to_date`。单插件 apply 的本地 socket 至少 600s，全部 apply 至少 1800s。
- `plugin test-runs`（L0）读取渠道/账号模型连通性测试的 JSONL 留痕，默认按时间倒序返回 50 条，`--limit` 上限 1000。筛选：`--kind` 区分 `plugin-provider` / `custom-channel`，`--target` 匹配渠道/Provider 的 id 或显示名（大小写不敏感），`--model` 匹配公开或上游模型 id，`--failed` 只看失败。返回项含 `at` / `kind` / `targetId` / `targetName` / `pluginSpec` / `modelId` / `upstreamModelId` / `accountKey` / `keyHint` / `success` / `statusCode` / `latencyMs` / `error`，以及脱敏后的 `request`（method/url/headers/body）与 `response`（statusCode/headers/body）。`accountKey` 是选中的插件账号标识（不是凭据），`keyHint` 是自定义渠道 Key 的掩码提示。日志位于 `<data-dir>/plugins/test-runs/YYYY-MM-DD.jsonl`，保留 7 个自然日；凭据头与 URL 里的 `key`/`token` 已替换为 `***`，正文经脱敏并按 32 KiB 截断。
- `plugin market [--market-id <ID>] [--search <TEXT>] [--kind <KIND>]`（L0，`GET /v1/plugins/market`）只读浏览插件市场条目：直接复用后端 `plugins_market_listings` 命令（`includeNpmSearch=false`，不会触发在线 npm 搜索），响应为 `{ "listings": [...] }`，条目字段与桌面市场一致（`package` / `name` / `icon` / `kind` / `summary` / `marketIds` / `installed` / `installedVersion` / `latestVersion` / `description` / `installSpec` 等）。不传 `--market-id` 时还会注入官方内置插件（如 `builtin:search-x`、`builtin:newapi-checkin`）与内置 Agent；传 `--market-id` 时只返回指定市场的条目。`--search` 按后端规则匹配 package / name / description / kind / summary / installSpec 等文本；`--kind` 透传给后端 `filter_market_listings`（`provider` / `middleware` / `both` / `page` / `agent` / `extension` / `all` 等，`all` 等同不筛选）。查询参数只接受 `marketId` / `search` / `kind`，未知参数或空白值返回 400；CLI 在读取发现文件前本地拒绝空白值（退出码 `2`）。人类可读输出每行 `<package>  <kind>  <name>  [installed|available]  latest=<version>  <摘要>`（`package` 为空时回退 `installSpec`；摘要优先 `summary.zh`，其次 `summary.en` 与 `description`）；`--json` 原样输出响应。
- `plugin provider-options` 不传 `--set` 时读取，传 `--set` 时整对象替换该渠道的选项（与 `plugin options` 相同语义）。
- `plugin provider-auto-checkin` 切换渠道级每日自动签到开关，并与自动签到编排计划双向同步：关闭会从所有签到计划移除该渠道，开启时若不在任何启用计划中则移出其它计划并加入首个启用计划（无启用计划则启用/预置默认 `07:00–07:30` 计划）；账号级旧标记的兼容合并仍由后端处理。
- `plugin provider-tags <provider> (--tag <tag>... | --clear)`（L1，`plugin.provider.tags`）设置或清空单个插件渠道的标签：`--tag` 可重复，`--clear` 清空，两者至少给一个（否则本地退出码 2），互斥。请求 `PUT /v1/plugins/providers/<provider>/tags`，body 为 `{ "tags": [...] }`（缺字段、非数组、元素非字符串或未知顶层键在授权前 400）；标签会 trim、去空、去重保序，单标签最多 40 字符、最多 32 个，超限同样在授权前 400。返回 `{ "provider": "...", "tags": [...] }`（归一化后的列表）。
- `plugin provider-overrides <provider> (--json-body <path|-> | --clear)`（L1，`plugin.provider.overrides`）设置或清空单个插件渠道的请求覆盖（header / body overrides）：`--json-body` 读取 JSON 对象文件或 `-`（stdin），`--clear` 发送 `{ "headerOverrides": [], "bodyOverrides": [] }` 清空，两者恰好给一个（否则本地退出码 2），`provider` 空白同样本地退出码 2。请求 `PUT /v1/plugins/providers/<provider>/overrides`，body 只允许 `headerOverrides`（`CustomHeaderOverride[]`）与 `bodyOverrides`（`CustomBodyOverride[]`），至少提供一个字段；省略的字段保留已存值（局部更新），传 `[]` 清空该字段。未知顶层键、非数组、类型错误、`headerOverrides[].value` 含脱敏占位符 `***` 或非法 body override（未知 `op`、缺少必需 `path`/`from`/`to`/`match`）都在授权前 400；合法值会 trim、丢弃不可执行的 header 行并归一化 `op`，重复的 reasoning 映射源报错。响应 `{ "provider": "...", "headerOverrides": [...], "bodyOverrides": [...] }`，其中鉴权命名（`Authorization`、`X-Api-Key`、`Cookie` 等）的 `set` 值统一显示为 `***`。这些覆盖在请求进入 Bun 插件宿主之前生效（对话、非对话共享端点与模型连通性测试一致），CLI 接管渠道若已有 provider 级 `customHeaders`，渠道级 `headerOverrides` 先作为基线、CLI provider 级行追加在后。成功写入后清空插件 Provider 列表缓存。人类可读输出 `provider` / `header overrides: N`（逐行 `[i] set Name = Value`、`delete Name`、`rename/copy From -> To`）/ `body overrides: N`（逐行 `[i] <op> <path> = <value>` 等）。
- `plugin provider-transform-options <provider> (--json-body <path|-> | --clear)`（L1，`plugin.provider.transform_options`）设置或清空单个插件渠道的请求转换选项：`--json-body` 读取 JSON 对象文件或 `-`（stdin），`--clear` 发送 `{}` 清空，两者恰好给一个（否则本地退出码 2）。请求 `PUT /v1/plugins/providers/<provider>/transform-options`，body 只允许 `forceArrayInstructions` / `forceArrayInputs` / `forceArrayStop` / `replaceDeveloperRoleWithSystem`（布尔）与 `reasoningEffortMapping`（`[{ "from": "...", "to": "..." }]`，仅允许 `from` / `to` 键）；未知顶层键或映射键、类型错误、空对象（等价清空）、重复的映射源（大小写不敏感）都在授权前 400；映射项会 trim 并丢弃空行。返回 `{ "provider": "...", "transformOptions": {...} }`（归一化后的选项；全空表示已清除）。配置 `reasoningEffortMapping` 时，网关同时把 `preserveReasoningEffort` 视为启用，避免上游请求体里的 reasoning effort 被剥离；转换选项先于 body overrides 应用，同样在 Bun 宿主之前生效。成功写入后清空插件 Provider 列表缓存。人类可读输出 `provider` / `transform options: <enabled 布尔项或 (none)>` / `reasoning mapping: <from -> to 列表或 (none)>`。
- `plugin bun-status` / `plugin bun-probe <path>` 只读：分别查看当前 Bun 运行时来源与探测任意可执行文件；`plugin bun-ensure` 会下载/校验托管 Bun（L1，需要授权）。
- `plugin host-status` 查看 Bun 宿主进程；`plugin host-restart` 是 L1 可逆写操作，会中断进行中的插件请求。
- `plugin pages` 返回已启用插件的自定义页面清单（`pluginId`、`pageId`、`title`、`entryFile` 等），不签发页面 token。
- `plugin tools` 返回已启用 Provider 插件通过 `tool` 钩子导出的工具清单，以及本机网关的 Streamable HTTP MCP 端点：`endpointUrl`（`/mcp/plugins`）、`aliasUrl`（`/mcp/magpie/tools`）、`gatewayRunning`、`mcpServerId` 和 `tools[]`（含 `mcpName`、`toolName`、`inputSchema`）。没有启用的 Provider 插件时返回空表且不会拉起 Bun。
- `plugin providers` / `GET /v1/plugins/providers` 会缓存宿主 `providers` RPC 的结果 60 秒，可能返回最多约 60 秒前的模型/渠道列表；Provider 选项、自动签到、账号策略、渠道标签（`tags`）、渠道请求覆盖（`headerOverrides` / `bodyOverrides`）与转换选项（`transformOptions`）不进入该缓存，每次读取都会从数据库重新合并（未配置时分别为 `[]`、`[]` 与全默认对象）。`GET /v1/plugins/providers`（含 `refresh-models` 响应）每行的 `headerOverrides` 中，鉴权命名（`Authorization`、`X-Api-Key`、`Cookie` 等）的 `set` 值在响应中掩码为 `***`，非鉴权头保持明文；显式配置的认证头覆盖在运行时照常透传生效，只是读取时脱敏，回写 `***` 会被 400 拒绝。安装/卸载/更新/启停/重载/重排插件、修改插件选项或 Provider 选项、登录/登出、保存插件设置与重启 Bun 宿主都会主动清空该缓存；卸载插件会清理由该插件独占 Provider 的请求覆盖与转换选项。需要立即重新探测时用 `aitoolbox plugin refresh-models`（L1，刷新全部）；`POST /v1/plugins/providers/<provider>/refresh-models` 只是授权摘要按该 Provider 展示，实际同样重建全部 Provider 的列表。
- `plugin sync-tools-mcp`（L1）在中央 MCP 管理里创建或刷新 HTTP server `ai-toolbox-plugins`，指向当前网关端口并触发 MCP 同步，返回 `{ "mcpServerId": "..." }`。网关端口变化后重新执行即可刷新。
- `plugin actions` / `plugin panels` 分别返回已启用插件声明的 `magpie.actions` 菜单动作与 `magpie.panels` 内嵌面板注册表；只返回启用插件，不返回 token。
- `plugin hooks` 返回异步 `magpie.hooks` 的诊断（`calls`、`failures`、`avgMillis`、`lastOutcome`、`lastBytes`）。Bun 宿主未运行时直接返回空表，不会为了诊断拉起进程。
- `plugin tasks list` / `get <id>` / `runs <id> [--limit 30]` / `cron-preview <expr> [--count 5] [--timezone <TZ>]` 是 L0 只读：分别列出全部任务、读取单个任务、读取最近运行记录（默认 30 条，服务端上限 200；磁盘上每个任务只保留最近 50 条）与预览 cron 下一次运行时间。`list --json` 每项有两个 id：`id` 是宿主数据库中的任务 UUID，所有任务实例命令（`get` / `runs` / `set` / `delete` / `duplicate` / `run` / `stop` / `action` / `runs-clear`）以及 Bridge 全部用它；`pluginTaskId` 只是清单/动态任务的逻辑标识（`source=script` 时为 `null`），**不能**当作 CLI 参数，否则会得到 `not_found`。`source` 为 `script` / `manifest` / `dynamic`；`lastStatus` 为 `running` / `success` / `failed` / `skipped` / `cancelled`（未运行过为 `null`；运行中的任务由宿主覆盖为 `running`）。任务视图只含 `savedSecrets` 键存在标记，不返回密钥明文。
- 参数校验分两层：CLI 在读取发现文件、连接控制面前做本地校验，失败退出码 `2`（clap 解析错误或 `validate_plugin_tasks_command`），例如空 id / action id / 脚本 id / source / 输出路径、`create` 无 `--json-body` 时缺少 `--script-id` 或 `--name`、`--timezone` 未配合 `--cron`、`--cron` 与 `--interval` 同时出现、`--enable` 与 `--disable` 同时出现、`set` 没有任何修改项、`--proxy-mode` 不是 `inherit|system|direct|profile`、`--proxy-mode profile` 缺少非空 `--proxy-id`、未传 `--proxy-mode` 或 `--proxy-mode` 非 `profile` 却传 `--proxy-id`、`--proxy-id` 为空、`--domain` 与 `--clear-domains` 同时出现、`--value` / `--secret-env` 格式错误或环境变量未设置/为空、`--secret-stdin` 为空或与 `--json-body -` 同时读 stdin、`scripts patch` 没有修改项、`scripts preview` 三个来源不是恰好一个、`--values-json -` 与 `--file -`/`--json-body -` 冲突、`notify set` 没有修改项、`notify test` 的 channel / channel-id 为空、`notify send` 同时给 `--body` 与 `--body-stdin`、`--body-stdin` 与 `--json-body -` 同时读 stdin、无 `--json-body` 时既没有 `--title` 也没有 `--body`/`--body-stdin`、合并后 `title` 与 `body` 同时为空、`captcha set` 没有任何修改项、`--proxy-mode profile` 缺少 `--proxy-profile-id`、`--proxy-mode inherit|system|direct` 带非空 `--proxy-profile-id`、`--proxy-profile-id` 为空、`--proxy-mode` 不是 `inherit|system|direct|profile`、`captcha test` 的 `--service-id` 为空、`captcha service add/update` 的 `--name` 或 `--base-url` 为空、`--timeout-secs` 不在 `10..=180`、`--preset` 不是 `flaresolverr|custom`、`--api-key-env` 与 `--api-key-stdin` 同时出现、`--api-key-stdin` 与 `--json-body -` 同时读 stdin、`--api-key-env` 指向的环境变量未设置或为空、`service update` 的 `<SERVICE_ID>` 为空或没有任何修改项、`--clear-api-key` 与 `--api-key-env` / `--api-key-stdin` 同时出现、`--json-body` 含 `clearApiKey: true` 又与显式 `--api-key-env` / `--api-key-stdin` 同时出现、`service delete` 的 `<SERVICE_ID>` 为空、`service reorder` 没有任何 id 或 id 为空/重复（`captcha` 系列没有任何明文 `--api-key` 参数）、`page-policy` 的 plugin id 为空、`page-policy set` 既没传 `--allow-external-csp` 也没传 `--allow-same-origin`。服务端校验失败返回 400，CLI 退出码 `5`，例如 `runs --limit` 越界 `1..=200`、`timeoutSecs` 越界 `1..=300`、`interval` 越界 `1..=43200`（分钟）、`maxRetries` 越界 `0..=5`、`retryDelayMinutes` 越界 `1..=180`、`jitterMinutes` 越界 `0..=60`、cron 不是合法 5 段表达式、非法 IANA 时区、未知字段、类型错误或空 body；`notify send` 的 `title` >120 字符、`body` >2000 字符、两者同空或 `data` 非对象/超过 32 KiB；`captcha` 的 `timeoutSecs` 越界 `10..=180`、`baseUrl` 非 `http(s)` 或含空白、字符串字段含 `***`、`preset` 不是 `flaresolverr|custom`、`proxySelection` 非对象/含未知键/类型错误、`mode` 未知、`profile` 缺少非空 `proxyId`、`inherit`/`system`/`direct` 带非空 `proxyId`、所选 profile 不存在/已停用、`services` 超过 20 个/出现空对象数组项/启用服务未启用任何能力/启用且引用 `{{apiKey}}` 却未配置密钥、保存后全局 `enabled` 却没有启用服务、单服务 `id`/`name`/`baseUrl`/`timeoutSecs`/`preset`/`apiKey` 非法、`service add` 服务数已达 20 或 id 已存在、`service update` 的 body 的 `id` 与路径 id 不一致、`service delete` 在全局 `enabled` 时删除最后一个启用服务、`service reorder` 的 `serviceIds` 非数组/空/含空白或重复 id 或与当前服务 id 集合不完全一致、`captcha test` 的 `serviceId` 为空串/空白，或未传 `draftPatch` 时 `serviceId` 不存在；`page-policy` 无头单端口下尝试开启 `allowSameOrigin`。不存在的任务/脚本/源任务/插件在授权前返回 404，同样走退出码 `5`；已存在路径上的错误方法返回 405 `method_not_allowed`。
- **密钥安全传递**：任务与脚本的密钥只能通过 `--secret-env KEY=ENV_VAR`（从环境变量读取，环境变量必须存在且非空）、`--secret-stdin KEY`（从 stdin 读取，只裁掉末尾 CR/LF，空值退出码 `2`）或 `--json-body <path|->`（文件或 stdin 中的 JSON 对象）传入；**绝不要把明文密钥写进 argv、日志、聊天或提交**。`--secret-stdin` 与 `--json-body -` 不能同时使用（两者都读 stdin）。脚本预览复用已有任务密钥用 `--source-task-id <TASK_ID>`，明文只在后端内存中参与本次预览，不会返回或写日志。
- `plugin rate-limit list|get|set|reset` 管理渠道限流（同时支持插件 Provider 的 `providerId` 与自定义渠道的 `custom-*`）：`list` 是 L0，返回 `{ "statuses": { "<channelId>": ChannelRateLimitStatus } }`（只含已配置有效限流的渠道）；`get <channel-id>` 是 L0，返回单个 `ChannelRateLimitStatus`（自定义渠道不存在返回 404；插件 Provider 未配置时返回空配置状态）；`get` / `list` 的人类可读输出会展示渠道默认层与每条模型规则的摘要（`modelIds` 以逗号拼接，如 `model gpt-5.4, claude-opus-4-6: ...`），以及 `models[]` 的实时状态（每个模型一条）。`set <channel-id>` 是 L1（`plugin.channel.set_rate_limit`）：`--clear` 发送 `null` 清空配置，否则至少给一个限流参数（含 `--model-rules-json`），body 只允许 `scope`（`channel` / `per_credential`）、`windowMode`（`fixed` / `sliding`）、`rpm`、`rph`、`rpd`、`tpm`、`maxConcurrent`、`queueSize`、`queueTimeoutMs`、`modelRules`；**没有 `rps`**。`--model-rules-json <JSON>` 传入按模型叠加的规则数组（例如 `'[{"modelIds":["gpt-4","claude-opus-4-6"],"scope":"per_credential","rpm":5,"maxConcurrent":2}]'`），每项只允许 `modelIds` 与同一组限流字段：`modelIds` 必须是非空字符串数组，每个模型 id 去空白后非空、不含控制字符，规则内大小写不敏感去重保序，不同规则之间不允许出现相同模型 id（大小写不敏感，报 `Duplicate rate limit modelId '...'`）；同一条规则列出的多个模型套用相同限流参数，但运行时每个模型各自独立计数、互不共用配额（桶键按命中的具体模型 `model:<modelId>` / `model:<modelId>|<credential-key>`）；规则的 `queueSize` / `queueTimeoutMs` 需要该规则自己的 `maxConcurrent`；每条规则至少配置一个有效限流维度。任何未知键（含旧 `modelId` 字段）、非法枚举、负数、浮点、非整数、空 `modelIds` / 空模型 id / 跨规则重复模型 id、空规则或 `queueSize` / `queueTimeoutMs` 缺少 `maxConcurrent` 都在授权前返回 400（`0` 归一化为未设置），`custom-*` 渠道不存在在授权前返回 404；返回 `{ "channelId": "...", "rateLimit": <归一化配置或 null> }`。模型规则与渠道模型列表是软绑定：增删改模型、自动同步或刷新模型不会阻断保存，也不会自动删除 `modelRules`。`reset <channel-id>` 是 L1（`plugin.channel.reset_rate_limit`）：可选 `--subject <subject-key>` 只重置单个 subject（省略则重置整个渠道；模型规则桶的 `subjectKey` 形如 `model:<modelId>` 或 `model:<modelId>|acct:...` / `model:<modelId>|key:...`，可单项重置），body 只接受空、`null`、`{}` 或 `{ "subjectKey": "..." }`（未知键、非字符串或空白 `subjectKey` 在授权前 400）；返回 `{ "channelId": "...", "reset": true }`。响应全部经过 `redacted`。CLI 在读取发现文件前本地校验空 id、空 subject、非法 `--scope` / `--window-mode`、`--model-rules-json` 非空且为合法 JSON 数组、`set` 没有任何修改项或 `--clear` 与其它参数同时出现（退出码 `2`）。
- `plugin tasks create` 是 L1（`plugin.task.create`）：从已保存的 `.task.js` 脚本创建任务实例。无 `--json-body` 时 `--script-id` 与 `--name` 必填且非空；`--json-body` 作为基础 JSON 对象，显式 flags 覆盖同名字段。`--description`、`--cron <5 段表达式>`（可配 `--timezone <IANA 时区>`，`--timezone` 必须配合 `--cron`）、`--interval <分钟>`（与 `--cron` 互斥）、`--timeout-secs <1..=300>`、`--disabled`（发送 `enabled:false`）、`--notify-allowed true|false`、`--notify-on-failure true|false`、`--max-retries <0..=5>`、`--retry-delay-minutes <1..=180>`、`--jitter-minutes <0..=60>`（在计划时间前后随机偏移 ±N 分钟，`0` 表示准点执行，越界在授权前 400）、`--proxy-mode inherit|system|direct|profile` 与 `--proxy-id <PROXY_ID>`（单任务独立代理：`inherit` 继承全局应用代理并受插件 `followAppProxy` 约束，`system` 跟随系统代理，`direct` 直连，`profile` 使用代理池中的指定 profile 且必须同时给非空 `--proxy-id`；非 `profile` 模式不允许 `--proxy-id`）、可重复 `--domain <HOST>`、可重复 `--value KEY=VALUE`（VALUE 先按 JSON 解析，失败则按字符串）、`--secret-env` / `--secret-stdin` 与 `--json-body` 合并为请求体。服务端先校验 16 个允许字段（`scriptId` / `name` / `description` / `schedule` / `timeoutSecs` / `enabled` / `notifyAllowed` / `notifyOnFailure` / `maxRetries` / `retryDelayMinutes` / `jitterMinutes` / `domains` / `values` / `secrets` / `clearSecrets` / `proxySelection`），再确认脚本存在（不存在 404，不弹窗），然后进入桌面授权；审批摘要包含任务名、脚本名与脚本 id。省略字段使用脚本默认值：`schedule` / `timeoutSecs` / `notifyAllowed` 取脚本默认，`enabled=true`、`notifyOnFailure=true`、`maxRetries=0`、`retryDelayMinutes=10`、`jitterMinutes=0`、`description=""`、`proxySelection` 省略时继承全局应用代理（视图返回 `{ "mode": "inherit" }`，存储为未设置）；`domains` 为空时继承脚本的 `domains`。返回脱敏后的 `ScheduledTaskView`。
- `plugin tasks set <id>` 是 L1（`plugin.task.patch`）：局部更新任务实例。无 `--json-body` 时至少给一个修改 flag，否则本地退出码 `2`；`--json-body` 作为基础 JSON 对象，显式 flags 覆盖同名字段。支持 `--enable` / `--disable`（互斥）、`--cron` + `--timezone` / `--interval`（互斥）、`--timeout-secs`、`--notify-allowed`、`--notify-on-failure`、`--max-retries`、`--retry-delay-minutes`、`--jitter-minutes <0..=60>`（`0` 关闭随机偏移）、`--proxy-mode inherit|system|direct|profile` 与 `--proxy-id <PROXY_ID>`（单任务独立代理，规则同 create；`inherit` 清除任务级覆盖并重新继承全局应用代理，`profile` 必须同时给非空 `--proxy-id`）、`--name`、`--description`、`--domain`（整体替换）/ `--clear-domains`（发送 `domains: []`，两者互斥）、`--value KEY=VALUE`、`--secret-env`、`--secret-stdin`、可重复 `--clear-secret KEY`（发送 `clearSecrets`）。服务端 PATCH 只接受 15 个字段且空对象 400；未知键、类型错误、越界、非法 cron/时区都在授权前 400。**`values` 是局部合并**：审批通过后服务端重新读取最新任务，把本次传入的 `values` 合并到最新 `values` 上（key 先 trim、空 key 忽略、值为 `null` 删除该键、其它值插入或覆盖），避免弹窗期间其他修改被旧快照回滚；`--value KEY=null` 用于删除键。合并后脚本/清单声明的 secret 字段值会转入加密存储，`secrets` 中的空字符串不会覆盖旧密钥，只有 `clearSecrets` 才删除。修改 `schedule` 或禁用任务会重置 `retryAttempts`；返回脱敏后的 `ScheduledTaskView` 并重算 `nextRunAt`。
- `plugin tasks delete <id>` 是 L2（`plugin.task.delete`）：body 必须为空、`null` 或 `{}`；先停止运行中的实例，再删除任务、运行记录与加密任务存储，返回 `{ "ok": true, "deleted": true, "id": "<taskId>" }`。`plugin tasks duplicate <id>` 是 L1（`plugin.task.duplicate`）：body 同上；复制出的任务名为 `<原名> (copy)`（截到 100 字符）、默认停用、无 `nextRunAt`，清空运行状态/连续失败/重试次数，保留加密密钥、`values`、`domains`、排期与重试策略，返回新任务的 `ScheduledTaskView`。`plugin tasks runs-clear <id>` 是 L2（`plugin.task.clear_runs`）：body 同上，清空该任务运行记录，返回 `{ "ok": true, "cleared": true, "id": "<taskId>" }`。
- `plugin tasks run <id>` 是 L1（`plugin.task.run`）：立即执行一次（`trigger = manual`）；返回 `{ outcome, task }`。**命令退出码 `0` 只表示 HTTP 调用完成，不代表任务成功**：`outcome.status` 可能是 `success` / `failed` / `cancelled` / `skipped`，必须同时检查 `outcome.status` 与 `outcome.success`。`event` 任务会等待插件页面回传，最多到任务的 `timeoutSecs`（上限 300 秒）；页面未打开或未回传时记为 `skipped`（`level=warning`）。`plugin tasks action <id> <actionId> [--json-body <path|->]` 是 L1（`plugin.task.action`）：运行任务声明的自定义动作，`--json-body` 是可选草稿表单值 JSON 对象（发送为 `draftValues`，只覆盖本次运行）；`host` runner 不支持自定义动作（服务端返回错误）；返回 `{ outcome, task }`。`plugin tasks stop <id>` 是 L1（`plugin.task.stop`）：向运行中的任务发送停止信号；任务已空闲时同样返回成功，避免无意义报错；成功响应是 `{ "id": "<taskId>", "ok": true }`。CLI 对 `run`、`action` 与 `scripts preview` 把本地 socket 超时提高到至少 330 秒（取 `--timeout` 与 330 的较大值），以覆盖任务/预览 300 秒上限。
- `plugin tasks cron-preview <expr> [--count 5] [--timezone <TZ>]` 是 L0：`expr` 必须是 5 段 cron；`--count` 默认 5、服务端范围 `1..=10`（越界 400）；`--timezone` 可选，非空时必须是合法 IANA 时区名（如 `Asia/Shanghai`，由 `chrono-tz` 解析；非法值在授权前 400），省略时按本机本地时区计算。非法 cron 表达式由命令返回 HTTP 200 `{ "valid": false, "nextRuns": [], "error": "..." }`；合法时返回 `{ "valid": true, "nextRuns": [毫秒时间戳...], "error": null }`，`nextRuns` 严格晚于当前时间。
- `plugin tasks scripts list` / `get <id>` / `parse <path|->` / `export <id>` 是 L0；`scripts import <path|->` / `save --json-body <path|->` / `patch <id>` 是 L1；`scripts delete <id>` 是 L2。脚本记录含用户编写的 JavaScript（`scriptBody`），因此 `list` / `get` / `parse` / `import` / `save` / `patch` / `export` 的脚本响应**不经过文本脱敏**（`redact_text` 会把 `ctx.form.token` 之类代码改写坏），脚本记录本身也不保存实例密钥。`import` 与 `parse` 的 `<path|->` 是 `.task.js` 文件路径或 `-`（stdin）；本地读取后 trim 为空退出码 `2`，发送 `{ "rawScript": "..." }`；服务端解析校验（头部标记 `@ai-toolbox-task-plugin` 或兼容 `@agent2api-task-plugin`、id slug、8 种字段类型、`options` 唯一等）失败返回 400；`parse` 只解析不保存，返回 `{ script, rawScript }`；`import` 在授权前先解析校验，再按脚本 id upsert 保存并返回保存后的记录。`save` 要求 `--json-body` 为完整 `TaskScriptRecord` JSON 对象，服务端反序列化并 `validate_and_normalize_script`（id 小写 slug 1–64 字符、名称非空、`defaultSchedule` 合法、`defaultTimeoutSecs` `1..=300`、`scriptBody` ≤ 256 KiB、`domains` ≤ 32 且规范化、`fields` ≤ 64 / `actions` ≤ 16 / `statusFields` ≤ 16 等），校验失败 400，成功返回保存后的记录（`.task.js` 脚本 `domains` 上限 32；`aiToolbox.tasks` 清单任务为 64）。
- `plugin tasks scripts export <id> [--output <PATH>]` 是 L0：返回 `{ "filename": "<id>.task.js", "content": "..." }`；导出只包含声明形状（头部 + 脚本正文），不含实例 `values` / `secrets` / 运行状态，头部标记统一写 `@ai-toolbox-task-plugin`。不给 `--output` 时，人类输出直接打印 `.task.js` 正文（便于重定向）；给 `--output` 时 CLI 在收到响应后把 `content` 写入本地文件：`--json` 仍返回原始 `{ filename, content }`，否则返回 `{ "exportedPath": "<PATH>", "bytes": <N> }`（人类输出 `exported: <PATH> (N bytes)`）。`--output` 为空路径本地退出码 `2`，写文件失败本地退出码 `2`，响应缺少 `content` 时按 `invalid_response` 执行错误退出码 `5`。`scripts patch <id> [--enable | --disable] [--notify-allowed true|false]` 是 L1（`plugin.task_script.patch`）：至少给一项且 `--enable`/`--disable` 互斥（否则本地退出码 `2`），body 只接受 `enabled` / `notifyAllowed`，返回更新后的脚本记录；脚本被禁用后由它创建的实例不会运行。`scripts delete <id>` 是 L2（`plugin.task_script.delete`）：body 必须为空、`null` 或 `{}`，先停止由该脚本创建的运行中实例，再级联删除实例、运行记录与加密任务存储，返回 `{ "ok": true, "deleted": true, "id": "<scriptId>" }`。
- `plugin tasks scripts preview` 是 L1（`plugin.task_script.preview`）：本地必须恰好提供 `--script-id <ID>`、`--file <path|->` 或 `--json-body <path|->` 之一（否则退出码 `2`）；`--file` 读取 `.task.js`（空内容退出码 `2`）并发送 `rawScript`，`--script-id` 发送 `scriptId`，`--json-body` 直接提交预览请求 JSON 对象；可叠加 `--action <actionId>`、`--values-json <path|->`（JSON 对象）与 `--source-task-id <TASK_ID>`；`--values-json -` 不能与 `--file -` 或 `--json-body -` 同时使用（都读 stdin，本地退出码 `2`）。服务端 body 只允许 7 个字段：`scriptId` / `script` / `rawScript` / `actionId` / `values` / `storage` / `sourceTaskId`；`scriptId` / `script` / `rawScript` 必须恰好提供一个（否则 400），`scriptId` 或 `sourceTaskId` 不存在在授权前 404；`script` 对象需通过脚本校验；`actionId` 空串归一为无动作；`values` 禁止 `***`；`storage` 是字符串 map。表单合并顺序为：脚本字段默认值 → 源任务保存的 `values` → 源任务解密后的 `secrets` → 本次显式 `values`；显式 `null`/空串不会清空从源任务继承的 secret 字段。**预览不落库、不真实外发通知**（`ctx.notify.send` 只写预览日志），但 **`ctx.http` 会真实向脚本允许的域名发起请求**（仍受域名 allow-list 与 SSRF 守卫约束），脚本可用 `ctx.task.trigger === "preview"` 区分试跑；`sourceTaskId` 让后端读取并解密任务密钥后只在本进程内存合并，明文不出后端。返回脱敏后的 `{ outcome, storage }`；CLI 本地 socket 超时至少 330 秒。
- `plugin tasks notify get` 是 L0：返回 `{ desktop: { enabled }, channels: [...] }`（已脱敏）。每个渠道包含 `id` / `kind` / `name` / `enabled` / `messageFormat` / `stripMarkdown` / `url` / `hasSecret` / `hasHeaders` / `headerNames` / `chatId` / `apiBase` / `hasBotToken` / `serverUrl` / `group` / `sound` / `hasDeviceKey`；凭据只返回是否存在，不回显明文。
- `plugin tasks notify set [--desktop-enabled true|false] [--json-body <path|->]` 是 L1（`plugin.task_notify.save`）：至少提供 `--desktop-enabled` 或 `--json-body`（否则本地退出码 `2`）；`--json-body` 是局部通知设置 JSON 对象，`--desktop-enabled` 覆盖其中的 `desktop.enabled`。服务端 body 必须是非空对象，只允许 `desktop`（仅 `enabled` 布尔）和/或 `channels`（数组，最多 30 个）；渠道补丁只允许 20 个字段：`id` / `kind` / `name` / `enabled` / `messageFormat` / `stripMarkdown` / `url` / `secret` / `clearSecret` / `headers` / `clearHeaders` / `botToken` / `clearBotToken` / `chatId` / `apiBase` / `serverUrl` / `deviceKey` / `clearDeviceKey` / `group` / `sound`。`kind` 为 `wecom` / `dingtalk` / `webhook` / `telegram` / `bark`（省略时默认 `webhook`）；`id` 命中已有渠道时复用该渠道并保留未传入的加密凭据，空 id 自动生成 `ch-xxxxxxxx`，未知 id 创建新渠道，同一请求内重复 id 报错；`channels` 出现时整体替换渠道列表并清空旧版单渠道配置。凭据字段 `secret` / `botToken` / `deviceKey` 传空字符串或省略时保留旧值，对应 `clear*` 为 `true` 才清除；`headers` 为字符串 map，省略时保留，传入时整体替换（空 map 清空）。`messageFormat` 只接受小写 `markdown`（默认）或 `text`，仅企业微信/钉钉使用；`stripMarkdown` 为布尔（默认 `true`），只在纯文本发送时生效：`true` 会清理 Markdown 块标记、链接/图片、强调/反引号与 `<font>` 标签，`false` 原样发送文本。启用的渠道会校验 URL（WeCom / DingTalk / Webhook）、Telegram 的 `botToken` + `chatId` + `apiBase`、Bark 的 `deviceKey` + `serverUrl`；未知键、类型错误、`messageFormat` 非法、凭据/URL/headers 含脱敏占位符 `***`、空对象或超过 30 个渠道都在授权前 400。审批摘要固定为 `Update scheduled task notification settings`，不回显 URL 或凭据；返回更新后的脱敏设置视图。
- `plugin tasks notify test --channel <CHANNEL> [--channel-id <ID>] [--json-body <path|->]` 是 L1（`plugin.task_notify.test`）：`channel` 必填非空，服务端 trim 小写后只接受 `desktop` / `wecom` / `dingtalk` / `webhook` / `telegram` / `bark`；`channelId` 可选（空白归一为无）；`--json-body` 是可选草稿通知设置补丁（`draftPatch`，与服务端设置补丁同样严格校验，空对象 400），用于测试尚未保存的配置。审批摘要为 `Send test notification to <channel> channel`。测试只联系指定渠道：`desktop` 不需要 `channelId`，会强制启用桌面通知并关闭渠道；其它类型必须提供与已存/草稿渠道匹配且 `kind` 一致的 `channelId`，缺失、不存在或类型不匹配以及发送失败都以 HTTP 200 返回 `{ "channel": "...", "ok": false, "message": "..." }`；成功返回 `{ "channel": "...", "ok": true, "message": "Test notification sent" }`。测试标题固定为 `AI Toolbox task notification test`。
- `plugin tasks notify send [--title <TEXT>] [--body <TEXT> | --body-stdin] [--json-body <path|->]` 是 L1（`plugin.task_notify.send`，`POST /v1/plugins/tasks/notify/send`）：经用户配置的桌面通知与启用渠道发送一条自定义通知。`--title` 与 `--body` 为纯文本；`--body` 与 `--body-stdin` 互斥（clap 冲突，本地退出码 `2`）；`--body-stdin` 从 stdin 读取正文并裁掉末尾 CR/LF（保留内部换行），且不能与 `--json-body -` 同时使用（都读 stdin，本地退出码 `2`）。`--json-body` 作为基础 JSON 对象，显式 `--title` / `--body` / `--body-stdin` 覆盖其中的 `title` / `body`；未给 `--json-body` 时必须至少提供 `--title`、`--body` 或 `--body-stdin`，合并后 `title` 与 `body`（trim 后）不能同时为空，否则本地退出码 `2`。服务端 body 只接受 `title`（字符串）、`body`（字符串）、`data`（JSON 对象），未知字段、类型错误、`data` 为 `null`/数组或载荷校验失败都在授权前 400：`title` trim 后 ≤120 字符、`body` trim 后 ≤2000 字符、二者不能同时为空、`data` 序列化后 ≤32 KiB（省略时补 `{}`）。审批摘要为 `Send notification: <title 去掉控制字符后的前 60 字符>`（title 为空时为 `Send notification`），不回显 body 或 data；返回 `{ "sent": true|false, "channels": ["..."], "errors": ["channel: error"] }`（没有启用渠道或全部失败时 `sent=false`）。人类可读输出展示 `sent` / `channels` / `errors`，无渠道且未发送时提示没有配置或启用通知渠道。
- 定时任务 CF 自动求解（`plugin tasks captcha ...`，`/v1/plugins/tasks/captcha*`，路由与风险分级见 §5）。设置视图统一为 `{ enabled, proxySelection, services }`：`proxySelection` 为 `{ mode, proxyId? }`（仅用于本机连接求解服务 URL 的连接代理，支持 `inherit` / `system` / `direct` / `profile`；`inherit` 时无有效 profile，不覆盖任务出口代理，也不作为模板 `{{proxy}}` 变量），每个 service 含 `id` / `name` / `preset`（`flaresolverr` / `custom`）/ `enabled` / `baseUrl` / `hasApiKey` / `timeoutSecs` / `turnstile` / `cfClearance` / `probe`。API 密钥加密保存，只返回是否存在（`hasApiKey`），绝不回显明文密钥；代理只返回选择的 `mode` / `proxyId`，绝不回显代理 URL 或凭据；模板/自定义头部经 `redacted` 脱敏但纯 `{{apiKey}}` 占位符保留。`services` 按优先级排序（`#1` 最先尝试）。人类可读输出（`get` / `set` / `service *` 通用）先展示全局 `enabled`（enabled/disabled）、`proxy mode`、`proxy profile`（无则 `-`），再展示 `services` 数量与按优先级编号的列表：`#1 <id> <name> [<preset>] enabled=<true|false> capabilities=<turnstile,cf_clearance|none> probe=<true|false> hasApiKey=<true|false> timeout=<N>s baseUrl=<URL>`（无服务时 `services: (none)`）。
- `plugin tasks captcha get` 是 L0（`GET /v1/plugins/tasks/captcha`）：返回上述设置视图与按优先级排序的服务列表；不触发授权、不落库。
- `plugin tasks captcha set [--enabled true|false] [--proxy-mode inherit|system|direct|profile] [--proxy-profile-id <ID>] [--json-body <path|->]` 是 L1（`plugin.task_captcha.save`，`PUT /v1/plugins/tasks/captcha`）：只更新全局开关与连接代理选择（单服务字段已迁入 `captcha service` 子命令）。至少提供一个修改项（否则本地退出码 `2`）；`--enabled` 为显式 `true|false`；连接代理用于本机连接求解服务 URL（不覆盖任务出口代理，也不作为模板 `{{proxy}}` 变量），从「设置 → 网络代理」的代理列表选择：`--proxy-mode` 接受 `inherit` / `system` / `direct` / `profile`（clap `ValueEnum`），`--proxy-profile-id <ID>` 为代理 profile id（只给 `--proxy-profile-id` 而未给 `--proxy-mode` 时视为 `profile`）；`--proxy-mode profile` 必须提供非空 `--proxy-profile-id`，`--proxy-mode inherit|system|direct` 不允许携带非空 `--proxy-profile-id`，`--proxy-profile-id` 为空同样是本地退出码 `2`；所选 profile 支持 HTTP/HTTPS/SOCKS5，服务端校验失败由服务端返回 400。**代理 URL 与凭据不属于 CLI 参数**（没有 `--proxy <URL>`），也不会出现在输出或示例中。`--json-body` 是基础 JSON 对象（非对象或空路径本地退出码 `2`），显式参数覆盖其中的 `enabled` / `proxySelection`；`--proxy-mode inherit` 发送 `proxySelection: { "mode": "inherit" }`（服务端归一为未设置）、`system` 发送 `{ "mode": "system" }`、`direct` 发送 `{ "mode": "direct" }`、`profile` 发送 `{ "mode": "profile", "proxyId": "<id>" }`。服务端 body 只接受 `enabled`（布尔）、`proxySelection`（对象）与 `services`（整数组替换的服务补丁数组，最多 20 项）；`proxySelection` 仅允许 `mode` / `proxyId` 两个键：`mode` 仅 `inherit` / `system` / `direct` / `profile`，`profile` 要求非空字符串 `proxyId`，`inherit` / `system` / `direct` 带非空 `proxyId` 也 400（`proxyId: null` 视作省略），未知嵌套键与类型错误同样在授权前 400；`save_captcha` 在授权前调用 `store::validate_captcha_proxy_selection(&context.db, &selection)` 校验所选 profile 存在且已启用（HTTP/HTTPS/SOCKS5 均可）；`services` 每项必须是至少含一个字段的对象，只允许 `id` / `name` / `preset` / `enabled` / `baseUrl` / `apiKey` / `clearApiKey` / `timeoutSecs` / `turnstile` / `cfClearance` / `probe`，`preset` 仅 `flaresolverr` / `custom`，`timeoutSecs` 为 `10..=180` 的整数，`baseUrl` 必须是无空白 `http(s)://` URL，`apiKey` 非字符串或含 `***` 400（空串保留旧值，`clearApiKey: true` 优先于 `apiKey`，`inherit` 归一为未设置），`turnstile` / `cfClearance` / `probe` 必须为对象，数组超过 20 项或出现空对象项在授权前 400；保存时 store 仍执行最终校验（全局 `enabled` 时至少存在一个启用服务、启用服务至少启用 Turnstile 或 cf_clearance、启用且模板引用 `{{apiKey}}` 时必须有密钥、服务 id 非空且唯一）。审批摘要为 `Update CF auto-solve settings (service: <origins>)`：`<origins>` 是当前设置与本次补丁合并后每个服务所有有效目标 origin（`scheme://host[:port]`，来自 `collect_service_effective_origins` 的 baseUrl 与启用动作 submit/poll 模板及启用 probe 模板 URL，规范化去重，解析失败/为空时回退 `configured service`）按顺序以 `, ` 连接；只标识目标服务，绝不回显路径、查询串、fragment、userinfo、代理地址/凭据或密钥；返回脱敏后的设置视图。
- `plugin tasks captcha test [--service-id <ID>] [--json-body <path|->]` 是 L1（`plugin.task_captcha.test`，`POST /v1/plugins/tasks/captcha/test`）：测试单个求解服务的连接/探测端点；请求 body 为 `{ serviceId?, draftPatch? }`。`--json-body` 是可选草稿设置补丁 JSON 对象（与 `captcha set` 相同的严格 `parse_captcha_settings_patch` 校验，只允许 `enabled` / `proxySelection` / `services` 且必须是非空对象，`{}` 与未知字段 400，非对象或空路径本地退出码 `2`），在请求中包装为 `draftPatch`；`--service-id <ID>` 选择要测试的已存服务（trim 后写入 `serviceId`，为空/空白本地退出码 `2`）；两者可同时提供且语义不变：`--json-body` 只提供 `draftPatch`，`--service-id` 添加/覆盖 `serviceId`；都不传时发送 `{}` 测试已存设置。服务端只接受可选 `serviceId`（非空字符串；空串/空白 400，`null` 视作省略）与可选 `draftPatch`（同 PUT 严格校验，`draftPatch: {}` 与未知字段 400）；`serviceId` 省略时默认测试第一个启用的已存服务，没有启用服务时回退第一个已配置服务（无任何服务时返回 HTTP 200 `{ ok: false, message: "No CF auto-solve service is configured" }`）；`draftPatch` 含 `proxySelection` 时在合并后同样在授权前校验生效的 profile 存在且已启用（HTTP/HTTPS/SOCKS5 均可，已保存但后来被停用/删除的 profile 也会被拦截）；若未传 `draftPatch` 且传了 `serviceId`，授权前确认该服务存在（不存在返回 404，不弹授权框）。连接测试使用合并后生效的 CF 连接代理（`proxySelection`）发起探测请求，不注入模板 `proxy_url`（`{{proxy}}` 为空）；只请求该服务启用 probe 模板指定的地址（如自定义模板 `{{baseUrl}}/balance`、FlareSolverr `{{baseUrl}}/health`）或按模板/JSONPath 语法做静态校验（`probeSkipped: true`，不触网），不落库、不触发求解、不消耗求解额度；未启用时也能测试。审批摘要为 `Test CF auto-solve connection (service: <origins>)`：`<origins>` 取当前存储与 `draftPatch`（若提供）合并后全部有效服务的有效目标 origin（`scheme://host[:port]`，规则同 `captcha set`，绝不回显路径、查询串、fragment、userinfo、代理或密钥）。返回 `{ ok, probeSkipped, serviceId?, errorCode?, message?, balance? }`（`balance` 可含 `balance` / `quotaTotal` / `quotaUsed` / `dailyLimit` / `dailyUsed`）；业务或网络失败通常仍是 HTTP 200 `ok: false`（附 `errorCode` / `message`），只有命令本身失败才是 HTTP 错误。人类可读输出展示 `ok`（yes/no）、`service id`、`probe`（`probeSkipped: true` 时打印 `probe skipped (template/JSONPath syntax validated)`）、`message`、`error code` 与余额各字段。
- `plugin tasks captcha service add [--preset flaresolverr|custom] [--name <NAME>] [--base-url <URL>] [--timeout-secs <SECS>] [--enabled true|false] [--api-key-env <ENV> | --api-key-stdin] [--json-body <path|->]` 是 L1（`plugin.task_captcha.service_add`，`POST /v1/plugins/tasks/captcha/services`）：新增一个求解服务（追加到优先级列表末尾并返回更新后的设置视图）。`--preset` 选择内置模板（`flaresolverr` 自部署 FlareSolverr、`custom` 自定义模板；省略时服务端按 `custom` 处理），允许最小调用 `--preset flaresolverr` / `--preset custom` 或完全不传参数（发送 `{}`）。`--json-body` 是基础 JSON 对象（非对象或空路径本地退出码 `2`），显式 flags 覆盖 `preset` / `name` / `baseUrl` / `timeoutSecs` / `enabled` / `apiKey`；`--name` / `--base-url` 不可为空；`--timeout-secs` 本地校验 `10..=180`。**API 密钥绝不能通过命令行明文参数传入（没有 `--api-key`）**：`--api-key-env <ENV>` 从环境变量读取（trim 后写入 `apiKey`，环境变量未设置或为空本地退出码 `2`），`--api-key-stdin` 从 stdin 读取（裁掉末尾 CR/LF），二者互斥（本地退出码 `2`），且 `--api-key-stdin` 不能与 `--json-body -` 同时使用（都读 stdin，本地退出码 `2`）；`apiKey` 出现在 `--json-body` 中同样支持但不得是脱敏占位 `***`。服务端 body 必须是 JSON 对象，允许空对象或只传 `{ "preset": "flaresolverr" }` / `{ "preset": "custom" }`；只允许 `id` / `name` / `preset` / `enabled` / `baseUrl` / `apiKey` / `clearApiKey` / `timeoutSecs` / `turnstile` / `cfClearance` / `probe`（未知字段 400），`id` 为空串/空白 400（省略时服务端自动生成）、`name` 为空串/空白 400、`preset` 仅 `flaresolverr` / `custom`、`timeoutSecs` 为 `10..=180`、`baseUrl` 必须是无空白 `http(s)://` URL、`apiKey` 非字符串或含 `***` 400、`turnstile` / `cfClearance` / `probe` 必须为对象；服务数已达 20 或指定 `id` 已存在在授权前 400。审批摘要为 `Add CF auto-solve service (service: <origins>)`：`<origins>` 是预设模板叠加本次补丁后所有有效目标 origin（`scheme://host[:port]`，来自 `collect_service_effective_origins`，绝不包含路径、查询、userinfo、代理或密钥）。返回脱敏后的设置视图。
- `plugin tasks captcha service update <SERVICE_ID> [--name <NAME>] [--preset flaresolverr|custom] [--base-url <URL>] [--timeout-secs <SECS>] [--enabled true|false] [--clear-api-key] [--api-key-env <ENV> | --api-key-stdin] [--json-body <path|->]` 是 L1（`plugin.task_captcha.service_update`，`PATCH /v1/plugins/tasks/captcha/services/<percent_encoded_id>`）：局部更新单个服务并返回更新后的设置视图。`<SERVICE_ID>` 非空（否则本地退出码 `2`）；至少提供一个修改 flag 或 `--json-body`（否则本地退出码 `2`）；`--name` / `--base-url` 不可为空，`--timeout-secs` 校验 `10..=180`，`--preset` 同 add。密钥规则同 add：没有明文 `--api-key`；`--api-key-env` 与 `--api-key-stdin` 互斥、`--api-key-stdin` 与 `--json-body -` 互斥；`--clear-api-key`（写入 `clearApiKey: true`）不能与 `--api-key-env` / `--api-key-stdin` 同时使用（本地退出码 `2`），`--json-body` 中 `"clearApiKey": true` 与显式 `--api-key-env` / `--api-key-stdin` 同时出现也本地退出码 `2`；`--api-key-env` 指向的环境变量未设置或为空时本地退出码 `2`。服务端先确认路径 `id` 对应服务存在（不存在返回 404，不弹授权框），再校验 body：必须是非空 JSON 对象、只允许与 add 相同的 11 个字段，若 body 带 `id` 且与路径 `id` 不一致返回 400；`id` / `name` 空串/空白、`preset` / `timeoutSecs` / `baseUrl` / `apiKey` 非法、`turnstile` / `cfClearance` / `probe` 非对象都在授权前 400。审批摘要为 `Update CF auto-solve service (service: <origins>)`：`<origins>` 是当前服务与本次补丁合并后所有有效目标 origin（`scheme://host[:port]`，来自 `collect_service_effective_origins`，绝不包含路径、查询、userinfo、代理或密钥）。返回脱敏后的设置视图。
- `plugin tasks captcha service delete <SERVICE_ID>` 是 L2（`plugin.task_captcha.service_delete`，`DELETE /v1/plugins/tasks/captcha/services/<percent_encoded_id>`）：删除一个求解服务（不发送请求体）；`<SERVICE_ID>` 为空本地退出码 `2`。服务端先确认服务存在（不存在返回 404，不弹授权框）；若全局 `enabled == true` 且该服务是当前唯一的启用服务，在授权前返回 400（提示先关闭 CF 自动求解或启用其它服务，避免弹出无意义的 L2 审批窗）。审批摘要为 `Delete CF auto-solve service '<name>'`（只含服务名，不含 URL/密钥/代理）；返回删除后的脱敏设置视图。
- `plugin tasks captcha service reorder <SERVICE_ID>...` 是 L1（`plugin.task_captcha.service_reorder`，`PUT /v1/plugins/tasks/captcha/services/reorder`）：按给定顺序重排全部服务的优先级（`#1` 最先尝试）。至少提供一个 id（clap `required`），id trim 后不能为空或重复（否则本地退出码 `2`）；发送 `{ "serviceIds": ["id1", "id2", ...] }`。服务端 body 只允许 `serviceIds`（字符串数组，未知字段 400），必须是非空数组、trim 后无空白/重复 id；且 `serviceIds` 必须与当前已配置服务的 id 集合完全一致（缺失或多余返回 400，不修改任何服务）。审批摘要为 `Reorder CF auto-solve services (<count>): <name1>, <name2>, ...`（只含服务数量与名称，不含 URL/密钥/代理）；返回重排后的脱敏设置视图。
- `plugin page-policy get <pluginId>` 是 L0（`GET /v1/plugins/<percent_encoded_pluginId>/page-policy`）：读取单个已安装插件的页面 CSP 外链声明与页面策略，返回 `PluginPagePolicyView`：`pluginId`、`pageCsp`（`scriptSrc` / `connectSrc` / `imgSrc` / `frameSrc` 四个数组）、`hasDeclaredPageCsp`、`allowExternalCsp`、`allowSameOrigin`、`effectiveAllowSameOrigin`、`isolatedOrigin`、`isolatedOriginReason`。`effectiveAllowSameOrigin` 是 `allowSameOrigin && isolatedOrigin` 的实际生效值；插件不存在在授权前返回 404。人类可读输出列出 plugin / external csp / same origin / effective same origin / isolated origin / isolated reason 与声明的 CSP 指令。`plugin page-policy set <pluginId> [--allow-external-csp true|false] [--allow-same-origin true|false]` 是 L1（`plugin.page_policy.save`，`PUT /v1/plugins/<percent_encoded_pluginId>/page-policy`）：body 只包含显式传入的开关（`allowExternalCsp` / `allowSameOrigin`，布尔），至少传一个开关且 plugin id 非空（否则本地退出码 `2`）。服务端只接受 `allowExternalCsp` / `allowSameOrigin` 两个布尔字段且至少一个（未知键、非布尔、空对象在授权前 400），插件不存在在授权前 404；无头单端口或 `AI_TOOLBOX_PLUGIN_ORIGIN` 与 `AI_TOOLBOX_PUBLIC_URL` 同源（`isolatedOrigin=false`）时，试图开启 `allowSameOrigin: true` 在授权前返回 400（提示配置 `AI_TOOLBOX_PLUGIN_PORT` 或异源 `AI_TOOLBOX_PLUGIN_ORIGIN`），CLI 退出码 `5`；`allowExternalCsp` 仅在插件声明了非空 `aiToolbox.pageCsp` 时生效。保存成功立即吊销该插件已签发的旧页面 token，下次打开页面按新策略重签；返回更新后的 `PluginPagePolicyView`。
- `plugin tasks list --json` 的单项关键字段（`values` 只含非密钥值，密钥只给 `savedSecrets` 键存在标记；`notifyOnFailure` / `maxRetries` / `retryDelayMinutes` / `consecutiveFailures` 为失败告警与重试状态；`jitterMinutes` 为调度随机偏移分钟数，默认 `0`；`proxySelection` 为任务级代理选择，始终存在，无显式配置时为 `{ "mode": "inherit" }`；人类可读输出对非 `inherit` 任务额外显示 `proxy=<mode|profile:id>`）：

  ```json
  {
    "id": "3a5c...",
    "pluginTaskId": "checkin",
    "scriptId": null,
    "source": "manifest",
    "runner": "sandbox",
    "enabled": true,
    "schedule": { "kind": "cron", "expr": "0 9 * * *", "timezone": "Asia/Shanghai" },
    "timeoutSecs": 60,
    "notifyAllowed": true,
    "notifyOnFailure": true,
    "maxRetries": 2,
    "retryDelayMinutes": 10,
    "jitterMinutes": 10,
    "proxySelection": { "mode": "inherit" },
    "consecutiveFailures": 0,
    "lastStatus": "success",
    "nextRunAt": 1760000000000,
    "savedSecrets": { "token": true },
    "statusSummary": { "balance": "42" }
  }
  ```
- 插件 Agent 的 `collectSessionUsage` 按 `{ records, nextCursor, done }` 分页采集（`cursor` 首轮 `null`、`pageSize` 当前固定 2000，单页硬上限 5000）：整轮复用同一个 JS 模块与 Reader worker，单页 15 秒、同步总预算 60 秒、重建预扫描 300 秒、最多 200 页。只读采集在网关写锁之外执行，不阻塞内置 CLI 或手动同步；后台 60 秒同步在上一轮插件采集未完成时只跳过插件部分。任一截断轮保持账本 `pending` 并在下次继续，不会推进水位。
- `plugin api-keys` 管理插件网关 API 密钥（桌面「插件 → API 密钥」工作台）。验证**默认关闭**，关闭时网关的 `/plugin/<provider>` 路由不校验密钥；`auth --enabled true` 打开后，这些路由的模型列表与推理请求必须携带有效密钥（`GET`/`HEAD` 探活端点除外）。`list` / `get` / `usage` / `limit-status` 是 L0；`auth`、`network`、`create`、`update`、`enable` / `disable`、`reset-rate-limit`（`plugin.api_key.reset_rate_limit`）、`ip-bans policy` / `ip-bans ban` / `ip-bans unban` / `ip-bans clear`（`plugin.api_key.set_ip_ban_policy` / `plugin.api_key.ban_ip` / `plugin.api_key.unban_ip` / `plugin.api_key.clear_ip_bans`）是 L1；`rotate` / `delete` 是 L2；`ip-bans list` 是 L0。创建与轮换**永远不返回明文密钥**：CLI 只显示 `keyPreview`（如 `sk-atb-••••••••abcd`）并提示用户到桌面端查看/复制完整密钥；HTTP 响应同样只有脱敏后的 `item`。
- **非本机访问与来源 IP 白名单是两套独立限制**：`network --allow-remote true` 把网关监听从 `127.0.0.1` 切到 `0.0.0.0`（运行中会热重启），`false` 切回回环；它**强绑定开启密钥验证**——当前 `authEnabled=false` 时服务端在授权弹窗前返回 400，不会先弹窗再失败。关闭密钥验证时后端会自动把 `allowRemote` 归零并切回 `127.0.0.1`。`network` 的 `--allow-remote` / `--allow-ip` / `--clear-ips` 至少给一个，否则本地退出码 2。`--allow-ip` 可重复，接受单个 IP 或 CIDR（如 `192.0.2.0/24`、`fd00::/8`，主机位会规范化为网络地址）；`--clear-ips` 清空全局白名单（空表示允许任意远程来源）。全局白名单作用于所有远程连接；每条密钥还可以有自己的 `--allow-ip` 白名单（`create` / `update`），为空表示不额外限制。**回环连接始终豁免**，两类白名单都不会把本机锁在外面。控制面本身仍只绑定 `127.0.0.1`，非本机访问开关只放开网关的 `/plugin/*` 路由；非本机 `/plugin/*` 在验证关闭时返回 403 `remote_auth_required`，`GET /health` 对任何来源都是 200，插件工具 MCP 端点只接受回环连接（非本机 403 `loopback_only`），其他网关路由（包括 WebSocket 升级）返回 403 `remote_route_forbidden`。`/plugin/*` 的 `GET`/`HEAD` 探活端点不校验密钥，但仍受全局 IP 白名单限制。人类可读输出会展示 `allow remote`、当前监听地址（`0.0.0.0:<port>` / `127.0.0.1:<port>`）、全局白名单与局域网接入地址；单条密钥行显示 `ips=`。
- `--channel <id>` 可重复或用逗号分隔，限定该密钥只能调用这些渠道（省略表示全部渠道）；`update` 的 `--clear-channels` 清空限制。被停用的密钥在验证开启时，需要鉴权的端点一律返回 401 `invalid_api_key`（不会泄露“未知 / 停用”的区别），直连路由的模型列表与推理调用未授权渠道返回 403 `api_key_channel_forbidden`；内置模型路由同样按键过滤 target（全部被排除时 403 `api_key_channel_forbidden`），模型目录只保留仍有渠道可用的 target 在允许渠道内的路由。非本机来源不在全局白名单内或不在该密钥白名单内，均返回 403 `api_key_ip_forbidden`。`create --disabled` 直接创建停用密钥；`update` 至少给一个修改项，否则本地退出码 2。`usage --range` 支持 `today` / `last_7_days` / `last_30_days` / `all`（默认 `all`，未知值服务端 400），返回请求数、成功数、输入/输出/缓存 token、总费用与按模型/渠道的拆分。
- **模型渠道范围与 MCP 工具权限**：`--channel-scope` 与 `--tool-scope` 只接受 `all`（不限制）/ `selected`（仅允许列表内项）/ `none`（全部禁止）。`--channel <id>` 与 `--tool <MCP_TOOL>` 都可重复或用逗号分隔；`--tool` 条目会 trim 并拒绝空白（本地退出码 2）。组合校验（全部在本地、发起 HTTP 请求前以退出码 2 拒绝）：`--channel-scope all|none` 与 `--channel` 同时出现、`create --channel-scope selected` 未给 `--channel`；`--tool-scope all|none` 与 `--tool` 同时出现、`create --tool-scope selected` 未给 `--tool`。只给 `--channel`（不带 `--channel-scope`）保持旧行为只发送 `allowedChannelIds`；只给 `--tool`（不带 `--tool-scope`）自动发送 `toolScope: "selected"` 与 `allowedToolNames`。`update` 的 `--clear-channels` 与 `--channel-scope` 互斥（仍发送 `allowedChannelIds: []`），`--clear-tools` 与 `--tool` / `--tool-scope` 互斥并发送 `toolScope: "all"` 与 `allowedToolNames: []`；`update --channel-scope selected` / `--tool-scope selected` 不带对应列表时只发送范围字段。人类可读输出（`list` 行 `channels=... tools=...`，`get` / `create` / `update` 的 `channels:` 与 `tools:` 行）会展示渠道范围与工具范围（`all` / `none` / 逗号分隔的 id 或工具名）；`--json` 原样透传服务端 JSON。创建仅开放搜索工具的 API 密钥示例：

  ```bash
  aitoolbox plugin api-keys create --name search-only --channel-scope none --tool web_search,web_fetch
  ```
- **密钥限流与总额度**：`POST /v1/plugins/api-keys` 与 `PUT /v1/plugins/api-keys/:id` 还接受 `rateLimit`、`maxTotalCostUsd` 与 `maxTotalRequests`（与既有字段共用同一白名单，未知键在授权前 400）。`rateLimit` 只能是 `null`（创建等价未配置、更新保持原值）或只含 `windowMode`（`fixed` / `sliding`，缺省 `fixed`）、`rpm`、`rph`、`rpd`、`tpm`、`maxConcurrent`、`queueSize`、`queueTimeoutMs` 的对象（数值均为非负整数，`rpm` / `rph` / `rpd` / `tpm` / `queueTimeoutMs` 为 u64，`maxConcurrent` / `queueSize` 为 u32；**严禁 `rps`、`scope`、`modelRules` 与任何未知键**；`queueSize` / `queueTimeoutMs` 需要 `maxConcurrent`）；对象经 `normalize_api_key_rate_limit_config` 校验与归一化，`{}` 或全 0 归一为空配置（更新时清除已存限流，创建时保持未配置）。`maxTotalCostUsd` 接受非负十进制字符串或 JSON 数字（负数、非法字符串、布尔/数组/对象在授权前 400），归一化去掉尾部 0；`""`、`"0"`、`0` 归一为 `""`（更新时清除总额度，创建时保持未配置）。`maxTotalRequests` 只接受非负 JSON 整数（负数、浮点、字符串、布尔 400），`0` 在更新时清除总额度。`null` 或缺省表示保留原值。`GET /v1/plugins/api-keys/:id/rate-limit`（L0）返回 `PluginApiKeyLimitStatus`（`apiKeyId` / `configured` / `exhausted` / `rateLimitConfig` / 实时 `rateLimit` 含 `overall` / `totalCostUsd` / `maxTotalCostUsd` / `costQuotaExhausted` / `totalRequests` / `maxTotalRequests` / `requestQuotaExhausted`），密钥不存在在授权前 404；`POST /v1/plugins/api-keys/:id/rate-limit/reset`（L1，`plugin.api_key.reset_rate_limit`）body 只接受空、`null` 或 `{}`（未知字段或其它形状在授权前 400），密钥不存在在授权前 404，审批后只调用 `plugins_reset_api_key_rate_limit`，返回 `{ "id": "<id>", "reset": true }`。已知路径上的错误方法返回 405 `method_not_allowed`，多余路径段或未知形状返回 404；响应全部经过 `redacted`。CLI 对应参数：`create` / `update` 的 `--max-total-cost-usd <USD>`、`--max-total-requests <N>`、`--window-mode fixed|sliding`（本地校验枚举，非法退出码 2）、`--rpm` / `--rph` / `--rpd` / `--tpm` / `--max-concurrent` / `--queue-size` / `--queue-timeout-ms`；`update` 额外支持显式清除标志 `--clear-max-total-cost-usd`（发送 `maxTotalCostUsd: ""`）、`--clear-max-total-requests`（发送 `maxTotalRequests: 0`）与 `--clear-rate-limit`（发送 `rateLimit: {}`），分别与对应设置参数互斥（clap 冲突，退出码 2）。`create` 只写入显式传入的字段，`rateLimit` 对象只包含传入的键；**没有 `--rps` 参数**。`limit-status <id>` 调用 `GET /v1/plugins/api-keys/:id/rate-limit`；`reset-rate-limit <id>` 调用 `POST .../rate-limit/reset`（body `{}`）。人类可读输出：`list` / `get` / `create` / `update` 仅在已配置时追加限流与总额度摘要（列表行 `rate-limit=window=sliding rpm=10 maxConcurrent=2 max-cost=$10 max-requests=100`；详情行 `rate limit:` / `max cost:` / `max requests:`）；`limit-status` 展示 key、configured / exhausted 状态、限流配置、实时 `overall` 计数以及 `cost` / `requests` 用量与上限（超额标注 `[exhausted]`）；`reset-rate-limit` 输出 `key: <id>` 与 `reset: yes`。`--json` 原样透传服务端响应。
- **密钥过期与模型白名单**：`POST /v1/plugins/api-keys` 与 `PUT /v1/plugins/api-keys/:id` 还接受 `expiresAt`（RFC3339 字符串或 `null`，后端规范化为 UTC 秒精度 RFC3339；创建时缺省/`null`/空白表示永不过期，更新时缺省保留原值而 `null` 或 `""` 表示清除）与 `allowedModels`（字符串数组；条目 trim、转小写并保序去重，空数组表示清除模型限制）。非法 `expiresAt`（非 RFC3339）或非字符串/含空串条目/非字符串条目的 `allowedModels` 在授权前 400；`allowedModels` 的 `null` 或缺省保留原值。CLI 对应参数：`create` / `update` 的 `--expires-at <RFC3339>` 与 `--allowed-models <MODEL>`（可重复或逗号分隔，`prefix*` 表示前缀匹配）；`update` 额外支持 `--clear-expires-at` 与 `--clear-allowed-models`（分别发送 `expiresAt: ""` 与 `allowedModels: []`，与对应设置参数互斥）。空 `--expires-at` 或空模型条目在本地校验阶段以退出码 2 拒绝。网关行为：过期密钥使用返回 401 `api_key_expired`（不泄露给停用/未知，且**不计入** IP 暴力枚举失败）；模型不在白名单的推理/非对话请求返回 403 `api_key_model_forbidden` 且不扣配额、不归因 `api_key_id`；模型目录（`/plugin/*/v1/models`、`/plugin/model-router/v1/models`、根兼容 `/v1/models` 与 `/v1beta/models`、Magpie `/v1/models`、接管 `/openai/v1/models`）按白名单过滤条目。
- **API 密钥自助查余额（经典 OpenAI 路径）**：网关本地响应 `GET`/`HEAD /v1/dashboard/billing/subscription`、`/dashboard/billing/subscription`、`/plugin/model-router/v1/dashboard/billing/subscription` 与 `/v1/dashboard/billing/usage`、`/dashboard/billing/usage`、`/plugin/model-router/v1/dashboard/billing/usage`（忽略末尾多余 `/`）。即使 `apiKeyAuthEnabled=false` 也必须携带有效的已配置 API Key（缺失/未知 401 `invalid_api_key`，过期 401 `api_key_expired`，非回环先查 IP 封禁 429 `ip_temporarily_banned` + `Retry-After`）；非回环还受全局与该密钥 `allowedIps` 约束（403 `api_key_ip_forbidden`），但**不检查** `channelScope`、`allowedModels`、限流与配额。subscription 返回 `object="billing_subscription"`、`accessUntil`（Key 过期 Unix 秒，未设置 0）、`softLimitUsd`/`hardLimitUsd`/`systemHardLimitUsd`（`maxTotalCostUsd` 转 f64，未设上限 `100000000.0`）与 `accountName`；usage 接受 `start_date`/`end_date`（`YYYY-MM-DD`，包含本地整日；非法或 `start_date > end_date` 返回 400），按该密钥明细与日汇总合并成本，返回 `object="list"` 与 `totalUsage = cost_usd * 100` 四舍五入到 4 位小数（美分）。其它方法 405；这两类路由不写 `proxy_request_logs`、不建在途行。
- **按 IP 暴力枚举封禁**：非本机来源在插件 API Key 鉴权入口（直连 `/plugin/*`、接管路径、tools MCP、Magpie 根路由、服务端 fail-closed 网关、查余额接口）失败次数在 15 分钟内超过 100 次（第 101 次）即封禁该 IP 1 小时，期间返回 429 `ip_temporarily_banned` 与 `Retry-After`，并 best-effort 写 `security.ip_brute_force_banned` 审计；回环地址永不计数/封禁，过期密钥不计数。Tauri/RPC 管理命令 `plugins_list_ip_bans`、`plugins_unban_ip`、`plugins_clear_ip_bans` 不在 Control API 暴露；解封成功写 `security.ip_ban_removed` 审计。
- `plugin checkin` 管理自动签到编排（与桌面「渠道与账号」页头的「自动签到」弹窗共享同一套 `plugins_checkin_*` 后端与 Control API `/v1/plugins/checkin/*`）：计划覆盖错峰窗口、渠道自定义起点、失败自动重试（延迟重试 + 每日固定补签时刻）与签到记录。风险分级：`status`、`runs` 是 L0；`set-enabled`、`plan-upsert`、`plan-enable`、`plan-disable`、`plan-run`、`retry` 是 L1；`plan-delete`、`runs-clear` 是 L2。所有 body/query 校验与计划存在性检查都在桌面授权弹窗前完成：非法参数返回 400、不存在的计划 id 返回 404，都不会先弹窗；已知路径的错误方法返回 405 `method_not_allowed`，未知路径返回 404。所有响应都经脱敏边界返回。
- `plugin checkin status` 返回快照：`beijingDay`、`serverTime`、`nextRunAt`、`todayTotalAccounts` / `todayCompletedAccounts` / `todayFailedAccounts`、`plans[]`（每项含 `plan`、计数、`windows[]` 与账号槽位 `slots[]`）以及 `config`（全局开关、`randomSeed`、计划与 `retry`）。人类可读输出展示北京时间、总开关、今日进度、下次执行时间、计划列表与补签规则；`--json` 原样返回完整快照。
- `plugin checkin plan-upsert` 不带 `--id` 时 `POST /v1/plugins/checkin/plans` 新建计划；带 `--id` 时 `PUT /v1/plugins/checkin/plans/:id` 更新（路径 id 强制覆盖 body 的 `id`，body 若带不一致的 `id` 直接 400）。body 只允许 `id` / `name` / `enabled` / `startTime` / `endTime` / `providers`（省略时默认 `name=""`、`07:00`–`07:30`、`enabled=true`）。`providers[]` 每项允许 `providerId`（非空）、可选 `customStartTime`（合法 `HH:mm`）、`notifyMode`（`off` / `on_failure` / `always`，默认 `off`）与 `notifyChannelIds`（非空字符串数组，trim 去重；空数组表示全部已启用通知渠道，`"desktop"` 表示桌面通知；自动调度失败/完成时按渠道聚合发送，停用渠道不会发送，手动 `plan-run` 不触发通知）。`--provider` 可重复，语法 `PROVIDER_ID[=HH:mm]`（`=HH:mm` 为渠道自定义起点，保持计划窗口时长），非法语法在本地退出码 2；通知字段通过 `--json-body <path|->` 提交完整 `CheckinPlanInput` JSON，并与 `--name` / `--start` / `--end` / `--provider` / `--enabled` 互斥。未知键、非法 `HH:mm`、`endTime < startTime`、非法 `customStartTime`、非法 `notifyMode` / `notifyChannelIds`、空 `providerId` 都在授权前 400；同一渠道保存到新计划时会从其它计划移除（渠道互斥）并双向同步渠道级开关。
- `plugin checkin plan-enable <id>` / `plan-disable <id>` 调用 `PUT /v1/plugins/checkin/plans/:id/enabled`（body 仅 `{ "enabled": true|false }`）；`plan-delete <id>` 调用 `DELETE /v1/plugins/checkin/plans/:id`（L2）；`plan-run <id>` 调用 `POST /v1/plugins/checkin/plans/:id/run`（body `{}`，L1）立即按手动来源执行该计划并返回 `{ planId, total, succeeded, failed, skipped, results[] }`，CLI 把本地 socket 超时提高到至少 330 秒。四个子命令都会先校验计划存在，不存在返回 404，不会弹窗。
- `plugin checkin retry` 通过 `PUT /v1/plugins/checkin/retry` 做**局部补丁**：`--auto-retry`、`--delay-minutes`（5–720）、`--max-retries`（1–20）、`--fixed-retry`、`--fixed-time HH:mm`（可重复）、`--clear-fixed-times`（发送空数组，与 `--fixed-time` 互斥），至少给一项，否则本地退出码 2；`--json-body` 与这些标志互斥。未知键、类型错误、非法 `HH:mm`、越界数值（不静默 clamp）或固定时刻超过 12 个都在授权前返回 400。审批通过后服务端重读最新 `config.retry` 合并本次传入字段再保存，避免弹窗期间的其他修改被旧快照覆盖。
- `plugin checkin runs`（L0）读取签到记录（按时间倒序）：`--range all|today|7d|30d`、`--provider <id>`、`--source scheduled|retry|manual`、`--outcome claimed|done|ineligible|inactive|captcha|action_required|failed`、`--search <text>`、`--limit <N>`（1–1000）。非法枚举、空字符串或越界/非整数 `limit` 返回 400。响应为 `{ items, total }`，`total` 是应用 `limit` 前的匹配总数；人类可读输出每行一条记录（时间、渠道 / 账号、来源、结果、计划与说明）。`plugin checkin runs-clear`（L2）删除全部记录并返回 `{ removed: N }`。
- `plugin search list`（L0，`GET /v1/plugins/search`）列出发现并合并持久化覆盖后的搜索/读页源、查询缓存条目数、`/mcp/plugins` 端点、网关运行状态与 MCP 同步状态。响应字段：`sources`（每项含 `sourceKey` / `pluginId` / `pluginName` / `searchId` / `name` / `description` / `reads` / `searches` / `readPriority` / `keyOptional` / `needUrl` / `keysUrl` / `providerId` / `enabled` / `fallbackOnly` / `order` / `timeoutSecs` / `modes`）、`cacheEntries`、`endpointUrl`、`gatewayRunning`、`mcpServerId`、`mcpSynced`。人类可读输出先显示 `endpoint` / `gateway` / `mcp server` / `mcp synced` / `cache entries`，再逐行显示 `<sourceKey>  <name>  plugin=<pluginName>  [enabled|disabled]  [fallback-only]  [read-priority]  modes=...  order=N  timeout=Ns  reads=yes/no searches=yes/no`；没有源时显示 `(no search sources)`。
- `plugin search config` 不带任何修改参数且没有 `--json-body` 时是 L0，读取 `GET /v1/plugins/search/config`，返回全局配置 `defaultMode` / `defaultLimit` / `fastLimit` / `fastTimeoutSecs` / `cacheEnabled` / `cacheTtlSecs` / `cacheMaxEntries` / `mcpMaxResponseChars` / `mcpMaxContentChars` / `mcpMaxFetchContentChars` / `mcpMaxQueries` / `mcpDefaultLimit` / `fetchOrder` / `sources`（每项为 `sourceKey` / `enabled` / `fallbackOnly` / `order` / `timeoutSecs` / `modes`）。带任一修改参数或 `--json-body` 时是 L1（`plugin.search.save_config`，`PUT /v1/plugins/search/config`），发送只含传入字段的局部 JSON（`--clear-fetch-order` 发送 `{"fetchOrder":[]}`，与 `--fetch-order` 互斥；`--json-body <path|->` 直接提交局部或完整 JSON 对象，与所有单项 flag 互斥）。服务端在授权前严格校验：未知字段、类型错误、越界数值或空 body 返回 400（`defaultLimit` / `fastLimit` / `mcpDefaultLimit` 1–100，`fastTimeoutSecs` 1–60，`cacheTtlSecs` 0–86400，`cacheMaxEntries` 1–10000，`mcpMaxResponseChars` 1000–500000，`mcpMaxContentChars` / `mcpMaxFetchContentChars` 100–100000，`mcpMaxQueries` 1–10；`fetchOrder` 与 `sources` 为整体替换数组）。审批通过后服务端重读最新配置再合并补丁、清空查询缓存，返回保存后的完整配置。人类可读输出展示模式、限额、缓存、MCP 预算、fetch order（为空显示 `(auto)`）与逐源摘要；`--json` 原样返回服务端配置。
- `plugin search source <sourceKey>`（L1，`plugin.search.set_source`）局部更新单个搜索源：`PUT /v1/plugins/search/sources/<percent_encoded_sourceKey>`，路径段由 CLI percent-encode（如 `builtin:search-x:firecrawl` → `builtin%3Asearch-x%3Afirecrawl`）。必须至少提供一个修改项或 `--json-body`（否则本地退出码 2）：`--enabled true|false`、`--fallback-only true|false`、`--order <N>`（0–100000）、`--timeout-secs <SECS>`（1–120）、`--mode fast|balanced|full`（可重复）或 `--clear-modes`（发送 `modes: []`，与 `--mode` 互斥）；`--json-body` 与上述 flag 互斥。body 只接受 `enabled` / `fallbackOnly` / `order` / `timeoutSecs` / `modes`；`sourceKey` 需含至少一个冒号（`<pluginId>:<searchId>`，允许 `builtin:search-x:firecrawl`）；未知键、非法 mode、空/越界值在授权前 400。返回更新后的单个源配置对象，人类可读输出单行 `<sourceKey>  [enabled|disabled]  [fallback-only]  modes=...  order=N  timeout=Ns`。
- `plugin search clear-cache`（L1，`plugin.search.clear_cache`）调用 `DELETE /v1/plugins/search/cache`，body 必须为 `{}` 或空（其它形状在授权前 400），清空进程内搜索查询缓存并返回 `{ "cleared": N }`；人类可读输出 `cleared:        N cache entries`。
- `plugin search query <query>...`（L0）调用 `POST /v1/plugins/search/query` 实时测试聚合搜索：`queries` 必填 1–20 条（每条 trim 后非空、最多 4000 字符）；可选 `--mode fast|balanced|full`、`--channel <sourceKey>`（可重复，对应 `channels`）、`--limit <N>`（1–100）、`--no-cache`（发送 `noCache: true`）。返回 `{ mode, queries: [{ query, results: [{ title, url, content, publishedAt, sources, score }], channels, channelElapsedMs, cached, elapsedMs, errors: [{ channel, error }], truncated, omittedResults }], elapsedMs }`。人类可读输出展示总模式/耗时、每条查询的结果数 / 缓存命中 / 通道耗时 / 截断与省略数、逐条结果（标题、URL、分数、来源、发布时间与压缩正文摘要）以及通道错误。CLI 本地 socket 超时至少 180 秒。
- `plugin search fetch <url>...`（L0）调用 `POST /v1/plugins/search/fetch` 实时测试读页源：`urls` 必填 1–10 个合法 `http://` / `https://` URL；可选 `--channel <sourceKey>`（可重复，对应 `channels`）。返回 `{ pages: [{ url, title, content, channel, elapsedMs, truncated, error }], elapsedMs, truncated, omittedPages }`。人类可读输出展示耗时、截断、省略页数，以及每页 URL、通道、耗时、标题、截断标记或错误和正文摘要。CLI 本地 socket 超时至少 180 秒。
- `plugin provider-account-strategy <provider> --strategy <STRATEGY>`（L1，`plugin.provider.account_strategy`）调用 `PUT /v1/plugins/providers/<percent_encoded_provider>/account-strategy`，body `{ "strategy": "sticky|random|round_robin|round_robin_on_success|priority|fixed" }`（服务端 trim、小写并返回规范拼写；未知值在授权前 400），返回 `{ "provider": "...", "strategy": "..." }`；人类可读输出 `provider` / `strategy` 两行。
- `plugin provider-proxy <provider> --mode <inherit|system|direct|profile> [--proxy-id <id>]`（L1，`plugin.provider.proxy`）调用 `PUT /v1/plugins/providers/<percent_encoded_provider>/proxy`，body `{ "mode": "...", "proxyId"?: "..." }`（仅当传入 `--proxy-id` 时携带 `proxyId`）。`profile` 模式必须给非空 `proxyId`；非 `profile` 模式带非空 `proxyId` 在授权前 400；`inherit`（或 `null`）清除渠道覆盖并跟随全局应用代理。返回 `{ "provider": "...", "proxy": null | { "mode": "...", "proxyId"?: "..." } }`；人类可读输出 `proxy: <mode>`（有 `proxyId` 时追加 `  proxyId=<id>`，`null` 显示 `none`）。
- `plugin account-proxy <provider> --account <account> --mode <inherit|system|direct|profile> [--proxy-id <id>]`（L1，`plugin.account.proxy`）调用 `PUT /v1/plugins/accounts/proxy`，body `{ "provider": "...", "account": "...", "mode": "...", "proxyId"?: "..." }`（`proxyId` 仅在传入时出现，模式限制同 `provider-proxy`）；`inherit` / `null` 清除账号覆盖，让账号跟随渠道或全局代理。返回 `{ "provider": "...", "account": "...", "proxy": null | { ... } }`；人类可读输出 `provider` / `account` / `proxy` 三行。
- `plugin account-enable <account> --plugin-id <pluginId> [--provider <provider>] [--display-name <name>]` 与 `plugin account-disable ...`（L1，`plugin.account.enabled`）调用 `PUT /v1/plugins/accounts/enabled`，body `{ "account": "...", "pluginId": "...", "enabled": true|false, "provider"?: "...", "displayName"?: "..." }`（只发送传入的可选字段；`account` / `pluginId` 必填）。返回更新后的 `PluginAccountMetaRecord`（含 `id` / `pluginId` / `providerId` / `displayName` / `enabled` / `sortIndex` 等）；人类可读输出 `account`（带显示名）/ `plugin` / `provider`（非空时）/ `enabled`。
- `plugin account-reorder <provider> --plugin-id <pluginId> <accountKey>...`（L1，`plugin.account.reorder`）调用 `PUT /v1/plugins/providers/<percent_encoded_provider>/accounts/order`，body `{ "pluginId": "...", "accountKeys": ["..."] }`（至少 1 个 account key，每个 trim 后非空，否则本地退出码 2）。返回按新顺序排列的 `PluginAccountSummary[]`（含 `account` / `provider` / `authType` / `displayName` / `enabled` / `sortIndex` / `proxy` 等）；人类可读输出逐行 `<account>  [<displayName>]  provider=<provider>  auth=<authType>  [enabled|disabled]  sort=<N>`。
- `plugin channel-sort`（L1，`plugin.channel_sort`）与 `plugin page-sort`（L1，`plugin.page_sort`）分别调用 `PUT /v1/plugins/channel-sort` 与 `PUT /v1/plugins/page-sort`，更新插件渠道列表 / 自定义页面列表的排序状态。body 为 `{ "sortMode"?: "default|custom|name_asc|name_desc", "order"?: ["..."] }`：`--mode <MODE>` 设置排序模式，`--order <id>`（可重复）设置自定义顺序，`--clear-order` 发送 `{"order":[]}`（与 `--order` 互斥）；三者至少给一个，否则本地退出码 2。未知 `sortMode`、空 `order` 条目、未知字段在授权前 400，服务端会 trim 并规范化。返回 `{ "sortMode": "...", "order": [...] }`；人类可读输出 `sort mode` 与 `order` 两行（空列表显示 `(none)`）。
- 上述新增命令对空白位置参数（`provider`、`source_key`、`account`、`plugin_id`、查询词、URL、account key 等）和必填 flag（如 `--strategy`、`--mode`）在读取发现文件和连接前本地校验，失败退出码 2；服务端 400 仍走退出码 5。`search` 是 `/v1/plugins/` 下的保留命名空间，路由先于通用插件 `:id` 匹配，详情见 §5。

`link-cli` 的 JSON 与桌面「添加到 CLI」弹窗一致。`pluginSpec`、`providerId`、`cliKey` 必填，`displayName` 建议填写；URL 路径里的 provider 必须与 body 的 `providerId` 一致，否则 400：

```json
{
  "cliKey": "codex",
  "pluginSpec": "@acme/ai-plugin",
  "providerId": "demo",
  "displayName": "Demo",
  "accountStrategy": "auto_rotate",
  "modelIds": []
}
```

- `pluginSpec` 用 `aitoolbox plugin providers --json` 里该 Provider 对应的插件 spec/id，空字符串会被拒绝。
- 内置模型路由：`providerId` 为 `model-router`、`pluginSpec` 为 `builtin:model-router`。添加前先在 `aitoolbox route` 里至少启用一个带 target 的路由，且该路由至少有一个当前可用的 target（自定义渠道仍存在且已启用；插件渠道未被显式停用；若该 Provider 有已登录账号，则不能全部停用），否则会报错。
- 自定义渠道：`providerId` 为渠道 id（`custom-...`）、`pluginSpec` 为 `builtin:custom-channel`。渠道必须已启用且至少配置一个模型，否则会报错；不需要安装任何插件包。
- `modelIds` 为空表示插件 Provider 暴露的全部模型；`accountStrategy` 可选 `single` / `auto_rotate`，需要固定账号时再给 `accountKey`。
- `apiKeyId` 可选：选择一条已启用的插件网关 API 密钥后，所有 CLI 类型（直连型、网关接管型与动态 `agent:<id>`）都会把该密钥的真实值写入对应供应商记录/配置；省略时沿用 `PLUGIN_API_KEY` 占位符。网关接管路径在验证开启（或服务端 fail-closed 的非本机访问）时会按记录中的密钥执行鉴权、渠道范围校验、限流/总额度与用量归因，占位符保持历史免密钥行为；刷新模型不会覆盖已写入的真实密钥。验证开启时桌面弹窗只列出允许该渠道的密钥（模型路由虚拟渠道例外），直接用 `--json-body` 传 `apiKeyId` 时后端只校验密钥已启用、不校验渠道覆盖，因此不覆盖该渠道的密钥会在实际调用时 403 `api_key_channel_forbidden`。
- 不确定 Provider 元数据时先 `aitoolbox plugin providers --json` 查看 `models`、`defaultModel`，不要猜 id。

### 2.3 供应商（渠道）

```bash
aitoolbox provider list --cli <cliKey>
aitoolbox provider get --cli <cliKey> --id <providerId>
aitoolbox provider create --cli <cliKey> --name "Demo" --base-url https://api.example.com/v1 --model demo-model --api-key-env DEMO_KEY [--model-discovery true|false]
aitoolbox provider update --cli <cliKey> --id <providerId> --name "Renamed" --base-url https://new.example.com/v1 [--model-discovery true|false]
aitoolbox provider delete --cli <cliKey> --id <providerId>
aitoolbox provider apply --cli <cliKey> --id <providerId> [--model <modelId>]
aitoolbox provider test --cli <cliKey> --id <providerId> [--model <modelId>] [--prompt "say hi"]
aitoolbox provider fetch-models --cli <cliKey> --id <providerId>
```

- **API Key 只走 `--api-key-env <ENV>` 或 `--api-key-stdin`**，不要写在 argv 里；也不要让 Agent 把 Key 写进日志。
- 复杂原生结构用 `--json-body <path|->`，例如 OpenCode 的 `provider` 对象、OpenClaw 的 `models.providers` 对象。`--name/--base-url/--model/--api-key-*` 会覆盖 JSON 中的同名顶层字段。
- `--model-discovery true|false` 仅适用于 `codex` 自定义供应商（官方订阅与其他 CLI 不支持）：写入该供应商 `settingsConfig.modelDiscoveryEnabled`，只有 `true` 才写入该键，`false` 会删除该键，缺省即关闭；`provider update` 可以只传 `--model-discovery`，不传时保留原值。开启后直连与单站点网关模式下放行 Codex 自动发现上游模型参数；聚合模式仍使用静态模型目录。非 `codex` CLI 传顶层 `modelDiscoveryEnabled`/`model_discovery_enabled`、`codex` 官方订阅设为 `true` 均返回 400 `unsupported`；非布尔值或同时提供两个拼写返回 400 `bad_request`（都在授权弹窗前拒绝）。`--json-body` 也可直接在顶层或 `settingsConfig` 中提供 `modelDiscoveryEnabled`，校验规则相同，其中 `settingsConfig` 里的 `false` 会在合并后移除该键。
- `--base-url/--model/--api-key-*` 会被翻译成各 CLI 自己的 `settingsConfig` 结构（Claude 的 `env`、Codex 的 `auth` + TOML、ZCode 的 `config.api`/`config.access`、Grok/Kimi 的 `modelCatalog` 等）。Grok、Kimi、ZCode 的自定义渠道请同时给 `--model`，否则可能没有可应用/可切换的模型目录；需要完全控制时用 `--json-body`。
- `PATCH` 语义：不传 `apiKey` 时保留原 Key；GET 返回里的 `***` 是掩码，原样回传也不会覆盖真实 Key。`create` / `update` / `canonical` 字段若整值是 `***` 会被 400 拒绝，不要用 GET 结果直接拼新 Provider。
- Antigravity 已改为动态 `agent:` 插件（通过内置插件 Agent 页面管理），不是静态 `cliKey`；应用可连接时，`aitoolbox provider ... --cli antigravity` 会在 CLI 本地以退出码 2 拒绝，不会发出请求；`model` 命令不做本地白名单校验，会把请求发给控制面并得到 400 `bad_request`（`Unknown CLI key`）。
- **网关接管中的 CLI 不要绕过 `apply`**：`claudecode`、`claudedesktop`、`codex`、`grok`、`kimi`、`geminicli` 正在被网关接管时，`provider create/update/apply`、模型增删/默认模型、`config set` 都会由后端先恢复直连、写入、再按原 single/failover/aggregate 清单重新接管。不要先手工 `gateway restore` 再写；那样会丢掉 aggregate 的站点选择、别名和 `[agents]` 默认值。只想换主 Provider 时用 `provider apply` 或 `gateway switch`，不要重建接管。
- 插件 Provider（`meta.pluginProvider` 或 URL 含 `/plugin/<id>` 路由）同样视为网关接管型：`provider apply` 会走网关 Provider 路径，`provider test` / `fetch-models` 使用原始插件凭据。`customUrl` 指向其他 origin 时不会带上本机凭据，会直接 400。
- `provider test` 是“测试”：上游连不通时仍返回 200，结果里每个模型带 `status: "error"` 与 `errorMessage`，不要把它当成命令失败；`fetch-models` 拉取失败才返回错误体（退出码 5）。

### 2.4 模型

```bash
aitoolbox model list --cli <cliKey> --provider <providerId>
aitoolbox model add --cli <cliKey> --provider <providerId> --id <modelId> [--name "Display"]
aitoolbox model delete --cli <cliKey> --provider <providerId> --id <modelId>
aitoolbox model default --cli <cliKey> --provider <providerId> --id <modelId>
```

- `model add --name` 会写入该 CLI 的显示名（Codex/Grok/Kimi/ZCode 的 `displayName`、OpenCode/OpenClaw/运行时/OMO 的 `name`）。
- 删除当前默认模型时，后端把默认切到剩余的第一个模型；没有剩余模型时清空默认字段（Kimi/Grok/Codex/ZCode/OpenCode/OpenClaw）。不会留下指向已删除模型的悬空默认。

### 2.5 全局配置文件

```bash
aitoolbox config get --cli <cliKey> [--scope common|cli|omo|settings]
aitoolbox config set --cli <cliKey> --file <path|-> [--mode patch|replace] [--root-dir <path>] [--clear-root-dir]
aitoolbox config extract --cli <cliKey> [--scope ...]
```

返回结构：

```json
{
  "cli": "codex",
  "scope": "default",
  "kind": "common",
  "format": "toml",
  "readOnly": false,
  "config": "model = \"gpt-5\"\n",
  "rootDir": null,
  "updatedAt": "..."
}
```

`format × mode` 矩阵：

| `format` | CLI | `config` 入参 | `mode=patch` | `mode=replace` |
| --- | --- | --- | --- | --- |
| `json` | `claudecode`、`claudedesktop`、`geminicli`、`opencode`、`openclaw`、`pi`、`workbuddy`、`codebuddy` | 对象或 JSON 字符串 | 递归合并；`***`/`null` 保留旧密钥 | 整份替换；`***` 从旧树回填 |
| `jsonc` | `omo_native` | 对象或 JSONC 字符串 | 递归合并（JSONC 注释不保留） | 整份替换；`***` 从旧树回填 |
| `toml` | `codex`、`grok`、`kimi`、`zcode` | 对象或 TOML 字符串 | 递归合并，保留未知字段/注释 | 整份替换 |
| `yaml` | `oh_my_pi`、`hermes`、`dsh` | 对象或 YAML 字符串 | 递归合并 Mapping | 整份替换 |

- TOML/YAML 的入参（对象或原文）含字面量 `***` 会 400；保持旧密钥的正确做法是**省略该键**，不是回传掩码。
- `scope` 不是统一语义词：ZCode 用 `scope=cli` 读写 CLI 自有配置、默认 `common`；OMO Native 用 `scope=omo` 读写 `shared_base`、默认 `settings`；其余 CLI 忽略 `scope`。`config get` 会返回实际 `configPath`，OpenCode/OpenClaw 读写的就是磁盘上的真实配置。
- **ZCode 两个 scope 的格式不同**：默认 `common` 是 TOML；`scope=cli` 读的是产品自有的 `cli/config.json`，返回 `format: "json"`，写入也要传 JSON（对象或 JSON 字符串）。
- **运行时 CLI 的 `other_settings` 是“受管视图”**：`pi` / `oh_my_pi` / `hermes` / `dsh` / `omo_native` 的 `config get` 返回可编辑的受管块；`mode=replace` 只替换提交的键，文件里未出现在该视图中的顶层键/注释会保留（避免误删用户数据）。要删除某个键，请用 `mode=patch` 提交该键的新值或使用对应 CLI 原生设置页。
- **dsh 0.1.7+** 把配置迁到 `profiles/<profile>/cordis.patch.yml`，AI Toolbox 不再改写其中的其它配置块；此时 `config set --cli dsh` 返回 `unsupported` 400（`config get` 仍可读）。provider/model 命令不受影响。
- `readOnly: true`（CodeBuddy）写入返回 `read_only` 403；WorkBuddy 能力是 `config=false`，`config get`/`set` 返回 `unsupported`，它的 `models.json` 通过 `provider`/`model` 命令维护。
- `config extract` 只有 `claudecode`、`codex`、`grok`、`kimi`、`geminicli` 支持从当前文件回读；其他 CLI 返回 405 `method_not_allowed`，不要反复重试。

### 2.6 全局提示词

```bash
aitoolbox prompt list --cli <cliKey>
aitoolbox prompt create --cli <cliKey> --name "Reviewer" --content-file ./prompt.md
aitoolbox prompt update --cli <cliKey> --id <promptId> [--name ...] [--content-file ...]
aitoolbox prompt apply --cli <cliKey> --id <promptId>
aitoolbox prompt disable --cli <cliKey> [--id <promptId>]
aitoolbox prompt delete --cli <cliKey> --id <promptId>
```

- `prompt update` 允许只改 `--name` 或只改 `--content-file`；两者必须至少给一个。只改一项时不会覆盖另一项。
- `prompt disable` 不传 `--id` 时自动查找当前 `isApplied=true` 的方案。
- OpenClaw 和 WorkBuddy 不支持提示词方案，返回 `unsupported`。

### 2.7 网关

```bash
aitoolbox gateway status
aitoolbox gateway start
aitoolbox gateway stop
aitoolbox gateway restart
aitoolbox gateway logs [--page 0] [--limit 20] [--only-failed] [--cli <cliKey>]
aitoolbox gateway dedupe-diagnose [--cli <cliKey>] [--limit 20]
aitoolbox gateway health
aitoolbox gateway reset-health
aitoolbox gateway clis
aitoolbox gateway engage --cli <cliKey> --mode single --provider <providerId>
aitoolbox gateway engage --cli <cliKey> --mode failover
aitoolbox gateway engage --cli <cliKey> --mode aggregate --provider <id1> --provider <id2> [--separator "|"]
aitoolbox gateway switch --cli <cliKey> --provider <providerId>
aitoolbox gateway restore --cli <cliKey>
aitoolbox gateway settings [--json-body <path|->]
```

- `gateway clis` 返回每个可接管 CLI 的 `mode`、`primaryProviderId`、`aggregate` 与运行状态；先看它再决定 `engage` 还是 `switch`。
- `gateway logs --cli agent:<id>` 按插件 Agent 的精确用量键筛选请求明细（`--cli` 也接受内置工具名及 `claudecode` / `geminicli` 等别名）；`agent:<id>` 只匹配该插件，`--cli agent` 才会匹配全部插件 Agent。插件是否安装、显示名是什么都不影响筛选。
- `gateway dedupe-diagnose` 是 L0 只读诊断：检查最近 `--limit` 条（默认 20，服务端 clamp 1–100）Session 明细，按真实同步使用的匹配规则报告每条记录的 `outcome`（`matched_recorded` / `matched_envelope_exact` / `matched_envelope_scoped` / `matched_heuristic` / `unmatched`）、`unmatchedReason` 和 ±300 秒内最多 3 条最近代理候选及其 `mismatchReasons`。`--cli` 与 `gateway logs` 使用同一套键（内置工具名、别名或 `agent:<id>`）。输出绝不含请求/响应正文、消息内容、文件路径或凭据，也不写数据库。

  ```bash
  aitoolbox gateway dedupe-diagnose --cli claude --limit 50 --json
  ```

  未匹配时按 `unmatchedReason`（`already_claimed_by_other_record` / `ambiguous_heuristic_matches` / `non_request_granularity` / `unknown_model` / `zero_tokens` / `no_proxy_in_window` / `proxy_mismatch`）与 `nearbyCandidates[].mismatchReasons`（`status_not_completed` / `model_mismatch` / `token_mismatch` / `outside_time_window` / `proxy_has_different_envelope` / `already_claimed`）定位差异；`matched_recorded` 表示账本已记录过代理匹配，即使代理行已被归档。
- `gateway switch` 只切换已被接管的 CLI 的主 Provider，保留 single/failover/aggregate 其余配置（aggregate 的站点选择、别名、`[agents]` 默认值不变）。未接管时用 `provider apply`，不要用 `switch`。
- `gateway stop` 在仍有 CLI 被接管时会被后端拒绝；先 `restore` 再停。
- `gateway settings` 不带 `--json-body` 时是 GET，返回完整 `ProxyGatewaySettings`（字段名 snake_case）。带 `--json-body` 时是 PUT 局部更新（L1）：只覆盖提交的顶层字段，嵌套对象递归合并、数组整体替换；未知顶层字段、类型不符或空对象返回 400。**只校验顶层字段名**：嵌套对象里的拼写错误按 serde 语义被忽略，不会返回 400，写完请 GET 核对。网关运行中修改会立即作用到运行时；运行中后端还会把 `enabled_on_startup` 强制为 `true`（这是自动恢复标记），提交 `false` 不会生效。
- `GET`/`PUT /v1/gateway/settings` 只接受精确路径，`/v1/gateway/settings/extra` 返回 404。
- `ProxyGatewaySettings` 新增 `max_request_body_mb`（1..=512，默认 200；保存时 clamp），控制入站 HTTP 请求体读取与 `Content-Encoding` 解压上限；环境变量 `AI_TOOLBOX_MAX_REQUEST_BODY_MB` 优先于已保存设置并实时生效（`GET /v1/gateway/settings` / `gateway status` 通过 `max_request_body_mb_env_override` 暴露当前覆盖值）。超限请求返回 413 `request_body_too_large`。
- `engage` / `switch` / `restore` / `start` / `stop` 都是 L2 高风险操作，默认每次都要桌面确认。停止控制面或切到 `read_only` 时，所有等待中的授权会立即过期，CLI 得到退出码 4。

### 2.8 模型路由（`route`）

内置 `model-router` 把公开模型 id 映射到一组渠道 target（自定义渠道或插件渠道），支持优先级、权重、粘性会话、自适应/加权轮询/故障切换。路由记录存 SQLite，不需要安装插件包。

```bash
aitoolbox route list
aitoolbox route get <id|modelId>
aitoolbox route create --model-id <modelId> [--display-name <name>] [--developer <vendor>] [--model-type chat|embedding|rerank|image|video|audio|systemone|decisions] [--remark <text>] [--strategy default|adaptive|weighted_round_robin|failover] [--sticky-mode default|disabled|prefer_previous_channel|prefer_previous_within_priority] [--enabled true|false] [--json-body <path|->]
aitoolbox route update <id> [--model-id <modelId>] [--display-name <name>] [--developer <vendor>] [--model-type <type>] [--remark <text>] [--strategy <STRATEGY>] [--sticky-mode <MODE>] [--enabled true|false] [--json-body <path|->]
aitoolbox route enable <id>
aitoolbox route disable <id>
aitoolbox route delete <id>
aitoolbox route import --json-body <path|-> [--merge-existing]
aitoolbox route set-when <id> --target <targetId> [--enabled true|false] [--logic and|or] [--cond <field>:<op>:<value>]... [--clear] [--json-body <path|->]
aitoolbox route settings [--strategy <STRATEGY>] [--sticky-mode <MODE>] [--sticky-ttl <SECS>] [--json-body <path|->]
aitoolbox route sticky-list [--model <modelId>]
aitoolbox route sticky-rebind --session <sessionKey> --model <modelId> --target <targetId>
aitoolbox route sticky-delete --session <sessionKey> --model <modelId>
aitoolbox route sticky-clear [--model <modelId>]
```

- `route list` / `route get` 是 L0 只读。`get` 先按记录 id 查，未命中再按公开 `modelId` 查。
- `route create`（L1）必须提供 `--model-id` 或 `--json-body` 里的 `modelId`；body 不接受 `id`（更新用 `route update`）。`--json-body` 里的 target 数组字段为 `targets`（`providerId` / `targetModel` / `priority` / `weight` / `enabled` / `pluginSpec` / `when`）；`when` 的结构见下，含 `***` 会在授权前被 400 拒绝。
- `--model-type` / `modelType` 支持 8 种：`chat`、`embedding`、`rerank`、`image`、`video`、`audio`、`systemone`、`decisions`（大小写与首尾空白归一）；非对话类型经 `/plugin/model-router/...` 的非对话能力路由展开，target 可指向具备对应能力的**自定义渠道或插件渠道**，两类 target 按优先级/权重/粘性/冷却统一选路并支持混合 failover。自定义渠道按能力端点解析（`systemone` 与 `decisions` 协议互相可桥接，OpenAI Video ↔ Seedance 双向适配）；插件渠道按模型元数据开箱即用判定——`outputs`/`outputsSaid` 决定图像/视频/音频/嵌入/rerank 能力，`decides: true`（模型）且 provider 配置 `decide: true` 才支持 `systemone`/`decisions`，`@ai-sdk/google` 非 imagen 图像模型走 Gemini `generateContent` 生图/改图。`NotCapable` 的 target 记 `unsupported_endpoint` skipped attempt 并继续 failover，插件 `DecideUnsaid` 记 `invalid_request` 跳过（全部 target 无真实上游响应时返回 400 `invalid_request`），全部无能力时返回 501 `unsupported_endpoint`。
- `route update`（L1）是局部更新：省略的 `modelId`、targets、策略与开关都保留原值；body 里的 `id`（若给）必须与路径一致。**但 `targets` 一旦提交就是整数组替换**：未出现在数组中的 target 会被删除，数组里某条 target 省略 `when` 会清空它已有的条件门（不会保留原值）。只想改单条 target 的条件时优先用 `route set-when`；需要回传整个 `targets` 时，先 `route get` 并完整保留每条 target 的 `when`。`targets[].when` 与 create 使用同一结构与掩码规则。
- `route enable` / `route disable` 是 L1 可逆写；`route delete` 是 L2 高风险删除。
- `route import`（L1）的 `--json-body` 可以是 JSON 数组（自动包成 `{ "items": [...], "mergeExisting": <flag> }`）或含 `items` 的对象；`--merge-existing` 只把对象里的 `mergeExisting` 强制设为 `true`。重复的 `modelId` 默认跳过，合并模式下只补新增的 `(providerId, targetModel)`。
- `route set-when`（L1，`plugin.model_route.set_target_when`）替换单个 target 的 `targets[].when` 条件门。`--clear` 发送 `{ "when": null }`；`--json-body` 接受完整 `{ "when": ... }` 包装或裸 `when` 对象（`--enabled` 可覆写 `when.enabled`）；`--cond` 可重复，按 `<field>:<op>:<value>` 拼成 `logic` 分组，字段名 trim 后小写，`prompt_tokens` 解析为整数、`stream` / `has_image` / `has_video` / `has_document` / `has_audio` 解析为布尔，其余字段保留原字符串。三者必须至少给一个。路由或 target 不存在返回 404；非法条件在授权前返回 400。
- `targets[].when` 结构（`enabled` 为 false 时运行期总是放行；enabled 为 true 时必须至少有 1 个叶子条件，嵌套最多 4 层）：

  ```json
  {
    "when": {
      "enabled": true,
      "condition": {
        "type": "group",
        "logic": "and",
        "conditions": [
          {"type": "condition", "field": "prompt_tokens", "operator": "lt", "value": 4000},
          {"type": "condition", "field": "request_header.User-Agent", "operator": "contains", "value": "claude"}
        ]
      }
    }
  }
  ```

- 10 个条件字段与规范操作符：
  - `prompt_tokens`：`lt` / `lte` / `gt` / `gte` / `eq` / `ne`，非负整数。
  - `stream`、`has_image`、`has_video`、`has_document`、`has_audio`：`eq` / `ne`，布尔值。
  - `request_format`：`eq` / `ne`，值为 `openai/chat_completions`、`openai/responses`、`openai/responses_compact`、`anthropic/messages` 或 `gemini/contents`。
  - `reasoning_effort`：`eq` / `ne`，非空字符串（存储时转小写）。
  - `daily_time`：`within` / `not_within`，值必须是本地时区的 `HH:mm-HH:mm`；支持跨午夜（如 `22:00-06:00`），起止相同会 400。
  - `request_header.<Name>`：`eq` / `ne` / `contains` / `not_contains` / `start_with` / `end_with`，值必须是非空字符串；header 名大小写不敏感。
- 条件里的敏感请求头（`request_header.Authorization`、`request_header.X-Api-Key`、`Cookie` 等由 `is_secret_header_name` 判定）在**所有** model-routes 响应中，其 `value` 一律替换为 `***`；普通头（如 `request_header.User-Agent`）保持明文。写入（create/update/import/set-when）只要 `when` 里出现 `***` 就在授权前直接 400——不能把 GET 的脱敏结果回写，保持原值应省略条件或显式重发。
- `route settings` 不带任何参数时是 GET，返回 `loadBalancerStrategy` / `stickyMode` / `stickyTtlSecs` / `rootCompatEnabled` / `endpointUrl` / `gatewayRunning`；带 `--strategy`、`--sticky-mode`、`--sticky-ttl` 或 `--json-body` 时是 PUT 局部更新（未提供的字段保留；`--json-body` 可传 `rootCompatEnabled` 布尔值）。`stickyTtlSecs` 必须是正整数，后端会 clamp 到 60–86400；`rootCompatEnabled` 必须是布尔值，缺省为 `false`，保存后立即热生效，无需重启网关。
- `rootCompatEnabled=true` 时，网关根路径 `/v1/*`（`GET /v1/models`、`POST /v1/chat/completions`、`/v1/responses`、`/v1/messages`、`/v1/messages/count_tokens` 与共享非对话端点）和 `/v1beta/*`（`GET /v1beta/models`、`:generateContent` 等）改由内置模型路由承接，完成与 `/plugin/model-router/...` 相同的 API Key 鉴权、限流、渠道范围过滤与 `api_key_id` 归因；`POST /mcp` 等同 `/mcp/plugins`（仍受工具范围与回环/Fail-Closed 约束）；`/` 仍归 Web 面板，`/v1/magpie/*` 与带 `X-AI-Toolbox-Host-Token` 的回环请求继续走原 Magpie 根路由。同机 CLI 的 `base_url` 指向 `http://127.0.0.1:<port>`、`/v1`、`/v1beta` 时会被识别为进程内 `model-router` 而不再被防自环拦截（`/anthropic`、`/openai/v1`、`/grok/v1`、`/kimi/v1`、`/gemini/v1beta`、`/agent/*`、`/mcp` 仍拦截）。开关关闭时保持历史 Magpie 根路由与自环拦截行为。
- `--sticky-mode` 可选值：`disabled`（忽略粘性）、`prefer_previous_channel`（跨优先级把上次成功渠道置顶，全局默认）、`prefer_previous_within_priority`（仅在所属优先级内保持粘性，健康的高优先级渠道恢复后自动回切）；路由级还接受 `default` 表示继承全局策略。冷却渠道永远排在同请求所有健康渠道之后（跨优先级）。
- `route sticky-list [--model <modelId>]` 是 L0 只读（`GET /v1/plugins/model-router/sticky`）：列出当前活跃的粘性会话快照，返回 `stickyMode`、`stickyTtlSecs`、`totalCount` 与 `sessions[]`（每条含 `sessionKey`、`sessionSource`、`modelId`、`modelDisplayName`、`routeId`、`effectiveStickyMode`、`targetId`、`providerId`、`providerName`、`targetModel`、`accountKey`、`accountDisplayName`、`apiKeyId`、`apiKeyName`、`hitCount`、`lastUsedAt`、`remainingSecs` 以及可重绑目标 `rebindCandidates[]`）。`--model` 对应 query 参数 `modelId`（服务端同时兼容 `model` 别名，两者同时给出但不一致、未知参数或空/空白值返回 400）。
- `route sticky-rebind` 是 L1（`plugin.model_router.sticky_rebind`，`POST /v1/plugins/model-router/sticky/rebind`）：body 只接受 `sessionKey`、`modelId`、`targetId` 三个非空字符串（未知字段、非字符串或空/空白值在授权前 400）。授权前先预检活跃绑定存在（404）、路由与目标存在且启用（不存在 404，禁用或已绑定同一目标 400）、绑定所用插件 API Key 仍启用且允许目标渠道（否则 400），审批摘要为 `Rebind model router sticky session for model '<modelId>'`；审批通过后返回更新后的会话视图（字段同 `sessions[]` 单条）。
- `route sticky-delete` 是 L1（`plugin.model_router.sticky_delete`，`POST /v1/plugins/model-router/sticky/delete`）：body 只接受 `sessionKey`、`modelId` 两个非空字符串，审批摘要为 `Remove model router sticky session for model '<modelId>'`，返回 `{ "removed": true|false }`。
- `route sticky-clear` 是 L1（`plugin.model_router.sticky_clear`，`POST /v1/plugins/model-router/sticky/clear`）：body 接受空 / `null` / `{}` 或 `{ "modelId": "<non-empty>" }`（`modelId: null` 视作全部；未知字段、非字符串或空串在授权前 400），审批摘要为 `Clear model router sticky sessions for model '<modelId>'` 或 `Clear all model router sticky sessions`，返回 `{ "cleared": <n>, "modelId": <modelId|null> }`。
- 粘性会话响应统一经 `redacted` 脱敏，但保留 `sessionKey` / `accountKey` / `apiKeyId` / `apiKeyName` 等展示元数据；真实凭据（`apiKey` / `secretKey` / `accessToken` / `sessionToken` 等）仍严格替换为 `***`。
- 模型路由不维护独立价格副本：路由的 `modelCard` 只描述模型能力（上下文长度、模态、推理档位等）。查询或修改某模型的实际价格统一走 `aitoolbox pricing`（见 §2.11），不要在 route 记录里塞价格字段。
- 把模型路由接到 CLI：`aitoolbox plugin link-cli model-router --json-body <path|->`，其中 `providerId` 为 `model-router`、`pluginSpec` 为 `builtin:model-router`。没有已启用且至少有一个当前可用 target 的路由时，`link-cli` 会报错。

### 2.9 自定义渠道（`channel`）

`custom-<uuid>` / `builtin:custom-channel` 是用户自建的兼容上游，不依赖插件包或 Bun；支持 17 种协议：4 种对话协议（`openai-chat`、`openai-responses`、`anthropic`、`gemini`）与 13 种非对话协议（`openai-embeddings`、`jina-embeddings`、`gemini-embeddings`、`jina-rerank`、`typesafe-systemone`、`openai-decisions`、`openai-image-generation`、`openai-image-edit`、`openai-video`、`seedance-video`、`openai-audio-speech`、`openai-audio-transcriptions`、`openai-audio-translations`）。非对话能力经 `/plugin/<id>/...` 与 Magpie 根路径由独立管线路由（见下方说明）。

```bash
aitoolbox channel list
aitoolbox channel get <id>
aitoolbox channel create --name <name> --protocol openai-chat|openai-responses|anthropic|gemini|openai-embeddings|jina-embeddings|gemini-embeddings|jina-rerank|typesafe-systemone|openai-decisions|openai-image-generation|openai-image-edit|openai-video|seedance-video|openai-audio-speech|openai-audio-transcriptions|openai-audio-translations --base-url <URL> (--api-key-env <ENV> | --api-key-stdin) [--key-strategy <STRATEGY>] [--remark <text>] [--enabled true|false] [--tag <tag>]... [--clear-tags] [--endpoint <protocol>[@<baseUrl>][=<path>]]... [--clear-endpoints] [--json-body <path|->]
aitoolbox channel update <id> [--name <name>] [--protocol <PROTOCOL>] [--base-url <URL>] [--key-strategy <STRATEGY>] [--remark <text>] [--enabled true|false] [--api-key-env <ENV> | --api-key-stdin] [--tag <tag>]... [--clear-tags] [--endpoint <protocol>[@<baseUrl>][=<path>]]... [--clear-endpoints] [--json-body <path|->]
aitoolbox channel delete <id>
aitoolbox channel fetch-models <id>
aitoolbox channel detect-endpoints <id> [--model <MODEL_ID>]
aitoolbox channel test <id> --model <MODEL_ID> [--api-id <VENDOR_MODEL_ID>]
aitoolbox channel usage-templates
aitoolbox channel quotas
aitoolbox channel usage-config <id> --json-body <path|JSON|-> [--file <path|->]
aitoolbox channel refresh-usage <id> [--key-ref <KEY_REF>]
aitoolbox channel detect-usage <id>
```

- `channel list` / `channel get` 是 L0，返回的记录**不含**明文 `apiKeys` / `disabledApiKeys`，只有 `hasApiKey`、`apiKeyPreview`、`keyCount`、`apiKeyPreviews`、`disabledKeyCount`、`disabledApiKeyPreviews`、`keyStrategy`、`tags` 和 `referencedRouteCount`。`headerOverrides` 中 `set` 了鉴权头（`Authorization`、`X-Api-Key`、`Cookie` 等）的 `value` 一律显示为 `***`。若渠道配置了用量查询，记录还会带脱敏后的 `usageQuery`（只有 `hasOverrideApiKey` / `overrideApiKeyPreview` / `hasAccessToken` / `accessTokenPreview` 等布尔与掩码字段，`pathConfig.headers` 中鉴权命名（`Authorization`、`X-Api-Key`、`X-Key`、`Cookie` 等）的 `value` 一律为 `***`；`{{apiKey}}` / `{{accessToken}}` 占位符保留）。
- **API Key 只走 `--api-key-env` 或 `--api-key-stdin`**，或放在 `--json-body` 里；不要写进 argv。创建时也可以在 JSON 里给 `apiKeys` 字符串数组，后端会 trim、去空后用换行拼成初始 Key 列表。`--name/--protocol/--base-url/...` 覆盖 `--json-body` 的同名字段。
- `channel create` / `channel update` 是 L1。更新是局部合并，省略 `apiKey` / `apiKeys` 保留已存 Key；`disabledApiKeys` 只能是最终 Key 列表的子集，不能把全部 Key 停用。任何凭据字段或 `headerOverrides[].value` 含 `***` 都会在授权前 400 拒绝——要保持原 Key 就省略字段，不要回传掩码。
- `channel create` / `channel update` 的标签用 `--tag <tag>`（可重复）设置或整体替换，`--clear-tags` 清空（与 `--tag` 互斥），也可在 `--json-body` 里用 `tags` 字符串数组提交。省略 `tags` 时创建默认空、更新保留原值；传 `[]` 清空。标签会 trim、去空、去重保序，单标签最多 40 字符、最多 32 个，非字符串数组/元素非字符串/超限都在授权前 400。人类可读摘要以 `tags=a,b` 显示非空标签。
- `channel create` / `channel update` 的端点覆盖用 `--endpoint <protocol>[@<baseUrl>][=<path>]`（可重复）设置或整体替换 `endpoints` 数组，`--clear-endpoints` 清空（与 `--endpoint` 互斥），也可在 `--json-body` 里用 `endpoints` 数组提交；显式 `--endpoint` / `--clear-endpoints` 覆盖 `--json-body` 的同名字段。省略 `endpoints` 时创建默认空、更新保留原值；传 `[]` 清空。`<protocol>` 必须写 17 种规范协议名之一；只写协议表示按协议默认路径使用渠道主 baseUrl（`--endpoint openai-embeddings`），`=<path>` 覆盖请求路径（`--endpoint jina-rerank=/v2/rerank`，可带 `?k=v` 查询参数），`@<baseUrl>` 覆盖该协议的基础地址（`--endpoint openai-embeddings@https://embed.example.com`），两者同时给出时写成 `<protocol>@<baseUrl>=<path>`（如 `--endpoint seedance-video@https://ark.example.com/api/v3=/contents/generations/tasks`）。协议为空、`@` 后 baseUrl 为空或 `=` 后 path 为空会在本地报用法错误（退出码 2）；协议白名单、URL 合法性与非空 path 必须以 `/` 开头等校验仍由后端在授权前完成（400）。人类可读摘要以 `endpoints=N` 显示非空端点覆盖数量，`channel get` 逐条列出已配置端点（含非空 `baseUrl` / `path`）。
- `create` / `update` 的 `--json-body` 支持 `endpoints`（按协议的端点覆盖数组，每项 `{ "protocol": "<17 种协议之一>", "baseUrl"?: string, "path"?: string }`；空 `baseUrl` 继承渠道主 URL，空 `path` 用协议默认路径，非空 `path` 必须以 `/` 开头）与 `modelProtocols`（按模型的协议白名单数组，每项 `{ "model": string, "protocols": string[], "enabled"?: boolean }`，默认启用；启用的规则只能引用渠道已配置的协议）。两者都是整体替换：更新时省略保留原值，传空数组清空。视频任务单条请求（`GET`/`DELETE`）复用同一端点 `path`：含 `{id}` 时替换为上游任务 id，否则在末尾追加 `/{id}`；未配置 path 时使用协议默认任务路径（`openai-video` 为 `/v1/videos/{id}`，`seedance-video` 为 `/api/v3/contents/generations/tasks/{id}`，并按 base URL 版本段去重：base 已含 `/api/v3` 或 `/v3` 时去掉重复的 `/api/v3` 前缀）。
- **非对话网关路由**：非对话接口的主入口是 `/plugin/model-router/...`（按模型路由 target 分发）与 `/plugin/<id>/...`；两者都同时服务自定义渠道与插件渠道。当全局设置 `rootCompatEnabled=true` 时，共享非对话端点也可经根路径 `/v1/*`、`/v1beta/models/{model}:embedContent|batchEmbedContents` 由模型路由承接（见 `route settings`）。`/plugin/<id>/...` 支持共享路径 `POST /v1/embeddings`、`POST /v1/rerank`、`POST /v1/systemone`、`POST /v1/decisions`、`POST /v1/images/generations`、`POST /v1/images/edits`、`POST /v1/audio/speech`、`POST /v1/audio/transcriptions`、`POST /v1/audio/translations`、`POST /v1/videos`（OpenAI Video，JSON 或 multipart）及单条视频任务 `GET|DELETE /v1/videos/{id}`，另有 `POST /jina/v1/embeddings`、`POST /jina/v1/rerank`、`POST /typesafe/v1/systemone`、`POST /v1beta/models/{model}:embedContent|batchEmbedContents`，以及豆包 Seedance `POST /doubao/v3/contents/generations/tasks` 与 `GET|DELETE /doubao/v3/contents/generations/tasks/{id}`。根路径 `/v1/*` 是 Magpie `<provider>/<model>` 兼容面：同步提供 `POST` 的共享非对话端点（含 `/v1/videos`），`model` 取 `<provider>/<model>`（multipart 同样支持），并支持根面 `GET|DELETE /v1/videos/{id}`（复用同一 API Key 鉴权与 VideoTask 归属校验，按任务记录转发原渠道；跨 API Key 404，Key 失去所属渠道权限 403，其它方法 405）。除视频任务单条路径只接受 `GET|DELETE` 外，非对话端点只接受 `POST`，其它方法 405。
  - 自定义渠道：按能力协议端点解析，同协议直通；Decisions ↔ System One 支持双向请求/响应桥接（`systemone` 与 `decisions` 能力互相包含，不可映射字段返回 400 `invalid_request`，Cloudflare `{success,result}` 自动解包）；OpenAI Video 与 Seedance Video 之间做双向请求/响应转换（prompt/content、seconds/duration、size 与 ratio/resolution 映射、状态与 `video_url`/`usage` 映射）。
  - 插件渠道：按 Magpie 原生元数据判定能力（模型 `capabilities.output`/`outputsSaid`，未声明时按模型名；System One/Decisions 需模型 `decides: true` 且 provider 配置 `decide: true`，否则分别返回 501 `unsupported_endpoint` 或 400 `invalid_request`，直连找不到 provider 返回 404 `plugin_provider_not_found`）；`@ai-sdk/google` 非 imagen 模型走 Gemini `generateContent` 生图/改图（仅非流式，返回 OpenAI Images JSON）；其他能力走插件 `base_url` 下的标准 OpenAI 兼容路径（剥离默认路径前导 `/v1`，不二次拼 `/v1`），由 Bun 宿主注入凭据并处理多账号 401/429 切号。请求/响应支持 JSON、multipart 与二进制/SSE 流式透传；`PluginFetchReply.account` 写入 `DebugHttpResponse.plugin_account`，用于 `onUsage` 中间件行的 `providerAccount` 与视频任务 `account_key`。
  - 视频任务记录存入 SQLite `plugin_entity` 的 `video_task` kind（零迁移，仅写入 HTTP 2xx 响应，写入时惰性清理 7 天前记录），按 API Key id 与渠道校验归属（不匹配 404，Key 失去渠道权限 403）；插件创建的任务会把实际服务账号写入 `account_key`，后续 `GET`/`DELETE` 固定该账号（`Single`，绝不轮换）。
- `channel detect-endpoints <id>` 是 L0 只读探测：用渠道**已存储**的 baseUrl / Key（以及已配置的 `endpoints` 覆盖）并行请求 4 种对话协议（`openai-chat` / `openai-responses` / `anthropic` / `gemini`），返回 `{ "endpoints": [{ "protocol", "supported", "statusCode", "reason" }] }`，`reason` 为 `supported` / `not_found` / `auth_error` / `rate_limited` / `server_error` / `unreachable` / `invalid_request`。`--model` 可选，用于指定探测模型；不传时按协议家族从渠道模型或内置默认值选择。请求体只接受 `{}` 或 `{ "model": "..." }`，未知字段、非字符串 `model` 或传入 `baseUrl` / `apiKey` 覆盖会在执行前 400。探测不会写数据库，也不会触发写授权弹窗。
- `channel delete` 是 L2；审批摘要与返回值都会带 `referencedRouteCount`，删除前先确认没有模型路由引用它。
- `channel fetch-models` / `channel test` 是 L0，只使用**已存储**的 baseUrl 与 Key；请求体里传 `baseUrl` 或 `apiKey` 会 400，防止用本机凭据探测任意地址。`test` 的 `--api-id` 用于公开 id 与厂商 id 不同时指定上游模型。
- `channel usage-templates` / `channel quotas` 是 L0 只读：分别返回内置用量查询模板元数据（`id` / `category` / `label` / `description` / `accountScope` / `requiresAccessToken` / `requiresUserId` / `defaultHosts`）与本机缓存的额度快照（按渠道分组，`entries[].keyRef` 是 Key 的 SHA-256 前 16 位或 `__account__`，`keyPreview` 是掩码，`source` 为 `builtin` / `path` / `plugin`）。缓存文件 `<data-dir>/plugins/custom-channel-quotas.json` **不进备份**，可随时重建。
- `channel usage-config <id>` 是 L1（`plugin.custom_channel.usage_config`），`PUT /v1/plugins/custom-channels/:id/usage-config`。body 为用量查询配置的局部补丁（camelCase：`enabled`、`mode`（`builtin` | `path`）、`templateId`、`baseUrl`、`apiKey`、`accessToken`、`userId`、`pathConfig`（`url` / `method` / `headers` / `body` / `extractExpr`）、`timeoutSecs`（2–30，0 回落 10）、`autoRefreshMinutes`（上限 1440））；省略字段保留已存值（包括已存凭据），`apiKey` / `accessToken` 传空串清除。`apiKey` / `accessToken` 或 `pathConfig.headers` 中鉴权命名的值含 `***` 会在授权前 400；空对象、只有未知字段、非对象或类型错误同样在授权前 400。`--json-body` 接受文件路径、内联 JSON（以 `{` 开头）或 `-`（stdin），`--file` 是互斥的文件别名。响应是脱敏后的渠道视图（同 `channel get`，含 `usageQuery`）。
- `channel refresh-usage <id> [--key-ref <KEY_REF>]` 是 L0：`POST /v1/plugins/custom-channels/:id/refresh-usage`，只用已存配置与凭据向用量端点查询并更新本机额度缓存，不修改渠道配置、不弹授权。可选 `--key-ref` 只刷新单个 Key（16 位 hex SHA-256 前缀）或 `__account__`（账号级模板）；不传时刷新全部启用 Key。请求体只允许 `{}` 或 `{ "keyRef": "..." }`，未知字段或非字符串 `keyRef` 返回 400；渠道不存在返回 404。
- `channel detect-usage <id>` 是 L0：`POST /v1/plugins/custom-channels/:id/detect-usage`，只使用渠道已存 baseUrl / Key 与已存 `usageQuery` 覆盖探测可能的用量模板（官方 host 与本地/回环 host 直接跳过，不发请求、不写数据库）。返回 `{ matched, templateId, reason, template, baseUrl, origin, preview }`，`reason` 为 `official_host` / `local_host_skipped` / `no_api_key` / `invalid_base_url` / `probe_sub2api` / `probe_newapi` / `not_detected` / `client_error`。请求体允许 `null` 或对象，但不得包含非空 `baseUrl` / `apiKey` 覆盖（与 `fetch-models` / `test` 同一安全规则，违反在授权前 400）。
- 把自定义渠道接到 CLI：`aitoolbox plugin link-cli <custom-id> --json-body <path|->`，其中 `providerId` 就是渠道 id、`pluginSpec` 为 `builtin:custom-channel`。渠道必须启用且至少配置一个模型。

### 2.10 人设（`persona`）

人设是可编辑的系统提示词。启用后人设引擎会在网关请求发往上游之前改写 system 提示词：`replace` 保留宿主提示词但去掉自我身份行，`strict` 只留人设，`append` 按 `appendPosition` 决定前后，`off` 不生效。人设记录与设置存 SQLite，不需要安装插件包。

```bash
aitoolbox persona list
aitoolbox persona get <id>
aitoolbox persona create --id <ID> --name <NAME> [--description <DESC>] [--harness <A,B>] [--model <A,B>] [--order <N>] (--body <TEXT> | --file <PATH>) [--json-body <path|->]
aitoolbox persona update <id> [--name <NAME>] [--description <DESC>] [--harness <A,B>] [--model <A,B>] [--order <N>] [--body <TEXT> | --file <PATH>] [--json-body <path|->]
aitoolbox persona delete <id>
aitoolbox persona use <id> [--no-enable]
aitoolbox persona mode replace|strict|append|off
aitoolbox persona enable
aitoolbox persona disable
aitoolbox persona settings [--enabled true|false] [--active <ID>] [--apply-target gateway_only|gateway_and_prompts] [--sync-prompt-clis <A,B>] [--mode replace|strict|append|off] [--append-position prepend|append] [--scope-mode all|include|exclude] [--scope-targets <A,B>] [--skip-subagents true|false] [--show-in-tray true|false] [--github-mirror <URL>] [--json-body <path|->]
aitoolbox persona import [--kind github|local_dir|agent_purge|markdown] [--source <REPO_OR_URL>] [--dir <PATH>] [--file <PATH>] [--id <ID>] [--name <NAME>] [--mirror <URL>] [--clear-mirror] [--overwrite true|false]
aitoolbox persona push <id> --cli <CLI_KEY> [--cli <CLI_KEY>...]
aitoolbox persona targets [--kind gateway|prompt]
```

- `persona list` / `persona get` / `persona targets` / `persona settings`（不带修改参数）都是 L0 只读。`persona get` 不存在时返回 404 `not_found`。
- `persona create` / `persona update` 是 L1（`persona.upsert`）。`create` 的 `--body` 与 `--file` 二选一，`body` 也可以放在 `--json-body` 里；`update` 是局部更新，省略的字段保留原值，URL 里的 `<id>` 始终覆盖 body 里的 `id`。`--file -` 与 `--json-body -` 不能同时使用（都读 stdin）。`--harness` / `--model` 用逗号分隔 glob（支持 `*` 与 `?`），省略或空列表表示任意工具/模型；`--order` 设置排序值。
- 人设正文不能为空；`create` 遇到已存在的 id 返回 409 `conflict`（不会静默覆盖），`update` 才允许覆盖。
- `persona delete` 是 L2 高风险删除。至少保留一个人设，删除最后一个会报错；删除当前激活人设时后端会自动切回 `neutral`（或第一个剩余人设），清理指向它的 `overrides`，并在 `gateway_and_prompts` 模式下把回落后的人设同步到 CLI 提示词。
- `persona use <id>` 把 `activePersonaId` 设为该人设并默认打开引擎；`--no-enable` 只切换不打开。`persona mode <mode>` 只改 `defaultMode`；`persona enable` / `persona disable` 只切换引擎开关。
- `persona settings` 带任一修改参数或 `--json-body` 时是 PUT 局部更新，不带参数时是 GET。`--scope-targets` / `--sync-prompt-clis` 用逗号分隔；`scopeMode` 为 `include` / `exclude` 时只对列表内的网关 target 生效。`--github-mirror ""` 会清空已存镜像，`--sync-prompt-clis ""` 会清空同步列表。
- 人设生效方式由 `applyTarget` 控制：默认 `gateway_only` 只改写网关流量，**绝不**写入任何 CLI 全局提示词文件；设为 `gateway_and_prompts` 且 `syncPromptClis` 非空后，切换人设或修改当前人设正文会自动把该人设同步写入这些 CLI 的提示词方案（固定名称 `Persona: <name>`）。同步失败只告警，不阻断设置保存。
- `persona import` 是 L1（`persona.import`）：`--kind` 默认 `github`，从仓库拉取 Markdown（默认仓库 `ZiChuanLan/some-magic`，可用 `--source` / `--mirror` 覆盖）；`local_dir` 读 `--dir`；`agent_purge` 读 `~/.agent-purge/personas`（`AGENT_PURGE_HOME` 可覆盖）；`markdown` 读 `--file`。镜像优先级：非空 `--mirror` > `--source` URL 内嵌镜像 > 已保存的镜像；空字符串视作未指定。`--clear-mirror` 会先清空已保存镜像。默认 `overwrite=true`；返回 `imported` / `skipped` / `errors` / `total`，被跳过的条目不是命令失败。导入覆盖当前激活人设时，会按 `applyTarget` 同步 CLI 提示词。
- `persona push <id> --cli <key>` 是 L1（`persona.push`）：把正文写入这些 CLI 的提示词方案（固定名称 `Persona: <name>`，已存在则更新并应用）。首次推送且目标 CLI 只有手写的本地提示词时，会先创建一个不应用的 `Original Local Backup` 方案保留原内容。Grok 目标超过 9,600 字符时按 UTF-8 字符边界截断，并在结果的 `message` 中注明。`--cli` 可重复或用逗号分隔；可用 `persona targets --kind prompt` 查看目标及其 `targetFile` / `layer` / `maxChars` / `note` 披露。`persona targets --kind gateway` 返回网关 target（CLI / Agent / 插件渠道 / 已缓存插件 Provider）及 `takenOver`，用于配置 `overrides` 或 `scopeTargets`。
- `POST /v1/plugins/personas/preview` 是 L0 纯内存计算，桌面页面用它展示改写前后对比；`aitoolbox` 没有对应子命令，需要时按 §5 的端点直接调用。

### 2.11 全局模型定价（`pricing`）

全局 `model_pricing` 表是**全系统唯一的价格事实源**：网关统计、请求记录明细、本地 Session 估算、模型路由，以及 Pi / OMP / OMO Native / OpenClaw 等同步都读取同一份数据。模型路由的 `modelCard` 只描述上下文长度、模态等能力，不保存独立价格副本；查询或修改价格统一用本节的 `pricing` 命令。

```bash
aitoolbox pricing list [--query <text>]
aitoolbox pricing resolve <modelId>
aitoolbox pricing set --model-id <modelId> --input <USD> --output <USD> [--display-name <name>] [--cache-read <USD>] [--cache-write <USD>] [--json-body <path|->]
aitoolbox pricing delete <modelId>
aitoolbox pricing sync
```

- 价格单位是**每百万 token 的美元数**；`--input` / `--output` 必填，`--cache-read` / `--cache-write` 省略时按 `0` 保存。价格可以是 `1.25` 这样的十进制字符串或 JSON 数字；负数、NaN、带指数的字符串等非法值会在授权前返回 400。
- `pricing list`（L0）返回完整价格表；`--query` 按 `model_id` / `display_name` 做 trim + 大小写不敏感的包含匹配（与桌面定价弹窗一致），价格字段不参与搜索。每行可带 `context_tiers` 分档数组；人类输出在有分档时紧凑追加 `tiers: >272K`（多个阈值逗号分隔；≥1M 且为 10K 整数倍的阈值以 M 表示并去掉尾零，如 `>1.05M`）。
- `pricing resolve <modelId>`（L0）走网关与模型路由共用的解析器：`matchKind=exact` 表示模型 id 精确命中某一行；`fallback` 表示通过命名空间/日期/effort 别名或前缀命中 `matchedModelId`。未命中返回 404 `not_found`。返回 `input` / `output` / `cacheRead` / `cacheWrite` 四个每百万 token 美元基础价格；命中行配置了长上下文档位时还会带 `contextTiers`。
- `pricing set`（L1，`gateway.pricing.upsert`）按 `model_id` 新增或覆盖一行；`--display-name` 省略或为空时默认使用 `model_id`。`--json-body` 接受 snake_case（`model_id` / `input_cost_per_million` / ...）、camelCase 或短名（`modelId` / `input` / `cacheRead` / `cache_write` 等），显式 flag 覆盖同名字段；还接受可选 `context_tiers`（或 `contextTiers`）数组，每项 `over_tokens`/`overTokens` 必填且 `> 0`，价格字段支持 `input`/`input_cost_per_million`、`output`/`output_cost_per_million`、`cache_read`/`cacheRead`/`cache_read_cost_per_million`、`cache_creation`/`cacheCreation`/`cache_write`/`cacheWrite`/`cache_creation_cost_per_million`（数值或非负十进制字符串，空串/`null` 表示继承基础价），每档至少填一项价格，阈值不得重复，返回时按 `over_tokens` 升序。未知顶层字段、档位未知键或非法值在授权前直接 400，不会被静默忽略。
- `pricing delete <modelId>`（L2，`gateway.pricing.delete`）只删除精确匹配的 `model_id`；不存在时在弹窗前返回 404。删除后所有依赖该行的统计与估算回退到未定价行为。模型 ID 含 `/` 时优先使用 `DELETE /v1/gateway/pricing?model=<id>`（CLI 默认走此形式）；如改用路径形式 `/v1/gateway/pricing/<id>`，必须先将 `/` 编码为 `%2F`。
- `pricing sync`（L1，`gateway.pricing.sync`）从后端内置的官方单一价格源 `model_pricing_v2.json`（主源 + 镜像回退，基础价与可选 `context_tiers` 同在一份文件）**只增量补齐缺失行**并带上其分档，不覆盖用户已修改的价格；已有行仅在首次未配置分档（`context_tiers = '[]'`）且基础四列仍等于官方默认价时由后端一次性回填官方分档，绝不覆盖用户改过的价格或主动清空的分档；返回 `inserted_count`、`source_url` 与 `attempts`。

### 2.12 应用设置与数据脱敏（`settings` / `privacy`）

```bash
aitoolbox settings [--json-body <path|->]
aitoolbox privacy settings [--json-body <path|->]
```

- `settings` 不带参数时是 GET（L0），返回应用设置 `AppSettings`（字段名 snake_case）。响应会把凭据字段遮罩为 `***`：`webdav.password`、`s3.access_key`、`s3.secret_key` 等；`proxy_url`、`webdav.url`、`s3.endpoint_url` 里的 URL userinfo（`scheme://user:pass@host`）也会变成 `scheme://***@host`。
- `settings --json-body` 是 PUT 局部更新（L1 `settings.update`）：只覆盖提交的顶层字段，嵌套对象递归合并、数组整体替换；`***` 或 secret 字段的 `null` 表示保留原密钥，空字符串表示清空。未知顶层字段、类型错误或空对象返回 400。**只校验顶层字段名**：嵌套对象里的拼写错误按 serde 语义被静默忽略，不会返回 400，写完请 GET 核对。写操作在桌面授权通过后才重新读取最新设置并合并，审批等待期间其它设置的写入不会被本次保存回退。**不要把 GET 的脱敏结果直接回写**；要保留密钥就省略对应字段。
- `privacy settings` 不带参数时是 GET（L0），返回网关数据脱敏设置原文：`enabled`、`rules`、`actions`、`words`、`words_any_case`、`words_whole`、`keep_key_shape`、`notify_masked`、`route_to`、`model`、`model_scores`。这些字段就是用户的脱敏配置（脱敏词、自定义规则 pattern），**不会**被 `***` 遮罩；不要把响应转发到外部或写进日志。
- `privacy settings --json-body` 是 PUT 局部更新（L1 `privacy.settings.update`）：只更新提交的顶层字段；`rules` / `actions` / `model` / `model_scores` 这些对象是整体替换，不是深合并。`route_to` 省略表示保留、`null` 表示清空、字符串表示设置。未知顶层字段、空对象或校验失败（如非法正则、规则 id 重复，错误码以 `privacy_` 开头）返回 400；嵌套对象内部的未知键按 serde 语义被忽略，不会单独报错。授权通过后后端从最新记录起只更新提交的字段，审批等待期间其它设置写入不会被回退。
- 三类设置的写操作都受 `read_only` 约束：只读模式下直接 403，CLI 退出码 4。

### 2.13 模型目录（`catalog`）

```bash
aitoolbox catalog status
aitoolbox catalog sync
```

- `catalog status`（L0 只读，`GET /v1/catalog/status`）查看当前生效的 `models.dev` 动态目录状态，不触发授权弹窗也不联网。返回字段：`source`（`cache` 表示已缓存远端目录，`bundled` 表示回退到应用内置目录）、`updatedAt`（ISO 时间戳，未缓存时为 `null`）、`providerCount` 与 `modelCount`（去重后的模型数）。人类输出在 `updatedAt` 为空时显示 `never`。
- `catalog sync`（L1，`catalog.sync`，`POST /v1/catalog/sync`）热刷新 L2 `models.dev` 动态目录：后端写入有效缓存后立即失效并重建预设运行时索引（L1 精校预设优先，L2 目录只用于 L1 未声明的模型）；返回同步后的轻量状态摘要（字段同 `catalog status`），不包含全量 `models` 列表。请求体必须是 `{}` 或空/`null`，出现任何顶层字段或非对象值在授权前返回 400；`read_only` 模式返回 403 `read_only`。
- 动态目录与全局 `model_pricing` 解耦：`catalog sync` 不会修改或覆盖 L1 精校预设（`preset_models.json`）与 `model_pricing` 价格表；导入 CC Switch / DeepLink / OpenCode 供应商及拉取模型时，仍按模型 ID 从目录自动补齐能力预设。

### 2.14 数据源读取器（`reader`）

只读数据源读取器是插件包声明的短命串行 worker（协议 v1，支持 `node` / `bun` / `binary` 三种运行时），用于把某个 CLI 的本地会话或标签目录交给插件读取。**插件的启用状态就是唯一开关**：启用插件的 reader 在其 `supports[].tools` 中精确声明的每个 `(toolKey, sourceKind)` 自动生效；禁用插件即恢复宿主内置读取器。没有单独的绑定记录，也不需要（也不存在）绑定命令。

```bash
aitoolbox reader list
aitoolbox reader probe --plugin-id <pluginId> --reader-id <readerId> [--tool <toolKey> --source-kind <sourceKind>] [--limit <N>]
aitoolbox reader runtime-probe <node|bun> [--path <PATH>]
```

- `reader list`（L0 只读）返回已安装插件声明的每个 reader：`pluginId`、`pluginName`、`readerId`、`runtime`、`entry`、`capabilities`、`supports`、`pluginEnabled`、`runtimeAvailable` / `runtimePath` / `runtimeSource`，以及 `activeTargets[]`。`activeTargets` 只包含**精确声明**的目标（通配 `*` / `agent:*` 与空 `tools` 不会出现），每项为 `{ toolKey, sourceKind, status, shadowedByPluginId? }`：`active`（生效并接管）、`shadowed`（与更早安装的启用插件冲突，被其覆盖）、`disabled`（插件未启用）、`unsupported`（宿主能力矩阵不支持该组合）。`runtimeAvailable=false` 表示对应运行时（`node` / `bun`）不可用，或 `binary` reader 的包内 entry 解析失败；先安装运行时或设置 `readerRuntimes.node`，不要误判为插件损坏。
- 自动路由的优先级：按已安装插件的显示顺序（`sortOrder`，未设置时按安装时间）取第一个**已启用**且精确声明该目标的 reader；同一目标被多个启用插件声明时，后面的标记为 `shadowed` 并给出 `shadowedByPluginId`。通配声明既不会自动接管，也不能作为 `reader probe` 的探测目标（仅允许无目标的纯握手探测）。宿主能力矩阵只接受：
  - 内置 `transcript`：`qodercli` / `qodercli_cn` / `claude` / `gemini`；
  - 内置 `dynamic_model_labels`：`qodercli` / `qodercli_cn`；
  - 动态插件 CLI：`agent:<id>` + `transcript`，要求该 agent 已安装并启用，且 `sessions.roots` 至少包含一个 `kind: "dir"` 的根；`agent:<id>` 下的其他 `sourceKind` 一律拒绝。

  `toolKey` / `sourceKind` 大小写不敏感并归一为小写；内置工具键匹配 `^[a-z0-9][a-z0-9_-]{0,39}$`，动态 Agent 键为 `agent:<id>`（`<id>` 匹配 `^[a-z0-9][a-z0-9_-]{0,39}$`），内置工具键以 `aitoolbox gateway clis --json` 与插件里保存的 `toolKey` 为准。
- `reader probe`（L1，`plugin.reader.probe`）执行一次显式只读探测：校验插件与 reader → 解析运行时 → 可选解析来源根 → 握手 → 可选 `discover` 抽样 → `shutdown`；不写数据库、不读取会话正文、不计入用量。省略 `--tool` / `--source-kind` 时只做握手。`--tool` 必须与 `--source-kind` 同时提供，只传 `--tool` 会在审批前 400；两者还必须通过 selector 正则、宿主能力矩阵，且该 reader 必须**精确声明**该目标（通配不算，与自动路由一致），否则在授权前 400（不会弹出审批窗）。对 `agent:<id>`，探测会从该 agent 的 manifest 解析目录会话根（`rootId` 与 `sessions.roots[].id` 一致），与真实会话共用同一组根。`--limit` 是正整数（服务端默认 20，最多 200）。结果里 `ok` / `stage` 表示是否成功以及停在哪个阶段（`discover` 失败就报 `discover`，不会误报 `shutdown`）；`errorCode` 使用协议稳定错误码（`permission_denied`、`not_found`、`invalid_path`、`unsupported`、`protocol_error`、`resource_limit`、`timeout`、`cancelled`、`runtime_missing`、`worker_crashed`、`source_truncated`）。探测失败通常仍返回 200 + `ok:false`，应检查 payload 而不是只看退出码。
- `reader runtime-probe`（L0 只读）只验证运行时可执行文件，不保存设置、不启动 worker、不写数据库。`runtime` 只接受 `node` / `bun`；省略 `--path` 或传空串时按 reader 的真实解析顺序探测：`node` 只看系统 PATH，`bun` 走手动路径 → 应用托管目录 → 系统 PATH。命令以 5 秒超时执行 `<path> --version`，并清理 `NODE_OPTIONS` / `BUN_OPTIONS` / `LD_PRELOAD` / `DYLD_INSERT_LIBRARIES`。返回 `{ "ok", "version", "resolvedPath", "source", "error" }`，`source` 为 `manual` / `system` / `managed`；探测失败仍返回 200 + `ok:false`，应检查 payload 而不是只看退出码。
- 生效 reader 失败时，导入、费用核查与重建都按错误处理并计入失败，**不会回退到宿主进程读取**；要恢复内置读取器，停用（禁用）该插件即可。读取器中不存在“过期绑定”概念，插件升级后按最新 manifest 重新计算路由。
- 运行时路径：`aitoolbox plugin settings --node-path <PATH>` 设置 Node.js，`--clear-node-path` 清除并回退自动探测；保存前可先用 `reader runtime-probe node --path <PATH>` 验证可执行文件。`readerRuntimes` 还接受 `bun` / `binary` 键（为将来保留），但当前只有 `node` 参与 reader 运行时解析；`binary` reader 直接执行包内 entry。
- Reader 限额与超时用 `plugin settings --reader-max-file-mb` / `--reader-job-timeout-secs` / `--reader-idle-timeout-secs` 设置（见 `plugin settings` 一节）。超过单文件上限时 `read` 返回 `resource_limit`；`0` 表示不限制，但 idle 超时始终保留。

### 2.15 Skills（`skills`）

```bash
aitoolbox skills list
aitoolbox skills update <id>
```

- `skills list`（L0 只读，`GET /v1/skills`）返回所有已托管 Skill 的元数据数组（`ManagedSkillDto`）：`id`、`name`、`source_type`、`source_ref`、`central_path`、`management_enabled`、`enabled_tools`、`source_health`、`content_hash` 与按工具列出的 `targets`（每项含 `tool`、`mode`、`status`、`target_path`、`synced_at`，失败或跳过时可能带 `error_message`）。人类输出每行 `<id>  <name>  source=<type>  tools=<list|->`，管理被禁用时追加 `[disabled]`，来源健康度非 `ok` 时追加 `health=<source_health>`。
- `skills update <id>`（L1，`skill.update`，`POST /v1/skills/:id/update`）从源重新拉取并刷新中央仓库内容，并按工具重新同步受影响的目标；`local` / `git` / `central` / `builtin` 四类来源可更新，其它来源在授权前返回 400 `unsupported`。请求体必须是 `{}` 或空/`null`，出现任何顶层字段在授权前返回 400；`<id>` 为空或仅空白时在本地报用法错误（退出码 2）。`--timeout` 对 `update` 至少按 600 秒执行（覆盖 git 拉取与桌面授权等待）。
- 返回 `UpdateResultDto`：`skill_id`、`name`、`content_hash`、`source_revision`、`updated_targets`、`content_changed`（中央仓库内容是否真正变化），以及 `targets[]`（每项 `{ tool, mode, status, target_path, synced_at, error }`，`status` 为 `ok` / `error` / `skipped`）。人类输出打印 `skill` / `name` / `hash`、存在时的 `revision`、`changed` 与逐行 `tool  mode  status  target_path  [error]`。
- 单目标失败不会中止其余目标：中央内容已刷新但至少一个目标 `status="error"` 时，HTTP 返回 500 `skill_sync_failed`（CLI 退出码 5），`error.message` 汇总 Skill 名称、`content_hash`、失败数量与每个 `tool: error`，完整结果放在 `error.details`；失败目标已写回 `sync_details` 的 `status="error"` 并保留原 `target_path` / `mode` / `synced_at`。修复工具目录或权限后重跑同一条 `skills update <id>` 即可：即使中央内容未变，之前 `status="error"` 的目标也会自动重试并在成功后清除错误。内置工具未安装属于 `status="skipped"`（`error` 为 `tool is not installed`），不算失败、不会返回 500。`management_enabled=false` 的 Skill 只刷新中央仓库内容，不同步任何工具（`targets` 为空）。
- 命令名也接受单数别名 `skill`；文档与脚本统一写 `skills`。

### 2.16 MCP（`mcp`）

```bash
aitoolbox mcp list
aitoolbox mcp get <id>
aitoolbox mcp tools
aitoolbox mcp create --name <name> --type <stdio|http|sse> --command <cmd> [--arg <ARG>]... [--url <URL>] [--tool <TOOL>]... [--description <TEXT>] [--tag <TAG>]... [--timeout <MS>] [--json-body <PATH|->]
aitoolbox mcp update <id> [--name <name>] [--type <stdio|http|sse>] [--command <cmd>] [--arg <ARG>]... [--url <URL>] [--tool <TOOL>]... [--clear-tools] [--description <TEXT>] [--tag <TAG>]... [--clear-tags] [--timeout <MS>] [--clear-timeout] [--json-body <PATH|->]
aitoolbox mcp delete <id>
aitoolbox mcp enable-tool <id> --tool <TOOL>
aitoolbox mcp disable-tool <id> --tool <TOOL>
aitoolbox mcp enable <id> [--restore-previous] [--tool <TOOL>]...
aitoolbox mcp disable <id>
aitoolbox mcp sync [--tool <TOOL>]
aitoolbox mcp scan
aitoolbox mcp import --tool <SOURCE_TOOL> [--target-tool <TOOL>]... [--no-follow-cc-switch-marks]
```

- 通用：所有 `<id>` 为空/仅空白、`--tool` 或 `--target-tool` 值为空时在本地报用法错误（退出码 2，不读取发现文件也不连接应用）。返回的 `McpServerDto` 在响应边界做**双层脱敏**：先 `redact_value`（覆盖 `server_config.env` 的密钥、URL userinfo 等），再检查 `server_config.headers` / `server_config.http_headers` 中命中 `is_secret_header_name` 的键（`Authorization`、`X-API-Key`、`X-Key`、`Proxy-Authorization`、`Api-Key` 等），非空值统一替换为 `***`；`bearer_token_env_var` 和非敏感头（如 `X-Trace`）保持可读。**`server_config` 里的 env、headers 和密钥只能通过 `--json-body`（文件或 `-` stdin）提交，不要写进 argv**；`create` / `update` 的显式 CLI 参数会覆盖 `--json-body` 中的同名字段（`--command` / `--arg` / `--url` 写入 `server_config` 对象，保留其中已有的 `env`、`headers` 等其它键，不产生重复的 snake_case/camelCase 别名）。
- `mcp list`（L0，`GET /v1/mcp/servers`）返回全部 `McpServerDto`；人类输出每行 `<id>  <name>  type=<type>  tools=<list|->`，禁用时追加 `[disabled]`，`sync_details` 中有 `status="error"` 时追加 `errors=<N>`。
- `mcp get <id>`（L0，`GET /v1/mcp/servers/:id`）返回单个 `McpServerDto`（不存在 404）；人类输出 `id` / `name` / `type` / `enabled` / `tools`、存在时的 `timeout`（毫秒），以及 `sync:` 下逐行 `tool  status  [error_message]`。`server_config` 永不打印。
- `mcp tools`（L0，`GET /v1/mcp/tools`）返回支持 MCP 的 `RuntimeToolDto` 数组；人类输出每行 `<key>  <display_name>  [installed|not-installed]  <mcp_config_path|->`。
- `mcp create`（L1，`mcp.server.create`，`POST /v1/mcp/servers`）：body 必须是 JSON 对象，顶层只接受 `name`、`server_type`/`serverType`、`server_config`/`serverConfig`、`enabled_tools`/`enabledTools`、`description`、`tags`、`timeout`；未知顶层字段、同义字段同时出现、非对象、类型错误都在授权前 400。`server_type` 只接受 `stdio` / `http` / `sse`（大小写不敏感，归一为小写）。`server_config` 必须是 JSON 对象且不得包含 `***`（掩码不可写回，400）：`stdio` 要求非空字符串 `command`，`http` / `sse` 要求非空字符串 `url`。`enabled_tools` 每项 trim、去重保序，且必须存在于支持 MCP 的运行时工具列表，否则 400。`timeout`（OpenCode 顶层毫秒字段，单位 ms；Codex/Grok 的秒级超时放在 `server_config.startup_timeout_sec` / `tool_timeout_sec`）必须是正整数（或省略/null）。`--json-body` 的字段拼写（含 camelCase）会被保留，CLI 参数覆盖同名字段。审批摘要只含操作、Server 名称、类型与工具键，**绝不包含 `server_config`**。
- `mcp update <id>`（L1，`mcp.server.update`，`PATCH /v1/mcp/servers/:id`）：局部更新，顶层字段与 `create` 相同且严格拒绝未知字段；空对象或没有任何修改字段的 CLI 调用在本地报用法错误（退出码 2）。`description` 只能为字符串，`description: null` 400（空字符串 `""` 可写入以清空）；`timeout`（毫秒，单位 ms）是三态：省略保留旧值，`null` 清除，正整数设置，`<= 0` 或非整数 400。请求在授权前先针对当前原始记录做一次“试合并 + 校验”（不存在 404、缺少 `command` / `url` 等 400，不弹审批窗）；审批通过后**重新读取最新原始记录**再做 secret-preserving 合并（`merge_patch_preserving_secrets`：`***`、省略的键或 secret 键上的 `null` 保留原密文，`""` 清空），并沿用最新记录的 `timeout`（避免隐含覆盖）。`enabled_tools` / `tags` 更新为整体替换（trim、去重保序；`enabled_tools` 仍校验工具键）。CLI 的 `--clear-tools` / `--clear-tags` / `--clear-timeout` 分别与 `--tool` / `--tag` / `--timeout` 互斥。
- `mcp delete <id>`（L2，`mcp.server.delete`，`DELETE /v1/mcp/servers/:id`）：body 必须是空 / `null` / `{}`（其它字段 400）；授权前确认 Server 存在（404），审批后再次确认仍存在再调用删除；成功返回 `{ "ok": true, "id": "<id>" }`。
- `mcp enable-tool <id> --tool <TOOL>` / `mcp disable-tool <id> --tool <TOOL>`（L1，`mcp.server.set_tool`，`PUT /v1/mcp/servers/:id/tools/:tool`）：body 只接受 `{ "enabled": true|false }`（缺字段、未知键、非布尔 400）。Server 不存在 404；`management_enabled=false` 400；未知工具键 400（均在授权前）。审批后重新读取并确认；目标状态已满足时幂等不调用切换，否则调用 `mcp_toggle_tool`，最后返回重新读取并脱敏后的 `McpServerDto`。
- `mcp enable <id> [--restore-previous] [--tool <TOOL>]...`（L1，`mcp.server.enable`，`POST /v1/mcp/servers/:id/enable`）：body 可为 `null` / `{}` 或 `{ "restorePrevious"?: bool, "tools"?: string[] }`；未知键、错误类型、`restorePrevious: true` 与非空 `tools` 同时出现（400）、`tools` 中的未知工具键（400）均在授权前拒绝；Server 不存在 404。审批后再次确认存在，调用 `mcp_set_management_enabled(..., true)` 取回 `previous_tools`；要恢复的列表优先用显式 `tools`（即使为空数组也不自动恢复），否则在 `restorePrevious: true` 时用 `previous_tools`，都不满足则不恢复。非空时调用 `mcp_restore_tools`。返回 `{ "server": <脱敏 McpServerDto>, "previousTools": [...], "syncResults": [...] }`（人类输出 Server 摘要、`previous tools` 与逐行 `sync results`）；任一恢复同步 `success=false` 时返回 500 `mcp_sync_failed`，完整已脱敏结果放在 `error.details`。
- `mcp disable <id>`（L1，`mcp.server.disable`，`POST /v1/mcp/servers/:id/disable`）：body 只接受空 / `null` / `{}`；授权前检查存在（404），审批后再确认存在，调用 `mcp_set_management_enabled(..., false)`（会从各工具移除并记录 `disabled_previous_tools`），返回重新读取并脱敏后的 `McpServerDto`。
- `mcp sync [--tool <TOOL>]`（L1，`mcp.sync`，`POST /v1/mcp/sync`）：body 可为 `null` / `{}` / `{ "tool": "<toolKey>" }`；未知键、空字符串、非字符串 400；指定 `tool` 时在授权前校验其存在于支持 MCP 的运行时工具列表（`get_mcp_runtime_tools`；仅支持 Skills 的内置工具如 `trae` / `shared_agents` / `qclaw` 返回 400，不弹审批窗）。审批后调用 `mcp_sync_to_tool` 或 `mcp_sync_all`；响应 `{ "tool": <tool|null>, "results": [...] }`，每条结果包含 `tool`、`success`、`error_message` 以及来源 `server_id` / `server_name`（历史载荷可省略）。任意结果 `success=false` 时返回 500 `mcp_sync_failed`，`error.details` 为 `{ "tool": ..., "results": [...] }`（已脱敏）；`error.message` 含失败的 `server_name/tool: error`。CLI 本地超时至少 180 秒。
- `mcp scan`（L0，`GET /v1/mcp/scan`）扫描已安装工具中可导入的 MCP Server（不弹授权、不写库），返回 `total_tools_scanned`、`total_servers_found` 与 `servers[]`；每个 `servers[].server_config` 同样经过上述双层脱敏。人类输出统计与逐行 `<tool_key>  <name>  type=<server_type>`。
- `mcp import --tool <SOURCE_TOOL> [--target-tool <TOOL>]... [--no-follow-cc-switch-marks]`（L1，`mcp.import`，`POST /v1/mcp/import`）：body 必须是 JSON 对象，只接受必填非空 `toolKey`（兼容 `tool_key`）、可选 `enabledTools`（兼容 `enabled_tools`，字符串数组，每项须为支持 MCP 的运行时工具）、可选 `followCcSwitchMarks`（兼容 `follow_cc_switch_marks`，布尔）；未知键、空串、类型错误 400。`toolKey` 为合成来源前缀 `cc_switch`、`plugin::`、`antigravity_plugin::`、`antigravity_wsl_mcp::` 时不校验静态运行时工具表，其余必须存在于支持 MCP 的运行时工具列表（`get_mcp_runtime_tools`，仅支持 Skills 的工具返回 400）。审批后调用 `mcp_import_from_tool` 并返回脱敏的 `McpImportResultDto`（`servers_imported` / `servers_skipped` / `servers_duplicated` / `errors`；人类输出同名统计行）。CLI `--target-tool` 映射为 `enabledTools`，`--no-follow-cc-switch-marks` 写入 `followCcSwitchMarks: false`；本地超时至少 180 秒。
- CLI 的 `create` / `update` 中 `--timeout <MS>` 表示 MCP Server 自身的 OpenCode 毫秒超时（`McpServer.timeout`，单位 ms；秒级字段请写进 `--json-body` 的 `server_config.startup_timeout_sec` / `tool_timeout_sec`）；需要调整本地请求/授权等待超时时，把全局 `--timeout`（秒）写在 `mcp` 之前（例如 `aitoolbox --timeout 300 mcp create ... --timeout 60000`）。`mcp scan` / `mcp sync` / `mcp import` 的本地超时下限为 180 秒（`max(--timeout, 180)`）。
- `read_only` 模式下所有写路由在授权弹窗前直接返回 403 `read_only`（退出码 4）；`approvalMode` 等策略与其它写域一致。

### 2.17 前端页面 `window.localStorage`（`ui-storage`）

`ui-storage`（别名 `local-storage`）经控制面桥接当前运行中的 AI Toolbox 前端页面，查看、修改、删除或清除页面的 `window.localStorage`。它适合管理表格列宽、列显隐、分页条数、筛选与侧栏折叠等纯前端偏好（例如 `ai-toolbox:gateway-requests:column-widths`、`ai-toolbox:plugin-accounts:column-widths`），**不读写 SQLite 或任何受管配置文件**。

```bash
aitoolbox ui-storage list [--prefix <PREFIX>] [--keys-only]
aitoolbox ui-storage get <key>
aitoolbox ui-storage set <key> (--value <TEXT> | --value-stdin | --json-value <JSON>)
aitoolbox ui-storage delete <key>
aitoolbox ui-storage clear (--prefix <PREFIX> | --all)
```

- 所有子命令都依赖活跃的前端窗口/面板：控制面把请求转发给页面，5 秒内无页面应答、事件派发失败或桥接提前关闭时返回 HTTP 503 `ui_unavailable`（CLI 退出码 5，`--json` 的 `error.code=ui_unavailable`）。这**不是授权失败，也不是应用未运行**；请确认 AI Toolbox 窗口/面板已打开且前端桥接已挂载。无头 / Docker 部署没有可操作的前端页面，同样返回 `ui_unavailable`。
- 所有响应在控制面响应边界经 `redacted` 脱敏：`value` 中类似凭据的文本（如 `apiKey`、`token`）会显示为 `***`，不要把脱敏结果当作页面里的原始值，也不要把含敏感数据的值转发到外部或写进日志。`set` 的审批摘要只含 key 与字节数，`delete` / `clear` 只含 key 或 prefix，绝不回显 value。
- `ui-storage list [--prefix <PREFIX>] [--keys-only]`（L0，`GET /v1/ui/storage`）：query 只接受 `prefix`（URL 编码）与 `keysOnly=true|false|1|0`；CLI 在 `--prefix` 非空时发送 `prefix=...`，`--keys-only` 发送 `keysOnly=true`。返回 `{ "count": N, "items": [{ "key", "sizeBytes", "value"? }] }`（`--keys-only` 时省略 `value`）。人类可读输出空时打印 `(no localStorage keys)`，否则逐行 `<key>  <sizeBytes> B  <preview>`：preview 把 `\r` / `\n` / `\t` 转义为 `\\r` / `\\n` / `\\t`，超过 80 字符截断并追加 `...`。`--json` 原样输出完整响应。
- `ui-storage get <key>`（L0，`GET /v1/ui/storage/item?key=<percent_encoded_key>`）：返回 `{ "key", "exists": true, "value", "sizeBytes" }`；key 不存在返回 404 `not_found`（退出码 5）。人类可读输出 `key` / `exists` / `size bytes` 与**完整** `value`（不截断）。
- `ui-storage set <key> (--value <TEXT> | --value-stdin | --json-value <JSON>)`（L1，`ui.storage.set`，`PUT /v1/ui/storage/item`）：`--value`、`--value-stdin`、`--json-value` 三者必须恰好提供一个（clap 冲突或本地校验失败退出码 2）。`--value` 是字面字符串（允许空串与 `-` 开头的值）；`--value-stdin` 从 stdin 读取并只裁掉末尾 CR/LF（保留内部换行）；`--json-value <JSON>` 先在本地用 `serde_json` 校验合法 JSON，再序列化为**紧凑 JSON 字符串**作为 value（非法 JSON 本地退出码 2）。body 为 `{ "key": key, "value": value }`；key 不能为空（不做 trim，首尾空白是合法 key 字符）。服务端限制单值 ≤ 1 MiB（1,048,576 字节），超限在授权前返回 400。返回 `{ "key", "sizeBytes", "previousExists" }`，人类输出 `key` / `size bytes` / `previous: existed|not set`。
- `ui-storage delete <key>`（L1，`ui.storage.delete`，`DELETE /v1/ui/storage/item?key=<percent_encoded_key>`）：不发送请求体；返回 `{ "key", "removed": true|false }`（key 原本不存在时 `removed=false`，不报错），人类输出 `key` / `removed: yes|no`。
- `ui-storage clear (--prefix <PREFIX> | --all)`（L2，`ui.storage.clear`，`POST /v1/ui/storage/clear`）：`--prefix` 与 `--all` 必须恰好提供一个；都省略、同时给出、或 `--prefix` 为空串时本地退出码 2（防止手滑清空）。body 为 `{ "prefix": prefix }` 或 `{ "all": true }`；返回 `{ "removedCount", "removedKeys": [...] }`，人类输出 `removed: N key(s)` 并逐行列出被删除的 key。
- 典型用法（表格列宽等前端偏好）：

  ```bash
  # 查看前端偏好键（只看 key 与大小）
  aitoolbox ui-storage list --prefix "ai-toolbox:" --keys-only
  # 读取请求明细表的列宽（value 是 JSON 对象字符串，如 {"time":240,"model":180}）
  aitoolbox ui-storage get "ai-toolbox:gateway-requests:column-widths" --json
  # 用 JSON 值整体改写列宽（本地校验并紧凑序列化为字符串）
  aitoolbox ui-storage set "ai-toolbox:gateway-requests:column-widths" --json-value '{"time":240,"model":180}'
  # 从 stdin 写入
  printf '%s' '{"time":220}' | aitoolbox ui-storage set "ai-toolbox:gateway-requests:column-widths" --value-stdin
  # 删除单个键，让表格恢复默认列宽
  aitoolbox ui-storage delete "ai-toolbox:gateway-requests:column-widths"
  # 按前缀清除所有表格列宽（L2，会弹桌面确认）
  aitoolbox ui-storage clear --prefix "ai-toolbox:"
  # 清空全部 localStorage（L2，谨慎）
  aitoolbox ui-storage clear --all
  ```

- 写入或清除后，已打开的页面会通过窗口事件（`ai-toolbox:ui-storage-changed`）同步刷新；修改后用 `aitoolbox ui-storage get <key> --json` 核对。已知路径上的错误方法返回 405 `method_not_allowed`，未知形状返回 404。

## 3. `cliKey`、来源类型与能力矩阵

`aitoolbox cli list --json` 是能力的唯一权威来源；下表是 16 个内置 CLI 的当前矩阵，避免直接调用不支持的能力。

| `cliKey` | `kind` | `providerCrud` | `modelCrud` | `config` | `configReadOnly` | `prompts` | `apply` | `test` |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| `claudecode` | database | ✓ | ✓ | ✓ | — | ✓ | ✓ | ✓ |
| `claudedesktop` | database | ✓ | ✓ | ✓ | — | ✓ | ✓ | ✓ |
| `codex` | database | ✓ | ✓ | ✓ | — | ✓ | ✓ | ✓ |
| `grok` | database | ✓ | ✓ | ✓ | — | ✓ | ✓ | ✓ |
| `kimi` | database | ✓ | ✓ | ✓ | — | ✓ | ✓ | ✓ |
| `geminicli` | database | ✓ | ✓ | ✓ | — | ✓ | ✓ | ✓ |
| `zcode` | database | ✓ | ✓ | ✓ | — | ✓ | ✓ | ✓ |
| `opencode` | file | ✓ | ✓ | ✓ | — | ✓ | ✓ | ✓ |
| `openclaw` | file | ✓ | ✓ | ✓ | — | — | ✓ | ✓ |
| `pi` | file | ✓ | ✓ | ✓ | — | ✓ | ✓ | ✓ |
| `oh_my_pi` | file | ✓ | ✓ | ✓ | — | ✓ | ✓ | ✓ |
| `omo_native` | file | ✓ | ✓ | ✓ | — | ✓ | ✓ | ✓ |
| `hermes` | file | ✓ | ✓ | ✓ | — | ✓ | ✓ | ✓ |
| `dsh` | file | ✓ | ✓ | ✓ | — | ✓ | ✓ | ✓ |
| `workbuddy` | file | ✓ | ✓ | — | — | — | — | ✓ |
| `codebuddy` | file | ✓ | ✓ | ✓ | ✓ | ✓ | — | ✓ |

- Antigravity 不再是静态 `cliKey`：App/CLI 通过内置插件 Agent（`antigravity_app` / `antigravity_cli`）管理，官方账号与提示词在插件页面操作。
- `workbuddy` 没有独立全局配置文件，`config` 为 `false`；模型走 `provider`/`model` 命令。
- `codebuddy` 的 `settings.json` 由产品拥有，`config` 可读、`configReadOnly=true`，写入返回 `read_only` 403。
- 不支持 ≠ 授权失败：`unsupported` 是能力边界，换命令或换 CLI；`read_only` 才是用户策略拒绝。

别名：`claude` → `claudecode`、`gemini` → `geminicli`、`omp` / `oh-my-pi` → `oh_my_pi`、`omo` → `omo_native`。

## 4. 授权与退出码

| 退出码 | 含义 | 处理 |
| --- | --- | --- |
| `0` | 成功 | 读取 stdout |
| `2` | 参数错误（未知 cliKey、缺参数、Key 环境变量不存在） | 修正命令后重试 |
| `3` | 应用未运行 / 控制面关闭 / 令牌失效 | 请用户启动应用并在设置中启用 |
| `4` | 用户拒绝、授权超时、只读模式或能力不支持 | **不要重试**；按 `--json` 的 `error.code` 区分后向用户说明 |
| `5` | 执行错误（校验失败、上游失败、404、方法不允许等） | 读取 stderr/`--json` 错误体，修复后重试一次 |

`--json` 错误体的 `error.code` 会原样保留服务端 code；退出码 `4` 的决策表：

| `error.code` | 含义 | Agent 的正确反应 |
| --- | --- | --- |
| `approval_denied` | 用户在桌面点了拒绝 | 停止；说明被拒绝的操作，等待新指示 |
| `approval_timeout` | 桌面弹窗超时 | 停止；提示用户可调大 `approvalTimeoutSecs` 或当前 `--timeout`，不要连续重试 |
| `request_timeout` | CLI 本地 `--timeout` 先到期（常见于写操作还在等桌面授权，或服务端很慢） | 停止；把 `--timeout` 调到 `approvalTimeoutSecs` 以上再试一次，不要当成应用未运行 |
| `read_only` | 控制面处于只读模式 | 停止写操作；请用户在设置里切换授权模式 |
| `unsupported` | 该 CLI/能力不存在（如 WorkBuddy 的 `config`） | 换 CLI 或换能力；不要重试、不要尝试改数据库 |

退出码 `5` 的常见 code：`bad_request`、`not_found`、`conflict`、`method_not_allowed`、`internal_error`、`skill_sync_failed`、`mcp_sync_failed`、`ui_unavailable`。`skill_sync_failed` 表示 Skill 内容已刷新但部分工具目标同步失败：按 `error.message` / `error.details.targets[]` 修复对应工具目录或权限后重试一次（重跑会只重试失败目标）。`mcp_sync_failed` 表示 MCP 同步（`mcp sync` 或 `mcp enable` 的恢复同步）至少有一个目标失败：按 `error.message` / `error.details.results[]`（`mcp enable` 为 `error.details.syncResults[]`）中的 `server_name`、`tool`、`error_message` 修复对应工具配置后重试一次。`ui_unavailable`（HTTP 503，`ui-storage` 系列）表示控制面无法在当前前端页面执行 `window.localStorage` 操作：没有活跃的前端窗口/面板、页面 5 秒内未应答，或事件派发失败（无头 / Docker 部署同样如此）；它属于执行错误（退出码 5），不是授权失败也不是应用未启动，先打开 AI Toolbox 窗口/面板后重试，仍失败就报告事实，不要绕过控制面直接改前端存储。其它 code 可以修正参数/目标后重试一次。

授权请求会显示在桌面模态框：

- L1（可逆写法）：新增/修改供应商、模型、配置、提示词、应用配置、切换网关主 Provider、调整插件/中间件执行顺序、刷新插件 Provider 模型列表、同步插件工具 MCP server、创建/更新/启停/导入模型路由、设置模型路由 target 条件、修改模型路由全局策略、创建/更新自定义渠道、修改自定义渠道用量查询配置（`channel usage-config`）、修改插件渠道标签、创建/更新/导入/重排人设、推送人设到 CLI、保存人设设置、探测数据源读取器、创建/更新/复制/立即运行/停止/执行动作插件定时任务（`plugin.task.create` / `plugin.task.patch` / `plugin.task.duplicate` / `plugin.task.run` / `plugin.task.stop` / `plugin.task.action`）、保存/导入/更新/预览任务脚本（`plugin.task_script.save` / `plugin.task_script.import` / `plugin.task_script.patch` / `plugin.task_script.preview`）、保存/测试/发送任务通知（`plugin.task_notify.save` / `plugin.task_notify.test` / `plugin.task_notify.send`）、保存/测试 CF 自动求解设置与新增/更新/重排求解服务（`plugin.task_captcha.save` / `plugin.task_captcha.test` / `plugin.task_captcha.service_add` / `plugin.task_captcha.service_update` / `plugin.task_captcha.service_reorder`）、切换自动签到总开关、创建/更新/启停签到计划、立即运行签到计划、保存签到补签设置（`plugin.checkin.set_enabled` / `plugin.checkin.upsert_plan` / `plugin.checkin.set_plan_enabled` / `plugin.checkin.run_plan` / `plugin.checkin.save_retry`）、切换插件 API 密钥验证开关、修改插件网关非本机访问与来源 IP 白名单（全局或单密钥）、创建/更新/启停插件 API 密钥、重置插件 API 密钥限流计数（`plugin.api_key.reset_rate_limit`）、配置网关 IP 封禁策略与手动封禁/解封/清空 IP（`plugin.api_key.set_ip_ban_policy` / `plugin.api_key.ban_ip` / `plugin.api_key.unban_ip` / `plugin.api_key.clear_ip_bans`）、修改应用设置、修改网关设置、修改数据脱敏设置、新增/修改全局模型定价、同步官方定价列表、更新单个已托管 Skill（`skill.update`）、创建/更新/启用/禁用 MCP Server 与工具绑定（`mcp.server.create` / `mcp.server.update` / `mcp.server.set_tool` / `mcp.server.enable` / `mcp.server.disable`）、同步 MCP（`mcp.sync`）、导入 MCP Server（`mcp.import`）、保存搜索聚合配置（`plugin.search.save_config`）、更新搜索源配置（`plugin.search.set_source`）、清空搜索缓存（`plugin.search.clear_cache`）、设置渠道账号策略（`plugin.provider.account_strategy`）、设置渠道代理（`plugin.provider.proxy`）、设置账号代理（`plugin.account.proxy`）、启用/禁用插件账号（`plugin.account.enabled`）、重排渠道账号（`plugin.account.reorder`）、更新插件渠道排序（`plugin.channel_sort`）、更新插件页面排序（`plugin.page_sort`）、更新插件页面策略（`plugin.page_policy.save`）、修改/删除前端页面 localStorage 单个键（`ui.storage.set` / `ui.storage.delete`）。
- L2（高风险）：删除供应商、停止网关、接管/恢复 CLI、卸载插件、远程安装插件、插件更新（会下载并执行新版本插件代码）、删除模型路由、删除自定义渠道、删除人设、删除插件定时任务（`plugin.task.delete`）、清空任务运行记录（`plugin.task.clear_runs`）、删除任务脚本（`plugin.task_script.delete`）、删除 CF 自动求解服务（`plugin.task_captcha.service_delete`）、删除签到计划（`plugin.checkin.delete_plan`）、清空签到记录（`plugin.checkin.clear_runs`）、轮换插件 API 密钥、删除插件 API 密钥、删除全局模型定价、删除 MCP Server（`mcp.server.delete`）、清除前端页面 localStorage 键（按前缀或全部，`ui.storage.clear`）。
- L0（只读）：所有 `list` / `get`、插件诊断、`plugin market`、`plugin tasks list` / `plugin tasks get` / `plugin tasks runs` / `plugin tasks cron-preview` / `plugin tasks scripts list` / `plugin tasks scripts get` / `plugin tasks scripts parse` / `plugin tasks scripts export` / `plugin tasks notify get` / `plugin tasks captcha get` / `plugin page-policy get`、`plugin checkin status` / `plugin checkin runs`、`plugin api-keys list` / `plugin api-keys get` / `plugin api-keys usage` / `plugin api-keys limit-status` / `plugin api-keys ip-bans list`、`reader list` / `reader runtime-probe`、`route settings` 不带修改参数、`channel fetch-models` / `channel detect-endpoints` / `channel test` / `channel usage-templates` / `channel quotas` / `channel refresh-usage` / `channel detect-usage`（只使用已存凭据发起网络探测并更新本机额度缓存，不写配置）、`persona targets`、`persona settings` 不带修改参数、`pricing list` / `pricing resolve`、`skills list`、`mcp list` / `mcp get` / `mcp tools` / `mcp scan`、`POST /v1/plugins/personas/preview`、`plugin search list` / `plugin search config`（不带修改参数）/ `plugin search query` / `plugin search fetch`、`ui-storage list` / `ui-storage get`。
- `read_only` 模式下所有写操作直接返回 403；停止控制面或切到 `read_only` 时挂起弹窗会立即过期，CLI 得到退出码 4。
- 不要尝试通过直接改 SQLite、CLI 配置文件或调用内部 IPC 来绕过授权。`control.json` 只在 §1.1 的降级场景中于内存内读取 `url`/`token`，不写回、不回显。授权是用户对信任边界的决定。

## 5. 相关端点（排障时看）

```text
GET    /v1/status
GET    /v1/clis
GET    /v1/clis/:cli/providers
POST   /v1/clis/:cli/providers
PATCH  /v1/clis/:cli/providers/:id
DELETE /v1/clis/:cli/providers/:id
POST   /v1/clis/:cli/providers/:id/apply
POST   /v1/clis/:cli/providers/:id/test
POST   /v1/clis/:cli/providers/:id/fetch-models
POST   /v1/clis/:cli/providers/:id/models
DELETE /v1/clis/:cli/providers/:id/models/:modelId
PUT    /v1/clis/:cli/providers/:id/default-model
GET    /v1/clis/:cli/config?scope=...
PUT    /v1/clis/:cli/config?scope=...
POST   /v1/clis/:cli/config/extract?scope=...
GET    /v1/clis/:cli/prompts
GET    /v1/clis/:cli/paths
GET    /v1/gateway/status
GET    /v1/gateway/clis
POST   /v1/gateway/start|stop|restart
GET    /v1/gateway/logs?cliKey=...
GET    /v1/gateway/dedupe-diagnose?cliKey=...&limit=20
POST   /v1/gateway/health/reset
POST   /v1/gateway/takeover/engage|restore|switch
GET    /v1/gateway/settings
PUT    /v1/gateway/settings
GET    /v1/gateway/pricing
GET    /v1/gateway/pricing/resolve?model=<id>
PUT    /v1/gateway/pricing
DELETE /v1/gateway/pricing?model=<id>
POST   /v1/gateway/pricing/sync
GET    /v1/settings
PUT    /v1/settings
GET    /v1/privacy/settings
PUT    /v1/privacy/settings
GET    /v1/catalog/status
POST   /v1/catalog/sync
GET    /v1/ui/storage?prefix=...&keysOnly=true
GET    /v1/ui/storage/item?key=...
PUT    /v1/ui/storage/item
DELETE /v1/ui/storage/item?key=...
POST   /v1/ui/storage/clear
GET    /v1/skills
POST   /v1/skills/:id/update
GET    /v1/mcp/servers
POST   /v1/mcp/servers
GET    /v1/mcp/servers/:id
PATCH  /v1/mcp/servers/:id
DELETE /v1/mcp/servers/:id
PUT    /v1/mcp/servers/:id/tools/:tool
POST   /v1/mcp/servers/:id/enable
POST   /v1/mcp/servers/:id/disable
GET    /v1/mcp/tools
POST   /v1/mcp/sync
GET    /v1/mcp/scan
POST   /v1/mcp/import
GET    /v1/plugins/providers
GET    /v1/plugins/test-runs?kind=...&target=...&model=...&success=...&limit=...
GET    /v1/plugins/market?marketId=...&search=...&kind=...
GET    /v1/plugins/providers/:provider/options
PUT    /v1/plugins/providers/:provider/options
PUT    /v1/plugins/providers/:provider/auto-checkin
PUT    /v1/plugins/providers/:provider/tags
PUT    /v1/plugins/providers/:provider/account-strategy
PUT    /v1/plugins/providers/:provider/proxy
PUT    /v1/plugins/providers/:provider/overrides
PUT    /v1/plugins/providers/:provider/transform-options
PUT    /v1/plugins/providers/:provider/accounts/order
PUT    /v1/plugins/accounts/proxy
PUT    /v1/plugins/accounts/enabled
PUT    /v1/plugins/channel-sort
PUT    /v1/plugins/page-sort
POST   /v1/plugins/providers/refresh-models
POST   /v1/plugins/providers/:provider/refresh-models
GET    /v1/plugins/settings
PUT    /v1/plugins/settings
GET    /v1/plugins/readers
POST   /v1/plugins/readers/probe
POST   /v1/plugins/readers/runtime-probe
PUT    /v1/plugins/order
POST   /v1/plugins/update
GET    /v1/plugins/pages
GET    /v1/plugins/tools
POST   /v1/plugins/tools/sync-mcp
GET    /v1/plugins/actions
GET    /v1/plugins/panels
GET    /v1/plugins/hooks
GET    /v1/plugins/tasks
POST   /v1/plugins/tasks
GET    /v1/plugins/tasks/:id
PATCH  /v1/plugins/tasks/:id
DELETE /v1/plugins/tasks/:id
GET    /v1/plugins/tasks/:id/runs?limit=
DELETE /v1/plugins/tasks/:id/runs
POST   /v1/plugins/tasks/:id/duplicate
POST   /v1/plugins/tasks/:id/run
POST   /v1/plugins/tasks/:id/stop
POST   /v1/plugins/tasks/:id/action
POST   /v1/plugins/tasks/cron-preview
GET    /v1/plugins/tasks/scripts
POST   /v1/plugins/tasks/scripts
POST   /v1/plugins/tasks/scripts/import
POST   /v1/plugins/tasks/scripts/parse
POST   /v1/plugins/tasks/scripts/preview
GET    /v1/plugins/tasks/scripts/:id
PATCH  /v1/plugins/tasks/scripts/:id
DELETE /v1/plugins/tasks/scripts/:id
GET    /v1/plugins/tasks/scripts/:id/export
GET    /v1/plugins/tasks/notify
PUT    /v1/plugins/tasks/notify
POST   /v1/plugins/tasks/notify/test
POST   /v1/plugins/tasks/notify/send
GET    /v1/plugins/tasks/captcha
PUT    /v1/plugins/tasks/captcha
POST   /v1/plugins/tasks/captcha/test
POST   /v1/plugins/tasks/captcha/services
PUT    /v1/plugins/tasks/captcha/services/reorder
PATCH  /v1/plugins/tasks/captcha/services/:id
DELETE /v1/plugins/tasks/captcha/services/:id
GET    /v1/plugins/api-keys
POST   /v1/plugins/api-keys
PUT    /v1/plugins/api-keys/auth
PUT    /v1/plugins/api-keys/network
GET    /v1/plugins/api-keys/ip-bans
POST   /v1/plugins/api-keys/ip-bans
DELETE /v1/plugins/api-keys/ip-bans
PUT    /v1/plugins/api-keys/ip-bans/policy
GET    /v1/plugins/api-keys/:id
PUT    /v1/plugins/api-keys/:id
DELETE /v1/plugins/api-keys/:id
PUT    /v1/plugins/api-keys/:id/enabled
POST   /v1/plugins/api-keys/:id/rotate
GET    /v1/plugins/api-keys/:id/usage?range=
GET    /v1/plugins/api-keys/:id/rate-limit
POST   /v1/plugins/api-keys/:id/rate-limit/reset
GET    /v1/plugins/checkin
PUT    /v1/plugins/checkin/enabled
POST   /v1/plugins/checkin/plans
PUT    /v1/plugins/checkin/plans/:id
PUT    /v1/plugins/checkin/plans/:id/enabled
DELETE /v1/plugins/checkin/plans/:id
POST   /v1/plugins/checkin/plans/:id/run
PUT    /v1/plugins/checkin/retry
GET    /v1/plugins/checkin/runs?range=...&provider=...&source=...&outcome=...&search=...&limit=...
DELETE /v1/plugins/checkin/runs
GET    /v1/plugins/rate-limits
GET    /v1/plugins/rate-limits/:channelId
PUT    /v1/plugins/rate-limits/:channelId
POST   /v1/plugins/rate-limits/:channelId/reset
GET    /v1/plugins/search
GET    /v1/plugins/search/config
PUT    /v1/plugins/search/config
PUT    /v1/plugins/search/sources/:sourceKey
DELETE /v1/plugins/search/cache
POST   /v1/plugins/search/query
POST   /v1/plugins/search/fetch
GET    /v1/plugins/bun
POST   /v1/plugins/bun/ensure
POST   /v1/plugins/bun/probe
GET    /v1/plugins/host
POST   /v1/plugins/host/restart
GET    /v1/plugins/model-routes
POST   /v1/plugins/model-routes
POST   /v1/plugins/model-routes/import
GET    /v1/plugins/model-routes/:id
PUT    /v1/plugins/model-routes/:id
DELETE /v1/plugins/model-routes/:id
POST   /v1/plugins/model-routes/:id/enable|disable
PUT    /v1/plugins/model-routes/:id/targets/:targetId/when
GET    /v1/plugins/model-router/settings
PUT    /v1/plugins/model-router/settings
GET    /v1/plugins/model-router/sticky
POST   /v1/plugins/model-router/sticky/rebind
POST   /v1/plugins/model-router/sticky/delete
POST   /v1/plugins/model-router/sticky/clear
GET    /v1/plugins/custom-channels
POST   /v1/plugins/custom-channels
GET    /v1/plugins/custom-channels/usage-templates
GET    /v1/plugins/custom-channels/quotas
GET    /v1/plugins/custom-channels/:id
PATCH  /v1/plugins/custom-channels/:id
DELETE /v1/plugins/custom-channels/:id
POST   /v1/plugins/custom-channels/:id/fetch-models
POST   /v1/plugins/custom-channels/:id/detect-endpoints
POST   /v1/plugins/custom-channels/:id/test
PUT    /v1/plugins/custom-channels/:id/usage-config
POST   /v1/plugins/custom-channels/:id/refresh-usage
POST   /v1/plugins/custom-channels/:id/detect-usage
GET    /v1/plugins/personas
POST   /v1/plugins/personas
POST   /v1/plugins/personas/import
POST   /v1/plugins/personas/preview
PUT    /v1/plugins/personas/order
GET    /v1/plugins/personas/detect-agent-purge
GET    /v1/plugins/personas/targets/gateway
GET    /v1/plugins/personas/targets/prompt
GET    /v1/plugins/personas/:id
PUT    /v1/plugins/personas/:id
DELETE /v1/plugins/personas/:id
POST   /v1/plugins/personas/:id/push
GET    /v1/plugins/persona-settings
PUT    /v1/plugins/persona-settings
GET    /v1/plugins/:id/page-policy
PUT    /v1/plugins/:id/page-policy
DELETE /v1/plugins/:id?purgeData=true
```

`PUT /v1/gateway/pricing` 的 body 必须是 JSON 对象：`model_id`（或 `modelId`）与 `input` / `output`（或 `input_cost_per_million` / `output_cost_per_million`）必填，缓存价格省略按 `0`；可选 `context_tiers` / `contextTiers` 支持按单次请求上下文长度分档（元素别名、校验与排序规则见 §2.11），其余短名与 snake_case 见 §2.11，未知顶层字段或档位未知字段返回 400。`GET /v1/gateway/pricing/resolve?model=<id>` 复用模型路由的解析器，并在命中行有分档时返回 `contextTiers`。`DELETE /v1/gateway/pricing?model=<id>` 也可写成 `DELETE /v1/gateway/pricing/<id>`，两种形式同时出现且不一致时返回 400；`sync` 只做增量补齐。

`POST /v1/plugins/update` 的 body 是 `{ "id": "<pluginId>", "checkOnly": true|false }`；`id` 可省略或为 `null`。`checkOnly=true` 为 L0 只读，否则为 L2。

`PUT /v1/plugins/order` 的 body 是 `{ "pluginIds": ["id1", "id2", ...] }`，必须是非空字符串数组（空数组、非数组或非字符串条目返回 400）；L1 可逆写，成功后立即按新顺序重载中间件。

`/v1/plugins/tasks*` 的风险分级：L0 为 `GET /v1/plugins/tasks`、`GET /v1/plugins/tasks/:id`、`GET /v1/plugins/tasks/:id/runs?limit=`、`POST /v1/plugins/tasks/cron-preview`、`GET /v1/plugins/tasks/scripts`、`POST /v1/plugins/tasks/scripts/parse`、`GET /v1/plugins/tasks/scripts/:id`、`GET /v1/plugins/tasks/scripts/:id/export`、`GET /v1/plugins/tasks/notify`、`GET /v1/plugins/tasks/captcha`；L1 为 `POST /v1/plugins/tasks`（`plugin.task.create`）、`PATCH /v1/plugins/tasks/:id`（`plugin.task.patch`）、`POST /v1/plugins/tasks/:id/duplicate`（`plugin.task.duplicate`）、`POST /v1/plugins/tasks/:id/run`（`plugin.task.run`）、`POST /v1/plugins/tasks/:id/stop`（`plugin.task.stop`）、`POST /v1/plugins/tasks/:id/action`（`plugin.task.action`）、`POST /v1/plugins/tasks/scripts`（`plugin.task_script.save`）、`POST /v1/plugins/tasks/scripts/import`（`plugin.task_script.import`）、`POST /v1/plugins/tasks/scripts/preview`（`plugin.task_script.preview`）、`PATCH /v1/plugins/tasks/scripts/:id`（`plugin.task_script.patch`）、`PUT /v1/plugins/tasks/notify`（`plugin.task_notify.save`）、`POST /v1/plugins/tasks/notify/test`（`plugin.task_notify.test`）、`POST /v1/plugins/tasks/notify/send`（`plugin.task_notify.send`）、`PUT /v1/plugins/tasks/captcha`（`plugin.task_captcha.save`）、`POST /v1/plugins/tasks/captcha/test`（`plugin.task_captcha.test`）、`POST /v1/plugins/tasks/captcha/services`（`plugin.task_captcha.service_add`）、`PATCH /v1/plugins/tasks/captcha/services/:id`（`plugin.task_captcha.service_update`）、`PUT /v1/plugins/tasks/captcha/services/reorder`（`plugin.task_captcha.service_reorder`）；L2 为 `DELETE /v1/plugins/tasks/:id`（`plugin.task.delete`）、`DELETE /v1/plugins/tasks/:id/runs`（`plugin.task.clear_runs`）、`DELETE /v1/plugins/tasks/scripts/:id`（`plugin.task_script.delete`）、`DELETE /v1/plugins/tasks/captcha/services/:id`（`plugin.task_captcha.service_delete`）。所有写路由都只调用 `plugins::tasks::commands::*`，不读写任务文件、不复制调度解析；所有 body/query 校验和资源存在性检查都在 `approve_write` 之前完成（拼错 id 返回 404 而非弹授权框），审批摘要不回显凭据或 URL。

`POST /v1/plugins/tasks` 只接受 `scriptId`（必填非空，脚本必须存在，否则授权前 404）、`name`（必填非空）、`description`、`schedule`、`timeoutSecs`（`1..=300`）、`enabled`、`notifyAllowed`、`notifyOnFailure`、`maxRetries`（`0..=5`）、`retryDelayMinutes`（`1..=180`）、`jitterMinutes`（`0..=60`，默认 0，在计划时间前后随机偏移 ±N 分钟，越界在授权前 400）、`proxySelection`（对象 `{ mode, proxyId? }`，`mode` 仅 `inherit` / `system` / `direct` / `profile`（大小写不敏感），`profile` 要求非空 `proxyId`，其它模式带非空 `proxyId`、未知嵌套键或类型错误在授权前 400；`inherit` 归一为未设置，省略时继承全局应用代理并受插件 `followAppProxy` 约束）、`domains`（字符串数组，规范化去重）、`values`（JSON 对象，递归禁止 `***`）、`secrets`（字符串 map，禁止 `***`）、`clearSecrets`（非空字符串数组）；未知键、类型错误或越界在授权前 400。`schedule` 只能是 `{ "kind": "cron", "expr": "0 9 * * *", "timezone": "Asia/Shanghai" }`（`timezone` 可省略，非空时必须是合法 IANA 时区名，由 `chrono-tz` 校验并规范化为标准名；表达式必须是 5 段）或 `{ "kind": "interval", "minutes": 1..=43200 }`；省略 `schedule` / `timeoutSecs` / `notifyAllowed` 时使用脚本默认值，`enabled` 默认 `true`、`notifyOnFailure` 默认 `true`、`maxRetries` 默认 `0`、`retryDelayMinutes` 默认 `10`、`jitterMinutes` 默认 `0`，`domains` 为空时继承脚本域名。`PATCH /v1/plugins/tasks/:id` 只接受 `enabled` / `schedule` / `timeoutSecs` / `notifyAllowed` / `notifyOnFailure` / `maxRetries` / `retryDelayMinutes` / `jitterMinutes` / `name` / `description` / `domains` / `values` / `secrets` / `clearSecrets` / `proxySelection`，空对象、未知键、类型错误、越界或非法 cron/时区都在授权前 400；`proxySelection` 传 `{ "mode": "inherit" }` 清除任务级选择并重新继承全局应用代理。`GET /v1/plugins/tasks` 与 `GET /v1/plugins/tasks/:id` 返回的 `proxySelection` 始终存在（无显式覆盖时为 `{ "mode": "inherit" }`），且任务密钥只以 `savedSecrets: { "<key>": true }` 标记返回，绝不返回任何密钥明文。**`values` 在审批通过后重读最新任务再局部合并**：key 先 trim、空 key 忽略、值为 `null` 删除该键、其它值插入或覆盖，然后才交给 `patch_task`；`secrets` 中空字符串不会覆盖旧密钥，只有 `clearSecrets` 删除；`schedule` 修改或禁用任务会重置 `retryAttempts`，`nextRunAt` 由后端按 `chrono-tz` 时区（未配置时本机本地时区）重算。`POST .../:id/duplicate`、`POST .../:id/run`、`POST .../:id/stop` 返回 `ScheduledTaskView` 或 `{ outcome, task }`；`POST .../:id/action` 只接受 `actionId`（必填非空）与可选 `draftValues`（JSON 对象，禁止 `***`），`host` runner 拒绝自定义动作；`DELETE .../:id`、`DELETE .../:id/runs`、`POST .../:id/duplicate` 的 body 必须是空、`null` 或 `{}`；`GET /v1/plugins/tasks/:id/runs` 的 `limit` 默认 30、范围 `1..=200`，非整数或越界 400。`POST /v1/plugins/tasks/cron-preview` 只接受 `expr`（必填非空）、`count`（默认 5，范围 `1..=10`）与可选 `timezone`（非空合法 IANA 时区，非法在授权前 400）；非法 cron 由命令返回 200 `{ valid: false, nextRuns: [], error }`，`timezone` 省略时用本机本地时区。

任务脚本路由：`POST /v1/plugins/tasks/scripts` 接受 `TaskScriptRecord` JSON 并经 `validate_and_normalize_script` 校验（失败 400）；`POST .../scripts/import` 与 `POST .../scripts/parse` 只接受 `rawScript`（必填非空字符串），`parse` 不保存并返回 `{ script, rawScript }`，`import` 先解析校验（失败 400）再授权并 upsert；`PATCH .../scripts/:id` 只接受 `enabled` / `notifyAllowed` 且至少一个；`DELETE .../scripts/:id` body 必须为空、`null` 或 `{}`，先停止由该脚本创建的实例再级联删除实例、运行记录与加密存储。`POST .../scripts/preview` 只接受 `scriptId` / `script` / `rawScript` / `actionId` / `values` / `storage` / `sourceTaskId`：`scriptId` / `script` / `rawScript` 必须恰好一个，`scriptId` 或 `sourceTaskId` 不存在在授权前 404，`values` 禁止 `***`，`storage` 为字符串 map；预览不落库、不真实外发通知，但 `ctx.http` 会真实请求脚本允许的域名；`sourceTaskId` 在后端解密源任务密钥并在内存中合并，明文不出后端。脚本载荷（`scriptBody`）包含用户 JavaScript，因此 `scripts` 的 `list` / `get` / `parse` / `import` / `save` / `patch` / `export` 响应**不跑 `redact_text`**，避免把 `ctx.form.token` 之类代码改写成 `***`；脚本记录不保存实例密钥。任务视图、运行结果与预览结果仍经过响应脱敏。

通知路由：`PUT /v1/plugins/tasks/notify` 的 body 必须是非空对象，只允许 `desktop`（仅 `enabled` 布尔）与 `channels`（数组，最多 30 个）；渠道补丁只允许 20 个字段（`id` / `kind` / `name` / `enabled` / `messageFormat` / `stripMarkdown` / `url` / `secret` / `clearSecret` / `headers` / `clearHeaders` / `botToken` / `clearBotToken` / `chatId` / `apiBase` / `serverUrl` / `deviceKey` / `clearDeviceKey` / `group` / `sound`），`kind` 为 `wecom` / `dingtalk` / `webhook` / `telegram` / `bark`（省略默认 `webhook`），`messageFormat` 严格接受小写 `markdown`（默认）或 `text`，`stripMarkdown` 为布尔（默认 `true`，只在 `text` 格式生效，清理 Markdown 与 `<font>` 标签）；未知键、类型错误、空对象、超过 30 个渠道、凭据/URL/headers 含 `***` 都在授权前 400；审批摘要固定为 `Update scheduled task notification settings`。`POST /v1/plugins/tasks/notify/test` 只接受 `channel`（必填，trim 小写后为 `desktop` / `wecom` / `dingtalk` / `webhook` / `telegram` / `bark`）、可选 `channelId`（空白归一为无）与可选 `draftPatch`（设置补丁，空对象 400）；只联系指定渠道，发送失败通常也返回 200 `{ channel, ok: false, message }`。`POST /v1/plugins/tasks/notify/send`（L1，`plugin.task_notify.send`）只接受 `title`（字符串）、`body`（字符串）、`data`（JSON 对象）；未知字段、类型错误、`data` 为 `null`/数组在授权前 400；`title` trim 后 ≤120 字符、`body` trim 后 ≤2000 字符、二者不能同时为空、`data` 序列化后 ≤32 KiB（省略时补 `{}`），违反同样在授权前 400；审批摘要为 `Send notification: <title 去控制字符截 60 字符>`（无标题时 `Send notification`），不回显 body 或 data；返回 `{ sent, channels, errors }`；已存在路径上的错误方法返回 405 `method_not_allowed`。

CF 自动求解路由（多服务优先级兜底；设置视图为 `{ enabled, proxySelection, services }`）：`GET /v1/plugins/tasks/captcha`（L0）返回设置视图；`proxySelection` 为 `{ mode, proxyId? }`（本机连接求解服务 URL 的连接代理，支持 `inherit` / `system` / `direct` / `profile`；不覆盖任务出口代理，也不作为模板 `{{proxy}}` 变量），`services` 按优先级排序（`#1` 最先尝试），每项含 `id` / `name` / `preset`（`flaresolverr` / `custom`）/ `enabled` / `baseUrl` / `hasApiKey` / `timeoutSecs` / `turnstile` / `cfClearance` / `probe`；API 密钥永不返回明文（只返回 `hasApiKey`），代理只返回所选 `mode` / `proxyId`、绝不返回代理 URL 或凭据，模板/自定义头部经 `redacted` 脱敏但保留纯 `{{apiKey}}` 占位符，响应整体走 `redacted`。`PUT /v1/plugins/tasks/captcha`（L1，`plugin.task_captcha.save`）的 body 必须是非空 JSON 对象，只接受 `enabled`（布尔）、`proxySelection`（对象）、`services`（整数组替换的服务补丁数组，最多 20 项）；`proxySelection` 必须是 JSON 对象且仅允许 `mode` / `proxyId` 两个键：`mode` 仅 `inherit` / `system` / `direct` / `profile`，`profile` 要求非空字符串 `proxyId`，`inherit` / `system` / `direct` 带非空 `proxyId` 也 400（`proxyId: null` 视作省略），未知嵌套键与类型错误同样 400；`services` 每项必须是至少含一个字段的非空对象，只允许 `id` / `name` / `preset` / `enabled` / `baseUrl` / `apiKey` / `clearApiKey` / `timeoutSecs` / `turnstile` / `cfClearance` / `probe`，`preset` 仅 `flaresolverr` / `custom`，`timeoutSecs` 为 `10..=180` 的整数，`baseUrl` 必须是无空白 `http(s)://` URL，`apiKey` 非字符串或含 `***` 400，`turnstile` / `cfClearance` / `probe` 必须为对象；`save_captcha` 在授权前调用 `store::validate_captcha_proxy_selection` 校验所选 profile 存在且已启用（HTTP/HTTPS/SOCKS5 均可），`test_captcha` 在合并 `draftPatch` 后对生效的 `proxySelection` 也做同样校验；`apiKey` 空串保留旧值，`clearApiKey: true` 清除（与 `apiKey` 同时给出时清除优先），`proxySelection.mode = inherit` 归一为未设置；保存时 store 执行最终校验（全局 `enabled` 时至少一个启用服务、启用服务至少启用 Turnstile 或 cf_clearance、启用且模板引用 `{{apiKey}}` 时必须有密钥等），失败在授权前 400。审批摘要为 `Update CF auto-solve settings (service: <origins>)`：`<origins>` 是当前设置与本次补丁合并后每个服务所有有效目标 origin（`scheme://host[:port]`，来自 `collect_service_effective_origins` 的 baseUrl 与启用动作 submit/poll 模板及启用 probe 模板 URL，去重保序；解析失败/为空时回退 `configured service`），只标识目标服务，绝不回显路径、查询串、fragment、userinfo、代理地址/凭据或密钥；返回脱敏后的设置视图。
单服务路由均返回更新后的设置视图，响应走 `redacted`：`POST /v1/plugins/tasks/captcha/services`（L1，`plugin.task_captcha.service_add`）的 body 必须是 JSON 对象，允许空对象或只传 `{ "preset": "flaresolverr" }` / `{ "preset": "custom" }`，只允许上述 11 个服务字段；`id` / `name` 为空串或空白、`preset` / `timeoutSecs` / `baseUrl` / `apiKey` 非法、未知字段都在授权前 400；服务数已达 20 或指定 `id` 已存在也 400；审批摘要为 `Add CF auto-solve service (service: <origins>)`（预设模板叠加补丁后的所有有效目标 origin）。`PATCH /v1/plugins/tasks/captcha/services/:id`（L1，`plugin.task_captcha.service_update`）先确认服务存在（不存在授权前 404），body 必须是非空 JSON 对象且只允许同一组服务字段，若带 `id` 且与路径 `id` 不一致返回 400；其它非法字段同样授权前 400；审批摘要为 `Update CF auto-solve service (service: <origins>)`（当前服务与补丁合并后的所有有效目标 origin）。`PUT /v1/plugins/tasks/captcha/services/reorder`（L1，`plugin.task_captcha.service_reorder`）的 body 只允许 `{ "serviceIds": ["id1", "id2", ...] }`：`serviceIds` 必须是非空字符串数组，trim 后无空白/重复 id，且必须与当前已配置服务的 id 集合完全一致（缺失或多余返回 400）；审批摘要为 `Reorder CF auto-solve services (<count>): <name1>, <name2>, ...`（只含服务数量与名称）。`DELETE /v1/plugins/tasks/captcha/services/:id`（L2，`plugin.task_captcha.service_delete`）的 body 必须为空、`null` 或 `{}`；先确认服务存在（不存在授权前 404）：若全局 `enabled == true` 且该服务是当前唯一启用服务，授权前返回 400（提示先关闭 CF 自动求解或启用其它服务，避免弹出无意义的 L2 审批窗）；审批摘要为 `Delete CF auto-solve service '<name>'`（只含服务名）。`reorder` 是 `services/:id` 下的保留段：`PUT .../services/reorder` 映射重排，`PATCH` / `DELETE` 的 `:id` 匹配带 `id != "reorder"` 守卫。`POST /v1/plugins/tasks/captcha/test`（L1，`plugin.task_captcha.test`）的 body 只接受可选 `serviceId`（非空字符串；空串/空白 400，`null` 视作省略）与可选 `draftPatch`（对象，使用与 PUT 相同的严格 `parse_captcha_settings_patch` 校验；无 body、`{}`、`null` 或 `draftPatch: null` 表示不提供草稿，`draftPatch: {}` 与未知字段 400）；若未传 `draftPatch` 且传了 `serviceId`，授权前确认该服务存在（不存在 404）；有 `draftPatch` 时按草稿设置校验/测试。审批摘要为 `Test CF auto-solve connection (service: <origins>)`：`<origins>` 取当前存储与 `draftPatch`（若提供）合并后所有有效服务的有效目标 origin（`scheme://host[:port]`，规则同上，绝不回显路径、查询串、fragment、userinfo、代理或密钥）；连接测试使用合并后生效的 CF 连接代理（`proxySelection`）发起探测请求，不注入模板 `proxy_url`（`{{proxy}}` 为空）；只请求该服务启用 probe 模板指定的地址（如自定义模板 `{{baseUrl}}/balance`、FlareSolverr `{{baseUrl}}/health`），不落库、不触发求解；模板/JSONPath 语法校验通过但未发探测请求时返回 `probeSkipped: true`；业务/网络失败通常返回 HTTP 200 `{ ok: false, probeSkipped, serviceId?, errorCode?, message?, balance? }`，只有命令失败才是 HTTP 错误，响应走 `redacted`。`captcha` 是 `/v1/plugins/tasks` 下的固定集合子路径，`captcha/test` 与 `captcha/services/reorder` 是保留段，`captcha/services/:id` 是需要存在性检查的服务 id；`/v1/plugins/tasks/captcha` 上的错误方法返回 405 `method_not_allowed`，`captcha/test/extra`、`captcha/send`、`captcha/services/:id/extra` 等未知形状返回 404。
脱敏边界：任务与通知视图经过 `redact_value`，但 `savedSecrets` 布尔映射（仅当值全为布尔时豁免）与 `hasSecret` / `hasBotToken` / `hasDeviceKey` 等存在性标记必须保留；实际 `deviceKey`、`secret`、`botToken` 等凭据值仍按凭据脱敏，绝不回显。`values` / `secrets` / `draftValues` / 脚本预览 `values` / 通知 URL、凭据与 headers 中的 `***` 是脱敏占位符，任何写请求出现 `***` 都在授权前 400，禁止把 GET 结果原样回写。`GET /v1/plugins/tasks/notify` 只返回渠道存在性标记与配置字段，不返回明文凭据。

`PUT /v1/plugins/personas/order` 的 body 是 `{ "ids": ["id1", "id2", ...] }`，同样要求非空字符串数组；`POST /v1/plugins/personas/:id/push` 的 body 是 `{ "cliKeys": ["codex", ...] }`，必须是非空字符串数组。`PUT /v1/plugins/personas/:id` 是局部更新：未出现的 `name` / `description` / `body` 保留原值，路径里的 id 优先于 body 里的 `id`；`PUT /v1/plugins/persona-settings` 的 body 必须是 JSON 对象，只更新出现的字段；`applyTarget` 只接受 `gateway_only` / `gateway_and_prompts`，`syncPromptClis` 必须是字符串数组（去空白、去重保序）。

`personas`、`persona-settings`、`model-routes`、`model-router`、`custom-channels`、`readers`、`tasks`、`api-keys`、`checkin`、`search`、`rate-limits` 是 `/v1/plugins/` 下的保留命名空间：路由层在通用插件 `:id` 匹配之前分发它们，即使 HTTP 方法不对也不会被当成插件 id。`reader-bindings` 已不再是保留命名空间（绑定概念已移除），会按普通插件 id 路由并返回 404。`test-runs` 与 `market` 同理，只有 `GET` 存在，写/删除会落到 404 或方法不允许；`GET /v1/plugins/market` 只接受 `marketId` / `search` / `kind` 查询参数，直接调用既有 `plugins_market_listings` 命令，返回 `{ "listings": [...] }`，不会落入通用 `:id` 卸载分支或触发授权弹窗。`tasks` 下支持上表列出的全部 32 条路由：`scripts`、`cron-preview`、`notify`、`captcha` 是集合固定子路径，先于 `:id` 匹配（`scripts` 与 `cron-preview`、`notify`、`captcha` 都不会被当成任务 id）；`import` / `parse` / `preview` 是 `scripts` 下的保留段，`test` 与 `services` 是 `captcha` 下的保留段（`services` 下 `reorder` 也是保留段），绝不会被当成 script id、任务 id 或服务 id。已存在路径（任务集合、任务实例、实例的 `runs`/`run`/`stop`/`duplicate`/`action`、`scripts` 集合、`scripts/:id`、`scripts/:id/export`、`notify/test`、`notify/send`、`captcha`、`captcha/test`、`captcha/services`、`captcha/services/reorder`、`captcha/services/:id`）上的错误方法返回 405 `method_not_allowed`，未知形状或多余路径段返回 404。`api-keys` 同样只支持上表列出的 16 条路由：`auth`、`network` 与 `ip-bans` 都是集合下的固定子路径（`ip-bans/policy` 是 `ip-bans` 下的固定子路径），绝不会被当成密钥 id；其余三段路径是密钥 id；`:id/rate-limit`（`GET`）与 `:id/rate-limit/reset`（`POST`）是密钥下的限流子路径，`ip-bans` 的其它形状（如 `ip-bans/extra`）返回 404。未知形状返回 404，已存在路径上的错误方法返回 405。`checkin` 是自动签到编排的保留命名空间，支持上表列出的 10 条路由：`enabled`、`retry`、`runs`、`plans` 都是集合下的固定子路径（`GET /v1/plugins/checkin` 是快照，`PUT .../enabled` 切换总开关，`PUT .../retry` 保存局部补丁，`GET`/`DELETE .../runs` 列出/清空签到记录，`POST .../plans` 创建计划）；`plans/:id` 只支持 `PUT`/`DELETE`，`plans/:id/enabled` 只支持 `PUT`，`plans/:id/run` 只支持 `POST`。未知形状返回 404，已存在路径上的错误方法返回 405。
`GET /v1/plugins/checkin` 与 `GET /v1/plugins/checkin/runs` 是 L0；`PUT .../enabled`、`POST .../plans`、`PUT .../plans/:id`、`PUT .../plans/:id/enabled`、`POST .../plans/:id/run`、`PUT .../retry` 是 L1（action 分别为 `plugin.checkin.set_enabled` / `upsert_plan` / `upsert_plan` / `set_plan_enabled` / `run_plan` / `save_retry`）；`DELETE .../plans/:id` 与 `DELETE .../runs` 是 L2（`plugin.checkin.delete_plan` / `plugin.checkin.clear_runs`）。`PUT .../enabled` 与 `PUT .../plans/:id/enabled` 的 body 只接受 `{ "enabled": true|false }`；`PUT .../retry` 的 body 必须是非空对象且只接受 `autoRetryEnabled` / `retryDelayMinutes`（5–720）/ `maxRetriesPerDay`（1–20）/ `fixedRetryEnabled` / `fixedRetryTimes`（≤12 个合法 `HH:mm`），未知键、类型错误、越界值与非法时间都在授权前 400 且不静默 clamp，审批通过后服务端重读最新 `config.retry` 合并传入字段再保存，响应为归一化后的补丁结果。`PUT .../plans/:id` 强制以路径 id 覆盖 body id，body 若带不一致的 `id` 返回 400；`POST .../plans` 可带 `id` 更新指定计划。计划 body 只允许 `id` / `name` / `enabled` / `startTime` / `endTime` / `providers[]`（每项 `providerId` 非空、可选 `customStartTime` 为合法 `HH:mm`、`notifyMode` 为 `off` / `on_failure` / `always`（缺省或 `null` 为 `off`）、`notifyChannelIds` 为非空字符串数组（缺省或 `null` 为空数组，trim 后保序去重，空表示全部已启用通知渠道，`"desktop"` 表示桌面通知）），非法 `HH:mm`、`endTime < startTime`、未知键、空 `providerId`、非法 `notifyMode` 或非法 `notifyChannelIds` 在授权前 400。自动调度 tick 仅按渠道聚合发送一条通知（`on_failure` 在需人工处理失败、重试耗尽或未开启自动重试的失败时发送，`always` 在每次自动执行结束时发送；固定补签失败立即通知；内部自动重试未耗尽前暂不通知），手动 `plan-run` 不触发通知。`POST .../plans/:id/run` 的 body 只接受 `{}` 或 `null`，并先确认计划存在（不存在 404，不弹窗）。`GET .../runs` 的 query：`range` 仅 `all` / `today` / `7d` / `30d`；`provider`（兼容 `providerId`）；`source` 仅 `scheduled` / `retry` / `manual`；`outcome` 仅 `claimed` / `done` / `ineligible` / `inactive` / `captcha` / `action_required` / `failed`；`search`；`limit` 为正整数 `1..=1000`，非法值或空字符串返回 400。`PUT .../plans/:id/enabled`、`DELETE .../plans/:id`、`POST .../plans/:id/run` 在授权前校验计划存在（不存在 404）。所有 checkin 响应都经过脱敏边界返回。

`POST /v1/plugins/api-keys` 的 body 只接受 `name`（必填非空字符串）、`remark`、`channelScope`（`all` / `selected` / `none`）、`allowedChannelIds`、`toolScope`（`all` / `selected` / `none`）、`allowedToolNames`、`allowedIps`、`enabled`、`rateLimit`、`maxTotalCostUsd`、`maxTotalRequests`、`expiresAt`、`allowedModels`；`PUT /v1/plugins/api-keys/:id` 接受同样字段的任意子集（空对象、未知键、空 `name` 返回 400；除 `expiresAt` 外 `null` 表示保留原值）。`expiresAt` 是 RFC3339 字符串或 `null`：创建时缺省/`null`/空白表示永不过期，有效值经 `normalize_expires_at` 归一为 UTC 秒精度；更新时缺省保留原值，`null` 或 `""` 发送清除值 `Some("")`，非法格式在授权前 400。`allowedModels` 是字符串数组，条目不能为空且统一 trim、转小写并保序去重（`normalize_allowed_models`）；更新时空数组清除模型限制、`null` 或缺省保留原值。`rateLimit` 只接受 `null`（创建等价未配置、更新保持原值）或白名单对象 `windowMode`（`fixed` / `sliding`，缺省 `fixed`）、`rpm`、`rph`、`rpd`、`tpm`、`maxConcurrent`、`queueSize`、`queueTimeoutMs`（非负整数，**没有 `rps`、`scope`、`modelRules`**，未知键、负数、浮点、非整数、非法枚举、u32 溢出或 `queueSize` / `queueTimeoutMs` 缺少 `maxConcurrent` 都在授权前 400，并复用 `normalize_api_key_rate_limit_config`；`{}` 或全 0 归一为空配置，更新时清除已存限流）。`maxTotalCostUsd` 接受非负十进制字符串或 JSON 数字，经 `normalize_max_total_cost_usd` 审批前校验并归一化（负数、非法字符串、布尔/数组/对象 400；`""` / `"0"` / `0` 归一为 `""`，更新时清除额度）。`maxTotalRequests` 只接受非负 JSON 整数（负数、浮点、字符串、布尔 400；`0` 在更新时清除额度）。`allowedIps` 是 IP/CIDR 字符串数组，条目不能为空，非法地址或前缀长度在授权前 400；合法条目会规范化为网络地址并去重。响应 `PluginApiKeyView` 含 `channelScope`、`toolScope` 与 `allowedToolNames`（老服务端响应可能缺少后者，CLI 人类输出会回退到旧字段展示），已配置时含 `rateLimit` / `maxTotalCostUsd` / `maxTotalRequests`，并始终输出 `expiresAt`（可能省略）与 `allowedModels` 数组。`PUT /v1/plugins/api-keys/auth` 与 `PUT /v1/plugins/api-keys/:id/enabled` 只接受 `{ "enabled": true|false }`；未知键、非布尔或缺字段在授权前 400。`PUT /v1/plugins/api-keys/network` 的 body 只接受 `allowRemote`（布尔）与 `allowedIps`（字符串数组），且至少提供一个；空对象、未知键、非布尔、非字符串数组、空串条目或非法 IP/CIDR 都在授权前 400。`allowRemote: true` 且当前 `authEnabled=false` 也在授权前返回 400（不会弹出审批窗）。审批通过后该路由把网关监听切到 `0.0.0.0`（`false` 切回 `127.0.0.1`，运行中热重启），返回与 `GET /v1/plugins/api-keys` 相同的列表响应（含 `allowRemote` / `allowedIps` / `gatewayRunning` / `gatewayListenHost` / `gatewayListenPort` / `lanAddresses`）。`GET /v1/plugins/api-keys/:id/usage?range=` 的 `range` 只接受 `today` / `last_7_days` / `last_30_days` / `all`（缺省 `all`，未知值 400）。`GET /v1/plugins/api-keys/:id/rate-limit`（L0）先确认密钥存在（不存在 404），再调用 `plugins_get_api_key_limit_status` 返回脱敏后的 `PluginApiKeyLimitStatus`；`POST /v1/plugins/api-keys/:id/rate-limit/reset`（L1，`plugin.api_key.reset_rate_limit`）先确认密钥存在，body 只接受空、`null` 或 `{}`（未知字段、数组或其它形状在授权前 400），审批通过后调用 `plugins_reset_api_key_rate_limit`，返回 `{ "id": "<id>", "reset": true }`。修改、轮换、删除、用量查询与限流重置都会先确认密钥存在（不存在返回 404）再进入授权；所有响应经过脱敏，创建/轮换只返回 `PluginApiKeyView`（`secretKey` 永不出现在 HTTP 响应中），也没有 reveal 端点。`GET /v1/plugins/api-keys/ip-bans`（L0）返回 `{ "policy": GatewayBruteForceConfig, "items": IpBanEntry[] }`（policy 字段 `enabled` / `threshold` / `windowSecs` / `banMinutes` / `exemptLoopback`，条目为 `ip` / `source` / `scope` / `reason?` / `failureCount` / `bannedAt` / `expiresAt?` / `remainingSecs?` / `permanent`）。`PUT /v1/plugins/api-keys/ip-bans/policy`（L1，`plugin.api_key.set_ip_ban_policy`）的 body 必须是非空 JSON 对象且只允许上述 5 个 policy 字段的任意子集（未知键、`null`、非布尔、负数、浮点或超出 `normalize_gateway_brute_force_config` 范围都在授权前 400）；路由先读当前策略合并并校验，审批通过后重读最新策略再合并后调用 `plugins_save_ip_ban_policy`，返回保存后的策略对象。`POST /v1/plugins/api-keys/ip-bans`（L1，`plugin.api_key.ban_ip`）的 body 只允许 `ip`（必填非空合法 IP 字符串，非法 IP 与回环地址在授权前 400）、`durationMinutes`（可选非负整数，缺省/`null`/`0` 表示永久封禁）与 `reason`（可选字符串）；审批通过后调用 `plugins_add_manual_ip_ban` 返回新 `IpBanEntry`。`DELETE /v1/plugins/api-keys/ip-bans`（L1）的 body 必须二选一并互斥（未知键 400）：`{ "ip": "<IP>" }` 调用 `plugins_unban_ip`（`plugin.api_key.unban_ip`）返回 `{ "removed": bool, "ip": "<规范 IP>" }`；`{ "all": true }` 调用 `plugins_clear_ip_bans`（`plugin.api_key.clear_ip_bans`）返回 `{ "removed": <usize>, "all": true }`。`ip-bans` 与 `ip-bans/policy` 都是集合下的固定子路径，绝不会落入 `:id` 密钥路由；已知路径的错误方法返回 405 `method_not_allowed`，未知形状返回 404。CLI 对应 `plugin api-keys ip-bans list`、`policy`（至少一个 `--enabled` / `--threshold` / `--window-secs` / `--ban-minutes` / `--exempt-loopback` 或 `--json-body`，两者互斥；`--json-body` 支持内联 JSON、文件路径或 `-`）、`ban <IP>`（默认 60 分钟，`--permanent` 发送 `durationMinutes: 0`，与 `--duration-minutes` 互斥）、`unban <IP>` 与 `clear`；`--yes` 仅为非交互脚本接受，桌面审批仍会弹出。人类可读输出：`list` 先显示 `policy: enabled=... threshold=... windowSecs=... banMinutes=... exemptLoopback=...` 与 `bans: N` 及每条 `<ip>  source=...  scope=...  <permanent|remaining=Ns>  [failures=N]  [reason=...]`；`policy` 显示 5 个字段；`ban` 显示条目的 ip/source/scope/permanent/failures/banned at/reason/expires at/remaining；`unban` 显示 `ip` 与 `removed: yes|no`；`clear` 显示 `all: yes` 与 `removed: N ban(s)`。

`POST /v1/plugins/readers/probe` 的 body 只接受 `pluginId`、`readerId`、可选 `toolKey`、`sourceKind`、`limit`，未知键、空 `pluginId`/`readerId`、只传 `toolKey` 或非正整数 `limit` 都在授权前返回 400；省略 `toolKey`/`sourceKind` 时只做握手探测。提供目标时还必须通过 selector 正则与宿主能力矩阵（`transcript` 仅 `qodercli`/`qodercli_cn`/`claude`/`gemini`；`dynamic_model_labels` 仅 `qodercli`/`qodercli_cn`；动态 `agent:<id>` 仅 `transcript`，且 agent 必须已安装/启用并至少声明一个 `kind: "dir"` 的 session root），并且该 reader 必须**精确声明**该目标（通配不算），不支持的组合同样在授权前 400。`POST /v1/plugins/readers/runtime-probe` 是 L0 只读路由，body 只接受必填的 `runtime`（`node` / `bun`，大小写不敏感）与可选字符串 `path`；未知键、其他 runtime、非字符串 `path` 返回 400，不触发授权。自定义渠道响应永不包含明文 `apiKeys` / `disabledApiKeys`。

`PUT /v1/plugins/providers/:provider/tags` 的 body 只接受 `{ "tags": ["..."] }`：`tags` 必填且必须是字符串数组（空数组清空），缺字段、非数组、元素非字符串或未知顶层键都在授权前返回 400；服务端先用 `normalize_channel_tags` 校验（trim/去重，最多 32 个、每个最多 40 字符），L1，返回 `{ "provider": "...", "tags": [...] }`（归一化后的列表）。

`PUT /v1/plugins/providers/:provider/account-strategy` 的 body 只接受 `{ "strategy": "..." }`（`strategy` 必填字符串，trim + 小写后只接受 `sticky` / `random` / `round_robin` / `round_robin_on_success` / `priority` / `fixed`），未知键、缺字段或非法策略在授权前 400；L1（`plugin.provider.account_strategy`），返回 `{ "provider": "...", "strategy": "<canonical>" }`。

`PUT /v1/plugins/providers/:provider/proxy` 与 `PUT /v1/plugins/accounts/proxy` 共用代理选择校验：`mode` 必须是 `inherit` / `system` / `direct` / `profile`（大小写不敏感，归一为小写）；`profile` 必须带非空字符串 `proxyId`，其它模式带非空 `proxyId` 在授权前 400；`inherit`（或 `null`）归一为 `null` 并清除覆盖。前者 body 只接受 `{ "mode", "proxyId"? }`，L1（`plugin.provider.proxy`），返回 `{ "provider", "proxy": null | { "mode", "proxyId"? } }`；后者 body 只接受 `{ "provider", "account", "mode", "proxyId"? }`（`provider` / `account` 必填非空），L1（`plugin.account.proxy`），返回 `{ "provider", "account", "proxy": ... }`。两个路由都在授权前完成校验，成功后清空插件 Provider 列表缓存。

`PUT /v1/plugins/providers/:provider/overrides`（L1，`plugin.provider.overrides`）的 body 必须是 JSON 对象，只接受 `headerOverrides`（`CustomHeaderOverride[]`）与 `bodyOverrides`（`CustomBodyOverride[]`），至少提供一个字段；未知顶层键、非数组、元素类型错误、`headerOverrides[].value` 含 `***` 或非法 body override 都在授权前 400。省略某个字段时，服务端读取当前已存覆盖并保留该字段（局部更新），传 `[]` 清空；header 行按既有规则 trim 并丢弃不可执行项（`set` 需 `name` + `value`，`delete` 需 `name`，`rename`/`copy` 需 `from` + `to`），body 行 trim 并校验 `op` 与必需字段（`array_remove` 需非空 `match.path` 与非空 `match.eq`），非法值直接 400。审批通过后会重新读取已存覆盖再合并并调用 `plugins_set_provider_overrides`（同时清空 Provider 列表缓存，避免弹窗期间对另一侧字段的并发修改被旧快照回滚），响应 `{ "provider": "...", "headerOverrides": [...], "bodyOverrides": [...] }`，鉴权命名（`Authorization`、`X-Api-Key`、`Cookie` 等）的 `set` 值在响应中统一掩码为 `***`；`headerOverrides` / `bodyOverrides` / `transformOptions` 也随 `GET /v1/plugins/providers` 每行返回（`headerOverrides` 中鉴权命名 `set` 值同样掩码为 `***`，非鉴权头保持明文，显式配置的认证头覆盖在运行时照常透传生效）。这些覆盖在请求进入 Bun 插件宿主之前生效：对话（含模型路由目标与 CLI 接管）、非对话共享端点与视频任务、Provider 连通性测试均一致应用；CLI 接管渠道已有 provider 级 `customHeaders` 时，渠道级 `headerOverrides` 作为基线在前、CLI provider 级行追加在后。

`PUT /v1/plugins/providers/:provider/transform-options`（L1，`plugin.provider.transform_options`）的 body 必须是 JSON 对象，只接受 `forceArrayInstructions` / `forceArrayInputs` / `forceArrayStop` / `replaceDeveloperRoleWithSystem`（布尔）与 `reasoningEffortMapping`（数组，元素仅允许 `from` / `to` 字符串键），未知顶层键、映射项未知键或类型错误在授权前 400；`reasoningEffortMapping` 会 trim 并丢弃空行，重复 `from`（大小写不敏感）报错。空对象或全默认值归一为空并清除该渠道的转换选项。审批通过后调用 `plugins_set_provider_transform_options`（同时清空 Provider 列表缓存），返回 `{ "provider": "...", "transformOptions": {...} }`；配置非空 `reasoningEffortMapping` 时同时启用 `preserveReasoningEffort`，避免 reasoning effort 在发往上游前被剥离。转换选项先于 `bodyOverrides` 应用，在 Bun 宿主之前生效。

`PUT /v1/plugins/accounts/enabled` 的 body 只接受 `{ "account", "pluginId", "enabled", "provider"?, "displayName"? }`（`account` / `pluginId` 必填非空字符串，`enabled` 必须是布尔，`provider` / `displayName` 可为字符串或 `null`），L1（`plugin.account.enabled`），返回更新后的 `PluginAccountMetaRecord`；`PUT /v1/plugins/providers/:provider/accounts/order` 的 body 只接受 `{ "pluginId", "accountKeys": ["..."] }`（`pluginId` 非空，`accountKeys` 为非空字符串数组且每个条目 trim 后非空），L1（`plugin.account.reorder`），返回按新顺序排列的 `PluginAccountSummary[]`。

`PUT /v1/plugins/channel-sort`（L1，`plugin.channel_sort`）与 `PUT /v1/plugins/page-sort`（L1，`plugin.page_sort`）的 body 只接受 `sortMode`（`default` / `custom` / `name_asc` / `name_desc`，大小写不敏感）与 `order`（字符串数组，条目 trim 后非空），至少提供一个字段；空 body、未知字段或非法值在授权前 400。返回 `{ "sortMode": "...", "order": [...] }`；`channel-sort` 持久化插件渠道列表排序，`page-sort` 持久化插件页面列表排序并通知已打开的宿主页面刷新。

`GET /v1/plugins/:id/page-policy`（L0）与 `PUT /v1/plugins/:id/page-policy`（L1，`plugin.page_policy.save`）按精确 3 段路径匹配（`/v1/plugins/<percent_encoded_plugin_id>/page-policy`）；其它方法（`POST` / `PATCH` / `DELETE` 等）返回 405 `method_not_allowed`，多余路径段（如 `/page-policy/extra`）或更短路径返回 404。`GET` 先确认插件已安装（不存在在授权前 404），返回 `PluginPagePolicyView`（`pluginId` / `pageCsp` / `hasDeclaredPageCsp` / `allowExternalCsp` / `allowSameOrigin` / `effectiveAllowSameOrigin` / `isolatedOrigin` / `isolatedOriginReason`）。`PUT` 的 body 必须是 JSON 对象且只接受 `allowExternalCsp` 与 `allowSameOrigin`（布尔），至少提供一个，未知键、非布尔或空对象在授权前 400；插件不存在在授权前 404；当请求开启 `allowSameOrigin: true` 而当前环境 `isolatedOrigin=false`（无头单端口，或 `AI_TOOLBOX_PLUGIN_ORIGIN` 与 `AI_TOOLBOX_PUBLIC_URL` 同源）时，在 `approve_write` 之前直接返回 400（错误信息提示配置 `AI_TOOLBOX_PLUGIN_PORT` 或异源 `AI_TOOLBOX_PLUGIN_ORIGIN`），不会弹授权框；通过后调用 `plugins_save_page_policy`，保存成功立即吊销该插件全部旧页面 token 并按新策略重签，返回更新后的 `PluginPagePolicyView`。`pageCsp` 仅在 `allowExternalCsp=true` 且插件声明了非空 `aiToolbox.pageCsp` 时进入页面 HTML CSP；`effectiveAllowSameOrigin` 为 `allowSameOrigin && isolatedOrigin`。

`search` 是插件搜索/读页聚合的保留命名空间，支持 `GET /v1/plugins/search`、`GET /v1/plugins/search/config`、`PUT /v1/plugins/search/config`、`PUT /v1/plugins/search/sources/:sourceKey`、`DELETE /v1/plugins/search/cache`、`POST /v1/plugins/search/query` 与 `POST /v1/plugins/search/fetch`。`PUT .../config` 的 body 必须包含至少一个允许字段，未知字段、类型错误、越界值（范围见 §2.2）在授权前返回 400，`fetchOrder` 与 `sources` 整体替换，审批通过后重读最新配置再合并补丁并清空查询缓存；`PUT .../sources/:sourceKey` 的路径段由调用方 percent-encode，`sourceKey` 至少含一个冒号，body 只接受 `enabled` / `fallbackOnly` / `order` / `timeoutSecs` / `modes` 且至少一个，源未保存过时会以发现到的默认值（或排在现有最大 order 之后）为基线；`DELETE .../cache` 的 body 必须为空或 `{}`；`query` / `fetch` 是 L0，body 字段严格限制（`queries` 1–20 条、每条最多 4000 字符；`urls` 1–10 个合法 `http://` / `https://` URL），非法值返回 400。`search` 下已知路径用错方法返回 405 `method_not_allowed`，未知形状返回 404。`channel-sort` 与 `page-sort` 是固定集合路由，只支持 `PUT`，其它方法返回 405 而不会落入插件 `:id` 卸载分支；`account-strategy`、`proxy`、`accounts/order`、`accounts/proxy`、`accounts/enabled` 也都在通用插件 `:id` 之前按固定形状匹配。

`custom-channels` 下的 `usage-templates` 与 `quotas` 是集合下的固定子路径，先于 `:id` 匹配，不会当成渠道 id；`:id/usage-config`（`PUT`）、`:id/refresh-usage`（`POST`）、`:id/detect-usage`（`POST`）挂在渠道下。`usage-config` 只接受局部补丁字段（至少一个），`apiKey` / `accessToken` / `pathConfig.headers` 敏感值含 `***` 在授权前 400；`refresh-usage` 只接受 `{}` 或 `{ "keyRef": "..." }`；`detect-usage` 只允许 `null` 或对象，拒绝非空 `baseUrl` / `apiKey` 覆盖（与 `fetch-models` 相同）。不存在的渠道返回 404，已知路径上的错误方法返回 405，其它形状返回 404。`POST /v1/plugins/custom-channels` 与 `PATCH /v1/plugins/custom-channels/:id` 还接受可选 `rateLimit` 字段，并与 `/v1/plugins/rate-limits/:channelId` 共用同一套严格校验（只允许 `scope` / `windowMode` / `rpm` / `rph` / `rpd` / `tpm` / `maxConcurrent` / `queueSize` / `queueTimeoutMs` / `modelRules`，没有 `rps`，未知键、负数、浮点、非整数、`modelRules` 校验失败或 `queueSize` / `queueTimeoutMs` 缺少 `maxConcurrent` 在授权前 400）；更新时 `rateLimit: null` 表示保留已存配置，`rateLimit: {}` 表示清空；渠道视图在已配置时返回 `rateLimit`（含 `modelRules`）。修改自定义渠道模型列表不会删除已保存的 `modelRules`。

`rate-limits` 是渠道限流的保留命名空间，只支持 `GET /v1/plugins/rate-limits`（L0）、`GET /v1/plugins/rate-limits/:channelId`（L0）、`PUT /v1/plugins/rate-limits/:channelId`（L1，`plugin.channel.set_rate_limit`）与 `POST /v1/plugins/rate-limits/:channelId/reset`（L1，`plugin.channel.reset_rate_limit`），同时支持插件 Provider 与 `custom-*` 自定义渠道。`PUT` 的 body 允许 `null` 或 `{}` 清空，否则只允许 `scope`（`channel` / `per_credential`）、`windowMode`（`fixed` / `sliding`）、`rpm`、`rph`、`rpd`、`tpm`、`maxConcurrent`、`queueSize`、`queueTimeoutMs`、`modelRules`（限流字段均为非负整数或 `null`，`0` 归一化为未设置；严禁 `rps`）。`modelRules` 必须是数组（`null` / `[]` 视为空），每项只允许 `modelIds`、`scope`、`windowMode`、`rpm`、`rph`、`rpd`、`tpm`、`maxConcurrent`、`queueSize`、`queueTimeoutMs`，其中 `modelIds` 必须是非空字符串数组（每个元素 trim 后非空且不含控制字符；规则内大小写不敏感去重保序；跨规则大小写不敏感全局唯一，重复报 `Duplicate rate limit modelId '...'`；一条规则可同时覆盖多个模型，运行时每个模型独立计数、独立桶键 `model:<modelId>`），规则内 `queueSize` / `queueTimeoutMs` 需要该规则自己的 `maxConcurrent`，每条规则至少配置一个有效限流维度。未知键、负数、浮点、非整数、非法枚举值、非法 `modelRules` 或 `queueSize` / `queueTimeoutMs` 缺少 `maxConcurrent` 都在 `approve_write` 前返回 400，复用 `normalize_rate_limit_config`；`custom-*` 渠道不存在在授权前返回 404；审批通过后只调用 `plugins_set_channel_rate_limit`，返回 `{ "channelId": "...", "rateLimit": <归一化配置或 null> }`。`reset` 的 body 只接受空、`null`、`{}` 或 `{ "subjectKey": "..." }`（未知键、非字符串或空白 `subjectKey` 在授权前 400），`subjectKey` 可传 `model:<modelId>` 或 `model:<modelId>|acct:...` / `model:<modelId>|key:...` 只重置某条模型规则的计数；审批通过后调用 `plugins_reset_channel_rate_limit`，返回 `{ "channelId": "...", "reset": true }`。`GET /v1/plugins/rate-limits` 返回 `{ "statuses": { ... } }`，单个 `GET` 返回 `ChannelRateLimitStatus`（其中 `models` 为 `ModelRateLimitStatus[]`，每个模型规则中的每个 `modelId` 各占一条，逐条给出 `modelId`、`scope`、`windowMode`、`exhausted`、`overall` 或 `subjects`，模型 `PerCredential` 状态的 `subjectKey` 为 `model:<modelId>|<credential-subject-key>`，各模型实时计数与重置彼此独立）；响应全部经过 `redacted`。已知路径上的错误方法返回 405 `method_not_allowed`，多余路径段或未知形状返回 404。

所有端点（除 `GET /v1/ping`）都要求 `Authorization: Bearer <token>`，且拒绝带 `Origin` 的浏览器请求；`Host` 必须是 `127.0.0.1:<port>` 或 `localhost:<port>`。

## 6. 安全红线

- 不打印发现文件的 `token`，不把 token 放进 argv、URL、日志或提交；仅 §1.1 的降级场景可在内存内读取并使用。
- 不在命令输出里暴露 API Key / OAuth token；GET 结果里的 `***` 是掩码，不是可写值。`aitoolbox settings` 的 GET 同样会把 WebDAV/S3 凭据和 URL userinfo 遮罩成 `***`。
- `aitoolbox privacy settings` 返回的是用户自己的脱敏词与规则原文（这是配置，不是凭据），不要把它写进日志、提交或发给外部服务。
- 安装远程插件、删除供应商、启停网关前，先向用户说明影响；等待桌面确认，不要代点。
- 插件凭据只由宿主管理，不要手工改 `plugin-auth.json` 或数据库。
