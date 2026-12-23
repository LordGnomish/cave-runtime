// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What a control loop needs between itself and the apiserver. The scheduler
//! and the controller manager both stand on it.
//!
//! * [`informer`]: a local copy of a resource, kept by list and watch, that
//!   also knows the writes of this program before the watch brings them.
//! * [`queue`]: the work queue of `client-go`: a key is in it once and is
//!   never worked on twice at the same time.
//! * [`leader`] and [`gate`]: the election with a Lease, and the gate in front
//!   of every write that closes when the lease is lost.
//! * [`events`]: Events, counted instead of repeated.
//! * [`quantity`] and [`selector`]: the arithmetic of quantities and the
//!   matching of labels, nodes and taints.

pub mod events;
pub mod gate;
pub mod informer;
pub mod leader;
pub mod quantity;
pub mod queue;
pub mod selector;

use k8s_openapi::jiff::Timestamp;

/// The time now.
pub fn now() -> k8s_openapi::apimachinery::pkg::apis::meta::v1::Time {
    k8s_openapi::apimachinery::pkg::apis::meta::v1::Time(
        Timestamp::from_second(Timestamp::now().as_second()).unwrap_or(Timestamp::UNIX_EPOCH),
    )
}

/// The HTTP code of an answer of the apiserver, if it was one.
pub fn code(e: &kube::Error) -> Option<u16> {
    match e {
        kube::Error::Api(s) => Some(s.code),
        _ => None,
    }
}

/// The object is not there.
pub fn is_not_found(e: &kube::Error) -> bool {
    code(e) == Some(404)
}

/// Somebody else changed the object first.
pub fn is_conflict(e: &kube::Error) -> bool {
    matches!(e, kube::Error::Api(s) if s.code == 409 && s.reason != "AlreadyExists")
}

/// An object of this name is there already.
pub fn is_already_exists(e: &kube::Error) -> bool {
    matches!(e, kube::Error::Api(s) if s.code == 409 && s.reason == "AlreadyExists")
}

/// The namespace is going and takes nothing new.
pub fn is_namespace_terminating(e: &kube::Error) -> bool {
    matches!(e, kube::Error::Api(s) if s.code == 403
    && (s.message.contains("because it is being terminated")
        || s.details.as_ref().is_some_and(|d| {
            d.causes.iter().any(|c| c.reason == "NamespaceTerminating")
        })))
}
