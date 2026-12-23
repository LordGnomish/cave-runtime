// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! cave-scheduler — Pod scheduler.
//!
//! [`run`] is the scheduler that works with an apiserver, on the types of
//! `k8s-openapi`; [`client`] is the layer between it and the server. The other
//! modules decide on types of their own, nothing in [`run`] uses them:
//!
//! Architecture: kube-scheduler v1.31 framework parity. Pods flow through 13
//! extension points: QueueSort → PreEnqueue → PreFilter → Filter → PostFilter
//! → PreScore → Score → NormalizeScore → Reserve → Permit → PreBind → Bind →
//! PostBind. Each step is implemented as one or more plugins; profiles
//! configure which plugins are enabled per scheduler name.

pub mod bind;
// sweep-001 — assume/finish/forget cache (mirrors pkg/scheduler/internal/cache).
pub mod cache;
pub mod client;
pub mod cycle_state;
pub mod default_preemption;
pub mod dra;
pub mod dra_scheduler;
pub mod events;
pub mod extender;
pub mod extension_points;
pub mod framework;
pub mod gates;
pub mod interpodaffinity_scoring;
pub mod models;
pub mod noderesources;
pub mod plugins;
pub mod preempt;
pub mod priority_queue;
pub mod priority_sort;
pub mod profiles;
pub mod routes;
pub mod run;
pub mod scheduler;
pub mod topology;
pub mod volume;
pub mod volumezone_plugin;

use scheduler::SchedulerState;
use std::sync::Arc;

pub fn new_state() -> Arc<SchedulerState> {
    Arc::new(SchedulerState::new())
}

pub fn router(state: Arc<SchedulerState>) -> axum::Router {
    routes::create_router(state)
}
