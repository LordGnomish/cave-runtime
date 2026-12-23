# Changelog — cave-cli

All notable changes to this crate are recorded here.
Format follows [Keep a Changelog](https://keepachangelog.com/) loosely;
versions track the workspace cadence rather than per-crate semver until
the runtime hits `v1.0`.

## [Unreleased]

- `cavectl user list|add|passwd|roles|disable|enable|sign-out|remove` is for the
  people who can sign in to the server. `passwd NAME --own` changes one's own
  password and needs no token. A password is typed at the terminal without
  being shown, or comes on standard input or from `--password-file`, and never
  stands in the command line. It goes to the server that was named and to no
  other one. New dependency of this crate: `nix`, for the
  terminal.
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
