//! The network filter of the worker (ruling 5). On Linux a seccomp filter makes each network system call fail with
//! `EPERM`; the filter lets every other call pass, so the worker works on each libc. On another system the filter does
//! not exist and [`deny_network`] does nothing (ruling 6): the deployment target is Linux.
use thiserror::Error;

/// The system calls that the filter refuses with `EPERM`. The three io_uring calls are on the list because an io_uring
/// ring has its own socket and connect operations (`IORING_OP_SOCKET`, `IORING_OP_CONNECT`), which do not go through
/// the `socket` and `connect` calls.
pub const DENIED_SYSCALLS: &[&str] = &[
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
];

/// Why the filter was not installed.
#[derive(Debug, Error)]
pub enum SandboxError {
    /// A name of `DENIED_SYSCALLS` has no number on this architecture.
    #[error("the system call {0:?} has no number on this architecture")]
    UnknownSyscall(&'static str),
    /// The filter does not exist for this architecture, or the kernel refused it.
    #[error("the network filter was refused: {0}")]
    Filter(String),
}

/// Install the filter on each thread of the process (ruling 5), so that a thread that exists already is covered too.
/// `seccompiler` sets `no_new_privs` first, so the install needs no privilege (fact B4). An error ends the worker with
/// exit code 3 before it reads a request.
///
/// # Errors
///
/// A name with no number on this architecture, an architecture that `seccompiler` does not know, or a kernel that
/// refuses the filter.
#[cfg(target_os = "linux")]
pub fn deny_network() -> Result<(), SandboxError> {
    let program = linux::program()?;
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
    use super::{DENIED_SYSCALLS, SandboxError};
    use seccompiler::{BpfProgram, SeccompAction, SeccompFilter, SeccompRule, TargetArch};
    use std::collections::BTreeMap;

    /// The error that a denied call returns: `EPERM`, which the unit test compares with `libc::EPERM`.
    pub(super) const DENY_ERRNO: u32 = 1;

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
            _ => return None,
        })
    }

    /// One rule with no condition for each denied call: the call is refused whatever its arguments are.
    pub(super) fn rules() -> Result<BTreeMap<i64, Vec<SeccompRule>>, SandboxError> {
        let mut rules = BTreeMap::new();
        for name in DENIED_SYSCALLS {
            let number = syscall_number(name).ok_or(SandboxError::UnknownSyscall(name))?;
            rules.insert(number, Vec::new());
        }
        Ok(rules)
    }

    pub(super) fn program() -> Result<BpfProgram, SandboxError> {
        let filter_error = |error: &dyn std::fmt::Display| SandboxError::Filter(error.to_string());
        let arch = TargetArch::try_from(std::env::consts::ARCH).map_err(|error| filter_error(&error))?;
        // A call that no rule names is allowed; a call that a rule names gets `EPERM`.
        let filter = SeccompFilter::new(rules()?, SeccompAction::Allow, SeccompAction::Errno(DENY_ERRNO), arch)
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

    // N2: the names, the numbers and the error. The tables are Linux tables, so the test runs on Linux only.
    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn each_denied_syscall_is_in_the_filter() {
            // Written again here, so that a name that leaves `DENIED_SYSCALLS` fails this test.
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
            assert_eq!(DENIED_SYSCALLS.len(), expected.len());
            let rules = rules().expect("the rules are built");
            assert_eq!(rules.len(), expected.len());
            for (name, number) in expected {
                assert!(DENIED_SYSCALLS.contains(&name), "{name} is not in DENIED_SYSCALLS");
                assert_eq!(syscall_number(name), Some(number), "{name}");
                assert!(rules.contains_key(&number), "{name} has no rule");
            }
            // The twin: a call that the worker needs has no rule.
            assert!(!rules.contains_key(&libc::SYS_read));
            assert!(!rules.contains_key(&libc::SYS_write));
            assert_eq!(i32::try_from(DENY_ERRNO), Ok(libc::EPERM));
            // The program compiles for this architecture.
            assert!(!program().expect("the program is built").is_empty());
        }

        /// The value that the filter returns for one call, found by running the program as the kernel does. The
        /// program of this crate has only these instructions (a rule with no condition).
        fn verdict(program: &[seccompiler::sock_filter], nr: u32, arch: u32) -> u32 {
            const BPF_JEQ_K: u16 = 0x15;
            const BPF_JGT_K: u16 = 0x25;
            const BPF_JA: u16 = 0x05;
            let (mut accumulator, mut counter) = (0u32, 0usize);
            loop {
                let step = &program[counter];
                counter += 1;
                match step.code {
                    // `seccomp_data`: the number is at 0, the arch at 4; no rule reads another field.
                    BPF_LD_W_ABS => {
                        accumulator = match step.k {
                            0 => nr,
                            4 => arch,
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

        // N2, the built actions: a swap of the actions, a wrong error, or a hole for one number fails here.
        #[test]
        fn the_built_program_refuses_with_eperm_and_allows_the_rest() {
            let program = program().expect("the program is built");
            let arch: u32 = match std::env::consts::ARCH {
                "x86_64" => 0xC000_003E,
                "aarch64" => 0xC000_00B7,
                other => panic!("no audit value for {other}"),
            };
            let refused = libc::SECCOMP_RET_ERRNO | 1;
            let numbers: Vec<u32> = DENIED_SYSCALLS.iter().map(|name| number(syscall_number(name).expect("a known name"))).collect();
            assert!(!numbers.is_empty());
            for nr in [libc::SYS_io_uring_setup, libc::SYS_io_uring_enter, libc::SYS_io_uring_register] {
                assert!(numbers.contains(&number(nr)), "io_uring number {nr} is not refused");
            }
            for nr in &numbers {
                assert_eq!(verdict(&program, *nr, arch), refused, "number {nr}");
            }
            // The twin: calls that the worker needs pass.
            for nr in [libc::SYS_read, libc::SYS_write, libc::SYS_openat, libc::SYS_getpid, libc::SYS_exit_group] {
                assert_eq!(verdict(&program, number(nr), arch), libc::SECCOMP_RET_ALLOW, "number {nr}");
            }
            // A process of another arch is killed, not allowed.
            assert_eq!(verdict(&program, numbers[0], 0), libc::SECCOMP_RET_KILL_PROCESS);
        }

        // The x32 ABI keeps the arch of x86-64; its numbers have a bit set, and its `sendmsg` is 518 with the bit.
        #[cfg(target_arch = "x86_64")]
        #[test]
        fn the_x32_numbers_are_refused() {
            let program = program().expect("the program is built");
            let refused = libc::SECCOMP_RET_ERRNO | 1;
            let arch = 0xC000_003E;
            for name in DENIED_SYSCALLS {
                let nr = number(syscall_number(name).expect("a known name"));
                assert_eq!(verdict(&program, nr | X32_SYSCALL_BIT, arch), refused, "{name}");
            }
            for nr in [X32_SYSCALL_BIT, X32_SYSCALL_BIT | 518, X32_SYSCALL_BIT | 0x1ff, u32::MAX] {
                assert_eq!(verdict(&program, nr, arch), refused, "number {nr:#x}");
            }
            // The twin: the number just under the bit is a plain x86-64 call.
            assert_eq!(verdict(&program, number(libc::SYS_read), arch), libc::SECCOMP_RET_ALLOW);
            assert_eq!(verdict(&program, X32_SYSCALL_BIT - 1, arch), libc::SECCOMP_RET_ALLOW);
        }
    }
}
