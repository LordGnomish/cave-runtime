# Changelog — cave-quorum

All notable changes to this crate are recorded here.
Format follows [Keep a Changelog](https://keepachangelog.com/) loosely;
versions track the workspace cadence rather than per-crate semver until
the runtime hits `v1.0`.

## [Unreleased]

- The rules of Raft were in `raft_core.rs` of cave-runtime. They are a crate of
  their own, so that each decision can be read and tried without a file, a clock
  or a network, and these came with it:
  - An answer counts in the term that it is from, and only from a member.
  - An append that does not fit together, or that would change something that
    counts as kept, changes nothing.
  - An append can have a part of what a node lacks (`Node::appends`), and what
    counts as kept goes up to the last entry that it has shown to be the same.
  - A node that starts goes on behind the entry that it has carried out last
    (`Node::new`).
  - A new leader says that it needs an entry of its own term
    (`Node::needs_an_entry`).
