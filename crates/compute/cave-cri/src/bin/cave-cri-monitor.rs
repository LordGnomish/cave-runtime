// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The monitor of a container as a program of its own, for the tests of
//! this crate. `cave-runtime` is its own monitor and does not need it.

fn main() {
    cave_cri::monitor::run_if_requested();
    eprintln!("usage: cave-cri-monitor container-monitor <folder of a container>");
    std::process::exit(2);
}
