// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The verbs: from a request to the store and back.
//!
//! Follows kubernetes/kubernetes v1.34.0, `staging/src/k8s.io/apiserver/pkg/
//! endpoints/handlers` (Apache-2.0). `tests/kubernetes` holds the answers of a
//! kube-apiserver to a few hundred requests, and the test that this one gives
//! the same.

use super::json::{at, fields, items, set, text, version};
use super::kinds::{Kind, KINDS};
use super::managed_fields::{apply, track, Writer};
use super::refusal::Refusal;
use super::schema::root;
use super::table::{self, Include};
use super::validate::{selects, validate_new, validate_status, validate_update, Errors};
use super::{
    base64, decode, defaults, discovery, events, json, network, patch, prepare, protobuf, strategic,
};
use crate::access::NodeWriter;
use crate::error::ApiError;
use crate::selectors::{FieldOp, FieldSelector, LabelSelector};
use crate::store::{Change, Deletion, Forgotten, Propagation, ResourceStore, WatchEventType};
use axum::body::{to_bytes, Body, Bytes};
use axum::extract::{Path, Query, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, on, MethodFilter};
use axum::{Json, Router};
use chrono::Utc;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

type Store = Arc<ResourceStore>;
type Result<T> = std::result::Result<T, Refusal>;
type Parameters = HashMap<String, String>;

/// The largest body the server reads, as in Kubernetes.
const LARGEST_BODY: usize = 3 * 1024 * 1024;

const BODIES: &str = "application/json, application/yaml, application/vnd.kubernetes.protobuf";
const ANSWERS: &str = "application/json, application/yaml, application/json;stream=watch";
const PATCHES: &str = "application/json-patch+json, application/merge-patch+json, \
     application/strategic-merge-patch+json, application/apply-patch+yaml";

/// The header in which the server says what it does itself, where Kubernetes
/// leaves it to controllers: it deletes what belongs to a deleted object, and
/// what is in a deleted namespace. A controller that would do the same asks
/// for `/version` first and has nothing to do then.
///
/// It is done here because it is one step with the deletion: there is no time
/// in which an owner is gone and what belongs to it is not, whether there are
/// controllers or not.
pub const COLLECTS: &str = "cave-collects";
const COLLECTED: &str = "dependents, namespaces";

/// Every path of the API.
pub fn router() -> Router<Store> {
    let mut router = Router::new()
        .route(
            "/version",
            get(|| async { ([(COLLECTS, COLLECTED)], Json(discovery::version())) }),
        )
        .route(
            "/api",
            get(|headers: HeaderMap| async move { versions(&headers, true) }),
        )
        .route(
            "/apis",
            get(|headers: HeaderMap| async move { versions(&headers, false) }),
        )
        .route(
            "/openapi/v3",
            get(|| async { Json(discovery::openapi_index()) }),
        );
    let mut roots: Vec<(String, String, &str)> = KINDS
        .iter()
        .map(|kind| (kind.root(), kind.api_version(), kind.group))
        .collect();
    roots.dedup();
    for (root, version, group) in roots {
        let document = discovery::openapi(&version).unwrap_or_default();
        router = router
            .route(
                &format!("/openapi/v3{root}"),
                get(move || async move { Json(document) }),
            )
            .route(
                &root,
                get(move || async move { Json(discovery::resource_list(&version)) }),
            );
        if !group.is_empty() {
            router = router.route(
                &format!("/apis/{group}"),
                get(move || async move { Json(discovery::group(group)) }),
            );
        }
    }
    for kind in KINDS {
        let (root, plural) = (kind.root(), kind.plural);
        let mut paths = Vec::new();
        let everywhere = format!("{root}/{plural}");
        let list = if kind.namespaced {
            // Of all namespaces there is only a list.
            paths.push((everywhere, "", MethodFilter::GET));
            format!("{root}/namespaces/{{ns}}/{plural}")
        } else {
            everywhere
        };
        let one = format!("{list}/{{name}}");
        let view = MethodFilter::GET
            .or(MethodFilter::PUT)
            .or(MethodFilter::PATCH);
        let many = MethodFilter::GET
            .or(MethodFilter::POST)
            .or(MethodFilter::DELETE);
        for (there, below, methods) in [
            (kind.status, "status", view),
            (kind.scale, "scale", view),
            (kind.kind == "Namespace", "finalize", MethodFilter::PUT),
            (kind.kind == "Pod", "binding", MethodFilter::POST),
            (kind.kind == "Pod", "eviction", MethodFilter::POST),
        ] {
            if there {
                paths.push((format!("{one}/{below}"), below, methods));
            }
        }
        paths.push((list, "", many));
        paths.push((one, "", view.or(MethodFilter::DELETE)));
        for (path, below, methods) in paths {
            let route = on(methods, handler(kind, below)).fallback(no_such_method);
            router = router.route(&path, route);
        }
    }
    router
}

/// The answer for a path that there is not. [`router`] leaves these to the
/// program, which has other paths, too, and one fallback for all.
pub async fn no_such_path() -> Refusal {
    Refusal::no_such_path()
}

async fn no_such_method() -> Refusal {
    Refusal::method_not_allowed()
}

/// Creates the namespaces that every cluster has, unless they are there.
pub fn create_system_namespaces(store: &ResourceStore) {
    let Some(kind) = super::kinds::by_kind("Namespace") else {
        return;
    };
    for name in ["default", "kube-node-lease", "kube-public", "kube-system"] {
        if store.object(kind, "", name).is_some() {
            continue;
        }
        let mut object =
            json!({ "kind": "Namespace", "apiVersion": "v1", "metadata": { "name": name } });
        prepare::for_create(&mut object, kind, "", Utc::now());
        // Somebody else may have been faster, which is as good.
        let _ = store.create_object(kind, object, false, |_, _| Ok(()));
    }
}

/// How long a namespace that is deleted keeps what is in it. A client that
/// deletes a manifest from top to bottom, the namespace first, finds the rest.
///
/// `namespaceDeletionGracePeriod` of pkg/controller/namespace/
/// namespace_controller.go in kubernetes/kubernetes v1.34.0.
const NAMESPACE_GRACE: Duration = Duration::from_secs(5);

/// How long an object without its owner stays. Kubernetes does not say; its
/// garbage collector needs about as long to find out.
const OWNER_GRACE: Duration = Duration::from_secs(2);

/// Goes on with the namespaces that were to be deleted when the program ended.
pub fn finish_namespaces(store: &ResourceStore) {
    let Some(kind) = super::kinds::by_kind("Namespace") else {
        return;
    };
    let (_, namespaces) = store.list_objects(kind, "", None).unwrap_or_default();
    for namespace in namespaces {
        // The store looks whether it is to be deleted.
        store.empty_namespace(text(&namespace, &["metadata", "name"]), Utc::now());
    }
}

/// `/api` and `/apis`: the list of versions, or all resources at once for a
/// client that asks for it.
fn versions(headers: &HeaderMap, core: bool) -> Response {
    for (kind, parameters) in accepted(headers) {
        if kind != "application/json" && kind != "*/*" {
            continue;
        }
        let asks =
            |name: &str, value: &str| parameters.get(name).map(String::as_str) == Some(value);
        if asks("g", "apidiscovery.k8s.io") {
            if !asks("v", "v2") || !asks("as", "APIGroupDiscoveryList") {
                continue;
            }
            let kind = "application/json;g=apidiscovery.k8s.io;v=v2;as=APIGroupDiscoveryList";
            return (
                [(header::CONTENT_TYPE, kind)],
                discovery::aggregated(core).to_string(),
            )
                .into_response();
        }
        break;
    }
    Json(if core {
        discovery::core_versions()
    } else {
        discovery::group_list()
    })
    .into_response()
}

/// The media types a client takes, in their order, with their parameters.
fn accepted(headers: &HeaderMap) -> Vec<(String, HashMap<String, String>)> {
    let values = headers
        .get_all(header::ACCEPT)
        .iter()
        .filter_map(|value| value.to_str().ok());
    let mut types: Vec<_> = values
        .flat_map(|value| value.split(','))
        .map(|part| {
            let mut parts = part.split(';').map(str::trim);
            let kind = parts.next().unwrap_or_default().to_ascii_lowercase();
            let parameters = parts
                .filter_map(|p| p.split_once('='))
                .map(|(k, v)| (k.into(), v.into()));
            (kind, parameters.collect())
        })
        .filter(|(kind, _): &(String, _)| !kind.is_empty())
        .collect();
    if types.is_empty() {
        types.push(("*/*".into(), HashMap::new()));
    }
    types
}

/// The form of an answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Form {
    Object,
    Table,
    /// The metadata alone.
    Partial,
}

#[derive(Debug, Clone, Copy)]
struct Answer {
    form: Form,
    yaml: bool,
}

impl Answer {
    fn wanted(headers: &HeaderMap) -> Result<Self> {
        for (kind, parameters) in accepted(headers) {
            let yaml = match kind.as_str() {
                "application/json" | "application/*" | "*/*" => false,
                "application/yaml" => true,
                _ => continue,
            };
            let form = match (
                parameters.get("as").map(String::as_str),
                parameters.get("g").map(String::as_str),
            ) {
                (None, _) => Form::Object,
                (Some("Table"), Some("meta.k8s.io")) => Form::Table,
                (
                    Some("PartialObjectMetadata" | "PartialObjectMetadataList"),
                    Some("meta.k8s.io"),
                ) => Form::Partial,
                _ => continue,
            };
            if form != Form::Object && parameters.get("v").is_some_and(|version| version != "v1") {
                continue;
            }
            return Ok(Self { form, yaml });
        }
        Err(Refusal::not_acceptable(ANSWERS))
    }

    fn write(self, code: StatusCode, body: &Value) -> Response {
        if self.yaml {
            if let Ok(yaml) = serde_yaml::to_string(body) {
                return (code, [(header::CONTENT_TYPE, "application/yaml")], yaml).into_response();
            }
        }
        (code, Json(body)).into_response()
    }
}

/// One request, without its body.
struct Call {
    store: Store,
    kind: &'static Kind,
    namespace: String,
    name: String,
    subresource: &'static str,
    parameters: Parameters,
    headers: HeaderMap,
    answer: Answer,
    /// The node that sends it, if what it may write has limits.
    node: Option<NodeWriter>,
}

type Handler = std::pin::Pin<Box<dyn std::future::Future<Output = Response> + Send>>;

fn handler(
    kind: &'static Kind,
    subresource: &'static str,
) -> impl Fn(State<Store>, Path<HashMap<String, String>>, Request) -> Handler
       + Clone
       + Send
       + Sync
       + 'static {
    move |State(store), Path(path), request| {
        Box::pin(async move {
            handle(store, kind, subresource, path, request)
                .await
                .unwrap_or_else(IntoResponse::into_response)
        })
    }
}

async fn handle(
    store: Store,
    kind: &'static Kind,
    subresource: &'static str,
    mut path: HashMap<String, String>,
    request: Request,
) -> Result<Response> {
    let (parts, body) = request.into_parts();
    let Query(parameters) = Query::<Parameters>::try_from_uri(&parts.uri)
        .map_err(|e| Refusal::bad_request(e.to_string()))?;
    let call = Call {
        store,
        kind,
        namespace: path.remove("ns").unwrap_or_default(),
        name: path.remove("name").unwrap_or_default(),
        subresource,
        parameters,
        answer: Answer::wanted(&parts.headers)?,
        node: parts.extensions.get().cloned(),
        headers: parts.headers,
    };
    let body = to_bytes(body, LARGEST_BODY)
        .await
        .map_err(|_| Refusal::too_large())?;
    let whole = call.kind.namespaced && call.namespace.is_empty();
    match (parts.method, call.name.is_empty(), subresource) {
        (Method::GET, true, _) => call.list_or_watch(),
        (Method::POST, true, _) if !whole => call.create(&body),
        (Method::DELETE, true, _) if !whole => call.delete_collection(&body),
        (Method::GET, false, "" | "status" | "scale") => call.read(),
        (Method::PUT, false, "" | "status" | "scale" | "finalize") => call.update(&body),
        (Method::PATCH, false, "" | "status" | "scale") => call.patch(&body),
        (Method::DELETE, false, "") => call.delete(&body),
        (Method::POST, false, "binding") => call.bind(&body),
        (Method::POST, false, "eviction") => call.evict(&body),
        _ => Err(Refusal::method_not_allowed()),
    }
}

/// How unknown fields are treated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Validation {
    Ignore,
    Warn,
    Strict,
}

/// The parameters that every write has.
struct Write {
    dry_run: bool,
    validation: Validation,
    manager: String,
}

fn warnings(fields: &[String], twice: &[String]) -> Vec<String> {
    let unknown = fields
        .iter()
        .map(|field| format!("unknown field {field:?}"));
    unknown
        .chain(
            twice
                .iter()
                .map(|field| format!("duplicate field {field:?}")),
        )
        .collect()
}

fn with_warnings(mut response: Response, warnings: &[String]) -> Response {
    for warning in warnings {
        let quoted = warning.replace('\\', "\\\\").replace('"', "\\\"");
        if let Ok(value) = HeaderValue::from_str(&format!("299 - \"{quoted}\"")) {
            response.headers_mut().append(header::WARNING, value);
        }
    }
    response
}

impl Call {
    fn parameter(&self, name: &str) -> &str {
        self.parameters
            .get(name)
            .map(String::as_str)
            .unwrap_or_default()
    }

    fn flag(&self, name: &str) -> bool {
        matches!(
            self.parameter(name),
            "true" | "1" | "True" | "t" | "T" | "TRUE"
        )
    }

    /// Reads the parameters of a write; `options` is what Kubernetes calls
    /// them.
    fn write_options(&self, options: &str) -> Result<Write> {
        let mut errors = Errors::default();
        let dry_run = match self.parameter("dryRun") {
            "" => false,
            "All" => true,
            other => {
                errors.unsupported("dryRun", &other.into(), &["All"]);
                false
            }
        };
        let validation = match self.parameter("fieldValidation") {
            "" | "Warn" => Validation::Warn,
            "Strict" => Validation::Strict,
            "Ignore" => Validation::Ignore,
            other => {
                errors.unsupported(
                    "fieldValidation",
                    &other.into(),
                    &["", "Ignore", "Strict", "Warn"],
                );
                Validation::Warn
            }
        };
        let manager = self.parameter("fieldManager");
        if manager.chars().count() > 128 {
            errors.invalid(
                "fieldManager",
                &manager.into(),
                "may not be more than 128 bytes",
            );
        }
        if options == "PatchOptions" {
            let applies = self.content_type() == "application/apply-patch+yaml";
            if applies && manager.is_empty() {
                errors.required("fieldManager", "is required for apply patch");
            }
            if !applies && self.parameters.contains_key("force") {
                errors.forbidden("force", "may not be specified for non-apply patch");
            }
        }
        if !errors.0.is_empty() {
            return Err(Refusal::invalid_kind(options, "meta.k8s.io", "", errors));
        }
        let agent = self
            .headers
            .get(header::USER_AGENT)
            .and_then(|agent| agent.to_str().ok());
        let agent = agent
            .and_then(|agent| agent.split('/').next())
            .unwrap_or_default();
        let manager: String = if manager.is_empty() {
            agent.chars().take(128).collect()
        } else {
            manager.into()
        };
        Ok(Write {
            dry_run,
            validation,
            manager: if manager.is_empty() {
                "unknown".into()
            } else {
                manager
            },
        })
    }

    fn content_type(&self) -> &str {
        let value = self
            .headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok());
        value
            .unwrap_or_default()
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
    }

    /// The JSON of a body, and the fields that are in it twice. `kind` is what
    /// it should be, and `object` the type of that.
    fn parse(&self, body: &Bytes, kind: &str, object: &str) -> Result<(Value, Vec<String>)> {
        match self.content_type() {
            "" | "application/json" => json::parse(body).map_err(|e| {
                Refusal::bad_request(format!(
                    "the object provided is unrecognized (must be of type {kind}): couldn't get \
                     version/kind; json parse error: {e}"
                ))
            }),
            "application/yaml" => json::parse_yaml(body)
                .map(|value| (decode::plain_scalars(value, &root(object)), Vec::new()))
                .map_err(|e| Refusal::bad_request(format!("error converting YAML to JSON: {e}"))),
            "application/vnd.kubernetes.protobuf" => protobuf::read(body, object)
                .map(|value| (value, Vec::new()))
                .map_err(Refusal::bad_request),
            _ => Err(Refusal::unsupported_body(BODIES)),
        }
    }

    /// Decodes an object of the type `object`: what the fields are, and what
    /// the client is to be warned of.
    fn decode(
        &self,
        sent: Value,
        twice: Vec<String>,
        (group, version, kind, object): (&str, &str, &str, &str),
        validation: Validation,
    ) -> Result<(Value, Vec<String>)> {
        let expected = if group.is_empty() {
            version.to_string()
        } else {
            format!("{group}/{version}")
        };
        let refused = |version: &str, why: String| {
            Refusal::bad_request(format!(
                "{kind} in version {version:?} cannot be handled as a {kind}: {why}"
            ))
        };
        if !sent.is_object() {
            return Err(Refusal::bad_request("the object provided is unrecognized"));
        }
        let (sent_version, sent_kind) = (text(&sent, &["apiVersion"]), text(&sent, &["kind"]));
        if !sent_version.is_empty() && sent_version != expected {
            let version = sent_version.rsplit('/').next().unwrap_or_default();
            let why = format!("no kind {kind:?} is registered for version {sent_version:?}");
            return Err(refused(version, why));
        }
        if !sent_kind.is_empty() && sent_kind != kind {
            return Err(Refusal::bad_request(format!(
                "{sent_kind} in version {version:?} cannot be handled as a {kind}: it is no {kind}"
            )));
        }
        let node = root(object);
        let mut unknown = Vec::new();
        let mut decoded =
            decode::decode(sent, &node, &mut unknown).map_err(|why| refused(version, why))?;
        let found = warnings(&unknown, &twice);
        if validation == Validation::Strict && !found.is_empty() {
            return Err(refused(
                version,
                format!("strict decoding error: {}", found.join(", ")),
            ));
        }
        let fields = fields(&mut decoded);
        fields.insert("apiVersion".into(), expected.into());
        fields.insert("kind".into(), kind.into());
        decode::normalise(&mut decoded, &node);
        Ok((
            decoded,
            if validation == Validation::Warn {
                found
            } else {
                Vec::new()
            },
        ))
    }

    /// Decodes an object of the kind of this path, with its defaults.
    fn decode_own(
        &self,
        sent: Value,
        twice: Vec<String>,
        validation: Validation,
    ) -> Result<(Value, Vec<String>)> {
        let kind = self.kind;
        let names = (kind.group, kind.version, kind.kind, kind.object);
        let version = text(&sent, &["metadata", "resourceVersion"]);
        if !version.is_empty() && version.parse::<u64>().is_err() {
            let mut errors = Errors::default();
            let why = "strconv.ParseUint: parsing: invalid syntax";
            errors.invalid("metadata.resourceVersion", &version.into(), why);
            return Err(Refusal::invalid(
                kind,
                text(&sent, &["metadata", "name"]),
                errors,
            ));
        }
        let (mut object, warnings) = self.decode(sent, twice, names, validation)?;
        with_defaults(&mut object, kind);
        Ok((object, warnings))
    }

    fn stored(&self, name: &str) -> Result<Arc<Value>> {
        let found = self.store.object(self.kind, &self.namespace, name);
        found
            .map(|object| events::to_shown(object, self.kind))
            .ok_or_else(|| Refusal::not_found(self.kind, name))
    }

    fn refused(&self, name: &str) -> impl Fn(ApiError) -> Refusal + '_ {
        let name = name.to_string();
        move |error| Refusal::from_store(error, self.kind, &name)
    }

    /// Answers with one object, in the form the client wants it in.
    fn one(&self, code: StatusCode, object: &Value) -> Response {
        let body = match self.answer.form {
            Form::Object => return self.answer.write(code, object),
            Form::Table => {
                let metadata =
                    json!({ "resourceVersion": at(object, &["metadata", "resourceVersion"]) });
                table::table(self.kind, [object], metadata, self.include(), Utc::now())
            }
            Form::Partial => table::partial(object),
        };
        self.answer.write(code, &body)
    }

    fn include(&self) -> Include {
        match self.parameter("includeObject") {
            "None" => Include::None,
            "Object" => Include::Object,
            _ => Include::Metadata,
        }
    }

    // ── Read ──────────────────────────────────────────────────────────────

    fn read(&self) -> Result<Response> {
        let object = self.stored(&self.name)?;
        if self.subresource == "scale" {
            return Ok(self.answer.write(StatusCode::OK, &scale_of(&object)));
        }
        Ok(self.one(StatusCode::OK, &object))
    }

    fn list_or_watch(self) -> Result<Response> {
        let filter = Filter::read(&self)?;
        if self.flag("watch") {
            return self.watch(filter);
        }
        let limit = self.number("limit")?.unwrap_or_default() as usize;
        let token = self.parameter("continue");
        let current = self.store.version();
        let asked = self
            .number("resourceVersion")?
            .filter(|version| *version != 0);
        if let Some(asked) = asked.filter(|asked| *asked > current) {
            return Err(Refusal::too_large_version(asked, current));
        }
        let exact = asked.filter(|_| self.parameter("resourceVersionMatch") == "Exact");
        let (version, start) = match token {
            "" => (exact, None),
            token => {
                let (version, start) = read_token(token)?;
                (Some(version), Some(start))
            }
        };
        let listed = self.store.list_objects(self.kind, &self.namespace, version);
        let (version, objects) = listed.map_err(|Forgotten { oldest }| match token {
            "" => Refusal::expired(format!(
                "The resourceVersion for the provided list is too old: {} ({oldest})",
                version.unwrap_or_default()
            )),
            _ => Refusal::expired(
                "The provided continue parameter is too old to display a consistent list result. You \
                 can start a new list without the continue parameter, or use the continue token in \
                 this response to retrieve the remainder of the results. Continuing with the \
                 provided token results in an inconsistent list - objects that were created, \
                 modified, or deleted between the time the first chunk was returned and now may show \
                 up in the list.",
            ),
        })?;
        let objects: Vec<_> = objects
            .into_iter()
            .map(|object| events::to_shown(object, self.kind))
            .collect();
        let after =
            |object: &&Arc<Value>| start.as_ref().is_none_or(|start| place(object) > *start);
        let mut objects = objects
            .iter()
            .filter(after)
            .filter(|object| filter.matches(object));
        let mut shown: Vec<&Arc<Value>> = Vec::new();
        let mut metadata = json!({ "resourceVersion": version.to_string() });
        if limit == 0 {
            shown.extend(objects);
        } else {
            shown.extend(objects.by_ref().take(limit));
            let left = objects.count();
            if let Some(last) = shown.last().filter(|_| left > 0) {
                metadata["continue"] = write_token(version, &place(last)).into();
                if filter.is_empty() {
                    metadata["remainingItemCount"] = left.into();
                }
            }
        }
        Ok(self
            .answer
            .write(StatusCode::OK, &self.list_body(&shown, metadata)))
    }

    fn list_body(&self, objects: &[&Arc<Value>], metadata: Value) -> Value {
        let objects = objects.iter().map(|object| object.as_ref());
        let (kind, api_version, items): (_, _, Vec<Value>) = match self.answer.form {
            Form::Table => {
                return table::table(self.kind, objects, metadata, self.include(), Utc::now())
            }
            Form::Partial => (
                "PartialObjectMetadataList".to_string(),
                "meta.k8s.io/v1".to_string(),
                objects.map(table::partial).collect(),
            ),
            Form::Object => {
                let without_kind = |object: &Value| {
                    let mut object = object.clone();
                    fields(&mut object).retain(|name, _| name != "kind" && name != "apiVersion");
                    object
                };
                let kind = format!("{}List", self.kind.kind);
                (
                    kind,
                    self.kind.api_version(),
                    objects.map(without_kind).collect(),
                )
            }
        };
        json!({ "kind": kind, "apiVersion": api_version, "metadata": metadata, "items": items })
    }

    fn number(&self, name: &str) -> Result<Option<u64>> {
        match self.parameter(name) {
            "" => Ok(None),
            text => text.parse().map(Some).map_err(|_| {
                Refusal::bad_request(format!(
                    "Invalid value: {text:?}: {name} has to be a number"
                ))
            }),
        }
    }

    // ── Write ─────────────────────────────────────────────────────────────

    /// The namespace has to be there and must not be on its way out.
    fn check_namespace(&self, name: &str) -> Result<()> {
        let Some(namespaces) = super::kinds::by_kind("Namespace").filter(|_| self.kind.namespaced)
        else {
            return Ok(());
        };
        let Some(namespace) = self.store.object(namespaces, "", &self.namespace) else {
            return Err(Refusal::not_found(namespaces, &self.namespace));
        };
        if at(&namespace, &["metadata", "deletionTimestamp"]).is_some() {
            return Err(Refusal::namespace_terminating(
                self.kind,
                name,
                &self.namespace,
            ));
        }
        Ok(())
    }

    fn check_names(&self, object: &Value) -> Result<()> {
        let namespace = text(object, &["metadata", "namespace"]);
        if self.kind.namespaced && !namespace.is_empty() && namespace != self.namespace {
            return Err(Refusal::bad_request(
                "the namespace of the provided object does not match the namespace sent on the request",
            ));
        }
        let name = text(object, &["metadata", "name"]);
        if !self.name.is_empty() && !name.is_empty() && name != self.name {
            return Err(Refusal::bad_request(format!(
                "the name of the object ({name}) does not match the name on the URL ({})",
                self.name
            )));
        }
        Ok(())
    }

    fn create(&self, body: &Bytes) -> Result<Response> {
        let options = self.write_options("CreateOptions")?;
        let (sent, twice) = self.parse(body, self.kind.kind, self.kind.object)?;
        let (mut object, warnings) = self.decode_own(sent, twice, options.validation)?;
        self.check_names(&object)?;
        let writer = Writer {
            manager: &options.manager,
            subresource: "",
            at: Utc::now(),
        };
        track(&Value::Null, &mut object, self.kind, writer);
        let mut warnings = warnings;
        if self.kind.kind == "EndpointSlice" && text(&object, &["addressType"]) == "FQDN" {
            warnings.push("spec.addressType: FQDN endpoints are deprecated".into());
        }
        let stored = self.store_new(object, options.dry_run)?;
        Ok(with_warnings(
            self.one(StatusCode::CREATED, &stored),
            &warnings,
        ))
    }

    /// Creates an object that was decoded and whose fields have managers.
    fn store_new(&self, mut object: Value, dry_run: bool) -> Result<Arc<Value>> {
        let kind = self.kind;
        let sent_name = text(&object, &["metadata", "name"]).to_string();
        self.check_namespace(&sent_name)?;
        if !text(&object, &["metadata", "resourceVersion"]).is_empty() {
            return Err(Refusal::internal(
                "resourceVersion should not be set on objects to be created",
            ));
        }
        let prefix = text(&object, &["metadata", "generateName"]).to_string();
        let generates = sent_name.is_empty() && !prefix.is_empty();
        prepare::admit(&mut object, kind);
        let mut attempts = if generates { 8 } else { 1 };
        loop {
            let mut object = object.clone();
            if generates {
                set(
                    &mut object,
                    &["metadata", "name"],
                    Some(prepare::generated_name(&prefix).into()),
                );
            }
            let name = text(&object, &["metadata", "name"]).to_string();
            prepare::for_create(&mut object, kind, &self.namespace, Utc::now());
            with_defaults(&mut object, kind);
            self.a_node_may(None, &object)?;
            let errors = validate_new(&object, kind);
            if !errors.0.is_empty() {
                return Err(Refusal::invalid(kind, &name, errors));
            }
            let object = events::to_stored(object, kind);
            let mut refused = None;
            let created = self
                .store
                .create_object(kind, object, dry_run, |services, object| {
                    if kind.kind == "Service" {
                        network::allocate(object, services, "").map_err(|errors| {
                            refused = Some(Refusal::invalid(kind, &name, errors));
                            ApiError::Invalid("no address".into())
                        })?;
                    }
                    Ok(())
                });
            attempts -= 1;
            match created {
                Err(ApiError::AlreadyExists { .. }) if attempts > 0 => {}
                Err(error) => {
                    return Err(refused.unwrap_or_else(|| Refusal::from_store(error, kind, &name)))
                }
                Ok(created) => {
                    self.look_at_owners(&created, dry_run);
                    return Ok(events::to_shown(created, kind));
                }
            }
        }
    }

    /// Looks a little later whether an owner of this object is still missing.
    fn look_at_owners(&self, object: &Arc<Value>, dry_run: bool) {
        if dry_run || !self.store.misses_an_owner(object) {
            return;
        }
        let (store, object) = (self.store.clone(), object.clone());
        tokio::spawn(async move {
            tokio::time::sleep(OWNER_GRACE).await;
            store.collect_if_ownerless(&object, Utc::now());
        });
    }

    fn update(&self, body: &Bytes) -> Result<Response> {
        let options = self.write_options("UpdateOptions")?;
        let object = if self.subresource == "scale" {
            SCALE.3
        } else {
            self.kind.object
        };
        let (sent, twice) = self.parse(body, self.kind.kind, object)?;
        if self.subresource == "scale" {
            let (scale, warnings) = self.decode(sent, twice, SCALE, options.validation)?;
            self.check_names(&scale)?;
            let written = self.write_scale(&options, |_| Ok(scale.clone()))?;
            return Ok(with_warnings(
                self.answer.write(StatusCode::OK, &scale_of(&written)),
                &warnings,
            ));
        }
        let (object, warnings) = self.decode_own(sent, twice, options.validation)?;
        self.check_names(&object)?;
        // These can be created by an update, too.
        let creates = matches!(
            self.kind.kind,
            "Endpoints" | "Event" | "LimitRange" | "Service" | "Lease"
        ) || self.kind.group == super::kinds::RBAC;
        if creates
            && self.subresource.is_empty()
            && version(&object) == 0
            && self.stored(&self.name).is_err()
        {
            let mut object = object;
            set(
                &mut object,
                &["metadata", "name"],
                Some(self.name.as_str().into()),
            );
            let writer = Writer {
                manager: &options.manager,
                subresource: "",
                at: Utc::now(),
            };
            track(&Value::Null, &mut object, self.kind, writer);
            let stored = self.store_new(object, options.dry_run)?;
            return Ok(with_warnings(
                self.one(StatusCode::CREATED, &stored),
                &warnings,
            ));
        }
        // Of these only somebody who knows the last state writes the next.
        if matches!(self.kind.kind, "Lease" | "PodDisruptionBudget") && version(&object) == 0 {
            let mut errors = Errors::default();
            let why = "must be specified for an update";
            errors.invalid("metadata.resourceVersion", &0.into(), why);
            let (plural, group) = (self.kind.plural, self.kind.group);
            return Err(Refusal::invalid_kind(plural, group, &self.name, errors));
        }
        let written = self.replace(&options, |_, _| Ok((object.clone(), true)))?;
        Ok(with_warnings(self.one(StatusCode::OK, &written), &warnings))
    }

    /// If a node writes it: whether it may make `new` of `old`.
    fn a_node_may(&self, old: Option<&Value>, new: &Value) -> Result<()> {
        let Some(node) = &self.node else {
            return Ok(());
        };
        node.may_write(self.kind, old, new)
            .map_err(|why| Refusal::forbidden(self.kind, text(new, &["metadata", "name"]), &why))
    }

    /// Writes the object, or its status, that `change` makes of the stored
    /// one. `change` also says whether the managers of the fields still have to
    /// be noted.
    fn replace(
        &self,
        options: &Write,
        change: impl FnOnce(&Arc<Value>, Writer<'_>) -> Result<(Value, bool)>,
    ) -> Result<Arc<Value>> {
        let (kind, name) = (self.kind, self.name.as_str());
        let written = self.store.change_object(kind, &self.namespace, name, options.dry_run, |live, services| {
            let live = &events::to_shown(live.clone(), kind);
            let writer = Writer { manager: &options.manager, subresource: self.subresource, at: Utc::now() };
            let (mut new, untracked) = change(live, writer)?;
            let named = version(&new);
            if named != 0 && named != version(live) {
                return Err(Refusal::conflict(kind, name, crate::store::OBJECT_MODIFIED));
            }
            let uid = text(&new, &["metadata", "uid"]);
            let stored_uid = text(live, &["metadata", "uid"]);
            if !uid.is_empty() && uid != stored_uid {
                let why = format!(
                    "Precondition failed: UID in precondition: {uid}, UID in object meta: {stored_uid}"
                );
                return Err(Refusal::conflict(kind, name, &why));
            }
            if untracked {
                track(live, &mut new, kind, writer);
            }
            if self.subresource == "status" {
                new = prepare::for_status(live, &new, kind, writer.at);
                with_defaults(&mut new, kind);
                self.a_node_may(Some(live), &new)?;
                let errors = validate_status(live, &new, kind);
                return if errors.0.is_empty() {
                    Ok(new)
                } else {
                    Err(Refusal::invalid(kind, name, errors))
                };
            }
            let finalizers = at(&new, &["spec", "finalizers"]).cloned();
            prepare::for_update(live, &mut new, kind);
            if self.subresource == "finalize" {
                set(&mut new, &["spec", "finalizers"], finalizers);
            }
            if kind.kind == "Service" {
                network::keep(live, &mut new);
            }
            with_defaults(&mut new, kind);
            self.a_node_may(Some(live), &new)?;
            let mut errors = validate_update(live, &new, kind);
            if kind.kind == "Service" && errors.0.is_empty() {
                errors = network::allocate(&mut new, services, stored_uid).err().unwrap_or_default();
            }
            if errors.0.is_empty() {
                Ok(events::to_stored(new, kind))
            } else {
                Err(Refusal::invalid(kind, name, errors))
            }
        });
        let written = written.map_err(self.refused(name))??;
        self.look_at_owners(&written, options.dry_run);
        Ok(events::to_shown(written, kind))
    }

    fn patch(&self, body: &Bytes) -> Result<Response> {
        let kind = self.content_type().to_string();
        if !PATCHES.split(", ").any(|known| known == kind) {
            return Err(Refusal::unsupported_body(PATCHES));
        }
        let options = self.write_options("PatchOptions")?;
        if kind == "application/apply-patch+yaml" {
            return self.apply(body, &options);
        }
        let (patch, _) = json::parse(body)
            .map_err(|e| Refusal::bad_request(format!("error decoding patch: {e}")))?;
        let is_list = kind == "application/json-patch+json";
        if is_list != patch.is_array() {
            return Err(Refusal::bad_request(
                "error decoding patch: json: cannot unmarshal the patch",
            ));
        }
        if is_list
            && patch
                .as_array()
                .is_some_and(|list| list.len() > patch::MOST_OPERATIONS)
        {
            return Err(Refusal::too_large());
        }
        let object = if self.subresource == "scale" {
            SCALE.3
        } else {
            self.kind.object
        };
        let patched = |live: &Value| -> Result<Value> {
            let mut new = live.clone();
            match kind.as_str() {
                "application/json-patch+json" => {
                    patch::json_patch(&mut new, &patch).map_err(|_| Refusal::patch_failed())?;
                }
                "application/merge-patch+json" => patch::merge_patch(&mut new, &patch),
                _ => {
                    new = strategic::strategic_merge_patch(new, patch.clone(), &root(object))
                        .map_err(Refusal::bad_request)?;
                }
            }
            // The version that was read says nothing about what is wanted.
            if version(&new) == version(live)
                && at(&patch, &["metadata", "resourceVersion"]).is_none()
            {
                set(&mut new, &["metadata", "resourceVersion"], None);
            }
            Ok(new)
        };
        if self.subresource == "scale" {
            let written = self.write_scale(&options, |live| {
                Ok(self
                    .decode(
                        patched(&scale_of(live))?,
                        Vec::new(),
                        SCALE,
                        options.validation,
                    )?
                    .0)
            })?;
            return Ok(self.answer.write(StatusCode::OK, &scale_of(&written)));
        }
        let mut warned = Vec::new();
        let written = self.replace(&options, |live, _| {
            let new = patched(live)?;
            let (new, warnings) = match self.decode_own(new, Vec::new(), options.validation) {
                Ok(decoded) => decoded,
                // A patch cannot be decoded without the object it is for, so
                // what is wrong is the patch.
                Err(refusal) => return Err(as_wrong_patch(&refusal)),
            };
            warned = warnings;
            self.check_names(&new)?;
            Ok((new, true))
        })?;
        Ok(with_warnings(self.one(StatusCode::OK, &written), &warned))
    }

    /// Server-side apply.
    fn apply(&self, body: &Bytes, options: &Write) -> Result<Response> {
        let config = json::parse_yaml(body)
            .map_err(|e| Refusal::bad_request(format!("error decoding YAML: {e}")))?;
        let is_scale = self.subresource == "scale";
        let object = if is_scale { SCALE.3 } else { self.kind.object };
        let config = decode::plain_scalars(config, &root(object));
        let expected = if is_scale {
            "autoscaling/v1".to_string()
        } else {
            self.kind.api_version()
        };
        let api_version = text(&config, &["apiVersion"]);
        if api_version != expected {
            return Err(Refusal::bad_request(format!(
                "Incorrect version specified in apply patch. Specified patch version: {api_version}, \
                 expected: {expected}"
            )));
        }
        if at(&config, &["metadata", "managedFields"]).is_some_and(|fields| !fields.is_null()) {
            return Err(Refusal::bad_request("metadata.managedFields must be nil"));
        }
        self.check_names(&config)?;
        let force = self.flag("force");
        let object = format!(
            "{}/{}",
            text(&config, &["metadata", "namespace"]),
            self.name
        );
        let named = text(&config, &["metadata", "resourceVersion"]).to_string();
        let applied = |live: &Value, config: &Value, writer: Writer<'_>| -> Result<Value> {
            let new = apply(live, config, self.kind, writer, force)
                .map_err(|refused| Refusal::apply(refused, self.kind, &object))?;
            let (mut new, _) = self.decode_own(new, Vec::new(), Validation::Ignore)?;
            let named = (!named.is_empty()).then(|| named.as_str().into());
            set(&mut new, &["metadata", "resourceVersion"], named);
            Ok(new)
        };
        if is_scale {
            // What is applied is one field of the object behind the scale.
            let replicas = at(&config, &["spec", "replicas"])
                .cloned()
                .unwrap_or(Value::Null);
            let config = json!({
                "apiVersion": self.kind.api_version(), "kind": self.kind.kind,
                "metadata": { "name": self.name, "namespace": self.namespace },
                "spec": { "replicas": replicas },
            });
            let written = self.replace(options, |live, writer| {
                Ok((applied(live, &config, writer)?, false))
            })?;
            return Ok(self.answer.write(StatusCode::OK, &scale_of(&written)));
        }
        if self.stored(&self.name).is_err() && self.subresource.is_empty() && named.is_empty() {
            let mut live = json!({
                "apiVersion": expected, "kind": self.kind.kind, "metadata": { "name": self.name },
            });
            if self.kind.namespaced {
                live["metadata"]["namespace"] = self.namespace.as_str().into();
            }
            let writer = Writer {
                manager: &options.manager,
                subresource: "",
                at: Utc::now(),
            };
            let new = applied(&live, &config, writer)?;
            match self.store_new(new, options.dry_run) {
                // Somebody else was faster: it is an update now.
                Err(refusal) if refusal.code == StatusCode::CONFLICT => {}
                created => return Ok(self.one(StatusCode::CREATED, &*created?)),
            }
        }
        let written = self.replace(options, |live, writer| {
            Ok((applied(live, &config, writer)?, false))
        })?;
        Ok(self.one(StatusCode::OK, &written))
    }

    /// Writes the replicas of a scale into the object that it belongs to.
    fn write_scale(
        &self,
        options: &Write,
        change: impl FnOnce(&Value) -> Result<Value>,
    ) -> Result<Arc<Value>> {
        self.replace(options, |live, _| {
            let scale = change(live)?;
            let replicas = at(&scale, &["spec", "replicas"])
                .cloned()
                .unwrap_or_else(|| 0.into());
            if replicas.as_i64().is_some_and(|replicas| replicas < 0) {
                let mut errors = Errors::default();
                errors.invalid(
                    "spec.replicas",
                    &replicas,
                    "must be greater than or equal to 0",
                );
                return Err(Refusal::invalid_kind(
                    "Scale",
                    "autoscaling",
                    &self.name,
                    errors,
                ));
            }
            let mut new = Value::clone(live);
            set(&mut new, &["spec", "replicas"], Some(replicas));
            for field in ["resourceVersion", "uid"] {
                set(
                    &mut new,
                    &["metadata", field],
                    at(&scale, &["metadata", field]).cloned(),
                );
            }
            Ok((new, true))
        })
    }

    // ── Delete ────────────────────────────────────────────────────────────

    fn deletion(&self, body: &Bytes) -> Result<Deletion> {
        const OPTIONS: &str = "io.k8s.apimachinery.pkg.apis.meta.v1.DeleteOptions";
        let mut options = json!({});
        if !body.is_empty() {
            let (mut sent, twice) = self.parse(body, "DeleteOptions", OPTIONS)?;
            // Clients send them in the version of the group they delete from.
            set(&mut sent, &["apiVersion"], None);
            let names = ("", "v1", "DeleteOptions", OPTIONS);
            options = self.decode(sent, twice, names, Validation::Ignore)?.0;
        }
        for field in ["propagationPolicy", "gracePeriodSeconds", "dryRun"] {
            let value = self.parameter(field);
            if value.is_empty() {
                continue;
            }
            let value = match field {
                "gracePeriodSeconds" => value.parse::<i64>().map(Value::from).map_err(|_| {
                    Refusal::bad_request(format!(
                        "gracePeriodSeconds has to be a number, not {value:?}"
                    ))
                })?,
                "dryRun" => json!([value]),
                _ => value.into(),
            };
            set(&mut options, &[field], Some(value));
        }
        let mut errors = Errors::default();
        let policies = ["Foreground", "Background", "Orphan", "nil"];
        let orphans = options.get("orphanDependents") == Some(&Value::Bool(true));
        let propagation = match text(&options, &["propagationPolicy"]) {
            "" if orphans => Propagation::Orphan,
            // As it was before there was a garbage collector.
            "" if self.kind.kind == "ReplicationController"
                && options.get("orphanDependents").is_none() =>
            {
                Propagation::Orphan
            }
            "" | "Background" => Propagation::Background,
            "Foreground" => Propagation::Foreground,
            "Orphan" => Propagation::Orphan,
            other => {
                errors.unsupported("propagationPolicy", &other.into(), &policies);
                Propagation::Background
            }
        };
        let dry_run = items(&options, &["dryRun"]);
        for value in dry_run.iter().filter(|value| **value != "All") {
            errors.unsupported("dryRun", value, &["All"]);
        }
        if !errors.0.is_empty() {
            return Err(Refusal::invalid_kind(
                "DeleteOptions",
                "meta.k8s.io",
                "",
                errors,
            ));
        }
        let precondition = |field: &str| {
            Some(text(&options, &["preconditions", field]).to_string())
                .filter(|text| !text.is_empty())
        };
        Ok(Deletion {
            grace_period: options.get("gracePeriodSeconds").and_then(Value::as_i64),
            propagation,
            uid: precondition("uid"),
            version: precondition("resourceVersion"),
            dry_run: !dry_run.is_empty(),
        })
    }

    fn delete(&self, body: &Bytes) -> Result<Response> {
        let how = self.deletion(body)?;
        let mut deleted = self
            .store
            .delete_object(self.kind, &self.namespace, &self.name, &how, Utc::now())
            .map_err(|error| match error {
                // About the kind and not the resource, as Kubernetes has it.
                ApiError::Conflict(why) => {
                    Refusal::conflict_on(self.kind.kind, "", &self.name, &why)
                }
                other => Refusal::from_store(other, self.kind, &self.name),
            })?;
        deleted.object = events::to_shown(deleted.object, self.kind);
        if self.kind.kind == "Namespace" && !deleted.gone && !how.dry_run {
            self.empty_later(self.name.clone());
        }
        if !deleted.gone || matches!(self.kind.kind, "Pod" | "Namespace") {
            return Ok(self.one(StatusCode::OK, &deleted.object));
        }
        let mut details = json!({
            "name": self.name, "kind": self.kind.plural,
            "uid": text(&deleted.object, &["metadata", "uid"]),
        });
        if !self.kind.group.is_empty() {
            details["group"] = self.kind.group.into();
        }
        let status = json!({
            "kind": "Status", "apiVersion": "v1", "metadata": {}, "status": "Success", "details": details,
        });
        Ok(self.answer.write(StatusCode::OK, &status))
    }

    /// Empties a namespace after [`NAMESPACE_GRACE`].
    fn empty_later(&self, name: String) {
        let store = self.store.clone();
        tokio::spawn(async move {
            tokio::time::sleep(NAMESPACE_GRACE).await;
            store.empty_namespace(&name, Utc::now());
        });
    }

    fn delete_collection(&self, body: &Bytes) -> Result<Response> {
        let how = self.deletion(body)?;
        let filter = Filter::read(self)?;
        let listed = self.store.list_objects(self.kind, &self.namespace, None);
        // The state of now is always known.
        let (version, mut objects) = listed.unwrap_or_default();
        for object in &mut objects {
            *object = events::to_shown(object.clone(), self.kind);
        }
        objects.retain(|object| filter.matches(object));
        for object in &mut objects {
            let place = |field: &str| text(object, &["metadata", field]).to_string();
            let (namespace, name) = (place("namespace"), place("name"));
            match self
                .store
                .delete_object(self.kind, &namespace, &name, &how, Utc::now())
            {
                Ok(deleted) if !deleted.gone => {
                    *object = events::to_shown(deleted.object, self.kind);
                }
                Ok(_) | Err(ApiError::NotFound { .. }) => {}
                Err(error) => return Err(Refusal::from_store(error, self.kind, &name)),
            }
        }
        let shown: Vec<&Arc<Value>> = objects.iter().collect();
        let body = self.list_body(&shown, json!({ "resourceVersion": version.to_string() }));
        Ok(self.answer.write(StatusCode::OK, &body))
    }

    // ── Pods ──────────────────────────────────────────────────────────────

    /// Puts a pod on a node.
    fn bind(&self, body: &Bytes) -> Result<Response> {
        let options = self.write_options("CreateOptions")?;
        let (sent, twice) = self.parse(body, "Binding", "io.k8s.api.core.v1.Binding")?;
        let names = ("", "v1", "Binding", "io.k8s.api.core.v1.Binding");
        let (binding, _) = self.decode(sent, twice, names, options.validation)?;
        self.check_names(&binding)?;
        let node = text(&binding, &["target", "name"]);
        let mut errors = Errors::default();
        if node.is_empty() {
            errors.required("target.name", "");
        }
        if !matches!(text(&binding, &["target", "kind"]), "" | "Node") {
            errors.unsupported(
                "target.kind",
                &binding["target"]["kind"],
                &["Node", "<empty>"],
            );
        }
        if !errors.0.is_empty() {
            return Err(Refusal::invalid_kind("Binding", "", &self.name, errors));
        }
        let conflict = |why: &str| Refusal::conflict_on("pods/binding", "", &self.name, why);
        let bound = self.store.change_object(
            self.kind,
            &self.namespace,
            &self.name,
            options.dry_run,
            |live, _| {
                let uid = text(&binding, &["metadata", "uid"]);
                if !uid.is_empty() && uid != text(live, &["metadata", "uid"]) {
                    return Err(conflict("the pod with this uid is not there any more"));
                }
                if at(live, &["metadata", "deletionTimestamp"]).is_some() {
                    let why = format!(
                        "pod {} is being deleted, cannot be assigned to a host",
                        self.name
                    );
                    return Err(conflict(&why));
                }
                let assigned = text(live, &["spec", "nodeName"]);
                if !assigned.is_empty() {
                    let why = format!("pod {} is already assigned to node {assigned:?}", self.name);
                    return Err(conflict(&why));
                }
                let mut pod = Value::clone(live);
                set(&mut pod, &["spec", "nodeName"], Some(node.into()));
                for field in ["labels", "annotations"] {
                    for (key, value) in json::entries(&binding, &["metadata", field]) {
                        set(&mut pod, &["metadata", field, key], Some(value.clone()));
                    }
                }
                set_condition(
                    &mut pod,
                    json!({ "type": "PodScheduled", "status": "True" }),
                );
                Ok(pod)
            },
        );
        bound.map_err(self.refused(&self.name))??;
        Ok(self.answer.write(StatusCode::CREATED, &created_status()))
    }

    /// Deletes a pod for somebody who wants its node to be empty, if the
    /// disruption budget of the pod allows it
    /// (`pkg/registry/core/pod/storage/eviction.go`).
    fn evict(&self, body: &Bytes) -> Result<Response> {
        let options = self.write_options("CreateOptions")?;
        let (sent, twice) = self.parse(body, "Eviction", "io.k8s.api.policy.v1.Eviction")?;
        let names = ("policy", "v1", "Eviction", "io.k8s.api.policy.v1.Eviction");
        let (eviction, _) = self.decode(sent, twice, names, options.validation)?;
        self.check_names(&eviction)?;
        let wanted = at(&eviction, &["deleteOptions"])
            .cloned()
            .unwrap_or(json!({}));
        let precondition = |field: &str| {
            Some(text(&wanted, &["preconditions", field]).to_string())
                .filter(|text| !text.is_empty())
        };
        let mut how = Deletion {
            grace_period: wanted.get("gracePeriodSeconds").and_then(Value::as_i64),
            uid: precondition("uid"),
            version: precondition("resourceVersion"),
            dry_run: options.dry_run || !items(&wanted, &["dryRun"]).is_empty(),
            ..Deletion::default()
        };
        let pod = self.stored(&self.name)?;
        let phase = text(&pod, &["status", "phase"]);
        let ended = matches!(phase, "Succeeded" | "Failed")
            || at(&pod, &["metadata", "deletionTimestamp"]).is_some();
        // Nobody misses a pod that does not run, as long as it does not. A pod
        // that has changed since is looked at again by whoever asked.
        let mut budget = None;
        let mut bound = phase == "Pending" && !ended;
        if !ended && !bound {
            budget = self.budget_of(&pod)?;
            if let Some(budget) = &budget {
                let ready = items(&pod, &["status", "conditions"])
                    .iter()
                    .any(|c| c["type"] == "Ready" && c["status"] == "True");
                if !ready && allows_sick_pods(budget) {
                    bound = true;
                } else {
                    self.take_from(budget, how.dry_run)?;
                }
            }
        }
        let by_client = how.version.is_some();
        if bound && !by_client {
            how.version = Some(text(&pod, &["metadata", "resourceVersion"]).into());
        }
        self.evict_now(how).map_err(|refusal| match &budget {
            Some(budget) if bound && !by_client && refusal.code == StatusCode::CONFLICT => {
                Refusal::budget_is_processed(text(budget, &["metadata", "name"]))
            }
            _ => refusal,
        })?;
        Ok(self.answer.write(StatusCode::CREATED, &created_status()))
    }

    /// Notes on the pod why it goes, and deletes it.
    fn evict_now(&self, mut how: Deletion) -> Result<()> {
        let conflict = |why: &str| Refusal::conflict_on("Pod", "", &self.name, why);
        if !how.dry_run {
            let noted = self.store.change_object(
                self.kind,
                &self.namespace,
                &self.name,
                false,
                |live, _| {
                    crate::store::check_preconditions(live, &how).map_err(|e| match e {
                        ApiError::Conflict(why) => conflict(&why),
                        other => Refusal::from_store(other, self.kind, &self.name),
                    })?;
                    let mut pod = Value::clone(live);
                    set_condition(
                        &mut pod,
                        json!({
                            "type": "DisruptionTarget", "status": "True",
                            "reason": "EvictionByEvictionAPI", "message": "Eviction API: evicting",
                        }),
                    );
                    Ok::<_, Refusal>(pod)
                },
            );
            let noted = noted.map_err(self.refused(&self.name))??;
            if how.version.is_some() {
                how.version = Some(text(&noted, &["metadata", "resourceVersion"]).into());
            }
        }
        self.store
            .delete_object(self.kind, &self.namespace, &self.name, &how, Utc::now())
            .map_err(|error| match error {
                ApiError::Conflict(why) => conflict(&why),
                other => Refusal::from_store(other, self.kind, &self.name),
            })?;
        Ok(())
    }

    /// The disruption budget that is about a pod.
    fn budget_of(&self, pod: &Value) -> Result<Option<Arc<Value>>> {
        let none = json!({});
        let labels = at(pod, &["metadata", "labels"]).unwrap_or(&none);
        let listed = self.store.list_objects(budgets(), &self.namespace, None);
        let (_, mut all) = listed.unwrap_or_default();
        all.retain(|budget| {
            at(budget, &["spec", "selector"]).is_some_and(|selector| selects(selector, labels))
        });
        if all.len() > 1 {
            return Err(Refusal::internal(
                "This pod has more than one PodDisruptionBudget, which the eviction subresource \
                 does not support.",
            ));
        }
        Ok(all.pop())
    }

    /// Counts the pod as missing in the status of its budget, if one more may
    /// be. The controller takes it from the list when the pod is gone.
    fn take_from(&self, budget: &Value, dry_run: bool) -> Result<()> {
        const MOST: usize = 2000;
        let kind = budgets();
        let name = text(budget, &["metadata", "name"]);
        let taken = self
            .store
            .change_object(kind, &self.namespace, name, dry_run, |live, _| {
                let status = |field: &str| {
                    at(live, &["status", field])
                        .and_then(Value::as_i64)
                        .unwrap_or_default()
                };
                let generation = at(live, &["metadata", "generation"]).and_then(Value::as_i64);
                if status("observedGeneration") < generation.unwrap_or_default() {
                    return Err(Refusal::budget_is_processed(name));
                }
                let left = status("disruptionsAllowed");
                if left < 0 {
                    let why = "pdb disruptions allowed is negative";
                    return Err(Refusal::forbidden(kind, name, why));
                }
                if json::entries(live, &["status", "disruptedPods"]).count() > MOST {
                    let why = "DisruptedPods map too big - too many evictions not confirmed by \
                         PDB controller";
                    return Err(Refusal::forbidden(kind, name, why));
                }
                if left == 0 {
                    let (healthy, desired) = (status("currentHealthy"), status("desiredHealthy"));
                    return Err(Refusal::budget_is_spent(name, healthy, desired));
                }
                let mut budget = Value::clone(live);
                set(&mut budget, &["status", "disruptionsAllowed"], Some((left - 1).into()));
                let now: Value = decode::write_time(Utc::now()).into();
                set(&mut budget, &["status", "disruptedPods", &self.name], Some(now.clone()));
                if left == 1 {
                    let mut conditions = items(live, &["status", "conditions"]).to_vec();
                    conditions.retain(|c| c["type"] != "DisruptionAllowed");
                    conditions.push(json!({
                        "type": "DisruptionAllowed", "status": "False", "reason": "InsufficientPods",
                        "message": "", "observedGeneration": status("observedGeneration"),
                        "lastTransitionTime": now,
                    }));
                    set(&mut budget, &["status", "conditions"], Some(conditions.into()));
                }
                let writer = Writer {
                    manager: "kube-apiserver",
                    subresource: "status",
                    at: Utc::now(),
                };
                track(live, &mut budget, kind, writer);
                Ok(budget)
            });
        taken
            .map_err(|error| Refusal::from_store(error, kind, name))?
            .map(|_| ())
    }
}

fn budgets() -> &'static Kind {
    super::kinds::by_kind("PodDisruptionBudget").expect("it is in the table of kinds")
}

/// Whether a pod that is not ready may go without being counted.
fn allows_sick_pods(budget: &Value) -> bool {
    let status = |field: &str| {
        at(budget, &["status", field])
            .and_then(Value::as_i64)
            .unwrap_or_default()
    };
    let (healthy, desired) = (status("currentHealthy"), status("desiredHealthy"));
    text(budget, &["spec", "unhealthyPodEvictionPolicy"]) == "AlwaysAllow"
        || healthy >= desired && desired > 0
}

fn created_status() -> Value {
    json!({ "kind": "Status", "apiVersion": "v1", "metadata": {}, "status": "Success", "code": 201 })
}

/// Sets a condition of a pod, with the time of now.
fn set_condition(pod: &mut Value, mut condition: Value) {
    condition["lastTransitionTime"] = decode::write_time(Utc::now()).into();
    let mut conditions = items(pod, &["status", "conditions"]).to_vec();
    conditions.retain(|other| other["type"] != condition["type"]);
    conditions.push(condition);
    set(pod, &["status", "conditions"], Some(conditions.into()));
}

fn with_defaults(object: &mut Value, kind: &Kind) {
    defaults::set_defaults(object, kind);
    decode::normalise(object, &root(kind.object));
}

/// What a patched object that cannot be decoded is answered with.
fn as_wrong_patch(refusal: &Refusal) -> Refusal {
    if refusal.code != StatusCode::BAD_REQUEST {
        return refusal.clone();
    }
    let status = refusal.status();
    let message = text(&status, &["message"]);
    let why = message.split_once(": ").map_or(message, |(_, why)| why);
    let mut errors = Errors::default();
    errors.invalid("patch", &"".into(), why);
    Refusal::invalid_kind("", "", "", errors)
}

// ── Scale ─────────────────────────────────────────────────────────────────────

const SCALE: (&str, &str, &str, &str) = (
    "autoscaling",
    "v1",
    "Scale",
    "io.k8s.api.autoscaling.v1.Scale",
);

/// The scale of a deployment, a replica set or a stateful set.
fn scale_of(object: &Value) -> Value {
    let mut metadata = json!({});
    for field in [
        "name",
        "namespace",
        "uid",
        "resourceVersion",
        "creationTimestamp",
    ] {
        set(
            &mut metadata,
            &[field],
            at(object, &["metadata", field]).cloned(),
        );
    }
    let replicas = |part: &str| at(object, &[part, "replicas"]).cloned();
    let mut spec = json!({});
    set(
        &mut spec,
        &["replicas"],
        replicas("spec").filter(|replicas| *replicas != 0),
    );
    let mut status = json!({ "replicas": replicas("status").unwrap_or_else(|| 0.into()) });
    if let Some(selector) = at(object, &["spec", "selector"]) {
        // That of a replication controller is only labels.
        let labels = json!({ "matchLabels": selector });
        let selector = prepare::selector_text(match text(object, &["kind"]) {
            "ReplicationController" => &labels,
            _ => selector,
        });
        if !selector.is_empty() {
            status["selector"] = selector.into();
        }
    }
    json!({
        "kind": "Scale", "apiVersion": "autoscaling/v1", "metadata": metadata, "spec": spec, "status": status,
    })
}

// ── Lists ─────────────────────────────────────────────────────────────────────

/// Where an object is in a list.
fn place(object: &Value) -> (String, String) {
    let part = |field: &str| text(object, &["metadata", field]).to_string();
    (part("namespace"), part("name"))
}

fn write_token(version: u64, (namespace, name): &(String, String)) -> String {
    let token =
        json!({ "v": "meta.k8s.io/v1", "rv": version, "start": format!("{namespace}/{name}\0") });
    let token = base64::encode(token.to_string().as_bytes());
    token
        .trim_end_matches('=')
        .replace('+', "-")
        .replace('/', "_")
}

fn read_token(token: &str) -> Result<(u64, (String, String))> {
    let wrong = || Refusal::bad_request("invalid continue token: continue key is not valid");
    let mut padded = token.replace('-', "+").replace('_', "/");
    padded.extend(std::iter::repeat_n(
        '=',
        padded.len().next_multiple_of(4) - padded.len(),
    ));
    let bytes = base64::decode(&padded).map_err(|_| wrong())?;
    let token: Value = serde_json::from_slice(&bytes).map_err(|_| wrong())?;
    let version = token["rv"].as_u64().ok_or_else(wrong)?;
    let start = text(&token, &["start"]).trim_end_matches('\0');
    let (namespace, name) = start.split_once('/').ok_or_else(wrong)?;
    Ok((version, (namespace.into(), name.into())))
}

/// The selectors of a list.
struct Filter {
    kind: &'static Kind,
    labels: LabelSelector,
    fields: FieldSelector,
}

/// The fields besides the names that the objects of a kind can be chosen by.
fn selectable(kind: &Kind) -> &'static [&'static str] {
    match kind.kind {
        "Pod" => &[
            "spec.nodeName",
            "spec.restartPolicy",
            "spec.schedulerName",
            "spec.serviceAccountName",
            "spec.hostNetwork",
            "status.phase",
            "status.podIP",
            "status.nominatedNodeName",
        ],
        "Event" if kind.group == events::GROUP => &[
            "regarding.kind",
            "regarding.namespace",
            "regarding.name",
            "regarding.uid",
            "regarding.apiVersion",
            "regarding.resourceVersion",
            "regarding.fieldPath",
            "reason",
            "reportingController",
            "type",
        ],
        "Event" => &[
            "involvedObject.kind",
            "involvedObject.namespace",
            "involvedObject.name",
            "involvedObject.uid",
            "involvedObject.apiVersion",
            "involvedObject.resourceVersion",
            "involvedObject.fieldPath",
            "reason",
            "reportingComponent",
            "source",
            "type",
        ],
        "Secret" => &["type"],
        "Namespace" => &["status.phase"],
        "Node" => &["spec.unschedulable"],
        "Service" => &["spec.clusterIP", "spec.type"],
        "ReplicaSet" | "ReplicationController" => &["status.replicas"],
        "Job" => &["status.successful"],
        _ => &[],
    }
}

impl Filter {
    fn read(call: &Call) -> Result<Self> {
        let labels =
            LabelSelector::parse(call.parameter("labelSelector")).map_err(Refusal::bad_request)?;
        let fields =
            FieldSelector::parse(call.parameter("fieldSelector")).map_err(Refusal::bad_request)?;
        let more = selectable(call.kind);
        for requirement in &fields.requirements {
            let field = requirement.field.as_str();
            if matches!(field, "metadata.name" | "metadata.namespace") || more.contains(&field) {
                continue;
            }
            return Err(Refusal::bad_request(if more.is_empty() {
                format!(
                    "{field:?} is not a known field selector: only \"metadata.name\", \"metadata.namespace\""
                )
            } else {
                format!("field label not supported: {field}")
            }));
        }
        Ok(Self {
            kind: call.kind,
            labels,
            fields,
        })
    }

    fn is_empty(&self) -> bool {
        self.labels.requirements.is_empty() && self.fields.requirements.is_empty()
    }

    fn matches(&self, object: &Value) -> bool {
        if !self.labels.requirements.is_empty() {
            let labels: BTreeMap<String, String> = json::entries(object, &["metadata", "labels"])
                .map(|(key, value)| (key.clone(), value.as_str().unwrap_or_default().to_string()))
                .collect();
            if !self.labels.matches(&labels) {
                return false;
            }
        }
        self.fields.requirements.iter().all(|requirement| {
            let found = self.field(object, &requirement.field);
            match &requirement.op {
                FieldOp::Equals(wanted) => found == *wanted,
                FieldOp::NotEquals(other) => found != *other,
            }
        })
    }

    /// The value of a field as text, "" for one that is not set.
    fn field(&self, object: &Value, field: &str) -> String {
        let path: Vec<&str> = match (self.kind.kind, field) {
            ("Job", "status.successful") => vec!["status", "succeeded"],
            ("Event", "source") if text(object, &["source", "component"]).is_empty() => {
                vec!["reportingComponent"]
            }
            ("Event", "source") => vec!["source", "component"],
            _ => field.split('.').collect(),
        };
        match at(object, &path) {
            Some(Value::String(text)) => text.clone(),
            Some(Value::Null) | None => match field {
                "spec.hostNetwork" | "spec.unschedulable" => "false".into(),
                "status.replicas" | "status.successful" => "0".into(),
                _ => String::new(),
            },
            Some(other) => other.to_string(),
        }
    }
}

// ── Watch ─────────────────────────────────────────────────────────────────────

/// How often a watch that wants bookmarks gets one.
const BOOKMARKS: Duration = Duration::from_secs(60);

/// How long a watch lasts if its client does not say: between half an hour and
/// an hour, so that not all of them come back at once.
fn default_timeout() -> Duration {
    Duration::from_secs(1800 + u64::from(uuid::Uuid::new_v4().as_fields().1) % 1800)
}

struct Watch {
    call: Call,
    filter: Filter,
    latest: tokio::sync::watch::Receiver<u64>,
    /// All changes up to this version have been sent.
    seen: u64,
    waiting: VecDeque<Bytes>,
    bookmarks: bool,
    next_bookmark: tokio::time::Instant,
    end: tokio::time::Instant,
    /// Whether the columns of the table have been sent.
    has_columns: bool,
    ended: bool,
}

impl Call {
    fn watch(self, filter: Filter) -> Result<Response> {
        let asked = self.number("resourceVersion")?.unwrap_or_default();
        let timeout = self
            .number("timeoutSeconds")?
            .filter(|seconds| *seconds != 0);
        let timeout = timeout.map_or_else(default_timeout, |seconds| {
            Duration::from_secs(seconds.min(86400))
        });
        let initial = self.parameter("sendInitialEvents").to_string();
        if !initial.is_empty() && self.parameter("resourceVersionMatch") != "NotOlderThan" {
            let mut errors = Errors::default();
            errors.forbidden(
                "resourceVersionMatch",
                "sendInitialEvents requires setting resourceVersionMatch to NotOlderThan",
            );
            return Err(Refusal::invalid_kind(
                "ListOptions",
                "meta.k8s.io",
                "",
                errors,
            ));
        }
        let now = tokio::time::Instant::now();
        let mut watch = Watch {
            latest: self.store.latest(),
            bookmarks: self.flag("allowWatchBookmarks"),
            filter,
            seen: asked,
            waiting: VecDeque::new(),
            next_bookmark: now + BOOKMARKS,
            end: now + timeout,
            has_columns: false,
            ended: false,
            call: self,
        };
        // Without a version, what is there comes first as if it was new.
        let from_now = initial == "false" && asked == 0;
        if initial == "true" || asked == 0 {
            // The state of now is always known.
            let listed =
                watch
                    .call
                    .store
                    .list_objects(watch.call.kind, &watch.call.namespace, None);
            let (version, objects) = listed.unwrap_or_default();
            watch.seen = version;
            if !from_now {
                for object in objects {
                    let object = &events::to_shown(object, watch.call.kind);
                    if !watch.filter.matches(object) {
                        continue;
                    }
                    let line = watch.line("ADDED", object);
                    watch.waiting.push_back(line);
                }
                if initial == "true" && watch.bookmarks {
                    let line = watch.bookmark(true);
                    watch.waiting.push_back(line);
                }
            }
        }
        let body = futures::stream::unfold(watch, |mut watch| async move {
            let line = watch.next().await?;
            Some((Ok::<_, std::convert::Infallible>(line), watch))
        });
        let headers = [
            (header::CONTENT_TYPE, "application/json"),
            (header::CACHE_CONTROL, "no-cache, private"),
        ];
        Ok((headers, Body::from_stream(body)).into_response())
    }
}

impl Watch {
    /// The next line, `None` when the watch is over.
    async fn next(&mut self) -> Option<Bytes> {
        loop {
            if let Some(line) = self.waiting.pop_front() {
                return Some(line);
            }
            if self.ended {
                return None;
            }
            // From here on a new change wakes the wait below.
            self.latest.borrow_and_update();
            match self
                .call
                .store
                .changes_since(self.call.kind, &self.call.namespace, self.seen)
            {
                Ok((version, changes)) => {
                    self.seen = version;
                    for change in changes {
                        if let Some(line) = self.event(&change) {
                            self.waiting.push_back(line);
                        }
                    }
                    if !self.waiting.is_empty() {
                        continue;
                    }
                }
                Err(Forgotten { oldest }) => {
                    let why = format!("too old resource version: {} ({oldest})", self.seen);
                    self.ended = true;
                    return Some(line("ERROR", &Refusal::expired(why).status()));
                }
            }
            tokio::select! {
                changed = self.latest.changed() => {
                    // The store is gone, and nothing will change any more.
                    if changed.is_err() {
                        return None;
                    }
                }
                () = tokio::time::sleep_until(self.next_bookmark), if self.bookmarks => {
                    self.next_bookmark += BOOKMARKS;
                    return Some(self.bookmark(false));
                }
                () = tokio::time::sleep_until(self.end) => {
                    self.ended = true;
                    return self.bookmarks.then(|| self.bookmark(false));
                }
            }
        }
    }

    /// What a change is for this watch: one that makes an object match is an
    /// addition, and one after which it does not is a deletion.
    fn event(&mut self, change: &Change) -> Option<Bytes> {
        let shown = |object: &Arc<Value>| events::to_shown(object.clone(), self.call.kind);
        let (object, before) = (shown(&change.object), change.before.as_ref().map(shown));
        let deleted = matches!(change.event_type, WatchEventType::Deleted);
        let is = !deleted && self.filter.matches(&object);
        let was = before
            .as_ref()
            .is_some_and(|before| self.filter.matches(before));
        match (was, is) {
            (false, false) => None,
            (false, true) => Some(self.line("ADDED", &object)),
            (true, true) => Some(self.line("MODIFIED", &object)),
            (true, false) if deleted => Some(self.line("DELETED", &object)),
            (true, false) => {
                let mut before = before.as_deref().cloned().unwrap_or_default();
                let version = change.version.to_string();
                set(
                    &mut before,
                    &["metadata", "resourceVersion"],
                    Some(version.into()),
                );
                Some(self.line("DELETED", &before))
            }
        }
    }

    fn line(&mut self, event: &str, object: &Value) -> Bytes {
        let object = match self.call.answer.form {
            Form::Object => return line(event, object),
            Form::Partial => table::partial(object),
            Form::Table => {
                let metadata =
                    json!({ "resourceVersion": at(object, &["metadata", "resourceVersion"]) });
                let mut table = table::table(
                    self.call.kind,
                    [object],
                    metadata,
                    self.call.include(),
                    Utc::now(),
                );
                if self.has_columns {
                    table["columnDefinitions"] = Value::Null;
                }
                self.has_columns = true;
                table
            }
        };
        line(event, &object)
    }

    /// Says that everything up to a version has been sent.
    fn bookmark(&mut self, end_of_initial: bool) -> Bytes {
        let mut metadata =
            json!({ "resourceVersion": self.seen.to_string(), "creationTimestamp": null });
        if end_of_initial {
            metadata["annotations"] = json!({ "k8s.io/initial-events-end": "true" });
        }
        let (kind, version) = (self.call.kind.kind, self.call.kind.api_version());
        let mut object = json!({ "kind": kind, "apiVersion": version, "metadata": metadata });
        // A client reads it as the type it watches, where more is required.
        decode::normalise(&mut object, &root(self.call.kind.object));
        object["metadata"]["creationTimestamp"] = Value::Null;
        match self.call.answer.form {
            Form::Object => line("BOOKMARK", &object),
            _ => self.line("BOOKMARK", &object),
        }
    }
}

fn line(event: &str, object: &Value) -> Bytes {
    format!("{{\"type\":\"{event}\",\"object\":{object}}}\n").into()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The paths of the kinds are made of a table. These are spelled out, as a
    /// client has them (`{ns}` and `{name}` stand for names).
    const PATHS: &[(&str, &str)] = &[
        ("/api/v1/namespaces", "NamespaceList"),
        ("/api/v1/namespaces/{name}", "Namespace"),
        ("/api/v1/namespaces/{ns}/pods", "PodList"),
        ("/api/v1/namespaces/{ns}/services", "ServiceList"),
        ("/api/v1/namespaces/{ns}/configmaps", "ConfigMapList"),
        ("/api/v1/namespaces/{ns}/secrets", "SecretList"),
        ("/api/v1/nodes", "NodeList"),
        ("/api/v1/persistentvolumes", "PersistentVolumeList"),
        (
            "/apis/apps/v1/namespaces/{ns}/deployments",
            "DeploymentList",
        ),
        (
            "/apis/apps/v1/namespaces/{ns}/statefulsets",
            "StatefulSetList",
        ),
        ("/apis/apps/v1/namespaces/{ns}/daemonsets", "DaemonSetList"),
        ("/apis/batch/v1/namespaces/{ns}/jobs", "JobList"),
        ("/apis/batch/v1/namespaces/{ns}/cronjobs", "CronJobList"),
        (
            "/apis/networking.k8s.io/v1/namespaces/{ns}/ingresses",
            "IngressList",
        ),
        (
            "/apis/networking.k8s.io/v1/namespaces/{ns}/networkpolicies",
            "NetworkPolicyList",
        ),
        ("/apis/storage.k8s.io/v1/storageclasses", "StorageClassList"),
        (
            "/apis/rbac.authorization.k8s.io/v1/namespaces/{ns}/roles",
            "RoleList",
        ),
        (
            "/apis/rbac.authorization.k8s.io/v1/clusterroles",
            "ClusterRoleList",
        ),
    ];

    #[tokio::test]
    async fn every_path_has_its_kind() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let app = crate::router(crate::new_state());
        tokio::spawn(async move { axum::serve(listener, app).await });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        for (path, kind) in PATHS {
            let path = path.replace("{ns}", "default").replace("{name}", "default");
            let answer = client.get(format!("{url}{path}")).send().await.unwrap();
            let answer: Value = answer.json().await.unwrap();
            assert_eq!(answer["kind"], *kind, "{path}: {answer}");
        }
    }

    #[test]
    fn a_token_leads_back_to_its_place() {
        for place in [("", "node-a"), ("demo", "web"), ("a", "b.c-d")] {
            let place = (place.0.to_string(), place.1.to_string());
            assert_eq!(read_token(&write_token(7, &place)).unwrap(), (7, place));
        }
        for wrong in ["a", "????", "e30"] {
            assert!(read_token(wrong).is_err(), "{wrong}");
        }
    }
}
