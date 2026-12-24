// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! S3/MinIO compatible object storage implementation.

pub mod access;
pub mod encryption;
pub mod lifecycle;
pub mod notification;
pub mod policy;
pub mod presigned;
pub mod routes;
pub mod sigv4;
pub mod store;
pub mod types;
pub mod xml;

pub use access::{ACCESS_KEY, Admitted};
pub use routes::s3_router;
pub use store::ObjectStore;
pub use types::S3Event;
