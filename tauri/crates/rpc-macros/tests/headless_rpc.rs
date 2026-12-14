//! Integration tests for the generated headless `__rpc_*` bridge functions.
//!
//! These tests define a minimal mock `crate::host` (the expansion always refers
//! to `crate::host::AppHandle`, `crate::host::Manager` and `crate::host::State`)
//! and invoke the generated helpers with real JSON payloads.

#![cfg(all(feature = "headless", not(feature = "desktop")))]

use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::marker::PhantomData;
use std::ops::Deref;
use std::sync::{Arc, RwLock};

use serde_json::json;

mod host {
    use super::*;

    #[derive(Clone)]
    pub struct AppHandle {
        inner: Arc<Inner>,
    }

    struct Inner {
        states: RwLock<HashMap<TypeId, Arc<dyn Any + Send + Sync>>>,
    }

    impl AppHandle {
        pub fn new() -> Self {
            Self {
                inner: Arc::new(Inner {
                    states: RwLock::new(HashMap::new()),
                }),
            }
        }

        pub fn manage<T: Send + Sync + 'static>(&self, state: T) -> bool {
            let mut states = self.inner.states.write().expect("states lock");
            if states.contains_key(&TypeId::of::<T>()) {
                return false;
            }
            states.insert(TypeId::of::<T>(), Arc::new(state));
            true
        }
    }

    pub trait Manager {
        fn state<T: Send + Sync + 'static>(&self) -> State<'_, T>;
    }

    impl Manager for AppHandle {
        fn state<T: Send + Sync + 'static>(&self) -> State<'_, T> {
            let states = self.inner.states.read().expect("states lock");
            let stored = states
                .get(&TypeId::of::<T>())
                .cloned()
                .expect("state not managed");
            let value = stored.downcast::<T>().ok().expect("state type mismatch");
            State {
                value,
                marker: PhantomData,
            }
        }
    }

    pub struct State<'a, T> {
        value: Arc<T>,
        marker: PhantomData<&'a T>,
    }

    impl<T> State<'_, T> {
        pub fn inner(&self) -> &T {
            &self.value
        }
    }

    impl<T> Deref for State<'_, T> {
        type Target = T;

        fn deref(&self) -> &Self::Target {
            &self.value
        }
    }
}

use host::State;

struct Counter {
    value: i64,
}

#[derive(Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Greeting {
    message_text: String,
}

fn app_with_counter() -> host::AppHandle {
    let app = host::AppHandle::new();
    assert!(app.manage(Counter { value: 37 }));
    app
}

#[ai_toolbox_rpc_macros::command]
fn greet(display_name: String, repeat_count: Option<u32>) -> Result<Greeting, String> {
    let repeat_count = repeat_count.unwrap_or(1);
    Ok(Greeting {
        message_text: format!("{display_name}:{repeat_count}"),
    })
}

#[ai_toolbox_rpc_macros::command(rename_all = "snake_case")]
fn snake_command(user_name: String, optional_flag: Option<bool>) -> String {
    format!("{user_name}:{}", optional_flag.unwrap_or(false))
}

#[ai_toolbox_rpc_macros::command]
fn read_counter(counter_state: crate::host::State<'_, Counter>, delta: i64) -> Result<i64, String> {
    Ok(counter_state.value + delta)
}

#[ai_toolbox_rpc_macros::command]
async fn read_counter_async(state: State<'_, Counter>) -> Result<i64, String> {
    tokio::task::yield_now().await;
    Ok(state.inner().value)
}

#[ai_toolbox_rpc_macros::command]
fn inspect_handle(app: crate::host::AppHandle, state: crate::host::State<'_, Counter>) -> i64 {
    let cloned = app.clone();
    let from_clone = crate::host::Manager::state::<Counter>(&cloned)
        .inner()
        .value;
    state.value + from_clone
}

#[ai_toolbox_rpc_macros::command]
async fn add_async(left: i64, right: i64) -> i64 {
    tokio::task::yield_now().await;
    left + right
}

#[ai_toolbox_rpc_macros::command]
fn no_return() {}

#[ai_toolbox_rpc_macros::command]
fn direct_option(flag: bool) -> Option<String> {
    flag.then(|| "on".to_string())
}

#[ai_toolbox_rpc_macros::command]
fn result_unit() -> Result<(), String> {
    Ok(())
}

#[ai_toolbox_rpc_macros::command]
fn result_err() -> Result<String, String> {
    Err("boom".to_string())
}

struct CustomError;

impl std::fmt::Display for CustomError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "custom failure")
    }
}

#[ai_toolbox_rpc_macros::command]
fn result_custom_error() -> Result<(), CustomError> {
    Err(CustomError)
}

#[ai_toolbox_rpc_macros::command]
fn echo_value(input: serde_json::Value) -> serde_json::Value {
    input
}

#[tokio::test]
async fn camel_case_arguments_and_result_serialization() {
    let app = app_with_counter();

    let value = __rpc_greet(&app, json!({ "displayName": "Ada", "repeatCount": 2 }))
        .await
        .expect("camelCase call succeeds");
    let greeting: Greeting = serde_json::from_value(value).unwrap();
    assert_eq!(
        greeting,
        Greeting {
            message_text: "Ada:2".to_string()
        }
    );
}

#[tokio::test]
async fn snake_case_fallback_and_missing_or_null_option() {
    let app = app_with_counter();

    let fallback = __rpc_greet(&app, json!({ "display_name": "Ada" }))
        .await
        .expect("snake_case fallback succeeds");
    assert_eq!(fallback, json!({ "messageText": "Ada:1" }));

    let explicit_null = __rpc_greet(&app, json!({ "displayName": "Ada", "repeatCount": null }))
        .await
        .expect("null option becomes None");
    assert_eq!(explicit_null, json!({ "messageText": "Ada:1" }));

    let missing_required = __rpc_greet(&app, json!({})).await;
    assert!(missing_required
        .unwrap_err()
        .contains("missing required argument `displayName`"));

    let wrong_type = __rpc_greet(&app, json!({ "displayName": 42 })).await;
    assert!(wrong_type
        .unwrap_err()
        .contains("invalid argument `displayName`"));

    let non_object = __rpc_greet(&app, json!(["Ada"])).await;
    assert_eq!(
        non_object.unwrap_err(),
        "command arguments must be a JSON object"
    );

    let null_arguments = __rpc_no_return(&app, json!(null)).await;
    assert_eq!(null_arguments, Ok(json!(null)));
}

#[tokio::test]
async fn rename_all_snake_case_and_fallback() {
    let app = app_with_counter();

    let snake = __rpc_snake_command(&app, json!({ "user_name": "Lin" }))
        .await
        .unwrap();
    assert_eq!(snake, json!("Lin:false"));

    let camel_fallback =
        __rpc_snake_command(&app, json!({ "userName": "Lin", "optionalFlag": true }))
            .await
            .unwrap();
    assert_eq!(camel_fallback, json!("Lin:true"));
}

#[tokio::test]
async fn managed_state_and_app_handle_are_injected() {
    let app = app_with_counter();

    let value = __rpc_read_counter(&app, json!({ "delta": 5 }))
        .await
        .unwrap();
    assert_eq!(value, json!(42));

    let async_value = __rpc_read_counter_async(&app, json!({})).await.unwrap();
    assert_eq!(async_value, json!(37));

    let handle_value = __rpc_inspect_handle(&app, json!({})).await.unwrap();
    assert_eq!(handle_value, json!(74));
}

#[tokio::test]
async fn sync_and_async_direct_returns() {
    let app = app_with_counter();

    assert_eq!(
        __rpc_add_async(&app, json!({ "left": 2, "right": 3 })).await,
        Ok(json!(5))
    );
    assert_eq!(__rpc_no_return(&app, json!({})).await, Ok(json!(null)));
    assert_eq!(
        __rpc_direct_option(&app, json!({ "flag": true })).await,
        Ok(json!("on"))
    );
    assert_eq!(
        __rpc_direct_option(&app, json!({ "flag": false })).await,
        Ok(json!(null))
    );
    assert_eq!(
        __rpc_echo_value(&app, json!({ "input": { "nested": [1, 2, 3] } })).await,
        Ok(json!({ "nested": [1, 2, 3] }))
    );
}

#[tokio::test]
async fn result_and_unit_returns() {
    let app = app_with_counter();

    assert_eq!(__rpc_result_unit(&app, json!({})).await, Ok(json!(null)));
    assert_eq!(
        __rpc_result_err(&app, json!({})).await,
        Err("boom".to_string())
    );
    assert_eq!(
        __rpc_result_custom_error(&app, json!({})).await,
        Err("custom failure".to_string())
    );
}
