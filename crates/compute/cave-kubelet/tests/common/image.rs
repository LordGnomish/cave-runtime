// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! An image made of programs of this computer, in a registry of the test.

#![allow(dead_code)]

use super::layer::Layer;
use super::layer::{gzip, sha256};
use super::registry::TestRegistry;
use super::registry::{OCI_CONFIG, OCI_LAYER_GZIP, OCI_MANIFEST};
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

const PROGRAMS: [&str; 18] = [
    "sh", "cat", "chmod", "echo", "env", "grep", "head", "id", "ls", "mkdir", "readlink", "sleep",
    "stat", "tail", "touch", "tr", "uname", "wc",
];

/// Put the image `library/<name>:v1` into `registry` and return its
/// reference. It runs a script with the shell.
pub fn serve(registry: &TestRegistry, name: &str) -> String {
    serve_with(registry, name, serde_json::json!({}))
}

/// The same with more in its configuration.
pub fn serve_with(registry: &TestRegistry, name: &str, more: Value) -> String {
    serve_also(registry, name, more, &[])
}

/// The same with `programs` of this computer in `/bin`, and what they need.
pub fn serve_also(
    registry: &TestRegistry,
    name: &str,
    more: Value,
    programs: &[(&str, &Path)],
) -> String {
    let name = format!("library/{name}");
    let mut layers = vec![base_layer().clone()];
    if !programs.is_empty() {
        let files: Vec<PathBuf> = programs
            .iter()
            .map(|(_, file)| file.to_path_buf())
            .collect();
        let mut layer = Layer::new();
        for (name, file) in programs {
            layer = layer.program(&format!("bin/{name}"), &std::fs::read(file).unwrap());
        }
        for library in libraries(&files) {
            let name = library.to_str().unwrap().trim_start_matches('/');
            layer = layer.program(name, &std::fs::read(&library).unwrap());
        }
        let tar = layer.tar();
        layers.push((gzip(&tar), sha256(&tar)));
    }
    let diff_ids: Vec<&String> = layers.iter().map(|(_, id)| id).collect();
    let blobs = layers.iter().map(|(layer, _)| {
        serde_json::json!({
            "mediaType": OCI_LAYER_GZIP,
            "digest": registry.put_blob(&name, layer),
            "size": layer.len()
        })
    });
    let blobs: Vec<Value> = blobs.collect();
    let here = cave_cri::manifest_list::Platform::for_containers();
    let mut config = serde_json::json!({
        "Entrypoint": ["/bin/sh", "-c"],
        "Cmd": ["sleep 100000"],
        "Env": ["PATH=/bin"],
        "WorkingDir": "/tmp"
    });
    for (key, value) in more.as_object().unwrap() {
        config[key] = value.clone();
    }
    let document = serde_json::json!({
        "architecture": here.architecture,
        "variant": here.variant,
        "os": "linux",
        "config": config,
        "rootfs": {"type": "layers", "diff_ids": diff_ids}
    });
    let document = document.to_string().into_bytes();
    let manifest = serde_json::json!({
        "schemaVersion": 2,
        "mediaType": OCI_MANIFEST,
        "config": {
            "mediaType": OCI_CONFIG,
            "digest": registry.put_blob(&name, &document),
            "size": document.len()
        },
        "layers": blobs
    });
    let manifest = manifest.to_string().into_bytes();
    registry.put_manifest(&name, "v1", OCI_MANIFEST, &manifest);
    registry.reference(&name, "v1")
}

fn base_layer() -> &'static (Vec<u8>, String) {
    static LAYER: OnceLock<(Vec<u8>, String)> = OnceLock::new();
    LAYER.get_or_init(|| {
        let mut layer = Layer::new()
            .dir("bin", 0o755)
            .dir("etc", 0o755)
            .dir("tmp", 0o1777)
            .file("etc/passwd", b"root:x:0:0:root:/root:/bin/sh\n")
            .file("etc/group", b"root:x:0:\n");
        let files: Vec<PathBuf> = PROGRAMS.iter().map(|name| in_path(name)).collect();
        for (name, file) in PROGRAMS.iter().zip(&files) {
            let content = std::fs::read(file).unwrap();
            layer = layer.program(&format!("bin/{name}"), &content);
        }
        for library in libraries(&files) {
            let name = library.to_str().unwrap().trim_start_matches('/');
            layer = layer.program(name, &std::fs::read(&library).unwrap());
        }
        let tar = layer.tar();
        (gzip(&tar), sha256(&tar))
    })
}

fn in_path(name: &str) -> PathBuf {
    let places = ["/bin", "/usr/bin", "/usr/local/bin"];
    let mut places = places.iter().map(|dir| Path::new(dir).join(name));
    let found = places.find(|path| path.exists());
    found.unwrap_or_else(|| panic!("there is no {name}"))
}

/// The files `ldd` names for `programs`.
fn libraries(programs: &[PathBuf]) -> BTreeSet<PathBuf> {
    let output = Command::new("ldd").args(programs).output().unwrap();
    String::from_utf8(output.stdout)
        .unwrap()
        .split_whitespace()
        .filter(|word| word.starts_with('/') && !word.ends_with(':'))
        .map(PathBuf::from)
        .collect()
}
