// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The roles that the programs of a cluster have from the start: the scheduler,
//! each controller, the proxy of the nodes, and everybody who is known.
//!
//! They are those of Kubernetes 1.34, `plugin/pkg/auth/authorizer/rbac/
//! bootstrappolicy` in kubernetes/kubernetes (Apache-2.0, Copyright The
//! Kubernetes Authors); `schema/default_roles.py` has written them down from a
//! kube-apiserver. The role of the nodes is among them and bound to nobody, as
//! there: what a node may do is in [`crate::access`].

use crate::resources::Resource;
use crate::store::ResourceStore;

const ROLES: &str = include_str!("../schema/default-roles-1.34.json");

/// The roles and the bindings to them.
pub fn objects() -> Vec<Resource> {
    serde_json::from_str(ROLES).expect("the file in this crate is read by a test")
}

/// Creates those that are missing. One that is there stays as it is, so what
/// somebody has changed is not changed back.
pub fn create(store: &ResourceStore) {
    for object in objects() {
        // The only refusal is that it is there already.
        let _ = store.create(object);
    }
}
