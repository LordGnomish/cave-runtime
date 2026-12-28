// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The cryptography of TLS, for every connection that a program makes or takes
//! with rustls.
//!
//! It is aws-lc-rs. A key is agreed on with X25519 and ML-KEM-768 together
//! (`X25519MLKEM768`), so that a connection that somebody records today stays
//! closed as long as one of the two holds. A client that does not know the
//! group gets a classical one.

use rustls::crypto::CryptoProvider;
use rustls::crypto::aws_lc_rs::{self, kx_group};
use std::sync::{Arc, LazyLock};

static PROVIDER: LazyLock<Arc<CryptoProvider>> = LazyLock::new(|| {
    Arc::new(CryptoProvider {
        // The order in which a client offers them. It stands here, so that it
        // does not hang on the features that others ask rustls for. A server
        // goes by the ranking of rustls: the hybrid group if the client has it,
        // and of the classical ones `secp384r1` first.
        kx_groups: vec![
            kx_group::X25519MLKEM768,
            kx_group::X25519,
            kx_group::SECP256R1,
            kx_group::SECP384R1,
        ],
        ..aws_lc_rs::default_provider()
    })
});

/// The one provider, for `builder_with_provider`.
pub fn provider() -> Arc<CryptoProvider> {
    PROVIDER.clone()
}

/// Makes it the one of the whole process, for libraries that make connections
/// of their own with rustls. `kube` does, and `reqwest` does unless its feature
/// `default-tls` is on, as cave-cri has it: then only a client that asks for it
/// with `use_rustls_tls`. A program calls this first: a provider that is there
/// already stays.
pub fn install() {
    if CryptoProvider::get_default().is_none() {
        // This fails only if somebody else has done it in the meantime.
        let _ = CryptoProvider::clone(&PROVIDER).install_default();
    }
}
