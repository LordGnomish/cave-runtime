// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Short answers over HTTP: one for each connection, with limits for how many
//! there are and how long each takes.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::task::JoinSet;
use tokio::time::timeout;
use tracing::warn;

/// How many connections are talked to at a time, over all ports that share a
/// room, and how many of them can be of one client.
const PLACES: usize = 64;
const PLACES_OF_A_CLIENT: usize = 8;
/// How many more can wait for a place, and for how long. A balancer can ask
/// for many services at the same moment.
const WAITING: usize = 192;
const WAITING_OF_A_CLIENT: usize = 96;
const WAIT: Duration = Duration::from_secs(2);
/// From the first byte of the question to the last of the answer.
const TIME: Duration = Duration::from_secs(5);
const LONGEST_QUESTION: usize = 4096;
/// How long to wait when the system has no more files.
const BREATHER: Duration = Duration::from_secs(1);

/// Status, more lines for the head, and the body.
pub(super) type Answer = (u16, String, String);

struct Client {
    places: Arc<Semaphore>,
    /// Its connections, with and without a place.
    all: usize,
    waiting: usize,
}

#[derive(Default)]
struct Guests {
    waiting: usize,
    clients: HashMap<IpAddr, Client>,
}

/// The connections of all ports that share it.
pub(super) struct Room {
    places: Arc<Semaphore>,
    guests: Mutex<Guests>,
}

/// A connection in the room.
struct Guest {
    room: Arc<Room>,
    client: IpAddr,
    is_waiting: bool,
    places: Arc<Semaphore>,
    /// Its place among those of the client, and among all.
    place: Option<(OwnedSemaphorePermit, OwnedSemaphorePermit)>,
}

impl Room {
    pub(super) fn new() -> Arc<Self> {
        Arc::new(Self {
            places: Arc::new(Semaphore::new(PLACES)),
            guests: Mutex::default(),
        })
    }

    fn guests(&self) -> MutexGuard<'_, Guests> {
        self.guests.lock().unwrap_or_else(PoisonError::into_inner)
    }

    #[cfg(test)]
    fn is_empty(&self) -> bool {
        self.guests().clients.is_empty()
    }

    /// Lets a connection in, at a place if there is one. Nothing when too
    /// many wait already.
    fn enter(self: &Arc<Self>, client: IpAddr) -> Option<Guest> {
        let mut guests = self.guests();
        let Guests { waiting, clients } = &mut *guests;
        let own = clients.entry(client).or_insert_with(|| Client {
            places: Arc::new(Semaphore::new(PLACES_OF_A_CLIENT)),
            all: 0,
            waiting: 0,
        });
        let places = Arc::clone(&own.places);
        let first = Arc::clone(&places).try_acquire_owned().ok();
        let place = first.zip(Arc::clone(&self.places).try_acquire_owned().ok());
        let is_waiting = place.is_none();
        if is_waiting && (*waiting >= WAITING || own.waiting >= WAITING_OF_A_CLIENT) {
            // With all places of the room taken it can be its first one.
            if own.all == 0 {
                clients.remove(&client);
            }
            return None;
        }
        own.all += 1;
        own.waiting += usize::from(is_waiting);
        *waiting += usize::from(is_waiting);
        Some(Guest {
            room: Arc::clone(self),
            client,
            is_waiting,
            places,
            place,
        })
    }
}

impl Guest {
    /// Waits for a place. Returns whether it has one.
    async fn sit_down(&mut self) -> bool {
        if self.place.is_none() {
            // The client's own places first, so that it does not stand in
            // line for the others more often than that.
            let places = async {
                let own = Arc::clone(&self.places).acquire_owned().await.ok()?;
                let place = Arc::clone(&self.room.places).acquire_owned().await.ok()?;
                Some((own, place))
            };
            self.place = timeout(WAIT, places).await.ok().flatten();
        }
        self.stop_waiting();
        self.place.is_some()
    }

    fn stop_waiting(&mut self) {
        if std::mem::take(&mut self.is_waiting) {
            let mut guests = self.room.guests();
            guests.waiting -= 1;
            if let Some(own) = guests.clients.get_mut(&self.client) {
                own.waiting -= 1;
            }
        }
    }
}

impl Drop for Guest {
    fn drop(&mut self) {
        self.stop_waiting();
        let mut guests = self.room.guests();
        if let Some(own) = guests.clients.get_mut(&self.client) {
            own.all -= 1;
            if own.all == 0 {
                guests.clients.remove(&self.client);
            }
        }
    }
}

/// Where connections come from.
pub(super) trait Accept: Send + Sync {
    fn next(&self) -> impl Future<Output = std::io::Result<(TcpStream, SocketAddr)>> + Send;
}

impl Accept for TcpListener {
    async fn next(&self) -> std::io::Result<(TcpStream, SocketAddr)> {
        self.accept().await
    }
}

/// Answers with what `answer` says about a path. Connections for which there
/// is no room end at once.
pub(super) async fn serve<F>(listener: impl Accept, room: Arc<Room>, answer: F)
where
    F: Fn(&str) -> Answer + Clone + Send + 'static,
{
    // They end when this function does.
    let mut connections = JoinSet::new();
    let mut in_trouble = false;
    loop {
        while connections.try_join_next().is_some() {}
        let (stream, client) = match listener.next().await {
            Ok(accepted) => accepted,
            Err(error) => {
                if !std::mem::replace(&mut in_trouble, true) {
                    warn!(%error, "cannot accept");
                }
                tokio::time::sleep(BREATHER).await;
                continue;
            }
        };
        in_trouble = false;
        let Some(mut guest) = room.enter(client.ip().to_canonical()) else {
            continue;
        };
        let answer = answer.clone();
        connections.spawn(async move {
            if guest.sit_down().await {
                // Whether it works is the business of the client.
                let _ = timeout(TIME, talk(stream, answer)).await;
            }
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
    use std::sync::atomic::{AtomicUsize, Ordering};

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
        let (address, server) = start(&Room::new(10));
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

    /// Connects and says nothing yet.
    async fn connect(from: &str, to: SocketAddr) -> TcpStream {
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        socket.bind(format!("{from}:0").parse().unwrap()).unwrap();
        socket.connect(to).await.unwrap()
    }

    async fn talk_on(mut stream: TcpStream) -> String {
        let _ = stream.write_all(HEALTH.as_bytes()).await;
        let mut answer = String::new();
        let _ = stream.read_to_string(&mut answer).await;
        answer
    }

    /// Clients that say nothing do not keep another one out, however many
    /// there are, and those that came last stay.
    #[tokio::test]
    async fn silent_clients_make_room() {
        let room = Room::new(20);
        let ports: Vec<_> = (0..4).map(|_| start(&room)).collect();
        let mut silent = Vec::new();
        for client in 1..=6 {
            for i in 0..25 {
                let from = format!("127.0.1.{client}");
                silent.push(connect(&from, ports[i % 4].0).await);
            }
        }
        for (address, _) in &ports {
            let mut answers = Vec::new();
            for _ in 0..3 {
                let stream = connect("127.0.0.2", *address).await;
                tokio::time::sleep(Duration::from_millis(10)).await;
                answers.push(timeout(TIME / 5, talk_on(stream)).await.expect("at once"));
            }
            let is_good = |a: &String| a.starts_with("HTTP/1.1 200 ");
            assert!(answers.iter().all(is_good), "{answers:?}");
        }
        assert!(room.seats().taken.len() <= 40);
        ports.iter().for_each(|(_, server)| server.abort());
    }

    #[test]
    fn the_oldest_of_the_client_with_the_most_makes_room() {
        let room = Room::new(3);
        let [a, b, c] = [1, 2, 3].map(|i| IpAddr::from([192, 0, 2, i]));
        let mut guests: Vec<Guest> = [b, a, a, a, a].map(|ip| room.enter(ip)).into();
        let numbers = || -> Vec<u64> { room.seats().taken.iter().map(|s| s.number).collect() };
        // The fourth of one client takes the place of its first.
        assert_eq!(numbers(), [0, 2, 3, 4]);
        guests.extend([b, c, c].map(|ip| room.enter(ip)));
        assert_eq!(numbers(), [0, 3, 4, 5, 6, 7]);
        guests.clear();
        assert!(numbers().is_empty());
    }

    #[test]
    fn a_network_of_ipv6_is_one_client() {
        let client = |ip: &str| client_of(ip.parse().unwrap());
        assert_eq!(client("2001:db8::1"), client("2001:db8::ffff:0:0:2"));
        assert_ne!(client("2001:db8::1"), client("2001:db8:0:1::1"));
        assert_ne!(client("192.0.2.1"), client("192.0.2.2"));
        assert_eq!(client("::ffff:192.0.2.1"), client("192.0.2.1"));
    }

    /// A balancer can ask all ports at the same moment, and take its time.
    #[tokio::test]
    async fn many_questions_at_a_time() {
        let room = Room::new(200);
        let ports: Vec<_> = (0..200).map(|_| start(&room)).collect();
        let streams = ports.iter().map(|(a, _)| connect("127.0.0.1", *a));
        let streams = futures::future::join_all(streams).await;
        tokio::time::sleep(Duration::from_millis(10)).await;
        for answer in futures::future::join_all(streams.into_iter().map(talk_on)).await {
            assert!(answer.starts_with("HTTP/1.1 200 "), "{answer:?}");
        }
        // Nothing is left of them.
        while !room.seats().taken.is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        ports.iter().for_each(|(_, server)| server.abort());
    }

    /// Without files there are no connections, and no thousand warnings.
    #[tokio::test(start_paused = true)]
    async fn trouble_with_accept_is_not_tried_all_the_time() {
        #[derive(Default)]
        struct NoFiles(AtomicUsize);

        impl Accept for Arc<NoFiles> {
            async fn next(&self) -> std::io::Result<(TcpStream, SocketAddr)> {
                self.0.fetch_add(1, Ordering::Relaxed);
                Err(std::io::Error::other("no more files"))
            }
        }

        let tries = Arc::new(NoFiles::default());
        let server = serve(Arc::clone(&tries), Room::new(10), |path| {
            state(path, true, "")
        });
        let _ = timeout(Duration::from_secs(10), server).await;
        let tries = tries.0.load(Ordering::Relaxed);
        assert!((5..=11).contains(&tries), "{tries}");
    }
}
