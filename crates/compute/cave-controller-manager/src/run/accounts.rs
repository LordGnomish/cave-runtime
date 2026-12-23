// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What every namespace has from the start: the ServiceAccount `default` and
//! the certificate of the apiserver (`pkg/controller/serviceaccount`,
//! `pkg/controller/certificates/rootcacertpublisher`).

use super::common::*;
use super::{Ctx, Work};
use cave_scheduler::client::informer::{Delta, Object};
use cave_scheduler::client::queue::WorkQueue;
use cave_scheduler::client::{is_already_exists, is_namespace_terminating};
use futures::FutureExt;
use k8s_openapi::api::core::v1::{ConfigMap, ServiceAccount};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;
use std::collections::BTreeMap;
use std::sync::Arc;

pub const ROOT_CA: &str = "kube-root-ca.crt";
const NOTE: &str = "kubernetes.io/description";
const TEXT: &str = "Contains a CA bundle that can be used to verify the kube-apiserver when using \
    internal endpoints such as the internal service IP or kubernetes.default.svc. No other usage is \
    guaranteed across distributions of Kubernetes clusters.";

/// `ctx` makes the accounts, `publisher` the certificates.
pub fn start(ctx: &Arc<Ctx>, publisher: &Arc<Ctx>) -> Work {
    let q: Arc<WorkQueue<String>> = Arc::default();
    let to = q.clone();
    ctx.s.namespaces.on_change(move |d| {
        if !matches!(d, Delta::Deleted(_)) {
            to.add(d.object().key());
        }
    });
    let to = q.clone();
    ctx.s.service_accounts.on_change(move |d| {
        if let Delta::Deleted(a) = d {
            to.add(a.metadata.namespace.clone().unwrap_or_default());
        }
    });
    let to = q.clone();
    ctx.s
        .root_cas
        .on_change(move |d| to.add(d.object().metadata.namespace.clone().unwrap_or_default()));
    let (c, p, stop) = (ctx.clone(), publisher.clone(), ctx.stop.clone());
    q.work("namespace-start", 5, stop, move |ns| {
        let (c, p) = (c.clone(), p.clone());
        async move { sync(&c, &p, &ns).await }
    })
    .boxed()
}

fn accept<T>(r: kube::Result<T>) -> Result {
    match r {
        Ok(_) => Ok(()),
        Err(e) if is_already_exists(&e) || is_namespace_terminating(&e) => Ok(()),
        Err(e) => Err(e.into()),
    }
}

async fn sync(ctx: &Ctx, publisher: &Ctx, ns: &str) -> Result {
    let Some(n) = ctx.s.namespaces.get(ns) else {
        return Ok(());
    };
    let going = n.status.as_ref().and_then(|s| s.phase.as_deref()) == Some("Terminating");
    if going || n.metadata.deletion_timestamp.is_some() {
        return Ok(());
    }
    let named = |name: &str| ObjectMeta {
        name: Some(name.into()),
        namespace: Some(ns.into()),
        ..Default::default()
    };
    if ctx.s.service_accounts.get_in(ns, "default").is_none() {
        let a = ServiceAccount {
            metadata: named("default"),
            ..Default::default()
        };
        accept(ctx.create(&ctx.s.service_accounts, &a).await)?;
    }
    let Some(ca) = &ctx.config.root_ca else {
        return Ok(());
    };
    let data: BTreeMap<String, String> = [("ca.crt".to_string(), ca.clone())].into();
    match ctx.s.root_cas.get_in(ns, ROOT_CA) {
        None => {
            let mut m = ConfigMap {
                metadata: named(ROOT_CA),
                data: Some(data),
                ..Default::default()
            };
            m.metadata.annotations = Some([(NOTE.to_string(), TEXT.to_string())].into());
            accept(publisher.create(&ctx.s.root_cas, &m).await)
        }
        Some(m) => {
            let noted = m
                .metadata
                .annotations
                .as_ref()
                .is_some_and(|a| !a.get(NOTE).is_none_or(|n| n.is_empty()));
            if m.data.as_ref() == Some(&data) && noted {
                return Ok(());
            }
            let mut m = (*m).clone();
            m.data = Some(data);
            m.metadata
                .annotations
                .get_or_insert_with(BTreeMap::new)
                .insert(NOTE.into(), TEXT.into());
            publisher.replace(&ctx.s.root_cas, &m).await?;
            Ok(())
        }
    }
}
