// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Watches the cluster and keeps the rules of the node up to date.

use super::ServiceRulesError as Error;
use super::cluster::{Cluster, Key, Tracked, key};
use super::config::ServiceRulesConfig;
use super::flows::Flows;
use super::health::HealthPorts;
use super::http::{Room, serve, state};
use super::nft::Nft;
use super::plan::{Plan, plan};
use super::table::{FIXED_CHAINS, Table, fixed_names, has_fixed_rules, remove};
use futures::StreamExt;
use k8s_openapi::api::core::v1::{Node, Service};
use k8s_openapi::api::discovery::v1::EndpointSlice;
use k8s_openapi::api::rbac::v1::PolicyRule;
use kube::Api;
use kube::runtime::watcher::{self, Event, watcher};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Debug;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::{Notify, watch};
use tokio::task::JoinSet;
use tokio::time::Instant;
use tracing::{debug, error, info, warn};

/// Changes often come several at a time.
const GATHER: Duration = Duration::from_millis(20);
/// When rules were refused, they are tried again after this time.
const TRY_AGAIN: Duration = Duration::from_secs(1);
/// Connections for `/ready` that one client can have.
const READY_CONNECTIONS: usize = 100;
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
/// knows. An error comes before anything is changed, when the table cannot be
/// removed at the end, or when a part of the program ends; the rules stay then.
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
        let room = Room::new(READY_CONNECTIONS);
        let shared = Arc::clone(&shared);
        tasks.spawn(serve(listener, room, move |path| {
            let is_ready = shared.ready.load(Ordering::Relaxed);
            state(path, is_ready, "the rules for services are not up to date")
        }));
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

    let mut keeper = Keeper::new(&config, &nft);
    let mut next_look = Instant::now() + config.check_every;
    let mut rest = Instant::now();
    let end = loop {
        let is_news = tokio::select! {
            end = stopped(stop.as_mut(), &mut tasks) => break end,
            () = async {
                tokio::time::sleep_until(rest).await;
                shared.news.notified().await;
            } => true,
            () = tokio::time::sleep_until(next_look) => false,
        };
        let known = shared.cluster().knows_everything();
        if is_news && known {
            tokio::time::sleep(GATHER).await;
        }
        let start = Instant::now();
        // Also when there is news all the time.
        let look = start >= next_look;
        let mut pause = config.check_every;
        if known {
            let changed = shared.cluster().take_changed();
            let halt = keeper.halt.clone();
            let result = {
                let keep = keeper.keep(&shared, changed, look);
                tokio::pin!(keep);
                tokio::select! {
                    result = &mut keep => result,
                    end = stopped(stop.as_mut(), &mut tasks) => {
                        // A search ends now, and a change of the rules as soon as
                        // it is done.
                        halt.send_replace(true);
                        let _ = keep.await;
                        break end;
                    }
                }
            };
            shared.ready.store(result.is_ok(), Ordering::Relaxed);
            if let Err(error) = &result {
                error!(%error, "the rules for services are not up to date");
            }
            if result.is_err() || !keeper.left_over.is_empty() {
                pause = pause.min(TRY_AGAIN);
            }
        }
        // A big cluster that changes all the time does not take all the time
        // of the node.
        let now = Instant::now();
        rest = now + start.elapsed();
        next_look = match look {
            true => now + pause,
            false => next_look.min(now + pause),
        };
    };
    // The ports are free when this function returns.
    tasks.shutdown().await;
    keeper.health.close().await;
    if goes_at_the_end(&config, &end) {
        nft.load(&remove(&config.table)).await?;
    }
    end
}

/// Whether the table goes. When the program did not want to end, services go
/// on working until its next start.
fn goes_at_the_end(config: &ServiceRulesConfig, end: &Result<(), Error>) -> bool {
    config.remove_at_stop && end.is_ok()
}

/// Waits until `stop` is done, or until one of the tasks ends, which none
/// does by itself.
async fn stopped(stop: impl Future<Output = ()>, tasks: &mut JoinSet<()>) -> Result<(), Error> {
    tokio::select! {
        () = stop => Ok(()),
        Some(end) = tasks.join_next() => {
            error!(?end, "a part of the program ended");
            Err(Error::Ended)
        }
    }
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
    /// Whether there is news that is not loaded.
    is_behind: bool,
    /// Chains that are empty and can be deleted.
    left_over: BTreeSet<String>,
    /// Services that `nft` does not take, and what it was asked about each.
    left_out: BTreeMap<Key, String>,
    /// The warnings that were said already.
    said: BTreeSet<String>,
    flows: Flows,
    health: HealthPorts,
    /// Set to true when a search for services has to end.
    halt: watch::Sender<bool>,
}

impl<'a> Keeper<'a> {
    fn new(config: &'a ServiceRulesConfig, nft: &'a Nft) -> Self {
        Self {
            config,
            nft,
            loaded: None,
            is_behind: false,
            left_over: BTreeSet::new(),
            left_out: BTreeMap::new(),
            said: BTreeSet::new(),
            flows: Flows::new(config.program_timeout),
            health: HealthPorts::new(config),
            halt: watch::Sender::new(false),
        }
    }

    /// Loads what is new. With `look` it first looks whether the rules are
    /// still there.
    async fn keep(&mut self, shared: &Shared, changed: bool, look: bool) -> Result<(), Error> {
        // News that could not be used is still there the next time.
        self.is_behind |= changed;
        if look {
            self.look().await?;
        }
        let ask_again = look && !self.left_out.is_empty();
        if !self.is_behind && self.loaded.is_some() && !self.health.has_failed() && !ask_again {
            return Ok(());
        }
        self.look_at_left_out(shared, look).await;
        let mut new = self.plan(shared);
        let old = self.loaded.take();
        let stepped = match &old {
            Some(old) => match self.step(&old.plan.table, &new.table).await {
                Ok(()) => Some(old.fixed.clone()),
                Err(error) => {
                    warn!(%error, "loading all rules again");
                    None
                }
            },
            None => None,
        };
        let fixed = match stepped {
            Some(fixed) => fixed,
            None => match self.load(&new.table).await {
                Ok(fixed) => fixed,
                Err(error) => {
                    if !self.leave_out(shared).await? {
                        return Err(error);
                    }
                    new = self.plan(shared);
                    self.load(&new.table).await?
                }
            },
        };
        if old.is_none_or(|old| old.plan.datagrams != new.datagrams) {
            self.flows.forget_stale(&new.datagrams).await;
        }
        self.health.set(&new.health, self.config).await;
        self.loaded = Some(Loaded { plan: new, fixed });
        self.is_behind = false;
        Ok(())
    }

    fn plan(&mut self, shared: &Shared) -> Plan {
        let left_out = self.left_out.keys().cloned().collect();
        let plan = plan(&shared.cluster(), self.config, &left_out);
        for warning in plan.warnings.difference(&self.said) {
            warn!("{warning}");
        }
        self.said.clone_from(&plan.warnings);
        plan
    }

    /// A script that loads these services and no others.
    fn only(&self, shared: &Shared, keys: &[Key]) -> String {
        let cluster = shared.cluster();
        let keys: BTreeSet<&Key> = keys.iter().collect();
        let others = cluster.services().map(|(key, _)| key);
        let others = others.filter(|key| !keys.contains(key)).cloned();
        let plan = plan(&cluster, self.config, &others.collect());
        plan.table.whole(self.config)
    }

    /// Asks `nft` about a script, unless the program has to stop.
    async fn check(&self, script: &str) -> Result<(), Error> {
        let mut halt = self.halt.subscribe();
        tokio::select! {
            result = self.nft.check(script) => result,
            _ = halt.wait_for(|halt| *halt) => Err(Error::Ended),
        }
    }

    /// Looks again at the services that are left out: at those that have
    /// changed, and with `all` at the others, too, as a refusal can have a
    /// reason that passes.
    async fn look_at_left_out(&mut self, shared: &Shared, all: bool) {
        for (key, before) in std::mem::take(&mut self.left_out) {
            let script = self.only(shared, std::slice::from_ref(&key));
            let is_new = script != before;
            if !is_new && !all {
                self.left_out.insert(key, before);
                continue;
            }
            match self.check(&script).await {
                Ok(()) => info!(service = ?key, "there are rules for this service again"),
                Err(error @ Error::Refused { .. }) => {
                    if is_new {
                        error!(service = ?key, %error, "there are still no rules for this service");
                    }
                    self.left_out.insert(key, script);
                }
                // This says nothing about the service.
                Err(_) => drop(self.left_out.insert(key, before)),
            }
        }
    }

    /// Finds the services because of which the rules cannot be loaded, by
    /// trying half of them at a time. Returns whether there are any. An error
    /// that is not a refusal says nothing about a service; then all stays as
    /// it is.
    async fn leave_out(&mut self, shared: &Shared) -> Result<bool, Error> {
        // Without any service there is nothing to refuse, unless it is not
        // about them.
        self.check(&self.only(shared, &[])).await?;
        let all: Vec<Key> = {
            let cluster = shared.cluster();
            let keys = cluster.services().map(|(key, _)| key);
            let is_in = |key: &&Key| !self.left_out.contains_key(*key);
            keys.filter(is_in).cloned().collect()
        };
        let mut parts = vec![all];
        let mut found = Vec::new();
        while let Some(mut part) = parts.pop() {
            let script = self.only(shared, &part);
            let error = match self.check(&script).await {
                Ok(()) => continue,
                Err(error @ Error::Refused { .. }) => error,
                Err(error) => return Err(error),
            };
            if part.len() > 1 {
                parts.push(part.split_off(part.len() / 2));
                parts.push(part);
            } else if let Some(key) = part.pop() {
                found.push((key, script, error));
            }
        }
        let is_any = !found.is_empty();
        for (key, script, error) in found {
            error!(service = ?key, %error, "there are no rules for this service");
            self.left_out.insert(key, script);
        }
        Ok(is_any)
    }

    /// Compares the chains that are always there with what they were. If
    /// they are not the same, everything is loaded again.
    async fn look(&mut self) -> Result<(), Error> {
        self.delete_left_over().await;
        let Some(loaded) = &self.loaded else {
            return Ok(());
        };
        let is_same = match self.fixed_chains().await {
            Ok(now) => now == loaded.fixed,
            // One of them is gone.
            Err(Error::Refused { .. }) => false,
            Err(error) => return Err(error),
        };
        if !is_same {
            warn!("somebody changed the rules for services; loading them again");
            self.loaded = None;
        }
        Ok(())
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

    /// Changes the table that is there, or makes a new one when there is none
    /// or that does not work.
    async fn change_or_replace(&mut self, new: &Table) -> Result<(), Error> {
        let [sets, maps] = fixed_names();
        let name = &self.config.table;
        // A listing that fails is no reason to give up: then all is replaced.
        let parts = self.nft.table(name, &sets, &maps).await;
        if let Some(old) = parts.ok().and_then(|parts| Table::read(name, &parts)) {
            match self.nft.load(&new.instead_of(&old, self.config)).await {
                Ok(()) => {
                    self.left_over = new.left_over(&old);
                    return Ok(());
                }
                // With many services this takes longer than a new table.
                Err(error @ (Error::Refused { .. } | Error::Timeout { .. })) => {
                    warn!(%error, "replacing the whole table");
                }
                Err(error) => return Err(error),
            }
        }
        self.nft.load(&new.whole(self.config)).await
    }

    async fn load(&mut self, new: &Table) -> Result<String, Error> {
        self.left_over.clear();
        let start = Instant::now();
        self.change_or_replace(new).await?;
        info!(took = ?start.elapsed(), "loaded the rules for services");
        let fixed = self.fixed_chains().await.unwrap_or_default();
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;

    /// A folder with a small `nft`. It writes down its arguments, refuses
    /// every script about an address that ends in `.66`, and keeps the others
    /// as `loaded`. `first` comes before that and can use `$script`.
    struct Small {
        folder: PathBuf,
        nft: Nft,
    }

    impl Small {
        fn new(name: &str, first: &str) -> Self {
            let folder = std::env::temp_dir().join(format!("cave-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&folder).unwrap();
            let script = format!(
                "#!/bin/sh\ncd {}\necho \"$*\" >> asked\nscript=$(cat)\n{first}\n\
                 case \"$*\" in *list*) exit 1;; esac\n\
                 case \"$script\" in *.66*) echo 'Error: too large' >&2; exit 1;; esac\n\
                 case \"$*\" in *-c*) ;; *) echo \"$script\" > loaded;; esac\n",
                folder.display()
            );
            let program = folder.join("nft");
            std::fs::write(&program, script).unwrap();
            std::fs::set_permissions(&program, PermissionsExt::from_mode(0o755)).unwrap();
            // A program that another test starts at this moment has the file
            // open until it runs, and as long it cannot be run itself.
            let mut try_it = std::process::Command::new(&program);
            try_it.arg("list").stdin(std::process::Stdio::null());
            while let Err(error) = try_it.status() {
                assert_eq!(error.kind(), std::io::ErrorKind::ExecutableFileBusy);
                std::thread::sleep(Duration::from_millis(1));
            }
            std::fs::remove_file(folder.join("asked")).unwrap();
            let nft = Nft::with(program, &folder.join("lock"));
            Self { folder, nft }
        }

        fn read(&self, file: &str) -> String {
            std::fs::read_to_string(self.folder.join(file)).unwrap_or_default()
        }

        fn write(&self, file: &str) {
            std::fs::write(self.folder.join(file), "").unwrap();
        }
    }

    impl Drop for Small {
        fn drop(&mut self) {
            for file in ["nft", "asked", "loaded", "lock", "trouble", "fixed"] {
                let _ = std::fs::remove_file(self.folder.join(file));
            }
            let _ = std::fs::remove_dir(&self.folder);
        }
    }

    fn put(shared: &Shared, name: &str, ip: &str) {
        let service: Service = serde_json::from_value(json!({
            "metadata": { "namespace": "shop", "name": name },
            "spec": { "clusterIP": ip, "ports": [{ "port": 80 }] },
        }))
        .unwrap();
        service.put(&mut shared.cluster());
    }

    fn shop(count: usize) -> Shared {
        let shared = Shared::default();
        for i in 1..=count {
            put(&shared, &format!("s{i}"), &format!("192.0.2.{i}"));
        }
        shared
    }

    /// One service that nft does not take is left out, and the others work.
    #[tokio::test]
    async fn a_service_that_is_refused_stands_alone() {
        let small = Small::new("alone", "");
        let config = ServiceRulesConfig::new("node-a");
        let shared = shop(20);
        put(&shared, "s7", "192.0.2.66");
        put(&shared, "s15", "198.51.100.66");
        let mut keeper = Keeper::new(&config, &small.nft);
        keeper.keep(&shared, true, false).await.unwrap();
        let text = small.read("loaded");
        for i in (1..=20).filter(|i| ![7, 15].contains(i)) {
            assert!(text.contains(&format!("192.0.2.{i} . tcp . 80")), "{i}");
        }
        assert_eq!(keeper.left_out.len(), 2);

        // It stays out while others change, and comes back when it is right.
        put(&shared, "s21", "192.0.2.21");
        keeper.keep(&shared, true, false).await.unwrap();
        assert!(small.read("loaded").contains("192.0.2.21"));
        assert_eq!(keeper.left_out.len(), 2);
        put(&shared, "s7", "192.0.2.77");
        keeper.keep(&shared, true, false).await.unwrap();
        assert!(small.read("loaded").contains("192.0.2.77"));
        assert_eq!(keeper.left_out.len(), 1);
    }

    /// When nft does not work at all, that says nothing about a service.
    #[tokio::test]
    async fn trouble_with_nft_is_not_about_a_service() {
        let kill = "case \"$*\" in *-c*) [ -e trouble ] && [ \"$script\" != \"${script#*all}\" ] \
                    && kill -9 $$;; esac";
        let kill = kill.replace("all}", "192.0.2.}");
        let small = Small::new("trouble", &kill);
        let config = ServiceRulesConfig::new("node-a");
        let shared = shop(8);
        put(&shared, "s3", "192.0.2.66");
        let mut keeper = Keeper::new(&config, &small.nft);
        small.write("trouble");
        assert!(keeper.keep(&shared, true, false).await.is_err());
        assert!(keeper.left_out.is_empty());
        assert_eq!(small.read("loaded"), "", "the old rules stay");
        std::fs::remove_file(small.folder.join("trouble")).unwrap();
        keeper.keep(&shared, false, false).await.unwrap();
        assert_eq!(keeper.left_out.len(), 1);
        assert!(small.read("loaded").contains("192.0.2.8 "));
    }

    /// Only the end with 1 is a refusal.
    #[tokio::test]
    async fn nft_ends_in_other_ways_than_with_a_refusal() {
        for end in ["exit 2", "exit 3", "exit 127", "kill -9 $$"] {
            let end = format!("case \"$*\" in *-c*) echo 'no memory' >&2; {end};; esac");
            let small = Small::new("ways", &end);
            let config = ServiceRulesConfig::new("node-a");
            let shared = shop(3);
            put(&shared, "s2", "192.0.2.66");
            let mut keeper = Keeper::new(&config, &small.nft);
            let error = keeper.keep(&shared, true, false).await.unwrap_err();
            assert!(matches!(error, Error::Start { .. }), "{end}: {error:?}");
            assert!(keeper.left_out.is_empty());
        }
    }

    /// A look that cannot be done says nothing about the rules, and news that
    /// comes at the same time is not lost.
    #[tokio::test]
    async fn a_look_without_an_answer_is_no_change() {
        let lists = r#"case "$*" in *-s\ list*)
            [ -e trouble ] && exit 2
            echo "chain $(cat fixed 2>/dev/null)"; exit 0;; esac"#;
        let small = Small::new("look", lists);
        let config = ServiceRulesConfig::new("node-a");
        let shared = shop(3);
        let mut keeper = Keeper::new(&config, &small.nft);
        keeper.keep(&shared, true, false).await.unwrap();
        // The small program does not have the real chains.
        let fixed = keeper.fixed_chains().await.unwrap();
        keeper.loaded.as_mut().unwrap().fixed = fixed;
        let loads = || small.read("asked").matches("-f -\n").count();
        let before = loads();
        small.write("trouble");
        put(&shared, "s4", "192.0.2.4");
        assert!(keeper.keep(&shared, true, true).await.is_err());
        assert!(keeper.loaded.is_some());
        assert_eq!(loads(), before);
        std::fs::remove_file(small.folder.join("trouble")).unwrap();
        keeper.keep(&shared, false, true).await.unwrap();
        let text = small.read("loaded");
        assert!(
            text.contains("192.0.2.4 ") && !text.contains("192.0.2.1 "),
            "{text}"
        );
        // One that was changed is loaded again as a whole.
        std::fs::write(small.folder.join("fixed"), "x").unwrap();
        keeper.keep(&shared, false, true).await.unwrap();
        assert!(small.read("loaded").contains("192.0.2.1 "));
    }

    /// Without an answer about a service that is left out, its change is
    /// still to be asked about.
    #[tokio::test]
    async fn a_service_that_is_left_out_waits_for_an_answer() {
        let small = Small::new(
            "wait",
            "case \"$*\" in *-c*) [ -e trouble ] && exit 2;; esac",
        );
        let config = ServiceRulesConfig::new("node-a");
        let shared = shop(3);
        put(&shared, "s2", "192.0.2.66");
        let mut keeper = Keeper::new(&config, &small.nft);
        keeper.keep(&shared, true, false).await.unwrap();
        let before = keeper.left_out.clone();
        small.write("trouble");
        put(&shared, "s2", "192.0.2.22");
        keeper.keep(&shared, true, false).await.unwrap();
        assert_eq!(keeper.left_out, before);
        std::fs::remove_file(small.folder.join("trouble")).unwrap();
        keeper.keep(&shared, true, false).await.unwrap();
        assert!(keeper.left_out.is_empty());
    }

    /// A refusal can have a reason that passes, so a look asks again.
    #[tokio::test]
    async fn a_service_comes_back_without_a_change() {
        let refuse = "[ -e trouble ] && case \"$script\" in \
                      *192.0.2.5\\ *) echo 'Error: no' >&2; exit 1;; esac";
        let small = Small::new("back", refuse);
        let config = ServiceRulesConfig::new("node-a");
        let shared = shop(8);
        let mut keeper = Keeper::new(&config, &small.nft);
        small.write("trouble");
        keeper.keep(&shared, true, false).await.unwrap();
        assert_eq!(keeper.left_out.len(), 1);
        std::fs::remove_file(small.folder.join("trouble")).unwrap();
        keeper.keep(&shared, false, false).await.unwrap();
        assert_eq!(keeper.left_out.len(), 1);
        keeper.keep(&shared, false, true).await.unwrap();
        assert!(keeper.left_out.is_empty());
        assert!(small.read("loaded").contains("192.0.2.5 "));
    }

    /// What `nft` says about a table with one chain.
    const THERE: &str = r#"case "$*" in *list\ chains*)
        echo '{"nftables": [{"chain": {"table": "cave_services", "name": "x"}}]}'; exit 0;; esac"#;

    #[tokio::test]
    async fn a_change_that_takes_too_long_is_not_the_end() {
        let slow = r#"case "$*" in *list*) ;; *)
            case "$script" in *delete\ table*) ;; *) exec sleep 60;; esac;; esac"#;
        let mut small = Small::new("slow", &format!("{THERE}\n{slow}"));
        small.nft.limit = Duration::from_secs(1);
        let config = ServiceRulesConfig::new("node-a");
        let shared = shop(3);
        let mut keeper = Keeper::new(&config, &small.nft);
        keeper.keep(&shared, true, false).await.unwrap();
        assert!(small.read("loaded").contains("192.0.2.3 "));
        assert!(keeper.left_out.is_empty());
    }

    /// The clients of session affinity are not asked for.
    #[tokio::test]
    async fn the_start_asks_for_chains_and_its_own_sets() {
        let small = Small::new("start", THERE);
        let config = ServiceRulesConfig::new("node-a");
        let mut keeper = Keeper::new(&config, &small.nft);
        keeper.keep(&shop(1), true, false).await.unwrap();
        let asked = small.read("asked");
        let lists: Vec<&str> = asked.lines().filter(|l| l.starts_with("-j")).collect();
        assert_eq!(lists.len(), 1 + fixed_names().concat().len(), "{asked}");
        assert_eq!(lists[0], "-j list chains inet");
        let one = |line: &&str| {
            line.starts_with("-j list set inet ") || line.starts_with("-j list map inet ")
        };
        assert!(lists[1..].iter().all(one), "{asked}");
    }

    /// A stop does not wait for a search among many services.
    #[tokio::test]
    async fn a_stop_ends_a_search() {
        let slow = r#"case "$*" in *-c*) exec sleep 60;; esac"#;
        let small = Small::new("stop", slow);
        let config = ServiceRulesConfig::new("node-a");
        let shared = shop(3);
        put(&shared, "s2", "192.0.2.66");
        let mut keeper = Keeper::new(&config, &small.nft);
        let halt = keeper.halt.clone();
        let stop = async {
            tokio::time::sleep(Duration::from_millis(300)).await;
            halt.send_replace(true);
        };
        let both = async { tokio::join!(keeper.keep(&shared, true, false), stop) };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(5), both)
            .await
            .expect("it ends");
        assert!(result.is_err());
        assert!(keeper.left_out.is_empty());
    }

    #[test]
    fn the_table_goes_only_at_a_stop() {
        let mut config = ServiceRulesConfig::new("node-a");
        assert!(!goes_at_the_end(&config, &Ok(())));
        config.remove_at_stop = true;
        assert!(goes_at_the_end(&config, &Ok(())));
        assert!(!goes_at_the_end(&config, &Err(Error::Ended)));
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
