//! The marker of a restore that is in the middle of its switch.
//!
//! `ferrobase_backup::restore` writes `<data>/restore/switching` before the first rename of its switch and removes it
//! after the last. While it exists the data directory may have no database, or an old one, so [`crate::Database::open`]
//! refuses it: that is the one gate that every command passes (serve, dev, the auth commands, `files migrate-store`).
//! The restore itself never opens the database through `Database::open`, so it needs no way past the gate. The name and
//! the content of the file are defined here, once, for the restore that writes it and for each reader.

use std::io::Read as _;
use std::path::Path;

/// The path of the marker, relative to the data directory.
pub const RESTORE_MARKER: &str = "restore/switching";

/// The longest marker that is read (a set id and a flag are far shorter).
const MAX_MARKER_BYTES: u64 = 256;

/// What the marker of a cut restore says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CutRestore {
    /// The set that the cut restore was putting in place (`unknown` when the file is not as the restore writes it).
    pub set: String,
    /// Whether the cut restore was run with `--replace`.
    pub replace: bool,
    /// Whether the cut restore was run with `--from pre-migration`.
    pub pre_migration: bool,
    /// The name of the directory `<data>/replaced/<name>` that the cut restore moved the old files into, when it made one.
    /// A rerun moves the rest there too and names it, so the old files stay in one place.
    pub aside: Option<String>,
}

/// Whether a name of the marker (a set id, an aside directory) has a form that holds no separator and no dot.
fn plain_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 64 && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

impl CutRestore {
    /// The content of the marker file for a restore of `set`.
    #[must_use]
    pub fn render(set: &str, replace: bool, pre_migration: bool) -> String {
        CutRestore::render_with_aside(set, replace, pre_migration, None)
    }

    /// The content of the marker file for a restore of `set` that moves the old files into `replaced/<aside>`.
    #[must_use]
    pub fn render_with_aside(set: &str, replace: bool, pre_migration: bool, aside: Option<&str>) -> String {
        let from = if pre_migration { "pre-migration" } else { "target" };
        let aside = aside.map(|name| format!("aside={name}\n")).unwrap_or_default();
        format!("{set}\nreplace={replace}\nfrom={from}\n{aside}")
    }

    fn parse(text: &str) -> Option<CutRestore> {
        let mut lines = text.lines();
        let set = lines.next()?;
        let replace = match lines.next()? {
            "replace=true" => true,
            "replace=false" => false,
            _ => return None,
        };
        let pre_migration = match lines.next()? {
            "from=pre-migration" => true,
            "from=target" => false,
            _ => return None,
        };
        let aside = match lines.next() {
            None => None,
            Some(line) => Some(line.strip_prefix("aside=").filter(|name| plain_name(name))?.to_string()),
        };
        (plain_name(set) && lines.next().is_none()).then(|| CutRestore { set: set.to_string(), replace, pre_migration, aside })
    }

    /// The command that finishes the cut restore: it has each flag of the first run.
    #[must_use]
    pub fn rerun_command(&self) -> String {
        rerun_command(&self.set, self.replace, self.pre_migration)
    }
}

/// The command of a restore of `set` with the flags `replace` and `pre_migration`.
#[must_use]
pub fn rerun_command(set: &str, replace: bool, pre_migration: bool) -> String {
    let replace = if replace { " --replace" } else { "" };
    let from = if pre_migration { " --from pre-migration" } else { "" };
    format!("ferrobase backup restore {set} --data <dir>{replace}{from}")
}

/// The cut restore of the data directory `data`, or `None` when there is no marker. A marker that cannot be read, or has
/// another form, still counts: it gives the set `unknown`.
#[must_use]
pub fn cut_restore(data: &Path) -> Option<CutRestore> {
    let path = data.join(RESTORE_MARKER);
    let meta = std::fs::symlink_metadata(&path).ok()?;
    let unknown = || CutRestore { set: "unknown".to_string(), replace: false, pre_migration: false, aside: None };
    // A link is not read: it counts as a marker, with no content.
    if !meta.is_file() {
        return Some(unknown());
    }
    let Ok(file) = std::fs::File::open(&path) else {
        return Some(unknown());
    };
    let mut text = String::new();
    if file.take(MAX_MARKER_BYTES).read_to_string(&mut text).is_err() {
        return Some(unknown());
    }
    Some(CutRestore::parse(&text).unwrap_or_else(unknown))
}
