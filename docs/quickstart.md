# Cave Runtime — Quickstart

This page is the **10-line recipe**. For deeper material see the
runbooks under [`docs/runbook/`](runbook/) and the architecture
overview in [`ARCHITECTURE.md`](../ARCHITECTURE.md).

---

## 1. Local development (single binary, 5 minutes)

```bash
git clone https://github.com/LordGnomish/cave-runtime && cd cave-runtime
rustup default 1.85                                   # toolchain
cargo build --workspace --release
./target/release/cave-runtime &                       # portal on :8080
curl -s --retry 9 --retry-connrefused http://localhost:8080/healthz   # ok, once it is up
./target/release/cavectl --help                       # the command line
./target/release/cavectl etcd put /hello world        # finds its token by itself
./target/release/cavectl etcd get /hello              # shows /hello and world
curl -s http://localhost:8080/api/portal/parity | jq  # the parity index: still empty
kill %1
```

That is the whole loop: clone, build, run, exercise, stop. Everything
else on this page is detail on top of those ten lines.
`scripts/quickstart_smoke.sh` runs the ones that start, ask and stop the
server.

**Not there yet:** `/api/portal/parity` answers with an index that has no
module in it. The figures are in
[`docs/parity/parity-index.json`](parity/parity-index.json), which the server
has at `/api/parity`.

### Who can reach it, and who may do what

The server listens on `127.0.0.1`: only this computer reaches it. `--bind`
or `CAVE_BIND` names another address, `0.0.0.0` for every one the computer
has. The server does not encrypt what it sends, and some of its paths answer
without a token. Before other computers may reach it, put something in front
of it that does both: TLS, and a check of who asks.

For the rest a request needs a token. Nobody has to invent a secret for that:
the first start makes two files in the data folder, `$HOME/.cave` unless
`--data-dir` or `CAVE_DATA_DIR` names another one. Only the user the server
runs as can read them.

| File | What it is | Whoever has it can |
|------|------------|--------------------|
| `jwt.key` | The key that signs every token. It is made once and stays. | make a token for anybody, with any role |
| `local-admin.token` | A token for the administrator at this computer, good for an hour. The server writes the next one when half of that is over. | do everything on this server that a token allows, until it ends |

`cavectl` takes a token from `--token`, or else from `CAVE_TOKEN`, or else
from `local-admin.token`, and that one only for a server at a loopback address
(`127.0.0.1`, `::1`, `localhost`). If the server has another data folder, name
the same one for `cavectl` in `CAVE_DATA_DIR`. Other programs send the token
in a header:

```bash
echo "Authorization: Bearer $(cat ~/.cave/local-admin.token)" |
  curl -s -H @- http://localhost:8080/api/v1/namespaces
```

A token in the command line of a program, as with `--token`, can be read by
every user of the computer while the program runs. Here it is not in one, and
`CAVE_TOKEN` keeps it out as well.

`/healthz`, `/readyz` and `/livez` answer `ok` to everybody.

`cavectl` asks the server on `http://localhost:8080`; `--server` or
`CAVE_SERVER` names another one. When the server refuses a command, `cavectl`
prints the reason on standard error and ends with 3 (no valid token, or not
allowed), 4 (not found), 5 (conflict), 6 (the server failed or is not there)
or 1 (anything else).

## 2. Prerequisites

| Need | Why |
|------|-----|
| Rust **1.85+** | Pinned in `rust-toolchain.toml`. `rustup default 1.85`. |
| `protoc` | Code generation for a handful of crates. `brew install protobuf` / `apt install protobuf-compiler`. |
| `curl`, `jq` | Two of the ten lines above ask the server without `cavectl`. |
| Docker (optional) | Integration tests that spin up real upstreams. |
| Ollama (optional) | `cave-hermes` / local-LLM workflows. |
| Linux 7.1+ kernel (for full eBPF / io_uring path) | `cave-net` and `cave-cri` use modern syscalls; macOS dev is fine, production is Linux. |

## 3. Configuration

Nothing has to be set. This is what a start looks at:

| Variable | Option | Without it |
|----------|--------|------------|
| `CAVE_DATA_DIR` | `--data-dir` | `$HOME/.cave` |
| `CAVE_BIND` | `--bind` | `127.0.0.1` |
| `CAVE_JWT_SECRET` | | the key in the data folder, see section 1 |
| `CAVE_DEV_MODE` | | off |
| `RUST_LOG` | | `cave_runtime=info,tower_http=info` |

`CAVE_JWT_SECRET` is for servers that have to accept each other's tokens, and
for one whose data folder does not last, as in a container. It takes the
place of `jwt.key`, and whoever knows it can make a token for anybody. It
needs at least 32 bytes (RFC 7518, section 3.2), and with fewer the server
does not start:

```bash
export CAVE_JWT_SECRET=$(openssl rand -hex 32)
```

`CAVE_DEV_MODE=true` is for trying out the portal. With it the sign-in page
takes the two users that are shown on it, and `POST /api/auth/token` gives
everyone who asks a token for any name and with any role, without a password.
Leave it off on a server that anybody else can reach.

`cave-runtime --help` lists the options. There are no required external SaaS
dependencies — Cave Runtime is sovereign by construction.

## 4. Test cluster (single node, local dev)

The simplest cluster is one binary serving every module:

```bash
cargo run -p cave-runtime
# → http://localhost:8080            portal
# → http://localhost:8080/api/...    API surface, with a token as in section 1
```

There is no `/metrics` for Prometheus yet.

Smoke-test the control plane:

```bash
cavectl etcd put /demo/foo bar
cavectl etcd watch /demo/ --prefix    # registers a watch and prints its id
cavectl apiserver get pods -A         # empty: cavectl cannot create a pod yet
cavectl scheduler nodes
```

## 5. Multi-node cluster (3-node, Raft quorum)

Each node runs the same single binary. Raft consensus is provided by
`cave-kernel` and shared across every stateful module.

> **Not there yet.** No program has the commands below; the block shows the
> plan. `cavectl` cannot start a cluster. `cave-runtime cluster` can, with
> other options: `scripts/raft_3node_smoke.sh` starts three nodes on one
> machine with them. Its ports, 6443 and 2379, ask for a certificate: who may
> do what there, and how to ask them with `curl`, is in
> [section 4.13 of the runbook](runbook/04-kubernetes-infrastructure.md#413-a-cluster-of-cave-runtime).

```text
# Node 1 (seed)
cave cluster init --node-id=n1 --listen=10.0.0.11 \
                  --advertise=10.0.0.11 --raft-port=2380

# Node 2
cave cluster join --node-id=n2 --listen=10.0.0.12 \
                  --advertise=10.0.0.12 --seed=10.0.0.11:2380

# Node 3
cave cluster join --node-id=n3 --listen=10.0.0.13 \
                  --advertise=10.0.0.13 --seed=10.0.0.11:2380

# Verify
cave cluster status         # should show 3 voters, 1 leader, 2 followers
cave kernel raft snapshot   # cross-module consistent snapshot
```

Three-replica minimum is enforced for every critical component
(per Charter §7: HA). The single-node mode is for development only.

## 6. Sovereign production deployment (outline)

Cave Runtime is designed to run on **your own** sovereign infrastructure
— bare metal, on-prem hypervisor, sovereign cloud — without depending
on any external SaaS in the critical path.

A production deployment typically uses:

1. **3 or 5 control-plane nodes** running `cave-runtime` with
   `--profile=control` (Raft quorum + apiserver + scheduler + etcd
   primitives + portal).
2. **N data-plane nodes** running `cave-runtime` with `--profile=worker`
   (kubelet + cri + net + mesh dataplane).
3. **systemd** unit on Linux (see [`deploy/systemd/`](../deploy/) for
   templates) or **launchd** on macOS dev (see [`scripts/`](../scripts/)).
4. **Storage:** local NVMe per node — Raft handles replication via
   `cave-kernel`. No shared storage required for the control plane.
5. **Network:** plain TCP/IP between nodes; mesh dataplane is `cave-mesh`
   Ambient (no sidecar). Identity is SPIFFE via `cave-auth`.
6. **TLS:** managed by `cave-certs` (ACME) and `cave-vault` (issuing CA).
   PQC-hybrid handshake by default per
   [ADR-GOLDEN-003](adr/ADR-GOLDEN-003-no-backcompat-pqc.md).
7. **Backup:** `cave-backup` runs scheduled snapshots; `cavectl` has no
   working command to restore one yet.
8. **Observability:** built-in `cave-metrics` (Prometheus parity),
   `cave-logs` (Loki parity), `cave-dashboard` (Grafana parity),
   `cave-oncall` (paging). All four reachable from the portal.

A worked deployment runbook with disk layout, kernel sysctl, and
systemd units lives under [`docs/runbook/`](runbook/) as we publish
them. The single binary is intentional: ship Cave Runtime to a fleet
the same way you ship any other Rust binary — `cargo build --release`,
`scp`, `systemctl restart`. No Helm chart required for the platform
itself (Helm is available for workloads via `cave-registry`).

## 7. Where to go next

- **Architecture deep-dive:** [`ARCHITECTURE.md`](../ARCHITECTURE.md),
  [`ARCHITECTURE-ELASTIC-SCALE.md`](../ARCHITECTURE-ELASTIC-SCALE.md).
- **Charter & golden rules:**
  [`docs/adr/ADR-CHARTER-001.md`](adr/ADR-CHARTER-001.md),
  [`docs/adr/ADR-GOLDEN-001-upstream-parity.md`](adr/ADR-GOLDEN-001-upstream-parity.md).
- **Per-crate parity status:**
  [`docs/parity/parity-index.json`](parity/parity-index.json)
  (or live at `/api/parity` on a running server).
- **Contributing:** [`CONTRIBUTING.md`](../CONTRIBUTING.md).
- **Security:** [`SECURITY.md`](../SECURITY.md).
