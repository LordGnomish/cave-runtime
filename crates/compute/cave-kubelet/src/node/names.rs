// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The names a pod has and those it knows: its host name, `/etc/hosts` and
//! `/etc/resolv.conf` (`pkg/kubelet/kubelet_pods.go`,
//! `pkg/kubelet/network/dns/dns.go`).

use cave_cri::models::DnsConfig;
use k8s_openapi::api::core::v1::{Pod, PodSpec};
use std::net::IpAddr;

/// The longest host name Kubernetes gives.
const LONGEST: usize = 63;
/// The limits of `resolv.conf`.
const MAX_SERVERS: usize = 3;
const MAX_SEARCHES: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Names {
    /// What the kernel says the host is called.
    pub host: String,
    /// The name with its domain, for a pod with a `subdomain`.
    pub full: Option<String>,
}

pub fn of_pod(pod: &Pod, cluster_domain: &str) -> Names {
    let spec = pod.spec.as_ref();
    let text = |value: Option<&String>| value.filter(|text| !text.is_empty()).cloned();
    if let Some(name) = text(spec.and_then(|s| s.hostname_override.as_ref())) {
        return Names {
            host: name,
            full: None,
        };
    }
    let mut host = text(spec.and_then(|s| s.hostname.as_ref()))
        .or_else(|| pod.metadata.name.clone())
        .unwrap_or_default();
    if host.len() > LONGEST {
        host.truncate(LONGEST);
        host = host.trim_end_matches(['-', '.']).into();
    }
    let namespace = pod.metadata.namespace.as_deref().unwrap_or("default");
    let full = text(spec.and_then(|s| s.subdomain.as_ref()))
        .map(|subdomain| format!("{host}.{subdomain}.{namespace}.svc.{cluster_domain}"));
    match (&full, spec.and_then(|s| s.set_hostname_as_fqdn)) {
        (Some(name), Some(true)) => Names {
            host: name.clone(),
            full: full.clone(),
        },
        _ => Names { host, full },
    }
}

/// The content of `/etc/hosts`. `of_host` is the file of the computer, for a
/// pod that uses its network.
pub fn hosts_file(pod: &Pod, names: &Names, ips: &[IpAddr], of_host: Option<&str>) -> String {
    let mut file = String::from("# Kubernetes-managed hosts file");
    match of_host {
        Some(of_host) => {
            file.push_str(" (host network).\n");
            file.push_str(of_host);
            if !of_host.ends_with('\n') {
                file.push('\n');
            }
        }
        None => {
            file.push_str(
                ".\n127.0.0.1\tlocalhost\n\
                 ::1\tlocalhost ip6-localhost ip6-loopback\n\
                 fe00::0\tip6-localnet\n\
                 fe00::0\tip6-mcastprefix\n\
                 fe00::1\tip6-allnodes\n\
                 fe00::2\tip6-allrouters\n",
            );
            let own = match &names.full {
                Some(full) if *full != names.host => format!("{full}\t{}", names.host),
                _ => names.host.clone(),
            };
            for ip in ips {
                file.push_str(&format!("{ip}\t{own}\n"));
            }
        }
    }
    let aliases = pod.spec.iter().flat_map(|spec| &spec.host_aliases);
    let aliases: Vec<_> = aliases.flatten().collect();
    if !aliases.is_empty() {
        file.push_str("\n# Entries added by HostAliases.\n");
        for alias in aliases {
            let names = alias.hostnames.clone().unwrap_or_default().join("\t");
            file.push_str(&format!("{}\t{names}\n", alias.ip));
        }
    }
    file
}

/// What is in a `resolv.conf`.
pub fn read_resolv_conf(text: &str) -> DnsConfig {
    let mut found = DnsConfig::default();
    for line in text.lines() {
        let mut words = line.split_whitespace();
        let first = words.next();
        let rest = words.map(str::to_string);
        match first {
            Some("nameserver") => found.servers.extend(rest.take(1)),
            // The last line counts.
            Some("search" | "domain") => found.searches = rest.collect(),
            Some("options") => found.options = rest.collect(),
            _ => {}
        }
    }
    found
}

/// The name servers of a pod. `of_node` is the `resolv.conf` of this node.
pub fn dns(
    pod: &Pod,
    cluster_servers: &[String],
    cluster_domain: &str,
    of_node: &str,
) -> Result<DnsConfig, String> {
    let nothing = PodSpec::default();
    let spec = pod.spec.as_ref().unwrap_or(&nothing);
    let of_node = read_resolv_conf(of_node);
    let host_network = spec.host_network == Some(true);
    let of_cluster = || {
        let namespace = pod.metadata.namespace.as_deref().unwrap_or("default");
        let mut searches = vec![
            format!("{namespace}.svc.{cluster_domain}"),
            format!("svc.{cluster_domain}"),
            cluster_domain.to_string(),
        ];
        for domain in &of_node.searches {
            if !searches.contains(domain) {
                searches.push(domain.clone());
            }
        }
        DnsConfig {
            servers: cluster_servers.to_vec(),
            searches,
            options: vec!["ndots:5".into()],
        }
    };
    let has_cluster = !cluster_servers.is_empty();
    let mut made = match spec.dns_policy.as_deref().unwrap_or("ClusterFirst") {
        "None" => DnsConfig::default(),
        "Default" => of_node,
        "ClusterFirst" if has_cluster && !host_network => of_cluster(),
        "ClusterFirstWithHostNet" if has_cluster => of_cluster(),
        // Without a server in the cluster it is that of the node, as
        // upstream, which also says so in an event.
        "ClusterFirst" | "ClusterFirstWithHostNet" => of_node,
        other => return Err(format!("the DNS policy {other:?} is unknown")),
    };
    if let Some(more) = &spec.dns_config {
        for server in more.nameservers.iter().flatten() {
            if !made.servers.contains(server) {
                made.servers.push(server.clone());
            }
        }
        for domain in more.searches.iter().flatten() {
            if !made.searches.contains(domain) {
                made.searches.push(domain.clone());
            }
        }
        for option in more.options.iter().flatten() {
            let name = option.name.clone().unwrap_or_default();
            let same = |there: &String| there.split(':').next() == Some(&name);
            made.options.retain(|there| !same(there));
            made.options.push(match &option.value {
                Some(value) => format!("{name}:{value}"),
                None => name,
            });
        }
    }
    made.servers.truncate(MAX_SERVERS);
    made.searches.truncate(MAX_SEARCHES);
    Ok(made)
}
