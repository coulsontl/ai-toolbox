//! System Tray Module
//!
//! Provides system tray icon and menu with flat structure:
//! - Open Main Window
//! - Current usage (statistics page's selected range)
//! - ─── OpenCode ────
//! - 主模型 / 小模型 (with submenus for model selection)
//! - ─── OpenCode 插件 ────
//! - Plugin options (with checkmarks for enabled plugins)
//! - ─── Oh My OpenAgent ───
//! - Config options (with checkmarks for applied config)
//! - ─── Claude Code ───
//! - Provider options (with checkmarks for applied provider)
//! - ─── MCP Servers ───
//! - MCP server options (with submenus for tool selection)
//! - Quit

use crate::coding::claude_code::tray_support as claude_tray;
use crate::coding::claude_desktop::tray_support as claude_desktop_tray;
use crate::coding::codex::tray_support as codex_tray;
use crate::coding::dsh::tray_support as dsh_tray;
use crate::coding::gemini_cli::tray_support as gemini_cli_tray;
use crate::coding::grok::tray_support as grok_tray;
use crate::coding::hermes::tray_support as hermes_tray;
use crate::coding::kimi::tray_support as kimi_tray;
use crate::coding::mcp::tray_support as mcp_tray;
use crate::coding::oh_my_openagent::tray_support as omo_tray;
use crate::coding::omo_native::tray_support as omo_native_tray;
use crate::coding::oh_my_opencode_slim::tray_support as omo_slim_tray;
use crate::coding::oh_my_pi::tray_support as omp_tray;
use crate::coding::open_claw::tray_support as openclaw_tray;
use crate::coding::open_code::tray_support as opencode_tray;
use crate::coding::pi::tray_support as pi_tray;
use crate::coding::skills::tray_support as skills_tray;
use crate::coding::zcode::tray_support as zcode_tray;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use tauri::{
    menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem, Submenu},
    tray::TrayIconBuilder,
    AppHandle, Emitter, Manager, Runtime,
};

#[derive(Clone, Copy)]
struct TrayTexts {
    show_window: &'static str,
    plugins_accounts: &'static str,
    quit: &'static str,
    lightweight_mode: &'static str,
    main_model: &'static str,
    small_model: &'static str,
    /// Model submenu label for the modules whose own window section is titled
    /// "默认模型" / "Default model" (Pi, Oh My Pi, DeepSeek Harness).
    default_model: &'static str,
    /// Hermes titles that same section "默认模型设置" / "Model Settings".
    model_settings: &'static str,
    global_prompt: &'static str,
    provider: &'static str,
    opencode_header: &'static str,
    opencode_plugins_header: &'static str,
    omo_header: &'static str,
    omo_slim_header: &'static str,
    omo_native_header: &'static str,
    claude_header: &'static str,
    codex_header: &'static str,
    grok_header: &'static str,
    kimi_header: &'static str,
    gemini_cli_header: &'static str,
    openclaw_header: &'static str,
    pi_header: &'static str,
    omp_header: &'static str,
    claude_desktop_header: &'static str,
    hermes_header: &'static str,
    dsh_header: &'static str,
    zcode_header: &'static str,
    skills_header: &'static str,
    mcp_header: &'static str,
    no_config: &'static str,
    no_model: &'static str,
    no_tools: &'static str,
    persona_submenu: &'static str,
    persona_enabled: &'static str,
    persona_open_page: &'static str,
    persona_none: &'static str,
}

/// Collapse any locale tag to one of the two shipped tray languages.
///
/// Mirrors `normalizeLanguage` in `web/i18n/language.ts`. This is for the **OS
/// locale**, which arrives as a POSIX/BCP-47 tag such as `zh_CN.UTF-8`, `C` or
/// `fr-FR` — stored settings do not go through here, see `shipped_language`.
fn normalize_language(tag: &str) -> &'static str {
    if tag.to_ascii_lowercase().starts_with("zh") {
        "zh-CN"
    } else {
        "en-US"
    }
}

/// The shipped language a stored value names, if it names one.
///
/// Mirrors `isSupportedLanguage` in `web/i18n/language.ts`. Anything else — the
/// empty string, a near-miss like `zh-TW`, a stray `system` — is not a choice:
/// the window reads those as "not chosen" and follows the system locale, so the
/// tray must not read them as a language either, or one session would show an
/// English window next to a Chinese tray.
fn shipped_language(stored: &str) -> Option<&'static str> {
    match stored {
        "zh-CN" => Some("zh-CN"),
        "en-US" => Some("en-US"),
        _ => None,
    }
}

/// The language a stored setting resolves to, given the OS locale tag.
///
/// Split out from `effective_language` so the fallback can be tested without
/// depending on the locale of the machine running the suite. `sys-locale` is
/// what plugin-os wraps; on Linux it reads `LC_ALL` / `LC_MESSAGES` / `LANG`, so
/// a `C` locale resolves to `en-US` rather than to a fixed language.
fn resolve_language(stored: &str, system_tag: Option<&str>) -> &'static str {
    shipped_language(stored)
        .unwrap_or_else(|| system_tag.map(normalize_language).unwrap_or("en-US"))
}

/// The language a stored setting resolves to on this machine.
///
/// A fresh install stores an empty string rather than a language, so an unset
/// value follows the OS locale instead of falling through to a fixed language.
/// An explicit choice is always preserved.
fn effective_language(stored: &str) -> &'static str {
    match shipped_language(stored) {
        Some(language) => language,
        // Only an unset or unrecognized value needs the OS locale. This runs on
        // every tray rebuild — every menu click and every settings save — and the
        // OS locale cannot change mid-session, so don't query it otherwise.
        None => resolve_language(stored, tauri_plugin_os::locale().as_deref()),
    }
}

fn tray_texts(language: &str) -> TrayTexts {
    // Callers pass a value from `effective_language`, i.e. always one of the two
    // shipped languages. Anything else renders English, which is also the only
    // answer that passes the catalogue's English-interface check under the C
    // locale it runs in.
    if language != "zh-CN" {
        TrayTexts {
            show_window: "Open Main Window",
            plugins_accounts: "Plugins: Channels & Accounts",
            quit: "Quit",
            lightweight_mode: "Lightweight Mode",
            main_model: "Main Model",
            small_model: "Small Model",
            default_model: "Default model",
            model_settings: "Model Settings",
            global_prompt: "Global Prompt",
            provider: "Provider",
            opencode_header: "OpenCode",
            opencode_plugins_header: "OpenCode Plugins",
            omo_header: "Oh My OpenAgent",
            omo_slim_header: "Oh My OpenCode Slim",
            omo_native_header: "OmO",
            claude_header: "Claude Code",
            codex_header: "Codex",
            grok_header: "Grok",
            kimi_header: "Kimi",
            gemini_cli_header: "Gemini CLI",
            openclaw_header: "OpenClaw",
            pi_header: "Pi",
            omp_header: "Oh My Pi",
            claude_desktop_header: "Claude Desktop",
            hermes_header: "Hermes",
            dsh_header: "DeepSeek Harness",
            zcode_header: "ZCode",
            skills_header: "Skills",
            mcp_header: "MCP Servers",
            no_config: "  No configs",
            no_model: "  No models",
            no_tools: "  No tools",
            persona_submenu: "Personas",
            persona_enabled: "Enable Persona Rewrite",
            persona_open_page: "Manage Personas...",
            persona_none: "  No personas",
        }
    } else {
        TrayTexts {
            show_window: "打开主界面",
            plugins_accounts: "插件：渠道与账号",
            quit: "退出",
            lightweight_mode: "轻量模式",
            main_model: "主模型",
            small_model: "小模型",
            default_model: "默认模型",
            model_settings: "默认模型设置",
            global_prompt: "全局提示词",
            provider: "供应商",
            opencode_header: "OpenCode",
            opencode_plugins_header: "OpenCode 插件",
            omo_header: "Oh My OpenAgent",
            omo_slim_header: "Oh My OpenCode Slim",
            omo_native_header: "OmO",
            claude_header: "Claude Code",
            codex_header: "Codex",
            grok_header: "Grok",
            kimi_header: "Kimi",
            gemini_cli_header: "Gemini CLI",
            openclaw_header: "OpenClaw",
            pi_header: "Pi",
            omp_header: "Oh My Pi",
            claude_desktop_header: "Claude Desktop",
            hermes_header: "Hermes",
            dsh_header: "DeepSeek Harness",
            zcode_header: "ZCode",
            skills_header: "Skills",
            mcp_header: "MCP Servers",
            no_config: "  暂无配置",
            no_model: "  暂无模型",
            no_tools: "  暂无工具",
            persona_submenu: "人设管理",
            persona_enabled: "启用人设改写",
            persona_open_page: "管理人设...",
            persona_none: "  暂无人设",
        }
    }
}

/// Prevents concurrent refresh_tray_menus execution
static TRAY_REFRESHING: AtomicBool = AtomicBool::new(false);
/// Signals that another refresh was requested during the current one
static TRAY_REFRESH_PENDING: AtomicBool = AtomicBool::new(false);
/// Text of the usage line currently attached to the tray menu. The periodic
/// refresh only rebuilds the whole menu when this changes: rebuilding is what
/// replaces the native popup menu (and its click subclass) on Windows, so doing
/// it unconditionally every minute races clicks on "Quit".
static LAST_USAGE_TEXT: Mutex<Option<String>> = Mutex::new(None);
/// Title last applied to the status bar (macOS menu bar / Linux AppIndicator
/// label). The outer `Option` is "an apply has happened"; the inner one is the
/// title itself (`None` = cleared). Only written on macOS/Linux, but kept on
/// every platform so the judgment stays testable.
#[cfg_attr(
    not(any(target_os = "macos", target_os = "linux")),
    allow(dead_code)
)]
static LAST_STATUS_BAR_TITLE: Mutex<Option<Option<String>>> = Mutex::new(None);
const TRAY_SHOW_MENU_ID: &str = "show";
const TRAY_QUIT_MENU_ID: &str = "app_quit";
const TRAY_LIGHTWEIGHT_MENU_ID: &str = "lightweight_mode";
const TRAY_PLUGINS_ACCOUNTS_MENU_ID: &str = "plugins_accounts";
const TRAY_PERSONA_TOGGLE_ENABLED_MENU_ID: &str = "persona_toggle_enabled";
const TRAY_PERSONA_OPEN_PAGE_MENU_ID: &str = "persona_open_page";
const TRAY_PERSONA_SELECT_PREFIX: &str = "persona_select_";
const GATEWAY_STATISTICS_PATH: &str = "/gateway/statistics";
const PLUGINS_ACCOUNTS_PATH: &str = "/plugins/accounts";
const PLUGINS_PERSONAS_PATH: &str = "/plugins/personas";
/// Emitted after the main window is up when a tray entry navigates to a page.
/// The payload is the target route, e.g. `/plugins/accounts`.
const TRAY_NAVIGATE_EVENT: &str = "tray-navigate";
/// Target route of a tray navigation requested while the webview was being
/// rebuilt. The freshly mounted frontend drains it through
/// `take_pending_tray_navigation` because the live event races its listener.
static PENDING_TRAY_NAVIGATION: Mutex<Option<String>> = Mutex::new(None);

/// How long the event loop gets to act on `app.exit` before the watchdog
/// concludes it was dropped.
const EXIT_WATCHDOG_GRACE: std::time::Duration = std::time::Duration::from_millis(2000);
/// Set on every quit request and cleared once the event loop commits to
/// exiting. Still set after the grace period means nothing ever acted on the
/// request.
static PENDING_EXIT_REQUEST: AtomicBool = AtomicBool::new(false);

/// Mark the exit as serviced. Called from the run loop once the event loop
/// commits to exiting, so the watchdog stands down instead of truncating a
/// shutdown that is merely slow.
pub(crate) fn note_exit_committed() {
    PENDING_EXIT_REQUEST.store(false, Ordering::SeqCst);
}

fn request_app_exit<R: Runtime>(app: &AppHandle<R>) {
    crate::APP_EXIT_REQUESTED.store(true, Ordering::SeqCst);
    PENDING_EXIT_REQUEST.store(true, Ordering::SeqCst);
    app.exit(0);

    // `app.exit` only asks the event loop to exit; a menu swap or a blocked
    // main-thread task can leave that request unserviced, which reads to the
    // user as "Quit does nothing". Only force the process down when the exit
    // was never picked up — a shutdown that did start is left to finish.
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(EXIT_WATCHDOG_GRACE).await;
        if !exit_watchdog_due(PENDING_EXIT_REQUEST.load(Ordering::SeqCst)) {
            return;
        }
        log::warn!("Exit request was never serviced; forcing process exit");
        app.cleanup_before_exit();
        std::process::exit(0);
    });
}

/// Whether the watchdog should take over: the request is still unserviced.
///
/// Kept as a pure function so the rule is testable without a live app.
fn exit_watchdog_due(request_still_pending: bool) -> bool {
    request_still_pending
}

/// Bring the main window forward, rebuilding it first when lightweight mode
/// destroyed it.
fn show_main_window<R: Runtime>(app: &AppHandle<R>) {
    if crate::lightweight::is_lightweight_mode() {
        if let Err(error) = crate::lightweight::exit_lightweight_mode(app) {
            eprintln!("Failed to exit lightweight mode: {error}");
        }
        return;
    }
    // macOS: Switch back to Regular mode to show in Dock
    #[cfg(target_os = "macos")]
    {
        use tauri::ActivationPolicy;
        let _ = app.set_activation_policy(ActivationPolicy::Regular);
    }

    if let Some(window) = crate::main_window(app) {
        // show() does not restore a minimized window on Windows.
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

/// Bring the main window forward and navigate it to `path`. In lightweight
/// mode the window is rebuilt, so the target is also left as a pending route
/// for the freshly mounted frontend to drain.
///
/// Shared by the host's own tray entries and plugin extension tray menus
/// (`plugins::extension_tray`).
pub(crate) fn navigate_main_window_to_route<R: Runtime>(app: &AppHandle<R>, path: &str) {
    if crate::lightweight::is_lightweight_mode() {
        mark_tray_navigation_pending(path);
    }
    show_main_window(app);
    let _ = app.emit(TRAY_NAVIGATE_EVENT, path);
}

/// Record that the next successfully loaded frontend should open `path`. Used
/// when the webview is being rebuilt and cannot have mounted its event
/// listener yet.
fn mark_tray_navigation_pending(path: &str) {
    if let Ok(mut pending) = PENDING_TRAY_NAVIGATION.lock() {
        *pending = Some(path.to_string());
    }
}

/// Frontend-facing command: atomically take the pending navigation request.
#[tauri::command]
pub fn take_pending_tray_navigation() -> Option<String> {
    PENDING_TRAY_NAVIGATION
        .lock()
        .ok()
        .and_then(|mut pending| pending.take())
}

#[cfg(target_os = "macos")]
use tauri::image::Image;

#[cfg(target_os = "macos")]
fn macos_tray_icon() -> Option<Image<'static>> {
    const ICON_BYTES: &[u8] = include_bytes!("../icons/tray/macos/statusbar_template@3x.png");

    match Image::from_bytes(ICON_BYTES) {
        Ok(icon) => Some(icon),
        Err(err) => {
            log::warn!("Failed to load macOS tray icon: {err}");
            None
        }
    }
}

/// 命令：刷新托盘菜单
#[tauri::command]
pub async fn refresh_tray_menu<R: Runtime>(app: AppHandle<R>) -> Result<(), String> {
    refresh_tray_menus(&app).await
}

/// Create system tray icon and menu.
///
/// Non-generic on purpose: the window-state plugin's save API is only
/// implemented for the concrete Wry runtime, and this is where entering
/// lightweight mode from the tray must persist the window first.
pub fn create_tray(app: &AppHandle) -> Result<(), Box<dyn std::error::Error>> {
    let texts = tauri::async_runtime::block_on(async {
        crate::settings::commands::get_settings(app.state())
            .await
            .map(|settings| tray_texts(effective_language(&settings.language)))
            .unwrap_or_else(|_| tray_texts(effective_language("")))
    });

    let quit_item = MenuItem::with_id(app, TRAY_QUIT_MENU_ID, texts.quit, true, None::<&str>)?;
    let show_item = MenuItem::with_id(
        app,
        TRAY_SHOW_MENU_ID,
        texts.show_window,
        true,
        None::<&str>,
    )?;
    let lightweight_item = CheckMenuItem::with_id(
        app,
        TRAY_LIGHTWEIGHT_MENU_ID,
        texts.lightweight_mode,
        true,
        crate::lightweight::is_lightweight_mode(),
        None::<&str>,
    )?;

    let menu = Menu::with_items(app, &[&show_item, &lightweight_item, &quit_item])?;

    let mut tray_builder = TrayIconBuilder::new()
        .menu(&menu)
        .on_menu_event(move |app, event| {
            let event_id = event.id().as_ref().to_string();

            if event_id == TRAY_SHOW_MENU_ID {
                show_main_window(app);
            } else if event_id == crate::tray_usage::TRAY_GATEWAY_USAGE_MENU_ID {
                // The menu line is itself the navigation: open the statistics
                // tab without a second click.
                navigate_main_window_to_route(app, GATEWAY_STATISTICS_PATH);
            } else if event_id == TRAY_PLUGINS_ACCOUNTS_MENU_ID {
                navigate_main_window_to_route(app, PLUGINS_ACCOUNTS_PATH);
            } else if event_id == TRAY_PERSONA_TOGGLE_ENABLED_MENU_ID {
                let app_handle = app.clone();
                tauri::async_runtime::spawn(async move {
                    let Some(manager) =
                        app_handle.try_state::<crate::plugins::PluginManagerState>()
                    else {
                        eprintln!("PluginManagerState is not registered yet");
                        return;
                    };
                    let manager = manager.inner().clone();
                    let enabled = crate::plugins::personas::get_persona_settings(manager.db())
                        .map(|settings| settings.enabled)
                        .unwrap_or(false);
                    if let Err(error) = crate::plugins::personas::set_persona_enabled(
                        &app_handle,
                        &manager,
                        !enabled,
                    )
                    .await
                    {
                        eprintln!("Failed to toggle persona rewrite: {error}");
                    }
                    let _ = refresh_tray_menus(&app_handle).await;
                });
            } else if let Some(persona_id) = persona_id_from_menu_id(&event_id) {
                let persona_id = persona_id.to_string();
                let app_handle = app.clone();
                tauri::async_runtime::spawn(async move {
                    let Some(manager) =
                        app_handle.try_state::<crate::plugins::PluginManagerState>()
                    else {
                        eprintln!("PluginManagerState is not registered yet");
                        return;
                    };
                    let manager = manager.inner().clone();
                    if let Err(error) = crate::plugins::personas::set_active_persona(
                        &app_handle,
                        &manager,
                        Some(persona_id),
                    )
                    .await
                    {
                        eprintln!("Failed to set active persona: {error}");
                    }
                    let _ = refresh_tray_menus(&app_handle).await;
                });
            } else if event_id == TRAY_PERSONA_OPEN_PAGE_MENU_ID {
                navigate_main_window_to_route(app, PLUGINS_PERSONAS_PATH);
            } else if event_id == TRAY_LIGHTWEIGHT_MENU_ID {
                if crate::lightweight::is_lightweight_mode() {
                    if let Err(e) = crate::lightweight::exit_lightweight_mode(app) {
                        eprintln!("Failed to exit lightweight mode: {}", e);
                    }
                } else {
                    // Persist while the window is alive: the plugin cannot read
                    // it after entering lightweight mode destroys it.
                    use tauri_plugin_window_state::AppHandleExt;
                    if let Err(error) = app.save_window_state(crate::WINDOW_STATE_FLAGS) {
                        eprintln!(
                            "Failed to persist window state before lightweight mode: {error}"
                        );
                    }
                    if let Err(e) = crate::lightweight::enter_lightweight_mode(app) {
                        eprintln!("Failed to enter lightweight mode: {}", e);
                    }
                }
            } else if event_id == TRAY_QUIT_MENU_ID {
                request_app_exit(app);
            } else if crate::plugins::extension_tray::is_extension_tray_menu_id(&event_id) {
                // Plugin extension tray entries are fully described by the
                // registry built with the menu; dispatch off the main thread
                // because opening a tab or window can wait on native calls.
                let app_handle = app.clone();
                tauri::async_runtime::spawn(async move {
                    if let Err(error) = crate::plugins::extension_tray::handle_tray_menu_click(
                        &app_handle,
                        &event_id,
                    )
                    .await
                    {
                        eprintln!("Failed to run a plugin tray entry: {error}");
                    }
                });
            } else if let Some(config_id) = event_id.strip_prefix("omo_config_") {
                let config_id = config_id.to_string();
                let app_handle = app.clone();
                tauri::async_runtime::spawn(async move {
                    if let Err(e) =
                        omo_tray::apply_oh_my_openagent_config(&app_handle, &config_id).await
                    {
                        eprintln!("Failed to apply Oh My OpenAgent config: {}", e);
                    }
                    // Refresh tray menu to update checkmarks
                    let _ = refresh_tray_menus(&app_handle).await;
                });
            } else if let Some(selection) = event_id.strip_prefix("omo_native_model_") {
                let selection = selection.to_string();
                let app_handle = app.clone();
                tauri::async_runtime::spawn(async move {
                    let Some((provider_key, model_id)) = selection.split_once('/') else {
                        eprintln!("Invalid OmO Native model tray selection: {}", selection);
                        return;
                    };
                    if let Err(e) =
                        omo_native_tray::apply_omo_native_model(&app_handle, provider_key, model_id)
                            .await
                    {
                        eprintln!("Failed to apply OmO Native model: {}", e);
                    }
                    let _ = refresh_tray_menus(&app_handle).await;
                });
            } else if let Some(config_id) = event_id.strip_prefix("omo_native_prompt_") {
                let config_id = config_id.to_string();
                let app_handle = app.clone();
                tauri::async_runtime::spawn(async move {
                    if let Err(e) =
                        omo_native_tray::apply_omo_native_prompt_config(&app_handle, &config_id)
                            .await
                    {
                        eprintln!("Failed to apply OmO Native prompt config: {}", e);
                    }
                    let _ = refresh_tray_menus(&app_handle).await;
                });
            } else if let Some(config_id) = event_id.strip_prefix("omo_slim_config_") {
                let config_id = config_id.to_string();
                let app_handle = app.clone();
                tauri::async_runtime::spawn(async move {
                    if let Err(e) =
                        omo_slim_tray::apply_oh_my_opencode_slim_config(&app_handle, &config_id)
                            .await
                    {
                        eprintln!("Failed to apply Oh My OpenCode Slim config: {}", e);
                    }
                    // Refresh tray menu to update checkmarks
                    let _ = refresh_tray_menus(&app_handle).await;
                });
            } else if let Some(provider_id) = event_id.strip_prefix("claude_provider_") {
                let provider_id = provider_id.to_string();
                let app_handle = app.clone();
                tauri::async_runtime::spawn(async move {
                    if let Err(e) =
                        claude_tray::apply_claude_code_provider(&app_handle, &provider_id).await
                    {
                        eprintln!("Failed to apply Claude provider: {}", e);
                    }
                    // Refresh tray menu to update checkmarks
                    let _ = refresh_tray_menus(&app_handle).await;
                });
            } else if let Some(config_id) = event_id.strip_prefix("claude_prompt_") {
                let config_id = config_id.to_string();
                let app_handle = app.clone();
                tauri::async_runtime::spawn(async move {
                    if let Err(e) =
                        claude_tray::apply_claude_prompt_config(&app_handle, &config_id).await
                    {
                        eprintln!("Failed to apply Claude prompt config: {}", e);
                    }
                    let _ = refresh_tray_menus(&app_handle).await;
                });
            } else if let Some(remaining) = event_id.strip_prefix("opencode_model_") {
                // Parse: opencode_model_main|small_provider/model_id
                if let Some((model_type, item_id)) = remaining.split_once('_') {
                    let model_type = model_type.to_string();
                    let item_id = item_id.to_string();
                    let app_handle = app.clone();
                    tauri::async_runtime::spawn(async move {
                        if let Err(e) =
                            opencode_tray::apply_opencode_model(&app_handle, &model_type, &item_id)
                                .await
                        {
                            eprintln!("Failed to apply OpenCode model: {}", e);
                        }
                        // Refresh tray menu to update checkmarks
                        let _ = refresh_tray_menus(&app_handle).await;
                    });
                }
            } else if let Some(plugin_name) = event_id.strip_prefix("opencode_plugin_") {
                let plugin_name = plugin_name.to_string();
                let app_handle = app.clone();
                tauri::async_runtime::spawn(async move {
                    if let Err(e) =
                        opencode_tray::apply_opencode_plugin(&app_handle, &plugin_name).await
                    {
                        eprintln!("Failed to apply OpenCode plugin: {}", e);
                    }
                    // Refresh tray menu to update checkmarks
                    let _ = refresh_tray_menus(&app_handle).await;
                });
            } else if let Some(config_id) = event_id.strip_prefix("opencode_prompt_") {
                let config_id = config_id.to_string();
                let app_handle = app.clone();
                tauri::async_runtime::spawn(async move {
                    if let Err(e) =
                        opencode_tray::apply_opencode_prompt_config(&app_handle, &config_id).await
                    {
                        eprintln!("Failed to apply OpenCode prompt config: {}", e);
                    }
                    let _ = refresh_tray_menus(&app_handle).await;
                });
            } else if let Some(provider_id) = event_id.strip_prefix("codex_provider_") {
                let provider_id = provider_id.to_string();
                let app_handle = app.clone();
                tauri::async_runtime::spawn(async move {
                    if let Err(e) =
                        codex_tray::apply_codex_provider(&app_handle, &provider_id).await
                    {
                        eprintln!("Failed to apply Codex provider: {}", e);
                    }
                    let _ = refresh_tray_menus(&app_handle).await;
                });
            } else if let Some(config_id) = event_id.strip_prefix("codex_prompt_") {
                let config_id = config_id.to_string();
                let app_handle = app.clone();
                tauri::async_runtime::spawn(async move {
                    if let Err(e) =
                        codex_tray::apply_codex_prompt_config(&app_handle, &config_id).await
                    {
                        eprintln!("Failed to apply Codex prompt config: {}", e);
                    }
                    let _ = refresh_tray_menus(&app_handle).await;
                });
            } else if let Some(provider_id) = event_id.strip_prefix("kimi_provider_") {
                let provider_id = provider_id.to_string();
                let app_handle = app.clone();
                tauri::async_runtime::spawn(async move {
                    if let Err(error) =
                        kimi_tray::apply_kimi_provider(&app_handle, &provider_id).await
                    {
                        eprintln!("Failed to apply Kimi provider: {error}");
                    }
                    let _ = refresh_tray_menus(&app_handle).await;
                });
            } else if let Some(model_key) = event_id.strip_prefix("kimi_model_") {
                let model_key = model_key.to_string();
                let app_handle = app.clone();
                tauri::async_runtime::spawn(async move {
                    if let Err(error) = kimi_tray::apply_kimi_model(&app_handle, &model_key).await {
                        eprintln!("Failed to apply Kimi model: {error}");
                    }
                    let _ = refresh_tray_menus(&app_handle).await;
                });
            } else if let Some(config_id) = event_id.strip_prefix("kimi_prompt_") {
                let config_id = config_id.to_string();
                let app_handle = app.clone();
                tauri::async_runtime::spawn(async move {
                    if let Err(error) =
                        kimi_tray::apply_kimi_prompt_config(&app_handle, &config_id).await
                    {
                        eprintln!("Failed to apply Kimi prompt: {error}");
                    }
                    let _ = refresh_tray_menus(&app_handle).await;
                });
            } else if let Some(row_id) = event_id.strip_prefix("zcode_provider_") {
                let row_id = row_id.to_string();
                let app_handle = app.clone();
                tauri::async_runtime::spawn(async move {
                    if let Err(error) =
                        zcode_tray::apply_zcode_provider(&app_handle, &row_id).await
                    {
                        eprintln!("Failed to apply ZCode provider: {error}");
                    }
                    let _ = refresh_tray_menus(&app_handle).await;
                });
            } else if let Some(config_id) = event_id.strip_prefix("zcode_prompt_") {
                let config_id = config_id.to_string();
                let app_handle = app.clone();
                tauri::async_runtime::spawn(async move {
                    if let Err(error) =
                        zcode_tray::apply_zcode_prompt_config(&app_handle, &config_id).await
                    {
                        eprintln!("Failed to apply ZCode prompt: {error}");
                    }
                    let _ = refresh_tray_menus(&app_handle).await;
                });
            } else if let Some(provider_id) = event_id.strip_prefix("grok_provider_") {
                let provider_id = provider_id.to_string();
                let app_handle = app.clone();
                tauri::async_runtime::spawn(async move {
                    if let Err(error) =
                        grok_tray::apply_grok_provider(&app_handle, &provider_id).await
                    {
                        eprintln!("Failed to apply Grok provider: {error}");
                    }
                    let _ = refresh_tray_menus(&app_handle).await;
                });
            } else if let Some(model_key) = event_id.strip_prefix("grok_model_") {
                let model_key = model_key.to_string();
                let app_handle = app.clone();
                tauri::async_runtime::spawn(async move {
                    if let Err(error) = grok_tray::apply_grok_model(&app_handle, &model_key).await {
                        eprintln!("Failed to apply Grok model: {error}");
                    }
                    let _ = refresh_tray_menus(&app_handle).await;
                });
            } else if let Some(config_id) = event_id.strip_prefix("grok_prompt_") {
                let config_id = config_id.to_string();
                let app_handle = app.clone();
                tauri::async_runtime::spawn(async move {
                    if let Err(error) =
                        grok_tray::apply_grok_prompt_config(&app_handle, &config_id).await
                    {
                        eprintln!("Failed to apply Grok prompt: {error}");
                    }
                    let _ = refresh_tray_menus(&app_handle).await;
                });
            } else if let Some(provider_id) = event_id.strip_prefix("geminicli_provider_") {
                let provider_id = provider_id.to_string();
                let app_handle = app.clone();
                tauri::async_runtime::spawn(async move {
                    if let Err(e) =
                        gemini_cli_tray::apply_gemini_cli_provider(&app_handle, &provider_id).await
                    {
                        eprintln!("Failed to apply Gemini CLI provider: {}", e);
                    }
                    let _ = refresh_tray_menus(&app_handle).await;
                });
            } else if let Some(config_id) = event_id.strip_prefix("geminicli_prompt_") {
                let config_id = config_id.to_string();
                let app_handle = app.clone();
                tauri::async_runtime::spawn(async move {
                    if let Err(e) =
                        gemini_cli_tray::apply_gemini_cli_prompt_config(&app_handle, &config_id)
                            .await
                    {
                        eprintln!("Failed to apply Gemini CLI prompt config: {}", e);
                    }
                    let _ = refresh_tray_menus(&app_handle).await;
                });
            } else if let Some(selection) = event_id.strip_prefix("pi_model_") {
                let selection = selection.to_string();
                let app_handle = app.clone();
                tauri::async_runtime::spawn(async move {
                    let Some((provider_key, model_id)) = selection.split_once('/') else {
                        eprintln!("Invalid Pi model tray selection: {}", selection);
                        return;
                    };
                    if let Err(e) =
                        pi_tray::apply_pi_model(&app_handle, provider_key, model_id).await
                    {
                        eprintln!("Failed to apply Pi model: {}", e);
                    }
                    let _ = refresh_tray_menus(&app_handle).await;
                });
            } else if let Some(config_id) = event_id.strip_prefix("pi_prompt_") {
                let config_id = config_id.to_string();
                let app_handle = app.clone();
                tauri::async_runtime::spawn(async move {
                    if let Err(e) = pi_tray::apply_pi_prompt_config(&app_handle, &config_id).await {
                        eprintln!("Failed to apply Pi prompt config: {}", e);
                    }
                    let _ = refresh_tray_menus(&app_handle).await;
                });
            } else if let Some(selection) = event_id.strip_prefix("omp_model_") {
                let selection = selection.to_string();
                let app_handle = app.clone();
                tauri::async_runtime::spawn(async move {
                    let Some((provider_key, model_id)) = selection.split_once('/') else {
                        eprintln!("Invalid OMP model tray selection: {}", selection);
                        return;
                    };
                    if let Err(e) =
                        omp_tray::apply_omp_model(&app_handle, provider_key, model_id).await
                    {
                        eprintln!("Failed to apply Oh My Pi model: {}", e);
                    }
                    let _ = refresh_tray_menus(&app_handle).await;
                });
            } else if let Some(config_id) = event_id.strip_prefix("omp_prompt_") {
                let config_id = config_id.to_string();
                let app_handle = app.clone();
                tauri::async_runtime::spawn(async move {
                    if let Err(e) = omp_tray::apply_omp_prompt_config(&app_handle, &config_id).await
                    {
                        eprintln!("Failed to apply Oh My Pi prompt config: {}", e);
                    }
                    let _ = refresh_tray_menus(&app_handle).await;
                });
            } else if let Some(provider_id) = event_id.strip_prefix("claude_desktop_provider_") {
                let provider_id = provider_id.to_string();
                let app_handle = app.clone();
                tauri::async_runtime::spawn(async move {
                    if let Err(e) = claude_desktop_tray::apply_claude_desktop_provider(
                        &app_handle,
                        &provider_id,
                    )
                    .await
                    {
                        eprintln!("Failed to apply Claude Desktop provider: {}", e);
                    }
                    let _ = refresh_tray_menus(&app_handle).await;
                });
            } else if let Some(selection) = event_id.strip_prefix("hermes_model_") {
                let selection = selection.to_string();
                let app_handle = app.clone();
                tauri::async_runtime::spawn(async move {
                    let Some((provider_key, model_id)) = selection.split_once('/') else {
                        eprintln!("Invalid Hermes model tray selection: {}", selection);
                        return;
                    };
                    if let Err(e) =
                        hermes_tray::apply_hermes_model(&app_handle, provider_key, model_id).await
                    {
                        eprintln!("Failed to apply Hermes model: {}", e);
                    }
                    let _ = refresh_tray_menus(&app_handle).await;
                });
            } else if let Some(config_id) = event_id.strip_prefix("hermes_prompt_") {
                let config_id = config_id.to_string();
                let app_handle = app.clone();
                tauri::async_runtime::spawn(async move {
                    if let Err(e) =
                        hermes_tray::apply_hermes_prompt_config(&app_handle, &config_id).await
                    {
                        eprintln!("Failed to apply Hermes prompt config: {}", e);
                    }
                    let _ = refresh_tray_menus(&app_handle).await;
                });
            } else if let Some(selection) = event_id.strip_prefix("dsh_model_") {
                let selection = selection.to_string();
                let app_handle = app.clone();
                tauri::async_runtime::spawn(async move {
                    let Some((provider_key, model_id)) = selection.split_once('/') else {
                        eprintln!("Invalid dsh model tray selection: {}", selection);
                        return;
                    };
                    if let Err(e) =
                        dsh_tray::apply_dsh_model(&app_handle, provider_key, model_id).await
                    {
                        eprintln!("Failed to apply dsh model: {}", e);
                    }
                    let _ = refresh_tray_menus(&app_handle).await;
                });
            } else if let Some(config_id) = event_id.strip_prefix("dsh_prompt_") {
                let config_id = config_id.to_string();
                let app_handle = app.clone();
                tauri::async_runtime::spawn(async move {
                    if let Err(e) = dsh_tray::apply_dsh_prompt_config(&app_handle, &config_id).await
                    {
                        eprintln!("Failed to apply dsh prompt config: {}", e);
                    }
                    let _ = refresh_tray_menus(&app_handle).await;
                });
            } else if let Some(item_id) = event_id.strip_prefix("openclaw_model_") {
                let item_id = item_id.to_string();
                let app_handle = app.clone();
                tauri::async_runtime::spawn(async move {
                    if let Err(e) = openclaw_tray::apply_openclaw_model(&app_handle, &item_id).await
                    {
                        eprintln!("Failed to apply OpenClaw model: {}", e);
                    }
                    let _ = refresh_tray_menus(&app_handle).await;
                });
            } else if let Some(remaining) = event_id.strip_prefix("skill_tool_") {
                // Parse: skill_tool_{skill_id}\x01{tool_key}
                if let Some(sep_pos) = remaining.find('\x01') {
                    let skill_id = remaining[..sep_pos].to_string();
                    let tool_key = remaining[sep_pos + 1..].to_string();
                    let app_handle = app.clone();
                    tauri::async_runtime::spawn(async move {
                        if let Err(e) =
                            skills_tray::apply_skills_tool_toggle(&app_handle, &skill_id, &tool_key)
                                .await
                        {
                            eprintln!("Failed to toggle skill tool: {}", e);
                        }
                        let _ = refresh_tray_menus(&app_handle).await;
                    });
                }
            } else if let Some(remaining) = event_id.strip_prefix("mcp_tool_") {
                // Parse: mcp_tool_{server_id}\x01{tool_key}
                if let Some(sep_pos) = remaining.find('\x01') {
                    let server_id = remaining[..sep_pos].to_string();
                    let tool_key = remaining[sep_pos + 1..].to_string();
                    let app_handle = app.clone();
                    tauri::async_runtime::spawn(async move {
                        if let Err(e) =
                            mcp_tray::apply_mcp_tool_toggle(&app_handle, &server_id, &tool_key)
                                .await
                        {
                            eprintln!("Failed to toggle MCP tool: {}", e);
                        }
                        let _ = refresh_tray_menus(&app_handle).await;
                    });
                }
            } else if let Some(remaining) = event_id.strip_prefix("agent_cli_provider_") {
                // Parse: agent_cli_provider_{agent_id}::{provider_id}. Agent ids
                // never contain `:`, so the separator is unambiguous.
                if let Some((agent_id, provider_id)) = remaining.split_once("::") {
                    let agent_id = agent_id.to_string();
                    let provider_id = provider_id.to_string();
                    let app_handle = app.clone();
                    tauri::async_runtime::spawn(async move {
                        if let Err(error) =
                            crate::plugins::agent_tray::apply_agent_tray_provider(
                                &app_handle,
                                &agent_id,
                                &provider_id,
                            )
                        {
                            eprintln!("Failed to apply agent provider: {error}");
                        }
                        let _ = refresh_tray_menus(&app_handle).await;
                    });
                }
            } else if let Some(remaining) = event_id.strip_prefix("agent_cli_prompt_") {
                if let Some((agent_id, prompt_id)) = remaining.split_once("::") {
                    let agent_id = agent_id.to_string();
                    let prompt_id = prompt_id.to_string();
                    let app_handle = app.clone();
                    tauri::async_runtime::spawn(async move {
                        if let Err(error) =
                            crate::plugins::agent_tray::apply_agent_tray_prompt(
                                &app_handle,
                                &agent_id,
                                &prompt_id,
                            )
                        {
                            eprintln!("Failed to apply agent prompt config: {error}");
                        }
                        let _ = refresh_tray_menus(&app_handle).await;
                    });
                }
            }
        })
        // macOS: 左键点击也显示菜单（与右键行为一致）
        .show_menu_on_left_click(true);

    #[cfg(target_os = "macos")]
    {
        if let Some(icon) = macos_tray_icon() {
            tray_builder = tray_builder.icon(icon).icon_as_template(true);
        } else if let Some(icon) = app.default_window_icon() {
            log::warn!("Falling back to default window icon for tray");
            tray_builder = tray_builder.icon(icon.clone());
        } else {
            log::warn!("Failed to load macOS tray icon for tray");
        }
    }

    #[cfg(not(target_os = "macos"))]
    {
        if let Some(icon) = app.default_window_icon() {
            tray_builder = tray_builder.icon(icon.clone());
        } else {
            log::warn!("Failed to get default window icon for tray");
        }
    }

    let _tray = tray_builder.build(app)?;

    // Store tray in app state for later updates
    app.manage(_tray);

    // Initial menu refresh
    let app_clone = app.clone();
    tauri::async_runtime::spawn(async move {
        let _ = refresh_tray_menus(&app_clone).await;
    });

    Ok(())
}

/// Refresh the tray menu only when the usage line actually changed.
///
/// This is the periodic path: it exists solely to keep the usage number
/// current, and rebuilding the whole native menu is what makes Windows swap
/// the popup menu (and its click subclass) out from under the user. Every
/// other reason to refresh goes through [`refresh_tray_menus`] directly.
pub async fn refresh_tray_usage_if_changed<R: Runtime>(app: &AppHandle<R>) -> Result<(), String> {
    let Ok(settings) = crate::settings::commands::get_settings(app.state()).await else {
        return Ok(());
    };
    let language = effective_language(&settings.language);
    let Some(snapshot) = load_tray_usage(app, language).await else {
        return Ok(());
    };

    // `set_title` only updates the menu bar text — it does not rebuild the
    // popup menu — so applying it is safe even while the menu is open.
    apply_status_bar_title(app, snapshot.status_bar_title.as_deref());

    if usage_text_is_unchanged(&snapshot.menu_text) {
        return Ok(());
    }

    if tray_menu_is_open(app).await {
        // Rebuilding now would pull the native popup menu out from under the
        // click. Leave the old text in place; the next tick retries.
        return Ok(());
    }

    refresh_tray_menus(app).await
}

/// Whether `text` matches the usage line last written to the menu.
fn usage_text_is_unchanged(text: &str) -> bool {
    LAST_USAGE_TEXT
        .lock()
        .map(|last| last.as_deref() == Some(text))
        .unwrap_or(false)
}

/// Whether the tray popup menu is currently open, so a rebuild would race the
/// user's click. Windows reports this through the GUI thread state; other
/// platforms have no equivalent cheap probe and always answer `false`.
#[cfg(windows)]
async fn tray_menu_is_open<R: Runtime>(app: &AppHandle<R>) -> bool {
    let Some(tray) = app.try_state::<tauri::tray::TrayIcon>() else {
        return false;
    };
    // `HWND` is `!Send`, so resolve it and query the thread state inside the
    // same main-thread closure and only ship the `bool` back.
    let Ok(is_open) = tray.with_inner_tray_icon(|inner| {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            GetGUIThreadInfo, GetWindowThreadProcessId, GUITHREADINFO, GUI_POPUPMENUMODE,
        };

        let hwnd = inner.window_handle();
        let mut info = GUITHREADINFO {
            cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: `hwnd` belongs to the live tray icon and stays valid for the
        // duration of the call; `info` is a correctly sized output struct.
        let result = unsafe {
            GetGUIThreadInfo(
                GetWindowThreadProcessId(hwnd, std::ptr::null_mut()),
                &mut info,
            )
        };
        // `GUI_POPUPMENUMODE` is the flag a `TrackPopupMenu` loop sets; the
        // tray menu here is a popup, not a window menu bar
        // (`GUI_INMENUMODE` alone would miss it).
        result != 0 && info.flags & GUI_POPUPMENUMODE != 0
    }) else {
        return false;
    };

    is_open
}

#[cfg(not(windows))]
async fn tray_menu_is_open<R: Runtime>(_app: &AppHandle<R>) -> bool {
    false
}

/// Refresh tray menus with deduplication (coalescing pattern)
pub async fn refresh_tray_menus<R: Runtime>(app: &AppHandle<R>) -> Result<(), String> {
    // If already refreshing, mark pending and return
    if TRAY_REFRESHING
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        TRAY_REFRESH_PENDING.store(true, Ordering::SeqCst);
        return Ok(());
    }

    loop {
        TRAY_REFRESH_PENDING.store(false, Ordering::SeqCst);
        let result = refresh_tray_menus_inner(app).await;

        if !TRAY_REFRESH_PENDING.load(Ordering::SeqCst) {
            TRAY_REFRESHING.store(false, Ordering::SeqCst);
            return result;
        }
        // A new request came in during refresh, loop once more
    }
}

/// Refresh tray menus with flat structure
async fn refresh_tray_menus_inner<R: Runtime>(app: &AppHandle<R>) -> Result<(), String> {
    let (visible_tabs, texts, language) = match crate::settings::commands::get_settings(app.state()).await {
        Ok(settings) => (
            settings.visible_tabs,
            tray_texts(effective_language(&settings.language)),
            effective_language(&settings.language),
        ),
        Err(err) => {
            log::warn!("Failed to read settings for tray visibility: {err}");
            (
                vec![
                    "opencode".to_string(),
                    "claudecode".to_string(),
                    "codex".to_string(),
                    "grok".to_string(),
                    "kimi".to_string(),
                    "geminicli".to_string(),
                    "openclaw".to_string(),
                    "pi".to_string(),
                    "oh_my_pi".to_string(),
                    "claudedesktop".to_string(),
                    "hermes".to_string(),
                    "dsh".to_string(),
                ],
                // The stored language is unknown rather than unset — the read
                // failed, so an explicit choice cannot be recovered here. An
                // unknown value resolves like an unset one, through the OS
                // locale; forcing Chinese (what this branch used to do) is what
                // the catalogue's English check fails on. Any later successful
                // rebuild restores the stored value.
                tray_texts(effective_language("")),
                effective_language(""),
            )
        }
    };

    let is_tab_visible = |tab: &str| visible_tabs.iter().any(|item| item == tab);

    // Built first: it awaits the database, and every menu handle created below
    // is `!Send`. Holding one across this await would make the whole menu
    // future `!Send` and break every `spawn(refresh_tray_menus)` caller.
    let usage_snapshot = load_tray_usage(app, language).await;
    let usage_item = match usage_snapshot
        .as_ref()
        .map(|snapshot| snapshot.menu_text.as_str())
    {
        Some(text) => Some(
            MenuItem::with_id(
                app,
                crate::tray_usage::TRAY_GATEWAY_USAGE_MENU_ID,
                text,
                true,
                None::<&str>,
            )
            .map_err(|e| e.to_string())?,
        ),
        None => None,
    };

    // Check if modules are enabled
    let opencode_enabled =
        is_tab_visible("opencode") && opencode_tray::is_enabled_for_tray(app).await;
    let omo_enabled = is_tab_visible("opencode") && omo_tray::is_enabled_for_tray(app).await;
    let omo_slim_enabled =
        is_tab_visible("opencode") && omo_slim_tray::is_enabled_for_tray(app).await;
    let omo_native_enabled =
        is_tab_visible("omo_native") && omo_native_tray::is_enabled_for_tray(app).await;
    let claude_enabled =
        is_tab_visible("claudecode") && claude_tray::is_enabled_for_tray(app).await;
    let codex_enabled = is_tab_visible("codex") && codex_tray::is_enabled_for_tray(app).await;
    let grok_enabled = is_tab_visible("grok") && grok_tray::is_enabled_for_tray(app).await;
    let kimi_enabled = is_tab_visible("kimi") && kimi_tray::is_enabled_for_tray(app).await;
    let gemini_cli_enabled =
        is_tab_visible("geminicli") && gemini_cli_tray::is_enabled_for_tray(app).await;
    let openclaw_enabled =
        is_tab_visible("openclaw") && openclaw_tray::is_enabled_for_tray(app).await;
    let pi_enabled = is_tab_visible("pi") && pi_tray::is_enabled_for_tray(app).await;
    let omp_enabled = is_tab_visible("oh_my_pi") && omp_tray::is_enabled_for_tray(app).await;
    let claude_desktop_enabled =
        is_tab_visible("claudedesktop") && claude_desktop_tray::is_enabled_for_tray(app).await;
    let hermes_enabled = is_tab_visible("hermes") && hermes_tray::is_enabled_for_tray(app).await;
    let dsh_enabled = is_tab_visible("dsh") && dsh_tray::is_enabled_for_tray(app).await;
    let zcode_enabled = is_tab_visible("zcode") && zcode_tray::is_enabled_for_tray(app).await;
    let opencode_plugins_enabled =
        is_tab_visible("opencode") && opencode_tray::is_plugins_enabled_for_tray(app).await;
    let skills_enabled = skills_tray::is_skills_enabled_for_tray(app).await;

    // Get data from modules (only if enabled)
    let (mut main_model_data, mut small_model_data) = if opencode_enabled {
        opencode_tray::get_opencode_tray_model_data(app).await?
    } else {
        (
            opencode_tray::TrayModelData {
                title: texts.main_model.to_string(),
                current_display: String::new(),
                items: vec![],
            },
            opencode_tray::TrayModelData {
                title: texts.small_model.to_string(),
                current_display: String::new(),
                items: vec![],
            },
        )
    };
    main_model_data.title = texts.main_model.to_string();
    small_model_data.title = texts.small_model.to_string();

    let mut opencode_plugin_data = if opencode_plugins_enabled {
        opencode_tray::get_opencode_tray_plugin_data(app).await?
    } else {
        opencode_tray::TrayPluginData {
            title: texts.opencode_plugins_header.to_string(),
            items: vec![],
        }
    };
    opencode_plugin_data.title = texts.opencode_plugins_header.to_string();

    let mut opencode_prompt_data = if opencode_enabled {
        opencode_tray::get_opencode_prompt_tray_data(app).await?
    } else {
        opencode_tray::TrayPromptData {
            title: texts.global_prompt.to_string(),
            current_display: String::new(),
            items: vec![],
        }
    };
    opencode_prompt_data.title = texts.global_prompt.to_string();

    let mut omo_data = if omo_enabled {
        omo_tray::get_oh_my_openagent_tray_data(app).await?
    } else {
        omo_tray::TrayConfigData {
            title: texts.omo_header.to_string(),
            items: vec![],
        }
    };
    omo_data.title = texts.omo_header.to_string();

    let mut omo_slim_data = if omo_slim_enabled {
        omo_slim_tray::get_oh_my_opencode_slim_tray_data(app).await?
    } else {
        omo_slim_tray::TrayConfigData {
            title: texts.omo_slim_header.to_string(),
            items: vec![],
        }
    };
    omo_slim_data.title = texts.omo_slim_header.to_string();

    // ⚠️ 这里**不再**取「Agent·Category 方案」列表。
    //
    // 那一组菜单项是本页早期的方案切换（`omo_native_config_`），页面收敛后
    // 编辑界面已撤，只剩托盘在写——于是托盘里永远挂着一个「暂无配置」，
    // 而用户在页面上根本没有入口去创建方案（2026-10-07 用户指出「提示没有配置，
    // 我本地现在有2个配置的啊，同时快捷菜单里放配置好像是没有用的」）。
    //
    // 后端命令与 `omo_native_agents_config` 表**保留**（备份恢复、
    // `reapply_applied_runtime` 还在用），只是托盘不再展示。

    // 与 Pi 对齐的两个区块（2026-10-07 用户指出此前缺失）。
    // 标题由本模块重新盖章（数据源拿不到托盘语言），与 pi/omp 的写法一致。
    let mut omo_native_model_data = if omo_native_enabled {
        omo_native_tray::get_omo_native_tray_model_data(app).await?
    } else {
        omo_native_tray::TrayModelData::empty("")
    };
    omo_native_model_data.title = texts.default_model.to_string();

    let mut omo_native_prompt_data = if omo_native_enabled {
        omo_native_tray::get_omo_native_prompt_tray_data(app).await?
    } else {
        omo_native_tray::TrayPromptData::empty(texts.global_prompt)
    };
    omo_native_prompt_data.title = texts.global_prompt.to_string();

    let mut claude_data = if claude_enabled {
        claude_tray::get_claude_code_tray_data(app).await?
    } else {
        claude_tray::TrayProviderData {
            title: texts.claude_header.to_string(),
            current_display: String::new(),
            items: vec![],
        }
    };
    claude_data.title = texts.claude_header.to_string();

    let mut claude_prompt_data = if claude_enabled {
        claude_tray::get_claude_prompt_tray_data(app).await?
    } else {
        claude_tray::TrayPromptData {
            title: texts.global_prompt.to_string(),
            current_display: String::new(),
            items: vec![],
        }
    };
    claude_prompt_data.title = texts.global_prompt.to_string();

    let mut codex_data = if codex_enabled {
        codex_tray::get_codex_tray_data(app).await?
    } else {
        codex_tray::TrayProviderData {
            title: texts.codex_header.to_string(),
            current_display: String::new(),
            items: vec![],
        }
    };
    codex_data.title = texts.codex_header.to_string();

    let mut codex_prompt_data = if codex_enabled {
        codex_tray::get_codex_prompt_tray_data(app).await?
    } else {
        codex_tray::TrayPromptData {
            title: texts.global_prompt.to_string(),
            current_display: String::new(),
            items: vec![],
        }
    };
    codex_prompt_data.title = texts.global_prompt.to_string();

    let mut grok_data = if grok_enabled {
        grok_tray::get_grok_tray_data(app).await?
    } else {
        grok_tray::TrayProviderData {
            title: texts.grok_header.to_string(),
            current_display: String::new(),
            items: vec![],
        }
    };
    grok_data.title = texts.grok_header.to_string();
    let mut grok_model_data = if grok_enabled {
        grok_tray::get_grok_model_tray_data(app).await?
    } else {
        grok_tray::TrayModelData {
            title: texts.main_model.to_string(),
            current_display: String::new(),
            items: vec![],
        }
    };
    grok_model_data.title = texts.main_model.to_string();

    let mut kimi_data = if kimi_enabled {
        kimi_tray::get_kimi_tray_data(app).await?
    } else {
        kimi_tray::TrayProviderData {
            title: texts.kimi_header.to_string(),
            current_display: String::new(),
            items: vec![],
        }
    };
    kimi_data.title = texts.kimi_header.to_string();
    let mut kimi_model_data = if kimi_enabled {
        kimi_tray::get_kimi_model_tray_data(app).await?
    } else {
        kimi_tray::TrayModelData {
            title: texts.main_model.to_string(),
            current_display: String::new(),
            items: vec![],
        }
    };
    kimi_model_data.title = texts.main_model.to_string();

    let mut kimi_prompt_data = if kimi_enabled {
        kimi_tray::get_kimi_prompt_tray_data(app).await?
    } else {
        kimi_tray::TrayPromptData {
            title: texts.global_prompt.to_string(),
            current_display: String::new(),
            items: vec![],
        }
    };
    kimi_prompt_data.title = texts.global_prompt.to_string();

    let mut zcode_data = if zcode_enabled {
        zcode_tray::get_zcode_tray_data(app).await?
    } else {
        zcode_tray::TrayProviderData {
            title: texts.zcode_header.to_string(),
            current_display: String::new(),
            items: vec![],
        }
    };
    zcode_data.title = texts.zcode_header.to_string();

    let mut zcode_prompt_data = if zcode_enabled {
        zcode_tray::get_zcode_prompt_tray_data(app).await?
    } else {
        zcode_tray::TrayPromptData {
            title: texts.global_prompt.to_string(),
            current_display: String::new(),
            items: vec![],
        }
    };
    zcode_prompt_data.title = texts.global_prompt.to_string();

    let mut grok_prompt_data = if grok_enabled {
        grok_tray::get_grok_prompt_tray_data(app).await?
    } else {
        grok_tray::TrayPromptData {
            title: texts.global_prompt.to_string(),
            current_display: String::new(),
            items: vec![],
        }
    };
    grok_prompt_data.title = texts.global_prompt.to_string();

    let mut gemini_cli_data = if gemini_cli_enabled {
        gemini_cli_tray::get_gemini_cli_tray_data(app).await?
    } else {
        gemini_cli_tray::TrayProviderData {
            title: texts.gemini_cli_header.to_string(),
            current_display: String::new(),
            items: vec![],
        }
    };
    gemini_cli_data.title = texts.gemini_cli_header.to_string();

    let mut gemini_cli_prompt_data = if gemini_cli_enabled {
        gemini_cli_tray::get_gemini_cli_prompt_tray_data(app).await?
    } else {
        gemini_cli_tray::TrayPromptData {
            title: texts.global_prompt.to_string(),
            current_display: String::new(),
            items: vec![],
        }
    };
    gemini_cli_prompt_data.title = texts.global_prompt.to_string();

    let mut openclaw_model_data = if openclaw_enabled {
        openclaw_tray::get_openclaw_tray_model_data(app).await?
    } else {
        openclaw_tray::TrayModelData {
            title: texts.main_model.to_string(),
            current_display: String::new(),
            items: vec![],
        }
    };
    openclaw_model_data.title = texts.main_model.to_string();

    let mut pi_data = if pi_enabled {
        pi_tray::get_pi_tray_data(app).await?
    } else {
        pi_tray::TrayModelData {
            title: String::new(),
            current_display: String::new(),
            items: vec![],
        }
    };
    // The module that built this data has no access to the tray language, so the
    // title it ships ("默认模型") is re-stamped here — same as the openclaw path
    // above. It is the only owner of the title; the empty string above is not a
    // fallback.
    pi_data.title = texts.default_model.to_string();

    let mut pi_prompt_data = if pi_enabled {
        pi_tray::get_pi_prompt_tray_data(app).await?
    } else {
        pi_tray::TrayPromptData {
            title: texts.global_prompt.to_string(),
            current_display: String::new(),
            items: vec![],
        }
    };
    pi_prompt_data.title = texts.global_prompt.to_string();

    let mut omp_data = if omp_enabled {
        omp_tray::get_omp_tray_data(app).await?
    } else {
        omp_tray::TrayModelData {
            title: String::new(),
            current_display: String::new(),
            items: vec![],
        }
    };
    // Re-stamped with this module's own wording, like the pi path above.
    omp_data.title = texts.default_model.to_string();

    let mut omp_prompt_data = if omp_enabled {
        omp_tray::get_omp_prompt_tray_data(app).await?
    } else {
        omp_tray::TrayPromptData {
            title: texts.global_prompt.to_string(),
            current_display: String::new(),
            items: vec![],
        }
    };
    omp_prompt_data.title = texts.global_prompt.to_string();

    let claude_desktop_data = if claude_desktop_enabled {
        claude_desktop_tray::get_claude_desktop_tray_data(app).await?
    } else {
        claude_desktop_tray::TrayProviderData {
            title: texts.claude_desktop_header.to_string(),
            current_display: String::new(),
            items: vec![],
        }
    };

    let mut hermes_data = if hermes_enabled {
        hermes_tray::get_hermes_tray_data(app).await?
    } else {
        hermes_tray::TrayModelData {
            title: String::new(),
            current_display: String::new(),
            items: vec![],
        }
    };
    // Hermes titles this section 默认模型设置 / Model Settings in its own window.
    hermes_data.title = texts.model_settings.to_string();

    let mut hermes_prompt_data = if hermes_enabled {
        hermes_tray::get_hermes_prompt_tray_data(app).await?
    } else {
        hermes_tray::TrayPromptData {
            title: texts.global_prompt.to_string(),
            current_display: String::new(),
            items: vec![],
        }
    };
    hermes_prompt_data.title = texts.global_prompt.to_string();

    let mut dsh_data = if dsh_enabled {
        dsh_tray::get_dsh_tray_data(app).await?
    } else {
        dsh_tray::TrayModelData {
            title: String::new(),
            current_display: String::new(),
            items: vec![],
        }
    };
    // DSH titles this section 默认模型 / Default Model in its own window.
    dsh_data.title = texts.default_model.to_string();

    let mut dsh_prompt_data = if dsh_enabled {
        dsh_tray::get_dsh_prompt_tray_data(app).await?
    } else {
        dsh_tray::TrayPromptData {
            title: texts.global_prompt.to_string(),
            current_display: String::new(),
            items: vec![],
        }
    };
    dsh_prompt_data.title = texts.global_prompt.to_string();

    let mut skills_data = if skills_enabled {
        skills_tray::get_skills_tray_data(app).await?
    } else {
        skills_tray::TraySkillData {
            title: texts.skills_header.to_string(),
            items: vec![],
        }
    };
    skills_data.title = texts.skills_header.to_string();
    let mcp_enabled = mcp_tray::is_mcp_enabled_for_tray(app).await;
    let mut mcp_data = if mcp_enabled {
        mcp_tray::get_mcp_tray_data(app).await?
    } else {
        mcp_tray::TrayMcpData {
            title: texts.mcp_header.to_string(),
            items: vec![],
        }
    };
    mcp_data.title = texts.mcp_header.to_string();

    // Plugin CLI agent sections: header + provider submenu + prompt submenu.
    // Their items live in the same scope as every other menu handle.
    let mut agent_menu_sections: Vec<(
        MenuItem<R>,
        Option<Submenu<R>>,
        Option<Submenu<R>>,
    )> = Vec::new();
    for section in crate::plugins::agent_tray::collect_agent_tray_sections(app) {
        let header = MenuItem::with_id(
            app,
            format!("agent_cli_header_{}", section.agent_id),
            &section.display_name,
            false,
            None::<&str>,
        )
        .map_err(|e| e.to_string())?;
        let provider_submenu = if section.providers.is_empty() {
            None
        } else {
            let current = section
                .providers
                .iter()
                .find(|item| item.is_selected)
                .map(|item| item.display_name.clone())
                .unwrap_or_default();
            let title = if current.is_empty() {
                texts.provider.to_string()
            } else {
                format!("{} ({})", texts.provider, current)
            };
            let submenu = Submenu::with_id(
                app,
                format!("agent_cli_provider_submenu_{}", section.agent_id),
                &title,
                true,
            )
            .map_err(|e| e.to_string())?;
            for item in &section.providers {
                let menu_item = CheckMenuItem::with_id(
                    app,
                    format!("agent_cli_provider_{}::{}", section.agent_id, item.id),
                    &item.display_name,
                    !item.is_disabled,
                    item.is_selected,
                    None::<&str>,
                )
                .map_err(|e| e.to_string())?;
                submenu.append(&menu_item).map_err(|e| e.to_string())?;
            }
            Some(submenu)
        };
        let prompt_submenu = if section.prompts.is_empty() {
            None
        } else {
            let current = section
                .prompts
                .iter()
                .find(|item| item.is_selected)
                .map(|item| item.display_name.clone())
                .unwrap_or_default();
            let title = if current.is_empty() {
                texts.global_prompt.to_string()
            } else {
                format!("{} ({})", texts.global_prompt, current)
            };
            let submenu = Submenu::with_id(
                app,
                format!("agent_cli_prompt_submenu_{}", section.agent_id),
                &title,
                true,
            )
            .map_err(|e| e.to_string())?;
            for item in &section.prompts {
                let menu_item = CheckMenuItem::with_id(
                    app,
                    format!("agent_cli_prompt_{}::{}", section.agent_id, item.id),
                    &item.display_name,
                    true,
                    item.is_selected,
                    None::<&str>,
                )
                .map_err(|e| e.to_string())?;
                submenu.append(&menu_item).map_err(|e| e.to_string())?;
            }
            Some(submenu)
        };
        agent_menu_sections.push((header, provider_submenu, prompt_submenu));
    }

    // Plugin extension tray menus (`aiToolbox.tray` and the runtime
    // `aiToolbox.tray.setItems` override). Rebuilt from the database on every
    // tray refresh; a broken plugin menu hides itself instead of failing the
    // host's own tray.
    let extension_tray_submenus = match
        crate::plugins::extension_tray::build_extension_tray_submenus(app, language)
    {
        Ok(submenus) => submenus,
        Err(error) => {
            log::warn!("Failed to build plugin tray menus: {error}");
            Vec::new()
        }
    };

    // Build flat menu - all menu items created in same scope to ensure valid lifetime
    let quit_item = MenuItem::with_id(app, TRAY_QUIT_MENU_ID, texts.quit, true, None::<&str>)
        .map_err(|e| e.to_string())?;
    let show_item = MenuItem::with_id(
        app,
        TRAY_SHOW_MENU_ID,
        texts.show_window,
        true,
        None::<&str>,
    )
    .map_err(|e| e.to_string())?;
    let lightweight_item = CheckMenuItem::with_id(
        app,
        TRAY_LIGHTWEIGHT_MENU_ID,
        texts.lightweight_mode,
        true,
        crate::lightweight::is_lightweight_mode(),
        None::<&str>,
    )
    .map_err(|e| e.to_string())?;
    let plugins_accounts_item = if is_tab_visible("plugins") {
        Some(
            MenuItem::with_id(
                app,
                TRAY_PLUGINS_ACCOUNTS_MENU_ID,
                texts.plugins_accounts,
                true,
                None::<&str>,
            )
            .map_err(|e| e.to_string())?,
        )
    } else {
        None
    };
    // OpenCode Model section (only if enabled)
    let opencode_model_header = if opencode_enabled {
        Some(
            MenuItem::with_id(
                app,
                "opencode_model_header",
                texts.opencode_header,
                false,
                None::<&str>,
            )
            .map_err(|e| e.to_string())?,
        )
    } else {
        None
    };

    let main_model_submenu = if opencode_enabled {
        Some(build_model_submenu(app, &main_model_data, "main", texts).await?)
    } else {
        None
    };

    let small_model_submenu = if opencode_enabled {
        Some(build_model_submenu(app, &small_model_data, "small", texts).await?)
    } else {
        None
    };

    // Persona submenu. Read after every await: menu handles are `!Send`, so
    // none may stay alive across one. A failed read hides the submenu instead
    // of failing the whole tray refresh.
    let persona_menu_data = if is_tab_visible("plugins") {
        app.try_state::<crate::plugins::PluginManagerState>()
            .and_then(|manager| {
                let settings =
                    crate::plugins::personas::get_persona_settings(manager.db()).ok()?;
                if !persona_submenu_visible(true, settings.show_in_tray, settings.enabled) {
                    return None;
                }
                let personas = crate::plugins::personas::list_personas(manager.db()).ok()?;
                Some((settings, personas))
            })
    } else {
        None
    };
    let persona_submenu = match persona_menu_data.as_ref() {
        Some((settings, personas)) => Some(build_persona_submenu(app, &texts, settings, personas)?),
        None => None,
    };

    // OpenClaw model submenu (built early, before non-Send types)
    let openclaw_has_items = openclaw_enabled && !openclaw_model_data.items.is_empty();
    let openclaw_submenu = if openclaw_has_items {
        Some(build_openclaw_model_submenu(
            app,
            &openclaw_model_data,
            texts,
        )?)
    } else {
        None
    };

    // OpenCode Plugin section (only if enabled)
    let opencode_plugin_header =
        if opencode_plugins_enabled && !opencode_plugin_data.items.is_empty() {
            Some(
                MenuItem::with_id(
                    app,
                    "opencode_plugin_header",
                    &opencode_plugin_data.title,
                    false,
                    None::<&str>,
                )
                .map_err(|e| e.to_string())?,
            )
        } else {
            None
        };

    // Build OpenCode Plugin items
    let mut opencode_plugin_items: Vec<Box<dyn tauri::menu::IsMenuItem<R>>> = Vec::new();
    if opencode_plugins_enabled && !opencode_plugin_data.items.is_empty() {
        for item in opencode_plugin_data.items {
            let item_id = format!("opencode_plugin_{}", item.id);
            let menu_item: Box<dyn tauri::menu::IsMenuItem<R>> = Box::new(
                CheckMenuItem::with_id(
                    app,
                    &item_id,
                    &item.display_name,
                    !item.is_disabled, // enabled: 如果 is_disabled=true，则 enabled=false
                    item.is_selected,  // checked: 是否已启用
                    None::<&str>,
                )
                .map_err(|e| e.to_string())?,
            );
            opencode_plugin_items.push(menu_item);
        }
    }

    let opencode_prompt_submenu = if opencode_enabled && !opencode_prompt_data.items.is_empty() {
        Some(build_prompt_submenu(app, &opencode_prompt_data, texts)?)
    } else {
        None
    };

    // Skills section (only if enabled)
    let skills_has_items = skills_enabled && !skills_data.items.is_empty();
    let skills_submenu = if skills_has_items {
        Some(build_skills_submenu(app, &skills_data, texts)?)
    } else {
        None
    };

    // MCP section (only if enabled)
    let mcp_has_items = mcp_enabled && !mcp_data.items.is_empty();
    let mcp_header = if mcp_has_items {
        Some(
            MenuItem::with_id(app, "mcp_header", &mcp_data.title, false, None::<&str>)
                .map_err(|e| e.to_string())?,
        )
    } else {
        None
    };

    // Build MCP submenus - each server gets a submenu with tools as CheckMenuItems
    let mut mcp_submenus: Vec<Box<dyn tauri::menu::IsMenuItem<R>>> = Vec::new();
    if mcp_has_items {
        for server in mcp_data.items {
            let mcp_submenu = build_mcp_submenu(app, &server, texts)?;
            let boxed: Box<dyn tauri::menu::IsMenuItem<R>> = Box::new(mcp_submenu);
            mcp_submenus.push(boxed);
        }
    }

    // Oh My OpenAgent section (only if enabled)
    let omo_header = if omo_enabled {
        Some(
            MenuItem::with_id(app, "omo_header", &omo_data.title, false, None::<&str>)
                .map_err(|e| e.to_string())?,
        )
    } else {
        None
    };

    // Build Oh My OpenAgent items
    let mut omo_items: Vec<Box<dyn tauri::menu::IsMenuItem<R>>> = Vec::new();
    if omo_enabled && omo_data.items.is_empty() {
        let empty_item: Box<dyn tauri::menu::IsMenuItem<R>> = Box::new(
            MenuItem::with_id(app, "omo_empty", texts.no_config, false, None::<&str>)
                .map_err(|e| e.to_string())?,
        );
        omo_items.push(empty_item);
    } else if omo_enabled {
        for item in omo_data.items {
            let item_id = format!("omo_config_{}", item.id);
            let menu_item: Box<dyn tauri::menu::IsMenuItem<R>> = Box::new(
                CheckMenuItem::with_id(
                    app,
                    &item_id,
                    &item.display_name,
                    !item.is_disabled, // enabled: 如果 is_disabled=true，则 enabled=false
                    item.is_selected,  // checked: 是否已应用
                    None::<&str>,
                )
                .map_err(|e| e.to_string())?,
            );
            omo_items.push(menu_item);
        }
    }

    // OmO Native section (only if enabled)：与 Pi 同形，只有「默认模型」+「全局提示词」
    // 两个子菜单（2026-10-07 用户要求撤掉方案切换组，标题也去掉 Native）。
    let omo_native_header = if omo_native_enabled {
        Some(
            MenuItem::with_id(
                app,
                "omo_native_header",
                texts.omo_native_header,
                false,
                None::<&str>,
            )
            .map_err(|e| e.to_string())?,
        )
    } else {
        None
    };

    // Oh My OpenCode Slim section (only if enabled)
    let omo_slim_header = if omo_slim_enabled {
        Some(
            MenuItem::with_id(
                app,
                "omo_slim_header",
                &omo_slim_data.title,
                false,
                None::<&str>,
            )
            .map_err(|e| e.to_string())?,
        )
    } else {
        None
    };

    // Build Oh My OpenCode Slim items
    let mut omo_slim_items: Vec<Box<dyn tauri::menu::IsMenuItem<R>>> = Vec::new();
    if omo_slim_enabled && omo_slim_data.items.is_empty() {
        let empty_item: Box<dyn tauri::menu::IsMenuItem<R>> = Box::new(
            MenuItem::with_id(app, "omo_slim_empty", texts.no_config, false, None::<&str>)
                .map_err(|e| e.to_string())?,
        );
        omo_slim_items.push(empty_item);
    } else if omo_slim_enabled {
        for item in omo_slim_data.items {
            let item_id = format!("omo_slim_config_{}", item.id);
            let menu_item: Box<dyn tauri::menu::IsMenuItem<R>> = Box::new(
                CheckMenuItem::with_id(
                    app,
                    &item_id,
                    &item.display_name,
                    !item.is_disabled, // enabled: 如果 is_disabled=true，则 enabled=false
                    item.is_selected,  // checked: 是否已应用
                    None::<&str>,
                )
                .map_err(|e| e.to_string())?,
            );
            omo_slim_items.push(menu_item);
        }
    }

    // Check if modules have items (must be done before consuming items in for loops)
    let claude_has_items = claude_enabled && !claude_data.items.is_empty();
    let codex_has_items = codex_enabled && !codex_data.items.is_empty();
    let grok_has_items = grok_enabled && !grok_data.items.is_empty();
    let grok_has_model_items = grok_enabled && !grok_model_data.items.is_empty();
    let kimi_has_items = kimi_enabled && !kimi_data.items.is_empty();
    let kimi_has_model_items = kimi_enabled && !kimi_model_data.items.is_empty();
    let kimi_has_prompt_items = kimi_enabled && !kimi_prompt_data.items.is_empty();
    let gemini_cli_has_items = gemini_cli_enabled && !gemini_cli_data.items.is_empty();
    let pi_has_items = pi_enabled && !pi_data.items.is_empty();
    let omp_has_items = omp_enabled && !omp_data.items.is_empty();
    let claude_has_prompt_items = claude_enabled && !claude_prompt_data.items.is_empty();
    let codex_has_prompt_items = codex_enabled && !codex_prompt_data.items.is_empty();
    let grok_has_prompt_items = grok_enabled && !grok_prompt_data.items.is_empty();
    let gemini_cli_has_prompt_items =
        gemini_cli_enabled && !gemini_cli_prompt_data.items.is_empty();
    let pi_has_prompt_items = pi_enabled && !pi_prompt_data.items.is_empty();
    let omp_has_prompt_items = omp_enabled && !omp_prompt_data.items.is_empty();
    let omo_native_has_model_items =
        omo_native_enabled && !omo_native_model_data.items.is_empty();
    let omo_native_has_prompt_items =
        omo_native_enabled && !omo_native_prompt_data.items.is_empty();

    // 默认模型 / 全局提示词两个子菜单，与 Pi 对齐（2026-10-07 用户指出此前缺失）。
    let omo_native_model_submenu = if omo_native_has_model_items {
        Some(build_omo_native_model_submenu(
            app,
            &omo_native_model_data,
            texts,
        )?)
    } else {
        None
    };
    let omo_native_prompt_submenu = if omo_native_has_prompt_items {
        Some(build_named_prompt_submenu(
            app,
            "omo_native",
            &omo_native_prompt_data,
            texts,
        )?)
    } else {
        None
    };
    let claude_desktop_has_items = claude_desktop_enabled && !claude_desktop_data.items.is_empty();
    let hermes_has_items = hermes_enabled && !hermes_data.items.is_empty();
    let hermes_has_prompt_items = hermes_enabled && !hermes_prompt_data.items.is_empty();
    let dsh_has_items = dsh_enabled && !dsh_data.items.is_empty();
    let dsh_has_prompt_items = dsh_enabled && !dsh_prompt_data.items.is_empty();
    let zcode_has_items = zcode_enabled && !zcode_data.items.is_empty();
    let zcode_has_prompt_items = zcode_enabled && !zcode_prompt_data.items.is_empty();
    let claude_has_section = claude_enabled && (claude_has_items || claude_has_prompt_items);
    let codex_has_section = codex_enabled && (codex_has_items || codex_has_prompt_items);
    let grok_has_section =
        grok_enabled && (grok_has_items || grok_has_model_items || grok_has_prompt_items);
    let kimi_has_section =
        kimi_enabled && (kimi_has_items || kimi_has_model_items || kimi_has_prompt_items);
    let gemini_cli_has_section =
        gemini_cli_enabled && (gemini_cli_has_items || gemini_cli_has_prompt_items);
    let pi_has_section = pi_enabled && (pi_has_items || pi_has_prompt_items);
    let omp_has_section = omp_enabled && (omp_has_items || omp_has_prompt_items);
    let claude_desktop_has_section = claude_desktop_enabled && claude_desktop_has_items;
    let hermes_has_section = hermes_enabled && (hermes_has_items || hermes_has_prompt_items);
    let dsh_has_section = dsh_enabled && (dsh_has_items || dsh_has_prompt_items);
    let zcode_has_section = zcode_enabled && (zcode_has_items || zcode_has_prompt_items);
    let claude_prompt_submenu = if claude_has_prompt_items {
        Some(build_named_prompt_submenu(
            app,
            "claude",
            &claude_prompt_data,
            texts,
        )?)
    } else {
        None
    };
    let codex_prompt_submenu = if codex_has_prompt_items {
        Some(build_named_prompt_submenu(
            app,
            "codex",
            &codex_prompt_data,
            texts,
        )?)
    } else {
        None
    };
    let grok_prompt_submenu = if grok_has_prompt_items {
        Some(build_named_prompt_submenu(
            app,
            "grok",
            &grok_prompt_data,
            texts,
        )?)
    } else {
        None
    };
    let grok_model_submenu = if grok_has_model_items {
        Some(build_grok_model_submenu(app, &grok_model_data, texts)?)
    } else {
        None
    };
    let kimi_model_submenu = if kimi_has_model_items {
        Some(build_kimi_model_submenu(app, &kimi_model_data, texts)?)
    } else {
        None
    };
    let zcode_prompt_submenu = if zcode_has_prompt_items {
        Some(build_named_prompt_submenu(
            app,
            "zcode",
            &zcode_prompt_data,
            texts,
        )?)
    } else {
        None
    };
    let kimi_prompt_submenu = if kimi_has_prompt_items {
        Some(build_named_prompt_submenu(
            app,
            "kimi",
            &kimi_prompt_data,
            texts,
        )?)
    } else {
        None
    };
    let gemini_cli_prompt_submenu = if gemini_cli_has_prompt_items {
        Some(build_named_prompt_submenu(
            app,
            "geminicli",
            &gemini_cli_prompt_data,
            texts,
        )?)
    } else {
        None
    };
    let pi_prompt_submenu = if pi_has_prompt_items {
        Some(build_named_prompt_submenu(
            app,
            "pi",
            &pi_prompt_data,
            texts,
        )?)
    } else {
        None
    };
    let omp_prompt_submenu = if omp_has_prompt_items {
        Some(build_named_prompt_submenu(
            app,
            "omp",
            &omp_prompt_data,
            texts,
        )?)
    } else {
        None
    };
    let hermes_prompt_submenu = if hermes_has_prompt_items {
        Some(build_named_prompt_submenu(
            app,
            "hermes",
            &hermes_prompt_data,
            texts,
        )?)
    } else {
        None
    };
    let dsh_prompt_submenu = if dsh_has_prompt_items {
        Some(build_named_prompt_submenu(
            app,
            "dsh",
            &dsh_prompt_data,
            texts,
        )?)
    } else {
        None
    };

    // Claude Code section (only if enabled and has items)
    let claude_header = if claude_has_section {
        Some(
            MenuItem::with_id(
                app,
                "claude_header",
                &claude_data.title,
                false,
                None::<&str>,
            )
            .map_err(|e| e.to_string())?,
        )
    } else {
        None
    };

    // Build Claude Code provider submenu (only if has items)
    let claude_provider_submenu = if claude_has_items {
        Some(build_named_provider_submenu(
            app,
            "claude",
            &claude_data,
            texts,
        )?)
    } else {
        None
    };

    let codex_header = if codex_has_section {
        Some(
            MenuItem::with_id(app, "codex_header", &codex_data.title, false, None::<&str>)
                .map_err(|e| e.to_string())?,
        )
    } else {
        None
    };

    // Build Codex provider submenu (only if has items)
    let codex_provider_submenu = if codex_has_items {
        Some(build_named_provider_submenu(
            app,
            "codex",
            &codex_data,
            texts,
        )?)
    } else {
        None
    };

    let grok_header = if grok_has_section {
        Some(
            MenuItem::with_id(app, "grok_header", &grok_data.title, false, None::<&str>)
                .map_err(|e| e.to_string())?,
        )
    } else {
        None
    };
    let grok_provider_submenu = if grok_has_items {
        Some(build_named_provider_submenu(
            app, "grok", &grok_data, texts,
        )?)
    } else {
        None
    };

    let kimi_header = if kimi_has_section {
        Some(
            MenuItem::with_id(app, "kimi_header", &kimi_data.title, false, None::<&str>)
                .map_err(|e| e.to_string())?,
        )
    } else {
        None
    };
    let kimi_provider_submenu = if kimi_has_items {
        Some(build_named_provider_submenu(
            app, "kimi", &kimi_data, texts,
        )?)
    } else {
        None
    };

    let gemini_cli_header = if gemini_cli_has_section {
        Some(
            MenuItem::with_id(
                app,
                "geminicli_header",
                &gemini_cli_data.title,
                false,
                None::<&str>,
            )
            .map_err(|e| e.to_string())?,
        )
    } else {
        None
    };

    let gemini_cli_provider_submenu = if gemini_cli_has_items {
        Some(build_named_provider_submenu(
            app,
            "geminicli",
            &gemini_cli_data,
            texts,
        )?)
    } else {
        None
    };

    let pi_header = if pi_has_section {
        Some(
            MenuItem::with_id(app, "pi_header", texts.pi_header, false, None::<&str>)
                .map_err(|e| e.to_string())?,
        )
    } else {
        None
    };

    let pi_model_submenu = if pi_has_items {
        Some(build_pi_model_submenu(app, &pi_data, texts)?)
    } else {
        None
    };

    let omp_header = if omp_has_section {
        Some(
            MenuItem::with_id(app, "omp_header", texts.omp_header, false, None::<&str>)
                .map_err(|e| e.to_string())?,
        )
    } else {
        None
    };

    let omp_model_submenu = if omp_has_items {
        Some(build_omp_model_submenu(app, &omp_data, texts)?)
    } else {
        None
    };

    // Claude Desktop section (only if enabled and has items)
    let claude_desktop_header = if claude_desktop_has_section {
        Some(
            MenuItem::with_id(
                app,
                "claude_desktop_header",
                &claude_desktop_data.title,
                false,
                None::<&str>,
            )
            .map_err(|e| e.to_string())?,
        )
    } else {
        None
    };

    // Build Claude Desktop provider submenu (only if has items)
    let claude_desktop_provider_submenu = if claude_desktop_has_items {
        Some(build_named_provider_submenu(
            app,
            "claude_desktop",
            &claude_desktop_data,
            texts,
        )?)
    } else {
        None
    };

    // Hermes section (only if enabled and has items)
    let hermes_header = if hermes_has_section {
        Some(
            MenuItem::with_id(
                app,
                "hermes_header",
                texts.hermes_header,
                false,
                None::<&str>,
            )
            .map_err(|e| e.to_string())?,
        )
    } else {
        None
    };

    let hermes_model_submenu = if hermes_has_items {
        Some(build_hermes_model_submenu(app, &hermes_data, texts)?)
    } else {
        None
    };

    // dsh section (only if enabled and has items)
    let dsh_header = if dsh_has_section {
        Some(
            MenuItem::with_id(app, "dsh_header", texts.dsh_header, false, None::<&str>)
                .map_err(|e| e.to_string())?,
        )
    } else {
        None
    };

    let dsh_model_submenu = if dsh_has_items {
        Some(build_dsh_model_submenu(app, &dsh_data, texts)?)
    } else {
        None
    };

    // ZCode section (only if enabled and has items)
    let zcode_header = if zcode_has_section {
        Some(
            MenuItem::with_id(app, "zcode_header", texts.zcode_header, false, None::<&str>)
                .map_err(|e| e.to_string())?,
        )
    } else {
        None
    };

    let zcode_provider_submenu = if zcode_has_items {
        Some(build_named_provider_submenu(
            app,
            "zcode",
            &zcode_data,
            texts,
        )?)
    } else {
        None
    };

    // OpenClaw section (only if enabled and has items)
    let openclaw_header = if openclaw_has_items {
        Some(
            MenuItem::with_id(
                app,
                "openclaw_header",
                texts.openclaw_header,
                false,
                None::<&str>,
            )
            .map_err(|e| e.to_string())?,
        )
    } else {
        None
    };

    let menu = Menu::new(app).map_err(|e| e.to_string())?;
    let append_separator = |menu: &Menu<R>| -> Result<(), String> {
        let separator = PredefinedMenuItem::separator(app).map_err(|e| e.to_string())?;
        menu.append(&separator).map_err(|e| e.to_string())
    };

    menu.append(&show_item).map_err(|e| e.to_string())?;
    append_separator(&menu)?;

    // Usage of the statistics page's selected range, directly below the
    // "open main window" entry so it is the first number the user sees.
    if let Some(usage_item) = usage_item {
        menu.append(&usage_item).map_err(|e| e.to_string())?;
        append_separator(&menu)?;
    }

    // Navigation shortcut for the plugins workspace: only present while the
    // Plugins tab is enabled.
    if let Some(ref plugins_accounts_item) = plugins_accounts_item {
        menu.append(plugins_accounts_item).map_err(|e| e.to_string())?;
        if let Some(ref persona_submenu) = persona_submenu {
            menu.append(persona_submenu).map_err(|e| e.to_string())?;
        }
        append_separator(&menu)?;
    }

    // Add Skills section if enabled
    if append_skills_submenu(&menu, skills_submenu.as_ref())? {
        append_separator(&menu)?;
    }

    // Add OpenCode section if enabled
    if opencode_enabled {
        if let Some(ref header) = opencode_model_header {
            menu.append(header).map_err(|e| e.to_string())?;
        }
        if let Some(ref submenu) = main_model_submenu {
            menu.append(submenu).map_err(|e| e.to_string())?;
        }
        if let Some(ref submenu) = small_model_submenu {
            menu.append(submenu).map_err(|e| e.to_string())?;
        }
        if let Some(ref submenu) = opencode_prompt_submenu {
            menu.append(submenu).map_err(|e| e.to_string())?;
        }
        append_separator(&menu)?;
    }
    // Add OpenCode Plugin section if enabled
    if opencode_plugin_header.is_some() {
        if let Some(ref header) = opencode_plugin_header {
            menu.append(header).map_err(|e| e.to_string())?;
        }
        for item in &opencode_plugin_items {
            menu.append(item.as_ref()).map_err(|e| e.to_string())?;
        }
        append_separator(&menu)?;
    }
    // Add MCP section if enabled
    if mcp_has_items {
        if let Some(ref header) = mcp_header {
            menu.append(header).map_err(|e| e.to_string())?;
        }
        for item in &mcp_submenus {
            menu.append(item.as_ref()).map_err(|e| e.to_string())?;
        }
        append_separator(&menu)?;
    }
    // Add Oh My OpenAgent section if enabled
    if omo_enabled {
        if let Some(ref header) = omo_header {
            menu.append(header).map_err(|e| e.to_string())?;
        }
        for item in &omo_items {
            menu.append(item.as_ref()).map_err(|e| e.to_string())?;
        }
        append_separator(&menu)?;
    }
    // Add Oh My OpenCode Slim section if enabled
    if omo_slim_enabled {
        if let Some(ref header) = omo_slim_header {
            menu.append(header).map_err(|e| e.to_string())?;
        }
        for item in &omo_slim_items {
            menu.append(item.as_ref()).map_err(|e| e.to_string())?;
        }
        append_separator(&menu)?;
    }
    // Add Claude Code section if enabled
    if claude_has_section {
        if let Some(ref header) = claude_header {
            menu.append(header).map_err(|e| e.to_string())?;
        }
        // 全局提示词排在该区块的主选择项之后（供应商是本区块的主项）。
        if let Some(ref submenu) = claude_provider_submenu {
            menu.append(submenu).map_err(|e| e.to_string())?;
        }
        if let Some(ref submenu) = claude_prompt_submenu {
            menu.append(submenu).map_err(|e| e.to_string())?;
        }
        append_separator(&menu)?;
    }
    // Add Codex section if enabled
    if codex_has_section {
        if let Some(ref header) = codex_header {
            menu.append(header).map_err(|e| e.to_string())?;
        }
        // 全局提示词排在主选择项之后。
        if let Some(ref submenu) = codex_provider_submenu {
            menu.append(submenu).map_err(|e| e.to_string())?;
        }
        if let Some(ref submenu) = codex_prompt_submenu {
            menu.append(submenu).map_err(|e| e.to_string())?;
        }
        append_separator(&menu)?;
    }
    if grok_has_section {
        if let Some(ref header) = grok_header {
            menu.append(header).map_err(|e| e.to_string())?;
        }
        // 全局提示词排在主选择项（模型、供应商）之后。
        if let Some(ref submenu) = grok_model_submenu {
            menu.append(submenu).map_err(|e| e.to_string())?;
        }
        if let Some(ref submenu) = grok_provider_submenu {
            menu.append(submenu).map_err(|e| e.to_string())?;
        }
        if let Some(ref submenu) = grok_prompt_submenu {
            menu.append(submenu).map_err(|e| e.to_string())?;
        }
        append_separator(&menu)?;
    }
    // Add Gemini CLI section if enabled
    if gemini_cli_has_section {
        if let Some(ref header) = gemini_cli_header {
            menu.append(header).map_err(|e| e.to_string())?;
        }
        // 全局提示词排在主选择项之后。
        if let Some(ref submenu) = gemini_cli_provider_submenu {
            menu.append(submenu).map_err(|e| e.to_string())?;
        }
        if let Some(ref submenu) = gemini_cli_prompt_submenu {
            menu.append(submenu).map_err(|e| e.to_string())?;
        }
        append_separator(&menu)?;
    }
    // Add Kimi section if enabled
    if kimi_has_section {
        if let Some(ref header) = kimi_header {
            menu.append(header).map_err(|e| e.to_string())?;
        }
        // 全局提示词排在主选择项（模型、供应商）之后。
        if let Some(ref submenu) = kimi_model_submenu {
            menu.append(submenu).map_err(|e| e.to_string())?;
        }
        if let Some(ref submenu) = kimi_provider_submenu {
            menu.append(submenu).map_err(|e| e.to_string())?;
        }
        if let Some(ref submenu) = kimi_prompt_submenu {
            menu.append(submenu).map_err(|e| e.to_string())?;
        }
        append_separator(&menu)?;
    }
    // Add Pi section if enabled
    if pi_has_section {
        if let Some(ref header) = pi_header {
            menu.append(header).map_err(|e| e.to_string())?;
        }
        if let Some(ref submenu) = pi_model_submenu {
            menu.append(submenu).map_err(|e| e.to_string())?;
        }
        if let Some(ref submenu) = pi_prompt_submenu {
            menu.append(submenu).map_err(|e| e.to_string())?;
        }
        append_separator(&menu)?;
    }
    // Add Oh My Pi section if enabled
    if omp_has_section {
        if let Some(ref header) = omp_header {
            menu.append(header).map_err(|e| e.to_string())?;
        }
        if let Some(ref submenu) = omp_model_submenu {
            menu.append(submenu).map_err(|e| e.to_string())?;
        }
        if let Some(ref submenu) = omp_prompt_submenu {
            menu.append(submenu).map_err(|e| e.to_string())?;
        }
        append_separator(&menu)?;
    }
    // Add OmO Native section if enabled
    if omo_native_enabled {
        if let Some(ref header) = omo_native_header {
            menu.append(header).map_err(|e| e.to_string())?;
        }
        if let Some(ref submenu) = omo_native_model_submenu {
            menu.append(submenu).map_err(|e| e.to_string())?;
        }
        if let Some(ref submenu) = omo_native_prompt_submenu {
            menu.append(submenu).map_err(|e| e.to_string())?;
        }
        append_separator(&menu)?;
    }
    // Add Claude Desktop section if enabled
    if claude_desktop_has_section {
        if let Some(ref header) = claude_desktop_header {
            menu.append(header).map_err(|e| e.to_string())?;
        }
        if let Some(ref submenu) = claude_desktop_provider_submenu {
            menu.append(submenu).map_err(|e| e.to_string())?;
        }
        append_separator(&menu)?;
    }
    // Add Hermes section if enabled
    if hermes_has_section {
        if let Some(ref header) = hermes_header {
            menu.append(header).map_err(|e| e.to_string())?;
        }
        if let Some(ref submenu) = hermes_model_submenu {
            menu.append(submenu).map_err(|e| e.to_string())?;
        }
        if let Some(ref submenu) = hermes_prompt_submenu {
            menu.append(submenu).map_err(|e| e.to_string())?;
        }
        append_separator(&menu)?;
    }
    // Add dsh section if enabled
    if dsh_has_section {
        if let Some(ref header) = dsh_header {
            menu.append(header).map_err(|e| e.to_string())?;
        }
        if let Some(ref submenu) = dsh_model_submenu {
            menu.append(submenu).map_err(|e| e.to_string())?;
        }
        if let Some(ref submenu) = dsh_prompt_submenu {
            menu.append(submenu).map_err(|e| e.to_string())?;
        }
        append_separator(&menu)?;
    }
    // Add ZCode section if enabled
    if zcode_has_section {
        if let Some(ref header) = zcode_header {
            menu.append(header).map_err(|e| e.to_string())?;
        }
        if let Some(ref submenu) = zcode_provider_submenu {
            menu.append(submenu).map_err(|e| e.to_string())?;
        }
        if let Some(ref submenu) = zcode_prompt_submenu {
            menu.append(submenu).map_err(|e| e.to_string())?;
        }
        append_separator(&menu)?;
    }
    // Add OpenClaw section if enabled
    if openclaw_has_items {
        if let Some(ref header) = openclaw_header {
            menu.append(header).map_err(|e| e.to_string())?;
        }
        if let Some(ref submenu) = openclaw_submenu {
            menu.append(submenu).map_err(|e| e.to_string())?;
        }
        append_separator(&menu)?;
    }
    // Add plugin CLI agent sections (provider → prompt, per SOP).
    for (header, provider_submenu, prompt_submenu) in &agent_menu_sections {
        menu.append(header).map_err(|e| e.to_string())?;
        if let Some(submenu) = provider_submenu {
            menu.append(submenu).map_err(|e| e.to_string())?;
        }
        if let Some(submenu) = prompt_submenu {
            menu.append(submenu).map_err(|e| e.to_string())?;
        }
        append_separator(&menu)?;
    }
    // Plugin extension tray menus come last in the plugin block, separated
    // from the host's own sections.
    if !extension_tray_submenus.is_empty() {
        for submenu in &extension_tray_submenus {
            menu.append(submenu).map_err(|e| e.to_string())?;
        }
        append_separator(&menu)?;
    }
    // Lightweight mode and quit form the bottom group (cc-switch style),
    // with a separator between the toggle and the exit action.
    menu.append(&lightweight_item).map_err(|e| e.to_string())?;
    append_separator(&menu)?;
    menu.append(&quit_item).map_err(|e| e.to_string())?;

    // Update tray menu
    let tray = app.state::<tauri::tray::TrayIcon>();
    tray.set_menu(Some(menu)).map_err(|e| e.to_string())?;

    // Remember what the periodic refresh last wrote so it can skip no-op
    // rebuilds. Recorded after `set_menu` succeeds: on failure the next tick
    // must still see a difference and retry.
    if let Ok(mut last) = LAST_USAGE_TEXT.lock() {
        *last = usage_snapshot
            .as_ref()
            .map(|snapshot| snapshot.menu_text.clone());
    }

    // A failed usage read leaves the title untouched instead of clearing it.
    if let Some(snapshot) = usage_snapshot.as_ref() {
        apply_status_bar_title(app, snapshot.status_bar_title.as_deref());
    }

    Ok(())
}

/// Where the usage block is rendered: the menu line, and — when the gateway
/// setting is on — the macOS menu bar / Linux AppIndicator title.
struct TrayUsageSnapshot {
    menu_text: String,
    status_bar_title: Option<String>,
}

/// Read the "current usage" block: the statistics page's selected range, all
/// CLIs combined. The menu line is `{title}  {tokens} ({cost})`; the status bar
/// title carries the token count alone.
///
/// Returns `None` when the range or the summary cannot be read — a failed read
/// must not render as "0M", which would read as a real zero-usage day, nor
/// clear an existing status bar title.
async fn load_tray_usage<R: Runtime>(
    app: &AppHandle<R>,
    language: &str,
) -> Option<TrayUsageSnapshot> {
    let sqlite_state = (*app.state::<crate::SqliteDbState>()).clone();
    let texts = crate::tray_usage::usage_texts(language);
    let loaded = tauri::async_runtime::spawn_blocking(move || {
        let settings = crate::settings::store::load_settings_from_sqlite_state(&sqlite_state)?;
        let gateway_settings =
            crate::coding::proxy_gateway::settings::load_settings_from_sqlite_state(&sqlite_state)?;
        let (start_date, end_date) = crate::coding::proxy_gateway::usage_range::resolve_usage_range(
            &settings.gateway_usage_range,
            chrono::Utc::now().timestamp_millis(),
        );
        let summary = crate::coding::proxy_gateway::usage_stats::usage_summary(
            &sqlite_state,
            Some(start_date),
            Some(end_date),
            None,
            gateway_settings.session_usage_enabled,
        )?;
        Ok::<_, String>((
            settings.gateway_usage_range,
            summary,
            start_date,
            end_date,
            gateway_settings.show_usage_in_status_bar,
        ))
    })
    .await;
    let (selection, summary, start_date, end_date, show_in_status_bar) = match loaded {
        Ok(Ok(value)) => value,
        Ok(Err(error)) => {
            log::warn!("Failed to load tray usage summary: {error}");
            return None;
        }
        Err(error) => {
            log::warn!("Failed to build tray usage item: {error}");
            return None;
        }
    };
    Some(TrayUsageSnapshot {
        menu_text: crate::tray_usage::format_usage_menu_text(
            texts,
            &selection,
            summary.total_tokens,
            &summary.total_cost_usd,
            start_date,
            end_date,
        ),
        status_bar_title: show_in_status_bar.then(|| {
            crate::tray_usage::format_status_bar_title(
                summary.total_tokens,
                // macOS' status item text needs a gap from the template icon;
                // the Linux AppIndicator label already has one.
                cfg!(target_os = "macos"),
            )
        }),
    })
}

/// Whether `next` differs from the title last applied to the status bar.
///
/// The outer `Option` records whether an apply has happened at all, so the
/// first refresh writes even when the setting is off; the inner `Option` is
/// the title itself. Turning the setting off (`Some(_)` → `None`) must also
/// count as a change, or the old title would stay on screen forever.
#[cfg_attr(
    not(any(target_os = "macos", target_os = "linux")),
    allow(dead_code)
)]
fn status_bar_title_needs_update(
    last: &Option<Option<String>>,
    next: Option<&str>,
) -> bool {
    match last {
        None => true,
        Some(current) => current.as_deref() != next,
    }
}

/// Apply the status bar title, skipping redundant writes.
///
/// Windows has no status bar title slot and never calls `TrayIcon::set_title`.
/// Linux support depends on the desktop environment rendering AppIndicator
/// labels, but the call itself is harmless when it does not.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn apply_status_bar_title<R: Runtime>(app: &AppHandle<R>, title: Option<&str>) {
    let needs_update = LAST_STATUS_BAR_TITLE
        .lock()
        .map(|last| status_bar_title_needs_update(&last, title))
        .unwrap_or(true);
    if !needs_update {
        return;
    }

    let Some(tray) = app.try_state::<tauri::tray::TrayIcon>() else {
        return;
    };
    match tray.set_title(title) {
        Ok(()) => {
            // `set_title` is what updates tray-icon's cached title and the
            // TrayTarget hit-area width, so the attributed override has to run
            // after it. Clearing (`title == None`) needs no styling.
            #[cfg(target_os = "macos")]
            {
                if let Some(text) = title {
                    style_macos_status_bar_title(&tray, text);
                }
            }
            if let Ok(mut last) = LAST_STATUS_BAR_TITLE.lock() {
                *last = Some(title.map(str::to_string));
            }
        }
        // Leave the cache untouched so the next refresh retries.
        Err(error) => log::warn!("Failed to set the status bar usage title: {error}"),
    }
}

#[cfg(target_os = "macos")]
fn style_macos_status_bar_title(tray: &tauri::tray::TrayIcon, title: &str) {
    use objc2::runtime::AnyObject;
    use objc2::{AnyThread, MainThreadMarker};
    use objc2_app_kit::{NSBaselineOffsetAttributeName, NSFont, NSFontAttributeName};
    use objc2_foundation::{
        NSAttributedString, NSAttributedStringKey, NSDictionary, NSNumber, NSString,
    };

    // Negative baseline offset nudges all-caps/numeric text (e.g. `1.5M`) down
    // by 1pt so its visual center aligns with the template icon in the menu bar.
    const BASELINE_OFFSET_PT: f64 = -1.0;

    let title = title.to_string();
    if let Err(error) = tray.with_inner_tray_icon(move |inner| {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let Some(status_item) = inner.ns_status_item() else {
            return;
        };
        let Some(button) = status_item.button(mtm) else {
            return;
        };
        let font = button
            .font()
            .unwrap_or_else(|| NSFont::menuBarFontOfSize(0.0));
        let offset = NSNumber::numberWithDouble(BASELINE_OFFSET_PT);
        let keys: [&NSAttributedStringKey; 2] =
            unsafe { [NSFontAttributeName, NSBaselineOffsetAttributeName] };
        let values: [&AnyObject; 2] = [font.as_ref(), offset.as_ref()];
        let attributes = NSDictionary::from_slices(&keys, &values);
        let text = NSString::from_str(&title);
        // SAFETY: `keys` are standard AppKit attribute keys paired with their
        // documented value types (`NSFont` and `NSNumber`).
        let attributed = unsafe {
            NSAttributedString::initWithString_attributes(
                NSAttributedString::alloc(),
                &text,
                Some(&attributes),
            )
        };
        button.setAttributedTitle(&attributed);
    }) {
        log::warn!("Failed to style the macOS status bar usage title: {error}");
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn apply_status_bar_title<R: Runtime>(_app: &AppHandle<R>, _title: Option<&str>) {}

/// Build a model selection submenu from tray data
async fn build_model_submenu<R: Runtime>(
    app: &AppHandle<R>,
    data: &opencode_tray::TrayModelData,
    model_type: &str, // "main" or "small"
    texts: TrayTexts,
) -> Result<Submenu<R>, String> {
    // Build title with current selection in parentheses
    let title = if data.current_display.is_empty() {
        data.title.clone()
    } else {
        format!("{} ({})", data.title, data.current_display)
    };
    let submenu_id = format!("{}_submenu", data.title);
    let submenu = Submenu::with_id(app, &submenu_id, &title, true).map_err(|e| e.to_string())?;

    if data.items.is_empty() {
        let empty_item = MenuItem::with_id(
            app,
            &format!("{}_empty", data.title),
            texts.no_model,
            false,
            None::<&str>,
        )
        .map_err(|e| e.to_string())?;
        submenu.append(&empty_item).map_err(|e| e.to_string())?;
    } else {
        // Group by provider so the tray menu is easier to scan.
        // - Parent submenu: 主模型/小模型
        // - 2nd level: provider name
        // - Leaf items: only model name (no "Provider / " prefix)
        let mut provider_map: std::collections::HashMap<
            String,                                       // provider_id
            (String, Vec<&opencode_tray::TrayModelItem>), // (provider_label, items)
        > = std::collections::HashMap::new();

        for item in &data.items {
            let provider_id = item.id.split('/').next().unwrap_or(&item.id).to_string();
            let provider_label = item
                .display_name
                .split(" / ")
                .next()
                .unwrap_or(&provider_id)
                .to_string();

            let entry = provider_map
                .entry(provider_id)
                .or_insert_with(|| (provider_label, Vec::new()));
            entry.1.push(item);
        }

        let mut providers: Vec<(String, String, Vec<&opencode_tray::TrayModelItem>)> = provider_map
            .into_iter()
            .map(|(provider_id, (provider_label, items))| (provider_id, provider_label, items))
            .collect();

        // Sort providers by display label for a stable, user-friendly order.
        providers.sort_by(|a, b| a.1.cmp(&b.1));

        for (provider_id, provider_label, mut items) in providers {
            // Sort models by their model label.
            items.sort_by(|a, b| {
                let a_model = a
                    .display_name
                    .split(" / ")
                    .nth(1)
                    .unwrap_or(&a.display_name);
                let b_model = b
                    .display_name
                    .split(" / ")
                    .nth(1)
                    .unwrap_or(&b.display_name);
                a_model.cmp(b_model)
            });

            let safe_provider_id: String = provider_id
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                        c
                    } else {
                        '_'
                    }
                })
                .collect();

            let provider_submenu_id = format!(
                "opencode_{}_provider_{}_submenu",
                model_type, safe_provider_id
            );

            let provider_submenu =
                Submenu::with_id(app, &provider_submenu_id, &provider_label, true)
                    .map_err(|e| e.to_string())?;

            for item in &items {
                let item_id = format!("opencode_model_{}_{}", model_type, item.id);
                let model_label = item
                    .display_name
                    .split(" / ")
                    .nth(1)
                    .unwrap_or(&item.display_name);

                let menu_item = CheckMenuItem::with_id(
                    app,
                    &item_id,
                    model_label,
                    true,
                    item.is_selected,
                    None::<&str>,
                )
                .map_err(|e| e.to_string())?;

                provider_submenu
                    .append(&menu_item)
                    .map_err(|e| e.to_string())?;
            }

            submenu
                .append(&provider_submenu)
                .map_err(|e| e.to_string())?;
        }
    }

    Ok(submenu)
}

fn build_pi_model_submenu<R: Runtime>(
    app: &AppHandle<R>,
    data: &pi_tray::TrayModelData,
    texts: TrayTexts,
) -> Result<Submenu<R>, String> {
    let title = if data.current_display.is_empty() {
        data.title.clone()
    } else {
        format!("{} ({})", data.title, data.current_display)
    };
    let submenu =
        Submenu::with_id(app, "pi_model_submenu", &title, true).map_err(|e| e.to_string())?;

    if data.items.is_empty() {
        let empty_item =
            MenuItem::with_id(app, "pi_model_empty", texts.no_model, false, None::<&str>)
                .map_err(|e| e.to_string())?;
        submenu.append(&empty_item).map_err(|e| e.to_string())?;
        return Ok(submenu);
    }

    let mut provider_map: std::collections::HashMap<
        String,
        (String, Vec<&pi_tray::TrayModelItem>),
    > = std::collections::HashMap::new();

    for item in &data.items {
        let provider_id = item.id.split('/').next().unwrap_or(&item.id).to_string();
        let provider_label = item
            .display_name
            .split(" / ")
            .next()
            .unwrap_or(&provider_id)
            .to_string();
        let entry = provider_map
            .entry(provider_id)
            .or_insert_with(|| (provider_label, Vec::new()));
        entry.1.push(item);
    }

    let mut providers: Vec<(String, String, Vec<&pi_tray::TrayModelItem>)> = provider_map
        .into_iter()
        .map(|(provider_id, (provider_label, items))| (provider_id, provider_label, items))
        .collect();
    providers.sort_by(|a, b| a.1.cmp(&b.1));

    for (provider_id, provider_label, mut items) in providers {
        items.sort_by(|a, b| {
            let a_model = a
                .display_name
                .split(" / ")
                .nth(1)
                .unwrap_or(&a.display_name);
            let b_model = b
                .display_name
                .split(" / ")
                .nth(1)
                .unwrap_or(&b.display_name);
            a_model.cmp(b_model)
        });

        let safe_provider_id: String = provider_id
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect();

        let provider_submenu = Submenu::with_id(
            app,
            format!("pi_provider_{}_submenu", safe_provider_id),
            &provider_label,
            true,
        )
        .map_err(|e| e.to_string())?;

        for item in &items {
            let item_id = format!("pi_model_{}", item.id);
            let model_label = item
                .display_name
                .split(" / ")
                .nth(1)
                .unwrap_or(&item.display_name);
            let menu_item = CheckMenuItem::with_id(
                app,
                &item_id,
                model_label,
                !item.is_disabled,
                item.is_selected,
                None::<&str>,
            )
            .map_err(|e| e.to_string())?;
            provider_submenu
                .append(&menu_item)
                .map_err(|e| e.to_string())?;
        }

        submenu
            .append(&provider_submenu)
            .map_err(|e| e.to_string())?;
    }

    Ok(submenu)
}

fn build_omo_native_model_submenu<R: Runtime>(
    app: &AppHandle<R>,
    data: &omo_native_tray::TrayModelData,
    texts: TrayTexts,
) -> Result<Submenu<R>, String> {
    let title = if data.current_display.is_empty() {
        data.title.clone()
    } else {
        format!("{} ({})", data.title, data.current_display)
    };
    let submenu = Submenu::with_id(app, "omo_native_model_submenu", &title, true)
        .map_err(|e| e.to_string())?;

    if data.items.is_empty() {
        let empty_item = MenuItem::with_id(
            app,
            "omo_native_model_empty",
            texts.no_model,
            false,
            None::<&str>,
        )
        .map_err(|e| e.to_string())?;
        submenu.append(&empty_item).map_err(|e| e.to_string())?;
        return Ok(submenu);
    }

    // 与 Pi 一致：按 `<provider>/<model>` 的斜杠前半段分组，一个渠道一个二级子菜单。
    let mut provider_map: std::collections::HashMap<
        String,
        (String, Vec<&omo_native_tray::TrayModelItem>),
    > = std::collections::HashMap::new();

    for item in &data.items {
        let provider_id = item.id.split('/').next().unwrap_or(&item.id).to_string();
        let provider_label = item
            .display_name
            .split(" / ")
            .next()
            .unwrap_or(&provider_id)
            .to_string();
        let entry = provider_map
            .entry(provider_id)
            .or_insert_with(|| (provider_label, Vec::new()));
        entry.1.push(item);
    }

    let mut providers: Vec<(String, String, Vec<&omo_native_tray::TrayModelItem>)> = provider_map
        .into_iter()
        .map(|(provider_id, (provider_label, items))| (provider_id, provider_label, items))
        .collect();
    providers.sort_by(|a, b| a.1.cmp(&b.1));

    for (provider_id, provider_label, mut items) in providers {
        items.sort_by(|a, b| {
            let a_model = a
                .display_name
                .split(" / ")
                .nth(1)
                .unwrap_or(&a.display_name);
            let b_model = b
                .display_name
                .split(" / ")
                .nth(1)
                .unwrap_or(&b.display_name);
            a_model.cmp(b_model)
        });

        // 菜单 ID 里不能带斜杠等字符，渠道名里的非 ASCII 字母数字一律折成下划线。
        let safe_provider_id: String = provider_id
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect();

        let provider_submenu = Submenu::with_id(
            app,
            format!("omo_native_provider_{}_submenu", safe_provider_id),
            &provider_label,
            true,
        )
        .map_err(|e| e.to_string())?;

        for item in &items {
            let item_id = format!("omo_native_model_{}", item.id);
            let model_label = item
                .display_name
                .split(" / ")
                .nth(1)
                .unwrap_or(&item.display_name);
            let menu_item = CheckMenuItem::with_id(
                app,
                &item_id,
                model_label,
                true,
                item.is_selected,
                None::<&str>,
            )
            .map_err(|e| e.to_string())?;
            provider_submenu
                .append(&menu_item)
                .map_err(|e| e.to_string())?;
        }

        submenu
            .append(&provider_submenu)
            .map_err(|e| e.to_string())?;
    }

    Ok(submenu)
}

fn build_omp_model_submenu<R: Runtime>(
    app: &AppHandle<R>,
    data: &omp_tray::TrayModelData,
    texts: TrayTexts,
) -> Result<Submenu<R>, String> {
    let title = if data.current_display.is_empty() {
        data.title.clone()
    } else {
        format!("{} ({})", data.title, data.current_display)
    };
    let submenu =
        Submenu::with_id(app, "omp_model_submenu", &title, true).map_err(|e| e.to_string())?;

    if data.items.is_empty() {
        let empty_item =
            MenuItem::with_id(app, "omp_model_empty", texts.no_model, false, None::<&str>)
                .map_err(|e| e.to_string())?;
        submenu.append(&empty_item).map_err(|e| e.to_string())?;
        return Ok(submenu);
    }

    let mut provider_map: std::collections::HashMap<
        String,
        (String, Vec<&omp_tray::TrayModelItem>),
    > = std::collections::HashMap::new();

    for item in &data.items {
        let provider_id = item.id.split('/').next().unwrap_or(&item.id).to_string();
        let provider_label = item
            .display_name
            .split(" / ")
            .next()
            .unwrap_or(&provider_id)
            .to_string();
        let entry = provider_map
            .entry(provider_id)
            .or_insert_with(|| (provider_label, Vec::new()));
        entry.1.push(item);
    }

    let mut providers: Vec<(String, String, Vec<&omp_tray::TrayModelItem>)> = provider_map
        .into_iter()
        .map(|(provider_id, (provider_label, items))| (provider_id, provider_label, items))
        .collect();
    providers.sort_by(|a, b| a.1.cmp(&b.1));

    for (provider_id, provider_label, mut items) in providers {
        items.sort_by(|a, b| {
            let a_model = a
                .display_name
                .split(" / ")
                .nth(1)
                .unwrap_or(&a.display_name);
            let b_model = b
                .display_name
                .split(" / ")
                .nth(1)
                .unwrap_or(&b.display_name);
            a_model.cmp(b_model)
        });

        let safe_provider_id: String = provider_id
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect();

        let provider_submenu = Submenu::with_id(
            app,
            format!("omp_provider_{}_submenu", safe_provider_id),
            &provider_label,
            true,
        )
        .map_err(|e| e.to_string())?;

        for item in &items {
            let item_id = format!("omp_model_{}", item.id);
            let model_label = item
                .display_name
                .split(" / ")
                .nth(1)
                .unwrap_or(&item.display_name);
            let menu_item = CheckMenuItem::with_id(
                app,
                &item_id,
                model_label,
                !item.is_disabled,
                item.is_selected,
                None::<&str>,
            )
            .map_err(|e| e.to_string())?;
            provider_submenu
                .append(&menu_item)
                .map_err(|e| e.to_string())?;
        }

        submenu
            .append(&provider_submenu)
            .map_err(|e| e.to_string())?;
    }

    Ok(submenu)
}

fn build_hermes_model_submenu<R: Runtime>(
    app: &AppHandle<R>,
    data: &hermes_tray::TrayModelData,
    texts: TrayTexts,
) -> Result<Submenu<R>, String> {
    let title = if data.current_display.is_empty() {
        data.title.clone()
    } else {
        format!("{} ({})", data.title, data.current_display)
    };
    let submenu =
        Submenu::with_id(app, "hermes_model_submenu", &title, true).map_err(|e| e.to_string())?;

    if data.items.is_empty() {
        let empty_item = MenuItem::with_id(
            app,
            "hermes_model_empty",
            texts.no_model,
            false,
            None::<&str>,
        )
        .map_err(|e| e.to_string())?;
        submenu.append(&empty_item).map_err(|e| e.to_string())?;
        return Ok(submenu);
    }

    let mut provider_map: std::collections::HashMap<
        String,
        (String, Vec<&hermes_tray::TrayModelItem>),
    > = std::collections::HashMap::new();

    for item in &data.items {
        let provider_id = item.id.split('/').next().unwrap_or(&item.id).to_string();
        let provider_label = item
            .display_name
            .split(" / ")
            .next()
            .unwrap_or(&provider_id)
            .to_string();
        let entry = provider_map
            .entry(provider_id)
            .or_insert_with(|| (provider_label, Vec::new()));
        entry.1.push(item);
    }

    let mut providers: Vec<(String, String, Vec<&hermes_tray::TrayModelItem>)> = provider_map
        .into_iter()
        .map(|(provider_id, (provider_label, items))| (provider_id, provider_label, items))
        .collect();
    providers.sort_by(|a, b| a.1.cmp(&b.1));

    for (provider_id, provider_label, mut items) in providers {
        items.sort_by(|a, b| {
            let a_model = a
                .display_name
                .split(" / ")
                .nth(1)
                .unwrap_or(&a.display_name);
            let b_model = b
                .display_name
                .split(" / ")
                .nth(1)
                .unwrap_or(&b.display_name);
            a_model.cmp(b_model)
        });

        let safe_provider_id: String = provider_id
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect();

        let provider_submenu = Submenu::with_id(
            app,
            format!("hermes_provider_{}_submenu", safe_provider_id),
            &provider_label,
            true,
        )
        .map_err(|e| e.to_string())?;

        for item in &items {
            let item_id = format!("hermes_model_{}", item.id);
            let model_label = item
                .display_name
                .split(" / ")
                .nth(1)
                .unwrap_or(&item.display_name);
            let menu_item = CheckMenuItem::with_id(
                app,
                &item_id,
                model_label,
                !item.is_disabled,
                item.is_selected,
                None::<&str>,
            )
            .map_err(|e| e.to_string())?;
            provider_submenu
                .append(&menu_item)
                .map_err(|e| e.to_string())?;
        }

        submenu
            .append(&provider_submenu)
            .map_err(|e| e.to_string())?;
    }

    Ok(submenu)
}

fn build_dsh_model_submenu<R: Runtime>(
    app: &AppHandle<R>,
    data: &dsh_tray::TrayModelData,
    texts: TrayTexts,
) -> Result<Submenu<R>, String> {
    let title = if data.current_display.is_empty() {
        data.title.clone()
    } else {
        format!("{} ({})", data.title, data.current_display)
    };
    let submenu =
        Submenu::with_id(app, "dsh_model_submenu", &title, true).map_err(|e| e.to_string())?;

    if data.items.is_empty() {
        let empty_item =
            MenuItem::with_id(app, "dsh_model_empty", texts.no_model, false, None::<&str>)
                .map_err(|e| e.to_string())?;
        submenu.append(&empty_item).map_err(|e| e.to_string())?;
        return Ok(submenu);
    }

    let mut provider_map: std::collections::HashMap<
        String,
        (String, Vec<&dsh_tray::TrayModelItem>),
    > = std::collections::HashMap::new();

    for item in &data.items {
        let provider_id = item.id.split('/').next().unwrap_or(&item.id).to_string();
        let provider_label = item
            .display_name
            .split(" / ")
            .next()
            .unwrap_or(&provider_id)
            .to_string();
        let entry = provider_map
            .entry(provider_id)
            .or_insert_with(|| (provider_label, Vec::new()));
        entry.1.push(item);
    }

    let mut providers: Vec<(String, String, Vec<&dsh_tray::TrayModelItem>)> = provider_map
        .into_iter()
        .map(|(provider_id, (provider_label, items))| (provider_id, provider_label, items))
        .collect();
    providers.sort_by(|a, b| a.1.cmp(&b.1));

    for (provider_id, provider_label, mut items) in providers {
        items.sort_by(|a, b| {
            let a_model = a
                .display_name
                .split(" / ")
                .nth(1)
                .unwrap_or(&a.display_name);
            let b_model = b
                .display_name
                .split(" / ")
                .nth(1)
                .unwrap_or(&b.display_name);
            a_model.cmp(b_model)
        });

        let safe_provider_id: String = provider_id
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect();

        let provider_submenu = Submenu::with_id(
            app,
            format!("dsh_provider_{}_submenu", safe_provider_id),
            &provider_label,
            true,
        )
        .map_err(|e| e.to_string())?;

        for item in &items {
            let item_id = format!("dsh_model_{}", item.id);
            let model_label = item
                .display_name
                .split(" / ")
                .nth(1)
                .unwrap_or(&item.display_name);
            let menu_item = CheckMenuItem::with_id(
                app,
                &item_id,
                model_label,
                !item.is_disabled,
                item.is_selected,
                None::<&str>,
            )
            .map_err(|e| e.to_string())?;
            provider_submenu
                .append(&menu_item)
                .map_err(|e| e.to_string())?;
        }

        submenu
            .append(&provider_submenu)
            .map_err(|e| e.to_string())?;
    }

    Ok(submenu)
}

fn build_prompt_submenu<R: Runtime>(
    app: &AppHandle<R>,
    data: &opencode_tray::TrayPromptData,
    texts: TrayTexts,
) -> Result<Submenu<R>, String> {
    let title = if data.current_display.is_empty() {
        data.title.clone()
    } else {
        format!("{} ({})", data.title, data.current_display)
    };
    let submenu = Submenu::with_id(app, "opencode_prompt_submenu", &title, true)
        .map_err(|e| e.to_string())?;

    if data.items.is_empty() {
        let empty_item = MenuItem::with_id(
            app,
            "opencode_prompt_empty",
            texts.no_config,
            false,
            None::<&str>,
        )
        .map_err(|e| e.to_string())?;
        submenu.append(&empty_item).map_err(|e| e.to_string())?;
    } else {
        for item in &data.items {
            let item_id = format!("opencode_prompt_{}", item.id);
            let menu_item = CheckMenuItem::with_id(
                app,
                &item_id,
                &item.display_name,
                true,
                item.is_selected,
                None::<&str>,
            )
            .map_err(|e| e.to_string())?;
            submenu.append(&menu_item).map_err(|e| e.to_string())?;
        }
    }

    Ok(submenu)
}

fn build_named_prompt_submenu<R: Runtime>(
    app: &AppHandle<R>,
    prefix: &str,
    data: &impl NamedPromptTrayData,
    texts: TrayTexts,
) -> Result<Submenu<R>, String> {
    let title = if data.current_display().is_empty() {
        data.title().to_string()
    } else {
        format!("{} ({})", data.title(), data.current_display())
    };
    let submenu = Submenu::with_id(app, format!("{}_prompt_submenu", prefix), &title, true)
        .map_err(|e| e.to_string())?;

    if data.items().is_empty() {
        let empty_item = MenuItem::with_id(
            app,
            format!("{}_prompt_empty", prefix),
            texts.no_config,
            false,
            None::<&str>,
        )
        .map_err(|e| e.to_string())?;
        submenu.append(&empty_item).map_err(|e| e.to_string())?;
    } else {
        for item in data.items() {
            let item_id = format!("{}_prompt_{}", prefix, item.id());
            let menu_item = CheckMenuItem::with_id(
                app,
                &item_id,
                item.display_name(),
                true,
                item.is_selected(),
                None::<&str>,
            )
            .map_err(|e| e.to_string())?;
            submenu.append(&menu_item).map_err(|e| e.to_string())?;
        }
    }

    Ok(submenu)
}

fn build_grok_model_submenu<R: Runtime>(
    app: &AppHandle<R>,
    data: &grok_tray::TrayModelData,
    texts: TrayTexts,
) -> Result<Submenu<R>, String> {
    let title = if data.current_display.is_empty() {
        data.title.clone()
    } else {
        format!("{} ({})", data.title, data.current_display)
    };
    let submenu =
        Submenu::with_id(app, "grok_model_submenu", &title, true).map_err(|e| e.to_string())?;
    if data.items.is_empty() {
        let empty_item =
            MenuItem::with_id(app, "grok_model_empty", texts.no_model, false, None::<&str>)
                .map_err(|e| e.to_string())?;
        submenu.append(&empty_item).map_err(|e| e.to_string())?;
        return Ok(submenu);
    }
    for item in &data.items {
        let menu_item = CheckMenuItem::with_id(
            app,
            format!("grok_model_{}", item.id),
            &item.display_name,
            !item.is_disabled,
            item.is_selected,
            None::<&str>,
        )
        .map_err(|e| e.to_string())?;
        submenu.append(&menu_item).map_err(|e| e.to_string())?;
    }
    Ok(submenu)
}

fn build_kimi_model_submenu<R: Runtime>(
    app: &AppHandle<R>,
    data: &kimi_tray::TrayModelData,
    texts: TrayTexts,
) -> Result<Submenu<R>, String> {
    let title = if data.current_display.is_empty() {
        data.title.clone()
    } else {
        format!("{} ({})", data.title, data.current_display)
    };
    let submenu =
        Submenu::with_id(app, "kimi_model_submenu", &title, true).map_err(|e| e.to_string())?;
    if data.items.is_empty() {
        let empty_item =
            MenuItem::with_id(app, "kimi_model_empty", texts.no_model, false, None::<&str>)
                .map_err(|e| e.to_string())?;
        submenu.append(&empty_item).map_err(|e| e.to_string())?;
        return Ok(submenu);
    }
    for item in &data.items {
        let menu_item = CheckMenuItem::with_id(
            app,
            format!("kimi_model_{}", item.id),
            &item.display_name,
            !item.is_disabled,
            item.is_selected,
            None::<&str>,
        )
        .map_err(|e| e.to_string())?;
        submenu.append(&menu_item).map_err(|e| e.to_string())?;
    }
    Ok(submenu)
}

/// Build a provider selection submenu titled `供应商 (current)` from any module's
/// `TrayProviderData`. Item ids keep the `{prefix}_provider_{id}` shape used by the
/// previous flat layout, so `on_menu_event` dispatch is unchanged.
fn build_named_provider_submenu<R: Runtime>(
    app: &AppHandle<R>,
    prefix: &str,
    data: &impl NamedProviderTrayData,
    texts: TrayTexts,
) -> Result<Submenu<R>, String> {
    let title = if data.current_display().is_empty() {
        texts.provider.to_string()
    } else {
        format!("{} ({})", texts.provider, data.current_display())
    };
    let submenu = Submenu::with_id(app, format!("{}_provider_submenu", prefix), &title, true)
        .map_err(|e| e.to_string())?;

    if data.items().is_empty() {
        let empty_item = MenuItem::with_id(
            app,
            format!("{}_provider_empty", prefix),
            texts.no_config,
            false,
            None::<&str>,
        )
        .map_err(|e| e.to_string())?;
        submenu.append(&empty_item).map_err(|e| e.to_string())?;
    } else {
        for item in data.items() {
            let item_id = format!("{}_provider_{}", prefix, item.id());
            let menu_item = CheckMenuItem::with_id(
                app,
                &item_id,
                item.display_name(),
                !item.is_disabled(),
                item.is_selected(),
                None::<&str>,
            )
            .map_err(|e| e.to_string())?;
            submenu.append(&menu_item).map_err(|e| e.to_string())?;
        }
    }

    Ok(submenu)
}

trait NamedProviderTrayItem {
    fn id(&self) -> &str;
    fn display_name(&self) -> &str;
    fn is_selected(&self) -> bool;
    fn is_disabled(&self) -> bool;
}

trait NamedProviderTrayData {
    type Item: NamedProviderTrayItem;

    #[allow(dead_code)]
    fn title(&self) -> &str;
    fn current_display(&self) -> &str;
    fn items(&self) -> &[Self::Item];
}

trait NamedPromptTrayItem {
    fn id(&self) -> &str;
    fn display_name(&self) -> &str;
    fn is_selected(&self) -> bool;
}

trait NamedPromptTrayData {
    type Item: NamedPromptTrayItem;

    fn title(&self) -> &str;
    fn current_display(&self) -> &str;
    fn items(&self) -> &[Self::Item];
}

impl NamedPromptTrayItem for claude_tray::TrayPromptItem {
    fn id(&self) -> &str {
        &self.id
    }

    fn display_name(&self) -> &str {
        &self.display_name
    }

    fn is_selected(&self) -> bool {
        self.is_selected
    }
}

impl NamedPromptTrayData for claude_tray::TrayPromptData {
    type Item = claude_tray::TrayPromptItem;

    fn title(&self) -> &str {
        &self.title
    }

    fn current_display(&self) -> &str {
        &self.current_display
    }

    fn items(&self) -> &[Self::Item] {
        &self.items
    }
}

impl NamedPromptTrayItem for codex_tray::TrayPromptItem {
    fn id(&self) -> &str {
        &self.id
    }

    fn display_name(&self) -> &str {
        &self.display_name
    }

    fn is_selected(&self) -> bool {
        self.is_selected
    }
}

impl NamedPromptTrayData for codex_tray::TrayPromptData {
    type Item = codex_tray::TrayPromptItem;

    fn title(&self) -> &str {
        &self.title
    }

    fn current_display(&self) -> &str {
        &self.current_display
    }

    fn items(&self) -> &[Self::Item] {
        &self.items
    }
}

impl NamedPromptTrayItem for grok_tray::TrayPromptItem {
    fn id(&self) -> &str {
        &self.id
    }
    fn display_name(&self) -> &str {
        &self.display_name
    }
    fn is_selected(&self) -> bool {
        self.is_selected
    }
}

impl NamedPromptTrayData for grok_tray::TrayPromptData {
    type Item = grok_tray::TrayPromptItem;
    fn title(&self) -> &str {
        &self.title
    }
    fn current_display(&self) -> &str {
        &self.current_display
    }
    fn items(&self) -> &[Self::Item] {
        &self.items
    }
}

impl NamedPromptTrayItem for kimi_tray::TrayPromptItem {
    fn id(&self) -> &str {
        &self.id
    }

    fn display_name(&self) -> &str {
        &self.display_name
    }

    fn is_selected(&self) -> bool {
        self.is_selected
    }
}

impl NamedPromptTrayData for kimi_tray::TrayPromptData {
    type Item = kimi_tray::TrayPromptItem;
    fn title(&self) -> &str {
        &self.title
    }
    fn current_display(&self) -> &str {
        &self.current_display
    }
    fn items(&self) -> &[Self::Item] {
        &self.items
    }
}

impl NamedPromptTrayItem for zcode_tray::TrayPromptItem {
    fn id(&self) -> &str {
        &self.id
    }
    fn display_name(&self) -> &str {
        &self.display_name
    }
    fn is_selected(&self) -> bool {
        self.is_selected
    }
}

impl NamedPromptTrayData for zcode_tray::TrayPromptData {
    type Item = zcode_tray::TrayPromptItem;
    fn title(&self) -> &str {
        &self.title
    }
    fn current_display(&self) -> &str {
        &self.current_display
    }
    fn items(&self) -> &[Self::Item] {
        &self.items
    }
}

impl NamedPromptTrayItem for gemini_cli_tray::TrayPromptItem {
    fn id(&self) -> &str {
        &self.id
    }

    fn display_name(&self) -> &str {
        &self.display_name
    }

    fn is_selected(&self) -> bool {
        self.is_selected
    }
}

impl NamedPromptTrayData for gemini_cli_tray::TrayPromptData {
    type Item = gemini_cli_tray::TrayPromptItem;

    fn title(&self) -> &str {
        &self.title
    }

    fn current_display(&self) -> &str {
        &self.current_display
    }

    fn items(&self) -> &[Self::Item] {
        &self.items
    }
}

impl NamedPromptTrayItem for hermes_tray::TrayPromptItem {
    fn id(&self) -> &str {
        &self.id
    }

    fn display_name(&self) -> &str {
        &self.display_name
    }

    fn is_selected(&self) -> bool {
        self.is_selected
    }
}

impl NamedPromptTrayData for hermes_tray::TrayPromptData {
    type Item = hermes_tray::TrayPromptItem;

    fn title(&self) -> &str {
        &self.title
    }

    fn current_display(&self) -> &str {
        &self.current_display
    }

    fn items(&self) -> &[Self::Item] {
        &self.items
    }
}

impl NamedPromptTrayItem for dsh_tray::TrayPromptItem {
    fn id(&self) -> &str {
        &self.id
    }

    fn display_name(&self) -> &str {
        &self.display_name
    }

    fn is_selected(&self) -> bool {
        self.is_selected
    }
}

impl NamedPromptTrayData for dsh_tray::TrayPromptData {
    type Item = dsh_tray::TrayPromptItem;

    fn title(&self) -> &str {
        &self.title
    }

    fn current_display(&self) -> &str {
        &self.current_display
    }

    fn items(&self) -> &[Self::Item] {
        &self.items
    }
}

impl NamedPromptTrayItem for pi_tray::TrayPromptItem {
    fn id(&self) -> &str {
        &self.id
    }

    fn display_name(&self) -> &str {
        &self.display_name
    }

    fn is_selected(&self) -> bool {
        self.is_selected
    }
}

impl NamedPromptTrayItem for omp_tray::TrayPromptItem {
    fn id(&self) -> &str {
        &self.id
    }

    fn display_name(&self) -> &str {
        &self.display_name
    }

    fn is_selected(&self) -> bool {
        self.is_selected
    }
}

impl NamedPromptTrayData for omp_tray::TrayPromptData {
    type Item = omp_tray::TrayPromptItem;

    fn title(&self) -> &str {
        &self.title
    }

    fn current_display(&self) -> &str {
        &self.current_display
    }

    fn items(&self) -> &[Self::Item] {
        &self.items
    }
}

impl NamedPromptTrayData for pi_tray::TrayPromptData {
    type Item = pi_tray::TrayPromptItem;

    fn title(&self) -> &str {
        &self.title
    }

    fn current_display(&self) -> &str {
        &self.current_display
    }

    fn items(&self) -> &[Self::Item] {
        &self.items
    }
}

impl NamedPromptTrayItem for omo_native_tray::TrayPromptItem {
    fn id(&self) -> &str {
        &self.id
    }

    fn display_name(&self) -> &str {
        &self.display_name
    }

    fn is_selected(&self) -> bool {
        self.is_selected
    }
}

impl NamedPromptTrayData for omo_native_tray::TrayPromptData {
    type Item = omo_native_tray::TrayPromptItem;

    fn title(&self) -> &str {
        &self.title
    }

    fn current_display(&self) -> &str {
        &self.current_display
    }

    fn items(&self) -> &[Self::Item] {
        &self.items
    }
}

// === Provider tray data trait impls for the 6 flat-provider modules ===

impl NamedProviderTrayItem for claude_tray::TrayProviderItem {
    fn id(&self) -> &str {
        &self.id
    }
    fn display_name(&self) -> &str {
        &self.display_name
    }
    fn is_selected(&self) -> bool {
        self.is_selected
    }
    fn is_disabled(&self) -> bool {
        self.is_disabled
    }
}

impl NamedProviderTrayData for claude_tray::TrayProviderData {
    type Item = claude_tray::TrayProviderItem;
    fn title(&self) -> &str {
        &self.title
    }
    fn current_display(&self) -> &str {
        &self.current_display
    }
    fn items(&self) -> &[Self::Item] {
        &self.items
    }
}

impl NamedProviderTrayItem for codex_tray::TrayProviderItem {
    fn id(&self) -> &str {
        &self.id
    }
    fn display_name(&self) -> &str {
        &self.display_name
    }
    fn is_selected(&self) -> bool {
        self.is_selected
    }
    fn is_disabled(&self) -> bool {
        self.is_disabled
    }
}

impl NamedProviderTrayData for codex_tray::TrayProviderData {
    type Item = codex_tray::TrayProviderItem;
    fn title(&self) -> &str {
        &self.title
    }
    fn current_display(&self) -> &str {
        &self.current_display
    }
    fn items(&self) -> &[Self::Item] {
        &self.items
    }
}

impl NamedProviderTrayItem for grok_tray::TrayProviderItem {
    fn id(&self) -> &str {
        &self.id
    }
    fn display_name(&self) -> &str {
        &self.display_name
    }
    fn is_selected(&self) -> bool {
        self.is_selected
    }
    fn is_disabled(&self) -> bool {
        self.is_disabled
    }
}

impl NamedProviderTrayData for grok_tray::TrayProviderData {
    type Item = grok_tray::TrayProviderItem;
    fn title(&self) -> &str {
        &self.title
    }
    fn current_display(&self) -> &str {
        &self.current_display
    }
    fn items(&self) -> &[Self::Item] {
        &self.items
    }
}

impl NamedProviderTrayItem for kimi_tray::TrayProviderItem {
    fn id(&self) -> &str {
        &self.id
    }
    fn display_name(&self) -> &str {
        &self.display_name
    }
    fn is_selected(&self) -> bool {
        self.is_selected
    }
    fn is_disabled(&self) -> bool {
        self.is_disabled
    }
}

impl NamedProviderTrayItem for zcode_tray::TrayProviderItem {
    fn id(&self) -> &str {
        &self.id
    }
    fn display_name(&self) -> &str {
        &self.display_name
    }
    fn is_selected(&self) -> bool {
        self.is_selected
    }
    fn is_disabled(&self) -> bool {
        self.is_disabled
    }
}

impl NamedProviderTrayData for zcode_tray::TrayProviderData {
    type Item = zcode_tray::TrayProviderItem;
    fn title(&self) -> &str {
        &self.title
    }
    fn current_display(&self) -> &str {
        &self.current_display
    }
    fn items(&self) -> &[Self::Item] {
        &self.items
    }
}

impl NamedProviderTrayData for kimi_tray::TrayProviderData {
    type Item = kimi_tray::TrayProviderItem;
    fn title(&self) -> &str {
        &self.title
    }
    fn current_display(&self) -> &str {
        &self.current_display
    }
    fn items(&self) -> &[Self::Item] {
        &self.items
    }
}

impl NamedProviderTrayItem for gemini_cli_tray::TrayProviderItem {
    fn id(&self) -> &str {
        &self.id
    }
    fn display_name(&self) -> &str {
        &self.display_name
    }
    fn is_selected(&self) -> bool {
        self.is_selected
    }
    fn is_disabled(&self) -> bool {
        self.is_disabled
    }
}

impl NamedProviderTrayData for gemini_cli_tray::TrayProviderData {
    type Item = gemini_cli_tray::TrayProviderItem;
    fn title(&self) -> &str {
        &self.title
    }
    fn current_display(&self) -> &str {
        &self.current_display
    }
    fn items(&self) -> &[Self::Item] {
        &self.items
    }
}

impl NamedProviderTrayItem for claude_desktop_tray::TrayProviderItem {
    fn id(&self) -> &str {
        &self.id
    }
    fn display_name(&self) -> &str {
        &self.display_name
    }
    fn is_selected(&self) -> bool {
        self.is_selected
    }
    fn is_disabled(&self) -> bool {
        self.is_disabled
    }
}

impl NamedProviderTrayData for claude_desktop_tray::TrayProviderData {
    type Item = claude_desktop_tray::TrayProviderItem;
    fn title(&self) -> &str {
        &self.title
    }
    fn current_display(&self) -> &str {
        &self.current_display
    }
    fn items(&self) -> &[Self::Item] {
        &self.items
    }
}

/// Whether the persona submenu belongs in the tray menu: only while the
/// Plugins workspace is visible, the user left the tray entry enabled, and
/// persona rewriting itself is enabled.
fn persona_submenu_visible(
    is_plugins_tab_visible: bool,
    show_in_tray: bool,
    enabled: bool,
) -> bool {
    is_plugins_tab_visible && show_in_tray && enabled
}

fn persona_select_menu_id(persona_id: &str) -> String {
    format!("{TRAY_PERSONA_SELECT_PREFIX}{persona_id}")
}

fn persona_id_from_menu_id(event_id: &str) -> Option<&str> {
    event_id.strip_prefix(TRAY_PERSONA_SELECT_PREFIX)
}

/// Build the Persona submenu: an engine toggle, one checkmark per persona,
/// and the entry that opens the management page.
fn build_persona_submenu<R: Runtime>(
    app: &AppHandle<R>,
    texts: &TrayTexts,
    settings: &crate::plugins::personas::PersonaSettings,
    personas: &[crate::plugins::personas::PersonaRecord],
) -> Result<Submenu<R>, String> {
    let submenu = Submenu::with_id(app, "persona_submenu", texts.persona_submenu, true)
        .map_err(|e| e.to_string())?;

    let toggle_item = CheckMenuItem::with_id(
        app,
        TRAY_PERSONA_TOGGLE_ENABLED_MENU_ID,
        texts.persona_enabled,
        true,
        settings.enabled,
        None::<&str>,
    )
    .map_err(|e| e.to_string())?;
    submenu.append(&toggle_item).map_err(|e| e.to_string())?;
    submenu
        .append(&PredefinedMenuItem::separator(app).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;

    for persona in personas {
        let menu_item = CheckMenuItem::with_id(
            app,
            persona_select_menu_id(&persona.id),
            &persona.name,
            true,
            settings.active_persona_id.as_deref() == Some(persona.id.as_str()),
            None::<&str>,
        )
        .map_err(|e| e.to_string())?;
        submenu.append(&menu_item).map_err(|e| e.to_string())?;
    }

    if personas.is_empty() {
        let empty_item = MenuItem::with_id(
            app,
            "persona_none",
            texts.persona_none,
            false,
            None::<&str>,
        )
        .map_err(|e| e.to_string())?;
        submenu.append(&empty_item).map_err(|e| e.to_string())?;
    }

    submenu
        .append(&PredefinedMenuItem::separator(app).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;

    let open_page_item = MenuItem::with_id(
        app,
        TRAY_PERSONA_OPEN_PAGE_MENU_ID,
        texts.persona_open_page,
        true,
        None::<&str>,
    )
    .map_err(|e| e.to_string())?;
    submenu.append(&open_page_item).map_err(|e| e.to_string())?;

    Ok(submenu)
}

/// Append the single Skills entry to the root tray menu
fn append_skills_submenu<R: Runtime>(
    menu: &Menu<R>,
    submenu: Option<&Submenu<R>>,
) -> Result<bool, String> {
    let Some(submenu) = submenu else {
        return Ok(false);
    };

    menu.append(submenu).map_err(|e| e.to_string())?;
    Ok(true)
}

/// Build the Skills submenu containing each managed skill
fn build_skills_submenu<R: Runtime>(
    app: &AppHandle<R>,
    data: &skills_tray::TraySkillData,
    texts: TrayTexts,
) -> Result<Submenu<R>, String> {
    let submenu =
        Submenu::with_id(app, "skills_submenu", &data.title, true).map_err(|e| e.to_string())?;

    for skill in &data.items {
        let skill_submenu = build_skill_submenu(app, skill, texts)?;
        submenu.append(&skill_submenu).map_err(|e| e.to_string())?;
    }

    Ok(submenu)
}

/// Build a skill submenu with tool checkmarks
fn build_skill_submenu<R: Runtime>(
    app: &AppHandle<R>,
    skill: &skills_tray::TraySkillItem,
    texts: TrayTexts,
) -> Result<Submenu<R>, String> {
    let submenu_id = format!("skill_{}", skill.id);
    let submenu =
        Submenu::with_id(app, &submenu_id, &skill.display_name, true).map_err(|e| e.to_string())?;

    if skill.tools.is_empty() {
        let empty_item = MenuItem::with_id(
            app,
            &format!("skill_{}_empty", skill.id),
            texts.no_tools,
            false,
            None::<&str>,
        )
        .map_err(|e| e.to_string())?;
        submenu.append(&empty_item).map_err(|e| e.to_string())?;
    } else {
        for tool in &skill.tools {
            let item_id = format!("skill_tool_{}\x01{}", skill.id, tool.tool_key);
            let menu_item = CheckMenuItem::with_id(
                app,
                &item_id,
                &tool.display_name,
                tool.is_installed, // enabled only if tool is installed
                tool.is_synced,    // checked if synced
                None::<&str>,
            )
            .map_err(|e| e.to_string())?;
            submenu.append(&menu_item).map_err(|e| e.to_string())?;
        }
    }

    Ok(submenu)
}

/// Build an MCP server submenu with tool checkmarks
fn build_mcp_submenu<R: Runtime>(
    app: &AppHandle<R>,
    server: &mcp_tray::TrayMcpServerItem,
    texts: TrayTexts,
) -> Result<Submenu<R>, String> {
    let submenu_id = format!("mcp_{}", server.id);
    let submenu = Submenu::with_id(app, &submenu_id, &server.display_name, true)
        .map_err(|e| e.to_string())?;

    if server.tools.is_empty() {
        let empty_item = MenuItem::with_id(
            app,
            &format!("mcp_{}_empty", server.id),
            texts.no_tools,
            false,
            None::<&str>,
        )
        .map_err(|e| e.to_string())?;
        submenu.append(&empty_item).map_err(|e| e.to_string())?;
    } else {
        for tool in &server.tools {
            let item_id = format!("mcp_tool_{}\x01{}", server.id, tool.tool_key);
            let menu_item = CheckMenuItem::with_id(
                app,
                &item_id,
                &tool.display_name,
                tool.is_installed, // enabled only if tool is installed
                tool.is_enabled,   // checked if enabled
                None::<&str>,
            )
            .map_err(|e| e.to_string())?;
            submenu.append(&menu_item).map_err(|e| e.to_string())?;
        }
    }

    Ok(submenu)
}

/// Build an OpenClaw model selection submenu
fn build_openclaw_model_submenu<R: Runtime>(
    app: &AppHandle<R>,
    data: &openclaw_tray::TrayModelData,
    texts: TrayTexts,
) -> Result<Submenu<R>, String> {
    let title = if data.current_display.is_empty() {
        data.title.clone()
    } else {
        format!("{} ({})", data.title, data.current_display)
    };
    let submenu =
        Submenu::with_id(app, "openclaw_model_submenu", &title, true).map_err(|e| e.to_string())?;

    if data.items.is_empty() {
        let empty_item = MenuItem::with_id(
            app,
            "openclaw_model_empty",
            texts.no_model,
            false,
            None::<&str>,
        )
        .map_err(|e| e.to_string())?;
        submenu.append(&empty_item).map_err(|e| e.to_string())?;
    } else {
        // Group by provider for better readability.
        let mut provider_map: std::collections::HashMap<
            String,                                       // provider_id
            (String, Vec<&openclaw_tray::TrayModelItem>), // (provider_label, items)
        > = std::collections::HashMap::new();

        for item in &data.items {
            let provider_id = item.id.split('/').next().unwrap_or(&item.id).to_string();
            let provider_label = item
                .display_name
                .split(" / ")
                .next()
                .unwrap_or(&provider_id)
                .to_string();

            let entry = provider_map
                .entry(provider_id)
                .or_insert_with(|| (provider_label, Vec::new()));
            entry.1.push(item);
        }

        let mut providers: Vec<(String, String, Vec<&openclaw_tray::TrayModelItem>)> = provider_map
            .into_iter()
            .map(|(provider_id, (provider_label, items))| (provider_id, provider_label, items))
            .collect();

        providers.sort_by(|a, b| a.1.cmp(&b.1));

        for (provider_id, provider_label, mut items) in providers {
            items.sort_by(|a, b| {
                let a_model = a
                    .display_name
                    .split(" / ")
                    .nth(1)
                    .unwrap_or(&a.display_name);
                let b_model = b
                    .display_name
                    .split(" / ")
                    .nth(1)
                    .unwrap_or(&b.display_name);
                a_model.cmp(b_model)
            });

            let safe_provider_id: String = provider_id
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                        c
                    } else {
                        '_'
                    }
                })
                .collect();

            let provider_submenu_id = format!("openclaw_provider_{}_submenu", safe_provider_id);

            let provider_submenu =
                Submenu::with_id(app, &provider_submenu_id, &provider_label, true)
                    .map_err(|e| e.to_string())?;

            for item in &items {
                let item_id = format!("openclaw_model_{}", item.id);
                let model_label = item
                    .display_name
                    .split(" / ")
                    .nth(1)
                    .unwrap_or(&item.display_name);

                let menu_item = CheckMenuItem::with_id(
                    app,
                    &item_id,
                    model_label,
                    true,
                    item.is_selected,
                    None::<&str>,
                )
                .map_err(|e| e.to_string())?;

                provider_submenu
                    .append(&menu_item)
                    .map_err(|e| e.to_string())?;
            }

            submenu
                .append(&provider_submenu)
                .map_err(|e| e.to_string())?;
        }
    }

    Ok(submenu)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_watchdog_only_fires_for_an_unserviced_request() {
        // The event loop picked the request up (even if shutdown is slow): the
        // watchdog must not truncate it.
        assert!(!exit_watchdog_due(false));
        // Nothing ever acted on the request: force the process down.
        assert!(exit_watchdog_due(true));
    }

    #[test]
    fn exit_commit_clears_the_pending_request() {
        PENDING_EXIT_REQUEST.store(true, Ordering::SeqCst);
        note_exit_committed();
        assert!(!PENDING_EXIT_REQUEST.load(Ordering::SeqCst));
    }

    #[test]
    fn status_bar_title_updates_on_first_apply_and_when_the_value_changes() {
        // First refresh always writes, including the "no title" case, so an
        // enabling later is detected as a change.
        assert!(status_bar_title_needs_update(&None, None));
        assert!(status_bar_title_needs_update(&None, Some(" 1.2M")));

        let applied = Some(Some(" 1.2M".to_string()));
        assert!(!status_bar_title_needs_update(&applied, Some(" 1.2M")));
        assert!(status_bar_title_needs_update(&applied, Some(" 1.3M")));

        let cleared = Some(None);
        assert!(!status_bar_title_needs_update(&cleared, None));
        assert!(status_bar_title_needs_update(&cleared, Some(" 1.2M")));

        // Turning the setting off must actively clear an existing title.
        assert!(status_bar_title_needs_update(&applied, None));
    }

    #[test]
    fn usage_text_is_only_unchanged_after_a_matching_write() {
        // The periodic refresh keys off this: a missing cache, or a different
        // number, must still rebuild the menu.
        *LAST_USAGE_TEXT.lock().unwrap() = None;
        assert!(!usage_text_is_unchanged("今日  1.2M ($0.34)"));

        *LAST_USAGE_TEXT.lock().unwrap() = Some("今日  1.2M ($0.34)".to_string());
        assert!(usage_text_is_unchanged("今日  1.2M ($0.34)"));
        assert!(!usage_text_is_unchanged("今日  1.5M ($0.41)"));

        *LAST_USAGE_TEXT.lock().unwrap() = None;
    }

    #[test]
    fn pending_tray_navigation_is_taken_once() {
        *PENDING_TRAY_NAVIGATION.lock().unwrap() = None;

        mark_tray_navigation_pending(PLUGINS_ACCOUNTS_PATH);
        assert_eq!(
            take_pending_tray_navigation().as_deref(),
            Some(PLUGINS_ACCOUNTS_PATH)
        );
        assert_eq!(take_pending_tray_navigation(), None);
    }

    #[test]
    fn plugins_accounts_entry_uses_the_requested_wording() {
        assert_eq!(tray_texts("zh-CN").plugins_accounts, "插件：渠道与账号");
        assert_eq!(
            tray_texts("en-US").plugins_accounts,
            "Plugins: Channels & Accounts"
        );
    }

    #[test]
    fn normalize_language_folds_chinese_tags_to_zh_cn_and_the_rest_to_en_us() {
        for tag in ["zh-CN", "zh-TW", "zh-Hans-CN", "zh", "ZH-CN", "zh_CN.UTF-8"] {
            assert_eq!(normalize_language(tag), "zh-CN", "tag: {tag}");
        }
        for tag in ["en-US", "en", "fr-FR", "ja-JP", "C", "POSIX", ""] {
            assert_eq!(normalize_language(tag), "en-US", "tag: {tag}");
        }
    }

    #[test]
    fn an_unset_language_follows_the_os_locale() {
        // A fresh install stores "" — the same sentinel `AppSettings::default()`
        // uses — so it has to reach the OS locale instead of a fixed language.
        assert_eq!(resolve_language("", Some("fr-FR")), "en-US");
        assert_eq!(resolve_language("", Some("zh-TW")), "zh-CN");

        // `C` is the locale the AppImageHub catalogue runs under; picking
        // Chinese for it would fail the catalogue's English-interface check.
        assert_eq!(resolve_language("", Some("C")), "en-US");

        // Nothing reported at all still has to produce a usable language.
        assert_eq!(resolve_language("", None), "en-US");
    }

    #[test]
    fn an_explicit_language_survives_a_disagreeing_os_locale() {
        assert_eq!(resolve_language("zh-CN", Some("fr-FR")), "zh-CN");
        assert_eq!(resolve_language("en-US", Some("zh-CN")), "en-US");
    }

    #[test]
    fn an_unshipped_stored_value_is_not_a_language_choice() {
        // Only the two shipped languages are a choice. The window reads anything
        // else as "never chosen" (`fromStoredLanguage`) and follows the system
        // locale, so the tray has to read them the same way — otherwise a stored
        // `zh-TW` would render an English window next to a Chinese tray.
        assert_eq!(resolve_language("zh-TW", Some("en-US")), "en-US");
        assert_eq!(resolve_language("zh-TW", Some("zh-CN")), "zh-CN");
        assert_eq!(resolve_language("fr-FR", Some("en-US")), "en-US");
        // "system" is the frontend's word for the sentinel, never a stored tag.
        assert_eq!(resolve_language("system", Some("en-US")), "en-US");
        // Case matters: the stored value is written by `toStoredLanguage`, not
        // normalized on the way in.
        assert_eq!(resolve_language("zh-cn", Some("en-US")), "en-US");
    }

    #[test]
    fn the_model_submenu_label_follows_each_module_s_own_wording() {
        let en = tray_texts("en-US");
        let zh = tray_texts("zh-CN");

        // Pi / Oh My Pi / DSH title the section 默认模型, Hermes 默认模型设置.
        // Borrowing OpenCode's 主模型 here would silently reword those menus.
        assert_eq!(zh.default_model, "默认模型");
        assert_eq!(zh.model_settings, "默认模型设置");
        assert_eq!(en.default_model, "Default model");
        assert_eq!(en.model_settings, "Model Settings");

        assert_ne!(zh.default_model, zh.main_model);
        assert_ne!(zh.model_settings, zh.default_model);
    }

    #[test]
    fn tray_texts_treats_an_unset_or_unknown_language_as_english() {
        // The catalogue screenshots the running app and OCRs it, so neither an
        // empty setting nor a locale the app does not ship may render the
        // Chinese tray. `tray_texts` only ever sees a resolved value, so these
        // are the strings `effective_language` can hand it.
        for language in ["", "C", "POSIX", "fr-FR", "ja-JP", "en-US"] {
            let texts = tray_texts(language);
            assert_eq!(
                texts.show_window, "Open Main Window",
                "language: {language}"
            );
            assert_eq!(texts.quit, "Quit", "language: {language}");
        }

        assert_eq!(tray_texts("zh-CN").quit, "退出");
    }

    #[test]
    fn skills_section_is_a_single_root_submenu() {
        let app = tauri::test::mock_app();
        let data = skills_tray::TraySkillData {
            title: "Skills".to_string(),
            items: vec![
                skills_tray::TraySkillItem {
                    id: "skill-1".to_string(),
                    display_name: "Skill One".to_string(),
                    central_path: "skills/skill-1".to_string(),
                    tools: Vec::new(),
                },
                skills_tray::TraySkillItem {
                    id: "skill-2".to_string(),
                    display_name: "Skill Two".to_string(),
                    central_path: "skills/skill-2".to_string(),
                    tools: Vec::new(),
                },
            ],
        };

        let submenu = build_skills_submenu(app.handle(), &data, tray_texts("en")).expect("submenu");
        let menu = Menu::new(app.handle()).expect("root menu");
        append_skills_submenu(&menu, Some(&submenu)).expect("append skills submenu");

        let root_items = menu.items().expect("root menu items");
        assert_eq!(root_items.len(), 1);
        let root_submenu = root_items[0].as_submenu().expect("root skills submenu");
        assert_eq!(root_submenu.id().as_ref(), "skills_submenu");
        assert_eq!(root_submenu.text().expect("submenu text"), "Skills");

        let items = root_submenu.items().expect("submenu items");
        assert_eq!(items.len(), data.items.len());
        assert!(items.iter().all(|item| item.as_submenu().is_some()));
    }

    #[test]
    fn skills_section_is_omitted_without_a_submenu() {
        let app = tauri::test::mock_app();
        let menu = Menu::new(app.handle()).expect("root menu");

        assert!(!append_skills_submenu(&menu, None).expect("skip skills submenu"));
        assert!(menu.items().expect("root menu items").is_empty());
    }

    #[test]
    fn provider_submenu_shows_current_display_in_title() {
        let app = tauri::test::mock_app();
        let data = codex_tray::TrayProviderData {
            title: "Codex".to_string(),
            current_display: "PackyCode".to_string(),
            items: vec![
                codex_tray::TrayProviderItem {
                    id: "packy".to_string(),
                    display_name: "PackyCode".to_string(),
                    is_selected: true,
                    is_disabled: false,
                    sort_index: 0,
                },
                codex_tray::TrayProviderItem {
                    id: "zeta".to_string(),
                    display_name: "ZetaAPI".to_string(),
                    is_selected: false,
                    is_disabled: false,
                    sort_index: 1,
                },
            ],
        };

        let submenu = build_named_provider_submenu(app.handle(), "codex", &data, tray_texts("en"))
            .expect("provider submenu");
        assert_eq!(submenu.id().as_ref(), "codex_provider_submenu");
        assert_eq!(
            submenu.text().expect("submenu text"),
            "Provider (PackyCode)"
        );

        let items = submenu.items().expect("submenu items");
        assert_eq!(items.len(), data.items.len());
        // Item ids keep the `{prefix}_provider_{id}` shape used by on_menu_event dispatch.
        let first = items[0].as_check_menuitem().expect("check item");
        assert!(first.is_checked().expect("is_checked"));
    }

    #[test]
    fn provider_submenu_falls_back_to_plain_title_without_current() {
        let app = tauri::test::mock_app();
        let data = codex_tray::TrayProviderData {
            title: "Codex".to_string(),
            current_display: String::new(),
            items: Vec::new(),
        };

        let submenu = build_named_provider_submenu(app.handle(), "codex", &data, tray_texts("en"))
            .expect("provider submenu");
        assert_eq!(submenu.text().expect("submenu text"), "Provider");

        let items = submenu.items().expect("submenu items");
        assert_eq!(items.len(), 1);
        // Empty-state item is a disabled normal MenuItem (not a check item).
        assert!(items[0].as_check_menuitem().is_none());
    }

    #[test]
    fn persona_tray_texts_match_the_shipped_wording() {
        let en = tray_texts("en-US");
        assert_eq!(en.persona_submenu, "Personas");
        assert_eq!(en.persona_enabled, "Enable Persona Rewrite");
        assert_eq!(en.persona_open_page, "Manage Personas...");
        assert_eq!(en.persona_none, "  No personas");

        let zh = tray_texts("zh-CN");
        assert_eq!(zh.persona_submenu, "人设管理");
        assert_eq!(zh.persona_enabled, "启用人设改写");
        assert_eq!(zh.persona_open_page, "管理人设...");
        assert_eq!(zh.persona_none, "  暂无人设");
    }

    #[test]
    fn persona_submenu_visible_requires_the_plugins_tab_setting_and_engine() {
        assert!(persona_submenu_visible(true, true, true));
        assert!(!persona_submenu_visible(true, true, false));
        assert!(!persona_submenu_visible(true, false, true));
        assert!(!persona_submenu_visible(true, false, false));
        assert!(!persona_submenu_visible(false, true, true));
        assert!(!persona_submenu_visible(false, false, false));
    }

    #[test]
    fn persona_menu_ids_round_trip() {
        for id in ["neutral", "some.persona-v2"] {
            let menu_id = persona_select_menu_id(id);
            assert_eq!(menu_id, format!("persona_select_{id}"));
            assert_eq!(persona_id_from_menu_id(&menu_id), Some(id));
        }

        // Only the persona-selection prefix may resolve to a persona id.
        assert_eq!(persona_id_from_menu_id("persona_toggle_enabled"), None);
        assert_eq!(persona_id_from_menu_id("persona_open_page"), None);
        assert_eq!(persona_id_from_menu_id("plugins_accounts"), None);
    }

    fn test_persona(id: &str, name: &str) -> crate::plugins::personas::PersonaRecord {
        crate::plugins::personas::PersonaRecord {
            id: id.to_string(),
            name: name.to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn persona_submenu_lists_toggle_personas_and_manage_entry() {
        let app = tauri::test::mock_app();
        let texts = tray_texts("en-US");
        let settings = crate::plugins::personas::PersonaSettings {
            enabled: true,
            active_persona_id: Some("some.persona-v2".to_string()),
            ..Default::default()
        };
        let personas = vec![
            test_persona("neutral", "Neutral"),
            test_persona("some.persona-v2", "Some Persona V2"),
        ];

        let submenu = build_persona_submenu(app.handle(), &texts, &settings, &personas)
            .expect("persona submenu");
        assert_eq!(submenu.id().as_ref(), "persona_submenu");
        assert_eq!(submenu.text().expect("submenu text"), texts.persona_submenu);

        // toggle, separator, persona, persona, separator, open page
        let items = submenu.items().expect("submenu items");
        assert_eq!(items.len(), 6);

        let toggle = items[0].as_check_menuitem().expect("toggle item");
        assert_eq!(toggle.id().as_ref(), "persona_toggle_enabled");
        assert_eq!(toggle.text().expect("toggle text"), texts.persona_enabled);
        assert!(toggle.is_enabled().expect("toggle enabled"));
        assert!(toggle.is_checked().expect("toggle checked"));

        let neutral = items[2].as_check_menuitem().expect("neutral item");
        assert_eq!(neutral.id().as_ref(), "persona_select_neutral");
        assert_eq!(neutral.text().expect("neutral text"), "Neutral");
        assert!(!neutral.is_checked().expect("neutral checked"));

        let active = items[3].as_check_menuitem().expect("active item");
        assert_eq!(active.id().as_ref(), "persona_select_some.persona-v2");
        assert_eq!(active.text().expect("active text"), "Some Persona V2");
        assert!(active.is_checked().expect("active checked"));

        let open_page = items[5].as_menuitem().expect("open page item");
        assert_eq!(open_page.id().as_ref(), "persona_open_page");
        assert_eq!(
            open_page.text().expect("open page text"),
            texts.persona_open_page
        );
    }

    #[test]
    fn persona_submenu_shows_a_disabled_placeholder_when_empty() {
        let app = tauri::test::mock_app();
        let texts = tray_texts("zh-CN");
        let settings = crate::plugins::personas::PersonaSettings::default();

        let submenu = build_persona_submenu(app.handle(), &texts, &settings, &[])
            .expect("persona submenu");
        // toggle, separator, placeholder, separator, open page
        let items = submenu.items().expect("submenu items");
        assert_eq!(items.len(), 5);

        let placeholder = items[2].as_menuitem().expect("placeholder item");
        assert_eq!(placeholder.id().as_ref(), "persona_none");
        assert_eq!(
            placeholder.text().expect("placeholder text"),
            texts.persona_none
        );
        assert!(!placeholder.is_enabled().expect("placeholder enabled"));

        let open_page = items[4].as_menuitem().expect("open page item");
        assert_eq!(open_page.id().as_ref(), "persona_open_page");
    }

    #[test]
    fn persona_submenu_toggle_reflects_a_disabled_engine() {
        let app = tauri::test::mock_app();
        let texts = tray_texts("en-US");
        let settings = crate::plugins::personas::PersonaSettings {
            enabled: false,
            active_persona_id: None,
            ..Default::default()
        };
        let personas = vec![test_persona("neutral", "Neutral")];

        let submenu = build_persona_submenu(app.handle(), &texts, &settings, &personas)
            .expect("persona submenu");
        let items = submenu.items().expect("submenu items");

        let toggle = items[0].as_check_menuitem().expect("toggle item");
        assert!(!toggle.is_checked().expect("toggle checked"));

        let persona = items[2].as_check_menuitem().expect("persona item");
        assert!(!persona.is_checked().expect("persona checked"));
    }
}
