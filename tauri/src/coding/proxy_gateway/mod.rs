pub mod aggregate_draft;
pub mod aggregate_naming;
pub mod cli_proxy;
pub mod commands;
pub mod listen;
pub mod model_health;
pub mod paths;
pub mod pricing;
pub mod privacy;
pub mod provider_profiles;
pub(crate) mod provider_protocol;
pub mod provider_switch;
pub mod request_log;
pub(crate) mod retryable_status;
mod runtime;
pub(crate) mod self_loop;
pub mod session_import;
pub mod settings;
pub mod transformer;
pub mod types;
pub mod usage_parser;
pub mod usage_range;
pub mod usage_stats;

pub use commands::*;
#[cfg(test)]
pub(crate) use runtime::provider_from_record_for_test;
pub use runtime::{
    set_internal_peer_secret, set_server_fail_closed, ProxyGatewayState,
};

pub fn server_fail_closed_enabled() -> bool {
    runtime::server_fail_closed()
}

pub fn is_unauthenticated_probe_request(method: &str, request_target: &str) -> bool {
    runtime::is_unauthenticated_probe_request_for(method, request_target)
}
