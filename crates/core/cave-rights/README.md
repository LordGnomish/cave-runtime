# cave-rights

Who may do what, as functions without state. They get the facts and give the
answer: no files, no sockets, no clock, no locks, and no library but the
standard one.

| Module | What it decides | Who asks |
|---|---|---|
| `rules` | what the rules of a role allow, and what of them somebody else does not have | cave-apiserver |
| `access` | which role may use what, and which tenant somebody is bound to | cave-auth |
| `routes` | which line of a table of routes is about a request | cave-runtime |

Those who ask read tokens and objects, hold the tables, and answer the request.

## License

AGPL-3.0-or-later.
