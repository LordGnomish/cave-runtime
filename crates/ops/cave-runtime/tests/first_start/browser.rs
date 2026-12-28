// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Signs in as a browser does it.

use crate::server::Server;
use std::collections::BTreeMap;

pub const FORM: &str = "Content-Type: application/x-www-form-urlencoded\r\n";

/// What a browser has: the cookies, by name.
pub struct Browser<'a> {
    pub server: &'a Server,
    pub cookies: BTreeMap<String, String>,
    /// Lines that go with every request.
    pub more: String,
}

/// The sign-in page, as somebody fills it in.
pub struct SignInForm {
    pub address: String,
    pub more: String,
}

impl SignInForm {
    pub fn send(
        &self,
        server: &Server,
        name: &str,
        password: &str,
        new: Option<&str>,
    ) -> (u16, String) {
        let mut fields = vec![("username", name), ("password", password)];
        if let Some(new) = new {
            fields.extend([("new_password", new), ("again", new)]);
        }
        let headers = format!("{FORM}{}", self.more);
        server.ask("POST", &self.address, &headers, &form(&fields))
    }
}

/// The value of a header.
pub fn header<'a>(answer: &'a str, name: &str) -> Option<&'a str> {
    let head = answer.split("\r\n\r\n").next()?;
    let mut lines = head.lines();
    lines.find_map(|line| line.strip_prefix(name)?.strip_prefix(": "))
}

/// Where an answer sends the browser, on this server.
pub fn location(answer: &str) -> &str {
    let to = header(answer, "location").unwrap_or_else(|| panic!("{answer}"));
    match to.split_once("://") {
        Some((_, rest)) => &rest[rest.find('/').unwrap()..],
        None => to,
    }
}

impl<'a> Browser<'a> {
    pub fn new(server: &'a Server) -> Self {
        Self {
            server,
            cookies: BTreeMap::new(),
            more: String::new(),
        }
    }

    /// The headers with the cookies, and with the token of the page.
    pub fn headers(&self) -> String {
        let cookies: Vec<_> = (self.cookies.iter())
            .map(|(name, value)| format!("{name}={value}"))
            .collect();
        let mut headers = self.more.clone();
        if !cookies.is_empty() {
            headers += &format!("Cookie: {}\r\n", cookies.join("; "));
        }
        if let Some(token) = self.cookies.get("__Host-cave_csrf") {
            headers += &format!("X-CSRF-Token: {token}\r\n");
        }
        headers
    }

    pub fn get(&mut self, path: &str) -> (u16, String) {
        let headers = format!("{}Accept: text/html,*/*;q=0.8\r\n", self.headers());
        let (status, answer) = self.server.ask("GET", path, &headers, "");
        self.keep(&answer);
        (status, answer)
    }

    pub fn keep(&mut self, answer: &str) {
        let head = answer.split("\r\n\r\n").next().unwrap();
        for line in head.lines() {
            let Some(cookie) = line.strip_prefix("set-cookie: ") else {
                continue;
            };
            let (name, rest) = cookie.split_once('=').unwrap();
            let value = rest.split(';').next().unwrap();
            match cookie.contains("Max-Age=0") {
                true => self.cookies.remove(name),
                false => self.cookies.insert(name.into(), value.into()),
            };
        }
    }

    /// Opens `page`, which leads to the form.
    pub fn sign_in_form(&mut self, page: &str) -> SignInForm {
        let (status, answer) = self.get(page);
        assert_eq!(status, 302, "{answer}");
        let begin = location(&answer).to_owned();
        assert!(begin.starts_with("/auth/login"), "{begin}");
        let (status, answer) = self.get(&begin);
        assert_eq!(status, 302, "{answer}");
        SignInForm {
            address: location(&answer).to_owned(),
            more: self.more.clone(),
        }
    }

    /// Signs in at the form, and goes where that leads. The answer is the
    /// first one that is no redirect to the callback.
    pub fn sign_in(&mut self, page: &str, name: &str, password: &str) -> (u16, String) {
        let form = self.sign_in_form(page);
        let (status, answer) = form.send(self.server, name, password, None);
        if status != 303 {
            return (status, answer);
        }
        let back = location(&answer).to_owned();
        assert!(back.starts_with("/auth/callback?"), "{back}");
        self.get(&back)
    }
}

/// Fields of a form, written as a browser writes them.
pub fn form(fields: &[(&str, &str)]) -> String {
    let escaped = |text: &str| -> String {
        let one = |byte: u8| match byte {
            b if b.is_ascii_alphanumeric() => char::from(b).to_string(),
            b => format!("%{b:02X}"),
        };
        text.bytes().map(one).collect()
    };
    let field = |(name, value): &(&str, &str)| format!("{name}={}", escaped(value));
    fields.iter().map(field).collect::<Vec<_>>().join("&")
}
