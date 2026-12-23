// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors

/// The messages and services of etcd, from `proto/`. It takes `protoc`, as the
/// build of `etcd-client` does.
fn main() -> std::io::Result<()> {
    println!("cargo:rerun-if-changed=proto");
    tonic_prost_build::configure()
        .build_transport(false)
        .compile_protos(&["proto/rpc.proto"], &["proto"])
}
