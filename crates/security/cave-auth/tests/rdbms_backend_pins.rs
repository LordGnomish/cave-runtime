// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! `persistence::RdbmsBackend` on a real database file, driven through the
//! public API.
//!
//! What a caller sees here depends on the SQLite library underneath: how text
//! and integers come back, the order of a list without ORDER BY, the schema
//! that the migrations leave behind, and the text of the errors, which
//! reaches the caller as `PersistenceError::Backend` or `Migration`. Each
//! test states one of these with fixed values, so a change after an update of
//! `rusqlite` or of the SQLite it bundles shows up as a failing test.

use std::path::PathBuf;

use cave_auth::persistence::{
    AuthFlowEntity, ClientEntity, FlowExecution, GroupEntity, IdentityProviderEntity, IdpMapper,
    PersistenceBackend, PersistenceError, RdbmsBackend, RealmEntity, RoleEntity, UserCredential,
    UserEntity,
};
use uuid::Uuid;

/// A database file of its own for one test, removed when the test ends.
struct TestFile(PathBuf);

impl TestFile {
    fn new() -> Self {
        Self(std::env::temp_dir().join(format!("cave_auth_pins_{}.sqlite", Uuid::new_v4())))
    }

    fn open(&self) -> RdbmsBackend {
        RdbmsBackend::open(&self.0).unwrap()
    }

    /// The same file past the public API.
    fn raw(&self) -> rusqlite::Connection {
        rusqlite::Connection::open(&self.0).unwrap()
    }
}

impl Drop for TestFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[tokio::test]
async fn every_entity_comes_back_as_written_after_reopening() {
    let file = TestFile::new();

    let mut realm = RealmEntity::new("αβγ 漢字");
    // The empty text must stay a text and not become NULL.
    realm.display_name = Some(String::new());
    realm.enabled = false;
    realm.access_token_lifespan = i32::MAX;
    realm.sso_session_idle_timeout = i32::MIN;
    realm.sso_session_max_lifespan = 0;
    realm.registration_allowed = true;
    realm.brute_force_protected = true;

    let mut user = UserEntity::new(realm.id, "00123");
    // U+0000 must not end a value.
    user.email = Some("before\0after".into());
    user.email_verified = true;
    user.first_name = Some("it's \"quoted\"; -- text".into());
    user.service_account_client_link = Some(Uuid::new_v4());
    user.attributes
        .insert("team".into(), vec!["a".into(), "".into()]);
    user.credentials.push(UserCredential {
        id: Uuid::new_v4(),
        credential_type: "password".into(),
        secret_data: "{\"salt\":\"abc\"}".into(),
        credential_data: "{}".into(),
        priority: -1,
    });

    let mut client = ClientEntity::new(realm.id, "1e3");
    client.secret = Some("0x10".into());
    client.redirect_uris = vec!["https://app.example.com/callback".into()];
    client.standard_flow_enabled = false;
    client.public_client = true;
    client.attributes.insert("k".into(), "v".into());

    let mut role = RoleEntity::new(realm.id, "viewer");
    role.client_id = Some(client.id);
    role.composite = true;

    let mut group = GroupEntity::new(realm.id, "backend");
    group.parent_id = Some(Uuid::new_v4());
    group.role_ids.push(role.id);

    let mut idp = IdentityProviderEntity::new(realm.id, "okta", "oidc");
    idp.link_only = true;
    idp.first_broker_login_flow_id = Some(Uuid::new_v4());
    idp.config.insert("clientId".into(), "cave".into());
    idp.mappers.push(IdpMapper {
        id: Uuid::new_v4(),
        name: "email".into(),
        mapper_type: "user-attribute".into(),
        config: Default::default(),
    });

    let mut flow = AuthFlowEntity::new(realm.id, "browser");
    flow.top_level = false;
    flow.built_in = true;
    flow.executions.push(FlowExecution {
        id: Uuid::new_v4(),
        authenticator: "auth-otp-form".into(),
        requirement: "CONDITIONAL".into(),
        priority: 20,
        authenticator_config: Default::default(),
    });

    {
        let db = file.open();
        db.create_realm(realm.clone()).await.unwrap();
        db.create_user(user.clone()).await.unwrap();
        db.create_client(client.clone()).await.unwrap();
        db.create_role(role.clone()).await.unwrap();
        db.create_group(group.clone()).await.unwrap();
        db.create_idp(idp.clone()).await.unwrap();
        db.create_flow(flow.clone()).await.unwrap();
    }

    let db = file.open();
    let r = realm.id;
    assert_eq!(db.list_realms().await.unwrap(), [realm]);
    assert_eq!(db.list_users_in_realm(r).await.unwrap(), [user]);
    assert_eq!(db.list_clients_in_realm(r).await.unwrap(), [client]);
    assert_eq!(db.list_roles_in_realm(r).await.unwrap(), [role]);
    assert_eq!(db.list_groups_in_realm(r).await.unwrap(), [group]);
    assert_eq!(db.list_idps_in_realm(r).await.unwrap(), [idp]);
    assert_eq!(db.list_flows_in_realm(r).await.unwrap(), [flow]);
}

/// The order of the lists is the one of the index SQLite reads them from:
/// the queries have no ORDER BY, and the tables have several indexes that
/// start with `realm_id`. All come in the order of their creation, except
/// for the clients, which come sorted by `client_id`.
#[tokio::test]
async fn a_list_keeps_its_order() {
    let file = TestFile::new();
    let db = file.open();
    let realm = db.create_realm(RealmEntity::new("r")).await.unwrap().id;
    for n in ["m", "z", "a", "k"] {
        db.create_realm(RealmEntity::new(n)).await.unwrap();
        db.create_user(UserEntity::new(realm, n)).await.unwrap();
        db.create_client(ClientEntity::new(realm, n)).await.unwrap();
        db.create_role(RoleEntity::new(realm, n)).await.unwrap();
        db.create_group(GroupEntity::new(realm, n)).await.unwrap();
        let idp = IdentityProviderEntity::new(realm, n, "oidc");
        db.create_idp(idp).await.unwrap();
        db.create_flow(AuthFlowEntity::new(realm, n)).await.unwrap();
    }

    // The connection that created the schema and one that read it from the
    // file.
    for db in [db, file.open()] {
        let realms = db.list_realms().await.unwrap();
        let users = db.list_users_in_realm(realm).await.unwrap();
        let clients = db.list_clients_in_realm(realm).await.unwrap();
        let roles = db.list_roles_in_realm(realm).await.unwrap();
        let groups = db.list_groups_in_realm(realm).await.unwrap();
        let idps = db.list_idps_in_realm(realm).await.unwrap();
        let flows = db.list_flows_in_realm(realm).await.unwrap();
        let orders: [(&str, String); 7] = [
            ("realms", realms.into_iter().map(|x| x.name).collect()),
            ("users", users.into_iter().map(|x| x.username).collect()),
            (
                "clients",
                clients.into_iter().map(|x| x.client_id).collect(),
            ),
            ("roles", roles.into_iter().map(|x| x.name).collect()),
            ("groups", groups.into_iter().map(|x| x.name).collect()),
            ("idps", idps.into_iter().map(|x| x.alias).collect()),
            ("flows", flows.into_iter().map(|x| x.alias).collect()),
        ];
        let orders = orders.each_ref().map(|(table, o)| (*table, o.as_str()));
        assert_eq!(
            orders,
            [
                ("realms", "rmzak"),
                ("users", "mzak"),
                ("clients", "akmz"),
                ("roles", "mzak"),
                ("groups", "mzak"),
                ("idps", "mzak"),
                ("flows", "mzak"),
            ]
        );
    }
}

#[tokio::test]
async fn a_duplicate_key_is_refused_and_leaves_the_store_as_it_was() {
    let file = TestFile::new();
    let db = file.open();
    let first = db.create_realm(RealmEntity::new("first")).await.unwrap();
    let second = db.create_realm(RealmEntity::new("second")).await.unwrap();
    let user = db
        .create_user(UserEntity::new(first.id, "alice"))
        .await
        .unwrap();

    // A name in use, found by the check before the insert.
    let err = db.create_realm(RealmEntity::new("first")).await;
    assert_eq!(
        err.unwrap_err().to_string(),
        "conflict (unique violation) on realm: realm name `first` already exists"
    );

    // The same id under a free name, found by SQLite.
    let mut same_id = RealmEntity::new("third");
    same_id.id = first.id;
    let err = db.create_realm(same_id).await.unwrap_err();
    assert!(matches!(err, PersistenceError::Backend(_)), "{err:?}");
    assert_eq!(
        err.to_string(),
        "backend i/o: rusqlite: UNIQUE constraint failed: realms.id"
    );

    // An update to a name in use, found by SQLite.
    let mut renamed = second.clone();
    renamed.name = "first".into();
    assert_eq!(
        db.update_realm(renamed).await.unwrap_err().to_string(),
        "backend i/o: rusqlite: UNIQUE constraint failed: realms.name"
    );

    // The name of a deleted row is still taken, over two columns here.
    db.delete_user(user.id).await.unwrap();
    let again = UserEntity::new(first.id, "alice");
    assert_eq!(
        db.create_user(again).await.unwrap_err().to_string(),
        "backend i/o: rusqlite: UNIQUE constraint failed: users.realm_id, users.username"
    );

    // Nothing of the refused calls stayed, and the next write works.
    assert_eq!(db.list_realms().await.unwrap(), [first.clone(), second]);
    db.create_user(UserEntity::new(first.id, "bob"))
        .await
        .unwrap();
    assert_eq!(db.count_users(first.id).await.unwrap(), 1);
}

#[tokio::test]
async fn a_missing_row_is_none_when_read_and_not_found_when_changed() {
    let file = TestFile::new();
    let db = file.open();
    let realm = RealmEntity::new("absent");
    let id = realm.id;
    assert_eq!(db.get_realm_by_id(id).await.unwrap(), None);
    assert_eq!(db.get_realm_by_name("absent").await.unwrap(), None);
    assert_eq!(db.get_user_by_name(id, "nobody").await.unwrap(), None);
    assert!(db.list_users_in_realm(id).await.unwrap().is_empty());
    let expected = format!("entity not found: realm/{id}");
    assert_eq!(
        db.update_realm(realm).await.unwrap_err().to_string(),
        expected
    );
    assert_eq!(db.delete_realm(id).await.unwrap_err().to_string(), expected);
}

#[tokio::test]
async fn a_rollback_restores_every_row_as_it_was() {
    let file = TestFile::new();
    let db = file.open();
    let realm = db.create_realm(RealmEntity::new("r")).await.unwrap();
    let kept = UserEntity::new(realm.id, "kept");
    let gone = UserEntity::new(realm.id, "gone");
    db.create_user(kept.clone()).await.unwrap();
    db.create_user(gone.clone()).await.unwrap();
    db.delete_user(gone.id).await.unwrap();

    let txn = db.begin_txn().await.unwrap();
    db.delete_user(kept.id).await.unwrap();
    db.create_user(UserEntity::new(realm.id, "new"))
        .await
        .unwrap();
    let mut changed = realm.clone();
    changed.display_name = Some("changed".into());
    db.update_realm(changed).await.unwrap();
    txn.rollback().await.unwrap();

    assert_eq!(db.list_realms().await.unwrap(), [realm.clone()]);
    assert_eq!(db.list_users_in_realm(realm.id).await.unwrap(), [kept]);
    // The deleted row is back as a deleted row.
    let rows: i64 = file
        .raw()
        .query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows, 2);
}

/// What the four migrations leave behind, and that a second opening neither
/// runs nor records them again.
#[tokio::test]
async fn the_migrations_create_the_same_schema_once() {
    let file = TestFile::new();
    let first = file.open().applied_migrations().unwrap();
    let history: Vec<_> = first
        .iter()
        .map(|m| (m.version.as_str(), m.name.as_str(), m.checksum))
        .collect();
    assert_eq!(
        history,
        [
            ("V001", "init_schema", 2_417_553_075_797_243_088),
            ("V002", "roles_groups", 5_896_624_714_828_022_587),
            ("V003", "idp_flows", -5_855_916_989_431_589_411),
            ("V004", "indexes", 6_401_769_404_030_822_310),
        ]
    );

    let raw = file.raw();
    let names = |kind: &str| -> Vec<String> {
        raw.prepare("SELECT name FROM sqlite_master WHERE type = ?1 AND sql IS NOT NULL ORDER BY 1")
            .unwrap()
            .query_map([kind], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };
    assert_eq!(
        names("table"),
        [
            "authentication_flows",
            "cave_auth_schema_history",
            "clients",
            "group_role_mapping",
            "groups_tbl",
            "identity_providers",
            "realms",
            "roles",
            "user_group_membership",
            "users",
        ]
    );
    assert_eq!(
        names("index"),
        [
            "idx_client_realm_clientid",
            "idx_flow_alias",
            "idx_flow_realm",
            "idx_group_realm",
            "idx_idp_alias",
            "idx_idp_realm",
            "idx_role_name",
            "idx_role_realm",
            "idx_user_email",
            "idx_user_realm",
            "idx_user_username",
        ]
    );

    // The times of the first run stay as well.
    assert_eq!(file.open().applied_migrations().unwrap(), first);
}

#[tokio::test]
async fn a_stored_value_of_another_kind_is_an_error_and_not_a_row() {
    let file = TestFile::new();
    let db = file.open();
    db.create_realm(RealmEntity::new("r")).await.unwrap();
    let raw = file.raw();

    // One more than an i32 holds.
    raw.execute("UPDATE realms SET access_token_lifespan = 2147483648", [])
        .unwrap();
    assert_eq!(
        db.list_realms().await.unwrap_err().to_string(),
        "backend i/o: rusqlite: Integer 2147483648 out of range at index 5"
    );

    raw.execute("UPDATE realms SET access_token_lifespan = 'soon'", [])
        .unwrap();
    assert_eq!(
        db.list_realms().await.unwrap_err().to_string(),
        "backend i/o: rusqlite: Invalid column type Text at index: 5, name: access_token_lifespan"
    );

    // Text whose octets are not UTF-8.
    raw.execute(
        "UPDATE realms SET access_token_lifespan = 1, name = CAST(x'61ff' AS TEXT)",
        [],
    )
    .unwrap();
    let err = db.list_realms().await.unwrap_err().to_string();
    assert!(
        err.contains("invalid utf-8 sequence of 1 bytes from index 1"),
        "{err}"
    );
}

#[test]
fn a_file_or_path_that_cannot_be_used_is_refused() {
    let file = TestFile::new();
    std::fs::write(
        &file.0,
        "plain text, longer than the header of a database\n".repeat(20),
    )
    .unwrap();
    let err = RdbmsBackend::open(&file.0).err().expect("must be refused");
    assert_eq!(
        err.to_string(),
        "backend i/o: rusqlite: file is not a database"
    );

    let dir = std::env::temp_dir();
    let err = RdbmsBackend::open(&dir).err().expect("must be refused");
    assert_eq!(
        err.to_string(),
        format!(
            "backend i/o: open unable to open database file: {}",
            dir.display()
        )
    );
}
