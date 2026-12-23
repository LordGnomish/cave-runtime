// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Pulling an image from a registry, against a small registry on 127.0.0.1.
//!
//! References: the OCI image specification (image-index.md, manifest.md,
//! config.md, descriptor.md) and the OCI distribution specification with
//! its token authentication.

#[path = "common/registry.rs"]
#[allow(dead_code)]
mod registry;

use cave_cri::auth::AuthScheme;
use cave_cri::error::{CriError, CriResult};
use cave_cri::manifest_list::Platform;
use cave_cri::models::OciImage;
use cave_cri::registry::RegistryClient;
use registry::{digest_of, Access, TestRegistry};
use serde_json::{json, Value};
use std::path::Path;
use std::time::Duration;

const REPOSITORY: &str = "team/app";
/// Any bytes will do as a layer: a pull does not unpack it.
const LAYER: &[u8] = b"the bytes of a layer";

fn here() -> Platform {
    Platform::for_containers()
}

/// The configuration of an image for `platform`.
fn config_for(platform: &Platform) -> Value {
    json!({
        "architecture": platform.architecture,
        "os": platform.os,
        "config": {
            "Entrypoint": ["/bin/serve"],
            "Cmd": ["--port", "80"],
            "Env": ["PATH=/bin", "GREETING=hello=world", "EMPTY="],
            "User": "app:staff",
            "WorkingDir": "/srv",
            "StopSignal": "SIGQUIT",
            "Volumes": { "/data": {}, "/cache": {} },
            "ExposedPorts": { "80/tcp": {}, "53/udp": {} },
            "Labels": { "org.example.team": "a" }
        },
        "rootfs": { "type": "layers", "diff_ids": [digest_of(b"unpacked")] },
        "history": []
    })
}

/// Put an image into the registry and return its manifest.
fn put_image(registry: &TestRegistry, config: &Value, layer: &[u8]) -> Vec<u8> {
    let config = config.to_string();
    let config_digest = registry.put_blob(REPOSITORY, config.as_bytes());
    let layer_digest = registry.put_blob(REPOSITORY, layer);
    json!({
        "schemaVersion": 2,
        "mediaType": registry::OCI_MANIFEST,
        "config": {
            "mediaType": registry::OCI_CONFIG,
            "digest": config_digest,
            "size": config.len()
        },
        "layers": [{
            "mediaType": registry::OCI_LAYER_GZIP,
            "digest": layer_digest,
            "size": layer.len()
        }]
    })
    .to_string()
    .into_bytes()
}

/// Put `manifest` under its digest and return an index entry for it.
fn put_manifest(registry: &TestRegistry, manifest: &[u8], platform: Option<Value>) -> Value {
    let digest = digest_of(manifest);
    registry.put_manifest(REPOSITORY, &digest, registry::OCI_MANIFEST, manifest);
    let mut entry = json!({
        "mediaType": registry::OCI_MANIFEST,
        "digest": digest,
        "size": manifest.len()
    });
    if let Some(platform) = platform {
        entry["platform"] = platform;
    }
    entry
}

/// A registry with an image for this computer under the tag `v1`.
async fn registry_with_image() -> TestRegistry {
    let registry = TestRegistry::start().await;
    let manifest = put_image(&registry, &config_for(&here()), LAYER);
    registry.put_manifest(REPOSITORY, "v1", registry::OCI_MANIFEST, &manifest);
    registry
}

async fn pull(registry: &TestRegistry, cache: &Path) -> CriResult<OciImage> {
    RegistryClient::new(cache.to_path_buf())
        .pull_image(&registry.reference(REPOSITORY, "v1"))
        .await
}

fn message(result: CriResult<OciImage>) -> String {
    match result {
        Err(CriError::Registry(message) | CriError::Image(message)) => message,
        other => panic!("expected an error about the image, got {other:?}"),
    }
}

/// The names of the files in the blob folder of `cache`.
fn blobs(cache: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(cache.join("blobs")) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

fn cache_name(digest: &str) -> String {
    digest.replace(':', "_")
}

// ── a pull that is cut off ──────────────────────────────────────────────────

/// When the whole program ends in the middle of a pull, the part of a blob it
/// had stays. The next pull removes it, but nothing somebody still writes.
#[tokio::test]
async fn what_a_pull_that_was_cut_off_left_is_removed() {
    use nix::fcntl::{Flock, FlockArg};
    let registry = registry_with_image().await;
    let cache = tempfile::tempdir().unwrap();
    let folder = cache.path().join("blobs");
    std::fs::create_dir(&folder).unwrap();
    let long_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(7200);
    let part = |name: &str| {
        let file = std::fs::File::create(folder.join(name)).unwrap();
        file.set_modified(long_ago).unwrap();
        file
    };
    part(".sha256_aa.1.tmp");
    let _in_use = Flock::lock(part(".sha256_bb.2.tmp"), FlockArg::LockExclusive).unwrap();
    std::fs::File::create(folder.join(".sha256_cc.3.tmp")).unwrap();
    part("sha256_dd");

    pull(&registry, cache.path()).await.unwrap();

    let blobs = blobs(cache.path());
    let left: Vec<&String> = blobs.iter().filter(|name| name.starts_with('.')).collect();
    assert_eq!(left, [".sha256_bb.2.tmp", ".sha256_cc.3.tmp"]);
    assert!(blobs.contains(&"sha256_dd".to_string()));
}

// ── index ───────────────────────────────────────────────────────────────────

/// An index leads to the manifest for this computer, in the media types of
/// OCI and of Docker. The entries for other computers come first, and one
/// describes an attestation, as build tools add them.
#[tokio::test]
async fn an_index_leads_to_the_manifest_for_this_computer() {
    for media_type in [registry::OCI_INDEX, registry::DOCKER_LIST] {
        let registry = TestRegistry::start().await;
        let other = Platform {
            architecture: "s390x-but-not-really".into(),
            os: "linux".into(),
            ..Default::default()
        };
        let foreign = put_image(&registry, &config_for(&other), b"foreign layer");
        let native = put_image(&registry, &config_for(&here()), LAYER);
        let index = json!({
            "schemaVersion": 2,
            "mediaType": media_type,
            "manifests": [
                put_manifest(&registry, &foreign, Some(json!({
                    "architecture": other.architecture, "os": "linux"
                }))),
                put_manifest(&registry, &foreign, Some(json!({
                    "architecture": "unknown", "os": "unknown"
                }))),
                put_manifest(&registry, &native, Some(json!({
                    "architecture": here().architecture, "os": "linux"
                }))),
            ]
        })
        .to_string();
        registry.put_manifest(REPOSITORY, "v1", media_type, index.as_bytes());
        let cache = tempfile::tempdir().unwrap();

        let image = pull(&registry, cache.path()).await.unwrap();

        assert_eq!(image.layers.len(), 1);
        assert_eq!(image.layers[0].digest, digest_of(LAYER));
        assert_eq!(
            image.manifest_digest.as_deref(),
            Some(digest_of(index.as_bytes()).as_str()),
            "the digest a reference `name@digest` would name"
        );
        let blob = image.layers[0].local_path.as_ref().unwrap();
        assert_eq!(std::fs::read(blob).unwrap(), LAYER);
        assert!(
            !blobs(cache.path()).contains(&cache_name(&digest_of(b"foreign layer"))),
            "nothing of the other computers is fetched"
        );
    }
}

#[tokio::test]
async fn an_index_without_an_image_for_this_computer_says_what_it_has() {
    let registry = TestRegistry::start().await;
    let manifest = put_image(&registry, &config_for(&here()), LAYER);
    let index = json!({
        "schemaVersion": 2,
        "manifests": [
            put_manifest(&registry, &manifest, Some(json!({
                "architecture": "vax", "os": "linux"
            }))),
            put_manifest(&registry, &manifest, Some(json!({
                "architecture": "pdp11", "os": "linux", "variant": "v45"
            }))),
        ]
    });
    registry.put_manifest(
        REPOSITORY,
        "v1",
        registry::OCI_INDEX,
        index.to_string().as_bytes(),
    );
    let cache = tempfile::tempdir().unwrap();

    let why = message(pull(&registry, cache.path()).await);

    assert!(why.contains(&here().architecture), "{why}");
    assert!(why.contains("linux/vax"), "{why}");
    assert!(why.contains("linux/pdp11/v45"), "{why}");
}

/// An index may name another index (image-index.md, `manifests`).
#[tokio::test]
async fn an_index_in_an_index_is_followed_up_to_a_depth() {
    let registry = TestRegistry::start().await;
    let manifest = put_image(&registry, &config_for(&here()), LAYER);
    let mut entry = put_manifest(&registry, &manifest, None);
    let nest = |entry: &Value| {
        let index = json!({ "schemaVersion": 2, "mediaType": registry::OCI_INDEX,
                            "manifests": [entry] })
        .to_string();
        registry.put_manifest(
            REPOSITORY,
            &digest_of(index.as_bytes()),
            registry::OCI_INDEX,
            index.as_bytes(),
        );
        registry.put_manifest(REPOSITORY, "v1", registry::OCI_INDEX, index.as_bytes());
        json!({ "mediaType": registry::OCI_INDEX, "digest": digest_of(index.as_bytes()),
                "size": index.len() })
    };
    for _ in 0..2 {
        entry = nest(&entry);
    }
    let cache = tempfile::tempdir().unwrap();
    let image = pull(&registry, cache.path()).await.unwrap();
    assert_eq!(image.layers[0].digest, digest_of(LAYER));

    for _ in 0..20 {
        entry = nest(&entry);
    }
    let cache = tempfile::tempdir().unwrap();
    let why = message(pull(&registry, cache.path()).await);
    assert!(why.contains("index"), "{why}");
}

/// A document that is an index and a manifest at the same time could be
/// read in two ways, so it is not read at all.
#[tokio::test]
async fn a_document_that_is_index_and_manifest_is_refused() {
    let registry = TestRegistry::start().await;
    let manifest = put_image(&registry, &config_for(&here()), LAYER);
    let mut both: Value = serde_json::from_slice(&manifest).unwrap();
    both["manifests"] = json!([put_manifest(&registry, &manifest, None)]);
    registry.put_manifest(
        REPOSITORY,
        "v1",
        registry::OCI_MANIFEST,
        both.to_string().as_bytes(),
    );
    let cache = tempfile::tempdir().unwrap();

    let why = message(pull(&registry, cache.path()).await);

    assert!(why.contains("index") && why.contains("manifest"), "{why}");
}

// ── configuration ───────────────────────────────────────────────────────────

#[tokio::test]
async fn the_configuration_of_the_image_is_read() {
    let registry = registry_with_image().await;
    let cache = tempfile::tempdir().unwrap();

    let image = pull(&registry, cache.path()).await.unwrap();

    let config = &image.config;
    assert_eq!(config.entrypoint, ["/bin/serve"]);
    assert_eq!(config.cmd, ["--port", "80"]);
    assert_eq!(config.env["PATH"], "/bin");
    assert_eq!(config.env["GREETING"], "hello=world");
    assert_eq!(config.env["EMPTY"], "");
    assert_eq!(config.user.as_deref(), Some("app:staff"));
    assert_eq!(config.working_dir.as_deref(), Some("/srv"));
    assert_eq!(config.stop_signal.as_deref(), Some("SIGQUIT"));
    assert_eq!(config.volumes, ["/cache", "/data"]);
    assert_eq!(config.exposed_ports, ["53/udp", "80/tcp"]);
    assert_eq!(config.labels["org.example.team"], "a");
    assert_eq!(config.diff_ids, [digest_of(b"unpacked")]);
    assert_eq!(
        image.digest,
        digest_of(config_for(&here()).to_string().as_bytes())
    );
}

/// Build tools write `null` for what an image does not set.
#[tokio::test]
async fn a_configuration_full_of_nulls_is_an_empty_one() {
    let registry = TestRegistry::start().await;
    let config = json!({
        "architecture": here().architecture, "os": "linux",
        "config": { "Entrypoint": null, "Cmd": null, "Env": null, "User": "",
                    "WorkingDir": "", "Volumes": null, "ExposedPorts": null, "Labels": null },
        "rootfs": { "type": "layers", "diff_ids": [digest_of(b"unpacked")] }
    });
    let manifest = put_image(&registry, &config, LAYER);
    registry.put_manifest(REPOSITORY, "v1", registry::DOCKER_MANIFEST, &manifest);
    let cache = tempfile::tempdir().unwrap();

    let config = pull(&registry, cache.path()).await.unwrap().config;

    assert!(config.entrypoint.is_empty() && config.cmd.is_empty() && config.env.is_empty());
    assert_eq!(config.user, None);
    assert_eq!(config.working_dir, None);
    assert_eq!(config.stop_signal, None);
}

/// Without an index only the configuration says what computer an image is
/// for.
#[tokio::test]
async fn an_image_for_another_computer_is_refused() {
    let registry = TestRegistry::start().await;
    let vax = Platform {
        architecture: "vax".into(),
        os: "linux".into(),
        ..Default::default()
    };
    let manifest = put_image(&registry, &config_for(&vax), LAYER);
    registry.put_manifest(REPOSITORY, "v1", registry::OCI_MANIFEST, &manifest);
    let cache = tempfile::tempdir().unwrap();

    let why = message(pull(&registry, cache.path()).await);

    assert!(why.contains("linux/vax"), "{why}");
    assert!(
        registry
            .seen_below(&format!("/v2/{REPOSITORY}/blobs/"))
            .len()
            == 1,
        "the layers are not fetched for nothing"
    );
}

/// Registries also hold things that are no container images, such as Helm
/// charts and signatures.
#[tokio::test]
async fn something_that_is_no_container_image_is_refused() {
    for (config_type, layer_type) in [
        (
            "application/vnd.cncf.helm.config.v1+json",
            registry::OCI_LAYER_GZIP,
        ),
        (registry::OCI_CONFIG, "application/vnd.example.other"),
    ] {
        let registry = TestRegistry::start().await;
        let manifest = put_image(&registry, &config_for(&here()), LAYER);
        let mut manifest: Value = serde_json::from_slice(&manifest).unwrap();
        manifest["config"]["mediaType"] = json!(config_type);
        manifest["layers"][0]["mediaType"] = json!(layer_type);
        registry.put_manifest(
            REPOSITORY,
            "v1",
            registry::OCI_MANIFEST,
            manifest.to_string().as_bytes(),
        );
        let cache = tempfile::tempdir().unwrap();

        let why = message(pull(&registry, cache.path()).await);

        assert!(
            why.contains(config_type) || why.contains(layer_type),
            "{why}"
        );
    }
}

/// The number of layers and of their `diff_ids` belong together.
#[tokio::test]
async fn a_configuration_that_does_not_fit_the_layers_is_refused() {
    let registry = TestRegistry::start().await;
    let mut config = config_for(&here());
    config["rootfs"]["diff_ids"] = json!([]);
    let manifest = put_image(&registry, &config, LAYER);
    registry.put_manifest(REPOSITORY, "v1", registry::OCI_MANIFEST, &manifest);
    let cache = tempfile::tempdir().unwrap();

    let why = message(pull(&registry, cache.path()).await);

    assert!(why.contains("diff_ids"), "{why}");
}

// ── digests ─────────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_manifest_reached_through_a_digest_has_to_have_it() {
    let registry = TestRegistry::start().await;
    let manifest = put_image(&registry, &config_for(&here()), LAYER);
    let entry = put_manifest(&registry, &manifest, None);
    let index = json!({ "schemaVersion": 2, "manifests": [entry.clone()] }).to_string();
    registry.put_manifest(REPOSITORY, "v1", registry::OCI_INDEX, index.as_bytes());
    // Something else is served under the digest the index names.
    let mut other = manifest.clone();
    other.push(b' ');
    registry.put_manifest(
        REPOSITORY,
        entry["digest"].as_str().unwrap(),
        registry::OCI_MANIFEST,
        &other,
    );
    let cache = tempfile::tempdir().unwrap();

    let why = message(pull(&registry, cache.path()).await);

    assert!(why.contains("digest mismatch"), "{why}");
}

#[tokio::test]
async fn a_reference_with_a_digest_is_held_to_it() {
    let registry = registry_with_image().await;
    let manifest = put_image(&registry, &config_for(&here()), LAYER);
    let digest = digest_of(&manifest);
    registry.put_manifest(REPOSITORY, &digest, registry::OCI_MANIFEST, &manifest);
    let cache = tempfile::tempdir().unwrap();
    let client = RegistryClient::new(cache.path().to_path_buf());

    // A tag next to the digest is only a remark.
    for reference in [
        format!("{}/{REPOSITORY}@{digest}", registry.address),
        format!("{}/{REPOSITORY}:gone@{digest}", registry.address),
    ] {
        let image = client.pull_image(&reference).await.unwrap();
        assert_eq!(image.manifest_digest.as_deref(), Some(digest.as_str()));
        assert_eq!(image.reference, reference);
    }

    let wrong = digest_of(b"something else");
    registry.put_manifest(REPOSITORY, &wrong, registry::OCI_MANIFEST, &manifest);
    let why = message(
        client
            .pull_image(&format!("{}/{REPOSITORY}@{wrong}", registry.address))
            .await,
    );
    assert!(why.contains("digest mismatch"), "{why}");
}

// ── sizes ───────────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_manifest_without_end_is_not_read_to_the_end() {
    let registry = TestRegistry::start().await;
    let mut huge = put_image(&registry, &config_for(&here()), LAYER);
    huge.resize(5 * 1024 * 1024, b' ');
    registry.put_manifest(REPOSITORY, "v1", registry::OCI_MANIFEST, &huge);
    let cache = tempfile::tempdir().unwrap();

    let why = message(pull(&registry, cache.path()).await);

    assert!(why.contains("larger than"), "{why}");
}

/// A blob has the size its descriptor says, and the digest. What does not
/// is not kept, and neither is a half-written file.
#[tokio::test]
async fn a_blob_that_is_not_what_its_descriptor_says_is_not_kept() {
    let mut other = LAYER.to_vec();
    other[0] ^= 1;
    let mut longer = LAYER.to_vec();
    longer.extend_from_slice(b" and more");
    for (served, expected) in [
        (other.as_slice(), "digest mismatch"),
        (longer.as_slice(), "larger than"),
        (&LAYER[..LAYER.len() - 1], "ended after"),
    ] {
        let registry = registry_with_image().await;
        // Streamed, so that no Content-Length gives the size away.
        let body = served.to_vec();
        registry.put_streamed_blob(REPOSITORY, &digest_of(LAYER), move || {
            axum::body::Body::from_stream(tokio_stream_of(vec![body.clone()]))
        });
        let cache = tempfile::tempdir().unwrap();

        let why = message(pull(&registry, cache.path()).await);

        assert!(why.contains(expected), "expected {expected:?}: {why}");
        assert!(
            !blobs(cache.path())
                .iter()
                .any(|name| name.contains(&cache_name(&digest_of(LAYER)))),
            "left behind: {:?}",
            blobs(cache.path())
        );
    }
}

/// A descriptor that promises more than an image may have is refused before
/// anything is fetched.
#[tokio::test]
async fn a_descriptor_beyond_the_limit_is_refused() {
    let registry = TestRegistry::start().await;
    let manifest = put_image(&registry, &config_for(&here()), LAYER);
    let mut manifest: Value = serde_json::from_slice(&manifest).unwrap();
    manifest["layers"][0]["size"] = json!(u64::MAX / 2);
    registry.put_manifest(
        REPOSITORY,
        "v1",
        registry::OCI_MANIFEST,
        manifest.to_string().as_bytes(),
    );
    let cache = tempfile::tempdir().unwrap();

    let why = message(pull(&registry, cache.path()).await);

    assert!(why.contains("limit"), "{why}");
    assert!(registry
        .seen_below(&format!("/v2/{REPOSITORY}/blobs/{}", digest_of(LAYER)))
        .is_empty());
}

/// A stream of `chunks`.
fn tokio_stream_of(
    chunks: Vec<Vec<u8>>,
) -> impl futures_util::Stream<Item = Result<Vec<u8>, std::convert::Infallible>> {
    futures_util::stream::iter(chunks.into_iter().map(Ok))
}

/// A layer goes to the disk while it is read: the first part is there
/// before the registry has sent the last.
#[tokio::test]
async fn a_blob_is_written_while_it_is_read() {
    let layer = vec![7u8; 3 * 1024 * 1024];
    let registry = TestRegistry::start().await;
    let manifest = put_image(&registry, &config_for(&here()), &layer);
    registry.put_manifest(REPOSITORY, "v1", registry::OCI_MANIFEST, &manifest);
    let release = std::sync::Arc::new(tokio::sync::Notify::new());
    {
        let (layer, release) = (layer.clone(), release.clone());
        registry.put_streamed_blob(REPOSITORY, &digest_of(&layer), move || {
            let (layer, release) = (layer.clone(), release.clone());
            axum::body::Body::from_stream(futures_util::stream::unfold(0usize, move |sent| {
                let (layer, release) = (layer.clone(), release.clone());
                async move {
                    let half = layer.len() / 2;
                    match sent {
                        0 => Some((Ok::<_, std::io::Error>(layer[..half].to_vec()), half)),
                        s if s == half => {
                            release.notified().await;
                            Some((Ok(layer[half..].to_vec()), layer.len()))
                        }
                        _ => None,
                    }
                }
            }))
        });
    }
    let cache = tempfile::tempdir().unwrap();
    let written = || -> u64 {
        std::fs::read_dir(cache.path().join("blobs"))
            .map(|entries| {
                entries
                    .map(|e| e.unwrap().metadata().map(|m| m.len()).unwrap_or(0))
                    .sum()
            })
            .unwrap_or(0)
    };

    let pulling = pull(&registry, cache.path());
    let watching = async {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        while written() < 1024 * 1024 {
            assert!(
                tokio::time::Instant::now() < deadline,
                "only {} bytes on the disk while half of the layer was sent",
                written()
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        release.notify_one();
    };
    let (image, ()) = tokio::join!(pulling, watching);

    let blob = image.unwrap().layers[0].local_path.clone().unwrap();
    assert_eq!(std::fs::read(blob).unwrap(), layer);
}

// ── tokens and credentials ──────────────────────────────────────────────────

#[tokio::test]
async fn the_token_comes_from_where_the_registry_says_and_serves_the_blobs_too() {
    for without_scope in [false, true] {
        let registry = registry_with_image().await;
        registry.set_access(Access::Token {
            account: None,
            without_scope,
        });
        let cache = tempfile::tempdir().unwrap();

        pull(&registry, cache.path()).await.unwrap();

        let asked = registry.seen_below("/token");
        assert_eq!(asked.len(), 1, "one token is enough: {asked:?}");
        assert!(asked[0].query.contains("service=test%20registry"));
        assert!(
            asked[0]
                .query
                .contains("scope=repository%3Ateam%2Fapp%3Apull"),
            "{}",
            asked[0].query
        );
        let blobs = registry.seen_below(&format!("/v2/{REPOSITORY}/blobs/"));
        assert_eq!(blobs.len(), 2, "configuration and layer: {blobs:?}");
        assert!(blobs
            .iter()
            .all(|b| b.authorization.as_deref() == Some("Bearer ticket-1")));
    }
}

/// A token that is no longer good is replaced once per request, not again
/// and again.
#[tokio::test]
async fn a_token_that_has_run_out_is_replaced() {
    let registry = registry_with_image().await;
    registry.set_access(Access::Token {
        account: None,
        without_scope: false,
    });
    registry.set_token_uses(1);
    let cache = tempfile::tempdir().unwrap();
    pull(&registry, cache.path()).await.unwrap();
    assert_eq!(registry.seen_below("/token").len(), 3);

    let registry = registry_with_image().await;
    registry.set_access(Access::Token {
        account: None,
        without_scope: false,
    });
    registry.set_token_uses(0);
    let cache = tempfile::tempdir().unwrap();
    let why = message(pull(&registry, cache.path()).await);
    assert!(why.contains("401"), "{why}");
    assert_eq!(registry.seen_below("/token").len(), 1);
}

/// User name and password go to the token service the registry names and
/// not along with the requests for the image.
#[tokio::test]
async fn credentials_are_used_for_the_token_only() {
    let registry = registry_with_image().await;
    let account = AuthScheme::Basic {
        username: "reader".into(),
        password: "example".into(),
    };
    registry.set_access(Access::Token {
        account: account.authorization_header(),
        without_scope: false,
    });
    let cache = tempfile::tempdir().unwrap();
    let client = RegistryClient::new(cache.path().to_path_buf());
    let reference = registry.reference(REPOSITORY, "v1");

    let why = message(client.pull_image(&reference).await);
    assert!(why.contains("401"), "{why}");
    client.pull_image_as(&reference, &account).await.unwrap();

    for seen in registry.seen_below("/v2/") {
        assert!(
            !seen
                .authorization
                .as_deref()
                .unwrap_or("")
                .starts_with("Basic"),
            "{seen:?}"
        );
    }
}

#[tokio::test]
async fn a_registry_that_asks_for_a_user_name_gets_it() {
    let registry = registry_with_image().await;
    let account = AuthScheme::Basic {
        username: "reader".into(),
        password: "example".into(),
    };
    registry.set_access(Access::Basic {
        authorization: account.authorization_header().unwrap(),
    });
    let cache = tempfile::tempdir().unwrap();
    let client = RegistryClient::new(cache.path().to_path_buf());
    let reference = registry.reference(REPOSITORY, "v1");

    let why = message(client.pull_image(&reference).await);
    assert!(why.contains("user name"), "{why}");
    client.pull_image_as(&reference, &account).await.unwrap();
}

/// Credentials in a form the pull cannot use yet are an error, not a pull
/// without them.
#[tokio::test]
async fn credentials_that_cannot_be_used_are_named() {
    let registry = registry_with_image().await;
    registry.set_access(Access::Token {
        account: Some("Basic somebody".into()),
        without_scope: false,
    });
    let cache = tempfile::tempdir().unwrap();
    let client = RegistryClient::new(cache.path().to_path_buf());

    let why = message(
        client
            .pull_image_as(
                &registry.reference(REPOSITORY, "v1"),
                &AuthScheme::AwsEcr {
                    access_key_id: "example".into(),
                    secret_access_key: "example".into(),
                    region: "eu-west-1".into(),
                },
            )
            .await,
    );

    assert!(why.contains("user name and password"), "{why}");
    assert!(registry.seen_below("/token").is_empty());
}

/// Registries send the client elsewhere for the blobs. The token stays with
/// the registry it is for.
#[tokio::test]
async fn a_redirect_to_another_server_takes_no_token_along() {
    let registry = registry_with_image().await;
    let storage = TestRegistry::start().await;
    storage.put_blob(REPOSITORY, LAYER);
    storage.put_blob(REPOSITORY, config_for(&here()).to_string().as_bytes());
    registry.redirect_blobs_to(&storage);
    registry.set_access(Access::Token {
        account: None,
        without_scope: false,
    });
    let cache = tempfile::tempdir().unwrap();

    let image = pull(&registry, cache.path()).await.unwrap();

    assert_eq!(
        std::fs::read(image.layers[0].local_path.as_ref().unwrap()).unwrap(),
        LAYER
    );
    let seen = storage.seen();
    assert_eq!(seen.len(), 2);
    assert!(
        seen.iter().all(|s| s.authorization.is_none()),
        "the other server saw a token: {seen:?}"
    );
}

/// The other server may ask who is there. It is not the registry, so it is
/// not told, neither directly nor through a token service of its own.
#[tokio::test]
async fn only_the_registry_is_told_who_asks() {
    let account = AuthScheme::Basic {
        username: "reader".into(),
        password: "example".into(),
    };
    let known = account.authorization_header();
    for access in [
        Access::Basic {
            authorization: known.clone().unwrap(),
        },
        Access::Token {
            account: known,
            without_scope: false,
        },
    ] {
        let registry = registry_with_image().await;
        let storage = TestRegistry::start().await;
        storage.put_blob(REPOSITORY, LAYER);
        storage.put_blob(REPOSITORY, config_for(&here()).to_string().as_bytes());
        storage.set_access(access);
        registry.redirect_blobs_to(&storage);
        let cache = tempfile::tempdir().unwrap();
        let client = RegistryClient::new(cache.path().to_path_buf());
        let reference = registry.reference(REPOSITORY, "v1");

        let why = message(client.pull_image_as(&reference, &account).await);

        assert!(why.contains("401"), "{why}");
        let seen = storage.seen();
        assert_eq!(seen.len(), 1, "{seen:?}");
        assert_eq!(seen[0].authorization, None);
    }
}

/// User name and password go to the token service, so the way there has to
/// be a safe one.
#[tokio::test]
async fn a_token_service_without_https_is_not_asked() {
    let registry = registry_with_image().await;
    registry.set_access(Access::Token {
        account: None,
        without_scope: false,
    });
    registry.set_token_service("http://192.0.2.1/token");
    let cache = tempfile::tempdir().unwrap();

    let why = message(pull(&registry, cache.path()).await);

    assert!(why.contains("without HTTPS"), "{why}");
}

/// Two servers that send each other the client do not keep it.
#[tokio::test]
async fn redirects_come_to_an_end() {
    let registry = registry_with_image().await;
    registry.redirect_blobs_to(&registry);
    let cache = tempfile::tempdir().unwrap();

    let why = message(pull(&registry, cache.path()).await);

    assert!(why.contains("too many redirects"), "{why}");
    let asked = registry.seen_below(&format!("/v2/{REPOSITORY}/blobs/"));
    assert!(asked.len() < 10, "{}", asked.len());
}

/// The credentials that are stored for a registry are used for a pull from
/// it, and a pull from another registry does not see them.
#[tokio::test]
async fn stored_credentials_belong_to_one_registry() {
    use cave_cri::auth::CredentialStore;
    let mine = registry_with_image().await;
    let other = registry_with_image().await;
    let account = AuthScheme::Basic {
        username: "reader".into(),
        password: "example".into(),
    };
    for registry in [&mine, &other] {
        registry.set_access(Access::Basic {
            authorization: account.authorization_header().unwrap(),
        });
    }
    let credentials = CredentialStore::new();
    credentials.set(&mine.address, account);
    let cache = tempfile::tempdir().unwrap();
    let client = RegistryClient::new(cache.path().to_path_buf());

    client
        .pull_image_with(&mine.reference(REPOSITORY, "v1"), &credentials)
        .await
        .unwrap();
    let why = message(
        client
            .pull_image_with(&other.reference(REPOSITORY, "v1"), &credentials)
            .await,
    );

    assert!(why.contains("user name"), "{why}");
    assert!(other.seen().iter().all(|s| s.authorization.is_none()));
}

// ── references ──────────────────────────────────────────────────────────────

/// A reference that is none does not become a request.
#[tokio::test]
async fn a_malformed_reference_is_refused_before_anything_is_asked() {
    let cache = tempfile::tempdir().unwrap();
    let client = RegistryClient::new(cache.path().to_path_buf());
    for reference in [
        "",
        " ",
        "Upper/case",
        "a//b",
        "../../etc",
        "127.0.0.1:1/../x",
        "127.0.0.1:1/x/../y:v1",
        "127.0.0.1:1/x:tag/../../y",
        "127.0.0.1:1/x?y=z",
        "127.0.0.1:1/x#y",
        "127.0.0.1:1/x y",
        "user@127.0.0.1:1/x",
        "127.0.0.1:port/x",
        "127.0.0.1:1/x:-tag",
        "127.0.0.1:1/x@sha256:abc",
        "127.0.0.1:1/x@md5:d41d8cd98f00b204e9800998ecf8427e",
        "-registry/x",
        "http://127.0.0.1:1/x",
    ] {
        let why = message(client.pull_image(reference).await);
        assert!(
            why.contains("not an image reference"),
            "{reference:?}: {why}"
        );
    }
}
