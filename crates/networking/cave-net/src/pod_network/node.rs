// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Attach, detach, list, and what happens at the start.

use super::bridge::Bridge;
use super::config::NodeNetworkConfig;
use super::error::{NetworkError, Result};
use super::ledger::{Entry, Ledger};
use super::netns::NetNs;
use super::rules;
use super::tools::Tools;
use super::types::{check_id, Attachment, AttachmentState, Pod, PortProtocol, Provider};
use std::collections::HashMap;
use std::net::IpAddr;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};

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
    busy: Mutex<HashMap<String, Arc<Mutex<()>>>>,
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
        self.call(move |inner| inner.attach(&pod, &netns)).await
    }

    /// Takes the network of a pod away and frees its addresses. It is no error
    /// when the pod is unknown or its namespace is gone. When it fails, the
    /// addresses stay taken and it can be called again.
    pub async fn detach(&self, container_id: &str) -> Result<()> {
        let id = container_id.to_string();
        self.call(move |inner| {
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
        let inner = self.inner.clone();
        blocking(move || {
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

impl Inner {
    fn open(config: &NodeNetworkConfig, running: &[String]) -> Result<Self> {
        let ranges = config.ranges()?;
        let ledger = Ledger::open(&config.data_dir)?;
        let tools = Tools::find(&config.data_dir, config.program_timeout)?;
        let inner = Self {
            ledger,
            tools,
            bridge: Bridge {
                name: config.bridge.clone(),
                ranges,
                mtu: config.mtu,
                masquerade: config.masquerade,
                no_masquerade_to: config.no_masquerade_to.clone(),
            },
            busy: Mutex::default(),
            rules: Mutex::new(0),
            removed: RwLock::new(false),
        };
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

    /// One call at a time for each id.
    fn with_id<T>(&self, id: &str, work: impl FnOnce() -> Result<T>) -> Result<T> {
        let turn = lock(&self.busy).entry(id.into()).or_default().clone();
        let result = {
            let _turn = lock(&turn);
            work()
        };
        let mut busy = lock(&self.busy);
        drop(turn);
        if busy.get(id).is_some_and(|t| Arc::strong_count(t) == 1) {
            busy.remove(id);
        }
        result
    }

    fn attach(&self, pod: &Pod, netns: &Path) -> Result<Attachment> {
        pod.check()?;
        for address in pod.ports.iter().filter_map(|p| p.host_ip) {
            let ranges = &self.bridge.ranges;
            if !ranges.iter().any(|r| r.is_ipv4() == address.is_ipv4()) {
                return Err(NetworkError::no_family(address));
            }
        }
        self.with_id(&pod.container_id, || self.attach_now(pod, netns))
    }

    fn attach_now(&self, pod: &Pod, netns: &Path) -> Result<Attachment> {
        let ns = NetNs::open(netns)?;
        let id = &pod.container_id;
        let had = self.ledger.get(id);
        let entry =
            self.ledger
                .reserve(pod, netns, INTERFACE, &self.bridge.ranges, Provider::Bridge)?;
        if let Err(error) = self.wire(&entry, had.is_some(), &ns) {
            if had.is_some() {
                return Err(error);
            }
            return Err(match self.detach_now(&entry) {
                Ok(()) => error,
                Err(second) => NetworkError::UndoFailed {
                    first: error.into(),
                    second: second.into(),
                },
            });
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
        self.with_id(id, || match self.ledger.get(id) {
            Some(entry) => self.detach_now(&entry),
            None => Ok(()),
        })
    }

    /// The addresses are freed last, when nothing leads to them any more.
    fn detach_now(&self, entry: &Entry) -> Result<()> {
        let id = entry.id();
        self.ledger
            .update(id, |e| e.attachment.state = AttachmentState::Detaching)?;
        self.load_rules()?;
        self.bridge.unwire(&self.tools, &entry.attachment)?;
        self.bridge
            .forget_flows_to_pod(&self.tools, &entry.attachment)?;
        self.ledger.free(id)?;
        tracing::info!(pod = %entry.attachment.pod.full_name(), id = %id, "pod detached");
        Ok(())
    }

    fn retain(&self, running: &[String]) -> Result<()> {
        for entry in self.ledger.entries() {
            if !running.iter().any(|id| id == entry.id()) {
                self.detach(entry.id())?;
            }
        }
        self.remove_unknown_ports()
    }

    /// Like `retain`, at the start, when the bridge and the rules are not
    /// known to be there. The rules are loaded once afterwards.
    fn remove_what_does_not_run(&self, running: &[String]) -> Result<()> {
        for entry in self.ledger.entries() {
            let id = entry.id();
            let half_gone = entry.attachment.state == AttachmentState::Detaching;
            if half_gone || !running.iter().any(|r| r == id) {
                self.bridge.unwire(&self.tools, &entry.attachment)?;
                self.bridge
                    .forget_flows_to_pod(&self.tools, &entry.attachment)?;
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
            .attachments()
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
        let outside = |ip: &IpAddr| !self.bridge.ranges.iter().any(|r| r.net().contains(ip));
        let pods: Vec<String> = self
            .attachments()
            .iter()
            .filter(|a| a.pod_ips().iter().any(outside))
            .map(|a| a.pod.full_name())
            .collect();
        if pods.is_empty() {
            return Ok(());
        }
        Err(NetworkError::AddressesOutsideRange(pods.join(", ")))
    }

    fn ensure_node(&self) -> Result<()> {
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
        let attachments: Vec<Attachment> = entries.into_iter().map(|e| e.attachment).collect();
        self.bridge.load_rules(&self.tools, &attachments)?;
        *loaded = revision;
        Ok(())
    }

    fn warnings(&self) -> Vec<String> {
        let mut warnings = self
            .bridge
            .dropping_chains(&self.tools)
            .unwrap_or_else(|e| vec![format!("the firewall could not be looked at: {e}")]);
        let has_udp_port = |a: &Attachment| {
            let mut ports = a.pod.ports.iter();
            ports.any(|p| p.protocol == PortProtocol::Udp)
        };
        if !self.tools.has_conntrack() && self.attachments().iter().any(has_udp_port) {
            warnings.push(
                "the program conntrack is not installed: a client that goes on sending datagrams to                  a mapped port is not led to a pod that takes the place of another"
                    .into(),
            );
        }
        warnings
    }

    fn remove(&self) -> Result<()> {
        let mut removed = self.removed.write().unwrap_or_else(PoisonError::into_inner);
        let pods = self.ledger.entries().len();
        if pods > 0 {
            return Err(NetworkError::StillInUse { pods });
        }
        self.bridge.remove(&self.tools)?;
        *removed = true;
        Ok(())
    }
}
