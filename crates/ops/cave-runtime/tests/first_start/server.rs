// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The program, started and asked the way a person does it.

use serde_json::Value;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{JoinHandle, spawn};
use std::time::Duration;

/// Longer than any start takes, also on a computer that is busy.
const PATIENCE: Duration = Duration::from_secs(120);

/// A path that answers with 200 to every token the server accepts whose role
/// reads.
pub const NEEDS_A_TOKEN: &str = "/api/v1/namespaces";

/// The program with `home` as the home folder, on a port the system picks.
/// Nothing in the environment of the tests says anything about the server.
pub fn program(home: &Path) -> Command {
    program_on(0, home)
}

/// The same on `port`.
pub fn program_on(port: u16, home: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_cave-runtime"));
    command
        .args(["--port", &port.to_string()])
        .env("HOME", home);
    for name in [
        "CAVE_BIND",
        "CAVE_DATA_DIR",
        "CAVE_DEV_MODE",
        "CAVE_JWT_SECRET",
        "RUST_LOG",
    ] {
        command.env_remove(name);
    }
    command
}

/// `command` under a umask that takes no permission away.
pub fn permissive(command: &Command) -> Command {
    let mut shell = Command::new("sh");
    shell
        .args(["-c", r#"umask 000; exec "$0" "$@""#])
        .arg(command.get_program())
        .args(command.get_args());
    for (name, value) in command.get_envs() {
        match value {
            Some(value) => shell.env(name, value),
            None => shell.env_remove(name),
        };
    }
    shell
}

/// A server that listens. It ends with this value.
pub struct Server {
    child: Child,
    readers: Vec<JoinHandle<()>>,
    /// What it has written until now.
    pub output: Arc<Mutex<String>>,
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

    /// Runs `command`, which has to end by itself with an error, and returns
    /// all it wrote.
    pub fn refused(command: Command) -> String {
        match Self::run(command) {
            Ok(server) => panic!("it listens on {}", server.address),
            Err((code, output)) => {
                assert_eq!(code, Some(1), "{output}");
                output
            }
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

    /// The file with the token for this server below the data folder `folder`.
    pub fn token_file(&self, folder: &Path) -> PathBuf {
        let port = self.address.port();
        folder.join(format!("local-admin-127.0.0.1-{port}.token"))
    }

    fn signal(&self, signal: &str) {
        let id = self.child.id().to_string();
        let sent = Command::new("kill").args(["-s", signal, &id]).status();
        assert!(sent.unwrap().success());
    }

    /// Stops the server, with all its threads, while `work` is done.
    #[cfg(target_os = "linux")]
    pub fn pause_for<T>(&self, work: impl FnOnce() -> T) -> T {
        self.signal("STOP");
        let threads = format!("/proc/{}/task", self.child.id());
        let runs = |thread: std::io::Result<std::fs::DirEntry>| {
            let state = std::fs::read_to_string(thread.unwrap().path().join("stat"));
            // It is behind the name, which is in brackets.
            state.is_ok_and(|state| !state.rsplit(") ").next().unwrap().starts_with('T'))
        };
        while std::fs::read_dir(&threads).unwrap().any(runs) {
            std::thread::sleep(Duration::from_millis(1));
        }
        let done = work();
        self.signal("CONT");
        done
    }

    /// Sends `signal` ("TERM") to the server, which has to end by it, and
    /// returns all it wrote.
    pub fn end_by(mut self, signal: &str, number: i32) -> String {
        self.signal(signal);
        let ended = self.child.wait().unwrap();
        let output = self.stop();
        assert_eq!(ended.signal(), Some(number), "{ended}:\n{output}");
        output
    }

    /// Ends the server at once, without a chance for it to do anything, and
    /// returns all it wrote.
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

    /// The status and the body of the answer to `GET path`, with `token` if
    /// there is one.
    pub fn get(&self, path: &str, token: Option<&str>) -> (u16, String) {
        let token = token.map(|token| format!("Authorization: Bearer {token}\r\n"));
        let (status, answer) = self.ask("GET", path, &token.unwrap_or_default(), "");
        let (_, body) = answer.split_once("\r\n\r\n").unwrap();
        (status, body.to_owned())
    }

    /// The status and the whole answer to a request. `headers` are lines with
    /// their ends, and `path` goes out as it stands here.
    pub fn ask(&self, method: &str, path: &str, headers: &str, body: &str) -> (u16, String) {
        let host = format!("Host: localhost:{}\r\n", self.address.port());
        self.ask_as(method, path, &(host + headers), body)
    }

    /// The same, with `Host` in `headers`.
    pub fn ask_as(&self, method: &str, path: &str, headers: &str, body: &str) -> (u16, String) {
        let port = self.address.port();
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        stream.set_read_timeout(Some(PATIENCE)).unwrap();
        let length = body.len();
        write!(
            stream,
            "{method} {path} HTTP/1.1\r\nConnection: close\r\nContent-Length: {length}\r\n\
             {headers}\r\n{body}"
        )
        .unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).unwrap();
        let status = answer.split(' ').nth(1).expect("an answer of HTTP");
        (status.parse().unwrap(), answer)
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
