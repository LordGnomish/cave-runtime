// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The health port of services with a node-local policy: a balancer asks
//! there whether this node has an endpoint (pkg/proxy/healthcheck).

use super::cluster::Key;
use super::config::ServiceRulesConfig;
use super::flows::addresses_of_node;
use super::http::{Answer, Room, serve};
use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::net::TcpListener;
use tokio::task::JoinSet;
use tracing::warn;

struct Port {
    number: u16,
    count: Arc<AtomicUsize>,
    /// The servers end when this goes away.
    servers: JoinSet<()>,
    sockets: usize,
}

pub(super) struct HealthPorts {
    /// For the connections to all of them.
    room: Arc<Room>,
    open: BTreeMap<Key, Port>,
    /// Services whose port could not be opened, so that it is said once.
    failed: BTreeMap<Key, u16>,
}

impl HealthPorts {
    pub(super) fn new(config: &ServiceRulesConfig) -> Self {
        Self {
            // A balancer can ask all ports at the same moment.
            room: Room::new(config.health_sockets),
            open: BTreeMap::new(),
            failed: BTreeMap::new(),
        }
    }

    /// Opens and closes ports, and tells the open ones their numbers of
    /// endpoints. A port that is taken is tried again the next time.
    pub(super) async fn set(
        &mut self,
        wanted: &BTreeMap<Key, (u16, usize)>,
        config: &ServiceRulesConfig,
    ) {
        let is_wanted = |key: &Key, number: u16| wanted.get(key).is_some_and(|w| w.0 == number);
        // One whose server ended is opened again.
        self.open.retain(|key, port| {
            is_wanted(key, port.number) && port.servers.try_join_next().is_none()
        });
        self.failed.retain(|key, number| is_wanted(key, *number));
        let addresses = addresses(config);
        let mut new = Vec::new();
        let mut before = BTreeMap::new();
        for (key, (number, count)) in wanted {
            let turn = before.entry(&key.0).or_insert(0);
            *turn += 1;
            match self.open.get(key) {
                Some(port) => port.count.store(*count, Ordering::Relaxed),
                None => new.push((*turn, key, number, count)),
            }
        }
        // One of each namespace, then the second of each, and so on.
        new.sort();
        for (_, key, number, count) in new {
            // Those that are open stay so when there are more.
            let port = match self.has_room(&key.0, addresses.len(), config) {
                true => open(key, *number, *count, &addresses, &self.room).await,
                false => Err(std::io::Error::other("too many health ports are open")),
            };
            match port {
                Ok(port) => {
                    self.failed.remove(key);
                    self.open.insert(key.clone(), port);
                }
                Err(error) => {
                    if self.failed.insert(key.clone(), *number).is_none() {
                        warn!(service = ?key, port = number, %error, "cannot open the health port");
                    }
                }
            }
        }
    }

    /// Whether a service of the namespace can have so many sockets more.
    fn has_room(&self, namespace: &str, more: usize, config: &ServiceRulesConfig) -> bool {
        let (mut all, mut own) = (more, more);
        for (key, port) in &self.open {
            all += port.sockets;
            own += if key.0 == namespace { port.sockets } else { 0 };
        }
        all <= config.health_sockets && own <= config.health_sockets / 2
    }

    pub(super) async fn close(&mut self) {
        for port in self.open.values_mut() {
            port.servers.shutdown().await;
        }
        self.open.clear();
    }

    pub(super) fn has_failed(&self) -> bool {
        !self.failed.is_empty()
    }
}

/// The addresses for which a health port has a socket each. The unspecified
/// one is for all.
fn addresses(config: &ServiceRulesConfig) -> Vec<IpAddr> {
    let only = &config.node_port_addresses;
    if only.is_empty() {
        return vec![Ipv6Addr::UNSPECIFIED.into()];
    }
    let is_wanted = |ip: &IpAddr| only.iter().any(|net| net.contains(ip));
    addresses_of_node().into_iter().filter(is_wanted).collect()
}

async fn open(
    key: &Key,
    number: u16,
    count: usize,
    addresses: &[IpAddr],
    room: &Arc<Room>,
) -> std::io::Result<Port> {
    let mut listeners = Vec::new();
    for ip in addresses {
        // One socket for both families where there are two.
        listeners.push(match TcpListener::bind((*ip, number)).await {
            Err(e) if ip.is_unspecified() && e.kind() != std::io::ErrorKind::AddrInUse => {
                TcpListener::bind((Ipv4Addr::UNSPECIFIED, number)).await?
            }
            other => other?,
        });
    }
    let sockets = listeners.len();
    let count = Arc::new(AtomicUsize::new(count));
    let mut servers = JoinSet::new();
    for listener in listeners {
        let (key, count) = (key.clone(), Arc::clone(&count));
        let answer = move |_: &str| answer(&key, count.load(Ordering::Relaxed));
        servers.spawn(serve(listener, Arc::clone(room), answer));
    }
    Ok(Port {
        number,
        count,
        servers,
        sockets,
    })
}

/// The answer of `ServeHTTP` in service_health.go. The names are those of
/// Kubernetes, so there is nothing in them that JSON would mind.
fn answer((namespace, name): &Key, count: usize) -> Answer {
    let status = if count == 0 { 503 } else { 200 };
    let body = format!(
        r#"{{"service":{{"namespace":"{namespace}","name":"{name}"}},"localEndpoints":{count},"serviceProxyHealthy":true}}"#
    );
    let head = format!(
        "Content-Type: application/json\r\nX-Content-Type-Options: nosniff\r\n\
         X-Load-Balancing-Endpoint-Weight: {count}\r\n"
    );
    (status, head, body)
}

#[cfg(test)]
mod tests {
    use super::*;

    type Wanted = BTreeMap<Key, (u16, usize)>;

    /// Services by namespace, with ports that were free a moment ago.
    fn wanted(namespaces: &[(&str, usize)]) -> Wanted {
        let keys = namespaces.iter().flat_map(|(namespace, count)| {
            (0..*count).map(|i| (namespace.to_string(), format!("s{i:04}")))
        });
        let with_port = keys.map(|key| {
            let listener = std::net::TcpListener::bind("0.0.0.0:0").unwrap();
            (key, listener)
        });
        let all: Vec<_> = with_port.collect();
        let number = |l: &std::net::TcpListener| l.local_addr().unwrap().port();
        all.iter()
            .map(|(key, l)| (key.clone(), (number(l), 1)))
            .collect()
    }

    fn open_in(ports: &HealthPorts, namespace: &str) -> usize {
        ports.open.keys().filter(|key| key.0 == namespace).count()
    }

    #[tokio::test]
    async fn there_are_only_so_many_ports() {
        let mut config = ServiceRulesConfig::new("node-a");
        config.health_sockets = 20;
        let all = wanted(&[("a", 15), ("b", 15)]);
        let mut some = all.clone();
        let (first, port) = some.pop_first().unwrap();
        let mut ports = HealthPorts::new(&config);
        ports.set(&some, &config).await;
        let open: Vec<Key> = ports.open.keys().cloned().collect();
        assert_eq!(open.len(), 20);
        // A new one does not take the place of one that is open.
        some.insert(first, port);
        ports.set(&some, &config).await;
        assert_eq!(ports.open.keys().cloned().collect::<Vec<_>>(), open);
        assert!(ports.has_failed());
        ports.close().await;
    }

    /// No namespace has all, wherever its name comes in the alphabet.
    #[tokio::test]
    async fn every_namespace_has_a_part_of_the_ports() {
        let mut config = ServiceRulesConfig::new("node-a");
        config.health_sockets = 20;
        let mut ports = HealthPorts::new(&config);
        ports.set(&wanted(&[("a", 30)]), &config).await;
        assert_eq!(open_in(&ports, "a"), 10);
        ports.close().await;
        let all = wanted(&[("a", 30), ("b", 30), ("c", 4)]);
        ports.set(&all, &config).await;
        let open = ["a", "b", "c"].map(|namespace| open_in(&ports, namespace));
        assert_eq!(open, [8, 8, 4]);
        ports.close().await;
    }

    /// A port on two addresses is two open files.
    #[tokio::test]
    async fn every_socket_counts() {
        let room = Room::new(1);
        let key = ("shop".to_string(), "web".to_string());
        let number = wanted(&[("shop", 1)]).values().next().unwrap().0;
        let two = ["127.0.0.1", "127.0.0.2"].map(|ip| ip.parse().unwrap());
        let port = open(&key, number, 1, &two, &room).await.unwrap();
        assert_eq!(port.sockets, 2);
        let mut config = ServiceRulesConfig::new("node-a");
        config.health_sockets = 5;
        let mut ports = HealthPorts::new(&config);
        ports.open.insert(key, port);
        assert!(!ports.has_room("shop", 1, &config));
        assert!(ports.has_room("other", 2, &config));
        config.health_sockets = 3;
        assert!(!ports.has_room("other", 2, &config));
        ports.close().await;
    }
}
