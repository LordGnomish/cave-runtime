// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Manifests are written in YAML 1.1, where `0644` is a number in octal and
//! `yes` a boolean, and where one map can be merged into another.

use serde_json::{json, Value};

const DEPLOYMENT: &str = "\
apiVersion: apps/v1
kind: Deployment
metadata:
  name: web
spec:
  selector:
    matchLabels: &labels
      app: web
  template:
    metadata:
      labels:
        <<: *labels
        tier: front
    spec:
      hostNetwork: no
      containers:
      - name: web
        image: nginx
        volumeMounts:
        - { name: conf, mountPath: /etc/web, readOnly: yes }
      volumes:
      - name: conf
        configMap:
          name: conf
          defaultMode: 0640
";

/// In a text nothing changes.
const CONFIG: &str = "\
apiVersion: v1
kind: ConfigMap
metadata:
  name: conf
data:
  mode: \"0640\"
  on: \"yes\"
";

async fn send(method: &str, kind: &str, below: &str, body: &str) -> Value {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}{below}", listener.local_addr().unwrap());
    let app = cave_apiserver::router(cave_apiserver::new_state());
    tokio::spawn(async move { axum::serve(listener, app).await });
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let request = client.request(method.parse().unwrap(), url);
    let request = request.header("content-type", kind).body(body.to_string());
    let answer = request.send().await.unwrap();
    let code = answer.status();
    let answer: Value = answer.json().await.unwrap();
    assert_eq!(code, 201, "{answer}");
    answer
}

/// The object is the same whether it is created or applied.
async fn both(plural: &str, name: &str, body: &str) -> [Value; 2] {
    let one = format!("{plural}/{name}?fieldManager=test");
    [
        send("POST", "application/yaml", plural, body).await,
        send("PATCH", "application/apply-patch+yaml", &one, body).await,
    ]
}

#[tokio::test]
async fn numbers_and_booleans_have_the_forms_of_yaml_1_1() {
    let deployments = "/apis/apps/v1/namespaces/default/deployments";
    for answer in both(deployments, "web", DEPLOYMENT).await {
        let pod = &answer["spec"]["template"];
        assert_eq!(pod["spec"]["volumes"][0]["configMap"]["defaultMode"], 416);
        assert_eq!(
            pod["spec"]["containers"][0]["volumeMounts"][0]["readOnly"],
            true
        );
        assert_eq!(pod["spec"].get("hostNetwork"), None);
        assert_eq!(
            pod["metadata"]["labels"],
            json!({ "app": "web", "tier": "front" })
        );
    }
}

#[tokio::test]
async fn a_text_stays_as_it_is() {
    for answer in both("/api/v1/namespaces/default/configmaps", "conf", CONFIG).await {
        assert_eq!(answer["data"], json!({ "mode": "0640", "on": "yes" }));
    }
}
