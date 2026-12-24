// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The way into the portal, as `docs/adr/ADR-PORTAL-AUTH-001.md` has it.

use crate::server::{Server, program};
use crate::*;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};

const REALM: &str = "/realms/cave-runtime/protocol/openid-connect";
/// The values of RFC 7636, appendix B.
const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
const CHALLENGE: &str = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";

/// The value of a parameter in an address.
fn parameter<'a>(address: &'a str, name: &str) -> &'a str {
    let (_, query) = address.split_once('?').unwrap_or_default();
    let mut all = query.split('&').filter_map(|one| one.split_once('='));
    let found = all.find(|(of, _)| *of == name);
    found.unwrap_or_else(|| panic!("no {name} in {address}")).1
}

/// An address as it is in the query of another one.
fn written(address: &str) -> String {
    address.replace(':', "%3A").replace('/', "%2F")
}

fn cookie_line<'a>(answer: &'a str, name: &str) -> &'a str {
    let is = |line: &&str| line.starts_with(&format!("set-cookie: {name}="));
    let line = answer.lines().find(is);
    line.unwrap_or_else(|| panic!("no {name}: {answer}"))
}

#[test]
fn the_way_in_is_an_authorization_code_with_pkce() {
    let (_home, server, password) = first_start();
    let mut browser = Browser::new(&server);
    let page = browser.sign_in_form("/admin/vault?tab=1").address;
    assert!(page.starts_with(&format!("{REALM}/auth?")), "{page}");
    assert_eq!(parameter(&page, "response_type"), "code");
    assert_eq!(parameter(&page, "code_challenge_method"), "S256");
    assert_eq!(parameter(&page, "code_challenge").len(), 43);
    for name in ["state", "nonce", "client_id", "scope"] {
        assert!(!parameter(&page, name).is_empty(), "{name}");
    }
    let (status, form) = browser.get(&page);
    assert_eq!(status, 200);
    assert!(form.contains(r#"name="username""#) && !form.contains("<script"));

    // Back to the page that was asked for.
    let (status, answer) = browser.sign_in("/admin/vault?tab=1", "admin", &password);
    assert_eq!(status, 302, "{answer}");
    assert_eq!(location(&answer), "/admin/vault?tab=1");
    assert_eq!(browser.get("/admin/vault?tab=1").0, 200);
    assert_eq!(browser.get("/").0, 200);
}

#[test]
fn whoever_begins_with_the_sign_in_gets_to_their_own_page() {
    let (_home, server, password) = first_start();
    let admin = sign_in(&server, "admin", &password);
    let ada = serde_json::json!({
        "name": "ada", "roles": ["tenant_admin"], "tenant": "acme", "password": PASSWORD,
    });
    let path = "/api/auth/users";
    let (status, answer) = crate::admin(&server, &admin, "POST", path, &ada.to_string());
    assert_eq!(status, 201, "{answer}");
    let begin = |page: &str, name: &str, password: &str| {
        let mut browser = Browser::new(&server);
        let (status, answer) = browser.get(page);
        assert_eq!(status, 302, "{answer}");
        let form = SignInForm {
            address: location(&answer).to_owned(),
            more: String::new(),
        };
        let (_, answer) = form.send(&server, name, password, None);
        let (_, answer) = browser.get(location(&answer));
        header(&answer, "location").unwrap().to_owned()
    };
    assert_eq!(begin("/auth/login", "ada", PASSWORD), "/t/acme/dashboard");
    // It is a page of this server, whatever the address says.
    for elsewhere in [
        "//www.example.org/",
        "/%5Cwww.example.org/",
        "https://www.example.org/",
        "/%09/www.example.org/",
        "/auth/login",
    ] {
        let page = format!("/auth/login?page={elsewhere}");
        assert_eq!(begin(&page, "admin", &password), "/", "{elsewhere}");
    }
}

#[test]
fn a_code_is_for_the_browser_that_has_begun() {
    let (_home, server, password) = first_start();
    let mut browser = Browser::new(&server);
    let form = browser.sign_in_form("/");
    let (_, answer) = form.send(&server, "admin", &password, None);
    let back = location(&answer).to_owned();

    // Another browser, one that has begun as well, and one that has not.
    let mut other = Browser::new(&server);
    assert_eq!(other.get(&back).0, 400);
    other.sign_in_form("/");
    assert_eq!(other.get(&back).0, 400);
    assert!(!other.cookies.contains_key("__Host-cave_session"));

    let with_state = |state: &str| {
        let was = parameter(&back, "state");
        back.replace(was, state)
    };
    assert_eq!(browser.get(&with_state("another")).0, 400);
    // The answer of another realm, and one that does not say whose it is.
    let iss = parameter(&back, "iss");
    for other in [back.replace(iss, "x"), back.replace("&iss=", "&other=")] {
        assert_eq!(browser.get(&other).0, 400, "{other}");
    }
    let mut again = Browser {
        cookies: browser.cookies.clone(),
        ..Browser::new(&server)
    };
    assert_eq!(browser.get(&back).0, 302);
    assert!(browser.cookies.contains_key("__Host-cave_session"));
    // It is good once.
    assert_eq!(again.get(&back).0, 400);
    assert!(!again.cookies.contains_key("__Host-cave_session"));
}

/// The realm leads back to the address where the browser is.
#[test]
fn the_way_back_is_to_the_same_address() {
    let (_home, server, password) = first_start();
    let form = Browser::new(&server).sign_in_form("/");
    let port = server.address.port();
    let address = form.address.replace(&format!("%3A{port}%2F"), "%3A1%2F");
    assert_ne!(address, form.address);
    let (status, answer) = SignInForm { address, ..form }.send(&server, "admin", &password, None);
    assert_eq!(status, 400, "{answer}");
    assert!(!answer.contains("code="), "{answer}");
}

/// Several tabs wait for a sign-in, after a night for example, and somebody
/// fills in any of them.
#[test]
fn a_sign_in_in_one_tab_leaves_the_others_alone() {
    let (_home, server, password) = first_start();
    let mut browser = Browser::new(&server);
    let pages = ["/admin/vault", "/admin/people", "/admin/etcd"];
    let forms = pages.map(|page| browser.sign_in_form(page));
    for (page, form) in pages.into_iter().zip(forms) {
        let (_, answer) = form.send(&server, "admin", &password, None);
        let (status, answer) = browser.get(location(&answer));
        assert_eq!((status, location(&answer)), (302, page), "{answer}");
    }
    let begun = |browser: &Browser| {
        let all = browser.cookies.iter();
        let all = all.filter(|(name, _)| name.starts_with("__Host-cave_sign_in_"));
        all.map(|(name, value)| name.len() + value.len()).sum()
    };
    assert_eq!(begun(&browser), 0);
    // What a browser keeps of those that nobody ends has an end, and the newest
    // one is good.
    let mut other = Browser::new(&server);
    let forms: Vec<_> = (0..20).map(|_| other.sign_in_form("/")).collect();
    let size: usize = begun(&other);
    assert!((1024..=4096).contains(&size), "{size}");
    let (_, answer) = forms[19].send(&server, "admin", &password, None);
    assert_eq!(other.get(location(&answer)).0, 302);
}

#[test]
fn the_cookie_is_encrypted_and_for_this_site_only() {
    let (_home, server, password) = first_start();
    let mut browser = Browser::new(&server);
    let (_, answer) = browser.sign_in("/", "admin", &password);
    let line = cookie_line(&answer, "__Host-cave_session");
    for part in ["; Path=/", "; HttpOnly", "; Secure", "; SameSite=Strict"] {
        assert!(line.contains(part), "{line}");
    }
    let (_, seconds) = line.split_once("Max-Age=").unwrap();
    let seconds: u32 = seconds.split(';').next().unwrap().parse().unwrap();
    assert!((1..=24 * 60 * 60).contains(&seconds), "{line}");
    // Nothing in it can be read.
    let value = browser.cookies["__Host-cave_session"].clone();
    let bytes = URL_SAFE_NO_PAD.decode(&value).unwrap();
    let text = String::from_utf8_lossy(&bytes);
    assert!(!value.contains('.') && !text.contains("admin") && !text.contains("eyJ"));

    // Another one, with one character changed, is none.
    for at in [0, value.len() / 2, value.len() - 2] {
        let mut changed = value.clone().into_bytes();
        changed[at] = if changed[at] == b'A' { b'B' } else { b'A' };
        let changed = String::from_utf8(changed).unwrap();
        let cookie = format!("Cookie: __Host-cave_session={changed}\r\n");
        assert_eq!(status(&server, TO_READ, &cookie), 401, "{at}");
    }
    // It is no token either.
    let bearer = format!("Authorization: Bearer {value}\r\n");
    assert_eq!(status(&server, TO_READ, &bearer), 401);
}

/// A page of the server has the token twice, in a cookie and in what it sends.
#[test]
fn a_change_from_a_browser_has_the_token_of_the_page() {
    let (_home, server, password) = first_start();
    let mut browser = Browser::new(&server);
    browser.sign_in("/", "admin", &password);
    let token = browser.cookies["__Host-cave_csrf"].clone();
    let all = browser.headers();
    let without = all.replace(&format!("X-CSRF-Token: {token}\r\n"), "");
    let path = "/api/auth/users";
    let person = |name: &str| {
        serde_json::json!({ "name": name, "roles": ["viewer"], "password": PASSWORD }).to_string()
    };
    let send = |headers: &str, body: &str| {
        let headers = format!("{headers}{JSON}");
        server.ask("POST", path, &headers, body)
    };
    let (status, answer) = send(&without, &person("ada"));
    assert_eq!(status, 403, "{answer}");
    assert!(answer.contains("X-CSRF-Token"), "{answer}");
    let wrong = format!("{without}X-CSRF-Token: {}\r\n", "A".repeat(token.len()));
    assert_eq!(send(&wrong, &person("ada")).0, 403);
    // Both the same is not enough: it is the one of this session.
    let own = "A".repeat(token.len());
    let both = all.replace(&token, &own);
    assert_eq!(send(&both, &person("ada")).0, 403);
    // The one in the cookie has to be there, too.
    let alone = all.replace(&format!("__Host-cave_csrf={token}"), "x=1");
    assert_eq!(send(&alone, &person("ada")).0, 403);
    assert_eq!(send(&all, &person("ada")).0, 201);
    // To read needs none.
    assert_eq!(crate::status(&server, path, &without), 200);

    // A form has it in a field, and every form of a page has one.
    let (_, page) = browser.get("/admin/people");
    let field = format!(r#"<input type="hidden" name="csrf_token" value="{token}">"#);
    let forms = page.matches("<form method=\"post\"").count();
    assert!(forms > 2, "{page}");
    assert_eq!(page.matches(&field).count(), forms);
    let fields = |token: &str| {
        form(&[
            ("csrf_token", token),
            ("name", "bob"),
            ("role", "viewer"),
            ("password", PASSWORD),
        ])
    };
    let headers = format!("{without}{FORM}");
    let send = |fields: &str| server.ask("POST", "/admin/people", &headers, fields).0;
    assert_eq!(send(&fields("something")), 403);
    assert_eq!(send(&fields(&token)), 303);
}

#[test]
fn the_first_password_is_changed_at_the_first_sign_in() {
    let home = TempDir::new().unwrap();
    let server = Server::start(program(home.path()));
    let made = first_password(&home);
    let mut browser = Browser::new(&server);
    let form = browser.sign_in_form("/");
    let html = SignInForm {
        address: form.address.clone(),
        more: "Accept: text/html\r\n".into(),
    };
    let (status, page) = html.send(&server, "admin", &made, None);
    assert_eq!(status, 200, "{page}");
    assert!(page.contains(r#"name="new_password""#) && !page.contains(&made));
    for (new, why) in [("short", "15 characters"), (made.as_str(), "present one")] {
        let (status, page) = html.send(&server, "admin", &made, Some(new));
        assert_eq!(status, 400, "{page}");
        assert!(page.contains(why), "{page}");
    }
    let differ = crate::form(&[
        ("username", "admin"),
        ("password", &made),
        ("new_password", ANOTHER),
        ("again", PASSWORD),
    ]);
    let headers = format!("{FORM}Accept: text/html\r\n");
    let (status, page) = server.ask("POST", &form.address, &headers, &differ);
    assert_eq!(status, 400);
    assert!(page.contains("not the same"), "{page}");

    let (status, answer) = html.send(&server, "admin", &made, Some(ANOTHER));
    assert_eq!(status, 303, "{answer}");
    let back = location(&answer).to_owned();
    assert_eq!(browser.get(&back).0, 302);
    assert_eq!(browser.get("/admin/people").0, 200);
    assert!(!home.path().join(".cave/first-admin.password").exists());
    // The next time nobody is asked.
    assert_eq!(try_to_sign_in(&server, "admin", &made).0, 401);
    sign_in(&server, "admin", ANOTHER);
    // Nobody else gets another password with it.
    let mut other = Browser::new(&server);
    let form = other.sign_in_form("/");
    let (status, _) = form.send(&server, "admin", ANOTHER, Some(PASSWORD));
    assert_eq!(status, 303);
    sign_in(&server, "admin", ANOTHER);
}

#[test]
fn whoever_signs_out_has_no_cookie_and_no_session() {
    let (_home, server, password) = first_start();
    let mut browser = Browser::new(&server);
    browser.sign_in("/", "admin", &password);
    let headers = browser.headers();
    // It is a change like any other one.
    let token = browser.cookies["__Host-cave_csrf"].clone();
    let without = headers.replace(&format!("X-CSRF-Token: {token}\r\n"), "");
    assert_eq!(server.ask("POST", "/auth/logout", &without, "").0, 403);
    assert_eq!(server.ask("GET", "/auth/logout", &headers, "").0, 405);
    assert_eq!(status(&server, TO_READ, &headers), 200);
    let (status, answer) = server.ask("POST", "/auth/logout", &headers, "");
    assert_eq!(status, 302, "{answer}");
    for name in ["__Host-cave_session", "__Host-cave_csrf"] {
        assert!(cookie_line(&answer, name).contains("Max-Age=0"));
    }
    assert_eq!(crate::status(&server, TO_READ, &headers), 401);
}

/// `Secure`, so a browser keeps the cookie with `https`, and at this computer.
#[test]
fn where_a_browser_keeps_no_cookie_the_page_says_so() {
    let home = TempDir::new().unwrap();
    let mut command = program(home.path());
    command.env(
        "CAVE_ALLOWED_ORIGINS",
        "https://portal.example.com,http://plain.example.com",
    );
    let server = Server::start(command);
    let port = server.address.port();
    let begin = |host: &str| {
        let headers = format!("Host: {host}\r\n");
        server.ask_as("GET", "/auth/login", &headers, "")
    };
    for host in [
        "portal.example.com".to_owned(),
        format!("127.0.0.1:{port}"),
        format!("[::1]:{port}"),
        format!("localhost:{port}"),
        "127.0.0.1:9999".into(),
    ] {
        let (status, answer) = begin(&host);
        assert_eq!(status, 302, "{host}: {answer}");
        let to = header(&answer, "location").unwrap();
        let name = format!("__Host-cave_sign_in_{}", parameter(to, "state"));
        let line = cookie_line(&answer, &name);
        assert!(
            line.contains("; Secure") && line.contains("; Path=/;"),
            "{line}"
        );
        let scheme = if host.starts_with("portal") {
            "https"
        } else {
            "http"
        };
        assert!(
            to.starts_with(&format!("{scheme}://{host}/realms/")),
            "{to}"
        );
        let headers = format!("Host: {host}\r\n");
        let (status, page) = server.ask_as("GET", location(&answer), &headers, "");
        assert_eq!(status, 200, "{host}: {page}");
    }
    for host in ["192.0.2.1:8080", "plain.example.com", "www.example.org"] {
        let (status, page) = begin(host);
        assert_eq!(status, 400, "{host}: {page}");
        assert!(page.contains("https") && page.contains("CAVE_ALLOWED_ORIGINS"));
    }
}

/// OpenID Connect Discovery 1.0, section 3, and the token endpoint of
/// RFC 6749, section 4.1.3.
#[test]
fn the_realm_says_what_it_has() {
    let (home, server, password) = first_start();
    let here = format!("http://localhost:{}", server.address.port());
    let (status, body) = server.get("/.well-known/openid-configuration", None);
    assert_eq!(status, 200);
    let about: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(about["issuer"], here);
    for (name, path) in [
        ("authorization_endpoint", "auth"),
        ("token_endpoint", "token"),
        ("jwks_uri", "certs"),
    ] {
        assert_eq!(about[name], format!("{here}{REALM}/{path}"));
    }
    assert_eq!(about["code_challenge_methods_supported"][0], "S256");
    // RFC 9207.
    let says_who = "authorization_response_iss_parameter_supported";
    assert_eq!(about[says_who], true);
    let (status, keys) = server.get(&format!("{REALM}/certs"), None);
    assert_eq!(status, 200);
    let keys: Value = serde_json::from_str(&keys).unwrap();
    assert_eq!(keys["keys"][0]["kty"], "OKP");
    assert!(keys["keys"][0]["d"].is_null());

    let callback = format!("{here}/auth/callback");
    let address = |method: &str, leave_out: &str| {
        let mut query = vec![
            ("client_id", "portal"),
            ("redirect_uri", &callback),
            ("response_type", "code"),
            ("scope", "openid"),
            ("state", "s"),
            ("nonce", "n"),
            ("code_challenge", CHALLENGE),
            ("code_challenge_method", method),
        ];
        query.retain(|(name, _)| *name != leave_out);
        format!("{REALM}/auth?{}", form(&query))
    };
    let code_without = |leave_out: &str| {
        let form = SignInForm {
            address: address("S256", leave_out),
            more: String::new(),
        };
        let (status, answer) = form.send(&server, "admin", &password, None);
        assert_eq!(status, 303, "{answer}");
        assert_eq!(parameter(location(&answer), "iss"), written(&here));
        parameter(location(&answer), "code").to_owned()
    };
    let code = || code_without("");
    let redeem = |code: &str, verifier: &str| {
        let fields = form(&[
            ("grant_type", "authorization_code"),
            ("client_id", "portal"),
            ("redirect_uri", &callback),
            ("code", code),
            ("code_verifier", verifier),
        ]);
        server.ask("POST", &format!("{REALM}/token"), FORM, &fields)
    };
    let other = "x".repeat(43);
    let (status, answer) = redeem(&code(), &other);
    assert_eq!(
        (status, &json(&answer)["error"]),
        (400, &"invalid_grant".into())
    );
    let once = code();
    let (status, answer) = redeem(&once, VERIFIER);
    assert_eq!(status, 200, "{answer}");
    let kept = header(&answer, "cache-control").unwrap();
    assert!(kept.contains("no-store"), "{kept}");
    let answer = json(&answer);
    assert_eq!(redeem(&once, VERIFIER).0, 400);
    let part = |token: &str, at: usize| -> Value {
        let part = URL_SAFE_NO_PAD.decode(token.split('.').nth(at).unwrap());
        serde_json::from_slice(&part.unwrap()).unwrap()
    };
    let id = answer["id_token"].as_str().unwrap();
    assert_eq!(part(id, 0)["kid"], keys["keys"][0]["kid"]);
    let claims = part(id, 1);
    assert_eq!(
        (&claims["iss"], &claims["aud"]),
        (&here.as_str().into(), &"portal".into())
    );
    assert_eq!(
        (&claims["nonce"], &claims["preferred_username"]),
        (&"n".into(), &"admin".into())
    );
    let signed_in = claims["auth_time"].as_i64().unwrap();
    assert!((0..=20).contains(&(claims["iat"].as_i64().unwrap() - signed_in)));
    // Nobody has asked for one here, nor sent a nonce there.
    let without = |leave_out: &str| {
        let (status, answer) = redeem(&code_without(leave_out), VERIFIER);
        assert_eq!(status, 200, "{answer}");
        json(&answer)
    };
    let no_scope = without("scope");
    assert!(no_scope.get("id_token").is_none(), "{no_scope}");
    // An empty one is none (RFC 6749, section 3.3).
    assert!(no_scope.get("scope").is_none(), "{no_scope}");
    let no_nonce = without("nonce");
    assert_eq!(no_nonce["scope"], "openid");
    let id_token = no_nonce["id_token"].as_str().unwrap();
    assert!(part(id_token, 1).get("nonce").is_none());
    // The document names one method.
    let (status, refused) = server.ask("GET", &address("plain", ""), "", "");
    assert_eq!(status, 303, "{refused}");
    assert!(location(&refused).contains("error=invalid_request"));
    // It says who somebody is, and opens nothing.
    assert_eq!(server.get(TO_READ, Some(id)).0, 401);
    // The code of this one has come twice.
    let ended = answer["access_token"].as_str().unwrap();
    assert_eq!(server.get(TO_READ, Some(ended)).0, 401);
    let answer = json(&redeem(&code(), VERIFIER).1);
    let token = answer["access_token"].as_str().unwrap();
    assert_eq!(server.get(TO_READ, Some(token)).0, 200);

    // It is a session like any other one, and docker takes it as a password.
    let basic = base64::engine::general_purpose::STANDARD.encode(format!("any:{token}"));
    let basic = format!("Authorization: Basic {basic}\r\n");
    let path = "/service/token?offline_token=true";
    let renew = |refresh: &str| {
        let fields = form(&[("grant_type", "refresh_token"), ("refresh_token", refresh)]);
        server.ask("POST", "/service/token", FORM, &fields).0
    };
    let refresh = json(&server.ask("GET", path, &basic, "").1);
    let refresh = refresh["refresh_token"].as_str().unwrap();
    assert_eq!(renew(refresh), 200);
    let bearer = format!("Authorization: Bearer {token}\r\n");
    assert_eq!(server.ask("POST", "/auth/logout", &bearer, "").0, 302);
    assert_eq!(server.get(TO_READ, Some(token)).0, 401);
    assert_eq!(renew(refresh), 401);
    drop(home);
}
