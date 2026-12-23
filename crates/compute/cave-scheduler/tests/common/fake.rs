// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! An apiserver in memory: the calls the control loops make, with the rules
//! they lean on (resource versions, conflicts, finalizers, graceful deletion,
//! the status subresource, bindings, an expired watch). No defaults and no
//! validation.

use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::json;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::watch;

/// One request, as the server saw it.
#[derive(Clone, Debug)]
pub struct Seen {
    pub method: String,
    pub path: String,
    pub resource: String,
    pub subresource: String,
    /// The bearer token, which the tests use as the name of the caller.
    pub caller: String,
}

type Key = (String, String, String, String); // group, resource, namespace, name
type FailFn = Box<dyn Fn(&Seen) -> Option<u16> + Send + Sync>;

#[derive(Default)]
struct Data {
    rv: u64,
    compacted: u64,
    objects: BTreeMap<Key, Value>,
    history: Vec<(u64, &'static str, Key, Value)>,
}

struct Inner {
    data: Mutex<Data>,
    changed: watch::Sender<u64>,
    seen: Mutex<Vec<Seen>>,
    fail: Mutex<Option<FailFn>>,
    broken: AtomicBool,
    collects: AtomicBool,
    break_now: watch::Sender<u64>,
    port: u16,
}

#[derive(Clone)]
pub struct FakeServer(Arc<Inner>);

/// Group, version, resource, kind, namespaced.
const RESOURCES: &[(&str, &str, &str, &str, bool)] = &[
    ("", "v1", "pods", "Pod", true),
    ("", "v1", "nodes", "Node", false),
    ("", "v1", "namespaces", "Namespace", false),
    ("", "v1", "services", "Service", true),
    ("", "v1", "configmaps", "ConfigMap", true),
    ("", "v1", "secrets", "Secret", true),
    ("", "v1", "events", "Event", true),
    ("", "v1", "endpoints", "Endpoints", true),
    ("", "v1", "serviceaccounts", "ServiceAccount", true),
    ("", "v1", "persistentvolumes", "PersistentVolume", false),
    (
        "",
        "v1",
        "persistentvolumeclaims",
        "PersistentVolumeClaim",
        true,
    ),
    ("", "v1", "resourcequotas", "ResourceQuota", true),
    (
        "",
        "v1",
        "replicationcontrollers",
        "ReplicationController",
        true,
    ),
    ("apps", "v1", "deployments", "Deployment", true),
    ("apps", "v1", "replicasets", "ReplicaSet", true),
    ("apps", "v1", "statefulsets", "StatefulSet", true),
    ("apps", "v1", "daemonsets", "DaemonSet", true),
    (
        "apps",
        "v1",
        "controllerrevisions",
        "ControllerRevision",
        true,
    ),
    ("batch", "v1", "jobs", "Job", true),
    ("batch", "v1", "cronjobs", "CronJob", true),
    (
        "policy",
        "v1",
        "poddisruptionbudgets",
        "PodDisruptionBudget",
        true,
    ),
    (
        "discovery.k8s.io",
        "v1",
        "endpointslices",
        "EndpointSlice",
        true,
    ),
    ("coordination.k8s.io", "v1", "leases", "Lease", true),
    ("events.k8s.io", "v1", "events", "Event", true),
    (
        "storage.k8s.io",
        "v1",
        "storageclasses",
        "StorageClass",
        false,
    ),
    ("storage.k8s.io", "v1", "csinodes", "CSINode", false),
];

fn now() -> String {
    chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

fn api_version(group: &str, version: &str) -> String {
    if group.is_empty() {
        version.into()
    } else {
        format!("{group}/{version}")
    }
}

fn status(code: u16, reason: &str, message: impl Into<String>) -> Response {
    let mut r = (
        StatusCode::from_u16(code).unwrap(),
        axum::Json(
            json!({"kind": "Status", "apiVersion": "v1", "status": "Failure",
            "code": code, "reason": reason, "message": message.into()}),
        ),
    )
        .into_response();
    if code == 429 {
        r.headers_mut().insert("retry-after", "0".parse().unwrap());
    }
    r
}

fn merge(target: &mut Value, patch: &Value, strategic: bool) {
    let Some(p) = patch.as_object() else {
        *target = patch.clone();
        return;
    };
    if !target.is_object() {
        *target = Value::Object(Map::new());
    }
    let t = target.as_object_mut().unwrap();
    for (k, v) in p {
        let by = match k.as_str() {
            "conditions" => Some("type"),
            "ownerReferences" => Some("uid"),
            _ => None,
        };
        if let Some(field) = k.strip_prefix("$deleteFromPrimitiveList/") {
            let gone = v.as_array().unwrap();
            if let Some(list) = t.get_mut(field).and_then(|l| l.as_array_mut()) {
                list.retain(|x| !gone.contains(x));
            }
        } else if v.is_null() {
            t.remove(k);
        } else if let (true, "finalizers", Some(new)) = (strategic, k.as_str(), v.as_array()) {
            let list = t.entry(k.clone()).or_insert_with(|| json!([]));
            let list = list.as_array_mut().unwrap();
            for f in new {
                if !list.contains(f) {
                    list.push(f.clone());
                }
            }
        } else if let (true, Some(by), Some(items)) = (strategic, by, v.as_array()) {
            let list = t.entry(k.clone()).or_insert_with(|| json!([]));
            let list = list.as_array_mut().unwrap();
            for item in items {
                let at = list.iter().position(|x| x[by] == item[by]);
                match (at, item["$patch"] == "delete") {
                    (Some(i), true) => {
                        list.remove(i);
                    }
                    (Some(i), false) => merge(&mut list[i], item, true),
                    (None, false) => list.push(item.clone()),
                    (None, true) => {}
                }
            }
        } else {
            merge(t.entry(k.clone()).or_insert(Value::Null), v, strategic);
        }
    }
}

fn labels_match(sel: &str, obj: &Value) -> bool {
    sel.split(',')
        .filter(|s| !s.is_empty())
        .all(|s| match s.split_once('=') {
            Some((k, v)) => {
                obj["metadata"]["labels"][k].as_str() == Some(v.trim_start_matches('='))
            }
            None => !obj["metadata"]["labels"][s].is_null(),
        })
}

fn fields_match(sel: &str, obj: &Value) -> bool {
    sel.split(',').filter(|s| !s.is_empty()).all(|s| {
        let (k, v) = s.split_once('=').unwrap();
        let (k, not) = (k.trim_end_matches('!'), k.ends_with('!'));
        let at = k.split('.').fold(obj, |o, p| &o[p]);
        (at.as_str().unwrap_or("") == v) != not
    })
}

impl Data {
    fn put(&mut self, kind: &'static str, key: Key, mut obj: Value) -> Value {
        self.rv += 1;
        obj["metadata"]["resourceVersion"] = json!(self.rv.to_string());
        if kind == "DELETED" {
            self.objects.remove(&key);
        } else {
            self.objects.insert(key.clone(), obj.clone());
        }
        self.history.push((self.rv, kind, key, obj.clone()));
        obj
    }

    /// Stores a changed object, or takes it away when it waited for its last
    /// finalizer.
    fn change(&mut self, key: Key, obj: Value) -> Value {
        let m = &obj["metadata"];
        let waits = m["finalizers"].as_array().is_some_and(|f| !f.is_empty())
            || obj["spec"]["finalizers"]
                .as_array()
                .is_some_and(|f| !f.is_empty())
            || m["deletionGracePeriodSeconds"].as_i64().unwrap_or(0) > 0;
        let gone = !m["deletionTimestamp"].is_null() && !waits;
        self.put(if gone { "DELETED" } else { "MODIFIED" }, key, obj)
    }

    fn delete(&mut self, key: Key, opts: &Value) -> Result<Value, Response> {
        let Some(mut obj) = self.objects.get(&key).cloned() else {
            return Err(status(404, "NotFound", format!("{} not found", key.3)));
        };
        let pre = &opts["preconditions"];
        for f in ["uid", "resourceVersion"] {
            if !pre[f].is_null() && pre[f] != obj["metadata"][f] {
                return Err(status(409, "Conflict", format!("precondition {f} failed")));
            }
        }
        let mut finalizers: Vec<Value> = obj["metadata"]["finalizers"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let want = match opts["propagationPolicy"].as_str() {
            Some("Orphan") => Some("orphan"),
            Some("Foreground") => Some("foregroundDeletion"),
            _ => None,
        };
        if opts["propagationPolicy"].is_string() {
            finalizers.retain(|f| f != "orphan" && f != "foregroundDeletion");
        }
        finalizers.extend(want.map(|w| json!(w)));
        let deleting = !obj["metadata"]["deletionTimestamp"].is_null();
        let mut grace = 0;
        if key.1 == "pods" {
            let ends = matches!(
                obj["status"]["phase"].as_str(),
                Some("Succeeded" | "Failed")
            );
            if !obj["spec"]["nodeName"].is_null() && !ends {
                grace = opts["gracePeriodSeconds"]
                    .as_i64()
                    .or(obj["spec"]["terminationGracePeriodSeconds"].as_i64())
                    .unwrap_or(30);
            }
        }
        let before = obj.clone();
        obj["metadata"]["finalizers"] = json!(finalizers);
        if key.1 == "namespaces" {
            obj["status"]["phase"] = json!("Terminating");
        }
        if !deleting {
            obj["metadata"]["deletionTimestamp"] = json!(now());
        }
        obj["metadata"]["deletionGracePeriodSeconds"] = json!(grace);
        if deleting && before == obj {
            return Ok(obj);
        }
        Ok(self.change(key, obj))
    }
}

impl FakeServer {
    pub async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let me = FakeServer(Arc::new(Inner {
            data: Mutex::new(Data {
                rv: 1,
                ..Default::default()
            }),
            changed: watch::channel(0).0,
            seen: Mutex::default(),
            fail: Mutex::new(None),
            broken: AtomicBool::new(false),
            collects: AtomicBool::new(false),
            break_now: watch::channel(0).0,
            port,
        }));
        let app = axum::Router::new().fallback(handle).with_state(me.clone());
        tokio::spawn(async move { axum::serve(listener, app).await });
        for ns in ["default", "kube-system", "kube-node-lease"] {
            me.create("namespaces", json!({"metadata": {"name": ns}}));
        }
        me
    }

    pub fn client(&self) -> kube::Client {
        self.client_as("test")
    }

    /// A client whose requests carry `name`.
    pub fn client_as(&self, name: &str) -> kube::Client {
        let mut c = kube::Config::new(format!("http://127.0.0.1:{}", self.0.port).parse().unwrap());
        c.auth_info.token = Some(name.to_string().into());
        super::kube_client(c)
    }

    /// Answers the requests for which `f` gives a code with that code.
    pub fn fail_when(&self, f: impl Fn(&Seen) -> Option<u16> + Send + Sync + 'static) {
        *self.0.fail.lock().unwrap() = Some(Box::new(f));
    }

    pub fn fail_nothing(&self) {
        *self.0.fail.lock().unwrap() = None;
    }

    /// Ends every watch and refuses new ones and lists until it is told `false`.
    pub fn break_watches(&self, broken: bool) {
        self.0.broken.store(broken, Ordering::SeqCst);
        self.0.break_now.send_modify(|n| *n += 1);
    }

    /// Says that it deletes what belongs to a deleted object itself, as
    /// cave-apiserver does. It does not do it.
    pub fn say_that_it_collects(&self) {
        self.0.collects.store(true, Ordering::SeqCst);
    }

    /// Forgets the history: a watch from before gets 410.
    pub fn compact(&self) {
        let mut d = self.0.data.lock().unwrap();
        d.compacted = d.rv;
        d.history.clear();
    }

    pub fn seen(&self) -> Vec<Seen> {
        self.0.seen.lock().unwrap().clone()
    }

    pub fn forget_seen(&self) {
        self.0.seen.lock().unwrap().clear();
    }

    pub fn count(&self, method: &str, resource: &str) -> usize {
        self.seen()
            .iter()
            .filter(|s| s.method == method && s.resource == resource)
            .count()
    }

    /// Puts an object in place directly, without a request.
    pub fn create(&self, resource: &str, obj: Value) -> Value {
        let r = RESOURCES.iter().find(|r| r.2 == resource).unwrap();
        let ns = if r.4 {
            obj["metadata"]["namespace"].as_str().unwrap_or("default")
        } else {
            ""
        }
        .to_string();
        self.insert(r, &ns, obj)
            .unwrap_or_else(|_| panic!("cannot create {resource}"))
    }

    fn insert(
        &self,
        r: &(&str, &str, &str, &str, bool),
        ns: &str,
        mut obj: Value,
    ) -> Result<Value, Response> {
        let mut d = self.0.data.lock().unwrap();
        if !ns.is_empty() {
            let of = d
                .objects
                .get(&(String::new(), "namespaces".into(), String::new(), ns.into()));
            match of {
                None => {
                    return Err(status(
                        404,
                        "NotFound",
                        format!("namespaces \"{ns}\" not found"),
                    ));
                }
                Some(n) if n["status"]["phase"] == "Terminating" => {
                    return Err(status(403, "Forbidden", "because it is being terminated"));
                }
                _ => {}
            }
        }
        if let Some(prefix) = obj["metadata"]["generateName"].as_str() {
            if obj["metadata"]["name"].is_null() {
                // As kube-apiserver does: a name that is taken is drawn again.
                let name = std::iter::repeat_with(|| {
                    let suffix = uuid::Uuid::new_v4().simple().to_string();
                    format!("{prefix}{}", &suffix[..5])
                })
                .find(|name| {
                    let (g, plural) = (r.0.to_string(), r.2.to_string());
                    !d.objects
                        .contains_key(&(g, plural, ns.to_string(), name.clone()))
                });
                obj["metadata"]["name"] = json!(name);
            }
        }
        let name = obj["metadata"]["name"]
            .as_str()
            .expect("a name")
            .to_string();
        let key = (
            r.0.to_string(),
            r.2.to_string(),
            ns.to_string(),
            name.clone(),
        );
        if d.objects.contains_key(&key) {
            return Err(status(
                409,
                "AlreadyExists",
                format!("{} \"{name}\" already exists", r.2),
            ));
        }
        obj["apiVersion"] = json!(api_version(r.0, r.1));
        obj["kind"] = json!(r.3);
        let m = &mut obj["metadata"];
        if !ns.is_empty() {
            m["namespace"] = json!(ns);
        }
        m["uid"] = json!(uuid::Uuid::new_v4().to_string());
        if m["creationTimestamp"].is_null() {
            m["creationTimestamp"] = json!(now());
        }
        m["generation"] = json!(1);
        if r.2 == "pods" && obj["status"]["phase"].is_null() {
            obj["status"]["phase"] = json!("Pending");
        }
        if r.2 == "namespaces" {
            obj["metadata"]["labels"]["kubernetes.io/metadata.name"] = json!(name);
            obj["spec"]["finalizers"] = json!(["kubernetes"]);
            obj["status"]["phase"] = json!("Active");
        }
        if r.2 == "jobs" {
            let uid = obj["metadata"]["uid"].clone();
            if obj["spec"]["manualSelector"] != json!(true) {
                obj["spec"]["selector"]["matchLabels"] =
                    json!({"batch.kubernetes.io/controller-uid": uid});
                let l = &mut obj["spec"]["template"]["metadata"]["labels"];
                for k in ["controller-uid", "batch.kubernetes.io/controller-uid"] {
                    l[k] = uid.clone();
                }
                for k in ["job-name", "batch.kubernetes.io/job-name"] {
                    l[k] = json!(name);
                }
            }
        }
        let out = d.put("ADDED", key, obj);
        self.0.changed.send_replace(d.rv);
        Ok(out)
    }

    /// Deletes an object directly, as `kubectl delete` with this policy.
    pub fn delete(&self, resource: &str, ns: &str, name: &str, policy: Option<&str>) {
        let r = RESOURCES.iter().find(|r| r.2 == resource).unwrap();
        let mut d = self.0.data.lock().unwrap();
        let key = (r.0.to_string(), resource.into(), ns.into(), name.into());
        let _ = d.delete(key, &json!({"propagationPolicy": policy}));
        self.0.changed.send_replace(d.rv);
    }

    pub fn get(&self, resource: &str, ns: &str, name: &str) -> Option<Value> {
        self.list(resource).into_iter().find(|o| {
            o["metadata"]["name"] == name && o["metadata"]["namespace"].as_str().unwrap_or("") == ns
        })
    }

    pub fn list(&self, resource: &str) -> Vec<Value> {
        let d = self.0.data.lock().unwrap();
        d.objects
            .iter()
            .filter(|(k, _)| k.1 == resource)
            .map(|(_, v)| v.clone())
            .collect()
    }

    /// Changes an object in place; a different `spec` counts the generation up.
    pub fn edit(&self, resource: &str, ns: &str, name: &str, f: impl FnOnce(&mut Value)) {
        let mut d = self.0.data.lock().unwrap();
        let key = d
            .objects
            .keys()
            .find(|k| k.1 == resource && k.2 == ns && k.3 == name)
            .cloned()
            .unwrap_or_else(|| panic!("{resource} {ns}/{name}"));
        let mut obj = d.objects[&key].clone();
        let spec = obj["spec"].clone();
        f(&mut obj);
        if obj["spec"] != spec {
            obj["metadata"]["generation"] =
                json!(obj["metadata"]["generation"].as_i64().unwrap_or(0) + 1);
        }
        d.change(key, obj);
        self.0.changed.send_replace(d.rv);
    }

    #[allow(clippy::too_many_arguments)]
    fn write(
        &self,
        req: &Seen,
        r: &(&str, &str, &str, &str, bool),
        ns: &str,
        name: Option<&str>,
        headers: &HeaderMap,
        body: Bytes,
        q: &HashMap<String, String>,
    ) -> Result<Value, Response> {
        let body: Value = if body.is_empty() {
            json!({})
        } else {
            serde_json::from_slice(&body).map_err(|e| status(400, "BadRequest", e.to_string()))?
        };
        let sub = req.subresource.as_str();
        if req.method == "POST" && sub.is_empty() {
            return self.insert(r, ns, body);
        }
        let mut d = self.0.data.lock().unwrap();
        let out = (|| {
            let Some(name) = name else {
                let keys: Vec<Key> = d
                    .objects
                    .iter()
                    .filter(|(k, v)| {
                        k.0 == r.0
                            && k.1 == r.2
                            && (ns.is_empty() || k.2 == ns)
                            && labels_match(q.get("labelSelector").map_or("", |s| s), v)
                    })
                    .map(|(k, _)| k.clone())
                    .collect();
                for k in keys {
                    let _ = d.delete(k, &body);
                }
                return Ok(json!({"kind": "Status", "apiVersion": "v1", "status": "Success"}));
            };
            let key = (
                r.0.to_string(),
                r.2.to_string(),
                ns.to_string(),
                name.to_string(),
            );
            if req.method == "DELETE" {
                return d.delete(key, &body);
            }
            let Some(old) = d.objects.get(&key).cloned() else {
                return Err(status(
                    404,
                    "NotFound",
                    format!("{} \"{name}\" not found", r.2),
                ));
            };
            let mut new = match (req.method.as_str(), sub) {
                ("POST", "binding") => {
                    if !old["spec"]["nodeName"].is_null()
                        || !old["metadata"]["deletionTimestamp"].is_null()
                    {
                        return Err(status(409, "Conflict", "the pod has a node or is going"));
                    }
                    let mut o = old.clone();
                    o["spec"]["nodeName"] = body["target"]["name"].clone();
                    merge(
                        &mut o,
                        &json!({"status": {"conditions": [{"type": "PodScheduled",
                        "status": "True", "lastTransitionTime": now(), "reason": null, "message": null}]}}),
                        true,
                    );
                    d.change(key, o);
                    return Ok(json!({"kind": "Status", "apiVersion": "v1", "status": "Success"}));
                }
                ("PATCH", _) => {
                    let kind = headers["content-type"].to_str().unwrap();
                    let mut o = old.clone();
                    merge(&mut o, &body, kind.contains("strategic"));
                    o
                }
                _ => body,
            };
            for f in ["uid", "resourceVersion"] {
                let v = &new["metadata"][f];
                if !v.is_null() && v != "" && *v != old["metadata"][f] {
                    return Err(status(
                        409,
                        "Conflict",
                        format!("{f} is not the current one"),
                    ));
                }
            }
            match sub {
                "status" => {
                    let (s, notes) = (
                        new["status"].clone(),
                        new["metadata"]["annotations"].clone(),
                    );
                    new = old.clone();
                    new["status"] = s;
                    if r.2 == "deployments" && !notes.is_null() {
                        new["metadata"]["annotations"] = notes;
                    }
                }
                "finalize" => {
                    let f = new["spec"]["finalizers"].clone();
                    new = old.clone();
                    new["spec"]["finalizers"] = f;
                }
                _ => {
                    new["status"] = old["status"].clone();
                    for f in [
                        "creationTimestamp",
                        "generation",
                        "deletionTimestamp",
                        "deletionGracePeriodSeconds",
                    ] {
                        new["metadata"][f] = old["metadata"][f].clone();
                    }
                    if new["spec"] != old["spec"] {
                        new["metadata"]["generation"] =
                            json!(old["metadata"]["generation"].as_i64().unwrap_or(0) + 1);
                    }
                }
            }
            for f in ["apiVersion", "kind"] {
                new[f] = old[f].clone();
            }
            new["metadata"]["uid"] = old["metadata"]["uid"].clone();
            new["metadata"]["resourceVersion"] = old["metadata"]["resourceVersion"].clone();
            if new == old {
                return Ok(old);
            }
            Ok(d.change(key, new))
        })();
        self.0.changed.send_replace(d.rv);
        out
    }

    fn watch(
        &self,
        r: &(&str, &str, &str, &str, bool),
        ns: String,
        q: HashMap<String, String>,
        meta: bool,
    ) -> Response {
        let mut from: u64 = q
            .get("resourceVersion")
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        let me = self.clone();
        let mut changed = self.0.changed.subscribe();
        let mut broken = self.0.break_now.subscribe();
        broken.mark_unchanged();
        let (group, resource) = (r.0.to_string(), r.2.to_string());
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<Result<Bytes, std::io::Error>>();
        tokio::spawn(async move {
            loop {
                let mut out = Vec::new();
                {
                    let d = me.0.data.lock().unwrap();
                    if from < d.compacted {
                        let e = json!({"type": "ERROR", "object": {"kind": "Status", "apiVersion": "v1",
                            "status": "Failure", "code": 410, "reason": "Expired", "message": "too old"}});
                        let _ = tx.send(Ok(format!("{e}\n").into()));
                        return;
                    }
                    let at = d.history.partition_point(|h| h.0 <= from);
                    for (rv, kind, k, o) in &d.history[at..] {
                        from = *rv;
                        if k.0 == group
                            && k.1 == resource
                            && (ns.is_empty() || k.2 == ns)
                            && labels_match(q.get("labelSelector").map_or("", |s| s), o)
                            && fields_match(q.get("fieldSelector").map_or("", |s| s), o)
                        {
                            let o = if meta { only_metadata(o) } else { o.clone() };
                            out.push(format!("{}\n", json!({"type": kind, "object": o})));
                        }
                    }
                }
                for line in out {
                    if tx.send(Ok(line.into())).is_err() {
                        return;
                    }
                }
                tokio::select! {
                    _ = changed.changed() => {}
                    _ = broken.changed() => {
                        let _ = tx.send(Err(std::io::Error::other("the connection ends")));
                        return;
                    }
                    _ = tx.closed() => return,
                }
            }
        });
        let stream =
            futures::stream::unfold(rx, |mut rx| async { rx.recv().await.map(|x| (x, rx)) });
        Response::builder()
            .header("content-type", "application/json")
            .body(Body::from_stream(stream))
            .unwrap()
    }
}

fn only_metadata(o: &Value) -> Value {
    json!({"apiVersion": "meta.k8s.io/v1", "kind": "PartialObjectMetadata", "metadata": o["metadata"]})
}

fn discovery(path: &str) -> Option<Value> {
    let mut groups: BTreeMap<&str, &str> = BTreeMap::new();
    for r in RESOURCES {
        groups.insert(r.0, r.1);
    }
    let parts: Vec<&str> = path.trim_matches('/').split('/').collect();
    let list = |group: &str, version: &str| {
        let verbs = [
            "create",
            "delete",
            "deletecollection",
            "get",
            "list",
            "patch",
            "update",
            "watch",
        ];
        let items: Vec<Value> = RESOURCES
            .iter()
            .filter(|r| r.0 == group)
            .map(|r| {
                json!({"name": r.2, "singularName": "", "namespaced": r.4, "kind": r.3, "verbs": verbs})
            })
            .collect();
        json!({"kind": "APIResourceList", "apiVersion": "v1",
            "groupVersion": api_version(group, version), "resources": items})
    };
    match parts.as_slice() {
        ["api"] => Some(
            json!({"kind": "APIVersions", "versions": ["v1"], "serverAddressByClientCIDRs": []}),
        ),
        ["apis"] => {
            let g: Vec<Value> = groups
                .iter()
                .filter(|(g, _)| !g.is_empty())
                .map(|(g, v)| {
                    let gv = json!({"groupVersion": api_version(g, v), "version": v});
                    json!({"name": g, "versions": [gv], "preferredVersion": gv})
                })
                .collect();
            Some(json!({"kind": "APIGroupList", "apiVersion": "v1", "groups": g}))
        }
        ["api", "v1"] => Some(list("", "v1")),
        ["apis", g, v] => Some(list(g, v)),
        _ => None,
    }
}

async fn handle(State(me): State<FakeServer>, req: Request) -> Response {
    let (head, body) = req.into_parts();
    let path = head.uri.path().to_string();
    if path == "/version" {
        let mut answer = axum::Json(json!({"major": "1", "minor": "36"})).into_response();
        if me.0.collects.load(Ordering::SeqCst) {
            let what = "dependents, namespaces".parse().unwrap();
            answer.headers_mut().insert("cave-collects", what);
        }
        return answer;
    }
    if head.method == Method::GET {
        if let Some(d) = discovery(&path) {
            return axum::Json(d).into_response();
        }
    }
    let q: HashMap<String, String> = url_query(head.uri.query().unwrap_or(""));
    let mut parts: Vec<&str> = path.trim_matches('/').split('/').collect();
    let group = if parts[0] == "api" {
        parts.drain(..2);
        String::new()
    } else {
        let g = parts[1].to_string();
        parts.drain(..3);
        g
    };
    let mut ns = String::new();
    if parts[0] == "namespaces" && parts.len() > 2 && !["status", "finalize"].contains(&parts[2]) {
        ns = parts[1].into();
        parts.drain(..2);
    }
    let seen = Seen {
        method: head.method.to_string(),
        path: path.clone(),
        resource: parts[0].into(),
        subresource: parts.get(2).copied().unwrap_or("").into(),
        caller: head
            .headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .unwrap_or("")
            .into(),
    };
    me.0.seen.lock().unwrap().push(seen.clone());
    let fails = me.0.fail.lock().unwrap().as_ref().and_then(|f| f(&seen));
    if let Some(code) = fails {
        return status(
            code,
            if code == 409 { "Conflict" } else { "" },
            "as the test asked",
        );
    }
    let Some(r) = RESOURCES.iter().find(|r| r.0 == group && r.2 == parts[0]) else {
        return status(404, "NotFound", path);
    };
    let name = parts.get(1).copied();
    let accept = head
        .headers
        .get("accept")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let meta = accept.contains("as=PartialObjectMetadata");
    if head.method == Method::GET {
        if name.is_none() && me.0.broken.load(Ordering::SeqCst) {
            return status(503, "ServiceUnavailable", "as the test asked");
        }
        if q.get("watch").is_some_and(|w| w == "true" || w == "1") {
            return me.watch(r, ns, q, meta);
        }
        let d = me.0.data.lock().unwrap();
        if let Some(name) = name {
            let key = (group, r.2.to_string(), ns, name.to_string());
            return match d.objects.get(&key) {
                Some(o) if seen.subresource == "scale" => axum::Json(json!({"kind": "Scale",
                    "apiVersion": "autoscaling/v1", "metadata": o["metadata"],
                    "spec": {"replicas": o["spec"]["replicas"]}, "status": {"replicas": 0}}))
                .into_response(),
                Some(o) if meta => axum::Json(only_metadata(o)).into_response(),
                Some(o) => axum::Json(o.clone()).into_response(),
                None => status(404, "NotFound", format!("{} \"{name}\" not found", r.2)),
            };
        }
        let items: Vec<Value> = d
            .objects
            .iter()
            .filter(|(k, v)| {
                k.0 == r.0
                    && k.1 == r.2
                    && (ns.is_empty() || k.2 == ns)
                    && labels_match(q.get("labelSelector").map_or("", |s| s), v)
                    && fields_match(q.get("fieldSelector").map_or("", |s| s), v)
            })
            .map(|(_, v)| if meta { only_metadata(v) } else { v.clone() })
            .collect();
        return axum::Json(
            json!({"kind": format!("{}List", r.3), "apiVersion": api_version(r.0, r.1),
            "metadata": {"resourceVersion": d.rv.to_string()}, "items": items}),
        )
        .into_response();
    }
    let created = head.method == Method::POST;
    let body = axum::body::to_bytes(body, usize::MAX).await.unwrap();
    match me.write(&seen, r, &ns, name, &head.headers, body, &q) {
        Ok(v) => {
            let code = if created {
                StatusCode::CREATED
            } else {
                StatusCode::OK
            };
            (code, axum::Json(if meta { only_metadata(&v) } else { v })).into_response()
        }
        Err(e) => e,
    }
}

fn url_query(q: &str) -> HashMap<String, String> {
    let decode = |s: &str| {
        let b = s.replace('+', " ").into_bytes();
        let (mut out, mut i) = (Vec::new(), 0);
        while i < b.len() {
            if b[i] == b'%' {
                let hex = std::str::from_utf8(&b[i + 1..i + 3]).unwrap();
                out.push(u8::from_str_radix(hex, 16).unwrap());
                i += 3;
            } else {
                out.push(b[i]);
                i += 1;
            }
        }
        String::from_utf8(out).unwrap()
    };
    q.split('&')
        .filter(|s| !s.is_empty())
        .map(|kv| {
            let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
            (decode(k), decode(v))
        })
        .collect()
}
