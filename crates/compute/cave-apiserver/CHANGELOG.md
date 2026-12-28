# Changelog — cave-apiserver

All notable changes to this crate are recorded here.
Format follows [Keep a Changelog](https://keepachangelog.com/) loosely;
versions track the workspace cadence rather than per-crate semver until
the runtime hits `v1.0`.

## [Unreleased]

- What the rules of roles give is decided in the crate `cave-rights`, whose
  names `rbac` passes on. `PolicyRule` and `Subject` are plain types now, which
  are not read from JSON; the ones of the objects are in `resources`.
- A rule with a path is handed on by what it gives. Several stars at the end of
  a path are the same as one, as in Kubernetes.
- `jsonwebtoken` 12. A header parameter that is not known is passed over,
  whatever its type is (RFC 7515 section 4); one that was no text was a reason
  to refuse the token before. An empty secret is no key for HMAC.
- A watch hears of a change when it is kept (`ResourceStore::has_a_log`,
  `is_kept_up_to`). Without a log that is at once. Whoever writes a log takes the
  changes from `all_changes_since`. `latest` is `kept` now.
- At most 200 changes and 400 reads are waiting or worked on at the same time, as
  in kube-apiserver; the next one gets a 429 with `Retry-After`. A request that
  waits has no thread meanwhile (`ResourceStore::turn`).
- Before an object is refused for its size, it is stored without
  `managedFields`, as in Kubernetes, but not after an apply. The answer says the
  size of the object and the limit.
- An object is not stored in a namespace that goes meanwhile. `create_object`
  gives its function what is around the object, `Around`.
- An owner that waits for what belongs to it (`foregroundDeletion`) and for a
  finalizer of somebody else goes when both are done; it stayed before.
- Such an owner goes, too, when a client takes the last reference to it away.
- An apply, and an update that may make an object, are done whether the object
  comes or goes meanwhile.
- Requests that are large or unusual get an answer soon, and others wait less
  for it. The time for a list grows with its length, no longer with its square.
  The work is done beside the threads that serve the network, and the store is
  only locked to compare and to write. If an object has changed meanwhile, the
  change is made again on its new state; so `change_object` and `create_object`
  may call what they are given more than once.
- Limits, as in Kubernetes where it has them: an object has at most 1.5 MiB as
  JSON (413; a larger one that is there can become smaller), a JSON patch copies
  and moves at most 3 MiB and nests at most 128 levels, a YAML document stands
  for what goes with its length. An answer names at most 100 mistakes, and
  the warnings about unknown fields have at most 4 KiB. The changes that are
  kept for watches have at most 64 MiB together.
- What belongs to a deleted object goes with it, however long the chain is. It
  stays if it has another owner, also when the object is deleted in the
  foreground.
- An update or an apply that makes an object takes the right to create it, on
  the ports of a cluster (`Access::no_create`).
- `ObjectCheck::examine` gets the type of the body and reads it with the same
  function as the routes (`api::body`), in YAML and protobuf too. Before, roles
  and bindings in these were refused there.
- `rbac::not_covered` returns some of what is missing, not all of it. A rule
  that names more than 10,000 pieces is missing as a whole, unless one rule of
  the writer covers it.
- Of a parameter that is there twice the first one counts, as in Go.
- An eviction sets the condition of the pod only if the pod is the one that the
  preconditions name; with the current version of the pod it works.
- `DELETE /api/v1/namespaces` is a 405, as in Kubernetes.
- `ObjectMeta::whole` counts only for an object of the same kind.
- Quotas and limit ranges are stored and have no effect.
- A write to a status takes the metadata along that Kubernetes takes along: not
  the labels of a Deployment and not the owners of a Pod. What a node changes of
  its own object and of its pods has the limits of `NodeRestriction`;
  `Access::decide` says so with `Decision::AllowedTo`.
- An owner is what the whole reference names, not only its uid. An object that
  is created when its owner has just gone goes, too. `/version` says in the
  header `cave-collects` that the server sees to this itself.
- The kinds that the controllers, the scheduler and a kubelet ask for: Lease,
  EndpointSlice, PodDisruptionBudget, ControllerRevision, ReplicationController,
  CSINode, the events of `events.k8s.io`, and `namespaces/<name>/finalize`. An
  eviction asks the disruption budget of the pod.
- `default_roles` has the roles that Kubernetes 1.34 gives to the scheduler, to
  each controller and to the proxy of the nodes. A node may write its own
  status and that of its pods, renew its lease, and read what its pods name.
- The server takes and returns the objects of Kubernetes 1.34, for the 26 kinds
  it has. A manifest that works there works here, and comes back with the
  names, the defaults and the forms Kubernetes gives it. Before, the fields had
  names of their own (`api_version`, `resource_version`), every one was
  required, and one the server did not know was lost.
  - Bodies are JSON, YAML or protobuf; answers are JSON or YAML. Unknown fields
    and fields that are there twice go by `fieldValidation`.
  - The answers to 240 requests are compared with the ones a kube-apiserver
    1.34 gave (`tests/kubernetes`).
  - Lists have `limit` and `continue`, label and field selectors, and tables.
    Watches have bookmarks, start at a version, and end with 410 when it is too
    old. There are `/status`, `/scale`, `/binding` and `/eviction`, deletion
    with a grace period, finalizers and propagation, `generateName`, `dryRun`,
    discovery (also aggregated) and OpenAPI v3. Every error is a `Status`.
  - Patches: JSON patch, merge patch, strategic merge patch, and server-side
    apply with managed fields and conflicts.
  - A namespace has to be there before an object is created in it. The router
    creates `default`, `kube-system`, `kube-public` and `kube-node-lease`. What
    is in a deleted namespace goes five seconds later, as in Kubernetes.
  - Snapshots and logs of before are read, and are written in the new form.
    An older program cannot read the new ones.
    A value that an older program took and Kubernetes does not, a quantity like
    `512MB` for example, stays as it is until somebody changes the object.
  - The years of times have four digits, and a value without a type
    (`fieldsV1`) has at most 64 levels. The time at which a pod is to go is
    9999-12-31T23:59:59Z at the latest.
  - A new object that carries a version is answered with 500, as in
    Kubernetes, and a write that changes nothing gives no new version.
  - In Rust, the types of `resources` are views of an object:
    `ObjectMeta::whole` has the rest of it, so that what a controller reads,
    changes and writes loses nothing. The store has `object`, `create_object`,
    `change_object`, `delete_object`, `list_objects` and `changes_since` for
    whole objects.
- `access` decides who may do what: `Access::decide` takes who sends a request,
  its method and its address, and answers with "goes on", "goes on if the object
  in the body is one the sender may write", or a `Status` of 401, 403 or 404. It
  refuses what it does not know, so a new route needs a decision there;
  `tests/access.rs` walks the routes. cave-runtime puts it in front of the
  routes on the ports of a cluster; `router` is the routes alone, as before.
- `rbac` does what Kubernetes documents: `*/status` is the status of every
  resource, and `pods/*` is none; `subresources` are those of the resources in
  the same rule; a path needs a binding for the whole cluster; a binding that is
  written again replaces the one before; a service account without a namespace is
  one of the namespace of its binding. New are `RbacAuthorizer::from_store`,
  `rules_for` and `not_covered`.
- A `PolicyRule` has `non_resource_urls`, the `nonResourceURLs` of Kubernetes.
  It can be left out, and is not in objects from before.
- A namespaced resource can be listed for all namespaces, under the path
  without `namespaces/<name>` that Kubernetes has for it: `GET /api/v1/pods`,
  `GET /apis/apps/v1/deployments` and so on for the 20 of them. These paths
  were answered with 404.
- Tracked under `parity.manifest.toml` — see `docs/PARITY_INDEX.md` for the
  current fill / honest ratios.
- The store is safe for several writers. Every create, update, status write
  and deletion gets the next number of one counter as
  `metadata.resource_version`, and the stored, the returned and the published
  object carry it; before, an object kept the number its sender had put there.
  The rules are those of Kubernetes (API concepts, "Updates to existing
  resources"; API conventions, "Concurrency Control and Consistency" and "Spec
  and Status"; kubernetes/kubernetes v1.36.0, `staging/src/k8s.io/apiserver`).
  What callers see:
  - An update that names another version than the stored one is refused, with
    `ApiError::Conflict`. One that names none (0) goes over whatever is there.
  - A new object that carries a version is refused, with `ApiError::Invalid`
    and over HTTP with 422. `ObjectMeta::new` carries none: 0, before 1.
  - `update` leaves the status, the uid and the time of creation of the object
    as they are. The new `update_status` writes the status and nothing else,
    for the 13 kinds that have one.
  - `PUT …/status` writes the status only; before, it stored the whole
    request. `PUT …/scale` answers with the scale as it is stored; before,
    with the body of the request. Both, for pods and deployments, answer an
    error with a `Status` body, and a conflict with 409; before, every error
    was a 404 with a line of text.
  - The new `create_or_replace` is a create or an update in one step. Watchers
    are told which of the two it was, and so is the caller.
  - Watchers see the changes in the order of their versions. Of two creations
    of one name at the same moment, one is refused; before, both could succeed.
  - `list` returns the objects of one moment, sorted by namespace and name.
  - `snapshot`, `restore_snapshot`, `restore_change` and `skip_versions` are for
    writing a store to the disk and filling it from there. `upsert` belongs to
    them and is called `restore_object`: it tells nobody and gives no version.

## [0.1.0] — 2026-05-22

Initial OSS launch (see ADR-148 — OSS launch history strategy).
The pre-launch history was squashed; see the workspace `CHANGELOG`
or `docs/oss-launch-final-audit-2026-05-19.md` for the launch audit.
