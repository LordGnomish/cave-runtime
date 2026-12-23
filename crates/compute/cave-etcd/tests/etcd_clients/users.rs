// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! `Auth`, and who may ask for what once it is enabled.

use super::watches::Stream;
use super::*;
use cave_etcd::pb::authpb::{permission::Type, Permission};

const DENIED: &str = "etcdserver: permission denied";
const NOBODY: &str = "etcdserver: user name is empty";

/// A server with `root`, and with `foo` who may read and write `/foo/`.
/// Returns their tokens.
async fn with_users() -> (Server, String, String) {
    let server = Server::new();
    for name in ["root", "foo"] {
        let role = pb::AuthRoleAddRequest { name: name.into() };
        ok(server.auth().role_add(role).await);
        let user = pb::AuthUserAddRequest {
            name: name.into(),
            password: format!("password of {name}"),
            ..Default::default()
        };
        ok(server.auth().user_add(user).await);
        let grant = pb::AuthUserGrantRoleRequest {
            user: name.into(),
            role: name.into(),
        };
        ok(server.auth().user_grant_role(grant).await);
    }
    let perm = Permission {
        perm_type: Type::Readwrite.into(),
        key: b"/foo/".to_vec(),
        range_end: b"/foo0".to_vec(),
    };
    let grant = pb::AuthRoleGrantPermissionRequest {
        name: "foo".into(),
        perm: Some(perm),
    };
    ok(server.auth().role_grant_permission(grant).await);
    ok(server.auth().auth_enable(pb::AuthEnableRequest {}).await);
    let (root, ann) = (
        sign_in(&server, "root").await,
        sign_in(&server, "foo").await,
    );
    (server, root, ann)
}

async fn sign_in(server: &Server, name: &str) -> String {
    let req = pb::AuthenticateRequest {
        name: name.into(),
        password: format!("password of {name}"),
    };
    ok(server.auth().authenticate(req).await).token
}

#[tokio::test]
async fn a_token_says_who_asks() {
    let (server, root, ann) = with_users().await;
    ok(server.kv().put(with(&ann, put("/foo/a", "1"))).await);
    let elsewhere = server.kv().put(with(&ann, put("/bar", "1"))).await;
    refused(elsewhere, Code::PermissionDenied, DENIED);
    refused(
        server.kv().range(one("/foo/a")).await,
        Code::InvalidArgument,
        NOBODY,
    );
    let unknown = server.kv().range(with("unknown", one("/foo/a"))).await;
    refused(
        unknown,
        Code::Unauthenticated,
        "etcdserver: invalid auth token",
    );
    // Both branches of a transaction are asked about.
    let txn = pb::TxnRequest {
        success: vec![op(Op::RequestRange(one("/foo/a")))],
        failure: vec![op(Op::RequestRange(one("/bar")))],
        ..Default::default()
    };
    refused(
        server.kv().txn(with(&ann, txn.clone())).await,
        Code::PermissionDenied,
        DENIED,
    );
    ok(server.kv().txn(with(&root, txn)).await);

    let status = with(&root, pb::AuthStatusRequest {});
    let status = ok(server.auth().auth_status(status).await);
    assert!(status.enabled && status.auth_revision > 1);
    let wrong = pb::AuthenticateRequest {
        name: "foo".into(),
        password: "wrong".into(),
    };
    let text = "etcdserver: authentication failed, invalid user ID or password";
    refused(
        server.auth().authenticate(wrong).await,
        Code::InvalidArgument,
        text,
    );
}

#[tokio::test]
async fn users_and_roles_are_there_as_they_were_made() {
    let (server, root, ann) = with_users().await;
    let role = |role: &str| pb::AuthRoleGetRequest { role: role.into() };
    let found = ok(server.auth().role_get(with(&ann, role("foo"))).await);
    let perm = &found.perm[0];
    assert_eq!(
        (perm.key.as_slice(), perm.range_end.as_slice()),
        (&b"/foo/"[..], &b"/foo0"[..])
    );
    assert_eq!(perm.perm_type(), Type::Readwrite);
    let users = with(&root, pb::AuthUserListRequest {});
    assert_eq!(
        ok(server.auth().user_list(users).await).users,
        ["foo", "root"]
    );
    let user = pb::AuthUserGetRequest { name: "foo".into() };
    assert_eq!(
        ok(server.auth().user_get(with(&ann, user)).await).roles,
        ["foo"]
    );

    // A permission is kept as text, and is for exactly what was asked for.
    let grant = pb::AuthRoleGrantPermissionRequest {
        name: "foo".into(),
        perm: Some(Permission {
            key: b"/k".to_vec(),
            range_end: b"/k\xff".to_vec(),
            ..Default::default()
        }),
    };
    let text = "the key and the range_end of a permission are text in UTF-8";
    let answer = server
        .auth()
        .role_grant_permission(with(&root, grant))
        .await;
    refused(answer, Code::InvalidArgument, text);

    let revoke = pb::AuthRoleRevokePermissionRequest {
        role: "foo".into(),
        key: b"/foo/".to_vec(),
        range_end: b"/foo0".to_vec(),
    };
    ok(server
        .auth()
        .role_revoke_permission(with(&root, revoke))
        .await);
    let answer = server.kv().range(with(&ann, one("/foo/a"))).await;
    refused(answer, Code::PermissionDenied, DENIED);
}

#[tokio::test]
async fn a_watch_ends_with_the_permission() {
    let (server, root, ann) = with_users().await;
    let mut stream = Stream::open(&server, &ann).await;
    let watch = |key: &str| pb::WatchCreateRequest {
        key: key.into(),
        ..Default::default()
    };
    let refusal = stream.create(watch("/bar")).await;
    let reason = format!("rpc error: code = PermissionDenied desc = {DENIED}");
    assert_eq!((refusal.watch_id, refusal.canceled), (-1, true));
    assert_eq!(refusal.cancel_reason, reason);

    // Whatever the server looks at first, the change or the permission.
    for _ in 0..20 {
        let id = stream.create(watch("/foo/a")).await.watch_id;
        ok(server.kv().put(with(&ann, put("/foo/a", "1"))).await);
        assert_eq!(stream.next().await.events.len(), 1);
        let revoke = pb::AuthUserRevokeRoleRequest {
            name: "foo".into(),
            role: "foo".into(),
        };
        ok(server.auth().user_revoke_role(with(&root, revoke)).await);
        ok(server.kv().put(with(&root, put("/foo/a", "2"))).await);
        let ended = stream.next().await;
        assert_eq!(
            (ended.watch_id, ended.canceled, ended.events.len()),
            (id, true, 0)
        );
        assert_eq!(ended.cancel_reason, reason);
        let grant = pb::AuthUserGrantRoleRequest {
            user: "foo".into(),
            role: "foo".into(),
        };
        ok(server.auth().user_grant_role(with(&root, grant)).await);
    }
}

/// Everything that only root may ask for, asked for by somebody else.
#[tokio::test]
async fn the_server_is_administered_by_root() {
    let (server, _, ann) = with_users().await;
    let mut asked = 0;
    macro_rules! only_root {
        ($($client:ident: $($method:ident $message:ident),+;)+) => {$($(
            for (token, code, text) in [
                (ann.as_str(), Code::PermissionDenied, DENIED),
                ("", Code::Unauthenticated, "etcdserver: invalid auth token"),
            ] {
                let answer = server.$client().$method(with(token, pb::$message::default())).await;
                refused(answer, code, text);
            }
            let answer = server.$client().$method(pb::$message::default()).await;
            refused(answer, Code::InvalidArgument, NOBODY);
            asked += 1;
        )+)+};
    }
    only_root! {
        kv: compact CompactionRequest;
        cluster: member_add MemberAddRequest, member_remove MemberRemoveRequest,
            member_update MemberUpdateRequest, member_promote MemberPromoteRequest;
        maintenance: status StatusRequest, defragment DefragmentRequest, hash HashRequest,
            hash_kv HashKvRequest, snapshot SnapshotRequest, move_leader MoveLeaderRequest,
            downgrade DowngradeRequest;
        auth: auth_enable AuthEnableRequest, auth_disable AuthDisableRequest,
            auth_status AuthStatusRequest, user_list AuthUserListRequest,
            user_grant_role AuthUserGrantRoleRequest, user_revoke_role AuthUserRevokeRoleRequest,
            user_delete AuthUserDeleteRequest, role_list AuthRoleListRequest,
            role_add AuthRoleAddRequest, role_delete AuthRoleDeleteRequest,
            role_revoke_permission AuthRoleRevokePermissionRequest;
    }
    assert_eq!(asked, 23);
}
