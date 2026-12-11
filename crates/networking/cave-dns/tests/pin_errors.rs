// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Errors: how a refusal by the DNS library surfaces from the crate. For the
//! management API the text is what the client reads in the `error` field; for
//! the other entry points it is the `DnsError` variant and its text.

use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, State};
use cave_dns::api::CreateRecordRequest;
use cave_dns::api::records::{RecordState, create_record};
use cave_dns::config::{ZoneConfig, ZoneType};
use cave_dns::error::DnsError;
use cave_dns::plugins::{Protocol, QueryContext};
use cave_dns::protocol::message::{a_record, encode_message, parse_message, txt_record};
use cave_dns::protocol::records::parse_fqdn;
use cave_dns::zone::file::parse_zone_content;
use cave_dns::zone::update::apply_update;
use cave_dns::zone::{Zone, ZoneManager};

/// A name whose first label has `first` octets, under `example.com.`.
fn name_with_label(first: usize) -> String {
    format!("{}.example.com.", "a".repeat(first))
}

/// A name of three 63-octet labels and one of `last` octets: 193 + `last` + 1
/// octets on the wire (RFC 1035 section 3.1 allows 255).
fn long_name(last: usize) -> String {
    let l = "b".repeat(63);
    format!("{l}.{l}.{l}.{}.", "c".repeat(last))
}

async fn api_create(zone: &str, name: &str, record_type: &str, rdata: &str) -> String {
    let zones = Arc::new(ZoneManager::new());
    zones.add_zone(Zone::default()).await.unwrap();
    let created = create_record(
        State(RecordState { zones }),
        Path(zone.to_string()),
        Json(CreateRecordRequest {
            name: name.to_string(),
            ttl: 300,
            class: "IN".to_string(),
            record_type: record_type.to_string(),
            rdata: rdata.to_string(),
        }),
    )
    .await;
    match created {
        Ok((status, _)) => status.as_u16().to_string(),
        Err(e) => format!("error: {}", e.error),
    }
}

#[tokio::test]
async fn management_api_error_text() {
    let over_label = name_with_label(64);
    let cname_error =
        format!("error: invalid CNAME rdata '{over_label}': label bytes exceed 63: 64");
    let answered = [
        api_create("example.com", &over_label, "A", "192.0.2.1").await,
        api_create("example.com", &long_name(63), "A", "192.0.2.1").await,
        api_create("example.com", "a b.example.com", "A", "192.0.2.1").await,
        api_create("example.com", "www.example.com", "BOGUS", "x").await,
        api_create("example.com", "www.example.com", "CERT", "x").await,
        api_create(
            "example.com",
            "www.example.com",
            "SRV",
            "1 2 3 sip.example.com.",
        )
        .await,
        api_create("example.com", "www.example.com", "A", "x").await,
        api_create("example.com", "www.example.com", "CNAME", &over_label).await,
        api_create("example.net", "www.example.net", "A", "192.0.2.1").await,
        api_create(&over_label, "www.example.com", "A", "192.0.2.1").await,
    ];
    assert_eq!(
        answered,
        [
            "error: label bytes exceed 63: 64",
            // Changed with hickory-proto 0.26 ("... 255: 256" before): the
            // number is the length of the name on the wire.
            "error: name label data exceed 255: 257",
            "error: unrecognized char:  ",
            "error: unknown type: BOGUS",
            // Changed with hickory-proto 0.26 ("unknown type: CERT" before):
            // CERT is a type the library knows now; the API does not take it.
            "error: unsupported record type for API: CERT",
            "error: unsupported record type for API: SRV",
            "error: invalid A rdata 'x': invalid IPv4 address syntax",
            cname_error.as_str(),
            "error: zone example.net not found",
            "error: label bytes exceed 63: 64",
        ]
    );
}

#[tokio::test]
async fn management_api_limits() {
    // 255 octets on the wire: the longest name there is.
    assert_eq!(
        api_create("example.com", &long_name(61), "A", "192.0.2.1").await,
        "201"
    );
    // 256 octets on the wire. Changed with hickory-proto 0.26 (created
    // before, although such a name can never be written into a message).
    assert_eq!(
        api_create("example.com", &long_name(62), "A", "192.0.2.1").await,
        "error: name label data exceed 255: 256"
    );
    // A TXT string of 255 octets, and one of 256.
    assert_eq!(
        api_create("example.com", "txt.example.com", "TXT", &"x".repeat(255)).await,
        "201"
    );
    // Changed with hickory-proto 0.26 (created before, after which no
    // response holding the record could be written).
    assert_eq!(
        api_create("example.com", "txt.example.com", "TXT", &"x".repeat(256)).await,
        format!(
            "error: invalid TXT rdata '{}': character-string in TXT record must not exceed 255 octets",
            "x".repeat(256)
        )
    );
}

fn text<T>(result: Result<T, DnsError>) -> String {
    match result {
        Ok(_) => "ok".to_string(),
        Err(e) => e.to_string(),
    }
}

#[tokio::test]
async fn crate_error_variants_and_text() {
    assert!(matches!(
        parse_message(&[0u8; 5]),
        Err(DnsError::Protocol(_))
    ));
    assert!(matches!(parse_message(&[]), Err(DnsError::Protocol(_))));

    let over_label = name_with_label(64);
    let loaded = ZoneManager::new()
        .load_zone(&ZoneConfig {
            name: over_label.clone(),
            file: None,
            zone_type: ZoneType::Primary,
            masters: vec![],
            tsig_key: None,
        })
        .await;
    assert!(matches!(loaded, Err(DnsError::Parse(_))));
    assert_eq!(text(loaded), "Parse error: label bytes exceed 63: 64");

    let addr = "192.0.2.1".parse().unwrap();
    assert_eq!(
        text(a_record(&over_label, 60, addr)),
        "Parse error: label bytes exceed 63: 64"
    );
    assert_eq!(
        text(a_record("not a name", 60, addr)),
        "Parse error: unrecognized char:  "
    );
    assert_eq!(
        text(parse_fqdn(&long_name(63))),
        "Parse error: name label data exceed 255: 257"
    );

    let origin = parse_fqdn("example.com").unwrap();
    assert_eq!(
        text(parse_zone_content("www IN A 192.0.2.1\n", &origin)),
        "Zone error: no SOA record found in zone file"
    );
    assert_eq!(
        text(parse_zone_content(
            &format!("$ORIGIN {over_label}\n"),
            &origin
        )),
        "Parse error: label bytes exceed 63: 64"
    );

    // A message that is not an UPDATE: header with opcode 0 and no sections.
    let query = parse_message(&[0, 9, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]).unwrap();
    let refused = apply_update(&mut Zone::default(), &query).await;
    assert!(matches!(refused, Err(DnsError::Update(_))));
    assert_eq!(text(refused), "Dynamic update error: not an UPDATE message");
}

/// A TXT record built by the crate, put into a response and written out.
fn txt_answer(string_len: usize) -> Result<Vec<u8>, DnsError> {
    let record = txt_record("txt.example.com.", 60, vec!["x".repeat(string_len)])?;
    let request = parse_message(&[0, 9, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0])?;
    let mut ctx = QueryContext::new(request, "192.0.2.77:5300".parse().unwrap(), Protocol::Udp);
    ctx.response.add_answer(record);
    encode_message(&ctx.response)
}

#[test]
fn txt_string_length_limit() {
    // 255 octets fit a character-string (RFC 1035 section 3.3): header, the
    // owner in full (17), type, class, TTL, RDLENGTH (10), length octet, text.
    assert_eq!(
        txt_answer(255).map(|b| b.len()).map_err(|e| e.to_string()),
        Ok(12 + 17 + 10 + 256)
    );
    // 256 octets do not. Changed with hickory-proto 0.26: the record is
    // refused when it is built (before, it was built and writing the response
    // failed with "DNS protocol error: char data length exceeds 255: 256").
    assert_eq!(
        txt_answer(256).map(|b| b.len()).map_err(|e| e.to_string()),
        Err("Parse error: character-string in TXT record must not exceed 255 octets".to_string())
    );
}
