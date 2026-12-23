// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Pull an image, run a container of it to its end and show what it wrote.
//!
//! ```text
//! cargo build -p cave-cri --example run
//! sudo CAVE_ROOT_DIR=/var/tmp/cave-try target/debug/examples/run \
//!     docker.io/library/busybox:latest echo hello
//! ```
//!
//! It exits with the code of the container, like `docker run --rm`.

use cave_cri::log_v2::{stitch_partials, LogOptions, Stream};
use cave_cri::models::{ContainerSpec, NetworkMode, RestartPolicy};
use cave_cri::registry::RegistryClient;
use cave_cri::runtime::{ContainerEngine, EngineOptions};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // First of all: this program is also the monitor of its containers.
    cave_cri::monitor::run_if_requested();

    let mut args = std::env::args().skip(1);
    let image = args.next().ok_or("usage: run <image> [argument]...")?;
    let options = EngineOptions::from_env();
    let registry = RegistryClient::new(options.root.join("images"));
    let engine = ContainerEngine::new(options);
    engine.check().await?;

    let image = registry.pull_image(&image).await?;
    eprintln!("{} has {} layers", image.digest, image.layers.len());
    let spec = ContainerSpec {
        name: "run".into(),
        image: image.reference.clone(),
        command: vec![],
        args: args.collect(),
        env: Default::default(),
        mounts: vec![],
        resources: Default::default(),
        labels: Default::default(),
        working_dir: None,
        user: None,
        hostname: None,
        network_mode: NetworkMode::Bridge,
        restart_policy: RestartPolicy::Never,
    };
    let id = engine.create(spec.into(), &image).await?.id;
    let ended = async {
        engine.start(id).await?;
        engine.wait(id).await
    };
    let ended = ended.await;
    let entries = engine.logs(id, &LogOptions::default()).await;
    engine.remove(id, true).await?;

    // Lines of both outputs in the order in which they were written.
    for line in stitch_partials(entries?) {
        match line.stream {
            Stream::Stdout => println!("{}", line.message),
            Stream::Stderr => eprintln!("{}", line.message),
        }
    }
    let ended = ended?;
    if let Some(message) = &ended.message {
        eprintln!("{message}");
    }
    std::process::exit(ended.exit_code.unwrap_or(255));
}
