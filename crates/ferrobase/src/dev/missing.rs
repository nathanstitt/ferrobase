//! Which changes of a batch the session gives a dev engine (plan nb-g40, R1, R2, R4, R5). Metro's dev server builds
//! only the files that its graph has; a file that no module uses is no work. The engines of ferrobase scan each changed
//! path that they get as an entry, so the session gives an engine a path only when it is a module of the engine, or a
//! path that a failed import of app code would have read. The native session also passes a file of a used asset (R12,
//! `also_module`), and gives a stale native style module's CSS entry in place of a dropped style input (R6). A dropped
//! change that can change a resolution clears the engine's resolver cache before its next task (R10).
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use ferrobase_build::MissingSet;

use super::change::{ChangeKind, FileChange};
use super::classify::LinkMap;

/// How the session compares the names of two paths: as the file system of the app does. macOS (APFS, HFS+) ignores the
/// case of a name by default ([`CaseRule::Fold`]); Linux does not ([`CaseRule::Exact`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaseRule {
    /// Names that differ only in case are the same name.
    Fold,
    /// Names are the same only byte for byte.
    Exact,
}

impl Default for CaseRule {
    /// The rule of the file system of the app, as `classify::fold` has it.
    fn default() -> Self {
        if cfg!(target_os = "macos") { CaseRule::Fold } else { CaseRule::Exact }
    }
}

/// What [`pick`] gives the engine, and what it did not give as it came.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Picked {
    /// The changes that the engine gets.
    pub kept: Vec<FileChange>,
    /// Each change of the batch that the engine does not get as it is: dropped, or given as other changes (R4).
    pub dropped: Vec<FileChange>,
}

impl Picked {
    /// Whether a change that the engine did not get could change a resolution: a `Create`, a `Delete`, or a change of
    /// a file named `package.json` (R10). The engine then clears its resolver cache before its next task.
    #[must_use]
    pub fn drops_a_resolution(&self) -> bool {
        self.dropped.iter().any(|change| {
            matches!(change.kind, ChangeKind::Create | ChangeKind::Delete)
                || change.path.file_name().is_some_and(|name| name == "package.json")
        })
    }
}

/// The changes of `changes` that an engine gets (R1):
/// - a module of the engine (`modules`, under each id that names it, [`LinkMap::module_paths`]), or a path for which
///   `also_module` is true, passes;
/// - a change that is no `Delete` of a path that a failed import would read (`missing.paths`, in any form of the path,
///   [`LinkMap::forms`], with names compared by `rule`) passes;
/// - a `Create` of a directory, or of a link to a directory inside the roots of the project ([`LinkMap::in_roots`]),
///   gives a `Create` of each such path below it that is a regular file now (R4); a link to a directory outside the
///   roots is dropped;
/// - a `Create` at or below a root of `missing` (or of a directory that holds a root) gives an `Update` of each importer
///   of that root;
/// - anything else is dropped.
///
/// The session opens no file here: a `Create` is checked with stat calls only (R4).
#[must_use]
pub fn pick(
    changes: &[FileChange],
    modules: &BTreeSet<PathBuf>,
    also_module: &dyn Fn(&Path) -> bool,
    missing: &MissingSet,
    links: &LinkMap,
    rule: CaseRule,
) -> Picked {
    let exact: BTreeSet<PathBuf> = missing.paths.keys().map(|path| rule.key(path)).collect();
    let mut picked = Picked::default();
    let mut seen: BTreeSet<(PathBuf, ChangeKind)> = BTreeSet::new();
    let mut keep = |kept: &mut Vec<FileChange>, change: FileChange| {
        if seen.insert((change.path.clone(), change.kind)) {
            kept.push(change);
        }
    };
    for change in changes {
        // Module ids match byte for byte, and missing paths by `rule`. An id is the path that the resolver found on disk,
        // so an event of the same file has the same name; a missing path is a name that the import wrote, and on a file
        // system that ignores case (macOS) a file whose name differs only in case is the file that the import reads.
        let ids: Vec<PathBuf> = links.module_paths(&change.path, modules).into_iter().filter(|id| modules.contains(id)).collect();
        if !ids.is_empty() {
            for path in ids {
                keep(&mut picked.kept, FileChange { path, kind: change.kind });
            }
            continue;
        }
        if also_module(&change.path) {
            keep(&mut picked.kept, change.clone());
            continue;
        }
        if change.kind == ChangeKind::Delete {
            picked.dropped.push(change.clone());
            continue;
        }
        let forms: Vec<PathBuf> = links.forms(&change.path).iter().map(|form| rule.key(form)).collect();
        // A directory is never given as itself, also when it is a missing path (the base of an import, which the
        // resolver tries as a file first): R4 gives the files below it. A link to a directory outside the roots is
        // dropped with no repair.
        let entry = if change.kind == ChangeKind::Create { created_entry(&change.path, links) } else { Created::File };
        if entry == Created::DirectoryOutside {
            picked.dropped.push(change.clone());
            continue;
        }
        let is_dir = entry == Created::Directory;
        if !is_dir && forms.iter().any(|form| exact.contains(form)) {
            keep(&mut picked.kept, change.clone());
            continue;
        }
        let repairs = if change.kind == ChangeKind::Create { repairs_of(is_dir, &forms, missing, rule) } else { Vec::new() };
        for repair in repairs {
            keep(&mut picked.kept, repair);
        }
        picked.dropped.push(change.clone());
    }
    picked
}

/// What a created path is, for R4.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Created {
    /// A file, or a path that is gone.
    File,
    /// A directory, or a link to a directory whose real path is inside the roots of the project.
    Directory,
    /// A link to a directory outside the roots: the engine reads nothing there.
    DirectoryOutside,
}

/// What the created `path` is. Stat only: `symlink_metadata`, and for a link `metadata` and `canonicalize`, which follow
/// it; no file is opened (R4).
fn created_entry(path: &Path, links: &LinkMap) -> Created {
    let Ok(metadata) = std::fs::symlink_metadata(path) else { return Created::File };
    if metadata.is_dir() {
        return Created::Directory;
    }
    if !metadata.file_type().is_symlink() || !std::fs::metadata(path).is_ok_and(|target| target.is_dir()) {
        return Created::File;
    }
    if std::fs::canonicalize(path).is_ok_and(|real| links.in_roots(&real)) { Created::Directory } else { Created::DirectoryOutside }
}

/// What a `Create` of a path (its forms keyed by `rule`; `is_dir` when it is a directory) that is no module and no
/// missing file gives the engine: when it is a directory, a `Create` of each missing path below it that is a regular
/// file now (R4); and an `Update` of each importer of a root at or above it, or below it when it is a directory.
fn repairs_of(is_dir: bool, forms: &[PathBuf], missing: &MissingSet, rule: CaseRule) -> Vec<FileChange> {
    let mut repairs = Vec::new();
    if is_dir {
        for exact in missing.paths.keys() {
            let below = forms.iter().any(|form| rule.key(exact).starts_with(form));
            if below && std::fs::symlink_metadata(exact).is_ok_and(|metadata| metadata.is_file()) {
                repairs.push(FileChange { path: exact.clone(), kind: ChangeKind::Create });
            }
        }
    }
    for (root, importers) in &missing.roots {
        let root = rule.key(root);
        let hit = forms.iter().any(|form| form.starts_with(&root) || (is_dir && root.starts_with(form)));
        if !hit {
            continue;
        }
        // An importer is a module id: its file is the id with no query. An id that is no absolute path (a virtual
        // module) has no file to give.
        let files = importers.iter().map(|id| PathBuf::from(id.split_once('?').map_or(id.as_str(), |(file, _)| file)));
        repairs.extend(files.filter(|file| file.is_absolute()).map(|path| FileChange { path, kind: ChangeKind::Update }));
    }
    repairs
}

impl CaseRule {
    /// `path` as this rule compares it.
    fn key(self, path: &Path) -> PathBuf {
        match self {
            CaseRule::Fold => PathBuf::from(path.to_string_lossy().to_lowercase()),
            CaseRule::Exact => path.to_path_buf(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::{Path, PathBuf};

    use ferrobase_build::MissingSet;

    use super::{CaseRule, pick};
    use crate::dev::change::{ChangeKind, FileChange};
    use crate::dev::classify::LinkMap;

    fn change(path: &str, kind: ChangeKind) -> FileChange {
        FileChange { path: PathBuf::from(path), kind }
    }

    /// The changes as a set of (path, kind name).
    fn set(changes: &[FileChange]) -> BTreeSet<(PathBuf, String)> {
        changes.iter().map(|change| (change.path.clone(), format!("{:?}", change.kind))).collect()
    }

    fn importers(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(ToString::to_string).collect()
    }

    fn no_more(_: &Path) -> bool {
        false
    }

    /// R1: a module passes, an unknown file is dropped, a `Delete` of no module is dropped.
    #[test]
    fn a_module_passes_and_an_unknown_file_is_dropped() {
        let modules: BTreeSet<PathBuf> = [PathBuf::from("/w/app/app/index.tsx")].into();
        let changes = [
            change("/w/app/app/index.tsx", ChangeKind::Update),
            change("/w/app/notes.md", ChangeKind::Create),
            change("/w/app/gone.ts", ChangeKind::Delete),
        ];
        let picked = pick(&changes, &modules, &no_more, &MissingSet::default(), &LinkMap::default(), CaseRule::Exact);
        assert_eq!(set(&picked.kept), set(&changes[..1]));
        assert_eq!(set(&picked.dropped), set(&changes[1..]));
        assert!(picked.drops_a_resolution());
    }

    /// R2: on a file system that ignores case, a file whose name differs only in case from a missing path matches; on
    /// one that does not, it does not (the macOS rule, proved on any system).
    #[test]
    fn matches_missing_by_the_case_rule() {
        let missing = MissingSet {
            paths: BTreeMap::from([(PathBuf::from("/w/app/lib/Fresh-Value.ts"), importers(&["/w/app/app/index.tsx"]))]),
            roots: BTreeMap::new(),
        };
        let created = [change("/w/app/lib/fresh-value.ts", ChangeKind::Create)];
        let folded = pick(&created, &BTreeSet::new(), &no_more, &missing, &LinkMap::default(), CaseRule::Fold);
        assert_eq!(set(&folded.kept), set(&created));
        assert!(folded.dropped.is_empty(), "{folded:?}");
        let exact = pick(&created, &BTreeSet::new(), &no_more, &missing, &LinkMap::default(), CaseRule::Exact);
        assert!(exact.kept.is_empty(), "{exact:?}");
        assert_eq!(set(&exact.dropped), set(&created));
    }

    /// R4: a `Create` of a directory gives a `Create` of each missing path below it that is a regular file now; the
    /// directory itself is not given.
    #[test]
    fn a_directory_create_gives_each_missing_file_below_it() {
        let dir = ferrobase_testlog::private_tempdir();
        let root = dir.path().canonicalize().unwrap();
        let fresh = root.join("lib/fresh-value");
        std::fs::create_dir_all(&fresh).unwrap();
        std::fs::write(fresh.join("index.ts"), "export const freshValue = 1\n").unwrap();
        let importer = importers(&["/w/app/app/index.tsx"]);
        let missing = MissingSet {
            paths: BTreeMap::from([
                (root.join("lib/fresh-value.ts"), importer.clone()),
                (fresh.join("index.ts"), importer.clone()),
                (fresh.join("index.tsx"), importer),
            ]),
            roots: BTreeMap::new(),
        };
        let created = [FileChange { path: fresh.clone(), kind: ChangeKind::Create }];
        let picked = pick(&created, &BTreeSet::new(), &no_more, &missing, &LinkMap::default(), CaseRule::Exact);
        assert_eq!(set(&picked.kept), set(&[FileChange { path: fresh.join("index.ts"), kind: ChangeKind::Create }]));
        assert_eq!(set(&picked.dropped), set(&created));
    }

    /// R4 (fix round of Task 5): a `Create` of a link to a directory inside the roots of the project is a directory (it
    /// gives the missing files below it); a link to a directory outside the roots gives nothing, also not itself.
    #[test]
    fn a_link_to_a_directory_is_expanded_only_inside_the_roots() {
        let dir = ferrobase_testlog::private_tempdir();
        let root = dir.path().canonicalize().unwrap();
        let app = root.join("app");
        let real = app.join("shared/fresh-value");
        std::fs::create_dir_all(&real).unwrap();
        std::fs::write(real.join("index.ts"), "export const freshValue = 1\n").unwrap();
        let outside = ferrobase_testlog::private_tempdir();
        let outside_real = outside.path().canonicalize().unwrap().join("fresh-value");
        std::fs::create_dir_all(&outside_real).unwrap();
        std::fs::write(outside_real.join("index.ts"), "export const freshValue = 2\n").unwrap();
        std::fs::create_dir_all(app.join("lib")).unwrap();
        let links = crate::dev::classify::Layout { app: app.clone(), ..Default::default() }.link_map();
        let importer = importers(&["/w/app/app/index.tsx"]);
        for (target, expanded) in [(&real, true), (&outside_real, false)] {
            let link = app.join("lib/fresh-value");
            let _ = std::fs::remove_file(&link);
            std::os::unix::fs::symlink(target, &link).unwrap();
            let missing = MissingSet {
                paths: BTreeMap::from([
                    (link.clone(), importer.clone()),
                    (link.join("index.ts"), importer.clone()),
                    (link.join("index.tsx"), importer.clone()),
                ]),
                roots: BTreeMap::new(),
            };
            let created = [FileChange { path: link.clone(), kind: ChangeKind::Create }];
            let picked = pick(&created, &BTreeSet::new(), &no_more, &missing, &links, CaseRule::Exact);
            let kept =
                if expanded { set(&[FileChange { path: link.join("index.ts"), kind: ChangeKind::Create }]) } else { BTreeSet::new() };
            assert_eq!(set(&picked.kept), kept, "a link to {}", target.display());
            assert_eq!(set(&picked.dropped), set(&created), "a link to {}", target.display());
        }
    }

    /// R2, R4: a `Create` below a root of a failed bare-subpath import gives an `Update` of the importer of that root.
    #[test]
    fn a_create_below_a_root_gives_an_update_of_its_importers() {
        let missing = MissingSet {
            paths: BTreeMap::from([(PathBuf::from("/w/linked-x/package.json"), importers(&["/w/app/app/index.tsx"]))]),
            roots: BTreeMap::from([(PathBuf::from("/w/linked-x"), importers(&["/w/app/app/index.tsx", "/w/app/app/about.tsx"]))]),
        };
        let created = [change("/w/linked-x/sub/new.ts", ChangeKind::Create)];
        let picked = pick(&created, &BTreeSet::new(), &no_more, &missing, &LinkMap::default(), CaseRule::Exact);
        assert_eq!(
            set(&picked.kept),
            set(&[change("/w/app/app/index.tsx", ChangeKind::Update), change("/w/app/app/about.tsx", ChangeKind::Update)])
        );
        assert_eq!(set(&picked.dropped), set(&created));
        // An edit of a file below the root is no repair: an import that failed does not read it.
        let updated = [change("/w/linked-x/sub/old.ts", ChangeKind::Update)];
        let picked = pick(&updated, &BTreeSet::new(), &no_more, &missing, &LinkMap::default(), CaseRule::Exact);
        assert!(picked.kept.is_empty(), "{picked:?}");
        // The exact path passes as it is.
        let manifest = [change("/w/linked-x/package.json", ChangeKind::Update)];
        let picked = pick(&manifest, &BTreeSet::new(), &no_more, &missing, &LinkMap::default(), CaseRule::Exact);
        assert_eq!(set(&picked.kept), set(&manifest));
    }

    /// R12: a path for which `also_module` is true passes as a module does, also a `Delete`.
    #[test]
    fn a_path_that_counts_as_a_module_passes() {
        let scale = |path: &Path| path.ends_with("assets/scaled@2x.png");
        let changes = [change("/w/app/assets/scaled@2x.png", ChangeKind::Delete), change("/w/app/assets/other@2x.png", ChangeKind::Delete)];
        let picked = pick(&changes, &BTreeSet::new(), &scale, &MissingSet::default(), &LinkMap::default(), CaseRule::Exact);
        assert_eq!(set(&picked.kept), set(&changes[..1]));
        assert_eq!(set(&picked.dropped), set(&changes[1..]));
    }
}
