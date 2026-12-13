//! The templates of mail: a sandboxed `minijinja` environment.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io::Read;
use std::path::{Path, PathBuf};

use minijinja::{AutoEscape, Environment, ErrorKind, UndefinedBehavior, Value};

/// The fuel of one render of one part (ruling 3).
pub const TEMPLATE_FUEL: u64 = 50_000;
/// The largest template file.
pub const MAX_TEMPLATE_BYTES: u64 = 64 * 1024;
/// The most files in `mail/`.
pub const MAX_TEMPLATE_FILES: usize = 128;
/// The longest subject after the render (one line).
pub const MAX_SUBJECT_BYTES: usize = 512;
/// The longest text or HTML part after the render.
pub const MAX_BODY_BYTES: usize = 1024 * 1024;

/// A template that the code gives (the mails of auth): its name, its `.txt` text with the subject line, and the sample
/// values with which an app file of the same name is checked at the load.
#[derive(Debug, Clone, Copy)]
pub struct Fixed {
    /// The name of the template.
    pub name: &'static str,
    /// The `.txt` text, with the `Subject: ` line.
    pub text: &'static str,
    /// The sample values.
    pub sample: fn() -> serde_json::Value,
}

/// A rendered mail.
#[derive(Clone, PartialEq, Eq)]
pub struct Rendered {
    /// The subject, one line.
    pub subject: String,
    /// The text part.
    pub text: String,
    /// The HTML part, when the template has one.
    pub html: Option<String>,
}

impl fmt::Debug for Rendered {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Rendered").field("html", &self.html.is_some()).finish_non_exhaustive()
    }
}

/// Why a render failed. It never holds a value of the data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderFault {
    /// The fuel ended.
    OutOfFuel,
    /// A name has no value.
    Undefined,
    /// A part is too large.
    TooLarge,
    /// The subject is not one line of 1 to 512 bytes with no control character.
    Subject,
    /// Any other fault.
    Other,
}

impl fmt::Display for RenderFault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            RenderFault::OutOfFuel => "out_of_fuel",
            RenderFault::Undefined => "undefined",
            RenderFault::TooLarge => "too_large",
            RenderFault::Subject => "subject",
            RenderFault::Other => "other",
        })
    }
}

/// An error of the templates.
#[derive(Debug, thiserror::Error)]
pub enum TemplateError {
    /// A file is not valid.
    #[error("{path}: {message}")]
    File {
        /// The file.
        path: PathBuf,
        /// What is wrong.
        message: String,
    },
    /// A template has a syntax error.
    #[error("{name}, line {line}: {message}")]
    Syntax {
        /// The name in the environment.
        name: String,
        /// The line.
        line: usize,
        /// What is wrong.
        message: String,
    },
    /// A render failed.
    #[error("the mail template {name} cannot be rendered: {fault}")]
    Render {
        /// The template.
        name: String,
        /// The fault.
        fault: RenderFault,
    },
    /// No template has the name.
    #[error("no mail template is named {0}")]
    NotFound(String),
}

/// The templates of an app and of the code.
///
/// The environment is a sandbox: it has no loader and no `multi_template` (so no `include`, `extends`, `import` or
/// `block`), no macros, strict undefined values and a fuel limit for each render.
pub struct Templates {
    env: Environment<'static>,
    names: BTreeSet<String>,
    with_html: BTreeSet<String>,
    fixed: BTreeSet<String>,
}

impl fmt::Debug for Templates {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Templates").field("names", &self.names).finish_non_exhaustive()
    }
}

/// The name of a template of an app: `[a-z][a-z0-9_-]{0,63}`.
fn name_ok(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|first| first.is_ascii_lowercase())
        && name.len() <= 64
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

fn file_error(path: &Path, message: &str) -> TemplateError {
    TemplateError::File { path: path.to_path_buf(), message: message.to_owned() }
}

/// A character that a subject must not hold (the check of the message builder).
fn invisible_in_subject(c: char) -> bool {
    crate::message::hidden_in_header(c)
}

/// The fault of a render, from the kind of the error of `minijinja` only: its text can quote a value (ruling 6).
fn fault_of(error: &minijinja::Error) -> RenderFault {
    match error.kind() {
        ErrorKind::OutOfFuel => RenderFault::OutOfFuel,
        ErrorKind::UndefinedError => RenderFault::Undefined,
        _ => RenderFault::Other,
    }
}

/// The subject line and the body of a `.txt` file: the first line is `Subject: …` and the second line is empty.
fn split_subject(text: &str) -> Option<(&str, &str)> {
    let (first, rest) = text.split_once('\n')?;
    let subject = first.strip_prefix("Subject: ")?;
    let body = rest.strip_prefix('\n')?;
    Some((subject, body))
}

/// A file of `mail/` that was read: its template name, whether it is the HTML part, and its text.
struct Part {
    name: String,
    html: bool,
    text: String,
    path: PathBuf,
}

/// True when the open file is the file that the first check (without following a link) saw: a link or a file that
/// replaces the entry between the check and the open has another device or inode.
fn same_file(checked: &std::fs::Metadata, opened: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    checked.dev() == opened.dev() && checked.ino() == opened.ino()
}

/// A file that an editor or the system leaves beside the templates: a dot file (`.DS_Store`, a swap file) or a backup
/// (`x~`). It is no template, and it does not stop the load.
fn is_stray(path: &Path) -> bool {
    path.file_name().and_then(|name| name.to_str()).is_some_and(|name| name.starts_with('.') || name.ends_with('~'))
}

/// Reads one entry of `mail/`. The size is checked before the read, on the open file (not on a path that can change),
/// and the read has a limit of its own.
fn read_part(path: &Path) -> Result<Part, TemplateError> {
    let file_name = path.file_name().and_then(|name| name.to_str()).ok_or_else(|| file_error(path, "the name is not text"))?;
    let kind = std::fs::symlink_metadata(path).map_err(|_| file_error(path, "the file cannot be read"))?;
    if !kind.file_type().is_file() {
        return Err(file_error(path, "only a regular file is a template (no link and no directory)"));
    }
    let (stem, html) = if let Some(stem) = file_name.strip_suffix(".txt") {
        (stem, false)
    } else if let Some(stem) = file_name.strip_suffix(".html") {
        (stem, true)
    } else {
        return Err(file_error(path, "the name ends with .txt or .html"));
    };
    if !name_ok(stem) {
        return Err(file_error(path, "the name is a lower-case letter and then up to 63 lower-case letters, digits, _ or -"));
    }
    let file = std::fs::File::open(path).map_err(|_| file_error(path, "the file cannot be read"))?;
    let meta = file.metadata().map_err(|_| file_error(path, "the file cannot be read"))?;
    if !meta.is_file() || !same_file(&kind, &meta) {
        return Err(file_error(path, "only a regular file is a template (no link and no directory)"));
    }
    if meta.len() > MAX_TEMPLATE_BYTES {
        return Err(file_error(path, "the file is larger than 64 KiB"));
    }
    let mut bytes = Vec::new();
    file.take(MAX_TEMPLATE_BYTES + 1).read_to_end(&mut bytes).map_err(|_| file_error(path, "the file cannot be read"))?;
    if bytes.len() as u64 > MAX_TEMPLATE_BYTES {
        return Err(file_error(path, "the file is larger than 64 KiB"));
    }
    let text = String::from_utf8(bytes).map_err(|_| file_error(path, "the file is not UTF-8 text"))?;
    if !html && text.contains("\r\n") {
        return Err(file_error(path, "the file uses CRLF line ends: save it with LF line ends"));
    }
    Ok(Part { name: stem.to_owned(), html, text, path: path.to_path_buf() })
}

/// The entries of `dir` that the loader reads, sorted by name: it leaves out the stray files of an editor or the system,
/// and it stops at [`MAX_TEMPLATE_FILES`]. A `dir` that does not exist has none. The dev session watches exactly these
/// entries, so it shares this rule with the loader. It opens no entry.
///
/// # Errors
/// [`TemplateError::File`] when `dir` cannot be read or holds too many entries.
pub fn template_entries(dir: &Path) -> Result<Vec<PathBuf>, TemplateError> {
    entries_of(dir)
}

/// The entries of `dir`, sorted by name. A `dir` that does not exist has none.
fn entries_of(dir: &Path) -> Result<Vec<PathBuf>, TemplateError> {
    let listing = match std::fs::read_dir(dir) {
        Ok(listing) => listing,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(_) => return Err(file_error(dir, "the directory cannot be read")),
    };
    let mut entries = Vec::new();
    for entry in listing {
        let entry = entry.map_err(|_| file_error(dir, "the directory cannot be read"))?;
        let path = entry.path();
        if is_stray(&path) {
            continue;
        }
        if entries.len() >= MAX_TEMPLATE_FILES {
            return Err(file_error(dir, "the directory holds more than 128 files"));
        }
        entries.push(path);
    }
    entries.sort();
    Ok(entries)
}

/// The error for a template that does not parse. A body starts at the third line of its file.
fn syntax_error(name: &str, line_offset: usize, error: &minijinja::Error) -> TemplateError {
    TemplateError::Syntax {
        name: name.to_owned(),
        line: error.line().unwrap_or(0) + line_offset,
        message: error.detail().unwrap_or("the template does not parse").to_owned(),
    }
}

impl Templates {
    /// The fixed templates, replaced by the files of `dir` of the same name, and the other files of `dir` (ruling 5).
    /// `dir` that does not exist is no error.
    ///
    /// # Errors
    ///
    /// [`TemplateError::File`] for a file or a name that the rules refuse, [`TemplateError::Syntax`] for a template that
    /// does not parse, and [`TemplateError::Render`] for an app file of a fixed name that fails with the sample values.
    pub fn load(dir: Option<&Path>, fixed: &[Fixed]) -> Result<Templates, TemplateError> {
        let mut env = Environment::new();
        env.set_fuel(Some(TEMPLATE_FUEL));
        env.set_undefined_behavior(UndefinedBehavior::Strict);
        env.set_recursion_limit(64);
        env.set_auto_escape_callback(|name| if name.ends_with(".html") { AutoEscape::Html } else { AutoEscape::None });
        let mut templates = Templates { env, names: BTreeSet::new(), with_html: BTreeSet::new(), fixed: BTreeSet::new() };

        for template in fixed {
            let (subject, body) = split_subject(template.text)
                .ok_or_else(|| file_error(Path::new(template.name), "the first line is `Subject: …` and the second line is empty"))?;
            templates.add_text(template.name, subject, body)?;
            templates.fixed.insert(template.name.to_owned());
        }

        let mut changed = BTreeSet::new();
        let mut html_files = Vec::new();
        for path in dir.map_or_else(|| Ok(Vec::new()), entries_of)? {
            let part = read_part(&path)?;
            if part.html {
                html_files.push((part.name.clone(), part.path.clone()));
                templates.add_html(&part.name, part.text)?;
            } else {
                let (subject, body) = split_subject(&part.text)
                    .ok_or_else(|| file_error(&part.path, "the first line is `Subject: …` and the second line is empty"))?;
                templates.add_text(&part.name, subject, body)?;
            }
            changed.insert(part.name);
        }
        for (name, path) in html_files {
            if !templates.names.contains(&name) {
                return Err(file_error(&path, "an .html file needs a .txt file of the same name"));
            }
        }

        for template in fixed {
            if changed.contains(template.name) {
                templates.render(template.name, &(template.sample)())?;
            }
        }
        Ok(templates)
    }

    fn add_text(&mut self, name: &str, subject: &str, body: &str) -> Result<(), TemplateError> {
        let subject_name = format!("{name}.subject");
        self.env.add_template_owned(subject_name.clone(), subject.to_owned()).map_err(|e| syntax_error(&subject_name, 0, &e))?;
        let text_name = format!("{name}.txt");
        self.env.add_template_owned(text_name.clone(), body.to_owned()).map_err(|e| syntax_error(&text_name, 2, &e))?;
        self.names.insert(name.to_owned());
        Ok(())
    }

    fn add_html(&mut self, name: &str, text: String) -> Result<(), TemplateError> {
        let html_name = format!("{name}.html");
        self.env.add_template_owned(html_name.clone(), text).map_err(|e| syntax_error(&html_name, 0, &e))?;
        self.with_html.insert(name.to_owned());
        Ok(())
    }

    /// Render the template `name` with `values`, which must be a JSON object.
    ///
    /// # Errors
    ///
    /// [`TemplateError::NotFound`] when no template has the name, and [`TemplateError::Render`] with a fault. The error
    /// holds no value of `values`.
    pub fn render(&self, name: &str, values: &serde_json::Value) -> Result<Rendered, TemplateError> {
        if !self.has(name) {
            return Err(TemplateError::NotFound(name.to_owned()));
        }
        let failed = |fault| TemplateError::Render { name: name.to_owned(), fault };
        if !values.is_object() {
            return Err(failed(RenderFault::Other));
        }
        let context = to_value(values);
        let part = |suffix: &str| -> Result<String, TemplateError> {
            let template = self.env.get_template(&format!("{name}.{suffix}")).map_err(|e| failed(fault_of(&e)))?;
            template.render(&context).map_err(|e| failed(fault_of(&e)))
        };
        let subject = part("subject")?;
        if subject.trim().is_empty() || subject.len() > MAX_SUBJECT_BYTES || subject.chars().any(invisible_in_subject) {
            return Err(failed(RenderFault::Subject));
        }
        let text = part("txt")?;
        if text.len() > MAX_BODY_BYTES {
            return Err(failed(RenderFault::TooLarge));
        }
        let html = if self.with_html.contains(name) { Some(part("html")?) } else { None };
        if html.as_ref().is_some_and(|html| html.len() > MAX_BODY_BYTES) {
            return Err(failed(RenderFault::TooLarge));
        }
        Ok(Rendered { subject, text, html })
    }

    /// Whether a template has the name.
    pub fn has(&self, name: &str) -> bool {
        self.names.contains(name)
    }

    /// Whether the name is a fixed template.
    pub fn is_fixed(&self, name: &str) -> bool {
        self.fixed.contains(name)
    }

    /// The same templates with another fuel limit for each render of one part. A test lowers the fuel until a render
    /// fails, to measure the fuel of a template with the real engine.
    #[must_use]
    pub fn with_fuel(mut self, fuel: u64) -> Templates {
        self.env.set_fuel(Some(fuel));
        self
    }
}

/// A JSON value as a template value (ruling 4). A number is an `i64`, else a `u64`, else a finite `f64`, else its
/// text: the `serde_json` of the workspace keeps the digits of a number (`arbitrary_precision`).
pub fn to_value(json: &serde_json::Value) -> Value {
    match json {
        serde_json::Value::Null => Value::from(()),
        serde_json::Value::Bool(flag) => Value::from(*flag),
        serde_json::Value::Number(number) => {
            if let Some(whole) = number.as_i64() {
                Value::from(whole)
            } else if let Some(whole) = number.as_u64() {
                Value::from(whole)
            } else if let Some(real) = number.as_f64().filter(|real| real.is_finite()) {
                Value::from(real)
            } else {
                Value::from(number.to_string())
            }
        }
        serde_json::Value::String(text) => Value::from(text.as_str()),
        serde_json::Value::Array(items) => Value::from(items.iter().map(to_value).collect::<Vec<_>>()),
        serde_json::Value::Object(map) => {
            Value::from(map.iter().map(|(key, value)| (key.clone(), to_value(value))).collect::<BTreeMap<String, Value>>())
        }
    }
}
