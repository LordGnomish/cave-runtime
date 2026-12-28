# The network of the pods of a node

The module `cave_net::pod_network` gives a pod its network: an address, a way
to the other pods of the node, to the node and out to the internet, and ports
of the node that lead to the pod. This page says what a node needs, what works
and what does not work yet.

`cave-runtime --run-pods` gives every pod its network with it
([One computer](runbook/06-one-computer.md)), and tells it of policies and other
nodes. The rest of `cave-net` (what
`/api/net/policies` and `/api/net/services` store, flows, the Cilium port) is a
model in memory and changes nothing on the node.

## What a node needs

- Linux 5.2 or later with bridges, veth pairs and nftables with NAT, both for
  routed packets (`inet`) and for bridged frames (`bridge`). Tested on 6.8,
  6.18 and 7.4.
- The programs `ip` and `bridge` (package `iproute2`) and `nft` (package
  `nftables`). With CNI plugins only `ip` is needed, and what the plugins need.
- Tested with `nft` 1.0.9 and 1.1.7, `conntrack` 1.4.8 and 1.4.9, and the CNI
  plugins 1.10.0. An earlier form of the rules was loaded with `nft` 1.0.2,
  1.0.6 and 1.1.3 as well. `nft` 0.9.8 ends with a crash when a policy names a
  port, so take a later one where there are policies.
- `conntrack` (package `conntrack`) makes the node forget the flows of a pod
  that goes, and lead the clients of a mapped UDP port to the pod that has it
  now. A node starts without the program, and pods come and go also when it
  fails; `warnings` says so. Install it where there are policies or mapped UDP
  ports.
- Root, or `CAP_NET_ADMIN` and `CAP_SYS_ADMIN`.
- A range of addresses for the pods that no other network of the node uses. An
  overlap is refused at the start.

## How it is used

```rust
let config = NodeNetworkConfig::new(
    "/var/lib/cave/network",
    vec!["10.42.0.0/24".parse()?, "fd42::/64".parse()?],
);
// The container ids that the container runtime says are running.
let network = NodeNetwork::open(config, &running).await?;

let mut pod = Pod::new(&container_id, "default", "web", &uid);
pod.ports.push(PortMapping {
    host_ip: None,
    host_port: 8080,
    container_port: 80,
    protocol: PortProtocol::Tcp,
});
let attachment = network.attach(&pod, &netns_path).await?;
let pod_ips = attachment.pod_ips();

network.detach(&container_id).await?;
```

- The container runtime makes the network namespace first and removes it after
  `detach`. The key is the id of the sandbox. A sandbox that is made anew has a
  new id and gets a new address.
- `attach` can be called again. It answers the same, repairs a wire that is
  broken and brings the ports up to date. When it fails, nothing is left of a
  pod that was not attached before.
- Calls for one pod are done in the order they were made, also when nobody
  waits for the first one any more.
- `detach` can be called again, for an unknown pod, and when the namespace is
  gone. When it fails, the address stays taken; call it again.
- `open` removes everything an earlier run left that is not in `running`.
  `retain` does the same later on. When one pod cannot be removed, it goes on
  with the others and answers with the first error.
- `repair` brings back the bridge, the settings of the kernel and the rules,
  for example after `nft flush ruleset`, and connects the pods again when
  somebody has deleted the bridge. A pod that has lost its own interface is
  named by `warnings`; `attach` gives it a new one.
- `warnings` says in plain sentences what an operator should know.
- `NetState::connect(network)` of `cave-net` makes `GET /api/net/pods` list the
  pods; until then it answers 503.
- `remove` takes the bridge and the rules away when no pod is attached.

## What is on the node

| What | Name |
| --- | --- |
| Bridge, with the first address of each range | `cave0` |
| Interface to a pod: the IPv4 address in hexadecimal | `cave0p0a2a0002` |
| Rules for port mappings, masquerading and policies | table `inet cave0_pods` |
| Rules for what a pod may send | table `bridge cave0_pods` |
| Addresses and what is attached | `pod-network.json` in the data folder |
| Tunnel to nodes behind a router | `cave0x` |
| Encrypted way to all other nodes, with `encrypt` | `cave0w` |
| The private key for that, for nobody but root | `wireguard.key` in the data folder |
| Routes to other nodes | `proto 201`, with a metric that follows from the name of the bridge |
| The last state of the cluster | `policies.json`, `nodes.json` there |
| What the programs are told, while they run | a folder in `/run/cave-net` |

Interfaces, routes and tables of others are not touched. These settings of the
kernel are changed and stay changed after `remove`, because others may have
come to need them:

- `net.ipv4.ip_forward`, and `net.ipv6.conf.all.forwarding` with an IPv6 range,
  are set to 1. **From then on the node forwards packets between all its
  networks**, not only for pods, unless its firewall says otherwise.
- With an IPv6 range, `accept_ra` goes from 1 to 2 on the interfaces that have
  1, so that the node keeps the route its router gave it.

### Addresses

The file is written before a pod hears of its address, so a restart gives
nobody's address away. An address is free only when `detach` is finished, and
an address that was just freed is mostly not the next one to be used again.
When the range is used up, `attach` says so. The range can be changed when no
pod is left that has an address of the old one. While pods run, a new range is
taken only when it has all their addresses and the same first one, which is
their gateway. If the file is damaged, `open` refuses to go on and leaves it as
it is. One process at a time can have the folder, and the bridge belongs to one
folder: a second program with another folder is refused. When a folder is gone
for good, the error says how to take its bridge away. A second network on the
same node needs a folder, a bridge and a range of its own.

When the disk is full, rules are still changed, policies and nodes still count,
and nothing leads to a pod that goes any more; its address is free when there is
room again. `warnings` names the files that are out of date.

### Between pods

A pod reaches only the node, and the node passes on what is for another pod. So
the rules for routed packets see everything pods send each other, and no pod
gets frames of others, not even broadcasts. A pod can only send from the
addresses it was given.

### Network policies

`apply_policies` takes the state of the cluster: the namespaces and pods with
their labels, and the policies of `networking.k8s.io/v1`. The parts have the
shape of the objects of Kubernetes. `follow_policies` does it for every state
that a `PolicySource` tells; whoever watches the API server is that source.

```rust
let problems = network.apply_policies(state).await?;
let verdict = network.check(connection).await?;
```

- Everything of the API is kept: ingress and egress, `podSelector`,
  `namespaceSelector`, `ipBlock` with `except`, ports by number, by name and
  with `endPort`, TCP, UDP and SCTP.
- A change is loaded in one step. At no moment is a pod open that has been
  closed before and after, or the other way round.
- The node reaches its pods whatever a policy says, so probes work. What a pod
  sends to the node is egress like any other; a pod with policies for egress
  needs a rule for the DNS server it uses.
- Policies see the pod behind a mapped port or a service, and the true client.
- Connections that are open when a policy changes go on. They end when the
  pod at their other end goes: on its own node at once, on the others as soon
  as they are told a state in which its address is that of another pod or of
  none.
- The state is kept in `policies.json`. After a restart the policies are there
  before the API server has been asked. A pod that is attached before the state
  names it is closed where its namespace has policies.
- What makes no sense in a policy lets nothing through, and is in the answer of
  `apply_policies`.
- Until the first state is told, and for pods of CNI plugins, nothing is
  filtered.

`POST /api/net/check` answers from the rules that are loaded on the node, for
each family of addresses. For a pod of another node it knows one half.

With 100 pods and 50 policies a change took 45 ms on a machine with four cores,
and the throughput of one connection was the same with and without policies
(about 16 Gbit/s).

### Several nodes

`apply_nodes` takes the nodes of the cluster with their pod ranges
(`spec.podCIDRs`) and addresses, and makes the way to their pods.
`follow_nodes` does it for everything that a `NodeSource` tells.

- Pods reach pods of other nodes with their own addresses, IPv4 and IPv6.
- To a node that shares a network with this one leads a route. To a node behind
  a router leads a VXLAN tunnel, since the router does not know the ranges of
  the pods. `tunnel` in the settings can ask for the tunnel always or never.
- Nothing is learned over the tunnel. Its hardware addresses follow from the
  pod ranges, so the nodes need not tell them to each other. It uses UDP port
  8474 (`tunnel_port`), which has to be open between the nodes and the same on
  all of them. Packets for it are taken from known nodes only.
- The port of the tunnel is for the nodes. What a pod sends to that UDP port,
  or a service leads there, goes to pods and not to other nodes or outside,
  also on a node without a tunnel. A service outside the cluster on UDP 8474
  needs another `tunnel_port`. Clients outside may have that port themselves.
- **Neither the tunnel nor a route encrypts.** Who can read the network between the nodes
  can read what pods send each other. Without `encrypt` that network
  has to be a trusted one also for who can send there: the nodes know each
  other by their addresses and nothing else.
- A pod that sends more than fits through the tunnel is told so by its own node
  and sends less, so the MTU of the pods stays that of the network.
- A node that cannot be used is named in the answer: its range overlaps with
  another one or with a network of this node, somebody else has a route to it,
  the tunnel cannot be made, or there is no way. The others
  are reached all the same, and a route of somebody else is not touched.
- The routes stay while a node is away, and go when it leaves the cluster. The
  nodes are kept in `nodes.json`, so a restart changes nothing.
- The range of a node comes with the settings, as `podCIDRs` of its own node
  object. When the cluster says something else later, the answer says so.

On one machine with four cores, one connection moved about 14 Gbit/s between
nodes over a route and 5 Gbit/s through the tunnel.

### Encryption between nodes

With `encrypt` in the settings, what goes to the pods of other nodes is
encrypted by the WireGuard of the kernel. Why it is made like this is in
[ADR-RUNTIME-POD-ENCRYPTION-001](adr/ADR-RUNTIME-POD-ENCRYPTION-001.md).

- It needs WireGuard in the kernel (Linux 5.6 or later) and the program `wg`
  (package `wireguard-tools`), and UDP port 8475 (`encryption_port`) open
  between the nodes.
- Each node makes its own key when it needs one. The private one stays in
  `wireguard.key`. `public_key` gives the other one, which the other nodes have
  to be told as `public_key` of `NodeInfo`. Nothing does that by itself yet, and
  `cave-runtime` has no setting for `encrypt`.
- Every other node is reached like that, near or far, and `tunnel` does not
  count. A node may send from its own pod ranges only.
- What is for the pods of another node goes out encrypted or not at all. A node
  without a key, or with that of another one, is named in the answer, and there
  is no way to its pods. The same is true where `wg` or the kernel cannot do it.
  A way that works is not given up when something fails later.
- It is switched on or off on every node. Until all have done it and know the
  keys, pods of different nodes do not reach each other. A node that does not
  encrypt says so when it is told the key of one that does. What its pods send
  is in clear, and the other node does not take it.
- A node knows which ranges are those of other nodes once it has been told of
  them, and after a restart from `nodes.json`. Before the first time it treats
  such an address like any other outside.
- For a new key, delete the file and open the network again. The others do not
  reach the pods of this node until they know the new one.
- Not encrypted: what goes to the address of a node, also from a pod or from a
  pod with `hostNetwork`, and what stays on one node.
- The key exchange is X25519 alone. Who records the packets could read them
  later with a computer that solves such curves.

### To the outside and from there

Pods appear outside with the address of the node; `no_masquerade_to` names
networks that see the address of the pod. The MTU is that of the interface with
the default route, unless `mtu` is set.

A mapped port works from outside, from the node, from other pods and from the
pod itself. The pod sees the true address of the client. A mapped port goes
before a program on the node that listens on the same port.

A port that is not mapped is not closed to the outside: a machine that has a
route to the pod range by way of this node reaches every port of a pod.

### Next to a firewall

A packet has to pass the rules of everybody. When another program drops
forwarded packets by default, as Docker does, rules of ours cannot let them
through. Then pods do not reach the outside, mapped ports are not reached from
there, and pods do not reach each other either. `warnings` names such a chain if
it is in nftables, which includes `iptables-nft`; it does not see rules of
`iptables-legacy`. The operator lets the bridge through, for example with
Docker:

```bash
iptables -I DOCKER-USER -i cave0 -j ACCEPT
iptables -I DOCKER-USER -o cave0 -m conntrack \
  --ctstate RELATED,ESTABLISHED,DNAT -j ACCEPT
```

A firewall that drops incoming packets has to accept `cave0` as well if pods
are to reach services of the node.

## CNI plugins

`cave-runtime --run-pods` does not look for them: its pods are always on the
bridge. This is for a program that leaves `cni_conf_dir` as it is.

When there is configuration in `/etc/cni/net.d`, new pods get their network from
the [CNI](https://github.com/containernetworking/cni) plugins it names, in
`/opt/cni/bin`, and there is no bridge of ours.

- The first usable file by name counts (`.conflist`, `.conf`, `.json`). Files
  before it that cannot be read are named by `warnings`. When there are files
  and none is usable, `open` fails; it does not fall back to the bridge.
- The folder is read once, in `open`. After a change, restart the program. When
  plugins have come since the last start, the bridge and its rules go.
- Pods that run on the bridge then stay there until they are detached. While
  there are some, `attach` refuses a pod to which the plugins give an address of
  the pod range of the node, and says which pods hold it.
- A plugin that takes longer than `program_timeout` is ended with everything it
  has started.
- A pod stays with what it was attached by. The plugins get the configuration
  of the time of `attach` when the pod goes, also when the file has changed.
- Versions 0.1.0 to 1.1.0 of the protocol. Plugins that ask for them get
  `portMappings` and `ipRanges` (the pod range of the node).
- When the ports of a pod change, the plugins attach it anew, and it may get
  another address. `warnings` names pods that ask for ports of the node when no
  plugin takes `portMappings`.
- Plugins that do not answer hold up `open` for one `program_timeout`, not for
  one for each pod. The pods they did not take down stay in the list as
  detaching; `retain` and `detach` try them again.
- `CHECK`, `STATUS` and `GC` are not called, and there is one network for each
  pod.

## Why programs and not a library

`ip`, `bridge` and `nft` are run as programs of their own:

- Rules of nftables need `nft` in any case: the libraries for them are written
  in C or need unsafe code, and
  [ADR-RUNTIME-SANDBOX-NO-FFI-001](adr/ADR-RUNTIME-SANDBOX-NO-FFI-001-no-unsafe-kernel-out-of-process-policy.md)
  leaves both out.
- With `rtnetlink` for the rest there would be two ways to do things, and more
  dependencies. `ip` does many steps in one go, and what it says when something
  fails is what an operator knows from the command line.
- Attaching a hundred pods at the same time took between one and two seconds on
  a machine with four cores.

Every program that changes something reads what to do from a file that it keeps
locked. If this process is killed, the next one waits for such a program to end
before it cleans up.

## What does not work yet

- **More than 1023 pods.** A bridge of Linux has no more ports; `attach` then
  fails with what `ip` says (`Exchange full`).
- **Keys of the nodes in the cluster.** With `encrypt`, somebody has to tell
  each node the keys of the others.
- **Finding out what the cluster looks like.** Somebody has to tell the nodes,
  pods and policies, as `cave-runtime` does; there is no watch of the API server
  in the module.
- **Services.** No cluster addresses and no node ports of services; no DNS.
- **Mapped ports on `localhost`.** From the node, use one of its addresses. A
  mapping that asks for a loopback address is refused.
- **Bandwidth limits**, and more than one interface for each pod.
- Pods on the network of the node (`hostNetwork`) are not for `attach`; it
  refuses the namespace of the node.

## Tests

```bash
cargo test -p cave-net --test pod_network
```

Each test makes a node of its own out of network namespaces, so it does not
touch the network of the machine. It runs as root, and as an ordinary user
where the kernel lets users make namespaces. A test that the machine does not
allow prints one line with the reason; look for `left out`. With
`CAVE_NET_TEST_ALL=1` such a line is a failure, for a machine that is meant to
run all of them. It needs `iproute2`, `nftables`, `conntrack`, `iptables`,
`util-linux`, the CNI plugins in `/opt/cni/bin` or `/usr/lib/cni`, and a kernel
with IPv6.
