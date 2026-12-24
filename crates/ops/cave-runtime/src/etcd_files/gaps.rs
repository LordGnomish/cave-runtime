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
//!
//! At a start it also repeated every record with a higher number than its
//! snapshot, those of earlier runs too, and gave them new numbers. So a value in
//! its snapshot can be older than its number says. If the log has the same value
//! with a higher number than the last record of the key, that can have happened,
//! and the log decides. It does so too if it has the very change that is in the
//! snapshot, or if nothing says that the snapshot was made behind that record.
//! A log that has every value of the snapshot decides alone.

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
    // Only an older program lost changes. Behind its last record is what a start
    // has taken from the snapshot, if it was cut off before it was done, or what
    // is newer than the snapshot.
    let last_older = records.iter().rposition(|record| record.older);
    let (records, since) = records.split_at(last_older.map_or(records.len(), |at| at + 1));
    let changes: Vec<&Record> = records.iter().filter(|r| r.op != MARK).collect();
    // Where the log has a value for the first time.
    let mut values: HashMap<(&[u8], &[u8]), usize> = HashMap::new();
    for (at, change) in changes.iter().enumerate().filter(|(_, c)| c.op == PUT) {
        values.entry((change.key, change.value)).or_insert(at);
    }
    let logged = |kv: &KeyValue| values.get(&(&kv.key[..], &kv.value[..])).copied();
    // If the log has every value of the snapshot, nothing says that it lacks a
    // change, and it is right about all of them.
    if saved.values().all(|kv| logged(kv).is_some()) {
        return Vec::new();
    }
    // The snapshot was made behind this one, because it has its value. So a value
    // that no record has is newer than all of its key up to here.
    let made_behind = saved.values().filter_map(logged).max();
    let only_there = |kv: &KeyValue, last| logged(kv).is_none() && Some(last) < made_behind;
    let last: HashMap<&[u8], usize> = changes.iter().map(|r| r.key).zip(0..).collect();

    let runs = runs(&changes);
    // Without a sign it is the last one: it began with the keys of the snapshot
    // if that is from an earlier one, so all that it has written is newer then.
    let is_before = |kv: &KeyValue, at| logged(kv).is_some_and(|first| first < at);
    let its_run = run_of(saved, revision, &changes, &runs, has_marks, is_before);
    let revisions = its_run.as_ref().map(|run| in_order(&changes[run.clone()]));
    let first = revisions.as_ref().and_then(|run| run.first());
    let first = first.map(|change| change.revision);
    let gap = revisions.as_ref().map(|run| {
        let up_to_it = run.iter().map(|change| change.revision);
        last_gap(up_to_it.filter(|at| *at <= revision), revision)
    });

    // The highest number that the log has for a state of a key.
    let mut highest: HashMap<(&[u8], Option<&[u8]>), u64> = HashMap::new();
    let mut numbers = HashSet::new();
    for change in &changes {
        let known = highest.entry((change.key, state(change))).or_default();
        *known = change.revision.max(*known);
        numbers.insert((change.key, state(change), change.revision));
    }
    // Whether the log knows what the snapshot says about a key, and has the last
    // record of the key behind that.
    let is_known = |key, kv: Option<&'a KeyValue>, last: usize| {
        let state = kv.map(|kv| &kv.value[..]);
        let Some(highest) = highest.get(&(key, state)) else {
            return false;
        };
        let is_there = kv.is_some_and(|kv| numbers.contains(&(key, state, kv.mod_revision)));
        // It came back at a start if its number is the higher one.
        is_there || *highest > changes[last].revision || Some(last) >= made_behind
    };

    let mut known = Vec::new();
    for (&key, &at) in &last {
        let (change, kv) = (changes[at], saved.get(key));
        let snapshot_is_newer = match &its_run {
            Some(run) if at >= run.end => false,
            Some(run) if at >= run.start => match kv {
                // The same change, if the revision is the same.
                Some(kv) if change.revision <= revision => {
                    kv.mod_revision >= change.revision || only_there(kv, at)
                }
                Some(kv) => kv.mod_revision >= change.revision,
                None => gap > Some(change.revision) && change.op == PUT && Some(at) < made_behind,
            },
            Some(_) => kv.is_some_and(|kv| Some(kv.mod_revision) >= first || only_there(kv, at)),
            None => false,
        };
        let in_log = state(change);
        let in_snapshot = kv.map(|kv| &kv.value[..]);
        if snapshot_is_newer && in_log != in_snapshot && !is_known(key, kv, at) {
            known.push((key, in_snapshot));
        }
    }
    let never_logged = saved.values().filter(|kv| !last.contains_key(&kv.key[..]));
    known.extend(never_logged.map(|kv| (&kv.key[..], Some(&kv.value[..]))));
    let since: HashSet<&[u8]> = since.iter().map(|record| record.key).collect();
    known.retain(|(key, _)| !since.contains(key));
    known.sort();
    known
}

/// What a key is after a change; `None` if it is deleted.
fn state<'a>(change: &Record<'a>) -> Option<&'a [u8]> {
    (change.op == PUT).then_some(change.value)
}

/// The changes of a run by their revisions.
fn in_order<'a, 'b>(run: &[&'b Record<'a>]) -> Vec<&'b Record<'a>> {
    let mut run = run.to_vec();
    run.sort_by_key(|change| change.revision);
    run
}

/// How far the changes of clients who write at once can be from their order.
const AT_ONCE: usize = 64;

/// The same for the numbers of the last changes in a run.
const LATE: u64 = 16;

/// The runs of the program. The revisions of one go up, but changes that were
/// made at once can stand the other way round. So a new one begins where a
/// revision comes again, or where they go down and stay there.
fn runs(changes: &[&Record]) -> Vec<Range<usize>> {
    let mut starts = vec![0];
    let mut seen = HashSet::new();
    let (mut lowest, mut highest) = (u64::MAX, 0);
    for (at, change) in changes.iter().enumerate() {
        let before = at.checked_sub(1).map(|before| changes[before]);
        // One request can delete several keys, and one to a newer program can
        // do several things.
        let of_one_request = before.is_some_and(|before| {
            let both = |is: fn(&Record) -> bool| is(before) && is(change);
            before.revision == change.revision
                && (both(|change| change.op == DELETE) || both(|change| !change.older))
        });
        let comes_again = |revision| seen.contains(&revision);
        let goes_down = || {
            // What comes again there is of the next run.
            let next = changes[at..].iter().take(AT_ONCE);
            let next: Vec<u64> = next.map(|change| change.revision).collect();
            let ends = next.iter().position(|revision| comes_again(*revision));
            let continues = ends.is_some_and(|end| next[end] > change.revision);
            let next = &next[..ends.unwrap_or(next.len())];
            // The last one of a run has nothing behind it that is higher. It is
            // in between what there was. If there are two, it is safer to take
            // them for a run, and also if its key has a newer change: then the
            // log decides.
            let is_late = change.revision > lowest && change.revision + LATE > highest;
            let begun = starts[starts.len() - 1];
            let is_newer = |c: &&Record| c.key == change.key && c.revision > change.revision;
            let overtaken = changes[begun..at].iter().any(is_newer);
            let is_last = next.len() == 1 && !continues && is_late && !overtaken;
            !next.iter().any(|revision| *revision > highest) && !is_last
        };
        let begins = before.is_some_and(|before| before.older != change.older)
            || comes_again(change.revision) && !of_one_request
            || change.revision < highest && goes_down();
        if begins {
            starts.push(at);
            seen.clear();
            (lowest, highest) = (u64::MAX, 0);
        }
        seen.insert(change.revision);
        lowest = lowest.min(change.revision);
        highest = highest.max(change.revision);
    }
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
    is_logged_before: impl Fn(&KeyValue, usize) -> bool,
) -> Option<Range<usize>> {
    let agreement = |run: &Range<usize>| -> i64 {
        let changes = in_order(&changes[run.clone()]);
        let start = changes.first().map_or(0, |change| change.revision);
        let end = changes.last().map_or(0, |change| change.revision);
        // What the snapshot says about a revision, and the run does, too.
        let of_a_key = saved.values().map(|kv| {
            let at = changes.partition_point(|change| change.revision < kv.mod_revision);
            match changes.get(at) {
                // The run found it when it began.
                _ if kv.mod_revision < start && is_logged_before(kv, run.start) => 1,
                Some(change) if change.revision > kv.mod_revision => 0,
                Some(change)
                    if (change.key, state(change)) == (&kv.key[..], Some(&kv.value[..])) =>
                {
                    1
                }
                // A run that has written nothing gave new numbers to it.
                Some(_) if is_logged_before(kv, run.end) => 0,
                Some(_) => -1,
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
