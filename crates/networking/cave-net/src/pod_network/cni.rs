// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The CNI plugins of an operator.
//!
//! Follows containernetworking/cni SPEC.md 1.1.0 (Apache-2.0, tag v1.3.1):
//! network configuration lists, the ADD and DEL commands, capabilities and
//! results. CHECK, STATUS and GC are not called.

use super::error::{NetworkError, Result};
use super::ledger::Entry;
use super::netns::NetNs;
use super::tools::Tools;
use super::types::{is_plain, Attachment, Pod};
use ipnet::IpNet;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::fmt;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The versions of the protocol this module speaks, the latest one last.
const VERSIONS: [&str; 7] = [
    "0.1.0", "0.2.0", "0.3.0", "0.3.1", "0.4.0", "1.0.0", "1.1.0",
];
/// What a configuration without a version means.
const VERSION_WHEN_MISSING: &str = "0.1.0";

/// One network of the operator: its plugins in the order they are called.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Network {
    pub(crate) name: String,
    version: String,
    plugins: Vec<Map<String, Value>>,
}

/// What has to be known to undo an attachment: the plugins get the same
/// configuration they were called with, whatever is in the files by then.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Record {
    pub(crate) network: Network,
    /// The network namespace, as the kernel numbers it.
    pub(crate) namespace: String,
    /// What the last plugin answered; nothing before that.
    pub(crate) result: Option<Value>,
}

/// The network to use and what is wrong with files that come before it.
#[derive(Debug, Default)]
pub(crate) struct Found {
    pub(crate) network: Option<Network>,
    pub(crate) skipped: Vec<NetworkError>,
}

/// Looks for the first usable configuration, by the names of the files. No
/// files at all means that the operator has no plugins; files of which none
/// is usable are an error, not a reason to do something else.
pub(crate) fn find_network(dir: &Path) -> Result<Found> {
    let mut found = Found::default();
    for path in files(dir, &["conf", "conflist", "json"])? {
        match read_network(&path) {
            Ok(network) => {
                found.network = Some(network);
                return Ok(found);
            }
            Err(error) => found.skipped.push(error),
        }
    }
    if found.skipped.is_empty() {
        Ok(found)
    } else {
        Err(found.skipped.swap_remove(0))
    }
}

fn files(dir: &Path, extensions: &[&str]) -> Result<Vec<PathBuf>> {
    let trouble = |e: std::io::Error| NetworkError::CniConfig {
        path: dir.into(),
        reason: e.to_string(),
    };
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(trouble(e)),
    };
    let mut paths = Vec::new();
    for entry in entries {
        let path = entry.map_err(trouble)?.path();
        let extension = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        if extensions.contains(&extension) && path.is_file() {
            paths.push(path);
        }
    }
    paths.sort();
    Ok(paths)
}

fn read_network(path: &Path) -> Result<Network> {
    let bad = |reason: String| NetworkError::CniConfig {
        path: path.into(),
        reason,
    };
    let config = read_object(path)?;
    let text = |key: &str| config.get(key).and_then(Value::as_str);
    let name = text("name").unwrap_or("").to_string();
    if !name.starts_with(|c: char| c.is_ascii_alphanumeric()) || !is_plain(&name, 253) {
        return Err(bad(format!("{name:?} is not a name for a network")));
    }
    let version = choose_version(&config).map_err(bad)?;

    let mut plugins = Vec::new();
    // A file with a type of its own is one plugin, without a list.
    if config.contains_key("type") && !config.contains_key("plugins") {
        plugins.push(config.clone());
    } else {
        for plugin in config
            .get("plugins")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let Value::Object(plugin) = plugin else {
                return Err(bad("a plugin is not an object".into()));
            };
            plugins.push(plugin.clone());
        }
        let only_inlined = config.get("loadOnlyInlinedPlugins") == Some(&Value::Bool(true));
        if let (false, Some(dir)) = (only_inlined, path.parent()) {
            for file in files(&dir.join(&name), &["conf"])? {
                plugins.push(read_object(&file)?);
            }
        }
    }
    if plugins.is_empty() {
        return Err(bad("it has no plugins".into()));
    }
    for plugin in &plugins {
        let kind = kind(plugin);
        if !is_plain(kind, 253) || kind.starts_with('.') {
            return Err(bad(format!("{kind:?} is not the name of a plugin")));
        }
    }
    Ok(Network {
        name,
        version,
        plugins,
    })
}

fn read_object(path: &Path) -> Result<Map<String, Value>> {
    let bad = |reason: String| NetworkError::CniConfig {
        path: path.into(),
        reason,
    };
    let text = std::fs::read_to_string(path).map_err(|e| bad(e.to_string()))?;
    serde_json::from_str(&text).map_err(|e| bad(e.to_string()))
}

/// The latest version that the configuration names and this module speaks.
fn choose_version(config: &Map<String, Value>) -> std::result::Result<String, String> {
    let mut offered: Vec<&str> = Vec::new();
    offered.extend(config.get("cniVersion").and_then(Value::as_str));
    if let Some(more) = config.get("cniVersions").and_then(Value::as_array) {
        offered.extend(more.iter().filter_map(Value::as_str));
    }
    if offered.is_empty() {
        offered.push(VERSION_WHEN_MISSING);
    }
    let spoken = VERSIONS.iter().rev().find(|v| offered.contains(v));
    spoken.map(|v| v.to_string()).ok_or_else(|| {
        format!(
            "it is for version {} of CNI, and this program speaks {} to {}",
            offered.join(", "),
            VERSIONS[0],
            VERSIONS[VERSIONS.len() - 1]
        )
    })
}

fn kind(plugin: &Map<String, Value>) -> &str {
    plugin.get("type").and_then(Value::as_str).unwrap_or("")
}

/// How the plugins are called.
#[derive(Debug)]
pub(crate) struct Runner {
    pub(crate) bin_dirs: Vec<PathBuf>,
    /// Handed to plugins that ask for it, as `ipRanges`.
    pub(crate) pod_cidrs: Vec<IpNet>,
}

/// The name and the plugins, without their settings.
impl fmt::Debug for Network {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kinds: Vec<&str> = self.plugins.iter().map(kind).collect();
        f.debug_struct("Network")
            .field("name", &self.name)
            .field("plugins", &kinds)
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for Record {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Record")
            .field("network", &self.network)
            .field("namespace", &self.namespace)
            .finish_non_exhaustive()
    }
}

impl Network {
    /// Whether a plugin takes the ports of the node that a pod asks for.
    pub(crate) fn maps_ports(&self) -> bool {
        self.has_capability("portMappings")
    }

    fn has_capability(&self, name: &str) -> bool {
        let mut plugins = self.plugins.iter();
        plugins.any(|p| p.get("capabilities").is_some_and(|c| c[name] == true))
    }

    /// Whether a plugin gets the pod range of the node to give out.
    pub(crate) fn uses_pod_range(&self) -> bool {
        self.has_capability("ipRanges")
    }
}

impl Runner {
    /// Whether every plugin of a network is installed.
    pub(crate) fn check(&self, network: &Network) -> Result<()> {
        for plugin in &network.plugins {
            self.program(kind(plugin))?;
        }
        Ok(())
    }

    /// Calls the plugins one after the other; each gets what the one before
    /// answered. The answer of the last one counts.
    pub(crate) fn add(&self, tools: &Tools, entry: &Entry, network: &Network) -> Result<Value> {
        let mut previous = None;
        let netns = entry.attachment.netns.to_string_lossy();
        for plugin in &network.plugins {
            let request = self.request(network, plugin, &entry.attachment.pod, previous.as_ref());
            let answer = self.call(tools, "ADD", plugin, &request, &entry.attachment, &netns)?;
            let answer = serde_json::from_str(&answer).map_err(|e| NetworkError::CniPlugin {
                plugin: kind(plugin).into(),
                command: "ADD",
                message: format!("the answer is not JSON: {e}"),
            })?;
            previous = Some(answer);
        }
        previous.ok_or_else(|| NetworkError::Internal("a network without plugins".into()))
    }

    /// Calls the plugins in the opposite order. A namespace that is gone, or
    /// a path where there is another one by now, is not handed to them.
    pub(crate) fn delete(&self, tools: &Tools, entry: &Entry, record: &Record) -> Result<()> {
        let attachment = &entry.attachment;
        let still_there = NetNs::open(&attachment.netns)
            .is_ok_and(|ns| ns.identity().is_ok_and(|id| id == record.namespace));
        let netns = if still_there {
            attachment.netns.to_string_lossy()
        } else {
            "".into()
        };
        let network = &record.network;
        for plugin in network.plugins.iter().rev() {
            let request = self.request(network, plugin, &attachment.pod, record.result.as_ref());
            self.call(tools, "DEL", plugin, &request, attachment, &netns)?;
        }
        Ok(())
    }

    fn request(
        &self,
        network: &Network,
        plugin: &Map<String, Value>,
        pod: &Pod,
        previous: Option<&Value>,
    ) -> Value {
        let mut request = plugin.clone();
        request.insert("cniVersion".into(), network.version.clone().into());
        request.insert("name".into(), network.name.clone().into());
        if let Some(previous) = previous {
            request.insert("prevResult".into(), previous.clone());
        }
        let capabilities = request.remove("capabilities").unwrap_or_default();
        let mut runtime = Map::new();
        for (name, value) in [
            ("portMappings", port_mappings(pod)),
            ("ipRanges", self.ip_ranges()),
        ] {
            if let (Some(value), Some(true)) = (value, capabilities[name].as_bool()) {
                runtime.insert(name.into(), value);
            }
        }
        if !runtime.is_empty() {
            request.insert("runtimeConfig".into(), runtime.into());
        }
        request.into()
    }

    /// One set of ranges for each family, each of one range.
    fn ip_ranges(&self) -> Option<Value> {
        let sets: Vec<Value> = self
            .pod_cidrs
            .iter()
            .map(|net| json!([{ "subnet": net.trunc().to_string() }]))
            .collect();
        (!sets.is_empty()).then(|| sets.into())
    }

    fn call(
        &self,
        tools: &Tools,
        command: &'static str,
        plugin: &Map<String, Value>,
        request: &Value,
        attachment: &Attachment,
        netns: &str,
    ) -> Result<String> {
        let name = kind(plugin);
        let program = self.program(name)?;
        let pod = &attachment.pod;
        let id = &pod.container_id;
        let mut call = Command::new(program);
        call.env("CNI_COMMAND", command)
            .env("CNI_CONTAINERID", id)
            .env("CNI_NETNS", netns)
            .env("CNI_IFNAME", &attachment.interface)
            .env("CNI_PATH", self.path())
            .env(
                "CNI_ARGS",
                format!(
                    "IgnoreUnknown=1;K8S_POD_NAMESPACE={};K8S_POD_NAME={};K8S_POD_INFRA_CONTAINER_ID={id};K8S_POD_UID={}",
                    pod.namespace, pod.name, pod.uid
                ),
            );
        let what = format!("the CNI plugin {name} ({command})");
        let output = tools.run_with_input(call, &what, &request.to_string())?;
        let answer = String::from_utf8_lossy(&output.stdout).into_owned();
        if output.status.success() {
            return Ok(answer);
        }
        Err(NetworkError::CniPlugin {
            plugin: name.into(),
            command,
            message: reason(&answer, &String::from_utf8_lossy(&output.stderr))
                .unwrap_or_else(|| output.status.to_string()),
        })
    }

    fn program(&self, name: &str) -> Result<PathBuf> {
        self.bin_dirs
            .iter()
            .map(|dir| dir.join(name))
            .find(|path| path.is_file())
            .ok_or_else(|| NetworkError::CniPluginMissing {
                plugin: name.into(),
                looked_in: self.path(),
            })
    }

    fn path(&self) -> String {
        let dirs: Vec<_> = self.bin_dirs.iter().map(|d| d.to_string_lossy()).collect();
        dirs.join(":")
    }
}

fn port_mappings(pod: &Pod) -> Option<Value> {
    let ports: Vec<Value> = pod
        .ports
        .iter()
        .map(|port| {
            let mut value = json!({
                "hostPort": port.host_port,
                "containerPort": port.container_port,
                "protocol": port.protocol.to_string(),
            });
            if let Some(ip) = port.only_on() {
                value["hostIP"] = ip.to_string().into();
            }
            value
        })
        .collect();
    (!ports.is_empty()).then(|| ports.into())
}

/// What a plugin says went wrong: an object on its standard output, or
/// anything on its standard error.
fn reason(answer: &str, errors: &str) -> Option<String> {
    let error: Value = serde_json::from_str(answer).unwrap_or_default();
    if let Some(message) = error["msg"].as_str() {
        let mut text = message.to_string();
        if let Some(details) = error["details"].as_str().filter(|d| !d.is_empty()) {
            text.push_str(&format!(" ({details})"));
        }
        if let Some(code) = error["code"].as_u64() {
            text.push_str(&format!(", code {code}"));
        }
        return Some(text);
    }
    let errors = errors.trim();
    (!errors.is_empty()).then(|| errors.replace('\n', "; "))
}

/// The addresses of the pod and its gateways in an answer to ADD.
pub(crate) fn addresses(result: &Value, interface: &str) -> (Vec<IpNet>, Vec<IpAddr>) {
    let mut found: Vec<(&Value, &Value)> = Vec::new();
    // Up to version 0.2.0 there is one address of each family.
    for old in [&result["ip4"], &result["ip6"]] {
        found.push((&old["ip"], &old["gateway"]));
    }
    for ip in result["ips"].as_array().into_iter().flatten() {
        // An address may say which interface it is on, and the list has
        // interfaces of the node as well.
        let on = ip["interface"]
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .map(|n| &result["interfaces"][n]);
        let in_pod = on.is_none_or(|i| {
            i["name"] == interface && i["sandbox"].as_str().is_some_and(|s| !s.is_empty())
        });
        if in_pod {
            found.push((&ip["address"], &ip["gateway"]));
        }
    }
    let text = |value: &Value| value.as_str().map(String::from);
    (
        found
            .iter()
            .filter_map(|(address, _)| text(address)?.parse().ok())
            .collect(),
        found
            .iter()
            .filter_map(|(_, gateway)| text(gateway)?.parse().ok())
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(result: Value) -> (Vec<String>, Vec<String>) {
        let (addresses, gateways) = addresses(&result, "eth0");
        (
            addresses.iter().map(|a| a.to_string()).collect(),
            gateways.iter().map(|g| g.to_string()).collect(),
        )
    }

    #[test]
    fn addresses_are_read_from_answers_of_every_version() {
        let (addresses, gateways) = found(json!({
            "cniVersion": "0.2.0",
            "ip4": {"ip": "10.1.0.5/16", "gateway": "10.1.0.1"},
            "ip6": {"ip": "2001:db8::5/64"},
        }));
        assert_eq!(addresses, ["10.1.0.5/16", "2001:db8::5/64"]);
        assert_eq!(gateways, ["10.1.0.1"]);

        // Without a number the address is that of the pod.
        let (addresses, _) = found(json!({"ips": [{"address": "10.1.0.5/16"}]}));
        assert_eq!(addresses, ["10.1.0.5/16"]);

        let (addresses, _) = found(json!({
            "interfaces": [{"name": "eth0"}, {"name": "eth0", "sandbox": "/run/netns/a"}],
            "ips": [
                {"interface": 0, "address": "10.1.0.1/16"},
                {"interface": 1, "address": "10.1.0.5/16"},
                {"interface": 7, "address": "10.1.0.9/16"},
            ],
        }));
        assert_eq!(addresses, ["10.1.0.5/16"]);
        assert!(found(json!({})).0.is_empty());
    }

    #[test]
    fn the_latest_version_both_sides_know_is_used() {
        let choose = |config: Value| choose_version(config.as_object().unwrap());
        assert_eq!(choose(json!({})).unwrap(), "0.1.0");
        assert_eq!(choose(json!({"cniVersion": "0.3.1"})).unwrap(), "0.3.1");
        let several = json!({"cniVersion": "0.4.0", "cniVersions": ["1.0.0", "7.0.0", "0.4.0"]});
        assert_eq!(choose(several).unwrap(), "1.0.0");
        assert!(choose(json!({"cniVersion": "7.0.0"})).is_err());
    }

    #[test]
    fn plugins_in_the_folder_of_the_network_come_after_those_in_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let more = dir.path().join("net");
        std::fs::create_dir(&more).unwrap();
        std::fs::write(more.join("10-b.conf"), r#"{"type":"b"}"#).unwrap();
        for (only_inlined, expected) in [(false, vec!["a", "b"]), (true, vec!["a"])] {
            let list = json!({
                "cniVersion": "1.1.0", "name": "net",
                "loadOnlyInlinedPlugins": only_inlined, "plugins": [{"type": "a"}],
            });
            std::fs::write(dir.path().join("1.conflist"), list.to_string()).unwrap();
            let network = find_network(dir.path()).unwrap().network.unwrap();
            let kinds: Vec<&str> = network.plugins.iter().map(kind).collect();
            assert_eq!(kinds, expected);
        }
    }

    #[test]
    fn the_words_of_a_plugin_are_passed_on() {
        assert_eq!(
            reason(r#"{"code":7,"msg":"no"}"#, "x").unwrap(),
            "no, code 7"
        );
        assert_eq!(reason("", "one\ntwo\n").unwrap(), "one; two");
        assert_eq!(reason("", ""), None);
    }
}
