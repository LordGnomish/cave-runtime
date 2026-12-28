# cave-quorum

What a node of a cluster with several control-plane nodes decides: for whom it
votes, whether it leads, what is in its log, and up to which entry a change
counts as kept. The rules are those of Raft (Ongaro and Ousterhout, 2014).

A message or the end of a wait goes in. What comes out is a step: what has to be
on the disk first, the answer that goes when it is there, and what the node is
afterwards. There is no clock in this crate, no file, no socket, no lock, no
random number and no library but the standard one, so that every decision can be
read and tried by itself, and proved one day
([ADR-RUNTIME-RATTLE-001](../../../docs/adr/ADR-RUNTIME-RATTLE-001.md)). The
comment of each public function says what it promises. The file, the clock and the
network are in `cave-runtime`, `src/raft_core.rs` and `src/raft_driver.rs`.

`tests/rules.rs` has each rule by itself. `tests/simulation` has clusters of
three and five nodes in which everything goes wrong that can: letters are lost,
late, twice or in another order, nodes stop at any point and come back with what
is on their disk, disks refuse a write, the network is cut. After every step the
promises of Raft are looked at. A run is the same each time, by its number:

```bash
cargo test -p cave-quorum --test simulation
CAVE_QUORUM_RUNS=1000000 cargo test --release -p cave-quorum --test simulation
```

The second test there does one thing otherwise than the rules say, one after the
other, and asks that a run finds out. `CAVE_QUORUM_STORIES=1` with
`-- --nocapture` tells what has happened in those runs.

## License

AGPL-3.0-or-later.
