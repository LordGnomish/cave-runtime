// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! ip-restriction plugin — allow/deny by CIDR or exact IP.
//!
//! Settings, those of Kong 3.9: `allow`, `deny` or both, each a list with at
//! least one address or network, of which `deny` counts first; `status`
//! (`403`) and `message` of the answer to the others.
//!
//! The address is the one of the connection. What a request says about it in
//! `X-Forwarded-For` or `X-Real-IP` is not used, so behind another proxy the
//! address is that of the proxy.

use super::consumer;
use super::{GatewayPlugin, PluginCtx, PluginResult};
use async_trait::async_trait;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use ipnet::IpNet;
use serde::Deserialize;
use serde_json::{Value, json};
use std::net::IpAddr;

pub struct IpRestrictionPlugin;

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Settings {
    allow: Option<Vec<String>>,
    deny: Option<Vec<String>>,
    status: Option<u16>,
    message: Option<String>,
}

struct Rule {
    allow: Option<Vec<IpNet>>,
    deny: Option<Vec<IpNet>>,
    status: StatusCode,
    message: String,
}

fn networks(name: &str, list: Option<Vec<String>>) -> Result<Option<Vec<IpNet>>, String> {
    let Some(list) = list else {
        return Ok(None);
    };
    if list.is_empty() {
        return Err(format!("{name} is empty"));
    }
    let read = |text: &String| {
        let network = text.parse::<IpNet>();
        network
            .or_else(|_| text.parse::<IpAddr>().map(IpNet::from))
            .map_err(|_| format!("{name}: `{text}` is not an address or a network"))
    };
    list.iter().map(read).collect::<Result<_, _>>().map(Some)
}

impl Rule {
    fn read(config: &Value) -> Result<Self, String> {
        let settings: Settings = consumer::read(config)?;
        if settings.allow.is_none() && settings.deny.is_none() {
            return Err("there is `allow`, `deny` or both".into());
        }
        let status = settings.status.unwrap_or(403);
        let status = StatusCode::from_u16(status)
            .ok()
            .filter(|status| status.is_client_error() || status.is_server_error())
            .ok_or("status is between 400 and 599")?;
        let message = settings.message;
        Ok(Self {
            allow: networks("allow", settings.allow)?,
            deny: networks("deny", settings.deny)?,
            status,
            message: message.unwrap_or_else(|| "Your IP address is not allowed".into()),
        })
    }

    fn allows(&self, address: IpAddr) -> bool {
        let is_in = |list: &Vec<IpNet>| list.iter().any(|network| network.contains(&address));
        !self.deny.as_ref().is_some_and(is_in) && self.allow.as_ref().is_none_or(is_in)
    }
}

/// Why `config` cannot be the settings of this plugin, if so.
pub fn check_config(config: &Value) -> Result<(), String> {
    Rule::read(config).map(|_| ())
}

#[async_trait]
impl GatewayPlugin for IpRestrictionPlugin {
    fn name(&self) -> &'static str {
        "ip-restriction"
    }

    async fn access(&self, ctx: &mut PluginCtx, config: &Value) -> PluginResult {
        let rule = match Rule::read(config) {
            Ok(rule) => rule,
            Err(reason) => return consumer::unreadable(ctx, self.name(), &reason),
        };
        // An IPv4 address on an IPv6 socket is the IPv4 address.
        let address = ctx.client_ip.parse::<IpAddr>();
        let address = address.map(|address| address.to_canonical());
        if address.is_ok_and(|address| rule.allows(address)) {
            return PluginResult::Continue;
        }
        let body = axum::Json(json!({"message": rule.message}));
        PluginResult::Halt((rule.status, body).into_response())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;
    use serde_json::json;
    use std::collections::HashMap;

    fn ctx_with_ip(ip: &str) -> PluginCtx {
        PluginCtx::new(
            "GET".into(),
            "/".into(),
            HashMap::new(),
            Bytes::new(),
            ip.into(),
        )
    }

    #[tokio::test]
    async fn allows_permitted_ip() {
        let plugin = IpRestrictionPlugin;
        let mut ctx = ctx_with_ip("10.0.0.5");
        let config = json!({"allow": ["10.0.0.0/8"]});
        assert!(matches!(
            plugin.access(&mut ctx, &config).await,
            PluginResult::Continue
        ));
    }

    #[tokio::test]
    async fn blocks_denied_ip() {
        let plugin = IpRestrictionPlugin;
        let mut ctx = ctx_with_ip("192.168.1.1");
        let config = json!({"deny": ["192.168.0.0/16"]});
        assert!(matches!(
            plugin.access(&mut ctx, &config).await,
            PluginResult::Halt(_)
        ));
    }
}
