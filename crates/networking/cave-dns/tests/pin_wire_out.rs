// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Wire bytes out: fixed query bytes in, exact response bytes out, through the
//! crate's own entry points (`parse_message`, the plugin chain,
//! `truncate_to_udp`, `encode_message`, `send_axfr`, `apply_update`).
//!
//! The tests name no type of the DNS library, so they hold across a library
//! change without an edit. The expected images live in `pin_wire_out_cases`.

mod pin_wire_out_cases;

use std::net::SocketAddr;
use std::sync::Arc;

use cave_dns::config::{
    AnyConfig, AnyResponse, ChaosConfig, FilePluginConfig, TemplateConfig, TemplateRule,
};
use cave_dns::plugins::any::AnyPlugin;
use cave_dns::plugins::chaos::ChaosPlugin;
use cave_dns::plugins::file::FilePlugin;
use cave_dns::plugins::template::TemplatePlugin;
use cave_dns::plugins::whoami::WhoamiPlugin;
use cave_dns::plugins::{Plugin, PluginChain, Protocol, QueryContext};
use cave_dns::protocol::message::{
    edns_payload_size, encode_message, parse_message, truncate_to_udp,
};
use cave_dns::protocol::records::{parse_fqdn, parse_record_type};
use cave_dns::zone::Zone;
use cave_dns::zone::transfer::send_axfr;
use cave_dns::zone::update::apply_update;
use pin_wire_out_cases::{Exchange, Via};

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn rule(regex: &str, rcode: &str, answer: Vec<String>) -> TemplateRule {
    TemplateRule {
        match_regex: regex.to_string(),
        qtype: String::new(),
        answer,
        authority: vec![],
        additional: vec![],
        rcode: rcode.to_string(),
        fall_through: false,
    }
}

fn template_plugin() -> TemplatePlugin {
    TemplatePlugin::new(TemplateConfig {
        templates: vec![
            rule(r"^noerror\.", "NOERROR", vec![]),
            rule(r"^formerr\.", "FORMERR", vec![]),
            rule(r"^servfail\.", "SERVFAIL", vec![]),
            rule(r"^nxdomain\.", "NXDOMAIN", vec![]),
            rule(r"^notimp\.", "NOTIMP", vec![]),
            rule(r"^refused\.", "REFUSED", vec![]),
            rule(r"^Echo\.", "NOERROR", vec!["name={name}".to_string()]),
            rule(
                r"^big\.",
                "NOERROR",
                (0..12).map(pin_wire_out_cases::big_answer_text).collect(),
            ),
        ],
    })
    .expect("template rules compile")
}

async fn file_plugin() -> FilePlugin {
    let path = std::env::temp_dir().join(format!("cave-dns-pin-{}.zone", std::process::id()));
    std::fs::write(&path, pin_wire_out_cases::zone_text()).expect("zone file written");
    let plugin = FilePlugin::new(FilePluginConfig {
        zones: vec![path.to_string_lossy().into_owned()],
        reload_interval: None,
    })
    .expect("file plugin");
    plugin.ready().await.expect("zone file loads");
    let _ = std::fs::remove_file(&path);
    plugin
}

async fn answer(exchange: &Exchange, file: &Arc<dyn Plugin>) -> Vec<u8> {
    let v4: SocketAddr = "192.0.2.77:5300".parse().unwrap();
    let v6: SocketAddr = "[2001:db8::77]:5300".parse().unwrap();
    let (plugin, client): (Arc<dyn Plugin>, SocketAddr) = match exchange.via {
        Via::File => (Arc::clone(file), v4),
        Via::AnyMinimal => (
            Arc::new(AnyPlugin::new(AnyConfig {
                response: AnyResponse::Minimal,
            })),
            v4,
        ),
        Via::AnyRefuse => (
            Arc::new(AnyPlugin::new(AnyConfig {
                response: AnyResponse::Refuse,
            })),
            v4,
        ),
        Via::Chaos => (
            Arc::new(ChaosPlugin::new(ChaosConfig {
                version: "cave-dns".to_string(),
                hostname: "ns.example.net".to_string(),
            })),
            v4,
        ),
        Via::WhoamiV4 => (Arc::new(WhoamiPlugin::new()), v4),
        Via::WhoamiV6 => (Arc::new(WhoamiPlugin::new()), v6),
        Via::Template => (Arc::new(template_plugin()), v4),
    };
    let chain = PluginChain::new(vec![plugin]);
    let request = parse_message(&exchange.query).expect("the fixed query parses");
    let limit = edns_payload_size(&request) as usize;
    let mut ctx = QueryContext::new(request, client, Protocol::Udp);
    chain.execute(&mut ctx).await.expect("the plugin answers");
    if exchange.udp_limit {
        truncate_to_udp(&mut ctx.response, limit);
    }
    encode_message(&ctx.response).expect("the response encodes")
}

#[tokio::test]
async fn responses_are_byte_exact() {
    let file: Arc<dyn Plugin> = Arc::new(file_plugin().await);
    let exchanges = pin_wire_out_cases::exchanges();
    assert_eq!(exchanges.len(), 28);
    for exchange in &exchanges {
        let got = answer(exchange, &file).await;
        assert_eq!(
            hex(&got),
            hex(&exchange.response),
            "{} (query {})",
            exchange.name,
            hex(&exchange.query)
        );
    }
}

#[tokio::test]
async fn axfr_of_the_default_zone_writes_two_soa_frames() {
    use tokio::io::AsyncReadExt;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let reader = tokio::spawn(async move {
        let (mut peer, _) = listener.accept().await.unwrap();
        let mut all = Vec::new();
        peer.read_to_end(&mut all).await.unwrap();
        all
    });
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    send_axfr(&Zone::default(), &mut stream).await.unwrap();
    drop(stream);
    let written = reader.await.unwrap();
    assert_eq!(
        hex(&written),
        hex(&pin_wire_out_cases::axfr_frames().concat())
    );
}

#[tokio::test]
async fn update_responses_are_byte_exact() {
    let updates = pin_wire_out_cases::updates();
    assert_eq!(updates.len(), 4);
    for (name, request, expected) in &updates {
        let mut zone = Zone::default();
        let message = parse_message(request).expect("the fixed update parses");
        let response = apply_update(&mut zone, &message)
            .await
            .expect("update handled");
        assert_eq!(
            hex(&encode_message(&response).unwrap()),
            hex(expected),
            "{name}"
        );
    }

    // The accepted update added the record and moved the serial on by one.
    let (_, request, _) = &updates[3];
    let mut zone = Zone::default();
    let message = parse_message(request).unwrap();
    apply_update(&mut zone, &message).await.unwrap();
    let www = parse_fqdn("www.example.com").unwrap();
    assert_eq!(zone.lookup(&www, parse_record_type("A").unwrap()).len(), 1);
    assert_eq!(zone.serial(), 2024010101);
}
