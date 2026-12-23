// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Watches the cluster and keeps the rules of the node up to date.

use super::ServiceRulesError as Error;
use super::cluster::{Cluster, Tracked, key};
use super::config::ServiceRulesConfig;
use super::flows::Flows;
use super::health::HealthPorts;
use super::nft::Nft;
use super::plan::{Plan, plan};
use super::table::{FIXED_CHAINS, Table, has_fixed_rules, remove};
use axum::Router;
use axum::http::StatusCode;
use axum::routing::get;
use futures::StreamExt;
use k8s_openapi::api::core::v1::{Node, Service};
use k8s_openapi::api::discovery::v1::EndpointSlice;
use k8s_openapi::api::rbac::v1::PolicyRule;
use kube::Api;
use kube::runtime::watcher::{self, Event, watcher};
use std::collections::BTreeSet;
use std::fmt::Debug;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tokio::task::JoinSet;
use tokio::time::Instant;
use tracing::{debug, error, info, warn};

/// Changes often come several at a time.
const GATHER: Duration = Duration::from_millis(20);
/// When rules were refused, they are tried again after this time.
const TRY_AGAIN: Duration = Duration::from_secs(1);
/// The longest time between two tries to reach the apiserver.
const LONGEST_PAUSE: Duration = Duration::from_secs(5);
/// Kubernetes leaves these to others: services with a proxy of their own, and
/// slices that nobody needs an address for.
const OURS: &str = "!service.kubernetes.io/service-proxy-name,!service.kubernetes.io/headless";

/// What the client has to be allowed: to read these objects in all
/// namespaces.
pub fn rights() -> Vec<PolicyRule> {
    let rule = |group: &str, resources: &[&str]| PolicyRule {
        api_groups: Some(vec![group.into()]),
        resources: Some(resources.iter().map(|r| (*r).into()).collect()),
        verbs: vec!["list".into(), "watch".into()],
        ..Default::default()
    };
    vec![
        rule("", &["services", "nodes"]),
        rule("discovery.k8s.io", &["endpointslices"]),
    ]
}

/// Removes the table with all rules. This is no error when there is none.
/// Connections that are open and led to an endpoint go on.
pub async fn clean_up(config: &ServiceRulesConfig) -> Result<(), Error> {
    config.check()?;
    let nft = Nft::take(&config.lock_file, config.program_timeout).await?;
    nft.load(&remove(&config.table)).await
}

#[derive(Default)]
struct Shared {
    cluster: Mutex<Cluster>,
    /// Something changed.
    news: Notify,
    /// Everything was known once, and the rules for it are loaded.
    ready: AtomicBool,
}

impl Shared {
    fn cluster(&self) -> std::sync::MutexGuard<'_, Cluster> {
        self.cluster.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Keeps the rules for services up to date until `stop` is done. The client
/// needs the [`rights`], and the process has to be allowed to change the
/// network (root, or CAP_NET_ADMIN).
///
/// An apiserver that is away is no error: rules of an earlier run stay as
/// they are until everything is known, and after that it goes on with what it
/// knows. An error comes only before anything is changed, or when the table
/// cannot be removed at the end.
pub async fn run(
    client: kube::Client,
    config: ServiceRulesConfig,
    stop: impl Future<Output = ()> + Send,
) -> Result<(), Error> {
    config.check()?;
    tokio::pin!(stop);
    let nft = tokio::select! {
        nft = Nft::take(&config.lock_file, config.program_timeout) => nft?,
        () = &mut stop => return Ok(()),
    };
    let shared = Arc::new(Shared::default());
    // Everything ends when the set goes away.
    let mut tasks = JoinSet::new();
    if let Some(address) = config.http_listen {
        let listener = TcpListener::bind(address).await;
        let listener = listener.map_err(|source| Error::Listen { address, source })?;
        tasks.spawn(serve_http(listener, Arc::clone(&shared)));
    }
    let all = watcher::Config::default();
    let this_node = all
        .clone()
        .fields(&format!("metadata.name={}", config.node));
    tasks.spawn(follow::<Service>(
        client.clone(),
        all.clone().labels(OURS),
        Arc::clone(&shared),
    ));
    tasks.spawn(follow::<EndpointSlice>(
        client.clone(),
        all.labels(OURS),
        Arc::clone(&shared),
    ));
    tasks.spawn(follow::<Node>(client, this_node, Arc::clone(&shared)));

    let mut keeper = Keeper {
        flows: Flows::new(config.program_timeout),
        config: &config,
        nft: &nft,
        loaded: None,
        left_over: BTreeSet::new(),
        health: HealthPorts::default(),
    };
    let mut again = Instant::now() + config.check_every;
    let mut rest = Instant::now();
    loop {
        // Only here it stops, so a change of the rules is never half done.
        let is_news = tokio::select! {
            () = &mut stop => break,
            () = async {
                tokio::time::sleep_until(rest).await;
                shared.news.notified().await;
            } => true,
            () = tokio::time::sleep_until(again) => false,
        };
        let known = shared.cluster().knows_everything();
        if is_news && known {
            tokio::time::sleep(GATHER).await;
        }
        let start = Instant::now();
        if known {
            let changed = shared.cluster().take_changed();
            let result = keeper.keep(&shared, changed, !is_news).await;
            shared.ready.store(result.is_ok(), Ordering::Relaxed);
            if let Err(error) = &result {
                error!(%error, "the rules for services are not up to date");
                again = Instant::now() + TRY_AGAIN;
                continue;
            }
        }
        // A big cluster that changes all the time does not take all the time
        // of the node.
        rest = Instant::now() + start.elapsed();
        let pause = match keeper.left_over.is_empty() {
            true => config.check_every,
            false => config.check_every.min(TRY_AGAIN),
        };
        again = Instant::now() + pause;
    }
    // The ports are free when this function returns.
    tasks.shutdown().await;
    keeper.health.close().await;
    if config.remove_at_stop {
        nft.load(&remove(&config.table)).await?;
    }
    Ok(())
}

struct Loaded {
    plan: Plan,
    /// What the chains look like that are always there.
    fixed: String,
}

struct Keeper<'a> {
    config: &'a ServiceRulesConfig,
    nft: &'a Nft,
    /// What this run loaded last; nothing after a failure.
    loaded: Option<Loaded>,
    /// Chains that are empty and can be deleted.
    left_over: BTreeSet<String>,
    flows: Flows,
    health: HealthPorts,
}

impl Keeper<'_> {
    /// Loads what is new. With `look` it first looks whether the rules are
    /// still there.
    async fn keep(&mut self, shared: &Shared, changed: bool, look: bool) -> Result<(), Error> {
        if look {
            self.look().await;
        }
        if !changed && self.loaded.is_some() && !self.health.has_failed() {
            return Ok(());
        }
        let new = plan(&shared.cluster(), self.config);
        let old = self.loaded.take();
        let fixed = match &old {
            Some(old) => match self.step(&old.plan.table, &new.table).await {
                Ok(()) => old.fixed.clone(),
                Err(error) => {
                    warn!(%error, "loading all rules again");
                    self.load(&new.table).await?
                }
            },
            None => self.load(&new.table).await?,
        };
        if old.is_none_or(|old| old.plan.datagrams != new.datagrams) {
            self.flows.forget_stale(&new.datagrams).await;
        }
        self.health.set(&new.health, self.config).await;
        self.loaded = Some(Loaded { plan: new, fixed });
        Ok(())
    }

    /// Compares the chains that are always there with what they were. If
    /// they are not the same, everything is loaded again.
    async fn look(&mut self) {
        self.delete_left_over().await;
        let Some(loaded) = &self.loaded else { return };
        let now = self.fixed_chains().await;
        if now.as_ref().ok() != Some(&loaded.fixed) {
            warn!("somebody changed the rules for services; loading them again");
            self.loaded = None;
        }
    }

    async fn step(&mut self, old: &Table, new: &Table) -> Result<(), Error> {
        self.left_over.retain(|name| !new.has_chain(name));
        let script = new.after(old, &self.config.table);
        if script.is_empty() {
            return Ok(());
        }
        let start = Instant::now();
        self.nft.load(&script).await?;
        self.left_over.append(&mut new.left_over(old));
        debug!(took = ?start.elapsed(), bytes = script.len(), "changed the rules");
        Ok(())
    }

    /// Whether there was a table and it is up to date now.
    async fn change_what_is_there(&mut self, new: &Table) -> bool {
        let Some(json) = self.nft.table(&self.config.table).await else {
            return false;
        };
        let old = Table::read(&json);
        if let Err(error) = self.nft.load(&new.instead_of(&old, self.config)).await {
            warn!(%error, "replacing the whole table");
            return false;
        }
        self.left_over = new.left_over(&old);
        true
    }

    async fn load(&mut self, new: &Table) -> Result<String, Error> {
        self.left_over.clear();
        let start = Instant::now();
        if !self.change_what_is_there(new).await {
            self.nft.load(&new.whole(self.config)).await?;
        }
        info!(took = ?start.elapsed(), "loaded the rules for services");
        let fixed = self.fixed_chains().await?;
        // Somebody can change them before they are listed. What is remembered
        // then is not like anything, and the next look loads them again.
        let is_ours = has_fixed_rules(&fixed, self.config);
        Ok(if is_ours { fixed } else { String::new() })
    }

    async fn fixed_chains(&self) -> Result<String, Error> {
        self.nft.chains(&self.config.table, &FIXED_CHAINS).await
    }

    async fn delete_left_over(&mut self) {
        if self.left_over.is_empty() {
            return;
        }
        let table = &self.config.table;
        let names = std::mem::take(&mut self.left_over);
        let delete = |name| format!("delete chain inet {table} {name}\n");
        let script: String = names.iter().map(delete).collect();
        if let Err(error) = self.nft.load(&script).await {
            debug!(%error, "empty chains stay for now");
            self.left_over = names;
        }
    }
}

async fn follow<K>(client: kube::Client, which: watcher::Config, shared: Arc<Shared>)
where
    K: Tracked
        + kube::Resource<DynamicType = ()>
        + Clone
        + Debug
        + serde::de::DeserializeOwned
        + Send
        + 'static,
{
    let kind = K::kind(&());
    let mut events = watcher(Api::<K>::all(client), which).boxed();
    let mut all = Vec::new();
    let mut pause = Duration::from_millis(100);
    let mut away = false;
    while let Some(event) = events.next().await {
        match event {
            Ok(event) => {
                if std::mem::take(&mut away) {
                    info!(%kind, "the apiserver answers again");
                }
                pause = Duration::from_millis(100);
                match event {
                    Event::Init => all.clear(),
                    Event::InitApply(object) => all.push(object),
                    Event::InitDone => {
                        info!(%kind, count = all.len(), "all objects are known");
                        shared.cluster().replace(std::mem::take(&mut all));
                        shared.news.notify_one();
                    }
                    Event::Apply(object) => {
                        object.put(&mut shared.cluster());
                        shared.news.notify_one();
                    }
                    Event::Delete(object) => {
                        K::remove(&mut shared.cluster(), &key(&object));
                        shared.news.notify_one();
                    }
                }
            }
            Err(error) => {
                if !std::mem::replace(&mut away, true) {
                    warn!(%kind, %error, "cannot watch; going on with what is known");
                }
                tokio::time::sleep(pause).await;
                pause = (pause * 2).min(LONGEST_PAUSE);
            }
        }
    }
}

async fn serve_http(listener: TcpListener, shared: Arc<Shared>) {
    let ready = move || async move {
        if shared.ready.load(Ordering::Relaxed) {
            (StatusCode::OK, "OK")
        } else {
            let why = "the rules for services are not up to date";
            (StatusCode::SERVICE_UNAVAILABLE, why)
        }
    };
    let app = Router::new()
        .route("/ready", get(ready))
        .route("/health", get(|| async { "OK" }));
    if let Err(error) = axum::serve(listener, app).await {
        warn!(%error, "no more answers over HTTP");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};

    /// A folder with a small `nft` that refuses every script about an address
    /// that ends in `.66` and writes the others down.
    fn small_nft(name: &str) -> (PathBuf, Nft) {
        let folder = std::env::temp_dir().join(format!("cave-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let script = format!(
            "#!/bin/sh\ncase \"$*\" in *list*) exit 1;; esac\nscript=$(cat)\n\
             case \"$script\" in *.66*) echo 'Error: value too large' >&2; exit 1;; esac\n\
             case \"$*\" in *-c*) ;; *) echo \"$script\" > {}/loaded;; esac\n",
            folder.display()
        );
        let program = folder.join("nft");
        std::fs::write(&program, script).unwrap();
        std::fs::set_permissions(&program, PermissionsExt::from_mode(0o755)).unwrap();
        let nft = Nft::with(program, &folder.join("lock"));
        (folder, nft)
    }

    fn put(shared: &Shared, name: &str, ip: &str) {
        let service: Service = serde_json::from_value(json!({
            "metadata": { "namespace": "shop", "name": name },
            "spec": { "clusterIP": ip, "ports": [{ "port": 80 }] },
        }))
        .unwrap();
        service.put(&mut shared.cluster());
    }

    fn loaded(folder: &Path) -> String {
        std::fs::read_to_string(folder.join("loaded")).unwrap_or_default()
    }

    /// One service that nft does not take is left out, and the others work.
    #[tokio::test]
    async fn a_service_that_is_refused_stands_alone() {
        let (folder, nft) = small_nft("alone");
        let config = ServiceRulesConfig::new("node-a");
        let shared = Shared::default();
        for i in 1..=20 {
            put(&shared, &format!("s{i}"), &format!("192.0.2.{i}"));
        }
        put(&shared, "s7", "192.0.2.66");
        put(&shared, "s15", "198.51.100.66");
        let mut keeper = Keeper::new(&config, &nft);
        keeper.keep(&shared, true, false).await.unwrap();
        let text = loaded(&folder);
        for i in (1..=20).filter(|i| ![7, 15].contains(i)) {
            assert!(text.contains(&format!("192.0.2.{i} . tcp . 80")), "{i}");
        }
        assert_eq!(keeper.left_out.len(), 2);

        // It stays out while others change, and comes back when it is right.
        put(&shared, "s21", "192.0.2.21");
        keeper.keep(&shared, true, false).await.unwrap();
        assert!(loaded(&folder).contains("192.0.2.21"));
        assert_eq!(keeper.left_out.len(), 2);
        put(&shared, "s7", "192.0.2.77");
        keeper.keep(&shared, true, false).await.unwrap();
        assert!(loaded(&folder).contains("192.0.2.77"));
        assert_eq!(keeper.left_out.len(), 1);
        for file in ["nft", "loaded", "lock"] {
            std::fs::remove_file(folder.join(file)).unwrap();
        }
        std::fs::remove_dir(&folder).unwrap();
    }

    #[tokio::test]
    async fn the_end_of_a_task_is_noticed() {
        let mut tasks = JoinSet::new();
        tasks.spawn(std::future::pending::<()>());
        assert!(stopped(std::future::ready(()), &mut tasks).await.is_ok());
        tasks.spawn(async { panic!("a part of the program ends") });
        let end = stopped(std::future::pending(), &mut tasks).await;
        assert!(matches!(end, Err(Error::Ended)), "{end:?}");
    }
}
