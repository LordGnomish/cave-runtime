// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! PodDisruptionBudgets: how many pods may go at the moment
//! (`pkg/controller/disruption`).

use super::common::*;
use super::gc::Known;
use super::{Ctx, Work, key};
use cave_scheduler::client::events::reference;
use cave_scheduler::client::informer::{Delta, Object};
use cave_scheduler::client::queue::WorkQueue;
use cave_scheduler::client::selector::Selector;
use cave_scheduler::client::{is_conflict, is_not_found, now};
use futures::FutureExt;
use k8s_openapi::api::apps::v1::{Deployment, ReplicaSet, StatefulSet};
use k8s_openapi::api::core::v1::Pod;
use k8s_openapi::api::policy::v1::{PodDisruptionBudget, PodDisruptionBudgetStatus};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{Condition, OwnerReference, Time};
use k8s_openapi::apimachinery::pkg::util::intstr::IntOrString;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Duration;

const FROM: &str = "controllermanager";
const ALLOWED: &str = "DisruptionAllowed";
/// How long a pod that was allowed to go may take until it is asked to.
const TIMEOUT: Duration = Duration::from_secs(120);

pub fn start(ctx: &Arc<Ctx>) -> Work {
    let q: Arc<WorkQueue<String>> = Arc::default();
    let to = q.clone();
    ctx.s.budgets.on_change(move |d| to.add(key(&**d.object())));
    let (to, c) = (q.clone(), Arc::downgrade(ctx));
    ctx.s.pods.on_change(move |d| {
        let Some(c) = c.upgrade() else { return };
        let p = d.object();
        for b in
            c.s.budgets
                .in_namespace(p.metadata.namespace.as_deref().unwrap_or(""))
        {
            let sel = selector(&b);
            let old = matches!(d, Delta::Updated(o, _) if sel.matches_opt(&o.metadata.labels));
            if old || sel.matches_opt(&p.metadata.labels) {
                to.add(key(&*b));
            }
        }
    });
    let (c, stop, again) = (ctx.clone(), ctx.stop.clone(), q.clone());
    q.work("disruption", 2, stop, move |k| {
        let (c, q) = (c.clone(), again.clone());
        async move { sync(&c, &k, &q).await }
    })
    .boxed()
}

fn selector(b: &PodDisruptionBudget) -> Selector {
    Selector::of(b.spec.as_ref().and_then(|s| s.selector.as_ref()))
}

/// How many pods the controller of a pod wants. `None`: it cannot be found.
async fn wanted(ctx: &Ctx, ns: &str, o: &OwnerReference) -> Result<Option<(String, i32)>> {
    let some = |uid: &str, n: Option<i32>| Ok(Some((uid.to_string(), n.unwrap_or(1))));
    match o.kind.as_str() {
        "ReplicaSet" => {
            let Some(rs) = ctx
                .s
                .replica_sets
                .get_in(ns, &o.name)
                .filter(|r| r.uid() == o.uid)
            else {
                return Ok(None);
            };
            if let Some(d) = owner_in::<Deployment>(&ctx.s.deployments, &rs.metadata) {
                return some(d.uid(), d.spec.as_ref().and_then(|s| s.replicas));
            }
            let rs: &ReplicaSet = &rs;
            some(rs.uid(), rs.spec.as_ref().and_then(|s| s.replicas))
        }
        "StatefulSet" => {
            let s: Option<Arc<StatefulSet>> = ctx
                .s
                .stateful_sets
                .get_in(ns, &o.name)
                .filter(|s| s.uid() == o.uid);
            match s {
                Some(s) => some(s.uid(), s.spec.as_ref().and_then(|s| s.replicas)),
                None => Ok(None),
            }
        }
        _ => {
            // Anything that can be scaled says how many it wants.
            let Some(k) = ctx.all.of_kind(&o.api_version, &o.kind) else {
                return Ok(None);
            };
            let k: Known = k;
            match k.client(&ctx.client, ns).get_scale(&o.name).await {
                Ok(s) if s.metadata.uid.as_ref() == Some(&o.uid) => {
                    some(&o.uid, Some(s.spec.and_then(|s| s.replicas).unwrap_or(0)))
                }
                Ok(_) => Ok(None),
                Err(e) if is_not_found(&e) => Ok(None),
                Err(e) => Err(e.into()),
            }
        }
    }
}

async fn expected(ctx: &Ctx, b: &PodDisruptionBudget, pods: &[Arc<Pod>]) -> Result<i32> {
    let ns = b.metadata.namespace.as_deref().unwrap_or("");
    let mut sizes: HashMap<String, i32> = HashMap::new();
    let mut seen: HashMap<String, ()> = HashMap::new();
    let mut alone = false;
    for p in pods {
        let Some(o) = controller_of(&p.metadata) else {
            alone = true;
            continue;
        };
        if seen.insert(o.uid.clone(), ()).is_some() {
            continue;
        }
        match wanted(ctx, ns, o).await? {
            Some((uid, n)) => {
                sizes.insert(uid, n);
            }
            None => {
                let name = p.metadata.name.as_deref().unwrap_or("");
                return Err(Error::Other(format!(
                    "found no controllers for pod \"{name}\""
                )));
            }
        }
    }
    if alone {
        ctx.events.named(FROM).warning(
            reference(b),
            "UnmanagedPods",
            "Pods selected by this PodDisruptionBudget were found to be unmanaged. As a result, the \
             status of the PDB cannot be calculated correctly, which may result in undefined behavior. \
             To account for these pods please set \".spec.minAvailable\" field of the PDB to an integer value.",
        );
    }
    Ok(sizes.values().sum())
}

async fn sync(ctx: &Ctx, k: &str, q: &WorkQueue<String>) -> Result {
    let Some(b) = ctx.s.budgets.get(k) else {
        return Ok(());
    };
    match count(ctx, &b, q).await {
        Ok(()) => Ok(()),
        Err(e) if e.kube().is_some_and(is_conflict) => Err(e),
        Err(e) => {
            // When it cannot be counted, nobody may go.
            let mut new = (*b).clone();
            let s = new.status.get_or_insert_with(Default::default);
            s.disruptions_allowed = Some(0);
            set_condition(s, "False", "SyncFailed", e.to_string());
            if new != *b {
                ctx.replace_status(&ctx.s.budgets, &new).await?;
            }
            Err(e)
        }
    }
}

fn set_condition(s: &mut PodDisruptionBudgetStatus, status: &str, reason: &str, message: String) {
    let generation = s.observed_generation;
    let all = s.conditions.get_or_insert_with(Vec::new);
    let old = all
        .iter()
        .position(|c| c.type_ == ALLOWED)
        .map(|i| all.remove(i));
    let since = old
        .filter(|c| c.status == status)
        .map(|c| c.last_transition_time);
    all.push(Condition {
        type_: ALLOWED.into(),
        status: status.into(),
        reason: reason.into(),
        message,
        observed_generation: generation,
        last_transition_time: since.unwrap_or_else(now),
    });
}

async fn count(ctx: &Ctx, b: &PodDisruptionBudget, q: &WorkQueue<String>) -> Result {
    let spec = b.spec.clone().unwrap_or_default();
    let sel = selector(b);
    let mut pods = ctx
        .s
        .pods
        .in_namespace(b.metadata.namespace.as_deref().unwrap_or(""));
    pods.retain(|p| sel.matches_opt(&p.metadata.labels));
    if pods.is_empty() {
        ctx.events
            .named(FROM)
            .normal(reference(b), "NoPods", "No matching pods found");
    }
    let (total, needed) = match (&spec.max_unavailable, &spec.min_available) {
        (Some(m), _) => {
            let n = expected(ctx, b, &pods).await?;
            (n, (n - scaled(Some(m), n, true)).max(0))
        }
        (None, Some(IntOrString::Int(m))) => (pods.len() as i32, *m),
        (None, Some(m)) => {
            let n = expected(ctx, b, &pods).await?;
            (n, scaled(Some(m), n, true))
        }
        (None, None) => (0, 0),
    };
    // Pods that were allowed to go and have not been asked to yet.
    let old = b.status.clone().unwrap_or_default();
    let mut leaving: BTreeMap<String, Time> = BTreeMap::new();
    let mut next: Option<Duration> = None;
    for p in pods.iter().filter(|p| !is_going(p)) {
        let name = p.metadata.name.clone().unwrap_or_default();
        let Some(t) = old.disrupted_pods.as_ref().and_then(|d| d.get(&name)) else {
            continue;
        };
        let left = TIMEOUT.saturating_sub(since(t));
        if left.is_zero() {
            let m = format!(
                "Pod was expected by PDB {} to be deleted but it wasn't",
                b.key()
            );
            ctx.events
                .named(FROM)
                .warning(reference(&**p), "NotDeleted", m);
            continue;
        }
        next = Some(next.map_or(left, |n| n.min(left)));
        leaving.insert(name, t.clone());
    }
    let healthy = pods
        .iter()
        .filter(|p| !is_going(p) && is_ready(p))
        .filter(|p| !leaving.contains_key(p.metadata.name.as_deref().unwrap_or("")))
        .count() as i32;
    let allowed = if total <= 0 {
        0
    } else {
        (healthy - needed).max(0)
    };
    let mut new = PodDisruptionBudgetStatus {
        current_healthy: Some(healthy),
        desired_healthy: Some(needed),
        expected_pods: Some(total),
        disruptions_allowed: Some(allowed),
        disrupted_pods: (!leaving.is_empty()).then_some(leaving),
        observed_generation: b.metadata.generation,
        conditions: old.conditions.clone(),
    };
    let (status, reason) = if allowed > 0 {
        ("True", "SufficientPods")
    } else {
        ("False", "InsufficientPods")
    };
    set_condition(&mut new, status, reason, String::new());
    if let Some(d) = next {
        q.add_after(b.key(), d);
    }
    if b.status.as_ref() == Some(&new) {
        return Ok(());
    }
    let mut b = b.clone();
    b.status = Some(new);
    ctx.replace_status(&ctx.s.budgets, &b).await?;
    Ok(())
}
