// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::models::{
        ImageConfig, MountPropagation, MountType, ResourceLimits, RestartPolicy, SeccompProfile,
    };
    use std::collections::HashMap;

    fn spec() -> ContainerSpec {
        ContainerSpec {
            name: "web".into(),
            image: "example.org/web:v1".into(),
            command: vec![],
            args: vec![],
            env: HashMap::new(),
            mounts: vec![],
            resources: ResourceLimits::default(),
            labels: HashMap::new(),
            working_dir: None,
            user: None,
            hostname: Some("web-0".into()),
            network_mode: NetworkMode::Bridge,
            restart_policy: RestartPolicy::Never,
        }
    }

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|v| v.to_string()).collect()
    }

    fn image(entrypoint: &[&str], cmd: &[&str]) -> OciImage {
        OciImage {
            reference: "example.org/web:v1".into(),
            digest: "sha256:x".into(),
            manifest_digest: None,
            layers: vec![],
            config: ImageConfig {
                entrypoint: strings(entrypoint),
                cmd: strings(cmd),
                ..Default::default()
            },
            size_bytes: 0,
            pulled_at: chrono::Utc::now(),
        }
    }

    /// A container's folder with an empty root file system.
    struct Scene(tempfile::TempDir);

    impl Scene {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            std::fs::create_dir(dir.path().join("merged")).unwrap();
            Self(dir)
        }

        fn prepare(&self, request: &ContainerRequest, image: &OciImage) -> CriResult<OciSpec> {
            prepare(
                request,
                image,
                &Place {
                    id: "0f0e0d0c-0000-4000-8000-000000000001",
                    dir: self.0.path(),
                    rootfs: &self.0.path().join("merged"),
                    cgroups_path: "/cave/default/x".into(),
                },
            )
        }

        fn file(&self, name: &str) -> String {
            std::fs::read_to_string(self.0.path().join("etc").join(name)).unwrap()
        }
    }

    fn prepared(request: impl Into<ContainerRequest>) -> OciSpec {
        Scene::new()
            .prepare(&request.into(), &image(&["/bin/web"], &[]))
            .unwrap()
    }

    fn refused(request: impl Into<ContainerRequest>) -> String {
        Scene::new()
            .prepare(&request.into(), &image(&["/bin/web"], &[]))
            .expect_err("has to be refused")
            .to_string()
    }

    /// The table of the Kubernetes documentation, "Define a Command and
    /// Arguments for a Container".
    #[test]
    fn command_and_args_go_with_entrypoint_and_cmd() {
        let from_image = image(&["/ep-1"], &["foo", "bar"]);
        for (command, args, expected) in [
            (&[][..], &[][..], &["/ep-1", "foo", "bar"][..]),
            (&["/ep-2"], &[], &["/ep-2"]),
            (&[], &["zoo", "boo"], &["/ep-1", "zoo", "boo"]),
            (&["/ep-2"], &["zoo", "boo"], &["/ep-2", "zoo", "boo"]),
        ] {
            let mut spec = spec();
            spec.command = strings(command);
            spec.args = strings(args);
            let made = Scene::new().prepare(&spec.into(), &from_image).unwrap();
            assert_eq!(made.process.args, expected);
        }
    }

    #[test]
    fn an_image_without_a_command_needs_one_from_the_pod() {
        let why = Scene::new()
            .prepare(&spec().into(), &image(&[], &[]))
            .unwrap_err()
            .to_string();
        assert!(why.contains("no command"), "{why}");
        let made = Scene::new()
            .prepare(&spec().into(), &image(&[], &["sh"]))
            .unwrap();
        assert_eq!(made.process.args, ["sh"]);
    }

    #[test]
    fn the_environment_of_the_pod_overrides_that_of_the_image() {
        let mut from_image = image(&["/bin/web"], &[]);
        from_image.config.env = [("PATH", "/opt/bin"), ("LANG", "C"), ("MODE", "image")]
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .into();
        let mut spec = spec();
        spec.env = [("MODE", "pod"), ("EMPTY", ""), ("LIST", "a=b=c")]
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .into();
        let made = Scene::new().prepare(&spec.into(), &from_image).unwrap();
        assert_eq!(
            made.process.env,
            [
                "EMPTY=",
                "HOSTNAME=web-0",
                "LANG=C",
                "LIST=a=b=c",
                "MODE=pod",
                "PATH=/opt/bin"
            ]
        );
        assert!(prepared(super::tests::spec())
            .process
            .env
            .iter()
            .any(|e| e.starts_with("PATH=/usr/local/sbin:")));
    }

    #[test]
    fn what_cannot_be_an_environment_variable_or_argument_is_refused() {
        for name in ["", "A=B", "A\0B"] {
            let mut spec = spec();
            spec.env.insert(name.into(), "x".into());
            let why = refused(spec);
            assert!(why.contains("environment"), "{name:?}: {why}");
        }
        let mut with_nul = spec();
        with_nul.env.insert("A".into(), "x\0y".into());
        assert!(refused(with_nul).contains("environment"));
        let mut with_nul = spec();
        with_nul.args = strings(&["a\0b"]);
        assert!(refused(with_nul).contains("argument"));
    }

    #[test]
    fn the_working_directory_comes_from_the_pod_or_the_image() {
        let mut from_image = image(&["/bin/web"], &[]);
        let cwd = |spec: ContainerSpec, image: &OciImage| {
            Scene::new()
                .prepare(&spec.into(), image)
                .unwrap()
                .process
                .cwd
        };
        assert_eq!(cwd(spec(), &from_image), "/");
        from_image.config.working_dir = Some("srv".into());
        assert_eq!(cwd(spec(), &from_image), "/srv", "relative to the top");
        let mut own = spec();
        own.working_dir = Some("/data".into());
        assert_eq!(cwd(own, &from_image), "/data");
    }

    /// Nothing but the own network of the container, which has a loopback
    /// interface, or that of the computer.
    #[test]
    fn the_network_is_its_own_or_that_of_the_computer() {
        let kinds = |spec: ContainerSpec| -> Vec<String> {
            let made = prepared(spec);
            made.linux.namespaces.into_iter().map(|n| n.kind).collect()
        };
        assert!(kinds(spec()).contains(&"network".to_string()));
        let mut host = spec();
        host.network_mode = NetworkMode::Host;
        let host = kinds(host);
        assert!(!host.contains(&"network".to_string()));
        for kind in ["pid", "ipc", "uts", "mount"] {
            assert!(host.contains(&kind.to_string()), "{kind}");
        }
    }

    #[test]
    fn a_container_gets_its_own_hosts_hostname_and_resolv_conf() {
        let scene = Scene::new();
        let mut request = ContainerRequest::from(spec());
        request.dns = Some(DnsConfig {
            servers: strings(&["192.0.2.53", "2001:db8::53"]),
            searches: strings(&["ns.svc.cluster.local", "example.org"]),
            options: strings(&["ndots:5", "edns0"]),
        });
        let made = scene.prepare(&request, &image(&["/bin/web"], &[])).unwrap();

        assert_eq!(made.hostname, "web-0");
        assert_eq!(scene.file("hostname"), "web-0\n");
        assert_eq!(
            scene.file("resolv.conf"),
            "search ns.svc.cluster.local example.org\n\
             nameserver 192.0.2.53\nnameserver 2001:db8::53\n\
             options ndots:5 edns0\n"
        );
        let hosts = scene.file("hosts");
        assert!(hosts.contains("127.0.0.1\tlocalhost\n"), "{hosts}");
        assert!(hosts.contains("\tweb-0\n"), "{hosts}");
        for name in ["hosts", "hostname", "resolv.conf"] {
            let mount = made
                .mounts
                .iter()
                .find(|m| m.destination == format!("/etc/{name}"))
                .unwrap();
            assert_eq!(mount.mount_type, "bind");
            assert_eq!(
                Path::new(&mount.source),
                scene.0.path().join("etc").join(name)
            );
            assert!(!mount.options.contains(&"ro".to_string()));
        }
    }

    /// With the network of the computer its files are the right ones.
    #[test]
    fn with_the_network_of_the_computer_come_its_names() {
        let scene = Scene::new();
        let mut spec = spec();
        spec.hostname = None;
        spec.network_mode = NetworkMode::Host;
        let made = scene
            .prepare(&spec.into(), &image(&["/bin/web"], &[]))
            .unwrap();
        let here = nix::unistd::gethostname().unwrap().into_string().unwrap();
        assert_eq!(made.hostname, here);
        let own = std::fs::read_to_string("/etc/hosts").unwrap_or_default();
        assert_eq!(scene.file("hosts"), own);
    }

    #[test]
    fn a_mount_of_the_pod_replaces_a_file_of_the_container() {
        let dir = tempfile::tempdir().unwrap();
        let hosts = dir.path().join("hosts");
        std::fs::write(&hosts, "").unwrap();
        let mut spec = spec();
        spec.mounts = vec![bind(&hosts, "/etc/hosts")];
        let made = prepared(spec);
        let sources: Vec<&str> = made
            .mounts
            .iter()
            .filter(|m| m.destination == "/etc/hosts")
            .map(|m| m.source.as_str())
            .collect();
        assert_eq!(sources, [hosts.to_str().unwrap()]);
    }

    #[test]
    fn names_and_servers_that_are_none_are_refused() {
        let long = "x".repeat(65);
        for hostname in ["", "a b", "a\nb", "-a", "a..b", long.as_str()] {
            let mut spec = spec();
            spec.hostname = Some(hostname.into());
            let why = refused(spec);
            assert!(why.contains("host name"), "{hostname:?}: {why}");
        }
        let dns = |servers: &[&str], searches: &[&str], options: &[&str]| {
            let mut request = ContainerRequest::from(spec());
            request.dns = Some(DnsConfig {
                servers: strings(servers),
                searches: strings(searches),
                options: strings(options),
            });
            refused(request)
        };
        assert!(dns(&["192.0.2.1\nnameserver 192.0.2.2"], &[], &[]).contains("name server"));
        assert!(dns(&["ns.example.org"], &[], &[]).contains("name server"));
        assert!(dns(&[], &["a b"], &[]).contains("search domain"));
        assert!(dns(&[], &[], &["ndots:5\nnameserver"]).contains("option"));
    }

    fn bind(source: &Path, destination: &str) -> Mount {
        Mount {
            source: source.into(),
            destination: destination.into(),
            read_only: false,
            mount_type: MountType::Bind,
            propagation: MountPropagation::Private,
        }
    }

    #[test]
    fn mounts_are_checked() {
        let dir = tempfile::tempdir().unwrap();
        let there = dir.path();
        let refused_mount = |mount: Mount| {
            let mut spec = spec();
            spec.mounts = vec![mount];
            refused(spec)
        };
        for destination in ["", "/", "data/../..", "/a/../b", "/./", "/a\0b", "."] {
            let why = refused_mount(bind(there, destination));
            assert!(why.contains("mount"), "{destination:?}: {why}");
        }
        for source in [
            PathBuf::from("relative"),
            PathBuf::from(""),
            there.join("../x"),
            there.join("missing"),
        ] {
            let why = refused_mount(bind(&source, "/data"));
            assert!(why.contains("mount"), "{source:?}: {why}");
        }
        // Everything of the computer that is under /proc changes when it is
        // mounted over; the runtime allows it for a few files only.
        assert!(refused_mount(bind(there, "/proc/sys")).contains("/proc"));

        let mut spec = spec();
        spec.mounts = vec![bind(there, "data//x/"), bind(there, "/srv")];
        let made = prepared(spec);
        let own: Vec<&str> = made
            .mounts
            .iter()
            .filter(|m| Path::new(&m.source) == there)
            .map(|m| m.destination.as_str())
            .collect();
        assert_eq!(own, ["/data/x", "/srv"]);
    }

    /// A mount into another one has to come after it.
    #[test]
    fn mounts_are_in_the_order_of_their_depth() {
        let dir = tempfile::tempdir().unwrap();
        let mut spec = spec();
        spec.mounts = vec![
            bind(dir.path(), "/data/inner/deep"),
            bind(dir.path(), "/data"),
            bind(dir.path(), "/data/inner"),
        ];
        let made = prepared(spec);
        let own: Vec<&str> = made
            .mounts
            .iter()
            .map(|m| m.destination.as_str())
            .filter(|d| d.starts_with("/data"))
            .collect();
        assert_eq!(own, ["/data", "/data/inner", "/data/inner/deep"]);
        assert_eq!(made.mounts[0].destination, "/proc");
    }

    /// Mounts that the container makes and the computer should see need a
    /// root file system that passes them on.
    #[test]
    fn a_mount_that_goes_both_ways_is_passed_on() {
        let dir = tempfile::tempdir().unwrap();
        let mut spec = spec();
        spec.mounts = vec![bind(dir.path(), "/data")];
        assert_eq!(prepared(spec.clone()).linux.rootfs_propagation, None);
        spec.mounts[0].propagation = MountPropagation::Bidirectional;
        assert_eq!(
            prepared(spec).linux.rootfs_propagation.as_deref(),
            Some("rshared")
        );
    }

    #[test]
    fn limits_of_zero_are_none() {
        let mut spec = spec();
        spec.resources = ResourceLimits {
            cpu_shares: Some(0),
            cpu_quota: Some(0),
            memory_limit: Some(0),
            pids_limit: Some(0),
        };
        let made = serde_json::to_value(prepared(spec)).unwrap();
        let resources = &made["linux"]["resources"];
        for kind in ["cpu", "memory", "pids"] {
            assert!(resources.get(kind).is_none(), "{kind}: {resources}");
        }
        let mut large = super::tests::spec();
        large.resources.memory_limit = Some(u64::MAX);
        assert!(refused(large).contains("memory"));
    }

    #[test]
    fn the_seccomp_profile_of_a_file_is_the_one_that_is_used() {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("strict.json");
        let mut request = ContainerRequest::from(spec());
        request.security.seccomp_profile =
            Some(SeccompProfile::Localhost(profile.display().to_string()));
        assert!(refused(request.clone()).contains("strict.json"));

        std::fs::write(
            &profile,
            r#"{ "defaultAction": "SCMP_ACT_KILL", "defaultErrnoRet": 1, "flags": ["SECCOMP_FILTER_FLAG_LOG"],
                 "syscalls": [{ "names": ["read"], "action": "SCMP_ACT_ALLOW", "errnoRet": 5 }] }"#,
        )
        .unwrap();
        let made = serde_json::to_value(prepared(request.clone())).unwrap();
        let used = &made["linux"]["seccomp"];
        assert_eq!(used["defaultAction"], "SCMP_ACT_KILL");
        assert_eq!(used["defaultErrnoRet"], 1);
        assert_eq!(used["flags"][0], "SECCOMP_FILTER_FLAG_LOG");
        assert_eq!(used["syscalls"][0]["errnoRet"], 5);

        std::fs::write(&profile, "{}").unwrap();
        assert!(refused(request).contains("strict.json"));
    }

    #[test]
    fn a_host_with_an_own_order_of_death_passes_none_of_it_on() {
        assert_eq!(prepared(spec()).process.oom_score_adj, Some(0));
        let mut request = ContainerRequest::from(spec());
        request.oom_score_adj = 1000;
        assert_eq!(prepared(request.clone()).process.oom_score_adj, Some(1000));
        request.oom_score_adj = 1001;
        assert!(refused(request).contains("oom_score_adj"));
    }

    #[test]
    fn a_label_or_profile_of_a_security_module_is_passed_on() {
        let mut request = ContainerRequest::from(spec());
        request.security.apparmor_profile = Some("cave-default".into());
        request.security.selinux_label = Some(crate::models::SelinuxLabel {
            user: Some("system_u".into()),
            role: Some("system_r".into()),
            kind: Some("container_t".into()),
            level: Some("s0:c1,c2".into()),
        });
        let made = serde_json::to_value(prepared(request.clone())).unwrap();
        assert_eq!(made["process"]["apparmorProfile"], "cave-default");
        assert_eq!(
            made["process"]["selinuxLabel"],
            "system_u:system_r:container_t:s0:c1,c2"
        );
        request.security.selinux_label.as_mut().unwrap().kind = None;
        assert!(refused(request).contains("SELinux"));
    }

    /// The volumes an image declares are left to the caller, who learns
    /// about them from the configuration of the image.
    #[test]
    fn the_cgroup_and_the_root_are_where_the_caller_says() {
        let made = prepared(spec());
        assert_eq!(made.linux.cgroups_path, "/cave/default/x");
        assert!(made.root.path.ends_with("/merged"));
        assert!(!made.root.readonly);
        let mut request = ContainerRequest::from(spec());
        request.security.readonly_rootfs = true;
        let made = prepared(request);
        assert!(made.root.readonly);
        let hosts = made.mounts.iter().find(|m| m.destination == "/etc/hosts");
        assert!(hosts.unwrap().options.contains(&"ro".to_string()));
    }
}
