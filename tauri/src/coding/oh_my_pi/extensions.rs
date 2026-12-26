use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;
use crate::host::Emitter;
use tokio::process::Command;

use super::constants::{OMP_ENV_KEY, OMP_EXTENSIONS_DIR};
use super::types::{
    OmpExtensionActionInput, OmpExtensionCommandResult, OmpExtensionInstallInput, OmpExtensionKind,
    OmpExtensionListResult, OmpExtensionScope, OmpExtensionSummary, OmpExtensionUpdateInput,
};
use crate::coding::cli_extensions::{self as shared, CliExtensionSpec};
use crate::coding::cli_resolver::{
    apply_create_no_window_tokio, build_local_tokio_command, local_cli_missing_hint,
    resolve_local_omp_program,
};
use crate::coding::runtime_location::{self, RuntimeLocationInfo, RuntimeLocationMode};
use crate::db::SqliteDbState;

/// OMP 与共享实现之间用到的差异（命令构造仍由 OMP 自己的 `omp plugin`
/// runner 负责，这里只提供共享 helper 需要的身份与内置扩展前缀）。
pub const OMP_EXTENSION_SPEC: CliExtensionSpec = CliExtensionSpec {
    cli_name: "omp",
    env_key: OMP_ENV_KEY,
    offline_env_key: "PI_OFFLINE",
    extensions_dir: OMP_EXTENSIONS_DIR,
    protected_prefixes: &["omp-deck-", "ai-toolbox-"],
    resource_type_keys: &[],
    scan_timeout: std::time::Duration::from_secs(20),
    wsl_sync_event: "wsl-sync-request-omp",
};

fn from_omp_kind(kind: OmpExtensionKind) -> shared::CliExtensionKind {
    match kind {
        OmpExtensionKind::Package => shared::CliExtensionKind::Package,
        OmpExtensionKind::LocalFile => shared::CliExtensionKind::LocalFile,
        OmpExtensionKind::LocalDirectory => shared::CliExtensionKind::LocalDirectory,
    }
}

const WSL_OMP_COMMAND_SCRIPT: &str = r#"path_prefix=$1
omp_root=$2
shift 2
if [ -n "$path_prefix" ]; then
    PATH="$path_prefix${PATH:+:$PATH}"
    export PATH
fi
export PI_CODING_AGENT_DIR="$omp_root"
exec "$@""#;

struct OmpCommandInvocation {
    command: Command,
    local_program_label: Option<String>,
}

pub fn get_omp_extensions_path_from_root(root_dir: &Path) -> PathBuf {
    root_dir.join(OMP_EXTENSIONS_DIR)
}

pub fn get_omp_packages_path_from_root(root_dir: &Path) -> PathBuf {
    // omp plugin 的 npm 包装在 ~/.omp/plugins/node_modules。
    root_dir
        .parent()
        .map(|config_root| config_root.join("plugins").join("node_modules"))
        .unwrap_or_else(|| root_dir.join("plugins").join("node_modules"))
}

pub async fn get_omp_extensions_path_async(db: &SqliteDbState) -> Result<PathBuf, String> {
    Ok(get_omp_extensions_path_from_root(
        &runtime_location::get_oh_my_pi_runtime_location_async(db)
            .await?
            .host_path,
    ))
}

/// Pins every `omp` invocation to the root this app selected.
///
/// Same reason as the comment on `omp_login_command`, but this covers the
/// commands the app runs itself. The pin belongs at this choke point rather
/// than at each call site: it was added for the login command and the catalog
/// refresh first, and the plugin path kept the unpinned behavior — measured,
/// `omp plugin list --json` returns an empty list under an exported profile, so
/// a user saw "no plugins installed" for plugins that were there.
const OMP_PROFILE_PIN: [&str; 2] = ["--profile", "default"];

/// The same pin as one shell-token suffix, for the copyable login command.
const OMP_PROFILE_PIN_SUFFIX: &str = "--profile default";

async fn build_omp_command(
    runtime_location: &RuntimeLocationInfo,
    args: &[&str],
) -> Result<OmpCommandInvocation, String> {
    match runtime_location.mode {
        RuntimeLocationMode::LocalWindows => {
            let omp_program = crate::host::async_runtime::spawn_blocking(resolve_local_omp_program)
                .await
                .map_err(|error| format!("Failed to resolve OMP CLI: {error}"))?;
            let local_program_label = omp_program.path.display().to_string();
            let mut command = build_local_tokio_command(&omp_program.path);
            command.args(OMP_PROFILE_PIN);
            command.args(args);
            command.env(OMP_ENV_KEY, &runtime_location.host_path);
            Ok(OmpCommandInvocation {
                command,
                local_program_label: Some(local_program_label),
            })
        }
        RuntimeLocationMode::WslDirect => {
            let wsl = runtime_location
                .wsl
                .as_ref()
                .ok_or_else(|| "Missing WSL runtime metadata for OMP plugin command".to_string())?;
            let local_program_label = format!("wsl -d {} -- omp", wsl.distro);
            let mut command = Command::new("wsl");
            apply_create_no_window_tokio(&mut command);
            command.args([
                "-d",
                &wsl.distro,
                "--exec",
                "/bin/sh",
                "-c",
                WSL_OMP_COMMAND_SCRIPT,
                "ai-toolbox-omp",
                &shared::wsl_path_prefix(wsl.linux_user_root.as_deref()),
                &wsl.linux_path,
                "env",
            ]);
            command.arg("omp");
            command.args(OMP_PROFILE_PIN);
            command.args(args);
            Ok(OmpCommandInvocation {
                command,
                local_program_label: Some(local_program_label),
            })
        }
    }
}

/// Human-readable CLI label for the resolved `omp` used by plugin ops.
fn resolve_omp_cli_display_path(runtime_location: &RuntimeLocationInfo) -> Option<String> {
    match runtime_location.mode {
        RuntimeLocationMode::LocalWindows => {
            Some(resolve_local_omp_program().path.display().to_string())
        }
        RuntimeLocationMode::WslDirect => runtime_location
            .wsl
            .as_ref()
            .map(|wsl| format!("wsl -d {} -- omp", wsl.distro)),
    }
}

fn build_omp_spawn_error(error: &std::io::Error, local_program_label: Option<&str>) -> String {
    let base_message = format!("Failed to run OMP plugin command: {error}");
    let manual_hint = crate::coding::cli_resolver::manual_cli_config_hint("omp");
    let with_hint = if error.kind() == std::io::ErrorKind::NotFound {
        let message = if let Some(label) = local_program_label {
            format!(
                "{base_message}. attempted_program={label}. {}",
                local_cli_missing_hint("omp")
            )
        } else {
            format!("{base_message}. {}", local_cli_missing_hint("omp"))
        };
        if manual_hint.is_empty() {
            message
        } else {
            format!("{message} {manual_hint}")
        }
    } else if !manual_hint.is_empty() {
        format!("{base_message} {manual_hint}")
    } else {
        base_message
    };
    shared::annotate_cli_command_error(&OMP_EXTENSION_SPEC, with_hint, local_program_label)
}

fn posix_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}

fn powershell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

/// Copyable terminal guidance; uses the same root and WSL PATH as the runner.
///
/// `--profile default` is not decoration. OMP resolves its agent directory from
/// `OMP_PROFILE`/`PI_PROFILE` *before* `PI_CODING_AGENT_DIR`, and the literal
/// profile name `default` is the one value that means "no profile" (upstream
/// `v$()` returns `undefined` for it). Without the flag, a user whose shell
/// exports `OMP_PROFILE` gets a login written to that profile's agent dir while
/// the UI reports the state of the directory we selected — the two disagree and
/// the account looks missing right after a successful login.
pub(super) fn omp_login_command(location: &RuntimeLocationInfo) -> Option<String> {
    match location.mode {
        RuntimeLocationMode::LocalWindows => {
            let program = resolve_local_omp_program();
            let root = location.host_path.to_string_lossy();
            let program = program.path.to_string_lossy();
            if cfg!(target_os = "windows") {
                Some(format!(
                    "$env:PI_CODING_AGENT_DIR={}; & {} {} login openai-codex",
                    powershell_quote(&root),
                    powershell_quote(&program),
                    OMP_PROFILE_PIN_SUFFIX
                ))
            } else {
                Some(format!(
                    "PI_CODING_AGENT_DIR={} {} {} login openai-codex",
                    posix_quote(&root),
                    posix_quote(&program),
                    OMP_PROFILE_PIN_SUFFIX
                ))
            }
        }
        RuntimeLocationMode::WslDirect => {
            let wsl = location.wsl.as_ref()?;
            let args = [
                "wsl".to_string(),
                "-d".to_string(),
                wsl.distro.clone(),
                "--exec".to_string(),
                "/bin/sh".to_string(),
                "-c".to_string(),
                WSL_OMP_COMMAND_SCRIPT.to_string(),
                "ai-toolbox-omp".to_string(),
                shared::wsl_path_prefix(wsl.linux_user_root.as_deref()),
                wsl.linux_path.clone(),
                "env".to_string(),
                "omp".to_string(),
                OMP_PROFILE_PIN[0].to_string(),
                OMP_PROFILE_PIN[1].to_string(),
                "login".to_string(),
                "openai-codex".to_string(),
            ];
            let quote = if cfg!(target_os = "windows") {
                powershell_quote
            } else {
                posix_quote
            };
            let prefix = if cfg!(target_os = "windows") {
                "& "
            } else {
                ""
            };
            Some(format!(
                "{prefix}{}",
                args.iter()
                    .map(|arg| quote(arg))
                    .collect::<Vec<_>>()
                    .join(" ")
            ))
        }
    }
}

pub(super) async fn run_omp_command(
    runtime_location: &RuntimeLocationInfo,
    args: &[&str],
) -> Result<String, String> {
    let OmpCommandInvocation {
        mut command,
        local_program_label,
    } = build_omp_command(runtime_location, args).await?;

    command.kill_on_drop(true);
    let output = command
        .output()
        .await
        .map_err(|error| build_omp_spawn_error(&error, local_program_label.as_deref()))?;

    let stdout_output = String::from_utf8_lossy(&output.stdout).to_string();
    if output.status.success() {
        return Ok(stdout_output);
    }

    let stderr_output = String::from_utf8_lossy(&output.stderr).trim().to_string();
    let stdout_trimmed = stdout_output.trim().to_string();
    let failure_message = if !stderr_output.is_empty() {
        stderr_output
    } else if !stdout_trimmed.is_empty() {
        stdout_trimmed
    } else {
        "Unknown OMP plugin command failure".to_string()
    };
    Err(shared::annotate_cli_command_error(
        &OMP_EXTENSION_SPEC,
        failure_message,
        local_program_label.as_deref(),
    ))
}

async fn probe_omp_cli_version(runtime_location: &RuntimeLocationInfo) -> Option<String> {
    let version = run_omp_command(runtime_location, &["--version"])
        .await
        .ok()?;
    let trimmed = version.lines().next().unwrap_or(version.as_str()).trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// 解析 `omp plugin list --json` 输出:`{ "npm": [...], "marketplace": [...] }`。
/// npm 条目形如 `{ name, version, path, manifest, enabledFeatures, enabled }`。
/// marketplace 条目形如 `{ id, scope, entries: [{ scope, installPath, version, ... }], shadowedBy }`。
fn parse_plugin_list_json(raw: &str) -> Vec<OmpExtensionSummary> {
    let Ok(parsed) = serde_json::from_str::<Value>(raw) else {
        return Vec::new();
    };
    let mut result = Vec::new();

    if let Some(npm) = parsed.get("npm").and_then(Value::as_array) {
        for entry in npm {
            let Some(name) = entry.get("name").and_then(Value::as_str) else {
                continue;
            };
            if name.trim().is_empty() {
                continue;
            }
            result.push(OmpExtensionSummary {
                id: format!("npm:{name}"),
                source: name.to_string(),
                scope: OmpExtensionScope::User,
                kind: OmpExtensionKind::Package,
                path: entry
                    .get("path")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                built_in: false,
                current_version: entry
                    .get("version")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                latest_version: None,
                update_available: false,
            });
        }
    }

    if let Some(marketplace) = parsed.get("marketplace").and_then(Value::as_array) {
        for entry in marketplace {
            let Some(id) = entry.get("id").and_then(Value::as_str) else {
                continue;
            };
            if id.trim().is_empty() {
                continue;
            }
            let scope = entry
                .get("scope")
                .and_then(Value::as_str)
                .map(|value| {
                    if value == "project" {
                        OmpExtensionScope::Project
                    } else {
                        OmpExtensionScope::User
                    }
                })
                .unwrap_or(OmpExtensionScope::Unknown);
            let first_entry = entry
                .get("entries")
                .and_then(Value::as_array)
                .and_then(|entries| entries.first());
            result.push(OmpExtensionSummary {
                id: format!("marketplace:{id}"),
                source: id.to_string(),
                scope,
                kind: OmpExtensionKind::Package,
                path: first_entry
                    .and_then(|first| first.get("installPath").and_then(Value::as_str))
                    .map(str::to_string),
                built_in: false,
                current_version: first_entry
                    .and_then(|first| first.get("version").and_then(Value::as_str))
                    .map(str::to_string),
                latest_version: None,
                update_available: false,
            });
        }
    }

    result
}

fn scan_local_extensions(extensions_path: &Path) -> Result<Vec<OmpExtensionSummary>, String> {
    let entries = match fs::read_dir(extensions_path) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(format!(
                "Failed to read OMP extensions directory {}: {error}",
                extensions_path.display()
            ));
        }
    };

    let mut result = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| {
            format!(
                "Failed to read OMP extensions directory entry in {}: {error}",
                extensions_path.display()
            )
        })?;
        let file_name = entry.file_name();
        let Some(file_name) = file_name.to_str() else {
            continue;
        };
        if file_name.starts_with('.') || file_name == "node_modules" || file_name.ends_with(".d.ts")
        {
            continue;
        }

        let path = entry.path();
        let file_type = entry.file_type().map_err(|error| {
            format!(
                "Failed to inspect OMP extension {}: {error}",
                path.display()
            )
        })?;
        let (source, kind) = if file_type.is_file() && file_name.ends_with(".ts") {
            (file_name.to_string(), OmpExtensionKind::LocalFile)
        } else if file_type.is_dir() && path.join("index.ts").is_file() {
            (file_name.to_string(), OmpExtensionKind::LocalDirectory)
        } else {
            continue;
        };

        result.push(OmpExtensionSummary {
            id: format!("local:{source}"),
            built_in: shared::is_protected_local_extension_source(&OMP_EXTENSION_SPEC, &source),
            source,
            scope: OmpExtensionScope::User,
            kind,
            path: Some(path.to_string_lossy().to_string()),
            current_version: None,
            latest_version: None,
            update_available: false,
        });
    }

    result.sort_by(|left, right| left.source.cmp(&right.source));
    Ok(result)
}

async fn enrich_npm_update_availability(
    db: &SqliteDbState,
    extensions: Vec<OmpExtensionSummary>,
) -> Vec<OmpExtensionSummary> {
    let mut package_names = Vec::new();
    let mut seen_names = HashSet::new();
    for extension in &extensions {
        if extension.kind != OmpExtensionKind::Package {
            continue;
        }
        // Use the prefixed `id` (e.g. `npm:name` / `marketplace:...`) for npm
        // lookup; `source` must stay raw for `omp plugin uninstall`/`upgrade`.
        // `parse_npm_package_source` requires the `npm:` prefix, so only npm
        // entries (whose id is `npm:...`) resolve — marketplace entries are
        // skipped here.
        let Some((package_name, pinned_version)) =
            shared::parse_npm_package_source(&extension.id)
        else {
            continue;
        };
        if pinned_version.is_some() {
            continue;
        }
        if extension.current_version.is_none() {
            continue;
        }
        let key = package_name.to_ascii_lowercase();
        if seen_names.insert(key) {
            package_names.push(package_name);
        }
    }

    if package_names.is_empty() {
        return extensions;
    }

    let latest_by_package = shared::fetch_latest_npm_versions(db, package_names).await;

    extensions
        .into_iter()
        .map(|mut extension| {
            if extension.kind != OmpExtensionKind::Package {
                return extension;
            }
            let Some((package_name, pinned_version)) =
                shared::parse_npm_package_source(&extension.id)
            else {
                return extension;
            };
            if pinned_version.is_some() {
                return extension;
            }
            let Some(latest_version) = latest_by_package
                .get(&package_name.to_ascii_lowercase())
                .cloned()
            else {
                return extension;
            };
            let update_available = extension
                .current_version
                .as_deref()
                .map(|current| shared::is_version_newer(&latest_version, current))
                .unwrap_or(false);
            extension.latest_version = Some(latest_version);
            extension.update_available = update_available;
            extension
        })
        .collect()
}

fn emit_extensions_changed(app: &crate::host::AppHandle, payload: &str) {
    let _ = app.emit("config-changed", payload);
}

#[ai_toolbox_rpc_macros::command]
pub async fn list_omp_extensions(
    state: crate::host::State<'_, SqliteDbState>,
) -> Result<OmpExtensionListResult, String> {
    let db = state.db();
    let runtime_location = runtime_location::get_oh_my_pi_runtime_location_async(&db).await?;
    let extensions_path = get_omp_extensions_path_from_root(&runtime_location.host_path);
    let packages_path = get_omp_packages_path_from_root(&runtime_location.host_path);
    let raw = run_omp_command(&runtime_location, &["plugin", "list", "--json"]).await?;
    let omp_extensions = parse_plugin_list_json(&raw);
    let local_extensions = scan_local_extensions(&extensions_path)?;
    let merged = shared::merge_extension_lists(omp_extensions, local_extensions, |extension| {
        extension
            .path
            .as_deref()
            .filter(|path| !path.trim().is_empty())
            .unwrap_or(&extension.source)
            .to_string()
    });
    let extensions = enrich_npm_update_availability(&db, merged).await;
    let cli_path = resolve_omp_cli_display_path(&runtime_location);
    let cli_version = probe_omp_cli_version(&runtime_location).await;

    Ok(OmpExtensionListResult {
        extensions_path: extensions_path.to_string_lossy().to_string(),
        packages_path: packages_path.to_string_lossy().to_string(),
        extensions,
        raw,
        cli_path,
        cli_version,
    })
}

#[ai_toolbox_rpc_macros::command]
pub async fn install_omp_extension(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    input: OmpExtensionInstallInput,
) -> Result<OmpExtensionCommandResult, String> {
    let source = input.source.trim();
    if source.is_empty() {
        return Err("OMP extension source cannot be empty".to_string());
    }

    let db = state.db();
    let runtime_location = runtime_location::get_oh_my_pi_runtime_location_async(&db).await?;
    let args = ["plugin", "install", source];
    let output = run_omp_command(&runtime_location, &args).await?;
    emit_extensions_changed(&app, "omp-extensions");

    Ok(OmpExtensionCommandResult {
        command: format!("omp {}", args.join(" ")),
        output: output.trim().to_string(),
    })
}

#[ai_toolbox_rpc_macros::command]
pub async fn uninstall_omp_extension(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    input: OmpExtensionActionInput,
) -> Result<OmpExtensionCommandResult, String> {
    let source = input.source.trim();
    if source.is_empty() {
        return Err("OMP extension source cannot be empty".to_string());
    }

    let db = state.db();
    let runtime_location = runtime_location::get_oh_my_pi_runtime_location_async(&db).await?;
    let extensions_path = get_omp_extensions_path_from_root(&runtime_location.host_path);
    let kind = input.kind.unwrap_or(OmpExtensionKind::Package);

    if kind != OmpExtensionKind::Package {
        let action = shared::CliExtensionActionInput {
            source: input.source.clone(),
            scope: None,
            kind: Some(from_omp_kind(kind)),
            path: input.path.clone(),
        };
        shared::delete_local_extension_with_label(
            &OMP_EXTENSION_SPEC,
            &extensions_path,
            &action,
            "OMP ",
        )?;
        emit_extensions_changed(&app, "omp-extensions");
        return Ok(OmpExtensionCommandResult {
            command: format!("delete {}", source),
            output: String::new(),
        });
    }

    let args = ["plugin", "uninstall", source];
    let output = run_omp_command(&runtime_location, &args).await?;
    emit_extensions_changed(&app, "omp-extensions");

    Ok(OmpExtensionCommandResult {
        command: format!("omp {}", args.join(" ")),
        output: output.trim().to_string(),
    })
}

#[ai_toolbox_rpc_macros::command]
pub async fn update_omp_extensions(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    input: Option<OmpExtensionUpdateInput>,
) -> Result<OmpExtensionCommandResult, String> {
    let db = state.db();
    let runtime_location = runtime_location::get_oh_my_pi_runtime_location_async(&db).await?;
    let single_source = input
        .as_ref()
        .and_then(|value| value.source.as_deref())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);

    // 单插件:`omp plugin upgrade <name>`;全部:`omp plugin upgrade`。
    let args: Vec<String> = if let Some(source) = single_source.as_deref() {
        vec![
            "plugin".to_string(),
            "upgrade".to_string(),
            source.to_string(),
        ]
    } else {
        vec!["plugin".to_string(), "upgrade".to_string()]
    };
    let output = run_omp_command(
        &runtime_location,
        &args.iter().map(String::as_str).collect::<Vec<_>>(),
    )
    .await?;
    emit_extensions_changed(&app, "omp-extensions");

    Ok(OmpExtensionCommandResult {
        command: format!("omp {}", args.join(" ")),
        output: output.trim().to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_omp_invocation_pins_the_profile() {
        // The runner's pin is injected in `build_omp_command`, the single choke
        // point for `run_omp_command`. Dropping it silently reroutes every
        // command to a profile directory, so the constants are asserted here: a
        // refactor that removes the injection has to delete this test too.
        assert_eq!(OMP_PROFILE_PIN, ["--profile", "default"]);
        assert_eq!(
            OMP_PROFILE_PIN_SUFFIX,
            OMP_PROFILE_PIN.join(" "),
            "the copyable command and the runner must pin the same profile"
        );
    }

    #[test]
    fn parses_plugin_list_json_with_npm_and_marketplace() {
        let raw = r#"{
  "npm": [
    {
      "name": "context-mode",
      "version": "1.2.3",
      "path": "/home/tester/.omp/plugins/node_modules/context-mode",
      "manifest": {},
      "enabledFeatures": null,
      "enabled": true
    }
  ],
  "marketplace": [
    {
      "id": "exa",
      "scope": "user",
      "entries": [
        {
          "scope": "user",
          "installPath": "/home/tester/.omp/plugins/exa",
          "version": "0.9.1",
          "installedAt": "2026-01-01T00:00:00.000Z",
          "lastUpdated": "2026-01-01T00:00:00.000Z"
        }
      ]
    }
  ]
}"#;

        let extensions = parse_plugin_list_json(raw);

        assert_eq!(extensions.len(), 2);
        assert_eq!(extensions[0].source, "context-mode");
        assert_eq!(extensions[0].current_version.as_deref(), Some("1.2.3"));
        assert_eq!(
            extensions[0].path.as_deref(),
            Some("/home/tester/.omp/plugins/node_modules/context-mode")
        );
        assert_eq!(extensions[1].source, "exa");
        assert_eq!(extensions[1].current_version.as_deref(), Some("0.9.1"));
        assert_eq!(extensions[1].scope, OmpExtensionScope::User);
    }

    #[test]
    fn scan_local_extensions_filters_sorts_and_reports_core_fields() {
        let temp = tempfile::tempdir().expect("temp dir");
        let extensions_path = temp.path().join("extensions");
        std::fs::create_dir_all(extensions_path.join("alpha")).expect("create alpha dir");
        std::fs::write(extensions_path.join("alpha").join("index.ts"), "export {};")
            .expect("write alpha index.ts");
        std::fs::create_dir_all(extensions_path.join("empty-dir")).expect("create empty dir");
        std::fs::create_dir_all(extensions_path.join("node_modules"))
            .expect("create node_modules");
        std::fs::write(extensions_path.join("beta.ts"), "export {};").expect("write beta.ts");
        std::fs::write(extensions_path.join("notes.txt"), "ignored").expect("write notes.txt");
        std::fs::write(extensions_path.join("types.d.ts"), "export {};").expect("write d.ts");
        std::fs::write(extensions_path.join(".hidden.ts"), "export {};").expect("write hidden");
        std::fs::write(extensions_path.join("omp-deck-builtin.ts"), "export {};")
            .expect("write protected extension");
        let alpha_path = extensions_path.join("alpha").to_string_lossy().to_string();

        let extensions = scan_local_extensions(&extensions_path).expect("scan local extensions");

        let sources: Vec<&str> = extensions.iter().map(|item| item.source.as_str()).collect();
        assert_eq!(sources, vec!["alpha", "beta.ts", "omp-deck-builtin.ts"]);
        assert_eq!(extensions[0].id, "local:alpha");
        assert_eq!(extensions[0].kind, OmpExtensionKind::LocalDirectory);
        assert_eq!(extensions[0].scope, OmpExtensionScope::User);
        assert_eq!(extensions[0].path.as_deref(), Some(alpha_path.as_str()));
        assert!(!extensions[0].built_in);
        assert_eq!(extensions[1].id, "local:beta.ts");
        assert_eq!(extensions[1].kind, OmpExtensionKind::LocalFile);
        assert!(!extensions[1].built_in);
        assert_eq!(extensions[2].kind, OmpExtensionKind::LocalFile);
        assert!(extensions[2].built_in);
        for extension in &extensions {
            assert_eq!(extension.scope, OmpExtensionScope::User);
            assert!(extension.current_version.is_none());
            assert!(extension.latest_version.is_none());
            assert!(!extension.update_available);
        }

        let missing = scan_local_extensions(&temp.path().join("missing")).expect("missing dir");
        assert!(missing.is_empty());
    }

    #[test]
    fn npm_plugin_list_entries_resolve_npm_source_from_id() {
        // parse_plugin_list_json stores the raw package name in `source` (kept
        // for `omp plugin uninstall`) and the `npm:`-prefixed id. The update
        // check parses from `id`, so this asserts the id round-trips through
        // parse_npm_package_source while the bare source is preserved.
        let raw = r#"{
            "npm": [
                { "name": "context-mode", "version": "0.9.1",
                  "path": "/home/t/.omp/plugins/node_modules/context-mode",
                  "manifest": {}, "enabledFeatures": [], "enabled": true },
                { "name": "exa", "version": "1.2.3",
                  "path": "/home/t/.omp/plugins/node_modules/exa",
                  "manifest": {}, "enabledFeatures": [], "enabled": true }
            ],
            "marketplace": []
        }"#;
        let extensions = parse_plugin_list_json(raw);
        assert_eq!(extensions.len(), 2);

        // source stays bare (used for uninstall/upgrade)
        assert_eq!(extensions[0].source, "context-mode");
        assert_eq!(extensions[1].source, "exa");
        // id carries the npm: prefix and resolves to the package name
        assert_eq!(extensions[0].id, "npm:context-mode");
        assert_eq!(extensions[1].id, "npm:exa");
        for extension in &extensions {
            let (package_name, _pinned) = shared::parse_npm_package_source(&extension.id)
                .expect("npm id must parse");
            assert_eq!(package_name, extension.source);
        }
    }

    #[test]
    fn packages_path_resolves_under_config_root_plugins() {
        let root = PathBuf::from("~").join(".omp").join("agent");
        assert_eq!(
            get_omp_packages_path_from_root(&root),
            PathBuf::from("~")
                .join(".omp")
                .join("plugins")
                .join("node_modules")
        );
    }
    #[test]
    fn login_guidance_quotes_shell_values_and_selected_wsl_root() {
        assert_eq!(posix_quote("/tmp/it's $root"), "'/tmp/it'\"'\"'s $root'");
        assert_eq!(powershell_quote("C:\\it's $root"), "'C:\\it''s $root'");
        let location = RuntimeLocationInfo {
            mode: RuntimeLocationMode::WslDirect,
            source: "custom".to_string(),
            host_path: PathBuf::from(r"\\wsl.localhost\Ubuntu\home\tester\custom root"),
            wsl: Some(crate::coding::runtime_location::WslLocationInfo {
                distro: "Ubuntu user's".to_string(),
                linux_path: "/home/tester/custom root".to_string(),
                linux_user_root: Some("/home/tester".to_string()),
            }),
        };
        let command = omp_login_command(&location).unwrap();
        assert!(command.contains("'/home/tester/custom root'"));
        assert!(command.contains("export PI_CODING_AGENT_DIR="));
        assert!(command.contains("/home/tester/.bun/bin"));
        // `--profile default` pins the agent dir: without it an exported
        // OMP_PROFILE/PI_PROFILE outranks PI_CODING_AGENT_DIR and the login
        // lands in a different directory than the one the UI reads.
        assert!(command.ends_with("'env' 'omp' '--profile' 'default' 'login' 'openai-codex'"));
        assert!(!command.contains("wsl.localhost"));
        let quote = if cfg!(target_os = "windows") {
            powershell_quote
        } else {
            posix_quote
        };
        assert!(command.contains(&quote("Ubuntu user's")));

        // The local branch is a different code path and needs the same pin.
        let local = RuntimeLocationInfo {
            mode: RuntimeLocationMode::LocalWindows,
            source: "db".to_string(),
            host_path: PathBuf::from(r"C:\Users\tester\.omp\agent"),
            wsl: None,
        };
        let local_command = omp_login_command(&local).unwrap();
        assert!(local_command.contains("--profile default login openai-codex"));
        assert!(local_command.contains("PI_CODING_AGENT_DIR="));
    }
}
