// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors

#[cfg(test)]
mod tests {
    use super::*;

    fn caps(names: &[&str]) -> Vec<String> {
        names.iter().map(|n| n.to_string()).collect()
    }

    /// The rules for `name`: what is done, and under which condition.
    fn rules<'a>(profile: &'a OciSeccomp, name: &str) -> Vec<&'a OciSyscall> {
        let found = profile.syscalls.iter();
        found
            .filter(|rule| rule.names.iter().any(|n| n == name))
            .collect()
    }

    fn allowed(profile: &OciSeccomp, name: &str) -> bool {
        rules(profile, name)
            .iter()
            .any(|rule| rule.action == "SCMP_ACT_ALLOW" && rule.args.is_empty())
    }

    /// What the C library, Rust and Go use at the start of every program,
    /// for threads and for waiting. Found with `strace` on real ones.
    #[test]
    fn what_programs_start_with_is_allowed() {
        let profile = default_profile(&[]);
        for name in [
            "execve",
            "brk",
            "mmap",
            "munmap",
            "mprotect",
            "mremap",
            "madvise",
            "arch_prctl",
            "set_tid_address",
            "set_robust_list",
            "rseq",
            "prlimit64",
            "getrandom",
            "futex",
            "sched_getaffinity",
            "sched_yield",
            "sigaltstack",
            "rt_sigaction",
            "rt_sigprocmask",
            "rt_sigreturn",
            "poll",
            "ppoll",
            "pselect6",
            "epoll_pwait",
            "epoll_pwait2",
            "eventfd2",
            "clock_gettime",
            "clock_nanosleep",
            "nanosleep",
            "openat",
            "openat2",
            "close_range",
            "fcntl",
            "ioctl",
            "statx",
            "newfstatat",
            "faccessat2",
            "copy_file_range",
            "fadvise64",
            "readlinkat",
            "getdents64",
            "dup3",
            "pipe2",
            "wait4",
            "waitid",
            "exit_group",
            "tgkill",
            "gettid",
            "membarrier",
            "pidfd_open",
            "timerfd_settime",
            "setresuid",
            "setresgid",
            "getpgid",
            "getsid",
            "sysinfo",
            "umask",
            "shutdown",
            "setitimer",
            "times",
            "sync",
            "inotify_init1",
            "io_setup",
            "mincore",
            "riscv_flush_icache",
            "cacheflush",
            "memfd_create",
            "landlock_create_ruleset",
        ] {
            assert!(allowed(&profile, name), "{name}");
        }
    }

    /// New namespaces and mounts, the kernel itself and other processes are
    /// not for an ordinary container.
    #[test]
    fn what_reaches_beyond_a_container_needs_a_capability() {
        let profile = default_profile(&caps(&["CAP_CHOWN", "CAP_MKNOD", "CAP_NET_RAW"]));
        let beyond = [
            ("CAP_SYS_ADMIN", "mount"),
            ("CAP_SYS_ADMIN", "umount2"),
            ("CAP_SYS_ADMIN", "move_mount"),
            ("CAP_SYS_ADMIN", "setns"),
            ("CAP_SYS_ADMIN", "unshare"),
            ("CAP_SYS_ADMIN", "bpf"),
            ("CAP_SYS_MODULE", "init_module"),
            ("CAP_SYS_BOOT", "reboot"),
            ("CAP_SYS_CHROOT", "chroot"),
            ("CAP_SYS_TIME", "settimeofday"),
            ("CAP_SYS_PTRACE", "process_vm_readv"),
            ("CAP_SYS_RAWIO", "iopl"),
            ("CAP_SYSLOG", "syslog"),
            ("CAP_DAC_READ_SEARCH", "open_by_handle_at"),
        ];
        for (capability, name) in beyond {
            assert!(!allowed(&profile, name), "{name} without {capability}");
            assert!(
                allowed(&default_profile(&caps(&[capability])), name),
                "{name}"
            );
        }
        for name in [
            "kexec_load",
            "swapon",
            "io_uring_setup",
            "userfaultfd",
            "keyctl",
            "add_key",
        ] {
            assert!(
                rules(&default_profile(&caps(&["CAP_SYS_ADMIN"])), name).is_empty(),
                "{name}"
            );
        }
    }

    /// `clone` makes threads and processes, but no namespaces. `clone3` has
    /// its flags in memory, where a filter does not see them: it is reported
    /// as missing, and the C library and Go fall back to `clone`.
    #[test]
    fn clone_is_allowed_without_new_namespaces() {
        let profile = default_profile(&[]);
        let clone = rules(&profile, "clone");
        assert_eq!(clone.len(), 1);
        let condition = &clone[0].args[0];
        assert_eq!(condition.op, "SCMP_CMP_MASKED_EQ");
        // CLONE_NEWNS, NEWCGROUP, NEWUTS, NEWIPC, NEWUSER, NEWPID, NEWNET.
        let namespaces = 0x0002_0000u64
            | 0x0200_0000
            | 0x0400_0000
            | 0x0800_0000
            | 0x1000_0000
            | 0x2000_0000
            | 0x4000_0000;
        assert_eq!((condition.value, condition.value_two), (namespaces, 0));
        let clone3 = rules(&profile, "clone3");
        assert_eq!(clone3.len(), 1);
        assert_eq!(clone3[0].action, "SCMP_ACT_ERRNO");
        assert_eq!(clone3[0].errno_ret, Some(38), "ENOSYS");

        let profile = default_profile(&caps(&["CAP_SYS_ADMIN"]));
        assert!(allowed(&profile, "clone") && allowed(&profile, "clone3"));
        assert_eq!(rules(&profile, "clone3").len(), 1);
    }

    #[test]
    fn the_architectures_are_those_of_this_computer() {
        for (arch, first) in [
            ("x86_64", "SCMP_ARCH_X86_64"),
            ("aarch64", "SCMP_ARCH_AARCH64"),
            ("riscv64", "SCMP_ARCH_RISCV64"),
        ] {
            assert_eq!(architectures(arch)[0], first);
        }
        assert!(architectures("unheard-of").is_empty());
    }

    /// The form of the runtime specification (config-linux.md, "Seccomp"):
    /// what is not set is left out.
    #[test]
    fn the_profile_is_written_as_the_specification_says() {
        let json = serde_json::to_value(default_profile(&[])).unwrap();
        assert_eq!(json["defaultAction"], "SCMP_ACT_ERRNO");
        let rules = json["syscalls"].as_array().unwrap();
        let plain = rules.iter().find(|r| r["names"][0] == "accept").unwrap();
        assert!(plain.get("args").is_none() && plain.get("errnoRet").is_none());
        let clone = rules.iter().find(|r| r["names"][0] == "clone").unwrap();
        assert_eq!(clone["args"][0]["valueTwo"], 0);
    }
}
