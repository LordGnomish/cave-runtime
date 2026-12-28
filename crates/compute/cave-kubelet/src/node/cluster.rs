// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What the kubelet needs from the apiserver for a pod, and the apiserver
//! behind it.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use k8s_openapi::api::authentication::v1::{BoundObjectReference, TokenRequest, TokenRequestSpec};
use k8s_openapi::api::core::v1::{
    ConfigMap, Event, ObjectReference, Pod, Secret, Service, ServiceAccount,
};
use k8s_openapi::NamespaceResourceScope;
use kube::api::{Api, DeleteParams, DynamicObject, ListParams, Patch, PatchParams, PostParams};
use kube::api::{ApiResource, Preconditions};
use kube::{Client, Resource};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

/// What came of asking for an object.
#[derive(Debug, Clone)]
pub enum Lookup<T> {
    Found(T),
    /// The apiserver says that there is none; with a sentence that says so.
    Missing(String),
}

/// Why something that is made of objects of the cluster cannot be made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Problem {
    /// The pod wants something that is not there.
    Refused(String),
    /// Nobody answers. What was there before is still good.
    Away(String),
}

impl From<String> for Problem {
    /// Calls of [`Cluster`] fail only if nobody answers.
    fn from(why: String) -> Self {
        Self::Away(why)
    }
}

impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (Self::Refused(why) | Self::Away(why)) = self;
        f.write_str(why)
    }
}

/// A token for the service account of a pod.
#[derive(Debug, Clone)]
pub struct Token {
    pub text: String,
    pub issued_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TokenWish {
    pub namespace: String,
    pub account: String,
    pub audience: Option<String>,
    pub seconds: i64,
    pub pod_name: String,
    pub pod_uid: String,
}

/// The apiserver, as far as pods need it. An error means that it could not
/// be asked, or did not want to answer.
#[async_trait]
pub trait Cluster: Send + Sync {
    async fn config_map(&self, namespace: &str, name: &str) -> Result<Lookup<ConfigMap>, String>;
    async fn secret(&self, namespace: &str, name: &str) -> Result<Lookup<Secret>, String>;
    async fn services(&self, namespace: &str) -> Result<Vec<Service>, String>;
    async fn token(&self, wish: &TokenWish) -> Result<Token, String>;
    /// The pod with everything in it, also what this program does not know.
    async fn get_pod(&self, namespace: &str, name: &str) -> Result<Option<Value>, String>;
    /// Merge `patch` into the pod. `false` if the pod is another one by now
    /// than the one the patch was made for.
    async fn patch_status(
        &self,
        namespace: &str,
        name: &str,
        patch: &Value,
    ) -> Result<bool, String>;
    /// Take the pod away for good if it still is the one with this `uid`.
    async fn delete_pod(&self, namespace: &str, name: &str, uid: &str) -> Result<(), String>;
    async fn event(&self, pod: &Pod, is_warning: bool, reason: &str, message: &str);
}

/// How long an object that was just read is taken for the current one.
const FRESH: Duration = Duration::from_secs(5);
/// Objects nobody asked for in this time are forgotten.
const FORGOTTEN: Duration = Duration::from_secs(3600);
/// How long a pod waits for an object that may be known already, and how
/// long nobody asks again after nobody answered.
const SHORT_PATIENCE: Duration = Duration::from_secs(5);
const SILENCE: Duration = Duration::from_secs(10);
/// How long the kubelet waits for one answer.
const PATIENCE: Duration = Duration::from_secs(20);

struct Known {
    read_at: Instant,
    asked_at: Instant,
    object: Value,
}

/// The real apiserver. What was read of config maps, secrets and services is
/// kept in memory and used when the apiserver cannot be reached.
pub struct ApiCluster {
    client: Client,
    node_name: String,
    events: Mutex<HashMap<String, Told>>,
    known: Mutex<HashMap<String, Known>>,
    /// When somebody waited for an answer in vain.
    silent_since: Mutex<Option<Instant>>,
}

fn failed(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// Whether the apiserver answered, and what it said was this code.
pub(super) fn is_code(e: &kube::Error, code: u16) -> bool {
    matches!(e, kube::Error::Api(status) if status.code == code)
}

pub(super) async fn in_time<T>(
    call: impl std::future::Future<Output = Result<T, kube::Error>>,
) -> Result<Result<T, kube::Error>, String> {
    let answer = tokio::time::timeout(PATIENCE, call).await;
    answer.map_err(|_| "the apiserver does not answer".to_string())
}

impl ApiCluster {
    pub fn new(client: Client, node_name: &str) -> Arc<Self> {
        Arc::new(Self {
            node_name: node_name.into(),
            events: Mutex::default(),
            client,
            known: Mutex::default(),
            silent_since: Mutex::default(),
        })
    }

    /// Ask for something, and take what is known if nobody answers.
    async fn remembered<T: serde::Serialize + DeserializeOwned>(
        &self,
        key: String,
        ask: impl std::future::Future<Output = Result<T, kube::Error>>,
    ) -> Result<T, kube::Error> {
        let read = |value: &Value| T::deserialize(value).map_err(kube::Error::SerdeError);
        {
            let mut known = self.known.lock().await;
            known.retain(|_, known| known.asked_at.elapsed() < FORGOTTEN);
            if let Some(known) = known.get_mut(&key) {
                known.asked_at = Instant::now();
                if known.read_at.elapsed() < FRESH {
                    return read(&known.object);
                }
            }
        }
        let is_silent = {
            let since = *self.silent_since.lock().await;
            since.is_some_and(|since| since.elapsed() < SILENCE)
        };
        let answer = match is_silent {
            true => Err("the apiserver does not answer".to_string()),
            false => match tokio::time::timeout(SHORT_PATIENCE, ask).await {
                Ok(answer) => {
                    *self.silent_since.lock().await = None;
                    Ok(answer)
                }
                Err(_) => {
                    *self.silent_since.lock().await = Some(Instant::now());
                    Err("the apiserver does not answer".to_string())
                }
            },
        };
        match answer {
            Ok(Ok(object)) => {
                let now = Instant::now();
                let known = Known {
                    read_at: now,
                    asked_at: now,
                    object: serde_json::to_value(&object).map_err(kube::Error::SerdeError)?,
                };
                self.known.lock().await.insert(key, known);
                Ok(object)
            }
            // It answered: that counts, also when it is a refusal.
            Ok(Err(e @ kube::Error::Api(_))) if !is_unavailable(&e) => {
                self.known.lock().await.remove(&key);
                Err(e)
            }
            other => {
                if let Some(known) = self.known.lock().await.get(&key) {
                    tracing::warn!("{key} is taken as it was: the apiserver cannot be asked");
                    return read(&known.object);
                }
                match other {
                    Ok(Err(e)) => Err(e),
                    Ok(Ok(object)) => Ok(object),
                    Err(why) => Err(kube::Error::Service(why.into())),
                }
            }
        }
    }

    async fn look_up<T>(&self, what: &str, namespace: &str, name: &str) -> Result<Lookup<T>, String>
    where
        T: Resource<Scope = NamespaceResourceScope, DynamicType = ()>,
        T: Clone + std::fmt::Debug + serde::Serialize + DeserializeOwned,
    {
        let api: Api<T> = Api::namespaced(self.client.clone(), namespace);
        let key = format!("{what} {namespace}/{name}");
        match self.remembered(key, api.get(name)).await {
            Ok(found) => Ok(Lookup::Found(found)),
            Err(e) if is_code(&e, 404) => Ok(Lookup::Missing(format!("{what} {name:?} not found"))),
            Err(e) => Err(failed(e)),
        }
    }

    fn pods(&self, namespace: &str) -> Api<DynamicObject> {
        let pod = ApiResource::erase::<Pod>(&());
        Api::namespaced_with(self.client.clone(), namespace, &pod)
    }
}

/// Answers that say that the apiserver cannot do anything just now.
fn is_unavailable(e: &kube::Error) -> bool {
    matches!(e, kube::Error::Api(status) if status.code >= 500 || status.code == 429)
}

#[async_trait]
impl Cluster for ApiCluster {
    async fn config_map(&self, namespace: &str, name: &str) -> Result<Lookup<ConfigMap>, String> {
        self.look_up("configmap", namespace, name).await
    }

    async fn secret(&self, namespace: &str, name: &str) -> Result<Lookup<Secret>, String> {
        self.look_up("secret", namespace, name).await
    }

    async fn services(&self, namespace: &str) -> Result<Vec<Service>, String> {
        let api: Api<Service> = Api::namespaced(self.client.clone(), namespace);
        let list = async { Ok(api.list(&ListParams::default()).await?.items) };
        let key = format!("services in {namespace}");
        self.remembered(key, list).await.map_err(failed)
    }

    async fn token(&self, wish: &TokenWish) -> Result<Token, String> {
        let api: Api<ServiceAccount> = Api::namespaced(self.client.clone(), &wish.namespace);
        let request = TokenRequest {
            spec: Some(TokenRequestSpec {
                attestations: None,
                audiences: wish.audience.clone().map(|audience| vec![audience]),
                expiration_seconds: Some(wish.seconds),
                bound_object_ref: Some(BoundObjectReference {
                    api_version: Some("v1".into()),
                    kind: Some("Pod".into()),
                    name: Some(wish.pod_name.clone()),
                    uid: Some(wish.pod_uid.clone()),
                }),
            }),
            ..Default::default()
        };
        let params = PostParams::default();
        let issued_at = Utc::now();
        let made = in_time(api.create_token_request(&wish.account, &params, &request)).await?;
        let status = made.map_err(failed)?.status.unwrap_or_default();
        let text = status.token.filter(|token| !token.is_empty());
        let expires = status.expiration_timestamp;
        let expires = expires.and_then(|at| DateTime::from_timestamp(at.0.as_second(), 0));
        Ok(Token {
            text: text.ok_or("the apiserver gave no token")?,
            issued_at,
            expires_at: expires.unwrap_or(issued_at),
        })
    }

    async fn get_pod(&self, namespace: &str, name: &str) -> Result<Option<Value>, String> {
        let found = in_time(self.pods(namespace).get_opt(name)).await?;
        let found = found.map_err(failed)?;
        found
            .map(|pod| serde_json::to_value(pod).map_err(failed))
            .transpose()
    }

    async fn patch_status(
        &self,
        namespace: &str,
        name: &str,
        patch: &Value,
    ) -> Result<bool, String> {
        let pods = self.pods(namespace);
        let (params, patch) = (PatchParams::default(), Patch::Merge(patch));
        match in_time(pods.patch_status(name, &params, &patch)).await? {
            Ok(_) => Ok(true),
            Err(e) if is_code(&e, 409) || is_code(&e, 404) => Ok(false),
            Err(e) => Err(failed(e)),
        }
    }

    async fn delete_pod(&self, namespace: &str, name: &str, uid: &str) -> Result<(), String> {
        let params = DeleteParams {
            grace_period_seconds: Some(0),
            preconditions: Some(Preconditions {
                uid: Some(uid.into()),
                resource_version: None,
            }),
            ..Default::default()
        };
        match in_time(self.pods(namespace).delete(name, &params)).await? {
            Ok(_) => Ok(()),
            // Gone already, or another one with this name.
            Err(e) if is_code(&e, 404) || is_code(&e, 409) => Ok(()),
            Err(e) => Err(failed(e)),
        }
    }

    async fn event(&self, pod: &Pod, is_warning: bool, reason: &str, message: &str) {
        // The apiserver takes 1024 characters.
        let message: String = message.chars().take(1000).collect();
        if let Err(e) = self.tell(pod, is_warning, reason, message).await {
            tracing::debug!("the event {reason} is not written: {e}");
        }
    }
}

/// The events about one pod.
struct Told {
    /// How many new ones there may be just now, and since when that is so.
    left: u32,
    since: Instant,
    /// The name and count of those that were written, by what they say.
    written: HashMap<String, (String, u64)>,
}

/// So many events about a pod at once, new ones and those that only count, and
/// then one more after each pause
/// (`client-go/tools/record/events_cache.go`).
const EVENTS: u32 = 25;
const EVENT_PAUSE: Duration = Duration::from_secs(300);

impl Told {
    /// Take the right to write one more.
    fn may_tell(&mut self) -> bool {
        let new = (self.since.elapsed().as_secs() / EVENT_PAUSE.as_secs()) as u32;
        if new > 0 {
            self.left = self.left.saturating_add(new).min(EVENTS);
            self.since = Instant::now();
        }
        let may = self.left > 0;
        self.left = self.left.saturating_sub(1);
        may
    }
}

impl ApiCluster {
    /// Write an event the way the kubelet does it, as one of the core API.
    /// The same again only counts.
    async fn tell(
        &self,
        pod: &Pod,
        is_warning: bool,
        reason: &str,
        message: String,
    ) -> Result<(), String> {
        let about: ObjectReference = pod.object_ref(&());
        let namespace = about.namespace.clone().unwrap_or_else(|| "default".into());
        let uid = about.uid.clone().unwrap_or_default();
        let kind = if is_warning { "Warning" } else { "Normal" };
        let now = super::status::time(Utc::now());
        let events: Api<Event> = Api::namespaced(self.client.clone(), &namespace);
        let key = format!("{kind} {reason} {message}");

        let mut all = self.events.lock().await;
        all.retain(|_, told| told.since.elapsed() < FORGOTTEN);
        let told = all.entry(uid.clone()).or_insert_with(|| Told {
            left: EVENTS,
            since: Instant::now(),
            written: HashMap::new(),
        });
        let may_tell = told.may_tell();
        if let Some((_, count)) = told.written.get_mut(&key) {
            // The next one that is written has the whole count.
            *count += 1;
        }
        if !may_tell {
            return Err("there are too many about this pod".into());
        }
        if let Some((name, count)) = told.written.get(&key) {
            let patch = serde_json::json!({"count": *count, "lastTimestamp": now});
            let name = name.clone();
            drop(all);
            let (params, patch) = (PatchParams::default(), Patch::Merge(&patch));
            let done = in_time(events.patch(&name, &params, &patch)).await?;
            if done.as_ref().is_err_and(|e| is_code(e, 404)) {
                // Events are deleted after a while; the next one is new.
                if let Some(told) = self.events.lock().await.get_mut(&uid) {
                    told.written.remove(&key);
                }
            }
            return done.map(drop).map_err(failed);
        }
        let number = uuid::Uuid::new_v4().simple().to_string();
        let pod_name = about.name.clone().unwrap_or_default();
        let name = format!("{pod_name}.{}", &number[..16]);
        told.written.insert(key, (name.clone(), 1));
        drop(all);
        let event = serde_json::json!({
            "metadata": {"name": name, "namespace": namespace},
            "involvedObject": {
                "apiVersion": "v1", "kind": "Pod",
                "namespace": namespace, "name": pod_name, "uid": uid
            },
            "type": kind, "reason": reason, "message": message,
            "source": {"component": "kubelet", "host": self.node_name},
            "reportingComponent": "kubelet", "reportingInstance": self.node_name,
            "firstTimestamp": now, "lastTimestamp": now, "count": 1
        });
        let event: Event = serde_json::from_value(event).map_err(failed)?;
        let made = in_time(events.create(&PostParams::default(), &event)).await?;
        made.map(drop).map_err(failed)
    }
}
