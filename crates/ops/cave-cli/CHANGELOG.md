# Changelog — cave-cli

All notable changes to this crate are recorded here.
Format follows [Keep a Changelog](https://keepachangelog.com/) loosely;
versions track the workspace cadence rather than per-crate semver until
the runtime hits `v1.0`.

## [Unreleased]

- **280 commands are gone, and 258 are left.** The server has no route for what
  they asked, so each of them ended with 404. Among them are all commands of
  `vault`, `lakehouse`, `flux`, `spark`, `jupyter`, `mlflow`, `identity`,
  `permission` and `workflows`, and those of `auth` but for `sessions` and
  `users`. `cavectl --help` has what is left. A script that calls one of them
  gets a usage error now, exit code 2.
- `flags list` and `delete`, `incidents ack`, `slo list` and `budget`, `backup
  list`, `ai-obs costs` and `models`, `mesh policies` and `kamaji tcp-list` ask
  for the routes that the server has.
- The library has what the program uses: `client`, `exit_code` (it was in
  `watch`) and `kube`. What nothing called is gone.
- `cavectl` offers `X25519MLKEM768` first for the key exchange of TLS.
- `cavectl user list|add|passwd|roles|disable|enable|sign-out|remove` is for the
  people who can sign in to the server. `passwd NAME --own` changes one's own
  password, with the present one. A password is typed at the terminal without
  being shown, or comes on standard input or from `--password-file`, and never
  stands in the command line. It goes to the server that was named and to no
  other one. New dependency of this crate: `nix`, for the
  terminal.
- `cavectl get`, `describe`, `apply` and `delete` know leases, endpoint slices,
  disruption budgets, controller revisions, replication controllers, CSI nodes
  and the events of `events.k8s.io`.
- `cavectl kubelet` has no `assign`, `start`, `stop` and `remove` any more. A
  kubelet takes its pods from the apiserver, and the server answers these calls
  with 501.
- `cavectl apply -f`, `get`, `describe` and `delete` for the objects of
  Kubernetes. `cavectl apiserver` has the same verbs.
  - `apply` takes files, directories and the standard input, in YAML or JSON,
    and lets the server apply them (server-side apply). A field that somebody
    else has set to another value is a conflict, exit code 5;
    `--force-conflicts` takes it over. `--dry-run` changes nothing.
  - `get` shows the table the server makes, with `--wide` every column, and
    `-l` selects by labels. An empty list is `No resources found` on standard
    error. With `--format json` or `yaml` it is the whole object, as before.
  - `delete -f` deletes what is in a manifest. `delete` waits until the objects
    are gone, and `--no-wait` does not.
  - After an object that is refused the others are still tried. The exit code
    is the one of the last error.
- `apiserver get`, `describe` and `delete` know network policies, storage
  classes and the four kinds of access rules, and names like
  `deployments.apps`.
- `apiserver create-namespace` works; the server refused what it sent.
- An error that the server answers in JSON with a `message`, as the etcd API
  does, is shown as that message.
- Without `--token` or `CAVE_TOKEN` a server on the same computer gets the token
  that `cave-runtime` keeps for it in its data folder, `$CAVE_DATA_DIR` or
  `$HOME/.cave`. The file is named for one address and one port, and what is at
  another one does not get the token. `localhost` is 127.0.0.1 whatever a name
  server says, or `::1` if only that one has a file. A `CAVE_TOKEN` that is
  empty counts as none.
- A token goes only to the scheme, the host and the port in `--server`. Before,
  it also went to the address a server named as the leader of its cluster
  (503 with a `Location`); the request goes there without it now.
- An answer that sends a request on to another server (3xx with a `Location`)
  is an error that names that server. Before, the request went there. Within
  the server that was named it still goes on, ten times at most.
- A user and a password in the address of `--server` are the only thing a
  request has to show: neither `CAVE_TOKEN` nor the token of the server goes
  along with them. Before, a request with both had two `Authorization` headers.
  They are not in the messages of `cavectl` any more.
- A request to the same computer does not go through the proxy that
  `HTTP_PROXY` or `ALL_PROXY` names.
- After a 401 the message says which file has no token, cannot be read or has
  one that the server does not take, and what to do. `HttpError` has the new
  field `advice` for that.
- The help does not show the value of `CAVE_TOKEN`.
- An answer of the server that is not 2xx is an error for every command: the
  status and the reason the server gives go to standard error, nothing to
  standard output, and the exit code is the one `cavectl::watch` lists: 3 for
  401 and 403, 4 for 404, 5 for 409, 6 for 5xx, 1 for any other. It was 0.
  `ApiClient` returns a `client::HttpError`; before, it printed the message
  itself and returned `Ok(())`.
- A server that cannot be reached gives exit code 6; it was 1.
- `parity init` with an upstream that is not `org/repo`, or an output it
  cannot write, and `local-llm daemon start` with a daemon that fails end
  with 1; it was 0.
- `--server` defaults to `http://127.0.0.1:8080`, where `cave-runtime` listens
  by default. It was port 3000 of `localhost`, where nothing of this project
  is.
- `etcd get` shows the keys and their values. The table was a count of them;
  in JSON and YAML each was a list of numbers, now it is the base-64 text
  that etcd's JSON API has.
- `etcd get`, `del` and `watch` with `--prefix` and an empty key are for every
  key.
- `apiserver get <resource> -A` (`--all-namespaces`) lists the resource of
  every namespace.
- `apiserver get` and `delete` take `pvs` and `pvcs`, which the help named,
  and a name with a `?`, a `#` or a `/` in it is one name. It was cut there,
  and `delete` took the object with the shorter name.
- `sbom generate` and `parity init` take `--version`. A debug build stopped
  with a panic, because the option clashed with the one that prints the
  version of `cavectl`.
- The commands that `parity init` and `local-llm` print to go on with start with
  `cavectl`. They named a program `cave`, which there is not.
- Tracked under `parity.manifest.toml` — see `docs/PARITY_INDEX.md` for the
  current fill / honest ratios.

## [0.1.0] — 2026-05-22

Initial OSS launch (see ADR-148 — OSS launch history strategy).
The pre-launch history was squashed; see the workspace `CHANGELOG`
or `docs/oss-launch-final-audit-2026-05-19.md` for the launch audit.
