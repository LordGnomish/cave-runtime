// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Who the parts of this program are at the apiserver.
//!
//! Each has a certificate with a name of its own, which is made at each start
//! and only in memory. All of them may do everything: the apiserver has no
//! rights for a kubelet yet (a node may change its own Node and nothing else)
//! and no roles for the others. They are all in this program, which has the
//! key of the authority.

use crate::cluster;
use crate::cluster_runtime::ClusterRuntime;
use anyhow::{Context, Result, anyhow};
use cave_apiserver::access::MASTERS;
use kube::config::{KubeConfigOptions, Kubeconfig};
use kube::{Client, Config};
use rcgen::KeyPair;

/// A client that asks the apiserver of `cluster` at `address` as `user`.
pub fn client(cluster: &ClusterRuntime, address: &str, user: &str) -> Result<Client> {
    let authority = &cluster.authority.pem;
    let (ca, ca_key) = cluster::signing_authority(&cluster.data_dir, authority)?;
    let key = KeyPair::generate().map_err(|e| anyhow!("a key: {e}"))?;
    let mut certificate = cluster::client_certificate(user, MASTERS);
    // It ends with the program, which can run longer than a year.
    certificate.not_after = time::OffsetDateTime::now_utc() + time::Duration::days(3650);
    let certificate = certificate.signed_by(&key, &ca, &ca_key);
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
