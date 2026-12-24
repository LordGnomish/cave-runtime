# Services and their names

A pod says `wget http://web` and reaches one of the pods behind the service
`web`. Two parts of a node make that work:

| Part | Module | What it does |
| --- | --- | --- |
| Names | `cave_dns::cluster` | `web.shop.svc.cluster.local` becomes the address of the service |
| Addresses | `cave_kube_proxy::service_rules` | a connection to that address goes to one of its endpoints |

`cave-runtime` does not start them yet. The other modules of `cave-dns` are a
DNS server with plugins, and `cave_dns::cluster` does not use them. The other
modules of `cave-kube-proxy` work in memory and change nothing on the node.

## What a node needs

- Linux with nftables and NAT for routed packets (`inet`). Tested on 6.8 and
  6.18.
- The program `nft` (package `nftables`, tested with 1.0.9).
- `conntrack` (package `conntrack`) is optional. Without it, a client that goes
  on sending datagrams to a service is not led to a new endpoint when the old
  one is gone. A warning says so.
- Root, or `CAP_NET_ADMIN`, for the addresses. The names need
  `CAP_NET_BIND_SERVICE` for port 53 and nothing else.
- `net.ipv4.ip_forward`, and `net.ipv6.conf.all.forwarding` for IPv6. The
  network of the pods (`docs/pod-network.md`) sets both.
- A way to the addresses of services for programs on the node itself: the
  default route will do. Without one, the node gives up before any rule is
  asked. Pods do not need this.
- A pod network that brings the answers of a pod back over the node, also when
  the client is on the same bridge. That of `cave-net` does.

## What each part may ask the apiserver

`rights()` in both modules returns this as rules of RBAC:

| Part | `list` and `watch`, in all namespaces |
| --- | --- |
| Names | `namespaces`, `services`, `endpointslices` (`discovery.k8s.io`) |
| Addresses | `nodes`, `services`, `endpointslices` (`discovery.k8s.io`) |

Nothing is written to the cluster.

## How they are used

```rust
use cave_dns::cluster::{self, ClusterDnsConfig};
use cave_kube_proxy::service_rules::{self, ServiceRulesConfig};

let mut names = ClusterDnsConfig::new(vec!["10.42.0.1:53".parse()?]);
names.http_listen = Some("127.0.0.1:8181".parse()?);

let mut rules = ServiceRulesConfig::new("node-a");
rules.pod_ranges = vec!["10.42.0.0/16".parse()?];

tokio::try_join!(
    async { cluster::run(client.clone(), names, stop_names).await.map_err(Error::from) },
    async { service_rules::run(client, rules, stop_rules).await.map_err(Error::from) },
)?;
```

- `stop` is any future. When it is done, the part ends.
- A part that ends without that returns an error. `try_join!` then ends the other
  one, too. If names are to go on without addresses, or the other way round, start
  them as two tasks and start again the one that ended.
- Both say over HTTP whether they are ready (`/ready`) and alive (`/health`),
  when `http_listen` is set. They are ready when they have known everything
  once. The rules have to be loaded as well.
- When the apiserver is away, both go on with what they know and catch up
  within some seconds after it is back.

A pod finds the names through its `/etc/resolv.conf`. The kubelet writes it when
`cluster_dns` is set:

```text
nameserver 10.42.0.1
search shop.svc.cluster.local svc.cluster.local cluster.local
options ndots:5
```

The address is one that the server listens on, or that of a service in front of
it.

## Names

The records are those of
[Kubernetes DNS-Based Service Discovery](https://github.com/kubernetes/dns/blob/master/docs/specification.md)
1.1.0:

- A and AAAA for services, for the endpoints of headless services, and for
  single endpoints by host name (or by address: `198-51-100-3.pets.shop.svc`);
- SRV for ports with a name, with the addresses in the same answer;
- PTR for the addresses of services and endpoints;
- CNAME for services of the type `ExternalName`, with what the other name leads
  to;
- TXT for `dns-version`;
- names of pods by their address (`198-51-100-3.shop.pod`) when
  `pods_by_address` is on. It is not checked that there is such a pod.

An endpoint that is not ready has no name, unless the service says
`publishNotReadyAddresses`. Answers hold for 5 seconds.

The search list makes several questions out of one, so "no" has to be quick and
right: a name that does not exist gets NXDOMAIN, and a name without a record of
the type an empty answer. Both come with a SOA that says for how long that
holds. Until everything is known, the answer is a failure and not a "no".

### Where the answers differ from CoreDNS

The tests compare the answers with those of CoreDNS 1.14.3. The differences:

- A name that has only records of another type gets an empty answer
  (RFC 2308). CoreDNS says NXDOMAIN for some of them.
- An `ExternalName` is a CNAME for every type of question (RFC 1034), and when
  the other name does not exist the answer says so.
- Pods have no SRV records.
- Ports and protocols need their underscore: `_http._tcp.web`.

### Other names

Everything else goes to the name servers in `/etc/resolv.conf` of the node, which
is read again when it changes. Each server has 1.5 seconds. One that is silent is
asked last for a while. An answer that was cut is asked for again over TCP.
Answers are kept for as long as they say, at most an hour, and at most 10,000 of
them. A server that does not know EDNS is asked without it.

The server does not ask itself. But it cannot see a circle over another program:
if `/etc/resolv.conf` names a resolver of the node that asks this server for
everything, give the servers of the network in `upstream`.

### Limits

A client is an address. It can have 40 of 200 connections, and 64 of 256
questions that wait for a name server outside. Over IPv6 all addresses of a
network of 64 bits together can have twice as much. A connection has 10 seconds for the
next question, and it ends when the client leaves more than 4 MB of answers lying.
All of this can be changed in `limits`. Every connection and every question that
waits is an open file of the process: allow it more files than that, and more than
the usual 1024 before you raise the limits. Answers over UDP have at most 1232 bytes;
what does not fit comes over TCP.

Whoever reaches the server can ask it. Listen on addresses of the cluster and not
on `0.0.0.0`.

## Addresses

What each kind of service does is what kube-proxy 1.36 does:

| Reached at | From |
| --- | --- |
| ClusterIP | pods, the node, and others who have a route |
| Node port, on every address of the node but the loopback ones | everywhere |
| `externalIPs` and the addresses of a load balancer | everywhere |

- TCP, UDP and SCTP, IPv4 and IPv6, several ports.
- `sessionAffinity: ClientIP` with its time. Clients stay with their endpoint
  also over a restart of the program.
- `externalTrafficPolicy: Local`: only endpoints of this node, and they see the
  address of the client. Pods and the node itself reach all endpoints; for that
  `pod_ranges` has to be set.
- `internalTrafficPolicy: Local`.
- Hints for zones and nodes. The zone is the label
  `topology.kubernetes.io/zone` of the node.
- When no endpoint is ready, those that are ending and still work get the
  traffic.
- `loadBalancerSourceRanges`, for the addresses of the load balancer.
- `healthCheckNodePort`: 200 with the number of endpoints on this node, or 503.
- A service without any endpoint is refused at once, and so is a port of a
  ClusterIP that the service does not have. When a policy is node-local and the
  only endpoints are on other nodes, there is silence, as with kube-proxy.
- A pod can reach itself through its service.

A ClusterIP belongs to its service. When another service names it in `externalIPs`,
that is left out, and when two services ask for the same outside address or node
port, the first one by name has it. A warning says so.

Limits: 500 endpoints of a service, and 4000 of all, can have session affinity;
above that the service goes on without. A service whose rules `nft` does not take
is left out, an error names it, and the others work. It is tried again when it
changes and every 10 seconds.

The health ports have at most 200 sockets (`health_sockets`). A port is one
socket, or one for each address of the node in `node_port_addresses`. The services
of one namespace have at most half of them, and at a start every namespace gets
its first port before one gets a second. Ports that are open stay so, and a
warning names the others.

A client, which is an address or a network of 64 bits of IPv6, can have 200
connections to all health ports together, and all clients 400. When there are
more, the oldest of the client that has the most ends. A connection has 5 seconds
for its question. Every socket and every connection is an open file, so the process
needs some 600 besides its own.

### What is on the node

One table of nftables, `inet cave_services`. Nothing outside of it is touched.
Look at it with `nft list table inet cave_services`; the names of the chains say
which service they are for.

| Chain | Hook and priority | Next to it |
| --- | --- | --- |
| `check_prerouting`, `check_output` | filter, -110 | before every change of an address |
| `nat_prerouting`, `nat_output` | nat, -105 | before `dstnat` (-100), where the pod network maps ports |
| `nat_postrouting` | nat, 95 | before `srcnat` (100), where the pod network masquerades |

The first rule that changes an address counts, so a node port goes before a
mapped port with the same number. The bit `0x4000` of the packet mark means "leave
with the address of the node", as with kube-proxy; it is gone when the packet
leaves.

Every change is one transaction and touches only what is different, also after a
restart. Open connections stay with their endpoint. Every 10 seconds the program looks
whether its chains are still what they were and loads everything again if not,
for example after `nft flush ruleset`.

The table stays when the program stops, so services go on working over a
restart. `clean_up` removes it, and so does a stop with `remove_at_stop`. A lock
(`/run/cave-services.lock`) keeps a second program from changing the same table.

Tried on a machine with four cores, with three endpoints for each service: with
1,000 services a restart takes half a second, with 5,000 it takes 13 seconds, and
one change less than half a second with both. The time of a start grows faster
than the number of services; more than 5,000 are not tried.

### Next to a firewall

A packet has to pass the rules of everybody. A firewall that drops forwarded
packets, as Docker does by default, has to let the traffic of services through.
`docs/pod-network.md` shows how. Do not run
kube-proxy on the same node.

## Why a program and not a library

`nft` is run as a program of its own, with the rules on its standard input. The
libraries for nftables are written in C or need unsafe code, and
[ADR-RUNTIME-SANDBOX-NO-FFI-001](adr/ADR-RUNTIME-SANDBOX-NO-FFI-001-no-unsafe-kernel-out-of-process-policy.md)
leaves both out.

## What does not work yet

- **Wiring.** `cave-runtime` starts neither part.
- **Endpoints.** Both parts read EndpointSlices. Somebody has to make them from
  services and pods.
- **Node ports on `localhost`.** From the node, use one of its other addresses.
- **DNS over TLS or HTTPS, and signatures** for the names of the cluster.
- **Names of pods that are checked** against the pods there are (`verified` in
  CoreDNS), and zone transfers.
- **A health answer for load balancers about the node as a whole**, as port
  10256 of kube-proxy gives it.
- **Metrics.**

## Tests

```bash
cargo test -p cave-dns --test cluster_dns
cargo test -p cave-kube-proxy --test service_rules
```

The rules are tested on nodes made of network namespaces, which needs root and
does not touch the network of the machine. Some tests run the released
kube-apiserver, etcd and CoreDNS. They are fetched into `target/test-programs`,
or taken from the folder in `CAVE_TEST_PROGRAMS`; with `CI` set nothing is
fetched. A test that the machine does not allow prints one line that starts with
`LEFT OUT`.
