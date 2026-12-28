// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What the server tells about its modules is what it has, and the first page
//! says nothing that it has not asked for.

use crate::served::{MODULES, list};
use crate::{PORTAL_HTML, api_cache_health, api_health};
use std::collections::{BTreeMap, BTreeSet};

const MAIN: &str = include_str!("main.rs");
/// Every route, kept as the router has them by a test of the front door.
const ROUTES: &str = include_str!("../tests/fixtures/routes.txt");

/// `cave_ai_obs::router(…)` in the router is the crate `cave-ai-obs`.
fn crates_in_the_router() -> BTreeSet<String> {
    let merged = MAIN.split(".merge(cave_").skip(1);
    let names = merged.map(|rest| rest.split("::").next().expect("a name"));
    names
        .map(|name| format!("cave-{}", name.replace('_', "-")))
        .collect()
}

#[test]
fn the_modules_are_those_of_the_router() {
    let told: BTreeSet<_> = MODULES.iter().map(|(name, _)| name.to_string()).collect();
    assert_eq!(told, crates_in_the_router());
    assert_eq!(told.len(), MODULES.len(), "each once");
}

#[test]
fn a_module_is_asked_at_a_path_that_is_there() {
    let paths: BTreeSet<_> = ROUTES
        .lines()
        .filter_map(|line| line.strip_prefix("GET ")?.split(" | ").next())
        .collect();
    for (name, health) in MODULES {
        if let Some(path) = health {
            assert!(paths.contains(path), "{name}: {path}");
        }
    }
    // And whoever has the usual path is asked there.
    let named: BTreeSet<_> = MODULES.iter().filter_map(|(_, path)| *path).collect();
    for (name, _) in MODULES {
        let usual = format!("/api/{}/health", name.trim_start_matches("cave-"));
        let is_there = paths.contains(usual.as_str());
        assert!(!is_there || named.contains(usual.as_str()), "{usual}");
    }
}

#[test]
fn a_project_whose_module_is_not_in_the_server_is_not_called_served() {
    let list = list();
    let modules = list["modules"].as_array().unwrap();
    let served: BTreeMap<_, _> = modules
        .iter()
        .map(|m| (m["crate"].as_str().unwrap(), m["served"].as_bool().unwrap()))
        .collect();
    assert_eq!(served.len(), modules.len(), "each once");
    assert!(served["cave-etcd"]);
    // Both are followed, and no route of theirs is in the router.
    assert!(!served["cave-cache"]);
    assert!(!served["cave-kubevirt"]);
    assert_eq!(list["total"], modules.len());
    assert_eq!(list["served"], MODULES.len());
    for project in cave_upstream::TRACKED_PROJECTS {
        assert!(served.contains_key(project.cave_module), "{}", project.name);
    }
}

#[tokio::test]
async fn the_cache_does_not_run_here() {
    let cache = api_cache_health().await.0;
    assert_eq!(cache["status"], "not running");
    assert!(cache.get("default_port").is_none(), "{cache}");
    assert_eq!(
        api_health(axum::extract::State(Default::default())).await.0["modules"]["cache"]["status"],
        "not running"
    );
}

#[tokio::test]
async fn the_health_of_all_has_every_module() {
    let told = api_health(axum::extract::State(Default::default())).await.0;
    for (name, path) in MODULES {
        let module = &told["modules"][name.trim_start_matches("cave-")];
        assert_eq!(module["status"], "served", "{name}");
        assert_eq!(module["endpoint"].as_str(), *path, "{name}");
    }
}

#[test]
fn the_first_page_has_no_figures_and_states_of_its_own() {
    for typed_in in [
        "parity:",
        "loc:",
        "status:'",
        "phase:",
        "reimplemented",
        "decisions recorded",
        "hardcoded",
        "OSS projects",
        "scaffold",
    ] {
        assert!(!PORTAL_HTML.contains(typed_in), "{typed_in}");
    }
}

#[test]
fn the_first_page_asks_for_what_is_there() {
    let asked = PORTAL_HTML.split("fetch('").skip(1);
    let asked: BTreeSet<_> = asked.map(|rest| rest.split('\'').next().unwrap()).collect();
    assert!(asked.contains("/api/modules"), "{asked:?}");
    let lines: Vec<_> = ROUTES.lines().collect();
    for path in asked {
        // Whoever sees the page has signed in.
        let route = format!("GET {path} | reads | SignedIn");
        assert!(lines.contains(&route.as_str()), "{path}");
    }
}
