// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The routes a router really has. axum has no list of them, so this reads what
//! a router shows of itself with `{:?}`, and panics when it no longer
//! understands that: a test that walks no route would prove nothing.

use axum::http::Method;
use axum::Router;
use std::collections::BTreeMap;

/// Every path of `router` as it is written in it, with the methods it answers.
pub fn routes_of(router: &Router) -> BTreeMap<String, Vec<Method>> {
    let shown = format!("{router:?}");
    let (routes, _) = shown
        .split_once("fallback_router")
        .expect("the routes, and after them those of the fallback");
    let mut paths = BTreeMap::new();
    let mut methods = BTreeMap::new();
    for entry in routes.split("RouteId(").skip(1) {
        let (id, entry) = entry.split_once("): ").expect("a number and what it is");
        if let Some(path) = entry.strip_prefix('"') {
            let (path, _) = path.split_once('"').expect("a path in quotes");
            assert!(paths.insert(id, path.to_owned()).is_none(), "{id} twice");
        } else {
            let (_, allowed) = entry
                .split_once("allow_header: Bytes(b\"")
                .unwrap_or_else(|| panic!("a route without a list of its methods: {entry}"));
            let (allowed, _) = allowed.split_once('"').expect("methods in quotes");
            let allowed = allowed
                .split(',')
                .map(|method| method.parse().expect("a method"))
                .collect::<Vec<Method>>();
            assert!(methods.insert(id, allowed).is_none(), "{id} twice");
        }
    }
    assert!(!paths.is_empty(), "no route in {shown}");
    assert!(paths.keys().eq(methods.keys()), "{paths:?}\n{methods:?}");
    let methods = methods.into_values();
    paths.into_values().zip(methods).collect()
}

/// `path` with a value in the place of every `{parameter}`.
pub fn filled_in(path: &str) -> String {
    let parts = path.split('/').map(|part| match part.strip_prefix('{') {
        Some(_) => "some-name",
        None => part,
    });
    parts.collect::<Vec<_>>().join("/")
}
