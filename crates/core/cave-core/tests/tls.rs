// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The cryptography that all connections of a program have.
#![cfg(feature = "tls")]

use cave_core::tls;
use rustls::NamedGroup;
use rustls::crypto::CryptoProvider;
use std::sync::Arc;

/// One test, because there is one provider for all tests of a program.
#[test]
fn a_program_has_one_provider_with_the_hybrid_group_first() {
    assert!(CryptoProvider::get_default().is_none());
    tls::install();
    let everybodys = CryptoProvider::get_default().unwrap();
    for provider in [everybodys, &tls::provider()] {
        let groups: Vec<_> = provider.kx_groups.iter().map(|it| it.name()).collect();
        let wanted = [
            NamedGroup::X25519MLKEM768,
            NamedGroup::X25519,
            NamedGroup::secp256r1,
            NamedGroup::secp384r1,
        ];
        assert_eq!(groups, wanted);
    }
    // It is one and the same, however often it is asked for.
    tls::install();
    assert!(Arc::ptr_eq(&tls::provider(), &tls::provider()));
}
