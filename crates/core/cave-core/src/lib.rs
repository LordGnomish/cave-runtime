// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! CAVE Core — shared types, configuration, and utilities for the Unified Runtime.
//!
//! This crate defines the foundational types used across all CAVE modules:
//! - **Profile system** (Principle 3): 7 deployment profiles (3 envs × 2 providers + local)
//! - **Tenant model** (Principle 8): Three-tier isolation (soft/hard/dedicated)
//! - **Identity types** (ADR-129): Canonical `cave_uid` user identity
//! - **Error types**: Unified error handling with HTTP status codes
//! - **Secret keys**: from the environment, or made at the first start, in files
//!   that only their owner reads
//! - **Configuration**: YAML-based runtime config with profile-aware defaults

pub mod config;
pub mod data_dir;
pub mod error;
pub mod labels;
#[cfg(feature = "http")]
pub mod not_there;
#[cfg(unix)]
pub mod private_file;
pub mod profile;
pub mod secret_key;
#[cfg(unix)]
pub mod temporary_folder;
pub mod tenant;
#[cfg(feature = "tls")]
pub mod tls;
pub mod types;
pub mod wal;

pub use labels::Labels;

pub use config::CaveConfig;
pub use error::{CaveError, CaveResult};
pub use profile::{
    DatabaseBackend, DeploymentProfile, Environment, ProfileConfig, ProfileModules,
    ProfileResources, Provider,
};
pub use tenant::{
    DataClassification, Tenant, TenantEnvironment, TenantRateLimits, TenantState, TenantTier,
    WorkloadCriticality,
};
