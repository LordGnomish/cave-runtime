# cave-kubelet

The node agent of cave-runtime. It takes the pods that are given to its node
from the apiserver, runs them with [cave-cri](../cave-cri), and says there how
they and the node are.

[docs/pods.md](../../../docs/pods.md) says what a node needs, what works and what
does not work yet.

## Public API

- `cave_kubelet::node::run(client, config, stop)` is the kubelet. It goes on
  until `stop`, and its pods go on after that.
- `cave_kubelet::node::config::NodeConfig` is how a node is set up. A program
  that uses it is also the monitor of its containers, so its `main` begins with
  `cave_cri::monitor::run_if_requested()`.
- `cave_kubelet::node::runtime::PodNetwork` is what gives a pod its addresses.
- `cave_kubelet::router` serves `/api/kubelet`: what this computer has, and the
  pods of a kubelet that has the same state in `NodeConfig::shown`.

The other modules are decisions and models of single parts of a kubelet, such as
topology, devices and preemption. They are not wired to anything that runs.

## Upstream

- [kubernetes/kubernetes](https://github.com/kubernetes/kubernetes/tree/v1.36.0/pkg/kubelet),
  v1.36.0

## License

AGPL-3.0-or-later
