//! Shared terminal launcher for the provider cards' "Launch CLI" action.
//!
//! Callers describe the command, environment, working directory and temp files
//! to clean up; this module owns the platform-specific terminal plumbing
//! (Windows `.bat` + preferred terminal, Git Bash, macOS Terminal.app, Linux
//! terminal emulators and the WSL bridge).
//!
//! The launcher never rewrites the tool's live configuration: everything it
//! needs travels in `args` / `env`, and `cleanup_paths` are removed when the
//! CLI exits.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[cfg(target_os = "windows")]
use std::io::Write;
#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;
#[cfg(target_os = "windows")]
use std::process::Stdio;

#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Everything a launched session needs. `env` is applied before the command
/// runs (e.g. `CLAUDE_CONFIG_DIR` / `CODEX_HOME`); `cleanup_paths` are removed
/// on exit, including when the CLI fails.
#[derive(Debug, Clone)]
pub struct CliLaunchSpec {
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub cwd: Option<PathBuf>,
    pub cleanup_paths: Vec<PathBuf>,
    /// Shown above the command in the terminal, e.g. which temporary profile is
    /// in use. Keep it one short line.
    pub banner: String,
    /// Provider id sanitized for use in temp file names.
    pub safe_id: String,
    pub preferred_terminal: Option<String>,
    /// Extra variables set only inside the Windows `.bat` (e.g. Codex `-c`
    /// override values referenced from `windows_args`). They are declared
    /// inside the `setlocal` block so they never leak into the surrounding
    /// `cmd /K` session.
    pub batch_vars: Vec<(String, String)>,
    /// Pre-rendered argument tokens for the Windows `.bat` command line. When
    /// set, the `.bat` uses these tokens verbatim instead of `args` so it can
    /// reference `%VAR%` placeholders populated from `batch_vars`. Other
    /// launchers (Git Bash / WSL / macOS / Linux) always use `args`.
    pub windows_args: Option<Vec<String>>,
}

/// Validate and normalize a user-selected working directory for CLI launch.
///
/// Returns `Ok(None)` when `cwd` is empty/absent (launch without `cd`).
/// Rejects paths with newlines (shell injection guard), verifies the path
/// exists and is a directory, and canonicalizes it. On Windows the canonical
/// `\\?\` verbatim prefix — which `cmd.exe` dislikes — is stripped so the
/// path is safe to embed in a `.bat` `cd /d` line.
pub fn resolve_launch_cwd(cwd: Option<String>) -> Result<Option<PathBuf>, String> {
    let Some(raw) = cwd.filter(|value| !value.trim().is_empty()) else {
        return Ok(None);
    };

    if raw.contains('\n') || raw.contains('\r') {
        return Err("Directory path contains illegal newline".to_string());
    }

    let path = Path::new(&raw);
    if !path.exists() {
        return Err(format!("Directory does not exist: {raw}"));
    }

    let resolved =
        std::fs::canonicalize(path).map_err(|e| format!("Failed to resolve directory: {e}"))?;
    if !resolved.is_dir() {
        return Err(format!(
            "Selected path is not a directory: {}",
            resolved.display()
        ));
    }

    #[cfg(target_os = "windows")]
    {
        Ok(Some(strip_verbatim_prefix(&resolved)))
    }

    #[cfg(not(target_os = "windows"))]
    {
        Ok(Some(resolved))
    }
}

#[cfg(target_os = "windows")]
fn strip_verbatim_prefix(path: &Path) -> PathBuf {
    use std::path::Component;

    let mut components = path.components();
    let Some(first) = components.next() else {
        return path.to_path_buf();
    };

    match first {
        Component::Prefix(prefix) => match prefix.kind() {
            std::path::Prefix::VerbatimDisk(letter) => {
                let rest: PathBuf = components.collect();
                let mut result = PathBuf::from(format!("{}:", char::from(letter)));
                result.push(rest);
                result
            }
            std::path::Prefix::VerbatimUNC(server, share) => {
                let mut result = PathBuf::from(r"\\");
                result.push(server);
                result.push(share);
                let rest: PathBuf = components.collect();
                result.push(rest);
                result
            }
            _ => path.to_path_buf(),
        },
        _ => path.to_path_buf(),
    }
}

/// Open the CLI in a local terminal window.
pub fn launch_local(spec: &CliLaunchSpec) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        launch_local_windows(spec)
    }

    #[cfg(target_os = "macos")]
    {
        launch_local_macos(spec)
    }

    #[cfg(target_os = "linux")]
    {
        launch_local_linux(spec)
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    {
        let _ = spec;
        Err("CLI launch is not supported on this platform".to_string())
    }
}

/// Open the CLI inside a WSL distro. `spec.program` and `spec.env` values are
/// expected to be Linux-side (the caller resolves the distro's `PATH` itself).
/// `preferred_terminal` only decides which Windows terminal hosts the `wsl`
/// command.
pub fn launch_wsl(distro: &str, spec: &CliLaunchSpec) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        launch_wsl_windows(distro, spec)
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = (distro, spec);
        Err("WSL CLI launch is only supported on Windows".to_string())
    }
}

// ---------------------------------------------------------------------------
// Shared script helpers
// ---------------------------------------------------------------------------

fn shell_single_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}

fn unix_rm_command(paths: &[String]) -> String {
    if paths.is_empty() {
        return ":".to_string();
    }
    format!(
        "rm -f {}",
        paths
            .iter()
            .map(|path| shell_single_quote(path))
            .collect::<Vec<_>>()
            .join(" ")
    )
}

fn unix_trap_cleanup_line(paths: &[String]) -> String {
    format!("trap {} EXIT", shell_single_quote(&unix_rm_command(paths)))
}

fn unix_export_lines(env: &[(String, String)]) -> String {
    env.iter()
        .map(|(key, value)| format!("export {key}={}", shell_single_quote(value)))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Shared launcher script body for sh-compatible sessions (macOS, Linux, the
/// WSL inner script and the Windows Git Bash launcher): set env, cd, run the
/// CLI, clean up temp files, then keep the window open until Enter.
fn build_unix_session_script(
    program_line: &str,
    env_lines: &str,
    cd_line: &str,
    banner: &str,
    cleanup_paths: &[String],
) -> String {
    let banner = format!("echo {}", shell_single_quote(banner));
    format!(
        r#"#!/usr/bin/env sh
{trap_cleanup}
{env_lines}
{cd_line}
{banner}
{program_line}
status=$?
{cleanup}
echo ""
echo "CLI exited with code $status. Press Enter to close."
read -r _
"#,
        trap_cleanup = unix_trap_cleanup_line(cleanup_paths),
        env_lines = env_lines,
        cd_line = cd_line,
        banner = banner,
        program_line = program_line,
        cleanup = unix_rm_command(cleanup_paths),
    )
}

fn unix_cleanup_paths(spec: &CliLaunchSpec, script_path: &Path) -> Vec<String> {
    let mut paths: Vec<String> = spec
        .cleanup_paths
        .iter()
        .map(|path| path.to_string_lossy().to_string())
        .collect();
    paths.push(script_path.to_string_lossy().to_string());
    paths
}

fn unix_command_line(program: &str, args: &[String], quote: fn(&str) -> String) -> String {
    let mut parts = vec![quote(program)];
    parts.extend(args.iter().map(|arg| quote(arg)));
    parts.join(" ")
}

fn unix_cd_line(cwd: Option<&Path>) -> String {
    cwd.map(|path| format!("cd {}", shell_single_quote(&path.to_string_lossy())))
        .unwrap_or_default()
}

fn random_temp_suffix() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

/// Short per-launch suffix (12 hex chars) so two launches of the same
/// provider in the same process never overwrite or delete each other's temp
/// scripts.
fn launch_temp_suffix() -> String {
    random_temp_suffix()[..12].to_string()
}

/// Build a unique temp launcher script file name:
/// `{prefix}_{safe_id}_{pid}_{suffix}.{extension}`.
fn unique_launch_script_name(prefix: &str, safe_id: &str, pid: u32, extension: &str) -> String {
    format!("{prefix}_{safe_id}_{pid}_{}.{extension}", launch_temp_suffix())
}

// ---------------------------------------------------------------------------
// Windows
// ---------------------------------------------------------------------------

/// Escape text that is inserted into a batch file **outside** double quotes.
/// Carets are needed for the command separators and redirection operators.
#[cfg(any(target_os = "windows", test))]
fn escape_windows_batch_value(value: &str) -> String {
    value
        .replace('^', "^^")
        .replace('%', "%%")
        .replace('&', "^&")
        .replace('|', "^|")
        .replace('<', "^<")
        .replace('>', "^>")
        .replace('(', "^(")
        .replace(')', "^)")
}

/// Escape a value that is inserted **inside** double quotes, e.g.
/// `pushd "<path>"`, `set "KEY=<value>"` or `del "<path>"`.
///
/// `%` still expands inside quotes, so it must be doubled. The other batch
/// metacharacters are literal inside quotes; caret-escaping them would put a
/// literal `^` into the path and break folders such as `新建文件夹 (2)` or
/// `A&B`.
#[cfg(any(target_os = "windows", test))]
pub(crate) fn escape_windows_batch_quoted_value(value: &str) -> String {
    value.replace('%', "%%")
}

/// First lines of every generated Windows batch launcher.
///
/// Batch files are written as UTF-8 (`fs::write`), but `cmd.exe` decodes them
/// with the system ANSI code page (CP936/GBK on Chinese Windows), so every
/// non-ASCII path inside the script — working directory, temp settings, npm
/// shims — would be mojibake'd. This line is pure ASCII and switches the parser
/// to UTF-8 before the first non-ASCII line is read.
#[cfg(any(target_os = "windows", test))]
pub(crate) fn windows_batch_preamble() -> &'static str {
    "@chcp 65001>nul\r\n@echo off\r\n"
}

#[cfg(any(target_os = "windows", test))]
const WINDOWS_BATCH_LAUNCH_FAILED_LABEL: &str = "ai_toolbox_launch_failed";
#[cfg(any(target_os = "windows", test))]
const WINDOWS_BATCH_CLEANUP_LABEL: &str = "ai_toolbox_cleanup";

/// Build a Windows launcher batch file.
///
/// `setup_lines` runs before the directory change (env vars, config dir);
/// `launch_lines` is the banner plus the CLI invocation. When non-empty they
/// must end with CRLF. `cleanup_lines` removes the temp files and must end each
/// entry with CRLF.
///
/// With a working directory, a failed `pushd` jumps to the failure label —
/// instead of running the CLI in whatever directory `cmd` inherited (often
/// `C:\Windows\System32` when the app was started from the Start Menu) — then
/// falls through to the same cleanup block, so temp settings do not leak.
/// `pushd` also maps UNC shares to a temporary drive, which `cd /d` refuses.
#[cfg(any(target_os = "windows", test))]
pub(crate) fn build_windows_batch_script(
    setup_lines: &str,
    cwd: Option<&Path>,
    launch_lines: &str,
    cleanup_lines: &str,
) -> String {
    let cleanup_and_exit = format!("{cleanup_lines}(goto) 2>nul & del \"%~f0\"\r\n");
    let Some(path) = cwd else {
        return format!(
            "{preamble}{setup_lines}{launch_lines}{cleanup_and_exit}",
            preamble = windows_batch_preamble(),
        );
    };

    format!(
        "{preamble}\
{setup_lines}\
pushd \"{path}\"\r\n\
if errorlevel 1 goto :{failed_label}\r\n\
{launch_lines}\
goto :{cleanup_label}\r\n\
:{failed_label}\r\n\
echo [AI Toolbox] Failed to open the selected working directory.\r\n\
echo The CLI was not started. Please pick another folder.\r\n\
pause\r\n\
:{cleanup_label}\r\n\
{cleanup_and_exit}",
        preamble = windows_batch_preamble(),
        path = escape_windows_batch_quoted_value(&path.to_string_lossy()),
        failed_label = WINDOWS_BATCH_LAUNCH_FAILED_LABEL,
        cleanup_label = WINDOWS_BATCH_CLEANUP_LABEL,
    )
}

#[cfg(any(target_os = "windows", test))]
fn quote_for_batch(value: &str) -> String {
    // `%` expands even inside quotes, so double it before deciding whether the
    // argument needs quoting.
    let value = value.replace('%', "%%");
    if value.is_empty() {
        return "\"\"".to_string();
    }
    if !value.contains([' ', '\t', '"', '&', '|', '<', '>', '^', '%']) {
        return value;
    }
    format!("\"{}\"", value.replace('"', "\"\""))
}

#[cfg(any(target_os = "windows", test))]
fn is_windows_batch_script_path(value: &str) -> bool {
    let normalized = value.trim().trim_matches('"').to_ascii_lowercase();
    normalized.ends_with(".cmd") || normalized.ends_with(".bat")
}

#[cfg(any(target_os = "windows", test))]
fn batch_set_lines(env: &[(String, String)]) -> String {
    env.iter()
        .map(|(key, value)| {
            format!(
                "set \"{}={}\"",
                key,
                escape_windows_batch_quoted_value(value)
            )
        })
        .collect::<Vec<_>>()
        .join("\r\n")
}

#[cfg(any(target_os = "windows", test))]
fn batch_command_line(program: &str, spec: &CliLaunchSpec) -> String {
    let line = if let Some(windows_args) = &spec.windows_args {
        // `windows_args` are pre-rendered batch tokens (e.g. `-c`,
        // `"%AI_TOOLBOX_CODEX_C0%"`) that must be written verbatim so cmd
        // expands the referenced variables.
        let mut parts = vec![quote_for_batch(program)];
        parts.extend(windows_args.iter().cloned());
        parts.join(" ")
    } else {
        unix_command_line(program, &spec.args, quote_for_batch)
    };
    if is_windows_batch_script_path(program) {
        format!("call {line}")
    } else {
        line
    }
}

/// Build the Windows `.bat` content for a local launch.
///
/// `setlocal DisableDelayedExpansion` wraps the `set` lines and the CLI
/// invocation so secrets/override variables (e.g. `AI_TOOLBOX_CODEX_API_KEY`
/// and `AI_TOOLBOX_CODEX_C*`) never leak into the surrounding `cmd /K`
/// session and values containing `!` survive on machines with delayed
/// expansion enabled. `endlocal` runs in the cleanup block so both the normal
/// path and a failed `pushd` restore the caller's environment.
#[cfg(any(target_os = "windows", test))]
fn build_local_windows_batch_content(spec: &CliLaunchSpec) -> Result<String, String> {
    if let Some((key, _)) = spec
        .env
        .iter()
        .find(|(_, value)| value.contains(['"', '\r', '\n']))
    {
        return Err(format!(
            "环境变量 {key} 的值包含 Windows 批处理无法安全传递的字符（\" 或换行），已拒绝启动；请先「应用」该供应商或更换 API Key 后再启动 CLI"
        ));
    }

    let mut variables = spec.env.clone();
    variables.extend(spec.batch_vars.iter().cloned());
    let setup_lines = if variables.is_empty() {
        "setlocal DisableDelayedExpansion\r\n".to_string()
    } else {
        format!(
            "setlocal DisableDelayedExpansion\r\n{}\r\n",
            batch_set_lines(&variables)
        )
    };
    let delete_lines = spec
        .cleanup_paths
        .iter()
        .map(|path| {
            format!(
                "del \"{}\" >nul 2>&1\r\n",
                escape_windows_batch_quoted_value(&path.to_string_lossy())
            )
        })
        .collect::<String>();
    let command_line = batch_command_line(&spec.program, spec);
    let launch_lines = format!(
        "echo {banner}\r\n{command_line}\r\n",
        banner = escape_windows_batch_value(&spec.banner),
    );
    let cleanup_lines = format!("endlocal\r\n{delete_lines}");

    Ok(build_windows_batch_script(
        &setup_lines,
        spec.cwd.as_deref(),
        &launch_lines,
        &cleanup_lines,
    ))
}

#[cfg(target_os = "windows")]
fn launch_local_windows(spec: &CliLaunchSpec) -> Result<(), String> {
    let temp_dir = std::env::temp_dir();
    let pid = std::process::id();
    let bat_file = temp_dir.join(unique_launch_script_name(
        "ai_toolbox_cli",
        &spec.safe_id,
        pid,
        "bat",
    ));

    let content = build_local_windows_batch_content(spec)?;

    fs::write(&bat_file, content).map_err(|e| format!("Failed to write batch launcher: {e}"))?;

    let preferred = normalize_preferred_terminal(spec.preferred_terminal.as_deref());
    let result = if preferred == Some("gitbash") {
        launch_git_bash_terminal(&temp_dir, spec, pid)
    } else {
        launch_bat_in_preferred_terminal(&bat_file, spec.preferred_terminal.as_deref())
    };
    if result.is_ok() && preferred == Some("gitbash") {
        // Git Bash never executes the .bat launcher, so its self-delete line
        // never runs; clean it up here instead.
        let _ = fs::remove_file(&bat_file);
    }
    fall_back_to_cmd_on_failure(result, spec.preferred_terminal.as_deref(), &bat_file)
}

#[cfg(any(target_os = "windows", test))]
fn windows_terminal_start_args(
    preferred_terminal: Option<&str>,
    bat_path: &str,
) -> (Vec<String>, &'static str) {
    let bat = bat_path.to_string();
    match preferred_terminal.map(|value| value.trim()) {
        Some("powershell") => (
            vec![
                "powershell".to_string(),
                "-NoExit".to_string(),
                "-Command".to_string(),
                // Single-quoted PowerShell strings escape `'` by doubling it;
                // user profile paths may contain an apostrophe (e.g. O'Neil).
                format!("& '{}'", bat_path.replace('\'', "''")),
            ],
            "PowerShell",
        ),
        Some("wt") => (
            vec!["wt".to_string(), "cmd".to_string(), "/K".to_string(), bat],
            "Windows Terminal",
        ),
        _ => (vec!["cmd".to_string(), "/K".to_string(), bat], "cmd"),
    }
}

#[cfg(target_os = "windows")]
fn launch_bat_in_preferred_terminal(
    bat_file: &Path,
    preferred_terminal: Option<&str>,
) -> Result<(), String> {
    let bat_path = bat_file.to_string_lossy().to_string();
    let (args, terminal_name) =
        windows_terminal_start_args(normalize_preferred_terminal(preferred_terminal), &bat_path);
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    run_windows_start_command(&arg_refs, terminal_name)
}

#[cfg(target_os = "windows")]
fn normalize_preferred_terminal(preferred_terminal: Option<&str>) -> Option<&str> {
    preferred_terminal
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
}

#[cfg(target_os = "windows")]
fn fall_back_to_cmd_on_failure(
    result: Result<(), String>,
    preferred_terminal: Option<&str>,
    bat_file: &Path,
) -> Result<(), String> {
    let preferred = normalize_preferred_terminal(preferred_terminal);
    if result.is_err() && preferred.is_some() && preferred != Some("cmd") {
        log::warn!(
            "Preferred terminal {preferred:?} failed to launch, falling back to cmd: {:?}",
            result.as_ref().err()
        );
        return run_windows_start_command(&["cmd", "/K", &bat_file.to_string_lossy()], "cmd");
    }
    result
}

#[cfg(target_os = "windows")]
fn run_windows_start_command(args: &[&str], terminal_name: &str) -> Result<(), String> {
    // `start` treats the first quoted argument as a window title; keep an empty title.
    let mut full_args: Vec<String> = vec!["/C".into(), "start".into(), "".into()];
    for arg in args {
        full_args.push((*arg).to_string());
    }

    // `start` hands off to a long-lived terminal. Capturing stdio with
    // `output()` would keep waiting for the inherited pipe handles until that
    // terminal closes, so the launch command never returns and the UI stays in
    // its loading state. Wait for `cmd` itself only; the terminal inherits no
    // stdio handles from us.
    let status = Command::new("cmd")
        .args(&full_args)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|e| format!("Failed to launch {terminal_name}: {e}"))?;

    if !status.success() {
        return Err(format!(
            "{terminal_name} launch failed (exit {:?})",
            status.code()
        ));
    }
    Ok(())
}

#[cfg(any(target_os = "windows", test))]
fn windows_path_to_msys_path(path: &Path) -> String {
    let win = path.to_string_lossy().replace('/', "\\");
    let win = if let Some(rest) = win.strip_prefix("\\\\?\\UNC\\") {
        format!("\\\\{}", rest)
    } else if let Some(rest) = win.strip_prefix("\\\\?\\") {
        rest.to_string()
    } else {
        win
    };
    if let Some(rest) = win.strip_prefix("\\\\") {
        return format!("//{}", rest.replace('\\', "/"));
    }
    let mut chars = win.chars();
    match (chars.next(), chars.next()) {
        (Some(drive), Some(':')) => {
            let rest = chars.as_str().replace('\\', "/");
            let trimmed = rest.trim_start_matches('/');
            if trimmed.is_empty() {
                format!("/{}", drive.to_ascii_lowercase())
            } else {
                format!("/{}/{}", drive.to_ascii_lowercase(), trimmed)
            }
        }
        _ => win.replace('\\', "/"),
    }
}

/// Resolve a program for a Git Bash script: npm-style `.cmd`/`.bat` shims
/// cannot be exec'd by bash, so prefer their extensionless sh sibling when it
/// exists, then convert to the MSYS POSIX form.
#[cfg(any(target_os = "windows", test))]
fn resolve_bash_program(program: &str) -> String {
    let path = Path::new(program);
    if is_windows_batch_script_path(program) {
        let sibling = path.with_extension("");
        if sibling.is_file() {
            return windows_path_to_msys_path(&sibling);
        }
    }
    windows_path_to_msys_path(path)
}

#[cfg(target_os = "windows")]
fn find_git_bash_mintty() -> Option<PathBuf> {
    let mut roots = vec![
        PathBuf::from("C:\\Program Files\\Git"),
        PathBuf::from("C:\\Program Files (x86)\\Git"),
    ];
    if let Some(local_data_dir) = dirs::data_local_dir() {
        roots.push(local_data_dir.join("Programs").join("Git"));
    }
    if let Ok(output) = Command::new("where")
        .arg("git")
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    {
        if output.status.success() {
            let stdout = String::from_utf8_lossy(&output.stdout);
            if let Some(first_line) = stdout.lines().next() {
                let git_path = PathBuf::from(first_line.trim());
                for ancestor_level in 1..=4 {
                    if let Some(root) = git_path.ancestors().nth(ancestor_level) {
                        roots.push(root.to_path_buf());
                    }
                }
            }
        }
    }

    roots
        .into_iter()
        .map(|root| root.join("usr").join("bin").join("mintty.exe"))
        .find(|mintty| mintty.is_file())
}

#[cfg(target_os = "windows")]
fn spawn_mintty_bash(mintty: &Path, title: &str, bash_args: &[String]) -> Result<(), String> {
    Command::new(mintty)
        .arg("-t")
        .arg(title)
        .arg("/usr/bin/bash")
        .env("MSYS_NO_PATHCONV", "1")
        .env("MSYS2_ARG_CONV_EXCL", "*")
        .args(bash_args)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("Failed to launch Git Bash: {e}"))
}

#[cfg(target_os = "windows")]
fn launch_git_bash_terminal(
    temp_dir: &Path,
    spec: &CliLaunchSpec,
    pid: u32,
) -> Result<(), String> {
    let mintty =
        find_git_bash_mintty().ok_or_else(|| "Git Bash (mintty.exe) not found".to_string())?;

    let program = resolve_bash_program(&spec.program);
    let command_line = unix_command_line(&program, &spec.args, shell_single_quote);
    let env_lines = unix_export_lines(&spec.env);
    let cd_line = spec
        .cwd
        .as_ref()
        .map(|path| {
            format!(
                "cd {}",
                shell_single_quote(&windows_path_to_msys_path(path))
            )
        })
        .unwrap_or_default();

    let script_file = temp_dir.join(unique_launch_script_name(
        "ai_toolbox_cli",
        &spec.safe_id,
        pid,
        "sh",
    ));
    let cleanup_paths = unix_cleanup_paths(spec, &script_file);
    let script = build_unix_session_script(
        &command_line,
        &env_lines,
        &cd_line,
        &spec.banner,
        &cleanup_paths,
    );
    fs::write(&script_file, script)
        .map_err(|e| format!("Failed to write Git Bash launcher: {e}"))?;

    spawn_mintty_bash(
        &mintty,
        "AI Toolbox CLI",
        &[
            "--login".to_string(),
            windows_path_to_msys_path(&script_file),
        ],
    )
}

/// Write a launch script inside a WSL distro with mode `0700`.
///
/// The inner script may `export` `AI_TOOLBOX_CODEX_API_KEY`, and `/tmp` is
/// world-listable; writing through `wsl sh -c` with `umask 077` and an
/// explicit `chmod 700` keeps other distro users from reading it.
#[cfg(target_os = "windows")]
fn write_wsl_launch_script(distro: &str, linux_path: &str, content: &str) -> Result<(), String> {
    let mut child = Command::new("wsl")
        .args([
            "-d",
            distro,
            "--exec",
            "sh",
            "-c",
            "umask 077 && cat > \"$1\" && chmod 700 \"$1\"",
            "sh",
            linux_path,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|error| format!("Failed to create WSL launch script: {error}"))?;

    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| "Failed to open WSL launch script stdin".to_string())?;
    if let Err(error) = stdin.write_all(content.as_bytes()) {
        let _ = child.kill();
        return Err(format!("Failed to write WSL launch script: {error}"));
    }
    drop(stdin);

    let output = child
        .wait_with_output()
        .map_err(|error| format!("Failed to finish WSL launch script write: {error}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("Failed to write WSL launch script: {stderr}"));
    }
    Ok(())
}

#[cfg(target_os = "windows")]
fn launch_wsl_windows(distro: &str, spec: &CliLaunchSpec) -> Result<(), String> {
    let pid = std::process::id();
    let linux_script = format!(
        "/tmp/{}",
        unique_launch_script_name("ai_toolbox_cli", &spec.safe_id, pid, "sh")
    );

    let command_line = unix_command_line(&spec.program, &spec.args, shell_single_quote);
    let env_lines = unix_export_lines(&spec.env);
    let cd_line = unix_cd_line(spec.cwd.as_deref());
    let mut cleanup_paths: Vec<String> = spec
        .cleanup_paths
        .iter()
        .map(|path| path.to_string_lossy().to_string())
        .collect();
    cleanup_paths.push(linux_script.clone());
    let script = build_unix_session_script(
        &command_line,
        &env_lines,
        &cd_line,
        &spec.banner,
        &cleanup_paths,
    );

    write_wsl_launch_script(distro, &linux_script, &script)?;

    let temp_dir = std::env::temp_dir();
    let bat_file = temp_dir.join(unique_launch_script_name(
        "ai_toolbox_cli_wsl",
        &spec.safe_id,
        pid,
        "bat",
    ));
    let content = format!(
        "{preamble}\
wsl -d {distro} --exec bash {script}\r\n\
(goto) 2>nul & del \"%~f0\"\r\n",
        preamble = windows_batch_preamble(),
        distro = distro,
        script = linux_script,
    );
    fs::write(&bat_file, content).map_err(|e| format!("Failed to write batch launcher: {e}"))?;

    let preferred = normalize_preferred_terminal(spec.preferred_terminal.as_deref());
    let result = if preferred == Some("gitbash") {
        let mintty = find_git_bash_mintty()
            .ok_or_else(|| "Git Bash (mintty.exe) not found".to_string())?;
        let inner = format!("wsl -d {distro} --exec bash {}", shell_single_quote(&linux_script));
        spawn_mintty_bash(
            &mintty,
            "AI Toolbox CLI",
            &["--login".to_string(), "-c".to_string(), inner],
        )
    } else {
        launch_bat_in_preferred_terminal(&bat_file, spec.preferred_terminal.as_deref())
    };
    if result.is_ok() && preferred == Some("gitbash") {
        let _ = fs::remove_file(&bat_file);
    }
    fall_back_to_cmd_on_failure(result, spec.preferred_terminal.as_deref(), &bat_file)
}

// ---------------------------------------------------------------------------
// macOS
// ---------------------------------------------------------------------------

#[cfg(target_os = "macos")]
fn launch_local_macos(spec: &CliLaunchSpec) -> Result<(), String> {
    let script_file = std::env::temp_dir().join(unique_launch_script_name(
        "ai_toolbox_cli",
        &spec.safe_id,
        std::process::id(),
        "sh",
    ));
    let command_line = unix_command_line(&spec.program, &spec.args, shell_single_quote);
    let cleanup_paths = unix_cleanup_paths(spec, &script_file);
    let script = build_unix_session_script(
        &command_line,
        &unix_export_lines(&spec.env),
        &unix_cd_line(spec.cwd.as_deref()),
        &spec.banner,
        &cleanup_paths,
    );

    fs::write(&script_file, &script).map_err(|e| format!("Failed to write launch script: {e}"))?;
    {
        use std::os::unix::fs::PermissionsExt;
        // The script may export AI_TOOLBOX_CODEX_API_KEY; keep it owner-only.
        fs::set_permissions(&script_file, fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("Failed to set script permissions: {e}"))?;
    }

    let applescript = format!(
        r#"tell application "Terminal"
    activate
    do script {cmd}
end tell"#,
        cmd = applescript_string_literal(&format!(
            "exec sh {}",
            shell_single_quote(&script_file.to_string_lossy())
        )),
    );

    let output = Command::new("osascript")
        .arg("-e")
        .arg(applescript)
        .output()
        .map_err(|e| format!("Failed to run osascript: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "Terminal.app launch failed (exit {:?}): {stderr}",
            output.status.code()
        ));
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn applescript_string_literal(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}

// ---------------------------------------------------------------------------
// Linux
// ---------------------------------------------------------------------------

#[cfg(target_os = "linux")]
fn launch_local_linux(spec: &CliLaunchSpec) -> Result<(), String> {
    let script_file = std::env::temp_dir().join(unique_launch_script_name(
        "ai_toolbox_cli",
        &spec.safe_id,
        std::process::id(),
        "sh",
    ));
    let command_line = unix_command_line(&spec.program, &spec.args, shell_single_quote);
    let cleanup_paths = unix_cleanup_paths(spec, &script_file);
    let script = build_unix_session_script(
        &command_line,
        &unix_export_lines(&spec.env),
        &unix_cd_line(spec.cwd.as_deref()),
        &spec.banner,
        &cleanup_paths,
    );

    fs::write(&script_file, &script).map_err(|e| format!("Failed to write launch script: {e}"))?;
    {
        use std::os::unix::fs::PermissionsExt;
        // The script may export AI_TOOLBOX_CODEX_API_KEY; keep it owner-only.
        fs::set_permissions(&script_file, fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("Failed to set script permissions: {e}"))?;
    }

    let terminals = [
        ("gnome-terminal", vec!["--".to_string()]),
        ("konsole", vec!["-e".to_string()]),
        ("xfce4-terminal", vec!["-e".to_string()]),
        ("x-terminal-emulator", vec!["-e".to_string()]),
        ("alacritty", vec!["-e".to_string()]),
        ("kitty", vec!["-e".to_string()]),
    ];

    let mut last_error = String::from("No usable terminal found");
    for (terminal, args) in terminals {
        let mut command = Command::new(terminal);
        command.args(&args);
        command.arg("sh");
        command.arg(&script_file);
        match command.spawn() {
            Ok(_) => return Ok(()),
            Err(e) => last_error = format!("Failed to launch {terminal}: {e}"),
        }
    }

    let _ = fs::remove_file(&script_file);
    for path in &spec.cleanup_paths {
        let _ = fs::remove_file(path);
    }
    Err(last_error)
}

#[cfg(test)]
mod tests {
    use super::{
        batch_set_lines, build_local_windows_batch_content, build_windows_batch_script,
        escape_windows_batch_quoted_value, is_windows_batch_script_path, quote_for_batch,
        resolve_bash_program, shell_single_quote, unique_launch_script_name,
        windows_batch_preamble, windows_path_to_msys_path, windows_terminal_start_args,
        CliLaunchSpec,
    };
    use std::path::{Path, PathBuf};

    #[test]
    fn detects_windows_batch_cli_shims() {
        assert!(is_windows_batch_script_path("C:\\x\\codex.cmd"));
        assert!(is_windows_batch_script_path("\"C:\\x\\codex.BAT\""));
        assert!(!is_windows_batch_script_path("C:\\x\\codex.exe"));
    }

    #[test]
    fn windows_paths_convert_to_msys_form() {
        assert_eq!(
            windows_path_to_msys_path(Path::new("C:\\Program Files\\Codex\\codex.exe")),
            "/c/Program Files/Codex/codex.exe"
        );
        assert_eq!(
            windows_path_to_msys_path(Path::new("\\\\server\\share\\codex")),
            "//server/share/codex"
        );
    }

    #[test]
    fn shell_quoting_escapes_single_quotes() {
        assert_eq!(shell_single_quote("a'b"), "'a'\"'\"'b'");
    }

    #[test]
    fn batch_shims_resolve_to_extensionless_sibling_when_present() {
        // Without a sibling the shim path is still converted to POSIX form.
        let resolved = resolve_bash_program("C:\\missing\\codex.cmd");
        assert_eq!(resolved, "/c/missing/codex.cmd");
    }

    #[test]
    fn windows_batch_preamble_switches_to_utf8_before_anything_else() {
        // cmd decodes the script with the system ANSI code page, so the switch
        // must be the first (ASCII) line, before `@echo off` and any path.
        assert_eq!(windows_batch_preamble(), "@chcp 65001>nul\r\n@echo off\r\n");
    }

    #[test]
    fn windows_batch_without_cwd_cleans_up_linearly() {
        let script = build_windows_batch_script(
            "set \"CODEX_HOME=D:\\x\"\r\n",
            None,
            "echo banner\r\ncodex --profile p\r\n",
            "del \"C:\\Temp\\a.json\" >nul 2>&1\r\n",
        );

        assert!(script.starts_with("@chcp 65001>nul\r\n@echo off\r\n"));
        assert!(!script.contains("pushd"));
        assert!(!script.contains("goto :"));
        assert!(script.contains("codex --profile p\r\n"));
        assert_eq!(script.matches("del \"C:\\Temp\\a.json\"").count(), 1);
        assert!(script.ends_with("(goto) 2>nul & del \"%~f0\"\r\n"));
    }

    #[test]
    fn quoted_batch_values_only_double_percent() {
        // `(`, `&`, `^` are literal inside quotes; caret-escaping them would
        // put a caret in the path. `%` still expands, so it is doubled.
        assert_eq!(
            escape_windows_batch_quoted_value(r"D:\新建文件夹 (2)\A&B^C%D"),
            r"D:\新建文件夹 (2)\A&B^C%%D"
        );
        assert_eq!(
            batch_set_lines(&[(
                "CODEX_HOME".to_string(),
                r"C:\Users\A&B (x)\100%".to_string()
            )]),
            "set \"CODEX_HOME=C:\\Users\\A&B (x)\\100%%\""
        );
    }

    #[test]
    fn batch_arguments_double_percent_before_quoting() {
        assert_eq!(quote_for_batch("100%"), "\"100%%\"");
        assert_eq!(
            quote_for_batch(r"C:\Users\A&B (x)\100%"),
            "\"C:\\Users\\A&B (x)\\100%%\""
        );
        assert_eq!(quote_for_batch("codex"), "codex");
    }

    #[test]
    fn windows_batch_stops_before_the_cli_when_the_folder_cannot_be_opened() {
        let script = build_windows_batch_script(
            "set \"CODEX_HOME=D:\\x\"\r\n",
            Some(Path::new(r"D:\项目 (2)&测试^目录%")),
            "echo banner\r\ncodex --profile p\r\n",
            "del \"C:\\Temp\\a.json\" >nul 2>&1\r\n",
        );

        assert!(script.starts_with("@chcp 65001>nul\r\n@echo off\r\n"));
        assert!(script.contains("pushd \"D:\\项目 (2)&测试^目录%%\"\r\n"));
        assert!(script.contains("if errorlevel 1 goto :ai_toolbox_launch_failed\r\n"));

        // The CLI sits between the pushd guard and the jump over the failure
        // block, so a failed pushd never reaches it.
        let cli = script.find("codex --profile p").unwrap();
        let jump_cleanup = script.find("goto :ai_toolbox_cleanup").unwrap();
        let failed_label = script.find("\r\n:ai_toolbox_launch_failed\r\n").unwrap();
        assert!(cli < jump_cleanup);
        assert!(jump_cleanup < failed_label);

        // Both paths fall through to one cleanup block: no temp settings leak
        // and the launcher deletes itself on failure too.
        assert_eq!(script.matches("del \"C:\\Temp\\a.json\"").count(), 1);
        let cleanup_label = script.find("\r\n:ai_toolbox_cleanup\r\n").unwrap();
        assert!(failed_label < cleanup_label);
        assert!(cleanup_label < script.find("del \"C:\\Temp\\a.json\"").unwrap());
        assert!(script.ends_with("(goto) 2>nul & del \"%~f0\"\r\n"));
    }

    #[test]
    fn launch_script_names_include_a_unique_random_suffix() {
        let first = unique_launch_script_name("ai_toolbox_cli", "provider-a", 4242, "bat");
        let second = unique_launch_script_name("ai_toolbox_cli", "provider-a", 4242, "bat");
        assert_ne!(first, second);
        assert!(first.starts_with("ai_toolbox_cli_provider-a_4242_"));
        assert!(first.ends_with(".bat"));
        // 12 hex chars before the extension.
        let suffix = first
            .strip_prefix("ai_toolbox_cli_provider-a_4242_")
            .and_then(|rest| rest.strip_suffix(".bat"))
            .unwrap();
        assert_eq!(suffix.len(), 12);
        assert!(suffix.chars().all(|ch| ch.is_ascii_hexdigit()));

        let wsl = unique_launch_script_name("ai_toolbox_cli_wsl", "provider-a", 4242, "bat");
        assert!(wsl.starts_with("ai_toolbox_cli_wsl_provider-a_4242_"));
        assert!(wsl.ends_with(".bat"));
        assert_ne!(wsl, first);
    }

    #[test]
    fn local_windows_batch_wraps_env_in_setlocal_and_injects_batch_vars() {
        let overrides = [
            "model_provider='custom'".to_string(),
            "model_providers.custom={base_url='https://relay.example/v1'}&more".to_string(),
        ];
        let spec = CliLaunchSpec {
            program: r"C:\Program Files\Codex\codex.cmd".to_string(),
            args: vec!["-c".to_string(), overrides[0].clone()],
            env: vec![
                ("CODEX_HOME".to_string(), r"C:\Users\me\.codex".to_string()),
                (
                    "AI_TOOLBOX_CODEX_API_KEY".to_string(),
                    "sk-test".to_string(),
                ),
            ],
            cwd: None,
            cleanup_paths: vec![PathBuf::from(r"C:\Temp\aitb-codex-catalog-a.json")],
            banner: "Using temporary Codex overrides".to_string(),
            safe_id: "provider-a".to_string(),
            preferred_terminal: None,
            batch_vars: vec![
                ("AI_TOOLBOX_CODEX_C0".to_string(), overrides[0].clone()),
                ("AI_TOOLBOX_CODEX_C1".to_string(), overrides[1].clone()),
            ],
            windows_args: Some(vec![
                "-c".to_string(),
                "\"%AI_TOOLBOX_CODEX_C0%\"".to_string(),
                "-c".to_string(),
                "\"%AI_TOOLBOX_CODEX_C1%\"".to_string(),
                "--dangerously-bypass-approvals-and-sandbox".to_string(),
            ]),
        };

        let content = build_local_windows_batch_content(&spec).unwrap();

        assert!(content.starts_with(
            "@chcp 65001>nul\r\n@echo off\r\nsetlocal DisableDelayedExpansion\r\n"
        ));
        assert!(content.contains("set \"CODEX_HOME=C:\\Users\\me\\.codex\"\r\n"));
        assert!(content.contains("set \"AI_TOOLBOX_CODEX_API_KEY=sk-test\"\r\n"));
        assert!(content.contains("set \"AI_TOOLBOX_CODEX_C0=model_provider='custom'\"\r\n"));
        assert!(content.contains(
            "call \"C:\\Program Files\\Codex\\codex.cmd\" -c \"%AI_TOOLBOX_CODEX_C0%\" -c \"%AI_TOOLBOX_CODEX_C1%\" --dangerously-bypass-approvals-and-sandbox\r\n"
        ));

        let setlocal = content.find("setlocal DisableDelayedExpansion").unwrap();
        let command = content.find("call ").unwrap();
        let endlocal = content.find("endlocal").unwrap();
        let del_catalog = content
            .find("del \"C:\\Temp\\aitb-codex-catalog-a.json\" >nul 2>&1")
            .unwrap();
        assert!(setlocal < command);
        assert!(command < endlocal);
        assert!(endlocal < del_catalog);
        assert!(content.ends_with("(goto) 2>nul & del \"%~f0\"\r\n"));
    }

    #[test]
    fn local_windows_batch_ends_setlocal_on_pushd_failure_too() {
        let spec = CliLaunchSpec {
            program: "codex".to_string(),
            args: vec!["-c".to_string(), "model='gpt-5'".to_string()],
            env: vec![("CODEX_HOME".to_string(), r"D:\x".to_string())],
            cwd: Some(PathBuf::from(r"D:\项目 (2)")),
            cleanup_paths: vec![],
            banner: "banner".to_string(),
            safe_id: "p1".to_string(),
            preferred_terminal: None,
            batch_vars: vec![],
            windows_args: None,
        };

        let content = build_local_windows_batch_content(&spec).unwrap();
        let command = content.find("codex -c model='gpt-5'").unwrap();
        let failed_label = content.find("\r\n:ai_toolbox_launch_failed\r\n").unwrap();
        let cleanup_label = content.find("\r\n:ai_toolbox_cleanup\r\n").unwrap();
        let endlocal = content.find("endlocal\r\n").unwrap();
        assert!(command < failed_label);
        assert!(failed_label < cleanup_label);
        assert!(cleanup_label < endlocal);
    }

    #[test]
    fn local_windows_batch_rejects_env_values_that_break_set_quotes() {
        for bad_value in ["sk-\"oops\"", "sk-\nnewline", "sk-\rreturn"] {
            let spec = CliLaunchSpec {
                program: "codex".to_string(),
                args: vec![],
                env: vec![("AI_TOOLBOX_CODEX_API_KEY".to_string(), bad_value.to_string())],
                cwd: None,
                cleanup_paths: vec![],
                banner: "banner".to_string(),
                safe_id: "p1".to_string(),
                preferred_terminal: None,
                batch_vars: vec![],
                windows_args: None,
            };
            let error = build_local_windows_batch_content(&spec).unwrap_err();
            assert!(error.contains("AI_TOOLBOX_CODEX_API_KEY"), "error={error}");
            assert!(error.contains("拒绝启动"), "error={error}");
        }
    }

    #[test]
    fn powershell_batch_path_escapes_single_quotes() {
        let (args, name) = windows_terminal_start_args(
            Some("powershell"),
            r"C:\Users\O'Neil\AppData\Local\Temp\ai_toolbox_cli_p1_1_abcd.bat",
        );
        assert_eq!(name, "PowerShell");
        assert_eq!(
            args.last().unwrap(),
            r"& 'C:\Users\O''Neil\AppData\Local\Temp\ai_toolbox_cli_p1_1_abcd.bat'"
        );
    }
}
