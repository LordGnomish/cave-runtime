// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
/// Chaos plugin — version.bind and hostname.bind (CHAOS class).
use async_trait::async_trait;
use hickory_proto::rr::{DNSClass, RData, Record, RecordType};
use tracing::debug;

use crate::{
    config::ChaosConfig,
    error::{DnsError, DnsResult},
    plugins::{Next, Plugin, QueryContext},
};

pub struct ChaosPlugin {
    config: ChaosConfig,
}

impl ChaosPlugin {
    pub fn new(config: ChaosConfig) -> Self {
        Self { config }
    }

    fn txt_reply(ctx: &mut QueryContext, text: &str) -> DnsResult<()> {
        let q = match ctx.request.queries.first() {
            Some(q) => q.clone(),
            None => return Ok(()),
        };
        let txt = hickory_proto::rr::rdata::TXT::try_new(std::iter::once(text.as_bytes()))
            .map_err(|e| DnsError::Plugin(e.to_string()))?;
        let mut r = Record::from_rdata(q.name().clone(), 0, RData::TXT(txt));
        r.dns_class = DNSClass::CH;
        ctx.response.add_answer(r);
        Ok(())
    }
}

#[async_trait]
impl Plugin for ChaosPlugin {
    fn name(&self) -> &str {
        "chaos"
    }

    async fn handle<'a>(&'a self, ctx: &mut QueryContext, next: Next<'a>) -> DnsResult<()> {
        let q = match ctx.request.queries.first() {
            Some(q) => q.clone(),
            None => return next.run(ctx).await,
        };

        // Only intercept CHAOS class queries
        if q.query_class() != DNSClass::CH {
            return next.run(ctx).await;
        }

        let name = q.name().to_string().to_lowercase();
        debug!(name = %name, "chaos query");

        match name.trim_end_matches('.') {
            "version.bind" | "version.server" => Self::txt_reply(ctx, &self.config.version),
            "hostname.bind" | "id.server" => Self::txt_reply(ctx, &self.config.hostname),
            _ => next.run(ctx).await,
        }
    }
}
