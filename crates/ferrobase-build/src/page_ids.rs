//! The names of modules outside the app in the code of the dev engines (final review of 4e, I3).
//!
//! Rolldown names each module in the code of a dev build by its stable id: the path from the app. For a file outside the
//! app that path climbs out of it (`../../../Users/<name>/…/notes/lib/helper.ts`), so it spells the directories of this
//! machine, and a page or a phone on the network reads them. Before a page gets the code, each such id is written as a
//! stable name that does not depend on where the file is: the name of the production source map
//! (`web::map_source_name`: `node_modules/<package>/<path>`), or `@m/<n>` when that name is longer than the id,
//! names an existing file of the app, or is the name of another id. The page uses the ids only as keys of its module
//! table and sends none back, so one consistent name for each id is enough. A [`PageNames`] table is shared by the
//! engines of a session, so a patch names a module as the first build did.
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

/// The start of a name that the table makes up.
const MADE_UP_PREFIX: &str = "@m/";

/// The page names of the module ids outside the app, of one dev session. A clone shares the table.
#[derive(Debug, Clone, Default)]
pub struct PageNames(Arc<Mutex<Names>>);

#[derive(Debug, Default)]
struct Names {
    /// The page name of each id.
    by_id: BTreeMap<String, String>,
    /// The names in use.
    taken: BTreeSet<String>,
}

impl PageNames {
    /// The page name of the stable id `id` (a path from `app` that leaves it).
    fn name(&self, app: &Path, id: &str) -> String {
        let mut names = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(name) = names.by_id.get(id) {
            return name.clone();
        }
        let readable = crate::web::map_source_name(app, app, id);
        // The readable name of a file that the app reaches through a link (`node_modules` that is a link out of the app)
        // names that same file: no other module has it.
        let other_file = |name: &str| {
            let shown = app.join(name);
            shown.exists() && shown.canonicalize().ok() != crate::sources::normalize(&app.join(id)).canonicalize().ok()
        };
        let fits = readable.encode_utf16().count() <= id.encode_utf16().count()
            && !readable.starts_with("../")
            && !names.taken.contains(&readable)
            && !other_file(&readable);
        let name = if fits { readable } else { format!("{MADE_UP_PREFIX}{}", names.by_id.len()) };
        names.taken.insert(name.clone());
        names.by_id.insert(id.to_string(), name.clone());
        name
    }
}

/// The page name of the module id `id` (a stable id, as a patch lists its changed modules): its name when it leaves the
/// app and names a file, else `id` as it is.
pub(crate) fn page_module_id(id: &str, app: &Path, names: &PageNames) -> String {
    if id.starts_with("../") && is_outside_file(app, id) { names.name(app, id) } else { id.to_string() }
}

/// `code` with each module id outside `app` written by its page name: the ids in string literals (`"../…"`, as
/// `registerGraph`, `registerFactory` and the loads name a module) and after `//#region `, `//#endregion ` and a line
/// that starts with `// `. A query of an id (`?rolldown-lazy=1`) follows its page name. Only a
/// path that leaves the app and names an existing file is an id: a relative import in the text of a module
/// (`require('../runtimes')`) names no file from the app. Spaces after a literal give it the length of the old one in
/// UTF-16 units (the columns of a source map), so no column after it moves; a made-up name is never longer.
pub(crate) fn page_module_ids(code: &str, app: &Path, names: &PageNames) -> String {
    page_module_ids_with(code, app, names, &mut is_outside_file)
}

/// [`page_module_ids`] with `outside` as the check of an id (a test counts the checks).
fn page_module_ids_with(code: &str, app: &Path, names: &PageNames, outside: &mut impl FnMut(&Path, &str) -> bool) -> String {
    if !code.contains("../") {
        return code.to_string();
    }
    let mut out = String::with_capacity(code.len());
    // The code names each module several times (its graph entry, its factory, its region lines), and each check reads the
    // file system: one check for each distinct id in the call. A sample of a native dev change under load found most of the task in those reads (Task 8c).
    let mut checked: HashMap<&str, bool> = HashMap::new();
    // `code[..done]` is in `out`.
    let mut done = 0;
    let mut from = 0;
    while let Some(found) = code[from..].find("../") {
        let start = from + found;
        from = start + 3;
        let Some(end) = id_end(code, start) else { continue };
        let id = &code[start..end];
        // A lazy proxy id has a query (`?rolldown-lazy=1`): the file is named, and the query stays.
        let (file, query) = id.split_once('?').map_or((id, None), |(file, query)| (file, Some(query)));
        if !*checked.entry(file).or_insert_with(|| outside(app, file)) {
            continue;
        }
        let name = match query {
            Some(query) => format!("{}?{query}", names.name(app, file)),
            None => names.name(app, file),
        };
        out.push_str(&code[done..start]);
        out.push_str(&name);
        if matches!(code.as_bytes().get(end), Some(b'"' | b'\'')) {
            out.push(char::from(code.as_bytes()[end]));
            out.extend(std::iter::repeat_n(' ', id.encode_utf16().count().saturating_sub(name.encode_utf16().count())));
            done = end + 1;
        } else {
            done = end;
        }
        from = done;
    }
    out.push_str(&code[done..]);
    out
}

/// The end of the id that starts at `start` (a `../`): the closing quote of a string literal that opens just before
/// it, or the end of the line of a `//#region ` or `//#endregion ` comment. `None` for any other `../`.
fn id_end(code: &str, start: usize) -> Option<usize> {
    let before = &code[..start];
    if let Some(quote) = before.chars().next_back().filter(|c| matches!(c, '"' | '\'')) {
        let rest = &code[start..];
        let length = rest.find([quote, '\n', '\\'])?;
        return (rest[length..].starts_with(quote)).then_some(start + length);
    }
    let line_start = before.rfind('\n').map_or(0, |at| at + 1);
    let head = &before[line_start..];
    // Rolldown also heads the code of a module with a plain `// <id>` line (a lazy proxy module).
    if head.ends_with("//#region ") || head.ends_with("//#endregion ") || head == "// " {
        return Some(code[start..].find('\n').map_or(code.len(), |at| start + at));
    }
    None
}

/// Whether `id` (a path from `app` that climbs out of it) names an existing file outside the app.
fn is_outside_file(app: &Path, id: &str) -> bool {
    let file = crate::sources::normalize(&app.join(id));
    !file.starts_with(app) && file.is_file()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_id_outside_the_app_gets_a_stable_name_and_the_same_length() {
        let root = ferrobase_testlog::private_tempdir();
        let root = root.path().canonicalize().unwrap();
        let app = root.join("far/away/app");
        std::fs::create_dir_all(&app).unwrap();
        let notes = root.join("notes");
        std::fs::create_dir_all(notes.join("lib")).unwrap();
        std::fs::write(notes.join("package.json"), "{\"name\": \"@acme/notes\"}").unwrap();
        std::fs::write(notes.join("lib/helper.ts"), "").unwrap();
        let id = "../../../notes/lib/helper.ts";
        let names = PageNames::default();
        let code = format!(
            "r.registerGraph({{ids:[\"{id}\",\"app/index.tsx\"]}});\n//#region {id}\nr.registerFactory('{id}', f);\nrequire('../runtimes');\n//#endregion {id}\n"
        );
        let out = page_module_ids(&code, &app, &names);
        assert!(!out.contains("../../"), "{out}");
        assert!(out.contains("require('../runtimes')"), "a relative import of the text stays: {out}");
        let name = "node_modules/@acme/notes/lib/helper.ts";
        let made_up = "@m/0";
        let used = if out.contains(name) { name } else { made_up };
        assert!(out.contains(&format!("//#region {used}\n")), "{out}");
        for (old, new) in code.lines().zip(out.lines()) {
            if !old.starts_with("//#") {
                assert_eq!(old.encode_utf16().count(), new.encode_utf16().count(), "{old} -> {new}");
            }
        }
        assert_eq!(page_module_ids(&code, &app, &names), out, "the same name again");
    }

    #[test]
    fn a_longer_or_taken_name_is_made_up() {
        let root = ferrobase_testlog::private_tempdir();
        let root = root.path().canonicalize().unwrap();
        let app = root.join("app");
        std::fs::create_dir_all(app.join("node_modules/x")).unwrap();
        std::fs::write(app.join("node_modules/x/a.js"), "").unwrap();
        std::fs::create_dir_all(root.join("node_modules/x")).unwrap();
        std::fs::write(root.join("node_modules/x/a.js"), "").unwrap();
        let names = PageNames::default();
        // The readable name is the one of a file of the app.
        let out = page_module_ids("[\"../node_modules/x/a.js\"]", &app, &names);
        assert!(out.starts_with("[\"@m/0\""), "{out}");
        assert_eq!(out.len(), "[\"../node_modules/x/a.js\"]".len());
    }

    /// Task 8c, round 2: the code of a build names each module several times (`registerGraph`, `registerFactory`, the
    /// region lines), and each check of an id reads the file system. One call checks each distinct id once.
    #[test]
    fn one_call_checks_each_distinct_id_once() {
        let root = ferrobase_testlog::private_tempdir();
        let root = root.path().canonicalize().unwrap();
        let app = root.join("app");
        std::fs::create_dir_all(&app).unwrap();
        std::fs::create_dir_all(root.join("notes")).unwrap();
        std::fs::write(root.join("notes/a.ts"), "").unwrap();
        let code = format!(
            "{}//#region ../notes/a.ts\ny('../notes/a.ts?rolldown-lazy=1');\nz('../gone.ts', '../gone.ts');\n",
            "r('../notes/a.ts');\n".repeat(5)
        );
        let mut checked: Vec<String> = Vec::new();
        let names = PageNames::default();
        let counted = page_module_ids_with(&code, &app, &names, &mut |app: &Path, id: &str| {
            checked.push(id.to_string());
            is_outside_file(app, id)
        });
        checked.sort();
        assert_eq!(checked, ["../gone.ts", "../notes/a.ts"], "one check for each distinct id");
        assert_eq!(counted, page_module_ids(&code, &app, &PageNames::default()), "the checks do not change the result");
        assert!(!counted.contains("../notes") && counted.contains("'../gone.ts', '../gone.ts'"), "{counted}");
    }

    /// The plain `// <id>` line that heads a lazy proxy module, with its query, gets the page name and keeps the query.
    #[test]
    fn the_head_line_of_a_lazy_proxy_module_gets_its_page_name() {
        let root = ferrobase_testlog::private_tempdir();
        let root = root.path().canonicalize().unwrap();
        let app = root.join("app");
        std::fs::create_dir_all(&app).unwrap();
        std::fs::create_dir_all(root.join("notes/routes")).unwrap();
        std::fs::write(root.join("notes/routes/index.tsx"), "").unwrap();
        let code = "x();\n// ../notes/routes/index.tsx?rolldown-lazy=1\ny('../other');\n";
        let out = page_module_ids(code, &app, &PageNames::default());
        assert!(!out.contains("../notes"), "{out}");
        let head = out.lines().nth(1).unwrap();
        assert!(head.starts_with("// ") && head.ends_with("?rolldown-lazy=1") && !head.contains(".."), "{out}");
        assert!(out.contains("y('../other')"), "{out}");
    }
}
