// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! ReplicaSets: as many pods as asked for (`pkg/controller/replicaset`).

use super::common::*;
use super::{Ctx, Work, key};
use cave_scheduler::client::informer::{Delta, Object};
use cave_scheduler::client::now;
use cave_scheduler::client::queue::WorkQueue;
use cave_scheduler::client::selector::Selector;
use futures::FutureExt;
use k8s_openapi::api::apps::v1::{Deployment, ReplicaSet, ReplicaSetCondition};
use k8s_openapi::api::core::v1::Pod;
use std::collections::HashMap;
use std::sync::Arc;

/// Pods that are created or deleted in one go.
const BURST: usize = 500;
const FROM: &str = "replicaset-controller";

pub fn start(ctx: &Arc<Ctx>) -> Work {
    let q: Arc<WorkQueue<String>> = Arc::default();
    let to = q.clone();
    ctx.s
        .replica_sets
        .on_change(move |d| to.add(key(&**d.object())));
    let (to, c) = (q.clone(), Arc::downgrade(ctx));
    ctx.s.pods.on_change(move |d| {
        if let Delta::Updated(old, _) = d {
            old_owner::<ReplicaSet>(d, old, &to);
        }
        let m = &d.object().metadata;
        if controller_of(m).is_some() {
            if let Some(k) = owner_key::<ReplicaSet>(m) {
                to.add(k);
            }
        } else if let (Some(c), false) = (c.upgrade(), matches!(d, Delta::Deleted(_))) {
            for rs in
                c.s.replica_sets
                    .in_namespace(m.namespace.as_deref().unwrap_or(""))
            {
                if selector(&rs).matches_opt(&m.labels) {
                    to.add(key(&*rs));
                }
            }
        }
    });
    let (c, stop) = (ctx.clone(), ctx.stop.clone());
    let again = q.clone();
    q.work("replicaset", 5, stop, move |k| {
        let (c, q) = (c.clone(), again.clone());
        async move { sync(&c, &k, &q).await }
    })
    .boxed()
}

/// A pod that changed its controller concerns the old one as well.
pub fn old_owner<K: Kind>(d: &Delta<Pod>, old: &Pod, to: &WorkQueue<String>) {
    let (a, b) = (
        owner_key::<K>(&old.metadata),
        owner_key::<K>(&d.object().metadata),
    );
    if a != b {
        if let Some(k) = a {
            to.add(k);
        }
    }
}

fn selector(rs: &ReplicaSet) -> Selector {
    Selector::of(rs.spec.as_ref().map(|s| &s.selector))
}

async fn sync(ctx: &Ctx, k: &str, q: &WorkQueue<String>) -> Result {
    let Some(rs) = ctx.s.replica_sets.get(k) else {
        return Ok(());
    };
    let spec = rs.spec.clone().unwrap_or_default();
    let want = spec.replicas.unwrap_or(1).max(0) as usize;
    let min_ready = spec.min_ready_seconds.unwrap_or(0);
    let sel = selector(&rs);
    let terminating = |ctx: &Ctx| {
        let pods = ctx.s.pods.owned_by(rs.uid());
        pods.iter()
            .filter(|p| is_going(p) && !has_ended(p) && sel.matches_opt(&p.metadata.labels))
            .count()
    };
    let before = terminating(ctx);
    let mut pods = ctx
        .claim(&*rs, &ctx.s.pods, &sel, |p| !has_ended(p))
        .await?;
    pods.retain(|p| is_active(p));

    let mut failed = None;
    if rs.metadata.deletion_timestamp.is_none() && pods.len() != want {
        failed = manage(ctx, &rs, &pods, want).await;
    }

    // The status tells what was there before this round, as upstream does; the
    // next round comes by itself with what was just written.
    let template = spec
        .template
        .as_ref()
        .and_then(|t| t.metadata.as_ref()?.labels.clone());
    let full = Selector::of_labels(&template.unwrap_or_default());
    let mut status = rs.status.clone().unwrap_or_default();
    status.replicas = pods.len() as i32;
    let count = |f: &dyn Fn(&Pod) -> bool| Some(pods.iter().filter(|p| f(p)).count() as i32);
    status.fully_labeled_replicas = count(&|p| full.matches_opt(&p.metadata.labels));
    status.ready_replicas = count(&is_ready);
    status.available_replicas = count(&|p| is_available(p, min_ready));
    status.terminating_replicas = Some(before as i32);
    let conditions = status.conditions.get_or_insert_with(Vec::new);
    let known = conditions.iter().any(|c| c.type_ == "ReplicaFailure");
    match &failed {
        Some(e) if !known => conditions.push(ReplicaSetCondition {
            type_: "ReplicaFailure".into(),
            status: "True".into(),
            last_transition_time: Some(now()),
            reason: Some(
                if pods.len() < want {
                    "FailedCreate"
                } else {
                    "FailedDelete"
                }
                .into(),
            ),
            message: Some(e.kube().map_or(e.to_string(), message)),
        }),
        None => conditions.retain(|c| c.type_ != "ReplicaFailure"),
        _ => {}
    }
    if conditions.is_empty() {
        status.conditions = None;
    }
    status.observed_generation = rs.metadata.generation;
    if same_status(rs.status.as_ref(), &status) {
        // Nothing new to say.
    } else {
        let mut new = (*rs).clone();
        // What was written meanwhile has to win.
        new.status = Some(status.clone());
        ctx.replace_status(&ctx.s.replica_sets, &new).await?;
    }
    if let Some(e) = failed {
        return Err(e);
    }
    if status.ready_replicas != status.available_replicas {
        if let Some(d) = next_available(pods.iter().map(|p| &**p), min_ready) {
            q.add_after(k.to_string(), d);
        }
    }
    Ok(())
}

/// Zero and absent are the same on the wire.
fn same_status(
    old: Option<&k8s_openapi::api::apps::v1::ReplicaSetStatus>,
    new: &k8s_openapi::api::apps::v1::ReplicaSetStatus,
) -> bool {
    let Some(old) = old else { return false };
    let z = |v: Option<i32>| v.unwrap_or(0);
    old.replicas == new.replicas
        && z(old.fully_labeled_replicas) == z(new.fully_labeled_replicas)
        && z(old.ready_replicas) == z(new.ready_replicas)
        && z(old.available_replicas) == z(new.available_replicas)
        && old.terminating_replicas == new.terminating_replicas
        && old.observed_generation == new.observed_generation
        && old.conditions.as_deref().unwrap_or_default()
            == new.conditions.as_deref().unwrap_or_default()
}

async fn manage(ctx: &Ctx, rs: &ReplicaSet, pods: &[Arc<Pod>], want: usize) -> Option<Error> {
    if pods.len() < want {
        let n = (want - pods.len()).min(BURST);
        let template = rs
            .spec
            .as_ref()
            .and_then(|s| s.template.clone())
            .unwrap_or_default();
        let pod = pod_from(rs, &template);
        let (_, failed) = slow_start(n, |_| ctx.create_pod(rs, &pod, FROM)).await;
        // In a namespace that is going nothing can be created, and trying
        // again does not help.
        return failed.filter(|e| {
            !e.kube()
                .is_some_and(cave_scheduler::client::is_namespace_terminating)
        });
    }
    let n = (pods.len() - want).min(BURST);
    let mut pods = pods.to_vec();
    let mut on: HashMap<String, usize> = HashMap::new();
    // The pods of all sets of the same Deployment count, so that a node which
    // has several of them gives one first.
    let siblings = match controller_of(&rs.metadata) {
        Some(o) => ctx.s.replica_sets.owned_by(&o.uid),
        None => ctx.s.replica_sets.get(&rs.key()).into_iter().collect(),
    };
    for s in siblings {
        for p in ctx.s.pods.owned_by(s.uid()).iter().filter(|p| is_active(p)) {
            *on.entry(node_name(p).to_string()).or_default() += 1;
        }
    }
    sort_for_deletion(&mut pods, |p| on.get(node_name(p)).copied().unwrap_or(0));
    let gone = pods.iter().take(n).map(|p| ctx.delete_pod(rs, p, FROM));
    all_of(gone).await.err()
}

/// The Deployment of a ReplicaSet.
pub fn deployment_key(rs: &ReplicaSet) -> Option<String> {
    owner_key::<Deployment>(&rs.metadata)
}
