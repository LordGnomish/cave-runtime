// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What the system knows about the process, with the names that every program
//! with a client library of Prometheus has for it
//! (`prometheus/process_collector.go` in client_golang v1.25.0, Apache-2.0),
//! but for the bytes of the network, which it has for the whole namespace.
//! It is from `/proc`; a system without it has only the version and the tasks.

use prometheus_client::collector::Collector;
use prometheus_client::encoding::{DescriptorEncoder, EncodeMetric};
use prometheus_client::metrics::counter::ConstCounter;
use prometheus_client::metrics::gauge::ConstGauge;
use prometheus_client::metrics::info::Info;
use prometheus_client::registry::Registry;
use std::fmt;
use tokio::runtime::Handle;

pub fn register(registry: &mut Registry) {
    registry.register(
        "cave_runtime_build",
        "The version of the program",
        Info::new([("version", env!("CARGO_PKG_VERSION"))]),
    );
    if let Ok(runtime) = Handle::try_current() {
        registry.register_collector(Box::new(Tasks(runtime)));
    }
    #[cfg(target_os = "linux")]
    if let Some(process) = linux::Process::this() {
        registry.register_collector(Box::new(process));
    }
}

/// Writes one number that is read when somebody asks for it.
pub(super) fn write(
    encoder: &mut DescriptorEncoder,
    name: &str,
    help: &str,
    metric: &impl EncodeMetric,
) -> fmt::Result {
    metric.encode(encoder.encode_descriptor(name, help, None, metric.metric_type())?)
}

#[derive(Debug)]
struct Tasks(Handle);

impl Collector for Tasks {
    fn encode(&self, mut encoder: DescriptorEncoder) -> fmt::Result {
        let alive = ConstGauge::new(self.0.metrics().num_alive_tasks() as i64);
        let help = "Tasks of the program that have not ended.";
        write(&mut encoder, "cave_runtime_tasks", help, &alive)
    }
}

#[cfg(target_os = "linux")]
pub(super) mod linux {
    use super::*;
    use nix::unistd::{SysconfVar, sysconf};
    use std::fs;

    /// What stays as it is while the process runs.
    #[derive(Debug)]
    pub struct Process {
        ticks_in_a_second: f64,
        page: u64,
        /// In seconds since 1970.
        computer_started: f64,
    }

    impl Process {
        pub fn this() -> Option<Self> {
            let of_the_system = |name| sysconf(name).ok().flatten().filter(|value| *value > 0);
            let stat = fs::read_to_string("/proc/stat").ok()?;
            let started = stat.lines().find_map(|line| line.strip_prefix("btime "))?;
            Some(Self {
                ticks_in_a_second: of_the_system(SysconfVar::CLK_TCK)? as f64,
                page: of_the_system(SysconfVar::PAGE_SIZE)? as u64,
                computer_started: started.trim().parse().ok()?,
            })
        }
    }

    /// The numbers in `/proc/self/stat` that are needed here (proc_pid_stat(5)).
    #[derive(Debug, PartialEq)]
    pub struct Stat {
        /// Of the processor, in ticks.
        pub used: u64,
        /// In ticks since the computer has started.
        pub started: u64,
        pub virtual_bytes: u64,
        pub resident_pages: u64,
    }

    impl Stat {
        pub fn read(text: &str) -> Option<Self> {
            // The name of the program is in brackets and can have any in it.
            let (_, rest) = text.rsplit_once(')')?;
            let fields: Vec<_> = rest.split_ascii_whitespace().collect();
            // The first one behind the name has the number 3.
            let field = |number: usize| fields.get(number - 3)?.parse::<u64>().ok();
            Some(Self {
                used: field(14)? + field(15)?,
                started: field(22)?,
                virtual_bytes: field(23)?,
                resident_pages: field(24)?,
            })
        }
    }

    /// The limit that counts now, in a line of `/proc/self/limits`. One that is
    /// not there is the highest number, as in the original.
    pub fn limit(limits: &str, name: &str) -> Option<f64> {
        let line = limits.lines().find_map(|line| line.strip_prefix(name))?;
        match line.split_ascii_whitespace().next()? {
            "unlimited" => Some(u64::MAX as f64),
            number => number.parse().ok(),
        }
    }

    impl Collector for Process {
        fn encode(&self, mut encoder: DescriptorEncoder) -> fmt::Result {
            let to = &mut encoder;
            let stat = fs::read_to_string("/proc/self/stat").ok();
            if let Some(stat) = stat.as_deref().and_then(Stat::read) {
                let seconds = |ticks| ticks as f64 / self.ticks_in_a_second;
                write(
                    to,
                    "process_cpu_seconds",
                    "Total user and system CPU time spent in seconds.",
                    &ConstCounter::new(seconds(stat.used)),
                )?;
                write(
                    to,
                    "process_start_time_seconds",
                    "Start time of the process since unix epoch in seconds.",
                    &ConstGauge::new(self.computer_started + seconds(stat.started)),
                )?;
                write(
                    to,
                    "process_virtual_memory_bytes",
                    "Virtual memory size in bytes.",
                    &ConstGauge::new(stat.virtual_bytes as f64),
                )?;
                write(
                    to,
                    "process_resident_memory_bytes",
                    "Resident memory size in bytes.",
                    &ConstGauge::new((stat.resident_pages * self.page) as f64),
                )?;
            }
            if let Ok(open) = fs::read_dir("/proc/self/fd") {
                write(
                    to,
                    "process_open_fds",
                    "Number of open file descriptors.",
                    &ConstGauge::new(open.count() as i64),
                )?;
            }
            let limits = fs::read_to_string("/proc/self/limits").unwrap_or_default();
            if let Some(most) = limit(&limits, "Max open files") {
                write(
                    to,
                    "process_max_fds",
                    "Maximum number of open file descriptors.",
                    &ConstGauge::new(most),
                )?;
            }
            if let Some(most) = limit(&limits, "Max address space") {
                write(
                    to,
                    "process_virtual_memory_max_bytes",
                    "Maximum amount of virtual memory available in bytes.",
                    &ConstGauge::new(most),
                )?;
            }
            Ok(())
        }
    }
}
