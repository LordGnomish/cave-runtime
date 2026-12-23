// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What a pod asks for and may use, in the numbers of the kernel.

use super::quantity;
use super::state::is_sidecar;
use crate::eviction::{classify_qos, QosClass, ResourceRequirements as Requirements};
use k8s_openapi::api::core::v1::{Container, Pod, PodSpec, ResourceRequirements};
use std::collections::BTreeMap;

/// The period all limits for processors are given for, in microseconds.
const PERIOD: i64 = 100_000;
/// The smallest share the kernel knows.
const MIN_SHARES: u64 = 2;
const MAX_SHARES: u64 = 262_144;
/// The kernel takes no quota below a millisecond.
const MIN_QUOTA: i64 = 1000;
/// Pods with this priority belong to the system.
const CRITICAL: i32 = 2_000_000_000;

/// Amounts by the name of the resource: processors in thousandths, the rest
/// as it is.
pub type Amounts = BTreeMap<String, i64>;

/// The limits for the cgroup of a pod or for a container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Limits {
    pub cpu_shares: u64,
    pub cpu_quota: Option<i64>,
    pub memory: Option<i64>,
}

fn amounts(
    list: Option<&BTreeMap<String, k8s_openapi::apimachinery::pkg::api::resource::Quantity>>,
) -> Amounts {
    let list = list.into_iter().flatten();
    list.filter_map(|(name, amount)| {
        let amount = match name.as_str() {
            "cpu" => i64::try_from(quantity::milli(&amount.0)?).ok()?,
            _ => quantity::value(&amount.0)?,
        };
        Some((name.clone(), amount))
    })
    .collect()
}

pub fn limits_of(resources: Option<&ResourceRequirements>) -> Amounts {
    amounts(resources.and_then(|r| r.limits.as_ref()))
}

/// The requests; where there is none, the limit counts.
pub fn requests_of(resources: Option<&ResourceRequirements>) -> Amounts {
    let mut found = limits_of(resources);
    found.extend(amounts(resources.and_then(|r| r.requests.as_ref())));
    found
}

fn spec(pod: &Pod) -> PodSpec {
    pod.spec.clone().unwrap_or_default()
}

fn add(sum: &mut Amounts, more: &Amounts) {
    for (name, amount) in more {
        let sum = sum.entry(name.clone()).or_default();
        *sum = sum.saturating_add(*amount);
    }
}

/// What the containers of a pod need at the same time at most: all
/// containers and sidecars together, or an init container with the sidecars
/// before it (`component-helpers/resource/helpers.go`).
fn together(pod: &Pod, of: fn(Option<&ResourceRequirements>) -> Amounts) -> Amounts {
    let spec = spec(pod);
    let mut sum = Amounts::new();
    for container in &spec.containers {
        add(&mut sum, &of(container.resources.as_ref()));
    }
    let mut sidecars = Amounts::new();
    let mut largest = Amounts::new();
    for container in spec.init_containers.iter().flatten() {
        let mut own = of(container.resources.as_ref());
        if is_sidecar(container) {
            add(&mut sum, &own);
            add(&mut sidecars, &own);
            own = sidecars.clone();
        } else {
            add(&mut own, &sidecars);
        }
        for (name, amount) in own {
            let largest = largest.entry(name).or_default();
            *largest = (*largest).max(amount);
        }
    }
    for (name, amount) in largest {
        let sum = sum.entry(name).or_default();
        *sum = (*sum).max(amount);
    }
    // What is said for the pod as a whole counts more.
    sum.extend(of(spec.resources.as_ref()));
    sum
}

/// What a pod asks for.
pub fn requests(pod: &Pod) -> Amounts {
    let mut sum = together(pod, requests_of);
    add(&mut sum, &amounts(spec(pod).overhead.as_ref()));
    sum
}

/// The QoS class: `Guaranteed`, `Burstable` or `BestEffort`.
pub fn qos_class(pod: &Pod) -> &'static str {
    let spec = spec(pod);
    let of = |resources: Option<&ResourceRequirements>| {
        let (requests, limits) = (requests_of(resources), limits_of(resources));
        let get = |list: &Amounts, name: &str| list.get(name).copied().unwrap_or(0).max(0) as u64;
        Requirements {
            cpu_request: get(&requests, "cpu"),
            cpu_limit: get(&limits, "cpu"),
            memory_request: get(&requests, "memory"),
            memory_limit: get(&limits, "memory"),
        }
    };
    let all: Vec<Requirements> = match &spec.resources {
        Some(resources) => vec![of(Some(resources))],
        None => {
            let init = spec.init_containers.iter().flatten();
            let containers = init.chain(&spec.containers);
            containers.map(|c| of(c.resources.as_ref())).collect()
        }
    };
    match classify_qos(&all) {
        QosClass::Guaranteed => "Guaranteed",
        QosClass::Burstable => "Burstable",
        QosClass::BestEffort => "BestEffort",
    }
}

/// How early the kernel ends a container when the computer has no memory
/// left (`pkg/kubelet/qos/policy.go`).
pub fn oom_score_adj(pod: &Pod, container: &Container, memory: i64) -> i32 {
    if spec(pod)
        .priority
        .is_some_and(|priority| priority >= CRITICAL)
    {
        return -997;
    }
    match qos_class(pod) {
        "Guaranteed" => -997,
        "BestEffort" => 1000,
        _ => {
            let request = requests_of(container.resources.as_ref());
            let request = request.get("memory").copied().unwrap_or(0) as i128;
            let score = 1000 - 1000 * request / i128::from(memory.max(1));
            score.clamp(3, 999) as i32
        }
    }
}

fn shares(milli: i64) -> u64 {
    let shares = (milli.max(0) as u64).saturating_mul(1024) / 1000;
    shares.clamp(MIN_SHARES, MAX_SHARES)
}

fn quota(milli: i64) -> i64 {
    (milli.saturating_mul(PERIOD) / 1000).max(MIN_QUOTA)
}

/// The limits of one container.
pub fn container_limits(container: &Container) -> Limits {
    let limits = limits_of(container.resources.as_ref());
    let requests = requests_of(container.resources.as_ref());
    let positive = |name: &str| limits.get(name).copied().filter(|amount| *amount > 0);
    Limits {
        cpu_shares: shares(requests.get("cpu").copied().unwrap_or(0)),
        cpu_quota: positive("cpu").map(quota),
        memory: positive("memory"),
    }
}

/// The limits for the cgroup of a pod. One container without a limit may use
/// all there is, and then the pod may.
pub fn pod_limits(pod: &Pod) -> Limits {
    let spec = spec(pod);
    let whole = limits_of(spec.resources.as_ref());
    let sum = together(pod, limits_of);
    let limited = |name: &str| {
        let init = spec.init_containers.iter().flatten();
        let all = init.chain(&spec.containers).all(|container| {
            let limits = limits_of(container.resources.as_ref());
            limits.get(name).is_some_and(|amount| *amount > 0)
        });
        let sum = sum.get(name).copied().filter(|amount| *amount > 0);
        sum.filter(|_| all || whole.contains_key(name))
    };
    Limits {
        cpu_shares: shares(requests(pod).get("cpu").copied().unwrap_or(0)),
        cpu_quota: limited("cpu").map(quota),
        memory: limited("memory"),
    }
}
