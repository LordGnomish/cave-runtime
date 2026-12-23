// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! `cavectl apply`, `get`, `describe` and `delete` for the objects of
//! Kubernetes that the server has. `cavectl apiserver` has the same verbs.
//!
//! They do what `kubectl` does with them. Manifests are applied by the server
//! (server-side apply), which knows who has set which field.

pub mod describe;
pub mod kinds;
pub mod manifest;

use crate::client::{Format, HttpError};
use anyhow::{Context, Result, bail};
use clap::Args;
use kinds::{Kind, encode};
use manifest::Manifest;
use reqwest::{Method, RequestBuilder, StatusCode, header};
use serde_json::{Value, json};
use std::time::Duration;

/// How often `delete` looks whether an object is gone.
const LOOK_AGAIN: Duration = Duration::from_millis(500);

#[derive(Args, Debug)]
pub struct ApplyArgs {
    /// A file with objects in YAML or JSON, a directory with such files, or -
    /// for the standard input. Can be given more than once
    #[arg(long, short = 'f', required = true)]
    pub filename: Vec<String>,
    /// The namespace of the objects that name none
    #[arg(long, short = 'n')]
    pub namespace: Option<String>,
    /// Who sets the fields
    #[arg(long, default_value = "cavectl")]
    pub field_manager: String,
    /// Also set the fields that somebody else has set to another value
    #[arg(long)]
    pub force_conflicts: bool,
    /// Let the server check everything and keep nothing
    #[arg(long)]
    pub dry_run: bool,
}

#[derive(Args, Debug)]
pub struct GetArgs {
    /// Resource type: pods, nodes, namespaces, deployments, services, configmaps, secrets, ingresses, networkpolicies, jobs, cronjobs, daemonsets, statefulsets, replicasets, pvcs, pvs, storageclasses, serviceaccounts, roles, rolebindings, clusterroles, clusterrolebindings, resourcequotas, limitranges, events, endpoints
    pub resource: String,
    /// Resource name (omit to list)
    pub name: Option<String>,
    /// Namespace
    #[arg(long, short = 'n')]
    pub namespace: Option<String>,
    /// List the resources of every namespace
    #[arg(long, short = 'A', conflicts_with_all = ["name", "namespace"])]
    pub all_namespaces: bool,
    /// Only the objects with these labels, as in `app=web,tier!=back`
    #[arg(long, short = 'l', conflicts_with = "name")]
    pub selector: Option<String>,
    /// Show every column of the table
    #[arg(long)]
    pub wide: bool,
}

#[derive(Args, Debug)]
pub struct DescribeArgs {
    /// Resource type
    pub resource: String,
    /// Resource name
    pub name: String,
    /// Namespace
    #[arg(long, short = 'n')]
    pub namespace: Option<String>,
}

#[derive(Args, Debug)]
pub struct DeleteArgs {
    /// Resource type
    #[arg(required_unless_present = "filename", requires = "name")]
    pub resource: Option<String>,
    /// Resource name
    pub name: Option<String>,
    /// Delete the objects of a manifest: a file, a directory, or - for the
    /// standard input. Can be given more than once
    #[arg(long, short = 'f', conflicts_with_all = ["resource", "name"])]
    pub filename: Vec<String>,
    /// Namespace
    #[arg(long, short = 'n')]
    pub namespace: Option<String>,
    /// The seconds a pod has to end
    #[arg(long)]
    pub grace_period: Option<u32>,
    /// It is no error when an object is not there
    #[arg(long)]
    pub ignore_not_found: bool,
    /// Do not wait until the objects are gone
    #[arg(long)]
    pub no_wait: bool,
}

/// The API server, and how to show what it answers.
pub struct Kube {
    client: reqwest::Client,
    server: String,
    token: Option<String>,
    format: Format,
}

/// The rows, in columns with three spaces in between.
fn columns<const N: usize>(rows: &[[String; N]]) -> String {
    let rows: Vec<Vec<String>> = rows.iter().map(|row| row.to_vec()).collect();
    aligned(&rows)
}

fn aligned(rows: &[Vec<String>]) -> String {
    let mut widths: Vec<usize> = Vec::new();
    for row in rows {
        for (index, cell) in row.iter().enumerate() {
            let width = cell.chars().count();
            match widths.get_mut(index) {
                Some(widest) => *widest = width.max(*widest),
                None => widths.push(width),
            }
        }
    }
    let mut out = String::new();
    for row in rows {
        let cells: Vec<String> = row
            .iter()
            .zip(&widths)
            .map(|(cell, width)| format!("{cell:<width$}"))
            .collect();
        out.push_str(cells.join("   ").trim_end());
        out.push('\n');
    }
    out
}

/// Goes on after an object that failed, as `kubectl` does. The last error is
/// the one of the command, and the others go to standard error at once.
#[derive(Default)]
struct Failures(Option<anyhow::Error>);

impl Failures {
    fn add(&mut self, error: anyhow::Error) -> Result<()> {
        if error.downcast_ref::<HttpError>().is_none() {
            // Without an answer there will be none for the others.
            return Err(error);
        }
        if let Some(before) = self.0.replace(error) {
            eprintln!("error: {before:#}");
        }
        Ok(())
    }

    fn end(self) -> Result<()> {
        self.0.map_or(Ok(()), Err)
    }
}

impl Kube {
    pub fn new(server: String, token: Option<String>, format: Format) -> Self {
        Self {
            client: reqwest::Client::new(),
            server: server.trim_end_matches('/').into(),
            token,
            format,
        }
    }

    fn request(&self, method: Method, path: &str) -> RequestBuilder {
        let request = self
            .client
            .request(method, format!("{}{path}", self.server));
        match &self.token {
            Some(token) => request.bearer_auth(token),
            None => request,
        }
    }

    /// The JSON of the answer. One that is not 2xx is an [`HttpError`] with the
    /// message of the `Status` that Kubernetes sends.
    async fn send(&self, request: RequestBuilder) -> Result<Value> {
        let answer = request
            .send()
            .await
            .with_context(|| format!("Failed to connect to {}", self.server))?;
        let status = answer.status();
        let path = answer.url().path().to_string();
        let body = answer.text().await.context("Failed to read the answer")?;
        let json = serde_json::from_str::<Value>(&body);
        if status.is_success() {
            return json.context("The answer is not JSON");
        }
        let message = json
            .ok()
            .and_then(|it| Some(it["message"].as_str()?.to_string()));
        let message = match (message, body.trim()) {
            (Some(message), _) => message,
            (None, "") => path,
            (None, body) if body.starts_with('<') => path,
            (None, body) => body.into(),
        };
        Err(HttpError { status, message }.into())
    }

    pub async fn apply(&self, args: &ApplyArgs) -> Result<()> {
        let mut answers = Vec::new();
        let mut failures = Failures::default();
        for one in manifest::read(&args.filename, args.namespace.as_deref())? {
            match self.apply_one(&one, args).await {
                Ok(_) if matches!(self.format, Format::Table) => {
                    let end = if args.dry_run {
                        " (server dry run)"
                    } else {
                        ""
                    };
                    println!("{} serverside-applied{end}", one.title());
                }
                Ok(answer) => answers.push(answer),
                Err(error) => failures.add(error.context(one.title()))?,
            }
        }
        self.print_all(answers)?;
        failures.end()
    }

    async fn apply_one(&self, one: &Manifest, args: &ApplyArgs) -> Result<Value> {
        let path = format!(
            "{}?fieldManager={}&fieldValidation=Strict&force={}{}",
            one.path(),
            encode(&args.field_manager),
            args.force_conflicts,
            if args.dry_run { "&dryRun=All" } else { "" },
        );
        let request = self
            .request(Method::PATCH, &path)
            .header(header::CONTENT_TYPE, "application/apply-patch+yaml")
            .body(serde_yaml::to_string(&one.object)?);
        self.send(request).await
    }

    pub async fn get(&self, args: &GetArgs) -> Result<()> {
        // `pod/web` is one object, as in what `apply` prints.
        let (resource, name) = match (args.resource.split_once('/'), &args.name) {
            (Some((resource, name)), None) => (resource, Some(name)),
            _ => (args.resource.as_str(), args.name.as_deref()),
        };
        let kind = Kind::named(resource)?;
        let namespace = args.namespace.as_deref().unwrap_or("default");
        let mut path = match name {
            Some(name) => kind.path_of(namespace, name),
            None => kind.path((!args.all_namespaces).then_some(namespace)),
        };
        if let Some(selector) = &args.selector {
            path = format!("{path}?labelSelector={}", encode(selector));
        }
        let request = self.request(Method::GET, &path);
        if !matches!(self.format, Format::Table) {
            return self.print(&self.send(request).await?);
        }
        let accept = "application/json;as=Table;v=v1;g=meta.k8s.io, application/json";
        let answer = self.send(request.header(header::ACCEPT, accept)).await?;
        let with_namespace = args.all_namespaces && kind.namespaced;
        match table(&answer, args.wide, with_namespace) {
            Some(text) => print!("{text}"),
            None if with_namespace || !kind.namespaced => eprintln!("No resources found"),
            None => eprintln!("No resources found in {namespace} namespace."),
        }
        Ok(())
    }

    pub async fn describe(&self, args: &DescribeArgs) -> Result<()> {
        let kind = Kind::named(&args.resource)?;
        let namespace = args.namespace.as_deref().unwrap_or("default");
        let path = kind.path_of(namespace, &args.name);
        let object = self.send(self.request(Method::GET, &path)).await?;
        let uid = object["metadata"]["uid"].as_str().unwrap_or_default();
        // An object without a namespace has its events in any.
        let events = Kind::named("events")?.path(kind.namespaced.then_some(namespace));
        let selector = encode(&format!("involvedObject.uid={uid}"));
        let request = self.request(Method::GET, &format!("{events}?fieldSelector={selector}"));
        let events = self.send(request).await?;
        let events = events["items"].as_array().map_or(&[][..], Vec::as_slice);
        print!("{}", describe::describe(&object, events));
        Ok(())
    }

    pub async fn delete(&self, args: &DeleteArgs) -> Result<()> {
        let named = |resource: &str, name: &str| -> Result<Manifest> {
            let kind = Kind::named(resource)?;
            let namespace = args.namespace.as_deref().unwrap_or("default");
            Ok(Manifest {
                kind,
                namespace: if kind.namespaced { namespace } else { "" }.into(),
                name: name.into(),
                object: Value::Null,
            })
        };
        let objects = match (&args.resource, &args.name) {
            (Some(resource), Some(name)) => vec![named(resource, name)?],
            (None, None) => manifest::read(&args.filename, args.namespace.as_deref())?,
            _ => bail!("the name of the object is missing"),
        };
        let mut answers = Vec::new();
        let mut failures = Failures::default();
        let mut waiting = Vec::new();
        for one in &objects {
            let mut request = self.request(Method::DELETE, &one.path());
            if let Some(seconds) = args.grace_period {
                request = request.json(&json!({
                    "apiVersion": "v1", "kind": "DeleteOptions", "gracePeriodSeconds": seconds,
                }));
            }
            match self.send(request).await {
                Ok(answer) => {
                    if matches!(self.format, Format::Table) {
                        println!("{}", deleted(one));
                    }
                    // A `Status` says that it is gone.
                    if let Some(uid) = answer["metadata"]["uid"].as_str() {
                        waiting.push((one, uid.to_string()));
                    }
                    answers.push(answer);
                }
                Err(error) if args.ignore_not_found && is_not_found(&error) => {}
                Err(error) => failures.add(error.context(one.title()))?,
            }
        }
        if !matches!(self.format, Format::Table) {
            self.print_all(answers)?;
        }
        if !args.no_wait {
            for (one, uid) in waiting {
                self.wait_until_gone(one, &uid).await?;
            }
        }
        failures.end()
    }

    /// Waits for the finalizers and for the time a pod has. An object of the
    /// same name that came after it is another.
    async fn wait_until_gone(&self, one: &Manifest, uid: &str) -> Result<()> {
        loop {
            match self.send(self.request(Method::GET, &one.path())).await {
                Ok(object) if object["metadata"]["uid"] == uid => {}
                Ok(_) => return Ok(()),
                Err(error) if is_not_found(&error) => return Ok(()),
                Err(error) => return Err(error.context(one.title())),
            }
            tokio::time::sleep(LOOK_AGAIN).await;
        }
    }

    /// One object as itself, and more in a list.
    fn print_all(&self, mut answers: Vec<Value>) -> Result<()> {
        match answers.len() {
            0 => Ok(()),
            1 => self.print(&answers.remove(0)),
            _ => self.print(&json!({ "apiVersion": "v1", "kind": "List", "items": answers })),
        }
    }

    fn print(&self, value: &Value) -> Result<()> {
        match self.format {
            Format::Yaml => print!("{}", serde_yaml::to_string(value)?),
            Format::Json | Format::Table => println!("{}", serde_json::to_string_pretty(value)?),
        }
        Ok(())
    }
}

fn is_not_found(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<HttpError>()
        .is_some_and(|answer| answer.status == StatusCode::NOT_FOUND)
}

/// The words `kubectl` has for it.
fn deleted(one: &Manifest) -> String {
    let what = format!("{} \"{}\" deleted", one.kind.singular(), one.name);
    match one.namespace.as_str() {
        "" => what,
        namespace => format!("{what} from {namespace} namespace"),
    }
}

/// The text of a `Table`, `None` for one without rows.
fn table(table: &Value, wide: bool, with_namespace: bool) -> Option<String> {
    let list = |value: &Value| value.as_array().cloned().unwrap_or_default();
    let text = |value: &Value| match value {
        Value::String(text) if text.is_empty() => "<none>".to_string(),
        Value::String(text) => text.clone(),
        Value::Null => "<none>".into(),
        other => other.to_string(),
    };
    let definitions = list(&table["columnDefinitions"]);
    let shown = |index: usize| {
        let priority = definitions.get(index).map(|it| it["priority"].as_i64());
        wide || priority.flatten().unwrap_or(0) == 0
    };
    let mut head: Vec<String> = definitions
        .iter()
        .enumerate()
        .filter(|(index, _)| shown(*index))
        .map(|(_, column)| text(&column["name"]).to_uppercase())
        .collect();
    if with_namespace {
        head.insert(0, "NAMESPACE".into());
    }
    let mut rows = vec![head];
    for row in list(&table["rows"]) {
        let cells = list(&row["cells"]);
        let mut cells: Vec<String> = cells
            .iter()
            .enumerate()
            .filter(|(index, _)| shown(*index))
            .map(|(_, cell)| text(cell))
            .collect();
        if with_namespace {
            cells.insert(0, text(&row["object"]["metadata"]["namespace"]));
        }
        rows.push(cells);
    }
    (rows.len() > 1).then(|| aligned(&rows))
}
