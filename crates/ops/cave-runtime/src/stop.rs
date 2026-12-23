// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! How the server is asked to end, and how it ends.

use nix::sys::signal::{self, SigHandler, Signal};
use std::io;
use tokio::signal::unix::{self, SignalKind};

/// Hears Ctrl-C, and what `kill`, launchd and a container runtime send.
pub struct Requests {
    interrupt: unix::Signal,
    terminate: unix::Signal,
}

impl Requests {
    /// From now on none of the two ends the process by itself.
    pub fn listen() -> io::Result<Self> {
        Ok(Self {
            interrupt: unix::signal(SignalKind::interrupt())?,
            terminate: unix::signal(SignalKind::terminate())?,
        })
    }

    /// Waits for the next one.
    pub async fn next(&mut self) -> Signal {
        tokio::select! {
            _ = self.interrupt.recv() => Signal::SIGINT,
            _ = self.terminate.recv() => Signal::SIGTERM,
        }
    }
}

/// Ends the process by `signal`, the way it ends when nobody hears that. So
/// whoever waits for the process sees what has ended it.
pub fn end_by(signal: Signal) -> ! {
    // SAFETY: the default action is nothing that this program would run, so
    // there is nothing that a signal could interrupt at a bad moment.
    let _ = unsafe { signal::signal(signal, SigHandler::SigDfl) };
    let _ = signal::raise(signal);
    // The first process of a container goes on after that.
    std::process::exit(128 + signal as i32)
}
