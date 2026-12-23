// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The health port of services with a node-local policy: a balancer asks
//! there whether this node has an endpoint (pkg/proxy/healthcheck).

use super::cluster::Key;
use super::config::ServiceRulesConfig;
use super::flows::addresses_of_node;
use axum::Router;
use axum::http::{HeaderName, StatusCode, header};
use axum::response::IntoResponse;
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
}

#[derive(Default)]
pub(super) struct HealthPorts {
    open: BTreeMap<Key, Port>,
    /// Services whose port could not be opened, so that it is said once.
    failed: BTreeMap<Key, u16>,
}

impl HealthPorts {
    /// Opens and closes ports, and tells the open ones their numbers of
    /// endpoints. A port that is taken is tried again the next time.
    pub(super) async fn set(
        &mut self,
        wanted: &BTreeMap<Key, (u16, usize)>,
        config: &ServiceRulesConfig,
    ) {
        let is_wanted = |key: &Key, number: u16| wanted.get(key).is_some_and(|w| w.0 == number);
        self.open.retain(|key, port| is_wanted(key, port.number));
        self.failed.retain(|key, number| is_wanted(key, *number));
        for (key, (number, count)) in wanted {
            if let Some(port) = self.open.get(key) {
                port.count.store(*count, Ordering::Relaxed);
                continue;
            }
            match open(key, *number, *count, config).await {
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
        let app = Router::new().fallback(move || {
            let answer = answer(&key, count.load(Ordering::Relaxed));
            async move { answer }
        });
        servers.spawn(async move {
            if let Err(error) = axum::serve(listener, app).await {
                warn!(%error, "a health port is closed");
            }
        });
    }
    Ok(Port {
        number,
        count,
        servers,
    })
}

/// The answer of `ServeHTTP` in service_health.go. The names are those of
/// Kubernetes, so there is nothing in them that JSON would mind.
fn answer((namespace, name): &Key, count: usize) -> impl IntoResponse + use<> {
    let status = match count {
        0 => StatusCode::SERVICE_UNAVAILABLE,
        _ => StatusCode::OK,
    };
    let body = format!(
        r#"{{"service":{{"namespace":"{namespace}","name":"{name}"}},"localEndpoints":{count},"serviceProxyHealthy":true}}"#
    );
    let weight = HeaderName::from_static("x-load-balancing-endpoint-weight");
    let headers = [
        (header::CONTENT_TYPE, "application/json".to_string()),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_string()),
        (weight, count.to_string()),
    ];
    (status, headers, body)
}
