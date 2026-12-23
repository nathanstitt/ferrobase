//! The `exports` map of a package's `package.json` (spec 14.4.1, rulings 2 and 3 of plan package-imports): the
//! public entries of a package, read with Node's rule and fewer conditions.
use serde_json::Value;

/// The most keys of one map.
const MAX_KEYS: usize = 256;
/// The most bytes of a key and of the static text of a target.
const MAX_TEXT: usize = 255;
/// The most items of one array target.
const MAX_ARRAY: usize = 16;
/// The most levels of conditions objects and arrays in one target.
const MAX_NESTING: usize = 4;
/// The most bytes of a substituted path.
const MAX_PATH: usize = 1024;

/// The public entries of a package: each key (`.` or `./…`) with its targets after the conditions, in the order that
/// the build tries them. A key that gives no target (`null`) has an empty list: it publishes nothing, and it hides the
/// paths that it matches from a shorter pattern.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PackageExports {
    /// Each key with its targets, in the order of the map.
    pub entries: Vec<(String, Vec<String>)>,
    /// Each key that gives no target but has `types` targets, with them, in the order of the map. Only `ferrobase types`
    /// reads them: a type-only import is erased before the build resolves it (spec 14.4.4), so it must still type-check.
    pub type_targets: Vec<(String, Vec<String>)>,
}

/// Why an `exports` map is refused (the code `package_exports`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportsError {
    /// The key whose value is refused; `None` for the shape of the whole map.
    pub key: Option<String>,
    /// What is wrong.
    pub message: String,
}

impl std::fmt::Display for ExportsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.key {
            Some(key) => write!(f, "exports[{key:?}]: {}", self.message),
            None => write!(f, "exports: {}", self.message),
        }
    }
}

impl std::error::Error for ExportsError {}

/// Reads the value of `exports` (ruling 2). A string, an array or a conditions object at the top stands for
/// `{".": value}`.
///
/// # Errors
///
/// [`ExportsError`] for a map that is not the shape of ruling 2.
pub fn parse_exports(value: &Value) -> Result<PackageExports, ExportsError> {
    let whole = |message: String| ExportsError { key: None, message };
    let map: Vec<(&str, &Value)> = match value {
        Value::Object(object) => {
            let dotted = object.keys().filter(|key| key.starts_with('.')).count();
            if dotted == 0 {
                // A conditions object for `.`; a key that is no condition is a key with no `./`.
                if let Some(other) = object.keys().find(|key| !is_condition(key)) {
                    return Err(ExportsError {
                        key: Some(other.clone()),
                        message: "a key is . or starts with ./ (or the map is one conditions object of import and default)".to_string(),
                    });
                }
                vec![(".", value)]
            } else if dotted == object.len() {
                object.iter().map(|(key, value)| (key.as_str(), value)).collect()
            } else {
                let other = object.keys().find(|key| !key.starts_with('.')).cloned();
                return Err(ExportsError {
                    key: other,
                    message: "the map mixes keys that start with ./ and conditions; give only ./ keys".to_string(),
                });
            }
        }
        Value::String(_) | Value::Array(_) => vec![(".", value)],
        _ => return Err(whole("must be a string, an array or an object".to_string())),
    };
    if map.len() > MAX_KEYS {
        return Err(whole(format!("has {} keys; at most {MAX_KEYS}", map.len())));
    }
    let mut entries = Vec::with_capacity(map.len());
    let mut type_targets = Vec::new();
    for (key, value) in map {
        let refuse = |message: String| ExportsError { key: Some(key.to_string()), message };
        check_key(key).map_err(refuse)?;
        let mut targets = Vec::new();
        collect_targets(value, 0, &mut targets).map_err(refuse)?;
        if !key.contains('*') && targets.iter().any(|target| target.contains('*')) {
            return Err(refuse("a target has a * and its key has none".to_string()));
        }
        // A key with no target (`null`, or only ignored conditions) stays: it still wins the match, so it keeps its
        // subpaths from a shorter pattern (Node).
        if targets.is_empty() {
            let mut types = Vec::new();
            collect_types(value, &mut types);
            // A `types` target is no target of the build, so a bad one is left out, not refused: the key then has none.
            types.retain(|target| check_text(target, "target").is_ok() && (key.contains('*') || !target.contains('*')));
            if !types.is_empty() {
                type_targets.push((key.to_string(), types));
            }
        }
        entries.push((key.to_string(), targets));
    }
    Ok(PackageExports { entries, type_targets })
}

/// The `types` targets of a value that [`collect_targets`] has read (so its nesting is in bounds): each string under a
/// `types` condition, also in an array or in the conditions of a `types` object, and in the conditions and arrays that
/// `import` and `default` hold. The conditions are read in object order, as Node and TypeScript read them.
fn collect_types(value: &Value, out: &mut Vec<String>) {
    collect_types_in(value, false, out);
}

/// [`collect_types`]; `in_types`: the value is under a `types` condition, so its strings are targets.
fn collect_types_in(value: &Value, in_types: bool, out: &mut Vec<String>) {
    match value {
        Value::String(target) if in_types => out.push(target.clone()),
        Value::Array(items) => items.iter().take(MAX_ARRAY).for_each(|item| collect_types_in(item, in_types, out)),
        Value::Object(conditions) => {
            for (name, value) in conditions {
                match name.as_str() {
                    "types" => collect_types_in(value, true, out),
                    "import" | "default" => collect_types_in(value, in_types, out),
                    _ => {}
                }
            }
        }
        Value::String(_) | Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

/// A key: `.` or `./…`, at most one `*`, no `/` at the end, and the text rules of [`check_text`].
fn check_key(key: &str) -> Result<(), String> {
    if key == "." {
        return Ok(());
    }
    if key.ends_with('/') {
        return Err("a key that ends with / (the old folder form) is not read; give a pattern with *".to_string());
    }
    check_text(key, "key")
}

/// The static text of a key or a target: `./…`, 1 to 255 bytes, at most one `*`, no `\`, `?` or `#`, and parts that
/// are not empty, `.`, `..`, dot-first or `node_modules`.
fn check_text(text: &str, what: &str) -> Result<(), String> {
    if text.is_empty() || text.len() > MAX_TEXT {
        return Err(format!("a {what} has 1 to {MAX_TEXT} bytes"));
    }
    if text.matches('*').count() > 1 {
        return Err(format!("a {what} has at most one *"));
    }
    if text.contains(['?', '#']) {
        return Err(format!("a {what} has no ? or #"));
    }
    check_parts(text).map_err(|why| format!("the {what} {text:?} {why}"))
}

/// The parts of a path `./…`: no `\`, and no part that is empty, `.`, `..`, dot-first or `node_modules`.
fn check_parts(path: &str) -> Result<(), &'static str> {
    let Some(rest) = path.strip_prefix("./") else { return Err("does not start with ./") };
    if path.contains(['\\', '\0']) {
        return Err("has a \\");
    }
    for part in rest.split('/') {
        if part.is_empty() {
            return Err("has an empty part");
        }
        if part.starts_with('.') {
            return Err("has a part that starts with . (., .. or a hidden name)");
        }
        // Node's check ignores case, and a case-insensitive file system opens `NODE_MODULES` as `node_modules`.
        if part.eq_ignore_ascii_case("node_modules") {
            return Err("has a part node_modules");
        }
    }
    Ok(())
}

/// Whether `name` is a condition that the build reads (`import`, `default`) or ignores (`types`, `require`, `node`).
fn is_condition(name: &str) -> bool {
    matches!(name, "import" | "default" | "types" | "require" | "node")
}

/// The targets of `value` at the nesting `depth`, in order, added to `out`.
fn collect_targets(value: &Value, depth: usize, out: &mut Vec<String>) -> Result<(), String> {
    match value {
        Value::String(target) => {
            check_text(target, "target")?;
            out.push(target.clone());
            Ok(())
        }
        Value::Array(items) => {
            if depth >= MAX_NESTING {
                return Err(format!("the targets nest more than {MAX_NESTING} levels"));
            }
            if items.len() > MAX_ARRAY {
                return Err(format!("an array of targets has {} items; at most {MAX_ARRAY}", items.len()));
            }
            items.iter().try_for_each(|item| collect_targets(item, depth + 1, out))
        }
        Value::Object(conditions) => {
            if depth >= MAX_NESTING {
                return Err(format!("the targets nest more than {MAX_NESTING} levels"));
            }
            if let Some(other) = conditions.keys().find(|name| !is_condition(name)) {
                return Err(format!(
                    "the condition {other:?} is not read; the conditions are import and default (types, require and node are ignored)"
                ));
            }
            for name in ["import", "default"] {
                if let Some(value) = conditions.get(name) {
                    collect_targets(value, depth + 1, out)?;
                }
            }
            Ok(())
        }
        // Node's `null`: no target here. As a key's value it keeps the subpath private; in an array or a conditions
        // object the build moves on to the next item.
        Value::Null => Ok(()),
        Value::Bool(_) | Value::Number(_) => Err("a target is a string, an array, a conditions object or null".to_string()),
    }
}

/// The substituted targets of `entry` (`"."` or `"./…"`), in order (ruling 3): an exact key first, else the pattern
/// with the longest text before `*`, then the longest key, then the first in byte order; the capture (at least one
/// byte, `/` included) replaces the `*` of each target. `None`: no key matches, the key that wins has no target, or a
/// substituted path is refused.
pub(crate) fn match_export(exports: &PackageExports, entry: &str) -> Option<Vec<String>> {
    let (targets, capture) = match exports.entries.iter().find(|(key, _)| !key.contains('*') && key == entry) {
        Some((_, targets)) => (targets, ""),
        None => {
            let mut best: Option<(&str, &Vec<String>, &str)> = None;
            for (key, targets) in &exports.entries {
                let Some((prefix, suffix)) = key.split_once('*') else { continue };
                if entry.len() <= prefix.len() + suffix.len() || !entry.starts_with(prefix) || !entry.ends_with(suffix) {
                    continue;
                }
                let capture = &entry[prefix.len()..entry.len() - suffix.len()];
                let better = best.is_none_or(|(known, _, _)| {
                    let known_prefix = known.split_once('*').map_or(known.len(), |(p, _)| p.len());
                    (prefix.len(), key.len(), std::cmp::Reverse(key.as_str())) > (known_prefix, known.len(), std::cmp::Reverse(known))
                });
                if better {
                    best = Some((key, targets, capture));
                }
            }
            let (_, targets, capture) = best?;
            (targets, capture)
        }
    };
    // The key that wins has no target (`null`): the path is private, as a path that no key matches.
    if targets.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(targets.len());
    for target in targets {
        let path = target.replacen('*', capture, 1);
        if !path_is_inside(&path) {
            return None;
        }
        out.push(path);
    }
    Some(out)
}

/// Whether a path `./…` that the build reads (a substituted target, or the path of a self-import) stays in its
/// package: at most 1024 bytes, no `?` or `#`, and the part rules of the static text.
pub(crate) fn path_is_inside(path: &str) -> bool {
    // No `?` or `#`, as in the static text: the resolver would read them as a query or a fragment.
    path.len() <= MAX_PATH && !path.contains(['?', '#']) && check_parts(path).is_ok()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn entries(value: &Value) -> Vec<(String, Vec<String>)> {
        parse_exports(value).unwrap_or_else(|error| panic!("{value}: {error}")).entries
    }

    fn pair(key: &str, targets: &[&str]) -> (String, Vec<String>) {
        (key.to_string(), targets.iter().map(|t| (*t).to_string()).collect())
    }

    #[test]
    fn a_map_parses_as_node_reads_it() {
        assert_eq!(
            entries(&json!({"./ui/*": "./ui/*.tsx", "./forms": "./forms/index.ts", "./lib/*": "./lib/*"})),
            [pair("./ui/*", &["./ui/*.tsx"]), pair("./forms", &["./forms/index.ts"]), pair("./lib/*", &["./lib/*"])]
        );
        assert_eq!(entries(&json!("./index.ts")), [pair(".", &["./index.ts"])]);
        assert_eq!(entries(&json!({"import": "./a.ts"})), [pair(".", &["./a.ts"])]);
        assert_eq!(entries(&json!({"./x": ["./x.tsx", "./x.ts"]})), [pair("./x", &["./x.tsx", "./x.ts"])]);
        assert_eq!(
            entries(
                &json!({"./x": {"types": "./x.d.ts", "require": "./c.cjs", "node": "./d.js", "import": "./a.ts", "default": "./b.ts"}})
            ),
            [pair("./x", &["./a.ts", "./b.ts"])]
        );
        assert_eq!(entries(&json!({"./x": {"default": "./b.ts", "import": "./a.ts"}})), [pair("./x", &["./a.ts", "./b.ts"])]);
        assert_eq!(entries(&json!({"./x": {"import": {"default": "./a.ts"}}})), [pair("./x", &["./a.ts"])]);
        // A key with no target stays in the map: it publishes nothing and hides its subpaths from a shorter pattern. Its
        // `types` target is kept for `ferrobase types` only (fix round 2 of Task 8b); a bad one is left out.
        let types_only =
            parse_exports(&json!({"./t": {"types": "./t.d.ts"}, "./b": {"types": "../b.d.ts"}, "./c": {"types": "./c/*.d.ts"}}))
                .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(types_only.entries, [pair("./t", &[]), pair("./b", &[]), pair("./c", &[])]);
        assert_eq!(types_only.type_targets, [pair("./t", &["./t.d.ts"])]);
        // Fix round 3: the conditions are read in object order, and a `types` object is read by its conditions.
        let ordered = map(json!({
            "./o": {"import": {"types": "./i.d.ts"}, "types": "./o.d.ts"},
            "./n": {"types": {"require": "./n.d.cts", "import": "./n.d.mts", "default": "./n.d.ts"}}
        }));
        assert_eq!(ordered.type_targets, [pair("./o", &["./i.d.ts", "./o.d.ts"]), pair("./n", &["./n.d.mts", "./n.d.ts"])]);
        let both = map(json!({"./x": {"types": "./x.d.ts", "import": "./x.ts"}}));
        assert_eq!(both.type_targets, Vec::<(String, Vec<String>)>::new());
        assert_eq!(entries(&json!({"./old/*": "./legacy.ts"})), [pair("./old/*", &["./legacy.ts"])]);
        // Four levels are read; the positive control of the nesting refusal below.
        assert_eq!(entries(&json!({"./n": {"import": {"import": {"import": {"default": "./n.ts"}}}}})), [pair("./n", &["./n.ts"])]);
        let sixteen: Vec<String> = (0..16).map(|i| format!("./a{i}.ts")).collect();
        assert_eq!(entries(&json!({"./a": sixteen})).len(), 1);
        let many: serde_json::Map<String, Value> = (0..256).map(|i| (format!("./k{i}"), json!("./k.ts"))).collect();
        assert_eq!(entries(&Value::Object(many)).len(), 256);
        let long_key = format!("./{}", "k".repeat(253));
        assert_eq!(entries(&json!({ long_key.clone(): "./k.ts" })), [pair(&long_key, &["./k.ts"])]);
    }

    #[test]
    fn a_bad_map_is_package_exports() {
        let refused = |value: Value, key: Option<&str>| {
            let error = parse_exports(&value).err().unwrap_or_else(|| panic!("{value} was taken"));
            assert_eq!(error.key.as_deref(), key, "{value}: {error}");
        };
        refused(json!({"ui/x": "./a.ts"}), Some("ui/x"));
        refused(json!({"": "./a.ts"}), Some(""));
        for target in [
            "ui/x",
            "../x",
            "/x",
            "./a/../b",
            "./a/./b",
            "./a//b",
            "./.h/x",
            "./node_modules/x",
            "./Node_Modules/x",
            "./a\\b",
            "./a?x",
            "./a#x",
            "./",
        ] {
            refused(json!({ "./a": target }), Some("./a"));
        }
        refused(json!({"./a/*/*": "./a/*"}), Some("./a/*/*"));
        refused(json!({"./b/*": "./b/*/*"}), Some("./b/*"));
        refused(json!({"./a": "./b/*"}), Some("./a"));
        refused(json!({"./ui/": "./ui/"}), Some("./ui/"));
        refused(json!({"./a": {"browser": "./a.ts"}}), Some("./a"));
        refused(json!({"./n": {"import": {"import": {"import": {"import": {"default": "./n.ts"}}}}}}), Some("./n"));
        let seventeen: Vec<String> = (0..17).map(|i| format!("./a{i}.ts")).collect();
        refused(json!({ "./a": seventeen }), Some("./a"));
        let many: serde_json::Map<String, Value> = (0..257).map(|i| (format!("./k{i}"), json!("./k.ts"))).collect();
        refused(Value::Object(many), None);
        let long_key = format!("./{}", "k".repeat(254));
        refused(json!({ long_key.clone(): "./k.ts" }), Some(long_key.as_str()));
        refused(json!({"./a": 1}), Some("./a"));
        refused(json!({"./a": [true]}), Some("./a"));
        refused(json!({".": "./a.ts", "import": "./b.ts"}), Some("import"));
        refused(json!(null), None);
    }

    fn map(value: Value) -> PackageExports {
        parse_exports(&value).unwrap_or_else(|error| panic!("{error}"))
    }

    fn found(exports: &PackageExports, entry: &str) -> Option<Vec<String>> {
        match_export(exports, entry)
    }

    #[test]
    fn a_specifier_matches_as_in_node() {
        let ui = map(json!({"./ui/*": "./ui/*"}));
        assert_eq!(found(&ui, "./ui/a/b"), Some(vec!["./ui/a/b".to_string()]));
        let icons = map(json!({"./ui/*-icon": "./ui/icons/*.tsx", "./ui/*": "./ui/*.tsx"}));
        assert_eq!(found(&icons, "./ui/x-icon"), Some(vec!["./ui/icons/x.tsx".to_string()]));
        assert_eq!(found(&icons, "./ui/x"), Some(vec!["./ui/x.tsx".to_string()]));
        let exact = map(json!({"./ui/*": "./ui/*.tsx", "./ui/card": "./card/main.tsx"}));
        assert_eq!(found(&exact, "./ui/card"), Some(vec!["./card/main.tsx".to_string()]));
        assert_eq!(found(&ui, "./ui/"), None);
        assert_eq!(found(&ui, "./other/x"), None);
        let old = map(json!({"./old/*": "./legacy.ts"}));
        assert_eq!(found(&old, "./old/a"), Some(vec!["./legacy.ts".to_string()]));
        let root = map(json!("./index.ts"));
        assert_eq!(found(&root, "."), Some(vec!["./index.ts".to_string()]));
        assert_eq!(found(&ui, "."), None);
    }

    /// Task 8b, item 2: a `null` target keeps its subpath private (Node). The more specific key wins as for any key, in
    /// both orders of the map; a `null` in an array or a conditions object is no target for that item.
    #[test]
    fn a_null_target_keeps_its_subpath_private() {
        let forward = json!({"./client/*": "./client/*", "./client/internal/*": null});
        let reverse = json!({"./client/internal/*": null, "./client/*": "./client/*"});
        for value in [forward, reverse] {
            let exports = map(value.clone());
            assert_eq!(found(&exports, "./client/internal/x"), None, "{value}");
            assert_eq!(found(&exports, "./client/internal/a/b"), None, "{value}");
            assert_eq!(found(&exports, "./client/ok"), Some(vec!["./client/ok".to_string()]), "{value}");
        }
        let exact = map(json!({"./ui/*": "./ui/*", "./ui/secret": null}));
        assert_eq!(found(&exact, "./ui/secret"), None);
        assert_eq!(found(&exact, "./ui/secrets"), Some(vec!["./ui/secrets".to_string()]));
        assert_eq!(entries(&json!({"./a": [null, "./a.ts"]})), [pair("./a", &["./a.ts"])]);
        assert_eq!(entries(&json!({"./a": {"import": null, "default": "./b.ts"}})), [pair("./a", &["./b.ts"])]);
        assert_eq!(entries(&json!({"./a": null})), [pair("./a", &[])]);
        let none = map(json!({"./*": "./*", "./a": {"import": null}}));
        assert_eq!(found(&none, "./a"), None);
    }

    #[test]
    fn a_capture_cannot_leave_the_package() {
        let ui = map(json!({"./ui/*": "./ui/*"}));
        let long = format!("./ui/{}", "a".repeat(1020));
        assert_eq!(long.len(), 1025);
        let refused = [
            "./ui/../server/x",
            "./ui/./x",
            "./ui//x",
            "./ui/.h/x",
            "./ui/node_modules/x",
            "./ui/NODE_MODULES/dep/x",
            "./ui/a\\b",
            "./ui/x?raw",
            "./ui/x#y",
            long.as_str(),
        ];
        for entry in refused {
            assert_eq!(found(&ui, entry), None, "{entry}");
        }
        // The positive control: the longest path that is read.
        let longest = format!("./ui/{}", "a".repeat(1019));
        assert_eq!(found(&ui, &longest), Some(vec![longest.clone()]));
    }
}
