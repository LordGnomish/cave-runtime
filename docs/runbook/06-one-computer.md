# One computer that runs what you apply

`cave-runtime --run-pods` makes a Linux computer a cluster of one node: the
server has the apiserver, etcd, the controllers, the scheduler, the network of
the pods, the services with their names, and the kubelet in one process.
`kubectl apply` works against it. This is off unless you ask for it.

This is a first step, for a computer of your own. Read
[what does not work yet](#what-does-not-work-yet) before you rely on it.

## Who may make a pod

**Whoever may make a pod can become root on this computer.** A pod can ask for a
folder of the computer (`hostPath`), for all rights (`privileged`), or for the
network and the processes of the computer, and nothing refuses that yet. It is so
with every role that may make pods, or Deployments, Jobs and whatever else becomes
pods, in any namespace. Give such a role, and the role `platform_admin` of the
server, only to somebody who may be root here.

## What you install

| What | Package on Debian and Ubuntu | For |
| --- | --- | --- |
| `runc` (or `crun`) | `runc` | the containers |
| `nft` | `nftables` | the network of the pods, and services |
| `ip`, `bridge` | `iproute2` | the network of the pods |
| `conntrack` | `conntrack` | optional: UDP clients follow a service to a new pod |

```bash
sudo apt install runc nftables iproute2 conntrack
```

The server has to run as root. When something of this is missing it starts all
the same, without pods, and one line in its log names all that is missing:

```text
no pods run on this computer, although --run-pods says so: the program nft (package nftables) is not there
```

[Containers](../containers.md#what-a-computer-needs) has what the kernel needs.

Port 53 has to be free on the first address of the pod range, `10.42.0.1`. A DNS
server that listens on all addresses (`0.0.0.0`) takes it: tell that one which
addresses it may have.

## The first start

```bash
sudo CAVE_DATA_DIR=/var/lib/cave/server cave-runtime --run-pods
```

The first start makes a cluster in the data folder if there is none, the same
one as `cave-runtime cluster init` with nothing said: the apiserver is at
`https://127.0.0.1:6443`, for this computer only. For another address, run
`cluster init --advertise-address` yourself before the first start.

```bash
sudo cp /var/lib/cave/server/kubeconfig/admin.kubeconfig ~/cave.kubeconfig
sudo chown "$USER" ~/cave.kubeconfig
export KUBECONFIG=~/cave.kubeconfig
kubectl get nodes
kubectl apply -f my-app.yaml
```

`cavectl apply -f my-app.yaml` writes to the same cluster, over port 8080.
There the roles of the server count and not those of the cluster: a `viewer`
reads every object but the secrets, and a `platform_admin` changes everything.

Whoever has that file, or a token of a `platform_admin`, can do everything in
the cluster, and so can become root on the computer, see
[above](#who-may-make-a-pod).

| Option | Variable | Without it |
| --- | --- | --- |
| `--run-pods` | `CAVE_RUN_PODS=true` | off |
| `--node-name` | `CAVE_NODE_NAME` | the name of the computer, in small letters |
| `--pod-cidr` | `CAVE_POD_CIDR` | `10.42.0.0/24`; the kubelet takes 110 pods |
| `--cluster-cidr` | `CAVE_CLUSTER_CIDR` | `10.42.0.0/16`, the pods of all nodes together |
| `--data-dir` | `CAVE_DATA_DIR` | `$HOME/.cave` |
| | `CAVE_ROOT_DIR` | `/var/lib/cave`, for containers and their layers |

Pods always get the network of this program. If another one, such as Podman, has
left files in `/etc/cni/net.d`, the log names them, and pods do not use them.

`--run-pods` does not go together with `CAVE_DEV_MODE`: the server does not start.

Services get their addresses from `10.96.0.0/16`, which cannot be changed. The
ranges must not be ones that the computer reaches already. The one for the pods is
written into the object of the node at the first start, and that counts from
then on.

The name of the node has to stay. With another one the computer is another node,
and the pods it had are ended. Say `--node-name` if the name of the computer can
change.

## With a cluster that is there already

- **What is written in the cluster begins to run.** Deployments, Jobs and pods
  that somebody applied while nothing ran them get their pods with the first
  start with `--run-pods`. Look first, with a server without the option:
  `kubectl get deployments,statefulsets,daemonsets,jobs,cronjobs,pods -A`.
- `cavectl` and port 8080 show the objects of the cluster now, with the option
  and without it. What they had before was in memory and went at every end of
  the server, so nothing of it is lost by this.
- The start adds the default roles of Kubernetes that are missing. It changes
  none that is there.
- Only one server of a cluster can have the option: the parts for several nodes
  have not been tried together.
- Make a copy of the data folder before, with the server stopped. To go back,
  see [below](#going-back).

## As a service

`/etc/systemd/system/cave-runtime.service`:

```ini
[Unit]
Description=Cave Runtime
Wants=network-online.target
After=network-online.target

[Service]
Environment=CAVE_DATA_DIR=/var/lib/cave/server
Environment=CAVE_RUN_PODS=true
ExecStart=/usr/local/bin/cave-runtime
Restart=on-failure
RestartSec=5
KillMode=process
Delegate=yes
TimeoutStopSec=90
LimitNOFILE=1048576
TasksMax=infinity

[Install]
WantedBy=multi-user.target
```

- `KillMode=process` ends only the server. Without it, a restart of the service
  ends every pod.
- `Delegate=yes` leaves the cgroups of the pods to the server.
- `LimitNOFILE`: connections, logs and watches are open files. The server asks
  for as many as it may have.
- Leave out `PrivateTmp`, `ProtectSystem`, `PrivateMounts` and whatever else
  gives the service file systems of its own. The namespaces of the pods are
  mounted files, which such a service loses at every restart: its pods are then
  made anew.

## How it is

```bash
ask() {
  echo "Authorization: Bearer $(sudo cat /var/lib/cave/server/local-admin-127.0.0.1-8080.token)" |
    curl -s --noproxy '*' -H @- "http://127.0.0.1:8080$1"
}
ask /health            # every part and its state
ask /ready             # whether all parts are ready
kubectl describe node  # what the kubelet has measured
```

Both need a token, and [Quickstart](../quickstart.md) says where it comes from.

| Part | What it does | When it is not ready |
| --- | --- | --- |
| `network` | an address for each pod | pods wait, and the node has `NetworkUnavailable` with the reason |
| `policies` | network policies | the last ones are not in force, those of before are kept to |
| `nodes` | the way to the pods of other nodes | the ways of before stay |
| `services` | the addresses of services | the rules of before stay |
| `names` | DNS, on the first address of the pod range | pods find nobody by name |
| `kubelet` | runs the pods | pods go on, nothing new is started |
| `controllers` | Deployments, Jobs and so on become pods | what runs goes on |
| `scheduler` | gives each pod its node | new pods stay `Pending` |

Each part runs by itself. One that ends is an error in the log with its reason,
and starts again after 1 second, then 2, 4 and so on up to a minute. The others
go on meanwhile. Why a part is not ready is in the log, not in `/health`, which
answers whoever has a token.

Each part asks the apiserver with a name and rights of its own. The start puts
the default roles of Kubernetes into the cluster, and two more,
`system:cave-names` and `system:cave-pod-network`. A role that is there stays as
it is.

The kubelet listens on port 10250 of the address of the node and of no other, for
logs and measurements. It answers only those of whom the apiserver says that they may. If nobody else
is to reach it, close the port in the firewall.

[The network of the pods](../pod-network.md) says what changes on the computer:
it forwards packets between its networks from then on. It also says how to get
along with Docker and other firewalls.

## Stopping and starting

When the server ends, the controllers and the scheduler end first, then the
kubelet, names, rules, policies and network, and at last the apiserver and etcd. **The
pods go on**, with their network and their services. Names are the exception:
nobody answers DNS until the server runs again. The next start finds everything.

After a restart of the computer, the pods are started again.

## Going back

1. Delete what runs, as long as the server is there:

   ```bash
   kubectl delete deployments,statefulsets,daemonsets,jobs,cronjobs,services --all -A
   kubectl delete pods --all -A
   ```

2. Stop the service, and take away what stays:

   ```bash
   sudo systemctl disable --now cave-runtime
   sudo CAVE_DATA_DIR=/var/lib/cave/server cave-runtime node clean-up
   ```

   It refuses if pods are still there. `node clean-up --with-pods` takes them
   away too, with their logs and their `emptyDir` volumes, also when no
   apiserver answers any more.

3. The cluster itself is in the data folder and the layers are in
   `/var/lib/cave`. Remove them only if you do not need them any more.

What stays changed: `net.ipv4.ip_forward` is still on, because others may have
come to need it.

To go back to a server without pods and keep the cluster, stop the server, run
`cave-runtime node clean-up --with-pods`, and start it without `--run-pods`. The
objects stay, and nobody runs them. Without the clean-up, what runs goes on and
nobody looks after it.

## What does not work yet

- **`kubectl logs`.** The apiserver does not ask the kubelet yet. The logs are in
  `kubelet/logs` in the data folder.
- **One node.** The parts for several are there, and nobody has tried them
  together.
- **Pods and the apiserver.** It is at 127.0.0.1 unless you say otherwise, and
  there is no service `kubernetes` that leads to it. A program in a pod that
  asks the apiserver does not find it.
- `kubectl exec`, `attach`, `port-forward`; persistent volumes; and what else
  [Pods](../pods.md#what-does-not-work-yet) and
  [Services and their names](../services-and-names.md#what-does-not-work-yet)
  list.
- **AppArmor and SELinux** have not been tried.
- **The certificates of the apiserver and of the administrator end a year after
  the cluster was made**, and nothing renews them yet.
- **`apiserver/wal.log`** in the data folder has a line for every change of an
  object, and only grows. Watch the room on that disk.
