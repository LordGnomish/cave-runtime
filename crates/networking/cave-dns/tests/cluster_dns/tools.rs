// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! A client for questions, a name server of the outside, and the objects the
//! questions are about.

use super::cluster_support::{put_namespace, put_service, put_slice, within};
use cave_dns::cluster::{ClusterDns, ClusterDnsConfig, Upstream};
use hickory_proto::op::{Edns, Message, MessageType, OpCode, Query, ResponseCode};
use hickory_proto::rr::rdata::{A, SOA};
use hickory_proto::rr::{Name, RData, Record, RecordType};
use serde_json::json;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

pub const SECOND: Duration = Duration::from_secs(1);

pub fn loopback() -> SocketAddr {
    ([127, 0, 0, 1], 0).into()
}

/// The server under test. It stops when the value goes away.
pub struct Dns {
    pub address: SocketAddr,
    pub http: SocketAddr,
    stop: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<Result<(), cave_dns::cluster::ClusterDnsError>>>,
}

pub fn config() -> ClusterDnsConfig {
    let mut config = ClusterDnsConfig::new(vec![loopback()]);
    config.http_listen = Some(loopback());
    config.addresses = vec!["203.0.113.53".parse().unwrap()];
    config.upstream = Upstream::None;
    config
}

impl Dns {
    pub async fn start(client: kube::Client, config: ClusterDnsConfig) -> Self {
        let server = ClusterDns::bind(config).await.expect("bind");
        let address = server.local_addresses()[0];
        let http = server.http_address().expect("an address for HTTP");
        let (stop, stopped) = oneshot::channel::<()>();
        let task = tokio::spawn(server.run(client, async move {
            let _ = stopped.await;
        }));
        Self {
            address,
            http,
            stop: Some(stop),
            task: Some(task),
        }
    }

    pub async fn start_ready(client: kube::Client, config: ClusterDnsConfig) -> Self {
        let dns = Self::start(client, config).await;
        dns.wait_until_ready().await;
        dns
    }

    pub async fn wait_until_ready(&self) {
        within(10 * SECOND, "ready", || async {
            match self.get("/ready").await {
                200 => Ok(()),
                status => Err(status.to_string()),
            }
        })
        .await;
    }

    /// The status of an HTTP answer.
    pub async fn get(&self, path: &str) -> u16 {
        let url = format!("http://{}{path}", self.http);
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        client.get(url).send().await.unwrap().status().as_u16()
    }

    pub async fn ask(&self, name: &str, kind: RecordType) -> Message {
        ask(self.address, name, kind).await
    }

    /// The answers as sorted lines, or the code when it is an error.
    pub async fn answers(&self, name: &str, kind: RecordType) -> Vec<String> {
        lines(&self.ask(name, kind).await)
    }

    /// Asks until the answers are these.
    pub async fn answers_within(
        &self,
        limit: Duration,
        name: &str,
        kind: RecordType,
        expected: &[&str],
    ) -> Duration {
        within(limit, name, || async {
            let answers = self.answers(name, kind).await;
            if answers == expected {
                return Ok(());
            }
            Err(format!("{answers:?} and not {expected:?}"))
        })
        .await
    }

    pub async fn stop(mut self) {
        let _ = self.stop.take().unwrap().send(());
        let task = self.task.take().unwrap();
        let ended = tokio::time::timeout(5 * SECOND, task).await;
        ended.expect("it stops").unwrap().unwrap();
    }
}

impl Drop for Dns {
    fn drop(&mut self) {
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}

pub fn question(name: &str, kind: RecordType) -> Message {
    let id = uuid::Uuid::new_v4().as_u128() as u16;
    let mut message = Message::new(id, MessageType::Query, OpCode::Query);
    message.metadata.recursion_desired = true;
    message.add_query(Query::query(Name::from_ascii(name).unwrap(), kind));
    message
}

pub fn with_size(mut message: Message, size: u16) -> Message {
    let mut edns = Edns::new();
    edns.set_max_payload(size).set_version(0);
    message.set_edns(edns);
    message
}

pub async fn ask(server: SocketAddr, name: &str, kind: RecordType) -> Message {
    let question = with_size(question(name, kind), 1232);
    let answer = send(server, &question.to_vec().unwrap(), 5 * SECOND).await;
    let answer = Message::from_vec(&answer.expect("an answer")).expect("a message");
    assert_eq!(answer.id, question.id);
    assert_eq!(answer.message_type, MessageType::Response);
    assert_eq!(answer.queries, question.queries);
    answer
}

/// Sends a datagram; nothing when no answer comes.
pub async fn send(server: SocketAddr, bytes: &[u8], wait: Duration) -> Option<Vec<u8>> {
    let socket = UdpSocket::bind(loopback()).await.unwrap();
    socket.connect(server).await.unwrap();
    socket.send(bytes).await.unwrap();
    let mut buffer = vec![0; 65535];
    // An error says that nobody listens there.
    let received = tokio::time::timeout(wait, socket.recv(&mut buffer)).await;
    let size = received.ok()?.ok()?;
    buffer.truncate(size);
    Some(buffer)
}

pub async fn write_tcp(stream: &mut TcpStream, bytes: &[u8]) {
    let mut framed = (bytes.len() as u16).to_be_bytes().to_vec();
    framed.extend_from_slice(bytes);
    stream.write_all(&framed).await.unwrap();
}

/// The next message, or nothing when the connection ends.
pub async fn read_tcp(stream: &mut TcpStream) -> Option<Vec<u8>> {
    let size = stream.read_u16().await.ok()?;
    let mut buffer = vec![0; size.into()];
    stream.read_exact(&mut buffer).await.ok()?;
    Some(buffer)
}

pub async fn ask_tcp(server: SocketAddr, name: &str, kind: RecordType) -> Message {
    let mut stream = TcpStream::connect(server).await.unwrap();
    write_tcp(&mut stream, &question(name, kind).to_vec().unwrap()).await;
    Message::from_vec(&read_tcp(&mut stream).await.expect("an answer")).unwrap()
}

pub fn line(record: &Record) -> String {
    format!(
        "{} {} {} {}",
        record.name,
        record.ttl,
        record.record_type(),
        record.data
    )
}

pub fn lines(message: &Message) -> Vec<String> {
    if message.response_code != ResponseCode::NoError {
        return vec![format!("{:?}", message.response_code)];
    }
    let mut lines: Vec<String> = message.answers.iter().map(line).collect();
    lines.sort();
    lines
}

/// The code and the SOA of an answer without records.
pub fn negative(message: &Message) -> (ResponseCode, String) {
    assert!(message.answers.is_empty(), "{:?}", message.answers);
    let soa: Vec<&Record> = message.authorities.iter().collect();
    let [soa] = soa.as_slice() else {
        panic!("one record in the authority section: {soa:?}");
    };
    let RData::SOA(data) = &soa.data else {
        panic!("a SOA: {soa}");
    };
    let text = format!("{} {} {}", soa.name, soa.ttl, data.minimum);
    (message.response_code, text)
}

/// A name server of the outside.
pub struct Outside {
    pub address: SocketAddr,
    seen: Arc<Mutex<Vec<String>>>,
    tasks: Vec<JoinHandle<()>>,
}

/// What a server says to a question with an OPT record.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ToEdns {
    Answer,
    /// It does not know the record (RFC 6891 section 7).
    Refuse,
    /// The same, with nothing of the question but its header.
    RefuseShort,
}

impl Outside {
    pub async fn start() -> Self {
        Self::start_with(ToEdns::Answer).await
    }

    pub async fn start_with(to_edns: ToEdns) -> Self {
        let (udp, tcp) = loop {
            let udp = UdpSocket::bind(loopback()).await.unwrap();
            // The port can be taken for TCP.
            if let Ok(tcp) = TcpListener::bind(udp.local_addr().unwrap()).await {
                break (udp, tcp);
            }
        };
        let address = udp.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let tasks = vec![
            tokio::spawn(Self::udp(udp, Arc::clone(&seen), to_edns)),
            tokio::spawn(Self::tcp(tcp, Arc::clone(&seen))),
        ];
        Self {
            address,
            seen,
            tasks,
        }
    }

    async fn udp(socket: UdpSocket, seen: Arc<Mutex<Vec<String>>>, to_edns: ToEdns) {
        let mut buffer = [0; 4096];
        loop {
            let (size, client) = socket.recv_from(&mut buffer).await.unwrap();
            let question = Message::from_vec(&buffer[..size]).unwrap();
            let name = question.queries[0].name().to_ascii();
            seen.lock().unwrap().push(format!("udp {name}"));
            if question.edns.is_some() && to_edns != ToEdns::Answer {
                let mut answer = question.clone().into_response();
                answer.metadata.response_code = ResponseCode::FormErr;
                answer.edns = None;
                if to_edns == ToEdns::RefuseShort {
                    answer.queries.clear();
                }
                let bytes = answer.to_vec().unwrap();
                socket.send_to(&bytes, client).await.unwrap();
                continue;
            }
            if name.starts_with("silent.") {
                continue;
            }
            let mut answer = Self::answer(&question);
            if name.starts_with("odd.") {
                // Answers that belong to other questions come first.
                let mut other = answer.clone();
                other.metadata.id = question.id.wrapping_add(1);
                other.answers[0].data = RData::A(A(Ipv4Addr::new(192, 0, 2, 66)));
                let bytes = other.to_vec().unwrap();
                socket.send_to(&bytes, client).await.unwrap();
                other.metadata.id = question.id;
                other.queries[0].set_name(Name::from_ascii("other.example.com.").unwrap());
                let bytes = other.to_vec().unwrap();
                socket.send_to(&bytes, client).await.unwrap();
            }
            if answer.to_vec().unwrap().len() > 1232 {
                answer = answer.truncate();
            }
            let bytes = answer.to_vec().unwrap();
            socket.send_to(&bytes, client).await.unwrap();
        }
    }

    async fn tcp(listener: TcpListener, seen: Arc<Mutex<Vec<String>>>) {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            while let Some(question) = read_tcp(&mut stream).await {
                let question = Message::from_vec(&question).unwrap();
                let name = question.queries[0].name().to_ascii();
                seen.lock().unwrap().push(format!("tcp {name}"));
                write_tcp(&mut stream, &Self::answer(&question).to_vec().unwrap()).await;
            }
        }
    }

    fn answer(question: &Message) -> Message {
        let mut answer = question.clone().into_response();
        answer.metadata.recursion_available = true;
        let query = question.queries[0].clone();
        let name = query.name().clone();
        let text = name.to_ascii().to_ascii_lowercase();
        if text.starts_with("missing.") {
            answer.metadata.response_code = ResponseCode::NXDomain;
            let zone = name.base_name();
            let soa = SOA::new(zone.clone(), zone.clone(), 1, 2, 3, 4, 30);
            answer.add_authority(Record::from_rdata(zone, 3600, RData::SOA(soa)));
            return answer;
        }
        if text.starts_with("refused.") {
            answer.metadata.response_code = ResponseCode::Refused;
            return answer;
        }
        if query.query_type() != RecordType::A {
            return answer;
        }
        let count = match text.split('.').next() {
            Some("big") => 200,
            Some("huge") => 1800,
            _ => 1,
        };
        for i in 0..count {
            let [high, low] = (53 + i as u16).to_be_bytes();
            let data = RData::A(A(Ipv4Addr::new(192, 0, 2 + high, low)));
            answer.add_answer(Record::from_rdata(name.clone(), 300, data));
        }
        answer
    }

    /// `udp <name>` or `tcp <name>` for each question.
    pub fn seen(&self) -> Vec<String> {
        self.seen.lock().unwrap().clone()
    }
}

impl Drop for Outside {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

/// The objects behind the questions of `spec`.
pub async fn put_objects(client: &kube::Client) {
    for namespace in ["default", "shop", "empty"] {
        put_namespace(client, namespace).await;
    }
    let web = json!({
        "clusterIP": "192.0.2.10", "clusterIPs": ["192.0.2.10", "2001:db8:1::10"],
        "ipFamilies": ["IPv4", "IPv6"], "ipFamilyPolicy": "RequireDualStack",
        "ports": [
            { "name": "http", "port": 80 },
            { "name": "talk", "port": 53, "protocol": "UDP" },
        ],
    });
    put_service(client, "shop", "web", web).await;
    let ports = json!([{ "name": "http", "port": 8080 }]);
    let endpoints = json!([{ "addresses": ["198.51.100.80"] }]);
    put_slice(client, "shop", "web", "a", "IPv4", ports, endpoints).await;
    let plain = json!({ "clusterIP": "192.0.2.11", "ports": [{ "port": 80 }] });
    put_service(client, "shop", "plain", plain).await;

    let headless = json!({
        "clusterIP": "None",
        "ipFamilies": ["IPv4", "IPv6"], "ipFamilyPolicy": "RequireDualStack",
        "ports": [{ "name": "https", "port": 443 }],
    });
    put_service(client, "shop", "pets", headless).await;
    let ports = json!([{ "name": "https", "port": 443 }]);
    let endpoints = json!([
        { "addresses": ["198.51.100.1"], "hostname": "my-pet", "conditions": { "ready": true } },
        { "addresses": ["198.51.100.2"], "hostname": "my-pet-2" },
        { "addresses": ["198.51.100.3"] },
        { "addresses": ["198.51.100.4"], "hostname": "ill", "conditions": { "ready": false } },
    ]);
    put_slice(
        client,
        "shop",
        "pets",
        "a",
        "IPv4",
        ports.clone(),
        endpoints,
    )
    .await;
    let endpoints = json!([{ "addresses": ["2001:db8:2::1"], "hostname": "my-pet" }]);
    put_slice(client, "shop", "pets", "b", "IPv6", ports, endpoints).await;

    let nobody = json!({ "clusterIP": "None", "ports": [{ "name": "x", "port": 1 }] });
    put_service(client, "shop", "nobody", nobody).await;
    let portless = json!({ "clusterIP": "None" });
    put_service(client, "shop", "portless", portless).await;
    let endpoints = json!([{ "addresses": ["198.51.100.20"] }]);
    put_slice(
        client,
        "shop",
        "portless",
        "a",
        "IPv4",
        json!([]),
        endpoints,
    )
    .await;
    let early = json!({
        "clusterIP": "None", "publishNotReadyAddresses": true,
        "ports": [{ "name": "x", "port": 1 }],
    });
    put_service(client, "shop", "early", early).await;
    let ports = json!([{ "name": "x", "port": 1 }]);
    let conditions = json!({ "ready": true, "serving": false, "terminating": false });
    let endpoints = json!([{ "addresses": ["198.51.100.30"], "conditions": conditions }]);
    put_slice(client, "shop", "early", "a", "IPv4", ports, endpoints).await;

    for (name, target) in [
        ("docs", "www.example.com"),
        ("inner", "web.shop.svc.cluster.local"),
        ("gone", "missing.example.com"),
        ("large", "big.example.com"),
        ("circle", "circle.shop.svc.cluster.local"),
    ] {
        let spec = json!({ "type": "ExternalName", "externalName": target });
        put_service(client, "shop", name, spec).await;
    }
}
