//! Full-text search (part 1d).
//!
//! A collection with a search index has an FTS5 table and three triggers that keep it equal to the rows.
//! An `INSERT OR REPLACE` that removes a row runs the delete trigger only when `recursive_triggers` is on, so
//! each connection that writes rows sets [`WRITER_PRAGMAS`].
use rusqlite::Connection;

/// How the index splits a text into terms (spec section 6.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Analyzer {
    /// Words of letters and digits; case and diacritics are folded.
    Words,
    /// As `Words`, and each English word is reduced to its stem (`foxes` finds `fox`).
    English,
    /// Each sequence of three characters, so a term finds any substring of three or more characters.
    Trigram,
}

impl Analyzer {
    /// The name of the analyzer in a schema: `words`, `english` or `trigram`.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Analyzer::Words => "words",
            Analyzer::English => "english",
            Analyzer::Trigram => "trigram",
        }
    }

    /// The analyzer with this name, or `None` for a name that is not one of the three.
    #[must_use]
    pub fn parse(name: &str) -> Option<Analyzer> {
        match name {
            "words" => Some(Analyzer::Words),
            "english" => Some(Analyzer::English),
            "trigram" => Some(Analyzer::Trigram),
            _ => None,
        }
    }
}

/// The search index of a collection: the `text` fields that a user can search, in the order of the
/// declaration, the analyzer, and whether the index also holds the prefixes of 2 and 3 characters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchIndex {
    /// The indexed fields.
    pub fields: Vec<String>,
    /// How the text is split into terms.
    pub analyzer: Analyzer,
    /// True when the index holds the prefixes of 2 and 3 characters (not for `Trigram`).
    pub prefix_index: bool,
}

/// The pragmas of each connection that writes rows: an `INSERT OR REPLACE` that removes a row then runs the delete trigger.
pub const WRITER_PRAGMAS: &str = "PRAGMA recursive_triggers = ON;";

/// Sets the pragmas again after a `with_writer` closure. `Err` says what could not be set.
pub(crate) fn restore_write_pragmas(conn: &Connection) -> Result<(), String> {
    let read = || {
        conn.query_row("PRAGMA recursive_triggers", [], |r| r.get::<_, i64>(0))
            .map_err(|e| format!("PRAGMA recursive_triggers cannot be read: {e}"))
    };
    if read()? == 1 {
        return Ok(());
    }
    tracing::warn!("a closure on the writer thread turned recursive triggers off; they are turned on again");
    conn.execute_batch(WRITER_PRAGMAS).map_err(|e| format!("recursive triggers cannot be turned on: {e}"))?;
    match read()? {
        1 => Ok(()),
        found => Err(format!("recursive triggers do not turn on (PRAGMA recursive_triggers reads {found})")),
    }
}
