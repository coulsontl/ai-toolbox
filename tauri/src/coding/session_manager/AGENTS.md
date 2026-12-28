# Session Manager 后端模块说明

## 一句话职责

- `session_manager/` 负责四个内置工具会话的列表、详情、路径过滤、重命名、删除、导入和导出。

## Source of Truth

- 会话的真实来源不是数据库，而是各工具运行时目录或导出快照。Grok 使用 `<root>/sessions/<encoded-cwd>/<session-id>/summary.json + chat_history.jsonl` 目录结构。
- **唯一例外是 Codex 的选文件**：`<codex_home>/state_<N>.sqlite` 的 `threads.rollout_path` 被当作「哪个 rollout 文件代表这个 thread」的**选择提示**，用来定夺列表胜者与详情读取对象。它只是提示，不是事实源——DB 不可用（不存在/被 Codex 持有写锁/schema 漂移/`sqlite_home` 指向别处）时必须静默回退到文件系统启发式，不能隐藏磁盘上真实存在的会话；`threads` 之外的列一律不读，标题/摘要/项目目录仍由 rollout 文件解析。
- `source_path` 是会话操作的关键标识；对 OpenCode 这种特殊格式，还要经过专门的同源判断逻辑，不能简单字符串比较。
- dsh 的会话目录会**并存多个格式代际**产物（`session.jsonl` 是 v0，`session.v<N>.jsonl` 是第 N 代，各自可带 `.zstd`），迁移只新增文件不改写旧的，**数值最大的一代才是活跃产物**。发现时必须按目录选最高代，否则会显示旧快照、甚至整会话不可见；命名与代际规则唯一来源是 `crate::coding::dsh::session_artifact`，不要在 session_manager 里另写白名单。删除任一产物等于删除整个会话目录（所有代际一起消失），是正确语义。
- dsh 的 `tool/result` 有两代形态，解析必须同时支持：**V3**（`session.v3` 及更早）是 released wrapper——`message.role == "user"`，`content[]` 里装 `type:"tool-result"` 的包装块，`toolCallId` 与可选 `isError` 在包装块上；**V4**（dsh >= 0.1.7 的当前格式，`SESSION_FORMAT_VERSION = 4`）是 first-class tool-role message——`message.role == "tool"`，`toolCallId` 在 message 上，`content[]` 直接是 `text` / `image` 原生块，`isError` 也在 message 上。错误判定优先 `isError`（V4 message 或 V3 wrapper），只有缺失时才回退到 `data.error`：上游会写出 `isError: true` 但没有 `data.error` 的结果（本地 226 个错误块里 89 个如此），只认 `data.error` 会把错误显示成成功。`image` 块是附件存储里的引用，列表/详情只展示 `[Image: <mediaType>]` 占位。
- dsh 会话列表的可见性对齐上游 Web：header `origin == "subagent"` 的子会话与尚无 `turn/start` 的 blank 会话不进列表（`ui-workspace/src/client/tree.ts` 的 `sessionVisible`）；隐藏只发生在列表扫描，详情读取不受影响。`turn/start` 总是出现在会话开头几个事件内（本机 36 个会话实测最大索引 13，上游 594 个快照实测最大索引 9），因此 `HEAD_LINES = 40` 的窗口足够判定；若将来某个组合把 `turn/start` 推后，需同步评估这个窗口。
- 当前工具的会话上下文路径必须先经 `runtime_location` 决议，再派生 sessions/projects/agents/data_root 等目录。

## 核心设计决策（Why）

- 四个工具共用一套 Session Manager 入口，但上下文解析各不相同，因此通过 `ToolSessionContext` 隔离各自文件布局。
- **会话身份是 `(runtime context, session_id)`，不是 `source_path`。** 多个 runtime 会把一个逻辑会话落成多个产物：Codex 每次 resume 新开一个 `rollout-<ts>-<thread id>.jsonl`（thread id 不变）、Gemini CLI 把一个会话摊在多个 `session-<ts>-<前8位>.jsonl` 上、pi/open-claw/Claude Code 的副本可能同时存在于两个 root 下。列表必须按会话身份收敛成一行（保留活跃时间最大的产物，即这些布局里的活跃产物），否则同一个 id 会以 N 行、N 个不同"最近活跃"出现（issue #357）。收敛只按 `source_path` 去重是错的：它恰恰收敛不了这种情况；`session_dedupe_key` 因此只是删除/导出批次的防线，不是列表语义。
- **Codex 的详情是「血缘」，不是「一个文件」。** `history_mode=paginated` 的 thread 会把前面轮次的记录留在**前缀 rollout** 里、用 `SessionMeta.history_base` 引用而不是复制（Codex 原话：祖先记录留在 `history_base` 后面），所以同一个 thread 的多个 rollout 不是超集关系，新的那个只是后缀。读取与搜索都必须按 `codex_rollout::resolve_lineage` 拿到的段由旧到新拼接，每段只读到子段记录的 `end_byte_offset` 为止、遇到 `session_meta` 就停（跳过祖先元数据）；只读客户端点名的那个文件会显示残缺会话。`legacy` 会话不跟链、仍是单文件读。链路任何一环不可信（缺前缀、cutoff 越界、成环）都退化成单段，绝不合并来路不明的记录。选文件同理走 DB 权威：`thread/revert` 后扫描**原理上**无法判断哪个 rollout 是活的（Codex 的 `thread_rollout_resolver` 明说 "a scan could find an older immutable rollout"），无 DB 时才回退到「活跃度最高、并列取更大 `source_path`」。
- 删除也走同一身份：删掉列表上那一行必须带走该会话的全部产物。
- 删除 Codex 会话前必须查外部引用：若别的 thread 把本次要删的某个 rollout 作为 `history_base`，删除会让对方回放断链，因此**拒绝删除**（对应 Codex 的 `ensure_no_external_references`）。批量删除里这是逐项失败（进 `failed_items`），不是整体失败。Codex 的 `delete_session` 会从 `sessions/` 根递归找出同 id 的全部 rollout 一起删（沿用 dsh"删任一产物 = 删整个会话"、Gemini CLI"同 id 文件一起清"的既有语义），否则删完一行，旧 rollout 会作为同一个会话再次出现。
- **Codex 的"全部产物"包含归档与压缩两种形态。** 归档会把 rollout 移到 `<codex_home>/archived_sessions/`（不再是 `sessions/` 子目录），冷 rollout 会被 Codex 就地把 `<name>.jsonl` 压成 `<name>.jsonl.zst`（`RolloutFileName::parse` 接受可选 `.zst`、`open_rollout_reader` 透明解码、`rollout_contains_prefix` 用 zstd 帧头/解码长度比较 `history_base` 的**明文字节**偏移）。漏掉任一种，删除都会留下能重新长回同一会话的副本，外部引用守卫（`rollout_ids_referenced_by_other_threads`）与残留扫描的"谁还在引用"也会看漏。
- Codex 压缩 rollout 的滚动读取必须走 `open_rollout_reader`：直接 `File::open` 会把压缩字节当文本读，看起来像"文件损坏"而不是"rollout 被压缩了"。解析文件名仍按 `rollout-<ts>-<thread>[_<rollout>].jsonl[.zst]`，id 必须是 UUID（否则 `sessions/` 下的杂项 `.jsonl` 会被当成 rollout）。
- **Codex 会话列表扫描、元数据解析、DB 选文件与快照导出同样必须完整支持 `.jsonl.zst`**：
  - `scan_sessions` 与 `scan_recent_sessions` 必须同时发现 `.jsonl` 与 `.jsonl.zst`（复用 `is_rollout_artifact_file`），并在同一目录下同时存在明文/压缩兄弟文件时做 sibling 去重（明文 `.jsonl` 优先，保留顺序），否则冷压缩后整个列表会在缓存失效后归零。
  - `parse_session` 解析 `.jsonl.zst` 时禁止整文件解压到末尾（单个压缩文件解压后可达几十 MB，全量列表扫描会卡死），必须用 `open_rollout_reader(path, Some(HEAD_BYTE_LIMIT))` 只解前 30 行且受解码字节上限约束；`last_active_at` 取文件 `mtime`（Codex 压缩时保留原 `mtime`），仅在缺失时回退到 head 时间戳。损坏的 `.jsonl.zst`（首读即失败且无有效行）必须跳过，不能靠文件名 UUID 造出空壳会话。
  - `state_<N>.sqlite` 的 `threads.rollout_path` 在文件被就地压成 `.jsonl.zst` 后仍可能记录 `.jsonl`，因此 `codex_rollout::same_rollout_path` 比较前要剥离 `.jsonl.zst` 末尾的 `.zst`。
  - `export_native_snapshot` 遇到 `.jsonl.zst` 时必须解压成明文 UTF-8 并把 `relativeSessionPath` 末尾的 `.zst` 剥成 `.jsonl`，保证 `import_native_snapshot` 往返恢复有效。
- 删除时可选的无项目对话残留清理（`session_manager/codex_scratch.rs`，issue #400）是**辅助结果**：只删 Codex 无项目对话（project-less chat）自动创建的脚手架工作目录与 `config.toml` 里的 `[projects]` 信任项。每个 request 用 `CodexCleanupScope` 声明自己**被授权做什么**：删除弹窗的两个开关是一次性决策（`BOTH`，再由 `CodexCleanupOptions` 收窄），残留弹窗是一行一授权（勾了信任项只删信任项、勾了目录只删目录）——把两者混成一个全局布尔会让"只勾信任项"顺手删掉用户没勾的非空目录。`delete_requests` 只对脚手架形状的路径产生 request（真实项目连"跳过"都不该报，否则删除成功后弹一条关于无关目录的警告）。清理"删掉的个数"只能来自真实发生的动作：`remove_trust_keys` 返回真正被移除的键、已不存在的目录不计入 `removed_workspaces`。必须满足三条：① 目标由服务端按会话自己的 `project_dir` 重新解析，**不接受前端传入的文件路径**（前端只传两个布尔开关）；② 只在主删除成功后执行，且每项在执行时重新核对"是否还被任何 rollout（含归档/压缩）引用"，确认弹窗可能已经过期；③ 清理失败/跳过进 `cleanup.skipped` / `cleanup.failures`，**绝不能**进 `failed_items` 或把已成功的会话删除报成失败。`run_cleanup` 是删除时清理与残留清理共用入口，护栏只写一遍。
- 残留扫描（`scan_codex_scratch_residue`）的"无引用"必须来自完整扫描：`codex_rollout::rollout_cwds` 同时遍历 `sessions/` 与 `archived_sessions/`，只读每条 rollout 的 `session_meta`（有字节与条数上限），**不信任会话列表缓存**。命中上限时返回 `complete=false`，`scan_complete=false` 会让 UI 停用清理：宁可不清理，也不能凭采样结果删掉还在用的目录。"读不到"必须一律算 `complete=false`：目录 `read_dir` 失败、rollout 的 head **打不开或解不出**（zlib/zstd 损坏）都算未知，唯独"读得通但没有 `session_meta`"才算无害（没有 cwd 可隐藏）。根目录缺失要再分一层：**局部盘/本机路径**缺失就是真没有 rollout，而 `\\wsl.localhost\<distro>` 下的缺失可能是发行版没起来——因此对 WSL 路径额外探测发行版根（`rollout_root_state`），否则死掉的 WSL root 会被读成"没有引用"，把用户还在用的工作目录全判为残留。扫描命令本身是 `spawn_blocking` + 超时（`file_io::run_blocking_fs_operation`），避免挂死的 WSL root 让弹窗永远转圈（删除时清理与删除同处一个 blocking 调用，暴露面与删除本身一致）；**删除确认弹窗要等的 `preview_codex_session_cleanup` 同样必须有超时且更短**（`CODEX_CLEANUP_PREVIEW_TIMEOUT`），它在每次 Codex 删除的关键路径上，超时只会让弹窗少两个勾选项，而没有超时会让弹窗根本不出现（连删除一起卡住）。
- dsh 的 `select_generations`（按会话目录取最高代）与共享层按 id 收敛是两层互补：前者解决"一个目录多代"，后者解决"一个 id 多文件"，不要用其中一层去替代另一层。
- 读会话详情、删除、导出等重 I/O 操作统一放进 `spawn_blocking`，避免堵塞 Tauri async runtime。
- 导出使用统一 schema `ai-toolbox.session-export.v2`，同时保留 normalized messages 和 native snapshot，兼顾跨工具一致性与原生往返恢复。
- 会话详情页和导出里的消息展示统一消费 normalized `SessionMessage.blocks`。各工具 parser 负责把 raw runtime shape 转成 text/thinking/tool_call/tool_result 等 block；前端不应再按 Claude/Codex/Gemini/OpenCode 的原始 JSON 结构分叉展示。
- 会话详情右侧导航统一依赖 normalized `SessionMessage.id` 派生 DOM target。各工具 parser 读取详情时必须保证每条消息都有 id；运行时原始数据没有 id 时使用共享 helper 补 provider-scoped fallback id，不要让前端按工具类型或数组渲染位置分别猜定位规则。

## 关键流程

```mermaid
sequenceDiagram
  participant UI as Shared Session Panel
  participant Cmd as session_manager::mod
  participant Runtime as runtime_location
  participant Tool as tool-specific session module

  UI->>Cmd: list/detail/export/import/rename/delete
  Cmd->>Runtime: resolve tool runtime context
  Cmd->>Tool: execute tool-specific file or snapshot logic
  Cmd-->>UI: normalized session result
```

## 易错点与历史坑（Gotchas）

- 不要假设所有工具的会话根目录都是同一种布局。Codex 是 `sessions/`，Claude Code 是 `projects/`，OpenClaw 是配置目录旁的 `agents/`，OpenCode 还涉及 data/state/sqlite。
- 不要把"一个会话 = 一个文件"当成前提。`scan_sessions`/`scan_recent_sessions` 逐文件产出 `SessionMeta`，所以只要某个 runtime 一个 id 落多个文件，不收敛就会直接变成多行；判断重复时看 `session_id`，不要看文件路径或时间（时间本来就各不相同，那正是各产物的活跃时间）。
- `HistoryPosition.thread_id` 这个字段名是误导的：它装的是**前缀文件的 rollout id**，不是 thread id（Codex 自己的注释就说 "Treat its value as a `rollout_id`"）。对普通 rollout，thread id 与 rollout id 相同；`thread/revert` 之后的文件名形如 `rollout-<ts>-<threadId>_<rolloutId>.jsonl`——用**下划线**连接两个 id，不是第二个连字符。解析 rollout 文件名必须按这个语法，别用「取最后一个 uuid」之类的近似规则。
- Codex 的 DB 路径必须按 `state_<N>.sqlite` **族**匹配并取最大 N（当前是 `state_5.sqlite`），写死版本号会在 Codex 升库后静默失效。`config.toml` 的 `sqlite_home` / `CODEX_SQLITE_HOME` 优先于 codex home 本身，和 Codex 自己的 `SqliteConfig` 一致。
- 读 Codex DB 用短 busy timeout（500ms）**单次尝试**，不要套 `codex/history_sync.rs` 那套 40×250ms 重试：那是给用户主动发起的同步用的，会话列表每次刷新都会走，阻塞 10s 不可接受，而且我们本来就有文件系统回退，快速失败才是对的。
- 收敛时必须把"id 为空"的会话单独放行，不能把它们当成同一个身份合并；否则会把一批没有 id 的会话折叠成一行。
- 同一个 id 出现在不同 runtime context（local vs WSL/SSH）下不能合并，那是两个真实存在的会话；收敛 key 必须带上 context，而不是只带 id。
- 对 OpenCode，会话来源判断和导入导出依赖显式运行时环境与官方导出格式，不能套用其它工具的 JSONL 逻辑。
- OpenCode 会话读哪一代由「迁移到 V2」开关决定，不由库里有没有 `session_v2` 表决定。开关状态是当前配置路径旁是否存在 `openvode_v1.<ext>`（`open_code::v2_migration::is_active`）。开启后列表、详情、正文搜索、重命名和删除只碰 `session_v2` / `session_message`，并且只列出 `parent_id IS NULL` 的顶层会话；关闭后仍只读 V1 的 `session` / `message` / `part` 和 JSON storage。升级库两套表并存，不能因为表存在就自动切到 V2，也不能在一种模式下改另一套表。Gateway 用量采集拿不到配置路径，只能按数据库文件自身的 `session_v2` 表判定活跃库，这是刻意的另一条口径（见 `proxy_gateway/AGENTS.md`）；不要把其中一侧改成对方的规则。
- 新版 OpenClaw 的活会话在每 agent 的 `<agents_root>/<agent>/agent/openclaw-agent.sqlite`（`session_windows` / `session_nodes` / `transcript_events` / `session_transcript_active_events`），旧 JSONL 仅作兼容：同 agent 内 SQLite 的 `session_id` 命中时跳过同 id JSONL，跨 agent 同 id 各自保留；`.jsonl.deleted.*` 产物不参与扫描。SQLite 只读打开（`SQLITE_OPEN_READ_ONLY | SQLITE_OPEN_NO_MUTEX` + 短 busy timeout），读取失败只跳过该库、不能拖垮同 agent 的 JSONL。详情按 `session_transcript_active_events.active_position` 走 active transcript（隐藏回退/孤立分支），表不存在或该会话无行时回退 `seq` 顺序；`transcript_events` 的 `event_json` 与 `event_zstd` 二选一，解压上限 32MB，两者皆空表示冷归档——首个归档行插入一条 `system` block 提示（说明内容已归档、需在 OpenClaw 内查看），绝不尝试读取冷归档文件。`source_path` 采用 `openclaw-sqlite:<db_path>:<session_id>`，按最后一个 `:` 切分以兼容 Windows 盘符。SQLite 会话禁止在 AI Toolbox 内删除或原生导出（返回引导到 OpenClaw 内操作的明确错误），JSONL 会话的删除/导出/`sessions.json` 清理行为保持不变。标题优先级：OpenClaw label/displayName（`sessions.json` 的 `displayName` 参与 JSONL）> 首条用户消息 > cwd 目录名，并剥离 gateway 注入的 `[message_id: ...]` 元数据噪声。
- OpenCode 会话导入/导出跟随同一个 V2 开关：V2 模式跑 `opencode session export|import --standalone`，并把 1.x 载荷升级成 2.x transfer schema（`info` 补 `cost`/`tokens`/`location`，消息从 `{info, parts}` 改成 `type` + `content`，`open_code.rs` 的 `upgrade_legacy_opencode_export`）；V1 模式仍是 `opencode export|import` 加原始载荷。2.x 传输**不要**复用共享后台服务：`--standalone` 起私有 server，既不和用户正在交互的 daemon 抢固定端口（该端口是全局默认值），也让隔离环境能跑回归。CLI 拒绝载荷时错误串附带“切换 V2 开关”的提示，因为声明与 CLI 代际不一致是这里最常见的失败原因。
- OpenCode CLI 版本可能在 official export 的 `info` 中自动补默认 `cost` / `tokens` 字段；往返测试应只归一化这类 CLI 默认补字段，不要把真实消息、路径或用户内容差异吞掉。
- 对 OpenCode 删除，不要为了确认 `source_path` 再先全量扫描会话缓存。`source_path` 自身就能解析出 `session_id` 并直接执行删除；预扫描只会把单删/批删放大成整库遍历。
- 对 OpenCode 删除，直删语义仍要保持幂等。若底层 SQLite/JSON 已不存在，应视为成功收敛，而不是把重复删除、并发删除或陈旧列表操作升级成 `Session not found`。
- 对 Gemini CLI，当前主格式是 `tmp/<project>/chats/session-*.jsonl` conversation record stream，不是单个 JSON 对象；旧版 `session-*.json` 仍要兼容。标题提取要优先使用 summary 或首条真实用户消息，并识别旧包装 prompt 里的 `[User Request]`，避免把 `[Assistant Rules - You MUST follow these instructions]` 当作会话标题。
- 对 Gemini CLI 删除，不能只删主 session 文件。必须同步清理同项目 temp 下的 `logs/session-<id>.jsonl`、`tool-outputs/session-<id>/`、`<id>/` session-scoped 目录，以及 `chats/<parentSessionId>/` subagent 目录和其 artifacts；但 artifacts 清理是 best-effort，主 session 文件删除不能被 artifact 权限、锁文件或残留目录阻断。
- Claude Code / Gemini CLI 的 SubAgent 文件会被主会话列表排除，但详情页需要通过父会话显式发现并进入子会话详情。不要放宽 `get_tool_session_detail` 让前端任意传文件路径直读；应先由 parent `source_path` 发现合法子会话，再用专用 subagent detail API 读取，保持 source_path 操作边界清晰。
- 对 Gemini CLI resume 命令，全局扫描会跨项目列出会话；如果能解析 `.project_root` 或 `projects.json`，命令必须体现需要在项目目录下执行，例如 `cd <projectRoot> && gemini --resume <id>`。
- 对 Antigravity，枚举要求同时存在 `conversations/<uuid>.db`（它是 `agy --conversation` 的恢复载体；缺 db 即使有 transcript 也不列出）与 `brain/<uuid>/.system_generated/logs/` 下可读的 transcript 镜像（跳过 `agy` 未发起真实对话时创建的 393KB 空壳 `.db`，否则列表会出现大量裸 UUID 且点详情报错）。父子 agent 关联的官方事实源是根目录 `conversation_summaries.db` 的 `conversation_summaries` 表（`parent_conversation_id`、`nesting_depth`、`agent_name`、`title`）：主会话列表按该表（并在库不可读时回退用“不在 `history.jsonl` + 无 `USER_EXPLICIT` + 有 `sender=` 系统消息”）排除子 agent；父会话详情通过 `list_subagent_sessions` 合并 `conversation_summaries.db` 与父 transcript 的 `invoke_subagent` 调用（提取 `Role`/`TypeName`）挂载子 agent 列表，子 agent 详情会把父 agent 下发的 `SYSTEM_MESSAGE` 指令解析为可读消息。详情读更大的 transcript 镜像（`transcript_full.jsonl` / `transcript.jsonl` 都可能在 checkpoint 截断）；transcript 会被 compact 整文件重写，不能假设 append-only，坏行跳过、按 `step_index` 排序。`source=USER_EXPLICIT/MODEL` 映射 user/assistant，其余 source 在主会话中跳过；`PLANNER_RESPONSE` 中的 `tool_calls` 不自带 `id`/`result`，后续紧跟的 `source=MODEL, type=GENERIC` 记录即按顺序对应的工具执行输出，需生成含 `step_index` 的唯一 `tool_id` 并将 `GENERIC` 配对为 `tool_result` 块（避免工具卡在 `pending` 且输出散落成普通气泡）；user 文本要剥 `<USER_REQUEST>` 包裹和 `<ADDITIONAL_METADATA>` / `<USER_SETTINGS_CHANGE>` 机器元数据。resume 命令是 `agy --conversation <uuid>`，目录前缀取自 `history.jsonl` 的 `workspace`。原生导出/导入不支持（db 是无公开 schema 的 protobuf trajectory），与 Hermes/Dsh 同组；删除父会话时同时级联清理其派生子 agent 及自身的 db（含 wal/shm）与 `brain/<uuid>/`，幂等。
- 对 Antigravity **App**，不要复用上面的 CLI `antigravity` 工具：它只读 `~/.gemini/antigravity-cli`。App 使用独立只读工具 `antigravity_app`（`antigravity_app.rs`），DB 固定 `~/.gemini/antigravity/conversation_summaries.db`：列表过滤 `source <> 'CORTEX_TRAJECTORY_SOURCE_CLI'`；详情读 FTS 影子表 `conversations_fts_content`（运行时 rusqlite 未启用 FTS5，不能查 `conversations_fts` 虚拟表），按 `c8`/`c9` 的 `[[step, byte_offset], ...]` 切 `c13`/`c14` 正文。**`c8`/`c9` 真实存储是 BLOB，读取前必须 `CAST(... AS TEXT)`**，否则 `row.get::<String>` 会失败并静默退化成整段正文（真机 41 条变 3 条）。App 只有本地 context（无 WSL），`source_path` 为 `antigravity_app:<conversation_id>`；删除/导入/导出/重命名一律不支持，删除必须返回错误而不是假成功。
- 对所有可 resume 的 CLI，复制命令只有在能从工具自己的会话元数据解析出真实项目目录时，才加目录前缀。Codex 用 `cwd`，Claude Code 用 JSONL `cwd` 或 index `projectPath`，OpenCode 用 `directory`，Gemini CLI 用 `.project_root` 或 `projects.json`；不要用 sessions/projects/tmp/cache 这类运行时存储目录冒充项目目录。
- Grok 的项目目录取自 `summary.json.info.cwd`，resume 使用 `grok --resume <session-id>`；Session Manager 不读取 `session_search.sqlite` 作为事实源，也不把整个 `sessions/` 放进普通 WSL/SSH/备份映射。
- Grok native snapshot 必须递归保留完整 session 目录；UTF-8 文件直接存文本，非 UTF-8 文件使用带显式 `base64` encoding 的 payload，不能静默跳过 plan/rewind/signals/feedback/subagents 等伴随状态或二进制文件。
- 所有 native snapshot 里出现的相对路径字段（`path`、`relativeDir`、`relativeSessionPath` 等）必须统一为正斜杠。Windows 下 `WalkDir` / `strip_prefix` + `to_string_lossy` 产出反斜杠，导出时必须 `replace('\\', "/")`（参考 `session_manager/utils.rs` 的 `strip_path_prefix`），否则导出的快照在跨平台导入、以及 Windows 本机按正斜杠路径断言的回归测试里都会 miss。
- Grok native snapshot 属于可从外部选择的导入数据。除拒绝绝对路径、`..`、盘符和空段外，写入前还必须拒绝 sessions root 或目标相对路径中的现有 symlink component，避免合法相对路径经链接逃逸 runtime root。
- Grok 0.2.93 的 `grok sessions` 没有 export 子命令，但根命令存在 `grok export <SESSION_ID> [OUTPUT]`。官方 Markdown 必须走该根命令；`grok import` 仍不是 native snapshot restore。导出格式明确区分共享 `ai-toolbox.session-export.v2`、官方 Markdown 和独立 `ai-toolbox.grok-native-snapshot.v1`，不要只查 `grok sessions --help` 后误判官方能力。
- Grok 官方 Markdown 导出和 CLI 删除必须跟随会话来源执行：本机会话调用本机 Grok，WSL 会话进入对应 distro 并使用 Linux `GROK_HOME`；导出到 Windows 路径时还要转换成 WSL 可访问路径，不能把 UNC runtime root 直接交给本机 CLI。
- resume 命令的目录前缀必须区分路径格式：Windows drive/UNC 路径用 Windows shell 兼容的 `pushd "<path>" && ...`，macOS/Linux 路径用 `cd <quoted-path> && ...`。不要把 Windows 路径塞进 POSIX 单引号命令，也不要用普通 `cd` 处理 Windows 跨盘符或 UNC 路径。
- 导出/导入格式校验是强约束；改 schema、version、tool alias 时必须同步兼容检查。
- 新增或调整工具消息类型时，优先扩展 normalized block 中间层和工具名归一化逻辑。不要只在某个工具 parser 里拼接 `content` 字符串，否则搜索、详情渲染、导出和后续跨 CLI 复用会再次漂移。
- 批量删除不能只在前端循环调单删就算完成。后端需要返回 partial success 结果，明确区分 `deleted_count` 和逐条失败项，避免多文件删除时“删了一部分但整体只报一个错”。
- 列表搜索如果用户输入完整 `session_id`，共享层必须先做精确 ID 短路并直接返回匹配项，不能继续扫描其它会话正文；否则粘贴 session id 定位也会被放大全库全文扫描成本。
- 普通会话列表首屏可以使用最近候选 quick load 优先返回少量结果，但后台补全、搜索、目录筛选、强制刷新、删除/导入后的刷新必须保留完整扫描语义并返回完整列表，不能让 quick path 变成新的事实源。
- 所有 CLI 的首屏 recent quick path 都应复用共享的最近文件早停扫描，按工具自己的文件布局过滤候选，拿够候选后立即停止；不要在某个 CLI 里重新写“先全量递归收集所有候选，再排序截断”的实现。
- 会话列表缓存采用 stale-while-refresh 语义：过期完整缓存仍可用于 `cache-first` 立即展示，并通过 `cache_state=stale` 提醒前端后台刷新；只有主动刷新、删除、导入等真实变更才应显式失效或重建缓存。
- `cache-first` 首屏不能为了补齐未缓存的远端/WSL context 去做 recent 扫描；应先返回已有完整缓存或本地轻量 recent，并用 `partial/meta_complete=false` 触发后台完整刷新。
- 会话管理没有后端分页语义。`page/page_size/has_more` 字段只为旧契约兼容保留；新 UI 不应依赖它们实现“加载更多”。`load_mode=full` 和 `load_mode=refresh` 必须返回完整过滤结果，完成后 `has_more=false`，前端一次性替换列表。
- `load_mode=cache-first` 只服务首屏快速展示：优先返回已有完整缓存；没有缓存时只允许轻量 recent 候选，且远端/WSL 未缓存 context 只能标记 partial，不能阻塞首屏去扫描它们。
- `load_mode=full` 是后台完整补全和搜索事实源：必须扫描所有被 source mode 接受的 context，更新完整缓存，并返回完整列表。不要把 full 重新改成“扫描完整但只返回第一页”，这会让前端误以为还有分页。
- `load_mode=refresh` 是主动重建完整列表：用于手动刷新、删除、导入后的收敛，必须绕过旧缓存重建完整缓存；除非调用方明确要静默刷新，否则 UI 语义上它是用户可感知的完整刷新。
- 完整缓存保存的是 metadata 完整列表，不是分页页缓存。`cache-first` 可以先读 fresh/stale 完整缓存，也可以在缺缓存时退到本地 quick recent；`full/refresh` 才负责扫描所有 local/WSL context 并重建完整缓存。不要把 quick recent、前端首屏 10 条或旧 `page_size` 当成缓存事实源。
- 搜索分两层：先用已加载/缓存的 metadata 字段加速，包括 `session_id`、标题、摘要、项目目录、`source_path`、runtime source/distro；只有 `full/refresh/auto` 深搜时才允许扫描消息正文。`cache-first` 搜索不能为了正文搜索放大全库 I/O。
- 搜索完整 `session_id` 必须优先精确匹配并短路正文扫描；这是粘贴会话 ID 定位的高频路径，不能被“全文搜索更完整”的想法破坏。
- 搜索等待语义由返回字段表达：metadata 不完整时 `partial/meta_complete=false` 让前端后台补齐完整列表；正文未搜索完成时 `message_search_complete=false` 让前端只提示搜索仍在继续。后端不要用 `has_more=true` 暗示继续翻页，也不要让正文深搜阻塞 `cache-first` 首屏。
- 时间过滤（`time_range` 参数，issue #372）是 metadata 纯过滤：预设 `all/today/7d/30d/older_30d` 由 `SessionTimeRange` 解析，在 collapse + 排序之后、派生 `available_paths` 之前按 `session_activity_ts`（`last_active_at ?? created_at`）应用，保证目录下拉与当前视图一致。口径是"最近活跃"，不是创建时间。
- `last_30d` 与 `older_30d` 共用同一个 cutoff（一个下界、一个上界），两视图互补切分完整列表；今天按后端本地时区零点（`local_day_start_ms`）。
- 两个时间字段都缺失（ts<=0）的会话在选了具体时间档时一律排除（无法证明在范围内），只在 `all` 视图可见；不要把它们归入"更早"。
- Auto 模式的 quick 首屏守卫包含 `time_range == All`：选了时间档后 auto 等价 full collect。`cache-first` + 时间档仍可用：fresh 完整缓存直接返回过滤后完整列表，未命中则 quick recent 过滤后 `partial=true` 由前端后台 `full` 补全，最终列表一定是全量过滤结果。

## 插件 Agent 会话（`agent:<id>`）

- 共享命令在 `SessionTool::parse` **之前**识别动态 tool 名 `agent:<id>`（保留大小写）。通过 `AppHandle::try_state::<PluginManagerState>()` 找到插件 agent，只有声明了 `sessions` 的才委托给 `plugins::agent_sessions`；其余 `agent:*` 仍按未知静态工具报错。
- `list_tool_sessions` / `list_tool_session_paths` / `get_tool_session_detail` / `list_tool_session_subagents` 走只读委托：列表调用插件 `listSessions`（或 `searchSessions`，缺失时回退 list + 宿主元数据匹配）并映射 `provider_id = agent:<id>`；详情调用 `loadSessionMessages`，消息缺失 id 时统一走 `assign_missing_message_ids`；子代理列表恒为空。列表语义仍是“一次性完整替换”：`page=1`、`has_more=false`、`meta_complete=true`，时间档与路径过滤在宿主侧应用。
- `delete_tool_session(s)` / `export_tool_session(s)` / `import_tool_session` / `rename_tool_session` 在 `sessions.readOnly == true`（默认）时直接返回 `Agent CLI sessions are read-only`；`readOnly == false` 时当前也没有写原语，返回明确的不支持错误。子代理详情恒报错（列表为空，UI 不会进入）。
- 安全边界完全在 `plugins::agent_sessions` 与 `sandbox::call_session_function`：插件拿不到任意文件/网络，只在声明的 roots 上执行单条 SELECT（只读连接 + `query_only`）和受限目录读写；BLOB 优先 UTF-8 解码。这里**不要**再把 `source_path` 直接交给本模块的静态工具解析器，也不要为插件单独写一套前端 IPC。

## 跨模块依赖

- 依赖 `runtime_location` 决议四个工具当前运行时根。
- Pi sessionDir 与 OpenCode data root 的解析同时由 Gateway 本地用量采集复用，必须继续共用 XDG_DATA_HOME / WSL 用户路径规则；不要在采集器里另写一套路径推断，也不要因为扫描用量而修改会话原始 SQLite。
- 依赖 `web/features/coding/shared/sessionManager/` 作为唯一前端入口。
- 反向依赖 `plugins::agent_sessions` 处理动态 `agent:<id>`；插件 manifest 的 `sessions.roots` 由 `plugins::agent_rt` 解析并校验。
- 与四个工具模块的会话子实现强耦合。

## 典型变更场景（按需）

- 新增某工具会话字段或格式支持时：
  同时检查 list/detail/export/import/rename/delete 全链路，而不是只改列表。
- 改 OpenCode 会话逻辑时：
  同时检查 official export、raw snapshot、runtime env 和 source_path 归一化。

## 最小验证

- 至少验证：某个工具的 list/detail/export/import/rename/delete 至少一条往返路径。
- 改导出格式时，至少验证 schema/version/tool alias 校验没有破坏旧导入。
- 改 Codex 删除或残留清理时，跑 `cargo test --lib coding::session_manager`，并核对用户路径：删除一个无项目对话会话时，工作目录 + 信任项 + 归档/压缩副本一起消失；同批次真实项目目录与其信任项原封不动；被其它会话（含已归档会话）引用的目录只跳过、不删除；config.toml 解析失败时删除仍成功，失败只出现在 `cleanup.failures`。
- 有 WSL 发行版时，改这条链路还要跑真实共享上的 smoke：`CODEX_SMOKE_WSL_HOME='\\wsl.localhost\<distro>\<codex home>' cargo test --lib -- --ignored codex_scratch_wsl_smoke`（夹具布局与"本测试消费该 home"的说明见测试的文档注释，跑完即被清空，需重建才能重跑）。单测用的是 Windows 路径或合成 UNC 字符串，只有真共享能暴露 9p 与 UNC 拼写带来的问题：重复的发行版前缀、比不上的信任键、解析不到的 `archived_sessions` 兄弟目录。无发行版时至少跑 `codex_rollout::tests::a_dead_wsl_distro_makes_the_scan_incomplete`（不需要发行版即可验证死 root 会 fail-closed）。
- 本机同理，两层可选（都不写用户的真实 home，除 fixture 那一半）：`CODEX_SMOKE_LOCAL_HOME='%USERPROFILE%\.codex'` 只**读**真实 home，断言扫描完整、真实非脚手架信任项（每个受信项目都在里面）不会被当成残留、真实 rollout cwd 与真实（规范化+小写）信任键能配上；`CODEX_SMOKE_LOCAL_FIXTURE=<夹具>` 会在夹具上真删（夹具布局见 `local_clean_smoke` 文档注释，**只能指向夹具**，常用真实残留的拷贝来彩排）。两条一起跑：`cargo test --lib -- --ignored codex_scratch_local_smoke`。注意 Local 来源**总会**把平台 Documents 根当锚点，所以在夹具 home 上扫描会把开发者本机的真实残留也列出来（对它们自己的 home 而言确实无引用）——夹具断言因此只筛自己的前缀，且夹具书写路径不要指向真实目录。
