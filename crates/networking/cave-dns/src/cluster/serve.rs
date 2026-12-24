// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Sockets, connections, and the way of a question through the server.

use super::answer::{Decision, Records, Zone};
use super::config::{ClusterDnsConfig, Limits};
use super::http::{Door, Room, Trouble, serve, state};
use super::names::Names;
use super::outside::Outside;
use super::places::{Place, Places};
use super::wire::{NoQuestion, Question, read_question};
use super::{ClusterDnsError, watch};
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
use tracing::{error, info};

/// No question is as long as this. Longer datagrams are cut by the kernel
/// and refused.
const LONGEST_QUESTION: usize = 4096;
/// How many questions of one connection are worked on at a time.
const AT_A_TIME: usize = 32;
/// How long to wait when a datagram cannot be received. The next one can be
/// there already.
const BREATHER: Duration = Duration::from_millis(50);
/// Connections for `/ready` that one client can have.
const READY_CONNECTIONS: usize = 100;

struct Server {
    zone: Zone,
    names: watch::Shared,
    outside: Outside,
    limits: Limits,
    connections: Arc<Places>,
    questions: Arc<Places>,
    /// The bytes of answers that wait for their clients.
    waiting: Arc<Places>,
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
            waiting: Places::new(limits.waiting_bytes, limits.waiting_bytes_of_a_client),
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
        let mut sockets = Vec::new();
        for (udp, tcp) in self.sockets {
            let udp = Arc::new(udp);
            sockets.push(Arc::clone(&udp));
            tasks.spawn(serve_udp(Arc::clone(&self.server), udp));
            tasks.spawn(serve_tcp(Arc::clone(&self.server), tcp));
        }
        if let Some(listener) = self.http {
            let server = Arc::clone(&self.server);
            tasks.spawn(serve(listener, Room::new(READY_CONNECTIONS), move |path| {
                state(
                    path,
                    server.is_ready(),
                    "waiting for the objects of the cluster",
                )
            }));
        }
        info!(addresses = ?self.addresses, "answering questions about the cluster");
        let end = stopped(stop, &mut tasks).await;
        tasks.shutdown().await;
        // The ports are free when this function returns: questions that wait
        // have the socket until their tasks are gone, a moment later.
        while sockets.iter().any(|socket| Arc::strong_count(socket) > 1) {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        end
    }
}

/// Waits until `stop` is done, or until one of the tasks ends, which none
/// does by itself.
async fn stopped(
    stop: impl Future<Output = ()>,
    tasks: &mut JoinSet<()>,
) -> Result<(), ClusterDnsError> {
    tokio::select! {
        () = stop => Ok(()),
        Some(end) = tasks.join_next() => {
            error!(?end, "a part of the server ended");
            Err(ClusterDnsError::Ended)
        }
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

impl Asking {
    fn client_question(&self) -> &Question {
        self.found
            .as_ref()
            .map_or(&self.question, |(_, question)| question)
    }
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

/// An answer that waits for its client. The place is for its bytes.
struct Waiting {
    bytes: Vec<u8>,
    place: Option<Place>,
}

/// Where datagrams come from.
trait Receive {
    async fn next(&self, buffer: &mut [u8]) -> std::io::Result<(usize, SocketAddr)>;
}

impl Receive for UdpSocket {
    async fn next(&self, buffer: &mut [u8]) -> std::io::Result<(usize, SocketAddr)> {
        self.recv_from(buffer).await
    }
}

async fn receive(
    socket: &impl Receive,
    buffer: &mut [u8],
    trouble: &mut Trouble,
) -> (usize, SocketAddr) {
    loop {
        match socket.next(buffer).await {
            Ok(received) => {
                trouble.is_over();
                return received;
            }
            Err(error) => trouble.rest(&error, "cannot receive").await,
        }
    }
}

async fn serve_udp(server: Arc<Server>, socket: Arc<UdpSocket>) {
    let mut buffer = vec![0; LONGEST_QUESTION];
    let mut waiting = JoinSet::new();
    let mut trouble = Trouble::new(BREATHER);
    loop {
        while waiting.try_join_next().is_some() {}
        let (size, client) = receive(&*socket, &mut buffer, &mut trouble).await;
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
    let mut door = Door::new(listener);
    loop {
        while connections.try_join_next().is_some() {}
        let (stream, client) = door.next().await;
        // Without a place the connection ends here.
        if let Some(place) = server.connections.take(client.ip()) {
            let server = Arc::clone(&server);
            connections.spawn(async move {
                serve_connection(server, stream, client).await;
                drop(place);
            });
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
        waiting = reading => {
            if waiting.is_some() {
                writing.await;
            }
        }
    }
}

/// Returns the questions that are still worked on. Nothing when the client
/// leaves too many answers lying, and the connection has to end.
async fn read_questions(
    server: Arc<Server>,
    mut reader: OwnedReadHalf,
    client: SocketAddr,
    idle: Duration,
    answers: mpsc::Sender<Waiting>,
) -> Option<JoinSet<()>> {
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
                let place = Some(server.waiting.take_many(client.ip(), bytes.len())?);
                if answers.send(Waiting { bytes, place }).await.is_err() || broken {
                    break;
                }
            }
            Some(Step::Ask(asking)) => {
                let Ok(turn) = Arc::clone(&at_a_time).acquire_owned().await else {
                    break;
                };
                let (server, answers) = (Arc::clone(&server), answers.clone());
                waiting.spawn(async move {
                    let refusal = asking.client_question().failure(ResponseCode::ServFail);
                    let bytes = server.ask(asking).await;
                    let place = server.waiting.take_many(client.ip(), bytes.len());
                    // The refusal is small and needs no place.
                    let bytes = if place.is_some() { bytes } else { refusal };
                    drop(answers.send(Waiting { bytes, place }).await);
                    drop(turn);
                });
            }
        }
    }
    Some(waiting)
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
    mut answers: mpsc::Receiver<Waiting>,
    idle: Duration,
) {
    while let Some(Waiting { mut bytes, place }) = answers.recv().await {
        let length = (bytes.len() as u16).to_be_bytes();
        bytes.splice(..0, length);
        if !matches!(timeout(idle, writer.write_all(&bytes)).await, Ok(Ok(()))) {
            return;
        }
        drop(place);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// An error is often about one datagram, and the next one is answered.
    #[tokio::test(start_paused = true)]
    async fn an_error_does_not_keep_the_next_datagram_waiting() {
        struct Once(AtomicUsize);
        let client = SocketAddr::from(([192, 0, 2, 1], 5353));
        impl Receive for Once {
            async fn next(&self, _: &mut [u8]) -> std::io::Result<(usize, SocketAddr)> {
                match self.0.fetch_add(1, Ordering::Relaxed) {
                    0 => Err(std::io::Error::other("no memory")),
                    n => Ok((n, ([192, 0, 2, 1], 5353).into())),
                }
            }
        }
        let start = tokio::time::Instant::now();
        let mut trouble = Trouble::new(BREATHER);
        let received = receive(&Once(AtomicUsize::new(0)), &mut [], &mut trouble).await;
        assert_eq!(received, (1, client));
        assert!(start.elapsed() < Duration::from_millis(100));
    }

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
