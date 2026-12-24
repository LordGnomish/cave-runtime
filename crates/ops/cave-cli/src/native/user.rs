// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! `cavectl user`: the people who can sign in to the server.
//!
//! A password never stands in the command line, which every user of the
//! computer can read. It is typed without being shown, or comes from a file or,
//! if that is no terminal, on standard input, one in a line.

use crate::client::{ApiClient, is_this_computer};
use anyhow::{Context, Result, bail, ensure};
use clap::{Args, Subcommand};
use serde_json::{Value, json};
use std::io::{self, IsTerminal, Write};
use std::path::PathBuf;

#[derive(Subcommand, Debug)]
pub enum UserCmd {
    /// Show everybody who can sign in
    List,
    /// Add a person; asks for the password
    Add {
        name: String,
        #[command(flatten)]
        rights: Rights,
        /// The person's address for mail
        #[arg(long, default_value = "")]
        email: String,
        #[command(flatten)]
        from: From,
    },
    /// Set the password of a person, and end their sessions
    Passwd {
        name: String,
        /// Change your own: asks for the present password. It needs a token, as
        /// everything does; without one there is /account/password in the portal
        #[arg(long)]
        own: bool,
        #[command(flatten)]
        from: From,
    },
    /// Set the roles of a person, and end their sessions
    Roles {
        name: String,
        #[command(flatten)]
        rights: Rights,
    },
    /// Keep a person from signing in, and end their sessions
    Disable { name: String },
    /// Let a person sign in again
    Enable { name: String },
    /// End all sessions of a person
    SignOut { name: String },
    /// Remove a person, and end their sessions
    Remove { name: String },
}

#[derive(Args, Debug)]
pub struct Rights {
    /// platform_admin, module_admin, developer, viewer, auditor, tenant_admin,
    /// tenant_developer or tenant_viewer; several with commas between them
    #[arg(long = "role", required = true, value_delimiter = ',')]
    roles: Vec<String>,
    /// The tenant that the tenant_ roles are for
    #[arg(long)]
    tenant: Option<String>,
}

/// Where the password comes from.
#[derive(Args, Debug)]
pub struct From {
    /// A file with the password in the first line, instead of typing it. With
    /// --own the new one is in the second line
    #[arg(long, value_name = "FILE")]
    password_file: Option<PathBuf>,
}

const USERS: &str = "/api/auth/users";

pub async fn dispatch(client: &ApiClient, cmd: UserCmd) -> Result<()> {
    match cmd {
        UserCmd::List => {
            let people = client.fetch(USERS).await?;
            client.show(&people, &table(&people));
            Ok(())
        }
        UserCmd::Add {
            name,
            rights: Rights { roles, tenant },
            email,
            from,
        } => {
            path(&name, "")?;
            let [password] = passwords(client, from, ["Password"])?;
            let person = json!({
                "name": name,
                "email": email,
                "roles": roles,
                "tenant": tenant,
                "password": password,
            });
            client.post_secret(USERS, person).await
        }
        UserCmd::Passwd {
            name,
            own: true,
            from,
        } => {
            let [present, new] = passwords(client, from, ["Present password", "New password"])?;
            let change = json!({ "name": name, "present": present, "new": new });
            client.post_secret("/api/auth/password", change).await
        }
        UserCmd::Passwd {
            name,
            own: false,
            from,
        } => {
            let path = path(&name, "/password")?;
            let [password] = passwords(client, from, ["New password"])?;
            client
                .post_secret(&path, json!({ "password": password }))
                .await
        }
        UserCmd::Roles {
            name,
            rights: Rights { roles, tenant },
        } => {
            let rights = json!({ "roles": roles, "tenant": tenant });
            client.post(&path(&name, "/roles")?, rights).await
        }
        UserCmd::Disable { name } => client.post(&path(&name, "/disable")?, json!({})).await,
        UserCmd::Enable { name } => client.post(&path(&name, "/enable")?, json!({})).await,
        UserCmd::SignOut { name } => client.delete(&path(&name, "/sessions")?).await,
        UserCmd::Remove { name } => client.delete(&path(&name, "")?).await,
    }
}

/// The list for a person who reads it.
fn table(people: &Value) -> Value {
    let row = |person: &Value| {
        let roles = person["roles"].as_array().into_iter().flatten();
        let roles: Vec<_> = roles.filter_map(Value::as_str).collect();
        let added = person["added"].as_i64().unwrap_or_default();
        let added = chrono::DateTime::from_timestamp(added, 0);
        json!({
            "name": person["name"],
            "roles": roles.join(", "),
            "tenant": person["tenant"],
            "email": person["email"],
            "state": match person["disabled"].as_bool() {
                Some(true) => "disabled",
                _ => "can sign in",
            },
            "sessions": person["sessions"],
            "added": added.map(|time| time.format("%Y-%m-%d").to_string()),
        })
    };
    people.as_array().into_iter().flatten().map(row).collect()
}

/// The path of one person. The names the server takes mean nothing else in an
/// address; any other could be one of another route.
fn path(name: &str, what: &str) -> Result<String> {
    let good = |c: char| c.is_ascii_alphanumeric() || "._-@+".contains(c);
    let begins = name.starts_with(|c: char| c.is_ascii_alphanumeric());
    ensure!(
        begins && name.chars().all(good),
        "a name has letters, digits, or . _ - @ +, and begins with a letter or a digit"
    );
    Ok(format!("{USERS}/{name}{what}"))
}

/// One password for each of `labels`. The last one is new, so it is typed
/// twice at a terminal.
fn passwords<const N: usize>(
    client: &ApiClient,
    from: From,
    labels: [&str; N],
) -> Result<[String; N]> {
    if client.sends_in_the_clear() {
        eprintln!("the password goes to the server without encryption: its address is http://");
    }
    let in_file = from.password_file.map(|file| {
        let text = std::fs::read_to_string(&file);
        text.with_context(|| format!("cannot read {}", file.display()))
    });
    let in_file = in_file.transpose()?;
    let mut lines = in_file.as_deref().map(str::lines);
    let at_terminal = lines.is_none() && io::stdin().is_terminal();
    let mut typed = Vec::with_capacity(N);
    for label in labels {
        typed.push(match &mut lines {
            Some(lines) => lines.next().unwrap_or_default().to_owned(),
            None if at_terminal => typed_unseen(label)?,
            None => line()?,
        });
    }
    if at_terminal && typed_unseen("The new one again")? != *typed.last().context("no password")? {
        bail!("the two are not the same");
    }
    ensure!(!typed.iter().any(String::is_empty), "there is no password");
    typed
        .try_into()
        .map_err(|_| anyhow::anyhow!("there is a password missing"))
}

fn line() -> Result<String> {
    let mut line = String::new();
    let read = io::stdin().read_line(&mut line);
    read.context("cannot read the password from standard input")?;
    Ok(line.trim_end_matches(['\r', '\n']).to_owned())
}

fn typed_unseen(label: &str) -> Result<String> {
    eprint!("{label}: ");
    io::stderr().flush()?;
    let typed = {
        let _unseen = Unseen::begin().context("the terminal cannot hide what is typed")?;
        line()
    };
    eprintln!();
    typed
}

/// The terminal shows nothing of what is typed for as long as this is there.
#[cfg(unix)]
struct Unseen(nix::sys::termios::Termios);

#[cfg(unix)]
impl Unseen {
    fn begin() -> Result<Self> {
        use nix::sys::termios::{LocalFlags, SetArg, tcgetattr, tcsetattr};
        let before = tcgetattr(io::stdin())?;
        let mut hidden = before.clone();
        hidden.local_flags.remove(LocalFlags::ECHO);
        tcsetattr(io::stdin(), SetArg::TCSAFLUSH, &hidden)?;
        Ok(Self(before))
    }
}

#[cfg(unix)]
impl Drop for Unseen {
    fn drop(&mut self) {
        use nix::sys::termios::{SetArg, tcsetattr};
        let _ = tcsetattr(io::stdin(), SetArg::TCSANOW, &self.0);
    }
}

#[cfg(not(unix))]
struct Unseen;

#[cfg(not(unix))]
impl Unseen {
    fn begin() -> Result<Self> {
        bail!("send the password on standard input here")
    }
}

impl ApiClient {
    /// Whether what is sent can be read on the way.
    fn sends_in_the_clear(&self) -> bool {
        let server = self.server();
        server.starts_with("http://") && !is_this_computer(server)
    }
}
