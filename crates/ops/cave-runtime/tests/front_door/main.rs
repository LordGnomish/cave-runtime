// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Every route of the program, asked by everybody who can ask.
//!
//! `tests/fixtures/routes.txt` has the routes and who may use each.
//! `src/front_door/tests.rs` makes it from the program and ends when it is not
//! up to date.

#[path = "../first_start/server.rs"]
#[allow(dead_code)]
mod server;

use cave_auth::access::Access;
use cave_auth::jwt_middleware::JwtClaims;
use jsonwebtoken::{EncodingKey, Header, encode};
use server::{Server, program};
use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tempfile::TempDir;

const LIST: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/routes.txt");
const ALL: [Access; 9] = [
    Access::Everybody,
    Access::SignedIn,
    Access::TenantReader,
    Access::TenantWriter,
    Access::TenantAdmin,
    Access::Auditor,
    Access::Reader,
    Access::Writer,
    Access::PlatformAdmin,
];
/// Everybody who asks: the role and the tenant in the token.
const WHO: [(&str, Option<&str>); 9] = [
    ("no role", None),
    ("auditor", None),
    ("viewer", None),
    ("developer", None),
    ("tenant_viewer", Some("acme")),
    ("tenant_developer", Some("acme")),
    ("tenant_admin", Some("acme")),
    ("tenant_admin", None),
    ("platform_admin", None),
];

struct Somebody {
    name: String,
    claims: Option<JwtClaims>,
    header: String,
}

fn everybody(key: &str) -> Vec<Somebody> {
    let nobody = Somebody {
        name: "without a token".into(),
        claims: None,
        header: String::new(),
    };
    let mut all = vec![nobody];
    for (role, tenant) in WHO {
        let claims = JwtClaims {
            sub: "somebody".into(),
            email: "somebody@example.com".into(),
            roles: vec![role.into()],
            tenant_id: tenant.map(str::to_owned),
            exp: chrono::Utc::now().timestamp() as usize + 3600,
        };
        let key = EncodingKey::from_secret(key.as_bytes()).unwrap();
        let token = encode(&Header::default(), &claims, &key).unwrap();
        all.push(Somebody {
            name: format!("{role} {tenant:?}"),
            claims: Some(claims),
            header: format!("Authorization: Bearer {token}\r\n"),
        });
    }
    all
}

/// The path with something in the place of each parameter.
fn filled(path: &str) -> String {
    let part = |part: &str| if part.starts_with('{') { "x" } else { part }.to_owned();
    path.split('/').map(part).collect::<Vec<_>>().join("/")
}

/// The beginning of the answer: a stream has no end, so the rest is left.
fn ask(address: SocketAddr, method: &str, path: &str, header: &str) -> std::io::Result<String> {
    let mut stream = TcpStream::connect(address)?;
    stream.set_read_timeout(Some(Duration::from_secs(30)))?;
    let body = if method == "GET" { "" } else { "{}" };
    let length = body.len();
    write!(
        stream,
        "{method} {path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\
         Content-Type: application/json\r\nContent-Length: {length}\r\n{header}\r\n{body}"
    )?;
    let mut head = Vec::new();
    let mut some = [0; 4096];
    while !head.windows(4).any(|end| end == b"\r\n\r\n") {
        match stream.read(&mut some)? {
            0 => break,
            count => head.extend_from_slice(&some[..count]),
        }
    }
    let head = String::from_utf8_lossy(&head);
    let (head, _) = head.split_once("\r\n\r\n").unwrap_or((&head, ""));
    Ok(head.to_ascii_lowercase())
}

/// What the front door says to somebody it does not let in.
fn is_refused(head: &str) -> bool {
    let status = head.split(' ').nth(1);
    matches!(status, Some("401" | "403")) && head.contains("www-authenticate: bearer realm=")
}

/// Whether the registry is for somebody: it looks closer than the table.
fn may_use_the_registry(method: &str, path: &str, who: Option<&JwtClaims>) -> bool {
    match (method, path) {
        // It has nothing by the name that is asked for here, and says so to
        // whoever is signed in.
        (_, "/v2/{*path}") | (_, "/v2/") => Access::SignedIn.is_for(who),
        _ => Access::Reader.is_for(who),
    }
}

#[test]
fn every_route_is_for_who_the_list_says() {
    let home = TempDir::new().unwrap();
    let server = Server::start(program(home.path()));
    let key = std::fs::read_to_string(home.path().join(".cave/jwt.key")).unwrap();
    let who = everybody(key.trim_end());
    let list = std::fs::read_to_string(LIST).unwrap();
    let routes: Vec<Vec<&str>> = list
        .lines()
        .map(|line| line.split([' ', '|']).filter(|s| !s.is_empty()).collect())
        .collect();
    assert!(routes.len() > 2000, "{}", routes.len());

    let (next, wrong) = (AtomicUsize::new(0), Mutex::new(BTreeSet::new()));
    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                while let Some(route) = routes.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let (method, path, access) = (route[0], route[1], *route.last().unwrap());
                    let named = |a: &&Access| format!("{a:?}") == access;
                    let access = ALL.iter().find(named).expect(access);
                    for somebody in &who {
                        let claims = somebody.claims.as_ref();
                        let may = match path.starts_with("/v2/") {
                            true => may_use_the_registry(method, path, claims),
                            false => access.is_for(claims),
                        };
                        let answer = ask(server.address, method, &filled(path), &somebody.header);
                        let answer = answer.unwrap_or_else(|e| format!("no answer: {e}"));
                        if is_refused(&answer) == may || answer.starts_with("no answer") {
                            let line = answer.lines().next().unwrap_or_default();
                            let name = &somebody.name;
                            let entry = format!("{method} {path}, {name}: {may} {line}");
                            wrong.lock().unwrap().insert(entry);
                        }
                    }
                }
            });
        }
    });
    let wrong = wrong.into_inner().unwrap();
    assert!(wrong.is_empty(), "{} are not: {wrong:#?}", wrong.len());
}
