# SPDX-License-Identifier: AGPL-3.0-or-later
# Copyright 2026 Cave Runtime contributors
"""Asks a kube-apiserver and writes down its answers, for `recorded.rs`.

The test sends the same requests to cave-apiserver and compares the answers.

    record.py https://127.0.0.1:16443 <token> > recorded.json

wants an empty kube-apiserver 1.34 with etcd behind it and nothing else, no
controllers, started with

    --disable-admission-plugins=ServiceAccount,StorageObjectInUseProtection,TaintNodesByCondition
    --service-cluster-ip-range=10.96.0.0/16

because these plugins need a controller beside the server.
"""

import json
import ssl
import sys
import urllib.error
import urllib.request

CORE = "/api/v1"
APPS = "/apis/apps/v1"
BATCH = "/apis/batch/v1"
NET = "/apis/networking.k8s.io/v1"
RBAC = "/apis/rbac.authorization.k8s.io/v1"
STORAGE = "/apis/storage.k8s.io/v1"

JSON = "application/json"
JSON_PATCH = "application/json-patch+json"
MERGE = "application/merge-patch+json"
STRATEGIC = "application/strategic-merge-patch+json"
APPLY = "application/apply-patch+yaml"
TABLE = "application/json;as=Table;v=v1;g=meta.k8s.io,application/json"

steps = []


def step(name, method, path, body=None, kind=None, accept=None, agent="recorder/1.0", differs=None):
    """`differs` says why only the code and the reason of the answer count."""
    steps.append({"name": name, "method": method, "path": path, "type": kind, "accept": accept,
                  "agent": agent, "differs": differs, "body": body})


def post(name, path, body, **more):
    step(name, "POST", path, body, JSON, **more)


def put(name, path, body, **more):
    step(name, "PUT", path, body, JSON, **more)


def patch(name, path, kind, body, **more):
    step(name, "PATCH", path, body, kind, **more)


def get(name, path, **more):
    step(name, "GET", path, **more)


def delete(name, path, body=None, **more):
    step(name, "DELETE", path, body, JSON if body is not None else None, **more)


def namespace(name):
    post(f"namespace {name}", f"{CORE}/namespaces", {
        "apiVersion": "v1", "kind": "Namespace", "metadata": {"name": name}})


def obj(api, kind, name, **more):
    return {"apiVersion": api, "kind": kind, "metadata": {"name": name}, **more}


def ns(name, group=CORE):
    return f"{group}/namespaces/{name}"


POD = {"containers": [{"name": "main", "image": "nginx"}]}


def labelled(labels, **more):
    return {"selector": {"matchLabels": labels},
            "template": {"metadata": {"labels": labels}, "spec": POD}, **more}


# ── The kinds and their defaults ──────────────────────────────────────────────

namespace("kinds")
K = ns("kinds")
post("a small pod", f"{K}/pods", obj("v1", "Pod", "small", spec=POD))
post("a pod with everything", f"{K}/pods", {
    "apiVersion": "v1", "kind": "Pod",
    "metadata": {"name": "full", "labels": {"app": "full"}, "annotations": {"example.com/a": "b"}},
    "spec": {
        "serviceAccountName": "robot", "hostNetwork": True, "nodeSelector": {"disk": "ssd"}, "priority": 0,
        "securityContext": {"runAsUser": 0, "fsGroup": 2000, "sysctls": []},
        "imagePullSecrets": [{"name": "registry"}],
        "hostAliases": [{"ip": "192.0.2.1", "hostnames": ["one.example.com"]}],
        "tolerations": [{"key": "k", "operator": "Exists", "effect": "NoSchedule"}],
        "topologySpreadConstraints": [{
            "maxSkew": 1, "topologyKey": "zone", "whenUnsatisfiable": "DoNotSchedule",
            "labelSelector": {"matchLabels": {"app": "full"}}}],
        "affinity": {"podAntiAffinity": {"preferredDuringSchedulingIgnoredDuringExecution": [{
            "weight": 100, "podAffinityTerm": {
                "topologyKey": "kubernetes.io/hostname",
                "labelSelector": {"matchExpressions": [
                    {"key": "app", "operator": "In", "values": ["full"]}]}}}]}},
        "initContainers": [{
            "name": "init", "image": "registry.example.com:5000/tools/init", "command": ["true"],
            "restartPolicy": "Always", "resources": {"limits": {"cpu": "1.5"}}}],
        "containers": [{
            "name": "main", "image": "nginx:1.27", "args": [], "workingDir": "",
            "ports": [{"containerPort": 80, "name": "http"}, {"containerPort": 53, "protocol": "UDP"}],
            "env": [
                {"name": "EMPTY", "value": ""},
                {"name": "NODE", "valueFrom": {"fieldRef": {"fieldPath": "spec.nodeName"}}},
                {"name": "KEY", "valueFrom": {"secretKeyRef": {"name": "s", "key": "k", "optional": False}}},
                {"name": "CPU", "valueFrom": {"resourceFieldRef": {"resource": "limits.cpu"}}}],
            "envFrom": [{"configMapRef": {"name": "settings"}}],
            "resources": {
                "requests": {"cpu": 0.5, "memory": "1024Mi"},
                "limits": {"cpu": "1000m", "memory": "2Gi", "ephemeral-storage": "1e9"}},
            "livenessProbe": {"httpGet": {"port": "http"}, "initialDelaySeconds": 0},
            "readinessProbe": {"tcpSocket": {"port": 80}, "periodSeconds": 5},
            "startupProbe": {"exec": {"command": ["cat", "/ready"]}},
            "lifecycle": {"preStop": {"httpGet": {"path": "/stop", "port": 80}}},
            "securityContext": {"privileged": False, "runAsNonRoot": False,
                                "capabilities": {"drop": ["ALL"]}},
            "volumeMounts": [
                {"name": "settings", "mountPath": "/settings", "readOnly": False},
                {"name": "cache", "mountPath": "/cache", "readOnly": True}]}],
        "volumes": [
            {"name": "settings", "configMap": {"name": "settings", "items": [
                {"key": "a", "path": "a.txt", "mode": 0}]}},
            {"name": "cache"}, {"name": "memory", "emptyDir": {"medium": "Memory", "sizeLimit": "64Mi"}},
            {"name": "secret", "secret": {"secretName": "s", "optional": True}},
            {"name": "host", "hostPath": {"path": "/tmp"}},
            {"name": "claim", "persistentVolumeClaim": {"claimName": "data"}},
            {"name": "info", "downwardAPI": {"items": [
                {"path": "labels", "fieldRef": {"fieldPath": "metadata.labels"}}]}},
            {"name": "all", "projected": {"sources": [
                {"serviceAccountToken": {"path": "token"}},
                {"configMap": {"name": "settings"}}]}}],
    }})
post("a node", f"{CORE}/nodes", obj("v1", "Node", "node-a", spec={
    "podCIDR": "192.0.2.0/24", "taints": [{"key": "k", "effect": "NoSchedule"}]},
    status={"capacity": {"cpu": "4", "memory": "16Gi", "pods": 110}}))
post("a config map", f"{K}/configmaps", obj("v1", "ConfigMap", "settings", data={"a": "1", "b": ""},
                                            binaryData={"c": "AAEC"}))
post("a config map without data", f"{K}/configmaps", obj("v1", "ConfigMap", "empty"))
post("a secret", f"{K}/secrets", obj("v1", "Secret", "s", stringData={"k": "text"}, data={"b": "Yg=="}))
post("a service account", f"{K}/serviceaccounts", obj("v1", "ServiceAccount", "robot",
                                                      automountServiceAccountToken=False))
post("a service", f"{K}/services", obj("v1", "Service", "web", spec={
    "selector": {"app": "web"}, "ports": [{"port": 80}, {"name": "b", "port": 81, "targetPort": "http"}]
}))
post("a service whose ports have names", f"{K}/services", obj("v1", "Service", "web", spec={
    "selector": {"app": "web"},
    "ports": [{"name": "a", "port": 80}, {"name": "b", "port": 81, "targetPort": "http"}]}))
post("a headless service", f"{K}/services", obj("v1", "Service", "headless", spec={
    "clusterIP": "None", "selector": {"app": "web"}, "ports": [{"port": 80}]}))
post("a node port service", f"{K}/services", obj("v1", "Service", "nodeport", spec={
    "type": "NodePort", "selector": {"app": "web"}, "ports": [{"port": 80, "nodePort": 30080}]}))
post("a load balancer", f"{K}/services", obj("v1", "Service", "balancer", spec={
    "type": "LoadBalancer", "sessionAffinity": "ClientIP", "selector": {"app": "web"},
    "ports": [{"port": 443, "nodePort": 30443}]}))
post("an external name", f"{K}/services", obj("v1", "Service", "external", spec={
    "type": "ExternalName", "externalName": "db.example.com"}))
post("endpoints", f"{K}/endpoints", obj("v1", "Endpoints", "manual", subsets=[
    {"addresses": [{"ip": "192.0.2.9"}], "ports": [{"port": 80}]}]))
post("an event", f"{K}/events", {
    "apiVersion": "v1", "kind": "Event", "metadata": {"name": "e.1", "namespace": "kinds"},
    "involvedObject": {"kind": "Pod", "name": "small", "namespace": "kinds"},
    "reason": "Started", "message": "Started", "type": "Normal", "count": 1,
    "firstTimestamp": "2026-01-01T00:00:00Z", "lastTimestamp": "2026-01-01T01:00:00+01:00",
    "source": {"component": "kubelet"}})
post("a quota", f"{K}/resourcequotas", obj("v1", "ResourceQuota", "quota", spec={
    "hard": {"count/widgets.example.com": "10", "requests.nvidia.com/gpu": 4}}))
post("a limit range", f"{CORE}/namespaces/default/limitranges", obj("v1", "LimitRange", "limits", spec={
    "limits": [{"type": "Container", "max": {"cpu": "2"}, "min": {"cpu": "0.1"},
                "defaultRequest": {"memory": "64Mi"}}]}))
delete("no limit range any more", f"{CORE}/namespaces/default/limitranges/limits")
post("a claim", f"{K}/persistentvolumeclaims", obj("v1", "PersistentVolumeClaim", "data", spec={
    "accessModes": ["ReadWriteOnce"], "storageClassName": "", "resources": {"requests": {"storage": "1024Mi"}}}))
post("a volume", f"{CORE}/persistentvolumes", obj("v1", "PersistentVolume", "disk", spec={
    "capacity": {"storage": "10Gi"}, "accessModes": ["ReadWriteOnce"], "hostPath": {"path": "/disk"}}))
post("a deployment", f"{ns('kinds', APPS)}/deployments", obj("apps/v1", "Deployment", "web",
                                                            spec=labelled({"app": "web"})))
post("a deployment that sets its strategy", f"{ns('kinds', APPS)}/deployments", obj(
    "apps/v1", "Deployment", "strategy", spec=labelled(
        {"app": "strategy"}, replicas=0, minReadySeconds=0, paused=False,
        strategy={"rollingUpdate": {"maxSurge": 1}})))
post("a replica set", f"{ns('kinds', APPS)}/replicasets", obj("apps/v1", "ReplicaSet", "rs",
                                                             spec=labelled({"app": "rs"})))
post("a daemon set", f"{ns('kinds', APPS)}/daemonsets", obj("apps/v1", "DaemonSet", "ds",
                                                           spec=labelled({"app": "ds"})))
post("a stateful set", f"{ns('kinds', APPS)}/statefulsets", obj("apps/v1", "StatefulSet", "sts", spec=labelled(
    {"app": "sts"}, serviceName="headless", volumeClaimTemplates=[{
        "metadata": {"name": "data"},
        "spec": {"accessModes": ["ReadWriteOnce"], "resources": {"requests": {"storage": "1Gi"}}}}])))
JOB = {"template": {"spec": {**POD, "restartPolicy": "Never"}}}
post("a job", f"{ns('kinds', BATCH)}/jobs", obj("batch/v1", "Job", "once", spec=JOB))
post("a job of three", f"{ns('kinds', BATCH)}/jobs", obj("batch/v1", "Job", "three", spec={
    **JOB, "completions": 3, "completionMode": "Indexed", "suspend": True}))
post("a cron job", f"{ns('kinds', BATCH)}/cronjobs", obj("batch/v1", "CronJob", "nightly", spec={
    "schedule": "0 3 * * *", "jobTemplate": {"spec": JOB}}))
post("an ingress", f"{ns('kinds', NET)}/ingresses", obj("networking.k8s.io/v1", "Ingress", "web", spec={
    "ingressClassName": "nginx", "tls": [{"hosts": ["www.example.com"], "secretName": "tls"}],
    "rules": [{"host": "www.example.com", "http": {"paths": [{
        "path": "/", "pathType": "Prefix",
        "backend": {"service": {"name": "web", "port": {"name": "a"}}}}]}}]}))
post("a network policy", f"{ns('kinds', NET)}/networkpolicies", obj(
    "networking.k8s.io/v1", "NetworkPolicy", "web", spec={
        "podSelector": {"matchLabels": {}}, "ingress": [{"from": [{"namespaceSelector": {}}], "ports": [{"port": 80}]}],
        "egress": [{}]}))
post("a storage class", f"{STORAGE}/storageclasses", obj("storage.k8s.io/v1", "StorageClass", "fast",
                                                        provisioner="example.com/disk"))
RULES = [{"apiGroups": [""], "resources": ["pods"], "verbs": ["get", "list"]}]
post("a role", f"{ns('kinds', RBAC)}/roles", obj("rbac.authorization.k8s.io/v1", "Role", "reader", rules=RULES))
post("a role without rules", f"{ns('kinds', RBAC)}/roles", obj("rbac.authorization.k8s.io/v1", "Role", "nothing"))
post("a role binding", f"{ns('kinds', RBAC)}/rolebindings", obj(
    "rbac.authorization.k8s.io/v1", "RoleBinding", "readers",
    roleRef={"kind": "Role", "name": "reader"},
    subjects=[{"kind": "ServiceAccount", "name": "robot", "namespace": "kinds"}, {"kind": "User", "name": "jane"}]))
post("a cluster role", f"{RBAC}/clusterroles", obj(
    "rbac.authorization.k8s.io/v1", "ClusterRole", "recorded-all", rules=RULES + [
        {"nonResourceURLs": ["/healthz"], "verbs": ["get"]}],
    ))
post("an aggregated cluster role", f"{RBAC}/clusterroles", obj(
    "rbac.authorization.k8s.io/v1", "ClusterRole", "recorded-sum",
    aggregationRule={"clusterRoleSelectors": [{"matchLabels": {"sum": "yes"}}]}, rules=[]))
post("a cluster role binding", f"{RBAC}/clusterrolebindings", obj(
    "rbac.authorization.k8s.io/v1", "ClusterRoleBinding", "recorded-all",
    roleRef={"apiGroup": "rbac.authorization.k8s.io", "kind": "ClusterRole", "name": "recorded-all"},
    subjects=[{"kind": "Group", "name": "staff"}]))
get("a deployment is read", f"{ns('kinds', APPS)}/deployments/web")
get("a node is read", f"{CORE}/nodes/node-a")

# ── What is wrong with a request ──────────────────────────────────────────────

namespace("wrong")
W = ns("wrong")
get("nothing there", f"{W}/pods/none")
get("nothing there in a group", f"{ns('wrong', APPS)}/deployments/none")
get("no such resource", f"{W}/widgets")
post("the namespace is not there", f"{ns('no-such')}/configmaps", obj("v1", "ConfigMap", "a"))
post("first", f"{W}/configmaps", obj("v1", "ConfigMap", "twice", data={"a": "1"}))
post("the name is taken", f"{W}/configmaps", obj("v1", "ConfigMap", "twice"))
post("no name", f"{W}/configmaps", {"apiVersion": "v1", "kind": "ConfigMap", "metadata": {}})
post("another kind", f"{W}/configmaps", obj("v1", "Secret", "a"), differs="the names of Go types and packages")
post("another version", f"{W}/configmaps", obj("v2", "ConfigMap", "a"), differs="the names of Go types and packages")
post("another namespace", f"{W}/configmaps", {
    "apiVersion": "v1", "kind": "ConfigMap", "metadata": {"name": "a", "namespace": "kinds"}})
post("a version on a new object", f"{W}/configmaps", {
    "apiVersion": "v1", "kind": "ConfigMap", "metadata": {"name": "a", "resourceVersion": "1"}})
post("a name with capitals", f"{W}/configmaps", obj("v1", "ConfigMap", "Not_A_Name"))
post("a wrong type", f"{W}/configmaps", obj("v1", "ConfigMap", "a", data={"a": 1}))
post("a wrong type in a pod", f"{W}/pods", obj("v1", "Pod", "a", spec={"containers": "none"}))
post("a pod without containers", f"{W}/pods", obj("v1", "Pod", "a", spec={"containers": []}))
post("a container without image", f"{W}/pods", obj("v1", "Pod", "a", spec={"containers": [{"name": "a"}]}))
post("a container without name", f"{W}/pods", obj("v1", "Pod", "a", spec={"containers": [{"image": "a"}]}))
post("two containers of one name", f"{W}/pods", obj("v1", "Pod", "a", spec={"containers": [
    {"name": "a", "image": "a"}, {"name": "a", "image": "b"}]}))
post("a wrong restart policy", f"{W}/pods", obj("v1", "Pod", "a", spec={**POD, "restartPolicy": "Sometimes"}))
post("a mount without a volume", f"{W}/pods", obj("v1", "Pod", "a", spec={"containers": [
    {"name": "a", "image": "a", "volumeMounts": [{"name": "none", "mountPath": "/a"}]}]}))
post("more asked for than allowed", f"{W}/pods", obj("v1", "Pod", "a", spec={"containers": [
    {"name": "a", "image": "a", "resources": {"requests": {"cpu": "2"}, "limits": {"cpu": "1"}}}]}))
post("a port out of range", f"{W}/pods", obj("v1", "Pod", "a", spec={"containers": [
    {"name": "a", "image": "a", "ports": [{"containerPort": 70000}]}]}))
post("a wrong label", f"{W}/configmaps", {"apiVersion": "v1", "kind": "ConfigMap", "metadata": {
    "name": "a", "labels": {"a b": "c", "ok": "not ok!"}}})
post("a selector that does not match", f"{ns('wrong', APPS)}/deployments", obj("apps/v1", "Deployment", "a", spec={
    "selector": {"matchLabels": {"app": "a"}},
    "template": {"metadata": {"labels": {"app": "b"}}, "spec": POD}}))
post("no selector", f"{ns('wrong', APPS)}/deployments", obj("apps/v1", "Deployment", "a", spec={
    "template": {"metadata": {"labels": {"app": "b"}}, "spec": POD}}))
post("a negative count", f"{ns('wrong', APPS)}/deployments", obj("apps/v1", "Deployment", "a", spec=labelled(
    {"app": "a"}, replicas=-1)))
post("a service without ports", f"{W}/services", obj("v1", "Service", "a", spec={"selector": {"a": "b"}}))
post("a wrong service type", f"{W}/services", obj("v1", "Service", "a", spec={
    "type": "Other", "ports": [{"port": 80}]}))
post("a job that always restarts", f"{ns('wrong', BATCH)}/jobs", obj("batch/v1", "Job", "a", spec={
    "template": {"spec": POD}}))
post("a wrong schedule", f"{ns('wrong', BATCH)}/cronjobs", obj("batch/v1", "CronJob", "a", spec={
    "schedule": "daily", "jobTemplate": {"spec": JOB}}))
post("a claim without a size", f"{W}/persistentvolumeclaims", obj("v1", "PersistentVolumeClaim", "a", spec={
    "accessModes": ["ReadWriteOnce"]}))
post("a wrong key", f"{W}/configmaps", obj("v1", "ConfigMap", "a", data={"a/b": "c"}))
post("a wrong quantity", f"{W}/pods", obj("v1", "Pod", "a", spec={"containers": [
    {"name": "a", "image": "a", "resources": {"requests": {"cpu": "lots"}}}]}))
post("an ingress without a path type", f"{ns('wrong', NET)}/ingresses", obj(
    "networking.k8s.io/v1", "Ingress", "a", spec={"rules": [{"http": {"paths": [
        {"path": "/", "backend": {"service": {"name": "web", "port": {"number": 80}}}}]}}]}))
post("a rule without verbs", f"{ns('wrong', RBAC)}/roles", obj("rbac.authorization.k8s.io/v1", "Role", "a", rules=[
    {"apiGroups": [""], "resources": ["pods"], "verbs": []}]))
step("no JSON", "POST", f"{W}/configmaps", "{not json", JSON, differs="the message of the JSON parser")
step("another content type", "POST", f"{W}/configmaps", "a", "text/plain")
step("a method that is not there", "POST", f"{W}/configmaps/twice", {}, JSON)
UNKNOWN = obj("v1", "ConfigMap", "unknown", data={"a": "1"}, colour="red")
post("an unknown field, strict", f"{W}/configmaps?fieldValidation=Strict", UNKNOWN)
post("an unknown field, warn", f"{W}/configmaps?fieldValidation=Warn", UNKNOWN)
delete("the one with the warning", f"{W}/configmaps/unknown")
post("an unknown field, ignore", f"{W}/configmaps?fieldValidation=Ignore", UNKNOWN)
post("an unknown field deep inside", f"{W}/pods?fieldValidation=Strict", obj("v1", "Pod", "a", spec={
    "containers": [{"name": "a", "image": "a", "imagePullPolicies": "Always"}], "nodename": "a"}))
post("a wrong way to check", f"{W}/configmaps?fieldValidation=Maybe", UNKNOWN)
step("a field twice", "POST", f"{W}/configmaps?fieldValidation=Strict",
     '{"apiVersion":"v1","kind":"ConfigMap","metadata":{"name":"d"},"data":{"a":"1"},"data":{"a":"2"}}', JSON)

# ── Updates ───────────────────────────────────────────────────────────────────

namespace("update")
U = ns("update")
post("to be updated", f"{U}/configmaps", obj("v1", "ConfigMap", "a", data={"a": "1"}))
put("an update without a version", f"{U}/configmaps/a", obj("v1", "ConfigMap", "a", data={"a": "2"}))
put("an update of an old version", f"{U}/configmaps/a", {
    "apiVersion": "v1", "kind": "ConfigMap", "metadata": {"name": "a", "resourceVersion": "1"}, "data": {}})
put("an update of what is not there", f"{U}/secrets/none", obj("v1", "Secret", "none"))
put("an update with another name", f"{U}/configmaps/a", obj("v1", "ConfigMap", "b"))
put("an update that makes it immutable", f"{U}/configmaps/a", obj("v1", "ConfigMap", "a", data={"a": "3"}, immutable=True))
put("an update of what is immutable", f"{U}/configmaps/a", obj("v1", "ConfigMap", "a", data={"a": "4"}, immutable=True))
post("a deployment to be updated", f"{ns('update', APPS)}/deployments", obj(
    "apps/v1", "Deployment", "web", spec=labelled({"app": "web"})))
put("its spec changes, and its generation", f"{ns('update', APPS)}/deployments/web", obj(
    "apps/v1", "Deployment", "web", spec=labelled({"app": "web"}, replicas=3), status={"replicas": 9}))
put("its labels change, not its generation", f"{ns('update', APPS)}/deployments/web", {
    "apiVersion": "apps/v1", "kind": "Deployment", "metadata": {"name": "web", "labels": {"a": "b"}},
    "spec": labelled({"app": "web"}, replicas=3)})
put("its selector cannot change", f"{ns('update', APPS)}/deployments/web", obj(
    "apps/v1", "Deployment", "web", spec=labelled({"app": "other"})))
put("its status", f"{ns('update', APPS)}/deployments/web/status", obj(
    "apps/v1", "Deployment", "web", spec=labelled({"app": "web"}, replicas=7),
    status={"replicas": 3, "observedGeneration": 2, "conditions": [
        {"type": "Available", "status": "True", "lastTransitionTime": "2026-01-01T00:00:00Z"}]}))
get("its status is read", f"{ns('update', APPS)}/deployments/web/status")
get("its scale", f"{ns('update', APPS)}/deployments/web/scale")
put("a new scale", f"{ns('update', APPS)}/deployments/web/scale", {
    "apiVersion": "autoscaling/v1", "kind": "Scale", "metadata": {"name": "web", "namespace": "update"},
    "spec": {"replicas": 5}})
patch("a scale by patch", f"{ns('update', APPS)}/deployments/web/scale", MERGE, {"spec": {"replicas": 6}})
get("the deployment after that", f"{ns('update', APPS)}/deployments/web")
post("a service to be updated", f"{U}/services", obj("v1", "Service", "web", spec={
    "clusterIP": "10.96.0.77", "ports": [{"port": 80}]}))
put("a service keeps its address", f"{U}/services/web", obj("v1", "Service", "web", spec={"ports": [{"port": 81}]}))
patch("the address cannot change", f"{U}/services/web", MERGE, {"spec": {"clusterIP": "10.96.0.78", "clusterIPs": ["10.96.0.78"]}})
post("a pod to be updated", f"{U}/pods", obj("v1", "Pod", "web", spec=POD))
patch("the image of a pod", f"{U}/pods/web", STRATEGIC, {"spec": {"containers": [{"name": "main", "image": "nginx:2"}]}})
patch("not the policy of a pod", f"{U}/pods/web", MERGE, {"spec": {"restartPolicy": "Never"}}, differs="the message has a diff of Go structs")
patch("the status of a pod", f"{U}/pods/web/status", STRATEGIC, {"status": {"phase": "Running", "conditions": [
    {"type": "Ready", "status": "True"}], "podIP": "192.0.2.5", "podIPs": [{"ip": "192.0.2.5"}]}})
patch("one more condition", f"{U}/pods/web/status", STRATEGIC, {"status": {"conditions": [
    {"type": "Initialized", "status": "True"}, {"type": "Ready", "status": "False"}]}})
post("a claim to be updated", f"{U}/persistentvolumeclaims", obj("v1", "PersistentVolumeClaim", "data", spec={
    "accessModes": ["ReadWriteOnce"], "resources": {"requests": {"storage": "1Gi"}}}))
patch("a claim cannot change", f"{U}/persistentvolumeclaims/data", MERGE, {"spec": {"accessModes": ["ReadWriteMany"]}}, differs="the message has a diff of Go structs")
post("a role binding to be updated", f"{ns('update', RBAC)}/rolebindings", obj(
    "rbac.authorization.k8s.io/v1", "RoleBinding", "a", roleRef={"kind": "Role", "name": "reader"}))
patch("the role of a binding cannot change", f"{ns('update', RBAC)}/rolebindings/a", MERGE,
      {"roleRef": {"apiGroup": "rbac.authorization.k8s.io", "kind": "Role", "name": "writer"}})
post("a binding of a pod", f"{U}/pods/web/binding", {
    "apiVersion": "v1", "kind": "Binding", "metadata": {"name": "web"}, "target": {"kind": "Node", "name": "node-a"}})
post("a second binding", f"{U}/pods/web/binding", {
    "apiVersion": "v1", "kind": "Binding", "metadata": {"name": "web"}, "target": {"kind": "Node", "name": "node-b"}})
get("the pod after that", f"{U}/pods/web")
post("only to see", f"{U}/configmaps?dryRun=All", obj("v1", "ConfigMap", "dry", data={"a": "1"}))
get("it is not there", f"{U}/configmaps/dry")
patch("a patch only to see", f"{ns('update', APPS)}/deployments/web?dryRun=All", MERGE, {"spec": {"replicas": 99}})

# ── Patches ───────────────────────────────────────────────────────────────────

namespace("patch")
P = ns("patch")
D = f"{ns('patch', APPS)}/deployments"
post("a deployment to be patched", D, obj("apps/v1", "Deployment", "web", spec={
    "selector": {"matchLabels": {"app": "web"}},
    "template": {"metadata": {"labels": {"app": "web"}}, "spec": {
        "containers": [
            {"name": "main", "image": "nginx:1", "env": [{"name": "A", "value": "1"}, {"name": "B", "value": "2"}],
             "ports": [{"containerPort": 80}], "args": ["a", "b"]},
            {"name": "side", "image": "side:1"}],
        "tolerations": [{"key": "a", "operator": "Exists"}],
        "volumes": [{"name": "v", "emptyDir": {}}]}}}))
patch("a JSON patch", f"{D}/web", JSON_PATCH, [
    {"op": "test", "path": "/spec/replicas", "value": 1},
    {"op": "replace", "path": "/spec/replicas", "value": 2},
    {"op": "add", "path": "/metadata/labels", "value": {"a~b": "1"}},
    {"op": "add", "path": "/metadata/annotations", "value": {"example.com/x": "1"}},
    {"op": "copy", "from": "/metadata/annotations/example.com~1x", "path": "/metadata/annotations/y"},
    {"op": "remove", "path": "/metadata/labels"},
    {"op": "add", "path": "/spec/template/spec/containers/0/args/-", "value": "c"},
    {"op": "move", "from": "/spec/template/spec/containers/0/args/0", "path": "/spec/template/spec/containers/0/args/1"}])
patch("a JSON patch whose test fails", f"{D}/web", JSON_PATCH, [{"op": "test", "path": "/spec/replicas", "value": 7}])
patch("a JSON patch of nothing", f"{D}/web", JSON_PATCH, [{"op": "remove", "path": "/spec/none"}])
patch("a merge patch", f"{D}/web", MERGE, {"metadata": {"annotations": {"y": None, "z": "2"}},
                                           "spec": {"template": {"spec": {"tolerations": None}}}})
patch("a strategic patch of one container", f"{D}/web", STRATEGIC, {"spec": {"template": {"spec": {"containers": [
    {"name": "main", "image": "nginx:2", "env": [{"name": "B", "value": "3"}, {"name": "C", "value": "4"}]}]}}}})
patch("a strategic patch that takes one away", f"{D}/web", STRATEGIC, {"spec": {"template": {"spec": {"containers": [
    {"name": "side", "$patch": "delete"}, {"name": "main", "env": [{"name": "A", "$patch": "delete"}]}]}}}})
patch("a strategic patch with an order", f"{D}/web", STRATEGIC, {"spec": {"template": {"spec": {
    "$setElementOrder/containers": [{"name": "first"}, {"name": "main"}],
    "containers": [{"name": "first", "image": "first:1"}]}}}})
patch("a strategic patch that replaces a list", f"{D}/web", STRATEGIC, {"spec": {"template": {"spec": {"containers": [
    {"$patch": "replace"}, {"name": "only", "image": "only:1"}]}}}})
patch("a strategic patch of the strategy", f"{D}/web", STRATEGIC, {"spec": {"strategy": {
    "$retainKeys": ["type"], "type": "Recreate", "rollingUpdate": None}}})
patch("a strategic patch of the volumes", f"{D}/web", STRATEGIC, {"spec": {"template": {"spec": {"volumes": [
    {"name": "v", "$retainKeys": ["name", "configMap"], "configMap": {"name": "settings"}, "emptyDir": None},
    {"name": "w", "emptyDir": {}}]}}}})
patch("a patch that changes nothing", f"{D}/web", MERGE, {"spec": {"replicas": 2}})
patch("a patch that makes it wrong", f"{D}/web", MERGE, {"spec": {"replicas": -2}})
patch("a patch of an old version", f"{D}/web", MERGE, {"metadata": {"resourceVersion": "1"}, "spec": {"replicas": 3}})
patch("a patch of what is not there", f"{D}/none", MERGE, {"spec": {"replicas": 3}})
patch("a patch with an unknown field", f"{D}/web?fieldValidation=Strict", MERGE, {"spec": {"replica": 3}}, differs="the message has the whole object")
step("a patch in another format", "PATCH", f"{D}/web", "a", "text/plain", differs="the message names the types that are accepted")
post("finalizers to be patched", f"{P}/configmaps", {"apiVersion": "v1", "kind": "ConfigMap", "metadata": {
    "name": "f", "finalizers": ["example.com/a", "example.com/b"]}})
patch("a strategic patch of a list of plain values", f"{P}/configmaps/f", STRATEGIC, {"metadata": {
    "$deleteFromPrimitiveList/finalizers": ["example.com/a"], "finalizers": ["example.com/c"]}})

# ── Server-side apply ─────────────────────────────────────────────────────────

namespace("apply")
A = ns("apply")
AD = f"{ns('apply', APPS)}/deployments"


def deployment(containers, **spec):
    return obj("apps/v1", "Deployment", "web", spec={
        "selector": {"matchLabels": {"app": "web"}},
        "template": {"metadata": {"labels": {"app": "web"}}, "spec": {"containers": containers}}, **spec})


patch("an apply creates", f"{AD}/web?fieldManager=one", APPLY, deployment(
    [{"name": "main", "image": "nginx:1", "ports": [{"containerPort": 80}],
      "env": [{"name": "A", "value": "1"}, {"name": "B", "value": "2"}]}], replicas=2))
patch("the same again", f"{AD}/web?fieldManager=one", APPLY, deployment(
    [{"name": "main", "image": "nginx:1", "ports": [{"containerPort": 80}],
      "env": [{"name": "A", "value": "1"}, {"name": "B", "value": "2"}]}], replicas=2))
patch("a field and an element less", f"{AD}/web?fieldManager=one", APPLY, deployment(
    [{"name": "main", "image": "nginx:1", "ports": [{"containerPort": 80}], "env": [{"name": "B", "value": "2"}]}]))
patch("another manager adds a container", f"{AD}/web?fieldManager=two", APPLY, deployment(
    [{"name": "side", "image": "side:1"}]))
patch("another manager wants another image", f"{AD}/web?fieldManager=two", APPLY, deployment(
    [{"name": "main", "image": "nginx:2"}, {"name": "side", "image": "side:1"}]))
patch("it takes the image by force", f"{AD}/web?fieldManager=two&force=true", APPLY, deployment(
    [{"name": "main", "image": "nginx:2"}, {"name": "side", "image": "side:1"}]))
patch("the first one is in conflict now", f"{AD}/web?fieldManager=one", APPLY, deployment(
    [{"name": "main", "image": "nginx:3", "ports": [{"containerPort": 80}]}], replicas=4))
patch("both want the same", f"{AD}/web?fieldManager=one", APPLY, deployment(
    [{"name": "main", "image": "nginx:2", "ports": [{"containerPort": 80}]}]))
patch("an update takes a field", f"{AD}/web?fieldManager=three", MERGE, {"spec": {"replicas": 9, "minReadySeconds": 5}})
patch("an apply against an update", f"{AD}/web?fieldManager=one", APPLY, deployment(
    [{"name": "main", "image": "nginx:2"}], replicas=4))
patch("two gives up everything it has", f"{AD}/web?fieldManager=two", APPLY, obj("apps/v1", "Deployment", "web"))
put("its status has a manager of its own", f"{AD}/web/status?fieldManager=controller", obj(
    "apps/v1", "Deployment", "web", spec=labelled({"app": "web"}), status={"replicas": 3}))
patch("an apply without a manager", f"{AD}/web", APPLY, deployment([{"name": "main", "image": "nginx:2"}]))
patch("an apply with a wrong value", f"{AD}/web?fieldManager=one", APPLY, deployment([{"name": "main", "image": 3}]), differs="the names of Go types and packages")
patch("an apply of an unknown field", f"{AD}/web?fieldManager=one", APPLY, deployment([], colour="red"))
patch("an apply with managed fields", f"{AD}/web?fieldManager=one", APPLY, {
    "apiVersion": "apps/v1", "kind": "Deployment", "metadata": {"name": "web", "managedFields": [
        {"manager": "a", "operation": "Apply", "apiVersion": "apps/v1", "fieldsType": "FieldsV1", "fieldsV1": {}}]}})
patch("an apply with a version, too old", f"{AD}/web?fieldManager=one", APPLY, {
    "apiVersion": "apps/v1", "kind": "Deployment", "metadata": {"name": "web", "resourceVersion": "1"}})
patch("force with a merge patch", f"{AD}/web?force=true", MERGE, {})
patch("a config map is applied", f"{A}/configmaps/c?fieldManager=one", APPLY, obj("v1", "ConfigMap", "c", data={"a": "1", "b": "2"}))
patch("a second manager shares it", f"{A}/configmaps/c?fieldManager=two", APPLY, obj("v1", "ConfigMap", "c", data={"b": "2", "c": "3"}))
patch("the first one leaves both", f"{A}/configmaps/c?fieldManager=one", APPLY, obj("v1", "ConfigMap", "c"))
patch("an apply only to see", f"{A}/configmaps/c?fieldManager=two&dryRun=All", APPLY, obj("v1", "ConfigMap", "c"))
patch("the config map after that", f"{A}/configmaps/c", MERGE, {}, agent="someone/2 (linux)")
patch("a service is applied", f"{A}/services/web?fieldManager=one", APPLY, obj("v1", "Service", "web", spec={
    "selector": {"app": "web"}, "ports": [{"port": 80, "name": "http"}, {"port": 53, "protocol": "UDP", "name": "dns"}]}))
patch("a port of it changes its key", f"{A}/services/web?fieldManager=one", APPLY, obj("v1", "Service", "web", spec={
    "selector": {"app": "web"}, "ports": [{"port": 81, "name": "http"}, {"port": 53, "protocol": "UDP", "name": "dns"}]}))
patch("finalizers are a set", f"{A}/configmaps/set?fieldManager=one", APPLY, {"apiVersion": "v1", "kind": "ConfigMap",
      "metadata": {"name": "set", "finalizers": ["example.com/a"]}})
patch("two of them", f"{A}/configmaps/set?fieldManager=two", APPLY, {"apiVersion": "v1", "kind": "ConfigMap",
      "metadata": {"name": "set", "finalizers": ["example.com/b"]}})
patch("one of them", f"{A}/configmaps/set?fieldManager=one", APPLY, obj("v1", "ConfigMap", "set"))
patch("managed fields are taken away", f"{A}/configmaps/c", MERGE, {"metadata": {"managedFields": [{}]}})
patch("an apply after that", f"{A}/configmaps/c?fieldManager=one", APPLY, obj("v1", "ConfigMap", "c", data={"n": "1"}))
patch("an apply of a role", f"{ns('apply', RBAC)}/roles/r?fieldManager=one", APPLY, obj(
    "rbac.authorization.k8s.io/v1", "Role", "r", rules=RULES))
patch("an apply of a pod", f"{A}/pods/p?fieldManager=one", APPLY, obj("v1", "Pod", "p", spec=POD))

# ── Lists ─────────────────────────────────────────────────────────────────────

namespace("list")
L = ns("list")
for i, tier in enumerate(["front", "back", "front", "none"]):
    labels = {} if tier == "none" else {"labels": {"tier": tier}}
    post(f"entry {i}", f"{L}/configmaps", {"apiVersion": "v1", "kind": "ConfigMap",
                                           "metadata": {"name": f"c{i}", **labels}})
get("a list", f"{L}/configmaps")
for selector in ["tier=front", "tier!=front", "tier%20in%20(front,back)", "tier%20notin%20(front)", "tier", "%21tier",
                 "tier==back", "tier=front,tier=back"]:
    get(f"labels {selector}", f"{L}/configmaps?labelSelector={selector}")
get("a wrong selector", f"{L}/configmaps?labelSelector=tier%20within%20(a)")
get("fields by name", f"{L}/configmaps?fieldSelector=metadata.name=c1")
get("fields by another name", f"{L}/configmaps?fieldSelector=metadata.name!=c1,metadata.namespace=list")
get("fields that are not there", f"{L}/configmaps?fieldSelector=data.a=1")
get("the first two", f"{L}/configmaps?limit=2")
get("a wrong continue", f"{L}/configmaps?limit=2&continue=abc", differs="the message of the JSON parser")
get("an empty list", f"{ns('list', APPS)}/deployments")
post("a pod in a list", f"{L}/pods", obj("v1", "Pod", "p", spec={**POD, "nodeName": "node-a"}))
get("pods of a node", f"{L}/pods?fieldSelector=spec.nodeName=node-a,status.phase=Pending")
get("pods of another node", f"{L}/pods?fieldSelector=spec.nodeName!=node-a")
get("pods as a table", f"{L}/pods", accept=TABLE)
get("config maps as a table", f"{L}/configmaps", accept=TABLE)
get("one as a table", f"{L}/configmaps/c1", accept=TABLE)
get("deployments as a table", f"{ns('update', APPS)}/deployments", accept=TABLE)
get("services as a table", f"{U}/services/web", accept=TABLE)
get("another format", f"{L}/configmaps", accept="text/html", differs="answers are not in protobuf")
delete("a collection", f"{L}/configmaps?labelSelector=tier=front")
get("what is left", f"{L}/configmaps")

# ── Deletion ──────────────────────────────────────────────────────────────────

namespace("delete")
X = ns("delete")
post("to be deleted", f"{X}/configmaps", obj("v1", "ConfigMap", "a"))
delete("a deletion", f"{X}/configmaps/a")
delete("a second one", f"{X}/configmaps/a")
post("with a finalizer", f"{X}/configmaps", {"apiVersion": "v1", "kind": "ConfigMap", "metadata": {
    "name": "f", "finalizers": ["example.com/a"]}})
delete("it waits for its finalizer", f"{X}/configmaps/f")
patch("no new finalizer now", f"{X}/configmaps/f", MERGE, {"metadata": {"finalizers": ["example.com/a", "example.com/b"]}},
      differs="the message says one thing twice")
patch("the finalizer is gone", f"{X}/configmaps/f", MERGE, {"metadata": {"finalizers": None}})
get("and the object with it", f"{X}/configmaps/f")
post("a pod of a node", f"{X}/pods", obj("v1", "Pod", "p", spec={**POD, "nodeName": "node-a"}))
delete("a pod gets its time", f"{X}/pods/p")
delete("less time", f"{X}/pods/p?gracePeriodSeconds=5")
delete("now", f"{X}/pods/p", {"kind": "DeleteOptions", "apiVersion": "v1", "gracePeriodSeconds": 0})
get("the pod is gone", f"{X}/pods/p")
post("a pod of no node", f"{X}/pods", obj("v1", "Pod", "q", spec=POD))
delete("nobody has to stop it", f"{X}/pods/q")
post("with a precondition", f"{X}/configmaps", obj("v1", "ConfigMap", "u"))
delete("another uid", f"{X}/configmaps/u", {"kind": "DeleteOptions", "apiVersion": "v1", "preconditions": {
    "uid": "00000000-0000-4000-8000-000000000001"}})
delete("another version", f"{X}/configmaps/u", {"kind": "DeleteOptions", "apiVersion": "v1", "preconditions": {
    "resourceVersion": "1"}})
delete("a wrong propagation", f"{X}/configmaps/u?propagationPolicy=Sideways")
delete("only to see a deletion", f"{X}/configmaps/u?dryRun=All")
get("still there", f"{X}/configmaps/u")
post("a deployment to be deleted", f"{ns('delete', APPS)}/deployments", obj(
    "apps/v1", "Deployment", "d", spec=labelled({"app": "d"})))
delete("an orphaning deletion", f"{ns('delete', APPS)}/deployments/d?propagationPolicy=Orphan", differs="nothing else has to look at the object, so it is gone at once")
post("a pod to be evicted", f"{X}/pods", obj("v1", "Pod", "e", spec={**POD, "nodeName": "node-a"}))
post("an eviction", f"{X}/pods/e/eviction", {"apiVersion": "policy/v1", "kind": "Eviction", "metadata": {
    "name": "e", "namespace": "delete"}, "deleteOptions": {"gracePeriodSeconds": 7}})
get("the evicted pod", f"{X}/pods/e")
delete("default stays", f"{CORE}/namespaces/default")
delete("a namespace", f"{CORE}/namespaces/delete")
post("nothing new in it", f"{X}/configmaps", obj("v1", "ConfigMap", "late"))

# ── What there is ─────────────────────────────────────────────────────────────

get("the core versions", "/api", differs="the address of the server")
get("the apps group", "/apis/apps")
get("no such group", "/apis/none.example.com", differs="no Status there")


def main():
    server, token = sys.argv[1:]
    context = ssl._create_unverified_context()  # Its own certificate, on loopback.
    opener = urllib.request.build_opener(
        urllib.request.ProxyHandler({}), urllib.request.HTTPSHandler(context=context))
    print("[")
    for i, one in enumerate(steps):
        body = one["body"]
        data = body.encode() if isinstance(body, str) else None if body is None else json.dumps(body).encode()
        headers = {"Authorization": f"Bearer {token}", "User-Agent": one["agent"]}
        if one["type"]:
            headers["Content-Type"] = one["type"]
        if one["accept"]:
            headers["Accept"] = one["accept"]
        request = urllib.request.Request(server + one["path"], data, headers, method=one["method"])
        try:
            answer = opener.open(request)
        except urllib.error.HTTPError as error:
            answer = error
        text = answer.read().decode()
        try:
            content = json.loads(text)
        except ValueError:
            content = text
        one["code"] = answer.status
        one["warnings"] = answer.headers.get_all("Warning") or []
        one["answer"] = content
        one = {key: value for key, value in one.items() if value is not None}
        print(json.dumps(one) + ("," if i + 1 < len(steps) else ""))
    print("]")


if __name__ == "__main__":
    main()
