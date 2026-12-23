// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The program, started and asked the way a person does it.

use serde_json::Value;
use std::io::{BufRead, BufReader, Read};
use std::net::{Ipv4Addr, SocketAddr};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{JoinHandle, spawn};
use std::time::Duration;

/// Longer than any start takes, also on a computer that is busy.
const PATIENCE: Duration = Duration::from_secs(120);

/// The program with `home` as the home folder. Nothing in the environment of
/// the tests says anything about the server.
pub fn program(home: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_cave-runtime"));
    command
        .args(["--port", "0"])
        .env("HOME", home)
        .env("CAVE_JWT_SECRET", "x".repeat(32));
    for name in ["CAVE_BIND", "CAVE_DATA_DIR", "CAVE_DEV_MODE", "RUST_LOG"] {
        command.env_remove(name);
    }
    command
}

/// A server that listens. It ends with this value.
pub struct Server {
    child: Child,
    readers: Vec<JoinHandle<()>>,
    output: Arc<Mutex<String>>,
    /// The address in its log.
    pub address: SocketAddr,
}

impl Server {
    /// Runs `command` until the server listens.
    pub fn start(command: Command) -> Self {
        match Self::run(command) {
            Ok(server) => server,
            Err((code, output)) => panic!("it ended with {code:?}:\n{output}"),
        }
    }

    fn run(mut command: Command) -> Result<Self, (Option<i32>, String)> {
        let mut child = command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let output = Arc::new(Mutex::new(String::new()));
        let (listens, heard) = mpsc::channel();
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        let readers = vec![
            follow(stdout, output.clone(), Some(listens)),
            follow(stderr, output.clone(), None),
        ];
        let mut server = Self {
            child,
            readers,
            output,
            address: (Ipv4Addr::UNSPECIFIED, 0).into(),
        };
        match heard.recv_timeout(PATIENCE) {
            Ok(address) => {
                let address = address.expect("the log says on which address it listens");
                server.address = address.parse().unwrap();
                Ok(server)
            }
            // It has closed its output, so it has ended.
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                let code = server.child.wait().unwrap().code();
                Err((code, server.stop()))
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                panic!("it neither listens nor ends:\n{}", server.stop())
            }
        }
    }

    /// Ends the server and returns all it wrote.
    pub fn stop(mut self) -> String {
        self.end();
        std::mem::take(&mut *self.output.lock().unwrap())
    }

    fn end(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        for reader in self.readers.drain(..) {
            let _ = reader.join();
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.end();
    }
}

/// Collects what the program writes, and tells `listens` what the line that
/// says it listens has for an address.
fn follow(
    from: impl Read + Send + 'static,
    into: Arc<Mutex<String>>,
    listens: Option<mpsc::Sender<Option<String>>>,
) -> JoinHandle<()> {
    spawn(move || {
        for line in BufReader::new(from).lines().map_while(Result::ok) {
            *into.lock().unwrap() += &format!("{line}\n");
            let entry: Value = serde_json::from_str(&line).unwrap_or_default();
            let fields = &entry["fields"];
            if let Some(listens) = &listens {
                if fields["message"] == "CAVE Runtime listening" {
                    let _ = listens.send(fields["address"].as_str().map(str::to_owned));
                }
            }
        }
    })
}
