//! The in-process QuickJS-NG sandbox that runs declarative task scripts.
//!
//! Every run gets a fresh runtime: 32 MiB of memory, a 512 KiB stack and an
//! interrupt handler that turns the task's `abort` flag into an immediate stop
//! (including `while (true) {}`). Scripts never touch the filesystem, the
//! environment or host processes; the only host capabilities are the small
//! `ctx` surface built below.
//!
//! Network access is deny-by-default: the task's domain allow-list is checked
//! for every URL, and even a `*` wildcard never reaches a loopback, private,
//! link-local or unspecified address. Redirects are followed by hand (at most
//! five hops) so each hop is re-checked, and the response body is capped at
//! 2 MiB.
//!
//! The host functions are async where they need to be (`http`, `sleep`,
//! `notify`), so the QuickJS runtime keeps servicing timers while Rust awaits
//! I/O. A `sleep` wakes immediately when the task is stopped.

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use reqwest::redirect::Policy;
use reqwest::Method;
use rquickjs::function::Async;
use rquickjs::{AsyncContext, AsyncRuntime, Function, Promise};
use serde_json::{json, Value};
use tokio::sync::Notify;
use url::Url;

use crate::http_client::ProxyMode;
use crate::plugins::paths::PluginPaths;

use super::captcha::{self, CaptchaCancel};
use super::notify;
use super::types::{TaskCaptchaSettingsRecord, TaskExecutionOutcome, TaskNotifySettingsRecord};

const MEMORY_LIMIT: usize = 32 * 1024 * 1024;
const STACK_LIMIT: usize = 512 * 1024;
const MAX_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
const MAX_REQUEST_BYTES: usize = 2 * 1024 * 1024;
const MAX_REDIRECTS: usize = 5;
const MAX_STORAGE_KEYS: usize = 256;
const MAX_STORAGE_BYTES: usize = 256 * 1024;
const MAX_OUTPUT_CHARS: usize = 64 * 1024;
const MAX_MESSAGE_CHARS: usize = 1000;
const MAX_STATUS_ENTRIES: usize = 32;
const MAX_PATCH_FORM_ENTRIES: usize = 32;
const MAX_QR_TEXT_CHARS: usize = 4096;
const MAX_IMAGE_DATA_URL_BYTES: usize = 2 * 1024 * 1024;
const MAX_SCRIPT_BYTES: usize = 256 * 1024;

/// Headers the HTTP stack owns; a task may never set or forward them.
const FORBIDDEN_HEADERS: &[&str] = &[
    "host",
    "connection",
    "content-length",
    "transfer-encoding",
    "proxy-authorization",
    "te",
    "trailer",
    "upgrade",
];

/// Host services a sandbox run may use for notifications.
#[derive(Clone, Default)]
pub struct SandboxNotifyContext {
    pub app: Option<crate::host::AppHandle>,
    pub client: Option<reqwest::Client>,
    pub paths: Option<PluginPaths>,
    pub settings: Option<TaskNotifySettingsRecord>,
}

/// Host services a sandbox run may use for CF auto-solve (`ctx.captcha`).
#[derive(Clone, Default)]
pub struct SandboxCaptchaContext {
    pub client: Option<reqwest::Client>,
    pub paths: Option<PluginPaths>,
    pub settings: Option<TaskCaptchaSettingsRecord>,
    /// Egress proxy handed to the cloud solver; `None` solves directly.
    pub proxy_url: Option<String>,
    /// Local proxy-gateway listener addresses rejected as self-loop targets.
    pub gateway_addrs: Vec<std::net::SocketAddr>,
    /// Hard deadline for the whole task run, shared across solver attempts.
    pub task_deadline: Option<std::time::Instant>,
}

/// One sandbox execution request.
#[derive(Clone)]
pub struct SandboxInput {
    pub task_id: String,
    pub task_name: String,
    pub plugin_id: Option<String>,
    /// `schedule` | `manual` | `action` | `preview`.
    pub trigger: String,
    pub action_id: Option<String>,
    /// Merged form values: defaults, saved values, decrypted secrets and any
    /// draft overrides of a custom action.
    pub form_values: BTreeMap<String, Value>,
    pub initial_storage: BTreeMap<String, String>,
    pub domains: Vec<String>,
    pub declares_notify: bool,
    pub declares_channels_quota_write: bool,
    pub declares_captcha: bool,
    pub manager: Option<crate::plugins::PluginManagerState>,
    pub notify_allowed: bool,
    pub proxy_mode: ProxyMode,
    pub proxy_url: String,
    pub timeout_secs: u32,
    pub preview_mode: bool,
    pub script_body: String,
    pub notify: SandboxNotifyContext,
    pub captcha: SandboxCaptchaContext,
    /// Read-only browser capture payload exposed as `ctx.browserSession`.
    /// Never logged and never returned to the frontend.
    pub browser_session: Option<Value>,
    pub abort: Arc<AtomicBool>,
    pub abort_notify: Arc<Notify>,
}

impl Default for SandboxInput {
    fn default() -> Self {
        Self {
            task_id: String::new(),
            task_name: String::new(),
            plugin_id: None,
            trigger: "manual".to_string(),
            action_id: None,
            form_values: BTreeMap::new(),
            initial_storage: BTreeMap::new(),
            domains: Vec::new(),
            declares_notify: false,
            declares_channels_quota_write: false,
            declares_captcha: false,
            manager: None,
            notify_allowed: true,
            proxy_mode: ProxyMode::Direct,
            proxy_url: String::new(),
            timeout_secs: 60,
            preview_mode: false,
            script_body: String::new(),
            notify: SandboxNotifyContext::default(),
            captcha: SandboxCaptchaContext::default(),
            browser_session: None,
            abort: Arc::new(AtomicBool::new(false)),
            abort_notify: Arc::new(Notify::new()),
        }
    }
}

#[derive(Default)]
struct StorageState {
    map: BTreeMap<String, String>,
    dirty: bool,
}

struct OutputBuffer {
    lines: Vec<String>,
    total_chars: usize,
}

impl OutputBuffer {
    fn new() -> Self {
        Self {
            lines: Vec::new(),
            total_chars: 0,
        }
    }

    fn push(&mut self, level: &str, message: &str) {
        if self.total_chars >= MAX_OUTPUT_CHARS {
            return;
        }
        let redacted = crate::plugins::bun_host::redact_secrets(message);
        let line = format!("[{level}] {redacted}");
        let remaining = MAX_OUTPUT_CHARS - self.total_chars;
        let clipped: String = line.chars().take(remaining).collect();
        self.total_chars += clipped.chars().count() + 1;
        self.lines.push(clipped);
    }

    fn take(&self) -> String {
        self.lines.join("\n")
    }
}

#[derive(Clone)]
struct SandboxHost {
    task_id: String,
    task_name: String,
    plugin_id: String,
    domains: Vec<String>,
    declares_notify: bool,
    declares_channels_quota_write: bool,
    declares_captcha: bool,
    manager: Option<crate::plugins::PluginManagerState>,
    notify_allowed: bool,
    proxy_mode: ProxyMode,
    proxy_url: String,
    timeout: Duration,
    preview_mode: bool,
    abort: Arc<AtomicBool>,
    abort_notify: Arc<Notify>,
    notify: SandboxNotifyContext,
    captcha: SandboxCaptchaContext,
    logs: Arc<Mutex<OutputBuffer>>,
    storage: Arc<Mutex<StorageState>>,
}

impl SandboxHost {
    fn append_log(&self, level: &str, message: &str) {
        if let Ok(mut buffer) = self.logs.lock() {
            buffer.push(level, message);
        }
    }

    fn take_logs(&self) -> String {
        self.logs
            .lock()
            .map(|buffer| buffer.take())
            .unwrap_or_default()
    }

    fn is_aborted(&self) -> bool {
        self.abort.load(Ordering::SeqCst)
    }

    fn storage_get(&self, key: &str) -> Result<Option<String>, String> {
        let guard = self
            .storage
            .lock()
            .map_err(|_| "The task storage lock is unavailable".to_string())?;
        Ok(guard.map.get(key).cloned())
    }

    fn storage_set(&self, key: &str, value: &str) -> Result<(), String> {
        if key.is_empty() || key.chars().count() > 128 {
            return Err("Storage keys must be 1-128 characters long".to_string());
        }
        let mut guard = self
            .storage
            .lock()
            .map_err(|_| "The task storage lock is unavailable".to_string())?;
        if !guard.map.contains_key(key) && guard.map.len() >= MAX_STORAGE_KEYS {
            return Err(format!("A task may store at most {MAX_STORAGE_KEYS} keys"));
        }
        let other_bytes: usize = guard
            .map
            .iter()
            .filter(|(existing, _)| existing.as_str() != key)
            .map(|(existing, value)| existing.len() + value.len())
            .sum();
        if other_bytes + key.len() + value.len() > MAX_STORAGE_BYTES {
            return Err("The task storage exceeds its 256 KiB limit".to_string());
        }
        guard.map.insert(key.to_string(), value.to_string());
        guard.dirty = true;
        Ok(())
    }

    fn storage_delete(&self, key: &str) -> Result<(), String> {
        let mut guard = self
            .storage
            .lock()
            .map_err(|_| "The task storage lock is unavailable".to_string())?;
        if guard.map.remove(key).is_some() {
            guard.dirty = true;
        }
        Ok(())
    }

    fn storage_keys(&self) -> Result<Vec<String>, String> {
        let guard = self
            .storage
            .lock()
            .map_err(|_| "The task storage lock is unavailable".to_string())?;
        Ok(guard.map.keys().cloned().collect())
    }

    fn storage_snapshot(&self) -> (bool, BTreeMap<String, String>) {
        self.storage
            .lock()
            .map(|guard| (guard.dirty, guard.map.clone()))
            .unwrap_or_else(|_| (false, BTreeMap::new()))
    }

    /// `ctx.channels.reportQuota(channelId, payload)` host half. Preview runs
    /// validate permission/payload shape but never touch the cache on disk.
    fn channels_report_quota(&self, channel_id: &str, payload_json: &str) -> Result<Value, String> {
        if !self.declares_channels_quota_write {
            return Err(
                "This task does not declare the 'channels:quota:write' permission".to_string(),
            );
        }
        let plugin_id = self.plugin_id.trim();
        if plugin_id.is_empty() {
            return Err("Channel quota reporting requires a plugin-owned task".to_string());
        }
        if payload_json.len() > crate::plugins::channel_usage::cache::MAX_PLUGIN_QUOTA_REPORT_BYTES {
            return Err("The quota report payload is too large".to_string());
        }
        let payload: Value = serde_json::from_str(payload_json)
            .map_err(|_| "The quota report payload is not valid JSON".to_string())?;
        let channel_id = channel_id.trim();
        if channel_id.is_empty() {
            return Err("Custom channel id cannot be empty".to_string());
        }
        if self.preview_mode {
            self.append_log(
                "info",
                &format!(
                    "Preview quota report for channel {channel_id} (not written, {} bytes)",
                    payload_json.len()
                ),
            );
            return Ok(json!({ "reported": true, "preview": true }));
        }
        let manager = self
            .manager
            .as_ref()
            .ok_or_else(|| "Channel quota reporting is not available in this context".to_string())?;
        let snapshot = crate::plugins::page_bridge::channels_report_quota(
            manager,
            plugin_id,
            channel_id,
            &payload,
        )?;
        Ok(json!({ "reported": true, "preview": false, "snapshot": snapshot }))
    }

    async fn sleep_ms(&self, ms: u64) -> Result<(), String> {
        if self.is_aborted() {
            return Err("The task was stopped".to_string());
        }
        let duration = Duration::from_millis(ms.min(30_000));
        tokio::select! {
            _ = tokio::time::sleep(duration) => Ok(()),
            _ = self.abort_notify.notified() => Err("The task was stopped".to_string()),
        }
    }

    async fn notify_send(&self, title: &str, body: &str, data: Value) -> Result<Value, String> {
        if !self.declares_notify {
            return Err("This task does not declare the 'tasks:notify' permission".to_string());
        }
        if !self.notify_allowed {
            self.append_log("warn", "Notifications are disabled for this task; skipping");
            return Ok(json!({ "sent": false, "reason": "disabled_by_user" }));
        }
        let title: String = title.trim().chars().take(120).collect();
        let body: String = body.trim().chars().take(2000).collect();
        if title.is_empty() && body.is_empty() {
            return Err("The notification title and body cannot both be empty".to_string());
        }
        if self.preview_mode {
            self.append_log("info", &format!("Preview notification: [{title}] {body}"));
            return Ok(json!({ "sent": true, "preview": true }));
        }
        let (Some(client), Some(paths), Some(settings)) = (
            self.notify.client.as_ref(),
            self.notify.paths.as_ref(),
            self.notify.settings.as_ref(),
        ) else {
            return Err("Notification channels are not available in this context".to_string());
        };
        let payload = json!({
            "taskId": self.task_id,
            "pluginId": self.plugin_id,
            "extra": data,
        });
        let display_title = if title.is_empty() {
            self.task_name.as_str()
        } else {
            title.as_str()
        };
        let results = tokio::select! {
            results = notify::dispatch_notification(
                self.notify.app.as_ref(),
                client,
                paths,
                settings,
                "task",
                display_title,
                &body,
                &payload,
            ) => results,
            _ = self.abort_notify.notified() => return Err("The task was stopped".to_string()),
        };
        let mut sent_channels = Vec::new();
        let mut errors = Vec::new();
        for (channel, result) in results {
            match result {
                Ok(()) => {
                    self.append_log("info", &format!("Notification sent via {channel}"));
                    sent_channels.push(channel);
                }
                Err(error) => {
                    self.append_log("warn", &format!("{channel} notification failed: {error}"));
                    errors.push(format!("{channel}: {error}"));
                }
            }
        }
        Ok(json!({
            "sent": !sent_channels.is_empty(),
            "channels": sent_channels,
            "errors": errors,
        }))
    }

    /// `ctx.captcha.solveTurnstile` / `solveCfClearance` host half.
    async fn captcha_solve(&self, payload: Value) -> Result<Value, String> {
        if !self.declares_captcha {
            return Err("This task does not declare the 'tasks:captcha' permission".to_string());
        }
        if self.preview_mode {
            self.append_log("warn", "CF auto-solve skipped in preview mode");
            return Err(
                "CF auto-solve is not available in preview mode; save the task and run it manually"
                    .to_string(),
            );
        }
        let settings = self.captcha.settings.as_ref().ok_or_else(|| {
            "CF auto-solve settings are not available in this context".to_string()
        })?;
        if !settings.enabled {
            return Err(
                "CF auto-solve is disabled; enable it in the Tasks page CF auto-solve settings"
                    .to_string(),
            );
        }
        let paths = self
            .captcha
            .paths
            .as_ref()
            .ok_or_else(|| "CF auto-solve settings are not available in this context".to_string())?;
        let client = self.captcha.client.as_ref().ok_or_else(|| {
            "CF auto-solve network client is not available".to_string()
        })?;

        let kind = payload
            .get("kind")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if !matches!(kind, "turnstile" | "cf_clearance") {
            return Err("Unsupported captcha task kind".to_string());
        }
        let raw_url = payload
            .get("url")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if raw_url.is_empty() {
            return Err("The captcha request requires a url".to_string());
        }
        let parsed_url = Url::parse(raw_url)
            .map_err(|_| "The captcha URL is not a valid URL".to_string())?;
        let has_host = parsed_url
            .host_str()
            .map(|host| !host.trim().is_empty())
            .unwrap_or(false);
        if !matches!(parsed_url.scheme(), "http" | "https") || !has_host {
            return Err("The captcha URL must be an http:// or https:// URL with a host".to_string());
        }
        let optional_text = |key: &str| -> Option<String> {
            payload
                .get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_string)
        };
        match kind {
            "turnstile" => {
                let sitekey = payload
                    .get("sitekey")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|text| !text.is_empty())
                    .ok_or_else(|| "Turnstile solving requires a sitekey".to_string())?;
                let action = optional_text("action");
                let cdata = optional_text("cdata");
                let cancel = CaptchaCancel {
                    flag: self.abort.clone(),
                    notify: self.abort_notify.clone(),
                };
                let solution = captcha::solve_turnstile_with_services(
                    client,
                    &self.captcha.gateway_addrs,
                    paths,
                    settings,
                    self.captcha.proxy_url.as_deref(),
                    raw_url,
                    sitekey,
                    action.as_deref(),
                    cdata.as_deref(),
                    Some(cancel),
                    self.captcha.task_deadline,
                )
                .await
                .map_err(|error| error.to_string())?;
                self.append_log("info", "CF Turnstile token solved");
                let cf_clearance = match &solution.cf_clearance {
                    Some(cookie) => json!({
                        "cookie": format!("{}={}", cookie.name, cookie.value),
                        "name": cookie.name,
                        "value": cookie.value,
                        "domain": cookie.domain,
                        "path": cookie.path,
                        "httpOnly": cookie.http_only,
                        "secure": cookie.secure,
                    }),
                    None => Value::Null,
                };
                Ok(json!({
                    "token": solution.token,
                    "userAgent": solution.user_agent,
                    "cfClearance": cf_clearance,
                }))
            }
            "cf_clearance" => {
                let cancel = CaptchaCancel {
                    flag: self.abort.clone(),
                    notify: self.abort_notify.clone(),
                };
                let solution = captcha::solve_cf_clearance_with_services(
                    client,
                    &self.captcha.gateway_addrs,
                    paths,
                    settings,
                    self.captcha.proxy_url.as_deref(),
                    raw_url,
                    Some(cancel),
                    self.captcha.task_deadline,
                )
                .await
                .map_err(|error| error.to_string())?;
                self.append_log("info", "Cloudflare cf_clearance solved");
                Ok(json!({
                    "cookie": format!("{}={}", solution.name, solution.value),
                    "name": solution.name,
                    "value": solution.value,
                    "domain": solution.domain,
                    "path": solution.path,
                    "httpOnly": solution.http_only,
                    "secure": solution.secure,
                    "userAgent": solution.user_agent,
                    "proxy": solution.proxy,
                }))
            }
            _ => Err("Unsupported captcha task kind".to_string()),
        }
    }

    /// Validate a URL against the scheme, the SSRF guard and the allow-list.
    fn validate_url(&self, raw: &str) -> Result<Url, String> {
        let url = Url::parse(raw.trim()).map_err(|_| format!("Invalid request URL: {raw}"))?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err("Only http and https URLs can be requested".to_string());
        }
        if !url.username().is_empty() || url.password().is_some() {
            return Err("URLs with embedded credentials are not allowed".to_string());
        }
        let host = url
            .host_str()
            .map(normalize_host)
            .filter(|host| !host.is_empty())
            .ok_or_else(|| "The URL is missing a host".to_string())?;
        if is_blocked_host(&host) {
            return Err(format!("Host '{host}' is a loopback or private address"));
        }
        if self.domains.is_empty() {
            return Err("This task declares no allowed network domains".to_string());
        }
        if !host_matches_allow_list(&self.domains, &host) {
            return Err(format!(
                "Host '{host}' is not in this task's domain allow-list"
            ));
        }
        Ok(url)
    }

    /// Resolve the host and refuse any address the SSRF guard rejects. The
    /// literal check above already covers IP URLs; this catches names that
    /// resolve to loopback or private ranges.
    async fn verify_public_dns(&self, url: &Url) -> Result<(), String> {
        let host = url
            .host_str()
            .ok_or_else(|| "The URL is missing a host".to_string())?
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_string();
        if let Ok(ip) = host.parse::<IpAddr>() {
            return if is_blocked_ip(ip) {
                Err(format!(
                    "Host '{host}' resolves to a loopback or private address"
                ))
            } else {
                Ok(())
            };
        }
        let port = url.port_or_known_default().unwrap_or(443);
        let addresses = tokio::net::lookup_host((host.as_str(), port))
            .await
            .map_err(|error| format!("Could not resolve '{host}': {error}"))?;
        let mut seen = false;
        for address in addresses {
            seen = true;
            if is_blocked_ip(address.ip()) {
                return Err(format!(
                    "Host '{host}' resolves to a loopback or private address"
                ));
            }
        }
        if !seen {
            return Err(format!("Host '{host}' did not resolve"));
        }
        Ok(())
    }

    fn build_http_client(&self) -> Result<reqwest::Client, String> {
        let timeout = self
            .timeout
            .clamp(Duration::from_millis(1000), Duration::from_secs(60));
        let mut builder = reqwest::Client::builder()
            .redirect(Policy::none())
            .timeout(timeout)
            // Pass-through fetch proxy: forward encoded bodies and headers unchanged.
            .no_gzip()
            .no_brotli()
            .no_zstd()
            .no_deflate();
        match self.proxy_mode {
            ProxyMode::Direct => {
                // Explicit direct mode ignores process/container proxy variables
                // and any leftover proxy URL.
                builder = builder.no_proxy();
            }
            ProxyMode::Custom => {
                let proxy_url = normalize_sandbox_proxy_url(&self.proxy_url);
                if proxy_url.is_empty() {
                    return Err("Custom proxy mode requires a proxy URL".to_string());
                }
                let proxy = reqwest::Proxy::all(&proxy_url).map_err(|error| {
                    format!("Invalid task proxy URL: {}", error.without_url())
                })?;
                builder = builder.proxy(proxy);
            }
            ProxyMode::System => {
                // Never consume `settings.proxy_url` here: leave reqwest's
                // default system/env proxy detection untouched.
            }
        }
        builder.build().map_err(|error| {
            format!(
                "Failed to build the network client: {}",
                error.without_url()
            )
        })
    }

    /// Whether requests are explicitly forwarded through a task/profile proxy.
    ///
    /// Only [`ProxyMode::Custom`] with a non-empty URL qualifies: reqwest is
    /// then forced through `Proxy::all`, so the proxy resolves public hostnames
    /// remotely and the local DNS pre-check can be skipped. `System` mode stays
    /// conservative and still runs the local DNS pre-check because system proxy
    /// rules (`NO_PROXY` / `ProxyOverride`, per-scheme fallbacks) may bypass the
    /// proxy and connect directly. `validate_url` still rejects literal
    /// private/loopback targets and non-allow-listed hosts on every hop.
    fn uses_explicit_proxy(&self) -> bool {
        self.proxy_mode == ProxyMode::Custom && !self.proxy_url.trim().is_empty()
    }

    async fn http_request(&self, payload: Value) -> Result<Value, String> {
        let raw_url = payload["url"]
            .as_str()
            .ok_or_else(|| "The request has no url".to_string())?;
        let mut url = self.validate_url(raw_url)?;
        let mut method = parse_method(payload["method"].as_str())?;
        let mut headers = forwardable_headers(payload.get("headers"));
        let mut body = request_body(&payload)?;
        let client = self.build_http_client()?;

        let mut redirects = 0usize;
        loop {
            if self.is_aborted() {
                return Err("The task was stopped".to_string());
            }
            if !self.uses_explicit_proxy() {
                self.verify_public_dns(&url).await?;
            }

            let mut builder = client
                .request(method.clone(), url.clone())
                .headers(headers.clone());
            if !matches!(method, Method::GET | Method::HEAD) {
                if let Some(bytes) = &body {
                    builder = builder.body(bytes.clone());
                }
            }
            let response = tokio::select! {
                result = builder.send() => result.map_err(|error| describe_network_error(&error))?,
                _ = self.abort_notify.notified() => return Err("The task was stopped".to_string()),
            };

            let status = response.status();
            if matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308) {
                if let Some(location) = response.headers().get(reqwest::header::LOCATION) {
                    if redirects >= MAX_REDIRECTS {
                        return Err(format!("Too many redirects (at most {MAX_REDIRECTS})"));
                    }
                    let location = location
                        .to_str()
                        .map_err(|_| "The redirect Location is not valid UTF-8".to_string())?;
                    let next = url
                        .join(location)
                        .map_err(|error| format!("Invalid redirect target: {error}"))?;
                    let next = self.validate_url(next.as_str())?;
                    redirects += 1;
                    if status.as_u16() == 303
                        || ((status.as_u16() == 301 || status.as_u16() == 302)
                            && method != Method::GET
                            && method != Method::HEAD)
                    {
                        method = Method::GET;
                        body = None;
                        headers.remove(reqwest::header::CONTENT_TYPE);
                        headers.remove(reqwest::header::CONTENT_ENCODING);
                    }
                    url = next;
                    continue;
                }
            }

            if let Some(length) = response.content_length() {
                if length > MAX_RESPONSE_BYTES as u64 {
                    return Err("The response body exceeds 2 MB".to_string());
                }
            }
            let mut headers_map = serde_json::Map::new();
            let mut set_cookies = Vec::new();
            for (name, value) in response.headers() {
                let Ok(text) = value.to_str() else { continue };
                let key = name.as_str().to_ascii_lowercase();
                if key == "set-cookie" {
                    set_cookies.push(Value::String(text.to_string()));
                }
                if let Some(existing) = headers_map.get(&key).and_then(Value::as_str) {
                    let combined = format!("{existing}, {text}");
                    headers_map.insert(key, Value::String(combined));
                } else {
                    headers_map.insert(key, Value::String(text.to_string()));
                }
            }

            let mut response = response;
            let mut bytes = Vec::new();
            loop {
                let chunk = tokio::select! {
                    next = response.chunk() => next.map_err(|error| format!("Failed to read the response body: {error}"))?,
                    _ = self.abort_notify.notified() => return Err("The task was stopped".to_string()),
                };
                let Some(chunk) = chunk else { break };
                if bytes.len() + chunk.len() > MAX_RESPONSE_BYTES {
                    return Err("The response body exceeds 2 MB".to_string());
                }
                bytes.extend_from_slice(&chunk);
            }

            return Ok(json!({
                "ok": status.is_success(),
                "status": status.as_u16(),
                "statusText": status.canonical_reason().unwrap_or(""),
                "url": response.url().as_str(),
                "headers": headers_map,
                "setCookies": set_cookies,
                "body": String::from_utf8_lossy(&bytes).into_owned(),
            }));
        }
    }
}

/// Normalize one sandbox proxy URL.
///
/// A bare `host:port` gets an `http://` scheme (legacy configs), and
/// `socks5://` is upgraded to `socks5h://` (case-insensitive) so the proxy
/// resolves target hostnames remotely instead of the host doing local DNS.
fn normalize_sandbox_proxy_url(raw: &str) -> String {
    const SOCKS5_PREFIX: &str = "socks5://";
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let with_scheme = if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        format!("http://{trimmed}")
    };
    if with_scheme.len() >= SOCKS5_PREFIX.len()
        && with_scheme.as_bytes()[..SOCKS5_PREFIX.len()]
            .eq_ignore_ascii_case(SOCKS5_PREFIX.as_bytes())
    {
        format!("socks5h://{}", &with_scheme[SOCKS5_PREFIX.len()..])
    } else {
        with_scheme
    }
}

fn describe_network_error(error: &reqwest::Error) -> &'static str {
    if error.is_timeout() {
        "the request timed out"
    } else if error.is_connect() {
        "the connection failed"
    } else if error.is_request() {
        "the request could not be built or sent"
    } else {
        "the network request failed"
    }
}

fn parse_method(raw: Option<&str>) -> Result<Method, String> {
    let method = raw.unwrap_or("GET").trim().to_ascii_uppercase();
    match method.as_str() {
        "GET" => Ok(Method::GET),
        "POST" => Ok(Method::POST),
        "PUT" => Ok(Method::PUT),
        "PATCH" => Ok(Method::PATCH),
        "DELETE" => Ok(Method::DELETE),
        "HEAD" => Ok(Method::HEAD),
        _ => Err(format!("Unsupported HTTP method '{method}'")),
    }
}

fn forwardable_headers(raw: Option<&Value>) -> HeaderMap {
    let mut map = HeaderMap::new();
    let Some(object) = raw.and_then(Value::as_object) else {
        return map;
    };
    for (name, value) in object {
        let lower = name.trim().to_ascii_lowercase();
        if lower.is_empty() || FORBIDDEN_HEADERS.contains(&lower.as_str()) {
            continue;
        }
        let Ok(name) = HeaderName::from_bytes(lower.as_bytes()) else {
            continue;
        };
        let text = match value {
            Value::String(text) => text.clone(),
            Value::Null => continue,
            _ => value.to_string(),
        };
        let Ok(value) = HeaderValue::from_str(&text) else {
            continue;
        };
        map.insert(name, value);
    }
    map
}

fn request_body(payload: &Value) -> Result<Option<Vec<u8>>, String> {
    match payload.get("body") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => {
            if text.len() > MAX_REQUEST_BYTES {
                return Err("The request body exceeds 2 MB".to_string());
            }
            Ok(Some(text.as_bytes().to_vec()))
        }
        Some(other) => {
            let text = other.to_string();
            if text.len() > MAX_REQUEST_BYTES {
                return Err("The request body exceeds 2 MB".to_string());
            }
            Ok(Some(text.into_bytes()))
        }
    }
}

/// Normalize a host/allow-list entry: trim whitespace and IPv6 brackets, drop
/// any trailing FQDN dot (`localhost.` -> `localhost`) and lower-case.
fn normalize_host(host: &str) -> String {
    host.trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase()
}

/// Whether `host` matches one allow-list entry. `*` matches any public host
/// (the SSRF guard still runs first); `*.example.com` matches subdomains but
/// not the bare domain.
pub fn host_matches_allow_list(allow_list: &[String], host: &str) -> bool {
    let host = normalize_host(host);
    if host.is_empty() {
        return false;
    }
    allow_list.iter().any(|entry| {
        let entry = normalize_host(entry);
        if entry == "*" {
            true
        } else if let Some(domain) = entry.strip_prefix("*.") {
            !domain.is_empty()
                && host.len() > domain.len() + 1
                && host.ends_with(&format!(".{domain}"))
        } else {
            host == entry
        }
    })
}

fn is_blocked_host(host: &str) -> bool {
    let host = normalize_host(host);
    if host.is_empty()
        || host == "localhost"
        || host.ends_with(".localhost")
        || host.ends_with(".local")
    {
        return true;
    }
    match host.parse::<IpAddr>() {
        Ok(ip) => is_blocked_ip(ip),
        Err(_) => false,
    }
}

fn is_blocked_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_blocked_v4(v4),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_blocked_v4(v4);
            }
            let segment = v6.segments()[0];
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (segment & 0xfe00) == 0xfc00
                || (segment & 0xffc0) == 0xfe80
        }
    }
}

fn is_blocked_v4(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_unspecified()
        || ip.is_multicast()
        || octets[0] == 0
        || (octets[0] == 100 && (64..=127).contains(&octets[1]))
}

/// The Rust half of `ctx.crypto`.
fn crypto_helper(operation: &str, first: &str, second: &str) -> Result<String, String> {
    match operation {
        "md5" => Ok(hex::encode(md5::compute(first.as_bytes()).0)),
        "sha1" => Ok(hex::encode(ring::digest::digest(
            &ring::digest::SHA1_FOR_LEGACY_USE_ONLY,
            first.as_bytes(),
        ))),
        "sha256" => {
            use sha2::{Digest, Sha256};
            let mut hasher = Sha256::new();
            hasher.update(first.as_bytes());
            Ok(hex::encode(hasher.finalize()))
        }
        "hmacSha256" => {
            use ring::hmac;
            let key = hmac::Key::new(hmac::HMAC_SHA256, first.as_bytes());
            let tag = hmac::sign(&key, second.as_bytes());
            Ok(hex::encode(tag.as_ref()))
        }
        "base64Encode" => Ok(BASE64.encode(first.as_bytes())),
        "base64Decode" => {
            let bytes = BASE64
                .decode(first.trim())
                .map_err(|_| "The base64 input is invalid".to_string())?;
            String::from_utf8(bytes)
                .map_err(|_| "The decoded base64 is not valid UTF-8".to_string())
        }
        "randomHex" => {
            use ring::rand::{SecureRandom, SystemRandom};
            let length = first.trim().parse::<usize>().unwrap_or(16).clamp(1, 64);
            let mut buffer = vec![0u8; length];
            SystemRandom::new()
                .fill(&mut buffer)
                .map_err(|_| "Failed to generate random bytes".to_string())?;
            Ok(hex::encode(buffer))
        }
        _ => Err(format!("Unsupported crypto operation: {operation}")),
    }
}

/// Default PoW search budget when the caller does not pass `maxAttempts`.
pub(crate) const DEFAULT_POW_MAX_ATTEMPTS: u64 = 50_000_000;
/// Largest `maxAttempts` representable exactly by JavaScript `Number`
/// (`Number.MAX_SAFE_INTEGER`, i.e. `2^53 - 1`).
const MAX_POW_SAFE_ATTEMPTS: u64 = 9_007_199_254_740_991;
const POW_MAX_ATTEMPTS_ERROR: &str =
    "PoW maxAttempts must be a non-negative integer (0 for unlimited)";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum PowAlgorithm {
    #[default]
    Sha256,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum PowNonceFormat {
    #[default]
    Hex8,
    Decimal,
    Hex,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PowSolveOptions {
    pub algorithm: PowAlgorithm,
    pub nonce_format: PowNonceFormat,
    pub suffix: String,
    /// `None` (or `Some(0)`) means unlimited attempts, bounded only by
    /// `abort` / task timeout and the `Hex8` 32-bit nonce space.
    pub max_attempts: Option<u64>,
}

impl Default for PowSolveOptions {
    fn default() -> Self {
        Self {
            algorithm: PowAlgorithm::Sha256,
            nonce_format: PowNonceFormat::Hex8,
            suffix: String::new(),
            max_attempts: Some(DEFAULT_POW_MAX_ATTEMPTS),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PowSolveOutput {
    pub nonce: String,
    pub attempts: u64,
    pub hash: String,
}

const POW_HEX_DIGITS: &[u8; 16] = b"0123456789abcdef";

fn write_hex8_nonce(value: u32, buffer: &mut [u8; 8]) {
    for (index, slot) in buffer.iter_mut().enumerate() {
        let shift = 28 - index * 4;
        *slot = POW_HEX_DIGITS[((value >> shift) & 0x0f) as usize];
    }
}

fn write_decimal_nonce(mut value: u64, buffer: &mut [u8; 20]) -> &[u8] {
    let mut index = buffer.len();
    loop {
        index -= 1;
        buffer[index] = b'0' + (value % 10) as u8;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    &buffer[index..]
}

fn write_hex_nonce(mut value: u64, buffer: &mut [u8; 16]) -> &[u8] {
    if value == 0 {
        buffer[buffer.len() - 1] = b'0';
        return &buffer[buffer.len() - 1..];
    }
    let mut index = buffer.len();
    while value > 0 {
        index -= 1;
        buffer[index] = POW_HEX_DIGITS[(value & 0x0f) as usize];
        value >>= 4;
    }
    &buffer[index..]
}

/// Search `nonce` values whose `SHA-256(prefix + nonce [+ suffix])` starts with
/// `difficulty` zero bits (MSB first). Nonce encoding depends on `options`:
/// `Hex8` (8 lowercase hex digits, default), `Decimal` (`0`, `1`, …) or `Hex`
/// (variable-length lowercase hex, `0` encoded as `"0"`). All scratch buffers
/// live on the stack. Checks `abort` every 4096 attempts so a stopped task stops
/// hashing promptly.
pub(crate) fn solve_pow_challenge(
    prefix: &str,
    difficulty: u32,
    options: &PowSolveOptions,
    abort: &AtomicBool,
) -> Result<PowSolveOutput, String> {
    if difficulty > 256 {
        return Err("PoW difficulty must be an integer between 0 and 256".to_string());
    }
    let requested_limit = match options.max_attempts {
        None | Some(0) => None,
        Some(limit) if limit > MAX_POW_SAFE_ATTEMPTS => {
            return Err(POW_MAX_ATTEMPTS_ERROR.to_string());
        }
        Some(limit) => Some(limit),
    };
    use sha2::{Digest, Sha256};
    let hex8_space = u64::from(u32::MAX) + 1;
    let effective_limit = match options.nonce_format {
        PowNonceFormat::Hex8 => {
            Some(requested_limit.map_or(hex8_space, |limit| limit.min(hex8_space)))
        }
        PowNonceFormat::Decimal | PowNonceFormat::Hex => requested_limit,
    };
    let hex8_space_exhausted = options.nonce_format == PowNonceFormat::Hex8
        && effective_limit == Some(hex8_space)
        && requested_limit.map_or(true, |limit| limit >= hex8_space);
    let full_zero_bytes = (difficulty / 8) as usize;
    let remaining_bits = difficulty % 8;
    let tail_mask: u8 = if remaining_bits == 0 {
        0
    } else {
        0xff << (8 - remaining_bits)
    };
    let base_hasher = match options.algorithm {
        PowAlgorithm::Sha256 => {
            let mut hasher = Sha256::new();
            hasher.update(prefix.as_bytes());
            hasher
        }
    };
    let suffix_bytes = options.suffix.as_bytes();
    let mut hex8_buffer = [0u8; 8];
    let mut decimal_buffer = [0u8; 20];
    let mut hex_buffer = [0u8; 16];
    let mut attempt: u64 = 0;
    while effective_limit.map_or(true, |limit| attempt < limit) {
        if attempt & 0x0fff == 0 && abort.load(Ordering::SeqCst) {
            return Err("The task was stopped".to_string());
        }
        let nonce_bytes: &[u8] = match options.nonce_format {
            PowNonceFormat::Hex8 => {
                write_hex8_nonce(attempt as u32, &mut hex8_buffer);
                &hex8_buffer
            }
            PowNonceFormat::Decimal => write_decimal_nonce(attempt, &mut decimal_buffer),
            PowNonceFormat::Hex => write_hex_nonce(attempt, &mut hex_buffer),
        };
        let mut hasher = base_hasher.clone();
        hasher.update(nonce_bytes);
        if !suffix_bytes.is_empty() {
            hasher.update(suffix_bytes);
        }
        let digest = hasher.finalize();
        let prefix_ok = digest[..full_zero_bytes].iter().all(|&byte| byte == 0);
        let tail_ok = remaining_bits == 0 || digest[full_zero_bytes] & tail_mask == 0;
        if prefix_ok && tail_ok {
            let nonce = std::str::from_utf8(nonce_bytes)
                .map_err(|_| "Failed to encode the PoW nonce".to_string())?
                .to_string();
            return Ok(PowSolveOutput {
                nonce,
                attempts: attempt + 1,
                hash: hex::encode(digest),
            });
        }
        if attempt == u64::MAX {
            break;
        }
        attempt += 1;
    }
    if hex8_space_exhausted {
        Err(format!(
            "No nonce satisfies the PoW difficulty of {difficulty} bits within 32-bit hex8 space"
        ))
    } else if let Some(limit) = effective_limit {
        Err(format!(
            "No nonce satisfies the PoW difficulty of {difficulty} bits within {limit} attempts"
        ))
    } else {
        Err(format!(
            "No nonce satisfies the PoW difficulty of {difficulty} bits within 64-bit nonce space"
        ))
    }
}

fn parse_pow_solve_request(request: &Value) -> Result<(String, u32, PowSolveOptions), String> {
    let Some(object) = request.as_object() else {
        return Err("The PoW request must be a JSON object".to_string());
    };
    let prefix = object
        .get("prefix")
        .and_then(Value::as_str)
        .ok_or_else(|| "PoW prefix must be a string".to_string())?
        .to_string();
    let difficulty = object
        .get("difficulty")
        .and_then(Value::as_u64)
        .filter(|value| *value <= 256)
        .ok_or_else(|| "PoW difficulty must be an integer between 0 and 256".to_string())?
        as u32;
    let mut options = PowSolveOptions::default();
    match object.get("options") {
        None | Some(Value::Null) => {}
        Some(Value::Object(options_object)) => {
            if let Some(value) = options_object.get("algorithm") {
                if !value.is_null() {
                    let raw = value
                        .as_str()
                        .ok_or_else(|| format!("Unsupported PoW algorithm: {value}"))?;
                    let normalized = raw.trim().to_ascii_lowercase();
                    if !normalized.is_empty() {
                        match normalized.as_str() {
                            "sha256" | "sha-256" => options.algorithm = PowAlgorithm::Sha256,
                            _ => return Err(format!("Unsupported PoW algorithm: {raw}")),
                        }
                    }
                }
            }
            if let Some(value) = options_object.get("nonceFormat") {
                if !value.is_null() {
                    let raw = value
                        .as_str()
                        .ok_or_else(|| format!("Unsupported PoW nonceFormat: {value}"))?;
                    let normalized = raw.trim().to_ascii_lowercase();
                    if !normalized.is_empty() {
                        options.nonce_format = match normalized.as_str() {
                            "hex8" => PowNonceFormat::Hex8,
                            "decimal" => PowNonceFormat::Decimal,
                            "hex" => PowNonceFormat::Hex,
                            _ => return Err(format!("Unsupported PoW nonceFormat: {raw}")),
                        };
                    }
                }
            }
            if let Some(value) = options_object.get("suffix") {
                if !value.is_null() {
                    let raw = value
                        .as_str()
                        .ok_or_else(|| "PoW suffix must be a string".to_string())?;
                    options.suffix = raw.to_string();
                }
            }
            if let Some(value) = options_object.get("maxAttempts") {
                if !value.is_null() {
                    let parsed = value
                        .as_u64()
                        .ok_or_else(|| POW_MAX_ATTEMPTS_ERROR.to_string())?;
                    options.max_attempts = if parsed == 0 {
                        None
                    } else if parsed <= MAX_POW_SAFE_ATTEMPTS {
                        Some(parsed)
                    } else {
                        return Err(POW_MAX_ATTEMPTS_ERROR.to_string());
                    };
                }
            }
        }
        Some(_) => return Err("PoW options must be an object".to_string()),
    }
    Ok((prefix, difficulty, options))
}

/// Shared host bridge for `ctx.crypto.solvePow` (used by both the real sandbox
/// and the `builtin_plugins` test harness). Parses
/// `{ "prefix", "difficulty", "options" }` and returns
/// `{ "v": { "nonce", "attempts", "hash" } }` or `{ "__err": "..." }`.
pub(crate) fn host_solve_pow_json(request_json: &str, abort: &AtomicBool) -> String {
    let request: Value = match serde_json::from_str(request_json) {
        Ok(value) => value,
        Err(_) => return json!({ "__err": "The PoW request is not valid JSON" }).to_string(),
    };
    match parse_pow_solve_request(&request) {
        Ok((prefix, difficulty, options)) => {
            match solve_pow_challenge(&prefix, difficulty, &options, abort) {
                Ok(output) => json!({
                    "v": {
                        "nonce": output.nonce,
                        "attempts": output.attempts,
                        "hash": output.hash,
                    }
                })
                .to_string(),
                Err(error) => json!({ "__err": error }).to_string(),
            }
        }
        Err(error) => json!({ "__err": error }).to_string(),
    }
}

const JS_BOOTSTRAP: &str = r#"
(() => {
  const hostHttp = globalThis.__host_http;
  const hostSleep = globalThis.__host_sleep;
  const hostNotify = globalThis.__host_notify;
  const hostLog = globalThis.__host_log;
  const hostStorageGet = globalThis.__host_storage_get;
  const hostStorageSet = globalThis.__host_storage_set;
  const hostStorageDel = globalThis.__host_storage_del;
  const hostStorageKeys = globalThis.__host_storage_keys;
  const hostCrypto = globalThis.__host_crypto;
  const hostChannelsReport = globalThis.__host_channels_report;
  const hostCaptchaSolve = globalThis.__host_captcha_solve;
  delete globalThis.__host_http;
  delete globalThis.__host_sleep;
  delete globalThis.__host_notify;
  delete globalThis.__host_log;
  delete globalThis.__host_storage_get;
  delete globalThis.__host_storage_set;
  delete globalThis.__host_storage_del;
  delete globalThis.__host_storage_keys;
  delete globalThis.__host_crypto;
  delete globalThis.__host_channels_report;
  delete globalThis.__host_captcha_solve;

  function printable(value) {
    if (typeof value === 'string') return value;
    if (value instanceof Error) return value.stack || value.message || String(value);
    try { return JSON.stringify(value); } catch { return String(value); }
  }
  function logLine(level, args) {
    try { hostLog(level, args.map(printable).join(' ')); } catch {}
  }
  const logger = Object.freeze({
    log: (...args) => logLine('log', args),
    info: (...args) => logLine('info', args),
    warn: (...args) => logLine('warn', args),
    error: (...args) => logLine('error', args),
  });
  Object.defineProperty(globalThis, 'console', { value: logger, writable: false, configurable: false });

  class SandboxResponse {
    constructor(raw) {
      this.ok = Boolean(raw.ok);
      this.status = Number(raw.status || 0);
      this.statusText = String(raw.statusText || '');
      this.url = String(raw.url || '');
      this.headers = Object.freeze({ ...(raw.headers || {}) });
      this.setCookies = Object.freeze(Array.isArray(raw.setCookies) ? raw.setCookies.map(String) : []);
      this.body = String(raw.body || '');
      Object.freeze(this);
    }
    async text() { return this.body; }
    async json() { return JSON.parse(this.body); }
  }

  function normalizeBody(body) {
    if (body === undefined || body === null) return null;
    if (typeof body === 'string') return body;
    try { return JSON.stringify(body); } catch { return String(body); }
  }

  async function doRequest(url, init = {}) {
    const req = {
      url: String(url),
      method: String((init && init.method) || 'GET'),
      headers: init && typeof init.headers === 'object' && init.headers !== null ? init.headers : {},
      body: normalizeBody(init ? init.body : undefined),
    };
    const raw = await hostHttp(JSON.stringify(req));
    const parsed = JSON.parse(raw);
    if (parsed && parsed.__err) throw new Error(parsed.__err);
    return new SandboxResponse(parsed);
  }

  async function doSleep(ms) {
    const message = await hostSleep(Number(ms) || 0);
    if (message) throw new Error(message);
  }

  Object.defineProperty(globalThis, 'fetch', {
    value: (url, init) => doRequest(url, init),
    writable: false,
    configurable: false,
  });
  Object.defineProperty(globalThis, 'sleep', {
    value: (ms) => doSleep(ms),
    writable: false,
    configurable: false,
  });

  function unwrapSync(raw) {
    const parsed = JSON.parse(raw);
    if (parsed && parsed.__err) throw new Error(parsed.__err);
    return parsed.v;
  }

  const httpHelper = Object.freeze({
    request: (url, init) => doRequest(url, init),
    get: (url, init = {}) => doRequest(url, { ...init, method: 'GET' }),
    post: (url, body, init = {}) => {
      const headers = { ...(init && init.headers ? init.headers : {}) };
      if (body !== undefined && body !== null && typeof body !== 'string' && !Object.keys(headers).some((key) => key.toLowerCase() === 'content-type')) {
        headers['Content-Type'] = 'application/json';
      }
      return doRequest(url, { ...init, method: 'POST', headers, body });
    },
    put: (url, body, init = {}) => doRequest(url, { ...init, method: 'PUT', body }),
    patch: (url, body, init = {}) => doRequest(url, { ...init, method: 'PATCH', body }),
    delete: (url, init = {}) => doRequest(url, { ...init, method: 'DELETE' }),
    async getText(url, init = {}) {
      const response = await doRequest(url, { ...init, method: 'GET' });
      return response.body;
    },
    async getJson(url, init = {}) {
      const response = await doRequest(url, { ...init, method: 'GET' });
      return JSON.parse(response.body);
    },
    async postJson(url, body, init = {}) {
      const headers = { 'Content-Type': 'application/json', ...(init && init.headers ? init.headers : {}) };
      const response = await doRequest(url, { ...init, method: 'POST', headers, body });
      return JSON.parse(response.body);
    },
  });

  const storageHelper = Object.freeze({
    async get(key) { return unwrapSync(hostStorageGet(String(key))); },
    async set(key, value) {
      const text = typeof value === 'string' ? value : JSON.stringify(value);
      unwrapSync(hostStorageSet(String(key), text));
    },
    async delete(key) { unwrapSync(hostStorageDel(String(key))); },
    async keys() { return unwrapSync(hostStorageKeys()); },
  });

  const notifyHelper = Object.freeze({
    async send(title, body, data = null) {
      const raw = await hostNotify(JSON.stringify({ title: String(title || ''), body: String(body || ''), data }));
      const parsed = JSON.parse(raw);
      if (parsed && parsed.__err) throw new Error(parsed.__err);
      return parsed;
    },
  });

  const cryptoHelper = Object.freeze({
    md5: (value) => unwrapSync(hostCrypto('md5', String(value ?? ''), '')),
    sha1: (value) => unwrapSync(hostCrypto('sha1', String(value ?? ''), '')),
    sha256: (value) => unwrapSync(hostCrypto('sha256', String(value ?? ''), '')),
    solvePow: (prefix, difficulty, options) => unwrapSync(hostCrypto('solvePow', JSON.stringify({ prefix: String(prefix ?? ''), difficulty, options: options === undefined ? null : options }), '')),
    hmacSha256: (key, message) => unwrapSync(hostCrypto('hmacSha256', String(key ?? ''), String(message ?? ''))),
    base64Encode: (value) => unwrapSync(hostCrypto('base64Encode', String(value ?? ''), '')),
    base64Decode: (value) => unwrapSync(hostCrypto('base64Decode', String(value ?? ''), '')),
    randomHex: (length = 16) => unwrapSync(hostCrypto('randomHex', String(length), '')),
  });

  const channelsHelper = Object.freeze({
    async reportQuota(channelId, payload = {}) {
      const raw = hostChannelsReport(String(channelId || ''), JSON.stringify(payload ?? {}));
      const parsed = JSON.parse(raw);
      if (parsed && parsed.__err) throw new Error(parsed.__err);
      return parsed;
    },
  });

  const captchaHelper = Object.freeze({
    async solveTurnstile(options = {}) {
      const raw = await hostCaptchaSolve(JSON.stringify({
        kind: 'turnstile',
        url: String(options.url || ''),
        sitekey: String(options.sitekey || ''),
        action: options.action ? String(options.action) : '',
        cdata: options.cdata ? String(options.cdata) : '',
      }));
      const parsed = JSON.parse(raw);
      if (parsed && parsed.__err) throw new Error(parsed.__err);
      return parsed;
    },
    async solveCfClearance(options = {}) {
      const raw = await hostCaptchaSolve(JSON.stringify({
        kind: 'cf_clearance',
        url: String(options.url || ''),
      }));
      const parsed = JSON.parse(raw);
      if (parsed && parsed.__err) throw new Error(parsed.__err);
      return parsed;
    },
  });

  globalThis.__buildCtx = (metaJson) => {
    const meta = JSON.parse(metaJson);
    const rawBrowserSession = meta.browserSession;
    const browserSession = rawBrowserSession && typeof rawBrowserSession === 'object'
      ? Object.freeze({
          ...rawBrowserSession,
          localStorage: Object.freeze(
            rawBrowserSession.localStorage && typeof rawBrowserSession.localStorage === 'object'
              ? { ...rawBrowserSession.localStorage }
              : {}
          ),
        })
      : null;
    const clientCtx = {
      form: Object.freeze({ ...(meta.form || {}) }),
      task: Object.freeze({ ...(meta.task || {}) }),
      http: httpHelper,
      storage: storageHelper,
      notify: notifyHelper,
      crypto: cryptoHelper,
      sleep: (ms) => doSleep(ms),
      log: (...args) => logLine('log', args),
    };
    if (meta.channelsQuota === true) {
      clientCtx.channels = channelsHelper;
    }
    if (meta.captcha === true) {
      clientCtx.captcha = captchaHelper;
    }
    Object.defineProperty(clientCtx, 'browserSession', {
      value: browserSession,
      writable: false,
      enumerable: true,
      configurable: false,
    });
    return clientCtx;
  };
})();
"#;

/// Turn `export async function onSchedule` style declarations into plain ones
/// so the same file can be evaluated as a script (both ESM and script styles
/// are accepted).
fn normalize_script_exports(script: &str) -> String {
    let mut output = String::with_capacity(script.len());
    for line in script.lines() {
        let trimmed = line.trim_start();
        if let Some(rest) = trimmed
            .strip_prefix("export async function ")
            .map(|rest| format!("async function {rest}"))
            .or_else(|| {
                trimmed
                    .strip_prefix("export function ")
                    .map(|rest| format!("function {rest}"))
            })
            .or_else(|| {
                trimmed
                    .strip_prefix("export const ")
                    .map(|rest| format!("const {rest}"))
            })
            .or_else(|| {
                trimmed
                    .strip_prefix("export let ")
                    .map(|rest| format!("let {rest}"))
            })
            .or_else(|| {
                trimmed
                    .strip_prefix("export var ")
                    .map(|rest| format!("var {rest}"))
            })
        {
            output.push_str(&rest);
        } else {
            output.push_str(line);
        }
        output.push('\n');
    }
    output
}

fn format_js_error(ctx: &rquickjs::Ctx<'_>, error: rquickjs::Error) -> String {
    if matches!(error, rquickjs::Error::Exception) {
        let caught = ctx.catch();
        if let Some(exception) = caught.as_exception() {
            let message = exception
                .message()
                .unwrap_or_else(|| "The task script threw an exception".to_string());
            if let Some(stack) = exception.stack() {
                let first_frame = stack.lines().next().unwrap_or("").trim();
                if !first_frame.is_empty() {
                    return format!("{message} ({first_frame})");
                }
            }
            return message;
        }
    }
    error.to_string()
}

/// Execute one sandbox run and never panic outward.
pub async fn execute_sandbox(input: SandboxInput) -> TaskExecutionOutcome {
    let started = Instant::now();
    let timeout_secs = input.timeout_secs.clamp(1, 300);
    let timeout = Duration::from_millis(u64::from(timeout_secs) * 1000);
    let host = SandboxHost {
        task_id: input.task_id.clone(),
        task_name: input.task_name.clone(),
        plugin_id: input.plugin_id.clone().unwrap_or_default(),
        domains: input.domains.clone(),
        declares_notify: input.declares_notify,
        declares_channels_quota_write: input.declares_channels_quota_write,
        declares_captcha: input.declares_captcha,
        manager: input.manager.clone(),
        notify_allowed: input.notify_allowed,
        proxy_mode: input.proxy_mode,
        proxy_url: input.proxy_url.clone(),
        timeout,
        preview_mode: input.preview_mode,
        abort: input.abort.clone(),
        abort_notify: input.abort_notify.clone(),
        notify: input.notify.clone(),
        captcha: input.captcha.clone(),
        logs: Arc::new(Mutex::new(OutputBuffer::new())),
        storage: Arc::new(Mutex::new(StorageState {
            map: input.initial_storage.clone(),
            dirty: false,
        })),
    };

    let meta_json = serde_json::to_string(&json!({
        "channelsQuota": input.declares_channels_quota_write,
        "captcha": input.declares_captcha,
        "form": input.form_values,
        "browserSession": input.browser_session.clone().unwrap_or(Value::Null),
        "task": {
            "id": input.task_id,
            "name": input.task_name,
            "pluginId": input.plugin_id,
            "trigger": input.trigger,
            "action": input.action_id,
            "triggerTime": chrono::Local::now().to_rfc3339(),
        },
    }))
    .unwrap_or_else(|_| "{}".to_string());
    let action_json =
        serde_json::to_string(&input.action_id).unwrap_or_else(|_| "null".to_string());
    let script = normalize_script_exports(&input.script_body);

    let timed_out = Arc::new(AtomicBool::new(false));
    let watchdog_abort = input.abort.clone();
    let watchdog_notify = input.abort_notify.clone();
    let watchdog_flag = timed_out.clone();
    let watchdog = tokio::spawn(async move {
        tokio::time::sleep(timeout).await;
        watchdog_flag.store(true, Ordering::SeqCst);
        watchdog_abort.store(true, Ordering::SeqCst);
        watchdog_notify.notify_waiters();
    });

    let host_for_thread = host.clone();
    let eval_result = tokio::task::spawn_blocking(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|error| format!("Failed to start the task sandbox: {error}"))?;
        let local = tokio::task::LocalSet::new();
        runtime.block_on(local.run_until(run_in_quickjs(
            &script,
            &meta_json,
            &action_json,
            &host_for_thread,
        )))
    })
    .await
    .unwrap_or_else(|error| Err(format!("The task sandbox thread failed: {error}")));
    watchdog.abort();

    let duration_ms = started.elapsed().as_millis() as i64;
    let output = host.take_logs();
    let (storage_dirty, new_storage) = host.storage_snapshot();

    match eval_result {
        Ok(value) => {
            let mut outcome = TaskExecutionOutcome {
                success: true,
                status: "success".to_string(),
                duration_ms,
                output,
                storage_dirty,
                new_storage,
                ..TaskExecutionOutcome::default()
            };
            apply_script_return(&mut outcome, value);
            outcome
        }
        Err(error) => {
            let (status, message) = if timed_out.load(Ordering::SeqCst) {
                (
                    "failed",
                    format!("The task exceeded its {timeout_secs} second timeout"),
                )
            } else if input.abort.load(Ordering::SeqCst) {
                ("cancelled", "The task was stopped".to_string())
            } else {
                ("failed", error)
            };
            TaskExecutionOutcome {
                success: false,
                status: status.to_string(),
                duration_ms,
                output,
                error: Some(message.clone()),
                message: Some(message),
                level: Some(
                    if status == "cancelled" {
                        "warning"
                    } else {
                        "error"
                    }
                    .to_string(),
                ),
                storage_dirty,
                new_storage,
                ..TaskExecutionOutcome::default()
            }
        }
    }
}

/// Preview a script without persisting anything or sending real
/// notifications; `ctx.notify.send` only writes to the run log.
pub async fn preview_script(mut input: SandboxInput) -> TaskExecutionOutcome {
    input.preview_mode = true;
    execute_sandbox(input).await
}

async fn run_in_quickjs(
    script: &str,
    meta_json: &str,
    action_json: &str,
    host: &SandboxHost,
) -> Result<Value, String> {
    let runtime = AsyncRuntime::new()
        .map_err(|error| format!("Failed to initialize the task sandbox: {error}"))?;
    runtime.set_memory_limit(MEMORY_LIMIT).await;
    runtime.set_max_stack_size(STACK_LIMIT).await;
    let interrupt_flag = host.abort.clone();
    runtime
        .set_interrupt_handler(Some(Box::new(move || {
            interrupt_flag.load(Ordering::SeqCst)
        })))
        .await;
    let context = AsyncContext::full(&runtime)
        .await
        .map_err(|error| format!("Failed to create the task sandbox context: {error}"))?;

    let host = host.clone();
    let meta_json = meta_json.to_string();
    let action_json = action_json.to_string();
    let wrapped = format!(
        r#"(async () => {{
  "use strict";
  const ctx = globalThis.__buildCtx(globalThis.__meta_json);
  const __action = JSON.parse(globalThis.__action_json);
  delete globalThis.__buildCtx;
  delete globalThis.__meta_json;
  delete globalThis.__action_json;
  const __topResult = await (async () => {{
{script}
    if (__action !== null) {{
      if (typeof onAction !== 'function') {{
        throw new Error('The task script does not define onAction(action, ctx)');
      }}
      return await onAction(__action, ctx);
    }}
    if (typeof onSchedule === 'function') {{
      return await onSchedule(ctx);
    }}
    return undefined;
  }})();
  return JSON.stringify(__topResult === undefined ? null : __topResult);
}})()"#
    );

    let outcome: Result<String, String> = context
        .async_with(async |js| {
            let globals = js.globals();

            let log_host = host.clone();
            let log = Function::new(js.clone(), move |level: String, message: String| {
                log_host.append_log(&level, &message);
            })
            .map_err(|error| format!("Failed to register the log bridge: {error}"))?;
            globals
                .set("__host_log", log)
                .map_err(|error| error.to_string())?;

            let storage_get_host = host.clone();
            let storage_get = Function::new(js.clone(), move |key: String| -> String {
                match storage_get_host.storage_get(&key) {
                    Ok(value) => json!({ "v": value }).to_string(),
                    Err(error) => json!({ "__err": error }).to_string(),
                }
            })
            .map_err(|error| error.to_string())?;
            globals
                .set("__host_storage_get", storage_get)
                .map_err(|error| error.to_string())?;

            let storage_set_host = host.clone();
            let storage_set =
                Function::new(js.clone(), move |key: String, value: String| -> String {
                    match storage_set_host.storage_set(&key, &value) {
                        Ok(()) => json!({ "v": true }).to_string(),
                        Err(error) => json!({ "__err": error }).to_string(),
                    }
                })
                .map_err(|error| error.to_string())?;
            globals
                .set("__host_storage_set", storage_set)
                .map_err(|error| error.to_string())?;

            let storage_del_host = host.clone();
            let storage_del = Function::new(js.clone(), move |key: String| -> String {
                match storage_del_host.storage_delete(&key) {
                    Ok(()) => json!({ "v": true }).to_string(),
                    Err(error) => json!({ "__err": error }).to_string(),
                }
            })
            .map_err(|error| error.to_string())?;
            globals
                .set("__host_storage_del", storage_del)
                .map_err(|error| error.to_string())?;

            let storage_keys_host = host.clone();
            let storage_keys = Function::new(js.clone(), move || -> String {
                match storage_keys_host.storage_keys() {
                    Ok(keys) => json!({ "v": keys }).to_string(),
                    Err(error) => json!({ "__err": error }).to_string(),
                }
            })
            .map_err(|error| error.to_string())?;
            globals
                .set("__host_storage_keys", storage_keys)
                .map_err(|error| error.to_string())?;

            let crypto_host = host.clone();
            let crypto = Function::new(
                js.clone(),
                move |operation: String, first: String, second: String| -> String {
                    if operation == "solvePow" {
                        return host_solve_pow_json(&first, &crypto_host.abort);
                    }
                    match crypto_helper(&operation, &first, &second) {
                        Ok(value) => json!({ "v": value }).to_string(),
                        Err(error) => json!({ "__err": error }).to_string(),
                    }
                },
            )
            .map_err(|error| error.to_string())?;
            globals
                .set("__host_crypto", crypto)
                .map_err(|error| error.to_string())?;

            let http_host = host.clone();
            let http = Function::new(
                js.clone(),
                Async(move |request_json: String| {
                    let http_host = http_host.clone();
                    async move {
                        let Ok(payload) = serde_json::from_str::<Value>(&request_json) else {
                            return json!({ "__err": "The HTTP request is not valid JSON" })
                                .to_string();
                        };
                        match http_host.http_request(payload).await {
                            Ok(value) => value.to_string(),
                            Err(error) => json!({ "__err": error }).to_string(),
                        }
                    }
                }),
            )
            .map_err(|error| error.to_string())?;
            globals
                .set("__host_http", http)
                .map_err(|error| error.to_string())?;

            let sleep_host = host.clone();
            let sleep = Function::new(
                js.clone(),
                Async(move |ms: f64| {
                    let sleep_host = sleep_host.clone();
                    async move {
                        let millis = if ms.is_finite() && ms > 0.0 {
                            ms as u64
                        } else {
                            0
                        };
                        match sleep_host.sleep_ms(millis).await {
                            Ok(()) => String::new(),
                            Err(error) => error,
                        }
                    }
                }),
            )
            .map_err(|error| error.to_string())?;
            globals
                .set("__host_sleep", sleep)
                .map_err(|error| error.to_string())?;

            let notify_host = host.clone();
            let notify = Function::new(
                js.clone(),
                Async(move |request_json: String| {
                    let notify_host = notify_host.clone();
                    async move {
                        let Ok(payload) = serde_json::from_str::<Value>(&request_json) else {
                            return json!({ "__err": "The notification is not valid JSON" })
                                .to_string();
                        };
                        let title = payload["title"].as_str().unwrap_or("");
                        let body = payload["body"].as_str().unwrap_or("");
                        let data = payload.get("data").cloned().unwrap_or(Value::Null);
                        match notify_host.notify_send(title, body, data).await {
                            Ok(value) => value.to_string(),
                            Err(error) => json!({ "__err": error }).to_string(),
                        }
                    }
                }),
            )
            .map_err(|error| error.to_string())?;
            globals
                .set("__host_notify", notify)
                .map_err(|error| error.to_string())?;

            let channels_report_host = host.clone();
            let channels_report = Function::new(
                js.clone(),
                move |channel_id: String, payload_json: String| -> String {
                    match channels_report_host.channels_report_quota(&channel_id, &payload_json) {
                        Ok(value) => value.to_string(),
                        Err(error) => json!({ "__err": error }).to_string(),
                    }
                },
            )
            .map_err(|error| error.to_string())?;
            globals
                .set("__host_channels_report", channels_report)
                .map_err(|error| error.to_string())?;

            let captcha_host = host.clone();
            let captcha_solve = Function::new(
                js.clone(),
                Async(move |request_json: String| {
                    let captcha_host = captcha_host.clone();
                    async move {
                        let Ok(payload) = serde_json::from_str::<Value>(&request_json) else {
                            return json!({ "__err": "The captcha request is not valid JSON" })
                                .to_string();
                        };
                        match captcha_host.captcha_solve(payload).await {
                            Ok(value) => value.to_string(),
                            Err(error) => json!({ "__err": error }).to_string(),
                        }
                    }
                }),
            )
            .map_err(|error| error.to_string())?;
            globals
                .set("__host_captcha_solve", captcha_solve)
                .map_err(|error| error.to_string())?;

            js.eval::<(), _>(JS_BOOTSTRAP)
                .map_err(|error| format_js_error(&js, error))?;
            globals
                .set("__meta_json", meta_json.clone())
                .map_err(|error| error.to_string())?;
            globals
                .set("__action_json", action_json.clone())
                .map_err(|error| error.to_string())?;

            let promise: Promise = js
                .eval(wrapped.clone())
                .map_err(|error| format_js_error(&js, error))?;
            let resolved: String = promise
                .into_future::<String>()
                .await
                .map_err(|error| format_js_error(&js, error))?;
            Ok(resolved)
        })
        .await;

    runtime.idle().await;
    let text = outcome?;
    Ok(serde_json::from_str(&text).unwrap_or(Value::Null))
}

fn apply_script_return(outcome: &mut TaskExecutionOutcome, value: Value) {
    let Some(object) = value.as_object() else {
        if let Some(text) = value.as_str() {
            if !text.trim().is_empty() {
                outcome.message = Some(text.chars().take(MAX_MESSAGE_CHARS).collect());
            }
        }
        return;
    };
    if let Some(message) = object.get("message").and_then(Value::as_str) {
        outcome.message = Some(message.chars().take(MAX_MESSAGE_CHARS).collect());
    }
    if let Some(level) = object.get("level").and_then(Value::as_str) {
        if matches!(level, "success" | "info" | "warning" | "error") {
            outcome.level = Some(level.to_string());
        }
    }
    if let Some(qr_text) = object.get("qrText").and_then(Value::as_str) {
        let trimmed = qr_text.trim();
        if !trimmed.is_empty() && trimmed.chars().count() <= MAX_QR_TEXT_CHARS {
            outcome.qr_text = Some(trimmed.to_string());
        }
    }
    if let Some(image) = object.get("imageDataUrl").and_then(Value::as_str) {
        if is_safe_image_data_url(image) {
            outcome.image_data_url = Some(image.to_string());
        }
    }
    // `statusPatch` is the documented alias used by editor examples; accept it
    // as well as `status`. When both are present `status` wins on shared keys.
    let mut status_map = BTreeMap::new();
    for source in ["statusPatch", "status"] {
        let Some(entries) = object.get(source).and_then(Value::as_object) else {
            continue;
        };
        for (key, value) in entries {
            if status_map.len() >= MAX_STATUS_ENTRIES && !status_map.contains_key(key) {
                continue;
            }
            let text = match value {
                Value::String(text) => text.clone(),
                Value::Null => continue,
                other => other.to_string(),
            };
            status_map.insert(key.clone(), text.chars().take(200).collect());
        }
    }
    if !status_map.is_empty() {
        outcome.status_patch = Some(status_map);
    }
    if let Some(patch) = object.get("patchForm").and_then(Value::as_object) {
        let mut map = BTreeMap::new();
        for (key, value) in patch.iter().take(MAX_PATCH_FORM_ENTRIES) {
            map.insert(key.clone(), value.clone());
        }
        if !map.is_empty() {
            outcome.patch_form = Some(map);
        }
    }
}

fn is_safe_image_data_url(raw: &str) -> bool {
    if raw.len() > MAX_IMAGE_DATA_URL_BYTES {
        return false;
    }
    [
        "data:image/png;base64,",
        "data:image/jpeg;base64,",
        "data:image/webp;base64,",
        "data:image/gif;base64,",
    ]
    .iter()
    .any(|prefix| raw.starts_with(prefix))
}

/// Read a manifest task's entry script from inside its plugin package.
///
/// The path is normalized and canonicalized; the result must stay under the
/// canonical package root, be a regular file and fit the 256 KiB cap.
pub fn read_manifest_script(root: &Path, entry: &str) -> Result<String, String> {
    let entry = normalize_task_entry(entry)?;
    let canonical_root = root
        .canonicalize()
        .map_err(|error| format!("Failed to resolve the plugin directory: {error}"))?;
    let joined = canonical_root.join(&entry);
    let resolved = joined.canonicalize().map_err(|error| {
        format!(
            "Failed to resolve the task script '{}': {error}",
            joined.display()
        )
    })?;
    if !resolved.starts_with(&canonical_root) {
        return Err("The task script entry escapes the plugin package".to_string());
    }
    let metadata = std::fs::metadata(&resolved)
        .map_err(|error| format!("Failed to read '{}': {error}", resolved.display()))?;
    if !metadata.is_file() {
        return Err(format!("'{}' is not a file", resolved.display()));
    }
    if metadata.len() > MAX_SCRIPT_BYTES as u64 {
        return Err("The task script exceeds the 256 KiB limit".to_string());
    }
    std::fs::read_to_string(&resolved)
        .map_err(|error| format!("Failed to read '{}': {error}", resolved.display()))
}

fn normalize_task_entry(entry: &str) -> Result<String, String> {
    let normalized = entry.trim().replace('\\', "/");
    if normalized.is_empty() {
        return Err("The sandbox task entry is empty".to_string());
    }
    if normalized.starts_with('/') || normalized.as_bytes().get(1) == Some(&b':') {
        return Err("Absolute task script paths are not allowed".to_string());
    }
    if normalized.contains('\0') {
        return Err("The task script path contains a NUL byte".to_string());
    }
    if normalized
        .split('/')
        .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return Err("The task script must stay inside the plugin package".to_string());
    }
    Ok(normalized)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(script: &str) -> SandboxInput {
        SandboxInput {
            task_id: "task-1".to_string(),
            task_name: "Demo task".to_string(),
            plugin_id: Some("demo-plugin".to_string()),
            trigger: "schedule".to_string(),
            script_body: script.to_string(),
            ..SandboxInput::default()
        }
    }

    fn fast_timeout(mut value: SandboxInput) -> SandboxInput {
        value.timeout_secs = 5;
        value
    }

    #[tokio::test]
    async fn browser_session_is_exposed_read_only_and_defaults_to_null() {
        let mut task = fast_timeout(input(
            r#"
export async function onSchedule(ctx) {
  const session = ctx.browserSession;
  const status = {
    isNull: String(session === null),
    cookie: session && session.cookie,
    cfClearance: session && session.cfClearance,
    userAgent: session && session.userAgent,
    user: session && session.localStorage && session.localStorage.user,
    captureMode: session && session.captureMode,
    frozen: String(Object.isFrozen(session)),
    localStorageFrozen: String(session && Object.isFrozen(session.localStorage)),
  };
  let reassigned = 'blocked';
  try {
    ctx.browserSession = null;
  } catch (error) {
    reassigned = 'read-only';
  }
  status.reassigned = reassigned;
  return { message: 'ok', status };
}
"#,
        ));
        task.browser_session = Some(json!({
            "cookie": "session=abc",
            "cfClearance": "cf-value",
            "userAgent": "BrowserUA/1.0",
            "localStorage": {"user": "{\"id\":1}"},
            "captureMode": "status",
        }));
        let outcome = execute_sandbox(task).await;
        assert!(outcome.success, "{:?}", outcome.error);
        let status = outcome.status_patch.expect("status patch");
        assert_eq!(status.get("isNull").map(String::as_str), Some("false"));
        assert_eq!(status.get("cookie").map(String::as_str), Some("session=abc"));
        assert_eq!(status.get("cfClearance").map(String::as_str), Some("cf-value"));
        assert_eq!(status.get("userAgent").map(String::as_str), Some("BrowserUA/1.0"));
        assert_eq!(status.get("user").map(String::as_str), Some("{\"id\":1}"));
        assert_eq!(status.get("captureMode").map(String::as_str), Some("status"));
        assert_eq!(status.get("frozen").map(String::as_str), Some("true"));
        assert_eq!(status.get("localStorageFrozen").map(String::as_str), Some("true"));
        assert_eq!(status.get("reassigned").map(String::as_str), Some("read-only"));

        let default_outcome = execute_sandbox(fast_timeout(input(
            r#"
export async function onSchedule(ctx) {
  return { message: 'ok', status: { isNull: String(ctx.browserSession === null) } };
}
"#,
        )))
        .await;
        assert!(default_outcome.success, "{:?}", default_outcome.error);
        let default_status = default_outcome.status_patch.expect("status patch");
        assert_eq!(default_status.get("isNull").map(String::as_str), Some("true"));
    }

    #[tokio::test]
    async fn on_schedule_receives_form_and_returns_a_result() {
        let mut task = fast_timeout(input(
            r#"
export async function onSchedule(ctx) {
  ctx.log('account', ctx.form.account);
  return {
    message: 'checked in',
    level: 'success',
    status: { balance: 42, plan: 'pro' },
    qrText: 'demo-qr',
    patchForm: { account: 'alice' },
  };
}
"#,
        ));
        task.form_values
            .insert("account".to_string(), Value::String("alice".to_string()));

        let outcome = execute_sandbox(task).await;
        assert!(outcome.success, "{:?}", outcome.error);
        assert_eq!(outcome.status, "success");
        assert_eq!(outcome.message.as_deref(), Some("checked in"));
        assert_eq!(outcome.level.as_deref(), Some("success"));
        assert_eq!(
            outcome
                .status_patch
                .as_ref()
                .and_then(|patch| patch.get("balance"))
                .map(String::as_str),
            Some("42")
        );
        assert_eq!(outcome.qr_text.as_deref(), Some("demo-qr"));
        assert_eq!(
            outcome
                .patch_form
                .as_ref()
                .and_then(|patch| patch.get("account"))
                .and_then(Value::as_str),
            Some("alice")
        );
        assert!(
            outcome.output.contains("account alice"),
            "{}",
            outcome.output
        );
    }

    #[tokio::test]
    async fn status_patch_alias_is_written_to_the_outcome() {
        let outcome = execute_sandbox(fast_timeout(input(
            r#"
export async function onSchedule() {
  return { statusPatch: { rows: 7, plan: 'pro' } };
}
"#,
        )))
        .await;
        assert!(outcome.success, "{:?}", outcome.error);
        let patch = outcome.status_patch.expect("statusPatch should be applied");
        assert_eq!(patch.get("rows").map(String::as_str), Some("7"));
        assert_eq!(patch.get("plan").map(String::as_str), Some("pro"));
    }

    #[tokio::test]
    async fn on_action_receives_the_action_id() {
        let mut task = fast_timeout(input(
            r#"
export async function onAction(action, ctx) {
  return action + ':' + ctx.form.account;
}
"#,
        ));
        task.trigger = "action".to_string();
        task.action_id = Some("refresh".to_string());
        task.form_values
            .insert("account".to_string(), Value::String("alice".to_string()));

        let outcome = execute_sandbox(task).await;
        assert!(outcome.success, "{:?}", outcome.error);
        assert_eq!(outcome.message.as_deref(), Some("refresh:alice"));
    }

    #[tokio::test]
    async fn a_plain_top_level_script_still_runs() {
        let outcome = execute_sandbox(fast_timeout(input(
            r#"
console.log('top level');
await sleep(1);
"#,
        )))
        .await;
        assert!(outcome.success, "{:?}", outcome.error);
        assert!(outcome.output.contains("top level"), "{}", outcome.output);
    }

    #[tokio::test]
    async fn storage_round_trips_and_marks_the_outcome_dirty() {
        let mut task = fast_timeout(input(
            r#"
await ctx.storage.set('cookie', 'session=abc');
const value = await ctx.storage.get('cookie');
const keys = await ctx.storage.keys();
await ctx.storage.delete('gone');
return { message: value + '|' + keys.join(',') };
"#,
        ));
        task.initial_storage
            .insert("counter".to_string(), "3".to_string());

        let outcome = execute_sandbox(task).await;
        assert!(outcome.success, "{:?}", outcome.error);
        assert!(outcome.storage_dirty);
        assert_eq!(
            outcome.new_storage.get("cookie").map(String::as_str),
            Some("session=abc")
        );
        assert_eq!(
            outcome.new_storage.get("counter").map(String::as_str),
            Some("3")
        );
        assert!(outcome.message.as_deref().unwrap().contains("session=abc"));
    }

    #[tokio::test]
    async fn crypto_helpers_match_the_known_digests() {
        let outcome = execute_sandbox(fast_timeout(input(
            r#"
const md5 = ctx.crypto.md5('abc');
const sha256 = ctx.crypto.sha256('abc');
const decoded = ctx.crypto.base64Decode(ctx.crypto.base64Encode('hi'));
return { message: md5 + '|' + sha256 + '|' + decoded };
"#,
        )))
        .await;
        assert!(outcome.success, "{:?}", outcome.error);
        assert_eq!(
            outcome.message.as_deref(),
            Some(
                "900150983cd24fb0d6963f7d28e17f72|\
                 ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad|hi"
            )
        );
    }

    fn sha256_hex_of(data: &str) -> String {
        use sha2::{Digest, Sha256};
        let mut hasher = Sha256::new();
        hasher.update(data.as_bytes());
        hex::encode(hasher.finalize())
    }

    fn pow_digest_matches_difficulty(digest: &[u8], difficulty: u32) -> bool {
        let full_zero_bytes = (difficulty / 8) as usize;
        let remaining_bits = difficulty % 8;
        if digest[..full_zero_bytes].iter().any(|&byte| byte != 0) {
            return false;
        }
        if remaining_bits == 0 {
            return true;
        }
        let tail_mask = 0xffu8 << (8 - remaining_bits);
        digest[full_zero_bytes] & tail_mask == 0
    }

    fn is_lower_hex(bytes: &[u8]) -> bool {
        bytes
            .iter()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(byte))
    }

    #[test]
    fn solve_pow_challenge_handles_trivial_bits_and_validates_inputs() {
        let abort = AtomicBool::new(false);
        let options = PowSolveOptions::default();
        let output = solve_pow_challenge("abc", 0, &options, &abort).unwrap();
        assert_eq!(output.nonce, "00000000");
        assert_eq!(output.attempts, 1);
        assert_eq!(output.hash, sha256_hex_of("abc00000000"));
        let error = solve_pow_challenge("abc", 257, &options, &abort).unwrap_err();
        assert!(error.contains("0 and 256"), "{error}");
        let stopped = AtomicBool::new(true);
        let error = solve_pow_challenge("abc", 10, &options, &stopped).unwrap_err();
        assert!(error.contains("stopped"), "{error}");
        let unlimited = PowSolveOptions {
            max_attempts: Some(0),
            ..PowSolveOptions::default()
        };
        let output = solve_pow_challenge("abc", 0, &unlimited, &abort).unwrap();
        assert_eq!(output.nonce, "00000000");
        assert_eq!(output.attempts, 1);
        let error = solve_pow_challenge("abc", 10, &unlimited, &stopped).unwrap_err();
        assert_eq!(error, "The task was stopped");
        let unlimited_none = PowSolveOptions {
            max_attempts: None,
            ..PowSolveOptions::default()
        };
        let output = solve_pow_challenge("abc", 0, &unlimited_none, &abort).unwrap();
        assert_eq!(output.nonce, "00000000");
        let valid_large = PowSolveOptions {
            max_attempts: Some(200_000_000),
            ..PowSolveOptions::default()
        };
        let output = solve_pow_challenge("abc", 0, &valid_large, &abort).unwrap();
        assert_eq!(output.attempts, 1);
        let over_safe = PowSolveOptions {
            max_attempts: Some(MAX_POW_SAFE_ATTEMPTS + 1),
            ..PowSolveOptions::default()
        };
        let error = solve_pow_challenge("abc", 10, &over_safe, &abort).unwrap_err();
        assert_eq!(error, POW_MAX_ATTEMPTS_ERROR);
    }

    #[test]
    fn solve_pow_challenge_finds_a_nonce_matching_the_difficulty() {
        let abort = AtomicBool::new(false);
        let options = PowSolveOptions::default();
        let output = solve_pow_challenge("pow-prefix-", 10, &options, &abort).unwrap();
        assert_eq!(output.nonce.len(), 8, "{}", output.nonce);
        assert!(is_lower_hex(output.nonce.as_bytes()), "{}", output.nonce);
        assert_eq!(
            output.attempts,
            u64::from_str_radix(&output.nonce, 16).unwrap() + 1
        );
        assert_eq!(
            output.hash,
            sha256_hex_of(&format!("pow-prefix-{}", output.nonce))
        );
        let digest = hex::decode(&output.hash).unwrap();
        assert!(pow_digest_matches_difficulty(&digest, 10));
    }

    #[test]
    fn solve_pow_challenge_supports_decimal_hex_and_suffix_encodings() {
        let abort = AtomicBool::new(false);
        let decimal_options = PowSolveOptions {
            nonce_format: PowNonceFormat::Decimal,
            suffix: "-suffix".to_string(),
            ..PowSolveOptions::default()
        };
        let decimal = solve_pow_challenge("decimal-prefix-", 8, &decimal_options, &abort).unwrap();
        assert!(
            !decimal.nonce.is_empty() && decimal.nonce.bytes().all(|byte| byte.is_ascii_digit()),
            "{}",
            decimal.nonce
        );
        assert_eq!(decimal.attempts, decimal.nonce.parse::<u64>().unwrap() + 1);
        assert_eq!(
            decimal.hash,
            sha256_hex_of(&format!("decimal-prefix-{}-suffix", decimal.nonce))
        );
        assert!(pow_digest_matches_difficulty(
            &hex::decode(&decimal.hash).unwrap(),
            8
        ));

        let hex_options = PowSolveOptions {
            nonce_format: PowNonceFormat::Hex,
            ..PowSolveOptions::default()
        };
        let hex_solution = solve_pow_challenge("hex-prefix-", 8, &hex_options, &abort).unwrap();
        assert!(!hex_solution.nonce.is_empty());
        assert!(
            is_lower_hex(hex_solution.nonce.as_bytes()),
            "{}",
            hex_solution.nonce
        );
        assert!(
            !hex_solution.nonce.starts_with('0') || hex_solution.nonce == "0",
            "variable-length hex must not be zero-padded: {}",
            hex_solution.nonce
        );
        assert_eq!(
            hex_solution.attempts,
            u64::from_str_radix(&hex_solution.nonce, 16).unwrap() + 1
        );
        assert_eq!(
            hex_solution.hash,
            sha256_hex_of(&format!("hex-prefix-{}", hex_solution.nonce))
        );
        assert!(pow_digest_matches_difficulty(
            &hex::decode(&hex_solution.hash).unwrap(),
            8
        ));

        let hex8_options = PowSolveOptions {
            nonce_format: PowNonceFormat::Hex8,
            suffix: "!".to_string(),
            ..PowSolveOptions::default()
        };
        let hex8 = solve_pow_challenge("hex8-prefix-", 8, &hex8_options, &abort).unwrap();
        assert_eq!(hex8.nonce.len(), 8, "{}", hex8.nonce);
        assert_eq!(
            hex8.hash,
            sha256_hex_of(&format!("hex8-prefix-{}!", hex8.nonce))
        );
        assert!(pow_digest_matches_difficulty(
            &hex::decode(&hex8.hash).unwrap(),
            8
        ));
    }

    #[test]
    fn solve_pow_challenge_reports_exhausted_budget_without_finding_nonce() {
        let abort = AtomicBool::new(false);
        let options = PowSolveOptions {
            max_attempts: Some(2),
            ..PowSolveOptions::default()
        };
        let error = solve_pow_challenge("budget-prefix-", 256, &options, &abort).unwrap_err();
        assert_eq!(
            error,
            "No nonce satisfies the PoW difficulty of 256 bits within 2 attempts"
        );
    }

    #[test]
    fn host_solve_pow_json_parses_options_and_rejects_invalid_requests() {
        let abort = AtomicBool::new(false);
        let response: Value = serde_json::from_str(&host_solve_pow_json(
            r#"{"prefix":"bridge-prefix-","difficulty":8,"options":{"algorithm":"SHA-256","nonceFormat":"decimal","suffix":"-x","maxAttempts":1000000}}"#,
            &abort,
        ))
        .unwrap();
        let value = &response["v"];
        assert!(response.get("__err").is_none(), "{response}");
        let nonce = value["nonce"].as_str().unwrap();
        assert!(
            !nonce.is_empty() && nonce.bytes().all(|byte| byte.is_ascii_digit()),
            "{nonce}"
        );
        assert_eq!(
            value["hash"].as_str().unwrap(),
            sha256_hex_of(&format!("bridge-prefix-{nonce}-x"))
        );
        assert!(value["attempts"].as_u64().unwrap() >= 1);

        let defaults: Value = serde_json::from_str(&host_solve_pow_json(
            r#"{"prefix":"x","difficulty":0,"options":null}"#,
            &abort,
        ))
        .unwrap();
        assert_eq!(defaults["v"]["nonce"], "00000000");
        assert_eq!(defaults["v"]["attempts"], 1);
        assert_eq!(defaults["v"]["hash"], sha256_hex_of("x00000000"));

        let unlimited: Value = serde_json::from_str(&host_solve_pow_json(
            r#"{"prefix":"x","difficulty":0,"options":{"maxAttempts":0}}"#,
            &abort,
        ))
        .unwrap();
        assert_eq!(unlimited["v"]["nonce"], "00000000");
        assert_eq!(unlimited["v"]["attempts"], 1);
        let large_attempts: Value = serde_json::from_str(&host_solve_pow_json(
            r#"{"prefix":"x","difficulty":0,"options":{"maxAttempts":200000000}}"#,
            &abort,
        ))
        .unwrap();
        assert_eq!(large_attempts["v"]["nonce"], "00000000");
        assert_eq!(large_attempts["v"]["attempts"], 1);

        let cases = [
            (r#"{"prefix":"x","difficulty":-1}"#, "0 and 256"),
            (r#"{"prefix":"x","difficulty":10.5}"#, "0 and 256"),
            (r#"{"prefix":"x","difficulty":"10"}"#, "0 and 256"),
            (r#"{"prefix":"x","difficulty":257}"#, "0 and 256"),
            (r#"{"prefix":"x","difficulty":8,"options":{"algorithm":"scrypt"}}"#, "Unsupported PoW algorithm"),
            (r#"{"prefix":"x","difficulty":8,"options":{"nonceFormat":"base64"}}"#, "Unsupported PoW nonceFormat"),
            (r#"{"prefix":"x","difficulty":8,"options":{"maxAttempts":-1}}"#, "non-negative integer (0 for unlimited)"),
            (r#"{"prefix":"x","difficulty":8,"options":{"maxAttempts":9007199254740992}}"#, "non-negative integer (0 for unlimited)"),
            (r#"{"prefix":"x","difficulty":8,"options":{"maxAttempts":1.5}}"#, "non-negative integer (0 for unlimited)"),
            (r#"{"prefix":"x","difficulty":8,"options":{"maxAttempts":"10"}}"#, "non-negative integer (0 for unlimited)"),
            (r#"{"prefix":"x","difficulty":8,"options":{"suffix":5}}"#, "suffix"),
            (r#"{"difficulty":8}"#, "prefix"),
            (r#"{"prefix":"x","difficulty":8,"options":"hex"}"#, "options"),
            (r#"not-json"#, "JSON"),
        ];
        for (request, needle) in cases {
            let response: Value =
                serde_json::from_str(&host_solve_pow_json(request, &abort)).unwrap();
            let error = response["__err"].as_str().unwrap_or("");
            assert!(
                error.contains(needle),
                "request {request} -> {response}"
            );
        }
    }

    #[tokio::test]
    async fn crypto_solve_pow_returns_a_valid_nonce_and_attempt_count() {
        let outcome = execute_sandbox(fast_timeout(input(
            r#"
const result = ctx.crypto.solvePow('abc', 10);
return { message: result.nonce + '|' + result.attempts + '|' + result.hash };
"#,
        )))
        .await;
        assert!(outcome.success, "{:?}", outcome.error);
        let message = outcome.message.expect("solvePow result message");
        let mut parts = message.split('|');
        let nonce = parts.next().expect("nonce");
        let attempts = parts.next().expect("attempts");
        let hash = parts.next().expect("hash");
        assert_eq!(nonce.len(), 8, "{nonce}");
        assert!(is_lower_hex(nonce.as_bytes()), "{nonce}");
        let attempts: u64 = attempts.parse().expect("attempts is an integer");
        assert_eq!(attempts, u64::from_str_radix(nonce, 16).unwrap() + 1);
        assert_eq!(hash, sha256_hex_of(&format!("abc{nonce}")));
        assert!(pow_digest_matches_difficulty(
            &hex::decode(hash).unwrap(),
            10
        ));
    }

    #[tokio::test]
    async fn crypto_solve_pow_accepts_options_and_surfaces_host_errors() {
        let outcome = execute_sandbox(fast_timeout(input(
            r#"
const result = ctx.crypto.solvePow('js-options-', 8, {
  algorithm: 'sha256',
  nonceFormat: 'decimal',
  suffix: '-tail',
});
let badDifficulty = '';
try { ctx.crypto.solvePow('x', -1); } catch (error) { badDifficulty = String(error.message || error); }
let badFormat = '';
try { ctx.crypto.solvePow('x', 8, { nonceFormat: 'base64' }); } catch (error) { badFormat = String(error.message || error); }
return { message: [result.nonce, result.attempts, result.hash, badDifficulty, badFormat].join('|') };
"#,
        )))
        .await;
        assert!(outcome.success, "{:?}", outcome.error);
        let message = outcome.message.expect("solvePow options result message");
        let mut parts = message.split('|');
        let nonce = parts.next().expect("nonce");
        let attempts = parts.next().expect("attempts");
        let hash = parts.next().expect("hash");
        let bad_difficulty = parts.next().expect("badDifficulty error");
        let bad_format = parts.next().expect("badFormat error");
        assert!(
            !nonce.is_empty() && nonce.bytes().all(|byte| byte.is_ascii_digit()),
            "{nonce}"
        );
        assert_eq!(attempts.parse::<u64>().unwrap(), nonce.parse::<u64>().unwrap() + 1);
        assert_eq!(hash, sha256_hex_of(&format!("js-options-{nonce}-tail")));
        assert!(pow_digest_matches_difficulty(
            &hex::decode(hash).unwrap(),
            8
        ));
        assert!(bad_difficulty.contains("0 and 256"), "{bad_difficulty}");
        assert!(
            bad_format.contains("Unsupported PoW nonceFormat"),
            "{bad_format}"
        );
    }

    #[tokio::test]
    async fn sleep_wakes_up_when_the_task_is_stopped() {
        let abort = Arc::new(AtomicBool::new(false));
        let abort_notify = Arc::new(Notify::new());
        let stopping = abort.clone();
        let notifier = abort_notify.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            stopping.store(true, Ordering::SeqCst);
            notifier.notify_waiters();
        });

        let mut task = input("await ctx.sleep(30000); return { message: 'finished' };");
        task.timeout_secs = 30;
        task.abort = abort;
        task.abort_notify = abort_notify;

        let outcome = execute_sandbox(task).await;
        assert_eq!(outcome.status, "cancelled");
        assert!(!outcome.success);
        assert!(outcome.message.unwrap().contains("stopped"));
    }

    #[tokio::test]
    async fn an_infinite_loop_is_interrupted_by_the_timeout() {
        let mut task = input("while (true) {}");
        task.timeout_secs = 1;

        let started = Instant::now();
        let outcome = execute_sandbox(task).await;
        assert_eq!(outcome.status, "failed");
        assert!(outcome.error.unwrap().contains("timeout"));
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[tokio::test]
    async fn loopback_and_private_targets_are_blocked_even_with_a_wildcard() {
        let mut task = fast_timeout(input(
            r#"
try {
  await ctx.http.get('http://127.0.0.1:9/secret');
  return { message: 'allowed' };
} catch (error) {
  return { message: String(error.message) };
}
"#,
        ));
        task.domains = vec!["*".to_string()];

        let outcome = execute_sandbox(task).await;
        assert!(outcome.success, "{:?}", outcome.error);
        assert!(
            outcome.message.unwrap().contains("loopback or private"),
            "expected the SSRF guard to fire"
        );

        let mut task = fast_timeout(input(
            r#"
try {
  await ctx.http.get('https://evil.example.com/steal');
  return { message: 'allowed' };
} catch (error) {
  return { message: String(error.message) };
}
"#,
        ));
        task.domains = vec!["api.example.com".to_string(), "*.example.org".to_string()];

        let outcome = execute_sandbox(task).await;
        assert!(outcome.success, "{:?}", outcome.error);
        assert!(
            outcome
                .message
                .unwrap()
                .contains("not in this task's domain allow-list"),
            "expected the allow-list to fire"
        );
    }

    #[test]
    fn allow_list_wildcards_do_not_match_the_bare_domain() {
        let hosts = vec![
            "api.example.com".to_string(),
            "*.example.org".to_string(),
            "*".to_string(),
        ];
        assert!(host_matches_allow_list(&hosts, "api.example.com"));
        assert!(host_matches_allow_list(&hosts, "a.example.org"));
        assert!(!host_matches_allow_list(&hosts[..2], "example.org"));
        assert!(host_matches_allow_list(&hosts, "anything.test"));
        assert!(!host_matches_allow_list(&[], "api.example.com"));
    }

    #[tokio::test]
    async fn preview_notifications_are_logged_not_sent() {
        let mut task = fast_timeout(input(
            r#"
const result = await ctx.notify.send('Title', 'Body');
return { message: JSON.stringify(result) };
"#,
        ));
        task.declares_notify = true;
        task.notify_allowed = true;
        task.preview_mode = true;

        let outcome = execute_sandbox(task).await;
        assert!(outcome.success, "{:?}", outcome.error);
        assert!(outcome.message.unwrap().contains("\"preview\":true"));
        assert!(
            outcome.output.contains("Preview notification"),
            "{}",
            outcome.output
        );
    }

    #[tokio::test]
    async fn notifications_require_the_declared_permission() {
        let outcome = execute_sandbox(fast_timeout(input(
            r#"
try {
  await ctx.notify.send('Title', 'Body');
  return { message: 'sent' };
} catch (error) {
  return { message: String(error.message) };
}
"#,
        )))
        .await;
        assert!(outcome.success, "{:?}", outcome.error);
        assert!(outcome
            .message
            .unwrap()
            .contains("does not declare the 'tasks:notify' permission"));
    }

    #[tokio::test]
    async fn captcha_context_is_undefined_without_the_declaration() {
        let outcome = execute_sandbox(fast_timeout(input(
            "return { message: String(typeof ctx.captcha) };",
        )))
        .await;
        assert!(outcome.success, "{:?}", outcome.error);
        assert_eq!(outcome.message.as_deref(), Some("undefined"));
    }

    #[tokio::test]
    async fn captcha_solve_is_rejected_in_preview_mode_without_network() {
        let mut task = fast_timeout(input(
            r#"
try {
  await ctx.captcha.solveTurnstile({ url: 'https://example.com', sitekey: 'site' });
  return { message: 'solved' };
} catch (error) {
  return { message: String(error.message) };
}
"#,
        ));
        task.declares_captcha = true;
        task.preview_mode = true;

        let outcome = execute_sandbox(task).await;
        assert!(outcome.success, "{:?}", outcome.error);
        let message = outcome.message.unwrap();
        assert!(message.contains("preview"), "{message}");
        assert!(
            outcome.output.contains("CF auto-solve skipped in preview mode"),
            "{}",
            outcome.output
        );
    }

    #[tokio::test]
    async fn captcha_solve_requires_enabled_settings_and_a_saved_key() {
        let script = r#"
try {
  await ctx.captcha.solveCfClearance({ url: 'https://example.com' });
  return { message: 'solved' };
} catch (error) {
  return { message: String(error.message) };
}
"#;
        let mut disabled = fast_timeout(input(script));
        disabled.declares_captcha = true;
        disabled.captcha.settings = Some(TaskCaptchaSettingsRecord {
            enabled: false,
            ..TaskCaptchaSettingsRecord::default()
        });
        let outcome = execute_sandbox(disabled).await;
        assert!(outcome.success, "{:?}", outcome.error);
        let message = outcome.message.unwrap();
        assert!(message.contains("disabled"), "{message}");

        let temp = tempfile::tempdir().unwrap();
        let mut missing_service = fast_timeout(input(script));
        missing_service.declares_captcha = true;
        missing_service.captcha.client = Some(reqwest::Client::new());
        missing_service.captcha.paths = Some(PluginPaths::new(temp.path()));
        missing_service.captcha.settings = Some(TaskCaptchaSettingsRecord {
            enabled: true,
            ..TaskCaptchaSettingsRecord::default()
        });
        let outcome = execute_sandbox(missing_service).await;
        assert!(outcome.success, "{:?}", outcome.error);
        let message = outcome.message.unwrap();
        assert!(
            message.contains("No enabled CF auto-solve service"),
            "{message}"
        );

        let mut corrupt_key = fast_timeout(input(script));
        corrupt_key.declares_captcha = true;
        corrupt_key.captcha.client = Some(reqwest::Client::new());
        corrupt_key.captcha.paths = Some(PluginPaths::new(temp.path()));
        let mut service = crate::plugins::tasks::types::TaskCaptchaServiceRecord {
            id: "svc-1".to_string(),
            name: "Broken Key".to_string(),
            enabled: true,
            base_url: "https://solver.example.com".to_string(),
            api_key_enc: "enc:v1:not-base64!".to_string(),
            ..Default::default()
        };
        service.cf_clearance.enabled = true;
        service.cf_clearance.submit = captcha::custom_service_template().cf_clearance.submit;
        corrupt_key.captcha.settings = Some(TaskCaptchaSettingsRecord {
            enabled: true,
            services: vec![service],
            ..TaskCaptchaSettingsRecord::default()
        });
        let outcome = execute_sandbox(corrupt_key).await;
        assert!(outcome.success, "{:?}", outcome.error);
        let message = outcome.message.unwrap();
        assert!(message.contains("could not be decrypted"), "{message}");
    }

    #[tokio::test]
    async fn a_thrown_error_becomes_a_failed_outcome() {
        let outcome = execute_sandbox(fast_timeout(input("throw new Error('boom');"))).await;
        assert_eq!(outcome.status, "failed");
        assert!(!outcome.success);
        assert!(outcome.error.unwrap().contains("boom"));
    }

    #[test]
    fn manifest_scripts_stay_inside_the_plugin_package() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        std::fs::create_dir_all(root.join("tasks")).unwrap();
        std::fs::write(root.join("tasks/demo.js"), "return 1;").unwrap();

        assert_eq!(
            read_manifest_script(root, "tasks/demo.js").unwrap(),
            "return 1;"
        );
        assert!(read_manifest_script(root, "../evil.js").is_err());
        assert!(read_manifest_script(root, "tasks/../../evil.js").is_err());
        assert!(read_manifest_script(root, "missing.js").is_err());
        assert!(read_manifest_script(root, "/etc/passwd").is_err());
        assert!(read_manifest_script(root, "tasks/demo.txt").is_err());
    }

    #[test]
    fn script_exports_are_normalized_for_plain_evaluation() {
        let normalized = normalize_script_exports(
            "export async function onSchedule(ctx) {\n  return 1;\n}\nexport const helper = 2;\n",
        );
        assert!(normalized.contains("async function onSchedule(ctx)"));
        assert!(normalized.contains("const helper = 2"));
        assert!(!normalized.contains("export "));
    }

    /// Minimal loopback HTTP proxy that answers every request with `200 ok`
    /// without forwarding, recording each request line.
    async fn spawn_mock_http_proxy() -> (std::net::SocketAddr, Arc<Mutex<Vec<String>>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorded = requests.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let recorded = recorded.clone();
                tokio::spawn(async move {
                    let mut buffer = Vec::new();
                    let mut chunk = [0u8; 1024];
                    loop {
                        match stream.read(&mut chunk).await {
                            Ok(0) | Err(_) => return,
                            Ok(read) => {
                                buffer.extend_from_slice(&chunk[..read]);
                                if buffer.windows(4).any(|window| window == b"\r\n\r\n") {
                                    break;
                                }
                            }
                        }
                    }
                    let head = String::from_utf8_lossy(&buffer);
                    let first_line = head.lines().next().unwrap_or_default().to_string();
                    if let Ok(mut entries) = recorded.lock() {
                        entries.push(first_line);
                    }
                    let _ = stream
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                        )
                        .await;
                    let _ = stream.shutdown().await;
                });
            }
        });
        (addr, requests)
    }

    #[tokio::test]
    async fn custom_proxy_skips_local_dns_and_reaches_a_public_host() {
        let (proxy_addr, requests) = spawn_mock_http_proxy().await;
        let mut task = fast_timeout(input(
            r#"
const response = await ctx.http.get('http://nonexistent-proxy-test.example.invalid/ping');
return { message: response.status + ':' + response.body };
"#,
        ));
        task.domains = vec!["*".to_string()];
        task.proxy_mode = ProxyMode::Custom;
        task.proxy_url = format!("http://{proxy_addr}");

        let outcome = execute_sandbox(task).await;
        assert!(outcome.success, "{:?}", outcome.error);
        assert_eq!(outcome.message.as_deref(), Some("200:ok"));
        let recorded = requests.lock().unwrap().clone();
        assert!(
            recorded.iter().any(|line| {
                line.contains("nonexistent-proxy-test.example.invalid/ping")
            }),
            "{recorded:?}"
        );
    }

    #[tokio::test]
    async fn custom_proxy_still_blocks_literal_private_and_local_targets() {
        for target in [
            "http://192.168.1.10:8080/",
            "http://127.0.0.1/",
            "http://localhost/",
            "http://localhost./",
            "http://foo.localhost./",
            "http://printer.local./",
        ] {
            let script = format!(
                r#"
try {{
  await ctx.http.get('{target}');
  return {{ message: 'allowed' }};
}} catch (error) {{
  return {{ message: String(error.message) }};
}}
"#
            );
            let mut task = fast_timeout(input(&script));
            task.domains = vec!["*".to_string()];
            task.proxy_mode = ProxyMode::Custom;
            task.proxy_url = "http://127.0.0.1:9".to_string();

            let outcome = execute_sandbox(task).await;
            assert!(outcome.success, "{:?}", outcome.error);
            let message = outcome.message.unwrap();
            assert!(
                message.contains("loopback or private"),
                "{target}: {message}"
            );
        }
    }

    #[tokio::test]
    async fn direct_mode_ignores_the_proxy_and_runs_the_local_dns_precheck() {
        let (proxy_addr, requests) = spawn_mock_http_proxy().await;
        let mut task = fast_timeout(input(
            r#"
try {
  await ctx.http.get('http://nonexistent-proxy-test.example.invalid/ping');
  return { message: 'allowed' };
} catch (error) {
  return { message: String(error.message) };
}
"#,
        ));
        task.domains = vec!["*".to_string()];
        task.proxy_mode = ProxyMode::Direct;
        task.proxy_url = format!("http://{proxy_addr}");

        let outcome = execute_sandbox(task).await;
        assert!(outcome.success, "{:?}", outcome.error);
        let message = outcome.message.unwrap();
        assert!(message.contains("Could not resolve"), "{message}");
        assert!(requests.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn system_mode_ignores_a_stale_proxy_url_and_still_runs_the_local_dns_precheck() {
        let (proxy_addr, requests) = spawn_mock_http_proxy().await;
        let mut task = fast_timeout(input(
            r#"
try {
  await ctx.http.get('http://nonexistent-proxy-test.example.invalid/ping');
  return { message: 'allowed' };
} catch (error) {
  return { message: String(error.message) };
}
"#,
        ));
        task.domains = vec!["*".to_string()];
        task.proxy_mode = ProxyMode::System;
        task.proxy_url = format!("http://{proxy_addr}");

        let outcome = execute_sandbox(task).await;
        assert!(outcome.success, "{:?}", outcome.error);
        let message = outcome.message.unwrap();
        assert!(message.contains("Could not resolve"), "{message}");
        assert!(
            requests.lock().unwrap().is_empty(),
            "system mode must not consume the stale custom proxy URL"
        );
    }

    #[test]
    fn uses_explicit_proxy_only_for_custom_mode_with_a_url() {
        let make_host = |proxy_mode: ProxyMode, proxy_url: &str| SandboxHost {
            task_id: "task-1".to_string(),
            task_name: "Demo".to_string(),
            plugin_id: String::new(),
            domains: Vec::new(),
            declares_notify: false,
            declares_channels_quota_write: false,
            declares_captcha: false,
            manager: None,
            notify_allowed: false,
            proxy_mode,
            proxy_url: proxy_url.to_string(),
            timeout: Duration::from_secs(10),
            preview_mode: false,
            abort: Arc::new(AtomicBool::new(false)),
            abort_notify: Arc::new(Notify::new()),
            notify: SandboxNotifyContext::default(),
            captcha: SandboxCaptchaContext::default(),
            logs: Arc::new(Mutex::new(OutputBuffer::new())),
            storage: Arc::new(Mutex::new(StorageState::default())),
        };
        assert!(make_host(ProxyMode::Custom, "http://127.0.0.1:7890").uses_explicit_proxy());
        assert!(!make_host(ProxyMode::Custom, "   ").uses_explicit_proxy());
        assert!(!make_host(ProxyMode::System, "http://127.0.0.1:7890").uses_explicit_proxy());
        assert!(!make_host(ProxyMode::Direct, "http://127.0.0.1:7890").uses_explicit_proxy());
    }

    #[tokio::test]
    async fn custom_proxy_mode_requires_a_proxy_url() {
        let mut task = fast_timeout(input(
            "await ctx.http.get('http://example.com/');",
        ));
        task.domains = vec!["example.com".to_string()];
        task.proxy_mode = ProxyMode::Custom;

        let outcome = execute_sandbox(task).await;
        assert!(!outcome.success);
        assert!(outcome.error.unwrap().contains("requires a proxy URL"));
    }

    #[test]
    fn sandbox_proxy_urls_normalize_socks5_to_remote_dns() {
        assert_eq!(
            normalize_sandbox_proxy_url("  socks5://proxy.example:1080 "),
            "socks5h://proxy.example:1080"
        );
        assert_eq!(
            normalize_sandbox_proxy_url("SOCKS5://user:pass@proxy.example:1080"),
            "socks5h://user:pass@proxy.example:1080"
        );
        assert_eq!(
            normalize_sandbox_proxy_url("socks5h://proxy.example:1080"),
            "socks5h://proxy.example:1080"
        );
        assert_eq!(
            normalize_sandbox_proxy_url("http://192.168.1.5:7890"),
            "http://192.168.1.5:7890"
        );
        assert_eq!(
            normalize_sandbox_proxy_url("192.168.1.5:7890"),
            "http://192.168.1.5:7890"
        );
        assert_eq!(
            normalize_sandbox_proxy_url("  proxy.example:8080  "),
            "http://proxy.example:8080"
        );
        assert_eq!(normalize_sandbox_proxy_url("   "), "");
    }

    #[test]
    fn fqdn_trailing_dots_are_normalized_for_blocking_and_allow_lists() {
        for host in [
            "localhost",
            "localhost.",
            "LOCALHOST.",
            "foo.localhost.",
            "printer.local.",
            "printer.local",
            "127.0.0.1.",
            "192.168.1.10",
        ] {
            assert!(is_blocked_host(host), "{host}");
        }
        assert!(!is_blocked_host("api.example.com."));
        let allow = vec!["api.example.com".to_string()];
        assert!(host_matches_allow_list(&allow, "api.example.com."));
        assert!(host_matches_allow_list(&["api.example.com.".to_string()], "api.example.com"));
    }
}
