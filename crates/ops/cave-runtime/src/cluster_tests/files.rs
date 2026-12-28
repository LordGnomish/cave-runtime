// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Who else can read what is in the folder of a cluster.

use super::{CLUSTER, new_cluster};
use crate::cluster::init;
use crate::cluster_runtime::ClusterRuntime;
use base64::Engine as _;
use rcgen::PKCS_ECDSA_P256_SHA256;
use std::fs::{self, Permissions};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use tempfile::TempDir;

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o7777
}

fn set_mode(path: &Path, mode: u32) {
    fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
}

/// Every file below `folder`, and every folder with it.
fn below(folder: &Path) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let (mut files, mut folders) = (vec![], vec![folder.to_owned()]);
    let mut next = 0;
    while let Some(folder) = folders.get(next).cloned() {
        next += 1;
        for entry in fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path);
            } else {
                files.push(path);
            }
        }
    }
    (files, folders)
}

/// The files below `folder` that have a private key in them, as text or in
/// base64, or a token for new nodes.
fn with_a_secret(folder: &Path) -> Vec<PathBuf> {
    let (mut files, _) = below(folder);
    files.retain(|file| {
        let text = String::from_utf8_lossy(&fs::read(file).unwrap()).into_owned();
        let base64 = base64::engine::general_purpose::STANDARD;
        let decoded = text
            .split_whitespace()
            .filter_map(|w| base64.decode(w).ok());
        let mut texts = decoded.map(|bytes| String::from_utf8_lossy(&bytes).into_owned());
        text.contains("PRIVATE KEY")
            || text.contains("\"token\"")
            || texts.any(|t| t.contains("PRIVATE KEY"))
    });
    files.sort();
    files
}

/// The other programs of a cluster, and nodes of an older version, know what to
/// do with these: ECDSA with P-256.
#[test]
fn the_keys_of_a_cluster_are_of_the_curve_p_256() {
    let folder = TempDir::new().unwrap();
    new_cluster(folder.path());
    let (files, _) = below(&folder.path().join("pki"));
    let read = |extension: &str| -> Vec<(String, String)> {
        let of_kind = files
            .iter()
            .filter(|file| file.extension().is_some_and(|e| e == extension));
        of_kind
            .map(|file| {
                (
                    file.display().to_string(),
                    fs::read_to_string(file).unwrap(),
                )
            })
            .collect()
    };
    let (keys, certificates) = (read("key"), read("crt"));
    assert!(keys.len() > 2 && certificates.len() > 2);
    for (file, pem) in keys {
        let key = rcgen::KeyPair::from_pem(&pem).unwrap();
        assert!(key.is_compatible(&PKCS_ECDSA_P256_SHA256), "{file}");
    }
    for (file, pem) in certificates {
        let (_, pem) = x509_parser::pem::parse_x509_pem(pem.as_bytes()).unwrap();
        let certificate = pem.parse_x509().unwrap();
        let signed_with = certificate.signature_algorithm.algorithm.to_id_string();
        assert_eq!(signed_with, "1.2.840.10045.4.3.2", "{file}");
    }
}

#[test]
fn what_init_makes_is_for_its_owner() {
    let tmp = TempDir::new().unwrap();
    let folder = tmp.path().join("cluster");
    new_cluster(&folder);

    let secrets = with_a_secret(&folder);
    for expected in [
        "pki/ca.key",
        "pki/admin.key",
        "pki/apiserver.key",
        "pki/etcd.key",
        "pki/sa.key",
        "kubeconfig/admin.kubeconfig",
        "bootstrap-tokens.json",
    ] {
        assert!(secrets.contains(&folder.join(expected)), "{expected}");
    }
    for file in secrets {
        assert_eq!(mode(&file), 0o600, "{}", file.display());
    }
    for folder in below(&folder).1 {
        assert_eq!(mode(&folder), 0o700, "{}", folder.display());
    }
}

/// The folder can be there already, made in another way, with the authority of
/// another node in it that somebody has copied.
#[test]
fn init_closes_a_folder_that_is_there() {
    let tmp = TempDir::new().unwrap();
    let (first, second) = (tmp.path().join("1"), tmp.path().join("2"));
    new_cluster(&first);
    fs::create_dir_all(second.join("pki")).unwrap();
    for name in ["ca.crt", "ca.key"] {
        let copy = second.join("pki").join(name);
        fs::write(&copy, fs::read(first.join("pki").join(name)).unwrap()).unwrap();
        set_mode(&copy, 0o644);
    }
    set_mode(&second, 0o755);

    init(&second, CLUSTER, "127.0.0.1:0", "single", "", 2, true).unwrap();
    assert_eq!(mode(&second), 0o700);
    for file in with_a_secret(&second) {
        assert_eq!(mode(&file), 0o600, "{}", file.display());
    }
}

/// A cluster from before the files were closed.
#[tokio::test]
async fn a_start_closes_what_is_open() {
    let tmp = TempDir::new().unwrap();
    let folder = tmp.path().join("cluster");
    new_cluster(&folder);
    for file in below(&folder).0 {
        set_mode(&file, 0o644);
    }
    set_mode(&folder, 0o755);

    assert!(ClusterRuntime::load(Some(&folder)).await.unwrap().is_some());
    assert_eq!(mode(&folder), 0o700);
    let secrets = with_a_secret(&folder);
    assert!(secrets.len() >= 9, "{secrets:?}");
    for file in secrets {
        assert_eq!(mode(&file), 0o600, "{}", file.display());
    }
}

/// Nobody can change the permissions of what the link leads to, whoever they
/// are.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn without_closing_them_there_is_no_start() {
    let tmp = TempDir::new().unwrap();
    let folder = tmp.path().join("cluster");
    new_cluster(&folder);
    let link = folder.join("pki/other.key");
    symlink("/proc/self/status", &link).unwrap();
    let Err(error) = ClusterRuntime::load(Some(&folder)).await else {
        panic!("it starts")
    };
    let error = format!("{error:#}");
    assert!(error.contains(link.to_str().unwrap()), "{error}");
}
