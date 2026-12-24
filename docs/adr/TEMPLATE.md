# ADR-AREA-TOPIC-001: the decision in one line

<!--
Copy this file to docs/adr/ under the name of the new record, and add a row to
the index in docs/adr/README.md, which also says how records are named and what
the states mean. The sections are those of the issue form,
.github/ISSUE_TEMPLATE/adr_proposal.md, so the text of a proposal fits in here.

One to two pages. Write what somebody can check: a file, a pull request, a
number and where it comes from. Leave out a section that has nothing to say,
and take these comments out. The portal reads the state from the line that
begins with **Status:**, so that line keeps its form.
-->

**Status:** Proposed

**Date:** YYYY-MM-DD

**Author:** who has written it, and who has decided

**Scope:** the crates or documents that it binds

**Related:** other records

## Context

<!-- What forces are at play? What's the problem? What constraints are
     non-negotiable (Linux 7.1+, PQC-only, AGPL, Charter v2, line-by-line
     parity)? Cite the relevant sections. -->

## Decision

<!-- The concrete decision, in numbered sentences that a pull request can be
     compared with. -->

## Rationale

<!-- Why this option over the alternatives? Quantify when possible (build time,
     binary size, audit cost, dependency count). -->

## Alternatives considered

- **Option A.** Rejected because …
- **Option B.** Rejected because …

## Consequences

### Positive

- …

### Negative / accepted cost

- …

### Open questions

- …

## Affected crates

<!-- The crates whose parity.manifest.toml or src/ this decision touches. -->

- `cave-…` — paperwork only / src changes / new module / scope_cut

## Charter v2 gate impact

<!-- Will this decision change how any of the 8 gates are evaluated? -->

- Gate …: no change / new rule / relaxation

## Migration / rollout

<!-- How do existing crates come into compliance, and in which order do the
     pull requests go in? -->

## Looked at again

<!-- When, or after which event, somebody asks whether this still holds. -->

- …

## Links

- Related issues and pull requests:
- Upstream evidence (RFC, release, file at a tag):
