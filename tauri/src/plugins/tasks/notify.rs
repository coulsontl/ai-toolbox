//! Notification dispatch for scheduled tasks.
//!
//! One entry point fans out to the desktop (Tauri notification plugin) and to
//! every enabled channel in the user-managed list: WeCom, DingTalk, a generic
//! webhook, Telegram and Bark. Every HTTP request has a 10 second timeout and
//! only `http` / `https` URLs are accepted. Secrets are decrypted per send and
//! never logged.

use std::collections::HashSet;
use std::time::Duration;

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use reqwest::Client;
use serde_json::{json, Value};

use crate::plugins::bun_host::redact_secrets;
use crate::plugins::paths::PluginPaths;

use super::store::{self, now_ms};
use super::types::{
    TaskNotifyChannelKind, TaskNotifyChannelRecord, TaskNotifyMessageFormat,
    TaskNotifySendResult, TaskNotifySettingsPatch, TaskNotifySettingsRecord,
};

const NOTIFY_TIMEOUT: Duration = Duration::from_secs(10);
const ERROR_SNIPPET_CHARS: usize = 160;
const MAX_NOTIFY_TITLE_CHARS: usize = 120;
const MAX_NOTIFY_BODY_CHARS: usize = 2000;
const MAX_NOTIFY_DATA_BYTES: usize = 32 * 1024;

/// Validate and normalize a notification payload shared by every entry point.
///
/// Returns the trimmed title and body plus the JSON object used as `data`
/// (defaults to `{}` when omitted).
pub fn validate_notification_payload(
    title: &str,
    body: &str,
    data: Option<&Value>,
) -> Result<(String, String, Value), String> {
    let title = title.trim();
    let body = body.trim();
    if title.chars().count() > MAX_NOTIFY_TITLE_CHARS {
        return Err(format!(
            "Notification title must be at most {MAX_NOTIFY_TITLE_CHARS} characters"
        ));
    }
    if body.chars().count() > MAX_NOTIFY_BODY_CHARS {
        return Err(format!(
            "Notification body must be at most {MAX_NOTIFY_BODY_CHARS} characters"
        ));
    }
    if title.is_empty() && body.is_empty() {
        return Err("Notification title and body cannot both be empty".to_string());
    }
    let data = match data {
        None => json!({}),
        Some(Value::Object(map)) => {
            let value = Value::Object(map.clone());
            let size = serde_json::to_vec(&value)
                .map_err(|error| format!("Failed to serialize notification data: {error}"))?
                .len();
            if size > MAX_NOTIFY_DATA_BYTES {
                return Err(format!(
                    "Notification data must be at most {MAX_NOTIFY_DATA_BYTES} bytes"
                ));
            }
            value
        }
        Some(_) => return Err("Notification data must be a JSON object".to_string()),
    };
    Ok((title.to_string(), body.to_string(), data))
}

/// Validate a payload and dispatch it through the user's notification settings.
pub async fn send_direct_notification(
    app: Option<&crate::host::AppHandle>,
    manager: &crate::plugins::PluginManagerState,
    event_name: &str,
    title: &str,
    body: &str,
    data: &Value,
) -> Result<TaskNotifySendResult, String> {
    let settings = store::get_notify_settings_record(manager.db())?;
    let client = manager.http_client().await?;
    let results = dispatch_notification(
        app,
        &client,
        manager.paths(),
        &settings,
        event_name,
        title,
        body,
        data,
    )
    .await;
    let mut channels = Vec::new();
    let mut errors = Vec::new();
    for (channel, result) in results {
        match result {
            Ok(()) => channels.push(channel),
            Err(error) => errors.push(format!("{channel}: {error}")),
        }
    }
    Ok(TaskNotifySendResult {
        sent: !channels.is_empty(),
        channels,
        errors,
    })
}

/// Send a notification on behalf of an installed plugin page or task.
///
/// Requires the plugin to be installed, enabled and to declare `tasks:notify`.
/// When a task id is provided the task must belong to the plugin and must not
/// have notifications disabled by the user.
pub async fn send_plugin_notification(
    app: Option<&crate::host::AppHandle>,
    manager: &crate::plugins::PluginManagerState,
    plugin_id: &str,
    task_id_opt: Option<&str>,
    event_name: &str,
    title: &str,
    body: &str,
    data: Option<&Value>,
) -> Result<Value, String> {
    let (title, body, mut data) = validate_notification_payload(title, body, data)?;
    let plugin = crate::plugins::store::get_installed_plugin(manager.db(), plugin_id)?
        .ok_or_else(|| format!("Plugin '{plugin_id}' is not installed"))?;
    if !plugin.enabled {
        return Err(format!("Plugin '{plugin_id}' is disabled"));
    }
    if !plugin
        .permissions
        .iter()
        .any(|permission| permission == "tasks:notify")
    {
        return Err(format!(
            "Plugin '{}' does not declare the 'tasks:notify' permission",
            plugin.display_name
        ));
    }
    let task_id = task_id_opt.map(str::trim).filter(|id| !id.is_empty());
    if let Some(task_id) = task_id {
        let record = store::get_task_record(manager.db(), task_id)?
            .ok_or_else(|| format!("Scheduled task '{task_id}' was not found"))?;
        if record.plugin_id.as_deref() != Some(plugin_id) {
            return Err(format!(
                "Scheduled task '{task_id}' was not found for plugin '{plugin_id}'"
            ));
        }
        if !record.notify_allowed {
            return Ok(json!({
                "sent": false,
                "channels": [],
                "errors": [],
                "reason": "disabled_by_user",
            }));
        }
    }
    if let Value::Object(map) = &mut data {
        map.insert("pluginId".to_string(), json!(plugin_id));
        if let Some(task_id) = task_id {
            map.insert("taskId".to_string(), json!(task_id));
        }
    }
    let result = send_direct_notification(
        app,
        manager,
        event_name,
        &title,
        &body,
        &data,
    )
    .await?;
    serde_json::to_value(result)
        .map_err(|error| format!("Failed to serialize notification result: {error}"))
}

pub(crate) fn validate_http_url(raw: &str, label: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!("{label} is required"));
    }
    let parsed = url::Url::parse(trimmed).map_err(|_| format!("{label} is not a valid URL"))?;
    let has_host = parsed
        .host_str()
        .map(|host| !host.trim().is_empty())
        .unwrap_or(false);
    if !matches!(parsed.scheme(), "http" | "https") || !has_host {
        return Err(format!("{label} must start with http:// or https://"));
    }
    Ok(trimmed.trim_end_matches('/').to_string())
}

fn error_snippet(text: &str) -> String {
    redact_secrets(text)
        .trim()
        .chars()
        .take(ERROR_SNIPPET_CHARS)
        .collect()
}

/// Never format a reqwest error directly: its `Display` includes the request
/// URL, and the Telegram endpoint embeds the bot token in the path.
fn describe_error(error: &reqwest::Error) -> &'static str {
    if error.is_timeout() {
        "request timed out"
    } else if error.is_connect() {
        "connection failed"
    } else if error.is_request() {
        "request could not be built or sent"
    } else {
        "network error"
    }
}

fn show_desktop(app: &crate::host::AppHandle, title: &str, body: &str) -> Result<(), String> {
    crate::host::send_notification(app, title, body)
}

fn channel_kind_label(kind: TaskNotifyChannelKind) -> &'static str {
    match kind {
        TaskNotifyChannelKind::Wecom => "WeCom",
        TaskNotifyChannelKind::Dingtalk => "DingTalk",
        TaskNotifyChannelKind::Webhook => "Webhook",
        TaskNotifyChannelKind::Telegram => "Telegram",
        TaskNotifyChannelKind::Bark => "Bark",
    }
}

fn channel_kind_slug(kind: TaskNotifyChannelKind) -> &'static str {
    match kind {
        TaskNotifyChannelKind::Wecom => "wecom",
        TaskNotifyChannelKind::Dingtalk => "dingtalk",
        TaskNotifyChannelKind::Webhook => "webhook",
        TaskNotifyChannelKind::Telegram => "telegram",
        TaskNotifyChannelKind::Bark => "bark",
    }
}

fn channel_result_name(channel: &TaskNotifyChannelRecord) -> String {
    let label = channel_kind_label(channel.kind);
    let name = channel.name.trim();
    if name.is_empty() {
        label.to_string()
    } else {
        format!("{label}: {name}")
    }
}

/// Split a WeCom / DingTalk style JSON reply into its errcode and errmsg.
fn parsed_errcode(parsed: Option<&Value>) -> Option<i64> {
    parsed
        .and_then(|value| value.get("errcode"))
        .and_then(Value::as_i64)
}

fn parsed_errmsg(parsed: Option<&Value>) -> String {
    parsed
        .and_then(|value| value.get("errmsg"))
        .and_then(Value::as_str)
        .map(redact_secrets)
        .map(|message| message.trim().to_string())
        .unwrap_or_default()
}

fn plain_content(title: &str, body: &str) -> String {
    if body.trim().is_empty() {
        title.to_string()
    } else {
        format!("{title}\n{body}")
    }
}

fn is_separator_line(trimmed: &str) -> bool {
    let mut chars = trimmed.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    matches!(first, '-' | '*' | '_') && trimmed.len() >= 3 && chars.all(|ch| ch == first)
}

fn strip_heading_prefix(line: &str) -> Option<&str> {
    let hashes = line.bytes().take_while(|byte| *byte == b'#').count();
    if hashes == 0 || hashes > 6 {
        return None;
    }
    let rest = &line[hashes..];
    if rest.is_empty() {
        return Some(rest);
    }
    if rest.chars().next().is_some_and(|ch| ch.is_whitespace()) {
        Some(rest.trim_start())
    } else {
        None
    }
}

fn strip_block_markers(text: &str) -> String {
    let mut lines = Vec::new();
    for line in text.lines() {
        let trimmed_start = line.trim_start();
        let indent = &line[..line.len() - trimmed_start.len()];
        if trimmed_start.starts_with("```") || trimmed_start.starts_with("~~~") {
            continue;
        }
        if is_separator_line(trimmed_start.trim_end()) {
            continue;
        }
        let mut content = trimmed_start;
        while let Some(rest) = content.strip_prefix('>') {
            content = rest.strip_prefix(' ').unwrap_or(rest);
        }
        if let Some(rest) = strip_heading_prefix(content) {
            content = rest;
        }
        if let Some(rest) = content
            .strip_prefix("- ")
            .or_else(|| content.strip_prefix("* "))
            .or_else(|| content.strip_prefix("+ "))
        {
            lines.push(format!("{indent}• {rest}"));
        } else {
            lines.push(format!("{indent}{}", content.trim_end()));
        }
    }
    lines.join("\n")
}

fn find_font_tag_end(chars: &[char], start: usize) -> Option<usize> {
    let mut index = start + 1;
    if chars.get(index) == Some(&'/') {
        index += 1;
    }
    for expected in ['f', 'o', 'n', 't'] {
        let ch = chars.get(index)?;
        if !ch.eq_ignore_ascii_case(&expected) {
            return None;
        }
        index += 1;
    }
    match chars.get(index)? {
        '>' => Some(index),
        ch if ch.is_whitespace() || *ch == '/' => {
            let mut cursor = index + 1;
            while let Some(ch) = chars.get(cursor) {
                if *ch == '>' {
                    return Some(cursor);
                }
                if *ch == '<' || *ch == '\n' {
                    return None;
                }
                cursor += 1;
            }
            None
        }
        _ => None,
    }
}

fn strip_font_tags(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut index = 0;
    while index < chars.len() {
        if chars[index] == '<' {
            if let Some(end) = find_font_tag_end(&chars, index) {
                index = end + 1;
                continue;
            }
        }
        out.push(chars[index]);
        index += 1;
    }
    out
}

fn parse_link_target(chars: &[char], open_bracket: usize) -> Option<(String, String, usize)> {
    let mut cursor = open_bracket + 1;
    let label_start = cursor;
    while cursor < chars.len() && chars[cursor] != ']' {
        if chars[cursor] == '[' || chars[cursor] == '\n' {
            return None;
        }
        cursor += 1;
    }
    if cursor >= chars.len() {
        return None;
    }
    let label: String = chars[label_start..cursor].iter().collect();
    if chars.get(cursor + 1) != Some(&'(') {
        return None;
    }
    cursor += 2;
    let url_start = cursor;
    while cursor < chars.len() && chars[cursor] != ')' {
        if chars[cursor] == '\n' {
            return None;
        }
        cursor += 1;
    }
    if cursor >= chars.len() {
        return None;
    }
    let url: String = chars[url_start..cursor].iter().collect();
    Some((label.trim().to_string(), url.trim().to_string(), cursor + 1))
}

fn strip_links_and_images(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut index = 0;
    while index < chars.len() {
        let is_image = chars[index] == '!' && chars.get(index + 1) == Some(&'[');
        let is_link = chars[index] == '[';
        if is_image || is_link {
            let open_bracket = if is_image { index + 1 } else { index };
            if let Some((label, url, end)) = parse_link_target(&chars, open_bracket) {
                if is_image {
                    if label.is_empty() {
                        out.push_str(&url);
                    } else {
                        out.push_str(&label);
                    }
                } else if label == url {
                    out.push_str(&url);
                } else {
                    out.push_str(&format!("{label} ({url})"));
                }
                index = end;
                continue;
            }
        }
        out.push(chars[index]);
        index += 1;
    }
    out
}

fn strip_emphasis(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut in_star_emphasis = false;
    let mut last_emitted: Option<char> = None;
    let mut index = 0;
    while index < chars.len() {
        let ch = chars[index];
        if ch == '\n' {
            in_star_emphasis = false;
            out.push(ch);
            last_emitted = Some(ch);
            index += 1;
            continue;
        }
        if ch == '*' && chars.get(index + 1) == Some(&'*') {
            index += 2;
            continue;
        }
        if ch == '~' && chars.get(index + 1) == Some(&'~') {
            index += 2;
            continue;
        }
        if ch == '`' {
            index += 1;
            continue;
        }
        if ch == '*' {
            let next_is_text = chars
                .get(index + 1)
                .is_some_and(|next| !next.is_whitespace() && *next != '\n');
            let prev_is_text = last_emitted.is_some_and(|prev| !prev.is_whitespace());
            if !in_star_emphasis {
                if next_is_text {
                    in_star_emphasis = true;
                    index += 1;
                    continue;
                }
            } else if prev_is_text {
                in_star_emphasis = false;
                index += 1;
                continue;
            }
        }
        out.push(ch);
        last_emitted = Some(ch);
        index += 1;
    }
    out
}

fn collapse_blank_lines(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut newline_run = 0;
    for ch in text.trim().chars() {
        if ch == '\n' {
            newline_run += 1;
            if newline_run <= 2 {
                result.push('\n');
            }
        } else {
            newline_run = 0;
            result.push(ch);
        }
    }
    result.trim().to_string()
}

/// Remove common Markdown and WeCom formatting markers for plain-text pushes.
pub(crate) fn strip_markdown(text: &str) -> String {
    let without_blocks = strip_block_markers(text);
    let without_tags = strip_font_tags(&without_blocks);
    let with_links = strip_links_and_images(&without_tags);
    let without_emphasis = strip_emphasis(&with_links);
    collapse_blank_lines(&without_emphasis)
}

fn text_content(strip_markdown_enabled: bool, title: &str, body: &str) -> String {
    if strip_markdown_enabled {
        plain_content(&strip_markdown(title), &strip_markdown(body))
    } else {
        plain_content(title, body)
    }
}

fn build_wecom_payload(
    format: TaskNotifyMessageFormat,
    strip_markdown_enabled: bool,
    title: &str,
    body: &str,
) -> Value {
    match format {
        TaskNotifyMessageFormat::Text => json!({
            "msgtype": "text",
            "text": { "content": text_content(strip_markdown_enabled, title, body) },
        }),
        TaskNotifyMessageFormat::Markdown => json!({
            "msgtype": "markdown",
            "markdown": { "content": format!("### {title}\n{body}") },
        }),
    }
}

fn build_dingtalk_payload(
    format: TaskNotifyMessageFormat,
    strip_markdown_enabled: bool,
    title: &str,
    body: &str,
) -> Value {
    match format {
        TaskNotifyMessageFormat::Text => json!({
            "msgtype": "text",
            "text": { "content": text_content(strip_markdown_enabled, title, body) },
        }),
        TaskNotifyMessageFormat::Markdown => json!({
            "msgtype": "markdown",
            "markdown": {
                "title": title,
                "text": format!("### {title}\n{body}"),
            },
        }),
    }
}

async fn send_wecom(
    client: &Client,
    channel: &TaskNotifyChannelRecord,
    title: &str,
    body: &str,
) -> Result<(), String> {
    let url = validate_http_url(&channel.url, "WeCom webhook URL")?;
    let payload = build_wecom_payload(channel.message_format, channel.strip_markdown, title, body);
    let response = client
        .post(&url)
        .timeout(NOTIFY_TIMEOUT)
        .json(&payload)
        .send()
        .await
        .map_err(|error| format!("WeCom request failed: {}", describe_error(&error)))?;
    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    let parsed = serde_json::from_str::<Value>(&text).ok();
    if status.is_success() {
        if parsed_errcode(parsed.as_ref()) == Some(0) {
            return Ok(());
        }
        let detail = {
            let errmsg = parsed_errmsg(parsed.as_ref());
            if errmsg.is_empty() {
                error_snippet(&text)
            } else {
                errmsg
            }
        };
        if detail.is_empty() {
            Err(format!("WeCom send failed: HTTP {status}"))
        } else {
            Err(format!("WeCom send failed: {detail}"))
        }
    } else {
        let snippet = error_snippet(&text);
        if snippet.is_empty() {
            Err(format!("WeCom returned HTTP {status}"))
        } else {
            Err(format!("WeCom returned HTTP {status}: {snippet}"))
        }
    }
}

/// DingTalk robot signature: HMAC-SHA256 keyed by the secret over
/// `"{timestamp}\n{secret}"`, emitted as standard base64.
pub(crate) fn dingtalk_sign(secret: &str, timestamp: i64) -> String {
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, secret.as_bytes());
    let message = format!("{timestamp}\n{secret}");
    let tag = ring::hmac::sign(&key, message.as_bytes());
    BASE64.encode(tag.as_ref())
}

/// Append the DingTalk `timestamp` / `sign` query parameters. The signed URL is
/// never included in an error message because the signature is a credential.
pub(crate) fn signed_dingtalk_url(
    base: &str,
    secret: &str,
    timestamp: i64,
) -> Result<String, String> {
    let base = validate_http_url(base, "DingTalk webhook URL")?;
    let mut url = url::Url::parse(&base)
        .map_err(|_| "DingTalk webhook URL is not a valid URL".to_string())?;
    let sign = dingtalk_sign(secret, timestamp);
    url.query_pairs_mut()
        .append_pair("timestamp", &timestamp.to_string())
        .append_pair("sign", &sign);
    Ok(url.to_string())
}

async fn send_dingtalk(
    client: &Client,
    paths: &PluginPaths,
    channel: &TaskNotifyChannelRecord,
    title: &str,
    body: &str,
) -> Result<(), String> {
    let mut url = validate_http_url(&channel.url, "DingTalk webhook URL")?;
    if !channel.secret_enc.trim().is_empty() {
        let secret = store::decrypt_notify_secret(paths, &channel.secret_enc, "DingTalk secret")?;
        url = signed_dingtalk_url(&url, &secret, now_ms())?;
    }
    let payload =
        build_dingtalk_payload(channel.message_format, channel.strip_markdown, title, body);
    let response = client
        .post(&url)
        .timeout(NOTIFY_TIMEOUT)
        .json(&payload)
        .send()
        .await
        .map_err(|error| format!("DingTalk request failed: {}", describe_error(&error)))?;
    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    let parsed = serde_json::from_str::<Value>(&text).ok();
    if status.is_success() {
        if parsed_errcode(parsed.as_ref()) == Some(0) {
            return Ok(());
        }
        let detail = {
            let errmsg = parsed_errmsg(parsed.as_ref());
            if errmsg.is_empty() {
                error_snippet(&text)
            } else {
                errmsg
            }
        };
        if detail.is_empty() {
            Err(format!("DingTalk send failed: HTTP {status}"))
        } else {
            Err(format!("DingTalk send failed: {detail}"))
        }
    } else {
        let snippet = error_snippet(&text);
        if snippet.is_empty() {
            Err(format!("DingTalk returned HTTP {status}"))
        } else {
            Err(format!("DingTalk returned HTTP {status}: {snippet}"))
        }
    }
}

async fn send_webhook(
    client: &Client,
    paths: &PluginPaths,
    channel: &TaskNotifyChannelRecord,
    event: &str,
    title: &str,
    body: &str,
    data: &Value,
) -> Result<(), String> {
    let url = validate_http_url(&channel.url, "Webhook URL")?;
    let headers = store::decrypt_notify_headers(paths, &channel.headers_enc)?;
    let payload = json!({
        "title": title,
        "body": body,
        "event": event,
        "timestamp": now_ms(),
        "source": "AI Toolbox",
        "data": data,
    });
    let mut request = client
        .post(&url)
        .timeout(NOTIFY_TIMEOUT)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .json(&payload);
    for (name, value) in headers {
        request = request.header(name, value);
    }
    let response = request
        .send()
        .await
        .map_err(|error| format!("Webhook request failed: {}", describe_error(&error)))?;
    let status = response.status();
    if status.is_success() {
        return Ok(());
    }
    let snippet = error_snippet(&response.text().await.unwrap_or_default());
    if snippet.is_empty() {
        Err(format!("Webhook returned HTTP {status}"))
    } else {
        Err(format!("Webhook returned HTTP {status}: {snippet}"))
    }
}

async fn send_telegram(
    client: &Client,
    paths: &PluginPaths,
    channel: &TaskNotifyChannelRecord,
    title: &str,
    body: &str,
) -> Result<(), String> {
    let token = store::decrypt_notify_secret(paths, &channel.bot_token_enc, "Telegram bot token")?;
    let chat_id = channel.chat_id.trim();
    if chat_id.is_empty() {
        return Err("Telegram chat id is required".to_string());
    }
    let base = validate_http_url(&channel.api_base, "Telegram API base")?;
    let endpoint = format!("{base}/bot{token}/sendMessage");
    let payload = json!({
        "chat_id": chat_id,
        "text": format!("【{title}】\n{body}"),
        "disable_web_page_preview": true,
    });
    let response = client
        .post(&endpoint)
        .timeout(NOTIFY_TIMEOUT)
        .json(&payload)
        .send()
        .await
        .map_err(|error| format!("Telegram request failed: {}", describe_error(&error)))?;
    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    let parsed = serde_json::from_str::<Value>(&text).ok();
    let failed = !status.is_success()
        || parsed
            .as_ref()
            .and_then(|value| value.get("ok"))
            .and_then(Value::as_bool)
            == Some(false);
    if !failed {
        return Ok(());
    }
    let description = parsed
        .as_ref()
        .and_then(|value| value.get("description"))
        .and_then(Value::as_str)
        .map(redact_secrets)
        .unwrap_or_else(|| error_snippet(&text));
    if description.is_empty() {
        Err(format!("Telegram returned HTTP {status}"))
    } else {
        Err(format!("Telegram send failed: {description}"))
    }
}

async fn send_bark(
    client: &Client,
    paths: &PluginPaths,
    channel: &TaskNotifyChannelRecord,
    title: &str,
    body: &str,
) -> Result<(), String> {
    let device_key =
        store::decrypt_notify_secret(paths, &channel.device_key_enc, "Bark device key")?;
    let base = validate_http_url(&channel.server_url, "Bark server URL")?;
    let endpoint = format!("{base}/push");
    let mut payload = json!({
        "device_key": device_key,
        "title": title,
        "body": body,
    });
    let group = channel.group.trim();
    if !group.is_empty() {
        payload["group"] = Value::String(group.to_string());
    }
    let sound = channel.sound.trim();
    if !sound.is_empty() {
        payload["sound"] = Value::String(sound.to_string());
    }
    let response = client
        .post(&endpoint)
        .timeout(NOTIFY_TIMEOUT)
        .json(&payload)
        .send()
        .await
        .map_err(|error| format!("Bark request failed: {}", describe_error(&error)))?;
    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    let parsed = serde_json::from_str::<Value>(&text).ok();
    let code_failed = parsed
        .as_ref()
        .and_then(|value| value.get("code"))
        .and_then(Value::as_i64)
        .is_some_and(|code| code != 200);
    if status.is_success() && !code_failed {
        return Ok(());
    }
    let message = parsed
        .as_ref()
        .and_then(|value| value.get("message"))
        .and_then(Value::as_str)
        .map(redact_secrets)
        .unwrap_or_else(|| error_snippet(&text));
    if message.is_empty() {
        Err(format!("Bark returned HTTP {status}"))
    } else {
        Err(format!("Bark send failed: {message}"))
    }
}

async fn send_channel(
    client: &Client,
    paths: &PluginPaths,
    channel: &TaskNotifyChannelRecord,
    event: &str,
    title: &str,
    body: &str,
    data: &Value,
) -> Result<(), String> {
    match channel.kind {
        TaskNotifyChannelKind::Wecom => send_wecom(client, channel, title, body).await,
        TaskNotifyChannelKind::Dingtalk => send_dingtalk(client, paths, channel, title, body).await,
        TaskNotifyChannelKind::Webhook => {
            send_webhook(client, paths, channel, event, title, body, data).await
        }
        TaskNotifyChannelKind::Telegram => send_telegram(client, paths, channel, title, body).await,
        TaskNotifyChannelKind::Bark => send_bark(client, paths, channel, title, body).await,
    }
}

/// Dispatch one event to every enabled channel.
///
/// A missing `AppHandle` (for example a headless run) skips the desktop
/// channel without failing. Each channel reports independently so one broken
/// integration cannot suppress the others.
pub async fn dispatch_notification(
    app: Option<&crate::host::AppHandle>,
    client: &Client,
    paths: &PluginPaths,
    settings: &TaskNotifySettingsRecord,
    event: &str,
    title: &str,
    body: &str,
    data: &Value,
) -> Vec<(String, Result<(), String>)> {
    dispatch_notification_to_targets(
        app, client, paths, settings, None, event, title, body, data,
    )
    .await
}

/// Dispatch one event to enabled channels, optionally restricted to target
/// channel ids.
///
/// `target_channel_ids == None`, an empty slice, or a list with only blank
/// entries fans out to every enabled channel (desktop included). A non-empty
/// list is normalized (trim, drop blanks, dedupe) and restricts delivery:
/// `"desktop"` selects the desktop channel when enabled, and only enabled
/// channels whose id matches are contacted. Disabled channels are never sent
/// to, even when listed, and unknown ids are ignored without error.
pub async fn dispatch_notification_to_targets(
    app: Option<&crate::host::AppHandle>,
    client: &Client,
    paths: &PluginPaths,
    settings: &TaskNotifySettingsRecord,
    target_channel_ids: Option<&[String]>,
    event: &str,
    title: &str,
    body: &str,
    data: &Value,
) -> Vec<(String, Result<(), String>)> {
    let target_set: Option<HashSet<String>> = target_channel_ids.and_then(|ids| {
        let normalized: HashSet<String> = ids
            .iter()
            .map(|id| id.trim())
            .filter(|id| !id.is_empty())
            .map(str::to_string)
            .collect();
        if normalized.is_empty() {
            None
        } else {
            Some(normalized)
        }
    });
    let mut results = Vec::new();
    if settings.desktop.enabled
        && target_set
            .as_ref()
            .map_or(true, |targets| targets.contains("desktop"))
    {
        let result = match app {
            Some(app) => show_desktop(app, title, body),
            None => Ok(()),
        };
        results.push(("desktop".to_string(), result));
    }
    for channel in store::effective_channels(settings) {
        if !channel.enabled {
            continue;
        }
        if let Some(targets) = &target_set {
            if !targets.contains(channel.id.trim()) {
                continue;
            }
        }
        let name = channel_result_name(&channel);
        let result = send_channel(client, paths, &channel, event, title, body, data).await;
        results.push((name, result));
    }
    results
}

/// Send a test notification through one channel.
///
/// `draft_patch` lets the settings form test unsaved values. A channel is
/// selected by `channel_id`; only that channel is contacted so a test never
/// fans out to unrelated integrations.
pub async fn test_channel(
    app: Option<&crate::host::AppHandle>,
    client: &Client,
    paths: &PluginPaths,
    stored: &TaskNotifySettingsRecord,
    channel: &str,
    channel_id: Option<&str>,
    draft_patch: &TaskNotifySettingsPatch,
) -> Result<String, String> {
    let channel = channel.trim().to_ascii_lowercase();
    if !matches!(
        channel.as_str(),
        "desktop" | "wecom" | "dingtalk" | "webhook" | "telegram" | "bark"
    ) {
        return Err(format!("Unknown notification channel: {channel}"));
    }

    let mut settings = stored.clone();
    store::apply_notify_patch(paths, &mut settings, draft_patch)?;
    settings.channels = store::effective_channels(&settings);
    settings.webhook = Default::default();
    settings.telegram = Default::default();
    settings.bark = Default::default();

    let title = "AI Toolbox task notification test";
    let body = "This is a test notification from AI Toolbox scheduled tasks.";
    let data = json!({ "test": true, "channel": channel.clone() });

    if channel == "desktop" {
        settings.desktop.enabled = true;
        for candidate in &mut settings.channels {
            candidate.enabled = false;
        }
        let results =
            dispatch_notification(app, client, paths, &settings, "test", title, body, &data).await;
        if let Some((name, result)) = results.into_iter().find(|(name, _)| name == "desktop") {
            return result.map(|_| name);
        }
        return Err("Notification channel 'desktop' is not available".to_string());
    }

    let channel_id = channel_id
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| format!("A channel id is required to test the {channel} channel"))?;
    let mut target = settings
        .channels
        .iter()
        .find(|candidate| candidate.id == channel_id)
        .cloned()
        .ok_or_else(|| format!("Notification channel '{channel_id}' was not found"))?;
    if channel_kind_slug(target.kind) != channel {
        return Err(format!(
            "Notification channel '{channel_id}' is not a {channel} channel"
        ));
    }
    target.enabled = true;
    send_channel(client, paths, &target, "test", title, body, &data).await?;
    Ok(channel)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::plugins::tasks::types::{TaskNotifyChannelPatch, TaskNotifyDesktopSettings};

    #[test]
    fn urls_must_be_http_or_https_with_a_host() {
        assert_eq!(
            validate_http_url(" https://example.com/hook/ ", "Webhook URL").unwrap(),
            "https://example.com/hook"
        );
        assert!(validate_http_url("", "Webhook URL").is_err());
        assert!(validate_http_url("file:///etc/passwd", "Webhook URL").is_err());
        assert!(validate_http_url("ftp://example.com", "Webhook URL").is_err());
        // A scheme without an authority has no host.
        assert!(validate_http_url("https://", "Webhook URL").is_err());
    }

    #[test]
    fn dingtalk_signature_is_base64_and_the_url_is_percent_encoded() {
        let secret = "SEC0123456789abcdef";
        let timestamp = 1_700_000_000_000_i64;
        let sign = dingtalk_sign(secret, timestamp);
        assert_eq!(sign.len(), 44);
        assert_eq!(sign, dingtalk_sign(secret, timestamp));
        assert!(sign.ends_with('='));

        let url = signed_dingtalk_url(
            "https://oapi.dingtalk.com/robot/send?access_token=abc",
            secret,
            timestamp,
        )
        .unwrap();
        assert!(url.contains("timestamp=1700000000000"), "{url}");
        assert!(url.contains("sign="), "{url}");
        assert!(url.contains("%3D"), "{url}");
        assert!(!url.contains("sign=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="));
    }

    #[test]
    fn signed_dingtalk_url_rejects_non_http_bases() {
        assert!(signed_dingtalk_url("file:///etc/passwd", "secret", 1).is_err());
        assert!(signed_dingtalk_url("", "secret", 1).is_err());
    }

    #[test]
    fn wecom_payload_supports_markdown_and_text_formats() {
        let markdown =
            build_wecom_payload(TaskNotifyMessageFormat::Markdown, true, "Title", "Body");
        assert_eq!(
            markdown,
            json!({
                "msgtype": "markdown",
                "markdown": { "content": "### Title\nBody" },
            })
        );

        let text = build_wecom_payload(TaskNotifyMessageFormat::Text, true, "Title", "Body");
        assert_eq!(
            text,
            json!({
                "msgtype": "text",
                "text": { "content": "Title\nBody" },
            })
        );

        let empty_body = build_wecom_payload(TaskNotifyMessageFormat::Text, true, "Title", "   ");
        assert_eq!(
            empty_body,
            json!({
                "msgtype": "text",
                "text": { "content": "Title" },
            })
        );
    }

    #[test]
    fn dingtalk_payload_supports_markdown_and_text_formats() {
        let markdown =
            build_dingtalk_payload(TaskNotifyMessageFormat::Markdown, true, "Title", "Body");
        assert_eq!(
            markdown,
            json!({
                "msgtype": "markdown",
                "markdown": { "title": "Title", "text": "### Title\nBody" },
            })
        );

        let text = build_dingtalk_payload(TaskNotifyMessageFormat::Text, true, "Title", "Body");
        assert_eq!(
            text,
            json!({
                "msgtype": "text",
                "text": { "content": "Title\nBody" },
            })
        );

        let empty_body = build_dingtalk_payload(TaskNotifyMessageFormat::Text, true, "Title", "\n");
        assert_eq!(
            empty_body,
            json!({
                "msgtype": "text",
                "text": { "content": "Title" },
            })
        );
    }

    #[test]
    fn strip_markdown_removes_formatting_and_keeps_text() {
        let input = concat!(
            "# Heading\n",
            "\n",
            "> quoted **bold**\n",
            "\n",
            "- item one\n",
            "* item two\n",
            "+ item three\n",
            "\n",
            "---\n",
            "\n",
            "<font color=\"info\">green</font> text\n",
            "\n",
            "![logo](https://example.com/logo.png) ![ ](https://example.com/empty.png) ",
            "[docs](https://example.com/docs) [https://example.com/same](https://example.com/same)\n",
            "\n",
            "Use `snake_case` and snake_case and ~~old~~ and *italic*.\n",
            "\n",
            "```js\n",
            "const a = 1;\n",
            "```\n",
            "\n",
            "\n",
            "\n",
            "end",
        );
        let stripped = strip_markdown(input);
        assert!(stripped.contains("Heading"), "{stripped}");
        assert!(!stripped.contains('#'), "{stripped}");
        assert!(stripped.contains("quoted bold"), "{stripped}");
        assert!(!stripped.contains('>'), "{stripped}");
        assert!(stripped.contains("• item one"), "{stripped}");
        assert!(stripped.contains("• item two"), "{stripped}");
        assert!(stripped.contains("• item three"), "{stripped}");
        assert!(!stripped.contains("---"), "{stripped}");
        assert!(stripped.contains("green text"), "{stripped}");
        assert!(!stripped.contains("<font"), "{stripped}");
        assert!(stripped.contains("logo"), "{stripped}");
        assert!(!stripped.contains("![logo]"), "{stripped}");
        assert!(
            stripped.contains("https://example.com/empty.png"),
            "{stripped}"
        );
        assert!(
            stripped.contains("docs (https://example.com/docs)"),
            "{stripped}"
        );
        assert!(stripped.contains("https://example.com/same"), "{stripped}");
        assert!(
            !stripped.contains("[https://example.com/same]"),
            "{stripped}"
        );
        assert!(
            stripped.contains("Use snake_case and snake_case and old and italic."),
            "{stripped}"
        );
        assert!(!stripped.contains('`'), "{stripped}");
        assert!(!stripped.contains('~'), "{stripped}");
        assert!(!stripped.contains('*'), "{stripped}");
        assert!(stripped.contains("const a = 1;"), "{stripped}");
        assert!(!stripped.contains("```"), "{stripped}");
        assert!(!stripped.contains("\n\n\n"), "{stripped}");
        assert!(stripped.ends_with("end"), "{stripped}");
    }

    #[test]
    fn strip_markdown_keeps_image_url_when_alt_is_empty() {
        let stripped = strip_markdown("![](https://example.com/a.png)");
        assert_eq!(stripped, "https://example.com/a.png");
        let stripped = strip_markdown("[same](https://example.com/x)");
        assert_eq!(stripped, "same (https://example.com/x)");
        let stripped = strip_markdown("[https://example.com/x](https://example.com/x)");
        assert_eq!(stripped, "https://example.com/x");
    }

    #[test]
    fn text_payloads_honor_strip_markdown() {
        let stripped = build_wecom_payload(
            TaskNotifyMessageFormat::Text,
            true,
            "**Title**",
            "**Bold** body",
        );
        assert_eq!(stripped["text"]["content"], "Title\nBold body");

        let raw = build_wecom_payload(
            TaskNotifyMessageFormat::Text,
            false,
            "**Title**",
            "**Bold** body",
        );
        assert_eq!(raw["text"]["content"], "**Title**\n**Bold** body");

        let stripped =
            build_dingtalk_payload(TaskNotifyMessageFormat::Text, true, "Title", "- item");
        assert_eq!(stripped["text"]["content"], "Title\n• item");

        let raw = build_dingtalk_payload(TaskNotifyMessageFormat::Text, false, "Title", "- item");
        assert_eq!(raw["text"]["content"], "Title\n- item");

        // Markdown payloads never strip markers.
        let markdown =
            build_wecom_payload(TaskNotifyMessageFormat::Markdown, true, "**Title**", "Body");
        assert_eq!(markdown["markdown"]["content"], "### **Title**\nBody");
    }

    /// Serve exactly one HTTP request and reply with `body`, so tests never
    /// touch the network. The listener port is chosen by the OS.
    async fn serve_once(status_line: &'static str, body: &'static str) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind test server");
        let address = listener.local_addr().expect("test server address");
        tokio::spawn(async move {
            let Ok(Ok((mut socket, _))) =
                tokio::time::timeout(Duration::from_secs(5), listener.accept()).await
            else {
                return;
            };
            let mut buffer = [0u8; 8192];
            let _ = tokio::time::timeout(Duration::from_secs(5), socket.read(&mut buffer)).await;
            let response = format!(
                "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        });
        format!("http://{address}/hook")
    }

    #[tokio::test]
    async fn disabled_channels_produce_no_results() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        let settings = TaskNotifySettingsRecord {
            desktop: TaskNotifyDesktopSettings { enabled: false },
            ..Default::default()
        };
        let results = dispatch_notification(
            None,
            &Client::new(),
            &paths,
            &settings,
            "test",
            "title",
            "body",
            &json!({}),
        )
        .await;
        assert!(results.is_empty());
    }

    #[tokio::test]
    async fn desktop_tests_are_skipped_without_an_app_handle() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        let label = test_channel(
            None,
            &Client::new(),
            &paths,
            &TaskNotifySettingsRecord::default(),
            " desktop ",
            None,
            &TaskNotifySettingsPatch::default(),
        )
        .await
        .expect("desktop test");
        assert_eq!(label, "desktop");
    }

    #[tokio::test]
    async fn unknown_channels_are_rejected_before_any_send() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        let error = test_channel(
            None,
            &Client::new(),
            &paths,
            &TaskNotifySettingsRecord::default(),
            "carrier-pigeon",
            None,
            &TaskNotifySettingsPatch::default(),
        )
        .await
        .unwrap_err();
        assert!(error.contains("Unknown notification channel"), "{error}");
    }

    #[tokio::test]
    async fn testing_a_channel_without_an_id_is_rejected() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        let error = test_channel(
            None,
            &Client::new(),
            &paths,
            &TaskNotifySettingsRecord::default(),
            "webhook",
            None,
            &TaskNotifySettingsPatch::default(),
        )
        .await
        .unwrap_err();
        assert!(error.contains("channel id"), "{error}");
    }

    #[tokio::test]
    async fn enabling_a_channel_without_credentials_fails_validation() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        let patch = TaskNotifySettingsPatch {
            channels: Some(vec![TaskNotifyChannelPatch {
                id: Some("draft-tg".to_string()),
                kind: TaskNotifyChannelKind::Telegram,
                enabled: Some(true),
                chat_id: Some("42".to_string()),
                ..Default::default()
            }]),
            ..Default::default()
        };
        let error = test_channel(
            None,
            &Client::new(),
            &paths,
            &TaskNotifySettingsRecord::default(),
            "telegram",
            Some("draft-tg"),
            &patch,
        )
        .await
        .unwrap_err();
        assert!(error.contains("bot token"), "{error}");
    }

    #[tokio::test]
    async fn test_channel_sends_to_the_draft_entry_by_id() {
        let url = serve_once("200 OK", r#"{"errcode":0,"errmsg":"ok"}"#).await;
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        let patch = TaskNotifySettingsPatch {
            channels: Some(vec![TaskNotifyChannelPatch {
                id: Some("draft-x".to_string()),
                kind: TaskNotifyChannelKind::Wecom,
                name: Some("Draft".to_string()),
                enabled: Some(false),
                url: Some(url),
                ..Default::default()
            }]),
            ..Default::default()
        };
        let label = test_channel(
            None,
            &Client::new(),
            &paths,
            &TaskNotifySettingsRecord::default(),
            "WeCom",
            Some("draft-x"),
            &patch,
        )
        .await
        .expect("draft channel test");
        assert_eq!(label, "wecom");
    }

    #[tokio::test]
    async fn wecom_errcode_failures_surface_the_errmsg() {
        let url = serve_once(
            "200 OK",
            r#"{"errcode":40001,"errmsg":"invalid credential"}"#,
        )
        .await;
        let channel = TaskNotifyChannelRecord {
            id: "wecom-1".to_string(),
            kind: TaskNotifyChannelKind::Wecom,
            url,
            ..Default::default()
        };
        let error = send_wecom(&Client::new(), &channel, "title", "body")
            .await
            .unwrap_err();
        assert!(error.contains("WeCom send failed"), "{error}");
        assert!(error.contains("invalid credential"), "{error}");
    }

    #[tokio::test]
    async fn dingtalk_errcode_failures_surface_the_errmsg() {
        let url = serve_once("200 OK", r#"{"errcode":310000,"errmsg":"sign not match"}"#).await;
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        let channel = TaskNotifyChannelRecord {
            id: "ding-1".to_string(),
            kind: TaskNotifyChannelKind::Dingtalk,
            url,
            ..Default::default()
        };
        let error = send_dingtalk(&Client::new(), &paths, &channel, "title", "body")
            .await
            .unwrap_err();
        assert!(error.contains("DingTalk send failed"), "{error}");
        assert!(error.contains("sign not match"), "{error}");
    }

    #[tokio::test]
    async fn dispatch_sends_to_every_enabled_channel() {
        let wecom_url = serve_once("200 OK", r#"{"errcode":0,"errmsg":"ok"}"#).await;
        let dingtalk_url = serve_once("200 OK", r#"{"errcode":0,"errmsg":"ok"}"#).await;
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        let settings = TaskNotifySettingsRecord {
            desktop: TaskNotifyDesktopSettings { enabled: false },
            channels: vec![
                TaskNotifyChannelRecord {
                    id: "ch-a".to_string(),
                    kind: TaskNotifyChannelKind::Wecom,
                    name: "Ops".to_string(),
                    enabled: true,
                    url: wecom_url,
                    ..Default::default()
                },
                TaskNotifyChannelRecord {
                    id: "ch-b".to_string(),
                    kind: TaskNotifyChannelKind::Dingtalk,
                    name: "Alerts".to_string(),
                    enabled: true,
                    url: dingtalk_url,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let results = dispatch_notification(
            None,
            &Client::new(),
            &paths,
            &settings,
            "test",
            "title",
            "body",
            &json!({}),
        )
        .await;
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].0, "WeCom: Ops");
        assert!(results[0].1.is_ok(), "{:?}", results[0].1);
        assert_eq!(results[1].0, "DingTalk: Alerts");
        assert!(results[1].1.is_ok(), "{:?}", results[1].1);
    }

    #[tokio::test]
    async fn dispatch_without_targets_fans_out_to_all_enabled_channels() {
        let wecom_url = serve_once("200 OK", r#"{"errcode":0,"errmsg":"ok"}"#).await;
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        let settings = TaskNotifySettingsRecord {
            desktop: TaskNotifyDesktopSettings { enabled: true },
            channels: vec![
                TaskNotifyChannelRecord {
                    id: "ch-a".to_string(),
                    kind: TaskNotifyChannelKind::Wecom,
                    name: "Ops".to_string(),
                    enabled: true,
                    url: wecom_url,
                    ..Default::default()
                },
                TaskNotifyChannelRecord {
                    id: "ch-off".to_string(),
                    kind: TaskNotifyChannelKind::Wecom,
                    name: "Off".to_string(),
                    enabled: false,
                    url: "http://127.0.0.1:9/unused".to_string(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let results = dispatch_notification(
            None,
            &Client::new(),
            &paths,
            &settings,
            "test",
            "title",
            "body",
            &json!({}),
        )
        .await;
        let names: Vec<&str> = results.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(names, vec!["desktop", "WeCom: Ops"]);
        assert!(results[0].1.is_ok(), "{:?}", results[0].1);
        assert!(results[1].1.is_ok(), "{:?}", results[1].1);
    }

    #[tokio::test]
    async fn dispatch_with_empty_or_blank_targets_matches_untargeted_fan_out() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        let target_cases: [Option<Vec<String>>; 2] = [
            Some(Vec::new()),
            Some(vec!["   ".to_string(), String::new()]),
        ];
        for targets in target_cases {
            let wecom_url = serve_once("200 OK", r#"{"errcode":0,"errmsg":"ok"}"#).await;
            let settings = TaskNotifySettingsRecord {
                desktop: TaskNotifyDesktopSettings { enabled: true },
                channels: vec![TaskNotifyChannelRecord {
                    id: "ch-a".to_string(),
                    kind: TaskNotifyChannelKind::Wecom,
                    name: "Ops".to_string(),
                    enabled: true,
                    url: wecom_url,
                    ..Default::default()
                }],
                ..Default::default()
            };
            let results = dispatch_notification_to_targets(
                None,
                &Client::new(),
                &paths,
                &settings,
                targets.as_deref(),
                "test",
                "title",
                "body",
                &json!({}),
            )
            .await;
            let names: Vec<&str> = results.iter().map(|(name, _)| name.as_str()).collect();
            assert_eq!(names, vec!["desktop", "WeCom: Ops"]);
            assert!(results.iter().all(|(_, result)| result.is_ok()), "{results:?}");
        }
    }

    #[tokio::test]
    async fn targeted_dispatch_sends_only_to_selected_enabled_channels_and_desktop() {
        let wecom_url = serve_once("200 OK", r#"{"errcode":0,"errmsg":"ok"}"#).await;
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        let settings = TaskNotifySettingsRecord {
            desktop: TaskNotifyDesktopSettings { enabled: true },
            channels: vec![
                TaskNotifyChannelRecord {
                    id: "ch-a".to_string(),
                    kind: TaskNotifyChannelKind::Wecom,
                    name: "Ops".to_string(),
                    enabled: true,
                    url: wecom_url,
                    ..Default::default()
                },
                TaskNotifyChannelRecord {
                    id: "ch-b".to_string(),
                    kind: TaskNotifyChannelKind::Dingtalk,
                    name: "Alerts".to_string(),
                    enabled: true,
                    url: "http://127.0.0.1:9/never".to_string(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let targets = vec![" desktop ".to_string(), " ch-a ".to_string(), "ch-a".to_string()];
        let results = dispatch_notification_to_targets(
            None,
            &Client::new(),
            &paths,
            &settings,
            Some(&targets),
            "test",
            "title",
            "body",
            &json!({}),
        )
        .await;
        let names: Vec<&str> = results.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(names, vec!["desktop", "WeCom: Ops"]);
        assert!(results.iter().all(|(_, result)| result.is_ok()), "{results:?}");
    }

    #[tokio::test]
    async fn targeted_dispatch_skips_disabled_channels_and_ignores_unknown_ids() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        let settings = TaskNotifySettingsRecord {
            desktop: TaskNotifyDesktopSettings { enabled: false },
            channels: vec![
                TaskNotifyChannelRecord {
                    id: "ch-disabled".to_string(),
                    kind: TaskNotifyChannelKind::Wecom,
                    name: "Disabled".to_string(),
                    enabled: false,
                    url: "http://127.0.0.1:9/never".to_string(),
                    ..Default::default()
                },
                TaskNotifyChannelRecord {
                    id: "ch-enabled".to_string(),
                    kind: TaskNotifyChannelKind::Wecom,
                    name: "Enabled".to_string(),
                    enabled: true,
                    url: "http://127.0.0.1:9/never".to_string(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let targets = vec![
            "ch-disabled".to_string(),
            "desktop".to_string(),
            "missing-channel".to_string(),
        ];
        let results = dispatch_notification_to_targets(
            None,
            &Client::new(),
            &paths,
            &settings,
            Some(&targets),
            "test",
            "title",
            "body",
            &json!({}),
        )
        .await;
        assert!(results.is_empty(), "{results:?}");
    }

    #[tokio::test]
    async fn webhook_channels_apply_encrypted_headers() {
        let url = serve_once("200 OK", "{}").await;
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        let headers_enc = crate::plugins::tasks::crypto::seal_json(
            &paths,
            &BTreeMap::from([("Authorization".to_string(), "Bearer demo".to_string())]),
        )
        .unwrap();
        let channel = TaskNotifyChannelRecord {
            id: "hook-1".to_string(),
            kind: TaskNotifyChannelKind::Webhook,
            url,
            headers_enc,
            ..Default::default()
        };
        send_webhook(
            &Client::new(),
            &paths,
            &channel,
            "test",
            "title",
            "body",
            &json!({}),
        )
        .await
        .expect("webhook send");
    }

    #[test]
    fn notification_payload_validation_trims_defaults_and_bounds_fields() {
        let (title, body, data) =
            validate_notification_payload("  Hello  ", "  Body  ", None).unwrap();
        assert_eq!(title, "Hello");
        assert_eq!(body, "Body");
        assert_eq!(data, json!({}));

        let (_, _, data) =
            validate_notification_payload("t", "b", Some(&json!({ "k": 1 }))).unwrap();
        assert_eq!(data, json!({ "k": 1 }));

        assert!(validate_notification_payload("   ", "  ", None).is_err());
        assert!(validate_notification_payload(&"t".repeat(121), "b", None).is_err());
        assert!(validate_notification_payload("t", &"b".repeat(2001), None).is_err());
        assert!(validate_notification_payload("t", "b", Some(&json!(null))).is_err());
        assert!(validate_notification_payload("t", "b", Some(&json!(["x"]))).is_err());
        let oversized = json!({ "pad": "x".repeat(32 * 1024) });
        assert!(validate_notification_payload("t", "b", Some(&oversized)).is_err());
        let exact_fit = json!({ "pad": "x".repeat(32 * 1024 - 10) });
        assert!(validate_notification_payload("t", "b", Some(&exact_fit)).is_ok());
    }

    fn notify_test_manager() -> (crate::plugins::PluginManagerState, tempfile::TempDir) {
        let root = tempfile::tempdir().unwrap();
        let db = crate::db::SqliteDbState::in_memory_for_test().unwrap();
        (
            crate::plugins::PluginManager::new(db, root.path().to_path_buf()),
            root,
        )
    }

    fn insert_notify_plugin(
        manager: &crate::plugins::PluginManager,
        permissions: Vec<String>,
        enabled: bool,
    ) {
        crate::plugins::store::upsert_installed_plugin(
            manager.db(),
            &crate::plugins::types::InstalledPluginRecord {
                id: "notify-demo".to_string(),
                spec: "notify-demo".to_string(),
                package_name: "notify-demo".to_string(),
                display_name: "Notify Demo".to_string(),
                enabled,
                permissions,
                ..Default::default()
            },
        )
        .unwrap();
    }

    #[tokio::test]
    async fn plugin_notification_requires_permission_and_ownership() {
        let (manager, _root) = notify_test_manager();
        let data = json!({ "source": "test" });

        insert_notify_plugin(&manager, Vec::new(), true);
        let error = send_plugin_notification(
            None,
            &manager,
            "notify-demo",
            None,
            "plugin",
            "Title",
            "Body",
            Some(&data),
        )
        .await
        .unwrap_err();
        assert!(error.contains("tasks:notify"), "{error}");

        insert_notify_plugin(&manager, vec!["tasks:notify".to_string()], false);
        let error = send_plugin_notification(
            None,
            &manager,
            "notify-demo",
            None,
            "plugin",
            "Title",
            "Body",
            Some(&data),
        )
        .await
        .unwrap_err();
        assert!(error.contains("disabled"), "{error}");

        insert_notify_plugin(&manager, vec!["tasks:notify".to_string()], true);
        let error = send_plugin_notification(
            None,
            &manager,
            "missing-plugin",
            None,
            "plugin",
            "Title",
            "Body",
            Some(&data),
        )
        .await
        .unwrap_err();
        assert!(error.contains("not installed"), "{error}");

        let result = send_plugin_notification(
            None,
            &manager,
            "notify-demo",
            None,
            "plugin",
            "Title",
            "Body",
            Some(&data),
        )
        .await
        .unwrap();
        assert_eq!(result["sent"], true);
        assert_eq!(result["channels"], json!(["desktop"]));
        assert_eq!(result["errors"], json!([]));

        store::save_notify_settings(
            manager.db(),
            manager.paths(),
            crate::plugins::tasks::types::TaskNotifySettingsPatch {
                desktop: Some(crate::plugins::tasks::types::TaskNotifyDesktopPatch {
                    enabled: Some(false),
                }),
                channels: None,
            },
        )
        .unwrap();
        let result = send_plugin_notification(
            None,
            &manager,
            "notify-demo",
            None,
            "plugin",
            "Title",
            "Body",
            Some(&data),
        )
        .await
        .unwrap();
        assert_eq!(result["sent"], false);
        assert_eq!(result["channels"], json!([]));
        assert_eq!(result["errors"], json!([]));
    }

    #[tokio::test]
    async fn plugin_notification_respects_task_ownership_and_user_opt_out() {
        let (manager, _root) = notify_test_manager();
        insert_notify_plugin(&manager, vec!["tasks:notify".to_string()], true);
        let saved = store::save_task(
            manager.db(),
            manager.paths(),
            crate::plugins::tasks::types::ScheduledTaskUpsertInput {
                source: crate::plugins::tasks::types::TaskSource::Dynamic,
                runner: crate::plugins::tasks::types::TaskRunner::Event,
                plugin_id: Some("notify-demo".to_string()),
                plugin_task_id: Some("daily".to_string()),
                name: "Daily".to_string(),
                notify_allowed: false,
                ..Default::default()
            },
        )
        .unwrap();

        let result = send_plugin_notification(
            None,
            &manager,
            "notify-demo",
            Some(&saved.id),
            "plugin",
            "Title",
            "Body",
            None,
        )
        .await
        .unwrap();
        assert_eq!(result["sent"], false);
        assert_eq!(result["reason"], "disabled_by_user");
        assert_eq!(result["channels"], json!([]));

        let error = send_plugin_notification(
            None,
            &manager,
            "notify-demo",
            Some("missing-task"),
            "plugin",
            "Title",
            "Body",
            None,
        )
        .await
        .unwrap_err();
        assert!(error.contains("was not found"), "{error}");

        let other = store::save_task(
            manager.db(),
            manager.paths(),
            crate::plugins::tasks::types::ScheduledTaskUpsertInput {
                source: crate::plugins::tasks::types::TaskSource::Dynamic,
                runner: crate::plugins::tasks::types::TaskRunner::Event,
                plugin_id: Some("other-plugin".to_string()),
                plugin_task_id: Some("other".to_string()),
                name: "Other".to_string(),
                ..Default::default()
            },
        )
        .unwrap();
        let error = send_plugin_notification(
            None,
            &manager,
            "notify-demo",
            Some(&other.id),
            "plugin",
            "Title",
            "Body",
            None,
        )
        .await
        .unwrap_err();
        assert!(error.contains("was not found for plugin"), "{error}");
    }
}
