# Users, roles and permissions of cave-etcd

What the server does now, next to etcd in the version that
`parity.manifest.toml` names. The decisions are made in
`src/auth.rs`, by `Judge`; the rule of a route is in the list of routes in
`src/routes.rs`. A test (`every_route_has_a_decision_and_keeps_to_it`) walks
that list, and fails where a route is missing here or does not keep to its rule.

## Routes

The rules count once authentication is enabled; until then everything is open,
as in etcd. A user with the root role may do everything. The rule is

- **open**: nobody is asked who they are;
- **signed in**: any user;
- **root**: a user with the root role;
- **by request**: any user to begin with, and then what the third column says.

| Route | Rule | What etcd asks for | Where, or a note |
|---|---|---|---|
| `GET /api/etcd/health` | open | `/health`: nothing | — |
| `GET /api/etcd/status` | signed in | `Maintenance.Status`: signed in | `maintenance.go` |
| `POST /api/etcd/v3/kv/range` | by request | read the range | `IsRangePermitted` |
| `POST /api/etcd/v3/kv/put` | by request | write the key; write every key of the lease; read the key for `prev_kv` | `authApplierV3.Put` |
| `POST /api/etcd/v3/kv/deleterange` | by request | write the range; read it for `prev_kv` | `authApplierV3.DeleteRange` |
| `POST /api/etcd/v3/kv/txn` | by request | read what is compared, and what each operation of both branches asks for, nested ones too | `checkTxnPermission` |
| `POST /api/etcd/v3/kv/compaction` | root | root | `kvServer.Compact` |
| `POST /api/etcd/v3/watch` | by request | read the range | `isWatchPermitted` |
| `GET /api/etcd/v3/watch/stream` | by request | one call with `Watch` | read the range of the watch, or every key without a number; asked again when users or roles change |
| `POST /api/etcd/v3/lease/grant` | signed in | signed in | `LeaseGrant` |
| `POST /api/etcd/v3/lease/revoke` | by request | write every key of the lease | `checkLeasePuts` |
| `POST /api/etcd/v3/lease/keepalive` | by request | write every key of the lease | `checkLeaseRenew` |
| `POST /api/etcd/v3/lease/timetolive` | by request | signed in; read every key of the lease for `keys` | `checkLeaseTimeToLive` |
| `GET /api/etcd/v3/lease/leases` | by request | read every key of every lease | `checkLeaseLeases` |
| `POST /api/etcd/v3/auth/enable` | root | root | `needAdminPermission` |
| `POST /api/etcd/v3/auth/disable` | root | root | `needAdminPermission` |
| `POST /api/etcd/v3/auth/authenticate` | open | name and password | `CheckPassword` |
| `POST /api/etcd/v3/auth/user/add` | root | root | `needAdminPermission` |
| `POST /api/etcd/v3/auth/user/delete` | root | root | `needAdminPermission` |
| `POST /api/etcd/v3/auth/user/get` | by request | root, or the user | `authApplierV3.UserGet` |
| `POST /api/etcd/v3/auth/user/list` | root | root | `needAdminPermission` |
| `POST /api/etcd/v3/auth/user/changepw` | root | root | `needAdminPermission` |
| `POST /api/etcd/v3/auth/user/grant` | root | root | `needAdminPermission` |
| `POST /api/etcd/v3/auth/user/revoke` | root | root | `needAdminPermission` |
| `POST /api/etcd/v3/auth/role/add` | root | root | `needAdminPermission` |
| `POST /api/etcd/v3/auth/role/delete` | root | root | `needAdminPermission` |
| `POST /api/etcd/v3/auth/role/get` | by request | root, or a user with the role | `authApplierV3.RoleGet` |
| `POST /api/etcd/v3/auth/role/list` | root | root | `needAdminPermission` |
| `POST /api/etcd/v3/auth/role/grant` | root | root | `needAdminPermission` |
| `POST /api/etcd/v3/auth/role/revoke` | root | root | `needAdminPermission` |
| `POST /api/etcd/v3/maintenance/status` | signed in | signed in | `authMaintenanceServer` |
| `POST /api/etcd/v3/maintenance/alarm` | by request | signed in to list, root to change | `authMaintenanceServer.Alarm` |
| `POST /api/etcd/v3/maintenance/defragment` | root | root | `authMaintenanceServer` |
| `POST /api/etcd/v3/maintenance/hash` | root | root | `authMaintenanceServer` |
| `POST /api/etcd/v3/maintenance/snapshot` | root | root | `authMaintenanceServer` |
| `POST /api/etcd/v3/cluster/member/add` | root | root | `checkMembershipOperationPermission` |
| `POST /api/etcd/v3/cluster/member/remove` | root | root | `checkMembershipOperationPermission` |
| `POST /api/etcd/v3/cluster/member/update` | root | root | `checkMembershipOperationPermission` |
| `POST /api/etcd/v3/cluster/member/list` | signed in | signed in | `MemberList` |
| `POST /api/etcd/v3/cluster/member/promote` | root | root | `checkMembershipOperationPermission` |
| `POST /api/etcd/v3/cluster/joint/enter` | root | no such call | a change of members |
| `POST /api/etcd/v3/cluster/joint/leave` | root | no such call | a change of members |
| `POST /api/etcd/v3/maintenance/snapshot/stream` | root | `Maintenance.Snapshot`: root | `maintenance.go` |
| `GET /api/etcd/v3/version` | open | `/version`: nothing | — |
| `GET /api/etcd/parity` | open | no such call | figures about this crate |

The gRPC services on port 2379 ask the same `Judge` the same questions; the call
is the one in the third column. `HashKV`, `MoveLeader` and `Downgrade`, which
have no route, are for root. `AuthStatus` is for everybody, and `RangeStream`
asks for what a range does, again for every part. The token is in the metadata,
as `token` or as `authorization`.

## Signing in

- Authentication is enabled once there is a user `root` with the role `root`.
  Neither can be taken away while it is enabled. To enable or disable it again
  is no error.
- `authenticate` answers with a token. It is sent as `Authorization` (with or
  without `Bearer`) or as `Grpc-Metadata-Token`, which counts if both are there.
- A token has 128 bits from the operating system. It ends when it has not been
  used for five minutes (`KvStore::set_auth_token_ttl`), when the password of its
  user changes, when the user is deleted, when authentication is disabled and
  when the server stops. A change of roles does not end it, as in etcd: the next
  request with it is decided by the new roles.
- A user added with `"options": {"no_password": true}` has no password, and one
  that is given later does not count: nobody signs in as that user. The answer
  is that of a wrong password. A `hashedPassword` is refused with 400.
- Users, roles and whether authentication is enabled are kept by the node that
  was asked. They do not go through Raft yet, so with a Raft bridge
  `auth/enable` is refused with 400.
- The common name of a client certificate is not taken as the user, as etcd does
  with `--client-cert-auth`: a request needs a token.
- At most 128 requests with a password wait at a time, and at most 10 of them for
  one name. The next one is answered with 429 at once and may be sent again.
- Passwords are kept as bcrypt hashes and may have 72 bytes. A wrong name gets
  the answer of a wrong password after the same work.

## Permissions

- A permission is for a key, for the keys from `key` to `range_end`, or with a
  `range_end` of `\0` for those from `key` on. The permissions of all roles of a
  user are merged; a range is permitted if they cover it without a gap.
- Keys and ends are base-64 text with the standard alphabet and its padding; what
  is not is refused with 400. The other requests may have plain text instead,
  but not both in one request, which is 400 as well.
- The HTTP routes read keys as text in UTF-8. A range that starts or ends at
  other bytes starts or ends at the first text behind them; a permission for one
  key that is no text is refused with 400. Over gRPC keys are any bytes, and a
  permission whose key or end is no text is refused.
- A comparison in a transaction asks for the permission to read all of its range.
- A request is decided and carried out in one step, once its body is there: what
  is answered after a change of users or roles is decided by the new ones. With a Raft bridge the
  decision is made before the write is proposed.
- A watch is asked for its range when it is made, when its stream is opened and
  whenever users or roles change. One that may not go on ends with an event
  `canceled`, whose `cancel_reason` is the error. The end of the password or of
  the account ends its watches; a token that has only grown old does not.

## Errors

The body is that of etcd's gateway, `{"code": 7, "message": "etcdserver: …"}`.

| Error | gRPC | HTTP |
|---|---|---|
| user name is empty (no token) | 3 | 400 |
| invalid auth token | 16 | 401 |
| permission denied | 7 | 403 |
| authentication failed, invalid user ID or password | 3 | 400 |
| authentication is not enabled | 9 | 400 |
| root user does not exist | 9 | 400 |
| root user does not have root role | 9 | 400 |
| user name already exists, user name not found | 9 | 400 |
| role name already exists, role name not found | 9 | 400 |
| role name is empty | 3 | 400 |
| role is not granted to the user | 9 | 400 |
| permission is not granted to the role | 9 | 400 |
| invalid auth management | 3 | 400 |
| revision of auth store is old | 3 | 400 |
| requested lease not found | 5 | 404 |
| lease already exists | 9 | 400 |
| too large lease TTL | 11 | 400 |
| required revision has been compacted, or is a future revision | 11 | 400 |
| bytes that are not base-64, or only some of them | 3 | 400 |
| too many requests | 8 | 429 |

## A data folder

`snap_db` keeps users, roles and whether authentication is enabled, in version 2
of its format; a snapshot without users is written in version 1, and both are
read. Tokens are not kept.
