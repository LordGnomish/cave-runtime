// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Namespaces on their way out: everything in them goes first, the pods
//! before the rest (`pkg/controller/namespace`).

use super::common::*;
use super::gc::{Known, discover};
use super::{Ctx, Work};
use cave_scheduler::client::informer::{Delta, Object};
use cave_scheduler::client::queue::WorkQueue;
use cave_scheduler::client::{code, is_not_found, now};
use futures::FutureExt;
use k8s_openapi::api::core::v1::{Namespace, NamespaceCondition, NamespaceStatus};
use kube::Api;
use kube::api::{DeleteParams, ListParams, PostParams};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

const FINALIZER: &str = "kubernetes";

pub fn start(ctx: &Arc<Ctx>) -> Work {
    let q: Arc<WorkQueue<String>> = Arc::default();
    let to = q.clone();
    ctx.s.namespaces.on_change(move |d| {
        let n = d.object();
        if n.metadata.deletion_timestamp.is_some() && !matches!(d, Delta::Deleted(_)) {
            // What is on its way to the server may still arrive for a moment.
            to.add_after(n.key(), Duration::from_millis(200));
        }
    });
    let (to, c) = (q.clone(), Arc::downgrade(ctx));
    ctx.s.pods.on_change(move |d| {
        // The last pod is what a namespace waits for most of the time.
        let (Delta::Deleted(p), Some(c)) = (d, c.upgrade()) else {
            return;
        };
        let ns = p.metadata.namespace.clone().unwrap_or_default();
        let going =
            c.s.namespaces
                .get(&ns)
                .is_some_and(|n| n.metadata.deletion_timestamp.is_some());
        if going && c.s.pods.in_namespace(&ns).is_empty() {
            to.add(ns);
        }
    });
    let (c, stop, again) = (ctx.clone(), ctx.stop.clone(), q.clone());
    q.work("namespace", 10, stop, move |k| {
        let (c, q) = (c.clone(), again.clone());
        async move { sync(&c, &k, &q).await }
    })
    .boxed()
}

/// What is left in a namespace.
#[derive(Default)]
struct Left {
    /// By `resource.group`.
    objects: BTreeMap<String, usize>,
    finalizers: BTreeMap<String, usize>,
    errors: Vec<String>,
}

async fn sync(ctx: &Ctx, name: &str, q: &WorkQueue<String>) -> Result {
    let Some(ns) = ctx.s.namespaces.get(name) else {
        return Ok(());
    };
    if ns.metadata.deletion_timestamp.is_none() {
        return Ok(());
    }
    let holds = ns
        .spec
        .as_ref()
        .and_then(|s| s.finalizers.as_ref())
        .is_some_and(|f| f.iter().any(|f| f == FINALIZER));
    if !holds {
        return Ok(());
    }
    let (known, complete) = discover(&ctx.client).await?;
    let mut left = Left::default();
    let (pods, rest): (Vec<Known>, Vec<Known>) = known
        .into_iter()
        .filter(|k| k.namespaced && k.can("delete"))
        .partition(|k| k.api.group.is_empty() && k.api.plural == "pods");
    for k in &pods {
        empty(ctx, k, name, &mut left).await;
    }
    if left.objects.is_empty() && left.errors.is_empty() {
        for k in &rest {
            empty(ctx, k, name, &mut left).await;
        }
    }
    let ns = write_status(ctx, &ns, &left, complete).await?;
    if !left.errors.is_empty() || !complete {
        return Err(Error::Other(format!(
            "not everything in {name} could be deleted"
        )));
    }
    if !left.objects.is_empty() {
        // Half of the time upstream guesses for finalizers.
        q.add_after(name.to_string(), Duration::from_secs(5));
        return Ok(());
    }
    let mut ns = ns;
    if let Some(f) = ns.spec.as_mut().and_then(|s| s.finalizers.as_mut()) {
        f.retain(|f| f != FINALIZER);
    }
    let api: Api<Namespace> = Api::all(ctx.client.clone());
    let sent = api
        .replace_subresource("finalize", name, &PostParams::default(), &ns)
        .await;
    match sent {
        Ok(_) => Ok(()),
        Err(e) if is_not_found(&e) => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// Deletes all objects of a resource and counts what stays for now.
async fn empty(ctx: &Ctx, k: &Known, ns: &str, left: &mut Left) {
    let api = k.client(&ctx.client, ns);
    let unsupported = |e: &kube::Error| matches!(code(e), Some(404 | 405));
    let list = || async {
        if !k.can("list") {
            return Ok(vec![]);
        }
        match api.list_metadata(&ListParams::default()).await {
            Ok(l) => Ok(l.items),
            Err(e) if unsupported(&e) => Ok(vec![]),
            Err(e) => Err(e),
        }
    };
    let result: kube::Result<Vec<_>> = async {
        let items = list().await?;
        if items.is_empty() && k.can("list") {
            return Ok(items);
        }
        let dp = DeleteParams::background();
        if k.can("deletecollection") {
            match api.delete_collection(&dp, &ListParams::default()).await {
                Err(e) if !unsupported(&e) => return Err(e),
                _ => {}
            }
        } else {
            for o in &items {
                match api
                    .delete(o.metadata.name.as_deref().unwrap_or(""), &dp)
                    .await
                {
                    Err(e) if !unsupported(&e) => return Err(e),
                    _ => {}
                }
            }
        }
        list().await
    }
    .await;
    match result {
        Ok(items) if items.is_empty() => {}
        Ok(items) => {
            left.objects
                .insert(format!("{}.{}", k.api.plural, k.api.group), items.len());
            for f in items
                .iter()
                .flat_map(|o| o.metadata.finalizers.iter().flatten())
            {
                *left.finalizers.entry(f.clone()).or_insert(0) += 1;
            }
        }
        Err(e) => left.errors.push(message(&e)),
    }
}

/// Says in the conditions what the namespace waits for.
async fn write_status(ctx: &Ctx, ns: &Namespace, left: &Left, complete: bool) -> Result<Namespace> {
    let list = |m: &BTreeMap<String, usize>, word: &str| {
        let l: Vec<String> = m
            .iter()
            .map(|(k, n)| format!("{k} {word} {n} resource instances"))
            .collect();
        l.join(", ")
    };
    let conditions = [
        (
            "NamespaceDeletionDiscoveryFailure",
            (!complete).then(|| {
                (
                    "DiscoveryFailed",
                    "Discovery failed for some groups".to_string(),
                )
            }),
            (
                "ResourcesDiscovered",
                "All resources successfully discovered",
            ),
        ),
        (
            "NamespaceDeletionGroupVersionParsingFailure",
            None,
            (
                "ParsedGroupVersions",
                "All legacy kube types successfully parsed",
            ),
        ),
        (
            "NamespaceDeletionContentFailure",
            (!left.errors.is_empty()).then(|| {
                let m = format!(
                    "Failed to delete all resource types, {} remaining: {}",
                    left.errors.len(),
                    left.errors.join(", ")
                );
                ("ContentDeletionFailed", m)
            }),
            (
                "ContentDeleted",
                "All content successfully deleted, may be waiting on finalization",
            ),
        ),
        (
            "NamespaceContentRemaining",
            (!left.objects.is_empty()).then(|| {
                (
                    "SomeResourcesRemain",
                    format!(
                        "Some resources are remaining: {}",
                        list(&left.objects, "has")
                    ),
                )
            }),
            ("ContentRemoved", "All content successfully removed"),
        ),
        (
            "NamespaceFinalizersRemaining",
            (!left.finalizers.is_empty()).then(|| {
                let l = list(&left.finalizers, "in");
                let m = format!("Some content in the namespace has finalizers remaining: {l}");
                ("SomeFinalizersRemain", m)
            }),
            (
                "ContentHasNoFinalizers",
                "All content-preserving finalizers finished",
            ),
        ),
    ];
    let mut new = ns.clone();
    let status = new.status.get_or_insert_with(NamespaceStatus::default);
    let have = status.conditions.get_or_insert_with(Vec::new);
    let mut changed = false;
    for (kind, bad, good) in conditions {
        let (value, reason, message) = match bad {
            Some((r, m)) => ("True", r, m),
            None => ("False", good.0, good.1.to_string()),
        };
        let c = NamespaceCondition {
            type_: kind.into(),
            status: value.into(),
            reason: Some(reason.into()),
            message: Some(message),
            last_transition_time: Some(now()),
        };
        match have.iter_mut().find(|c| c.type_ == kind) {
            None => {
                have.push(c);
                changed = true;
            }
            Some(old) => {
                if (&old.status, &old.reason, &old.message) != (&c.status, &c.reason, &c.message) {
                    let since = old
                        .last_transition_time
                        .clone()
                        .filter(|_| old.status == c.status);
                    *old = NamespaceCondition {
                        last_transition_time: since.or(c.last_transition_time.clone()),
                        ..c
                    };
                    changed = true;
                }
            }
        }
    }
    if !changed {
        return Ok(new);
    }
    let api: Api<Namespace> = Api::all(ctx.client.clone());
    let new = api
        .replace_status(&ns.key(), &PostParams::default(), &new)
        .await?;
    ctx.s.namespaces.wrote(new.clone());
    Ok(new)
}
