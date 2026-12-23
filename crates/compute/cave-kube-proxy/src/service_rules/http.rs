// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Short answers over HTTP: one for each connection, with limits for how many
//! there are and how long each takes.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tokio::time::timeout;
use tracing::warn;

/// How many connections there are at a time, for everything that shares the
/// room, and for one client.
pub(super) const ROOM: usize = 64;
const FOR_A_CLIENT: usize = 8;
/// From the first byte of the question to the last of the answer.
const TIME: Duration = Duration::from_secs(5);
const LONGEST_QUESTION: usize = 4096;
/// How long to wait when the system has no more sockets.
const BREATHER: Duration = Duration::from_millis(50);

/// Status, more lines for the head, and the body.
pub(super) type Answer = (u16, String, String);

/// Answers with what `answer` says about a path. Connections for which there
/// is no room end at once.
pub(super) async fn serve<F>(listener: TcpListener, room: Arc<Semaphore>, answer: F)
where
    F: Fn(&str) -> Answer + Clone + Send + 'static,
{
    let mut connections = JoinSet::new();
    let mut of_client: HashMap<IpAddr, usize> = HashMap::new();
    loop {
        let accepted = tokio::select! {
            Some(ended) = connections.join_next() => {
                let client = ended.map(|client| of_client.entry(client));
                if let Ok(Entry::Occupied(mut count)) = client {
                    *count.get_mut() -= 1;
                    if *count.get() == 0 {
                        count.remove();
                    }
                }
                continue;
            }
            accepted = listener.accept() => accepted,
        };
        let (stream, client) = match accepted {
            Ok((stream, client)) => (stream, client.ip().to_canonical()),
            Err(error) => {
                warn!(%error, "cannot accept");
                tokio::time::sleep(BREATHER).await;
                continue;
            }
        };
        if of_client.get(&client).is_some_and(|c| *c >= FOR_A_CLIENT) {
            continue;
        }
        let Ok(place) = Arc::clone(&room).try_acquire_owned() else {
            continue;
        };
        *of_client.entry(client).or_default() += 1;
        let answer = answer.clone();
        connections.spawn(async move {
            // Whether it works is the business of the client.
            let _ = timeout(TIME, talk(stream, answer)).await;
            drop(place);
            client
        });
    }
}

async fn talk(mut stream: TcpStream, answer: impl Fn(&str) -> Answer) -> std::io::Result<()> {
    let mut question = Vec::new();
    let mut buffer = [0; 1024];
    while !question.windows(4).any(|end| end == b"\r\n\r\n") {
        let size = stream.read(&mut buffer).await?;
        if size == 0 || question.len() + size > LONGEST_QUESTION {
            return Ok(());
        }
        question.extend_from_slice(&buffer[..size]);
    }
    let question = String::from_utf8_lossy(&question);
    let mut words = question.split_ascii_whitespace();
    let method = words.next().unwrap_or_default();
    let path = words.next().unwrap_or_default();
    let path = path.split('?').next().unwrap_or_default();
    let (status, head, mut body) = match method {
        "GET" | "HEAD" => answer(path),
        _ => (405, String::new(), String::new()),
    };
    let reason = match status {
        200 => "OK",
        404 => "Not Found",
        405 => "Method Not Allowed",
        _ => "Service Unavailable",
    };
    let length = body.len();
    if method == "HEAD" {
        body.clear();
    }
    let text = format!(
        "HTTP/1.1 {status} {reason}\r\n{head}Content-Length: {length}\r\n\
         Connection: close\r\n\r\n{body}"
    );
    stream.write_all(text.as_bytes()).await?;
    stream.shutdown().await
}

/// The answers of a program that says whether it is alive and ready.
pub(super) fn state(path: &str, is_ready: bool, why_not: &str) -> Answer {
    let (status, body) = match path {
        "/health" => (200, "OK"),
        "/ready" if is_ready => (200, "OK"),
        "/ready" => (503, why_not),
        _ => (404, ""),
    };
    let head = "Content-Type: text/plain\r\n".to_string();
    (status, head, body.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn ask(address: std::net::SocketAddr, question: &str) -> String {
        let mut stream = TcpStream::connect(address).await.unwrap();
        stream.write_all(question.as_bytes()).await.unwrap();
        let mut answer = String::new();
        let _ = stream.read_to_string(&mut answer).await;
        answer
    }

    fn start(room: &Arc<Room>) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let listener = TcpListener::from_std(listener).unwrap();
        let address = listener.local_addr().unwrap();
        let server = serve(listener, Arc::clone(room), |path| {
            state(path, false, "not yet")
        });
        (address, tokio::spawn(server))
    }

    const HEALTH: &str = "GET /health HTTP/1.1\r\n\r\n";

    #[tokio::test]
    async fn answers() {
        let (address, server) = start(&Room::new());
        for (question, start, end) in [
            (HEALTH, "HTTP/1.1 200 OK\r\n", "\r\n\r\nOK"),
            (
                "HEAD /health?x HTTP/1.1\r\n\r\n",
                "HTTP/1.1 200 ",
                "\r\n\r\n",
            ),
            (
                "GET /ready HTTP/1.1\r\n\r\n",
                "HTTP/1.1 503 ",
                "\r\n\r\nnot yet",
            ),
            ("GET /x HTTP/1.1\r\n\r\n", "HTTP/1.1 404 ", "\r\n\r\n"),
            ("POST /ready HTTP/1.1\r\n\r\n", "HTTP/1.1 405 ", "\r\n\r\n"),
        ] {
            let answer = ask(address, question).await;
            let good = answer.starts_with(start) && answer.ends_with(end);
            assert!(good, "{question}: {answer}");
        }
        let long = format!("GET /{} HTTP/1.1\r\n\r\n", "x".repeat(LONGEST_QUESTION));
        assert_eq!(ask(address, &long).await, "");
        server.abort();
    }

    async fn ask_from(from: &str, to: std::net::SocketAddr) -> String {
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        socket.bind(format!("{from}:0").parse().unwrap()).unwrap();
        let mut stream = socket.connect(to).await.unwrap();
        stream.write_all(HEALTH.as_bytes()).await.unwrap();
        let mut answer = String::new();
        let _ = stream.read_to_string(&mut answer).await;
        answer
    }

    /// One client has a small part of the places over all ports together.
    #[tokio::test]
    async fn a_silent_client_leaves_room_on_every_port() {
        let room = Room::new();
        let ports: Vec<_> = (0..8).map(|_| start(&room)).collect();
        let mut held = Vec::new();
        for (address, _) in &ports {
            for _ in 0..8 {
                held.push(TcpStream::connect(address).await.unwrap());
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        for (address, _) in &ports {
            let answer = timeout(TIME / 5, ask_from("127.0.0.2", *address)).await;
            let answer = answer.expect("at once");
            assert!(answer.starts_with("HTTP/1.1 200 "), "{answer}");
        }
        ports.iter().for_each(|(_, server)| server.abort());
    }

    /// A balancer can ask all ports at the same moment.
    #[tokio::test]
    async fn many_questions_at_a_time_wait_for_their_turn() {
        let room = Room::new();
        let ports: Vec<_> = (0..100).map(|_| start(&room)).collect();
        let answers = ports.iter().map(|(address, _)| ask(*address, HEALTH));
        for answer in futures::future::join_all(answers).await {
            assert!(answer.starts_with("HTTP/1.1 200 "), "{answer:?}");
        }
        // Nothing is left of them.
        while !room.is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        ports.iter().for_each(|(_, server)| server.abort());
    }

    /// Without files there are no connections, and no thousand warnings.
    #[tokio::test(start_paused = true)]
    async fn trouble_with_accept_is_not_tried_all_the_time() {
        let tries = std::sync::atomic::AtomicUsize::new(0);
        let accept = async || {
            tries.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Err(std::io::Error::other("no more files"))
        };
        let server = serve_with(accept, Room::new(), |path| state(path, true, ""));
        let _ = timeout(Duration::from_secs(10), server).await;
        let tries = tries.into_inner();
        assert!((5..=11).contains(&tries), "{tries}");
    }
}
