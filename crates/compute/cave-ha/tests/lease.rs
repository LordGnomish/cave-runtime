// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! How long a leader may answer reads without asking the others.

use cave_ha::raft::read_only::LeaderLease;
use std::collections::HashMap;
use std::time::{Duration, Instant};

#[test]
fn a_lease_begins_when_the_majority_was_asked() {
    let mut lease = LeaderLease::new(Duration::from_millis(200));
    let begin = Instant::now();
    lease.ask(begin, HashMap::from([(2, 7), (3, 9)]));
    assert!(!lease.is_valid(), "nobody has answered");
    lease.answered(2, 6, |nodes| !nodes.is_empty());
    assert!(!lease.is_valid(), "an answer to an earlier message");
    lease.answered(2, 7, |nodes| nodes.len() >= 2);
    assert!(!lease.is_valid(), "one of two");
    std::thread::sleep(Duration::from_millis(100));
    lease.answered(3, 10, |nodes| nodes.len() >= 2);
    assert!(lease.is_valid());
    std::thread::sleep(Duration::from_millis(110));
    assert!(!lease.is_valid(), "it counts from the question");
}
