//! The errors of a backup step.

/// Why a backup step failed. Each text is fixed; it holds at most a set id, a part name, a count, a status and the
/// first 12 characters of a hash (ruling 24 of the plan).
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum BackupError {
    /// The check value of a header is not the check value of the key.
    #[error("the backup key is not the key of this set")]
    WrongKey,
    /// A file has no header of the format, or has another version.
    #[error("an encrypted file is not in the format of a backup")]
    NotSealed,
    /// A chunk does not open, a last chunk is missing, or bytes follow the last chunk.
    #[error("an encrypted file does not open: it was changed or cut")]
    Tampered,
    /// A file is larger than its limit.
    #[error("the file is larger than its limit")]
    TooLarge,
    /// The disk failed. Only the kind is kept: the text of an OS error can hold a path.
    #[error("the disk failed: {0:?}")]
    Io(std::io::ErrorKind),
    /// The OS gave no random bytes.
    #[error("the OS gave no random bytes")]
    Random,
    /// The copy was stopped by the stop of the server.
    #[error("the copy was stopped")]
    Cancelled,
    /// The source stayed busy or locked for the whole retry budget.
    #[error("the database stayed busy")]
    Busy,
    /// The copy of the database failed `PRAGMA integrity_check`.
    #[error("the copy of the database failed its integrity check")]
    Integrity,
    /// SQLite failed. Only the extended result code is kept: the message of SQLite can hold a path.
    #[error("the database failed: code {0}")]
    Sqlite(i32),
}

impl BackupError {
    /// The fixed code of the error (`wrong_key`, `not_sealed`, `tampered`, `too_large`, `io`, `random`) for an answer and
    /// the field `code` of a log line.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            BackupError::WrongKey => "wrong_key",
            BackupError::NotSealed => "not_sealed",
            BackupError::Tampered => "tampered",
            BackupError::TooLarge => "too_large",
            BackupError::Io(_) => "io",
            BackupError::Random => "random",
            BackupError::Cancelled => "cancelled",
            BackupError::Busy => "busy",
            BackupError::Integrity => "integrity",
            BackupError::Sqlite(_) => "sqlite",
        }
    }
}

impl From<std::io::Error> for BackupError {
    fn from(error: std::io::Error) -> BackupError {
        BackupError::Io(error.kind())
    }
}
