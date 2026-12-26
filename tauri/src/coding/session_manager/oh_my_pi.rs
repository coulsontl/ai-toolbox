use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use chrono::Utc;
use regex::Regex;
use serde_json::{json, Map, Value};

use super::message_blocks::{
    message_from_blocks, text_block, thinking_block, tool_call_block, tool_result_block,
};
use super::utils::{
    build_resume_command, collect_recent_files_by_modified, extract_prompt_title_text,
    extract_text, join_safe_relative, parse_timestamp_to_ms, read_head_tail_lines,
    sanitize_path_segment, strip_path_prefix, text_contains_query, truncate_summary,
};
use super::{assign_missing_message_ids, SessionMessage, SessionMessageUsage, SessionMeta};

/// 同一份 senpi 引擎会话格式被三个工具使用：Pi、Oh My Pi（`omp`）与 OmO Native
/// （`omo`）。解析逻辑完全同构，差异都收在 [`SessionIdentity`] 里，所以参数化而不是
/// 复制 800 行。
#[derive(Debug, Clone, Copy)]
pub struct SessionIdentity {
    /// 会话元数据里的 provider id（前端按此区分工具）。
    pub provider_id: &'static str,
    /// 会话文件名回退前缀（`<id>.jsonl`）。
    pub fallback_file_stem: &'static str,
    /// 续接命令的模板，`{}` 处填被引号包裹的会话文件路径。
    pub resume_template: &'static str,
    /// 标题存储格式（Pi 的 `session_info`/`name` 或 OMP 的 title slot）。
    pub title_format: SessionTitleFormat,
    /// `model_change` 条目的字段格式。
    pub model_change_format: SessionModelChangeFormat,
    /// 重命名相关错误文案里的产品名（`Pi` / `OMP`）。
    pub display_label: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionTitleFormat {
    /// Pi：`session_info` 条目带 `name`。
    SessionInfo,
    /// Oh My Pi / OmO Native：第一行 256 字节 `title` 固宽槽位 +
    /// append-only 的 `title_change` 审计条目，`session.title` 兜底。
    TitleSlot,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionModelChangeFormat {
    /// Pi：`provider` 与 `modelId` 两个字段。
    SplitFields,
    /// Oh My Pi / OmO Native：优先顶层 `model: "provider/modelId"`，
    /// 否则回退 `provider` + `modelId`。
    CombinedOrSplitFields,
}

pub const OH_MY_PI_IDENTITY: SessionIdentity = SessionIdentity {
    provider_id: "omp",
    fallback_file_stem: "omp-session",
    resume_template: "omp --resume {}",
    title_format: SessionTitleFormat::TitleSlot,
    model_change_format: SessionModelChangeFormat::CombinedOrSplitFields,
    display_label: "OMP",
};

/// OmO Native 用同一个 senpi 引擎，会话格式与 Oh My Pi 一致。
///
/// 注意 resume 旗标与 OMP 不同：OMP 的 `-r/--resume` **接受**值（ID 前缀/路径），
/// 而 OmO 的 `--resume` 是**无值的交互式选择器**，按路径续接要用 `--session <path|id>`。
/// 用 `omo --resume <path>` 会把路径当成一条聊天消息发出去。
pub const OMO_NATIVE_IDENTITY: SessionIdentity = SessionIdentity {
    provider_id: "omo_native",
    fallback_file_stem: "omo-session",
    resume_template: "omo --session {}",
    title_format: SessionTitleFormat::TitleSlot,
    model_change_format: SessionModelChangeFormat::CombinedOrSplitFields,
    display_label: "OMP",
};

/// Pi：标题走 `session_info`/`name`，`model_change` 用分开的 `provider`/`modelId`。
pub const PI_IDENTITY: SessionIdentity = SessionIdentity {
    provider_id: "pi",
    fallback_file_stem: "pi-session",
    resume_template: "pi --session {}",
    title_format: SessionTitleFormat::SessionInfo,
    model_change_format: SessionModelChangeFormat::SplitFields,
    display_label: "Pi",
};

static UUID_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}")
        .unwrap()
});

pub fn scan_sessions(root: &Path) -> Vec<SessionMeta> {
    scan_sessions_for(root, OH_MY_PI_IDENTITY)
}

/// 会话扫描（同一引擎格式，不同 identity）。
pub fn scan_sessions_for(root: &Path, identity: SessionIdentity) -> Vec<SessionMeta> {
    let mut files = Vec::new();
    collect_jsonl_files(root, &mut files);

    files
        .into_iter()
        .filter_map(|path| parse_session(&path, identity))
        .collect()
}

pub fn scan_recent_sessions(root: &Path, limit: usize) -> Vec<SessionMeta> {
    scan_recent_sessions_for(root, limit, OH_MY_PI_IDENTITY)
}

/// 最近会话扫描（同一引擎格式，不同 identity）。
pub fn scan_recent_sessions_for(
    root: &Path,
    limit: usize,
    identity: SessionIdentity,
) -> Vec<SessionMeta> {
    if limit == 0 {
        return Vec::new();
    }

    let files =
        collect_recent_files_by_modified(root, limit.saturating_mul(3).max(limit), |path| {
            path.extension().and_then(|ext| ext.to_str()) == Some("jsonl")
        });

    let mut sessions = Vec::new();
    for path in files {
        if let Some(session) = parse_session(&path, identity) {
            sessions.push(session);
            if sessions.len() >= limit {
                break;
            }
        }
    }

    sessions
}

pub fn load_messages(path: &Path) -> Result<Vec<SessionMessage>, String> {
    load_messages_for(path, OH_MY_PI_IDENTITY)
}

/// 会话消息加载（同一引擎格式，不同 identity）。
pub fn load_messages_for(
    path: &Path,
    identity: SessionIdentity,
) -> Result<Vec<SessionMessage>, String> {
    let file =
        File::open(path).map_err(|error| format!("Failed to open Pi session file: {error}"))?;
    let reader = BufReader::new(file);
    let mut messages = Vec::new();

    for line in reader.lines() {
        let line = match line {
            Ok(value) => value,
            Err(_) => continue,
        };
        let value: Value = match serde_json::from_str(&line) {
            Ok(parsed) => parsed,
            Err(_) => continue,
        };

        if let Some(message) = message_from_entry(&value, identity) {
            messages.push(message);
        }
    }

    assign_missing_message_ids(&mut messages, identity.provider_id);
    Ok(messages)
}

pub fn scan_messages_for_query(path: &Path, query_lower: &str) -> Result<bool, String> {
    scan_messages_for_query_for(path, query_lower, OH_MY_PI_IDENTITY)
}

/// 会话消息查询扫描（同一引擎格式，不同 identity）。
pub fn scan_messages_for_query_for(
    path: &Path,
    query_lower: &str,
    identity: SessionIdentity,
) -> Result<bool, String> {
    let file =
        File::open(path).map_err(|error| format!("Failed to open Pi session file: {error}"))?;
    let reader = BufReader::new(file);

    for line in reader.lines() {
        let line = match line {
            Ok(value) => value,
            Err(_) => continue,
        };
        let value: Value = match serde_json::from_str(&line) {
            Ok(parsed) => parsed,
            Err(_) => continue,
        };

        if let Some(message) = message_from_entry(&value, identity) {
            if text_contains_query(&message.content, query_lower) {
                return Ok(true);
            }
        }
    }

    Ok(false)
}

pub fn delete_session(path: &Path) -> Result<(), String> {
    std::fs::remove_file(path).map_err(|error| {
        format!(
            "Failed to delete Pi session file {}: {error}",
            path.display()
        )
    })
}

/// OMP 标题不在 `session_info`(那是 Pi 的格式),而是在第一行 256 字节的
/// `type:"title"` 固宽槽位 + append-only 的 `title_change` 审计条目
/// (session-entries.ts / session-title-slot.ts)。重命名必须两者都更新才有
/// 效:更新槽位供 OMP 读取标题,追加 title_change 供审计与列表推导。
pub fn rename_session(source_path: &str, next_title: &str) -> Result<(), String> {
    rename_session_for(source_path, next_title, OH_MY_PI_IDENTITY)
}

pub fn rename_session_for(
    source_path: &str,
    next_title: &str,
    identity: SessionIdentity,
) -> Result<(), String> {
    let normalized_title = next_title.trim();
    if normalized_title.is_empty() {
        return Err("Session title cannot be empty".to_string());
    }

    let session_path = Path::new(source_path);
    if !session_path.exists() {
        return Err(format!(
            "{} session file not found: {}",
            identity.display_label,
            session_path.display()
        ));
    }

    let timestamp = Utc::now().to_rfc3339();

    match identity.title_format {
        SessionTitleFormat::SessionInfo => {
            let entry = json!({
                "type": "session_info",
                "id": new_entry_id(),
                "parentId": null,
                "timestamp": timestamp,
                "name": normalized_title,
            });
            let line = serde_json::to_string(&entry).map_err(|error| {
                format!(
                    "Failed to serialize {} session info: {error}",
                    identity.display_label
                )
            })?;
            std::fs::OpenOptions::new()
                .append(true)
                .open(session_path)
                .and_then(|mut file| {
                    use std::io::Write;
                    writeln!(file, "{line}")
                })
                .map_err(|error| {
                    format!(
                        "Failed to append {} session info: {error}",
                        identity.display_label
                    )
                })
        }
        SessionTitleFormat::TitleSlot => {
            // 1) 覆盖第一行 title slot(若该行是 `type:"title"` 条目)。
            update_title_slot_if_present(session_path, &normalized_title, &timestamp)?;

            // 2) 追加 title_change 审计条目(OMP 原生格式,替代 Pi 的 session_info)。
            let entry = json!({
                "type": "title_change",
                "id": new_entry_id(),
                "parentId": null,
                "timestamp": timestamp,
                "title": normalized_title,
                "source": "user",
            });
            let line = serde_json::to_string(&entry).map_err(|error| {
                format!(
                    "Failed to serialize {} title change: {error}",
                    identity.display_label
                )
            })?;
            std::fs::OpenOptions::new()
                .append(true)
                .open(session_path)
                .and_then(|mut file| {
                    use std::io::Write;
                    writeln!(file, "{line}")
                })
                .map_err(|error| {
                    format!(
                        "Failed to append {} title change: {error}",
                        identity.display_label
                    )
                })
        }
    }
}

/// 按标题槽位容量截断标题(二分搜索,与上游 truncateTitleForSlot 一致):返回
/// 一个前缀,使 title 槽 JSON(含 source/updatedAt/空 pad + 换行)不超 256 字节。
/// 中文等多字节字符按 UTF-8 字节计,避免把字符截成半个。
fn truncated_title(title: &str, updated_at: &str) -> String {
    let title_chars: Vec<char> = title.chars().collect();
    let fits = |chars: usize| -> bool {
        // 截到前 chars 个字符后,该槽位(空 pad + 换行)是否 <= 256 字节。
        let candidate: String = title_chars[..chars].iter().collect();
        let slot = json!({
            "type": "title",
            "v": 1,
            "title": candidate,
            "source": "user",
            "updatedAt": updated_at,
            "pad": "",
        });
        serde_json::to_string(&slot)
            .map(|s| s.len() + 1 <= 256)
            .unwrap_or(false)
    };
    let (mut low, mut high) = (0usize, title_chars.len());
    let mut best = 0;
    while low <= high {
        let mid = low + (high - low) / 2;
        if fits(mid) {
            best = mid;
            low = mid + 1;
        } else if mid == 0 {
            // 空标题槽都超 256 字节(updated_at 定长因此实际不可达,纯防御)。
            // best 保持 0(空标题),直接退出,避免 mid-1 在 usize 下溢。
            break;
        } else {
            high = mid - 1;
        }
    }
    title_chars[..best].iter().collect()
}

/// 若会话文件第一行是 OMP 的 `type:"title"` 固宽槽位,则以相同结构、补齐到
/// 256 UTF-8 字节(含换行)覆写之;否则保持文件不变(仅靠 title_change)。
fn update_title_slot_if_present(
    session_path: &Path,
    title: &str,
    updated_at: &str,
) -> Result<(), String> {
    let content = std::fs::read_to_string(session_path).map_err(|error| {
        format!(
            "Failed to read OMP session {}: {error}",
            session_path.display()
        )
    })?;
    let Some((first_line, rest)) = content.split_once('\n') else {
        return Ok(());
    };
    let Ok(value) = serde_json::from_str::<Value>(first_line) else {
        return Ok(());
    };
    if value.get("type").and_then(Value::as_str) != Some("title") {
        return Ok(());
    }

    // 槽位 JSON 结构:{ type:"title", v:1, title, source?, updatedAt, pad }
    // pad 补空格到整行恰好 256 UTF-8 字节(含换行)。重命名来自用户,source 固定 user。
    let mut slot_value = json!({
        "type": "title",
        "v": 1,
        "title": truncated_title(title, updated_at),
        "source": "user",
        "updatedAt": updated_at,
        "pad": "",
    });
    let slot_json = serde_json::to_string(&slot_value)
        .map_err(|error| format!("Failed to serialize OMP title slot: {error}"))?;
    // pad 补空格到整行恰好 256 UTF-8 字节(含换行)。上限内标题直接落;
    // 过长时 title 已在 truncated_title 中被按字节截断,保证 pad>=0。
    if slot_json.len() + 1 > 256 {
        return Err("OMP title slot cannot fit in 256 bytes".to_string());
    }
    let pad_len = 256 - (slot_json.len() + 1);
    slot_value["pad"] = json!(" ".repeat(pad_len.max(1) as usize));
    let slot_json = serde_json::to_string(&slot_value)
        .map_err(|error| format!("Failed to re-serialize OMP title slot: {error}"))?;
    // 验证整行恰好 256 字节
    debug_assert_eq!(
        slot_json.len() + 1,
        256,
        "title slot must be exactly 256 bytes"
    );

    let new_content = format!("{slot_json}\n{rest}");
    std::fs::write(session_path, new_content)
        .map_err(|error| format!("Failed to write OMP title slot: {error}"))
}

pub fn export_native_snapshot(root: &Path, session_path: &Path) -> Result<Value, String> {
    let relative_session_path = strip_path_prefix(root, session_path).ok_or_else(|| {
        format!(
            "Session path {} is outside Pi session root {}",
            session_path.display(),
            root.display()
        )
    })?;
    let session_file_content = std::fs::read_to_string(session_path).map_err(|error| {
        format!(
            "Failed to read Pi session file {}: {error}",
            session_path.display()
        )
    })?;

    Ok(json!({
        "relativeSessionPath": relative_session_path,
        "sessionFileContent": session_file_content,
    }))
}

pub fn import_native_snapshot(
    root: &Path,
    session_id: &str,
    snapshot: &Value,
) -> Result<PathBuf, String> {
    import_native_snapshot_for(root, session_id, snapshot, OH_MY_PI_IDENTITY)
}

pub fn import_native_snapshot_for(
    root: &Path,
    session_id: &str,
    snapshot: &Value,
    identity: SessionIdentity,
) -> Result<PathBuf, String> {
    let relative_session_path = snapshot
        .get("relativeSessionPath")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| "Pi snapshot missing relativeSessionPath".to_string())?;
    let session_file_content = snapshot
        .get("sessionFileContent")
        .and_then(Value::as_str)
        .ok_or_else(|| "Pi snapshot missing sessionFileContent".to_string())?;

    let fallback_file_name = format!(
        "{}.jsonl",
        sanitize_path_segment(session_id, identity.fallback_file_stem)
    );
    let normalized_relative_path = if relative_session_path.ends_with(".jsonl") {
        relative_session_path.to_string()
    } else {
        format!(
            "{}/{}",
            relative_session_path.trim_end_matches('/'),
            fallback_file_name
        )
    };

    let target_path = join_safe_relative(root, &normalized_relative_path)?;
    if target_path.exists() {
        return Err(format!(
            "Pi session file already exists: {}",
            target_path.display()
        ));
    }

    let parent_dir = target_path.parent().ok_or_else(|| {
        format!(
            "Failed to determine Pi session parent directory for {}",
            target_path.display()
        )
    })?;
    std::fs::create_dir_all(parent_dir).map_err(|error| {
        format!(
            "Failed to create Pi session directory {}: {error}",
            parent_dir.display()
        )
    })?;
    std::fs::write(&target_path, session_file_content).map_err(|error| {
        format!(
            "Failed to write Pi session file {}: {error}",
            target_path.display()
        )
    })?;

    Ok(target_path)
}

fn collect_jsonl_files(root: &Path, files: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };

    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_jsonl_files(&path, files);
        } else if path.extension().and_then(|ext| ext.to_str()) == Some("jsonl") {
            files.push(path);
        }
    }
}

fn parse_session(path: &Path, identity: SessionIdentity) -> Option<SessionMeta> {
    let (head, tail) = read_head_tail_lines(path, 80, 80).ok()?;
    let mut session_id = infer_session_id_from_filename(path);
    let mut project_dir = None;
    let mut created_at = None;
    let mut last_active_at = None;
    let mut first_user_title = None;
    let mut latest_session_name = None;

    for line in head.iter().chain(tail.iter()) {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let entry_type = value.get("type").and_then(Value::as_str).unwrap_or("");
        if entry_type == "session" {
            if let Some(id) = value.get("id").and_then(Value::as_str) {
                session_id = Some(id.to_string());
            }
            project_dir = value
                .get("cwd")
                .and_then(Value::as_str)
                .map(str::to_string)
                .or(project_dir);
            created_at = value
                .get("timestamp")
                .and_then(parse_timestamp_to_ms)
                .or(created_at);
        }

        let ts = value.get("timestamp").and_then(parse_timestamp_to_ms);
        let is_title_metadata = match identity.title_format {
            SessionTitleFormat::SessionInfo => entry_type == "session_info",
            SessionTitleFormat::TitleSlot => {
                matches!(entry_type, "session_info" | "title" | "title_change")
            }
        };
        if ts.is_some() && !is_title_metadata {
            last_active_at = ts.or(last_active_at);
        }

        match identity.title_format {
            SessionTitleFormat::SessionInfo => {
                if entry_type == "session_info" {
                    if let Some(name) = value
                        .get("name")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|name| !name.is_empty())
                    {
                        latest_session_name = Some(name.to_string());
                    }
                } else if first_user_title.is_none() {
                    if let Some(message) = message_from_entry(&value, identity) {
                        if message.role.eq_ignore_ascii_case("user")
                            && !message.content.trim().is_empty()
                        {
                            first_user_title = extract_prompt_title_text(&message.content, 80)
                                .or_else(|| Some(truncate_summary(&message.content, 80)));
                        }
                    }
                }
            }
            SessionTitleFormat::TitleSlot => {
                if entry_type == "title" {
                    // 第一行 OMP 标题槽位是事实源。
                    if let Some(name) = value
                        .get("title")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|name| !name.is_empty())
                    {
                        latest_session_name = Some(name.to_string());
                    }
                } else if entry_type == "title_change" {
                    if let Some(name) = value
                        .get("title")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|name| !name.is_empty())
                    {
                        latest_session_name = Some(name.to_string());
                    }
                } else if entry_type == "session" && latest_session_name.is_none() {
                    if let Some(name) = value
                        .get("title")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|name| !name.is_empty())
                    {
                        latest_session_name = Some(name.to_string());
                    }
                } else if first_user_title.is_none() {
                    if let Some(message) = message_from_entry(&value, identity) {
                        if message.role.eq_ignore_ascii_case("user")
                            && !message.content.trim().is_empty()
                        {
                            first_user_title = extract_prompt_title_text(&message.content, 80)
                                .or_else(|| Some(truncate_summary(&message.content, 80)));
                        }
                    }
                }
            }
        }
    }

    let session_id = session_id?;
    let source_path = path.to_string_lossy().to_string();
    let resume_command = Some(build_resume_command(
        project_dir.as_deref(),
        &identity
            .resume_template
            .replace("{}", &super::utils::quote_session_arg(&source_path)),
    ));

    Some(SessionMeta {
        provider_id: identity.provider_id.to_string(),
        session_id,
        title: latest_session_name.or(first_user_title),
        summary: None,
        project_dir,
        created_at,
        last_active_at: last_active_at.or(created_at),
        source_path,
        resume_command,
        runtime_source: None,
        runtime_distro: None,
    })
}

fn parse_model_change(entry: &Value, identity: SessionIdentity) -> (String, String) {
    match identity.model_change_format {
        SessionModelChangeFormat::SplitFields => (
            entry
                .get("provider")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            entry
                .get("modelId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        ),
        SessionModelChangeFormat::CombinedOrSplitFields => {
            // OMP 的 model_change 用顶层 `model: "provider/modelId"`;Pi 旧格式用 provider/modelId 分开。
            let from_entry = entry.get("model").and_then(Value::as_str).unwrap_or("");
            match from_entry.find('/') {
                Some(index) if index > 0 => (
                    from_entry[..index].to_string(),
                    from_entry[index + 1..].to_string(),
                ),
                _ => (
                    entry
                        .get("provider")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    entry
                        .get("modelId")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                ),
            }
        }
    }
}

fn message_from_entry(entry: &Value, identity: SessionIdentity) -> Option<SessionMessage> {
    let entry_type = entry.get("type").and_then(Value::as_str).unwrap_or("");
    let ts = entry.get("timestamp").and_then(parse_timestamp_to_ms);
    match entry_type {
        "message" => message_from_agent_message(entry.get("message")?, ts).map(|mut message| {
            message.id = entry.get("id").and_then(Value::as_str).map(str::to_string);
            message.parent_id = entry
                .get("parentId")
                .and_then(Value::as_str)
                .map(str::to_string);
            message.message_type = Some("message".to_string());
            message
        }),
        "custom_message" => {
            let content = entry
                .get("content")
                .map(extract_text)
                .filter(|text| !text.trim().is_empty())
                .unwrap_or_else(|| entry.to_string());
            let mut message = message_from_blocks("custom", ts, vec![text_block(content)]);
            message.id = entry.get("id").and_then(Value::as_str).map(str::to_string);
            message.parent_id = entry
                .get("parentId")
                .and_then(Value::as_str)
                .map(str::to_string);
            message.message_type = Some("custom_message".to_string());
            message.metadata = Some(entry.clone());
            Some(message)
        }
        "model_change" => {
            let (provider, model) = parse_model_change(entry, identity);
            let mut message = message_from_blocks(
                "system",
                ts,
                vec![text_block(format!("Model changed to {provider}/{model}"))],
            );
            message.id = entry.get("id").and_then(Value::as_str).map(str::to_string);
            message.parent_id = entry
                .get("parentId")
                .and_then(Value::as_str)
                .map(str::to_string);
            message.message_type = Some("model_change".to_string());
            message.model = if model.is_empty() { None } else { Some(model) };
            message.metadata = Some(entry.clone());
            Some(message)
        }
        "thinking_level_change" => {
            let level = entry
                .get("thinkingLevel")
                .and_then(Value::as_str)
                .unwrap_or("");
            let mut message = message_from_blocks(
                "system",
                ts,
                vec![text_block(format!("Thinking level changed to {level}"))],
            );
            message.id = entry.get("id").and_then(Value::as_str).map(str::to_string);
            message.parent_id = entry
                .get("parentId")
                .and_then(Value::as_str)
                .map(str::to_string);
            message.message_type = Some("thinking_level_change".to_string());
            message.metadata = Some(entry.clone());
            Some(message)
        }
        "compaction" | "branch_summary" => {
            let summary = entry
                .get("summary")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            if summary.trim().is_empty() {
                return None;
            }
            let role = if entry_type == "compaction" {
                "compactionSummary"
            } else {
                "branchSummary"
            };
            let mut message = message_from_blocks(role, ts, vec![text_block(summary)]);
            message.id = entry.get("id").and_then(Value::as_str).map(str::to_string);
            message.parent_id = entry
                .get("parentId")
                .and_then(Value::as_str)
                .map(str::to_string);
            message.message_type = Some(entry_type.to_string());
            message.metadata = Some(entry.clone());
            Some(message)
        }
        _ => None,
    }
}

fn message_from_agent_message(message: &Value, entry_ts: Option<i64>) -> Option<SessionMessage> {
    let role = message
        .get("role")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let ts = message
        .get("timestamp")
        .and_then(parse_timestamp_to_ms)
        .or(entry_ts);

    let mut result = match role {
        "assistant" => assistant_message(message, ts),
        "toolResult" => tool_result_message(message, ts),
        "bashExecution" => bash_execution_message(message, ts),
        "branchSummary" | "compactionSummary" => summary_message(role, message, ts),
        "custom" => custom_agent_message(message, ts),
        _ => {
            let text = message
                .get("content")
                .map(extract_pi_content_text)
                .unwrap_or_default();
            message_from_blocks(role, ts, vec![text_block(text)])
        }
    };

    result.model = message
        .get("model")
        .and_then(Value::as_str)
        .map(str::to_string);
    result.usage = message.get("usage").and_then(pi_usage_from_value);
    result.cost_usd = message
        .get("usage")
        .and_then(|usage| usage.get("cost"))
        .and_then(|cost| cost.get("total"))
        .and_then(Value::as_f64);
    result.metadata = Some(message.clone());

    Some(result)
}

fn assistant_message(message: &Value, ts: Option<i64>) -> SessionMessage {
    let mut blocks = Vec::new();
    let content = message.get("content").unwrap_or(&Value::Null);
    if let Some(items) = content.as_array() {
        for item in items {
            let item_type = item.get("type").and_then(Value::as_str).unwrap_or("");
            match item_type {
                "text" => {
                    if let Some(text) = item.get("text").and_then(Value::as_str) {
                        if !text.trim().is_empty() {
                            blocks.push(text_block(text));
                        }
                    }
                }
                "thinking" => {
                    if let Some(text) = item.get("thinking").and_then(Value::as_str) {
                        if !text.trim().is_empty() {
                            blocks.push(thinking_block(text));
                        }
                    }
                }
                "toolCall" => {
                    let tool_id = item.get("id").and_then(Value::as_str).map(str::to_string);
                    let tool_name = item
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown");
                    let input = item.get("arguments").cloned();
                    blocks.push(tool_call_block(tool_id, tool_name, input));
                }
                "image" => {
                    let mime_type = item
                        .get("mimeType")
                        .and_then(Value::as_str)
                        .unwrap_or("image");
                    blocks.push(text_block(format!("[Image: {mime_type}]")));
                }
                _ => blocks.push(text_block(item.to_string())),
            }
        }
    } else {
        let text = extract_pi_content_text(content);
        if !text.trim().is_empty() {
            blocks.push(text_block(text));
        }
    }

    message_from_blocks("assistant", ts, blocks)
}

fn tool_result_message(message: &Value, ts: Option<i64>) -> SessionMessage {
    let tool_id = message
        .get("toolCallId")
        .and_then(Value::as_str)
        .map(str::to_string);
    let tool_name = message
        .get("toolName")
        .and_then(Value::as_str)
        .map(str::to_string);
    let output = message.get("content").map(|content| {
        let text = extract_pi_content_text(content);
        if text.is_empty() {
            content.clone()
        } else {
            Value::String(text)
        }
    });
    message_from_blocks(
        "toolResult",
        ts,
        vec![tool_result_block(
            tool_id,
            tool_name,
            output,
            message.get("isError").and_then(Value::as_bool),
        )],
    )
}

fn bash_execution_message(message: &Value, ts: Option<i64>) -> SessionMessage {
    let command = message
        .get("command")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let output = message
        .get("output")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let mut output_object = Map::new();
    output_object.insert("command".to_string(), Value::String(command.to_string()));
    output_object.insert("output".to_string(), Value::String(output.to_string()));
    if let Some(exit_code) = message.get("exitCode").cloned() {
        output_object.insert("exitCode".to_string(), exit_code);
    }
    if let Some(cancelled) = message.get("cancelled").cloned() {
        output_object.insert("cancelled".to_string(), cancelled);
    }

    message_from_blocks(
        "bashExecution",
        ts,
        vec![tool_result_block(
            None,
            Some("bash".to_string()),
            Some(Value::Object(output_object)),
            message
                .get("exitCode")
                .and_then(Value::as_i64)
                .map(|exit_code| exit_code != 0),
        )],
    )
}

fn summary_message(role: &str, message: &Value, ts: Option<i64>) -> SessionMessage {
    let text = message
        .get("summary")
        .and_then(Value::as_str)
        .or_else(|| message.get("content").and_then(Value::as_str))
        .unwrap_or_default()
        .to_string();
    message_from_blocks(role, ts, vec![text_block(text)])
}

fn custom_agent_message(message: &Value, ts: Option<i64>) -> SessionMessage {
    let text = message
        .get("content")
        .map(extract_pi_content_text)
        .unwrap_or_default();
    message_from_blocks("custom", ts, vec![text_block(text)])
}

fn extract_pi_content_text(content: &Value) -> String {
    match content {
        Value::Array(items) => items
            .iter()
            .filter_map(|item| {
                let item_type = item.get("type").and_then(Value::as_str).unwrap_or("");
                match item_type {
                    "text" => item.get("text").and_then(Value::as_str).map(str::to_string),
                    "thinking" => item
                        .get("thinking")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    "toolCall" => item
                        .get("name")
                        .and_then(Value::as_str)
                        .map(|name| format!("[Tool: {name}]")),
                    "image" => item
                        .get("mimeType")
                        .and_then(Value::as_str)
                        .map(|mime_type| format!("[Image: {mime_type}]")),
                    _ => Some(item.to_string()),
                }
            })
            .filter(|text| !text.trim().is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => extract_text(content),
    }
}

fn pi_usage_from_value(value: &Value) -> Option<SessionMessageUsage> {
    let usage = SessionMessageUsage {
        input_tokens: number_field(value, &["input", "inputTokens", "input_tokens"]),
        output_tokens: number_field(value, &["output", "outputTokens", "output_tokens"]),
        cache_creation_input_tokens: number_field(value, &["cacheWrite", "cache_write"]),
        cache_read_input_tokens: number_field(value, &["cacheRead", "cache_read"]),
    };

    if usage.input_tokens.is_none()
        && usage.output_tokens.is_none()
        && usage.cache_creation_input_tokens.is_none()
        && usage.cache_read_input_tokens.is_none()
    {
        None
    } else {
        Some(usage)
    }
}

fn number_field(value: &Value, keys: &[&str]) -> Option<i64> {
    keys.iter().find_map(|key| {
        let value = value.get(*key)?;
        value
            .as_i64()
            .or_else(|| value.as_u64().map(|value| value as i64))
    })
}

fn infer_session_id_from_filename(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_string_lossy();
    UUID_RE
        .find(&name)
        .map(|matched| matched.as_str().to_string())
}

fn new_entry_id() -> String {
    uuid::Uuid::new_v4()
        .simple()
        .to_string()
        .chars()
        .take(8)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// OmO 的 `--resume` 是**无值**的交互式选择器，按路径续接要用 `--session <path|id>`。
    /// OMP 的 `-r/--resume` 却**接受**值——照抄 OMP 的模板会让 `omo --resume <path>`
    /// 打开选择器并把路径当成一条聊天消息发出去。这条测试守住两者的差异。
    #[test]
    fn omo_native_resume_uses_session_flag_not_the_omp_resume_flag() {
        assert_eq!(OMO_NATIVE_IDENTITY.resume_template, "omo --session {}");
        assert!(
            !OMO_NATIVE_IDENTITY.resume_template.contains("--resume"),
            "omo --resume takes no value; the path would be sent as a chat message"
        );
        // OMP keeps its own value-taking flag — the two templates must stay distinct.
        assert_eq!(OH_MY_PI_IDENTITY.resume_template, "omp --resume {}");
    }

    #[test]
    fn number_field_falls_back_to_next_numeric_key() {
        let value = json!({
            "input": "n/a",
            "inputTokens": 5000,
        });

        assert_eq!(
            number_field(&value, &["input", "inputTokens", "input_tokens"]),
            Some(5000)
        );
    }

    #[test]
    fn rename_session_does_not_change_last_active_at() {
        for identity in [OH_MY_PI_IDENTITY, PI_IDENTITY] {
            let temp_dir = tempfile::tempdir().expect("tempdir");
            let session_path = temp_dir.path().join("pi-session.jsonl");
            let original_content = [
                json!({
                    "type": "session",
                    "id": "pi-session-id",
                    "timestamp": "2026-06-21T09:00:00.000Z",
                    "cwd": "/tmp/project"
                })
                .to_string(),
                json!({
                    "type": "message",
                    "id": "user-message",
                    "timestamp": "2026-06-21T09:05:00.000Z",
                    "message": {
                        "role": "user",
                        "content": "Original request"
                    }
                })
                .to_string(),
            ]
            .join("\n");
            std::fs::write(&session_path, format!("{original_content}\n")).expect("write session");

            let before = parse_session(&session_path, identity).expect("parse before rename");
            rename_session_for(
                session_path.to_string_lossy().as_ref(),
                "Renamed title",
                identity,
            )
            .expect("rename session");
            let after = parse_session(&session_path, identity).expect("parse after rename");

            assert_eq!(after.title.as_deref(), Some("Renamed title"));
            assert_eq!(after.last_active_at, before.last_active_at);
        }
    }

    #[test]
    fn assistant_message_skips_whitespace_text_before_tool_call() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let session_path = temp_dir.path().join("pi-session.jsonl");
        let entry = json!({
            "type": "message",
            "id": "assistant-tool-call",
            "timestamp": "2026-06-21T09:53:33.916Z",
            "message": {
                "role": "assistant",
                "content": [
                    { "type": "thinking", "thinking": "路径问题，让我修正一下路径格式。\n" },
                    { "type": "text", "text": "\n\n" },
                    {
                        "type": "toolCall",
                        "id": "call_cd43a6c7dacf496296313468",
                        "name": "bash",
                        "arguments": { "command": "ls -la" }
                    }
                ],
                "model": "sensenova-6.7-flash-lite",
                "usage": { "input": 2166, "output": 130 }
            }
        });
        std::fs::write(&session_path, format!("{entry}\n")).expect("write session");

        let messages = load_messages(&session_path).expect("load messages");
        assert_eq!(messages.len(), 1);
        let message = &messages[0];

        assert_eq!(message.role, "assistant");
        assert_eq!(message.blocks.len(), 2);
        assert_eq!(message.blocks[0].kind, "thinking");
        assert_eq!(message.blocks[1].kind, "tool_call");
        assert!(!message.blocks.iter().any(|block| block.kind == "text"
            && block.text.as_deref().unwrap_or_default().trim().is_empty()));
        assert!(message.content.contains("[Tool: bash]"));
        assert_eq!(
            message.usage.as_ref().and_then(|usage| usage.input_tokens),
            Some(2166)
        );
    }

    #[test]
    fn rename_session_writes_title_change_and_updates_title_slot() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let session_path = temp_dir.path().join("omp-session.jsonl");
        let first_line = "{\"type\":\"title\",\"v\":1,\"title\":\"Old Title\",\"updatedAt\":\"2026-06-21T09:53:33.916Z\",\"pad\":\"\"}";
        let header = json!({
            "type": "session",
            "id": "sess-1234",
            "cwd": "/workspace/project",
            "timestamp": "2026-06-21T09:53:33.000Z"
        });
        std::fs::write(&session_path, format!("{first_line}\n{header}\n")).expect("write session");

        rename_session(session_path.to_str().unwrap(), "New Title").expect("rename");

        let content = std::fs::read_to_string(&session_path).expect("read back");
        let lines: Vec<&str> = content.lines().collect();

        // 第一行仍是 256 字节 title 槽位且标题已更新
        assert_eq!(
            content.split_once('\n').unwrap().0.len() + 1,
            256,
            "title slot is 256 bytes"
        );
        let slot: Value = serde_json::from_str(lines[0]).expect("slot parses");
        assert_eq!(slot["type"], "title");
        assert_eq!(slot["title"], "New Title");
        assert_eq!(slot["source"], "user");

        // 末尾追加了 title_change 条目
        let last: Value = serde_json::from_str(lines.last().unwrap()).expect("last parses");
        assert_eq!(last["type"], "title_change");
        assert_eq!(last["title"], "New Title");
        assert_eq!(last["source"], "user");
    }
}
