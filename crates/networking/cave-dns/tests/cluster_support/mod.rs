// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Apiservers for tests: a small one that is part of the tests and the real
//! one of Kubernetes. `cave-kube-proxy` uses this folder as well.
#![allow(dead_code)]

pub mod programs;
pub mod real;
pub mod small;

use k8s_openapi::api::core::v1::{Namespace, Service};
use k8s_openapi::api::discovery::v1::EndpointSlice;
use kube::api::{Api, DeleteParams, PostParams};
use kube::core::NamespaceResourceScope;
use serde_json::{Value, json};
use std::fmt::Debug;
use std::time::{Duration, Instant};

/// rustls wants to know which cryptography to use before the first client.
pub fn choose_cryptography() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

/// Creates the object, or replaces the one of that name.
async fn put<K>(client: &kube::Client, namespace: &str, object: Value) -> K
where
    K: kube::Resource<Scope = NamespaceResourceScope, DynamicType = ()>
        + Clone
        + Debug
        + serde::Serialize
        + serde::de::DeserializeOwned,
{
    let api: Api<K> = Api::namespaced(client.clone(), namespace);
    let mut object: K = serde_json::from_value(object).expect("a valid object");
    let name = object.meta().name.clone().expect("a name");
    let params = PostParams::default();
    match api.get_opt(&name).await.expect("get") {
        Some(old) => {
            object.meta_mut().resource_version = old.meta().resource_version.clone();
            api.replace(&name, &params, &object).await.expect("replace")
        }
        None => api.create(&params, &object).await.expect("create"),
    }
}

pub async fn put_namespace(client: &kube::Client, name: &str) {
    let api: Api<Namespace> = Api::all(client.clone());
    if api.get_opt(name).await.expect("get").is_none() {
        let object = serde_json::from_value(json!({ "metadata": { "name": name } })).unwrap();
        api.create(&PostParams::default(), &object)
            .await
            .expect("create a namespace");
    }
}

pub async fn put_service(
    client: &kube::Client,
    namespace: &str,
    name: &str,
    spec: Value,
) -> Service {
    let object = json!({ "metadata": { "name": name }, "spec": spec });
    put(client, namespace, object).await
}

/// `status.loadBalancer.ingress`, as a load balancer writes it.
pub async fn put_ingress(client: &kube::Client, namespace: &str, name: &str, ingress: Value) {
    let api: Api<Service> = Api::namespaced(client.clone(), namespace);
    let mut service = api.get(name).await.expect("get");
    service.status = serde_json::from_value(json!({ "loadBalancer": { "ingress": ingress } })).ok();
    api.replace_status(name, &PostParams::default(), &service)
        .await
        .expect("replace the status");
}

/// The slice `<service>-<suffix>` of a service.
pub async fn put_slice(
    client: &kube::Client,
    namespace: &str,
    service: &str,
    suffix: &str,
    address_type: &str,
    ports: Value,
    endpoints: Value,
) {
    let object = json!({
        "metadata": {
            "name": format!("{service}-{suffix}"),
            "labels": { "kubernetes.io/service-name": service },
        },
        "addressType": address_type,
        "ports": ports,
        "endpoints": endpoints,
    });
    let _: EndpointSlice = put(client, namespace, object).await;
}

pub async fn delete<K>(client: &kube::Client, namespace: &str, name: &str)
where
    K: kube::Resource<Scope = NamespaceResourceScope, DynamicType = ()>
        + Clone
        + Debug
        + serde::de::DeserializeOwned,
{
    let api: Api<K> = Api::namespaced(client.clone(), namespace);
    api.delete(name, &DeleteParams::default())
        .await
        .expect("delete");
}

/// Asks again and again until the answer is right or the time is over.
/// Returns how long it took.
pub async fn within<F, Fut>(limit: Duration, what: &str, mut check: F) -> Duration
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<(), String>>,
{
    let start = Instant::now();
    loop {
        let result = check().await;
        let took = start.elapsed();
        match result {
            Ok(()) => return took,
            Err(e) if took > limit => panic!("{what}: not after {took:?}: {e}"),
            Err(_) => tokio::time::sleep(Duration::from_millis(10)).await,
        }
    }
}
