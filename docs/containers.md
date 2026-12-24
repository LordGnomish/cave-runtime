# Containers

cave-runtime runs containers with an OCI runtime, a program that has to be
installed on the computer. This page says what a computer needs for that, what
works, and what does not work yet.

The code is in `crates/compute/cave-cri`. Why the kernel is left to a program
outside is in
[ADR-RUNTIME-SANDBOX-NO-FFI-001](adr/ADR-RUNTIME-SANDBOX-NO-FFI-001-no-unsafe-kernel-out-of-process-policy.md).

## What a computer needs

| | |
|---|---|
| Linux 5.6 or newer | On other systems cave-runtime starts, and every call for a container answers that containers need Linux. |
| root | An ordinary user gets an error that says so. |
| `runc`, `crun` or `youki` | Looked for in this order, in `PATH` and in `/usr/local/sbin`, `/usr/local/bin`, `/usr/sbin`, `/usr/bin`, `/sbin` and `/bin`. Tried with `runc` 1.5.3 and `crun` 1.14.1, not with `youki`. |
| overlayfs | Part of every usual kernel. The folder for the state must not be on an overlayfs itself, so inside a container it needs a volume of its own. |
| cgroups, version 1 or 2 | With the controllers `cpu`, `memory` and `pids`. `crun` wants one version alone and not both next to each other. Tried with both versions, except for limits, usage and the end for memory on version 2: the computer at hand had no such controllers there, so only the reading of the numbers is tested. |
| the folder of the state on a disk | `/var/lib/cave`. Its path may not have `,`, `:` or `\` in it. |

`GET /api/cri/status` shows whether containers can run here. If not, the
condition `RuntimeReady` is false and its message says why. The image that the
`Dockerfile` of this repository makes has no OCI runtime, so no containers run
in it.

### With systemd

A service that is stopped takes all of its processes with it, and the monitors
of the containers are among them. The containers would go on, but nobody would
keep their output or see how they end. The unit needs

```ini
[Service]
KillMode=process
Delegate=yes
```

The cgroups are made directly and not through systemd.

### Settings

| Variable | Meaning |
|---|---|
| `CAVE_OCI_RUNTIME` | The absolute path of the OCI runtime. No other one is used then. |
| `CAVE_ROOT_DIR` | The folder for images, layers and containers instead of `/var/lib/cave`. What the OCI runtime writes down is then in `run` below it and not in `/run/cave`. |

One cave-runtime looks after a folder. A second one with the same folder gets
an error.

## What works

- **Images** from registries that speak the distribution specification, with or
  without a token or a password (tried with Docker Hub, quay.io, ghcr.io and
  mcr.microsoft.com): an index leads to the image for this computer, all digests
  are checked, layers may be compressed with gzip or zstd. Entrypoint, command,
  environment, user, working directory and stop signal of the image are used.
- **The root file system**: the layers are unpacked once and shared by all
  containers of an image. What a layer deletes from the ones below is gone. What
  a container writes is its own. A layer counts when its files are on the disk,
  so there is no half of one after a power cut.
- **The container**: namespaces for processes, network, mounts, host name and
  IPC; the default seccomp profile and capabilities; user and groups by name or
  number, where a number is always an id; `runAsNonRoot`; a root file system that
  can only be read; added and dropped capabilities; privileged containers, which
  get the capabilities that cave-runtime has itself; mounts of folders and files,
  and tmpfs; limits for memory, processors and processes; `/etc/hosts`,
  `/etc/hostname` and `/etc/resolv.conf`.
- **Its life**: create, start, stop, kill, pause, go on, remove; run a command in
  it; usage and processes; change its limits.
- **Its log** in the format of the CRI, with rotation, at
  `<state>/log/containers/<id>.log` or where the caller wants it. It is sent
  while it is read, so its size does not matter; `tail`, `since_time`,
  `until_time` and `limit_bytes` choose a part of it. Only an ordinary file is a
  log. If a link or a pipe has its name, reading it is an error.
- **Its end**: exit code or signal, start and end, and whether the kernel ended
  it because of memory.
- **A restart of cave-runtime**: containers go on, and are found again.
- **Secrets** that were put in are used and not shown. The answer about stored
  credentials has the registry, the scheme and the user name, and a container is
  shown with the names of its environment and without the values. Arguments of a
  command are shown as they are.

### What an image may take

cave-runtime unpacks the layers itself, beside everything else that it does. An
image that asks for more than this is refused, and the error says what is too
large.

| | |
|---|---|
| layers of an image | 500 |
| a layer as the registry sends it | 32 GiB |
| a layer when it is unpacked | 64 GiB. As much again may its hard links copy from the layers below. |
| a long name, a long link name, the PAX records of an entry, the map of a sparse file | 1 MiB each, as with containerd |
| the window of a zstd frame | 128 MiB |
| files | As many as the disk has inodes. When all are taken, the error says so and how many there are. |

Three layers are unpacked at once, for all images together. Other images do not
wait for a large one, and a layer that two of them need is unpacked once.

## What does not work yet

- **A network for pods.** A container has a network of its own in which there is
  nothing but a loopback interface, or the network of the computer
  (`network_mode: "Host"`). `NetworkReady` is false, and attaching a container
  to a network is an error.
- Terminals, input for a container or a command, attaching to a running
  container, and streams over a connection that stays open. A command that runs
  to its end works.
- Following a log while it grows.
- Volumes that an image asks for with `VOLUME`: the folder is part of the
  container like any other.
- Layers with the type `application/vnd.docker.image.rootfs.diff.tar.zstd`, and an
  index in which something that is no image comes before the image for this
  computer.
- Pod sandboxes through `/api/cri`. Those of the kubelet are real, see
  [Pods](pods.md), and are not shown there.
- Removing layers and images from the disk through `/api/cri`. An image can be
  forgotten, its files stay. The kubelet removes those it does not need. The
  list of images is empty after a restart; the next pull finds the files.
- Checkpoints: they need CRIU, and nothing calls it.
- User namespaces, a default profile for AppArmor, systemd as the owner of the
  cgroups.
- Containers without root.

Where there is a call for one of these it answers with an error, with one
exception: pod sandboxes and snapshots are only written down in the memory of
cave-runtime, and the address a sandbox shows belongs to nobody.

## How it works

For every container there is one process of cave-runtime that stays with it, its
monitor: `cave-runtime container-monitor <folder>`. It is not a command for
people and not in the help. The monitor has the OCI runtime create the
container, copies its output into the log, waits for its end and writes down
how it ended. Then it ends too. In the same way `cave-runtime container-exec
<folder>` waits for a command in a container. The rest is done by cave-runtime
itself, which calls the OCI runtime for it.

What is known about a container is in `<state>/containers/<id>`, a folder that
only root can read:

| | |
|---|---|
| `container.json` | What it was made from. Written last: a folder without it is a container that was half made, and is removed at the next start. |
| `bundle/config.json` | The specification for the OCI runtime. |
| `merged`, `upper`, `work` | The root file system. `upper` has what the container wrote. |
| `created.json`, `started.json`, `ended.json`, `exit.json` | The process, the start and the end; the last one when all output is in the log too. |
| `failed.json`, `monitor.log` | Why a container was not created, and what the monitor had to say. |

If something ends or stands still that should not:

| What | What follows |
|---|---|
| cave-runtime | Nothing for the containers. The next one finds them. A container that was just being made is removed then. |
| the OCI runtime, while it creates a container | Creating fails with its error, and everything is removed. |
| the OCI runtime, during another call | The call fails with its error. The state that is shown is asked for again every time. |
| the monitor | The container goes on. Its state has a message that its output is not kept any more. When it ends, its state is `Stopped` without an exit code, and the message says that the end is unknown. A program that writes to an output nobody reads gets the signal `SIGPIPE`. |
| the computer | The containers are `Stopped` after the next start. If the end was not written down before, it is unknown. A layer that was being unpacked is unpacked again. |
| the disk of a log | The container goes on, and waits when the pipe for its output is full. If it ends, it is shown as `Stopped` with its exit code after five seconds, and a message says that its last output is not yet in its log. After a minute that output is given up and counted as lost. The container can be removed when the disk goes on. |

## Trying it out

```console
$ cargo build -p cave-cri --example run
$ sudo CAVE_ROOT_DIR=/var/tmp/cave-try target/debug/examples/run \
      docker.io/library/busybox:latest sh -c 'echo "pid $$ on $(hostname)"; exit 3'
sha256:62fb3ecf4ae7be92598fb8f9baabdfe99be22799b3785ae9eb8e84969982ecc8 has 1 layers
pid 1 on 76fe0e5d-3c2
$ echo $?
3
```

The tests in `crates/compute/cave-cri/tests` need root and an OCI runtime where
a container runs. Without them each writes a line that begins with `LEFT OUT`
and says what is missing:

```console
$ sudo -E cargo test -p cave-cri --test containers --test containers_rest
```
