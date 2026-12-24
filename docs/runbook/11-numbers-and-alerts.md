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

In `cave_http_requests_total` the label `route` is the pattern of a route. It is
`refused` for a request that the front door has not let in, `none` where there
is no route, and `other` when the server has more than 5000 of these series
already. The status 499 is a client that has gone before there was an answer.

## Alerts

### CaveServerDown

Prometheus has got no numbers from the server for two minutes.

1. Does it run, and does it answer? `curl -i http://127.0.0.1:8080/livez` says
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
