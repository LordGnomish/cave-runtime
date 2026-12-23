#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-or-later
# Copyright 2026 Cave Runtime contributors
#
# One computer that runs what somebody applies: starts cave-runtime on an empty
# data folder, gives it a Deployment and a Service with kubectl, and looks at
# what comes of it (crates/ops/cave-runtime/tests/run_pods).
#
# It needs root, runc, nft, ip and kubectl. CAVE_TEST_KUBECTL names a kubectl
# that is not in the PATH. Under sudo, the user who called it builds the tests.
set -euo pipefail
cd "$(dirname "$0")/../.."

if [ "$(id -u)" != 0 ]; then
  echo "one_node: it has to run as root" >&2
  exit 1
fi

# Without debug information, as in CI: sudo does not hand the variable on, and
# another value builds everything a second time.
build='export PATH="$HOME/.cargo/bin:$PATH" CARGO_PROFILE_DEV_DEBUG=0
cargo build --locked -p cavectl
cargo test --locked -p cave-runtime --test run_pods --no-run --message-format=json'
if [ -n "${SUDO_USER:-}" ] && [ "$SUDO_USER" != root ]; then
  messages=$(sudo -H -u "$SUDO_USER" bash -c "cd '$PWD' && $build")
else
  messages=$(bash -c "$build")
fi
tests=$(grep -o '"executable":"[^"]*/run_pods-[^"]*"' <<<"$messages" | tail -1 | cut -d'"' -f4)

log=$(mktemp)
trap 'rm -f "$log"' EXIT
"$tests" --nocapture 2>&1 | tee "$log"
# Whoever starts this wants to see it run.
if grep -q '^LEFT OUT' "$log"; then
  echo "one_node: something was left out, see above" >&2
  exit 1
fi
