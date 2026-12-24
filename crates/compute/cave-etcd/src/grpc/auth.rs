// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! `Auth`: `server/etcdserver/api/v3rpc/auth.go`.

use super::{caller, Answer, Server};
use crate::error::EtcdError;
use crate::models::{
    AuthRoleAddRequest, AuthRoleDeleteRequest, AuthRoleGetRequest, AuthRoleGrantPermissionRequest,
    AuthRoleRevokePermissionRequest, AuthUserAddRequest, AuthUserChangePasswordRequest,
    AuthUserDeleteRequest, AuthUserGetRequest, AuthUserGrantRoleRequest, AuthUserRevokeRoleRequest,
    AuthenticateRequest, Bytes, PermType, Permission,
};
use crate::pb::{self, auth_server::Auth, authpb};
use crate::store::KvStore;
use tonic::{Request, Response, Status};

/// A hash that the client has made is not taken: nobody knows what it is of.
fn password(password: String, hashed: &str) -> Result<String, Status> {
    if !hashed.is_empty() {
        return Err(Status::invalid_argument(
            "cave-etcd: hashedPassword is not supported",
        ));
    }
    Ok(password)
}

fn permission(perm: authpb::Permission) -> Permission {
    let perm_type = match perm.perm_type() {
        authpb::permission::Type::Read => PermType::Read,
        authpb::permission::Type::Write => PermType::Write,
        authpb::permission::Type::Readwrite => PermType::Readwrite,
    };
    let end = perm.range_end;
    Permission {
        perm_type,
        key: Bytes(perm.key),
        range_end: Some(end).filter(|end| !end.is_empty()).map(Bytes),
    }
}

pub(crate) fn permission_of_etcd(perm: Permission) -> authpb::Permission {
    let perm_type = match perm.perm_type {
        PermType::Read => authpb::permission::Type::Read,
        PermType::Write => authpb::permission::Type::Write,
        PermType::Readwrite => authpb::permission::Type::Readwrite,
    };
    authpb::Permission {
        perm_type: perm_type.into(),
        key: perm.key.0,
        range_end: perm.range_end.unwrap_or_default().0,
    }
}

#[tonic::async_trait]
impl Auth for Server {
    async fn auth_enable(
        &self,
        req: Request<pb::AuthEnableRequest>,
    ) -> Answer<pb::AuthEnableResponse> {
        let caller = caller(req.metadata());
        if self.bridge.is_some() {
            self.store.read_as(&caller, |j| j.root(), |_| Ok(()))?;
            // The others would not know the users and answer everybody.
            return Err(Status::unimplemented(EtcdError::AuthOfOneNode.to_string()));
        }
        self.store.auth_enable_as(&caller)?;
        let header = self.header(None);
        Ok(Response::new(pb::AuthEnableResponse { header }))
    }

    async fn auth_disable(
        &self,
        req: Request<pb::AuthDisableRequest>,
    ) -> Answer<pb::AuthDisableResponse> {
        self.store.auth_disable_as(&caller(req.metadata()))?;
        let header = self.header(None);
        Ok(Response::new(pb::AuthDisableResponse { header }))
    }

    async fn auth_status(
        &self,
        req: Request<pb::AuthStatusRequest>,
    ) -> Answer<pb::AuthStatusResponse> {
        // Also for those who have not signed in; a token has to be a good one.
        let caller = caller(req.metadata());
        self.store.read_as(&caller, |_| Ok(()), |_| Ok(()))?;
        Ok(Response::new(pb::AuthStatusResponse {
            header: self.header(None),
            enabled: self.store.auth_is_enabled(),
            auth_revision: self.store.auth_revision(),
        }))
    }

    async fn authenticate(
        &self,
        req: Request<pb::AuthenticateRequest>,
    ) -> Answer<pb::AuthenticateResponse> {
        let pb::AuthenticateRequest { name, password } = req.into_inner();
        let ask = AuthenticateRequest {
            name: name.clone(),
            password,
        };
        let sign_in = move |store: &KvStore| store.authenticate(&ask);
        let signed_in = self.store.clone().with_password(&name, sign_in).await?;
        Ok(Response::new(pb::AuthenticateResponse {
            header: self.header(None),
            token: signed_in.token,
        }))
    }

    async fn user_add(
        &self,
        req: Request<pb::AuthUserAddRequest>,
    ) -> Answer<pb::AuthUserAddResponse> {
        let caller = caller(req.metadata());
        let req = req.into_inner();
        if req.options.is_some_and(|options| options.no_password) {
            self.store
                .user_add_without_password_as(&caller, &req.name)?;
        } else {
            let add = AuthUserAddRequest {
                name: req.name.clone(),
                password: password(req.password, &req.hashed_password)?,
            };
            let add = move |store: &KvStore| store.user_add_as(&caller, &add);
            self.store.clone().with_password(&req.name, add).await?;
        }
        let header = self.header(None);
        Ok(Response::new(pb::AuthUserAddResponse { header }))
    }

    async fn user_get(
        &self,
        req: Request<pb::AuthUserGetRequest>,
    ) -> Answer<pb::AuthUserGetResponse> {
        let caller = caller(req.metadata());
        let name = req.into_inner().name;
        let user = self
            .store
            .user_get_as(&caller, &AuthUserGetRequest { name })?;
        Ok(Response::new(pb::AuthUserGetResponse {
            header: self.header(None),
            roles: user.roles,
        }))
    }

    async fn user_list(
        &self,
        req: Request<pb::AuthUserListRequest>,
    ) -> Answer<pb::AuthUserListResponse> {
        let users = self.store.user_list_as(&caller(req.metadata()))?.users;
        let header = self.header(None);
        Ok(Response::new(pb::AuthUserListResponse { header, users }))
    }

    async fn user_delete(
        &self,
        req: Request<pb::AuthUserDeleteRequest>,
    ) -> Answer<pb::AuthUserDeleteResponse> {
        let caller = caller(req.metadata());
        let name = req.into_inner().name;
        self.store
            .user_delete_as(&caller, &AuthUserDeleteRequest { name })?;
        let header = self.header(None);
        Ok(Response::new(pb::AuthUserDeleteResponse { header }))
    }

    async fn user_change_password(
        &self,
        req: Request<pb::AuthUserChangePasswordRequest>,
    ) -> Answer<pb::AuthUserChangePasswordResponse> {
        let caller = caller(req.metadata());
        let req = req.into_inner();
        let change = AuthUserChangePasswordRequest {
            name: req.name.clone(),
            password: password(req.password, &req.hashed_password)?,
        };
        let change = move |store: &KvStore| store.user_change_password_as(&caller, &change);
        self.store.clone().with_password(&req.name, change).await?;
        let header = self.header(None);
        Ok(Response::new(pb::AuthUserChangePasswordResponse { header }))
    }

    async fn user_grant_role(
        &self,
        req: Request<pb::AuthUserGrantRoleRequest>,
    ) -> Answer<pb::AuthUserGrantRoleResponse> {
        let caller = caller(req.metadata());
        let pb::AuthUserGrantRoleRequest { user, role } = req.into_inner();
        self.store
            .user_grant_role_as(&caller, &AuthUserGrantRoleRequest { user, role })?;
        let header = self.header(None);
        Ok(Response::new(pb::AuthUserGrantRoleResponse { header }))
    }

    async fn user_revoke_role(
        &self,
        req: Request<pb::AuthUserRevokeRoleRequest>,
    ) -> Answer<pb::AuthUserRevokeRoleResponse> {
        let caller = caller(req.metadata());
        let pb::AuthUserRevokeRoleRequest { name, role } = req.into_inner();
        self.store
            .user_revoke_role_as(&caller, &AuthUserRevokeRoleRequest { name, role })?;
        let header = self.header(None);
        Ok(Response::new(pb::AuthUserRevokeRoleResponse { header }))
    }

    async fn role_add(
        &self,
        req: Request<pb::AuthRoleAddRequest>,
    ) -> Answer<pb::AuthRoleAddResponse> {
        let caller = caller(req.metadata());
        let name = req.into_inner().name;
        self.store
            .role_add_as(&caller, &AuthRoleAddRequest { name })?;
        let header = self.header(None);
        Ok(Response::new(pb::AuthRoleAddResponse { header }))
    }

    async fn role_get(
        &self,
        req: Request<pb::AuthRoleGetRequest>,
    ) -> Answer<pb::AuthRoleGetResponse> {
        let caller = caller(req.metadata());
        let role = req.into_inner().role;
        let role = self
            .store
            .role_get_as(&caller, &AuthRoleGetRequest { role })?;
        Ok(Response::new(pb::AuthRoleGetResponse {
            header: self.header(None),
            perm: role.perm.into_iter().map(permission_of_etcd).collect(),
        }))
    }

    async fn role_list(
        &self,
        req: Request<pb::AuthRoleListRequest>,
    ) -> Answer<pb::AuthRoleListResponse> {
        let roles = self.store.role_list_as(&caller(req.metadata()))?.roles;
        let header = self.header(None);
        Ok(Response::new(pb::AuthRoleListResponse { header, roles }))
    }

    async fn role_delete(
        &self,
        req: Request<pb::AuthRoleDeleteRequest>,
    ) -> Answer<pb::AuthRoleDeleteResponse> {
        let caller = caller(req.metadata());
        let role = req.into_inner().role;
        self.store
            .role_delete_as(&caller, &AuthRoleDeleteRequest { role })?;
        let header = self.header(None);
        Ok(Response::new(pb::AuthRoleDeleteResponse { header }))
    }

    async fn role_grant_permission(
        &self,
        req: Request<pb::AuthRoleGrantPermissionRequest>,
    ) -> Answer<pb::AuthRoleGrantPermissionResponse> {
        let caller = caller(req.metadata());
        let pb::AuthRoleGrantPermissionRequest { name, perm } = req.into_inner();
        // `ErrPermissionNotGiven`.
        let perm =
            perm.ok_or_else(|| Status::invalid_argument("etcdserver: permission not given"))?;
        let perm = permission(perm);
        self.store
            .role_grant_permission_as(&caller, &AuthRoleGrantPermissionRequest { name, perm })?;
        let header = self.header(None);
        Ok(Response::new(pb::AuthRoleGrantPermissionResponse {
            header,
        }))
    }

    async fn role_revoke_permission(
        &self,
        req: Request<pb::AuthRoleRevokePermissionRequest>,
    ) -> Answer<pb::AuthRoleRevokePermissionResponse> {
        let caller = caller(req.metadata());
        let req = req.into_inner();
        let end = Some(req.range_end).filter(|end| !end.is_empty());
        let revoke = AuthRoleRevokePermissionRequest {
            role: req.role,
            key: Bytes(req.key),
            range_end: end.map(Bytes),
        };
        self.store.role_revoke_permission_as(&caller, &revoke)?;
        let header = self.header(None);
        Ok(Response::new(pb::AuthRoleRevokePermissionResponse {
            header,
        }))
    }
}
