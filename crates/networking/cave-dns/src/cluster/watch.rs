// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Keeps the names up to date with the apiserver.

use super::names::{Names, Tracked};
use futures::StreamExt;
use k8s_openapi::api::core::v1::{Namespace, Service};
use k8s_openapi::api::discovery::v1::EndpointSlice;
use k8s_openapi::api::rbac::v1::PolicyRule;
use kube::Api;
use kube::runtime::watcher::{self, Event, watcher};
use std::fmt::Debug;
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;
use tokio::task::JoinSet;
use tracing::{info, warn};

pub(super) type Shared = Arc<RwLock<Names>>;

/// The longest time between two tries to reach the apiserver.
const LONGEST_PAUSE: Duration = Duration::from_secs(5);

/// What the client has to be allowed: to read these objects in all
/// namespaces.
pub fn rights() -> Vec<PolicyRule> {
    let rule = |group: &str, resources: &[&str]| PolicyRule {
        api_groups: Some(vec![group.into()]),
        resources: Some(resources.iter().map(|r| (*r).into()).collect()),
        verbs: vec!["list".into(), "watch".into()],
        ..Default::default()
    };
    vec![
        rule("", &["namespaces", "services"]),
        rule("discovery.k8s.io", &["endpointslices"]),
    ]
}

pub(super) fn follow_all(tasks: &mut JoinSet<()>, client: &kube::Client, names: &Shared) {
    tasks.spawn(follow::<Namespace>(client.clone(), Arc::clone(names)));
    tasks.spawn(follow::<Service>(client.clone(), Arc::clone(names)));
    tasks.spawn(follow::<EndpointSlice>(client.clone(), Arc::clone(names)));
}

async fn follow<K>(client: kube::Client, names: Shared)
where
    K: Tracked
        + kube::Resource<DynamicType = ()>
        + Clone
        + Debug
        + serde::de::DeserializeOwned
        + Send
        + 'static,
{
    let kind = K::kind(&());
    let mut events = watcher(Api::<K>::all(client), watcher::Config::default()).boxed();
    let names = || names.write().unwrap_or_else(PoisonError::into_inner);
    let mut all = Vec::new();
    let mut pause = Duration::from_millis(100);
    let mut away = false;
    while let Some(event) = events.next().await {
        match event {
            Ok(event) => {
                if std::mem::take(&mut away) {
                    info!(%kind, "the apiserver answers again");
                }
                pause = Duration::from_millis(100);
                match event {
                    Event::Init => all.clear(),
                    Event::InitApply(object) => all.push(object),
                    Event::InitDone => {
                        let all = std::mem::take(&mut all);
                        info!(%kind, count = all.len(), "all objects are known");
                        names().replace(all);
                    }
                    Event::Apply(object) => object.put(&mut names()),
                    Event::Delete(object) => K::remove(&mut names(), &object.key()),
                }
            }
            Err(error) => {
                if !std::mem::replace(&mut away, true) {
                    warn!(%kind, %error, "cannot watch; going on with what is known");
                }
                tokio::time::sleep(pause).await;
                pause = (pause * 2).min(LONGEST_PAUSE);
            }
        }
    }
}
