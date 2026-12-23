// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What a pod finds in its containers: environment and volumes, and which
//! image it gets. With a cluster written for the test and real mounts, for
//! which it takes root.

#![cfg(target_os = "linux")]

#[path = "common/cluster.rs"]
mod cluster;
#[path = "../../cave-cri/tests/common/layer.rs"]
#[allow(dead_code)]
mod layer;
#[path = "common/needs.rs"]
mod needs;
#[path = "../../cave-cri/tests/common/registry.rs"]
#[allow(dead_code)]
mod registry;

use cave_cri::auth::AuthScheme;
use cave_kubelet::node::env::{self, Surroundings};
use cave_kubelet::node::images::{self, PullPolicy};
use cave_kubelet::node::mounts;
use cave_kubelet::node::volumes::Volumes;
use cluster::TestCluster;
use k8s_openapi::api::core::v1::Pod;
use serde_json::{json, Value};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;

fn pod(spec: Value) -> Pod {
    serde_json::from_value(json!({
        "metadata": {
            "name": "web", "namespace": "shop", "uid": "u-1",
            "labels": {"app": "web", "tier": "front \"end\""},
            "annotations": {"example.org/note": "two\nlines"}
        },
        "spec": spec
    }))
    .unwrap()
}

struct Scene {
    cluster: Arc<TestCluster>,
    volumes: Volumes,
    dir: tempfile::TempDir,
}

impl Scene {
    fn new() -> Self {
        let cluster = Arc::new(TestCluster::default());
        let dir = tempfile::tempdir().unwrap();
        let volumes = Volumes::new(dir.path().join("pods"), cluster.clone());
        Self {
            cluster,
            volumes,
            dir,
        }
    }

    fn surroundings(&self) -> Surroundings {
        Surroundings {
            pod_ips: vec!["10.42.0.2".parse().unwrap()],
            host_ips: vec!["192.0.2.10".parse().unwrap()],
            allocatable: [("cpu".into(), 4000), ("memory".into(), 8 << 30)].into(),
        }
    }

    async fn prepare(&self, pod: &Pod) -> Result<(), String> {
        self.volumes.prepare(pod, &self.surroundings()).await
    }

    fn place(&self, volume: &str) -> PathBuf {
        self.volumes.place("u-1", volume)
    }

    /// The source and the read-only flag of the mounts of the container `c`.
    fn mounts(&self, pod: &Pod) -> Result<Vec<(PathBuf, bool)>, String> {
        let container = &pod.spec.as_ref().unwrap().containers[0];
        let mounts = self.volumes.mounts(pod, container, &Default::default())?;
        Ok(mounts
            .into_iter()
            .map(|m| (m.source, m.read_only))
            .collect())
    }

    async fn end(self) {
        self.volumes.remove("u-1").await.unwrap();
        assert!(!self.dir.path().join("pods/u-1").exists());
        assert_eq!(
            mounts::below(self.dir.path()).unwrap(),
            Vec::<PathBuf>::new()
        );
    }
}

fn read(path: impl AsRef<Path>) -> String {
    std::fs::read_to_string(path.as_ref()).unwrap()
}

fn mode(path: impl AsRef<Path>) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o7777
}

fn with_volume(source: Value, mount: Value) -> Pod {
    let mut volume = source;
    volume["name"] = json!("v");
    let mut full = json!({"name": "v", "mountPath": "/v"});
    for (key, value) in mount.as_object().unwrap() {
        full[key] = value.clone();
    }
    pod(json!({
        "volumes": [volume],
        "containers": [{"name": "c", "image": "i", "volumeMounts": [full]}]
    }))
}

// ── environment ─────────────────────────────────────────────────────────────

#[test]
fn references_are_replaced_and_can_be_written_out() {
    let lookup = |name: &str| (name == "A").then(|| "1".to_string());
    for (text, expected) in [
        ("$(A)", "1"),
        ("x$(A)y$(A)", "x1y1"),
        ("$(B)", "$(B)"),
        ("$$(A)", "$(A)"),
        ("$$$(A)", "$1"),
        ("$A", "$A"),
        ("$", "$"),
        ("$(A", "$(A"),
        ("a$$b", "a$b"),
    ] {
        assert_eq!(env::expand(text, lookup), expected, "{text}");
    }
}

#[tokio::test]
async fn the_environment_comes_from_everywhere() {
    let scene = Scene::new();
    scene
        .cluster
        .config_map("settings", json!({"MODE": "fast", "A=B": "left out"}));
    scene
        .cluster
        .secret("login", "Opaque", &[("user", b"anna")]);
    scene
        .cluster
        .service("shop", "my-db", "10.43.0.7", &[(Some("sql"), 5432)]);
    scene.cluster.service(
        "default",
        "kubernetes",
        "10.43.0.1",
        &[(Some("https"), 443)],
    );
    scene
        .cluster
        .service("shop", "headless", "None", &[(None, 80)]);
    let pod = pod(json!({
        "nodeName": "n1", "serviceAccountName": "robot",
        "containers": [{
            "name": "c", "image": "i",
            "resources": {"limits": {"cpu": "1500m"}},
            "envFrom": [
                {"configMapRef": {"name": "settings"}, "prefix": "S_"},
                {"secretRef": {"name": "missing", "optional": true}}
            ],
            "env": [
                {"name": "ONE", "value": "1"},
                {"name": "TWO", "value": "$(ONE)2 $(S_MODE) $(LATER) $(MY_DB_SERVICE_HOST)"},
                {"name": "LATER", "value": "x"},
                {"name": "USER", "valueFrom": {"secretKeyRef": {"name": "login", "key": "user"}}},
                {"name": "NONE", "valueFrom": {
                    "configMapKeyRef": {"name": "settings", "key": "no", "optional": true}}},
                {"name": "IP", "valueFrom": {"fieldRef": {"fieldPath": "status.podIP"}}},
                {"name": "APP", "valueFrom": {"fieldRef": {"fieldPath": "metadata.labels['app']"}}},
                {"name": "NODE", "valueFrom": {"fieldRef": {"fieldPath": "spec.nodeName"}}},
                {"name": "CPUS", "valueFrom": {"resourceFieldRef": {"resource": "limits.cpu"}}},
                {"name": "MILLI", "valueFrom": {
                    "resourceFieldRef": {"resource": "limits.cpu", "divisor": "1m"}}},
                {"name": "MEMORY", "valueFrom": {
                    "resourceFieldRef": {"resource": "limits.memory", "divisor": "1Mi"}}}
            ]
        }]
    }));
    let container = &pod.spec.as_ref().unwrap().containers[0];
    let around = scene.surroundings();
    let made = env::of_container(&pod, container, &around, &*scene.cluster);
    let made = made.await.unwrap();
    for (name, value) in [
        ("S_MODE", "fast"),
        ("TWO", "12 fast $(LATER) 10.43.0.7"),
        ("USER", "anna"),
        ("IP", "10.42.0.2"),
        ("APP", "web"),
        ("NODE", "n1"),
        ("CPUS", "2"),
        ("MILLI", "1500"),
        ("MEMORY", "8192"),
        ("MY_DB_SERVICE_PORT", "5432"),
        ("MY_DB_SERVICE_PORT_SQL", "5432"),
        ("MY_DB_PORT_5432_TCP", "tcp://10.43.0.7:5432"),
        ("KUBERNETES_SERVICE_HOST", "10.43.0.1"),
        ("KUBERNETES_SERVICE_PORT_HTTPS", "443"),
    ] {
        assert_eq!(made.get(name).map(String::as_str), Some(value), "{name}");
    }
    for name in ["NONE", "S_A=B", "HEADLESS_SERVICE_HOST"] {
        assert!(!made.contains_key(name), "{name}");
    }
}

#[tokio::test]
async fn what_the_environment_needs_and_is_not_there_is_named() {
    let scene = Scene::new();
    scene
        .cluster
        .config_map("settings", json!({"MODE": "fast"}));
    for (entry, words) in [
        (
            json!({"env": [{"name": "A", "valueFrom": {
                "secretKeyRef": {"name": "login", "key": "user"}}}]}),
            "secret \"login\" not found",
        ),
        (
            json!({"env": [{"name": "A", "valueFrom": {
                "configMapKeyRef": {"name": "settings", "key": "no"}}}]}),
            "couldn't find key no in ConfigMap shop/settings",
        ),
        (
            json!({"envFrom": [{"configMapRef": {"name": "other"}}]}),
            "configmap \"other\" not found",
        ),
    ] {
        let mut container = json!({"name": "c", "image": "i"});
        for (key, value) in entry.as_object().unwrap() {
            container[key] = value.clone();
        }
        let pod = pod(json!({"containers": [container]}));
        let container = &pod.spec.as_ref().unwrap().containers[0];
        let around = scene.surroundings();
        let made = env::of_container(&pod, container, &around, &*scene.cluster);
        assert_eq!(made.await.unwrap_err().to_string(), words);
    }
}

// ── volumes ─────────────────────────────────────────────────────────────────

#[tokio::test]
async fn an_empty_folder_is_there_for_everybody_and_for_the_group() {
    if !needs::root("an_empty_folder_is_there_for_everybody") {
        return;
    }
    let scene = Scene::new();
    let mut pod = with_volume(json!({"emptyDir": {}}), json!({}));
    scene.prepare(&pod).await.unwrap();
    assert_eq!(mode(scene.place("v")), 0o777);
    std::fs::write(scene.place("v").join("note"), "kept").unwrap();
    // Doing it again, as after a restart, changes nothing.
    scene.prepare(&pod).await.unwrap();
    assert_eq!(read(scene.place("v").join("note")), "kept");
    assert_eq!(scene.mounts(&pod).unwrap(), [(scene.place("v"), false)]);
    scene.volumes.remove("u-1").await.unwrap();

    pod.spec.as_mut().unwrap().security_context =
        serde_json::from_value(json!({"fsGroup": 4321})).unwrap();
    scene.prepare(&pod).await.unwrap();
    assert_eq!(std::fs::metadata(scene.place("v")).unwrap().gid(), 4321);
    assert_eq!(mode(scene.place("v")), 0o2777);
    scene.end().await;
}

#[tokio::test]
async fn an_empty_folder_in_memory_has_its_limit() {
    if !needs::root("an_empty_folder_in_memory_has_its_limit") {
        return;
    }
    let scene = Scene::new();
    let source = json!({"emptyDir": {"medium": "Memory", "sizeLimit": "1Mi"}});
    let pod = with_volume(source, json!({}));
    scene.prepare(&pod).await.unwrap();
    let place = scene.place("v");
    assert_eq!(
        mounts::below(scene.dir.path()).unwrap(),
        std::slice::from_ref(&place)
    );
    std::fs::write(place.join("small"), vec![1; 512 * 1024]).unwrap();
    assert!(std::fs::write(place.join("large"), vec![1; 1024 * 1024]).is_err());
    scene.prepare(&pod).await.unwrap();
    assert_eq!(mounts::below(scene.dir.path()).unwrap().len(), 1);
    assert!(place.join("small").exists());
    scene.end().await;
}

#[tokio::test]
async fn a_folder_that_grew_over_its_limit_is_named() {
    if !needs::root("a_folder_that_grew_over_its_limit") {
        return;
    }
    let scene = Scene::new();
    let pod = with_volume(json!({"emptyDir": {"sizeLimit": "1Mi"}}), json!({}));
    scene.prepare(&pod).await.unwrap();
    assert_eq!(scene.volumes.over_limit(&pod), None);
    std::fs::write(scene.place("v").join("large"), vec![1; 3 << 20]).unwrap();
    let message = "Usage of EmptyDir volume \"v\" exceeds the limit \"1Mi\". ";
    assert_eq!(scene.volumes.over_limit(&pod).as_deref(), Some(message));
    scene.end().await;
}

#[tokio::test]
async fn a_config_map_becomes_files_and_changes_with_it() {
    if !needs::root("a_config_map_becomes_files") {
        return;
    }
    let scene = Scene::new();
    scene
        .cluster
        .config_map("settings", json!({"a": "1", "b": "2"}));
    let source = json!({"configMap": {"name": "settings", "defaultMode": 0o600, "items": [
        {"key": "a", "path": "a"}, {"key": "b", "path": "deep/er/b", "mode": 0o400}
    ]}});
    let pod = with_volume(source, json!({}));
    scene.prepare(&pod).await.unwrap();
    let place = scene.place("v");
    assert_eq!(
        (read(place.join("a")), read(place.join("deep/er/b"))),
        ("1".into(), "2".into())
    );
    assert_eq!(
        (mode(place.join("a")), mode(place.join("deep/er/b"))),
        (0o600, 0o400)
    );
    // It cannot be written to, whatever the mount says.
    assert_eq!(scene.mounts(&pod).unwrap(), [(place.clone(), true)]);

    // All files change at once: they are links into one folder.
    assert!(std::fs::read_link(place.join("..data")).is_ok());
    let before = std::fs::read_link(place.join("..data")).unwrap();
    scene.prepare(&pod).await.unwrap();
    assert_eq!(std::fs::read_link(place.join("..data")).unwrap(), before);
    scene
        .cluster
        .config_map("settings", json!({"a": "10", "b": "2"}));
    scene.prepare(&pod).await.unwrap();
    assert_eq!(read(place.join("a")), "10");
    let folders = std::fs::read_dir(&place).unwrap().count();
    assert_eq!(folders, 4, "a, deep, ..data and the folder it leads to");
    scene.end().await;
}

#[tokio::test]
async fn what_is_known_stays_while_the_cluster_is_away() {
    if !needs::root("what_is_known_stays") {
        return;
    }
    let scene = Scene::new();
    scene.cluster.config_map("settings", json!({"a": "1"}));
    let pod = with_volume(json!({"configMap": {"name": "settings"}}), json!({}));
    scene.prepare(&pod).await.unwrap();
    scene.cluster.set_away(true);
    scene.prepare(&pod).await.unwrap();
    assert_eq!(read(scene.place("v").join("a")), "1");
    scene.volumes.remove("u-1").await.unwrap();
    // One that was never made cannot be made now.
    assert!(scene.prepare(&pod).await.is_err());
    scene.end().await;
}

#[tokio::test]
async fn a_missing_source_is_an_error_unless_it_is_optional() {
    if !needs::root("a_missing_source_is_an_error") {
        return;
    }
    let scene = Scene::new();
    let pod = with_volume(json!({"secret": {"secretName": "login"}}), json!({}));
    let why = scene.prepare(&pod).await.unwrap_err();
    assert!(why.contains("secret \"login\" not found"), "{why}");
    let optional = json!({"secret": {"secretName": "login", "optional": true}});
    let pod = with_volume(optional, json!({}));
    scene.prepare(&pod).await.unwrap();
    // It fills when the secret comes.
    scene
        .cluster
        .secret("login", "Opaque", &[("user", b"\xff\x00")]);
    scene.prepare(&pod).await.unwrap();
    assert_eq!(
        std::fs::read(scene.place("v").join("user")).unwrap(),
        b"\xff\x00"
    );
    scene.end().await;
}

#[tokio::test]
async fn secrets_are_never_on_the_disk() {
    if !needs::root("secrets_are_never_on_the_disk") {
        return;
    }
    let scene = Scene::new();
    scene
        .cluster
        .secret("login", "Opaque", &[("user", b"anna")]);
    let pod = with_volume(json!({"secret": {"secretName": "login"}}), json!({}));
    scene.prepare(&pod).await.unwrap();
    assert_eq!(mounts::below(scene.dir.path()).unwrap(), [scene.place("v")]);
    assert_eq!(mode(scene.place("v").join("user")), 0o644);
    scene.end().await;
}

#[tokio::test]
async fn a_projected_volume_puts_all_in_one_folder() {
    if !needs::root("a_projected_volume_puts_all_in_one_folder") {
        return;
    }
    let scene = Scene::new();
    scene
        .cluster
        .config_map("ca", json!({"ca.crt": "certificate"}));
    let source = json!({"projected": {"defaultMode": 0o444, "sources": [
        {"serviceAccountToken": {"path": "token", "expirationSeconds": 3600}},
        {"configMap": {"name": "ca"}},
        {"downwardAPI": {"items": [
            {"path": "namespace", "fieldRef": {"fieldPath": "metadata.namespace"}},
            {"path": "labels", "fieldRef": {"fieldPath": "metadata.labels"}},
            {"path": "annotations", "fieldRef": {"fieldPath": "metadata.annotations"}}
        ]}}
    ]}});
    let pod = with_volume(source, json!({}));
    scene.prepare(&pod).await.unwrap();
    let place = scene.place("v");
    let token = read(place.join("token"));
    assert_eq!(token, "token 1 for shop/default of u-1");
    assert_eq!(read(place.join("ca.crt")), "certificate");
    assert_eq!(read(place.join("namespace")), "shop");
    let labels = "app=\"web\"\ntier=\"front \\\"end\\\"\"";
    assert_eq!(read(place.join("labels")), labels);
    assert_eq!(
        read(place.join("annotations")),
        "example.org/note=\"two\\nlines\""
    );
    // The token is used until four fifths of its time are over.
    scene.prepare(&pod).await.unwrap();
    assert_eq!(read(place.join("token")), token);
    scene.cluster.let_tokens_be_old();
    scene.volumes.forget_tokens();
    scene.prepare(&pod).await.unwrap();
    assert!(read(place.join("token")).starts_with("token 2"));
    scene.prepare(&pod).await.unwrap();
    assert!(read(place.join("token")).starts_with("token 3"));
    scene.end().await;
}

#[tokio::test]
async fn a_token_is_for_the_user_and_the_group_of_the_pod_alone() {
    if !needs::root("a_token_is_for_the_user_and_the_group") {
        return;
    }
    let source = json!({"projected": {"sources": [{"serviceAccountToken": {"path": "token"}}]}});
    for (security, owner, expected) in [
        (json!({}), (0, 0), 0o644),
        (json!({"runAsUser": 1234}), (1234, 0), 0o600),
        (json!({"fsGroup": 4321}), (0, 4321), 0o640),
    ] {
        let scene = Scene::new();
        let mut pod = with_volume(source.clone(), json!({}));
        pod.spec.as_mut().unwrap().security_context = serde_json::from_value(security).unwrap();
        scene.prepare(&pod).await.unwrap();
        let file = scene.place("v").join("token");
        let meta = std::fs::metadata(&file).unwrap();
        assert_eq!(((meta.uid(), meta.gid()), mode(&file)), (owner, expected));
        scene.end().await;
    }
}

#[tokio::test]
async fn a_path_of_the_computer_has_to_be_what_the_pod_says() {
    if !needs::root("a_path_of_the_computer") {
        return;
    }
    let scene = Scene::new();
    let host = scene.dir.path().join("host");
    std::fs::create_dir(&host).unwrap();
    std::fs::write(host.join("file"), "").unwrap();
    for (name, kind, good) in [
        ("file", "", true),
        ("file", "File", true),
        ("file", "Directory", false),
        ("file", "Socket", false),
        ("none", "Directory", false),
        ("none", "File", false),
        ("new", "DirectoryOrCreate", true),
        ("new", "Directory", true),
        ("new-file", "FileOrCreate", true),
        ("new-file", "File", true),
        ("file", "Something", false),
    ] {
        let source = json!({"hostPath": {"path": host.join(name), "type": kind}});
        let made = scene.prepare(&with_volume(source, json!({}))).await;
        assert_eq!(made.is_ok(), good, "{name} {kind}: {made:?}");
    }
    assert!(host.join("new").is_dir());
    // It belongs to the computer and stays when the pod is gone.
    let source = json!({"hostPath": {"path": host}});
    let pod = with_volume(source, json!({"readOnly": true}));
    scene.prepare(&pod).await.unwrap();
    assert_eq!(scene.mounts(&pod).unwrap(), [(host.clone(), true)]);
    scene.volumes.remove("u-1").await.unwrap();
    assert!(host.join("file").exists());
}

#[tokio::test]
async fn a_volume_nobody_here_can_make_is_an_error() {
    let scene = Scene::new();
    let source = json!({"persistentVolumeClaim": {"claimName": "data"}});
    let why = scene.prepare(&with_volume(source, json!({}))).await;
    let why = why.unwrap_err();
    assert!(
        why.contains("\"v\"") && why.contains("persistentVolumeClaim"),
        "{why}"
    );
}

#[tokio::test]
async fn a_part_of_a_volume_can_be_mounted_and_nothing_outside_of_it() {
    if !needs::root("a_part_of_a_volume_can_be_mounted") {
        return;
    }
    let scene = Scene::new();
    let outside = scene.dir.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    std::fs::write(outside.join("mine"), "not for the pod").unwrap();
    let of = |sub: &str| with_volume(json!({"emptyDir": {}}), json!({"subPath": sub}));
    scene.prepare(&of("a/b")).await.unwrap();
    let source = scene.mounts(&of("a/b")).unwrap()[0].0.clone();
    std::fs::write(source.join("note"), "x").unwrap();
    assert_eq!(read(scene.place("v").join("a/b/note")), "x");
    // A file can be mounted too, and a link inside of the volume followed.
    let source = scene.mounts(&of("a/b/note")).unwrap()[0].0.clone();
    assert_eq!(read(source), "x");
    let link = |target: &Path, name: &str| {
        std::os::unix::fs::symlink(target, scene.place("v").join(name)).unwrap();
    };
    link(Path::new("a/b"), "inside");
    let source = scene.mounts(&of("inside")).unwrap()[0].0.clone();
    assert_eq!(read(source.join("note")), "x");
    link(&outside, "absolute");
    link(Path::new("../../../../outside"), "relative");
    for sub in [
        "absolute",
        "relative",
        "relative/mine",
        "absolute/new",
        "../x",
        "/etc",
    ] {
        assert!(scene.mounts(&of(sub)).is_err(), "{sub}");
    }
    assert!(!outside.join("new").exists());
    assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 1);
    // What is mounted is unmounted before anything is deleted.
    let deep = scene.mounts(&of("a")).unwrap()[0].0.clone();
    assert!(deep.join("b").exists());
    scene.end().await;
}

#[tokio::test]
async fn nothing_is_deleted_through_a_mount() {
    if !needs::root("nothing_is_deleted_through_a_mount") {
        return;
    }
    use nix::mount::{mount, MsFlags};
    let scene = Scene::new();
    let precious = scene.dir.path().join("precious");
    std::fs::create_dir(&precious).unwrap();
    std::fs::write(precious.join("file"), "still here").unwrap();
    let pod = with_volume(json!({"emptyDir": {}}), json!({}));
    scene.prepare(&pod).await.unwrap();
    let inside = scene.place("v").join("a folder");
    std::fs::create_dir(&inside).unwrap();
    let none: Option<&str> = None;
    mount(Some(&precious), &inside, none, MsFlags::MS_BIND, none).unwrap();
    // And a link that leads there.
    std::os::unix::fs::symlink(&precious, scene.place("v").join("link")).unwrap();
    scene.volumes.remove("u-1").await.unwrap();
    assert_eq!(read(precious.join("file")), "still here");
    scene.end().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn what_was_taken_away_is_not_made_again_by_an_update() {
    if !needs::root("what_was_taken_away_is_not_made_again") {
        return;
    }
    let scene = Scene::new();
    scene
        .cluster
        .secret("login", "Opaque", &[("user", b"anna")]);
    let pod = with_volume(json!({"secret": {"secretName": "login"}}), json!({}));
    let around = scene.surroundings();
    for _ in 0..200 {
        scene.prepare(&pod).await.unwrap();
        let clear = scene.volumes.clear("u-1");
        let (cleared, refreshed) = tokio::join!(clear, scene.volumes.refresh(&pod, &around));
        refreshed.unwrap();
        cleared.unwrap();
        assert!(!scene.place("v").exists());
    }
    scene.end().await;
}

// ── images ──────────────────────────────────────────────────────────────────

#[test]
fn the_tag_says_when_an_image_is_pulled() {
    let of = |policy: Option<&str>, image: &str| images::policy(policy, image);
    assert_eq!(of(None, "app"), PullPolicy::Always);
    assert_eq!(of(None, "example.org:5000/app"), PullPolicy::Always);
    assert_eq!(of(None, "app:latest"), PullPolicy::Always);
    assert_eq!(of(None, "app:v1"), PullPolicy::IfNotPresent);
    let digest = format!("app@sha256:{}", "0".repeat(64));
    assert_eq!(of(None, &digest), PullPolicy::IfNotPresent);
    assert_eq!(of(Some("Never"), "app"), PullPolicy::Never);
    assert_eq!(of(Some("Always"), "app:v1"), PullPolicy::Always);
}

#[test]
fn a_pull_secret_is_used_for_its_registry_only() {
    let basic = |user: &str| AuthScheme::Basic {
        username: user.into(),
        password: "word".into(),
    };
    use base64::Engine;
    let auth = base64::engine::general_purpose::STANDARD.encode("anna:word");
    let file = json!({"auths": {
        "https://index.docker.io/v1/": {"username": "hub", "password": "word"},
        "registry.example.com": {"auth": auth},
        "registry.example.com/team": {"username": "team", "password": "word"},
        "*.example.net:5000": {"username": "many", "password": "word"}
    }});
    let of = |image: &str| images::credentials(file.to_string().as_bytes(), false, image).unwrap();
    assert_eq!(of("app"), [basic("hub")]);
    assert_eq!(of("registry.example.com/app:v1"), [basic("anna")]);
    let both = [basic("team"), basic("anna")];
    assert_eq!(of("registry.example.com/team/app:v1"), both);
    assert_eq!(of("registry.example.com/teams/app:v1"), [basic("anna")]);
    assert_eq!(of("a.example.net:5000/app"), [basic("many")]);
    for other in [
        "example.org/app",
        "a.b.example.net:5000/app",
        "a.example.net/app",
    ] {
        assert_eq!(of(other), [], "{other}");
    }
    // The older form has no `auths` around it.
    let old = json!({"registry.example.com": {"username": "old", "password": "word"}});
    let found = images::credentials(old.to_string().as_bytes(), true, "registry.example.com/a");
    assert_eq!(found.unwrap(), [basic("old")]);
    assert!(images::credentials(b"{", false, "app").is_err());
}

#[tokio::test]
async fn images_are_removed_when_the_disk_is_full_the_oldest_first() {
    use cave_kubelet::node::images::{ImageLimits, ImageSource, Images};
    let dir = tempfile::tempdir().unwrap();
    let registry = registry::TestRegistry::start().await;
    let images = Images::new(dir.path().to_path_buf());
    let mut names = Vec::new();
    for n in 0..3 {
        let reference = small_image(&registry, &format!("i{n}"));
        let name = images::full_name(&reference).unwrap();
        assert!(images.find(&name).is_none());
        images.pull(&name, &[]).await.unwrap();
        names.push(name);
    }
    // Used last: 1, 2, 0.
    for n in [1, 2, 0] {
        images.find(&names[n]).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let blobs = || std::fs::read_dir(dir.path().join("blobs")).unwrap().count();
    // Two for each, and one layer that all of them have.
    assert_eq!(blobs(), 7);
    let used = [images.find(&names[2]).unwrap().digest].into();
    let limits = ImageLimits::default();
    let now = chrono::Utc::now();
    // They are all too young.
    assert_eq!(images.forget(&used, &limits, 1, now).unwrap().len(), 3);
    let later = now + chrono::Duration::hours(1);
    assert_eq!(images.forget(&used, &limits, 1, later).unwrap().len(), 2);
    assert!(images.find(&names[1]).is_none());
    assert_eq!(blobs(), 5);
    let later = later + chrono::Duration::hours(1);
    let left = images.forget(&used, &limits, u64::MAX, later).unwrap();
    assert_eq!(left.len(), 1);
    assert_eq!(blobs(), 3);
    assert!(images.find(&names[2]).is_some());
    // Another one in the same place knows it too.
    assert_eq!(Images::new(dir.path().to_path_buf()).list().len(), 1);
}

/// An image of two layers, one of which all of them have.
fn small_image(registry: &registry::TestRegistry, name: &str) -> String {
    use layer::{gzip, sha256, Layer};
    let name = format!("library/{name}");
    let common = Layer::new().file("common", b"the same").tar();
    let own = Layer::new().file("own", name.as_bytes()).tar();
    let here = cave_cri::manifest_list::Platform::for_containers();
    let config = json!({
        "architecture": here.architecture, "variant": here.variant, "os": "linux",
        "config": {"Cmd": ["/own"]},
        "rootfs": {"type": "layers", "diff_ids": [sha256(&common), sha256(&own)]}
    });
    let config = config.to_string().into_bytes();
    let layers = [gzip(&common), gzip(&own)].map(|layer| {
        json!({
            "mediaType": registry::OCI_LAYER_GZIP,
            "digest": registry.put_blob(&name, &layer),
            "size": layer.len()
        })
    });
    let manifest = json!({
        "schemaVersion": 2,
        "mediaType": registry::OCI_MANIFEST,
        "config": {
            "mediaType": registry::OCI_CONFIG,
            "digest": registry.put_blob(&name, &config),
            "size": config.len()
        },
        "layers": layers
    });
    let manifest = manifest.to_string();
    registry.put_manifest(&name, "v1", registry::OCI_MANIFEST, manifest.as_bytes());
    registry.reference(&name, "v1")
}
