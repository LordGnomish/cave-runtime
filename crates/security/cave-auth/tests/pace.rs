// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! How long somebody waits who tries a password. The clock of these tests goes
//! on only when everybody waits.

use cave_auth::pace::{Pace, TooMany};
use std::net::IpAddr;
use std::time::Duration;
use tokio::time::Instant;

/// As many are looked at together as there are in these tests.
const MANY: usize = 1024;

fn address(text: &str) -> Option<IpAddr> {
    Some(text.parse().unwrap())
}

/// How long the next try from `from` waits, and it is a wrong one.
async fn wrong(pace: &Pace, from: &str) -> Duration {
    let before = Instant::now();
    let one = pace.begin(address(from)).await.unwrap();
    let waited = before.elapsed();
    drop(one);
    waited
}

#[tokio::test(start_paused = true)]
async fn later_tries_wait_longer_up_to_some_seconds() {
    let pace = Pace::new(MANY);
    let mut waits = vec![];
    for _ in 0..10 {
        waits.push(wrong(&pace, "192.0.2.1").await.as_millis());
    }
    let expected = [0, 0, 0, 500, 1000, 2000, 4000, 8000, 8000, 8000];
    assert_eq!(waits, expected);
    // Nobody else waits for that.
    assert_eq!(wrong(&pace, "192.0.2.2").await, Duration::ZERO);
    // And nobody forever.
    tokio::time::sleep(Duration::from_secs(10 * 60)).await;
    assert_eq!(wrong(&pace, "192.0.2.1").await, Duration::ZERO);
}

#[tokio::test(start_paused = true)]
async fn a_right_password_does_not_count() {
    let pace = Pace::new(MANY);
    for _ in 0..20 {
        let before = Instant::now();
        pace.begin(address("192.0.2.1")).await.unwrap().right();
        assert_eq!(before.elapsed(), Duration::ZERO);
    }
    // It does not take back the wrong ones before it either: whoever has a
    // password of their own could try those of others without a wait.
    for _ in 0..4 {
        wrong(&pace, "192.0.2.1").await;
    }
    pace.begin(address("192.0.2.1")).await.unwrap().right();
    assert!(wrong(&pace, "192.0.2.1").await >= Duration::from_millis(500));
}

/// The addresses of one network of IPv6 are one: whoever has it, has them all.
#[tokio::test(start_paused = true)]
async fn an_address_is_one_however_it_is_written() {
    for (one, other, same) in [
        ("2001:db8::1", "2001:db8::2", true),
        ("2001:db8::1", "2001:db8:0:1::1", false),
        ("192.0.2.1", "::ffff:192.0.2.1", true),
        ("192.0.2.1", "192.0.2.2", false),
    ] {
        let pace = Pace::new(MANY);
        for _ in 0..5 {
            wrong(&pace, one).await;
        }
        let waits = wrong(&pace, other).await > Duration::ZERO;
        assert_eq!(waits, same, "{one} {other}");
    }
}

#[tokio::test(start_paused = true)]
async fn many_wrong_tries_from_everywhere_slow_everybody_a_little() {
    let pace = Pace::new(MANY);
    let from = |number: u32| format!("198.51.{}.{}", number / 256, number % 256);
    for number in 0..100 {
        assert_eq!(wrong(&pace, &from(number)).await, Duration::ZERO);
    }
    assert_eq!(wrong(&pace, "192.0.2.1").await, Duration::from_secs(1));
    let mut longest = Duration::ZERO;
    let mut tries = tokio::task::JoinSet::new();
    for number in 100..400 {
        let (pace, from) = (pace.clone(), from(number));
        tries.spawn(async move { wrong(&pace, &from).await });
    }
    while let Some(waited) = tries.join_next().await {
        longest = longest.max(waited.unwrap());
    }
    assert_eq!(wrong(&pace, "192.0.2.2").await, Duration::from_secs(2));
    assert!(longest <= Duration::from_secs(2));
    tokio::time::sleep(Duration::from_secs(4 * 60)).await;
    assert_eq!(wrong(&pace, "192.0.2.1").await, Duration::ZERO);
}

#[tokio::test(start_paused = true)]
async fn not_everybody_can_wait_at_once() {
    let pace = Pace::new(MANY);
    let mut here = vec![];
    for _ in 0..256 {
        here.push(pace.begin(address("192.0.2.1")).await.unwrap());
    }
    let refused = pace.begin(address("192.0.2.1")).await;
    assert!(matches!(refused, Err(TooMany)));
    // One address does not take the places of the others.
    here.push(pace.begin(address("192.0.2.2")).await.unwrap());
    here.remove(0).right();
    here.push(pace.begin(address("192.0.2.1")).await.unwrap());
}

/// Those who wait take no place from anybody: whoever has the right password
/// gets in after the wait, however many others try at the same time.
#[tokio::test(start_paused = true)]
async fn the_right_password_gets_in_beside_many_wrong_ones() {
    // All of them at one address, and at many.
    for addresses in [1, 16] {
        // Two passwords are looked at together, and the others are next.
        let pace = Pace::new(2);
        let mut others = tokio::task::JoinSet::new();
        for number in 0..16 * 33 {
            // As many as one address can have.
            if addresses == 1 && number >= 200 {
                break;
            }
            let from = format!("192.0.2.{}", 1 + number % addresses);
            let pace = pace.clone();
            others.spawn(async move {
                loop {
                    // Someone looks at the password.
                    let one = pace.begin(address(&from)).await;
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    drop(one);
                }
            });
        }
        tokio::time::sleep(Duration::from_secs(60)).await;
        for from in ["192.0.2.1", "198.51.100.1"] {
            for _ in 0..10 {
                let before = Instant::now();
                let one = pace.begin(address(from)).await;
                one.unwrap_or_else(|e| panic!("{addresses} {from}: {e}"))
                    .right();
                assert!(before.elapsed() <= Duration::from_secs(15), "{from}");
            }
        }
    }
}

/// The addresses take turns, so that somebody at another one waits for as many
/// tries as there are addresses.
#[tokio::test(start_paused = true)]
async fn the_addresses_take_turns() {
    let pace = Pace::new(1);
    let look = Duration::from_millis(20);
    let mut others = tokio::task::JoinSet::new();
    for number in 0..8 * 256 {
        let pace = pace.clone();
        let from = address(&format!("192.0.2.{}", number % 8));
        others.spawn(async move {
            let one = pace.begin(from).await.unwrap();
            tokio::time::sleep(look).await;
            one.right();
        });
    }
    tokio::time::sleep(Duration::from_millis(1)).await;
    for _ in 0..3 {
        let before = Instant::now();
        pace.begin(address("198.51.100.1")).await.unwrap().right();
        assert!(before.elapsed() <= look * 9, "{:?}", before.elapsed());
    }
    // Whoever goes away while others are looked at leaves no gap.
    others.abort_all();
    while others.join_next().await.is_some() {}
    let before = Instant::now();
    pace.begin(address("198.51.100.1")).await.unwrap().right();
    assert_eq!(before.elapsed(), Duration::ZERO);
}

/// A customer has a network of 56 bits as often as one of 64 (RFC 6177), and all
/// of it is one place. Others can have the rest of it, so it takes more.
#[tokio::test(start_paused = true)]
async fn many_networks_of_one_customer_count_together() {
    let pace = Pace::new(MANY);
    let from = |number: u32| format!("2001:db8:0:{number:x}::1");
    for number in 0..10 {
        assert_eq!(wrong(&pace, &from(number)).await, Duration::ZERO);
    }
    for number in 10..60 {
        wrong(&pace, &from(number)).await;
    }
    assert!(wrong(&pace, &from(100)).await >= Duration::from_secs(4));
    // Another network of 56 bits.
    assert_eq!(wrong(&pace, &from(0x100)).await, Duration::ZERO);
    let pace = Pace::new(MANY);
    let mut here = vec![];
    for number in 0..256 {
        here.push(pace.begin(address(&from(number))).await.unwrap());
    }
    assert!(pace.begin(address(&from(1))).await.is_err());
    assert!(pace.begin(address(&from(0x100))).await.is_ok());
}

/// Those who come together with the right password get in one after the other.
#[tokio::test(start_paused = true)]
async fn whoever_is_next_waits_and_is_not_refused() {
    let pace = Pace::new(2);
    let mut tries = tokio::task::JoinSet::new();
    let before = Instant::now();
    for number in 0..100 {
        let pace = pace.clone();
        let from = address(&format!("192.0.2.{number}"));
        tries.spawn(async move {
            let one = pace.begin(from).await.unwrap();
            tokio::time::sleep(Duration::from_millis(20)).await;
            one.right();
        });
    }
    while let Some(done) = tries.join_next().await {
        done.unwrap();
    }
    assert_eq!(before.elapsed(), Duration::from_secs(1));
}

/// Whoever goes away while waiting has tried nothing, and gives the place back.
/// Whoever goes away while the password is looked at has tried one.
#[tokio::test(start_paused = true)]
async fn whoever_goes_away_leaves_the_place() {
    let pace = Pace::new(MANY);
    for _ in 0..5 {
        wrong(&pace, "192.0.2.1").await;
    }
    for _ in 0..100 {
        let begun = pace.begin(address("192.0.2.1"));
        let gone = tokio::time::timeout(Duration::from_millis(1), begun).await;
        assert!(gone.is_err());
    }
    assert_eq!(wrong(&pace, "192.0.2.1").await, Duration::from_secs(2));
}

/// What is kept for an address has an end, however many there are.
#[tokio::test(start_paused = true)]
async fn the_list_of_addresses_has_an_end() {
    let pace = Pace::new(MANY);
    for number in 0..11_000_u32 {
        let [_, a, b, c] = number.to_be_bytes();
        wrong(&pace, &format!("10.{a}.{b}.{c}")).await;
    }
    assert!(pace.addresses() <= 10_000, "{}", pace.addresses());
}
