# Changelog — cave-dns

All notable changes to this crate are recorded here.
Format follows [Keep a Changelog](https://keepachangelog.com/) loosely;
versions track the workspace cadence rather than per-crate semver until
the runtime hits `v1.0`.

## [Unreleased]

- `cluster`: the addresses of an IPv6 network of 64 bits have a part of the
  connections and the questions together. After an error with a datagram the next
  one is answered at once.
- `cave_dns::cluster`: a DNS server for the names of services (Kubernetes
  DNS-Based Service Discovery 1.1.0). `run(client, config, stop)` watches
  namespaces, services and EndpointSlices, answers over UDP and TCP, and asks
  the name servers of the node about other names. See
  `docs/services-and-names.md`.
- `cluster`: limits for answers that wait, lower limits for connections and
  questions, name servers without EDNS, and `run` ends with an error when a part
  of it ends.
- `cluster`: a client has a smaller part of the connections and the questions.
- etcd client: `etcd-client` 0.13.0 -> 0.20.0, and with it the gRPC library
  `tonic` 0.11.0 -> 0.14.9. The old one was built on `h2` 0.3, which
  RUSTSEC-2026-0258 applies to and which has no patched release. 0.21 brings
  nothing the plugin uses, and its build needs the protobuf well-known types
  (`libprotobuf-dev`) besides `protoc`. TLS stays off (an `https` endpoint is
  refused, as before) and the plugin source is unchanged; so are the request,
  the records, and that an endpoint nobody listens on is reported at once.
  Behaviour that changed with the library (the first two are pinned in
  `tests/pin_etcd.rs`, the others were measured on the loopback interface):
  - an endpoint that accepts the connection and closes it is reported after
    one attempt; before, the client connected again and again, up to some
    thousand times, until it gave up;
  - an answer that ends without a gRPC status is an error; before, the pairs
    that had arrived were taken for the whole answer;
  - with two or three endpoints of which one refuses connections, 45 to 65 of
    100 synchronisations go through; before, 0 to 15 did. The client still asks
    one endpoint only and does not turn to another when that fails;
  - the log line of a failed synchronisation gives the status in words and, for
    a failed connection, the cause, and no longer the headers of the answer,
    e.g. `code: 'The caller does not have permission to execute the specified
    operation', message: "etcdserver: permission denied"` instead of `status:
    PermissionDenied, message: "etcdserver: permission denied", details: [],
    metadata: MetadataMap { headers: { ... } }`.

- Kubernetes client: `kube` 0.97.0 -> 4.2.1 and `k8s-openapi` 0.23.0 -> 0.28.0
  (feature `latest`: Kubernetes 1.36 instead of 1.31, which 0.28 no longer
  offers). `kube` 4.2.1 is patched for RUSTSEC-2026-0600; 5.2.0 and later are
  too, but declare `rust-version` 1.95. TLS stays on rustls with `ring`,
  `openssl-tls` stays off, and the plugin source is unchanged. Behaviour that
  changed with the library (the first two are pinned in
  `tests/pin_kubernetes.rs`, the third is read from the client's source):
  - the log line of a synchronisation that the API server refused ends in the
    debug form of `Status` instead of `ErrorResponse`, e.g. `... NotFound
    (Status { status: Some(Failure), code: 404, message: "...", metadata:
    Some(ListMeta { ... }), reason: "NotFound", details: None })`;
  - a request that is answered with 429, 503 or 504 is sent again (up to 15
    retries, exponential pause from 5 ms, `Retry-After` honoured); before, the
    first such answer ended the synchronisation;
  - the client no longer has a read timeout (it was 295 s): `ready` waits for
    as long as an API server that accepted the connection takes to answer.

- DNS library: `hickory-proto` 0.24.4 -> 0.26.4; the unused `hickory-resolver`
  dependency is gone. Public items keep their names; `Message`, `Record` and
  the rdata types they expose are the 0.26 types (public fields instead of
  accessor methods). Behaviour that changed with the library:
  - a record with RDLENGTH 0 outside an UPDATE message, and an OPT record
    outside the additional section, are refused when a message is parsed;
  - names in SRV (and other non-RFC 1035) record data keep their case when a
    message is written; before they were written in lower case;
  - a name of more than 255 octets and a TXT string of more than 255 octets
    are refused when the record is created (zone file, API, `txt_record`);
  - record types 37, 39 and 53 are shown and parsed as CERT, DNAME, SMIMEA;
  - a lower-case record type string is an error in debug builds too (the old
    library stopped on an assertion there).

- Tracked under `parity.manifest.toml` — see `docs/PARITY_INDEX.md` for the
  current fill / honest ratios.

## [0.1.0] — 2026-05-22

Initial OSS launch (see ADR-148 — OSS launch history strategy).
The pre-launch history was squashed; see the workspace `CHANGELOG`
or `docs/oss-launch-final-audit-2026-05-19.md` for the launch audit.
