#!/usr/bin/env bash
# test_programs.sh — fetches the released programs that some tests compare with
# or run against: those of Kubernetes, etcd and CoreDNS, for Linux on x86-64.
#
# Usage: scripts/test_programs.sh <folder>
#
# What is there already is not fetched again. Every file has to have the SHA-256
# sum below; three of them are also in cave-dns/tests/cluster_support/programs.rs,
# and scripts/tests checks that they are the same. The tests find the folder by
#
#   CAVE_TEST_PROGRAMS=<folder>  CAVE_K8S_BIN=<folder>
#   CAVE_TEST_KUBE_APISERVER=<folder>/kube-apiserver  CAVE_TEST_ETCD=<folder>/etcd

set -euo pipefail

[ $# -eq 1 ] || { echo "usage: $0 <folder>" >&2; exit 2; }
mkdir -p "$1"
cd "$1"
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT

# fetch <name> <sum> <address> [<path in the archive>]
fetch() {
  [ ! -x "$1" ] || return 0
  [ ! -e "$1" ] || { chmod 755 "$1"; return 0; }
  curl -sSfL --retry 3 --max-time 300 "$3" -o "$WORK/fetched"
  echo "$2  $WORK/fetched" | sha256sum -c --status || { echo "$3 is not the file it should be" >&2; exit 1; }
  if [ -n "${4:-}" ]; then
    tar -xzf "$WORK/fetched" -C "$WORK" "$4"
    mv "$WORK/$4" "$WORK/fetched"
  fi
  chmod 755 "$WORK/fetched"
  mv "$WORK/fetched" "$1"
  echo "fetched $1"
}

fetch kube-apiserver-1.36.0 8116b8f13d1c8bbbbba0599fff1a27959f2a13b6cbb18c4efad5f9777c0a839c https://dl.k8s.io/v1.36.0/bin/linux/amd64/kube-apiserver
fetch kube-scheduler-1.36.0 0804ad35fb7b2fb11bb1f27b9cc3ab113b323fb5fc0e12e3b27fc4d6a7f43c54 https://dl.k8s.io/v1.36.0/bin/linux/amd64/kube-scheduler
fetch kube-controller-manager-1.36.0 b15888043ee37302ce8fef36af5ae2b8470b3eba22a034d3573479daff33f6f0 https://dl.k8s.io/v1.36.0/bin/linux/amd64/kube-controller-manager
fetch etcd-3.6.0 42305b0dcbba7b6fdff0382d0c7b99c42026c88c44847a619ab58cde216725d9 https://github.com/etcd-io/etcd/releases/download/v3.6.0/etcd-v3.6.0-linux-amd64.tar.gz etcd-v3.6.0-linux-amd64/etcd
fetch coredns-1.14.3 8cbd093a8d3ec18d9d35c743c556c7e8edba71bb81fdfe4f323c25d67b1992bf https://github.com/coredns/coredns/releases/download/v1.14.3/coredns_1.14.3_linux_amd64.tgz coredns

# Some tests want the names without a version.
for name in kube-apiserver-1.36.0 kube-scheduler-1.36.0 kube-controller-manager-1.36.0 etcd-3.6.0; do
  ln -sf "$name" "${name%-*}"
done
