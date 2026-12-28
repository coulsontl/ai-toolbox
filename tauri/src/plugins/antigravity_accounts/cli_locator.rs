//! Locate the local `agy` CLI and Antigravity Desktop, and build isolated
//! background commands for them.
//!
//! Everything here is local filesystem / process work; no network access and
//! no forged identity.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

/// Environment variables that would make `agy` use an API key or a custom
/// endpoint instead of the official OAuth login.
pub const AGY_INTERFERING_ENV: [&str; 6] = [
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "GOOGLE_APPLICATION_CREDENTIALS",
    "AGY_ADC_AUTH",
    "GOOGLE_GEMINI_BASE_URL",
    "CLOUD_CODE_URL",
];

/// Proxy variables the app's global proxy is injected into for child `agy`
/// processes (Go does not read the OS proxy settings).
pub const AGY_PROXY_ENV: [&str; 6] = [
    "HTTPS_PROXY",
    "https_proxy",
    "HTTP_PROXY",
    "http_proxy",
    "ALL_PROXY",
    "all_proxy",
];

#[cfg(target_os = "windows")]
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Candidate install locations for the `agy` CLI, in priority order.
fn agy_candidate_paths() -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    let mut push = |path: PathBuf| {
        if !candidates.contains(&path) {
            candidates.push(path);
        }
    };
    if let Some(home) = dirs::home_dir() {
        push(home.join(".gemini").join("bin").join(agy_binary_name()));
        push(home.join(".local").join("bin").join(agy_binary_name()));
    }
    #[cfg(target_os = "windows")]
    if let Some(local_app_data) = dirs::data_local_dir() {
        push(
            local_app_data
                .join("Programs")
                .join("antigravity-cli")
                .join("agy.exe"),
        );
        push(local_app_data.join("antigravity-cli").join("agy.exe"));
    }
    candidates
}

fn agy_binary_name() -> &'static str {
    if cfg!(target_os = "windows") {
        "agy.exe"
    } else {
        "agy"
    }
}

/// Whether a resolved path is usable: a real (non-empty) file, not a stale
/// zero-byte wrapper left behind by an uninstaller.
fn is_usable_agy_binary(path: &Path) -> bool {
    match std::fs::metadata(path) {
        Ok(metadata) => metadata.is_file() && metadata.len() > 0,
        Err(_) => false,
    }
}

/// Find the local `agy` executable. Returns `None` when nothing usable exists;
/// the resolver's bare-name fallback is never accepted.
pub fn find_agy_bin() -> Option<PathBuf> {
    let resolved = crate::coding::cli_resolver::resolve_named_cli_program(
        "agy",
        agy_candidate_paths(),
    );
    if is_usable_agy_binary(&resolved.path) {
        return Some(resolved.path);
    }
    // PATH may only expose a stale wrapper; fall back to the known install
    // locations directly.
    agy_candidate_paths()
        .into_iter()
        .find(|path| is_usable_agy_binary(path))
}

/// Locate an Antigravity 2.0 Desktop install. IDE installs are intentionally
/// excluded: only the desktop app shares the CLI credential store.
pub fn detect_desktop_install() -> Option<PathBuf> {
    for candidate in desktop_install_candidates() {
        if candidate.is_file() || candidate.is_dir() {
            return Some(candidate);
        }
    }
    None
}

fn desktop_install_candidates() -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    #[cfg(target_os = "windows")]
    if let Some(local_app_data) = dirs::data_local_dir() {
        candidates.push(
            local_app_data
                .join("Programs")
                .join("antigravity")
                .join("Antigravity.exe"),
        );
        candidates.push(local_app_data.join("antigravity").join("Antigravity.exe"));
    }
    #[cfg(target_os = "macos")]
    {
        candidates.push(PathBuf::from("/Applications/Antigravity.app"));
        if let Some(home) = dirs::home_dir() {
            candidates.push(home.join("Applications").join("Antigravity.app"));
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        candidates.push(PathBuf::from("/opt/Antigravity/antigravity"));
        candidates.push(PathBuf::from("/usr/bin/antigravity"));
        candidates.push(PathBuf::from("/usr/local/bin/antigravity"));
    }
    candidates
}

/// Whether Antigravity Desktop is currently running. Failures and timeouts are
/// reported as `false` so a status query never blocks switching.
pub fn is_desktop_running() -> bool {
    #[cfg(target_os = "windows")]
    {
        let mut command = std::process::Command::new("tasklist");
        command.args(["/FI", "IMAGENAME eq Antigravity.exe", "/NH"]);
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        output_with_timeout(command, Duration::from_secs(2)).is_some_and(|output| {
            String::from_utf8_lossy(&output.stdout)
                .to_ascii_lowercase()
                .contains("antigravity.exe")
        })
    }
    #[cfg(target_os = "macos")]
    {
        let mut command = std::process::Command::new("pgrep");
        command.args(["-x", "Antigravity"]);
        output_with_timeout(command, Duration::from_secs(2))
            .is_some_and(|output| output.status.success())
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let mut command = std::process::Command::new("pgrep");
        command.args(["-x", "antigravity"]);
        output_with_timeout(command, Duration::from_secs(2))
            .is_some_and(|output| output.status.success())
    }
    #[cfg(not(any(windows, unix)))]
    {
        false
    }
}

/// Whether an `agy` CLI process (including `agy acp`) is currently running.
/// Failures and timeouts are reported as `false` so a status query never
/// blocks switching.
pub fn is_cli_running() -> bool {
    #[cfg(target_os = "windows")]
    {
        let mut command = std::process::Command::new("tasklist");
        command.args(["/FI", "IMAGENAME eq agy.exe", "/NH"]);
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        output_with_timeout(command, Duration::from_secs(2)).is_some_and(|output| {
            String::from_utf8_lossy(&output.stdout)
                .to_ascii_lowercase()
                .contains("agy.exe")
        })
    }
    #[cfg(unix)]
    {
        let mut command = std::process::Command::new("pgrep");
        command.args(["-x", "agy"]);
        output_with_timeout(command, Duration::from_secs(2))
            .is_some_and(|output| output.status.success())
    }
    #[cfg(not(any(windows, unix)))]
    {
        false
    }
}

/// Stop running `agy` / `agy acp` processes before a credential switch so an
/// old session cannot renew its token and write the previous account back into
/// the system credential store.
///
/// Returns whether a stop attempt was made, i.e. an `agy` process was running
/// when called. An incomplete stop is not an error: the caller rechecks
/// [`is_cli_running`] afterwards and reports any leftover process to the UI.
/// This is opt-in (`antigravity_process_restart_mode = "auto"`) because it
/// interrupts ongoing `agy` conversations.
pub fn stop_cli_processes() -> bool {
    if !is_cli_running() {
        return false;
    }

    #[cfg(target_os = "windows")]
    let attempted = {
        let mut command = std::process::Command::new("taskkill");
        // No `/T`: killing the process tree could also terminate the parent
        // terminal or the agent harness that launched `agy`.
        command.args(["/IM", "agy.exe", "/F"]);
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        let _ = output_with_timeout(command, Duration::from_secs(3));
        wait_until_cli_stopped(Duration::from_millis(1500));
        true
    };

    #[cfg(unix)]
    let attempted = {
        let mut command = std::process::Command::new("pkill");
        command.args(["-x", "agy"]);
        let _ = output_with_timeout(command, Duration::from_secs(2));
        if !wait_until_cli_stopped(Duration::from_secs(1)) {
            let mut force = std::process::Command::new("pkill");
            force.args(["-9", "-x", "agy"]);
            let _ = output_with_timeout(force, Duration::from_secs(2));
            wait_until_cli_stopped(Duration::from_millis(500));
        }
        true
    };

    #[cfg(not(any(windows, unix)))]
    let attempted = false;

    attempted
}

/// Poll [`is_cli_running`] until it reports false or `timeout` elapses.
fn wait_until_cli_stopped(timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if !is_cli_running() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Stop the Antigravity desktop app so the next launch reads the newly written
/// credential instead of the one it loaded at startup.
///
/// Returns whether a stop was attempted, i.e. the app was running when called.
/// Windows does not trust `taskkill`'s exit code: with `/T` it can report
/// failure (128) after killing every process that matters, so the outcome is
/// decided by polling [`is_desktop_running`] instead. A process that survives
/// every step is reported as an error because the caller must not relaunch a
/// half-dead single-instance app.
pub fn stop_desktop_processes() -> Result<bool, String> {
    if !is_desktop_running() {
        return Ok(false);
    }

    #[cfg(target_os = "windows")]
    {
        let mut command = std::process::Command::new("taskkill");
        command.args(["/IM", "Antigravity.exe", "/T", "/F"]);
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        let _ = output_with_timeout(command, Duration::from_secs(5));
        if wait_until_desktop_stopped(Duration::from_secs(8)) {
            Ok(true)
        } else {
            Err(
                "Antigravity Desktop did not exit within 8s; close it manually and retry"
                    .to_string(),
            )
        }
    }

    #[cfg(target_os = "macos")]
    {
        let mut quit = std::process::Command::new("osascript");
        quit.args(["-e", "tell application \"Antigravity\" to quit"]);
        let _ = output_with_timeout(quit, Duration::from_secs(3));
        if wait_until_desktop_stopped(Duration::from_secs(4)) {
            return Ok(true);
        }

        let mut terminate = std::process::Command::new("pkill");
        terminate.args(["-x", "Antigravity"]);
        let _ = output_with_timeout(terminate, Duration::from_secs(2));
        if wait_until_desktop_stopped(Duration::from_secs(3)) {
            return Ok(true);
        }

        let mut force = std::process::Command::new("pkill");
        force.args(["-9", "-x", "Antigravity"]);
        let _ = output_with_timeout(force, Duration::from_secs(2));
        if wait_until_desktop_stopped(Duration::from_secs(1)) {
            Ok(true)
        } else {
            Err("Antigravity Desktop did not exit; close it manually and retry".to_string())
        }
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let mut terminate = std::process::Command::new("pkill");
        terminate.args(["-x", "antigravity"]);
        let _ = output_with_timeout(terminate, Duration::from_secs(2));
        if wait_until_desktop_stopped(Duration::from_secs(4)) {
            return Ok(true);
        }

        let mut force = std::process::Command::new("pkill");
        force.args(["-9", "-x", "antigravity"]);
        let _ = output_with_timeout(force, Duration::from_secs(2));
        if wait_until_desktop_stopped(Duration::from_secs(1)) {
            Ok(true)
        } else {
            Err("Antigravity Desktop did not exit; close it manually and retry".to_string())
        }
    }

    #[cfg(not(any(windows, unix)))]
    {
        Ok(false)
    }
}

/// Poll [`is_desktop_running`] until it reports false or `timeout` elapses.
#[cfg(any(windows, unix))]
fn wait_until_desktop_stopped(timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if !is_desktop_running() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Relaunch the Antigravity desktop app after a switch stopped it. The app is
/// located through [`detect_desktop_install`]; Windows/Linux spawn it directly,
/// macOS goes through `open -a` so the bundle's launch environment is intact.
pub fn launch_desktop_app() -> Result<(), String> {
    let path = detect_desktop_install()
        .ok_or_else(|| "Antigravity Desktop is not installed; restart it manually".to_string())?;

    #[cfg(target_os = "windows")]
    {
        let mut command = std::process::Command::new(&path);
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        command
            .spawn()
            .map_err(|error| format!("Failed to launch Antigravity Desktop: {error}"))?;
        Ok(())
    }

    #[cfg(target_os = "macos")]
    {
        let status = std::process::Command::new("open")
            .arg("-a")
            .arg(&path)
            .status()
            .map_err(|error| format!("Failed to launch Antigravity Desktop: {error}"))?;
        if status.success() {
            Ok(())
        } else {
            Err(format!(
                "Failed to launch Antigravity Desktop (exit code {:?})",
                status.code()
            ))
        }
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let mut command = std::process::Command::new(&path);
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        command
            .spawn()
            .map_err(|error| format!("Failed to launch Antigravity Desktop: {error}"))?;
        Ok(())
    }

    #[cfg(not(any(windows, unix)))]
    {
        let _ = path;
        Err("Launching Antigravity Desktop is not supported on this platform".to_string())
    }
}

/// Stop and relaunch the desktop app. Returns whether a restart happened, i.e.
/// the app was running when called. A failed launch is an error so the caller
/// can tell the user the app stayed closed.
///
/// Delegates to the shared desktop app module so the manual restart follows the
/// same graceful-close → timeout-terminate → relaunch flow as Claude Desktop.
pub fn restart_desktop_app() -> Result<bool, String> {
    if !is_desktop_running() {
        return Ok(false);
    }
    crate::coding::desktop_app::restart_desktop_app_blocking("antigravity")?;
    Ok(true)
}

fn output_with_timeout(
    mut command: std::process::Command,
    timeout: Duration,
) -> Option<std::process::Output> {
    use std::io::Read as _;

    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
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

/// Build a hidden background `agy` command:
///
/// * `CREATE_NO_WINDOW` on Windows;
/// * auto-update disabled;
/// * API-key / ADC / custom-endpoint variables removed;
/// * the app's global proxy injected when configured.
pub fn build_background_agy_command(
    bin: &Path,
    proxy_url: Option<&str>,
) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(bin);
    command.env("AGY_CLI_DISABLE_AUTO_UPDATE", "true");
    for key in AGY_INTERFERING_ENV {
        command.env_remove(key);
    }
    if let Some(proxy) = proxy_url.map(str::trim).filter(|proxy| !proxy.is_empty()) {
        for key in AGY_PROXY_ENV {
            command.env(key, proxy);
        }
    }
    #[cfg(target_os = "windows")]
    command.creation_flags(CREATE_NO_WINDOW);
    command
}

/// Remove the interfering variables and inject the app's proxy (when
/// configured) into a plain `std::process::Command` used to open a terminal
/// window.
pub fn sanitize_terminal_command(command: &mut std::process::Command, proxy_url: Option<&str>) {
    for key in AGY_INTERFERING_ENV {
        command.env_remove(key);
    }
    if let Some(proxy) = proxy_url.map(str::trim).filter(|proxy| !proxy.is_empty()) {
        for key in AGY_PROXY_ENV {
            command.env(key, proxy);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn background_command_disables_auto_update_and_removes_interference() {
        let command = build_background_agy_command(Path::new("agy"), None);
        let std_command = command.as_std();
        let envs: Vec<_> = std_command.get_envs().collect();
        assert!(envs.contains(&(
            std::ffi::OsStr::new("AGY_CLI_DISABLE_AUTO_UPDATE"),
            Some(std::ffi::OsStr::new("true"))
        )));
        for key in AGY_INTERFERING_ENV {
            assert!(envs.contains(&(std::ffi::OsStr::new(key), None)));
            assert!(!envs.iter().any(|(name, value)| {
                *name == std::ffi::OsStr::new(key) && value.is_some()
            }));
        }
        assert!(!envs.iter().any(|(name, _)| AGY_PROXY_ENV
            .iter()
            .any(|proxy| name.to_str() == Some(proxy))));
    }

    #[test]
    fn background_command_injects_every_proxy_spelling() {
        let command =
            build_background_agy_command(Path::new("agy"), Some("http://127.0.0.1:7890"));
        let std_command = command.as_std();
        let envs: Vec<_> = std_command.get_envs().collect();
        for key in AGY_PROXY_ENV {
            // Windows environment names are case-insensitive, so the platform
            // may collapse `HTTPS_PROXY`/`https_proxy` into one entry.
            assert!(
                envs.iter().any(|(name, value)| {
                    name.to_str()
                        .is_some_and(|name| name.eq_ignore_ascii_case(key))
                        && *value == Some(std::ffi::OsStr::new("http://127.0.0.1:7890"))
                }),
                "missing proxy variable {key}"
            );
        }
        // Blank proxy values are ignored.
        let command = build_background_agy_command(Path::new("agy"), Some("   "));
        assert!(!command
            .as_std()
            .get_envs()
            .any(|(name, _)| AGY_PROXY_ENV
                .iter()
                .any(|proxy| name.to_str() == Some(proxy))));
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_background_command_hides_the_console() {
        let command = build_background_agy_command(Path::new(r"C:\agy\agy.exe"), None);
        // `creation_flags` has no getter; spawning and observing no window is
        // not portable in a unit test. Presence of the platform method is
        // verified by compilation.
        drop(command);
    }
}
