// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The tokens of the image registry.
//!
//! A client that asks the registry without one is told where to get one, for
//! which service and for what (RFC 6750, and the token authentication of the
//! Docker registry that the OCI distribution specification refers to). It goes
//! there with a name and a password or with a refresh token, and comes back
//! with a token for just that.
//!
//! They are signed with the key of the server's other tokens and are not
//! interchangeable with them: these have an audience and no `email`, which
//! those need.

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jwt_middleware::read_token;
    use crate::signing_key::in_folder;
    use chrono::Utc;

    fn key() -> SigningKey {
        let folder = tempfile::tempdir().unwrap();
        in_folder(folder.path()).unwrap().0
    }

    fn somebody(role: &str) -> JwtClaims {
        JwtClaims {
            sub: "somebody".into(),
            email: "somebody@example.com".into(),
            roles: vec![role.into()],
            tenant_id: None,
            exp: Utc::now().timestamp() as usize + 60,
        }
    }

    #[test]
    fn a_scope_is_read_and_written() {
        let text = "repository:127.0.0.1:5000/a/b:pull,push registry:catalog:*";
        let scopes = Scope::read(text);
        assert_eq!(scopes[0].name, "127.0.0.1:5000/a/b");
        assert_eq!(scopes[0].actions, ["pull", "push"]);
        assert_eq!(scopes[1], Scope::catalog());
        assert_eq!(format!("{} {}", scopes[0], scopes[1]), text);
        assert_eq!(Scope::read("repository repository:a"), []);
    }

    #[test]
    fn a_token_is_for_what_the_role_may_do_of_what_was_asked() {
        let key = key();
        let asked = "repository:a/b:pull,push,delete";
        for (role, may) in [
            ("viewer", &["pull"][..]),
            ("developer", &["pull", "push"]),
            ("platform_admin", &["pull", "push", "delete"]),
            ("tenant_admin", &[]),
            ("nobody", &[]),
        ] {
            let now = Utc::now().timestamp();
            let token = issue(&key, &somebody(role), Scope::read(asked), now).unwrap();
            for action in ["pull", "push", "delete"] {
                let allows = |name| allows(&key, &token, &[Scope::repository(name, action)]);
                assert_eq!(
                    allows("a/b"),
                    Some(may.contains(&action)),
                    "{role} {action}"
                );
                assert_eq!(allows("a"), Some(false), "{role} {action}");
            }
        }
    }

    #[test]
    fn each_token_is_for_one_purpose() {
        let key = key();
        let admin = somebody("platform_admin");
        let now = Utc::now().timestamp();
        let session = key.sign(&admin).unwrap();
        let refresh = issue_refresh(&key, &admin, now).unwrap();
        let token = issue(&key, &admin, vec![Scope::catalog()], now).unwrap();
        for other in [&session, &refresh] {
            assert_eq!(allows(&key, other, &[]), None);
        }
        for other in [&session, &token] {
            assert!(read_refresh(&key, other).is_none());
        }
        for other in [&refresh, &token] {
            assert!(read_token(key.as_str(), other).is_err());
        }
        assert!(read_token(key.as_str(), &session).is_ok());
        assert_eq!(read_refresh(&key, &refresh).unwrap().roles, admin.roles);
        assert_eq!(allows(&key, &token, &[Scope::catalog()]), Some(true));
    }

    #[test]
    fn a_token_ends() {
        let key = key();
        let admin = somebody("platform_admin");
        let long_ago = Utc::now().timestamp() - 2 * REFRESH_LIFETIME;
        let refresh = issue_refresh(&key, &admin, long_ago).unwrap();
        assert!(read_refresh(&key, &refresh).is_none());
        let token = issue(&key, &admin, vec![], long_ago).unwrap();
        assert_eq!(allows(&key, &token, &[]), None);
    }
}
