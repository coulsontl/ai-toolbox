//! User-approved local executables for plugin extensions.
//!
//! A tab can only ask the host to run an executable after the user has seen a
//! confirmation dialog: `prepare_process` validates the plugin, its
//! `process:spawn` permission, the executable, the argument list and the
//! working directory, then parks the request behind a short-lived random
//! approval token. The frontend asks the user; only `confirm_and_run_process`
//! can consume that token and run the process, so a plugin can never mint an
//! approval on its own.
//!
//! "Remember" decisions live in
//! `<app_data>/plugins/extension-process-grants.json` (atomic writes, same
//! folder temporary file). A remembered grant matches exactly one plugin,
//! executable path, argument list and working directory; every call still
//! re-checks the plugin record and its permission on the Rust side.
//!
//! `launch` starts a detached process with null stdio, never through
//! `cmd`/`sh`. `exec` runs a process with piped output, a hard timeout and
//! bounded stdout/stderr. On Windows an elevation-required spawn (error 740)
//! is retried through `ShellExecuteW`, which raises the normal UAC prompt.

use std::collections::HashMap;
use std::fs;
use std::io::{ErrorKind, Write as _};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::db::SqliteDbState;

use super::extension_fs;
use super::paths::PluginPaths;
use super::store;
use super::types::{ExtensionProcessGrant, InstalledPluginRecord};

pub const PROCESS_SPAWN_PERMISSION: &str = "process:spawn";

const GRANTS_FILE_LIMIT: usize = 4 * 1024 * 1024;
const APPROVAL_TTL: Duration = Duration::from_secs(120);
const MAX_PENDING_APPROVALS: usize = 64;
const DEFAULT_TIMEOUT_MS: u64 = 15_000;
const MIN_TIMEOUT_MS: u64 = 1_000;
const MAX_TIMEOUT_MS: u64 = 60_000;
const MAX_ARGS: usize = 64;
const MAX_ARG_BYTES: usize = 4 * 1024;
const MAX_OUTPUT_BYTES: usize = 256 * 1024;
const MAX_REASON_CHARS: usize = 500;
const UNKNOWN_APPROVAL_TOKEN: &str = "Unknown or expired process approval token";

/// Serializes grant file read-modify-write runs.
static GRANTS_LOCK: Mutex<()> = Mutex::new(());

/// One request from a plugin tab, validated before the user is asked.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ExtensionProcessPrepareRequest {
    /// Absolute path or `~/` path of the executable.
    pub path: Option<String>,
    /// An approved file or directory grant that contains the executable.
    pub grant_id: Option<String>,
    /// Path of the executable inside `grant_id`.
    pub rel_path: Option<String>,
    pub args: Vec<String>,
    /// Absolute path or `~/` path of the working directory.
    pub cwd: Option<String>,
    /// An approved directory grant used as the working directory.
    pub cwd_grant_id: Option<String>,
    pub cwd_rel_path: Option<String>,
    /// `launch` (default) or `exec`.
    pub mode: Option<String>,
    /// Timeout of `exec`, 1000..=60000 ms.
    pub timeout_ms: Option<u64>,
    pub reason: Option<String>,
}

/// A validated process request waiting for the user's decision.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreparedProcessRequest {
    pub approval_token: String,
    pub executable_path: String,
    pub args: Vec<String>,
    pub cwd: String,
    pub mode: String,
    pub reason: String,
    pub already_approved: bool,
}

struct PendingProcessApproval {
    plugin_id: String,
    /// `launch` | `exec`.
    mode: String,
    /// Canonical executable path.
    executable_path: PathBuf,
    args: Vec<String>,
    /// Canonical working directory.
    cwd: PathBuf,
    timeout_ms: u64,
    reason: String,
    created: Instant,
}

/// Approvals waiting for the user's dialog, keyed by their random token.
static PENDING_APPROVALS: LazyLock<Mutex<HashMap<String, PendingProcessApproval>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn lock_grants() -> MutexGuard<'static, ()> {
    GRANTS_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn lock_pending() -> MutexGuard<'static, HashMap<String, PendingProcessApproval>> {
    PENDING_APPROVALS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn now_rfc3339() -> String {
    chrono::Local::now().to_rfc3339()
}

fn random_hex(byte_count: usize) -> Result<String, String> {
    let mut buffer = vec![0u8; byte_count];
    SystemRandom::new()
        .fill(&mut buffer)
        .map_err(|_| "Failed to generate a secure random token".to_string())?;
    Ok(hex::encode(buffer))
}

// ---- grant storage ----------------------------------------------------------

fn load_grants(paths: &PluginPaths) -> Result<Vec<ExtensionProcessGrant>, String> {
    let path = paths.extension_process_grants_path();
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("Failed to read '{}': {error}", path.display())),
    };
    if bytes.len() > GRANTS_FILE_LIMIT {
        return Err("The process grant file is too large".to_string());
    }
    serde_json::from_slice(&bytes)
        .map_err(|error| format!("Invalid process grant file '{}': {error}", path.display()))
}

fn save_grants(paths: &PluginPaths, grants: &[ExtensionProcessGrant]) -> Result<(), String> {
    let path = paths.extension_process_grants_path();
    let bytes = serde_json::to_vec_pretty(grants)
        .map_err(|error| format!("Failed to serialize process grants: {error}"))?;
    write_atomic(&path, &bytes)
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| format!("'{}' has no parent folder", path.display()))?;
    fs::create_dir_all(parent)
        .map_err(|error| format!("Failed to create '{}': {error}", parent.display()))?;
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("process-grants");
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let temporary = parent.join(format!(".{file_name}.{}.{nonce}.tmp", std::process::id()));
    let write_result = (|| -> std::io::Result<()> {
        let mut file = fs::File::create(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()
    })();
    if let Err(error) = write_result {
        let _ = fs::remove_file(&temporary);
        return Err(format!(
            "Failed to write '{}': {error}",
            temporary.display()
        ));
    }
    if let Err(error) = rename_retrying_sharing_violation(&temporary, path) {
        let _ = fs::remove_file(&temporary);
        return Err(format!("Failed to replace '{}': {error}", path.display()));
    }
    Ok(())
}

fn rename_retrying_sharing_violation(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut last_error = None;
    for attempt in 0..3 {
        match fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(error) => {
                let sharing_violation = cfg!(windows) && error.raw_os_error() == Some(32);
                if !sharing_violation {
                    return Err(error);
                }
                last_error = Some(error);
                if attempt < 2 {
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        }
    }
    Err(last_error.expect("a failed rename always records its error"))
}

fn same_grant(
    grant: &ExtensionProcessGrant,
    plugin_id: &str,
    executable_path: &str,
    args: &[String],
    cwd: &str,
) -> bool {
    grant.plugin_id == plugin_id
        && grant.executable_path == executable_path
        && grant.args == args
        && grant.cwd.as_deref() == Some(cwd)
}

// ---- plugin / permission checks ---------------------------------------------

fn require_plugin(
    db: &SqliteDbState,
    plugin_id: &str,
) -> Result<InstalledPluginRecord, String> {
    store::get_installed_plugin(db, plugin_id)?
        .ok_or_else(|| format!("Plugin '{plugin_id}' is not installed"))
}

fn require_enabled_plugin(
    db: &SqliteDbState,
    plugin_id: &str,
) -> Result<InstalledPluginRecord, String> {
    let record = require_plugin(db, plugin_id)?;
    if !record.enabled {
        return Err(format!("Plugin '{plugin_id}' is disabled"));
    }
    Ok(record)
}

fn require_permission(record: &InstalledPluginRecord, permission: &str) -> Result<(), String> {
    if !record
        .permissions
        .iter()
        .any(|declared| declared == permission)
    {
        return Err(format!(
            "Plugin '{}' does not declare the '{permission}' permission",
            record.display_name
        ));
    }
    Ok(())
}

// ---- request validation -----------------------------------------------------

fn validate_raw_path(raw: &str, what: &str) -> Result<(), String> {
    if raw.is_empty() {
        return Err(format!("The {what} path is empty"));
    }
    if raw.contains('\0') {
        return Err("NUL bytes are not allowed in paths".to_string());
    }
    if raw.chars().any(char::is_control) {
        return Err("Control characters are not allowed in paths".to_string());
    }
    Ok(())
}

fn resolve_executable(
    paths: &PluginPaths,
    plugin_id: &str,
    request: &ExtensionProcessPrepareRequest,
) -> Result<PathBuf, String> {
    let grant_id = request
        .grant_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    if let Some(grant_id) = grant_id {
        let grant = extension_fs::find_grant(paths, plugin_id, grant_id)?;
        let rel_path = request.rel_path.as_deref().unwrap_or("");
        // A file grant is usable only when it names the executable itself.
        if grant.kind != "dir" && !(grant.kind == "file" && rel_path.is_empty()) {
            return Err("The executable grant must be a folder or a single file".to_string());
        }
        return extension_fs::resolve_grant_file(&grant, rel_path);
    }

    let raw = request
        .path
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let Some(raw) = raw else {
        return Err("A path or grantId is required to run an executable".to_string());
    };
    validate_raw_path(raw, "executable")?;
    let expanded = extension_fs::expand_declared_path(raw)?;
    let metadata = fs::metadata(&expanded)
        .map_err(|error| format!("Failed to read '{}': {error}", expanded.display()))?;
    if !metadata.is_file() {
        return Err(format!("'{}' is not a file", expanded.display()));
    }
    fs::canonicalize(&expanded)
        .map_err(|error| format!("Failed to resolve '{}': {error}", expanded.display()))
}

fn resolve_working_directory(
    paths: &PluginPaths,
    plugin_id: &str,
    request: &ExtensionProcessPrepareRequest,
    executable: &Path,
) -> Result<PathBuf, String> {
    let grant_id = request
        .cwd_grant_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    if let Some(grant_id) = grant_id {
        let grant = extension_fs::find_grant(paths, plugin_id, grant_id)?;
        if grant.kind != "dir" {
            return Err("The working-directory grant must be a folder".to_string());
        }
        let rel_path = request.cwd_rel_path.as_deref().unwrap_or("");
        let target = extension_fs::resolve_grant_existing(&grant, rel_path, true)?
            .ok_or_else(|| "The working directory does not exist".to_string())?;
        let metadata = fs::metadata(&target)
            .map_err(|error| format!("Failed to read '{}': {error}", target.display()))?;
        if !metadata.is_dir() {
            return Err(format!("'{}' is not a folder", target.display()));
        }
        return Ok(target);
    }

    let raw = request
        .cwd
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    if let Some(raw) = raw {
        validate_raw_path(raw, "working directory")?;
        let expanded = extension_fs::expand_declared_path(raw)?;
        let metadata = fs::metadata(&expanded)
            .map_err(|error| format!("Failed to read '{}': {error}", expanded.display()))?;
        if !metadata.is_dir() {
            return Err(format!("'{}' is not a folder", expanded.display()));
        }
        return fs::canonicalize(&expanded)
            .map_err(|error| format!("Failed to resolve '{}': {error}", expanded.display()));
    }

    executable
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| format!("'{}' has no parent folder", executable.display()))
}

fn validate_args(args: &[String]) -> Result<(), String> {
    if args.len() > MAX_ARGS {
        return Err(format!("At most {MAX_ARGS} arguments are allowed"));
    }
    for argument in args {
        if argument.len() > MAX_ARG_BYTES {
            return Err(format!("One argument is at most {MAX_ARG_BYTES} bytes"));
        }
        if argument.contains('\0') {
            return Err("NUL bytes are not allowed in arguments".to_string());
        }
    }
    Ok(())
}

fn normalize_mode(raw: Option<&str>) -> Result<String, String> {
    let mode = raw.map(str::trim).unwrap_or("");
    if mode.is_empty() {
        return Ok("launch".to_string());
    }
    match mode {
        "launch" | "exec" => Ok(mode.to_string()),
        other => Err(format!("Unknown process mode '{other}': use launch or exec")),
    }
}

fn default_reason(mode: &str, executable: &Path) -> String {
    let name = executable
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| executable.to_string_lossy().to_string());
    if mode == "exec" {
        format!("Run {name} and read its output")
    } else {
        format!("Launch {name}")
    }
}

fn normalize_reason(
    request: &ExtensionProcessPrepareRequest,
    mode: &str,
    executable: &Path,
) -> String {
    let reason = request.reason.as_deref().map(str::trim).unwrap_or("");
    if reason.is_empty() {
        return default_reason(mode, executable);
    }
    reason.chars().take(MAX_REASON_CHARS).collect()
}

// ---- pending approvals ------------------------------------------------------

fn insert_pending(approval: PendingProcessApproval) -> Result<String, String> {
    let mut pending = lock_pending();
    pending.retain(|_, item| item.created.elapsed() <= APPROVAL_TTL);
    while pending.len() >= MAX_PENDING_APPROVALS {
        let Some(oldest) = pending
            .iter()
            .min_by_key(|(_, item)| item.created)
            .map(|(token, _)| token.clone())
        else {
            break;
        };
        pending.remove(&oldest);
    }
    let token = loop {
        let candidate = random_hex(16)?;
        if !pending.contains_key(&candidate) {
            break candidate;
        }
    };
    pending.insert(token.clone(), approval);
    Ok(token)
}

fn take_pending(
    plugin_id: &str,
    approval_token: &str,
) -> Result<PendingProcessApproval, String> {
    let mut pending = lock_pending();
    let Some(approval) = pending.remove(approval_token) else {
        return Err(UNKNOWN_APPROVAL_TOKEN.to_string());
    };
    if approval.plugin_id != plugin_id || approval.created.elapsed() > APPROVAL_TTL {
        return Err(UNKNOWN_APPROVAL_TOKEN.to_string());
    }
    Ok(approval)
}

fn remember_grant(
    paths: &PluginPaths,
    plugin_id: &str,
    approval: &PendingProcessApproval,
) -> Result<(), String> {
    let executable_path = approval.executable_path.to_string_lossy().to_string();
    let cwd = approval.cwd.to_string_lossy().to_string();
    let label = approval
        .executable_path
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_default();

    let _guard = lock_grants();
    let mut grants = load_grants(paths)?;
    if grants.iter().any(|grant| {
        same_grant(grant, plugin_id, &executable_path, &approval.args, &cwd)
    }) {
        return Ok(());
    }
    grants.push(ExtensionProcessGrant {
        id: format!("proc-{}", random_hex(6)?),
        plugin_id: plugin_id.to_string(),
        executable_path,
        args: approval.args.clone(),
        cwd: Some(cwd),
        label,
        granted_at: now_rfc3339(),
    });
    save_grants(paths, &grants)
}

// ---- prepare / confirm ------------------------------------------------------

/// Validate one process request and park it behind an approval token.
///
/// Nothing is executed here; the caller shows the user the prepared fields and
/// decides whether to confirm or cancel.
pub fn prepare_process(
    db: &SqliteDbState,
    paths: &PluginPaths,
    plugin_id: &str,
    request: &ExtensionProcessPrepareRequest,
) -> Result<PreparedProcessRequest, String> {
    let record = require_enabled_plugin(db, plugin_id)?;
    require_permission(&record, PROCESS_SPAWN_PERMISSION)?;

    let executable = resolve_executable(paths, plugin_id, request)?;
    let cwd = resolve_working_directory(paths, plugin_id, request, &executable)?;
    validate_args(&request.args)?;

    let mode = normalize_mode(request.mode.as_deref())?;
    let timeout_ms = request
        .timeout_ms
        .unwrap_or(DEFAULT_TIMEOUT_MS)
        .clamp(MIN_TIMEOUT_MS, MAX_TIMEOUT_MS);
    let reason = normalize_reason(request, &mode, &executable);

    let executable_text = executable.to_string_lossy().to_string();
    let cwd_text = cwd.to_string_lossy().to_string();
    let already_approved = load_grants(paths)?.iter().any(|grant| {
        same_grant(grant, plugin_id, &executable_text, &request.args, &cwd_text)
    });

    let approval_token = insert_pending(PendingProcessApproval {
        plugin_id: plugin_id.to_string(),
        mode: mode.clone(),
        executable_path: executable,
        args: request.args.clone(),
        cwd,
        timeout_ms,
        reason: reason.clone(),
        created: Instant::now(),
    })?;

    Ok(PreparedProcessRequest {
        approval_token,
        executable_path: executable_text,
        args: request.args.clone(),
        cwd: cwd_text,
        mode,
        reason,
        already_approved,
    })
}

/// Consume one approval token and run the process.
///
/// The token is removed before anything else happens, so a replayed or
/// expired token can never start a second process.
pub async fn confirm_and_run_process(
    db: &SqliteDbState,
    paths: &PluginPaths,
    plugin_id: &str,
    approval_token: &str,
    remember: bool,
) -> Result<Value, String> {
    let approval = take_pending(plugin_id, approval_token)?;
    let record = require_enabled_plugin(db, plugin_id)?;
    require_permission(&record, PROCESS_SPAWN_PERMISSION)?;

    if remember {
        remember_grant(paths, plugin_id, &approval)?;
    }

    log::debug!(
        "Running approved process for plugin '{}' ({}, {}): {}",
        plugin_id,
        approval.mode,
        approval.executable_path.display(),
        approval.reason
    );

    match approval.mode.as_str() {
        "launch" => launch_process(&approval),
        "exec" => run_process(&approval).await,
        other => Err(format!("Unknown process mode '{other}'")),
    }
}

// ---- launch / exec ----------------------------------------------------------

fn launch_process(approval: &PendingProcessApproval) -> Result<Value, String> {
    let mut command = std::process::Command::new(&approval.executable_path);
    command
        .args(&approval.args)
        .current_dir(&approval.cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    let error = match command.spawn() {
        Ok(child) => {
            // Detached: the host never waits for a launched program.
            return Ok(json!({
                "launched": true,
                "pid": child.id(),
                "elevated": false,
            }));
        }
        Err(error) => error,
    };
    #[cfg(windows)]
    if error.raw_os_error() == Some(740) {
        // ERROR_ELEVATION_REQUIRED: the shell can raise the UAC prompt.
        return launch_elevated(approval);
    }
    Err(format!(
        "Failed to launch '{}': {error}",
        approval.executable_path.display()
    ))
}

#[cfg(windows)]
fn launch_elevated(approval: &PendingProcessApproval) -> Result<Value, String> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    fn wide(value: &OsStr) -> Vec<u16> {
        value.encode_wide().chain(std::iter::once(0)).collect()
    }

    let operation = wide(OsStr::new("open"));
    let file = wide(approval.executable_path.as_os_str());
    let parameters = wide(OsStr::new(&quote_windows_arguments(&approval.args)));
    let directory = wide(approval.cwd.as_os_str());

    // Safety: every pointer refers to a live NUL-terminated UTF-16 buffer for
    // the duration of the call, and `hwnd` is intentionally null (no owner
    // window; the shell still raises the UAC prompt).
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            operation.as_ptr(),
            file.as_ptr(),
            parameters.as_ptr(),
            directory.as_ptr(),
            SW_SHOWNORMAL,
        )
    };
    let code = result as isize;
    if code <= 32 {
        return Err(format!(
            "Failed to launch '{}' elevated (ShellExecuteW returned {code})",
            approval.executable_path.display()
        ));
    }
    Ok(json!({
        "launched": true,
        "pid": Value::Null,
        "elevated": true,
    }))
}

/// Join arguments the way the Windows CRT parses a command line.
///
/// Backslashes are doubled only before a quote or at the end of an argument
/// (where they would otherwise escape the closing quote). Empty arguments and
/// arguments containing spaces, tabs, quotes or a trailing backslash are
/// wrapped in double quotes. `ShellExecuteW` never goes through `cmd`, so
/// shell metacharacters stay literal.
#[cfg_attr(not(windows), allow(dead_code))]
fn quote_windows_arguments(args: &[String]) -> String {
    args.iter()
        .map(|argument| quote_windows_argument(argument))
        .collect::<Vec<_>>()
        .join(" ")
}

fn quote_windows_argument(argument: &str) -> String {
    if !needs_windows_quotes(argument) {
        return argument.to_string();
    }
    let mut quoted = String::with_capacity(argument.len() + 2);
    quoted.push('"');
    let mut backslashes = 0usize;
    for character in argument.chars() {
        match character {
            '\\' => backslashes += 1,
            '"' => {
                push_backslashes(&mut quoted, backslashes * 2 + 1);
                quoted.push('"');
                backslashes = 0;
            }
            _ => {
                push_backslashes(&mut quoted, backslashes);
                quoted.push(character);
                backslashes = 0;
            }
        }
    }
    push_backslashes(&mut quoted, backslashes * 2);
    quoted.push('"');
    quoted
}

fn needs_windows_quotes(argument: &str) -> bool {
    argument.is_empty()
        || argument.ends_with('\\')
        || argument
            .chars()
            .any(|character| matches!(character, ' ' | '\t' | '"'))
}

fn push_backslashes(buffer: &mut String, count: usize) {
    for _ in 0..count {
        buffer.push('\\');
    }
}

async fn read_capped<R>(reader: R) -> Vec<u8>
where
    R: tokio::io::AsyncRead + Unpin,
{
    use tokio::io::AsyncReadExt;

    let mut limited = reader.take(MAX_OUTPUT_BYTES as u64);
    let mut buffer = Vec::new();
    let _ = limited.read_to_end(&mut buffer).await;
    // Keep draining the pipe without storing anything else: a chatty child
    // must never block on a full pipe and turn truncation into a timeout.
    let mut rest = limited.into_inner();
    let _ = tokio::io::copy(&mut rest, &mut tokio::io::sink()).await;
    buffer
}

async fn run_process(approval: &PendingProcessApproval) -> Result<Value, String> {
    let mut command = tokio::process::Command::new(&approval.executable_path);
    command
        .args(&approval.args)
        .current_dir(&approval.cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW

    let mut child = command.spawn().map_err(|error| {
        format!(
            "Failed to run '{}': {error}",
            approval.executable_path.display()
        )
    })?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "Failed to capture the process output".to_string())?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| "Failed to capture the process output".to_string())?;
    let stdout_reader = tokio::spawn(read_capped(stdout));
    let stderr_reader = tokio::spawn(read_capped(stderr));

    let timeout = Duration::from_millis(approval.timeout_ms);
    match tokio::time::timeout(timeout, child.wait()).await {
        Ok(Ok(status)) => {
            let stdout = stdout_reader.await.unwrap_or_default();
            let stderr = stderr_reader.await.unwrap_or_default();
            Ok(json!({
                "exitCode": status.code(),
                "stdout": String::from_utf8_lossy(&stdout),
                "stderr": String::from_utf8_lossy(&stderr),
                "timedOut": false,
            }))
        }
        Ok(Err(error)) => {
            stdout_reader.abort();
            stderr_reader.abort();
            Err(format!(
                "Failed to wait for '{}': {error}",
                approval.executable_path.display()
            ))
        }
        Err(_) => {
            // `kill_on_drop` is a backstop; kill explicitly so the child is
            // reaped before the reply leaves.
            let _ = child.kill().await;
            stdout_reader.abort();
            stderr_reader.abort();
            Ok(json!({
                "exitCode": Value::Null,
                "stdout": "",
                "stderr": "",
                "timedOut": true,
            }))
        }
    }
}

// ---- cancellation / grant management ----------------------------------------

/// Drop one pending approval. Returns whether this plugin owned the token.
pub fn cancel_pending_process(plugin_id: &str, approval_token: &str) -> Result<bool, String> {
    let mut pending = lock_pending();
    match pending.remove(approval_token) {
        Some(approval) if approval.plugin_id == plugin_id => Ok(true),
        _ => Ok(false),
    }
}

/// Every remembered process grant of one plugin, in approval order.
pub fn list_process_grants(
    db: &SqliteDbState,
    paths: &PluginPaths,
    plugin_id: &str,
) -> Result<Vec<ExtensionProcessGrant>, String> {
    require_plugin(db, plugin_id)?;
    Ok(load_grants(paths)?
        .into_iter()
        .filter(|grant| grant.plugin_id == plugin_id)
        .collect())
}

/// Remove one remembered grant. Returns whether it existed.
pub fn revoke_process_grant(
    paths: &PluginPaths,
    plugin_id: &str,
    grant_id: &str,
) -> Result<bool, String> {
    let _guard = lock_grants();
    let mut grants = load_grants(paths)?;
    let before = grants.len();
    grants.retain(|grant| !(grant.plugin_id == plugin_id && grant.id == grant_id));
    let removed = grants.len() != before;
    if removed {
        save_grants(paths, &grants)?;
    }
    Ok(removed)
}

/// Remove every process grant of a plugin (called on uninstall with
/// `purgeData`).
pub fn purge_plugin_grants(paths: &PluginPaths, plugin_id: &str) -> Result<(), String> {
    let _guard = lock_grants();
    let mut grants = load_grants(paths)?;
    let before = grants.len();
    grants.retain(|grant| grant.plugin_id != plugin_id);
    if grants.len() != before {
        save_grants(paths, &grants)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::types::PluginKind;

    struct Fixture {
        _root: tempfile::TempDir,
        db: SqliteDbState,
        paths: PluginPaths,
        plugin_dir: PathBuf,
    }

    fn fixture(permissions: &[&str]) -> Fixture {
        let root = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(root.path());
        paths.ensure_dirs().unwrap();
        let plugin_dir = root.path().join("workspace");
        fs::create_dir_all(&plugin_dir).unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        store::upsert_installed_plugin(
            &db,
            &InstalledPluginRecord {
                id: "ext-demo".to_string(),
                package_name: "ext-demo".to_string(),
                display_name: "Extension Demo".to_string(),
                kind: PluginKind::Extension,
                enabled: true,
                source_type: "local".to_string(),
                permissions: permissions.iter().map(|value| value.to_string()).collect(),
                ..InstalledPluginRecord::default()
            },
        )
        .unwrap();
        Fixture {
            _root: root,
            db,
            paths,
            plugin_dir,
        }
    }

    #[test]
    fn prepare_requires_the_process_spawn_permission() {
        let fixture = fixture(&[extension_fs::FS_READ_PERMISSION]);
        let executable = std::env::current_exe().unwrap();
        let error = prepare_process(
            &fixture.db,
            &fixture.paths,
            "ext-demo",
            &ExtensionProcessPrepareRequest {
                path: Some(executable.to_string_lossy().to_string()),
                ..ExtensionProcessPrepareRequest::default()
            },
        )
        .unwrap_err();
        assert!(error.contains(PROCESS_SPAWN_PERMISSION), "{error}");
    }

    #[tokio::test]
    async fn cancelled_approval_tokens_cannot_run_anything() {
        let fixture = fixture(&[PROCESS_SPAWN_PERMISSION]);
        let executable = std::env::current_exe().unwrap();
        let prepared = prepare_process(
            &fixture.db,
            &fixture.paths,
            "ext-demo",
            &ExtensionProcessPrepareRequest {
                path: Some(executable.to_string_lossy().to_string()),
                args: vec!["--help".to_string()],
                ..ExtensionProcessPrepareRequest::default()
            },
        )
        .unwrap();
        assert_eq!(prepared.mode, "launch");
        assert_eq!(prepared.approval_token.len(), 32);
        assert!(prepared
            .approval_token
            .chars()
            .all(|character| character.is_ascii_hexdigit()));
        assert!(!prepared.already_approved);

        assert!(cancel_pending_process("ext-demo", &prepared.approval_token).unwrap());
        assert!(!cancel_pending_process("ext-demo", &prepared.approval_token).unwrap());

        // The token is gone, so this fails before any process is spawned.
        let error = confirm_and_run_process(
            &fixture.db,
            &fixture.paths,
            "ext-demo",
            &prepared.approval_token,
            false,
        )
        .await
        .unwrap_err();
        assert_eq!(error, UNKNOWN_APPROVAL_TOKEN);
    }

    #[test]
    fn grant_relative_paths_cannot_escape_the_grant_root() {
        let fixture = fixture(&[PROCESS_SPAWN_PERMISSION]);
        let outside_executable = fixture.plugin_dir.parent().unwrap().join("outside.bin");
        fs::write(&outside_executable, b"not an executable").unwrap();
        let grant = extension_fs::register_picked_grant(
            &fixture.db,
            &fixture.paths,
            "ext-demo",
            &fixture.plugin_dir.to_string_lossy(),
            "dir",
            "read",
            "Workspace",
        )
        .unwrap();

        let error = prepare_process(
            &fixture.db,
            &fixture.paths,
            "ext-demo",
            &ExtensionProcessPrepareRequest {
                grant_id: Some(grant.id),
                rel_path: Some("../outside.bin".to_string()),
                ..ExtensionProcessPrepareRequest::default()
            },
        )
        .unwrap_err();
        assert!(
            error.contains("granted") || error.contains("..") || error.contains("inside"),
            "{error}"
        );
    }

    #[test]
    fn windows_arguments_are_quoted_like_the_crt_expects() {
        assert_eq!(quote_windows_argument("plain"), "plain");
        assert_eq!(quote_windows_argument("a b"), "\"a b\"");
        assert_eq!(quote_windows_argument("say \"hi\""), "\"say \\\"hi\\\"\"");
        assert_eq!(quote_windows_argument("C:\\path\\"), "\"C:\\path\\\\\"");
        assert_eq!(
            quote_windows_arguments(&["a b".to_string(), "say \"hi\"".to_string()]),
            "\"a b\" \"say \\\"hi\\\"\""
        );
    }
}
