// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Who the parts of this program are at the apiserver, and what each may do.
//!
//! Each has a certificate with a name of its own, which is made at each start
//! and only in memory. The kubelet is a node like any other. The controllers,
//! the scheduler and the rules for services have the names of Kubernetes and
//! the roles that belong to them. For the two parts that Kubernetes does not
//! have there are roles here.

use crate::cluster;
use crate::cluster_runtime::ClusterRuntime;
use anyhow::{Context, Result, anyhow};
use cave_apiserver::access::NODES;
use cave_apiserver::default_roles;
use cave_apiserver::store::ResourceStore;
use kube::config::{KubeConfigOptions, Kubeconfig};
use kube::{Client, Config};
use rcgen::KeyPair;
use serde_json::{Value, json};

/// The parts with a role of this program.
pub const NAMES: Who = Who::Part("system:cave-names");
pub const POD_NETWORK: Who = Who::Part("system:cave-pod-network");
pub const SERVICES: Who = Who::Part("system:kube-proxy");
pub const SCHEDULER: Who = Who::Part("system:kube-scheduler");
pub const CONTROLLERS: Who = Who::Part("system:kube-controller-manager");

#[derive(Debug, Clone, Copy)]
pub enum Who<'a> {
    /// The kubelet of the node with this name.
    Node(&'a str),
    /// A user whom a role is bound to.
    Part(&'static str),
    /// The controller with this name, as its account in `kube-system`.
    Controller(&'static str),
}

impl Who<'_> {
    fn user(&self) -> String {
        match self {
            Self::Node(name) => format!("system:node:{name}"),
            Self::Part(name) => name.to_string(),
            Self::Controller(name) => format!("system:serviceaccount:kube-system:{name}"),
        }
    }

    fn group(&self) -> &'static str {
        match self {
            Self::Node(_) => NODES,
            // No role is bound to it.
            Self::Part(_) => "system:cave-parts",
            Self::Controller(_) => "system:serviceaccounts",
        }
    }
}

/// Puts the roles that the parts need into the store of the cluster. One that
/// is there stays as it is.
pub fn make_roles(store: &ResourceStore) -> Result<()> {
    default_roles::create(store);
    let names = cave_dns::cluster::rights();
    let names = serde_json::to_value(names).context("the rights of the names")?;
    let watch = ["get", "list", "watch"];
    let network = json!([
        {"apiGroups": [""], "resources": ["namespaces", "pods", "nodes"], "verbs": watch},
        // It notes the range of the pods there.
        {"apiGroups": [""], "resources": ["nodes"], "verbs": ["patch"]},
        {"apiGroups": ["networking.k8s.io"], "resources": ["networkpolicies"], "verbs": watch},
    ]);
    for (who, rules) in [(NAMES, names), (POD_NETWORK, network)] {
        for object in role(&who.user(), rules) {
            let object = serde_json::from_value(object).context("a role")?;
            // The only refusal is that it is there already.
            let _ = store.create(object);
        }
    }
    Ok(())
}

/// A role with the name of the user it is for, and its binding.
fn role(user: &str, rules: Value) -> [Value; 2] {
    let api = "rbac.authorization.k8s.io";
    let version = format!("{api}/v1");
    [
        json!({
            "apiVersion": version, "kind": "ClusterRole",
            "metadata": {"name": user}, "rules": rules
        }),
        json!({
            "apiVersion": version, "kind": "ClusterRoleBinding",
            "metadata": {"name": user},
            "roleRef": {"apiGroup": api, "kind": "ClusterRole", "name": user},
            "subjects": [{"kind": "User", "name": user, "apiGroup": api}]
        }),
    ]
}

/// A client that asks the apiserver of `cluster` at `address` as `who`.
pub fn client(cluster: &ClusterRuntime, address: &str, who: Who<'_>) -> Result<Client> {
    let authority = &cluster.authority.pem;
    let ca = cluster::signing_authority(&cluster.data_dir, authority)?;
    let key =
        KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).map_err(|e| anyhow!("a key: {e}"))?;
    let mut certificate = cluster::client_certificate(&who.user(), who.group());
    // It ends with the program, which can run longer than a year.
    certificate.not_after = time::OffsetDateTime::now_utc() + time::Duration::days(3650);
    let certificate = certificate.signed_by(&key, &ca);
    let certificate = certificate
        .map_err(|e| anyhow!("a certificate: {e}"))?
        .pem();
    let name = &cluster.manifest.cluster_name;
    let text =
        cluster::render_kubeconfig(name, address, authority, &certificate, &key.serialize_pem());
    let file = Kubeconfig::from_yaml(&text).context("the settings of the client")?;
    let options = KubeConfigOptions::default();
    let config = Config::from_custom_kubeconfig(file, &options);
    let mut config = futures::executor::block_on(config)?;
    // The apiserver is in this program, and no proxy is on the way to it.
    config.proxy_url = None;
    Ok(Client::try_from(config)?)
}
