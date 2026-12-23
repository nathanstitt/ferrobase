//! The change source of a dev session (spec, sections 6 and 7): where the session gets the batches of changed files.
//! The product uses the file watcher (`super::watcher`); a test gives whole batches itself.
use std::{
    collections::{BTreeMap, BTreeSet},
    future::Future,
    ops::Bound,
    path::{Path, PathBuf},
    pin::Pin,
};

use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

pub use ferrobase_build::dev::{ChangeKind, FileChange};

/// The batches that wait, oldest first. Never empty.
pub type Waiting = Vec<Vec<FileChange>>;

/// Where the session gets its changes.
pub trait ChangeSource: Send {
    /// The batches that wait now; when none waits, the next one. `None` when the source ended.
    fn next(&mut self) -> Pin<Box<dyn Future<Output = Option<Waiting>> + Send + '_>>;

    /// Whether a batch waits now that `next` would give at once. Only the turn log of the loop reads it (a test hook);
    /// a source that cannot tell says `false`.
    fn waiting(&self) -> bool {
        false
    }
}

/// One batch from the batches that wait: each path once, with the kind of spec 7's table, sorted by path.
///
/// `known` holds the paths that the session knows (the modules of the engine, the files of the classes). The watcher
/// gives one `Delete` for a directory that goes (a delete or a rename), not one for each file below it. So a `Delete`
/// of a path with known paths below it is a `Delete` of each of them, and of each path below it that an earlier batch
/// named; the path itself keeps its `Delete` only when it is known, or when nothing is below it.
#[must_use]
pub fn merge(waiting: Waiting, known: &BTreeSet<PathBuf>) -> Vec<FileChange> {
    merge_counted(waiting, known, &mut 0)
}

/// `merge`, which adds to `visits` each path that a "below a directory" lookup reads (a test counts the work with it).
fn merge_counted(waiting: Waiting, known: &BTreeSet<PathBuf>, visits: &mut usize) -> Vec<FileChange> {
    // `None`: the changes of the path cancel each other (a create, then a delete); a later change starts again.
    let mut state: BTreeMap<PathBuf, Option<ChangeKind>> = BTreeMap::new();
    for change in waiting.into_iter().flatten() {
        if change.kind == ChangeKind::Delete {
            let after = (Bound::Excluded(change.path.as_path()), Bound::Unbounded);
            let mut below: BTreeSet<PathBuf> = paths_below(known.range::<Path, _>(after), &change.path, visits);
            below.extend(paths_below(state.range::<Path, _>(after).map(|(path, _)| path), &change.path, visits));
            if !below.is_empty() {
                for path in below {
                    fold(&mut state, path, ChangeKind::Delete);
                }
                if !known.contains(&change.path) {
                    continue;
                }
            }
        }
        fold(&mut state, change.path, change.kind);
    }
    state.into_iter().filter_map(|(path, kind)| kind.map(|kind| FileChange { path, kind })).collect()
}

/// The paths below the directory `dir`, from `paths`: the sorted paths that come after `dir`. `Path` sorts by component,
/// so the paths below `dir` come directly after it, and the first path that is not below it ends them. Each path that
/// the lookup reads adds one to `visits`.
fn paths_below<'a>(paths: impl Iterator<Item = &'a PathBuf>, dir: &Path, visits: &mut usize) -> BTreeSet<PathBuf> {
    paths.inspect(|_| *visits += 1).take_while(|path| path.starts_with(dir)).cloned().collect()
}

/// Puts the change `next` of `path` after the changes of `path` in `state` (spec 7's table; a row that the table does
/// not name keeps the last fact).
fn fold(state: &mut BTreeMap<PathBuf, Option<ChangeKind>>, path: PathBuf, next: ChangeKind) {
    use ChangeKind::{Create, Delete, Update};
    let entry = state.entry(path).or_insert(None);
    *entry = match (*entry, next) {
        (None, kind) => Some(kind),
        (Some(Create), Update | Create) => Some(Create),
        (Some(Create), Delete) => None,
        (Some(Update | Delete), Update | Create) => Some(Update),
        (Some(Update | Delete), Delete) => Some(Delete),
    };
}

/// A change source that a test drives: each message is the batches that wait at one moment.
pub struct ChannelSource(UnboundedReceiver<Waiting>);

impl ChannelSource {
    /// The sender of the test and the source. The source ends when the sender is dropped.
    #[must_use]
    pub fn new() -> (UnboundedSender<Waiting>, ChannelSource) {
        let (sender, receiver) = unbounded_channel();
        (sender, ChannelSource(receiver))
    }
}

impl ChangeSource for ChannelSource {
    fn next(&mut self) -> Pin<Box<dyn Future<Output = Option<Waiting>> + Send + '_>> {
        Box::pin(self.0.recv())
    }

    fn waiting(&self) -> bool {
        !self.0.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::path::PathBuf;

    use super::*;
    use ChangeKind::{Create, Delete, Update};

    fn change(path: &str, kind: ChangeKind) -> FileChange {
        FileChange { path: path.into(), kind }
    }

    /// `merge` with no known path.
    fn merge_alone(waiting: Waiting) -> Vec<FileChange> {
        merge(waiting, &BTreeSet::new())
    }

    fn merged(kinds: &[ChangeKind]) -> Vec<ChangeKind> {
        merge_alone(kinds.iter().map(|kind| vec![change("/a", *kind)]).collect()).into_iter().map(|c| c.kind).collect()
    }

    #[test]
    fn each_row_of_the_table() {
        assert_eq!(merged(&[Create, Update]), [Create]);
        assert_eq!(merged(&[Create, Delete]), []);
        assert_eq!(merged(&[Update, Update]), [Update]);
        assert_eq!(merged(&[Update, Delete]), [Delete]);
        assert_eq!(merged(&[Delete, Create]), [Update]);
    }

    #[test]
    fn a_delete_then_a_create_is_an_update() {
        // An editor that saves by rename, in one batch of the watcher.
        assert_eq!(merge_alone(vec![vec![change("/a", Delete), change("/a", Create)]]), [change("/a", Update)]);
    }

    #[test]
    fn a_create_then_a_delete_is_nothing() {
        assert_eq!(
            merge_alone(vec![vec![change("/a", Create)], vec![change("/b", Update)], vec![change("/a", Delete)]]),
            [change("/b", Update)]
        );
    }

    #[test]
    fn the_rows_that_the_table_does_not_name_keep_the_last_fact() {
        assert_eq!(merged(&[Create, Create]), [Create]);
        assert_eq!(merged(&[Delete, Delete]), [Delete]);
        assert_eq!(merged(&[Update, Create]), [Update]);
        assert_eq!(merged(&[Delete, Update]), [Update]);
        assert_eq!(merged(&[Create, Delete, Create]), [Create]);
        assert_eq!(merged(&[Update, Delete, Create, Update]), [Update]);
    }

    #[test]
    fn the_result_is_sorted_by_path_and_has_each_path_once() {
        let out = merge_alone(vec![vec![change("/b", Update), change("/a", Update)], vec![change("/b", Update)]]);
        assert_eq!(out, [change("/a", Update), change("/b", Update)]);
    }

    /// The watcher gives one `Delete` of a directory that goes (`rm -rf lib`, a rename of `lib`), on both systems. The
    /// merge gives a `Delete` of each known path below it, so that the engine drops the modules of `lib` (the group
    /// review of Tasks 9 and 10).
    #[test]
    fn the_delete_of_a_directory_is_a_delete_of_each_known_path_below_it() {
        let known: BTreeSet<PathBuf> = ["/app/lib/a.ts", "/app/lib/b/c.ts", "/app/libx.ts", "/app/main.ts"].map(PathBuf::from).into();
        assert_eq!(
            merge(vec![vec![change("/app/lib", Delete)]], &known),
            [change("/app/lib/a.ts", Delete), change("/app/lib/b/c.ts", Delete)]
        );
        // A rename of the directory and a new file at an old path: the old file is replaced.
        assert_eq!(
            merge(vec![vec![change("/app/lib", Delete)], vec![change("/app/lib/a.ts", Create)]], &known),
            [change("/app/lib/a.ts", Update), change("/app/lib/b/c.ts", Delete)]
        );
        // A known file keeps its own `Delete`; a path with nothing known below it stays as it is.
        assert_eq!(merge(vec![vec![change("/app/main.ts", Delete)]], &known), [change("/app/main.ts", Delete)]);
        assert_eq!(merge(vec![vec![change("/app/gen", Delete)]], &known), [change("/app/gen", Delete)]);
        // A sibling whose name starts with the directory's name is not below it: `lib.d` and `lib-x.ts` sort between
        // `lib` and `lib/` as strings, but `Path` sorts by component, so the range below `lib` stops before them.
        let siblings: BTreeSet<PathBuf> =
            ["/app/lib.d/x.ts", "/app/lib-x.ts", "/app/lib/a.ts", "/app/lib/b/c.ts"].map(PathBuf::from).into();
        assert_eq!(
            merge(vec![vec![change("/app/lib", Delete)]], &siblings),
            [change("/app/lib/a.ts", Delete), change("/app/lib/b/c.ts", Delete)]
        );
    }

    /// A native build deletes and writes tens of thousands of files in one batch (G40). The merge reads each path below a
    /// deleted directory a small number of times, not each known path for each delete.
    #[test]
    fn a_large_batch_of_deletes_is_near_linear() {
        const FILES: usize = 25_000;
        let build: Vec<PathBuf> = (0..FILES).map(|i| PathBuf::from(format!("/app/ios/build/d{}/f{i}.o", i / 100))).collect();
        let src: Vec<PathBuf> = (0..FILES).map(|i| PathBuf::from(format!("/app/src/d{}/m{i}.ts", i / 100))).collect();
        let known: BTreeSet<PathBuf> = build.iter().chain(&src).cloned().collect();
        let mut batch: Vec<FileChange> = build.iter().map(|p| FileChange { path: p.clone(), kind: Delete }).collect();
        batch.extend(build.iter().map(|p| FileChange { path: p.clone(), kind: Create }));
        batch.push(change("/app/ios/build", Delete));
        let updated = ["/app/src/d0/m0.ts", "/app/src/d7/m777.ts", "/app/src/d249/m24999.ts"];
        batch.extend(updated.iter().map(|p| change(p, Update)));
        let events = batch.len();

        let mut visits = 0;
        let out = merge_counted(vec![batch], &known, &mut visits);

        let got: BTreeSet<(PathBuf, ChangeKind)> = out.into_iter().map(|c| (c.path, c.kind)).collect();
        let mut want: BTreeSet<(PathBuf, ChangeKind)> = build.iter().map(|p| (p.clone(), Delete)).collect();
        want.extend(updated.iter().map(|p| (PathBuf::from(p), Update)));
        assert_eq!(got, want);
        assert!(got.contains(&(PathBuf::from("/app/ios/build/d0/f0.o"), Delete)));
        assert!(got.contains(&(PathBuf::from("/app/ios/build/d249/f24999.o"), Delete)));
        assert!(!got.iter().any(|(p, _)| p == Path::new("/app/ios/build")));
        assert!(visits <= 4 * (events + FILES), "visits {visits} for {events} events and {FILES} paths deleted");
    }

    #[tokio::test]
    async fn the_channel_source_gives_each_message_and_ends_with_its_sender() {
        let (sender, mut source) = ChannelSource::new();
        sender.send(vec![vec![change("/a", Update)], vec![change("/a", Update)]]).unwrap();
        assert_eq!(source.next().await.map(|w| w.len()), Some(2));
        drop(sender);
        assert_eq!(source.next().await, None);
    }
}
