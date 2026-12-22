//! The update store under `<data>/ota` (spec section 8):
//!
//! ```text
//! <data>/ota/
//!     lock                    an exclusive lock, held only during a change
//!     index.json              the releases ([`Index`]); replaced by a rename
//!     binaries/ios/<fingerprint>.json   the link-set record of an iOS binary ([`Store::register_ios_binary`])
//!     updates/<update id>/    a copy of a bundle, never changed: native.json, the launch file, the assets,
//!                             and manifest.json (the One.Updates manifest of section 7)
//! ```
//!
//! An import copies a bundle into a new directory `tmp-<16 hex>` beside `updates/`, verifies the copy, writes each file
//! and directory to the disk, renames it to `updates/<update id>`, and writes `updates/` to the disk. So an update
//! directory is complete or absent, also after a power loss. A read never changes or repairs an update; an import of
//! an id whose directory does not verify (a damaged disk, a hand edit) deletes that directory and copies the bundle
//! again, under the lock.
//!
//! A release writes the new index to `index.json.tmp-<16 hex>`, writes it to the disk, renames it to `index.json`,
//! writes the store directory to the disk, and then sweeps: it deletes each update that no list names and each `tmp-`
//! entry that a stopped change left. Each step leaves a store that reads.
use std::collections::BTreeMap;
use std::hash::{BuildHasher, Hasher};
use std::path::{Path, PathBuf};

use ferrobase_build::{
    KnownBytecode, LinkedSet, ManifestError, NativeManifest, Platform, UpdateError, no_duplicate_keys, read_native_manifest,
    read_native_manifest_allowing, update_manifest, update_manifest_json,
};
use serde::Serialize;

/// The most releases that one (channel, platform, fingerprint) keeps.
pub const MAX_RELEASES: usize = 10;
/// The most channels of a store.
pub const MAX_CHANNELS: usize = 16;
/// The most files of one update (without `native.json`).
pub const MAX_FILES: usize = 10_000;
/// The largest file of an update.
pub const MAX_FILE_BYTES: u64 = 256 * 1024 * 1024;
/// The `formatVersion` of `index.json`.
pub const INDEX_FORMAT_VERSION: u32 = 1;
/// The channel when none is given.
pub const DEFAULT_CHANNEL: &str = "production";

/// The name of the One.Updates manifest in an update directory.
const MANIFEST: &str = "manifest.json";
/// The name of the index in the store directory.
const INDEX: &str = "index.json";
/// The name of the audit file in the store directory: one line for each replaced record.
const AUDIT: &str = "audit.log";
/// The name of the generation file in the store directory.
const GENERATION: &str = "generation";
/// The length of the nonce of a generation: hex characters.
const NONCE_LEN: usize = 16;
/// The largest `index.json` that a read takes (review of Task 15, item 4): a larger file is a damaged index. An index
/// of [`MAX_CHANNELS`] channels of lines of [`MAX_RELEASES`] releases is far smaller.
pub const MAX_INDEX_BYTES: u64 = 64 * 1024 * 1024;
/// The directory of the link-set records of iOS binaries, below the store directory.
const RECORDS: &str = "binaries/ios";
/// The launch file of a bytecode bundle.
const HBC_LAUNCH: &str = "bundle.hbc";

/// A channel name: `[a-z][a-z0-9-]{0,31}`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Channel(String);

impl std::str::FromStr for Channel {
    type Err = String;

    fn from_str(name: &str) -> Result<Self, Self::Err> {
        let bytes = name.as_bytes();
        let valid = bytes.first().is_some_and(u8::is_ascii_lowercase)
            && bytes.len() <= 32
            && bytes.iter().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-');
        if valid {
            Ok(Channel(name.to_string()))
        } else {
            Err(format!("the channel name {name:?} does not have the form [a-z][a-z0-9-]{{0,31}}"))
        }
    }
}

impl Channel {
    /// The name.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The default channel, `production`.
    #[must_use]
    pub fn production() -> Channel {
        Channel(DEFAULT_CHANNEL.to_string())
    }
}

/// What made a release.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    /// `ferrobase serve` released the bundle that it built at start.
    Serve,
    /// An operator released the update (`ferrobase ota publish`).
    Publish,
}

/// One release of a line.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Release {
    /// The update id.
    pub update_id: String,
    /// The bundle id of the update's `native.json`.
    pub bundle_id: String,
    /// The time of the first release, as [`rfc3339`] writes it.
    pub released_at: String,
    /// What made the release.
    pub source: Source,
}

/// The releases of one (channel, platform, fingerprint).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Line {
    /// False: a binary of this fingerprint gets no update (426).
    pub active: bool,
    /// The update id that the line serves; always one of `releases`.
    pub current: String,
    /// The releases, the oldest first; at most [`MAX_RELEASES`].
    pub releases: Vec<Release>,
}

/// `index.json`: channel, then platform (`ios`, `android`), then fingerprint.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Index {
    /// [`INDEX_FORMAT_VERSION`].
    pub format_version: u32,
    /// The count of the changes of the store: each change that writes the index adds one, under the lock. The file
    /// `generation` beside the index holds the same number, for a reader that must not read the index to see a change.
    pub generation: u64,
    /// 16 random hex characters that each change writes with its generation (review of Task 15, item 1); the file
    /// `generation` holds the same pair. A counter that comes back to a number (a backup put back, then as many
    /// changes) comes back with another nonce. Empty only in the index of a store with no change.
    pub nonce: String,
    /// The lines.
    pub channels: BTreeMap<String, BTreeMap<String, BTreeMap<String, Line>>>,
}

/// The generation of the store: the pair of the index's counter and nonce, as the file `generation` holds it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Generation {
    /// The counter.
    pub number: u64,
    /// The nonce of the change; empty for a store with no change.
    pub nonce: String,
}

impl Index {
    /// The index of a store with no release.
    fn empty() -> Index {
        Index { format_version: INDEX_FORMAT_VERSION, generation: 0, nonce: String::new(), channels: BTreeMap::new() }
    }

    /// The generation of this index: its counter and its nonce.
    #[must_use]
    pub fn generation_pair(&self) -> Generation {
        Generation { number: self.generation, nonce: self.nonce.clone() }
    }

    /// The checks of a read: the format, the limits, the form of each key and id, and `current` in its list.
    fn check(&self) -> Result<(), String> {
        if self.format_version != INDEX_FORMAT_VERSION {
            return Err(format!("formatVersion is {}; this store reads {INDEX_FORMAT_VERSION}", self.format_version));
        }
        if !(is_lower_hex(&self.nonce, NONCE_LEN) || (self.nonce.is_empty() && self.generation == 0)) {
            return Err(format!("the nonce {:?} does not have the form [0-9a-f]{{{NONCE_LEN}}}", self.nonce));
        }
        if self.channels.len() > MAX_CHANNELS {
            return Err(format!("it has {} channels; a store has at most {MAX_CHANNELS}", self.channels.len()));
        }
        for (channel, platforms) in &self.channels {
            channel.parse::<Channel>()?;
            if platforms.is_empty() {
                return Err(format!("the channel {channel} has no release"));
            }
            for (platform, lines) in platforms {
                platform.parse::<Platform>()?;
                if lines.is_empty() {
                    return Err(format!("the channel {channel} has no release for {platform}"));
                }
                for (fingerprint, line) in lines {
                    let at = format!("{channel} {platform} {fingerprint}");
                    if !is_fingerprint(fingerprint) {
                        return Err(format!("{at}: a fingerprint has the form [0-9a-f]{{20}}"));
                    }
                    if line.releases.is_empty() || line.releases.len() > MAX_RELEASES {
                        return Err(format!("{at} has {} releases; a line has 1 to {MAX_RELEASES}", line.releases.len()));
                    }
                    let mut seen = std::collections::BTreeSet::new();
                    for release in &line.releases {
                        if !is_update_id(&release.update_id) || !seen.insert(release.update_id.as_str()) {
                            return Err(format!("{at}: the update id {:?} is not valid or is in the list twice", release.update_id));
                        }
                        if !is_lower_hex(&release.bundle_id, 20) {
                            return Err(format!("{at}: the bundle id {:?} does not have the form [0-9a-f]{{20}}", release.bundle_id));
                        }
                        if parse_rfc3339(&release.released_at).is_none() {
                            return Err(format!(
                                "{at}: releasedAt {:?} is not a time of the form 2026-12-07T09:30:00Z",
                                release.released_at
                            ));
                        }
                    }
                    if !seen.contains(line.current.as_str()) {
                        return Err(format!("{at}: the current update {:?} is not in the list", line.current));
                    }
                }
            }
        }
        Ok(())
    }

    /// Each update id that a list names.
    fn named(&self) -> std::collections::BTreeSet<&str> {
        self.channels
            .values()
            .flat_map(BTreeMap::values)
            .flat_map(BTreeMap::values)
            .flat_map(|line| line.releases.iter().map(|release| release.update_id.as_str()))
            .collect()
    }

    /// The text of `index.json`: indented by four spaces, with a last line end.
    fn to_json(&self) -> Result<Vec<u8>, serde_json::Error> {
        let mut text = Vec::new();
        let mut serializer = serde_json::Serializer::with_formatter(&mut text, serde_json::ser::PrettyFormatter::with_indent(b"    "));
        self.serialize(&mut serializer)?;
        text.push(b'\n');
        Ok(text)
    }
}

/// Whether a read refuses a damaged update ([`Damage`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Strict {
    Yes,
    No,
}

/// A release of the index whose update is not in the store as the release says: no `native.json`, or one of another
/// platform, fingerprint or bundle id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Damage {
    /// The channel of the line.
    pub channel: String,
    /// The platform of the line.
    pub platform: Platform,
    /// The fingerprint of the line.
    pub fingerprint: String,
    /// The update that the release names.
    pub update_id: String,
    /// What is wrong.
    pub reason: String,
    /// The store has no directory of the update (an index put back from a backup names an update that a sweep
    /// deleted: final review, S4). The next release of the line replaces such a release.
    pub missing: bool,
}

/// The line of a release after the call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Released {
    /// The channel.
    pub channel: String,
    /// The platform of the update.
    pub platform: Platform,
    /// The fingerprint of the update.
    pub fingerprint: String,
    /// The current update of the line after the call.
    pub current: String,
    /// False when the call changed nothing (a `serve` release of an update that is in the list).
    pub changed: bool,
    /// The fingerprints of the lines of this channel and platform that the call set inactive (a publish of a new line);
    /// empty for each other call.
    pub retired: Vec<String>,
}

/// The text of the warning of a publish that set lines inactive: the new line and each retired line
/// (`<channel> <platform> <fingerprint>`).
fn retired_text(channel: &str, platform: Platform, fingerprint: &str, retired: &[String]) -> String {
    let lines: Vec<String> = retired.iter().map(|other| format!("{channel} {platform} {other}")).collect();
    format!(
        "ota: the publish of the new line {channel} {platform} {fingerprint} set these lines inactive (their binaries now get 426; publish to a line to set it active again): {}",
        lines.join(", ")
    )
}

/// `2026-12-07T09:30:00Z` for 1 796 635 800: the UTC time of `seconds` since 1970, to the second.
#[must_use]
pub fn rfc3339(seconds: u64) -> String {
    // The civil date of a count of days since 1970-01-01 (H. Hinnant, `civil_from_days`), for days that are not
    // negative: eras of 400 years (146 097 days) that start on 1 March, so that the leap day is the last day of a year.
    let days = seconds / 86_400 + 719_468;
    let era = days / 146_097;
    let day_of_era = days % 146_097;
    let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_from_march = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_from_march + 2) / 5 + 1;
    let month = if month_from_march < 10 { month_from_march + 3 } else { month_from_march - 9 };
    let year = era * 400 + year_of_era + u64::from(month <= 2);
    let time = seconds % 86_400;
    format!("{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z", time / 3600, time % 3600 / 60, time % 60)
}

/// The seconds since 1970 of a time that [`rfc3339`] writes, or none for any other text (another form, a day or a time
/// that does not exist, a year before 1970).
fn parse_rfc3339(text: &str) -> Option<u64> {
    let bytes = text.as_bytes();
    let form = bytes.len() == 20
        && bytes.iter().enumerate().all(|(at, b)| match at {
            4 | 7 => *b == b'-',
            10 => *b == b'T',
            13 | 16 => *b == b':',
            19 => *b == b'Z',
            _ => b.is_ascii_digit(),
        });
    if !form {
        return None;
    }
    let number = |range: std::ops::Range<usize>| text[range].parse::<u64>().ok();
    let (year, month, day) = (number(0..4)?, number(5..7)?, number(8..10)?);
    let (hour, minute, second) = (number(11..13)?, number(14..16)?, number(17..19)?);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    // H. Hinnant's `days_from_civil`: eras of 400 years that start on 1 March.
    let shifted = if month <= 2 { year.checked_sub(1)? } else { year };
    let era = shifted / 400;
    let year_of_era = shifted % 400;
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = (era * 146_097 + day_of_era).checked_sub(719_468)?;
    let seconds = days * 86_400 + hour * 3600 + minute * 60 + second;
    // 30 February gives another date: the text must be the one that the time gives.
    (rfc3339(seconds) == text).then_some(seconds)
}

/// The steps of a change after which a test can stop it, as a killed process stops.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    /// The files of an import are in its `tmp-` directory, on the disk.
    Copied,
    /// The `tmp-` directory of an import is `updates/<id>`.
    UpdateRenamed,
    /// The new index is in `index.json.tmp-<hex>`, on the disk.
    IndexTempWritten,
    /// The new index is `index.json`; the sweep has not run.
    IndexRenamed,
    /// The repair of a damaged update: the new copy is in its `tmp-` directory, verified and on the disk.
    RepairCopied,
    /// The repair of a damaged update: the first file of the new copy has replaced its file in the update directory.
    RepairFileReplaced,
}

#[cfg(test)]
thread_local! {
    /// The step after which the change of this thread stops.
    static STOP_AFTER: std::cell::Cell<Option<Step>> = const { std::cell::Cell::new(None) };
    /// The count of changes that stopped.
    static STOPPED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// The step after which the change of this thread fails as an error fails: its clean-up runs.
    static FAIL_AFTER: std::cell::Cell<Option<Step>> = const { std::cell::Cell::new(None) };
    /// Each path that this thread synced, in order.
    static SYNCED: std::cell::RefCell<Vec<PathBuf>> = const { std::cell::RefCell::new(Vec::new()) };
    /// A path whose sync fails in this thread.
    static FAIL_SYNC: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

/// In a test: `Err(OtaError::Io { action: "stop", .. })` when the test stops the change after `step`, as a killed
/// process stops (the caller does no clean-up), or `Err(OtaError::Io { action: "fail", .. })` when the test makes it
/// fail there (the clean-up runs).
#[cfg(test)]
fn stop_after(step: Step, path: &Path) -> Result<(), OtaError> {
    let error = |action| OtaError::Io {
        action,
        path: path.to_path_buf(),
        source: std::io::Error::other(format!("the test {action}s after {step:?}")),
    };
    if STOP_AFTER.get() == Some(step) {
        STOPPED.set(STOPPED.get() + 1);
        return Err(error("stop"));
    }
    if FAIL_AFTER.get() == Some(step) {
        return Err(error("fail"));
    }
    Ok(())
}

/// Outside the tests a change never stops after a step.
#[cfg(not(test))]
#[inline]
fn stop_after(_step: Step, _path: &Path) -> Result<(), OtaError> {
    Ok(())
}

/// In a test: a hold of one read of the index of the store at `root`, between the read of `index.json` and its checks
/// (it fires one time).
#[cfg(test)]
struct ReadHold {
    root: PathBuf,
    read: std::sync::mpsc::Sender<()>,
    go: std::sync::mpsc::Receiver<()>,
}

#[cfg(test)]
static READ_HOLD: std::sync::Mutex<Option<ReadHold>> = std::sync::Mutex::new(None);

/// In a test: the store whose writer says `blocked` when its exclusive lock must wait.
#[cfg(test)]
static LOCK_WAIT: std::sync::Mutex<Option<(PathBuf, std::sync::mpsc::Sender<&'static str>)>> = std::sync::Mutex::new(None);

#[cfg(test)]
fn read_hold(root: &Path) {
    let hold = {
        let mut slot = READ_HOLD.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if slot.as_ref().is_some_and(|hold| hold.root == root) { slot.take() } else { None }
    };
    if let Some(hold) = hold {
        let _ = hold.read.send(());
        let _ = hold.go.recv();
    }
}

#[cfg(not(test))]
#[inline]
fn read_hold(_root: &Path) {}

#[cfg(test)]
fn lock_wait(root: &Path) {
    let slot = LOCK_WAIT.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((_, sender)) = slot.as_ref().filter(|(at, _)| at == root) {
        let _ = sender.send("blocked");
    }
}

#[cfg(not(test))]
#[inline]
fn lock_wait(_root: &Path) {}

/// In a test: records a sync, and fails it for the path of `FAIL_SYNC`.
#[cfg(test)]
fn sync_hook(path: &Path) -> Result<(), OtaError> {
    SYNCED.with_borrow_mut(|synced| synced.push(path.to_path_buf()));
    if FAIL_SYNC.with_borrow(|fail| fail.as_deref() == Some(path)) {
        return Err(OtaError::Io { action: "sync", path: path.to_path_buf(), source: std::io::Error::other("the test fails this sync") });
    }
    Ok(())
}

/// Outside the tests a sync has no hook.
#[cfg(not(test))]
#[inline]
fn sync_hook(_path: &Path) -> Result<(), OtaError> {
    Ok(())
}

/// Whether the store takes a plain JavaScript bundle (only the test flag allows it: a phone runs bytecode).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlainJs {
    /// A plain JavaScript bundle is `plain_js_refused`.
    Refuse,
    /// A plain JavaScript bundle is imported.
    Allow,
}

/// An update that is in the store after an import.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Imported {
    /// The update id (the name of its directory).
    pub update_id: String,
    /// The bundle id of `native.json`.
    pub bundle_id: String,
    /// The platform of the bundle.
    pub platform: Platform,
    /// The fingerprint of the bundle.
    pub fingerprint: String,
    /// The bytecode version of the launch file; none for plain JavaScript.
    pub bytecode_version: Option<u32>,
    /// False when the store already held the update.
    pub copied: bool,
}

/// An error of the store. Each kind has one stable code ([`OtaError::code`]).
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum OtaError {
    /// The bundle does not verify against its `native.json`, or a path breaks the grammar of the update id.
    #[error("the bundle in {dir} is not valid: {reason}")]
    BundleInvalid {
        /// The bundle directory.
        dir: PathBuf,
        /// What is wrong.
        reason: String,
    },
    /// The bundle was built without `--fingerprint`.
    #[error("the bundle in {dir} has no fingerprint: build it with --fingerprint")]
    NoFingerprint {
        /// The bundle directory.
        dir: PathBuf,
    },
    /// A plain JavaScript bundle, without the test flag.
    #[error("the bundle in {dir} is plain JavaScript; only Hermes bytecode is served")]
    PlainJsRefused {
        /// The bundle directory.
        dir: PathBuf,
    },
    /// The store has no such update.
    #[error("the store has no update {id}")]
    UnknownUpdate {
        /// The update id that was asked for.
        id: String,
    },
    /// A release rollback found no release before the current one.
    #[error("{what}")]
    NoEarlierRelease {
        /// What is missing.
        what: String,
    },
    /// More than one active fingerprint, and none was given.
    #[error("{what}")]
    AmbiguousFingerprint {
        /// The fingerprints.
        what: String,
    },
    /// A limit of section 15.
    #[error("{what}")]
    Limit {
        /// The limit and the value.
        what: String,
    },
    /// The store, or an update of it, does not verify.
    #[error("the update store in {dir} is not valid: {reason}")]
    StoreInvalid {
        /// The directory that does not verify.
        dir: PathBuf,
        /// What is wrong.
        reason: String,
    },
    /// The index has no such (channel, platform, fingerprint) line.
    #[error("the index has no line {channel} {platform} {fingerprint}")]
    UnknownLine {
        /// The channel.
        channel: String,
        /// The platform.
        platform: Platform,
        /// The fingerprint.
        fingerprint: String,
    },
    /// A release rollback of a line that is retired (inactive).
    #[error("{what}: publish an update to the line first")]
    LineRetired {
        /// The line, or the retired lines.
        what: String,
    },
    /// The store has no link-set record for the fingerprint of an iOS update.
    #[error(
        "the store has no link-set record of the iOS fingerprint {fingerprint}: register the record of the binary with \
         `ferrobase ota register --fingerprint {fingerprint} --record <file>` (the file that `ota embed` wrote)"
    )]
    IosRecordMissing {
        /// The fingerprint.
        fingerprint: String,
    },
    /// A new link-set record that a live iOS release does not fit (review of Task 14, item 3): the release uses a group
    /// or a framework that the new record does not hold. Retire those lines first.
    #[error(
        "the link-set record of the iOS fingerprint {fingerprint} is not changed: {what}; retire these lines first \
         (`ferrobase ota retire`)"
    )]
    RecordConflict {
        /// The fingerprint.
        fingerprint: String,
        /// Each live release that needs more than the new record, and what it needs.
        what: String,
    },
    /// A release rollback of an iOS line to a release that the link-set record of its fingerprint does not hold
    /// (review of Task 15, item 3): the record was replaced by a narrower one after the release.
    #[error("{what}. Roll back to another release (`--to`), or publish an update that the record holds")]
    RollbackConflict {
        /// The line, the release and what it needs.
        what: String,
    },
    /// A link-set record cannot be read or is not the record of its fingerprint, or an update uses a group or a
    /// framework that the record does not hold: the code and the message of `ferrobase_build`.
    #[error("{0}")]
    LinkSet(ferrobase_build::BuildError),
    /// A file operation failed.
    #[error("{action} {path}: {source}")]
    Io {
        /// What the store did.
        action: &'static str,
        /// The path.
        path: PathBuf,
        /// The cause.
        source: std::io::Error,
    },
}

impl OtaError {
    /// The stable code of the error (spec section 16).
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            OtaError::BundleInvalid { .. } => "ota_bundle_invalid",
            OtaError::NoFingerprint { .. } => "ota_no_fingerprint",
            OtaError::PlainJsRefused { .. } => "plain_js_refused",
            OtaError::UnknownUpdate { .. } => "ota_unknown_update",
            OtaError::NoEarlierRelease { .. } => "no_earlier_release",
            OtaError::AmbiguousFingerprint { .. } => "ota_ambiguous_fingerprint",
            OtaError::Limit { .. } => "ota_limit",
            OtaError::StoreInvalid { .. } => "ota_store_invalid",
            OtaError::UnknownLine { .. } => "ota_unknown_line",
            OtaError::LineRetired { .. } => "line_retired",
            OtaError::IosRecordMissing { .. } => "ios_link_set_missing",
            OtaError::RecordConflict { .. } | OtaError::RollbackConflict { .. } => "ota_record_conflict",
            OtaError::LinkSet(error) => error.code(),
            OtaError::Io { .. } => "io_error",
        }
    }
}

/// A closure for `map_err` that makes an [`OtaError::Io`].
fn io(action: &'static str, path: &Path) -> impl FnOnce(std::io::Error) -> OtaError {
    let path = path.to_path_buf();
    move |source| OtaError::Io { action, path, source }
}

/// Whether `id` has the form of an update id: 32 lower-case hex characters. Only such a text is joined to a path.
fn is_update_id(id: &str) -> bool {
    is_lower_hex(id, 32)
}

/// Whether `fingerprint` has the form of a fingerprint: 20 lower-case hex characters.
fn is_fingerprint(fingerprint: &str) -> bool {
    is_lower_hex(fingerprint, 20)
}

fn is_lower_hex(text: &str, len: usize) -> bool {
    text.len() == len && text.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// 16 hex characters from the random keys of the standard hasher (seeded by the operating system for each process).
/// The text of `index.json`, read no further than [`MAX_INDEX_BYTES`] (review of Task 15, item 4): a larger file is
/// `InvalidData` (a damaged index), as a text that is not UTF-8 is.
fn read_index_text(path: &Path) -> std::io::Result<String> {
    use std::io::Read;
    let file = std::fs::File::open(path)?;
    let mut bytes = Vec::new();
    file.take(MAX_INDEX_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_INDEX_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("the file is larger than {} MiB, the most that a store reads", MAX_INDEX_BYTES / (1024 * 1024)),
        ));
    }
    String::from_utf8(bytes).map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))
}

fn random_hex() -> String {
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos()));
    format!("{:016x}", hasher.finish())
}

/// Deletes a directory of the store when a change stops before it is kept.
struct TmpDir(Option<PathBuf>);

impl TmpDir {
    fn keep(mut self) {
        self.0 = None;
    }
}

impl Drop for TmpDir {
    fn drop(&mut self) {
        if let Some(dir) = self.0.take() {
            // A directory that cannot be deleted stays; the next release sweeps it. A deletion is put on the disk, as
            // each other change of the store directory is.
            let synced = std::fs::remove_dir_all(&dir).map_err(io("delete", &dir)).and_then(|()| dir.parent().map_or(Ok(()), sync));
            if let Err(error) = synced {
                tracing::warn!(%error, "the copy of a failed import is not deleted; the next release sweeps it");
            }
        }
    }
}

/// The update store of a data directory.
#[derive(Debug, Clone)]
pub struct Store {
    root: PathBuf,
}

impl Store {
    /// The store of the data directory `data`: `<data>/ota`. No file is read or written.
    #[must_use]
    pub fn open(data: &Path) -> Store {
        Store { root: data.join("ota") }
    }

    /// The directory of the store, `<data>/ota`.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The directory of an update: `<root>/updates/<update id>`.
    #[must_use]
    pub fn update_dir(&self, update_id: &str) -> PathBuf {
        self.root.join("updates").join(update_id)
    }

    /// Takes the exclusive lock of the store; the drop of the guard unlocks it before the close (a child's copy of the
    /// descriptor cannot keep it).
    fn lock(&self) -> Result<ferrobase_log::spawn::FileLock, OtaError> {
        if std::fs::symlink_metadata(&self.root).is_err() {
            std::fs::create_dir_all(&self.root).map_err(io("create", &self.root))?;
            // The new entry of the data directory is on the disk before the store is used.
            if let Some(data) = self.root.parent() {
                sync(data)?;
            }
        }
        let path = self.root.join("lock");
        let file = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(&path).map_err(io("open", &path))?;
        match file.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => {
                lock_wait(&self.root);
                file.lock().map_err(io("lock", &path))?;
            }
            Err(std::fs::TryLockError::Error(error)) => return Err(io("lock", &path)(error)),
        }
        Ok(ferrobase_log::spawn::FileLock::held(file))
    }

    /// Copies the bundle in `bundle` into the store (section 8, "Import"). Takes the lock of the store.
    ///
    /// # Errors
    ///
    /// [`OtaError::BundleInvalid`] when the bundle does not verify against its `native.json` or a path breaks the
    /// grammar of the update id; [`OtaError::NoFingerprint`]; [`OtaError::PlainJsRefused`] for a plain JavaScript
    /// bundle with [`PlainJs::Refuse`]; [`OtaError::Limit`] for more than [`MAX_FILES`] files or a file larger than
    /// [`MAX_FILE_BYTES`]; [`OtaError::BundleInvalid`] also when the copy does not verify (the bundle changed while it
    /// was copied); [`OtaError::StoreInvalid`] when `updates/` is a symlink; [`OtaError::Io`]. An update of the same id
    /// that is in the store and does not verify is deleted and copied again. An iOS bundle needs the link-set record of
    /// its fingerprint ([`Store::register_ios_binary`]): [`OtaError::IosRecordMissing`] without one, and
    /// [`OtaError::LinkSet`] (`ios_group_not_linked`) when it uses a group or a framework that the record does not hold;
    /// [`OtaError::BundleInvalid`] for an iOS bundle with no `iosLinkSet`.
    ///
    /// An import and then a [`Store::release`] are two changes: a release of another process between them can sweep
    /// the update. [`Store::import_and_release`] holds the lock over both.
    pub fn import(&self, bundle: &Path, plain_js: PlainJs) -> Result<Imported, OtaError> {
        let prepared = prepare(bundle, plain_js)?;
        let _lock = self.lock()?;
        self.copy_locked(bundle, prepared)
    }

    /// [`Store::import`] and then [`Store::release`] of the update, with the lock held over both: no sweep of another
    /// process comes between.
    ///
    /// # Errors
    ///
    /// Those of [`Store::import`] and [`Store::release`]; a failed import releases nothing.
    pub fn import_and_release(
        &self,
        bundle: &Path,
        plain_js: PlainJs,
        channel: &Channel,
        source: Source,
        now: u64,
    ) -> Result<(Imported, Released), OtaError> {
        let prepared = prepare(bundle, plain_js)?;
        let _lock = self.lock()?;
        let imported = self.copy_locked(bundle, prepared)?;
        let released = self.release_locked(channel, &imported.update_id, source, now, &[])?;
        Ok((imported, released))
    }
}

/// A bundle that verifies against its `native.json`, before the lock.
struct Prepared {
    native: NativeManifest,
    fingerprint: String,
    platform: Platform,
    id: String,
    json: String,
}

/// The checks of an import that need no lock (see [`Store::import`]).
fn prepare(bundle: &Path, plain_js: PlainJs) -> Result<Prepared, OtaError> {
    let invalid = |reason: String| OtaError::BundleInvalid { dir: bundle.to_path_buf(), reason };
    let native = read_native_manifest(bundle).map_err(|error: ManifestError| invalid(error.to_string()))?;
    let Some(fingerprint) = native.fingerprint.clone() else { return Err(OtaError::NoFingerprint { dir: bundle.to_path_buf() }) };
    if native.launch == "bundle.js" && plain_js == PlainJs::Refuse {
        return Err(OtaError::PlainJsRefused { dir: bundle.to_path_buf() });
    }
    if native.files.len() > MAX_FILES {
        return Err(OtaError::Limit {
            what: format!("the bundle in {} has {} files; an update has at most {MAX_FILES}", bundle.display(), native.files.len()),
        });
    }
    if let Some((path, entry)) = native.files.iter().find(|(_, entry)| entry.bytes > MAX_FILE_BYTES) {
        return Err(OtaError::Limit {
            what: format!("{path} of the bundle in {} has {} bytes; a file has at most {MAX_FILE_BYTES}", bundle.display(), entry.bytes),
        });
    }
    let platform = native.platform.parse::<Platform>().map_err(invalid)?;
    let manifest = update_manifest(&native).map_err(|error| match error {
        UpdateError::NoFingerprint => OtaError::NoFingerprint { dir: bundle.to_path_buf() },
        other => invalid(other.to_string()),
    })?;
    if platform == Platform::Ios && native.ios_link_set.is_none() {
        return Err(invalid("its native.json has no iosLinkSet (an iOS build of ferrobase records it)".into()));
    }
    let json = update_manifest_json(&manifest);
    Ok(Prepared { id: manifest.id, json, native, fingerprint, platform })
}

impl Store {
    /// The part of an import under the lock: the link-set record, then the copy (see [`Store::import`]).
    fn copy_locked(&self, bundle: &Path, prepared: Prepared) -> Result<Imported, OtaError> {
        let Prepared { native, fingerprint, platform, id, json } = prepared;
        if let Some(used) = &native.ios_link_set {
            let record = self.ios_binary(&fingerprint)?.ok_or_else(|| OtaError::IosRecordMissing { fingerprint: fingerprint.clone() })?;
            ferrobase_build::check_linked(&record, used).map_err(OtaError::LinkSet)?;
        }
        let imported = |copied| Imported {
            update_id: id.clone(),
            bundle_id: native.bundle_id.clone(),
            platform,
            fingerprint: fingerprint.clone(),
            bytecode_version: native.bytecode_version,
            copied,
        };
        // Final review, S3: a store whose index was lost is not imported into (the release would sweep its updates),
        // and a new store has its index before its first update.
        self.ensure_index()?;
        let updates = self.updates_dir(true)?;
        let target = updates.join(&id);
        // A damaged copy of this id (a power loss, a hand edit): the bundle proves the content of the id, so the import
        // makes the copy again. A damaged directory is repaired in place after the new copy verifies, so that the
        // directory that the index names is never absent; a file or a link there is no update, and is deleted. A read
        // never repairs.
        let mut repair = false;
        match std::fs::symlink_metadata(&target) {
            Ok(meta) => match self.verify_update(&id) {
                Ok(_) => return Ok(imported(false)),
                Err(OtaError::StoreInvalid { .. }) if meta.is_dir() => repair = true,
                Err(OtaError::StoreInvalid { .. }) => remove_entry(&target)?,
                Err(other) => return Err(other),
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(io("read", &target)(error)),
        }
        let tmp_path = self.root.join(format!("tmp-{}", random_hex()));
        std::fs::create_dir(&tmp_path).map_err(io("create", &tmp_path))?;
        let tmp = TmpDir(Some(tmp_path.clone()));
        let mut dirs = std::collections::BTreeSet::from([tmp_path.clone()]);
        for path in native.files.keys().map(String::as_str).chain(["native.json"]) {
            let to = tmp_path.join(path);
            if let Some(parent) = to.parent() {
                std::fs::create_dir_all(parent).map_err(io("create", parent))?;
                dirs.extend(parent.ancestors().take_while(|dir| dir.starts_with(&tmp_path)).map(Path::to_path_buf));
            }
            std::fs::copy(bundle.join(path), &to).map_err(io("copy", &bundle.join(path)))?;
            sync(&to)?;
        }
        let manifest_path = tmp_path.join(MANIFEST);
        std::fs::write(&manifest_path, &json).map_err(io("write", &manifest_path))?;
        sync(&manifest_path)?;
        // The source can change during the copy: the copy must be the bundle that was read. A copy that does not
        // verify is the bundle's fault, not the store's.
        let copy_invalid =
            |reason: String| OtaError::BundleInvalid { dir: bundle.to_path_buf(), reason: format!("its copy does not verify: {reason}") };
        let (copied, copied_json) = verify_dir(&tmp_path, &id).map_err(|error| match error {
            OtaError::StoreInvalid { reason, .. } => copy_invalid(reason),
            other => other,
        })?;
        if copied != native || copied_json != json {
            return Err(copy_invalid("the bundle changed while it was copied".into()));
        }
        // Each file and directory is on the disk before the rename, and the rename is on the disk after it: a power
        // loss leaves the update complete or absent.
        for dir in dirs.iter().rev() {
            sync(dir)?;
        }
        if repair {
            let replaced = stop_after(Step::RepairCopied, &tmp_path).and_then(|()| replace_in_place(&tmp_path, &target));
            if let Err(error) = replaced {
                if matches!(error, OtaError::Io { action: "stop", .. }) {
                    tmp.keep();
                }
                return Err(error);
            }
            // The copy's files are in the update directory now; its empty directories go with `tmp`.
            drop(tmp);
            return Ok(imported(true));
        }
        if let Err(error) = stop_after(Step::Copied, &tmp_path) {
            if matches!(error, OtaError::Io { action: "stop", .. }) {
                tmp.keep();
            }
            return Err(error);
        }
        std::fs::rename(&tmp_path, &target).map_err(io("rename", &tmp_path))?;
        tmp.keep();
        sync(&updates)?;
        stop_after(Step::UpdateRenamed, &target)?;
        Ok(imported(true))
    }

    /// `<root>/updates`, which must be a directory of the store and not a symlink to another place. With `create`, an
    /// absent directory is made.
    fn updates_dir(&self, create: bool) -> Result<PathBuf, OtaError> {
        let updates = self.root.join("updates");
        match std::fs::symlink_metadata(&updates) {
            Ok(meta) if meta.file_type().is_symlink() => Err(OtaError::StoreInvalid {
                dir: updates,
                reason: "is a symlink; the store keeps its updates in a directory of its own".into(),
            }),
            Ok(meta) if !meta.is_dir() => Err(OtaError::StoreInvalid { dir: updates, reason: "is not a directory".into() }),
            Ok(_) => Ok(updates),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                if create {
                    std::fs::create_dir_all(&updates).map_err(io("create", &updates))?;
                    // The new entry is on the disk before an update is renamed into it.
                    sync(&self.root)?;
                }
                Ok(updates)
            }
            Err(error) => Err(io("read", &updates)(error)),
        }
    }

    /// Verifies an update of the store and gives its native manifest and the bytes of its `manifest.json`.
    ///
    /// # Errors
    ///
    /// [`OtaError::UnknownUpdate`] when `update_id` is no update id or the store has no such directory;
    /// [`OtaError::StoreInvalid`] when the directory does not verify or `updates/` is a symlink; [`OtaError::Io`] when
    /// the directory cannot be read. A read changes nothing: it never repairs.
    pub fn verify_update(&self, update_id: &str) -> Result<(NativeManifest, String), OtaError> {
        let unknown = || OtaError::UnknownUpdate { id: update_id.to_string() };
        if !is_update_id(update_id) {
            return Err(unknown());
        }
        let dir = self.updates_dir(false)?.join(update_id);
        match std::fs::symlink_metadata(&dir) {
            Ok(_) => verify_dir(&dir, update_id),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Err(unknown()),
            Err(error) => Err(io("read", &dir)(error)),
        }
    }

    /// The bytecode file of each update of the store for `platform`, by bundle id (for `NativeOptions::known_bytecode`
    /// of the build of `serve`: a start with no change runs no Hermes step, spec section 9 step 3). It reads only the
    /// `native.json` of each update, under the shared lock. An update whose `native.json` does not read, or that is plain
    /// JavaScript, is not listed: the build checks each file that it takes (size, SHA-256, bytecode version and source
    /// hash), and compiles when none fits. A file that a later change sweeps is not usable either, with the same result.
    ///
    /// # Errors
    ///
    /// [`OtaError::StoreInvalid`] when `updates/` is a symlink or no directory; [`OtaError::Io`] when it cannot be read.
    pub fn known_bytecode(&self, platform: Platform) -> Result<Vec<KnownBytecode>, OtaError> {
        let _shared = self.lock_shared()?;
        let updates = self.updates_dir(false)?;
        let entries = match std::fs::read_dir(&updates) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(io("read", &updates)(error)),
        };
        let mut known = Vec::new();
        for entry in entries {
            let entry = entry.map_err(io("read", &updates))?;
            let name = entry.file_name();
            let Some(id) = name.to_str().filter(|name| is_update_id(name)) else { continue };
            let dir = self.update_dir(id);
            let Ok(text) = std::fs::read_to_string(dir.join("native.json")) else { continue };
            let Ok(native) = serde_json::from_str::<NativeManifest>(&text) else { continue };
            if native.platform != platform.as_str() || native.bytecode_version.is_none() || native.launch != HBC_LAUNCH {
                continue;
            }
            let Some(file) = native.files.get(HBC_LAUNCH) else { continue };
            known.push(KnownBytecode { bundle_id: native.bundle_id, file: dir.join(HBC_LAUNCH), entry: file.clone() });
        }
        known.sort_by(|a, b| (&a.bundle_id, &a.file).cmp(&(&b.bundle_id, &b.file)));
        Ok(known)
    }

    /// The index; an absent file is the empty index. It holds the shared lock of the store over the read and its checks,
    /// so no change can sweep an update that it names in between (review of Task 13).
    ///
    /// # Errors
    ///
    /// [`OtaError::StoreInvalid`] when the file does not parse, has a key twice, has another `formatVersion`, or
    /// breaks a rule of the index (a channel name, a platform, a fingerprint, an update id, a limit, `current` that is
    /// not in its list), or a release names an update that is not in the store under its own platform and fingerprint
    /// ([`Damage`]); [`OtaError::Io`] when it cannot be read.
    pub fn read_index(&self) -> Result<Index, OtaError> {
        self.read_index_with(Ok)
    }

    /// [`Store::read_index`], and then `then` on the index, under the same shared lock: no change comes between (the
    /// load of a server reads the index and verifies its updates in one hold).
    ///
    /// # Errors
    ///
    /// Those of [`Store::read_index`], and of `then`.
    pub fn read_index_with<R>(&self, then: impl FnOnce(Index) -> Result<R, OtaError>) -> Result<R, OtaError> {
        let _shared = self.lock_shared()?;
        then(self.read_index_unlocked(Strict::Yes)?.0)
    }

    /// The index and its damaged releases, and then `then` on them, under one shared lock: the load of a server (review
    /// of Task 14, item 2: a damaged release closes only its own line).
    ///
    /// # Errors
    ///
    /// Those of [`Store::read_index`] but the damaged updates, and of `then`.
    pub fn read_index_lenient_with<R>(&self, then: impl FnOnce(Index, Vec<Damage>) -> Result<R, OtaError>) -> Result<R, OtaError> {
        let _shared = self.lock_shared()?;
        let (index, damaged) = self.read_index_unlocked(Strict::No)?;
        then(index, damaged)
    }

    /// The index for `ota status` (shared lock): a release that names a damaged update does not stop the read; each
    /// one is a [`Damage`].
    ///
    /// # Errors
    ///
    /// Those of [`Store::read_index`] but the damaged updates.
    pub fn status(&self) -> Result<(Index, Vec<Damage>), OtaError> {
        let _shared = self.lock_shared()?;
        self.read_index_unlocked(Strict::No)
    }

    /// Takes the shared lock of the store, the lock of the readers; none when the store or its lock file does not exist
    /// (a reader makes no file: final review, S3). Each change makes the lock file before its first write, so a store
    /// with no lock file holds nothing that a change can sweep.
    fn lock_shared(&self) -> Result<Option<ferrobase_log::spawn::FileLock>, OtaError> {
        let path = self.root.join("lock");
        let file = match std::fs::File::open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(io("open", &path)(error)),
        };
        file.lock_shared().map_err(io("lock", &path))?;
        Ok(Some(ferrobase_log::spawn::FileLock::held(file)))
    }

    /// The index with its checks, for a caller that holds a lock. With [`Strict::Yes`] a damaged update is
    /// [`OtaError::StoreInvalid`]; with [`Strict::No`] it is a [`Damage`] of the result.
    fn read_index_unlocked(&self, strict: Strict) -> Result<(Index, Vec<Damage>), OtaError> {
        let path = self.root.join(INDEX);
        let invalid = |reason: String| OtaError::StoreInvalid { dir: path.clone(), reason };
        let text = match read_index_text(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                self.check_missing_index(&path)?;
                return Ok((Index::empty(), Vec::new()));
            }
            Err(error) if error.kind() == std::io::ErrorKind::InvalidData => return Err(invalid(error.to_string())),
            Err(error) => return Err(io("read", &path)(error)),
        };
        read_hold(&self.root);
        no_duplicate_keys(&text).map_err(|error| invalid(error.to_string()))?;
        let index: Index = serde_json::from_str(&text).map_err(|error| invalid(error.to_string()))?;
        index.check().map_err(&invalid)?;
        let damaged = self.damaged(&index);
        if strict == Strict::Yes
            && let Some(first) = damaged.first()
        {
            return Err(invalid(first.reason.clone()));
        }
        Ok((index, damaged))
    }

    /// Final review, S3: an absent `index.json` is the empty index only in a store that never had a change and holds no
    /// update. When the file `generation` is above 0 (or does not read), or `updates/` has an entry, the index was lost
    /// (a deleted file, a backup of part of the store): the store is damaged, so that no change sweeps its updates and
    /// no read reports it as empty. Each change writes the index before the first update enters `updates/`
    /// ([`Store::ensure_index`]).
    fn check_missing_index(&self, path: &Path) -> Result<(), OtaError> {
        let invalid = |reason: String| OtaError::StoreInvalid { dir: path.to_path_buf(), reason };
        match self.generation() {
            Ok(generation) if generation.number > 0 => {
                return Err(invalid(format!(
                    "is missing, but the file generation says that the store had {} changes: put index.json back from a backup",
                    generation.number
                )));
            }
            Ok(_) => {}
            Err(OtaError::StoreInvalid { reason, .. }) => {
                return Err(invalid(format!("is missing, and the file generation does not read: it {reason}")));
            }
            Err(other) => return Err(other),
        }
        let updates = self.root.join("updates");
        match std::fs::read_dir(&updates) {
            Ok(mut entries) => match entries.next() {
                Some(_) => Err(invalid("is missing, but updates/ holds updates: put index.json back from a backup".into())),
                None => Ok(()),
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(io("read", &updates)(error)),
        }
    }

    /// Writes the empty index when `index.json` is absent (a store with no change and no update), for a caller that
    /// holds the lock and puts the first update into `updates/` next (final review, S3).
    fn ensure_index(&self) -> Result<(), OtaError> {
        let path = self.root.join(INDEX);
        match std::fs::symlink_metadata(&path) {
            Ok(_) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let (index, _) = self.read_index_unlocked(Strict::No)?;
                self.write_index(&index)
            }
            Err(error) => Err(io("read", &path)(error)),
        }
    }

    /// Each release of the index that does not name an update of the store whose `native.json` has the platform and
    /// the fingerprint of its line and the bundle id of the release. Reads each `native.json`, and no other file: the
    /// files of an update are verified where they are served ([`Store::verify_update`]).
    fn damaged(&self, index: &Index) -> Vec<Damage> {
        let mut damaged = Vec::new();
        for (channel, platforms) in &index.channels {
            for (platform, lines) in platforms {
                // `Index::check` checked the key.
                let Ok(platform_kind) = platform.parse::<Platform>() else { continue };
                for (fingerprint, line) in lines {
                    for release in &line.releases {
                        if let Err(reason) = self.filed(platform, fingerprint, release) {
                            let missing = std::fs::symlink_metadata(self.update_dir(&release.update_id))
                                .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound);
                            damaged.push(Damage {
                                channel: channel.clone(),
                                platform: platform_kind,
                                fingerprint: fingerprint.clone(),
                                update_id: release.update_id.clone(),
                                reason,
                                missing,
                            });
                        }
                    }
                }
            }
        }
        damaged
    }

    /// Whether the update of `release` is in the store under `platform` and `fingerprint`, with its bundle id.
    fn filed(&self, platform: &str, fingerprint: &str, release: &Release) -> Result<(), String> {
        let id = &release.update_id;
        let path = self.update_dir(id).join("native.json");
        let text = std::fs::read_to_string(&path)
            .map_err(|error| format!("{platform} {fingerprint} names the update {id}, which the store does not hold ({error})"))?;
        let native: NativeManifest =
            serde_json::from_str(&text).map_err(|error| format!("the native.json of the update {id} does not read: {error}"))?;
        if native.platform != platform || native.fingerprint.as_deref() != Some(fingerprint) {
            return Err(format!(
                "the update {id} is filed under {platform} {fingerprint}, but it is a bundle of {} {}",
                native.platform,
                native.fingerprint.as_deref().unwrap_or("no fingerprint")
            ));
        }
        if native.bundle_id != release.bundle_id {
            return Err(format!("the release of {id} has the bundle id {}, its native.json {}", release.bundle_id, native.bundle_id));
        }
        Ok(())
    }

    /// Releases an update of the store to `channel` (section 8, "Release"). `now` is the release time in seconds since
    /// 1970 (the caller reads the clock). The platform and the fingerprint come from the update's `native.json`.
    ///
    /// An update that is not in the list of its line is added at its end and becomes `current`; a list beyond
    /// [`MAX_RELEASES`] then loses its oldest release that is not `current`. A [`Source::Publish`] release that makes a
    /// new line sets `active: false` on each other line of the channel and platform, with one warning that names each
    /// such line; a [`Source::Serve`] release never sets another line inactive (review of Task 15, item 2). A release of either source sets
    /// `active: true` on its own line (`serve` owns the lines that it builds: ruling of 2026-12-10), also when the update
    /// is in the list; a serve release that sets an inactive line active logs one warning, because it can undo
    /// `ota retire`. An update that is in the list: [`Source::Publish`] makes it `current`; [`Source::Serve`] does not
    /// move `current`, so a restart of the server never undoes a release rollback. A change writes the index and then
    /// deletes each update that no list names, under the lock.
    ///
    /// An import and then a release are two changes: another process's release between them can sweep the update
    /// (then this call is [`OtaError::UnknownUpdate`]).
    ///
    /// # Errors
    ///
    /// [`OtaError::UnknownUpdate`] for an id that the store does not hold; [`OtaError::Limit`] for a channel beyond
    /// [`MAX_CHANNELS`]; [`OtaError::StoreInvalid`] when the index or the update does not verify; [`OtaError::Io`].
    pub fn release(&self, channel: &Channel, update_id: &str, source: Source, now: u64) -> Result<Released, OtaError> {
        let _lock = self.lock()?;
        self.release_locked(channel, update_id, source, now, &[])
    }

    /// [`Store::release`] of each update of `update_ids`, in order, under one hold of the lock. The sweep of a release
    /// keeps each update of the list that is still to be released (a release sweeps each update that no list names, so
    /// two imported updates released one at a time would lose the second). Gives the result of each release.
    ///
    /// # Errors
    ///
    /// The lock cannot be taken; the error of each release is in its own result.
    pub fn release_each(
        &self,
        channel: &Channel,
        update_ids: &[String],
        source: Source,
        now: u64,
    ) -> Result<Vec<Result<Released, OtaError>>, OtaError> {
        let _lock = self.lock()?;
        Ok(update_ids
            .iter()
            .enumerate()
            .map(|(at, update_id)| self.release_locked(channel, update_id, source, now, &update_ids[at + 1..]))
            .collect())
    }

    /// [`Store::release`] for a caller that holds the lock; the sweep keeps the updates of `keep`.
    fn release_locked(&self, channel: &Channel, update_id: &str, source: Source, now: u64, keep: &[String]) -> Result<Released, OtaError> {
        let (mut index, damaged) = self.read_index_unlocked(Strict::No)?;
        let (native, _) = self.verify_update(update_id)?;
        let dir = self.update_dir(update_id);
        let platform = native.platform.parse::<Platform>().map_err(|reason| OtaError::StoreInvalid { dir: dir.clone(), reason })?;
        let Some(fingerprint) = native.fingerprint else {
            return Err(OtaError::StoreInvalid { dir, reason: "its native.json has no fingerprint".into() });
        };
        // A release stays strict: it does not add to a store that names a damaged update. Final review, S4: a release
        // whose update directory is missing (an index put back from a backup names an update that a sweep deleted) does
        // not stop it. Such a release of this line is replaced (taken out of the list); one of another line stays as it
        // is, and that line stays closed at the server.
        let mut replaced = std::collections::BTreeSet::new();
        for damage in &damaged {
            if !damage.missing {
                return Err(OtaError::StoreInvalid { dir: self.root.join(INDEX), reason: damage.reason.clone() });
            }
            if damage.channel == channel.as_str() && damage.platform == platform && damage.fingerprint == fingerprint {
                replaced.insert(damage.update_id.clone());
            }
        }
        if !index.channels.contains_key(channel.as_str()) && index.channels.len() >= MAX_CHANNELS {
            return Err(OtaError::Limit {
                what: format!("a store has at most {MAX_CHANNELS} channels; a release to {} would make one more", channel.as_str()),
            });
        }
        let lines = index.channels.entry(channel.as_str().to_string()).or_default().entry(platform.as_str().to_string()).or_default();
        let release = Release { update_id: update_id.to_string(), bundle_id: native.bundle_id, released_at: rfc3339(now), source };
        // `serve` owns the lines that it builds (ruling of 2026-12-10): a release of either source sets its own line
        // active. This can undo an operator's `ota retire`, so a serve release that does it says so (after the commit).
        let mut served_again = false;
        let mut activate = |line: &mut Line| {
            served_again = !line.active && source == Source::Serve;
            let was = line.active;
            line.active = true;
            !was
        };
        let mut retired = Vec::new();
        // The missing releases of this line go; when `current` was one of them, this release becomes `current`.
        let mut dropped = false;
        if let Some(line) = lines.get_mut(&fingerprint) {
            let before = line.releases.len();
            line.releases.retain(|listed| !replaced.contains(&listed.update_id));
            dropped = line.releases.len() != before;
        }
        let changed = dropped
            | match lines.get_mut(&fingerprint) {
                Some(line) if line.releases.iter().any(|listed| listed.update_id == update_id) => {
                    // Only a publish moves `current`, or a release that replaces a missing `current`: a restart of the server
                    // never undoes a release rollback.
                    let moves = (source == Source::Publish || replaced.contains(&line.current)) && line.current != update_id;
                    if moves {
                        line.current = update_id.to_string();
                    }
                    activate(line) || moves
                }
                Some(line) => {
                    line.releases.push(release);
                    line.current = update_id.to_string();
                    activate(line);
                    while line.releases.len() > MAX_RELEASES {
                        let Some(oldest) = line.releases.iter().position(|listed| listed.update_id != line.current) else { break };
                        line.releases.remove(oldest);
                    }
                    true
                }
                None => {
                    // A new line of `publish` retires the other lines of its channel and platform (review of Task 15, item
                    // 2); a `serve` release never sets another line inactive.
                    if source == Source::Publish {
                        retired = lines
                            .iter_mut()
                            .filter(|(_, other)| other.active)
                            .map(|(other, line)| {
                                line.active = false;
                                other.clone()
                            })
                            .collect();
                    }
                    lines.insert(fingerprint.clone(), Line { active: true, current: update_id.to_string(), releases: vec![release] });
                    true
                }
            };
        let current = lines.get(&fingerprint).map_or_else(String::new, |line| line.current.clone());
        if changed {
            self.commit(&mut index)?;
            // The warnings say what the store holds now: they come after the commit.
            if served_again {
                tracing::warn!("ota: serve set the line {} {platform} {fingerprint} active again", channel.as_str());
            }
            if !retired.is_empty() {
                // Info, not a warning: `ota publish` says it on stderr (and in `retired` of `--json`), so at the
                // default level of the command the line is written once (review 17, item 8).
                tracing::info!("{}", retired_text(channel.as_str(), platform, &fingerprint, &retired));
            }
            self.sweep_keeping(&index, keep);
        } else {
            self.repair_generation(&index)?;
        }
        Ok(Released { channel: channel.as_str().to_string(), platform, fingerprint, current, changed, retired })
    }

    /// Section 8, "Release rollback": the release before `current` in the list becomes `current`, or the release `to`.
    /// `fingerprint`: None takes the one active line of the platform. Only `current` moves.
    ///
    /// # Errors
    ///
    /// [`OtaError::NoEarlierRelease`] when the channel and platform have no such line, or `current` is the first
    /// release; [`OtaError::AmbiguousFingerprint`] when `fingerprint` is None and two or more lines are active (the
    /// message lists them); [`OtaError::UnknownUpdate`] when `to` is not in the list; [`OtaError::StoreInvalid`];
    /// [`OtaError::Io`].
    pub fn rollback(
        &self,
        channel: &Channel,
        platform: Platform,
        fingerprint: Option<&str>,
        to: Option<&str>,
    ) -> Result<Released, OtaError> {
        let _lock = self.lock()?;
        // A damaged update of another release does not block a rollback; the target must be in the store (below).
        let (mut index, damaged) = self.read_index_unlocked(Strict::No)?;
        let where_ = format!("{} {platform}", channel.as_str());
        let no_line = || match fingerprint {
            Some(fingerprint) => {
                OtaError::UnknownLine { channel: channel.as_str().to_string(), platform, fingerprint: fingerprint.to_string() }
            }
            None => OtaError::NoEarlierRelease { what: format!("the channel {} has no release for {platform}", channel.as_str()) },
        };
        let lines =
            index.channels.get_mut(channel.as_str()).and_then(|platforms| platforms.get_mut(platform.as_str())).ok_or_else(no_line)?;
        let fingerprint = match fingerprint {
            Some(fingerprint) => fingerprint.to_string(),
            None => {
                let active: Vec<&String> = lines.iter().filter(|(_, line)| line.active).map(|(fingerprint, _)| fingerprint).collect();
                match active.as_slice() {
                    [] => {
                        let retired = lines.keys().map(String::as_str).collect::<Vec<_>>().join(", ");
                        return Err(OtaError::LineRetired { what: format!("each line of {where_} is retired ({retired})") });
                    }
                    [one] => (*one).clone(),
                    many => {
                        let list = many.iter().map(|f| f.as_str()).collect::<Vec<_>>().join(", ");
                        return Err(OtaError::AmbiguousFingerprint {
                            what: format!("{where_} has more than one active fingerprint ({list}): give --fingerprint"),
                        });
                    }
                }
            }
        };
        let line = lines.get_mut(&fingerprint).ok_or_else(|| OtaError::UnknownLine {
            channel: channel.as_str().to_string(),
            platform,
            fingerprint: fingerprint.clone(),
        })?;
        if !line.active {
            return Err(OtaError::LineRetired { what: format!("the line {where_} {fingerprint} is retired") });
        }
        let position = line.releases.iter().position(|release| release.update_id == line.current);
        let target = match to {
            Some(to) => {
                line.releases
                    .iter()
                    .find(|release| release.update_id == to)
                    .ok_or_else(|| OtaError::UnknownUpdate { id: to.to_string() })?;
                to.to_string()
            }
            None => match position {
                Some(position) if position > 0 => line.releases[position - 1].update_id.clone(),
                _ => {
                    return Err(OtaError::NoEarlierRelease {
                        what: format!("{where_} {fingerprint}: the current release {} is the first of the list", line.current),
                    });
                }
            },
        };
        if let Some(damage) = damaged.iter().find(|damage| damage.update_id == target) {
            return Err(OtaError::StoreInvalid { dir: self.update_dir(&target), reason: damage.reason.clone() });
        }
        if platform == Platform::Ios && line.current != target {
            self.check_restored_release(channel, &fingerprint, &target)?;
        }
        let changed = line.current != target;
        line.current.clone_from(&target);
        let released =
            Released { channel: channel.as_str().to_string(), platform, fingerprint, current: target, changed, retired: Vec::new() };
        if changed {
            self.commit(&mut index)?;
            self.sweep(&index);
        } else {
            self.repair_generation(&index)?;
        }
        Ok(released)
    }

    /// Sets `active: false` on a line: a binary of that fingerprint gets no update (426). The releases stay.
    ///
    /// # Errors
    ///
    /// [`OtaError::UnknownLine`] when the index has no such line; [`OtaError::StoreInvalid`]; [`OtaError::Io`].
    pub fn retire(&self, channel: &Channel, platform: Platform, fingerprint: &str) -> Result<(), OtaError> {
        let _lock = self.lock()?;
        // A damaged update does not block a retire (review of Task 13).
        let (mut index, _) = self.read_index_unlocked(Strict::No)?;
        let line = index
            .channels
            .get_mut(channel.as_str())
            .and_then(|platforms| platforms.get_mut(platform.as_str()))
            .and_then(|lines| lines.get_mut(fingerprint))
            .ok_or_else(|| OtaError::UnknownLine {
                channel: channel.as_str().to_string(),
                platform,
                fingerprint: fingerprint.to_string(),
            })?;
        if line.active {
            line.active = false;
            self.commit(&mut index)
        } else {
            self.repair_generation(&index)
        }
    }

    /// The path of the link-set record of an iOS fingerprint; only a fingerprint of the right form is joined.
    fn record_path(&self, fingerprint: &str) -> Result<PathBuf, OtaError> {
        if !is_fingerprint(fingerprint) {
            return Err(OtaError::BundleInvalid {
                dir: self.root.join(RECORDS),
                reason: format!("{fingerprint:?} is no fingerprint: a fingerprint has the form [0-9a-f]{{20}}"),
            });
        }
        Ok(self.root.join(RECORDS).join(format!("{fingerprint}.json")))
    }

    /// Keeps the link-set record of an iOS binary of `fingerprint` (spec section 6): the JSON of
    /// [`ferrobase_build::LinkedSet`] in `<root>/binaries/ios/<fingerprint>.json`, written under the lock by a file
    /// beside it and a rename. The same record again writes no record, and commits the index with the next generation
    /// (final review, S7). The record `"all"` is one `warn` line (S8).
    ///
    /// # Errors
    ///
    /// [`OtaError::BundleInvalid`] for a fingerprint that is not `[0-9a-f]{20}`; [`OtaError::LinkSet`]
    /// (`ios_link_set_invalid`) when the fingerprint has another record, or its record cannot be read; [`OtaError::Io`].
    pub fn register_ios_binary(&self, fingerprint: &str, record: &LinkedSet) -> Result<(), OtaError> {
        let path = self.record_path(fingerprint)?;
        // The form that a read gives (each list sorted, each item once), so that the same record compares equal.
        let record = LinkedSet::from_json(&record.to_json()).map_err(OtaError::LinkSet)?;
        let _lock = self.lock()?;
        // A record changes what a server may serve: the change bumps the generation of the index.
        let (mut index, _) = self.read_index_unlocked(Strict::No)?;
        match self.ios_binary(fingerprint)? {
            // Final review, S7: the same record again is committed again (a new generation, no write of the record). A
            // register that stopped after the rename of its record and before its commit left the record with no new
            // generation; this commit makes a running server load it.
            Some(held) if held == record => {}
            Some(held) => {
                return Err(OtaError::LinkSet(ferrobase_build::BuildError::IosLinkSetInvalid {
                    file: format!("the link-set record of {fingerprint}"),
                    reason: format!(
                        "the store has the record {} for this fingerprint, not {}: one binary has one record",
                        held.to_json(),
                        record.to_json()
                    ),
                }));
            }
            None => {
                self.check_live_releases(&index, fingerprint, &record)?;
                self.write_record(&path, &record)?;
            }
        }
        warn_of_all(fingerprint, &record);
        self.commit(&mut index)
    }

    /// Refuses a new record of `fingerprint` that a live release does not fit (review of Task 14, item 3): the current
    /// release of each active iOS line of the fingerprint, in each channel, must use only what `record` holds. A
    /// release whose `native.json` does not read, or has no `iosLinkSet`, is not known to fit: the record is refused
    /// too (review of Task 15, item 3).
    fn check_live_releases(&self, index: &Index, fingerprint: &str, record: &LinkedSet) -> Result<(), OtaError> {
        let mut conflicts = Vec::new();
        for (channel, platforms) in &index.channels {
            let Some(line) = platforms.get(Platform::Ios.as_str()).and_then(|lines| lines.get(fingerprint)) else { continue };
            if !line.active {
                continue;
            }
            if let Err(reason) = self.release_fits(&line.current, record) {
                conflicts.push(format!("the live release {} of the line {channel} ios {fingerprint}: {reason}", line.current));
            }
        }
        if conflicts.is_empty() {
            return Ok(());
        }
        Err(OtaError::RecordConflict { fingerprint: fingerprint.to_string(), what: conflicts.join("; ") })
    }

    /// Whether the iOS update `update_id` uses only what `record` holds; the reason when it does not, or when its
    /// `native.json` does not read or has no `iosLinkSet`.
    fn release_fits(&self, update_id: &str, record: &LinkedSet) -> Result<(), String> {
        let path = self.update_dir(update_id).join("native.json");
        let text = std::fs::read_to_string(&path).map_err(|error| format!("its native.json cannot be read ({error})"))?;
        let native = serde_json::from_str::<NativeManifest>(&text).map_err(|error| format!("its native.json does not read ({error})"))?;
        let used = native.ios_link_set.ok_or("its native.json has no iosLinkSet")?;
        ferrobase_build::check_linked(record, &used).map_err(|error| error.to_string())
    }

    /// A release rollback of an iOS line to `target` (review of Task 15, item 3): the restored release must fit the
    /// link-set record that the fingerprint has now (a narrower record can have replaced the one of its import).
    fn check_restored_release(&self, channel: &Channel, fingerprint: &str, target: &str) -> Result<(), OtaError> {
        let record = self.ios_binary(fingerprint)?.ok_or_else(|| OtaError::IosRecordMissing { fingerprint: fingerprint.to_string() })?;
        self.release_fits(target, &record).map_err(|reason| OtaError::RollbackConflict {
            what: format!("the line {} ios {fingerprint} is not rolled back to the release {target}: {reason}", channel.as_str()),
        })
    }

    /// `ota register --replace` (review of Task 13): keeps `record` for `fingerprint` also when the store has another
    /// record or one that does not read (a damaged disk, a hand edit). Under the lock; a line in `<root>/audit.log`
    /// says what was replaced. Gives the text of the replaced record, or none when there was none (then it is a
    /// register).
    ///
    /// # Errors
    ///
    /// [`OtaError::BundleInvalid`] for a fingerprint that is not `[0-9a-f]{20}`; [`OtaError::RecordConflict`] when the
    /// current release of an active line of the fingerprint uses more than `record` holds; [`OtaError::StoreInvalid`];
    /// [`OtaError::Io`].
    pub fn replace_ios_binary(&self, fingerprint: &str, record: &LinkedSet) -> Result<Option<String>, OtaError> {
        let path = self.record_path(fingerprint)?;
        let record = LinkedSet::from_json(&record.to_json()).map_err(OtaError::LinkSet)?;
        let _lock = self.lock()?;
        let (mut index, _) = self.read_index_unlocked(Strict::No)?;
        let old = match std::fs::read(&path) {
            Ok(bytes) => Some(String::from_utf8_lossy(&bytes).trim_end().to_string()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(io("read", &path)(error)),
        };
        self.check_live_releases(&index, fingerprint, &record)?;
        self.write_record(&path, &record)?;
        warn_of_all(fingerprint, &record);
        if let Some(old) = &old {
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |since| since.as_secs());
            let line = format!(
                "{} replace ios record {fingerprint}: {} -> {}\n",
                rfc3339(now),
                serde_json::Value::from(old.as_str()),
                record.to_json()
            );
            let audit = self.root.join(AUDIT);
            let new_file = std::fs::symlink_metadata(&audit).is_err();
            let mut file = std::fs::OpenOptions::new().create(true).append(true).open(&audit).map_err(io("open", &audit))?;
            std::io::Write::write_all(&mut file, line.as_bytes()).map_err(io("write", &audit))?;
            file.sync_all().map_err(io("sync", &audit))?;
            if new_file {
                sync(&self.root)?;
            }
            tracing::warn!(
                fingerprint,
                old = %crate::build_command::printable(old),
                new = %record.to_json(),
                "the link-set record of an iOS binary is replaced"
            );
        }
        self.commit(&mut index)?;
        Ok(old)
    }

    /// Writes a link-set record by a `tmp-` file of the store (a stopped write is swept by the next release) and a
    /// rename, and syncs both directories.
    fn write_record(&self, path: &Path, record: &LinkedSet) -> Result<(), OtaError> {
        let dir = self.root.join(RECORDS);
        if std::fs::symlink_metadata(&dir).is_err() {
            std::fs::create_dir_all(&dir).map_err(io("create", &dir))?;
            sync(&self.root.join("binaries"))?;
            sync(&self.root)?;
        }
        let tmp = self.root.join(format!("tmp-{}", random_hex()));
        std::fs::write(&tmp, format!("{}\n", record.to_json())).map_err(io("write", &tmp))?;
        sync(&tmp)?;
        std::fs::rename(&tmp, path).map_err(io("rename", &tmp))?;
        sync(&dir)?;
        sync(&self.root)
    }

    /// The link-set record of an iOS binary of `fingerprint`, or none. Takes no lock: a record is written by a rename.
    ///
    /// # Errors
    ///
    /// [`OtaError::BundleInvalid`] for a fingerprint that is not `[0-9a-f]{20}`; [`OtaError::LinkSet`]
    /// (`ios_link_set_invalid`) for a file that does not read with [`LinkedSet::from_json`]; [`OtaError::Io`].
    pub fn ios_binary(&self, fingerprint: &str) -> Result<Option<LinkedSet>, OtaError> {
        let path = self.record_path(fingerprint)?;
        let invalid = |reason: String| {
            OtaError::LinkSet(ferrobase_build::BuildError::IosLinkSetInvalid {
                file: format!("the link-set record of {fingerprint}"),
                reason,
            })
        };
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) if error.kind() == std::io::ErrorKind::InvalidData => return Err(invalid(error.to_string())),
            Err(error) => return Err(io("read", &path)(error)),
        };
        no_duplicate_keys(&text).map_err(|error| invalid(error.to_string()))?;
        let value: serde_json::Value = serde_json::from_str(&text).map_err(|error| invalid(error.to_string()))?;
        LinkedSet::from_json(&value).map(Some).map_err(OtaError::LinkSet)
    }

    /// The generation of the store: the pair `<number> <nonce>` in the file `generation`, which each change writes
    /// after it renames the index (review of Task 15, item 1: the nonce of the change, also in the index); 0 and no
    /// nonce when the file is absent. Takes no lock and reads only this small file, so a server can call it for each
    /// request. A change that stopped between the two renames leaves an older pair; the next call under the lock
    /// writes the file again.
    ///
    /// # Errors
    ///
    /// [`OtaError::StoreInvalid`] for a file that is not a number, one space, 16 hex characters and a line end;
    /// [`OtaError::Io`].
    pub fn generation(&self) -> Result<Generation, OtaError> {
        let path = self.root.join(GENERATION);
        let text = match std::fs::read(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Generation::default()),
            Err(error) => return Err(io("read", &path)(error)),
        };
        let pair = std::str::from_utf8(&text).ok().and_then(|text| text.strip_suffix('\n')).and_then(|line| line.split_once(' '));
        pair.filter(|(digits, nonce)| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) && is_lower_hex(nonce, NONCE_LEN))
            .and_then(|(digits, nonce)| Some(Generation { number: digits.parse().ok()?, nonce: nonce.to_string() }))
            .ok_or_else(|| OtaError::StoreInvalid {
                dir: path.clone(),
                reason: format!("is not a number, a space, {NONCE_LEN} hex characters and a line end"),
            })
    }

    /// Reconciles the file `generation` with the index, under the lock (each `ota` command and each server start): when
    /// the file is not the index's own pair (older: a change that stopped between its two renames; newer: only
    /// `index.json` was put back from a backup) or does not read, the file is written again. A store that does not exist is not made. An index that does not read
    /// is not reconciled: the command or the server start that comes next reads it and reports it.
    ///
    /// # Errors
    ///
    /// [`OtaError::Io`] of the lock or of the write.
    pub fn reconcile_generation(&self) -> Result<(), OtaError> {
        if std::fs::symlink_metadata(&self.root).is_err() {
            return Ok(());
        }
        let _lock = self.lock()?;
        match self.read_index_unlocked(Strict::No) {
            Ok((index, _)) => self.repair_generation(&index),
            Err(OtaError::StoreInvalid { .. }) => Ok(()),
            Err(other) => Err(other),
        }
    }

    /// A change: the index with the next generation and a new nonce, then the file `generation` with the same pair.
    fn commit(&self, index: &mut Index) -> Result<(), OtaError> {
        index.generation += 1;
        index.nonce = random_hex();
        self.write_index(index)?;
        self.write_generation(&index.generation_pair())
    }

    /// For a call under the lock that changes nothing: writes the file `generation` again when it is not the pair of
    /// the index, in either direction (review of Task 16, item 3): a change that stopped between its two renames leaves
    /// an older number, a file of the same number and another nonce is not the index's either, and an `index.json`
    /// put back from a backup leaves a newer number. The index is what the store holds, so a server must load it.
    fn repair_generation(&self, index: &Index) -> Result<(), OtaError> {
        let own = index.generation_pair();
        match self.generation() {
            Ok(file) if file == own => Ok(()),
            // A store with no change has no pair to write: its file goes (an absent file is the pair of no change).
            Ok(_) | Err(OtaError::StoreInvalid { .. }) if own.nonce.is_empty() => {
                let path = self.root.join(GENERATION);
                std::fs::remove_file(&path).map_err(io("delete", &path))
            }
            // A file that does not read is written again too: the index holds the pair.
            Ok(_) | Err(OtaError::StoreInvalid { .. }) => self.write_generation(&own),
            Err(other) => Err(other),
        }
    }

    /// Replaces the file `generation` by a `tmp-` file and a rename. After the rename the pair is live: a failed sync
    /// of the rename is a warning, as for the index.
    fn write_generation(&self, generation: &Generation) -> Result<(), OtaError> {
        let path = self.root.join(GENERATION);
        let tmp = self.root.join(format!("tmp-{}", random_hex()));
        std::fs::write(&tmp, format!("{} {}\n", generation.number, generation.nonce)).map_err(io("write", &tmp))?;
        sync(&tmp)?;
        std::fs::rename(&tmp, &path).map_err(io("rename", &tmp))?;
        if let Err(error) = sync(&self.root) {
            tracing::warn!(file = %path.display(), %error, "the new generation is live, but its rename may not be on the disk yet");
        }
        Ok(())
    }

    fn write_index(&self, index: &Index) -> Result<(), OtaError> {
        let path = self.root.join(INDEX);
        let tmp = self.root.join(format!("{INDEX}.tmp-{}", random_hex()));
        let text = index.to_json().map_err(|error| io("write", &tmp)(error.into()))?;
        std::fs::write(&tmp, text).map_err(io("write", &tmp))?;
        sync(&tmp)?;
        stop_after(Step::IndexTempWritten, &tmp)?;
        std::fs::rename(&tmp, &path).map_err(io("rename", &tmp))?;
        // After the rename the new index is live: a reader sees it. A failed sync of the rename does not undo that, so
        // the change is reported as done (with a warning), and the caller sweeps by the new index.
        if let Err(error) = sync(&self.root) {
            tracing::warn!(index = %path.display(), %error, "the new index is live, but its rename may not be on the disk yet");
        }
        stop_after(Step::IndexRenamed, &path)
    }

    /// Deletes each entry of `updates/` that no list of `index` names, and each `tmp-` directory and `index.json.tmp-`
    /// file of the store. The caller holds the lock, and an import holds it from its first write to its rename, so no
    /// entry of a running change is deleted. An entry that cannot be deleted is logged; the next change tries again.
    fn sweep(&self, index: &Index) {
        self.sweep_keeping(index, &[]);
    }

    /// [`Store::sweep`], which also keeps the updates of `keep`.
    fn sweep_keeping(&self, index: &Index, keep: &[String]) {
        let mut named = index.named();
        named.extend(keep.iter().map(String::as_str));
        let index_tmp = format!("{INDEX}.tmp-");
        let mut errors = Vec::new();
        let updates = self.root.join("updates");
        // `updates/` is a directory of the store here, not a symlink: the release verified an update in it.
        sweep_dir(&updates, |name| !named.contains(name), &mut errors);
        sweep_dir(&self.root, |name| name.starts_with("tmp-") || name.starts_with(&index_tmp), &mut errors);
        for error in errors {
            tracing::warn!(store = %self.root.display(), %error, "the sweep of the update store left an entry; the next change sweeps again");
        }
    }
}

/// The warning of a record `"all"` (review of Task 15, item 3; final review, S8: for `register` and `--replace`): only
/// a debug binary links every group, so with "all" an iOS update of any set passes the record of this fingerprint.
fn warn_of_all(fingerprint: &str, record: &LinkedSet) {
    if *record == LinkedSet::All {
        tracing::warn!(
            fingerprint,
            "the link-set record of {fingerprint} is now \"all\": it says that the binary links every group, which only a debug binary does, so an iOS update of any set passes for this fingerprint"
        );
    }
}

/// Each entry below `dir` (a link is not followed), as its path below `dir` and whether it is a directory.
fn entries_below(dir: &Path) -> Result<Vec<(PathBuf, bool)>, OtaError> {
    fn walk(base: &Path, relative: &Path, out: &mut Vec<(PathBuf, bool)>) -> Result<(), OtaError> {
        let dir = base.join(relative);
        for (name, path) in entries(&dir)? {
            let is_dir = std::fs::symlink_metadata(&path).map_err(io("read", &path))?.is_dir();
            let below = relative.join(name);
            out.push((below.clone(), is_dir));
            if is_dir {
                walk(base, &below, out)?;
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    walk(dir, Path::new(""), &mut out)?;
    Ok(out)
}

/// The repair of a damaged update directory `to` by the verified copy `from` (section 8, "Import"): each file of the
/// copy replaces its file of `to` by a rename (one rename is atomic), then each entry of `to` that the copy does not
/// have is deleted, and each directory of `to` is synced. So `to` exists at each moment, and a stop leaves it
/// damaged or repaired: the next import repairs it again.
fn replace_in_place(from: &Path, to: &Path) -> Result<(), OtaError> {
    let new = entries_below(from)?;
    let mut keep = std::collections::BTreeSet::new();
    let mut first = true;
    for (relative, is_dir) in &new {
        keep.insert(relative.clone());
        if *is_dir {
            continue;
        }
        // A file or a link where the copy has a directory is no part of the update.
        for ancestor in relative.ancestors().skip(1).filter(|a| !a.as_os_str().is_empty()).collect::<Vec<_>>().into_iter().rev() {
            let path = to.join(ancestor);
            if std::fs::symlink_metadata(&path).is_ok_and(|meta| !meta.is_dir()) {
                remove_entry(&path)?;
            }
        }
        let target = to.join(relative);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(io("create", parent))?;
        }
        if std::fs::symlink_metadata(&target).is_ok_and(|meta| meta.is_dir()) {
            remove_entry(&target)?;
        }
        std::fs::rename(from.join(relative), &target).map_err(io("rename", &target))?;
        if first {
            first = false;
            stop_after(Step::RepairFileReplaced, &target)?;
        }
    }
    // Deepest first, so that a directory is deleted after what is in it, and synced after what changed in it.
    let mut old = entries_below(to)?;
    old.sort_by_key(|(relative, _)| std::cmp::Reverse(relative.components().count()));
    for (relative, _) in &old {
        if !keep.contains(relative) {
            let path = to.join(relative);
            if std::fs::symlink_metadata(&path).is_ok() {
                remove_entry(&path)?;
            }
        }
    }
    let mut dirs: Vec<&PathBuf> = new.iter().filter(|(_, is_dir)| *is_dir).map(|(relative, _)| relative).collect();
    dirs.sort_by_key(|relative| std::cmp::Reverse(relative.components().count()));
    for relative in dirs {
        sync(&to.join(relative))?;
    }
    sync(to)
}

/// Deletes each entry of `dir` whose name is `doomed`, and then syncs `dir` when it deleted one. Each failure goes to
/// `errors`; the sweep goes on.
fn sweep_dir(dir: &Path, doomed: impl Fn(&str) -> bool, errors: &mut Vec<OtaError>) {
    let found = match entries(dir) {
        Ok(found) => found,
        Err(error) => {
            errors.push(error);
            return;
        }
    };
    let paths: Vec<PathBuf> = found.into_iter().filter(|(name, _)| doomed(name)).map(|(_, path)| path).collect();
    errors.extend(paths.iter().filter_map(|path| remove_entry(path).err()));
    // The deletions are on the disk.
    if !paths.is_empty()
        && let Err(error) = sync(dir)
    {
        errors.push(error);
    }
}

/// The names and paths of the entries of `dir`; none when it is absent.
fn entries(dir: &Path) -> Result<Vec<(String, PathBuf)>, OtaError> {
    let read = match std::fs::read_dir(dir) {
        Ok(read) => read,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(io("read", dir)(error)),
    };
    read.map(|entry| entry.map(|entry| (entry.file_name().to_string_lossy().into_owned(), entry.path())).map_err(io("read", dir))).collect()
}

/// Writes the file or directory `path` to the disk (`fsync`).
fn sync(path: &Path) -> Result<(), OtaError> {
    sync_hook(path)?;
    std::fs::File::open(path).and_then(|file| file.sync_all()).map_err(io("sync", path))
}

/// Deletes an entry of `updates/` that does not verify: a directory with what is in it, or a file or symlink (not its
/// target).
fn remove_entry(path: &Path) -> Result<(), OtaError> {
    let meta = std::fs::symlink_metadata(path).map_err(io("read", path))?;
    if meta.is_dir() { std::fs::remove_dir_all(path) } else { std::fs::remove_file(path) }.map_err(io("delete", path))
}

/// The checks of an update directory: it verifies against its `native.json` with `manifest.json` beside it, the bytes
/// of `manifest.json` are the manifest of that `native.json`, and its update id is `id`.
fn verify_dir(dir: &Path, id: &str) -> Result<(NativeManifest, String), OtaError> {
    let invalid = |reason: String| OtaError::StoreInvalid { dir: dir.to_path_buf(), reason };
    let meta = std::fs::symlink_metadata(dir).map_err(|error| invalid(error.to_string()))?;
    if !meta.is_dir() {
        return Err(invalid("is not a directory".into()));
    }
    let native = read_native_manifest_allowing(dir, &[MANIFEST]).map_err(|error| invalid(error.to_string()))?;
    let manifest = update_manifest(&native).map_err(|error| invalid(error.to_string()))?;
    let expected = update_manifest_json(&manifest);
    let path = dir.join(MANIFEST);
    let found = std::fs::read(&path).map_err(|error| invalid(format!("cannot read {MANIFEST}: {error}")))?;
    if found != expected.as_bytes() {
        return Err(invalid(format!("{MANIFEST} is not the manifest of its native.json")));
    }
    if manifest.id != id {
        return Err(invalid(format!("the update id of its files is {}, not {id}", manifest.id)));
    }
    Ok((native, expected))
}

/// The bundles of the integration tests (outside an inline module, so that the path is relative to this directory).
#[cfg(test)]
#[path = "../../tests/common/ota.rs"]
#[allow(dead_code, reason = "the helpers of the integration tests; the tests of this module use some of them")]
mod ota_support;

#[cfg(test)]
mod tests {
    use super::*;

    const FINGERPRINT: &str = "5e9a21c0075632d98638";

    /// Writes an Android bytecode bundle (an iOS one needs a link-set record) with the text `label` into
    /// `<work>/<label>` and gives the directory and its update id.
    fn bundle(work: &Path, label: &str) -> (PathBuf, String) {
        let dir = work.join(label);
        std::fs::create_dir_all(&dir).unwrap();
        let native = super::ota_support::hbc_bundle(&dir, "android", Some(FINGERPRINT), label, 99);
        (dir, ferrobase_build::update_id(&native).unwrap())
    }

    /// The sorted names in `dir`.
    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> =
            std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        names
    }

    /// Each update id that a list of the index names, sorted.
    fn named(index: &Index) -> Vec<String> {
        let mut ids: Vec<String> = index
            .channels
            .values()
            .flat_map(BTreeMap::values)
            .flat_map(BTreeMap::values)
            .flat_map(|line| line.releases.iter().map(|r| r.update_id.clone()))
            .collect();
        ids.sort();
        ids.dedup();
        ids
    }

    /// A private (0700) directory for the lock tests.
    fn private_dir() -> tempfile::TempDir {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        dir
    }

    /// A child that holds a copy of the descriptor does not keep the exclusive lock of the store after the drop. A
    /// child that another thread spawns holds such a copy until its exec; here the copy stays until the kill.
    #[test]
    fn a_child_with_a_copy_does_not_keep_the_store_lock() {
        let work = private_dir();
        let store = Store::open(&work.path().join("data"));
        let lock = store.lock().unwrap();
        let child = ferrobase_testlog::ChildWithCopy::start(&lock);
        drop(lock);
        let again = std::fs::File::open(store.root.join("lock")).unwrap().try_lock().map_err(|error| error.to_string());
        drop(child);
        assert_eq!(again, Ok(()), "the copy of the descriptor in the child kept the store lock after the drop");
    }

    /// The same for the shared lock of the store.
    #[test]
    fn a_child_with_a_copy_does_not_keep_the_shared_store_lock() {
        let work = private_dir();
        let store = Store::open(&work.path().join("data"));
        // A change makes the lock file; a reader makes none.
        drop(store.lock().unwrap());
        let lock = store.lock_shared().unwrap().expect("the lock file exists");
        let child = ferrobase_testlog::ChildWithCopy::start(&lock);
        drop(lock);
        let again = std::fs::File::open(store.root.join("lock")).unwrap().try_lock().map_err(|error| error.to_string());
        drop(child);
        assert_eq!(again, Ok(()), "the copy of the descriptor in the child kept the shared store lock after the drop");
    }

    #[test]
    fn a_change_that_stops_after_each_step_leaves_a_store_that_reads() {
        let production = Channel::production();
        let steps = [Step::Copied, Step::UpdateRenamed, Step::IndexTempWritten, Step::IndexRenamed];
        for step in steps {
            let work = tempfile::tempdir().unwrap();
            let store = Store::open(&work.path().join("data"));
            let (first_dir, first) = bundle(work.path(), "first");
            store.import(&first_dir, PlainJs::Refuse).unwrap();
            store.release(&production, &first, Source::Serve, 1).unwrap();
            let before = store.read_index().unwrap();

            // The change: the import and the release of a second bundle, stopped as a killed process stops.
            let (second_dir, second) = bundle(work.path(), "second");
            STOP_AFTER.set(Some(step));
            let result = store.import(&second_dir, PlainJs::Refuse).and_then(|_| store.release(&production, &second, Source::Publish, 2));
            STOP_AFTER.set(None);
            let error = result.unwrap_err();
            assert!(matches!(error, OtaError::Io { action: "stop", .. }), "{step:?}: {error:?}");

            let index = store.read_index().unwrap();
            if step == Step::IndexRenamed {
                assert_eq!(named(&index), {
                    let mut both = vec![first.clone(), second.clone()];
                    both.sort();
                    both
                });
                assert_eq!(index.channels["production"]["android"][FINGERPRINT].current, second, "{step:?}");
            } else {
                assert_eq!(index, before, "{step:?}");
            }
            for id in named(&index) {
                store.verify_update(&id).unwrap_or_else(|e| panic!("{step:?}: {id}: {e}"));
            }

            // The next complete change sweeps what the stopped change left.
            let (third_dir, third) = bundle(work.path(), "third");
            store.import(&third_dir, PlainJs::Refuse).unwrap();
            store.release(&production, &third, Source::Publish, 3).unwrap();
            assert_eq!(names(store.root()), ["generation", "index.json", "lock", "updates"], "{step:?}");
            let index = store.read_index().unwrap();
            let mut expected = vec![first.clone(), third];
            if step == Step::IndexRenamed {
                expected.push(second);
            }
            expected.sort();
            assert_eq!(named(&index), expected, "{step:?}");
            assert_eq!(names(&store.root().join("updates")), expected, "{step:?}");
            for id in &expected {
                store.verify_update(id).unwrap();
            }
        }
        assert_eq!(STOPPED.get(), steps.len(), "each step was reached");
    }

    /// The paths that this thread synced since the last call, and clears the list.
    fn take_synced() -> Vec<PathBuf> {
        SYNCED.take()
    }

    /// Review of Task 20a, finding 5: a new entry of the store directory is on the disk before it is used.
    #[test]
    fn the_first_import_syncs_the_store_directory_after_it_makes_updates() {
        let work = tempfile::tempdir().unwrap();
        let store = Store::open(&work.path().join("data"));
        let (dir, _) = bundle(work.path(), "first");
        take_synced();
        store.import(&dir, PlainJs::Refuse).unwrap();
        let synced = take_synced();
        // A file of the copy: below a `tmp-` directory of the store (the first import writes the empty index first,
        // final review S3).
        let is_copy = |path: &PathBuf| path.strip_prefix(store.root()).is_ok_and(|below| below.to_string_lossy().starts_with("tmp-"));
        let root = synced.iter().position(|path| path == store.root()).expect("the store directory is synced");
        let first_copy = synced.iter().position(is_copy).unwrap();
        assert!(root < first_copy, "{synced:?}");
        // The next import makes no directory of the store: no sync of it before the copy.
        let (dir, _) = bundle(work.path(), "second");
        store.import(&dir, PlainJs::Refuse).unwrap();
        let synced = take_synced();
        let first_copy = synced.iter().position(is_copy).unwrap();
        assert!(!synced[..first_copy].iter().any(|path| path == store.root()), "{synced:?}");
    }

    #[test]
    fn a_failed_import_syncs_the_store_directory_after_it_deletes_its_copy() {
        let work = tempfile::tempdir().unwrap();
        let store = Store::open(&work.path().join("data"));
        store.import(&bundle(work.path(), "first").0, PlainJs::Refuse).unwrap();
        let (dir, _) = bundle(work.path(), "second");
        take_synced();
        FAIL_AFTER.set(Some(Step::Copied));
        let error = store.import(&dir, PlainJs::Refuse).unwrap_err();
        FAIL_AFTER.set(None);
        assert!(matches!(error, OtaError::Io { action: "fail", .. }), "{error:?}");
        assert!(!names(store.root()).iter().any(|name| name.starts_with("tmp-")), "{:?}", names(store.root()));
        assert_eq!(take_synced().last().map(PathBuf::as_path), Some(store.root()), "the deletion is on the disk");
    }

    #[test]
    fn a_sweep_syncs_the_directories_that_it_changed() {
        let work = tempfile::tempdir().unwrap();
        let store = Store::open(&work.path().join("data"));
        store.import(&bundle(work.path(), "first").0, PlainJs::Refuse).unwrap();
        let (dir, second) = bundle(work.path(), "second");
        store.import(&dir, PlainJs::Refuse).unwrap();
        std::fs::create_dir(store.root().join("tmp-0123456789abcdef")).unwrap();
        take_synced();
        store.release(&Channel::production(), &second, Source::Serve, 1).unwrap();
        let synced = take_synced();
        assert_eq!(names(&store.root().join("updates")), [second]);
        // The renames of the index and of the generation are synced, then the sweep syncs what it deleted in.
        assert!(synced.iter().filter(|path| *path == store.root()).count() >= 3, "{synced:?}");
        let last: Vec<&Path> = synced[synced.len() - 2..].iter().map(PathBuf::as_path).collect();
        assert_eq!(last, [store.root().join("updates").as_path(), store.root()], "{synced:?}");
    }

    /// Review of Task 12, finding 5: `<data>/ota` is on the disk before the store is used.
    #[test]
    fn the_first_change_syncs_the_data_directory_after_it_makes_the_store() {
        let work = tempfile::tempdir().unwrap();
        let data = work.path().join("data");
        let store = Store::open(&data);
        let (dir, _) = bundle(work.path(), "first");
        take_synced();
        store.import(&dir, PlainJs::Refuse).unwrap();
        let synced = take_synced();
        let made = synced.iter().position(|path| *path == data).expect("the data directory is synced");
        let first_copy = synced.iter().position(|path| path.starts_with(store.root()) && path != store.root()).unwrap();
        assert!(made < first_copy, "{synced:?}");
        let (dir, _) = bundle(work.path(), "second");
        store.import(&dir, PlainJs::Refuse).unwrap();
        assert!(!take_synced().contains(&data), "the store exists: no sync of the data directory");
    }

    /// Review of Task 12, finding 4: when the sync after the rename of the index fails, the new index is live: the
    /// release reports it, with a warning, and sweeps.
    #[test]
    fn a_failed_sync_after_the_rename_reports_the_new_index_and_sweeps() {
        let work = tempfile::tempdir().unwrap();
        let store = Store::open(&work.path().join("data"));
        let (first_dir, first) = bundle(work.path(), "first");
        store.import(&first_dir, PlainJs::Refuse).unwrap();
        let (second_dir, second) = bundle(work.path(), "second");
        store.import(&second_dir, PlainJs::Refuse).unwrap();
        FAIL_SYNC.set(Some(store.root().to_path_buf()));
        let (released, text) = crate::test_log::capture(|| store.release(&Channel::production(), &second, Source::Serve, 1));
        FAIL_SYNC.set(None);
        let released = released.unwrap();
        assert!(released.changed);
        assert_eq!(released.current, second);
        assert_eq!(named(&store.read_index().unwrap()), std::slice::from_ref(&second));
        assert_eq!(names(&store.root().join("updates")), [second], "the sweep ran: {first} is gone");
        assert!(text.contains("WARN") && text.contains("index.json"), "{text}");
    }

    /// Review of Task 12, finding 3: the repair of a damaged update copies first and then replaces the files in place,
    /// so the update directory that the index names is never absent, also when the repair stops.
    #[test]
    fn a_repair_that_stops_leaves_the_update_directory_in_place() {
        for step in [Step::RepairCopied, Step::RepairFileReplaced] {
            let work = tempfile::tempdir().unwrap();
            let store = Store::open(&work.path().join("data"));
            let (dir, id) = bundle(work.path(), "first");
            store.import(&dir, PlainJs::Refuse).unwrap();
            store.release(&Channel::production(), &id, Source::Serve, 1).unwrap();
            let launch = store.update_dir(&id).join("bundle.hbc");
            let mut bytes = std::fs::read(&launch).unwrap();
            bytes[20] ^= 0xff;
            std::fs::write(&launch, &bytes).unwrap();
            assert_eq!(store.verify_update(&id).unwrap_err().code(), "ota_store_invalid");

            STOP_AFTER.set(Some(step));
            let error = store.import(&dir, PlainJs::Refuse).unwrap_err();
            STOP_AFTER.set(None);
            assert!(matches!(error, OtaError::Io { action: "stop", .. }), "{step:?}: {error:?}");
            assert!(store.update_dir(&id).join("native.json").is_file(), "{step:?}: the update directory is in place");
            store.read_index().unwrap_or_else(|e| panic!("{step:?}: {e}"));

            // After the first step the directory is still damaged, and the import copies again. After the second the
            // replaced file can be the damaged one (the order of the files is the order of the directory).
            let again = store.import(&dir, PlainJs::Refuse).unwrap();
            if step == Step::RepairCopied {
                assert!(again.copied, "{step:?}");
            }
            store.verify_update(&id).unwrap_or_else(|e| panic!("{step:?}: {e}"));
            // The next change sweeps what the stopped repair left.
            let (third_dir, third) = bundle(work.path(), "third");
            store.import(&third_dir, PlainJs::Refuse).unwrap();
            store.release(&Channel::production(), &third, Source::Publish, 2).unwrap();
            assert_eq!(names(store.root()), ["generation", "index.json", "lock", "updates"], "{step:?}");
            store.verify_update(&id).unwrap();
        }
        assert_eq!(STOPPED.get(), 2, "each step was reached");
    }

    /// Review of Task 13, finding 2: a read of the index holds a shared lock over the read and its checks, so a release
    /// cannot sweep an update that the read names. The test holds the reader between the read of `index.json` and its
    /// checks, then starts a release that sweeps the oldest update, and waits until that release ends or waits for the
    /// lock: only then does the reader go on.
    #[test]
    fn a_read_of_the_index_never_sees_an_update_that_a_sweep_deletes() {
        let work = tempfile::tempdir().unwrap();
        let data = work.path().join("data");
        let store = Store::open(&data);
        for n in 0..MAX_RELEASES {
            let (dir, id) = bundle(work.path(), &format!("r{n}"));
            store.import(&dir, PlainJs::Refuse).unwrap();
            store.release(&Channel::production(), &id, Source::Publish, 1).unwrap();
        }
        let (next_dir, next) = bundle(work.path(), "next");
        let (read_tx, read_rx) = std::sync::mpsc::channel();
        let (go_tx, go_rx) = std::sync::mpsc::channel();
        let (event_tx, event_rx) = std::sync::mpsc::channel();
        *READ_HOLD.lock().unwrap() = Some(ReadHold { root: store.root().to_path_buf(), read: read_tx, go: go_rx });
        *LOCK_WAIT.lock().unwrap() = Some((store.root().to_path_buf(), event_tx.clone()));
        let writer_data = data.clone();
        std::thread::scope(|scope| {
            let reader = ferrobase_log::spawn_scoped(scope, || Store::open(&data).read_index());
            read_rx.recv().expect("the reader read index.json");
            let writer = ferrobase_log::spawn_scoped(scope, move || {
                let writer_store = Store::open(&writer_data);
                let result = writer_store
                    .import(&next_dir, PlainJs::Refuse)
                    .and_then(|_| writer_store.release(&Channel::production(), &next, Source::Publish, 2));
                let _ = event_tx.send("done");
                result
            });
            // The writer ended (no shared lock: it swept), or it waits for the lock of the reader.
            let event = event_rx.recv().expect("an event of the writer");
            go_tx.send(()).unwrap();
            let read = reader.join().unwrap();
            let written = writer.join().unwrap();
            *READ_HOLD.lock().unwrap() = None;
            *LOCK_WAIT.lock().unwrap() = None;
            assert_eq!(event, "blocked", "the release waited for the reader");
            read.unwrap_or_else(|e| panic!("the read saw a swept update: {e}"));
            written.unwrap();
        });
    }
}
