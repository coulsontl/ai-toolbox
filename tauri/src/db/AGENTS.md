# DB 后端模块说明

> 本文件只写 `db/` 模块**特有**的语义与坑。数据库的全局铁律（JSONB 主库、表形状、启动兼容检查、迁移前快照、applied 事务、seed 只增不改、已发布迁移不可追加等）在根 `AGENTS.md` 的「SQLite JSONB Database Notes」，不在此重复。

## 一句话职责

- `db/` 是应用唯一的持久化底座：管理 SQLite JSONB 主库的连接/PRAGMA/迁移/健康检查，提供通用 JSONB 读写 helper，并托管模型定价的 seed 与远端同步。

## Source of Truth

- 主库是 `{app_data}/ai-toolbox.db`（`db::SQLITE_DATABASE_FILE`），全局只有一个 `SqliteDbState`，在 `lib.rs` 启动时 `open` 后 `app.manage`。
- **schema 版本的事实源是 SQLite 自己的 `PRAGMA user_version`，没有 `_migrations` 台账表**（`_migrations` 是 OMO 配置文件里的概念，别找错地方）。当前目标版本是常量 `migrations::TARGET_SCHEMA_VERSION`，历史版本号是冻结契约。
- **没有应用层迁移台账表**：v34 已删除历史的 `app_migration`（SurrealDB 时代的一次性数据迁移记录，早已无读写点）。schema 版本只认 `PRAGMA user_version`。
- v35 把剩余的功能域表收敛为四张 `(kind, id)` 作用域表：`skill_entity` / `mcp_entity` / `sync_entity` / `image_entity`。v38 新增 `plugin_entity`（kind 作用域，承载网关插件安装记录 / 市场源 / 供应商选项 / 账号元数据 / 设置），当前 `ALL_TABLES` 共 15 张 JSONB 表。
- v39 是一次性设置数据迁移：只对已有 `settings.visible_tabs` 数组补入 `plugins`（优先插在 `image` 前），解决自定义排序用户升级后插件页默认不显示的问题。它必须留在 DB 迁移里而不是 adapter 归一化里——迁移只跑一次，用户之后在设置里关闭插件页仍然有效；空数组视为用户显式全部关闭，不补。
- v41 是同类的一次性设置数据迁移，针对 Skills 与 MCP 两个新页面：对已有非空 `settings.visible_tabs` 数组补入缺失的 `skills` / `mcp`（按 skills、mcp 顺序插在 `gateway` 前；没有 `gateway` 则依次用 `plugins`、`image`、`ssh` 定位，都没有就追加到末尾）。已有其中一项时只补另一项；空数组仍视为用户显式全部关闭，不补；缺少 `visible_tabs` 键或 `settings/app` 行时静默跳过。同样只跑一次，用户之后手动隐藏不会被重新加回。
- v42 只给 `proxy_request_logs` 追加两个可空展示别名列 `upstream_model_name TEXT` 与 `provider_name TEXT`（走 `add_column_if_missing` 幂等升级），**不触碰 `usage_daily_rollups`**：它的 v40 九列主键已包含 `request_model` / `pricing_model` 等维度，重建会折叠历史归档。
- v43 是一次性数据订正迁移：把 `proxy_request_logs` 中 `route_name IN ('plugin', 'magpie')` 且 `COALESCE(data_source, 'proxy') = 'proxy'` 的历史明细行 `app_type` 统一订正为 `'plugin'`（此前 `/plugin/*` 与 Magpie 根 `/v1/*` 为复用协议转换管线借用了原生 CLI 的 `app_type`）。只有表存在且包含 `route_name` / `app_type` / `data_source` 列时才执行，重复执行幂等；**不改 `usage_daily_rollups`**，也不改原生 CLI 行与 `data_source = 'session'` 行。
- v44 为安全审计补列并新建独立审计表：`proxy_request_logs` 追加 4 个可空列 `client_ip TEXT` / `user_agent TEXT` / `auth_outcome TEXT` / `api_key_name TEXT`（走 `add_column_if_missing` 幂等升级，配索引 `idx_proxy_request_logs_client_ip(client_ip, created_at DESC)`），**不触碰 `usage_daily_rollups`**；`api_key_name` 是请求时的密钥名快照，删除密钥后历史行仍保留。同时新建 `security_audit_logs`（`id` 自增、`created_at` Unix 秒、`event_type`、`actor`、`client_ip`、`user_agent`、`target`、`outcome`、`detail_json`，配 `created_at` 与 `(event_type, created_at)` 两个索引），供面板与 API 密钥写操作通过公开模块 `crate::db::security_audit`（`record_security_audit_event` / `sanitize_user_agent` / `list_recent_security_audit_events`）best-effort 写入；写失败只 `log::warn!`，绝不阻断业务。
- v45 把 `idx_proxy_native_match` 重建为部分索引：`ON proxy_request_logs(app_type, input_tokens, output_tokens, cache_read_tokens, cache_creation_tokens, created_at) WHERE COALESCE(data_source, 'proxy') = 'proxy' AND request_kind = 'request'`（先 `DROP INDEX IF EXISTS` 再 `CREATE INDEX IF NOT EXISTS`，重复执行幂等）。v20 建的原索引没有过滤条件，历史会话导入行（`data_source = 'session'`）也全部进索引，在 `match_proxy` 的启发式匹配里命中后再被 `COALESCE(data_source, 'proxy') = 'proxy'` 回表淘汰；改成部分索引后只索引代理请求行，启发式匹配（`SEARCH ... USING INDEX idx_proxy_native_match (app_type=? AND input_tokens=? AND output_tokens=? AND cache_read_tokens=? AND cache_creation_tokens=?)`）与前置存在性短路探针（`SCAN ... USING INDEX idx_proxy_native_match`）命中该索引，按 `app_type` 汇总时间窗口的探针命中同过滤条件的 `idx_request_logs_proxy_envelope`（同为 proxy-only 部分索引，不扫 session 行）。只有 `proxy_request_logs` 存在且包含 `data_source` / `request_kind` / `app_type` / `input_tokens` / `output_tokens` / `cache_read_tokens` / `cache_creation_tokens` / `created_at` 列时才执行，裁剪表安全跳过；**不触碰 `usage_daily_rollups`**，也不修改冻结的 `migrate_v20`。同时 `SqliteDbState` 新增模块级 `AtomicU64` 从 1 起单调分配、全局唯一的 `instance_id: u64`（`instance_id()` 访问器；同一 state 的 `clone()` 共享同一 ID，不同 DB 实例严格隔离），供后续内存缓存按数据库实例隔离/失效。
- v40 引入网关插件 API 密钥，但**不新增物理表**：密钥记录仍落 `plugin_entity`（`PluginEntityKind::ApiKey`，kind `api_key`）。表形状只改两张用量表——`proxy_request_logs` 增加可空 `api_key_id TEXT`（配 `idx_request_logs_api_key_created_at`），`usage_daily_rollups` 整表重建并把 `api_key_id TEXT NOT NULL DEFAULT ''` 作为**第 9 个主键维度**。这与 v29 / v36 是同一条铁律：SQLite 不能就地改主键，必须重建；不重建的话同一天同模型的所有密钥会折叠成一行，明细按保留期淘汰后按密钥的统计就永久丢失。明细的 `NULL`（可空列）与 rollup 的 `''`（主键列）都表示「未归属」，语义相同但存储形态不同，读写两侧都不要把两者混用。
- v36 预留计价基准与上下文分档：`proxy_request_logs.pricing_model` / `pricing_tier`（均可空），`usage_daily_rollups.request_model` / `pricing_model` / `pricing_tier`（`NOT NULL DEFAULT ''`，追加进主键），`model_pricing.context_tiers`（`TEXT NOT NULL DEFAULT '[]'`，JSON 数组，存高于基础价的阈值档位）。issue #491 已接入这些列：单次请求按 prompt token 数选择分档价并写入 `pricing_model` / `pricing_tier`，rollup 分组与 `LEFT JOIN` 键带上这三列（无值时落 `''`），历史已固化费用不回写。v36 同时把 `gateway_session_usage_state` 改名为 `usage_session_state`，与 `usage_daily_rollups` 的前缀保持一致。
- 表名的唯一来源是 `schema::DbTable`；表名与 JSON 字段路径都要经过 identifier 校验（字母/数字/下划线，首字符必须是字母或下划线），外部输入不得直接 `format!` 进 SQL。
- **`DbTable` 是「带作用域的表的引用」，不是表本身**：`CliProvider(Cli::Codex)` 与 `CliProvider(Cli::Kimi)` 都是 `cli_provider`；`SkillEntity(Skill)` 与 `SkillEntity(Group)` 都是 `skill_entity`。作用域由变体自己携带（`DbTable::scope()`），所有 helper 自动加 `cli_key` / `kind` 谓词，**不需要也不允许调用方另传**。
  - 这样设计是因为 `db_update_applied_status` 会先清空整个作用域内的 `is_applied` 再置位：作用域一旦漏传，就会把别的 CLI 的 applied 状态全部清掉，不报任何错。放进变体后结构上无法漏。
  - 建表用 `ALL_TABLES` 时它按 `name()` 去重（`all_table_names()`），因为同一个物理表有多个变体。
- 少数**非 JSONB 的独立物理表**不在 `DbTable` 里：`proxy_request_logs`、`usage_daily_rollups`（网关用量，归 `proxy_gateway/`）、`security_audit_logs`（安全审计，归 `db/security_audit.rs`）与 `model_pricing`（模型定价，归 `proxy_gateway/pricing.rs` 与本文的 seed）。它们用列式 schema，读写走原生 SQL，不套 `db_get`/`db_put`。
- `sync_entity` 里 WSL 与 SSH 的 file mapping **必须用不同 kind**：两张旧表的 id 在真实库里几乎完全重叠（`opencode-main`、`claude-config` …），合进一个 kind 会静默覆盖。`config` 与 `defaults_version` 也必须是不同 kind，否则 `db_list` 会把版本行当配置行返回。
- 模型定价的默认数据统一由单一 v2 资源文件 `model_pricing_v2.json` 提供（同时包含基础单价与可选 `context_tiers`），按「app data 缓存文件 `model_pricing_v2.json` → 内置 `resources/model_pricing_v2.json`」逐条补齐，远端 URL 列表由后端独占维护（主源 + jsDelivr 镜像，顺序回退，前端不传 URL）。缓存文件只是远端数据的缓存；`model_pricing` 表里已有的行（用户可改）才是事实源。seed 对缺失行执行 `INSERT OR IGNORE` 写入全部列（含 `context_tiers`）；对已有行且本次条目 `context_tiers` 非空时，仅当该 `model_id` 尚未记录在独立 `settings` 行 `model_pricing_tier_backfilled`（JSONB `{"model_ids": [...]}`）中，且库中 `context_tiers = '[]'`、基础四列仍精确等于官方默认价时，才一次性回填官方分档（处理后合并记录所有带分档的官方 `model_id`；`settings` 表不存在的轻量单测会跳过读写），绝不覆盖用户已有价格、改过基础价的行、自定义分档或用户主动清空的分档。无分档的模型在 JSON 中省略 `context_tiers` 键（`#[serde(default, skip_serializing_if = "Vec::is_empty")]`）。

## 核心设计决策（Why）

- 单连接 + 单 `Mutex`（`SqliteDbState { conn: Arc<Mutex<Connection>> }`）而不是连接池：本地单机、并发低，串行化换来「不用考虑多连接写锁争用」的简单性；代价是所有 DB 操作全局串行，长闭包会阻塞其它读写。
- 用 JSONB 单表承载业务实体，而不是每个实体一张宽表：字段演进不需要迁移，默认值由各模块 adapter 兜底；代价是查询只能走 `json_extract`，需要过滤/排序的字段必须显式建 JSON 索引。
- 迁移是「每步一个 SAVEPOINT + 单调整数版本号」，没有 down migration；失败即该步回滚并把错误抛给启动流程。
- 升级真实文件库前先落一份迁移前快照，快照失败默认阻断升级（fail-closed）——宁可打不开，也不能在没有回退点的情况下改用户库。桌面端据此进入恢复界面（重试 / 用户明确选择「不备份，继续升级」/ 退出）；无头服务保持失败退出。

## 关键流程

```mermaid
sequenceDiagram
  participant App as lib.rs 启动
  participant Open as SqliteDbState::open
  participant Mig as migrations::run_all
  participant Seed as model_pricing_seed
  participant Biz as 业务模块

  App->>Open: open(app_data/ai-toolbox.db)
  Open->>Open: PRAGMA user_version 只读检查（过新立即报错）
  Open->>Open: busy_timeout + 空库在 WAL 之前设 auto_vacuum=INCREMENTAL
  Open->>Open: health::verify_jsonb_support
  Open->>Open: 需要升级时先写 sqlite-migration-backups/ 快照（失败即中止，不写库）
  Open->>Open: PRAGMA journal_mode=WAL / synchronous / foreign_keys / cache_size
  Open->>Mig: 逐版本 SAVEPOINT 迁移 + 递增 user_version
  Open->>Seed: ensure_seeded（缓存 + 内置，INSERT OR IGNORE）
  Open->>Open: health::quick_check
  App->>Biz: app.manage(state)
  Biz->>Open: with_conn / with_conn_mut 闭包内读写
```

## 易错点与历史坑（Gotchas）

- **嵌套 `with_conn` 会死锁**：`Mutex` 不可重入，在 `with_conn`/`with_conn_mut` 闭包内再次对同一个 `SqliteDbState` 调 `with_conn` 会永久阻塞（不报错）。「先读后写」要么放进同一个闭包，要么用 `db_transaction`（需要 `&mut Connection`，即 `with_conn_mut`）。跨模块的 best-effort 记录（如 `record_provider_last_used_best_effort`）必须在闭包外调用。
- **`db_put` 是整记录覆盖，而且会冻结时间戳**：`db_get`/`db_list` 返回的 Value 被注入了 `id`/`created_at`/`updated_at`；把这条记录直接 `db_put` 回去时 JSON 已带 `updated_at`，写入的就是旧值，**不会刷新**。局部更新一律用 `db_patch_fields`（除非 patch 显式包含 `updated_at`，它会自动写成当前时间）。用陈旧快照整份 `db_put` 还会丢掉并发写入的相邻字段。
- **`db_patch_fields` 是「读-改-写整条记录」**：它保留未知字段与嵌套路径的兄弟键（`settings_config.env.OLD` 不会被覆盖），但内部先 `db_get` 再 `db_put`，并发写同一记录仍可能互相覆盖；共享记录要按「谁拥有哪些字段」分工，不要靠它兜底并发。
- **`db_patch_where_bool` + 单条 patch 表达不了互斥状态**：`is_applied` 这类「同表至多一条为真」的切换必须用 `db_update_applied_status`（单事务内先全清再置位，目标不存在则整体回滚），不能在业务层先 `db_patch_where_bool` 再单独 patch 目标记录。
- **`db_query_by_field` 的类型语义是手写的**：bool 走 `CAST(... AS INTEGER) = 1/0`；整数/浮点分别 CAST；字符串按文本等值（JSON number 不会等于同值字符串）；数组/对象用 `json(a) = json(b)` 做结构比较；`Value::Null` 是 `IS NULL`。过滤/排序字段要有对应 JSON 索引（`is_applied`/`sort_index` 等由 `migrations` 建）。
- **`data` 里是否带 `id` 不可依赖**：写入不会自动剔除，读取时 `db_get` 用列值覆盖 `id`，所以读回再写不会污染读取结果；`db_patch_fields` 在写回前显式移除 `id`。新代码不要假设 `data` 里有或没有 `id`。
- **版本过新必须硬失败**：`ensure_supported_user_version` 在设置任何 PRAGMA 之前跑；`user_version > TARGET_SCHEMA_VERSION` 时返回带 `AI_TOOLBOX_SQLITE_SCHEMA_TOO_NEW` 前缀的错误，`lib.rs` 据此进入无数据库的恢复界面（`startup_recovery` + 前端 `get_startup_recovery_info`，兼容旧的 `get_startup_recovery`），既不降级 schema 也不 `panic!`。回归见 `tauri/tests/sqlite_jsonb.rs` 的「过新版本时文件不被改动」用例。
- **迁移前备份失败默认 fail-closed，且失败时主库字节不变**：`SqliteDbState::open` 保持默认要求备份，失败返回带 `AI_TOOLBOX_PRE_MIGRATION_BACKUP_FAILED` 前缀的错误。备份检查已前移到任何会写库的 PRAGMA（尤其 `PRAGMA journal_mode = WAL` 会写 page 1）之前，失败时直接中止，主库文件字节与 `user_version` 都不变；半成品备份文件会被删除。`initialize_connection` / 内存库仍跳过备份。
  - 用户明确选择「不备份，继续升级」时，桌面端 `continue_startup_without_pre_migration_backup` 写一次性短时效标记（temp 目录，TTL 120 秒）并调用 `restart_app`；重启后 `lib.rs` 通过 `startup_recovery::take_skip_pre_migration_backup_request()` 消费标记并调用内部入口 `SqliteDbState::open_without_pre_migration_backup`（也支持一次性环境变量 `AI_TOOLBOX_ALLOW_PRE_MIGRATION_BACKUP_FAILURE=1`）。重启失败会删除标记，保持备份闸门有效；过期或畸形标记视为无效。
  - 无头 server（`crates/server/src/bootstrap.rs`）只调用 `SqliteDbState::open`，不消费标记也不提供绕过命令，继续保持 fail-closed 退出语义。
  - 恢复界面状态由 `StartupRecoveryInfo { kind, message }` 表达：`schema_too_new` 走自动更新界面；`pre_migration_backup_failed` 显示检查磁盘空间/目录权限说明与「重试 / 不备份，继续升级 / 退出」三个操作。回归见 `tauri/tests/sqlite_jsonb.rs` 的 `sqlite_state_open_fails_closed_when_pre_migration_backup_cannot_be_created`。
- **`TARGET_SCHEMA_VERSION` 是全局单调游标，分叉期间极易撞号且双向静默**：在 worktree/分支上新增迁移时，若分叉之后 `main` 也推了迁移，两边可能选中同一个 `vN`。此时 `run_all` 的 `if current_version < N` 对**已经把版本号推上去的库**永不成立——你新加的表/列一张也不会建，且不报任何错；反过来，如果你改写了 main 那一段，全新库则会**永久缺少 main 的列**，在别人的功能上造成回归。写迁移前必须 `git log --oneline $(git merge-base HEAD main)..main -- tauri/src/db/migrations.rs` 确认 main 这期间有没有动版本号，新版本号取 `max(分叉点, main 当前) + 1`。撞号时把 main 那一段**逐字还原**，自己的内容顺延到更高版本号，不要合并进同一个 `migrate_vN`。回归用例必须从「`user_version` 已是旧迁移版本、但缺新表/新列」的真实形状起步（`v32_migration_adds_workbuddy_tables_to_an_already_v31_database`）；把版本号降回去再跑是假通过。
- **迁移前快照只对真实文件库做**：`in_memory_for_test` / `initialize_connection` 不产生快照；文件库在 `0 < user_version < TARGET` 时写到 `<db 目录>/sqlite-migration-backups/`，写不出来就阻断升级（错误信息里带 from/to 版本）。
- **`change_hook` 目前只在测试里用**：`install_change_recorder` 记录 `(action, database, table, row_id)`，但生产启动路径没有安装它——**DB 层不发任何 Tauri 事件**。需要「改完通知前端」的模块必须自己 `emit`（如 `config-changed`），不要假设写库会触发同步或缓存失效。
- **SQLite 快照与自动收缩入口**：
  - `backup::backup_to_path` 保留「先 `wal_checkpoint(TRUNCATE)` 再 `conn.backup`」语义，用于迁移前快照、恢复前安全回滚点、会话导入前备份等需要完整旧态的场景；不要在业务代码里另写 `conn.backup` 直调。
  - `backup::backup_compact_to_path` 用于用户备份 zip 的 `sqlite/ai-toolbox.db` 快照：先 `wal_checkpoint(TRUNCATE)`，目标文件已存在则先删除（忽略 `NotFound`，`VACUUM INTO` 要求目标不存在），再执行 `VACUUM INTO ?1`，导出的快照不含 freelist 空闲页；目标路径必须是 UTF-8，失败信息带路径。恢复前安全回滚点继续使用 `backup_to_path`。
  - **空闲页回收走后台增量架构，启动路径不再同步全量 `VACUUM`**：
    - 新库/空库在 `initialize_connection_inner` 中、`PRAGMA journal_mode = WAL` **之前**执行 `PRAGMA auto_vacuum = INCREMENTAL`（`backup::enable_incremental_auto_vacuum`）。顺序不能颠倒：WAL 会写 page 1 使库非空，之后再设 `auto_vacuum` 变成 no-op。已有页的非空旧库无法靠 PRAGMA 切换，必须全量 `VACUUM` 重建才生效；`auto_vacuum=NONE` 时 `PRAGMA incremental_vacuum` 什么都不做。
    - `lib.rs` 启动后延迟 10 秒在后台任务（`spawn_blocking`）首次运行 `SqliteDbState::run_incremental_vacuum_maintenance`，之后每 24 小时一次；失败只记 `warn!`，绝不阻断启动。维护任务本身不持有连接锁：`incremental_vacuum_in_batches` 先读一次初始 `freelist_count` 设界，再按每批 `VACUUM_BATCH_PAGES = 512` 页拆批；**每一批**都单独获取 `SqliteDbState` 的连接锁，把 `PRAGMA incremental_vacuum(512)` 的所有返回行 step 完再释放锁，批次之间调用 `between_batches`（维护任务里 `sleep(1ms)`）让业务读写插队，不会长时间阻塞供应商列表/启动。回收完成后 best-effort 执行 `wal_checkpoint(TRUNCATE)`。
    - 模式已是 `INCREMENTAL`（mode 2）的库走分批回收；仍是 `NONE`（mode 0）的旧库只在超过原阈值（freelist ≥ 16 MiB 且占页数 ≥ 25%，`rebuild_if_bloated_with_incremental_auto_vacuum_with_thresholds` 为可测入口）时由后台执行一次 `auto_vacuum = INCREMENTAL` + 全量 `VACUUM` 重建并切换模式，返回 `(before_bytes, after_bytes)` 记 `info!`；内存库跳过。
    - `backup::vacuum_if_bloated` / `vacuum_if_bloated_with_thresholds` / `vacuum` 仍保留为显式 helper 与既有测试入口，但 `initialize_connection_inner` 不再调用它们。回归见 `tauri/src/db/backup.rs` 与 `tauri/tests/sqlite_jsonb.rs` 的增量回收、锁交接、阈值重建与新库模式用例。
- **模型定价 seed 只增不改**：缓存文件、内置资源、远端同步都以 `INSERT OR IGNORE` 补齐缺失行，绝不覆盖用户改过的价格；已有行只在该官方模型尚未做过一次性分档回填（`settings/model_pricing_tier_backfilled`）、`context_tiers = '[]'` 且基础四列仍等于官方默认价时，才用 v2 条目的非空 `context_tiers` 补齐一次分档，绝不覆盖改过基础价的行、自定义分档或用户清空后的分档。缓存文件解析失败只 `warn` 并跳过（不阻断启动）；远端同步成功后用 tmp + rename 写 `model_pricing_v2.json` 缓存。`set_cache_dir` 是 `OnceLock`，只能在启动时设置一次。唯一的价格修正例外是 `repair_known_outdated_pricing`：它只修正内置默认价变更过的行，且要求四列仍精确等于旧默认值，用户手改过的行不受影响；改默认价必须同时维护 `PRICING_REPAIRS`。分档校验统一复用 `proxy_gateway::pricing::normalize_context_tiers` / `parse_context_tiers_json`，禁止在 seed 里另写一套。
- **v2 切换后清理 v1 定价缓存**：`model_pricing_seed::cleanup_legacy_cache_file` 在启动时删除 app data 里遗留的 v1 `model_pricing.json`（只删不迁移，因为旧文件只是官方默认价缓存，事实源是 SQLite `model_pricing` 表与 `model_pricing_v2.json` 缓存）；文件不存在时静默无操作，删除失败只 `warn` 不阻断启动。
- **远端/缓存模型 JSON 禁用 `deny_unknown_fields` 是铁律**：`ModelPricingSeedItem` 等解析结构都不能加 `#[serde(deny_unknown_fields)]`，新字段一律 `#[serde(default)]`（可选输出字段用 `skip_serializing_if` 保持缓存形状整洁）。已发布的老客户端必须能忽略未知字段解析新版本远端 `model_pricing_v2.json`；一旦拒绝未知字段，老客户端同步官方价格会整批失败。回归测试 `seed_pricing_json_ignores_unknown_fields_for_forward_compatibility` 守住这一点。
- **同步 DB 调用不能进 async 热路径**：`with_conn` 闭包持有全局锁，长闭包会卡住整个运行时；async 上下文读设置用 `settings::store::load_settings_from_sqlite_state_async`（内部 `spawn_blocking`），新增同类 helper 照此办理。
- `db_create` 生成 32 位 hex id 并回读一次记录；需要指定 id 时用固定约定（`settings/app`、`*_common_config/common`）或 `coding::db_id::db_new_id`。

## 跨模块依赖

- 被全仓依赖：业务模块通过 `db::helpers` + `db::schema::DbTable` 读写，通过 `db::SqliteDbState`（`lib.rs` re-export）拿连接。
- 对外契约：JSONB 记录形状与 `id`/`created_at`/`updated_at` 注入语义、`DbTable` 枚举与它的作用域语义（新增表必须同时进 `ALL_TABLES`）、`TARGET_SCHEMA_VERSION` 与迁移函数顺序、`AI_TOOLBOX_SQLITE_SCHEMA_TOO_NEW` 与 `AI_TOOLBOX_PRE_MIGRATION_BACKUP_FAILED` 前缀、`StartupRecoveryInfo.kind`（`schema_too_new` / `pre_migration_backup_failed`）。
- 被 `settings/backup` 依赖：用户备份 zip 打包用 `backup_compact_to_path` + `migrations::get_user_version`（恢复前安全回滚点、迁移前快照与会话使用量重建前备份仍用 `backup_to_path`），恢复用「原地 `conn.restore` → 同连接 `run_all` 迁移 → 失败回滚」。
- 新增**表**：`DbTable` + `ALL_TABLES` + 一个新的 `migrate_vN`（建表 + `create_json_index`）；只加普通业务字段不需要迁移。
- 新增一个 **CLI**：只在 `schema::Cli` 里加一行，**不建表、不写迁移**。这是 v33/v34 合并的目的——`cli_provider` / `cli_official_account` / `cli_config` 三张表以 `cli_key` 承载所有 CLI。
- 新增一种 **CLI 专属数据**：在 `schema::CliConfigKind` 加一行，落在 `cli_config`，**不建 CLI 独立表**。v34 起收藏列表、workspace roots 也走这条路径；任何直接写物理表名的原生 SQL 都要同步改成带 `cli_key` / `kind` 谓词的 `cli_config` 查询。
- 新增一种 **Skill / MCP / 远程同步 / 图片 / 网关插件实体**：分别只在 `SkillEntityKind` / `McpEntityKind` / `SyncEntityKind` / `ImageEntityKind` / `PluginEntityKind` 加一行，落在对应的 `*_entity` 表，**不建独立表、不写迁移**。
- 新增一种 relay 实体：在 `schema::RelayKind` 加一行，落在 `relay_entity`。
- **已发布的迁移函数必须逐字冻结**：`migrate_v1..v36` 里的表名是字符串字面量，不是 `DbTable`（那些变体已经不存在了）。改写成新表名会让老库在升级时凭空造出空表、丢掉真实数据。

## 最小验证

- `cd tauri && cargo test --test sqlite_jsonb --jobs 2`：覆盖 JSONB 探针、全表建表、迁移幂等与旧行保留、迁移前快照与备份失败 fail-closed/显式跳过、过新版本拒绝、新库增量 auto_vacuum、helper 语义（时间戳对齐、patch 保留未知字段、事务回滚、update hook）。
- `cd tauri && cargo test --lib db:: --jobs 2`：覆盖增量回收分批/锁交接/阈值重建与迁移前备份保留策略。
- 改 helper 或迁移后至少验证：`user_version` 停在旧值且缺新字段的老库能升到 `TARGET_SCHEMA_VERSION`，已有行数据不变。
- 涉及文件库行为（快照、WAL、过新版本拒绝）的改动必须用真实临时文件跑；`in_memory_for_test` 覆盖不到快照路径。
- 只改文档或纯内存逻辑时，明确说明没有跑真实文件库迁移。

## 何时更新本文件

- 改变 helper 语义（时间戳、并发、事务边界）、迁移契约或安全拷贝入口时，同一任务内写回。
- 如果某条经验对所有模块都成立，还要同步补根 `AGENTS.md`，不要只留在本文件。
