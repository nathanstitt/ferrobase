//! A scanner of the crate's source for the signature test of `tests/authority.rs`: each public function that
//! can reach rows, keyed by its module path and name. It is a small lexer, not a Rust parser (the crate has no
//! parser in its dev dependencies, and the test adds none): it blanks comments and string and char literals,
//! counts braces, and reads the items at the level of a file, of an inline `mod` and of an `impl` block.
use std::path::Path;

/// One function that the scan found.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    /// The module path and the name: `database::replace_database_id`, `server_read::Database::get_record`.
    pub key: String,
    /// The text of the item from its qualifiers to its body, with comments and literals blanked.
    pub signature: String,
}

/// The names whose mention in a signature makes a public function an entry.
const ROW_TYPES: [&str; 4] = ["Database", "Connection", "Transaction", "Collection"];

/// The text with each comment and each string, raw string and char literal replaced by spaces (a newline
/// stays), so that a brace in them does not count. A lifetime (`'a`) stays.
pub fn blank_literals(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let blank = |c: char| if c == '\n' { '\n' } else { ' ' };
    let ident = |c: char| c.is_alphanumeric() || c == '_';
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        if c == '/' && next == Some('/') {
            while i < chars.len() && chars[i] != '\n' {
                out.push(' ');
                i += 1;
            }
            continue;
        }
        if c == '/' && next == Some('*') {
            let mut depth = 0;
            while i < chars.len() {
                if chars[i] == '/' && chars.get(i + 1) == Some(&'*') {
                    depth += 1;
                    out.push_str("  ");
                    i += 2;
                } else if chars[i] == '*' && chars.get(i + 1) == Some(&'/') {
                    depth -= 1;
                    out.push_str("  ");
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    out.push(blank(chars[i]));
                    i += 1;
                }
            }
            continue;
        }
        // A raw string: `r"…"`, `r#"…"#`, also after `b`.
        let before = if i == 0 { None } else { Some(chars[i - 1]) };
        let starts_word = before.is_none_or(|b| !ident(b) || (b == 'b' && (i < 2 || !ident(chars[i - 2]))));
        if c == 'r' && starts_word && matches!(next, Some('"' | '#')) {
            let hashes = chars[i + 1..].iter().take_while(|c| **c == '#').count();
            if chars.get(i + 1 + hashes) == Some(&'"') {
                let close: Vec<char> = std::iter::once('"').chain(std::iter::repeat_n('#', hashes)).collect();
                out.push('r');
                i += 2 + hashes;
                out.push_str(&" ".repeat(hashes + 1));
                while i < chars.len() && !chars[i..].starts_with(&close) {
                    out.push(blank(chars[i]));
                    i += 1;
                }
                out.push_str(&" ".repeat(close.len()));
                i += close.len();
                continue;
            }
        }
        if c == '"' {
            out.push(' ');
            i += 1;
            while i < chars.len() {
                if chars[i] == '\\' {
                    out.push_str("  ");
                    i += 2;
                    continue;
                }
                if chars[i] == '"' {
                    out.push(' ');
                    i += 1;
                    break;
                }
                out.push(blank(chars[i]));
                i += 1;
            }
            continue;
        }
        if c == '\'' {
            // `'\…'` and `'x'` are char literals; `'a` with no closing quote is a lifetime.
            if next == Some('\\') {
                out.push(' ');
                i += 1;
                while i < chars.len() && chars[i] != '\'' {
                    out.push(' ');
                    i += if chars[i] == '\\' { 2 } else { 1 };
                }
                out.push(' ');
                i += 1;
                continue;
            }
            if chars.get(i + 2) == Some(&'\'') {
                out.push_str("   ");
                i += 3;
                continue;
            }
        }
        out.push(c);
        i += 1;
    }
    out
}

/// The words of `text` (identifiers and keywords), in order.
fn words(text: &str) -> Vec<&str> {
    text.split(|c: char| !(c.is_alphanumeric() || c == '_')).filter(|word| !word.is_empty()).collect()
}

/// The item text without its attributes (`#[…]`, `#![…]`).
fn without_attributes(item: &str) -> String {
    let mut out = String::new();
    let mut depth = 0_usize;
    let mut chars = item.chars().peekable();
    while let Some(c) = chars.next() {
        if depth == 0 && c == '#' && matches!(chars.peek(), Some('[' | '!')) {
            depth = 0;
            for d in chars.by_ref() {
                match d {
                    '[' => depth += 1,
                    ']' => {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                    _ => {}
                }
            }
            continue;
        }
        out.push(c);
    }
    out
}

/// What a `{` opens.
enum Frame {
    /// An inline module: its name.
    Mod(String),
    /// An impl block: whether its self type is `Database`, and whether it implements a trait.
    Impl { database: bool, of_trait: bool },
    /// Anything else (a function body, a struct, a trait, an expression).
    Other,
}

/// True when the qualifiers before `fn` (or `mod`) hold a bare `pub` (not `pub(crate)` and the like).
fn is_pub(item: &str) -> bool {
    let mut rest = item;
    while let Some(at) = rest.find("pub") {
        let after = rest[at + 3..].trim_start();
        let before_ok = at == 0 || !rest[..at].ends_with(|c: char| c.is_alphanumeric() || c == '_');
        let after_word = rest[at + 3..].starts_with(|c: char| c.is_alphanumeric() || c == '_');
        if before_ok && !after_word && !after.starts_with('(') {
            return true;
        }
        rest = &rest[at + 3..];
    }
    false
}

/// The self type of an impl header: the word after `for` for a trait impl, else the first word after `impl`
/// and its generic parameters.
fn impl_self_type(header: &str) -> (String, bool) {
    let header = header.split(" where ").next().unwrap_or(header);
    let list = words(header);
    if let Some(at) = list.iter().position(|word| *word == "for") {
        return (list.get(at + 1).map(ToString::to_string).unwrap_or_default(), true);
    }
    let after = header.split_once("impl").map_or("", |(_, rest)| rest).trim_start();
    // Skip `<…>` after `impl`.
    let after = if after.starts_with('<') {
        let mut depth = 0;
        let end = after
            .char_indices()
            .find(|(_, c)| {
                match c {
                    '<' => depth += 1,
                    '>' => depth -= 1,
                    _ => {}
                }
                depth == 0
            })
            .map_or(after.len(), |(index, _)| index + 1);
        &after[end..]
    } else {
        after
    };
    (words(after).first().map(ToString::to_string).unwrap_or_default(), false)
}

/// The entries of one file whose module path is `module` (empty for the crate root), and the inline modules
/// that are not `pub` (as full paths). An entry is: each `pub fn` (any qualifier) of an inherent `impl` of
/// `Database` (any header), each `fn` of a trait impl for `Database`, and each other `pub fn` whose
/// signature names `Database`, `Connection`, `Transaction` or `Collection`. A function in a function body is
/// not an item and is not read.
pub fn scan_file(module: &str, text: &str) -> (Vec<Entry>, Vec<String>) {
    let skeleton = blank_literals(text);
    let mut frames: Vec<Frame> = Vec::new();
    let mut entries = Vec::new();
    let mut private_mods = Vec::new();
    let mut item_start = 0;
    let at_item_level = |frames: &[Frame]| frames.last().is_none_or(|frame| !matches!(frame, Frame::Other));
    let path_of = |frames: &[Frame]| {
        let mut parts: Vec<String> = module.split("::").filter(|part| !part.is_empty()).map(ToString::to_string).collect();
        parts.extend(frames.iter().filter_map(|frame| match frame {
            Frame::Mod(name) => Some(name.clone()),
            _ => None,
        }));
        parts
    };
    for (index, c) in skeleton.char_indices() {
        match c {
            '{' | ';' if at_item_level(&frames) => {
                let item = without_attributes(&skeleton[item_start..index]);
                let list = words(&item);
                let kind =
                    list.iter().find(|word| matches!(**word, "fn" | "impl" | "mod" | "trait" | "struct" | "enum" | "union")).copied();
                match kind {
                    Some("fn") => {
                        let name = list.iter().skip_while(|word| **word != "fn").nth(1).copied().unwrap_or_default();
                        let signature = item.split_whitespace().collect::<Vec<_>>().join(" ");
                        let in_impl = match frames.last() {
                            Some(Frame::Impl { database, of_trait }) => Some((*database, *of_trait)),
                            _ => None,
                        };
                        let mut parts = path_of(&frames);
                        let take = match in_impl {
                            Some((true, true)) => true,
                            Some((true, false)) => is_pub(&item),
                            _ => is_pub(&item) && words(&item).iter().any(|word| ROW_TYPES.contains(word)),
                        };
                        if in_impl.is_some_and(|(database, _)| database) {
                            parts.push("Database".into());
                        }
                        parts.push(name.to_string());
                        if take {
                            entries.push(Entry { key: parts.join("::"), signature });
                        }
                        if c == '{' {
                            frames.push(Frame::Other);
                        }
                    }
                    Some("impl") if c == '{' => {
                        let (self_type, of_trait) = impl_self_type(&item.split_whitespace().collect::<Vec<_>>().join(" "));
                        frames.push(Frame::Impl { database: self_type == "Database", of_trait });
                    }
                    Some("mod") => {
                        let name = list.iter().skip_while(|word| **word != "mod").nth(1).copied().unwrap_or_default().to_string();
                        if !is_pub(&item) {
                            let mut parts = path_of(&frames);
                            parts.push(name.clone());
                            private_mods.push(parts.join("::"));
                        }
                        if c == '{' {
                            frames.push(Frame::Mod(name));
                        }
                    }
                    _ if c == '{' => frames.push(Frame::Other),
                    _ => {}
                }
                item_start = index + 1;
            }
            '{' => frames.push(Frame::Other),
            '}' => {
                frames.pop();
                if at_item_level(&frames) {
                    item_start = index + 1;
                }
            }
            _ => {}
        }
    }
    (entries, private_mods)
}

/// The module path of a file under `src`: `database.rs` is `database`, `a/b.rs` and `a/b/mod.rs` are `a::b`,
/// `lib.rs` is the root (empty).
pub fn module_path(src: &Path, file: &Path) -> String {
    let relative = file.strip_prefix(src).unwrap_or(file).with_extension("");
    let mut parts: Vec<String> = relative.iter().map(|part| part.to_string_lossy().to_string()).collect();
    if parts.last().is_some_and(|last| last == "mod" || last == "lib") {
        parts.pop();
    }
    parts.join("::")
}

/// Each `.rs` file under `dir`, in sub-directories too, in path order.
pub fn rust_files(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut files = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                files.push(path);
            }
        }
    }
    files.sort();
    files
}

/// The entries of the crate under `src` that a user of the crate can reach: each method of `Database` (the type
/// is public in each module), and each free function whose module path has no private module, or that
/// `lib.rs` exports by name from its private module.
pub fn scan_crate(src: &Path) -> Vec<Entry> {
    let lib = std::fs::read_to_string(src.join("lib.rs")).unwrap();
    let mut entries = Vec::new();
    let mut private = Vec::new();
    for file in rust_files(src) {
        let module = module_path(src, &file);
        let (found, private_mods) = scan_file(&module, &std::fs::read_to_string(&file).unwrap());
        entries.extend(found);
        private.extend(private_mods);
    }
    entries
        .into_iter()
        .filter(|entry| {
            if entry.key.contains("::Database::") || entry.key.starts_with("Database::") {
                return true;
            }
            let parts: Vec<&str> = entry.key.split("::").collect();
            let name = parts.last().copied().unwrap_or_default();
            let hidden = (1..parts.len()).find(|end| private.contains(&parts[..*end].join("::")));
            match hidden {
                None => true,
                Some(end) => {
                    let module = parts[..end].join("::");
                    lib.split(&format!("pub use {module}::"))
                        .skip(1)
                        .any(|block| block.split(';').next().is_some_and(|block| words(block).contains(&name)))
                }
            }
        })
        .collect()
}

#[test]
fn the_scanner_finds_each_form_of_a_public_entry() {
    let source = r##"
pub const fn a(db: &Database) {}
pub async fn b(conn: &Connection) {}
pub unsafe fn c(tx: &rusqlite::Transaction<'_>) {}
pub extern "C" fn d(collection: &Collection) {}
pub(crate) fn hidden(conn: &Connection) {}
pub fn unrelated(name: &CollectionName) -> String { format!("{{ }} {name}") }
fn private(conn: &Connection) {}
impl<'a> Database {
    pub fn generic(&self) -> &'a str { let c = '{'; "}" }
    fn not_pub(&self) {}
}
impl Database where Self: Sized {
    #[must_use]
    pub fn with_where(&self) { fn inner(conn: &Connection) {} }
}
impl Clone for Database {
    fn clone(&self) -> Self { todo!("}}") }
}
impl Other {
    pub fn other_method(&self, conn: &Connection) {}
    pub fn plain(&self) {}
}
/* a { brace in a comment */
// another { brace
pub mod inner {
    pub fn nested(db: &Database) {}
}
mod tests {
    pub fn in_tests(db: &Database) {}
}
const RAW: &str = r#"{ pub fn fake(db: &Database) {} "#;
"##;
    let (entries, private) = scan_file("a::b", source);
    let keys: Vec<&str> = entries.iter().map(|entry| entry.key.as_str()).collect();
    assert_eq!(
        keys,
        vec![
            "a::b::a",
            "a::b::b",
            "a::b::c",
            "a::b::d",
            "a::b::Database::generic",
            "a::b::Database::with_where",
            "a::b::Database::clone",
            "a::b::other_method",
            "a::b::inner::nested",
            "a::b::tests::in_tests",
        ]
    );
    assert_eq!(private, vec!["a::b::tests".to_string()]);
    let src = Path::new("/x/src");
    assert_eq!(module_path(src, Path::new("/x/src/lib.rs")), "");
    assert_eq!(module_path(src, Path::new("/x/src/a/b.rs")), "a::b");
    assert_eq!(module_path(src, Path::new("/x/src/a/b/mod.rs")), "a::b");
}

#[test]
fn rust_files_walks_sub_directories() {
    let dir = ferrobase_testlog::private_tempdir();
    std::fs::create_dir_all(dir.path().join("a/b")).unwrap();
    for file in ["lib.rs", "a/mod.rs", "a/b/c.rs", "a/notes.txt"] {
        std::fs::write(dir.path().join(file), "").unwrap();
    }
    let found: Vec<String> = rust_files(dir.path()).iter().map(|path| module_path(dir.path(), path)).collect();
    assert_eq!(found, vec!["a::b::c", "a", ""]);
}
