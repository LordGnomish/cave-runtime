// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! How a client and a port of the cluster agree on a key: with X25519 and
//! ML-KEM-768 together if the client can, and without ML-KEM if it cannot.

use super::Running;
use super::who::{connected, tls_with};
use rustls::crypto::aws_lc_rs::kx_group::{SECP256R1, X25519, X25519MLKEM768};
use rustls::crypto::{CryptoProvider, SupportedKxGroup};
use rustls::{NamedGroup, ProtocolVersion, SupportedProtocolVersion, version};
use std::fs;
use std::sync::Arc;

type Groups = Vec<&'static dyn SupportedKxGroup>;

#[tokio::test]
async fn a_client_gets_the_hybrid_group_if_it_can_and_a_classical_one_if_not() {
    let cluster = Running::new().await;
    let ca = fs::read(cluster.folder.path().join("pki/ca.crt")).unwrap();
    let node = cluster.certificate_of("peer");
    let new: &[&SupportedProtocolVersion] = &[&version::TLS13];
    let old: &[&SupportedProtocolVersion] = &[&version::TLS12];
    let clients: [(Groups, _, _); 5] = [
        (
            vec![X25519MLKEM768, X25519],
            new,
            NamedGroup::X25519MLKEM768,
        ),
        // The server decides, also if the client has its order the other way.
        (
            vec![X25519, X25519MLKEM768],
            new,
            NamedGroup::X25519MLKEM768,
        ),
        (vec![X25519, SECP256R1], new, NamedGroup::X25519),
        (vec![SECP256R1], new, NamedGroup::secp256r1),
        // TLS 1.2 has no hybrid group.
        (vec![X25519MLKEM768, X25519], old, NamedGroup::X25519),
    ];
    for address in [cluster.ports.apiserver, cluster.ports.etcd] {
        for (groups, versions, expected) in &clients {
            let provider = CryptoProvider {
                kx_groups: groups.clone(),
                ..rustls::crypto::aws_lc_rs::default_provider()
            };
            let config = tls_with(Arc::new(provider), versions, &ca, Some(&node));
            let made = tokio::task::spawn_blocking(move || {
                let (tls, _stream) = connected(&config, address);
                let group = tls.negotiated_key_exchange_group();
                (group.map(|it| it.name()), tls.protocol_version())
            });
            let is_old = std::ptr::eq(*versions, old);
            let version = match is_old {
                true => ProtocolVersion::TLSv1_2,
                false => ProtocolVersion::TLSv1_3,
            };
            assert_eq!(made.await.unwrap(), (Some(*expected), Some(version)));
        }
    }
}
