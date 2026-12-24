// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! ACL plugin — only consumers in, or not in, one of some groups pass.
//!
//! Settings, those of Kong 3.9: either `allow` or `deny`, a list with at least
//! one group; `hide_groups_header` (`false`), without which the service gets
//! the groups in `X-Consumer-Groups`. `always_use_authenticated_groups` can
//! only be `false`: groups are those of a consumer in the store here.
//!
//! The plugins that run before this one say who the consumer is. A request
//! that has none is refused with either list.

use super::consumer;
use super::{GatewayPlugin, PluginCtx, PluginResult};
use async_trait::async_trait;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use serde::Deserialize;
use serde_json::{Value, json};

pub struct AclPlugin;

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Settings {
    allow: Option<Vec<String>>,
    deny: Option<Vec<String>>,
    hide_groups_header: bool,
    always_use_authenticated_groups: bool,
}

/// Whether being in one of the groups is what is wanted, and the groups.
type Rule = (bool, Vec<String>);

impl Settings {
    fn read(config: &Value) -> Result<(Rule, bool), String> {
        let settings: Self = consumer::read(config)?;
        if settings.always_use_authenticated_groups {
            return Err("always_use_authenticated_groups is not supported".into());
        }
        let rule = match (settings.allow, settings.deny) {
            (Some(groups), None) => (true, groups),
            (None, Some(groups)) => (false, groups),
            _ => return Err("there is either `allow` or `deny`".into()),
        };
        if rule.1.is_empty() {
            return Err("the list of groups is empty".into());
        }
        Ok((rule, settings.hide_groups_header))
    }
}

/// Why `config` cannot be the settings of this plugin, if so.
pub fn check_config(config: &Value) -> Result<(), String> {
    Settings::read(config).map(|_| ())
}

fn refuse(status: StatusCode, message: &str) -> PluginResult {
    let body = axum::Json(json!({"message": message}));
    PluginResult::Halt((status, body).into_response())
}

#[async_trait]
impl GatewayPlugin for AclPlugin {
    fn name(&self) -> &'static str {
        "acl"
    }

    async fn access(&self, ctx: &mut PluginCtx, config: &Value) -> PluginResult {
        consumer::remove_headers(ctx, &[consumer::CONSUMER_GROUPS, "x-authenticated-groups"]);
        let ((wanted, groups), is_hidden) = match Settings::read(config) {
            Ok(settings) => settings,
            Err(reason) => return consumer::unreadable(ctx, self.name(), &reason),
        };
        // Set together with the consumer, from the store.
        let theirs = ctx.ctx.get("consumer_groups").and_then(Value::as_array);
        let Some(theirs) = theirs else {
            return refuse(StatusCode::UNAUTHORIZED, "Unauthorized");
        };
        let theirs: Vec<&str> = theirs.iter().filter_map(Value::as_str).collect();
        let is_in_one = groups.iter().any(|group| theirs.contains(&group.as_str()));
        if is_in_one != wanted {
            return refuse(StatusCode::FORBIDDEN, "You cannot consume this service");
        }
        if !is_hidden && !theirs.is_empty() {
            let theirs = theirs.join(", ");
            let name = consumer::CONSUMER_GROUPS.to_owned();
            ctx.headers.insert(name, theirs);
        }
        PluginResult::Continue
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;
    use serde_json::json;
    use std::collections::HashMap;

    fn ctx_with_groups(groups: Vec<&str>) -> PluginCtx {
        let mut ctx = PluginCtx::new(
            "GET".into(),
            "/".into(),
            HashMap::new(),
            Bytes::new(),
            "1.2.3.4".into(),
        );
        ctx.ctx.insert(
            "consumer_groups".to_string(),
            Value::Array(
                groups
                    .into_iter()
                    .map(|g| Value::String(g.to_string()))
                    .collect(),
            ),
        );
        ctx
    }

    #[tokio::test]
    async fn allows_matching_group() {
        let plugin = AclPlugin;
        let mut ctx = ctx_with_groups(vec!["admin", "users"]);
        let config = json!({"allow": ["admin"]});
        assert!(matches!(
            plugin.access(&mut ctx, &config).await,
            PluginResult::Continue
        ));
    }

    #[tokio::test]
    async fn blocks_non_matching_group() {
        let plugin = AclPlugin;
        let mut ctx = ctx_with_groups(vec!["guests"]);
        let config = json!({"allow": ["admin"]});
        assert!(matches!(
            plugin.access(&mut ctx, &config).await,
            PluginResult::Halt(_)
        ));
    }

    #[tokio::test]
    async fn blocks_denied_group() {
        let plugin = AclPlugin;
        let mut ctx = ctx_with_groups(vec!["banned"]);
        let config = json!({"deny": ["banned"]});
        assert!(matches!(
            plugin.access(&mut ctx, &config).await,
            PluginResult::Halt(_)
        ));
    }
}
