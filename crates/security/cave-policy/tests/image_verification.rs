// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! An image is `verified` only if something has been verified. A rule that asks
//! for a signature or an attestation is not met here, where nothing can check
//! one, and says so.

use cave_policy::kyverno::KyvernoEngine;
use cave_policy::kyverno::models::{ClusterPolicy, PolicyEvalResult};
use serde_json::{Value, json};

const TAGGED: &str = "registry.example.com/app:1";
const PINNED: &str = "registry.example.com/app@sha256:0f0f";

/// What a policy with this rule for images says about a pod with `image`.
fn evaluate(rule: Value, image: &str) -> PolicyEvalResult {
    let policy = json!({
        "apiVersion": "kyverno.io/v1",
        "kind": "ClusterPolicy",
        "metadata": {"name": "images"},
        "spec": {
            "validationFailureAction": "enforce",
            "rules": [{
                "name": "images",
                "match": {"any": [{"resources": {"kinds": ["Pod"]}}]},
                "verifyImages": [rule],
            }],
        },
    });
    let policy: ClusterPolicy = serde_json::from_value(policy).unwrap();
    let mut engine = KyvernoEngine::new();
    engine.add_cluster_policy(policy);
    let pod = json!({
        "apiVersion": "v1",
        "kind": "Pod",
        "metadata": {"name": "app", "namespace": "default"},
        "spec": {"containers": [{"name": "app", "image": image}]},
    });
    engine.evaluate(&pod, Some("default"), "CREATE", None)
}

#[test]
fn what_cannot_be_verified_is_not_verified_and_not_allowed() {
    let attestors = json!([{"entries": [{"keyless": {}}]}]);
    let attestations = json!([{"type": "https://slsa.dev/provenance/v1", "conditions": []}]);
    for (what, rule) in [
        ("attestors", json!({"attestors": attestors})),
        (
            "attestors, not required",
            json!({"attestors": attestors, "required": false}),
        ),
        ("attestations", json!({"attestations": attestations})),
        (
            "attestations, not required",
            json!({"attestations": attestations, "required": false}),
        ),
        ("required, and nothing to verify it with", json!({})),
    ] {
        let mut rule = rule;
        rule["imageReferences"] = json!(["registry.example.com/*"]);
        let result = evaluate(rule, PINNED);
        assert!(!result.allowed, "{what}");
        assert_eq!(result.violations.len(), 1, "{what}");
        let [image] = &result.image_verification_results[..] else {
            panic!("{what}: {:?}", result.image_verification_results);
        };
        assert!(!image.verified, "{what}");
        assert!(image.error.is_some(), "{what}");
    }
}

#[test]
fn a_rule_that_asks_for_a_digest_alone_gets_it_and_verifies_nothing() {
    let rule = json!({"imageReferences": ["registry.example.com/*"], "required": false});
    let result = evaluate(rule.clone(), PINNED);
    assert!(result.allowed && result.violations.is_empty());
    assert!(!result.image_verification_results[0].verified);
    assert!(!evaluate(rule, TAGGED).allowed);
}

#[test]
fn a_rule_without_image_references_is_not_met() {
    let result = evaluate(json!({"required": false}), PINNED);
    assert!(!result.allowed);
}

#[test]
fn an_image_that_the_rule_is_not_about_is_left_alone() {
    let rule = json!({"imageReferences": ["other.example.com/*"]});
    let result = evaluate(rule, TAGGED);
    assert!(result.allowed);
    assert!(result.image_verification_results.is_empty());
}
