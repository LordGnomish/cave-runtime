// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! A cluster in memory: what a kubelet reads from the apiserver and writes
//! there.

#![allow(dead_code)]

use async_trait::async_trait;
use cave_kubelet::node::cluster::{Cluster, Lookup, Token, TokenWish};
use chrono::{Duration, Utc};
use k8s_openapi::api::core::v1::{ConfigMap, Pod, Secret, Service};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::Mutex;

#[derive(Default)]
struct Inner {
    config_maps: BTreeMap<String, ConfigMap>,
    secrets: BTreeMap<String, Secret>,
    services: Vec<Service>,
    pods: BTreeMap<String, Value>,
    events: Vec<(String, String)>,
    version: u64,
    tokens: u32,
    tokens_are_old: bool,
    away: bool,
}

/// Names are those in the namespace `shop`, where the pods of the tests are.
#[derive(Default)]
pub struct TestCluster(Mutex<Inner>);

impl TestCluster {
    fn inner(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.0.lock().unwrap()
    }

    pub fn config_map(&self, name: &str, data: Value) {
        let made = json!({"metadata": {"name": name}, "data": data});
        let made = serde_json::from_value(made).unwrap();
        self.inner().config_maps.insert(name.into(), made);
    }

    pub fn secret(&self, name: &str, kind: &str, data: &[(&str, &[u8])]) {
        let data = data.iter().map(|(key, value)| {
            let value = k8s_openapi::ByteString(value.to_vec());
            (key.to_string(), value)
        });
        let made = Secret {
            type_: Some(kind.into()),
            data: Some(data.collect()),
            ..Default::default()
        };
        self.inner().secrets.insert(name.into(), made);
    }

    pub fn service(&self, namespace: &str, name: &str, ip: &str, ports: &[(Option<&str>, i32)]) {
        let ports: Vec<Value> = ports
            .iter()
            .map(|(name, port)| json!({"name": name, "port": port, "protocol": "TCP"}))
            .collect();
        let made = json!({
            "metadata": {"name": name, "namespace": namespace},
            "spec": {"clusterIP": ip, "ports": ports}
        });
        let made = serde_json::from_value(made).unwrap();
        self.inner().services.push(made);
    }

    /// Nobody answers any more, or again.
    pub fn set_away(&self, away: bool) {
        self.inner().away = away;
    }

    pub fn let_tokens_be_old(&self) {
        self.inner().tokens_are_old = true;
    }

    pub fn put_pod(&self, pod: &Pod) {
        let mut inner = self.inner();
        inner.version += 1;
        let mut value = serde_json::to_value(pod).unwrap();
        value["metadata"]["resourceVersion"] = json!(inner.version.to_string());
        let name = pod.metadata.name.clone().unwrap();
        inner.pods.insert(name, value);
    }

    pub fn pod(&self, name: &str) -> Option<Value> {
        self.inner().pods.get(name).cloned()
    }

    /// The reasons of the events so far.
    pub fn events(&self) -> Vec<(String, String)> {
        self.inner().events.clone()
    }

    fn here(&self) -> Result<std::sync::MutexGuard<'_, Inner>, String> {
        let inner = self.inner();
        match inner.away {
            true => Err("nobody answers".into()),
            false => Ok(inner),
        }
    }
}

fn found<T: Clone>(what: &str, name: &str, found: Option<&T>) -> Result<Lookup<T>, String> {
    Ok(match found {
        Some(found) => Lookup::Found(found.clone()),
        None => Lookup::Missing(format!("{what} {name:?} not found")),
    })
}

#[async_trait]
impl Cluster for TestCluster {
    async fn config_map(&self, _: &str, name: &str) -> Result<Lookup<ConfigMap>, String> {
        found("configmap", name, self.here()?.config_maps.get(name))
    }

    async fn secret(&self, _: &str, name: &str) -> Result<Lookup<Secret>, String> {
        found("secret", name, self.here()?.secrets.get(name))
    }

    async fn services(&self, namespace: &str) -> Result<Vec<Service>, String> {
        let inner = self.here()?;
        let of = |s: &&Service| s.metadata.namespace.as_deref() == Some(namespace);
        Ok(inner.services.iter().filter(of).cloned().collect())
    }

    async fn token(&self, wish: &TokenWish) -> Result<Token, String> {
        let mut inner = self.here()?;
        inner.tokens += 1;
        let (number, TokenWish { pod_uid, .. }) = (inner.tokens, wish);
        let now = Utc::now();
        let issued = match inner.tokens_are_old {
            true => now - Duration::seconds(wish.seconds * 9 / 10),
            false => now,
        };
        let (namespace, account) = (&wish.namespace, &wish.account);
        Ok(Token {
            text: format!("token {number} for {namespace}/{account} of {pod_uid}"),
            issued_at: issued,
            expires_at: issued + Duration::seconds(wish.seconds),
        })
    }

    async fn get_pod(&self, _: &str, name: &str) -> Result<Option<Value>, String> {
        Ok(self.here()?.pods.get(name).cloned())
    }

    async fn patch_status(&self, _: &str, name: &str, patch: &Value) -> Result<bool, String> {
        let mut inner = self.here()?;
        inner.version += 1;
        let version = inner.version.to_string();
        let Some(pod) = inner.pods.get_mut(name) else {
            return Ok(false);
        };
        if pod["metadata"]["resourceVersion"] != patch["metadata"]["resourceVersion"] {
            return Ok(false);
        }
        for (key, value) in patch["status"].as_object().unwrap() {
            pod["status"][key] = value.clone();
        }
        pod["metadata"]["resourceVersion"] = json!(version);
        Ok(true)
    }

    async fn delete_pod(&self, _: &str, name: &str, uid: &str) -> Result<(), String> {
        let mut inner = self.here()?;
        if inner
            .pods
            .get(name)
            .is_some_and(|pod| pod["metadata"]["uid"] == uid)
        {
            inner.pods.remove(name);
        }
        Ok(())
    }

    async fn event(&self, _: &Pod, _: bool, reason: &str, message: &str) {
        let event = (reason.to_string(), message.to_string());
        self.inner().events.push(event);
    }
}
