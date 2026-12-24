# Changelog — cave-portal

All notable changes to this crate are recorded here.
Format follows [Keep a Changelog](https://keepachangelog.com/) loosely;
versions track the workspace cadence rather than per-crate semver until
the runtime hits `v1.0`.

## [Unreleased]

- **With a cluster in the data folder the pages about pods, nodes, endpoints and
  scaled objects show that cluster,** and nothing if it does not answer. The
  other pages still have sample data.
  - A tenant sees what is in the namespaces with its label `cave.io/tenant`. In a
    namespace without the label, the label of the object counts, and what has
    neither is the platform's (`system`). The nodes are the platform's as well.
  - Each of these pages reads the cluster itself, also `mesh` and the tabs of the
    dashboard. A cluster without KEDA has no scaled objects.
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
