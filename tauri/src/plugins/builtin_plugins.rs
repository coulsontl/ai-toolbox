//! Embedded official plugins shipped with the app.
//!
//! The Bun host loads plugins from real package directories, so a built-in
//! plugin is materialised under `<app_data>/plugins/builtin-plugins/<id>` on
//! install and restored from the app binary on every refresh. The directory is
//! deliberately not backed up: the embedded bytes are the only source of truth.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use base64::Engine as _;

use super::paths::PluginPaths;
use super::types::InstalledPluginRecord;

pub struct BuiltinPluginDef {
    /// Directory name and `builtin:<id>` suffix.
    pub id: &'static str,
    /// Package spec recorded in `spec` and `id` of the installed record.
    pub spec: &'static str,
    pub package_name: &'static str,
    pub display_name: &'static str,
    pub version: &'static str,
    /// Market listing kind (`provider`, `agent`, …).
    pub kind: &'static str,
    pub summary_zh: &'static str,
    pub summary_en: &'static str,
    /// Package-relative files materialised into the plugin directory.
    pub files: &'static [(&'static str, &'static [u8])],
}

impl BuiltinPluginDef {
    pub fn file(&self, name: &str) -> Option<&'static [u8]> {
        self.files
            .iter()
            .find(|(file_name, _)| *file_name == name)
            .map(|(_, bytes)| *bytes)
    }

    /// Embedded icon (`icon.png` preferred, `icon.svg` fallback) as a data URL
    /// for market cards.
    pub fn icon_data_url(&self) -> String {
        if let Some(icon) = self.file("icon.png") {
            return format!(
                "data:image/png;base64,{}",
                base64::engine::general_purpose::STANDARD.encode(icon)
            );
        }
        if let Some(icon) = self.file("icon.svg") {
            return format!(
                "data:image/svg+xml;base64,{}",
                base64::engine::general_purpose::STANDARD.encode(icon)
            );
        }
        String::new()
    }
}

static SEARCH_X_FILES: &[(&str, &[u8])] = &[
    (
        "package.json",
        include_bytes!("../../resources/builtin_plugins/search-x/package.json"),
    ),
    (
        "icon.svg",
        include_bytes!("../../resources/builtin_plugins/search-x/icon.svg"),
    ),
    (
        "index.mjs",
        include_bytes!("../../resources/builtin_plugins/search-x/index.mjs"),
    ),
    (
        "page.html",
        include_bytes!("../../resources/builtin_plugins/search-x/page.html"),
    ),
];

static NEWAPI_CHECKIN_FILES: &[(&str, &[u8])] = &[
    (
        "package.json",
        include_bytes!("../../resources/builtin_plugins/newapi-checkin/package.json"),
    ),
    (
        "icon.png",
        include_bytes!("../../resources/builtin_plugins/newapi-checkin/icon.png"),
    ),
    (
        "task.js",
        include_bytes!("../../resources/builtin_plugins/newapi-checkin/task.js"),
    ),
];

static BUILTIN_PLUGINS: &[BuiltinPluginDef] = &[
    BuiltinPluginDef {
        id: "search-x",
        spec: "builtin:search-x",
        package_name: "@ai-toolbox/search-x",
        display_name: "SearchX",
        version: "1.0.0",
        kind: "provider",
        summary_zh: "内置多渠道聚合搜索与网页抓取插件（Exa / Tavily / Firecrawl / TinyFish / Keenable / SearXNG / Grok / GitHub）",
        summary_en: "Built-in multi-channel web search & page fetch plugin (Exa / Tavily / Firecrawl / TinyFish / Keenable / SearXNG / Grok / GitHub)",
        files: SEARCH_X_FILES,
    },
    BuiltinPluginDef {
        id: "newapi-checkin",
        spec: "builtin:newapi-checkin",
        package_name: "@ai-toolbox/newapi-checkin",
        display_name: "New API 登录保活与签到",
        version: "1.0.0",
        kind: "extension",
        summary_zh: "内置 New API 登录保活与签到插件：支持 New API / One API / Veloera / AnyRouter / WONG / Rix API 等站点的密码加密登录、TOTP 2FA、多协议签到与余额变动核对",
        summary_en: "Built-in New API keep-alive & check-in plugin: encrypted password login, TOTP 2FA, multi-protocol check-in and balance verification for New API / One API / Veloera / AnyRouter / WONG / Rix API sites",
        files: NEWAPI_CHECKIN_FILES,
    },
];

/// Every official plugin embedded in the app.
pub fn all_builtin_plugins() -> &'static [BuiltinPluginDef] {
    BUILTIN_PLUGINS
}

/// Finds a built-in plugin by id, `builtin:<id>` spec or package name.
pub fn find_builtin_plugin(spec_or_id: &str) -> Option<&'static BuiltinPluginDef> {
    let raw = spec_or_id.trim();
    if raw.is_empty() {
        return None;
    }
    let id = raw.strip_prefix("builtin:").unwrap_or(raw).trim();
    BUILTIN_PLUGINS
        .iter()
        .find(|def| def.id == id || def.spec == raw || def.package_name == raw)
}

/// `<app_data>/plugins/builtin-plugins/<id>`.
pub fn builtin_plugin_dir(paths: &PluginPaths, id: &str) -> PathBuf {
    paths.builtin_plugins_dir().join(id)
}

/// Materialised directory of an installed record. Unknown ids are reduced to a
/// single safe path component so a corrupt record can never traverse or make
/// uninstall delete the shared `builtin-plugins` root.
pub fn builtin_plugin_dir_for_record(
    paths: &PluginPaths,
    record: &InstalledPluginRecord,
) -> PathBuf {
    if let Some(def) = find_builtin_plugin(&record.spec).or_else(|| find_builtin_plugin(&record.id))
    {
        return builtin_plugin_dir(paths, def.id);
    }
    let raw = record
        .spec
        .trim()
        .strip_prefix("builtin:")
        .unwrap_or(record.id.trim());
    let safe: String = raw
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_'))
        .take(64)
        .collect();
    builtin_plugin_dir(
        paths,
        if safe.is_empty() { "unknown" } else { &safe },
    )
}

static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Writes the embedded files into the plugin directory, touching only files
/// whose bytes are missing or differ from the app binary. Writes go through a
/// sibling temporary file and an atomic rename so the Bun host never reads a
/// half-written module.
pub fn materialize_builtin_plugin(
    paths: &PluginPaths,
    def: &BuiltinPluginDef,
) -> Result<PathBuf, String> {
    let dir = builtin_plugin_dir(paths, def.id);
    fs::create_dir_all(&dir)
        .map_err(|error| format!("Failed to create '{}': {error}", dir.display()))?;
    for (relative, bytes) in def.files {
        if relative.is_empty()
            || relative.contains('/')
            || relative.contains('\\')
            || relative.contains("..")
        {
            return Err(format!("Invalid built-in plugin file name '{relative}'"));
        }
        let target = dir.join(relative);
        if fs::read(&target).is_ok_and(|existing| existing == *bytes) {
            continue;
        }
        let temporary = dir.join(format!(
            ".{relative}.{}.{}.tmp",
            std::process::id(),
            TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        if let Err(error) = fs::write(&temporary, bytes) {
            let _ = fs::remove_file(&temporary);
            return Err(format!(
                "Failed to write '{}': {error}",
                temporary.display()
            ));
        }
        if let Err(error) = fs::rename(&temporary, &target) {
            let _ = fs::remove_file(&temporary);
            return Err(format!(
                "Failed to replace '{}': {error}",
                target.display()
            ));
        }
    }
    Ok(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_x_is_registered_and_embeds_every_file() {
        let def = find_builtin_plugin("builtin:search-x").expect("SearchX built-in plugin");
        assert_eq!(def.id, "search-x");
        assert_eq!(def.spec, "builtin:search-x");
        assert_eq!(def.package_name, "@ai-toolbox/search-x");
        assert_eq!(def.version, "1.0.0");
        assert_eq!(def.kind, "provider");
        assert_eq!(find_builtin_plugin("search-x").unwrap().spec, def.spec);
        assert_eq!(
            find_builtin_plugin("@ai-toolbox/search-x").unwrap().id,
            "search-x"
        );
        assert!(find_builtin_plugin("builtin:missing").is_none());
        assert!(find_builtin_plugin("").is_none());

        let mut names: Vec<&str> = def.files.iter().map(|(name, _)| *name).collect();
        names.sort_unstable();
        assert_eq!(names, vec!["icon.svg", "index.mjs", "package.json", "page.html"]);
        for (name, bytes) in def.files {
            assert!(!bytes.is_empty(), "{name} is empty");
        }
        assert!(def.icon_data_url().starts_with("data:image/svg+xml;base64,"));
        let encoded = def.icon_data_url();
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(encoded.trim_start_matches("data:image/svg+xml;base64,"))
            .unwrap();
        assert_eq!(decoded, def.file("icon.svg").unwrap());
        assert!(def.icon_data_url().len() < 4096);
    }

    #[test]
    fn package_manifest_keeps_provider_entry_and_config_page() {
        let def = find_builtin_plugin("search-x").unwrap();
        let package: serde_json::Value =
            serde_json::from_slice(def.file("package.json").unwrap()).unwrap();
        assert_eq!(package["name"], "@ai-toolbox/search-x");
        assert_eq!(package["version"], "1.0.0");
        assert_eq!(package["type"], "module");
        assert_eq!(package["private"], true);
        assert_eq!(package["main"], "./index.mjs");
        assert!(package.get("keywords").is_none());
        assert_eq!(package["magpie"]["name"], "SearchX");
        assert_eq!(package["magpie"]["icon"], "./icon.svg");
        assert_eq!(package["magpie"]["page"]["id"], "config");
        assert_eq!(package["magpie"]["page"]["file"], "./page.html");
        assert_eq!(package["magpie"]["page"]["titles"]["zh"], "SearchX 配置");
        assert_eq!(package["magpie"]["page"]["titles"]["en"], "SearchX Config");
        assert!(package["magpie"]["summary"]["zh"]
            .as_str()
            .unwrap()
            .contains("GitHub"));
        assert!(package["magpie"]["summary"]["zh"]
            .as_str()
            .unwrap()
            .contains("Keenable"));
        assert!(def.summary_zh.contains("Keenable"));
        assert!(def.summary_en.contains("Keenable"));
        let index = std::str::from_utf8(def.file("index.mjs").unwrap()).unwrap();
        assert!(!index.to_lowercase().contains("workbuddy"));
    }

    #[test]
    fn materialize_writes_missing_or_changed_files_only() {
        let root = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(root.path());
        let def = find_builtin_plugin("search-x").unwrap();

        let dir = materialize_builtin_plugin(&paths, def).unwrap();
        assert_eq!(dir, paths.builtin_plugins_dir().join("search-x"));
        for (name, bytes) in def.files {
            assert_eq!(fs::read(dir.join(name)).unwrap(), *bytes);
        }

        fs::write(dir.join("index.mjs"), "corrupted").unwrap();
        fs::remove_file(dir.join("page.html")).unwrap();
        fs::write(dir.join("package.json"), def.file("package.json").unwrap()).unwrap();
        let package_modified = fs::metadata(dir.join("package.json"))
            .unwrap()
            .modified()
            .unwrap();

        materialize_builtin_plugin(&paths, def).unwrap();
        assert_eq!(
            fs::read(dir.join("index.mjs")).unwrap(),
            def.file("index.mjs").unwrap()
        );
        assert_eq!(
            fs::read(dir.join("page.html")).unwrap(),
            def.file("page.html").unwrap()
        );
        assert_eq!(
            fs::metadata(dir.join("package.json"))
                .unwrap()
                .modified()
                .unwrap(),
            package_modified,
            "an identical file is left untouched"
        );
        let leftovers: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty());
    }

    // ---- builtin:newapi-checkin -------------------------------------------------

    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicBool, AtomicUsize};
    use std::sync::{Arc, Mutex};

    use rquickjs::function::Async;
    use rquickjs::{AsyncContext, AsyncRuntime, Function, Promise};
    use serde_json::{json, Value};

    fn newapi_checkin_def() -> &'static BuiltinPluginDef {
        find_builtin_plugin("builtin:newapi-checkin").expect("New API check-in built-in plugin")
    }

    fn newapi_task_js() -> String {
        std::str::from_utf8(newapi_checkin_def().file("task.js").unwrap())
            .unwrap()
            .to_string()
    }

    /// Mirror of `tasks::sandbox::normalize_script_exports` (private there).
    fn normalized_task_js() -> String {
        let script = newapi_task_js();
        let mut output = String::with_capacity(script.len());
        for line in script.lines() {
            let trimmed = line.trim_start();
            if let Some(rest) = trimmed.strip_prefix("export async function ") {
                output.push_str(&format!("async function {rest}"));
            } else if let Some(rest) = trimmed.strip_prefix("export function ") {
                output.push_str(&format!("function {rest}"));
            } else if let Some(rest) = trimmed.strip_prefix("export const ") {
                output.push_str(&format!("const {rest}"));
            } else if let Some(rest) = trimmed.strip_prefix("export let ") {
                output.push_str(&format!("let {rest}"));
            } else if let Some(rest) = trimmed.strip_prefix("export var ") {
                output.push_str(&format!("var {rest}"));
            } else {
                output.push_str(line);
            }
            output.push('\n');
        }
        output
    }

    #[test]
    fn newapi_checkin_is_registered_and_embeds_every_file() {
        let def = newapi_checkin_def();
        assert_eq!(def.id, "newapi-checkin");
        assert_eq!(def.spec, "builtin:newapi-checkin");
        assert_eq!(def.package_name, "@ai-toolbox/newapi-checkin");
        assert_eq!(def.display_name, "New API 登录保活与签到");
        assert_eq!(def.version, "1.0.0");
        assert_eq!(def.kind, "extension");
        assert_eq!(find_builtin_plugin("newapi-checkin").unwrap().spec, def.spec);
        assert_eq!(
            find_builtin_plugin("@ai-toolbox/newapi-checkin").unwrap().id,
            "newapi-checkin"
        );
        assert!(all_builtin_plugins()
            .iter()
            .any(|plugin| plugin.id == "newapi-checkin"));

        let mut names: Vec<&str> = def.files.iter().map(|(name, _)| *name).collect();
        names.sort_unstable();
        assert_eq!(names, vec!["icon.png", "package.json", "task.js"]);
        for (name, bytes) in def.files {
            assert!(!bytes.is_empty(), "{name} is empty");
        }

        let icon = def.file("icon.png").unwrap();
        let icon_data_url = def.icon_data_url();
        assert!(icon_data_url.starts_with("data:image/png;base64,"));
        assert!(icon_data_url.len() < 32768);
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(icon_data_url.trim_start_matches("data:image/png;base64,"))
            .unwrap();
        assert_eq!(decoded, icon);
        assert!(newapi_task_js().len() < 256 * 1024, "task.js must stay under 256 KiB");

        for needle in ["New API", "Veloera", "AnyRouter", "WONG", "Rix API"] {
            assert!(def.summary_zh.contains(needle), "summary_zh missing {needle}");
            assert!(def.summary_en.contains(needle), "summary_en missing {needle}");
        }
    }

    #[test]
    fn newapi_checkin_manifest_declares_the_full_task_contract() {
        let def = newapi_checkin_def();
        let package: Value =
            serde_json::from_slice(def.file("package.json").unwrap()).unwrap();
        assert_eq!(package["name"], "@ai-toolbox/newapi-checkin");
        assert_eq!(package["version"], "1.0.0");
        assert_eq!(package["type"], "module");
        assert_eq!(package["private"], true);
        assert!(
            package.get("main").is_none(),
            "a pure task extension must not declare a Bun entry"
        );
        assert!(package.get("exports").is_none());
        assert_eq!(package["magpie"]["name"], "New API 登录保活与签到");
        assert_eq!(package["magpie"]["icon"], "./icon.png");
        assert_eq!(package["magpie"]["summary"]["zh"], def.summary_zh);
        assert_eq!(package["magpie"]["summary"]["en"], def.summary_en);
        assert_eq!(
            package["aiToolbox"]["permissions"],
            json!(["tasks:notify", "tasks:captcha"])
        );

        let tasks = package["aiToolbox"]["tasks"].as_array().unwrap();
        assert_eq!(tasks.len(), 1);
        let task = &tasks[0];
        assert_eq!(task["id"], "newapi-checkin");
        assert_eq!(task["title"], "New API 登录保活与签到");
        assert_eq!(task["titles"]["zh"], "New API 登录保活与签到");
        assert_eq!(task["titles"]["en"], "New API Keep-Alive & Check-In");
        assert!(task["description"].as_str().unwrap().contains("Veloera"));
        assert_eq!(task["runner"], "sandbox");
        assert_eq!(task["entry"], "task.js");
        assert_eq!(
            task["defaultSchedule"],
            json!({"kind": "cron", "expr": "0 9 * * *", "timezone": "Asia/Shanghai"})
        );
        assert_eq!(task["defaultEnabled"], false);
        assert_eq!(task["timeoutSecs"], 180);
        assert_eq!(task["domains"], json!(["*"]));
        assert_eq!(
            task["browserCapture"],
            json!({
                "urlField": "baseUrl",
                "entryPath": "/console",
                "localStorageKeys": ["user"],
                "onCaptureAction": "sync_browser_session"
            })
        );

        let fields = task["fields"].as_array().unwrap();
        assert_eq!(fields.len(), 23);
        let keys: Vec<&str> = fields.iter().map(|field| field["key"].as_str().unwrap()).collect();
        assert_eq!(
            keys,
            vec![
                "baseUrl", "authType", "username", "password", "totpSecret", "accessToken",
                "userId", "cookie", "cookieUserId", "mode", "notifyPolicy", "siteProtocol",
                "forceRelogin", "loginPath", "logoutPath", "selfPath", "checkinPath",
                "quotaPerUnit", "challengeMode", "cfClearanceMode", "turnstileSiteKey",
                "powChallengePath", "powCustomConfig"
            ]
        );
        let allowed_types = [
            "text", "password", "textarea", "number", "switch", "select", "segmented",
            "multiselect",
        ];
        let mut declared_keys = std::collections::BTreeSet::new();
        for field in fields {
            let key = field["key"].as_str().unwrap();
            let field_type = field["type"].as_str().unwrap();
            assert!(
                allowed_types.contains(&field_type),
                "field {key} has unsupported type {field_type}"
            );
            assert!(
                field["label"].as_str().is_some_and(|label| !label.is_empty()),
                "field {key} needs a label"
            );
            declared_keys.insert(key.to_string());
            if field_type == "password" || field.get("secret").and_then(Value::as_bool) == Some(true) {
                assert!(
                    field.get("defaultValue").is_none(),
                    "secret field {key} must not ship a default value"
                );
            }
            if matches!(field_type, "select" | "segmented") {
                assert!(!field["options"].as_array().unwrap().is_empty());
            }
        }
        for field in fields {
            if let Some(when) = field.get("when") {
                let target = when["key"].as_str().unwrap();
                assert!(declared_keys.contains(target), "when target {target} is not declared");
                assert!(when["equals"].is_string());
            }
        }
        assert_eq!(fields[0]["required"], true);
        assert_eq!(fields[1]["type"], "segmented");
        assert_eq!(fields[1]["defaultValue"], "password");
        assert_eq!(fields[1]["options"].as_array().unwrap().len(), 3);
        assert_eq!(fields[4]["label"], "2FA TOTP 密钥（选填）");
        assert_eq!(fields[4]["required"], false);
        assert_eq!(fields[4]["secret"], true);
        assert_eq!(fields[4]["placeholder"], "Base32 密钥，未开启两步验证可留空");
        assert_eq!(fields[4]["when"], json!({"key": "authType", "equals": "password"}));
        assert_eq!(fields[9]["defaultValue"], "login_and_checkin");
        assert_eq!(fields[10]["defaultValue"], "on_error");
        assert_eq!(fields[10]["options"].as_array().unwrap().len(), 4);
        assert_eq!(fields[11]["defaultValue"], "auto");
        assert_eq!(fields[12]["defaultValue"], false);
        assert_eq!(fields[13]["defaultValue"], "/api/user/login?turnstile=");
        assert_eq!(fields[14]["defaultValue"], "/api/user/logout");
        assert_eq!(fields[15]["defaultValue"], "/api/user/self");
        assert_eq!(fields[16]["defaultValue"], "/api/user/checkin");
        assert_eq!(fields[17]["defaultValue"], 0);
        assert_eq!(fields[17]["min"], 0);
        assert_eq!(fields[17]["max"], 100000000);
        assert_eq!(fields[17]["unit"], "额度 = $1");
        assert_eq!(fields[18]["key"], "challengeMode");
        assert_eq!(fields[18]["type"], "select");
        assert_eq!(fields[18]["group"], "advanced");
        assert_eq!(fields[18]["defaultValue"], "auto");
        assert_eq!(fields[18]["label"], "人机验证与挑战策略");
        assert!(
            fields[18]["description"]
                .as_str()
                .is_some_and(|text| !text.is_empty())
        );
        assert_eq!(
            fields[18]["options"],
            json!([
                {"value": "auto", "label": "自动识别（推荐）"},
                {"value": "pow", "label": "固定使用 PoW 挑战"},
                {"value": "turnstile", "label": "强制使用 CF Turnstile"},
                {"value": "both", "label": "强制 Turnstile + PoW 双校验"},
                {"value": "off", "label": "禁用自动挑战"}
            ])
        );
        assert_eq!(fields[19]["key"], "cfClearanceMode");
        assert_eq!(fields[19]["type"], "select");
        assert_eq!(fields[19]["group"], "advanced");
        assert_eq!(fields[19]["defaultValue"], "auto");
        assert_eq!(fields[19]["label"], "CF 整页挑战策略");
        assert!(
            fields[19]["description"]
                .as_str()
                .is_some_and(|text| !text.is_empty())
        );
        assert_eq!(
            fields[19]["options"],
            json!([
                {"value": "auto", "label": "拦截时自动求解（推荐）"},
                {"value": "always", "label": "强制预先通过 CF 整页挑战"},
                {"value": "off", "label": "禁用自动整页挑战"}
            ])
        );
        assert_eq!(fields[20]["key"], "turnstileSiteKey");
        assert_eq!(fields[20]["type"], "text");
        assert_eq!(fields[20]["group"], "advanced");
        assert_eq!(fields[20]["required"], false);
        assert_eq!(fields[20]["defaultValue"], "");
        assert_eq!(fields[20]["label"], "Turnstile Site Key（选填）");
        assert_eq!(
            fields[20]["placeholder"],
            "留空时自动从 /api/status 读取 turnstile_site_key"
        );
        assert!(
            fields[20]["description"]
                .as_str()
                .is_some_and(|text| !text.is_empty())
        );
        assert_eq!(fields[21]["key"], "powChallengePath");
        assert_eq!(fields[21]["type"], "text");
        assert_eq!(fields[21]["group"], "advanced");
        assert_eq!(fields[21]["required"], false);
        assert_eq!(fields[21]["defaultValue"], "");
        assert_eq!(fields[21]["label"], "PoW 挑战接口路径（选填）");
        assert_eq!(
            fields[21]["placeholder"],
            "/api/user/pow/challenge?action={{action}}"
        );
        assert!(
            fields[21]["description"]
                .as_str()
                .is_some_and(|text| !text.is_empty())
        );
        assert_eq!(fields[22]["key"], "powCustomConfig");
        assert_eq!(fields[22]["type"], "textarea");
        assert_eq!(fields[22]["group"], "advanced");
        assert_eq!(fields[22]["required"], false);
        assert_eq!(fields[22]["defaultValue"], "");
        assert_eq!(fields[22]["label"], "PoW 自定义协议 JSON（选填）");
        assert_eq!(
            fields[22]["placeholder"],
            r#"{"method":"GET","challengeIdPath":"data.challenge_id","prefixPath":"data.prefix","difficultyPath":"data.difficulty","nonceFormat":"hex8","submitIn":"query"}"#
        );
        assert!(
            fields[22]["description"]
                .as_str()
                .is_some_and(|text| !text.is_empty())
        );
        assert_eq!(
            fields
                .iter()
                .filter(|field| field.get("group").and_then(Value::as_str) == Some("advanced"))
                .count(),
            12
        );

        let actions = task["actions"].as_array().unwrap();
        assert_eq!(actions.len(), 4);
        assert_eq!(
            actions[0],
            json!({"id": "test_login", "label": "立即登录验证", "variant": "default", "placement": "footer"})
        );
        assert_eq!(actions[1]["id"], "check_status");
        assert_eq!(actions[1]["variant"], "outline");
        assert_eq!(actions[2]["id"], "run_checkin");
        assert_eq!(actions[3]["id"], "clear_session");
        assert_eq!(actions[3]["variant"], "destructive");
        assert_eq!(actions[3]["confirm"], "确定退出并清除当前任务缓存的会话吗？");

        assert_eq!(
            task["statusFields"],
            json!([
                {"key": "account", "label": "账号状态"},
                {"key": "quota", "label": "剩余额度"},
                {"key": "todayCheckin", "label": "今日签到"}
            ])
        );
    }

    #[test]
    fn newapi_checkin_inspects_as_a_pure_task_extension() {
        let root = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(root.path());
        let def = newapi_checkin_def();
        let dir = materialize_builtin_plugin(&paths, def).unwrap();
        let inspection = crate::plugins::installer::inspect_installed_package(&dir).unwrap();
        assert_eq!(inspection.kind, crate::plugins::types::PluginKind::Extension);
        assert!(!inspection.has_provider_entry);
        assert!(inspection.contributions.has_tasks);
        assert!(inspection.is_page_only(), "pure task plugins must never start Bun");
        assert_eq!(inspection.tasks.len(), 1);
        let task = &inspection.tasks[0];
        assert_eq!(task.id, "newapi-checkin");
        assert_eq!(task.title, "New API 登录保活与签到");
        assert_eq!(task.runner, crate::plugins::tasks::types::TaskRunner::Sandbox);
        assert_eq!(task.entry, "task.js");
        assert_eq!(task.timeout_secs, 180);
        assert!(!task.default_enabled);
        assert_eq!(task.fields.len(), 23);
        assert_eq!(task.actions.len(), 4);
        assert_eq!(task.status_fields.len(), 3);
        assert_eq!(
            task.default_schedule,
            crate::plugins::tasks::types::TaskSchedule::Cron {
                expr: "0 9 * * *".to_string(),
                timezone: Some("Asia/Shanghai".to_string()),
            }
        );
        assert!(inspection.icon.starts_with("data:image/png;base64,"));
        assert_eq!(inspection.summary.get("zh").map(String::as_str), Some(def.summary_zh));
        assert_eq!(inspection.summary.get("en").map(String::as_str), Some(def.summary_en));
        assert_eq!(inspection.package_name, "@ai-toolbox/newapi-checkin");
        assert_eq!(inspection.display_name, "New API 登录保活与签到");
        assert_eq!(inspection.permissions, vec!["tasks:notify", "tasks:captcha"]);
    }

    #[test]
    fn materialize_writes_newapi_checkin_files_atomically_and_idempotently() {
        let root = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(root.path());
        let def = newapi_checkin_def();

        let dir = materialize_builtin_plugin(&paths, def).unwrap();
        assert_eq!(dir, paths.builtin_plugins_dir().join("newapi-checkin"));
        for (name, bytes) in def.files {
            assert_eq!(fs::read(dir.join(name)).unwrap(), *bytes);
        }

        fs::write(dir.join("task.js"), "corrupted").unwrap();
        fs::remove_file(dir.join("icon.png")).unwrap();
        let package_modified = fs::metadata(dir.join("package.json"))
            .unwrap()
            .modified()
            .unwrap();

        materialize_builtin_plugin(&paths, def).unwrap();
        assert_eq!(
            fs::read(dir.join("task.js")).unwrap(),
            def.file("task.js").unwrap()
        );
        assert_eq!(
            fs::read(dir.join("icon.png")).unwrap(),
            def.file("icon.png").unwrap()
        );
        assert_eq!(
            fs::metadata(dir.join("package.json"))
                .unwrap()
                .modified()
                .unwrap(),
            package_modified,
            "an identical file is left untouched"
        );
        let leftovers: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty());
    }

    // ---- QuickJS mock sandbox harness -----------------------------------------

    #[derive(Clone, Debug)]
    struct MockRequest {
        url: String,
        method: String,
        headers: BTreeMap<String, String>,
        body: String,
    }

    impl MockRequest {
        fn path(&self) -> String {
            let after_scheme = self.url.splitn(2, "://").nth(1).unwrap_or(&self.url);
            match after_scheme.find('/') {
                Some(index) => after_scheme[index..].to_string(),
                None => "/".to_string(),
            }
        }

        fn path_without_query(&self) -> String {
            self.path().split('?').next().unwrap_or("").to_string()
        }

        fn header(&self, name: &str) -> Option<&str> {
            self.headers
                .get(&name.to_ascii_lowercase())
                .map(String::as_str)
        }

        fn json(&self) -> Value {
            serde_json::from_str(&self.body).unwrap_or(Value::Null)
        }
    }

    #[derive(Clone, Debug)]
    struct MockResponse {
        status: u16,
        body: String,
        set_cookies: Vec<String>,
        headers: BTreeMap<String, String>,
    }

    impl MockResponse {
        fn json(status: u16, body: Value) -> Self {
            Self {
                status,
                body: body.to_string(),
                set_cookies: Vec::new(),
                headers: BTreeMap::new(),
            }
        }

        fn ok(body: Value) -> Self {
            Self::json(200, body)
        }

        fn text(status: u16, body: &str) -> Self {
            Self {
                status,
                body: body.to_string(),
                set_cookies: Vec::new(),
                headers: BTreeMap::new(),
            }
        }

        fn cookie(mut self, cookie: &str) -> Self {
            self.set_cookies.push(cookie.to_string());
            self
        }

        fn header(mut self, name: &str, value: &str) -> Self {
            self.headers
                .insert(name.to_ascii_lowercase(), value.to_string());
            self
        }
    }

    struct MockHost {
        requests: Mutex<Vec<MockRequest>>,
        storage: Mutex<BTreeMap<String, String>>,
        notifications: Mutex<Vec<(String, String)>>,
        logs: Mutex<Vec<String>>,
        sleeps: Mutex<Vec<f64>>,
        captcha_requests: Mutex<Vec<Value>>,
        captcha_route: Mutex<Option<Box<dyn Fn(&Value) -> Result<Value, String> + Send + Sync>>>,
        route: Box<dyn Fn(&MockRequest) -> MockResponse + Send + Sync>,
    }

    impl MockHost {
        fn new<F>(route: F) -> Arc<Self>
        where
            F: Fn(&MockRequest) -> MockResponse + Send + Sync + 'static,
        {
            Arc::new(Self {
                requests: Mutex::new(Vec::new()),
                storage: Mutex::new(BTreeMap::new()),
                notifications: Mutex::new(Vec::new()),
                logs: Mutex::new(Vec::new()),
                sleeps: Mutex::new(Vec::new()),
                captcha_requests: Mutex::new(Vec::new()),
                captcha_route: Mutex::new(None),
                route: Box::new(route),
            })
        }

        fn set_captcha_route<F>(&self, route: F)
        where
            F: Fn(&Value) -> Result<Value, String> + Send + Sync + 'static,
        {
            *self.captcha_route.lock().unwrap() = Some(Box::new(route));
        }

        fn captcha_requests(&self) -> Vec<Value> {
            self.captcha_requests.lock().unwrap().clone()
        }

        fn requests(&self) -> Vec<MockRequest> {
            self.requests.lock().unwrap().clone()
        }

        fn storage_map(&self) -> BTreeMap<String, String> {
            self.storage.lock().unwrap().clone()
        }

        fn notifications(&self) -> Vec<(String, String)> {
            self.notifications.lock().unwrap().clone()
        }

        fn sleeps(&self) -> Vec<f64> {
            self.sleeps.lock().unwrap().clone()
        }

        fn requests_matching(&self, method: &str, path_prefix: &str) -> Vec<MockRequest> {
            self.requests()
                .into_iter()
                .filter(|request| request.method == method && request.path().starts_with(path_prefix))
                .collect()
        }
    }

    type Violations = Arc<Mutex<Vec<String>>>;

    fn new_violations() -> Violations {
        Arc::new(Mutex::new(Vec::new()))
    }

    fn record_violation(violations: &Mutex<Vec<String>>, message: String) {
        violations.lock().unwrap().push(message);
    }

    fn expect_eq<T: PartialEq + std::fmt::Debug>(
        violations: &Mutex<Vec<String>>,
        label: &str,
        actual: T,
        expected: T,
    ) {
        if actual != expected {
            record_violation(
                violations,
                format!("{label}: expected {expected:?}, got {actual:?}"),
            );
        }
    }

    fn expect_header(violations: &Mutex<Vec<String>>, request: &MockRequest, name: &str, expected: &str) {
        let actual = request.header(name);
        if actual != Some(expected) {
            record_violation(
                violations,
                format!(
                    "header '{name}' on {} {}: expected {expected:?}, got {actual:?}",
                    request.method,
                    request.path()
                ),
            );
        }
    }

    fn expect_no_header(violations: &Mutex<Vec<String>>, request: &MockRequest, name: &str) {
        if let Some(actual) = request.header(name) {
            record_violation(
                violations,
                format!(
                    "header '{name}' on {} {} should be absent, got {actual:?}",
                    request.method,
                    request.path()
                ),
            );
        }
    }

    fn expect_header_contains(
        violations: &Mutex<Vec<String>>,
        request: &MockRequest,
        name: &str,
        needle: &str,
    ) {
        let actual = request.header(name).unwrap_or("");
        if !actual.contains(needle) {
            record_violation(
                violations,
                format!(
                    "header '{name}' on {} {}: expected to contain {needle:?}, got {actual:?}",
                    request.method,
                    request.path()
                ),
            );
        }
    }

    fn expect_no_violations(violations: &Mutex<Vec<String>>) {
        let list = violations.lock().unwrap();
        assert!(list.is_empty(), "mock route violations: {list:?}");
    }

    fn stored_session(host: &MockHost) -> Value {
        host.storage_map()
            .get("newapi_session_v1")
            .map(|raw| serde_json::from_str(raw).unwrap())
            .unwrap_or(Value::Null)
    }

    const DEFAULT_SITE_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/136.0.0.0 Safari/537.36";

    fn cf_clearance_now_ms() -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64
    }

    fn seed_cf_clearance_cache(
        host: &MockHost,
        base_url: &str,
        cookie: &str,
        user_agent: &str,
        updated_at: i64,
    ) {
        let record = json!({
            "baseUrl": base_url,
            "cookie": cookie,
            "userAgent": user_agent,
            "updatedAt": updated_at,
        });
        host.storage
            .lock()
            .unwrap()
            .insert("newapi_cf_clearance_v1".to_string(), record.to_string());
    }

    fn mock_query_param(request: &MockRequest, key: &str) -> Option<String> {
        let path = request.path();
        let query = path.split_once('?')?.1;
        let query = query.split('#').next().unwrap_or(query);
        for pair in query.split('&') {
            let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
            if name == key {
                return Some(value.to_string());
            }
        }
        None
    }

    fn pow_nonce_format_ok(nonce: &str, nonce_format: &str) -> bool {
        if nonce.is_empty() {
            return false;
        }
        match nonce_format {
            "decimal" => nonce.bytes().all(|byte| byte.is_ascii_digit()),
            "hex" => nonce
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
            _ => {
                nonce.len() == 8
                    && nonce
                        .bytes()
                        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            }
        }
    }

    fn pow_hash_for(prefix: &str, nonce: &str, suffix: &str) -> String {
        use sha2::{Digest, Sha256};
        let mut hasher = Sha256::new();
        hasher.update(format!("{prefix}{nonce}{suffix}").as_bytes());
        hex::encode(hasher.finalize())
    }

    fn pow_digest_meets_difficulty(digest: &[u8], difficulty: usize) -> bool {
        let full_zero_bytes = difficulty / 8;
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

    fn pow_nonce_matches_difficulty(prefix: &str, nonce: &str, difficulty: usize) -> bool {
        pow_nonce_format_ok(nonce, "hex8")
            && pow_hash_matches_difficulty(prefix, nonce, "", difficulty)
    }

    fn pow_hash_matches_difficulty(
        prefix: &str,
        nonce: &str,
        suffix: &str,
        difficulty: usize,
    ) -> bool {
        let hash = pow_hash_for(prefix, nonce, suffix);
        let digest = hex::decode(hash).unwrap();
        pow_digest_meets_difficulty(&digest, difficulty)
    }

    fn base_form(auth_type: &str) -> Value {
        json!({
            "baseUrl": "https://site.example",
            "authType": auth_type,
            "mode": "login_and_checkin",
            "notifyPolicy": "on_error",
            "siteProtocol": "auto",
            "forceRelogin": false,
            "loginPath": "/api/user/login?turnstile=",
            "logoutPath": "/api/user/logout",
            "selfPath": "/api/user/self",
            "checkinPath": "/api/user/checkin",
            "quotaPerUnit": 0
        })
    }

    fn password_form() -> Value {
        let mut form = base_form("password");
        form["username"] = json!("alice");
        form["password"] = json!("alice-pass");
        form
    }

    fn mock_crypto(operation: &str, first: &str, second: &str) -> Result<String, String> {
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
                let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, first.as_bytes());
                Ok(hex::encode(ring::hmac::sign(&key, second.as_bytes()).as_ref()))
            }
            "base64Encode" => Ok(base64::engine::general_purpose::STANDARD.encode(first.as_bytes())),
            "base64Decode" => {
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(first.trim())
                    .map_err(|_| "The base64 input is invalid".to_string())?;
                String::from_utf8(bytes)
                    .map_err(|_| "The decoded base64 is not valid UTF-8".to_string())
            }
            "randomHex" => {
                // Deterministic bytes 0x00, 0x01, ... so the OAEP vector is reproducible.
                let length = first.trim().parse::<usize>().unwrap_or(16).clamp(1, 64);
                Ok((0..length)
                    .map(|index| format!("{:02x}", index as u8))
                    .collect())
            }
            _ => Err(format!("Unsupported crypto operation: {operation}")),
        }
    }

    const MOCK_BOOTSTRAP: &str = r#"
(() => {
  const hostHttp = globalThis.__host_http;
  const hostStorageGet = globalThis.__host_storage_get;
  const hostStorageSet = globalThis.__host_storage_set;
  const hostStorageDel = globalThis.__host_storage_del;
  const hostStorageKeys = globalThis.__host_storage_keys;
  const hostCrypto = globalThis.__host_crypto;
  const hostNotify = globalThis.__host_notify;
  const hostSleep = globalThis.__host_sleep;
  const hostLog = globalThis.__host_log;
  const hostCaptchaSolve = globalThis.__host_captcha_solve;
  delete globalThis.__host_captcha_solve;
  function unwrap(raw) {
    const parsed = JSON.parse(raw);
    if (parsed && parsed.__err) throw new Error(parsed.__err);
    return parsed.v;
  }
  function bodyText(body) {
    if (body === undefined || body === null) return null;
    if (typeof body === 'string') return body;
    try { return JSON.stringify(body); } catch { return String(body); }
  }
  async function doRequest(url, init = {}) {
    const req = {
      url: String(url),
      method: String((init && init.method) || 'GET'),
      headers: init && typeof init.headers === 'object' && init.headers !== null ? init.headers : {},
      body: bodyText(init ? init.body : undefined),
    };
    const raw = await hostHttp(JSON.stringify(req));
    const parsed = JSON.parse(raw);
    if (parsed && parsed.__err) throw new Error(parsed.__err);
    return {
      ok: Boolean(parsed.ok),
      status: Number(parsed.status || 0),
      statusText: String(parsed.statusText || ''),
      url: String(parsed.url || ''),
      headers: Object.freeze({ ...(parsed.headers || {}) }),
      setCookies: Object.freeze(Array.isArray(parsed.setCookies) ? parsed.setCookies.map(String) : []),
      body: String(parsed.body || ''),
      async text() { return this.body; },
      async json() { return JSON.parse(this.body); },
    };
  }
  const http = {
    request: (url, init) => doRequest(url, init),
    get: (url, init = {}) => doRequest(url, { ...init, method: 'GET' }),
    post: (url, body, init = {}) => {
      const headers = { ...(init && init.headers ? init.headers : {}) };
      if (body !== undefined && body !== null && typeof body !== 'string' && !Object.keys(headers).some((key) => key.toLowerCase() === 'content-type')) {
        headers['Content-Type'] = 'application/json';
      }
      return doRequest(url, { ...init, method: 'POST', headers, body });
    },
  };
  const storage = {
    async get(key) { return unwrap(hostStorageGet(String(key))); },
    async set(key, value) { unwrap(hostStorageSet(String(key), typeof value === 'string' ? value : JSON.stringify(value))); },
    async delete(key) { unwrap(hostStorageDel(String(key))); },
    async keys() { return unwrap(hostStorageKeys()); },
  };
  const notify = {
    async send(title, body) {
      const raw = await hostNotify(JSON.stringify({ title: String(title || ''), body: String(body || '') }));
      const parsed = JSON.parse(raw);
      if (parsed && parsed.__err) throw new Error(parsed.__err);
      return parsed;
    },
  };
  const crypto = {
    md5: (value) => unwrap(hostCrypto('md5', String(value ?? ''), '')),
    sha1: (value) => unwrap(hostCrypto('sha1', String(value ?? ''), '')),
    sha256: (value) => unwrap(hostCrypto('sha256', String(value ?? ''), '')),
    solvePow: (prefix, difficulty, options) => unwrap(hostCrypto('solvePow', JSON.stringify({ prefix: String(prefix ?? ''), difficulty, options: options === undefined ? null : options }), '')),
    hmacSha256: (key, message) => unwrap(hostCrypto('hmacSha256', String(key ?? ''), String(message ?? ''))),
    base64Encode: (value) => unwrap(hostCrypto('base64Encode', String(value ?? ''), '')),
    base64Decode: (value) => unwrap(hostCrypto('base64Decode', String(value ?? ''), '')),
    randomHex: (length = 16) => unwrap(hostCrypto('randomHex', String(length), '')),
  };
  const captcha = Object.freeze({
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
  globalThis.__mockBuildCtx = (formJson, taskJson, captchaEnabled, browserSessionJson) => {
    const form = JSON.parse(formJson);
    const task = JSON.parse(taskJson);
    const browserSession = browserSessionJson ? JSON.parse(browserSessionJson) : null;
    const ctx = {
      form: Object.freeze({ ...form }),
      task: Object.freeze({ ...task }),
      browserSession: browserSession && typeof browserSession === 'object'
        ? Object.freeze({
            ...browserSession,
            localStorage: Object.freeze(
              browserSession.localStorage && typeof browserSession.localStorage === 'object'
                ? { ...browserSession.localStorage }
                : {}
            ),
          })
        : null,
      http,
      storage,
      notify,
      crypto,
      sleep: async (ms) => { await hostSleep(Number(ms) || 0); },
      log: (...args) => {
        hostLog('log', args.map((value) => (typeof value === 'string' ? value : JSON.stringify(value))).join(' '));
      },
    };
    if (captchaEnabled === true) ctx.captcha = captcha;
    return ctx;
  };
})();
"#;

    async fn run_task_js(
        host: Arc<MockHost>,
        form: Value,
        trigger: &str,
        action: Option<&str>,
        tail: Option<String>,
    ) -> Result<Value, String> {
        run_task_js_with_options(host, form, trigger, action, tail, false, None).await
    }

    async fn run_task_js_with_captcha(
        host: Arc<MockHost>,
        form: Value,
        trigger: &str,
        action: Option<&str>,
        tail: Option<String>,
    ) -> Result<Value, String> {
        run_task_js_with_options(host, form, trigger, action, tail, true, None).await
    }

    async fn run_task_js_with_browser_session(
        host: Arc<MockHost>,
        form: Value,
        trigger: &str,
        action: Option<&str>,
        browser_session: Value,
    ) -> Result<Value, String> {
        run_task_js_with_options(
            host,
            form,
            trigger,
            action,
            None,
            false,
            Some(browser_session),
        )
        .await
    }

    async fn run_task_js_with_options(
        host: Arc<MockHost>,
        form: Value,
        trigger: &str,
        action: Option<&str>,
        tail: Option<String>,
        captcha_enabled: bool,
        browser_session: Option<Value>,
    ) -> Result<Value, String> {
        let script = normalized_task_js();
        let form_json = form.to_string();
        let browser_session_json = browser_session.unwrap_or(Value::Null).to_string();
        let task_json = json!({
            "id": "task-newapi",
            "name": "New API 登录保活与签到",
            "pluginId": "builtin:newapi-checkin",
            "trigger": trigger,
            "action": action,
            "triggerTime": "2026-12-27T09:00:00+08:00",
        })
        .to_string();
        let tail_code = match tail {
            Some(code) => code,
            None => match action {
                Some(action_id) => format!(
                    "return await onAction({}, ctx);",
                    serde_json::to_string(action_id).unwrap()
                ),
                None => "return await onSchedule(ctx);".to_string(),
            },
        };
        let wrapped = format!(
            r#"(async () => {{
  "use strict";
  const ctx = globalThis.__mockBuildCtx(globalThis.__form_json, globalThis.__task_json, {captcha_enabled}, globalThis.__browser_session_json);
  delete globalThis.__mockBuildCtx;
  delete globalThis.__form_json;
  delete globalThis.__task_json;
  delete globalThis.__browser_session_json;
  const __topResult = await (async () => {{
{script}
{tail_code}
  }})();
  return JSON.stringify(__topResult === undefined ? null : __topResult);
}})()"#
        );

        let runtime = AsyncRuntime::new().map_err(|error| error.to_string())?;
        let context = AsyncContext::full(&runtime)
            .await
            .map_err(|error| error.to_string())?;
        let outcome: Result<String, String> = context
            .async_with(async |js| {
                let globals = js.globals();

                let log_host = host.clone();
                let log = Function::new(js.clone(), move |level: String, message: String| {
                    log_host
                        .logs
                        .lock()
                        .unwrap()
                        .push(format!("[{level}] {message}"));
                })
                .map_err(|error| error.to_string())?;
                globals.set("__host_log", log).map_err(|error| error.to_string())?;

                let storage_get_host = host.clone();
                let storage_get = Function::new(js.clone(), move |key: String| -> String {
                    let value = storage_get_host.storage.lock().unwrap().get(&key).cloned();
                    json!({ "v": value }).to_string()
                })
                .map_err(|error| error.to_string())?;
                globals
                    .set("__host_storage_get", storage_get)
                    .map_err(|error| error.to_string())?;

                let storage_set_host = host.clone();
                let storage_set =
                    Function::new(js.clone(), move |key: String, value: String| -> String {
                        storage_set_host
                            .storage
                            .lock()
                            .unwrap()
                            .insert(key, value);
                        json!({ "v": true }).to_string()
                    })
                    .map_err(|error| error.to_string())?;
                globals
                    .set("__host_storage_set", storage_set)
                    .map_err(|error| error.to_string())?;

                let storage_del_host = host.clone();
                let storage_del = Function::new(js.clone(), move |key: String| -> String {
                    storage_del_host.storage.lock().unwrap().remove(&key);
                    json!({ "v": true }).to_string()
                })
                .map_err(|error| error.to_string())?;
                globals
                    .set("__host_storage_del", storage_del)
                    .map_err(|error| error.to_string())?;

                let storage_keys_host = host.clone();
                let storage_keys = Function::new(js.clone(), move || -> String {
                    let keys: Vec<String> = storage_keys_host
                        .storage
                        .lock()
                        .unwrap()
                        .keys()
                        .cloned()
                        .collect();
                    json!({ "v": keys }).to_string()
                })
                .map_err(|error| error.to_string())?;
                globals
                    .set("__host_storage_keys", storage_keys)
                    .map_err(|error| error.to_string())?;

                let crypto = Function::new(
                    js.clone(),
                    |operation: String, first: String, second: String| -> String {
                        if operation == "solvePow" {
                            return crate::plugins::tasks::sandbox::host_solve_pow_json(
                                &first,
                                &AtomicBool::new(false),
                            );
                        }
                        match mock_crypto(&operation, &first, &second) {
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
                                return json!({ "__err": "bad request json" }).to_string();
                            };
                            let headers = payload
                                .get("headers")
                                .and_then(Value::as_object)
                                .map(|map| {
                                    map.iter()
                                        .filter_map(|(key, value)| {
                                            value
                                                .as_str()
                                                .map(|text| (key.to_ascii_lowercase(), text.to_string()))
                                        })
                                        .collect::<BTreeMap<_, _>>()
                                })
                                .unwrap_or_default();
                            let request = MockRequest {
                                url: payload["url"].as_str().unwrap_or("").to_string(),
                                method: payload["method"]
                                    .as_str()
                                    .unwrap_or("GET")
                                    .to_ascii_uppercase(),
                                headers,
                                body: payload["body"].as_str().unwrap_or("").to_string(),
                            };
                            http_host.requests.lock().unwrap().push(request.clone());
                            let response = (http_host.route)(&request);
                            let mut response_headers = response.headers.clone();
                            if !response.set_cookies.is_empty() {
                                response_headers.insert(
                                    "set-cookie".to_string(),
                                    response.set_cookies.join(", "),
                                );
                            }
                            json!({
                                "ok": (200..300).contains(&response.status),
                                "status": response.status,
                                "statusText": "",
                                "url": request.url,
                                "headers": response_headers,
                                "setCookies": response.set_cookies,
                                "body": response.body,
                            })
                            .to_string()
                        }
                    }),
                )
                .map_err(|error| error.to_string())?;
                globals
                    .set("__host_http", http)
                    .map_err(|error| error.to_string())?;

                let notify_host = host.clone();
                let notify = Function::new(
                    js.clone(),
                    Async(move |payload_json: String| {
                        let notify_host = notify_host.clone();
                        async move {
                            let payload: Value =
                                serde_json::from_str(&payload_json).unwrap_or(Value::Null);
                            let title = payload["title"].as_str().unwrap_or("").to_string();
                            let body = payload["body"].as_str().unwrap_or("").to_string();
                            notify_host
                                .notifications
                                .lock()
                                .unwrap()
                                .push((title, body));
                            json!({ "sent": true }).to_string()
                        }
                    }),
                )
                .map_err(|error| error.to_string())?;
                globals
                    .set("__host_notify", notify)
                    .map_err(|error| error.to_string())?;

                let sleep_host = host.clone();
                let sleep = Function::new(
                    js.clone(),
                    Async(move |ms: f64| {
                        let sleep_host = sleep_host.clone();
                        async move {
                            sleep_host.sleeps.lock().unwrap().push(ms);
                            String::new()
                        }
                    }),
                )
                .map_err(|error| error.to_string())?;
                globals
                    .set("__host_sleep", sleep)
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
                            captcha_host
                                .captcha_requests
                                .lock()
                                .unwrap()
                                .push(payload.clone());
                            let outcome = {
                                let guard = captcha_host.captcha_route.lock().unwrap();
                                match guard.as_ref() {
                                    Some(route) => route(&payload),
                                    None => Err(
                                        "CF auto-solve is not enabled in this test host"
                                            .to_string(),
                                    ),
                                }
                            };
                            match outcome {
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

                js.eval::<(), _>(MOCK_BOOTSTRAP)
                    .map_err(|error| format!("bootstrap: {error}"))?;
                globals
                    .set("__form_json", form_json.clone())
                    .map_err(|error| error.to_string())?;
                globals
                    .set("__task_json", task_json.clone())
                    .map_err(|error| error.to_string())?;
                globals
                    .set("__browser_session_json", browser_session_json.clone())
                    .map_err(|error| error.to_string())?;

                let promise: Promise = match js.eval(wrapped.clone()) {
                    Ok(promise) => promise,
                    Err(error) => {
                        let caught = js.catch();
                        let message = caught
                            .as_exception()
                            .and_then(|exception| exception.message())
                            .unwrap_or_else(|| error.to_string());
                        return Err(message);
                    }
                };
                match promise.into_future::<String>().await {
                    Ok(resolved) => Ok(resolved),
                    Err(error) => {
                        let caught = js.catch();
                        let message = caught
                            .as_exception()
                            .and_then(|exception| exception.message())
                            .unwrap_or_else(|| error.to_string());
                        Err(message)
                    }
                }
            })
            .await;
        runtime.idle().await;
        let text = outcome?;
        Ok(serde_json::from_str(&text).unwrap_or(Value::Null))
    }

    #[tokio::test]
    async fn task_js_primitives_match_rfc6238_and_known_digests() {
        let host = MockHost::new(|_request| MockResponse::text(500, "no network expected"));
        let tail = r#"
  const secret = 'GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ';
  const toHex = (bytes) => Array.from(bytes).map((b) => b.toString(16).padStart(2, '0')).join('');
  return {
    totp59: generateTotpCode(secret, 59000),
    totp1111111109: generateTotpCode(secret, 1111111109000),
    totp1234567890: generateTotpCode(secret, 1234567890000),
    totp2000000000: generateTotpCode(secret, 2000000000000),
    totp20000000000: generateTotpCode(secret, 20000000000000),
    base32Length: decodeBase32(secret).length,
    sha256Empty: toHex(sha256Bytes(new Uint8Array(0))),
    sha256Abc: toHex(sha256Bytes(utf8Bytes('abc'))),
    sha256Long: toHex(sha256Bytes(utf8Bytes('abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq'))),
    sha1Abc: toHex(sha1Bytes(utf8Bytes('abc'))),
    hmacSha1: toHex(hmacSha1(utf8Bytes('key'), utf8Bytes('The quick brown fox jumps over the lazy dog'))),
  };
"#;
        let value = run_task_js(host, json!({}), "action", None, Some(tail.to_string()))
            .await
            .expect("primitive run");
        assert_eq!(value["totp59"], "287082");
        assert_eq!(value["totp1111111109"], "081804");
        assert_eq!(value["totp1234567890"], "005924");
        assert_eq!(value["totp2000000000"], "279037");
        assert_eq!(value["totp20000000000"], "353130");
        assert_eq!(value["base32Length"], 20);
        assert_eq!(
            value["sha256Empty"],
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            value["sha256Abc"],
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            value["sha256Long"],
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
        assert_eq!(value["sha1Abc"], "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(
            value["hmacSha1"],
            "de7c9b85b8b78aa6bc8a7a36f70a90701c9db4d9"
        );
    }

    const TOTP_SECRET: &str = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";
    const TEST_RSA_PUBLIC_PEM: &str = "-----BEGIN PUBLIC KEY-----\nMIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEA7VMiO0CsQ7oKmbRVd6Yv\n6qzDuuC/7kOQ6HS2xrYkTdMV7PTFlZRxFDDItT/mcdGnOX3y+Brux8fPTIhgWduP\ninfnpICZoF0sYiraqWF5I4uxBrrObIEXtQjKAiH77E9Bg+t+0L1x1igwsdE6OVdo\n0GQIjUFJBTsSYknB1j2DuFsn88eCrsTXjxFZMCwqEnNZ+DnGFvlE3IZ/BRUj5aJx\nefeSCCAPdKJg0sBxlg0UMcqMOouSlEyeR5BKHl+IJ72agKXqKPzyWGa6RwRhk7e7\nX6u47fLqfSQ6jvo7HEO0e3kv2J1CZ71PW+5WANa8xhyh1VklpIJFdi565nNbLU3l\nTQIDAQAB\n-----END PUBLIC KEY-----";
    const TEST_RSA_MODULUS_HEX: &str = "ed53223b40ac43ba0a99b45577a62feaacc3bae0bfee4390e874b6c6b6244dd315ecf4c59594711430c8b53fe671d1a7397df2f81aeec7c7cf4c886059db8f8a77e7a48099a05d2c622adaa96179238bb106bace6c8117b508ca0221fbec4f4183eb7ed0bd71d62830b1d13a395768d064088d4149053b126249c1d63d83b85b27f3c782aec4d78f1159302c2a127359f839c616f944dc867f051523e5a27179f79208200f74a260d2c071960d1431ca8c3a8b92944c9e47904a1e5f8827bd9a80a5ea28fcf25866ba47046193b7bb5fabb8edf2ea7d243a8efa3b1c43b47b792fd89d4267bd4f5bee5600d6bcc61ca1d55925a48245762e7ae6735b2d4de54d";
    const TEST_RSA_PRIVATE_EXPONENT_HEX: &str = "48feb8792c17b00f21628c567b6238bbc01ec5b48a242151094698cf3ec7a4ce47a0a5dabdfab5db25741e5784ac3e756658086aea71c62dfd634751076262608f27c6efad10e78796bc229c55783a88254f7216bac5ec02492d4501a9e851aa4f8697ef614d89b6bbdf7d80a0917392212a8633eddf377f9c8e9e19a4bb06711f7fe4e9bfb6869cc94321bf6d5b49ed732c5a1501aa796d5aa55365ee0566ed9f6c82bae3853bc5100f15d30f94aaa041f115ba97ea1d31f7091fb0c6c919a41ff9e9ca78a5d3e884a585fd97d0ff74b757afdff5e86fb0d00252bc3dda9e0cb1691f7f6aea5e5f214dea8771941e3be151bb76936e401b43f37fc362b210ab";
    const TEST_RSA_OAEP_VECTOR_UTF8: &str = "13KIOovf8F0Pf+U+a/lL3twP86mqbUxsm2PtX9PAch9Bn80c90q+Fa/XUXIPWX2G+kRaAzN0932ZLmacALft/RPANxlojFtr1NZbQxs/Sev+xj1u602Ji7nCv6WJkZ1JwvtKv1IN9ELj5Dmbb6P+CHflWBZKpzGXdRX/px7qrSWx5/DOEtbkuJsv8xjiBFFJCiwCvyADBAriQG+v+ych5no1Zsr6eFDNJunIwYbDp5sUN4UODUkbiu0i/ssHg2Qjk5DNdaRQNK7Rm3DgbY2jc3WmWXMN0enchJxgEyui+1WWiGIpgMLu1x/6ejIKIVxav/BxvYnP/awxo+8ynl45/Q==";
    const TEST_RSA_OAEP_VECTOR_ASCII: &str = "lMUkr1hSdTmQ7NNA731FEnume6HAZDewDHvglvns3DXnAwMtBT6xcYMGSoAlGY2Dr5z2wD448XYklS4FIkDLBrJL9VVqZfzG8Psg/nfqyqP9+FvpE7W4cweFE4iljjtCZZ6iatfH651hOF/hceIh3uvMats+kRoP+xjP7KS5TOODIfocg6mkN8aNdPvwmtyXhe5emhi5O4bRFaulQSNvX8oRIYBNlEok5jEhVCvDjcnqo0iG3wYuz9bm4V2CzJywaIiyhRwIEAFuZ/374YSSPOmm9QwVeoHWfdjRLKlqff6Y7sArD/za+QgVWFhaLTwPQ1tIZ4/bWxv0pzBY7Xg1Zg==";

    #[tokio::test]
    async fn rsa_oaep_password_encryption_matches_known_vector_and_rejects_overlong_passwords() {
        let host = MockHost::new(|_request| MockResponse::text(500, "no network expected"));
        let tail = format!(
            r#"
  const publicKeyPem = {};
  const password = 'Pässwörd-密码-2026';
  const encrypted = encryptPasswordRsaOaep(password, publicKeyPem, ctx);
  const encryptedAscii = encryptPasswordRsaOaep('hunter2', publicKeyPem, ctx);
  const cipherBytes = base64ToBytes(encrypted);
  const em = bigIntToBytes(modPow(bytesToBigInt(cipherBytes), BigInt('0x{}'), BigInt('0x{}')), 256);
  const hLen = 32;
  const maskedSeed = em.subarray(1, 1 + hLen);
  const maskedDb = em.subarray(1 + hLen);
  const seed = xorBytes(maskedSeed, mgf1Sha256(maskedDb, hLen));
  const db = xorBytes(maskedDb, mgf1Sha256(seed, maskedDb.length));
  const labelHash = sha256Bytes(new Uint8Array(0));
  let labelOk = db.length >= hLen;
  for (let i = 0; i < hLen; i += 1) if (db[i] !== labelHash[i]) labelOk = false;
  let sepIndex = -1;
  for (let i = hLen; i < db.length; i += 1) {{
    if (db[i] === 1) {{ sepIndex = i; break; }}
    if (db[i] !== 0) {{ sepIndex = -2; break; }}
  }}
  const messageBytes = utf8Bytes(password);
  const tailBytes = sepIndex > 0 ? db.subarray(sepIndex + 1) : new Uint8Array(0);
  let messageMatches = tailBytes.length === messageBytes.length;
  if (messageMatches) for (let i = 0; i < messageBytes.length; i += 1) if (tailBytes[i] !== messageBytes[i]) messageMatches = false;
  let tooLongError = '';
  try {{ encryptPasswordRsaOaep('a'.repeat(200), publicKeyPem, ctx); }} catch (error) {{ tooLongError = String(error.message || error); }}
  let badKeyError = '';
  try {{ encryptPasswordRsaOaep('hunter2', 'not-a-valid-key', ctx); }} catch (error) {{ badKeyError = String(error.message || error); }}
  return {{
    encrypted,
    encryptedAscii,
    cipherLength: cipherBytes.length,
    leadingZero: em[0],
    labelOk,
    sepIndex,
    messageMatches,
    tooLongError,
    badKeyError,
    base64Shape: /^[A-Za-z0-9+/]+=*$/.test(encrypted),
  }};
"#,
            serde_json::to_string(TEST_RSA_PUBLIC_PEM).unwrap(),
            TEST_RSA_PRIVATE_EXPONENT_HEX,
            TEST_RSA_MODULUS_HEX,
        );
        let value = run_task_js(host, json!({}), "action", None, Some(tail))
            .await
            .expect("RSA-OAEP run");
        assert_eq!(value["encrypted"], TEST_RSA_OAEP_VECTOR_UTF8);
        assert_eq!(value["encryptedAscii"], TEST_RSA_OAEP_VECTOR_ASCII);
        assert_eq!(value["cipherLength"], 256);
        assert_eq!(value["leadingZero"], 0);
        assert_eq!(value["labelOk"], true);
        assert_eq!(value["sepIndex"], 200);
        assert_eq!(value["messageMatches"], true);
        assert_eq!(value["base64Shape"], true);
        let too_long = value["tooLongError"].as_str().unwrap();
        assert!(
            too_long.contains("超过") && too_long.contains("v2") && too_long.contains("访问令牌"),
            "{too_long}"
        );
        assert!(
            value["badKeyError"].as_str().unwrap().contains("公钥"),
            "{:?}",
            value["badKeyError"]
        );
    }

    #[tokio::test]
    async fn password_login_encrypts_with_rsa_oaep_and_never_downgrades_to_plaintext() {
        let violations = new_violations();
        let key_available = Arc::new(AtomicBool::new(true));
        let status_body = json!({
            "success": true,
            "data": {
                "system_name": "New API",
                "quota_per_unit": 500000,
                "password_login_enabled": true,
                "password_login_encryption_enabled": true,
                "turnstile_check": false,
                "checkin_enabled": true
            }
        });
        let host = MockHost::new({
            let violations = violations.clone();
            let key_available = key_available.clone();
            let status_body = status_body.clone();
            move |request| match (request.method.as_str(), request.path_without_query().as_str()) {
                ("GET", "/api/status") => MockResponse::ok(status_body.clone()),
                ("GET", "/api/user/login/encryption-key") => {
                    if key_available.load(Ordering::SeqCst) {
                        MockResponse::ok(json!({
                            "success": true,
                            "data": {"kid": "kid-1", "public_key": TEST_RSA_PUBLIC_PEM}
                        }))
                    } else {
                        MockResponse::json(500, json!({"success": false, "message": "key service down"}))
                    }
                }
                ("POST", "/api/user/login") => {
                    let body = request.json();
                    expect_eq(&violations, "login username", body["username"].as_str(), Some("alice"));
                    expect_eq(&violations, "encryption_key_id", body["encryption_key_id"].as_str(), Some("kid-1"));
                    expect_eq(
                        &violations,
                        "password_encrypted",
                        body["password_encrypted"].as_str(),
                        Some(TEST_RSA_OAEP_VECTOR_UTF8),
                    );
                    expect_eq(
                        &violations,
                        "plaintext password must not be sent",
                        body.get("password").is_none(),
                        true,
                    );
                    MockResponse::ok(json!({"success": true, "data": {"id": 7, "username": "alice"}}))
                        .cookie("session=enc; Path=/")
                }
                ("GET", "/api/user/logout") => MockResponse::ok(json!({"success": true})),
                ("GET", "/api/user/self") => MockResponse::ok(json!({
                    "success": true,
                    "data": {"id": 7, "username": "alice", "quota": 1000000, "used_quota": 0}
                })),
                other => {
                    record_violation(&violations, format!("unexpected {other:?} {}", request.url));
                    MockResponse::text(404, "not found")
                }
            }
        });

        let mut form = password_form();
        form["username"] = json!("alice");
        form["password"] = json!("Pässwörd-密码-2026");
        let result = run_task_js(host.clone(), form.clone(), "action", Some("test_login"), None)
            .await
            .expect("encrypted login");
        expect_no_violations(&violations);
        assert_eq!(result["level"], "success");
        assert!(result["message"].as_str().unwrap().contains("登录成功"));
        let session = stored_session(&host);
        assert_eq!(session["mode"], "cookie");
        assert_eq!(session["cookie"], "session=enc");
        assert_eq!(session["userId"], "7");

        // Overlong passwords exceed the single RSA-OAEP block and never fall back to plaintext.
        let long_violations = new_violations();
        let long_status = status_body.clone();
        let host_long = MockHost::new({
            let violations = long_violations.clone();
            let status_body = long_status.clone();
            move |request| match (request.method.as_str(), request.path_without_query().as_str()) {
                ("GET", "/api/status") => MockResponse::ok(status_body.clone()),
                ("GET", "/api/user/login/encryption-key") => MockResponse::ok(json!({
                    "success": true,
                    "data": {"kid": "kid-1", "public_key": TEST_RSA_PUBLIC_PEM}
                })),
                ("POST", "/api/user/login") => {
                    record_violation(&violations, "must not POST plaintext login".to_string());
                    MockResponse::text(500, "")
                }
                other => {
                    record_violation(&violations, format!("unexpected {other:?} {}", request.url));
                    MockResponse::text(404, "")
                }
            }
        });
        let mut long_form = form.clone();
        long_form["password"] = json!("a".repeat(200));
        let error = run_task_js(host_long.clone(), long_form, "action", Some("test_login"), None)
            .await
            .expect_err("long password must fail");
        expect_no_violations(&long_violations);
        assert!(
            error.contains("超过") && error.contains("v2") && error.contains("访问令牌"),
            "{error}"
        );
        assert!(host_long.requests_matching("POST", "/api/user/login").is_empty());

        // A failed encryption-key fetch also fails closed without sending the password.
        key_available.store(false, Ordering::SeqCst);
        let error = run_task_js(host, form, "action", Some("test_login"), None)
            .await
            .expect_err("key failure must fail");
        assert!(error.contains("获取加密公钥失败"), "{error}");
    }

    fn decode_base32_rust(secret: &str) -> Vec<u8> {
        const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
        let mut buffer: u32 = 0;
        let mut bits = 0u32;
        let mut output = Vec::new();
        for ch in secret.chars() {
            if ch == '=' || ch == ' ' {
                continue;
            }
            let value = ALPHABET
                .iter()
                .position(|candidate| *candidate as char == ch.to_ascii_uppercase())
                .expect("valid base32") as u32;
            buffer = (buffer << 5) | value;
            bits += 5;
            if bits >= 8 {
                bits -= 8;
                output.push(((buffer >> bits) & 0xff) as u8);
            }
        }
        output
    }

    fn hmac_sha1_rust(key: &[u8], message: &[u8]) -> [u8; 20] {
        let mut normalized = [0u8; 64];
        if key.len() > 64 {
            let digest = ring::digest::digest(&ring::digest::SHA1_FOR_LEGACY_USE_ONLY, key);
            normalized[..20].copy_from_slice(digest.as_ref());
        } else {
            normalized[..key.len()].copy_from_slice(key);
        }
        let mut inner = Vec::with_capacity(64 + message.len());
        let mut outer = Vec::with_capacity(64 + 20);
        for byte in normalized {
            inner.push(byte ^ 0x36);
            outer.push(byte ^ 0x5c);
        }
        inner.extend_from_slice(message);
        let inner_digest =
            ring::digest::digest(&ring::digest::SHA1_FOR_LEGACY_USE_ONLY, &inner);
        outer.extend_from_slice(inner_digest.as_ref());
        let outer_digest =
            ring::digest::digest(&ring::digest::SHA1_FOR_LEGACY_USE_ONLY, &outer);
        let mut output = [0u8; 20];
        output.copy_from_slice(outer_digest.as_ref());
        output
    }

    fn rust_totp_codes(secret: &str) -> Vec<String> {
        let key_bytes = decode_base32_rust(secret);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        let counter = now / 30;
        [-1i64, 0, 1]
            .iter()
            .map(|offset| {
                let message = (counter + offset) as u64;
                let digest = hmac_sha1_rust(&key_bytes, &message.to_be_bytes());
                let offset = (digest[digest.len() - 1] & 0x0f) as usize;
                let binary = ((digest[offset] as u32 & 0x7f) << 24)
                    | ((digest[offset + 1] as u32) << 16)
                    | ((digest[offset + 2] as u32) << 8)
                    | (digest[offset + 3] as u32);
                format!("{:06}", binary % 1_000_000)
            })
            .collect()
    }

    fn now_unix_secs() -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64
    }

    #[tokio::test]
    async fn legacy_cookie_login_probes_status_and_newapi_checkin_skips_post_when_already_checked() {
        struct CheckinState {
            quota: i64,
            checked: bool,
            login_calls: usize,
            checkin_posts: usize,
        }
        let violations = new_violations();
        let state = Arc::new(Mutex::new(CheckinState {
            quota: 1_000_000,
            checked: false,
            login_calls: 0,
            checkin_posts: 0,
        }));
        let host = MockHost::new({
            let violations = violations.clone();
            let state = state.clone();
            move |request| match (request.method.as_str(), request.path_without_query().as_str()) {
                ("GET", "/api/status") => MockResponse::ok(json!({
                    "success": true,
                    "data": {
                        "system_name": "New API",
                        "quota_per_unit": 1_000_000,
                        "password_login_enabled": true,
                        "password_login_encryption_enabled": false,
                        "turnstile_check": false,
                        "checkin_enabled": true
                    }
                })),
                ("POST", "/api/user/login") => {
                    let body = request.json();
                    expect_eq(&violations, "login username", body["username"].as_str(), Some("carol"));
                    expect_eq(&violations, "login password", body["password"].as_str(), Some("carol-pass"));
                    state.lock().unwrap().login_calls += 1;
                    MockResponse::ok(json!({"success": true, "data": {"id": 7, "username": "carol"}}))
                        .cookie("session=abc; Path=/; HttpOnly")
                }
                ("GET", "/api/user/self") => {
                    expect_header_contains(&violations, request, "cookie", "session=abc");
                    for name in ["new-api-user", "veloera-user", "x-api-user", "voapi-user", "user-id", "neo-api-user", "rix-api-user"] {
                        expect_header(&violations, request, name, "7");
                    }
                    let quota = state.lock().unwrap().quota;
                    MockResponse::ok(json!({
                        "success": true,
                        "data": {"id": 7, "username": "carol", "quota": quota, "used_quota": 0}
                    }))
                }
                ("GET", "/api/user/checkin") => {
                    expect_eq(&violations, "checkin status has month query", request.path().contains("month="), true);
                    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
                    let checked = state.lock().unwrap().checked;
                    if checked {
                        MockResponse::ok(json!({
                            "success": true,
                            "data": {
                                "enabled": true,
                                "stats": {
                                    "checked_in_today": true,
                                    "records": [{"checkin_date": today, "quota_awarded": 500000}]
                                }
                            }
                        }))
                    } else {
                        MockResponse::ok(json!({
                            "success": true,
                            "data": {"enabled": true, "stats": {"checked_in_today": false, "records": []}}
                        }))
                    }
                }
                ("POST", "/api/user/checkin") => {
                    expect_header_contains(&violations, request, "cookie", "session=abc");
                    expect_header(&violations, request, "new-api-user", "7");
                    let mut guard = state.lock().unwrap();
                    guard.checked = true;
                    guard.quota = 2_500_000;
                    guard.checkin_posts += 1;
                    MockResponse::ok(json!({
                        "success": true,
                        "message": "签到成功",
                        "data": {"quota_awarded": 500000}
                    }))
                }
                other => {
                    record_violation(&violations, format!("unexpected {other:?} {}", request.url));
                    MockResponse::text(404, "not found")
                }
            }
        });

        let mut form = password_form();
        form["username"] = json!("carol");
        form["password"] = json!("carol-pass");
        form["notifyPolicy"] = json!("always");

        let first = run_task_js(host.clone(), form.clone(), "schedule", None, None)
            .await
            .expect("first schedule run");
        assert_eq!(first["level"], "success");
        assert_eq!(first["status"]["account"], "carol · ID 7");
        assert_eq!(first["status"]["quota"], "$2.50");
        assert_eq!(first["status"]["todayCheckin"], "已签到 +$0.50");
        let first_message = first["message"].as_str().unwrap();
        assert!(
            first_message.contains("签到成功") && first_message.contains("剩余额度 $2.50"),
            "{first_message}"
        );
        assert_eq!(host.sleeps().len(), 0, "quota changed, no recheck sleep expected");
        assert_eq!(host.notifications().len(), 1);
        assert!(host.notifications()[0].0.contains("已签到 +$0.50"));
        assert!(host.notifications()[0].1.contains("签到成功"));
        let session = stored_session(&host);
        assert_eq!(session["mode"], "cookie");
        assert_eq!(session["cookie"], "session=abc");
        assert_eq!(session["userId"], "7");
        assert_eq!(session["username"], "carol");
        assert_eq!(session["baseUrl"], "https://site.example");
        {
            let guard = state.lock().unwrap();
            assert_eq!(guard.login_calls, 1);
            assert_eq!(guard.checkin_posts, 1);
        }

        let second = run_task_js(host.clone(), form.clone(), "schedule", None, None)
            .await
            .expect("second schedule run");
        assert_eq!(second["level"], "success");
        assert_eq!(second["status"]["account"], "carol · ID 7");
        assert_eq!(second["status"]["quota"], "$2.50");
        assert_eq!(second["status"]["todayCheckin"], "今日已签 +$0.50");
        let second_message = second["message"].as_str().unwrap();
        assert!(second_message.contains("今日已签到") && second_message.contains("额度无变化"), "{second_message}");
        {
            let guard = state.lock().unwrap();
            assert_eq!(guard.login_calls, 1, "cached cookie session must be reused");
            assert_eq!(guard.checkin_posts, 1, "already-checked day must not POST again");
        }
        assert_eq!(host.sleeps(), vec![1500.0], "unchanged quota triggers one delayed recheck");
        assert_eq!(host.notifications().len(), 2);
        assert_eq!(
            host.requests_matching("GET", "/api/user/checkin").len(),
            2,
            "one status read per schedule run"
        );
        expect_no_violations(&violations);
    }

    #[derive(Default)]
    struct DashboardState {
        serial: usize,
        verify_calls: usize,
        refresh_calls: usize,
        refresh_conflict: bool,
        logout_calls: usize,
        legacy_logout_calls: usize,
        logout_fails: bool,
        current_token: String,
        expected_sid: String,
        expected_refresh_cookie: String,
    }

    fn issue_dashboard_bundle(state: &mut DashboardState) -> MockResponse {
        state.serial += 1;
        let serial = state.serial;
        state.current_token = format!("tok-{serial}");
        state.expected_sid = format!("sid-{serial}");
        state.expected_refresh_cookie = format!("refresh_token=refresh-{serial}");
        let expires_at = now_unix_secs() + 3600;
        MockResponse::ok(json!({
            "success": true,
            "data": {
                "token_type": "Bearer",
                "access_token": state.current_token,
                "access_expires_at": expires_at,
                "session": {"sid": state.expected_sid, "current": true},
                "user": {"id": 12, "username": "alice"}
            }
        }))
        .cookie(&format!("refresh_token=refresh-{serial}; Path=/; HttpOnly"))
    }

    #[tokio::test]
    async fn dashboard_auth_bundle_handles_unified_2fa_refresh_logout_and_session_limits() {
        let violations = new_violations();
        let state = Arc::new(Mutex::new(DashboardState::default()));
        let host = MockHost::new({
            let violations = violations.clone();
            let state = state.clone();
            move |request| match (request.method.as_str(), request.path_without_query().as_str()) {
                ("GET", "/api/status") => MockResponse::ok(json!({
                    "success": true,
                    "data": {
                        "system_name": "New API",
                        "quota_per_unit": 500000,
                        "password_login_enabled": true,
                        "password_login_encryption_enabled": false,
                        "turnstile_check": false,
                        "checkin_enabled": true
                    }
                })),
                ("POST", "/api/user/login") => {
                    let body = request.json();
                    expect_eq(&violations, "login username", body["username"].as_str(), Some("alice"));
                    expect_eq(&violations, "login password", body["password"].as_str(), Some("alice-pass"));
                    MockResponse::ok(json!({
                        "success": true,
                        "data": {
                            "require_verification": true,
                            "flow_token": "flow-abc",
                            "methods": [
                                {"method": "2fa", "available": true},
                                {"method": "passkey", "available": false}
                            ]
                        }
                    }))
                }
                ("POST", "/api/user/login/verify") => {
                    let body = request.json();
                    expect_eq(&violations, "verify method", body["method"].as_str(), Some("2fa"));
                    expect_eq(&violations, "verify flow_token", body["flow_token"].as_str(), Some("flow-abc"));
                    let code = body["code"].as_str().unwrap_or("");
                    if !rust_totp_codes(TOTP_SECRET).iter().any(|candidate| candidate == code) {
                        record_violation(&violations, format!("unexpected TOTP code {code:?}"));
                    }
                    let mut guard = state.lock().unwrap();
                    guard.verify_calls += 1;
                    issue_dashboard_bundle(&mut guard)
                }
                ("GET", "/api/user/self") => {
                    let guard = state.lock().unwrap();
                    let expected_auth = format!("Bearer {}", guard.current_token);
                    if request.header("authorization") == Some(expected_auth.as_str()) {
                        for name in ["new-api-user", "veloera-user", "x-api-user", "voapi-user", "user-id", "neo-api-user", "rix-api-user"] {
                            expect_header(&violations, request, name, "12");
                        }
                        expect_header_contains(&violations, request, "cookie", &guard.expected_refresh_cookie);
                        MockResponse::ok(json!({
                            "success": true,
                            "data": {"id": 12, "username": "alice", "quota": 1000000, "used_quota": 50000}
                        }))
                    } else {
                        MockResponse::json(401, json!({"success": false, "message": "未登录"}))
                    }
                }
                ("POST", "/api/user/auth/refresh") => {
                    let (expected_cookie, conflict) = {
                        let guard = state.lock().unwrap();
                        (guard.expected_refresh_cookie.clone(), guard.refresh_conflict)
                    };
                    expect_header_contains(&violations, request, "cookie", &expected_cookie);
                    expect_no_header(&violations, request, "authorization");
                    let mut guard = state.lock().unwrap();
                    guard.refresh_calls += 1;
                    if conflict {
                        MockResponse::json(409, json!({"code": "SESSION_LIMIT", "message": "too many sessions"}))
                    } else {
                        issue_dashboard_bundle(&mut guard)
                    }
                }
                ("POST", "/api/user/auth/logout") => {
                    let (expected_token, expected_sid, expected_cookie, fails) = {
                        let guard = state.lock().unwrap();
                        (
                            format!("Bearer {}", guard.current_token),
                            guard.expected_sid.clone(),
                            guard.expected_refresh_cookie.clone(),
                            guard.logout_fails,
                        )
                    };
                    expect_header(&violations, request, "authorization", &expected_token);
                    expect_header(&violations, request, "x-auth-session", &expected_sid);
                    expect_header_contains(&violations, request, "cookie", &expected_cookie);
                    let mut guard = state.lock().unwrap();
                    guard.logout_calls += 1;
                    if fails {
                        MockResponse::json(500, json!({"success": false, "message": "logout failed"}))
                    } else {
                        MockResponse::ok(json!({"success": true}))
                    }
                }
                ("GET", "/api/user/logout") => {
                    let expected_cookie = state.lock().unwrap().expected_refresh_cookie.clone();
                    expect_header_contains(&violations, request, "cookie", &expected_cookie);
                    state.lock().unwrap().legacy_logout_calls += 1;
                    MockResponse::ok(json!({"success": true}))
                }
                ("GET", "/api/user/checkin") => {
                    expect_eq(&violations, "checkin status has month query", request.path().contains("month="), true);
                    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
                    MockResponse::ok(json!({
                        "success": true,
                        "data": {
                            "enabled": true,
                            "stats": {
                                "checked_in_today": true,
                                "records": [{"checkin_date": today, "quota_awarded": 250000}]
                            }
                        }
                    }))
                }
                other => {
                    record_violation(&violations, format!("unexpected {other:?} {}", request.url));
                    MockResponse::text(404, "not found")
                }
            }
        });

        let mut form = password_form();
        form["username"] = json!("alice");
        form["password"] = json!("alice-pass");
        form["totpSecret"] = json!(TOTP_SECRET);

        // A: unified 2FA verification issues a Dashboard AuthBundle.
        let login = run_task_js(host.clone(), form.clone(), "action", Some("test_login"), None)
            .await
            .expect("dashboard login");
        assert_eq!(login["level"], "success");
        let login_message = login["message"].as_str().unwrap();
        assert!(
            login_message.contains("登录成功") && login_message.contains("alice") && login_message.contains("ID: 12") && login_message.contains("$2.00"),
            "{login_message}"
        );
        {
            let guard = state.lock().unwrap();
            assert_eq!(guard.verify_calls, 1);
            assert_eq!(guard.serial, 1);
        }
        let session = stored_session(&host);
        assert_eq!(session["mode"], "dashboard");
        assert_eq!(session["accessToken"], "tok-1");
        assert_eq!(session["sessionId"], "sid-1");
        assert_eq!(session["userId"], "12");
        assert_eq!(session["username"], "alice");
        assert_eq!(session["refreshCookie"], "refresh_token=refresh-1");
        assert!(session["expiresAt"].as_f64().unwrap() > now_unix_secs() as f64);
        assert_eq!(
            host.requests_matching("POST", "/api/user/login/verify").len(),
            1
        );

        // B: a session close to expiry is refreshed before the profile call.
        let mut near = session.clone();
        near["expiresAt"] = json!(now_unix_secs() + 5);
        host.storage
            .lock()
            .unwrap()
            .insert("newapi_session_v1".to_string(), near.to_string());
        let status = run_task_js(host.clone(), form.clone(), "action", Some("check_status"), None)
            .await
            .expect("near-expiry refresh");
        assert_eq!(status["level"], "success");
        assert_eq!(status["status"]["account"], "alice · ID 12");
        assert_eq!(status["status"]["quota"], "$2.00");
        assert_eq!(status["status"]["todayCheckin"], "今日已签 +$0.50");
        assert_eq!(state.lock().unwrap().refresh_calls, 1);
        let session = stored_session(&host);
        assert_eq!(session["accessToken"], "tok-2");
        assert_eq!(session["sessionId"], "sid-2");
        assert_eq!(session["refreshCookie"], "refresh_token=refresh-2");

        // C: a 401 on /api/user/self triggers refresh instead of a full relogin.
        let mut expired = session.clone();
        expired["accessToken"] = json!("tok-expired");
        expired["expiresAt"] = json!(now_unix_secs() + 3600);
        host.storage
            .lock()
            .unwrap()
            .insert("newapi_session_v1".to_string(), expired.to_string());
        let status = run_task_js(host.clone(), form.clone(), "action", Some("check_status"), None)
            .await
            .expect("401 refresh");
        assert_eq!(status["status"]["todayCheckin"], "今日已签 +$0.50");
        assert_eq!(state.lock().unwrap().refresh_calls, 2);
        let session = stored_session(&host);
        assert_eq!(session["accessToken"], "tok-3");
        assert_eq!(session["sessionId"], "sid-3");
        assert_eq!(session["refreshCookie"], "refresh_token=refresh-3");

        // D: clear_session logs out the Dashboard session with X-Auth-Session.
        let cleared = run_task_js(host.clone(), form.clone(), "action", Some("clear_session"), None)
            .await
            .expect("dashboard logout");
        assert!(cleared["message"].as_str().unwrap().contains("已退出并清除"));
        assert_eq!(state.lock().unwrap().logout_calls, 1);
        assert_eq!(state.lock().unwrap().legacy_logout_calls, 0);
        assert!(host.storage_map().get("newapi_session_v1").is_none());

        // D2: when Dashboard logout fails the legacy logout endpoint is the fallback.
        {
            let mut guard = state.lock().unwrap();
            guard.logout_fails = true;
        }
        let fallback_session = json!({
            "authType": "password",
            "mode": "dashboard",
            "baseUrl": "https://site.example",
            "accessToken": "tok-3",
            "expiresAt": now_unix_secs() + 3600,
            "sessionId": "sid-3",
            "refreshCookie": "refresh_token=refresh-3",
            "userId": "12",
            "username": "alice",
            "updatedAt": 1
        });
        host.storage.lock().unwrap().insert(
            "newapi_session_v1".to_string(),
            fallback_session.to_string(),
        );
        let cleared = run_task_js(host.clone(), form.clone(), "action", Some("clear_session"), None)
            .await
            .expect("dashboard logout fallback");
        assert!(cleared["message"].as_str().unwrap().contains("已退出并清除"));
        {
            let guard = state.lock().unwrap();
            assert_eq!(guard.logout_calls, 2);
            assert_eq!(guard.legacy_logout_calls, 1);
        }
        assert!(host.storage_map().get("newapi_session_v1").is_none());

        // E: a 409 refresh conflict surfaces the session-limit guidance.
        {
            let mut guard = state.lock().unwrap();
            guard.refresh_conflict = true;
            guard.logout_fails = false;
        }
        let conflict_session = json!({
            "authType": "password",
            "mode": "dashboard",
            "baseUrl": "https://site.example",
            "accessToken": "tok-3",
            "expiresAt": now_unix_secs() + 5,
            "sessionId": "sid-3",
            "refreshCookie": "refresh_token=refresh-3",
            "userId": "12",
            "username": "alice",
            "updatedAt": 1
        });
        host.storage.lock().unwrap().insert(
            "newapi_session_v1".to_string(),
            conflict_session.to_string(),
        );
        let error = run_task_js(host.clone(), form.clone(), "action", Some("check_status"), None)
            .await
            .expect_err("409 refresh must surface");
        assert!(
            error.contains("409") && error.contains("会话数可能已达上限"),
            "{error}"
        );
        expect_no_violations(&violations);
    }

    #[tokio::test]
    async fn dashboard_login_requires_totp_secret_and_rejects_passkey_only_or_malformed_bundles() {
        let mode = Arc::new(Mutex::new("passkey".to_string()));
        let host = MockHost::new({
            let mode = mode.clone();
            move |request| match (request.method.as_str(), request.path_without_query().as_str()) {
                ("GET", "/api/status") => MockResponse::ok(json!({
                    "success": true,
                    "data": {
                        "quota_per_unit": 500000,
                        "password_login_enabled": true,
                        "password_login_encryption_enabled": false,
                        "turnstile_check": false
                    }
                })),
                ("POST", "/api/user/login") => match mode.lock().unwrap().as_str() {
                    "passkey" => MockResponse::ok(json!({
                        "success": true,
                        "data": {
                            "require_verification": true,
                            "flow_token": "flow-1",
                            "methods": [
                                {"method": "passkey", "available": true},
                                {"method": "2fa", "available": false}
                            ]
                        }
                    })),
                    "need-secret" => MockResponse::ok(json!({
                        "success": true,
                        "data": {
                            "require_verification": true,
                            "flow_token": "flow-1",
                            "methods": [{"method": "2fa", "available": true}]
                        }
                    })),
                    "legacy-need-secret" => MockResponse::ok(json!({
                        "success": true,
                        "data": {"require_2fa": true, "flow_token": "flow-legacy"}
                    })),
                    "malformed" => MockResponse::ok(json!({
                        "success": true,
                        "data": {
                            "token_type": "Bearer",
                            "access_token": "tok",
                            "access_expires_at": 4_102_444_800u64,
                            "session": {"sid": "sid-1", "current": false},
                            "user": {"id": 1, "username": "alice"}
                        }
                    })),
                    other => MockResponse::text(500, other),
                },
                other => {
                    let _ = other;
                    MockResponse::text(404, "not found")
                }
            }
        });
        let mut form = password_form();
        form["username"] = json!("alice");
        form["password"] = json!("alice-pass");

        let error = run_task_js(host.clone(), form.clone(), "action", Some("test_login"), None)
            .await
            .expect_err("passkey-only login must fail");
        assert!(
            error.contains("Passkey") && error.contains("访问令牌") && error.contains("浏览器 Cookie"),
            "{error}"
        );

        *mode.lock().unwrap() = "need-secret".to_string();
        let error = run_task_js(host.clone(), form.clone(), "action", Some("test_login"), None)
            .await
            .expect_err("missing TOTP secret must fail");
        assert!(error.contains("2FA TOTP 密钥"), "{error}");

        *mode.lock().unwrap() = "legacy-need-secret".to_string();
        let error = run_task_js(host.clone(), form.clone(), "action", Some("test_login"), None)
            .await
            .expect_err("legacy 2FA without secret must fail");
        assert!(error.contains("2FA TOTP 密钥"), "{error}");

        *mode.lock().unwrap() = "malformed".to_string();
        let error = run_task_js(host.clone(), form.clone(), "action", Some("test_login"), None)
            .await
            .expect_err("malformed bundle must fail");
        assert!(error.contains("Dashboard 会话信息不完整"), "{error}");
    }

    #[tokio::test]
    async fn legacy_two_factor_login_posts_to_login_2fa_and_keeps_cookie_session() {
        let violations = new_violations();
        let host = MockHost::new({
            let violations = violations.clone();
            move |request| match (request.method.as_str(), request.path_without_query().as_str()) {
                ("GET", "/api/status") => MockResponse::ok(json!({
                    "success": true,
                    "data": {
                        "system_name": "New API",
                        "quota_per_unit": 500000,
                        "password_login_enabled": true,
                        "password_login_encryption_enabled": false,
                        "turnstile_check": false
                    }
                })),
                ("POST", "/api/user/login") => MockResponse::ok(json!({
                    "success": true,
                    "data": {"require_2fa": true, "flow_token": "legacy-flow"}
                })),
                ("POST", "/api/user/login/2fa") => {
                    let body = request.json();
                    let code = body["code"].as_str().unwrap_or("");
                    if !rust_totp_codes(TOTP_SECRET).iter().any(|candidate| candidate == code) {
                        record_violation(&violations, format!("unexpected legacy TOTP code {code:?}"));
                    }
                    expect_eq(&violations, "legacy 2fa flow_token", body["flow_token"].as_str(), Some("legacy-flow"));
                    expect_eq(&violations, "legacy 2fa must not send method", body.get("method").is_none(), true);
                    MockResponse::ok(json!({"success": true, "data": {"id": 21, "username": "legacy-user"}}))
                        .cookie("session=legacy; Path=/")
                }
                ("GET", "/api/user/self") => {
                    expect_header_contains(&violations, request, "cookie", "session=legacy");
                    expect_header(&violations, request, "new-api-user", "21");
                    MockResponse::ok(json!({
                        "success": true,
                        "data": {"id": 21, "username": "legacy-user", "quota": 500000, "used_quota": 0}
                    }))
                }
                other => {
                    record_violation(&violations, format!("unexpected {other:?} {}", request.url));
                    MockResponse::text(404, "not found")
                }
            }
        });
        let mut form = password_form();
        form["username"] = json!("legacy-user");
        form["password"] = json!("legacy-pass");
        form["totpSecret"] = json!(TOTP_SECRET);
        let result = run_task_js(host.clone(), form, "action", Some("test_login"), None)
            .await
            .expect("legacy 2FA login");
        assert_eq!(result["level"], "success");
        assert!(result["message"].as_str().unwrap().contains("登录成功"));
        let session = stored_session(&host);
        assert_eq!(session["mode"], "cookie");
        assert_eq!(session["cookie"], "session=legacy");
        assert_eq!(session["userId"], "21");
        assert_eq!(session["username"], "legacy-user");
        expect_no_violations(&violations);
    }

    #[tokio::test]
    async fn veloera_token_mode_uses_check_in_status_and_fans_out_veloera_user_header() {
        struct VeloeraState {
            quota: i64,
            checked: bool,
            checkin_posts: usize,
        }
        let violations = new_violations();
        let state = Arc::new(Mutex::new(VeloeraState {
            quota: 2_000_000,
            checked: false,
            checkin_posts: 0,
        }));
        let host = MockHost::new({
            let violations = violations.clone();
            let state = state.clone();
            move |request| match (request.method.as_str(), request.path_without_query().as_str()) {
                ("GET", "/api/status") => MockResponse::ok(json!({
                    "success": true,
                    "data": {
                        "system_name": "Veloera",
                        "quota_per_unit": 500000,
                        "check_in_enabled": true
                    }
                })),
                ("GET", "/api/user/self") => {
                    expect_header(&violations, request, "authorization", "Bearer tok-velo");
                    expect_header(&violations, request, "veloera-user", "88");
                    expect_header(&violations, request, "new-api-user", "88");
                    expect_header(&violations, request, "x-api-user", "88");
                    expect_header(&violations, request, "voapi-user", "88");
                    expect_header(&violations, request, "user-id", "88");
                    expect_header(&violations, request, "neo-api-user", "88");
                    expect_header(&violations, request, "rix-api-user", "88");
                    let quota = state.lock().unwrap().quota;
                    MockResponse::ok(json!({
                        "success": true,
                        "data": {"id": 88, "username": "velo-user", "quota": quota, "used_quota": 0}
                    }))
                }
                ("GET", "/api/user/check_in_status") => {
                    expect_header(&violations, request, "authorization", "Bearer tok-velo");
                    expect_header(&violations, request, "veloera-user", "88");
                    let checked = state.lock().unwrap().checked;
                    MockResponse::ok(json!({
                        "success": true,
                        "data": {"can_check_in": !checked}
                    }))
                }
                ("POST", "/api/user/check_in") => {
                    expect_header(&violations, request, "authorization", "Bearer tok-velo");
                    expect_header(&violations, request, "veloera-user", "88");
                    let mut guard = state.lock().unwrap();
                    guard.checked = true;
                    guard.quota += 100_000;
                    guard.checkin_posts += 1;
                    MockResponse::ok(json!({
                        "success": true,
                        "message": "签到成功",
                        "data": {"quota": 100000}
                    }))
                }
                other => {
                    record_violation(&violations, format!("unexpected {other:?} {}", request.url));
                    MockResponse::text(404, "not found")
                }
            }
        });
        let mut form = base_form("token");
        form["accessToken"] = json!("tok-velo");
        form["userId"] = json!("88");

        let first = run_task_js(host.clone(), form.clone(), "schedule", None, None)
            .await
            .expect("veloera first run");
        assert_eq!(first["level"], "success");
        assert_eq!(first["status"]["account"], "velo-user · ID 88");
        assert_eq!(first["status"]["quota"], "$4.20 (+$0.20)");
        assert_eq!(first["status"]["todayCheckin"], "签到 +$0.20");
        assert!(first["message"].as_str().unwrap().contains("签到成功"));
        assert_eq!(state.lock().unwrap().checkin_posts, 1);
        assert!(host.sleeps().is_empty(), "quota increased so no recheck sleep");
        assert!(host.notifications().is_empty(), "on_error policy stays silent on success");

        let second = run_task_js(host.clone(), form.clone(), "schedule", None, None)
            .await
            .expect("veloera second run");
        assert_eq!(second["status"]["account"], "velo-user · ID 88");
        assert_eq!(second["status"]["quota"], "$4.20");
        assert_eq!(second["status"]["todayCheckin"], "今日已签");
        assert_eq!(state.lock().unwrap().checkin_posts, 1, "can_check_in=false skips POST");
        assert_eq!(host.sleeps(), vec![1500.0]);
        assert_eq!(
            host.requests_matching("POST", "/api/user/check_in").len(),
            1
        );
        expect_no_violations(&violations);

        // check_in_enabled=false is a terminal disabled signal for token auth.
        let disabled_host = MockHost::new(|request| match (request.method.as_str(), request.path_without_query().as_str()) {
            ("GET", "/api/status") => MockResponse::ok(json!({
                "success": true,
                "data": {"system_name": "Veloera", "quota_per_unit": 500000, "check_in_enabled": false}
            })),
            ("GET", "/api/user/self") => MockResponse::ok(json!({
                "success": true,
                "data": {"id": 88, "username": "velo-user", "quota": 2000000, "used_quota": 0}
            })),
            other => {
                let _ = other;
                MockResponse::text(404, "not found")
            }
        });
        let error = run_task_js(disabled_host.clone(), form, "schedule", None, None)
            .await
            .expect_err("disabled check-in must fail for token auth");
        assert!(
            error.contains("已关闭签到功能") && error.contains("仅保活"),
            "{error}"
        );
        assert!(disabled_host
            .requests_matching("GET", "/api/user/check_in_status")
            .is_empty());
        assert!(disabled_host
            .requests_matching("POST", "/api/user/check_in")
            .is_empty());
        assert_eq!(disabled_host.notifications().len(), 1, "on_error notifies once");
        assert!(disabled_host.notifications()[0].0.contains("执行失败"));
    }

    #[tokio::test]
    async fn anyrouter_uses_sign_in_endpoint_with_xhr_header_and_accepts_legacy_success_shapes() {
        let build_host = |mode: &'static str, before: i64, after: i64| {
            let violations = new_violations();
            let state = Arc::new(Mutex::new(before));
            let host = MockHost::new({
                let violations = violations.clone();
                let state = state.clone();
                move |request| match (request.method.as_str(), request.path_without_query().as_str()) {
                    ("GET", "/api/status") => MockResponse::ok(json!({
                        "success": true,
                        "data": {"system_name": "AnyRouter", "quota_per_unit": 500000}
                    })),
                    ("GET", "/api/user/self") => {
                        expect_header_contains(&violations, request, "cookie", "session=ar-cookie");
                        expect_header(&violations, request, "new-api-user", "55");
                        expect_header(&violations, request, "x-api-user", "55");
                        expect_header(&violations, request, "rix-api-user", "55");
                        let quota = *state.lock().unwrap();
                        MockResponse::ok(json!({
                            "success": true,
                            "data": {"id": 55, "username": "any-user", "quota": quota, "used_quota": 0}
                        }))
                    }
                    ("POST", "/api/user/sign_in") => {
                        expect_header(&violations, request, "x-requested-with", "XMLHttpRequest");
                        expect_header_contains(&violations, request, "cookie", "session=ar-cookie");
                        expect_header(&violations, request, "new-api-user", "55");
                        expect_eq(&violations, "sign_in body", request.json(), json!({}));
                        *state.lock().unwrap() = after;
                        match mode {
                            "ret" => MockResponse::ok(json!({"ret": 1, "msg": "签到成功"})),
                            "code" => MockResponse::ok(json!({"code": 0, "message": "签到成功"})),
                            "already" => MockResponse::ok(json!({"success": false, "message": "今天已经签到"})),
                            other => MockResponse::text(500, other),
                        }
                    }
                    other => {
                        record_violation(&violations, format!("unexpected {other:?} {}", request.url));
                        MockResponse::text(404, "not found")
                    }
                }
            });
            (host, violations)
        };
        let mut form = base_form("cookie");
        form["cookie"] = json!("session=ar-cookie");
        form["cookieUserId"] = json!("55");

        // ret=1 / msg with unchanged balance: success + delayed recheck.
        let (host, violations) = build_host("ret", 2_000_000, 2_000_000);
        let result = run_task_js(host.clone(), form.clone(), "schedule", None, None)
            .await
            .expect("anyrouter ret=1");
        assert_eq!(result["level"], "success");
        assert_eq!(result["status"]["todayCheckin"], "签到成功");
        assert_eq!(result["status"]["quota"], "$4.00");
        assert_eq!(result["status"]["account"], "any-user · ID 55");
        assert!(result["message"].as_str().unwrap().contains("签到成功"));
        assert_eq!(host.sleeps(), vec![1500.0]);
        assert_eq!(host.requests_matching("POST", "/api/user/sign_in").len(), 1);
        expect_no_violations(&violations);

        // code=0 / message with a balance increase: reward is reflected from the delta.
        let (host, violations) = build_host("code", 2_000_000, 2_150_000);
        let result = run_task_js(host.clone(), form.clone(), "schedule", None, None)
            .await
            .expect("anyrouter code=0");
        assert_eq!(result["status"]["todayCheckin"], "签到 +$0.30");
        assert_eq!(result["status"]["quota"], "$4.30 (+$0.30)");
        assert!(host.sleeps().is_empty());
        expect_no_violations(&violations);

        // success=false with an already-checked message is treated as already checked.
        let (host, violations) = build_host("already", 2_000_000, 2_000_000);
        let result = run_task_js(host.clone(), form.clone(), "schedule", None, None)
            .await
            .expect("anyrouter already");
        assert_eq!(result["level"], "success");
        assert_eq!(result["status"]["todayCheckin"], "今日已签");
        assert!(result["message"].as_str().unwrap().contains("今天已经签到"));
        assert_eq!(host.sleeps(), vec![1500.0]);
        expect_no_violations(&violations);
    }

    #[tokio::test]
    async fn wong_uses_checkin_get_post_and_handles_checked_in_and_disabled_states() {
        struct WongState {
            quota: i64,
            checked: bool,
            checkin_posts: usize,
        }
        let violations = new_violations();
        let state = Arc::new(Mutex::new(WongState {
            quota: 2_000_000,
            checked: false,
            checkin_posts: 0,
        }));
        let host = MockHost::new({
            let violations = violations.clone();
            let state = state.clone();
            move |request| match (request.method.as_str(), request.path_without_query().as_str()) {
                ("GET", "/api/status") => MockResponse::ok(json!({
                    "success": true,
                    "data": {"system_name": "WONG公益站", "quota_per_unit": 500000}
                })),
                ("GET", "/api/user/self") => {
                    expect_header_contains(&violations, request, "cookie", "session=wong");
                    expect_header(&violations, request, "new-api-user", "33");
                    expect_header(&violations, request, "veloera-user", "33");
                    let quota = state.lock().unwrap().quota;
                    MockResponse::ok(json!({
                        "success": true,
                        "data": {"id": 33, "username": "wong-user", "quota": quota, "used_quota": 0}
                    }))
                }
                ("GET", "/api/user/checkin") => {
                    expect_eq(&violations, "wong GET must not send month query", request.path().contains('?'), false);
                    expect_header_contains(&violations, request, "cookie", "session=wong");
                    expect_header(&violations, request, "new-api-user", "33");
                    let checked = state.lock().unwrap().checked;
                    MockResponse::ok(json!({
                        "success": true,
                        "data": {"enabled": true, "checked_in": checked}
                    }))
                }
                ("POST", "/api/user/checkin") => {
                    expect_header_contains(&violations, request, "cookie", "session=wong");
                    expect_header(&violations, request, "new-api-user", "33");
                    let mut guard = state.lock().unwrap();
                    guard.checked = true;
                    guard.checkin_posts += 1;
                    if guard.checkin_posts == 1 {
                        guard.quota += 150_000;
                    }
                    MockResponse::ok(json!({
                        "success": true,
                        "message": "签到成功",
                        "data": {"quota": 150000}
                    }))
                }
                other => {
                    record_violation(&violations, format!("unexpected {other:?} {}", request.url));
                    MockResponse::text(404, "not found")
                }
            }
        });
        let mut form = base_form("cookie");
        form["cookie"] = json!("session=wong");
        form["cookieUserId"] = json!("33");

        let first = run_task_js(host.clone(), form.clone(), "schedule", None, None)
            .await
            .expect("wong first run");
        assert_eq!(first["status"]["account"], "wong-user · ID 33");
        assert_eq!(first["status"]["quota"], "$4.30 (+$0.30)");
        assert_eq!(first["status"]["todayCheckin"], "签到 +$0.30");
        assert_eq!(state.lock().unwrap().checkin_posts, 1);

        let second = run_task_js(host.clone(), form.clone(), "schedule", None, None)
            .await
            .expect("wong second run");
        assert_eq!(second["status"]["quota"], "$4.30");
        assert_eq!(second["status"]["todayCheckin"], "今日已签");
        assert_eq!(state.lock().unwrap().checkin_posts, 1, "checked_in=true skips POST");
        assert_eq!(host.sleeps(), vec![1500.0]);

        // Reset checked_in while the balance stays flat: reward text still surfaces from POST data.quota.
        {
            let mut guard = state.lock().unwrap();
            guard.checked = false;
            guard.quota = 2_150_000;
        }
        let third = run_task_js(host.clone(), form.clone(), "schedule", None, None)
            .await
            .expect("wong third run");
        assert_eq!(third["status"]["quota"], "$4.30");
        assert_eq!(third["status"]["todayCheckin"], "已签到 +$0.30");
        assert_eq!(state.lock().unwrap().checkin_posts, 2);
        assert_eq!(host.sleeps(), vec![1500.0, 1500.0]);
        expect_no_violations(&violations);

        // data.enabled=false is treated as check-in disabled.
        let disabled_host = MockHost::new(|request| match (request.method.as_str(), request.path_without_query().as_str()) {
            ("GET", "/api/status") => MockResponse::ok(json!({
                "success": true,
                "data": {"system_name": "WONG公益站", "quota_per_unit": 500000}
            })),
            ("GET", "/api/user/self") => MockResponse::ok(json!({
                "success": true,
                "data": {"id": 33, "username": "wong-user", "quota": 2000000, "used_quota": 0}
            })),
            ("GET", "/api/user/checkin") => MockResponse::ok(json!({
                "success": true,
                "data": {"enabled": false, "checked_in": false}
            })),
            other => {
                let _ = other;
                MockResponse::text(404, "not found")
            }
        });
        let error = run_task_js(disabled_host.clone(), form, "schedule", None, None)
            .await
            .expect_err("disabled wong check-in must fail for cookie auth");
        assert!(
            error.contains("已关闭签到功能") && error.contains("仅保活"),
            "{error}"
        );
        assert!(disabled_host
            .requests_matching("POST", "/api/user/checkin")
            .is_empty());
    }

    #[tokio::test]
    async fn failed_post_reads_back_checkin_state_and_confirms_success() {
        struct ReadbackState {
            quota: i64,
            checked: bool,
            checkin_posts: usize,
        }
        let violations = new_violations();
        let state = Arc::new(Mutex::new(ReadbackState {
            quota: 1_000_000,
            checked: false,
            checkin_posts: 0,
        }));
        let today = chrono::Local::now().format("%Y-%m-%d").to_string();
        let host = MockHost::new({
            let violations = violations.clone();
            let state = state.clone();
            let today = today.clone();
            move |request| match (request.method.as_str(), request.path_without_query().as_str()) {
                ("GET", "/api/status") => MockResponse::ok(json!({
                    "success": true,
                    "data": {"system_name": "New API", "quota_per_unit": 500000, "checkin_enabled": true}
                })),
                ("GET", "/api/user/self") => {
                    expect_header_contains(&violations, request, "cookie", "session=rb");
                    expect_header(&violations, request, "new-api-user", "9");
                    let quota = state.lock().unwrap().quota;
                    MockResponse::ok(json!({
                        "success": true,
                        "data": {"id": 9, "username": "reader", "quota": quota, "used_quota": 0}
                    }))
                }
                ("GET", "/api/user/checkin") => {
                    expect_eq(&violations, "readback GET has month query", request.path().contains("month="), true);
                    expect_header_contains(&violations, request, "cookie", "session=rb");
                    let checked = state.lock().unwrap().checked;
                    if checked {
                        MockResponse::ok(json!({
                            "success": true,
                            "data": {
                                "enabled": true,
                                "stats": {
                                    "checked_in_today": true,
                                    "records": [{"checkin_date": today, "quota_awarded": 100000}]
                                }
                            }
                        }))
                    } else {
                        MockResponse::ok(json!({
                            "success": true,
                            "data": {"enabled": true, "stats": {"checked_in_today": false, "records": []}}
                        }))
                    }
                }
                ("POST", "/api/user/checkin") => {
                    expect_header_contains(&violations, request, "cookie", "session=rb");
                    let mut guard = state.lock().unwrap();
                    guard.checked = true;
                    guard.quota += 100_000;
                    guard.checkin_posts += 1;
                    MockResponse::ok(json!({"success": false, "message": "系统繁忙，请稍后重试"}))
                }
                other => {
                    record_violation(&violations, format!("unexpected {other:?} {}", request.url));
                    MockResponse::text(404, "not found")
                }
            }
        });
        let mut form = base_form("cookie");
        form["cookie"] = json!("session=rb");
        form["cookieUserId"] = json!("9");

        let result = run_task_js(host.clone(), form, "schedule", None, None)
            .await
            .expect("readback confirms success");
        assert_eq!(result["level"], "success");
        let message = result["message"].as_str().unwrap();
        assert!(message.contains("签到成功（已回读确认）"), "{message}");
        assert_eq!(result["status"]["account"], "reader · ID 9");
        assert_eq!(result["status"]["quota"], "$2.20 (+$0.20)");
        assert_eq!(result["status"]["todayCheckin"], "签到 +$0.20");
        assert_eq!(host.requests_matching("GET", "/api/user/checkin").len(), 2);
        assert_eq!(host.requests_matching("POST", "/api/user/checkin").len(), 1);
        assert!(host.sleeps().is_empty());
        assert!(host.notifications().is_empty());
        expect_no_violations(&violations);

        // A Turnstile rejection is terminal and must not be masked by a readback.
        let turnstile_violations = new_violations();
        let turnstile_host = MockHost::new({
            let violations = turnstile_violations.clone();
            move |request| match (request.method.as_str(), request.path_without_query().as_str()) {
                ("GET", "/api/status") => MockResponse::ok(json!({
                    "success": true,
                    "data": {"system_name": "New API", "quota_per_unit": 500000, "checkin_enabled": true}
                })),
                ("GET", "/api/user/self") => MockResponse::ok(json!({
                    "success": true,
                    "data": {"id": 9, "username": "reader", "quota": 1000000, "used_quota": 0}
                })),
                ("GET", "/api/user/checkin") => MockResponse::ok(json!({
                    "success": true,
                    "data": {"enabled": true, "stats": {"checked_in_today": false, "records": []}}
                })),
                ("POST", "/api/user/checkin") => {
                    expect_header_contains(&violations, request, "cookie", "session=rb");
                    MockResponse::ok(json!({"success": false, "message": "Turnstile token 为空"}))
                }
                other => {
                    record_violation(&violations, format!("unexpected {other:?} {}", request.url));
                    MockResponse::text(404, "not found")
                }
            }
        });
        let mut form = base_form("cookie");
        form["cookie"] = json!("session=rb");
        form["cookieUserId"] = json!("9");
        let error = run_task_js(turnstile_host.clone(), form, "schedule", None, None)
            .await
            .expect_err("turnstile is terminal");
        assert!(
            error.contains("Turnstile") && error.contains("访问令牌") && error.contains("浏览器 Cookie"),
            "{error}"
        );
        assert_eq!(turnstile_host.requests_matching("GET", "/api/user/checkin").len(), 1);
        assert_eq!(turnstile_host.requests_matching("POST", "/api/user/checkin").len(), 1);
        assert_eq!(turnstile_host.notifications().len(), 1);
        assert!(turnstile_host.notifications()[0].0.contains("执行失败"));
        assert!(turnstile_host.notifications()[0].1.contains("Turnstile"));
        expect_no_violations(&turnstile_violations);
    }

    #[tokio::test]
    async fn user_id_headers_fan_out_across_the_api_family_and_rix_only_for_numeric_ids() {
        let build_host = |user_id: &'static str, expect_rix: bool| {
            let violations = new_violations();
            let host = MockHost::new({
                let violations = violations.clone();
                move |request| match (request.method.as_str(), request.path_without_query().as_str()) {
                    ("GET", "/api/status") => MockResponse::ok(json!({
                        "success": true,
                        "data": {"quota_per_unit": 500000}
                    })),
                    ("GET", "/api/user/self") => {
                        expect_header(&violations, request, "authorization", "Bearer tok-header");
                        for name in ["new-api-user", "veloera-user", "x-api-user", "voapi-user", "user-id", "neo-api-user"] {
                            expect_header(&violations, request, name, user_id);
                        }
                        if expect_rix {
                            expect_header(&violations, request, "rix-api-user", user_id);
                        } else {
                            expect_no_header(&violations, request, "rix-api-user");
                        }
                        let id_value = if expect_rix { json!(42) } else { json!(user_id) };
                        let username = if expect_rix { "num-user" } else { "alpha-user" };
                        MockResponse::ok(json!({
                            "success": true,
                            "data": {"id": id_value, "username": username, "quota": 500000, "used_quota": 0}
                        }))
                    }
                    other => {
                        record_violation(&violations, format!("unexpected {other:?} {}", request.url));
                        MockResponse::text(404, "not found")
                    }
                }
            });
            (host, violations)
        };

        let mut numeric_form = base_form("token");
        numeric_form["accessToken"] = json!("tok-header");
        numeric_form["userId"] = json!("42");
        let (host, violations) = build_host("42", true);
        let result = run_task_js(host, numeric_form, "action", Some("test_login"), None)
            .await
            .expect("numeric id token login");
        assert_eq!(result["level"], "success");
        assert_eq!(result["status"]["account"], "num-user · ID 42");
        assert_eq!(result["status"]["quota"], "$1.00");
        expect_no_violations(&violations);

        let mut alpha_form = base_form("token");
        alpha_form["accessToken"] = json!("tok-header");
        alpha_form["userId"] = json!("alice");
        let (host, violations) = build_host("alice", false);
        let result = run_task_js(host, alpha_form, "action", Some("test_login"), None)
            .await
            .expect("non-numeric id token login");
        assert_eq!(result["level"], "success");
        assert_eq!(result["status"]["account"], "alpha-user · ID alice");
        expect_no_violations(&violations);
    }

    #[tokio::test]
    async fn missing_checkin_endpoints_fall_back_to_relogin_for_password_mode() {
        let build_host = |disabled: bool| {
            let violations = new_violations();
            let counters = Arc::new(Mutex::new((0usize, 0usize)));
            let status_data = if disabled {
                json!({"system_name": "New API", "quota_per_unit": 500000, "checkin_enabled": false})
            } else {
                json!({"system_name": "New API", "quota_per_unit": 500000, "checkin_enabled": true})
            };
            let status_body = json!({"success": true, "data": status_data});
            let host = MockHost::new({
                let violations = violations.clone();
                let counters = counters.clone();
                move |request| match (request.method.as_str(), request.path_without_query().as_str()) {
                    ("GET", "/api/status") => MockResponse::ok(status_body.clone()),
                    ("GET", "/api/user/self") => {
                        let cookie = request.header("cookie").unwrap_or("");
                        if cookie.contains("session=new") {
                            expect_header(&violations, request, "new-api-user", "5");
                            expect_header(&violations, request, "veloera-user", "5");
                            MockResponse::ok(json!({
                                "success": true,
                                "data": {"id": 5, "username": "dave", "quota": 1500000, "used_quota": 0}
                            }))
                        } else if cookie.contains("session=old") {
                            expect_header(&violations, request, "new-api-user", "5");
                            MockResponse::ok(json!({
                                "success": true,
                                "data": {"id": 5, "username": "dave", "quota": 1000000, "used_quota": 0}
                            }))
                        } else {
                            MockResponse::json(401, json!({"success": false, "message": "未登录"}))
                        }
                    }
                    ("GET", "/api/user/logout") => {
                        expect_header_contains(&violations, request, "cookie", "session=old");
                        counters.lock().unwrap().0 += 1;
                        MockResponse::ok(json!({"success": true}))
                    }
                    ("POST", "/api/user/login") => {
                        let body = request.json();
                        expect_eq(&violations, "login username", body["username"].as_str(), Some("dave"));
                        expect_eq(&violations, "login password", body["password"].as_str(), Some("dave-pass"));
                        counters.lock().unwrap().1 += 1;
                        MockResponse::ok(json!({"success": true, "data": {"id": 5, "username": "dave"}}))
                            .cookie("session=new; Path=/")
                    }
                    ("GET", "/api/user/checkin")
                    | ("POST", "/api/user/checkin")
                    | ("GET", "/api/user/check_in_status")
                    | ("POST", "/api/user/sign_in")
                    | ("POST", "/api/user/check_in") => {
                        if disabled {
                            record_violation(
                                &violations,
                                format!("disabled status must skip check-in probes: {} {}", request.method, request.path()),
                            );
                        }
                        MockResponse::text(404, "not found")
                    }
                    other => {
                        record_violation(&violations, format!("unexpected {other:?} {}", request.url));
                        MockResponse::text(404, "not found")
                    }
                }
            });
            (host, violations, counters)
        };
        let seed_session = |host: &MockHost| {
            let seed = json!({
                "authType": "password",
                "mode": "cookie",
                "baseUrl": "https://site.example",
                "cookie": "session=old",
                "userId": "5",
                "username": "dave",
                "updatedAt": 1
            });
            host.storage
                .lock()
                .unwrap()
                .insert("newapi_session_v1".to_string(), seed.to_string());
        };
        let mut form = password_form();
        form["username"] = json!("dave");
        form["password"] = json!("dave-pass");

        // All check-in candidates return 404: password mode relogs and measures the login reward.
        let (host, violations, counters) = build_host(false);
        seed_session(&host);
        let result = run_task_js(host.clone(), form.clone(), "schedule", None, None)
            .await
            .expect("relogin fallback");
        assert_eq!(result["level"], "success");
        assert_eq!(result["status"]["account"], "dave · ID 5");
        assert_eq!(result["status"]["quota"], "$3.00 (+$1.00)");
        assert_eq!(result["status"]["todayCheckin"], "重登 +$1.00");
        let message = result["message"].as_str().unwrap();
        assert!(
            message.contains("未检测到独立签到接口") && message.contains("+$1.00") && message.contains("剩余额度 $3.00"),
            "{message}"
        );
        assert_eq!(*counters.lock().unwrap(), (1, 1));
        let session = stored_session(&host);
        assert_eq!(session["cookie"], "session=new");
        assert_eq!(session["userId"], "5");
        assert_eq!(session["username"], "dave");
        assert!(host.notifications().is_empty(), "on_error policy stays silent on success");
        assert!(host.sleeps().is_empty(), "balance changed so no recheck sleep");
        assert_eq!(host.requests_matching("GET", "/api/user/checkin").len(), 2);
        assert_eq!(host.requests_matching("POST", "/api/user/checkin").len(), 1);
        assert_eq!(host.requests_matching("GET", "/api/user/check_in_status").len(), 1);
        assert_eq!(host.requests_matching("POST", "/api/user/sign_in").len(), 1);
        assert_eq!(host.requests_matching("POST", "/api/user/check_in").len(), 1);
        expect_no_violations(&violations);

        // An explicit checkin_enabled=false skips the probe and relogs directly.
        let (host, violations, counters) = build_host(true);
        seed_session(&host);
        let result = run_task_js(host.clone(), form, "schedule", None, None)
            .await
            .expect("disabled relogin fallback");
        assert_eq!(result["level"], "success");
        assert_eq!(result["status"]["account"], "dave · ID 5");
        assert_eq!(result["status"]["quota"], "$3.00 (+$1.00)");
        assert_eq!(result["status"]["todayCheckin"], "重登 +$1.00");
        let message = result["message"].as_str().unwrap();
        assert!(
            message.contains("站点已关闭签到功能") && message.contains("+$1.00"),
            "{message}"
        );
        assert_eq!(*counters.lock().unwrap(), (1, 1));
        assert_eq!(stored_session(&host)["cookie"], "session=new");
        assert!(host.requests_matching("GET", "/api/user/checkin").is_empty());
        assert!(host.requests_matching("POST", "/api/user/checkin").is_empty());
        assert!(host.requests_matching("GET", "/api/user/check_in_status").is_empty());
        assert!(host.requests_matching("POST", "/api/user/sign_in").is_empty());
        assert!(host.requests_matching("POST", "/api/user/check_in").is_empty());
        expect_no_violations(&violations);
    }

    #[tokio::test]
    async fn notify_policies_control_schedule_notifications() {
        let build_host = |sign_in_ok: bool, quota_after: i64| {
            let state = Arc::new(Mutex::new(500_000i64));
            let quota_after = if sign_in_ok { quota_after } else { 500_000 };
            MockHost::new(move |request| match (request.method.as_str(), request.path_without_query().as_str()) {
                ("GET", "/api/status") => MockResponse::ok(json!({
                    "success": true,
                    "data": {"system_name": "AnyRouter", "quota_per_unit": 500000}
                })),
                ("GET", "/api/user/self") => {
                    let quota = *state.lock().unwrap();
                    MockResponse::ok(json!({
                        "success": true,
                        "data": {"id": 31, "username": "notify-user", "quota": quota, "used_quota": 0}
                    }))
                }
                ("POST", "/api/user/sign_in") => {
                    if sign_in_ok {
                        *state.lock().unwrap() = quota_after;
                        MockResponse::ok(json!({"ret": 1, "msg": "签到成功"}))
                    } else {
                        MockResponse::ok(json!({"success": false, "message": "系统维护中"}))
                    }
                }
                other => {
                    let _ = other;
                    MockResponse::text(404, "not found")
                }
            })
        };
        let make_form = |policy: &str, mode: &str| {
            let mut form = base_form("cookie");
            form["cookie"] = json!("session=notify");
            form["cookieUserId"] = json!("31");
            form["notifyPolicy"] = json!(policy);
            form["mode"] = json!(mode);
            form
        };

        // on_reward: a rewarded check-in notifies once.
        let host = build_host(true, 750_000);
        let result = run_task_js(host.clone(), make_form("on_reward", "login_and_checkin"), "schedule", None, None)
            .await
            .expect("on_reward checkin");
        assert_eq!(result["status"]["todayCheckin"], "签到 +$0.50");
        assert_eq!(result["status"]["quota"], "$1.50 (+$0.50)");
        assert_eq!(host.notifications().len(), 1);
        assert!(host.notifications()[0].0.contains("签到 +$0.50"));
        assert!(host.notifications()[0].1.contains("签到成功"));

        // on_reward: keepalive has no reward, so it stays silent.
        let host = build_host(true, 750_000);
        let result = run_task_js(host.clone(), make_form("on_reward", "login_keepalive"), "schedule", None, None)
            .await
            .expect("on_reward keepalive");
        assert_eq!(result["status"]["todayCheckin"], "保活正常");
        assert_eq!(result["status"]["quota"], "$1.00");
        assert!(host.requests_matching("POST", "/api/user/sign_in").is_empty());
        assert!(host.notifications().is_empty());

        // off: even a rewarded check-in stays silent.
        let host = build_host(true, 750_000);
        let result = run_task_js(host.clone(), make_form("off", "login_and_checkin"), "schedule", None, None)
            .await
            .expect("off checkin");
        assert_eq!(result["status"]["todayCheckin"], "签到 +$0.50");
        assert!(host.notifications().is_empty());

        // always: notifies on both success and failure.
        let host = build_host(true, 750_000);
        run_task_js(host.clone(), make_form("always", "login_and_checkin"), "schedule", None, None)
            .await
            .expect("always success");
        assert_eq!(host.notifications().len(), 1);
        let host = build_host(false, 500_000);
        let error = run_task_js(host.clone(), make_form("always", "login_and_checkin"), "schedule", None, None)
            .await
            .expect_err("always failure");
        assert!(error.contains("系统维护中"), "{error}");
        assert_eq!(host.notifications().len(), 1);
        assert!(host.notifications()[0].0.contains("执行失败"));
        assert!(host.notifications()[0].1.contains("系统维护中"));
    }

    #[tokio::test]
    async fn sandbox_preview_executes_task_js_and_returns_friendly_prompts() {
        let root = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(root.path());
        let def = newapi_checkin_def();
        let dir = materialize_builtin_plugin(&paths, def).unwrap();
        let inspection = crate::plugins::installer::inspect_installed_package(&dir).unwrap();
        let task = &inspection.tasks[0];
        assert_eq!(task.domains, vec!["*".to_string()]);
        let mut form_values = BTreeMap::new();
        for field in &task.fields {
            if let Some(default_value) = &field.default_value {
                form_values.insert(field.key.clone(), default_value.clone());
            }
        }
        assert!(!form_values.contains_key("baseUrl"));
        assert_eq!(form_values.get("authType"), Some(&json!("password")));
        let script_body = std::fs::read_to_string(dir.join(&task.entry)).unwrap();
        let make_input = |trigger: &str, action_id: Option<&str>| {
            crate::plugins::tasks::sandbox::SandboxInput {
                task_id: task.id.clone(),
                task_name: task.title.clone(),
                plugin_id: Some("builtin:newapi-checkin".to_string()),
                trigger: trigger.to_string(),
                action_id: action_id.map(str::to_string),
                form_values: form_values.clone(),
                domains: task.domains.clone(),
                declares_notify: true,
                notify_allowed: true,
                timeout_secs: 5,
                preview_mode: true,
                script_body: script_body.clone(),
                ..Default::default()
            }
        };

        let outcome =
            crate::plugins::tasks::sandbox::execute_sandbox(make_input("preview", None)).await;
        assert!(outcome.success, "{:?}", outcome.error);
        assert_eq!(outcome.status, "success");
        assert_eq!(outcome.level.as_deref(), Some("info"));
        let message = outcome.message.clone().unwrap_or_default();
        assert!(
            message.contains("预览模式") && message.contains("站点网址"),
            "{message}"
        );
        let patch = outcome.status_patch.expect("status patch");
        assert_eq!(patch.get("account").map(String::as_str), Some("未配置"));
        assert_eq!(patch.get("quota").map(String::as_str), Some("—"));
        assert_eq!(patch.get("todayCheckin").map(String::as_str), Some("预览模式"));

        let action_outcome =
            crate::plugins::tasks::sandbox::execute_sandbox(make_input("preview", Some("test_login")))
                .await;
        assert!(action_outcome.success, "{:?}", action_outcome.error);
        assert_eq!(action_outcome.level.as_deref(), Some("info"));
        assert!(action_outcome
            .message
            .unwrap_or_default()
            .contains("预览模式"));

        let clear_outcome =
            crate::plugins::tasks::sandbox::execute_sandbox(make_input("preview", Some("clear_session")))
                .await;
        assert!(clear_outcome.success, "{:?}", clear_outcome.error);
        assert!(clear_outcome
            .message
            .unwrap_or_default()
            .contains("清除"));
    }

    #[tokio::test]
    async fn html_checkin_probe_is_skipped_instead_of_failing_or_marking_checked() {
        // Auto protocol: both New API and WONG GET probes answer with SPA HTML;
        // the Veloera status probe is the first valid signal and must win.
        let quota = Arc::new(Mutex::new(1_000_000i64));
        let host = MockHost::new({
            let quota = quota.clone();
            move |request| match (request.method.as_str(), request.path_without_query().as_str()) {
                ("GET", "/api/status") => MockResponse::ok(json!({
                    "success": true,
                    "data": {"system_name": "Unknown Site", "quota_per_unit": 500000}
                })),
                ("GET", "/api/user/self") => MockResponse::ok(json!({
                    "success": true,
                    "data": {
                        "id": 61,
                        "username": "html-user",
                        "quota": *quota.lock().unwrap(),
                        "used_quota": 0
                    }
                })),
                ("GET", "/api/user/checkin") => {
                    MockResponse::text(200, "<!doctype html><html><body>SPA fallback</body></html>")
                }
                ("GET", "/api/user/check_in_status") => MockResponse::ok(json!({
                    "success": true,
                    "data": {"can_check_in": true}
                })),
                ("POST", "/api/user/check_in") => {
                    *quota.lock().unwrap() += 100_000;
                    MockResponse::ok(json!({
                        "success": true,
                        "message": "签到成功",
                        "data": {"quota": 100000}
                    }))
                }
                other => {
                    let _ = other;
                    MockResponse::text(404, "not found")
                }
            }
        });
        let mut form = base_form("cookie");
        form["cookie"] = json!("session=html");
        form["cookieUserId"] = json!("61");
        let result = run_task_js(host.clone(), form, "schedule", None, None)
            .await
            .expect("auto flow skips HTML probes");
        assert_eq!(result["level"], "success");
        assert_eq!(result["status"]["account"], "html-user · ID 61");
        assert_eq!(result["status"]["quota"], "$2.20 (+$0.20)");
        assert_eq!(result["status"]["todayCheckin"], "签到 +$0.20");
        assert_eq!(host.requests_matching("GET", "/api/user/checkin").len(), 2);
        assert_eq!(host.requests_matching("GET", "/api/user/check_in_status").len(), 1);
        assert_eq!(host.requests_matching("POST", "/api/user/check_in").len(), 1);

        // Explicit New API protocol: an HTML pre-read must not block the POST.
        let quota = Arc::new(Mutex::new(1_000_000i64));
        let host = MockHost::new({
            let quota = quota.clone();
            move |request| match (request.method.as_str(), request.path_without_query().as_str()) {
                ("GET", "/api/status") => MockResponse::ok(json!({
                    "success": true,
                    "data": {"system_name": "New API", "quota_per_unit": 500000}
                })),
                ("GET", "/api/user/self") => MockResponse::ok(json!({
                    "success": true,
                    "data": {
                        "id": 62,
                        "username": "explicit-user",
                        "quota": *quota.lock().unwrap(),
                        "used_quota": 0
                    }
                })),
                ("GET", "/api/user/checkin") => {
                    MockResponse::text(200, "<html><body>index</body></html>")
                }
                ("POST", "/api/user/checkin") => {
                    *quota.lock().unwrap() += 50_000;
                    MockResponse::ok(json!({
                        "success": true,
                        "message": "签到成功",
                        "data": {"quota_awarded": 50000}
                    }))
                }
                other => {
                    let _ = other;
                    MockResponse::text(404, "not found")
                }
            }
        });
        let mut form = base_form("cookie");
        form["cookie"] = json!("session=explicit");
        form["cookieUserId"] = json!("62");
        form["siteProtocol"] = json!("new_api");
        let result = run_task_js(host.clone(), form, "schedule", None, None)
            .await
            .expect("explicit new_api skips the HTML pre-read");
        assert_eq!(result["level"], "success");
        assert_eq!(result["status"]["quota"], "$2.10 (+$0.10)");
        assert_eq!(result["status"]["todayCheckin"], "签到 +$0.10");
        assert_eq!(host.requests_matching("GET", "/api/user/checkin").len(), 1);
        assert_eq!(host.requests_matching("POST", "/api/user/checkin").len(), 1);
    }

    #[tokio::test]
    async fn cookie_login_normalizes_multiline_cookie_and_auto_probes_user_id() {
        struct CookieState {
            quota: i64,
            self_calls: usize,
        }
        let violations = new_violations();
        let state = Arc::new(Mutex::new(CookieState {
            quota: 1_500_000,
            self_calls: 0,
        }));
        let host = MockHost::new({
            let violations = violations.clone();
            let state = state.clone();
            move |request| match (request.method.as_str(), request.path_without_query().as_str()) {
                ("GET", "/api/status") => MockResponse::ok(json!({
                    "success": true,
                    "data": {"system_name": "New API", "quota_per_unit": 1_000_000}
                })),
                ("GET", "/api/user/self") => {
                    expect_header(&violations, request, "cookie", "session=abc; other=def");
                    let mut guard = state.lock().unwrap();
                    guard.self_calls += 1;
                    if guard.self_calls == 1 {
                        // The first probe has no configured cookieUserId, so no
                        // empty user-id header may be sent.
                        expect_no_header(&violations, request, "new-api-user");
                        expect_no_header(&violations, request, "veloera-user");
                        expect_no_header(&violations, request, "rix-api-user");
                    } else {
                        expect_header(&violations, request, "new-api-user", "44");
                        expect_header(&violations, request, "veloera-user", "44");
                        expect_header(&violations, request, "rix-api-user", "44");
                    }
                    MockResponse::ok(json!({
                        "success": true,
                        "data": {
                            "id": 44,
                            "username": "cookie-user",
                            "quota": guard.quota,
                            "used_quota": 0
                        }
                    }))
                }
                ("GET", "/api/user/checkin") => MockResponse::ok(json!({
                    "success": true,
                    "data": {"enabled": true, "stats": {"checked_in_today": false, "records": []}}
                })),
                ("POST", "/api/user/checkin") => {
                    expect_header(&violations, request, "cookie", "session=abc; other=def");
                    expect_header(&violations, request, "new-api-user", "44");
                    expect_header(&violations, request, "veloera-user", "44");
                    expect_header(&violations, request, "rix-api-user", "44");
                    state.lock().unwrap().quota += 250_000;
                    MockResponse::ok(json!({
                        "success": true,
                        "message": "签到成功",
                        "data": {"quota_awarded": 250000}
                    }))
                }
                other => {
                    record_violation(&violations, format!("unexpected {other:?} {}", request.url));
                    MockResponse::text(404, "not found")
                }
            }
        });
        let mut form = base_form("cookie");
        form["cookie"] = json!("Cookie: session=abc\r\nother=def;");
        // `cookieUserId` stays unset: the profile probe must learn the id and
        // quotaPerUnit=0 must fall back to the site's quota_per_unit.
        let result = run_task_js(host.clone(), form, "schedule", None, None)
            .await
            .expect("cookie auto probe");
        expect_no_violations(&violations);
        assert_eq!(result["level"], "success");
        assert_eq!(result["status"]["account"], "cookie-user · ID 44");
        assert_eq!(result["status"]["quota"], "$1.75 (+$0.25)");
        assert_eq!(result["status"]["todayCheckin"], "签到 +$0.25");
        let session = stored_session(&host);
        assert_eq!(session["userId"], "44");
        assert_eq!(session["cookie"], "session=abc; other=def");
        assert_eq!(session["username"], "cookie-user");
    }

    #[tokio::test]
    async fn checkin_post_success_false_is_not_misread_as_success() {
        let mode = Arc::new(Mutex::new("failed".to_string()));
        let host = MockHost::new({
            let mode = mode.clone();
            move |request| match (request.method.as_str(), request.path_without_query().as_str()) {
                ("GET", "/api/status") => MockResponse::ok(json!({
                    "success": true,
                    "data": {"system_name": "AnyRouter", "quota_per_unit": 500000}
                })),
                ("GET", "/api/user/self") => MockResponse::ok(json!({
                    "success": true,
                    "data": {"id": 71, "username": "shape-user", "quota": 500000, "used_quota": 0}
                })),
                ("POST", "/api/user/sign_in") => match mode.lock().unwrap().as_str() {
                    "failed" => MockResponse::ok(json!({
                        "success": false,
                        "code": 0,
                        "message": "系统维护中"
                    })),
                    "already" => MockResponse::ok(json!({
                        "success": false,
                        "code": 0,
                        "message": "今天已经签到"
                    })),
                    other => MockResponse::text(500, other),
                },
                other => {
                    let _ = other;
                    MockResponse::text(404, "not found")
                }
            }
        });
        let mut form = base_form("cookie");
        form["cookie"] = json!("session=shape");
        form["cookieUserId"] = json!("71");

        let error = run_task_js(host.clone(), form.clone(), "schedule", None, None)
            .await
            .expect_err("success:false with code:0 must stay a failure");
        assert!(error.contains("系统维护中"), "{error}");
        assert_eq!(host.notifications().len(), 1);
        assert!(host.notifications()[0].0.contains("执行失败"));

        *mode.lock().unwrap() = "already".to_string();
        let result = run_task_js(host.clone(), form, "schedule", None, None)
            .await
            .expect("already-checked message still maps to already");
        assert_eq!(result["level"], "success");
        assert_eq!(result["status"]["todayCheckin"], "今日已签");
    }

    #[tokio::test]
    async fn enable_checkin_false_is_treated_as_checkin_disabled() {
        let host = MockHost::new(|request| match (request.method.as_str(), request.path_without_query().as_str()) {
            ("GET", "/api/status") => MockResponse::ok(json!({
                "success": true,
                "data": {"system_name": "Rix API", "quota_per_unit": 500000, "enable_checkin": false}
            })),
            ("GET", "/api/user/self") => MockResponse::ok(json!({
                "success": true,
                "data": {"id": 91, "username": "rix-user", "quota": 500000, "used_quota": 0}
            })),
            other => {
                let _ = other;
                MockResponse::text(404, "not found")
            }
        });
        let mut form = base_form("token");
        form["accessToken"] = json!("tok-rix");
        form["userId"] = json!("91");
        let error = run_task_js(host.clone(), form, "schedule", None, None)
            .await
            .expect_err("enable_checkin=false must fail for token auth");
        assert!(
            error.contains("已关闭签到功能") && error.contains("仅保活"),
            "{error}"
        );
        assert!(host.requests_matching("GET", "/api/user/checkin").is_empty());
        assert!(host.requests_matching("GET", "/api/user/check_in_status").is_empty());
        assert!(host.requests_matching("POST", "/api/user/sign_in").is_empty());
        assert!(host.requests_matching("POST", "/api/user/check_in").is_empty());
        assert_eq!(host.notifications().len(), 1);
        assert!(host.notifications()[0].0.contains("执行失败"));
    }

    #[tokio::test]
    async fn password_login_solves_turnstile_and_passes_token_via_login_path_query() {
        let violations = new_violations();
        let host = MockHost::new({
            let violations = violations.clone();
            move |request| match (request.method.as_str(), request.path_without_query().as_str()) {
                ("GET", "/api/status") => MockResponse::ok(json!({
                    "success": true,
                    "data": {
                        "system_name": "New API",
                        "quota_per_unit": 500000,
                        "password_login_enabled": true,
                        "password_login_encryption_enabled": false,
                        "turnstile_check": true,
                        "turnstile_site_key": "site-key",
                        "checkin_enabled": true
                    }
                })),
                ("POST", "/api/user/login") => {
                    if mock_query_param(request, "turnstile").as_deref() != Some("tok-1") {
                        return MockResponse::ok(json!({
                            "success": false,
                            "message": "Turnstile token 为空"
                        }));
                    }
                    expect_eq(
                        &violations,
                        "login username",
                        request.json()["username"].as_str(),
                        Some("alice"),
                    );
                    MockResponse::ok(json!({"success": true, "data": {"id": 7, "username": "alice"}}))
                        .cookie("session=turnstile; Path=/")
                }
                ("GET", "/api/user/self") => {
                    expect_header_contains(&violations, request, "cookie", "session=turnstile");
                    MockResponse::ok(json!({
                        "success": true,
                        "data": {"id": 7, "username": "alice", "quota": 1000000, "used_quota": 0}
                    }))
                }
                other => {
                    record_violation(&violations, format!("unexpected {other:?} {}", request.url));
                    MockResponse::text(404, "not found")
                }
            }
        });
        host.set_captcha_route(|_payload| {
            Ok(json!({
                "token": "tok-1",
                "userAgent": null,
                "cfClearance": null
            }))
        });

        let result = run_task_js_with_captcha(
            host.clone(),
            password_form(),
            "action",
            Some("test_login"),
            None,
        )
        .await
        .expect("login with automatic turnstile");
        expect_no_violations(&violations);
        assert_eq!(result["level"], "success");
        assert!(result["message"].as_str().unwrap().contains("登录成功"));
        let captcha_requests = host.captcha_requests();
        assert_eq!(captcha_requests.len(), 1, "{captcha_requests:?}");
        assert_eq!(captcha_requests[0]["kind"], "turnstile");
        assert_eq!(captcha_requests[0]["url"], "https://site.example/login");
        assert_eq!(captcha_requests[0]["sitekey"], "site-key");
        let login_posts = host.requests_matching("POST", "/api/user/login");
        assert_eq!(login_posts.len(), 1);
        assert_eq!(
            mock_query_param(&login_posts[0], "turnstile").as_deref(),
            Some("tok-1")
        );
        let logs = host.logs.lock().unwrap().clone();
        assert!(
            logs.iter().any(|line| line.contains("CF 自动求解完成（登录）")),
            "{logs:?}"
        );
        assert!(
            !logs.iter().any(|line| line.contains("tok-1")),
            "captcha token must never be logged: {logs:?}"
        );
        assert_eq!(stored_session(&host)["cookie"], "session=turnstile");
    }

    #[tokio::test]
    async fn login_turnstile_rejection_resolves_a_fresh_token_and_retries_once() {
        let violations = new_violations();
        let solve_count = Arc::new(AtomicUsize::new(0));
        let host = MockHost::new({
            let violations = violations.clone();
            move |request| match (request.method.as_str(), request.path_without_query().as_str()) {
                ("GET", "/api/status") => MockResponse::ok(json!({
                    "success": true,
                    "data": {
                        "system_name": "New API",
                        "quota_per_unit": 500000,
                        "password_login_enabled": true,
                        "password_login_encryption_enabled": false,
                        "turnstile_check": true,
                        "turnstile_site_key": "site-key",
                        "checkin_enabled": true
                    }
                })),
                ("POST", "/api/user/login") => {
                    if mock_query_param(request, "turnstile").as_deref() == Some("tok-2") {
                        MockResponse::ok(json!({"success": true, "data": {"id": 7, "username": "alice"}}))
                            .cookie("session=retry; Path=/")
                    } else {
                        MockResponse::ok(json!({
                            "success": false,
                            "message": "Turnstile token 校验失败"
                        }))
                    }
                }
                ("GET", "/api/user/self") => {
                    expect_header_contains(&violations, request, "cookie", "session=retry");
                    MockResponse::ok(json!({
                        "success": true,
                        "data": {"id": 7, "username": "alice", "quota": 1000000, "used_quota": 0}
                    }))
                }
                other => {
                    record_violation(&violations, format!("unexpected {other:?} {}", request.url));
                    MockResponse::text(404, "not found")
                }
            }
        });
        host.set_captcha_route({
            let solve_count = solve_count.clone();
            move |_payload| {
                let index = solve_count.fetch_add(1, Ordering::SeqCst);
                Ok(json!({
                    "token": format!("tok-{}", index + 1),
                    "userAgent": null,
                    "cfClearance": null
                }))
            }
        });

        let result = run_task_js_with_captcha(
            host.clone(),
            password_form(),
            "action",
            Some("test_login"),
            None,
        )
        .await
        .expect("turnstile refusal retried with a fresh token");
        expect_no_violations(&violations);
        assert_eq!(result["level"], "success");
        assert_eq!(solve_count.load(Ordering::SeqCst), 2);
        assert_eq!(host.captcha_requests().len(), 2);
        let login_posts = host.requests_matching("POST", "/api/user/login");
        assert_eq!(login_posts.len(), 2);
        assert_eq!(
            mock_query_param(&login_posts[0], "turnstile").as_deref(),
            Some("tok-1")
        );
        assert_eq!(
            mock_query_param(&login_posts[1], "turnstile").as_deref(),
            Some("tok-2")
        );
        let logs = host.logs.lock().unwrap().clone();
        assert!(
            !logs.iter().any(|line| line.contains("tok-1") || line.contains("tok-2")),
            "{logs:?}"
        );
    }

    #[tokio::test]
    async fn token_mode_checkin_skips_turnstile_when_direct_post_succeeds() {
        let violations = new_violations();
        let quota = Arc::new(Mutex::new(1_000_000i64));
        let host = MockHost::new({
            let violations = violations.clone();
            let quota = quota.clone();
            move |request| match (request.method.as_str(), request.path_without_query().as_str()) {
                ("GET", "/api/status") => MockResponse::ok(json!({
                    "success": true,
                    "data": {
                        "system_name": "New API",
                        "quota_per_unit": 500000,
                        "turnstile_check": true,
                        "turnstile_site_key": "site-key",
                        "checkin_enabled": true
                    }
                })),
                ("GET", "/api/user/self") => {
                    expect_header(&violations, request, "authorization", "Bearer token-access");
                    expect_header(&violations, request, "new-api-user", "7");
                    let current_quota = *quota.lock().unwrap();
                    MockResponse::ok(json!({
                        "success": true,
                        "data": {"id": 7, "username": "alice", "quota": current_quota, "used_quota": 0}
                    }))
                }
                ("GET", "/api/user/checkin") => {
                    expect_eq(
                        &violations,
                        "checkin pre-read carries month query",
                        request.path().contains("month="),
                        true,
                    );
                    MockResponse::ok(json!({
                        "success": true,
                        "data": {"enabled": true, "stats": {"checked_in_today": false, "records": []}}
                    }))
                }
                ("POST", "/api/user/checkin") => {
                    expect_eq(
                        &violations,
                        "direct checkin must not carry turnstile query",
                        mock_query_param(request, "turnstile"),
                        None,
                    );
                    *quota.lock().unwrap() += 500_000;
                    MockResponse::ok(json!({
                        "success": true,
                        "message": "签到成功",
                        "data": {"quota_awarded": 500000}
                    }))
                }
                other => {
                    record_violation(&violations, format!("unexpected {other:?} {}", request.url));
                    MockResponse::text(404, "not found")
                }
            }
        });
        host.set_captcha_route(|_payload| {
            Ok(json!({
                "token": "tok-1",
                "userAgent": null,
                "cfClearance": null
            }))
        });
        let mut form = base_form("token");
        form["accessToken"] = json!("token-access");
        form["userId"] = json!("7");

        let result = run_task_js_with_captcha(host.clone(), form, "schedule", None, None)
            .await
            .expect("token checkin without proactive turnstile");
        expect_no_violations(&violations);
        assert_eq!(result["level"], "success");
        assert!(result["message"].as_str().unwrap().contains("签到成功"));
        assert!(
            host.captcha_requests().is_empty(),
            "direct checkin success must not solve turnstile: {:?}",
            host.captcha_requests()
        );
        let checkin_posts = host.requests_matching("POST", "/api/user/checkin");
        assert_eq!(checkin_posts.len(), 1);
        assert_eq!(mock_query_param(&checkin_posts[0], "turnstile"), None);
        let logs = host.logs.lock().unwrap().clone();
        assert!(
            !logs.iter().any(|line| line.contains("CF 自动求解完成（签到）")),
            "{logs:?}"
        );
    }

    #[tokio::test]
    async fn token_mode_checkin_solves_turnstile_reactively_on_rejection() {
        let violations = new_violations();
        let quota = Arc::new(Mutex::new(1_000_000i64));
        let host = MockHost::new({
            let violations = violations.clone();
            let quota = quota.clone();
            move |request| match (request.method.as_str(), request.path_without_query().as_str()) {
                ("GET", "/api/status") => MockResponse::ok(json!({
                    "success": true,
                    "data": {
                        "system_name": "New API",
                        "quota_per_unit": 500000,
                        "turnstile_check": true,
                        "turnstile_site_key": "site-key",
                        "checkin_enabled": true
                    }
                })),
                ("GET", "/api/user/self") => {
                    expect_header(&violations, request, "authorization", "Bearer token-access");
                    let current_quota = *quota.lock().unwrap();
                    MockResponse::ok(json!({
                        "success": true,
                        "data": {"id": 7, "username": "alice", "quota": current_quota, "used_quota": 0}
                    }))
                }
                ("GET", "/api/user/checkin") => MockResponse::ok(json!({
                    "success": true,
                    "data": {"enabled": true, "stats": {"checked_in_today": false, "records": []}}
                })),
                ("POST", "/api/user/checkin") => {
                    expect_header(&violations, request, "authorization", "Bearer token-access");
                    if mock_query_param(request, "turnstile").as_deref() == Some("tok-1") {
                        *quota.lock().unwrap() += 100_000;
                        MockResponse::ok(json!({
                            "success": true,
                            "message": "签到成功",
                            "data": {"quota_awarded": 100000}
                        }))
                    } else {
                        expect_eq(
                            &violations,
                            "first checkin post must not carry proactive turnstile",
                            mock_query_param(request, "turnstile"),
                            None,
                        );
                        MockResponse::ok(json!({
                            "success": false,
                            "message": "Turnstile token 为空"
                        }))
                    }
                }
                other => {
                    record_violation(&violations, format!("unexpected {other:?} {}", request.url));
                    MockResponse::text(404, "not found")
                }
            }
        });
        host.set_captcha_route(|_payload| {
            Ok(json!({
                "token": "tok-1",
                "userAgent": null,
                "cfClearance": null
            }))
        });
        let mut form = base_form("token");
        form["accessToken"] = json!("token-access");
        form["userId"] = json!("7");

        let result = run_task_js_with_captcha(host.clone(), form, "schedule", None, None)
            .await
            .expect("token checkin with reactive turnstile");
        expect_no_violations(&violations);
        assert_eq!(result["level"], "success");
        assert!(result["message"].as_str().unwrap().contains("签到成功"));
        let captcha_requests = host.captcha_requests();
        assert_eq!(captcha_requests.len(), 1, "{captcha_requests:?}");
        assert_eq!(captcha_requests[0]["kind"], "turnstile");
        assert_eq!(captcha_requests[0]["url"], "https://site.example/login");
        assert_eq!(captcha_requests[0]["sitekey"], "site-key");
        let checkin_posts = host.requests_matching("POST", "/api/user/checkin");
        assert_eq!(checkin_posts.len(), 2);
        assert_eq!(mock_query_param(&checkin_posts[0], "turnstile"), None);
        assert_eq!(
            mock_query_param(&checkin_posts[1], "turnstile").as_deref(),
            Some("tok-1")
        );
        let logs = host.logs.lock().unwrap().clone();
        assert!(!logs.iter().any(|line| line.contains("tok-1")), "{logs:?}");
    }

    #[tokio::test]
    async fn checkin_cloudflare_upstream_error_is_not_treated_as_turnstile() {
        let violations = new_violations();
        let host = MockHost::new({
            let violations = violations.clone();
            move |request| match (request.method.as_str(), request.path_without_query().as_str()) {
                ("GET", "/api/status") => MockResponse::ok(json!({
                    "success": true,
                    "data": {
                        "system_name": "New API",
                        "quota_per_unit": 500000,
                        "turnstile_check": true,
                        "turnstile_site_key": "site-key",
                        "checkin_enabled": true
                    }
                })),
                ("GET", "/api/user/self") => MockResponse::ok(json!({
                    "success": true,
                    "data": {"id": 7, "username": "alice", "quota": 1000000, "used_quota": 0}
                })),
                ("GET", "/api/user/checkin") => MockResponse::ok(json!({
                    "success": true,
                    "data": {"enabled": true, "stats": {"checked_in_today": false, "records": []}}
                })),
                ("POST", "/api/user/checkin") => {
                    expect_eq(
                        &violations,
                        "cloudflare upstream error must not retry with turnstile",
                        mock_query_param(request, "turnstile"),
                        None,
                    );
                    MockResponse::ok(json!({
                        "success": false,
                        "message": "Cloudflare 502 upstream error"
                    }))
                }
                other => {
                    record_violation(&violations, format!("unexpected {other:?} {}", request.url));
                    MockResponse::text(404, "not found")
                }
            }
        });
        host.set_captcha_route(|_payload| {
            Err("plain cloudflare upstream errors must not call the captcha solver".to_string())
        });
        let mut form = base_form("token");
        form["accessToken"] = json!("token-access");
        form["userId"] = json!("7");

        let error = run_task_js_with_captcha(host.clone(), form, "schedule", None, None)
            .await
            .expect_err("cloudflare upstream failure stays a normal failure");
        expect_no_violations(&violations);
        assert!(
            error.contains("签到失败") && error.contains("Cloudflare 502 upstream error"),
            "{error}"
        );
        assert!(
            host.captcha_requests().is_empty(),
            "cloudflare upstream error must not solve turnstile: {:?}",
            host.captcha_requests()
        );
        assert_eq!(host.requests_matching("POST", "/api/user/checkin").len(), 1);
        assert_eq!(host.notifications().len(), 1);
        assert!(host.notifications()[0].0.contains("执行失败"));
    }

    #[tokio::test]
    async fn auto_checkin_protocol_probes_do_not_solve_turnstile_proactively() {
        let host = MockHost::new(|request| match (request.method.as_str(), request.path_without_query().as_str()) {
            ("GET", "/api/status") => MockResponse::ok(json!({
                "success": true,
                "data": {
                    "system_name": "New API",
                    "quota_per_unit": 500000,
                    "turnstile_check": true,
                    "turnstile_site_key": "site-key",
                    "checkin_enabled": true
                }
            })),
            ("GET", "/api/user/self") => MockResponse::ok(json!({
                "success": true,
                "data": {"id": 7, "username": "alice", "quota": 1000000, "used_quota": 0}
            })),
            _ => MockResponse::text(404, "not found"),
        });
        host.set_captcha_route(|_payload| {
            Err("auto protocol probes must not solve turnstile proactively".to_string())
        });
        let mut form = base_form("token");
        form["accessToken"] = json!("token-access");
        form["userId"] = json!("7");

        let error = run_task_js_with_captcha(host.clone(), form, "schedule", None, None)
            .await
            .expect_err("all auto probe endpoints return 404");
        assert!(
            error.contains("未检测到该站点的独立签到接口"),
            "{error}"
        );
        assert!(
            host.captcha_requests().is_empty(),
            "404 probes must not spend captcha quota: {:?}",
            host.captcha_requests()
        );
        for path in ["/api/user/sign_in", "/api/user/check_in", "/api/user/checkin"] {
            let posts = host.requests_matching("POST", path);
            assert_eq!(posts.len(), 1, "{path}");
            assert_eq!(mock_query_param(&posts[0], "turnstile"), None, "{path}");
        }
    }

    #[tokio::test]
    async fn auto_checkin_probe_turnstile_error_solves_once_reactively() {
        let violations = new_violations();
        let quota = Arc::new(Mutex::new(1_000_000i64));
        let host = MockHost::new({
            let violations = violations.clone();
            let quota = quota.clone();
            move |request| match (request.method.as_str(), request.path_without_query().as_str()) {
                ("GET", "/api/status") => MockResponse::ok(json!({
                    "success": true,
                    "data": {
                        "system_name": "New API",
                        "quota_per_unit": 500000,
                        "turnstile_check": true,
                        "turnstile_site_key": "site-key",
                        "checkin_enabled": true
                    }
                })),
                ("GET", "/api/user/self") => {
                    expect_header(&violations, request, "authorization", "Bearer token-access");
                    let current_quota = *quota.lock().unwrap();
                    MockResponse::ok(json!({
                        "success": true,
                        "data": {"id": 7, "username": "alice", "quota": current_quota, "used_quota": 0}
                    }))
                }
                ("GET", "/api/user/checkin") | ("GET", "/api/user/check_in_status") => {
                    MockResponse::text(404, "not found")
                }
                ("POST", "/api/user/sign_in") => {
                    expect_header(&violations, request, "x-requested-with", "XMLHttpRequest");
                    if mock_query_param(request, "turnstile").as_deref() == Some("tok-1") {
                        *quota.lock().unwrap() += 100_000;
                        MockResponse::ok(json!({
                            "success": true,
                            "message": "签到成功",
                            "data": {"quota_awarded": 100000}
                        }))
                    } else {
                        expect_eq(
                            &violations,
                            "probe must start without a proactive turnstile token",
                            mock_query_param(request, "turnstile"),
                            None,
                        );
                        MockResponse::ok(json!({
                            "success": false,
                            "message": "Turnstile token 为空"
                        }))
                    }
                }
                other => {
                    record_violation(&violations, format!("unexpected {other:?} {}", request.url));
                    MockResponse::text(404, "not found")
                }
            }
        });
        host.set_captcha_route(|_payload| {
            Ok(json!({
                "token": "tok-1",
                "userAgent": null,
                "cfClearance": null
            }))
        });
        let mut form = base_form("token");
        form["accessToken"] = json!("token-access");
        form["userId"] = json!("7");

        let result = run_task_js_with_captcha(host.clone(), form, "schedule", None, None)
            .await
            .expect("auto probe with reactively solved turnstile");
        expect_no_violations(&violations);
        assert_eq!(result["level"], "success");
        assert!(result["message"].as_str().unwrap().contains("签到成功"));
        let captcha_requests = host.captcha_requests();
        assert_eq!(captcha_requests.len(), 1, "{captcha_requests:?}");
        assert_eq!(captcha_requests[0]["kind"], "turnstile");
        assert_eq!(captcha_requests[0]["sitekey"], "site-key");
        let probe_posts = host.requests_matching("POST", "/api/user/sign_in");
        assert_eq!(probe_posts.len(), 2);
        assert_eq!(mock_query_param(&probe_posts[0], "turnstile"), None);
        assert_eq!(
            mock_query_param(&probe_posts[1], "turnstile").as_deref(),
            Some("tok-1")
        );
        assert!(host.requests_matching("POST", "/api/user/check_in").is_empty());
        assert!(host.requests_matching("POST", "/api/user/checkin").is_empty());
        let logs = host.logs.lock().unwrap().clone();
        assert!(!logs.iter().any(|line| line.contains("tok-1")), "{logs:?}");
    }

    #[tokio::test]
    async fn checkin_turnstile_rejection_re_solves_token_and_retries_post_once() {
        let violations = new_violations();
        let quota = Arc::new(Mutex::new(1_000_000i64));
        let host = MockHost::new({
            let violations = violations.clone();
            let quota = quota.clone();
            move |request| match (request.method.as_str(), request.path_without_query().as_str()) {
                ("GET", "/api/status") => MockResponse::ok(json!({
                    "success": true,
                    "data": {
                        "system_name": "New API",
                        "quota_per_unit": 500000,
                        "turnstile_check": true,
                        "turnstile_site_key": "site-key",
                        "checkin_enabled": true
                    }
                })),
                ("GET", "/api/user/self") => {
                    let current_quota = *quota.lock().unwrap();
                    MockResponse::ok(json!({
                        "success": true,
                        "data": {"id": 9, "username": "reader", "quota": current_quota, "used_quota": 0}
                    }))
                }
                ("GET", "/api/user/checkin") => MockResponse::ok(json!({
                    "success": true,
                    "data": {"enabled": true, "stats": {"checked_in_today": false, "records": []}}
                })),
                ("POST", "/api/user/checkin") => {
                    expect_header_contains(&violations, request, "cookie", "session=reactive");
                    if mock_query_param(request, "turnstile").as_deref() == Some("tok-1") {
                        *quota.lock().unwrap() += 100_000;
                        MockResponse::ok(json!({
                            "success": true,
                            "message": "签到成功",
                            "data": {"quota_awarded": 100000}
                        }))
                    } else {
                        MockResponse::ok(json!({
                            "success": false,
                            "message": "Turnstile token 为空"
                        }))
                    }
                }
                other => {
                    record_violation(&violations, format!("unexpected {other:?} {}", request.url));
                    MockResponse::text(404, "not found")
                }
            }
        });
        host.set_captcha_route(|_payload| {
            Ok(json!({
                "token": "tok-1",
                "userAgent": null,
                "cfClearance": null
            }))
        });
        let mut form = base_form("cookie");
        form["cookie"] = json!("session=reactive");
        form["cookieUserId"] = json!("9");

        let result = run_task_js_with_captcha(host.clone(), form, "schedule", None, None)
            .await
            .expect("reactive turnstile retry for checkin");
        expect_no_violations(&violations);
        assert_eq!(result["level"], "success");
        let message = result["message"].as_str().unwrap();
        assert!(message.contains("签到成功"), "{message}");
        let today = result["status"]["todayCheckin"].as_str().unwrap();
        assert!(today.contains("签到") && !today.contains("今日已签"), "{today}");
        let checkin_posts = host.requests_matching("POST", "/api/user/checkin");
        assert_eq!(checkin_posts.len(), 2);
        assert_eq!(mock_query_param(&checkin_posts[0], "turnstile"), None);
        assert_eq!(
            mock_query_param(&checkin_posts[1], "turnstile").as_deref(),
            Some("tok-1")
        );
        assert_eq!(host.captcha_requests().len(), 1);
        assert_eq!(host.requests_matching("GET", "/api/user/checkin").len(), 1);
        let logs = host.logs.lock().unwrap().clone();
        assert!(!logs.iter().any(|line| line.contains("tok-1")), "{logs:?}");
    }

    #[tokio::test]
    async fn cloudflare_page_challenge_is_solved_and_reused_for_later_requests() {
        let violations = new_violations();
        let status_blocked = Arc::new(AtomicBool::new(true));
        let challenge_html = r#"<!doctype html><html><head><title>Just a moment...</title><script src="https://challenges.cloudflare.com/cdn-cgi/challenge-platform/h/b/orchestrate/chl_page/v1"></script></head><body>Checking your browser before accessing</body></html>"#;
        let host = MockHost::new({
            let violations = violations.clone();
            let status_blocked = status_blocked.clone();
            let challenge_html = challenge_html.to_string();
            move |request| match (request.method.as_str(), request.path_without_query().as_str()) {
                ("GET", "/api/status") => {
                    if status_blocked.load(Ordering::SeqCst) {
                        MockResponse::text(403, &challenge_html)
                    } else {
                        expect_header_contains(&violations, request, "cookie", "cf_clearance=clear-1");
                        expect_header(&violations, request, "user-agent", "CF-UA");
                        MockResponse::ok(json!({
                            "success": true,
                            "data": {
                                "system_name": "New API",
                                "quota_per_unit": 500000,
                                "checkin_enabled": true
                            }
                        }))
                    }
                }
                ("GET", "/api/user/self") => {
                    expect_header_contains(&violations, request, "cookie", "session=cf");
                    expect_header_contains(&violations, request, "cookie", "cf_clearance=clear-1");
                    expect_header(&violations, request, "user-agent", "CF-UA");
                    MockResponse::ok(json!({
                        "success": true,
                        "data": {"id": 7, "username": "cf-user", "quota": 1000000, "used_quota": 0}
                    }))
                }
                other => {
                    record_violation(&violations, format!("unexpected {other:?} {}", request.url));
                    MockResponse::text(404, "not found")
                }
            }
        });
        host.set_captcha_route({
            let status_blocked = status_blocked.clone();
            move |payload| {
                assert_eq!(payload["kind"], "cf_clearance");
                status_blocked.store(false, Ordering::SeqCst);
                Ok(json!({
                    "cookie": "cf_clearance=clear-1",
                    "name": "cf_clearance",
                    "value": "clear-1",
                    "domain": ".site.example",
                    "path": "/",
                    "httpOnly": true,
                    "secure": true,
                    "userAgent": "CF-UA",
                    "proxy": null
                }))
            }
        });
        let mut form = base_form("cookie");
        form["cookie"] = json!("session=cf");
        form["cookieUserId"] = json!("7");
        form["mode"] = json!("login_keepalive");

        let result = run_task_js_with_captcha(host.clone(), form, "schedule", None, None)
            .await
            .expect("cloudflare challenge solved transparently");
        expect_no_violations(&violations);
        assert_eq!(result["level"], "success");
        assert!(
            result["message"].as_str().unwrap().contains("保活成功"),
            "{:?}",
            result["message"]
        );
        let captcha_requests = host.captcha_requests();
        assert_eq!(captcha_requests.len(), 1, "{captcha_requests:?}");
        assert_eq!(captcha_requests[0]["kind"], "cf_clearance");
        assert_eq!(captcha_requests[0]["url"], "https://site.example/login");
        assert_eq!(host.requests_matching("GET", "/api/status").len(), 2);
        let logs = host.logs.lock().unwrap().clone();
        assert!(
            logs.iter().any(|line| line.contains("CF 整页挑战求解完成")),
            "{logs:?}"
        );
        assert!(
            !logs
                .iter()
                .any(|line| line.contains("clear-1") || line.contains("CF-UA")),
            "clearance cookie and user agent must not be logged: {logs:?}"
        );
    }

    #[tokio::test]
    async fn turnstile_combo_clearance_is_reused_without_extra_cf_clearance_calls() {
        let violations = new_violations();
        let host = MockHost::new({
            let violations = violations.clone();
            move |request| match (request.method.as_str(), request.path_without_query().as_str()) {
                ("GET", "/api/status") => MockResponse::ok(json!({
                    "success": true,
                    "data": {
                        "system_name": "New API",
                        "quota_per_unit": 500000,
                        "password_login_enabled": true,
                        "password_login_encryption_enabled": false,
                        "turnstile_check": true,
                        "turnstile_site_key": "site-key",
                        "checkin_enabled": true
                    }
                })),
                ("POST", "/api/user/login") => {
                    expect_eq(
                        &violations,
                        "login turnstile query",
                        mock_query_param(request, "turnstile").as_deref(),
                        Some("tok-1"),
                    );
                    expect_header(&violations, request, "cookie", "cf_clearance=combo-1");
                    expect_header(&violations, request, "user-agent", "Combo-UA");
                    MockResponse::ok(json!({"success": true, "data": {"id": 7, "username": "alice"}}))
                        .cookie("session=combo; Path=/")
                }
                ("GET", "/api/user/self") => {
                    expect_header_contains(&violations, request, "cookie", "session=combo");
                    expect_header_contains(&violations, request, "cookie", "cf_clearance=combo-1");
                    expect_header(&violations, request, "user-agent", "Combo-UA");
                    MockResponse::ok(json!({
                        "success": true,
                        "data": {"id": 7, "username": "alice", "quota": 1000000, "used_quota": 0}
                    }))
                }
                other => {
                    record_violation(&violations, format!("unexpected {other:?} {}", request.url));
                    MockResponse::text(404, "not found")
                }
            }
        });
        host.set_captcha_route(|payload| {
            if payload["kind"] == "cf_clearance" {
                return Err(
                    "cf_clearance must not be solved when the turnstile combo already returned one"
                        .to_string(),
                );
            }
            Ok(json!({
                "token": "tok-1",
                "userAgent": "Combo-UA",
                "cfClearance": {
                    "cookie": "cf_clearance=combo-1",
                    "name": "cf_clearance",
                    "value": "combo-1",
                    "domain": ".site.example",
                    "path": "/",
                    "httpOnly": true,
                    "secure": true
                }
            }))
        });

        let result = run_task_js_with_captcha(
            host.clone(),
            password_form(),
            "action",
            Some("test_login"),
            None,
        )
        .await
        .expect("combo clearance login");
        expect_no_violations(&violations);
        assert_eq!(result["level"], "success");
        let captcha_requests = host.captcha_requests();
        assert_eq!(captcha_requests.len(), 1, "{captcha_requests:?}");
        assert_eq!(captcha_requests[0]["kind"], "turnstile");
        assert_eq!(host.requests_matching("GET", "/api/user/self").len(), 1);
        let logs = host.logs.lock().unwrap().clone();
        assert!(
            !logs.iter().any(|line| {
                line.contains("combo-1") || line.contains("Combo-UA") || line.contains("tok-1")
            }),
            "{logs:?}"
        );
        let stored: Value = serde_json::from_str(
            &host
                .storage_map()
                .get("newapi_cf_clearance_v1")
                .expect("combo cf_clearance persisted to task storage")
                .clone(),
        )
        .unwrap();
        assert_eq!(stored["baseUrl"], "https://site.example");
        assert_eq!(stored["cookie"], "cf_clearance=combo-1");
        assert_eq!(stored["userAgent"], "Combo-UA");
    }

    #[tokio::test]
    async fn preview_mode_never_reads_or_deletes_persisted_cf_clearance() {
        let violations = new_violations();
        let host = MockHost::new({
            let violations = violations.clone();
            move |request| match (request.method.as_str(), request.path_without_query().as_str()) {
                ("GET", "/api/status") => {
                    expect_header(&violations, request, "user-agent", DEFAULT_SITE_USER_AGENT);
                    expect_eq(
                        &violations,
                        "preview must not load cf_clearance cookie",
                        request
                            .header("cookie")
                            .map(|value| value.contains("cf_clearance"))
                            .unwrap_or(false),
                        false,
                    );
                    MockResponse::ok(json!({
                        "success": true,
                        "data": {"system_name": "New API", "quota_per_unit": 500000}
                    }))
                }
                ("GET", "/api/user/self") => {
                    expect_header(&violations, request, "user-agent", DEFAULT_SITE_USER_AGENT);
                    expect_eq(
                        &violations,
                        "preview must not attach cf_clearance cookie",
                        request
                            .header("cookie")
                            .map(|value| value.contains("cf_clearance"))
                            .unwrap_or(false),
                        false,
                    );
                    MockResponse::ok(json!({
                        "success": true,
                        "data": {"id": 7, "username": "preview-user", "quota": 1000000, "used_quota": 0}
                    }))
                }
                other => {
                    record_violation(&violations, format!("unexpected {other:?} {}", request.url));
                    MockResponse::text(404, "not found")
                }
            }
        });
        host.set_captcha_route(|_payload| Err("preview must not solve".to_string()));
        seed_cf_clearance_cache(
            &host,
            "https://site.example",
            "cf_clearance=preview-1",
            "Preview-UA",
            cf_clearance_now_ms(),
        );
        let seeded = host
            .storage_map()
            .get("newapi_cf_clearance_v1")
            .cloned()
            .unwrap();
        let mut form = base_form("cookie");
        form["cookie"] = json!("session=preview");

        let result = run_task_js_with_captcha(
            host.clone(),
            form,
            "preview",
            Some("test_login"),
            None,
        )
        .await
        .expect("preview cookie validation");
        expect_no_violations(&violations);
        assert_eq!(result["level"], "success");
        assert!(host.captcha_requests().is_empty());
        assert_eq!(
            host.storage_map().get("newapi_cf_clearance_v1").cloned(),
            Some(seeded),
            "preview must leave persisted cf_clearance untouched"
        );
    }

    #[tokio::test]
    async fn repeated_cloudflare_challenge_clears_persisted_clearance_before_throwing() {
        let challenge_html = r#"<!doctype html><html><head><title>Just a moment...</title><script src="https://challenges.cloudflare.com/cdn-cgi/challenge-platform/h/b/orchestrate/chl_page/v1"></script></head><body>Checking your browser before accessing</body></html>"#;
        let solve_count = Arc::new(AtomicUsize::new(0));
        let host = MockHost::new({
            let challenge_html = challenge_html.to_string();
            move |request| match (request.method.as_str(), request.path_without_query().as_str()) {
                ("GET", "/api/status") => MockResponse::ok(json!({
                    "success": true,
                    "data": {"system_name": "New API", "quota_per_unit": 500000}
                })),
                ("GET", "/api/user/self") => MockResponse::text(403, &challenge_html),
                other => {
                    let _ = other;
                    MockResponse::text(404, "not found")
                }
            }
        });
        host.set_captcha_route({
            let solve_count = solve_count.clone();
            move |_payload| {
                let index = solve_count.fetch_add(1, Ordering::SeqCst);
                Ok(json!({
                    "cookie": format!("cf_clearance=loop-{}", index + 1),
                    "name": "cf_clearance",
                    "value": format!("loop-{}", index + 1),
                    "userAgent": "Loop-UA"
                }))
            }
        });
        let mut form = base_form("cookie");
        form["cookie"] = json!("session=loop");
        form["cookieUserId"] = json!("7");
        form["mode"] = json!("login_keepalive");

        let error = run_task_js_with_captcha(host.clone(), form, "schedule", None, None)
            .await
            .expect_err("repeated challenge must fail");
        assert!(
            error.contains("站点触发 Cloudflare 整页挑战，CF 自动求解后仍被拦截（HTTP 403）"),
            "{error}"
        );
        assert_eq!(host.captcha_requests().len(), 2);
        assert!(
            !host.storage_map().contains_key("newapi_cf_clearance_v1"),
            "failed clearance must not stay in task storage: {:?}",
            host.storage_map()
        );
    }

    #[tokio::test]
    async fn preview_mode_with_turnstile_never_calls_captcha_solver() {
        let host = MockHost::new(|request| match (request.method.as_str(), request.path_without_query().as_str()) {
            ("GET", "/api/status") => MockResponse::ok(json!({
                "success": true,
                "data": {
                    "system_name": "New API",
                    "quota_per_unit": 500000,
                    "password_login_enabled": true,
                    "turnstile_check": true,
                    "turnstile_site_key": "site-key",
                    "checkin_enabled": true
                }
            })),
            other => {
                let _ = other;
                MockResponse::text(404, "not found")
            }
        });
        host.set_captcha_route(|_payload| {
            Err("preview must not call the captcha service".to_string())
        });

        let error = run_task_js_with_captcha(
            host.clone(),
            password_form(),
            "preview",
            Some("test_login"),
            None,
        )
        .await
        .expect_err("preview cannot call the captcha service");
        assert!(
            error.contains("预览")
                && error.contains("Turnstile")
                && error.contains("访问令牌")
                && error.contains("浏览器 Cookie"),
            "{error}"
        );
        assert!(host.captcha_requests().is_empty());
    }

    #[tokio::test]
    async fn login_turnstile_without_captcha_permission_keeps_friendly_fallback() {
        let host = MockHost::new(|request| match (request.method.as_str(), request.path_without_query().as_str()) {
            ("GET", "/api/status") => MockResponse::ok(json!({
                "success": true,
                "data": {
                    "system_name": "New API",
                    "quota_per_unit": 500000,
                    "password_login_enabled": true,
                    "turnstile_check": true,
                    "turnstile_site_key": "site-key",
                    "checkin_enabled": true
                }
            })),
            other => {
                let _ = other;
                MockResponse::text(404, "not found")
            }
        });

        let error = run_task_js(
            host.clone(),
            password_form(),
            "action",
            Some("test_login"),
            None,
        )
        .await
        .expect_err("turnstile login must fail without captcha permission");
        assert!(
            error.contains("Turnstile")
                && error.contains("访问令牌")
                && error.contains("浏览器 Cookie"),
            "{error}"
        );
        assert!(host.captcha_requests().is_empty());
        assert!(host.requests_matching("POST", "/api/user/login").is_empty());
    }

    #[tokio::test]
    async fn cloudflare_cf_mitigated_header_also_triggers_clearance() {
        let status_blocked = Arc::new(AtomicBool::new(true));
        let host = MockHost::new({
            let status_blocked = status_blocked.clone();
            move |request| match (request.method.as_str(), request.path_without_query().as_str()) {
                ("GET", "/api/status") => {
                    if status_blocked.load(Ordering::SeqCst) {
                        MockResponse::ok(json!({
                            "success": true,
                            "data": {"system_name": "New API", "quota_per_unit": 500000}
                        }))
                        .header("Cf-Mitigated", "challenge")
                    } else {
                        MockResponse::ok(json!({
                            "success": true,
                            "data": {
                                "system_name": "New API",
                                "quota_per_unit": 500000,
                                "checkin_enabled": true
                            }
                        }))
                    }
                }
                ("GET", "/api/user/self") => MockResponse::ok(json!({
                    "success": true,
                    "data": {"id": 7, "username": "cf-user", "quota": 1000000, "used_quota": 0}
                })),
                other => {
                    let _ = other;
                    MockResponse::text(404, "not found")
                }
            }
        });
        host.set_captcha_route({
            let status_blocked = status_blocked.clone();
            move |_payload| {
                status_blocked.store(false, Ordering::SeqCst);
                Ok(json!({
                    "cookie": "cf_clearance=header-1",
                    "name": "cf_clearance",
                    "value": "header-1",
                    "userAgent": "Header-UA"
                }))
            }
        });
        let mut form = base_form("cookie");
        form["cookie"] = json!("session=header");
        form["cookieUserId"] = json!("7");
        form["mode"] = json!("login_keepalive");

        let result = run_task_js_with_captcha(host.clone(), form, "schedule", None, None)
            .await
            .expect("cf-mitigated header solved transparently");
        assert_eq!(result["level"], "success");
        let captcha_requests = host.captcha_requests();
        assert_eq!(captcha_requests.len(), 1, "{captcha_requests:?}");
        assert_eq!(captcha_requests[0]["kind"], "cf_clearance");
        assert_eq!(host.requests_matching("GET", "/api/status").len(), 2);
    }

    #[tokio::test]
    async fn cloudflare_challenge_proxy_required_error_adds_http_proxy_hint() {
        let host = MockHost::new(|request| match (request.method.as_str(), request.path_without_query().as_str()) {
            ("GET", "/api/status") => MockResponse::ok(json!({
                "success": true,
                "data": {
                    "system_name": "New API",
                    "quota_per_unit": 500000,
                    "checkin_enabled": true
                }
            })),
            ("GET", "/api/user/self") => MockResponse::text(
                403,
                "<!doctype html><html><head><title>Just a moment...</title></head><body>challenge-platform</body></html>",
            ),
            other => {
                let _ = other;
                MockResponse::text(404, "not found")
            }
        });
        host.set_captcha_route(|_payload| {
            Err("a proxy is required for this captcha task (ERROR_PROXY_REQUIRED)".to_string())
        });
        let mut form = base_form("cookie");
        form["cookie"] = json!("session=proxy");
        form["cookieUserId"] = json!("7");
        form["mode"] = json!("login_keepalive");

        let error = run_task_js_with_captcha(host.clone(), form, "schedule", None, None)
            .await
            .expect_err("proxy requirement must surface");
        assert!(
            error.contains("站点触发 Cloudflare 整页挑战，CF 自动求解失败")
                && error.contains("ERROR_PROXY_REQUIRED")
                && error.contains("请在任务页「CF 自动求解」中选择可用的 HTTP 出口代理后重试"),
            "{error}"
        );
        assert_eq!(host.captcha_requests().len(), 1);
    }

    #[tokio::test]
    async fn site_headers_use_default_user_agent_until_clearance_binds_one() {
        let violations = new_violations();
        let status_blocked = Arc::new(AtomicBool::new(true));
        let challenge_html = r#"<!doctype html><html><head><title>Just a moment...</title><script src="https://challenges.cloudflare.com/cdn-cgi/challenge-platform/h/b/orchestrate/chl_page/v1"></script></head><body>Checking your browser before accessing</body></html>"#;
        let host = MockHost::new({
            let violations = violations.clone();
            let status_blocked = status_blocked.clone();
            let challenge_html = challenge_html.to_string();
            move |request| match (request.method.as_str(), request.path_without_query().as_str()) {
                ("GET", "/api/status") => {
                    expect_header(
                        &violations,
                        request,
                        "accept-language",
                        "zh-CN,zh;q=0.9,en;q=0.8",
                    );
                    if status_blocked.load(Ordering::SeqCst) {
                        expect_header(&violations, request, "user-agent", DEFAULT_SITE_USER_AGENT);
                        MockResponse::text(403, &challenge_html)
                    } else {
                        expect_header(&violations, request, "user-agent", "Bound-UA");
                        expect_header_contains(&violations, request, "cookie", "cf_clearance=ua-1");
                        MockResponse::ok(json!({
                            "success": true,
                            "data": {
                                "system_name": "New API",
                                "quota_per_unit": 500000,
                                "checkin_enabled": true
                            }
                        }))
                    }
                }
                ("GET", "/api/user/self") => {
                    expect_header(
                        &violations,
                        request,
                        "accept-language",
                        "zh-CN,zh;q=0.9,en;q=0.8",
                    );
                    expect_header(&violations, request, "user-agent", "Bound-UA");
                    expect_header_contains(&violations, request, "cookie", "session=ua");
                    expect_header_contains(&violations, request, "cookie", "cf_clearance=ua-1");
                    MockResponse::ok(json!({
                        "success": true,
                        "data": {"id": 7, "username": "cf-user", "quota": 1000000, "used_quota": 0}
                    }))
                }
                other => {
                    record_violation(&violations, format!("unexpected {other:?} {}", request.url));
                    MockResponse::text(404, "not found")
                }
            }
        });
        host.set_captcha_route({
            let status_blocked = status_blocked.clone();
            move |_payload| {
                status_blocked.store(false, Ordering::SeqCst);
                Ok(json!({
                    "cookie": "cf_clearance=ua-1",
                    "name": "cf_clearance",
                    "value": "ua-1",
                    "userAgent": "Bound-UA"
                }))
            }
        });
        let mut form = base_form("cookie");
        form["cookie"] = json!("session=ua");
        form["cookieUserId"] = json!("7");
        form["mode"] = json!("login_keepalive");

        let result = run_task_js_with_captcha(host.clone(), form, "schedule", None, None)
            .await
            .expect("headers switch to the clearance-bound user agent");
        expect_no_violations(&violations);
        assert_eq!(result["level"], "success");
        assert_eq!(host.requests_matching("GET", "/api/user/self").len(), 1);
        assert_eq!(host.captcha_requests().len(), 1);
    }

    #[tokio::test]
    async fn cached_cf_clearance_is_reused_across_runs_without_solving() {
        let violations = new_violations();
        let host = MockHost::new({
            let violations = violations.clone();
            move |request| match (request.method.as_str(), request.path_without_query().as_str()) {
                ("GET", "/api/status") => {
                    expect_header(&violations, request, "user-agent", "Cached-UA");
                    expect_header_contains(&violations, request, "cookie", "cf_clearance=cached-1");
                    MockResponse::ok(json!({
                        "success": true,
                        "data": {
                            "system_name": "New API",
                            "quota_per_unit": 500000,
                            "checkin_enabled": true
                        }
                    }))
                }
                ("GET", "/api/user/self") => {
                    expect_header(&violations, request, "user-agent", "Cached-UA");
                    expect_header_contains(&violations, request, "cookie", "session=cached");
                    expect_header_contains(&violations, request, "cookie", "cf_clearance=cached-1");
                    MockResponse::ok(json!({
                        "success": true,
                        "data": {"id": 7, "username": "cached-user", "quota": 1000000, "used_quota": 0}
                    }))
                }
                other => {
                    record_violation(&violations, format!("unexpected {other:?} {}", request.url));
                    MockResponse::text(404, "not found")
                }
            }
        });
        host.set_captcha_route(|_payload| {
            Err("cached cf_clearance must not trigger a solver call".to_string())
        });
        seed_cf_clearance_cache(
            &host,
            "https://site.example",
            "cf_clearance=cached-1",
            "Cached-UA",
            cf_clearance_now_ms() - 60_000,
        );
        let mut form = base_form("cookie");
        form["cookie"] = json!("session=cached");
        form["cookieUserId"] = json!("7");
        form["mode"] = json!("login_keepalive");

        let result = run_task_js_with_captcha(host.clone(), form, "schedule", None, None)
            .await
            .expect("cached clearance reused");
        expect_no_violations(&violations);
        assert_eq!(result["level"], "success");
        assert!(host.captcha_requests().is_empty());
        let stored: Value = serde_json::from_str(
            &host
                .storage_map()
                .get("newapi_cf_clearance_v1")
                .cloned()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(stored["cookie"], "cf_clearance=cached-1");
        assert_eq!(stored["userAgent"], "Cached-UA");
    }

    #[tokio::test]
    async fn expired_cf_clearance_cache_is_not_sent() {
        let violations = new_violations();
        let host = MockHost::new({
            let violations = violations.clone();
            move |request| match (request.method.as_str(), request.path_without_query().as_str()) {
                ("GET", "/api/status") => {
                    expect_header(&violations, request, "user-agent", DEFAULT_SITE_USER_AGENT);
                    expect_eq(
                        &violations,
                        "expired clearance cookie must not be sent",
                        request.header("cookie"),
                        None,
                    );
                    MockResponse::ok(json!({
                        "success": true,
                        "data": {
                            "system_name": "New API",
                            "quota_per_unit": 500000,
                            "checkin_enabled": true
                        }
                    }))
                }
                ("GET", "/api/user/self") => {
                    expect_header(&violations, request, "user-agent", DEFAULT_SITE_USER_AGENT);
                    expect_header(&violations, request, "cookie", "session=expired");
                    MockResponse::ok(json!({
                        "success": true,
                        "data": {"id": 7, "username": "expired-user", "quota": 1000000, "used_quota": 0}
                    }))
                }
                other => {
                    record_violation(&violations, format!("unexpected {other:?} {}", request.url));
                    MockResponse::text(404, "not found")
                }
            }
        });
        host.set_captcha_route(|_payload| Err("expired clearance must not solve".to_string()));
        seed_cf_clearance_cache(
            &host,
            "https://site.example",
            "cf_clearance=expired-1",
            "Expired-UA",
            cf_clearance_now_ms() - 24 * 60 * 60 * 1000 - 60_000,
        );
        let mut form = base_form("cookie");
        form["cookie"] = json!("session=expired");
        form["cookieUserId"] = json!("7");
        form["mode"] = json!("login_keepalive");

        let result = run_task_js_with_captcha(host.clone(), form, "schedule", None, None)
            .await
            .expect("expired clearance ignored");
        expect_no_violations(&violations);
        assert_eq!(result["level"], "success");
        assert!(host.captcha_requests().is_empty());
    }

    #[tokio::test]
    async fn stale_cached_cf_clearance_is_cleared_and_refreshed_on_challenge() {
        let violations = new_violations();
        let status_blocked = Arc::new(AtomicBool::new(true));
        let challenge_html = r#"<!doctype html><html><head><title>Just a moment...</title><script src="https://challenges.cloudflare.com/cdn-cgi/challenge-platform/h/b/orchestrate/chl_page/v1"></script></head><body>Checking your browser before accessing</body></html>"#;
        let host = MockHost::new({
            let violations = violations.clone();
            let status_blocked = status_blocked.clone();
            let challenge_html = challenge_html.to_string();
            move |request| match (request.method.as_str(), request.path_without_query().as_str()) {
                ("GET", "/api/status") => {
                    if status_blocked.load(Ordering::SeqCst) {
                        expect_header(&violations, request, "user-agent", "Stale-UA");
                        expect_header_contains(&violations, request, "cookie", "cf_clearance=stale-1");
                        MockResponse::text(403, &challenge_html)
                    } else {
                        expect_header(&violations, request, "user-agent", "Fresh-UA");
                        expect_header_contains(&violations, request, "cookie", "cf_clearance=fresh-1");
                        expect_eq(
                            &violations,
                            "stale clearance must be replaced",
                            request.header("cookie").unwrap_or("").contains("stale-1"),
                            false,
                        );
                        MockResponse::ok(json!({
                            "success": true,
                            "data": {
                                "system_name": "New API",
                                "quota_per_unit": 500000,
                                "checkin_enabled": true
                            }
                        }))
                    }
                }
                ("GET", "/api/user/self") => {
                    expect_header(&violations, request, "user-agent", "Fresh-UA");
                    expect_header_contains(&violations, request, "cookie", "session=stale");
                    expect_header_contains(&violations, request, "cookie", "cf_clearance=fresh-1");
                    MockResponse::ok(json!({
                        "success": true,
                        "data": {"id": 7, "username": "stale-user", "quota": 1000000, "used_quota": 0}
                    }))
                }
                other => {
                    record_violation(&violations, format!("unexpected {other:?} {}", request.url));
                    MockResponse::text(404, "not found")
                }
            }
        });
        host.set_captcha_route({
            let status_blocked = status_blocked.clone();
            move |payload| {
                assert_eq!(payload["kind"], "cf_clearance");
                status_blocked.store(false, Ordering::SeqCst);
                Ok(json!({
                    "cookie": "cf_clearance=fresh-1",
                    "name": "cf_clearance",
                    "value": "fresh-1",
                    "userAgent": "Fresh-UA"
                }))
            }
        });
        seed_cf_clearance_cache(
            &host,
            "https://site.example",
            "cf_clearance=stale-1",
            "Stale-UA",
            cf_clearance_now_ms() - 60_000,
        );
        let mut form = base_form("cookie");
        form["cookie"] = json!("session=stale");
        form["cookieUserId"] = json!("7");
        form["mode"] = json!("login_keepalive");

        let result = run_task_js_with_captcha(host.clone(), form, "schedule", None, None)
            .await
            .expect("stale clearance refreshed after challenge");
        expect_no_violations(&violations);
        assert_eq!(result["level"], "success");
        let captcha_requests = host.captcha_requests();
        assert_eq!(captcha_requests.len(), 1, "{captcha_requests:?}");
        assert_eq!(captcha_requests[0]["kind"], "cf_clearance");
        let stored: Value = serde_json::from_str(
            &host
                .storage_map()
                .get("newapi_cf_clearance_v1")
                .cloned()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(stored["baseUrl"], "https://site.example");
        assert_eq!(stored["cookie"], "cf_clearance=fresh-1");
        assert_eq!(stored["userAgent"], "Fresh-UA");
        let logs = host.logs.lock().unwrap().clone();
        assert!(
            logs.iter().any(|line| line.contains("CF 整页挑战求解完成")),
            "{logs:?}"
        );
        assert!(
            !logs.iter().any(|line| {
                line.contains("fresh-1") || line.contains("stale-1") || line.contains("Fresh-UA")
            }),
            "clearance cookie and user agent must not be logged: {logs:?}"
        );
        let message = result["message"].as_str().unwrap();
        assert!(
            !message.contains("fresh-1") && !message.contains("stale-1"),
            "{message}"
        );
        let status = result["status"].to_string();
        assert!(
            !status.contains("fresh-1") && !status.contains("stale-1"),
            "{status}"
        );
    }

    #[tokio::test]
    async fn clear_session_removes_persisted_cf_clearance() {
        let host = MockHost::new(|_request| MockResponse::text(404, "not found"));
        seed_cf_clearance_cache(
            &host,
            "https://site.example",
            "cf_clearance=clear-me",
            "Clear-UA",
            cf_clearance_now_ms(),
        );
        host.storage.lock().unwrap().insert(
            "newapi_session_v1".to_string(),
            json!({
                "baseUrl": "https://site.example",
                "cookie": "session=cookie",
                "userId": "7"
            })
            .to_string(),
        );

        let result = run_task_js(
            host.clone(),
            base_form("cookie"),
            "action",
            Some("clear_session"),
            None,
        )
        .await
        .expect("clear_session clears cached clearance");
        assert_eq!(result["level"], "info");
        assert!(result["message"].as_str().unwrap().contains("已清除本地缓存"));
        let storage = host.storage_map();
        assert!(!storage.contains_key("newapi_cf_clearance_v1"), "{storage:?}");
        assert!(!storage.contains_key("newapi_session_v1"), "{storage:?}");
        assert!(host.requests().is_empty());
        let logs = host.logs.lock().unwrap().clone();
        assert!(
            !logs
                .iter()
                .any(|line| line.contains("clear-me") || line.contains("Clear-UA")),
            "{logs:?}"
        );
    }

    #[tokio::test]
    async fn token_mode_pow_checkin_solves_native_challenge_and_succeeds() {
        let violations = new_violations();
        let quota = Arc::new(Mutex::new(1_000_000i64));
        let prefix = "pow-fixed-prefix-";
        let host = MockHost::new({
            let violations = violations.clone();
            let quota = quota.clone();
            move |request| match (request.method.as_str(), request.path_without_query().as_str()) {
                ("GET", "/api/status") => MockResponse::ok(json!({
                    "success": true,
                    "data": {
                        "checkin_enabled": true,
                        "pow_enabled": true,
                        "pow_mode": "replace",
                        "turnstile_check": true,
                        "quota_per_unit": 500000
                    }
                })),
                ("GET", "/api/user/self") => {
                    expect_header(&violations, request, "authorization", "Bearer token-pow");
                    expect_header(&violations, request, "new-api-user", "7");
                    let current_quota = *quota.lock().unwrap();
                    MockResponse::ok(json!({
                        "success": true,
                        "data": {"id": 7, "username": "alice", "quota": current_quota, "used_quota": 0}
                    }))
                }
                ("GET", "/api/user/checkin") => {
                    expect_eq(
                        &violations,
                        "checkin pre-read carries month query",
                        request.path().contains("month="),
                        true,
                    );
                    MockResponse::ok(json!({
                        "success": true,
                        "data": {"enabled": true, "stats": {"checked_in_today": false, "records": []}}
                    }))
                }
                ("GET", "/api/user/pow/challenge") => {
                    expect_header(&violations, request, "authorization", "Bearer token-pow");
                    expect_eq(
                        &violations,
                        "pow challenge request asks for checkin action",
                        mock_query_param(request, "action").as_deref(),
                        Some("checkin"),
                    );
                    MockResponse::ok(json!({
                        "success": true,
                        "data": {"challenge_id": "cid-1", "prefix": prefix, "difficulty": 10}
                    }))
                }
                ("POST", "/api/user/checkin") => {
                    expect_header(&violations, request, "authorization", "Bearer token-pow");
                    let challenge_id = mock_query_param(request, "pow_challenge");
                    let nonce = mock_query_param(request, "pow_nonce");
                    let valid_nonce = nonce
                        .as_deref()
                        .map(|value| pow_nonce_matches_difficulty(prefix, value, 10))
                        .unwrap_or(false);
                    if challenge_id.as_deref() == Some("cid-1") && valid_nonce {
                        *quota.lock().unwrap() += 5000;
                        MockResponse::ok(json!({
                            "success": true,
                            "message": "签到成功",
                            "data": {"quota_awarded": 5000}
                        }))
                    } else {
                        record_violation(
                            &violations,
                            format!(
                                "checkin post pow params invalid: challenge={challenge_id:?}, nonce={nonce:?}"
                            ),
                        );
                        MockResponse::ok(json!({
                            "success": false,
                            "message": "PoW challenge and nonce are required"
                        }))
                    }
                }
                other => {
                    record_violation(&violations, format!("unexpected {other:?} {}", request.url));
                    MockResponse::text(404, "not found")
                }
            }
        });
        let mut form = base_form("token");
        form["accessToken"] = json!("token-pow");
        form["userId"] = json!("7");

        let result = run_task_js(host.clone(), form, "schedule", None, None)
            .await
            .expect("pow checkin succeeds with native solver");
        expect_no_violations(&violations);
        assert_eq!(result["level"], "success");
        assert!(result["message"].as_str().unwrap().contains("签到成功"));
        assert_eq!(result["status"]["todayCheckin"], "签到 +$0.01");
        assert_eq!(result["status"]["quota"], "$2.01 (+$0.01)");
        let challenge_requests = host.requests_matching("GET", "/api/user/pow/challenge");
        assert_eq!(challenge_requests.len(), 1, "{challenge_requests:?}");
        let checkin_posts = host.requests_matching("POST", "/api/user/checkin");
        assert_eq!(checkin_posts.len(), 1);
        assert_eq!(
            mock_query_param(&checkin_posts[0], "pow_challenge").as_deref(),
            Some("cid-1")
        );
        assert_eq!(
            mock_query_param(&checkin_posts[0], "turnstile"),
            None,
            "replace-mode pow checkin must not send turnstile"
        );
        let nonce = mock_query_param(&checkin_posts[0], "pow_nonce").expect("pow_nonce query param");
        assert_eq!(nonce.len(), 8, "{nonce}");
        assert!(
            nonce
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
            "{nonce}"
        );
        assert!(
            pow_nonce_matches_difficulty(prefix, &nonce, 10),
            "nonce {nonce} must satisfy the 10-bit difficulty"
        );
        let logs = host.logs.lock().unwrap().clone();
        assert!(
            logs.iter().any(|line| line.contains("PoW 挑战计算完成")),
            "{logs:?}"
        );
    }

    #[tokio::test]
    async fn token_mode_pow_checkin_retries_after_expired_challenge() {
        let violations = new_violations();
        let quota = Arc::new(Mutex::new(1_000_000i64));
        let challenge_seq = Arc::new(AtomicUsize::new(0));
        let post_count = Arc::new(AtomicUsize::new(0));
        let host = MockHost::new({
            let violations = violations.clone();
            let quota = quota.clone();
            let challenge_seq = challenge_seq.clone();
            let post_count = post_count.clone();
            move |request| match (request.method.as_str(), request.path_without_query().as_str()) {
                ("GET", "/api/status") => MockResponse::ok(json!({
                    "success": true,
                    "data": {
                        "checkin_enabled": true,
                        "pow_enabled": true,
                        "pow_mode": "replace",
                        "turnstile_check": true,
                        "quota_per_unit": 500000
                    }
                })),
                ("GET", "/api/user/self") => {
                    let current_quota = *quota.lock().unwrap();
                    MockResponse::ok(json!({
                        "success": true,
                        "data": {"id": 7, "username": "alice", "quota": current_quota, "used_quota": 0}
                    }))
                }
                ("GET", "/api/user/checkin") => MockResponse::ok(json!({
                    "success": true,
                    "data": {"enabled": true, "stats": {"checked_in_today": false, "records": []}}
                })),
                ("GET", "/api/user/pow/challenge") => {
                    expect_eq(
                        &violations,
                        "pow challenge request asks for checkin action",
                        mock_query_param(request, "action").as_deref(),
                        Some("checkin"),
                    );
                    let index = challenge_seq.fetch_add(1, Ordering::SeqCst) + 1;
                    MockResponse::ok(json!({
                        "success": true,
                        "data": {
                            "challenge_id": format!("cid-{index}"),
                            "prefix": format!("retry-prefix-{index}-"),
                            "difficulty": 10
                        }
                    }))
                }
                ("POST", "/api/user/checkin") => {
                    let post_index = post_count.fetch_add(1, Ordering::SeqCst);
                    let challenge_id = mock_query_param(request, "pow_challenge").unwrap_or_default();
                    let nonce = mock_query_param(request, "pow_nonce").unwrap_or_default();
                    if post_index == 0 {
                        expect_eq(
                            &violations,
                            "first post uses the first challenge",
                            challenge_id.as_str(),
                            "cid-1",
                        );
                        expect_eq(
                            &violations,
                            "first post nonce satisfies the difficulty",
                            pow_nonce_matches_difficulty("retry-prefix-1-", &nonce, 10),
                            true,
                        );
                        return MockResponse::ok(json!({
                            "success": false,
                            "message": "PoW challenge expired"
                        }));
                    }
                    if challenge_id == "cid-2"
                        && pow_nonce_matches_difficulty("retry-prefix-2-", &nonce, 10)
                    {
                        *quota.lock().unwrap() += 5000;
                        MockResponse::ok(json!({
                            "success": true,
                            "message": "签到成功",
                            "data": {"quota_awarded": 5000}
                        }))
                    } else {
                        record_violation(
                            &violations,
                            format!(
                                "retry post pow params invalid: challenge={challenge_id}, nonce={nonce}"
                            ),
                        );
                        MockResponse::ok(json!({
                            "success": false,
                            "message": "PoW challenge and nonce are required"
                        }))
                    }
                }
                other => {
                    record_violation(&violations, format!("unexpected {other:?} {}", request.url));
                    MockResponse::text(404, "not found")
                }
            }
        });
        let mut form = base_form("token");
        form["accessToken"] = json!("token-pow");
        form["userId"] = json!("7");

        let result = run_task_js(host.clone(), form, "schedule", None, None)
            .await
            .expect("expired pow challenge retried with a fresh challenge");
        expect_no_violations(&violations);
        assert_eq!(result["level"], "success");
        assert_eq!(result["status"]["todayCheckin"], "签到 +$0.01");
        assert_eq!(result["status"]["quota"], "$2.01 (+$0.01)");
        let challenge_requests = host.requests_matching("GET", "/api/user/pow/challenge");
        assert_eq!(challenge_requests.len(), 2, "{challenge_requests:?}");
        let checkin_posts = host.requests_matching("POST", "/api/user/checkin");
        assert_eq!(checkin_posts.len(), 2);
        assert_eq!(
            mock_query_param(&checkin_posts[0], "pow_challenge").as_deref(),
            Some("cid-1")
        );
        assert_eq!(
            mock_query_param(&checkin_posts[1], "pow_challenge").as_deref(),
            Some("cid-2")
        );
        let retry_nonce =
            mock_query_param(&checkin_posts[1], "pow_nonce").expect("retry pow_nonce query param");
        assert!(
            pow_nonce_matches_difficulty("retry-prefix-2-", &retry_nonce, 10),
            "retry nonce {retry_nonce} must satisfy the 10-bit difficulty"
        );
        let logs = host.logs.lock().unwrap().clone();
        assert!(
            logs.iter()
                .any(|line| line.contains("签到提示 PoW 校验失败，重新获取挑战并计算后重试")),
            "{logs:?}"
        );
    }

    #[tokio::test]
    async fn auto_fallback_pow_degrades_to_pow_when_turnstile_solver_is_unavailable() {
        let violations = new_violations();
        let quota = Arc::new(Mutex::new(1_000_000i64));
        let prefix = "fallback-prefix-";
        let host = MockHost::new({
            let violations = violations.clone();
            let quota = quota.clone();
            move |request| match (request.method.as_str(), request.path_without_query().as_str()) {
                ("GET", "/api/status") => MockResponse::ok(json!({
                    "success": true,
                    "data": {
                        "system_name": "New API",
                        "quota_per_unit": 500000,
                        "checkin_enabled": true,
                        "pow_enabled": true,
                        "pow_mode": "fallback",
                        "turnstile_check": true,
                        "turnstile_site_key": "site-key"
                    }
                })),
                ("GET", "/api/user/self") => {
                    expect_header(&violations, request, "authorization", "Bearer token-fallback");
                    let current_quota = *quota.lock().unwrap();
                    MockResponse::ok(json!({
                        "success": true,
                        "data": {"id": 7, "username": "alice", "quota": current_quota, "used_quota": 0}
                    }))
                }
                ("GET", "/api/user/checkin") => MockResponse::ok(json!({
                    "success": true,
                    "data": {"enabled": true, "stats": {"checked_in_today": false, "records": []}}
                })),
                ("GET", "/api/user/pow/challenge") => {
                    expect_eq(
                        &violations,
                        "fallback checkin requests the checkin action",
                        mock_query_param(request, "action").as_deref(),
                        Some("checkin"),
                    );
                    expect_header(&violations, request, "authorization", "Bearer token-fallback");
                    MockResponse::ok(json!({
                        "success": true,
                        "data": {"challenge_id": "cid-fb", "prefix": prefix, "difficulty": 8}
                    }))
                }
                ("POST", "/api/user/checkin") => {
                    expect_eq(
                        &violations,
                        "fallback turnstile must not be sent",
                        mock_query_param(request, "turnstile"),
                        None,
                    );
                    let challenge_id = mock_query_param(request, "pow_challenge");
                    let nonce = mock_query_param(request, "pow_nonce");
                    if challenge_id.as_deref() == Some("cid-fb")
                        && nonce
                            .as_deref()
                            .is_some_and(|value| pow_nonce_matches_difficulty(prefix, value, 8))
                    {
                        *quota.lock().unwrap() += 5000;
                        MockResponse::ok(json!({
                            "success": true,
                            "message": "签到成功",
                            "data": {"quota_awarded": 5000}
                        }))
                    } else {
                        record_violation(
                            &violations,
                            format!(
                                "fallback pow params invalid: challenge={challenge_id:?}, nonce={nonce:?}"
                            ),
                        );
                        MockResponse::ok(json!({
                            "success": false,
                            "message": "PoW challenge required"
                        }))
                    }
                }
                other => {
                    record_violation(&violations, format!("unexpected {other:?} {}", request.url));
                    MockResponse::text(404, "not found")
                }
            }
        });
        let mut form = base_form("token");
        form["accessToken"] = json!("token-fallback");
        form["userId"] = json!("7");

        let result = run_task_js(host.clone(), form, "schedule", None, None)
            .await
            .expect("fallback without turnstile solver degrades to pow");
        expect_no_violations(&violations);
        assert_eq!(result["level"], "success");
        assert!(result["message"].as_str().unwrap().contains("签到成功"));
        assert_eq!(host.requests_matching("GET", "/api/user/pow/challenge").len(), 1);
        assert_eq!(host.requests_matching("POST", "/api/user/checkin").len(), 1);
        assert!(host.captcha_requests().is_empty());
    }

    #[tokio::test]
    async fn both_challenge_mode_solves_turnstile_then_pow_and_refreshes_pow_after_retry() {
        let violations = new_violations();
        let quota = Arc::new(Mutex::new(1_000_000i64));
        let events = Arc::new(Mutex::new(Vec::<String>::new()));
        let challenge_seq = Arc::new(AtomicUsize::new(0));
        let post_seq = Arc::new(AtomicUsize::new(0));
        let host = MockHost::new({
            let violations = violations.clone();
            let quota = quota.clone();
            let events = events.clone();
            let challenge_seq = challenge_seq.clone();
            let post_seq = post_seq.clone();
            move |request| match (request.method.as_str(), request.path_without_query().as_str()) {
                ("GET", "/api/status") => MockResponse::ok(json!({
                    "success": true,
                    "data": {
                        "system_name": "New API",
                        "quota_per_unit": 500000,
                        "checkin_enabled": true,
                        "pow_enabled": true,
                        "pow_mode": "supplement",
                        "turnstile_check": true,
                        "turnstile_site_key": "site-key"
                    }
                })),
                ("GET", "/api/user/self") => {
                    let current_quota = *quota.lock().unwrap();
                    MockResponse::ok(json!({
                        "success": true,
                        "data": {"id": 7, "username": "alice", "quota": current_quota, "used_quota": 0}
                    }))
                }
                ("GET", "/api/user/checkin") => MockResponse::ok(json!({
                    "success": true,
                    "data": {"enabled": true, "stats": {"checked_in_today": false, "records": []}}
                })),
                ("GET", "/api/user/pow/challenge") => {
                    let index = challenge_seq.fetch_add(1, Ordering::SeqCst) + 1;
                    events.lock().unwrap().push(format!("pow:{index}"));
                    MockResponse::ok(json!({
                        "success": true,
                        "data": {
                            "challenge_id": format!("cid-{index}"),
                            "prefix": format!("both-prefix-{index}-"),
                            "difficulty": 8
                        }
                    }))
                }
                ("POST", "/api/user/checkin") => {
                    let is_first = post_seq.fetch_add(1, Ordering::SeqCst) == 0;
                    let turnstile = mock_query_param(request, "turnstile");
                    let challenge_id = mock_query_param(request, "pow_challenge");
                    let nonce = mock_query_param(request, "pow_nonce").unwrap_or_default();
                    if is_first {
                        expect_eq(&violations, "first turnstile token", turnstile.as_deref(), Some("tok-1"));
                        expect_eq(&violations, "first pow challenge", challenge_id.as_deref(), Some("cid-1"));
                        expect_eq(
                            &violations,
                            "first pow nonce matches first prefix",
                            pow_nonce_matches_difficulty("both-prefix-1-", &nonce, 8),
                            true,
                        );
                        MockResponse::ok(json!({
                            "success": false,
                            "message": "Turnstile token 校验失败"
                        }))
                    } else {
                        expect_eq(&violations, "retry turnstile token", turnstile.as_deref(), Some("tok-2"));
                        expect_eq(&violations, "retry pow challenge", challenge_id.as_deref(), Some("cid-2"));
                        let valid = challenge_id.as_deref() == Some("cid-2")
                            && pow_nonce_matches_difficulty("both-prefix-2-", &nonce, 8);
                        expect_eq(&violations, "retry pow nonce matches fresh prefix", valid, true);
                        if valid {
                            *quota.lock().unwrap() += 5000;
                            MockResponse::ok(json!({
                                "success": true,
                                "message": "签到成功",
                                "data": {"quota_awarded": 5000}
                            }))
                        } else {
                            MockResponse::ok(json!({"success": false, "message": "PoW nonce invalid"}))
                        }
                    }
                }
                other => {
                    record_violation(&violations, format!("unexpected {other:?} {}", request.url));
                    MockResponse::text(404, "not found")
                }
            }
        });
        let captcha_solve_seq = Arc::new(AtomicUsize::new(0));
        host.set_captcha_route({
            let events = events.clone();
            let captcha_solve_seq = captcha_solve_seq.clone();
            move |payload| {
                assert_eq!(payload["kind"], "turnstile");
                let index = captcha_solve_seq.fetch_add(1, Ordering::SeqCst) + 1;
                events.lock().unwrap().push(format!("turnstile:{index}"));
                Ok(json!({
                    "token": format!("tok-{index}"),
                    "userAgent": null,
                    "cfClearance": null
                }))
            }
        });
        let mut form = base_form("token");
        form["accessToken"] = json!("token-both");
        form["userId"] = json!("7");
        form["challengeMode"] = json!("both");

        let result = run_task_js_with_captcha(host.clone(), form, "schedule", None, None)
            .await
            .expect("both challenge mode refreshes pow after turnstile retry");
        expect_no_violations(&violations);
        assert_eq!(result["level"], "success");
        assert!(result["message"].as_str().unwrap().contains("签到成功"));
        assert_eq!(
            events.lock().unwrap().clone(),
            vec![
                "turnstile:1".to_string(),
                "pow:1".to_string(),
                "turnstile:2".to_string(),
                "pow:2".to_string()
            ]
        );
        assert_eq!(host.captcha_requests().len(), 2);
        assert_eq!(host.requests_matching("POST", "/api/user/checkin").len(), 2);
    }

    #[tokio::test]
    async fn password_login_with_pow_replace_uses_login_action_and_completes_checkin() {
        let violations = new_violations();
        let quota = Arc::new(Mutex::new(1_000_000i64));
        let actions = Arc::new(Mutex::new(Vec::<String>::new()));
        let host = MockHost::new({
            let violations = violations.clone();
            let quota = quota.clone();
            let actions = actions.clone();
            move |request| match (request.method.as_str(), request.path_without_query().as_str()) {
                ("GET", "/api/status") => MockResponse::ok(json!({
                    "success": true,
                    "data": {
                        "system_name": "New API",
                        "quota_per_unit": 500000,
                        "password_login_enabled": true,
                        "password_login_encryption_enabled": false,
                        "turnstile_check": true,
                        "turnstile_site_key": "site-key",
                        "checkin_enabled": true,
                        "pow_enabled": true,
                        "pow_mode": "replace"
                    }
                })),
                ("GET", "/api/user/pow/challenge") => {
                    let action = mock_query_param(request, "action").unwrap_or_default();
                    actions.lock().unwrap().push(action.clone());
                    if action == "login" {
                        expect_no_header(&violations, request, "cookie");
                        expect_no_header(&violations, request, "authorization");
                    } else {
                        expect_header_contains(&violations, request, "cookie", "session=login-pow");
                    }
                    MockResponse::ok(json!({
                        "success": true,
                        "data": {
                            "challenge_id": format!("cid-{action}"),
                            "prefix": format!("login-pow-{action}-"),
                            "difficulty": 8
                        }
                    }))
                }
                ("POST", "/api/user/login") => {
                    expect_eq(
                        &violations,
                        "replace mode login must not send a turnstile token",
                        mock_query_param(request, "turnstile").unwrap_or_default(),
                        String::new(),
                    );
                    expect_eq(
                        &violations,
                        "login username",
                        request.json()["username"].as_str(),
                        Some("alice"),
                    );
                    expect_eq(
                        &violations,
                        "login password",
                        request.json()["password"].as_str(),
                        Some("alice-pass"),
                    );
                    expect_eq(
                        &violations,
                        "login pow challenge id",
                        mock_query_param(request, "pow_challenge").as_deref(),
                        Some("cid-login"),
                    );
                    let nonce = mock_query_param(request, "pow_nonce").unwrap_or_default();
                    if pow_nonce_matches_difficulty("login-pow-login-", &nonce, 8) {
                        MockResponse::ok(json!({"success": true, "data": {"id": 7, "username": "alice"}}))
                            .cookie("session=login-pow; Path=/")
                    } else {
                        record_violation(&violations, format!("login pow nonce invalid: {nonce}"));
                        MockResponse::ok(json!({"success": false, "message": "PoW nonce invalid"}))
                    }
                }
                ("GET", "/api/user/self") => {
                    expect_header_contains(&violations, request, "cookie", "session=login-pow");
                    let current_quota = *quota.lock().unwrap();
                    MockResponse::ok(json!({
                        "success": true,
                        "data": {"id": 7, "username": "alice", "quota": current_quota, "used_quota": 0}
                    }))
                }
                ("GET", "/api/user/checkin") => {
                    expect_header_contains(&violations, request, "cookie", "session=login-pow");
                    MockResponse::ok(json!({
                        "success": true,
                        "data": {"enabled": true, "stats": {"checked_in_today": false, "records": []}}
                    }))
                }
                ("POST", "/api/user/checkin") => {
                    expect_header_contains(&violations, request, "cookie", "session=login-pow");
                    expect_eq(
                        &violations,
                        "checkin pow challenge id",
                        mock_query_param(request, "pow_challenge").as_deref(),
                        Some("cid-checkin"),
                    );
                    let nonce = mock_query_param(request, "pow_nonce").unwrap_or_default();
                    if pow_nonce_matches_difficulty("login-pow-checkin-", &nonce, 8) {
                        *quota.lock().unwrap() += 5000;
                        MockResponse::ok(json!({
                            "success": true,
                            "message": "签到成功",
                            "data": {"quota_awarded": 5000}
                        }))
                    } else {
                        record_violation(&violations, format!("checkin pow nonce invalid: {nonce}"));
                        MockResponse::ok(json!({"success": false, "message": "PoW nonce invalid"}))
                    }
                }
                other => {
                    record_violation(&violations, format!("unexpected {other:?} {}", request.url));
                    MockResponse::text(404, "not found")
                }
            }
        });

        let result = run_task_js(host.clone(), password_form(), "schedule", None, None)
            .await
            .expect("password login with pow replace completes checkin");
        expect_no_violations(&violations);
        assert_eq!(result["level"], "success");
        assert!(result["message"].as_str().unwrap().contains("签到成功"));
        assert_eq!(
            actions.lock().unwrap().clone(),
            vec!["login".to_string(), "checkin".to_string()]
        );
        assert_eq!(host.requests_matching("POST", "/api/user/login").len(), 1);
        assert_eq!(host.requests_matching("POST", "/api/user/checkin").len(), 1);
        assert!(host.captcha_requests().is_empty());
    }

    #[tokio::test]
    async fn challenge_mode_pow_forces_pow_without_status_flag() {
        let violations = new_violations();
        let quota = Arc::new(Mutex::new(1_000_000i64));
        let prefix = "fixed-pow-prefix-";
        let host = MockHost::new({
            let violations = violations.clone();
            let quota = quota.clone();
            move |request| match (request.method.as_str(), request.path_without_query().as_str()) {
                ("GET", "/api/status") => MockResponse::ok(json!({
                    "success": true,
                    "data": {
                        "system_name": "New API",
                        "quota_per_unit": 500000,
                        "checkin_enabled": true,
                        "turnstile_check": false
                    }
                })),
                ("GET", "/api/user/self") => {
                    let current_quota = *quota.lock().unwrap();
                    MockResponse::ok(json!({
                        "success": true,
                        "data": {"id": 7, "username": "alice", "quota": current_quota, "used_quota": 0}
                    }))
                }
                ("GET", "/api/user/checkin") => MockResponse::ok(json!({
                    "success": true,
                    "data": {"enabled": true, "stats": {"checked_in_today": false, "records": []}}
                })),
                ("GET", "/api/user/pow/challenge") => MockResponse::ok(json!({
                    "success": true,
                    "data": {"challenge_id": "cid-fixed", "prefix": prefix, "difficulty": 8}
                })),
                ("POST", "/api/user/checkin") => {
                    let nonce = mock_query_param(request, "pow_nonce").unwrap_or_default();
                    if mock_query_param(request, "pow_challenge").as_deref() == Some("cid-fixed")
                        && pow_nonce_matches_difficulty(prefix, &nonce, 8)
                    {
                        *quota.lock().unwrap() += 5000;
                        MockResponse::ok(json!({
                            "success": true,
                            "message": "签到成功",
                            "data": {"quota_awarded": 5000}
                        }))
                    } else {
                        record_violation(&violations, format!("forced pow params invalid: nonce={nonce}"));
                        MockResponse::ok(json!({"success": false, "message": "PoW challenge required"}))
                    }
                }
                other => {
                    record_violation(&violations, format!("unexpected {other:?} {}", request.url));
                    MockResponse::text(404, "not found")
                }
            }
        });
        let mut form = base_form("token");
        form["accessToken"] = json!("token-fixed");
        form["userId"] = json!("7");
        form["challengeMode"] = json!("pow");
        let result = run_task_js(host.clone(), form, "schedule", None, None)
            .await
            .expect("challengeMode pow always solves pow");
        expect_no_violations(&violations);
        assert_eq!(result["level"], "success");
        assert_eq!(host.requests_matching("GET", "/api/user/pow/challenge").len(), 1);
        assert_eq!(host.requests_matching("POST", "/api/user/checkin").len(), 1);
    }

    #[tokio::test]
    async fn challenge_mode_turnstile_uses_manual_site_key_and_requires_solver() {
        let violations = new_violations();
        let quota = Arc::new(Mutex::new(1_000_000i64));
        let host = MockHost::new({
            let violations = violations.clone();
            let quota = quota.clone();
            move |request| match (request.method.as_str(), request.path_without_query().as_str()) {
                ("GET", "/api/status") => MockResponse::ok(json!({
                    "success": true,
                    "data": {
                        "system_name": "New API",
                        "quota_per_unit": 500000,
                        "checkin_enabled": true,
                        "turnstile_check": false
                    }
                })),
                ("GET", "/api/user/self") => {
                    let current_quota = *quota.lock().unwrap();
                    MockResponse::ok(json!({
                        "success": true,
                        "data": {"id": 7, "username": "alice", "quota": current_quota, "used_quota": 0}
                    }))
                }
                ("GET", "/api/user/checkin") => MockResponse::ok(json!({
                    "success": true,
                    "data": {"enabled": true, "stats": {"checked_in_today": false, "records": []}}
                })),
                ("POST", "/api/user/checkin") => {
                    let turnstile = mock_query_param(request, "turnstile");
                    if turnstile.as_deref() == Some("tok-1") {
                        expect_eq(
                            &violations,
                            "turnstile mode must not request pow",
                            mock_query_param(request, "pow_challenge"),
                            None,
                        );
                        *quota.lock().unwrap() += 5000;
                        MockResponse::ok(json!({
                            "success": true,
                            "message": "签到成功",
                            "data": {"quota_awarded": 5000}
                        }))
                    } else {
                        record_violation(&violations, format!("turnstile token missing: {turnstile:?}"));
                        MockResponse::ok(json!({"success": false, "message": "Turnstile token 为空"}))
                    }
                }
                other => {
                    record_violation(&violations, format!("unexpected {other:?} {}", request.url));
                    MockResponse::text(404, "not found")
                }
            }
        });
        host.set_captcha_route(|payload| {
            assert_eq!(payload["kind"], "turnstile");
            assert_eq!(payload["sitekey"], "manual-key");
            assert_eq!(payload["url"], "https://site.example/login");
            Ok(json!({"token": "tok-1", "userAgent": null, "cfClearance": null}))
        });
        let mut form = base_form("token");
        form["accessToken"] = json!("token-turnstile");
        form["userId"] = json!("7");
        form["challengeMode"] = json!("turnstile");
        form["turnstileSiteKey"] = json!("manual-key");
        let result = run_task_js_with_captcha(host.clone(), form.clone(), "schedule", None, None)
            .await
            .expect("turnstile mode with manual site key");
        expect_no_violations(&violations);
        assert_eq!(result["level"], "success");
        let captcha_requests = host.captcha_requests();
        assert_eq!(captcha_requests.len(), 1, "{captcha_requests:?}");
        assert_eq!(captcha_requests[0]["sitekey"], "manual-key");

        let no_solver_host = MockHost::new({
            let violations = violations.clone();
            let quota = quota.clone();
            move |request| match (request.method.as_str(), request.path_without_query().as_str()) {
                ("GET", "/api/status") => MockResponse::ok(json!({
                    "success": true,
                    "data": {
                        "system_name": "New API",
                        "quota_per_unit": 500000,
                        "checkin_enabled": true,
                        "turnstile_check": false
                    }
                })),
                ("GET", "/api/user/self") => {
                    let current_quota = *quota.lock().unwrap();
                    MockResponse::ok(json!({
                        "success": true,
                        "data": {"id": 7, "username": "alice", "quota": current_quota, "used_quota": 0}
                    }))
                }
                ("GET", "/api/user/checkin") => MockResponse::ok(json!({
                    "success": true,
                    "data": {"enabled": true, "stats": {"checked_in_today": false, "records": []}}
                })),
                other => {
                    record_violation(&violations, format!("unexpected {other:?} {}", request.url));
                    MockResponse::text(404, "not found")
                }
            }
        });
        let error = run_task_js(no_solver_host.clone(), form, "schedule", None, None)
            .await
            .expect_err("strict turnstile requires a usable solver");
        expect_no_violations(&violations);
        assert!(
            error.contains("Turnstile")
                && error.contains("CF 自动求解")
                && error.contains("CF 自动求解服务"),
            "{error}"
        );
        assert!(no_solver_host
            .requests_matching("POST", "/api/user/checkin")
            .is_empty());
        assert!(no_solver_host.captcha_requests().is_empty());
    }

    #[tokio::test]
    async fn challenge_mode_off_skips_all_pow_and_turnstile_challenges() {
        let violations = new_violations();
        let quota = Arc::new(Mutex::new(1_000_000i64));
        let host = MockHost::new({
            let violations = violations.clone();
            let quota = quota.clone();
            move |request| match (request.method.as_str(), request.path_without_query().as_str()) {
                ("GET", "/api/status") => MockResponse::ok(json!({
                    "success": true,
                    "data": {
                        "system_name": "New API",
                        "quota_per_unit": 500000,
                        "checkin_enabled": true,
                        "pow_enabled": true,
                        "pow_mode": "replace",
                        "turnstile_check": true,
                        "turnstile_site_key": "site-key"
                    }
                })),
                ("GET", "/api/user/self") => {
                    let current_quota = *quota.lock().unwrap();
                    MockResponse::ok(json!({
                        "success": true,
                        "data": {"id": 7, "username": "alice", "quota": current_quota, "used_quota": 0}
                    }))
                }
                ("GET", "/api/user/checkin") => MockResponse::ok(json!({
                    "success": true,
                    "data": {"enabled": true, "stats": {"checked_in_today": false, "records": []}}
                })),
                ("POST", "/api/user/checkin") => {
                    expect_eq(
                        &violations,
                        "off mode sends no turnstile",
                        mock_query_param(request, "turnstile"),
                        None,
                    );
                    expect_eq(
                        &violations,
                        "off mode sends no pow challenge",
                        mock_query_param(request, "pow_challenge"),
                        None,
                    );
                    expect_eq(
                        &violations,
                        "off mode sends no pow nonce",
                        mock_query_param(request, "pow_nonce"),
                        None,
                    );
                    *quota.lock().unwrap() += 5000;
                    MockResponse::ok(json!({
                        "success": true,
                        "message": "签到成功",
                        "data": {"quota_awarded": 5000}
                    }))
                }
                other => {
                    record_violation(&violations, format!("unexpected {other:?} {}", request.url));
                    MockResponse::text(404, "not found")
                }
            }
        });
        host.set_captcha_route(|_payload| {
            Err("off mode must not call the captcha solver".to_string())
        });
        let mut form = base_form("token");
        form["accessToken"] = json!("token-off");
        form["userId"] = json!("7");
        form["challengeMode"] = json!("off");

        let result = run_task_js_with_captcha(host.clone(), form, "schedule", None, None)
            .await
            .expect("challengeMode off never solves challenges");
        expect_no_violations(&violations);
        assert_eq!(result["level"], "success");
        assert!(host.requests_matching("GET", "/api/user/pow/challenge").is_empty());
        assert!(host.captcha_requests().is_empty());
    }

    #[tokio::test]
    async fn cf_clearance_mode_always_prewarms_before_first_request() {
        let violations = new_violations();
        let events = Arc::new(Mutex::new(Vec::<String>::new()));
        let host = MockHost::new({
            let violations = violations.clone();
            let events = events.clone();
            move |request| {
                events
                    .lock()
                    .unwrap()
                    .push(format!("{} {}", request.method, request.path_without_query()));
                match (request.method.as_str(), request.path_without_query().as_str()) {
                    ("GET", "/api/status") => {
                        expect_header_contains(&violations, request, "cookie", "cf_clearance=forced-1");
                        expect_header(&violations, request, "user-agent", "Force-UA");
                        MockResponse::ok(json!({
                            "success": true,
                            "data": {
                                "system_name": "New API",
                                "quota_per_unit": 500000,
                                "checkin_enabled": true
                            }
                        }))
                    }
                    ("GET", "/api/user/self") => {
                        expect_header_contains(&violations, request, "cookie", "session=prewarm");
                        expect_header_contains(&violations, request, "cookie", "cf_clearance=forced-1");
                        expect_header(&violations, request, "user-agent", "Force-UA");
                        MockResponse::ok(json!({
                            "success": true,
                            "data": {"id": 7, "username": "prewarm", "quota": 1000000, "used_quota": 0}
                        }))
                    }
                    other => {
                        record_violation(&violations, format!("unexpected {other:?} {}", request.url));
                        MockResponse::text(404, "not found")
                    }
                }
            }
        });
        host.set_captcha_route({
            let events = events.clone();
            move |payload| {
                assert_eq!(payload["kind"], "cf_clearance");
                assert_eq!(payload["url"], "https://site.example/login");
                events.lock().unwrap().push("cf_clearance".to_string());
                Ok(json!({
                    "cookie": "cf_clearance=forced-1",
                    "name": "cf_clearance",
                    "value": "forced-1",
                    "userAgent": "Force-UA"
                }))
            }
        });
        let mut form = base_form("cookie");
        form["cookie"] = json!("session=prewarm");
        form["cookieUserId"] = json!("7");
        form["mode"] = json!("login_keepalive");
        form["cfClearanceMode"] = json!("always");
        let result = run_task_js_with_captcha(host.clone(), form, "schedule", None, None)
            .await
            .expect("cfClearanceMode always pre-solves cf_clearance");
        expect_no_violations(&violations);
        assert_eq!(result["level"], "success");
        assert!(result["message"].as_str().unwrap().contains("保活成功"));
        let events = events.lock().unwrap().clone();
        assert_eq!(
            events.first().map(String::as_str),
            Some("cf_clearance"),
            "{events:?}"
        );
        assert_eq!(
            events.get(1).map(String::as_str),
            Some("GET /api/status"),
            "{events:?}"
        );
        let captcha_requests = host.captcha_requests();
        assert_eq!(captcha_requests.len(), 1, "{captcha_requests:?}");
        assert_eq!(captcha_requests[0]["kind"], "cf_clearance");
        let stored: Value = serde_json::from_str(
            &host
                .storage_map()
                .get("newapi_cf_clearance_v1")
                .expect("prewarm clearance persisted")
                .clone(),
        )
        .unwrap();
        assert_eq!(stored["cookie"], "cf_clearance=forced-1");
    }

    #[tokio::test]
    async fn cf_clearance_mode_off_does_not_call_solver_on_challenge_html() {
        let challenge_html = r#"<!doctype html><html><head><title>Just a moment...</title><script src="https://challenges.cloudflare.com/cdn-cgi/challenge-platform/h/b/orchestrate/chl_page/v1"></script></head><body>Checking your browser before accessing</body></html>"#;
        let host = MockHost::new({
            let challenge_html = challenge_html.to_string();
            move |request| match (request.method.as_str(), request.path_without_query().as_str()) {
                ("GET", "/api/status") => MockResponse::ok(json!({
                    "success": true,
                    "data": {"system_name": "New API", "quota_per_unit": 500000}
                })),
                ("GET", "/api/user/self") => MockResponse::text(403, &challenge_html),
                other => {
                    let _ = other;
                    MockResponse::text(404, "not found")
                }
            }
        });
        host.set_captcha_route(|_payload| {
            Err("cfClearanceMode off must not call the solver".to_string())
        });
        let mut form = base_form("cookie");
        form["cookie"] = json!("session=off");
        form["cookieUserId"] = json!("7");
        form["mode"] = json!("login_keepalive");
        form["cfClearanceMode"] = json!("off");

        let error = run_task_js_with_captcha(host.clone(), form, "schedule", None, None)
            .await
            .expect_err("challenge html is surfaced without solving");
        assert!(
            error.contains("站点返回网页内容") && error.contains("HTTP 403"),
            "{error}"
        );
        assert!(host.captcha_requests().is_empty());
        assert_eq!(host.requests_matching("GET", "/api/user/self").len(), 1);
    }

    #[tokio::test]
    async fn cf_clearance_mode_always_reports_preview_and_missing_solver_errors() {
        let host = MockHost::new(|_request| MockResponse::text(404, "not found"));
        host.set_captcha_route(|_payload| Err("preview must not solve".to_string()));
        let mut preview_form = base_form("cookie");
        preview_form["cookie"] = json!("session=preview");
        preview_form["cfClearanceMode"] = json!("always");
        let error = run_task_js_with_captcha(
            host.clone(),
            preview_form,
            "preview",
            Some("check_status"),
            None,
        )
        .await
        .expect_err("preview must reject forced cf_clearance");
        assert!(
            error.contains("当前站点已配置强制预先通过 CF 整页挑战")
                && error.contains("预览模式不会调用 CF 自动求解服务"),
            "{error}"
        );
        assert!(host.requests().is_empty());
        assert!(host.captcha_requests().is_empty());

        let no_solver_host = MockHost::new(|_request| MockResponse::text(404, "not found"));
        let mut form = base_form("cookie");
        form["cookie"] = json!("session=no-solver");
        form["cfClearanceMode"] = json!("always");
        let error = run_task_js(
            no_solver_host.clone(),
            form,
            "action",
            Some("check_status"),
            None,
        )
        .await
        .expect_err("missing solver must reject forced cf_clearance");
        assert!(
            error.contains("当前站点已配置强制预先通过 CF 整页挑战")
                && error.contains("CF 自动求解未启用或不可用"),
            "{error}"
        );
        assert!(no_solver_host.requests().is_empty());
    }

    #[tokio::test]
    async fn custom_pow_path_placeholder_and_decimal_suffix_body_config() {
        let violations = new_violations();
        let quota = Arc::new(Mutex::new(1_000_000i64));
        let host = MockHost::new({
            let violations = violations.clone();
            let quota = quota.clone();
            move |request| match (request.method.as_str(), request.path_without_query().as_str()) {
                ("GET", "/api/status") => MockResponse::ok(json!({
                    "success": true,
                    "data": {
                        "system_name": "New API",
                        "quota_per_unit": 500000,
                        "checkin_enabled": true,
                        "pow_enabled": true,
                        "pow_mode": "replace"
                    }
                })),
                ("GET", "/api/user/self") => {
                    let current_quota = *quota.lock().unwrap();
                    MockResponse::ok(json!({
                        "success": true,
                        "data": {"id": 7, "username": "alice", "quota": current_quota, "used_quota": 0}
                    }))
                }
                ("GET", "/api/user/checkin") => MockResponse::ok(json!({
                    "success": true,
                    "data": {"enabled": true, "stats": {"checked_in_today": false, "records": []}}
                })),
                ("GET", "/custom/pow/checkin/challenge") => {
                    expect_eq(
                        &violations,
                        "placeholder path must not append action query",
                        mock_query_param(request, "action"),
                        None,
                    );
                    MockResponse::ok(json!({
                        "success": true,
                        "data": {
                            "challenge": {
                                "id": "cid-custom",
                                "token_prefix": "custom-prefix-",
                                "bits": 8
                            }
                        }
                    }))
                }
                ("POST", "/api/user/checkin") => {
                    expect_eq(
                        &violations,
                        "custom body submit keeps pow out of query",
                        mock_query_param(request, "pow_challenge"),
                        None,
                    );
                    let body = request.json();
                    expect_eq(
                        &violations,
                        "custom body challenge id",
                        body["pow_challenge"].as_str(),
                        Some("cid-custom"),
                    );
                    let nonce = body["pow_nonce"].as_str().unwrap_or("");
                    expect_eq(
                        &violations,
                        "decimal nonce format",
                        !nonce.is_empty() && nonce.bytes().all(|byte| byte.is_ascii_digit()),
                        true,
                    );
                    let hash = body["pow_hash"].as_str().unwrap_or("");
                    expect_eq(
                        &violations,
                        "custom hash field matches hash with suffix",
                        hash,
                        pow_hash_for("custom-prefix-", nonce, "-suffix").as_str(),
                    );
                    expect_eq(
                        &violations,
                        "custom decimal nonce satisfies 8-bit difficulty with suffix",
                        pow_hash_matches_difficulty("custom-prefix-", nonce, "-suffix", 8),
                        true,
                    );
                    if body["pow_challenge"].as_str() == Some("cid-custom")
                        && pow_hash_matches_difficulty("custom-prefix-", nonce, "-suffix", 8)
                    {
                        *quota.lock().unwrap() += 5000;
                        MockResponse::ok(json!({
                            "success": true,
                            "message": "签到成功",
                            "data": {"quota_awarded": 5000}
                        }))
                    } else {
                        MockResponse::ok(json!({"success": false, "message": "PoW challenge required"}))
                    }
                }
                other => {
                    record_violation(&violations, format!("unexpected {other:?} {}", request.url));
                    MockResponse::text(404, "not found")
                }
            }
        });
        let mut form = base_form("token");
        form["accessToken"] = json!("token-custom");
        form["userId"] = json!("7");
        form["powChallengePath"] = json!("/custom/pow/{{action}}/challenge");
        form["powCustomConfig"] = json!(json!({
            "challengeIdPath": "$.data.challenge.id",
            "prefixPath": "data.challenge.token_prefix",
            "difficultyPath": "data.challenge.bits",
            "nonceFormat": "decimal",
            "suffix": "-suffix",
            "submitIn": "body",
            "hashParam": "pow_hash"
        })
        .to_string());

        let result = run_task_js(host.clone(), form, "schedule", None, None)
            .await
            .expect("custom placeholder pow path and body submit");
        expect_no_violations(&violations);
        assert_eq!(result["level"], "success");
        assert_eq!(
            host.requests_matching("GET", "/custom/pow/checkin/challenge").len(),
            1
        );
        assert_eq!(host.requests_matching("POST", "/api/user/checkin").len(), 1);
    }

    #[tokio::test]
    async fn custom_pow_post_template_and_header_submit_config() {
        let violations = new_violations();
        let quota = Arc::new(Mutex::new(1_000_000i64));
        let expected_request_body = json!({
            "action": "checkin",
            "meta": {"source": "toolbox", "nested": ["checkin", 7]}
        });
        let host = MockHost::new({
            let violations = violations.clone();
            let quota = quota.clone();
            let expected_request_body = expected_request_body.clone();
            move |request| match (request.method.as_str(), request.path_without_query().as_str()) {
                ("GET", "/api/status") => MockResponse::ok(json!({
                    "success": true,
                    "data": {
                        "system_name": "New API",
                        "quota_per_unit": 500000,
                        "checkin_enabled": true,
                        "pow_enabled": true,
                        "pow_mode": "replace"
                    }
                })),
                ("GET", "/api/user/self") => {
                    let current_quota = *quota.lock().unwrap();
                    MockResponse::ok(json!({
                        "success": true,
                        "data": {"id": 7, "username": "alice", "quota": current_quota, "used_quota": 0}
                    }))
                }
                ("GET", "/api/user/checkin") => MockResponse::ok(json!({
                    "success": true,
                    "data": {"enabled": true, "stats": {"checked_in_today": false, "records": []}}
                })),
                ("POST", "/api/custom/pow") => {
                    expect_eq(
                        &violations,
                        "custom path without placeholder keeps no action query",
                        mock_query_param(request, "action"),
                        None,
                    );
                    expect_eq(
                        &violations,
                        "pow challenge POST template body",
                        request.json(),
                        expected_request_body.clone(),
                    );
                    MockResponse::ok(json!({
                        "success": true,
                        "result": {"id": "cid-header", "prefix": "hdr-prefix-", "difficulty": 8}
                    }))
                }
                ("POST", "/api/user/checkin") => {
                    expect_eq(
                        &violations,
                        "header submit keeps pow out of query",
                        mock_query_param(request, "pow_challenge"),
                        None,
                    );
                    expect_header(&violations, request, "x-pow-challenge", "cid-header");
                    let nonce = request.header("x-pow-nonce").unwrap_or("").to_string();
                    expect_eq(
                        &violations,
                        "hex nonce format",
                        pow_nonce_format_ok(&nonce, "hex"),
                        true,
                    );
                    expect_eq(
                        &violations,
                        "header hash matches",
                        request.header("x-pow-hash").unwrap_or(""),
                        pow_hash_for("hdr-prefix-", &nonce, "").as_str(),
                    );
                    if pow_hash_matches_difficulty("hdr-prefix-", &nonce, "", 8) {
                        *quota.lock().unwrap() += 5000;
                        MockResponse::ok(json!({
                            "success": true,
                            "message": "签到成功",
                            "data": {"quota_awarded": 5000}
                        }))
                    } else {
                        record_violation(&violations, format!("header pow nonce invalid: {nonce}"));
                        MockResponse::ok(json!({"success": false, "message": "PoW challenge required"}))
                    }
                }
                other => {
                    record_violation(&violations, format!("unexpected {other:?} {}", request.url));
                    MockResponse::text(404, "not found")
                }
            }
        });
        let mut form = base_form("token");
        form["accessToken"] = json!("token-header");
        form["userId"] = json!("7");
        form["powChallengePath"] = json!("/api/custom/pow");
        form["powCustomConfig"] = json!(json!({
            "method": "POST",
            "requestBody": {
                "action": "{{action}}",
                "meta": {"source": "toolbox", "nested": ["{{action}}", 7]}
            },
            "challengeIdPath": "result.id",
            "prefixPath": "result.prefix",
            "difficultyPath": "result.difficulty",
            "nonceFormat": "hex",
            "submitIn": "header",
            "challengeParam": "X-Pow-Challenge",
            "nonceParam": "X-Pow-Nonce",
            "hashParam": "X-Pow-Hash"
        })
        .to_string());

        let result = run_task_js(host.clone(), form, "schedule", None, None)
            .await
            .expect("custom POST pow challenge with header submit");
        expect_no_violations(&violations);
        assert_eq!(result["level"], "success");
        assert_eq!(host.requests_matching("POST", "/api/custom/pow").len(), 1);
        assert_eq!(host.requests_matching("POST", "/api/user/checkin").len(), 1);
    }

    #[tokio::test]
    async fn pow_challenge_401_in_password_mode_relogs_and_completes_checkin() {
        let violations = new_violations();
        let quota = Arc::new(Mutex::new(1_000_000i64));
        let host = MockHost::new({
            let violations = violations.clone();
            let quota = quota.clone();
            move |request| match (request.method.as_str(), request.path_without_query().as_str()) {
                ("GET", "/api/status") => MockResponse::ok(json!({
                    "success": true,
                    "data": {
                        "system_name": "New API",
                        "quota_per_unit": 500000,
                        "password_login_enabled": true,
                        "password_login_encryption_enabled": false,
                        "turnstile_check": false,
                        "checkin_enabled": true,
                        "pow_enabled": true,
                        "pow_mode": "replace"
                    }
                })),
                ("GET", "/api/user/self") => {
                    let current_quota = *quota.lock().unwrap();
                    MockResponse::ok(json!({
                        "success": true,
                        "data": {"id": 7, "username": "alice", "quota": current_quota, "used_quota": 0}
                    }))
                }
                ("GET", "/api/user/logout") => MockResponse::ok(json!({
                    "success": true,
                    "message": "已退出"
                })),
                ("GET", "/api/user/checkin") => MockResponse::ok(json!({
                    "success": true,
                    "data": {"enabled": true, "stats": {"checked_in_today": false, "records": []}}
                })),
                ("GET", "/api/user/pow/challenge") => {
                    let action = mock_query_param(request, "action").unwrap_or_default();
                    let cookie = request.header("cookie").unwrap_or("").to_string();
                    if action == "checkin" && cookie.contains("session=old") {
                        return MockResponse::json(401, json!({
                            "success": false,
                            "message": "未登录"
                        }));
                    }
                    let (id, prefix) = if action == "login" {
                        ("cid-login", "relogin-login-")
                    } else {
                        expect_header_contains(&violations, request, "cookie", "session=relogin");
                        ("cid-checkin", "relogin-checkin-")
                    };
                    MockResponse::ok(json!({
                        "success": true,
                        "data": {"challenge_id": id, "prefix": prefix, "difficulty": 8}
                    }))
                }
                ("POST", "/api/user/login") => {
                    expect_eq(
                        &violations,
                        "login username",
                        request.json()["username"].as_str(),
                        Some("alice"),
                    );
                    expect_eq(
                        &violations,
                        "login pow challenge",
                        mock_query_param(request, "pow_challenge").as_deref(),
                        Some("cid-login"),
                    );
                    let nonce = mock_query_param(request, "pow_nonce").unwrap_or_default();
                    if pow_nonce_matches_difficulty("relogin-login-", &nonce, 8) {
                        MockResponse::ok(json!({"success": true, "data": {"id": 7, "username": "alice"}}))
                            .cookie("session=relogin; Path=/")
                    } else {
                        record_violation(&violations, format!("login pow nonce invalid: {nonce}"));
                        MockResponse::ok(json!({"success": false, "message": "PoW nonce invalid"}))
                    }
                }
                ("POST", "/api/user/checkin") => {
                    expect_header_contains(&violations, request, "cookie", "session=relogin");
                    expect_eq(
                        &violations,
                        "checkin pow challenge",
                        mock_query_param(request, "pow_challenge").as_deref(),
                        Some("cid-checkin"),
                    );
                    let nonce = mock_query_param(request, "pow_nonce").unwrap_or_default();
                    if pow_nonce_matches_difficulty("relogin-checkin-", &nonce, 8) {
                        *quota.lock().unwrap() += 5000;
                        MockResponse::ok(json!({
                            "success": true,
                            "message": "签到成功",
                            "data": {"quota_awarded": 5000}
                        }))
                    } else {
                        record_violation(&violations, format!("checkin pow nonce invalid: {nonce}"));
                        MockResponse::ok(json!({"success": false, "message": "PoW nonce invalid"}))
                    }
                }
                other => {
                    record_violation(&violations, format!("unexpected {other:?} {}", request.url));
                    MockResponse::text(404, "not found")
                }
            }
        });
        host.storage.lock().unwrap().insert(
            "newapi_session_v1".to_string(),
            json!({
                "authType": "password",
                "mode": "cookie",
                "baseUrl": "https://site.example",
                "cookie": "session=old",
                "userId": "7",
                "username": "alice",
                "updatedAt": 1
            })
            .to_string(),
        );

        let result = run_task_js(host.clone(), password_form(), "schedule", None, None)
            .await
            .expect("401 pow challenge triggers relogin and checkin retry");
        expect_no_violations(&violations);
        assert_eq!(result["level"], "success");
        assert!(result["message"].as_str().unwrap().contains("签到成功"));
        assert_eq!(host.requests_matching("POST", "/api/user/login").len(), 1);
        assert_eq!(host.requests_matching("POST", "/api/user/checkin").len(), 1);
        assert_eq!(host.requests_matching("GET", "/api/user/logout").len(), 1);
        let challenge_requests = host.requests_matching("GET", "/api/user/pow/challenge");
        let checkin_challenges = challenge_requests
            .iter()
            .filter(|request| mock_query_param(request, "action").as_deref() == Some("checkin"))
            .count();
        assert_eq!(checkin_challenges, 2, "{challenge_requests:?}");
        let login_challenges = challenge_requests
            .iter()
            .filter(|request| mock_query_param(request, "action").as_deref() == Some("login"))
            .count();
        assert_eq!(login_challenges, 1, "{challenge_requests:?}");
        assert!(
            stored_session(&host)["cookie"]
                .as_str()
                .unwrap_or("")
                .contains("session=relogin"),
            "{:?}",
            stored_session(&host)
        );
    }

    #[tokio::test]
    async fn remote_pow_difficulty_above_safety_cap_is_rejected_without_solving() {
        let host = MockHost::new(|request| match (request.method.as_str(), request.path_without_query().as_str()) {
            ("GET", "/api/status") => MockResponse::ok(json!({
                "success": true,
                "data": {
                    "system_name": "New API",
                    "quota_per_unit": 500000,
                    "checkin_enabled": true,
                    "pow_enabled": true,
                    "pow_mode": "replace"
                }
            })),
            ("GET", "/api/user/self") => MockResponse::ok(json!({
                "success": true,
                "data": {"id": 7, "username": "alice", "quota": 1000000, "used_quota": 0}
            })),
            ("GET", "/api/user/checkin") => MockResponse::ok(json!({
                "success": true,
                "data": {"enabled": true, "stats": {"checked_in_today": false, "records": []}}
            })),
            ("GET", "/api/user/pow/challenge") => MockResponse::ok(json!({
                "success": true,
                "data": {"challenge_id": "cid-hard", "prefix": "hard-prefix-", "difficulty": 40}
            })),
            other => {
                let _ = other;
                MockResponse::text(404, "not found")
            }
        });
        let mut form = base_form("token");
        form["accessToken"] = json!("token-hard");
        form["userId"] = json!("7");

        let error = run_task_js(host.clone(), form, "schedule", None, None)
            .await
            .expect_err("excessive remote difficulty must be rejected");
        assert!(
            error.contains("PoW 挑战难度（40 bit）超过安全上限（28 bit），已拒绝计算"),
            "{error}"
        );
        assert!(host.requests_matching("POST", "/api/user/checkin").is_empty());
        let logs = host.logs.lock().unwrap().clone();
        assert!(
            !logs.iter().any(|line| line.contains("开始计算 PoW 挑战")),
            "{logs:?}"
        );
    }

    #[tokio::test]
    async fn chinese_pow_error_hint_triggers_automatic_retry() {
        let violations = new_violations();
        let quota = Arc::new(Mutex::new(1_000_000i64));
        let challenge_seq = Arc::new(AtomicUsize::new(0));
        let post_seq = Arc::new(AtomicUsize::new(0));
        let host = MockHost::new({
            let violations = violations.clone();
            let quota = quota.clone();
            let challenge_seq = challenge_seq.clone();
            let post_seq = post_seq.clone();
            move |request| match (request.method.as_str(), request.path_without_query().as_str()) {
                ("GET", "/api/status") => MockResponse::ok(json!({
                    "success": true,
                    "data": {
                        "system_name": "New API",
                        "quota_per_unit": 500000,
                        "checkin_enabled": true,
                        "pow_enabled": true,
                        "pow_mode": "replace"
                    }
                })),
                ("GET", "/api/user/self") => {
                    let current_quota = *quota.lock().unwrap();
                    MockResponse::ok(json!({
                        "success": true,
                        "data": {"id": 7, "username": "alice", "quota": current_quota, "used_quota": 0}
                    }))
                }
                ("GET", "/api/user/checkin") => MockResponse::ok(json!({
                    "success": true,
                    "data": {"enabled": true, "stats": {"checked_in_today": false, "records": []}}
                })),
                ("GET", "/api/user/pow/challenge") => {
                    let index = challenge_seq.fetch_add(1, Ordering::SeqCst) + 1;
                    MockResponse::ok(json!({
                        "success": true,
                        "data": {
                            "challenge_id": format!("cid-{index}"),
                            "prefix": format!("cn-prefix-{index}-"),
                            "difficulty": 8
                        }
                    }))
                }
                ("POST", "/api/user/checkin") => {
                    let post_index = post_seq.fetch_add(1, Ordering::SeqCst);
                    let challenge_id = mock_query_param(request, "pow_challenge").unwrap_or_default();
                    let nonce = mock_query_param(request, "pow_nonce").unwrap_or_default();
                    if post_index == 0 {
                        expect_eq(
                            &violations,
                            "first post uses first challenge",
                            challenge_id.as_str(),
                            "cid-1",
                        );
                        expect_eq(
                            &violations,
                            "first post nonce valid",
                            pow_nonce_matches_difficulty("cn-prefix-1-", &nonce, 8),
                            true,
                        );
                        return MockResponse::ok(json!({
                            "success": false,
                            "message": "工作量证明已过期"
                        }));
                    }
                    if challenge_id == "cid-2" && pow_nonce_matches_difficulty("cn-prefix-2-", &nonce, 8) {
                        *quota.lock().unwrap() += 5000;
                        MockResponse::ok(json!({
                            "success": true,
                            "message": "签到成功",
                            "data": {"quota_awarded": 5000}
                        }))
                    } else {
                        record_violation(
                            &violations,
                            format!("chinese pow retry invalid: challenge={challenge_id}, nonce={nonce}"),
                        );
                        MockResponse::ok(json!({"success": false, "message": "PoW nonce invalid"}))
                    }
                }
                other => {
                    record_violation(&violations, format!("unexpected {other:?} {}", request.url));
                    MockResponse::text(404, "not found")
                }
            }
        });
        let mut form = base_form("token");
        form["accessToken"] = json!("token-cn");
        form["userId"] = json!("7");

        let result = run_task_js(host.clone(), form, "schedule", None, None)
            .await
            .expect("chinese pow expired message retries automatically");
        expect_no_violations(&violations);
        assert_eq!(result["level"], "success");
        assert!(result["message"].as_str().unwrap().contains("签到成功"));
        assert_eq!(host.requests_matching("GET", "/api/user/pow/challenge").len(), 2);
        assert_eq!(host.requests_matching("POST", "/api/user/checkin").len(), 2);
    }

    #[tokio::test]
    async fn custom_pow_challenge_without_success_field_accepts_numeric_challenge_id() {
        let violations = new_violations();
        let quota = Arc::new(Mutex::new(1_000_000i64));
        let prefix = "numeric-prefix-";
        let host = MockHost::new({
            let violations = violations.clone();
            let quota = quota.clone();
            move |request| match (request.method.as_str(), request.path_without_query().as_str()) {
                ("GET", "/api/status") => MockResponse::ok(json!({
                    "success": true,
                    "data": {
                        "system_name": "New API",
                        "quota_per_unit": 500000,
                        "checkin_enabled": true,
                        "pow_enabled": true,
                        "pow_mode": "replace"
                    }
                })),
                ("GET", "/api/user/self") => {
                    let current_quota = *quota.lock().unwrap();
                    MockResponse::ok(json!({
                        "success": true,
                        "data": {"id": 7, "username": "alice", "quota": current_quota, "used_quota": 0}
                    }))
                }
                ("GET", "/api/user/checkin") => MockResponse::ok(json!({
                    "success": true,
                    "data": {"enabled": true, "stats": {"checked_in_today": false, "records": []}}
                })),
                ("GET", "/api/custom/pow") => MockResponse::ok(json!({
                    "id": 42,
                    "salt": prefix,
                    "bits": 8
                })),
                ("POST", "/api/user/checkin") => {
                    expect_eq(
                        &violations,
                        "numeric challenge id is stringified",
                        mock_query_param(request, "pow_challenge").as_deref(),
                        Some("42"),
                    );
                    let nonce = mock_query_param(request, "pow_nonce").unwrap_or_default();
                    if mock_query_param(request, "pow_challenge").as_deref() == Some("42")
                        && pow_nonce_matches_difficulty(prefix, &nonce, 8)
                    {
                        *quota.lock().unwrap() += 5000;
                        MockResponse::ok(json!({
                            "success": true,
                            "message": "签到成功",
                            "data": {"quota_awarded": 5000}
                        }))
                    } else {
                        record_violation(&violations, format!("custom numeric pow invalid: nonce={nonce}"));
                        MockResponse::ok(json!({"success": false, "message": "PoW challenge required"}))
                    }
                }
                other => {
                    record_violation(&violations, format!("unexpected {other:?} {}", request.url));
                    MockResponse::text(404, "not found")
                }
            }
        });
        let mut form = base_form("token");
        form["accessToken"] = json!("token-numeric");
        form["userId"] = json!("7");
        form["powChallengePath"] = json!("/api/custom/pow");
        form["powCustomConfig"] = json!(json!({
            "challengeIdPath": "id",
            "prefixPath": "salt",
            "difficultyPath": "bits"
        })
        .to_string());

        let result = run_task_js(host.clone(), form, "schedule", None, None)
            .await
            .expect("custom pow challenge without success field and with numeric id");
        expect_no_violations(&violations);
        assert_eq!(result["level"], "success");
        assert_eq!(host.requests_matching("GET", "/api/custom/pow").len(), 1);
        assert_eq!(host.requests_matching("POST", "/api/user/checkin").len(), 1);
    }

    #[tokio::test]
    async fn custom_pow_config_max_attempts_zero_solves_unlimited() {
        let violations = new_violations();
        let quota = Arc::new(Mutex::new(1_000_000i64));
        let prefix = "unlimited-prefix-";
        let host = MockHost::new({
            let violations = violations.clone();
            let quota = quota.clone();
            move |request| match (request.method.as_str(), request.path_without_query().as_str()) {
                ("GET", "/api/status") => MockResponse::ok(json!({
                    "success": true,
                    "data": {
                        "system_name": "New API",
                        "quota_per_unit": 500000,
                        "checkin_enabled": true,
                        "pow_enabled": true,
                        "pow_mode": "replace"
                    }
                })),
                ("GET", "/api/user/self") => {
                    let current_quota = *quota.lock().unwrap();
                    MockResponse::ok(json!({
                        "success": true,
                        "data": {"id": 7, "username": "alice", "quota": current_quota, "used_quota": 0}
                    }))
                }
                ("GET", "/api/user/checkin") => MockResponse::ok(json!({
                    "success": true,
                    "data": {"enabled": true, "stats": {"checked_in_today": false, "records": []}}
                })),
                ("GET", "/api/user/pow/challenge") => MockResponse::ok(json!({
                    "success": true,
                    "data": {"challenge_id": "cid-unlimited", "prefix": prefix, "difficulty": 8}
                })),
                ("POST", "/api/user/checkin") => {
                    let nonce = mock_query_param(request, "pow_nonce").unwrap_or_default();
                    if mock_query_param(request, "pow_challenge").as_deref() == Some("cid-unlimited")
                        && pow_nonce_matches_difficulty(prefix, &nonce, 8)
                    {
                        *quota.lock().unwrap() += 5000;
                        MockResponse::ok(json!({
                            "success": true,
                            "message": "签到成功",
                            "data": {"quota_awarded": 5000}
                        }))
                    } else {
                        record_violation(&violations, format!("unlimited pow params invalid: nonce={nonce}"));
                        MockResponse::ok(json!({"success": false, "message": "PoW challenge required"}))
                    }
                }
                other => {
                    record_violation(&violations, format!("unexpected {other:?} {}", request.url));
                    MockResponse::text(404, "not found")
                }
            }
        });
        let mut form = base_form("token");
        form["accessToken"] = json!("token-unlimited");
        form["userId"] = json!("7");
        form["powCustomConfig"] = json!(r#"{"maxAttempts":0}"#);

        let result = run_task_js(host.clone(), form, "schedule", None, None)
            .await
            .expect("maxAttempts 0 means unlimited and still solves");
        expect_no_violations(&violations);
        assert_eq!(result["level"], "success");
        assert_eq!(host.requests_matching("GET", "/api/user/pow/challenge").len(), 1);
        assert_eq!(host.requests_matching("POST", "/api/user/checkin").len(), 1);
    }

    #[tokio::test]
    async fn custom_pow_config_small_max_attempts_reports_exhausted_limit() {
        let host = MockHost::new(|request| match (request.method.as_str(), request.path_without_query().as_str()) {
            ("GET", "/api/status") => MockResponse::ok(json!({
                "success": true,
                "data": {
                    "system_name": "New API",
                    "quota_per_unit": 500000,
                    "checkin_enabled": true,
                    "pow_enabled": true,
                    "pow_mode": "replace"
                }
            })),
            ("GET", "/api/user/self") => MockResponse::ok(json!({
                "success": true,
                "data": {"id": 7, "username": "alice", "quota": 1000000, "used_quota": 0}
            })),
            ("GET", "/api/user/checkin") => MockResponse::ok(json!({
                "success": true,
                "data": {"enabled": true, "stats": {"checked_in_today": false, "records": []}}
            })),
            ("GET", "/api/user/pow/challenge") => MockResponse::ok(json!({
                "success": true,
                "data": {
                    "challenge_id": "cid-small",
                    "prefix": "small-budget-prefix-",
                    "difficulty": 20
                }
            })),
            other => {
                let _ = other;
                MockResponse::text(404, "not found")
            }
        });
        let mut form = base_form("token");
        form["accessToken"] = json!("token-small");
        form["userId"] = json!("7");
        form["powCustomConfig"] = json!(r#"{"maxAttempts":10}"#);

        let error = run_task_js(host.clone(), form, "schedule", None, None)
            .await
            .expect_err("small maxAttempts must hit the configured limit");
        assert!(
            error.contains("No nonce satisfies the PoW difficulty of 20 bits within 10 attempts"),
            "{error}"
        );
        assert_eq!(host.requests_matching("GET", "/api/user/pow/challenge").len(), 1);
        assert!(host.requests_matching("POST", "/api/user/checkin").is_empty());
    }

    #[tokio::test]
    async fn custom_pow_config_max_difficulty_accepts_40_bits() {
        let violations = new_violations();
        let quota = Arc::new(Mutex::new(1_000_000i64));
        let prefix = "maxdiff40-prefix-";
        let host = MockHost::new({
            let violations = violations.clone();
            let quota = quota.clone();
            move |request| match (request.method.as_str(), request.path_without_query().as_str()) {
                ("GET", "/api/status") => MockResponse::ok(json!({
                    "success": true,
                    "data": {
                        "system_name": "New API",
                        "quota_per_unit": 500000,
                        "checkin_enabled": true,
                        "pow_enabled": true,
                        "pow_mode": "replace"
                    }
                })),
                ("GET", "/api/user/self") => {
                    let current_quota = *quota.lock().unwrap();
                    MockResponse::ok(json!({
                        "success": true,
                        "data": {"id": 7, "username": "alice", "quota": current_quota, "used_quota": 0}
                    }))
                }
                ("GET", "/api/user/checkin") => MockResponse::ok(json!({
                    "success": true,
                    "data": {"enabled": true, "stats": {"checked_in_today": false, "records": []}}
                })),
                ("GET", "/api/user/pow/challenge") => MockResponse::ok(json!({
                    "success": true,
                    "data": {"challenge_id": "cid-md40", "prefix": prefix, "difficulty": 8}
                })),
                ("POST", "/api/user/checkin") => {
                    let nonce = mock_query_param(request, "pow_nonce").unwrap_or_default();
                    if mock_query_param(request, "pow_challenge").as_deref() == Some("cid-md40")
                        && pow_nonce_matches_difficulty(prefix, &nonce, 8)
                    {
                        *quota.lock().unwrap() += 5000;
                        MockResponse::ok(json!({
                            "success": true,
                            "message": "签到成功",
                            "data": {"quota_awarded": 5000}
                        }))
                    } else {
                        record_violation(&violations, format!("maxDifficulty 40 pow params invalid: nonce={nonce}"));
                        MockResponse::ok(json!({"success": false, "message": "PoW challenge required"}))
                    }
                }
                other => {
                    record_violation(&violations, format!("unexpected {other:?} {}", request.url));
                    MockResponse::text(404, "not found")
                }
            }
        });
        let mut form = base_form("token");
        form["accessToken"] = json!("token-md40");
        form["userId"] = json!("7");
        form["powCustomConfig"] = json!(r#"{"maxDifficulty":40}"#);

        let result = run_task_js(host.clone(), form, "schedule", None, None)
            .await
            .expect("maxDifficulty 40 must be accepted by powCustomConfig");
        expect_no_violations(&violations);
        assert_eq!(result["level"], "success");
        assert_eq!(host.requests_matching("GET", "/api/user/pow/challenge").len(), 1);
        assert_eq!(host.requests_matching("POST", "/api/user/checkin").len(), 1);
    }

    #[tokio::test]
    async fn sync_browser_session_cookie_mode_saves_cf_clearance_and_patch_form() {
        let violations = new_violations();
        let host = MockHost::new({
            let violations = violations.clone();
            move |request| match (request.method.as_str(), request.path_without_query().as_str()) {
                ("GET", "/api/status") => {
                    expect_header(&violations, request, "cookie", "cf_clearance=clear-cookie");
                    expect_header(&violations, request, "user-agent", "BrowserUA/1.0");
                    MockResponse::ok(json!({
                        "success": true,
                        "data": {"system_name": "New API", "quota_per_unit": 1_000_000}
                    }))
                }
                ("GET", "/api/user/self") => {
                    expect_header(
                        &violations,
                        request,
                        "cookie",
                        "session=browser-session; cf_clearance=clear-cookie",
                    );
                    expect_header(&violations, request, "user-agent", "BrowserUA/1.0");
                    expect_header(&violations, request, "new-api-user", "77");
                    MockResponse::ok(json!({
                        "success": true,
                        "data": {
                            "id": 77,
                            "username": "browser-user",
                            "quota": 2_000_000,
                            "used_quota": 500_000
                        }
                    }))
                }
                ("GET", "/api/user/checkin") => {
                    expect_header(
                        &violations,
                        request,
                        "cookie",
                        "session=browser-session; cf_clearance=clear-cookie",
                    );
                    MockResponse::ok(json!({
                        "success": true,
                        "data": {"enabled": true, "stats": {"checked_in_today": false, "records": []}}
                    }))
                }
                other => {
                    record_violation(&violations, format!("unexpected {other:?} {}", request.url));
                    MockResponse::text(404, "not found")
                }
            }
        });
        let browser_session = json!({
            "cookie": "session=browser-session",
            "cfClearance": "clear-cookie",
            "userAgent": "BrowserUA/1.0",
            "localStorage": {"user": "{\"id\":77,\"username\":\"browser-user\"}"},
            "captureMode": "status"
        });
        let result = run_task_js_with_browser_session(
            host.clone(),
            base_form("cookie"),
            "action",
            Some("sync_browser_session"),
            browser_session,
        )
        .await
        .expect("cookie browser sync");
        expect_no_violations(&violations);
        assert_eq!(result["level"], "success");
        assert_eq!(result["status"]["account"], "browser-user · ID 77");
        assert_eq!(result["status"]["quota"], "$2.00");
        assert_eq!(result["status"]["todayCheckin"], "未签到");
        assert_eq!(result["patchForm"]["cookie"], "session=browser-session");
        assert_eq!(result["patchForm"]["cookieUserId"], "77");

        let session = stored_session(&host);
        assert_eq!(session["authType"], "cookie");
        assert_eq!(session["mode"], "cookie");
        assert_eq!(session["cookie"], "session=browser-session");
        assert_eq!(session["sourceCookie"], "session=browser-session");
        assert_eq!(session["userId"], "77");
        assert_eq!(session["username"], "browser-user");
        assert_eq!(session["userAgent"], "BrowserUA/1.0");
        assert_eq!(session["source"], "browser");

        let clearance: Value = serde_json::from_str(
            host.storage_map()
                .get("newapi_cf_clearance_v1")
                .expect("cf_clearance state"),
        )
        .unwrap();
        assert_eq!(clearance["baseUrl"], "https://site.example");
        assert_eq!(clearance["cookie"], "cf_clearance=clear-cookie");
        assert_eq!(clearance["userAgent"], "BrowserUA/1.0");
        assert!(clearance["updatedAt"].as_i64().is_some());
    }

    #[tokio::test]
    async fn sync_browser_session_password_mode_reuses_captured_cookie_without_credentials() {
        let violations = new_violations();
        let host = MockHost::new({
            let violations = violations.clone();
            move |request| match (request.method.as_str(), request.path_without_query().as_str()) {
                ("GET", "/api/status") => MockResponse::ok(json!({
                    "success": true,
                    "data": {"system_name": "New API", "quota_per_unit": 1_000_000}
                })),
                ("GET", "/api/user/self") => {
                    expect_header(&violations, request, "cookie", "session=pass-browser");
                    expect_header(&violations, request, "user-agent", "BrowserUA/2.0");
                    expect_no_header(&violations, request, "authorization");
                    MockResponse::ok(json!({
                        "success": true,
                        "data": {
                            "id": 88,
                            "username": "pass-user",
                            "quota": 1_000_000,
                            "used_quota": 0
                        }
                    }))
                }
                ("GET", "/api/user/checkin") => MockResponse::ok(json!({
                    "success": true,
                    "data": {"enabled": true, "stats": {"checked_in_today": true, "records": []}}
                })),
                other => {
                    record_violation(&violations, format!("unexpected {other:?} {}", request.url));
                    MockResponse::text(404, "not found")
                }
            }
        });
        let browser_session = json!({
            "cookie": "session=pass-browser",
            "cfClearance": null,
            "userAgent": "BrowserUA/2.0",
            "localStorage": {"user": "{\"id\":88,\"username\":\"pass-user\"}"},
            "captureMode": "status"
        });
        let result = run_task_js_with_browser_session(
            host.clone(),
            password_form(),
            "action",
            Some("sync_browser_session"),
            browser_session,
        )
        .await
        .expect("password browser sync");
        expect_no_violations(&violations);
        assert_eq!(result["level"], "success");
        assert_eq!(result["status"]["account"], "pass-user · ID 88");
        assert_eq!(result["status"]["quota"], "$1.00");
        assert_eq!(result["status"]["todayCheckin"], "今日已签");
        assert!(result.get("patchForm").is_none());

        let session = stored_session(&host);
        assert_eq!(session["authType"], "password");
        assert_eq!(session["mode"], "cookie");
        assert_eq!(session["cookie"], "session=pass-browser");
        assert_eq!(session["userId"], "88");
        assert_eq!(session["username"], "pass-user");
        assert_eq!(session["userAgent"], "BrowserUA/2.0");
        assert_eq!(session["source"], "browser");
    }

    #[tokio::test]
    async fn sync_browser_session_token_mode_keeps_token_auth_when_valid() {
        let violations = new_violations();
        let host = MockHost::new({
            let violations = violations.clone();
            move |request| match (request.method.as_str(), request.path_without_query().as_str()) {
                ("GET", "/api/status") => MockResponse::ok(json!({
                    "success": true,
                    "data": {"system_name": "New API", "quota_per_unit": 1_000_000}
                })),
                ("GET", "/api/user/self") => {
                    expect_header(&violations, request, "authorization", "Bearer tok-ok");
                    expect_header(&violations, request, "user-agent", "BrowserUA/4.0");
                    expect_no_header(&violations, request, "cookie");
                    MockResponse::ok(json!({
                        "success": true,
                        "data": {
                            "id": 55,
                            "username": "token-user",
                            "quota": 4_000_000,
                            "used_quota": 0
                        }
                    }))
                }
                ("GET", "/api/user/checkin") => {
                    expect_header(&violations, request, "authorization", "Bearer tok-ok");
                    MockResponse::ok(json!({
                        "success": true,
                        "data": {"enabled": true, "stats": {"checked_in_today": true, "records": []}}
                    }))
                }
                other => {
                    record_violation(&violations, format!("unexpected {other:?} {}", request.url));
                    MockResponse::text(404, "not found")
                }
            }
        });
        let mut form = base_form("token");
        form["accessToken"] = json!("tok-ok");
        form["userId"] = json!("55");
        let browser_session = json!({
            "cookie": "session=ignored-browser",
            "userAgent": "BrowserUA/4.0",
            "localStorage": {},
            "captureMode": "status"
        });
        let result = run_task_js_with_browser_session(
            host.clone(),
            form,
            "action",
            Some("sync_browser_session"),
            browser_session,
        )
        .await
        .expect("token browser sync");
        expect_no_violations(&violations);
        assert_eq!(result["level"], "success");
        assert_eq!(result["status"]["account"], "token-user · ID 55");
        assert_eq!(result["status"]["quota"], "$4.00");
        assert_eq!(result["status"]["todayCheckin"], "今日已签");
        assert!(result.get("patchForm").is_none());
        assert_eq!(
            stored_session(&host),
            Value::Null,
            "token mode must not overwrite the stored session"
        );
    }

    #[tokio::test]
    async fn sync_browser_session_token_mode_falls_back_to_captured_cookie_for_status() {
        let violations = new_violations();
        let host = MockHost::new({
            let violations = violations.clone();
            move |request| match (request.method.as_str(), request.path_without_query().as_str()) {
                ("GET", "/api/status") => {
                    expect_header(&violations, request, "cookie", "cf_clearance=cf-token");
                    expect_header(&violations, request, "user-agent", "BrowserUA/3.0");
                    MockResponse::ok(json!({
                        "success": true,
                        "data": {"system_name": "New API", "quota_per_unit": 1_000_000}
                    }))
                }
                ("GET", "/api/user/self") => {
                    if request.header("authorization") == Some("Bearer tok-123") {
                        expect_header(&violations, request, "user-agent", "BrowserUA/3.0");
                        MockResponse::ok(json!({
                            "success": false,
                            "message": "token auth is not supported"
                        }))
                    } else {
                        expect_header(
                            &violations,
                            request,
                            "cookie",
                            "session=token-browser; cf_clearance=cf-token",
                        );
                        expect_header(&violations, request, "user-agent", "BrowserUA/3.0");
                        expect_no_header(&violations, request, "authorization");
                        MockResponse::ok(json!({
                            "success": true,
                            "data": {
                                "id": 99,
                                "username": "token-user",
                                "quota": 3_000_000,
                                "used_quota": 0
                            }
                        }))
                    }
                }
                ("GET", "/api/user/checkin") => {
                    expect_header(
                        &violations,
                        request,
                        "cookie",
                        "session=token-browser; cf_clearance=cf-token",
                    );
                    expect_no_header(&violations, request, "authorization");
                    MockResponse::ok(json!({
                        "success": true,
                        "data": {"enabled": true, "stats": {"checked_in_today": false, "records": []}}
                    }))
                }
                other => {
                    record_violation(&violations, format!("unexpected {other:?} {}", request.url));
                    MockResponse::text(404, "not found")
                }
            }
        });
        let mut form = base_form("token");
        form["accessToken"] = json!("tok-123");
        form["userId"] = json!("99");
        let browser_session = json!({
            "cookie": "session=token-browser",
            "cfClearance": "cf-token",
            "userAgent": "BrowserUA/3.0",
            "localStorage": {"user": "{\"id\":99,\"username\":\"token-user\"}"},
            "captureMode": "status"
        });
        let result = run_task_js_with_browser_session(
            host.clone(),
            form,
            "action",
            Some("sync_browser_session"),
            browser_session,
        )
        .await
        .expect("token fallback browser sync");
        expect_no_violations(&violations);
        assert_eq!(result["level"], "success");
        assert!(result["message"]
            .as_str()
            .unwrap()
            .contains("访问令牌验证未通过"));
        assert_eq!(result["status"]["account"], "token-user · ID 99");
        assert_eq!(result["status"]["quota"], "$3.00");
        assert_eq!(result["status"]["todayCheckin"], "未签到");
        assert!(result.get("patchForm").is_none());
        assert_eq!(
            stored_session(&host),
            Value::Null,
            "token fallback must stay transient and never overwrite the stored session"
        );
        let clearance: Value = serde_json::from_str(
            host.storage_map()
                .get("newapi_cf_clearance_v1")
                .expect("cf_clearance state"),
        )
        .unwrap();
        assert_eq!(clearance["cookie"], "cf_clearance=cf-token");
        assert_eq!(clearance["userAgent"], "BrowserUA/3.0");
    }

    #[tokio::test]
    async fn sync_browser_session_checkin_mode_runs_checkin_with_captured_cookie() {
        let violations = new_violations();
        let quota = Arc::new(Mutex::new(1_000_000i64));
        let checked_in = Arc::new(AtomicBool::new(false));
        let host = MockHost::new({
            let violations = violations.clone();
            let quota = quota.clone();
            let checked_in = checked_in.clone();
            move |request| match (request.method.as_str(), request.path_without_query().as_str()) {
                ("GET", "/api/status") => MockResponse::ok(json!({
                    "success": true,
                    "data": {"system_name": "New API", "quota_per_unit": 1_000_000, "checkin_enabled": true}
                })),
                ("GET", "/api/user/self") => {
                    expect_header(&violations, request, "cookie", "session=checkin-browser");
                    MockResponse::ok(json!({
                        "success": true,
                        "data": {
                            "id": 66,
                            "username": "checkin-user",
                            "quota": *quota.lock().unwrap(),
                            "used_quota": 0
                        }
                    }))
                }
                ("GET", "/api/user/checkin") => MockResponse::ok(json!({
                    "success": true,
                    "data": {
                        "enabled": true,
                        "stats": {
                            "checked_in_today": checked_in.load(Ordering::SeqCst),
                            "records": []
                        }
                    }
                })),
                ("POST", "/api/user/checkin") => {
                    expect_header(&violations, request, "cookie", "session=checkin-browser");
                    checked_in.store(true, Ordering::SeqCst);
                    *quota.lock().unwrap() += 250_000;
                    MockResponse::ok(json!({
                        "success": true,
                        "message": "签到成功",
                        "data": {"quota_awarded": 250000}
                    }))
                }
                other => {
                    record_violation(&violations, format!("unexpected {other:?} {}", request.url));
                    MockResponse::text(404, "not found")
                }
            }
        });
        let browser_session = json!({
            "cookie": "session=checkin-browser",
            "userAgent": "BrowserUA/5.0",
            "localStorage": {"user": "{\"id\":66,\"username\":\"checkin-user\"}"},
            "captureMode": "checkin"
        });
        let result = run_task_js_with_browser_session(
            host.clone(),
            base_form("cookie"),
            "action",
            Some("sync_browser_session"),
            browser_session,
        )
        .await
        .expect("checkin browser sync");
        expect_no_violations(&violations);
        assert_eq!(result["level"], "success");
        assert_eq!(host.requests_matching("POST", "/api/user/checkin").len(), 1);
        assert_eq!(result["status"]["account"], "checkin-user · ID 66");
        assert_eq!(result["status"]["quota"], "$1.25 (+$0.25)");
        assert_eq!(result["status"]["todayCheckin"], "签到 +$0.25");
        assert_eq!(result["patchForm"]["cookie"], "session=checkin-browser");
        assert_eq!(result["patchForm"]["cookieUserId"], "66");
    }

    #[tokio::test]
    async fn sync_browser_session_without_cookie_returns_clear_error() {
        let host = MockHost::new(|request| {
            panic!("no request expected, got {} {}", request.method, request.url);
        });
        let error = run_task_js_with_browser_session(
            host,
            base_form("cookie"),
            "action",
            Some("sync_browser_session"),
            json!({"cookie": "", "localStorage": {}, "captureMode": "status"}),
        )
        .await
        .expect_err("missing cookie must fail");
        assert!(
            error.contains("未在内置浏览器中检测到站点 Cookie"),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn browser_capture_patch_form_encrypts_secret_cookie_and_redacts_response() {
        use crate::plugins::paths::PluginPaths;
        use crate::plugins::tasks::store;
        use crate::plugins::tasks::types::{
            validate_and_normalize_script, ScheduledTaskUpsertInput, TaskExecutionOutcome,
            TaskFieldDef, TaskScriptRecord, TaskSource,
        };

        let db = crate::db::SqliteDbState::in_memory_for_test().expect("in-memory db");
        let dir = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(dir.path().to_path_buf());
        let mut script = TaskScriptRecord {
            id: "browser-capture".to_string(),
            name: "Browser Capture".to_string(),
            fields: vec![
                TaskFieldDef {
                    key: "cookie".to_string(),
                    label: "Cookie".to_string(),
                    field_type: "password".to_string(),
                    ..Default::default()
                },
                TaskFieldDef {
                    key: "cookieUserId".to_string(),
                    label: "User ID".to_string(),
                    field_type: "text".to_string(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        validate_and_normalize_script(&mut script).unwrap();
        let script = store::upsert_script(&db, script).unwrap();
        let task = store::save_task(
            &db,
            &paths,
            ScheduledTaskUpsertInput {
                source: TaskSource::Script,
                script_id: Some(script.id.clone()),
                name: "Browser capture task".to_string(),
                ..Default::default()
            },
        )
        .unwrap();
        let mut outcome = TaskExecutionOutcome {
            success: true,
            status: "success".to_string(),
            patch_form: Some(BTreeMap::from([
                ("cookie".to_string(), json!("session=secret-value")),
                ("cookieUserId".to_string(), json!("77")),
            ])),
            ..Default::default()
        };
        store::apply_task_patch_form(&db, &paths, &task.id, &mut outcome).unwrap();

        let returned = outcome.patch_form.clone().expect("remaining patchForm");
        assert!(
            !returned.contains_key("cookie"),
            "secret cookie must be stripped from the IPC response"
        );
        assert_eq!(returned.get("cookieUserId"), Some(&json!("77")));

        let record = store::get_task_record(&db, &task.id).unwrap().unwrap();
        assert_eq!(record.values.get("cookieUserId"), Some(&json!("77")));
        assert!(!record.values.contains_key("cookie"));
        assert!(
            !record.secrets_enc.contains("session=secret-value"),
            "secret must not be stored in plaintext"
        );
        let secrets = store::decrypt_task_secrets(&paths, &record).unwrap();
        assert_eq!(
            secrets.get("cookie").map(String::as_str),
            Some("session=secret-value")
        );
        let view = store::get_task_view(&db, &paths, &task.id).unwrap().unwrap();
        assert_eq!(view.saved_secrets.get("cookie"), Some(&true));
        assert!(!view.values.contains_key("cookie"));
    }
}
