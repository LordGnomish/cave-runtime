// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The layer between the control loops and the apiserver: quantities,
//! selectors, the queue, the store of an informer, the lease and the gate in
//! front of every write.

mod common;

use cave_scheduler::client::{
    gate::{gated, WriteGate},
    informer::{Delta, Source, Store},
    leader::{LeaderConfig, LeaderElector},
    quantity::Quantity,
    queue::WorkQueue,
    selector::{node_term_matches, tolerates, Selector},
};
use common::fake::FakeServer;
use k8s_openapi::api::coordination::v1::Lease;
use k8s_openapi::api::core::v1::{ConfigMap, Node, NodeSelectorTerm, Taint, Toleration};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::LabelSelector;
use kube::api::{ListParams, PostParams, WatchEvent, WatchParams};
use kube::Api;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

fn from<T: serde::de::DeserializeOwned>(v: Value) -> T {
    serde_json::from_value(v).expect("a value of the type")
}

fn cm(name: &str, uid: &str, rv: u64) -> ConfigMap {
    from(
        json!({"metadata": {"name": name, "namespace": "default", "uid": uid,
        "resourceVersion": rv.to_string()}}),
    )
}

#[test]
fn quantities_round_up_and_print_canonically() {
    let q = |s: &str| Quantity::parse(s).expect(s);
    assert_eq!(q("100m").milli(), 100);
    assert_eq!(q("1500u").milli(), 2, "a part of a millicore counts as one");
    assert_eq!(q("2").milli(), 2000);
    assert_eq!(q("1Gi").value(), 1 << 30);
    assert_eq!(q("1.5Ki").value(), 1536);
    assert_eq!(q("1e3").value(), 1000);
    assert_eq!(q("5M").value(), 5_000_000);
    assert_eq!(q("1m").value(), 1);
    assert_eq!(q("0").value(), 0);
    assert!(Quantity::parse("ten").is_none());
    assert!(Quantity::parse("").is_none());
    assert_eq!((q("500m") + q("500m")).to_string(), "1");
    assert_eq!((q("128Mi") + q("128Mi")).to_string(), "256Mi");
    assert_eq!((q("1Gi") + q("512Mi")).to_string(), "1536Mi");
    assert_eq!((q("250m") + q("1")).to_string(), "1250m");
}

#[test]
fn label_selectors() {
    let labels = [("app".to_string(), "web".to_string())].into();
    let sel = |v: Value| Selector::of(Some(&from::<LabelSelector>(v)));
    assert!(sel(json!({"matchLabels": {"app": "web"}})).matches(&labels));
    assert!(!sel(json!({"matchLabels": {"app": "db"}})).matches(&labels));
    assert!(
        sel(json!({})).matches(&labels),
        "an empty selector selects all"
    );
    assert!(sel(json!({})).is_empty());
    assert!(
        !Selector::of(None).matches(&labels),
        "no selector selects nothing"
    );
    let expr = |op: &str, vals: Value| {
        sel(json!({"matchExpressions": [{"key": "tier", "operator": op, "values": vals}]}))
    };
    assert!(!expr("In", json!(["a"])).matches(&labels));
    assert!(
        expr("NotIn", json!(["a"])).matches(&labels),
        "an absent key is not in the set"
    );
    assert!(expr("DoesNotExist", json!([])).matches(&labels));
    assert!(!expr("Exists", json!([])).matches(&labels));
}

#[test]
fn node_selector_terms() {
    let node: Node =
        from(json!({"metadata": {"name": "n1", "labels": {"cores": "8", "zone": "a"}}}));
    let term = |v: Value| node_term_matches(&from::<NodeSelectorTerm>(v), &node);
    assert!(term(
        json!({"matchExpressions": [{"key": "cores", "operator": "Gt", "values": ["4"]}]})
    ));
    assert!(!term(
        json!({"matchExpressions": [{"key": "cores", "operator": "Lt", "values": ["4"]}]})
    ));
    assert!(!term(
        json!({"matchExpressions": [{"key": "none", "operator": "Gt", "values": ["4"]}]})
    ));
    assert!(term(
        json!({"matchFields": [{"key": "metadata.name", "operator": "In", "values": ["n1"]}]})
    ));
    assert!(!term(json!({})), "an empty term matches no node");
}

#[test]
fn tolerations() {
    let taint: Taint = from(json!({"key": "gpu", "value": "yes", "effect": "NoSchedule"}));
    let t = |v: Value| tolerates(&from::<Toleration>(v), &taint);
    assert!(t(json!({"key": "gpu", "operator": "Exists"})));
    assert!(
        t(json!({"operator": "Exists"})),
        "no key and Exists tolerates all"
    );
    assert!(
        t(json!({"key": "gpu", "value": "yes"})),
        "Equal is the default"
    );
    assert!(!t(json!({"key": "gpu", "value": "no"})));
    assert!(!t(
        json!({"key": "gpu", "operator": "Exists", "effect": "NoExecute"})
    ));
}

#[tokio::test(start_paused = true)]
async fn the_queue_holds_a_key_once_and_not_while_it_is_worked_on() {
    let q: WorkQueue<&'static str> = WorkQueue::new();
    q.add("a");
    q.add("a");
    q.add("b");
    assert_eq!(q.len(), 2);
    assert_eq!(q.get().await, Some("a"));
    q.add("a");
    assert_eq!(q.get().await, Some("b"));
    assert_eq!(q.len(), 0, "a waits until its worker is done");
    q.done(&"a");
    assert_eq!(q.get().await, Some("a"));
    q.done(&"a");

    q.add_after("late", Duration::from_secs(10));
    q.add_after("late", Duration::from_secs(5));
    let t0 = tokio::time::Instant::now();
    assert_eq!(q.get().await, Some("late"));
    assert_eq!(t0.elapsed().as_secs(), 5, "the earlier time wins");
    q.done(&"late");

    assert_eq!(q.retry("x"), Duration::from_millis(5));
    assert_eq!(q.retry("x"), Duration::from_millis(10));
    q.forget(&"x");
    assert_eq!(q.retry("x"), Duration::from_millis(5));
    q.close();
    assert_eq!(q.get().await, None);
}

#[test]
fn the_store_knows_its_own_writes_and_never_goes_back() {
    let store: Store<ConfigMap> = Store::new();
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let log = seen.clone();
    store.on_change(move |d| {
        log.lock().unwrap().push(match d {
            Delta::Added(o) => format!("+{}", o.metadata.uid.as_deref().unwrap()),
            Delta::Updated(_, o) => format!("~{}", o.metadata.resource_version.as_deref().unwrap()),
            Delta::Deleted(o) => format!("-{}", o.metadata.uid.as_deref().unwrap()),
        })
    });
    let take = || std::mem::take(&mut *seen.lock().unwrap());

    store.wrote(cm("a", "u1", 5));
    assert_eq!(take(), ["+u1"]);
    store.apply(cm("a", "u1", 5));
    store.apply(cm("a", "u1", 4));
    assert!(take().is_empty(), "the watch brings what is known already");
    store.apply(cm("a", "u1", 7));
    assert_eq!(take(), ["~7"]);
    store.delete(cm("a", "u1", 8));
    assert_eq!(take(), ["-u1"]);
    store.wrote(cm("a", "u1", 6));
    assert!(
        take().is_empty(),
        "an answer that comes late does not bring it back"
    );
    assert!(store.get("default/a").is_none());

    // A list replaces the store: what it does not have is gone, unless it was
    // written after the list was read.
    store.apply(cm("old", "u2", 9));
    store.wrote(cm("new", "u3", 20));
    take();
    store.replace(vec![cm("a", "u4", 11)], 15);
    let mut got = take();
    got.sort();
    assert_eq!(got, ["+u4", "-u2"]);
    assert!(store.get("default/new").is_some());

    // The same name with another uid is another object.
    store.apply(cm("a", "u5", 30));
    assert_eq!(take(), ["-u4", "+u5"]);
}

fn leader(client: kube::Client, id: &str) -> LeaderElector {
    LeaderElector::new(
        client,
        LeaderConfig {
            namespace: "kube-system".into(),
            name: "test".into(),
            identity: id.into(),
            lease_duration: Duration::from_secs(3),
            renew_deadline: Duration::from_secs(2),
            retry_period: Duration::from_millis(200),
        },
    )
}

#[tokio::test]
async fn one_leads_and_the_other_takes_over_when_it_stops() {
    let server = FakeServer::start().await;
    let (a, b) = (leader(server.client(), "a"), leader(server.client(), "b"));
    let (stop_a, stop_b) = (CancellationToken::new(), CancellationToken::new());
    let gate_a = a.acquire(&stop_a).await.expect("a leads");
    let leases: Api<Lease> = Api::namespaced(server.client(), "kube-system");
    let spec = leases.get("test").await.unwrap().spec.unwrap();
    assert_eq!(spec.holder_identity.as_deref(), Some("a"));
    assert_eq!(spec.lease_transitions, Some(0));

    let sb = stop_b.clone();
    let waiting = tokio::spawn(async move { b.acquire(&sb).await });
    tokio::time::sleep(Duration::from_millis(3500)).await;
    assert!(!waiting.is_finished(), "a renews, so b waits");
    assert!(gate_a.may_write());

    a.release(&gate_a).await;
    assert!(!gate_a.may_write());
    let gate_b = tokio::time::timeout(Duration::from_secs(2), waiting)
        .await
        .unwrap()
        .unwrap();
    assert!(gate_b.unwrap().may_write());
    let spec = leases.get("test").await.unwrap().spec.unwrap();
    assert_eq!(spec.holder_identity.as_deref(), Some("b"));
    assert_eq!(spec.lease_transitions, Some(1));
}

#[tokio::test]
async fn who_cannot_renew_stops_writing_before_the_lease_is_free() {
    let server = FakeServer::start().await;
    let a = leader(server.client(), "a");
    let stop = CancellationToken::new();
    let gate = a.acquire(&stop).await.expect("a leads");
    let client = gated(server.client(), gate.clone());
    let maps: Api<ConfigMap> = Api::namespaced(client, "default");
    let new = |n: &str| from::<ConfigMap>(json!({"metadata": {"name": n}}));
    maps.create(&PostParams::default(), &new("one"))
        .await
        .expect("the leader writes");

    server.fail_when(|r| r.path.contains("/leases").then_some(503));
    let t0 = tokio::time::Instant::now();
    gate.lost().await;
    assert!(
        t0.elapsed() < Duration::from_secs(3),
        "it knows before others may take the lease"
    );
    assert!(maps
        .create(&PostParams::default(), &new("two"))
        .await
        .is_err());
    maps.list(&ListParams::default())
        .await
        .expect("reading stays possible");
    assert_eq!(
        server.count("POST", "configmaps"),
        1,
        "nothing was sent after the loss"
    );
}

#[tokio::test]
async fn a_renewal_that_met_a_conflict_gives_no_more_time() {
    let server = FakeServer::start().await;
    let a = leader(server.client(), "a");
    let stop = CancellationToken::new();
    let gate = a.acquire(&stop).await.expect("a leads");

    // Once is no loss: the next renewal finds the newest version.
    let left = std::sync::atomic::AtomicU32::new(1);
    server.fail_when(move |r| {
        use std::sync::atomic::Ordering::SeqCst;
        let one = r.method == "PUT"
            && r.path.contains("/leases")
            && left
                .fetch_update(SeqCst, SeqCst, |n| n.checked_sub(1))
                .is_ok();
        one.then_some(409)
    });
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert!(gate.may_write());

    // Always: the lease still names this program, but it runs out.
    server.fail_when(|r| (r.method == "PUT" && r.path.contains("/leases")).then_some(409));
    tokio::time::timeout(Duration::from_secs(3), gate.lost())
        .await
        .expect("it stops before others may take the lease");
}

#[tokio::test]
async fn a_server_that_asks_to_wait_is_asked_again() {
    let server = FakeServer::start().await;
    let left = Arc::new(Mutex::new(2));
    server.fail_when(move |r| {
        let mut n = left.lock().unwrap();
        (r.path.contains("configmaps") && *n > 0).then(|| {
            *n -= 1;
            429
        })
    });
    let maps: Api<ConfigMap> =
        Api::namespaced(gated(server.client(), WriteGate::open()), "default");
    maps.create(
        &PostParams::default(),
        &from(json!({"metadata": {"name": "a"}})),
    )
    .await
    .expect("the third try is accepted");
    assert_eq!(server.count("POST", "configmaps"), 3);
}

#[tokio::test]
async fn an_informer_survives_an_expired_watch() {
    let server = FakeServer::start().await;
    let maps: Api<ConfigMap> = Api::namespaced(server.client(), "default");
    let new = |n: &str| from::<ConfigMap>(json!({"metadata": {"name": n}}));
    maps.create(&PostParams::default(), &new("a"))
        .await
        .unwrap();
    let store = Arc::new(Store::<ConfigMap>::new());
    let stop = CancellationToken::new();
    store.clone().spawn(
        Api::all(server.client()),
        ListParams::default(),
        stop.clone(),
    );
    store.synced().await;
    assert!(store.get("default/a").is_some());

    // The watch ends, and what it missed is no longer in the history.
    server.break_watches(true);
    maps.delete("a", &Default::default()).await.unwrap();
    maps.create(&PostParams::default(), &new("b"))
        .await
        .unwrap();
    server.compact();
    server.break_watches(false);
    common::eventually("the list after 410", || async {
        store.get("default/a").is_none() && store.get("default/b").is_some()
    })
    .await;
    stop.cancel();
}

#[tokio::test]
async fn a_resource_the_server_does_not_have_is_empty_for_now() {
    let server = FakeServer::start().await;
    server.create("configmaps", json!({"metadata": {"name": "a"}}));
    server.fail_when(|r| (r.resource == "configmaps").then_some(404));
    let store: Arc<Store<ConfigMap>> = Arc::default();
    let stop = CancellationToken::new();
    let api: Api<ConfigMap> = Api::all(server.client());
    store
        .clone()
        .spawn(api, ListParams::default(), stop.clone());
    tokio::time::timeout(Duration::from_secs(2), store.synced())
        .await
        .expect("nobody waits for it");
    assert!(store.is_empty());
    server.fail_nothing();
    common::eventually("it is there later", || async { store.len() == 1 }).await;
    // Once it was there, a 404 says nothing about the objects.
    server.fail_when(|r| (r.resource == "configmaps").then_some(404));
    server.compact();
    server.break_watches(true);
    server.break_watches(false);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(store.len(), 1);
    stop.cancel();
}

/// A server that goes silent: the first list and the first watch never
/// answer, those after them do.
struct Silent {
    lists: Mutex<u32>,
    watches: Mutex<u32>,
}

impl Source<ConfigMap> for Silent {
    fn list(
        &self,
        _: ListParams,
    ) -> futures::future::BoxFuture<'static, kube::Result<kube::core::ObjectList<ConfigMap>>> {
        let mut n = self.lists.lock().unwrap();
        *n += 1;
        if *n == 1 {
            return Box::pin(std::future::pending());
        }
        let list = json!({"apiVersion": "v1", "kind": "ConfigMapList",
            "metadata": {"resourceVersion": "5"}, "items": [cm("a", "1", 5)]});
        Box::pin(async move { Ok(from(list)) })
    }

    fn watch(
        &self,
        _: WatchParams,
        _: String,
    ) -> futures::future::BoxFuture<
        'static,
        kube::Result<futures::stream::BoxStream<'static, kube::Result<WatchEvent<ConfigMap>>>>,
    > {
        use futures::StreamExt;
        let mut n = self.watches.lock().unwrap();
        *n += 1;
        let news = vec![Ok(WatchEvent::Added(cm("b", "2", 6)))];
        let first = *n == 1;
        Box::pin(async move {
            Ok(if first {
                futures::stream::pending().boxed()
            } else {
                futures::stream::iter(news)
                    .chain(futures::stream::pending())
                    .boxed()
            })
        })
    }
}

#[tokio::test(start_paused = true)]
async fn a_connection_that_goes_silent_is_given_up() {
    let source = Silent {
        lists: Mutex::new(0),
        watches: Mutex::new(0),
    };
    let store: Arc<Store<ConfigMap>> = Arc::default();
    let stop = CancellationToken::new();
    store
        .clone()
        .spawn(source, ListParams::default(), stop.clone());
    tokio::time::timeout(Duration::from_secs(130), store.synced())
        .await
        .expect("a second list");
    let start = tokio::time::Instant::now();
    while store.get("default/b").is_none() {
        assert!(start.elapsed() < Duration::from_secs(310), "a second watch");
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    stop.cancel();
}

#[tokio::test]
async fn very_long_times_and_work_that_panics_end_no_worker() {
    let q: Arc<WorkQueue<&'static str>> = Arc::default();
    q.add_after("in ages", Duration::from_secs(i64::MAX as u64));
    q.add_after("in ages", Duration::MAX);
    q.add("bad");
    let done: Arc<Mutex<Vec<&str>>> = Arc::default();
    let (d, stop) = (done.clone(), CancellationToken::new());
    let work = tokio::spawn(q.clone().work("test", 1, stop.clone(), move |k| {
        let d = d.clone();
        async move {
            let first = {
                let mut d = d.lock().unwrap();
                d.push(k);
                d.iter().filter(|x| **x == k).count() == 1
            };
            assert!(k != "bad" || !first, "the first time it goes wrong");
            Ok::<_, String>(())
        }
    }));
    q.add("good");
    common::eventually("the other key, and the same one again", || async {
        let d = done.lock().unwrap();
        d.contains(&"good") && d.iter().filter(|k| **k == "bad").count() == 2
    })
    .await;
    stop.cancel();
    work.await.unwrap();
}
