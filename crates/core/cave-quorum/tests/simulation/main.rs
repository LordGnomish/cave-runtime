// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Clusters of three and five nodes, in the worst of worlds: letters are lost,
//! come late, twice or in another order; nodes stop at any point, also between a
//! write and the answer, and come back with what is on their disk; a disk refuses
//! a write; the network is cut in two. After every step the promises of Raft are
//! looked at, and at the end all nodes have the same log again.
//!
//! What happens is drawn, and it is the same each time for the same run. More of
//! them: `CAVE_QUORUM_RUNS=1000000`.

mod cluster;
mod draw;
mod promises;

use cluster::{Cluster, Count, Otherwise};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

const RUNS: u64 = 20_000;
const STEPS: usize = 1_000;

/// A run in which something is not as it was promised.
struct Broken {
    run: u64,
    step: usize,
    promise: String,
}

impl Broken {
    /// What has happened before that, the last things at least.
    fn story(&self, otherwise: Otherwise) -> String {
        let mut cluster = Cluster::new(self.run, otherwise);
        cluster.story = Some(Vec::new());
        let _ = whole_run(self.run, &mut cluster);
        let story = cluster.story.unwrap_or_default();
        let last = story.len().saturating_sub(60);
        let (run, step, promise) = (self.run, self.step, &self.promise);
        format!(
            "run {run}, step {step}: {promise}\n{}",
            story[last..].join("\n")
        )
    }
}

fn whole_run(run: u64, cluster: &mut Cluster) -> Result<(), Broken> {
    let broken = |step| move |promise| Broken { run, step, promise };
    for step in 0..STEPS {
        cluster.step().map_err(broken(step))?;
    }
    cluster.ends_well().map_err(broken(STEPS))
}

/// The first of the runs that breaks a promise, or what has happened in all of
/// them. The processors share them.
fn first_broken(runs: u64, otherwise: Otherwise) -> Result<Count, Broken> {
    let processors = std::thread::available_parallelism().map_or(1, |n| n.get() as u64);
    let first = Arc::new(AtomicU64::new(runs));
    let some_of_them = |begin: u64| {
        let first = first.clone();
        move || {
            let mut sum = Count::default();
            for run in (begin..runs).step_by(processors as usize) {
                if run > first.load(Relaxed) {
                    break;
                }
                let mut cluster = Cluster::new(run, otherwise);
                if let Err(broken) = whole_run(run, &mut cluster) {
                    first.fetch_min(run, Relaxed);
                    return Err(broken);
                }
                sum.add(&cluster.count);
            }
            Ok(sum)
        }
    };
    let threads: Vec<_> = (0..processors)
        .map(|begin| std::thread::spawn(some_of_them(begin)))
        .collect();
    let mut sum = Count::default();
    let mut all_broken = Vec::new();
    for thread in threads {
        match thread.join().expect("no rule panics") {
            Ok(count) => sum.add(&count),
            Err(broken) => all_broken.push(broken),
        }
    }
    match all_broken.into_iter().min_by_key(|broken| broken.run) {
        Some(broken) => Err(broken),
        None => Ok(sum),
    }
}

#[test]
fn no_run_breaks_a_promise() {
    let runs = std::env::var("CAVE_QUORUM_RUNS");
    let runs = runs.map_or(RUNS, |runs| runs.parse().expect("a number"));
    let begun = std::time::Instant::now();
    let count = match first_broken(runs, Otherwise::default()) {
        Ok(count) => count,
        Err(broken) => panic!("{}", broken.story(Otherwise::default())),
    };
    println!("{runs} runs in {:.1?}: {count:?}", begun.elapsed());
    // Something has to happen in them, or they would say nothing.
    let of_each = |what: usize| what as f64 / runs as f64;
    assert!(of_each(count.leaders) > 5.0, "{count:?}");
    assert!(of_each(count.kept) > 10.0, "{count:?}");
    assert!(of_each(count.told) > 10.0, "{count:?}");
    for rare in [count.replaced, count.stops, count.refused, count.cuts] {
        assert!(of_each(rare) > 1.0, "{count:?}");
    }
    assert!(count.by_hand > 0, "{count:?}");
}

/// The runs find out when somebody does one thing otherwise than the rules say, be
/// it the core or the program around it.
#[test]
fn without_one_of_the_rules_a_run_breaks_a_promise() {
    let nothing = Otherwise::default();
    let otherwise = [
        Otherwise {
            late_answers_count: true,
            ..nothing
        },
        Otherwise {
            goes_on_without_the_disk: true,
            ..nothing
        },
        Otherwise {
            begins_like_a_new_one: true,
            ..nothing
        },
        Otherwise {
            forgets_the_last_write: true,
            ..nothing
        },
        Otherwise {
            looks_at_the_index_only: true,
            ..nothing
        },
        Otherwise {
            begins_at_the_first_entry: true,
            ..nothing
        },
        Otherwise {
            waits_for_the_next_change: true,
            ..nothing
        },
    ];
    for otherwise in otherwise {
        match first_broken(RUNS, otherwise) {
            Ok(_) => panic!("{RUNS} runs have not noticed {otherwise:?}"),
            Err(broken) if std::env::var("CAVE_QUORUM_STORIES").is_ok() => {
                println!("{otherwise:?}\n{}\n", broken.story(otherwise));
            }
            Err(Broken { run, step, promise }) => {
                println!("{otherwise:?}\nrun {run}, step {step}: {promise}\n");
            }
        }
    }
}
