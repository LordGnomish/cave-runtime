// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The names of services, asked over the network. The sections in the comments
//! are those of "Kubernetes DNS-Based Service Discovery" 1.1.0
//! (kubernetes/dns, docs/specification.md, Apache-2.0).

mod cluster_support;
#[path = "cluster_dns/coredns.rs"]
mod coredns;
#[path = "cluster_dns/tools.rs"]
mod tools;

use cave_dns::cluster::{Upstream, rights};
use cluster_support::real::RealApi;
use cluster_support::small::SmallApi;
use cluster_support::{delete, put_namespace, put_service, put_slice, within};
use hickory_proto::op::{Message, MessageType, OpCode, ResponseCode};
use hickory_proto::rr::RecordType::{self, A, AAAA, ANY, AXFR, CNAME, MX, NS, PTR, SOA, SRV, TXT};
use k8s_openapi::api::core::v1::Service;
use k8s_openapi::api::discovery::v1::EndpointSlice;
use serde_json::json;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tools::*;

/// Sections 2.2 to 2.5, and what is not there.
async fn check_the_specification(dns: &Dns) {
    let cases: &[(&str, RecordType, &[&str])] = &[
        // 2.2
        (
            "dns-version.cluster.local.",
            TXT,
            &["dns-version.cluster.local. 28800 TXT 1.1.0"],
        ),
        // 2.3.1
        (
            "kubernetes.default.svc.cluster.local.",
            A,
            &["kubernetes.default.svc.cluster.local. 5 A 192.0.2.1"],
        ),
        (
            "web.shop.svc.cluster.local.",
            AAAA,
            &["web.shop.svc.cluster.local. 5 AAAA 2001:db8:1::10"],
        ),
        // 2.1: "All comparisons are case-insensitive"
        (
            "WEB.Shop.svc.Cluster.LOCAL.",
            A,
            &["WEB.Shop.svc.Cluster.LOCAL. 5 A 192.0.2.10"],
        ),
        // 2.3.2
        (
            "_https._tcp.kubernetes.default.svc.cluster.local.",
            SRV,
            &[
                "_https._tcp.kubernetes.default.svc.cluster.local. 5 SRV 0 100 443 kubernetes.default.svc.cluster.local.",
            ],
        ),
        (
            "_talk._udp.web.shop.svc.cluster.local.",
            SRV,
            &["_talk._udp.web.shop.svc.cluster.local. 5 SRV 0 50 53 web.shop.svc.cluster.local."],
        ),
        // 2.3.3
        (
            "1.2.0.192.in-addr.arpa.",
            PTR,
            &["1.2.0.192.in-addr.arpa. 5 PTR kubernetes.default.svc.cluster.local."],
        ),
        (
            "0.1.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.1.0.0.0.8.b.d.0.1.0.0.2.ip6.arpa.",
            PTR,
            &[
                "0.1.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.1.0.0.0.8.b.d.0.1.0.0.2.ip6.arpa. 5 PTR web.shop.svc.cluster.local.",
            ],
        ),
        // 2.4.1
        (
            "pets.shop.svc.cluster.local.",
            A,
            &[
                "pets.shop.svc.cluster.local. 5 A 198.51.100.1",
                "pets.shop.svc.cluster.local. 5 A 198.51.100.2",
                "pets.shop.svc.cluster.local. 5 A 198.51.100.3",
            ],
        ),
        (
            "pets.shop.svc.cluster.local.",
            AAAA,
            &["pets.shop.svc.cluster.local. 5 AAAA 2001:db8:2::1"],
        ),
        (
            "my-pet.pets.shop.svc.cluster.local.",
            A,
            &["my-pet.pets.shop.svc.cluster.local. 5 A 198.51.100.1"],
        ),
        (
            "my-pet.pets.shop.svc.cluster.local.",
            AAAA,
            &["my-pet.pets.shop.svc.cluster.local. 5 AAAA 2001:db8:2::1"],
        ),
        (
            "198-51-100-3.pets.shop.svc.cluster.local.",
            A,
            &["198-51-100-3.pets.shop.svc.cluster.local. 5 A 198.51.100.3"],
        ),
        (
            "portless.shop.svc.cluster.local.",
            A,
            &["portless.shop.svc.cluster.local. 5 A 198.51.100.20"],
        ),
        (
            "early.shop.svc.cluster.local.",
            A,
            &["early.shop.svc.cluster.local. 5 A 198.51.100.30"],
        ),
        ("nobody.shop.svc.cluster.local.", A, &["NXDomain"]),
        ("ill.pets.shop.svc.cluster.local.", A, &["NXDomain"]),
        // 2.4.2
        (
            "_https._tcp.pets.shop.svc.cluster.local.",
            SRV,
            &[
                "_https._tcp.pets.shop.svc.cluster.local. 5 SRV 0 25 443 198-51-100-3.pets.shop.svc.cluster.local.",
                "_https._tcp.pets.shop.svc.cluster.local. 5 SRV 0 25 443 my-pet-2.pets.shop.svc.cluster.local.",
                "_https._tcp.pets.shop.svc.cluster.local. 5 SRV 0 25 443 my-pet.pets.shop.svc.cluster.local.",
            ],
        ),
        // 2.4.3
        (
            "2.100.51.198.in-addr.arpa.",
            PTR,
            &["2.100.51.198.in-addr.arpa. 5 PTR my-pet-2.pets.shop.svc.cluster.local."],
        ),
        // 2.5, without a name server for the other name
        (
            "docs.shop.svc.cluster.local.",
            A,
            &["docs.shop.svc.cluster.local. 5 CNAME www.example.com."],
        ),
        (
            "docs.shop.svc.cluster.local.",
            CNAME,
            &["docs.shop.svc.cluster.local. 5 CNAME www.example.com."],
        ),
        (
            "inner.shop.svc.cluster.local.",
            A,
            &[
                "inner.shop.svc.cluster.local. 5 CNAME web.shop.svc.cluster.local.",
                "web.shop.svc.cluster.local. 5 A 192.0.2.10",
            ],
        ),
        // Names that are there, without a record of the type.
        ("plain.shop.svc.cluster.local.", AAAA, &[]),
        ("web.shop.svc.cluster.local.", MX, &[]),
        ("web.shop.svc.cluster.local.", TXT, &[]),
        ("web.shop.svc.cluster.local.", ANY, &[]),
        ("_tcp.web.shop.svc.cluster.local.", SRV, &[]),
        ("shop.svc.cluster.local.", A, &[]),
        ("svc.cluster.local.", A, &[]),
        ("cluster.local.", A, &[]),
        // Names that are not there. The first ones are what the search list
        // of a pod makes of www.example.com and of web.shop.
        ("www.example.com.shop.svc.cluster.local.", A, &["NXDomain"]),
        ("www.example.com.svc.cluster.local.", A, &["NXDomain"]),
        ("www.example.com.cluster.local.", AAAA, &["NXDomain"]),
        ("web.shop.shop.svc.cluster.local.", A, &["NXDomain"]),
        ("web.default.svc.cluster.local.", A, &["NXDomain"]),
        ("web.nowhere.svc.cluster.local.", A, &["NXDomain"]),
        ("nowhere.svc.cluster.local.", A, &["NXDomain"]),
        ("_smtp._tcp.web.shop.svc.cluster.local.", SRV, &["NXDomain"]),
        ("_http._udp.web.shop.svc.cluster.local.", SRV, &["NXDomain"]),
        ("a.b.c.web.shop.svc.cluster.local.", A, &["NXDomain"]),
        ("198-51-100-3.shop.pod.cluster.local.", A, &["NXDomain"]),
    ];
    for (name, kind, expected) in cases {
        assert_eq!(dns.answers(name, *kind).await, *expected, "{name} {kind}");
    }
}

async fn put_the_first_service(client: &kube::Client) {
    put_namespace(client, "default").await;
    let spec = json!({ "clusterIP": "192.0.2.1", "ports": [{ "name": "https", "port": 443 }] });
    put_service(client, "default", "kubernetes", spec).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_records_of_the_specification() {
    let api = SmallApi::start();
    put_the_first_service(&api.client()).await;
    put_objects(&api.client()).await;
    let dns = Dns::start_ready(api.client(), config()).await;
    check_the_specification(&dns).await;
    dns.stop().await;
}

/// The same with the apiserver of Kubernetes, and with no other rights than
/// those the server says it needs.
#[tokio::test(flavor = "multi_thread")]
async fn the_records_with_the_apiserver_of_kubernetes() {
    let mut api = match RealApi::start("names").await {
        Ok(api) => api,
        Err(why) => {
            println!("LEFT OUT the_records_with_the_apiserver_of_kubernetes: {why}");
            return;
        }
    };
    let admin = api.client();
    put_objects(&admin).await;
    let dns = Dns::start(api.client_with(rights()).await, config()).await;
    dns.wait_until_ready().await;
    // The apiserver makes the service `kubernetes` a moment after its start.
    let first = "kubernetes.default.svc.cluster.local. 5 A 192.0.2.1";
    dns.answers_within(
        10 * SECOND,
        "kubernetes.default.svc.cluster.local.",
        A,
        &[first],
    )
    .await;
    check_the_specification(&dns).await;
    check_changes(&admin, &dns).await;

    api.go_away();
    tokio::time::sleep(SECOND).await;
    check_the_specification(&dns).await;
    api.come_back().await.unwrap();
    let spec = json!({ "clusterIP": "192.0.2.99", "ports": [{ "port": 80 }] });
    put_service(&admin, "shop", "later", spec).await;
    let name = "later.shop.svc.cluster.local.";
    let expected = "later.shop.svc.cluster.local. 5 A 192.0.2.99";
    dns.answers_within(10 * SECOND, name, A, &[expected]).await;
    dns.stop().await;
}

/// An answer changes within a second.
async fn check_changes(client: &kube::Client, dns: &Dns) {
    let name = "new.shop.svc.cluster.local.";
    assert_eq!(dns.answers(name, A).await, ["NXDomain"]);
    let spec = json!({ "clusterIP": "192.0.2.77", "ports": [{ "port": 80 }] });
    put_service(client, "shop", "new", spec).await;
    let expected = "new.shop.svc.cluster.local. 5 A 192.0.2.77";
    dns.answers_within(SECOND, name, A, &[expected]).await;
    let pointer = "77.2.0.192.in-addr.arpa. 5 PTR new.shop.svc.cluster.local.";
    dns.answers_within(SECOND, "77.2.0.192.in-addr.arpa.", PTR, &[pointer])
        .await;
    delete::<Service>(client, "shop", "new").await;
    dns.answers_within(SECOND, name, A, &["NXDomain"]).await;
    let gone = dns.answers("77.2.0.192.in-addr.arpa.", PTR).await;
    // Now it could be an address outside, and nobody is there to ask.
    assert_eq!(gone, ["ServFail"]);

    let spec = json!({ "clusterIP": "None", "ports": [{ "name": "x", "port": 1 }] });
    put_service(client, "shop", "moving", spec).await;
    let name = "moving.shop.svc.cluster.local.";
    for (first, second) in [("198.51.100.41", "198.51.100.42"), ("198.51.100.43", "")] {
        let ports = json!([{ "name": "x", "port": 1 }]);
        let endpoints = json!([
            { "addresses": [first] },
            { "addresses": ["198.51.100.49"], "conditions": { "ready": second.is_empty() } },
        ]);
        put_slice(client, "shop", "moving", "a", "IPv4", ports, endpoints).await;
        let mut expected = vec![format!("{name} 5 A {first}")];
        if second.is_empty() {
            expected.push(format!("{name} 5 A 198.51.100.49"));
        }
        let expected: Vec<&str> = expected.iter().map(String::as_str).collect();
        dns.answers_within(SECOND, name, A, &expected).await;
    }
    delete::<EndpointSlice>(client, "shop", "moving-a").await;
    dns.answers_within(SECOND, name, A, &["NXDomain"]).await;
    delete::<Service>(client, "shop", "moving").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_change_is_answered_within_a_second() {
    let api = SmallApi::start();
    put_objects(&api.client()).await;
    let dns = Dns::start_ready(api.client(), config()).await;
    check_changes(&api.client(), &dns).await;
}

/// Before everything is known the server does not say that a name is not
/// there, and it does not say that it is ready.
#[tokio::test(flavor = "multi_thread")]
async fn it_is_ready_when_it_knows_everything_and_goes_on_without_the_apiserver() {
    let mut api = SmallApi::start();
    let client = api.client();
    put_objects(&client).await;
    api.go_away();
    let dns = Dns::start(client.clone(), config()).await;
    assert_eq!(dns.get("/ready").await, 503);
    assert_eq!(dns.get("/health").await, 200);
    let name = "web.shop.svc.cluster.local.";
    let web = "web.shop.svc.cluster.local. 5 A 192.0.2.10";
    assert_eq!(dns.answers(name, A).await, ["ServFail"]);
    assert_eq!(
        dns.answers("10.2.0.192.in-addr.arpa.", PTR).await,
        ["ServFail"]
    );
    api.come_back();
    dns.wait_until_ready().await;
    assert_eq!(dns.answers(name, A).await, [web]);

    api.go_away();
    tokio::time::sleep(SECOND).await;
    assert_eq!(dns.answers(name, A).await, [web]);
    assert_eq!(dns.get("/ready").await, 200);
    // What happened while nobody watched is seen after the return, also what
    // is gone.
    api.come_back();
    delete::<Service>(&client, "shop", "web").await;
    dns.answers_within(10 * SECOND, name, A, &["NXDomain"])
        .await;
    dns.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn negative_answers_say_how_long_they_hold() {
    let api = SmallApi::start();
    put_objects(&api.client()).await;
    let dns = Dns::start_ready(api.client(), config()).await;
    for (name, kind, code) in [
        ("nothing.shop.svc.cluster.local.", A, ResponseCode::NXDomain),
        ("plain.shop.svc.cluster.local.", AAAA, ResponseCode::NoError),
    ] {
        let answer = dns.ask(name, kind).await;
        let expected = (code, "cluster.local. 5 5".to_string());
        assert_eq!(negative(&answer), expected, "{name}");
        assert!(answer.authoritative);
    }
    // A question for the zone itself.
    let soa = dns.answers("cluster.local.", SOA).await;
    let start = "cluster.local. 5 SOA ns.dns.cluster.local. hostmaster.cluster.local. ";
    assert!(soa[0].starts_with(start), "{soa:?}");
    let ns = dns.ask("cluster.local.", NS).await;
    assert_eq!(lines(&ns), ["cluster.local. 5 NS ns.dns.cluster.local."]);
    let address = "ns.dns.cluster.local. 5 A 203.0.113.53";
    assert_eq!(line(&ns.additionals[0]), address);
    assert_eq!(dns.answers("ns.dns.cluster.local.", A).await, [address]);
    assert_eq!(dns.answers("cluster.local.", AXFR).await, ["Refused"]);
}

/// The answers to SRV questions carry the addresses.
#[tokio::test(flavor = "multi_thread")]
async fn addresses_come_with_the_ports() {
    let api = SmallApi::start();
    put_objects(&api.client()).await;
    let dns = Dns::start_ready(api.client(), config()).await;
    let answer = dns
        .ask("_https._tcp.pets.shop.svc.cluster.local.", SRV)
        .await;
    let mut additional: Vec<String> = answer.additionals.iter().map(line).collect();
    additional.sort();
    assert_eq!(
        additional,
        [
            "198-51-100-3.pets.shop.svc.cluster.local. 5 A 198.51.100.3",
            "my-pet-2.pets.shop.svc.cluster.local. 5 A 198.51.100.2",
            "my-pet.pets.shop.svc.cluster.local. 5 A 198.51.100.1",
            "my-pet.pets.shop.svc.cluster.local. 5 AAAA 2001:db8:2::1",
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn pods_have_names_when_that_is_switched_on() {
    let api = SmallApi::start();
    put_objects(&api.client()).await;
    let mut config = config();
    config.pods_by_address = true;
    let dns = Dns::start_ready(api.client(), config).await;
    for (name, kind, expected) in [
        (
            "198-51-100-3.shop.pod.cluster.local.",
            A,
            "198-51-100-3.shop.pod.cluster.local. 5 A 198.51.100.3",
        ),
        (
            "2001-db8-2--1.shop.pod.cluster.local.",
            AAAA,
            "2001-db8-2--1.shop.pod.cluster.local. 5 AAAA 2001:db8:2::1",
        ),
        ("198-51-100-3.nowhere.pod.cluster.local.", A, "NXDomain"),
        ("web.shop.pod.cluster.local.", A, "NXDomain"),
    ] {
        assert_eq!(dns.answers(name, kind).await, [expected]);
    }
    let answer = dns.ask("198-51-100-3.shop.pod.cluster.local.", AAAA).await;
    assert_eq!(negative(&answer).0, ResponseCode::NoError);
}

// ── other names ──────────────────────────────────────────────────────────────

async fn with_outside(
    change: impl FnOnce(&mut cave_dns::cluster::ClusterDnsConfig),
) -> (Dns, Outside, SmallApi) {
    let api = SmallApi::start();
    put_objects(&api.client()).await;
    let outside = Outside::start().await;
    let mut config = config();
    config.upstream = Upstream::Servers(vec![outside.address]);
    config.upstream_timeout = Duration::from_millis(500);
    change(&mut config);
    let dns = Dns::start_ready(api.client(), config).await;
    (dns, outside, api)
}

#[tokio::test(flavor = "multi_thread")]
async fn other_names_go_to_the_name_servers_of_the_node() {
    let (dns, outside, _api) = with_outside(|_| {}).await;
    let expected = ["www.example.com. 300 A 192.0.2.53"];
    assert_eq!(dns.answers("www.example.com.", A).await, expected);
    // Known now, in any spelling, and the time that is left goes down.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let answer = dns.ask("WWW.example.com.", A).await;
    assert_eq!(answer.answers[0].name.to_ascii(), "WWW.example.com.");
    assert!((297..=299).contains(&answer.answers[0].ttl));
    assert!(answer.recursion_available && !answer.authoritative);
    assert_eq!(outside.seen(), ["udp www.example.com."]);

    // No such name, and for how long: the least of the SOA and its field.
    for _ in 0..2 {
        let answer = dns.ask("missing.example.com.", A).await;
        assert_eq!(answer.response_code, ResponseCode::NXDomain);
        assert_eq!(answer.authorities[0].record_type(), SOA);
    }
    assert_eq!(outside.seen().len(), 2);
    // An address nobody in the cluster has.
    let answer = dns.ask("9.113.0.203.in-addr.arpa.", PTR).await;
    assert_eq!(answer.response_code, ResponseCode::NoError);
    assert_eq!(
        outside.seen().last().unwrap(),
        "udp 9.113.0.203.in-addr.arpa."
    );
    // A name that only ends like the zone.
    dns.ask("web.notcluster.local.", A).await;
    assert_eq!(outside.seen().last().unwrap(), "udp web.notcluster.local.");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cut_answer_is_asked_for_again_over_tcp() {
    let (dns, outside, _api) = with_outside(|_| {}).await;
    // The client can take only a part and hears so.
    let answer = dns.ask("big.example.com.", A).await;
    assert!(answer.truncation);
    assert_eq!(
        outside.seen(),
        ["udp big.example.com.", "tcp big.example.com."]
    );
    let answer = ask_tcp(dns.address, "big.example.com.", A).await;
    assert!(!answer.truncation);
    assert_eq!(answer.answers.len(), 200);
    assert_eq!(outside.seen().len(), 2, "the whole answer is known");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_silent_name_server_does_not_hold_an_answer_up_for_long() {
    let (dns, _outside, _api) = with_outside(|_| {}).await;
    let start = Instant::now();
    let answers = dns.answers("silent.example.com.", A).await;
    assert_eq!(answers, ["ServFail"]);
    assert!(start.elapsed() < 3 * SECOND, "{:?}", start.elapsed());

    // The next server is asked, and the silent one is not the first any more.
    let silent = tokio::net::UdpSocket::bind(loopback()).await.unwrap();
    let mut both = vec![silent.local_addr().unwrap()];
    let (dns, outside, _api) = with_outside(|config| {
        if let Upstream::Servers(servers) = &mut config.upstream {
            servers.insert(0, both.pop().unwrap());
        }
    })
    .await;
    let expected = ["www.example.com. 300 A 192.0.2.53"];
    assert_eq!(dns.answers("www.example.com.", A).await, expected);
    let start = Instant::now();
    dns.answers("other.example.com.", A).await;
    assert!(start.elapsed() < Duration::from_millis(400));
    assert_eq!(outside.seen().len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_answer_to_another_question_is_not_taken() {
    let (dns, _outside, _api) = with_outside(|_| {}).await;
    let expected = ["odd.example.com. 300 A 192.0.2.53"];
    assert_eq!(dns.answers("odd.example.com.", A).await, expected);
    // The refusal of the only server is passed on and not kept.
    assert_eq!(dns.answers("refused.example.com.", A).await, ["Refused"]);
}

/// Section 2.5 with a name server for the other name.
#[tokio::test(flavor = "multi_thread")]
async fn an_external_name_leads_to_its_addresses() {
    let (dns, outside, _api) = with_outside(|_| {}).await;
    assert_eq!(
        dns.answers("docs.shop.svc.cluster.local.", A).await,
        [
            "docs.shop.svc.cluster.local. 5 CNAME www.example.com.",
            "www.example.com. 300 A 192.0.2.53",
        ]
    );
    let gone = dns.ask("gone.shop.svc.cluster.local.", A).await;
    assert_eq!(gone.response_code, ResponseCode::NXDomain);
    assert_eq!(
        line(&gone.answers[0]),
        "gone.shop.svc.cluster.local. 5 CNAME missing.example.com."
    );
    // More than fits into a datagram, over the other name as well.
    let big = dns.ask("large.shop.svc.cluster.local.", A).await;
    assert!(big.truncation && !big.answers.is_empty());
    let big = ask_tcp(dns.address, "large.shop.svc.cluster.local.", A).await;
    assert_eq!((big.truncation, big.answers.len()), (false, 201));
    // A name that leads to itself ends somewhere.
    let circle = dns.ask("circle.shop.svc.cluster.local.", A).await;
    assert_eq!(circle.response_code, ResponseCode::ServFail);
    assert_eq!(outside.seen().len(), 4);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_name_servers_come_from_resolv_conf_also_when_it_changes() {
    let outside = Outside::start().await;
    let folder = std::env::temp_dir().join(format!("cave-resolv-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let file = folder.join("resolv.conf");
    std::fs::write(&file, "# nothing yet\nsearch example.org\n").unwrap();
    let api = SmallApi::start();
    let mut config = config();
    config.upstream = Upstream::ResolvConf(file.clone());
    config.upstream_port = outside.address.port();
    let dns = Dns::start_ready(api.client(), config).await;
    let name = "www.example.com.";
    assert_eq!(dns.answers(name, A).await, ["ServFail"]);
    std::fs::write(&file, "search example.org\nnameserver 127.0.0.1\n").unwrap();
    let expected = ["www.example.com. 300 A 192.0.2.53"];
    dns.answers_within(10 * SECOND, name, A, &expected).await;
    std::fs::remove_dir_all(&folder).unwrap();
}

// ── messages and connections ─────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread")]
async fn an_answer_has_the_size_the_client_can_take() {
    let api = SmallApi::start();
    let client = api.client();
    put_namespace(&client, "shop").await;
    let ports = json!([{ "name": "x", "port": 1 }]);
    put_service(
        &client,
        "shop",
        "many",
        json!({ "clusterIP": "None", "ports": ports }),
    )
    .await;
    let endpoints: Vec<_> = (1..=200)
        .map(|i| json!({ "addresses": [format!("198.51.100.{i}")] }))
        .collect();
    put_slice(
        &client,
        "shop",
        "many",
        "a",
        "IPv4",
        ports,
        json!(endpoints),
    )
    .await;
    let dns = Dns::start_ready(client, config()).await;

    let name = "many.shop.svc.cluster.local.";
    let plain = question(name, A);
    for (question, limit) in [
        (plain.clone(), 512),
        (with_size(plain.clone(), 100), 512),
        (with_size(plain.clone(), 700), 700),
        (with_size(plain.clone(), 1232), 1232),
        // More does not fit into one packet on every way.
        (with_size(plain.clone(), 65000), 1232),
    ] {
        let bytes = send(dns.address, &question.to_vec().unwrap(), SECOND).await;
        let bytes = bytes.unwrap();
        assert!(bytes.len() <= limit, "{} of {limit}", bytes.len());
        let answer = Message::from_vec(&bytes).unwrap();
        assert!(answer.truncation);
        // As many as fit, for clients that do not ask again.
        assert!(
            answer.answers.len() * 16 > limit - 100,
            "{}",
            answer.answers.len()
        );
        assert_eq!(answer.edns.is_some(), question.edns.is_some());
    }
    let answer = ask_tcp(dns.address, name, A).await;
    assert!(!answer.truncation);
    assert_eq!(answer.answers.len(), 200);
    // Not always the same address first.
    let mut first = std::collections::HashSet::new();
    for _ in 0..20 {
        let answer = ask_tcp(dns.address, name, A).await;
        first.insert(line(&answer.answers[0]));
    }
    assert!(first.len() > 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn several_questions_on_one_connection() {
    let (dns, _outside, _api) = with_outside(|_| {}).await;
    let mut stream = TcpStream::connect(dns.address).await.unwrap();
    // All at once; one that takes long does not hold the others up.
    let names = [
        "silent.example.com.",
        "web.shop.svc.cluster.local.",
        "plain.shop.svc.cluster.local.",
        "www.example.com.",
    ];
    let questions: Vec<Message> = names.iter().map(|name| question(name, A)).collect();
    for question in &questions {
        write_tcp(&mut stream, &question.to_vec().unwrap()).await;
    }
    let mut order = Vec::new();
    for _ in names {
        let answer = Message::from_vec(&read_tcp(&mut stream).await.unwrap()).unwrap();
        order.push(questions.iter().position(|q| q.id == answer.id).unwrap());
    }
    assert_eq!(order.pop(), Some(0));
    order.sort();
    assert_eq!(order, [1, 2, 3]);
}

#[tokio::test(flavor = "multi_thread")]
async fn broken_messages() {
    let api = SmallApi::start();
    put_objects(&api.client()).await;
    let dns = Dns::start_ready(api.client(), config()).await;
    let good = question("web.shop.svc.cluster.local.", A).to_vec().unwrap();
    let short = Duration::from_millis(200);

    // Nothing to answer to: too short for a header, and an answer.
    for bytes in [&good[..0], &good[..11]] {
        assert_eq!(send(dns.address, bytes, short).await, None);
    }
    let mut answer = good.clone();
    answer[2] |= 0x80;
    assert_eq!(send(dns.address, &answer, short).await, None);

    let mut cases = Vec::new();
    let mut code = |what, bytes: Vec<u8>, code| cases.push((what, bytes, code));
    code(
        "cut in the name",
        good[..20].to_vec(),
        ResponseCode::FormErr,
    );
    code("only a header", good[..12].to_vec(), ResponseCode::FormErr);
    let mut none = good[..12].to_vec();
    none[5] = 0;
    code("no question", none, ResponseCode::FormErr);
    let mut two = good.clone();
    two[5] = 2;
    two.extend_from_slice(&good[12..]);
    code("two questions", two, ResponseCode::FormErr);
    let mut pointer = good[..12].to_vec();
    pointer.extend_from_slice(&[0xc0, 12, 0, 1, 0, 1]);
    code(
        "a name that points to itself",
        pointer,
        ResponseCode::FormErr,
    );
    let mut more = good.clone();
    more[11] = 200;
    code("fewer records than it says", more, ResponseCode::FormErr);
    let mut status = good.clone();
    status[2] |= 2 << 3;
    code("another operation", status, ResponseCode::NotImp);
    let mut chaos = good.clone();
    *chaos.last_mut().unwrap() = 3;
    code("another class", chaos, ResponseCode::Refused);
    code("much too long", vec![b'x'; 5000], ResponseCode::FormErr);
    for (what, bytes, code) in cases {
        let answer = send(dns.address, &bytes, SECOND).await;
        let answer = Message::from_vec(&answer.expect(what)).expect(what);
        if what != "much too long" {
            assert_eq!(answer.response_code, code, "{what}");
            assert_eq!(answer.id, u16::from_be_bytes([bytes[0], bytes[1]]));
        }
        assert_eq!(answer.message_type, MessageType::Response);
    }
    // A version of EDNS that is not there yet (RFC 6891 section 6.1.3).
    let mut future = with_size(question("web.shop.svc.cluster.local.", A), 1232);
    future.edns.as_mut().unwrap().set_version(1);
    let answer = send(dns.address, &future.to_vec().unwrap(), SECOND).await;
    let answer = Message::from_vec(&answer.unwrap()).unwrap();
    // 16; the library calls it by its other name.
    assert_eq!(
        u16::from(answer.response_code),
        u16::from(ResponseCode::BADVERS)
    );
    assert_eq!(answer.op_code, OpCode::Query);
    assert_eq!(answer.edns.unwrap().version(), 0);

    // Over TCP a broken message ends the connection after its answer.
    let mut stream = TcpStream::connect(dns.address).await.unwrap();
    write_tcp(&mut stream, &good[..20]).await;
    let answer = Message::from_vec(&read_tcp(&mut stream).await.unwrap()).unwrap();
    assert_eq!(answer.response_code, ResponseCode::FormErr);
    assert_eq!(read_tcp(&mut stream).await, None);
    // One that is longer than any question ends it at once.
    let mut stream = TcpStream::connect(dns.address).await.unwrap();
    stream.write_all(&[0xff, 0xff]).await.unwrap();
    assert_eq!(read_tcp(&mut stream).await, None);
    // And the server goes on.
    let web = "web.shop.svc.cluster.local. 5 A 192.0.2.10";
    assert_eq!(dns.answers("web.shop.svc.cluster.local.", A).await, [web]);
}

#[tokio::test(flavor = "multi_thread")]
async fn what_one_client_can_hold_has_limits() {
    let (dns, outside, _api) = with_outside(|config| {
        config.limits.connections_of_a_client = 3;
        config.limits.idle = Duration::from_millis(600);
        config.limits.questions_of_a_client = 4;
        config.upstream_timeout = SECOND;
    })
    .await;
    // Connections: the fourth is closed, and one that says nothing as well.
    let mut held = Vec::new();
    for _ in 0..3 {
        held.push(TcpStream::connect(dns.address).await.unwrap());
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let mut fourth = TcpStream::connect(dns.address).await.unwrap();
    let start = Instant::now();
    assert!(matches!(fourth.read(&mut [0; 1]).await, Ok(0) | Err(_)));
    assert!(start.elapsed() < Duration::from_millis(400));
    // Half a message is not a reason to wait longer.
    held[0].write_all(&[0, 40, 1]).await.unwrap();
    for stream in &mut held {
        assert!(matches!(stream.read(&mut [0; 1]).await, Ok(0) | Err(_)));
    }
    assert!(start.elapsed() < 2 * SECOND);
    within(SECOND, "room again", || async {
        let mut stream = TcpStream::connect(dns.address).await.unwrap();
        let bytes = question("web.shop.svc.cluster.local.", A).to_vec().unwrap();
        write_tcp(&mut stream, &bytes).await;
        let answer = read_tcp(&mut stream).await;
        answer.map(drop).ok_or_else(|| "closed".to_string())
    })
    .await;

    // Questions that wait for a name server: the fifth is refused at once,
    // and what the server knows itself is still answered.
    let waiting: Vec<_> = (0..4)
        .map(|i| {
            let address = dns.address;
            let name = format!("silent.n{i}.example.com.");
            tokio::spawn(async move { ask(address, &name, A).await })
        })
        .collect();
    within(SECOND, "four questions on their way", || async {
        match outside.seen().len() {
            4.. => Ok(()),
            n => Err(n.to_string()),
        }
    })
    .await;
    let start = Instant::now();
    assert_eq!(dns.answers("fifth.example.com.", A).await, ["Refused"]);
    let web = ["web.shop.svc.cluster.local. 5 A 192.0.2.10"];
    assert_eq!(dns.answers("web.shop.svc.cluster.local.", A).await, web);
    assert!(start.elapsed() < Duration::from_millis(300));
    for question in waiting {
        assert_eq!(
            question.await.unwrap().response_code,
            ResponseCode::ServFail
        );
    }
    assert_eq!(
        dns.answers("sixth.example.com.", A).await,
        ["sixth.example.com. 300 A 192.0.2.53"]
    );
}

/// Answers that a client does not take do not pile up.
#[tokio::test(flavor = "multi_thread")]
async fn answers_that_wait_have_limits() {
    let (dns, _outside, _api) = with_outside(|config| {
        config.limits.waiting_bytes_of_a_client = 300_000;
        config.limits.idle = 20 * SECOND;
    })
    .await;
    let huge = ask_tcp(dns.address, "huge.example.com.", A).await;
    assert_eq!(huge.answers.len(), 3500);
    // Every answer is some 56 KB, and nobody reads them.
    let bytes = question("huge.example.com.", A).to_vec().unwrap();
    let mut stream = TcpStream::connect(dns.address).await.unwrap();
    let start = Instant::now();
    let mut framed = (bytes.len() as u16).to_be_bytes().to_vec();
    framed.extend_from_slice(&bytes);
    let mut ended = false;
    for _ in 0..2000 {
        if stream.write_all(&framed).await.is_err() {
            ended = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    assert!(
        ended && start.elapsed() < 10 * SECOND,
        "the connection ends"
    );
    // What it held is free again.
    let huge = ask_tcp(dns.address, "huge.example.com.", A).await;
    assert_eq!(huge.answers.len(), 3500);
}

/// A name server that does not know the OPT record is asked without it.
#[tokio::test(flavor = "multi_thread")]
async fn a_name_server_without_edns() {
    for to_edns in [ToEdns::Refuse, ToEdns::RefuseShort] {
        let api = SmallApi::start();
        put_objects(&api.client()).await;
        let outside = Outside::start_with(to_edns).await;
        let mut config = config();
        config.upstream = Upstream::Servers(vec![outside.address]);
        let dns = Dns::start_ready(api.client(), config).await;
        let start = Instant::now();
        for (name, asked) in [("www", 2), ("other", 3)] {
            let name = format!("{name}.example.com.");
            let expected = format!("{name} 300 A 192.0.2.53");
            assert_eq!(dns.answers(&name, A).await, [expected]);
            // From the second name on it is known.
            assert_eq!(outside.seen().len(), asked);
        }
        assert!(start.elapsed() < SECOND);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_ports_are_free_after_a_stop() {
    let api = SmallApi::start();
    for _ in 0..20 {
        let mut config = config();
        // Nobody answers there.
        let silent = tokio::net::UdpSocket::bind(loopback()).await.unwrap();
        config.upstream = Upstream::Servers(vec![silent.local_addr().unwrap()]);
        let dns = Dns::start(api.client(), config).await;
        let socket = tokio::net::UdpSocket::bind(loopback()).await.unwrap();
        for i in 0..50 {
            let question = question(&format!("n{i}.example.com."), A);
            let bytes = question.to_vec().unwrap();
            socket.send_to(&bytes, dns.address).await.unwrap();
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
        let address = dns.address;
        dns.stop().await;
        tokio::net::UdpSocket::bind(address).await.expect("free");
    }
}

/// Two thousand services, and how long the questions of a search list take.
#[tokio::test(flavor = "multi_thread")]
async fn many_services() {
    let api = SmallApi::start();
    let client = api.client();
    put_namespace(&client, "many").await;
    let puts = (0..2000).map(|i| {
        let client = client.clone();
        async move {
            let ip = format!("10.96.{}.{}", i / 250, i % 250 + 1);
            let spec = json!({ "clusterIP": ip, "ports": [{ "port": 80 }] });
            put_service(&client, "many", &format!("s{i}"), spec).await;
        }
    });
    use futures::StreamExt;
    futures::stream::iter(puts)
        .buffer_unordered(16)
        .collect::<Vec<_>>()
        .await;
    let dns = Dns::start_ready(client.clone(), config()).await;
    let start = Instant::now();
    for i in 0..1000 {
        let name = format!("s{i}.many.svc.cluster.local.");
        let ip = format!("{name} 5 A 10.96.{}.{}", i / 250, i % 250 + 1);
        assert_eq!(dns.answers(&name, A).await, [ip]);
        let name = format!("s{i}.many.many.svc.cluster.local.");
        assert_eq!(dns.answers(&name, A).await, ["NXDomain"]);
    }
    let each = start.elapsed() / 2000;
    assert!(each < Duration::from_millis(5), "{each:?} for a question");
    let spec = json!({ "clusterIP": "10.96.99.1", "ports": [{ "port": 80 }] });
    put_service(&client, "many", "last", spec).await;
    let name = "last.many.svc.cluster.local.";
    let expected = "last.many.svc.cluster.local. 5 A 10.96.99.1";
    dns.answers_within(SECOND, name, A, &[expected]).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_port_that_is_taken_is_said_at_the_start() {
    let taken = tokio::net::UdpSocket::bind(loopback()).await.unwrap();
    let address = taken.local_addr().unwrap();
    let config = cave_dns::cluster::ClusterDnsConfig::new(vec![address]);
    let error = cave_dns::cluster::ClusterDns::bind(config).await.err();
    let error = error.expect("an error").to_string();
    assert!(error.contains(&address.to_string()), "{error}");
}
