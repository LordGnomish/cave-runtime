#!/usr/bin/env bash
# quickstart_smoke.sh — runs the lines of docs/quickstart.md that start the
# server, ask it and stop it, the way somebody does who has just built it.
#
# Usage:
#   scripts/quickstart_smoke.sh                            # target/release
#   scripts/quickstart_smoke.sh <cave-runtime> <cavectl>   # two other programs
#
# The server gets an empty home folder and a port the system picks, nothing of
# the caller's environment counts, and all of it is gone afterwards. It takes a
# few seconds and needs curl and jq. A line that is not on the page is not run:
# the page and this script have to change together.
#
# Exit 0 = it is as the page says, 1 = it is not, 2 = it could not be tried.

set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
PAGE="$ROOT/docs/quickstart.md"

case $# in
  0) SERVER=$ROOT/target/release/cave-runtime; CAVECTL=$ROOT/target/release/cavectl ;;
  2) SERVER=$1; CAVECTL=$2 ;;
  *) echo "usage: $0 [<cave-runtime> <cavectl>]" >&2; exit 2 ;;
esac
for tool in curl jq; do
  command -v "$tool" >/dev/null || { echo "missing: $tool" >&2; exit 2; }
done
for program in "$SERVER" "$CAVECTL"; do
  [ -x "$program" ] || { echo "missing: $program (cargo build --release)" >&2; exit 2; }
done

WORK=$(mktemp -d)
LOG=$WORK/server.log
PID=""
cleanup() {
  [ -z "$PID" ] || kill -9 "$PID" 2>/dev/null || true
  rm -rf "$WORK"
}
trap cleanup EXIT

fail() {
  echo "FAIL: $*" >&2
  [ ! -s "$LOG" ] || { echo "--- the end of the server's log:"; tail -n 15 "$LOG"; } >&2
  exit 1
}

# The environment of every program below. Not a function: in the background
# that would be a shell around the server, and `kill` would end the shell.
CLEAN=(env -i "PATH=$PATH" "HOME=$WORK/home" "CAVECTL=$CAVECTL")

on_the_page() {
  grep -qF -- "$1" "$PAGE" || fail "docs/quickstart.md does not have this line: $1"
  echo "\$ $1"
}

# page <line> [<text>...]: runs a line of the page, with the programs and the
# port of this run in the place of the ones it names. It has to end with 0 and
# to print every text.
page() {
  local line=$1 output code=0 text
  shift
  on_the_page "$line"
  line=${line//.\/target\/release\/cavectl/\"\$CAVECTL\"}
  line=${line//127.0.0.1:8080/127.0.0.1:$PORT}
  line=${line//127.0.0.1-8080/127.0.0.1-$PORT}
  output=$("${CLEAN[@]}" CAVE_SERVER="http://127.0.0.1:$PORT" bash -c "$line" 2>&1) || code=$?
  [ "$code" -eq 0 ] || fail "it ended with $code: $output"
  for text in "$@"; do
    case "$output" in
      *"$text"*) ;;
      *) fail "it does not say '$text': $output" ;;
    esac
  done
}

mkdir "$WORK/home"

# ── start ──────────────────────────────────────────────────────────────────
on_the_page './target/release/cave-runtime &'
"${CLEAN[@]}" "$SERVER" --port 0 >"$LOG" 2>&1 &
PID=$!
for _ in $(seq 300); do
  grep -q 'CAVE Runtime listening' "$LOG" && break
  kill -0 "$PID" 2>/dev/null || fail "the server has ended"
  sleep 0.1
done
ADDRESS=$(sed -n 's/.*CAVE Runtime listening","address":"\([^"]*\)".*/\1/p' "$LOG")
[ -n "$ADDRESS" ] || fail "the server does not listen after 30 seconds"
PORT=${ADDRESS##*:}
[ "$ADDRESS" = "127.0.0.1:$PORT" ] || fail "it listens on $ADDRESS"

# ── ask ────────────────────────────────────────────────────────────────────
page "curl -s --noproxy '*' --retry 9 --retry-connrefused --retry-max-time 30 http://127.0.0.1:8080/healthz" 'ok'
page './target/release/cavectl --help' 'Usage: cavectl'
page './target/release/cavectl etcd put /hello world'
page './target/release/cavectl etcd get /hello' '/hello' 'world'
# The page says that there is no module in it yet.
page 'echo "Authorization: Bearer $(cat ~/.cave/local-admin-127.0.0.1-8080.token)" | curl -s --noproxy '"'*'"' -H @- http://127.0.0.1:8080/api/portal/parity | jq' '"modules"' '"total": 0'
# With the file that the page names, for another program than cavectl.
TOKEN=local-admin-127.0.0.1-8080.token
grep -qF "cat ~/.cave/$TOKEN" "$PAGE" || fail "docs/quickstart.md does not name $TOKEN"
TOKEN=$WORK/home/.cave/${TOKEN/8080/$PORT}
[ -s "$TOKEN" ] || fail "there is no $TOKEN"
echo "Authorization: Bearer $(cat "$TOKEN")" |
  curl -sf --noproxy '*' -H @- -o /dev/null "http://127.0.0.1:$PORT/api/v1/namespaces" ||
  fail "the server does not take the token in $TOKEN"

# ── nobody else can ────────────────────────────────────────────────────────
# Every other address this computer has. On Linux 127.0.0.2 is one, too.
others=$(hostname -I 2>/dev/null || ifconfig 2>/dev/null | awk '$1 == "inet" {print $2}' || true)
tried=""
for ip in 127.0.0.2 $others; do
  [ "$ip" != 127.0.0.1 ] || continue
  case $ip in *:*) url="http://[$ip]:$PORT/healthz" ;; *) url="http://$ip:$PORT/healthz" ;; esac
  if curl -g -s --noproxy '*' --max-time 5 -o /dev/null "$url"; then
    fail "the server answers on $ip"
  fi
  tried="$tried $ip"
done
echo "no answer on:$tried"

# ── stop ───────────────────────────────────────────────────────────────────
on_the_page 'kill %1'
kill %1
code=0
wait "$PID" || code=$?
PID=""
# 128 and the number of SIGTERM.
[ "$code" -eq 143 ] || fail "the server ended with $code"
if curl -s --noproxy '*' --max-time 5 -o /dev/null "http://127.0.0.1:$PORT/healthz"; then
  fail "something still answers on $ADDRESS"
fi
[ ! -e "$TOKEN" ] || fail "the server has left $TOKEN behind"

echo "PASS — the quickstart works as it is written"
