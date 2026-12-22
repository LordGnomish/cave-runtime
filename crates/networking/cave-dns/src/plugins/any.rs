// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
/// Any plugin — handle or block ANY queries (RFC 8482).
use async_trait::async_trait;
use hickory_proto::{
    op::ResponseCode,
    rr::{DNSClass, RData, Record, RecordType},
};

use crate::{
    config::{AnyConfig, AnyResponse},
    error::DnsResult,
    plugins::{Next, Plugin, QueryContext},
    protocol::message::make_error_response,
};

pub struct AnyPlugin {
    config: AnyConfig,
}

impl AnyPlugin {
    pub fn new(config: AnyConfig) -> Self {
        Self { config }
    }
}

#[async_trait]
impl Plugin for AnyPlugin {
    fn name(&self) -> &str {
        "any"
    }

    async fn handle<'a>(&'a self, ctx: &mut QueryContext, next: Next<'a>) -> DnsResult<()> {
        let is_any = ctx
            .request
            .queries
            .first()
            .map(|q| q.query_type() == RecordType::ANY)
            .unwrap_or(false);

        if !is_any {
            return next.run(ctx).await;
        }

        match self.config.response {
            AnyResponse::All => next.run(ctx).await,

            AnyResponse::Refuse => {
                ctx.response = make_error_response(&ctx.request, ResponseCode::Refused);
                Ok(())
            }

            AnyResponse::Minimal => {
                // RFC 8482: return HINFO "RFC8482" ""
                let q = ctx.request.queries.first().cloned().unwrap();
                let mut r = Record::from_rdata(
                    q.name().clone(),
                    3600,
                    RData::HINFO(hickory_proto::rr::rdata::HINFO::new(
                        "RFC8482".to_string(),
                        String::new(),
                    )),
                );
                r.dns_class = DNSClass::IN;
                ctx.response.add_answer(r);
                Ok(())
            }
        }
    }
}
