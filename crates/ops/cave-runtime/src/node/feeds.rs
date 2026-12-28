// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What the network of the pods has to know of the cluster: the policies with
//! the pods and namespaces they are about, and the other nodes. Both come from
//! watches of the apiserver.

use crate::parts::Run;
use cave_net::pod_network::{
    ClusterNodes, ClusterState, ContainerPort, LabelSelector, NamespaceInfo, NetworkError,
    NetworkPolicy, NetworkPolicySpec, NodeInfo, PodInfo, PolicyName, Protocol,
};
use futures::StreamExt;
use k8s_openapi::api::core::v1::{Namespace, Node, Pod};
use k8s_openapi::api::networking::v1::NetworkPolicy as Policy;
use kube::runtime::WatchStreamExt;
use kube::runtime::watcher::{self, Event};
use kube::{Api, Client, Resource};
use serde::de::DeserializeOwned;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

/// Many objects often change together.
const TOGETHER: Duration = Duration::from_millis(100);

type Objects<T> = Arc<Mutex<Option<BTreeMap<String, T>>>>;

/// What is known of one resource, in the form that is needed. `None` until
/// all of it was read once.
struct Known<T>(Objects<T>);

impl<T: Clone + PartialEq + Send + 'static> Known<T> {
    /// Follows a resource in a task of `tasks`.
    fn follow<K>(
        tasks: &mut JoinSet<()>,
        client: &Client,
        news: &Arc<Notify>,
        form: impl Fn(&K) -> T + Send + 'static,
    ) -> Self
    where
        K: Resource<DynamicType = ()> + Clone + DeserializeOwned + std::fmt::Debug + Send + 'static,
    {
        let objects = Objects::default();
        let (known, news, api) = (objects.clone(), news.clone(), Api::<K>::all(client.clone()));
        tasks.spawn(async move {
            let events = watcher::watcher(api, watcher::Config::default());
            let mut events = events.default_backoff().boxed();
            let mut listed = BTreeMap::new();
            let key = |object: &K| {
                let meta = object.meta();
                let namespace = meta.namespace.clone().unwrap_or_default();
                format!("{namespace}/{}", meta.name.clone().unwrap_or_default())
            };
            while let Some(event) = events.next().await {
                let is_new = match event {
                    Ok(Event::Init) => {
                        listed.clear();
                        false
                    }
                    Ok(Event::InitApply(object)) => {
                        listed.insert(key(&object), form(&object));
                        false
                    }
                    Ok(Event::InitDone) => {
                        *lock(&known) = Some(std::mem::take(&mut listed));
                        true
                    }
                    Ok(Event::Apply(object)) => {
                        let new = form(&object);
                        let mut known = lock(&known);
                        let all = known.get_or_insert_default();
                        all.insert(key(&object), new.clone()) != Some(new)
                    }
                    Ok(Event::Delete(object)) => lock(&known)
                        .get_or_insert_default()
                        .remove(&key(&object))
                        .is_some(),
                    Err(e) => {
                        let kind = K::kind(&());
                        tracing::warn!(
                            "{kind} cannot be watched, going on with what is known: {e}"
                        );
                        false
                    }
                };
                if is_new {
                    news.notify_one();
                }
            }
        });
        Self(objects)
    }

    fn all(&self) -> Option<Vec<T>> {
        Some(lock(&self.0).as_ref()?.values().cloned().collect())
    }
}

fn lock<T>(objects: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    objects.lock().unwrap_or_else(|p| p.into_inner())
}

/// Somebody who tells a state each time it is another one.
pub trait Source {
    type State: Clone;

    /// The next state; `None` when there will be no other. Whoever does not
    /// wait for the answer misses nothing.
    fn next(&mut self) -> impl Future<Output = Option<Self::State>> + Send;
}

/// How long until something is tried again that did not work, and until a node
/// that cannot be reached is.
const AGAIN: Duration = Duration::from_secs(1);
const LATER: Duration = Duration::from_secs(60);

/// Puts what `source` tells in force with `apply`, always the last state. The
/// part is ready as long as that is in force; when it is not, the part says
/// why, and it is tried again. What `apply` answers is for an operator to know.
pub async fn keep_in_force<S: Source, F>(
    mut source: S,
    run: Run,
    apply: impl Fn(S::State) -> F,
) -> Result<(), String>
where
    F: Future<Output = Result<Vec<String>, NetworkError>>,
{
    let mut said = Vec::new();
    let Some(mut state) = source.next().await else {
        return Ok(());
    };
    loop {
        let again = match apply(state.clone()).await {
            Ok(problems) => {
                run.ready();
                for new in problems.iter().filter(|new| !said.contains(*new)) {
                    tracing::warn!("{new}");
                }
                said = problems;
                (!said.is_empty()).then_some(LATER)
            }
            Err(NetworkError::Removed) => return Err(NetworkError::Removed.to_string()),
            Err(why) => {
                let why = format!("the last state is not in force: {why}");
                if said.first() != Some(&why) {
                    tracing::error!("{why}");
                }
                run.not_ready(&why);
                said = vec![why];
                Some(AGAIN)
            }
        };
        tokio::select! {
            told = source.next() => match told {
                Some(told) => state = told,
                None => return Ok(()),
            },
            () = tokio::time::sleep(again.unwrap_or_default()), if again.is_some() => {}
        }
    }
}

/// Waits until a state is another one than the last.
struct Teller<T> {
    stop: CancellationToken,
    news: Arc<Notify>,
    last: Option<T>,
    /// The watches end with it.
    _tasks: JoinSet<()>,
}

impl<T: Clone + PartialEq> Teller<T> {
    async fn next(&mut self, state: impl Fn() -> Option<T>) -> Option<T> {
        loop {
            if let Some(state) = state().filter(|state| self.last.as_ref() != Some(state)) {
                self.last = Some(state.clone());
                return Some(state);
            }
            tokio::select! {
                () = self.news.notified() => tokio::time::sleep(TOGETHER).await,
                () = self.stop.cancelled() => return None,
            }
        }
    }
}

// ── policies ────────────────────────────────────────────────────────────────

pub struct Policies {
    namespaces: Known<NamespaceInfo>,
    pods: Known<PodInfo>,
    policies: Known<NetworkPolicy>,
    teller: Teller<ClusterState>,
}

impl Policies {
    pub fn new(client: &Client, run: &Run) -> Self {
        let (mut tasks, news) = (JoinSet::new(), Arc::new(Notify::new()));
        Self {
            namespaces: Known::follow(&mut tasks, client, &news, namespace_of),
            pods: Known::follow(&mut tasks, client, &news, pod_of),
            policies: Known::follow(&mut tasks, client, &news, policy_of),
            teller: Teller {
                stop: run.stop.clone(),
                news,
                last: None,
                _tasks: tasks,
            },
        }
    }
}

impl Source for Policies {
    type State = ClusterState;

    async fn next(&mut self) -> Option<ClusterState> {
        let (namespaces, pods, policies) = (&self.namespaces, &self.pods, &self.policies);
        let state = || {
            Some(ClusterState {
                namespaces: namespaces.all()?,
                pods: pods.all()?,
                policies: policies.all()?,
            })
        };
        self.teller.next(state).await
    }
}

fn namespace_of(namespace: &Namespace) -> NamespaceInfo {
    NamespaceInfo {
        name: namespace.metadata.name.clone().unwrap_or_default(),
        labels: namespace.metadata.labels.clone().unwrap_or_default(),
    }
}

fn pod_of(pod: &Pod) -> PodInfo {
    let meta = &pod.metadata;
    let spec = pod.spec.as_ref();
    let status = pod.status.as_ref();
    let init = spec.iter().flat_map(|s| s.init_containers.iter().flatten());
    let containers = init.chain(spec.iter().flat_map(|s| &s.containers));
    let ports = containers.flat_map(|container| container.ports.iter().flatten());
    let ports = ports.filter_map(|port| {
        Some(ContainerPort {
            name: port.name.clone(),
            container_port: u16::try_from(port.container_port).ok()?,
            protocol: match port.protocol.as_deref() {
                None | Some("TCP") => Some(Protocol::Tcp),
                Some("UDP") => Some(Protocol::Udp),
                Some("SCTP") => Some(Protocol::Sctp),
                Some(_) => return None,
            },
        })
    });
    let ips = status.iter().flat_map(|s| s.pod_ips.iter().flatten());
    let phase = status.and_then(|status| status.phase.as_deref());
    PodInfo {
        namespace: meta.namespace.clone().unwrap_or_default(),
        name: meta.name.clone().unwrap_or_default(),
        labels: meta.labels.clone().unwrap_or_default(),
        ips: ips.filter_map(|ip| ip.ip.parse().ok()).collect(),
        ports: ports.collect(),
        host_network: spec.and_then(|s| s.host_network) == Some(true),
        finished: matches!(phase, Some("Succeeded" | "Failed")),
    }
}

/// A policy in the form of the network. One that cannot be read closes the pods
/// it names, or all of its namespace, rather than being left out.
fn policy_of(policy: &Policy) -> NetworkPolicy {
    let metadata = PolicyName {
        namespace: policy.metadata.namespace.clone().unwrap_or_default(),
        name: policy.metadata.name.clone().unwrap_or_default(),
    };
    let json = serde_json::to_value(&policy.spec).unwrap_or_default();
    let spec = serde_json::from_value::<Option<NetworkPolicySpec>>(json.clone());
    let spec = spec.map(Option::unwrap_or_default).unwrap_or_else(|e| {
        let PolicyName { namespace, name } = &metadata;
        tracing::warn!("the network policy {namespace}/{name} lets nothing through: {e}");
        let pods = serde_json::from_value::<LabelSelector>(json["podSelector"].clone());
        NetworkPolicySpec {
            pod_selector: pods.unwrap_or_default(),
            policy_types: vec!["Ingress".into(), "Egress".into()],
            ..Default::default()
        }
    });
    NetworkPolicy { metadata, spec }
}

// ── nodes ───────────────────────────────────────────────────────────────────

pub struct Nodes {
    own: String,
    nodes: Known<Option<NodeInfo>>,
    teller: Teller<ClusterNodes>,
}

impl Nodes {
    pub fn new(client: &Client, own: &str, run: &Run) -> Self {
        let (mut tasks, news) = (JoinSet::new(), Arc::new(Notify::new()));
        Self {
            own: own.into(),
            nodes: Known::follow(&mut tasks, client, &news, node_of),
            teller: Teller {
                stop: run.stop.clone(),
                news,
                last: None,
                _tasks: tasks,
            },
        }
    }
}

impl Source for Nodes {
    type State = ClusterNodes;

    async fn next(&mut self) -> Option<ClusterNodes> {
        let (own, nodes) = (&self.own, &self.nodes);
        let state = || {
            Some(ClusterNodes {
                own: own.clone(),
                nodes: nodes.all()?.into_iter().flatten().collect(),
            })
        };
        self.teller.next(state).await
    }
}

/// `None` for a node that has no range or no address yet: there is no way to
/// its pods.
fn node_of(node: &Node) -> Option<NodeInfo> {
    let pod_cidrs = super::network::ranges_of(node).unwrap_or_default();
    let status = node.status.as_ref();
    let addresses = status.iter().flat_map(|s| s.addresses.iter().flatten());
    let addresses = addresses.filter(|address| address.type_ == "InternalIP");
    let addresses: Vec<_> = addresses.filter_map(|a| a.address.parse().ok()).collect();
    (!pod_cidrs.is_empty() && !addresses.is_empty()).then(|| NodeInfo {
        name: node.metadata.name.clone().unwrap_or_default(),
        pod_cidrs,
        addresses,
        // The network does not encrypt yet when this program runs it.
        public_key: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn read<T: DeserializeOwned>(value: serde_json::Value) -> T {
        serde_json::from_value(value).unwrap()
    }

    struct Told(tokio::sync::mpsc::UnboundedReceiver<u32>);

    impl Source for Told {
        type State = u32;
        async fn next(&mut self) -> Option<u32> {
            self.0.recv().await
        }
    }

    async fn until(what: &str, done: impl Fn() -> bool) {
        for _ in 0..500 {
            if done() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("never: {what}");
    }

    /// Ready means that the last state is in force, and not an older one.
    #[tokio::test]
    async fn a_state_that_cannot_be_loaded_is_not_ready() {
        let board = crate::parts::Board::default();
        let mut parts = crate::parts::Parts::new(board.clone());
        let (tell, told) = tokio::sync::mpsc::unbounded_channel();
        let told = Arc::new(Mutex::new(Some(Told(told))));
        // It takes states below 10, and any when there is room.
        let has_room = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let in_force = Arc::new(Mutex::new(0));
        let (room, now) = (has_room.clone(), in_force.clone());
        parts.begin("policies", move |run| {
            let source = lock(&told).take().unwrap();
            let (room, now) = (room.clone(), now.clone());
            keep_in_force(source, run, move |state| {
                let is_taken = state < 10 || room.load(std::sync::atomic::Ordering::SeqCst);
                if is_taken {
                    *lock(&now) = state;
                }
                let why = NetworkError::Internal("the disk has no room".into());
                std::future::ready(if is_taken { Ok(Vec::new()) } else { Err(why) })
            })
        });
        let state = || board.all()[0].state.clone();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!board.is_ready(), "nothing was told yet");
        tell.send(1).unwrap();
        until("the first is in force", || board.is_ready()).await;
        tell.send(11).unwrap();
        until("it is said", || !board.is_ready()).await;
        assert!(state().why().contains("no room"), "{:?}", state());
        assert_eq!(*lock(&in_force), 1);
        // It is tried again without anything new.
        has_room.store(true, std::sync::atomic::Ordering::SeqCst);
        until("the second is in force", || board.is_ready()).await;
        assert_eq!(*lock(&in_force), 11);
        // One that is newer takes the place of one that cannot be loaded.
        has_room.store(false, std::sync::atomic::Ordering::SeqCst);
        tell.send(12).unwrap();
        until("it is said again", || !board.is_ready()).await;
        tell.send(3).unwrap();
        until("the newest is in force", || board.is_ready()).await;
        assert_eq!(*lock(&in_force), 3);
        parts.stop().await;
    }

    #[test]
    fn a_pod_is_known_by_its_labels_addresses_and_ports() {
        let pod = pod_of(&read(json!({
            "metadata": {"namespace": "shop", "name": "web", "labels": {"app": "web"}},
            "spec": {"containers": [{"name": "a", "ports": [
                {"name": "http", "containerPort": 80}, {"containerPort": 53, "protocol": "UDP"}
            ]}]},
            "status": {"phase": "Running", "podIPs": [{"ip": "10.42.0.2"}, {"ip": "fd42::2"}]}
        })));
        assert_eq!((pod.labels["app"].as_str(), pod.ips.len()), ("web", 2));
        assert_eq!((pod.host_network, pod.finished), (false, false));
        let ports: Vec<_> = pod
            .ports
            .iter()
            .map(|p| (p.container_port, p.protocol))
            .collect();
        assert_eq!(
            ports,
            [(80, Some(Protocol::Tcp)), (53, Some(Protocol::Udp))]
        );
        assert_eq!(pod.ports[0].name.as_deref(), Some("http"));
        let done = json!({"spec": {"containers": [], "hostNetwork": true}, "status": {"phase": "Failed"}, "metadata": {}});
        let done = pod_of(&read(done));
        assert!(done.finished && done.host_network);
    }

    #[test]
    fn a_policy_is_what_was_written() {
        let policy = policy_of(&read(json!({
            "metadata": {"namespace": "shop", "name": "web"},
            "spec": {
                "podSelector": {"matchLabels": {"app": "web"}},
                "policyTypes": ["Ingress"],
                "ingress": [{
                    "from": [{"ipBlock": {"cidr": "192.0.2.0/24", "except": ["192.0.2.7/32"]}}],
                    "ports": [{"port": "http"}, {"port": 8000, "endPort": 8010, "protocol": "TCP"}]
                }]
            }
        })));
        assert_eq!(policy.metadata.name, "web");
        assert_eq!(policy.spec.ingress[0].ports.len(), 2);
        let block = policy.spec.ingress[0].from[0].ip_block.as_ref().unwrap();
        assert_eq!(block.except, ["192.0.2.7/32"]);
    }

    #[test]
    fn a_policy_nobody_can_read_closes_its_pods() {
        let policy = policy_of(&read(json!({
            "metadata": {"namespace": "shop", "name": "web"},
            "spec": {
                "podSelector": {"matchLabels": {"app": "web"}},
                "ingress": [{"ports": [{"port": 80, "protocol": "ICMP"}]}]
            }
        })));
        assert_eq!(policy.spec.policy_types, ["Ingress", "Egress"]);
        assert!(policy.spec.ingress.is_empty() && policy.spec.egress.is_empty());
        let json = serde_json::to_value(&policy.spec.pod_selector).unwrap();
        assert_eq!(json["matchLabels"]["app"], "web");
    }

    #[test]
    fn a_node_counts_when_it_has_a_range_and_an_address() {
        let node = |cidr, kind| {
            node_of(&read(json!({
                "metadata": {"name": "two"}, "spec": {"podCIDR": cidr},
                "status": {"addresses": [{"type": kind, "address": "192.0.2.11"}]}
            })))
        };
        let two = node(json!("10.42.1.0/24"), "InternalIP").unwrap();
        assert_eq!((two.name.as_str(), two.pod_cidrs.len()), ("two", 1));
        assert!(node(json!("10.42.1.0/24"), "Hostname").is_none());
        assert!(node(json!(null), "InternalIP").is_none());
    }
}
