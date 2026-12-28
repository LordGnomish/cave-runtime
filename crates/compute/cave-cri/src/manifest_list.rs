// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Multi-architecture image support — OCI image index / Docker manifest list.
//!
//! When a registry stores a single tag for multiple platforms it serves a
//! "manifest list" (Docker) or "image index" (OCI) instead of a leaf
//! manifest. Each entry pins one `(architecture, os, [variant])` tuple to a
//! concrete leaf-manifest digest.
//!
//! Upstream:
//! - containerd: `images/converter/multi-arch.go`
//! - oci-spec:   <https://github.com/opencontainers/image-spec/blob/main/image-index.md>

use serde::{Deserialize, Serialize};

/// `Platform` mirrors `runtime-spec` and the OCI image index spec.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Platform {
    pub architecture: String,
    pub os: String,
    /// CPU variant — e.g. `v8` for arm64, `v6` / `v7` for arm.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variant: Option<String>,
    /// Required minimum OS version (Windows-only in practice).
    #[serde(
        rename = "os.version",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub os_version: Option<String>,
    /// Required OS feature flags.
    #[serde(rename = "os.features", default, skip_serializing_if = "Vec::is_empty")]
    pub os_features: Vec<String>,
}

/// `os/architecture[/variant]`, as tools write it.
impl std::fmt::Display for Platform {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.os, self.architecture)?;
        match &self.variant {
            Some(variant) => write!(f, "/{variant}"),
            None => Ok(()),
        }
    }
}

impl Platform {
    pub fn linux_amd64() -> Self {
        Self {
            architecture: "amd64".into(),
            os: "linux".into(),
            ..Default::default()
        }
    }
    pub fn linux_arm64() -> Self {
        Self {
            architecture: "arm64".into(),
            os: "linux".into(),
            variant: Some("v8".into()),
            ..Default::default()
        }
    }
    pub fn windows_amd64() -> Self {
        Self {
            architecture: "amd64".into(),
            os: "windows".into(),
            ..Default::default()
        }
    }
    /// The platform of the computer this program runs on, with the names an
    /// index uses.
    pub fn current_host() -> Self {
        let cpuinfo = match std::env::consts::ARCH {
            // The variant of a 32-bit arm computer is nowhere else.
            "arm" => std::fs::read_to_string("/proc/cpuinfo").unwrap_or_default(),
            _ => String::new(),
        };
        Self::from_rust_names(
            std::env::consts::ARCH,
            std::env::consts::OS,
            cfg!(target_endian = "little"),
            &cpuinfo,
        )
    }

    /// The platform of the images that containers on this computer are made
    /// of: Linux, whatever this program runs on.
    pub fn for_containers() -> Self {
        Self {
            os: "linux".into(),
            ..Self::current_host()
        }
    }

    /// From the names in `std::env::consts` to those of `GOARCH` and `GOOS`,
    /// which is what an index uses (image-index.md, `platform`). `cpuinfo`
    /// is the content of `/proc/cpuinfo` and only matters for `arm`.
    fn from_rust_names(arch: &str, os: &str, little_endian: bool, cpuinfo: &str) -> Self {
        let architecture = match (arch, little_endian) {
            ("x86_64", _) => "amd64",
            ("x86", _) => "386",
            ("aarch64", _) => "arm64",
            ("loongarch64", _) => "loong64",
            ("powerpc64", true) => "ppc64le",
            ("powerpc64", false) => "ppc64",
            ("mips64", true) => "mips64le",
            ("mips", true) => "mipsle",
            (other, _) => other,
        };
        let variant = match architecture {
            "arm64" => Some("v8".to_string()),
            "arm" => Some(arm_variant(cpuinfo)),
            _ => None,
        };
        Self {
            architecture: architecture.into(),
            os: if os == "macos" { "darwin" } else { os }.into(),
            variant,
            ..Default::default()
        }
    }

    /// How well an image for `self` suits the computer `target`: the lower
    /// the better, `None` if it does not run there.
    ///
    /// The variant is a requirement: a computer runs images for its own and
    /// for older variants. A variant whose place in that order is not known
    /// only suits a target that names it.
    fn suits(&self, target: &Platform) -> Option<u32> {
        if self.architecture.is_empty() && self.os.is_empty() {
            // No platform, no requirements: the last choice.
            return Some(u32::MAX);
        }
        if self.architecture != target.architecture || self.os != target.os {
            return None;
        }
        let Some(offered) = self.variant.as_deref().filter(|v| !v.is_empty()) else {
            // Usually built for the common variant, which is ARMv7 for
            // `arm`: on an older one everything else is a better guess.
            let old_arm = target.architecture == "arm" && target.generation() < Some(7);
            return Some(if old_arm { 1000 } else { 1 });
        };
        if target.variant.as_deref() == Some(offered) {
            return Some(0);
        }
        match (self.generation(), target.generation()) {
            (Some(offered), Some(own)) if offered <= own => Some(2 * (own - offered)),
            _ => None,
        }
    }

    /// The place of the variant in the order of its architecture. Without a
    /// variant it is the one every computer of the architecture has.
    fn generation(&self) -> Option<u32> {
        let variant = self.variant.as_deref().filter(|v| !v.is_empty());
        let number = |v: &str| v.strip_prefix('v').unwrap_or(v).parse::<u32>().ok();
        match (self.architecture.as_str(), variant) {
            ("arm", None) => Some(6),
            ("arm", Some(v)) => number(v).filter(|n| (5..=8).contains(n)),
            ("arm64", None | Some("v8" | "8" | "v8.0")) => Some(8),
            ("amd64", None) => Some(1),
            ("amd64", Some(v)) => number(v).filter(|n| (1..=4).contains(n)),
            ("ppc64le", None | Some("power8")) => Some(8),
            ("riscv64", None | Some("rva20u64")) => Some(20),
            _ => None,
        }
    }
}

/// The variant of a 32-bit arm computer from `/proc/cpuinfo`.
///
/// The kernel of an ARMv6 can say `CPU architecture: 7`; the model name is
/// right then (containerd: `platforms/cpuinfo_linux.go`). If nothing is
/// known, `v6` is the careful answer.
fn arm_variant(cpuinfo: &str) -> String {
    let field = |name: &str| {
        cpuinfo.lines().find_map(|line| {
            let (key, value) = line.split_once(':')?;
            (key.trim().eq_ignore_ascii_case(name)).then(|| value.trim().to_string())
        })
    };
    let v6_model = field("model name")
        .is_some_and(|model| model.to_ascii_lowercase().starts_with("armv6-compatible"));
    let version = field("CPU architecture").and_then(|v| {
        let digits: String = v.chars().take_while(char::is_ascii_digit).collect();
        digits.parse::<u32>().ok()
    });
    match version {
        Some(n @ (5 | 6 | 8)) => format!("v{n}"),
        Some(7) if !v6_model => "v7".into(),
        _ => "v6".into(),
    }
}

/// One manifest entry within an image index.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestListEntry {
    pub digest: String,
    pub size: u64,
    #[serde(rename = "mediaType")]
    pub media_type: String,
    /// Empty if the entry has none, which the specification allows.
    #[serde(default)]
    pub platform: Platform,
}

/// OCI image index / Docker manifest list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestList {
    #[serde(rename = "schemaVersion")]
    pub schema_version: u32,
    /// Empty if the index does not say, which the specification allows.
    #[serde(rename = "mediaType", default)]
    pub media_type: String,
    pub manifests: Vec<ManifestListEntry>,
}

impl ManifestList {
    /// The entry for the computer `target`: same architecture and system,
    /// its own variant before older ones, and of several that suit it
    /// equally the first (image-index.md, `platform`). An entry without a
    /// platform is taken if there is no other. `None` means that no entry
    /// runs on `target`.
    pub fn select(&self, target: &Platform) -> Option<&ManifestListEntry> {
        self.manifests
            .iter()
            .filter_map(|m| Some((m.platform.suits(target)?, m)))
            .min_by_key(|(rank, _)| *rank)
            .map(|(_, m)| m)
    }

    /// True if the list is a multi-arch image index (more than one entry).
    pub fn is_multi_arch(&self) -> bool {
        self.manifests.len() > 1
    }

    /// Distinct platforms advertised.
    pub fn platforms(&self) -> Vec<&Platform> {
        self.manifests.iter().map(|m| &m.platform).collect()
    }
}

/// Recognised manifest-list media types.
pub const OCI_INDEX_MEDIA_TYPE: &str = "application/vnd.oci.image.index.v1+json";
pub const DOCKER_MANIFEST_LIST_MEDIA_TYPE: &str =
    "application/vnd.docker.distribution.manifest.list.v2+json";

/// True if `media_type` is one of the known multi-arch index types.
pub fn is_index_media_type(media_type: &str) -> bool {
    media_type == OCI_INDEX_MEDIA_TYPE || media_type == DOCKER_MANIFEST_LIST_MEDIA_TYPE
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(digest: &str, arch: &str, os: &str, variant: Option<&str>) -> ManifestListEntry {
        ManifestListEntry {
            digest: digest.into(),
            size: 1024,
            media_type: "application/vnd.oci.image.manifest.v1+json".into(),
            platform: Platform {
                architecture: arch.into(),
                os: os.into(),
                variant: variant.map(|v| v.to_string()),
                ..Default::default()
            },
        }
    }

    fn sample_list() -> ManifestList {
        ManifestList {
            schema_version: 2,
            media_type: OCI_INDEX_MEDIA_TYPE.into(),
            manifests: vec![
                entry("sha256:amd", "amd64", "linux", None),
                entry("sha256:arm", "arm64", "linux", Some("v8")),
                entry("sha256:win", "amd64", "windows", None),
            ],
        }
    }

    // ── Platform helpers ────────────────────────────────────────────────────

    #[test]
    fn platform_linux_amd64_has_no_variant() {
        let p = Platform::linux_amd64();
        assert_eq!(p.architecture, "amd64");
        assert_eq!(p.os, "linux");
        assert!(p.variant.is_none());
    }

    #[test]
    fn platform_linux_arm64_uses_v8_variant() {
        let p = Platform::linux_arm64();
        assert_eq!(p.architecture, "arm64");
        assert_eq!(p.variant.as_deref(), Some("v8"));
    }

    #[test]
    fn platform_current_host_is_populated() {
        let p = Platform::current_host();
        assert!(!p.architecture.is_empty());
        assert!(!p.os.is_empty());
    }

    // ── select ──────────────────────────────────────────────────────────────

    #[test]
    fn select_amd64_linux_picks_amd_entry() {
        let list = sample_list();
        let m = list.select(&Platform::linux_amd64()).unwrap();
        assert_eq!(m.digest, "sha256:amd");
    }

    #[test]
    fn select_arm64_v8_picks_arm_entry_with_variant() {
        let list = sample_list();
        let m = list.select(&Platform::linux_arm64()).unwrap();
        assert_eq!(m.digest, "sha256:arm");
    }

    #[test]
    fn select_windows_amd64_picks_windows_entry() {
        let list = sample_list();
        let m = list.select(&Platform::windows_amd64()).unwrap();
        assert_eq!(m.digest, "sha256:win");
    }

    #[test]
    fn select_unknown_platform_returns_none() {
        let list = sample_list();
        let p = Platform {
            architecture: "riscv64".into(),
            os: "linux".into(),
            ..Default::default()
        };
        assert!(list.select(&p).is_none());
    }

    #[test]
    fn select_prefers_exact_variant_over_unversioned() {
        let list = ManifestList {
            schema_version: 2,
            media_type: OCI_INDEX_MEDIA_TYPE.into(),
            manifests: vec![
                entry("sha256:bare", "arm", "linux", None),
                entry("sha256:v6", "arm", "linux", Some("v6")),
                entry("sha256:v7", "arm", "linux", Some("v7")),
            ],
        };
        let target = Platform {
            architecture: "arm".into(),
            os: "linux".into(),
            variant: Some("v7".into()),
            ..Default::default()
        };
        let m = list.select(&target).unwrap();
        assert_eq!(m.digest, "sha256:v7");
    }

    #[test]
    fn select_falls_back_to_unversioned_when_variant_missing() {
        let list = ManifestList {
            schema_version: 2,
            media_type: OCI_INDEX_MEDIA_TYPE.into(),
            manifests: vec![entry("sha256:bare", "arm", "linux", None)],
        };
        let target = Platform {
            architecture: "arm".into(),
            os: "linux".into(),
            variant: Some("v7".into()),
            ..Default::default()
        };
        let m = list.select(&target).unwrap();
        assert_eq!(m.digest, "sha256:bare");
    }

    // ── is_multi_arch + platforms ──────────────────────────────────────────

    #[test]
    fn is_multi_arch_true_for_multiple_entries() {
        assert!(sample_list().is_multi_arch());
    }

    #[test]
    fn is_multi_arch_false_for_single_entry() {
        let list = ManifestList {
            schema_version: 2,
            media_type: OCI_INDEX_MEDIA_TYPE.into(),
            manifests: vec![entry("sha256:only", "amd64", "linux", None)],
        };
        assert!(!list.is_multi_arch());
    }

    #[test]
    fn platforms_lists_all_distinct_platforms() {
        let list = sample_list();
        let platforms = list.platforms();
        assert_eq!(platforms.len(), 3);
    }

    // ── the platform of this computer ──────────────────────────────────────

    /// An index uses the names of Go (image-index.md, `architecture`),
    /// Rust has names of its own.
    #[test]
    fn platform_names_are_those_an_index_uses() {
        for (rust, expected) in [
            ("x86_64", "amd64"),
            ("aarch64", "arm64"),
            ("arm", "arm"),
            ("x86", "386"),
            ("powerpc64", "ppc64le"),
            ("riscv64", "riscv64"),
            ("s390x", "s390x"),
            ("loongarch64", "loong64"),
            ("mips64", "mips64le"),
        ] {
            let p = Platform::from_rust_names(rust, "linux", true, "");
            assert_eq!(p.architecture, expected);
            assert_eq!(p.os, "linux");
        }
        assert_eq!(
            Platform::from_rust_names("powerpc64", "linux", false, "").architecture,
            "ppc64"
        );
        assert_eq!(
            Platform::from_rust_names("aarch64", "macos", true, "").os,
            "darwin"
        );
    }

    #[test]
    fn containers_are_for_linux_on_every_computer() {
        let p = Platform::for_containers();
        assert_eq!(p.os, "linux");
        assert_eq!(p.architecture, Platform::current_host().architecture);
    }

    /// The variant of a 32-bit arm computer is in /proc/cpuinfo. The first
    /// Raspberry Pi is an ARMv6 whose kernel says 7 there and has the truth
    /// in the model name.
    #[test]
    fn the_arm_variant_is_read_from_cpuinfo() {
        let variant = |cpuinfo: &str| {
            Platform::from_rust_names("arm", "linux", true, cpuinfo)
                .variant
                .unwrap()
        };
        assert_eq!(
            variant(
                "processor\t: 0\nmodel name\t: ARMv7 Processor rev 4 (v7l)\nCPU architecture: 7\n"
            ),
            "v7"
        );
        assert_eq!(variant("CPU architecture: 8\n"), "v8");
        assert_eq!(variant("CPU architecture: 5TE\n"), "v5");
        assert_eq!(
            variant("model name\t: ARMv6-compatible processor rev 7 (v6l)\nCPU architecture: 7\n"),
            "v6"
        );
        assert_eq!(
            variant("nothing known\n"),
            "v6",
            "the least a kernel supports"
        );
        assert_eq!(
            Platform::from_rust_names("aarch64", "linux", true, "")
                .variant
                .as_deref(),
            Some("v8")
        );
    }

    fn target(architecture: &str, variant: Option<&str>) -> Platform {
        Platform {
            architecture: architecture.into(),
            os: "linux".into(),
            variant: variant.map(str::to_string),
            ..Default::default()
        }
    }

    fn list_of(entries: &[(&str, &str, Option<&str>)]) -> ManifestList {
        ManifestList {
            schema_version: 2,
            media_type: OCI_INDEX_MEDIA_TYPE.into(),
            manifests: entries
                .iter()
                .map(|(digest, arch, variant)| entry(digest, arch, "linux", *variant))
                .collect(),
        }
    }

    /// `variant` is a requirement: a program for a newer one ends with
    /// "illegal instruction" on an older computer.
    #[test]
    fn select_leaves_out_variants_this_computer_cannot_run() {
        let list = list_of(&[
            ("sha256:v5", "arm", Some("v5")),
            ("sha256:v7", "arm", Some("v7")),
        ]);
        let pick = |variant| {
            list.select(&target("arm", Some(variant)))
                .map(|m| m.digest.as_str())
        };
        assert_eq!(pick("v8"), Some("sha256:v7"), "the best that runs");
        assert_eq!(pick("v7"), Some("sha256:v7"));
        assert_eq!(pick("v6"), Some("sha256:v5"));
        let list = list_of(&[("sha256:v7", "arm", Some("v7"))]);
        assert!(list.select(&target("arm", Some("v6"))).is_none());
        let list = list_of(&[("sha256:v9", "arm64", Some("v9"))]);
        assert!(list.select(&target("arm64", Some("v8"))).is_none());
        // How new an x86-64 is, is not known here, so only the variant that
        // all of them have is taken.
        let list = list_of(&[
            ("sha256:v3", "amd64", Some("v3")),
            ("sha256:v1", "amd64", Some("v1")),
        ]);
        assert_eq!(
            list.select(&target("amd64", None)).unwrap().digest,
            "sha256:v1"
        );
        let list = list_of(&[("sha256:v3", "amd64", Some("v3"))]);
        assert!(list.select(&target("amd64", None)).is_none());
        // A variant nobody has heard of is no promise.
        let list = list_of(&[("sha256:x", "arm", Some("hard-float"))]);
        assert!(list.select(&target("arm", Some("v7"))).is_none());
    }

    /// "If multiple manifests match a client or runtime's requirements, the
    /// first matching entry SHOULD be used." (image-index.md)
    #[test]
    fn select_takes_the_first_of_equal_entries() {
        let list = list_of(&[
            ("sha256:first", "amd64", None),
            ("sha256:second", "amd64", None),
        ]);
        assert_eq!(
            list.select(&target("amd64", None)).unwrap().digest,
            "sha256:first"
        );
    }

    /// `platform` is optional. An entry without one has no requirements,
    /// and is taken if nothing names this computer.
    #[test]
    fn select_takes_an_entry_without_platform_last() {
        let mut list = list_of(&[("sha256:any", "", None), ("sha256:mine", "amd64", None)]);
        list.manifests[0].platform = Platform::default();
        assert_eq!(
            list.select(&target("amd64", None)).unwrap().digest,
            "sha256:mine"
        );
        assert_eq!(
            list.select(&target("arm64", None)).unwrap().digest,
            "sha256:any"
        );
    }

    /// The names of image-index.md, and what it leaves optional.
    #[test]
    fn an_index_is_read_with_the_names_of_the_specification() {
        let list: ManifestList = serde_json::from_str(
            r#"{ "schemaVersion": 2, "manifests": [
                { "mediaType": "application/vnd.oci.image.manifest.v1+json",
                  "digest": "sha256:w", "size": 1,
                  "platform": { "architecture": "amd64", "os": "windows",
                                "os.version": "10.0.14393.1066",
                                "os.features": ["win32k"] } },
                { "mediaType": "application/vnd.oci.image.manifest.v1+json",
                  "digest": "sha256:n", "size": 1,
                  "annotations": { "org.example": "x" } } ] }"#,
        )
        .unwrap();
        let windows = &list.manifests[0].platform;
        assert_eq!(windows.os_version.as_deref(), Some("10.0.14393.1066"));
        assert_eq!(windows.os_features, ["win32k"]);
        assert_eq!(list.manifests[1].platform, Platform::default());
        assert!(serde_json::to_string(windows)
            .unwrap()
            .contains("\"os.version\""));
    }

    // ── media types ─────────────────────────────────────────────────────────

    #[test]
    fn is_index_media_type_recognises_oci_and_docker() {
        assert!(is_index_media_type(OCI_INDEX_MEDIA_TYPE));
        assert!(is_index_media_type(DOCKER_MANIFEST_LIST_MEDIA_TYPE));
        assert!(!is_index_media_type(
            "application/vnd.oci.image.manifest.v1+json"
        ));
    }

    // ── Serde ───────────────────────────────────────────────────────────────

    #[test]
    fn manifest_list_roundtrips_through_json() {
        let list = sample_list();
        let json = serde_json::to_string(&list).unwrap();
        let back: ManifestList = serde_json::from_str(&json).unwrap();
        assert_eq!(list, back);
    }

    #[test]
    fn platform_omits_empty_optional_fields_in_json() {
        let p = Platform::linux_amd64();
        let json = serde_json::to_string(&p).unwrap();
        assert!(!json.contains("variant"));
        assert!(!json.contains("os_version"));
        assert!(!json.contains("os_features"));
    }
}
