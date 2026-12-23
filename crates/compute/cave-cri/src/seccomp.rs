// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The seccomp profile a container gets if it does not ask for another.
//!
//! It allows what programs need and answers `EPERM` to everything else.
//! Nothing is allowed that not both the profile of containerd
//! (`contrib/seccomp/seccomp_default.go`) and the one of Docker
//! (`seccomp/default.json` of `moby/profiles`) allow: system calls that
//! reach beyond the container are tied to the capability the kernel asks
//! for as well, so a container that got the capability can use it.
//!
//! A name the architecture or libseccomp does not know is ignored by the
//! OCI runtimes, so one list serves all computers.

use crate::oci_spec::{OciSeccomp, OciSeccompArg, OciSyscall};

/// Allowed for every container.
#[rustfmt::skip]
const ALWAYS: &[&str] = &[
    // Files.
    "access", "chdir", "chmod", "chown", "chown32", "close", "close_range", "copy_file_range",
    "creat", "dup", "dup2", "dup3", "faccessat", "faccessat2", "fadvise64", "fadvise64_64",
    "fallocate", "fanotify_mark", "fchdir", "fchmod", "fchmodat", "fchmodat2", "fchown",
    "fchown32", "fchownat", "fcntl", "fcntl64", "fdatasync", "fgetxattr", "flistxattr", "flock",
    "fremovexattr", "fsetxattr", "fstat", "fstat64", "fstatat64", "fstatfs", "fstatfs64",
    "fsync", "ftruncate", "ftruncate64", "futimesat", "getcwd", "getdents", "getdents64",
    "getxattr", "getxattrat", "inotify_add_watch", "inotify_init", "inotify_init1",
    "inotify_rm_watch", "ioctl", "lchown", "lchown32", "lgetxattr", "link", "linkat",
    "listxattr", "listxattrat", "llistxattr", "_llseek", "lremovexattr", "lseek", "lsetxattr",
    "lstat", "lstat64", "memfd_create", "mkdir", "mkdirat", "mknod", "mknodat",
    "name_to_handle_at", "newfstatat", "open", "openat", "openat2", "pipe", "pipe2", "pread64",
    "preadv", "preadv2", "pwrite64", "pwritev", "pwritev2", "read", "readahead", "readlink",
    "readlinkat", "readv", "removexattr", "removexattrat", "rename", "renameat", "renameat2",
    "rmdir", "sendfile", "sendfile64", "setxattr", "setxattrat", "splice", "stat", "stat64",
    "statfs", "statfs64", "statx", "symlink", "symlinkat", "sync", "sync_file_range",
    "sync_file_range2", "syncfs", "tee", "truncate", "truncate64", "umask", "unlink",
    "unlinkat", "utime", "utimensat", "utimensat_time64", "utimes", "vmsplice", "write",
    "writev",
    // Waiting for files, events and time.
    "alarm", "clock_getres", "clock_getres_time64", "clock_gettime", "clock_gettime64",
    "clock_nanosleep", "clock_nanosleep_time64", "epoll_create", "epoll_create1", "epoll_ctl",
    "epoll_ctl_old", "epoll_pwait", "epoll_pwait2", "epoll_wait", "epoll_wait_old", "eventfd",
    "eventfd2", "getitimer", "gettimeofday", "nanosleep", "_newselect", "pause", "poll",
    "ppoll", "ppoll_time64", "pselect6", "pselect6_time64", "select", "setitimer", "signalfd",
    "signalfd4", "time", "timer_create", "timer_delete", "timer_getoverrun", "timer_gettime",
    "timer_gettime64", "timer_settime", "timer_settime64", "timerfd_create", "timerfd_gettime",
    "timerfd_gettime64", "timerfd_settime", "timerfd_settime64", "times",
    // Reading the clock's state; changing it takes a capability in the kernel.
    "adjtimex", "clock_adjtime", "clock_adjtime64",
    // Asynchronous input and output of the old kind.
    "io_cancel", "io_destroy", "io_getevents", "io_pgetevents", "io_pgetevents_time64",
    "io_setup", "io_submit", "ioprio_get", "ioprio_set",
    // Memory.
    "brk", "cachestat", "madvise", "map_shadow_stack", "membarrier", "memfd_secret", "mincore",
    "mlock", "mlock2", "mlockall", "mmap", "mmap2", "mprotect", "mremap", "mseal", "msync",
    "munlock", "munlockall", "munmap", "pkey_alloc", "pkey_free", "pkey_mprotect",
    "process_mrelease", "remap_file_pages",
    // Processes, threads and signals.
    "capget", "capset", "execve", "execveat", "exit", "exit_group", "fork", "futex",
    "futex_requeue", "futex_time64", "futex_wait", "futex_waitv", "futex_wake",
    "get_robust_list", "get_thread_area", "getcpu", "getegid", "getegid32", "geteuid",
    "geteuid32", "getgid", "getgid32", "getgroups", "getgroups32", "getpgid", "getpgrp",
    "getpid", "getppid", "getpriority", "getresgid", "getresgid32", "getresuid", "getresuid32",
    "getrlimit", "getrusage", "getsid", "gettid", "getuid", "getuid32", "kill",
    "landlock_add_rule", "landlock_create_ruleset", "landlock_restrict_self", "pidfd_open",
    "pidfd_send_signal", "prctl", "prlimit64", "ptrace", "restart_syscall", "rseq",
    "rt_sigaction", "rt_sigpending", "rt_sigprocmask", "rt_sigqueueinfo", "rt_sigreturn",
    "rt_sigsuspend", "rt_sigtimedwait", "rt_sigtimedwait_time64", "rt_tgsigqueueinfo",
    "sched_get_priority_max", "sched_get_priority_min", "sched_getaffinity", "sched_getattr",
    "sched_getparam", "sched_getscheduler", "sched_rr_get_interval",
    "sched_rr_get_interval_time64", "sched_setaffinity", "sched_setattr", "sched_setparam",
    "sched_setscheduler", "sched_yield", "seccomp", "set_robust_list", "set_thread_area",
    "set_tid_address", "setfsgid", "setfsgid32", "setfsuid", "setfsuid32", "setgid", "setgid32",
    "setgroups", "setgroups32", "setpgid", "setpriority", "setregid", "setregid32", "setresgid",
    "setresgid32", "setresuid", "setresuid32", "setreuid", "setreuid32", "setrlimit", "setsid",
    "setuid", "setuid32", "sigaltstack", "sigprocmask", "sigreturn", "tgkill", "tkill",
    "ugetrlimit", "uretprobe", "vfork", "wait4", "waitid", "waitpid",
    // Between processes.
    "ipc", "mq_getsetattr", "mq_notify", "mq_open", "mq_timedreceive", "mq_timedreceive_time64",
    "mq_timedsend", "mq_timedsend_time64", "mq_unlink", "msgctl", "msgget", "msgrcv", "msgsnd",
    "semctl", "semget", "semop", "semtimedop", "semtimedop_time64", "shmat", "shmctl", "shmdt",
    "shmget",
    // Network.
    "accept", "accept4", "bind", "connect", "getpeername", "getsockname", "getsockopt",
    "listen", "recv", "recvfrom", "recvmmsg", "recvmmsg_time64", "recvmsg", "send", "sendmmsg",
    "sendmsg", "sendto", "setsockopt", "shutdown",
    // The one call for all of the above of 32-bit programs. Its arguments
    // are in memory, where a filter does not see them.
    "socketcall",
    // The computer.
    "getrandom", "sysinfo", "uname",
    // Of single architectures.
    "arch_prctl", "arm_fadvise64_64", "arm_sync_file_range", "breakpoint", "cacheflush",
    "modify_ldt", "riscv_flush_icache", "riscv_hwprobe", "s390_runtime_instr", "set_tls",
    "swapcontext",
];

/// Allowed with a capability.
const WITH_CAPABILITY: &[(&str, &[&str])] = &[
    ("CAP_BPF", &["bpf"]),
    ("CAP_DAC_READ_SEARCH", &["open_by_handle_at"]),
    ("CAP_PERFMON", &["perf_event_open"]),
    (
        "CAP_SYS_ADMIN",
        &[
            "bpf",
            "clone",
            "clone3",
            "fanotify_init",
            "fsconfig",
            "fsmount",
            "fsopen",
            "fspick",
            "listmount",
            "lookup_dcookie",
            "lsm_get_self_attr",
            "lsm_list_modules",
            "lsm_set_self_attr",
            "mount",
            "mount_setattr",
            "move_mount",
            "open_tree",
            "perf_event_open",
            "quotactl",
            "quotactl_fd",
            "setdomainname",
            "sethostname",
            "setns",
            "statmount",
            "syslog",
            "umount",
            "umount2",
            "unshare",
        ],
    ),
    ("CAP_SYS_BOOT", &["reboot"]),
    ("CAP_SYS_CHROOT", &["chroot"]),
    (
        "CAP_SYS_MODULE",
        &["delete_module", "finit_module", "init_module"],
    ),
    (
        "CAP_SYS_NICE",
        &[
            "get_mempolicy",
            "mbind",
            "set_mempolicy",
            "set_mempolicy_home_node",
        ],
    ),
    ("CAP_SYS_PACCT", &["acct"]),
    (
        "CAP_SYS_PTRACE",
        &[
            "kcmp",
            "pidfd_getfd",
            "process_madvise",
            "process_vm_readv",
            "process_vm_writev",
        ],
    ),
    ("CAP_SYS_RAWIO", &["ioperm", "iopl"]),
    (
        "CAP_SYS_TIME",
        &["clock_settime", "clock_settime64", "settimeofday", "stime"],
    ),
    ("CAP_SYS_TTY_CONFIG", &["vhangup"]),
    ("CAP_SYSLOG", &["syslog"]),
];

/// The values of `personality(2)` that only change how a program sees the
/// computer: the ordinary one, a 32-bit `uname`, and asking for it.
const PERSONALITIES: [u64; 5] = [0x0, 0x0008, 0x2_0000, 0x2_0008, 0xffff_ffff];

/// `CLONE_NEWNS`, `NEWCGROUP`, `NEWUTS`, `NEWIPC`, `NEWUSER`, `NEWPID` and
/// `NEWNET`.
const NEW_NAMESPACES: u64 = 0x7e02_0000;

/// The address families a socket may have (`AF_*`), one by one, so that a
/// new one is not allowed by itself. The ones to the cryptography of the
/// kernel (`AF_ALG`, 38) and between a virtual machine and the computer it
/// is on (`AF_VSOCK`, 40) are not among them, nor old ones such as IPX and
/// AppleTalk, which Docker leaves out.
#[rustfmt::skip]
const SOCKETS: [u64; 31] = [
    1, 2, 7, 8, 9, 10, 13, 14, 15, 16, 17, 18, 21, 22, 24, 26, 27, 28, 29, 30, 31, 32, 33, 35, 36,
    39, 41, 42, 43, 44, 45,
];

/// The families that can make a pair of sockets: `AF_UNIX` and `AF_TIPC`.
const SOCKET_PAIRS: [u64; 2] = [1, 30];

const ENOSYS: u32 = 38;

/// The profile for a container with `capabilities`.
pub(crate) fn default_profile(capabilities: &[String]) -> OciSeccomp {
    let has = |capability: &str| capabilities.iter().any(|c| c == capability);
    let mut syscalls = vec![allow(ALWAYS, None)];
    // Rules for one call are joined with "or", so each names one value.
    let single: [(&str, &[u64]); 3] = [
        ("socket", &SOCKETS),
        ("socketpair", &SOCKET_PAIRS),
        ("personality", &PERSONALITIES),
    ];
    for (name, values) in single {
        for value in values {
            let condition = argument(0, *value, 0, "SCMP_CMP_EQ");
            syscalls.push(allow(&[name], Some(condition)));
        }
    }
    for (capability, names) in WITH_CAPABILITY {
        if has(capability) {
            syscalls.push(allow(names, None));
        }
    }
    if !has("CAP_SYS_ADMIN") {
        // The flags are the second argument on s390x and the first elsewhere.
        let index = u32::from(cfg!(target_arch = "s390x"));
        syscalls.push(allow(
            &["clone"],
            Some(argument(index, NEW_NAMESPACES, 0, "SCMP_CMP_MASKED_EQ")),
        ));
        // The flags of `clone3` are in memory, where a filter does not see
        // them. Programs fall back to `clone` if it seems to be missing.
        syscalls.push(OciSyscall {
            names: vec!["clone3".into()],
            action: "SCMP_ACT_ERRNO".into(),
            errno_ret: Some(ENOSYS),
            args: vec![],
        });
    }
    OciSeccomp {
        default_action: "SCMP_ACT_ERRNO".into(),
        architectures: architectures(std::env::consts::ARCH),
        syscalls,
        other: Default::default(),
    }
}

fn allow(names: &[&str], condition: Option<OciSeccompArg>) -> OciSyscall {
    OciSyscall {
        names: names.iter().map(|name| name.to_string()).collect(),
        action: "SCMP_ACT_ALLOW".into(),
        errno_ret: None,
        args: condition.into_iter().collect(),
    }
}

fn argument(index: u32, value: u64, value_two: u64, op: &str) -> OciSeccompArg {
    OciSeccompArg {
        index,
        value,
        value_two,
        op: op.into(),
    }
}

/// The architectures whose programs run on a computer of the architecture
/// `arch`, a name of `std::env::consts::ARCH`.
fn architectures(arch: &str) -> Vec<String> {
    let names: &[&str] = match arch {
        "x86_64" => &["SCMP_ARCH_X86_64", "SCMP_ARCH_X86", "SCMP_ARCH_X32"],
        "x86" => &["SCMP_ARCH_X86"],
        "aarch64" => &["SCMP_ARCH_AARCH64", "SCMP_ARCH_ARM"],
        "arm" => &["SCMP_ARCH_ARM"],
        "riscv64" => &["SCMP_ARCH_RISCV64"],
        "powerpc64" if cfg!(target_endian = "little") => &["SCMP_ARCH_PPC64LE"],
        "s390x" => &["SCMP_ARCH_S390X", "SCMP_ARCH_S390"],
        "loongarch64" => &["SCMP_ARCH_LOONGARCH64"],
        _ => &[],
    };
    names.iter().map(|name| name.to_string()).collect()
}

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
        #[rustfmt::skip]
        let names = [
            "execve", "brk", "mmap", "munmap", "mprotect", "mremap", "madvise", "arch_prctl",
            "set_tid_address", "set_robust_list", "rseq", "prlimit64", "getrandom", "futex",
            "sched_getaffinity", "sched_yield", "sigaltstack", "rt_sigaction", "rt_sigprocmask",
            "rt_sigreturn", "poll", "ppoll", "pselect6", "epoll_pwait", "epoll_pwait2",
            "eventfd2", "clock_gettime", "clock_nanosleep", "nanosleep", "openat", "openat2",
            "close_range", "fcntl", "ioctl", "statx", "newfstatat", "faccessat2",
            "copy_file_range", "fadvise64", "readlinkat", "getdents64", "dup3", "pipe2",
            "wait4", "waitid", "exit_group", "tgkill", "gettid", "membarrier", "pidfd_open",
            "timerfd_settime", "setresuid", "setresgid", "getpgid", "getsid", "sysinfo",
            "umask", "shutdown", "setitimer", "times", "sync", "inotify_init1", "io_setup",
            "mincore", "riscv_flush_icache", "cacheflush", "memfd_create",
            "landlock_create_ruleset",
        ];
        for name in names {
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

    /// The address families that containerd and Docker both allow. The ones
    /// between a virtual machine and its computer (`AF_VSOCK`, 40) and to
    /// the cryptography of the kernel (`AF_ALG`, 38) are not among them.
    #[test]
    fn a_socket_has_one_of_the_ordinary_families() {
        let profile = default_profile(&caps(&["CAP_NET_ADMIN", "CAP_NET_RAW"]));
        let families = |name: &str| {
            let rules = rules(&profile, name);
            let values = rules.iter().map(|rule| {
                assert_eq!(
                    (rule.action.as_str(), rule.args.len()),
                    ("SCMP_ACT_ALLOW", 1)
                );
                // The rules for one call are joined with "or", so each of
                // them has to name what it allows.
                let condition = &rule.args[0];
                assert_eq!((condition.index, condition.op.as_str()), (0, "SCMP_CMP_EQ"));
                condition.value
            });
            values.collect::<Vec<u64>>()
        };
        let sockets = families("socket");
        // Unix, IPv4, IPv6, netlink, packets, CAN, TIPC, Bluetooth, XDP.
        for family in [1, 2, 10, 16, 17, 29, 30, 31, 44] {
            assert!(sockets.contains(&family), "{family}");
        }
        for family in [0, 3, 38, 40, 46, 255] {
            assert!(!sockets.contains(&family), "{family}");
        }
        assert_eq!(families("socketpair"), [1, 30]);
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
        let plain = rules.iter().find(|r| r["names"][0] == "access").unwrap();
        assert!(plain.get("args").is_none() && plain.get("errnoRet").is_none());
        let clone = rules.iter().find(|r| r["names"][0] == "clone").unwrap();
        assert_eq!(clone["args"][0]["valueTwo"], 0);
    }
}
