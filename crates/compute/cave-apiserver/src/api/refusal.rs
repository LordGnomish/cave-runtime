// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What the server says when it does not do what was asked: a `Status`, with
//! the codes, reasons and messages of Kubernetes (`staging/src/k8s.io/
//! apimachinery/pkg/api/errors/errors.go`, v1.34.0, Apache-2.0).

use super::kinds::Kind;
use super::managed_fields::{conflict_message, Conflict, Refused};
use super::validate::Errors;
use crate::error::ApiError;
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Map, Value};

#[derive(Debug, Clone)]
pub struct Refusal {
    pub code: StatusCode,
    reason: &'static str,
    message: String,
    details: Option<Value>,
}

/// `details` of a status about one object.
fn details(name: &str, group: &str, kind: &str, causes: Vec<Value>) -> Value {
    let mut details = Map::new();
    for (field, value) in [("name", name), ("group", group), ("kind", kind)] {
        if !value.is_empty() {
            details.insert(field.into(), value.into());
        }
    }
    if !causes.is_empty() {
        details.insert("causes".into(), causes.into());
    }
    Value::Object(details)
}

impl Refusal {
    fn new(code: StatusCode, reason: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            reason,
            message: message.into(),
            details: None,
        }
    }

    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "BadRequest", message)
    }

    /// Something in the server went wrong, or a request is refused where
    /// Kubernetes has no better code for it.
    pub fn internal(message: impl Into<String>) -> Self {
        let mut refusal = Self::new(StatusCode::INTERNAL_SERVER_ERROR, "", message);
        refusal.details = None;
        refusal
    }

    pub fn no_such_path() -> Self {
        Self {
            details: Some(json!({})),
            ..Self::new(
                StatusCode::NOT_FOUND,
                "NotFound",
                "the server could not find the requested resource",
            )
        }
    }

    pub fn method_not_allowed() -> Self {
        Self {
            details: Some(json!({})),
            ..Self::new(
                StatusCode::METHOD_NOT_ALLOWED,
                "MethodNotAllowed",
                "the server does not allow this method on the requested resource",
            )
        }
    }

    pub fn unsupported_body(accepted: &str) -> Self {
        Self::new(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "UnsupportedMediaType",
            format!(
                "the body of the request was in an unknown format - accepted media types include: \
                 {accepted}"
            ),
        )
    }

    pub fn not_acceptable(accepted: &str) -> Self {
        Self::new(
            StatusCode::NOT_ACCEPTABLE,
            "NotAcceptable",
            format!("only the following media types are accepted: {accepted}"),
        )
    }

    pub fn too_large() -> Self {
        Self::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "RequestEntityTooLarge",
            "the request is too large",
        )
    }

    /// The object that a request would make has `size` bytes.
    pub fn too_large_object(size: usize, limit: usize) -> Self {
        Self::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "RequestEntityTooLarge",
            format!("the object would have {size} bytes as JSON, the limit is {limit}"),
        )
    }

    /// Whether it says that there is an object with this name.
    pub fn already_exists(&self) -> bool {
        self.reason == "AlreadyExists"
    }

    /// As many requests are waiting as there may (`--max-requests-inflight`).
    pub fn too_many_requests() -> Self {
        Self {
            details: Some(json!({ "retryAfterSeconds": 1 })),
            ..Self::new(
                StatusCode::TOO_MANY_REQUESTS,
                "TooManyRequests",
                "Too many requests, please try again later.",
            )
        }
    }

    /// A patch that cannot be applied to this object.
    pub fn patch_failed() -> Self {
        Self {
            details: Some(json!({})),
            ..Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "Invalid",
                "the server rejected our request due to an error in our request",
            )
        }
    }

    pub fn not_found(kind: &Kind, name: &str) -> Self {
        Self {
            details: Some(details(name, kind.group, kind.plural, Vec::new())),
            ..Self::new(
                StatusCode::NOT_FOUND,
                "NotFound",
                format!("{} {name:?} not found", kind.qualified_plural()),
            )
        }
    }

    pub fn conflict(kind: &Kind, name: &str, why: &str) -> Self {
        Self::conflict_on(kind.plural, kind.group, name, why)
    }

    pub fn conflict_on(resource: &str, group: &str, name: &str, why: &str) -> Self {
        let dot = if group.is_empty() { "" } else { "." };
        Self {
            details: Some(details(name, group, resource, Vec::new())),
            ..Self::new(
                StatusCode::CONFLICT,
                "Conflict",
                format!("Operation cannot be fulfilled on {resource}{dot}{group} {name:?}: {why}"),
            )
        }
    }

    pub fn forbidden(kind: &Kind, name: &str, why: &str) -> Self {
        Self {
            details: Some(details(name, kind.group, kind.plural, Vec::new())),
            ..Self::new(
                StatusCode::FORBIDDEN,
                "Forbidden",
                format!("{} {name:?} is forbidden: {why}", kind.qualified_plural()),
            )
        }
    }

    /// Nothing new in a namespace that is being deleted.
    pub fn namespace_terminating(kind: &Kind, name: &str, namespace: &str) -> Self {
        let why = format!(
            "unable to create new content in namespace {namespace} because it is being terminated"
        );
        let cause = json!({
            "reason": "NamespaceTerminating",
            "message": format!("namespace {namespace} is being terminated"),
            "field": "metadata.namespace",
        });
        Self {
            details: Some(details(name, kind.group, kind.plural, vec![cause])),
            ..Self::forbidden(kind, name, &why)
        }
    }

    /// The objects of a list, or the changes for a watch, are not known any
    /// more.
    pub fn expired(message: impl Into<String>) -> Self {
        Self::new(StatusCode::GONE, "Expired", message)
    }

    /// A pod that its disruption budget does not let go now. `why` is what the
    /// budget says, and `retry` after how many seconds to ask again.
    fn too_many_disruptions(why: String, retry: Option<u64>) -> Self {
        let mut details = json!({ "causes": [{ "reason": "DisruptionBudget", "message": why }] });
        if let Some(seconds) = retry {
            details["retryAfterSeconds"] = seconds.into();
        }
        Self {
            details: Some(details),
            ..Self::new(
                StatusCode::TOO_MANY_REQUESTS,
                "TooManyRequests",
                "Cannot evict pod as it would violate the pod's disruption budget.",
            )
        }
    }

    pub fn budget_is_processed(name: &str) -> Self {
        let why = format!("The disruption budget {name} is still being processed by the server.");
        Self::too_many_disruptions(why, Some(10))
    }

    pub fn budget_is_spent(name: &str, healthy: i64, desired: i64) -> Self {
        let why = format!(
            "The disruption budget {name} needs {desired} healthy pods and has {healthy} currently"
        );
        Self::too_many_disruptions(why, None)
    }

    pub fn too_large_version(asked: u64, current: u64) -> Self {
        Self {
            details: Some(json!({
                "causes": [{ "reason": "ResourceVersionTooLarge", "message": "Too large resource version" }],
                "retryAfterSeconds": 1,
            })),
            ..Self::new(
                StatusCode::GATEWAY_TIMEOUT,
                "Timeout",
                format!("Too large resource version: {asked}, current: {current}"),
            )
        }
    }

    pub fn invalid(kind: &Kind, name: &str, errors: Errors) -> Self {
        // An event is one of the core group, wherever it was sent to.
        let group = if kind.group == super::events::GROUP {
            ""
        } else {
            kind.group
        };
        Self::invalid_kind(kind.kind, group, name, errors)
    }

    pub fn invalid_kind(kind: &str, group: &str, name: &str, errors: Errors) -> Self {
        let causes = errors.0.iter().map(|error| {
            json!({ "reason": error.reason, "message": error.message, "field": error.field })
        });
        let causes: Vec<Value> = causes.collect();
        let mut messages: Vec<String> = errors
            .0
            .iter()
            .map(|error| format!("{}: {}", error.field, error.message))
            .collect();
        messages.dedup();
        let messages = match &messages[..] {
            [one] => one.clone(),
            all => format!("[{}]", all.join(", ")),
        };
        let dot = if group.is_empty() { "" } else { "." };
        Self {
            details: Some(details(name, group, kind, causes)),
            ..Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "Invalid",
                format!("{kind}{dot}{group} {name:?} is invalid: {messages}"),
            )
        }
    }

    fn apply_conflicts(conflicts: &[Conflict]) -> Self {
        let causes: Vec<Value> = conflicts
            .iter()
            .map(|conflict| {
                json!({
                    "reason": "FieldManagerConflict",
                    "message": format!("conflict with {}", conflict.manager),
                    "field": conflict.field,
                })
            })
            .collect();
        Self {
            details: Some(json!({ "causes": causes })),
            ..Self::new(
                StatusCode::CONFLICT,
                "Conflict",
                conflict_message(conflicts),
            )
        }
    }

    /// Why an apply did nothing. `object` is `namespace/name`.
    pub fn apply(refused: Refused, kind: &Kind, object: &str) -> Self {
        match refused {
            Refused::Conflicts(conflicts) => Self::apply_conflicts(&conflicts),
            Refused::Wrong(errors) => {
                let errors = match &errors[..] {
                    [one] => one.clone(),
                    all => format!("errors:\n  {}", all.join("\n  ")),
                };
                Self::internal(format!(
                    "failed to create typed patch object ({object}; {}, Kind={}): {errors}",
                    kind.api_version(),
                    kind.kind
                ))
            }
        }
    }

    /// The error of the store about an object.
    pub fn from_store(error: ApiError, kind: &Kind, name: &str) -> Self {
        match error {
            ApiError::NotFound { .. } => Self::not_found(kind, name),
            ApiError::AlreadyExists { .. } => Self {
                details: Some(details(name, kind.group, kind.plural, Vec::new())),
                ..Self::new(
                    StatusCode::CONFLICT,
                    "AlreadyExists",
                    format!("{} {name:?} already exists", kind.qualified_plural()),
                )
            },
            ApiError::Conflict(why) => Self::conflict(kind, name, &why),
            ApiError::Forbidden(why) => Self::forbidden(kind, name, &why),
            ApiError::Invalid(why) => Self {
                details: Some(details(name, kind.group, kind.kind, Vec::new())),
                ..Self::new(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "Invalid",
                    format!("{} {name:?} is invalid: {why}", kind.qualified_kind()),
                )
            },
            ApiError::Internal(why) => Self {
                reason: "InternalError",
                ..Self::internal(format!("Internal error occurred: {why}"))
            },
        }
    }

    /// The `Status` object.
    pub fn status(&self) -> Value {
        let mut status = json!({
            "kind": "Status",
            "apiVersion": "v1",
            "metadata": {},
            "status": "Failure",
            "message": self.message,
            "code": self.code.as_u16(),
        });
        if !self.reason.is_empty() {
            status["reason"] = self.reason.into();
        }
        if let Some(details) = &self.details {
            status["details"] = details.clone();
        }
        status
    }
}

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        let mut response = (self.code, Json(self.status())).into_response();
        let retry = self.details.as_ref().map(|d| &d["retryAfterSeconds"]);
        if let Some(seconds) = retry.and_then(Value::as_u64) {
            response
                .headers_mut()
                .insert(header::RETRY_AFTER, seconds.into());
        }
        response
    }
}
