//! Notification dispatch for scheduled tasks.
//!
//! One entry point fans out to the desktop (Tauri notification plugin) and to
//! every enabled channel in the user-managed list: WeCom, DingTalk, a generic
//! webhook, Telegram and Bark. Every HTTP request has a 10 second timeout and
//! only `http` / `https` URLs are accepted. Secrets are decrypted per send and
//! never logged.

use std::time::Duration;

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use reqwest::Client;
use serde_json::{json, Value};
use tauri_plugin_notification::NotificationExt;

use crate::plugins::bun_host::redact_secrets;
use crate::plugins::paths::PluginPaths;

use super::store::{self, now_ms};
use super::types::{
    TaskNotifyChannelKind, TaskNotifyChannelRecord, TaskNotifySettingsPatch,
    TaskNotifySettingsRecord,
};

const NOTIFY_TIMEOUT: Duration = Duration::from_secs(10);
const ERROR_SNIPPET_CHARS: usize = 160;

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

fn show_desktop(app: &tauri::AppHandle, title: &str, body: &str) -> Result<(), String> {
    app.notification()
        .builder()
        .title(title)
        .body(body)
        .show()
        .map_err(|error| format!("Desktop notification failed: {error}"))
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

async fn send_wecom(client: &Client, url: &str, title: &str, body: &str) -> Result<(), String> {
    let url = validate_http_url(url, "WeCom webhook URL")?;
    let payload = json!({
        "msgtype": "markdown",
        "markdown": {
            "content": format!("### {title}\n{body}"),
        },
    });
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
    let payload = json!({
        "msgtype": "markdown",
        "markdown": {
            "title": title,
            "text": format!("### {title}\n{body}"),
        },
    });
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
        TaskNotifyChannelKind::Wecom => send_wecom(client, &channel.url, title, body).await,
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
    app: Option<&tauri::AppHandle>,
    client: &Client,
    paths: &PluginPaths,
    settings: &TaskNotifySettingsRecord,
    event: &str,
    title: &str,
    body: &str,
    data: &Value,
) -> Vec<(String, Result<(), String>)> {
    let mut results = Vec::new();
    if settings.desktop.enabled {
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
    app: Option<&tauri::AppHandle>,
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
        let error = send_wecom(&Client::new(), &url, "title", "body")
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
}
