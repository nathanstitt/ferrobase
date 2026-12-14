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
    /// The root of a local target is a link, is owned by another user, or can be written by the group or others.
    #[error("the target directory is not private to this user")]
    UnsafeTarget,
    /// A work file did not have the hash or the length that its manifest entry names.
    #[error("a work file changed before it was stored")]
    FileChanged,
    /// Another process holds the lock of the target.
    #[error("another backup holds the target")]
    Running,
    /// A manifest has a fault. The text of the input is never kept.
    #[error("the manifest of the set is not valid")]
    BadManifest,
    /// A name of a set file, a part, a place or a hash has a form that is not permitted.
    #[error("a name has a form that is not permitted")]
    BadName,
    /// The files store has no blob of a hash that the copy names.
    #[error("the files store has no blob {hash12}")]
    BlobMissing {
        /// The first 12 characters of the hash.
        hash12: String,
    },
    /// The bytes of a blob do not have its hash.
    #[error("the blob {hash12} does not have its hash")]
    BlobCorrupt {
        /// The first 12 characters of the hash.
        hash12: String,
    },
    /// A backup part could not write its file.
    #[error("the backup part {name} failed")]
    PartFailed {
        /// The name of the part.
        name: String,
    },
    /// The files store failed. Only the kind is kept.
    #[error("the files store failed: {0:?}")]
    Store(std::io::ErrorKind),
    /// An S3 request failed. The code is the fixed code of the `S3Error` (`timeout`, `connect`, `status`, `no_credentials`,
    /// `not_found`, `bad_answer`, `busy`, `client`, `body`); no text of S3 is kept.
    #[error("the S3 service failed: {code}{}", status_text(*status))]
    S3 {
        /// The fixed code.
        code: &'static str,
        /// The HTTP status, for the code `status`.
        status: Option<u16>,
    },
    /// A database exists in the data directory, and the restore was not told to move it aside.
    #[error("a database exists in the data directory: give --replace to move it aside")]
    Exists,
    /// A set has a part that no registered backup part can take.
    #[error("the set has the part {name}, and no registered backup part takes it")]
    PartMissing {
        /// The name of the part (a form that passed its check).
        name: String,
    },
    /// A place of the data directory that the restore needs is a link, is not a directory or a file as it must be, is on
    /// another device than the data directory, or belongs to another user.
    #[error("`{place}` is a link, is on another device, is not private, or has a form that the restore refuses")]
    UnsafeData {
        /// The place (a path of the data directory, as the restore found it).
        place: String,
    },
    /// A restore of another set, or with another `--replace` flag, was cut in the middle of its switch: only the same
    /// restore may run again, to finish it.
    #[error(
        "a restore of the set {set} was cut in the middle of its switch: run the same restore again (`{}`)",
        ferrobase_data::restore_marker::rerun_command(set, *replace, *pre_migration)
    )]
    CutRestore {
        /// The set of the marker.
        set: String,
        /// Whether the cut restore had `--replace`.
        replace: bool,
        /// Whether the cut restore had `--from pre-migration`.
        pre_migration: bool,
    },
    /// A task of the backup stopped on a fault of its own (a panic). The cause is in the log of the panic.
    #[error("a backup task stopped on an internal fault")]
    Internal,
    /// The target holds the sets of another deployment (another backup owner id).
    #[error(
        "this backup target belongs to another deployment; use another dir or prefix (to take it over, remove its `owner` file or object only if it really is yours)"
    )]
    OtherOwner,
    /// The owner record of an encrypted target was sealed with another backup key.
    #[error("this target was sealed with another backup key; use the old key or a new prefix")]
    OtherKey,
    /// An encrypted target needs a backup key, and the set has none.
    #[error("an encrypted target needs the backup key (FERROBASE_BACKUP_KEY)")]
    NoKey,
}

fn status_text(status: Option<u16>) -> String {
    status.map(|status| format!(" (status {status})")).unwrap_or_default()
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
            BackupError::UnsafeTarget => "unsafe_target",
            BackupError::FileChanged => "file_changed",
            BackupError::Running => "running",
            BackupError::BadManifest => "bad_manifest",
            BackupError::BadName => "bad_name",
            BackupError::BlobMissing { .. } => "blob_missing",
            BackupError::BlobCorrupt { .. } => "blob_corrupt",
            BackupError::PartFailed { .. } => "part_failed",
            BackupError::Store(_) => "store",
            BackupError::S3 { .. } => "s3",
            BackupError::NoKey => "no_key",
            BackupError::OtherOwner => "other_owner",
            BackupError::OtherKey => "other_key",
            BackupError::Exists => "exists",
            BackupError::PartMissing { .. } => "part_missing",
            BackupError::UnsafeData { .. } => "unsafe_data",
            BackupError::CutRestore { .. } => "cut_restore",
            BackupError::Internal => "internal",
        }
    }
}

impl From<std::io::Error> for BackupError {
    fn from(error: std::io::Error) -> BackupError {
        BackupError::Io(error.kind())
    }
}
