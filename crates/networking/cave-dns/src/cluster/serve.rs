// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Sockets, connections, and the way of a question through the server.

use super::answer::{Decision, Records, Zone};
use super::config::{ClusterDnsConfig, Limits};
use super::names::Names;
use super::outside::Outside;
use super::places::{Place, Places};
use super::wire::{NoQuestion, Question, read_question};
use super::{ClusterDnsError, watch};
use axum::Router;
use axum::http::StatusCode;
use axum::routing::get;
use hickory_proto::op::{Message, ResponseCode};
use hickory_proto::rr::{Name, Record};
use std::net::SocketAddr;
use std::sync::{Arc, PoisonError};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::{Semaphore, mpsc};
use tokio::task::JoinSet;
use tokio::time::timeout;
use tracing::{info, warn};

/// No question is as long as this. Longer datagrams are cut by the kernel
/// and refused.
const LONGEST_QUESTION: usize = 4096;
/// How many questions of one connection are worked on at a time.
const AT_A_TIME: usize = 32;
/// How long to wait when the system has no more sockets or memory.
const BREATHER: Duration = Duration::from_millis(50);

struct Server {
    zone: Zone,
    names: watch::Shared,
    outside: Outside,
    limits: Limits,
    connections: Arc<Places>,
    questions: Arc<Places>,
}

/// The server with its sockets open.
pub struct ClusterDns {
    server: Arc<Server>,
    sockets: Vec<(UdpSocket, TcpListener)>,
    http: Option<TcpListener>,
    addresses: Vec<SocketAddr>,
}

impl ClusterDns {
    /// Opens the sockets. Questions are answered from [`ClusterDns::run`] on.
    pub async fn bind(config: ClusterDnsConfig) -> Result<Self, ClusterDnsError> {
        if config.listen.is_empty() {
            return Err(ClusterDnsError::NoAddress);
        }
        let mut sockets = Vec::new();
        let mut addresses = Vec::new();
        for address in &config.listen {
            let error = |source| ClusterDnsError::Listen {
                address: *address,
                source,
            };
            let (udp, tcp) = open(*address).await.map_err(error)?;
            addresses.push(tcp.local_addr().map_err(error)?);
            sockets.push((udp, tcp));
        }
        let http = match config.http_listen {
            None => None,
            Some(address) => {
                let error = |source| ClusterDnsError::Listen { address, source };
                Some(TcpListener::bind(address).await.map_err(error)?)
            }
        };
        let mut reached_at = config.addresses.clone();
        if reached_at.is_empty() {
            let one_host = addresses.iter().map(SocketAddr::ip);
            reached_at.extend(one_host.filter(|ip| !ip.is_unspecified()));
        }
        let zone = Zone::new(&config.zone, config.ttl, config.pods_by_address, reached_at)?;
        let limits = config.limits.clone();
        let server = Server {
            zone,
            names: watch::Shared::default(),
            outside: Outside::new(&config, addresses.clone()),
            connections: Places::new(limits.connections, limits.connections_of_a_client),
            questions: Places::new(limits.questions, limits.questions_of_a_client),
            limits,
        };
        Ok(Self {
            server: Arc::new(server),
            sockets,
            http,
            addresses,
        })
    }

    /// Where it listens, in the order of the configuration.
    pub fn local_addresses(&self) -> &[SocketAddr] {
        &self.addresses
    }

    pub fn http_address(&self) -> Option<SocketAddr> {
        self.http.as_ref()?.local_addr().ok()
    }

    /// See [`run`](super::run).
    pub async fn run(
        self,
        client: kube::Client,
        stop: impl Future<Output = ()> + Send,
    ) -> Result<(), ClusterDnsError> {
        // Everything ends when the set goes away.
        let mut tasks = JoinSet::new();
        watch::follow_all(&mut tasks, &client, &self.server.names);
        for (udp, tcp) in self.sockets {
            tasks.spawn(serve_udp(Arc::clone(&self.server), Arc::new(udp)));
            tasks.spawn(serve_tcp(Arc::clone(&self.server), tcp));
        }
        if let Some(listener) = self.http {
            tasks.spawn(serve_http(Arc::clone(&self.server), listener));
        }
        info!(addresses = ?self.addresses, "answering questions about the cluster");
        stop.await;
        // The ports are free when this function returns.
        tasks.shutdown().await;
        Ok(())
    }
}

/// Opens both sockets on the same port. When any port will do and the one
/// that is free for TCP is not free for UDP, it takes another.
async fn open(address: SocketAddr) -> std::io::Result<(UdpSocket, TcpListener)> {
    let mut tries = if address.port() == 0 { 20 } else { 1 };
    loop {
        let tcp = TcpListener::bind(address).await?;
        tries -= 1;
        match UdpSocket::bind(tcp.local_addr()?).await {
            Ok(udp) => return Ok((udp, tcp)),
            Err(error) if tries == 0 => return Err(error),
            Err(_) => {}
        }
    }
}

/// What a question comes to without waiting.
enum Step {
    Done(Vec<u8>),
    Ask(Asking),
}

/// A question that waits for a name server.
struct Asking {
    question: Question,
    /// What is known already, when a name of the cluster led outside.
    found: Option<(Records, Question)>,
    limit: usize,
    _place: Place,
}

impl Server {
    fn is_ready(&self) -> bool {
        self.names().knows_everything()
    }

    fn names(&self) -> std::sync::RwLockReadGuard<'_, Names> {
        self.names.read().unwrap_or_else(PoisonError::into_inner)
    }

    fn first_step(&self, message: &[u8], client: SocketAddr, udp: bool) -> Option<Step> {
        let question = match read_question(message) {
            Ok(question) => question,
            Err(NoQuestion::Ignore) => return None,
            Err(NoQuestion::Answer(bytes)) => return Some(Step::Done(bytes)),
        };
        let limit = if udp {
            question.datagram()
        } else {
            u16::MAX.into()
        };
        let decision = self.zone.decide(&self.names(), &question);
        let (found, wanted) = match decision {
            Decision::Answer(records) => {
                return Some(Step::Done(records.encode(&question, limit)));
            }
            Decision::Outside => (None, question.clone()),
            Decision::Follow(records, name) => {
                let wanted = question.about(&name);
                (Some((records, question.clone())), wanted)
            }
        };
        if let Some((answer, age)) = self.outside.kept(&wanted) {
            return Some(Step::Done(match found {
                None => answer.to_client(&wanted, age, limit),
                Some((records, question)) => {
                    let message = answer.to_client(&wanted, age, u16::MAX.into());
                    join(records, Some(&message)).encode(&question, limit)
                }
            }));
        }
        if !self.outside.is_there() {
            return Some(Step::Done(match found {
                None => question.failure(ResponseCode::ServFail),
                // The other name is all there is to say.
                Some((records, question)) => records.encode(&question, limit),
            }));
        }
        let Some(place) = self.questions.take(client.ip()) else {
            return Some(Step::Done(question.failure(ResponseCode::Refused)));
        };
        Some(Step::Ask(Asking {
            question: wanted,
            found,
            limit,
            _place: place,
        }))
    }

    async fn ask(&self, asking: Asking) -> Vec<u8> {
        let wanted = &asking.question;
        let answer = self.outside.ask(wanted).await;
        match (asking.found, answer) {
            (None, Some(answer)) => answer.to_client(wanted, 0, asking.limit),
            (None, None) => wanted.failure(ResponseCode::ServFail),
            (Some((records, question)), answer) => {
                join(records, answer.as_ref().map(|a| a.message())).encode(&question, asking.limit)
            }
        }
    }
}

/// Puts what is known about the other name behind the way to it.
fn join(mut records: Records, message: Option<&[u8]>) -> Records {
    match message.and_then(|bytes| Message::from_vec(bytes).ok()) {
        Some(mut message) => {
            // "The rcode of the last name" (RFC 6604 section 3).
            records.code = message.metadata.response_code.into();
            records.cut = message.metadata.truncation;
            records.answers.append(&mut message.answers);
            let soa = |r: &Record| r.record_type() == hickory_proto::rr::RecordType::SOA;
            let authorities = std::mem::take(&mut message.authorities);
            records.authorities = authorities.into_iter().filter(soa).collect();
        }
        None => records.code = ResponseCode::ServFail.into(),
    }
    records
}

impl Question {
    /// The same question about another name.
    fn about(&self, name: &Name) -> Self {
        let mut bytes = Vec::with_capacity(name.len() + 1);
        for label in name.iter() {
            bytes.push(label.len() as u8);
            bytes.extend_from_slice(label);
        }
        bytes.push(0);
        Self {
            name: bytes,
            ..self.clone()
        }
    }
}

async fn serve_udp(server: Arc<Server>, socket: Arc<UdpSocket>) {
    let mut buffer = vec![0; LONGEST_QUESTION];
    let mut waiting = JoinSet::new();
    loop {
        while waiting.try_join_next().is_some() {}
        let (size, client) = match socket.recv_from(&mut buffer).await {
            Ok(received) => received,
            Err(error) => {
                warn!(%error, "cannot receive");
                tokio::time::sleep(BREATHER).await;
                continue;
            }
        };
        match server.first_step(&buffer[..size], client, true) {
            None => {}
            // A client that is gone is not our trouble.
            Some(Step::Done(bytes)) => drop(socket.send_to(&bytes, client).await),
            Some(Step::Ask(asking)) => {
                let (server, socket) = (Arc::clone(&server), Arc::clone(&socket));
                waiting.spawn(async move {
                    let bytes = server.ask(asking).await;
                    drop(socket.send_to(&bytes, client).await);
                });
            }
        }
    }
}

async fn serve_tcp(server: Arc<Server>, listener: TcpListener) {
    let mut connections = JoinSet::new();
    loop {
        while connections.try_join_next().is_some() {}
        match listener.accept().await {
            Ok((stream, client)) => {
                // Without a place the connection ends here.
                if let Some(place) = server.connections.take(client.ip()) {
                    let server = Arc::clone(&server);
                    connections.spawn(async move {
                        serve_connection(server, stream, client).await;
                        drop(place);
                    });
                }
            }
            Err(error) => {
                warn!(%error, "cannot accept");
                tokio::time::sleep(BREATHER).await;
            }
        }
    }
}

async fn serve_connection(server: Arc<Server>, stream: TcpStream, client: SocketAddr) {
    let idle = server.limits.idle;
    let _ = stream.set_nodelay(true);
    let (reader, writer) = stream.into_split();
    let (send, answers) = mpsc::channel(AT_A_TIME);
    let writing = write_answers(writer, answers, idle);
    let reading = read_questions(server, reader, client, idle, send);
    tokio::pin!(writing);
    tokio::select! {
        // The client does not take its answers.
        () = &mut writing => {}
        // No more questions; those on their way are still answered.
        _waiting = reading => writing.await,
    }
}

/// Returns the questions that are still worked on.
async fn read_questions(
    server: Arc<Server>,
    mut reader: OwnedReadHalf,
    client: SocketAddr,
    idle: Duration,
    answers: mpsc::Sender<Vec<u8>>,
) -> JoinSet<()> {
    let mut waiting = JoinSet::new();
    let at_a_time = Arc::new(Semaphore::new(AT_A_TIME));
    while let Ok(Some(message)) = timeout(idle, read_message(&mut reader)).await {
        while waiting.try_join_next().is_some() {}
        match server.first_step(&message, client, false) {
            None => break,
            Some(Step::Done(bytes)) => {
                // After a message that cannot be read the next one is not
                // to be trusted either.
                let broken = bytes[3] & 0x0f == ResponseCode::FormErr.low();
                if answers.send(bytes).await.is_err() || broken {
                    break;
                }
            }
            Some(Step::Ask(asking)) => {
                let Ok(turn) = Arc::clone(&at_a_time).acquire_owned().await else {
                    break;
                };
                let (server, answers) = (Arc::clone(&server), answers.clone());
                waiting.spawn(async move {
                    let bytes = server.ask(asking).await;
                    drop(answers.send(bytes).await);
                    drop(turn);
                });
            }
        }
    }
    waiting
}

async fn read_message(reader: &mut OwnedReadHalf) -> Option<Vec<u8>> {
    let size = usize::from(reader.read_u16().await.ok()?);
    if size > LONGEST_QUESTION {
        return None;
    }
    let mut message = vec![0; size];
    reader.read_exact(&mut message).await.ok()?;
    Some(message)
}

async fn write_answers(
    mut writer: OwnedWriteHalf,
    mut answers: mpsc::Receiver<Vec<u8>>,
    idle: Duration,
) {
    while let Some(answer) = answers.recv().await {
        let mut bytes = (answer.len() as u16).to_be_bytes().to_vec();
        bytes.extend_from_slice(&answer);
        if !matches!(timeout(idle, writer.write_all(&bytes)).await, Ok(Ok(()))) {
            return;
        }
    }
}

async fn serve_http(server: Arc<Server>, listener: TcpListener) {
    let ready = move || async move {
        if server.is_ready() {
            (StatusCode::OK, "OK")
        } else {
            (
                StatusCode::SERVICE_UNAVAILABLE,
                "waiting for the objects of the cluster",
            )
        }
    };
    let app = Router::new()
        .route("/ready", get(ready))
        .route("/health", get(|| async { "OK" }));
    if let Err(error) = axum::serve(listener, app).await {
        warn!(%error, "no more answers over HTTP");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_end_of_a_task_is_noticed() {
        let mut tasks = JoinSet::new();
        tasks.spawn(std::future::pending::<()>());
        assert!(stopped(std::future::ready(()), &mut tasks).await.is_ok());
        tasks.spawn(async { panic!("a part of the server ends") });
        let end = stopped(std::future::pending(), &mut tasks).await;
        assert!(matches!(end, Err(ClusterDnsError::Ended)), "{end:?}");
    }
}
