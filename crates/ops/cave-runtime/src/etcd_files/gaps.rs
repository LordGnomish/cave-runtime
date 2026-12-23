// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What the log of a program from before there were marks lacks, and the
//! snapshot has.
//!
//! Such a program lost changes on the way to its log when more than 4096 were
//! waiting, or when the disk was full. Its snapshot was made from the store and
//! has them. It says its revision, but that program began to count anew at every
//! start, so the number means something within one run only: the one whose
//! records have the keys, values and revisions of the snapshot. Within it the
//! snapshot is right about everything up to its revision. What comes later in
//! the log is newer. What comes from a run before it is a matter of the log,
//! because that program could lose the changes of a run at its next start.

use super::{DELETE, MARK, PUT, Record};
use cave_etcd::models::KeyValue;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;

/// The keys of a snapshot.
pub(super) type Saved = BTreeMap<Vec<u8>, KeyValue>;

/// The keys that a snapshot made at `revision` knows more about than the log,
/// with their values; `None` for one that is deleted.
pub(super) fn known_to_the_snapshot<'a>(
    saved: &'a Saved,
    revision: u64,
    records: &[Record<'a>],
) -> Vec<(&'a [u8], Option<&'a [u8]>)> {
    let has_marks = records.iter().any(|record| record.op == MARK);
    let changes: Vec<&Record> = records.iter().filter(|r| r.op != MARK).collect();
    let values: HashSet<_> = changes
        .iter()
        .filter(|change| change.op == PUT)
        .map(|change| (change.key, change.value))
        .collect();
    let no_record_has = |kv: &KeyValue| !values.contains(&(&kv.key[..], &kv.value[..]));
    let last: HashMap<&[u8], usize> = changes.iter().map(|r| r.key).zip(0..).collect();

    let runs = runs(&changes);
    let its_run = run_of(saved, revision, &changes, &runs);
    let last_run = runs.last().map_or(0, |run| run.start);
    let gap = its_run.as_ref().map(|run| {
        let up_to_it = changes[run.clone()].iter().map(|change| change.revision);
        last_gap(up_to_it.filter(|at| *at <= revision), revision)
    });

    let mut known = Vec::new();
    for (&key, &at) in &last {
        let (change, kv) = (changes[at], saved.get(key));
        let snapshot_is_newer = match &its_run {
            Some(run) if at >= run.end => false,
            Some(run) if at >= run.start => match kv {
                // The same change, if the revision is the same.
                Some(kv) => kv.mod_revision >= change.revision,
                None => change.op == PUT && gap > Some(change.revision),
            },
            Some(run) => kv.is_some_and(|kv| {
                kv.mod_revision >= changes[run.start].revision || no_record_has(kv)
            }),
            // A backup, or one from before a program that writes marks has gone
            // through all of the log.
            None if has_marks => false,
            None if at >= last_run && change.revision > revision => false,
            None => kv.is_some_and(no_record_has),
        };
        let in_log = (change.op == PUT).then_some(change.value);
        let in_snapshot = kv.map(|kv| &kv.value[..]);
        if snapshot_is_newer && in_log != in_snapshot {
            known.push((key, in_snapshot));
        }
    }
    let never_logged = saved.values().filter(|kv| !last.contains_key(&kv.key[..]));
    known.extend(never_logged.map(|kv| (&kv.key[..], Some(&kv.value[..]))));
    known.sort();
    known
}

/// The runs of the program. The revisions of one go up; several keys can go at
/// one revision.
fn runs(changes: &[&Record]) -> Vec<Range<usize>> {
    let begins = |at: &usize| {
        let [before, this] = [changes[at - 1], changes[*at]];
        let together = before.op == DELETE && this.op == DELETE;
        this.revision < before.revision || this.revision == before.revision && !together
    };
    let mut starts: Vec<usize> = (1..changes.len()).filter(begins).collect();
    starts.insert(0, 0);
    let ends = starts[1..].iter().copied().chain([changes.len()]);
    starts.iter().zip(ends).map(|(s, e)| *s..e).collect()
}

/// The run that the snapshot is from: the one that agrees with most of it, if
/// one does.
fn run_of(
    saved: &Saved,
    revision: u64,
    changes: &[&Record],
    runs: &[Range<usize>],
) -> Option<Range<usize>> {
    let (mut best, mut most) = (None, 0);
    for run in runs {
        let up_to_it = changes[run.clone()]
            .iter()
            .filter(|c| c.revision <= revision);
        let last: HashMap<&[u8], &&Record> = up_to_it.map(|change| (change.key, change)).collect();
        let agrees = |(key, change): (&&[u8], &&&Record)| {
            let Some(kv) = saved.get(*key) else { return 0 };
            match kv.mod_revision.cmp(&change.revision) {
                std::cmp::Ordering::Equal if change.op == PUT && kv.value == change.value => 1,
                // It has changed later, and the log does not have that.
                std::cmp::Ordering::Greater => 0,
                _ => -1,
            }
        };
        let agree: i64 = last.iter().map(agrees).sum();
        if agree > most {
            (best, most) = (Some(run.clone()), agree);
        }
    }
    best
}

/// The highest number up to `end` that is not among `numbers`, which go up.
fn last_gap(numbers: impl DoubleEndedIterator<Item = u64>, end: u64) -> u64 {
    numbers.rev().fold(end, |gap, number| match number == gap {
        true => gap - 1,
        false => gap,
    })
}
