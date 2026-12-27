//! The keys of the core and the keys that a plan cannot set (plan 9-2, rulings 7 and 31).
//!
//! The router has no registry of the core: the list of the keys, with their place and their level, is the fixture
//! `crates/ferrobase/tests/fixtures/keys.txt`, which a test of the core keeps equal to the registry. The router reads it
//! at compile time, so a move of the fixture stops the build of the router.

/// The text of the fixture: one line for each key, with the columns key, place, level, repeat, flag and dev.
const KEYS_TEXT: &str = include_str!("../../ferrobase/tests/fixtures/keys.txt");

/// The keys of the core, from the fixture.
pub const KEYS: Keys = Keys { text: KEYS_TEXT };

/// The place of a key: where its value can come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    /// A key that the start reads (a file of the app or the deployment).
    Start,
    /// A key of the deployment.
    Deployment,
    /// A secret: only an env source gives it.
    Secret,
}

/// The level of a key: who can set it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    /// A key of an org: the files of the org can set it too.
    Org,
    /// A key of the shard: only the supervisor sets it.
    Shard,
}

/// One key of the core.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Key {
    /// The name, for example `files.maxUploadMb`.
    pub name: &'static str,
    /// The place.
    pub place: Place,
    /// The level.
    pub level: Level,
    /// True when the key takes a list of values.
    pub repeat: bool,
}

/// The list of the keys of the core.
#[derive(Debug, Clone, Copy)]
pub struct Keys {
    text: &'static str,
}

impl Keys {
    /// Each key of the list, in the order of the fixture. A line that does not have the form of the fixture is not a
    /// key (the core test of the fixture keeps each line in that form).
    pub fn iter(&self) -> impl Iterator<Item = Key> {
        self.text.lines().filter_map(parse_line)
    }

    /// The key with the name `name`, or `None` when the core has no such key.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<Key> {
        self.iter().find(|key| key.name == name)
    }
}

/// One line of the fixture as a key.
fn parse_line(line: &'static str) -> Option<Key> {
    let mut columns = line.split_whitespace();
    let name = columns.next()?;
    let place = match columns.next()? {
        "Start" => Place::Start,
        "Deployment" => Place::Deployment,
        "Secret" => Place::Secret,
        _ => return None,
    };
    let level = match columns.next()? {
        "Org" => Level::Org,
        "Shard" => Level::Shard,
        _ => return None,
    };
    let repeat = match columns.next()? {
        "true" => true,
        "false" => false,
        _ => return None,
    };
    Some(Key { name, place, level, repeat })
}

/// The families of keys that a plan cannot set (ruling 7): the keys of the listeners, the TLS and the HTTP front of the
/// shard, its convert service, its own sizes and its Sentry; and the keys that only the router sets (`supervisor.*`,
/// plan 9-3 Q9).
const REFUSED_FAMILIES: &[&str] = &["http.", "tls.", "listeners.", "convert.", "shard.", "log.sentry.", "supervisor."];

/// The single keys that a plan cannot set (ruling 7): the disk and the sizes that the shard gives to each org.
const REFUSED_KEYS: &[&str] = &[
    "backup.dir",
    "storage.readers",
    "storage.maxIdleReaders",
    "storage.walCeilingMb",
    "serverCode.writeRuntimes",
    "serverCode.sharedThreads",
    "serverCode.runtimeMemoryMb",
    "serverCode.sharedCallMemoryMb",
    "serverCode.sharedThreadMemoryMb",
    "serverCode.loadedMemoryMaxMb",
];

/// The one key of level `Shard` that a plan can set: the egress ranges of the server code of the org (the README warns
/// about it).
const PERMITTED_SHARD_KEY: &str = "fetch.allowCidr";

/// True when a plan cannot set `key` (ruling 7): a key of level `Shard` (except `fetch.allowCidr`), a key of place
/// `Secret` (a secret goes only through `operator.env`), and each key of the families and the list of ruling 7. The
/// family match also refuses a name of a family that the core does not have (`http.nothing`); a name outside the
/// families that the core does not have is not refused here, and the check of [`KEYS`] finds it.
#[must_use]
pub fn refused(key: &str) -> bool {
    let of_registry = KEYS
        .get(key)
        .is_some_and(|found| found.place == Place::Secret || (found.level == Level::Shard && found.name != PERMITTED_SHARD_KEY));
    of_registry || REFUSED_KEYS.contains(&key) || REFUSED_FAMILIES.iter().any(|family| key.starts_with(family))
}
