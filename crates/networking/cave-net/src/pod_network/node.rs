// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Attach, detach, list, and what happens at the start.

use super::bridge::Bridge;
use super::cni::{self, Network, Record, Runner};
use super::config::NodeNetworkConfig;
use super::error::{NetworkError, Result};
use super::ledger::{Entry, Ledger};
use super::netns::NetNs;
use super::rules;
use super::tools::Tools;
use super::types::{check_id, Attachment, AttachmentState, Pod, PortProtocol};
use std::collections::{BTreeSet, HashMap};
use std::net::IpAddr;
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, RwLock, TryLockError};

/// The name of the interface in every pod.
const INTERFACE: &str = "eth0";

/// The network of the pods of this node. Clones are the same network.
///
/// The work is done in threads for blocking work, and it is finished also when
/// nobody waits for it any more. Calls for one container id come one after the
/// other, calls for different ids at the same time.
#[derive(Clone, Debug)]
pub struct NodeNetwork {
    inner: Arc<Inner>,
}

#[derive(Debug)]
struct Inner {
    ledger: Ledger,
    tools: Tools,
    bridge: Bridge,
    cni: Runner,
    /// The network of the operator, for new pods; the bridge without one.
    network: Option<Network>,
    /// What was found at the start that an operator should know.
    notes: Vec<String>,
    busy: Mutex<HashMap<String, Arc<Turns>>>,
    /// The revision of the ledger that the loaded rules were made from.
    rules: Mutex<u64>,
    /// Calls hold it for reading; `remove` waits for them and sets it.
    removed: RwLock<bool>,
}

impl NodeNetwork {
    /// Starts the network of this node. `running` are the container ids of
    /// the pods that run now, as the container runtime tells it: they keep
    /// their network and their addresses, and everything else that an earlier
    /// run left is removed. A second process with the same data folder gets
    /// an error.
    pub async fn open(config: NodeNetworkConfig, running: &[String]) -> Result<Self> {
        let running = running.to_vec();
        blocking(move || {
            Ok(Self {
                inner: Arc::new(Inner::open(&config, &running)?),
            })
        })
        .await
    }

    /// Gives a pod its network in the network namespace at `netns`.
    ///
    /// Called again for the same id it answers the same, repairs what is
    /// broken, and brings the ports up to date. When it fails, nothing is
    /// left of a pod that was not attached before.
    pub async fn attach(&self, pod: &Pod, netns: &Path) -> Result<Attachment> {
        let (pod, netns) = (pod.clone(), netns.to_path_buf());
        let turn = self.inner.take_turn(&pod.container_id);
        self.call_in_turn(Some(turn), move |inner| inner.attach(&pod, &netns))
            .await
    }

    /// Takes the network of a pod away and frees its addresses. It is no error
    /// when the pod is unknown or its namespace is gone. When it fails, the
    /// addresses stay taken and it can be called again.
    pub async fn detach(&self, container_id: &str) -> Result<()> {
        let id = container_id.to_string();
        let turn = self.inner.take_turn(&id);
        self.call_in_turn(Some(turn), move |inner| {
            check_id(&id)?;
            inner.detach(&id)
        })
        .await
    }

    /// Every pod that has an address, by container id.
    pub async fn list(&self) -> Vec<Attachment> {
        self.inner.attachments()
    }

    /// Detaches every pod that is not in `running`, and removes interfaces
    /// that belong to no pod. A pod that is being attached has to be in it.
    pub async fn retain(&self, running: &[String]) -> Result<()> {
        let running = running.to_vec();
        self.call(move |inner| inner.retain(&running)).await
    }

    /// Brings back the bridge, the settings of the kernel and the rules, for
    /// example after a firewall has flushed every table. It changes nothing
    /// that is right.
    pub async fn repair(&self) -> Result<()> {
        self.call(|inner| inner.ensure_node()).await
    }

    /// What an operator should know, in plain sentences; empty when all is well.
    pub async fn warnings(&self) -> Vec<String> {
        self.call(|inner| Ok(inner.warnings()))
            .await
            .unwrap_or_else(|e| vec![e.to_string()])
    }

    /// Takes the bridge and the rules away. All pods have to be detached; the
    /// network can be opened again later. Forwarding, which others may have
    /// come to need, stays switched on.
    pub async fn remove(&self) -> Result<()> {
        let inner = self.inner.clone();
        blocking(move || inner.remove()).await
    }

    async fn call<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Inner) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        self.call_in_turn(None, work).await
    }

    async fn call_in_turn<T: Send + 'static>(
        &self,
        turn: Option<Turn>,
        work: impl FnOnce(&Inner) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let inner = self.inner.clone();
        blocking(move || {
            // Before the lock below, which the call whose turn it is needs.
            let turn = turn.inspect(Turn::wait);
            let _turn = turn;
            let removed = inner.removed.read().unwrap_or_else(PoisonError::into_inner);
            if *removed {
                return Err(NetworkError::Removed);
            }
            work(&inner)
        })
        .await
    }
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(work)
        .await
        .unwrap_or_else(|e| Err(NetworkError::Internal(e.to_string())))
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The calls for one id, one after the other.
#[derive(Debug, Default)]
struct Turns {
    line: Mutex<Line>,
    changed: Condvar,
}

#[derive(Debug, Default)]
struct Line {
    now: u64,
    next: u64,
    /// Numbers of calls that went away before it was their turn.
    gone: BTreeSet<u64>,
}

#[derive(Debug)]
struct Turn {
    turns: Arc<Turns>,
    number: u64,
}

impl Turn {
    fn wait(&self) {
        let mut line = lock(&self.turns.line);
        while line.now != self.number {
            let changed = self.turns.changed.wait(line);
            line = changed.unwrap_or_else(PoisonError::into_inner);
        }
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        let mut line = lock(&self.turns.line);
        line.gone.insert(self.number);
        while line.gone.first() == Some(&line.now) {
            line.gone.pop_first();
            line.now += 1;
        }
        self.turns.changed.notify_all();
    }
}

impl Inner {
    fn open(config: &NodeNetworkConfig, running: &[String]) -> Result<Self> {
        let ranges = config.ranges()?;
        let ledger = Ledger::open(&config.data_dir)?;
        let tools = Tools::find(&config.data_dir, config.program_timeout)?;
        let found = cni::find_network(&config.cni_conf_dir)?;
        let cni = Runner {
            bin_dirs: config.cni_bin_dirs.clone(),
            pod_cidrs: config.pod_cidrs.clone(),
        };
        if let Some(network) = &found.network {
            cni.check(network)?;
            tracing::info!(network = %network.name, "new pods get their network from CNI plugins");
        }
        let mut inner = Self {
            ledger,
            tools,
            bridge: Bridge {
                name: config.bridge.clone(),
                ranges,
                mtu: config.mtu,
                masquerade: config.masquerade,
                no_masquerade_to: config.no_masquerade_to.clone(),
            },
            cni,
            network: found.network,
            notes: found.skipped.iter().map(|e| e.to_string()).collect(),
            busy: Mutex::default(),
            rules: Mutex::new(0),
            removed: RwLock::new(false),
        };
        let notes = inner.remove_what_does_not_run(running)?;
        inner.notes.extend(notes);
        inner.check_ranges_of_entries()?;
        inner.ensure_node()?;
        for warning in inner.warnings() {
            tracing::warn!("{warning}");
        }
        Ok(inner)
    }

    fn attachments(&self) -> Vec<Attachment> {
        let entries = self.ledger.entries();
        entries.into_iter().map(|e| e.attachment).collect()
    }

    /// A place in the line of calls for one id. It is taken when the call is
    /// made, not when its thread runs, so the calls are done in their order.
    fn take_turn(&self, id: &str) -> Turn {
        let mut busy = lock(&self.busy);
        // Lines that nobody stands in any more.
        busy.retain(|_, turns| Arc::strong_count(turns) > 1);
        let turns = busy.entry(id.into()).or_default().clone();
        let number = {
            let mut line = lock(&turns.line);
            line.next += 1;
            line.next - 1
        };
        Turn { turns, number }
    }

    fn attach(&self, pod: &Pod, netns: &Path) -> Result<Attachment> {
        pod.check()?;
        let ns = NetNs::open(netns)?;
        let had = self.ledger.get(&pod.container_id);
        if let Some(had) = &had {
            had.check_owner(pod)?;
        }
        // A pod stays with what it was attached by.
        let on_bridge = had.as_ref().is_some_and(Entry::is_on_bridge);
        match &self.network {
            Some(network) if !on_bridge => self.attach_by_plugins(pod, &ns, had, network),
            _ => {
                // A pod of plugins that the operator has taken away.
                let had = match had {
                    Some(had) if !on_bridge => {
                        self.detach_now(&had)?;
                        None
                    }
                    had => had,
                };
                self.attach_to_bridge(pod, &ns, had)
            }
        }
    }

    fn attach_by_plugins(
        &self,
        pod: &Pod,
        ns: &NetNs,
        had: Option<Entry>,
        network: &Network,
    ) -> Result<Attachment> {
        let id = &pod.container_id;
        let namespace = ns.identity()?;
        if let Some(had) = had {
            let same = had.attachment.state == AttachmentState::Attached
                && had.attachment.pod == *pod
                && had.cni.as_ref().is_some_and(|c| c.namespace == namespace);
            if same && self.has_interface(ns)? {
                return Ok(had.attachment);
            }
            // The plugins take an ADD only once, so it starts from nothing.
            self.detach_now(&had)?;
        }
        let on_bridge = self.pods_that_hold_the_range(network);
        if !on_bridge.is_empty() {
            return Err(NetworkError::RangeOnBridge(on_bridge));
        }
        // To undo a failed ADD means DEL, which would take an interface away
        // that is not from this call.
        if self.has_interface(ns)? {
            return Err(NetworkError::BadPod(format!(
                "its network namespace already has an interface {INTERFACE}"
            )));
        }
        ns.inside(|| self.tools.ip("link set dev lo up\n"))?;
        let record = Record {
            network: network.clone(),
            namespace,
            result: None,
        };
        let mut entry = self
            .ledger
            .reserve(pod, ns.path(), INTERFACE, &[], Some(record))?;
        let added = self
            .cni
            .add(&self.tools, &entry, network)
            .and_then(|result| {
                let (addresses, gateways) = cni::addresses(&result, INTERFACE);
                if addresses.is_empty() {
                    return Err(NetworkError::CniPlugin {
                        plugin: network.name.clone(),
                        command: "ADD",
                        message: "the network gave the pod no address".into(),
                    });
                }
                if let Some(record) = &mut entry.cni {
                    record.result = Some(result);
                }
                entry.attachment.addresses = addresses;
                entry.attachment.gateways = gateways;
                entry.attachment.state = AttachmentState::Attached;
                self.ledger.update(id, |e| *e = entry.clone())
            });
        if let Err(error) = added {
            return Err(self.undo(&entry, error));
        }
        tracing::info!(pod = %pod.full_name(), id = %id, network = %network.name, addresses = ?entry.attachment.pod_ips(), "pod attached");
        Ok(entry.attachment)
    }

    fn has_interface(&self, ns: &NetNs) -> Result<bool> {
        let links = ns.inside(|| self.tools.ask_ip(&["link", "show"]))?;
        Ok(links.iter().any(|l| l["ifname"] == INTERFACE))
    }

    fn undo(&self, entry: &Entry, error: NetworkError) -> NetworkError {
        match self.detach_now(entry) {
            Ok(()) => error,
            Err(second) => NetworkError::UndoFailed {
                first: error.into(),
                second: second.into(),
            },
        }
    }

    fn attach_to_bridge(&self, pod: &Pod, ns: &NetNs, had: Option<Entry>) -> Result<Attachment> {
        for address in pod.ports.iter().filter_map(|p| p.host_ip) {
            let ranges = &self.bridge.ranges;
            if !ranges.iter().any(|r| r.is_ipv4() == address.is_ipv4()) {
                return Err(NetworkError::no_family(address));
            }
        }
        let id = &pod.container_id;
        let entry = self
            .ledger
            .reserve(pod, ns.path(), INTERFACE, &self.bridge.ranges, None)?;
        if let Err(error) = self.wire(&entry, had.is_some(), ns) {
            if had.is_some() {
                return Err(error);
            }
            return Err(self.undo(&entry, error));
        }
        self.ledger
            .update(id, |e| e.attachment.state = AttachmentState::Attached)?;
        tracing::info!(pod = %pod.full_name(), id = %id, addresses = ?entry.attachment.pod_ips(), "pod attached");
        Ok(Attachment {
            state: AttachmentState::Attached,
            ..entry.attachment
        })
    }

    fn wire(&self, entry: &Entry, known: bool, ns: &NetNs) -> Result<()> {
        let attachment = &entry.attachment;
        if known && self.bridge.is_wired(&self.tools, attachment, ns)? {
            self.load_rules()?;
        } else {
            self.bridge
                .wire(&self.tools, attachment, ns, || self.load_rules())?;
        }
        self.bridge.forget_flows_to_ports(&self.tools, attachment)
    }

    fn detach(&self, id: &str) -> Result<()> {
        match self.ledger.get(id) {
            Some(entry) => self.detach_now(&entry),
            None => Ok(()),
        }
    }

    /// The addresses are freed last, when nothing leads to them any more.
    fn detach_now(&self, entry: &Entry) -> Result<()> {
        let id = entry.id();
        self.ledger
            .update(id, |e| e.attachment.state = AttachmentState::Detaching)?;
        if entry.is_on_bridge() {
            self.load_rules()?;
        }
        self.take_down(entry)?;
        self.ledger.free(id)?;
        if entry.is_on_bridge() && !self.needs_bridge() {
            // The last pod from before the plugins.
            let _nobody_loads_rules = lock(&self.rules);
            self.bridge.remove(&self.tools)?;
        }
        tracing::info!(pod = %entry.attachment.pod.full_name(), id = %id, "pod detached");
        Ok(())
    }

    fn take_down(&self, entry: &Entry) -> Result<()> {
        if let Some(record) = &entry.cni {
            return self.cni.delete(&self.tools, entry, record);
        }
        self.bridge.unwire(&self.tools, &entry.attachment)?;
        self.bridge
            .forget_flows_to_pod(&self.tools, &entry.attachment)
    }

    /// A pod that cannot go does not keep the others; the first error is the
    /// answer.
    fn retain(&self, running: &[String]) -> Result<()> {
        let mut result = Ok(());
        for entry in self.ledger.entries() {
            if !running.iter().any(|id| id == entry.id()) {
                let turn = self.take_turn(entry.id());
                turn.wait();
                result = result.and(self.detach(entry.id()));
            }
        }
        result.and(self.remove_unknown_ports())
    }

    /// Like `retain`, at the start, when the bridge and the rules are not
    /// known to be there. The rules are loaded once afterwards. A plugin that
    /// fails does not keep the node from starting: its pod stays in the list
    /// as detaching, and it is tried again with `retain`, `detach` or the
    /// next start.
    fn remove_what_does_not_run(&self, running: &[String]) -> Result<Vec<String>> {
        let mut notes = Vec::new();
        for entry in self.ledger.entries() {
            let id = entry.id();
            let half_gone = entry.attachment.state == AttachmentState::Detaching;
            if half_gone || !running.iter().any(|r| r == id) {
                if let Err(error) = self.take_down(&entry) {
                    if entry.is_on_bridge() {
                        return Err(error);
                    }
                    self.ledger
                        .update(id, |e| e.attachment.state = AttachmentState::Detaching)?;
                    let pod = entry.attachment.pod.full_name();
                    notes.push(format!(
                        "pod {pod} is gone, but its network is not: {error}"
                    ));
                    continue;
                }
                self.ledger.free(id)?;
                tracing::info!(pod = %entry.attachment.pod.full_name(), id = %id, "removed what was left of a pod");
            }
        }
        self.remove_unknown_ports()?;
        Ok(notes)
    }

    fn remove_unknown_ports(&self) -> Result<()> {
        // First the interfaces, then the pods: one that is attached in the
        // meantime is in the second list.
        let ports = self.bridge.ports(&self.tools)?;
        let known: Vec<String> = self
            .on_bridge()
            .iter()
            .map(|a| rules::port_name(&self.bridge.name, a))
            .collect();
        for port in ports.iter().filter(|p| !known.contains(p)) {
            self.bridge.delete_port(&self.tools, port)?;
            tracing::info!(interface = %port, "removed an interface that belonged to no pod");
        }
        Ok(())
    }

    fn check_ranges_of_entries(&self) -> Result<()> {
        let ranges = &self.bridge.ranges;
        // The gateway as well: it is the way out of a pod that runs, and with
        // another one the address could be that of a pod.
        let fits = |a: &Attachment| {
            a.pod_ips()
                .iter()
                .all(|ip| ranges.iter().any(|r| r.net().contains(ip)))
                && a.gateways
                    .iter()
                    .all(|g| ranges.iter().any(|r| r.gateway() == *g))
        };
        let pods: Vec<String> = self
            .on_bridge()
            .iter()
            .filter(|a| !fits(a))
            .map(|a| a.pod.full_name())
            .collect();
        if pods.is_empty() {
            return Ok(());
        }
        Err(NetworkError::AddressesOutsideRange(pods.join(", ")))
    }

    fn on_bridge(&self) -> Vec<Attachment> {
        let entries = self.ledger.entries().into_iter();
        entries
            .filter(Entry::is_on_bridge)
            .map(|e| e.attachment)
            .collect()
    }

    /// The pods on the bridge, when the plugins would give out addresses of
    /// the same range.
    fn pods_that_hold_the_range(&self, network: &Network) -> String {
        if !network.uses_pod_range() {
            return String::new();
        }
        let pods = self.on_bridge();
        let pods: Vec<String> = pods.iter().map(|a| a.pod.full_name()).collect();
        pods.join(", ")
    }

    fn needs_bridge(&self) -> bool {
        self.network.is_none() || !self.on_bridge().is_empty()
    }

    fn ensure_node(&self) -> Result<()> {
        if !self.needs_bridge() {
            // It may be there from a time before the plugins.
            return self.bridge.remove(&self.tools);
        }
        self.bridge.ensure(&self.tools)?;
        *lock(&self.rules) = 0;
        self.load_rules()
    }

    /// Loads the rules for the pods as they are now, unless another call has
    /// just done it: of many calls at the same time a few load for all.
    fn load_rules(&self) -> Result<()> {
        let needed = self.ledger.revision();
        let mut loaded = lock(&self.rules);
        if *loaded >= needed {
            return Ok(());
        }
        let (revision, entries) = self.ledger.snapshot();
        let attachments: Vec<Attachment> = entries
            .into_iter()
            .filter(Entry::is_on_bridge)
            .map(|e| e.attachment)
            .collect();
        self.bridge.load_rules(&self.tools, &attachments)?;
        *loaded = revision;
        Ok(())
    }

    fn warnings(&self) -> Vec<String> {
        let mut warnings = self.notes.clone();
        if let Some(network) = &self.network {
            let pods = self.pods_that_hold_the_range(network);
            if !pods.is_empty() {
                warnings.push(NetworkError::RangeOnBridge(pods).to_string());
            }
        }
        if !self.needs_bridge() {
            return warnings;
        }
        match self.bridge.dropping_chains(&self.tools) {
            Ok(chains) => warnings.extend(chains),
            Err(e) => warnings.push(format!("the firewall could not be looked at: {e}")),
        }
        let has_udp_port = |a: &Attachment| {
            let mut ports = a.pod.ports.iter();
            ports.any(|p| p.protocol == PortProtocol::Udp)
        };
        if !self.tools.has_conntrack() && self.on_bridge().iter().any(has_udp_port) {
            warnings.push(
                "the program conntrack is not installed: a client that goes on sending datagrams to                  a mapped port is not led to a pod that takes the place of another"
                    .into(),
            );
        }
        warnings
    }

    fn remove(&self) -> Result<()> {
        // Not by waiting in the lock: that would hold up calls that others,
        // which have the lock already, are waiting for.
        let mut removed = loop {
            match self.removed.try_write() {
                Ok(removed) => break removed,
                Err(TryLockError::Poisoned(e)) => break e.into_inner(),
                Err(TryLockError::WouldBlock) => {
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
            }
        };
        let pods = self.ledger.entries().len();
        if pods > 0 {
            return Err(NetworkError::StillInUse { pods });
        }
        self.bridge.remove(&self.tools)?;
        *removed = true;
        Ok(())
    }
}
