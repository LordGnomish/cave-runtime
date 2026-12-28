// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The stores of a cluster on the disk: their logs, their snapshots, the room
//! that is left for them, and the certificates beside them.
//!
//! What the log of etcd does has the names of etcd 3.7.5
//! (`server/storage/wal/metrics.go`, Apache-2.0), which has the bytes as a
//! gauge.

use super::process::write;
use anyhow::Context;
use prometheus_client::collector::Collector;
use prometheus_client::encoding::{DescriptorEncoder, EncodeLabelSet, EncodeMetric};
use prometheus_client::metrics::counter::Counter;
use prometheus_client::metrics::family::Family;
use prometheus_client::metrics::gauge::{ConstGauge, Gauge};
use prometheus_client::metrics::histogram::{Histogram, exponential_buckets};
use prometheus_client::registry::Registry;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use x509_parser::pem::parse_x509_pem;

/// The files that grow with what is in a cluster, below its data folder.
const FILES: [&str; 5] = [
    "apiserver/snapshot.json",
    "apiserver/wal.log",
    "etcd/snapshot.bin",
    "etcd/wal.log",
    "raft/state.bin",
];

/// The certificates that `cluster init` makes, without their end.
const CERTIFICATES: [&str; 8] = [
    "admin",
    "apiserver",
    "ca",
    "controller-manager",
    "etcd",
    "kubelet",
    "peer",
    "scheduler",
];

/// The bounds of etcd: from 1 ms to 8 s.
fn seconds() -> Histogram {
    Histogram::new(exponential_buckets(0.001, 2.0, 14))
}

/// What the writer of a log notes.
#[derive(Debug, Clone)]
pub struct Log {
    /// Until the system has the records.
    pub write: Histogram,
    /// Until they are on the disk after that.
    pub sync: Histogram,
    /// Since the start.
    pub bytes: Gauge,
    /// How often something that has changed could not be written.
    pub failures: Counter,
}

impl Default for Log {
    fn default() -> Self {
        Self {
            write: seconds(),
            sync: seconds(),
            bytes: Gauge::default(),
            failures: Counter::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, EncodeLabelSet)]
struct Store {
    store: &'static str,
}

/// The logs of the two stores.
#[derive(Debug, Clone)]
pub struct Logs {
    pub etcd: Log,
    pub apiserver: Log,
    failures: Family<Store, Counter>,
}

impl Default for Logs {
    fn default() -> Self {
        let failures = Family::<Store, Counter>::default();
        let log = |store| Log {
            failures: failures.get_or_create_owned(&Store { store }),
            ..Log::default()
        };
        Self {
            etcd: log("etcd"),
            apiserver: log("apiserver"),
            failures,
        }
    }
}

impl Logs {
    pub fn register(&self, registry: &mut Registry) {
        registry.register(
            "etcd_disk_wal_write_duration_seconds",
            "The latency distributions of write called by WAL",
            self.etcd.write.clone(),
        );
        registry.register(
            "etcd_disk_wal_fsync_duration_seconds",
            "The latency distributions of fsync called by WAL",
            self.etcd.sync.clone(),
        );
        registry.register(
            "etcd_disk_wal_write_bytes_total",
            "Total number of bytes written in WAL",
            self.etcd.bytes.clone(),
        );
        registry.register(
            "cave_apiserver_log_fsync_duration_seconds",
            "Time until a change in the store of the apiserver is on the disk",
            self.apiserver.sync.clone(),
        );
        registry.register(
            "cave_store_write_failures",
            "How often something that has changed could not be written to the log of its store",
            self.failures.clone(),
        );
    }
}

/// A data folder. It is looked at when somebody asks.
#[derive(Debug)]
pub struct Folder(pub PathBuf);

impl Collector for Folder {
    fn encode(&self, mut encoder: DescriptorEncoder) -> fmt::Result {
        #[cfg(unix)]
        if let Ok(disk) = nix::sys::statvfs::statvfs(&self.0) {
            let bytes = |blocks| ConstGauge::new(blocks as f64 * disk.fragment_size() as f64);
            write(
                &mut encoder,
                "cave_data_folder_free_bytes",
                "Room on the disk of the data folder that the server can use.",
                &bytes(disk.blocks_available()),
            )?;
            write(
                &mut encoder,
                "cave_data_folder_size_bytes",
                "Size of the disk of the data folder.",
                &bytes(disk.blocks()),
            )?;
        }
        let there = |file| Some((file, fs::metadata(self.0.join(file)).ok()?));
        let files: Vec<_> = FILES.into_iter().filter_map(there).collect();
        let sizes = files.iter().map(|(file, data)| (*file, data.len() as f64));
        family(
            &mut encoder,
            "cave_store_file_size_bytes",
            "Size of a file in the data folder.",
            "file",
            sizes,
        )?;
        let written = files.iter().filter_map(|(file, data)| {
            let since = data.modified().ok()?.duration_since(SystemTime::UNIX_EPOCH);
            Some((*file, since.ok()?.as_secs_f64()))
        });
        family(
            &mut encoder,
            "cave_store_file_modified_timestamp_seconds",
            "When a file in the data folder was written last, since unix epoch in seconds.",
            "file",
            written,
        )?;
        let ends = CERTIFICATES.into_iter().filter_map(|name| {
            let file = self.0.join("pki").join(name).with_extension("crt");
            Some((name, end_of(&file).ok()? as f64))
        });
        family(
            &mut encoder,
            "cave_certificate_expiration_timestamp_seconds",
            "When a certificate of the cluster ends, since unix epoch in seconds.",
            "certificate",
            ends,
        )
    }
}

/// Writes a gauge with one label. One without a series is left out.
fn family(
    encoder: &mut DescriptorEncoder,
    name: &str,
    help: &str,
    label: &'static str,
    series: impl Iterator<Item = (&'static str, f64)>,
) -> fmt::Result {
    let mut series = series.peekable();
    if series.peek().is_none() {
        return Ok(());
    }
    let kind = ConstGauge::new(0.0f64).metric_type();
    let mut family = encoder.encode_descriptor(name, help, None, kind)?;
    for (value, number) in series {
        ConstGauge::new(number).encode(family.encode_family(&[(label, value)])?)?;
    }
    Ok(())
}

fn end_of(certificate: &Path) -> anyhow::Result<i64> {
    let pem = fs::read(certificate)?;
    let (_, pem) = parse_x509_pem(&pem).context("no certificate")?;
    let read = pem.parse_x509().context("no certificate")?;
    Ok(read.validity().not_after.timestamp())
}
