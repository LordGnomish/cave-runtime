// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! ResourceQuotas: what a namespace uses (`pkg/controller/resourcequota`,
//! `pkg/quota/v1`).
//!
//! The apiserver counts up itself when something is created. This controller
//! counts anew when something ends or goes, when the limits change, and once
//! in a while.

use super::common::*;
use super::{Ctx, Work, key};
use cave_scheduler::client::informer::Delta;
use cave_scheduler::client::quantity::Quantity;
use cave_scheduler::client::queue::WorkQueue;
use futures::FutureExt;
use k8s_openapi::api::core::v1::{
    Container, PersistentVolumeClaim, Pod, PodAffinityTerm, ResourceQuota, ResourceRequirements,
    ScopedResourceSelectorRequirement, Service,
};
use k8s_openapi::apimachinery::pkg::api::resource::Quantity as ApiQuantity;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

type List = BTreeMap<String, Quantity>;

/// Several ends at once are counted together.
const PAUSE: Duration = Duration::from_millis(200);

pub fn start(ctx: &Arc<Ctx>) -> Work {
    let q: Arc<WorkQueue<String>> = Arc::default();
    let to = q.clone();
    ctx.s.quotas.on_change(move |d| {
        let r = d.object();
        // A count of the apiserver is no reason to count.
        let limits = |r: &ResourceQuota| r.spec.as_ref().and_then(|s| s.hard.clone());
        let known = r.status.as_ref().and_then(|s| s.hard.clone());
        if !matches!(d, Delta::Deleted(_)) && (limits(r) != known || matches!(d, Delta::Added(_))) {
            to.add(key(&**r));
        }
    });
    let (to, c) = (q.clone(), Arc::downgrade(ctx));
    let all = move |ns: Option<&String>| {
        for r in c
            .upgrade()
            .iter()
            .flat_map(|c| c.s.quotas.in_namespace(ns.map_or("", |n| n)))
        {
            to.add_after(key(&*r), PAUSE);
        }
    };
    let all = Arc::new(all);
    let a = all.clone();
    ctx.s.pods.on_change(move |d| {
        let ends = match d {
            Delta::Updated(old, p) => counts(old) && !counts(p),
            Delta::Deleted(_) => true,
            Delta::Added(_) => false,
        };
        if ends {
            a(d.object().metadata.namespace.as_ref());
        }
    });
    let a = all.clone();
    ctx.s.services.on_change(move |d| {
        if matches!(d, Delta::Updated(..)) {
            a(d.object().metadata.namespace.as_ref());
        }
    });
    ctx.all.on_change(move |_, d| {
        if matches!(d, Delta::Deleted(_)) {
            all(d.object().metadata.namespace.as_ref());
        }
    });
    let (c, stop) = (ctx.clone(), ctx.stop.clone());
    let again = q.clone();
    let work = q.work("quota", 5, stop, move |k| {
        let c = c.clone();
        async move { sync(&c, &k).await }
    });
    let c = ctx.clone();
    async move {
        let whole = async {
            loop {
                tokio::time::sleep(c.config.quota_period).await;
                c.s.quotas.list().iter().for_each(|r| again.add(key(&**r)));
            }
        };
        tokio::select! {
            _ = work => {}
            _ = whole => {}
        }
    }
    .boxed()
}

fn add(to: &mut List, k: &str, q: Quantity) {
    let e = to.entry(k.to_string()).or_insert(Quantity::ZERO);
    *e = *e + q;
}

fn most(to: &mut List, from: &List) {
    for (k, q) in from {
        let e = to.entry(k.clone()).or_insert(*q);
        if q.cmp_amount(e).is_gt() {
            *e = *q;
        }
    }
}

type Which = fn(&ResourceRequirements) -> Option<&BTreeMap<String, ApiQuantity>>;

/// What the containers of a pod ask for together, or may use at most.
fn sum(p: &Pod, which: Which) -> List {
    let Some(spec) = &p.spec else {
        return List::new();
    };
    let list = |c: Option<&ResourceRequirements>| -> List {
        let l = c.and_then(which).into_iter().flatten();
        l.map(|(k, q)| (k.clone(), Quantity::from_api(q))).collect()
    };
    let one = |c: &Container| list(c.resources.as_ref());
    let plus = |to: &mut List, l: &List| l.iter().for_each(|(k, q)| add(to, k, *q));
    let mut total = List::new();
    spec.containers
        .iter()
        .for_each(|c| plus(&mut total, &one(c)));
    let (mut beside, mut init) = (List::new(), List::new());
    for c in spec.init_containers.iter().flatten() {
        let mut l = one(c);
        if c.restart_policy.as_deref() == Some("Always") {
            plus(&mut total, &l);
            plus(&mut beside, &l);
            l = beside.clone();
        } else {
            plus(&mut l, &beside);
        }
        most(&mut init, &l);
    }
    most(&mut total, &init);
    for (k, q) in list(spec.resources.as_ref()) {
        total.insert(k, q);
    }
    for (k, q) in spec.overhead.iter().flatten() {
        if total.contains_key(k) {
            add(&mut total, k, Quantity::from_api(q));
        }
    }
    total
}

/// A pod that has ended, or should have by now, needs nothing.
fn counts(p: &Pod) -> bool {
    let late = p.metadata.deletion_timestamp.as_ref().is_some_and(|t| {
        // The time of deletion already has the grace period in it.
        let grace = p.metadata.deletion_grace_period_seconds.unwrap_or(0).max(0) as u64;
        since(t) > Duration::from_secs(grace)
    });
    !has_ended(p) && !late
}

fn pod_usage(p: &Pod) -> List {
    let mut u = List::new();
    add(&mut u, "count/pods", Quantity::of(1));
    if !counts(p) {
        return u;
    }
    add(&mut u, "pods", Quantity::of(1));
    for (k, q) in sum(p, |r| r.requests.as_ref()) {
        let plain = matches!(k.as_str(), "cpu" | "memory" | "ephemeral-storage");
        if plain || k.starts_with("hugepages-") {
            add(&mut u, &k, q);
        }
        if plain || k.starts_with("hugepages-") || k.contains('/') {
            add(&mut u, &format!("requests.{k}"), q);
        }
    }
    for (k, q) in sum(p, |r| r.limits.as_ref()) {
        if matches!(k.as_str(), "cpu" | "memory" | "ephemeral-storage") {
            add(&mut u, &format!("limits.{k}"), q);
        }
    }
    u
}

fn service_usage(s: &Service) -> List {
    let mut u = List::new();
    let spec = s.spec.clone().unwrap_or_default();
    let ports = spec.ports.unwrap_or_default();
    let kind = spec.type_.as_deref().unwrap_or("");
    add(&mut u, "count/services", Quantity::of(1));
    add(&mut u, "services", Quantity::of(1));
    let node_ports = match kind {
        "NodePort" => ports.len(),
        "LoadBalancer" if spec.allocate_load_balancer_node_ports == Some(false) => ports
            .iter()
            .filter(|p| p.node_port.unwrap_or(0) != 0)
            .count(),
        "LoadBalancer" => ports.len(),
        _ => 0,
    };
    add(
        &mut u,
        "services.nodeports",
        Quantity::of(node_ports as i64),
    );
    add(
        &mut u,
        "services.loadbalancers",
        Quantity::of(i64::from(kind == "LoadBalancer")),
    );
    u
}

fn claim_usage(c: &PersistentVolumeClaim) -> List {
    let mut u = List::new();
    let spec = c.spec.clone().unwrap_or_default();
    let note = c.metadata.annotations.as_ref();
    let class = note
        .and_then(|a| a.get("volume.beta.kubernetes.io/storage-class").cloned())
        .or(spec.storage_class_name)
        .filter(|s| !s.is_empty());
    let mut both = |k: &str, q: Quantity| {
        add(&mut u, k, q);
        if let Some(c) = &class {
            add(&mut u, &format!("{c}.storageclass.storage.k8s.io/{k}"), q);
        }
    };
    both("persistentvolumeclaims", Quantity::of(1));
    let get = |l: Option<&BTreeMap<String, ApiQuantity>>| {
        l.and_then(|l| l.get("storage")).map(Quantity::from_api)
    };
    let asked = get(spec.resources.as_ref().and_then(|r| r.requests.as_ref()));
    let given = get(c
        .status
        .as_ref()
        .and_then(|s| s.allocated_resources.as_ref()));
    if let Some(q) = asked {
        let q = given.filter(|g| g.cmp_amount(&q).is_gt()).unwrap_or(q);
        both("requests.storage", q);
    }
    add(&mut u, "count/persistentvolumeclaims", Quantity::of(1));
    u
}

/// Neither asks for anything nor has a limit.
fn is_best_effort(p: &Pod) -> bool {
    let Some(spec) = &p.spec else { return true };
    let none = |r: &Option<ResourceRequirements>| {
        r.as_ref().is_none_or(|r| {
            let l = r.requests.iter().flatten().chain(r.limits.iter().flatten());
            l.filter(|(k, _)| matches!(k.as_str(), "cpu" | "memory"))
                .all(|(_, q)| Quantity::from_api(q).is_zero())
        })
    };
    none(&spec.resources)
        && spec
            .containers
            .iter()
            .chain(spec.init_containers.iter().flatten())
            .all(|c| none(&c.resources))
}

fn looks_abroad(p: &Pod) -> bool {
    let abroad = |t: &PodAffinityTerm| {
        t.namespaces.as_ref().is_some_and(|n| !n.is_empty()) || t.namespace_selector.is_some()
    };
    let Some(a) = p.spec.as_ref().and_then(|s| s.affinity.as_ref()) else {
        return false;
    };
    let (near, far) = (a.pod_affinity.as_ref(), a.pod_anti_affinity.as_ref());
    let hard = near
        .and_then(|a| {
            a.required_during_scheduling_ignored_during_execution
                .as_ref()
        })
        .into_iter()
        .chain(far.and_then(|a| {
            a.required_during_scheduling_ignored_during_execution
                .as_ref()
        }));
    let soft = near
        .and_then(|a| {
            a.preferred_during_scheduling_ignored_during_execution
                .as_ref()
        })
        .into_iter()
        .chain(far.and_then(|a| {
            a.preferred_during_scheduling_ignored_during_execution
                .as_ref()
        }));
    hard.flatten().any(abroad) || soft.flatten().any(|t| abroad(&t.pod_affinity_term))
}

fn in_scope(p: &Pod, s: &ScopedResourceSelectorRequirement) -> bool {
    let limited = p
        .spec
        .as_ref()
        .is_some_and(|s| s.active_deadline_seconds.is_some_and(|d| d >= 0));
    match s.scope_name.as_str() {
        "Terminating" => limited,
        "NotTerminating" => !limited,
        "BestEffort" => is_best_effort(p),
        "NotBestEffort" => !is_best_effort(p),
        "CrossNamespacePodAffinity" => looks_abroad(p),
        "PriorityClass" => {
            let class = p
                .spec
                .as_ref()
                .and_then(|s| s.priority_class_name.clone())
                .filter(|c| !c.is_empty());
            let listed = |c: &String| s.values.iter().flatten().any(|v| v == c);
            match s.operator.as_str() {
                "Exists" => class.is_some(),
                "DoesNotExist" => class.is_none(),
                "In" => class.is_some_and(|c| listed(&c)),
                "NotIn" => class.is_none_or(|c| !listed(&c)),
                _ => false,
            }
        }
        _ => false,
    }
}

async fn sync(ctx: &Ctx, k: &str) -> Result {
    let Some(r) = ctx.s.quotas.get(k) else {
        return Ok(());
    };
    let spec = r.spec.clone().unwrap_or_default();
    let hard = spec.hard.clone().unwrap_or_default();
    let ns = r.metadata.namespace.as_deref().unwrap_or("");
    let old = r.status.clone().unwrap_or_default();
    let scopes: Vec<ScopedResourceSelectorRequirement> = spec
        .scopes
        .iter()
        .flatten()
        .map(|s| ScopedResourceSelectorRequirement {
            scope_name: s.clone(),
            operator: "Exists".into(),
            values: None,
        })
        .chain(
            spec.scope_selector
                .iter()
                .flat_map(|s| s.match_expressions.iter().flatten().cloned()),
        )
        .collect();
    let mut used = List::new();
    let mut plus = |l: List| l.into_iter().for_each(|(k, q)| add(&mut used, &k, q));
    for p in ctx
        .s
        .pods
        .in_namespace(ns)
        .iter()
        .filter(|p| scopes.iter().all(|s| in_scope(p, s)))
    {
        plus(pod_usage(p));
    }
    if scopes.is_empty() {
        ctx.s
            .services
            .in_namespace(ns)
            .iter()
            .for_each(|s| plus(service_usage(s)));
        ctx.s
            .claims
            .in_namespace(ns)
            .iter()
            .for_each(|c| plus(claim_usage(c)));
    }
    let mut out: BTreeMap<String, ApiQuantity> = BTreeMap::new();
    for name in hard.keys() {
        let resource = match name.as_str() {
            "configmaps" | "secrets" | "resourcequotas" | "replicationcontrollers" => name.as_str(),
            n => n.strip_prefix("count/").unwrap_or(""),
        };
        let special = ["pods", "services", "persistentvolumeclaims"].contains(&resource);
        let q = if !resource.is_empty() && !special {
            match ctx.all.store(resource) {
                Some(s) if scopes.is_empty() => Quantity::of(s.in_namespace(ns).len() as i64),
                Some(_) => Quantity::ZERO,
                None => {
                    // Not known (yet): what was counted before stays.
                    if let Some(q) = old.used.as_ref().and_then(|u| u.get(name)) {
                        out.insert(name.clone(), q.clone());
                    }
                    continue;
                }
            }
        } else {
            used.get(name).copied().unwrap_or(Quantity::ZERO)
        };
        out.insert(name.clone(), q.to_api());
    }
    let same = old.hard.as_ref() == Some(&hard)
        && old.used.as_ref().is_some_and(|u| {
            u.len() == out.len()
                && u.iter().all(|(k, a)| {
                    out.get(k).is_some_and(|b| {
                        Quantity::from_api(a)
                            .cmp_amount(&Quantity::from_api(b))
                            .is_eq()
                    })
                })
        });
    if same {
        return Ok(());
    }
    let mut new = (*r).clone();
    let s = new.status.get_or_insert_with(Default::default);
    s.hard = Some(hard);
    s.used = Some(out);
    ctx.replace_status(&ctx.s.quotas, &new).await?;
    Ok(())
}
