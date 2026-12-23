// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The health port of services with a node-local policy: a balancer asks
//! there whether this node has an endpoint (pkg/proxy/healthcheck).

use super::cluster::Key;
use super::config::ServiceRulesConfig;
use super::flows::addresses_of_node;
use super::http::{Answer, ROOM, serve};
use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::net::TcpListener;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tracing::warn;

struct Port {
    number: u16,
    count: Arc<AtomicUsize>,
    /// The servers end when this goes away.
    servers: JoinSet<()>,
}

pub(super) struct HealthPorts {
    /// For the connections to all of them.
    room: Arc<Semaphore>,
    open: BTreeMap<Key, Port>,
    /// Services whose port could not be opened, so that it is said once.
    failed: BTreeMap<Key, u16>,
}

impl HealthPorts {
    pub(super) fn new() -> Self {
        Self {
            room: Arc::new(Semaphore::new(ROOM)),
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
        for (key, (number, count)) in wanted {
            if let Some(port) = self.open.get(key) {
                port.count.store(*count, Ordering::Relaxed);
                continue;
            }
            match open(key, *number, *count, config, &self.room).await {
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

async fn open(
    key: &Key,
    number: u16,
    count: usize,
    config: &ServiceRulesConfig,
    room: &Arc<Semaphore>,
) -> std::io::Result<Port> {
    let only = &config.node_port_addresses;
    let mut listeners = Vec::new();
    if only.is_empty() {
        // One socket for both families where there are two.
        let any: IpAddr = Ipv6Addr::UNSPECIFIED.into();
        let listener = match TcpListener::bind((any, number)).await {
            Err(e) if e.kind() != std::io::ErrorKind::AddrInUse => {
                TcpListener::bind((Ipv4Addr::UNSPECIFIED, number)).await
            }
            other => other,
        };
        listeners.push(listener?);
    }
    for ip in addresses_of_node() {
        if only.iter().any(|net| net.contains(&ip)) {
            listeners.push(TcpListener::bind((ip, number)).await?);
        }
    }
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
