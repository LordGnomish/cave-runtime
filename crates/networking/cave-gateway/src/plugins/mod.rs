// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Plugin system — Kong-compatible plugin pipeline.
//!
//! Each plugin implements the `GatewayPlugin` trait and is executed in
//! access → rewrite → proxy → header_filter → body_filter → log order.

pub mod acl;
pub mod basic_auth;
pub mod bot_detection;
mod consumer;
pub mod cors;
pub mod grpc_gateway;
pub mod hmac_auth;
pub mod ip_restriction;
pub mod jwt;
pub mod key_auth;
pub mod logging;
pub mod oauth2;
pub mod prometheus;
pub mod proxy_cache;
pub mod rate_limiting;
pub mod request_size_limiting;
pub mod request_termination;
pub mod request_transformer;
pub mod response_transformer;
pub mod zipkin;

use crate::store::SharedStore;
use async_trait::async_trait;
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;
use uuid::Uuid;

/// Context passed through the plugin pipeline for each request.
#[derive(Debug, Clone)]
pub struct PluginCtx {
    pub request_id: Uuid,
    pub method: String,
    pub path: String,
    pub query: String,
    pub headers: HashMap<String, String>,
    pub body: Bytes,
    pub consumer_id: Option<Uuid>,
    pub consumer_username: Option<String>,
    pub service_id: Option<Uuid>,
    pub route_id: Option<Uuid>,
    pub client_ip: String,
    pub response_status: Option<u16>,
    pub response_headers: HashMap<String, String>,
    pub response_body: Bytes,
    // Arbitrary key-value store for inter-plugin communication
    pub ctx: HashMap<String, Value>,
}

impl PluginCtx {
    pub fn new(
        method: String,
        path: String,
        headers: HashMap<String, String>,
        body: Bytes,
        client_ip: String,
    ) -> Self {
        let query = path.split_once('?').map(|x| x.1).unwrap_or("").to_string();
        let path = path.split('?').next().unwrap_or(&path).to_string();
        Self {
            request_id: Uuid::new_v4(),
            method,
            path,
            query,
            headers,
            body,
            consumer_id: None,
            consumer_username: None,
            service_id: None,
            route_id: None,
            client_ip,
            response_status: None,
            response_headers: HashMap::new(),
            response_body: Bytes::new(),
            ctx: HashMap::new(),
        }
    }
}

/// Plugin return value during the access phase.
pub enum PluginResult {
    /// Continue to next plugin / upstream
    Continue,
    /// Short-circuit and return this response immediately
    Halt(Response),
    /// Modify the context and continue
    Modified,
}

/// Every plugin implements this trait.
#[async_trait]
pub trait GatewayPlugin: Send + Sync {
    fn name(&self) -> &'static str;

    /// Access phase — authentication, authorization, rate limiting.
    async fn access(&self, _ctx: &mut PluginCtx, _config: &Value) -> PluginResult {
        PluginResult::Continue
    }

    /// Header filter — modify response headers before sending to client.
    async fn header_filter(&self, _ctx: &mut PluginCtx, _config: &Value) {
        // default: no-op
    }

    /// Body filter — modify response body.
    async fn body_filter(&self, _ctx: &mut PluginCtx, _config: &Value) {
        // default: no-op
    }

    /// Log phase — logging, metrics (always runs).
    async fn log(&self, _ctx: &PluginCtx, _config: &Value) {
        // default: no-op
    }
}

/// When a plugin runs: the ones with the greater number first. The numbers are
/// those of Kong 3.9, where who the consumer is comes before what they may do.
fn priority(name: &str) -> u32 {
    match name {
        "zipkin" => 100_000,
        "bot-detection" => 2500,
        "cors" => 2000,
        "jwt" => 1450,
        "oauth2" => 1400,
        "key-auth" => 1250,
        "basic-auth" => 1100,
        "hmac-auth" => 1030,
        "grpc-gateway" => 998,
        "ip-restriction" => 990,
        "request-size-limiting" => 951,
        "acl" => 950,
        "rate-limiting" => 910,
        "request-transformer" => 801,
        "response-transformer" => 800,
        "proxy-cache" => 100,
        "prometheus" => 13,
        "http-log" => 12,
        "file-log" => 9,
        "request-termination" => 2,
        _ => 0,
    }
}

/// Puts the plugins of a request in the order they run in. Two with the same
/// name stay as they are.
pub fn sort_by_priority(plugins: &mut [(String, Value)]) {
    plugins.sort_by_key(|(name, _)| std::cmp::Reverse(priority(name)));
}

/// The plugins there are.
pub const NAMES: [&str; 20] = [
    "rate-limiting",
    "key-auth",
    "jwt",
    "oauth2",
    "basic-auth",
    "hmac-auth",
    "acl",
    "cors",
    "request-transformer",
    "response-transformer",
    "ip-restriction",
    "bot-detection",
    "request-size-limiting",
    "proxy-cache",
    "request-termination",
    "http-log",
    "file-log",
    "prometheus",
    "zipkin",
    "grpc-gateway",
];

/// Why there cannot be a plugin `name` with the settings `config`: there is
/// none of that name, or it says that these are not settings it has.
pub fn check_config(name: &str, config: &Value) -> Result<(), String> {
    match name {
        "jwt" => jwt::check_config(config),
        "key-auth" => key_auth::check_config(config),
        "basic-auth" => basic_auth::check_config(config),
        "hmac-auth" => hmac_auth::check_config(config),
        "oauth2" => oauth2::check_config(config),
        "acl" => acl::check_config(config),
        "ip-restriction" => ip_restriction::check_config(config),
        _ if NAMES.contains(&name) => Ok(()),
        _ => Err(format!("there is no plugin `{name}` in this gateway")),
    }
}

/// Whether the plugin says who a request is from or what that consumer may
/// do. It is for all consumers, and cannot be bound to one of them.
pub fn is_for_all_consumers(name: &str) -> bool {
    matches!(
        name,
        "jwt" | "key-auth" | "basic-auth" | "hmac-auth" | "oauth2" | "acl" | "ip-restriction"
    )
}

/// Ordered list of enabled plugins for a given request scope.
pub struct PluginChain {
    plugins: HashMap<String, Arc<dyn GatewayPlugin>>,
}

impl PluginChain {
    /// The plugins, with the credentials and consumers of `store`.
    pub fn new(store: SharedStore) -> Arc<Self> {
        let mut plugins: HashMap<String, Arc<dyn GatewayPlugin>> = HashMap::new();

        plugins.insert(
            "rate-limiting".to_string(),
            Arc::new(rate_limiting::RateLimitingPlugin),
        );
        plugins.insert(
            "key-auth".to_string(),
            Arc::new(key_auth::KeyAuthPlugin::new(store.clone())),
        );
        plugins.insert(
            "jwt".to_string(),
            Arc::new(jwt::JwtPlugin::new(store.clone())),
        );
        plugins.insert(
            "oauth2".to_string(),
            Arc::new(oauth2::OAuth2Plugin::new(store.clone())),
        );
        plugins.insert(
            "basic-auth".to_string(),
            Arc::new(basic_auth::BasicAuthPlugin::new(store.clone())),
        );
        plugins.insert(
            "hmac-auth".to_string(),
            Arc::new(hmac_auth::HmacAuthPlugin::new(store.clone())),
        );
        plugins.insert("acl".to_string(), Arc::new(acl::AclPlugin));
        plugins.insert("cors".to_string(), Arc::new(cors::CorsPlugin));
        plugins.insert(
            "request-transformer".to_string(),
            Arc::new(request_transformer::RequestTransformerPlugin),
        );
        plugins.insert(
            "response-transformer".to_string(),
            Arc::new(response_transformer::ResponseTransformerPlugin),
        );
        plugins.insert(
            "ip-restriction".to_string(),
            Arc::new(ip_restriction::IpRestrictionPlugin),
        );
        plugins.insert(
            "bot-detection".to_string(),
            Arc::new(bot_detection::BotDetectionPlugin),
        );
        plugins.insert(
            "request-size-limiting".to_string(),
            Arc::new(request_size_limiting::RequestSizeLimitingPlugin),
        );
        plugins.insert(
            "proxy-cache".to_string(),
            Arc::new(proxy_cache::ProxyCachePlugin::new()),
        );
        plugins.insert(
            "request-termination".to_string(),
            Arc::new(request_termination::RequestTerminationPlugin),
        );
        plugins.insert("http-log".to_string(), Arc::new(logging::HttpLogPlugin));
        plugins.insert("file-log".to_string(), Arc::new(logging::FileLogPlugin));
        plugins.insert(
            "prometheus".to_string(),
            Arc::new(prometheus::PrometheusPlugin::new()),
        );
        plugins.insert("zipkin".to_string(), Arc::new(zipkin::ZipkinPlugin));
        plugins.insert(
            "grpc-gateway".to_string(),
            Arc::new(grpc_gateway::GrpcGatewayPlugin),
        );

        Arc::new(Self { plugins })
    }

    pub fn get(&self, name: &str) -> Option<Arc<dyn GatewayPlugin>> {
        self.plugins.get(name).cloned()
    }

    /// Run the access phase for a list of plugin configs. One that there is no
    /// plugin for ends the request: nobody knows what it was there to decide.
    pub async fn run_access(
        &self,
        ctx: &mut PluginCtx,
        plugin_configs: &[(String, Value)],
    ) -> Option<Response> {
        for (name, config) in plugin_configs {
            let Some(plugin) = self.get(name) else {
                tracing::error!(route = ?ctx.route_id, "there is no plugin `{name}`");
                return Some(consumer::unexpected_error());
            };
            match plugin.access(ctx, config).await {
                PluginResult::Continue | PluginResult::Modified => {}
                PluginResult::Halt(resp) => return Some(resp),
            }
        }
        None
    }

    /// Run the log phase (fire-and-forget).
    pub async fn run_log(&self, ctx: &PluginCtx, plugin_configs: &[(String, Value)]) {
        for (name, config) in plugin_configs {
            if let Some(plugin) = self.get(name) {
                plugin.log(ctx, config).await;
            }
        }
    }
}

impl Default for PluginChain {
    fn default() -> Self {
        // construct without wrapping in Arc for testing
        let chain = PluginChain::new(crate::store::GatewayStore::new());
        // unwrap Arc — only used in tests
        Arc::try_unwrap(chain).unwrap_or_else(|a| PluginChain {
            plugins: a.plugins.clone(),
        })
    }
}
