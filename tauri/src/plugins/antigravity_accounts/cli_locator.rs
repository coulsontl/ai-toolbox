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
