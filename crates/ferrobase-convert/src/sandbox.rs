//! The network filter of the worker (ruling 5). On Linux a seccomp filter makes each network system call fail with
//! `EPERM`; the filter lets every other call pass, so the worker works on each libc. On another system the filter does
//! not exist and [`deny_network`] does nothing (ruling 6): the deployment target is Linux.
use thiserror::Error;

/// The system calls that the filter refuses with `EPERM`.
pub const DENIED_SYSCALLS: &[&str] =
    &["socket", "socketpair", "connect", "bind", "listen", "accept", "accept4", "sendto", "sendmsg", "sendmmsg"];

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
        BpfProgram::try_from(filter).map_err(|error| filter_error(&error))
    }

    // N2: the names, the numbers and the error. The tables are Linux tables, so the test runs on Linux only.
    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn each_denied_syscall_is_in_the_filter() {
            // Written again here, so that a name that leaves `DENIED_SYSCALLS` fails this test.
            let expected: [(&str, i64); 10] = [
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
    }
}
