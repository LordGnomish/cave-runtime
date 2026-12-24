# Pods

A pod that is given to a node runs there: its containers are started, looked
after, and gone with everything they used when the pod is deleted. This page
says what a node needs for that, what works, and what does not work yet.

The code is `cave_kubelet::node` in `crates/compute/cave-kubelet`. The behaviour
is that of the kubelet of Kubernetes 1.36. `cave-runtime --run-pods` starts it
together with everything else ([One computer](runbook/06-one-computer.md)). The
program `cave-kubelet` of that crate is the kubelet alone.

## What a node needs

- Everything in [What a computer needs](containers.md#what-a-computer-needs).
  Where no container can run the kubelet starts all the same, and the node is
  not ready and says why.
- An apiserver, and a user for the node: `system:node:<name>` in the group
  `system:nodes`. What Kubernetes allows such a user is enough.
- A network for the pods, if they should reach each other. Without one a pod has
  a loopback interface and nothing else, and no address. The node then has the
  condition `NetworkUnavailable`. Ports of the node (`hostPort`) need a network
  too.

## Trying it out

```bash
cargo build -p cave-kubelet
sudo target/debug/cave-kubelet --kubeconfig node.kubeconfig --name n1 \
      --root /var/tmp/cave-node --listen 192.0.2.10:10250 --client-ca ca.crt
```

A pod with `nodeName: n1` runs a moment later, and `kubectl get pod`,
`kubectl describe pod` and `kubectl logs` show it.

## What works

- **The pod**: containers that share network, IPC and host name, with
  `shareProcessNamespace` the processes too; `hostNetwork`, `hostPID` and
  `hostIPC`; `hostname`, `subdomain`, `hostAliases`, `dnsPolicy` and
  `dnsConfig`; the sysctls Kubernetes calls safe; a cgroup by the QoS class with
  the limits of the pod.
- **Its life**: images by policy and with pull secrets, init containers,
  sidecars, restart policies of the pod and of a container, the pauses between
  restarts, `postStart` and `preStop`, grace periods, `activeDeadlineSeconds`,
  a new image for a pod that runs.
- **Probes** for start, readiness and life with a command, HTTP, HTTPS, TCP and
  gRPC. They go to the address of the pod. If it has none they are made inside
  of its network.
- **Volumes**: `emptyDir`, also in memory; `hostPath` with its types;
  `configMap`, `secret`, `downwardAPI` and `projected` with tokens for the
  service account; `subPath` and `subPathExpr`; `fsGroup`. What is mounted
  follows its source without a restart, except for `subPath`, as in Kubernetes.
- **What is said**: phase, conditions, the state and the reason of each
  container, events. What others wrote into the status stays.
- **The node**: what it has, measured; its conditions; its lease. A pod that asks
  for more than is left is refused (`OutOfcpu`).
- **The port** (HTTPS) with `/containerLogs`, `/pods`, `/stats/summary` and
  `/healthz`. The apiserver says who somebody is (`TokenReview`, or a certificate
  of the client CA) and what they may (`SubjectAccessReview`, on `nodes/proxy`,
  `nodes/stats` and so on). Without an answer nobody may anything.
- **An apiserver that is away**: pods go on and are restarted with what is known.
  What there is to say is said later.
- **A restart of the kubelet**: the containers go on and are found again.
- **Cleaning up**: one dead container of each is kept with its log. Images are
  removed when the disk is 85 % full, those that were not used for the longest
  time first, until it is 80 %.

## What does not work yet

- `kubectl exec`, `attach` and `port-forward`: the port answers 501. Containers
  have no terminal and no input; `tty` and `stdin` have no effect.
- Other volumes, such as `persistentVolumeClaim`: the pod waits, and an event
  names the volume. So it is with `volumeDevices` and `recursiveReadOnly`.
- User namespaces (`hostUsers: false`), runtime classes and `procMount:
  Unmasked`: the pod does not start, and an event says why.
- Ephemeral containers (`kubectl debug`), changing the resources of a pod that
  runs, static pods, and devices.
- Eviction when the node runs out of memory or disk. The conditions say so, and
  no pod is ended for it. A pod whose `emptyDir` grows over its `sizeLimit` is.
- `/metrics` on the port.

## What is different from Kubernetes

- A container that says nothing about seccomp gets the default profile. In
  Kubernetes that is a setting (`seccompDefault`) which is off. Here
  `NodeConfig::seccomp_default` turns it off.
- A path of a `subPath` may not go through a link with an absolute target.

## How it works

Each pod has one worker, a task that alone decides what is next. Whatever takes
time is done by others, who tell it what came of it.

The namespaces of a pod are files that are mounted, so they need no process and
no image, and stay when the kubelet ends. Only a shared namespace for processes
needs a first process: `cave-runtime sandbox-init`, which collects the processes
that lost their parent. It does not appear in the help and is not for people.

| Below the root of the node | |
| --- | --- |
| `pods/<uid>/pod.json` | The pod and what is known of it, for the next kubelet. |
| `pods/<uid>/volumes` | Its volumes. Secrets are in memory only. |
| `logs/<namespace>_<name>_<uid>/<container>` | The logs of the last container and of the one before it, such as `4.log` for the fifth start. |
| `run/sandboxes/<id>` | The namespaces, and `/dev/shm`. |
| `images` | What was pulled. |
| `containers` | Layers and containers, see [Containers](containers.md). |
| `pki` | The certificate the kubelet makes for its port if it is given none. |

Before anything of a pod is deleted everything in its folder is unmounted. If
something is still mounted there, nothing is deleted, and it is tried again.

## The tests

Most need nothing but Linux. Those with real containers need root and an OCI
runtime. The ones in `node_real.rs` also need a kube-apiserver and an etcd, which
they do not download. `scripts/test_programs.sh` does, for them and for the
comparisons of other crates:

```bash
scripts/test_programs.sh ~/test-programs
export CAVE_TEST_KUBE_APISERVER=~/test-programs/kube-apiserver
export CAVE_TEST_ETCD=~/test-programs/etcd
sudo -E cargo test -p cave-kubelet --test node_real
```

What is missing is named in one line that begins with `LEFT OUT`. The job "Real
containers and networks" runs them with Kubernetes 1.38.0, etcd 3.7.5 and `runc`
1.5.3 on Ubuntu 26.04, which has cgroups of version 2. They were also run on a
computer with cgroups of version 1.
