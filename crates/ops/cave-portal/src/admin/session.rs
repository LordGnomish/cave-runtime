// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Who a page of the portal is for.
//!
//! It is what the token of the request says: the server has put its claims
//! into the extensions. A handler that takes a [`Session`] does not run
//! without one.
//!
//! `tenant_id` in the address is which tenant the page is about. Only the
//! administrator of the platform has a choice there. The administrator of a
//! tenant gets the tenant of the token.

use super::permission::{Permission, Persona, RequestCtx};
use super::render;
use super::types::TenantId;
use axum::extract::{FromRequestParts, Query};
use axum::http::{StatusCode, request::Parts};
use axum::response::{Html, IntoResponse, Response};
use cave_auth::jwt_middleware::JwtClaims;
use serde::Deserialize;

/// The context of a request, from its session.
pub struct Session(pub RequestCtx);

#[derive(Deserialize)]
struct Address {
    tenant_id: Option<String>,
}

impl<S: Send + Sync> FromRequestParts<S> for Session {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Response> {
        let Some(claims) = parts.extensions.get::<JwtClaims>() else {
            return Err(refuse(StatusCode::UNAUTHORIZED, "nobody is signed in"));
        };
        let asked = Query::<Address>::try_from_uri(&parts.uri)
            .map_err(IntoResponse::into_response)?
            .0
            .tenant_id
            .filter(|tenant| !tenant.is_empty());
        context(claims, asked.as_deref()).map(Self)
    }
}

/// What somebody with `claims` may do on a page about the tenant `asked`.
fn context(claims: &JwtClaims, asked: Option<&str>) -> Result<RequestCtx, Response> {
    let persona = Persona::from_roles(&claims.roles);
    let read = |tenant: &str| {
        let wrong = |e| refuse(StatusCode::BAD_REQUEST, &format!("tenant_id: {e}"));
        TenantId::new(tenant).map_err(wrong)
    };
    let tenant = match (persona, &claims.tenant_id) {
        (Persona::PlatformAdmin, _) => asked.map_or_else(|| Ok(TenantId::system()), read)?,
        (Persona::TenantAdmin, Some(own)) if own == TenantId::system().as_str() => {
            return Err(refuse(
                StatusCode::FORBIDDEN,
                "this name is for the platform, and no tenant can have it",
            ));
        }
        (Persona::TenantAdmin, Some(own)) if asked.is_none_or(|asked| asked == own) => read(own)?,
        (Persona::TenantAdmin, Some(_)) => {
            return Err(refuse(
                StatusCode::FORBIDDEN,
                "the page is about another tenant than the session",
            ));
        }
        (Persona::TenantAdmin, None) => {
            return Err(refuse(
                StatusCode::FORBIDDEN,
                "the token does not say for which tenant it is",
            ));
        }
        (Persona::Anonymous, _) => {
            return Err(refuse(
                StatusCode::FORBIDDEN,
                "the pages are for the administrator of the platform or of a tenant",
            ));
        }
    };
    let may = |permission: &Permission| persona.is_platform() || !is_for_the_platform(*permission);
    Ok(RequestCtx {
        principal: claims.sub.clone(),
        tenant_grants: [tenant.as_str().to_owned()].into(),
        tenant,
        has_webauthn: true,
        permissions: ALL.iter().copied().filter(may).collect(),
        persona,
    })
}

/// The context for a page about whoever is signed in, with any role or none.
/// Nothing is granted with it.
pub fn of_whoever_is_signed_in(claims: &JwtClaims) -> RequestCtx {
    let own = claims.tenant_id.as_deref().map(TenantId::new);
    let tenant = own.and_then(Result::ok).unwrap_or_else(TenantId::system);
    RequestCtx {
        principal: claims.sub.clone(),
        tenant_grants: [tenant.as_str().to_owned()].into(),
        tenant,
        has_webauthn: false,
        permissions: Default::default(),
        persona: Persona::from_roles(&claims.roles),
    }
}

/// What is about the platform as a whole, and not about one tenant.
fn is_for_the_platform(permission: Permission) -> bool {
    matches!(
        permission,
        Permission::AdminComplianceView
            | Permission::AdminComplianceRefresh
            | Permission::AuditRead
            | Permission::AuditWrite
            | Permission::ClusterLiveRead
            | Permission::ContributionsRead
            | Permission::UpstreamRead
    )
}

fn refuse(status: StatusCode, why: &str) -> Response {
    (status, Html(render::permission_denied(why))).into_response()
}

const ALL: &[Permission] = &[
    Permission::DashboardRead,
    Permission::EtcdRead,
    Permission::EtcdWatch,
    Permission::CriRead,
    Permission::CriExec,
    Permission::ApiserverRead,
    Permission::IamRead,
    Permission::IamWrite,
    Permission::MeshRead,
    Permission::MeshWrite,
    Permission::PgRead,
    Permission::PgQuery,
    Permission::VaultRead,
    Permission::ContributionsRead,
    Permission::KedaRead,
    Permission::KedaWrite,
    Permission::SchedulerRead,
    Permission::SchedulerWrite,
    Permission::ControllerManagerRead,
    Permission::KubeletRead,
    Permission::KubeletExec,
    Permission::CloudControllerRead,
    Permission::KamajiRead,
    Permission::KamajiWrite,
    Permission::NetRead,
    Permission::NetWrite,
    Permission::RdbmsRead,
    Permission::RdbmsQuery,
    Permission::DocdbRead,
    Permission::DocdbQuery,
    Permission::CacheRead,
    Permission::CacheWrite,
    Permission::RdbmsOperatorRead,
    Permission::RdbmsOperatorFailover,
    Permission::RdbmsOperatorBackup,
    Permission::LakehouseRead,
    Permission::LakehouseSnapshot,
    Permission::StreamsRead,
    Permission::StreamsAdmin,
    Permission::AdminComplianceView,
    Permission::AdminComplianceRefresh,
    Permission::PolicyRead,
    Permission::PolicyWrite,
    Permission::ArtifactsRead,
    Permission::AlertsRead,
    Permission::AlertsAck,
    Permission::BackupRead,
    Permission::BackupTrigger,
    Permission::IncidentsRead,
    Permission::IncidentsWrite,
    Permission::VulnsRead,
    Permission::WorkflowsRead,
    Permission::ChaosRead,
    Permission::ChaosTrigger,
    Permission::SloRead,
    Permission::AiObsRead,
    Permission::ChatRead,
    Permission::CostRead,
    Permission::DastRead,
    Permission::DevlakeRead,
    Permission::ForensicsRead,
    Permission::GatewayRead,
    Permission::InfraRead,
    Permission::PamRead,
    Permission::SbomRead,
    Permission::ScanRead,
    Permission::SecretsBrowserRead,
    Permission::UptimeRead,
    Permission::ClusterRead,
    Permission::KubeProxyRead,
    Permission::StoreRead,
    Permission::MetricsRead,
    Permission::TraceRead,
    Permission::AuthSessionsRead,
    Permission::DashboardRead2,
    Permission::DnsRead,
    Permission::LogsRead,
    Permission::SecurityRead,
    Permission::HaRead,
    Permission::ErpRead,
    Permission::DeployRead,
    Permission::PipelinesRead,
    Permission::RolloutsRead,
    Permission::KnativeRead,
    Permission::LlmGatewayRead,
    Permission::LocalLlmRead,
    Permission::TrackerRead,
    Permission::UpstreamRead,
    Permission::ContainerScanRead,
    Permission::AdmissionRead,
    Permission::CdcRead,
    Permission::CertsRead,
    Permission::CrmRead,
    Permission::CrossplaneRead,
    Permission::GitopsRead,
    Permission::KarpenterRead,
    Permission::KubevirtRead,
    Permission::LedgerRead,
    Permission::OncallRead,
    Permission::SearchRead,
    Permission::KedaScaledObjectRead,
    Permission::KedaScaledObjectWrite,
    Permission::KedaScaledJobRead,
    Permission::KedaScaledJobWrite,
    Permission::KedaTriggerAuthRead,
    Permission::KedaTriggerAuthWrite,
    Permission::KedaScalerCatalog,
    Permission::KedaMetricsRead,
    // 2026-05-11 batch I: upstream-UI parity pages.
    Permission::GrafanaRead,
    Permission::PrometheusRead,
    Permission::LokiRead,
    Permission::K8sDashboardRead,
    Permission::KialiRead,
    // 2026-05-13 realtime + power-user batch.
    Permission::EventsSubscribe,
    Permission::AuditRead,
    Permission::AuditWrite,
    Permission::OnboardRead,
    Permission::OnboardWrite,
    Permission::GlobalSearchRead,
    Permission::QuickActionTrigger,
    Permission::ClusterLiveRead,
    Permission::BulkOpsSubmit,
    // 2026-05-13 P1 scratch pages.
    Permission::IcebergRead,
    Permission::MlflowRead,
    Permission::LiteLlmRead,
];

#[cfg(test)]
mod tests {
    use super::*;

    /// What belongs to no tenant is under this name.
    #[test]
    fn no_tenant_has_the_name_of_the_platform() {
        let of = |role: &str, tenant: &str| -> JwtClaims {
            serde_json::from_value(serde_json::json!({
                "sub": "somebody", "email": "", "roles": [role],
                "tenant_id": tenant, "exp": 4_102_444_800_u64,
            }))
            .unwrap()
        };
        let refused = context(&of("tenant_admin", "system"), None).unwrap_err();
        assert_eq!(refused.status(), StatusCode::FORBIDDEN);
        let own = context(&of("tenant_admin", "acme"), None).unwrap();
        assert_eq!(own.tenant.as_str(), "acme");
        let platform = context(&of("platform_admin", "system"), None).unwrap();
        assert_eq!(platform.tenant, TenantId::system());
    }
}
