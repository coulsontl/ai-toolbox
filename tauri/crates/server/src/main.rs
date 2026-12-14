//! `ai-toolbox-server` command-line entry point.

#[cfg(target_os = "linux")]
#[global_allocator]
static GLOBAL: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

use std::process::ExitCode;
use std::time::Duration;

use ai_toolbox_server::bootstrap;
use ai_toolbox_server::config::{ServerConfig, DEFAULT_GATEWAY_PORT, ENV_GATEWAY_PORT};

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
    let url = format!("http://127.0.0.1:{port}/health");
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
    match client.get(&url).send().await {
        Ok(response) if response.status() == reqwest::StatusCode::OK => ExitCode::SUCCESS,
        Ok(response) => {
            eprintln!(
                "ai-toolbox-server: healthcheck failed with HTTP {}",
                response.status().as_u16()
            );
            ExitCode::from(1)
        }
        Err(error) => {
            eprintln!("ai-toolbox-server: healthcheck request failed: {error}");
            ExitCode::from(1)
        }
    }
}
