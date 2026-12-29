# cavectl

The command line of cave-runtime. It speaks to the HTTP API of a server.

```
cavectl get pods -n shop
cavectl apply -f shop.yaml
cavectl --server https://cave.example.com --token "$TOKEN" etcd get /a --prefix
```

`cavectl --help` has every command. Each of them asks for a route that the
server has; `src/routes_tests.rs` runs them all and compares. A route may still
answer that something is not there yet (501), and `cavectl` shows that sentence.

- `--server` or `CAVE_SERVER`: the address, without it the server on this
  computer.
- `--token` or `CAVE_TOKEN`: the token. A server on this computer gets the one
  it keeps for that.
- `--format`: `table`, `json` or `yaml`.

A command that fails writes to standard error and ends with a code that is not
0; `src/exit_code.rs` has the list.

The licence is AGPL-3.0-or-later, as for the rest of the repository.
