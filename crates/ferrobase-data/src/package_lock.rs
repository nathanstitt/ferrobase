//! The lockfile of the npm packages (plan 4g, ruling 15): the table `_package_lock`. **\[hard\]**
//!
//! The columns `dependencies` and `peers` hold edge JSON that this module stores and compares as text, byte for byte,
//! and never parses. The columns `os`, `cpu` and `libc` hold the platform lists of the version as JSON arrays of
//! strings, so a reused row is checked against the platform with no fetch. The column `git` holds the identity text of
//! a row from git, `''` for a row from the registry; the primary key is `(name, version, git)`.
use std::{collections::BTreeMap, fmt};

use rusqlite::{Connection, params};

/// The table of the lockfile.
pub const PACKAGE_LOCK_DDL: &str = "CREATE TABLE IF NOT EXISTS _package_lock (name TEXT NOT NULL, version TEXT NOT NULL, \
  integrity TEXT NOT NULL, resolved TEXT NOT NULL, package TEXT, dependencies TEXT NOT NULL, peers TEXT NOT NULL, \
  optional INTEGER NOT NULL CHECK (optional IN (0, 1)), os TEXT NOT NULL, cpu TEXT NOT NULL, libc TEXT NOT NULL, \
  git TEXT NOT NULL DEFAULT '', PRIMARY KEY (name, version, git)) STRICT";

/// The most parts of the repo path of an identity (a gitlab group path: 20 groups and the repo). The one copy of these
/// limits: the spec grammar of the packages crate reads them.
pub const MAX_REPO_PARTS: usize = 21;
/// The longest part of a repo path, in bytes.
const MAX_REPO_PART_BYTES: usize = 100;
/// The most parts of the subdirectory of an identity.
pub const MAX_SUBDIR_PARTS: usize = 64;
/// The longest subdirectory of an identity, in bytes.
pub const MAX_SUBDIR_BYTES: usize = 1024;
/// The text between the SHA and the subdirectory of an identity.
const PATH_MARK: &str = "::path:";

/// True for a part of a repo path (owner, group or repo): 1 to 100 bytes of `[A-Za-z0-9._-]`, not `.` or `..`. The one
/// copy of this rule: the spec grammar of the packages crate calls it.
#[must_use]
pub fn is_repo_part(part: &str) -> bool {
    (1..=MAX_REPO_PART_BYTES).contains(&part.len())
        && part != "."
        && part != ".."
        && part.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
}

/// True for a part of a subdirectory: `[A-Za-z0-9._@+-]`, not empty, not `.` or `..`. The one copy of this rule.
#[must_use]
pub fn is_subdir_part(part: &str) -> bool {
    !part.is_empty() && part != "." && part != ".." && part.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"._@+-".contains(&byte))
}

/// The durable identity of a git row (the `git` column): the host (with its port), the repo path, the commit and the
/// subdirectory. Its text is `<host>[:<port>]/<repo>#<sha40>[::path:<p>]`, one text for each identity, so the text is a
/// key. It checks the text form only; the packages crate builds it from parts that its spec grammar checked.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GitIdentity {
    host: String,
    repo: String,
    path: Option<String>,
    sha: String,
}

impl GitIdentity {
    /// The identity of the parts: `host` is `<host>[:<port>]`, `repo` the parts joined by `/`, `path` the subdirectory
    /// parts joined by `/`, `sha` 40 lower-case hex.
    ///
    /// # Errors
    /// The reason for a part that is not of the grammar.
    pub fn new(host: &str, repo: &str, path: Option<&str>, sha: &str) -> Result<GitIdentity, String> {
        check_host(host)?;
        let parts: Vec<&str> = repo.split('/').collect();
        if !(2..=MAX_REPO_PARTS).contains(&parts.len()) {
            return Err(format!("a repo path has 2 to {MAX_REPO_PARTS} parts"));
        }
        if !parts.iter().all(|part| is_repo_part(part)) {
            return Err(format!("a part of a repo path is 1 to {MAX_REPO_PART_BYTES} bytes of [A-Za-z0-9._-], not . or .."));
        }
        if sha.len() != 40 || !sha.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)) {
            return Err("a commit is 40 lower-case hex".to_string());
        }
        if let Some(path) = path {
            let parts: Vec<&str> = path.split('/').collect();
            if path.len() > MAX_SUBDIR_BYTES || parts.len() > MAX_SUBDIR_PARTS {
                return Err(format!("a subdirectory has at most {MAX_SUBDIR_PARTS} parts and {MAX_SUBDIR_BYTES} bytes"));
            }
            if !parts.iter().all(|part| is_subdir_part(part)) {
                return Err("a part of a subdirectory is [A-Za-z0-9._@+-], not empty, not . or ..".to_string());
            }
        }
        Ok(GitIdentity { host: host.to_owned(), repo: repo.to_owned(), path: path.map(str::to_owned), sha: sha.to_owned() })
    }

    /// The identity of its text.
    ///
    /// # Errors
    /// The reason for a text that is not of the grammar.
    pub fn parse(text: &str) -> Result<GitIdentity, String> {
        let (location, rest) = text.split_once('#').ok_or("an identity has no #")?;
        let (sha, path) = match rest.split_once(PATH_MARK) {
            Some((sha, path)) => (sha, Some(path)),
            None => (rest, None),
        };
        let (host, repo) = location.split_once('/').ok_or("an identity has no repo path")?;
        GitIdentity::new(host, repo, path, sha)
    }

    /// The text of the identity (the `git` column).
    #[must_use]
    pub fn text(&self) -> String {
        let path = self.path.as_deref().map_or_default(|path| format!("{PATH_MARK}{path}"));
        format!("{}/{}#{}{path}", self.host, self.repo, self.sha)
    }

    /// `<host>[:<port>]`.
    #[must_use]
    pub fn host(&self) -> &str {
        &self.host
    }

    /// The repo path: its parts joined by `/`.
    #[must_use]
    pub fn repo(&self) -> &str {
        &self.repo
    }

    /// The subdirectory, or `None` for the root of the repo.
    #[must_use]
    pub fn path(&self) -> Option<&str> {
        self.path.as_deref()
    }

    /// The commit: 40 lower-case hex.
    #[must_use]
    pub fn sha(&self) -> &str {
        &self.sha
    }
}

impl fmt::Debug for GitIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text())
    }
}

/// `<host>[:<port>]`: a host of `[a-z0-9.-]+` or `[<ipv6>]` in its one canonical form, and a port 1-65535 with no
/// leading zero, so that one host has one text.
fn check_host(text: &str) -> Result<(), String> {
    let port = if let Some(inner) = text.strip_prefix('[') {
        let (address, rest) = inner.split_once(']').ok_or("an IPv6 host has no ]")?;
        let canonical = address.parse::<std::net::Ipv6Addr>().map_err(|_| "an IPv6 host is not an address")?.to_string();
        if canonical != address {
            return Err("an IPv6 host is not in its canonical form".to_string());
        }
        match rest {
            "" => None,
            rest => Some(rest.strip_prefix(':').ok_or("an IPv6 host is followed by other than a port")?),
        }
    } else {
        let (host, port) = match text.split_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (text, None),
        };
        if host.is_empty() || !host.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || b".-".contains(&byte)) {
            return Err("a host is [a-z0-9.-]+ or [<ipv6>]".to_string());
        }
        // `h.` names the host `h` in DNS, but an origin compare sees two hosts: one host has one text.
        if host.split('.').any(str::is_empty) {
            return Err("a host has no empty label and no '.' at the end".to_string());
        }
        port
    };
    if let Some(port) = port {
        let number = port.parse::<u16>().ok().filter(|number| *number != 0 && number.to_string() == port);
        if number.is_none() {
            return Err("a port is 1 to 65535, with no leading zero".to_string());
        }
    }
    Ok(())
}

/// A platform list as its column text: a JSON array of strings.
fn list_text(list: &[String]) -> rusqlite::Result<String> {
    serde_json::to_string(list).map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))
}

/// The platform list of a column.
fn list_of(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<Vec<String>> {
    let text: String = row.get(index)?;
    ferrobase_json::from_str(&text)
        .map_err(|error| rusqlite::Error::FromSqlConversionFailure(index, rusqlite::types::Type::Text, Box::new(error)))
}

/// One row of the lockfile. `resolved` is never printed: a URL query can hold a short-lived secret.
#[derive(Clone, PartialEq, Eq)]
pub struct LockRow {
    /// The npm name of the package.
    pub name: String,
    /// The version.
    pub version: String,
    /// The integrity (SRI) of the tarball.
    pub integrity: String,
    /// The URL of the tarball, as the registry gave it.
    pub resolved: String,
    /// The Ferrobase package that this row is the root of, or `None` for a dependency.
    pub package: Option<String>,
    /// The edges of the dependencies, as JSON text.
    pub dependencies: String,
    /// The edges of the peers, as JSON text.
    pub peers: String,
    /// Only optional edges reach the row.
    pub optional: bool,
    /// The `os` list of the version (npm's names; `!x` excludes), so a reused row is checked with no fetch.
    pub os: Vec<String>,
    /// The `cpu` list of the version.
    pub cpu: Vec<String>,
    /// The `libc` list of the version.
    pub libc: Vec<String>,
    /// The identity of a row from git; `None` for a row from the registry (the column `''`).
    pub git: Option<GitIdentity>,
}

impl LockRow {
    /// The `git` column text: the identity text, or `''` for a registry row.
    #[must_use]
    pub fn git_text(&self) -> String {
        self.git.as_ref().map_or_default(GitIdentity::text)
    }
}

impl fmt::Debug for LockRow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LockRow")
            .field("name", &self.name)
            .field("version", &self.version)
            .field("integrity", &self.integrity)
            .field("resolved", &format_args!("<url>"))
            .field("package", &self.package)
            .field("dependencies", &self.dependencies)
            .field("peers", &self.peers)
            .field("optional", &self.optional)
            .field("os", &self.os)
            .field("cpu", &self.cpu)
            .field("libc", &self.libc)
            .field("git", &self.git)
            .finish()
    }
}

/// What `replace_lock_on` changed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LockChange {
    /// The `(name, version, git text)` of each inserted row.
    pub added: Vec<(String, String, String)>,
    /// The `(name, version, git text)` of each deleted row.
    pub removed: Vec<(String, String, String)>,
}

/// The identity of the `git` column: `None` for `''`; a text that is not an identity does not read.
fn git_of(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<Option<GitIdentity>> {
    let text: String = row.get(index)?;
    if text.is_empty() {
        return Ok(None);
    }
    GitIdentity::parse(&text).map(Some).map_err(|reason| {
        rusqlite::Error::FromSqlConversionFailure(
            index,
            rusqlite::types::Type::Text,
            Box::<dyn std::error::Error + Send + Sync>::from(reason),
        )
    })
}

fn row_of(row: &rusqlite::Row<'_>) -> rusqlite::Result<LockRow> {
    Ok(LockRow {
        name: row.get(0)?,
        version: row.get(1)?,
        integrity: row.get(2)?,
        resolved: row.get(3)?,
        package: row.get(4)?,
        dependencies: row.get(5)?,
        peers: row.get(6)?,
        optional: row.get::<_, i64>(7)? != 0,
        os: list_of(row, 8)?,
        cpu: list_of(row, 9)?,
        libc: list_of(row, 10)?,
        git: git_of(row, 11)?,
    })
}

/// Each row, ordered by name, version and git text.
///
/// # Errors
/// The error of SQLite; `FromSqlConversionFailure` for a `git` text that is not an identity.
pub fn lock_rows_on(conn: &Connection) -> rusqlite::Result<Vec<LockRow>> {
    let mut statement = conn.prepare(
        "SELECT name, version, integrity, resolved, package, dependencies, peers, optional, os, cpu, libc, git FROM _package_lock \
         ORDER BY name, version, git",
    )?;
    statement.query_map([], row_of)?.collect()
}

/// Makes the table hold exactly `rows`: deletes the rows that `rows` lacks, inserts the new ones, updates a row whose
/// columns differ. It takes the connection of the caller's open transaction (a `Transaction` derefs to it; the migration
/// transaction of an operation is `BEGIN IMMEDIATE` on the connection), so a failure rolls the whole set back.
/// `LockChange.added` and `removed` are both in key order (name, then version, then git text).
///
/// # Errors
/// `SQLITE_MISUSE` when the connection has no open transaction (the write would commit alone); a constraint error
/// (`SQLITE_CONSTRAINT_PRIMARYKEY`) before any write when two rows of `rows` have one `(name, version, git)`; else the
/// error of SQLite.
pub fn replace_lock_on(conn: &Connection, rows: &[LockRow]) -> rusqlite::Result<LockChange> {
    if conn.is_autocommit() {
        return Err(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_MISUSE),
            Some("the lockfile is written inside a transaction".to_string()),
        ));
    }
    let mut wanted_by_key: BTreeMap<(String, String, String), &LockRow> = BTreeMap::new();
    for row in rows {
        if wanted_by_key.insert(key_of(row), row).is_some() {
            let git = row.git.as_ref().map_or_default(|git| format!(" from {}", git.text()));
            return Err(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CONSTRAINT_PRIMARYKEY),
                Some(format!("two lock rows for {}@{}{git}", row.name, row.version)),
            ));
        }
    }
    let stored: BTreeMap<(String, String, String), LockRow> = lock_rows_on(conn)?.into_iter().map(|row| (key_of(&row), row)).collect();
    let mut change = LockChange::default();
    for key in stored.keys() {
        if !wanted_by_key.contains_key(key) {
            let (name, version, git) = key;
            conn.execute("DELETE FROM _package_lock WHERE name = ?1 AND version = ?2 AND git = ?3", params![name, version, git])?;
            change.removed.push(key.clone());
        }
    }
    for (key, &wanted) in &wanted_by_key {
        let (name, version, git) = key;
        match stored.get(key) {
            Some(have) if have == wanted => {}
            Some(_) => {
                conn.execute(
                    "UPDATE _package_lock SET integrity = ?4, resolved = ?5, package = ?6, dependencies = ?7, peers = ?8, optional = ?9,
                     os = ?10, cpu = ?11, libc = ?12 WHERE name = ?1 AND version = ?2 AND git = ?3",
                    params![
                        name,
                        version,
                        git,
                        wanted.integrity,
                        wanted.resolved,
                        wanted.package,
                        wanted.dependencies,
                        wanted.peers,
                        i64::from(wanted.optional),
                        list_text(&wanted.os)?,
                        list_text(&wanted.cpu)?,
                        list_text(&wanted.libc)?
                    ],
                )?;
            }
            None => {
                conn.execute(
                    "INSERT INTO _package_lock (name, version, git, integrity, resolved, package, dependencies, peers, optional, os, cpu, libc)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                    params![
                        name,
                        version,
                        git,
                        wanted.integrity,
                        wanted.resolved,
                        wanted.package,
                        wanted.dependencies,
                        wanted.peers,
                        i64::from(wanted.optional),
                        list_text(&wanted.os)?,
                        list_text(&wanted.cpu)?,
                        list_text(&wanted.libc)?
                    ],
                )?;
                change.added.push(key.clone());
            }
        }
    }
    Ok(change)
}

/// The primary key of a row: `(name, version, git text)`.
fn key_of(row: &LockRow) -> (String, String, String) {
    (row.name.clone(), row.version.clone(), row.git_text())
}
