#!/bin/sh
# SPDX-License-Identifier: AGPL-3.0-or-later
# Copyright 2026 Cave Runtime contributors
#
# Stands in for an OCI runtime in the tests of the monitor. It knows the
# operation `create` with the options cave-cri uses. The "container" is the
# script `command` in the bundle, an ordinary process that waits for the
# file `go`. If the bundle has a file `refuse`, `create` fails with its
# content, the way runc does.
while [ $# -gt 0 ]; do
    case "$1" in
    --root | --log-format) shift 2 ;;
    --log)
        log="$2"
        shift 2
        ;;
    create)
        shift
        break
        ;;
    *)
        echo "unexpected argument: $1" >&2
        exit 64
        ;;
    esac
done
while [ $# -gt 0 ]; do
    case "$1" in
    --bundle)
        bundle="$2"
        shift 2
        ;;
    --pid-file)
        pid_file="$2"
        shift 2
        ;;
    *)
        echo "$1" >"$bundle/id"
        shift
        ;;
    esac
done
if [ -e "$bundle/refuse" ]; then
    printf '{"level":"warning","msg":"first a remark","time":"x"}\n' >>"$log"
    printf '{"level":"error","msg":"%s","time":"x"}\n' "$(cat "$bundle/refuse")" >>"$log"
    exit 1
fi
if [ -e "$bundle/silent" ]; then
    exit 3
fi
if [ -e "$bundle/killed" ]; then
    kill -9 $$
fi
(
    while [ ! -e "$bundle/go" ]; do sleep 0.01; done
    exec /bin/sh "$bundle/command"
) &
echo $! >"$pid_file"
