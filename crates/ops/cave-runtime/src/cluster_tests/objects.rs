// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What port 6443 has answered is on the disk. Every run here ends right after
//! the last answer, like after `kill -9`.

use super::*;
use cave_apiserver::resources::Resource;
use serde_json::json;
use tokio::runtime::Runtime;

fn config_map(name: &str) -> Value {
    json!({
        "apiVersion": "v1",
        "kind": "ConfigMap",
        "metadata": {"name": name, "namespace": "default"},
        "data": {"k": "v"},
    })
}

const CONFIG_MAPS: &str = "/api/v1/namespaces/default/configmaps";

/// One run of the cluster in `folder`. When `work` is done nothing else is: all
/// its tasks are gone.
fn run<T>(folder: TempDir, work: impl AsyncFnOnce(&Running, &Client) -> T) -> (TempDir, T) {
    let runtime = Runtime::new().unwrap();
    let done = runtime.block_on(async {
        let running = Running::on(folder).await;
        let client = running.administrator();
        let result = work(&running, &client).await;
        (running.folder, result)
    });
    drop(runtime);
    done
}

fn a_cluster() -> TempDir {
    let folder = TempDir::new().unwrap();
    new_cluster(folder.path());
    folder
}

async fn names(running: &Running, client: &Client) -> Vec<String> {
    let (code, list) = get(client, &running.api(CONFIG_MAPS)).await.unwrap();
    assert_eq!(code, 200, "{list}");
    let items = list["items"].as_array().unwrap().iter();
    let names = items.map(|item| item["metadata"]["name"].as_str().unwrap().to_owned());
    names.filter(|name| name.starts_with("of-a-test")).collect()
}

/// It is in the file when the answer comes, whatever happens then.
#[test]
fn a_change_is_in_the_log_when_it_is_answered() {
    run(a_cluster(), async |running, client| {
        let log = running.folder.path().join("apiserver/wal.log");
        let is_in_the_log = |text: &str| {
            let log = fs::read(&log).unwrap();
            log.windows(text.len()).any(|at| at == text.as_bytes())
        };
        for n in 0..50 {
            let name = format!("of-a-test-{n:02}");
            let url = running.api(CONFIG_MAPS);
            let made = send(client, Method::POST, &url, &config_map(&name)).await;
            assert!(is_in_the_log(&name), "{name}");
            assert_eq!(code(made), 201);
        }
    });
}

/// More objects go in one request than the store remembers changes.
#[test]
fn many_objects_that_go_at_once_do_not_come_back() {
    let (folder, ()) = run(a_cluster(), async |running, client| {
        for n in 0..6000 {
            let object = config_map(&format!("of-a-test-{n:04}"));
            let object: Resource = serde_json::from_value(object).unwrap();
            running.runtime.apiserver_store.create(object).unwrap();
        }
        running.runtime.shutdown_persist().await.unwrap();
        let all = client.delete(running.api(CONFIG_MAPS));
        assert_eq!(code(answer(all).await), 200);
        assert_eq!(names(running, client).await, [""; 0]);
    });
    run(folder, async |running, client| {
        assert_eq!(names(running, client).await.len(), 0);
    });
}
