// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
use super::parts::{Board, Parts, State};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn state_of(board: &Board, name: &str) -> State {
    let all = board.all();
    let part = all.iter().find(|part| part.name == name);
    part.unwrap_or_else(|| panic!("no {name}")).state.clone()
}

/// Lets time pass until `done`, a day at most.
async fn until(what: &str, done: impl Fn() -> bool) {
    for _ in 0..864_000 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("never: {what}");
}

#[tokio::test(start_paused = true)]
async fn a_part_that_ends_starts_again_after_a_pause_that_grows() {
    let board = Board::default();
    let mut parts = Parts::new(board.clone());
    let begin = tokio::time::Instant::now();
    let starts = Arc::new(Mutex::new(Vec::new()));
    let seen = starts.clone();
    parts.begin("ends", move |_| {
        let seen = seen.clone();
        async move {
            let count = {
                let mut seen = seen.lock().unwrap();
                seen.push(begin.elapsed().as_secs());
                seen.len()
            };
            match count {
                1 => Err("nobody is there".to_string()),
                2 => panic!("this is wrong"),
                _ => Ok(()),
            }
        }
    });
    until("nine starts", || starts.lock().unwrap().len() == 9).await;
    assert_eq!(
        starts.lock().unwrap()[..],
        [0, 1, 3, 7, 15, 31, 63, 123, 183]
    );
    assert!(!board.is_ready());
    parts.stop().await;
    assert_eq!(state_of(&board, "ends"), State::Stopped);
}

#[tokio::test(start_paused = true)]
async fn the_other_parts_go_on_and_the_reason_is_told() {
    let board = Board::default();
    let mut parts = Parts::new(board.clone());
    parts.begin("good", |run| async move {
        run.ready();
        run.stop.cancelled().await;
        Ok(())
    });
    parts.begin("bad", |_| async { Err("no such program".to_string()) });
    until(
        "the reason",
        || matches!(state_of(&board, "bad"), State::Failed(why) if why == "no such program"),
    )
    .await;
    tokio::time::sleep(Duration::from_secs(3600)).await;
    assert_eq!(state_of(&board, "good"), State::Ready);
    assert_eq!(board.all()[0].starts, 1);
    parts.stop().await;
}

#[tokio::test(start_paused = true)]
async fn a_part_that_ran_for_long_begins_with_a_short_pause_again() {
    let board = Board::default();
    let mut parts = Parts::new(board.clone());
    let count = Arc::new(AtomicUsize::new(0));
    let seen = count.clone();
    parts.begin("long", move |_| {
        let number = seen.fetch_add(1, Ordering::SeqCst);
        async move {
            if number == 5 {
                tokio::time::sleep(Duration::from_secs(3600)).await;
            }
            Err("over".to_string())
        }
    });
    until("the sixth start", || count.load(Ordering::SeqCst) == 6).await;
    let begin = tokio::time::Instant::now();
    until("the seventh", || count.load(Ordering::SeqCst) == 7).await;
    assert!(begin.elapsed().as_secs() <= 3602, "{:?}", begin.elapsed());
    parts.stop().await;
}

#[tokio::test(start_paused = true)]
async fn the_last_part_is_stopped_first_and_nobody_is_waited_for_for_ever() {
    let board = Board::default();
    let mut parts = Parts::new(board.clone());
    let order = Arc::new(Mutex::new(Vec::new()));
    for name in ["network", "kubelet", "scheduler"] {
        let order = order.clone();
        parts.begin(name, move |run| {
            let order = order.clone();
            async move {
                run.stop.cancelled().await;
                order.lock().unwrap().push(name);
                if name == "kubelet" {
                    std::future::pending::<()>().await;
                }
                Ok(())
            }
        });
    }
    tokio::time::sleep(Duration::from_secs(1)).await;
    let begin = tokio::time::Instant::now();
    parts.stop().await;
    assert_eq!(*order.lock().unwrap(), ["scheduler", "kubelet", "network"]);
    assert!(begin.elapsed() < Duration::from_secs(30));
}

#[test]
fn without_parts_nothing_is_missing() {
    let board = Board::default();
    assert!(board.is_ready() && board.all().is_empty());
}
