//! Headless/Docker server for AI Toolbox.
//!
//! The crate exposes the HTTP panel, RPC bridge, SSE event stream, static UI
//! hosting and single-port gateway reverse proxy on top of the shared
//! `ai_toolbox_lib` backend compiled with the `headless` feature.

pub mod auth;
pub mod bootstrap;
pub mod config;
pub mod gateway_proxy;
pub mod http;
pub mod plugin_service_proxy;
pub mod rpc_http;
pub mod security;
pub mod state;
pub mod static_files;
pub mod trusted_proxies;

#[cfg(test)]
mod tests;
