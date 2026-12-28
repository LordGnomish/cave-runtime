# Changelog — cave-runtime

All notable changes to this crate are recorded here.
Format follows [Keep a Changelog](https://keepachangelog.com/) loosely;
versions track the workspace cadence rather than per-crate semver until
the runtime hits `v1.0`.

## [Unreleased]

- **A control plane with several nodes keeps what it has said**, also when a node
  stops at any moment, when a disk takes nothing for a while, and when messages
  come late. What you notice:
  - The answer to a change of etcd is about that change. If another node has
    begun to lead meanwhile and something else has its place, that is a 503 with
    the address of the leader: send it there again.
  - A node carries out every change once, also over a restart, so the nodes of a
    new cluster have the same revisions. In one from before they stay different:
    section 4.13 of `docs/runbook/04-kubernetes-infrastructure.md` says how to
    make them equal.
  - What was kept right before another node began to lead is on every node
    without another change.
  - A node that was away gets all that it lacks, whatever the size, in parts.
  - A node whose disk was full goes on when there is room again.
  - A node that cannot read its `raft/state.bin` does not start, and says so. The
    same section has what to do.
  - A node with nothing to do needs next to no time of the processor.
  - `/api/v1/cluster/members` has the term of Raft, as `/api/v1/cluster/leader`.
  - **Before an update make a copy of the data folder:** the snapshot of etcd says
    how far it is in the log of Raft (form 4), and an older version does not read
    that. A cluster of one node writes the same as before.
- What a node of Raft decides is in the crate `cave-quorum`, with a simulation of
  clusters in which everything goes wrong that can.
- Which line of the table of the front door is about a request is decided in the
  crate `cave-rights`.
- The ports of a cluster, 6443 and 2379, agree on keys with X25519 and ML-KEM-768
  together (`X25519MLKEM768`). A client that cannot gets a classical group, so
  nothing has to be changed. The nodes talk to each other the same way. What the
  server fetches from elsewhere, an image for instance, still goes through the
  TLS library of the computer. Certificates are as before.
- `--run-pods` (`CAVE_RUN_PODS`) makes the computer a node of the cluster in the
  data folder: the network of the pods, the rules for services, names, the
  kubelet, the controllers and the scheduler run in this program, each as a part
  that starts again by itself. It is off without the option. An empty data
  folder gets a cluster first, and one that has joined another cluster ends the
  start. `docs/runbook/06-one-computer.md` says what it needs, who can become root
  by it and how to go back. **A cluster that is there already:** what is written
  in it begins to run with this option, see the runbook.
- `--run-pods` and `CAVE_DEV_MODE` do not go together: the server ends with a
  sentence that says so. The network of the pods is the one of this program, also
  where another one has files in `/etc/cni/net.d`; the log names them.
- Port 8080 has the objects of the cluster in the data folder. Before, it had
  others of its own, which were gone after a restart and which no part read. In
  developer mode it still has.
- `cave-runtime node clean-up` takes away what stays when the server has ended.
- `/health` names the parts and their states, and `/ready` is 503 until all of
  them are ready. Without `--run-pods` there are none.
- `/api/controller-manager` and `/api/health` say that no controllers run when none
  do, and `/api/cloud-controller-manager` that this program runs none at all. The
  list of the controllers is that of those there are.
- The log has the warnings and errors of every part, also when `RUST_LOG` is not
  set. Before, it had only what the server itself and its HTTP layer say.
- `/metrics` has the stores of a cluster and Raft: whether there is a leader,
  which nodes are heard, how long a change takes to be committed and to be on the
  disk, what could not be written, the room on the disk, the age of the
  snapshots, and when the certificates end. Ten alerts look at them.
- **The pages of the administrator show no examples any more.** What stood in
  most tables below `/admin` was the same on every server and came from the
  source. They are empty until they are connected to the modules, and say so.
- **The cookies of the portal have other names**, `__Host-cave_session` and
  `__Host-cave_csrf`, so that no other host of the domain can set them. The one
  of a sign-in that has begun has the prefix as well. Everybody signs in once
  more. A script that sends the token of the page reads the new name.
- A link to the portal on another site, in a mail or a chat, finds the session.
  A form that is sent after the session has ended leads to the sign-in.
- A proxy in front of the server can ask for a name and a password itself: they
  do not hide the session any more.
- A code that comes twice ends the session that it has begun. The codes are in
  the memory of one server: two servers behind one address have to get the
  sign-in and its callback at the same one.
- An ID token has `preferred_username` in the place of `name`, and `auth_time`.
  It is there when `openid` was asked for. The realm takes `S256` only.
- The log has a line `cave_runtime::audit` for what the registry, signed requests
  to the store and webhooks change, for every sign-in that was right, and for
  every 401 and 403. What the front door refuses has the reason in `why`. Without
  `RUST_LOG` it also has the warnings of cave-auth, such as the reason why nobody
  is signed in, once a minute.
- A webhook without a secret is refused at once. At most 64 webhooks are read at
  the same time, with 100 MiB together, and each has a minute; for more the
  answer is 503 with `Retry-After`.
- `/metrics` has the names and passwords that were right, wrong or not looked at
  (`cave_password_checks_total`), the people, their sessions, and whether the
  server has its people (`cave_people_readable`). `observability/` has a
  dashboard and two alerts for them.
- The log says once when a request has `X-Forwarded-For` and
  `CAVE_TRUSTED_PROXIES` does not name the proxy.
- The place of whoever changes a password is free for others as soon as the
  present one was right.
- **6443 answers a change when it is on the disk**, as 2379 does, and with a 500
  that says so if it cannot be written there. So does 8080 for the objects of the
  cluster. A watch hears of a change then, too.
  After a `kill -9` every object that was answered is there.
  - Those who wait at the same time wait for one write. On a slow disk a client
    that makes one change after the other notices it.
  - If more changes wait at once than the store remembers, 4096 or 64 MiB, a
    snapshot is written at once. That is so when a large namespace is deleted.
- **Requests that are not carried out say so.** Many routes of the modules for
  artifacts, deployments, rollouts, pipelines, feature flags, backups, clusters,
  runbooks, streams, dashboards and access requests answered success and did
  nothing. They answer 501 now, with a sentence that says what is not there yet.
  A script that went on after such a success stops there now. **Nothing was
  lost:** what those routes took was never kept. Whoever relied on a backup, a
  schedule or a quota from there has none, and never had.
  - Metrics and registrations of Unleash clients get 404. Flags are answered as
    before.
  - A runbook with commands, HTTP calls, Kubernetes actions, messages, waiting
    or conditions does not start. Before, it said that everything was done.
- The first page and `/api/modules` have the modules from the program. `served`
  says whether this server has the routes of a module, in place of `status`;
  `/api/health` and `/api/portal/health/all` say `served` for `healthy`.
  `/api/cache/health` says `not running`.
- `GET /admin/v1/upstreams/{upstream}/health` says `HEALTHCHECKS_OFF` for a
  target that nobody has looked at, and `UNHEALTHY` for one that the proxy
  leaves out.
- **The server has numbers for Prometheus** at `/metrics` on port 8080, for the
  administrator of the platform: requests, errors and times for each route of the
  front door, and memory, open files, processor and start of the process. The
  names are in `observability/metrics.txt`; how Prometheus reads them, and what
  to do about each alert, is in `docs/runbook/11-numbers-and-alerts.md`.
- The dashboards and alerts in `observability/` are those that the numbers of the
  server can fill. The other 90 pairs asked for names that nothing had, and are
  gone. The page `/admin/compliance` shows that of each crate.
- **People sign in with a name and a password.** The first start with this makes the
  administrator `admin` and writes the password into `first-admin.password` in
  the data folder, a file that only the user reads whom the server runs as. It
  goes away at the first sign-in, which asks for another password.
  - **The portal signs in with OpenID Connect**, an authorization code and PKCE,
    as `docs/adr/ADR-PORTAL-AUTH-001.md` says: a page without a session leads to
    `/auth/login`, that to the realm `cave-runtime` of the server itself, whose
    form has the name and the password, and back over `/auth/callback` to the page
    that was asked for. `/login`, `/api/auth/login` and `/api/auth/logout` are
    gone; signing out is `POST /auth/logout`.
  - The realm has `/.well-known/openid-configuration` and, below
    `/realms/cave-runtime/protocol/openid-connect`, `auth`, `token` and `certs`.
    The portal is its one client.
  - **The cookie of the session is encrypted** (ChaCha20-Poly1305), `HttpOnly`,
    `Secure` and `SameSite=Strict`. So a browser signs in with `https`, for which
    `CAVE_ALLOWED_ORIGINS` names the address, or at the computer of the server.
    Whoever comes by plain `http` from elsewhere gets a page that says so.
  - A change from a browser needs the token of the page, the value of the cookie
    `__Host-cave_csrf`, in the header `X-CSRF-Token` or in the field
    `csrf_token`. The server puts the field into every form of its pages. A
    request with a token in `Authorization` needs none.
  - **Fewer paths answer without a session or a token.** `/health`, `/ready`,
    `/livez`, `/api/health`, `/api/modules`, `/api/portal/health`, the parity
    figures, `/api/auth/whoami`, `/api/auth/password` and
    `/.well-known/acme-challenge/{token}` need one now. `/healthz` and `/readyz`
    are for programs that ask whether the server is there, and the image asks
    `/healthz`.
  - **Developer mode is a cargo feature**, `developer-mode`, that no release is
    built with. A program without it does not start with `CAVE_DEV_MODE=true`.
  - The log has a line `cave_runtime::audit` for what somebody with a session or a
    token changes, and for what their roles do not allow.
  - `/admin/people` in the portal and `cavectl user` add and remove people, set
    their roles, tenant and password, and disable them. They are in
    `people.json` in the data folder, passwords as Argon2id. A password has 15
    characters or more, of any kind. There is always one administrator.
  - Everybody changes their own password at `/account/password` or with
    `cavectl user passwd NAME --own`.
  - A session ends at the server: when somebody signs out, there or on all
    devices (`/account/sessions`), and all of a person when their password or
    roles change, or they are disabled or removed. It stays ended after a
    restart. A session at the portal ends when nobody uses it for eight hours,
    and after 24 hours in any case.
  - `docker login` takes the name and the password of a person. That is a
    session as well, for twelve hours, and ends with the others.
  - After three wrong tries the next ones from the same address wait, up to
    eight seconds, and after a hundred from everywhere all of them, up to two.
    They are looked at a few at once, one after the other; a change of a
    password for which there is no room gets 503.
    `CAVE_TRUSTED_PROXIES` names the proxies in front of the server,
    addresses or networks with commas between them: for a request from one of
    them the address is the one it has added to `X-Forwarded-For`.
  - Every server has people and sessions of its own, also in a cluster: whoever
    signs in at one is not signed in at the others. Servers that share a data
    folder share them.
  - The lines of `RUST_LOG=debug` about a request have its path without the
    query.
  - A server that cannot trust or read `people.json` starts without it, says so
    in the log, and nobody signs in with a password. It makes no new
    administrator.
- The server has no `/scim/v2/Users` any more. It had a list of its own, in memory,
  and nobody from it could sign in (ADR-RUNTIME-AUTH-INTERFACE-001, point 7).
- A sign-in at the registry ends with the token it began with, however often it
  is renewed. With `local-admin-127.0.0.1-8080.token` as the password that is
  two minutes at most, and a push that takes longer breaks off; before, it was
  twelve hours. For more, sign in as a person with the role `developer`, who
  stays signed in for twelve hours.
- The pages below `/admin/auth/` are for the administrator of the platform in
  the list of the routes as well. `/admin/auth` is for the one of a tenant too.
- A webhook with a wrong `X-Gitlab-Token`, or one that comes while there is no
  `CAVE_WEBHOOK_SECRET`, is refused before its body is read.
- The vault: who may write logins, how long a token lasts, and which settings
  are refused has changed. The changelog of cave-vault begins with what an
  operator has to change.
- Whoever has a token with a reserved name for the tenant hears that the name is
  reserved, and not that the role is not enough.
- The registry hears who writes, for its limits, and ends uploads that nobody
  goes on with.
- On the ports of a cluster an update or an apply that makes an object takes the
  right to create it, and roles and bindings can be written in YAML and
  protobuf.
- The ports of a cluster have the kinds that the controllers, the scheduler and
  a kubelet ask for. What a node writes to its own object and to the status of
  its pods has the limits of `NodeRestriction`.
- The TLS ports of a cluster send an answer at once (`TCP_NODELAY`). One that
  takes more than one packet came about 40 ms later before.
- The ports of a cluster ask a client over HTTP/2 once a minute whether it is
  there, and let it go when it does not answer for 20 seconds.
- Many can come at once. The ports 8080, 6443 and 2379 had room for 128
  connections that the server has not taken yet. When more came in one moment,
  the next ones waited for a second or two, and a request that came in pieces
  could lose its beginning, for which the answer is 400, or its connection. There
  is room now for as many as the system allows: on Linux `net.core.somaxconn`,
  4096 if nobody has set it.
- The apiserver on port 8080 and on the ports of a cluster has the objects, the
  patches and the subresources of Kubernetes 1.34, see the changelog of
  cave-apiserver. Who reads may read the schemas below `/openapi`; every write
  is for the administrator, as before.
- **etcd's own clients can use port 2379 of a cluster.** The port speaks HTTP/2
  when a client asks for it, and `etcdctl` and `kube-apiserver` find the gRPC
  services of etcd there, with a client certificate as before. The members are
  the nodes in `cluster.json` with their addresses. In a cluster of one node the
  keys of a lease go when its time is over. Which commands work is in
  `crates/compute/cave-etcd/CLIENTS.md`.
  - A record in the log has a checksum. One that a power failure has left with
    zeros in it is left out, and does not pass for another value. An older version
    can read nothing that this one writes into `etcd/wal.log`, so **make a copy of
    the data folder before the update**.
  - Leases are there after a restart, and their whole time begins anew. An older
    version cannot read a snapshot with leases: section 4.13 of the runbook says
    how to go back to one.
  - Users and roles are saved like keys.
  - A watch hears of a change when it is on the disk, and a reader is answered
    then.
- The layers that clients push are in a folder of the server,
  `cave-runtime-<id>`, in the folder for temporary files (`TMPDIR`), which needs
  the room for them. The server removes its folder when it ends, and a start
  removes those of servers that were killed.
  The files of the S3 store are there as well.
- `/api/erp/recruitment`, `/api/gateway/logs` and one robot account of a project
  are for the administrator of the platform.
- A request to `/s3` can be signed for the store instead of having a token: with
  AWS signature version 4, or as a URL from `/s3/presign`. The store checks it.
- A cluster has the last value of every key of its etcd after a restart, after a
  `kill -9` as well. Before, a restart could bring an older value of a key back,
  or a key that was deleted. **Make a copy of the data folder before the first
  start of this version.** That start goes through the whole log once, and the last
  values are there again. More is in
  `docs/runbook/04-kubernetes-infrastructure.md`, section 4.13.
  - The log of an older version can have a part of a record in its middle, after a
    full disk or a power cut, and it can lack changes that the snapshot has. The
    first start leaves the one out and takes the others from the snapshot, for
    etcd and for the apiserver. If a key is different afterwards from what it was
    in the snapshot, that stays as `snapshot.bin.kept-1` or
    `snapshot.json.kept-1`, and a line names it.
  - What a start cuts off the end of a log stays as `wal.log.cut-1`.
  - The log of etcd gets the changes of a moment with more than 4096 of them, or
    with a full disk, afterwards. If somebody empties it while the server runs, it
    goes on and gets every key. Before, it was filled with zeros, and what came
    behind them could not be read.
  - The revisions and versions of the keys go on where they were. They began
    anew at every start, and they decided what was repeated from the log.
  - 2379 answers a change when it is on the disk, and with a 500 that says so if
    it cannot be written there. Before, the answer came first, so the last
    changes before a `kill -9` could be missing, and most of a few thousand at
    once.
  - `etcd/wal.log` has a mark in front of every snapshot. It says from where on
    the revisions of the log can be compared. What an older version has written
    behind it is repeated in its order.
  - What a transaction or a delete of several keys has changed is one record in
    the log. After a `kill -9` or a power failure it is there as a whole or not
    at all.
  - A snapshot that cannot be read ends the start, that of etcd and that of the
    apiserver. The message names the file and what to do. Before, the cluster
    went on without what was in it.
  - The snapshot of every minute and the one at the end are written one after
    the other. They had the same draft, and one could take away what the other
    one had begun.
- A release has the server and `cavectl` for Linux on amd64 and arm64 and for
  macOS on arm64, with SHA-256 sums, a list of parts and an attestation. The
  image is built with a current Rust, for amd64 and arm64.
- **Every route on port 8080 is for somebody.** `src/front_door/table.rs` says
  for whom: everybody, whoever is signed in, whoever reads or writes, the
  administrator of a tenant, or the administrator of the platform, who is also
  the one for a route that is not in the table. `tests/fixtures/routes.txt` has
  all of them. Before, this was up to a list in `main.rs` and to each module.
  What a person has to change:
  - A token needs a role: `viewer` or `platform_viewer` reads, `developer` or
    `module_admin` reads and writes in the modules, `platform_admin` does
    everything, `auditor` reads logs, findings and incidents. The names may
    have a hyphen instead of the underscore. Etcd, the state of the cluster,
    pipelines, and whatever gives rights or has secrets are for
    `platform_admin`. A role that is not enough gets 403.
  - `tenant_admin`, `tenant_developer` and `tenant_viewer` need the tenant in
    the token, `tenant_id`. They are for the pages of the portal (the first
    one), the logs and the traces, and the server chooses the tenant there,
    whatever `X-Scope-OrgID` says.
  - Logs and traces need a token to be written and to be read, and so do the
    pages and figures of the portal except the first page, the sign-in, the
    health and the parity. A program that knows only a name and a password
    sends the token as the password (`Authorization: Basic`).
  - `docker login 127.0.0.1:8080` takes any name and a token as the password,
    in developer mode also a user of the sign-in page. It lasts for twelve
    hours. `push` needs a role that writes, `pull` one that reads.
  - `CAVE_WEBHOOK_SECRET` is the secret of the webhooks of the deployments and
    the pipelines: a request with a good `X-Hub-Signature-256` or
    `X-Gitlab-Token` needs no token.
  - A page of another origin gets an answer, and may change something, only if
    `CAVE_ALLOWED_ORIGINS` names its origin (`https://portal.example.com`, with
    commas between several). Whoever opens the portal by a name instead of an
    IP address or `localhost`, or through a proxy, has to name that origin too.
  - Every answer has a content security policy, `X-Content-Type-Options`,
    `X-Frame-Options` and `Referrer-Policy`. No other page can show the portal
    in a frame, and HTML from a module or from the object store runs nothing.
- The ports of a cluster know who is there, and what they may do. A cluster
  that exists goes on with its folder and its `admin.kubeconfig`; what its
  operator has to know is in `docs/runbook/04-kubernetes-infrastructure.md`,
  section 4.13.
  - 6443 and 2379 check the certificate of a client against `pki/ca.crt`. On
    2379 there is no connection without one. On 6443 it is nobody's: that may
    `GET` `/healthz`, `/livez`, `/readyz`, `/version` and
    `/api/v1/bootstrap/ca`, send the two `POST` of a new node, and gets 401 for
    the rest. Before, both ports asked nobody for a certificate.
  - The roles and bindings in the apiserver decide what somebody may do on 6443,
    at the moment of the request (`cave_apiserver::access`). 2379 is for
    `system:masters`, the administrator and the nodes of the control plane.
  - The nodes of a control plane show each other a certificate,
    `pki/peer.crt`, and the number in what they send is the one in it. What
    an older node sends is refused, as it shows none, so all nodes of a control
    plane have to be updated together.
  - Every client of these ports, `cluster join` and `cluster status` included,
    checks that the other side has a certificate of the cluster for the host in
    the address.
  - The first start puts the administrator's role and binding and four
    namespaces from `manifests/` into the apiserver, each of them once: what
    somebody deletes or changes there stays that way. `init` writes
    `manifests/rbac.yaml` as valid YAML; the file from before is read, too.
  - A certificate for a new node says its name and nothing else that stands in
    the request, and is for a client. The name is a DNS name in lower case.
  - A wrong token for new nodes gets one answer whatever is wrong with it, and
    is compared in constant time. One of fewer than 16 characters is none.
  - Private keys, `admin.kubeconfig`, `bootstrap-tokens.json` and the folder of
    a cluster are for their owner only. A start closes what is open to others
    and says so in the log, and does not go on if it cannot.
  - `cluster status` shows the administrator's certificate, so it can count the
    nodes, and asks etcd at the port that belongs to the one of the apiserver.
    With a kubeconfig that has no authority it ends with an error.
  - A cluster that cannot open its ports ends the program with the reason;
    before, the server went on without them. The folder that `--data-dir` or
    `CAVE_DATA_DIR` names is the only one that is looked at for a cluster;
    before, another one was used if there was none in it. With port 0 in
    `--advertise-address` the system picks both ports.
- A first start needs no setting, and is for the computer it is on:
  - The server listens on 127.0.0.1; it was every address of the computer.
    `--bind <address>` or `CAVE_BIND` names another one, which whoever needs
    the server from elsewhere has to do now; the image does. The log says which
    address it is, and what it means where others can reach it.
  - Without `CAVE_JWT_SECRET` the key for the tokens is `jwt.key` in the data
    folder (`--data-dir`, `$CAVE_DATA_DIR`, `$HOME/.cave`). The first start
    makes it, readable for its owner only. Before, the server stopped with a
    panic. A file that is damaged, open to other users or another user's ends
    the start, and so does a folder of another user, or a disk that would give
    the new file to others. The message names the file and what to do.
  - A `CAVE_JWT_SECRET` of fewer than 32 bytes ends the start (RFC 7518,
    section 3.2). Before, any text would do.
  - While the server runs it keeps a token beside the key, for the
    administrator at the same computer, in a file that is named for the address
    and the port of the server: `local-admin-127.0.0.1-8080.token`. It is good
    for two minutes and renewed when half of that is over. `cavectl` finds it
    there. A server that listens for other computers only writes none.
  - With `CAVE_DEV_MODE` the server signs and checks with another key than
    without it, made from the same `jwt.key` or `CAVE_JWT_SECRET`. A token that
    somebody has made with `CAVE_JWT_SECRET` does not count in this mode.
- Ctrl-C and SIGTERM end the server in order: it takes the file with the token
  away, writes the snapshots of a cluster and ends by that signal. Before,
  Ctrl-C did not end a server with a cluster folder, and SIGTERM ended it
  without the snapshots.
- The address of the project leads to its repository, `LordGnomish/cave-runtime`.
- `/healthz`, `/readyz` and `/livez` answer `ok` without a token. The first two
  needed one, and the third was only on the port of a cluster.
- The line `CAVE Runtime listening` in the log has an `address`, with the port
  in it; before, it had the `port` that was asked for. With `--port 0` that is
  the one the system has picked.
- Tracked under `parity.manifest.toml` — see `docs/PARITY_INDEX.md` for the
  current fill / honest ratios.
- `cave-runtime` starts itself as `cave-runtime container-monitor <folder>` for
  every container. That process stays as long as the container and outlives a
  restart. With systemd the unit needs `KillMode=process`; see
  `docs/containers.md`.
- The versions of the objects of the apiserver go on after a restart, above
  every version that was given before, also after a sudden end. For that:
  - `<data_dir>/apiserver/snapshot.json` has the form `{"resource_version": …,
    "highest_version": …, "items": […]}`. It is written at every start, too,
    before the ports are opened, and synced to the disk. The form before, the
    array of the objects alone, is still read. A program from before this
    change does not read the new form: it starts from `wal.log` alone, so it
    needs the whole log.
  - A start repeats only the records of the log that are newer than the
    snapshot. Before, it repeated all of them, which could bring back an older
    state of an object whose later records were missing.
  - Versions jump by a million at every start.
  - An `ApiserverUpsert` that Raft applies gets a version, is told to the
    watchers and is in the log; before, it was gone after a restart.

## [0.1.0] — 2026-05-22

Initial OSS launch (see ADR-148 — OSS launch history strategy).
The pre-launch history was squashed; see the workspace `CHANGELOG`
or `docs/oss-launch-final-audit-2026-05-19.md` for the launch audit.
