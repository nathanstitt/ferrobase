//! The descriptors of the start of the process (plan 9-2, checklist 41, ruling R-6-D1b).
//!
//! The router and the root helper close no descriptor that they inherited: each shard closes its own inherited
//! descriptors at its start (`ferrobase_spawn::close_inherited_fds`), and the router passes it none. The router binds
//! its own sockets, so a start by socket activation would leave the activation sockets unused: `main` refuses it with
//! [`refuse_socket_activation`].
use std::ffi::OsStr;

/// The start of the process was a socket activation, which the router does not support.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("socket activation is not supported: the router binds its own sockets")]
pub struct SocketActivation;

/// Refuses a socket activation: `listen_pid` (the value of `LISTEN_PID`) names `own_pid`.
///
/// An absent value, another pid or a value that does not parse is no activation of this process (`sd_listen_fds`
/// also ignores them).
///
/// # Errors
///
/// [`SocketActivation`] when `listen_pid` parses to `own_pid`.
pub fn refuse_socket_activation(listen_pid: Option<&OsStr>, own_pid: u32) -> Result<(), SocketActivation> {
    let pid = listen_pid.and_then(OsStr::to_str).and_then(|text| text.parse::<u32>().ok());
    if pid == Some(own_pid) { Err(SocketActivation) } else { Ok(()) }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    use super::{SocketActivation, refuse_socket_activation};

    #[test]
    fn no_listen_pid_starts() {
        assert_eq!(refuse_socket_activation(None, 4242), Ok(()));
    }

    #[test]
    fn the_listen_pid_of_another_process_starts() {
        assert_eq!(refuse_socket_activation(Some(OsStr::new("4243")), 4242), Ok(()));
    }

    #[test]
    fn the_own_listen_pid_is_refused() {
        assert_eq!(refuse_socket_activation(Some(OsStr::new("4242")), 4242), Err(SocketActivation));
        assert_eq!(SocketActivation.to_string(), "socket activation is not supported: the router binds its own sockets");
    }

    #[test]
    fn a_listen_pid_that_does_not_parse_starts() {
        for value in ["", "abc", "4242x", "-4242", " 4242"] {
            assert_eq!(refuse_socket_activation(Some(OsStr::new(value)), 4242), Ok(()), "{value:?}");
        }
    }
}
