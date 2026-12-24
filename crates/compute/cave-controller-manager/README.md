# cave-controller-manager

The controllers behind the workloads of Kubernetes, with the rules of
kube-controller-manager 1.36.

## The controllers that run

`cave_controller_manager::run::run(client, config, stop)` holds the Lease
`kube-controller-manager` and runs, on one shared local copy of every resource:

- garbage collector (background, foreground, orphan)
- ReplicaSet, Deployment
- Job and its time to live, CronJob
- DaemonSet, StatefulSet
- EndpointSlice
- Namespace, the default ServiceAccount, the root certificate
- node life cycle, eviction by taints, pods that no kubelet will end
- PodDisruptionBudget, ResourceQuota

Not two of them delete the same: cave-apiserver sees to the dependents of a
deleted object and to the content of a deleted namespace itself, in one step
with the deletion, and says so in the header `cave-collects` of `/version`.
Then the garbage collector and the namespace controller do not start. On
another apiserver they do.

`run::run_as(client, client_of, config, stop)` is the same with a client for
each controller. `run::CONTROLLERS` are their names, which are those of their
ServiceAccounts in `kube-system`; the bootstrap policy of Kubernetes gives each
what it needs. Making the accounts and their tokens is up to the caller.

With `run` one identity does everything. `run::ROLES` lists the ClusterRoles it
needs, and `run::role_bindings(user)` binds them to one user.

Not there: HorizontalPodAutoscaler, binding of volumes, certificates, tokens
of service accounts, cloud load balancers, pod CIDRs, resource claims,
topology-aware hints by annotation (`trafficDistribution` works).

## The older modules

The modules beside `run` decide on types of their own and have no connection
to an apiserver. Nothing in `run` uses them.

## Tests

`cargo test -p cave-controller-manager` needs nothing but the workspace. With
`CAVE_K8S_BIN=<directory>` two more things happen: the manifests in
`tests/manifests` go to a server with the scheduler and the controllers of
Kubernetes 1.38 and to one with ours, and the objects that result are compared;
and a thousand pods are run on the real apiserver. Programs that are missing in
the directory are fetched and checked.

## License

AGPL-3.0-or-later
