# SPDX-License-Identifier: AGPL-3.0-or-later
# Copyright 2026 Cave Runtime contributors
"""Writes down the roles that a kube-apiserver creates for the programs of a
cluster, one object a line.

    default_roles.py https://127.0.0.1:16443 <token> > default-roles-1.34.json

wants a kube-apiserver 1.34 that was started with --authorization-mode=RBAC. It
makes them from plugin/pkg/auth/authorizer/rbac/bootstrappolicy of
kubernetes/kubernetes (Apache-2.0, Copyright The Kubernetes Authors).
"""

import json
import ssl
import sys
import urllib.request

RBAC = "/apis/rbac.authorization.k8s.io/v1"
# The scheduler, the controllers, the nodes and their proxy, and what everybody
# who is known may ask, which a client does before anything else.
WANTED = ("system:kube-scheduler", "system:volume-scheduler", "system:kube-controller-manager",
          "system:controller:", "system::leader-locking-kube-", "system:node", "system:node-proxier",
          "system:discovery", "system:basic-user", "system:public-info-viewer")
PREFIXES = tuple(name for name in WANTED if name.endswith((":", "-")))


def main():
    server, token = sys.argv[1:]
    context = ssl._create_unverified_context()  # Its own certificate, on loopback.
    opener = urllib.request.build_opener(
        urllib.request.ProxyHandler({}), urllib.request.HTTPSHandler(context=context))
    objects = []
    for plural, kind in [("clusterroles", "ClusterRole"), ("clusterrolebindings", "ClusterRoleBinding"),
                         ("roles", "Role"), ("rolebindings", "RoleBinding")]:
        request = urllib.request.Request(f"{server}{RBAC}/{plural}", headers={"Authorization": f"Bearer {token}"})
        for one in json.load(opener.open(request))["items"]:
            meta = one["metadata"]
            if meta["name"] not in WANTED and not meta["name"].startswith(PREFIXES):
                continue
            kept = {key: meta[key] for key in ("name", "namespace", "labels", "annotations") if key in meta}
            objects.append({"apiVersion": "rbac.authorization.k8s.io/v1", "kind": kind, **one, "metadata": kept})
    print("[")
    print(",\n".join(json.dumps(one, separators=(",", ":")) for one in objects))
    print("]")


main()
