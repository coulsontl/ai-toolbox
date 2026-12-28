//! Shared desktop app detection and graceful restart.
//!
//! Desktop clients such as Claude Desktop and Antigravity read their config
//! only at startup. After AI Toolbox rewrites the on-disk config, the user
//! needs a way to restart the app without hunting for its icon. This module
//! provides the shared backend for both apps:
//!
//! - `get_desktop_app_status(app_id)` reports `{ supported, installed, running }`.
//! - `restart_desktop_app(app_id)` asks the app to quit gracefully, terminates
//!   it after a timeout, and launches it again.
//!
//! Processes are matched by their exact executable path / bundle prefix (plus
//! the Squirrel Claude install root), never by image name alone: a CLI binary
//! can share the image name with the desktop app (for example `claude.exe`),
//! and Electron executables can run as plain Node scripts. Node-mode processes
//! are explicitly excluded so a restart never kills unrelated scripts.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::Serialize;

#[cfg(any(target_os = "windows", test))]
use std::process::Command;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopAppStatus {
    pub supported: bool,
    pub installed: bool,
    pub running: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesktopAppId {
    ClaudeDesktop,
    Antigravity,
}

impl DesktopAppId {
    fn parse(app_id: &str) -> Option<Self> {
        match app_id.trim() {
            "claude_desktop" => Some(Self::ClaudeDesktop),
            "antigravity" => Some(Self::Antigravity),
            _ => None,
        }
    }

    fn display_name(self) -> &'static str {
        match self {
            Self::ClaudeDesktop => "Claude Desktop",
            Self::Antigravity => "Antigravity",
        }
    }
}

/// How long an app gets to quit on its own before it is terminated.
#[cfg(not(target_os = "windows"))]
const GRACEFUL_STOP_TIMEOUT: Duration = Duration::from_secs(15);
/// Windows can only ask windows to close; tray apps that ignore `WM_CLOSE`
/// always wait this long before being terminated.
#[cfg(target_os = "windows")]
const GRACEFUL_STOP_TIMEOUT: Duration = Duration::from_secs(5);
const FORCE_STOP_TIMEOUT: Duration = Duration::from_secs(5);
const PROCESS_POLL_INTERVAL: Duration = Duration::from_millis(100);
/// One process-list probe; short enough that a wedged shell never blocks the
/// UI, long enough for PowerShell to cold-start on a busy machine.
#[cfg(target_os = "windows")]
const PROCESS_SCAN_TIMEOUT: Duration = Duration::from_secs(8);

/// Track only the original processes while waiting, then confirm with a fresh
/// scan once they disappear (a helper may have respawned) or before escalating.
fn wait_for_processes_to_exit(
    tracked: &mut Vec<u32>,
    timeout: Duration,
    mut is_alive: impl FnMut(u32) -> bool,
    scan: impl Fn() -> Result<Vec<u32>, String>,
) -> Result<(), String> {
    let deadline = Instant::now() + timeout;
    loop {
        tracked.retain(|&pid| is_alive(pid));
        if tracked.is_empty() || Instant::now() >= deadline {
            *tracked = scan()?;
            if tracked.is_empty() || Instant::now() >= deadline {
                return Ok(());
            }
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        std::thread::sleep(PROCESS_POLL_INTERVAL.min(remaining));
    }
}

/// Whether a process environment puts an Electron executable in Node mode.
/// This is what Electron itself checks; argv is unreliable on Unix because
/// `process.title` overwrites it.
#[cfg(any(target_os = "macos", target_os = "linux", test))]
fn env_selects_node_mode<'a>(entries: impl IntoIterator<Item = &'a [u8]>) -> bool {
    entries.into_iter().any(|entry| {
        entry
            .strip_prefix(b"ELECTRON_RUN_AS_NODE=")
            .is_some_and(|value| !value.is_empty())
    })
}

/// VS Code style IDE installs carry `resources/app/product.json`; it separates
/// an IDE from the same-named Electron desktop app (Antigravity IDE vs
/// Antigravity).
#[cfg(any(
    target_os = "windows",
    target_os = "macos",
    target_os = "linux",
    test
))]
fn is_vscode_ide(dir: &Path) -> bool {
    dir.join("resources").join("app").join("product.json").is_file()
}

#[cfg(any(target_os = "windows", test))]
fn output_with_timeout(
    mut command: Command,
    timeout: Duration,
) -> Option<std::process::Output> {
    use std::io::Read as _;

    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    let mut child = command.spawn().ok()?;
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let mut stdout = Vec::new();
                if let Some(mut pipe) = child.stdout.take() {
                    pipe.read_to_end(&mut stdout).ok()?;
                }
                return Some(std::process::Output {
                    status,
                    stdout,
                    stderr: Vec::new(),
                });
            }
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Pure Windows helpers (compiled on any host for unit tests)
// ---------------------------------------------------------------------------

#[cfg(any(target_os = "windows", test))]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct WindowsUninstallEntry {
    display_name: String,
    display_icon: Option<String>,
    install_location: Option<String>,
    uninstall_string: Option<String>,
}

/// Registry display names are the product name, optionally followed by
/// `Desktop` and/or a version (`Claude 1.2.3`, `Antigravity Desktop 2.0`).
/// `Claude Code` / `Antigravity IDE` are different apps and must not match.
#[cfg(any(target_os = "windows", test))]
fn is_display_name_of(display_name: &str, product_name: &str) -> bool {
    let name = display_name.trim().to_ascii_lowercase();
    let Some(rest) = name.strip_prefix(&product_name.to_ascii_lowercase()) else {
        return false;
    };
    let rest = rest.strip_prefix(" desktop").unwrap_or(rest);
    if rest.is_empty() {
        return true;
    }
    rest.strip_prefix(' ').is_some_and(|version| {
        let version = version.trim_start();
        version
            .strip_prefix('v')
            .unwrap_or(version)
            .starts_with(|c: char| c.is_ascii_digit())
    })
}

#[cfg(any(target_os = "windows", test))]
fn unquote_windows_value(raw: &str) -> &str {
    raw.trim().trim_matches('"').trim()
}

/// Windows-style path helpers that also behave the same on Unix test hosts.
#[cfg(any(target_os = "windows", test))]
fn windows_path_file_name(path: &str) -> Option<&str> {
    let trimmed = path.trim_end_matches(['\\', '/']);
    let name = trimmed.rsplit(['\\', '/']).next()?;
    (!name.is_empty()).then_some(name)
}

#[cfg(any(target_os = "windows", test))]
fn windows_path_parent(path: &str) -> Option<PathBuf> {
    let trimmed = path.trim_end_matches(['\\', '/']);
    let Some(index) = trimmed.rfind(['\\', '/']) else {
        return Some(PathBuf::new());
    };
    if index == 0 {
        return Some(PathBuf::from(&trimmed[..1]));
    }
    let parent = &trimmed[..index];
    if parent.len() == 2 && parent.as_bytes().get(1) == Some(&b':') {
        return Some(PathBuf::from(format!("{parent}\\")));
    }
    Some(PathBuf::from(parent))
}

#[cfg(any(target_os = "windows", test))]
fn windows_path_join(dir: &Path, name: &str) -> PathBuf {
    let raw = dir.to_string_lossy();
    let trimmed = raw.trim_end_matches(['\\', '/']);
    if trimmed.is_empty() {
        return PathBuf::from(name);
    }
    let separator = if trimmed.contains('\\') || !trimmed.contains('/') {
        '\\'
    } else {
        '/'
    };
    PathBuf::from(format!("{trimmed}{separator}{name}"))
}

/// Extract the executable from `DisplayIcon` (for example
/// `"C:\Apps\Claude\Claude.exe",0`), ignoring icon indexes and other programs.
#[cfg(any(target_os = "windows", test))]
fn exe_from_display_icon(raw: &str, exe_name: &str) -> Option<PathBuf> {
    let trimmed = unquote_windows_value(raw);
    let path = match trimmed.rsplit_once(',') {
        Some((head, index))
            if !index.is_empty()
                && index
                    .trim()
                    .trim_start_matches('-')
                    .chars()
                    .all(|c| c.is_ascii_digit()) =>
        {
            unquote_windows_value(head)
        }
        _ => trimmed,
    };
    windows_path_file_name(path)
        .is_some_and(|name| name.eq_ignore_ascii_case(exe_name))
        .then(|| PathBuf::from(path))
}

#[cfg(any(target_os = "windows", test))]
fn uninstaller_dir(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let exe = if let Some(rest) = trimmed.strip_prefix('"') {
        rest.split_once('"')?.0
    } else if let Some(index) = trimmed.to_ascii_lowercase().find(".exe") {
        &trimmed[..index + 4]
    } else {
        trimmed.split_whitespace().next()?
    };
    windows_path_parent(exe)
}

#[cfg(any(target_os = "windows", test))]
fn windows_uninstall_exe_candidates(entry: &WindowsUninstallEntry, exe_name: &str) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    let mut push_unique = |path: PathBuf| {
        if !candidates.contains(&path) {
            candidates.push(path);
        }
    };
    if let Some(icon_exe) = entry
        .display_icon
        .as_deref()
        .and_then(|raw| exe_from_display_icon(raw, exe_name))
    {
        push_unique(icon_exe);
    }
    let install_dir = entry
        .install_location
        .as_deref()
        .map(unquote_windows_value)
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from);
    let uninstall_dir = entry.uninstall_string.as_deref().and_then(uninstaller_dir);
    for dir in [install_dir, uninstall_dir].into_iter().flatten() {
        push_unique(windows_path_join(&dir, exe_name));
    }
    candidates
}

#[cfg(any(target_os = "windows", test))]
fn windows_detect_exe(
    product_name: &str,
    exe_name: &str,
    entries: &[WindowsUninstallEntry],
    default_exes: &[PathBuf],
    exists: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    let is_app = |path: &Path| {
        exists(path)
            && windows_path_parent(&path.to_string_lossy()).is_some_and(|dir| !is_vscode_ide(&dir))
    };
    for entry in entries {
        if !is_display_name_of(&entry.display_name, product_name) {
            continue;
        }
        if let Some(candidate) = windows_uninstall_exe_candidates(entry, exe_name)
            .into_iter()
            .find(|candidate| is_app(candidate))
        {
            return Some(candidate);
        }
    }
    default_exes.iter().find(|path| is_app(path)).cloned()
}

#[cfg(any(target_os = "windows", test))]
#[derive(Debug, Clone, PartialEq, Eq)]
struct WindowsProcessRow {
    pid: u32,
    image_name: String,
    exe_path: PathBuf,
    command_line: String,
}

/// Parse the `ProcessId|Name|ExecutablePath|CommandLine` rows emitted by the
/// PowerShell CIM probe. Command lines may contain `|`, so split into at most
/// four parts.
#[cfg(any(target_os = "windows", test))]
fn parse_windows_process_rows(output: &str) -> Vec<WindowsProcessRow> {
    output
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty() {
                return None;
            }
            let mut parts = line.splitn(4, '|');
            let pid = parts.next()?.trim().parse::<u32>().ok()?;
            let image_name = parts.next()?.trim();
            let exe_path = parts.next()?.trim();
            let command_line = parts.next().unwrap_or("").trim();
            if image_name.is_empty() || exe_path.is_empty() {
                return None;
            }
            Some(WindowsProcessRow {
                pid,
                image_name: image_name.to_string(),
                exe_path: PathBuf::from(exe_path),
                command_line: command_line.to_string(),
            })
        })
        .collect()
}

/// Split a Windows command line into arguments, honoring double quotes and
/// backslash-escaped quotes inside a quoted argument.
#[cfg(any(target_os = "windows", test))]
fn tokenize_windows_command_line(command_line: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut has_token = false;
    let mut chars = command_line.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => {
                in_quotes = !in_quotes;
                has_token = true;
            }
            '\\' if in_quotes => {
                if chars.peek() == Some(&'"') {
                    current.push('"');
                    chars.next();
                } else {
                    current.push('\\');
                }
            }
            ch if ch.is_whitespace() && !in_quotes => {
                if has_token {
                    args.push(std::mem::take(&mut current));
                    has_token = false;
                }
            }
            ch => {
                current.push(ch);
                has_token = true;
            }
        }
    }
    if has_token {
        args.push(current);
    }
    args
}

/// Windows has no supported way to read another process's environment, so
/// recognize the script a Node-mode command line runs. Desktop and Chromium
/// helper processes have none.
#[cfg(any(target_os = "windows", test))]
fn args_run_node_script(args: &[String]) -> bool {
    args.iter().skip(1).any(|arg| {
        let arg = arg.to_ascii_lowercase();
        arg == "--expose-internals"
            || (!arg.starts_with('-')
                && [".js", ".mjs", ".cjs"]
                    .iter()
                    .any(|ext| arg.ends_with(ext)))
    })
}

#[cfg(any(target_os = "windows", test))]
fn command_line_runs_node_script(command_line: &str) -> bool {
    args_run_node_script(&tokenize_windows_command_line(command_line))
}

#[cfg(any(target_os = "windows", test))]
fn normalize_windows_path(path: &Path) -> String {
    path.to_string_lossy().replace('/', "\\")
}

#[cfg(any(target_os = "windows", test))]
#[derive(Debug, Clone, PartialEq, Eq)]
struct WindowsTarget {
    launch: PathBuf,
    install_root: Option<PathBuf>,
}

#[cfg(any(target_os = "windows", test))]
fn windows_process_matches(row: &WindowsProcessRow, target: &WindowsTarget) -> bool {
    if command_line_runs_node_script(&row.command_line) {
        return false;
    }
    let exe = normalize_windows_path(&row.exe_path);
    let launch = normalize_windows_path(&target.launch);
    if exe.eq_ignore_ascii_case(&launch) {
        return true;
    }
    if let Some(root) = target.install_root.as_deref() {
        let root = normalize_windows_path(root);
        let prefix = if root.ends_with('\\') {
            root
        } else {
            format!("{root}\\")
        };
        if exe
            .get(..prefix.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(&prefix))
        {
            let expected_name = windows_path_file_name(&launch).unwrap_or("Claude.exe");
            if exe
                .rsplit('\\')
                .next()
                .is_some_and(|name| name.eq_ignore_ascii_case(expected_name))
            {
                return true;
            }
        }
    }
    false
}

#[cfg(any(target_os = "windows", test))]
fn squirrel_claude_install_root(executable: &Path) -> Option<PathBuf> {
    let parent = executable.parent()?;
    let parent_name = parent.file_name().and_then(|name| name.to_str());
    if parent_name.is_some_and(|name| name.eq_ignore_ascii_case("AnthropicClaude"))
        || parent.join("Update.exe").is_file()
    {
        return Some(parent.to_path_buf());
    }
    if parent_name.is_some_and(|name| name.to_ascii_lowercase().starts_with("app-")) {
        if let Some(grandparent) = parent.parent() {
            if grandparent.join("Update.exe").is_file()
                || grandparent.join("claude.exe").is_file()
            {
                return Some(grandparent.to_path_buf());
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Pure macOS / Linux helpers (compiled on any host for unit tests)
// ---------------------------------------------------------------------------

#[cfg(any(target_os = "macos", test))]
fn is_macos_bundle(path: &Path) -> bool {
    path.is_dir() && path.join("Contents").join("Info.plist").is_file()
}

#[cfg(any(target_os = "macos", test))]
fn macos_bundle_process_prefixes(bundle: &Path) -> Vec<PathBuf> {
    let mut prefixes = Vec::new();
    let mut push_bundle = |root: &Path| {
        for sub in ["Contents/MacOS", "Contents/Frameworks"] {
            let prefix = root.join(sub);
            if !prefixes.contains(&prefix) {
                prefixes.push(prefix);
            }
        }
    };
    push_bundle(bundle);
    if let Ok(canonical) = std::fs::canonicalize(bundle) {
        push_bundle(&canonical);
    }
    prefixes
}

#[cfg(any(target_os = "macos", test))]
fn parse_ps_pid_and_comm(line: &str) -> Option<(u32, &str)> {
    let trimmed = line.trim_start();
    let split = trimmed.find(char::is_whitespace)?;
    let pid = trimmed[..split].parse::<u32>().ok()?;
    let comm = trimmed[split..].trim();
    (!comm.is_empty()).then_some((pid, comm))
}

#[cfg(any(target_os = "macos", test))]
fn macos_comm_matches_bundle_prefixes(comm: &str, bundle_prefixes: &[PathBuf]) -> bool {
    let path = Path::new(comm.trim());
    bundle_prefixes.iter().any(|prefix| path.starts_with(prefix))
}

#[cfg(any(target_os = "linux", test))]
#[derive(Debug, Clone, PartialEq, Eq)]
struct LinuxTarget {
    launcher: PathBuf,
    executable: PathBuf,
    canonical_launcher: Option<PathBuf>,
}

#[cfg(any(target_os = "linux", test))]
impl LinuxTarget {
    fn from_paths(launcher: PathBuf, executable: PathBuf) -> Self {
        let canonical_launcher = std::fs::canonicalize(&launcher).ok();
        Self {
            launcher,
            executable,
            canonical_launcher,
        }
    }

    fn matches_path(&self, candidate: &Path) -> bool {
        let raw = candidate.to_string_lossy();
        let candidate = match raw.strip_suffix(" (deleted)") {
            Some(stripped) => PathBuf::from(stripped),
            None => candidate.to_path_buf(),
        };
        if candidate == self.executable || candidate == self.launcher {
            return true;
        }
        let Ok(canonical) = std::fs::canonicalize(&candidate) else {
            return false;
        };
        canonical == self.executable
            || self
                .canonical_launcher
                .as_ref()
                .is_some_and(|launcher| &canonical == launcher)
    }
}

#[cfg(target_os = "linux")]
fn linux_proc_matches(pid_dir: &Path, target: &LinuxTarget) -> bool {
    if let Ok(environ) = std::fs::read(pid_dir.join("environ")) {
        if env_selects_node_mode(environ.split(|&byte| byte == 0)) {
            return false;
        }
    }
    if let Ok(exe) = std::fs::read_link(pid_dir.join("exe")) {
        let exe_name = exe.file_name().and_then(|name| name.to_str()).unwrap_or_default();
        if target.matches_path(&exe) {
            return true;
        }
        // Electron / Node main entrypoints (for example Nix wrappers) run under
        // electron/node; the script path is argv[1].
        if matches!(exe_name, "electron" | "node")
            || exe_name.starts_with("electron")
            || exe_name.starts_with("node")
        {
            if let Ok(cmdline) = std::fs::read(pid_dir.join("cmdline")) {
                if let Some(entry) = cmdline
                    .split(|&byte| byte == 0)
                    .nth(1)
                    .and_then(|arg| std::str::from_utf8(arg).ok())
                {
                    if target.matches_path(Path::new(entry)) {
                        return true;
                    }
                }
            }
        }
    }
    if let Ok(environ) = std::fs::read(pid_dir.join("environ")) {
        for entry in environ.split(|&byte| byte == 0) {
            if let Some(appimage) = entry
                .strip_prefix(b"APPIMAGE=")
                .and_then(|value| std::str::from_utf8(value).ok())
            {
                if target.matches_path(Path::new(appimage)) {
                    return true;
                }
            }
        }
    }
    false
}

// ---------------------------------------------------------------------------
// Platform implementations
// ---------------------------------------------------------------------------

#[cfg(target_os = "windows")]
mod platform {
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};

    use super::*;
    use crate::coding::cli_resolver;

    #[derive(Debug, Clone)]
    pub(super) struct Target(WindowsTarget);

    fn product_name(app: DesktopAppId) -> &'static str {
        match app {
            DesktopAppId::ClaudeDesktop => "Claude",
            DesktopAppId::Antigravity => "Antigravity",
        }
    }

    fn exe_name(app: DesktopAppId) -> &'static str {
        match app {
            DesktopAppId::ClaudeDesktop => "Claude.exe",
            DesktopAppId::Antigravity => "Antigravity.exe",
        }
    }

    fn read_windows_uninstall_entries(
        predicate: impl Fn(&str) -> bool,
    ) -> Vec<WindowsUninstallEntry> {
        use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
        use winreg::RegKey;

        let roots = [
            (
                HKEY_CURRENT_USER,
                r"Software\Microsoft\Windows\CurrentVersion\Uninstall",
            ),
            (
                HKEY_LOCAL_MACHINE,
                r"Software\Microsoft\Windows\CurrentVersion\Uninstall",
            ),
            (
                HKEY_LOCAL_MACHINE,
                r"Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall",
            ),
        ];
        let mut entries = Vec::new();
        for (hive, subkey) in roots {
            let Ok(parent) = RegKey::predef(hive).open_subkey(subkey) else {
                continue;
            };
            for key in parent.enum_keys().flatten() {
                let Ok(item) = parent.open_subkey(&key) else {
                    continue;
                };
                let value = |name: &str| item.get_value::<String, _>(name).ok();
                let Some(display_name) = value("DisplayName").filter(|name| predicate(name)) else {
                    continue;
                };
                entries.push(WindowsUninstallEntry {
                    display_name,
                    display_icon: value("DisplayIcon"),
                    install_location: value("InstallLocation"),
                    uninstall_string: value("UninstallString"),
                });
            }
        }
        entries
    }

    fn program_files_roots() -> Vec<PathBuf> {
        ["ProgramFiles", "ProgramFiles(x86)"]
            .into_iter()
            .filter_map(std::env::var_os)
            .filter(|path| !path.is_empty())
            .map(PathBuf::from)
            .collect()
    }

    pub(super) fn find_target(app: DesktopAppId) -> Option<Target> {
        let local_app_data = dirs::data_local_dir()?;
        let mut defaults = Vec::new();
        match app {
            DesktopAppId::ClaudeDesktop => {
                defaults.push(local_app_data.join("AnthropicClaude").join("claude.exe"));
                defaults.push(
                    local_app_data
                        .join("Programs")
                        .join("Claude")
                        .join("Claude.exe"),
                );
                defaults.push(local_app_data.join("Claude").join("Claude.exe"));
                for root in program_files_roots() {
                    defaults.push(root.join("Claude").join("Claude.exe"));
                }
            }
            DesktopAppId::Antigravity => {
                defaults.push(
                    local_app_data
                        .join("Programs")
                        .join("antigravity")
                        .join("Antigravity.exe"),
                );
                defaults.push(
                    local_app_data
                        .join("antigravity")
                        .join("Antigravity.exe"),
                );
                for root in program_files_roots() {
                    defaults.push(root.join("Antigravity").join("Antigravity.exe"));
                }
            }
        }
        let entries = read_windows_uninstall_entries(|name| is_display_name_of(name, product_name(app)));
        let launch = windows_detect_exe(
            product_name(app),
            exe_name(app),
            &entries,
            &defaults,
            |path| path.is_file(),
        )?;
        let install_root = match app {
            DesktopAppId::ClaudeDesktop => squirrel_claude_install_root(&launch),
            DesktopAppId::Antigravity => None,
        };
        Some(Target(WindowsTarget {
            launch,
            install_root,
        }))
    }

    fn matching_pids(app: DesktopAppId, target: &WindowsTarget) -> Result<Vec<u32>, String> {
        let image_name = exe_name(app);
        let script = format!(
            "[Console]::OutputEncoding=[Text.Encoding]::UTF8; \
             Get-CimInstance Win32_Process -Filter \"Name='{image_name}'\" | \
             ForEach-Object {{ [string]$_.ProcessId + '|' + [string]$_.Name + '|' + [string]$_.ExecutablePath + '|' + [string]$_.CommandLine }}"
        );
        let mut command = Command::new("powershell.exe");
        command.args(["-NoProfile", "-NonInteractive", "-Command", &script]);
        cli_resolver::apply_create_no_window(&mut command);
        let output = output_with_timeout(command, PROCESS_SCAN_TIMEOUT)
            .ok_or_else(|| "查询桌面应用进程超时".to_string())?;
        if !output.status.success() {
            return Err(format!(
                "查询桌面应用进程失败（退出码 {:?}）",
                output.status.code()
            ));
        }
        let current_pid = std::process::id();
        Ok(parse_windows_process_rows(&String::from_utf8_lossy(&output.stdout))
            .into_iter()
            .filter(|row| row.pid != current_pid && windows_process_matches(row, target))
            .map(|row| row.pid)
            .collect())
    }

    fn pid_is_alive(pid: u32) -> bool {
        use windows_sys::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
        use windows_sys::Win32::System::Threading::{
            GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };

        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if handle.is_null() {
            return false;
        }
        let mut exit_code = 0u32;
        let ok = unsafe { GetExitCodeProcess(handle, &mut exit_code) };
        unsafe { CloseHandle(handle) };
        ok != 0 && exit_code == STILL_ACTIVE as u32
    }

    fn request_windows_close(process_ids: &[u32]) {
        use windows_sys::Win32::Foundation::{HWND, LPARAM};
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            EnumWindows, GetWindowThreadProcessId, PostMessageW, WM_CLOSE,
        };

        unsafe extern "system" fn close_window(window: HWND, parameter: LPARAM) -> i32 {
            let process_ids = unsafe { &*(parameter as *const Vec<u32>) };
            let mut process_id = 0u32;
            unsafe { GetWindowThreadProcessId(window, &mut process_id) };
            if process_id != 0 && process_ids.contains(&process_id) {
                unsafe { PostMessageW(window, WM_CLOSE, 0, 0) };
            }
            1
        }

        let process_ids = process_ids.to_vec();
        unsafe {
            EnumWindows(
                Some(close_window),
                &process_ids as *const Vec<u32> as LPARAM,
            );
        }
    }

    pub(super) fn is_running(
        app: DesktopAppId,
        target: &Target,
    ) -> Result<bool, String> {
        Ok(!matching_pids(app, &target.0)?.is_empty())
    }

    pub(super) fn stop(
        app: DesktopAppId,
        target: &Target,
        label: &str,
    ) -> Result<bool, String> {
        let mut remaining = matching_pids(app, &target.0)?;
        if remaining.is_empty() {
            return Ok(false);
        }
        request_windows_close(&remaining);
        wait_for_processes_to_exit(
            &mut remaining,
            GRACEFUL_STOP_TIMEOUT,
            pid_is_alive,
            || matching_pids(app, &target.0),
        )?;
        if remaining.is_empty() {
            return Ok(true);
        }

        for &pid in &remaining {
            let mut command = Command::new("taskkill");
            command.args(["/PID", &pid.to_string(), "/T", "/F"]);
            cli_resolver::apply_create_no_window(&mut command);
            let _ = output_with_timeout(command, FORCE_STOP_TIMEOUT);
        }
        wait_for_processes_to_exit(
            &mut remaining,
            FORCE_STOP_TIMEOUT,
            pid_is_alive,
            || matching_pids(app, &target.0),
        )?;
        if remaining.is_empty() {
            Ok(true)
        } else {
            let pids = remaining
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            Err(format!("{label} 未能完全退出（剩余进程 ID：{pids}）"))
        }
    }

    pub(super) fn launch(target: &Target, label: &str) -> Result<(), String> {
        let path: &Path = &target.0.launch;
        if !path.is_file() {
            return Err(format!("{label} 桌面应用的可执行文件已不存在"));
        }
        Command::new(path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map(|_| ())
            .map_err(|error| format!("启动 {label} 失败：{error}"))
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};

    use super::*;

    const MACOS_QUIT_SCRIPT: &str = "on run argv\ntell application (item 1 of argv) to quit\nend run";

    pub(super) type Target = PathBuf;

    pub(super) fn find_target(app: DesktopAppId) -> Option<Target> {
        let bundle_name = match app {
            DesktopAppId::ClaudeDesktop => "Claude.app",
            DesktopAppId::Antigravity => "Antigravity.app",
        };
        let mut candidates = vec![PathBuf::from("/Applications").join(bundle_name)];
        if let Some(home) = dirs::home_dir() {
            candidates.push(home.join("Applications").join(bundle_name));
        }
        candidates.into_iter().find(|bundle| {
            is_macos_bundle(bundle)
                && !bundle
                    .join("Contents")
                    .join("Resources")
                    .join("app")
                    .join("product.json")
                    .is_file()
        })
    }

    fn pid_is_alive(pid: u32) -> bool {
        if pid == 0 {
            return false;
        }
        let result = unsafe { libc::kill(pid as libc::pid_t, 0) };
        result == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }

    fn process_strings(pid: u32) -> Option<Vec<u8>> {
        let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid as libc::c_int];
        let mut read = |buffer: *mut libc::c_void, size: &mut libc::size_t| unsafe {
            libc::sysctl(
                mib.as_mut_ptr(),
                mib.len() as libc::c_uint,
                buffer,
                size,
                std::ptr::null_mut(),
                0,
            ) == 0
        };
        let mut size = 0;
        if !read(std::ptr::null_mut(), &mut size) {
            return None;
        }
        let mut buffer = vec![0u8; size];
        if !read(buffer.as_mut_ptr().cast(), &mut size) {
            return None;
        }
        buffer.truncate(size);
        Some(buffer)
    }

    fn runs_as_node(pid: u32) -> bool {
        process_strings(pid)
            .is_some_and(|strings| env_selects_node_mode(strings.split(|&byte| byte == 0)))
    }

    fn matching_pids(bundle: &Path) -> Result<Vec<u32>, String> {
        let prefixes = macos_bundle_process_prefixes(bundle);
        let output = Command::new("ps")
            .args(["-axo", "pid=,comm="])
            .stdin(Stdio::null())
            .output()
            .map_err(|error| format!("无法列出进程：{error}"))?;
        if !output.status.success() {
            return Err(format!("ps 退出状态异常（{:?}）", output.status.code()));
        }
        let current_pid = std::process::id();
        let stdout = String::from_utf8_lossy(&output.stdout);
        Ok(stdout
            .lines()
            .filter_map(parse_ps_pid_and_comm)
            .filter(|(pid, comm)| {
                *pid != current_pid
                    && macos_comm_matches_bundle_prefixes(comm, &prefixes)
                    && !runs_as_node(*pid)
            })
            .map(|(pid, _)| pid)
            .collect())
    }

    fn matches_pid(bundle: &Path, pid: u32) -> bool {
        let prefixes = macos_bundle_process_prefixes(bundle);
        let Ok(output) = Command::new("ps")
            .args(["-p", &pid.to_string(), "-o", "comm="])
            .stdin(Stdio::null())
            .output()
        else {
            return false;
        };
        if !output.status.success() {
            return false;
        }
        let comm = String::from_utf8_lossy(&output.stdout);
        macos_comm_matches_bundle_prefixes(comm.trim(), &prefixes) && !runs_as_node(pid)
    }

    pub(super) fn is_running(
        _app: DesktopAppId,
        target: &Target,
    ) -> Result<bool, String> {
        Ok(!matching_pids(target)?.is_empty())
    }

    pub(super) fn stop(
        _app: DesktopAppId,
        target: &Target,
        label: &str,
    ) -> Result<bool, String> {
        if !is_macos_bundle(target) {
            return Err(format!("{label} 应用包已不存在"));
        }
        let mut remaining = matching_pids(target)?;
        if remaining.is_empty() {
            return Ok(false);
        }

        let _ = Command::new("osascript")
            .arg("-e")
            .arg(MACOS_QUIT_SCRIPT)
            .arg(target)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        wait_for_processes_to_exit(
            &mut remaining,
            GRACEFUL_STOP_TIMEOUT,
            pid_is_alive,
            || matching_pids(target),
        )?;
        if remaining.is_empty() {
            return Ok(true);
        }

        for &pid in &remaining {
            if matches_pid(target, pid) {
                unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
            }
        }
        wait_for_processes_to_exit(
            &mut remaining,
            Duration::from_secs(2),
            pid_is_alive,
            || matching_pids(target),
        )?;
        if remaining.is_empty() {
            return Ok(true);
        }

        for &pid in &remaining {
            if matches_pid(target, pid) {
                unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
            }
        }
        wait_for_processes_to_exit(
            &mut remaining,
            Duration::from_secs(3),
            pid_is_alive,
            || matching_pids(target),
        )?;
        if remaining.is_empty() {
            Ok(true)
        } else {
            let pids = remaining
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            Err(format!("{label} 未能完全退出（剩余进程 ID：{pids}）"))
        }
    }

    pub(super) fn launch(target: &Target, label: &str) -> Result<(), String> {
        if !is_macos_bundle(target) {
            return Err(format!("{label} 应用包已不存在"));
        }
        let status = Command::new("open")
            .arg(target)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|error| format!("启动 {label} 失败：{error}"))?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("启动 {label} 失败（退出码 {:?}）", status.code()))
        }
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};

    use super::*;

    #[derive(Debug, Clone)]
    pub(super) struct Target(LinuxTarget);

    fn is_executable_file(path: &Path) -> bool {
        path.metadata()
            .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
    }

    pub(super) fn find_target(app: DesktopAppId) -> Option<Target> {
        let candidates: &[&str] = match app {
            DesktopAppId::ClaudeDesktop => &["/opt/Claude/claude", "/opt/claude-desktop/claude"],
            DesktopAppId::Antigravity => &[
                "/opt/Antigravity/antigravity",
                "/usr/bin/antigravity",
                "/usr/local/bin/antigravity",
            ],
        };
        for candidate in candidates {
            let launcher = PathBuf::from(candidate);
            if !is_executable_file(&launcher) {
                continue;
            }
            let executable = std::fs::canonicalize(&launcher).unwrap_or_else(|_| launcher.clone());
            if executable.parent().is_some_and(is_vscode_ide) || launcher.parent().is_some_and(is_vscode_ide) {
                continue;
            }
            return Some(Target(LinuxTarget::from_paths(launcher, executable)));
        }
        None
    }

    fn pid_is_alive(pid: u32) -> bool {
        if pid == 0 {
            return false;
        }
        let result = unsafe { libc::kill(pid as libc::pid_t, 0) };
        result == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }

    fn matching_pids(target: &LinuxTarget) -> Result<Vec<u32>, String> {
        let entries = std::fs::read_dir("/proc").map_err(|error| format!("无法读取 /proc：{error}"))?;
        let current_pid = std::process::id();
        let mut pids = Vec::new();
        for entry in entries.flatten() {
            let Some(pid) = entry
                .file_name()
                .to_str()
                .and_then(|name| name.parse::<u32>().ok())
            else {
                continue;
            };
            if pid != current_pid && linux_proc_matches(&entry.path(), target) {
                pids.push(pid);
            }
        }
        Ok(pids)
    }

    fn matches_pid(target: &LinuxTarget, pid: u32) -> bool {
        linux_proc_matches(&PathBuf::from(format!("/proc/{pid}")), target)
    }

    pub(super) fn is_running(
        _app: DesktopAppId,
        target: &Target,
    ) -> Result<bool, String> {
        Ok(!matching_pids(&target.0)?.is_empty())
    }

    pub(super) fn stop(
        _app: DesktopAppId,
        target: &Target,
        label: &str,
    ) -> Result<bool, String> {
        let mut remaining = matching_pids(&target.0)?;
        if remaining.is_empty() {
            return Ok(false);
        }
        for &pid in &remaining {
            if matches_pid(&target.0, pid) {
                unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
            }
        }
        wait_for_processes_to_exit(
            &mut remaining,
            GRACEFUL_STOP_TIMEOUT,
            pid_is_alive,
            || matching_pids(&target.0),
        )?;
        if remaining.is_empty() {
            return Ok(true);
        }

        for &pid in &remaining {
            if matches_pid(&target.0, pid) {
                unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
            }
        }
        wait_for_processes_to_exit(
            &mut remaining,
            FORCE_STOP_TIMEOUT,
            pid_is_alive,
            || matching_pids(&target.0),
        )?;
        if remaining.is_empty() {
            Ok(true)
        } else {
            let pids = remaining
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            Err(format!("{label} 未能完全退出（剩余进程 ID：{pids}）"))
        }
    }

    pub(super) fn launch(target: &Target, label: &str) -> Result<(), String> {
        if !is_executable_file(&target.0.launcher) {
            return Err(format!("{label} 桌面应用的可执行文件已不存在"));
        }
        // Detach from our process group so the relaunched app survives AI
        // Toolbox exiting.
        Command::new("setsid")
            .arg(&target.0.launcher)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map(|_| ())
            .map_err(|error| format!("启动 {label} 失败：{error}"))
    }
}

#[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
mod platform {
    use super::*;

    pub(super) type Target = ();

    pub(super) fn find_target(_app: DesktopAppId) -> Option<Target> {
        None
    }

    pub(super) fn is_running(_app: DesktopAppId, _target: &Target) -> Result<bool, String> {
        Ok(false)
    }

    pub(super) fn stop(
        _app: DesktopAppId,
        _target: &Target,
        _label: &str,
    ) -> Result<bool, String> {
        Ok(false)
    }

    pub(super) fn launch(_target: &Target, _label: &str) -> Result<(), String> {
        Err("当前平台不支持桌面应用控制".to_string())
    }
}

fn status_blocking(app_id: &str) -> Result<DesktopAppStatus, String> {
    let Some(app) = DesktopAppId::parse(app_id) else {
        return Ok(DesktopAppStatus {
            supported: false,
            installed: false,
            running: false,
        });
    };
    if !cfg!(any(
        target_os = "windows",
        target_os = "macos",
        target_os = "linux"
    )) {
        return Ok(DesktopAppStatus {
            supported: false,
            installed: false,
            running: false,
        });
    }
    let target = platform::find_target(app);
    let installed = target.is_some();
    let running = match target.as_ref() {
        Some(target) => platform::is_running(app, target)?,
        None => false,
    };
    Ok(DesktopAppStatus {
        supported: true,
        installed,
        running,
    })
}

fn restart_blocking(app_id: &str) -> Result<(), String> {
    let Some(app) = DesktopAppId::parse(app_id) else {
        return Err(format!("不支持的桌面应用：{app_id}"));
    };
    if !cfg!(any(
        target_os = "windows",
        target_os = "macos",
        target_os = "linux"
    )) {
        return Err("当前平台不支持桌面应用控制".to_string());
    }
    let label = app.display_name();
    let target = platform::find_target(app)
        .ok_or_else(|| format!("未检测到已安装的 {label} 桌面应用"))?;
    platform::stop(app, &target, label)?;
    platform::launch(&target, label)
}

/// Whether `app_id` is installed and running on this machine.
#[ai_toolbox_rpc_macros::command]
pub async fn get_desktop_app_status(app_id: String) -> Result<DesktopAppStatus, String> {
    tokio::task::spawn_blocking(move || status_blocking(&app_id))
        .await
        .map_err(|error| format!("查询桌面应用状态任务失败：{error}"))?
}

/// Gracefully quit `app_id` (terminating after a timeout) and launch it again.
#[ai_toolbox_rpc_macros::command]
pub async fn restart_desktop_app(app_id: String) -> Result<(), String> {
    tokio::task::spawn_blocking(move || restart_blocking(&app_id))
        .await
        .map_err(|error| format!("重启桌面应用任务失败：{error}"))?
}

/// Blocking variant used by other backend modules (for example the Antigravity
/// account switch path) that already run on a blocking worker.
pub fn restart_desktop_app_blocking(app_id: &str) -> Result<(), String> {
    restart_blocking(app_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_name_matches_the_product_with_or_without_version() {
        for name in ["Claude", "Claude Desktop", "Claude 1.2.3", "Claude v1.2.3"] {
            assert!(is_display_name_of(name, "Claude"), "{name}");
        }
        for name in ["Claude Code", "ClaudeX", ""] {
            assert!(!is_display_name_of(name, "Claude"), "{name}");
        }
        for name in ["Antigravity", "Antigravity Desktop", "Antigravity 2.0.1"] {
            assert!(is_display_name_of(name, "Antigravity"), "{name}");
        }
        for name in ["Antigravity IDE", "Antigravity CLI"] {
            assert!(!is_display_name_of(name, "Antigravity"), "{name}");
        }
    }

    #[test]
    fn windows_uninstall_entry_candidates_are_ordered_and_filtered() {
        let entry = WindowsUninstallEntry {
            display_icon: Some(r#""D:\Apps\Claude\Claude.exe",0"#.to_string()),
            install_location: Some(r#""D:\Install\Claude""#.to_string()),
            uninstall_string: Some(r#""D:\Uninstall\Claude\Uninstall.exe" /S"#.to_string()),
            ..Default::default()
        };
        assert_eq!(
            windows_uninstall_exe_candidates(&entry, "Claude.exe"),
            vec![
                PathBuf::from(r"D:\Apps\Claude\Claude.exe"),
                PathBuf::from(r"D:\Install\Claude\Claude.exe"),
                PathBuf::from(r"D:\Uninstall\Claude\Claude.exe"),
            ]
        );

        let other_icon = WindowsUninstallEntry {
            display_icon: Some(r#""D:\Icon\Other.exe",0"#.to_string()),
            install_location: Some(r"D:\Install\Claude".to_string()),
            ..Default::default()
        };
        assert_eq!(
            windows_uninstall_exe_candidates(&other_icon, "Claude.exe"),
            vec![PathBuf::from(r"D:\Install\Claude\Claude.exe")]
        );
    }

    #[test]
    fn windows_detection_skips_invalid_and_ide_entries() {
        let entries = vec![
            WindowsUninstallEntry {
                display_name: "Claude Code".to_string(),
                install_location: Some(r"C:\Tools\Claude".to_string()),
                ..Default::default()
            },
            WindowsUninstallEntry {
                display_name: "Antigravity IDE".to_string(),
                install_location: Some(r"C:\IDE\Antigravity".to_string()),
                ..Default::default()
            },
        ];
        let defaults = vec![
            PathBuf::from(r"C:\Users\me\AppData\Local\Programs\Claude\Claude.exe"),
        ];
        let found = windows_detect_exe("Claude", "Claude.exe", &entries, &defaults, |path| {
            path == Path::new(r"C:\Users\me\AppData\Local\Programs\Claude\Claude.exe")
        });
        assert_eq!(
            found,
            Some(PathBuf::from(
                r"C:\Users\me\AppData\Local\Programs\Claude\Claude.exe"
            ))
        );

        // An IDE install whose directory carries resources/app/product.json is
        // never accepted, even when the executable exists.
        let ide_dir = tempfile::tempdir().unwrap();
        let marker = ide_dir.path().join("resources").join("app").join("product.json");
        std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
        std::fs::write(&marker, "{}").unwrap();
        let ide_entry = WindowsUninstallEntry {
            display_name: "Antigravity".to_string(),
            install_location: Some(ide_dir.path().to_string_lossy().to_string()),
            ..Default::default()
        };
        let ide_defaults = vec![ide_dir.path().join("Antigravity.exe")];
        let result = windows_detect_exe(
            "Antigravity",
            "Antigravity.exe",
            &[ide_entry],
            &ide_defaults,
            |_| true,
        );
        assert!(result.is_none());
    }

    #[test]
    fn macos_bundle_requires_info_plist() {
        let dir = tempfile::tempdir().unwrap();
        let empty_bundle = dir.path().join("Empty.app");
        std::fs::create_dir_all(empty_bundle.join("Contents")).unwrap();
        assert!(!is_macos_bundle(&empty_bundle));

        let bundle = dir.path().join("Claude.app");
        std::fs::create_dir_all(bundle.join("Contents")).unwrap();
        std::fs::write(bundle.join("Contents").join("Info.plist"), "").unwrap();
        assert!(is_macos_bundle(&bundle));
        assert!(!macos_bundle_process_prefixes(&bundle).is_empty());
    }

    #[test]
    fn windows_process_rows_parse_powershell_output() {
        let output = "1234|Claude.exe|C:\\Users\\me\\AppData\\Local\\AnthropicClaude\\app-1.2.3\\Claude.exe|\"C:\\...\\Claude.exe\" --type=renderer | extra\r\nnot a row\r\n";
        let rows = parse_windows_process_rows(output);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].pid, 1234);
        assert_eq!(rows[0].image_name, "Claude.exe");
        assert_eq!(
            rows[0].exe_path,
            PathBuf::from(r"C:\Users\me\AppData\Local\AnthropicClaude\app-1.2.3\Claude.exe")
        );
        assert!(rows[0].command_line.contains("--type=renderer"));
    }

    #[test]
    fn windows_node_script_command_lines_are_not_desktop_processes() {
        let target = WindowsTarget {
            launch: PathBuf::from(r"C:\Programs\Antigravity\Antigravity.exe"),
            install_root: None,
        };
        let desktop = WindowsProcessRow {
            pid: 10,
            image_name: "Antigravity.exe".to_string(),
            exe_path: target.launch.clone(),
            command_line: r#""C:\Programs\Antigravity\Antigravity.exe" --type=renderer --user-data-dir=C:\Users\me\AppData\Roaming\Antigravity"#.to_string(),
        };
        assert!(windows_process_matches(&desktop, &target));

        let node_script = WindowsProcessRow {
            command_line: r#""C:\Programs\Antigravity\Antigravity.exe" --expose-internals C:\work\server.js --port=3000"#.to_string(),
            ..desktop.clone()
        };
        assert!(!windows_process_matches(&node_script, &target));

        let node_script_2 = WindowsProcessRow {
            command_line: r#""C:\Programs\Antigravity\Antigravity.exe" "C:\app.asar\subprocess\Runner.MJS""#.to_string(),
            ..desktop.clone()
        };
        assert!(!windows_process_matches(&node_script_2, &target));

        let other_exe = WindowsProcessRow {
            exe_path: PathBuf::from(r"C:\Users\me\.local\bin\claude.exe"),
            command_line: r#""C:\Users\me\.local\bin\claude.exe" --version"#.to_string(),
            ..desktop
        };
        assert!(!windows_process_matches(&other_exe, &target));
    }

    #[test]
    fn windows_squirrel_root_matches_versioned_claude_process() {
        let target = WindowsTarget {
            launch: PathBuf::from(r"C:\Users\me\AppData\Local\AnthropicClaude\claude.exe"),
            install_root: Some(PathBuf::from(
                r"C:\Users\me\AppData\Local\AnthropicClaude",
            )),
        };
        let versioned = WindowsProcessRow {
            pid: 20,
            image_name: "Claude.exe".to_string(),
            exe_path: PathBuf::from(
                r"C:\Users\me\AppData\Local\AnthropicClaude\app-1.2.3\Claude.exe",
            ),
            command_line: String::new(),
        };
        assert!(windows_process_matches(&versioned, &target));

        let other_dir = WindowsProcessRow {
            exe_path: PathBuf::from(r"C:\Users\me\AppData\Local\Other\Claude.exe"),
            ..versioned
        };
        assert!(!windows_process_matches(&other_dir, &target));
    }

    #[test]
    fn node_mode_is_read_from_the_environment() {
        let env = |entries: &[&'static str]| {
            env_selects_node_mode(entries.iter().map(|entry| entry.as_bytes()))
        };
        assert!(env(&["PATH=/usr/bin", "ELECTRON_RUN_AS_NODE=1"]));
        assert!(!env(&["ELECTRON_RUN_AS_NODE="]));
        assert!(!env(&["PATH=/usr/bin", "NOT_ELECTRON_RUN_AS_NODE=1"]));
    }

    #[test]
    fn macos_ps_rows_match_only_the_bundle_processes() {
        let prefixes = vec![
            PathBuf::from("/Applications/Claude.app/Contents/MacOS"),
            PathBuf::from("/Applications/Claude.app/Contents/Frameworks"),
        ];
        assert!(macos_comm_matches_bundle_prefixes(
            "/Applications/Claude.app/Contents/MacOS/Claude",
            &prefixes
        ));
        assert!(macos_comm_matches_bundle_prefixes(
            "/Applications/Claude.app/Contents/Frameworks/Claude Helper (Renderer).app/Contents/MacOS/Claude Helper (Renderer)",
            &prefixes
        ));
        assert!(!macos_comm_matches_bundle_prefixes(
            "/usr/local/bin/claude",
            &prefixes
        ));
        assert_eq!(
            parse_ps_pid_and_comm("  412 /Applications/Claude.app/Contents/MacOS/Claude"),
            Some((412, "/Applications/Claude.app/Contents/MacOS/Claude"))
        );
        assert_eq!(parse_ps_pid_and_comm("garbage"), None);
    }

    #[test]
    fn only_rescans_when_tracked_pids_exit_and_follows_replacements() {
        use std::cell::RefCell;
        use std::collections::VecDeque;

        let scans = RefCell::new(VecDeque::from([Ok(vec![25]), Ok(vec![])]));
        let alive_checks = RefCell::new(Vec::new());
        let mut tracked = vec![21, 22];
        wait_for_processes_to_exit(
            &mut tracked,
            Duration::from_millis(200),
            |pid| {
                alive_checks.borrow_mut().push(pid);
                // Only the first check answers "still alive"; every later check
                // reports exited so the tracker rescans and follows pid 25.
                alive_checks.borrow().len() == 1
            },
            || scans.borrow_mut().pop_front().expect("unexpected full scan"),
        )
        .unwrap();
        assert!(tracked.is_empty());
        assert_eq!(*alive_checks.borrow(), [21, 22, 21, 25]);
        assert!(scans.borrow().is_empty());
    }

    #[test]
    fn linux_target_matches_canonical_and_deleted_executable_paths() {
        let dir = tempfile::tempdir().unwrap();
        let launcher = dir.path().join("antigravity");
        std::fs::write(&launcher, b"stub").unwrap();
        let executable = std::fs::canonicalize(&launcher).unwrap();
        let target = LinuxTarget::from_paths(launcher.clone(), executable);
        assert!(target.matches_path(&launcher));
        let deleted = PathBuf::from(format!("{} (deleted)", launcher.to_string_lossy()));
        assert!(target.matches_path(&deleted));
        assert!(!target.matches_path(Path::new("/usr/bin/not-antigravity")));
    }

    #[test]
    fn wait_propagates_scan_errors_and_leaves_fresh_pids() {
        use std::cell::RefCell;
        use std::collections::VecDeque;

        let scans = RefCell::new(VecDeque::from([
            Ok(vec![32]),
            Err("scan failed".to_string()),
        ]));
        let mut tracked = vec![31];
        wait_for_processes_to_exit(
            &mut tracked,
            Duration::ZERO,
            |_| false,
            || scans.borrow_mut().pop_front().expect("unexpected full scan"),
        )
        .unwrap();
        assert_eq!(tracked, [32]);
        let error = wait_for_processes_to_exit(
            &mut tracked,
            Duration::ZERO,
            |_| false,
            || scans.borrow_mut().pop_front().expect("unexpected full scan"),
        )
        .unwrap_err();
        assert_eq!(error, "scan failed");
    }
}
