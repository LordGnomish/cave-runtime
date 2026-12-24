// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
use anyhow::{Context, Result};
use cave_core::config::ServerConfig;
use cave_core::data_dir;
use clap::ValueEnum;
use colored::Colorize;
use reqwest::{Client, Method, StatusCode, Url, header, redirect};
use serde_json::Value;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::time::Duration;
use std::{fmt, fs, io};

#[derive(ValueEnum, Clone, Debug)]
pub enum Format {
    /// ASCII table (default)
    Table,
    /// Pretty-printed JSON
    Json,
    /// YAML
    Yaml,
}

/// The server to ask when neither `--server` nor `CAVE_SERVER` names one: where
/// `cave-runtime` listens without `--bind` and `--port`.
pub fn default_server() -> String {
    let listens = ServerConfig::default();
    format!("http://{}:{}", listens.host, listens.port)
}

/// The addresses of this computer that `server` stands for: two for
/// `localhost`, and none if other computers have the address.
///
/// Of the names only `localhost` is one of this computer. What another name
/// stands for is up to a name server, and can be something else the next time
/// it is asked.
fn addresses_here(server: &str) -> Vec<SocketAddr> {
    let Ok(url) = Url::parse(server) else {
        return vec![];
    };
    let Some(port) = url.port_or_known_default() else {
        return vec![];
    };
    let host = url.host_str().unwrap_or_default();
    // Brackets are around an IPv6 address.
    let ips = match host.trim_matches(['[', ']']).parse::<IpAddr>() {
        Ok(ip) if ip.to_canonical().is_loopback() => vec![ip.to_canonical()],
        Err(_) if host == "localhost" => vec![LOCALHOST, Ipv6Addr::LOCALHOST.into()],
        _ => vec![],
    };
    let at_port = |ip| SocketAddr::new(ip, port);
    ips.into_iter().map(at_port).collect()
}

/// Whether `server` has an address that only this computer has.
pub fn is_this_computer(server: &str) -> bool {
    !addresses_here(server).is_empty()
}

/// What `localhost` is here, whatever a name server says, unless there is a
/// token for `::1`: where the server listens that is told nothing else.
/// Somebody else can have the port on the other one.
const LOCALHOST: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

/// Whether two URLs have the scheme, the host and the port in common.
fn same_server(one: &str, other: &str) -> bool {
    match (Url::parse(one), Url::parse(other)) {
        (Ok(one), Ok(other)) => one.origin() == other.origin(),
        _ => false,
    }
}

/// Follows an answer that sends a request on within the server that has given
/// it, ten times at most. Another server is one that nobody has named: neither
/// what is in the request nor what goes along with it is for that one.
fn within_one_server() -> redirect::Policy {
    let limited = redirect::Policy::limited(10);
    redirect::Policy::custom(move |attempt| match attempt.previous().first() {
        Some(asked) if same_server(asked.as_str(), attempt.url().as_str()) => {
            limited.redirect(attempt)
        }
        _ => attempt.stop(),
    })
}

/// A client for `server`, with `localhost` as the address that name stands for.
fn client(server: &str, localhost: IpAddr) -> Client {
    let mut client = Client::builder().redirect(within_one_server());
    if is_this_computer(server) {
        // For a proxy this address is one of its own. The port is the one in
        // the URL.
        client = client
            .no_proxy()
            .resolve("localhost", SocketAddr::new(localhost, 0));
    }
    client.build().expect("an HTTP client")
}

/// An answer of the server that is not 2xx.
#[derive(Debug)]
pub struct HttpError {
    pub status: StatusCode,
    /// What the server says about it, or else the path it was asked for.
    pub message: String,
    /// What to do about it, where that is known.
    pub advice: Option<String>,
}

impl fmt::Display for HttpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "HTTP {}: {}", self.status, self.message)?;
        match &self.advice {
            Some(advice) => write!(f, " — {advice}"),
            None => Ok(()),
        }
    }
}

impl std::error::Error for HttpError {}

/// Max number of follow-the-leader retries on `503 + Location`.
/// Matches the production sweep-011 `Backoff::Exponential` shape
/// (base 100 ms, cap 2 s) inlined to avoid a cave-kernel dep just
/// for this hop.
const RAFT_LEADER_REDIRECT_MAX_RETRIES: u8 = 3;
const RAFT_LEADER_REDIRECT_BASE: Duration = Duration::from_millis(100);
const RAFT_LEADER_REDIRECT_CAP: Duration = Duration::from_secs(2);

fn raft_backoff_delay(attempt: u8) -> Duration {
    // 100ms, 200ms, 400ms, 800ms, ... capped at 2s.
    let factor = 1u32 << attempt.min(6);
    let raw = RAFT_LEADER_REDIRECT_BASE
        .checked_mul(factor)
        .unwrap_or(RAFT_LEADER_REDIRECT_CAP);
    raw.min(RAFT_LEADER_REDIRECT_CAP)
}

/// Strip the path/query off `leader_url` so we can stitch the
/// caller's original path onto it. A leader header normally looks
/// like `https://10.0.0.2:6443` (origin only); we tolerate trailing
/// slashes and paths defensively.
fn leader_origin(raw: &str) -> Option<String> {
    let url = reqwest::Url::parse(raw).ok()?;
    let scheme = url.scheme();
    let host = url.host_str()?;
    let port = url.port().map(|p| format!(":{p}")).unwrap_or_default();
    Some(format!("{scheme}://{host}{port}"))
}

// ── HTTP client ───────────────────────────────────────────────────────────────

/// The way to a token that is always open.
const GIVE_A_TOKEN: &str = "set CAVE_TOKEN or --token";

/// What the token of a server on this computer is found by.
const NAME_THE_SERVER: &str = "name the address of cave-runtime with --server, and its data \
                               folder, if it has another one, in CAVE_DATA_DIR";

/// The token in `file`, if there is one.
fn token_in(file: &Path) -> io::Result<Option<String>> {
    let text = match fs::read_to_string(file) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        text => text?,
    };
    let token = text.trim();
    // Nothing else can stand in a header.
    let is_one = !token.is_empty() && token.bytes().all(|byte| byte.is_ascii_graphic());
    Ok(is_one.then(|| token.to_owned()))
}

/// What a request has to show. All of it goes into one header, so it is one
/// thing.
enum Credentials {
    None,
    Token(String),
    /// The address that was named, with a user, a password or both in it.
    InAddress(Url),
}

/// `server` without a user and a password, and the whole address if it has
/// any.
fn without_password(server: String) -> (String, Option<Url>) {
    let Ok(whole) = Url::parse(&server) else {
        return (server, None);
    };
    if whole.username().is_empty() && whole.password().is_none() {
        return (server, None);
    }
    let mut bare = whole.clone();
    // An address with a user can also be without one.
    let _ = bare.set_username("");
    let _ = bare.set_password(None);
    // What it is asked for starts with a slash.
    let bare = bare.as_str().trim_end_matches('/').to_owned();
    (bare, Some(whole))
}

/// The text of an error in JSON, as etcd's gateway and the Kubernetes API answer
/// (`{"code": 5, "message": ".."}`), and any other answer as it is.
fn message_in(answer: &str) -> String {
    let json = serde_json::from_str::<Value>(answer).unwrap_or_default();
    match json["message"].as_str() {
        Some(message) if !message.is_empty() => message.to_owned(),
        _ => answer.to_owned(),
    }
}

/// `url` for a message. In one that is no address, what stands before an `@` can
/// be a password that was not written as it has to be.
fn shown(url: &str) -> &str {
    match url.rsplit_once('@') {
        Some((_, rest)) if Url::parse(url).is_err() => rest,
        _ => url,
    }
}

pub struct ApiClient {
    client: Client,
    /// The address without what is secret in it.
    base_url: String,
    credentials: Credentials,
    /// What to do when the server wants a token, or another one.
    advice: String,
    format: Format,
}

impl ApiClient {
    /// A client for the server at `base_url`, with the token somebody gave for
    /// it. One that is empty is none. A user and a password in the address come
    /// first.
    pub fn new(base_url: String, token: Option<String>, format: Format) -> Self {
        let (base_url, with_password) = without_password(base_url);
        let token = token.filter(|token| !token.is_empty());
        let (credentials, advice) = match (with_password, token) {
            (Some(address), _) => {
                let reason = "the user and the password in the address go to the server, and no \
                              token beside them: take them out";
                let advice = format!("{reason}, and {GIVE_A_TOKEN}");
                (Credentials::InAddress(address), advice)
            }
            (None, Some(token)) => (Credentials::Token(token), GIVE_A_TOKEN.into()),
            (None, None) => (Credentials::None, GIVE_A_TOKEN.into()),
        };
        Self {
            client: client(&base_url, LOCALHOST),
            base_url,
            credentials,
            advice,
            format,
        }
    }

    /// The address of the server, without what is secret in it.
    pub fn server(&self) -> &str {
        &self.base_url
    }

    /// Takes the token that `cave-runtime` keeps in `data_dir` for whoever is
    /// at the same computer, if nothing else was given. It is for one address
    /// and one port: what is at another one can be somebody else's.
    pub fn or_local_token(mut self, data_dir: Option<PathBuf>) -> Self {
        let folder = match data_dir {
            Some(folder) if matches!(self.credentials, Credentials::None) => folder,
            _ => return self,
        };
        let mut unreadable = None;
        let mut missing = vec![];
        for address in addresses_here(&self.base_url) {
            let file = folder.join(data_dir::local_token(address));
            let name = file.display();
            match token_in(&file) {
                Ok(Some(token)) => {
                    self.advice = format!(
                        "the server does not take the token in {name}: {NAME_THE_SERVER}, or \
                         {GIVE_A_TOKEN}"
                    );
                    self.credentials = Credentials::Token(token);
                    self.client = client(&self.base_url, address.ip());
                    return self;
                }
                Ok(None) => missing.push(name.to_string()),
                Err(e) => {
                    unreadable.get_or_insert(format!(
                        "cannot read the token in {name} ({e}): run cavectl as the user who runs \
                         cave-runtime, or {GIVE_A_TOKEN}"
                    ));
                }
            }
        }
        self.advice = if let Some(unreadable) = unreadable {
            unreadable
        } else if missing.is_empty() {
            let folder = folder.display();
            format!("a token in {folder} is only for a server on this computer: {GIVE_A_TOKEN}")
        } else {
            let missing = missing.join(" or ");
            format!("there is no token in {missing}: {NAME_THE_SERVER}, or {GIVE_A_TOKEN}")
        };
        self
    }

    /// A request to `url`. What this has to show is for the server that was
    /// named, and for no other address that one sends a request on to.
    fn request(&self, method: Method, url: &str) -> reqwest::RequestBuilder {
        let mut address = match Url::parse(url) {
            Ok(address) if same_server(url, &self.base_url) => address,
            // One that is no address is an error that the request has.
            _ => return self.client.request(method, url),
        };
        match &self.credentials {
            Credentials::None => self.client.request(method, address),
            Credentials::Token(token) => self.client.request(method, address).bearer_auth(token),
            Credentials::InAddress(named) => {
                let _ = address.set_username(named.username());
                let _ = address.set_password(named.password());
                // This makes a header of them, and takes them out again.
                self.client.request(method, address)
            }
        }
    }

    /// What to do about an answer that is not 2xx.
    fn advice(&self, resp: &reqwest::Response) -> Option<String> {
        let url = resp.url();
        match resp.status() {
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
                if !same_server(url.as_str(), &self.base_url) =>
            {
                let server = url.origin().ascii_serialization();
                Some(format!(
                    "the request was sent on to {server}, where no token goes: ask that one with \
                     --server, and {GIVE_A_TOKEN}"
                ))
            }
            StatusCode::UNAUTHORIZED => Some(self.advice.clone()),
            StatusCode::FORBIDDEN => Some(match self.credentials {
                Credentials::InAddress(_) => self.advice.clone(),
                _ => GIVE_A_TOKEN.into(),
            }),
            status if status.is_redirection() => {
                let next = resp.headers().get(header::LOCATION)?.to_str().ok()?;
                let next = url.join(next).ok()?;
                let server = next.origin().ascii_serialization();
                let elsewhere = next.has_host() && !same_server(url.as_str(), next.as_str());
                elsewhere.then(|| {
                    format!("the server sends this on to {server}: ask that one with --server")
                })
            }
            _ => None,
        }
    }

    /// The body of an answer that is 2xx. Any other is an [`HttpError`].
    async fn accepted(&self, resp: reqwest::Response) -> Result<String> {
        let status = resp.status();
        if status.is_success() {
            return resp.text().await.context("Failed to read response body");
        }
        let advice = self.advice(&resp);
        let path = resp.url().path().to_owned();
        // The page the server has for a path it does not know is for browsers.
        let is_page = resp
            .headers()
            .get(header::CONTENT_TYPE)
            .is_some_and(|kind| kind.as_bytes().starts_with(b"text/html"));
        let message = match resp.text().await.unwrap_or_default().trim() {
            reason if !reason.is_empty() && !is_page => message_in(reason),
            _ => path,
        };
        let refused = HttpError {
            status,
            message,
            advice,
        };
        Err(refused.into())
    }

    async fn finish(&self, resp: reqwest::Response) -> Result<()> {
        let body = self.accepted(resp).await?;
        if body.is_empty() {
            println!("{} Done", "✓".green().bold());
            return Ok(());
        }

        match serde_json::from_str::<Value>(&body) {
            Ok(val) => self.print(&val),
            Err(_) => println!("{}", body),
        }
        Ok(())
    }

    /// What the output has to look like.
    pub fn format(&self) -> &Format {
        &self.format
    }

    /// Sends a request with these headers and returns the text of the answer
    /// instead of printing it.
    pub async fn send(
        &self,
        method: Method,
        path: &str,
        headers: &[(header::HeaderName, &str)],
        body: Option<String>,
    ) -> Result<String> {
        let url = format!("{}{path}", self.base_url);
        let mut req = self.request(method, &url);
        for (name, value) in headers {
            req = req.header(name, *value);
        }
        if let Some(body) = body {
            req = req.body(body);
        }
        let resp = req
            .send()
            .await
            .with_context(|| format!("Failed to connect to {}", shown(&url)))?;
        self.accepted(resp).await
    }

    pub async fn get(&self, path: &str) -> Result<()> {
        let url = format!("{}{path}", self.base_url);
        let resp = self
            .request(Method::GET, &url)
            .send()
            .await
            .with_context(|| format!("Failed to connect to {}", shown(&url)))?;
        self.finish(resp).await
    }

    /// Gets an answer and returns it instead of printing it.
    pub async fn fetch(&self, path: &str) -> Result<Value> {
        let url = format!("{}{path}", self.base_url);
        let sent = self.request(Method::GET, &url).send().await;
        let resp = sent.with_context(|| format!("Failed to connect to {}", shown(&url)))?;
        serde_json::from_str(&self.accepted(resp).await?).context("The answer is not JSON")
    }

    pub async fn post(&self, path: &str, body: Value) -> Result<()> {
        let resp = self
            .send_with_leader_redirect(Method::POST, path, Some(body), None::<Vec<u8>>)
            .await?;
        self.finish(resp).await
    }

    /// Posts `body` and returns the answer instead of printing it.
    pub async fn ask(&self, path: &str, body: Value) -> Result<Value> {
        let resp = self
            .send_with_leader_redirect(Method::POST, path, Some(body), None::<Vec<u8>>)
            .await?;
        serde_json::from_str(&self.accepted(resp).await?).context("The answer is not JSON")
    }

    /// Posts `body`, which has a password in it, to the server that was named
    /// and to no other one, also if that says that another one leads.
    pub async fn post_secret(&self, path: &str, body: Value) -> Result<()> {
        let url = format!("{}{path}", self.base_url);
        let sent = self.request(Method::POST, &url).json(&body).send().await;
        let resp = sent.with_context(|| format!("Failed to connect to {}", shown(&url)))?;
        self.finish(resp).await
    }

    /// Prints an answer, or `table` where the output is a table.
    pub fn show(&self, answer: &Value, table: &Value) {
        match self.format {
            Format::Table => self.print(table),
            Format::Json | Format::Yaml => self.print(answer),
        }
    }

    pub async fn delete(&self, path: &str) -> Result<()> {
        let resp = self
            .send_with_leader_redirect(Method::DELETE, path, None, None::<Vec<u8>>)
            .await?;
        self.finish(resp).await
    }

    /// PUT raw bytes (used for Nexus raw asset upload).
    pub async fn put_bytes(&self, path: &str, body: Vec<u8>) -> Result<()> {
        let resp = self
            .send_with_leader_redirect(Method::PUT, path, None, Some(body))
            .await?;
        self.finish(resp).await
    }

    /// Issue a write request with automatic follow-the-leader on
    /// `503 + Location`. Per the cave-etcd RaftBridge contract a
    /// follower returns `503 SERVICE_UNAVAILABLE` with the leader's
    /// origin in the `Location` header; cavectl retries against the
    /// leader instead of bubbling the 503 up. Exponential backoff
    /// (100ms / 200ms / 400ms / 800ms / …, capped at 2s) before each
    /// retry. After [`RAFT_LEADER_REDIRECT_MAX_RETRIES`] hops the
    /// last response is returned unchanged so `finish` can surface
    /// it as a normal error. A leader at another address than the one
    /// that was named does not get what the client has to show.
    async fn send_with_leader_redirect(
        &self,
        method: Method,
        path: &str,
        json_body: Option<Value>,
        raw_body: Option<Vec<u8>>,
    ) -> Result<reqwest::Response> {
        let mut base = self.base_url.clone();
        let mut attempt: u8 = 0;
        loop {
            let url = format!("{base}{path}");
            let mut req = self.request(method.clone(), &url);
            if let Some(b) = json_body.as_ref() {
                req = req.json(b);
            } else if let Some(b) = raw_body.as_ref() {
                req = req.body(b.clone());
            }
            let resp = req
                .send()
                .await
                .with_context(|| format!("Failed to connect to {}", shown(&url)))?;
            // Only redirect on 503 + a parseable Location header.
            if resp.status() == StatusCode::SERVICE_UNAVAILABLE
                && attempt < RAFT_LEADER_REDIRECT_MAX_RETRIES
            {
                if let Some(loc) = resp.headers().get(reqwest::header::LOCATION) {
                    if let Ok(loc_str) = loc.to_str() {
                        if let Some(new_base) = leader_origin(loc_str) {
                            tokio::time::sleep(raft_backoff_delay(attempt)).await;
                            attempt += 1;
                            base = new_base;
                            continue;
                        }
                    }
                }
            }
            return Ok(resp);
        }
    }

    fn print(&self, value: &Value) {
        match &self.format {
            Format::Json => println!(
                "{}",
                serde_json::to_string_pretty(value).unwrap_or_default()
            ),
            Format::Yaml => println!("{}", serde_yaml::to_string(value).unwrap_or_default()),
            Format::Table => println!("{}", render_table(value)),
        }
    }
}

// ── Table renderer ────────────────────────────────────────────────────────────

fn render_table(value: &Value) -> String {
    match value {
        Value::Array(arr) if arr.is_empty() => format!("  {}", "(empty)".dimmed()),
        Value::Array(arr) => render_array(arr),
        Value::Object(map) if map.is_empty() => format!("  {}", "(empty)".dimmed()),
        Value::Object(map) => render_kv(map),
        Value::Null => format!("  {}", "(null)".dimmed()),
        other => serde_json::to_string_pretty(other).unwrap_or_default(),
    }
}

fn render_array(arr: &[Value]) -> String {
    // Array of primitives
    let first_obj = match arr.first() {
        Some(Value::Object(o)) => o,
        _ => {
            return arr
                .iter()
                .enumerate()
                .map(|(i, v)| format!("  {}  {}", format!("{}", i + 1).dimmed(), cell_str(v)))
                .collect::<Vec<_>>()
                .join("\n");
        }
    };

    let keys: Vec<&str> = first_obj.keys().map(String::as_str).collect();
    if keys.is_empty() {
        return format!("  {}", "(empty)".dimmed());
    }

    // Calculate column widths (header width vs data width, capped at 60)
    let mut widths: Vec<usize> = keys.iter().map(|k| k.len()).collect();
    for row in arr {
        if let Value::Object(obj) = row {
            for (i, key) in keys.iter().enumerate() {
                let w = char_len(&cell_str(obj.get(*key).unwrap_or(&Value::Null))).min(60);
                widths[i] = widths[i].max(w);
            }
        }
    }

    let mut out = String::new();

    // Header row
    let header: String = keys
        .iter()
        .zip(&widths)
        .map(|(k, w)| format!("{:<width$}", k.to_uppercase(), width = w))
        .collect::<Vec<_>>()
        .join("  ");
    out.push_str(&format!("  {}\n", header.bold()));

    // Separator
    let sep: String = widths
        .iter()
        .map(|w| "-".repeat(*w))
        .collect::<Vec<_>>()
        .join("--");
    out.push_str(&format!("  {}\n", sep.dimmed()));

    // Data rows
    for row in arr {
        if let Value::Object(obj) = row {
            let cells: String = keys
                .iter()
                .zip(&widths)
                .map(|(k, w)| {
                    let s = cell_str(obj.get(*k).unwrap_or(&Value::Null));
                    let t = trunc(&s, 60);
                    format!("{:<width$}", t, width = w)
                })
                .collect::<Vec<_>>()
                .join("  ");
            out.push_str(&format!("  {}\n", cells));
        }
    }

    // Row count footer
    let n = arr.len();
    out.push_str(&format!(
        "\n  {} {}\n",
        n.to_string().cyan().bold(),
        if n == 1 { "item" } else { "items" }
    ));
    out
}

fn render_kv(map: &serde_json::Map<String, Value>) -> String {
    let key_width = map.keys().map(|k| k.len()).max().unwrap_or(0);
    map.iter()
        .map(|(k, v)| {
            format!(
                "  {:<width$}  {}",
                k.bold(),
                cell_str(v).cyan(),
                width = key_width
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn cell_str(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => "-".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::Array(a) => format!("[{}]", a.len()),
        Value::Object(_) => "{…}".to_string(),
    }
}

fn char_len(s: &str) -> usize {
    s.chars().count()
}

fn trunc(s: &str, max: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() > max {
        let t: String = chars[..max - 1].iter().collect();
        format!("{}…", t)
    } else {
        s.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use httpmock::prelude::*;

    #[test]
    fn backoff_doubles_until_capped() {
        assert_eq!(raft_backoff_delay(0), Duration::from_millis(100));
        assert_eq!(raft_backoff_delay(1), Duration::from_millis(200));
        assert_eq!(raft_backoff_delay(2), Duration::from_millis(400));
        assert_eq!(raft_backoff_delay(3), Duration::from_millis(800));
        // Higher attempts hit the 2s cap.
        assert_eq!(raft_backoff_delay(5), Duration::from_secs(2));
        assert_eq!(raft_backoff_delay(99), Duration::from_secs(2));
    }

    #[test]
    fn a_server_here_is_one_address_and_localhost_is_two() {
        for (server, expected) in [
            ("http://127.0.0.1:8080", "127.0.0.1:8080"),
            ("http://127.0.0.1", "127.0.0.1:80"),
            ("https://127.0.0.2/below", "127.0.0.2:443"),
            ("http://127.1:8080", "127.0.0.1:8080"),
            ("http://[::1]:8080", "[::1]:8080"),
            ("http://[::ffff:127.0.0.1]:8080", "127.0.0.1:8080"),
            ("http://localhost:8080", "127.0.0.1:8080 [::1]:8080"),
            ("http://server.example.com:8080", ""),
            ("http://0.0.0.0:8080", ""),
            ("127.0.0.1:8080", ""),
        ] {
            let here = addresses_here(server);
            let here: Vec<_> = here.iter().map(SocketAddr::to_string).collect();
            assert_eq!(here.join(" "), expected, "{server}");
        }
    }

    /// No test has a server that speaks TLS, so this is asked here.
    #[test]
    fn a_server_is_a_scheme_a_host_and_a_port() {
        let server = "https://cave.example.com:8443/below?a=b";
        for same in [
            "https://cave.example.com:8443",
            "https://CAVE.example.com:8443/elsewhere",
            "https://user:password@cave.example.com:8443",
        ] {
            assert!(same_server(server, same), "{same}");
        }
        for other in [
            "http://cave.example.com:8443",
            "https://cave.example.com",
            "https://cave.example.com:443",
            "https://www.cave.example.com:8443",
            "https://example.com:8443",
            "/below",
            "",
        ] {
            assert!(!same_server(server, other), "{other}");
            assert!(!same_server(other, server), "{other}");
        }
        assert!(same_server(
            "https://a.example.com",
            "https://a.example.com:443"
        ));
        assert!(!same_server("http://127.0.0.1:8080", "http://[::1]:8080"));
        assert!(!same_server(
            "http://127.0.0.1:8080",
            "http://localhost:8080"
        ));
    }

    #[test]
    fn leader_origin_strips_path_and_keeps_port() {
        assert_eq!(
            leader_origin("https://10.0.0.2:6443").as_deref(),
            Some("https://10.0.0.2:6443"),
        );
        assert_eq!(
            leader_origin("https://10.0.0.2:6443/").as_deref(),
            Some("https://10.0.0.2:6443"),
        );
        assert_eq!(
            leader_origin("https://10.0.0.2:6443/v3/kv/put?x=1").as_deref(),
            Some("https://10.0.0.2:6443"),
        );
        assert_eq!(leader_origin("not a url").as_deref(), None);
    }

    #[tokio::test]
    async fn cavectl_post_follows_503_location_to_leader() {
        // Two mock servers — follower returns 503 + Location pointing
        // at the leader; leader returns 200. cavectl should
        // automatically retry against the leader and report success.
        let follower = MockServer::start_async().await;
        let leader = MockServer::start_async().await;
        let leader_url = leader.base_url();

        let _f = follower
            .mock_async(|when, then| {
                when.method(POST).path("/api/etcd/v3/kv/put");
                then.status(503)
                    .header("location", &leader_url)
                    .body("not leader");
            })
            .await;
        let leader_mock = leader
            .mock_async(|when, then| {
                when.method(POST).path("/api/etcd/v3/kv/put");
                then.status(200)
                    .header("content-type", "application/json")
                    .body(r#"{"header":{"revision":7}}"#);
            })
            .await;

        let c = ApiClient::new(follower.base_url(), None, Format::Json);
        let body = serde_json::json!({"key": "x", "value": "y"});
        c.post("/api/etcd/v3/kv/put", body).await.unwrap();
        leader_mock.assert_async().await; // leader saw the retry
    }

    #[tokio::test]
    async fn cavectl_post_gives_up_after_three_retries() {
        // Follower returns 503 + Location pointing at ITSELF — so
        // every retry comes back here. After 3 retries cavectl
        // surfaces the final 503 instead of looping forever.
        let server = MockServer::start_async().await;
        let self_url = server.base_url();
        let mock = server
            .mock_async(|when, then| {
                when.method(POST).path("/p");
                then.status(503)
                    .header("location", &self_url)
                    .body("still not leader");
            })
            .await;

        let c = ApiClient::new(server.base_url(), None, Format::Json);
        let body = serde_json::json!({});
        let refused = c.post("/p", body).await.unwrap_err();
        assert!(refused.to_string().contains("503"), "{refused}");
        // 1 initial + 3 retries = 4 hits.
        let hits = mock.calls_async().await;
        assert_eq!(hits, 4, "should attempt 1 + 3 retries on persistent 503");
    }

    #[tokio::test]
    async fn cavectl_post_does_not_retry_on_non_503() {
        let server = MockServer::start_async().await;
        let mock = server
            .mock_async(|when, then| {
                when.method(POST).path("/p");
                then.status(500).body("boom");
            })
            .await;
        let c = ApiClient::new(server.base_url(), None, Format::Json);
        let refused = c.post("/p", serde_json::json!({})).await.unwrap_err();
        assert!(refused.to_string().contains("500"), "{refused}");
        // No retry on 500.
        assert_eq!(mock.calls_async().await, 1);
    }

    #[tokio::test]
    async fn cavectl_post_does_not_retry_on_503_without_location() {
        let server = MockServer::start_async().await;
        let mock = server
            .mock_async(|when, then| {
                when.method(POST).path("/p");
                then.status(503).body("not leader; leader_url=unknown");
            })
            .await;
        let c = ApiClient::new(server.base_url(), None, Format::Json);
        let refused = c.post("/p", serde_json::json!({})).await.unwrap_err();
        assert!(refused.to_string().contains("503"), "{refused}");
        // Without a Location header there's nowhere to retry to.
        assert_eq!(mock.calls_async().await, 1);
    }
}
