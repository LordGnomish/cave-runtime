// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Kubernetes plugin in a process that has not chosen a crypto provider for
//! rustls (`CryptoProvider::install_default`). The workspace builds rustls
//! with both `ring` and `aws-lc-rs`, so rustls cannot choose one by itself;
//! nothing in this crate installs one. The choice is per process and cannot
//! be undone, hence a test binary of its own with this single case
//! (`pin_kubernetes.rs` installs `ring` and pins everything else).

use std::net::TcpListener;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;

use cave_dns::config::KubernetesConfig;
use cave_dns::plugins::Plugin;
use cave_dns::plugins::kubernetes::KubernetesPlugin;

#[test]
fn ready_without_a_process_level_crypto_provider() {
    // A port nothing listens on: bound, read, released. The API server is
    // given as plain `http`, so no TLS handshake is ever needed.
    let closed = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("pin_kubernetes_provider");
    std::fs::create_dir_all(&dir).unwrap();
    let kubeconfig = dir.join("closed-port.yaml");
    let text = format!(
        "apiVersion: v1\n\
         kind: Config\n\
         clusters:\n\
         - name: pin\n\
         \x20 cluster:\n\
         \x20   server: http://{closed}\n\
         contexts:\n\
         - name: pin\n\
         \x20 context:\n\
         \x20   cluster: pin\n\
         \x20   user: pin\n\
         users:\n\
         - name: pin\n\
         \x20 user: {{}}\n\
         current-context: pin\n"
    );
    std::fs::write(&kubeconfig, text).unwrap();

    // SAFETY: this binary has one test, so no other thread reads or writes
    // the environment while it is changed here.
    unsafe {
        std::env::set_var("KUBECONFIG", &kubeconfig);
        for name in [
            "KUBERNETES_SERVICE_HOST",
            "KUBERNETES_SERVICE_PORT",
            "HTTP_PROXY",
            "http_proxy",
            "HTTPS_PROXY",
            "https_proxy",
        ] {
            std::env::remove_var(name);
        }
    }

    let plugin = KubernetesPlugin::new(KubernetesConfig::default());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let outcome = match catch_unwind(AssertUnwindSafe(|| runtime.block_on(plugin.ready()))) {
        Ok(returned) => format!("returned {returned:?}"),
        Err(panic) => {
            let message = panic
                .downcast_ref::<String>()
                .map(String::as_str)
                .or_else(|| panic.downcast_ref::<&str>().copied())
                .unwrap_or("(no text)");
            let first_line = message.trim().lines().next().unwrap_or_default();
            format!("panicked: {first_line}")
        }
    };

    assert_eq!(
        outcome,
        "panicked: Could not automatically determine the process-level CryptoProvider from Rustls crate features."
    );
}
