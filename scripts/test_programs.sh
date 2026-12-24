#!/usr/bin/env bash
# test_programs.sh — fetches the released programs that some tests compare with
# or run against: those of Kubernetes, etcd and CoreDNS, for Linux on x86-64.
#
# Usage: scripts/test_programs.sh <folder>
#
# What is there already is not fetched again; a file is made beside its place and
# comes there whole and executable. Every file has to have the SHA-256
# sum below; three of them are also in cave-dns/tests/cluster_support/programs.rs,
# and scripts/tests checks that they are the same. The tests find the folder by
#
#   CAVE_TEST_PROGRAMS=<folder>  CAVE_K8S_BIN=<folder>
#   CAVE_TEST_KUBE_APISERVER=<folder>/kube-apiserver  CAVE_TEST_ETCD=<folder>/etcd

set -euo pipefail

[ $# -eq 1 ] || { echo "usage: $0 <folder>" >&2; exit 2; }
mkdir -p "$1"
cd "$1"
WORK=$(mktemp -d "$PWD/.fetch.XXXXXX")
trap 'rm -rf "$WORK"' EXIT

# fetch <name> <sum> <address> [<path in the archive>]
fetch() {
  [ ! -x "$1" ] || return 0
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

fetch kube-apiserver-1.38.0 de50ec2634148f2682dd83842f5c601a37cca5a4ba76553b830019d6a9a8ef68 https://dl.k8s.io/v1.38.0/bin/linux/amd64/kube-apiserver
fetch kube-scheduler-1.38.0 deb4fa30c267934b503ecfba67755ee1037d6967ffe54a6e3a19b7e887670e72 https://dl.k8s.io/v1.38.0/bin/linux/amd64/kube-scheduler
fetch kube-controller-manager-1.38.0 f829b76c0b51be3cf9844ffc1842fc0bf7fc8be75baf661d269ea60dd9e9be9a https://dl.k8s.io/v1.38.0/bin/linux/amd64/kube-controller-manager
fetch kubectl-1.38.0 1926169e7cc6b4db41157ea544fb523ef2bf610602d2685839e5628fea9c6cdd https://dl.k8s.io/v1.38.0/bin/linux/amd64/kubectl
fetch etcd-3.7.5 c94423a71b2fd7ce4f291968ae7d7bc76194ee16b99d2d8a83001f25f64712b4 https://github.com/etcd-io/etcd/releases/download/v3.7.5/etcd-v3.7.5-linux-amd64.tar.gz etcd-v3.7.5-linux-amd64/etcd
fetch coredns-1.15.0 2495c5b8f3fab6d0a336c397f1227b75406d86e6ec7125744a29df9e936ab8cd https://github.com/coredns/coredns/releases/download/v1.15.0/coredns_1.15.0_linux_amd64.tgz coredns

# Some tests want the names without a version.
for name in kube-apiserver-1.38.0 kube-scheduler-1.38.0 kube-controller-manager-1.38.0 kubectl-1.38.0 etcd-3.7.5; do
  ln -sf "$name" "${name%-*}"
done
