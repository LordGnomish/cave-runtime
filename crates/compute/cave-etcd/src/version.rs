// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The release of etcd that this crate follows. `parity.manifest.toml` is the
//! only place that names it.

/// `version` under `[upstream]`, without its `v`.
pub fn etcd() -> &'static str {
    let mut lines = include_str!("../parity.manifest.toml").lines();
    lines.find(|line| *line == "[upstream]");
    let version = lines.find(|line| line.starts_with("version"));
    let version = version.and_then(|line| line.split('"').nth(1));
    version.map_or("", |version| version.trim_start_matches('v'))
}

/// What the server says its version is.
pub(crate) fn server() -> String {
    format!("{}-cave", etcd())
}

/// The version of the cluster and of what is in a snapshot (`storageVersion`):
/// the release without its last number.
pub(crate) fn storage() -> String {
    let series = etcd().rsplit_once('.').map_or("", |(series, _)| series);
    format!("{series}.0")
}
