# SPDX-License-Identifier: AGPL-3.0-or-later
# Copyright 2026 Cave Runtime contributors
"""The requests about the kinds that controllers, the scheduler and a kubelet
write, beside those of `record.py`, which says how the server is started.

    record_controllers.py https://127.0.0.1:16443 <token> > recorded_controllers.json
"""

import record
from record import (APPLY, APPS, CORE, JSON, JSON_PATCH, MERGE, POD, STORAGE, STRATEGIC, TABLE,
                    delete, get, labelled, namespace, ns, obj, patch, post, put, step)

COORDINATION = "/apis/coordination.k8s.io/v1"
DISCOVERY = "/apis/discovery.k8s.io/v1"
EVENTS = "/apis/events.k8s.io/v1"
POLICY = "/apis/policy/v1"
LEASE = "coordination.k8s.io/v1"
SLICE = "discovery.k8s.io/v1"
EVENT = "events.k8s.io/v1"
BUDGET = "policy/v1"
CSI = "storage.k8s.io/v1"
NOW = "2026-01-01T00:00:00.123456Z"
GO = "the names of Go types and packages"

record.steps.clear()
namespace("more")
M = ns("more")

# ── Leases ────────────────────────────────────────────────────────────────────

L = f"{ns('more', COORDINATION)}/leases"
post("a lease", L, obj(LEASE, "Lease", "leader", spec={
    "holderIdentity": "a", "leaseDurationSeconds": 15, "acquireTime": NOW, "renewTime": NOW, "leaseTransitions": 0}))
post("a lease of nobody", L, obj(LEASE, "Lease", "free"))
post("a lease taken twice", L, obj(LEASE, "Lease", "leader"))
put("a lease is renewed", f"{L}/leader", obj(LEASE, "Lease", "leader", spec={
    "holderIdentity": "a", "leaseDurationSeconds": 15, "acquireTime": NOW,
    "renewTime": "2026-01-01T00:00:10.500000Z", "leaseTransitions": 1}))
put("a lease of an old version", f"{L}/leader", {
    "apiVersion": LEASE, "kind": "Lease", "metadata": {"name": "leader", "resourceVersion": "1"}, "spec": {}})
put("a lease that is made by an update", f"{L}/updated", obj(LEASE, "Lease", "updated", spec={"holderIdentity": "b"}))
patch("a lease that is made by an apply", f"{L}/applied?fieldManager=one", APPLY, obj(
    LEASE, "Lease", "applied", spec={"holderIdentity": "c", "renewTime": NOW}))
patch("a holder less", f"{L}/leader", MERGE, {"spec": {"holderIdentity": None}})
post("a lease without a duration", L, obj(LEASE, "Lease", "x", spec={
    "leaseDurationSeconds": 0, "leaseTransitions": -1}))
post("a lease with a short time", L, obj(LEASE, "Lease", "x", spec={"renewTime": "2026-01-01T00:00:10.5Z"}), differs=GO)
post("a lease with a preferred holder", L, obj(LEASE, "Lease", "x", spec={"preferredHolder": "b"}))
post("a lease with a wrong strategy", L, obj(LEASE, "Lease", "y", spec={"strategy": "Fastest"}))
post("a lease with a wrong time", L, obj(LEASE, "Lease", "x", spec={"renewTime": "now"}), differs=GO)
get("the leases", L)
get("the leases as a table", L, accept=TABLE)
get("a lease by its name", f"{L}?fieldSelector=metadata.name=free")
get("a lease has no status", f"{L}/leader/status")
delete("a lease is given up", f"{L}/free")

# ── Endpoint slices ───────────────────────────────────────────────────────────

S = f"{ns('more', DISCOVERY)}/endpointslices"
FULL = {
    "apiVersion": SLICE, "kind": "EndpointSlice",
    "metadata": {"name": "web-1", "labels": {"kubernetes.io/service-name": "web"}},
    "addressType": "IPv4",
    "endpoints": [
        {"addresses": ["192.0.2.1"], "conditions": {"ready": True, "serving": True, "terminating": False},
         "nodeName": "node-a", "zone": "a", "targetRef": {"kind": "Pod", "name": "p", "namespace": "more"},
         "hints": {"forZones": [{"name": "a"}]}},
        {"addresses": ["192.0.2.2", "192.0.2.3"], "conditions": {"ready": False}, "hostname": "two"},
        {"addresses": ["192.0.2.4"]}],
    "ports": [{"name": "http", "port": 80, "protocol": "TCP", "appProtocol": "kubernetes.io/h2c"},
              {"port": 53, "protocol": "UDP"}]}
post("a slice", S, FULL)
post("a slice without endpoints", S, {
    "apiVersion": SLICE, "kind": "EndpointSlice", "metadata": {"generateName": "web-", "name": "empty"},
    "addressType": "IPv6", "endpoints": []})
post("a slice without any field", S, obj(SLICE, "EndpointSlice", "x"))
post("a slice with a wrong type", S, obj(SLICE, "EndpointSlice", "x", addressType="IPv5", endpoints=[]))
post("a slice with wrong addresses", S, obj(SLICE, "EndpointSlice", "x", addressType="IPv4", endpoints=[
    {"addresses": []}, {"addresses": ["2001:db8::1"]}, {"addresses": ["none"]}, {"addresses": ["127.0.0.1"]}]))
post("a slice with addresses of the other family", S, obj(SLICE, "EndpointSlice", "x", addressType="IPv6", endpoints=[
    {"addresses": ["192.0.2.1"]}]))
post("a slice with wrong ports", S, obj(SLICE, "EndpointSlice", "x", addressType="IPv4", endpoints=[], ports=[
    {"name": "a", "port": 1}, {"name": "a", "port": 2}, {"name": "A_B", "port": 3, "protocol": "ICMP"}]))
post("a slice with wrong hints", S, obj(SLICE, "EndpointSlice", "x", addressType="IPv4", endpoints=[
    {"addresses": ["192.0.2.1"], "hostname": "Not A Name", "nodeName": "Not_A_Node",
     "hints": {"forZones": [{"name": "a"}, {"name": "a"}, {"name": "b c"}]}}]))
post("a slice of names", S, obj(SLICE, "EndpointSlice", "names", addressType="FQDN", endpoints=[
    {"addresses": ["www.example.com"]}]))
post("a slice of wrong names", S, obj(SLICE, "EndpointSlice", "x", addressType="FQDN", endpoints=[
    {"addresses": ["www"]}]))
put("the endpoints of a slice change", f"{S}/web-1", {**FULL, "endpoints": FULL["endpoints"][:1]})
patch("its labels change, and its generation", f"{S}/web-1", MERGE, {"metadata": {"labels": {"a": "b"}}})
patch("its annotations change, not its generation", f"{S}/web-1", MERGE, {"metadata": {"annotations": {"a": "b"}}})
patch("its type cannot change", f"{S}/web-1", MERGE, {"addressType": "IPv6"})
patch("a strategic patch replaces the endpoints", f"{S}/web-1", STRATEGIC, {"endpoints": [{"addresses": ["192.0.2.9"]}]})
patch("a slice is applied", f"{S}/applied?fieldManager=one", APPLY, {
    "apiVersion": SLICE, "kind": "EndpointSlice", "metadata": {"name": "applied"}, "addressType": "IPv4",
    "endpoints": [{"addresses": ["192.0.2.1"]}], "ports": [{"name": "", "port": 80}]})
get("the slices", S)
get("the slices of a service", f"{S}?labelSelector=kubernetes.io/service-name=web")
get("the slices as a table", S, accept=TABLE)
delete("a slice goes", f"{S}/empty")

# ── Disruption budgets ────────────────────────────────────────────────────────

B = f"{ns('more', POLICY)}/poddisruptionbudgets"
post("a budget", B, obj(BUDGET, "PodDisruptionBudget", "web", spec={
    "minAvailable": 2, "selector": {"matchLabels": {"app": "web"}}}, status={"disruptionsAllowed": 9}))
post("a budget by share", B, obj(BUDGET, "PodDisruptionBudget", "share", spec={
    "maxUnavailable": "25%", "unhealthyPodEvictionPolicy": "AlwaysAllow", "selector": {}}))
post("a budget with both", B, obj(BUDGET, "PodDisruptionBudget", "x", spec={
    "minAvailable": 1, "maxUnavailable": 1}), differs="the message has a Go struct")
post("a budget of more than all", B, obj(BUDGET, "PodDisruptionBudget", "x", spec={"minAvailable": "101%"}))
post("a budget below nothing", B, obj(BUDGET, "PodDisruptionBudget", "x", spec={"maxUnavailable": -1}))
post("a budget with a wrong share", B, obj(BUDGET, "PodDisruptionBudget", "x", spec={"minAvailable": "many"}))
post("a budget with a wrong policy", B, obj(BUDGET, "PodDisruptionBudget", "x", spec={
    "minAvailable": 1, "unhealthyPodEvictionPolicy": "Never"}))
post("a budget with a wrong selector", B, obj(BUDGET, "PodDisruptionBudget", "x", spec={
    "minAvailable": 1, "selector": {"matchExpressions": [{"key": "a", "operator": "Near"}]}}))
post("a budget for nothing", B, obj(BUDGET, "PodDisruptionBudget", "nothing"))
put("a budget is not replaced without a version", f"{B}/web", obj(BUDGET, "PodDisruptionBudget", "web", spec={
    "minAvailable": 1, "selector": {"matchLabels": {"app": "web"}}}))
patch("a budget changes, and its generation", f"{B}/web", MERGE, {"spec": {"minAvailable": 1}})
STATUS = {"disruptionsAllowed": 1, "currentHealthy": 2, "desiredHealthy": 1, "expectedPods": 2, "observedGeneration": 2,
          "conditions": [{"type": "DisruptionAllowed", "status": "True", "reason": "SufficientPods", "message": "",
                          "lastTransitionTime": "2026-01-01T00:00:00Z", "observedGeneration": 2}]}
patch("the status of a budget", f"{B}/web/status", MERGE, {"spec": {"minAvailable": 7}, "status": STATUS})
patch("a status below nothing", f"{B}/web/status", MERGE, {"status": {"disruptionsAllowed": -1}})
get("the status is read", f"{B}/web/status")
get("the budgets", B)
get("the budgets as a table", B, accept=TABLE)

# ── Evictions and budgets ─────────────────────────────────────────────────────

namespace("evict")
E = ns("evict")
EB = f"{ns('evict', POLICY)}/poddisruptionbudgets"


def pod(name, app, phase="Running", ready="True"):
    post(f"a pod {name}", f"{E}/pods", {"apiVersion": "v1", "kind": "Pod", "metadata": {
        "name": name, "labels": {"app": app}}, "spec": {**POD, "nodeName": "node-a"}})
    if phase != "Pending":
        patch(f"{name} is {phase}", f"{E}/pods/{name}/status", STRATEGIC, {"status": {"phase": phase, "conditions": [
            {"type": "Ready", "status": ready}]}})


def evict(name, pod_name, **more):
    post(name, f"{E}/pods/{pod_name}/eviction", {"apiVersion": "policy/v1", "kind": "Eviction", "metadata": {
        "name": pod_name, "namespace": "evict"}, **more})


def budget(name, app, allowed, healthy, desired, generation=1, **spec):
    post(f"a budget {name}", EB, obj(BUDGET, "PodDisruptionBudget", name, spec={
        "minAvailable": 1, "selector": {"matchLabels": {"app": app}}, **spec}))
    if generation:
        patch(f"the status of {name}", f"{EB}/{name}/status", MERGE, {"status": {
            "disruptionsAllowed": allowed, "currentHealthy": healthy, "desiredHealthy": desired, "expectedPods": 2,
            "observedGeneration": generation}})


budget("one", "one", 1, 2, 1)
pod("one-1", "one")
pod("one-2", "one")
evict("only to see an eviction", "one-1", deleteOptions={"dryRun": ["All"]})
evict("the budget allows one", "one-1")
get("the budget after that", f"{EB}/one")
get("the pod after that", f"{E}/pods/one-1")
evict("and no second one", "one-2")
get("the second pod stays as it is", f"{E}/pods/one-2")
pod("one-3", "one", phase="Pending")
evict("a pod that does not run yet", "one-3")
pod("one-4", "one", phase="Succeeded")
evict("a pod that has ended", "one-4")
budget("new", "new", 0, 0, 0, generation=0)
pod("new-1", "new")
evict("a budget nobody has looked at", "new-1")
budget("sick", "sick", 0, 1, 1)
pod("sick-1", "sick", ready="False")
evict("a pod that is not ready, and enough others", "sick-1")
budget("less", "less", 0, 0, 1)
pod("less-1", "less", ready="False")
evict("a pod that is not ready, and not enough others", "less-1")
budget("always", "always", 0, 0, 1, unhealthyPodEvictionPolicy="AlwaysAllow")
pod("always-1", "always", ready="False")
evict("a pod that is not ready may always go", "always-1")
budget("two-a", "two", 1, 2, 1)
budget("two-b", "two", 1, 2, 1)
pod("two-1", "two")
evict("a pod with two budgets", "two-1")
evict("a pod that is not there", "none")
pod("free", "free")
evict("a pod with another uid", "free", deleteOptions={"preconditions": {"uid": "00000000-0000-4000-8000-000000000001"}})
evict("a pod without a budget", "free")

# ── Controller revisions ──────────────────────────────────────────────────────

R = f"{ns('more', APPS)}/controllerrevisions"
OWNER = [{"apiVersion": "apps/v1", "kind": "StatefulSet", "name": "db", "controller": True, "blockOwnerDeletion": True,
          "uid": "00000000-0000-4000-8000-000000000002"}]
REVISION = {"apiVersion": "apps/v1", "kind": "ControllerRevision", "metadata": {"name": "db-1",
            "labels": {"app": "db"}, "ownerReferences": OWNER}, "revision": 1,
            "data": {"spec": {"template": {"$patch": "replace", "spec": {"containers": [{"image": "a", "name": "c"}]}}}}}
post("a revision", R, REVISION)
post("a revision of nobody", R, obj("apps/v1", "ControllerRevision", "alone", revision=0, data={}))
post("a revision without data", R, obj("apps/v1", "ControllerRevision", "x", revision=1))
post("a revision with other data", R, obj("apps/v1", "ControllerRevision", "x", revision=1, data=[1]))
post("a revision below nothing", R, obj("apps/v1", "ControllerRevision", "x", revision=-1, data={}))
put("a revision gets another number", f"{R}/db-1", {**REVISION, "revision": 3})
patch("its data cannot change", f"{R}/db-1", MERGE, {"data": {"a": "b"}}, differs="the message has a Go struct")
get("the revisions", R)
get("the revisions as a table", R, accept=TABLE)

# ── Replication controllers ───────────────────────────────────────────────────

C = f"{M}/replicationcontrollers"
TEMPLATE = {"metadata": {"labels": {"app": "old"}}, "spec": POD}
post("a replication controller", C, obj("v1", "ReplicationController", "old", spec={"template": TEMPLATE}))
post("one with a selector", C, obj("v1", "ReplicationController", "chosen", spec={
    "replicas": 2, "minReadySeconds": 3, "selector": {"app": "old"}, "template": TEMPLATE}))
post("one that selects others", C, obj("v1", "ReplicationController", "x", spec={
    "selector": {"app": "new"}, "template": TEMPLATE}))
post("one without a template", C, obj("v1", "ReplicationController", "x", spec={"selector": {"a": "b"}}))
post("one with nothing", C, obj("v1", "ReplicationController", "x", spec={}))
post("one below nothing", C, obj("v1", "ReplicationController", "x", spec={"replicas": -1, "template": TEMPLATE}))
patch("one more", f"{C}/old", MERGE, {"spec": {"replicas": 2}})
put("its status", f"{C}/old/status", obj("v1", "ReplicationController", "old", spec={"template": TEMPLATE}, status={
    "replicas": 2, "readyReplicas": 1, "observedGeneration": 2}))
put("a status with more ready than there are", f"{C}/old/status", obj("v1", "ReplicationController", "old", spec={
    "template": TEMPLATE}, status={"replicas": 1, "readyReplicas": 2}))
get("its scale", f"{C}/old/scale")
patch("its scale changes", f"{C}/old/scale", MERGE, {"spec": {"replicas": 5}})
get("the replication controllers", C)
get("the replication controllers as a table", C, accept=TABLE)
delete("it leaves its pods alone", f"{C}/chosen", differs="nothing else has to look at the object, so it is gone at once")

# ── CSI nodes ─────────────────────────────────────────────────────────────────

N = f"{STORAGE}/csinodes"
DRIVER = {"name": "disk.example.com", "nodeID": "n1", "topologyKeys": ["example.com/zone"], "allocatable": {"count": 5}}
post("a CSI node", N, obj(CSI, "CSINode", "node-a", spec={"drivers": [DRIVER]}))
post("a CSI node without drivers", N, obj(CSI, "CSINode", "node-b", spec={"drivers": []}))
post("a CSI node without a spec", N, obj(CSI, "CSINode", "node-c"))
post("a CSI node with wrong drivers", N, obj(CSI, "CSINode", "x", spec={"drivers": [
    {"name": "", "nodeID": ""}, {**DRIVER, "topologyKeys": ["a", "a"], "allocatable": {"count": -1}}, DRIVER]}))
patch("a second driver", f"{N}/node-a", MERGE, {"spec": {"drivers": [DRIVER, {"name": "b.example.com", "nodeID": "n"}]}})
patch("a driver cannot change", f"{N}/node-a", MERGE, {"spec": {"drivers": [{**DRIVER, "nodeID": "n2"}]}},
      differs="the message has a Go struct")
get("the CSI nodes", N)
get("the CSI nodes as a table", N, accept=TABLE)

# ── Events, in both groups ────────────────────────────────────────────────────

V = f"{ns('more', EVENTS)}/events"
ABOUT = {"apiVersion": "v1", "kind": "Pod", "name": "p", "namespace": "more", "uid": "u"}
NEW = {"apiVersion": EVENT, "kind": "Event", "metadata": {"name": "p.1"}, "eventTime": NOW, "regarding": ABOUT,
       "related": {"kind": "Node", "name": "node-a"}, "reason": "Scheduled", "action": "Binding", "type": "Normal",
       "note": "assigned", "reportingController": "default-scheduler", "reportingInstance": "s-1"}
post("an event of the new group", V, NEW)
get("the same in the core group", f"{M}/events/p.1")
get("it is read in its own", f"{V}/p.1")
post("an event of the core group", f"{M}/events", {
    "apiVersion": "v1", "kind": "Event", "metadata": {"name": "p.2"}, "involvedObject": ABOUT, "reason": "Started",
    "message": "it runs", "type": "Normal", "count": 2, "firstTimestamp": "2026-01-01T00:00:00Z",
    "lastTimestamp": "2026-01-01T00:01:00Z", "source": {"component": "kubelet", "host": "node-a"}})
get("the same in the new group", f"{V}/p.2")
patch("a series", f"{V}/p.1", STRATEGIC, {"series": {"count": 2, "lastObservedTime": "2026-01-01T00:02:00.000001Z"}})
patch("a series in the core group", f"{M}/events/p.1", STRATEGIC, {"series": {
    "count": 3, "lastObservedTime": "2026-01-01T00:03:00.000001Z"}})
patch("a series of one", f"{V}/p.1", STRATEGIC, {"series": {"count": 1}})
patch("a note cannot change", f"{V}/p.1", MERGE, {"note": "other"})
patch("a message can", f"{M}/events/p.2", MERGE, {"message": "other", "count": 3})
patch("a JSON patch of a note", f"{V}/p.1", JSON_PATCH, [{"op": "test", "path": "/note", "value": "assigned"}])
post("an event with little", V, {"apiVersion": EVENT, "kind": "Event", "metadata": {"name": "x"}, "regarding": ABOUT})
post("an event with old fields", V, {**NEW, "metadata": {"name": "x"}, "deprecatedCount": 1, "type": "Other",
                                     "deprecatedFirstTimestamp": "2026-01-01T00:00:00Z",
                                     "deprecatedSource": {"component": "a"}})
post("an event without who and what", V, {"apiVersion": EVENT, "kind": "Event", "metadata": {"name": "x"},
                                          "eventTime": NOW, "regarding": ABOUT, "type": "Normal"})
post("an event about another namespace", f"{M}/events", {
    "apiVersion": "v1", "kind": "Event", "metadata": {"name": "x"}, "involvedObject": {"kind": "Pod", "namespace": "other"}})
post("a core event with a time and nothing else", f"{M}/events", {
    "apiVersion": "v1", "kind": "Event", "metadata": {"name": "x"}, "involvedObject": ABOUT, "eventTime": NOW})
get("the events of the new group", V)
get("the events of the core group", f"{M}/events")
get("the events of the new group as a table", V, accept=TABLE)
get("events about a pod", f"{V}?fieldSelector=regarding.name=p,reason=Scheduled")
get("events by their controller", f"{V}?fieldSelector=reportingController=default-scheduler")
get("events by the old field", f"{V}?fieldSelector=involvedObject.name=p")
get("events by their source", f"{M}/events?fieldSelector=source=default-scheduler")
patch("an event is applied", f"{V}/applied?fieldManager=one", APPLY, {**NEW, "metadata": {"name": "applied"}})
put("an event made by an update", f"{V}/updated", {**NEW, "metadata": {"name": "updated"}})
delete("an event goes in one group", f"{V}/p.1")
get("and is gone in the other", f"{M}/events/p.1")
delete("all events", f"{M}/events", differs="the order of the list")
get("no event is left", V)

# ── What a write to a status changes beside it ────────────────────────────────

NOTED = {"labels": {"l": "1"}, "annotations": {"n": "1"}, "finalizers": ["example.com/a"], "ownerReferences": [
    {"apiVersion": "v1", "kind": "Pod", "name": "none", "uid": "00000000-0000-0000-0000-000000000001"}]}
TWICE = "the metadata is looked at twice, and a cause is there for each time"
W = ns("more", APPS)
post("a deployment to note something on", f"{W}/deployments", obj("apps/v1", "Deployment", "noted", spec={
    "replicas": 0, "selector": {"matchLabels": {"a": "b"}},
    "template": {"metadata": {"labels": {"a": "b"}}, "spec": POD}}))
post("a pod to note something on", f"{M}/pods", obj("v1", "Pod", "noted", spec=POD))
post("a node to note something on", f"{CORE}/nodes", {"apiVersion": "v1", "kind": "Node", "metadata": {"name": "noted"}})
post("a budget to note something on", B, obj(BUDGET, "PodDisruptionBudget", "noted", spec={"minAvailable": 1}))
for what, path in [("deployment", f"{W}/deployments/noted"), ("pod", f"{M}/pods/noted"),
                   ("node", f"{CORE}/nodes/noted"), ("budget", f"{B}/noted")]:
    patch(f"notes with the status of a {what}", f"{path}/status", MERGE, {"metadata": NOTED, "spec": {"paused": True}})
    patch(f"other notes with the status of a {what}", f"{path}/status", MERGE, {"metadata": {
        "annotations": {"n": "2", "m": "1"}, "finalizers": None, "ownerReferences": None}})
    patch(f"notes that are applied with the status of a {what}", f"{path}/status?fieldManager=one", APPLY, {
        **({"apiVersion": "apps/v1", "kind": "Deployment"} if what == "deployment" else
           {"apiVersion": "policy/v1", "kind": "PodDisruptionBudget"} if what == "budget" else
           {"apiVersion": "v1", "kind": what.title()}),
        "metadata": {"labels": {"by": "one"}, "annotations": {"by": "one"}}})
    patch(f"a wrong label with the status of a {what}", f"{path}/status", MERGE, {
        "metadata": {"labels": {"not a name": "1"}}}, differs=TWICE)
    patch(f"a wrong finalizer with the status of a {what}", f"{path}/status", MERGE, {
        "metadata": {"finalizers": ["Not A Name"]}}, differs=TWICE)
    patch(f"a finalizer for the {what}", f"{path}/status", MERGE, {"metadata": {"finalizers": ["example.com/a"]}})
    delete(f"the {what} waits", f"{path}?gracePeriodSeconds=0")
    patch(f"another finalizer for the {what} that waits", f"{path}/status", MERGE, {
        "metadata": {"finalizers": ["example.com/a", "example.com/b"]}}, differs=TWICE)
    patch(f"the last finalizer of the {what} goes", f"{path}/status", MERGE, {"metadata": {"finalizers": []}})
    get(f"and the {what} with it", path)

# ── The end of a namespace ────────────────────────────────────────────────────

post("a namespace with finalizers", f"{CORE}/namespaces", {
    "apiVersion": "v1", "kind": "Namespace", "metadata": {"name": "ends"}, "spec": {"finalizers": ["example.com/a"]}})
put("a finalizer less", f"{CORE}/namespaces/ends/finalize", {
    "apiVersion": "v1", "kind": "Namespace", "metadata": {"name": "ends"}, "spec": {"finalizers": ["example.com/a"]}})
put("not by a plain update", f"{CORE}/namespaces/ends", {
    "apiVersion": "v1", "kind": "Namespace", "metadata": {"name": "ends", "labels": {"a": "b"}}, "spec": {}})
put("a wrong finalizer", f"{CORE}/namespaces/ends/finalize", {
    "apiVersion": "v1", "kind": "Namespace", "metadata": {"name": "ends"}, "spec": {"finalizers": ["Not A Name"]}})
put("no finalizer for what is not there", f"{CORE}/namespaces/none/finalize", {
    "apiVersion": "v1", "kind": "Namespace", "metadata": {"name": "none"}, "spec": {}})
get("finalize cannot be read", f"{CORE}/namespaces/ends/finalize")
delete("the namespace is to go", f"{CORE}/namespaces/ends")
put("its last finalizer goes", f"{CORE}/namespaces/ends/finalize", {
    "apiVersion": "v1", "kind": "Namespace", "metadata": {"name": "ends"}, "spec": {}})
get("and the namespace with it", f"{CORE}/namespaces/ends")

# ── What there is ─────────────────────────────────────────────────────────────

for group in ["coordination.k8s.io", "discovery.k8s.io", "events.k8s.io", "policy"]:
    get(f"the group {group}", f"/apis/{group}")
for path in [COORDINATION, DISCOVERY, EVENTS, POLICY]:
    get(f"the resources of {path}", path)

if __name__ == "__main__":
    record.main()
