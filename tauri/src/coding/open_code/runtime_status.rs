//! OpenCode local runtime awareness.
//!
//! OpenCode 2.x can keep a background shared service alive after its window
//! closes, and the Electron desktop app (Prod / Beta / Dev channels) embeds the
//! CLI and loads its config at startup. Both read the same config files AI
//! Toolbox writes, so a running holder must be restarted for a freshly applied
//! provider to take effect.
//!
//! Two kinds of local holder are detected (WSL processes are out of scope):
//!
//! 1. `Service`: the OpenCode 2.x background service, probed with
//!    `opencode service status`. Older 1.x CLIs do not know the `service`
//!    subcommand and fail or print help text; those outputs are ignored.
//! 2. `DesktopApp`: the OpenCode Electron desktop client across the Prod / Beta
//!    / Dev channels (upstream `packages/desktop/electron-builder.config.ts`).

use std::path::Path;
#[cfg(any(target_os = "windows", target_os = "linux", test))]
use std::path::PathBuf;
use std::time::Duration;

use crate::coding::cli_resolver;

/// A single status probe; a slow answer means the service is wedged.
const SERVICE_PROBE_TIMEOUT: Duration = Duration::from_secs(10);
const SERVICE_RESTART_TIMEOUT: Duration = Duration::from_secs(60);
/// How long to wait for desktop app processes to exit after termination.
/// Mirrors the Codex daemon restart budget: long enough for an Electron app to
/// tear down, short enough that a wedged process fails visibly.
#[cfg(target_os = "windows")]
const DESKTOP_APP_EXIT_TIMEOUT: Duration = Duration::from_secs(8);
const DESKTOP_APP_POLL_INTERVAL: Duration = Duration::from_millis(250);

/// Which kind of local process is holding the OpenCode runtime config.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum OpenCodeConfigHolder {
    /// The OpenCode 2.x background shared service (`opencode service`).
    Service,
    /// The OpenCode Electron desktop app (any release channel).
    DesktopApp,
}

#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenCodeRuntimeStatus {
    /// True when at least one holder is running.
    pub running: bool,
    /// Every holder found, in a stable order (service first).
    pub holders: Vec<OpenCodeConfigHolder>,
    /// Service URL reported by `opencode service status`, when it answered.
    pub service_url: Option<String>,
}

impl OpenCodeRuntimeStatus {
    fn from_holders(holders: Vec<OpenCodeConfigHolder>, service_url: Option<String>) -> Self {
        Self {
            running: !holders.is_empty(),
            holders,
            service_url,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg(any(target_os = "windows", target_os = "macos", test))]
enum DesktopChannel {
    Prod,
    Beta,
    Dev,
}

#[cfg(any(target_os = "windows", target_os = "macos", test))]
impl DesktopChannel {
    #[cfg(any(target_os = "macos", test))]
    fn bundle_id(self) -> &'static str {
        match self {
            Self::Prod => "ai.opencode.desktop",
            Self::Beta => "ai.opencode.desktop.beta",
            Self::Dev => "ai.opencode.desktop.dev",
        }
    }
}

#[cfg(any(target_os = "windows", test))]
const WINDOWS_DESKTOP_IMAGES: [&str; 3] = [
    "OpenCode.exe",
    "OpenCode Beta.exe",
    "OpenCode Dev.exe",
];

#[cfg(any(target_os = "macos", test))]
const MACOS_DESKTOP_PROCESS_NAMES: [&str; 3] = ["OpenCode", "OpenCode Beta", "OpenCode Dev"];

#[cfg(any(target_os = "linux", test))]
const LINUX_DESKTOP_PROCESS_NAMES: [&str; 4] = [
    "ai.opencode.desktop",
    "opencode-desktop",
    "ai.opencode.desktop.beta",
    "ai.opencode.desktop.dev",
];

/// Launch targets captured before terminating desktop apps so they can be
/// relaunched reliably once the runtime restart is done.
#[derive(Debug, Default)]
struct DesktopLaunchTargets {
    #[cfg(any(target_os = "windows", target_os = "linux"))]
    executables: Vec<PathBuf>,
    #[cfg(target_os = "macos")]
    bundle_ids: Vec<String>,
    /// Images that were running but had no resolvable executable to relaunch.
    #[cfg(target_os = "windows")]
    unresolved: Vec<String>,
}

/// Pull the service URL out of `opencode service status` stdout. Anything that
/// is empty, `stopped`, or not an HTTP(S) URL (for example help text printed by
/// an older CLI) yields `None`.
fn parse_service_status_url(output: &str) -> Option<String> {
    let trimmed = output.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("stopped") {
        return None;
    }
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        Some(trimmed.to_string())
    } else {
        None
    }
}

fn output_text(output: &std::process::Output) -> String {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let combined = if stdout.trim().is_empty() {
        stderr.to_string()
    } else {
        stdout.to_string()
    };
    combined.trim().to_string()
}

/// Run `opencode service <arguments>` with a timeout and kill-on-drop.
async fn run_service_subcommand(
    program: &Path,
    arguments: &[&str],
    timeout: Duration,
) -> Result<std::process::Output, String> {
    let mut command = cli_resolver::build_local_tokio_command(program);
    command.arg("service").args(arguments);
    command.kill_on_drop(true);

    match tokio::time::timeout(timeout, command.output()).await {
        Ok(Ok(output)) => Ok(output),
        Ok(Err(error)) => Err(format!(
            "无法执行 `opencode service {}`: {error}",
            arguments.join(" ")
        )),
        Err(_) => Err(format!(
            "`opencode service {}` 超时（{}s）",
            arguments.join(" "),
            timeout.as_secs()
        )),
    }
}

/// Probe the OpenCode 2.x background service. A missing CLI or an older CLI
/// that does not understand `service status` is not an error.
async fn probe_service_url() -> Option<String> {
    let program = cli_resolver::resolve_local_cli_by_command_name("opencode")?;
    let output = run_service_subcommand(&program.path, &["status"], SERVICE_PROBE_TIMEOUT)
        .await
        .ok()?;
    if !output.status.success() {
        return None;
    }
    parse_service_status_url(&String::from_utf8_lossy(&output.stdout))
}

async fn restart_service() -> Result<(), String> {
    let program = cli_resolver::resolve_local_cli_by_command_name("opencode")
        .map(|program| program.path)
        .ok_or_else(|| cli_resolver::local_cli_missing_hint("opencode"))?;
    let output =
        run_service_subcommand(&program, &["restart"], SERVICE_RESTART_TIMEOUT).await?;
    if output.status.success() {
        Ok(())
    } else {
        let detail = output_text(&output);
        Err(if detail.is_empty() {
            format!(
                "OpenCode 后台服务重启失败（退出码 {:?}）",
                output.status.code()
            )
        } else {
            format!("OpenCode 后台服务重启失败：{detail}")
        })
    }
}

// ---------------------------------------------------------------------------
// Desktop app detection helpers (pure, testable on any host)
// ---------------------------------------------------------------------------

/// Map a Windows desktop image name to its release channel.
#[cfg(any(target_os = "windows", test))]
fn desktop_channel_for_image(image_name: &str) -> Option<DesktopChannel> {
    match image_name.to_ascii_lowercase().as_str() {
        "opencode.exe" => Some(DesktopChannel::Prod),
        "opencode beta.exe" => Some(DesktopChannel::Beta),
        "opencode dev.exe" => Some(DesktopChannel::Dev),
        _ => None,
    }
}

/// Whether a Windows executable is the real Electron desktop client.
///
/// Windows image-name matching is case-insensitive, and the `opencode.exe` CLI
/// shipped by `@opencode/cli` shares the Prod desktop image name. Requiring the
/// sibling `resources/app.asar` (only present in electron-builder packages)
/// separates the desktop client from the bare CLI binary.
#[cfg(any(target_os = "windows", test))]
fn is_windows_desktop_executable(exe_path: &Path) -> bool {
    let Some(file_name) = exe_path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    if desktop_channel_for_image(file_name).is_none() || !exe_path.is_file() {
        return false;
    }
    let Some(parent) = exe_path.parent() else {
        return false;
    };
    parent.join("resources").join("app.asar").is_file()
}

/// Parse `Get-CimInstance` rows formatted as `ProcessId|Name|ExecutablePath`.
#[cfg(any(target_os = "windows", test))]
fn parse_windows_process_rows(output: &str) -> Vec<(u32, String, PathBuf)> {
    output
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty() {
                return None;
            }
            let mut parts = line.splitn(3, '|');
            let pid = parts.next()?.trim().parse::<u32>().ok()?;
            let image_name = parts.next()?.trim();
            let exe_path = parts.next()?.trim();
            if image_name.is_empty() || exe_path.is_empty() {
                return None;
            }
            Some((pid, image_name.to_string(), PathBuf::from(exe_path)))
        })
        .collect()
}

/// A running Windows process confirmed to be the Electron desktop client.
#[cfg(any(target_os = "windows", test))]
#[derive(Debug, Clone, PartialEq, Eq)]
struct WindowsDesktopProcess {
    pid: u32,
    image_name: String,
    exe_path: PathBuf,
}

#[cfg(any(target_os = "windows", test))]
fn parse_windows_desktop_processes(output: &str) -> Vec<WindowsDesktopProcess> {
    parse_windows_process_rows(output)
        .into_iter()
        .filter(|(_, _, exe_path)| is_windows_desktop_executable(exe_path))
        .map(|(pid, image_name, exe_path)| WindowsDesktopProcess {
            pid,
            image_name,
            exe_path,
        })
        .collect()
}

/// Map a macOS / Linux process name to its release channel. Linux Prod also
/// covers the historical Electron 42 compatibility name `opencode-desktop`.
#[cfg(any(target_os = "macos", test))]
fn desktop_channel_for_process_name(process_name: &str) -> Option<DesktopChannel> {
    match process_name {
        "OpenCode" | "ai.opencode.desktop" | "opencode-desktop" => Some(DesktopChannel::Prod),
        "OpenCode Beta" | "ai.opencode.desktop.beta" => Some(DesktopChannel::Beta),
        "OpenCode Dev" | "ai.opencode.desktop.dev" => Some(DesktopChannel::Dev),
        _ => None,
    }
}

/// Known NSIS install locations for one Windows desktop channel, in priority
/// order. Callers pick the first path that passes `is_windows_desktop_executable`
/// so two Prod installs never launch at once.
#[cfg(any(target_os = "windows", test))]
fn windows_fallback_install_path_for_channel(
    local_app_data: &Path,
    channel: DesktopChannel,
) -> Vec<PathBuf> {
    match channel {
        DesktopChannel::Prod => vec![
            local_app_data
                .join("Programs")
                .join("OpenCode")
                .join("OpenCode.exe"),
            local_app_data.join("OpenCode").join("OpenCode.exe"),
        ],
        DesktopChannel::Beta => vec![local_app_data
            .join("Programs")
            .join("OpenCode Beta")
            .join("OpenCode Beta.exe")],
        DesktopChannel::Dev => vec![local_app_data
            .join("Programs")
            .join("OpenCode Dev")
            .join("OpenCode Dev.exe")],
    }
}

#[cfg(any(target_os = "windows", test))]
fn resolve_windows_fallback_launch_path(
    local_app_data: &Path,
    channel: DesktopChannel,
) -> Option<PathBuf> {
    windows_fallback_install_path_for_channel(local_app_data, channel)
        .into_iter()
        .find(|path| is_windows_desktop_executable(path))
}

#[cfg(any(target_os = "windows", target_os = "linux", test))]
fn dedupe_paths(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut seen = std::collections::HashSet::new();
    paths
        .into_iter()
        .filter(|path| {
            #[cfg(target_os = "windows")]
            let key = path.to_string_lossy().to_ascii_lowercase();
            #[cfg(not(target_os = "windows"))]
            let key = path.to_string_lossy().into_owned();
            seen.insert(key)
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Per-platform detection and restart
// ---------------------------------------------------------------------------

/// Run a short-lived external command with a timeout, killing it on expiry.
#[cfg(any(target_os = "windows", target_os = "macos"))]
fn output_with_timeout(
    mut command: std::process::Command,
    timeout: Duration,
) -> Option<std::process::Output> {
    use std::io::Read as _;

    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    let mut child = command.spawn().ok()?;
    let deadline = std::time::Instant::now() + timeout;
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
            Ok(None) if std::time::Instant::now() < deadline => {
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

#[cfg(target_os = "windows")]
fn running_windows_desktop_processes() -> Vec<WindowsDesktopProcess> {
    use std::process::Command;

    let name_filter = WINDOWS_DESKTOP_IMAGES
        .iter()
        .map(|image_name| format!("Name='{image_name}'"))
        .collect::<Vec<_>>()
        .join(" OR ");
    let script = format!(
        "[Console]::OutputEncoding=[Text.Encoding]::UTF8; \
         Get-CimInstance Win32_Process -Filter \"{name_filter}\" | \
         ForEach-Object {{ [string]$_.ProcessId + '|' + $_.Name + '|' + $_.ExecutablePath }}"
    );
    let mut command = Command::new("powershell.exe");
    command.args(["-NoProfile", "-NonInteractive", "-Command", &script]);
    cli_resolver::apply_create_no_window(&mut command);
    let Some(output) = output_with_timeout(command, Duration::from_secs(8)) else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    parse_windows_desktop_processes(&String::from_utf8_lossy(&output.stdout))
}

#[cfg(target_os = "windows")]
fn desktop_app_running() -> bool {
    !running_windows_desktop_processes().is_empty()
}

#[cfg(target_os = "macos")]
fn unix_process_running(process_name: &str) -> bool {
    use std::process::Command;

    let mut command = Command::new("pgrep");
    command.args(["-x", process_name]);
    output_with_timeout(command, Duration::from_secs(2))
        .is_some_and(|output| output.status.success() && !output.stdout.is_empty())
}

#[cfg(target_os = "macos")]
fn running_desktop_processes() -> Vec<&'static str> {
    MACOS_DESKTOP_PROCESS_NAMES
        .iter()
        .copied()
        .filter(|process_name| unix_process_running(process_name))
        .collect()
}

#[cfg(target_os = "macos")]
fn desktop_app_running() -> bool {
    !running_desktop_processes().is_empty()
}

/// Whether a Linux executable path belongs to the OpenCode Electron desktop
/// client. Matching `/proc/<pid>/exe` avoids `/proc/<pid>/comm`'s 15-byte
/// truncation, which hides `ai.opencode.desktop` (19 bytes) from `pgrep -x`.
#[cfg(any(target_os = "linux", test))]
fn linux_desktop_exe_matches(exe_path: &Path) -> bool {
    let Some(file_name) = exe_path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    let file_name = file_name.strip_suffix(" (deleted)").unwrap_or(file_name);
    LINUX_DESKTOP_PROCESS_NAMES.contains(&file_name)
}

#[cfg(target_os = "linux")]
fn running_linux_desktop_processes() -> Vec<(u32, PathBuf)> {
    let current_pid = std::process::id();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    let mut processes = Vec::new();
    for entry in entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        if pid == current_pid {
            continue;
        }
        let Ok(exe_path) = std::fs::read_link(format!("/proc/{pid}/exe")) else {
            continue;
        };
        if linux_desktop_exe_matches(&exe_path) {
            processes.push((pid, exe_path));
        }
    }
    processes
}

#[cfg(target_os = "linux")]
fn desktop_app_running() -> bool {
    !running_linux_desktop_processes().is_empty()
}

#[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
fn desktop_app_running() -> bool {
    false
}

/// Every local process currently holding the OpenCode runtime config.
#[ai_toolbox_rpc_macros::command]
pub async fn get_opencode_runtime_status() -> Result<OpenCodeRuntimeStatus, String> {
    let mut holders = Vec::new();
    let mut service_url = None;

    if let Some(url) = probe_service_url().await {
        holders.push(OpenCodeConfigHolder::Service);
        service_url = Some(url);
    }

    let desktop_running = tokio::task::spawn_blocking(desktop_app_running)
        .await
        .unwrap_or(false);
    if desktop_running {
        holders.push(OpenCodeConfigHolder::DesktopApp);
    }

    Ok(OpenCodeRuntimeStatus::from_holders(holders, service_url))
}

/// Restart whatever is holding the OpenCode runtime config so it reloads what
/// AI Toolbox just wrote.
///
/// Ordering matters: desktop launch targets are captured and the apps are
/// stopped first (holding the config files), then the background service is
/// restarted, then the desktop apps are relaunched. A desktop app that fails to
/// exit aborts the whole restart — a half-dead single-instance Electron app
/// must never be relaunched. A failed service restart still relaunches the
/// desktop apps before returning the aggregated error.
#[ai_toolbox_rpc_macros::command]
pub async fn restart_opencode_runtime() -> Result<(), String> {
    let status = get_opencode_runtime_status().await?;
    if status.holders.is_empty() {
        return Ok(());
    }

    let mut failures = Vec::new();
    let mut desktop_targets = None;

    if status.holders.contains(&OpenCodeConfigHolder::DesktopApp) {
        let targets = tokio::task::spawn_blocking(stop_desktop_apps)
            .await
            .map_err(|error| format!("重启 OpenCode 客户端任务失败: {error}"))??;
        desktop_targets = Some(targets);
    }

    if status.holders.contains(&OpenCodeConfigHolder::Service) {
        if let Err(error) = restart_service().await {
            failures.push(error);
        }
    }

    if let Some(targets) = desktop_targets {
        let launch_failures = tokio::task::spawn_blocking(move || launch_desktop_apps(&targets))
            .await
            .map_err(|error| format!("启动 OpenCode 客户端任务失败: {error}"))?;
        failures.extend(launch_failures);
    }

    if failures.is_empty() {
        Ok(())
    } else {
        Err(failures.join("\n"))
    }
}

// ---------------------------------------------------------------------------
// Windows desktop stop / relaunch
// ---------------------------------------------------------------------------

#[cfg(target_os = "windows")]
fn windows_fallback_launch_path(channel: DesktopChannel) -> Option<PathBuf> {
    let local_app_data = dirs::data_local_dir()?;
    resolve_windows_fallback_launch_path(&local_app_data, channel)
}

#[cfg(target_os = "windows")]
fn wait_until_windows_desktop_exited(timeout: Duration) -> bool {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if running_windows_desktop_processes().is_empty() {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(DESKTOP_APP_POLL_INTERVAL);
    }
}

#[cfg(target_os = "windows")]
fn stop_desktop_apps() -> Result<DesktopLaunchTargets, String> {
    use std::process::Command;

    let running_processes = running_windows_desktop_processes();
    if running_processes.is_empty() {
        return Ok(DesktopLaunchTargets::default());
    }

    let mut executables = Vec::new();
    let mut unresolved = Vec::new();
    for process in &running_processes {
        let launch_path = if is_windows_desktop_executable(&process.exe_path) {
            Some(process.exe_path.clone())
        } else {
            desktop_channel_for_image(&process.image_name)
                .and_then(windows_fallback_launch_path)
        };
        match launch_path {
            Some(path) => executables.push(path),
            None => {
                if !unresolved.contains(&process.image_name) {
                    unresolved.push(process.image_name.clone());
                }
            }
        }
    }
    let executables = dedupe_paths(executables);

    let mut killed_pids = std::collections::HashSet::new();
    for process in &running_processes {
        if !killed_pids.insert(process.pid) {
            continue;
        }
        let mut command = Command::new("taskkill");
        command.args(["/PID", &process.pid.to_string(), "/T", "/F"]);
        cli_resolver::apply_create_no_window(&mut command);
        // The exit code is NOT the success criterion: with `/T`, `taskkill`
        // returns 128 whenever any single child refuses to die even though it
        // killed every process that matters. The poll below decides whether
        // relaunching is safe. Never use `/IM OpenCode.exe`, which would also
        // kill the case-insensitively matching `opencode.exe` CLI service.
        let _ = output_with_timeout(command, Duration::from_secs(5));
    }

    if !wait_until_windows_desktop_exited(DESKTOP_APP_EXIT_TIMEOUT) {
        return Err(format!(
            "OpenCode 客户端在 {}s 内未退出，已中止重启；请手动关闭后再试",
            DESKTOP_APP_EXIT_TIMEOUT.as_secs()
        ));
    }

    Ok(DesktopLaunchTargets {
        executables,
        unresolved,
    })
}

#[cfg(target_os = "windows")]
fn launch_desktop_apps(targets: &DesktopLaunchTargets) -> Vec<String> {
    let mut failures = Vec::new();
    if !targets.unresolved.is_empty() {
        failures.push(format!(
            "未找到 OpenCode 客户端可执行文件，无法重新启动（{}）；请手动启动",
            targets.unresolved.join("、")
        ));
    }
    for executable in &targets.executables {
        // GUI apps must be spawned without CREATE_NO_WINDOW so the client's
        // window can actually appear.
        let mut command = std::process::Command::new(executable);
        command
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        if let Err(error) = command.spawn() {
            failures.push(format!(
                "无法启动 OpenCode 客户端 {}: {error}",
                executable.display()
            ));
        }
    }
    failures
}

// ---------------------------------------------------------------------------
// macOS desktop stop / relaunch
// ---------------------------------------------------------------------------

#[cfg(target_os = "macos")]
fn wait_until_unix_process_exits(process_name: &str, timeout: Duration) -> bool {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if !unix_process_running(process_name) {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(DESKTOP_APP_POLL_INTERVAL);
    }
}

#[cfg(target_os = "macos")]
fn stop_desktop_apps() -> Result<DesktopLaunchTargets, String> {
    use std::process::Command;

    let running_names = running_desktop_processes();
    if running_names.is_empty() {
        return Ok(DesktopLaunchTargets::default());
    }

    let mut bundle_ids = Vec::new();
    for process_name in &running_names {
        if let Some(channel) = desktop_channel_for_process_name(process_name) {
            let bundle_id = channel.bundle_id().to_string();
            if !bundle_ids.contains(&bundle_id) {
                bundle_ids.push(bundle_id);
            }
        }
    }

    for process_name in &running_names {
        let mut quit = Command::new("osascript");
        quit.args([
            "-e",
            &format!("tell application \"{process_name}\" to quit"),
        ]);
        let _ = output_with_timeout(quit, Duration::from_secs(3));
        if wait_until_unix_process_exits(process_name, Duration::from_secs(4)) {
            continue;
        }

        let mut terminate = Command::new("pkill");
        terminate.args(["-x", process_name]);
        let _ = output_with_timeout(terminate, Duration::from_secs(2));
        if wait_until_unix_process_exits(process_name, Duration::from_secs(3)) {
            continue;
        }

        let mut force = Command::new("pkill");
        force.args(["-9", "-x", process_name]);
        let _ = output_with_timeout(force, Duration::from_secs(2));
        if !wait_until_unix_process_exits(process_name, Duration::from_secs(1)) {
            return Err(format!(
                "OpenCode 客户端 {process_name} 未退出，已中止重启；请手动关闭后再试"
            ));
        }
    }

    Ok(DesktopLaunchTargets { bundle_ids })
}

#[cfg(target_os = "macos")]
fn launch_desktop_apps(targets: &DesktopLaunchTargets) -> Vec<String> {
    let mut failures = Vec::new();
    for bundle_id in &targets.bundle_ids {
        match std::process::Command::new("open")
            .args(["-b", bundle_id])
            .status()
        {
            Ok(status) if status.success() => {}
            Ok(status) => failures.push(format!(
                "重新打开 OpenCode 客户端失败（{bundle_id}，退出码 {:?}），请手动启动",
                status.code()
            )),
            Err(error) => failures.push(format!("无法执行 open: {error}")),
        }
    }
    failures
}

// ---------------------------------------------------------------------------
// Linux desktop stop / relaunch
// ---------------------------------------------------------------------------

#[cfg(target_os = "linux")]
fn strip_linux_deleted_suffix(exe_path: &Path) -> PathBuf {
    match exe_path
        .to_str()
        .and_then(|value| value.strip_suffix(" (deleted)"))
    {
        Some(stripped) => PathBuf::from(stripped),
        None => exe_path.to_path_buf(),
    }
}

#[cfg(target_os = "linux")]
fn wait_until_linux_desktop_exited(timeout: Duration) -> bool {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if running_linux_desktop_processes().is_empty() {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(DESKTOP_APP_POLL_INTERVAL);
    }
}

#[cfg(target_os = "linux")]
fn stop_desktop_apps() -> Result<DesktopLaunchTargets, String> {
    let running_processes = running_linux_desktop_processes();
    if running_processes.is_empty() {
        return Ok(DesktopLaunchTargets::default());
    }

    let executables = dedupe_paths(
        running_processes
            .iter()
            .map(|(_, exe_path)| strip_linux_deleted_suffix(exe_path))
            .collect(),
    );

    for (pid, _) in &running_processes {
        // SAFETY: sending a signal has no memory-safety preconditions.
        let _ = unsafe { libc::kill(*pid as i32, libc::SIGTERM) };
    }
    if wait_until_linux_desktop_exited(Duration::from_secs(4)) {
        return Ok(DesktopLaunchTargets { executables });
    }

    for (pid, _) in running_linux_desktop_processes() {
        // SAFETY: sending a signal has no memory-safety preconditions.
        let _ = unsafe { libc::kill(pid as i32, libc::SIGKILL) };
    }
    if wait_until_linux_desktop_exited(Duration::from_secs(1)) {
        return Ok(DesktopLaunchTargets { executables });
    }

    Err("OpenCode 客户端未退出，已中止重启；请手动关闭后再试".to_string())
}

#[cfg(target_os = "linux")]
fn launch_desktop_apps(targets: &DesktopLaunchTargets) -> Vec<String> {
    let mut failures = Vec::new();
    for executable in &targets.executables {
        // `setsid` detaches the new instance from our process group so it
        // survives AI Toolbox closing.
        let mut command = std::process::Command::new("setsid");
        command
            .arg(executable)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        if let Err(error) = command.spawn() {
            failures.push(format!(
                "无法启动 OpenCode 客户端 {}: {error}",
                executable.display()
            ));
        }
    }
    failures
}

#[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
fn stop_desktop_apps() -> Result<DesktopLaunchTargets, String> {
    Ok(DesktopLaunchTargets::default())
}

#[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
fn launch_desktop_apps(_targets: &DesktopLaunchTargets) -> Vec<String> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_service_status_url_accepts_http_and_https() {
        assert_eq!(
            parse_service_status_url("  http://127.0.0.1:4096\n"),
            Some("http://127.0.0.1:4096".to_string())
        );
        assert_eq!(
            parse_service_status_url("https://localhost:8443/"),
            Some("https://localhost:8443/".to_string())
        );
    }

    #[test]
    fn parse_service_status_url_rejects_stopped_empty_and_legacy_output() {
        assert_eq!(parse_service_status_url("stopped"), None);
        assert_eq!(parse_service_status_url("  STOPPED \n"), None);
        assert_eq!(parse_service_status_url("   "), None);
        assert_eq!(
            parse_service_status_url("Usage: opencode service <status|restart>"),
            None
        );
        assert_eq!(
            parse_service_status_url("error: unknown command 'service'"),
            None
        );
    }

    #[test]
    fn runtime_status_serializes_camel_case_fields() {
        let status = OpenCodeRuntimeStatus::from_holders(
            vec![
                OpenCodeConfigHolder::Service,
                OpenCodeConfigHolder::DesktopApp,
            ],
            Some("http://127.0.0.1:4096".to_string()),
        );
        let value = serde_json::to_value(&status).expect("status should serialize");
        assert_eq!(
            value,
            serde_json::json!({
                "running": true,
                "holders": ["service", "desktopApp"],
                "serviceUrl": "http://127.0.0.1:4096",
            })
        );
    }

    #[test]
    fn running_flag_follows_the_holder_list() {
        let none = OpenCodeRuntimeStatus::from_holders(Vec::new(), None);
        assert!(!none.running);
        assert!(none.holders.is_empty());

        let service = OpenCodeRuntimeStatus::from_holders(
            vec![OpenCodeConfigHolder::Service],
            Some("http://127.0.0.1:4096".to_string()),
        );
        assert!(service.running);

        let desktop =
            OpenCodeRuntimeStatus::from_holders(vec![OpenCodeConfigHolder::DesktopApp], None);
        assert!(desktop.running);
    }

    #[test]
    fn desktop_channels_map_from_platform_names() {
        for image_name in WINDOWS_DESKTOP_IMAGES {
            assert!(
                desktop_channel_for_image(image_name).is_some(),
                "image {image_name} should map to a channel"
            );
        }
        assert_eq!(
            desktop_channel_for_image("OpenCode.exe"),
            Some(DesktopChannel::Prod)
        );
        assert_eq!(
            desktop_channel_for_image("opencode beta.exe"),
            Some(DesktopChannel::Beta)
        );
        assert_eq!(
            desktop_channel_for_image("OpenCode Dev.exe"),
            Some(DesktopChannel::Dev)
        );
        assert_eq!(desktop_channel_for_image("Code.exe"), None);

        for process_name in MACOS_DESKTOP_PROCESS_NAMES
            .iter()
            .chain(LINUX_DESKTOP_PROCESS_NAMES.iter())
        {
            assert!(
                desktop_channel_for_process_name(process_name).is_some(),
                "process {process_name} should map to a channel"
            );
        }
        assert_eq!(
            desktop_channel_for_process_name("OpenCode"),
            Some(DesktopChannel::Prod)
        );
        assert_eq!(
            desktop_channel_for_process_name("ai.opencode.desktop"),
            Some(DesktopChannel::Prod)
        );
        assert_eq!(
            desktop_channel_for_process_name("opencode-desktop"),
            Some(DesktopChannel::Prod)
        );
        assert_eq!(
            desktop_channel_for_process_name("OpenCode Beta"),
            Some(DesktopChannel::Beta)
        );
        assert_eq!(
            desktop_channel_for_process_name("ai.opencode.desktop.beta"),
            Some(DesktopChannel::Beta)
        );
        assert_eq!(
            desktop_channel_for_process_name("OpenCode Dev"),
            Some(DesktopChannel::Dev)
        );
        assert_eq!(
            desktop_channel_for_process_name("ai.opencode.desktop.dev"),
            Some(DesktopChannel::Dev)
        );
        assert_eq!(desktop_channel_for_process_name("OpenCode Helper"), None);
    }

    #[test]
    fn desktop_channels_map_to_macos_bundle_ids() {
        assert_eq!(DesktopChannel::Prod.bundle_id(), "ai.opencode.desktop");
        assert_eq!(
            DesktopChannel::Beta.bundle_id(),
            "ai.opencode.desktop.beta"
        );
        assert_eq!(DesktopChannel::Dev.bundle_id(), "ai.opencode.desktop.dev");
    }

    fn create_windows_desktop_install(exe_path: &Path) {
        let parent = exe_path.parent().expect("exe path should have a parent");
        std::fs::create_dir_all(parent).expect("create install dir");
        std::fs::write(exe_path, b"").expect("create exe file");
        let resources = parent.join("resources");
        std::fs::create_dir_all(&resources).expect("create resources dir");
        std::fs::write(resources.join("app.asar"), b"").expect("create app.asar");
    }

    #[test]
    fn windows_desktop_executable_requires_resources_app_asar() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();

        // Blocker B1: the npm/Bun CLI `opencode.exe` collides with the Prod
        // desktop image name, but never ships `resources/app.asar`.
        let cli_exe = root
            .join("node_modules")
            .join("@opencode")
            .join("cli")
            .join("bin")
            .join("opencode.exe");
        std::fs::create_dir_all(cli_exe.parent().expect("cli parent")).expect("create cli dir");
        std::fs::write(&cli_exe, b"").expect("create cli exe");
        assert!(!is_windows_desktop_executable(&cli_exe));

        let desktop_exe = root
            .join("Programs")
            .join("OpenCode")
            .join("OpenCode.exe");
        create_windows_desktop_install(&desktop_exe);
        assert!(is_windows_desktop_executable(&desktop_exe));

        let beta_exe = root
            .join("Programs")
            .join("OpenCode Beta")
            .join("OpenCode Beta.exe");
        create_windows_desktop_install(&beta_exe);
        assert!(is_windows_desktop_executable(&beta_exe));

        let other_exe = root.join("Programs").join("Code").join("Code.exe");
        create_windows_desktop_install(&other_exe);
        assert!(!is_windows_desktop_executable(&other_exe));
    }

    #[test]
    fn parse_windows_process_rows_handles_spaces_blank_and_missing_paths() {
        let output = concat!(
            "1234|OpenCode.exe|C:\\Program Files\\OpenCode\\OpenCode.exe\r\n",
            "\r\n",
            "5678|OpenCode Beta.exe|\n",
            "not-a-row\n",
            "9001|OpenCode Dev.exe|C:\\Program Files (x86)\\OpenCode Dev\\OpenCode Dev.exe\n",
        );
        assert_eq!(
            parse_windows_process_rows(output),
            vec![
                (
                    1234,
                    "OpenCode.exe".to_string(),
                    PathBuf::from(r"C:\Program Files\OpenCode\OpenCode.exe"),
                ),
                (
                    9001,
                    "OpenCode Dev.exe".to_string(),
                    PathBuf::from(r"C:\Program Files (x86)\OpenCode Dev\OpenCode Dev.exe"),
                ),
            ]
        );
    }

    #[test]
    fn parse_windows_desktop_processes_filters_out_cli_binaries() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        let cli_exe = root
            .join("node_modules")
            .join("@opencode")
            .join("cli")
            .join("bin")
            .join("opencode.exe");
        std::fs::create_dir_all(cli_exe.parent().expect("cli parent")).expect("create cli dir");
        std::fs::write(&cli_exe, b"").expect("create cli exe");

        let desktop_exe = root
            .join("Programs")
            .join("OpenCode")
            .join("OpenCode.exe");
        create_windows_desktop_install(&desktop_exe);

        let output = format!(
            "100|opencode.exe|{}\n200|OpenCode.exe|{}\n",
            cli_exe.display(),
            desktop_exe.display()
        );
        assert_eq!(
            parse_windows_desktop_processes(&output),
            vec![WindowsDesktopProcess {
                pid: 200,
                image_name: "OpenCode.exe".to_string(),
                exe_path: desktop_exe.clone(),
            }]
        );
    }

    #[test]
    fn linux_desktop_exe_matches_handles_long_names_and_deleted_suffix() {
        assert!(linux_desktop_exe_matches(Path::new(
            "/opt/OpenCode/ai.opencode.desktop"
        )));
        assert!(linux_desktop_exe_matches(Path::new(
            "/opt/OpenCode/ai.opencode.desktop.beta"
        )));
        assert!(linux_desktop_exe_matches(Path::new(
            "/opt/OpenCode/ai.opencode.desktop.dev"
        )));
        assert!(linux_desktop_exe_matches(Path::new(
            "/usr/bin/opencode-desktop"
        )));
        assert!(linux_desktop_exe_matches(Path::new(
            "/opt/OpenCode/ai.opencode.desktop (deleted)"
        )));
        assert!(!linux_desktop_exe_matches(Path::new(
            "/usr/local/bin/opencode"
        )));
        assert!(!linux_desktop_exe_matches(Path::new(
            "/usr/local/bin/opencode-cli"
        )));
    }

    #[test]
    fn windows_fallback_install_paths_are_per_channel_and_prioritized() {
        let local_app_data = Path::new(r"C:\Users\tester\AppData\Local");
        assert_eq!(
            windows_fallback_install_path_for_channel(local_app_data, DesktopChannel::Prod),
            vec![
                local_app_data
                    .join("Programs")
                    .join("OpenCode")
                    .join("OpenCode.exe"),
                local_app_data.join("OpenCode").join("OpenCode.exe"),
            ]
        );
        assert_eq!(
            windows_fallback_install_path_for_channel(local_app_data, DesktopChannel::Beta),
            vec![local_app_data
                .join("Programs")
                .join("OpenCode Beta")
                .join("OpenCode Beta.exe")]
        );
        assert_eq!(
            windows_fallback_install_path_for_channel(local_app_data, DesktopChannel::Dev),
            vec![local_app_data
                .join("Programs")
                .join("OpenCode Dev")
                .join("OpenCode Dev.exe")]
        );
    }

    #[test]
    fn windows_fallback_resolves_first_valid_install_per_channel() {
        let temp = tempfile::tempdir().expect("tempdir");
        let local_app_data = temp.path();
        let primary = local_app_data
            .join("Programs")
            .join("OpenCode")
            .join("OpenCode.exe");
        let secondary = local_app_data.join("OpenCode").join("OpenCode.exe");

        // Primary exists as a file but lacks `resources/app.asar`, so it must
        // not shadow the valid secondary install.
        std::fs::create_dir_all(primary.parent().expect("primary parent"))
            .expect("create primary dir");
        std::fs::write(&primary, b"").expect("create primary exe");
        create_windows_desktop_install(&secondary);
        assert_eq!(
            resolve_windows_fallback_launch_path(local_app_data, DesktopChannel::Prod),
            Some(secondary.clone())
        );

        // Once the primary becomes a real desktop install it wins by priority.
        let resources = primary.parent().expect("primary parent").join("resources");
        std::fs::create_dir_all(&resources).expect("create primary resources");
        std::fs::write(resources.join("app.asar"), b"").expect("create primary app.asar");
        assert_eq!(
            resolve_windows_fallback_launch_path(local_app_data, DesktopChannel::Prod),
            Some(primary)
        );
    }
}
