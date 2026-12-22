//! The system-call filter of the worker (ruling 5; ruling 22 of plan mail-2). On Linux a seccomp filter makes each call
//! of the deny list fail with `EPERM`: the network, signals to other processes, access to other processes, and kernel
//! calls that a conversion never needs. The filter lets every other call pass, so the worker works on each libc: it is a
//! deny list, not an allow list. On another system the filter does not exist and [`deny_network`] does nothing (ruling
//! 6): the deployment target is Linux.
use thiserror::Error;

/// The system calls that the filter always refuses with `EPERM`.
///
/// - The network: the three io_uring calls are on the list because an io_uring ring has its own socket and connect
///   operations (`IORING_OP_SOCKET`, `IORING_OP_CONNECT`), which do not go through the `socket` and `connect` calls.
/// - Signals by thread id or by pidfd (`tkill`, `pidfd_*`): the worker does not use them.
/// - Access to other processes (`ptrace`, `process_vm_*`, `process_madvise`, `kcmp`).
/// - Rarely used kernel calls: modules, mounts, namespaces, keys, BPF, perf, the clock, swap, reboot and the like.
///
/// Each name has a number on x86-64 and on aarch64 (the `libc` tables of glibc); `iopl` and `ioperm` exist on x86-64
/// only, so only the list of that architecture has them. A name with no number stops the worker (exit 3), so the filter
/// never has a hole.
pub const DENIED_SYSCALLS: &[&str] = &[
    // The network (ruling 5).
    "socket",
    "socketpair",
    "connect",
    "bind",
    "listen",
    "accept",
    "accept4",
    "sendto",
    "sendmsg",
    "sendmmsg",
    "io_uring_setup",
    "io_uring_enter",
    "io_uring_register",
    // Signals with no pid argument to check (ruling 22 (a)).
    "tkill",
    "pidfd_open",
    "pidfd_send_signal",
    "pidfd_getfd",
    // Access to other processes (ruling 22 (b)).
    "ptrace",
    "process_vm_readv",
    "process_vm_writev",
    "process_madvise",
    "kcmp",
    // Rarely used kernel calls (ruling 22 (c)).
    "bpf",
    "perf_event_open",
    "userfaultfd",
    "keyctl",
    "add_key",
    "request_key",
    "kexec_load",
    "kexec_file_load",
    "init_module",
    "finit_module",
    "delete_module",
    "mount",
    "umount2",
    "pivot_root",
    "chroot",
    "setns",
    "unshare",
    "open_tree",
    "move_mount",
    "fsopen",
    "fsconfig",
    "fsmount",
    "fspick",
    "mount_setattr",
    "swapon",
    "swapoff",
    "reboot",
    "acct",
    "quotactl",
    "syslog",
    "settimeofday",
    "clock_settime",
    "clock_adjtime",
    "adjtimex",
    "personality",
    "name_to_handle_at",
    "open_by_handle_at",
    "fanotify_init",
    "vhangup",
    #[cfg(target_arch = "x86_64")]
    "iopl",
    #[cfg(target_arch = "x86_64")]
    "ioperm",
];

/// The signal calls that the filter refuses with `EPERM` when their first argument is not the worker's own pid (ruling
/// 22 (a)). A signal to the worker itself passes: `abort()` sends `SIGABRT` with `tgkill` on its own pid.
pub const DENIED_FOR_OTHER_PIDS: &[&str] = &["kill", "tgkill", "rt_sigqueueinfo", "rt_tgsigqueueinfo"];

/// One test of one argument of a call, in a rule of [`DENIED_WITH_ARGUMENTS`]. Each test compares the low 32 bits of
/// the argument (an `int` or a `pid_t`), as the kernel reads them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArgTest {
    /// The argument at this index is the value.
    Is(u8, u32),
    /// The argument at this index is not the value.
    IsNot(u8, u32),
    /// The argument at this index is a pid that is neither 0 (the calling process) nor the worker's own pid.
    OtherProcess(u8),
}

/// `F_SETOWN`: the owner of a descriptor gets `SIGIO`/`SIGURG` (x86-64 and aarch64 value).
pub const F_SETOWN: u32 = 8;
/// `F_SETSIG`: the signal that the owner of a descriptor gets.
pub const F_SETSIG: u32 = 10;
/// `F_SETOWN_EX`: the owner of a descriptor, also a thread or a process group.
pub const F_SETOWN_EX: u32 = 15;
/// `PRIO_PROCESS`: the `which` of `setpriority` that names one process.
pub const PRIO_PROCESS: u32 = 0;
/// `IOPRIO_WHO_PROCESS`: the `which` of `ioprio_set` that names one process.
pub const IOPRIO_WHO_PROCESS: u32 = 1;

/// The calls that the filter refuses with `EPERM` when one of their rules matches (the fix round 1 ruling of Task 11a,
/// an extension of ruling 22: no signal to and no change of another process). A rule matches when each of its tests
/// holds; a call is refused when one of its rules matches. Each other form of the call passes.
///
/// - `fcntl` with the commands that make the kernel send a signal to an owner: `F_SETOWN`, `F_SETSIG`, `F_SETOWN_EX`.
/// - The limits, the priority and the CPU set of another process: the target 0 (the caller) and the own pid pass.
/// - `setpriority` and `ioprio_set` with a `which` that is not one process (a group or a user) are refused always.
pub const DENIED_WITH_ARGUMENTS: &[(&str, &[&[ArgTest]])] = &[
    ("fcntl", &[&[ArgTest::Is(1, F_SETOWN)], &[ArgTest::Is(1, F_SETSIG)], &[ArgTest::Is(1, F_SETOWN_EX)]]),
    ("prlimit64", &[&[ArgTest::OtherProcess(0)]]),
    ("sched_setaffinity", &[&[ArgTest::OtherProcess(0)]]),
    ("sched_setscheduler", &[&[ArgTest::OtherProcess(0)]]),
    ("sched_setparam", &[&[ArgTest::OtherProcess(0)]]),
    ("sched_setattr", &[&[ArgTest::OtherProcess(0)]]),
    ("setpriority", &[&[ArgTest::IsNot(0, PRIO_PROCESS)], &[ArgTest::OtherProcess(1)]]),
    ("ioprio_set", &[&[ArgTest::IsNot(0, IOPRIO_WHO_PROCESS)], &[ArgTest::OtherProcess(1)]]),
];

/// Why the filter was not installed.
#[derive(Debug, Error)]
pub enum SandboxError {
    /// A name of `DENIED_SYSCALLS`, `DENIED_FOR_OTHER_PIDS` or `DENIED_WITH_ARGUMENTS` has no number on this
    /// architecture.
    #[error("the system call {0:?} has no number on this architecture")]
    UnknownSyscall(&'static str),
    /// The filter does not exist for this architecture, or the kernel refused it.
    #[error("the system call filter was refused: {0}")]
    Filter(String),
}

/// Install the filter on each thread of the process (ruling 5), so that a thread that exists already is covered too.
/// The own pid of the signal rules is the pid of this process. `seccompiler` sets `no_new_privs` first, so the install
/// needs no privilege (fact B4). An error ends the worker with exit code 3 before it reads a request.
///
/// # Errors
///
/// A name with no number on this architecture, an architecture that `seccompiler` does not know, or a kernel that
/// refuses the filter.
#[cfg(target_os = "linux")]
pub fn deny_network() -> Result<(), SandboxError> {
    let program = linux::program(std::process::id())?;
    seccompiler::apply_filter_all_threads(&program).map_err(|error| SandboxError::Filter(error.to_string()))
}

/// There is no filter on this system (ruling 6); the worker runs with its network.
///
/// # Errors
///
/// Never on this system.
#[cfg(not(target_os = "linux"))]
pub fn deny_network() -> Result<(), SandboxError> {
    Ok(())
}

#[cfg(target_os = "linux")]
mod linux {
    use super::{ArgTest, DENIED_FOR_OTHER_PIDS, DENIED_SYSCALLS, DENIED_WITH_ARGUMENTS, SandboxError};
    use seccompiler::{
        BpfProgram, SeccompAction, SeccompCmpArgLen, SeccompCmpOp, SeccompCondition, SeccompFilter, SeccompRule, TargetArch,
    };
    use std::collections::BTreeMap;

    /// The error that a denied call returns: `EPERM`, which the unit test compares with `libc::EPERM`.
    pub(super) const DENY_ERRNO: u32 = 1;

    fn filter_error(error: &dyn std::fmt::Display) -> SandboxError {
        SandboxError::Filter(error.to_string())
    }

    /// The number of a denied call. Only 64-bit architectures that `seccompiler` knows are built (`c_long` is `i64`).
    pub(super) fn syscall_number(name: &str) -> Option<i64> {
        Some(match name {
            "socket" => libc::SYS_socket,
            "socketpair" => libc::SYS_socketpair,
            "connect" => libc::SYS_connect,
            "bind" => libc::SYS_bind,
            "listen" => libc::SYS_listen,
            "accept" => libc::SYS_accept,
            "accept4" => libc::SYS_accept4,
            "sendto" => libc::SYS_sendto,
            "sendmsg" => libc::SYS_sendmsg,
            "sendmmsg" => libc::SYS_sendmmsg,
            "io_uring_setup" => libc::SYS_io_uring_setup,
            "io_uring_enter" => libc::SYS_io_uring_enter,
            "io_uring_register" => libc::SYS_io_uring_register,
            "kill" => libc::SYS_kill,
            "tgkill" => libc::SYS_tgkill,
            "rt_sigqueueinfo" => libc::SYS_rt_sigqueueinfo,
            "rt_tgsigqueueinfo" => libc::SYS_rt_tgsigqueueinfo,
            "tkill" => libc::SYS_tkill,
            "pidfd_open" => libc::SYS_pidfd_open,
            "pidfd_send_signal" => libc::SYS_pidfd_send_signal,
            "pidfd_getfd" => libc::SYS_pidfd_getfd,
            "ptrace" => libc::SYS_ptrace,
            "process_vm_readv" => libc::SYS_process_vm_readv,
            "process_vm_writev" => libc::SYS_process_vm_writev,
            "process_madvise" => libc::SYS_process_madvise,
            "kcmp" => libc::SYS_kcmp,
            "bpf" => libc::SYS_bpf,
            "perf_event_open" => libc::SYS_perf_event_open,
            "userfaultfd" => libc::SYS_userfaultfd,
            "keyctl" => libc::SYS_keyctl,
            "add_key" => libc::SYS_add_key,
            "request_key" => libc::SYS_request_key,
            "kexec_load" => libc::SYS_kexec_load,
            "kexec_file_load" => libc::SYS_kexec_file_load,
            "init_module" => libc::SYS_init_module,
            "finit_module" => libc::SYS_finit_module,
            "delete_module" => libc::SYS_delete_module,
            "mount" => libc::SYS_mount,
            "umount2" => libc::SYS_umount2,
            "pivot_root" => libc::SYS_pivot_root,
            "chroot" => libc::SYS_chroot,
            "setns" => libc::SYS_setns,
            "unshare" => libc::SYS_unshare,
            "open_tree" => libc::SYS_open_tree,
            "move_mount" => libc::SYS_move_mount,
            "fsopen" => libc::SYS_fsopen,
            "fsconfig" => libc::SYS_fsconfig,
            "fsmount" => libc::SYS_fsmount,
            "fspick" => libc::SYS_fspick,
            "mount_setattr" => libc::SYS_mount_setattr,
            "swapon" => libc::SYS_swapon,
            "swapoff" => libc::SYS_swapoff,
            "reboot" => libc::SYS_reboot,
            "acct" => libc::SYS_acct,
            "quotactl" => libc::SYS_quotactl,
            "syslog" => libc::SYS_syslog,
            "settimeofday" => libc::SYS_settimeofday,
            "clock_settime" => libc::SYS_clock_settime,
            "clock_adjtime" => libc::SYS_clock_adjtime,
            "adjtimex" => libc::SYS_adjtimex,
            "personality" => libc::SYS_personality,
            "name_to_handle_at" => libc::SYS_name_to_handle_at,
            "open_by_handle_at" => libc::SYS_open_by_handle_at,
            "fanotify_init" => libc::SYS_fanotify_init,
            "vhangup" => libc::SYS_vhangup,
            "fcntl" => libc::SYS_fcntl,
            "prlimit64" => libc::SYS_prlimit64,
            "sched_setaffinity" => libc::SYS_sched_setaffinity,
            "sched_setscheduler" => libc::SYS_sched_setscheduler,
            "sched_setparam" => libc::SYS_sched_setparam,
            "sched_setattr" => libc::SYS_sched_setattr,
            "setpriority" => libc::SYS_setpriority,
            "ioprio_set" => libc::SYS_ioprio_set,
            #[cfg(target_arch = "x86_64")]
            "iopl" => libc::SYS_iopl,
            #[cfg(target_arch = "x86_64")]
            "ioperm" => libc::SYS_ioperm,
            _ => return None,
        })
    }

    /// The rules of the three lists, with `own_pid` as the pid that the rules of a process let pass.
    pub(super) fn rules(own_pid: u32) -> Result<BTreeMap<i64, Vec<SeccompRule>>, SandboxError> {
        rules_of(DENIED_SYSCALLS, DENIED_FOR_OTHER_PIDS, DENIED_WITH_ARGUMENTS, own_pid)
    }

    /// One condition on the low 32 bits of the argument `index` (`Dword`): each argument that a rule reads is an `int`
    /// or a `pid_t`, and the kernel reads only those bits.
    fn condition(index: u8, operator: SeccompCmpOp, value: u32) -> Result<SeccompCondition, SandboxError> {
        SeccompCondition::new(index, SeccompCmpArgLen::Dword, operator, u64::from(value)).map_err(|error| filter_error(&error))
    }

    /// The conditions of one test. `OtherProcess` is two conditions (not 0 and not `own_pid`), which hold together.
    fn conditions(test: ArgTest, own_pid: u32) -> Result<Vec<SeccompCondition>, SandboxError> {
        Ok(match test {
            ArgTest::Is(index, value) => vec![condition(index, SeccompCmpOp::Eq, value)?],
            ArgTest::IsNot(index, value) => vec![condition(index, SeccompCmpOp::Ne, value)?],
            ArgTest::OtherProcess(index) => {
                vec![condition(index, SeccompCmpOp::Ne, 0)?, condition(index, SeccompCmpOp::Ne, own_pid)?]
            }
        })
    }

    /// One rule with no condition for each name of `always`: the call is refused whatever its arguments are. One rule
    /// with one condition for each name of `other_pids`: the call is refused when its first argument is not `own_pid`.
    /// The rules of `with_arguments` as their tests say. A name with no number, a name on the lists two times, or a
    /// rule with no test, is an error: the worker stops (exit 3) and never runs with a filter that has a hole.
    pub(super) fn rules_of(
        always: &[&'static str],
        other_pids: &[&'static str],
        with_arguments: &[(&'static str, &[&[ArgTest]])],
        own_pid: u32,
    ) -> Result<BTreeMap<i64, Vec<SeccompRule>>, SandboxError> {
        let twice = |name: &str| SandboxError::Filter(format!("the system call {name:?} is on the lists two times"));
        let mut rules = BTreeMap::new();
        for &name in always {
            let number = syscall_number(name).ok_or(SandboxError::UnknownSyscall(name))?;
            if rules.insert(number, Vec::new()).is_some() {
                return Err(twice(name));
            }
        }
        for &name in other_pids {
            let number = syscall_number(name).ok_or(SandboxError::UnknownSyscall(name))?;
            let not_own = condition(0, SeccompCmpOp::Ne, own_pid)?;
            let rule = SeccompRule::new(vec![not_own]).map_err(|error| filter_error(&error))?;
            if rules.insert(number, vec![rule]).is_some() {
                return Err(twice(name));
            }
        }
        for &(name, alternatives) in with_arguments {
            let number = syscall_number(name).ok_or(SandboxError::UnknownSyscall(name))?;
            let mut call_rules = Vec::new();
            for tests in alternatives {
                let mut all = Vec::new();
                for &test in *tests {
                    all.extend(conditions(test, own_pid)?);
                }
                // `SeccompRule::new` refuses a rule with no condition, so a rule with no test cannot refuse nothing.
                call_rules.push(SeccompRule::new(all).map_err(|error| filter_error(&error))?);
            }
            if call_rules.is_empty() {
                return Err(SandboxError::Filter(format!("the system call {name:?} has no rule")));
            }
            if rules.insert(number, call_rules).is_some() {
                return Err(twice(name));
            }
        }
        Ok(rules)
    }

    pub(super) fn program(own_pid: u32) -> Result<BpfProgram, SandboxError> {
        let arch = TargetArch::try_from(std::env::consts::ARCH).map_err(|error| filter_error(&error))?;
        // A call that no rule names is allowed; a call whose rule matches gets `EPERM`. A signal call to the own pid
        // matches no rule of its number, so it is allowed.
        let filter = SeccompFilter::new(rules(own_pid)?, SeccompAction::Allow, SeccompAction::Errno(DENY_ERRNO), arch)
            .map_err(|error| filter_error(&error))?;
        let program = BpfProgram::try_from(filter).map_err(|error| filter_error(&error))?;
        refuse_x32(program)
    }

    // The codes of the three instructions that the refusal and the test of the program use.
    #[cfg(any(test, target_arch = "x86_64"))]
    const BPF_LD_W_ABS: u16 = 0x20;
    #[cfg(any(test, target_arch = "x86_64"))]
    const BPF_JGE_K: u16 = 0x35;
    #[cfg(any(test, target_arch = "x86_64"))]
    const BPF_RET_K: u16 = 0x06;
    /// `__X32_SYSCALL_BIT`: a call of the x32 ABI has this bit set in its number.
    #[cfg(target_arch = "x86_64")]
    const X32_SYSCALL_BIT: u32 = 0x4000_0000;

    /// A call of the x32 ABI keeps the arch `AUDIT_ARCH_X86_64`, but its number has `X32_SYSCALL_BIT` set, so it
    /// matches no rule of the filter, and some x32 numbers differ from the x86-64 ones (`sendmsg` is 518 there). The
    /// filter therefore refuses each number at or above the bit, right after the arch check. The kernel of an x86-64
    /// system takes this ABI only when it is built with it, and nothing here needs it.
    #[cfg(target_arch = "x86_64")]
    fn refuse_x32(mut program: BpfProgram) -> Result<BpfProgram, SandboxError> {
        use seccompiler::sock_filter;
        // The arch check ends with its first return (it kills a process of another arch).
        let after_arch_check = program
            .iter()
            .position(|instruction| instruction.code == BPF_RET_K)
            .ok_or_else(|| SandboxError::Filter("the program has no arch check".to_string()))?
            + 1;
        let refusal = [
            sock_filter { code: BPF_LD_W_ABS, jt: 0, jf: 0, k: 0 },
            sock_filter { code: BPF_JGE_K, jt: 0, jf: 1, k: X32_SYSCALL_BIT },
            sock_filter { code: BPF_RET_K, jt: 0, jf: 0, k: libc::SECCOMP_RET_ERRNO | DENY_ERRNO },
        ];
        // Each jump of the program is relative and stays inside the part after the check, so the insert moves none.
        for (offset, instruction) in refusal.into_iter().enumerate() {
            program.insert(after_arch_check + offset, instruction);
        }
        Ok(program)
    }

    /// Only x86-64 has the x32 ABI.
    #[cfg(not(target_arch = "x86_64"))]
    fn refuse_x32(program: BpfProgram) -> Result<BpfProgram, SandboxError> {
        Ok(program)
    }

    // N2, CV1 and CV2: the names, the numbers, the conditions and the error. The tables are Linux tables, so the tests
    // run on Linux only.
    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::sandbox::{F_SETOWN, IOPRIO_WHO_PROCESS, PRIO_PROCESS};

        /// The pid that the tests give the program as the worker's own pid.
        const OWN_PID: u32 = 4242;

        const REFUSED: u32 = libc::SECCOMP_RET_ERRNO | 1;

        #[test]
        fn each_denied_syscall_is_in_the_filter() {
            // Written again here, so that a network name that leaves `DENIED_SYSCALLS` fails this test.
            let expected: [(&str, i64); 13] = [
                ("socket", libc::SYS_socket),
                ("socketpair", libc::SYS_socketpair),
                ("connect", libc::SYS_connect),
                ("bind", libc::SYS_bind),
                ("listen", libc::SYS_listen),
                ("accept", libc::SYS_accept),
                ("accept4", libc::SYS_accept4),
                ("sendto", libc::SYS_sendto),
                ("sendmsg", libc::SYS_sendmsg),
                ("sendmmsg", libc::SYS_sendmmsg),
                // io_uring has its own socket and connect operations, which go around the calls above.
                ("io_uring_setup", libc::SYS_io_uring_setup),
                ("io_uring_enter", libc::SYS_io_uring_enter),
                ("io_uring_register", libc::SYS_io_uring_register),
            ];
            let rules = rules(OWN_PID).expect("the rules are built");
            for (name, number) in expected {
                assert!(DENIED_SYSCALLS.contains(&name), "{name} is not in DENIED_SYSCALLS");
                assert_eq!(syscall_number(name), Some(number), "{name}");
                assert!(rules.get(&number).is_some_and(Vec::is_empty), "{name} has no rule with no condition");
            }
            // The twin: a call that the worker needs has no rule.
            assert!(!rules.contains_key(&libc::SYS_read));
            assert!(!rules.contains_key(&libc::SYS_write));
            assert_eq!(i32::try_from(DENY_ERRNO), Ok(libc::EPERM));
            // The program compiles for this architecture.
            assert!(!program(OWN_PID).expect("the program is built").is_empty());
        }

        // CV1 (B10): each name of the lists has a number on this architecture and a rule: no name is left out of the
        // filter. A name with no number is an error (the worker stops with exit 3), never a filter with a hole. The
        // lists of ruling 5, ruling 22 and its fix round 1 are written again here, so that a name that leaves a list
        // fails this test.
        #[test]
        fn each_denied_call_has_a_number() {
            use std::collections::BTreeSet;
            let always: BTreeSet<&str> = [
                // The network (ruling 5).
                "socket",
                "socketpair",
                "connect",
                "bind",
                "listen",
                "accept",
                "accept4",
                "sendto",
                "sendmsg",
                "sendmmsg",
                "io_uring_setup",
                "io_uring_enter",
                "io_uring_register",
                // Ruling 22 (a).
                "tkill",
                "pidfd_open",
                "pidfd_send_signal",
                "pidfd_getfd",
                // Ruling 22 (b).
                "ptrace",
                "process_vm_readv",
                "process_vm_writev",
                "process_madvise",
                "kcmp",
                // Ruling 22 (c).
                "bpf",
                "perf_event_open",
                "userfaultfd",
                "keyctl",
                "add_key",
                "request_key",
                "kexec_load",
                "kexec_file_load",
                "init_module",
                "finit_module",
                "delete_module",
                "mount",
                "umount2",
                "pivot_root",
                "chroot",
                "setns",
                "unshare",
                "open_tree",
                "move_mount",
                "fsopen",
                "fsconfig",
                "fsmount",
                "fspick",
                "mount_setattr",
                "swapon",
                "swapoff",
                "reboot",
                "acct",
                "quotactl",
                "syslog",
                "settimeofday",
                "clock_settime",
                "clock_adjtime",
                "adjtimex",
                "personality",
                "name_to_handle_at",
                "open_by_handle_at",
                "fanotify_init",
                "vhangup",
                #[cfg(target_arch = "x86_64")]
                "iopl",
                #[cfg(target_arch = "x86_64")]
                "ioperm",
            ]
            .into_iter()
            .collect();
            let listed: BTreeSet<&str> = DENIED_SYSCALLS.iter().copied().collect();
            assert_eq!(listed, always, "DENIED_SYSCALLS is not the set of rulings 5 and 22");
            let other_pids: BTreeSet<&str> = DENIED_FOR_OTHER_PIDS.iter().copied().collect();
            let expected: BTreeSet<&str> = ["kill", "tgkill", "rt_sigqueueinfo", "rt_tgsigqueueinfo"].into_iter().collect();
            assert_eq!(other_pids, expected, "DENIED_FOR_OTHER_PIDS is not the set of ruling 22 (a)");
            let with_arguments: BTreeSet<&str> = DENIED_WITH_ARGUMENTS.iter().map(|(name, _)| *name).collect();
            let expected: BTreeSet<&str> = [
                "fcntl",
                "prlimit64",
                "sched_setaffinity",
                "sched_setscheduler",
                "sched_setparam",
                "sched_setattr",
                "setpriority",
                "ioprio_set",
            ]
            .into_iter()
            .collect();
            assert_eq!(with_arguments, expected, "DENIED_WITH_ARGUMENTS is not the set of fix round 1");
            let rules = rules(OWN_PID).expect("the rules are built");
            for name in DENIED_SYSCALLS {
                let number = syscall_number(name).unwrap_or_else(|| panic!("{name} has no number"));
                assert!(rules.get(&number).is_some_and(Vec::is_empty), "{name} is not refused always");
            }
            for name in DENIED_FOR_OTHER_PIDS {
                let number = syscall_number(name).unwrap_or_else(|| panic!("{name} has no number"));
                assert_eq!(rules.get(&number).map(Vec::len), Some(1), "{name} has no rule with a condition");
                assert!(!DENIED_SYSCALLS.contains(name), "{name} is in both lists");
            }
            assert!(!DENIED_WITH_ARGUMENTS.is_empty());
            for (name, alternatives) in DENIED_WITH_ARGUMENTS {
                let number = syscall_number(name).unwrap_or_else(|| panic!("{name} has no number"));
                assert!(!alternatives.is_empty(), "{name} has no rule");
                assert_eq!(rules.get(&number).map(Vec::len), Some(alternatives.len()), "{name} does not have its rules");
            }
            let names: std::collections::BTreeSet<&str> = DENIED_SYSCALLS
                .iter()
                .chain(DENIED_FOR_OTHER_PIDS)
                .copied()
                .chain(DENIED_WITH_ARGUMENTS.iter().map(|(name, _)| *name))
                .collect();
            let listed = DENIED_SYSCALLS.len() + DENIED_FOR_OTHER_PIDS.len() + DENIED_WITH_ARGUMENTS.len();
            assert_eq!(names.len(), listed, "a name is on a list two times");
            assert_eq!(rules.len(), names.len(), "each name has its own number");
            // The x86-64 port-access calls are on the list there.
            if cfg!(target_arch = "x86_64") {
                assert!(DENIED_SYSCALLS.contains(&"iopl") && DENIED_SYSCALLS.contains(&"ioperm"));
            }
            // The numbers of the table are the ones of the kernel headers that `libc` has.
            assert_eq!(i32::try_from(F_SETOWN), Ok(libc::F_SETOWN));
            assert_eq!((PRIO_PROCESS, libc::PRIO_PROCESS), (0, 0), "PRIO_PROCESS is 0 in the kernel headers");
            // The refusal: a name with no number stops the build of the filter, in each list.
            let unknown = rules_of(&["socket", "no_such_call"], &[], &[], OWN_PID);
            assert!(matches!(unknown, Err(SandboxError::UnknownSyscall("no_such_call"))), "{unknown:?}");
            let unknown = rules_of(&[], &["kill", "no_such_call"], &[], OWN_PID);
            assert!(matches!(unknown, Err(SandboxError::UnknownSyscall("no_such_call"))), "{unknown:?}");
            let unknown = rules_of(&[], &[], &[("no_such_call", &[&[ArgTest::Is(1, 8)]])], OWN_PID);
            assert!(matches!(unknown, Err(SandboxError::UnknownSyscall("no_such_call"))), "{unknown:?}");
            // A name in two lists would let one rule replace another: refused too. So is a call with no rule, or a rule
            // with no test (it would refuse each form of the call, or none).
            assert!(matches!(rules_of(&["kill"], &["kill"], &[], OWN_PID), Err(SandboxError::Filter(_))));
            assert!(matches!(rules_of(&["fcntl"], &[], &[("fcntl", &[&[ArgTest::Is(1, 8)]])], OWN_PID), Err(SandboxError::Filter(_))));
            assert!(rules_of(&[], &[], &[("fcntl", &[])], OWN_PID).is_err());
            assert!(rules_of(&[], &[], &[("fcntl", &[&[]])], OWN_PID).is_err());
            // The twin: the same names with numbers build.
            let built = rules_of(&["socket"], &["kill"], &[("fcntl", &[&[ArgTest::Is(1, 8)]])], OWN_PID);
            assert!(built.is_ok_and(|rules| rules.len() == 3));
        }

        /// The value that the filter returns for one call with the first argument `arg0` (the others 0).
        fn verdict(program: &[seccompiler::sock_filter], nr: u32, arch: u32, arg0: u64) -> u32 {
            verdict_of(program, nr, arch, [arg0, 0])
        }

        /// The value that the filter returns for one call with the first two arguments `args`, found by running the
        /// program as the kernel does. The program of this crate has only these instructions (rules with no condition,
        /// and conditions on the first two arguments).
        fn verdict_of(program: &[seccompiler::sock_filter], nr: u32, arch: u32, args: [u64; 2]) -> u32 {
            const BPF_JEQ_K: u16 = 0x15;
            const BPF_JGT_K: u16 = 0x25;
            const BPF_JA: u16 = 0x05;
            let half = |arg: u64, high: bool| {
                let value = if high { arg >> 32 } else { arg & 0xFFFF_FFFF };
                u32::try_from(value).expect("a half fits")
            };
            let (mut accumulator, mut counter) = (0u32, 0usize);
            loop {
                let step = &program[counter];
                counter += 1;
                match step.code {
                    // `seccomp_data`: the number is at 0, the arch at 4, `args[0]` at 16 and 20 (low and high half),
                    // `args[1]` at 24 and 28; no rule reads another field.
                    BPF_LD_W_ABS => {
                        accumulator = match step.k {
                            0 => nr,
                            4 => arch,
                            16 => half(args[0], false),
                            20 => half(args[0], true),
                            24 => half(args[1], false),
                            28 => half(args[1], true),
                            other => panic!("the program reads the field at offset {other}, which the test does not know"),
                        };
                    }
                    BPF_JEQ_K | BPF_JGT_K | BPF_JGE_K => {
                        let hit = match step.code {
                            BPF_JEQ_K => accumulator == step.k,
                            BPF_JGT_K => accumulator > step.k,
                            _ => accumulator >= step.k,
                        };
                        counter += usize::from(if hit { step.jt } else { step.jf });
                    }
                    BPF_JA => counter += step.k as usize,
                    BPF_RET_K => return step.k,
                    other => panic!("the test does not know the instruction {other:#x}"),
                }
            }
        }

        fn number(syscall: i64) -> u32 {
            u32::try_from(syscall).expect("a system call number is small and positive")
        }

        /// The audit value of the arch of this build.
        fn this_arch() -> u32 {
            match std::env::consts::ARCH {
                "x86_64" => 0xC000_003E,
                "aarch64" => 0xC000_00B7,
                other => panic!("no audit value for {other}"),
            }
        }

        // N2, the built actions: a swap of the actions, a wrong error, or a hole for one number fails here.
        #[test]
        fn the_built_program_refuses_with_eperm_and_allows_the_rest() {
            let program = program(OWN_PID).expect("the program is built");
            let arch = this_arch();
            let numbers: Vec<u32> = DENIED_SYSCALLS.iter().map(|name| number(syscall_number(name).expect("a known name"))).collect();
            assert!(!numbers.is_empty());
            for nr in [libc::SYS_io_uring_setup, libc::SYS_io_uring_enter, libc::SYS_io_uring_register] {
                assert!(numbers.contains(&number(nr)), "io_uring number {nr} is not refused");
            }
            for nr in &numbers {
                assert_eq!(verdict(&program, *nr, arch, 0), REFUSED, "number {nr}");
            }
            // The twin: calls that the worker needs pass.
            for nr in [libc::SYS_read, libc::SYS_write, libc::SYS_openat, libc::SYS_getpid, libc::SYS_exit_group] {
                assert_eq!(verdict(&program, number(nr), arch, 0), libc::SECCOMP_RET_ALLOW, "number {nr}");
            }
            // A process of another arch is killed, not allowed.
            assert_eq!(verdict(&program, numbers[0], 0, 0), libc::SECCOMP_RET_KILL_PROCESS);
        }

        // CV2: the new calls of ruling 22 are refused; a signal to the own pid passes and a signal to another pid is
        // refused; the calls that a conversion needs pass.
        #[test]
        fn the_program_refuses_the_new_calls() {
            let program = program(OWN_PID).expect("the program is built");
            let arch = this_arch();
            let own = u64::from(OWN_PID);
            for nr in [
                libc::SYS_ptrace,
                libc::SYS_bpf,
                libc::SYS_perf_event_open,
                libc::SYS_mount,
                libc::SYS_tkill,
                libc::SYS_pidfd_send_signal,
                libc::SYS_process_vm_readv,
            ] {
                // Whatever the first argument is: also the own pid.
                assert_eq!(verdict(&program, number(nr), arch, 7), REFUSED, "number {nr}");
                assert_eq!(verdict(&program, number(nr), arch, own), REFUSED, "number {nr} with the own pid");
            }
            // The process group of the own pid is the negative pid (an `int`).
            let own_group = u64::from(OWN_PID.wrapping_neg());
            for nr in [libc::SYS_kill, libc::SYS_tgkill, libc::SYS_rt_sigqueueinfo, libc::SYS_rt_tgsigqueueinfo] {
                assert_eq!(verdict(&program, number(nr), arch, own), libc::SECCOMP_RET_ALLOW, "number {nr} to the own pid");
                // Another pid, the own process group (0), each process (-1 as an `int`), and the group of the own pid.
                for other in [1, own + 1, 0, u64::from(u32::MAX), own_group] {
                    assert_eq!(verdict(&program, number(nr), arch, other), REFUSED, "number {nr} to {other}");
                }
            }
            // The twin: the calls that a conversion needs pass.
            for nr in [
                libc::SYS_read,
                libc::SYS_write,
                libc::SYS_openat,
                libc::SYS_getpid,
                libc::SYS_exit_group,
                libc::SYS_futex,
                libc::SYS_mmap,
                libc::SYS_clone3,
            ] {
                assert_eq!(verdict(&program, number(nr), arch, 7), libc::SECCOMP_RET_ALLOW, "number {nr}");
            }
        }

        // CV2, fix round 1: `fcntl` refuses the commands that make the kernel send a signal and passes the others; the
        // limits, the priority and the CPU set of another process are refused, of the caller (0) and the own pid not.
        #[test]
        fn the_program_refuses_the_changes_of_another_process() {
            let program = program(OWN_PID).expect("the program is built");
            let arch = this_arch();
            let own = u64::from(OWN_PID);
            let allow = libc::SECCOMP_RET_ALLOW;
            let fcntl = number(libc::SYS_fcntl);
            for command in [libc::F_SETOWN, 10, 15] {
                let command = u64::try_from(command).expect("a command is positive");
                assert_eq!(verdict_of(&program, fcntl, arch, [3, command]), REFUSED, "fcntl {command}");
            }
            // The twin: the commands that a conversion uses pass.
            for command in [libc::F_GETFL, libc::F_SETFL, libc::F_GETFD, libc::F_SETFD, libc::F_DUPFD_CLOEXEC, libc::F_GETOWN] {
                let command = u64::try_from(command).expect("a command is positive");
                assert_eq!(verdict_of(&program, fcntl, arch, [3, command]), allow, "fcntl {command}");
            }
            for nr in [
                libc::SYS_prlimit64,
                libc::SYS_sched_setaffinity,
                libc::SYS_sched_setscheduler,
                libc::SYS_sched_setparam,
                libc::SYS_sched_setattr,
            ] {
                assert_eq!(verdict_of(&program, number(nr), arch, [0, 7]), allow, "number {nr} of the caller");
                assert_eq!(verdict_of(&program, number(nr), arch, [own, 7]), allow, "number {nr} of the own pid");
                for other in [1, own + 1, u64::from(u32::MAX)] {
                    assert_eq!(verdict_of(&program, number(nr), arch, [other, 0]), REFUSED, "number {nr} of {other}");
                }
            }
            let processes = [(libc::SYS_setpriority, u64::from(PRIO_PROCESS)), (libc::SYS_ioprio_set, u64::from(IOPRIO_WHO_PROCESS))];
            for (nr, process) in processes {
                assert_eq!(verdict_of(&program, number(nr), arch, [process, 0]), allow, "number {nr} of the caller");
                assert_eq!(verdict_of(&program, number(nr), arch, [process, own]), allow, "number {nr} of the own pid");
                assert_eq!(verdict_of(&program, number(nr), arch, [process, own + 1]), REFUSED, "number {nr} of another pid");
                // A group or a user is refused, also with the target 0 or the own pid.
                for which in [process + 1, process + 2] {
                    for who in [0, own] {
                        assert_eq!(verdict_of(&program, number(nr), arch, [which, who]), REFUSED, "number {nr} which {which}");
                    }
                }
            }
        }

        // The x32 ABI keeps the arch of x86-64; its numbers have a bit set, and its `sendmsg` is 518 with the bit.
        #[cfg(target_arch = "x86_64")]
        #[test]
        fn the_x32_numbers_are_refused() {
            let program = program(OWN_PID).expect("the program is built");
            let arch = 0xC000_003E;
            for name in DENIED_SYSCALLS.iter().chain(DENIED_FOR_OTHER_PIDS) {
                let nr = number(syscall_number(name).expect("a known name"));
                assert_eq!(verdict(&program, nr | X32_SYSCALL_BIT, arch, u64::from(OWN_PID)), REFUSED, "{name}");
            }
            for nr in [X32_SYSCALL_BIT, X32_SYSCALL_BIT | 518, X32_SYSCALL_BIT | 0x1ff, u32::MAX] {
                assert_eq!(verdict(&program, nr, arch, 0), REFUSED, "number {nr:#x}");
            }
            // The twin: the number just under the bit is a plain x86-64 call.
            assert_eq!(verdict(&program, number(libc::SYS_read), arch, 0), libc::SECCOMP_RET_ALLOW);
            assert_eq!(verdict(&program, X32_SYSCALL_BIT - 1, arch, 0), libc::SECCOMP_RET_ALLOW);
        }
    }
}
