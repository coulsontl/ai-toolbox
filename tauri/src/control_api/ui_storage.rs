//! Frontend `localStorage` bridge for the control plane.
//!
//! The loopback HTTP server cannot touch the webview's `localStorage` itself.
//! Each `/v1/ui/storage*` request is parked in a oneshot channel on
//! [`UiStorageHub`] and broadcast to the desktop frontend through
//! [`UI_STORAGE_REQUEST_EVENT`]; the frontend executes the operation on the
//! page and resolves the pending request with `control_api_resolve_ui_storage`.
//! A timeout or a closed channel maps to `503 ui_unavailable` so the CLI can
//! tell "the page is not open" apart from a failed operation.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::oneshot;

use crate::host::{AppHandle, Emitter};

use super::error::{ApiError, ApiResult};

pub const UI_STORAGE_REQUEST_EVENT: &str = "control-api-ui-storage-request";
pub const UI_STORAGE_TIMEOUT_SECS: u64 = 5;
pub const MAX_UI_STORAGE_VALUE_BYTES: usize = 1_048_576;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UiStorageOp {
    List,
    Get,
    Set,
    Delete,
    Clear,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UiStorageRequest {
    pub request_id: String,
    pub op: UiStorageOp,
    pub key: Option<String>,
    pub value: Option<String>,
    pub prefix: Option<String>,
    pub keys_only: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UiStorageReply {
    pub ok: bool,
    pub data: Option<Value>,
    pub error: Option<String>,
}

#[derive(Default)]
pub struct UiStorageHub {
    pending: Mutex<HashMap<String, oneshot::Sender<UiStorageReply>>>,
    next_id: AtomicU64,
}

impl UiStorageHub {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn next_request_id(&self) -> String {
        let sequence = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        format!("ui-storage-{}-{sequence}", std::process::id())
    }

    /// Registers a pending request and returns the request id + receiver.
    pub fn register(&self) -> (String, oneshot::Receiver<UiStorageReply>) {
        let request_id = self.next_request_id();
        let (sender, receiver) = oneshot::channel();
        if let Ok(mut guard) = self.pending.lock() {
            guard.insert(request_id.clone(), sender);
        }
        (request_id, receiver)
    }

    /// Resolves a pending request. Returns false when the id is unknown (for
    /// example after a timeout), so the command can report a stale reply.
    pub fn resolve(&self, request_id: &str, reply: UiStorageReply) -> bool {
        let pending = self
            .pending
            .lock()
            .ok()
            .and_then(|mut guard| guard.remove(request_id));
        match pending {
            Some(sender) => sender.send(reply).is_ok(),
            None => false,
        }
    }

    /// Drops a pending request so the waiting handler observes a closed channel.
    pub fn remove(&self, request_id: &str) -> bool {
        self.pending
            .lock()
            .ok()
            .and_then(|mut guard| guard.remove(request_id))
            .is_some()
    }

    /// Rejects every parked request so HTTP handlers unblock when the control
    /// API stops. Returns how many requests were cancelled.
    pub fn cancel_all(&self) -> usize {
        let pending = self
            .pending
            .lock()
            .map(|mut guard| guard.drain().map(|(_, sender)| sender).collect::<Vec<_>>())
            .unwrap_or_default();
        let count = pending.len();
        for sender in pending {
            let _ = sender.send(UiStorageReply {
                ok: false,
                data: None,
                error: Some("control_api_stopped".to_string()),
            });
        }
        count
    }

    pub fn pending_count(&self) -> usize {
        self.pending
            .lock()
            .map(|guard| guard.len())
            .unwrap_or(0)
    }
}

fn ui_unavailable(message: impl Into<String>) -> ApiError {
    ApiError::new(503, "ui_unavailable", message)
}

/// Emits one storage request to the frontend and waits for its reply.
pub async fn request_ui_storage<R: crate::host::Runtime>(
    app: &AppHandle<R>,
    hub: &UiStorageHub,
    op: UiStorageOp,
    key: Option<String>,
    value: Option<String>,
    prefix: Option<String>,
    keys_only: bool,
    timeout: Duration,
) -> ApiResult<Value> {
    let (request_id, receiver) = hub.register();
    let request = UiStorageRequest {
        request_id: request_id.clone(),
        op,
        key,
        value,
        prefix,
        keys_only,
    };
    if let Err(error) = app.emit(UI_STORAGE_REQUEST_EVENT, &request) {
        hub.remove(&request_id);
        return Err(ui_unavailable(format!(
            "Failed to dispatch the UI storage request to the frontend: {error}"
        )));
    }
    await_ui_storage_reply(hub, &request_id, receiver, timeout).await
}

async fn await_ui_storage_reply(
    hub: &UiStorageHub,
    request_id: &str,
    receiver: oneshot::Receiver<UiStorageReply>,
    timeout: Duration,
) -> ApiResult<Value> {
    match tokio::time::timeout(timeout, receiver).await {
        Ok(Ok(reply)) => {
            if reply.ok {
                Ok(reply.data.unwrap_or_else(|| json!({})))
            } else {
                Err(ApiError::internal(
                    reply
                        .error
                        .unwrap_or_else(|| "UI storage operation failed".to_string()),
                ))
            }
        }
        Ok(Err(_)) => {
            hub.remove(request_id);
            Err(ui_unavailable("UI storage bridge closed before replying"))
        }
        Err(_) => {
            hub.remove(request_id);
            Err(ui_unavailable(
                "Frontend page is not open or did not respond in time; open the AI Toolbox window/panel to access localStorage",
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn reply_ok(data: Value) -> UiStorageReply {
        UiStorageReply {
            ok: true,
            data: Some(data),
            error: None,
        }
    }

    #[test]
    fn hub_register_and_resolve_deliver_the_reply_exactly_once() {
        let hub = UiStorageHub::new();
        let (request_id, mut receiver) = hub.register();
        assert!(
            request_id.starts_with(&format!("ui-storage-{}-", std::process::id())),
            "{request_id}"
        );
        assert_eq!(hub.pending_count(), 1);

        let reply = reply_ok(json!({ "count": 0 }));
        assert!(hub.resolve(&request_id, reply.clone()));
        assert_eq!(receiver.try_recv().unwrap(), reply);
        assert!(!hub.resolve(&request_id, reply));
        assert_eq!(hub.pending_count(), 0);
    }

    #[test]
    fn hub_request_ids_are_unique_and_prefixed() {
        let hub = UiStorageHub::new();
        let first = hub.next_request_id();
        let second = hub.next_request_id();
        assert_ne!(first, second);
        let prefix = format!("ui-storage-{}-", std::process::id());
        assert!(first.starts_with(&prefix), "{first}");
        assert!(second.starts_with(&prefix), "{second}");
    }

    #[test]
    fn hub_remove_drops_the_pending_sender_and_reports_whether_it_existed() {
        let hub = UiStorageHub::new();
        let (request_id, mut receiver) = hub.register();
        assert!(hub.remove(&request_id));
        assert!(!hub.remove(&request_id));
        assert_eq!(
            receiver.try_recv(),
            Err(oneshot::error::TryRecvError::Closed)
        );
    }

    #[test]
    fn hub_cancel_all_rejects_pending_requests_with_stopped_error() {
        let hub = UiStorageHub::new();
        let (first_id, mut first_receiver) = hub.register();
        let (second_id, mut second_receiver) = hub.register();
        assert_eq!(hub.cancel_all(), 2);
        assert_eq!(hub.pending_count(), 0);

        for receiver in [&mut first_receiver, &mut second_receiver] {
            let reply = receiver.try_recv().expect("cancelled reply");
            assert!(!reply.ok);
            assert_eq!(reply.data, None);
            assert_eq!(reply.error.as_deref(), Some("control_api_stopped"));
        }
        assert!(!hub.resolve(&first_id, reply_ok(json!({}))));
        assert!(!hub.resolve(&second_id, reply_ok(json!({}))));
    }

    #[test]
    fn json_contract_uses_camel_case_fields_and_snake_case_ops() {
        let request = UiStorageRequest {
            request_id: "ui-storage-1-1".to_string(),
            op: UiStorageOp::Set,
            key: Some("k".to_string()),
            value: Some("v".to_string()),
            prefix: None,
            keys_only: true,
        };
        assert_eq!(
            serde_json::to_value(&request).unwrap(),
            json!({
                "requestId": "ui-storage-1-1",
                "op": "set",
                "key": "k",
                "value": "v",
                "prefix": null,
                "keysOnly": true,
            })
        );

        for (op, expected) in [
            (UiStorageOp::List, "list"),
            (UiStorageOp::Get, "get"),
            (UiStorageOp::Set, "set"),
            (UiStorageOp::Delete, "delete"),
            (UiStorageOp::Clear, "clear"),
        ] {
            assert_eq!(serde_json::to_value(op).unwrap(), json!(expected));
        }

        let reply: UiStorageReply = serde_json::from_value(json!({
            "ok": true,
            "data": { "exists": false }
        }))
        .unwrap();
        assert!(reply.ok);
        assert_eq!(reply.data, Some(json!({ "exists": false })));
        assert_eq!(reply.error, None);

        let failure: UiStorageReply = serde_json::from_value(json!({
            "ok": false,
            "error": "localStorage is unavailable"
        }))
        .unwrap();
        assert!(!failure.ok);
        assert_eq!(failure.data, None);
        assert_eq!(failure.error.as_deref(), Some("localStorage is unavailable"));
    }

    #[tokio::test]
    async fn await_reply_returns_data_or_empty_object_on_success() {
        let hub = UiStorageHub::new();
        let (request_id, receiver) = hub.register();
        assert!(hub.resolve(&request_id, reply_ok(json!({ "count": 2 }))));
        let value = await_ui_storage_reply(&hub, &request_id, receiver, Duration::from_secs(1))
            .await
            .unwrap();
        assert_eq!(value, json!({ "count": 2 }));

        let (request_id, receiver) = hub.register();
        assert!(hub.resolve(
            &request_id,
            UiStorageReply {
                ok: true,
                data: None,
                error: None,
            }
        ));
        let value = await_ui_storage_reply(&hub, &request_id, receiver, Duration::from_secs(1))
            .await
            .unwrap();
        assert_eq!(value, json!({}));
    }

    #[tokio::test]
    async fn await_reply_maps_frontend_errors_to_500() {
        let hub = UiStorageHub::new();
        let (request_id, receiver) = hub.register();
        assert!(hub.resolve(
            &request_id,
            UiStorageReply {
                ok: false,
                data: None,
                error: Some("QuotaExceededError".to_string()),
            }
        ));
        let error = await_ui_storage_reply(&hub, &request_id, receiver, Duration::from_secs(1))
            .await
            .unwrap_err();
        assert_eq!(error.status, 500);
        assert_eq!(error.code, "internal_error");
        assert_eq!(error.message, "QuotaExceededError");

        let (request_id, receiver) = hub.register();
        assert!(hub.resolve(
            &request_id,
            UiStorageReply {
                ok: false,
                data: None,
                error: None,
            }
        ));
        let error = await_ui_storage_reply(&hub, &request_id, receiver, Duration::from_secs(1))
            .await
            .unwrap_err();
        assert_eq!(error.status, 500);
        assert_eq!(error.message, "UI storage operation failed");
    }

    #[tokio::test]
    async fn await_reply_maps_closed_channel_and_timeout_to_503() {
        let hub = UiStorageHub::new();
        let (request_id, receiver) = hub.register();
        assert!(hub.remove(&request_id));
        let error = await_ui_storage_reply(&hub, &request_id, receiver, Duration::from_secs(1))
            .await
            .unwrap_err();
        assert_eq!(error.status, 503);
        assert_eq!(error.code, "ui_unavailable");

        let (request_id, receiver) = hub.register();
        let error = await_ui_storage_reply(&hub, &request_id, receiver, Duration::from_millis(20))
            .await
            .unwrap_err();
        assert_eq!(error.status, 503);
        assert_eq!(error.code, "ui_unavailable");
        assert_eq!(
            error.message,
            "Frontend page is not open or did not respond in time; open the AI Toolbox window/panel to access localStorage"
        );
        assert_eq!(hub.pending_count(), 0);
    }

    #[cfg(feature = "desktop")]
    mod desktop {
        use super::*;
        use std::sync::{Arc, Mutex as StdMutex};
        use tauri::Listener;

        #[tokio::test]
        async fn request_ui_storage_emits_request_event_and_resolves_reply() {
            let app = tauri::test::mock_app();
            let handle = app.handle().clone();
            let hub = Arc::new(UiStorageHub::new());
            let listener_hub = Arc::clone(&hub);
            let captured = Arc::new(StdMutex::new(Vec::<Value>::new()));
            let captured_for_listener = Arc::clone(&captured);

            let _listener = handle.listen(UI_STORAGE_REQUEST_EVENT, move |event| {
                let payload: Value =
                    serde_json::from_str(event.payload()).expect("request payload");
                captured_for_listener.lock().unwrap().push(payload.clone());
                let request_id = payload["requestId"]
                    .as_str()
                    .expect("requestId")
                    .to_string();
                assert!(listener_hub.resolve(
                    &request_id,
                    UiStorageReply {
                        ok: true,
                        data: Some(json!({ "count": 1, "items": [] })),
                        error: None,
                    },
                ));
            });

            let result = request_ui_storage(
                &handle,
                &hub,
                UiStorageOp::List,
                None,
                None,
                Some("app:".to_string()),
                true,
                Duration::from_secs(1),
            )
            .await
            .expect("list result");

            assert_eq!(result, json!({ "count": 1, "items": [] }));
            assert_eq!(hub.pending_count(), 0);
            let captured = captured.lock().unwrap();
            assert_eq!(captured.len(), 1);
            assert_eq!(captured[0]["op"], "list");
            assert_eq!(captured[0]["prefix"], "app:");
            assert_eq!(captured[0]["keysOnly"], true);
            assert_eq!(captured[0]["key"], Value::Null);
            assert_eq!(captured[0]["value"], Value::Null);
            assert!(captured[0]["requestId"]
                .as_str()
                .unwrap()
                .starts_with("ui-storage-"));
        }

        #[tokio::test]
        async fn request_ui_storage_times_out_when_no_frontend_answers() {
            let app = tauri::test::mock_app();
            let hub = UiStorageHub::new();
            let error = request_ui_storage(
                app.handle(),
                &hub,
                UiStorageOp::Get,
                Some("missing".to_string()),
                None,
                None,
                false,
                Duration::from_millis(20),
            )
            .await
            .unwrap_err();
            assert_eq!(error.status, 503);
            assert_eq!(error.code, "ui_unavailable");
            assert!(error.message.contains("Frontend page is not open"));
            assert_eq!(hub.pending_count(), 0);
        }
    }
}
