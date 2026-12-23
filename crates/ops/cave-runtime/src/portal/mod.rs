// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Portal-facing handlers for cave-runtime.
//!
//! Provides the user-facing surface: persona login (Keycloak / dev mode),
//! upstream tracker (ADR-aware), ADR browser, and attribution dashboard.
//!
//! All handlers live in this module so the runtime binary stays focused on
//! wiring; each sub-module owns its routes and inline tests.

pub mod adr;
pub mod artifacts;
pub mod attribution;
pub mod auth;
pub mod upstream;

use crate::sign_in::SignIn;
use axum::Router;
use std::sync::Arc;

/// Build the combined portal router (auth + upstream + ADR + attribution + artifacts).
pub fn router(sign_in: Arc<SignIn>) -> Router {
    Router::new()
        .merge(auth::router(sign_in))
        .merge(upstream::router())
        .merge(adr::router())
        .merge(attribution::router())
        .merge(artifacts::router())
}

/// Resolve the workspace root used by upstream/ADR/attribution handlers.
/// Honours `CAVE_WORKSPACE_ROOT`, falling back to the current directory.
pub fn workspace_root() -> std::path::PathBuf {
    std::env::var("CAVE_WORKSPACE_ROOT")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| std::path::PathBuf::from("."))
}

/// A link is a `GET`, and that signs nobody out.
#[cfg(test)]
#[test]
fn every_page_signs_out_with_a_form() {
    const PATH: &str = "/api/auth/logout\"";
    let folder = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut pages = vec![
        folder.join("portal_index.html"),
        folder.join("portal_error.html"),
    ];
    let templates = std::fs::read_dir(folder.join("portal/templates")).unwrap();
    pages.extend(templates.map(|entry| entry.unwrap().path()));
    let mut forms = 0;
    for page in pages {
        let text = std::fs::read_to_string(&page).unwrap();
        for (at, _) in text.match_indices("/api/auth/logout") {
            let form = text[..at].ends_with("method=\"post\" action=\"");
            assert!(form && text[at..].starts_with(PATH), "{}", page.display());
            forms += 1;
        }
    }
    assert_eq!(forms, 2);
}

/// Process-wide test-only mutex that the
/// `adr::tests` / `upstream::tests` / `attribution::tests` modules
/// all lock before mutating the `CAVE_WORKSPACE_ROOT` env var.
///
/// `cargo test` runs `#[tokio::test]`s in parallel; without this
/// guard one test's `set_var` races another's read, producing flaky
/// `assertion failed: v["total"].as_u64().unwrap() >= 3` panics.
/// The guard serialises only the env-var-mutating tests; the pure
/// unit tests above don't take it.
#[cfg(test)]
pub(crate) static WORKSPACE_ROOT_TEST_GUARD: std::sync::Mutex<()> = std::sync::Mutex::new(());
