// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! An open vault that is asked the way a client asks it.
#![allow(dead_code)]

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Method, Request};
use cave_vault::VaultState;
use cave_vault::core::Policy;
use cave_vault::token::CreateTokenParams;
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::sync::Arc;
use tower::ServiceExt;

pub struct Vault {
    pub state: Arc<VaultState>,
    pub app: Router,
    pub root: String,
}

impl Vault {
    /// An initialised, open vault.
    pub async fn open() -> Self {
        let state = VaultState::new();
        let app = cave_vault::router(state.clone());
        let mut vault = Vault {
            state,
            app,
            root: String::new(),
        };
        let shares = json!({"secret_shares": 3, "secret_threshold": 2});
        let (status, made) = vault.ask("POST", "sys/init", "", shares).await;
        assert_eq!(status, 200);
        vault.root = made["data"]["root_token"].as_str().unwrap().to_owned();
        for share in made["data"]["keys"].as_array().unwrap().iter().take(2) {
            let status = vault.status("POST", "sys/unseal", "", json!({"key": share}));
            assert_eq!(status.await, 200);
        }
        vault
    }

    pub async fn ask_from(
        &self,
        from: Option<&str>,
        method: &str,
        path: &str,
        token: &str,
        body: Value,
    ) -> (u16, Value) {
        let mut request = Request::builder()
            .method(Method::from_bytes(method.as_bytes()).unwrap())
            .uri(format!("/v1/{path}"))
            .header("content-type", "application/json");
        if !token.is_empty() {
            request = request.header("x-vault-token", token);
        }
        if let Some(from) = from {
            let address: SocketAddr = from.parse().unwrap();
            request = request.extension(ConnectInfo(address));
        }
        let request = request.body(Body::from(body.to_string())).unwrap();
        let answer = self.app.clone().oneshot(request).await.unwrap();
        let status = answer.status().as_u16();
        let bytes = axum::body::to_bytes(answer.into_body(), usize::MAX)
            .await
            .unwrap();
        let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, body)
    }

    pub async fn ask(&self, method: &str, path: &str, token: &str, body: Value) -> (u16, Value) {
        self.ask_from(None, method, path, token, body).await
    }

    pub async fn status(&self, method: &str, path: &str, token: &str, body: Value) -> u16 {
        self.ask(method, path, token, body).await.0
    }

    /// Signs in with `userpass`.
    pub async fn sign_in(&self, user: &str, password: &str) -> (u16, Value) {
        let path = format!("auth/userpass/login/{user}");
        self.ask("POST", &path, "", json!({"password": password}))
            .await
    }

    /// A token whose only policy is `hcl`.
    pub async fn with_policy(&self, name: &str, hcl: &str) -> String {
        let policy = Policy::parse(name, hcl).unwrap();
        self.state.policy_store.write().await.put(policy);
        self.with_policies(&[name]).await
    }

    pub async fn with_policies(&self, names: &[&str]) -> String {
        self.token(CreateTokenParams {
            policies: Some(names.iter().map(|name| (*name).to_owned()).collect()),
            no_default_policy: Some(true),
            ..Default::default()
        })
        .await
    }

    pub async fn token(&self, params: CreateTokenParams) -> String {
        let mut tokens = self.state.token_store.write().await;
        tokens.create(&params, None).unwrap().id
    }
}
