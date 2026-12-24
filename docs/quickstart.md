# Cave Runtime — Quickstart

This page is the **10-line recipe**. For deeper material see the
runbooks under [`docs/runbook/`](runbook/) and the architecture
overview in [`ARCHITECTURE.md`](../ARCHITECTURE.md).

---

## 1. Local development (single binary, 5 minutes)

```bash
git clone https://github.com/LordGnomish/cave-runtime && cd cave-runtime
rustup default stable
cargo build --workspace --release
./target/release/cave-runtime &
curl -s --noproxy '*' --retry 9 --retry-connrefused --retry-max-time 30 http://127.0.0.1:8080/healthz
./target/release/cavectl --help
./target/release/cavectl etcd put /hello world
./target/release/cavectl etcd get /hello
echo "Authorization: Bearer $(cat ~/.cave/local-admin-127.0.0.1-8080.token)" | curl -s --noproxy '*' -H @- http://127.0.0.1:8080/api/portal/parity | jq
kill %1
```

That is the whole loop: clone, build, run, exercise, stop. Everything
else on this page is detail on top of those ten lines.
`scripts/quickstart_smoke.sh` runs the ones that start, ask and stop the
server.

| Line | What it does |
|------|--------------|
| `rustup default stable` | Takes the current Rust. This project needs 1.95 or newer. |
| `cave-runtime &` | Starts the server in the background. The portal is on `http://127.0.0.1:8080`. |
| `curl … /healthz` | Says `ok` once the server is up. If it does not come up, this ends after half a minute without a word, and the reason is in what the server has written. |
| `cavectl --help` | Shows the command line. |
| `cavectl etcd put`, `get` | Writes a key and shows it, `/hello` and `world`. `cavectl` finds the token for that by itself. |
| `curl … /api/portal/parity` | Shows the parity index, which is still empty. The token is the one for the administrator at this computer, see below. |
| `kill %1` | Ends the server. |

**Not there yet:** `/api/portal/parity` answers with an index that has no
module in it. The figures are in
[`docs/parity/parity-index.json`](parity/parity-index.json), which the server
has at `/api/parity`.

### Who can reach it, and who may do what

The server listens on `127.0.0.1`: only this computer reaches it. `--bind`
or `CAVE_BIND` names another address, `0.0.0.0` for every one the computer
has. The server does not encrypt what it sends. Before other computers may
reach it, put something in front of it that does: a proxy with TLS.

The sign-in and the health (`/healthz`, `/readyz`) are for everybody. For the
rest somebody signs in, or a request has a token.
Nobody has to invent a secret for that: the server keeps these files in the data
folder, `$HOME/.cave` unless `--data-dir` or `CAVE_DATA_DIR` names another one.
Only the user the server runs as can read them.

| File | What it is | Whoever has it can |
|------|------------|--------------------|
| `jwt.key` | The key that signs every token. The first start makes it, and it stays. | make a token for anybody, with any role |
| `local-admin-127.0.0.1-8080.token` | A token for the administrator at this computer, for the server at the address and the port in its name. It is good for two minutes, and the server writes the next one when half of that is over. | do everything on this server that a token allows, until it ends |
| `first-admin.password` | The password of `admin`, the administrator whom the first start makes. It goes away at the first sign-in, which asks for another one. | sign in as the administrator |
| `people.json` | The people who can sign in, with the hashes of their passwords, and their sessions. | see who they are, and with write access decide it |

The server takes the file with the token away when it ends by Ctrl-C or `kill`.
One that is killed with `kill -9`, or that crashes, leaves it behind, and three
minutes later no server takes the token in it any more. There is no such file
when the server listens on an address for other computers only, as with
`--bind 192.0.2.7`: on 127.0.0.1 the same port is free for anybody then.

`cavectl` takes a token from `--token`, or else from `CAVE_TOKEN`, or else
from the file that is named for the address and the port it asks, which it
does for loopback addresses only (`127.0.0.1`, `::1`, and `localhost`, which
is either). If the server has another data folder, name the same one for
`cavectl` in `CAVE_DATA_DIR`. A user and a password in the address of
`--server` go to the server instead of a token. None of this goes to another
server when the one that was named sends a request on.

Other programs send the token in a header:

```bash
echo "Authorization: Bearer $(cat ~/.cave/local-admin-127.0.0.1-8080.token)" |
  curl -s --noproxy '*' -H @- http://127.0.0.1:8080/api/v1/namespaces
```

It says 127.0.0.1 and not `localhost`, because that is `::1` as well, where
another user of the computer can have the port. `--noproxy` keeps the request
from a proxy that `http_proxy` names. A token in the command line of a
program, as with `--token`, can be read by every user of the computer while
the program runs. Here it is not in one, and `CAVE_TOKEN` keeps it out as
well.

`/healthz` and `/readyz` answer `ok` to everybody.

`cavectl` asks the server on `http://127.0.0.1:8080`; `--server` or
`CAVE_SERVER` names another one. When the server refuses a command, `cavectl`
prints the reason on standard error and ends with 3 (no valid token, or not
allowed), 4 (not found), 5 (conflict), 6 (the server failed or is not there)
or 1 (anything else).

### People

Open `http://127.0.0.1:8080/` and sign in as `admin` with the password in
`~/.cave/first-admin.password`. The page asks for another password then, and
the file goes away. `/admin/people` is where the administrator adds other people
and says what they may do. On the command line it is:

```bash
cavectl user add ada --role developer
cavectl user list
```

`cavectl` asks for the passwords; a password has 15 characters or more.
`cavectl user --help` shows the rest. A password that many people
have had is refused. Everybody changes their own password at `/account/password`.

The sign-in is OpenID Connect with an authorization code and PKCE: the server
has a realm of its own, `/.well-known/openid-configuration`, with these people as
the users. Whoever does nothing for eight hours is signed out, and everybody is
after 24 hours.

A browser keeps the sign-in for `https`, and for `http://127.0.0.1` and
`http://localhost` on the computer of the server. To sign in from elsewhere, put
a proxy with a certificate in front, see `CAVE_ALLOWED_ORIGINS` below. Safari
keeps it for `https` only.

A change of the password or of the roles signs a person out everywhere, and so
does `cavectl user sign-out`. Whoever has forgotten theirs gets another one from
the administrator. On the computer of the server that works for the
administrator as well: `cavectl user passwd admin`.

People and sessions belong to one data folder. Each server of a cluster has its
own.

### Without building it

A release has an archive with `cave-runtime` and `cavectl` for each of Linux
on amd64 and arm64 (glibc 2.35 and OpenSSL 3, or later) and macOS on arm64.
**Not there yet:** v0.1.0 and v0.1.1 have no programs; the next one will.

```bash
name=cave-runtime-v0.2.0-x86_64-unknown-linux-gnu   # or aarch64-unknown-linux-gnu, aarch64-apple-darwin
curl -fLO https://github.com/LordGnomish/cave-runtime/releases/download/v0.2.0/$name.tar.gz
curl -fLO https://github.com/LordGnomish/cave-runtime/releases/download/v0.2.0/$name.tar.gz.sha256
sha256sum -c $name.tar.gz.sha256   # macOS: shasum -a 256 -c
gh attestation verify $name.tar.gz --repo LordGnomish/cave-runtime   # where it was built
tar -xzf $name.tar.gz && ./$name/cave-runtime
```

The image is in no registry; Docker builds it, in about 20 minutes:

```bash
docker build -t cave-runtime https://github.com/LordGnomish/cave-runtime.git
docker run -d --name cave -p 127.0.0.1:8080:8080 -v cave:/var/lib/cave cave-runtime
export CAVE_TOKEN=$(docker exec cave sh -c "until cat local-admin-127.0.0.1-8080.token 2>/dev/null; do sleep 0.2; done")   # good for two minutes
```

`docker exec cave cat first-admin.password` prints the password of `admin`. The
volume keeps the people and `jwt.key`. `scripts/image_smoke.sh cave-runtime` tries an
image.

## 2. Prerequisites

| Need | Why |
|------|-----|
| Rust **1.95+** | The oldest that is supported. `rustup default stable`. |
| `protoc` | Code generation for a handful of crates. `brew install protobuf` / `apt install protobuf-compiler libprotobuf-dev`. |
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
| `CAVE_DEV_MODE` | | off; a release does not have it, see below |
| `CAVE_ALLOWED_ORIGINS` | | only the pages of the server itself, by IP address or `localhost` |
| `CAVE_WEBHOOK_SECRET` | | a webhook needs a token |
| `CAVE_TRUSTED_PROXIES` | | the address of a request is the one its connection is from |
| `CAVE_OIDC_ISSUER`, `CAVE_OIDC_CLIENT_ID`, `CAVE_OIDC_CLIENT_SECRET`, `CAVE_OIDC_NAME` | | people sign in with a name and a password only, see below |
| `CAVE_STORE_SECRET` | | a new key at every start, which only the server knows |
| `CAVE_RUN_PODS` | `--run-pods` | this computer runs no pods |
| `RUST_LOG` | | `warn,cave_runtime=info,tower_http=info` |

With `--run-pods` a Linux computer runs what somebody applies, and the server is
root there. **Whoever may make a pod can then become root on the computer**, every
`platform_admin` among them. Read
[One computer that runs what you apply](runbook/06-one-computer.md) before the
first start.

The data folder belongs to the user the server runs as, or to root, and is on
a disk that keeps the owner and the permissions of a file. The server looks at
both before it writes a secret, and does not start if the key would be open to
others, or if the folder belongs to another user. What it cannot see is a
macOS volume that ignores ownership, as many external disks do: every user of
the Mac can read the files there.

`CAVE_JWT_SECRET` takes the place of `jwt.key`, and whoever knows it can make a
token for anybody. It is for

- servers that have to accept each other's tokens,
- one whose data folder does not last, as in a container without a volume,
- one whose data folder is on a volume or a share that sets the owner or the
  permissions of the files itself: a volume in Kubernetes with `fsGroup`, NFS
  with `root_squash`, SMB. There the server refuses its own key, at the first
  start or at a later one. A token that others could read it does not write
  either; the log says so. **Nobody signs in with a password there** once the
  volume has opened `people.json` to others: the server starts without it, and
  the log says that too. Programs with a token go on.

It needs at least 32 bytes (RFC 7518, section 3.2), and with fewer the server
does not start:

```bash
export CAVE_JWT_SECRET=$(openssl rand -hex 32)
```

`CAVE_DEV_MODE=true` is for work on the portal. A program has it only when it is
built with `cargo build -p cave-runtime --features developer-mode`; any other one
does not start with it. With it the sign-in page
takes the two users that are shown on it, and `POST /api/auth/token` gives
everyone who asks a token for any name and with any role, without a password.
Leave it off on a server that anybody else can reach. Tokens count in the mode
they were given out in: after the next start without `CAVE_DEV_MODE` the ones
from this mode are worth nothing. The objects of Kubernetes that port 8080 has in
this mode are not those of a cluster, and are gone when the server ends.

What a token is good for is up to the roles in it: `viewer` reads, `developer`
reads and writes in the modules, `platform_admin` does everything, and
`tenant_admin` sees the pages of the tenant that the token names in
`tenant_id`. `crates/ops/cave-runtime/tests/fixtures/routes.txt` says it for
every path.

Whoever opens the portal by a name, `https://portal.example.com` for example,
names that in `CAVE_ALLOWED_ORIGINS`; without it the browser cannot sign in.
With a proxy in front of the server, `CAVE_TRUSTED_PROXIES` has its address,
`192.0.2.1` or `192.0.2.0/24`. Then the server reads from `X-Forwarded-For` who
asks. Without that everybody is at the address of the proxy, and waits when one
of them has typed wrong passwords. The proxy passes `Host` on as the browser has
sent it, because the sign-in leads back to that address. Some do that only when
they are told, nginx with `proxy_set_header Host $http_host;`.

People can also sign in with an account at a provider of OpenID Connect, Keycloak
for example. `CAVE_OIDC_ISSUER` is its address as it is in its own document,
`https://id.example.com/realms/example`, and `CAVE_OIDC_CLIENT_ID` and
`CAVE_OIDC_CLIENT_SECRET` are what the server has there; a client without a
secret leaves that out. The pages call the provider `CAVE_OIDC_NAME`. At the
provider, the client may lead back to `/auth/outside/callback` at the address of
the portal. Its certificate has to be one that everybody trusts.

Whoever wants to use it signs in with the password once and links the account on
`/account/password`. An account that nobody has linked opens nothing, whatever
its name or its mail address is, and the provider says nothing about roles: an
administrator adds people and says what they may do, as before. Somebody whom the
provider has disabled stays signed in until the session ends, for 24 hours at
most; to end it at once, disable the person here.

The server is a registry for images too. Sign in with the name and the password
of a person: with the role `developer` to push, with `viewer` to pull. It lasts
for twelve hours.

```bash
docker login 127.0.0.1:8080 -u ada
```

A person has 50 of these at once, and the next one ends the oldest. So a build
system signs in once and not for every job, or a push breaks off.

A program without a person takes a token as the password, and the name does not
count then. The sign-in lasts as long as the token does. With this one that is
two minutes at most, so a push that takes longer breaks off:

```bash
docker login 127.0.0.1:8080 -u me --password-stdin \
  < ~/.cave/local-admin-127.0.0.1-8080.token
```

It is a store for S3 clients as well, at `/s3` and with path-style addresses.
The access key id is `cave-access-key`, and the secret access key is the value of
`CAVE_STORE_SECRET`, with at least 32 bytes. The server signs the URLs of
`/s3/presign` with it too, so without the variable they are good until the next
start. The objects are there as long as the server:

```bash
export CAVE_STORE_SECRET=$(openssl rand -hex 32)
```

`cave-runtime --help` lists the options. There are no required external SaaS
dependencies — Cave Runtime is sovereign by construction.

## 4. Test cluster (single node, local dev)

The simplest cluster is one binary serving every module:

```bash
cargo run -p cave-runtime
# → http://127.0.0.1:8080            portal
# → http://127.0.0.1:8080/api/...    API surface, with a token as in section 1
```

The numbers for Prometheus are at `/metrics`, for the administrator:
[docs/runbook/11-numbers-and-alerts.md](runbook/11-numbers-and-alerts.md).

Smoke-test the control plane:

```bash
cavectl etcd put /demo/foo bar
cavectl etcd watch /demo/ --prefix    # registers a watch and prints its id
cavectl apply -f docs/examples/hello-pod.yaml
cavectl get pods -A                   # Pending until a node takes it
cavectl describe pod hello -n hello
cavectl delete -f docs/examples/hello-pod.yaml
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
3. **systemd** unit on Linux (there is no template for it yet) or **launchd**
   on macOS dev (see [`scripts/`](../scripts/)).
4. **Storage:** local NVMe per node — Raft handles replication via
   `cave-kernel`. No shared storage required for the control plane.
5. **Network:** plain TCP/IP between nodes; mesh dataplane is `cave-mesh`
   Ambient (no sidecar). Identity is SPIFFE via `cave-auth`.
6. **TLS:** managed by `cave-certs` (ACME) and `cave-vault` (issuing CA).
   The ports of a cluster (6443, 2379) and of the kubelet agree on keys with
   X25519 and ML-KEM-768 together, and with a classical group if the client
   cannot. Certificates are classical. Port 8080 has no TLS.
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
- **Charter:** [its eight gates](../README.md#charter-v2-8-gates-per-crate).
- **Decisions:** [`docs/adr/`](adr/).
- **Per-crate parity status:**
  [`docs/parity/parity-index.json`](parity/parity-index.json)
  (or live at `/api/parity` on a running server).
- **Contributing:** [`CONTRIBUTING.md`](../CONTRIBUTING.md).
- **Security:** [`SECURITY.md`](../SECURITY.md).
