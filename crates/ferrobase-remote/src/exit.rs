//! The exit codes of `ferrobase remote` (spec 2c, "Exit codes"). Code 3 keeps the meaning that it has in the other
//! commands: a decision flag is needed.

/// The exit code of a remote command. An agent that needs more detail reads `error.code`.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exit {
    /// Success.
    Success = 0,
    /// A failure with no other class.
    Failure = 1,
    /// A usage error.
    Usage = 2,
    /// The command needs a decision, such as `--yes`.
    Decision = 3,
    /// Not signed in, or the credential ended.
    SignIn = 4,
    /// Not allowed, or a scope is missing.
    NotAllowed = 5,
    /// Not found.
    NotFound = 6,
    /// Refused: not valid, a conflict, or `reject` of server code.
    Refused = 7,
    /// Not available: network, limit, or server error. Try again later.
    Unavailable = 8,
    /// The result is not known: the connection ended after the request was sent.
    Unknown = 9,
}

impl Exit {
    /// The exit code of an HTTP error status: 401 sign-in, 403 not allowed, 404 not found, 400, 409, 412, 413 and 422
    /// refused, 429 and each 5xx not available, each other status a failure.
    #[must_use]
    pub fn of_status(status: u16) -> Exit {
        match status {
            401 => Exit::SignIn,
            403 => Exit::NotAllowed,
            404 => Exit::NotFound,
            400 | 409 | 412 | 413 | 422 => Exit::Refused,
            429 | 500..=599 => Exit::Unavailable,
            _ => Exit::Failure,
        }
    }

    /// The number that the process gives back.
    #[must_use]
    pub fn code(self) -> u8 {
        self as u8
    }
}
