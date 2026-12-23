// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The addresses and ports that services get (`pkg/registry/core/service/
//! storage/alloc.go` of kubernetes/kubernetes v1.34.0, Apache-2.0).

use super::json::{at, default, fields, fields_at, items, set, text};
use super::validate::Errors;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::net::Ipv4Addr;
use std::sync::Arc;
use uuid::Uuid;

/// The addresses for services: 10.96.0.0/16, what `kubeadm` takes too.
const FIRST_ADDRESS: Ipv4Addr = Ipv4Addr::new(10, 96, 0, 0);
const ADDRESSES: u32 = 1 << 16;
/// The ports that a service can have on every node.
const NODE_PORTS: std::ops::RangeInclusive<i64> = 30_000..=32_767;

fn random() -> u32 {
    Uuid::new_v4().as_fields().0
}

fn is_external_name(service: &Value) -> bool {
    text(service, &["spec", "type"]) == "ExternalName"
}

fn wants_node_ports(service: &Value) -> bool {
    match text(service, &["spec", "type"]) {
        "NodePort" => true,
        "LoadBalancer" => {
            at(service, &["spec", "allocateLoadBalancerNodePorts"]) != Some(&Value::Bool(false))
        }
        _ => false,
    }
}

/// Takes over from the stored service what an update leaves out: "patches"
/// in the words of Kubernetes, so that a client can send what it once wrote.
pub fn keep(old: &Value, new: &mut Value) {
    if is_external_name(new) {
        for field in ["clusterIP", "clusterIPs", "ipFamilies", "ipFamilyPolicy"] {
            set(new, &["spec", field], None);
        }
        return;
    }
    if is_external_name(old) {
        return;
    }
    for field in ["clusterIP", "clusterIPs", "ipFamilies", "ipFamilyPolicy"] {
        if at(new, &["spec", field]).is_none() {
            set(new, &["spec", field], at(old, &["spec", field]).cloned());
        }
    }
    if wants_node_ports(old) && wants_node_ports(new) {
        let old_ports = items(old, &["spec", "ports"]).to_vec();
        if let Some(Value::Array(ports)) = new.pointer_mut("/spec/ports") {
            for port in ports {
                let same = |field: &str, other: &Value| other.get(field) == port.get(field);
                let before = old_ports
                    .iter()
                    .find(|old| same("port", old) && same("protocol", old));
                if let Some(number) = before.and_then(|old| old.get("nodePort")).cloned() {
                    default(fields(port), "nodePort", number);
                }
            }
        }
    }
}

/// Gives a service the address and the ports it needs. `services` are the ones
/// that are there; `own` says which of them it is, if it is one.
pub fn allocate(service: &mut Value, services: &[Arc<Value>], own: &str) -> Result<(), Errors> {
    let others = || {
        services
            .iter()
            .filter(|other| own.is_empty() || text(other, &["metadata", "uid"]) != own)
    };
    let mut errors = Errors::default();
    if !is_external_name(service) {
        let used: BTreeSet<&str> = others()
            .map(|other| text(other, &["spec", "clusterIP"]))
            .collect();
        let asked = text(service, &["spec", "clusterIP"]).to_string();
        let first = u32::from(FIRST_ADDRESS);
        let address = if asked == "None" {
            asked
        } else if asked.is_empty() {
            // Neither the address of the network nor the one for all, and not
            // the first one, which the API server itself has.
            let start = random();
            let free = (0..ADDRESSES)
                .map(|i| start.wrapping_add(i) % ADDRESSES)
                .filter(|host| (2..ADDRESSES - 1).contains(host))
                .map(|host| Ipv4Addr::from(first + host).to_string())
                .find(|address| !used.contains(address.as_str()));
            match free {
                Some(address) => address,
                None => {
                    errors.invalid(
                        "spec.clusterIPs",
                        &Value::Null,
                        "failed to allocate an IP: range is full",
                    );
                    return Err(errors);
                }
            }
        } else {
            let value = json!([asked]);
            let in_range = asked
                .parse::<Ipv4Addr>()
                .is_ok_and(|address| (first..first + ADDRESSES).contains(&u32::from(address)));
            if asked.parse::<std::net::IpAddr>().is_err() {
                let why = "must be a valid IP address, (e.g. 10.9.8.7 or 2001:db8::ffff)";
                errors.invalid("spec.clusterIPs[0]", &asked.as_str().into(), why);
            } else if !in_range {
                let why = format!(
                    "failed to allocate IP {asked}: the provided network does not match the \
                     current range"
                );
                errors.invalid("spec.clusterIPs", &value, &why);
            } else if used.contains(asked.as_str()) {
                let why =
                    format!("failed to allocate IP {asked}: provided IP is already allocated");
                errors.invalid("spec.clusterIPs", &value, &why);
            }
            asked
        };
        let spec = fields_at(service, &["spec"]);
        spec.insert("clusterIP".into(), address.as_str().into());
        spec.insert("clusterIPs".into(), json!([address]));
        default(spec, "ipFamilies", json!(["IPv4"]));
        default(spec, "ipFamilyPolicy", "SingleStack");
    }

    let wanted = wants_node_ports(service);
    let mut used: BTreeSet<i64> = others()
        .flat_map(|other| items(other, &["spec", "ports"]))
        .filter_map(|port| port.get("nodePort")?.as_i64())
        .collect();
    if let Some(Value::Array(ports)) = service.pointer_mut("/spec/ports") {
        for (index, port) in ports.iter().enumerate() {
            let Some(number) = port.get("nodePort").and_then(Value::as_i64) else {
                continue;
            };
            let path = format!("spec.ports[{index}].nodePort");
            if !NODE_PORTS.contains(&number) {
                let why = "provided port is not in the valid range. The range of valid ports is \
                     30000-32767";
                errors.invalid(path, &number.into(), why);
            } else if !used.insert(number) {
                errors.invalid(path, &number.into(), "provided port is already allocated");
            }
        }
        for port in ports
            .iter_mut()
            .filter(|port| wanted && port.get("nodePort").is_none())
        {
            let count = NODE_PORTS.end() - NODE_PORTS.start() + 1;
            let start = i64::from(random());
            let free = (0..count)
                .map(|i| NODE_PORTS.start() + (start + i) % count)
                .find(|n| !used.contains(n));
            let Some(number) = free else {
                errors.invalid(
                    "spec.ports",
                    &Value::Null,
                    "failed to allocate a nodePort: range is full",
                );
                break;
            };
            used.insert(number);
            fields(port).insert("nodePort".into(), number.into());
        }
    }
    if errors.0.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn service(spec: Value) -> Value {
        json!({ "metadata": { "uid": "a" }, "spec": spec })
    }

    #[test]
    fn an_address_and_a_port_are_given_once() {
        let mut services = Vec::new();
        for _ in 0..200 {
            let mut one = service(json!({ "type": "NodePort", "ports": [{ "port": 80 }] }));
            allocate(&mut one, &services, "").unwrap();
            services.push(Arc::new(one));
        }
        let distinct = |path: &str| -> usize {
            services
                .iter()
                .map(|s| s.pointer(path).unwrap().to_string())
                .collect::<BTreeSet<_>>()
                .len()
        };
        assert_eq!(distinct("/spec/clusterIP"), 200);
        assert_eq!(distinct("/spec/ports/0/nodePort"), 200);

        let taken = services[0]["spec"]["clusterIP"].clone();
        let mut same = service(json!({ "clusterIP": taken }));
        let errors = allocate(&mut same, &services, "").unwrap_err();
        assert!(
            errors.0[0]
                .message
                .ends_with("provided IP is already allocated"),
            "{errors:?}"
        );
        for (asked, why) in [
            ("192.0.2.1", "does not match the current range"),
            ("a", "valid IP address"),
        ] {
            let errors =
                allocate(&mut service(json!({ "clusterIP": asked })), &[], "").unwrap_err();
            assert!(errors.0[0].message.contains(why), "{errors:?}");
        }
    }

    #[test]
    fn an_update_that_names_no_address_keeps_it() {
        let old = service(
            json!({ "type": "NodePort", "clusterIP": "10.96.0.9", "clusterIPs": ["10.96.0.9"],
            "ports": [{ "port": 80, "protocol": "TCP", "nodePort": 30001 }] }),
        );
        let mut new =
            service(json!({ "type": "NodePort", "ports": [{ "port": 80, "protocol": "TCP" }] }));
        keep(&old, &mut new);
        assert_eq!(new, old);
        let mut external = service(json!({ "type": "ExternalName", "clusterIP": "10.96.0.9" }));
        keep(&old, &mut external);
        assert_eq!(external, service(json!({ "type": "ExternalName" })));
    }
}
