// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The same questions to CoreDNS 1.14.3 (Apache-2.0), with the same objects.

use super::cluster_support::programs::{COREDNS, Running, get};
use super::cluster_support::real::RealApi;
use super::cluster_support::within;
use super::tools::*;
use cave_dns::cluster::Upstream;
use hickory_proto::op::Message;
use hickory_proto::rr::RecordType::{self, A, AAAA, ANY, CNAME, MX, NS, PTR, SRV, TXT};
use std::process::Command;

/// The parts of an answer that have to be the same.
fn essence(answer: &Message) -> String {
    let sorted = |records: &[hickory_proto::rr::Record]| {
        // How long an answer from outside holds depends on when it came.
        let mut lines: Vec<String> = records
            .iter()
            .map(|r| line(r).replace("example.com. 299 ", "example.com. 300 "))
            .collect();
        lines.sort();
        lines
    };
    // The serial number of the zone is the time.
    let authorities: Vec<String> = answer
        .authorities
        .iter()
        .map(|r| format!("{} {} {}", r.name, r.ttl, r.record_type()))
        .collect();
    format!(
        "{:?} aa={} {:#?} {authorities:?}",
        answer.response_code,
        answer.authoritative,
        sorted(&answer.answers),
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn the_answers_are_those_of_coredns() {
    let left_out = |why| println!("LEFT OUT the_answers_are_those_of_coredns: {why}");
    let coredns = match tokio::task::spawn_blocking(|| get(&COREDNS)).await.unwrap() {
        Ok(program) => program,
        Err(why) => return left_out(why),
    };
    let api = match RealApi::start("coredns").await {
        Ok(api) => api,
        Err(why) => return left_out(why),
    };
    put_objects(&api.client()).await;
    let mut config = config();
    config.pods_by_address = true;
    let outside = Outside::start().await;
    config.upstream = Upstream::Servers(vec![outside.address]);
    let ours = Dns::start_ready(api.client(), config).await;

    let port = std::net::UdpSocket::bind(loopback())
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let corefile = api.folder().join("Corefile");
    let text = format!(
        ".:{port} {{
    bind 127.0.0.1
    kubernetes cluster.local in-addr.arpa ip6.arpa {{
        kubeconfig {}
        pods insecure
        fallthrough in-addr.arpa ip6.arpa
    }}
    forward . {}
}}\n",
        api.kubeconfig().display(),
        outside.address
    );
    std::fs::write(&corefile, text).unwrap();
    let running = Running::start(
        Command::new(coredns).arg("-conf").arg(&corefile),
        api.folder().join("coredns.log"),
    )
    .unwrap();
    let theirs = ([127, 0, 0, 1], port).into();
    let first = "kubernetes.default.svc.cluster.local.";
    for server in [theirs, ours.address] {
        within(20 * SECOND, "the first service", || async {
            let bytes = with_size(question(first, A), 1232).to_vec().unwrap();
            let answer = send(server, &bytes, SECOND / 5).await;
            let answer = answer.map(|bytes| lines(&Message::from_vec(&bytes).unwrap()));
            match answer {
                Some(lines) if lines.len() == 1 && lines[0].ends_with("192.0.2.1") => Ok(()),
                other => Err(format!("{other:?} {}", running.said())),
            }
        })
        .await;
    }

    let names = [
        "cluster.local.",
        "svc.cluster.local.",
        "pod.cluster.local.",
        "dns-version.cluster.local.",
        "other.cluster.local.",
        "shop.svc.cluster.local.",
        "nowhere.svc.cluster.local.",
        "shop.pod.cluster.local.",
        "nowhere.pod.cluster.local.",
        "kubernetes.default.svc.cluster.local.",
        "_https._tcp.kubernetes.default.svc.cluster.local.",
        "web.shop.svc.cluster.local.",
        "Web.SHOP.svc.cluster.local.",
        "web.empty.svc.cluster.local.",
        "web.nowhere.svc.cluster.local.",
        "web.shop.shop.svc.cluster.local.",
        "_http._tcp.web.shop.svc.cluster.local.",
        "_talk._udp.web.shop.svc.cluster.local.",
        "_talk._tcp.web.shop.svc.cluster.local.",
        "_smtp._tcp.web.shop.svc.cluster.local.",
        "198-51-100-80.web.shop.svc.cluster.local.",
        "plain.shop.svc.cluster.local.",
        "pets.shop.svc.cluster.local.",
        "my-pet.pets.shop.svc.cluster.local.",
        "198-51-100-3.pets.shop.svc.cluster.local.",
        "198-51-100-1.pets.shop.svc.cluster.local.",
        "ill.pets.shop.svc.cluster.local.",
        "_https._tcp.pets.shop.svc.cluster.local.",
        "nobody.shop.svc.cluster.local.",
        "portless.shop.svc.cluster.local.",
        "early.shop.svc.cluster.local.",
        "inner.shop.svc.cluster.local.",
        "docs.shop.svc.cluster.local.",
        "www.example.com.",
        "missing.example.com.",
        "a.b.c.web.shop.svc.cluster.local.",
        "198-51-100-3.shop.pod.cluster.local.",
        "2001-db8-2--1.shop.pod.cluster.local.",
        "198-51-100-3.nowhere.pod.cluster.local.",
        "web.shop.pod.cluster.local.",
        "1.2.0.192.in-addr.arpa.",
        "10.2.0.192.in-addr.arpa.",
        "1.100.51.198.in-addr.arpa.",
        "3.100.51.198.in-addr.arpa.",
        "4.100.51.198.in-addr.arpa.",
        "80.100.51.198.in-addr.arpa.",
        "0.1.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.1.0.0.0.8.b.d.0.1.0.0.2.ip6.arpa.",
        "9.113.0.203.in-addr.arpa.",
    ];
    // Where the two differ, and why ours is as it is.
    let differs = |name: &str, kind: RecordType| match (name, kind) {
        // Each server names itself.
        ("cluster.local.", NS) => true,
        // RFC 1034 section 3.6.2: an alias is the answer for every type.
        // CoreDNS looks for the addresses only.
        ("inner.shop.svc.cluster.local." | "docs.shop.svc.cluster.local.", kind) => {
            !matches!(kind, A | AAAA | CNAME)
        }
        // RFC 2308 section 2: "no such name" is about all types. These names
        // have records of another type or names below them.
        ("cluster.local." | "svc.cluster.local." | "pod.cluster.local.", TXT) => true,
        ("shop.svc.cluster.local." | "shop.pod.cluster.local.", TXT) => true,
        ("dns-version.cluster.local.", kind) => kind != TXT,
        (name, kind) if name.ends_with(".arpa.") => {
            let is_known = !name.starts_with("4.") && !name.starts_with("9.");
            is_known && kind != PTR
        }
        // The address of a pod comes without a port; CoreDNS says port 0.
        (name, SRV) => name.starts_with("198-51-100-3.shop.pod") || name.starts_with("2001-"),
        _ => false,
    };
    let mut different = Vec::new();
    for name in names {
        for kind in [A, AAAA, SRV, PTR, TXT, CNAME, MX, NS, ANY] {
            let [a, b] = [
                essence(&ours.ask(name, kind).await),
                essence(&ask(theirs, name, kind).await),
            ];
            if (a != b) != differs(name, kind) {
                different.push(format!("{name} {kind}\nours: {a}\nCoreDNS: {b}"));
            }
        }
    }
    assert!(different.is_empty(), "{}", different.join("\n\n"));
}
