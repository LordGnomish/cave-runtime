// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! `Watch`.

use super::*;
use cave_etcd::pb::watch_create_request::FilterType;
use cave_etcd::pb::watch_request::RequestUnion;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::timeout;
use tokio_stream::wrappers::UnboundedReceiverStream;
use tonic::Streaming;

/// A stream of watches, as a client has it open.
pub struct Stream {
    requests: mpsc::UnboundedSender<pb::WatchRequest>,
    answers: Streaming<pb::WatchResponse>,
}

impl Stream {
    pub async fn open(server: &Server, token: &str) -> Self {
        let (requests, stream) = mpsc::unbounded_channel();
        let request = with(token, UnboundedReceiverStream::new(stream));
        let answers = ok(server.watch().watch(request).await);
        Self { requests, answers }
    }

    fn send(&self, request: RequestUnion) {
        let request = pb::WatchRequest {
            request_union: Some(request),
        };
        self.requests.send(request).unwrap();
    }

    pub async fn next(&mut self) -> pb::WatchResponse {
        let answer = timeout(Duration::from_secs(10), self.answers.message()).await;
        answer.expect("there is an answer").unwrap().unwrap()
    }

    /// Whether there is nothing more for the client now. What there was is sent
    /// before the answer to the request for the progress.
    async fn is_quiet(&mut self) -> bool {
        self.send(RequestUnion::ProgressRequest(Default::default()));
        let next = self.next().await;
        next.watch_id == -1 && next.events.is_empty()
    }

    /// The answer to the request for a watch.
    pub async fn create(&mut self, create: pb::WatchCreateRequest) -> pb::WatchResponse {
        self.send(RequestUnion::CreateRequest(create));
        let answer = self.next().await;
        assert!(answer.created);
        assert!(answer.events.is_empty());
        answer
    }

    /// The next events, and the revision they come with.
    async fn events(&mut self) -> (Vec<String>, i64) {
        let answer = self.next().await;
        assert!(!answer.canceled, "{}", answer.cancel_reason);
        (events(&answer), revision(&answer.header))
    }
}

fn events(answer: &pb::WatchResponse) -> Vec<String> {
    let event = |event: &pb::Event| {
        let what = texts(event.kv.as_slice()).concat();
        let before = texts(event.prev_kv.as_slice()).concat();
        format!("{} {what} {before}", event.r#type().as_str_name())
    };
    answer.events.iter().map(event).collect()
}

/// The keys that begin with `/`.
fn below() -> pb::WatchCreateRequest {
    pb::WatchCreateRequest {
        key: b"/".to_vec(),
        range_end: b"0".to_vec(),
        ..Default::default()
    }
}

#[tokio::test]
async fn a_watch_has_what_comes_after_it() {
    let server = Server::new();
    server.put("/a", "before").await;
    let mut stream = Stream::open(&server, "").await;
    let create = pb::WatchCreateRequest {
        prev_kv: true,
        ..below()
    };
    let created = stream.create(create).await;
    assert_eq!((created.watch_id, revision(&created.header)), (0, 2));
    assert!(!created.canceled);

    server.put("/b", "1").await;
    assert_eq!(stream.events().await, (vec!["PUT /b=1 ".into()], 3));
    server.put("/a", "after").await;
    assert_eq!(
        stream.events().await,
        (vec!["PUT /a=after /a=before".into()], 4)
    );
    server.put("elsewhere", "1").await;
    // What one request has done comes together.
    server.delete("/", "0").await;
    let answer = stream.next().await;
    assert_eq!(events(&answer), ["DELETE /a= /a=after", "DELETE /b= /b=1"]);
    assert_eq!(revision(&answer.header), 6);
    // A delete names the key and the revision, and nothing else.
    let expected = pb::KeyValue {
        key: b"/a".to_vec(),
        mod_revision: 6,
        ..Default::default()
    };
    assert_eq!(answer.events[0].kv, Some(expected));
}

#[tokio::test]
async fn a_watch_can_start_in_the_past_and_in_the_future() {
    let server = Server::new();
    for value in ["1", "2", "3"] {
        server.put("/a", value).await;
    }
    let mut stream = Stream::open(&server, "").await;
    let from = |start_revision| pb::WatchCreateRequest {
        start_revision,
        ..below()
    };
    stream.create(from(3)).await;
    let expected = vec!["PUT /a=2 ".to_string(), "PUT /a=3 ".to_string()];
    assert_eq!(stream.events().await, (expected, 4));

    let mut later = Stream::open(&server, "").await;
    later.create(from(6)).await;
    server.put("/a", "4").await;
    server.put("/a", "5").await;
    assert_eq!(later.events().await, (vec!["PUT /a=5 ".into()], 6));
}

#[tokio::test]
async fn a_watch_of_what_is_compacted_ends_and_says_so() {
    let server = Server::new();
    for value in ["1", "2", "3"] {
        server.put("/a", value).await;
    }
    ok(server.compact(4).await);
    let mut stream = Stream::open(&server, "").await;
    let from = |start_revision| pb::WatchCreateRequest {
        start_revision,
        ..below()
    };
    let created = stream.create(from(3)).await;
    assert!(!created.canceled);
    let ended = stream.next().await;
    assert_eq!((ended.watch_id, ended.canceled), (created.watch_id, true));
    assert_eq!((ended.compact_revision, ended.events.len()), (4, 0));
    // The end of such a watch names no revision (`syncWatchers`).
    assert_eq!(revision(&ended.header), 0);
    // The revision of the compaction itself is still there.
    let created = stream.create(from(4)).await;
    assert_eq!(created.watch_id, 1);
    assert_eq!(stream.events().await, (vec!["PUT /a=3 ".into()], 4));

    let refused = stream.create(from(-1)).await;
    let text = "etcdserver: mvcc: required revision has been compacted";
    assert_eq!((refused.watch_id, refused.canceled), (-1, true));
    assert_eq!(refused.cancel_reason, text);
}

#[tokio::test]
async fn the_watches_of_a_stream_have_numbers() {
    let server = Server::new();
    let mut stream = Stream::open(&server, "").await;
    let numbered = |watch_id| pb::WatchCreateRequest {
        watch_id,
        ..below()
    };
    assert_eq!(stream.create(numbered(1)).await.watch_id, 1);
    assert_eq!(stream.create(numbered(0)).await.watch_id, 0);
    assert_eq!(stream.create(numbered(0)).await.watch_id, 2);
    let taken = stream.create(numbered(2)).await;
    assert_eq!((taken.watch_id, taken.canceled), (-1, true));
    let text = "mvcc: duplicate watch ID provided on the WatchStream";
    assert_eq!(taken.cancel_reason, text);
    let empty = pb::WatchCreateRequest {
        range_end: b"/".to_vec(),
        ..below()
    };
    let empty = stream.create(empty).await;
    assert_eq!((empty.watch_id, empty.canceled), (-1, true));
    assert_eq!(empty.cancel_reason, "mvcc: watcher range is empty");

    for watch_id in [0, 2] {
        stream.send(RequestUnion::CancelRequest(pb::WatchCancelRequest {
            watch_id,
        }));
        let canceled = stream.next().await;
        assert_eq!((canceled.watch_id, canceled.canceled), (watch_id, true));
        assert_eq!(
            (canceled.created, canceled.cancel_reason.as_str()),
            (false, "")
        );
    }
    server.put("/a", "1").await;
    assert_eq!(stream.next().await.watch_id, 1);
    assert!(stream.is_quiet().await);
}

/// Kubernetes asks for it, to know that its cache is as new as the store.
#[tokio::test]
async fn the_progress_of_a_stream_is_behind_its_events() {
    let server = Server::new();
    let mut stream = Stream::open(&server, "").await;
    stream.create(below()).await;
    server.put("/a", "1").await;
    server.put("elsewhere", "1").await;
    stream.send(RequestUnion::ProgressRequest(Default::default()));
    assert_eq!(stream.events().await.0, ["PUT /a=1 "]);
    let progress = stream.next().await;
    assert_eq!((progress.watch_id, progress.events.len()), (-1, 0));
    assert_eq!(revision(&progress.header), 3);
}

/// One that wants it hears from time to time that nothing has happened.
#[tokio::test]
async fn a_quiet_watch_is_told_how_far_it_is() {
    let mut server = Server::new();
    let services = cave_etcd::grpc::Server::new(server.store.clone(), None);
    server.routes = services.progress_every(Duration::from_millis(50)).routes();
    let mut stream = Stream::open(&server, "").await;
    let watch = |progress_notify| pb::WatchCreateRequest {
        progress_notify,
        ..below()
    };
    stream.create(watch(false)).await;
    let id = stream.create(watch(true)).await.watch_id;
    server.put("elsewhere", "1").await;
    loop {
        let progress = stream.next().await;
        assert_eq!((progress.watch_id, progress.events.len()), (id, 0));
        if revision(&progress.header) == 2 {
            break;
        }
    }
}

#[tokio::test]
async fn an_answer_that_is_too_large_comes_in_parts() {
    let server = Server::new();
    let value = vec![b'x'; 900 * 1024];
    for key in ["/a", "/b", "/c", "/d", "/e"] {
        server.put(key, &value).await;
    }
    let mut stream = Stream::open(&server, "").await;
    for fragment in [true, false] {
        let watch = pb::WatchCreateRequest {
            fragment,
            prev_kv: true,
            ..below()
        };
        stream.create(watch).await;
    }
    server.delete("/", "0").await;
    let mut parts = Vec::new();
    let mut whole = Vec::new();
    while parts.last() != Some(&(1, false)) || whole.is_empty() {
        let answer = stream.next().await;
        assert_eq!(revision(&answer.header), 7);
        let part = (answer.events.len(), answer.fragment);
        match answer.watch_id {
            0 => parts.push(part),
            _ => whole.push(part),
        }
    }
    assert_eq!(parts, [(2, true), (2, true), (1, false)]);
    assert_eq!(whole, [(5, false)]);
}

#[tokio::test]
async fn a_watch_can_leave_out_puts_or_deletes() {
    let server = Server::new();
    let mut stream = Stream::open(&server, "").await;
    let without = |filter: FilterType| pb::WatchCreateRequest {
        filters: vec![filter.into()],
        ..below()
    };
    stream.create(without(FilterType::Noput)).await;
    stream.create(without(FilterType::Nodelete)).await;
    server.put("/a", "1").await;
    let answer = stream.next().await;
    assert_eq!(
        (answer.watch_id, events(&answer)),
        (1, vec!["PUT /a=1 ".into()])
    );
    server.delete("/a", "").await;
    let answer = stream.next().await;
    assert_eq!(
        (answer.watch_id, events(&answer)),
        (0, vec!["DELETE /a= ".into()])
    );
    assert!(stream.is_quiet().await);
}

/// Many changes, made while they are read: each comes once, in order.
#[tokio::test(flavor = "multi_thread")]
async fn no_change_is_missed_and_none_comes_twice() {
    let server = Server::new();
    let mut stream = Stream::open(&server, "").await;
    let store = server.store.clone();
    let writer = std::thread::spawn(move || {
        for n in 0..5000 {
            let _ = store
                .writer()
                .kv_put(&put(format!("/{}", n % 7), n.to_string()));
        }
    });
    let from_the_start = pb::WatchCreateRequest {
        start_revision: 1,
        ..below()
    };
    stream.create(from_the_start).await;
    let mut seen = Vec::new();
    while seen.len() < 5000 {
        let answer = stream.next().await;
        assert!(answer.events.len() <= 1000);
        let kvs = answer.events.iter().filter_map(|event| event.kv.as_ref());
        seen.extend(kvs.map(|kv| kv.mod_revision));
        assert!(seen.last() <= Some(&revision(&answer.header)));
    }
    writer.join().unwrap();
    assert!(seen.iter().copied().eq(2..5002));
}

/// The watches go on for a client that has said all it wants to say.
#[tokio::test]
async fn a_client_can_ask_once_and_listen() {
    let server = Server::new();
    let create = pb::WatchRequest {
        request_union: Some(RequestUnion::CreateRequest(below())),
    };
    let answers = server.watch().watch(tokio_stream::iter([create])).await;
    let mut answers = ok(answers);
    assert!(answers.message().await.unwrap().unwrap().created);
    server.put("/a", "1").await;
    let answer = answers.message().await.unwrap().unwrap();
    assert_eq!(events(&answer), ["PUT /a=1 "]);
}

/// What is not on the disk can become another change, if the power goes.
#[tokio::test]
async fn a_change_is_sent_when_it_is_kept() {
    let server = Server::new();
    server.store.has_a_log();
    let mut stream = Stream::open(&server, "").await;
    server.put("/a", "1").await;
    // Neither a watch that begins now nor one from the past has it.
    for start_revision in [0, 1] {
        let watch = pb::WatchCreateRequest {
            start_revision,
            ..below()
        };
        let created = stream.create(watch).await;
        assert_eq!(revision(&created.header), 1);
    }
    server.put("/a", "2").await;
    stream.send(RequestUnion::ProgressRequest(Default::default()));
    let progress = stream.next().await;
    assert_eq!((progress.watch_id, revision(&progress.header)), (-1, 1));

    server.store.is_kept_up_to(2);
    for _ in 0..2 {
        assert_eq!(stream.events().await, (vec!["PUT /a=1 ".into()], 2));
    }
    assert!(stream.is_quiet().await);
    server.store.is_kept_up_to(3);
    for _ in 0..2 {
        assert_eq!(stream.events().await, (vec!["PUT /a=2 ".into()], 3));
    }
}
