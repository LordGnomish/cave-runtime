#!/usr/bin/env bash
# image_smoke.sh — tries the image the way docs/quickstart.md uses it.
#
# Usage:
#   docker build -t cave-runtime . && scripts/image_smoke.sh cave-runtime
#
# The server runs as its own user and answers through a published port, a
# volume keeps its key when another container takes the place of the first, and
# SIGTERM ends it within ten seconds. The containers and the volume get names of
# this run and are gone afterwards. It needs docker and curl.
#
# Exit 0 = the image does that, 1 = it does not, 2 = it could not be tried.

set -euo pipefail

[ $# -eq 1 ] || { echo "usage: $0 <image>" >&2; exit 2; }
IMAGE=$1
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
for tool in docker curl; do
  command -v "$tool" >/dev/null || { echo "missing: $tool" >&2; exit 2; }
done
docker image inspect "$IMAGE" >/dev/null || exit 2

NAME=cave-image-smoke-$$
cleanup() {
  docker rm -f "$NAME" >/dev/null 2>&1 || true
  docker volume rm "$NAME" >/dev/null 2>&1 || true
}
trap cleanup EXIT

fail() {
  echo "FAIL: $*" >&2
  docker logs --tail 15 "$NAME" >&2 || true
  exit 1
}

# start: a new container on the volume of this run, until it answers. It has a
# proxy that is not there, as Docker gives every container the one of its client.
start() {
  docker run -d --name "$NAME" -v "$NAME:/var/lib/cave" -p 127.0.0.1::8080 \
    -e http_proxy=http://127.0.0.1:9 --health-interval 1s "$IMAGE" >/dev/null
  local address
  address=$(docker port "$NAME" 8080/tcp)
  for _ in $(seq 60); do
    if curl -sf --noproxy '*' --max-time 5 -o /dev/null "http://$address/healthz"; then
      echo "/healthz answers on $address"
      return
    fi
    [ "$(docker inspect -f '{{.State.Running}}' "$NAME")" = true ] || fail "the server has ended"
    sleep 0.5
  done
  fail "/healthz does not answer on $address"
}

# stop: what `docker stop` does, and the container goes.
stop() {
  local begin=$SECONDS code
  docker stop -t 30 "$NAME" >/dev/null
  code=$(docker inspect -f '{{.State.ExitCode}}' "$NAME")
  # 128 and the number of SIGTERM; 137 is what is left when it had to be killed.
  [ "$code" -eq 143 ] || fail "the server ended with $code"
  [ $((SECONDS - begin)) -le 10 ] || fail "it took $((SECONDS - begin)) seconds to end"
  echo "SIGTERM ends it, in $((SECONDS - begin)) s"
  docker rm "$NAME" >/dev/null
}

key() { docker exec "$NAME" sha256sum /var/lib/cave/jwt.key; }

start
# The user of the running program, not of a shell beside it.
user=$(docker exec "$NAME" stat -c %u:%g /proc/1)
[ "$user" = 10001:10001 ] || fail "the server runs as $user"
echo "it runs as $user"

health=starting
for _ in $(seq 30); do
  health=$(docker inspect -f '{{.State.Health.Status}}' "$NAME")
  [ "$health" = starting ] || break
  sleep 1
done
[ "$health" = healthy ] || fail "docker says that it is $health"
echo "docker says that it is healthy"

# The line of the page that takes the token, for the container of this run.
line='docker exec cave sh -c "until cat local-admin-127.0.0.1-8080.token 2>/dev/null; do sleep 0.2; done"'
grep -qF -- "export CAVE_TOKEN=\$($line)" "$ROOT/docs/quickstart.md" || fail "docs/quickstart.md does not have this line: $line"
token=$(bash -c "${line/exec cave/exec $NAME}")
address=$(docker port "$NAME" 8080/tcp)
ask() { curl -s --noproxy '*' --max-time 5 -o /dev/null -w '%{http_code}' "$@" "http://$address/api/v1/namespaces"; }
answers="$(ask) $(echo "Authorization: Bearer $token" | ask -H @-)"
[ "$answers" = "401 200" ] || fail "without the token and with it the server says $answers"
echo "the server takes the token of the page"

first=$(key) || fail "there is no jwt.key in the data folder"
stop
start
[ "$(key)" = "$first" ] || fail "jwt.key is another one after a restart"
echo "jwt.key is the same one in the next container"
stop

echo "PASS — the image works as the quickstart says"
