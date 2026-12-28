# Changelog — cave-cri

All notable changes to this crate are recorded here.
Format follows [Keep a Changelog](https://keepachangelog.com/) loosely;
versions track the workspace cadence rather than per-crate semver until
the runtime hits `v1.0`.

## [Unreleased]

- Layers are unpacked within limits, and in a time that grows with their size.
  - A long name, a long link name, the PAX records of an entry and the map of a
    sparse file may have 1 MiB each, as with containerd. The error says which of
    them is larger. `diff::apply_layer` has the same limit.
  - An entry takes as long as it takes alone, whatever the layer deletes and
    however many folders it has.
  - The hard links of a layer may copy 64 GiB from the layers below.
  - Other layers are unpacked beside a large one, three at once at most. A layer
    that two images need is unpacked once, and the second image waits for it.
  - A layer counts when its files are on the disk. Before, a power cut could
    leave one with its name and with empty files.
  - When a layer cannot be unpacked because the disk has no inodes left, the
    error says so.
- The test of commands in a container works with BusyBox 1.37, whose `readlink`
  takes one file.
- Tracked under `parity.manifest.toml` — see `docs/PARITY_INDEX.md` for the
  current fill / honest ratios.
- Containers really run, apart from the computer, with an OCI runtime that has
  to be installed (`runc`, `crun` or `youki`). `docs/containers.md` says what is
  needed, what works and what does not yet. Before, the command of a container
  was a plain process of the computer.
  - `runtime::ContainerEngine` replaces the functions in `runtime`: create,
    start, state, wait, stop, kill, pause, resume, remove, exec, list, stats,
    processes, logs, update. `CriState` has it as `engine` in the place of
    `containers`, and `CriState::new` puts a state together.
  - A small process stays with every container, keeps its output and writes down
    how it ended. A program that uses this crate has to call
    `monitor::run_if_requested()` first of all in its `main`.
  - Containers are found again after a restart, with their true state. An end
    that nobody saw is unknown and has no exit code.
  - A pod sandbox whose files stand for no namespaces any more is not ready.
  - `wait` hears of an end also while the monitor of the container stands still.
  - `stop` uses the stop signal of the image and returns when the container has
    ended. `POST …/stop` and `…/kill` read `timeout` and `signal` from the
    request; before, they were always 10 and 15.
  - Where no container can run (not Linux, no root, no OCI runtime) every call
    says so, with the status 503. A made-up process, exit code or log is never
    shown.
  - Without a network for pods, attaching to one is an error (501), as are
    attaching to a container, streams and checkpoints. `NetworkReady` is false.
  - Errors have a status that fits: 404 for a container that is not there, 409
    for what its state does not allow.
  - A privileged container, and one with `add: [ALL]`, gets the capabilities
    that cave-runtime has itself. They are for root: another user in it has none.
  - A user or group that is a number is an id, also if the files of the image
    have an entry with that number as its name.
- Images: an index leads to the image for this computer, every registry can ask
  for a token, digests are checked on the whole way, blobs go to the disk while
  they are read, and the config of the image is used. Layers can be compressed
  with zstd. `docker.io/busybox` is `docker.io/library/busybox`.
- What a layer deletes from the ones below it is gone in the container. Layers
  are unpacked once and shared by all containers, with owner, mode and extended
  attributes.
- The log of a container is in the format of the CRI, is rotated without losing a
  line, and has a limit for its size. It is sent while it is read.
  - `limit_bytes` ends the answer after so many bytes, as `limitBytes` of
    Kubernetes does. Before, it left out the beginning.
  - `ContainerEngine::log_stream` and `log_v2::LogReader` read a log a part at a
    time. `ContainerEngine::logs` and `log_v2::read_logs` return up to 32 MiB and
    an error for more.
- No answer has a secret that was put in. `GET /api/cri/auth/credentials/{registry}`
  has `registry`, `scheme` and `username`; before, it had everything. The values
  in `spec.env` of a container are "(not shown)". What is wrong in a request with
  credentials or an environment is named and not repeated.
- Statistics are those of the cgroup, in both versions. `cpu_percent`,
  `memory_percent`, `usage_nano_cores`, `available_bytes` and
  `swap_available_bytes` are null when they are not known; before, they were
  zero.
- `Container` has `signal`, `oom_killed`, `message` and `sandbox_id`.
- A container that has ended is not started again: `check_start` allows only
  created ones.
- The crate has no unsafe code (`#![forbid(unsafe_code)]`).
- `pod_sandbox`: what the containers of a pod share. The namespaces for network,
  IPC and host name are files that are mounted, `/dev/shm` is one folder, and a
  pod with a shared namespace for processes has a small first process in it.
  `ContainerRequest` has `namespaces` to put a container there.
- `ContainerEngine::end_leftovers` ends what a container left running in a shared
  namespace for processes, and `ContainerEngine::keep_only` removes unpacked
  layers that nothing needs. Waiting for a container asks the OCI runtime only
  when the monitor of the container is gone.

## [0.1.0] — 2026-05-22

Initial OSS launch (see ADR-148 — OSS launch history strategy).
The pre-launch history was squashed; see the workspace `CHANGELOG`
or `docs/oss-launch-final-audit-2026-05-19.md` for the launch audit.
