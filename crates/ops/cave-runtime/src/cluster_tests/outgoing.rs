// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What a client offers that names no library for TLS, as most of the clients
//! in the server do.

use std::io::Read;
use std::net::TcpListener;

/// `supported_groups` of a first message: X25519MLKEM768, X25519, secp256r1 and
/// secp384r1, with the kind and the lengths before them.
const GROUPS: [u8; 14] = [0, 10, 0, 10, 0, 8, 0x11, 0xec, 0, 0x1d, 0, 0x17, 0, 0x18];

#[tokio::test]
async fn a_client_that_names_no_library_offers_the_hybrid_group_first() {
    cave_core::tls::install();
    let port = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("https://{}/", port.local_addr().unwrap());
    let server = tokio::task::spawn_blocking(move || {
        let (mut stream, _) = port.accept().unwrap();
        // The kind of the record, its version and its length.
        let mut head = [0; 5];
        stream.read_exact(&mut head).unwrap();
        let mut message = vec![0; usize::from(u16::from_be_bytes([head[3], head[4]]))];
        stream.read_exact(&mut message).unwrap();
        message
    });
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    // Nobody answers, and the connection ends after the first message.
    assert!(client.get(url).send().await.is_err());
    let message = server.await.unwrap();
    assert!(message.windows(GROUPS.len()).any(|it| it == GROUPS));
}
