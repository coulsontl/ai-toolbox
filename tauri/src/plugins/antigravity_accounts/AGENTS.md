# Antigravity 官方账号驱动（`plugins::antigravity_accounts`）

## 一句话职责

- 为内置 Antigravity App 与 Antigravity CLI 共用的 `officialAccountScope = "antigravity"` 提供**零网络、零冒充客户端**的官方账号管理、安全切号、官方登录委托与沙盒额度查询。

## Source of Truth

- 托管账号记录存在 SQLite `cli_config` 动态 scope `official_account:antigravity` / kind `oauth_account`；内部切换状态机元数据存在同 scope 下的 `__meta__` 记录（列表查询必须过滤）。
- 实时登录事实源永远只有 OS 凭据库条目 `gemini:antigravity`（Windows Credential Manager / macOS Keychain `security` / Linux Secret Service `login` + `default` collection）。两份回退文件（`~/.gemini/jetski-standalone-oauth-token` 与 `<cli_root>/antigravity-oauth-token`）**只写不读**，且仅在已存在时同步。
- **`is_applied` 以实时凭据库为单一事实源**：每次 `list_official_accounts` 读取到有效登录时，命中已保存账号则把它的 `is_applied` 收敛为唯一 `true` 并同步回 SQLite（best-effort）；未命中任何已保存账号（或 `None` / `LoggedOut` / `Unrecognized`）则清空全部已保存账号的 `is_applied`，前者另追加 `is_applied = true` 的虚拟本地行。凭据库读取失败（如锁定的 Secret Service）时保留数据库里的旧 `is_applied` 作为降级回退。这样旧 `agy acp` 自动续期写回旧账号后，列表会立即把旧账号标回「默认」而不是继续误标切号目标。
- 未托管/未知格式凭据的防丢暂存存在 `<app_data>/plugins/antigravity-login-stash.json`（`0600` 原子写，不进 SQLite 云备份/同步）。

## 核心设计决策（Why）

- **零冒充红线**：本模块严禁持有或使用 Antigravity 官方 OAuth `client_id` / `client_secret`，严禁调用 `oauth2.googleapis.com`、`googleapis.com/oauth2/userinfo` 或 `daily-cloudcode-pa.googleapis.com`，严禁接入 `coding/auth_refresh` 后台定时刷新。
- **官方登录委托（`login_flow.rs`）**：按优先级走 ① `agy acp --login`（屏蔽 `agy` 自弹浏览器、严格校验 `https://accounts.google.com/o/oauth2/auth` 与 `redirect_uri=https://antigravity.google/oauth-callback`、剪贴板自动检测仅回传匹配当前 `state` 的完整回调 URL）→ ② 旧版 `agy` 终端登录（先回收/暂存再临时清钥匙串，取消/超时/App 退出自动写回）→ ③ Antigravity Desktop 观察模式。
- **沙盒查任意账号额度（`cli_quota.rs`）**：每次查询创建 `0700` 临时 HOME，把目标账号凭据写入 `<temp_home>/.gemini/antigravity-cli/antigravity-oauth-token`，通过 `AGY_CLI_FORCE_FILE_TOKEN_STORAGE=1` + 独立 `HOME`/`USERPROFILE`/`GEMINI_HOME` 运行官方 `agy usage --json`（`< 1.5.22` 回退 `agy --print /usage --output-format json`）。完全不碰全局系统钥匙串，不干扰正在运行的 `agy`/Desktop；查询后校验 `cli.log` 身份防串号，并回收官方 `agy` 顺手续期的新 token。
- **切号安全状态机（`mod.rs`）**：切号前先停止在途登录、回收已托管账号的新凭据或把未托管登录写入 `stash.rs`（stash 损坏直接中止切号）→（`auto` 模式）停止 CLI 与桌面端 → 落盘 `switch_incomplete = true` → 写钥匙串 → 最多重读 2 次核验 `refresh_token` → 同步已存在回退文件 + 清理 Desktop `credential-user-scope` 缓存 + 清理 `settings.json` → 清除 `switch_incomplete` →（`auto` 且桌面端曾停止）重新拉起桌面端，并返回 `desktop_running` / `cli_running` / `cli_stopped` / `desktop_restarted`。

## Gotchas

- **Windows 2560B 凭据上限**：超限时只移除 `id_token` 并在缺失时把解出的邮箱补进 `id_token_email`（保留全部未知字段，兼容 `agy 1.5+`）。
- **Windows 旧版 Roaming 凭据阴影（`CRED_PERSIST_ENTERPRISE`）**：12 月重构前的旧版经 `keyring-core` / `windows-native-keyring-store` 以 `CRED_PERSIST_ENTERPRISE`（3，落盘 `%APPDATA%\Microsoft\Credentials`）写 `gemini:antigravity`；现版本用 `CRED_PERSIST_LOCAL_MACHINE`（2，落盘 `%LOCALAPPDATA%\Microsoft\Credentials`）。两目录同名文件并存时 `CredWriteW` / `CredDeleteW` 只作用于 Local 与 LSASS 活跃缓存，不会删除另一目录的旧文件；系统重启 / 睡眠唤醒重载后旧 Roaming 副本会覆盖新账号（表现为账号回弹）。因此 Windows 实现固定为：`write` 前先用 1 字节占位符 `b" "` 以 `CRED_PERSIST_ENTERPRISE` 写入并立即 `CredDeleteW`（best-effort，不把真实 token 落到 Roaming；企业策略禁止 ENTERPRISE 时仅 `log::debug!` 后继续），随后写 `LOCAL_MACHINE`；`delete` 先删活跃副本，再对 `ENTERPRISE` / `LOCAL_MACHINE` 各做一次占位写入 + 删除清理；`read` 严格只读。相关单测用唯一 target 名 + Drop 守卫，**不得触碰真实 `gemini:antigravity`**。
- **`agy 1.5 /logout` 残留元信息**：只含 `writer_id`/`auth_method` 而无 token 的 JSON 必须按未登录处理，不能当成有效登录入库或暂存。
- **macOS Keychain 授权弹窗**：通过 `/usr/bin/security -i` 的 `add-generic-password -U` 原地更新（stdin 传值不进 argv，不传 `-A`/`-T`），保留 `go-keyring` 原有 ACL 避免弹系统授权框。
- **Linux 双 Collection**：CLI（`go-keyring`）用 `login` collection，Desktop 用 `default` collection，读写删均需覆盖两处；写入时逐 collection 独立处理——有匹配项则更新首项并 best-effort 删除同属性重复项（失败仅 `debug` 日志，不中断），无匹配项则在该 collection 创建，确保两侧始终持有同一凭据；非切号读取不触发解锁弹窗。
- **App 退出保护**：`lib.rs` 的 `RunEvent::Exit` 必须调用 `abandon_pending_logins_blocking()`，避免终端登录中途退出导致系统钥匙串停留在清空状态。
- **运行中的 `agy` / `agy acp` 与 Antigravity Desktop**：它们只在启动时读取钥匙串，切号不会让它们换号；旧 Token 自动续期时会把旧账号写回系统凭据库，覆盖刚切换的新账号。应用设置 `antigravity_process_restart_mode` 是三态字符串：`prompt`（默认）只通过 `cli_locator::is_cli_running()` / `is_desktop_running()` 检测并经 `cli_running` / `desktop_running` 让 UI 提示，`auto` 在写入新凭据**之前**停止 CLI 与桌面端、并在 `finalize_switch` 之后重新拉起桌面端，`off` 既不停止也不重启（adapter 对未知值回退 `prompt`）。`auto` 模式下：CLI 用 `stop_cli_processes()`（Windows `taskkill /IM agy.exe /F`，不带 `/T` 以免误杀父终端 / agent harness；Unix `pkill -x agy` 后必要时 `pkill -9 -x agy`）；桌面端用 `stop_desktop_processes()`（Windows `taskkill /IM Antigravity.exe /T /F` 后每 200ms 轮询最多 8s，**不以 taskkill 退出码判定成功**；macOS 依次 `osascript quit` 4s → `pkill -x Antigravity` 3s → `pkill -9` 1s；Linux `pkill -x antigravity` 4s → `pkill -9` 1s，仍未退出则报错）。桌面端停止失败只 `log::warn!` 且不拉起；拉起用 `launch_desktop_app()`（`detect_desktop_install()` 定位，Windows/Linux 直接 spawn、macOS `open -a`），失败同样只 warn，不阻断切号。复查结果：`cli_stopped = 停止尝试 && !is_cli_running()`；`desktop_restarted = 停止成功且拉起成功`，为 `true` 时 `desktop_running` 恒为 `false`（新实例不再持有旧配置），否则忠实返回 `is_desktop_running()`。`already_current`（重复点击当前账号）不触发任何停启。插件页手动操作用 `plugins_cli_antigravity_process_status` / `plugins_cli_antigravity_restart_processes`（均经 `spawn_blocking`）。生产路径用 `cli_locator` 实现，单测必须通过 `apply_official_account_with_store` / `restart_running_processes_with_hooks` 注入 mock，**禁止在测试中真实执行 `taskkill` / `pkill` / `launch_desktop_app`**。进程检测 Windows 用 `tasklist`（匹配需 `to_ascii_lowercase()`），macOS / Linux 用 `pgrep -x`；检测失败/超时一律按未运行处理，不能阻塞切号。插件页的手动重启（`restart_desktop_app`）委托给共享的 `coding::desktop_app`（与 Claude Desktop 共用优雅退出 → 超时终止 → 重新拉起流程，且排除 Node 模式进程）；前端确认弹窗的「不再提示」持久化全局设置 `confirm_before_desktop_app_restart`，只有桌面端在运行且确认开启时才弹窗。

## 最小验证

- `cd tauri && cargo test --lib plugins::antigravity_accounts --jobs 2`
- `cd tauri && cargo test --lib plugins::agent_official_accounts --jobs 2`
- `cd tauri && cargo test --lib coding::auth_refresh --jobs 2`
- WSL Linux 交叉编译：`wsl -d Debian bash -lc 'export PATH="$HOME/.cargo/bin:$PATH"; cd /mnt/d/GitHub/ai-toolbox/tauri && cargo check --lib --jobs 2'`
