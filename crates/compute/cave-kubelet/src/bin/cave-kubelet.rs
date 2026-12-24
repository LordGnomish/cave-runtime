// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The kubelet as a program of its own, to try it out and for the tests.
//! `cave-runtime --run-pods` has it in it.

#[cfg(target_os = "linux")]
fn main() {
    // This program is also the monitor of the containers.
    cave_cri::monitor::run_if_requested();
    if let Err(why) = on_linux::main() {
        eprintln!("cave-kubelet: {why}");
        std::process::exit(1);
    }
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("cave-kubelet: pods need Linux");
    std::process::exit(1);
}

#[cfg(target_os = "linux")]
mod on_linux {
    use cave_kubelet::node::config::NodeConfig;
    use cave_kubelet::node::run::run;
    use cave_kubelet::node::server::{Listen, ServerConfig};
    use kube::config::{KubeConfigOptions, Kubeconfig};
    use kube::{Client, Config};
    use std::path::Path;
    use std::time::Duration;
    use tokio_util::sync::CancellationToken;

    const USAGE: &str = "usage: cave-kubelet --kubeconfig <file> --name <node> --root <folder>
    [--cgroup-root <path>] [--listen <address:port>] [--client-ca <file>]
    [--node-ip <address>] [--cluster-dns <address>] [--sync-seconds <n>]";

    #[tokio::main]
    pub async fn main() -> Result<(), String> {
        let mut args = std::env::args().skip(1);
        let mut kubeconfig = None;
        let mut config = NodeConfig::new("", Path::new(""));
        let (mut listen, mut client_ca) = (None, None);
        while let Some(name) = args.next() {
            let value = args.next().ok_or(USAGE)?;
            let wrong = |e: &dyn std::fmt::Display| format!("{name} {value}: {e}");
            match name.as_str() {
                "--kubeconfig" => kubeconfig = Some(value),
                "--name" => config.node_name = value,
                "--root" => {
                    let of_root = NodeConfig::new(&config.node_name, Path::new(&value));
                    config.root = of_root.root;
                    config.log_root = of_root.log_root;
                    config.engine = of_root.engine;
                }
                "--cgroup-root" => config.cgroup_root = value,
                "--listen" => listen = Some(value.parse().map_err(|e| wrong(&e))?),
                "--client-ca" => {
                    client_ca = Some(std::fs::read(&value).map_err(|e| wrong(&e))?);
                }
                "--node-ip" => config.host_ips.push(value.parse().map_err(|e| wrong(&e))?),
                "--cluster-dns" => config.cluster_dns.push(value),
                "--sync-seconds" => {
                    let seconds = value.parse().map_err(|e| wrong(&e))?;
                    config.sync_period = Duration::from_secs(seconds);
                }
                _ => return Err(USAGE.into()),
            }
        }
        let kubeconfig = kubeconfig.ok_or(USAGE)?;
        if config.node_name.is_empty() || !config.root.is_absolute() {
            return Err(USAGE.into());
        }
        config.server = listen.map(|address| ServerConfig {
            listen: Listen::At(address),
            certificate: None,
            client_ca,
        });
        let filter = tracing_subscriber::EnvFilter::try_from_default_env();
        tracing_subscriber::fmt()
            .with_env_filter(filter.unwrap_or_else(|_| "info".into()))
            .with_writer(std::io::stderr)
            .init();
        rustls::crypto::aws_lc_rs::default_provider()
            .install_default()
            .ok();
        let file = Kubeconfig::read_from(&kubeconfig).map_err(|e| e.to_string())?;
        let made = Config::from_custom_kubeconfig(file, &KubeConfigOptions::default()).await;
        let mut api = made.map_err(|e| e.to_string())?;
        // A proxy in the environment is for images. The apiserver is near.
        api.proxy_url = None;
        let client = Client::try_from(api).map_err(|e| e.to_string())?;

        let stop = CancellationToken::new();
        let ends = stop.clone();
        tokio::spawn(async move {
            use tokio::signal::unix::{signal, SignalKind};
            let ask = signal(SignalKind::terminate());
            if let Ok(mut ask) = ask {
                tokio::select! {
                    _ = ask.recv() => {}
                    _ = tokio::signal::ctrl_c() => {}
                }
                ends.cancel();
            }
        });
        run(client, config, stop).await
    }
}
