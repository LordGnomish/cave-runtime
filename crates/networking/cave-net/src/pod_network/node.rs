// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Attach, detach, list, and what happens at the start.

use super::bridge::{self, Bridge};
use super::cni::{self, Network, Record, Runner};
use super::config::NodeNetworkConfig;
use super::encryption::Encryption;
use super::error::{NetworkError, Result};
use super::ledger::{read_whole, write_whole, Entry, Ledger};
use super::netns::NetNs;
use super::nodes::{ClusterNodes, NodeSource, Others, Plan};
use super::policy::{
    ClusterState, Compiled, Connection, LocalPod, Packet, PodRef, PolicySource, Verdict,
};
use super::rules;
use super::tools::Tools;
use super::types::{check_id, Attachment, AttachmentState, Pod, Provider};
use ipnet::IpNet;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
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
    policies: Mutex<Policies>,
    nodes: Mutex<Nodes>,
    /// Held while the way to other nodes is made, which can take long.
    connecting: Mutex<()>,
    /// Other nodes that cannot be reached, and why.
    node_problems: Mutex<Vec<String>>,
    rules: Mutex<Loaded>,
    /// Pods that are gone while their network is not, and why.
    left_over: Mutex<BTreeMap<String, String>>,
    /// Calls hold it for reading; `remove` waits for them and sets it.
    removed: RwLock<bool>,
}

/// The last state of the cluster that somebody told us, and how many there
/// were before it. It is kept in a file, so that after a restart the policies
/// are there before anybody has asked the API server.
#[derive(Debug, Default)]
struct Policies {
    path: PathBuf,
    state: Arc<ClusterState>,
    revision: u64,
    /// Addresses of other nodes that another pod has now, or none. Their flows
    /// end once the rules are loaded.
    moved: Vec<IpAddr>,
    /// Why the file is not up to date, when it is not.
    unsaved: Option<String>,
}

/// The nodes somebody told us of, kept in a file for the same reason.
#[derive(Debug, Default)]
struct Nodes {
    path: PathBuf,
    cluster: ClusterNodes,
    others: Arc<Others>,
    revision: u64,
    /// Why the file is not up to date, when it is not.
    unsaved: Option<String>,
}

/// What the loaded rules were made from.
#[derive(Debug, Default)]
struct Loaded {
    ledger: u64,
    policies: u64,
    nodes: u64,
    text: String,
    compiled: Arc<Compiled>,
    /// When the program did not come to its end, and what was said of it.
    hung: Option<(Instant, String, u64)>,
}

const POLICIES_FILE: &str = "policies.json";
const NODES_FILE: &str = "nodes.json";
const KEY_FILE: &str = "wireguard.key";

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

    /// Keeps the network policies of this state of the cluster from now on, in
    /// one step. The answer names parts of policies that make no sense; they
    /// let nothing through. Open connections go on.
    ///
    /// Until it is called for the first time every connection is let through.
    pub async fn apply_policies(&self, state: ClusterState) -> Result<Vec<String>> {
        self.call(move |inner| inner.apply_policies(state)).await
    }

    /// Applies every state a source tells, until it ends or the network is
    /// removed. When the rules cannot be loaded, it tries again each second.
    pub async fn follow_policies(&self, mut source: impl PolicySource) -> Result<()> {
        let mut news = News::default();
        while let Some(state) = source.next().await {
            loop {
                match self.apply_policies(state.clone()).await {
                    Ok(problems) => {
                        for problem in news.of(problems) {
                            tracing::warn!("{problem}");
                        }
                        break;
                    }
                    Err(NetworkError::Removed) => return Err(NetworkError::Removed),
                    Err(error) => {
                        for error in news.of(vec![error.to_string()]) {
                            tracing::error!(%error, "network policies were not applied");
                        }
                        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                    }
                }
            }
        }
        Ok(())
    }

    /// Makes the way to the pods of the other nodes, and takes away that to
    /// nodes that are gone. The answer names nodes that cannot be reached, and
    /// why; the others are.
    pub async fn apply_nodes(&self, nodes: ClusterNodes) -> Result<Vec<String>> {
        self.call(move |inner| inner.apply_nodes(nodes)).await
    }

    /// The key that the other nodes have to know this one by, when they
    /// encrypt (`NodeInfo::public_key`). The private one stays in a file of the
    /// data folder.
    pub async fn public_key(&self) -> Result<Option<String>> {
        self.call(|inner| inner.public_key()).await
    }

    /// Applies the nodes each time a source tells them, until it ends or the
    /// network is removed. What fails is tried again each minute, for a
    /// network of the node may come up later.
    pub async fn follow_nodes(&self, mut source: impl NodeSource) -> Result<()> {
        const LATER: std::time::Duration = std::time::Duration::from_secs(60);
        let mut last = None;
        let mut news = News::default();
        loop {
            let mut next = std::pin::pin!(source.next());
            let told = loop {
                tokio::select! {
                    told = &mut next => break told,
                    () = tokio::time::sleep(LATER), if last.is_some() => {
                        last = self.try_nodes(last.take(), &mut news).await?;
                    }
                }
            };
            let Some(nodes) = told else { return Ok(()) };
            last = self.try_nodes(Some(nodes), &mut news).await?;
        }
    }

    /// Gives the nodes back when there is something to try again.
    async fn try_nodes(
        &self,
        nodes: Option<ClusterNodes>,
        news: &mut News,
    ) -> Result<Option<ClusterNodes>> {
        let Some(nodes) = nodes else { return Ok(None) };
        match self.apply_nodes(nodes.clone()).await {
            Ok(problems) => {
                let done = problems.is_empty();
                news.of(problems).iter().for_each(|p| tracing::warn!("{p}"));
                if done {
                    return Ok(None);
                }
            }
            Err(NetworkError::Removed) => return Err(NetworkError::Removed),
            Err(error) => news
                .of(vec![error.to_string()])
                .iter()
                .for_each(|error| tracing::error!(%error, "the way to other nodes was not made")),
        }
        Ok(Some(nodes))
    }

    /// Whether the loaded rules let a pod begin this connection.
    pub async fn check(&self, connection: Connection) -> Result<Verdict> {
        self.call(move |inner| inner.check(&connection)).await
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

/// Writes what somebody told. When that fails it counts all the same, and the
/// answer says what is missing.
fn save(path: &Path, told: &impl serde::Serialize) -> Option<String> {
    let error = write_whole(path, told).err()?;
    Some(format!(
        "{} could not be written, so after a restart what it says is out of date until it is told again: {error}",
        path.display()
    ))
}

/// Says things when they change, and not each time.
#[derive(Debug, Default)]
struct News(Vec<String>);

impl News {
    /// Those of `now` that were not there the last time.
    fn of(&mut self, now: Vec<String>) -> Vec<String> {
        let before = std::mem::replace(&mut self.0, now);
        let now = self.0.iter();
        now.filter(|n| !before.contains(n)).cloned().collect()
    }
}

fn names(attachments: &[Attachment]) -> String {
    let names: Vec<String> = attachments.iter().map(|a| a.pod.full_name()).collect();
    names.join(", ")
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
        let tools = Tools::find(&config.data_dir, &ledger.owner(), config.program_timeout)?;
        let found = cni::find_network(&config.cni_conf_dir)?;
        let cni = Runner {
            bin_dirs: config.cni_bin_dirs.clone(),
            pod_cidrs: config.pod_cidrs.clone(),
        };
        if let Some(network) = &found.network {
            cni.check(network)?;
            tracing::info!(network = %network.name, "new pods get their network from CNI plugins");
        }
        let path = config.data_dir.join(POLICIES_FILE);
        let policies = Policies {
            state: Arc::new(read_whole(&path)?.unwrap_or_default()),
            path,
            revision: 1,
            moved: Vec::new(),
            unsaved: None,
        };
        let path = config.data_dir.join(NODES_FILE);
        let nodes = Nodes {
            cluster: read_whole(&path)?.unwrap_or_default(),
            path,
            others: Arc::default(),
            revision: 1,
            unsaved: None,
        };
        let inner = Self {
            bridge: Bridge {
                owner: ledger.owner(),
                name: config.bridge.clone(),
                ranges,
                mtu: config.mtu,
                masquerade: config.masquerade,
                no_masquerade_to: config.no_masquerade_to.clone(),
                tunnel: config.tunnel,
                tunnel_port: config.tunnel_port,
                encryption: config.encrypt.then(|| Encryption {
                    key_file: config.data_dir.join(KEY_FILE),
                    port: config.encryption_port,
                }),
            },
            ledger,
            tools,
            cni,
            network: found.network,
            notes: found.skipped.iter().map(|e| e.to_string()).collect(),
            busy: Mutex::default(),
            policies: Mutex::new(policies),
            nodes: Mutex::new(nodes),
            connecting: Mutex::default(),
            node_problems: Mutex::default(),
            rules: Mutex::default(),
            left_over: Mutex::default(),
            removed: RwLock::new(false),
        };
        inner.bridge.check_owner(&inner.tools)?;
        let gone = inner.remove_what_does_not_run(running)?;
        inner.check_ranges_of_entries()?;
        inner.ensure_node()?;
        // Until the rules were loaded those of the run before let others send
        // to these pods.
        bridge::forget_flows_of(&inner.tools, &gone);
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
                .forget_flows_to_pod(&self.tools, &had.attachment);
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
        bridge::forget_flows_of(&self.tools, &entry.attachment.pod_ips());
        Ok(())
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
    /// The answer is the addresses of the bridge that are free now.
    fn remove_what_does_not_run(&self, running: &[String]) -> Result<Vec<IpAddr>> {
        let mut hangs = false;
        let mut free = Vec::new();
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
                if entry.is_on_bridge() {
                    free.extend(entry.attachment.pod_ips());
                }
                tracing::info!(pod = %entry.attachment.pod.full_name(), id = %id, "removed what was left of a pod");
            }
        }
        self.remove_unknown_ports().map(|()| free)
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
        {
            // What is loaded is not known any more, but until it is loaded
            // again this is the best answer to `check`.
            let mut loaded = lock(&self.rules);
            let compiled = loaded.compiled.clone();
            *loaded = Loaded {
                compiled,
                ..Loaded::default()
            };
        }
        // Without the way to other nodes the pods of this one would still reach
        // each other, so it is no reason not to start.
        if let Err(error) = self.connect_nodes(None) {
            self.load_rules()?;
            *lock(&self.node_problems) =
                vec![format!("the way to other nodes was not made: {error}")];
        }
        self.bridge.reconnect(&self.tools, &self.on_bridge())
    }

    fn apply_nodes(&self, cluster: ClusterNodes) -> Result<Vec<String>> {
        if !self.needs_bridge() {
            return Ok(vec!["the pods on this node have their network from CNI plugins, and those make the way to other nodes".into()]);
        }
        self.connect_nodes(Some(cluster))
    }

    fn public_key(&self) -> Result<Option<String>> {
        // One at a time makes a key.
        let _turn = lock(&self.connecting);
        let encryption = self.bridge.encryption.as_ref();
        encryption.map(|e| e.public_key(&self.tools)).transpose()
    }

    /// First the rules, then the way: nothing comes through the tunnel before
    /// it is known who may use it. Without new nodes the last ones count.
    fn connect_nodes(&self, told: Option<ClusterNodes>) -> Result<Vec<String>> {
        let _turn = lock(&self.connecting);
        let cluster = {
            let mut nodes = lock(&self.nodes);
            let is_new = |c: &ClusterNodes| *c != nodes.cluster || nodes.unsaved.is_some();
            if let Some(cluster) = told.filter(is_new) {
                nodes.unsaved = save(&nodes.path, &cluster);
                nodes.cluster = cluster;
            }
            nodes.cluster.clone()
        };
        let mut plan = Plan::new(&self.tools, &self.bridge, &cluster)?;
        {
            let mut nodes = lock(&self.nodes);
            nodes.others = Arc::new(plan.others(&self.bridge, &cluster));
            nodes.revision += 1;
        }
        self.load_rules()?;
        plan.carry_out(&self.tools, &self.bridge)?;
        *lock(&self.node_problems) = plan.problems.clone();
        Ok(plan.problems)
    }

    /// Loads the rules for the pods, policies and nodes as they are now,
    /// unless another call has just done it: of many calls at the same time a
    /// few load for all. When the program hangs, those who waited meanwhile do
    /// not try it again.
    fn load_rules(&self) -> Result<()> {
        let asked = Instant::now();
        let nodes = lock(&self.nodes);
        let needed = (self.ledger.revision(), lock(&self.policies).revision);
        let mut loaded = lock(&self.rules);
        if loaded.ledger >= needed.0
            && loaded.policies >= needed.1
            && loaded.nodes >= nodes.revision
        {
            return Ok(());
        }
        let next = self.rules_now(&nodes);
        self.exchange_loaded(&mut loaded, next, asked)
    }

    fn exchange_loaded(&self, loaded: &mut Loaded, next: Loaded, asked: Instant) -> Result<()> {
        if let Some((when, command, seconds)) = &loaded.hung {
            if *when > asked {
                return Err(NetworkError::ProgramTimeout {
                    command: command.clone(),
                    seconds: *seconds,
                });
            }
        }
        match self.exchange_rules(&loaded.text, &next.text) {
            Ok(()) => {
                *loaded = next;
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

    /// Puts new rules in the place of those before, without a moment between.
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

    fn rules_now(&self, nodes: &Nodes) -> Loaded {
        let (ledger, entries) = self.ledger.snapshot();
        let (policies, state) = {
            let policies = lock(&self.policies);
            (policies.revision, policies.state.clone())
        };
        let attachments: Vec<Attachment> = entries
            .into_iter()
            .filter(Entry::is_on_bridge)
            .map(|e| e.attachment)
            .collect();
        let local: Vec<LocalPod> = attachments
            .iter()
            .filter(|a| a.state != AttachmentState::Detaching)
            .map(|a| LocalPod {
                namespace: a.pod.namespace.clone(),
                name: a.pod.name.clone(),
                ips: a.pod_ips(),
            })
            .collect();
        let compiled = Compiled::new(&state, &local);
        Loaded {
            ledger,
            policies,
            nodes: nodes.revision,
            text: self.bridge.rules(&attachments, &compiled, &nodes.others),
            compiled: Arc::new(compiled),
            hung: None,
        }
    }

    fn apply_policies(&self, state: ClusterState) -> Result<Vec<String>> {
        let asked = Instant::now();
        let revision = {
            let mut policies = lock(&self.policies);
            if policies.unsaved.is_some() || *policies.state != state {
                policies.unsaved = save(&policies.path, &state);
            }
            if *policies.state != state {
                let moved = state.addresses_that_moved(&policies.state);
                // The pods here are looked after when they go.
                let ranges = &self.bridge.ranges;
                let is_here = |ip: &IpAddr| ranges.iter().any(|r| r.net().contains(ip));
                policies
                    .moved
                    .extend(moved.into_iter().filter(|ip| !is_here(ip)));
                policies.state = Arc::new(state);
                policies.revision += 1;
            }
            policies.revision
        };
        let nodes = lock(&self.nodes);
        let mut loaded = lock(&self.rules);
        if self.needs_bridge() && loaded.policies < revision {
            let next = self.rules_now(&nodes);
            // Most of what happens in a cluster changes nothing on a node.
            if next.text == loaded.text {
                *loaded = next;
            } else {
                self.exchange_loaded(&mut loaded, next, asked)?;
            }
        }
        let mut problems = loaded.compiled.problems.clone();
        drop((loaded, nodes));
        let moved = std::mem::take(&mut lock(&self.policies).moved);
        if self.needs_bridge() {
            bridge::forget_flows_of(&self.tools, &moved);
        }
        if self.network.is_some() {
            problems.push("the pods on this node have their network from CNI plugins, and only those can keep network policies".into());
        }
        Ok(problems)
    }

    fn check(&self, connection: &Connection) -> Result<Verdict> {
        let state = lock(&self.policies).state.clone();
        let attachments = self.attachments();
        // The addresses of a pod, and whether it is on the bridge here.
        let find = |pod: &PodRef| {
            let name = format!("{}/{}", pod.namespace, pod.name);
            if let Some(a) = attachments
                .iter()
                .find(|a| a.pod.full_name() == name && a.state != AttachmentState::Detaching)
            {
                return match a.provider {
                    Provider::Bridge => Ok((a.pod_ips(), true)),
                    Provider::Cni(_) => Err(NetworkError::NotAnswered(format!(
                        "{name} has its network from CNI plugins"
                    ))),
                };
            }
            let mut pods = state.pods.iter();
            match pods.find(|p| p.namespace == pod.namespace && p.name == pod.name) {
                Some(p) if p.host_network => Err(NetworkError::NotAnswered(format!(
                    "{name} is on the network of its node"
                ))),
                Some(p) if !p.ips.is_empty() => Ok((p.ips.clone(), false)),
                _ => Err(NetworkError::UnknownPod(name)),
            }
        };
        let (from, egress_checked) = find(&connection.from)?;
        let (to, ingress_checked) = find(&connection.to)?;
        if !egress_checked && !ingress_checked {
            return Err(NetworkError::NotAnswered("neither is on it".into()));
        }
        let compiled = lock(&self.rules).compiled.clone();
        let over = |ipv4: bool| {
            let of_family = |ips: &[IpAddr]| ips.iter().copied().find(|ip| ip.is_ipv4() == ipv4);
            Some(compiled.lets_through(&Packet {
                from: of_family(&from)?,
                to: of_family(&to)?,
                protocol: connection.protocol,
                port: connection.port,
            }))
        };
        let (ipv4, ipv6) = (over(true), over(false));
        if ipv4.is_none() && ipv6.is_none() {
            return Err(NetworkError::NotAnswered(
                "they have no addresses of the same family".into(),
            ));
        }
        Ok(Verdict {
            allowed: ipv4.unwrap_or(true) && ipv6.unwrap_or(true),
            ipv4,
            ipv6,
            egress_checked,
            ingress_checked,
        })
    }

    fn warnings(&self) -> Vec<String> {
        let mut warnings = self.notes.clone();
        warnings.extend(lock(&self.left_over).values().cloned());
        warnings.extend(lock(&self.node_problems).iter().cloned());
        warnings.extend(lock(&self.policies).unsaved.clone());
        warnings.extend(lock(&self.nodes).unsaved.clone());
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
        if let Some(problem) = self.tools.conntrack_problem() {
            if !self.on_bridge().is_empty() {
                warnings.push(format!(
                    "flows of a pod that goes are not forgotten, and mapped ports for datagrams \
                     and policies need that: {problem}"
                ));
            }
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

#[cfg(test)]
mod tests {
    use super::News;

    #[test]
    fn a_thing_is_said_when_it_changes() {
        let say = |texts: &[&str]| -> Vec<String> { texts.iter().map(|t| t.to_string()).collect() };
        let mut news = News::default();
        assert_eq!(news.of(say(&["a", "b"])), say(&["a", "b"]));
        assert!(news.of(say(&["a", "b"])).is_empty());
        assert_eq!(news.of(say(&["b", "c"])), say(&["c"]));
        assert!(news.of(Vec::new()).is_empty());
        assert_eq!(news.of(say(&["b"])), say(&["b"]));
    }
}
