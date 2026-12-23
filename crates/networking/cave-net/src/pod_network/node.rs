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
use super::types::{check_id, Attachment, AttachmentState, Pod, PortProtocol, Provider};
use ipnet::IpNet;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, RwLock, TryLockError};
use std::time::Instant;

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
    rules: Mutex<Loaded>,
    /// Pods that are gone while their network is not, and why.
    left_over: Mutex<BTreeMap<String, String>>,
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

fn names(attachments: &[Attachment]) -> String {
    let names: Vec<String> = attachments.iter().map(|a| a.pod.full_name()).collect();
    names.join(", ")
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The rules as they are loaded.
#[derive(Debug, Default)]
struct Loaded {
    /// The revision of the ledger they were made from.
    revision: u64,
    text: String,
    /// When the program did not come to its end, and what was said of it.
    hung: Option<(Instant, String, u64)>,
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
        let inner = Self {
            bridge: Bridge {
                owner: ledger.owner(),
                name: config.bridge.clone(),
                ranges,
                mtu: config.mtu,
                masquerade: config.masquerade,
                no_masquerade_to: config.no_masquerade_to.clone(),
            },
            ledger,
            tools,
            cni,
            network: found.network,
            notes: found.skipped.iter().map(|e| e.to_string()).collect(),
            busy: Mutex::default(),
            rules: Mutex::default(),
            left_over: Mutex::default(),
            removed: RwLock::new(false),
        };
        inner.bridge.check_owner(&inner.tools)?;
        inner.remove_what_does_not_run(running)?;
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
                // The plugins may know the range from a file of their own.
                let ranges = &self.bridge.ranges;
                let is_ours = |a: &IpNet| ranges.iter().any(|r| r.net().contains(&a.addr()));
                let pods = self.on_bridge();
                if !pods.is_empty() && addresses.iter().any(is_ours) {
                    return Err(NetworkError::RangeOnBridge(names(&pods)));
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
        let attached = self.wire(&entry, had.as_ref(), ns).and_then(|()| {
            self.ledger
                .update(id, |e| e.attachment.state = AttachmentState::Attached)
        });
        if let Err(error) = attached {
            if had.is_some() {
                return Err(error);
            }
            return Err(self.undo(&entry, error));
        }
        tracing::info!(pod = %pod.full_name(), id = %id, addresses = ?entry.attachment.pod_ips(), "pod attached");
        Ok(Attachment {
            state: AttachmentState::Attached,
            ..entry.attachment
        })
    }

    fn wire(&self, entry: &Entry, had: Option<&Entry>, ns: &NetNs) -> Result<()> {
        let attachment = &entry.attachment;
        if had.is_some() && self.bridge.is_wired(&self.tools, attachment, ns)? {
            self.load_rules()?;
        } else {
            self.bridge
                .wire(&self.tools, attachment, ns, || self.load_rules())?;
        }
        // Whoever sends to a port that the pod no longer has goes elsewhere now.
        if let Some(had) = had.filter(|h| h.attachment.pod.ports != attachment.pod.ports) {
            self.bridge
                .forget_flows_to_pod(&self.tools, &had.attachment)?;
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
        self.ledger.mark_going(id);
        if entry.is_on_bridge() {
            self.load_rules()?;
        }
        self.take_down(entry)?;
        self.ledger.free(id)?;
        lock(&self.left_over).remove(id);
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
    ///
    /// When one plugin does not answer at all, the others are not waited for.
    fn remove_what_does_not_run(&self, running: &[String]) -> Result<()> {
        let mut hangs = false;
        for entry in self.ledger.entries() {
            let id = entry.id();
            let half_gone = entry.attachment.state == AttachmentState::Detaching;
            if half_gone || !running.iter().any(|r| r == id) {
                let taken_down = if hangs && !entry.is_on_bridge() {
                    Err("it was not tried, since the plugins do not answer".to_string())
                } else {
                    match self.take_down(&entry) {
                        Err(error) if entry.is_on_bridge() => return Err(error),
                        Err(error) => {
                            hangs = matches!(error, NetworkError::ProgramTimeout { .. });
                            Err(error.to_string())
                        }
                        Ok(()) => Ok(()),
                    }
                };
                if let Err(reason) = taken_down {
                    self.ledger.mark_going(id);
                    let pod = entry.attachment.pod.full_name();
                    let note = format!("pod {pod} is gone, but its network is not: {reason}");
                    lock(&self.left_over).insert(id.into(), note);
                    continue;
                }
                self.ledger.free(id)?;
                tracing::info!(pod = %entry.attachment.pod.full_name(), id = %id, "removed what was left of a pod");
            }
        }
        self.remove_unknown_ports()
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
        names(&self.on_bridge())
    }

    fn needs_bridge(&self) -> bool {
        self.network.is_none() || !self.on_bridge().is_empty()
    }

    fn ensure_node(&self) -> Result<()> {
        if !self.needs_bridge() {
            // It may be there from a time before the plugins.
            return self.bridge.remove(&self.tools);
        }
        self.bridge.ensure(&self.tools, self.network.is_none())?;
        *lock(&self.rules) = Loaded::default();
        self.load_rules()?;
        self.bridge.reconnect(&self.tools, &self.on_bridge())
    }

    /// Loads the rules for the pods as they are now, unless another call has
    /// just done it: of many calls at the same time a few load for all. When
    /// the program hangs, those who waited meanwhile do not try it again.
    fn load_rules(&self) -> Result<()> {
        let asked = Instant::now();
        let needed = self.ledger.revision();
        let mut loaded = lock(&self.rules);
        if loaded.revision >= needed {
            return Ok(());
        }
        if let Some((when, command, seconds)) = &loaded.hung {
            if *when > asked {
                return Err(NetworkError::ProgramTimeout {
                    command: command.clone(),
                    seconds: *seconds,
                });
            }
        }
        let (revision, entries) = self.ledger.snapshot();
        let attachments: Vec<Attachment> = entries
            .into_iter()
            .filter(Entry::is_on_bridge)
            .map(|e| e.attachment)
            .collect();
        let text = self.bridge.rules(&attachments);
        match self.exchange_rules(&loaded.text, &text) {
            Ok(()) => {
                *loaded = Loaded {
                    revision,
                    text,
                    hung: None,
                };
                Ok(())
            }
            Err(error) => {
                if let NetworkError::ProgramTimeout { command, seconds } = &error {
                    loaded.hung = Some((Instant::now(), command.clone(), *seconds));
                }
                Err(error)
            }
        }
    }

    /// Puts new rules in the place of those before.
    fn exchange_rules(&self, before: &str, next: &str) -> Result<()> {
        let bridge = &self.bridge.name;
        let hangs = |e: &NetworkError| matches!(e, NetworkError::ProgramTimeout { .. });
        // What is loaded is asked for when it is not known, or when somebody
        // else has changed it, which shows by the first try failing.
        if !before.is_empty() {
            let empty = rules::empty(bridge, &rules::objects(before));
            match self.tools.nft(&format!("{empty}{next}")) {
                Err(error) if !hangs(&error) => {}
                done => return done,
            }
        }
        let table = rules::table_name(bridge);
        let there = self.tools.tables_there(&table, &rules::FAMILIES)?;
        let mut objects = Vec::new();
        for family in &there {
            let answer = self.tools.nft_table(family, &table)?;
            objects.extend(rules::objects_loaded(bridge, &answer));
        }
        let empty = rules::empty(bridge, &objects);
        match self.tools.nft(&format!("{empty}{next}")) {
            Err(error) if !hangs(&error) => {}
            done => return done,
        }
        // Another version of this program may have made other chains.
        self.tools
            .nft(&format!("{}{next}", rules::unload(bridge, &there)))
    }

    fn warnings(&self) -> Vec<String> {
        let mut warnings = self.notes.clone();
        warnings.extend(lock(&self.left_over).values().cloned());
        if let Some(network) = &self.network {
            let pods = self.pods_that_hold_the_range(network);
            if !pods.is_empty() {
                warnings.push(NetworkError::RangeOnBridge(pods).to_string());
            }
            let mut with_ports = self.attachments();
            with_ports.retain(|a| a.provider != Provider::Bridge && !a.pod.ports.is_empty());
            if !network.maps_ports() && !with_ports.is_empty() {
                warnings.push(format!(
                    "no plugin of the network {} maps ports of the node, and these pods ask for some: {}",
                    network.name,
                    names(&with_ports)
                ));
            }
        }
        if !self.needs_bridge() {
            return warnings;
        }
        let on_bridge = self.on_bridge();
        match self.bridge.disconnected(&self.tools, &on_bridge) {
            Ok(pods) if pods.is_empty() => {}
            Ok(pods) => warnings.push(format!(
                "these pods have lost their wire to the bridge, and get it back when they are attached again: {}",
                pods.join(", ")
            )),
            Err(e) => warnings.push(format!("the bridge could not be looked at: {e}")),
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
                "the program conntrack is not installed: a client that goes on sending datagrams to \
                 a mapped port is not led to a pod that takes the place of another"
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
