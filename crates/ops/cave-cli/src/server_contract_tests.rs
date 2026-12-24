// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! `cavectl` and the server understand each other.
//!
//! Every verb of `cavectl etcd` and `cavectl apiserver` is parsed and run the
//! way `main` does it, against the routers of cave-etcd and cave-apiserver,
//! which listen on the loopback device in this process. A case says what the
//! server has to answer, or has to hold afterwards: a status of 200 alone does
//! not show that a key or a range arrived the way it was meant.

use super::{Cli, run};
use axum::body::{Body, to_bytes};
use axum::extract::{Request, State};
use axum::middleware::{Next, from_fn_with_state};
use axum::response::Response;
use base64::{Engine, engine::general_purpose::STANDARD};
use cave_apiserver::resources::{ConfigMap, ObjectMeta, Resource};
use cave_apiserver::store::ResourceStore;
use cave_etcd::models::{
    KeyValue, LeaseGrantRequest, MemberAddRequest, PutRequest, RangeRequest, WatchConfig,
};
use cave_etcd::store::KvStore;
use cavectl::kube::kinds::path as apiserver_resource_path;
use clap::{CommandFactory, Parser};
use parking_lot::Mutex;
use serde_json::Value;
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

/// The status and the body of the answers, JSON where they are JSON.
type Answers = Arc<Mutex<Vec<(u16, Value)>>>;

/// The routers of the server, with a few keys and objects behind them.
struct Server {
    url: String,
    etcd: Arc<KvStore>,
    apiserver: Arc<ResourceStore>,
    answers: Answers,
}

/// The lease and the second member every server starts with.
const LEASE: i64 = 7;
const SECOND_MEMBER: u64 = 101;

impl Server {
    async fn start() -> Self {
        let etcd = Arc::new(KvStore::new());
        etcd.lease_grant(&LeaseGrantRequest {
            ttl: 60,
            id: Some(LEASE),
        });
        for (key, value, lease) in [
            ("/a/1", "one", None),
            ("/a/2", "two", None),
            ("/b", "three", None),
            ("/leased", "four", Some(LEASE)),
        ] {
            etcd.put(&PutRequest {
                key: key.into(),
                value: value.into(),
                lease,
                prev_kv: false,
            });
        }
        let second = etcd.member_add(&MemberAddRequest {
            peer_ur_ls: vec!["http://192.0.2.2:2380".into()],
            is_learner: false,
        });
        assert_eq!(second.member.id, SECOND_MEMBER);

        let apiserver = cave_apiserver::new_state();
        for (name, namespace) in [("one", "default"), ("two", "demo")] {
            apiserver
                .create(Resource::ConfigMap(ConfigMap {
                    api_version: "v1".into(),
                    kind: "ConfigMap".into(),
                    metadata: ObjectMeta::new(name, namespace),
                    data: HashMap::new(),
                }))
                .unwrap();
        }

        let answers = Answers::default();
        let app = cave_apiserver::router(apiserver.clone())
            .merge(cave_etcd::router(etcd.clone()))
            .layer(from_fn_with_state(answers.clone(), record));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        Self {
            url,
            etcd,
            apiserver,
            answers,
        }
    }

    /// Runs `cavectl <args>` and returns the answer of the server to it.
    async fn ask(&self, args: &[&str]) -> Result<(u16, Value), String> {
        // A table is the server's own answer to another question, and
        // `tests/kubernetes_objects.rs` has it.
        let line = [
            &["cavectl", "--server", &self.url, "--format", "json"][..],
            args,
        ]
        .concat();
        let cli = Cli::try_parse_from(line).map_err(|e| format!("not a command: {e}"))?;
        // What `run` makes of the answer is not the subject here.
        let _ = run(cli).await;
        let mut answers = std::mem::take(&mut *self.answers.lock());
        match (answers.pop(), answers.len()) {
            (Some(answer), 0) => Ok(answer),
            (answer, more) => Err(format!("not one request: {answer:?} and {more} more")),
        }
    }

    /// The row of `key`, if there is one.
    fn row(&self, key: &str) -> Option<KeyValue> {
        let found = self.etcd.range(&RangeRequest {
            key: key.into(),
            range_end: None,
            limit: None,
            revision: None,
            keys_only: false,
            count_only: false,
        });
        found.unwrap().kvs.pop()
    }

    fn has(&self, key: &str) -> bool {
        self.row(key).is_some()
    }

    fn has_lease(&self, id: i64) -> bool {
        self.etcd.lease_leases().leases.iter().any(|l| l.id == id)
    }

    /// The watch an answer to `etcd watch` names.
    fn watch(&self, answer: &Value) -> Option<WatchConfig> {
        self.etcd.get_watch_config(answer["watch_id"].as_i64()?)
    }

    fn has_configmap(&self, namespace: &str, name: &str) -> bool {
        self.apiserver.get("ConfigMap", namespace, name).is_ok()
    }
}

async fn record(State(answers): State<Answers>, request: Request, next: Next) -> Response {
    let (head, body) = next.run(request).await.into_parts();
    let bytes = to_bytes(body, usize::MAX).await.unwrap();
    let answer = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()));
    answers.lock().push((head.status.as_u16(), answer));
    Response::from_parts(head, Body::from(bytes))
}

/// The values in an answer to `etcd get`, in its order. The server writes the
/// base-64 text of a value as the list of its bytes.
fn values(answer: &Value) -> Vec<String> {
    let rows = answer["kvs"].as_array().unwrap();
    rows.iter()
        .map(|row| {
            let text: Vec<u8> = serde_json::from_value(row["value"].clone()).unwrap();
            String::from_utf8(STANDARD.decode(text).unwrap()).unwrap()
        })
        .collect()
}

/// The names of the objects in an answer to `apiserver get <resource>`.
fn names(answer: &Value) -> Vec<&str> {
    let mut names: Vec<_> = answer["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|object| object["metadata"]["name"].as_str())
        .collect();
    names.sort_unstable();
    names
}

struct Case {
    /// The command line, without `cavectl`.
    args: &'static [&'static str],
    /// Whether the answer, and the server after it, are what the line asks for.
    understood: fn(&Server, &Value) -> bool,
}

const ETCD: &[Case] = &[
    Case {
        args: &["etcd", "get", "/a/1"],
        understood: |_, answer| values(answer) == ["one"],
    },
    Case {
        args: &["etcd", "get", "/a/", "--prefix"],
        understood: |_, answer| values(answer) == ["one", "two"],
    },
    // Every key: the way etcd's own client lists a store.
    Case {
        args: &["etcd", "get", "", "--prefix"],
        understood: |_, answer| values(answer) == ["one", "two", "three", "four"],
    },
    Case {
        args: &["etcd", "put", "/c", "five"],
        understood: |server, _| {
            server
                .row("/c")
                .is_some_and(|row| row.value_str() == "five" && row.lease.is_none())
        },
    },
    Case {
        args: &["etcd", "put", "/c", "five", "--lease", "7"],
        understood: |server, _| server.row("/c").is_some_and(|row| row.lease == Some(LEASE)),
    },
    // A lease of 0 is no lease (rpc.proto, PutRequest.lease).
    Case {
        args: &["etcd", "put", "/c", "five", "--lease", "0"],
        understood: |server, _| server.row("/c").is_some_and(|row| row.lease.is_none()),
    },
    Case {
        args: &["etcd", "del", "/a/1"],
        understood: |server, answer| {
            answer["deleted"] == 1 && !server.has("/a/1") && server.has("/a/2")
        },
    },
    Case {
        args: &["etcd", "del", "/a/", "--prefix"],
        understood: |server, answer| {
            answer["deleted"] == 2 && !server.has("/a/1") && !server.has("/a/2") && server.has("/b")
        },
    },
    Case {
        args: &["etcd", "compact", "3"],
        understood: |server, _| server.etcd.compaction_revision() == 3,
    },
    Case {
        args: &["etcd", "watch", "/b"],
        understood: |server, answer| {
            server
                .watch(answer)
                .is_some_and(|watch| watch.key == b"/b" && watch.range_end.is_none())
        },
    },
    Case {
        args: &["etcd", "watch", "/a/", "--prefix"],
        understood: |server, answer| {
            server.watch(answer).is_some_and(|watch| {
                watch.key == b"/a/" && watch.range_end.as_deref() == Some(b"/a0".as_slice())
            })
        },
    },
    Case {
        args: &["etcd", "lease", "grant", "--ttl", "30"],
        understood: |server, answer| {
            answer["TTL"] == 30 && answer["ID"].as_i64().is_some_and(|id| server.has_lease(id))
        },
    },
    Case {
        args: &["etcd", "lease", "revoke", "7"],
        understood: |server, _| !server.has_lease(LEASE) && !server.has("/leased"),
    },
    Case {
        args: &["etcd", "lease", "keepalive", "7"],
        understood: |_, answer| answer["ID"] == LEASE && answer["TTL"] == 60,
    },
    Case {
        args: &["etcd", "lease", "ttl", "7"],
        understood: |_, answer| answer["ID"] == LEASE && answer["grantedTTL"] == 60,
    },
    Case {
        args: &["etcd", "lease", "list"],
        understood: |_, answer| answer["leases"][0]["ID"] == LEASE,
    },
    Case {
        args: &["etcd", "member", "list"],
        understood: |_, answer| answer["members"][1]["id"] == SECOND_MEMBER,
    },
    Case {
        args: &[
            "etcd",
            "member",
            "add",
            "--peer-url",
            "http://192.0.2.3:2380",
        ],
        understood: |server, _| {
            let members = server.etcd.member_list().members;
            members.len() == 3
                && members[2].peer_urls == ["http://192.0.2.3:2380"]
                && !members[2].is_learner
        },
    },
    Case {
        args: &["etcd", "member", "remove", "101"],
        understood: |server, _| server.etcd.member_list().members.len() == 1,
    },
    Case {
        args: &["etcd", "snapshot"],
        understood: |_, answer| {
            answer["blob"]
                .as_array()
                .is_some_and(|blob| !blob.is_empty())
        },
    },
    Case {
        args: &["etcd", "defrag"],
        understood: |_, answer| answer["header"].is_object(),
    },
    Case {
        args: &["etcd", "status"],
        understood: |_, answer| answer["dbSize"] == 4,
    },
    Case {
        args: &["etcd", "version"],
        understood: |_, answer| answer["etcdserver"].is_string(),
    },
    Case {
        args: &["etcd", "parity"],
        understood: |_, answer| answer["module"] == "cave-etcd",
    },
];

/// One config map, `three` in the namespace `default`.
const MANIFEST: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/manifests/one.yaml");

const APISERVER: &[Case] = &[
    Case {
        args: &["apiserver", "apply", "-f", MANIFEST],
        understood: |server, answer| {
            answer["metadata"]["name"] == "three" && server.has_configmap("default", "three")
        },
    },
    Case {
        args: &["apiserver", "get", "configmaps"],
        understood: |_, answer| names(answer) == ["one"],
    },
    Case {
        args: &["apiserver", "get", "configmaps", "-n", "demo"],
        understood: |_, answer| names(answer) == ["two"],
    },
    Case {
        args: &["apiserver", "get", "cm", "two", "-n", "demo"],
        understood: |_, answer| answer["metadata"]["name"] == "two",
    },
    Case {
        args: &["apiserver", "get", "configmaps", "-A"],
        understood: |_, answer| names(answer) == ["one", "two"],
    },
    Case {
        args: &["apiserver", "delete", "configmap", "two", "-n", "demo"],
        understood: |server, _| {
            !server.has_configmap("demo", "two") && server.has_configmap("default", "one")
        },
    },
    Case {
        args: &["apiserver", "api-versions"],
        understood: |_, answer| answer["kind"] == "APIGroupList",
    },
    Case {
        args: &["apiserver", "api-resources"],
        understood: |_, answer| answer["kind"] == "APIResourceList",
    },
    Case {
        args: &["apiserver", "version"],
        understood: |_, answer| answer["gitVersion"].is_string(),
    },
    Case {
        args: &["apiserver", "healthz"],
        understood: |_, answer| answer == "ok",
    },
    Case {
        args: &["apiserver", "readyz"],
        understood: |_, answer| answer == "ok",
    },
    Case {
        args: &["apiserver", "parity"],
        understood: |_, answer| answer["module"] == "cave-apiserver",
    },
];

/// What `cavectl apiserver` calls a resource, and the kind of the list the
/// server answers with.
const RESOURCES: &[(&str, &str)] = &[
    ("namespaces", "NamespaceList"),
    ("nodes", "NodeList"),
    ("persistentvolumes", "PersistentVolumeList"),
    ("pods", "PodList"),
    ("services", "ServiceList"),
    ("configmaps", "ConfigMapList"),
    ("secrets", "SecretList"),
    ("serviceaccounts", "ServiceAccountList"),
    ("events", "EventList"),
    ("endpoints", "EndpointsList"),
    ("persistentvolumeclaims", "PersistentVolumeClaimList"),
    ("resourcequotas", "ResourceQuotaList"),
    ("limitranges", "LimitRangeList"),
    ("deployments", "DeploymentList"),
    ("statefulsets", "StatefulSetList"),
    ("daemonsets", "DaemonSetList"),
    ("replicasets", "ReplicaSetList"),
    ("jobs", "JobList"),
    ("cronjobs", "CronJobList"),
    ("ingresses", "IngressList"),
    ("networkpolicies", "NetworkPolicyList"),
    ("storageclasses", "StorageClassList"),
    ("csinodes", "CSINodeList"),
    ("leases", "LeaseList"),
    ("endpointslices", "EndpointSliceList"),
    ("poddisruptionbudgets", "PodDisruptionBudgetList"),
    ("controllerrevisions", "ControllerRevisionList"),
    ("replicationcontrollers", "ReplicationControllerList"),
    ("roles", "RoleList"),
    ("rolebindings", "RoleBindingList"),
    ("clusterroles", "ClusterRoleList"),
    ("clusterrolebindings", "ClusterRoleBindingList"),
];

/// Runs each case against a server of its own; the ones that fail, one a line.
async fn misunderstood(cases: &[Case]) -> String {
    let mut lines = Vec::new();
    for case in cases {
        let server = Server::start().await;
        match server.ask(case.args).await {
            Ok((200..=299, answer)) if (case.understood)(&server, &answer) => {}
            Ok((status, answer)) => {
                lines.push(format!("{}: {status} {answer}", case.args.join(" ")));
            }
            Err(e) => lines.push(format!("{}: {e}", case.args.join(" "))),
        }
    }
    lines.join("\n")
}

#[tokio::test]
async fn the_server_understands_every_etcd_verb() {
    let lines = misunderstood(ETCD).await;
    assert!(lines.is_empty(), "\n{lines}");
}

#[tokio::test]
async fn the_server_understands_every_apiserver_verb() {
    let lines = misunderstood(APISERVER).await;
    assert!(lines.is_empty(), "\n{lines}");
}

#[tokio::test]
async fn create_namespace_creates_a_namespace() {
    let server = Server::start().await;
    let (status, answer) = server
        .ask(&["apiserver", "create-namespace", "new"])
        .await
        .unwrap();
    assert_eq!(status, 201, "{answer}");
    assert!(server.apiserver.get("Namespace", "", "new").is_ok());
}

#[tokio::test]
async fn the_server_has_every_resource_cavectl_knows() {
    let server = Server::start().await;
    for (resource, list) in RESOURCES {
        for all in [&[][..], &["-A"]] {
            let args = [&["apiserver", "get", resource][..], all].concat();
            let (status, answer) = server.ask(&args).await.unwrap();
            assert_eq!(
                (status, &answer["kind"]),
                (200, &(*list).into()),
                "{args:?}"
            );
        }
        for verb in ["get", "delete"] {
            let args = ["apiserver", verb, resource, "missing"];
            let (status, answer) = server.ask(&args).await.unwrap();
            assert_eq!((status, &answer["kind"]), (404, &"Status".into()));
            assert_eq!(answer["details"]["name"], "missing", "{args:?}");
            let message = answer["message"].as_str().unwrap();
            assert!(message.starts_with(resource), "{args:?}: {message}");
        }
    }
}

#[test]
fn cavectl_accepts_the_resources_its_help_names() {
    let cli = Cli::command();
    let apiserver = cli.find_subcommand("apiserver").unwrap();
    let get = apiserver.find_subcommand("get").unwrap();
    let resource = get.get_arguments().find(|a| a.get_id() == "resource");
    let help = resource.unwrap().get_help().unwrap().to_string();
    let (_, resources) = help.split_once(": ").unwrap();
    let unknown: Vec<_> = resources
        .split(", ")
        .filter(|resource| apiserver_resource_path(resource, None, None).is_err())
        .collect();
    assert!(unknown.is_empty(), "{unknown:?}");
}

/// A name with a `?` or a `/` in it is still one name, not a shorter one with
/// a query behind it and not a deeper path.
#[tokio::test]
async fn a_name_stays_one_part_of_the_path() {
    let server = Server::start().await;
    for name in ["one?x", "one#x", "x/../one", "%6fne"] {
        let args = ["apiserver", "delete", "configmap", name];
        let (status, answer) = server.ask(&args).await.unwrap();
        let expected = format!("configmaps \"{name}\" not found");
        assert_eq!((status, &answer["message"]), (404, &expected.into()));
        assert!(server.has_configmap("default", "one"), "{name}");
    }
}

/// The end of the prefix `п` is `d0 c0`, which is no text. The server keeps
/// its keys as text; it must not take another bound for this one, least of all
/// when it deletes.
#[tokio::test]
async fn a_prefix_ends_where_it_ends_in_any_script() {
    let server = Server::start().await;
    for key in ["п1", "п2", "р", "я", "語"] {
        let put = server.ask(&["etcd", "put", key, key]).await.unwrap();
        assert_eq!(put.0, 200);
    }
    let (_, found) = server.ask(&["etcd", "get", "п", "--prefix"]).await.unwrap();
    assert_eq!(values(&found), ["п1", "п2"]);
    let (_, gone) = server.ask(&["etcd", "del", "п", "--prefix"]).await.unwrap();
    assert_eq!(gone["deleted"], 2);
    assert!(["р", "я", "語"].iter().all(|key| server.has(key)));
}

/// A verb that is added has to get a case above.
#[test]
fn every_etcd_and_apiserver_verb_has_a_case() {
    fn leaves(command: &clap::Command, path: String, verbs: &mut BTreeSet<String>) {
        if !command.has_subcommands() {
            verbs.insert(path);
            return;
        }
        for sub in command.get_subcommands() {
            leaves(sub, format!("{path} {}", sub.get_name()), verbs);
        }
    }
    let cli = Cli::command();
    let mut verbs = BTreeSet::new();
    for group in ["etcd", "apiserver"] {
        leaves(
            cli.find_subcommand(group).unwrap(),
            group.into(),
            &mut verbs,
        );
    }

    let cases = ETCD.iter().chain(APISERVER).map(|case| case.args.join(" "));
    // These have a test of their own: one above, and one for the two requests
    // of the other in `tests/kubernetes_objects.rs`.
    let own = ["apiserver create-namespace", "apiserver describe"].map(String::from);
    let covered: Vec<String> = cases.chain(own).collect();
    verbs.retain(|verb| !covered.iter().any(|line| line.starts_with(verb.as_str())));
    assert!(verbs.is_empty(), "without a case: {verbs:?}");
}

/// The shell lines of the quickstart call programs that exist, with commands
/// and options that exist.
#[test]
fn the_quickstart_names_commands_cavectl_has() {
    let page = include_str!("../../../../docs/quickstart.md");
    let mut commands = 0;
    for block in page.split("```bash\n").skip(1) {
        let (block, _) = block.split_once("```").unwrap();
        for line in block.replace("\\\n", " ").lines() {
            let line = line.split(" #").next().unwrap_or_default();
            let mut words = line
                .split_whitespace()
                .skip_while(|word| word.contains('='))
                .filter(|word| *word != "&")
                .peekable();
            let program = words.peek().and_then(|path| path.rsplit('/').next());
            assert_ne!(program, Some("cave"), "no such program: {line}");
            if program != Some("cavectl") {
                continue;
            }
            commands += 1;
            if let Err(e) = Cli::try_parse_from(words) {
                assert_eq!(e.exit_code(), 0, "{line}: {e}"); // 0 is `--help`
            }
        }
    }
    assert!(commands > 0);
}

#[test]
fn without_an_address_cavectl_asks_where_the_server_listens() {
    let cli = Cli::command();
    let server = cli.get_arguments().find(|a| a.get_id() == "server");
    let listens = cave_core::config::ServerConfig::default();
    assert_eq!(
        server.unwrap().get_default_values(),
        [format!("http://{}:{}", listens.host, listens.port).as_str()]
    );
}
