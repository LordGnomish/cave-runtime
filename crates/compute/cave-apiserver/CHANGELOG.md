# Changelog — cave-apiserver

All notable changes to this crate are recorded here.
Format follows [Keep a Changelog](https://keepachangelog.com/) loosely;
versions track the workspace cadence rather than per-crate semver until
the runtime hits `v1.0`.

## [Unreleased]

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
