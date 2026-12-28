# Changelog — cave-portal

All notable changes to this crate are recorded here.
Format follows [Keep a Changelog](https://keepachangelog.com/) loosely;
versions track the workspace cadence rather than per-crate semver until
the runtime hits `v1.0`.

## [Unreleased]

- When no client can be made from the kubeconfig of the cluster, the pages that
  ask the apiserver say that it does not answer.
- Pods, nodes, endpoints and scaled objects of a cluster belong to the tenant
  that their label `cave.io/tenant` names, and to the platform without it. The
  administrator of a tenant sees those of the tenant.
- **The pages of a new server are empty.** Users, clusters, rules and figures that
  were examples from the source are gone from every server; only the tests of
  this crate have them (feature `examples`). A table without rows says what would
  stand there, and that the pages are not connected to the modules yet. Settings
  that no route keeps are not offered.
- `AdminState::default()` is empty. `account::profile`, `two_factor`,
  `applications` and the pages of `auth_admin` take the state.
- With a cluster, the pages about pods, nodes, endpoints and ScaledObjects say
  whether it has none, whether the apiserver does not let the portal read them, or
  whether it does not answer, and when their rows are from an earlier answer. No
  page makes up volumes, events or figures out of the pods and nodes there are.
  They find a cluster in `$CAVE_DATA_DIR` and in `~/.cave`, too.
- `POST /api/bulk/submit` answers 501. It said that everything was done, noted
  that in the list of activities, and did nothing.
- The command palette opens: the browser can read its list now. What it sends has
  the token of the page.
- The pages sign out with `POST /auth/logout`, and send the token of the page
  with what they change.
- Whoever has the roles `tenant_admin` and `platform_admin` gets the pages of
  the platform, in whatever order the roles are.
- `/admin/people` shows the people of the server. `/account/password` and
  `/account/sessions` are for everybody who is signed in, with any role, and
  show their own; cave-runtime has the routes, since it has the people. The
  page asks for the password that the server asks for, 15 characters or more
  (NIST SP 800-63B-4, section 3.1.1.2); before, it asked for eight, of four
  kinds.
- "Sign out" and the other actions of the command palette are sent with `POST`.
- **The pages take from the session who they are for.** A handler that takes a
  `Session` runs only for somebody who is signed in as the administrator of the
  platform or of a tenant, and answers 401 or 403 to everybody else. The
  administrator of a tenant gets the tenant of the token. `tenant_id` in the
  address is which tenant the administrator of the platform looks at; it can be
  left out, and one that is not a name of a tenant gets 400.
  `extract_ctx_from_query` and `AdminQuery` are gone.
- **`/admin/compliance` has its crates again.** Every lookup went to
  `crates/<crate>`, so the matrix was empty and every detail page an error since
  the crates sit in area folders. The folder of a crate comes from
  `cave_kernel::parity::find_crate_dir` now, for the matrix, the portal and
  cavectl signals, the ignored tests, the commits and the live `[parity]` block.
  The name in the address is compared with the names of the folders and no
  longer used as a path.
- **`/admin/upstream` has its ratios again** (110 reports for this repository
  instead of 0), and names the parity manifests that cannot be read or parsed,
  with the reason, for the platform admin. The table says `unusable manifest`
  about a tracked crate with such a manifest instead of `no manifest`.
- For users of the library: `build_parity_index_at` returns a `ParityIndex`
  (reports and problems), `build_tracker_rows` takes one, and `TrackerRow` has
  the field `manifest_unusable`. New `compliance::render_with_view_at`:
  `render_with_view` for a workspace that the caller names.
- Tracked under `parity.manifest.toml` — see `docs/PARITY_INDEX.md` for the
  current fill / honest ratios.

## [0.1.0] — 2026-05-22

Initial OSS launch (see ADR-148 — OSS launch history strategy).
The pre-launch history was squashed; see the workspace `CHANGELOG`
or `docs/oss-launch-final-audit-2026-05-19.md` for the launch audit.
