# cave-quorum

What a node of a cluster with several control-plane nodes decides: for whom it
votes, whether it leads, what is in its log, and up to which entry a change
counts as kept. The rules are those of Raft (Ongaro and Ousterhout, 2014).

A message or the end of a wait goes in. What comes out is a step: what has to be
on the disk first, the answer that goes when it is there, and what the node is
afterwards. There is no clock in this crate, no file, no socket, no lock, no
random number and no library but the standard one, so that every decision can be
read and tried by itself. The file, the clock and the network are in
`cave-runtime`, `src/raft_core.rs` and `src/raft_driver.rs`.

`tests/rules.rs` has each rule by itself.
