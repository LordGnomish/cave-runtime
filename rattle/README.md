# What is proved

What decides in a server can be written so that a machine checks what it
promises, for every case and not only for those that somebody has tried. That is
done here, in [Rattle](https://github.com/anthropics/rattle), a language that
looks like Rust. [ADR-RUNTIME-RATTLE-001](../docs/adr/ADR-RUNTIME-RATTLE-001.md)
says why, and how far it goes.

Each folder is one small crate of the server:

| | |
| --- | --- |
| `specs/` | the rule, as propositions that a person can read and as a function |
| `proofs/` | sentences about the rule, and why they are true |
| `src/*.rt` | the program, with what each function promises |

## What is said about `cave-rights`

| Sentence | Where it is proved |
| --- | --- |
| A rule gives a request exactly if it has the verb, the group and the resource, or a star, and the name or no names. | `Rules.antt`, `rule_allows-iff` |
| If nothing is missing when somebody hands on a rule, they have all that it gives: every request and every path. | `nothing_missing`, `every_request`, `every_path` |
| Whoever has a stored rule of at most 10,000 pieces is not refused when they hand it on. | `nothing_refused`, `of_too_many` |
| More rules never give less. | `more_rules`, `more_to_hand_on` |
| Of a table of routes the first line that fits decides, then the longest group. `/api/v1x` is not below `/api/v1`. | `Routes.antt`, `decided-iff`, `beside` |
| Whoever may write may read. | `Access.antt`, `includes-gives` |
| A role in a tenant gives nothing for the whole platform. | `only_in_a_tenant` |
| Whoever may do something only by a role in a tenant is bound to that tenant, and to no other one. | `everywhere_or_bound`, `writes_in_their_own`, `no_other` |

The resource of a request has no slash; a subresource stands beside it. The
sentence about handing on needs that.

## What is checked, and what is not yet

- **The sentences about the rules:** 284 declarations, without a hole or an
  axiom. They have been checked by hand. CI does not do it yet.
- **That the program keeps the rules** is not checked by a machine yet. The
  contracts are written, in `src/*.rt`. The compiler that proves them has no
  release, and where the project takes it from is open
  (ADR-RUNTIME-RATTLE-001, "Open questions").
- What is said about Kubernetes rests on `rules.rs` and the files of v1.36.0
  that it names.
