// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! A place to run containers in for a test: an image made of programs of
//! this computer, a registry that serves it, and an engine with a folder
//! and a cgroup of its own. When it is dropped nothing may be left of it.

use super::layer::{gzip, sha256, Layer};
use super::needs;
use super::registry::{Access, TestRegistry, OCI_CONFIG, OCI_INDEX, OCI_LAYER_GZIP, OCI_MANIFEST};
use cave_cri::log_v2::{stitch_partials, LogOptions, Stream};
use cave_cri::models::{
    Container, ContainerSpec, ExecRequest, NetworkMode, OciImage, RestartPolicy,
};
use cave_cri::registry::RegistryClient;
use cave_cri::runtime::{ContainerEngine, ContainerRequest, EngineOptions};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use uuid::Uuid;

/// The programs the images have in `/bin`.
const PROGRAMS: [&str; 16] = [
    "sh", "cat", "chmod", "env", "grep", "head", "id", "ls", "mkdir", "readlink", "sleep", "stat",
    "tail", "touch", "tr", "uname",
];

pub struct World {
    pub dir: PathBuf,
    engine: Option<ContainerEngine>,
    cgroup_parent: String,
    _dir: Option<tempfile::TempDir>,
}

impl World {
    /// `None`, and a line that says so, where no container can run.
    pub async fn new(test: &str) -> Option<Self> {
        if !can_run_containers(test) {
            return None;
        }
        let dir = tempfile::tempdir().unwrap();
        let mut world = Self::at(dir.path()).await;
        world._dir = Some(dir);
        Some(world)
    }

    /// The world in `dir`, which may have containers already.
    pub async fn at(dir: &Path) -> Self {
        let name = dir.file_name().unwrap().to_str().unwrap();
        let engine = ContainerEngine::new(options(dir));
        engine.check().await.unwrap();
        Self {
            dir: dir.to_path_buf(),
            engine: Some(engine),
            cgroup_parent: format!("/cave-cri-test/{}", name.trim_start_matches('.')),
            _dir: None,
        }
    }

    pub fn engine(&self) -> &ContainerEngine {
        self.engine.as_ref().unwrap()
    }

    /// End the engine, so that another one can use the folder.
    pub fn close(&mut self) {
        self.engine = None;
    }

    /// End the engine and start another one in the same folder, as a
    /// restart of cave-runtime does.
    pub async fn restart(&mut self) {
        self.close();
        let engine = ContainerEngine::new(options(&self.dir));
        engine.check().await.unwrap();
        self.engine = Some(engine);
    }

    /// An image with the programs, pulled from a registry that wants a
    /// token and has an index. `config` is what the image says about
    /// running it, `more` are further layers.
    pub async fn image(&self, config: Value, more: Vec<Layer>) -> OciImage {
        let registry = TestRegistry::start().await;
        registry.set_access(Access::Token {
            account: None,
            without_scope: false,
        });
        let reference = serve(&registry, config, more);
        RegistryClient::new(self.dir.join("images"))
            .pull_image(&reference)
            .await
            .unwrap()
    }

    /// The ordinary image: it runs a script with the shell.
    pub async fn shell(&self) -> OciImage {
        self.image(shell_config(), vec![]).await
    }

    /// A container of an image from [`World::shell`] that runs `script`.
    pub fn request(&self, script: &str) -> ContainerRequest {
        let spec = ContainerSpec {
            name: "test".into(),
            image: "test.example/shell".into(),
            command: vec![],
            args: vec![script.into()],
            env: Default::default(),
            mounts: vec![],
            resources: Default::default(),
            labels: Default::default(),
            working_dir: None,
            user: None,
            hostname: None,
            network_mode: NetworkMode::Bridge,
            restart_policy: RestartPolicy::Never,
        };
        ContainerRequest {
            cgroup_parent: Some(self.cgroup_parent.clone()),
            ..spec.into()
        }
    }

    /// Create and start.
    pub async fn start(&self, request: ContainerRequest, image: &OciImage) -> Uuid {
        let made = self.engine().create(request, image).await.unwrap();
        self.engine().start(made.id).await.unwrap();
        made.id
    }

    /// Run a container to its end.
    pub async fn run(&self, request: ContainerRequest, image: &OciImage) -> Container {
        let id = self.start(request, image).await;
        self.engine().wait(id).await.unwrap()
    }

    /// Run a script to its end and return what it printed.
    pub async fn output(&self, request: ContainerRequest, image: &OciImage) -> Vec<String> {
        let ended = self.run(request, image).await;
        let errors = self.lines(ended.id, Stream::Stderr).await;
        assert_eq!(ended.exit_code, Some(0), "{ended:?}: {errors:?}");
        self.lines(ended.id, Stream::Stdout).await
    }

    /// The whole lines a container wrote so far.
    pub async fn lines(&self, id: Uuid, stream: Stream) -> Vec<String> {
        let entries = self.engine().logs(id, &LogOptions::default()).await;
        let entries = entries.unwrap().into_iter();
        let entries = entries.filter(|entry| entry.stream == stream).collect();
        let lines = stitch_partials(entries).into_iter();
        lines.map(|line| line.message).collect()
    }

    /// Wait until a container has written `line`.
    pub async fn until_line(&self, id: Uuid, line: &str) {
        for _ in 0..3000 {
            let lines = self.lines(id, Stream::Stdout).await;
            if lines.iter().any(|l| l == line) {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let state = self.engine().state(id).await;
        panic!("the container never wrote {line:?}: {state:?}");
    }

    pub fn container_dir(&self, id: Uuid) -> PathBuf {
        self.dir.join("state/containers").join(id.to_string())
    }

    /// Whatever is mounted below the folder of this world.
    pub fn mounts(&self) -> Vec<String> {
        let mounts = std::fs::read_to_string("/proc/self/mountinfo").unwrap();
        let dir = self.dir.to_str().unwrap();
        let mounts = mounts.lines().filter(|line| line.contains(dir));
        mounts.map(str::to_string).collect()
    }

    /// The processes that have the folder of this world in their command
    /// line: monitors and OCI runtimes.
    pub fn processes(&self) -> Vec<String> {
        let dir = self.dir.to_str().unwrap();
        let mut found = Vec::new();
        for entry in std::fs::read_dir("/proc").unwrap().flatten() {
            let line = std::fs::read(entry.path().join("cmdline")).unwrap_or_default();
            let line = String::from_utf8_lossy(&line).replace('\0', " ");
            if line.contains(dir) {
                found.push(line);
            }
        }
        found
    }

    /// The cgroup folders below the one of this world.
    pub fn cgroups(&self) -> Vec<PathBuf> {
        let mut found = Vec::new();
        for tree in cgroup_trees() {
            let parent = tree.join(self.cgroup_parent.trim_start_matches('/'));
            for entry in std::fs::read_dir(parent).into_iter().flatten().flatten() {
                if entry.path().is_dir() {
                    found.push(entry.path());
                }
            }
        }
        found
    }

    async fn remove_all(engine: &ContainerEngine) {
        for container in engine.list().await.unwrap() {
            engine.remove(container.id, true).await.unwrap();
        }
    }
}

impl Drop for World {
    fn drop(&mut self) {
        // Also what a test left that failed while it had no engine.
        let engine = self.engine.take();
        let engine = engine.unwrap_or_else(|| ContainerEngine::new(options(&self.dir)));
        // This is called on a thread with an async runtime of its own.
        let removed = std::thread::spawn(move || {
            tokio::runtime::Runtime::new()
                .unwrap()
                .block_on(Self::remove_all(&engine));
        })
        .join();
        if !std::thread::panicking() {
            removed.unwrap();
        }
        let left = (self.mounts(), self.processes(), self.cgroups());
        for tree in cgroup_trees() {
            // The second one is shared by all tests; the last removes it.
            let own = tree.join(self.cgroup_parent.trim_start_matches('/'));
            std::fs::remove_dir(&own).ok();
            std::fs::remove_dir(own.parent().unwrap()).ok();
        }
        if !std::thread::panicking() {
            assert_eq!(left, (vec![], vec![], vec![]), "something is left");
            // crun has a folder for its cache there too.
            let known = std::fs::read_dir(self.dir.join("run/oci"));
            let known = known.into_iter().flatten().flatten();
            let names = known.map(|entry| entry.file_name().into_string().unwrap());
            let known = names.filter(|name| name.parse::<Uuid>().is_ok()).count();
            assert_eq!(known, 0, "the OCI runtime still knows a container");
        }
    }
}

/// Whether a container can run here. If not, `test` is left out and a line
/// says why.
pub fn can_run_containers(test: &str) -> bool {
    if !needs::root(test) {
        return false;
    }
    match cave_cri::oci_runtime::find() {
        Ok(_) => true,
        Err(why) => {
            needs::left_out(test, &why.to_string());
            false
        }
    }
}

pub fn options(dir: &Path) -> EngineOptions {
    EngineOptions {
        root: dir.join("state"),
        run_dir: dir.join("run"),
        monitor: monitor(),
    }
}

/// The monitor of this crate, or the one `CAVE_CRI_TEST_MONITOR` names if
/// the tests run somewhere else than where they were built.
pub fn monitor() -> PathBuf {
    std::env::var_os("CAVE_CRI_TEST_MONITOR")
        .map(PathBuf::from)
        .unwrap_or_else(|| env!("CARGO_BIN_EXE_cave-cri-monitor").into())
}

pub fn exec(command: &[&str]) -> ExecRequest {
    ExecRequest {
        command: command.iter().map(|part| part.to_string()).collect(),
        env: Default::default(),
        working_dir: None,
        user: None,
        tty: false,
    }
}

pub fn shell_config() -> Value {
    json!({
        "Entrypoint": ["/bin/sh", "-c"],
        "Cmd": ["echo the image has no script; exit 99"],
        "Env": ["PATH=/bin", "FROM_IMAGE=yes"],
        "WorkingDir": "/tmp"
    })
}

fn cgroup_trees() -> Vec<PathBuf> {
    let root = Path::new("/sys/fs/cgroup");
    let mut trees = vec![root.to_path_buf()];
    for entry in std::fs::read_dir(root).into_iter().flatten().flatten() {
        // Folders and, on cgroup v1, links to them.
        if entry.path().join("cgroup.procs").exists() && !root.join("cgroup.procs").exists() {
            trees.push(entry.path());
        }
    }
    trees
}

/// Put an image into `registry`: an index with a manifest for this computer
/// behind one for another. Returns its reference.
fn serve(registry: &TestRegistry, config: Value, more: Vec<Layer>) -> String {
    const NAME: &str = "library/shell";
    let mut layers = vec![base_layer().clone()];
    for layer in more {
        let tar = layer.tar();
        layers.push((gzip(&tar), sha256(&tar)));
    }
    let here = cave_cri::manifest_list::Platform::for_containers();
    let mut document = json!({
        "architecture": here.architecture,
        "os": "linux",
        "config": config,
        "rootfs": {
            "type": "layers",
            "diff_ids": layers.iter().map(|(_, diff_id)| diff_id).collect::<Vec<_>>()
        }
    });
    if let Some(variant) = &here.variant {
        document["variant"] = json!(variant);
    }
    let document = document.to_string().into_bytes();
    let manifest = json!({
        "schemaVersion": 2,
        "mediaType": OCI_MANIFEST,
        "config": {
            "mediaType": OCI_CONFIG,
            "digest": registry.put_blob(NAME, &document),
            "size": document.len()
        },
        "layers": layers.iter().map(|(stored, _)| json!({
            "mediaType": OCI_LAYER_GZIP,
            "digest": registry.put_blob(NAME, stored),
            "size": stored.len()
        })).collect::<Vec<_>>()
    });
    let manifest = manifest.to_string().into_bytes();
    registry.put_manifest(NAME, &sha256(&manifest), OCI_MANIFEST, &manifest);
    let mut platform = json!({"architecture": here.architecture, "os": "linux"});
    if let Some(variant) = &here.variant {
        platform["variant"] = json!(variant);
    }
    let index = json!({
        "schemaVersion": 2,
        "mediaType": OCI_INDEX,
        "manifests": [
            {
                "mediaType": OCI_MANIFEST,
                "digest": sha256(b"for another computer"),
                "size": 7,
                "platform": {"architecture": "another", "os": "linux"}
            },
            {
                "mediaType": OCI_MANIFEST,
                "digest": sha256(&manifest),
                "size": manifest.len(),
                "platform": platform
            }
        ]
    });
    registry.put_manifest(NAME, "v1", OCI_INDEX, index.to_string().as_bytes());
    registry.reference(NAME, "v1")
}

/// A layer with the programs, compressed, and the digest of its content.
fn base_layer() -> &'static (Vec<u8>, String) {
    static LAYER: OnceLock<(Vec<u8>, String)> = OnceLock::new();
    LAYER.get_or_init(|| {
        let mut layer = Layer::new()
            .dir("bin", 0o755)
            .dir("etc", 0o755)
            .dir("tmp", 0o1777)
            .file(
                "etc/passwd",
                b"root:x:0:0:root:/root:/bin/sh\nweb:x:1234:1234::/tmp:/bin/sh\n",
            )
            .file("etc/group", b"root:x:0:\nweb:x:1234:\nmedia:x:4321:web\n")
            .file("etc/from-the-base", b"base\n");
        let busybox = in_path("busybox");
        let mut files: Vec<PathBuf> = Vec::new();
        for name in PROGRAMS {
            match &busybox {
                Some(_) => layer = layer.symlink(&format!("bin/{name}"), "busybox"),
                None => {
                    let file = in_path(name).unwrap_or_else(|| panic!("there is no {name}"));
                    layer = layer.program(&format!("bin/{name}"), &std::fs::read(&file).unwrap());
                    files.push(file);
                }
            }
        }
        if let Some(busybox) = busybox {
            layer = layer.program("bin/busybox", &std::fs::read(&busybox).unwrap());
            files.push(busybox);
        }
        for library in libraries(&files) {
            let name = library.to_str().unwrap().trim_start_matches('/');
            layer = layer.program(name, &std::fs::read(&library).unwrap());
        }
        let tar = layer.tar();
        (gzip(&tar), sha256(&tar))
    })
}

fn in_path(name: &str) -> Option<PathBuf> {
    ["/bin", "/usr/bin", "/usr/local/bin"]
        .iter()
        .map(|dir| Path::new(dir).join(name))
        .find(|path| path.exists())
}

/// The files `ldd` names for `programs`: libraries and the program that
/// loads them.
pub fn libraries(programs: &[PathBuf]) -> std::collections::BTreeSet<PathBuf> {
    let output = Command::new("ldd").args(programs).output().unwrap();
    String::from_utf8(output.stdout)
        .unwrap()
        .split_whitespace()
        .filter(|word| word.starts_with('/') && !word.ends_with(':'))
        .map(PathBuf::from)
        .collect()
}
