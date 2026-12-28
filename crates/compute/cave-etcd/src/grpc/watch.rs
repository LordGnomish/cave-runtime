// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! `Watch`: `server/etcdserver/api/v3rpc/watch.go` and
//! `server/storage/mvcc/watcher.go`.
//!
//! Every watch of a stream has the revision it has come to and reads on from
//! there in the history of the keys. A client that reads slowly holds up
//! nothing but its own stream, and misses nothing: if what it has not read yet
//! is compacted, its watch ends with that.

use super::{caller, Answer, Server, LARGEST_MESSAGE};
use crate::auth::{end_of, Caller, Reader};
use crate::error::EtcdError;
use crate::kv;
use crate::metrics::Stream;
use crate::models::EventType;
use crate::mvcc::Keys;
use crate::pb::watch_create_request::FilterType;
use crate::pb::{self, watch_request::RequestUnion, watch_server::Watch};
use prost::Message;
use std::collections::BTreeMap;
use std::sync::PoisonError;
use tokio::sync::mpsc;
use tokio::time::{interval_at, Instant};
use tokio_stream::wrappers::ReceiverStream;
use tokio_stream::StreamExt;
use tonic::{Request, Response, Status, Streaming};

/// The watch that an answer is about where it is about none (`InvalidWatchID`).
const NO_WATCH: i64 = -1;

/// After so many events an answer is sent, and the next ones are in another.
const EVENTS_AT_ONCE: usize = 1000;

/// So many answers wait for the client (`ctrlStreamBufLen`).
const ANSWERS_THAT_WAIT: usize = 16;

/// The client has gone.
struct Gone;

type Sent = Result<(), Gone>;

#[tonic::async_trait]
impl Watch for Server {
    type WatchStream = ReceiverStream<Result<pb::WatchResponse, Status>>;

    async fn watch(&self, req: Request<Streaming<pb::WatchRequest>>) -> Answer<Self::WatchStream> {
        let (answers, stream) = mpsc::channel(ANSWERS_THAT_WAIT);
        let watches = Watches {
            server: self.clone(),
            caller: caller(req.metadata()),
            answers,
            watches: BTreeMap::new(),
            next_id: 0,
            numbers: self.store.numbers().stream(),
        };
        tokio::spawn(watches.run(req.into_inner()));
        Ok(Response::new(ReceiverStream::new(stream)))
    }
}

struct Watched {
    key: Vec<u8>,
    end: Vec<u8>,
    /// The first revision that has not been read yet.
    next: u64,
    reader: Reader,
    prev_kv: bool,
    fragment: bool,
    no_put: bool,
    no_delete: bool,
    /// Whether the client wants to hear when there is nothing new.
    progress: bool,
    /// Whether it has heard something since the last time that was looked at.
    has_heard: bool,
}

impl Watched {
    fn wants(&self, event: &EventType) -> bool {
        match event {
            EventType::Put => !self.no_put,
            EventType::Delete => !self.no_delete,
        }
    }
}

/// The watches of one stream.
struct Watches {
    server: Server,
    caller: Caller,
    answers: mpsc::Sender<Result<pb::WatchResponse, Status>>,
    watches: BTreeMap<i64, Watched>,
    next_id: i64,
    numbers: Stream,
}

impl Watches {
    async fn run(mut self, mut requests: Streaming<pb::WatchRequest>) {
        let mut revisions = self.server.store.kept_revisions();
        let mut permissions = self.server.store.auth_changes();
        let period = self.server.progress_interval;
        let mut progress = interval_at(Instant::now() + period, period);
        let answers = self.answers.clone();
        // A client that has nothing more to ask still wants the answers.
        let mut has_all = false;
        loop {
            let sent = tokio::select! {
                () = answers.closed() => return,
                request = requests.next(), if !has_all => match request {
                    Some(Ok(request)) => self.answer(request).await,
                    Some(Err(_)) => return,
                    None => {
                        has_all = true;
                        Ok(())
                    }
                },
                Ok(()) = permissions.changed() => self.ask_again().await,
                Ok(()) = revisions.changed() => {
                    self.read_on().await
                }
                _ = progress.tick() => self.report().await,
            };
            if sent.is_err() {
                return;
            }
            self.numbers.has(self.watches.len());
            self.numbers.has_sent();
        }
    }

    async fn send(&self, answer: pb::WatchResponse) -> Sent {
        self.answers.send(Ok(answer)).await.map_err(|_| Gone)
    }

    fn about(&self, watch_id: i64, revision: u64) -> pb::WatchResponse {
        let header = pb::ResponseHeader {
            revision: revision as i64,
            ..Default::default()
        };
        pb::WatchResponse {
            header: self.server.header(Some(header)),
            watch_id,
            ..Default::default()
        }
    }

    async fn answer(&mut self, request: pb::WatchRequest) -> Sent {
        match request.request_union {
            Some(RequestUnion::CreateRequest(create)) => self.create(create).await,
            Some(RequestUnion::CancelRequest(cancel)) => self.cancel(cancel.watch_id).await,
            Some(RequestUnion::ProgressRequest(_)) => self.progress().await,
            None => Ok(()),
        }
    }

    async fn create(&mut self, req: pb::WatchCreateRequest) -> Sent {
        let store = self.server.store.clone();
        let refused = |reason: String| pb::WatchResponse {
            created: true,
            canceled: true,
            cancel_reason: reason,
            ..self.about(NO_WATCH, store.kept_revision())
        };
        let Ok(start) = u64::try_from(req.start_revision) else {
            let error = EtcdError::RevisionCompacted {
                requested: 0,
                compacted: 0,
            };
            return self.send(refused(text_of(&error))).await;
        };
        // "\x00 is the smallest key" (watch.go).
        let key = Some(req.key).filter(|key| !key.is_empty());
        let key = key.unwrap_or_else(|| vec![0]);
        let end = req.range_end;
        // Nothing is written meanwhile: the watch has what comes after the
        // revision in the answer.
        let watch = store.watch_as(&self.caller, &key, end_of(&end), |writer| {
            writer.store().kept_revision()
        });
        let (now, reader) = match watch {
            Ok(watch) => watch,
            Err(e) => return self.send(refused(reason(&e))).await,
        };
        let is_empty = !end.is_empty() && end != b"\0" && end <= key;
        if is_empty {
            return self
                .send(refused("mvcc: watcher range is empty".into()))
                .await;
        }
        let id = match req.watch_id {
            0 => {
                while self.watches.contains_key(&self.next_id) {
                    self.next_id += 1;
                }
                self.next_id += 1;
                self.next_id - 1
            }
            id if self.watches.contains_key(&id) => {
                let error = "mvcc: duplicate watch ID provided on the WatchStream";
                return self.send(refused(error.into())).await;
            }
            id => id,
        };
        let filters = |filter: FilterType| req.filters.contains(&(filter as i32));
        let watched = Watched {
            key,
            end,
            next: if start == 0 { now + 1 } else { start },
            reader,
            prev_kv: req.prev_kv,
            fragment: req.fragment,
            no_put: filters(FilterType::Noput),
            no_delete: filters(FilterType::Nodelete),
            progress: req.progress_notify,
            has_heard: false,
        };
        self.watches.insert(id, watched);
        self.send(pb::WatchResponse {
            created: true,
            ..self.about(id, now)
        })
        .await?;
        self.read(id).await.map(|_| ())
    }

    async fn cancel(&mut self, id: i64) -> Sent {
        if self.watches.remove(&id).is_none() {
            return Ok(());
        }
        let revision = self.server.store.kept_revision();
        self.send(pb::WatchResponse {
            canceled: true,
            ..self.about(id, revision)
        })
        .await
    }

    /// Sends the events that a watch has not had yet, and returns the revision
    /// it has come to.
    async fn read(&mut self, id: i64) -> Result<u64, Gone> {
        let mut come_to = 0;
        loop {
            let Some(watched) = self.watches.get_mut(&id) else {
                return Ok(come_to);
            };
            let first = watched.next;
            let (events, revision, compacted) = {
                let keys = self.server.store.keys.read();
                let keys = keys.unwrap_or_else(PoisonError::into_inner);
                // What is not on the disk yet can still become another change.
                let kept = self.server.store.kept_revision().min(keys.revision);
                if watched.next > kept {
                    return Ok(kept);
                }
                if watched.next < keys.compacted {
                    (Vec::new(), kept, keys.compacted)
                } else {
                    let range = Keys::new(&watched.key, &watched.end);
                    let (from, prev_kv) = (watched.next, watched.prev_kv);
                    let (events, next) =
                        kv::events(&keys, range, from, kept, prev_kv, EVENTS_AT_ONCE);
                    watched.next = next;
                    (events, kept, 0)
                }
            };
            come_to = revision;
            if compacted != 0 {
                self.watches.remove(&id);
                let mut answer = pb::WatchResponse {
                    canceled: true,
                    compact_revision: compacted as i64,
                    ..self.about(id, revision)
                };
                // `syncWatchers` names no revision here.
                if let Some(header) = &mut answer.header {
                    header.revision = 0;
                }
                self.send(answer).await?;
                return Ok(come_to);
            }
            let wanted = events.iter().filter(|e| watched.wants(&e.event_type));
            let events: Vec<pb::Event> = wanted.map(event).collect();
            if events.is_empty() {
                continue;
            }
            // Asked now, and not before: what was written after a permission
            // had ended is not sent.
            if let Err(e) = watched.reader.may_go_on(&self.server.store) {
                self.watches.remove(&id);
                self.refuse(id, reason(&e)).await?;
                return Ok(come_to);
            }
            watched.has_heard = true;
            let fragment = watched.fragment;
            // `Revision` of a batch: up to there, the client has everything.
            let until = self.watches.get(&id).map_or(revision, |w| w.next - 1);
            let answer = pb::WatchResponse {
                events,
                ..self.about(id, until.min(revision))
            };
            self.numbers.sends(first, answer.events.len());
            for answer in fragments(answer, fragment) {
                self.send(answer).await?;
            }
        }
    }

    async fn read_on(&mut self) -> Sent {
        let ids: Vec<i64> = self.watches.keys().copied().collect();
        for id in ids {
            self.read(id).await?;
        }
        Ok(())
    }

    /// `RequestProgressAll`: every watch of the stream has had everything up to
    /// this revision.
    async fn progress(&mut self) -> Sent {
        let ids: Vec<i64> = self.watches.keys().copied().collect();
        let mut come_to = None;
        for id in ids {
            let revision = self.read(id).await?;
            come_to = Some(come_to.map_or(revision, |least: u64| least.min(revision)));
        }
        match come_to {
            Some(revision) if !self.watches.is_empty() => {
                self.send(self.about(NO_WATCH, revision)).await
            }
            _ => Ok(()),
        }
    }

    /// Tells the watches that want it and have heard nothing for a while how far
    /// they have come.
    async fn report(&mut self) -> Sent {
        self.read_on().await?;
        let ids: Vec<i64> = self.watches.keys().copied().collect();
        for id in ids {
            let Some(watched) = self.watches.get_mut(&id).filter(|w| w.progress) else {
                continue;
            };
            if std::mem::take(&mut watched.has_heard) {
                continue;
            }
            let revision = self.read(id).await?;
            self.send(self.about(id, revision)).await?;
        }
        Ok(())
    }

    /// Users or roles have changed: a watch that may not go on ends.
    async fn ask_again(&mut self) -> Sent {
        let store = self.server.store.clone();
        let decide = |(id, watched): (&i64, &Watched)| {
            let refusal = watched.reader.decide(&store).err()?;
            Some((*id, reason(&refusal)))
        };
        let refused: Vec<(i64, String)> = self.watches.iter().filter_map(decide).collect();
        for (id, cancel_reason) in refused {
            self.watches.remove(&id);
            self.refuse(id, cancel_reason).await?;
        }
        Ok(())
    }

    /// Tells the client why a watch has ended.
    async fn refuse(&self, id: i64, cancel_reason: String) -> Sent {
        self.send(pb::WatchResponse {
            canceled: true,
            cancel_reason,
            ..self.about(id, self.server.store.kept_revision())
        })
        .await
    }
}

fn text_of(error: &EtcdError) -> String {
    let grpc = error.grpc().map(|(_, text)| text.to_string());
    grpc.unwrap_or_else(|| error.to_string())
}

/// `rpctypes.ErrGRPCPermissionDenied.Error()` and its like.
fn reason(error: &EtcdError) -> String {
    match error.grpc() {
        Some((code, text)) => format!("rpc error: code = {} desc = {text}", code.name()),
        None => error.to_string(),
    }
}

/// An event as etcd sends it: a delete names the key and the revision.
fn event(event: &crate::models::WatchEvent) -> pb::Event {
    let kv = kv::key_value(&event.kv);
    let (kind, kv) = match event.event_type {
        EventType::Put => (pb::event::EventType::Put, kv),
        EventType::Delete => {
            let (key, mod_revision) = (kv.key, kv.mod_revision);
            let kv = pb::KeyValue {
                key,
                mod_revision,
                ..Default::default()
            };
            (pb::event::EventType::Delete, kv)
        }
    };
    pb::Event {
        r#type: kind.into(),
        kv: Some(kv),
        prev_kv: event.prev_kv.as_ref().map(kv::key_value),
    }
}

/// `sendFragments`: an answer that is too large for the client, in parts of
/// which all but the last say that there is more.
fn fragments(answer: pb::WatchResponse, wanted: bool) -> Vec<pb::WatchResponse> {
    if !wanted || answer.encoded_len() < LARGEST_MESSAGE {
        return vec![answer];
    }
    let mut parts: Vec<pb::WatchResponse> = Vec::new();
    let empty = pb::WatchResponse {
        events: Vec::new(),
        ..answer.clone()
    };
    let mut size = usize::MAX;
    for event in answer.events {
        // The field and its length take up to six bytes.
        let more = event.encoded_len() + 6;
        size = size.saturating_add(more);
        if size >= LARGEST_MESSAGE {
            if let Some(last) = parts.last_mut() {
                last.fragment = true;
            }
            parts.push(empty.clone());
            size = empty.encoded_len() + 2 + more;
        }
        if let Some(part) = parts.last_mut() {
            part.events.push(event);
        }
    }
    parts
}
