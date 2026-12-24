// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Datagrams that go on.
//!
//! The kernel remembers where it led the first datagram of a flow and leads
//! the next ones there too, for as long as they come. When that endpoint is
//! gone, or when there was no service yet, it has to forget the flow (as
//! `CleanStaleEntries` in pkg/proxy/conntrack does). Connections of TCP and
//! SCTP end by themselves.

use super::ServiceRulesError as Error;
use super::nft::{find, output};
use super::plan::{Datagrams, Place};
use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;
use tokio::process::Command;
use tracing::warn;

pub(super) struct Flows {
    program: Option<PathBuf>,
    limit: Duration,
    warned: bool,
}

/// Where a flow was sent, and who answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Flow {
    to: Place,
    from: Place,
}

/// Reads a line of `conntrack -L`: the way there and the way back, each with
/// `src=`, `dst=`, `sport=` and `dport=`.
fn read(line: &str) -> Option<Flow> {
    let values = |name: &'static str| {
        let words = line.split_ascii_whitespace();
        words.filter_map(move |w| w.strip_prefix(name)?.strip_prefix('='))
    };
    Some(Flow {
        to: (
            values("dst").next()?.parse().ok()?,
            values("dport").next()?.parse().ok()?,
        ),
        from: (
            values("src").nth(1)?.parse().ok()?,
            values("sport").nth(1)?.parse().ok()?,
        ),
    })
}

impl Datagrams {
    /// Whether a flow to a service ends at something that is not one of its
    /// endpoints that work.
    fn is_stale(&self, flow: &Flow, of_node: &BTreeSet<IpAddr>) -> bool {
        let (ip, port) = flow.to;
        let endpoints = self.by_address.get(&flow.to).or_else(|| {
            let by_port = self.by_node_port.get(&(ip.is_ipv4(), port));
            by_port.filter(|_| of_node.contains(&ip))
        });
        endpoints.is_some_and(|endpoints| !endpoints.contains(&flow.from))
    }
}

/// The addresses of the node, as the kernel lists them. `thread-self`: a
/// thread can be in another network than the first one of its process.
pub(super) fn addresses_of_node() -> BTreeSet<IpAddr> {
    let read = |path: &str| std::fs::read_to_string(path).unwrap_or_default();
    let mut ips = local_ipv4(&read("/proc/thread-self/net/fib_trie"));
    ips.extend(local_ipv6(&read("/proc/thread-self/net/if_inet6")));
    ips.retain(|ip| !ip.is_loopback());
    ips
}

/// The address of a leaf comes on the line before `/32 host LOCAL`.
fn local_ipv4(fib_trie: &str) -> BTreeSet<IpAddr> {
    let lines = fib_trie.lines().zip(fib_trie.lines().skip(1));
    lines
        .filter(|(_, next)| next.trim() == "/32 host LOCAL")
        .filter_map(|(line, _)| line.trim().strip_prefix("|-- ")?.parse::<Ipv4Addr>().ok())
        .map(IpAddr::V4)
        .collect()
}

fn local_ipv6(if_inet6: &str) -> BTreeSet<IpAddr> {
    let words = if_inet6.lines().filter_map(|l| l.split(' ').next());
    let numbers = words.filter_map(|word| u128::from_str_radix(word, 16).ok());
    numbers.map(|n| IpAddr::V6(Ipv6Addr::from(n))).collect()
}

impl Flows {
    pub(super) fn new(limit: Duration) -> Self {
        Self {
            program: find("conntrack"),
            limit,
            warned: false,
        }
    }

    /// Makes the kernel forget the flows that end nowhere.
    pub(super) async fn forget_stale(&mut self, datagrams: &Datagrams) {
        let Some(program) = &self.program else {
            if !std::mem::replace(&mut self.warned, true) {
                warn!(
                    "conntrack is missing (package conntrack): a client that goes on sending \
                     datagrams to a service is not led to a new endpoint"
                );
            }
            return;
        };
        let run = async |args: &[&str]| -> Result<(bool, String, String), Error> {
            let mut command = Command::new(program);
            command
                .args(args)
                .stdin(Stdio::null())
                .stdout(Stdio::piped());
            let output = output(&mut command, self.limit).await?;
            let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
            let (said, trouble) = (text(&output.stdout), text(&output.stderr));
            Ok((output.status.success(), said, trouble))
        };
        let of_node = addresses_of_node();
        for ipv4 in [true, false] {
            let concerns = datagrams
                .by_address
                .keys()
                .any(|(ip, _)| ip.is_ipv4() == ipv4);
            if !concerns {
                continue;
            }
            let family = if ipv4 { "ipv4" } else { "ipv6" };
            let list = match run(&["-L", "-f", family, "-p", "udp"]).await {
                Ok((true, list, _)) => list,
                Ok((false, _, error)) => {
                    warn!(%error, "cannot list the flows of datagrams");
                    continue;
                }
                Err(error) => {
                    warn!(%error, "cannot list the flows of datagrams");
                    continue;
                }
            };
            let flows: BTreeSet<Flow> = list
                .lines()
                .filter_map(read)
                .filter(|flow| datagrams.is_stale(flow, &of_node))
                .collect();
            for Flow { to, from } in flows {
                let [to_ip, from_ip] = [to.0, from.0].map(|ip| ip.to_string());
                let [to_port, from_port] = [to.1, from.1].map(|port| port.to_string());
                let mut args = vec!["-D", "-f", family, "-p", "udp"];
                args.extend(["--orig-dst", &to_ip, "--orig-port-dst", &to_port]);
                args.extend(["--reply-src", &from_ip, "--reply-port-src", &from_port]);
                // It fails also when there is no such flow any more.
                match run(&args).await {
                    Ok((false, _, error)) if !error.contains(" 0 flow entries") => {
                        warn!(%error, "cannot forget a flow of datagrams");
                    }
                    Err(error) => warn!(%error, "cannot forget a flow of datagrams"),
                    Ok(_) => {}
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_flow_is_stale_when_its_end_is_no_endpoint() {
        let line = "udp      17 29 src=10.77.0.13 dst=192.0.2.10 sport=40000 dport=53 [UNREPLIED] \
                    src=10.77.0.11 dst=10.77.0.1 sport=80 dport=40000 mark=0 use=1";
        let flow = read(line).unwrap();
        let place = |ip: &str, port| (ip.parse::<IpAddr>().unwrap(), port);
        assert_eq!(flow.to, place("192.0.2.10", 53));
        assert_eq!(flow.from, place("10.77.0.11", 80));
        assert_eq!(read("conntrack v1.4.8"), None);

        let node = BTreeSet::from([place("203.0.113.1", 0).0]);
        let mut datagrams = Datagrams::default();
        assert!(!datagrams.is_stale(&flow, &node));
        let ends = BTreeSet::from([place("10.77.0.11", 80)]);
        datagrams.by_address.insert(flow.to, ends.clone());
        assert!(!datagrams.is_stale(&flow, &node));
        datagrams.by_address.insert(flow.to, BTreeSet::new());
        assert!(datagrams.is_stale(&flow, &node));

        // A port of the node is one on its own addresses only.
        datagrams
            .by_node_port
            .insert((true, 30053), BTreeSet::new());
        let [mine, other] = ["203.0.113.1", "203.0.113.2"].map(|ip| Flow {
            to: place(ip, 30053),
            from: flow.from,
        });
        assert!(datagrams.is_stale(&mine, &node));
        assert!(!datagrams.is_stale(&other, &node));
    }

    #[test]
    fn addresses_from_the_lists_of_the_kernel() {
        let trie = "Main:\n  +-- 203.0.113.0/24 2 0 2\n     |-- 203.0.113.0\n        /24 link UNICAST\n\
                    Local:\n     |-- 203.0.113.1\n        /32 host LOCAL\n     |-- 203.0.113.255\n\
                    \u{20}       /32 link BROADCAST\n";
        let ips: Vec<String> = local_ipv4(trie).iter().map(IpAddr::to_string).collect();
        assert_eq!(ips, ["203.0.113.1"]);
        let list = "20010db8000000000000000000000001 02 40 00 80     eth0\n";
        let ips: Vec<String> = local_ipv6(list).iter().map(IpAddr::to_string).collect();
        assert_eq!(ips, ["2001:db8::1"]);
    }
}
