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
    pub supports_wsl: bool,
    pub supports_local_folder_reveal: bool,
    pub supports_native_dialog: bool,
    pub supports_desktop_updater: bool,
    pub supports_local_cli_takeover: bool,
    pub default_hide_local_cli_tabs: bool,
    pub public_url: Option<String>,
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
            supports_wsl: cfg!(target_os = "windows"),
            supports_local_folder_reveal: true,
            supports_native_dialog: true,
            supports_desktop_updater: true,
            supports_local_cli_takeover: true,
            default_hide_local_cli_tabs: false,
            public_url: None,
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
#[derive(Clone)]
pub struct HeadlessAppHandle {
    inner: Arc<HeadlessAppInner>,
}

struct HeadlessAppInner {
    states: RwLock<HashMap<TypeId, Arc<dyn Any + Send + Sync>>>,
    events: EventBus,
    data_dir: PathBuf,
    capabilities: RuntimeCapabilities,
}

impl HeadlessAppHandle {
    pub fn new(data_dir: impl Into<PathBuf>, capabilities: RuntimeCapabilities) -> Self {
        Self {
            inner: Arc::new(HeadlessAppInner {
                states: RwLock::new(HashMap::new()),
                events: EventBus::new(EVENT_BUS_CAPACITY),
                data_dir: data_dir.into(),
                capabilities,
            }),
        }
    }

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
pub type AppHandle = tauri::AppHandle<tauri::Wry>;

#[cfg(feature = "desktop")]
pub type State<'a, T> = tauri::State<'a, T>;

#[cfg(feature = "desktop")]
pub use tauri::{async_runtime, Emitter, Manager};

#[cfg(not(feature = "desktop"))]
pub type AppHandle = HeadlessAppHandle;

#[cfg(not(feature = "desktop"))]
pub type State<'a, T> = HeadlessState<'a, T>;

/// Headless counterpart of `tauri::Emitter`.
#[cfg(not(feature = "desktop"))]
pub trait Emitter {
    fn emit<S: Serialize + Clone>(&self, event: &str, payload: S) -> Result<(), String>;
}

#[cfg(not(feature = "desktop"))]
impl Emitter for HeadlessAppHandle {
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
impl Manager for HeadlessAppHandle {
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

    pub use tokio::task::JoinHandle;

    pub fn spawn<F>(future: F) -> JoinHandle<F::Output>
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        tokio::spawn(future)
    }

    pub fn spawn_blocking<F, R>(function: F) -> JoinHandle<R>
    where
        F: FnOnce() -> R + Send + 'static,
        R: Send + 'static,
    {
        tokio::task::spawn_blocking(function)
    }

    pub fn block_on<F: Future>(future: F) -> F::Output {
        match tokio::runtime::Handle::try_current() {
            Ok(handle) => handle.block_on(future),
            Err(_) => tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .expect("failed to build headless async runtime")
                .block_on(future),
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
        assert!(capabilities.supports_local_folder_reveal);
        assert!(capabilities.supports_native_dialog);
        assert!(capabilities.supports_desktop_updater);
        assert!(capabilities.supports_local_cli_takeover);
        assert!(!capabilities.default_hide_local_cli_tabs);
        assert_eq!(capabilities.public_url, None);
        assert_eq!(capabilities.app_version, env!("CARGO_PKG_VERSION"));

        let value = serde_json::to_value(&capabilities).unwrap();
        assert_eq!(value["runtimeMode"], json!("desktop"));
        assert_eq!(value["isDocker"], json!(false));
        assert_eq!(value["supportsTray"], json!(true));
        assert_eq!(value["supportsWsl"], json!(cfg!(target_os = "windows")));
        assert_eq!(value["publicUrl"], serde_json::Value::Null);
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
}
