// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The environment of a container, and what a pod can learn about itself
//! (`makeEnvironmentVariables` of `pkg/kubelet/kubelet_pods.go`,
//! `pkg/kubelet/envvars`, `pkg/fieldpath`).

use super::cluster::{Cluster, Lookup, Problem};
use super::compute::{self, Amounts};
use super::quantity;
use k8s_openapi::api::core::v1::{Container, Pod, ResourceFieldSelector, Service};
use std::collections::{BTreeMap, HashMap};
use std::net::IpAddr;

/// What is known about the place a pod runs at.
#[derive(Debug, Clone, Default)]
pub struct Surroundings {
    pub pod_ips: Vec<IpAddr>,
    pub host_ips: Vec<IpAddr>,
    /// What pods may use of this node, which is the limit where a container
    /// has none.
    pub allocatable: Amounts,
}

/// Replace `$(NAME)` by what `lookup` says. What it does not know stays as
/// it is written, and `$$` is a dollar sign
/// (`third_party/forked/golang/expansion`).
pub fn expand(text: &str, lookup: impl Fn(&str) -> Option<String>) -> String {
    let mut made = String::new();
    let mut rest = text;
    while let Some(at) = rest.find('$') {
        made.push_str(&rest[..at]);
        rest = &rest[at + 1..];
        if let Some(after) = rest.strip_prefix('$') {
            made.push('$');
            rest = after;
        } else if let Some((name, after)) = rest.strip_prefix('(').and_then(|r| r.split_once(')')) {
            match lookup(name) {
                Some(value) => made.push_str(&value),
                None => made.push_str(&format!("$({name})")),
            }
            rest = after;
        } else {
            made.push('$');
        }
    }
    made + rest
}

/// The variables that name the services of the namespace.
fn of_services(services: &[Service]) -> HashMap<String, String> {
    let mut found = HashMap::new();
    let upper = |name: &str| name.to_uppercase().replace('-', "_");
    for service in services {
        let Some(spec) = &service.spec else { continue };
        let ip = spec.cluster_ip.as_deref().unwrap_or_default();
        let ports: Vec<_> = spec.ports.iter().flatten().collect();
        let (false, Some(first)) = (matches!(ip, "" | "None"), ports.first()) else {
            continue;
        };
        let name = upper(service.metadata.name.as_deref().unwrap_or_default());
        let mut set = |key: String, value: String| found.insert(key, value);
        set(format!("{name}_SERVICE_HOST"), ip.into());
        set(format!("{name}_SERVICE_PORT"), first.port.to_string());
        let host = match ip.contains(':') {
            true => format!("[{ip}]"),
            false => ip.to_string(),
        };
        for (n, port) in ports.iter().enumerate() {
            let number = port.port;
            if let Some(port_name) = port.name.as_deref().filter(|name| !name.is_empty()) {
                let key = format!("{name}_SERVICE_PORT_{}", upper(port_name));
                set(key, number.to_string());
            }
            let protocol = port.protocol.as_deref().unwrap_or("TCP");
            let lower = protocol.to_lowercase();
            let url = format!("{lower}://{host}:{number}");
            if n == 0 {
                set(format!("{name}_PORT"), url.clone());
            }
            let start = format!("{name}_PORT_{number}_{}", protocol.to_uppercase());
            set(format!("{start}_PROTO"), lower);
            set(format!("{start}_PORT"), number.to_string());
            set(format!("{start}_ADDR"), ip.into());
            set(start, url);
        }
    }
    found
}

/// A value of the pod itself, by its path.
pub fn field(pod: &Pod, path: &str, around: &Surroundings) -> Result<String, String> {
    let meta = &pod.metadata;
    let spec = pod.spec.as_ref();
    let text = |value: Option<&String>| value.cloned().unwrap_or_default();
    let one = |ips: &[IpAddr]| ips.first().map(ToString::to_string).unwrap_or_default();
    let all = |ips: &[IpAddr]| {
        let ips: Vec<String> = ips.iter().map(ToString::to_string).collect();
        ips.join(",")
    };
    if let Some((map, key)) = path.split_once("['") {
        let map = match map {
            "metadata.labels" => &meta.labels,
            "metadata.annotations" => &meta.annotations,
            _ => return Err(format!("unsupported fieldPath: {path}")),
        };
        let key = key.strip_suffix("']");
        let key = key.ok_or_else(|| format!("unsupported fieldPath: {path}"))?;
        return Ok(text(map.as_ref().and_then(|map| map.get(key))));
    }
    Ok(match path {
        "metadata.name" => text(meta.name.as_ref()),
        "metadata.namespace" => text(meta.namespace.as_ref()),
        "metadata.uid" => text(meta.uid.as_ref()),
        "metadata.labels" => formatted(meta.labels.as_ref()),
        "metadata.annotations" => formatted(meta.annotations.as_ref()),
        "spec.nodeName" => text(spec.and_then(|s| s.node_name.as_ref())),
        "spec.serviceAccountName" => text(spec.and_then(|s| s.service_account_name.as_ref())),
        "status.podIP" => one(&around.pod_ips),
        "status.podIPs" => all(&around.pod_ips),
        "status.hostIP" => one(&around.host_ips),
        "status.hostIPs" => all(&around.host_ips),
        _ => return Err(format!("unsupported fieldPath: {path}")),
    })
}

/// `key="value"`, one per line and sorted; values as Go writes them.
fn formatted(map: Option<&BTreeMap<String, String>>) -> String {
    let lines = map.into_iter().flatten().map(|(key, value)| {
        let mut quoted = String::new();
        for c in value.chars() {
            match c {
                '"' => quoted.push_str("\\\""),
                '\\' => quoted.push_str("\\\\"),
                '\n' => quoted.push_str("\\n"),
                '\r' => quoted.push_str("\\r"),
                '\t' => quoted.push_str("\\t"),
                c if c.is_control() => quoted.push_str(&format!("\\u{:04x}", c as u32)),
                c => quoted.push(c),
            }
        }
        format!("{key}=\"{quoted}\"")
    });
    lines.collect::<Vec<_>>().join("\n")
}

/// A request or limit of a container of the pod, in units of the divisor and
/// rounded up.
pub fn resource(
    pod: &Pod,
    own: Option<&Container>,
    wanted: &ResourceFieldSelector,
    around: &Surroundings,
) -> Result<String, String> {
    let spec = pod.spec.as_ref();
    let named = wanted
        .container_name
        .as_ref()
        .filter(|name| !name.is_empty());
    let container = match named {
        Some(name) => {
            let init = spec
                .into_iter()
                .flat_map(|s| s.init_containers.iter().flatten());
            let mut all = init.chain(spec.into_iter().flat_map(|s| &s.containers));
            all.find(|c| c.name == *name)
        }
        None => own,
    };
    let container = container.ok_or("container not found")?;
    let unsupported = || format!("unsupported container resource : {}", wanted.resource);
    let (kind, name) = wanted.resource.split_once('.').ok_or_else(unsupported)?;
    let resources = container.resources.as_ref();
    let amount = match kind {
        "limits" => {
            let limit = compute::limits_of(resources).get(name).copied();
            limit
                .filter(|limit| *limit > 0)
                .or(around.allocatable.get(name).copied())
        }
        "requests" => compute::requests_of(resources).get(name).copied(),
        _ => return Err(unsupported()),
    };
    // Processors are counted in thousandths already.
    let factor = if name == "cpu" { 1 } else { 1000 };
    let amount = i128::from(amount.unwrap_or(0)) * factor;
    let divisor = wanted.divisor.as_ref().map_or("1", |divisor| &divisor.0);
    let divisor = quantity::milli(divisor).filter(|d| *d > 0).unwrap_or(1000);
    Ok((amount / divisor + i128::from(amount % divisor != 0)).to_string())
}

fn is_name(name: &str) -> bool {
    !name.is_empty() && !name.contains(['=', '\0'])
}

/// The environment of `container`. The error is what
/// `CreateContainerConfigError` has as its message.
pub async fn of_container(
    pod: &Pod,
    container: &Container,
    around: &Surroundings,
    cluster: &dyn Cluster,
) -> Result<HashMap<String, String>, Problem> {
    let namespace = pod.metadata.namespace.as_deref().unwrap_or("default");
    let links = pod.spec.as_ref().and_then(|spec| spec.enable_service_links);
    let mut services = cluster.services("default").await?;
    services.retain(|s| s.metadata.name.as_deref() == Some("kubernetes"));
    if links != Some(false) {
        services.extend(cluster.services(namespace).await?);
    }
    let of_services = of_services(&services);

    let mut made: HashMap<String, String> = HashMap::new();
    for source in container.env_from.iter().flatten() {
        let prefix = source.prefix.as_deref().unwrap_or("");
        let mut found: Vec<(String, String)> = Vec::new();
        if let Some(from) = &source.config_map_ref {
            match cluster.config_map(namespace, &from.name).await? {
                Lookup::Found(map) => found.extend(map.data.unwrap_or_default()),
                Lookup::Missing(_) if from.optional == Some(true) => {}
                Lookup::Missing(why) => return Err(Problem::Refused(why)),
            }
        }
        if let Some(from) = &source.secret_ref {
            match cluster.secret(namespace, &from.name).await? {
                Lookup::Found(secret) => {
                    let text = |value: Vec<u8>| String::from_utf8_lossy(&value).into_owned();
                    let data = secret.data.unwrap_or_default().into_iter();
                    found.extend(data.map(|(key, value)| (key, text(value.0))));
                }
                Lookup::Missing(_) if from.optional == Some(true) => {}
                Lookup::Missing(why) => return Err(Problem::Refused(why)),
            }
        }
        let named = found
            .into_iter()
            .map(|(key, value)| (format!("{prefix}{key}"), value));
        made.extend(named.filter(|(name, _)| is_name(name)));
    }
    for entry in container.env.iter().flatten() {
        let Some(from) = &entry.value_from else {
            let value = expand(entry.value.as_deref().unwrap_or(""), |name| {
                made.get(name).or_else(|| of_services.get(name)).cloned()
            });
            made.insert(entry.name.clone(), value);
            continue;
        };
        let value = if let Some(from) = &from.field_ref {
            Some(field(pod, &from.field_path, around).map_err(Problem::Refused)?)
        } else if let Some(from) = &from.resource_field_ref {
            Some(resource(pod, Some(container), from, around).map_err(Problem::Refused)?)
        } else if let Some(from) = &from.config_map_key_ref {
            let optional = from.optional == Some(true);
            match cluster.config_map(namespace, &from.name).await? {
                Lookup::Found(map) => {
                    let value = map.data.and_then(|mut data| data.remove(&from.key));
                    if value.is_none() && !optional {
                        return Err(Problem::Refused(missing_key(
                            "ConfigMap",
                            namespace,
                            &from.name,
                            &from.key,
                        )));
                    }
                    value
                }
                Lookup::Missing(_) if optional => None,
                Lookup::Missing(why) => return Err(Problem::Refused(why)),
            }
        } else if let Some(from) = &from.secret_key_ref {
            let optional = from.optional == Some(true);
            match cluster.secret(namespace, &from.name).await? {
                Lookup::Found(secret) => {
                    let value = secret.data.and_then(|mut data| data.remove(&from.key));
                    if value.is_none() && !optional {
                        return Err(Problem::Refused(missing_key(
                            "Secret", namespace, &from.name, &from.key,
                        )));
                    }
                    value.map(|value| String::from_utf8_lossy(&value.0).into_owned())
                }
                Lookup::Missing(_) if optional => None,
                Lookup::Missing(why) => return Err(Problem::Refused(why)),
            }
        } else {
            let why = format!("the source of the variable {} is not supported", entry.name);
            return Err(Problem::Refused(why));
        };
        if let Some(value) = value {
            made.insert(entry.name.clone(), value);
        }
    }
    // What the pod says itself counts more than a service.
    for (name, value) in of_services {
        made.entry(name).or_insert(value);
    }
    Ok(made)
}

fn missing_key(what: &str, namespace: &str, name: &str, key: &str) -> String {
    format!("couldn't find key {key} in {what} {namespace}/{name}")
}
