// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The address keeper against a simple model of it.

use super::error::NetworkError;
use super::ledger::Ledger;
use super::range::Range;
use super::types::{AttachmentState, Pod, PortMapping, PortProtocol};
use ipnet::IpNet;
use proptest::prelude::*;
use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;
use std::path::Path;

fn range(text: &str) -> Range {
    Range::new(text.parse::<IpNet>().unwrap()).unwrap()
}

fn pod(id: &str) -> Pod {
    Pod::new(id, "default", id, &format!("uid-{id}"))
}

fn port(host: u16, protocol: PortProtocol) -> PortMapping {
    PortMapping {
        host_ip: None,
        host_port: host,
        container_port: 80,
        protocol,
    }
}

fn reserve(ledger: &Ledger, id: &str, ranges: &[Range]) -> super::Result<Vec<IpAddr>> {
    reserve_pod(ledger, &pod(id), ranges)
}

fn reserve_pod(ledger: &Ledger, pod: &Pod, ranges: &[Range]) -> super::Result<Vec<IpAddr>> {
    let entry = ledger.reserve(pod, Path::new("/run/netns/x"), "eth0", ranges, None)?;
    Ok(entry
        .attachment
        .addresses
        .iter()
        .map(|a| a.addr())
        .collect())
}

fn ip(text: &str) -> IpAddr {
    text.parse().unwrap()
}

#[test]
fn the_first_address_is_the_gateway_and_pods_come_after_it() {
    let dir = tempfile::tempdir().unwrap();
    let ledger = Ledger::open(dir.path()).unwrap();
    let r = range("10.1.2.0/29");
    assert_eq!(r.gateway(), ip("10.1.2.1"));
    assert_eq!(reserve(&ledger, "a", &[r]).unwrap(), [ip("10.1.2.2")]);
    assert_eq!(reserve(&ledger, "b", &[r]).unwrap(), [ip("10.1.2.3")]);
}

#[test]
fn a_pod_gets_one_address_of_each_family_with_the_prefix_of_the_range() {
    let dir = tempfile::tempdir().unwrap();
    let ledger = Ledger::open(dir.path()).unwrap();
    let ranges = [range("10.1.2.0/24"), range("fd00:1::/64")];
    let entry = ledger
        .reserve(&pod("a"), Path::new("/n"), "eth0", &ranges, None)
        .unwrap();
    let text: Vec<String> = entry
        .attachment
        .addresses
        .iter()
        .map(|a| a.to_string())
        .collect();
    assert_eq!(text, ["10.1.2.2/24", "fd00:1::2/64"]);
    assert_eq!(entry.attachment.gateways, [ip("10.1.2.1"), ip("fd00:1::1")]);
    assert_eq!(entry.attachment.state, AttachmentState::Attaching);
}

#[test]
fn the_same_id_keeps_its_address_also_after_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let r = [range("10.1.2.0/24"), range("fd00:1::/64")];
    let first = {
        let ledger = Ledger::open(dir.path()).unwrap();
        let first = reserve(&ledger, "a", &r).unwrap();
        assert_eq!(reserve(&ledger, "a", &r).unwrap(), first);
        first
    };
    let ledger = Ledger::open(dir.path()).unwrap();
    assert_eq!(reserve(&ledger, "a", &r).unwrap(), first);
    assert_ne!(reserve(&ledger, "b", &r).unwrap(), first);
}

#[test]
fn an_id_belongs_to_one_pod() {
    let dir = tempfile::tempdir().unwrap();
    let ledger = Ledger::open(dir.path()).unwrap();
    let r = [range("10.1.2.0/24")];
    reserve(&ledger, "a", &r).unwrap();
    let other = Pod::new("a", "default", "someone-else", "uid-2");
    let error = reserve_pod(&ledger, &other, &r).unwrap_err();
    assert!(matches!(error, NetworkError::IdInUse { .. }), "{error}");
    assert!(error.to_string().contains("default/a"), "{error}");
}

#[test]
fn a_used_up_range_says_so_and_gives_out_a_freed_address() {
    let dir = tempfile::tempdir().unwrap();
    let ledger = Ledger::open(dir.path()).unwrap();
    // Eight addresses: the network, the gateway and the broadcast address are
    // not for pods.
    let r = [range("10.1.2.0/29")];
    for n in 0..5 {
        reserve(&ledger, &format!("p{n}"), &r).unwrap();
    }
    let error = reserve(&ledger, "late", &r).unwrap_err();
    assert_eq!(
        error.to_string(),
        "no free address in the pod range 10.1.2.0/29: all 5 are in use"
    );
    assert!(ledger.get("late").is_none());
    ledger.free("p3").unwrap();
    assert_eq!(reserve(&ledger, "late", &r).unwrap(), [ip("10.1.2.5")]);
}

#[test]
fn when_one_family_is_used_up_nothing_of_the_other_is_taken() {
    let dir = tempfile::tempdir().unwrap();
    let ledger = Ledger::open(dir.path()).unwrap();
    let r = [range("fd00:1::/64"), range("10.1.2.0/30")];
    reserve(&ledger, "a", &r).unwrap();
    assert!(reserve(&ledger, "b", &r).is_err());
    assert_eq!(ledger.entries().len(), 1);
}

#[test]
fn a_freed_address_is_the_last_to_be_given_out_again() {
    let dir = tempfile::tempdir().unwrap();
    let r = [range("10.1.2.0/24")];
    let ledger = Ledger::open(dir.path()).unwrap();
    assert_eq!(reserve(&ledger, "a", &r).unwrap(), [ip("10.1.2.2")]);
    ledger.free("a").unwrap();
    assert_eq!(reserve(&ledger, "b", &r).unwrap(), [ip("10.1.2.3")]);
    ledger.free("b").unwrap();
    drop(ledger);
    let ledger = Ledger::open(dir.path()).unwrap();
    assert_eq!(reserve(&ledger, "c", &r).unwrap(), [ip("10.1.2.4")]);
}

#[test]
fn ranges_that_are_too_small_are_refused() {
    for text in ["10.1.2.0/31", "10.1.2.0/32", "fd00::/127", "fd00::/128"] {
        let error = Range::new(text.parse().unwrap()).unwrap_err();
        assert!(error.to_string().contains(text), "{error}");
    }
    assert_eq!(range("10.1.2.9/24").to_string(), "10.1.2.0/24");
}

#[test]
fn a_port_of_the_node_leads_to_one_pod() {
    let dir = tempfile::tempdir().unwrap();
    let ledger = Ledger::open(dir.path()).unwrap();
    let r = [range("10.1.2.0/24")];
    let mut a = pod("a");
    a.ports = vec![port(8080, PortProtocol::Tcp)];
    reserve_pod(&ledger, &a, &r).unwrap();

    let mut b = pod("b");
    b.ports = vec![port(8080, PortProtocol::Udp)];
    reserve_pod(&ledger, &b, &r).unwrap();

    let mut c = pod("c");
    c.ports = vec![port(8080, PortProtocol::Tcp)];
    c.ports[0].host_ip = Some(ip("192.0.2.1"));
    let error = reserve_pod(&ledger, &c, &r).unwrap_err();
    assert_eq!(
        error.to_string(),
        "port 8080/tcp of the node already leads to pod default/a"
    );
    assert!(ledger.get("c").is_none());

    // Two addresses of the node are two different ports.
    ledger.free("a").unwrap();
    reserve_pod(&ledger, &c, &r).unwrap();
    let mut d = pod("d");
    d.ports = vec![port(8080, PortProtocol::Tcp)];
    d.ports[0].host_ip = Some(ip("192.0.2.2"));
    reserve_pod(&ledger, &d, &r).unwrap();
}

#[test]
fn a_damaged_file_is_an_error_and_stays_as_it_is() {
    let dir = tempfile::tempdir().unwrap();
    let r = [range("10.1.2.0/24")];
    let path = {
        let ledger = Ledger::open(dir.path()).unwrap();
        reserve(&ledger, "a", &r).unwrap();
        ledger.path().to_path_buf()
    };
    std::fs::write(&path, "{ half").unwrap();
    let error = Ledger::open(dir.path()).unwrap_err();
    assert!(
        error.to_string().contains(path.to_str().unwrap()),
        "{error}"
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "{ half");

    // A file of a later version is not read as if it were ours.
    std::fs::write(&path, r#"{"version":99,"entries":{},"last":{}}"#).unwrap();
    let error = Ledger::open(dir.path()).unwrap_err();
    assert!(error.to_string().contains("99"), "{error}");
}

#[test]
fn a_file_half_written_by_a_crash_does_not_count() {
    let dir = tempfile::tempdir().unwrap();
    let r = [range("10.1.2.0/24")];
    let ledger = Ledger::open(dir.path()).unwrap();
    let a = reserve(&ledger, "a", &r).unwrap();
    let partial = ledger.path().with_extension("json.new");
    drop(ledger);
    std::fs::write(partial, "{ half").unwrap();
    let ledger = Ledger::open(dir.path()).unwrap();
    assert_eq!(reserve(&ledger, "a", &r).unwrap(), a);
    ledger.free("a").unwrap();
}

#[test]
fn what_cannot_be_written_is_not_promised() {
    let dir = tempfile::tempdir().unwrap();
    let r = [range("10.1.2.0/24")];
    let ledger = Ledger::open(dir.path()).unwrap();
    let a = reserve(&ledger, "a", &r).unwrap();
    // A folder in the place of the new file: also root cannot write there.
    let blocker = ledger.path().with_extension("json.new");
    std::fs::create_dir(&blocker).unwrap();
    assert!(reserve(&ledger, "b", &r).is_err());
    assert!(ledger.get("b").is_none());
    assert!(ledger.free("a").is_err());
    assert!(ledger.get("a").is_some());
    std::fs::remove_dir(&blocker).unwrap();
    assert_ne!(reserve(&ledger, "b", &r).unwrap(), a);
}

#[test]
fn one_program_at_a_time_has_the_folder() {
    let dir = tempfile::tempdir().unwrap();
    let ledger = Ledger::open(dir.path()).unwrap();
    let error = Ledger::open(dir.path()).unwrap_err();
    assert!(error.to_string().contains("in use"), "{error}");
    drop(ledger);
    Ledger::open(dir.path()).unwrap();
}

#[derive(Debug, Clone)]
enum Step {
    Reserve(u8),
    Free(u8),
    Restart,
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        5 => (0u8..24).prop_map(Step::Reserve),
        4 => (0u8..24).prop_map(Step::Free),
        1 => Just(Step::Restart),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 64, ..ProptestConfig::default() })]

    /// The model is a map from id to addresses. The keeper never gives one
    /// address to two pods, never changes the address of a pod, refuses only
    /// when every address is taken, and forgets nothing over a restart.
    #[test]
    fn the_keeper_does_what_the_model_does(steps in prop::collection::vec(step(), 1..80)) {
        let dir = tempfile::tempdir().unwrap();
        let ranges = [range("10.1.2.0/28"), range("fd00:1::/64")];
        const FOR_PODS: usize = 13;
        let mut model: BTreeMap<String, Vec<IpAddr>> = BTreeMap::new();
        let mut ledger = Some(Ledger::open(dir.path()).unwrap());
        for step in steps {
            match step {
                Step::Reserve(n) => {
                    let id = format!("p{n}");
                    let got = reserve(ledger.as_ref().unwrap(), &id, &ranges);
                    match model.get(&id) {
                        Some(had) => prop_assert_eq!(&got.unwrap(), had),
                        None if model.len() == FOR_PODS => {
                            let full = matches!(got, Err(NetworkError::RangeUsedUp { .. }));
                            prop_assert!(full);
                        }
                        None => {
                            let got = got.unwrap();
                            for (address, range) in got.iter().zip(&ranges) {
                                prop_assert!(range.net().contains(address));
                                prop_assert_ne!(*address, range.gateway());
                                prop_assert_ne!(*address, range.net().network());
                                if address.is_ipv4() {
                                    prop_assert_ne!(*address, range.net().broadcast());
                                }
                            }
                            model.insert(id, got);
                        }
                    }
                }
                Step::Free(n) => {
                    let id = format!("p{n}");
                    let had = ledger.as_ref().unwrap().free(&id).unwrap();
                    prop_assert_eq!(had, model.remove(&id).is_some());
                }
                Step::Restart => {
                    drop(ledger.take());
                    ledger = Some(Ledger::open(dir.path()).unwrap());
                }
            }
            let kept: BTreeMap<String, Vec<IpAddr>> = ledger
                .as_ref()
                .unwrap()
                .entries()
                .into_iter()
                .map(|e| {
                    let addresses = e.attachment.addresses.iter().map(|a| a.addr()).collect();
                    (e.attachment.pod.container_id, addresses)
                })
                .collect();
            prop_assert_eq!(&kept, &model);
            let distinct: BTreeSet<&IpAddr> = model.values().flatten().collect();
            prop_assert_eq!(distinct.len(), model.len() * 2);
        }
    }
}

#[test]
fn only_plain_names_and_usable_ports_are_taken() {
    assert!(pod("a").check().is_ok());
    for id in ["", "-a", "a b", "a\nlink del eth0", "a/b", "ä"] {
        assert!(pod(id).check().is_err(), "{id:?}");
    }
    let with = |ports: Vec<PortMapping>| {
        let mut pod = pod("a");
        pod.ports = ports;
        pod.check()
    };
    let tcp = port(80, PortProtocol::Tcp);
    assert!(with(vec![tcp.clone(), port(80, PortProtocol::Udp)]).is_ok());
    assert!(with(vec![tcp.clone(), tcp.clone()]).is_err());
    assert!(with(vec![port(0, PortProtocol::Tcp)]).is_err());
    let mut loopback = tcp;
    loopback.host_ip = Some(ip("127.0.0.1"));
    let error = with(vec![loopback]).unwrap_err();
    assert!(error.to_string().contains("loopback"), "{error}");
}

/// Whoever only looks does not wait for the disk.
#[test]
fn looking_does_not_wait_for_a_write() {
    let dir = tempfile::tempdir().unwrap();
    let r = [range("10.1.2.0/24")];
    let ledger = Ledger::open(dir.path()).unwrap();
    reserve(&ledger, "a", &r).unwrap();
    // To open a pipe for writing takes until somebody reads from it.
    let pipe = ledger.path().with_extension("json.new");
    let made = std::process::Command::new("mkfifo").arg(&pipe).status();
    assert!(made.unwrap().success());
    std::thread::scope(|scope| {
        let write = scope.spawn(|| reserve(&ledger, "b", &r));
        std::thread::sleep(std::time::Duration::from_millis(100));
        let (send, receive) = std::sync::mpsc::channel();
        let ledger = &ledger;
        scope.spawn(move || send.send(ledger.entries().len()));
        let seen = receive.recv_timeout(std::time::Duration::from_secs(2));
        std::fs::read(&pipe).unwrap();
        // A pipe cannot be brought to the disk.
        assert!(write.join().unwrap().is_err());
        assert_eq!(seen.unwrap(), 1);
    });
}
