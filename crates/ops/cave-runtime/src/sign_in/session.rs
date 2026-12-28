// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The session of a browser: two cookies.
//!
//! - [`SESSION`] has the token of the session, encrypted. No script reads it.
//! - [`CSRF`] has the token that a page of the server sends with every
//!   change, in the header [`CSRF_HEADER`] or in the field
//!   [`CSRF_FIELD`] of a form. A page of another site cannot read it.
//!   It belongs to one session: another one's does not count.
//!
//! The prefix `__Host-` (RFC 6265bis, section 4.1.3.2) keeps other hosts of the
//! domain from setting them. Both are for `https` and for pages of the same site
//! only. They are good for [`HOW_LONG`]: while somebody uses the session its end
//! moves, and the browser gets the cookies again.

use super::portal::is_a_page_here;
use super::{Address, Refused, SignIn, not_issued};
use crate::front_door::Why;
use axum::Extension;
use axum::body::{Body, to_bytes};
use axum::extract::Request;
use axum::http::uri::Uri;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Json, Redirect, Response};
use cave_auth::cookies::Cookies;
use cave_auth::jwt_middleware::JwtClaims;
use cave_auth::people::{Holder, Kind, SignedIn, Sliding};
use cave_portal::admin::render::escape;
use chrono::Utc;
use serde_json::json;
use std::time::Duration;
use uuid::Uuid;

pub const SESSION: &str = "__Host-cave_session";
pub const CSRF: &str = "__Host-cave_csrf";
pub const CSRF_HEADER: &str = "x-csrf-token";
pub const CSRF_FIELD: &str = "csrf_token";

const HOUR: Duration = Duration::from_secs(60 * 60);
/// `docs/adr/ADR-PORTAL-AUTH-001.md` allows 24 hours. Nobody is signed in for
/// longer than that, however busy they are.
const HOW_LONG: Sliding = Sliding {
    idle: Duration::from_secs(8 * HOUR.as_secs()),
    most: Duration::from_secs(24 * HOUR.as_secs()),
};
/// The longest form of a page.
const LONGEST_FORM: usize = 2 * 1024 * 1024;

/// A session, and the token that opens it.
pub struct Begun {
    pub claims: JwtClaims,
    pub token: String,
    /// What the token of its pages belongs to.
    pub key: String,
    /// Developer mode keeps none.
    pub session: Option<Uuid>,
}

impl Begun {
    /// In seconds since 1970.
    pub fn ends(&self) -> i64 {
        i64::try_from(self.claims.exp).unwrap_or(i64::MAX)
    }

    fn of(server: &SignIn, signed_in: SignedIn) -> Result<Self, Refused> {
        Ok(Self {
            token: server.gate.token(&signed_in).map_err(not_issued)?,
            session: signed_in.holder.session,
            key: key_of(&signed_in.claims, Some(&signed_in.holder)),
            claims: signed_in.claims,
        })
    }
}

/// What tells one session from another. Developer mode keeps none.
pub fn key_of(claims: &JwtClaims, holder: Option<&Holder>) -> String {
    let session = holder.and_then(|holder| holder.session);
    session.map_or_else(|| claims.sub.clone(), |session| session.to_string())
}

/// Begins one for somebody whose password was right.
pub async fn begin(server: &SignIn, holder: &Holder, from: Address) -> Result<Begun, Refused> {
    let people = server.gate.people().ok_or(Refused::Nobody)?;
    let signed_in = SignedIn {
        claims: people.now(holder, 0).ok_or(Refused::Wrong)?,
        holder: holder.clone(),
        has_first_password: false,
    };
    let session = server.begin(&signed_in, Kind::Portal, HOW_LONG.idle, from);
    Begun::of(server, session.await?)
}

pub fn add_cookie(answer: &mut Response, cookie: &str) {
    let cookie = HeaderValue::from_str(cookie).expect("a cookie is ASCII");
    answer.headers_mut().append(header::SET_COOKIE, cookie);
}

fn cookies(session: &str, page_token: &str, seconds: i64) -> [String; 2] {
    let rest = format!("Path=/; Secure; SameSite=Strict; Max-Age={seconds}");
    [
        format!("{SESSION}={session}; HttpOnly; {rest}"),
        format!("{CSRF}={page_token}; {rest}"),
    ]
}

/// Gives the browser the session.
pub fn put(keys: &Cookies, session: &Begun, answer: &mut Response) {
    let now = Utc::now().timestamp();
    let sealed = keys.seal(SESSION, &session.token, now);
    let page_token = keys.page_token(&session.key);
    for cookie in cookies(&sealed, &page_token, session.ends() - now) {
        add_cookie(answer, &cookie);
    }
}

pub fn take_away(answer: &mut Response) {
    for cookie in cookies("", "", 0) {
        add_cookie(answer, &cookie);
    }
}

/// Moves the end of a session that is in use, once in a while. An answer that
/// says something about the session itself stays as it is.
pub async fn go_on(server: &SignIn, holder: &Holder, answer: &mut Response) {
    let Some(people) = server.gate.people() else {
        return;
    };
    let is_about_it = |cookie: &HeaderValue| cookie.as_bytes().starts_with(SESSION.as_bytes());
    let mut set = answer.headers().get_all(header::SET_COOKIE).iter();
    if set.any(is_about_it) || !people.is_due(holder, &HOW_LONG) {
        return;
    }
    match people.go_on(holder, HOW_LONG).await {
        Ok(Some(signed_in)) => {
            if let Ok(session) = Begun::of(server, signed_in) {
                put(&server.cookies, &session, answer);
            }
        }
        // It has ended while this was answered.
        Ok(None) => {}
        Err(error) => tracing::warn!(%error, "a session ends at its old time"),
    }
}

/// The names and the values of all cookies, as the browser sends them.
pub fn cookies_in(headers: &HeaderMap) -> Vec<(&str, &str)> {
    let all = headers.get_all(header::COOKIE).iter();
    let pairs = all
        .filter_map(|line| line.to_str().ok())
        .flat_map(|line| line.split(';'));
    pairs
        .filter_map(|pair| pair.trim().split_once('='))
        .collect()
}

/// The value of a cookie. With two of a name there is none: a browser sends
/// one of another host of the same site as well, where it does not know the
/// prefix.
pub fn cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let all = cookies_in(headers).into_iter();
    let mut found = all.filter(|(of, _)| *of == name);
    let (_, value) = found.next()?;
    found.next().is_none().then_some(value)
}

fn refused(status: StatusCode, error: &'static str) -> Response {
    let why = Extension(Why(error));
    (status, why, Json(json!({ "error": error }))).into_response()
}

/// For a form whose answer somebody sees.
pub struct Shown {
    /// Who is signed in now.
    pub by: String,
    /// The page that has sent it.
    pub page: Option<String>,
}

/// The form of a page that is older than the session: somebody has signed in
/// again in another tab. It is there once more, and [`with_page_token`] gives it
/// the token. Nothing is sent before whoever is signed in now says so.
fn once_more(shown: &Shown, to: &Uri, fields: &[(String, String)]) -> Response {
    let why = Extension(Why("a form of an older session"));
    let is_password = |(name, _): &(String, String)| name.to_ascii_lowercase().contains("password");
    if fields.iter().any(is_password) {
        // It is not written into a page.
        let page = shown.page.as_deref().filter(|page| is_a_page_here(page));
        let page = page.unwrap_or("/");
        return (why, Redirect::to(page)).into_response();
    }
    let to = to.path_and_query().map_or("/", |to| to.as_str());
    let field = |(name, value): &(String, String)| {
        let (name, value) = (escape(name), escape(value));
        format!(r#"<input type="hidden" name="{name}" value="{value}">"#)
    };
    let fields: String = fields.iter().map(field).collect();
    let page = format!(
        "<!DOCTYPE html>\n<html lang=\"en\"><head><meta charset=\"UTF-8\">\
         <title>Send it once more</title>\
         <style>body{{font-family:sans-serif;max-width:36em;margin:4em auto}}</style></head>\
         <body><h1>Send it once more</h1><p>Somebody has signed in again in this browser since \
         the page with this form was opened, and nothing has changed yet. It is sent as \
         <b>{by}</b> now.</p><form method=\"post\" action=\"{to}\">{fields}\
         <button>Send</button></form><p><a href=\"/\">Leave it</a></p></body></html>\n",
        by = escape(&shown.by),
        to = escape(to),
    );
    let not_kept = [(header::CACHE_CONTROL, "no-store")];
    (StatusCode::FORBIDDEN, why, not_kept, Html(page)).into_response()
}

/// Lets a change through that a page of the session `key` has sent.
pub async fn from_own_page(
    keys: &Cookies,
    key: &str,
    request: Request,
    shown: Option<Shown>,
) -> Result<Request, Response> {
    let headers = request.headers();
    let kept = cookie(headers, CSRF).unwrap_or_default().to_owned();
    let is_right = |sent: &str| sent == kept && keys.is_page_token(key, sent);
    let no = || {
        let error = "a change from a browser needs the token of the page: the value of the cookie \
                     __Host-cave_csrf in the header X-CSRF-Token, or in the field csrf_token of the form";
        Err(refused(StatusCode::FORBIDDEN, error))
    };
    if let Some(sent) = headers.get(CSRF_HEADER) {
        return match sent.to_str().is_ok_and(is_right) {
            true => Ok(request),
            false => no(),
        };
    }
    let kind = headers
        .get(header::CONTENT_TYPE)
        .and_then(|kind| kind.to_str().ok());
    let is_form = |kind: &str| kind.starts_with("application/x-www-form-urlencoded");
    if kept.is_empty() || !kind.is_some_and(is_form) {
        return no();
    }
    let (parts, body) = request.into_parts();
    let Ok(body) = to_bytes(body, LONGEST_FORM).await else {
        return Err(refused(
            StatusCode::PAYLOAD_TOO_LARGE,
            "the form is too long",
        ));
    };
    let fields = form_urlencoded::parse(&body).into_owned();
    let (tokens, fields): (Vec<_>, Vec<_>) = fields.partition(|(name, _)| name == CSRF_FIELD);
    let Some((_, sent)) = tokens.first().filter(|(_, sent)| !sent.is_empty()) else {
        return no();
    };
    if is_right(sent) {
        return Ok(Request::from_parts(parts, Body::from(body)));
    }
    match shown {
        // The browser has the token of this session, and the page has not.
        Some(shown) if is_right(&kept) => Err(once_more(&shown, &parts.uri, &fields)),
        _ => no(),
    }
}

/// Gives every form of a page the token `token`, and htmx the header with it.
pub async fn with_page_token(answer: Response, token: &str) -> Response {
    let kind = answer.headers().get(header::CONTENT_TYPE);
    if !kind.is_some_and(|kind| kind.as_bytes().starts_with(b"text/html")) {
        return answer;
    }
    let (mut parts, body) = answer.into_parts();
    let Ok(body) = to_bytes(body, usize::MAX).await else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    parts.headers.remove(header::CONTENT_LENGTH);
    let body = match std::str::from_utf8(&body) {
        Ok(html) => Body::from(put_into(html, token)),
        Err(_) => Body::from(body),
    };
    Response::from_parts(parts, body)
}

fn put_into(html: &str, token: &str) -> String {
    let mut done = String::with_capacity(html.len() + 256);
    let mut rest = html;
    while let Some(at) = rest.find('<') {
        done += &rest[..at];
        rest = &rest[at..];
        let is = |name: &str| {
            let tag = rest.as_bytes().get(1..1 + name.len());
            let after = rest.as_bytes().get(1 + name.len());
            tag.is_some_and(|tag| tag.eq_ignore_ascii_case(name.as_bytes()))
                && after.is_some_and(|b| b.is_ascii_whitespace() || *b == b'>')
        };
        let (is_form, is_body) = (is("form"), is("body"));
        if !is_form && !is_body {
            done.push('<');
            rest = &rest[1..];
            continue;
        }
        let Some(end) = end_of_tag(rest) else {
            break;
        };
        let tag = &rest[..end];
        rest = &rest[end..];
        if is_body {
            done += &format!(
                r#"{} hx-headers='{{"X-CSRF-Token":"{token}"}}'>"#,
                &tag[..tag.len() - 1]
            );
            continue;
        }
        done += tag;
        if tag.to_ascii_lowercase().contains(r#"method="post""#) {
            done += &format!(r#"<input type="hidden" name="{CSRF_FIELD}" value="{token}">"#);
        }
    }
    done + rest
}

/// Behind the `>` of the tag that `html` begins with; one in quotation marks is
/// not the end.
fn end_of_tag(html: &str) -> Option<usize> {
    let mut quoted = None;
    html.bytes()
        .position(|byte| {
            match (quoted, byte) {
                (None, b'"' | b'\'') => quoted = Some(byte),
                (Some(mark), _) if mark == byte => quoted = None,
                (None, b'>') => return true,
                _ => {}
            }
            false
        })
        .map(|at| at + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_form_that_changes_something_has_the_token() {
        let page = concat!(
            "<!DOCTYPE html><html><body class=\"x\"><p>1 < 2 ä</p>",
            "<form method=\"post\" action=\"/a?b>c\"><button></form>",
            "<form action=\"/search\"></form><FORM\nMETHOD=\"POST\"></FORM><formula>",
        );
        let field = r#"<input type="hidden" name="csrf_token" value="abc">"#;
        let expected = concat!(
            "<!DOCTYPE html><html><body class=\"x\" hx-headers='{\"X-CSRF-Token\":\"abc\"}'>",
            "<p>1 < 2 ä</p><form method=\"post\" action=\"/a?b>c\">#<button></form>",
            "<form action=\"/search\"></form><FORM\nMETHOD=\"POST\">#</FORM><formula>",
        );
        assert_eq!(put_into(page, "abc"), expected.replace('#', field));
        for same in [
            "",
            "<",
            "text",
            "<form method=\"post\"",
            "<body",
            "<b>ö</b>",
        ] {
            assert_eq!(put_into(same, "abc"), same);
        }
    }

    #[test]
    fn a_cookie_that_is_there_twice_is_none() {
        let mut headers = HeaderMap::new();
        let line = "a=1; __Host-cave_session=x=y;b=2; b=3";
        headers.append(header::COOKIE, HeaderValue::from_static(line));
        assert_eq!(cookie(&headers, SESSION), Some("x=y"));
        assert_eq!(cookie(&headers, "b"), None);
        assert_eq!(cookie(&headers, "session"), None);
        let more = HeaderValue::from_static("__Host-cave_session=z");
        headers.append(header::COOKIE, more);
        assert_eq!(cookie(&headers, SESSION), None);
    }
}
