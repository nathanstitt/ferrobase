//! The interim guard of One's iOS link set.
//!
//! In an iOS release binary, One's pod compiles only the feature groups that the app's `ios/one-link-set.json`
//! names (`One.podspec`); `one prebuild` writes that file from the APIs that the production bundle uses (One's
//! `src/cli/iosLinkSet.ts` and `iosLinkSetAnalysis.ts`). The fingerprint does not include the link set, so an update
//! that starts to use another group would match the binary and call native code that is not in it. This guard
//! refuses such an iOS bundle at build time. It is interim: the exact link set in the fingerprint is a later task.
//!
//! The guard reads the same catalog as One (`<one>/ios-link-set.json`) and the same modules (each module of the
//! bundle that is not in One's own package and is not virtual), with a scan of the text in place of One's syntax
//! analysis. The scan can only find more groups than One does, never fewer, for the forms that One follows:
//!
//! - A **key** of a group (a modifier, slot, value, hybrid or component name) is a use in any module where it is a
//!   whole word (One's `keyPattern`).
//! - A **name** of a group (a component without `OneNative`, or a `uses` entry) is a use in a module that names a
//!   `one` entry point (One's `mightUseGroups` test), where the word comes after `.` (`One.Location`,
//!   `<One.iOS.Map>`), after `{` or `,` (an import, export or destructuring list), or stands in quotes
//!   (`One['Camera']`).
//!
//! Not seen: a name read in a module that does not name a `one` entry point (One's namespace handed to another
//! module, which One counts as every group); a name after a comment in a list; One's `web` group of DOM components.
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
};

use crate::error::BuildError;
use crate::sources::display;

/// The file of the binary's link set, relative to the app (One's `IOS_LINK_SET_FILE`).
pub(crate) const LINK_SET_FILE: &str = "ios/one-link-set.json";

/// The catalog of the groups, in One's package (One's `readCatalog`).
const CATALOG_FILE: &str = "ios-link-set.json";

/// One group of the catalog.
#[derive(Debug, serde::Deserialize)]
struct CatalogGroup {
    components: Vec<String>,
    hybrids: Vec<String>,
    #[serde(default)]
    uses: Vec<String>,
    #[serde(default)]
    modifiers: Vec<String>,
    #[serde(default)]
    slots: Vec<String>,
    #[serde(default)]
    values: Vec<String>,
}

#[derive(Debug, serde::Deserialize)]
struct CatalogFile {
    groups: BTreeMap<String, CatalogGroup>,
}

/// One's catalog of feature groups, as the words that reach each group (One's `catalogNames`).
#[derive(Debug, Clone)]
pub(crate) struct LinkCatalog {
    groups: BTreeSet<String>,
    /// A key of a group: a use wherever it is a whole word.
    keys: HashMap<String, Vec<String>>,
    /// A name read off One's API: a use only in a read position of a module that names a `one` entry point.
    names: HashMap<String, Vec<String>>,
}

impl LinkCatalog {
    /// The catalog from the text of One's `ios-link-set.json`.
    fn parse(text: &str) -> Result<Self, String> {
        let file: CatalogFile = serde_json::from_str(text).map_err(|error| error.to_string())?;
        let mut keys: HashMap<String, Vec<String>> = HashMap::new();
        let mut names: HashMap<String, Vec<String>> = HashMap::new();
        for (group, entry) in &file.groups {
            let components = entry.components.iter().map(|c| c.strip_prefix("OneNative").unwrap_or(c));
            for name in components.chain(entry.uses.iter().map(String::as_str)) {
                names.entry(name.to_string()).or_default().push(group.clone());
            }
            for key in [&entry.modifiers, &entry.slots, &entry.values, &entry.hybrids, &entry.components].into_iter().flatten() {
                keys.entry(key.clone()).or_default().push(group.clone());
            }
        }
        Ok(LinkCatalog { groups: file.groups.into_keys().collect(), keys, names })
    }

    /// The catalog of the One package that the app finds, or none when the app has no One or its One has no
    /// catalog (then One's pod has no groups to leave out).
    ///
    /// # Errors
    ///
    /// A [`BuildError::IosLinkSetInvalid`] when the catalog cannot be read or has another form.
    pub(crate) fn of_app(app: &Path) -> Result<Option<(Self, Vec<PathBuf>)>, BuildError> {
        let Some(dir) = app.ancestors().map(|dir| dir.join("node_modules/one")).find(|dir| dir.is_dir()) else { return Ok(None) };
        let file = dir.join(CATALOG_FILE);
        if !file.is_file() {
            return Ok(None);
        }
        let invalid = |reason: String| BuildError::IosLinkSetInvalid { file: display(app, &file), reason };
        let text = std::fs::read_to_string(&file).map_err(|error| invalid(format!("cannot be read: {error}")))?;
        let catalog = LinkCatalog::parse(&text).map_err(|error| invalid(format!("is not One's catalog of groups: {error}")))?;
        // One's sources are not the app's use of One (One's plugin skips its directory and the real path of it).
        let mut own = vec![dir.clone()];
        own.extend(dir.canonicalize().ok().filter(|real| *real != dir));
        Ok(Some((catalog, own)))
    }

    /// The groups that the module text `code` uses, each with the word that reached it.
    pub(crate) fn scan(&self, code: &str) -> Vec<(String, String)> {
        let reads_one = names_one_entry(code);
        let mut found = Vec::new();
        for (start, word) in words(code) {
            if let Some(groups) = self.keys.get(word) {
                found.extend(groups.iter().map(|group| (group.clone(), word.to_string())));
            }
            if reads_one
                && let Some(groups) = self.names.get(word)
                && is_read_position(code, start, start + word.len())
            {
                found.extend(groups.iter().map(|group| (group.clone(), word.to_string())));
            }
        }
        found
    }
}

/// Whether `byte` is a byte of a word, as JavaScript's `[\w$]` without the `u` flag.
fn is_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'$'
}

/// Each whole word of `code` with its byte offset: a longest run of `[A-Za-z0-9_$]`. A word of the catalog is
/// found here exactly where One's `(?<![\w$])word(?![\w$])` finds it.
fn words(code: &str) -> impl Iterator<Item = (usize, &str)> {
    let bytes = code.as_bytes();
    let mut at = 0;
    std::iter::from_fn(move || {
        while at < bytes.len() && !is_word_byte(bytes[at]) {
            at += 1;
        }
        if at == bytes.len() {
            return None;
        }
        let start = at;
        while at < bytes.len() && is_word_byte(bytes[at]) {
            at += 1;
        }
        // The run is of ASCII bytes, so both ends are character boundaries.
        code.get(start..at).map(|word| (start, word))
    })
}

/// Whether `code` names a `one` entry point: One's `/['"]one(?:\/[^'"]*)?['"]/`.
fn names_one_entry(code: &str) -> bool {
    let bytes = code.as_bytes();
    let quote = |b: u8| b == b'\'' || b == b'"';
    code.match_indices("one").any(|(at, _)| {
        let before = at.checked_sub(1).and_then(|i| bytes.get(i)).copied();
        match (before, bytes.get(at + 3).copied()) {
            (Some(b), Some(after)) if quote(b) && quote(after) => true,
            (Some(b), Some(b'/')) if quote(b) => bytes[at + 4..].iter().any(|&c| quote(c)),
            _ => false,
        }
    })
}

/// Whether the word at `start..end` of `code` can be a read of One's API: after `.` (a member, also `?.` and a JSX
/// member), after `{` or `,` (an import, export or destructuring list), or alone in quotes (a computed member).
fn is_read_position(code: &str, start: usize, end: usize) -> bool {
    let bytes = code.as_bytes();
    let before = bytes[..start].iter().rev().copied().find(|b| !b.is_ascii_whitespace());
    if matches!(before, Some(b'.' | b'{' | b',')) {
        return true;
    }
    match (start.checked_sub(1).and_then(|i| bytes.get(i)), bytes.get(end)) {
        (Some(open), Some(close)) => open == close && matches!(open, b'\'' | b'"' | b'`'),
        _ => false,
    }
}

/// The groups that the modules of one bundle run use, each with the first use found (by file, then word).
#[derive(Debug)]
pub(crate) struct LinkScan {
    catalog: LinkCatalog,
    own: Vec<PathBuf>,
    app: PathBuf,
    uses: Mutex<BTreeMap<String, (String, String)>>,
}

impl LinkScan {
    pub(crate) fn new(app: &Path, catalog: LinkCatalog, own: Vec<PathBuf>) -> Self {
        LinkScan { catalog, own, app: app.to_path_buf(), uses: Mutex::default() }
    }

    /// Reads the source of the module `id` (as it is on disk, before any transform, as One's plugin does).
    pub(crate) fn module(&self, id: &str, code: &str) {
        let file = id.split('?').next().unwrap_or(id);
        if file.starts_with('\0') || file.starts_with("virtual:") || self.own.iter().any(|dir| Path::new(file).starts_with(dir)) {
            return;
        }
        let found = self.catalog.scan(code);
        if found.is_empty() {
            return;
        }
        let shown = display(&self.app, Path::new(file));
        let mut uses = self.uses.lock().unwrap_or_else(PoisonError::into_inner);
        for (group, word) in found {
            let candidate = (shown.clone(), word);
            uses.entry(group).and_modify(|first| *first = std::cmp::min(first.clone(), candidate.clone())).or_insert(candidate);
        }
    }

    /// The groups found, each with `(file, word)` of its first use.
    pub(crate) fn finish(&self) -> BTreeMap<String, (String, String)> {
        std::mem::take(&mut *self.uses.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

/// The groups that the binary links.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Linked {
    /// Every group: the app has no `ios/one-link-set.json` (One's pod then links every group, as for a debug
    /// configuration).
    All,
    /// The groups of `ios/one-link-set.json`.
    Groups(BTreeSet<String>),
}

/// The binary's link set, from the app's `ios/one-link-set.json`, by the rule of One's pod.
///
/// # Errors
///
/// A [`BuildError::IosLinkSetInvalid`] when the file cannot be read, has no list of texts `groups`, or names a
/// group that the catalog does not have (One's pod refuses that file too).
pub(crate) fn linked(app: &Path, catalog: &LinkCatalog) -> Result<Linked, BuildError> {
    let path = app.join(LINK_SET_FILE);
    if !path.exists() {
        return Ok(Linked::All);
    }
    let invalid = |reason: String| BuildError::IosLinkSetInvalid { file: LINK_SET_FILE.into(), reason };
    let text = std::fs::read_to_string(&path).map_err(|error| invalid(format!("cannot be read: {error}")))?;
    let value: serde_json::Value = serde_json::from_str(&text).map_err(|error| invalid(format!("is not valid JSON: {error}")))?;
    let list = value.get("groups").and_then(serde_json::Value::as_array).ok_or_else(|| {
        invalid("has no list `groups` (`one prebuild --platform ios` writes {\"groups\": [...], \"frameworks\": [...]})".into())
    })?;
    let mut groups = BTreeSet::new();
    for item in list {
        let group = item.as_str().ok_or_else(|| invalid(format!("`groups` holds {item}, which is not a text")))?;
        if !catalog.groups.contains(group) {
            return Err(invalid(format!("names the group {group}, which One's catalog does not have")));
        }
        groups.insert(group.to_string());
    }
    Ok(Linked::Groups(groups))
}

/// Refuses a bundle that uses a group that the binary does not link.
///
/// # Errors
///
/// A [`BuildError::IosGroupNotLinked`] that names each such group with its first use.
pub(crate) fn check(linked: &Linked, uses: &BTreeMap<String, (String, String)>) -> Result<(), BuildError> {
    let Linked::Groups(groups) = linked else { return Ok(()) };
    let missing: Vec<String> = uses
        .iter()
        .filter(|(group, _)| !groups.contains(*group))
        .map(|(group, (file, word))| format!("{group} ({word} in {file})"))
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    let linked = if groups.is_empty() { "no group".to_string() } else { groups.iter().cloned().collect::<Vec<_>>().join(", ") };
    Err(BuildError::IosGroupNotLinked { uses: missing.join(", "), linked })
}

#[cfg(test)]
mod tests {
    use super::*;

    const CATALOG: &str = r#"{ "groups": {
        "maps": { "frameworks": ["MapKit"], "components": ["OneNativeMap"], "hybrids": ["OneLocation"], "uses": ["Map", "Location"],
                  "modifiers": ["mapStyle"] },
        "media": { "components": ["OneNativeCamera"], "hybrids": ["OneAudio"], "uses": ["Camera"] },
        "widgets": { "components": [], "hybrids": [], "values": ["widget"] }
    } }"#;

    fn groups(code: &str) -> BTreeSet<String> {
        LinkCatalog::parse(CATALOG).unwrap().scan(code).into_iter().map(|(group, _)| group).collect()
    }

    fn set(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|name| (*name).to_string()).collect()
    }

    #[test]
    fn a_key_is_a_use_in_any_module_as_a_whole_word() {
        assert_eq!(groups("const style = { mapStyle: 1 }"), set(&["maps"]));
        assert_eq!(groups("<View widget />"), set(&["widgets"]));
        assert_eq!(groups("OneNativeCamera"), set(&["media"]));
        assert_eq!(groups("const widgets = 1; x.mapStyles; $widget; widget_"), set(&[]));
    }

    #[test]
    fn a_name_is_a_use_only_in_a_read_position_of_a_module_that_names_one() {
        assert_eq!(groups("import { One } from 'one'\nOne.Location.get()"), set(&["maps"]));
        assert_eq!(groups("import { One } from 'one'\nOne?.iOS?.Camera"), set(&["media"]));
        assert_eq!(groups("import { One } from \"one\"\n<One.iOS.Map />"), set(&["maps"]));
        assert_eq!(groups("import { Link,\n    Camera as C } from 'one/native'"), set(&["media"]));
        assert_eq!(groups("const { iOS: { Map } } = require('one')"), set(&["maps"]));
        assert_eq!(groups("import * as o from 'one'\no.One['Camera']"), set(&["media"]));
        // Not a read: a global, a call, a type position.
        assert_eq!(groups("import { One } from 'one'\nconst m = new Map(); Location; let x: Camera"), set(&[]));
        // A module that names no `one` entry point.
        assert_eq!(groups("x.Location; ({ Camera }); 'Map'"), set(&[]));
        assert_eq!(groups("import x from 'oneself'\nx.Camera"), set(&[]));
    }

    #[test]
    fn the_test_for_a_one_entry_point_is_ones() {
        for code in ["'one'", "\"one\"", "'one/native'", "\"one/x'", "'one/'"] {
            assert!(names_one_entry(code), "{code}");
        }
        for code in ["one", "'ones'", "'one", "'one/x", "`one`", "'@x/one'", "'none'"] {
            assert!(!names_one_entry(code), "{code}");
        }
    }

    #[test]
    fn a_module_of_one_itself_or_a_virtual_module_is_not_read() {
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("app");
        let one = app.join("node_modules/one");
        let scan = LinkScan::new(&app, LinkCatalog::parse(CATALOG).unwrap(), vec![one.clone()]);
        scan.module(&one.join("dist/index.js").display().to_string(), "OneNativeCamera");
        scan.module("\0virtual", "OneNativeCamera");
        scan.module("virtual:x", "OneNativeCamera");
        assert!(scan.finish().is_empty());
        scan.module(&app.join("app/b.tsx").display().to_string(), "widget");
        scan.module(&app.join("app/a.tsx").display().to_string(), "widget mapStyle");
        let uses = scan.finish();
        assert_eq!(uses.get("widgets"), Some(&("app/a.tsx".to_string(), "widget".to_string())));
        assert_eq!(uses.get("maps"), Some(&("app/a.tsx".to_string(), "mapStyle".to_string())));
    }

    #[test]
    fn every_group_linked_takes_any_use_and_a_list_takes_only_its_groups() {
        let uses: BTreeMap<String, (String, String)> =
            [("maps", "Location"), ("media", "Camera")].map(|(g, w)| (g.to_string(), ("app/a.tsx".to_string(), w.to_string()))).into();
        assert!(check(&Linked::All, &uses).is_ok());
        assert!(check(&Linked::Groups(set(&["maps", "media"])), &uses).is_ok());
        let error = check(&Linked::Groups(set(&["maps"])), &uses).unwrap_err();
        assert_eq!(error.code(), "ios_group_not_linked");
        assert!(error.to_string().contains("media (Camera in app/a.tsx)"), "{error}");
        let error = check(&Linked::Groups(set(&[])), &uses).unwrap_err();
        assert!(error.to_string().contains("links no group"), "{error}");
    }
}
