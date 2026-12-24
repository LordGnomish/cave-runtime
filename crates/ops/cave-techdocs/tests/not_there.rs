// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Requests that cave-techdocs does not carry out yet say so.

use cave_core::not_there::testing::all_say_not_there;
use cave_techdocs::{TechDocsState, create_router, publisher::local::LocalPublisher};
use std::sync::Arc;

#[tokio::test]
async fn nothing_is_built_and_the_catalogue_is_not_asked() {
    let folder = tempfile::tempdir().unwrap();
    let state = TechDocsState {
        publisher: Arc::new(LocalPublisher::new(folder.path())),
    };
    all_say_not_there(
        create_router(Arc::new(state)),
        "
        POST /api/techdocs/sync/default/Component/my-service
        GET /api/techdocs/metadata/entity/default/Component/my-service
        ",
    )
    .await;
}
