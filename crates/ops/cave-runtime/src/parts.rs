// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The parts of a node: each runs in a task of its own. One that ends, for
//! whatever reason, is a line in the log and starts again after a pause; the
//! others go on.

use serde::Serialize;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

const FIRST_PAUSE: Duration = Duration::from_secs(1);
const LONGEST_PAUSE: Duration = Duration::from_secs(60);
/// One that ran for so long begins with the first pause again.
const LONG: Duration = Duration::from_secs(600);
/// How long a part has to end when it is asked to.
const PATIENCE: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase", tag = "state", content = "why")]
pub enum State {
    /// It runs and is not ready yet, and why if it has said so.
    Starting(String),
    Ready,
    /// It ended and starts again soon.
    Failed(String),
    Stopped,
}

impl State {
    pub fn word(&self) -> &'static str {
        match self {
            Self::Starting(_) => "starting",
            Self::Ready => "ready",
            Self::Failed(_) => "failed",
            Self::Stopped => "stopped",
        }
    }

    pub fn why(&self) -> &str {
        match self {
            Self::Starting(why) | Self::Failed(why) => why,
            Self::Ready | Self::Stopped => "",
        }
    }
}

/// What is told about a part.
#[derive(Debug, Clone, Serialize)]
pub struct Shown {
    pub name: &'static str,
    #[serde(flatten)]
    pub state: State,
    /// How often it was started.
    pub starts: u64,
}

/// All parts and how they are, for the routes that tell it.
#[derive(Debug, Clone, Default)]
pub struct Board(Arc<Mutex<Vec<Shown>>>);

impl Board {
    fn lock(&self) -> MutexGuard<'_, Vec<Shown>> {
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn all(&self) -> Vec<Shown> {
        self.lock().clone()
    }

    /// Whether every part there is is ready.
    pub fn is_ready(&self) -> bool {
        self.lock().iter().all(|part| part.state == State::Ready)
    }

    fn change(&self, name: &'static str, change: impl FnOnce(&mut Shown)) {
        let mut all = self.lock();
        if let Some(part) = all.iter_mut().find(|part| part.name == name) {
            change(part);
        }
    }
}

/// One run of a part: when it is to end, and where it says how it is.
#[derive(Clone)]
pub struct Run {
    name: &'static str,
    board: Board,
    pub stop: CancellationToken,
}

impl Run {
    pub fn ready(&self) {
        self.say(State::Ready);
    }

    pub fn not_ready(&self, why: impl Into<String>) {
        self.say(State::Starting(why.into()));
    }

    /// Notes how it is, and writes it to the log if that is new.
    fn say(&self, state: State) {
        self.board.change(self.name, |part| {
            if part.state != state {
                match &state {
                    State::Starting(why) => {
                        tracing::info!(part = self.name, "it is not ready: {why}");
                    }
                    _ => tracing::info!(part = self.name, "it is ready"),
                }
                part.state = state;
            }
        });
    }
}

type Work = Pin<Box<dyn Future<Output = Result<(), String>> + Send>>;

/// The parts that run, in the order of their start.
pub struct Parts {
    board: Board,
    running: Vec<(&'static str, CancellationToken, JoinHandle<()>)>,
}

impl Parts {
    pub fn new(board: Board) -> Self {
        Self {
            board,
            running: Vec::new(),
        }
    }

    /// Runs what `work` makes until [`stop`](Self::stop), again and again.
    pub fn begin<F>(&mut self, name: &'static str, work: impl Fn(Run) -> F + Send + Sync + 'static)
    where
        F: Future<Output = Result<(), String>> + Send + 'static,
    {
        self.board.lock().push(Shown {
            name,
            state: State::Starting(String::new()),
            starts: 0,
        });
        let run = Run {
            name,
            board: self.board.clone(),
            stop: CancellationToken::new(),
        };
        let stop = run.stop.clone();
        let work = move |run| -> Work { Box::pin(work(run)) };
        let task = tokio::spawn(again_and_again(run, work));
        self.running.push((name, stop, task));
    }

    /// Stops the parts one after the other, the last one first. One that does
    /// not end in time is dropped.
    pub async fn stop(self) {
        for (name, stop, mut task) in self.running.into_iter().rev() {
            stop.cancel();
            if tokio::time::timeout(PATIENCE, &mut task).await.is_err() {
                tracing::warn!(part = name, "it does not end and is dropped");
                task.abort();
                task.await.ok();
            }
            self.board.change(name, |part| part.state = State::Stopped);
        }
    }
}

async fn again_and_again(run: Run, work: impl Fn(Run) -> Work) {
    let mut pause = FIRST_PAUSE;
    loop {
        run.board.change(run.name, |part| {
            part.state = State::Starting(String::new());
            part.starts += 1;
        });
        let begin = Instant::now();
        // It ends with this one, and a panic is only its own.
        let mut alone = JoinSet::new();
        alone.spawn(work(run.clone()));
        let why = match alone.join_next().await {
            _ if run.stop.is_cancelled() => return,
            Some(Ok(Err(why))) => why,
            Some(Err(e)) => format!("it panicked: {e}"),
            Some(Ok(Ok(()))) | None => "it ended".to_string(),
        };
        if begin.elapsed() >= LONG {
            pause = FIRST_PAUSE;
        }
        tracing::error!(part = run.name, "starts again in {pause:?}: {why}");
        let failed = State::Failed(why);
        run.board.change(run.name, |part| part.state = failed);
        tokio::select! {
            () = tokio::time::sleep(pause) => {}
            () = run.stop.cancelled() => return,
        }
        pause = (pause * 2).min(LONGEST_PAUSE);
    }
}
