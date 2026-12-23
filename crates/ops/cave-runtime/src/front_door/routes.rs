// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The routes a router has.
//!
//! axum has no list of them, but it prints them: the methods of each route
//! and the path of each route, by the number of the route. This reads what it
//! prints. A version of axum that prints something else ends the tests with a
//! message and not with a shorter list.

use axum::Router;
use std::collections::{BTreeMap, BTreeSet};

/// Path and method of every route of `router`, sorted. `ANY` is a route that
/// takes every method. `HEAD` is not named: axum answers it with the handler
/// of `GET`.
pub fn routes(router: &Router) -> BTreeSet<(String, String)> {
    let printed = format!("{router:?}");
    // The routes of the router itself come first, then those of the fallback.
    let end = printed.find("fallback_router: ").expect("a fallback");
    let (endpoints, paths) = printed[..end]
        .split_once("node: Node { paths: ")
        .expect("the endpoints and the paths");
    let (endpoints, paths) = (by_number(endpoints), by_number(paths));
    assert_eq!(endpoints.len(), paths.len(), "an endpoint for each path");
    let mut found = BTreeSet::new();
    for (number, path) in paths {
        let path = path.trim_start_matches('"');
        let (path, _) = path.split_once('"').expect("the end of the path");
        for method in methods(endpoints[number]) {
            found.insert((path.to_owned(), method.to_owned()));
        }
    }
    found
}

/// What stands after each `RouteId(7): `, by the number.
fn by_number(printed: &str) -> BTreeMap<&str, &str> {
    let entries = printed.split("RouteId(").skip(1);
    entries
        .map(|entry| entry.split_once("): ").expect("a number and more"))
        .collect()
}

/// The methods in `Bytes(b"GET,HEAD")`; `Skip` is what a route has that takes
/// every method.
fn methods(endpoint: &str) -> Vec<&str> {
    let (_, allow) = endpoint.split_once("allow_header: ").expect("methods");
    if allow.starts_with("Skip") {
        return vec!["ANY"];
    }
    let allow = allow.strip_prefix("Bytes(b\"").expect("methods");
    let (allow, _) = allow.split_once('"').expect("the end of the methods");
    allow.split(',').filter(|m| *m != "HEAD").collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::routing::{any, get, post};

    async fn nothing() {}

    #[test]
    fn it_names_every_method_of_every_path() {
        let inner = Router::new().route("/{name}", get(nothing).delete(nothing));
        let router = Router::new()
            .route("/one", get(nothing).post(nothing))
            .route("/every", any(nothing))
            .nest("/inner", inner)
            .merge(Router::new().route("/two/{*rest}", post(nothing)))
            .fallback(nothing)
            .layer(tower_http::trace::TraceLayer::new_for_http());
        let found: Vec<_> = routes(&router)
            .into_iter()
            .map(|(path, method)| format!("{method} {path}"))
            .collect();
        assert_eq!(
            found,
            [
                "ANY /every",
                "DELETE /inner/{name}",
                "GET /inner/{name}",
                "GET /one",
                "POST /one",
                "POST /two/{*rest}",
            ]
        );
    }
}
