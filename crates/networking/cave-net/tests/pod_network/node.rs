// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! A node to test on: the test program, started again in namespaces of its own.

use cave_net::pod_network::{NodeNetwork, NodeNetworkConfig};
use rustix::net::{AddressFamily, RecvFlags, SocketFlags, SocketType};
use rustix::thread::LinkNameSpaceType;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::os::fd::{AsFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

const ON_NODE: &str = "CAVE_NET_TEST_ON_NODE";
const DATA_DIR: &str = "CAVE_NET_TEST_DATA_DIR";
const FINISHED: &str = "the test on the node came to its end";
const PATIENCE: Duration = Duration::from_millis(1500);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    V4,
    V6,
}

impl Family {
    pub fn loopback(self) -> IpAddr {
        match self {
            Self::V4 => Ipv4Addr::LOCALHOST.into(),
            Self::V6 => Ipv6Addr::LOCALHOST.into(),
        }
    }

    fn any(self) -> IpAddr {
        match self {
            Self::V4 => Ipv4Addr::UNSPECIFIED.into(),
            Self::V6 => Ipv6Addr::UNSPECIFIED.into(),
        }
    }
}

/// Makes a test of each function: `once` for a node with every family the
/// kernel has, `both families` for one test with IPv4 and one with IPv6.
macro_rules! node_tests {
    (once: $($name:ident,)*) => {$(
        mod $name {
            #[test]
            fn on_a_node() {
                crate::node::on_a_node(
                    concat!(module_path!(), "::on_a_node"),
                    crate::node::Family::V4,
                    |node, runtime| runtime.block_on(super::$name(node)),
                );
            }
        }
    )*};
    (both families: $($name:ident,)*) => {$(
        mod $name {
            #[test]
            fn ipv4() {
                crate::node::on_a_node(
                    concat!(module_path!(), "::ipv4"),
                    crate::node::Family::V4,
                    |node, runtime| runtime.block_on(super::$name(node, crate::node::Family::V4)),
                );
            }

            #[test]
            fn ipv6() {
                crate::node::on_a_node(
                    concat!(module_path!(), "::ipv6"),
                    crate::node::Family::V6,
                    |node, runtime| runtime.block_on(super::$name(node, crate::node::Family::V6)),
                );
            }
        }
    )*};
}
pub(crate) use node_tests;

/// One line on the real standard error, which the test harness does not hide.
pub fn say(line: &str) {
    // In one piece: other tests write at the same time.
    let line = format!("pod_network: {line}\n");
    let _ = io::stderr().write_all(line.as_bytes());
}

/// Says that a part was left out because the machine does not allow it. Where
/// everything has to run, `CAVE_NET_TEST_ALL=1` makes a failure of it.
pub fn leave_out(line: &str) {
    say(line);
    assert!(
        std::env::var_os("CAVE_NET_TEST_ALL").is_none(),
        "CAVE_NET_TEST_ALL is set, and this was left out: {line}"
    );
}

pub fn has_ipv6() -> bool {
    Path::new("/proc/sys/net/ipv6").exists()
}

pub fn on_a_node(test: &str, family: Family, body: impl FnOnce(&Node, &tokio::runtime::Runtime)) {
    // The name the test harness knows has no name of the program in it.
    let test = test.split_once("::").map_or(test, |(_, name)| name);
    if std::env::var_os(ON_NODE).is_some() {
        let node = Node::new();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        body(&node, &runtime);
        println!("{FINISHED}");
        return;
    }
    if let Err(reason) = can_make_nodes() {
        return leave_out(&format!("{test}: left out: {reason}"));
    }
    if family == Family::V6 && !has_ipv6() {
        return leave_out(&format!("{test}: left out: this kernel has no IPv6"));
    }
    let output = in_new_namespaces()
        .arg(std::env::current_exe().unwrap())
        .args(["--exact", test, "--nocapture", "--test-threads=1"])
        .env(ON_NODE, "1")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    let errors = String::from_utf8_lossy(&output.stderr);
    for line in errors
        .lines()
        .filter_map(|l| l.strip_prefix("pod_network: "))
    {
        say(line);
    }
    assert!(
        output.status.success() && text.contains(FINISHED),
        "{test} on the node:\n{text}\n{errors}"
    );
}

fn in_new_namespaces() -> Command {
    let mut command = Command::new("unshare");
    command.args(["--net", "--mount"]);
    if !rustix::process::geteuid().is_root() {
        command.args(["--user", "--map-root-user"]);
    }
    command
}

/// Tries once whether this machine lets us make a node.
fn can_make_nodes() -> Result<(), String> {
    static ANSWER: OnceLock<Result<(), String>> = OnceLock::new();
    ANSWER
        .get_or_init(|| {
            for program in ["unshare", "ip", "bridge", "nft"] {
                if !installed(program) {
                    return Err(format!("the program {program} is not installed"));
                }
            }
            let output = in_new_namespaces()
                .args(["sh", "-ec"])
                .arg(
                    "mount -t tmpfs none /run; ip netns add x
                     ip link add name probe0 type veth peer name probe1 netns x
                     ip link add name probe2 type bridge
                     nft add table inet t; nft add table bridge t",
                )
                .output()
                .map_err(|e| e.to_string())?;
            if output.status.success() {
                return Ok(());
            }
            let errors = String::from_utf8_lossy(&output.stderr).into_owned();
            Err(errors.lines().next().unwrap_or("no reason given").into())
        })
        .clone()
}

pub fn installed(program: &str) -> bool {
    let path = std::env::var("PATH").unwrap_or_default();
    let mut dirs = path.split(':').chain(["/usr/sbin", "/sbin"]);
    dirs.any(|dir| Path::new(dir).join(program).is_file())
}

pub fn try_run(program: &str, args: &[&str]) -> Result<String, String> {
    let output = Command::new(program)
        .args(args)
        .output()
        .map_err(|e| format!("{program}: {e}"))?;
    if output.status.success() {
        Ok(String::from_utf8(output.stdout).unwrap())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).into_owned())
    }
}

pub fn run(program: &str, args: &[&str]) -> String {
    try_run(program, args).unwrap_or_else(|e| panic!("{program} {args:?}: {e}"))
}

pub fn nft(rules: &str) {
    let mut child = Command::new("nft")
        .args(["-f", "-"])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(rules.as_bytes())
        .unwrap();
    assert!(child.wait().unwrap().success());
}

pub fn config(data_dir: &Path) -> NodeNetworkConfig {
    let mut ranges = vec!["10.77.0.0/24".parse().unwrap()];
    if has_ipv6() {
        ranges.push("fd77::/64".parse().unwrap());
    }
    let mut config = NodeNetworkConfig::new(data_dir, ranges);
    // The machine under the test may have plugins of its own.
    config.cni_conf_dir = data_dir.join("net.d");
    config.cni_bin_dirs = vec![data_dir.join("bin")];
    config
}

/// Starts one test function as a program of its own on the same node.
pub fn start_again(test: &str, data_dir: &Path) -> Child {
    Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test, "--nocapture"])
        .env(DATA_DIR, data_dir)
        .stdout(Stdio::null())
        .spawn()
        .unwrap()
}

pub fn started_again() -> Option<PathBuf> {
    std::env::var_os(DATA_DIR).map(PathBuf::from)
}

pub struct Node {
    data_dir: tempfile::TempDir,
    outside: PathBuf,
}

impl Node {
    fn new() -> Self {
        let data_dir = tempfile::tempdir().unwrap();
        run("mount", &["-t", "tmpfs", "none", "/run"]);
        run("ip", &["link", "set", "lo", "up"]);
        run("ip", &["netns", "add", "outside"]);
        run(
            "ip",
            &[
                "link", "add", "eth0", "type", "veth", "peer", "name", "eth0", "netns", "outside",
            ],
        );
        run("ip", &["addr", "add", "192.0.2.1/24", "dev", "eth0"]);
        run(
            "ip",
            &[
                "-n",
                "outside",
                "addr",
                "add",
                "192.0.2.2/24",
                "dev",
                "eth0",
            ],
        );
        if has_ipv6() {
            run(
                "ip",
                &["addr", "add", "2001:db8::1/64", "dev", "eth0", "nodad"],
            );
            run(
                "ip",
                &[
                    "-n",
                    "outside",
                    "addr",
                    "add",
                    "2001:db8::2/64",
                    "dev",
                    "eth0",
                    "nodad",
                ],
            );
        }
        run("ip", &["link", "set", "eth0", "up"]);
        run("ip", &["-n", "outside", "link", "set", "lo", "up"]);
        run("ip", &["-n", "outside", "link", "set", "eth0", "up"]);
        run("ip", &["route", "add", "default", "via", "192.0.2.2"]);
        if has_ipv6() {
            run(
                "ip",
                &["-6", "route", "add", "default", "via", "2001:db8::2"],
            );
        }
        let node = Self {
            data_dir,
            outside: "/run/netns/outside".into(),
        };
        wait_until("the uplink is up", || {
            run("ip", &["-o", "link", "show", "dev", "eth0"]).contains("state UP")
        });
        wait_for_addresses();
        node
    }

    pub fn has_ipv6(&self) -> bool {
        has_ipv6()
    }

    pub fn data_dir(&self) -> PathBuf {
        self.data_dir.path().to_path_buf()
    }

    pub async fn open(&self, running: &[&str]) -> NodeNetwork {
        let running: Vec<String> = running.iter().map(|s| s.to_string()).collect();
        NodeNetwork::open(config(self.data_dir.path()), &running)
            .await
            .unwrap()
    }

    pub fn own_ns(&self) -> &Path {
        Path::new("/proc/self/ns/net")
    }

    pub fn outside(&self) -> &Path {
        &self.outside
    }

    pub fn address(&self, family: Family) -> IpAddr {
        match family {
            Family::V4 => "192.0.2.1",
            Family::V6 => "2001:db8::1",
        }
        .parse()
        .unwrap()
    }

    pub fn outside_address(&self, family: Family) -> IpAddr {
        match family {
            Family::V4 => "192.0.2.2",
            Family::V6 => "2001:db8::2",
        }
        .parse()
        .unwrap()
    }

    pub fn gateway(&self, family: Family) -> IpAddr {
        match family {
            Family::V4 => "10.77.0.1",
            Family::V6 => "fd77::1",
        }
        .parse()
        .unwrap()
    }

    pub fn namespace(&self, name: &str) -> PathBuf {
        run("ip", &["netns", "add", name]);
        Path::new("/run/netns").join(name)
    }

    pub fn drop_namespace(&self, name: &str) {
        run("ip", &["netns", "del", name]);
        // The kernel takes the interfaces away a moment later.
        std::thread::sleep(Duration::from_millis(10));
    }

    /// Everything of the network of the node that a pod network could touch.
    pub fn snapshot(&self) -> String {
        let mut text = String::new();
        for command in [
            "ip -o link",
            "ip -o addr",
            "ip rule",
            "ip route show table all",
            "ip -6 route show table all",
            "ls /run/netns",
            "bridge fdb show",
            "nft list ruleset",
        ] {
            let mut words = command.split(' ');
            let program = words.next().unwrap();
            let args: Vec<&str> = words.collect();
            let output = try_run(program, &args).unwrap_or_default();
            text.push_str(&format!("$ {command}\n"));
            // Forwarding stays switched on, and a node that forwards IPv6 also
            // listens to the addresses for routers.
            let for_routers = |line: &str| {
                line.starts_with("anycast ")
                    || line.starts_with("33:33:00:00:00:02 ")
                    || line.starts_with("33:33:ff:00:00:00 ")
            };
            for line in output.lines().filter(|l| !for_routers(l)) {
                text.push_str(line);
                text.push('\n');
            }
        }
        text
    }
}

impl Node {
    pub fn assert_as(&self, before: &str, when: &str) {
        let now = self.snapshot();
        let only_in = |one: &str, other: &str| -> Vec<String> {
            let lines = one.lines().filter(|l| !other.lines().any(|o| o == *l));
            lines.map(String::from).collect()
        };
        assert!(
            now == before,
            "{when}: new: {:#?}\ngone: {:#?}",
            only_in(&now, before),
            only_in(before, &now)
        );
    }
}

pub fn wait_for_addresses() {
    wait_until("the kernel has checked its addresses", || {
        !run("ip", &["addr"]).contains("tentative")
    });
}

pub fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "waited for: {what}"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Does something in a thread that is in another network namespace. Sockets
/// that are made there stay there.
pub fn in_ns<T: Send>(ns: &Path, work: impl FnOnce() -> T + Send) -> T {
    let file = File::open(ns).unwrap();
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                rustix::thread::move_into_link_name_space(
                    file.as_fd(),
                    Some(LinkNameSpaceType::Network),
                )
                .unwrap();
                work()
            })
            .join()
            .unwrap()
    })
}

/// A server that ends when it is dropped.
pub struct Server {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Server {
    fn start(mut turn: impl FnMut() + Send + 'static) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let thread = std::thread::spawn({
            let stop = stop.clone();
            move || {
                while !stop.load(Ordering::Relaxed) {
                    turn();
                }
            }
        });
        Self {
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.thread.take().unwrap().join().unwrap();
    }
}

/// Tells every client its address as the server sees it, then repeats what
/// the client says.
pub fn serve(ns: &Path, family: Family, port: u16) -> Server {
    serve_on(in_ns(ns, || {
        TcpListener::bind((family.any(), port)).unwrap()
    }))
}

/// The same over SCTP, which looks like TCP from here.
pub fn serve_sctp(ns: &Path, family: Family, port: u16) -> Server {
    serve_on(in_ns(ns, || {
        let socket = sctp(family.any()).unwrap();
        rustix::net::bind(&socket, &SocketAddr::new(family.any(), port)).unwrap();
        rustix::net::listen(&socket, 100).unwrap();
        TcpListener::from(socket)
    }))
}

fn sctp(address: IpAddr) -> rustix::io::Result<OwnedFd> {
    socket_for(address, Some(rustix::net::ipproto::SCTP))
}

pub fn has_sctp() -> bool {
    sctp(Family::V4.any()).is_ok()
}

fn serve_on(listener: TcpListener) -> Server {
    listener.set_nonblocking(true).unwrap();
    Server::start(move || match listener.accept() {
        Ok((mut stream, from)) => {
            std::thread::spawn(move || {
                stream.set_nonblocking(false).unwrap();
                let _ = writeln!(stream, "{}", from.ip());
                let mut copy = stream.try_clone().unwrap();
                let _ = io::copy(&mut stream, &mut copy);
            });
        }
        Err(_) => std::thread::sleep(Duration::from_millis(2)),
    })
}

pub fn serve_udp(ns: &Path, family: Family, port: u16, answer: &str) -> Server {
    let socket = in_ns(ns, || UdpSocket::bind((family.any(), port)).unwrap());
    socket
        .set_read_timeout(Some(Duration::from_millis(20)))
        .unwrap();
    let answer = answer.to_string();
    Server::start(move || {
        let mut buffer = [0; 100];
        if let Ok((_, from)) = socket.recv_from(&mut buffer) {
            let _ = socket.send_to(answer.as_bytes(), from);
        }
    })
}

pub fn udp_client(family: Family) -> UdpSocket {
    UdpSocket::bind((family.any(), 0)).unwrap()
}

/// Asks a few times, as a client of a datagram service does.
pub fn ask_udp(client: &UdpSocket, address: IpAddr, port: u16) -> io::Result<String> {
    client.set_read_timeout(Some(Duration::from_millis(150)))?;
    let mut last = io::Error::other("not asked");
    for _ in 0..5 {
        let mut buffer = [0; 100];
        match client
            .send_to(b"?", (address, port))
            .and_then(|_| client.recv_from(&mut buffer))
        {
            Ok((n, _)) => return Ok(String::from_utf8_lossy(&buffer[..n]).into_owned()),
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// The address of `ns` as the server at `address` sees it.
pub fn ask(ns: &Path, address: IpAddr, port: u16) -> io::Result<String> {
    ask_from(ns, None, address, port)
}

pub fn ask_from(ns: &Path, from: Option<IpAddr>, address: IpAddr, port: u16) -> io::Result<String> {
    read_answer(
        in_ns(ns, || connect(from, address, port, PATIENCE))?,
        PATIENCE,
    )
}

/// The same with less patience, for many tries at once.
pub fn try_ask(ns: &Path, address: IpAddr, port: u16, patience: Duration) -> io::Result<String> {
    read_answer(
        in_ns(ns, || connect(None, address, port, patience))?,
        PATIENCE,
    )
}

pub fn try_ask_sctp(
    ns: &Path,
    address: IpAddr,
    port: u16,
    patience: Duration,
) -> io::Result<String> {
    let to = SocketAddr::new(address, port);
    let stream = in_ns(ns, || finish(sctp(address)?, &to, patience))?;
    read_answer(stream, PATIENCE)
}

fn read_answer(stream: TcpStream, patience: Duration) -> io::Result<String> {
    stream.set_read_timeout(Some(patience))?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line)?;
    match line.trim_end() {
        "" => Err(io::Error::other("the server said nothing")),
        address => Ok(address.to_string()),
    }
}

fn connect(
    from: Option<IpAddr>,
    address: IpAddr,
    port: u16,
    patience: Duration,
) -> io::Result<TcpStream> {
    let to = SocketAddr::new(address, port);
    let Some(from) = from else {
        return TcpStream::connect_timeout(&to, patience);
    };
    // The standard library cannot choose the address a connection comes from.
    let socket = socket_for(from, None)?;
    rustix::net::bind(&socket, &SocketAddr::new(from, 0))?;
    finish(socket, &to, patience)
}

fn socket_for(
    address: IpAddr,
    protocol: Option<rustix::net::Protocol>,
) -> rustix::io::Result<OwnedFd> {
    let family = if address.is_ipv4() {
        AddressFamily::INET
    } else {
        AddressFamily::INET6
    };
    let flags = SocketFlags::NONBLOCK | SocketFlags::CLOEXEC;
    rustix::net::socket_with(family, SocketType::STREAM, flags, protocol)
}

fn finish(socket: OwnedFd, to: &SocketAddr, patience: Duration) -> io::Result<TcpStream> {
    use rustix::event::{poll, PollFd, PollFlags, Timespec};
    match rustix::net::connect(&socket, to) {
        Ok(()) | Err(rustix::io::Errno::INPROGRESS) => {}
        Err(e) => return Err(e.into()),
    }
    let patience = Timespec::try_from(patience).unwrap();
    if poll(&mut [PollFd::new(&socket, PollFlags::OUT)], Some(&patience))? == 0 {
        return Err(io::ErrorKind::TimedOut.into());
    }
    rustix::net::sockopt::socket_error(&socket)??;
    let stream = TcpStream::from(socket);
    stream.set_nonblocking(false)?;
    Ok(stream)
}

pub struct OpenConnection(BufReader<TcpStream>);

pub fn keep_open(ns: &Path, address: IpAddr, port: u16) -> OpenConnection {
    let stream = in_ns(ns, || connect(None, address, port, PATIENCE)).unwrap();
    stream.set_read_timeout(Some(PATIENCE)).unwrap();
    let mut reader = BufReader::new(stream);
    reader.read_line(&mut String::new()).unwrap();
    OpenConnection(reader)
}

impl OpenConnection {
    pub fn still_works(mut self) {
        self.0.get_mut().write_all(b"ping").unwrap();
        let mut answer = [0; 4];
        self.0.read_exact(&mut answer).unwrap();
        assert_eq!(&answer, b"ping");
    }
}

/// Keeps every frame that reaches the interfaces of a namespace.
pub struct Sniffer(OwnedFd);

impl Sniffer {
    pub fn new(ns: &Path) -> Self {
        const EVERY_PROTOCOL: u16 = 3;
        let protocol = rustix::net::Protocol::from_raw(
            std::num::NonZeroU32::new(u32::from(EVERY_PROTOCOL.to_be())).unwrap(),
        );
        Self(in_ns(ns, || {
            rustix::net::socket_with(
                AddressFamily::PACKET,
                SocketType::RAW,
                SocketFlags::NONBLOCK | SocketFlags::CLOEXEC,
                Some(protocol),
            )
            .unwrap()
        }))
    }

    /// How many messages about a better way have come so far.
    pub fn redirects(&self) -> usize {
        std::thread::sleep(Duration::from_millis(100));
        let mut count = 0;
        let mut frame = [0u8; 2048];
        while let Ok((_, length)) = rustix::net::recv(&self.0, &mut frame, RecvFlags::empty()) {
            let frame = &frame[..length.min(2048)];
            let ipv4 = frame.get(12..14) == Some(&[0x08, 0x00])
                && frame.get(23) == Some(&1)
                && frame.get(34) == Some(&5);
            let ipv6 = frame.get(12..14) == Some(&[0x86, 0xdd])
                && frame.get(20) == Some(&58)
                && frame.get(54) == Some(&137);
            count += usize::from(ipv4 || ipv6);
        }
        count
    }

    /// How many TCP frames from or to this port have come so far.
    pub fn frames_with_port(&self, port: u16) -> usize {
        std::thread::sleep(Duration::from_millis(100));
        let mut count = 0;
        let mut frame = [0u8; 2048];
        while let Ok((_, length)) = rustix::net::recv(&self.0, &mut frame, RecvFlags::empty()) {
            let frame = &frame[..length.min(2048)];
            let tcp = match frame.get(12..14) {
                Some([0x08, 0x00]) if frame.get(23) == Some(&6) => 34,
                Some([0x86, 0xdd]) if frame.get(20) == Some(&6) => 54,
                _ => continue,
            };
            let at = |n: usize| match frame.get(n..n + 2) {
                Some(b) => u16::from_be_bytes([b[0], b[1]]),
                None => 0,
            };
            if at(tcp) == port || at(tcp + 2) == port {
                count += 1;
            }
        }
        count
    }
}

/// Counts at the node, behind the filter of the bridge, what comes from pods.
pub struct Counter(&'static str);

impl Counter {
    /// `what` is a match of nftables, `tcp dport 80`.
    pub fn new(name: &'static str, what: &str) -> Self {
        nft(&format!(
            "table inet {name} {{\n chain c {{\n type filter hook prerouting priority -400;\n iifname \"cave0\" {what} counter\n }}\n}}\n"
        ));
        Self(name)
    }

    pub fn count(&self) -> u64 {
        let rules = run("nft", &["list", "table", "inet", self.0]);
        let mut words = rules.split_whitespace().skip_while(|w| *w != "packets");
        words.nth(1).unwrap().parse().unwrap()
    }
}

impl Drop for Counter {
    fn drop(&mut self) {
        let _ = try_run("nft", &["delete", "table", "inet", self.0]);
    }
}

/// Sends one ICMPv6 message by hand, as only a neighbour can (hop limit 255).
pub fn send_icmpv6(ns: &Path, to: Ipv6Addr, message: &[u8]) {
    use rustix::net::{ipproto, sockopt};
    in_ns(ns, || {
        let socket =
            rustix::net::socket(AddressFamily::INET6, SocketType::RAW, Some(ipproto::ICMPV6))
                .unwrap();
        sockopt::set_ipv6_unicast_hops(&socket, Some(255)).unwrap();
        sockopt::set_ipv6_multicast_hops(&socket, 255).unwrap();
        let index = std::fs::read_to_string("/proc/thread-self/net/if_inet6").unwrap();
        let index = index.lines().find(|l| l.ends_with(" eth0")).unwrap();
        let scope = u32::from_str_radix(index.split_whitespace().nth(1).unwrap(), 16).unwrap();
        let to = std::net::SocketAddrV6::new(to, 0, 0, scope);
        let flags = rustix::net::SendFlags::empty();
        rustix::net::sendto(&socket, message, flags, &to).unwrap();
    });
}

/// Reads and forgets everything it is sent.
pub fn sink(ns: &Path, family: Family, port: u16) -> Server {
    let listener = in_ns(ns, || TcpListener::bind((family.any(), port)).unwrap());
    listener.set_nonblocking(true).unwrap();
    Server::start(move || match listener.accept() {
        Ok((mut stream, _)) => {
            stream.set_nonblocking(false).unwrap();
            let mut buffer = vec![0; 1 << 18];
            while stream.read(&mut buffer).is_ok_and(|n| n > 0) {}
        }
        Err(_) => std::thread::sleep(Duration::from_millis(2)),
    })
}

/// Gbit/s over one connection for a second.
pub fn throughput(ns: &Path, address: IpAddr, port: u16) -> f64 {
    let mut stream = in_ns(ns, || connect(None, address, port, PATIENCE)).unwrap();
    let block = vec![0u8; 1 << 18];
    let start = Instant::now();
    let mut sent = 0usize;
    while start.elapsed() < Duration::from_secs(1) {
        stream.write_all(&block).unwrap();
        sent += block.len();
    }
    sent as f64 * 8.0 / 1e9 / start.elapsed().as_secs_f64()
}
