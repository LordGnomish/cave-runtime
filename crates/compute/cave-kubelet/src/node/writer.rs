// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Brings what is said about one pod to the apiserver, and takes the pod
//! away there when it is over. Nobody waits for it: while the apiserver is
//! away the newest status is kept and written later.

use super::cluster::Cluster;
use super::status;
use k8s_openapi::api::core::v1::Pod;
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::watch;
use tokio::task::JoinHandle;

const FIRST_PAUSE: Duration = Duration::from_millis(500);
const LONGEST_PAUSE: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Default)]
struct Wanted {
    status: Option<Value>,
    /// The pod is over, and its object can go.
    delete: bool,
}

pub struct Writer {
    wanted: watch::Sender<Wanted>,
    task: JoinHandle<()>,
}

impl Drop for Writer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Writer {
    pub fn new(cluster: Arc<dyn Cluster>, pod: &Pod) -> Self {
        let (wanted, seen) = watch::channel(Wanted::default());
        let text = |value: &Option<String>| value.clone().unwrap_or_default();
        let meta = &pod.metadata;
        let work = Work {
            cluster,
            namespace: text(&meta.namespace),
            name: text(&meta.name),
            uid: text(&meta.uid),
        };
        Self {
            wanted,
            task: tokio::spawn(work.run(seen)),
        }
    }

    /// This is the status now.
    pub fn say(&self, status: Value) {
        self.wanted.send_if_modified(|wanted| {
            let is_new = wanted.status.as_ref().map(untimed) != Some(untimed(&status));
            if is_new {
                wanted.status = Some(status);
            }
            is_new
        });
    }

    /// The object changed: see that it still says the same.
    pub fn look_again(&self) {
        self.wanted.send_modify(|_| {});
    }

    /// Write nothing any more.
    pub fn stop(&self) {
        self.task.abort();
    }

    /// Write the last status and delete the object. Returns when that is
    /// done.
    pub async fn finish(&mut self) {
        self.wanted
            .send_if_modified(|wanted| !std::mem::replace(&mut wanted.delete, true));
        if !self.task.is_finished() {
            (&mut self.task).await.ok();
        }
    }
}

/// A status without the times of its conditions: they say when it changed
/// and are no change themselves.
fn untimed(status: &Value) -> Value {
    let mut status = status.clone();
    for condition in status["conditions"].as_array_mut().into_iter().flatten() {
        condition["lastTransitionTime"] = Value::Null;
    }
    status
}

struct Work {
    cluster: Arc<dyn Cluster>,
    namespace: String,
    name: String,
    uid: String,
}

impl Work {
    async fn run(self, mut seen: watch::Receiver<Wanted>) {
        let mut pause = FIRST_PAUSE;
        while seen.changed().await.is_ok() {
            loop {
                let wanted = seen.borrow_and_update().clone();
                match self.bring(&wanted).await {
                    Ok(()) if wanted.delete => return,
                    Ok(()) => break,
                    Err(why) => tracing::warn!(pod = %self.name, "its status waits: {why}"),
                }
                tokio::time::sleep(pause).await;
                pause = (pause * 2).min(LONGEST_PAUSE);
            }
            pause = FIRST_PAUSE;
        }
    }

    async fn bring(&self, wanted: &Wanted) -> Result<(), String> {
        let (namespace, name) = (&self.namespace, &self.name);
        if let Some(ours) = &wanted.status {
            // Somebody else may write at the same time.
            for _ in 0..5 {
                let Some(live) = self.cluster.get_pod(namespace, name).await? else {
                    return Ok(());
                };
                if live["metadata"]["uid"] != self.uid.as_str() {
                    return Ok(());
                }
                let Some(patch) = status::patch(&live, ours) else {
                    break;
                };
                if self.cluster.patch_status(namespace, name, &patch).await? {
                    break;
                }
            }
        }
        if wanted.delete {
            self.cluster.delete_pod(namespace, name, &self.uid).await?;
        }
        Ok(())
    }
}
