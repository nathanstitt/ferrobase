//! The one-time codes of public routes (docs/plans/2026-12-12-js-runtime-3b.md, rulings 21, 23 and 37).
//!
//! The rows are in the table `_route_codes` of the main database. The name starts with `_`, so the change capture ignores
//! the table, raw SQL of server code cannot read or write it (the raw layer of the authorizer), and no client collection
//! names it. Each row belongs to one package, and each operation names its package. The table holds the keyed hash of a
//! code (`mac`), never the code. The statements are constants with bound values.
//!
//! An issue and a redeem are each their own small write transaction on the writer thread, with no sequence number and no
//! `Commit`, so two redeems of one code run one after the other: the first reads the row, the second reads what the first
//! wrote.
use rusqlite::{Connection, OptionalExtension, params};
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

use crate::session::DbError;

/// The wrong tries after which a code is ended.
pub const MAX_CODE_TRIES: i64 = 5;

/// How long the trim keeps a used code: one day.
const USED_RETENTION_MS: i64 = 86_400_000;

/// The table of ruling 23.
pub(crate) const ROUTE_CODES_DDL: &str = "CREATE TABLE IF NOT EXISTS _route_codes (
    package TEXT NOT NULL,
    id TEXT NOT NULL,
    purpose TEXT NOT NULL,
    subject TEXT NOT NULL,
    mac BLOB NOT NULL,
    expires_at INTEGER NOT NULL,
    tries INTEGER NOT NULL,
    used_at INTEGER,
    created_at INTEGER NOT NULL,
    proof TEXT CHECK (proof IS NULL OR proof = 'email'),
    PRIMARY KEY (package, id)
) STRICT, WITHOUT ROWID;";

/// The answer of a redeem. `proof` is true when the stored code of the id is an email-proof code (`proof = 'email'`),
/// also for a wrong code or an ended one: a failed redeem of such a code counts in class T (plan D9).
#[derive(Debug, Clone, PartialEq)]
pub enum Redeemed {
    /// The code was live and right: the subject that it was issued for.
    Subject {
        /// The subject of the code (for an email-proof code, the normal form of the email).
        subject: String,
        /// The code is an email-proof code.
        proof: bool,
    },
    /// Each other case.
    Invalid {
        /// A row of the id exists and is an email-proof code.
        proof: bool,
    },
}

/// The one compare of a MAC (ruling 37), in constant time for texts of one length: each MAC in the workspace, of a token
/// and of a code, is compared here and nowhere else. A text of another length is not equal at once; the length of a MAC
/// is not secret.
#[must_use]
pub fn mac_eq(left: &[u8], right: &[u8]) -> bool {
    left.ct_eq(right).into()
}

/// One operation on `_route_codes`. It has no `Debug`: it holds the hash of a code.
pub(crate) enum CodeOp {
    /// Stores a code.
    Issue {
        package: String,
        id: String,
        purpose: String,
        subject: String,
        mac: Zeroizing<[u8; 32]>,
        expires_at: i64,
        /// `None`, or the kind of proof that a redeem of the code gives (`email`; the table refuses each other text).
        proof: Option<String>,
    },
    /// Redeems a code.
    Redeem { package: String, id: String, purpose: String, mac: Zeroizing<[u8; 32]> },
}

/// The answer to a [`CodeOp`].
pub(crate) enum CodeAnswer {
    /// The answer of `Issue`.
    Issued,
    /// The answer of `Redeem`.
    Redeemed(Redeemed),
}

fn storage(error: &rusqlite::Error) -> DbError {
    DbError { code: "storage", message: format!("the route code table failed: {error}"), field: None, reason: None }
}

/// The row of a code that a redeem reads.
struct Row {
    purpose: String,
    subject: String,
    mac: Zeroizing<Vec<u8>>,
    expires_at: i64,
    tries: i64,
    used_at: Option<i64>,
    proof: bool,
}

/// Runs `op` on `conn` at the time `now_ms`, in the open write transaction of the writer.
///
/// # Errors
///
/// `storage` for a failure of SQLite (also an issue of an id that the package has).
pub(crate) fn apply_on(conn: &Connection, op: &CodeOp, now_ms: i64) -> Result<CodeAnswer, DbError> {
    match op {
        CodeOp::Issue { package, id, purpose, subject, mac, expires_at, proof } => {
            conn.execute(
                "INSERT INTO _route_codes (package, id, purpose, subject, mac, expires_at, tries, used_at, created_at, proof) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, NULL, ?7, ?8)",
                params![package, id, purpose, subject, &mac[..], expires_at, now_ms, proof],
            )
            .map_err(|error| storage(&error))?;
            Ok(CodeAnswer::Issued)
        }
        CodeOp::Redeem { package, id, purpose, mac } => redeem(conn, package, id, purpose, mac, now_ms).map(CodeAnswer::Redeemed),
    }
}

fn redeem(conn: &Connection, package: &str, id: &str, purpose: &str, mac: &[u8; 32], now_ms: i64) -> Result<Redeemed, DbError> {
    let row = conn
        .prepare_cached(
            "SELECT purpose, subject, mac, expires_at, tries, used_at, proof IS NOT NULL FROM _route_codes WHERE package = ?1 AND id = ?2",
        )
        .map_err(|error| storage(&error))?
        .query_row(params![package, id], |row| {
            Ok(Row {
                purpose: row.get(0)?,
                subject: row.get(1)?,
                mac: Zeroizing::new(row.get(2)?),
                expires_at: row.get(3)?,
                tries: row.get(4)?,
                used_at: row.get(5)?,
                proof: row.get(6)?,
            })
        })
        .optional()
        .map_err(|error| storage(&error))?;
    let Some(row) = row else { return Ok(Redeemed::Invalid { proof: false }) };
    let proof = row.proof;
    let live = row.used_at.is_none() && row.expires_at > now_ms && row.tries < MAX_CODE_TRIES && row.purpose == purpose;
    if !live {
        return Ok(Redeemed::Invalid { proof });
    }
    if mac_eq(&row.mac, mac) {
        conn.prepare_cached("UPDATE _route_codes SET used_at = ?3 WHERE package = ?1 AND id = ?2 AND used_at IS NULL")
            .and_then(|mut statement| statement.execute(params![package, id, now_ms]))
            .map_err(|error| storage(&error))?;
        return Ok(Redeemed::Subject { subject: row.subject, proof });
    }
    conn.prepare_cached("UPDATE _route_codes SET tries = tries + 1 WHERE package = ?1 AND id = ?2")
        .and_then(|mut statement| statement.execute(params![package, id]))
        .map_err(|error| storage(&error))?;
    Ok(Redeemed::Invalid { proof })
}

/// Deletes the rows that ended (they expired, or were used more than a day ago) at `now_ms` (the trim). Returns the count.
pub(crate) fn trim(conn: &Connection, now_ms: i64) -> rusqlite::Result<usize> {
    conn.execute(
        "DELETE FROM _route_codes WHERE expires_at <= ?1 OR (used_at IS NOT NULL AND used_at < ?2)",
        params![now_ms, now_ms.saturating_sub(USED_RETENTION_MS)],
    )
}
