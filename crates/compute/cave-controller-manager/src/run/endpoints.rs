// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! EndpointSlices: the addresses behind a Service
//! (`pkg/controller/endpointslice`, `k8s.io/endpointslice`).

use super::common::*;
use super::{Ctx, Work, key};
use cave_scheduler::client::informer::{Delta, Object, namespace_index};
use cave_scheduler::client::is_namespace_terminating;
use cave_scheduler::client::queue::WorkQueue;
use cave_scheduler::client::selector::{Labels, Selector};
use futures::FutureExt;
use k8s_openapi::api::core::v1::{Node, ObjectReference, Pod, Service, ServicePort};
use k8s_openapi::api::discovery::v1::{
    Endpoint, EndpointConditions, EndpointHints, EndpointPort, EndpointSlice, ForNode, ForZone,
};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;
use k8s_openapi::apimachinery::pkg::util::intstr::IntOrString;
use k8s_openapi::jiff::Timestamp;
use std::collections::{BTreeMap, HashMap};
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const SERVICE: &str = "kubernetes.io/service-name";
const MANAGED_BY: &str = "endpointslice.kubernetes.io/managed-by";
const ME: &str = "endpointslice-controller.k8s.io";
const TRIGGER: &str = "endpoints.kubernetes.io/last-change-trigger-time";
const HEADLESS: &str = "service.kubernetes.io/headless";
const ZONE: &str = "topology.kubernetes.io/zone";
/// Endpoints of one slice.
const FULL: usize = 100;
/// Changes of pods are collected for a moment, so that a rollout does not
/// write a slice for every pod.
const PAUSE: Duration = Duration::from_millis(100);

/// The times at which the pods of a Service became ready or stopped to be, as
/// they were in the round before. Whoever measures how long a change takes to
/// arrive at the proxies reads the annotation that comes of it.
type Times = Mutex<HashMap<String, HashMap<String, Timestamp>>>;

/// What caused this round: the first change since the last one.
fn cause(times: &Times, k: &str, s: &Service, pods: &[Arc<Pod>]) -> Option<Timestamp> {
    let now: HashMap<String, Timestamp> = pods
        .iter()
        .filter_map(|p| {
            let t = pod_condition(p, "Ready")?.last_transition_time.as_ref()?.0;
            Some((p.metadata.name.clone()?, t))
        })
        .collect();
    let mut all = times.lock().unwrap_or_else(|e| e.into_inner());
    let Some(before) = all.insert(k.to_string(), now.clone()) else {
        return s.metadata.creation_timestamp.as_ref().map(|t| t.0);
    };
    now.iter()
        .filter(|(p, t)| before.get(*p).is_none_or(|b| b < *t))
        .map(|(_, t)| *t)
        .min()
}

fn note_cause(s: &mut EndpointSlice, t: Option<Timestamp>) {
    match t {
        Some(t) => {
            let notes = s.metadata.annotations.get_or_insert_with(BTreeMap::new);
            notes.insert(TRIGGER.into(), t.to_string());
        }
        None => {
            if let Some(notes) = &mut s.metadata.annotations {
                notes.remove(TRIGGER);
            }
        }
    }
}

pub fn start(ctx: &Arc<Ctx>) -> Work {
    let q: Arc<WorkQueue<String>> = Arc::default();
    let to = q.clone();
    ctx.s
        .services
        .on_change(move |d| to.add(key(&**d.object())));
    let to = q.clone();
    ctx.s.slices.on_change(move |d| {
        let m = &d.object().metadata;
        if let Some(name) = m
            .labels
            .as_ref()
            .filter(|l| is_mine(l))
            .and_then(|l| l.get(SERVICE))
        {
            to.add(format!("{}/{name}", m.namespace.as_deref().unwrap_or("")));
        }
    });
    let (to, c) = (q.clone(), Arc::downgrade(ctx));
    ctx.s.pods.on_change(move |d| {
        let Some(c) = c.upgrade() else { return };
        let (old, p) = match d {
            Delta::Updated(a, b) => (Some(a), b),
            _ => (None, d.object()),
        };
        if old.is_some_and(|o| !matters(o, p)) {
            return;
        }
        for s in c.s.services.by(&namespace_index(
            p.metadata.namespace.as_deref().unwrap_or(""),
        )) {
            let Some(sel) = selector(&s) else { continue };
            if sel.matches_opt(&p.metadata.labels)
                || old.is_some_and(|o| sel.matches_opt(&o.metadata.labels))
            {
                to.add_after(key(&*s), PAUSE);
            }
        }
    });
    let (to, c) = (q.clone(), Arc::downgrade(ctx));
    ctx.s.nodes.on_change(move |d| {
        // The zone of a node is in the endpoints.
        let zone = |n: &Node| {
            n.metadata
                .labels
                .as_ref()
                .and_then(|l| l.get(ZONE).cloned())
        };
        if matches!(d, Delta::Updated(a, b) if zone(a) == zone(b)) {
            return;
        }
        let name = d.object().metadata.name.clone().unwrap_or_default();
        let Some(c) = c.upgrade() else { return };
        for p in
            c.s.pods
                .by(&cave_scheduler::client::informer::node_index(&name))
        {
            for s in
                c.s.services
                    .in_namespace(p.metadata.namespace.as_deref().unwrap_or(""))
            {
                if selector(&s).is_some_and(|x| x.matches_opt(&p.metadata.labels)) {
                    to.add_after(key(&*s), PAUSE);
                }
            }
        }
    });
    let (c, stop) = (ctx.clone(), ctx.stop.clone());
    let times: Arc<Times> = Arc::default();
    q.work("endpointslice", 5, stop, move |k| {
        let (c, t) = (c.clone(), times.clone());
        async move { sync(&c, &k, &t).await }
    })
    .boxed()
}

fn is_mine(l: &Labels) -> bool {
    l.get(MANAGED_BY).is_some_and(|m| m == ME)
}

/// `None` for a Service whose endpoints somebody else writes.
fn selector(s: &Service) -> Option<Selector> {
    let sel = s.spec.as_ref()?.selector.as_ref()?;
    (!sel.is_empty()).then(|| Selector::of_labels(sel))
}

/// The change of a pod can change its endpoint.
fn matters(a: &Pod, b: &Pod) -> bool {
    let ips = |p: &Pod| p.status.as_ref().and_then(|s| s.pod_ips.clone());
    let host = |p: &Pod| {
        p.spec
            .as_ref()
            .map(|s| (s.hostname.clone(), s.subdomain.clone()))
    };
    a.metadata.labels != b.metadata.labels
        || is_going(a) != is_going(b)
        || is_ready(a) != is_ready(b)
        || has_ended(a) != has_ended(b)
        || ips(a) != ips(b)
        || node_name(a) != node_name(b)
        || host(a) != host(b)
}

fn target(p: &Pod, port: &ServicePort) -> Option<i32> {
    let named = |name: &str| {
        let spec = p.spec.as_ref()?;
        let sidecars = spec
            .init_containers
            .iter()
            .flatten()
            .filter(|c| c.restart_policy.as_deref() == Some("Always"));
        let protocol = |p: &Option<String>| p.clone().unwrap_or("TCP".into());
        spec.containers
            .iter()
            .chain(sidecars)
            .flat_map(|c| c.ports.iter().flatten())
            .find(|c| {
                c.name.as_deref() == Some(name) && protocol(&c.protocol) == protocol(&port.protocol)
            })
            .map(|c| c.container_port)
    };
    match &port.target_port {
        None => Some(port.port),
        Some(IntOrString::Int(0)) => Some(port.port),
        Some(IntOrString::Int(n)) => Some(*n),
        Some(IntOrString::String(s)) if s.is_empty() => Some(port.port),
        Some(IntOrString::String(s)) => named(s),
    }
}

fn is_headless(s: &Service) -> bool {
    s.spec.as_ref().and_then(|s| s.cluster_ip.as_deref()) == Some("None")
}

fn ports(s: &Service, p: &Pod) -> Vec<EndpointPort> {
    let all = s.spec.iter().flat_map(|s| s.ports.iter().flatten());
    all.filter_map(|port| {
        Some(EndpointPort {
            name: Some(port.name.clone().unwrap_or_default()),
            port: Some(target(p, port)?),
            protocol: Some(port.protocol.clone().unwrap_or("TCP".into())),
            app_protocol: port.app_protocol.clone(),
        })
    })
    .collect()
}

fn endpoint(s: &Service, p: &Pod, node: Option<&Node>, v6: bool) -> Option<Endpoint> {
    let ips = p.status.iter().flat_map(|s| s.pod_ips.iter().flatten());
    let addresses: Vec<String> = ips
        .filter_map(|i| i.ip.parse::<IpAddr>().ok())
        .filter(|i| i.is_ipv6() == v6)
        .map(|i| i.to_string())
        .collect();
    if addresses.is_empty() {
        return None;
    }
    let spec = s.spec.as_ref()?;
    let (serving, terminating) = (is_ready(p), is_going(p));
    let all = spec.publish_not_ready_addresses == Some(true);
    let pod = p.spec.as_ref()?;
    let own_name = pod.hostname.as_ref().is_some_and(|h| !h.is_empty())
        && pod.subdomain == s.metadata.name
        && p.metadata.namespace == s.metadata.namespace;
    Some(Endpoint {
        addresses,
        conditions: Some(EndpointConditions {
            ready: Some(all || (serving && !terminating)),
            serving: Some(serving),
            terminating: Some(terminating),
        }),
        hostname: pod.hostname.clone().filter(|_| own_name),
        node_name: pod.node_name.clone().filter(|n| !n.is_empty()),
        zone: node
            .and_then(|n| n.metadata.labels.as_ref()?.get(ZONE).cloned())
            .filter(|z| !z.is_empty()),
        target_ref: Some(ObjectReference {
            kind: Some("Pod".into()),
            namespace: p.metadata.namespace.clone(),
            name: p.metadata.name.clone(),
            uid: p.metadata.uid.clone(),
            ..Default::default()
        }),
        ..Default::default()
    })
}

/// Endpoints near the client are preferred when the Service says so.
fn hint(s: &Service, eps: &mut [&mut Endpoint]) {
    let how = s
        .spec
        .as_ref()
        .and_then(|s| s.traffic_distribution.clone())
        .unwrap_or_default();
    let zones = matches!(
        how.as_str(),
        "PreferClose" | "PreferSameZone" | "PreferSameNode"
    );
    let ready = |e: &Endpoint| e.conditions.as_ref().and_then(|c| c.ready) == Some(true);
    // Without a zone for everyone the hints would leave somebody out.
    let known = eps.iter().filter(|e| ready(e)).all(|e| e.zone.is_some());
    for e in eps.iter_mut() {
        let on = zones && known && ready(e);
        e.hints = on.then(|| EndpointHints {
            for_zones: e.zone.clone().map(|name| vec![ForZone { name }]),
            for_nodes: e
                .node_name
                .clone()
                .filter(|_| how == "PreferSameNode")
                .map(|name| vec![ForNode { name }]),
        });
    }
}

fn labels(s: &Service) -> Labels {
    let mut l = s.metadata.labels.clone().unwrap_or_default();
    for k in [SERVICE, MANAGED_BY, HEADLESS] {
        l.remove(k);
    }
    if s.spec
        .as_ref()
        .and_then(|s| s.cluster_ip.as_deref())
        .is_none_or(|i| i.is_empty())
        || is_headless(s)
    {
        l.insert(HEADLESS.into(), String::new());
    }
    l.insert(SERVICE.into(), s.metadata.name.clone().unwrap_or_default());
    l.insert(MANAGED_BY.into(), ME.into());
    l
}

fn target_of(e: &Endpoint) -> (Vec<String>, Option<String>) {
    let mut a = e.addresses.clone();
    a.sort();
    (a, e.target_ref.as_ref().and_then(|r| r.uid.clone()))
}

async fn sync(ctx: &Ctx, k: &str, times: &Times) -> Result {
    let (ns, name) = cave_scheduler::client::informer::split_key(k);
    let of_service = |s: &EndpointSlice| {
        s.metadata
            .labels
            .as_ref()
            .is_some_and(|l| is_mine(l) && l.get(SERVICE).is_some_and(|n| n == name))
    };
    // A Service that is gone takes its slices with it, as their owner.
    let Some(service) = ctx.s.services.get(k) else {
        times.lock().unwrap_or_else(|e| e.into_inner()).remove(k);
        return Ok(());
    };
    let Some(sel) = selector(&service) else {
        return Ok(());
    };
    let mut slices = ctx.s.slices.in_namespace(ns);
    slices.retain(|s| of_service(s) && s.metadata.deletion_timestamp.is_none());
    slices.sort_by_key(|s| s.metadata.name.clone());

    let spec = service.spec.clone().unwrap_or_default();
    let families = spec.ip_families.clone().unwrap_or_default();
    let mut kinds: Vec<(&str, bool)> = Vec::new();
    for (family, kind, v6) in [("IPv4", "IPv4", false), ("IPv6", "IPv6", true)] {
        let by_ip = spec
            .cluster_ip
            .as_ref()
            .and_then(|i| i.parse::<IpAddr>().ok());
        let on = if families.is_empty() {
            by_ip.is_none_or(|i| i.is_ipv6() == v6)
        } else {
            families.iter().any(|f| f == family)
        };
        if on {
            kinds.push((kind, v6));
        }
    }
    let mut pods = ctx.s.pods.in_namespace(ns);
    pods.retain(|p| sel.matches_opt(&p.metadata.labels) && !has_ended(p));
    pods.sort_by_key(|p| p.metadata.name.clone());
    let trigger = cause(times, k, &service, &pods);

    let labels = labels(&service);
    let mine = |s: &EndpointSlice| {
        s.metadata
            .owner_references
            .iter()
            .flatten()
            .any(|r| r.uid == service.uid())
    };
    let (mut create, mut update, mut gone) = (Vec::new(), Vec::new(), Vec::new());
    let mut skipped = None;
    for s in &slices {
        if !kinds.iter().any(|(k, _)| *k == s.address_type) || !mine(s) {
            gone.push(s.clone());
        }
    }
    for (kind, v6) in kinds {
        // Pods whose named ports have different numbers go into other slices.
        let mut groups: BTreeMap<String, (Vec<EndpointPort>, Vec<Endpoint>)> = BTreeMap::new();
        for p in &pods {
            let node = ctx.s.nodes.get(node_name(p));
            let publishes = spec.publish_not_ready_addresses == Some(true);
            let has_ip = p
                .status
                .as_ref()
                .is_some_and(|s| s.pod_ips.as_ref().is_some_and(|i| !i.is_empty()));
            if !has_ip {
                continue;
            }
            if node.is_none() && !publishes {
                skipped = Some(format!("the node of pod {} is not known", p.key()));
                continue;
            }
            let ports = ports(&service, p);
            let g = groups.entry(ports_key(&ports)).or_insert((ports, vec![]));
            g.1.extend(endpoint(&service, p, node.as_deref(), v6));
        }
        {
            let mut all: Vec<&mut Endpoint> =
                groups.values_mut().flat_map(|g| g.1.iter_mut()).collect();
            hint(&service, &mut all);
        }
        let existing: Vec<_> = slices
            .iter()
            .filter(|s| s.address_type == kind && mine(s))
            .cloned()
            .collect();
        let mut kept = 0;
        let mut drop_list = Vec::new();
        let mut made = Vec::new();
        for (k, (ports, eps)) in &mut groups {
            let same: Vec<_> = existing
                .iter()
                .filter(|s| ports_key(s.ports.as_deref().unwrap_or_default()) == *k)
                .cloned()
                .collect();
            let (up, down, new) = fit(same, std::mem::take(eps), &labels);
            kept += existing
                .iter()
                .filter(|s| ports_key(s.ports.as_deref().unwrap_or_default()) == *k)
                .count()
                - down.len();
            update.extend(up);
            drop_list.extend(down);
            made.extend(new.into_iter().map(|e| (ports.clone(), e)));
        }
        for s in &existing {
            if !groups.contains_key(&ports_key(s.ports.as_deref().unwrap_or_default())) {
                drop_list.push(s.clone());
            }
        }
        if kept == 0 && made.is_empty() {
            // There is always a slice, also without endpoints.
            let empty = |s: &&EndpointSlice| {
                s.ports.as_ref().is_none_or(|p| p.is_empty())
                    && eps_of(s).is_empty()
                    && s.metadata.labels.as_ref() == Some(&labels)
            };
            if drop_list.len() == 1 && empty(&&*drop_list[0]) {
                drop_list.clear();
            } else {
                made.push((vec![], vec![]));
            }
        }
        for (ports, endpoints) in made {
            // One that is not needed any more is used again.
            if let Some(old) = drop_list.pop() {
                let mut s = (*old).clone();
                s.ports = Some(ports);
                s.endpoints = Some(endpoints);
                s.metadata.labels = Some(labels.clone());
                update.push(s);
                continue;
            }
            create.push(EndpointSlice {
                metadata: ObjectMeta {
                    generate_name: Some(format!("{name}-")),
                    namespace: Some(ns.into()),
                    labels: Some(labels.clone()),
                    owner_references: Some(vec![controller_ref(&*service)]),
                    ..Default::default()
                },
                address_type: kind.into(),
                endpoints: Some(endpoints),
                ports: Some(ports),
            });
        }
        gone.extend(drop_list);
    }
    if service.metadata.deletion_timestamp.is_none() {
        for s in &mut create {
            note_cause(s, trigger);
            match ctx.create(&ctx.s.slices, &*s).await {
                Err(e) if is_namespace_terminating(&e) => return Ok(()),
                r => r?,
            };
        }
    }
    for s in &mut update {
        note_cause(s, trigger);
        ctx.replace(&ctx.s.slices, &*s).await?;
    }
    for s in &gone {
        ctx.delete(&ctx.s.slices, &**s, None).await?;
    }
    skipped.map_or(Ok(()), |s| Err(Error::Other(s)))
}

fn eps_of(s: &EndpointSlice) -> &[Endpoint] {
    s.endpoints.as_deref().unwrap_or_default()
}

fn ports_key(p: &[EndpointPort]) -> String {
    let mut all: Vec<String> = p
        .iter()
        .map(|p| {
            format!(
                "{:?}/{:?}/{:?}/{:?}",
                p.name.as_deref().unwrap_or(""),
                p.port,
                p.protocol,
                p.app_protocol
            )
        })
        .collect();
    all.sort();
    all.join(",")
}

type Fit = (
    Vec<EndpointSlice>,
    Vec<Arc<EndpointSlice>>,
    Vec<Vec<Endpoint>>,
);

/// Puts endpoints into slices with as few writes as possible: those to
/// change, those to delete, and the endpoints of new ones.
fn fit(slices: Vec<Arc<EndpointSlice>>, eps: Vec<Endpoint>, labels: &Labels) -> Fit {
    let mut want: BTreeMap<_, Endpoint> = eps.into_iter().map(|e| (target_of(&e), e)).collect();
    let (mut changed, mut same, mut gone) = (Vec::new(), Vec::new(), Vec::new());
    for s in slices {
        let now: Vec<Endpoint> = eps_of(&s)
            .iter()
            .filter_map(|e| want.remove(&target_of(e)))
            .collect();
        if now.is_empty() {
            gone.push(s);
        } else if now != eps_of(&s) || s.metadata.labels.as_ref() != Some(labels) {
            let mut new = (*s).clone();
            new.endpoints = Some(now);
            new.metadata.labels = Some(labels.clone());
            changed.push(new);
        } else {
            same.push(s);
        }
    }
    let mut rest: Vec<Endpoint> = want.into_values().collect();
    changed.sort_by_key(|s| std::cmp::Reverse(eps_of(s).len()));
    for s in &mut changed {
        let room = FULL.saturating_sub(eps_of(s).len()).min(rest.len());
        s.endpoints
            .get_or_insert_with(Vec::new)
            .extend(rest.drain(..room));
    }
    // What is left goes into one slice that has room for all of it, the
    // fullest first, or into new ones.
    if !rest.is_empty() && rest.len() < FULL {
        same.sort_by_key(|s| std::cmp::Reverse(eps_of(s).len()));
        if let Some(s) = same.iter().find(|s| eps_of(s).len() + rest.len() <= FULL) {
            let mut new = (**s).clone();
            new.endpoints.get_or_insert_with(Vec::new).append(&mut rest);
            changed.push(new);
        }
    }
    let mut new = Vec::new();
    while !rest.is_empty() {
        // A slice that would be deleted is filled first.
        let n = rest.len().min(FULL);
        let part: Vec<Endpoint> = rest.drain(..n).collect();
        match gone.pop() {
            Some(s) => {
                let mut s = (*s).clone();
                s.endpoints = Some(part);
                s.metadata.labels = Some(labels.clone());
                changed.push(s);
            }
            None => new.push(part),
        }
    }
    (changed, gone, new)
}
