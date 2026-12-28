# Runbook 11: the numbers of the server, and what an alert means

The server says at `/metrics` how it is. This page tells how Prometheus gets
the numbers, and what to do about each alert in
[`observability/alerts`](../../observability/alerts). Every name is in
[`observability/metrics.txt`](../../observability/metrics.txt), and why they are
so is in [ADR-RUNTIME-METRICS-001](../adr/ADR-RUNTIME-METRICS-001.md).

## Reading the numbers

`/metrics` is for the administrator of the platform. The server keeps a token
for the administrator at this computer in its data folder (`~/.cave`, if nothing
else is set), and a new one takes its place about every minute:

```bash
curl -s -H "Authorization: Bearer $(cat ~/.cave/local-admin-127.0.0.1-8080.token)" \
  http://127.0.0.1:8080/metrics
```

For a Prometheus on the same computer, which reads the file anew each time:

```yaml
rule_files:
  - /path/to/cave-runtime/observability/alerts/*.yml
scrape_configs:
  - job_name: cave-runtime
    authorization:
      credentials_file: /home/user/.cave/local-admin-127.0.0.1-8080.token
    static_configs:
      - targets: ["127.0.0.1:8080"]
```

Prometheus has to run as the user of the server, or as root: nobody else can
read the file, and whoever can is an administrator of the platform. The name of
the job has to be `cave-runtime`, because the alerts look for it. The dashboards
are in [`observability/dashboards`](../../observability/dashboards), for
"Import" in Grafana.

The ports of a cluster have `/metrics` too. That of etcd (2379) shows what an
etcd shows, for whoever may use it, by the certificate:

```bash
CAVE=~/.cave
curl -s --cacert "$CAVE/pki/ca.crt" --cert "$CAVE/pki/admin.crt" \
  --key "$CAVE/pki/admin.key" https://127.0.0.1:2379/metrics
```

A dashboard for etcd works with it. The same numbers are at 8080, so one job is
enough; with two, a sum over all jobs counts them twice.

In `cave_http_requests_total` the label `route` is the pattern of a route. It is
`refused` for a request that the front door has not let in, `preflight` for the
question of a browser what a page of another origin may do, `none` where there is
no route, and `other` when the server has more than 5000 of these series
already. The status 499 is a client that has gone before there was an answer.

## The lines about requests in the log

A line of `cave_runtime::audit` says who has done what (`done`), or was not let
do it (`refused`), and why. `gone` is a client that has not waited for the
answer. For somebody with a session or a token there is one each time, and so
there is for everything that was done.

The others without a session have one line for the same client, route and answer
in a minute. If there were more of them, a second line comes when the minute is
over, with their number in `again`. So the number of requests is that of the
lines and of `again` together, and `cave_log_lines_folded_total` counts what is
in `again`. The log looks after 1000 such lines at once; the requests of more
clients are counted together.

## Alerts

### CaveServerDown

Prometheus has got no numbers from the server for two minutes.

1. Does it run, and does it answer? `curl -i http://127.0.0.1:8080/healthz` says
   `ok` without a token.
2. If it does, Prometheus is not let in: its page "Target health" shows a 401 or
   403. Look whether the file of the token is there and whether Prometheus may
   read it. The file has the port in its name.
3. If it does not, read the end of its log. It says why it does not start. Start
   it again.

### CaveServerRestarts

The server has started three times or more within an hour.

1. The end of the log before each start says why it has ended. Without a last
   line it was ended from outside: `journalctl -k | grep -i 'out of memory'`
   shows whether the system has taken the memory back.
2. The panel "Memory" shows whether it grew before each start.

### CaveServerErrors

More than one request of 20 has got a 5xx for ten minutes.

1. The panel "Errors by route" names the routes. One route is a trouble of its
   module; many at once are one of the server or of its disk.
2. Look for the time in the log, and at the free space of the data folder:
   `df -h ~/.cave`.

### CaveServerSlow

One request of 100 has waited for more than five seconds, for ten minutes.

1. The panel "The slowest routes" names them. What only one route has is a
   trouble of its module.
2. If all are slow, compare the panels "Processor" and "Requests without an
   answer yet": a processor in full use is too much work, and one without work
   means that the server waits, mostly for its disk (`iostat -x 5`).

### CaveServerOpenFiles

The server has more than 80 % of the open files that it may have. With 100 % it
takes no connection and writes no file any more.

1. Connections count, too. `ss -tnp | grep cave-runtime` shows who has them.
2. If they are needed, raise the limit (`LimitNOFILE=` in the unit of systemd,
   or `ulimit -n`), and start the server again.
3. If their number grows without more clients, keep what
   `ls -l /proc/<pid>/fd` says and open an issue with the kinds of files,
   without their names.

### CaveNoLeader

A node of a cluster knows no leader. Changes of etcd get 503 there; what is in
the stores can still be read. The objects of the apiserver are each node's own
([section 4.13](04-kubernetes-infrastructure.md)): changes of them are taken, and
stay on that node.

1. More than half of the nodes have to run and to reach each other at the port
   of the apiserver. The panel "Other nodes that are heard" shows whom each of
   them hears: see [CaveNodeGone](#cavenodegone).
2. If only one node has no leader and the others have one, it is cut off from
   them. Look at its network, and at its certificate for the others:
   `openssl x509 -enddate -noout -in <data folder>/pki/peer.crt`.
3. If the nodes hear each other and none leads, look in their logs for
   `raft rpc` with `non-2xx` or `failed`: it names the reason.

### CaveNoMajority

A node hears so few of the others that they are not more than half of the
cluster together with it. No change of etcd is carried out: it gets 504 after
five seconds. If this node was the leader it goes on saying that it leads, so
there does not have to be a [CaveNoLeader](#cavenoleader).

1. Start the nodes that are gone, or mend the network between them:
   [CaveNodeGone](#cavenodegone) names them.
2. Do not take nodes out of `cluster.json` to get a majority. The nodes that are
   gone can have changes that the others do not have.

### CaveRaftStopped

The part of the server that sends the messages of Raft has ended on this node,
which it does when the node cannot write down its vote. The node still answers
the others, but never leads, and a leader that it was does not come back by
itself.

1. The log has `raft consensus driver ended` with the reason. Most often there is
   no room on the disk ([CaveDiskAlmostFull](#cavediskalmostfull)), or
   `raft/state.bin` in the data folder cannot be written.
2. Mend that, and start the server again. As long as more than half of the nodes
   run, the cluster goes on in the meantime.

### CaveLeaderChanges

A leader that the others do not hear for 150 to 300 ms is replaced.

1. Look at "Time until a change is on the disk": the leader writes before it
   sends, so a slow disk makes it silent. See [CaveDiskSlow](#cavediskslow).
2. Look at the processor of the nodes, and at the time a packet takes between
   them (`ping`).

### CaveNodeGone

A node has not heard another one for five seconds or longer, for a minute.
`Remote` is the number of the node in `cluster.json`, in hexadecimal.

1. Does the other node run? Start it if not. Until then the cluster works as
   long as more than half of the nodes are there.
2. If it runs, ask it from the node that does not hear it:
   `curl -k https://<address of the other node>/livez`. No answer is a matter of
   the network or a firewall.
3. If it answers, its certificate does not count here, or the one of this node
   does not count there. The logs of both say `raft rpc` with the reason.

### CaveProposalsFail

Changes were proposed and not applied within five seconds, or the leader could
not write them down.

1. If there is [CaveNoLeader](#cavenoleader) or [CaveNodeGone](#cavenodegone),
   begin with it.
2. If the log of the leader has `persistent save failed`, its disk does not take
   `raft/state.bin`: see [CaveDiskAlmostFull](#cavediskalmostfull).
3. Else a node takes long to answer: see [CaveDiskSlow](#cavediskslow) on each
   of them. Whoever has got a timeout does not know whether the change comes
   later, and has to read before it writes again.

### CaveStoreNotWritten

Something that has changed is in the memory of the server and not in the log on
the disk. If the server ended now, it would be gone.

1. Do not end the server. Look at the disk: `df -h <data folder>` and the
   messages of the system, `journalctl -k`.
2. Make room, see [CaveDiskAlmostFull](#cavediskalmostfull). The next snapshot
   has what is missing, within a minute.
3. The panel "Age of the snapshots" shows that it was written. With a disk that
   is broken, end the server only when the data folder is copied.

### CaveDiskSlow

One change of 100 takes longer than half a second to get to the disk. Every
change waits for that.

1. `iostat -x 5` shows how busy the disk is, and `iotop` who uses it.
2. Move what else writes there to another disk, or the data folder to a faster
   one: with the server stopped, copy the folder with `cp -a`, and start it with
   the new `--data-dir`.

### CaveDiskAlmostFull

Less than a tenth of the disk of the data folder is free. Without room there is
no snapshot and no change.

1. `du -xh <data folder> | sort -h | tail` shows what is large. The panel "Size
   of the files" shows which of them grow.
2. Remove what does not belong to the cluster, or make the disk larger.
3. Remove none of the files of the data folder. The logs have every change since
   the cluster was made; how they and the snapshots belong together is in
   [section 4.13](04-kubernetes-infrastructure.md).

### CaveSnapshotOld

A snapshot is written every minute, and the last one is older than ten.

1. The log of the server says why: look for `snapshot failed` and `is not on the
   disk`.
2. Look at the room on the disk, and at the owner of the data folder. The server
   writes a draft beside the snapshot (`.tmp`) and needs room for both.
3. Nothing is lost while the log is written ([CaveStoreNotWritten](#cavestorenotwritten)
   says when it is not). A start takes longer, because it repeats the log.

### CaveSnapshotMissing

The data folder does not have `etcd/snapshot.bin` and
`apiserver/snapshot.json`, both of which are written every minute.

1. `ls -l ~/.cave/etcd ~/.cave/apiserver` shows which one is missing.
2. If it was never written, the log says why, as for
   [CaveSnapshotOld](#cavesnapshotold).
3. If somebody has taken it away, leave the server running: it writes a new one
   from its memory. With a start before that, the server has only what is in the
   log.

### CaveWatchLags

A client of etcd takes the events of its watch more slowly than they come, and
has been 1000 revisions behind or more for ten minutes. It holds up nobody else
and misses nothing, but what it knows is old; and if what it has not read is
compacted, its watch ends and it has to begin anew.

1. `ss -tnp | grep 2379` shows the clients. The one with much in `Send-Q` is the
   one that does not read.
2. Look at that program: at its processor and its log. Start it again if it
   hangs.
3. If it runs well and is only slow, let it watch less: one prefix and not all
   keys.

### CaveCertificateEnds

A certificate in `pki/` of the data folder ends within three weeks. After its
end nobody can connect to the port that shows it, and who shows it is nobody.
`cluster init` makes them for a year, and the authority (`ca`) for ten.

`peer` is made anew by a start of the server when less than 30 days are left, if
`pki/ca.key` is there: start the server again, one node after the other.

For the others, make new ones with the same authority in an empty folder. Take
the name of the cluster and the address from `cluster.json`:

```bash
CAVE=<data folder>; NEW=$(mktemp -d)
mkdir "$NEW/pki" && cp -p "$CAVE"/pki/ca.{crt,key} "$NEW/pki/"
cave-runtime cluster init --reuse-existing-ca --data-dir "$NEW" \
  --cluster-name <cluster_name> --advertise-address <advertise_address>
```

Stop the server, and put them in the place of the old ones:

```bash
for name in apiserver etcd admin kubelet scheduler controller-manager; do
  cp -p "$NEW/pki/$name".{crt,key} "$CAVE/pki/"
done
cp -p "$NEW/kubeconfig/admin.kubeconfig" "$CAVE/kubeconfig/"
rm -r "$NEW"
```

Start it again. Whoever has a copy of `admin.kubeconfig` needs the new one. Do
not copy anything else: `sa.key`, the tokens and `cluster.json` of the new
folder belong to another cluster.

The authority itself cannot be made anew this way. All certificates of the
cluster are signed by it, so that needs a new cluster.

### CavePartNotReady

With `--run-pods` the server is a node, and each part of that runs on its own:
the network of the pods, its policies, the way to other nodes, services, names,
the kubelet, the controllers and the scheduler. One of them has not been ready
for ten minutes.

1. `/health` names the parts and how each is. It is asked like `/metrics`
   [above](#reading-the-numbers), with a token. The log has the reason, as
   `it is not ready:` or `starts again in`, with the name of the part.
2. The parts wait for `network`: if it is not ready, mend that first.
3. A program or a part of the kernel that is missing is in
   [runbook 06](06-one-computer.md) with the package it is from.

### CavePartRestarts

A part has ended and started again more than four times within an hour. In
between it does its work, so nobody may have noticed.

1. The log has `starts again in` with the name of the part and the reason.
2. If the reason is `it panicked`, that is a mistake in the program: please
   report it with these lines.

### CavePodNetworkTrouble

The network of the pods works, but something is not as it should be, for a
quarter of an hour.

1. The log has a line `the network of the pods:` for each thing that is wrong,
   with what it means. It says it once, when it begins.
2. Often another program has changed the rules of the firewall or the bridge. The
   server mends its own every half a minute; what belongs to others it only
   names.

### CaveNobodySignsIn

The server has not had its people for five minutes. Whoever is signed in is out
as well. Programs with a token go on.

1. The log says why: `people.json` is open to others, damaged, or of a newer
   cave-runtime.
2. If it is open to others, `chmod 600 ~/.cave/people.json` as the user of the
   server is enough, and the server reads it again by itself. If there was no
   data folder at the start, or the server has started without its people, start
   it again.
3. A damaged file has to come from a backup. Without the file the next start makes
   a new administrator and has no other people.

### CaveWrongPasswords

For five minutes more than one wrong password has come in a second. From a hundred
on that the server has not forgotten yet everybody waits for a second at the
sign-in, and from two hundred on for two. Nobody is locked out.

1. The log has the address of each: `a wrong try to sign in`. If they all have one,
   and it is the one of a proxy, name the proxy in `CAVE_TRUSTED_PROXIES`.
2. A program with an old password is the common reason. Give it a new one.
3. An address that has nothing to do here can be kept out at the proxy or the
   firewall.
