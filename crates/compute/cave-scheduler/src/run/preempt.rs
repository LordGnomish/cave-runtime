// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Preemption: when no node has room for a pod, pods of lower priority may
//! have to go. The node is chosen where that hurts least.

use super::node::{NodeInfo, PodInfo, World};
use super::plugins::Cycle;
use super::volumes::Volumes;
use super::{Reject, Tally};
use crate::client::selector::Selector;
use k8s_openapi::api::policy::v1::PodDisruptionBudget;
use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::sync::Arc;

pub const REASON: &str = "PreemptionByScheduler";

/// A node and the pods that would have to leave it.
pub struct Candidate {
    pub node: String,
    pub victims: Vec<Arc<PodInfo>>,
    violations: usize,
}

/// What came of the search.
pub enum Outcome {
    Found(Candidate),
    /// Why nobody is asked to go.
    None(String),
}

fn started(p: &PodInfo) -> i64 {
    let t = p.pod.status.as_ref().and_then(|s| s.start_time.as_ref());
    t.map_or(i64::MAX, |t| t.0.as_second())
}

/// The more important pod first: priority, then who runs longer.
fn importance(p: &PodInfo) -> (Reverse<i32>, i64) {
    (Reverse(p.priority), started(p))
}

/// The pod is going because of an earlier preemption.
fn was_preempted(p: &PodInfo) -> bool {
    let conditions = p
        .pod
        .status
        .iter()
        .flat_map(|s| s.conditions.iter().flatten());
    p.is_going()
        && conditions.into_iter().any(|c| {
            c.type_ == "DisruptionTarget"
                && c.status == "True"
                && c.reason.as_deref() == Some(REASON)
        })
}

/// Looks for a node on which the pod would fit if pods of lower priority left.
pub fn find(
    cycle: &Cycle,
    world: &World,
    volumes: &Volumes,
    failed: &BTreeMap<String, Reject>,
    budgets: &[Arc<PodDisruptionBudget>],
) -> Outcome {
    let pod = &cycle.pod;
    if pod.spec().preemption_policy.as_deref() == Some("Never") {
        return Outcome::None("not eligible due to preemptionPolicy=Never.".into());
    }
    if let Some(name) = pod.nominated() {
        let hopeless = failed.get(name).is_some_and(|r| r.unresolvable);
        let waiting = world.node(name).is_some_and(|n| {
            n.pods
                .values()
                .any(|p| p.priority < pod.priority && was_preempted(p))
        });
        if waiting && !hopeless {
            return Outcome::None(
                "not eligible due to a terminating pod on the nominated node.".into(),
            );
        }
    }
    let all = world.nodes().count();
    let mut tally = Tally::new(all, "Preemption is not helpful for scheduling");
    let possible: Vec<&NodeInfo> = world
        .nodes()
        .filter(|n| failed.get(n.name()).is_some_and(|r| !r.unresolvable))
        .collect();
    let enough = (possible.len() / 10).max(100);
    let start = if possible.is_empty() {
        0
    } else {
        rand::random::<usize>() % possible.len()
    };
    let mut found: Vec<Candidate> = Vec::new();
    for n in possible.iter().cycle().skip(start).take(possible.len()) {
        match on_node(cycle, n, world, volumes, budgets) {
            Ok(c) => found.push(c),
            Err(r) => tally.add(&r),
        }
        if found.len() >= enough && found.iter().any(|c| c.violations == 0) {
            break;
        }
    }
    let best = found.into_iter().min_by_key(|c| {
        let priorities = c
            .victims
            .iter()
            .map(|v| i64::from(v.priority) + i64::from(i32::MAX) + 1);
        let highest = c
            .victims
            .iter()
            .map(|v| v.priority)
            .max()
            .unwrap_or(i32::MIN);
        let first = c
            .victims
            .iter()
            .filter(|v| v.priority == highest)
            .map(|v| started(v))
            .min();
        (
            c.violations,
            highest,
            priorities.sum::<i64>(),
            c.victims.len(),
            Reverse(first),
        )
    });
    match best {
        Some(c) => Outcome::Found(c),
        None => Outcome::None(tally.message()),
    }
}

fn on_node(
    cycle: &Cycle,
    n: &NodeInfo,
    world: &World,
    volumes: &Volumes,
    budgets: &[Arc<PodDisruptionBudget>],
) -> Result<Candidate, Reject> {
    let mut lower: Vec<Arc<PodInfo>> = n
        .pods
        .values()
        .filter(|p| p.priority < cycle.pod.priority)
        .cloned()
        .collect();
    if lower.is_empty() {
        return Err(Reject {
            plugin: "DefaultPreemption",
            reasons: vec!["No preemption victims found for incoming pod".into()],
            unresolvable: true,
        });
    }
    let (mut c, mut n) = (cycle.clone(), n.clone());
    for p in &lower {
        n.remove(&p.uid);
        c.change(p, &n, world, -1);
    }
    super::filter_with_nominated(&c, &n, world, volumes)?;
    lower.sort_by_key(|p| importance(p));
    // As many as possible may stay, first those a budget protects.
    let mut allowed: Vec<i32> = budgets
        .iter()
        .map(|b| {
            b.status
                .as_ref()
                .and_then(|s| s.disruptions_allowed)
                .unwrap_or(0)
        })
        .collect();
    let (protected, free): (Vec<_>, Vec<_>) = lower
        .into_iter()
        .partition(|p| violates(p, budgets, &mut allowed));
    let mut victims = Vec::new();
    let mut violations = 0;
    let count = protected.len();
    for (i, p) in protected.into_iter().chain(free).enumerate() {
        n.add(p.clone());
        c.change(&p, &n, world, 1);
        if super::filter_with_nominated(&c, &n, world, volumes).is_err() {
            n.remove(&p.uid);
            c.change(&p, &n, world, -1);
            violations += usize::from(i < count);
            victims.push(p);
        }
    }
    victims.sort_by_key(|p| importance(p));
    Ok(Candidate {
        node: n.name().to_string(),
        victims,
        violations,
    })
}

/// Counts the pod against the budgets that cover it; true when one of them has
/// nothing left.
fn violates(p: &PodInfo, budgets: &[Arc<PodDisruptionBudget>], allowed: &mut [i32]) -> bool {
    let mut over = false;
    for (b, left) in budgets.iter().zip(allowed) {
        if p.labels.is_empty() || b.metadata.namespace.as_deref() != Some(p.namespace.as_str()) {
            continue;
        }
        let sel = Selector::of(b.spec.as_ref().and_then(|s| s.selector.as_ref()));
        if sel.is_empty() || !sel.matches(&p.labels) {
            continue;
        }
        let name = p.pod.metadata.name.as_deref().unwrap_or("");
        let gone = b.status.as_ref().and_then(|s| s.disrupted_pods.as_ref());
        if gone.is_some_and(|d| d.contains_key(name)) {
            continue;
        }
        *left -= 1;
        over |= *left < 0;
    }
    over
}
