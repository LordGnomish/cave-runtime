# cave-scheduler

Gives every pod a node, as kube-scheduler 1.38 does with its default profile.

## The scheduler that runs

`cave_scheduler::run::run(client, config, stop)` watches pods and nodes of an
apiserver and writes a binding for each pod that has no node.

- Order: priority, then age. A pod that does not fit is put aside with the
  counted reasons in its condition `PodScheduled` and in an event, and is
  tried again when something changes that can help it.
- Filters: resources, node name, node selector and affinity, taints, cordoned
  nodes, host ports, pod affinity, topology spread, volumes, scheduling gates.
- Scores: the plugins and weights of the default profile.
- Preemption, with disruption budgets and nominated nodes.
- One at a time: a Lease, and a gate in front of every write that closes when
  the lease cannot be renewed.

It needs the rights of the ClusterRoles `system:kube-scheduler` and
`system:volume-scheduler`, which the bootstrap policy of Kubernetes binds to
the user `system:kube-scheduler`.

Not there: resource claims (DRA), extenders, more than one profile, groups of
pods, and the capacity that a storage driver reports for a node. A pod with
resource claims stays without a node and says why.

## The client layer

`cave_scheduler::client` is what a control loop needs between itself and the
apiserver: informers, a work queue, leader election, events, quantities and
selectors. `cave-controller-manager` uses it too.

## The older modules

The modules beside `run` and `client` decide on types of their own and have no
connection to an apiserver. Nothing in `run` uses them.

## Tests

`cargo test -p cave-scheduler` needs nothing but the workspace. With
`CAVE_K8S_BIN=<directory>` the tests in `compare_with_kubernetes` also give the
same nodes and pods to kube-scheduler 1.38 and compare the answers; programs
that are missing in the directory are fetched and checked.

## License

AGPL-3.0-or-later
