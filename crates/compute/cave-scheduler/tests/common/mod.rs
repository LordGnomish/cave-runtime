// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What the tests of the scheduler and of the controllers share: a small
//! apiserver in memory, a real one where its programs are at hand, and a few
//! helpers to wait and to write objects.
#![allow(dead_code)]

pub mod fake;
pub mod real;

use std::future::Future;
use std::time::Duration;

/// Waits until `check` says yes, at most 30 seconds.
pub async fn eventually<F, Fut>(what: &str, check: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    within(Duration::from_secs(30), what, check).await
}

/// Waits until `check` says yes, at most `limit`.
pub async fn within<F, Fut>(limit: Duration, what: &str, mut check: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    let end = tokio::time::Instant::now() + limit;
    while !check().await {
        assert!(
            tokio::time::Instant::now() < end,
            "did not happen in {limit:?}: {what}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// A value of a Kubernetes type, written as JSON.
pub fn from<T: serde::de::DeserializeOwned>(v: serde_json::Value) -> T {
    serde_json::from_value(v).expect("a value of the type")
}

/// A client. In a build of the whole workspace rustls has two providers, and
/// one has to be named. `ring` is the one `kube` comes with.
#[allow(deprecated)]
pub fn kube_client(c: kube::Config) -> kube::Client {
    let _ = rustls::crypto::ring::default_provider().install_default();
    kube::Client::try_from(c).unwrap()
}
