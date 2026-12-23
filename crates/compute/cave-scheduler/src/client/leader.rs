// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Leader election with a Lease, as `client-go/tools/leaderelection` does it.
//!
//! A candidate never compares its clock with the clock of another: it looks
//! when *it* saw the lease change last and takes it when that is longer ago
//! than the duration in the lease. The leader renews every `retry_period`;
//! when it has not managed to for `renew_deadline`, which is shorter than the
//! lease, it closes its [`WriteGate`] and has lost.

use super::gate::WriteGate;
use k8s_openapi::api::coordination::v1::{Lease, LeaseSpec};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::MicroTime;
use k8s_openapi::jiff::Timestamp;
use kube::api::{ObjectMeta, PostParams};
use kube::{Api, Client};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

#[derive(Clone, Debug)]
pub struct LeaderConfig {
    pub namespace: String,
    pub name: String,
    /// Who this is, different for every process.
    pub identity: String,
    pub lease_duration: Duration,
    pub renew_deadline: Duration,
    pub retry_period: Duration,
}

impl LeaderConfig {
    /// The lease `name` in `kube-system` with the times of upstream: 15, 10
    /// and 2 seconds.
    pub fn named(name: &str) -> Self {
        LeaderConfig {
            namespace: "kube-system".into(),
            name: name.into(),
            identity: identity(),
            lease_duration: Duration::from_secs(15),
            renew_deadline: Duration::from_secs(10),
            retry_period: Duration::from_secs(2),
        }
    }
}

/// The name of the host and a random part.
pub fn identity() -> String {
    let host = std::env::var("HOSTNAME")
        .ok()
        .or_else(|| std::fs::read_to_string("/etc/hostname").ok())
        .map(|h| h.trim().to_string())
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| "cave".into());
    format!("{host}_{}", uuid::Uuid::new_v4())
}

#[derive(Default)]
struct Observed {
    lease: Option<Lease>,
    at: Option<Instant>,
}

#[derive(Clone)]
pub struct LeaderElector {
    api: Api<Lease>,
    config: LeaderConfig,
    observed: Arc<Mutex<Observed>>,
}

impl LeaderElector {
    pub fn new(client: Client, config: LeaderConfig) -> Self {
        LeaderElector {
            api: Api::namespaced(client, &config.namespace),
            config,
            observed: Arc::default(),
        }
    }

    /// Waits until this program leads. The gate it returns closes when the
    /// lease is lost. `None` when `stop` came first.
    pub async fn acquire(&self, stop: &CancellationToken) -> Option<WriteGate> {
        loop {
            let asked = Instant::now();
            let got = tokio::select! {
                _ = stop.cancelled() => return None,
                r = tokio::time::timeout(self.config.renew_deadline, self.try_once()) => r,
            };
            match got {
                Ok(Ok(true)) => {
                    let gate = WriteGate::open_until(asked + self.config.renew_deadline);
                    let (me, g) = (self.clone(), gate.clone());
                    tokio::spawn(async move { me.renew(g).await });
                    return Some(gate);
                }
                Ok(Ok(false)) => {}
                Ok(Err(e)) => tracing::debug!(error = %e, "no answer about the lease"),
                Err(_) => tracing::debug!("no answer about the lease in time"),
            }
            // Up to 2.2 times the period, so that candidates do not run in step.
            let pause = self
                .config
                .retry_period
                .mul_f64(1.0 + 1.2 * rand::random::<f64>());
            tokio::select! {
                _ = stop.cancelled() => return None,
                _ = tokio::time::sleep(pause) => {}
            }
        }
    }

    async fn renew(&self, gate: WriteGate) {
        let mut deadline = Instant::now() + self.config.renew_deadline;
        loop {
            tokio::select! {
                _ = gate.lost() => return,
                _ = tokio::time::sleep(self.config.retry_period) => {}
            }
            let asked = Instant::now();
            let answer = tokio::select! {
                _ = gate.lost() => return,
                r = tokio::time::timeout_at(deadline, self.try_once()) => r,
            };
            match answer {
                Ok(Ok(true)) => {
                    deadline = asked + self.config.renew_deadline;
                    gate.extend(deadline);
                }
                Ok(Ok(false)) => break,
                Ok(Err(e)) => tracing::warn!(error = %e, "the lease was not renewed"),
                Err(_) => break,
            }
            if Instant::now() >= deadline {
                break;
            }
        }
        tracing::error!(lease = %self.config.name, "the lease is lost");
        gate.close();
    }

    /// Takes or renews the lease. `false` when somebody else holds it.
    async fn try_once(&self) -> kube::Result<bool> {
        let me = Some(self.config.identity.as_str());
        let seconds = self.config.lease_duration.as_secs().max(1) as i32;
        let now = MicroTime(Timestamp::now());
        let mut seen = self.observed.lock().await;
        let Some(lease) = self.api.get_opt(&self.config.name).await? else {
            let new = Lease {
                metadata: ObjectMeta {
                    name: Some(self.config.name.clone()),
                    namespace: Some(self.config.namespace.clone()),
                    ..Default::default()
                },
                spec: Some(LeaseSpec {
                    holder_identity: me.map(Into::into),
                    lease_duration_seconds: Some(seconds),
                    acquire_time: Some(now.clone()),
                    renew_time: Some(now),
                    lease_transitions: Some(0),
                    ..Default::default()
                }),
            };
            return match self.api.create(&PostParams::default(), &new).await {
                Ok(l) => {
                    *seen = Observed {
                        lease: Some(l),
                        at: Some(Instant::now()),
                    };
                    Ok(true)
                }
                Err(e) if super::is_already_exists(&e) => Ok(false),
                Err(e) => Err(e),
            };
        };
        if seen.lease.as_ref().map(|l| &l.spec) != Some(&lease.spec) {
            *seen = Observed {
                lease: Some(lease.clone()),
                at: Some(Instant::now()),
            };
        }
        let old = lease.spec.clone().unwrap_or_default();
        let holder = old.holder_identity.as_deref().filter(|h| !h.is_empty());
        let mine = holder == me;
        let lasts = Duration::from_secs(old.lease_duration_seconds.unwrap_or(0).max(0) as u64);
        if !mine && holder.is_some() && seen.at.is_some_and(|t| t + lasts > Instant::now()) {
            return Ok(false);
        }
        let mut new = lease;
        let transitions = old.lease_transitions.unwrap_or(0);
        new.spec = Some(LeaseSpec {
            holder_identity: me.map(Into::into),
            lease_duration_seconds: Some(seconds),
            acquire_time: if mine {
                old.acquire_time.clone()
            } else {
                Some(now.clone())
            },
            renew_time: Some(now),
            lease_transitions: Some(if mine { transitions } else { transitions + 1 }),
            ..old
        });
        match self
            .api
            .replace(&self.config.name, &PostParams::default(), &new)
            .await
        {
            Ok(l) => {
                *seen = Observed {
                    lease: Some(l),
                    at: Some(Instant::now()),
                };
                Ok(true)
            }
            // Somebody was faster. When the lease still names this program it is
            // not lost, but it was not renewed either: the next try has the
            // newest version, and the deadline stays where it is.
            Err(e) if super::is_conflict(&e) => {
                if mine && self.still_mine().await? {
                    Err(e)
                } else {
                    Ok(false)
                }
            }
            Err(e) => Err(e),
        }
    }

    async fn still_mine(&self) -> kube::Result<bool> {
        let l = self.api.get_opt(&self.config.name).await?;
        let holder = l.and_then(|l| l.spec).and_then(|s| s.holder_identity);
        Ok(holder.as_deref() == Some(self.config.identity.as_str()))
    }

    /// Closes the gate and gives the lease back, so that the next leader does
    /// not have to wait. Call it when nothing writes any more.
    pub async fn release(&self, gate: &WriteGate) {
        let held = gate.may_write();
        gate.close();
        if !held {
            return;
        }
        let give = async {
            let _one = self.observed.lock().await;
            let Some(mut lease) = self.api.get_opt(&self.config.name).await? else {
                return Ok(());
            };
            let old = lease.spec.take().unwrap_or_default();
            if old.holder_identity.as_deref() != Some(self.config.identity.as_str()) {
                return Ok(());
            }
            let now = MicroTime(Timestamp::now());
            lease.spec = Some(LeaseSpec {
                holder_identity: Some(String::new()),
                lease_duration_seconds: Some(1),
                acquire_time: Some(now.clone()),
                renew_time: Some(now),
                ..old
            });
            self.api
                .replace(&self.config.name, &PostParams::default(), &lease)
                .await
                .map(|_| ())
        };
        match tokio::time::timeout(self.config.retry_period, give).await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => tracing::debug!(error = %e, "the lease was not given back"),
            Err(_) => tracing::debug!("the lease was not given back in time"),
        }
    }
}
