# The way to Rattle

<!-- Written by scripts/rattle-map.py --write. Do not change it by hand. -->

**0.0 % of our lines are Rattle: 0 of 480,288.** Counted at commit `63ebda4768e2`, the last one that
changed a crate. A line is one with code in it, in a file that is compiled and that is no test. What counts as Rattle is
in [ADR-RUNTIME-RATTLE-002](adr/ADR-RUNTIME-RATTLE-002.md). The order below is a proposal until whoever reviews it has
answered. \* marks a crate that no program of ours uses.

| What | Lines | Share |
| --- | --: | --: |
| Over: the crates in the lane | 0 | 0.0 % |
| Goes over whole: crates that need no library of others | 540 | 0.1 % |
| Comes with a cut: files that need none | 22,553 | 4.7 % |
| Stays behind: files that name one | 408,109 | 85.0 % |
| Stays behind: files that need such a file | 49,086 | 10.2 % |

## 1. What is over, and what goes over whole

These crates need no cut: no library of others is in them, not even through another crate of ours. "As it is" means that
the pinned compiler (`3237c1496bb7`), asked once by hand at `63ebda4768e2`, takes them so.

| Crate | Lines | State |
| --- | --: | --- |
| `cave-desktop` | 108 | as it is |
| `cave-rights` | 432 | as it is |

## 2. The cuts, the best one first

A cut moves the files of a crate that need no library, word for word, into a crate without one. Each is chosen when
those before it are done. "Elsewhere" are lines of other crates that wait only for this cut. A file stays behind as a
whole if it names a library or needs such a file. The cuts after these are in the table of all crates.

| No. | Crate | Brings | Elsewhere | Over then | Stays | Libraries there |
| --: | --- | --: | --: | --: | --: | --- |
| 1 | `cave-rdbms` | 1,974 | 0 | 0.5 % | 2,206 | `bytes`, `tokio`, `serde_json`, `tracing` and 4 more |
| 2 | `cave-etcd` | 1,846 | 0 | 0.9 % | 11,395 | `serde`, `tokio`, `serde_json`, `chrono` and 12 more |
| 3 | `cave-knative` \* | 1,784 | 0 | 1.3 % | 135 | `serde` |
| 4 | `cave-streams` | 1,697 | 0 | 1.6 % | 13,246 | `serde`, `chrono`, `bytes`, `dashmap` and 11 more |
| 5 | `cave-keda` \* | 1,537 | 0 | 2.0 % | 395 | `serde`, `chrono`, `serde_json` |
| 6 | `cave-metrics` | 1,417 | 0 | 2.2 % | 5,191 | `serde`, `serde_json`, `chrono`, `axum` and 9 more |
| 7 | `cave-portal` | 1,190 | 0 | 2.5 % | 41,929 | `thiserror`, `serde`, `serde_json`, `tokio` and 10 more |
| 8 | `cave-logs` | 753 | 0 | 2.7 % | 4,394 | `chrono`, `serde_json`, `anyhow`, `thiserror` and 12 more |
| 9 | `cave-apiserver` | 714 | 0 | 2.8 % | 23,722 | `serde_json`, `serde`, `chrono`, `uuid` and 11 more |
| 10 | `cave-security` | 588 | 0 | 2.9 % | 3,882 | `serde`, `chrono`, `serde_json`, `yaml_serde` and 7 more |
| 11 | `cave-dashboard` | 553 | 0 | 3.0 % | 6,839 | `chrono`, `serde_json`, `uuid`, `serde` and 5 more |
| 12 | `cave-karpenter` \* | 538 | 0 | 3.2 % | 853 | `serde`, `thiserror`, `serde_json` |

## 3. The edge, last

457,195 lines (95.2 %) stay behind when all cuts are done.
What their files name, the library with most lines first: `serde`, `serde_json`, `chrono`, `uuid`, `thiserror`, `tokio`, `tracing`, `axum`, `base64` and 100 more.

## 4. What would bring many over at once

If Rattle had a library, or if we did without it, the files that need nothing else would be free. For these twelve
wait most lines.

| Library | Crates that name it | Lines that wait for it alone | Free with it and those above |
| --- | --: | --: | --: |
| `serde` | 111 | 15,835 | 8.1 % |
| `thiserror` | 80 | 10,446 | 18.0 % |
| `serde_json` | 108 | 2,886 | 21.0 % |
| `regex` | 29 | 1,097 | 21.9 % |
| `chrono` | 95 | 1,062 | 26.1 % |
| `rand` | 12 | 963 | 26.3 % |
| `uuid` | 85 | 962 | 36.6 % |
| `k8s-openapi` | 6 | 700 | 37.0 % |
| `prometheus-client` | 8 | 475 | 37.1 % |
| `parking_lot` | 11 | 418 | 37.4 % |
| `quick-xml` | 2 | 390 | 38.0 % |
| `hickory-proto` | 1 | 388 | 38.1 % |

## What this map does not see

- A file counts as one piece. One `derive` ties all of it, also the functions in it that need no library. A cut within
  the file brings more.
- It is an estimate from the text: a type that no path names, or an `impl` in another file, is not seen. And Rattle's
  `std` is not that of Rust. For each cut the two compilers have the last word.

## All crates

"Free" are the lines in files that need no library. The state is the number of the cut, if there is one. In brackets:
how many more libraries come through that crate of ours. "Apart": libraries that only tests, a build script or a feature
that is off by default need. Not counted are 2,882 lines in files that nothing compiles.

| Crate | Lines | Free | State | Libraries of others | Through | Apart |
| --- | --: | --: | --- | --- | --- | --: |
| `cave-acme` | 555 | 11 | 67 | base64, chrono, serde, serde_json, sha2, thiserror, uuid |  | 1 |
| `cave-admission` | 1,178 | 0 | – | axum, base64, chrono, serde, serde_json, tokio, uuid |  | 1 |
| `cave-ai-obs` | 777 | 0 | – | axum, chrono, serde, serde_json, thiserror, uuid |  | 1 |
| `cave-alerts` | 1,749 | 0 | – | axum, chrono, hex, parking_lot, regex, serde, serde_json, sha2, thiserror, tokio, uuid, yaml_serde |  | 2 |
| `cave-apiserver` | 24,436 | 714 | 9 | axum, cel-interpreter, chrono, futures, jsonwebtoken, parking_lot, percent-encoding, ring, serde, serde_json, sha2, thiserror, tokio, uuid, yaml_serde | cave-etcd (15), cave-kernel (6) | 6 |
| `cave-artifacts` | 9,230 | 187 | 28 | anyhow, axum, base64, bytes, chrono, ed25519-dalek, futures, hex, p256, regex, reqwest, serde, serde_json, sha2, tempfile, thiserror, tokio, tokio-util, tracing, uuid | cave-auth (36), cave-certs (4), cave-core (5), cave-db (9), cave-scan (3) | 2 |
| `cave-auth` | 25,533 | 392 | 19 | aes, aes-gcm, argon2, async-trait, axum, base64, bitflags, byteorder, cbc, chrono, ciborium, cipher, dashmap, ed25519-dalek, flate2, handlebars, hex, hmac, jsonwebtoken, lettre, ml-dsa, nix, p256, p384, p521, parking_lot, quick-xml, rand, reqwest, ring, rsa, rusqlite, serde, serde_json, serde_urlencoded, sha1, sha2, subtle, thiserror, tokio, tower, tracing, unicode-normalization, urlencoding, uuid, x509-parser, zeroize | cave-core (3) | 7 |
| `cave-autopilot` | 2,569 | 260 | 24 | anyhow, axum, chrono, clap, reqwest, serde, serde_json, thiserror, tokio, toml, tracing, tracing-subscriber |  | 1 |
| `cave-backup` | 1,234 | 181 | 29 | axum, chrono, serde, serde_json, tokio, tower, tracing, uuid | cave-core (7) | 1 |
| `cave-bench` | 3,388 | 273 | 22 | async-trait, axum, chrono, dashmap, regex, serde, serde_json, sha2, thiserror, tokio, tracing, uuid, yaml_serde | cave-auth (38), cave-core (5), cave-db (8) | 1 |
| `cave-cache` \* | 11,347 | 482 | 13 | bytes, chrono, rand, ring, rustls-pki-types, serde, serde_json, thiserror, tokio, tracing, uuid | cave-kernel (4) | 3 |
| `cave-cdc` \* | 1,415 | 29 | 55 | chrono, serde, serde_json, thiserror |  | 1 |
| `cave-certs` | 1,543 | 438 | 16 | axum, chrono, ed25519-dalek, ml-dsa, rand, rcgen, serde, serde_json, sha2, thiserror, time, uuid | cave-acme (1) | 1 |
| `cave-changelog` | 89 | 0 | – | axum, chrono, serde, serde_json, uuid |  | 1 |
| `cave-chaos` | 1,114 | 0 | – | axum, chrono, serde, serde_json, uuid |  | 3 |
| `cave-chat` | 875 | 0 | – | axum, chrono, serde, serde_json, tokio, uuid |  | 3 |
| `cave-cilium` \* | 1,842 | 41 | 52 | axum, chrono, ipnet, serde, serde_json, thiserror, tokio, tracing |  | 0 |
| `cave-cloud-controller-manager` | 6,631 | 13 | 66 | async-trait, serde, serde_json, thiserror, tokio | cave-kernel (7) | 1 |
| `cave-cluster` | 1,855 | 0 | – | axum, base64, chrono, dashmap, serde, serde_json, thiserror, tokio, tracing, uuid, yaml_serde | cave-core (5) | 2 |
| `cave-compliance` | 1,590 | 0 | – | axum, chrono, serde, serde_json, tokio, tracing, uuid |  | 2 |
| `cave-container-scan` | 2,030 | 6 | 72 | async-trait, axum, chrono, regex, serde, serde_json, thiserror, tokio, uuid |  | 1 |
| `cave-controller-manager` | 15,708 | 417 | 17 | async-trait, chrono, futures, http, jiff, k8s-openapi, kube, rand, serde, serde_json, thiserror, tokio, tokio-util, tracing | cave-kernel (3), cave-scheduler (4) | 7 |
| `cave-core` | 1,592 | 42 | 50 | chrono, config, crc32fast, hex, nix, rand, serde, serde_json, thiserror, uuid, yaml_serde |  | 6 |
| `cave-cost` | 1,147 | 0 | – | axum, chrono, serde, serde_json, tokio, uuid |  | 1 |
| `cave-cost-alloc` | 1,009 | 0 | – | axum, chrono, serde, serde_json, uuid |  | 1 |
| `cave-cri` | 13,131 | 114 | 36 | async-trait, axum, chrono, dashmap, flate2, futures-util, nix, reqwest, rustix, serde, serde_json, sha2, tar, thiserror, tokio, tracing, uuid, xattr, zstd | cave-kernel (5) | 3 |
| `cave-crm` | 3,776 | 46 | 49 | axum, chrono, serde, serde_json, sha2, tokio, uuid |  | 1 |
| `cave-crossplane` \* | 4,808 | 26 | 56 | axum, chrono, dashmap, hex, prometheus-client, regex, serde, serde_json, sha2, thiserror, tokio, uuid |  | 1 |
| `cave-dashboard` | 7,392 | 553 | 11 | axum, chrono, regex, reqwest, serde, serde_json, thiserror, uuid, yaml_serde | cave-auth (42), cave-core (5) | 6 |
| `cave-dast` | 2,848 | 439 | 15 | axum, chrono, regex, serde, serde_json, thiserror, uuid |  | 1 |
| `cave-datafusion` \* | 2,453 | 34 | 53 | async-trait, serde, thiserror, tokio |  | 1 |
| `cave-db` | 506 | 8 | 70 | async-trait, deadpool-postgres, rusqlite, serde, serde_json, thiserror, tokio, tokio-postgres, tracing | cave-core (8) | 1 |
| `cave-deploy` | 3,650 | 0 | – | axum, chrono, reqwest, serde, serde_json, thiserror, tracing, uuid, yaml_serde | cave-core (5), cave-db (10) | 2 |
| `cave-desktop` | 108 | 108 | as it is |  |  | 0 |
| `cave-devlake` | 897 | 0 | – | axum, chrono, serde, serde_json, uuid |  | 3 |
| `cave-dns` | 7,887 | 147 | 32 | arc-swap, async-trait, axum, base64, bytes, chrono, dashmap, etcd-client, futures, hickory-proto, ipnet, k8s-openapi, kube, notify, prometheus-client, regex, reqwest, rustls, serde, serde_json, thiserror, tokio, tokio-rustls, tracing, uuid | cave-core (6) | 4 |
| `cave-docdb` | 4,162 | 0 | – | async-trait, axum, bytes, chrono, hex, regex, serde, serde_json, sha2, thiserror, tokio, tracing, uuid | cave-kernel (4) | 2 |
| `cave-docs` | 93 | 0 | – | axum, chrono, serde, serde_json, uuid |  | 1 |
| `cave-docs-site` | 659 | 0 | – | axum, chrono, serde, serde_json, thiserror, uuid |  | 1 |
| `cave-ebpf-common` \* | 27 | 0 | – | serde |  | 2 |
| `cave-erp` | 4,095 | 8 | 71 | axum, chrono, serde, serde_json, tokio, uuid |  | 1 |
| `cave-etcd` | 13,241 | 1,846 | 2 | async-trait, axum, base64, bcrypt, chrono, crc32fast, dashmap, getrandom, prost, ring, serde, serde_json, thiserror, tokio, tokio-stream, tonic, tonic-prost, uuid | cave-kernel (6) | 5 |
| `cave-falco` | 1,107 | 269 | 23 | axum, chrono, regex, serde, serde_json, thiserror, tokio, tracing, yaml_serde |  | 1 |
| `cave-flags` | 2,433 | 174 | 30 | axum, chrono, deadpool-postgres, serde, serde_json, sha2, thiserror, tokio, tokio-postgres, tracing, uuid | cave-core (6), cave-db (8) | 1 |
| `cave-forensics` | 2,230 | 259 | 25 | async-trait, axum, bytes, chrono, dashmap, regex, serde, serde_json, sha2, thiserror, tokio, tracing, uuid | cave-auth (39), cave-core (6), cave-db (9) | 1 |
| `cave-gateway` | 8,815 | 18 | 62 | async-trait, axum, base64, bytes, chrono, dashmap, futures, hmac, http, ipnet, jsonwebtoken, lru, prometheus-client, rand, regex, reqwest, rustls, serde, serde_json, sha1, sha2, thiserror, tokio, tokio-tungstenite, tracing, url, uuid | cave-core (5), cave-kernel (3) | 4 |
| `cave-gitleaks` \* | 1,377 | 21 | 58 | flate2, git2, regex, serde, serde_json, thiserror, toml |  | 2 |
| `cave-gitops-config` | 955 | 0 | – | axum, chrono, serde, serde_json, thiserror, tokio, tracing, uuid |  | 1 |
| `cave-ha` \* | 3,746 | 48 | 48 | async-trait, axum, chrono, prometheus-client, rand, serde, serde_json, thiserror, tokio, tracing, uuid | cave-kernel (4) | 2 |
| `cave-hermes` \* | 2,424 | 0 | – | async-trait, chrono, hex, parking_lot, regex, reqwest, rusqlite, serde, serde_json, sha2, thiserror, tokio, uuid |  | 2 |
| `cave-iceberg` \* | 2,110 | 42 | 51 | async-trait, serde, serde_json, thiserror, tokio, uuid |  | 1 |
| `cave-identity` \* | 2,524 | 21 | 59 | async-trait, axum, base64, chrono, dashmap, ed25519-dalek, hex, jsonwebtoken, rand, rcgen, regex, ring, serde, serde_json, sha2, thiserror, tokio, tracing, uuid, x509-parser | cave-auth (32), cave-certs (2), cave-core (4), cave-db (7) | 1 |
| `cave-incidents` | 1,228 | 0 | – | axum, chrono, serde, serde_json, thiserror, tracing, uuid | cave-db (11) | 3 |
| `cave-infra` | 3,700 | 0 | – | async-trait, axum, chrono, dashmap, petgraph, serde, serde_json, thiserror, tokio, tracing, uuid, yaml_serde |  | 1 |
| `cave-kamaji` | 1,768 | 62 | 44 | axum, chrono, dashmap, serde, serde_json, thiserror, tracing, uuid |  | 1 |
| `cave-karpenter` \* | 1,391 | 538 | 12 | serde, serde_json, thiserror |  | 1 |
| `cave-keda` \* | 1,932 | 1,537 | 5 | chrono, serde, serde_json |  | 1 |
| `cave-kernel` | 2,319 | 65 | 43 | async-trait, bytes, chrono, parking_lot, rand, serde, serde_json, thiserror, tokio, tokio-util, toml, tracing |  | 3 |
| `cave-knative` \* | 1,919 | 1,784 | 3 | chrono, serde, serde_json, uuid |  | 1 |
| `cave-kube-proxy` | 3,417 | 137 | 34 | futures, ipnet, k8s-openapi, kube, rustix, serde, serde_json, thiserror, tokio, tracing |  | 5 |
| `cave-kubelet` | 15,384 | 466 | 14 | async-trait, axum, base64, bytes, chrono, dashmap, futures, http, http-body-util, hyper, hyper-util, k8s-openapi, kube, nix, rcgen, rustix, rustls, serde, serde_json, sha2, thiserror, tokio, tokio-rustls, tokio-util, tracing, tracing-subscriber, uuid, x509-parser | cave-core (5), cave-cri (9), cave-kernel (3) | 8 |
| `cave-kubevirt` \* | 1,705 | 24 | 57 | serde, serde_json |  | 1 |
| `cave-lakehouse` \* | 1,533 | 17 | 63 | serde, serde_json, thiserror, uuid |  | 1 |
| `cave-ledger` \* | 437 | 0 | – | axum, chrono, hex, serde, serde_json, sha2, tokio |  | 1 |
| `cave-lint` | 214 | 0 | – | axum, serde, serde_json |  | 1 |
| `cave-llm-gateway` | 3,438 | 85 | 40 | async-trait, axum, chrono, dashmap, futures, parking_lot, reqwest, serde, serde_json, thiserror, tokio, tracing, uuid | cave-kernel (4) | 1 |
| `cave-llm-tracker` | 1,247 | 0 | – | chrono, clap, reqwest, serde, serde_json, thiserror, tokio, toml, tracing |  | 2 |
| `cave-local-llm` | 3,384 | 360 | 20 | anyhow, base64, chrono, clap, futures, prometheus-client, reqwest, serde, serde_json, thiserror, tokio, tokio-util, toml, tracing, tracing-subscriber, uuid, yaml_serde | cave-kernel (4) | 3 |
| `cave-logs` | 5,147 | 753 | 8 | anyhow, axum, bloomfilter, bytes, chrono, flate2, futures-util, lz4_flex, parking_lot, prost, regex, serde, serde_json, snap, thiserror, tokio, tracing, uuid, zstd |  | 1 |
| `cave-mesh` | 6,502 | 299 | 21 | axum, chrono, jsonwebtoken, prometheus-client, rcgen, regex, serde, serde_json, thiserror, tracing, uuid | cave-core (6), cave-db (11), cave-kernel (7) | 1 |
| `cave-metrics` | 6,608 | 1,417 | 6 | axum, chrono, parking_lot, prost, regex, reqwest, serde, serde_json, snap, thiserror, tokio, tracing, uuid | cave-core (6) | 2 |
| `cave-net` | 20,131 | 237 | 26 | axum, chrono, dashmap, ipnet, rustix, serde, serde_json, thiserror, tokio, tracing, uuid | cave-kernel (6) | 3 |
| `cave-oncall` | 1,623 | 0 | – | axum, chrono, serde, serde_json, thiserror, tokio, uuid |  | 1 |
| `cave-pam` | 1,413 | 87 | 39 | axum, chrono, serde, serde_json, uuid | cave-core (7) | 2 |
| `cave-permission` \* | 414 | 101 | 37 | async-trait, axum, ipnet, regex, serde, serde_json, tokio |  | 2 |
| `cave-pii` | 103 | 0 | – | axum, serde, serde_json, uuid |  | 1 |
| `cave-pipelines` | 3,353 | 61 | 45 | axum, chrono, regex, reqwest, serde, serde_json, thiserror, tokio, tracing, uuid | cave-core (6), cave-db (10) | 1 |
| `cave-pki` \* | 486 | 11 | 68 | chrono, hex, serde, sha2, thiserror, uuid |  | 1 |
| `cave-policy` | 9,763 | 0 | – | axum, base64, chrono, hex, regex, ring, serde, serde_json, thiserror, tokio-postgres, tracing, uuid, yaml_serde | cave-db (8) | 1 |
| `cave-portal` | 43,119 | 1,190 | 7 | async-stream, async-trait, axum, base64, chrono, futures, reqwest, serde, serde_json, thiserror, tokio, tracing, uuid, yaml_serde | cave-auth (38), cave-core (5), cave-db (8), cave-kernel (5), cave-upstream (9), cave-upstream-watchd (10) | 4 |
| `cave-portal-api` \* | 1,988 | 15 | 64 | anyhow, axum, chrono, prometheus-client, serde, serde_json, thiserror, tokio, tracing | cave-kernel (6), cave-portal (54), cave-upstream (12) | 3 |
| `cave-portal-web` \* | 806 | 15 | 65 | thiserror |  | 1 |
| `cave-profiler` | 80 | 0 | – | axum, chrono, serde, serde_json, uuid |  | 1 |
| `cave-rdbms` | 4,180 | 1,974 | 1 | axum, bytes, chrono, regex, serde, serde_json, tokio, tracing | cave-core (8), cave-kernel (6) | 1 |
| `cave-rdbms-operator` | 3,054 | 411 | 18 | axum, chrono, serde, serde_json, thiserror, tokio-postgres, tracing, uuid |  | 1 |
| `cave-registry` \* | 2 | 2 | 75 |  | cave-artifacts (62) | 2 |
| `cave-rights` | 432 | 432 | as it is |  |  | 0 |
| `cave-rollouts` | 1,471 | 49 | 47 | axum, chrono, serde, serde_json, tracing, uuid | cave-core (7), cave-db (12) | 2 |
| `cave-runbook` | 1,622 | 0 | – | axum, chrono, serde, serde_json, tokio, tracing, uuid | cave-auth (43), cave-core (7) | 2 |
| `cave-runtime` | 12,653 | 0 | – | anyhow, async-trait, axum, axum-server, base64, chrono, clap, crc32fast, dashmap, form_urlencoded, futures, http, hyper-util, ipnet, jsonwebtoken, k8s-openapi, kube, nix, prometheus-client, pulldown-cmark, rcgen, reqwest, ring, rustls, serde, serde_json, socket2, thiserror, time, tokio, tokio-util, tower, tower-http, tracing, tracing-subscriber, uuid, x509-parser, yaml_serde | cave-alerts (4), cave-apiserver (13), cave-artifacts (38), cave-auth (31), cave-backup (3), cave-certs (4), cave-cloud-controller-manager (4), cave-cluster (3), cave-container-scan (1), cave-controller-manager (5), cave-core (3), cave-cri (11), cave-crm (1), cave-dashboard (32), cave-dast (1), cave-deploy (6), cave-dns (10), cave-docdb (7), cave-etcd (10), cave-flags (7), cave-forensics (35), cave-gateway (13), cave-incidents (6), cave-infra (1), cave-kernel (4), cave-kube-proxy (1), cave-kubelet (16), cave-llm-gateway (4), cave-logs (10), cave-mesh (10), cave-metrics (7), cave-net (5), cave-pam (3), cave-pipelines (7), cave-policy (7), cave-portal (38), cave-rdbms (7), cave-rdbms-operator (1), cave-rollouts (6), cave-runbook (31), cave-sbom (1), cave-scan (3), cave-scheduler (1), cave-secrets (5), cave-security (1), cave-sign (4), cave-store (9), cave-streams (9), cave-upstream (5), cave-vault (33), cave-vulns (7) | 9 |
| `cave-runtime-tracker` | 1,911 | 139 | 33 | async-trait, axum, chrono, clap, reqwest, serde, serde_json, thiserror, tokio, tracing, yaml_serde |  | 2 |
| `cave-sandbox` \* | 1,991 | 20 | 60 | async-trait, axum, bytes, chrono, dashmap, parking_lot, regex, serde, serde_json, sha2, thiserror, tokio, tracing, uuid | cave-auth (38), cave-core (6), cave-db (9) | 2 |
| `cave-sbom` | 3,781 | 0 | – | async-trait, axum, base64, chrono, quick-xml, serde, serde_json, thiserror, tokio, uuid |  | 2 |
| `cave-scaffold` | 124 | 0 | – | axum, chrono, serde, serde_json, uuid |  | 1 |
| `cave-scan` | 3,828 | 149 | 31 | axum, chrono, hcl-rs, regex, serde, serde_json, thiserror, toml, uuid, yaml_serde |  | 1 |
| `cave-scan-db` \* | 1,041 | 0 | – | regex, rusqlite, serde, serde_json, thiserror |  | 2 |
| `cave-scheduler` | 9,501 | 89 | 38 | axum, chrono, dashmap, futures, http, k8s-openapi, kube, rand, serde, serde_json, thiserror, tokio, tokio-util, tower, tracing, uuid |  | 4 |
| `cave-search` \* | 829 | 204 | 27 |  | cave-kernel (12) | 1 |
| `cave-secrets` | 1,031 | 52 | 46 | axum, base64, flate2, hex, regex, serde, serde_json, sha2, toml |  | 1 |
| `cave-security` | 4,470 | 588 | 10 | anyhow, axum, chrono, regex, reqwest, serde, serde_json, tokio, tower, tracing, uuid, yaml_serde |  | 1 |
| `cave-sign` | 2,386 | 0 | – | axum, base64, chrono, ed25519-dalek, hex, p256, reqwest, ring, serde, serde_json, sha2, thiserror, tokio, tower, uuid |  | 1 |
| `cave-slo` | 514 | 0 | – | axum, chrono, serde, serde_json, uuid |  | 3 |
| `cave-status` | 97 | 0 | – | axum, chrono, serde, serde_json, uuid |  | 1 |
| `cave-store` | 6,409 | 19 | 61 | async-stream, axum, base64, bytes, chrono, futures, hex, hmac, http-body-util, ring, serde, serde_json, tempfile, thiserror, tokio, tokio-stream, tracing, uuid | cave-core (5) | 2 |
| `cave-streams` | 14,943 | 1,697 | 4 | axum, bytes, chrono, dashmap, flate2, lz4_flex, regex, serde, serde_json, snap, thiserror, tokio, tracing, uuid, zstd | cave-core (6) | 1 |
| `cave-techdocs` \* | 292 | 9 | 69 | async-trait, axum, serde, serde_json, thiserror, tokio, tracing, uuid | cave-core (7) | 3 |
| `cave-trace` | 6,042 | 3 | 74 | axum, base64, chrono, serde, serde_json, thiserror, tokio, tracing, uuid |  | 2 |
| `cave-tracing` \* | 1,306 | 31 | 54 | async-trait, chrono, parking_lot, reqwest, serde, serde_json, thiserror, tokio |  | 1 |
| `cave-tracker` | 3,408 | 0 | – | axum, chrono, serde, serde_json, tokio, tracing, uuid |  | 2 |
| `cave-upstream` | 2,775 | 134 | 35 | anyhow, async-trait, axum, chrono, clap, dirs, futures, rand, reqwest, serde, serde_json, thiserror, tokio, tokio-util, toml, tracing, tracing-subscriber, uuid | cave-kernel (2) | 3 |
| `cave-upstream-watchd` | 3,613 | 82 | 41 | anyhow, async-trait, chrono, clap, dirs, reqwest, semver, serde, serde_json, thiserror, tokio, tracing, tracing-subscriber | cave-kernel (5) | 3 |
| `cave-uptime` | 1,335 | 0 | – | axum, chrono, reqwest, serde, serde_json, thiserror, tokio, uuid |  | 2 |
| `cave-vault` | 12,069 | 76 | 42 | async-trait, axum, base64, chrono, hex, jsonwebtoken, ml-kem, parking_lot, rand, rcgen, regex, ring, serde, serde_json, sha2, thiserror, time, tokio, tracing, uuid | cave-auth (34) | 4 |
| `cave-vulns` | 3,627 | 0 | – | async-trait, axum, chrono, serde, serde_json, sha2, thiserror, tokio, tracing, uuid | cave-db (9) | 2 |
| `cave-workflows` | 1,294 | 0 | – | axum, chrono, serde, serde_json, thiserror, uuid |  | 1 |
| `cavectl` | 3,815 | 5 | 73 | anyhow, base64, chrono, clap, colored, nix, reqwest, serde, serde_json, tokio, uuid, yaml_serde | cave-bench (44), cave-core (6), cave-falco (4) | 5 |
