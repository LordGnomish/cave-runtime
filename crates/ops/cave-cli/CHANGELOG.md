# Changelog — cave-cli

All notable changes to this crate are recorded here.
Format follows [Keep a Changelog](https://keepachangelog.com/) loosely;
versions track the workspace cadence rather than per-crate semver until
the runtime hits `v1.0`.

## [Unreleased]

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
- `--server` defaults to `http://localhost:8080`, the port `cave-runtime`
  listens on by default. It was port 3000, where nothing of this project is.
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
