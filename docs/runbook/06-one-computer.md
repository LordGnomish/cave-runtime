# One computer that runs what you apply

`cave-runtime --run-pods` makes a Linux computer a cluster of one node: the
server has the apiserver, etcd, the controllers, the scheduler, the network of
the pods, the services with their names, and the kubelet in one process.
`kubectl apply` works against it. This is off unless you ask for it.

This is a first step, for a computer of your own. Read
[what does not work yet](#what-does-not-work-yet) before you rely on it.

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

Whoever has that file can do everything in the cluster, and so can become root
on the computer: a pod can ask for a folder of the computer, or for all rights.

| Option | Variable | Without it |
| --- | --- | --- |
| `--run-pods` | `CAVE_RUN_PODS=true` | off |
| `--node-name` | `CAVE_NODE_NAME` | the name of the computer, in small letters |
| `--pod-cidr` | `CAVE_POD_CIDR` | `10.42.0.0/24`, about 250 pods |
| `--data-dir` | `CAVE_DATA_DIR` | `$HOME/.cave` |
| | `CAVE_ROOT_DIR` | `/var/lib/cave`, for containers and their layers |

The range for the pods must not be one that the computer reaches already. It is
written into the object of the node at the first start, and that counts from
then on.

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
curl -s --noproxy '*' http://127.0.0.1:8080/health   # every part and its state
curl -s --noproxy '*' http://127.0.0.1:8080/ready    # 200 when all parts are ready
kubectl describe node                                # what the kubelet has measured
```

| Part | What it does | When it is not ready |
| --- | --- | --- |
| `network` | an address for each pod | pods wait, and the node has `NetworkUnavailable` with the reason |
| `services` | the addresses of services | the rules of before stay |
| `names` | DNS, on the first address of the pod range | pods find nobody by name |
| `kubelet` | runs the pods | pods go on, nothing new is started |
| `controllers` | Deployments, Jobs and so on become pods | what runs goes on |
| `scheduler` | gives each pod its node | new pods stay `Pending` |

Each part runs by itself. One that ends is an error in the log with its reason,
and starts again after 1 second, then 2, 4 and so on up to a minute. The others
go on meanwhile. Why a part is not ready is in the log, not in `/health`, which
answers everybody.

The kubelet listens on port 10250 of every address, for logs and measurements.
It answers only those of whom the apiserver says that they may. If nobody else
is to reach it, close the port in the firewall.

[The network of the pods](../pod-network.md) says what changes on the computer:
it forwards packets between its networks from then on. It also says how to get
along with Docker and other firewalls.

## Stopping and starting

When the server ends, the controllers and the scheduler end first, then the
kubelet, names, rules and network, and at last the apiserver and etcd. **The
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

To go back to a server without pods and keep the cluster, leave out
`--run-pods`. Its objects stay, and nobody runs them.

## What does not work yet

- **Deployments, services and names.** The apiserver does not have all kinds of
  objects yet that the controllers, the scheduler, the services and the names
  read before they begin: `EndpointSlice`, `Lease`, `PodDisruptionBudget`,
  `ControllerRevision`, `ReplicationController`, `CSINode` and `events.k8s.io`.
  Until it has them, these four parts are `starting`, and the log and
  `/api/controller-manager/status` name what is missing. A pod with the name of
  the node in `spec.nodeName` runs already, with an address and `hostPort`s.
- **`kubectl logs`.** The apiserver does not ask the kubelet yet. The logs are in
  `kubelet/logs` in the data folder.
- **Network policies.** The network can keep to them, and nobody tells it of them
  yet: every connection is let through.
- **One node.** Pods of other computers cannot be reached.
- **Pods and the apiserver.** It is at 127.0.0.1 unless you say otherwise, and
  there is no service `kubernetes` that leads to it. A program in a pod that
  asks the apiserver does not find it.
- **Rights of the parts.** All of them ask the apiserver as one user who may do
  everything. The apiserver has no rules for a kubelet yet.
- `kubectl exec`, `attach`, `port-forward`; persistent volumes; and what else
  [Pods](../pods.md#what-does-not-work-yet) and
  [Services and their names](../services-and-names.md#what-does-not-work-yet)
  list.
- **AppArmor and SELinux** have not been tried.
