//! The help topics of a package (plan 4e, Task 6, rulings 11, 22, 23, 24, 29 and 34): the reader of a help directory,
//! the parser of one topic, and the checks that need the topics of the whole set (links, tokens, conditions).
//!
//! The parser is hand-written on purpose: the front matter is one fixed, small format, and an unknown key must be an
//! error with the line (spec ruling 4), which a general YAML reader would not give.
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Read,
    path::Path,
};

use crate::{
    client_packages::ClientPackage,
    diagnostic::{Diagnostic, printable},
    error::{BuildError, io},
    package_files::is_package_directory,
    sources::{check_package_file, in_package_source},
};

/// The most bytes of a topic file.
const MAX_BYTES: usize = 256 * 1024;
/// The keys of the front matter.
const KEYS: [&str; 5] = ["title", "summary", "tags", "order", "hiddenWhen"];
/// The token that the shell always knows (ruling 23).
const SERVER_HOST: &str = "server-host";
/// The owner of `server-host` in the error of a package that declares it.
const BUILT_IN: &str = "(built in)";
/// The extensions of an image file (ruling 24), lower case.
const IMAGE_EXTENSIONS: [&str; 5] = ["png", "jpg", "jpeg", "webp", "gif"];

/// One help topic of a package (ruling 11).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelpTopic {
    /// The topic id: the file name without `.md`.
    pub topic: String,
    /// The topic file, relative to the app (ruling 51): the name that an error of a check over the set gives.
    pub file: String,
    /// The title, 1 to 120 characters.
    pub title: String,
    /// The summary, 1 to 300 characters.
    pub summary: String,
    /// The tags, at most 16, each of 1 to 40 characters.
    pub tags: Vec<String>,
    /// The `order` of the front matter.
    pub order: Option<i64>,
    /// The text after the front matter, as written: no token, glyph or link is changed (rulings 23 and 25 apply when the
    /// topic is shown).
    pub body: String,
    /// Each relative image of the body, as a path under the help directory (`images/note.png`), sorted, each once.
    pub images: Vec<String>,
    /// The `hiddenWhen` of the front matter as written (`pkg.mail.hideImap` or `!pkg.mail.hideImap`), ruling 29.
    pub hidden_when: Option<String>,
}

/// The topics of a help directory, in the order of ruling 12; the image files found below it (paths under the help
/// directory, sorted); and the warnings.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HelpRead {
    /// The topics: by `order` (those with an order first, ascending), then by topic id.
    pub topics: Vec<HelpTopic>,
    /// The image files below the help directory, sorted.
    pub image_files: Vec<String>,
    /// `help_file_ignored` (one for each file that is no topic and no image, sorted by file) and `help_empty`.
    pub warnings: Vec<Diagnostic>,
}

/// Reads `<dir>/<help>` of the package `package` of the app `app` (ruling 51: the files are named relative to the app,
/// as `display` names them, in errors).
///
/// # Errors
/// `BuildError::HelpTopic { file, reason }` (`help_topic_invalid`), `BuildError::HelpImage { file, image }`
/// (`help_image_invalid`); `BuildError::Io` for a directory that cannot be read.
pub fn read_help_topics(app: &Path, package: &str, dir: &Path, help: &str) -> Result<HelpRead, BuildError> {
    let help_dir = dir.join(help);
    // Through the package's link path, whatever the form of `dir` is, or `packages/<name>` for a package that the app
    // reaches by no link: no path of this machine and no path that climbs out of the app in an error.
    let label = crate::client_packages::shown_dir_label(app, dir, package);
    let base = format!("{label}/{}", help.trim_end_matches('/'));
    let shown = |relative: &str| if relative.is_empty() { base.clone() } else { format!("{base}/{relative}") };
    let package_dir = dir.canonicalize().map_err(io("read", label.as_str()))?;
    let root = help_dir.canonicalize().map_err(io("read", base.as_str()))?;
    if !in_package_source(&package_dir, &root) {
        return Err(BuildError::HelpTopic {
            file: shown(""),
            reason: "the help directory is outside its package or under node_modules".to_string(),
        });
    }
    let found = walk(&root, &base)?;
    let mut image_files = Vec::new();
    for relative in &found.images {
        let path = root.join(relative);
        if !check_package_file(app, &package_dir, &path).is_ok_and(|file| file.is_file()) {
            return Err(BuildError::HelpImage { file: shown(relative), image: relative.clone() });
        }
        image_files.push(relative.clone());
    }
    let mut topics = Vec::new();
    for (id, relative) in &found.topics {
        let file = shown(relative);
        if !is_topic_id(id) {
            return Err(BuildError::HelpTopic {
                file,
                reason: format!("the topic id {:?} must match ^[a-z][a-z0-9-]{{0,63}}$", id.chars().take(70).collect::<String>()),
            });
        }
        let text = read_topic_file(app, &package_dir, &root.join(relative), &file)?;
        let mut topic = parse_topic(id, &text).map_err(|reason| BuildError::HelpTopic { file: file.clone(), reason })?;
        topic.file.clone_from(&file);
        topic.images = topic_images(&topic.body, &image_files).map_err(|image| BuildError::HelpImage { file, image })?;
        topics.push(topic);
    }
    topics.sort_by(|a, b| (a.order.is_none(), a.order, &a.topic).cmp(&(b.order.is_none(), b.order, &b.topic)));
    let mut warnings: Vec<Diagnostic> = found
        .ignored
        .iter()
        .map(|(relative, directory)| {
            let message = if *directory {
                "this directory is hidden or a node_modules directory, so it and its files are ignored"
            } else {
                "this file is no help topic and no image, so it is ignored"
            };
            Diagnostic::new("help_file_ignored", message).in_file(shown(relative))
        })
        .collect();
    if topics.is_empty() {
        let message = format!("the help directory of the package {package} has no topic (a topic is a file <id>.md directly in it)");
        warnings.push(Diagnostic::new("help_empty", message).in_file(shown("")));
    }
    Ok(HelpRead { topics, image_files, warnings })
}

/// What a help directory holds, as paths under it with `/`, each list sorted.
struct Found {
    /// (topic id, path) of each `.md` file directly in the directory.
    topics: Vec<(String, String)>,
    images: Vec<String>,
    /// (path, is a directory) of each ignored entry.
    ignored: Vec<(String, bool)>,
}

/// A hidden name or `node_modules` (ruling 31): such an entry never reaches a bundle.
fn is_hidden_name(name: &str) -> bool {
    name.starts_with('.') || name == "node_modules"
}

/// Lists the files of `root` (canonical; `label` names it in an error). A link is a file here, and is never followed:
/// the read rule judges it later. A plain directory gives no warning (ruling 52), only its files do; a hidden directory
/// and a `node_modules` directory are not walked and give one warning each.
fn walk(root: &Path, label: &str) -> Result<Found, BuildError> {
    let mut found = Found { topics: Vec::new(), images: Vec::new(), ignored: Vec::new() };
    let relative_of = |path: &Path| path.strip_prefix(root).unwrap_or(path).to_string_lossy().replace('\\', "/");
    let mut entries = walkdir::WalkDir::new(root).min_depth(1).follow_links(false).sort_by_file_name().into_iter();
    while let Some(entry) = entries.next() {
        let entry = entry.map_err(|error| {
            // The label, not the canonical path: no path of this machine in an error.
            let path = match error.path().map(relative_of) {
                Some(relative) if !relative.is_empty() && Path::new(&relative).is_relative() => format!("{label}/{relative}"),
                _ => label.to_string(),
            };
            io("read", path)(std::io::Error::from(error))
        })?;
        let relative = relative_of(entry.path());
        let name = entry.file_name().to_string_lossy().into_owned();
        if entry.file_type().is_dir() {
            if is_hidden_name(&name) {
                found.ignored.push((relative, true));
                entries.skip_current_dir();
            }
            continue;
        }
        if is_hidden_name(&name) {
            found.ignored.push((relative, false));
            continue;
        }
        let is_image = Path::new(&name)
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| IMAGE_EXTENSIONS.contains(&extension.to_ascii_lowercase().as_str()));
        match name.strip_suffix(".md") {
            Some(id) if entry.depth() == 1 => found.topics.push((id.to_string(), relative)),
            _ if is_image => found.images.push(relative),
            _ => found.ignored.push((relative, false)),
        }
    }
    found.images.sort();
    found.ignored.sort();
    Ok(found)
}

/// Reads one topic file through the read rule (a link out of the package is refused), at most 256 KiB, UTF-8.
fn read_topic_file(app: &Path, package_dir: &Path, path: &Path, file: &str) -> Result<String, BuildError> {
    let refuse = |reason: String| BuildError::HelpTopic { file: file.to_string(), reason };
    let canonical = check_package_file(app, package_dir, path).map_err(|refusal| refuse(format!("the file {}", refusal.reason)))?;
    let mut bytes = Vec::new();
    let limit = u64::try_from(MAX_BYTES).unwrap_or(u64::MAX).saturating_add(1);
    std::fs::File::open(&canonical).and_then(|opened| opened.take(limit).read_to_end(&mut bytes)).map_err(io("read", file))?;
    if bytes.len() > MAX_BYTES {
        return Err(refuse("the file is more than 256 KiB".to_string()));
    }
    String::from_utf8(bytes).map_err(|_| refuse("the file is not UTF-8 text".to_string()))
}

/// `^[a-z][a-z0-9-]{0,63}$`.
fn is_topic_id(id: &str) -> bool {
    let mut chars = id.chars();
    id.len() <= 64
        && chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// The images of a body (ruling 24), sorted, each once. The `Err` is the first ref that climbs out or names no file.
fn topic_images(body: &str, image_files: &[String]) -> Result<Vec<String>, String> {
    let mut images = BTreeSet::new();
    for reference in image_refs(body) {
        match normalize_image_ref(&reference) {
            Some(path) if image_files.binary_search(&path).is_ok() => {
                images.insert(path);
            }
            _ => return Err(printable(&reference.chars().take(200).collect::<String>())),
        }
    }
    Ok(images.into_iter().collect())
}

/// `./images/a.png` is `images/a.png`; a ref with a `..` part has no path.
fn normalize_image_ref(reference: &str) -> Option<String> {
    let mut rest = reference;
    while let Some(next) = rest.strip_prefix("./") {
        rest = next;
    }
    let parts: Vec<&str> = rest.split('/').collect();
    if parts.contains(&"..") {
        return None;
    }
    Some(parts.into_iter().filter(|part| *part != ".").collect::<Vec<_>>().join("/"))
}

/// Whether `reference` is a path relative to the help directory: no scheme and no leading `/`.
fn is_relative_ref(reference: &str) -> bool {
    let scheme_len = reference
        .char_indices()
        .take_while(|(at, c)| if *at == 0 { c.is_ascii_alphabetic() } else { c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-') })
        .count();
    let has_scheme = scheme_len > 0 && reference.get(scheme_len..).is_some_and(|rest| rest.starts_with(':'));
    !has_scheme && !reference.starts_with('/')
}

/// Parses one help file's text (no file system). The `Err` is a reason that names the line.
pub(crate) fn parse_topic(topic: &str, text: &str) -> Result<HelpTopic, String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text).replace("\r\n", "\n");
    if text.split('\n').next() != Some("---") {
        return Err("line 1: the file must start with a line ---".to_string());
    }
    let mut fields = Fields::default();
    let mut offset = 0;
    let mut closing = None;
    for (index, raw) in text.split_inclusive('\n').enumerate() {
        let number = index + 1;
        let line = raw.strip_suffix('\n').unwrap_or(raw);
        offset += raw.len();
        if number == 1 {
            continue;
        }
        if line == "---" {
            closing = Some(number);
            break;
        }
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        fields.add(line).map_err(|reason| format!("line {number}: {reason}"))?;
    }
    let Some(closing) = closing else {
        return Err(format!("line {}: the front matter has no closing line ---", text.lines().count()));
    };
    let missing = |key: &str| format!("line {closing}: the key {key} is required");
    Ok(HelpTopic {
        topic: topic.to_string(),
        file: String::new(),
        title: fields.title.ok_or_else(|| missing("title"))?,
        summary: fields.summary.ok_or_else(|| missing("summary"))?,
        tags: fields.tags,
        order: fields.order,
        body: text.get(offset..).unwrap_or_default().to_string(),
        images: Vec::new(),
        hidden_when: fields.hidden_when,
    })
}

/// The keys of the front matter that were read.
#[derive(Default)]
struct Fields {
    seen: BTreeSet<&'static str>,
    title: Option<String>,
    summary: Option<String>,
    tags: Vec<String>,
    order: Option<i64>,
    hidden_when: Option<String>,
}

impl Fields {
    /// Reads the line `key: value`.
    fn add(&mut self, line: &str) -> Result<(), String> {
        let Some((key, value)) = line.split_once(':') else {
            return Err("this line is not \"key: value\"".to_string());
        };
        // As tinycld's `^(\w+):`: the key starts the line and the colon follows it, so an indented line is no key.
        let Some(known) = KEYS.iter().copied().find(|known| *known == key) else {
            let shown: String = key.chars().take(40).collect();
            return Err(format!("the key {shown:?} is not a help key ({})", KEYS.join(", ")));
        };
        if !self.seen.insert(known) {
            return Err(format!("the key {known} is repeated"));
        }
        match known {
            "title" => self.title = Some(text_of(known, value, 120)?),
            "summary" => self.summary = Some(text_of(known, value, 300)?),
            // As tinycld: an empty value is no tag and no order.
            "tags" if value.trim().is_empty() => self.tags = Vec::new(),
            "order" if value.trim().is_empty() => self.order = None,
            "tags" => self.tags = tags_of(value)?,
            "order" => self.order = Some(order_of(value)?),
            _ => self.hidden_when = Some(hidden_when_of(value)?),
        }
        Ok(())
    }
}

/// A value in single or double quotes (no escapes) or unquoted (trimmed).
fn scalar(value: &str) -> Result<String, String> {
    let value = value.trim();
    let Some(quote) = value.chars().next().filter(|c| matches!(c, '"' | '\'')) else {
        return Ok(value.to_string());
    };
    let rest = value.get(1..).unwrap_or_default();
    let Some(end) = rest.find(quote) else {
        return Err("the quote is not closed".to_string());
    };
    if !rest.get(end + 1..).unwrap_or_default().trim().is_empty() {
        return Err("there is text after the closing quote".to_string());
    }
    Ok(rest.get(..end).unwrap_or_default().to_string())
}

fn text_of(key: &str, value: &str, longest: usize) -> Result<String, String> {
    let text = scalar(value)?;
    let length = text.chars().count();
    if length == 0 || length > longest {
        return Err(format!("the key {key} must have 1 to {longest} characters"));
    }
    Ok(text)
}

fn order_of(value: &str) -> Result<i64, String> {
    let text = scalar(value)?;
    match text.parse::<i64>() {
        Ok(order) if (-1_000_000..=1_000_000).contains(&order) => Ok(order),
        _ => Err("the key order must be an integer from -1000000 to 1000000".to_string()),
    }
}

/// `pkg.<package>.<key>` or `!pkg.<package>.<key>`, as written (ruling 29).
fn hidden_when_of(value: &str) -> Result<String, String> {
    let text = scalar(value)?;
    let form = text
        .strip_prefix('!')
        .unwrap_or(&text)
        .strip_prefix("pkg.")
        .and_then(|rest| rest.split_once('.'))
        .is_some_and(|(package, key)| is_package_directory(package) && is_setting_key(key));
    if form { Ok(text) } else { Err("the key hiddenWhen must be pkg.<package>.<key> or !pkg.<package>.<key>".to_string()) }
}

/// The short key of a package setting: 1 to 3 parts of `[a-z][a-zA-Z0-9]*` joined by `.`, at most 48 bytes (ruling 2 of
/// plan mail-2). The same form is in `is_setting_key` of `ferrobase-packages` and `is_package_key` of `ferrobase-config`:
/// neither crate is a dependency of this one, so a change of the form changes all three.
fn is_setting_key(key: &str) -> bool {
    key.len() <= 48
        && key.split('.').count() <= 3
        && key.split('.').all(|part| {
            let mut bytes = part.bytes();
            matches!(bytes.next(), Some(b'a'..=b'z')) && bytes.all(|b| b.is_ascii_alphanumeric())
        })
}

/// `[a, "b c"]`: items split at the commas outside quotes, each trimmed and unquoted.
fn tags_of(value: &str) -> Result<Vec<String>, String> {
    let value = value.trim();
    let Some(inner) = value.strip_prefix('[').and_then(|rest| rest.strip_suffix(']')) else {
        return Err("the key tags must be a list in [ ]".to_string());
    };
    if inner.trim().is_empty() {
        return Ok(Vec::new());
    }
    let mut tags = Vec::new();
    for item in split_items(inner)? {
        let length = item.chars().count();
        if length == 0 || length > 40 {
            return Err("a tag must have 1 to 40 characters (an item of the list is empty or too long)".to_string());
        }
        tags.push(item);
    }
    if tags.len() > 16 {
        return Err("the key tags may have at most 16 tags".to_string());
    }
    Ok(tags)
}

/// The items of a list text. An item that begins with a quote runs to the closing quote, and only white space may follow.
fn split_items(inner: &str) -> Result<Vec<String>, String> {
    let mut items = Vec::new();
    let mut rest = inner;
    loop {
        let trimmed = rest.trim_start();
        let (item, after) = match trimmed.chars().next().filter(|c| matches!(c, '"' | '\'')) {
            Some(quote) => {
                let body = trimmed.get(1..).unwrap_or_default();
                let Some(end) = body.find(quote) else {
                    return Err("the quote of a tag is not closed".to_string());
                };
                let after = body.get(end + 1..).unwrap_or_default();
                let (spaces, tail) = after.split_at(after.find(',').unwrap_or(after.len()));
                if !spaces.trim().is_empty() {
                    return Err("there is text after the closing quote of a tag".to_string());
                }
                (body.get(..end).unwrap_or_default().to_string(), tail)
            }
            None => {
                let (item, tail) = trimmed.split_at(trimmed.find(',').unwrap_or(trimmed.len()));
                (item.trim().to_string(), tail)
            }
        };
        items.push(item);
        match after.strip_prefix(',') {
            Some(next) => rest = next,
            None => return Ok(items),
        }
    }
}

/// `body` without its fenced blocks and code spans, as tinycld's `CODE` pattern (```` ```[\s\S]*?``` ```` and
/// `` `[^`\n]*` ``) removes them (fact T2).
fn without_code(body: &str) -> String {
    let mut out = String::with_capacity(body.len());
    let mut rest = body;
    while let Some(at) = rest.find('`') {
        out.push_str(rest.get(..at).unwrap_or_default());
        let from = rest.get(at..).unwrap_or_default();
        if let Some(inner) = from.strip_prefix("```")
            && let Some(end) = inner.find("```")
        {
            rest = inner.get(end + 3..).unwrap_or_default();
            continue;
        }
        let after = from.get(1..).unwrap_or_default();
        match after.find(['`', '\n']) {
            Some(end) if after.get(end..).is_some_and(|tail| tail.starts_with('`')) => rest = after.get(end + 1..).unwrap_or_default(),
            _ => {
                out.push('`');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// The `help://<package>:<topic>` links of a body, outside code spans and fenced blocks, in text order.
pub(crate) fn help_links(body: &str) -> Vec<String> {
    let text = without_code(body);
    let mut links = Vec::new();
    let mut rest = text.as_str();
    while let Some(at) = rest.find("](help://") {
        let url = rest.get(at + 2..).unwrap_or_default();
        rest = url;
        if let Some(end) = url.find([')', '\n'])
            && url.get(end..).is_some_and(|tail| tail.starts_with(')'))
        {
            // A link may have a title after white space (`[a](help://n:t "Title")`): the target ends before it.
            let target = url.get(..end).unwrap_or_default();
            links.push(target.split_whitespace().next().unwrap_or_default().to_string());
        }
    }
    links
}

/// The relative image refs of a body (`![alt](ref)`), outside code spans and fenced blocks, as written (tinycld's
/// `IMAGE_REF`: the first part of the target up to a space, `)` or `>`). A ref with a scheme or a leading `/` is left out.
pub(crate) fn image_refs(body: &str) -> Vec<String> {
    let text = without_code(body);
    let mut refs = Vec::new();
    let mut rest = text.as_str();
    while let Some(at) = rest.find("![") {
        let after = rest.get(at + 2..).unwrap_or_default();
        rest = after;
        let Some(close) = after.find(']') else { break };
        let Some(target) = after.get(close + 1..).and_then(|tail| tail.strip_prefix('(')) else { continue };
        let target = target.trim_start();
        let target = target.strip_prefix('<').unwrap_or(target);
        let end = target.find(|c: char| c == ')' || c == '>' || c.is_whitespace()).unwrap_or(target.len());
        let reference = target.get(..end).unwrap_or_default();
        if !reference.is_empty() && is_relative_ref(reference) {
            refs.push(reference.to_string());
        }
    }
    refs
}

/// The topics of each package, each package's topics by id: the order in which the checks look for their first error.
fn by_id(topics: &BTreeMap<String, Vec<HelpTopic>>) -> impl Iterator<Item = (&str, &HelpTopic)> {
    topics.iter().flat_map(|(package, list)| {
        let mut sorted: Vec<&HelpTopic> = list.iter().collect();
        sorted.sort_by(|a, b| a.topic.cmp(&b.topic));
        sorted.into_iter().map(move |topic| (package.as_str(), topic))
    })
}

/// Checks each `help://` link of each topic of `topics` (by package) against the topic ids of the set (ruling 22).
///
/// # Errors
/// `BuildError::HelpLink { file, link }` (`help_link_unknown`), the first in (package, topic, text) order.
pub(crate) fn check_help_links(topics: &BTreeMap<String, Vec<HelpTopic>>) -> Result<(), BuildError> {
    for (_, topic) in by_id(topics) {
        for link in help_links(&topic.body) {
            let target = link.strip_prefix("help://").unwrap_or(&link);
            let known = target
                .split_once(':')
                .is_some_and(|(other, id)| topics.get(other).is_some_and(|list| list.iter().any(|candidate| candidate.topic == id)));
            if !known {
                return Err(BuildError::HelpLink {
                    file: topic.file.clone(),
                    link: printable(&link.chars().take(200).collect::<String>()),
                });
            }
        }
    }
    Ok(())
}

/// The `{{<name>}}` tokens of a body (the whole body, code included), in text order. A token is `{{` + a name that
/// matches `^[a-z][a-z0-9-]{0,31}$` + `}}`; any other text between the braces is text.
pub(crate) fn help_tokens_of(body: &str) -> Vec<String> {
    let bytes = body.as_bytes();
    let mut tokens = Vec::new();
    let mut at = 0;
    while at + 1 < bytes.len() {
        if !bytes.get(at..).is_some_and(|rest| rest.starts_with(b"{{")) {
            at += 1;
            continue;
        }
        let start = at + 2;
        let length = bytes
            .get(start..)
            .unwrap_or_default()
            .iter()
            .take_while(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || **b == b'-')
            .count();
        let end = start + length;
        let name = body.get(start..end).unwrap_or_default();
        let valid = name.as_bytes().first().is_some_and(u8::is_ascii_lowercase) && length <= 32;
        if valid && bytes.get(end..).is_some_and(|rest| rest.starts_with(b"}}")) {
            tokens.push(name.to_string());
            at = end + 2;
        } else {
            at += 1;
        }
    }
    tokens
}

/// Ruling 23: the declared tokens of the set (`help_token_taken` when two packages declare one name), then each token of
/// each topic is `server-host` or declared.
///
/// # Errors
/// `BuildError::HelpTokenTaken { token, packages }` (`help_token_taken`); `BuildError::HelpToken { file, token }`
/// (`help_token_unknown`), the first in (package, topic, text) order.
pub(crate) fn check_help_tokens(packages: &[ClientPackage], topics: &BTreeMap<String, Vec<HelpTopic>>) -> Result<(), BuildError> {
    let mut declared: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for package in packages {
        if package.help_tokens.contains_key(SERVER_HOST) {
            // The token of the shell: no package may give it another value.
            return Err(BuildError::HelpTokenTaken {
                token: SERVER_HOST.to_string(),
                packages: vec![BUILT_IN.to_string(), package.name.clone()],
            });
        }
        for token in package.help_tokens.keys() {
            declared.entry(token).or_default().push(&package.name);
        }
    }
    for (token, owners) in &mut declared {
        owners.sort_unstable();
        if owners.len() > 1 {
            return Err(BuildError::HelpTokenTaken {
                token: (*token).to_string(),
                packages: owners.iter().map(|name| (*name).to_string()).collect(),
            });
        }
    }
    for (_, topic) in by_id(topics) {
        for token in help_tokens_of(&topic.body) {
            if token != SERVER_HOST && !declared.contains_key(token.as_str()) {
                return Err(BuildError::HelpToken { file: topic.file.clone(), token });
            }
        }
    }
    Ok(())
}

/// Rulings 29 and 34: each `hiddenWhen` names (with an optional `!`) a `config_bools` key of the topic's own package.
///
/// # Errors
/// `BuildError::HelpCondition { file, setting }` (`help_condition_unknown`).
pub(crate) fn check_help_conditions(packages: &[ClientPackage], topics: &BTreeMap<String, Vec<HelpTopic>>) -> Result<(), BuildError> {
    for (package, topic) in by_id(topics) {
        let Some(when) = &topic.hidden_when else { continue };
        let setting = when.strip_prefix('!').unwrap_or(when);
        let own = format!("pkg.{package}.");
        let known = setting.starts_with(&own)
            && packages.iter().any(|candidate| candidate.name == package && candidate.config_bools.iter().any(|key| key == setting));
        if !known {
            return Err(BuildError::HelpCondition { file: topic.file.clone(), setting: when.clone() });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
