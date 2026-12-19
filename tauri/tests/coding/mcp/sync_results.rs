//! `McpSyncResultDto` carries the originating server's `server_id` and
//! `server_name` across every sync entry point (issue #498 control API CLI).
//!
//! Uses a mock Tauri app, an in-memory SQLite database and a temporary custom
//! tool whose MCP config path lives under `TempDir`, so the host's real tool
//! configuration directories are never touched.

use std::path::Path;

use ai_toolbox_lib::coding::mcp::commands::{
    mcp_restore_tools, mcp_sync_all_without_events, mcp_sync_to_tool,
};
use ai_toolbox_lib::coding::mcp::mcp_store;
use ai_toolbox_lib::coding::mcp::types::{McpServer, McpSyncResultDto};
use ai_toolbox_lib::coding::tools::custom_store;
use ai_toolbox_lib::coding::tools::CustomTool;
use ai_toolbox_lib::db::SqliteDbState;
use serde_json::{json, Value};
use tauri::test::{mock_builder, mock_context, noop_assets, MockRuntime};
use tauri::Manager;
use tempfile::TempDir;

const TOOL_KEY: &str = "isolated_mcp_tool";

fn block_on<F: std::future::Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build runtime")
        .block_on(future)
}

fn create_app() -> tauri::App<MockRuntime> {
    mock_builder()
        .manage(SqliteDbState::in_memory_for_test().expect("create test database"))
        .build(mock_context(noop_assets()))
        .expect("build mock app")
}

async fn add_isolated_custom_tool(state: &SqliteDbState, config_path: &Path) {
    custom_store::save_custom_tool(
        state,
        &CustomTool {
            key: TOOL_KEY.to_string(),
            display_name: "Isolated MCP Tool".to_string(),
            relative_skills_dir: None,
            relative_detect_dir: None,
            force_copy: false,
            icon_url: None,
            mcp_config_path: Some(config_path.to_string_lossy().to_string()),
            mcp_config_format: Some("json".to_string()),
            mcp_field: Some("mcpServers".to_string()),
            created_at: 0,
        },
    )
    .await
    .expect("save custom tool");
}

async fn add_server(
    state: &SqliteDbState,
    name: &str,
    enabled_tools: Vec<&str>,
) -> String {
    mcp_store::upsert_mcp_server(
        state,
        &McpServer {
            id: String::new(),
            name: name.to_string(),
            server_type: "stdio".to_string(),
            server_config: json!({"command": "echo", "args": ["hello"]}),
            enabled_tools: enabled_tools.into_iter().map(str::to_string).collect(),
            sync_details: None,
            description: None,
            user_group: None,
            user_note: None,
            tags: Vec::new(),
            timeout: None,
            sort_index: 0,
            management_enabled: true,
            disabled_previous_tools: Vec::new(),
            created_at: 0,
            updated_at: 0,
        },
    )
    .await
    .expect("upsert MCP server")
}

fn assert_result_names_server(result: &McpSyncResultDto, server_id: &str, server_name: &str) {
    assert_eq!(result.server_id.as_deref(), Some(server_id));
    assert_eq!(result.server_name.as_deref(), Some(server_name));
    let serialized = serde_json::to_value(result).expect("serialize sync result");
    assert_eq!(serialized["server_id"], server_id);
    assert_eq!(serialized["server_name"], server_name);
}

#[test]
fn sync_to_tool_reports_server_id_and_name_in_isolated_custom_tool_config() {
    let temp = TempDir::new().expect("temp dir");
    let config_path = temp.path().join("mcp.json");
    let app = create_app();
    let state = app.state::<SqliteDbState>();

    block_on(async {
        add_isolated_custom_tool(&state, &config_path).await;
        let server_id = add_server(&state, "Demo Server", vec![TOOL_KEY]).await;

        let results = mcp_sync_to_tool(app.handle().clone(), app.state::<SqliteDbState>(), TOOL_KEY.to_string())
            .await
            .expect("sync to tool");
        assert_eq!(results.len(), 1);
        assert!(results[0].success, "sync failed: {:?}", results[0].error_message);
        assert_eq!(results[0].tool, TOOL_KEY);
        assert_result_names_server(&results[0], &server_id, "Demo Server");

        let config: Value = serde_json::from_str(
            &std::fs::read_to_string(&config_path).expect("read isolated config"),
        )
        .expect("parse isolated config");
        assert_eq!(config["mcpServers"]["Demo Server"]["command"], "echo");
    });
}

#[test]
fn sync_all_without_events_reports_server_id_and_name() {
    let temp = TempDir::new().expect("temp dir");
    let config_path = temp.path().join("mcp.json");
    let app = create_app();
    let state = app.state::<SqliteDbState>();

    block_on(async {
        add_isolated_custom_tool(&state, &config_path).await;
        let server_id = add_server(&state, "Batch Server", vec![TOOL_KEY]).await;

        let results = mcp_sync_all_without_events(app.handle().clone(), &state)
            .await
            .expect("sync all");
        assert_eq!(results.len(), 1);
        assert!(results[0].success);
        assert_result_names_server(&results[0], &server_id, "Batch Server");
    });
}

#[test]
fn restore_tools_reports_server_id_and_name_for_success_and_unknown_tool() {
    let temp = TempDir::new().expect("temp dir");
    let config_path = temp.path().join("mcp.json");
    let app = create_app();
    let state = app.state::<SqliteDbState>();

    block_on(async {
        add_isolated_custom_tool(&state, &config_path).await;
        let server_id = add_server(&state, "Restore Server", vec![]).await;

        let results = mcp_restore_tools(
            app.handle().clone(),
            app.state::<SqliteDbState>(),
            server_id.clone(),
            vec![TOOL_KEY.to_string(), "missing_tool".to_string()],
        )
        .await
        .expect("restore tools");
        assert_eq!(results.len(), 2);

        let success = results
            .iter()
            .find(|result| result.tool == TOOL_KEY)
            .expect("successful restore result");
        assert!(success.success, "restore failed: {:?}", success.error_message);
        assert_result_names_server(success, &server_id, "Restore Server");

        let failure = results
            .iter()
            .find(|result| result.tool == "missing_tool")
            .expect("unknown tool restore result");
        assert!(!failure.success);
        assert_result_names_server(failure, &server_id, "Restore Server");
    });
}
