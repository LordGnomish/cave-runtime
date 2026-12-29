# Changelog — cave-store

All notable changes to this crate are recorded here.
Format follows [Keep a Changelog](https://keepachangelog.com/) loosely;
versions track the workspace cadence rather than per-crate semver until
the runtime hits `v1.0`.

## [Unreleased]

- Three protocol files of etcd that nothing was built from are gone. Those of
  `cave-etcd` are the ones in use.
- An upload in parts belongs to the bucket and the key that it was begun for.
  At any other its id is `NoSuchUpload`.
- An ACL is refused with `AccessControlListNotSupported`, as S3 does for a bucket
  whose owner has everything, unless it is `private` or
  `bucket-owner-full-control`. The policy of the bucket says who else may.
- An object in one request, and a part of one, has up to 64 MiB, and every other
  body up to 2 MiB. For more the answer is 400 with `EntityTooLarge`. Longer
  objects come in parts, as the clients of S3 send them by themselves.
- `/s3/presign` answers with a URL at the host that was asked, below `/s3`, and
  with `https` if a proxy in front sets `X-Forwarded-Proto` to it.
- The files of a store in memory go with it.
  `StoreState::in_memory_with_files_in` takes the folder for them.
- The S3 side asks who may do what before every handler. A request is signed
  with AWS signature version 4, in the header or in the URL, has a URL that
  `/s3/presign` gave out, or was let in by the server in front. Everybody else
  gets objects and lists only where the policy of the bucket allows it to `*`,
  and 403 otherwise.
- An S3 client uses the endpoint `…/s3` with path-style addresses, the access
  key id `cave-access-key` and the value of `CAVE_STORE_SECRET` as its secret
  access key. Without that variable the key is made at the start and only the
  server knows it. Bodies in signed pieces (`aws-chunked`) are read.
- A URL of `/s3/presign` needs all of its `X-Cave-` parameters and takes no
  others, for GET, HEAD, PUT and DELETE alike. It is given out for these
  methods and for at most 7 days.
- Bucket policies: a statement with a `Condition` allows nothing, and one with
  a field that is not known, such as `NotAction`, is refused with 400.
- Presigned URLs are signed with the value of `CAVE_STORE_SECRET`, which has
  at least 32 bytes: with a shorter one the server does not start, and the
  message names the variable. Without it a store in memory, which is what
  `cave-runtime` has, makes a new key at every start, and
  `StoreState::open` keeps one in `s3-presign.key` in its folder, for its
  owner only.
- What an operator sees: a presigned URL from before the update is answered
  with 403, and so is one from before a restart if the variable is not set.
  Ask `/s3/presign` for a new one. Several servers take each other's URLs only
  with the same value in the variable.
- `StoreState::s3_secret_key` is a `cave_core::secret_key::SecretKey`.
- The token that `/v3/auth/authenticate` answers with is random. It is not
  kept, and no request is compared with it.
- Tracked under `parity.manifest.toml` — see `docs/PARITY_INDEX.md` for the
  current fill / honest ratios.

## [0.1.0] — 2026-05-22

Initial OSS launch (see ADR-148 — OSS launch history strategy).
The pre-launch history was squashed; see the workspace `CHANGELOG`
or `docs/oss-launch-final-audit-2026-05-19.md` for the launch audit.
