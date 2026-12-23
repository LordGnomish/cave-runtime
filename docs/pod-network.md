# The network of the pods of a node

The module `cave_net::pod_network` gives a pod its network: an address, a way
to the other pods of the node, to the node and out to the internet, and ports
of the node that lead to the pod. This page says what a node needs, what works
and what does not work yet.

The kubelet does not call the module yet. The rest of `cave-net` (policies,
services, flows, the Cilium port) is a model in memory and changes nothing on
the node.

## What a node needs

- Linux 5.2 or later with bridges, veth pairs and nftables with NAT, both for
  routed packets (`inet`) and for bridged frames (`bridge`). Tested on 6.8 and
  6.18.
- The programs `ip` and `bridge` (package `iproute2`) and `nft` (package
  `nftables`). With CNI plugins only `ip` is needed, and what the plugins need.
- Tested with `nft` 1.0.9. An earlier form of the rules was loaded with 0.9.8,
  1.0.2, 1.0.6, 1.1.3 and 1.1.7 as well.
- `conntrack` (package `conntrack`) is optional. Without it, a client that goes
  on sending datagrams to a mapped UDP port is not led to a pod that takes the
  place of another; `warnings` says so.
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
| Rules for port mappings and masquerading | table `inet cave0_pods` |
| Rules for what a pod may send | table `bridge cave0_pods` |
| Addresses and what is attached | `pod-network.json` in the data folder |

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
for good, the error says how to take its bridge away.

### Between pods

Pods reach each other directly over the bridge. The bridge knows the one
hardware address of each pod and learns no others, so a pod gets the frames for
itself and broadcasts, not what others send each other. A pod can only send
from the addresses it was given.

### To the outside and from there

Pods appear outside with the address of the node; `no_masquerade_to` names
networks that see the address of the pod. The MTU is that of the interface with
the default route, unless `mtu` is set.

A mapped port works from outside, from the node, from other pods and from the
pod itself. From outside, the pod sees the true address of the client; a pod of
the same node appears as the gateway. A mapped port goes before a program on the
node that listens on the same port.

A port that is not mapped is not closed to the outside: a machine that has a
route to the pod range by way of this node reaches every port of a pod.

### Next to a firewall

A packet has to pass the rules of everybody. When another program drops
forwarded packets by default, as Docker does, rules of ours cannot let them
through. Then pods do not reach the outside, mapped ports are not reached from
there, and with the kernel module `br_netfilter`, which Docker loads, pods do
not reach each other either. `warnings` names such a chain if it is in nftables,
which includes `iptables-nft`; it does not see rules of `iptables-legacy`. The
operator lets the bridge through, for example with Docker:

```bash
iptables -I DOCKER-USER -i cave0 -j ACCEPT
iptables -I DOCKER-USER -o cave0 -m conntrack \
  --ctstate RELATED,ESTABLISHED,DNAT -j ACCEPT
```

A firewall that drops incoming packets has to accept `cave0` as well if pods
are to reach services of the node.

## CNI plugins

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
- **Several nodes.** A pod reaches pods of its own node only. The way to the
  ranges of other nodes (routes or a tunnel) is missing.
- **Network policies.** Nothing is filtered between pods.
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
