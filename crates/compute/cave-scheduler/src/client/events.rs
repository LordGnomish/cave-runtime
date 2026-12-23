// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Events. The same event about the same object is counted, not written again.
//! They are written on the side: a control loop never waits for one, and when
//! the server is away they are dropped.

use super::informer::Object;
use k8s_openapi::api::core::v1::{Event as CoreEvent, EventSource, ObjectReference};
use k8s_openapi::api::events::v1::{Event, EventSeries};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::MicroTime;
use k8s_openapi::jiff::Timestamp;
use kube::api::{ObjectMeta, Patch, PatchParams, PostParams};
use kube::{Api, Client};
use serde_json::json;
use std::collections::{HashMap, VecDeque};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

/// Which of the two APIs for events is written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventApi {
    /// `v1`, as the controllers of upstream do.
    Core,
    /// `events.k8s.io/v1`, as the scheduler of upstream does.
    Events,
}

struct Note {
    about: ObjectReference,
    kind: &'static str,
    reason: String,
    action: String,
    message: String,
    from: &'static str,
}

/// Takes events and writes them on the side. A clone writes to the same place.
#[derive(Clone)]
pub struct Recorder {
    tx: mpsc::Sender<Note>,
    from: &'static str,
}

/// The longest message an event may have.
const LONGEST: usize = 1024;
/// Events about one object at once, and then one every five minutes.
const BURST: f64 = 25.0;
const REFILL: Duration = Duration::from_secs(300);
const REMEMBERED: usize = 4096;

/// A reference to an object of a Kubernetes type.
pub fn reference<K>(o: &K) -> ObjectReference
where
    K: Object + k8s_openapi::Resource,
{
    let m = o.meta();
    ObjectReference {
        api_version: Some(K::API_VERSION.into()),
        kind: Some(K::KIND.into()),
        name: m.name.clone(),
        namespace: m.namespace.clone(),
        uid: m.uid.clone(),
        resource_version: m.resource_version.clone(),
        field_path: None,
    }
}

impl Recorder {
    /// Writes until `stop`. `from` is the name of the component.
    pub fn start(
        client: Client,
        api: EventApi,
        from: &'static str,
        instance: String,
        stop: CancellationToken,
    ) -> Self {
        let (tx, mut rx) = mpsc::channel(4096);
        tokio::spawn(async move {
            let mut w = Writer {
                client,
                api,
                instance,
                known: HashMap::new(),
                order: VecDeque::new(),
                spam: HashMap::new(),
            };
            loop {
                let note = tokio::select! {
                    _ = stop.cancelled() => return,
                    n = rx.recv() => n,
                };
                let Some(note) = note else { return };
                w.write(note).await;
            }
        });
        Recorder { tx, from }
    }

    /// The same recorder with the name of another component.
    pub fn named(&self, from: &'static str) -> Self {
        Recorder {
            tx: self.tx.clone(),
            from,
        }
    }

    fn send(
        &self,
        about: ObjectReference,
        kind: &'static str,
        reason: &str,
        action: &str,
        message: String,
    ) {
        let note = Note {
            about,
            kind,
            reason: reason.into(),
            action: action.into(),
            message,
            from: self.from,
        };
        if self.tx.try_send(note).is_err() {
            tracing::debug!(%reason, "an event was dropped");
        }
    }

    pub fn normal(&self, about: ObjectReference, reason: &str, message: impl Into<String>) {
        self.send(about, "Normal", reason, reason, message.into());
    }

    pub fn warning(&self, about: ObjectReference, reason: &str, message: impl Into<String>) {
        self.send(about, "Warning", reason, reason, message.into());
    }

    /// An event of the API `events.k8s.io` says what was done as well.
    pub fn action(
        &self,
        about: ObjectReference,
        kind: &'static str,
        reason: &str,
        action: &str,
        message: impl Into<String>,
    ) {
        self.send(about, kind, reason, action, message.into());
    }
}

struct Writer {
    client: Client,
    api: EventApi,
    instance: String,
    /// What was written: the name and how often.
    known: HashMap<String, (String, i32)>,
    order: VecDeque<String>,
    /// Tokens left for an object, and when that was.
    spam: HashMap<String, (f64, Instant)>,
}

impl Writer {
    fn allowed(&mut self, uid: &str) -> bool {
        let now = Instant::now();
        if self.spam.len() > REMEMBERED {
            self.spam.retain(|_, (_, t)| t.elapsed() < REFILL);
        }
        let (tokens, at) = self.spam.entry(uid.to_string()).or_insert((BURST, now));
        *tokens = (*tokens + at.elapsed().as_secs_f64() / REFILL.as_secs_f64()).min(BURST);
        *at = now;
        if *tokens < 1.0 {
            return false;
        }
        *tokens -= 1.0;
        true
    }

    async fn write(&mut self, n: Note) {
        let uid = n.about.uid.clone().unwrap_or_default();
        if !self.allowed(&format!("{uid}/{}", n.from)) {
            return;
        }
        let mut message = n.message;
        if message.len() > LONGEST {
            let mut end = LONGEST - 4;
            while !message.is_char_boundary(end) {
                end -= 1;
            }
            message.truncate(end);
            message.push_str(" ...");
        }
        let ns = match n.about.namespace.as_deref() {
            Some(ns) if !ns.is_empty() => ns.to_string(),
            _ => "default".to_string(),
        };
        let now = Timestamp::now();
        let key = format!("{uid}/{}/{}/{}/{message}", n.kind, n.reason, n.from);
        let pp = PatchParams::default();
        let result = if let Some((name, count)) = self.known.get_mut(&key) {
            *count += 1;
            let time = MicroTime(now);
            match self.api {
                EventApi::Core => {
                    let p = json!({"count": *count, "lastTimestamp": super::now()});
                    let api: Api<CoreEvent> = Api::namespaced(self.client.clone(), &ns);
                    api.patch(name, &pp, &Patch::Merge(p)).await.map(|_| ())
                }
                EventApi::Events => {
                    let p =
                        json!({"series": EventSeries { count: *count, last_observed_time: time }});
                    let api: Api<Event> = Api::namespaced(self.client.clone(), &ns);
                    api.patch(name, &pp, &Patch::Merge(p)).await.map(|_| ())
                }
            }
        } else {
            let object = n.about.name.clone().unwrap_or_default();
            let name = format!("{object}.{:x}", now.as_nanosecond());
            let metadata = ObjectMeta {
                name: Some(name.clone()),
                namespace: Some(ns.clone()),
                ..Default::default()
            };
            let pp = PostParams::default();
            let r = match self.api {
                EventApi::Core => {
                    let ev = CoreEvent {
                        metadata,
                        count: Some(1),
                        first_timestamp: Some(super::now()),
                        last_timestamp: Some(super::now()),
                        involved_object: n.about,
                        message: Some(message),
                        reason: Some(n.reason),
                        reporting_component: Some(n.from.into()),
                        source: Some(EventSource {
                            component: Some(n.from.into()),
                            host: None,
                        }),
                        type_: Some(n.kind.into()),
                        ..Default::default()
                    };
                    let api: Api<CoreEvent> = Api::namespaced(self.client.clone(), &ns);
                    api.create(&pp, &ev).await.map(|_| ())
                }
                EventApi::Events => {
                    let ev = Event {
                        metadata,
                        event_time: Some(MicroTime(now)),
                        regarding: Some(n.about),
                        action: Some(n.action),
                        note: Some(message),
                        reason: Some(n.reason),
                        reporting_controller: Some(n.from.into()),
                        reporting_instance: Some(self.instance.clone()),
                        type_: Some(n.kind.into()),
                        ..Default::default()
                    };
                    let api: Api<Event> = Api::namespaced(self.client.clone(), &ns);
                    api.create(&pp, &ev).await.map(|_| ())
                }
            };
            if r.is_ok() {
                self.known.insert(key.clone(), (name, 1));
                self.order.push_back(key.clone());
                if self.order.len() > REMEMBERED {
                    if let Some(old) = self.order.pop_front() {
                        self.known.remove(&old);
                    }
                }
            }
            r
        };
        if let Err(e) = result {
            tracing::debug!(error = %e, "an event was not written");
            // It may have been taken away by its time to live.
            self.known.remove(&key);
            self.order.retain(|k| k != &key);
        }
    }
}
