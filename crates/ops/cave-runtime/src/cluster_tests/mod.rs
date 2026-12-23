// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The ports of a cluster and its folder, from the outside: with real files,
//! and with TLS connections on ports of 127.0.0.1 that the system picks.
//!
//! The certificates and keys are made by the tests and are gone after them.

mod defaults;
mod files;

use crate::cluster::init;
use cave_apiserver::access::Identity;
use std::path::Path;

const CLUSTER: &str = "test-cluster";

/// `cluster init` for a cluster of one node, whose ports the system picks.
fn new_cluster(folder: &Path) {
    init(folder, CLUSTER, "127.0.0.1:0", "single", "", 1, false).unwrap();
}

/// What the certificate in the administrator's kubeconfig says.
fn administrator() -> Identity {
    Identity {
        user: "system:admin".into(),
        groups: vec![format!("cave-cluster:{CLUSTER}")],
    }
}
