// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! A server that writes down what it is asked, and `cavectl` with an
//! environment of its own.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};
use tempfile::TempDir;

/// What the file of the server has in it here, and what is given instead.
pub const LOCAL: &str = "the-local-one";
pub const GIVEN: &str = "the-given-one";

pub const OK: &str = "200 OK\r\nContent-Type: application/json";

/// The home folder of somebody who runs a server.
pub fn home() -> TempDir {
    let home = TempDir::new().unwrap();
    std::fs::create_dir(home.path().join(".cave")).unwrap();
    std::fs::write(file_in(home.path()), format!("{LOCAL}\n")).unwrap();
    home
}

pub fn file_in(home: &Path) -> std::path::PathBuf {
    home.join(".cave/local-admin.token")
}

/// `cavectl` for the person with the home folder `home`. Nothing in the
/// environment of the tests says anything about a server, a token or a proxy.
pub fn cavectl(home: &Path, server: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_cavectl"));
    for name in ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY"] {
        command.env_remove(name).env_remove(name.to_lowercase());
    }
    for name in ["CAVE_DATA_DIR", "CAVE_TOKEN"] {
        command.env_remove(name);
    }
    command.env("HOME", home).env("CAVE_SERVER", server);
    command
}

/// A request that sends something, and one that only asks.
pub const PUT: &[&str] = &["etcd", "put", "/hello", "world"];
pub const GET: &[&str] = &["status", "health"];

pub fn run(command: &mut Command, args: &[&str]) -> Output {
    command.args(args).output().unwrap()
}

pub struct Asked {
    pub address: SocketAddr,
    heads: Arc<Mutex<Vec<String>>>,
}

impl Asked {
    /// A server on 127.0.0.1 that gives everybody the answer that starts with
    /// `head`: the status and any headers. `{itself}` in it is the server.
    pub fn new(head: &str) -> Self {
        Self::on("127.0.0.1:0", head).unwrap()
    }

    pub fn on(address: &str, head: &str) -> std::io::Result<Self> {
        let listener = TcpListener::bind(address)?;
        let address = listener.local_addr()?;
        let heads = Arc::new(Mutex::new(Vec::new()));
        let asked = heads.clone();
        let head = head.replace("{itself}", &format!("http://{address}"));
        let answer =
            format!("HTTP/1.1 {head}\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}");
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let head = head_of(stream.as_ref().unwrap());
                asked.lock().unwrap().push(head);
                stream.unwrap().write_all(answer.as_bytes()).unwrap();
            }
        });
        Ok(Self { address, heads })
    }

    pub fn url(&self) -> String {
        format!("http://{}", self.address)
    }

    /// The token in each request there was, in the order they came.
    pub fn tokens(&self) -> Vec<Option<String>> {
        let heads = std::mem::take(&mut *self.heads.lock().unwrap());
        heads.iter().map(|head| token_in(head)).collect()
    }
}

fn token_in(head: &str) -> Option<String> {
    head.lines().find_map(|line| {
        let (name, value) = line.split_once(": ")?;
        let token = value.strip_prefix("Bearer ")?;
        name.eq_ignore_ascii_case("authorization")
            .then(|| token.to_owned())
    })
}

/// Reads a request, and returns its lines before the body.
fn head_of(stream: &TcpStream) -> String {
    let mut stream = BufReader::new(stream);
    let mut head = String::new();
    while !head.ends_with("\r\n\r\n") {
        assert_ne!(stream.read_line(&mut head).unwrap(), 0, "{head}");
    }
    let length = head
        .to_lowercase()
        .lines()
        .find_map(|line| line.strip_prefix("content-length: ")?.parse().ok());
    let mut body = vec![0; length.unwrap_or(0)];
    stream.read_exact(&mut body).unwrap();
    head
}
