//! Automatic HTTP 429 wait-and-retry over the real gateway route.
//!
//! The unit tests cover the pure wait/budget policy; these drive the gateway so
//! the mounting is covered too: a 429 must be retried on the same provider only
//! when it is the final candidate, `Retry-After` must be honored, a wait that
//! does not fit the budget must return the original 429, and a structured
//! hard-quota rejection must not be retried at all.

use super::support::*;
use ai_toolbox_lib::coding::proxy_gateway::request_log;
use ai_toolbox_lib::coding::proxy_gateway::types::{
    GatewayRequestLogDetail, ProxyGatewayRequestLogListInput,
};
use ai_toolbox_lib::db::helpers::db_create;
use ai_toolbox_lib::db::schema::{Cli, DbTable};
use ai_toolbox_lib::http_client;
use serde_json::{json, Value};
use std::time::{Duration, Instant};
use tokio::net::{TcpListener, TcpStream};

async fn accept_upstream(listener: &TcpListener) -> TcpStream {
    tokio::time::timeout(Duration::from_secs(10), listener.accept())
        .await
        .expect("gateway must send the next upstream request")
        .unwrap()
        .0
}

fn responses_request() -> Value {
    json!({
        "model": "fixture-model",
        "stream": false,
        "input": [
            {"type": "message", "role": "user", "content": [
                {"type": "input_text", "text": "hello"}
            ]}
        ]
    })
}

fn responses_reply() -> Value {
    json!({
        "id": "resp_ok", "object": "response", "status": "completed",
        "model": "fixture-model",
        "output": [{"type": "message", "role": "assistant",
            "content": [{"type": "output_text", "text": "ok"}]}],
        "usage": {"input_tokens": 1, "output_tokens": 1, "total_tokens": 2}
    })
}

fn only_recorded_detail(gateway: &RunningGateway) -> GatewayRequestLogDetail {
    for _ in 0..100 {
        let summaries = request_log::list_request_logs(
            &gateway.paths(),
            ProxyGatewayRequestLogListInput { limit: Some(10) },
        )
        .expect("list request logs");
        if let Some(trace_id) = summaries.first().map(|summary| summary.trace_id.clone()) {
            if let Some(detail) = request_log::get_request_log_detail(&gateway.paths(), &trace_id)
                .expect("read request log")
            {
                return detail;
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("one recorded request with a JSONL detail");
}

async fn write_rate_limit(socket: &mut TcpStream, extra_headers: &[(&str, &str)], body: &[u8]) {
    write_mock_reply_with_headers(socket, 429, extra_headers, body, false).await;
}

#[tokio::test]
async fn rate_limited_requests_are_retried_on_the_same_provider() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_url = format!("http://{}", listener.local_addr().unwrap());
    let upstream = tokio::spawn(async move {
        for attempt in 0..3 {
            let mut socket = accept_upstream(&listener).await;
            read_mock_request(&mut socket, "/v1/responses ").await;
            if attempt < 2 {
                write_rate_limit(
                    &mut socket,
                    &[],
                    br#"{"error":{"code":"rate_limit_exceeded","message":"slow down"}}"#,
                )
                .await;
            } else {
                write_mock_reply(
                    &mut socket,
                    200,
                    &serde_json::to_vec(&responses_reply()).unwrap(),
                    false,
                )
                .await;
            }
            drop(socket);
        }
    });

    let gateway = RunningGateway::new_for_api_format_configured(
        &upstream_url,
        "custom",
        BodyLogging::Enabled,
        "openai_responses",
        |settings| {
            settings.max_retry_count = 3;
            settings.per_provider_retry_count = 0;
            settings.retry_interval_secs = 1;
            settings.rate_limit_retry_budget_secs = 10;
        },
    );
    let client = http_client::create_client_no_proxy(10).unwrap();
    let response = client
        .post(&gateway.url)
        .json(&responses_request())
        .send()
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.bytes().await.unwrap();
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&bytes));
    upstream.await.unwrap();

    let detail = only_recorded_detail(&gateway);
    assert_eq!(detail.provider_attempts.len(), 3, "{detail:?}");
    assert_eq!(
        detail
            .provider_attempts
            .iter()
            .map(|attempt| attempt.attempt_count)
            .collect::<Vec<_>>(),
        vec![1, 2, 3],
        "429 wait retries must keep the per-provider attempt count accurate"
    );
    assert!(
        detail
            .provider_attempts
            .iter()
            .all(|attempt| attempt.started_at.is_some() && attempt.duration_ms.is_some()),
        "every attempt must carry timing: {:?}",
        detail.provider_attempts
    );
    assert_eq!(detail.provider_attempts[0].retry_wait_ms, None);
    assert!(
        detail.provider_attempts[1].retry_wait_ms.unwrap_or(0) >= 900,
        "first 429 wait should be the 1s interval: {:?}",
        detail.provider_attempts
    );
    assert!(
        detail.provider_attempts[2].retry_wait_ms.unwrap_or(0) >= 1900,
        "second 429 wait should double to 2s: {:?}",
        detail.provider_attempts
    );
}

#[tokio::test]
async fn a_zero_budget_disables_the_automatic_429_retry() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_url = format!("http://{}", listener.local_addr().unwrap());
    let upstream = tokio::spawn(async move {
        let mut socket = accept_upstream(&listener).await;
        read_mock_request(&mut socket, "/v1/responses ").await;
        write_rate_limit(
            &mut socket,
            &[],
            br#"{"error":{"code":"rate_limit_exceeded","message":"slow down"}}"#,
        )
        .await;
        drop(socket);
        assert!(
            tokio::time::timeout(Duration::from_millis(300), listener.accept())
                .await
                .is_err(),
            "budget 0 must not retry the 429"
        );
    });

    let gateway = RunningGateway::new_for_api_format_configured(
        &upstream_url,
        "custom",
        BodyLogging::Disabled,
        "openai_responses",
        |settings| {
            settings.max_retry_count = 3;
            settings.per_provider_retry_count = 0;
            settings.retry_interval_secs = 1;
            settings.rate_limit_retry_budget_secs = 0;
        },
    );
    let client = http_client::create_client_no_proxy(10).unwrap();
    let response = client
        .post(&gateway.url)
        .json(&responses_request())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 429);
    upstream.await.unwrap();
}

#[tokio::test]
async fn a_retry_after_longer_than_the_budget_returns_the_original_429() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_url = format!("http://{}", listener.local_addr().unwrap());
    let upstream = tokio::spawn(async move {
        let mut socket = accept_upstream(&listener).await;
        read_mock_request(&mut socket, "/v1/responses ").await;
        write_rate_limit(
            &mut socket,
            &[("Retry-After", "60")],
            br#"{"error":{"code":"rate_limit_exceeded","message":"slow down"}}"#,
        )
        .await;
        drop(socket);
        assert!(
            tokio::time::timeout(Duration::from_millis(300), listener.accept())
                .await
                .is_err(),
            "an over-budget Retry-After must not be truncated into a retry"
        );
    });

    let gateway = RunningGateway::new_for_api_format_configured(
        &upstream_url,
        "custom",
        BodyLogging::Disabled,
        "openai_responses",
        |settings| {
            settings.max_retry_count = 3;
            settings.per_provider_retry_count = 0;
            settings.retry_interval_secs = 1;
            settings.rate_limit_retry_budget_secs = 30;
        },
    );
    let client = http_client::create_client_no_proxy(10).unwrap();
    let response = client
        .post(&gateway.url)
        .json(&responses_request())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 429);
    assert_eq!(response.headers()["retry-after"], "60");
    upstream.await.unwrap();
}

#[tokio::test]
async fn a_structured_hard_quota_429_is_not_retried() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_url = format!("http://{}", listener.local_addr().unwrap());
    let upstream = tokio::spawn(async move {
        let mut socket = accept_upstream(&listener).await;
        read_mock_request(&mut socket, "/v1/responses ").await;
        write_rate_limit(
            &mut socket,
            &[],
            br#"{"error":{"code":"insufficient_quota","message":"quota exhausted"}}"#,
        )
        .await;
        drop(socket);
        assert!(
            tokio::time::timeout(Duration::from_millis(300), listener.accept())
                .await
                .is_err(),
            "a hard quota 429 must not be retried"
        );
    });

    let gateway = RunningGateway::new_for_api_format_configured(
        &upstream_url,
        "custom",
        BodyLogging::Disabled,
        "openai_responses",
        |settings| {
            settings.max_retry_count = 3;
            settings.per_provider_retry_count = 0;
            settings.retry_interval_secs = 1;
            settings.rate_limit_retry_budget_secs = 30;
        },
    );
    let client = http_client::create_client_no_proxy(10).unwrap();
    let response = client
        .post(&gateway.url)
        .json(&responses_request())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 429);
    upstream.await.unwrap();
}

#[tokio::test]
async fn failover_switches_away_from_a_429_without_waiting() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_url = format!("http://{}", listener.local_addr().unwrap());
    let upstream = tokio::spawn(async move {
        let mut first = accept_upstream(&listener).await;
        read_mock_request(&mut first, "/v1/responses ").await;
        write_rate_limit(
            &mut first,
            &[],
            br#"{"error":{"code":"rate_limit_exceeded","message":"slow down"}}"#,
        )
        .await;
        drop(first);

        let mut second = accept_upstream(&listener).await;
        read_mock_request(&mut second, "/v1/responses ").await;
        write_mock_reply(
            &mut second,
            200,
            &serde_json::to_vec(&responses_reply()).unwrap(),
            false,
        )
        .await;
    });

    let gateway = RunningGateway::new_for_api_format_configured(
        &upstream_url,
        "custom",
        BodyLogging::Enabled,
        "openai_responses",
        |settings| {
            settings.max_retry_count = 3;
            settings.per_provider_retry_count = 0;
            settings.retry_interval_secs = 10;
            settings.rate_limit_retry_budget_secs = 30;
        },
    );
    // The fixture created the first (P0) provider; add a second candidate so a
    // 429 on P0 must fail over instead of waiting out the 10s interval.
    let config = format!(
        "model = \"fixture-model\"\nmodel_provider = \"fixture\"\n\
         [model_providers.fixture]\nbase_url = \"{upstream_url}/v1\"\nwire_api = \"chat\"\n"
    );
    gateway
        .db
        .with_conn(|connection| {
            db_create(
                connection,
                DbTable::CliProvider(Cli::Codex),
                &json!({
                    "name": "P1 second site", "category": "custom",
                    "is_applied": false, "is_disabled": false,
                    "sort_index": 1,
                    "settings_config": json!({
                        "config": config, "auth": {"OPENAI_API_KEY": "fixture-key"}
                    }).to_string(),
                    "meta": {"apiFormat": "openai_responses", "providerType": "custom"}
                }),
            )
        })
        .unwrap();

    let client = http_client::create_client_no_proxy(10).unwrap();
    let started = Instant::now();
    let response = client
        .post(&gateway.url)
        .json(&responses_request())
        .send()
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.bytes().await.unwrap();
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&bytes));
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "failover must not wait out the 10s retry interval"
    );
    upstream.await.unwrap();

    let detail = only_recorded_detail(&gateway);
    assert_eq!(detail.provider_attempts.len(), 2, "{detail:?}");
    assert_eq!(detail.provider_attempts[0].status_code, Some(429));
    assert_eq!(detail.provider_attempts[1].status_code, Some(200));
    assert_eq!(detail.provider_attempts[1].retry_wait_ms, None);
}

#[tokio::test]
async fn explicit_retries_on_a_non_final_candidate_fail_over_without_waiting() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_url = format!("http://{}", listener.local_addr().unwrap());
    let upstream = tokio::spawn(async move {
        let mut first = accept_upstream(&listener).await;
        read_mock_request(&mut first, "/v1/responses ").await;
        write_rate_limit(
            &mut first,
            &[("Retry-After", "1")],
            br#"{"error":{"code":"rate_limit_exceeded","message":"slow down"}}"#,
        )
        .await;
        drop(first);

        let mut second = accept_upstream(&listener).await;
        read_mock_request(&mut second, "/v1/responses ").await;
        write_mock_reply(
            &mut second,
            200,
            &serde_json::to_vec(&responses_reply()).unwrap(),
            false,
        )
        .await;
    });

    let gateway = RunningGateway::new_for_api_format_configured(
        &upstream_url,
        "custom",
        BodyLogging::Enabled,
        "openai_responses",
        |settings| {
            settings.max_retry_count = 3;
            settings.per_provider_retry_count = 1;
            settings.retry_interval_secs = 10;
            settings.rate_limit_retry_budget_secs = 30;
        },
    );
    let config = format!(
        "model = \"fixture-model\"\nmodel_provider = \"fixture\"\n\
         [model_providers.fixture]\nbase_url = \"{upstream_url}/v1\"\nwire_api = \"chat\"\n"
    );
    gateway
        .db
        .with_conn(|connection| {
            db_create(
                connection,
                DbTable::CliProvider(Cli::Codex),
                &json!({
                    "name": "P1 second site", "category": "custom",
                    "is_applied": false, "is_disabled": false,
                    "sort_index": 1,
                    "settings_config": json!({
                        "config": config, "auth": {"OPENAI_API_KEY": "fixture-key"}
                    }).to_string(),
                    "meta": {"apiFormat": "openai_responses", "providerType": "custom"}
                }),
            )
        })
        .unwrap();

    let client = http_client::create_client_no_proxy(10).unwrap();
    let started = Instant::now();
    let response = client
        .post(&gateway.url)
        .json(&responses_request())
        .send()
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.bytes().await.unwrap();
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&bytes));
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "an explicit 429 retry on a non-final candidate must fail over immediately"
    );
    upstream.await.unwrap();

    let detail = only_recorded_detail(&gateway);
    assert_eq!(detail.provider_attempts.len(), 2, "{detail:?}");
    assert_eq!(detail.provider_attempts[0].status_code, Some(429));
    assert_eq!(detail.provider_attempts[1].status_code, Some(200));
    assert_ne!(
        detail.provider_attempts[0].provider_id, detail.provider_attempts[1].provider_id,
        "the 429 must move to the next candidate, not retry the same one"
    );
    assert_eq!(detail.provider_attempts[1].retry_wait_ms, None);
}

#[tokio::test]
async fn explicit_retries_on_the_final_candidate_still_wait_within_budget() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_url = format!("http://{}", listener.local_addr().unwrap());
    let upstream = tokio::spawn(async move {
        let mut first = accept_upstream(&listener).await;
        read_mock_request(&mut first, "/v1/responses ").await;
        write_rate_limit(
            &mut first,
            &[("Retry-After", "1")],
            br#"{"error":{"code":"rate_limit_exceeded","message":"slow down"}}"#,
        )
        .await;
        drop(first);

        let mut second = accept_upstream(&listener).await;
        read_mock_request(&mut second, "/v1/responses ").await;
        write_mock_reply(
            &mut second,
            200,
            &serde_json::to_vec(&responses_reply()).unwrap(),
            false,
        )
        .await;
    });

    let gateway = RunningGateway::new_for_api_format_configured(
        &upstream_url,
        "custom",
        BodyLogging::Enabled,
        "openai_responses",
        |settings| {
            settings.max_retry_count = 3;
            settings.per_provider_retry_count = 1;
            settings.retry_interval_secs = 10;
            settings.rate_limit_retry_budget_secs = 10;
        },
    );
    let client = http_client::create_client_no_proxy(10).unwrap();
    let started = Instant::now();
    let response = client
        .post(&gateway.url)
        .json(&responses_request())
        .send()
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.bytes().await.unwrap();
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&bytes));
    assert!(
        started.elapsed() >= Duration::from_millis(900),
        "the final candidate must honor Retry-After before the explicit retry"
    );
    upstream.await.unwrap();

    let detail = only_recorded_detail(&gateway);
    assert_eq!(detail.provider_attempts.len(), 2, "{detail:?}");
    assert_eq!(detail.provider_attempts[0].status_code, Some(429));
    assert_eq!(detail.provider_attempts[1].status_code, Some(200));
    assert_eq!(
        detail.provider_attempts[0].provider_id, detail.provider_attempts[1].provider_id,
        "the final candidate retries on the same provider"
    );
    assert!(
        detail.provider_attempts[1].retry_wait_ms.unwrap_or(0) >= 900,
        "explicit retry should record the Retry-After wait: {:?}",
        detail.provider_attempts
    );
}
