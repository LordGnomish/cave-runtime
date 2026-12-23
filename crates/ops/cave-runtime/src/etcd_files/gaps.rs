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
    // Without a sign it is the last one: it began with the keys of the snapshot
    // if that is from an earlier one, so all that it has written is newer then.
    let its_run = run_of(saved, revision, &changes, &runs, has_marks);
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
                Some(kv) if change.revision <= revision => {
                    kv.mod_revision >= change.revision || no_record_has(kv)
                }
                Some(kv) => kv.mod_revision >= change.revision,
                None => change.op == PUT && gap > Some(change.revision),
            },
            Some(run) => kv.is_some_and(|kv| {
                kv.mod_revision >= changes[run.start].revision || no_record_has(kv)
            }),
            None => false,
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

/// The run that the snapshot is from: the one that agrees most with it, and the
/// last one of those. If there are marks it has to agree more than it does not:
/// the snapshot can be a backup, or one from before a program that writes marks
/// has gone through all of the log.
fn run_of(
    saved: &Saved,
    revision: u64,
    changes: &[&Record],
    runs: &[Range<usize>],
    has_marks: bool,
) -> Option<Range<usize>> {
    let agreement = |run: &Range<usize>| -> i64 {
        let changes = &changes[run.clone()];
        let end = changes.last().map_or(0, |change| change.revision);
        // What the snapshot says about a revision, and the run does, too.
        let of_a_key = saved.values().map(|kv| {
            let at = changes.partition_point(|change| change.revision < kv.mod_revision);
            match changes.get(at) {
                Some(change) if change.revision > kv.mod_revision => 0,
                Some(change) if (change.op, change.key) != (PUT, &kv.key[..]) => -1,
                Some(change) if change.value != kv.value => -1,
                Some(_) => 1,
                None if kv.mod_revision > end => -1,
                None => 0,
            }
        });
        // What has changed in the run after the state that the snapshot has.
        let up_to_it = changes.iter().filter(|change| change.revision <= revision);
        let last: HashMap<&[u8], u64> = up_to_it.map(|c| (c.key, c.revision)).collect();
        let is_before = |(key, at): (&&[u8], &u64)| {
            let kv = saved.get(*key);
            kv.is_some_and(|kv| kv.mod_revision < *at)
        };
        let before = last.iter().filter(|last| is_before(*last)).count();
        of_a_key.sum::<i64>() - before as i64
    };
    let best = runs.iter().max_by_key(|run| agreement(run))?;
    (!has_marks || agreement(best) > 0).then(|| best.clone())
}

/// The highest number up to `end` that is not among `numbers`, which go up.
fn last_gap(numbers: impl DoubleEndedIterator<Item = u64>, end: u64) -> u64 {
    numbers.rev().fold(end, |gap, number| match number == gap {
        true => gap.saturating_sub(1),
        false => gap,
    })
}
