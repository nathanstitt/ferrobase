//! The owners of the directories below the root and the change of owner (plan 9-2, rulings 26, 27 and 38).
//!
//! [`give`] reaches its target from the root descriptor one component at a time (`O_DIRECTORY | O_NOFOLLOW`, and an
//! owner check at each component), reads each directory below the target in batches of at most
//! [`fsat::LIST_BATCH`] names, computes and checks the plan of each batch first (the paths and kinds, ruling 36 of plan
//! 9-3), and then applies it entry by entry through the descriptors: a directory through its own descriptor
//! (`fchown`), a file or a link through a descriptor of the entry (`O_PATH | O_NOFOLLOW` on Linux; see
//! `change_entry`). It never follows a link, changes only an entry of the router's uid or of a uid of the range, and
//! refuses a regular file with more than one link and a special file (`bad_path`). A shard of the same uid can change
//! the tree between the check of a batch and its change, so the change opens each entry and checks its facts again
//! (the same file, kind and owner range, and one link for a regular file); an entry that changed is `bad_path`.
use std::{ffi::OsStr, io, os::fd::OwnedFd};

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::{
    fsat::{self, Facts, Kind, MAX_DEPTH, ReadStats},
    helper::checks::{is_shard_name, is_slug, range_last},
    privileged::{Code, PrivError},
};

/// The owner that a directory gets (ruling 38).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub enum Owner {
    /// The router's uid (`--router-uid`) and its group (`--router-gid`).
    Router,
    /// The slot `s` of the range: the uid and the gid `uidBase + s`.
    Slot(u32),
}

/// The target of a change of owner: a typed name, never a path (ruling 38).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub enum GiveTarget {
    /// `orgs/<slug>/`.
    Org(String),
    /// `shards/<name>/` (its `home/` and `tmp/`).
    ShardDirs(String),
    /// `run/<name>/<generation>/` (the three sockets of a shard).
    RunDir(String, u64),
}

impl GiveTarget {
    /// The components of the path of the target below the root, with the owner that each must have. A bad name is
    /// `bad_name`.
    fn components(&self) -> Result<Vec<(String, Holder)>, PrivError> {
        match self {
            GiveTarget::Org(slug) if is_slug(slug) => Ok(vec![("orgs".into(), Holder::Router), (slug.clone(), Holder::Any)]),
            GiveTarget::ShardDirs(name) if is_shard_name(name) => Ok(vec![("shards".into(), Holder::Router), (name.clone(), Holder::Any)]),
            GiveTarget::RunDir(name, generation) if is_shard_name(name) => {
                Ok(vec![("run".into(), Holder::Router), (name.clone(), Holder::Router), (generation.to_string(), Holder::Any)])
            }
            _ => Err(PrivError::Code(Code::BadName)),
        }
    }

    /// The path of the target below the root, as text.
    #[must_use]
    pub fn path(&self) -> String {
        match self {
            GiveTarget::Org(slug) => format!("orgs/{slug}"),
            GiveTarget::ShardDirs(name) => format!("shards/{name}"),
            GiveTarget::RunDir(name, generation) => format!("run/{name}/{generation}"),
        }
    }

    /// The name of the target for a log line: the slug or the shard name.
    #[must_use]
    pub fn name(&self) -> &str {
        match self {
            GiveTarget::Org(name) | GiveTarget::ShardDirs(name) | GiveTarget::RunDir(name, _) => name,
        }
    }
}

/// The range of uids of the shards and the jobs: slot `s` is the uid and the gid `base + s` (ruling 26).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UidRange {
    /// `uidBase`.
    pub base: u32,
    /// `uidRange`.
    pub count: u32,
}

/// The uids of a mode of [`crate::privileged::Privileged`]: who owns what, and the uids that a change of owner sets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UidMap {
    /// The owner of `<root>`, `helper/` and `builds/`: 0 in the helper; the router's uid in `Direct` mode; the test's
    /// uid in the helper of a test.
    pub root_uid: u32,
    /// `--router-uid`.
    pub router_uid: u32,
    /// `--router-gid`.
    pub router_gid: u32,
    /// The range of the slots: `None` in `Direct` mode.
    pub range: Option<UidRange>,
    /// When set, each change of owner sets this uid and gid, and no child gets a uid: `Direct` mode (the router's own
    /// ids) and the helper of a test (the test's own ids, ruling 41).
    pub own: Option<(u32, u32)>,
}

impl UidMap {
    /// The uid of the slot `slot`: `uidBase + slot`, with `slot < uidRange` and a checked add; never 0 and never the
    /// largest uid. Else `bad_uid` (ruling 38).
    ///
    /// # Errors
    ///
    /// `bad_uid`.
    pub fn slot_uid(&self, slot: u32) -> Result<u32, PrivError> {
        let bad = PrivError::Code(Code::BadUid);
        let range = self.range.ok_or(bad.clone())?;
        if slot >= range.count {
            return Err(bad);
        }
        let uid = range.base.checked_add(slot).ok_or(bad.clone())?;
        if uid == 0 || uid == u32::MAX {
            return Err(bad);
        }
        Ok(uid)
    }

    /// The uid and the gid of `owner`: the router's, or the slot's (`uidBase + s` for both).
    ///
    /// # Errors
    ///
    /// `bad_uid` for a slot outside the range.
    pub fn ids_of(&self, owner: Owner) -> Result<(u32, u32), PrivError> {
        match owner {
            Owner::Router => Ok((self.router_uid, self.router_gid)),
            Owner::Slot(slot) => self.slot_uid(slot).map(|uid| (uid, uid)),
        }
    }

    /// The uid and the gid that a change of owner to `ids` sets: `ids`, or the own ids of `Direct` mode and of the
    /// helper of a test.
    #[must_use]
    pub fn effective(&self, ids: (u32, u32)) -> (u32, u32) {
        self.own.unwrap_or(ids)
    }

    /// True when `uid` is a uid of the range.
    #[must_use]
    pub fn in_range(&self, uid: u32) -> bool {
        self.range.and_then(|range| range_last(range.base, range.count).map(|last| (range.base..=last).contains(&uid))).unwrap_or(false)
    }

    /// True when an entry of a tree that the walk changes may have the owner `uid`: the router's uid or a uid of the
    /// range (ruling 27).
    #[must_use]
    pub fn may_hold(&self, uid: u32) -> bool {
        uid == self.router_uid || self.in_range(uid)
    }

    /// True when a child may run with `uid`: a uid of the range; in `Direct` mode and in the helper of a test, where
    /// each child runs with the own uid, also that uid. The root helper never signals a process of another uid
    /// (checklist 61): the reap kills only a process whose socket and peer uid pass this check.
    #[must_use]
    pub fn may_run_child(&self, uid: u32) -> bool {
        self.in_range(uid) || self.own.is_some_and(|(own, _)| own == uid)
    }
}

/// A slot of the uid range (ruling 26): slot `s` is the uid and the gid `uidBase + s`. The router keeps the slot of a
/// shard or a job, never its uid: the uid comes from the slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Slot(pub u32);

impl Slot {
    /// The uid of the slot in the uids `ids`: `uidBase + s` with `s < uidRange` and a checked add.
    ///
    /// # Errors
    ///
    /// `bad_uid` for a slot outside the range, or for a map with no range (`Direct` mode).
    pub fn uid(self, ids: &UidMap) -> Result<u32, PrivError> {
        ids.slot_uid(self.0)
    }

    /// The owner that a change of owner to this slot sets.
    #[must_use]
    pub fn owner(self) -> Owner {
        Owner::Slot(self.0)
    }
}

/// The state of a slot that is not free.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Hold {
    /// True while the child of the slot runs (from the take to its exit).
    running: bool,
    /// The directories that the slot holds: each was given to the slot, and was not given back to the router yet.
    lent: u32,
}

/// The slots of the uid range of one router (rulings 26 and 55, checklist 8). A shard or a job takes the lowest free
/// slot. A slot is free again only when its child ended and each directory that was given to it was given back to the
/// router's uid: a failed give-back keeps the slot taken for the life of the router. A slot that the root helper
/// called `busy` (a quarantined slot of an earlier child that did not end in time) rests until a time on the clock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Slots {
    count: u32,
    held: std::collections::BTreeMap<u32, Hold>,
    resting: std::collections::BTreeMap<u32, i64>,
}

impl Slots {
    /// The slots `0..count` (`uidRange`), all free.
    #[must_use]
    pub fn new(count: u32) -> Slots {
        Slots { count, held: std::collections::BTreeMap::new(), resting: std::collections::BTreeMap::new() }
    }

    /// Takes the lowest free slot that does not rest at the clock time `now_ms`, for a child that starts; `None` when
    /// each slot is taken or rests.
    pub fn take(&mut self, now_ms: i64) -> Option<Slot> {
        self.resting.retain(|_, until| *until > now_ms);
        let slot = (0..self.count).find(|slot| !self.held.contains_key(slot) && !self.resting.contains_key(slot))?;
        self.held.insert(slot, Hold { running: true, lent: 0 });
        Some(Slot(slot))
    }

    /// Records that a directory was given to `slot`. Call it before the give, so that a give that fails half way keeps
    /// the slot taken.
    pub fn lend(&mut self, slot: Slot) {
        let hold = self.held.entry(slot.0).or_default();
        hold.lent = hold.lent.saturating_add(1);
    }

    /// Records that a directory of `slot` was given back to the router's uid.
    pub fn returned(&mut self, slot: Slot) {
        if let Some(hold) = self.held.get_mut(&slot.0) {
            hold.lent = hold.lent.saturating_sub(1);
        }
        self.free_if_done(slot);
    }

    /// Records that the child of `slot` ended (or never started).
    pub fn ended(&mut self, slot: Slot) {
        if let Some(hold) = self.held.get_mut(&slot.0) {
            hold.running = false;
        }
        self.free_if_done(slot);
    }

    /// The root helper called `slot` busy: the slot is not taken by this router, and is not taken again before the
    /// clock time `until_ms`. Its directories must be given back first (each `lend` has its `returned`).
    pub fn rest(&mut self, slot: Slot, until_ms: i64) {
        self.ended(slot);
        self.resting.insert(slot.0, until_ms);
    }

    /// True when `slot` is free: not taken, and each of its directories was given back.
    #[must_use]
    pub fn is_free(&self, slot: Slot) -> bool {
        slot.0 < self.count && !self.held.contains_key(&slot.0)
    }

    /// The state of `slot`: `None` when it is free, else whether its child runs and the count of directories that it
    /// holds.
    #[must_use]
    pub fn hold(&self, slot: Slot) -> Option<(bool, u32)> {
        self.held.get(&slot.0).map(|hold| (hold.running, hold.lent))
    }

    /// Frees `slot` when its child ended and it holds no directory.
    fn free_if_done(&mut self, slot: Slot) {
        if self.held.get(&slot.0).is_some_and(|hold| !hold.running && hold.lent == 0) {
            self.held.remove(&slot.0);
        }
    }
}

/// The kind of an entry of a plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum EntryKind {
    /// A directory.
    Dir,
    /// A regular file with one link.
    File,
    /// A symbolic link: its own owner changes, its target is never read.
    Link,
}

/// One entry of the plan of a walk: its path below the target (`""` is the target itself) and its kind.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct PlanEntry {
    /// The path below the target, with `/`.
    pub path: String,
    /// The kind.
    pub kind: EntryKind,
}

/// The result of a change of owner: the target, the owner, the group and the mode that it set, the count of entries
/// below it, and a digest of the plan (the SHA-256 of each `kind path` line, in order). The same tree gives the same
/// plan in each mode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GivePlan {
    /// The path of the target below the root.
    pub target: String,
    /// The uid that each entry got.
    pub uid: u32,
    /// The group of the target.
    pub gid: u32,
    /// The mode of the target.
    pub mode: u32,
    /// The count of entries below the target.
    pub entries: u64,
    /// The lower hex SHA-256 of the plan.
    pub digest: String,
}

/// The mode of a target that a slot gets for `RunDir` (ruling 42): `0710` with the router's group, so the router can
/// reach the sockets of its shard by name and list nothing. The set-group-id bit makes each socket that the shard binds
/// there get the router's group, so the shard needs no membership of that group for its `fchownat`.
pub const RUN_DIR_SLOT_MODE: u32 = 0o2710;

/// The mode of each other target (ruling 38).
pub const TARGET_MODE: u32 = 0o700;

/// The most uids of the range (A4), for `shards.uidRange` and the helper's `--uid-range`: each start looks up each uid
/// of the range, and the helper takes `uidRange + 2` connections, so a larger range would make both large.
pub const MAX_UID_RANGE: u32 = 65_536;

/// The code of an error of the system on the way to a target: a link, a file that is not a directory or a missing
/// component is `bad_path`; another error is `io`.
fn path_error(error: &io::Error) -> PrivError {
    match error.raw_os_error() {
        Some(code) if [nix::libc::ELOOP, nix::libc::ENOTDIR, nix::libc::ENOENT].contains(&code) => PrivError::Code(Code::BadPath),
        _ => PrivError::io("open a directory on the path", error),
    }
}

/// Reaches `components` from `root`, one at a time with no follow of a link, and checks the owner and the kind of each;
/// gives the descriptor of the last one.
///
/// # Errors
///
/// `bad_path` for a link, a missing directory, a file that is not a directory or another owner; `io` for another error.
pub(crate) fn reach(root: &OwnedFd, components: &[(String, Holder)], ids: &UidMap) -> Result<OwnedFd, PrivError> {
    let mut current: Option<OwnedFd> = None;
    for (name, holder) in components {
        let parent = current.as_ref().unwrap_or(root);
        let fd = fsat::open_dir(parent, OsStr::new(name)).map_err(|error| path_error(&error))?;
        let found = fsat::facts_of(&fd).map_err(|error| PrivError::io("read a directory on the path", &error))?;
        let owner_ok = match holder {
            Holder::Root => found.uid == ids.root_uid,
            Holder::Router => found.uid == ids.router_uid,
            Holder::Any => ids.may_hold(found.uid),
        };
        if found.kind != Kind::Dir || !owner_ok {
            return Err(PrivError::Code(Code::BadPath));
        }
        current = Some(fd);
    }
    current.ok_or(PrivError::Code(Code::BadPath))
}

/// The owner that a component reached by [`reach`] must have.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Holder {
    /// `root_uid` of the map.
    Root,
    /// The router's uid.
    Router,
    /// The router's uid or a uid of the range.
    Any,
}

/// The plan of a change of owner of `target`: each entry below it, with its kind, in the order of the walk of
/// [`give`] (the same walk, with no change). It holds the list of the whole tree, so only a test calls it.
///
/// # Errors
///
/// `bad_name` for a bad name; `bad_path` for a link or another owner on the way, a hard-linked file, a special file or
/// an entry of another owner below; `io` for another error.
#[cfg(feature = "test-support")]
pub fn plan(root: &OwnedFd, target: &GiveTarget, ids: &UidMap) -> Result<Vec<PlanEntry>, PrivError> {
    let top = reach(root, &target.components()?, ids)?;
    let mut out = Vec::new();
    walk(&top, "", ids, 0, None, &mut |_, _, _| Ok(()), &mut |entry| out.push(entry))?;
    Ok(out)
}

/// The step that the apply runs on each entry: the descriptor of its directory, its name and its facts.
type Step<'a> = dyn FnMut(&OwnedFd, &OsStr, &Facts) -> Result<(), PrivError> + 'a;

/// The receiver of each entry of the plan of a walk, in the order of the walk.
type Sink<'a> = dyn FnMut(PlanEntry) + 'a;

/// An entry of one batch of a directory that the walk checked: its name, its kind and its facts.
type Checked = (std::ffi::CString, EntryKind, Facts);

/// Walks the tree of the directory `dir` (whose path below the target is `prefix`), one batch of at most
/// [`fsat::LIST_BATCH`] names at a time (ruling 36 of plan 9-3): the plan of a batch is computed and checked (owner,
/// kind, link count) before any entry of it is changed; then for each entry of the batch the walk gives the entry to
/// `sink`, enters a directory through its own descriptor (one descriptor and one batch for each level), and runs `step`
/// on the entry after the entries below it. So a later batch, and each directory below, is read only after the
/// entries before it were applied.
fn walk(
    dir: &OwnedFd,
    prefix: &str,
    ids: &UidMap,
    depth: usize,
    stats: Option<&ReadStats>,
    step: &mut Step<'_>,
    sink: &mut Sink<'_>,
) -> Result<(), PrivError> {
    if depth >= MAX_DEPTH {
        return Err(PrivError::Code(Code::BadPath));
    }
    let listed = |error: io::Error| PrivError::io("list a directory of the walk", &error);
    let mut batches = fsat::Batches::open(dir, stats).map_err(listed)?;
    loop {
        let mut names = batches.next_batch().map_err(listed)?;
        if names.is_empty() {
            return Ok(());
        }
        // The order in a batch is not the order of the file system, so a tree of small directories gives the same
        // digest in each mode and on each system.
        names.sort();
        for (name, kind, found) in check_batch(dir, ids, names)? {
            let os_name = fsat::os(&name);
            let path = if prefix.is_empty() { fsat::text_of(&name) } else { format!("{prefix}/{}", fsat::text_of(&name)) };
            sink(PlanEntry { path: path.clone(), kind });
            if kind == EntryKind::Dir {
                let child = fsat::open_dir(dir, os_name).map_err(|error| path_error(&error))?;
                let opened = fsat::facts_of(&child).map_err(|error| PrivError::io("read a directory of the walk", &error))?;
                // The directory that was opened is the one that was checked, not one swapped in between.
                if opened.id != found.id || !ids.may_hold(opened.uid) {
                    return Err(PrivError::Code(Code::BadPath));
                }
                walk(&child, &path, ids, depth + 1, stats, step, sink)?;
            }
            step(dir, os_name, &found)?;
        }
    }
}

/// The plan of one batch `names` of the directory `dir`: the facts of each entry, read with no follow of a link. An
/// entry of another owner, a regular file with more than one link, a socket or a special file is `bad_path`, and then
/// no entry of the batch is changed. An entry that went since the read of the batch is left out.
fn check_batch(dir: &OwnedFd, ids: &UidMap, names: Vec<std::ffi::CString>) -> Result<Vec<Checked>, PrivError> {
    let mut checked = Vec::with_capacity(names.len());
    for name in names {
        let Some(found) = fsat::facts_at(dir, fsat::os(&name)).map_err(|error| PrivError::io("read an entry of the walk", &error))? else {
            continue;
        };
        if !ids.may_hold(found.uid) {
            return Err(PrivError::Code(Code::BadPath));
        }
        let kind = match found.kind {
            Kind::Dir => EntryKind::Dir,
            Kind::File if found.nlink == 1 => EntryKind::File,
            Kind::Link => EntryKind::Link,
            Kind::File | Kind::Socket | Kind::Special => return Err(PrivError::Code(Code::BadPath)),
        };
        checked.push((name, kind, found));
    }
    Ok(checked)
}

/// Removes each socket below the directory `dir` (ruling R-4-1): a shard that ended with no clean stop leaves the
/// sockets that it bound in its generation directory, and a give refuses a socket. The walk goes through descriptors,
/// with no follow of a link, and reads each directory in batches of at most [`fsat::LIST_BATCH`] names from one stream
/// (it removes only some entries, so a read again from the start would not move on); it removes only socket entries of
/// an owner that [`UidMap::may_hold`] permits, and leaves each other entry for the walk of the give, which refuses an
/// unexpected kind.
fn remove_sockets(dir: &OwnedFd, ids: &UidMap, depth: usize, stats: Option<&ReadStats>) -> Result<(), PrivError> {
    if depth >= MAX_DEPTH {
        return Err(PrivError::Code(Code::BadPath));
    }
    let listed = |error: io::Error| PrivError::io("list a directory for its sockets", &error);
    // The sockets go while the stream is open: POSIX `readdir` leaves it open whether a name that is removed or added
    // after the `opendir` comes, and gives each other name once. A socket that this loop removed was read already; a
    // socket that a slot uid binds during the loop and that does not come is refused by the walk of the give.
    let mut batches = fsat::Batches::open(dir, stats).map_err(listed)?;
    loop {
        let names = batches.next_batch().map_err(listed)?;
        if names.is_empty() {
            return Ok(());
        }
        for name in names {
            remove_socket_entry(dir, &name, ids, depth, stats)?;
        }
    }
}

/// The step of [`remove_sockets`] on the entry `name` of `dir`: a socket goes, a directory is entered.
fn remove_socket_entry(
    dir: &OwnedFd,
    name: &std::ffi::CString,
    ids: &UidMap,
    depth: usize,
    stats: Option<&ReadStats>,
) -> Result<(), PrivError> {
    let os_name = fsat::os(name);
    let Some(found) = fsat::facts_at(dir, os_name).map_err(|error| PrivError::io("read an entry for its sockets", &error))? else {
        return Ok(());
    };
    if !ids.may_hold(found.uid) {
        return Err(PrivError::Code(Code::BadPath));
    }
    match found.kind {
        // ENOENT: the socket went after the read (the slot uid removed it), which is the aim of this step.
        Kind::Socket => match fsat::unlink_at(dir, os_name) {
            Ok(()) => Ok(()),
            Err(error) if error.raw_os_error() == Some(nix::libc::ENOENT) => Ok(()),
            Err(error) => {
                tracing::warn!(op = "give", error = %error, "the removal of a socket failed");
                Err(PrivError::io("remove a socket", &error))
            }
        },
        Kind::Dir => {
            let child = fsat::open_dir(dir, os_name).map_err(|error| path_error(&error))?;
            let opened = fsat::facts_of(&child).map_err(|error| PrivError::io("read a directory for its sockets", &error))?;
            if opened.id != found.id || !ids.may_hold(opened.uid) {
                return Err(PrivError::Code(Code::BadPath));
            }
            remove_sockets(&child, ids, depth + 1, stats)
        }
        Kind::File | Kind::Link | Kind::Special => Ok(()),
    }
}

/// The line of an entry in a digest.
fn digest_line(entry: &PlanEntry) -> String {
    format!("{:?} {}\n", entry.kind, entry.path)
}

/// The lower hex text of a SHA-256.
fn hex_of(hasher: Sha256) -> String {
    hasher.finalize().iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The digest of a plan: the SHA-256 of each `kind path` line, in order. A give computes the same digest while it
/// walks, with no list of the tree.
#[must_use]
pub fn digest(entries: &[PlanEntry]) -> String {
    let mut hasher = Sha256::new();
    for entry in entries {
        hasher.update(digest_line(entry).as_bytes());
    }
    hex_of(hasher)
}

/// Gives `target` and each entry below it to `to` (ruling 27, with ruling 36 of plan 9-3): one walk that reads each
/// directory in batches and checks the plan of each batch before it changes an entry of it ("plan first" for each
/// batch of each directory, not for the whole tree); the changes go entry by entry through the descriptors. The count
/// and the digest of the [`GivePlan`] are computed while it walks. A refusal in a later directory leaves the earlier
/// directories changed; the target keeps its owner and mode (it changes last). The target gets the mode 0700, or for
/// `RunDir` to a slot [`RUN_DIR_SLOT_MODE`] with the router's group (ruling 42). The uids that it sets are those of
/// [`UidMap::effective`].
///
/// # Errors
///
/// `bad_name` for a bad name; `bad_path` for a link or another owner on the way, a hard-linked file, a special file or
/// an entry of another owner below; `bad_uid` for a slot outside the range; `bad_path` when an entry went between the
/// walk's read of it and its change (ENOENT: the tree changed); `io` when a change fails otherwise.
pub fn give(root: &OwnedFd, target: &GiveTarget, to: Owner, ids: &UidMap) -> Result<GivePlan, PrivError> {
    give_with(root, target, to, ids, None, &mut |_| {})
}

/// [`give`] with the counts of its directory reads in `stats` (the helper's engine gives the stats of a test).
///
/// # Errors
///
/// The errors of [`give`].
pub(crate) fn give_counted(
    root: &OwnedFd,
    target: &GiveTarget,
    to: Owner,
    ids: &UidMap,
    stats: Option<&ReadStats>,
) -> Result<GivePlan, PrivError> {
    give_with(root, target, to, ids, stats, &mut |_| {})
}

/// [`give`], with `before_change` run on the name of each entry just before its change (a test seam of the root-run
/// fix: a test changes the tree in the window between the walk's read of an entry and its change, as a racing slot uid
/// can), and the counts of the directory reads in `stats`.
///
/// # Errors
///
/// The errors of [`give`].
#[cfg(feature = "test-support")]
pub fn give_racing(
    root: &OwnedFd,
    target: &GiveTarget,
    to: Owner,
    ids: &UidMap,
    stats: Option<&ReadStats>,
    before_change: &mut dyn FnMut(&OsStr),
) -> Result<GivePlan, PrivError> {
    give_with(root, target, to, ids, stats, before_change)
}

/// The error of a change of an entry by its name: ENOENT means that the slot uid removed or renamed the entry after
/// the walk read it (`mv`, `rm` of its own tree), so the tree is not as the plan read it: `bad_path`. Each other error
/// (EPERM, EIO, ENOSPC, EROFS, …) is a fault: `io`. ENOTDIR and ELOOP cannot come from a change by a single name
/// relative to an open directory with no follow of a link.
fn change_error(step: &'static str, error: &io::Error) -> PrivError {
    if error.raw_os_error() == Some(nix::libc::ENOENT) { PrivError::Code(Code::BadPath) } else { PrivError::io(step, error) }
}

/// True when `now` is still the entry that the check of its batch saw as `found`: the same file (device and inode), the
/// same kind, an owner that the walk may change, and for a regular file one link (fix round 1, I2). A new entry can get
/// the inode of a removed one: it passes only with the same kind, such an owner and one link, so the walk may change it
/// as it may change each entry of the tree.
fn same_entry(now: &Facts, found: &Facts, ids: &UidMap) -> bool {
    now.id == found.id && now.kind == found.kind && ids.may_hold(now.uid) && (now.kind != Kind::File || now.nlink == 1)
}

/// Changes the owner of the file or link `name` of `dir`, which the check of its batch saw as `found` (fix round 1,
/// I2): a slot uid can put another file in that name between the check and the change (a hard link to a file of
/// another owner, or another link), so the entry is checked again at its change and refused with `bad_path` when it
/// is not the one that was checked. On Linux the change goes through a descriptor of the entry itself
/// ([`fsat::open_entry`], `O_PATH | O_NOFOLLOW`), so the entry that was checked is the one that changes. On another
/// system a regular file goes the same way (opened with `O_NOFOLLOW | O_NONBLOCK`); a link cannot be opened there, so
/// it is checked again by name just before the change by name with no follow, and a swap in that short window stays
/// possible.
fn change_entry(
    dir: &OwnedFd,
    name: &OsStr,
    found: &Facts,
    ids: &UidMap,
    (uid, gid): (u32, u32),
    failed: &dyn Fn(io::Error) -> PrivError,
) -> Result<(), PrivError> {
    let by_descriptor = cfg!(target_os = "linux") || found.kind == Kind::File;
    if by_descriptor {
        let fd = fsat::open_entry(dir, name).map_err(|error| match error.raw_os_error() {
            // A link in the place of the checked file (O_NOFOLLOW without O_PATH).
            Some(nix::libc::ELOOP) => PrivError::Code(Code::BadPath),
            _ => failed(error),
        })?;
        if !same_entry(&fsat::facts_of(&fd).map_err(failed)?, found, ids) {
            return Err(PrivError::Code(Code::BadPath));
        }
        return fsat::chown_entry(&fd, uid, gid).map_err(failed);
    }
    match fsat::facts_at(dir, name).map_err(failed)? {
        Some(now) if same_entry(&now, found, ids) => fsat::chown_at(dir, name, uid, gid).map_err(failed),
        _ => Err(PrivError::Code(Code::BadPath)),
    }
}

/// [`give`], with the seam `before_change`.
fn give_with(
    root: &OwnedFd,
    target: &GiveTarget,
    to: Owner,
    ids: &UidMap,
    stats: Option<&ReadStats>,
    before_change: &mut dyn FnMut(&OsStr),
) -> Result<GivePlan, PrivError> {
    let (uid, gid) = ids.effective(ids.ids_of(to)?);
    let run_dir_slot = matches!((target, to), (GiveTarget::RunDir(..), Owner::Slot(_))) && ids.range.is_some();
    let (target_gid, mode) = if run_dir_slot { (ids.effective((uid, ids.router_gid)).1, RUN_DIR_SLOT_MODE) } else { (gid, TARGET_MODE) };
    // An org tree also gets its sockets removed (plan 9-2, Task 9): a shard that ended with no clean close of the org
    // leaves the control socket of the core (`<data>/control.sock`), and the walk refuses a socket, so the org could
    // never open again. A socket is no data: the next open binds it again.
    if matches!((target, to), (GiveTarget::RunDir(..) | GiveTarget::Org(_), Owner::Router)) {
        remove_sockets(&reach(root, &target.components()?, ids)?, ids, 0, stats)?;
    }
    let top = reach(root, &target.components()?, ids)?;
    let (mut entries, mut hasher) = (0_u64, Sha256::new());
    let mut tally = |entry: PlanEntry| {
        entries = entries.saturating_add(1);
        hasher.update(digest_line(&entry).as_bytes());
    };
    let mut change = |dir: &OwnedFd, name: &OsStr, found: &Facts| -> Result<(), PrivError> {
        let failed = |error: io::Error| {
            tracing::warn!(op = "give", target = %target.path(), error = %error, "a change of owner failed");
            change_error("change the owner of an entry", &error)
        };
        before_change(name);
        match found.kind {
            Kind::Dir => {
                let child = fsat::open_dir(dir, name).map_err(|error| path_error(&error))?;
                let opened = fsat::facts_of(&child).map_err(failed)?;
                if opened.id != found.id || !ids.may_hold(opened.uid) {
                    return Err(PrivError::Code(Code::BadPath));
                }
                fsat::chown_fd(&child, uid, gid).map_err(failed)
            }
            _ => change_entry(dir, name, found, ids, (uid, gid), &failed),
        }
    };
    walk(&top, "", ids, 0, stats, &mut change, &mut tally)?;
    let failed = |error: io::Error| {
        tracing::warn!(op = "give", target = %target.path(), error = %error, "the change of the target failed");
        PrivError::io("change the owner and the mode of the target", &error)
    };
    fsat::chown_fd(&top, uid, target_gid).map_err(failed)?;
    fsat::chmod_fd(&top, mode).map_err(failed)?;
    Ok(GivePlan { target: target.path(), uid, gid: target_gid, mode, entries, digest: hex_of(hasher) })
}
