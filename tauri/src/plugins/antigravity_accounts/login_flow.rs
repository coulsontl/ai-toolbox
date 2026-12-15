//! Official Antigravity sign-in flows, delegated to the unmodified `agy` CLI
//! or the Antigravity Desktop app.
//!
//! Three surfaces, in priority order:
//!
//! 1. **ACP** — `agy acp --login` prints the Google authorization URL, waits
//!    for a pasted code/callback URL on stdin, then writes the credential to
//!    the OS store itself. We block its own browser launch so the UI controls
//!    when the page opens.
//! 2. **Terminal** — older `agy` builds without `acp --login`: the current
//!    credential is recovered and temporarily removed, a terminal is opened
//!    with `agy`, and the keychain is polled for the new login.
//! 3. **Desktop** — no `agy`, but Antigravity Desktop is installed. The app and
//!    the CLI share the same OS credential, so we only observe the store.
//!
//! Cancelling, timing out or quitting with an empty store restores the login
//! that was temporarily removed.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant, SystemTime};

use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::ChildStdin;
use tokio::sync::{oneshot, watch, Mutex as AsyncMutex};

use super::cli_locator;
use super::credential_store::{CredentialStore, OsCredentialStore};
use super::{identity, stash, AntigravityOfficialAccount, LiveCredential};

pub const LOGIN_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const LINK_WAIT: Duration = Duration::from_secs(30);
const HELP_TIMEOUT: Duration = Duration::from_secs(15);
const ANTIGRAVITY_CODE_REDIRECT_URI: &str = "https://antigravity.google/oauth-callback";
const MAX_AUTHORIZATION_URL_LEN: usize = 16_384;
const MAX_STATE_LEN: usize = 512;
const MAX_CODE_LEN: usize = 2_048;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedAuthUrl {
    pub authorization_url: String,
    pub redirect_uri: String,
    pub state: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpLoginExit {
    pub success: bool,
    pub message: String,
}

struct PasteTarget {
    auth_url: ParsedAuthUrl,
    stdin: std::sync::Arc<AsyncMutex<Option<ChildStdin>>>,
}

impl PasteTarget {
    async fn submit(&self, raw: &str) -> Result<(), String> {
        submit_paste_with(&self.auth_url, &self.stdin, raw).await
    }
}

pub struct RunningAcpLogin {
    pub auth_url: ParsedAuthUrl,
    stdin: std::sync::Arc<AsyncMutex<Option<ChildStdin>>>,
    cancel_tx: watch::Sender<bool>,
    done: oneshot::Receiver<AcpLoginExit>,
}

impl RunningAcpLogin {
    fn paste_target(&self) -> PasteTarget {
        PasteTarget {
            auth_url: self.auth_url.clone(),
            stdin: std::sync::Arc::clone(&self.stdin),
        }
    }

    fn cancel(&self) {
        let _ = self.cancel_tx.send(true);
    }

    /// Wait until the waiter task has reclaimed the child and closed stdin.
    async fn cancel_and_wait(&self) {
        self.cancel();
        self.cancel_tx.closed().await;
    }
}

impl Drop for RunningAcpLogin {
    fn drop(&mut self) {
        self.cancel();
        crate::coding::oauth_relay::unregister_oauth_callback(&self.auth_url.state);
    }
}

pub struct LoginStart {
    pub flow_id: String,
    pub surface: &'static str,
    pub auth_url: Option<String>,
    pub expires_in: u64,
    pub already_signed_in: bool,
}

struct RestoreLogin {
    raw: String,
    #[allow(dead_code)]
    account_id: Option<String>,
}

struct PendingLogin {
    deadline: Instant,
    restore: Option<RestoreLogin>,
    kind: PendingKind,
}

enum PendingKind {
    Acp(RunningAcpLogin),
    Keychain {
        bin: PathBuf,
        proxy_url: Option<String>,
        baseline: Option<String>,
        saw_logged_out: bool,
    },
    Desktop {
        target: Option<PathBuf>,
        baseline: Option<String>,
    },
}

impl PendingLogin {
    async fn cancel_and_wait(&self) {
        if let PendingKind::Acp(acp) = &self.kind {
            acp.cancel_and_wait().await;
        }
    }
}

struct LoginManager {
    /// Serializes start / finish / cancel / switch; held across awaits.
    transition: AsyncMutex<()>,
    /// Short-lived map access only: never held across awaits.
    pending: Mutex<HashMap<String, PendingLogin>>,
}

static LOGIN_MANAGER: LazyLock<LoginManager> = LazyLock::new(|| LoginManager {
    transition: AsyncMutex::new(()),
    pending: Mutex::new(HashMap::new()),
});

fn login_manager() -> &'static LoginManager {
    &LOGIN_MANAGER
}

fn login_ended() -> String {
    "This Antigravity sign-in has ended. Start it again.".to_string()
}

fn acp_keyring_missing() -> String {
    "Antigravity sign-in completed, but no valid account was found in the OS credential store. Please try again."
        .to_string()
}

// ---- Starting a flow --------------------------------------------------------

pub async fn start_login(
    db: &crate::db::SqliteDbState,
    scope: &str,
    app_data_dir: &Path,
) -> Result<LoginStart, String> {
    // Lock order is always ACCOUNT_OPERATION_LOCK -> transition.
    let _operation = super::ACCOUNT_OPERATION_LOCK.lock().await;
    let manager = login_manager();
    let _transition = manager.transition.lock().await;
    cancel_all_pending_locked().await;

    if let Some(bin) = cli_locator::find_agy_bin() {
        if supports_acp_login(&bin).await {
            return start_acp_locked(db, scope, app_data_dir, bin).await;
        }
        return start_terminal_locked(db, scope, app_data_dir, bin).await;
    }
    if let Some(target) = cli_locator::detect_desktop_install() {
        return start_desktop_locked(db, scope, target).await;
    }
    Err(
        "Antigravity CLI (agy) or Antigravity Desktop is required to add an account"
            .to_string(),
    )
}

async fn start_acp_locked(
    db: &crate::db::SqliteDbState,
    scope: &str,
    app_data_dir: &Path,
    bin: PathBuf,
) -> Result<LoginStart, String> {
    let restore = recover_live_for_overwrite(db, scope, app_data_dir)?;
    let proxy_url = super::app_proxy_url(db).await;
    let acp = match RunningAcpLogin::start(&bin, app_data_dir, proxy_url.as_deref(), LOGIN_TIMEOUT).await {
        Ok(acp) => acp,
        Err(error) => {
            restore_if_empty(restore);
            return Err(error);
        }
    };
    let flow_id = uuid::Uuid::new_v4().to_string();
    let auth_url = acp.auth_url.authorization_url.clone();
    crate::coding::oauth_relay::register_oauth_callback(
        &acp.auth_url.state,
        "antigravity",
        0,
        "/oauth-callback",
    );
    login_manager().pending.lock().unwrap().insert(
        flow_id.clone(),
        PendingLogin {
            deadline: Instant::now() + LOGIN_TIMEOUT,
            restore,
            kind: PendingKind::Acp(acp),
        },
    );
    Ok(LoginStart {
        flow_id,
        surface: "acp",
        auth_url: Some(auth_url),
        expires_in: LOGIN_TIMEOUT.as_secs(),
        already_signed_in: false,
    })
}

async fn start_terminal_locked(
    db: &crate::db::SqliteDbState,
    scope: &str,
    app_data_dir: &Path,
    bin: PathBuf,
) -> Result<LoginStart, String> {
    let restore = recover_live_for_overwrite(db, scope, app_data_dir)?;
    let baseline = restore
        .as_ref()
        .and_then(|restore| credential_fingerprint(&restore.raw));
    if restore.is_some() {
        if let Err(error) = OsCredentialStore.replace(None) {
            restore_if_empty(restore);
            return Err(error);
        }
    }
    let proxy_url = super::app_proxy_url(db).await;
    if let Err(error) = launch_terminal(&bin, proxy_url.as_deref()) {
        restore_if_empty(restore);
        return Err(error);
    }
    let flow_id = uuid::Uuid::new_v4().to_string();
    login_manager().pending.lock().unwrap().insert(
        flow_id.clone(),
        PendingLogin {
            deadline: Instant::now() + LOGIN_TIMEOUT,
            restore,
            kind: PendingKind::Keychain {
                bin,
                proxy_url,
                baseline,
                saw_logged_out: false,
            },
        },
    );
    Ok(LoginStart {
        flow_id,
        surface: "terminal",
        auth_url: None,
        expires_in: LOGIN_TIMEOUT.as_secs(),
        already_signed_in: false,
    })
}

async fn start_desktop_locked(
    db: &crate::db::SqliteDbState,
    scope: &str,
    target: PathBuf,
) -> Result<LoginStart, String> {
    let (baseline, already_signed_in) =
        match super::read_live_credential_with(&OsCredentialStore, true) {
            Ok(LiveCredential::Known { raw, credential }) => {
                let managed = super::find_matching_account_id(db, scope, &credential)?.is_some();
                if managed {
                    // A managed account needs an actual change; switching to it
                    // is an explicit action, not a side effect of opening the
                    // desktop sign-in dialog.
                    (credential_fingerprint(&raw), false)
                } else {
                    // The UI polls immediately and expects to collect an
                    // already-present unmanaged login on the first poll.
                    (None, true)
                }
            }
            Ok(LiveCredential::Unrecognized(raw)) => (Some(raw), false),
            _ => (None, false),
        };
    if let Err(error) = launch_desktop(Some(&target)) {
        log::warn!("Failed to launch Antigravity Desktop: {error}");
    }
    let flow_id = uuid::Uuid::new_v4().to_string();
    login_manager().pending.lock().unwrap().insert(
        flow_id.clone(),
        PendingLogin {
            deadline: Instant::now() + LOGIN_TIMEOUT,
            restore: None,
            kind: PendingKind::Desktop {
                target: Some(target),
                baseline,
            },
        },
    );
    Ok(LoginStart {
        flow_id,
        surface: "desktop",
        auth_url: None,
        expires_in: LOGIN_TIMEOUT.as_secs(),
        already_signed_in,
    })
}

/// Recover the current keychain login before it is overwritten: managed
/// accounts get their stored snapshot refreshed, unmanaged/unknown logins are
/// stashed. A stash failure aborts the caller before the store is touched.
fn recover_live_for_overwrite(
    db: &crate::db::SqliteDbState,
    scope: &str,
    app_data_dir: &Path,
) -> Result<Option<RestoreLogin>, String> {
    match super::read_live_credential_with(&OsCredentialStore, true)? {
        LiveCredential::None | LiveCredential::LoggedOut => Ok(None),
        LiveCredential::Unrecognized(raw) => {
            stash::put(
                &stash::stash_path(app_data_dir),
                stash::UNRECOGNIZED_KEY,
                &raw,
            )?;
            Ok(Some(RestoreLogin {
                raw,
                account_id: None,
            }))
        }
        LiveCredential::Known { raw, credential } => {
            let matched = super::update_managed_live_snapshot(db, scope, &credential, &raw)?;
            if matched.is_none() {
                super::stash_unmanaged_login(app_data_dir, &credential, &raw)?;
            }
            Ok(Some(RestoreLogin {
                raw,
                account_id: matched,
            }))
        }
    }
}

// ---- Polling / cancelling ---------------------------------------------------

pub async fn poll_login(
    db: &crate::db::SqliteDbState,
    scope: &str,
    app_data_dir: &Path,
    flow_id: &str,
) -> Result<Option<AntigravityOfficialAccount>, String> {
    let _operation = super::ACCOUNT_OPERATION_LOCK.lock().await;
    let manager = login_manager();
    let _transition = manager.transition.lock().await;

    enum PollAction {
        Pending,
        Expired(Option<PendingLogin>),
        AcpClosed(Option<PendingLogin>),
        AcpDone(PendingLogin, AcpLoginExit),
        Keychain,
    }

    let action = {
        let mut pending = manager.pending.lock().unwrap();
        let Some(entry) = pending.get_mut(flow_id) else {
            return Err(login_ended());
        };
        if Instant::now() >= entry.deadline {
            PollAction::Expired(pending.remove(flow_id))
        } else {
            match &mut entry.kind {
                PendingKind::Acp(acp) => match acp.done.try_recv() {
                    Err(tokio::sync::oneshot::error::TryRecvError::Empty) => PollAction::Pending,
                    Err(tokio::sync::oneshot::error::TryRecvError::Closed) => {
                        PollAction::AcpClosed(pending.remove(flow_id))
                    }
                    Ok(exit) => PollAction::AcpDone(pending.remove(flow_id).unwrap(), exit),
                },
                PendingKind::Keychain { .. } | PendingKind::Desktop { .. } => PollAction::Keychain,
            }
        }
    };

    match action {
        PollAction::Pending => Ok(None),
        PollAction::Expired(entry) => {
            if let Some(entry) = entry {
                entry.cancel_and_wait().await;
                restore_if_empty(entry.restore);
            }
            Err(login_ended())
        }
        PollAction::AcpClosed(entry) => {
            if let Some(entry) = entry {
                entry.cancel_and_wait().await;
                restore_if_empty(entry.restore);
            }
            Err("Antigravity sign-in was interrupted. Please try again.".to_string())
        }
        PollAction::AcpDone(entry, exit) => {
            entry.cancel_and_wait().await;
            if !exit.success {
                restore_if_empty(entry.restore);
                return Err(exit.message);
            }
            match super::read_live_credential_with(&OsCredentialStore, true) {
                Ok(LiveCredential::Known { raw, credential }) => {
                    match finalize_live_login(db, scope, app_data_dir, &raw, &credential) {
                        Ok(account) => {
                            manager.pending.lock().unwrap().remove(flow_id);
                            Ok(Some(account))
                        }
                        Err(error) => {
                            restore_if_empty(entry.restore);
                            Err(error)
                        }
                    }
                }
                Ok(_) => {
                    restore_if_empty(entry.restore);
                    Err(acp_keyring_missing())
                }
                Err(error) => {
                    restore_if_empty(entry.restore);
                    Err(error)
                }
            }
        }
        PollAction::Keychain => poll_keychain_login(db, scope, app_data_dir, flow_id).await,
    }
}

async fn poll_keychain_login(
    db: &crate::db::SqliteDbState,
    scope: &str,
    app_data_dir: &Path,
    flow_id: &str,
) -> Result<Option<AntigravityOfficialAccount>, String> {
    let manager = login_manager();
    let (baseline, saw_logged_out) = {
        let mut pending = manager.pending.lock().unwrap();
        let Some(entry) = pending.get_mut(flow_id) else {
            return Err(login_ended());
        };
        match &mut entry.kind {
            PendingKind::Keychain {
                baseline,
                saw_logged_out,
                ..
            } => (baseline.clone(), *saw_logged_out),
            PendingKind::Desktop { baseline, .. } => (baseline.clone(), false),
            PendingKind::Acp(_) => return Ok(None),
        }
    };

    let live = match super::read_live_credential(&OsCredentialStore) {
        Ok(live) => live,
        Err(error) => {
            log::debug!("Waiting for Antigravity sign-in: credential read failed: {error}");
            return Ok(None);
        }
    };
    match live {
        LiveCredential::None | LiveCredential::LoggedOut => {
            if let Some(PendingLogin {
                kind:
                    PendingKind::Keychain {
                        saw_logged_out, ..
                    },
                ..
            }) = manager.pending.lock().unwrap().get_mut(flow_id)
            {
                *saw_logged_out = true;
            }
            Ok(None)
        }
        LiveCredential::Unrecognized(_) => Ok(None),
        LiveCredential::Known { raw, credential } => {
            let fingerprint = credential_fingerprint(&raw);
            if !saw_logged_out && fingerprint == baseline {
                return Ok(None);
            }
            let account = finalize_live_login(db, scope, app_data_dir, &raw, &credential)?;
            manager.pending.lock().unwrap().remove(flow_id);
            Ok(Some(account))
        }
    }
}

fn finalize_live_login(
    db: &crate::db::SqliteDbState,
    scope: &str,
    app_data_dir: &Path,
    raw: &str,
    credential: &Value,
) -> Result<AntigravityOfficialAccount, String> {
    let account_id = super::upsert_live_login(db, scope, raw, credential)?;
    super::forget_stashed_login(app_data_dir, credential, &account_id);
    super::credential_store::sync_existing_fallback_files(Some(raw))?;
    super::credential_store::clear_desktop_user_scope()?;
    super::ensure_official_settings_file()?;
    super::read_account_by_id(db, scope, &account_id)
}

pub async fn submit_paste(flow_id: &str, value: &str) -> Result<(), String> {
    let target = {
        let pending = login_manager().pending.lock().unwrap();
        let Some(entry) = pending.get(flow_id) else {
            return Err(login_ended());
        };
        match &entry.kind {
            PendingKind::Acp(acp) => acp.paste_target(),
            _ => return Err(login_ended()),
        }
    };
    target.submit(value).await
}

/// Read the system clipboard, but only ever return a complete callback URL
/// whose `state` matches this flow. Anything else is reported as `None`; the
/// clipboard's other contents never leave this function.
pub fn detect_clipboard_for_flow(flow_id: &str) -> Result<Option<String>, String> {
    let state = {
        let pending = login_manager().pending.lock().unwrap();
        let Some(entry) = pending.get(flow_id) else {
            return Err(login_ended());
        };
        match &entry.kind {
            PendingKind::Acp(acp) => Some(acp.auth_url.state.clone()),
            _ => None,
        }
    };
    let Some(state) = state else {
        return Ok(None);
    };
    #[cfg(feature = "desktop")]
    {
        let Ok(mut clipboard) = arboard::Clipboard::new() else {
            return Ok(None);
        };
        let Ok(text) = clipboard.get_text() else {
            return Ok(None);
        };
        Ok(validate_callback_url(&state, &text))
    }
    #[cfg(not(feature = "desktop"))]
    {
        let _ = state;
        Ok(None)
    }
}

pub async fn cancel_login(flow_id: &str) -> Result<bool, String> {
    let _operation = super::ACCOUNT_OPERATION_LOCK.lock().await;
    let manager = login_manager();
    let _transition = manager.transition.lock().await;
    let entry = manager.pending.lock().unwrap().remove(flow_id);
    let Some(entry) = entry else {
        return Ok(false);
    };
    entry.cancel_and_wait().await;
    restore_if_empty(entry.restore);
    Ok(true)
}

/// Cancel every flow before an account switch overwrites the credential store.
/// The original logins have already been recovered or stashed, so no restore is
/// performed here.
pub async fn cancel_pending_for_switch() {
    let manager = login_manager();
    let entries: Vec<PendingLogin> = {
        let mut pending = manager.pending.lock().unwrap();
        pending.drain().map(|(_, entry)| entry).collect()
    };
    for entry in entries {
        entry.cancel_and_wait().await;
    }
}

pub async fn reopen_login(
    app: &crate::host::AppHandle,
    flow_id: &str,
) -> Result<(), String> {
    let manager = login_manager();
    let _transition = manager.transition.lock().await;
    enum Reopen {
        Url(String),
        Terminal(PathBuf, Option<String>),
        Desktop(Option<PathBuf>),
    }
    let action = {
        let pending = manager.pending.lock().unwrap();
        let Some(entry) = pending.get(flow_id) else {
            return Err(login_ended());
        };
        match &entry.kind {
            PendingKind::Acp(acp) => Reopen::Url(acp.auth_url.authorization_url.clone()),
            PendingKind::Keychain { bin, proxy_url, .. } => {
                Reopen::Terminal(bin.clone(), proxy_url.clone())
            }
            PendingKind::Desktop { target, .. } => Reopen::Desktop(target.clone()),
        }
    };
    match action {
        Reopen::Url(url) => crate::host::open_external_url(app, &url)
            .map_err(|error| format!("Failed to open the Antigravity sign-in page: {error}")),
        Reopen::Terminal(bin, proxy_url) => launch_terminal(&bin, proxy_url.as_deref()),
        Reopen::Desktop(target) => launch_desktop(target.as_deref()),
    }
}

async fn cancel_all_pending_locked() {
    let entries: Vec<PendingLogin> = {
        let mut pending = login_manager().pending.lock().unwrap();
        pending.drain().map(|(_, entry)| entry).collect()
    };
    for entry in entries {
        entry.cancel_and_wait().await;
        restore_if_empty(entry.restore);
    }
}

/// Called from `RunEvent::Exit`: never leave the credential store empty
/// because a terminal/ACP sign-in was interrupted by the app quitting.
pub fn abandon_pending_logins_blocking() {
    if !has_pending_logins() {
        return;
    }
    let manager = login_manager();
    let Some(_transition) = try_lock_transition(manager, Duration::from_secs(2)) else {
        log::warn!("Skipping Antigravity login cleanup: the login manager is busy");
        return;
    };
    let entries: Vec<PendingLogin> = {
        let mut pending = manager.pending.lock().unwrap();
        pending.drain().map(|(_, entry)| entry).collect()
    };
    for mut entry in entries {
        if let PendingKind::Acp(acp) = &mut entry.kind {
            acp.cancel();
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                match acp.done.try_recv() {
                    Err(tokio::sync::oneshot::error::TryRecvError::Empty)
                        if Instant::now() < deadline =>
                    {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    _ => break,
                }
            }
        }
        restore_if_empty(entry.restore);
    }
}

pub fn has_pending_logins() -> bool {
    !login_manager().pending.lock().unwrap().is_empty()
}

fn try_lock_transition(
    manager: &'static LoginManager,
    timeout: Duration,
) -> Option<tokio::sync::MutexGuard<'static, ()>> {
    let deadline = Instant::now() + timeout;
    loop {
        match manager.transition.try_lock() {
            Ok(guard) => return Some(guard),
            Err(_) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(_) => return None,
        }
    }
}

fn restore_if_empty(restore: Option<RestoreLogin>) {
    restore_if_empty_with(&OsCredentialStore, restore);
}

fn restore_if_empty_with(credentials: &impl CredentialStore, restore: Option<RestoreLogin>) {
    let Some(restore) = restore else {
        return;
    };
    match super::read_live_credential(credentials) {
        Ok(LiveCredential::None | LiveCredential::LoggedOut) => {
            if let Err(error) = credentials.replace(Some(&restore.raw)) {
                log::warn!("Failed to restore the Antigravity login after cancellation: {error}");
            }
        }
        Ok(_) => {}
        Err(error) => {
            log::warn!("Failed to check the Antigravity credential store before restoring: {error}");
        }
    }
}

fn credential_fingerprint(raw: &str) -> Option<String> {
    match serde_json::from_str::<Value>(raw) {
        Ok(credential) => identity::refresh_token(&credential)
            .map(str::to_string)
            .or_else(|| Some(raw.to_string())),
        Err(_) => Some(raw.to_string()),
    }
}

// ---- ACP login --------------------------------------------------------------

type ProbeCacheEntry = (Option<SystemTime>, u64, bool);
static ACP_LOGIN_SUPPORT_CACHE: LazyLock<Mutex<HashMap<PathBuf, ProbeCacheEntry>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Probe whether `agy` supports `acp --login`, cached by binary mtime+length.
pub async fn supports_acp_login(bin: &Path) -> bool {
    let fingerprint = std::fs::metadata(bin)
        .ok()
        .map(|metadata| (metadata.modified().ok(), metadata.len()));
    if let Some((modified, len)) = fingerprint {
        let cache = ACP_LOGIN_SUPPORT_CACHE.lock().unwrap();
        if let Some(&(cached_modified, cached_len, supported)) = cache.get(bin) {
            if cached_modified == modified && cached_len == len {
                return supported;
            }
        }
    }

    let mut command = cli_locator::build_background_agy_command(bin, None);
    command
        .args(["acp", "--help"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let supported = match tokio::time::timeout(HELP_TIMEOUT, command.output()).await {
        Ok(Ok(output)) => {
            output.status.success()
                && (String::from_utf8_lossy(&output.stdout).contains("--login")
                    || String::from_utf8_lossy(&output.stderr).contains("--login"))
        }
        _ => false,
    };
    if let Some((modified, len)) = fingerprint {
        ACP_LOGIN_SUPPORT_CACHE
            .lock()
            .unwrap()
            .insert(bin.to_path_buf(), (modified, len, supported));
    }
    supported
}

impl RunningAcpLogin {
    /// Start `agy acp --login`, wait for its validated Google URL, then hand
    /// the child to a waiter task.
    pub async fn start(
        bin: &Path,
        app_data_dir: &Path,
        proxy_url: Option<&str>,
        timeout: Duration,
    ) -> Result<Self, String> {
        let mut command = cli_locator::build_background_agy_command(bin, proxy_url);
        command
            .args(["acp", "--login"])
            .env_remove("GEMINI_API_KEY")
            .env_remove("GOOGLE_GEMINI_BASE_URL")
            .env_remove("SSH_CONNECTION")
            .env_remove("SSH_CLIENT")
            .env_remove("SSH_TTY")
            .env_remove("AGY_CLI_FORCE_FILE_TOKEN_STORAGE")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        apply_browser_suppression(&mut command, bin, app_data_dir);

        let mut child = command.spawn().map_err(|error| {
            format!("Failed to start the Antigravity CLI sign-in process: {error}")
        })?;
        let stdin_pipe = child.stdin.take();
        let stdout_pipe = child.stdout.take();
        let stderr_pipe = child.stderr.take();

        if let Some(mut stderr) = stderr_pipe {
            tokio::spawn(async move {
                let mut sink = tokio::io::sink();
                let _ = tokio::io::copy(&mut stderr, &mut sink).await;
            });
        }

        let Some(stdout) = stdout_pipe else {
            let _ = child.start_kill();
            let _ = child.wait().await;
            return Err(
                "Antigravity CLI did not return a valid sign-in URL. Check your agy version and try again."
                    .to_string(),
            );
        };
        let mut reader = BufReader::new(stdout);
        let read_result: Result<
            Result<Option<ParsedAuthUrl>, std::io::Error>,
            tokio::time::error::Elapsed,
        > = tokio::time::timeout(LINK_WAIT, async {
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line).await {
                    Ok(0) => return Ok(None),
                    Ok(_) => {
                        if let Some(parsed) = parse_authorization_url(&line) {
                            return Ok(Some(parsed));
                        }
                    }
                    Err(_) => return Ok(None),
                }
            }
        })
        .await;

        let auth_url = match read_result {
            Ok(Ok(Some(parsed))) => parsed,
            Ok(Ok(None)) | Ok(Err(_)) => {
                let _ = child.start_kill();
                let _ = child.wait().await;
                return Err(
                    "Antigravity CLI did not return a valid sign-in URL. Check your agy version and try again."
                        .to_string(),
                );
            }
            Err(_) => {
                let _ = child.start_kill();
                let _ = child.wait().await;
                return Err(
                    "Timed out waiting for Antigravity CLI to provide a sign-in link. Please try again."
                        .to_string(),
                );
            }
        };

        // Drain remaining stdout so agy never hits a broken pipe.
        tokio::spawn(async move {
            let mut sink = tokio::io::sink();
            let _ = tokio::io::copy(&mut reader, &mut sink).await;
        });

        let stdin = std::sync::Arc::new(AsyncMutex::new(stdin_pipe));
        let stdin_for_waiter = std::sync::Arc::clone(&stdin);
        let (cancel_tx, mut cancel_rx) = watch::channel(false);
        let (done_tx, done_rx) = oneshot::channel();

        tokio::spawn(async move {
            let outcome = tokio::select! {
                status = child.wait() => match status {
                    Ok(status) if status.success() => AcpLoginExit {
                        success: true,
                        message: String::new(),
                    },
                    Ok(status) => {
                        log::warn!(
                            "Antigravity acp --login exited with {:?}",
                            status.code()
                        );
                        AcpLoginExit {
                            success: false,
                            message: "Antigravity sign-in did not complete. Please try again."
                                .to_string(),
                        }
                    }
                    Err(error) => {
                        log::warn!("Waiting for Antigravity acp --login failed: {error}");
                        AcpLoginExit {
                            success: false,
                            message: "Antigravity sign-in did not complete. Please try again."
                                .to_string(),
                        }
                    }
                },
                _ = wait_for_cancel(&mut cancel_rx) => AcpLoginExit {
                    success: false,
                    message: "Antigravity sign-in was cancelled.".to_string(),
                },
                _ = tokio::time::sleep(timeout) => AcpLoginExit {
                    success: false,
                    message: "Antigravity sign-in timed out. Please try again.".to_string(),
                },
            };
            let _ = child.start_kill();
            let _ = child.wait().await;
            *stdin_for_waiter.lock().await = None;
            let _ = done_tx.send(outcome);
            // Dropping the receiver marks the cancellation as fully handled.
            drop(cancel_rx);
        });

        Ok(Self {
            auth_url,
            stdin,
            cancel_tx,
            done: done_rx,
        })
    }
}

async fn wait_for_cancel(rx: &mut watch::Receiver<bool>) {
    while !*rx.borrow_and_update() {
        if rx.changed().await.is_err() {
            break;
        }
    }
}

async fn submit_paste_with(
    auth_url: &ParsedAuthUrl,
    stdin: &std::sync::Arc<AsyncMutex<Option<ChildStdin>>>,
    raw: &str,
) -> Result<(), String> {
    let Some(validated) = validate_login_response(auth_url, raw) else {
        return Err(
            "Paste the code shown on the sign-in page, or the full callback URL for this sign-in."
                .to_string(),
        );
    };
    let line = format!("{validated}\n");
    let mut guard = stdin.lock().await;
    let Some(pipe) = guard.as_mut() else {
        return Err(login_ended());
    };
    if pipe.write_all(line.as_bytes()).await.is_err() || pipe.flush().await.is_err() {
        return Err(login_ended());
    }
    Ok(())
}

/// Strictly validate the Google authorization URL printed by `agy acp --login`.
pub fn parse_authorization_url(line: &str) -> Option<ParsedAuthUrl> {
    let trimmed = line.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_AUTHORIZATION_URL_LEN
        || trimmed.chars().any(char::is_whitespace)
    {
        return None;
    }

    let url = url::Url::parse(trimmed).ok()?;
    if url.scheme() != "https"
        || url.host_str() != Some("accounts.google.com")
        || url.port().is_some()
        || url.path() != "/o/oauth2/auth"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return None;
    }

    let mut state: Option<String> = None;
    let mut state_count = 0usize;
    let mut redirect_uri: Option<String> = None;
    let mut redirect_count = 0usize;
    let mut response_type: Option<String> = None;
    let mut response_type_count = 0usize;

    for (key, value) in url.query_pairs() {
        match key.as_ref() {
            "state" => {
                state_count += 1;
                state = Some(value.into_owned());
            }
            "redirect_uri" => {
                redirect_count += 1;
                redirect_uri = Some(value.into_owned());
            }
            "response_type" => {
                response_type_count += 1;
                response_type = Some(value.into_owned());
            }
            _ => {}
        }
    }

    if state_count != 1 || redirect_count != 1 || response_type_count != 1 {
        return None;
    }
    if response_type.as_deref() != Some("code") {
        return None;
    }
    if redirect_uri.as_deref() != Some(ANTIGRAVITY_CODE_REDIRECT_URI) {
        return None;
    }
    let state = state?;
    if state.is_empty()
        || state.chars().count() > MAX_STATE_LEN
        || state.chars().any(char::is_whitespace)
    {
        return None;
    }

    Some(ParsedAuthUrl {
        authorization_url: trimmed.to_string(),
        redirect_uri: ANTIGRAVITY_CODE_REDIRECT_URI.to_string(),
        state,
    })
}

/// Accept either a clean authorization code or a full callback URL whose
/// `state` matches this flow.
pub fn validate_login_response(pending: &ParsedAuthUrl, raw: &str) -> Option<String> {
    let value = raw.trim();
    if !value.is_empty()
        && value.len() <= MAX_CODE_LEN
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '/' | '~' | '-'))
    {
        return Some(value.to_string());
    }
    validate_callback_url(&pending.state, value)
}

/// Only a complete `https://antigravity.google/oauth-callback` URL with a
/// non-empty `code` and this flow's exact `state` is accepted.
fn validate_callback_url(expected_state: &str, raw: &str) -> Option<String> {
    let value = raw.trim();
    if value.is_empty()
        || value.len() > MAX_AUTHORIZATION_URL_LEN
        || value.chars().any(char::is_whitespace)
    {
        return None;
    }
    let url = url::Url::parse(value).ok()?;
    let expected = url::Url::parse(ANTIGRAVITY_CODE_REDIRECT_URI).ok()?;
    if url.scheme() != expected.scheme()
        || url.host_str() != expected.host_str()
        || url.port() != expected.port()
        || url.path() != expected.path()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    let mut state: Option<String> = None;
    let mut state_count = 0usize;
    let mut code: Option<String> = None;
    let mut code_count = 0usize;
    for (key, value) in url.query_pairs() {
        match key.as_ref() {
            "state" => {
                state_count += 1;
                state = Some(value.into_owned());
            }
            "code" => {
                code_count += 1;
                code = Some(value.into_owned());
            }
            _ => {}
        }
    }
    if state_count != 1 || code_count != 1 {
        return None;
    }
    if state.as_deref() != Some(expected_state) {
        return None;
    }
    let code = code?;
    if code.is_empty()
        || !code
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '_' | '.' | '/' | '~' | '-'))
    {
        return None;
    }
    Some(value.to_string())
}

// ---- Browser suppression ----------------------------------------------------

#[cfg(unix)]
fn browser_opener_name() -> &'static str {
    if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    }
}

#[cfg(unix)]
fn ensure_browser_shim(app_data_dir: &Path) -> std::io::Result<PathBuf> {
    use std::io::Write as _;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    const NOOP_OPENER_SCRIPT: &[u8] = b"#!/bin/sh\nexit 0\n";
    let shim_dir = app_data_dir.join("plugins").join("agy-no-browser");
    std::fs::create_dir_all(&shim_dir)?;
    std::fs::set_permissions(&shim_dir, std::fs::Permissions::from_mode(0o700))?;
    let script_path = shim_dir.join(browser_opener_name());
    let already_valid = std::fs::metadata(&script_path)
        .ok()
        .is_some_and(|metadata| {
            metadata.is_file() && (metadata.permissions().mode() & 0o777) == 0o700
        })
        && std::fs::read(&script_path)
            .ok()
            .as_deref()
            .is_some_and(|contents| contents == NOOP_OPENER_SCRIPT);
    if !already_valid {
        let temporary = shim_dir.join(format!(
            ".{}.{}.tmp",
            browser_opener_name(),
            uuid::Uuid::new_v4().simple()
        ));
        let write_result = (|| -> std::io::Result<()> {
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o700)
                .open(&temporary)?;
            file.write_all(NOOP_OPENER_SCRIPT)?;
            drop(file);
            std::fs::set_permissions(&temporary, std::fs::Permissions::from_mode(0o700))?;
            std::fs::rename(&temporary, &script_path)?;
            Ok(())
        })();
        if let Err(error) = write_result {
            let _ = std::fs::remove_file(&temporary);
            return Err(error);
        }
    }
    Ok(shim_dir)
}

#[cfg(unix)]
fn path_without_opener(current_path: Option<&std::ffi::OsStr>) -> std::ffi::OsString {
    let Some(current_path) = current_path else {
        return std::ffi::OsString::new();
    };
    let opener = browser_opener_name();
    let kept: Vec<PathBuf> = std::env::split_paths(current_path)
        .filter(|dir| dir.is_absolute() && matches!(dir.join(opener).try_exists(), Ok(false)))
        .collect();
    std::env::join_paths(kept).unwrap_or_default()
}

#[cfg(unix)]
fn apply_browser_suppression(
    command: &mut tokio::process::Command,
    _bin: &Path,
    app_data_dir: &Path,
) {
    let current = std::env::var_os("PATH");
    match ensure_browser_shim(app_data_dir) {
        Ok(shim_dir) => {
            let mut entries = vec![shim_dir];
            if let Some(existing) = current.as_deref() {
                entries.extend(
                    std::env::split_paths(existing).filter(|path| !path.as_os_str().is_empty()),
                );
            }
            match std::env::join_paths(entries) {
                Ok(joined) => {
                    command.env("PATH", joined);
                    return;
                }
                Err(error) => {
                    log::warn!("Failed to build the browser-suppressed PATH: {error}");
                }
            }
        }
        Err(error) => {
            log::warn!("Failed to create the Antigravity browser shim: {error}");
        }
    }
    command.env("PATH", path_without_opener(current.as_deref()));
}

#[cfg(windows)]
fn apply_browser_suppression(
    command: &mut tokio::process::Command,
    bin: &Path,
    _app_data_dir: &Path,
) {
    let is_native_exe = bin
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("exe"));
    if is_native_exe {
        // Clearing PATH makes Go's exec.LookPath("rundll32") fail, so agy
        // cannot pop a browser itself. A `.cmd` wrapper still needs PATH.
        command.env("PATH", "");
        command.env("NoDefaultCurrentDirectoryInExePath", "1");
    }
}

#[cfg(not(any(unix, windows)))]
fn apply_browser_suppression(
    _command: &mut tokio::process::Command,
    _bin: &Path,
    _app_data_dir: &Path,
) {
}

// ---- Launching terminals / the desktop app ---------------------------------

fn launch_terminal(bin: &Path, proxy_url: Option<&str>) -> Result<(), String> {
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        return launch_linux_terminal(bin, proxy_url);
    }
    #[cfg(not(all(unix, not(target_os = "macos"))))]
    {
        let mut command = terminal_command(bin, proxy_url);
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(cli_locator::CREATE_NO_WINDOW);
        }
        command
            .spawn()
            .map(|_| ())
            .map_err(|error| format!("Failed to open a terminal for agy sign-in: {error}"))
    }
}

/// Try the common Linux terminal emulators in turn. `x-terminal-emulator` is
/// Debian's alternatives link; the rest cover distros that do not ship it.
#[cfg(all(unix, not(target_os = "macos")))]
fn launch_linux_terminal(bin: &Path, proxy_url: Option<&str>) -> Result<(), String> {
    const CANDIDATES: [(&str, &[&str]); 8] = [
        ("x-terminal-emulator", &["-e"]),
        ("gnome-terminal", &["--"]),
        ("konsole", &["-e"]),
        ("xfce4-terminal", &["-e"]),
        ("xterm", &["-e"]),
        ("kitty", &[]),
        ("alacritty", &["-e"]),
        ("wezterm", &["start", "--"]),
    ];
    let mut failures = Vec::new();
    for (program, prefix) in CANDIDATES {
        let mut command = std::process::Command::new(program);
        command.args(prefix).arg(bin);
        cli_locator::sanitize_terminal_command(&mut command, proxy_url);
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        match command.spawn() {
            Ok(_) => return Ok(()),
            Err(error) => failures.push(format!("{program}: {error}")),
        }
    }
    Err(format!(
        "Failed to open a terminal for agy sign-in: {}",
        failures.join("; ")
    ))
}

#[cfg(windows)]
fn terminal_command(bin: &Path, proxy_url: Option<&str>) -> std::process::Command {
    let mut command = std::process::Command::new("cmd");
    command.args(["/C", "start", "", &bin.to_string_lossy()]);
    cli_locator::sanitize_terminal_command(&mut command, proxy_url);
    command
}

#[cfg(target_os = "macos")]
fn terminal_command(bin: &Path, proxy_url: Option<&str>) -> std::process::Command {
    let escaped = bin.to_string_lossy().replace('\\', "\\\\").replace('"', "\\\"");
    let script = format!("tell application \"Terminal\" to do script \"{escaped}\"");
    let mut command = std::process::Command::new("osascript");
    command.args([
        "-e",
        "tell application \"Terminal\" to activate",
        "-e",
        script.as_str(),
    ]);
    cli_locator::sanitize_terminal_command(&mut command, proxy_url);
    command
}

fn launch_desktop(target: Option<&Path>) -> Result<(), String> {
    let target = target.map(Path::to_path_buf).or_else(cli_locator::detect_desktop_install);
    #[cfg(target_os = "macos")]
    {
        let mut command = std::process::Command::new("open");
        match target.as_deref() {
            Some(path) if path.extension().and_then(|value| value.to_str()) == Some("app") => {
                command.arg(path);
            }
            Some(path) if path.is_dir() => {
                command.arg(path);
            }
            _ => {
                command.args(["-a", "Antigravity"]);
            }
        }
        return spawn_detached(command, "Antigravity Desktop");
    }
    #[cfg(not(target_os = "macos"))]
    {
        let Some(target) = target else {
            return Err(
                "Could not locate Antigravity Desktop; open it manually and sign in there."
                    .to_string(),
            );
        };
        spawn_detached(std::process::Command::new(target), "Antigravity Desktop")
    }
}

fn spawn_detached(mut command: std::process::Command, label: &str) -> Result<(), String> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
        .spawn()
        .map(|_| ())
        .map_err(|error| format!("Failed to launch {label}: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed_url(state: &str) -> ParsedAuthUrl {
        ParsedAuthUrl {
            authorization_url: "https://accounts.google.com/o/oauth2/auth?x=1".to_string(),
            redirect_uri: ANTIGRAVITY_CODE_REDIRECT_URI.to_string(),
            state: state.to_string(),
        }
    }

    #[test]
    fn accepts_only_the_official_authorization_url_shape() {
        let valid = "https://accounts.google.com/o/oauth2/auth?client_id=c&redirect_uri=https%3A%2F%2Fantigravity.google%2Foauth-callback&response_type=code&scope=openid&state=abc123&code_challenge=xyz&code_challenge_method=S256";
        let parsed = parse_authorization_url(valid).unwrap();
        assert_eq!(parsed.state, "abc123");
        assert_eq!(parsed.authorization_url, valid);

        for invalid in [
            "https://example.com/o/oauth2/auth?redirect_uri=https%3A%2F%2Fantigravity.google%2Foauth-callback&response_type=code&state=abc",
            "http://accounts.google.com/o/oauth2/auth?redirect_uri=https%3A%2F%2Fantigravity.google%2Foauth-callback&response_type=code&state=abc",
            "https://accounts.google.com:8443/o/oauth2/auth?redirect_uri=https%3A%2F%2Fantigravity.google%2Foauth-callback&response_type=code&state=abc",
            "https://accounts.google.com/o/oauth2/auth?redirect_uri=https%3A%2F%2Fevil.example%2Fcallback&response_type=code&state=abc",
            "https://accounts.google.com/o/oauth2/auth?redirect_uri=https%3A%2F%2Fantigravity.google%2Foauth-callback&response_type=token&state=abc",
            "https://accounts.google.com/o/oauth2/auth?redirect_uri=https%3A%2F%2Fantigravity.google%2Foauth-callback&response_type=code",
            "https://accounts.google.com/o/oauth2/auth?redirect_uri=https%3A%2F%2Fantigravity.google%2Foauth-callback&response_type=code&state=abc&state=def",
            "not a url",
        ] {
            assert!(parse_authorization_url(invalid).is_none(), "{invalid}");
        }
    }

    #[test]
    fn accepts_clean_codes_and_exact_callback_urls_only() {
        let pending = parsed_url("state-1");
        assert_eq!(
            validate_login_response(&pending, "  4/0AX4XfWh_example-code-123  "),
            Some("4/0AX4XfWh_example-code-123".to_string())
        );

        let callback = "https://antigravity.google/oauth-callback?state=state-1&code=the-code";
        assert_eq!(
            validate_login_response(&pending, callback),
            Some(callback.to_string())
        );
        for invalid in [
            "https://antigravity.google/oauth-callback?state=wrong&code=the-code",
            "https://antigravity.google/oauth-callback?state=state-1&code=",
            "https://antigravity.google/oauth-callback?state=state-1",
            "https://evil.example/oauth-callback?state=state-1&code=the-code",
            "https://antigravity.google/oauth-callback?state=state-1&state=state-1&code=the-code",
            "https://antigravity.google/oauth-callback?state=state-1&code=a&code=b",
            "https://antigravity.google/oauth-callback?state=state-1&code=a%20b",
            "random text",
        ] {
            assert!(validate_login_response(&pending, invalid).is_none(), "{invalid}");
        }
    }

    #[test]
    fn clipboard_detection_requires_the_exact_callback_with_the_flow_state() {
        let callback = "https://antigravity.google/oauth-callback?state=flow-state&code=abc";
        assert_eq!(
            validate_callback_url("flow-state", callback),
            Some(callback.to_string())
        );
        assert!(validate_callback_url("other-state", callback).is_none());
        // A bare authorization code is a valid paste but never a clipboard hit.
        assert!(validate_callback_url("flow-state", "abc-def_123").is_none());
        assert!(validate_callback_url(
            "flow-state",
            "https://antigravity.google/oauth-callback?state=flow-state&code="
        )
        .is_none());
    }

    #[test]
    fn fingerprints_prefer_refresh_tokens_and_fall_back_to_raw_text() {
        assert_eq!(
            credential_fingerprint(
                r#"{"token":{"refresh_token":"refresh-1","access_token":"access-1"}}"#
            )
            .as_deref(),
            Some("refresh-1")
        );
        assert_eq!(
            credential_fingerprint(r#"{"token":{"access_token":"access-1"}}"#).as_deref(),
            Some(r#"{"token":{"access_token":"access-1"}}"#)
        );
        assert_eq!(
            credential_fingerprint("not json").as_deref(),
            Some("not json")
        );
    }
}
