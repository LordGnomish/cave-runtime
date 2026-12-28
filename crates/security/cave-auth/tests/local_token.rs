// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The token for the administrator at this computer: what it says, and when
//! the file gets another one.
#![cfg(unix)]

use cave_auth::jwt_middleware::JwtClaims;
use cave_auth::local_token::{LocalToken, addresses_here};
use cave_auth::signing_key::{SigningKey, in_folder};
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode};
use std::fs;
use std::net::SocketAddr;
use std::os::unix::fs::{PermissionsExt, chown, symlink};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;
use tempfile::TempDir;

const HOUR: i64 = 60 * 60;
const NOW: i64 = 1_800_000_000;

/// The server the tokens are for, and the name of its file.
const SERVER: &str = "127.0.0.1:8080";
const FILE: &str = "local-admin-127.0.0.1-8080.token";

fn server() -> SocketAddr {
    SERVER.parse().unwrap()
}

struct Home {
    folder: TempDir,
    key: SigningKey,
}

impl Home {
    fn new() -> Self {
        let folder = TempDir::new().unwrap();
        let (key, _) = in_folder(folder.path()).unwrap();
        Self { folder, key }
    }

    fn token(&self) -> LocalToken {
        let hour = Duration::from_secs(HOUR as u64);
        LocalToken::new(self.key.clone(), self.folder.path(), server(), hour)
    }

    fn file(&self) -> PathBuf {
        self.folder.path().join(FILE)
    }

    /// What the token in the file says. It has to be all that is in the file.
    fn claims(&self) -> JwtClaims {
        let text = fs::read_to_string(self.file()).unwrap();
        let token = text.strip_suffix('\n').unwrap();
        let key = DecodingKey::from_secret(self.key.as_str().as_bytes()).unwrap();
        let mut rules = Validation::new(Algorithm::HS256);
        // The clock of these tests is `NOW`.
        rules.validate_exp = false;
        decode(token, &key, &rules).unwrap().claims
    }

    fn mode(&self) -> u32 {
        let about = fs::symlink_metadata(self.file()).unwrap();
        assert!(about.is_file());
        about.permissions().mode() & 0o7777
    }
}

#[test]
fn it_is_for_an_administrator_and_for_a_limited_time() {
    let home = Home::new();
    let mut token = home.token();
    assert_eq!(token.file(), home.file());
    token.keep(NOW).unwrap();
    let claims = home.claims();
    assert_eq!(claims.sub, "local-admin");
    assert_eq!(claims.roles, ["platform_admin"]);
    assert_eq!(claims.exp as i64, NOW + HOUR);
    assert_eq!(home.mode(), 0o600);
}

#[test]
fn it_is_renewed_when_half_of_its_time_is_over() {
    let home = Home::new();
    let mut token = home.token();
    let mut ends_when_kept_at = |now| {
        token.keep(now).unwrap();
        home.claims().exp as i64
    };
    assert_eq!(ends_when_kept_at(NOW), NOW + HOUR);
    assert_eq!(ends_when_kept_at(NOW + HOUR / 2 - 1), NOW + HOUR);
    let later = NOW + HOUR / 2;
    assert_eq!(ends_when_kept_at(later), later + HOUR);
    assert_eq!(ends_when_kept_at(later + 1), later + HOUR);
    // The computer was asleep, or its clock was wrong.
    let morning = later + 9 * HOUR;
    assert_eq!(ends_when_kept_at(morning), morning + HOUR);
    assert_eq!(ends_when_kept_at(NOW), NOW + HOUR);
}

#[test]
fn a_file_that_is_gone_comes_back() {
    let home = Home::new();
    let mut token = home.token();
    token.keep(NOW).unwrap();
    fs::remove_file(home.file()).unwrap();
    token.keep(NOW + 1).unwrap();
    assert_eq!(home.claims().exp as i64, NOW + 1 + HOUR);
}

/// Whatever has the name when a server starts is from another time.
#[test]
fn the_first_one_takes_the_place_of_what_is_there() {
    let home = Home::new();
    fs::write(home.file(), "from an earlier key").unwrap();
    fs::set_permissions(home.file(), fs::Permissions::from_mode(0o666)).unwrap();
    home.token().keep(NOW).unwrap();
    assert_eq!(home.claims().exp as i64, NOW + HOUR);
    assert_eq!(home.mode(), 0o600);

    // A link is replaced, and what it leads to is left alone.
    let home = Home::new();
    let elsewhere = home.folder.path().join("elsewhere");
    fs::write(&elsewhere, "something else").unwrap();
    symlink(&elsewhere, home.file()).unwrap();
    home.token().keep(NOW).unwrap();
    assert_eq!(home.mode(), 0o600);
    assert_eq!(fs::read_to_string(&elsewhere).unwrap(), "something else");
}

#[test]
fn who_reads_it_meanwhile_gets_the_whole_of_one() {
    let home = Home::new();
    let mut token = home.token();
    token.keep(NOW).unwrap();
    let done = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let reads = scope.spawn(|| {
            let mut reads = 0;
            while !done.load(Ordering::Relaxed) {
                home.claims();
                reads += 1;
            }
            reads
        });
        for renewal in 1..=300 {
            let kept = token.keep(NOW + renewal * HOUR);
            if kept.is_err() || reads.is_finished() {
                break;
            }
        }
        done.store(true, Ordering::Relaxed);
        assert!(reads.join().unwrap() > 0);
    });
    let mut names: Vec<_> = fs::read_dir(home.folder.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    names.sort();
    assert_eq!(names, ["jwt.key", FILE]);
}

/// With a key from outside, the token is the first thing in the folder.
#[test]
fn the_first_one_makes_the_folder_and_the_next_ones_do_not() {
    let home = Home::new();
    let folder = home.folder.path().join("not/there/yet");
    let two_seconds = Duration::from_secs(2);
    let mut token = LocalToken::new(home.key.clone(), &folder, server(), two_seconds);
    token.keep(NOW).unwrap();
    assert!(folder.join(FILE).exists());
    let mode = fs::metadata(&folder).unwrap().permissions().mode();
    assert_eq!(mode & 0o7777, 0o700);

    // Who takes the folder away while the server runs wants it gone.
    fs::remove_dir_all(&folder).unwrap();
    assert!(token.keep(NOW + 2).is_err());
    assert!(!folder.exists());
}

fn seconds() -> i64 {
    chrono::Utc::now().timestamp()
}

/// With the clock of the computer: the next token is there while the one
/// before is still good, by some seconds even here.
#[tokio::test]
async fn a_server_that_runs_always_has_one_that_is_good() {
    let home = Home::new();
    let lifetime = Duration::from_secs(8);
    let mut token = LocalToken::new(home.key.clone(), home.folder.path(), server(), lifetime);
    token.keep(seconds()).unwrap();
    let ends = home.claims().exp as i64;
    let running = tokio::spawn(async move {
        let period = Duration::from_millis(50);
        token.look_after(period, |e| panic!("{e}")).await
    });
    let next = loop {
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(seconds() < ends, "it has ended");
        let next = home.claims().exp as i64;
        if next != ends {
            break next;
        }
    };
    assert!(next > ends);
    assert!(!running.is_finished());
}

/// It is tried again and again, and said once.
#[tokio::test]
async fn a_file_that_cannot_be_written_is_told_once() {
    let home = Home::new();
    let folder = home.folder.path().join("data");
    let minute = Duration::from_secs(60);
    let mut token = LocalToken::new(home.key.clone(), &folder, server(), minute);
    token.keep(seconds()).unwrap();
    let told = Arc::new(AtomicUsize::new(0));
    let counter = told.clone();
    let running = tokio::spawn(async move {
        let failed = move |_| {
            counter.fetch_add(1, Ordering::Relaxed);
        };
        token.look_after(Duration::from_millis(10), failed).await
    });
    let wait = || tokio::time::sleep(Duration::from_millis(200));
    for times in 1..=2 {
        fs::remove_dir_all(&folder).unwrap();
        wait().await;
        assert_eq!(told.load(Ordering::Relaxed), times);
        fs::create_dir(&folder).unwrap();
        wait().await;
        assert!(folder.join(FILE).exists());
    }
    assert!(!running.is_finished());
}

/// Two servers with two keys can have one folder.
#[test]
fn every_server_has_a_file_of_its_own() {
    let home = Home::new();
    let hour = Duration::from_secs(HOUR as u64);
    let folder = home.folder.path();
    let addresses = ["127.0.0.1:8080", "127.0.0.1:8081", "[::1]:8080"];
    let files: Vec<_> = addresses
        .iter()
        .map(|address| {
            let address = address.parse().unwrap();
            let mut token = LocalToken::new(home.key.clone(), folder, address, hour);
            token.keep(NOW).unwrap();
            token.file().to_owned()
        })
        .collect();
    assert_eq!(files[0], home.file());
    assert_eq!(fs::read_dir(folder).unwrap().count(), 1 + addresses.len());
}

#[test]
fn a_server_that_ends_takes_its_file_with_it() {
    let home = Home::new();
    let mut token = home.token();
    // There is none yet, and what has the name is not from this server.
    fs::write(home.file(), "from an earlier start").unwrap();
    token.remove().unwrap();
    assert!(home.file().exists());

    token.keep(NOW).unwrap();
    token.remove().unwrap();
    assert!(!home.file().exists());
    token.remove().unwrap();

    // Neither is a file that somebody has put there since.
    token.keep(NOW).unwrap();
    fs::write(home.file(), "somebody else's").unwrap();
    token.remove().unwrap();
    assert!(home.file().exists());

    // It is not an error if somebody was faster.
    token.keep(NOW).unwrap();
    fs::remove_file(home.file()).unwrap();
    token.remove().unwrap();
    assert!(home.folder.path().join("jwt.key").exists());
}

/// Only root can give a folder away. Its owner decides what is in it.
#[test]
fn there_is_none_in_a_folder_of_another_user() {
    let home = Home::new();
    let mut token = home.token();
    if chown(home.folder.path(), Some(12345), None).is_ok() {
        let refused = token.keep(NOW).unwrap_err().to_string();
        assert!(refused.contains("12345"), "{refused}");
        assert!(!home.file().exists());
    }
}

/// Where a program on the same computer, and nothing in between, finds the
/// server. One that listens for others only has no such address.
#[test]
fn the_addresses_here_are_those_that_lead_to_the_server() {
    let here = |listens: &str, ipv4_too| {
        let addresses = addresses_here(listens.parse().unwrap(), ipv4_too);
        let addresses: Vec<_> = addresses.iter().map(SocketAddr::to_string).collect();
        addresses.join(" ")
    };
    for (listens, expected) in [
        ("127.0.0.1:8080", "127.0.0.1:8080"),
        ("127.0.0.2:9000", "127.0.0.2:9000"),
        ("0.0.0.0:8080", "127.0.0.1:8080"),
        ("[::1]:8080", "[::1]:8080"),
        ("[::ffff:127.0.0.1]:8080", "127.0.0.1:8080"),
        ("[::ffff:0.0.0.0]:8080", "127.0.0.1:8080"),
        ("[::]:8080", "[::1]:8080"),
        ("192.0.2.7:8080", ""),
        ("[2001:db8::1]:8080", ""),
        ("[::ffff:192.0.2.7]:8080", ""),
        ("[fe80::1]:8080", ""),
    ] {
        assert_eq!(here(listens, false), expected, "{listens}");
    }
    assert_eq!(here("[::]:8080", true), "127.0.0.1:8080 [::1]:8080");
    // This is about `[::]` alone.
    assert_eq!(here("[::1]:8080", true), "[::1]:8080");
}
