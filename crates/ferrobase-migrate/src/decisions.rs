//! The developer's explicit decisions for a change that the generator does not decide alone, and the
//! decisions that it asks for.
//!
//! A decision names a [`Path`]: a collection (`notes`) or a field (`notes.title`), by the short names
//! of the package. The flags of `ferrobase migrate generate` (spec section 6):
//!
//! | Flag | Means |
//! |---|---|
//! | `--rename notes.title:notes.name` | the field `title` is now called `name`; its values are kept |
//! | `--rename notes:memos` | the collection `notes` is now called `memos`; its rows are kept |
//! | `--allow-drop notes.title`, `--allow-drop notes` | the field or collection is removed with its data |
//! | `--backfill notes.priority=0` | the value that the up step writes into rows that need one |
//! | `--allow-cast notes.count` | the type of the field changes; the up step converts each value |
//! | `--allow-lossy notes.count` | the conversion may lose values (also needs `--allow-cast`) |
//!
//! Rules:
//! - A field rename names the old field by its old collection and the new field by its new collection:
//!   `--rename notes:memos --rename notes.title:memos.name`.
//! - A backfill value is a JSON literal (`0`, `"draft"`, `true`, `{"a": 1}`). Text that is not JSON
//!   is taken as a text value, so `--backfill notes.state=draft` works as in the spec. The generator
//!   checks the value against the field that it fills.
//! - A flag twice for one path is an error here; two different decisions for one path (a rename and a
//!   drop) are an error of the generator. The generator never guesses: one field gone and one new of
//!   the same type is not taken as a rename.
//! - When the generator needs a decision it returns a [`Needed`] for each path, with every reading that
//!   is possible as an [`Alternative`], and [`Needed::flag`] gives the text to pass.
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    str::FromStr,
};

use ferrobase_data::Value;

/// A collection or a field of a package, by short names: `notes` or `notes.title`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Path {
    /// The short name of the collection.
    pub collection: String,
    /// The field, for a path to a field.
    pub field: Option<String>,
}

impl Path {
    /// The path of a collection.
    #[must_use]
    pub fn collection(collection: &str) -> Path {
        Path { collection: collection.to_string(), field: None }
    }

    /// The path of a field.
    #[must_use]
    pub fn field(collection: &str, field: &str) -> Path {
        Path { collection: collection.to_string(), field: Some(field.to_string()) }
    }
}

impl fmt::Display for Path {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.field {
            Some(field) => write!(f, "{}.{field}", self.collection),
            None => f.write_str(&self.collection),
        }
    }
}

/// A path is one or two names joined by `.`; a name is not empty and holds no `.`, `:`, `=` or whitespace.
impl FromStr for Path {
    type Err = ();

    fn from_str(text: &str) -> Result<Path, ()> {
        let ok = |name: &str| !name.is_empty() && !name.contains(|c: char| matches!(c, '.' | ':' | '=') || c.is_whitespace());
        match text.split_once('.') {
            None if ok(text) => Ok(Path::collection(text)),
            Some((collection, field)) if ok(collection) && ok(field) => Ok(Path::field(collection, field)),
            _ => Err(()),
        }
    }
}

/// The decisions for one run of the generator.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Decisions {
    /// Renames, old path to new path: both collections or both fields.
    pub renames: Vec<(Path, Path)>,
    /// Collections and fields that may be removed with their data.
    pub allow_drop: BTreeSet<Path>,
    /// The value for the rows of a field that need one.
    pub backfill: BTreeMap<Path, Value>,
    /// Fields whose type may change.
    pub allow_cast: BTreeSet<Path>,
    /// Fields whose type change may lose values.
    pub allow_lossy: BTreeSet<Path>,
}

/// A decision flag that does not parse.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum FlagError {
    /// A flag that is not a decision flag.
    #[error("unknown decision flag {0}")]
    Unknown(String),
    /// A flag with no value.
    #[error("{0} needs a value")]
    NoValue(String),
    /// A flag whose value has the wrong form; the message says the right one.
    #[error("{flag}: {message}")]
    Form {
        /// The flag as given.
        flag: String,
        /// What is wrong.
        message: &'static str,
    },
    /// The same flag for the same path twice.
    #[error("{0} is given twice")]
    Twice(String),
}

/// The text of a rename flag.
pub(crate) fn rename_flag(from: &Path, to: &Path) -> String {
    format!("--rename {from}:{to}")
}

/// The text of a backfill flag with this value text.
pub(crate) fn backfill_flag(path: &Path, value: &str) -> String {
    format!("--backfill {path}={value}")
}

/// The JSON text of a backfill value, as `Needed` and errors print it.
pub(crate) fn value_text(value: &Value) -> String {
    match value {
        Value::Null => "null".into(),
        Value::Bool(flag) => flag.to_string(),
        Value::Int(int) => int.to_string(),
        Value::Real(real) => serde_json::Number::from_f64(*real).map_or_else(|| real.to_string(), |n| n.to_string()),
        Value::Text(text) => serde_json::Value::String(text.clone()).to_string(),
        Value::Json(json) => json.to_string(),
        // A backfill value comes from a flag, never from a stored row; the text is the JSON as is.
        Value::StoredJson(json) => json.text().to_string(),
    }
}

impl Decisions {
    /// Reads decision flags as a command line gives them: `["--rename", "a:b"]` or `["--rename=a:b"]`.
    ///
    /// # Errors
    ///
    /// An unknown flag, a flag with no value or a value of the wrong form, or one flag twice for one path.
    pub fn from_args<I, S>(args: I) -> Result<Decisions, FlagError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut decisions = Decisions::default();
        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            let arg = arg.as_ref();
            let (name, value) = match arg.split_once('=') {
                Some((name, value)) if name.starts_with("--") => (name.to_string(), value.to_string()),
                _ => (arg.to_string(), args.next().map(|value| value.as_ref().to_string()).ok_or_else(|| FlagError::NoValue(arg.into()))?),
            };
            decisions.add(&name, &value)?;
        }
        Ok(decisions)
    }

    /// Adds one decision: `name` is the flag (`--rename`, `--allow-drop`, `--backfill`, `--allow-cast`
    /// or `--allow-lossy`) and `value` its value.
    ///
    /// # Errors
    ///
    /// An unknown flag, a value of the wrong form, or the same flag for the same path again.
    pub fn add(&mut self, name: &str, value: &str) -> Result<(), FlagError> {
        let flag = format!("{name} {value}");
        let form = |message| FlagError::Form { flag: flag.clone(), message };
        let path = |text: &str| text.parse::<Path>().map_err(|()| form("a path is collection or collection.field"));
        let field_path = |text: &str| {
            let parsed = path(text)?;
            if parsed.field.is_none() {
                return Err(form("name a field: collection.field"));
            }
            Ok(parsed)
        };
        let twice = |added: bool| if added { Ok(()) } else { Err(FlagError::Twice(flag.clone())) };
        match name {
            "--rename" => {
                let (from, to) = value.split_once(':').ok_or_else(|| form("write --rename old:new"))?;
                let (from, to) = (path(from)?, path(to)?);
                if from.field.is_some() != to.field.is_some() {
                    return Err(form("rename a field to a field or a collection to a collection"));
                }
                if self.renames.contains(&(from.clone(), to.clone())) {
                    return Err(FlagError::Twice(flag));
                }
                self.renames.push((from, to));
                Ok(())
            }
            "--allow-drop" => twice(self.allow_drop.insert(path(value)?)),
            "--allow-cast" => twice(self.allow_cast.insert(field_path(value)?)),
            "--allow-lossy" => twice(self.allow_lossy.insert(field_path(value)?)),
            "--backfill" => {
                let (target, text) = value.split_once('=').ok_or_else(|| form("write --backfill collection.field=value"))?;
                let target = path(target)?;
                if target.field.is_none() {
                    return Err(form("a backfill fills a field: write collection.field=value"));
                }
                // Text that does not parse is taken as it is, so a token key is refused first: else it would be taken too.
                ferrobase_json::check_text(text.as_bytes()).map_err(|_| form("the value has a key that is reserved"))?;
                let value =
                    ferrobase_json::from_str::<serde_json::Value>(text).map_or_else(|_| Value::Text(text.to_string()), Value::from_json);
                twice(self.backfill.insert(target, value).is_none())
            }
            other => Err(FlagError::Unknown(other.to_string())),
        }
    }
}

/// One way to make a change explicit: the flags to pass together, and what they do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Alternative {
    /// The flags, each as the text to pass.
    pub flags: Vec<String>,
    /// What the change does with these flags, in one sentence.
    pub explanation: String,
}

/// A change that needs a decision: the path, why, and each possible reading.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Needed {
    /// The collection or field.
    pub path: Path,
    /// Why the generator cannot decide alone.
    pub reason: String,
    /// The possible decisions; the developer passes the flags of one of them.
    pub alternatives: Vec<Alternative>,
}

impl Needed {
    /// The exact flag text to pass: the flags of each alternative joined by spaces, the alternatives
    /// joined by ` or `. A value that the developer supplies is the placeholder `<value>`:
    /// `--rename notes.title:notes.name or --allow-drop notes.title`, `--backfill notes.priority=<value>`.
    #[must_use]
    pub fn flag(&self) -> String {
        self.alternatives.iter().map(|alternative| alternative.flags.join(" ")).collect::<Vec<_>>().join(" or ")
    }
}

/// `notes.title: the field is gone; pass --rename notes.title:notes.name or --allow-drop notes.title`.
impl fmt::Display for Needed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}; pass {}", self.path, self.reason, self.flag())
    }
}
