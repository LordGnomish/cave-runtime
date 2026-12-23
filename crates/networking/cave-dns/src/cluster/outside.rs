// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Asks the name servers of the node and keeps what they say.

use super::config::{ClusterDnsConfig, Upstream};
use super::wire::{Answer, Question, is_short_refusal};
use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV6};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpStream, UdpSocket};
use tokio::time::timeout_at;
use tracing::{info, warn};

/// How long a server that did not answer is asked after the others.
const LAST_IN_LINE: Duration = Duration::from_secs(10);
/// How long it is remembered that a server does not know the OPT record.
const WITHOUT_EDNS: Duration = Duration::from_secs(900);
/// How often the file with the servers is looked at.
const LOOK_AGAIN: Duration = Duration::from_secs(2);
/// The longest time answers are kept, in seconds.
const LONGEST: u32 = 3600;
const LONGEST_NEGATIVE: u32 = 300;
/// The bytes of all answers that are kept.
const CACHE_BYTES: usize = 16 * 1024 * 1024;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The name in lower case, the type, the class, and what the client wants to
/// know about signatures.
type CacheKey = (Vec<u8>, u16, u16, bool, bool);

struct Kept {
    answer: Arc<Answer>,
    since: Instant,
    until: Instant,
    number: u64,
}

struct Cache {
    entries: HashMap<CacheKey, Kept>,
    /// In the order they came. An entry that was replaced is in it twice;
    /// the number tells which place is right.
    order: VecDeque<(CacheKey, u64)>,
    bytes: usize,
    next: u64,
    most: usize,
}

impl Cache {
    fn new(most: usize) -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
            bytes: 0,
            next: 0,
            most,
        }
    }

    fn get(&self, key: &CacheKey, now: Instant) -> Option<(Arc<Answer>, u32)> {
        let kept = self.entries.get(key).filter(|kept| now < kept.until)?;
        let age = now.duration_since(kept.since).as_secs() as u32;
        Some((Arc::clone(&kept.answer), age))
    }

    fn put(&mut self, key: CacheKey, answer: Arc<Answer>, now: Instant) {
        let longest = if answer.is_negative() {
            LONGEST_NEGATIVE
        } else {
            LONGEST
        };
        let Some(seconds) = answer.holds.map(|s| s.min(longest)).filter(|s| *s > 0) else {
            return;
        };
        if answer.cut || self.most == 0 {
            return;
        }
        let number = self.next;
        self.next += 1;
        self.bytes += answer.size() + 2 * key.0.len();
        let kept = Kept {
            answer,
            since: now,
            until: now + Duration::from_secs(seconds.into()),
            number,
        };
        self.order.push_back((key.clone(), number));
        if let Some(old) = self.entries.insert(key.clone(), kept) {
            self.bytes -= old.answer.size() + 2 * key.0.len();
        }
        while self.entries.len() > self.most || self.bytes > CACHE_BYTES {
            let Some((key, number)) = self.order.pop_front() else {
                break;
            };
            if self.entries.get(&key).is_some_and(|k| k.number == number) {
                if let Some(old) = self.entries.remove(&key) {
                    self.bytes -= old.answer.size() + 2 * key.0.len();
                }
            }
        }
        if self.order.len() > 2 * self.most + 16 {
            let entries = &self.entries;
            self.order
                .retain(|(key, number)| entries.get(key).is_some_and(|k| k.number == *number));
        }
    }
}

/// A `resolv.conf` and what it looked like.
struct File {
    path: PathBuf,
    port: u16,
    looked: Option<Instant>,
    stamp: Option<(SystemTime, u64)>,
}

#[derive(Clone)]
struct Server {
    address: SocketAddr,
    /// Until when it is asked after the others.
    last_until: Option<Instant>,
    /// Until when it is asked without an OPT record.
    plain_until: Option<Instant>,
}

struct Servers {
    file: Option<File>,
    list: Vec<Server>,
}

pub(super) struct Outside {
    servers: Mutex<Servers>,
    cache: Mutex<Cache>,
    timeout: Duration,
    /// Where this server listens. It does not ask itself.
    own: Vec<SocketAddr>,
}

/// The `nameserver` lines of a file, as resolv.conf(5) describes them.
fn name_servers(text: &str, port: u16) -> Vec<SocketAddr> {
    let words = text.lines().filter_map(|line| {
        let mut words = line.split_ascii_whitespace();
        (words.next() == Some("nameserver"))
            .then(|| words.next())
            .flatten()
    });
    words.filter_map(|word| server(word, port)).collect()
}

/// An address, for IPv6 with the interface it is on: `fe80::1%eth0`.
fn server(word: &str, port: u16) -> Option<SocketAddr> {
    let Some((ip, interface)) = word.split_once('%') else {
        return Some(SocketAddr::new(word.parse().ok()?, port));
    };
    let number = interface.parse().ok().or_else(|| {
        let known = !interface.contains(['/', '.']);
        let path = known.then(|| Path::new("/sys/class/net").join(interface).join("ifindex"))?;
        std::fs::read_to_string(path).ok()?.trim().parse().ok()
    })?;
    Some(SocketAddrV6::new(ip.parse().ok()?, port, 0, number).into())
}

/// Whether a question to `server` comes to a socket that listens on `own`.
fn is_same(own: SocketAddr, server: SocketAddr) -> bool {
    own.port() == server.port()
        && (own.ip() == server.ip() || own.ip().is_unspecified() && server.ip().is_loopback())
}

impl Servers {
    fn set(&mut self, servers: Vec<SocketAddr>, own: &[SocketAddr]) {
        self.list.clear();
        for server in servers {
            if own.iter().any(|own| is_same(*own, server)) {
                warn!(%server, "this server does not ask itself; leaving the name server out");
            } else {
                self.list.push(Server {
                    address: server,
                    last_until: None,
                    plain_until: None,
                });
            }
        }
        let servers: Vec<_> = self.list.iter().map(|server| server.address).collect();
        info!(?servers, "name servers for other names");
    }

    fn look(&mut self, now: Instant, own: &[SocketAddr]) {
        let Some(file) = &mut self.file else { return };
        if file.looked.is_some_and(|l| now < l + LOOK_AGAIN) {
            return;
        }
        let first = file.looked.replace(now).is_none();
        let stamp = std::fs::metadata(&file.path)
            .ok()
            .and_then(|m| Some((m.modified().ok()?, m.len())));
        if stamp == file.stamp && !first {
            return;
        }
        match std::fs::read_to_string(&file.path) {
            Ok(text) => {
                file.stamp = stamp;
                let servers = name_servers(&text, file.port);
                self.set(servers, own);
            }
            // While it is replaced the old servers are as good as any.
            Err(error) => {
                file.stamp = None;
                warn!(file = %file.path.display(), %error, "cannot read the name servers");
            }
        }
    }
}

impl Outside {
    pub(super) fn new(config: &ClusterDnsConfig, own: Vec<SocketAddr>) -> Self {
        let mut servers = Servers {
            file: None,
            list: Vec::new(),
        };
        match &config.upstream {
            Upstream::ResolvConf(path) => {
                servers.file = Some(File {
                    path: path.clone(),
                    port: config.upstream_port,
                    looked: None,
                    stamp: None,
                });
                servers.look(Instant::now(), &own);
            }
            Upstream::Servers(list) => servers.set(list.clone(), &own),
            Upstream::None => {}
        }
        Self {
            servers: Mutex::new(servers),
            cache: Mutex::new(Cache::new(config.cache_entries)),
            timeout: config.upstream_timeout,
            own,
        }
    }

    fn key(question: &Question) -> CacheKey {
        (
            question.name.to_ascii_lowercase(),
            question.kind,
            question.class,
            question.wants_dnssec(),
            question.checking_disabled,
        )
    }

    /// An answer that is still good, and its age in seconds.
    pub(super) fn kept(&self, question: &Question) -> Option<(Arc<Answer>, u32)> {
        lock(&self.cache).get(&Self::key(question), Instant::now())
    }

    /// Whether there is anybody to ask.
    pub(super) fn is_there(&self) -> bool {
        let mut servers = lock(&self.servers);
        servers.look(Instant::now(), &self.own);
        !servers.list.is_empty()
    }

    fn in_line(&self) -> Vec<Server> {
        let now = Instant::now();
        let list = lock(&self.servers).list.clone();
        let is_last = |server: &Server| server.last_until.is_some_and(|until| now < until);
        let (last, mut servers): (Vec<_>, Vec<_>) = list.into_iter().partition(is_last);
        servers.extend(last);
        servers
    }

    fn change(&self, address: SocketAddr, change: impl FnOnce(&mut Server)) {
        let mut servers = lock(&self.servers);
        if let Some(server) = servers.list.iter_mut().find(|s| s.address == address) {
            change(server);
        }
    }

    /// Asks one server, with an OPT record if it knows that. Returns whether
    /// it does, too.
    async fn ask_one(
        &self,
        server: &Server,
        question: &Question,
        end: tokio::time::Instant,
    ) -> std::io::Result<(Answer, bool)> {
        let ask = async |edns: bool| {
            let until = end.min(tokio::time::Instant::now() + self.timeout);
            let answer = timeout_at(until, over_udp(server.address, question, edns)).await;
            answer.unwrap_or_else(|late| Err(late.into()))
        };
        let short = || std::io::Error::other("the server does not say what is wrong");
        let is_plain = server
            .plain_until
            .is_some_and(|until| Instant::now() < until);
        if is_plain {
            return Ok((ask(false).await?.ok_or_else(short)?, false));
        }
        let first = ask(true).await?;
        if first.as_ref().is_none_or(Answer::may_not_know_edns) {
            if let Ok(Some(answer)) = ask(false).await {
                if !answer.may_not_know_edns() {
                    let until = Instant::now() + WITHOUT_EDNS;
                    self.change(server.address, |s| s.plain_until = Some(until));
                    return Ok((answer, false));
                }
            }
        }
        Ok((first.ok_or_else(short)?, true))
    }

    /// Asks one server after the other, twice at most.
    pub(super) async fn ask(&self, question: &Question) -> Option<Arc<Answer>> {
        let end = tokio::time::Instant::now() + 3 * self.timeout;
        let servers = self.in_line();
        let mut failure = None;
        for server in servers.iter().chain(&servers) {
            let address = server.address;
            if tokio::time::Instant::now() >= end {
                break;
            }
            // A server that said that it cannot help says the same again.
            if failure.as_ref().is_some_and(|(a, _)| *a == address) {
                break;
            }
            let answer = self.ask_one(server, question, end).await;
            let last_until = answer.is_err().then(|| Instant::now() + LAST_IN_LINE);
            self.change(address, |server| server.last_until = last_until);
            let Ok((mut answer, edns)) = answer else {
                continue;
            };
            if answer.cut {
                let until = end.min(tokio::time::Instant::now() + self.timeout);
                let whole = timeout_at(until, over_tcp(address, question, edns)).await;
                // If that does not work, the client hears that it is cut.
                if let Ok(Ok(whole)) = whole {
                    answer = whole;
                }
            }
            if answer.is_failure() {
                failure.get_or_insert((address, answer));
                continue;
            }
            let answer = Arc::new(answer);
            let key = Self::key(question);
            lock(&self.cache).put(key, Arc::clone(&answer), Instant::now());
            return Some(answer);
        }
        failure.map(|(_, answer)| Arc::new(answer))
    }
}

/// A number the servers of others do not know.
fn new_id() -> u16 {
    uuid::Uuid::new_v4().as_u128() as u16
}

/// Nothing when the server refuses the form of the question without saying
/// which one it means.
async fn over_udp(
    server: SocketAddr,
    question: &Question,
    edns: bool,
) -> std::io::Result<Option<Answer>> {
    let any: IpAddr = if server.is_ipv4() {
        Ipv4Addr::UNSPECIFIED.into()
    } else {
        Ipv6Addr::UNSPECIFIED.into()
    };
    // A socket for each question: its port is another one each time, and
    // only this server can send to it.
    let socket = UdpSocket::bind((any, 0)).await?;
    socket.connect(server).await?;
    let id = new_id();
    socket.send(&question.to_outside(id, edns)).await?;
    let mut buffer = vec![0; 4096];
    loop {
        let size = socket.recv(&mut buffer).await?;
        if is_short_refusal(&buffer[..size], id) {
            return Ok(None);
        }
        let answer = Answer::read(buffer[..size].to_vec(), id, question);
        if answer.is_some() {
            return Ok(answer);
        }
    }
}

async fn over_tcp(server: SocketAddr, question: &Question, edns: bool) -> std::io::Result<Answer> {
    let mut stream = TcpStream::connect(server).await?;
    let id = new_id();
    let message = question.to_outside(id, edns);
    let mut bytes = (message.len() as u16).to_be_bytes().to_vec();
    bytes.extend_from_slice(&message);
    stream.write_all(&bytes).await?;
    let size = stream.read_u16().await?;
    let mut buffer = vec![0; size.into()];
    stream.read_exact(&mut buffer).await?;
    let broken = || std::io::Error::other("not an answer to the question");
    Answer::read(buffer, id, question).ok_or_else(broken)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_servers_of_a_file() {
        let text = "# nameserver 192.0.2.1\nsearch example.com\nnameserver 192.0.2.2 # one\n\
                    nameserver\nnameserver x\n  nameserver 2001:db8::1\nnameserver fe80::1%3\n";
        let servers: Vec<String> = name_servers(text, 53)
            .iter()
            .map(SocketAddr::to_string)
            .collect();
        assert_eq!(
            servers,
            ["192.0.2.2:53", "[2001:db8::1]:53", "[fe80::1%3]:53"]
        );
    }

    #[test]
    fn it_does_not_ask_itself() {
        let own = |text: &str| text.parse::<SocketAddr>().unwrap();
        assert!(is_same(own("192.0.2.1:53"), own("192.0.2.1:53")));
        assert!(is_same(own("0.0.0.0:53"), own("127.0.0.1:53")));
        assert!(!is_same(own("192.0.2.1:53"), own("127.0.0.53:53")));
        assert!(!is_same(own("192.0.2.1:5353"), own("192.0.2.1:53")));
    }

    fn answer(seconds: u32) -> Arc<Answer> {
        use hickory_proto::op::{Message, MessageType, OpCode, Query};
        use hickory_proto::rr::rdata::A;
        use hickory_proto::rr::{Name, RData, Record, RecordType};
        let mut message = Message::new(1, MessageType::Query, OpCode::Query);
        let name = Name::from_ascii("www.example.com.").unwrap();
        message.add_query(Query::query(name.clone(), RecordType::A));
        let question = super::super::wire::read_question(&message.to_vec().unwrap()).unwrap();
        let mut message = message.into_response();
        let data = RData::A(A([192, 0, 2, 1].into()));
        message.add_answer(Record::from_rdata(name, seconds, data));
        Arc::new(Answer::read(message.to_vec().unwrap(), 1, &question).unwrap())
    }

    #[test]
    fn answers_are_kept_for_their_time_and_not_too_many() {
        let mut cache = Cache::new(2);
        let key = |name: &str| (name.as_bytes().to_vec(), 1, 1, false, false);
        let now = Instant::now();
        cache.put(key("none"), answer(0), now);
        assert!(cache.get(&key("none"), now).is_none());
        for _ in 0..100 {
            cache.put(key("a"), answer(10), now);
        }
        assert!(cache.order.len() <= 21, "{}", cache.order.len());
        cache.put(key("b"), answer(1_000_000), now);
        let later = now + Duration::from_secs(9);
        assert_eq!(cache.get(&key("a"), later).unwrap().1, 9);
        let later = now + Duration::from_secs(10);
        assert!(cache.get(&key("a"), later).is_none());
        let later = now + Duration::from_secs(LONGEST.into());
        assert!(cache.get(&key("b"), later).is_none());
        cache.put(key("c"), answer(10), now);
        assert!(cache.get(&key("a"), now).is_none());
        assert!(cache.get(&key("b"), now).is_some() && cache.get(&key("c"), now).is_some());
        let sizes = cache.entries.values().map(|k| k.answer.size() + 2);
        assert_eq!(cache.bytes, sizes.sum::<usize>());
    }
}
