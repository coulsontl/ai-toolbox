//! Host runtime abstraction shared by the desktop and headless builds.
//!
//! Desktop builds keep using Tauri's `AppHandle`, `State`, `Emitter`, `Manager`
//! and `async_runtime` through type aliases and re-exports, so native IPC and
//! event delivery are unchanged. Headless builds (`--no-default-features
//! --features headless`) swap in [`HeadlessAppHandle`], an in-process handle with
//! managed state, a broadcast event bus, path resolution and host capabilities,
//! without pulling in Tauri GUI dependencies.
//!
//! The headless handle and event bus are always compiled so unit tests (and
//! future server-side code paths) can construct them in any build configuration.
//! The public aliases (`AppHandle`, `State`, `Emitter`, `Manager`,
//! `async_runtime`) select the implementation based on the `desktop` feature.

use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::marker::PhantomData;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

pub mod file_credentials;

pub use file_credentials::FileCredentialStore;

/// Capacity of the headless broadcast event bus.
pub const EVENT_BUS_CAPACITY: usize = 512;

/// Which kind of host process is running.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RuntimeMode {
    Desktop,
    Server,
}

/// Capability flags exposed to the frontend so it can hide or disable
/// desktop-only actions when running under a headless server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeCapabilities {
    pub runtime_mode: RuntimeMode,
    pub is_docker: bool,
    pub supports_tray: bool,
    pub supports_auto_launch: bool,
    pub supports_keep_awake: bool,
    pub supports_mini_browser: bool,
    pub supports_window_zoom: bool,
    pub supports_wsl: bool,
    pub supports_local_folder_reveal: bool,
    pub supports_native_dialog: bool,
    pub supports_desktop_updater: bool,
    pub supports_local_cli_takeover: bool,
    pub default_hide_local_cli_tabs: bool,
    pub public_url: Option<String>,
    /// Server-side directory for `dialog.save()` export staging files. Desktop
    /// builds use native save dialogs and leave this `None`.
    #[serde(default)]
    pub export_staging_dir: Option<String>,
    pub app_version: String,
    pub os: String,
    pub arch: String,
}

impl RuntimeCapabilities {
    /// Capabilities for the native desktop application.
    pub fn desktop() -> Self {
        Self {
            runtime_mode: RuntimeMode::Desktop,
            is_docker: false,
            supports_tray: true,
            supports_auto_launch: true,
            supports_keep_awake: true,
            supports_mini_browser: true,
            supports_window_zoom: true,
            supports_wsl: cfg!(target_os = "windows"),
            supports_local_folder_reveal: true,
            supports_native_dialog: true,
            supports_desktop_updater: true,
            supports_local_cli_takeover: true,
            default_hide_local_cli_tabs: false,
            public_url: None,
            export_staging_dir: None,
            app_version: env!("CARGO_PKG_VERSION").to_string(),
            os: std::env::consts::OS.to_string(),
            arch: std::env::consts::ARCH.to_string(),
        }
    }
}

/// A serialized event published on the headless host event bus.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HostEvent {
    pub event: String,
    pub payload: serde_json::Value,
}

/// Fan-out event bus used by the headless host in place of Tauri's event system.
#[derive(Debug, Clone)]
pub struct EventBus {
    sender: broadcast::Sender<HostEvent>,
}

impl EventBus {
    pub fn new(capacity: usize) -> Self {
        let (sender, _) = broadcast::channel(capacity.max(1));
        Self { sender }
    }

    /// Serialize `payload` and publish an event. Serialization failures are
    /// returned; having no subscribers is not an error.
    pub fn publish<S: Serialize>(
        &self,
        event: impl Into<String>,
        payload: S,
    ) -> Result<(), String> {
        let event = event.into();
        let payload = serde_json::to_value(payload).map_err(|error| {
            format!("failed to serialize payload for host event `{event}`: {error}")
        })?;
        self.publish_value(event, payload);
        Ok(())
    }

    /// Publish an already serialized payload.
    pub fn publish_value(&self, event: impl Into<String>, payload: serde_json::Value) {
        let _ = self.sender.send(HostEvent {
            event: event.into(),
            payload,
        });
    }

    pub fn subscribe(&self) -> broadcast::Receiver<HostEvent> {
        self.sender.subscribe()
    }
}

impl Default for EventBus {
    fn default() -> Self {
        Self::new(EVENT_BUS_CAPACITY)
    }
}

/// Lightweight `tauri::AppHandle` replacement for headless builds.
///
/// The optional `R` type parameter mirrors `tauri::AppHandle<R>` so shared
/// helper code generic over `R: host::Runtime` compiles unchanged in both
/// builds. The runtime type is purely a type-level marker and carries no data.
pub struct HeadlessAppHandle<R = HeadlessRuntime> {
    inner: Arc<HeadlessAppInner>,
    runtime: PhantomData<fn() -> R>,
}

/// Marker runtime used by the headless [`HeadlessAppHandle`] default.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HeadlessRuntime;

/// Host runtime marker: `tauri::Runtime` on desktop, a local marker trait in
/// headless builds.
#[cfg(not(feature = "desktop"))]
pub trait Runtime: Send + Sync + 'static {}

#[cfg(not(feature = "desktop"))]
impl Runtime for HeadlessRuntime {}

impl<R> Clone for HeadlessAppHandle<R> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
            runtime: PhantomData,
        }
    }
}

struct HeadlessAppInner {
    states: RwLock<HashMap<TypeId, Arc<dyn Any + Send + Sync>>>,
    events: EventBus,
    data_dir: PathBuf,
    capabilities: RuntimeCapabilities,
}

impl HeadlessAppHandle<HeadlessRuntime> {
    pub fn new(data_dir: impl Into<PathBuf>, capabilities: RuntimeCapabilities) -> Self {
        Self {
            inner: Arc::new(HeadlessAppInner {
                states: RwLock::new(HashMap::new()),
                events: EventBus::new(EVENT_BUS_CAPACITY),
                data_dir: data_dir.into(),
                capabilities,
            }),
            runtime: PhantomData,
        }
    }
}

impl<R> HeadlessAppHandle<R> {
    /// Insert managed state. Returns `false` when state of this type is already
    /// managed, matching Tauri's `Manager::manage` contract.
    pub fn manage<T: Send + Sync + 'static>(&self, state: T) -> bool {
        let mut states = self
            .inner
            .states
            .write()
            .expect("headless state lock poisoned");
        if states.contains_key(&TypeId::of::<T>()) {
            return false;
        }
        states.insert(TypeId::of::<T>(), Arc::new(state));
        true
    }

    /// Borrow managed state, panicking when it was not registered.
    pub fn state<T: Send + Sync + 'static>(&self) -> HeadlessState<'_, T> {
        self.try_state::<T>()
            .unwrap_or_else(|| panic!("state not managed: {}", std::any::type_name::<T>()))
    }

    /// Borrow managed state if it was registered.
    pub fn try_state<T: Send + Sync + 'static>(&self) -> Option<HeadlessState<'_, T>> {
        let states = self
            .inner
            .states
            .read()
            .expect("headless state lock poisoned");
        let stored = states.get(&TypeId::of::<T>())?.clone();
        let value = stored
            .downcast::<T>()
            .ok()
            .expect("managed state type mismatch");
        Some(HeadlessState {
            value,
            marker: PhantomData,
        })
    }

    /// Mirror `tauri::Emitter::emit`: serialize the payload and publish it on
    /// the event bus.
    pub fn emit<S: Serialize + Clone>(&self, event: &str, payload: S) -> Result<(), String> {
        let serialized = serde_json::to_value(&payload).map_err(|error| {
            format!("failed to serialize payload for host event `{event}`: {error}")
        })?;
        self.inner.events.publish_value(event, serialized);
        Ok(())
    }

    pub fn path(&self) -> HeadlessPathResolver {
        HeadlessPathResolver {
            data_dir: self.inner.data_dir.clone(),
        }
    }

    pub fn event_bus(&self) -> &EventBus {
        &self.inner.events
    }

    pub fn capabilities(&self) -> &RuntimeCapabilities {
        &self.inner.capabilities
    }

    pub fn data_dir(&self) -> &Path {
        &self.inner.data_dir
    }
}


/// Borrowed managed state with `tauri::State<'a, T>`-compatible semantics.
pub struct HeadlessState<'a, T> {
    value: Arc<T>,
    marker: PhantomData<&'a T>,
}

impl<T> HeadlessState<'_, T> {
    pub fn inner(&self) -> &T {
        &self.value
    }
}

impl<T> Clone for HeadlessState<'_, T> {
    fn clone(&self) -> Self {
        Self {
            value: Arc::clone(&self.value),
            marker: PhantomData,
        }
    }
}

impl<T> Deref for HeadlessState<'_, T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.value
    }
}

/// Minimal path resolver returned by [`HeadlessAppHandle::path`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeadlessPathResolver {
    data_dir: PathBuf,
}

impl HeadlessPathResolver {
    pub fn app_data_dir(&self) -> Result<PathBuf, String> {
        Ok(self.data_dir.clone())
    }
}

#[cfg(feature = "desktop")]
pub use tauri::Runtime;

#[cfg(feature = "desktop")]
pub type DefaultRuntime = tauri::Wry;

#[cfg(not(feature = "desktop"))]
pub type DefaultRuntime = HeadlessRuntime;

#[cfg(feature = "desktop")]
pub type AppHandle<R = tauri::Wry> = tauri::AppHandle<R>;

#[cfg(feature = "desktop")]
pub type State<'a, T> = tauri::State<'a, T>;

#[cfg(feature = "desktop")]
pub use tauri::{async_runtime, Emitter, Manager};

#[cfg(not(feature = "desktop"))]
pub type AppHandle<R = HeadlessRuntime> = HeadlessAppHandle<R>;

#[cfg(not(feature = "desktop"))]
pub type State<'a, T> = HeadlessState<'a, T>;

/// Headless counterpart of `tauri::Emitter`.
#[cfg(not(feature = "desktop"))]
pub trait Emitter {
    fn emit<S: Serialize + Clone>(&self, event: &str, payload: S) -> Result<(), String>;
}

#[cfg(not(feature = "desktop"))]
impl<R> Emitter for HeadlessAppHandle<R> {
    fn emit<S: Serialize + Clone>(&self, event: &str, payload: S) -> Result<(), String> {
        HeadlessAppHandle::emit(self, event, payload)
    }
}

#[cfg(not(feature = "desktop"))]
impl<T: Emitter + ?Sized> Emitter for &T {
    fn emit<S: Serialize + Clone>(&self, event: &str, payload: S) -> Result<(), String> {
        (**self).emit(event, payload)
    }
}

/// Headless counterpart of `tauri::Manager`.
#[cfg(not(feature = "desktop"))]
pub trait Manager {
    fn manage<T: Send + Sync + 'static>(&self, state: T) -> bool;
    fn state<T: Send + Sync + 'static>(&self) -> HeadlessState<'_, T>;
    fn try_state<T: Send + Sync + 'static>(&self) -> Option<HeadlessState<'_, T>>;
    fn path(&self) -> HeadlessPathResolver;
}

#[cfg(not(feature = "desktop"))]
impl<R> Manager for HeadlessAppHandle<R> {
    fn manage<T: Send + Sync + 'static>(&self, state: T) -> bool {
        HeadlessAppHandle::manage(self, state)
    }

    fn state<T: Send + Sync + 'static>(&self) -> HeadlessState<'_, T> {
        HeadlessAppHandle::state(self)
    }

    fn try_state<T: Send + Sync + 'static>(&self) -> Option<HeadlessState<'_, T>> {
        HeadlessAppHandle::try_state(self)
    }

    fn path(&self) -> HeadlessPathResolver {
        HeadlessAppHandle::path(self)
    }
}

#[cfg(not(feature = "desktop"))]
impl<T: Manager + ?Sized> Manager for &T {
    fn manage<U: Send + Sync + 'static>(&self, state: U) -> bool {
        (**self).manage(state)
    }

    fn state<U: Send + Sync + 'static>(&self) -> HeadlessState<'_, U> {
        (**self).state::<U>()
    }

    fn try_state<U: Send + Sync + 'static>(&self) -> Option<HeadlessState<'_, U>> {
        (**self).try_state::<U>()
    }

    fn path(&self) -> HeadlessPathResolver {
        (**self).path()
    }
}

/// Headless `async_runtime` backed directly by Tokio.
#[cfg(not(feature = "desktop"))]
pub mod async_runtime {
    use std::future::Future;
    use std::sync::LazyLock;

    pub use tokio::task::JoinHandle;

    /// Process-wide runtime shared by every headless `spawn`/`spawn_blocking`/`block_on`
    /// call, mirroring Tauri's global `async_runtime`. Keeping it alive between calls
    /// preserves background tasks (for example middleware workers) and their channels.
    static RUNTIME: LazyLock<tokio::runtime::Runtime> = LazyLock::new(|| {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .thread_name("ai-toolbox-headless")
            .build()
            .expect("failed to build headless async runtime")
    });

    pub fn spawn<F>(future: F) -> JoinHandle<F::Output>
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        // Prefer the caller's Tokio runtime when one is active. The server
        // binary owns its own runtime and gateway sockets/resources must stay
        // on the runtime that created them; callers outside async contexts
        // still fall back to the process-wide headless runtime.
        match tokio::runtime::Handle::try_current() {
            Ok(handle) => handle.spawn(future),
            Err(_) => RUNTIME.spawn(future),
        }
    }

    pub fn spawn_blocking<F, R>(function: F) -> JoinHandle<R>
    where
        F: FnOnce() -> R + Send + 'static,
        R: Send + 'static,
    {
        RUNTIME.spawn_blocking(function)
    }

    pub fn block_on<F: Future>(future: F) -> F::Output {
        match tokio::runtime::Handle::try_current() {
            Ok(handle) => handle.block_on(future),
            Err(_) => RUNTIME.block_on(future),
        }
    }
}

#[cfg(feature = "desktop")]
fn current_runtime_capabilities(_app: &AppHandle) -> RuntimeCapabilities {
    RuntimeCapabilities::desktop()
}

#[cfg(not(feature = "desktop"))]
fn current_runtime_capabilities(app: &AppHandle) -> RuntimeCapabilities {
    app.capabilities().clone()
}

/// Return the runtime capability flags for the current host.
#[ai_toolbox_rpc_macros::command]
pub fn get_runtime_capabilities(app: crate::host::AppHandle) -> RuntimeCapabilities {
    current_runtime_capabilities(&app)
}

// ---------------------------------------------------------------------------
// Cross-platform host hooks used by shared business modules
// ---------------------------------------------------------------------------

/// Refresh the tray menu after a configuration change.
///
/// Desktop rebuilds the native tray menu; headless builds have no tray, so
/// this is a no-op.
pub async fn refresh_tray_menu<R: Runtime>(app: &AppHandle<R>) -> Result<(), String> {
    #[cfg(feature = "desktop")]
    {
        crate::tray::refresh_tray_menus(app).await
    }
    #[cfg(not(feature = "desktop"))]
    {
        let _ = app;
        Ok(())
    }
}

/// Refresh the tray usage line when its persisted range or data changed.
pub async fn refresh_tray_usage<R: Runtime>(app: &AppHandle<R>) -> Result<(), String> {
    #[cfg(feature = "desktop")]
    {
        crate::tray::refresh_tray_usage_if_changed(app).await
    }
    #[cfg(not(feature = "desktop"))]
    {
        let _ = app;
        Ok(())
    }
}

/// Open a URL in the user's browser.
///
/// Headless hosts publish a `host-open-url` event so the web shell can open
/// the link in the browser on the client side.
pub fn open_external_url<R: Runtime>(app: &AppHandle<R>, url: &str) -> Result<(), String> {
    #[cfg(feature = "desktop")]
    {
        let _ = app;
        tauri_plugin_opener::open_url(url, None::<&str>)
            .map_err(|error| format!("Failed to open URL: {error}"))
    }
    #[cfg(not(feature = "desktop"))]
    {
        app.event_bus()
            .publish("host-open-url", serde_json::json!({ "url": url }))
            .map(|_| ())
    }
}

/// Show a desktop notification. Headless hosts publish a `host-notification`
/// event on the event bus instead of touching a desktop notification daemon.
pub fn send_notification<R: Runtime>(
    app: &AppHandle<R>,
    title: &str,
    body: &str,
) -> Result<(), String> {
    #[cfg(feature = "desktop")]
    {
        use tauri_plugin_notification::NotificationExt;
        app.notification()
            .builder()
            .title(title)
            .body(body)
            .show()
            .map_err(|error| format!("Desktop notification failed: {error}"))
    }
    #[cfg(not(feature = "desktop"))]
    {
        app.event_bus()
            .publish(
                "host-notification",
                serde_json::json!({ "title": title, "body": body }),
            )
            .map(|_| ())
    }
}

/// File-backed encrypted credential store for the current data directory.
/// Headless builds use this in place of the OS keyring.
pub fn file_credential_store() -> FileCredentialStore {
    FileCredentialStore::new(crate::app_paths::resolved_data_dir())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn desktop_capabilities_use_camel_case_and_desktop_values() {
        let capabilities = RuntimeCapabilities::desktop();
        assert_eq!(capabilities.runtime_mode, RuntimeMode::Desktop);
        assert!(!capabilities.is_docker);
        assert!(capabilities.supports_tray);
        assert!(capabilities.supports_auto_launch);
        assert!(capabilities.supports_keep_awake);
        assert!(capabilities.supports_mini_browser);
        assert!(capabilities.supports_window_zoom);
        assert!(capabilities.supports_local_folder_reveal);
        assert!(capabilities.supports_native_dialog);
        assert!(capabilities.supports_desktop_updater);
        assert!(capabilities.supports_local_cli_takeover);
        assert!(!capabilities.default_hide_local_cli_tabs);
        assert_eq!(capabilities.public_url, None);
        assert_eq!(capabilities.export_staging_dir, None);
        assert_eq!(capabilities.app_version, env!("CARGO_PKG_VERSION"));

        let value = serde_json::to_value(&capabilities).unwrap();
        assert_eq!(value["runtimeMode"], json!("desktop"));
        assert_eq!(value["isDocker"], json!(false));
        assert_eq!(value["supportsTray"], json!(true));
        assert_eq!(value["supportsWindowZoom"], json!(true));
        assert_eq!(value["supportsWsl"], json!(cfg!(target_os = "windows")));
        assert_eq!(value["publicUrl"], serde_json::Value::Null);
        assert_eq!(value["exportStagingDir"], serde_json::Value::Null);
        assert_eq!(value["os"], json!(std::env::consts::OS));
        assert_eq!(value["arch"], json!(std::env::consts::ARCH));
    }

    #[test]
    fn headless_handle_manages_state_and_paths() {
        struct Counter(i64);

        let data_dir = PathBuf::from("test-data-dir");
        let mut capabilities = RuntimeCapabilities::desktop();
        capabilities.runtime_mode = RuntimeMode::Server;
        let handle = HeadlessAppHandle::new(&data_dir, capabilities.clone());

        assert!(handle.manage(Counter(7)));
        assert!(!handle.manage(Counter(9)));

        let state = handle.state::<Counter>();
        assert_eq!(state.inner().0, 7);
        assert_eq!(state.0, 7);
        assert_eq!(state.clone().0, 7);
        assert!(handle.try_state::<String>().is_none());

        let cloned = handle.clone();
        assert_eq!(cloned.state::<Counter>().0, 7);

        assert_eq!(handle.path().app_data_dir().unwrap(), data_dir);
        assert_eq!(handle.data_dir(), data_dir.as_path());
        assert_eq!(handle.capabilities(), &capabilities);
        assert_eq!(cloned.capabilities().runtime_mode, RuntimeMode::Server);
    }

    #[tokio::test]
    async fn event_bus_publishes_and_emit_serializes_payloads() {
        let handle = HeadlessAppHandle::new(
            PathBuf::from("test-data-dir"),
            RuntimeCapabilities::desktop(),
        );
        let mut receiver = handle.event_bus().subscribe();

        handle
            .emit("settings-changed", json!({ "section": "gateway" }))
            .unwrap();
        let event = receiver.recv().await.unwrap();
        assert_eq!(event.event, "settings-changed");
        assert_eq!(event.payload, json!({ "section": "gateway" }));

        handle.event_bus().publish("tick", 3).unwrap();
        let event = receiver.recv().await.unwrap();
        assert_eq!(event.event, "tick");
        assert_eq!(event.payload, json!(3));

        // Publishing with no subscribers is not an error.
        let empty_bus = EventBus::default();
        empty_bus.publish_value("orphan", json!(null));
        let mut late_receiver = empty_bus.subscribe();
        empty_bus.publish("late", "payload").unwrap();
        let event = late_receiver.recv().await.unwrap();
        assert_eq!(event.event, "late");
        assert_eq!(event.payload, json!("payload"));
    }

    #[cfg(not(feature = "desktop"))]
    #[tokio::test]
    async fn headless_handle_emitter_trait_delegates() {
        fn emit_via_trait<T: Emitter>(emitter: &T) -> Result<(), String> {
            emitter.emit("from-trait", 42)
        }

        let handle = HeadlessAppHandle::new(
            PathBuf::from("test-data-dir"),
            RuntimeCapabilities::desktop(),
        );
        let mut receiver = handle.event_bus().subscribe();
        emit_via_trait(&handle).unwrap();
        let event = receiver.recv().await.unwrap();
        assert_eq!(event.event, "from-trait");
        assert_eq!(event.payload, json!(42));
    }

    #[test]
    fn desktop_capabilities_preserve_desktop_invariants() {
        let capabilities = RuntimeCapabilities::desktop();
        assert_eq!(capabilities.runtime_mode, RuntimeMode::Desktop);
        assert!(
            !capabilities.default_hide_local_cli_tabs,
            "desktop must keep local CLI tabs visible by default"
        );
        assert!(capabilities.supports_tray, "desktop must keep the tray");
        assert!(
            capabilities.supports_window_zoom,
            "desktop must keep window zoom support"
        );
        assert!(
            capabilities.supports_local_cli_takeover,
            "desktop must keep local CLI takeover"
        );
        assert!(
            capabilities.supports_desktop_updater,
            "desktop must keep the in-app updater"
        );
        assert_eq!(
            capabilities.export_staging_dir, None,
            "desktop uses native save dialogs instead of an export staging dir"
        );
        assert!(
            !crate::coding::proxy_gateway::server_fail_closed_enabled(),
            "server fail-closed mode must stay off by default in desktop builds"
        );
    }
}
