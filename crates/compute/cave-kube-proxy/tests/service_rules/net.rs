// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! A node with its pods, a computer outside and one of another node, made of
//! network namespaces.
//!
//! ```text
//! pods 10.77.0.11.. ── br0 10.77.0.1 ─ node ─ 203.0.113.1 ── 203.0.113.2 outside
//!                                       └─── 198.51.100.1 ── 198.51.100.2 far
//! ```

use rustix::thread::{LinkNameSpaceType, move_into_link_name_space};
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::os::fd::AsFd;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

pub const WAIT: Duration = Duration::from_millis(1500);

/// Runs a program and returns what it printed.
pub fn run(program: &str, args: &[&str], input: &str) -> Result<String, String> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{program}: {e}"))?;
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(input.as_bytes()).unwrap();
    drop(stdin);
    let output = child.wait_with_output().map_err(|e| e.to_string())?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
    }
    let said = String::from_utf8_lossy(&output.stderr);
    Err(format!("{program} {}: {}", args.join(" "), said.trim()))
}

pub struct Net {
    prefix: String,
    pub ipv6: bool,
}

impl Net {
    /// Nothing and the reason when the machine does not allow it.
    pub fn new(pods: usize) -> Result<Self, String> {
        static NUMBER: AtomicU32 = AtomicU32::new(0);
        let number = NUMBER.fetch_add(1, Ordering::Relaxed);
        let net = Self {
            prefix: format!("cs{}-{number}-", std::process::id()),
            ipv6: std::path::Path::new("/proc/sys/net/ipv6").exists(),
        };
        net.build(pods)?;
        net.nft("table inet probe { chain c { type nat hook prerouting priority -105; }; }")
            .map_err(|e| format!("nftables with NAT: {e}"))?;
        net.nft("delete table inet probe")?;
        Ok(net)
    }

    fn build(&self, pods: usize) -> Result<(), String> {
        let mut names = vec!["node".to_string(), "outside".into(), "far".into()];
        names.extend((0..pods).map(|i| format!("pod{i}")));
        for name in &names {
            run("ip", &["netns", "add", &self.name(name)], "")?;
            self.ip(name, &["link set lo up"])?;
            if self.ipv6 {
                // Addresses are used at once.
                let off = "net.ipv6.conf.default.accept_dad=0";
                self.exec(name, &["sysctl", "-qw", off], "")?;
            }
        }
        self.wire("up0", "outside", "203.0.113.1/24", "203.0.113.2/24")?;
        self.wire("far0", "far", "198.51.100.1/25", "198.51.100.2/25")?;
        // Hardware addresses are given, so that an entry for a neighbour
        // stays right when a pod takes the place of another.
        self.ip(
            "node",
            &[
                "link add br0 type bridge",
                "addr add 10.77.0.1/24 dev br0",
                "link set br0 up",
                "route add default via 203.0.113.2",
            ],
        )?;
        self.ip(
            "outside",
            &[
                "route add 198.51.100.128/25 via 203.0.113.1",
                "route add 192.0.2.0/24 via 203.0.113.1",
                "route add 10.77.0.1/32 via 203.0.113.1",
            ],
        )?;
        self.ip("far", &["route add default via 198.51.100.1"])?;
        self.exec("node", &["sysctl", "-qw", "net.ipv4.ip_forward=1"], "")?;
        if self.ipv6 {
            let forward = "net.ipv6.conf.all.forwarding=1";
            self.exec("node", &["sysctl", "-qw", forward], "")?;
            self.ip(
                "node",
                &[
                    "addr add fd77::1/64 dev br0",
                    "addr add 2001:db8:3::1/64 dev up0",
                    "route add default via 2001:db8:3::2",
                ],
            )?;
            self.ip(
                "outside",
                &[
                    "addr add 2001:db8:3::2/64 dev eth0",
                    "route add 2001:db8:1::/64 via 2001:db8:3::1",
                ],
            )?;
        }
        for i in 0..pods {
            let (pod, port) = (format!("pod{i}"), format!("pod{i}"));
            self.veth(&port, &pod)?;
            let address = format!("addr add 10.77.0.{}/24 dev eth0", 11 + i);
            let member = format!("link set {port} master br0");
            // As the pod network does it: with br_netfilter a pod that calls
            // itself gets the frame back over its own port.
            let hairpin = format!("link set dev {port} type bridge_slave hairpin on");
            self.ip("node", &[&member, &hairpin])?;
            self.ip(&pod, &[&address, "route add default via 10.77.0.1"])?;
            if self.ipv6 {
                let address = format!("addr add fd77::{}/64 dev eth0", 11 + i);
                self.ip(&pod, &[&address, "route add default via fd77::1"])?;
            }
        }
        // The rules of the pod network that matter here
        // (docs/pod-network.md): the answer of a pod on the same bridge has
        // to come back over the node.
        self.nft(
            "table inet cave0_pods {
                chain prerouting {
                    type nat hook prerouting priority dstnat; policy accept;
                    fib daddr type local tcp dport 8888 dnat ip to 10.77.0.11:80
                }
                chain postrouting {
                    type nat hook postrouting priority srcnat; policy accept;
                    ip saddr 10.77.0.0/24 ip daddr 10.77.0.0/24 ct status dnat masquerade
                    ip6 saddr fd77::/64 ip6 daddr fd77::/64 ct status dnat masquerade
                }
            }",
        )
        .map(drop)
    }

    fn veth(&self, port: &str, other: &str) -> Result<(), String> {
        let other_name = self.name(other);
        let add = format!("link add {port} type veth peer name eth0 netns {other_name}");
        self.ip("node", &[&add, &format!("link set {port} up")])?;
        self.ip(other, &["link set eth0 up"])
    }

    fn wire(&self, port: &str, other: &str, ours: &str, theirs: &str) -> Result<(), String> {
        self.veth(port, other)?;
        self.ip("node", &[&format!("addr add {ours} dev {port}")])?;
        self.ip(other, &[&format!("addr add {theirs} dev eth0")])
    }

    /// The name of the namespace of `node`, `outside`, `far` or `pod<n>`.
    pub fn name(&self, name: &str) -> String {
        format!("{}{name}", self.prefix)
    }

    pub fn ip(&self, name: &str, commands: &[&str]) -> Result<(), String> {
        let script = commands.join("\n");
        run("ip", &["-n", &self.name(name), "-batch", "-"], &script).map(drop)
    }

    pub fn exec(&self, name: &str, command: &[&str], input: &str) -> Result<String, String> {
        let name = self.name(name);
        let mut args = vec!["netns", "exec", &name];
        args.extend(command);
        run("ip", &args, input)
    }

    /// Loads rules on the node.
    pub fn nft(&self, script: &str) -> Result<String, String> {
        self.exec("node", &["nft", "-f", "-"], script)
    }

    pub fn list(&self, what: &str) -> Result<String, String> {
        let mut command = vec!["nft", "-s", "list"];
        command.extend(what.split(' '));
        self.exec("node", &command, "")
    }

    /// Runs `work` in a namespace, with everything it starts.
    pub fn inside<T: Send + 'static>(
        &self,
        name: &str,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> std::thread::JoinHandle<T> {
        let path = format!("/run/netns/{}", self.name(name));
        std::thread::spawn(move || {
            let file = std::fs::File::open(&path).unwrap();
            let kind = Some(LinkNameSpaceType::Network);
            move_into_link_name_space(file.as_fd(), kind).unwrap();
            work()
        })
    }

    /// Answers `<says> <address of the client>` on TCP and UDP.
    pub fn serve(&self, name: &str, port: u16, says: &str) {
        let says = says.to_string();
        let any = if self.ipv6 { "[::]" } else { "0.0.0.0" };
        let address = format!("{any}:{port}");
        let started = self.inside(name, move || {
            let tcp = TcpListener::bind(&address).unwrap();
            let udp = UdpSocket::bind(&address).unwrap();
            let name = says.clone();
            std::thread::spawn(move || {
                for stream in tcp.incoming().flatten() {
                    let says = says.clone();
                    std::thread::spawn(move || drop(serve_stream(stream, &says)));
                }
            });
            std::thread::spawn(move || {
                let mut buffer = [0; 1500];
                while let Ok((_, client)) = udp.recv_from(&mut buffer) {
                    let answer = format!("{name} {}", client.ip().to_canonical());
                    let _ = udp.send_to(answer.as_bytes(), client);
                }
            });
        });
        started.join().unwrap();
    }

    /// What the server at `to` says to a client in the namespace.
    pub fn ask(&self, from: &str, to: &str) -> Result<String, ErrorKind> {
        let to: SocketAddr = to.parse().unwrap();
        self.inside(from, move || {
            let stream = TcpStream::connect_timeout(&to, WAIT).map_err(kind)?;
            talk(&stream)
        })
        .join()
        .unwrap()
    }

    /// The whole answer to `GET /`.
    pub fn http(&self, from: &str, to: &str) -> Result<String, ErrorKind> {
        let to: SocketAddr = to.parse().unwrap();
        self.inside(from, move || {
            let mut stream = TcpStream::connect_timeout(&to, WAIT).map_err(kind)?;
            stream.set_read_timeout(Some(WAIT)).unwrap();
            let request = b"GET / HTTP/1.1\r\nHost: node\r\nConnection: close\r\n\r\n";
            stream.write_all(request).map_err(kind)?;
            let mut answer = String::new();
            stream.read_to_string(&mut answer).map_err(kind)?;
            Ok(answer)
        })
        .join()
        .unwrap()
    }

    pub fn ask_udp(&self, from: &str, to: &str) -> Result<String, ErrorKind> {
        let to: SocketAddr = to.parse().unwrap();
        self.inside(from, move || {
            let any = if to.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" };
            let socket = UdpSocket::bind(any).unwrap();
            socket.connect(to).map_err(kind)?;
            talk_udp(&socket)
        })
        .join()
        .unwrap()
    }

    /// Who answered `count` connections, without the addresses, sorted and
    /// each once.
    pub fn who(&self, from: &str, to: &str, count: usize) -> Vec<String> {
        let to: SocketAddr = to.parse().unwrap();
        let answers = self.inside(from, move || {
            let ask = || talk(&TcpStream::connect_timeout(&to, WAIT).map_err(kind)?);
            (0..count).map(|_| ask()).collect::<Vec<_>>()
        });
        let mut names: Vec<String> = answers
            .join()
            .unwrap()
            .into_iter()
            .map(|answer| match answer {
                Ok(answer) => answer.split(' ').next().unwrap().to_string(),
                Err(error) => format!("{error:?}"),
            })
            .collect();
        names.sort();
        names.dedup();
        names
    }

    /// A connection that stays open.
    pub fn connect(&self, from: &str, to: &str) -> TcpStream {
        let to: SocketAddr = to.parse().unwrap();
        let connect = move || TcpStream::connect_timeout(&to, WAIT).unwrap();
        self.inside(from, connect).join().unwrap()
    }
}

impl Drop for Net {
    fn drop(&mut self) {
        // The lock file of the rules on this node.
        let _ = std::fs::remove_file(format!("/run/{}.lock", self.name("rules")));
        let names = run("ip", &["netns", "list"], "").unwrap_or_default();
        for name in names.lines().filter_map(|l| l.split(' ').next()) {
            if name.starts_with(&self.prefix) {
                let _ = run("ip", &["netns", "del", name], "");
                let _ = std::fs::remove_dir_all(format!("/etc/netns/{name}"));
            }
        }
    }
}

fn kind(error: std::io::Error) -> ErrorKind {
    match error.kind() {
        // The same for sockets that wait and for those that connect.
        ErrorKind::WouldBlock => ErrorKind::TimedOut,
        kind => kind,
    }
}

/// Says something on an open connection and returns the answer.
pub fn talk(stream: &TcpStream) -> Result<String, ErrorKind> {
    stream.set_read_timeout(Some(WAIT)).unwrap();
    (&*stream).write_all(b"who\n").map_err(kind)?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).map_err(kind)?;
    match line.trim() {
        "" => Err(ErrorKind::UnexpectedEof),
        line => Ok(line.to_string()),
    }
}

pub fn talk_udp(socket: &UdpSocket) -> Result<String, ErrorKind> {
    socket.set_read_timeout(Some(WAIT)).unwrap();
    socket.send(b"who").map_err(kind)?;
    let mut buffer = [0; 1500];
    let size = socket.recv(&mut buffer).map_err(kind)?;
    Ok(String::from_utf8_lossy(&buffer[..size]).into_owned())
}

fn serve_stream(mut stream: TcpStream, says: &str) -> std::io::Result<()> {
    let client: IpAddr = stream.peer_addr()?.ip().to_canonical();
    let mut lines = BufReader::new(stream.try_clone()?);
    loop {
        let mut line = String::new();
        if lines.read_line(&mut line)? == 0 {
            return Ok(());
        }
        let answer = format!("{says} {client}\n");
        if line.starts_with("GET ") {
            while line.trim() != "" {
                line.clear();
                lines.read_line(&mut line)?;
            }
            let length = answer.len();
            let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {length}\r\n");
            return write!(stream, "{head}Connection: close\r\n\r\n{answer}");
        }
        stream.write_all(answer.as_bytes())?;
    }
}
