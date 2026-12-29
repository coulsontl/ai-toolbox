# Skills 模块架构文档

## 零、迁移期高优先级补充规则

- Skills 的唯一源目录始终是中央仓库 `central_repo_path`。Claude/Codex/OpenCode/OpenClaw 或任何自定义工具当前运行时的 skills 目录都只是目标目录，不是同步源。
- 中央仓库路径只有一个权威配置入口：`skill_entity(kind=settings):skills.central_repo_path`；缺失或为空时 fallback 到 `app_data_dir/skills`。`skill_entity(kind=preferences)` 只保存 UI/工具偏好，绝不能读取、默认生成或写入 `central_repo_path`，避免 `~/.skills` 等脏偏好重新成为第二事实源。
- `central_repo_path` 持久化必须优先使用可迁移路径：用户目录下保存为 `~/...`，配置目录/AppData 下保存为 `%APPDATA%/...`；读取时再解析到当前系统目录。不要把 `C:\Users\...`、`/Users/...`、`/home/...` 这类用户目录绝对路径作为新写入值，否则跨端备份恢复会指向旧机器用户路径。
- 兼容旧 `central_repo_path` 绝对路径时不能把任意 `/home/<name>/...`、`/Users/<name>/...`、`C:\Users\<name>\...` 都改写到当前 HOME。真实存在的绝对路径要尊重原路径；只有明确的旧用户私有 Skills 路径（如 `.agents/skills`）才可按当前用户目录迁移解析。
- `skill_entity(kind=settings)` 和 `custom_tool` 必须直接读写 SQLite JSONB。新增或修改这两类入口时不能绕过共享 store，否则会造成恢复、备份后的数据分叉。
- `skills_sync_to_tool` 的语义始终是“中央仓库 -> 工具运行时 skills 目录”。后端必须先用 `skill_id` 读取 DB 中的 skill 记录，再通过 `resolve_central_repo_path` / `resolve_skill_central_path` 解析真实 source 与 name；前端传入的 `sourcePath/name` 只能作为兼容参数，不能作为事实源。如果工具当前配置落在 WSL，该目标目录可能解析成 `\\\\wsl.localhost\\...` UNC 路径，但源目录仍不变。
- `management_enabled=false` 是后端必须维护的同步 invariant，不只是前端展示状态。任何会写工具目录的入口（`skills_sync_to_tool`、tray toggle、全量 resync、Inventory apply）都必须先确认 Skill 已启用；禁用 Skill 的唯一恢复路径是先 enable，再走明确的工具恢复/同步流程。
- 禁用、取消同步、Inventory apply 禁用或默认禁用本地缺失项时，数据库里的 disabled/unsynced desired state 是主状态；工具目标目录清理只能 best-effort 记录 warning，不能因为旧 target 删除失败而阻止 DB 收敛。相反，Inventory apply 如果要新增工具同步，必须在替换 group registry 或更新 skill metadata 前完成源目录、工具安装和目标路径 overlap 预检。
- 任何会写工具目录的同步入口，在创建、覆盖或删除目标路径前，必须先校验中央仓库 source 是可解析目录（`metadata` 跟随 symlink 后仍是目录）。broken/self symlink 或非目录 source 必须返回错误，不能把 DB/UI 关联写成 ok 却留下 runtime target broken。
- 同步入口还必须在创建、覆盖或删除目标路径前，按解析 symlink 后的真实路径拒绝 `source == target`、target 位于 source 内、或 source 位于 target 内。尤其要防止工具 skills 父目录本身被 symlink 到中央仓库时，`~/.tool/skills/{name}` 实际解析成 `central_repo/{name}`，这会把中央源删掉或写成 self symlink。
- 中央仓库路径迁移复制也必须执行同等源/目标重叠校验。不要允许把新中央目录选到旧仓库或某个 Skill 目录内部后递归复制，否则会产生 `foo/foo/...` 这类无限嵌套或半成品目录。
- `skills_get_managed_skills` 会对中央仓库 source 做只读诊断，并通过 DTO `source_health/source_error` 暴露给前端。缺失、非目录、broken/self symlink 只标记为 warning 让用户手动恢复或重装，不自动删除、恢复或重同步，也不写回 `skill_entity(kind=skill)`。
- WSL skills 同步和 SSH skills 同步都不是复用普通 file mappings；它们是独立链路，但源端仍然是中央仓库。
- WSL/SSH 工具目标维护统一走 `remote_target`：强制复制策略与本机共用 `builtin_tool_forces_skill_copy`，其他工具仍用链接。复制副本的 `.ai-toolbox-skill-source` 标记记录远端中央源路径；只有匹配标记的副本或受管链接可更新/删除，用户真实目录和外部链接必须保留并警告。先准备同级临时副本再替换，复制失败保留旧目标；更新、取消同步、禁用及孤立清理必须走同一归属判断。
- 本机工具目标清理统一走 `path_executor::remove_skill_target_checked`：删除前必须先验证归属——symlink/junction 必须解析到中央仓库内该 skill；copy 目录必须带有匹配该源的 `.ai-toolbox-skill-source` 标记或内容哈希与中央仓库一致；外部链接与用户自建的同名目录（内容不同）一律保留并 `log::warn!`，绝不误删。`sync_skill_to_target` / `sync_dir_*_with_overwrite(overwrite=true)` 属于用户显式确认覆盖的写入路径，不走清理归属检查；中央 source 不存在时保留历史清理语义（允许删除已记录目标）。
- Git 来源更新在 `clone_to_cache_in_dir` 内先做轻量 `git ls-remote` 探测（`git_fetcher::probe_remote_head`，必须经 `git_cmd()` 以保留 `CREATE_NO_WINDOW` 与 Windows `core.longpaths=true`）：远端分支 tip 与缓存 HEAD（通常是 skill 行记录的 `source_revision`）一致时直接复用缓存并跳过 `git fetch`，探测失败再回退常规 clone/fetch。单条更新、一键更新全部与定时自动更新都走 `update_managed_skill_from_source` → `clone_to_cache`，共用此优化；本仓没有独立“检查更新/更新选中”命令与 UI，不要为此新增冗余入口。
- 对已经 `is_wsl_direct` 的内置工具，处理 WSL skills 同步时要优先判断“目标目录是否已直接在 WSL 内”，而不是只看当前 Windows 侧是否存在 UNC 显示路径。

## 零之一、内置技能（builtin）

- `builtin.rs` 负责跟随应用发布的 `ai-toolbox` Skill：源文件在 `tauri/resources/builtin_skills/ai-toolbox/`，通过 `include_str!` 编译期嵌入，不依赖用户磁盘上的模板。
- 事实源仍是中央仓库：`id = "builtin:ai-toolbox"`、`source_type = "builtin"`、`source_ref = "ai-toolbox"`、`source_revision = CARGO_PKG_VERSION`、`central_path = "ai-toolbox"`。文件始终写到 `<central_repo>/ai-toolbox/`。
- **内置行 ID 必须原样读写**：`db_extract_id`/`db_clean_id` 会剥掉第一个 `:` 之前的内容，把 `builtin:ai-toolbox` 变成 `ai-toolbox`，导致后续 upsert 写到另一行。`adapter::from_db_skill` 对 `source_type = "builtin"` 保留原始 `id`；新增任何按 ID 读写 Skill 的路径时不要套用通用清洗。
- `ensure_builtin_skills` 是幂等入口：启动接线与 `skills_get_managed_skills` 首次查询都会调用。首次创建时默认同步到 Universal（`shared_agents`，`~/.agents/skills`）；若目标已有外部同名目录则只记 warning，DB 保持未同步。
- 版本升级/文件被改动/文件缺失时自动覆盖中央仓库文件，但**只重同步 `enabled_tools` 里已有的工具**。绝不能把用户手动取消的 `shared_agents` 或任何工具重新勾回来。
- 内置技能不可删除、不可编辑元数据、不可禁用、不可被安装覆盖；Inventory 导入必须跳过内置项，本地清单缺失时也不能删除或禁用它。工具同步（含 Universal）保持完全可交互，这是用户取消安装的唯一路径。
- `skills_get_skill_documents` 允许预览 `references/plugins.md`，因此内置 Skill 的嵌套参考文档能在详情抽屉中显示。

## 一、模块概述

Skills 模块提供 AI 编程工具技能的统一管理功能。用户可以从本地文件夹或 Git 仓库安装技能，并同步到多个 AI 编程工具（Claude Code、Cursor、Codex、OpenCode 等）。模块还支持技能发现、导入现有技能、系统托盘快捷菜单等功能。

## 二、文件结构

### Rust 后端 (tauri/src/coding/skills/)

| 文件 | 职责 |
|------|------|
| mod.rs | 模块导出 |
| types.rs | 核心数据结构和 DTO 定义 |
| adapter.rs | 数据库记录与 Rust 结构体的转换 |
| skill_store.rs | Skills 主数据增删改查操作；已切到 SQLite JSONB |
| commands.rs | Tauri 命令（前端 API 接口） |
| installer.rs | 技能安装逻辑（本地/Git） |
| auto_discover.rs | 自动发现与分发：扫描来源解析、60s 轮询、纳管、只分发新 Skill、内容变化重同步 |
| sync_engine.rs | 文件同步引擎（符号链接/接合点/复制） |
| tool_adapters.rs | 工具检测和路径解析 |
| onboarding.rs | 技能发现（扫描已安装工具） |
| central_repo.rs | 中央仓库管理 |
| git_fetcher.rs | Git 克隆/拉取操作 |
| builtin.rs | 跟随应用发布的内置 `ai-toolbox` Skill：内嵌文件、首次安装、版本升级与只读保护 |
| cache_cleanup.rs | Git 缓存清理 |
| content_hash.rs | 目录内容哈希计算 |
| tray_support.rs | 系统托盘菜单集成 |

### 前端 (web/features/coding/skills/)

| 目录/文件 | 职责 |
|----------|------|
| services/skillsApi.ts | Tauri invoke 封装 |
| stores/skillsStore.ts | Zustand 状态管理 |
| hooks/useSkills.ts | 技能数据 Hook |
| hooks/useSkillActions.ts | 操作处理 Hook |
| hooks/useToolStatus.ts | 工具检测 Hook |
| components/SkillsModal.tsx | 主模态框 |
| components/SkillsList.tsx | 技能列表（支持拖拽排序） |
| components/modals/ | 子模态框（添加、导入、设置等） |
| utils/errorHandlers.ts | 错误解析和对话框 |
| utils/syncHelpers.ts | 同步操作辅助函数 |

## 三、数据库表结构

当前持久化路径必须直接读写 SQLite JSONB，不要双写。

### 3.1 skill_entity(kind=skill)（技能主表）

| 字段 | 类型 | 说明 |
|------|------|------|
| id | string | UUID，主键 |
| name | string | 技能名称 |
| source_type | string | 来源类型：local / git / import |
| source_ref | string? | 来源引用（本地路径或 Git URL） |
| source_revision | string? | Git 版本号 |
| central_path | string | 中央仓库中的绝对路径 |
| content_hash | string? | 内容哈希（用于变更检测） |
| created_at | i64 | 创建时间戳（毫秒） |
| updated_at | i64 | 更新时间戳（毫秒） |
| last_sync_at | i64? | 最后同步时间戳 |
| status | string | 状态：ok / error |
| sort_index | i32 | 排序索引（拖拽排序用） |
| user_group | string? | 旧版/兼容分组名称字段；新逻辑以 `group_id` 为准，写入时同步回填名称便于兼容读取 |
| group_id | string? | 指向 `skill_entity(kind=group)` 的稳定内部分组 ID；重命名 group 不迁移 skill，只更新 group 记录本身 |
| user_note | string? | AI Toolbox 内部自定义备注，不写入 SKILL.md，不参与内容哈希 |
| tags | array | 用户管理的 string 标签数组；AI Toolbox 内部元数据，adapter 缺省为空数组，不写入 SKILL.md、不参与内容哈希、不触发工具同步 |
| management_enabled | bool | AI Toolbox 管理启用状态；不是 `status` 健康状态，false 表示 UX 禁用并从当前工具取消同步 |
| disabled_previous_tools | array | 禁用前记录的工具绑定 key；重新启用时用于默认恢复勾选 |
| enabled_tools | array | 已启用的工具列表，如 ["claude_code", "codex"] |
| sync_details | object? | 每个工具的同步详情（嵌入式 JSON） |

**sync_details 嵌入字段：**

| 字段 | 类型 | 说明 |
|------|------|------|
| target_path | string | 工具目录中的目标路径 |
| mode | string | 同步模式：symlink / junction / copy |
| status | string | 同步状态：ok / error |
| synced_at | i64? | 同步时间戳 |
| error_message | string? | 错误信息 |

### 3.2 skill_entity(kind=preferences)（偏好设置，单例）

| 字段 | 类型 | 说明 |
|------|------|------|
| id | string | 固定为 "default" |
| preferred_tools | array? | 首选工具列表 |
| limit_add_more_to_preferred_tools | bool | 是否限制 Skill 卡片“添加更多”菜单仅显示首选工具（默认 false） |
| default_view_mode | string | 进入 Skills 页面时的默认 UI 视图：`flat` / `grouped`，非法或缺失时回退 `flat` |
| group_mode | string | 分组视图的默认分组方式：`auto` / `custom` / `source`，非法或缺失时回退 `auto`；`auto` 表示没有任何自定义分组时按来源分组，否则按自定义分组 |
| git_cache_cleanup_days | i32 | Git 缓存清理天数，默认 30 |
| git_cache_ttl_secs | i32 | Git 缓存 TTL 秒数，默认 60 |
| known_tool_versions | object? | 已知工具版本信息 |
| installed_tools | array? | 已检测到的已安装工具 |
| show_skills_in_tray | bool | 是否在托盘菜单显示技能 |
| updated_at | i64 | 更新时间戳 |

### 3.3 skill_entity(kind=repo)（Git 仓库源）

| 字段 | 类型 | 说明 |
|------|------|------|
| id | string | 格式：owner/name |
| owner | string | 仓库所有者 |
| name | string | 仓库名称 |
| branch | string | 分支，默认 main |
| enabled | bool | 是否启用 |
| created_at | i64 | 创建时间戳 |

### 3.4 custom_tool 表（自定义工具）

| 字段 | 类型 | 说明 |
|------|------|------|
| id/key | string | 唯一标识符（字母数字下划线） |
| display_name | string | 显示名称 |
| relative_skills_dir | string | Skills 目录相对路径（相对于 HOME） |
| relative_detect_dir | string | 检测目录相对路径（用于判断是否安装） |
| created_at | i64 | 创建时间戳 |

### 3.5 skill_entity(kind=group)（Skill 手动分组）

`skill_entity(kind=group)` 是 first-class 分组 registry，用于保存手动分组本身的元数据。它不是工具同步 Profile，也不改变中央仓库目录结构或任何工具目标路径。

| 字段 | 类型 | 说明 |
|------|------|------|
| id | string | UUID，稳定内部主键；Inventory JSON 不暴露该字段 |
| name | string | 分组名称；应用内唯一，Inventory JSON 通过该名称引用分组 |
| note | string? | 分组备注，用于记录分组用途 |
| sort_index | i32 | 分组排序 |
| created_at | i64 | 创建时间戳 |
| updated_at | i64 | 更新时间戳 |

旧数据迁移：读取列表或分组时会将非空 `skill.user_group` 自动迁移为 `skill_entity(kind=group)` 记录，并把对应 skill 写入稳定 `group_id`。迁移后业务归属以 `group_id` 为准，`user_group` 只作为兼容展示/旧数据回填字段。

## 四、详细流程说明

### 4.1 技能发现流程

技能发现用于扫描用户已安装的 AI 工具，找出已存在的技能并提供导入选项。

**触发时机：** 打开 ImportModal 时调用 `skills_get_onboarding_plan`

**处理流程：**

1. **获取中央仓库路径**
   - 读取 `skill_entity(kind=settings):skills.central_repo_path`
   - 缺失或为空时 fallback 到应用数据目录/skills（如 Windows: `%APPDATA%/com.ai-toolbox/skills`）
   - 不读取 `skill_entity(kind=preferences).central_repo_path`；该字段即使存在也只视为历史脏数据

2. **获取已管理的目标路径**
   - 查询所有 skill 记录的 sync_details
   - 提取每个工具的 target_path 构建排除列表

3. **遍历所有工具适配器**
   - 包括内置工具 + 用户自定义工具
   - 检查每个工具的 relative_detect_dir 是否存在（判断是否安装）

4. **扫描已安装工具的 skills 目录**
   - 读取 relative_skills_dir 下的所有子目录
   - 跳过特殊目录（如 Codex 的 .system）
   - 检测是否为符号链接/接合点，记录 link_target

5. **扫描额外第三方 skills 目录（EXTRA_SKILL_SOURCES）**
   - 当前包含 CC Switch：`key = "cc_switch"`，`~/.cc-switch/skills`
   - 目录存在则按与工具 skills 目录相同规则扫描；无独立「从 CCS 导入」按钮
   - CC Switch 来源的目录会按目录名（大小写不敏感）匹配 CCS DB `skills` 表的 `directory` 列，读取 `enabled_*` 6 列（claude/codex/gemini/grokbuild/opencode/hermes → AI Toolbox 的 `claude_code`/`codex`/`gemini_cli`/`grok`/`opencode`/`hermes`）填充 `DetectedSkill.source_enabled_tools` 并透传到 `OnboardingVariant`；缺列或 NULL 按未标记处理，兼容 CCS 老库 schema。磁盘目录仍是发现事实源，DB 只做标记注解；无磁盘目录的 DB 元数据行不导入
   - 不读 CCS `skill_repos` 表（仅 Git 书签）

6. **扫描 Claude Code 插件 skills/**
   - 合成 tool key `plugin::{plugin_id}`，`force_copy: true`

6.1 **扫描 Antigravity 插件 skills/**
   - 通过 `tools::antigravity_plugins::get_installed_plugins(state, true)` 发现插件（含 Windows 跨端只读扫描的 WSL 根）
   - 仅扫描含 `skills/` 子目录的插件
   - 本机/Direct 合成 tool key `antigravity_plugin::{plugin_id}`、显示名 `Antigravity Plugin: {display_name}`
   - WSL 根合成 tool key `antigravity_plugin::wsl::{distro}::{plugin_id}`、显示名 `Antigravity Plugin (WSL {distro}): {display_name}`
   - 与 Claude 插件一致走 `scan_runtime_tool_dir` + `filter_detected`，`force_copy: true`

7. **过滤已管理的技能**
   - 排除 link_target 指向中央仓库的技能
   - 排除已在 sync_details 中记录的目标路径
   - 排除已管理 skill 名称（覆盖插件等路径不匹配场景）

8. **计算内容哈希**
   - 对每个发现的技能目录计算 SHA256 哈希
   - 用于检测不同工具中同名技能是否内容一致

9. **按技能名称分组**
   - 同名技能归为一组
   - 比较组内各变体的 fingerprint
   - 如果存在不同哈希值，标记 has_conflict = true
   - 记录每个变体的 conflicting_tools 列表

10. **返回 OnboardingPlan**
   - total_tools_scanned: 扫描的工具数量
   - total_skills_found: 发现的技能总数
   - groups: 分组后的技能列表

### 4.2 本地安装流程

从本地文件夹安装技能到中央仓库。

**入口函数：** `install_local_skill`

**处理流程：**

1. **验证源路径**
   - 检查路径是否存在
   - 如果不存在，返回错误

2. **确定技能名称**
   - 默认名称：检查源目录下是否有 SKILL.md，解析 YAML frontmatter 中的 name 字段（`install_local_skill` 直接回退源目录名），没有或解析失败则使用目录名
   - 支持可选 `customName`（`resolve_install_skill_name` + `validate_custom_skill_name`）：非空时校验合法性（非空、≤128 字符、非 `.`/`..`、不以 `.` 开头或结尾、不含路径/通配/控制字符）并覆盖默认名称，实现同名 Skill 起别名共存

3. **准备中央仓库**
   - 解析 central_repo_path（支持 ~ 展开）
   - 确保目录存在，不存在则创建

4. **检查目标是否已存在**
   - 目标路径：central_repo_path/{name}
   - 同时检查磁盘 `central_path.exists()` 与数据库 `skill_store::get_skill_by_name_ci(state, &name)`（大小写不敏感查重，避免 Linux 上产生 `Foo`/`foo` 重名）
   - 如果任一命中且 overwrite=false，返回 `SKILL_EXISTS|{name}` 错误
   - 如果任一命中且 overwrite=true，删除现有目录并复用已有 DB 记录元数据（`id`/`user_group`/`group_id`/`user_note`/`tags`/`management_enabled`/`disabled_previous_tools`）

5. **复制技能内容与名称对齐**
   - 调用 copy_skill_dir 复制目录
   - 跳过 .git 目录
   - 解析顶层符号链接，复制实际内容
   - 处理 Windows Git 的文本符号链接
   - 调用 `sync_skill_md_name_to_record`：若副本内 `SKILL.md` 存在且解析出的 frontmatter `name:` 与最终 `name` 不同，无损改写为 `name`（保证中央仓库扫描、自动发现与各工具识别一致）

6. **计算内容哈希**
   - 在 `sync_skill_md_name_to_record` 之后遍历目录所有文件
   - 计算整体 SHA256 哈希

7. **创建数据库记录**
   - 生成新的 UUID 作为 skill_id
   - 获取当前最大 sort_index + 1
   - 写入 `skill_entity(kind=skill)`

8. **返回 InstallResult**
   - skill_id: 新技能 ID
   - name: 技能名称
   - central_path: 中央仓库路径
   - content_hash: 内容哈希

### 4.3 Git 安装流程

从 Git 仓库安装技能。

**入口函数：** `install_git_skill`

**处理流程：**

1. **初始化代理设置**
   - 从应用设置读取代理配置
   - 设置 git_fetcher 的代理

2. **解析 Git URL**
   - 支持多种格式：
     - 完整 URL: `https://github.com/owner/repo`
     - 带分支: `https://github.com/owner/repo/tree/main`
     - 带子路径: `https://github.com/owner/repo/tree/main/path/to/skill`
     - 简写: `owner/repo`
   - 提取：clone_url、branch、subpath

3. **克隆或更新缓存**
   - 计算缓存 Key: SHA256(clone_url + branch)
   - 缓存目录: ~/.cache/ai-toolbox/skills-git-cache/{key}
   - 检查缓存是否存在且未过期（TTL 检查）
   - 如果需要更新，执行 git clone 或 git pull
   - 记录 HEAD revision

4. **确定复制源**
   - 如果 URL 包含 subpath，使用 repo_dir/subpath
   - 否则扫描仓库查找 SKILL.md：
     - 先检查根目录
     - 递归扫描子目录（跳过 .git）
     - 如果找到多个，返回 `MULTI_SKILLS|` 错误
     - 如果找到一个，使用该目录
     - 如果没找到，使用仓库根目录

5. **确定技能名称**
   - 从 copy_src 目录的 SKILL.md 读取 name
   - 如果没有，从仓库 URL 提取仓库名

6. **复制到中央仓库**
   - 同本地安装流程步骤 3-6

7. **构建完整 source_ref**
   - 如果使用子目录，构建 tree URL
   - 格式：`https://github.com/owner/repo/tree/branch/subpath`
   - 用于后续更新时定位正确目录

8. **创建数据库记录**
   - source_type = "git"
   - source_ref = 完整 URL（含分支和子路径）
   - source_revision = Git HEAD revision

9. **返回 InstallResult**

### 4.4 多技能仓库处理流程

当仓库包含多个技能时的处理流程。

**触发条件：** `install_git_skill` 发现多个 SKILL.md

**处理流程：**

1. **后端返回错误**
   - 返回 `MULTI_SKILLS|` 前缀错误

2. **前端捕获错误**
   - 调用 `skills_list_git_skills` 获取候选列表
   - 弹出 GitPickModal 让用户选择

3. **用户选择后安装**
   - 调用 `skills_install_git_selection`
   - 传入 repoUrl、subpath、branch
   - 后端直接使用指定 subpath 安装

4. **批量选择处理**
   - 用户可多选
   - 循环调用 install_git_selection
   - 遇到 SKILL_EXISTS 错误时提供覆盖选项
   - 支持"全部覆盖"选项

### 4.5 Git 缓存机制

Git 仓库的本地缓存策略。

**缓存位置：** `~/.cache/ai-toolbox/skills-git-cache/`

**缓存结构：**
```
skills-git-cache/
├── {sha256_hash_1}/           # 仓库缓存目录
│   ├── .git/                  # Git 元数据
│   ├── .skills-cache.json     # 缓存元信息
│   └── ...                    # 仓库内容
└── {sha256_hash_2}/
    └── ...
```

**缓存 Key 计算：**
- 输入：clone_url + "\n" + branch
- 算法：SHA256
- 结果：64 字符十六进制字符串

**缓存元信息 (.skills-cache.json)：**
| 字段 | 说明 |
|------|------|
| last_fetched_ms | 上次拉取时间戳（毫秒） |
| head | 当前 HEAD commit hash |

**TTL 检查逻辑：**
1. 检查 .git 目录是否存在
2. 读取 .skills-cache.json
3. 计算时间差：now - last_fetched_ms
4. 如果小于 git_cache_ttl_secs × 1000，使用缓存
5. 否则执行 git pull 更新

**更新快速跳过：** 更新链路传入 `known_revision = Some(record.source_revision)` 时，TTL 过期后、`git fetch` 前先用 `git_fetcher::probe_remote_head`（`git ls-remote`）探测远端分支 tip；与缓存 HEAD 一致时直接复用缓存并刷新 `.skills-cache.json` 的 `last_fetched_ms`，不执行 fetch；远端有新提交才走 `clone_or_pull`；探测失败回退常规拉取，不因探测失败中断更新。

**缓存清理：**
- 定时任务：根据 git_cache_cleanup_days 清理过期缓存
- 手动清理：调用 `skills_clear_git_cache` 立即清空
- 损坏恢复：如果 clone/pull 失败，删除缓存目录后重试；`git_fetcher` 在 clone 失败时会自行清理半成品 dest 目录（避免下次误走 fetch/checkout 分支报 untracked overwritten），`clone_to_cache` 的失败清理保留作为 fetch/reset 路径的兜底

**Windows 长路径约束：**
- 所有 skills 的 git 调用必须经 `git_cmd()` 统一构造；Windows 上它注入 `-c core.longpaths=true`，否则 MAX_PATH 260 会让 playwright 这类含超长路径文件的仓库在 clone/checkout 阶段报 `Filename too long`
- 不要在 skills 模块内新增绕开 `git_cmd()` 的直接 git spawn

**并发控制：**
- 使用 `OnceLock<Mutex<()>>` 全局锁
- 防止多个请求同时操作同一缓存目录

**控制台窗口隐藏：**
- git_fetcher 所有 git 子进程（`git_cmd()` 与 `git_bin_works()`）必须保留 `apply_create_no_window`（`crate::coding::cli_resolver`）。
- Tauri 是 GUI 子系统进程；Windows 上 spawn git 若缺 `CREATE_NO_WINDOW`，每条命令都会闪一个控制台窗口，且手动更新、一键更新、定时自动更新三条链路全部触发（issue #362），与是否 emit UI 进度事件无关。

### 4.6 技能更新流程

从源重新拉取技能内容并更新。

**入口函数：** `update_managed_skill_from_source`

**处理流程：**

1. **获取技能记录**
   - 根据 skill_id 查询 `skill_entity(kind=skill)`
   - 获取 source_type、source_ref、central_path

2. **验证中央仓库路径**
   - 确认 central_path 存在
   - 获取父目录用于临时目录

3. **创建临时目录**
   - 目录名：`{SKILL_UPDATE_STAGING_PREFIX}{uuid}`（前缀 `.skills-update-`）
   - 用 `StagingDirGuard` RAII 托管：任何提前 `?` 返回、哈希一致提前返回或失败都会在 Drop 时调用 `remove_dir_all_with_retry` 清理 staging 目录（最多 3 次退避重试，间隔 100ms / 200ms / 400ms，`NotFound` 视为成功）；仅在 `rename` 成功时 `disarm`，rename 失败走 fallback copy 成功后显式 `drop` 清理
   - 用于构建新内容，避免更新失败导致数据丢失

4. **根据 source_type 拉取内容**

   **Git 类型：**
   - 解析 source_ref URL
   - 调用 clone_to_cache 更新缓存（传入记录在 skill 行的 `source_revision`，远端 commit 未变时经 `git ls-remote` 探测后直接复用缓存，跳过 fetch）
   - 记录新的 revision
   - 复制到临时目录

   **Local 类型：**
   - 读取 source_ref 路径
   - 验证源路径仍然存在
   - 复制到临时目录

5. **替换中央仓库内容**
   - 删除原 central_path 目录
   - 尝试 rename 临时目录到 central_path；成功时调用 `staging_guard.disarm()` 转移所有权给正式目录
   - 如果 rename 失败（跨分区），使用 copy + delete，完成后 `drop(staging_guard)` 清理残留临时目录（删除失败仅 `log::warn!`）

6. **计算新的内容哈希**
   - 对更新后的目录计算哈希
   - 用于检测内容是否真正变化

7. **更新数据库记录**
   - 更新 content_hash
   - 更新 source_revision（Git 类型）
   - 更新 updated_at 时间戳

8. **重新同步目标（共享 `resync_targets_after_update`）**
   - 抽取共享 helper `resync_targets_after_update(state, skill_id, record, central_path, now, only_errored)`，返回 `(updated_targets, targets: Vec<UpdateTargetResultDto>)`。
   - 遍历 `skill_store::get_skill_targets` 的每个目标：
     - `only_errored=true`（仅用于中央内容未变分支）：`status != "error"` 的健康目标直接按库记录生成 DTO（不改盘、不改库、不写入 `updated_targets`）；仅 retry `status="error"` 目标。
     - 未知工具 → `status="skipped"`，`error=Some("unknown tool")`（不改库）。
     - 内置工具未安装 → `status="skipped"`，`error=Some("tool is not installed")`（不改库）。
     - 解析工具 skills 路径失败 → `status="skipped"`，`error=Some(<原因>)`。
     - 目标路径变化（`target_path_changed`）→ `sync_skill_to_target` 后 best-effort `remove_skill_target_checked` 清理旧路径（清理失败只 `log::warn`）。
     - `force_copy`（`mode=="copy"` / `builtin_tool_forces_skill_copy` / 自定义工具 `force_copy`）→ `sync_copy_target_path` 重新复制。
     - `status=="error"` → 重试 `sync_skill_to_target`。
     - 其它健康 symlink / junction / overlap-skip 目标 → 不动磁盘，报 `status="ok"` 并保留原 `mode` / `target_path` / `synced_at`。
     - 单目标失败不中断后续目标：写回 `sync_details` 的 `status="error"`（保留原 `target_path` / `mode` / 旧 `synced_at`，`error_message=Some(err)`），结果 `targets` 记录 `status="error"`，继续处理其余目标。
     - 成功写回 `sync_details` 的 `status="ok"` / `synced_at=Some(now)` / `error_message=None`，tool 加入 `updated_targets`（去重）并在 `targets` 记录 `status="ok"`。
   - `management_enabled=false` 时只刷新中央仓库内容，`targets` 与 `updated_targets` 均为空。
   - 内容哈希一致（未 swap）时 `content_changed=false`：刷新 DB 行后，禁用则返回空 `targets`；启用则调用 helper 且 `only_errored=true`（健康目标不动，仅重试此前失败目标）。内容变化完成 swap 后 `content_changed=true`：禁用返回空 `targets`；启用调用 helper 且 `only_errored=false`。

9. **返回 UpdateResult**
   - skill_id: 技能 ID
   - name: 技能名称
   - content_hash: 新哈希
   - source_revision: 新版本号（所有分支统一为 `new_revision.or(record.source_revision)`）
   - updated_targets: 本次实际写盘的工具列表
   - content_changed: 中央仓库内容是否真正变化
   - targets: `Vec<UpdateTargetResultDto>`（`tool` / `mode` / `status` / `target_path` / `synced_at` / `error`；`status` 为 `ok` / `error` / `skipped`）
   - 对应 `UpdateResultDto` 字段一致；`SkillTargetDto` 新增可选 `error_message`（`skip_serializing_if = "Option::is_none"`）。

### 4.6.1 一键更新全部与定时自动更新

单 skill 更新链路拆成三层（含 `source_type=="central"` 与 `builtin` 分支）：

- `update_managed_skill_detailed(app, state, skill_id) -> Result<UpdateResultDto, String>`：真正的更新实现。仅源拉取/中央替换等源侧失败返回 `Err`；目标局部失败作为 `Ok(UpdateResultDto)` 中的 `targets[].status="error"` 返回。`central` 来源刷新哈希得到 `content_changed`，逐个写入 `skill.enabled_tools`：`TOOL_NOT_INSTALLED|...` 记为 `skipped`（不写 `sync_details`），其它失败写 `sync_details` `status="error"` 并继续；`management_enabled=false` 直接返回空 `targets`。`builtin` 来源调用 `ensure_builtin_skills_detailed`：返回准确的 `content_changed`（`files_were_stale`）、`updated_targets` 与 `targets`；内嵌文件过期时全量重同步 enabled 工具；文件未变但任一 enabled 目标 `status=="error"` 时只重试 error 目标，健康目标按既有 `sync_details` 填入 `targets` 不重复写盘；成功/失败写回 `sync_details`（`TOOL_NOT_INSTALLED|...` 仅在 `targets` 中报 `status="skipped"`，不改写 `sync_details`；真实错误记 `status="error"` 并保留旧 target 字段），不吞错、不盲目把 `updated_targets` 设为整个 `enabled_tools`；首次安装 `shared_agents` 直接调用 `sync_skill_to_tool_record(..., overwrite=false, ...)`，遇到外部同名目录直接返回 `Err` 且不写 `sync_details`/`enabled_tools`。
- `update_managed_skill_and_notify(app, state, skill_id)`：调用 detailed，只要得到 `Ok`（即使存在失败目标）就 emit `skills-changed`（WSL/SSH 同步消费），然后返回结果；控制面 `POST /v1/skills/:id/update` 走这条路径。
- `update_managed_skill_internal(app, state, skill_id)`：调用 detailed；若 `targets` 中存在 `status=="error"` 则返回 `Err(format_skill_sync_failure_message(&result))`（消息包含 Skill 名、`content_hash`、失败数量和每个 `tool: error`），保持一键更新与自动发现对单 skill 失败的既有契约。`format_skill_sync_failure_message` 为 `pub(crate)`，控制面 500 `skill_sync_failed` 复用它。
- `skills_update_managed` Tauri 命令：调用 `update_managed_skill_and_notify`，随后若存在 error 目标仍返回 `Err`（保持桌面端既有契约）。

**一键更新全部：** `skills_update_all` / 内部共享 `update_all_skills_internal(app, state, emit_progress)`。

- 遍历 `skill_store::get_managed_skills` 全部记录（含 `management_enabled=false`；禁用项 enabled_tools 为空，更新只刷新中央仓库内容、不重同步工具，安全）。
- 逐个调用 `update_managed_skill_internal`，**顺序串行**执行（复用 git_fetcher 全局锁的串行语义，避免并发拉取同一 repo 缓存）。
- 单个 skill 因目标失败（`status=="error"`）返回 `Err` 时按失败记入 `errors`，不中断其余；结束后 emit 一次 `skills-changed` 供 WSL/SSH 后续链路消费。失败目标已写回 `sync_details`，下次更新（即使内容未变）会自动重试并在成功后恢复 `status="ok"`。
- 返回 `UpdateAllResultDto { total, updated, errors }`。
- **进度事件：** 手动触发（`skills_update_all` 命令）传 `emit_progress=true`，循环开始前及每个 skill 更新前 emit `skills-update-progress`（payload `SkillsUpdateProgress { current, total, skill_id, name, message }`），前端监听该事件在独立进度弹窗里展示「正在更新：xxx (3/10)」+ 进度条。定时任务传 `false`，不 emit，保持静默。

**定时自动更新（cron）：** 新模块 `auto_update.rs`，`auto_update::start(app)` 在 lib.rs setup 中与 `auth_refresh::start` 一同启动，用 `AtomicBool` 保证单进程只启动一次。

- 配置存于 `skill_entity(kind=preferences)`：`auto_update_enabled` / `auto_update_schedule`（5 字段 cron `分 时 日 月 周`，默认 `"0 3 * * *"`）。`auto_update::start` 每 tick 读 `skill_store::get_skill_preferences` 判断。
- **Source of Truth：** 统一以 cron 表达式作为唯一调度事实。前端"每天定点 HH:MM"只是把时间转成 `"mm hh * * *"` 的便捷入口，不是第二套存储；预览与执行共用 `cron_utils::parse_cron` / `next_n_occurrences`（`croner`，`find_next_occurrence(&Local::now(), false)` 本地时区计算）。
- 调度：启动约 60s 后若 enabled 先跑一次 startup pass（`last_run = now`）；之后每 60s tick 一次，`cron.find_next_occurrence(&last_run, false) <= now` 时执行 `update_all_skills_internal` 并更新 `last_run = now`。
- 复用同一个 `update_all_skills_internal`（定时调用传 `emit_progress=false`，不发进度事件）；**定时场景只 `log::debug`，静默失败，不弹 UI 打扰用户**。非法 schedule 仅 debug 跳过（保存命令已用 `parse_cron` 校验，属兜底）。配置变更在下一 tick（≤60s）生效，无需重启。
- **Gotcha：** `skills_set_auto_update` 保存前必须校验 cron 可解析，避免 enabled 状态下持久化坏表达式；`skills_preview_auto_update_schedule` 的 count 钳制 1..=100（默认 10）。

**更新替换前保护（installer::update_managed_skill_from_source）：** staging 构建完成后先调用 `sync_skill_md_name_to_record(&staging_dir, &record.name)` 将 `SKILL.md` frontmatter `name:` 对齐为当前 `record.name`（确保起过别名的 Skill 更新后仍保留别名，且上游无变更时不因原始 `name:` 不同而破坏哈希一致性），再与现有 central 目录做内容哈希比对，哈希一致直接跳过 swap：不重写目录、不重同步工具（`updated_targets` 为空），但仍然 `upsert_skill` 刷新 DB 行的 `updated_at`、把新拉的 git `source_revision` 落库、并归一 `status="ok"`，使该路径与其余三个刷新入口统一为「成功即改时间、失败不写库」；`central_path` 顺手 `to_relative_central_path` 归一。避免定时任务每次 tick 无谓重写目录、也避免"源内容未变"仍覆盖 mtime。哈希不一致需要替换时，先把旧 central 内容复制到 `{app_data}/skills-backup/{skill_id}-{ts}`（每 skill 保留最新 5 份）再删除重建；用户经 symlink 工具目录直接改写的 central 内容因此可恢复，备份失败只 warn 不阻断更新。

**`.skills-update-*` 清理机制：** 正常更新由 `StagingDirGuard` 在未 disarm 时 Drop 调用 `remove_dir_all_with_retry` 清理，失败只 `log::warn!`。进程内活跃的 `StagingDirGuard` 会将目录名登记到活跃集合，启动一次性清扫会跳过活跃集合中的目录，避免与启动初期手动触发的更新竞态。历史遗留目录由启动时的一次性清扫处理：`lib.rs` 在启动延迟 5 秒后、进入每小时 Git cache 清理 `loop` **之前** 解析中央仓库路径并 `spawn_blocking` 调用 `installer::cleanup_stale_update_staging_dirs`。该函数只扫描中央仓库的直接子项，仅删除文件名以 `SKILL_UPDATE_STAGING_PREFIX`（`.skills-update-`）开头且 `symlink_metadata(&path).file_type().is_dir()` 为真实目录的项，绝不跟随 symlink；成功计数并在删除数 > 0 时 `info!`，路径解析或任务失败只 `warn!`，不影响后续 Git cache 清理。**该清理只在启动时执行一次，不要放进每小时循环。** 用户备份打包 `skills/` 时也会剪枝顶层 `.skills-update-*` 目录（见 settings/backup）。

### 4.6.2 自动发现与分发（issue #446）

`auto_discover.rs` 每 60s 扫描「扫描来源」，把 DB 里还没有的 Skill 纳管，并**只把本次新纳管的**分发到目标工具。

**来源身份**：偏好里存 id 而不是绝对路径，跨机器恢复、工具运行时根改动后重新解析：

| id | 含义 |
|----|------|
| `central` | 中央仓库（`central_repo_path`），永远启用、不可取消 |
| `tool:<key>` | 工具运行时 skills 目录（内置 + 自定义工具，跟着 WSL/自定义根走） |
| `extra:<key>` | 第三方 store，当前只有 `cc_switch`（与 `onboarding::EXTRA_SKILL_SOURCES` 保持同步） |
| `plugin:<id>` | Claude Code 插件的 `skills/` |
| `antigravity_plugin:<id>` | Antigravity 插件的 `skills/`；WSL 插件为 `antigravity_plugin:wsl:<distro>:<plugin_id>` |
| `custom:<归一化路径>` | 用户添加的目录，存 `~/...` 形式 |

- `auto_discover::list_sources` 调 `antigravity_plugins::get_installed_plugins(..., false)`（`allow_wsl_probe=false`），避免后台 60s 轮询唤醒已停止的 WSL VM；只把存在 `skills/` 目录的插件作为有效来源（`kind="plugin"`, `exists=true`），纯 MCP 插件不列入设置页。

**纳管语义分裂是刻意的**：`central` 原地纳管（`source_type="central"`，不复制）；其余全部复制进中央仓库（`source_type="local"`、`source_ref=原目录`），因此删除来源目录不破坏已纳管内容，后续仍能从原目录拉更新。

**关键不变量**：

- 只分发本轮新纳管的 Skill。绝不能「每轮把所有 Skill 补齐到目标工具」——那会撤销用户手动取消的工具绑定（回归测试 `existing_tool_bindings_are_not_resurrected`）。
- **指纹必须按「来源 + 名称」记，且只由真正拥有该 Skill 的来源判定**（`source_owns_skill`）：同名的 Skill 会同时出现在自己的目录、中央仓库副本和每个链接它的工具目录里。中央仓库只拥有 `source_type="central"` 的记录，否则复制进来的 Skill 下一轮就会被判定「内容变了」而无限重同步（`copied_skills_are_not_owned_by_the_central_source`）。
- 目标工具未配置时只分发到 `shared_agents`（Universal，`~/.agents/skills`），**不是「全部已安装工具」**：后台 pass 不许写进用户没指过的 CLI（`unconfigured_targets_default_to_the_universal_directory_only`）。
- 从 `tool:X` 来的 Skill 不参与分发到 `X`（那边是用户自己的目录，必然 `TARGET_EXISTS`）。
- 分发一律 `overwrite=false`：工具目录里的同名外来目录永不自动覆盖，失败只记日志（`foreign_same_named_tool_directory_is_never_overwritten`）。
- 同名冲突（两个目录 frontmatter 同名）整组跳过，不猜。
- `management_enabled=false` 的 Skill 不复活、不刷新、不分发。
- 不自动删除记录、中央仓库内容或任何工具目录。

**内容变化**：每轮对每个已发现 Skill 计算廉价指纹（最新 mtime + 条目数），与存于 `skill_entity(kind=settings).auto_sync_fingerprints` 的上次值比较；变化时调用 `update_managed_skill_internal` 走现有更新链路（哈希一致会跳过替换；只重拷 copy 型目标，symlink/junction 自动跟随）。

**并发**：`PASS_RUNNING` 只由后台调度器持有，用于跳过重叠的 tick；用户触发的「立即扫描」直接跑（app 的单写者 DB 锁已串行化）。

### 4.7 工具同步流程

将技能同步到指定工具。

**入口函数：** `skills_sync_to_tool`

**先记住这个约束：**
- Skills 的源目录始终来自中央仓库 `central_repo_path`。
- Claude/Codex/OpenCode/OpenClaw 的运行时 skills 目录只是同步目标，不是源。
- 当这些工具的配置目录改成 WSL 路径时，目标目录可能会被解析成 `\\\\wsl.localhost\\...`，但同步源仍然是中央仓库。

**处理流程：**

1. **获取工具适配器**
    - 先查找内置工具
    - 再查找自定义工具
    - 未找到返回错误

2. **获取 Skill 事实源**
   - 只用 `skill_id` 查询 `skill_entity(kind=skill)` 得到 `name/central_path/management_enabled`
   - 用 `resolve_central_repo_path` + `resolve_skill_central_path` 得到真实中央仓库 source
   - 不信任前端 payload 里的 `sourcePath/name`；这些字段只为旧前端/旧调用方保持 API 兼容

3. **检查工具安装状态**
    - 自定义工具跳过检查
    - 内置工具检查 relative_detect_dir 是否存在
    - 未安装返回 `TOOL_NOT_INSTALLED|{key}|{path}` 错误

4. **解析目标路径**
    - 获取工具的 relative_skills_dir
    - 拼接 HOME 目录得到绝对路径
    - 目标：tool_skills_dir/{skill_name}

5. **检查目标是否存在**
    - 如果存在且 overwrite=false，返回 `TARGET_EXISTS|{path}` 错误
    - 如果存在且 overwrite=true，删除后继续

6. **选择同步模式并执行**

   **强制复制工具（Cursor / Antigravity CLI / Antigravity Global）：**
   - 强制使用 copy 模式
   - 调用 sync_dir_copy_with_overwrite

   **其他工具（混合模式）：**
   - 首先尝试 symlink
     - Unix: `std::os::unix::fs::symlink`
     - Windows: `std::os::windows::fs::symlink_dir`
   - 如果失败（权限不足），Windows 上尝试 junction
     - 使用 junction crate
   - 如果仍失败，回退到 copy
     - 递归复制目录内容
     - 跳过 .git 目录

7. **记录同步结果**
    - 更新 `skill_entity(kind=skill)` 的 sync_details
    - 添加工具到 enabled_tools 数组
    - 设置同步时间戳

8. **返回 SyncResult**
   - mode_used: 实际使用的同步模式
   - target_path: 目标路径

**和配置路径联动的特殊点：**
- `runtime_location::get_tool_skills_path_async` 会根据模块当前配置目录，动态解析 Claude/Codex/OpenCode/OpenClaw 的 skills 目标目录。
- 如果模块配置目录是 WSL UNC 路径，目标目录也会变成对应的 WSL UNC 路径。
- 各模块保存配置时会先记录 `previous_skills_path`，再在保存后调用 `resync_all_skills_if_tool_path_changed`。这一步的目的不是改中央仓库，而是把所有已管理 skill 重新同步到新的工具目标目录，并清理旧目标记录。

### 4.8 取消同步流程

从工具中移除技能。

**入口函数：** `skills_unsync_from_tool`

**处理流程：**

1. **检查工具安装状态**
   - 如果工具未安装，直接返回成功

2. **获取同步目标信息**
   - 从 sync_details 中读取该工具的记录
   - 如果不存在，直接返回成功

3. **删除目标路径**
   - 经 `remove_skill_target_checked` 先做归属校验：只删除指向中央仓库该 skill 的链接或内容/标记匹配的受管副本；外部链接、用户自建同名目录保留并 `log::warn!`
   - 根据 mode 选择删除方式：
     - symlink: 使用 remove_file（Unix）或 remove_dir（Windows junction）
     - junction: 使用 remove_dir
     - copy: 使用 remove_dir_all
   - 处理路径不存在的情况（静默成功）

4. **更新数据库**
    - 从 sync_details 中移除该工具记录
    - 从 enabled_tools 数组中移除该工具

### 4.9 Skill 管理禁用/恢复流程

`management_enabled` 是 AI Toolbox 内部管理状态，不能复用 `status`。`status` 仍表示 skill 内容或同步健康状态（如 ok/error）。

**禁用入口：** `skills_set_management_enabled(skillId, false)` 或 Inventory apply 中 `enabled=false`。

**处理流程：**

1. 先读取当前 `enabled_tools` / `sync_details`。
2. 将当前工具绑定保存到 `disabled_previous_tools`；如果当前没有绑定但已有历史记录，则保留历史记录。
3. 删除每个当前同步目标路径。
4. 将 `management_enabled=false`，并清空 `enabled_tools` / `sync_details`。
5. 不改变 `group_id` / `user_group`，不删除中央仓库内容，不改写 `SKILL.md`。

**恢复入口：** `skills_set_management_enabled(skillId, true)` 只恢复管理启用状态并返回历史工具列表；前端必须让用户确认要恢复哪些历史工具，再复用已有 `skills_sync_to_tool` 链路恢复同步。不要在 Inventory 导入阶段新增工具可用性阻断逻辑；未安装工具仍由现有 `TOOL_NOT_INSTALLED|...` 语义处理。

### 4.10 Skill Inventory JSON 导入导出流程

Inventory JSON 是完整管理清单，用于重排 AI Toolbox 元数据，不是 skill 内容备份，也不是局部 patch。

**导出入口：** `skills_export_inventory_file`（主 UI 使用）/ `skills_export_inventory`（兼容旧的字符串返回）

- 导出全部 skill，包括 `management_enabled=false` 或当前 UI 筛选隐藏的 skill。
- 主 UI 不再把完整 JSON 塞进 textarea 或剪贴板，而是直接写入用户目录下的 `~/skill-group-{timestamp}.json`，避免大清单在界面里卡顿或难以复制。
- groups 只包含 `name/note/order`，不包含内部 `group_id`。
- skills 包含 `id/name/group/user_note/tags/order/enabled/enabled_tools/previous_enabled_tools/source_type/source_ref/central_path/content_hash`。
- `tags` 以 `#[serde(default)]` 默认空数组导出/导入；apply 时 matched skill 用 JSON 的 `tags` 整体覆盖（未提供则不覆盖），新装/默认禁用路径写空数组。tags 是用户管理元数据，与 `user_note` 同语义，见 §8.3。
- 不导出 `description`。description 仅用于 UI 展示，来自中央仓库 `SKILL.md` frontmatter 缓存解析。

**预览/应用入口：** `skills_preview_inventory_import_file` / `skills_apply_inventory_import_file`（主 UI 使用）/ 字符串版本命令（兼容旧调用）

- `schema_version` 当前为 1；不兼容版本应返回明确错误。
- group name 必须非空且唯一；重复名称会导致 skill 的 group 引用不可唯一解析，必须阻断 apply。
- skill 匹配策略：`id` 优先；否则用 `name + source_ref/central_path` 兜底；`content_hash` 只用于内容变化提示，不能作为唯一匹配键。
- apply 以 JSON groups 重建 `skill_entity(kind=group)` registry，并在后端映射到新的内部 `group_id`。
- 本地存在但 JSON 未匹配到的 skill 不物理删除；完整清单语义下默认禁用，并在预览/确认中展示 `default_disable_count`。
- apply 是 desired-state 语义：matched 且 `enabled=true` 的 skill 必须按 JSON 的 `enabled_tools` 对当前工具绑定做增删对齐；matched 且 `enabled=false` 的 skill 必须取消当前同步并记录历史工具；本地存在但 JSON 未匹配到的 skill 默认禁用时还必须清空 `group_id/user_group`，避免完整重建 group registry 后留下孤儿分组引用。
- 整理 prompt 应引导 agent 使用文件读写工具读取导出的 JSON 文件并另存/写回可导入文件，不要求用户手动粘贴大段 JSON。

### 4.11 SKILL.md description 展示缓存

`ManagedSkillDto.description` 来自中央仓库 `SKILL.md` frontmatter 的 `description` 字段，不持久化到 `skill_entity(kind=skill)`，也不进入 Inventory JSON。缓存 key 应至少包含 `central_path` 与 `content_hash`；如果后续新增更细粒度失效策略，可再引入 `SKILL.md` mtime，但不要把 description 写成 DB 事实源。

### 4.12 技能删除流程

完全删除一个管理的技能。

**入口函数：** `skills_delete_managed`

**处理流程：**

1. **获取所有同步目标**
   - 读取 sync_details 中所有工具的 target_path

2. **删除所有同步目标**
   - 遍历每个目标路径
   - 调用 `remove_skill_target_checked` 删除（同样做归属校验，用户同名外部目录保留并 warn）
   - 记录删除失败的路径（不中断流程）

3. **删除中央仓库内容**
   - 获取 central_path
   - 删除整个目录

4. **删除数据库记录**
   - 从 `skill_entity(kind=skill)` 删除记录

5. **返回结果**
   - 如果有删除失败的目标，返回警告信息
   - 列出无法清理的路径

### 4.13 详情面板文档读取（只读）

`skills_get_skill_documents` 供前端 Skill 详情面板预览中央仓库 `SKILL.md` / `README.md`。

- 只读命令：从 `skill_entity(kind=skill)` 按 `skill_id` 定位记录，再用 `resolve_skill_central_path` 解析中央仓库路径读取文件；不写数据库、不改中央仓库、不触发同步。
- 文件读取做截断保护（约 128KiB 内容上限，超大文件只标记 `truncated` 不上传全文），避免大文件拖垮 UI。
- 不允许把该命令改写成写路径；详情面板属于展示层，编辑/禁用/同步仍走既有命令。

## 五、功能模块详解

### 5.1 工具适配器 (tool_adapters.rs)

内置工具清单由共享模块 `crate::coding::tools::BUILTIN_TOOLS` 统一提供，Skills 不允许再维护一份平行的内置工具枚举或 key 映射。

当前内置支持的 Skills 工具如下：

| 工具 Key | 显示名称 | Skills 目录 | 检测目录 |
|----------|----------|-------------|----------|
| cursor | Cursor | ~/.cursor/skills | ~/.cursor |
| claude_code | Claude Code | ~/.claude/skills | ~/.claude |
| codex | Codex | ~/.codex/skills | ~/.codex |
| opencode | OpenCode | ~/.config/opencode/skills | ~/.config/opencode |
| antigravity | Antigravity App | ~/.gemini/antigravity/skills | ~/.gemini/antigravity |
| antigravity_cli | Antigravity CLI | ~/.gemini/antigravity-cli/skills | ~/.gemini/antigravity-cli |
| antigravity_global | Antigravity Global | ~/.gemini/config/skills | ~/.gemini/config |
| amp | Amp | ~/.config/agents/skills | ~/.config/agents |
| kilo_code | Kilo Code | ~/.kilocode/skills | ~/.kilocode |
| roo_code | Roo Code | ~/.roo/skills | ~/.roo |
| goose | Goose | ~/.config/goose/skills | ~/.config/goose |
| gemini_cli | Gemini CLI | ~/.gemini/skills | ~/.gemini |
| github_copilot | GitHub Copilot | ~/.copilot/skills | ~/.copilot |
| openclaw | OpenClaw | ~/.openclaw/skills | ~/.openclaw |
| qoder_work | QoderWork | ~/.qoderwork/skills | ~/.qoderwork |
| qoder | Qoder | ~/.qoder/skills | %APPDATA%/Qoder |
| droid | Droid | ~/.factory/skills | ~/.factory |
| windsurf | Windsurf | ~/.codeium/windsurf/skills | ~/.codeium/windsurf |
| trae | TRAE IDE | ~/.trae/skills | ~/.trae |
| trae_cn | TRAE CN | ~/.trae-cn/skills | ~/.trae-cn |
| qclaw | QClaw | ~/.qclaw/skills | ~/.qclaw |
| easyclaw | EasyClaw | ~/.easyclaw/skills | ~/.easyclaw |
| autoclaw | AutoClaw | ~/.openclaw-autoclaw/skills | ~/.openclaw-autoclaw |

工具检测逻辑：检测目录存在即认为工具已安装。

补充内置工具适配器时的规则（2026-08 从 skills-manager 参考项目对齐时确立）：

- 新条目加在共享 `BUILTIN_TOOLS`（`tauri/src/coding/tools/builtin.rs`）即可全链路生效；Skills 适配器、检测、导入发现都动态消费该清单，不要在 Skills 模块再维护平行列表。
- 只确认了 skills 目录、未核实 MCP 配置文件路径的工具，必须保持 `mcp_* = None`（skills-only），并加集成测试锁住该决策，防止后续误填猜测路径。
- **禁止把读取共享目录的工具加成独立同步目标**：Cline/Warp 读 `~/.agents/skills`（已被 `shared_agents` 覆盖），Kimi/Replit 读 `~/.config/agents/skills`（与 `amp` 相同）。两个 key 指向同一物理目录会造成双写，取消其中一个的同步会删除另一个的文件。这类工具依赖现有共享条目即可，不单独建条目。
- AutoClaw 的家目录是 `~/.openclaw-autoclaw`（不是 `.autoclaw`），照抄参考项目路径时注意。

### 5.2 同步引擎 (sync_engine.rs)

同步模式选择逻辑：

1. 如果工具 key 命中 `tools::builtin_tool_forces_skill_copy`（当前为 Cursor、Antigravity CLI、Antigravity Global）→ 强制使用 copy（这类工具的 skills 目录不支持符号链接/接合点；该判定集中在 `tauri/src/coding/tools/builtin.rs`，三处消费点为 `sync_engine::sync_dir_for_tool_with_overwrite`、`commands::preflight_inventory_tool_sync`、`installer` 更新后重同步，不要在各入口散落 key 匹配）
2. 尝试 symlink（Unix 或 Windows 管理员权限）
3. Windows 回退到 junction（目录接合点，无需管理员）
4. 最终回退到 copy（完整复制目录）

特殊处理：
- 复制时跳过 .git 目录
- 顶层符号链接会被解析后复制实际内容
- Windows 上 Git 存储的文本符号链接也会被正确处理
- 实际同步前先校验 source 是可解析目录；校验必须早于 target 覆盖/删除，避免中央仓库坏链接导致有效工具目录被误删，或把 broken/self symlink 同步成“成功”。

### 5.3 托盘支持 (tray_support.rs)

菜单结构：
```
Skills  ▸
  my-skill-1  ▸  [✓ Claude Code, ✓ Codex, ○ OpenCode]
  my-skill-2  ▸  [✓ Claude Code, ○ Codex]
```

Skills 列表统一放在单个顶层子菜单中，避免技能数量增长时挤占整个托盘菜单。

事件处理：
- 事件 ID 格式：`skill_tool_{skill_id}_{tool_key}`
- 点击后切换同步状态（已同步 → 取消同步，未同步 → 同步）
- 同步使用 overwrite=true 直接覆盖

托盘双向同步：
- 托盘 → 前端：Rust 调用 `app.emit("skills-changed", "tray")`，前端监听并刷新
- 前端 → 托盘：前端操作完成后调用 `refreshTrayMenu()` 刷新托盘

## 六、错误处理

### 特殊错误前缀

前端通过解析错误消息前缀来触发特定 UI 流程：

| 前缀 | 含义 | 前端处理 |
|------|------|----------|
| SKILL_EXISTS\|name | 技能已存在于中央仓库 | 弹出覆盖确认 |
| TARGET_EXISTS\|path | 技能已存在于工具目录 | 弹出覆盖确认 |
| TOOL_NOT_INSTALLED\|key\|path | 工具未安装 | 显示安装提示 |
| MULTI_SKILLS\| | 仓库包含多个技能 | 弹出选择器 |

### Git 错误解析

gitErrorParser.ts 提取具体的 Git 错误类型：
- 网络错误（代理问题、DNS、超时）
- 认证错误
- 仓库不存在
- 权限拒绝

## 七、SKILL.md 格式

技能通过 SKILL.md 文件声明元数据：

```yaml
---
name: "技能名称"
description: "可选的描述"
---

[Markdown 内容...]
```

如果没有 SKILL.md 或没有 name 字段，则使用目录名作为技能名称。

## 八、重要注意事项

### 8.1 路径处理

- 配置中使用正斜杠（跨平台兼容）
- 运行时转换为系统原生分隔符
- Windows 路径比较不区分大小写
- Windows 下删除 symlink / junction 必须基于 `symlink_metadata` 自身属性（`FILE_ATTRIBUTE_DIRECTORY` 位）决定 `remove_dir` / `remove_file`，不能使用会跟随目标的 `path.is_dir()`，也不能依赖 `junction::exists`（其内部同样调用 `Path::exists()` 跟随目标，对断链 Junction 必返回 `false`）；断链 Junction 会因误调 `remove_file` 触发 `os error 5`（拒绝访问）。本机路径删除统一收口在 `sync_engine::remove_path_any`（`remove_path` 只是其薄封装），不要在别处重复实现。

### 8.2 不支持符号链接的工具限制（Cursor / Antigravity CLI / Antigravity Global）

- Cursor、Antigravity CLI、Antigravity Global 不支持符号链接和接合点，统一由 `builtin_tool_forces_skill_copy` 强制复制模式
- 始终使用复制模式；更新技能后需要重新同步（copy 目标不会自动更新，更新链路已按 mode/tool 自动重拷）

### 8.3 中央仓库

- 默认路径：应用数据目录/skills（如 `%APPDATA%/com.ai-toolbox/skills`）
- 可在设置中自定义；自定义值写入 SQLite `skill_entity(kind=settings)` 的固定记录 `skills`， `skill_entity(kind=settings):skills`。写入必须通过 MERGE 语义保留同表的 Git cache 等其他字段
- `skill_entity(kind=preferences)` 不承载中央仓库路径，保存默认视图、首选工具、托盘显示、installed tools 缓存等偏好时不得传播或修复 `central_repo_path`
- 存储技能的原始内容
- 工具目录通过链接或复制引用
- WSL/SSH 自动同步时，源目录仍然是中央仓库；不要把工具运行时目录误判成同步源
- 用户备注、手动分组、标签（tags）、管理启用状态都属于 AI Toolbox 管理元数据，不属于中央仓库文件内容。分组事实源分拆为 `skill_entity(kind=group)` + `skill_entity(kind=skill).group_id`，`user_group` 仅为兼容名称；tags 与 user_note 同语义，都是纯元数据。更新、同步、WSL/SSH 后续链路不能因为这些元数据变化而改写 `SKILL.md` 或发起技能内容同步。

### 8.4 代理支持

- 使用应用全局代理设置
- Git 操作前自动设置代理
- 支持 HTTP/HTTPS 代理

### 8.5 新工具检测

- 每次获取工具状态时比较 installed_tools
- 新发现的工具会触发 NewToolsModal
- 提示用户同步现有技能到新工具

### 8.6 同步模式的影响

| 模式 | 更新行为 | 磁盘占用 | 权限要求 |
|------|----------|----------|----------|
| symlink | 自动同步 | 无额外占用 | Unix: 无 / Windows: 管理员 |
| junction | 自动同步 | 无额外占用 | 无 |
| copy | 需手动重新同步 | 完整副本 | 无 |

### 8.7 WSL 与 SSH 的 Skills 链路分工

- 本地 `skills_sync_to_tool`
  - 负责把中央仓库同步到每个工具当前运行时目录。
  - 目标路径由 `runtime_location::get_tool_skills_path_async` 动态解析，可能是本机路径，也可能是 `\\\\wsl.localhost\\...`。

- WSL 自动同步
  - 监听 `skills-changed`。
  - 负责把中央仓库内容同步到 WSL 侧统一中央仓库 `~/.ai-toolbox/skills`，再按工具策略维护受管副本或链接。孤立目标清理失败时保留中央条目，供下次同步重试。
  - 对于已经 `is_wsl_direct` 的内置工具，应跳过该工具目录的额外链接维护，避免和该工具已经直接运行在 WSL 内的目录重复写入。
  - Claude Code 本机自定义根目录只改变本机运行时 skills 目标，例如 `<custom-root>/skills`；普通 WSL 侧工具目录仍按 Claude 默认 `~/.claude/skills` 维护。只有 Claude 当前运行时本身是 WSL Direct 自定义根目录时，目标才跟随该 Linux 根目录。

- SSH 手动同步
  - 由手动同步、启用或切换连接触发，不走 file mappings。
  - 负责把中央仓库内容同步到 SSH 远端的统一中央仓库 `~/.ai-toolbox/skills`，再按工具策略维护受管副本或链接。孤立目标清理失败时保留中央条目，供下次同步重试。
  - 排查 SSH 问题时，不要只看 SSH 同步设置页展示的 file mappings，因为 skills 根本不是走那条链路。

- 最常见的误判
  - 误把工具运行时 skills 目录当成源目录。
  - 误以为 SSH/WSL skills 同步复用了 file mappings。
  - 只看 UI 展示路径就判断同步真实读写路径，没有继续核对 `central_repo_path`、运行时目标目录和远端目标目录三者是否一致。

### 8.8 4 个内置工具在 WSL 自定义配置下对 Skills 的影响

- 这里的 4 个工具是：OpenCode、Claude Code、Codex、OpenClaw。
- `runtime_location` 会先解析每个工具当前的**生效配置路径**，然后再判断它是不是 `\\\\wsl.localhost\\...`。
- 一旦某个工具被判定为 `is_wsl_direct=true`：
  - 该工具的运行时 skills 目录也会跟着切到对应的 WSL UNC 路径。
  - `skills_sync_to_tool` 仍然从中央仓库取源，只是同步目标改成了这份 WSL UNC 路径。
  - WSL 自动同步在给 WSL 统一中央仓库建工具链接时，应跳过这个工具，避免对已经直接运行在 WSL 内的工具目录重复维护。

- 4 个工具对“生效配置路径”的解析方式不同：
  - OpenCode、OpenClaw：以配置文件路径为核心，再从该文件位置派生 skills 目录。
  - Claude Code、Codex：以根目录为核心，再从根目录派生配置文件、prompt、skills 等路径。

- 所以排查 “为什么 Skills 目标目录变成 WSL” 时，不要只看 Skills 模块本身，要回头确认对应 tab 的配置路径是否已经被 `runtime_location` 判定为 WSL direct。

## 九、前后端通信

### Tauri 命令命名规范

命令名：`skills_` 前缀 + 下划线分隔
参数名：camelCase（前端兼容）

### 事件系统

- 事件名：`skills-changed`
- 负载：字符串标识来源（如 "tray"）
- 用途：托盘操作通知前端刷新

### API 列表

| 命令 | 说明 |
|------|------|
| skills_get_tool_status | 获取工具安装状态 |
| skills_get_central_repo_path | 获取中央仓库路径 |
| skills_set_central_repo_path | 设置中央仓库路径 |
| skills_get_managed_skills | 获取所有管理的技能 |
| skills_install_local | 从本地安装技能 |
| skills_install_git | 从 Git 安装技能 |
| skills_list_git_skills | 列出 Git 仓库中的技能 |
| skills_install_git_selection | 安装 Git 仓库中的指定技能 |
| skills_sync_to_tool | 同步技能到工具 |
| skills_unsync_from_tool | 取消同步 |
| skills_update_managed | 更新技能（从源重新拉取） |
| skills_update_all | 更新全部：遍历所有 managed skill 逐个从源更新，聚合结果，单点失败不阻断其余 |
| skills_get_auto_update | 获取定时自动更新配置（enabled / schedule cron 表达式） |
| skills_set_auto_update | 保存定时自动更新配置（保存前校验 cron 可解析） |
| skills_get_auto_sync_sources | 列出全部候选扫描来源：路径、是否存在、已发现数、未纳管数、启用态 |
| skills_get_auto_sync | 获取自动分发配置（enabled / sources / target_tools） |
| skills_set_auto_sync | 保存自动分发配置；central 强制保留在 sources 中 |
| skills_add_auto_sync_dir | 添加自定义扫描目录（归一化为 `~/...` 并启用） |
| skills_remove_auto_sync_dir | 移除自定义扫描目录及其启用项 |
| skills_run_auto_sync | 立即执行一次发现与分发（用户触发，返回统计） |
| skills_preview_auto_update_schedule | 计算 cron 表达式最近 N 次触发时间（本地时区，count 1..=100 默认 10） |
| skills_delete_managed | 删除技能 |
| skills_get_onboarding_plan | 获取技能发现计划 |
| skills_import_existing | 导入现有技能 |
| skills_get_groups | 获取 first-class skill 分组 |
| skills_save_group | 新增或更新 skill 分组，要求名称唯一 |
| skills_delete_group | 删除分组，并将组内 skill 移到未分组；不改变管理启用状态 |
| skills_batch_update_group | 批量移动 skill 到指定 group_id |
| skills_set_management_enabled | 设置管理启用/禁用状态；禁用时记录历史工具并取消同步 |
| skills_export_inventory | 导出完整 Skill Inventory JSON |
| skills_export_inventory_file | 导出完整 Skill Inventory JSON 到 `~/skill-group-{timestamp}.json` |
| skills_preview_inventory_import | 预览 Inventory JSON 导入影响 |
| skills_preview_inventory_import_file | 从 JSON 文件预览 Inventory 导入影响 |
| skills_apply_inventory_import | 应用 Inventory JSON 完整清单导入 |
| skills_apply_inventory_import_file | 从 JSON 文件应用 Inventory 完整清单导入 |
| skills_get_preferred_tools | 获取首选工具 |
| skills_set_preferred_tools | 设置首选工具 |
| skills_get_limit_add_more_to_preferred_tools | 获取“添加更多仅显示常用工具”开关 |
| skills_set_limit_add_more_to_preferred_tools | 设置“添加更多仅显示常用工具”开关 |
| skills_get_show_in_tray | 获取托盘显示设置 |
| skills_set_show_in_tray | 设置托盘显示 |
| skills_reorder | 重新排序技能 |
| skills_get_repos | 获取仓库列表 |
| skills_add_repo | 添加仓库 |
| skills_remove_repo | 删除仓库 |
| skills_get_custom_tools | 获取自定义工具 |
| skills_add_custom_tool | 添加自定义工具 |
| skills_remove_custom_tool | 删除自定义工具 |
| skills_get_git_cache_cleanup_days | 获取缓存清理天数 |
| skills_set_git_cache_cleanup_days | 设置缓存清理天数 |
| skills_get_git_cache_ttl_secs | 获取缓存 TTL |
| skills_clear_git_cache | 清空 Git 缓存 |
| skills_get_git_cache_path | 获取缓存路径 |
