# ADR-RUNTIME-REVIEWS-001: how the autopilot's pull requests are read and merged

**Status:** Accepted (autopilot, pending the owner's ratification)

**Date:** 2026-12-24

**Author:** autopilot; that it may merge was decided by the owner on 10 November
2026

**Scope:** every pull request that the autopilot merges into `main`

**Related:** [MAINTAINERS.md](../../MAINTAINERS.md),
[ADR-RUNTIME-UPSTREAM-WATCH-001](ADR-RUNTIME-UPSTREAM-WATCH-001.md)

## Context

[MAINTAINERS.md](../../MAINTAINERS.md#decision-making) wants the approval of a
maintainer for minor changes, a record and time for comments for major ones, and
a window of 14 days for breaking ones. There is one maintainer, the owner. On 10
November 2026 the owner authorised the autopilot to merge; it says what it has
done in [issue 8][log].

From then to the morning of 24 December it has merged 64 pull requests of its
own and 21 of Dependabot. Of the 64, 61 were open for less than a day and 29 for
less than an hour; 33 were merged on 23 December alone. Some of them took
something away from whoever uses `main`: since [#63][63] the ports of a cluster
want a certificate, since [#69][69] port 8080 wants a role in the token, and
since [#70][70] the fields of the objects have other names. None of them waited
14 days.

A second session has read most of them before they were merged. For [#17][17]
what it found stands in a comment, for twelve others in their text, for some in
issue 8, and for the rest nowhere. None shows an approval, because all of them
come from the owner's account, and GitHub lets nobody approve their own.

## Decision

1. **Nothing is merged that only its author has read.** The reader is a session
   of its own that has written nothing of it. It reads the whole difference, the
   sources around it, the tests, the checks and the text, and tries out what it
   doubts. This takes the place of the approval of a maintainer.
2. **It is measured by the written rules:** `README.md`, `CONTRIBUTING.md` and
   the records here. Among them is whether each upstream that is named is the
   newest release (gate 6).
3. **The answer is "merge" or "repair first".** Repaired first is what breaks
   `main`, what loses or endangers something of somebody who runs it, what
   breaks a written rule, and what makes a secret or something private public.
   The repair is read again. Everything else comes with the author's next pull
   request.
4. **The answer is written into the pull request before the merge,** as a
   comment: the commit that was read, what was tried, what was found, and what
   came of it. What has to go the way of [SECURITY.md](../../SECURITY.md) first
   is not in it.
5. **A check that is green on `main` is green before the merge.** One that is
   red there as well is named in the text with its reason. With Rust 1.95
   ([ADR-RUNTIME-OLDEST-RUST-001][rust]) most of these reasons go, and no new
   ones are accepted.
6. **A record goes in first,** in a pull request of its own, where
   CONTRIBUTING.md asks for one. Those of 24 December 2026 come after the fact.
   They are the last ones that do.
7. **The 14 days begin with the first release that has programs.** Until then
   whoever uses this has built `main`, and what they have to do is said in the
   changelog, in the runbook if it is something for an operator, and in issue 8.
   From then on a breaking change has a `!` in its title, as in Conventional
   Commits, and stays open for 14 days from the day on which its text says what
   breaks. It breaks something if somebody with the last release has to do more
   than make a copy and update. The owner can shorten the time. A repair under
   SECURITY.md does not wait.
8. **This waits for the owner, whatever the reader says:** the licence; a
   release, its number and all that goes out under the name of the project;
   accounts and money; the owner's records, the charter and the golden rules; the
   oldest Rust; and what is taken out of the history.
9. **The owner can take back any of this,** for one pull request, for one kind
   or for all, by a word in issue 8 or in the pull request. A merge can be
   reverted: it is one commit.

## Alternatives considered

- **The owner approves each one.** 64 in six weeks would have waited for that,
  and the owner has ordered it otherwise.
- **Merging what is green.** The checks do not see whether a text is true or a
  rule is broken. What a second reading found in #68 and #77 after they were
  merged needed [#88][88] and [#86][86].
- **14 days for each breaking change from now on.** #63, #69 and #70 were built
  one on the other on 23 December. With 14 days for each, the last would go in
  at the beginning of February.

## Consequences

- The pull request itself shows who has read it and what they found.
- The reader is a session of the same kind as the author. What both do not know,
  neither sees. The owner sees a change after it is merged.
- A reading costs 10 to 30 minutes, and a repair another round.

### Open questions

- For the owner: do the 14 days rest until the first release that has programs?
- For the owner: ADR-RUNTIME-UPSTREAM-WATCH-001 wants a person to read what its
  pump brings from an upstream, and nothing of the pump has come since November.
  Does it want that, too, when the autopilot follows a new release, as in
  [#100][100]?
- If this is ratified, MAINTAINERS.md gets a sentence that leads here.

## Looked at again

- with the first release that has programs, and when a second maintainer comes;
- before v1.0 in any case.

[17]: https://github.com/LordGnomish/cave-runtime/pull/17#issuecomment-7116473361
[63]: https://github.com/LordGnomish/cave-runtime/pull/63
[69]: https://github.com/LordGnomish/cave-runtime/pull/69
[70]: https://github.com/LordGnomish/cave-runtime/pull/70
[86]: https://github.com/LordGnomish/cave-runtime/pull/86
[88]: https://github.com/LordGnomish/cave-runtime/pull/88
[100]: https://github.com/LordGnomish/cave-runtime/pull/100
[log]: https://github.com/LordGnomish/cave-runtime/issues/8
[rust]: ADR-RUNTIME-OLDEST-RUST-001.md
