// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The kubelet as a whole.

use super::clock::Clock;
use super::cluster::ApiCluster;
use super::config::NodeConfig;
use super::images::Images;
use super::nodeobject::NodeObject;
use super::pods::{Parts, Pods};
use super::runtime::CriRuntime;
use super::server::Listen;
use super::{measure, server};
use crate::agent::KubeletState;
use futures::StreamExt;
use k8s_openapi::api::core::v1::Pod;
use kube::runtime::watcher::{self, Event};
use kube::runtime::WatchStreamExt;
use kube::{Api, Client};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

/// How often the disk of the images is looked at.
const IMAGES: Duration = Duration::from_secs(300);
/// How soon what an earlier kubelet left is looked for again.
const RECOVERY: Duration = Duration::from_secs(5);

/// Be the kubelet of this node until `stop`. The pods go on after that: the
/// next kubelet finds them.
///
/// It returns an error only for something in `config` that cannot work, such
/// as a port that is taken. That no container can run is said in the object
/// of the node, and tried again.
pub async fn run(
    client: Client,
    mut config: NodeConfig,
    stop: CancellationToken,
) -> Result<(), String> {
    let measured = measure::capacity(&config.root, config.max_pods);
    for (name, amount) in measured {
        config.capacity.entry(name).or_insert(amount);
    }
    let cluster = ApiCluster::new(client.clone(), &config.node_name);
    let parts = Parts {
        clock: Clock::of_computer(),
        runtime: Arc::new(match config.shared_engine.clone() {
            Some(engine) => CriRuntime::with_engine(engine, config.engine.clone()),
            None => CriRuntime::new(config.engine.clone()),
        }),
        // Apart from those of others: what is not needed here is removed.
        images: Arc::new(Images::new(config.root.join("images"))),
        network: config.network.clone(),
        cluster,
        config: Arc::new(config),
    };
    run_with(client, parts, stop).await
}

/// [`run`] with parts of one's own.
pub async fn run_with(client: Client, parts: Parts, stop: CancellationToken) -> Result<(), String> {
    let config = parts.config.clone();
    if config.node_name.is_empty() {
        return Err("the node has no name".into());
    }
    let files = measure::open_files();
    let pods = Arc::new(Pods::new(parts));
    // Also if this ends somewhere below, or is dropped.
    let _shown = Shown::begin(&config, &pods);
    // A node can begin before it has the address its port is for.
    let (open, port) = match &config.server {
        Some(server) => match server.listen {
            Listen::At(_) => {
                let open = server::open(server, &pods).await?;
                let port = open.port;
                (Some(open), Some(port))
            }
            Listen::AtNode(port) => (None, Some(port)),
        },
        None => (None, None),
    };
    let begins = "the pods of before are looked for".to_string();
    let (recovering, recovered) = watch::channel(Some(begins));
    let node = NodeObject::new(client.clone(), pods.clone(), recovered, port);
    tracing::info!(node = %config.node_name, "the kubelet begins");

    let port = async {
        let open = match (open, &config.server) {
            (Some(open), _) => open,
            (None, Some(server)) => server::open(server, &pods).await?,
            (None, None) => std::future::pending().await,
        };
        server::serve(open, client.clone(), pods.clone(), files, stop.clone()).await;
        Ok(())
    };
    let mut ended = Ok(());
    tokio::select! {
        () = follow(&client, &pods, recovering) => {}
        () = node.keep() => {}
        () = node.keep_lease() => {}
        () = look_after_images(&pods) => {}
        done = port => ended = done,
        () = stop.cancelled() => {}
    }
    pods.close().await;
    tracing::info!(node = %config.node_name, "the kubelet ends, its pods go on");
    ended
}

/// Shows the pods to the program for as long as it lives.
struct Shown(Option<Arc<KubeletState>>);

impl Shown {
    fn begin(config: &NodeConfig, pods: &Arc<Pods>) -> Self {
        if let Some(shown) = &config.shown {
            shown.show(Some(pods.clone()));
        }
        Self(config.shown.clone())
    }
}

impl Drop for Shown {
    fn drop(&mut self) {
        if let Some(shown) = &self.0 {
            shown.show(None);
        }
    }
}

/// Go on with the pods that are here, and follow what the apiserver says.
async fn follow(client: &Client, pods: &Pods, recovering: watch::Sender<Option<String>>) {
    // Nothing is started before it is known what runs already.
    while let Err(why) = pods.recover().await {
        tracing::warn!("no pod can run: {why}");
        recovering.send_replace(Some(why));
        tokio::time::sleep(RECOVERY).await;
    }
    recovering.send_replace(None);
    let api: Api<Pod> = Api::all(client.clone());
    let own = format!("spec.nodeName={}", pods.shared().parts.config.node_name);
    let events = watcher::watcher(api, watcher::Config::default().fields(&own));
    let mut events = events.default_backoff().boxed();
    let mut listed: Vec<Pod> = Vec::new();
    while let Some(event) = events.next().await {
        match event {
            Ok(Event::Init) => listed.clear(),
            Ok(Event::InitApply(pod)) => listed.push(pod),
            Ok(Event::InitDone) => pods.synced(&std::mem::take(&mut listed)).await,
            Ok(Event::Apply(pod)) => pods.update(pod).await,
            Ok(Event::Delete(pod)) => pods.remove(&pod).await,
            Err(e) => tracing::warn!("the pods cannot be followed: {e}"),
        }
    }
}

async fn look_after_images(pods: &Pods) {
    let config = &pods.shared().parts.config;
    loop {
        tokio::time::sleep(IMAGES).await;
        // What was pulled, and what was unpacked, can be on two disks.
        for folder in [&config.root, &config.engine.root] {
            let Some(disk) = measure::disk(folder) else {
                continue;
            };
            if let Err(why) = pods.collect_images(disk.used(), disk.size).await {
                tracing::warn!("images cannot be removed: {why}");
            }
        }
    }
}
