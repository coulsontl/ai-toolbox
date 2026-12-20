# `aitoolbox` Live E2E 用例清单

配套规则见 [`AGENTS.md`](AGENTS.md) 的「Live E2E 验证 SOP」。本文件只提供可复用的用例模板：每个用例执行前先填「现状 / 预期 / 验证 / 回滚」，填不出来就不要执行写命令。

## 0. 每次必做的前置检查

| 检查 | 做法 |
| --- | --- |
| 应用与 CLI 版本 | `aitoolbox status --json` 确认 `enabled`、`running`、`version`；安装的是当前构建的 `aitoolbox` |
| 网关状态 | `aitoolbox gateway clis --json` 保存快照；确认哪些 CLI 处于 single/failover/aggregate |
| CLI 能力 | `aitoolbox cli list --json` 保存快照；只测该 CLI 声明支持的能力 |
| 基线数据 | 保存将要触碰的 provider/model/config/prompt 的 `--json` 输出 |
| 文件基线 | 对将触碰的配置文件算 SHA-256，并复制到备份目录 |
| 数据库基线 | 复制 SQLite 主文件及 `-wal`/`-shm`；记录文件大小与修改时间 |
| 备份目录 | 项目外的时间戳目录，例如 `%TEMP%\aitoolbox-e2e-20261128-1530\` |
| 授权模式 | 确认当前 `approvalMode`；只在本轮需要时临时调整，收尾必须恢复 `always_ask` |

> **禁止用 `claudecode` 做任何写测试。** 只读用例（`provider list/get`、`model list`、`config get`、`cli paths`）可以执行。原因见 SOP：Paseo 的 Claude Code 子代理依赖这份配置。
>
> 推荐的安全写测试对象：`zcode`、`pi`、`oh_my_pi`、`hermes`、`dsh`、`opencode`、`openclaw`（文件/运行时型），以及非 `claudecode` 的网关型 CLI（`codex` / `grok` / `kimi` / `geminicli` / `claudedesktop`）。

## 1. 通用用例模板

每个用例按下面五列记录；「操作」列写完整命令（Key 用 `--api-key-env`，不要写明文）。

| 用例 / 操作 | 现状（执行前） | 预期（成功与失败） | 验证（不只退出码） | 回滚（不符时） |
| --- | --- | --- | --- | --- |
| 示例：`aitoolbox provider create ... --json-body <file>` | CLI 未接管；provider 数 N；config 文件哈希 H0 | 退出 0；DB 多一行；文件不变；无 `config-changed` 之外的副作用 | `aitoolbox provider get --json`；`provider list` 计数 N+1；文件哈希 H0 | 删除合成 provider；恢复 DB/文件备份；核对 `provider list` 回到 N |
| 示例：同上的拒绝路径 | 授权弹窗出现 | 退出 4；`error.code=approval_denied`；无任何写入 | 退出码 + `--json` body；provider 数仍为 N；文件哈希 H0 | 无需回滚；确认无残留 |

## 2. 只读与授权（所有域共用）

| 用例 / 操作 | 现状 | 预期 | 验证 | 回滚 |
| --- | --- | --- | --- | --- |
| `aitoolbox status --json` | 应用运行、控制面开启 | 退出 0；含 `enabled/running/url/discoveryFile/approvalMode`；无 token | 输出字段；`grep` 不到 token/明文 Key | 无需 |
| `aitoolbox cli list --json` | — | 16 个内置 CLI；能力矩阵与 Skill §3 一致 | 对比 `providerCrud/modelCrud/config/prompts/apply/test` | 无需 |
| `aitoolbox cli paths --cli <cli>` | 已知配置路径 | 返回真实路径；文件存在性符合现状 | 对比文件系统 | 无需 |
| 拒绝授权（任一 L1 写） | `approvalMode=always_ask` | 退出 4；`approval_denied`；弹窗关闭；无写入 | 退出码/JSON；文件哈希与 DB 快照 | 无需 |
| 等待超时 | `approvalTimeoutSecs` 调小到 15 | 退出 4；`approval_timeout`；弹窗变为过期 | 退出码/JSON；前端无残留审批卡片 | 恢复原超时 |
| CLI 本地超时 | `approvalTimeoutSecs=15`，`aitoolbox --timeout 2` 发写请求 | 退出 4；`request_timeout`；不能是 `app_not_running`/退出 3 | 退出码/JSON；服务端弹窗随后过期 | 无需 |
| `read_only` 模式写操作 | 设置切 `read_only` | 退出 4；`error.code=read_only`；后端未执行 | 退出码/JSON；文件与 DB 未变 | 恢复原模式 |
| 不支持能力 | 如 `openclaw prompt create` | 退出 4 或 5；`unsupported`（400），不是 `read_only` | `--json` 的 code/status | 无需 |

## 3. 插件域

| 用例 / 操作 | 现状 | 预期 | 验证 | 回滚 |
| --- | --- | --- | --- | --- |
| `plugin list` / `get` / `providers` / `accounts` | 记录插件数与 provider 数 | 只读返回；凭据为 `***`；`hasApiKey` 保留 | 输出中无真实 Key；计数不变 | 无需 |
| `plugin install <本地目录>`（L2） | 记录插件目录与 DB | 退出 0；插件出现；`plugin list` 计数 +1；reload 事件 | `plugin get`；插件目录存在；前端列表更新 | `plugin remove`；删除安装目录；恢复 DB 备份 |
| `plugin enable/disable <id>` | 记录启用状态 | 状态翻转；reload 后页面路由 token 重新签发 | `plugin get` 状态；页面可打开/不可打开 | 反向命令；恢复状态 |
| `plugin reorder <id>...`（L1） | 记录 `plugin list --json` 顺序、各插件 `sortOrder` 与 `plugin middleware` 顺序 | 退出 0；按入参顺序持久化 `sortOrder`；`plugin list` 与中间件执行顺序同步变化；未列出的插件排在后面；人类输出 `#1` / `#2`…，`--json` 原样返回记录数组；空数组/非字符串条目 400 且无写入 | `plugin list --json` 的 `sortOrder`；`plugin middleware --json`；再按原顺序执行一次 reorder | 反向 `plugin reorder` 原顺序，或恢复 DB 备份 |
| `plugin options --set` | 记录原 options | 合并/替换符合 `--set`；非法 JSON 400 且不改 | `plugin options` 读回；DB 快照 | 回写原 options 或恢复 DB |
| `plugin logs` / `clear-logs` | 有日志 | 读取分页；clear 后为空；不影响插件运行 | 再读 logs；插件仍 enabled | 无需（日志不可恢复，接受） |
| `plugin link-cli` | 记录目标 CLI provider | URL provider 与 body `providerId` 不一致时 400；一致时创建链接 | `provider get`；CLI 列表出现插件 provider | 删除链接 provider；恢复 DB |
| `plugin remove --purge-data` | 记录插件数据目录 | 插件与数据都删除；未带 flag 时保留数据 | 目录存在性；`plugin list` | 从备份恢复目录与 DB |
| `plugin settings`（只读） | 记录 `bunManualPath` / `npmRegistry` / `followAppProxy` / `providerAutoCheckin` | 只读返回；不含凭据 | 输出与设置页对比 | 无需 |
| `plugin settings --china-mirror true`（L1） | 记录原 `npmRegistry` | 只改 `npmRegistry`；其余字段保留；`plugin settings` 读回一致 | 读回；设置页显示镜像开启 | `--china-mirror false` 或恢复 DB |
| `plugin settings --bun-path` / `--clear-bun-path`（L1） | 记录原 `bunManualPath` | 局部更新；未传字段不变；非法路径不阻止保存但 `bun-status` 反映不可用 | `plugin settings`；`plugin bun-status` | 回写原路径；恢复 DB |
| `plugin settings --auto-update true --auto-update-interval 6`（L1） | 记录原自动更新字段与 `lastAutoUpdateCheckAt` | 只改 `autoUpdateEnabled` / `autoUpdateIntervalHours`；其它字段与时间戳保留；间隔 0/721 被 clamp | `plugin settings` 读回；DB 快照 | 回写原值；恢复 DB |
| `plugin update --check-only`（L0） | 记录版本、插件目录、`lastAutoUpdateCheckAt` | 退出 0；返回 `items`（含 skipped 原因）；不下载、不写时间戳、不改目录 | `--json`；目录哈希；settings 快照 | 无需 |
| `plugin update <id>`（L2） | 记录 `spec` / `options` / `enabled` / `installedAt` / `marketId` 与版本 | 版本变化；上述用户字段不变；runtime reload；`plugins-updated` 事件触发 | `plugin get`；目录 package.json；前端版本号 | 回装原版本或恢复 DB/目录 |
| `plugin update`（L2，全量） | 记录 enabled/disabled 与 pinned/local/GitHub 记录 | 只更新未锁定的 npm；disabled 更新后仍 disabled；pinned/local/GitHub 为 skipped | `--json` 的 `items`；`plugin get` | 恢复 DB/目录 |
| `plugin provider-options --set`（L1） | 记录原 options | 与 `plugin options` 相同：GET 不带 `--set`，PUT 整对象替换 | 读回；`plugin providers` 的 `optionValues` | 回写原 options |
| `plugin provider-auto-checkin --enabled`（L1） | 记录渠道与账号级签到状态 | 渠道级开关翻转；未配置过的渠道首次写入显式值；账号级旧标记仍兼容 | `plugin providers` 的 `autoCheckin`；`plugin accounts` | 反向命令；恢复 DB |
| `plugin bun-status` / `plugin bun-probe`（只读） | 记录可用 Bun 与路径 | 返回 `available/path/source`；probe 只验证版本，不写设置 | 输出；`plugin settings` 未变 | 无需 |
| `plugin bun-ensure`（L1） | 记录 `available` 与托管目录 | 已可用时不重复下载；缺失时下载并校验 SHA-256 | `plugin bun-status`；托管目录文件 | 无需（可保留运行时）；异常时删除托管目录重试 |
| `plugin host-status` / `plugin host-restart`（L0/L1） | 记录宿主 `running`、`crashes`、`circuitOpen` | status 只读；restart 先中断再拉起，generation 递增且不计崩溃 | 两次 `host-status` 对比 `startedAt`/`pid` | 无需；若插件进行中先等请求结束 |
| `plugin pages`（只读） | 记录启用插件页面 | 返回已启用插件的页面清单；不返回 token | 输出与插件中心页面列表对比 | 无需 |
| `plugin tools`（只读） | 记录启用 Provider 插件与网关状态 | 返回 `endpointUrl`/`aliasUrl`/`gatewayRunning`/`mcpServerId`/`tools[]`；无启用 Provider 插件时为空表且不启动 Bun | `--json`；`plugin host-status` 未因读取变成 running | 无需 |
| `plugin sync-tools-mcp`（L1） | 记录中央 MCP server 列表 | 创建或刷新 HTTP server `ai-toolbox-plugins`，URL 指向 `/mcp/plugins`；触发 MCP 同步；返回 `mcpServerId` | `plugin tools --json` 的 `mcpServerId`；MCP 页面 server 列表；目标 CLI MCP 文件 | 删除该 MCP server 或恢复 DB |
| `plugin actions` / `plugin panels`（只读） | 记录启用插件的 `magpie.actions` / `magpie.panels` | 只返回启用插件；字段包含 `pluginId`/`menu` 或 `panelId`/`slot`；不返回 token | 输出与插件中心菜单/面板对比 | 无需 |
| `plugin hooks`（只读） | 记录 Bun 宿主状态 | Bun 未运行时返回空表且不启动 Bun；运行中返回 `calls`/`failures`/`avgMillis`/`lastOutcome`/`lastBytes` | `--json`；`plugin host-status` 前后对比 | 无需 |
| `plugin checkin status` / `runs`（L0） | 记录当前签到计划、补签设置与记录数 N | 退出 0；无授权弹窗；快照含 `beijingDay`/`nextRunAt`/`today*Accounts`/`plans[]`/`config.retry`；`runs` 支持合法筛选组合（`--range today --outcome failed --source scheduled --provider <id> --search <text> --limit 50`）；非法 range/source/outcome/空字符串/越界或非整数 limit 返回 400 且无写入；响应经脱敏，无凭据明文 | `--json` 字段核对；人类输出含今日进度、下次执行、计划列表与补签规则；`GET /v1/plugins/checkin` 计入无弹窗只读 | 无需 |
| `plugin checkin set-enabled` / `plan-upsert`（L1） | 记录全局开关、已有计划（`plan-1`）、渠道的 `autoCheckin` | 审批允许后退出 0：开关翻转；`plan-upsert` 无 `--id` 新建并返回 `id`，带 `--id` 走 `PUT` 更新且 body `id` 与路径不一致 400；未知键、非法 `HH:mm`、`endTime < startTime`、非法 `customStartTime`、空 `providerId`、空对象 `enabled` 均 400 **不弹审批窗**；新计划包含的渠道会从其它计划移出并同步渠道开关 | `plugin checkin status --json` 的 `config.enabled` 与 `plans`；`plugin providers --json` 的 `autoCheckin`；弹窗摘要与 `--json` 错误码 | 反向 `set-enabled`；恢复原计划（`plan-upsert --id` 原字段 + `plan-delete` 合成计划）或恢复 DB 备份 |
| `plugin checkin plan-enable` / `plan-disable` / `plan-run`（L1） | 记录目标计划 `enabled`、账号签到状态与运行记录数 | 审批允许后退出 0：启停状态翻转并同步渠道开关；`plan-run` 立即按 `manual` 来源执行并返回 `{ planId, total, succeeded, failed, skipped, results[] }`，CLI 本地 socket 超时 ≥330s；空 id 或不存在计划 404，body 非 `{}`/`null` 在 `plan-run` 上 400，均**不弹审批窗** | `plugin checkin status --json` 的 plan 状态/槽位；`plugin checkin runs --json --source manual` 出现记录；退出码/弹窗 | 反向 `plan-enable`/`plan-disable`；运行记录用 `runs-clear` 或按备份恢复；恢复 DB |
| `plugin checkin retry`（L1） | 记录原 `config.retry`（自动重试开关、间隔、每日上限、固定时刻） | 审批允许后退出 0：只修改传入字段，未传字段保留（审批后重读最新配置合并）；返回归一化后的补丁结果；未知键、类型错误、非法 `HH:mm`、`--delay-minutes` 不在 5–720、`--max-retries` 不在 1–20、固定时刻超过 12 个均 400，无任何参数本地退出码 2；`--clear-fixed-times` 与 `--fixed-time`、`--json-body` 与其它标志互斥 | `plugin checkin status --json` 的 `config.retry`；`--json` 错误码；弹窗摘要 | 用原值再执行一次 `retry`（或用原 `--fixed-time`/`--clear-fixed-times`）；恢复 DB |
| `plugin checkin plan-delete` / `runs-clear`（L2） | 记录合成计划与记录数 N；准备拒绝授权场景 | 允许后退出 0：删除返回 `{ deleted: true, planId }`，再删 404；`runs-clear` 返回 `{ removed: N }`；拒绝授权退出 4 `approval_denied` 无变化；不存在计划删除 404 **不弹审批窗**；`read_only` 下写操作退出 4 `read_only` | `plugin checkin status --json`；`plugin checkin runs --json` 的 total；退出码/弹窗 | 重建合成计划；记录不可恢复则恢复 `<dataDir>/checkin-runs` 与 DB 备份 |

## 3.1 模型路由域

| 用例 / 操作 | 现状 | 预期 | 验证 | 回滚 |
| --- | --- | --- | --- | --- |
| `route list` / `route get <id\|modelId>`（L0） | 记录路由数 N、启用状态与 target 数 | 只读；`get` 先按记录 id、再按公开 `modelId`；返回无凭据 | `--json` 输出；`route list` 计数不变 | 无需 |
| `route create`（L1） | 记录 N、可用 provider 与合法 modelId | 退出 0；新路由出现；targets/权重/优先级/策略按入参；重复 `modelId` 400 且无写入；body 带 `id` 400 | `route list --json`；`route get --json`；DB 快照 | `route delete <id>`；恢复 DB 备份 |
| `route update`（L1，局部） | 记录原 `modelId` / targets / 策略 | 只改提交字段；省略 `modelId` 保留原值；body `id` 与路径不一致 400；空 targets 允许 | `route get --json` 对比 | 回写原字段；恢复 DB |
| `route enable` / `route disable`（L1） | 记录 `enabled` 与 CLI 模型目录 | 状态翻转；禁用后该模型从 `model-router` 的 CLI 目录消失 | `route get`；`aitoolbox model list --cli <cli> --provider model-router` | 反向命令；恢复 DB |
| `route delete`（L2） | 记录路由与引用它的 CLI provider | 路由删除；返回 `{ok,id}`；不级联删除渠道；再删 404 | `route list`；`channel list` 的 `referencedRouteCount` | 用原参数重建路由 |
| `route import`（L1） | 记录现有路由 | 数组 body 自动包 `items`；对象 body 原样；`--merge-existing` 只补新 pair；非法条目计入 `skipped` | `--json` 的 `created/updated/skipped/routes`；`route list` | 删除导入产生的路由 |
| `route settings`（GET，L0） | 记录当前策略 | 返回 `loadBalancerStrategy/stickyMode/stickyTtlSecs/endpointUrl/gatewayRunning` | 输出与插件设置页对比 | 无需 |
| `route settings --strategy/--sticky-mode/--sticky-ttl`（L1） | 记录原策略 | 局部更新；未传字段保留；非法策略 400；ttl 正整数并 clamp 60–86400 | 读回；`route get` 的 `default` 策略继承结果 | 回写原策略；恢复 DB |
| `route` 写操作拒绝授权 | 弹窗出现 | 退出 4；`approval_denied`；无路由写入 | 退出码/JSON；`route list` 快照 | 无需 |

## 3.2 自定义渠道域

| 用例 / 操作 | 现状 | 预期 | 验证 | 回滚 |
| --- | --- | --- | --- | --- |
| `channel list` / `channel get`（L0） | 记录渠道数与 Key 数 | 响应**不含** `apiKeys` / `disabledApiKeys`；只有 `hasApiKey`、`apiKeyPreview(s)`、`keyCount`、`disabledKeyCount`、`disabledApiKeyPreviews`、`keyStrategy`；`headerOverrides` 的敏感 `set` 值显示 `***` | `--json` 中 grep 真实 Key 不存在；字段完整性 | 无需 |
| `channel create`（L1） | 记录渠道数 N | 新渠道出现；`apiKeys` 数组可拼接为初始 Key；baseUrl 指向本机网关 `/plugin/` 时 400；缺字段/含 `***` 400 且无写入 | `channel get`；`plugin providers` 出现渠道；DB 快照 | `channel delete <id>`；恢复 DB |
| `channel update`（L1，局部） | 记录原 Key 指纹（勿打印）、模型与 header | 省略 Key 字段保留原 Key；`disabledApiKeys` 只能是最终 Key 子集；全部停用 400；`***` 400；id 不一致 400 | `channel get` 的 `keyCount`/`hasApiKey`；上游仍可用 | 回写原字段；恢复 DB |
| `channel delete`（L2） | 记录渠道与 `referencedRouteCount` | 删除；返回值含引用路由数；审批摘要含渠道名与引用数；被路由引用时不静默级联删除路由 | `channel list`；`route list` 中 target 指向状态 | 用原配置重建渠道 |
| `channel fetch-models`（L0） | 记录渠道与模型列表 | 使用已存 baseUrl/Key 拉取；不写 provider 模型；body 传 `baseUrl`/`apiKey` 400 | `--json`；`channel get` 模型未变；上游只收到已存地址 | 无需 |
| `channel test --model`（L0） | 记录模型与 `apiId` | 成功/失败都返回结果对象（`success`、`latencyMs`、`error`）；body 传 `baseUrl`/`apiKey` 400 | `--json`；渠道记录未变 | 无需 |
| `channel` 写操作拒绝授权 | 弹窗出现 | 退出 4；`approval_denied`；无渠道写入 | 退出码/JSON；`channel list` 快照 | 无需 |

## 3.3 Skills 域

> 写测试只使用**临时目录里的自定义工具**（`custom_tool`，`force_copy=true`）承载目标，不写入宿主机任何真实工具目录（`~/.claude`、`~/.codex`、`~/.agents/skills` 等）。在项目外创建 `<TMP>/e2e-skills-<timestamp>/`（`source/`、`tool-a/`、`tool-b/`），在 Skills 设置里把一个自定义工具的 skills 目录分别指向 `tool-a` / `tool-b` 并开启强制复制；必要时用应用设置把中央仓库也指向隔离目录，避免污染现有 Skills。测试结束后删除临时 Skill、临时自定义工具与中央仓库里的小时备份 `<dataDir>/skills-backup/<skillId>-*`，并恢复 DB 备份。

| 用例 / 操作 | 现状 | 预期 | 验证 | 回滚 |
| --- | --- | --- | --- | --- |
| `aitoolbox skills list --json`（L0） | 记录 Skills 数 N 与内置 Skill | 退出 0；返回 N 条 `ManagedSkillDto`（含 `id`/`name`/`source_type`/`central_path`/`enabled_tools`/`targets`）；不含 token 或凭据；无需授权 | 退出码/JSON；无弹窗；`skills list` 计数不变 | 无需 |
| 准备：隔离自定义工具 + 本地 Skill | 记录 `<TMP>/e2e-skills-*` 与 `tool-a`/`tool-b` 的初始内容 | 两个自定义工具（`force_copy=true`）出现在 Skills 设置；安装本地 Skill 后只在隔离目录出现副本；宿主机工具目录无变化 | `skills list --json` 含该 Skill 与两个目标 `mode=copy`；记录 `content_hash` 与宿主机目录基线 | 删除测试 Skill 与临时自定义工具；删除 `<TMP>/e2e-skills-*`；恢复 DB |
| `aitoolbox skills update <id> --json`（成功 + 内容变化） | 记录 `content_hash=H1`；修改 `<TMP>/source/SKILL.md` 为 V2 | 审批允许后退出 0；`content_changed=true`；`updated_targets` 包含两个自定义工具；`targets[]` 两个 `status="ok"`；两个隔离目录的 `SKILL.md` 都变为 V2；触发 `skills-changed` | `--json` 的 `content_changed`/`updated_targets`/`targets`；`skills list --json` 的 `content_hash` 与 `targets`；直接读两个隔离目录文件 | 把源文件改回 V1 再次 update（或删除 Skill 恢复 DB/目录备份） |
| `aitoolbox skills update <id> --json`（内容未变） | 刚完成上一步，源内容不变 | 退出 0；`content_changed=false`；`updated_targets=[]`；`targets[]` 均为 `ok` 且 `synced_at` 不变；不弹窗（L0 读取无授权，L1 更新仍需授权但无写盘） | `--json` 三个字段；两个隔离目录文件 mtime 不变 | 无需 |
| `aitoolbox skills update <id> --json`（单目标失败） | 把 `tool-a` 的隔离 skills 根目录替换为同名普通文件（阻断复制）；修改源为 V3 | 授权允许后退出 5；`error.code=skill_sync_failed`；`error.message` 含 Skill 名、`content_hash`、失败数与 `tool-a: ...`；`error.details.targets[]` 中 `tool-a` 为 `status="error"`、`tool-b` 为 `status="ok"`（未被阻断）；中央仓库已是 V3；`tool-b` 内容为 V3，`tool-a` 无新副本；失败目标写回 `sync_details`（保留原 `target_path`/`mode`/`synced_at`） | 退出码 + `--json` 的 `error.code`/`message`/`details`；`skills list --json` 中该目标 `status="error"` 且带 `error_message`；读 `tool-b` 与中央仓库 | 删除阻断文件并重建 `tool-a` 目录 |
| `aitoolbox skills update <id> --json`（修复后重试恢复） | 删除阻断文件、重新创建 `tool-a` 目录；源内容保持 V3 不变 | 授权允许后退出 0；`content_changed=false`；`updated_targets` 仅含 `tool-a`；`targets[]` 中 `tool-a` 变回 `status="ok"`、`error=null`；`tool-a` 隔离目录出现 V3 副本；`sync_details` 错误清除；`tool-b` 不被重写 | `--json` 的 `content_changed`/`updated_targets`/`targets`；`skills list --json` 中两目标 `status="ok"`；读 `tool-a` 文件 | 删除测试 Skill/自定义工具与临时目录；清理测试备份 |
| `aitoolbox skills update <id> --json`（拒绝授权 / 空 id / 只读） | 同上隔离环境 | 拒绝授权退出 4 `approval_denied` 且无写盘；`skills update "   "` 退出 2 `usage_error`（不连应用）；`read_only` 模式退出 4 `read_only`；对 `management_enabled=false` 的 Skill 更新只改中央仓库、`targets=[]` 且隔离工具副本不变 | 退出码/JSON；文件哈希；`skills list --json` 目标未变 | 无需（按需恢复授权模式） |

## 3.4 MCP 域

> 写测试只使用**临时目录承载的自定义工具**（`custom_tool`，其 `mcp_config_path` 指向 `<TMP>/e2e-mcp-<timestamp>/tool-a/mcp.json` 与 `tool-b/mcp.json`，`mcp_config_format="json"`、`mcp_field="mcpServers"`）作为同步目标，绝不写入或修改宿主机真实工具（`claudecode`、`claudesktop`、`codex`、`grok`、`kimi`、`geminicli`、`zcode`、`opencode`、`~/.claude`、`~/.codex` 等）的 MCP 配置，也不启用任何真实工具作为同步目标。在项目外创建 `<TMP>/e2e-mcp-<timestamp>/` 并备份 DB 与授权模式；测试结束后删除合成 MCP Server、临时自定义工具与 `<TMP>/e2e-mcp-*`，恢复 DB 与 `approvalMode=always_ask`。

| 用例 / 操作 | 现状 | 预期 | 验证 | 回滚 |
| --- | --- | --- | --- | --- |
| `aitoolbox mcp list` / `get <id>` / `tools` / `scan`（L0） | 记录 Server 数 N、支持 MCP 的工具与 `<TMP>` 配置快照 | 退出 0；无需授权弹窗；响应不含 token；Server 的 `server_config.headers` / `http_headers` 中 `Authorization` / `X-API-Key` / `X-Key` / `Proxy-Authorization` 等非空值显示 `***`，真实 secret 不出现在任何输出；`bearer_token_env_var` 与普通头保留；`mcp scan` 返回的 `servers[].server_config` 同样脱敏 | `--json` 输出中 grep 真实 secret 不存在；`mcp scan` 不写 DB；`/tmp` 配置未变 | 无需 |
| 准备：隔离自定义工具 `custom_tool` | 记录 `<TMP>/e2e-mcp-*` 初始内容与 DB 快照 | 两个自定义工具（`tool-a` / `tool-b`）的 MCP 路径指向临时目录；宿主机真实工具配置哈希不变 | `mcp tools --json` 包含这两个自定义工具；读取临时目录文件确认 | 删除临时自定义工具与 `<TMP>/e2e-mcp-*`；恢复 DB |
| `aitoolbox mcp create --json-body <file>`（L1，http，含 headers secret，仅绑定 `tool-a`） | 记录 N 与临时目录快照 | 审批允许后退出 0；`mcp list` 计数 N+1；响应 `server_config.headers.Authorization` 为 `***`；只有 `<TMP>/.../tool-a/mcp.json` 出现该 server，`tool-b` 与真实工具不受影响 | `mcp get --json`；读隔离 JSON 确认写入的是真实 secret；`grep` 输出无明文；`tool-b` 哈希不变 | `mcp delete <id>`；恢复 DB 与临时目录备份 |
| `aitoolbox mcp create`（错误输入，授权前 400） | 同上 | body 含 `***`（`server_config.env` 或 headers）、未知顶层字段、`server_type` 非法、`stdio` 缺 `command`、`http`/`sse` 缺 `url`、`enabled_tools` 含未知键、`timeout<=0` 均退出 5 `bad_request`，**不弹审批窗**且无写入 | 退出码 + `--json` 的 `error.code`；`mcp list` 计数不变；无弹窗 | 无需 |
| `aitoolbox mcp update <id> --json-body <patch>`（L1，secret 保留） | 记录 tmp 配置与 `mcp get`；原 `timeout=30`、描述非空、secret 为 S | 审批允许后退出 0；patch 把 `GET` 返回的 `***` 原样回传或省略 env/headers 时，隔离工具配置与 `mcp get` 读回的 secret 仍等价为原值 S（真实文件里 S 未变成 `***`）；只改普通字段；省略 `timeout` 仍为 30；`timeout: null` 清空；`timeout<=0`、`description: null`、空对象/未知字段 400 且不弹窗 | 直接读 `<TMP>/.../tool-a/mcp.json` 比对 secret 未变；`mcp get --json` 的 `timeout` / `description`；`tool-b` 哈希不变 | 回写原字段或恢复 DB/临时目录备份 |
| `aitoolbox mcp disable-tool <id> --tool custom_tool_a` / `enable-tool`（L1） | 记录绑定与临时配置 | `disable-tool` 从 `tool-a` 临时配置移除该 server；`enable-tool` 加回；重复同一状态幂等且退出 0；Server 被 `mcp disable` 后 `enable-tool` 400；未知工具键 400；不存在的 id 404（均不弹审批窗） | `mcp get --json` 的 `enabled_tools`；读临时配置；退出码/弹窗 | 反向 `enable-tool`/`disable-tool`；恢复 DB/临时目录 |
| `aitoolbox mcp disable <id>` / `enable <id> --restore-previous`（L1） | 记录 `enabled_tools` 与临时配置 | `disable` 从所有工具移除并记录 `disabled_previous_tools`，返回 `enabled: no`；`enable --restore-previous` 返回 `previousTools` 与 `syncResults`，临时配置恢复；`enable --tool custom_tool_a` 只绑定指定工具（显式空 `tools: []` 不自动恢复） | `mcp get --json`；`tool-a` 临时配置；`--json` 的 `previousTools` / `syncResults`（含 `server_id` / `server_name`） | 重新 `enable`/`disable` 或恢复 DB/临时目录备份 |
| `aitoolbox mcp sync --tool custom_tool_a`（L1，成功与失败） | 记录隔离配置；随后把 `tool-a` 的 `mcp.json` 替换为同名目录阻断写入 | 成功：退出 0，`results[]` 每项含 `tool`、`success`、`error_message`、`server_id`、`server_name`，临时配置更新；阻断后：退出 5 `error.code=mcp_sync_failed`，`error.details.results[]` 含失败的 `server_id` / `server_name` / 脱敏后的 `error_message`，输出中无真实 secret；`sync_details` 记录 `status="error"` | `--json` 的 `results` / `error.details`；`mcp get --json` 的 `sync_details`；失败时 `tool-b` 不受影响 | 删除阻断目录并重建 `tool-a` 的 `mcp.json`；恢复 DB/临时目录 |
| `aitoolbox mcp delete <id>`（L2）与拒绝/只读 | 记录 N 与临时配置；准备 `read_only` 与拒绝授权场景 | 非空 body 400（不弹窗）；允许后退出 0 返回 `{ok,id}`，从所有隔离工具配置移除，再删 404；拒绝授权退出 4 `approval_denied` 无变化；`read_only` 下所有 MCP 写命令退出 4 `read_only` 无弹窗；空 id / 空 `--tool` 退出 2 `usage_error` 且不连应用 | 退出码/`--json`；`mcp list` 计数；临时配置哈希；真实工具配置哈希不变 | 恢复 DB 与临时目录备份；恢复授权模式 |
| `aitoolbox mcp scan` + `import --tool custom_tool_a --target-tool custom_tool_b`（L0/L1） | 记录隔离自定义工具配置（含一个 http server 与 headers secret）与 N | `scan` 只读返回该 server 且 `server_config` 中 secret 为 `***`；`import` 审批允许后退出 0，返回 `servers_imported` / `servers_skipped` / `servers_duplicated` / `errors`，新 server 只同步到 `tool-b` 临时配置，`tool-a` 与真实工具配置不变 | `--json` 输出；`mcp get` 脱敏；读两个隔离配置；真实工具哈希不变 | 删除导入的 server；恢复 DB 与临时目录备份 |
| `aitoolbox mcp import --tool cc_switch`（可选，合成来源） | 仅在用户已有 CC Switch 数据且同意时执行；记录 N | 不校验静态工具表；`--no-follow-cc-switch-marks` 写入 `followCcSwitchMarks:false`；`--target-tool` 只指向隔离 `custom_tool`（绝不指向真实工具）；未知 `enabledTools` 键在授权前 400 | `--json` 结果与目标隔离配置 | 删除导入 server；恢复 DB |

## 4. Provider 域

| 用例 / 操作 | 现状 | 预期 | 验证 | 回滚 |
| --- | --- | --- | --- | --- |
| `provider list/get` | 记录 N 与字段 | 只读；`settingsConfig` 为对象；Key 为 `***`；`hasApiKey` 正确 | 输出对比；无明文 | 无需 |
| `provider create`（canonical 字段） | CLI 未接管；文件哈希 H0 | 退出 0；新 provider 的 settingsConfig 落到该 CLI 的类型化结构；文件不变（未 apply） | `provider get --json` 检查 `env`/`auth`/`config`/`modelCatalog`；文件哈希 H0 | 删除新 provider；恢复 DB/文件 |
| `provider create`（`--json-body` 原生结构） | 同上 | 原生结构原样保存；canonical 顶层字段覆盖 JSON 同名项 | `provider get`；必要时 `provider apply` 后看文件 | 同上 |
| `provider update`（不传 Key） | 记录原 Key 指纹（勿打印） | Key 保持不变；普通字段更新；`***` 不会写入 | `provider get` 的 `hasApiKey`；实际 apply 后上游仍可用（或文件中的 hash 不变） | 恢复 provider 原值/DB |
| `provider update`（传 `apiKey=***`） | 同上 | 400；不写入 | 退出码/JSON；文件哈希与 DB 未变 | 无需 |
| `provider apply` | 记录当前 applied provider 与文件哈希 H0 | 退出 0；目标 CLI 文件被该 provider 覆盖；applied 标记唯一 | `provider list` 的 `isApplied`；文件 diff；`gateway clis` 状态 | `apply` 回原 provider；或 restore 备份 |
| `provider apply`（网关接管中） | CLI 处于 single/failover/aggregate；记录清单 | 后端 restore→apply→re-engage；清单/别名/`[agents]` 不变；`gateway clis` 模式不变 | `gateway clis --json` 对比；配置文件最终仍是网关地址；manifest 哈希不变 | 重新 `gateway engage` 原模式；恢复 manifest/文件 |
| `provider apply`（插件 provider） | 记录插件 provider | 走网关 provider 路径；`customUrl` 跨 origin 时 400 且不带本机凭据 | `gateway clis`；请求日志无凭据 | 恢复 provider/网关 |
| `provider test` | 记录 provider 与 model | 成功返回延迟/模型；失败返回稳定错误；网关型 CLI 优先走网关测试 | 输出字段；网关日志出现测试请求 | 无需（只读网络） |
| `provider fetch-models` | 记录原模型列表 | 返回上游模型；不自动写入 provider（除非命令语义明确） | 对比 provider 模型列表 | 如写入则恢复原列表 |
| `provider delete`（L2） | 记录 provider、其模型、是否 applied | 删除 DB 行与其模型；applied 时行为与桌面一致；不误删他人 provider | `provider list`；`model list`；`gateway clis` | 用备份重建 provider/模型；恢复 DB |
| 非静态 CLI（如 `--cli antigravity`） | Antigravity 已迁为动态 `agent:` 插件，不在 16 个静态 `cliKey` 中 | `provider`/`config`/`prompt` 等带本地白名单校验的命令退出码 2；`model` 等直发控制面的命令返回 400 `bad_request`（`Unknown CLI key`） | 退出码 / `--json` 的 code/status | 无需 |

## 5. Model 域

| 用例 / 操作 | 现状 | 预期 | 验证 | 回滚 |
| --- | --- | --- | --- | --- |
| `model list` | 记录模型列表 | 只读；Codex 的默认模型出现在列表 | 输出对比 | 无需 |
| `model add` | 记录列表长度 L0 | 新模型出现；`--name` 生效；不改变 applied 状态 | `model list`；`provider get` 的 modelCatalog | `model delete`；恢复 DB |
| `model delete` | 记录目标模型是否默认 | 删除成功；默认模型回退规则与桌面一致 | `model list`；`provider get` 的 default | 重新 `model add`；恢复 DB |
| `model default` | 记录原默认模型 | 默认切换；Codex 同时写 `[chat].model`（若存在）；不破坏其它模型 | `provider get` 的 default；`model list` | 切回原默认；恢复 DB |
| 网关接管中执行 add/delete/default | CLI 已接管；记录清单 | 走 `with_gateway_reattach`；清单不变；最终仍接管 | `gateway clis`；manifest 哈希；配置文件最终地址 | 重新 engage 原清单 |

## 6. Config 域（format × mode 矩阵）

| 用例 / 操作 | 现状 | 预期 | 验证 | 回滚 |
| --- | --- | --- | --- | --- |
| `config get`（JSON） | 记录文件/DB 与哈希 | 返回对象；secret 为 `***`；无明文 | 输出；`grep` 真实 Key 不存在 | 无需 |
| `config get`（TOML/YAML） | 同上 | 返回原文文本；secret 被结构化替换为 `***`；注释/未知字段保留 | 文本对比；真实 Key 不存在 | 无需 |
| `config get --scope cli/omo` | ZCode/OMO 特有存储 | 读到对应存储；默认 scope 不受影响 | 对比两套存储 | 无需 |
| `config set` patch（JSON） | 记录原配置 | 递归合并；未知字段保留；`***`/null secret 保留旧值 | 读回；文件/db 哈希变化符合预期 | 恢复文件/DB 备份 |
| `config set` replace（JSON） | 同上 | 整份替换；`***` 从旧树回填；未传字段删除 | 读回；旧 secret 仍在 | 恢复备份 |
| `config set` patch（TOML） | 记录注释与 inline table | 递归合并；注释/未知字段/inline table 兄弟键保留；`***` 400 | 文件 diff；读回 | 恢复文件备份 |
| `config set` replace（TOML） | 同上 | 整份替换；`***` 400 | 文件内容；退出码 | 恢复备份 |
| `config set` patch（YAML） | 记录未知字段 | Mapping 递归合并；非 mapping patch 400；`***` 400 | 读回；文件 diff | 恢复备份 |
| `config set` replace（YAML） | 同上 | 整份替换；`***` 400 | 文件内容 | 恢复备份 |
| `config set --file x.yml`（OMP/Hermes） | 记录原配置 | 字符串按 YAML 解析后合并；非法 YAML 400；未知顶层键在 replace 下仍保留 | 读回；退出码 | 恢复备份 |
| `config set`（DSH 0.1.7+ profile 模式） | 记录 profile patch 文件 | `unsupported` 400（不是 500）；文件不变 | 退出码/JSON；文件哈希 | 无需 |
| `config set`（CodeBuddy） | — | `read_only` 403；不写 | 退出码/JSON；文件哈希不变 | 无需 |
| `config set`（WorkBuddy） | — | `unsupported` 400；不写 | 退出码/JSON | 无需 |
| `config extract`（支持列表内） | 记录 DB 公共配置与文件哈希 | 读当前文件→保存；返回等价 `config get` | 读回对比；文件未被改（除后端重写） | 恢复 DB/文件 |
| `config extract`（网关接管中） | CLI 已接管 | 先 restore 再读用户直连配置，最后 re-engage；DB 不出现网关地址 | `config get` 的 baseUrl 不是网关地址；`gateway clis` 恢复 | 恢复 DB；重新 engage |
| `config extract`（不支持 CLI） | — | 405 `method_not_allowed`；不返回成功空对象 | 退出码/JSON | 无需 |

## 7. Prompt 域

| 用例 / 操作 | 现状 | 预期 | 验证 | 回滚 |
| --- | --- | --- | --- | --- |
| `prompt list` | 记录数量 | 只读；`isApplied` 唯一 | 输出对比 | 无需 |
| `prompt create` | 记录数量 | 新方案出现；内容来自 `--content-file`；不自动 apply | `prompt list`；内容读回 | `prompt delete`；恢复 DB |
| `prompt update`（只改名称） | 记录原内容 | 名称变；内容不变 | 读回 | 回写原名/内容 |
| `prompt update`（只改内容） | 记录原名称 | 内容变；名称不变 | 读回 | 回写 |
| `prompt apply` | 记录当前 applied | 目标变 applied；CLI 配置中的 prompt 文件写入正确 | `prompt list`；目标 CLI 配置文件/提示词文件 | `prompt apply` 原方案或 `disable`；恢复文件 |
| `prompt disable`（无 `--id`） | 有 applied | 当前 applied 被移除；其它方案保留 | `prompt list`；CLI 配置 | 重新 apply 原方案 |
| `prompt delete` | 记录方案 | 删除；applied 时行为与桌面一致；不误删 | 列表；CLI 配置 | 重建方案/恢复 DB |
| OpenClaw/WorkBuddy prompt | — | `unsupported` | code/status | 无需 |

## 8. Gateway 域

| 用例 / 操作 | 现状 | 预期 | 验证 | 回滚 |
| --- | --- | --- | --- | --- |
| `gateway status` / `health` / `logs` / `clis` | 记录状态 | 只读；status 含 running/port；logs 分页过滤正确；clis 含 mode/primary/aggregate | 输出对比；无明文凭据 | 无需 |
| `gateway start` | 已停止 | 启动成功；端口监听；`aitoolbox status` 正常 | `gateway status`；端口；日志 | `gateway stop` |
| `gateway stop`（有接管） | 至少一个 CLI 被接管 | 后端拒绝；接管状态不变 | 退出码/JSON；`gateway clis` | 无需；先 restore 再 stop |
| `gateway restart` | 运行中 | 热重启；端口/日志重置；接管保持 | `gateway status`；`gateway clis` | 再 restart；必要时 stop/start |
| `gateway reset-health` | 有冷却条目 | 冷却清空；路由恢复 | `gateway health` | 无需（可重新触发） |
| `gateway engage single`（L2） | CLI direct；记录 provider | CLI 文件改为网关地址；manifest 生成 single；`gateway clis` 显示 single | 文件 diff；manifest；`gateway clis`；请求日志 | `gateway restore`；恢复文件/manifest 备份 |
| `gateway engage failover` | CLI direct；记录候选 | failover 清单写入；主 provider 正确；配置文件指向网关 | `gateway clis` 的 aggregate/failover 详情；manifest | `restore`；恢复备份 |
| `gateway engage aggregate`（省略字段） | 已有 aggregate 草稿/清单 | 省略字段沿用草稿；不会重置别名/站点/`[agents]`；至少一个 provider | `gateway clis`；manifest 哈希；`config get` | 重新 engage 原参数；恢复 manifest |
| `gateway switch`（已接管） | 记录 primary 与清单 | 主 provider 切换；模式/清单/别名不变；文件仍指向网关 | `gateway clis`；manifest 哈希；文件 | `switch` 回原 primary；恢复 manifest |
| `gateway switch`（未接管） | CLI direct | 与桌面一致地拒绝或按实现返回错误；不产生半接管 | 退出码/JSON；`gateway clis` 仍 direct | 无需 |
| `gateway restore`（L2） | CLI 已接管 | 文件恢复为用户直连配置；manifest 清理；`gateway clis` direct | 文件 diff；manifest；`gateway clis` | 重新 engage 原清单；恢复文件备份 |
| `gateway` 写操作拒绝授权 | 弹窗出现 | 退出 4；无状态变化 | 退出码/JSON；`gateway clis`/文件快照 | 无需 |

## 9. 收尾核对表

- [ ] 所有被测文件已按备份恢复，SHA-256 与测试前一致（预期会变的文件除外，且已说明原因）。
- [ ] SQLite 已恢复或差异已逐条解释；`-wal`/`-shm` 未遗留异常。
- [ ] 合成 provider/model/prompt/插件/网关清单已删除。
- [ ] `aitoolbox gateway clis --json` 与测试前快照一致（模式、primary、aggregate）。
- [ ] `approval_mode` 已恢复 `always_ask`。
- [ ] 应用重启后 `aitoolbox status --json` 与只读命令正常。
- [ ] 记录已执行/通过/未验证的用例，以及备份目录位置。
- [ ] 有价值的新场景已补成 Rust/CLI/脚本回归测试。
