//! `ai-toolbox-server` command-line entry point.

#[cfg(target_os = "linux")]
#[global_allocator]
static GLOBAL: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

use std::net::{IpAddr, Ipv4Addr};
use std::process::ExitCode;
use std::time::Duration;

use ai_toolbox_server::bootstrap;
use ai_toolbox_server::config::{
    ServerConfig, DEFAULT_GATEWAY_PORT, ENV_GATEWAY_PORT, ENV_HOST,
};

const HEALTHCHECK_TIMEOUT: Duration = Duration::from_secs(5);

#[tokio::main]
async fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    match arguments.as_slice() {
        [] => run_serve().await,
        [command] if command == "serve" => run_serve().await,
        [command] if command == "healthcheck" => run_healthcheck().await,
        [command] if command == "--help" || command == "-h" || command == "help" => {
            print_usage();
            ExitCode::SUCCESS
        }
        _ => {
            print_usage();
            ExitCode::from(2)
        }
    }
}

fn print_usage() {
    eprintln!("Usage: ai-toolbox-server [serve]");
    eprintln!("       ai-toolbox-server healthcheck");
}

async fn run_serve() -> ExitCode {
    match run_serve_inner().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("ai-toolbox-server: {error}");
            log::error!("[server] Fatal startup error: {error}");
            ExitCode::from(1)
        }
    }
}

async fn run_serve_inner() -> Result<(), String> {
    let resolved_data_dir = bootstrap::init_data_dir_from_env()?;
    let config = ServerConfig::from_env(resolved_data_dir)?;
    bootstrap::run(config).await
}

fn healthcheck_connect_host() -> Result<String, String> {
    let raw = std::env::var(ENV_HOST).unwrap_or_default();
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("localhost") {
        return Ok("127.0.0.1".to_string());
    }
    let parsed: IpAddr = trimmed
        .parse()
        .map_err(|_| format!("invalid {ENV_HOST} value '{trimmed}'"))?;
    let connect_ip = if parsed.is_unspecified() {
        IpAddr::V4(Ipv4Addr::LOCALHOST)
    } else {
        parsed
    };
    Ok(match connect_ip {
        IpAddr::V6(ip) => format!("[{ip}]"),
        IpAddr::V4(ip) => ip.to_string(),
    })
}

async fn run_healthcheck() -> ExitCode {
    let port = match std::env::var(ENV_GATEWAY_PORT) {
        Ok(raw) if !raw.trim().is_empty() => match raw.trim().parse::<u16>() {
            Ok(port) if port > 0 => port,
            _ => {
                eprintln!("ai-toolbox-server: invalid {ENV_GATEWAY_PORT} value");
                return ExitCode::from(1);
            }
        },
        _ => DEFAULT_GATEWAY_PORT,
    };
    let host = match healthcheck_connect_host() {
        Ok(host) => host,
        Err(error) => {
            eprintln!("ai-toolbox-server: {error}");
            return ExitCode::from(1);
        }
    };
    let url = format!("http://{host}:{port}/health");
    let client = match reqwest::Client::builder()
        .timeout(HEALTHCHECK_TIMEOUT)
        .no_proxy()
        .build()
    {
        Ok(client) => client,
        Err(error) => {
            eprintln!("ai-toolbox-server: failed to build HTTP client: {error}");
            return ExitCode::from(1);
        }
    };
    let response = match client.get(&url).send().await {
        Ok(response) => response,
        Err(error) => {
            eprintln!("ai-toolbox-server: healthcheck request failed: {error}");
            return ExitCode::from(1);
        }
    };
    if response.status() != reqwest::StatusCode::OK {
        eprintln!(
            "ai-toolbox-server: healthcheck failed with HTTP {}",
            response.status().as_u16()
        );
        return ExitCode::from(1);
    }
    let payload: serde_json::Value = match response.json().await {
        Ok(payload) => payload,
        Err(error) => {
            eprintln!("ai-toolbox-server: healthcheck returned invalid JSON: {error}");
            return ExitCode::from(1);
        }
    };
    if payload.get("gatewayRunning").and_then(serde_json::Value::as_bool) == Some(false) {
        eprintln!("ai-toolbox-server: healthcheck failed: proxy gateway is not running");
        return ExitCode::from(1);
    }
    ExitCode::SUCCESS
}
