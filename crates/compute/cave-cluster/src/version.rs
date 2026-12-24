// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Kubernetes version management — catalog, validation, upgrade paths.

use crate::error::{ClusterError, ClusterResult};
use chrono::{NaiveDate, Utc};
use serde::{Deserialize, Serialize};

/// A supported Kubernetes version entry.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct K8sVersion {
    pub version: String,
    pub release_date: String,
    pub end_of_life: String,
    pub is_supported: bool,
    pub is_latest: bool,
    pub notes: String,
}

/// Release and end of each version, from `schedule.yaml` and `eol.yaml` of
/// kubernetes/website, as of 24 December 2026. The last is the latest.
const VERSIONS: &[(&str, &str, &str)] = &[
    ("1.27", "2023-04-11", "2024-07-16"),
    ("1.28", "2023-08-15", "2024-10-22"),
    ("1.29", "2023-12-13", "2025-02-28"),
    ("1.30", "2024-04-17", "2025-07-15"),
    ("1.31", "2024-08-13", "2025-11-11"),
    ("1.32", "2024-12-11", "2026-02-28"),
    ("1.33", "2025-04-23", "2026-06-28"),
    ("1.34", "2025-08-27", "2026-10-27"),
    ("1.35", "2025-12-17", "2027-02-28"),
    ("1.36", "2026-04-22", "2027-06-28"),
    ("1.37", "2026-08-26", "2027-10-28"),
    ("1.38", "2026-12-16", "2028-02-28"),
];

/// Whether Kubernetes itself still repairs `version` on `day`.
fn is_supported(version: &str, day: NaiveDate) -> bool {
    let end = VERSIONS.iter().find(|(v, ..)| *v == version);
    end.and_then(|(_, _, end)| end.parse().ok())
        .is_some_and(|end: NaiveDate| day <= end)
}

/// The versions of Kubernetes, and which of them are supported today.
pub fn supported_versions() -> Vec<K8sVersion> {
    let today = Utc::now().date_naive();
    let describe = |&(version, released, end): &(&str, &str, &str)| {
        let is_supported = is_supported(version, today);
        let is_latest = version == latest_version();
        K8sVersion {
            version: version.into(),
            release_date: released.into(),
            end_of_life: end.into(),
            is_supported,
            is_latest,
            notes: match (is_latest, is_supported) {
                (true, _) => "Latest stable",
                (_, true) => "Supported",
                _ => "EOL",
            }
            .into(),
        }
    };
    VERSIONS.iter().map(describe).collect()
}

/// Parse a version string into (major, minor).
fn parse_version(v: &str) -> Option<(u32, u32)> {
    let parts: Vec<&str> = v.split('.').collect();
    match parts.as_slice() {
        [major, minor, ..] => Some((major.parse().ok()?, minor.parse().ok()?)),
        [major] => Some((major.parse().ok()?, 0)),
        _ => None,
    }
}

/// Validate that a version string is in our supported catalog.
pub fn validate_k8s_version(version: &str) -> ClusterResult<()> {
    let versions = supported_versions();
    let found = versions.iter().find(|v| v.version == version);
    match found {
        Some(v) if v.is_supported => Ok(()),
        Some(_) => Err(ClusterError::UnsupportedVersion(format!(
            "{version} is end-of-life"
        ))),
        None => Err(ClusterError::UnsupportedVersion(version.to_string())),
    }
}

/// Validate an upgrade path: only one minor version at a time.
pub fn validate_upgrade(from: &str, to: &str) -> ClusterResult<()> {
    let (from_major, from_minor) =
        parse_version(from).ok_or_else(|| ClusterError::InvalidUpgrade {
            from: from.to_string(),
            to: to.to_string(),
            reason: "invalid source version".into(),
        })?;
    let (to_major, to_minor) = parse_version(to).ok_or_else(|| ClusterError::InvalidUpgrade {
        from: from.to_string(),
        to: to.to_string(),
        reason: "invalid target version".into(),
    })?;

    if to_major < from_major || (to_major == from_major && to_minor < from_minor) {
        return Err(ClusterError::InvalidUpgrade {
            from: from.to_string(),
            to: to.to_string(),
            reason: "cannot downgrade".into(),
        });
    }

    if to_major == from_major && to_minor == from_minor {
        return Err(ClusterError::InvalidUpgrade {
            from: from.to_string(),
            to: to.to_string(),
            reason: "already at target version".into(),
        });
    }

    if to_major == from_major && to_minor > from_minor + 1 {
        return Err(ClusterError::InvalidUpgrade {
            from: from.to_string(),
            to: to.to_string(),
            reason: "can only upgrade one minor version at a time".into(),
        });
    }

    validate_k8s_version(to)?;
    Ok(())
}

/// Get the latest supported version.
pub fn latest_version() -> &'static str {
    VERSIONS[VERSIONS.len() - 1].0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn on(year: i32, month: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(year, month, day).unwrap()
    }

    #[test]
    fn a_version_is_supported_until_its_last_day() {
        assert!(is_supported("1.35", on(2027, 2, 28)));
        assert!(!is_supported("1.35", on(2027, 3, 1)));
        assert!(!is_supported("1.34", on(2026, 12, 24)));
        assert!(!is_supported("2.0", on(2026, 12, 24)));
    }

    #[test]
    fn the_latest_is_the_last_of_the_list_and_the_only_one() {
        let versions = supported_versions();
        let latest: Vec<_> = versions.iter().filter(|v| v.is_latest).collect();
        assert_eq!(latest.len(), 1);
        assert_eq!(latest[0].version, latest_version());
        assert_eq!(latest_version(), "1.38");
        assert_eq!(latest[0].release_date, "2026-12-16");
    }

    #[test]
    fn unsupported_version_fails() {
        assert!(validate_k8s_version("1.25").is_err());
        assert!(validate_k8s_version("1.27").is_err()); // EOL
        assert!(validate_k8s_version("2.0").is_err());
    }

    #[test]
    fn valid_upgrade_path() {
        assert!(validate_upgrade("1.37", "1.38").is_ok());
    }

    #[test]
    fn skip_minor_version_fails() {
        assert!(validate_upgrade("1.36", "1.38").is_err());
    }

    #[test]
    fn downgrade_fails() {
        assert!(validate_upgrade("1.38", "1.37").is_err());
    }

    #[test]
    fn same_version_fails() {
        assert!(validate_upgrade("1.38", "1.38").is_err());
    }
}
