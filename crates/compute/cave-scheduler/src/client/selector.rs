// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Matching: label selectors, node selector terms, taints and tolerations.

use k8s_openapi::api::core::v1::{
    Node, NodeSelector, NodeSelectorRequirement, NodeSelectorTerm, PodSpec, Taint, Toleration,
};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::LabelSelector;
use std::collections::BTreeMap;

pub type Labels = BTreeMap<String, String>;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Op {
    In,
    NotIn,
    Exists,
    Absent,
}

/// A label selector, ready to match.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Selector {
    /// `None` selects nothing.
    reqs: Option<Vec<(String, Op, Vec<String>)>>,
}

impl Selector {
    /// Selects nothing.
    pub const NOTHING: Selector = Selector { reqs: None };

    /// No selector selects nothing, an empty one selects everything, and one
    /// that cannot be read selects nothing.
    pub fn of(sel: Option<&LabelSelector>) -> Self {
        let Some(sel) = sel else {
            return Self::NOTHING;
        };
        let mut reqs: Vec<_> = sel
            .match_labels
            .iter()
            .flatten()
            .map(|(k, v)| (k.clone(), Op::In, vec![v.clone()]))
            .collect();
        for e in sel.match_expressions.iter().flatten() {
            let op = match e.operator.as_str() {
                "In" => Op::In,
                "NotIn" => Op::NotIn,
                "Exists" => Op::Exists,
                "DoesNotExist" => Op::Absent,
                _ => return Self::NOTHING,
            };
            reqs.push((e.key.clone(), op, e.values.clone().unwrap_or_default()));
        }
        Selector { reqs: Some(reqs) }
    }

    /// The selector of a map of labels, as a Service has it.
    pub fn of_labels(labels: &Labels) -> Self {
        let reqs = labels
            .iter()
            .map(|(k, v)| (k.clone(), Op::In, vec![v.clone()]))
            .collect();
        Selector { reqs: Some(reqs) }
    }

    /// Both have to match.
    pub fn and(mut self, other: Selector) -> Self {
        match (&mut self.reqs, other.reqs) {
            (Some(a), Some(b)) => {
                a.extend(b);
                self
            }
            _ => Self::NOTHING,
        }
    }

    /// Selects everything.
    pub fn is_empty(&self) -> bool {
        self.reqs.as_ref().is_some_and(|r| r.is_empty())
    }

    pub fn matches(&self, labels: &Labels) -> bool {
        self.reqs.as_ref().is_some_and(|reqs| {
            reqs.iter().all(|(k, op, vals)| {
                let v = labels.get(k);
                match op {
                    Op::In => v.is_some_and(|v| vals.contains(v)),
                    Op::NotIn => v.is_none_or(|v| !vals.contains(v)),
                    Op::Exists => v.is_some(),
                    Op::Absent => v.is_none(),
                }
            })
        })
    }

    pub fn matches_opt(&self, labels: &Option<Labels>) -> bool {
        match labels {
            Some(l) => self.matches(l),
            None => self.matches(&Labels::new()),
        }
    }
}

fn requirement_matches(r: &NodeSelectorRequirement, v: Option<&String>) -> bool {
    let vals = r.values.as_deref().unwrap_or_default();
    let compare = |f: fn(&i64, &i64) -> bool| {
        let (Some(v), [want]) = (v, vals) else {
            return false;
        };
        matches!((v.parse(), want.parse()), (Ok(v), Ok(w)) if f(&v, &w))
    };
    match r.operator.as_str() {
        "In" => v.is_some_and(|v| vals.contains(v)),
        "NotIn" => v.is_none_or(|v| !vals.contains(v)),
        "Exists" => v.is_some(),
        "DoesNotExist" => v.is_none(),
        "Gt" => compare(i64::gt),
        "Lt" => compare(i64::lt),
        _ => false,
    }
}

/// All expressions and fields of the term match the node. An empty term
/// matches none.
pub fn node_term_matches(term: &NodeSelectorTerm, node: &Node) -> bool {
    let exprs = term.match_expressions.as_deref().unwrap_or_default();
    let fields = term.match_fields.as_deref().unwrap_or_default();
    if exprs.is_empty() && fields.is_empty() {
        return false;
    }
    let labels = node.metadata.labels.as_ref();
    exprs
        .iter()
        .all(|r| requirement_matches(r, labels.and_then(|l| l.get(&r.key))))
        && fields.iter().all(|r| {
            r.key == "metadata.name" && requirement_matches(r, node.metadata.name.as_ref())
        })
}

/// One of the terms matches the node.
pub fn node_selector_matches(sel: &NodeSelector, node: &Node) -> bool {
    sel.node_selector_terms
        .iter()
        .any(|t| node_term_matches(t, node))
}

/// `spec.nodeSelector` and the required node affinity of a pod match the node.
pub fn pod_wants_node(spec: &PodSpec, node: &Node) -> bool {
    let empty = Labels::new();
    let labels = node.metadata.labels.as_ref().unwrap_or(&empty);
    let selected = spec
        .node_selector
        .iter()
        .flatten()
        .all(|(k, v)| labels.get(k) == Some(v));
    let required = spec
        .affinity
        .as_ref()
        .and_then(|a| a.node_affinity.as_ref())
        .and_then(|a| {
            a.required_during_scheduling_ignored_during_execution
                .as_ref()
        });
    selected && required.is_none_or(|r| node_selector_matches(r, node))
}

/// The toleration tolerates the taint.
pub fn tolerates(t: &Toleration, taint: &Taint) -> bool {
    if t.effect
        .as_deref()
        .is_some_and(|e| !e.is_empty() && e != taint.effect)
    {
        return false;
    }
    let key = t.key.as_deref().unwrap_or("");
    if !key.is_empty() && key != taint.key {
        return false;
    }
    let (have, want) = (
        taint.value.as_deref().unwrap_or(""),
        t.value.as_deref().unwrap_or(""),
    );
    let compare = |f: fn(&i64, &i64) -> bool| matches!((have.parse(), want.parse()), (Ok(h), Ok(w)) if f(&h, &w));
    match t.operator.as_deref().unwrap_or("") {
        "" | "Equal" => have == want,
        "Exists" => true,
        "Lt" => compare(i64::lt),
        "Gt" => compare(i64::gt),
        _ => false,
    }
}

/// The first of `taints` with an effect in `effects` that nothing tolerates.
pub fn untolerated<'a>(
    taints: &'a [Taint],
    tolerations: &[Toleration],
    effects: &[&str],
) -> Option<&'a Taint> {
    taints
        .iter()
        .filter(|t| effects.contains(&t.effect.as_str()))
        .find(|t| !tolerations.iter().any(|x| tolerates(x, t)))
}
