//! Names and ids as their own types, so that a row id cannot pass where a collection name goes.
//!
//! `RowId` and `UserId` are strings on the wire and in JSON (`#[serde(transparent)]`) and do not check
//! their text. A `CollectionName` is an address, `<package>/<collection>` or `<collection>` for core:
//! it parses its text and cannot hold one that does not parse. `Schema::validate` checks the rest of
//! what goes into SQL (keywords and the names that SQLite reserves).
use std::{borrow::Borrow, collections::BTreeSet, fmt, str::FromStr};

use serde::{Deserialize, Serialize};

macro_rules! string_id {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(String);

        impl $name {
            /// The text.
            #[must_use]
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                &self.0
            }
        }

        /// For a map lookup by `&str`; the order and the hash are those of the text.
        impl Borrow<str> for $name {
            fn borrow(&self) -> &str {
                &self.0
            }
        }

        impl From<String> for $name {
            fn from(text: String) -> Self {
                $name(text)
            }
        }

        impl From<&str> for $name {
            fn from(text: &str) -> Self {
                $name(text.to_owned())
            }
        }

        impl From<$name> for String {
            fn from(value: $name) -> String {
                value.0
            }
        }

        impl PartialEq<str> for $name {
            fn eq(&self, other: &str) -> bool {
                self.0 == other
            }
        }

        impl PartialEq<&str> for $name {
            fn eq(&self, other: &&str) -> bool {
                self.0 == *other
            }
        }
    };
}

string_id!(
    /// The `id` of a row: the value of its `id` field.
    RowId
);

string_id!(
    /// The id of a user, as `hello` gives it and as the rules see it in `{"_user": "id"}`.
    UserId
);

/// Why a package name, a collection name or an address does not parse.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum NameError {
    /// The package name does not match `^[a-z][a-z0-9]{0,31}$`.
    #[error("the package name \"{0}\" must match ^[a-z][a-z0-9]{{0,31}}$")]
    Package(String),
    /// A name of [`RESERVED_PACKAGE_NAMES`]: a name of the core.
    #[error("the package name \"{0}\" is reserved: it is a name of the core")]
    ReservedPackage(String),
    /// The collection name does not match `^[a-z][a-z0-9_]*$`.
    #[error("the collection name \"{0}\" must match ^[a-z][a-z0-9_]*$")]
    Collection(String),
    /// The address is not `<package>/<collection>` or `<collection>`.
    #[error("the collection address \"{address}\" is not valid")]
    Address {
        /// The text of the address.
        address: String,
        /// What is wrong with a part of it.
        #[source]
        source: Box<NameError>,
    },
}

/// The name of the built-in package, whose collections are the built-in tables (`users`, `user_groups`, …). It is
/// reserved, so no package can have it.
pub const BUILTIN_PACKAGE: &str = "ferrobase";

/// The owner of the migrations of the app project itself (`<app>/migrations`: they add the extra fields of `users` that
/// `<app>/users.ts` declares). It is reserved, so no package can have it; it owns no collection and no table.
pub const APP_PACKAGE: &str = "app";

/// The longest package name, in bytes (spec 6.1).
pub const MAX_PACKAGE_NAME_BYTES: usize = 32;

/// The names that no package can have (spec 6.1, ruling 4 of plan 4a-1), sorted: the built-in name [`BUILTIN_PACKAGE`], the
/// first segment of each core path below `/api/`, the first word of each core table whose name starts with `_`, `audit` (the
/// core collection of the audit log), and `sqlite`
/// (the first word of the tables that SQLite keeps, `sqlite_master` and `sqlite_sequence`). A test of
/// the binary (`tests/reserved_names.rs`) fails when a core table or a core path has a word that is not here.
pub const RESERVED_PACKAGE_NAMES: &[&str] = &[
    "acme",
    "admin",
    "api",
    "app",
    "assets",
    "audit",
    "auth",
    "changes",
    "credentials",
    "cron",
    "departures",
    "dev",
    "drains",
    "ferrobase",
    "file",
    "files",
    "group",
    "groups",
    "health",
    "horizons",
    "impersonation",
    "jobs",
    "kv",
    "marks",
    "meta",
    "metrics",
    "migrations",
    "new",
    "oauth",
    "operator",
    "ota",
    "otp",
    "package",
    "packages",
    "pending",
    "pkg",
    "push",
    "recovery",
    "route",
    "secrets",
    "seed",
    "seeded",
    "session",
    "sessions",
    "settings",
    "signing",
    "sqlite",
    "static",
    "sync",
    "test",
    "tls",
    "tombstones",
    "totp",
    "user",
    "writes",
    "ws",
    "yjs",
];

/// The first word of a core table whose name starts with `_`: the text after the `_` up to the first character that is
/// not `[a-z0-9]`. `None` for a name that does not start with `_` or has no such word.
#[must_use]
pub fn first_table_word(table: &str) -> Option<&str> {
    let rest = table.strip_prefix('_')?;
    let end = rest.find(|c: char| !matches!(c, 'a'..='z' | '0'..='9')).unwrap_or(rest.len());
    (end > 0).then(|| &rest[..end])
}

/// The package that owns the table `table` (spec 8.1): `p` for `p_…` and `_p_…` when `p` is in `packages`; `None` for a
/// core table and for a table of a package that is not in `packages`.
#[must_use]
pub fn table_owner<'a>(table: &str, packages: &'a BTreeSet<PackageName>) -> Option<&'a PackageName> {
    let word = table_word(table)?;
    // A table name is an SQL identifier: `Notes_x` is `notes_x`.
    packages.iter().find(|package| package.as_str().eq_ignore_ascii_case(word))
}

/// The word of a table name that can be the name of a package: the text before the first `_` of the name, after the
/// `_` that a private table starts with.
pub(crate) fn table_word(table: &str) -> Option<&str> {
    let rest = table.strip_prefix('_').unwrap_or(table);
    rest.split_once('_').map(|(word, _)| word)
}

fn package_text_ok(text: &str) -> bool {
    let mut chars = text.chars();
    text.len() <= MAX_PACKAGE_NAME_BYTES && matches!(chars.next(), Some('a'..='z')) && chars.all(|c| matches!(c, 'a'..='z' | '0'..='9'))
}

/// True when `text` matches `^[a-z][a-z0-9_]*$`, the form of a collection name and a field name.
pub(crate) fn short_name_ok(text: &str) -> bool {
    let mut chars = text.chars();
    matches!(chars.next(), Some('a'..='z')) && chars.all(|c| matches!(c, 'a'..='z' | '0'..='9' | '_'))
}

/// The name of a package: `^[a-z][a-z0-9]{0,31}$` (no underscore, so a table name maps back to one
/// package) and not reserved, or the built-in package [`BUILTIN_PACKAGE`] of the built-in collections (only
/// [`PackageName::builtin`] makes it).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PackageName(String);

impl PackageName {
    /// Parses the name of a package: `^[a-z][a-z0-9]{0,31}$`, not in [`RESERVED_PACKAGE_NAMES`].
    ///
    /// # Errors
    ///
    /// `NameError::Package` for a name of another form, `NameError::ReservedPackage` for a reserved name (the built-in
    /// [`BUILTIN_PACKAGE`] too: only [`PackageName::builtin`] makes it).
    pub fn parse(text: &str) -> Result<PackageName, NameError> {
        if !package_text_ok(text) {
            return Err(NameError::Package(text.to_string()));
        }
        if RESERVED_PACKAGE_NAMES.binary_search(&text).is_ok() {
            return Err(NameError::ReservedPackage(text.to_string()));
        }
        Ok(PackageName(text.to_string()))
    }

    /// The built-in package [`BUILTIN_PACKAGE`], of the built-in collections. Its collections have no package part in
    /// their address and table.
    #[must_use]
    pub fn builtin() -> PackageName {
        PackageName(BUILTIN_PACKAGE.to_string())
    }

    /// True for the built-in package.
    #[must_use]
    pub fn is_builtin(&self) -> bool {
        self.0 == BUILTIN_PACKAGE
    }

    /// The app project [`APP_PACKAGE`], the owner of the app's own migrations. No [`CollectionName`] is made of it.
    #[must_use]
    pub fn app() -> PackageName {
        PackageName(APP_PACKAGE.to_string())
    }

    /// True for the app project.
    #[must_use]
    pub fn is_app(&self) -> bool {
        self.0 == APP_PACKAGE
    }

    /// The text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for PackageName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The name of a collection: its package (none for the built-in package) and its short name.
///
/// Its text form is the address that a client uses: `<package>/<collection>`, or `<collection>` for a
/// built-in collection. `Display`, serde and `FromStr` all use that form.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CollectionName {
    package: Option<PackageName>,
    short: String,
}

impl CollectionName {
    /// The collection `short` of `package`; for the built-in package, a built-in collection.
    ///
    /// # Errors
    ///
    /// A short name that does not match `^[a-z][a-z0-9_]*$`.
    pub fn new(package: &PackageName, short: &str) -> Result<CollectionName, NameError> {
        if !short_name_ok(short) {
            return Err(NameError::Collection(short.to_string()));
        }
        let package = (!package.is_builtin()).then(|| package.clone());
        Ok(CollectionName { package, short: short.to_string() })
    }

    /// Parses an address: `<package>/<collection>`, or `<collection>` for a built-in collection.
    ///
    /// # Errors
    ///
    /// `NameError::Address` with the text, for an address of another form or with a part that does not parse.
    pub fn parse(address: &str) -> Result<CollectionName, NameError> {
        let parsed = match address.split_once('/') {
            Some((package, short)) => PackageName::parse(package).and_then(|package| CollectionName::new(&package, short)),
            None => CollectionName::new(&PackageName::builtin(), address),
        };
        parsed.map_err(|source| NameError::Address { address: address.to_string(), source: Box::new(source) })
    }

    /// The package; `None` for a built-in collection.
    #[must_use]
    pub fn package(&self) -> Option<&PackageName> {
        self.package.as_ref()
    }

    /// The name of the collection inside its package.
    #[must_use]
    pub fn short(&self) -> &str {
        &self.short
    }

    /// The name of the collection's table: `<package>_<short>`, or `<short>` for a built-in collection.
    /// It is the only source of a table name in SQL text.
    #[must_use]
    pub fn table(&self) -> String {
        match &self.package {
            Some(package) => format!("{package}_{}", self.short),
            None => self.short.clone(),
        }
    }
}

impl fmt::Display for CollectionName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.package {
            Some(package) => write!(f, "{package}/{}", self.short),
            None => f.write_str(&self.short),
        }
    }
}

impl FromStr for CollectionName {
    type Err = NameError;

    fn from_str(address: &str) -> Result<CollectionName, NameError> {
        CollectionName::parse(address)
    }
}

impl TryFrom<&str> for CollectionName {
    type Error = NameError;

    fn try_from(address: &str) -> Result<CollectionName, NameError> {
        CollectionName::parse(address)
    }
}

impl Serialize for CollectionName {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for CollectionName {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<CollectionName, D::Error> {
        let text = String::deserialize(deserializer)?;
        CollectionName::parse(&text).map_err(serde::de::Error::custom)
    }
}

/// True when `text` is a ULID as Ferrobase takes it: 26 characters of Crockford base 32 in upper case,
/// the first `0` to `7` (the value has 128 bits). The time part is not checked.
#[must_use]
pub fn is_ulid(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() == 26
        && matches!(bytes[0], b'0'..=b'7')
        && bytes.iter().all(|byte| matches!(byte, b'0'..=b'9' | b'A'..=b'H' | b'J' | b'K' | b'M' | b'N' | b'P'..=b'T' | b'V'..=b'Z'))
}

/// The alphabet of a ULID: Crockford base 32.
const ULID_ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// The 128 bits of the ULID `text` (big-endian), or `None` when `text` is not a ULID ([`is_ulid`]).
#[must_use]
pub fn ulid_bits(text: &str) -> Option<[u8; 16]> {
    if !is_ulid(text) {
        return None;
    }
    let mut value: u128 = 0;
    for byte in text.bytes() {
        let digit = ULID_ALPHABET.iter().position(|letter| *letter == byte)?;
        // `is_ulid` holds the first character at 0 to 7 (3 bits): 3 + 25 × 5 = 128 bits, so no bit leaves the top.
        value = (value << 5) | u128::try_from(digit).ok()?;
    }
    Some(value.to_be_bytes())
}

/// The ULID text of 128 bits (big-endian): 26 characters of Crockford base 32 in upper case. Each 16 bytes are a ULID.
#[must_use]
pub fn ulid_of_bits(bits: [u8; 16]) -> String {
    let value = u128::from_be_bytes(bits);
    (0..26_u32)
        .rev()
        .map(|place| {
            // The low 5 bits of each step: always an index of the alphabet.
            let digit = (value >> (5 * place)) & 0x1F;
            char::from(ULID_ALPHABET[usize::try_from(digit).unwrap_or(0)])
        })
        .collect()
}

/// The ULID of the time `now_ms` (milliseconds; only its low 48 bits are used) and 10 random bytes, with the encoding
/// of `encodeUlid` of the client (`client/src/id.ts`): 10 characters of time, then 16 of the random bytes.
#[must_use]
pub fn new_ulid(now_ms: u64, random: [u8; 10]) -> String {
    let value = (u128::from(now_ms & ((1 << 48) - 1)) << 80)
        | u128::from_be_bytes({
            let mut bytes = [0_u8; 16];
            bytes[6..].copy_from_slice(&random);
            bytes
        });
    (0..26)
        .map(|place| {
            let shift = 5 * (25 - place);
            // The mask keeps 5 bits, so the index is below 32.
            let index = usize::try_from((value >> shift) & 31).unwrap_or(0);
            char::from(ULID_ALPHABET[index])
        })
        .collect()
}

/// The id `label` of a run of the job `job` (spec 11.4): a ULID whose time part is the time part of the job id (the time
/// of its enqueue), and whose 80 random bits are the first 80 bits of the SHA-256 of the job id and the label. The label
/// names the place of the id in the run (the order number of its write and its index there, or the own key of the
/// write), so each run of the job makes the same id at the same place, and two jobs make other ids. `None` when `job` is
/// not a ULID.
#[must_use]
pub fn job_ulid(job: &str, label: &str) -> Option<String> {
    use sha2::{Digest, Sha256};
    if !is_ulid(job) {
        return None;
    }
    let time = job.bytes().take(10).try_fold(0_u64, |time, byte| {
        let index = ULID_ALPHABET.iter().position(|letter| *letter == byte)?;
        u64::try_from(index).ok().map(|index| (time << 5) | index)
    })?;
    let mut hasher = Sha256::new();
    hasher.update(b"ferrobase job ids\0");
    hasher.update(job.as_bytes());
    hasher.update(b"\0");
    hasher.update(label.as_bytes());
    let hash = hasher.finalize();
    let mut random = [0_u8; 10];
    random.copy_from_slice(&hash[..10]);
    Some(new_ulid(time, random))
}

/// The ULID that stands for the `after` row `id` in [`job_ulid`] (plan g88, ruling 7): an `after` id is no ULID, so a run
/// of it makes its ids from this ULID. Its time part is `created_at_ms` (the time of the commit of the row, or 0 for a
/// time before the epoch), and its 80 random bits are the first 80 bits of the SHA-256 of `id`. Each attempt of the row
/// gives the same ULID, so each attempt makes the same ids at the same places; two rows give other ULIDs.
#[must_use]
pub fn after_run_ulid(id: &str, created_at_ms: i64) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(b"ferrobase after ids\0");
    hasher.update(id.as_bytes());
    let hash = hasher.finalize();
    let mut random = [0_u8; 10];
    random.copy_from_slice(&hash[..10]);
    new_ulid(u64::try_from(created_at_ms).unwrap_or(0), random)
}

/// A maker of ULIDs that go up, as `newId` of the client makes them: a new millisecond draws new random bytes; the
/// same millisecond, or a clock that went back, adds one to the random part of the last id.
#[derive(Debug, Default)]
pub struct UlidMaker {
    last: Option<(u64, [u8; 10])>,
}

impl UlidMaker {
    /// The next id at the time `now_ms`; `fill` gives the random bytes of a new millisecond.
    pub fn next(&mut self, now_ms: u64, fill: impl FnOnce(&mut [u8; 10])) -> String {
        let (time, random) = match self.last {
            Some((time, mut random)) if now_ms <= time => {
                for byte in random.iter_mut().rev() {
                    let (next, carry) = byte.overflowing_add(1);
                    *byte = next;
                    if !carry {
                        break;
                    }
                }
                (time, random)
            }
            _ => {
                let mut random = [0_u8; 10];
                fill(&mut random);
                (now_ms, random)
            }
        };
        self.last = Some((time, random));
        new_ulid(time, random)
    }
}

/// A fixed ULID for a short name, for tests: `0`, then the name's bytes as upper-case hex, then `0`s.
/// The ids sort as the names do (by bytes), so a test that needs an order picks names in that order.
///
/// # Panics
///
/// When the name is empty or has more than 12 bytes.
#[cfg(any(test, feature = "test-support"))]
#[must_use]
pub fn test_id(name: &str) -> String {
    use std::fmt::Write as _;
    assert!(!name.is_empty() && name.len() <= 12, "a test id name has 1 to at most 12 bytes: {name:?}");
    let mut id = String::with_capacity(26);
    id.push('0');
    for byte in name.bytes() {
        write!(id, "{byte:02X}").expect("a String takes every write");
    }
    while id.len() < 26 {
        id.push('0');
    }
    id
}

#[cfg(test)]
mod tests {
    use super::{
        CollectionName, NameError, PackageName, RESERVED_PACKAGE_NAMES, UlidMaker, after_run_ulid, first_table_word, is_ulid, job_ulid,
        new_ulid, test_id,
    };

    /// The app project owns the app's migrations: it is reserved, so no package parses to it, and it is not the built-in
    /// package.
    #[test]
    fn the_app_owner_is_reserved_and_is_no_builtin() {
        let app = PackageName::app();
        assert_eq!(app.as_str(), "app");
        assert!(app.is_app());
        assert!(!app.is_builtin());
        assert_eq!(PackageName::parse("app"), Err(NameError::ReservedPackage("app".into())));
        assert!(!PackageName::builtin().is_app());
    }

    /// N1: the form `^[a-z][a-z0-9]{0,31}$`; a name of 32 bytes is the longest.
    #[test]
    fn the_name_rule() {
        for good in ["a", "notes", "crm2", &"a".repeat(32)] {
            assert_eq!(PackageName::parse(good).map(|name| name.to_string()), Ok(good.to_string()), "{good}");
        }
        for bad in [&"a".repeat(33), "", "2x", "no_te", "no-te", "Notes", "nötes"] {
            assert_eq!(PackageName::parse(bad), Err(NameError::Package(bad.to_string())), "{bad:?}");
        }
    }

    /// N2: each reserved name is refused with its own text; a twin that only looks like one parses.
    #[test]
    fn reserved_names_are_refused() {
        assert!(!RESERVED_PACKAGE_NAMES.is_empty());
        assert!(RESERVED_PACKAGE_NAMES.contains(&"ferrobase") && RESERVED_PACKAGE_NAMES.contains(&"app"));
        assert!(!RESERVED_PACKAGE_NAMES.contains(&"core"));
        // `new`: the migration temporary tables are `_new_<table>`.
        assert_eq!(PackageName::parse("new"), Err(NameError::ReservedPackage("new".to_string())));
        assert!(PackageName::parse("news").is_ok());
        for name in RESERVED_PACKAGE_NAMES {
            assert_eq!(PackageName::parse(name), Err(NameError::ReservedPackage((*name).to_string())), "{name}");
        }
        for twin in ["appx", "filesx", "ferrobasex"] {
            assert!(PackageName::parse(twin).is_ok(), "{twin}");
        }
    }

    /// N2b: `core` is a package name like any other; the built-in package is `ferrobase`, which no package can have.
    #[test]
    fn core_is_a_package_name() {
        let core = PackageName::parse("core").expect("core parses");
        assert_eq!(core.as_str(), "core");
        assert!(!core.is_builtin());
        assert_eq!(PackageName::builtin().as_str(), "ferrobase");
        assert!(PackageName::builtin().is_builtin());
        assert_eq!(PackageName::parse("ferrobase"), Err(NameError::ReservedPackage("ferrobase".to_string())));
        let things = CollectionName::new(&core, "things").expect("things");
        assert_eq!(things.package(), Some(&core));
        assert_eq!(things.table(), "core_things");
        assert_eq!(things.to_string(), "core/things");
        let users = CollectionName::new(&PackageName::builtin(), "users").expect("users");
        assert_eq!(users.package(), None);
        assert_eq!(users.table(), "users");
    }

    /// N3: the list is sorted and has no duplicate, so `binary_search` is right.
    #[test]
    fn the_list_is_sorted_and_unique() {
        assert!(!RESERVED_PACKAGE_NAMES.is_empty());
        assert!(RESERVED_PACKAGE_NAMES.windows(2).all(|pair| pair[0] < pair[1]));
    }

    /// N4: the first word of a core table.
    #[test]
    fn the_first_word_of_a_table() {
        for (table, word) in [
            ("_files", Some("files")),
            ("_file_refs", Some("file")),
            ("_route_codes", Some("route")),
            ("_users:fts", Some("users")),
            ("_x1_y", Some("x1")),
            ("users", None),
            ("_", None),
            ("_A", None),
        ] {
            assert_eq!(first_table_word(table), word, "{table}");
        }
    }

    /// The ids of a job run keep the time part of the job id, are the same for the same label, differ for other labels
    /// and other jobs, and need a job id that is a ULID.
    #[test]
    fn the_ids_of_a_job_run_come_from_the_job_id() {
        let job = new_ulid(1_700_000_000_000, [7; 10]);
        let other = new_ulid(1_700_000_000_000, [8; 10]);
        let (first, second) = (job_ulid(&job, "w:0:0").unwrap(), job_ulid(&job, "w:0:1").unwrap());
        assert!(is_ulid(&first) && first[..10] == job[..10], "{first}");
        assert_ne!(first, second);
        assert_eq!(job_ulid(&job, "w:0:0"), Some(first.clone()));
        assert_ne!(job_ulid(&other, "w:0:0"), Some(first));
        assert_eq!(job_ulid("not a ulid", "w:0:0"), None);
    }

    /// The ULID of an `after` row has the time of its commit, is the same for the same row, and differs for another row.
    /// Mutation: the time part is not `created_at_ms` → its time part is not that of `new_ulid` at the same time.
    #[test]
    fn the_ulid_of_an_after_row_comes_from_its_id_and_its_time() {
        let (one, two) = ("0000000000000001-00000000-1d56dddb", "0000000000000001-00000001-1d56dddb");
        let ulid = after_run_ulid(one, 1_700_000_000_000);
        assert!(is_ulid(&ulid), "{ulid}");
        assert_eq!(ulid[..10], new_ulid(1_700_000_000_000, [0; 10])[..10]);
        assert_eq!(after_run_ulid(one, 1_700_000_000_000), ulid);
        assert_ne!(after_run_ulid(two, 1_700_000_000_000), ulid);
        assert!(job_ulid(&ulid, "w:0:0").is_some(), "a run makes its ids from it");
    }

    #[test]
    fn new_ulid_encodes_as_the_client_does_and_two_ids_of_one_millisecond_go_up() {
        assert_eq!(new_ulid(1_469_918_176_385, [0; 10]), "01ARYZ6S410000000000000000");
        assert_eq!(new_ulid(0, [255; 10]), "0000000000ZZZZZZZZZZZZZZZZ");
        assert_eq!(new_ulid((1 << 48) - 1, [0; 10]), "7ZZZZZZZZZ0000000000000000");
        let mut maker = UlidMaker::default();
        let mut fills = 0;
        let mut fill = |bytes: &mut [u8; 10]| {
            fills += 1;
            *bytes = [0, 0, 0, 0, 0, 0, 0, 0, 0, 255];
        };
        let first = maker.next(1_000, &mut fill);
        let second = maker.next(1_000, &mut fill);
        let third = maker.next(999, &mut fill);
        let later = maker.next(1_001, &mut fill);
        assert_eq!(fills, 2, "the random part is drawn only for a new millisecond");
        for id in [&first, &second, &third, &later] {
            assert!(is_ulid(id), "{id}");
        }
        assert!(first < second && second < third && third < later, "{first} {second} {third} {later}");
        assert_eq!(second, new_ulid(1_000, [0, 0, 0, 0, 0, 0, 0, 0, 1, 0]), "the carry goes to the byte before");
    }

    #[test]
    fn a_ulid_is_26_characters_of_crockford_base_32_in_upper_case() {
        assert!(is_ulid("01ARYZ6S41TSV4RRFFQ69G5FAV"));
        assert!(is_ulid("00000000000000000000000000"));
        assert!(is_ulid("7ZZZZZZZZZZZZZZZZZZZZZZZZZ"));
        for bad in [
            "",
            "01ARYZ6S41TSV4RRFFQ69G5FA",   // 25 characters
            "01ARYZ6S41TSV4RRFFQ69G5FAVV", // 27 characters
            "01aryz6s41tsv4rrffq69g5fav",  // lower case
            "8ZZZZZZZZZZZZZZZZZZZZZZZZZ",  // more than 128 bits
            "01ARYZ6S41TSV4RRFFQ69G5FAI",  // I
            "01ARYZ6S41TSV4RRFFQ69G5FAL",  // L
            "01ARYZ6S41TSV4RRFFQ69G5FAO",  // O
            "01ARYZ6S41TSV4RRFFQ69G5FAU",  // U
            "01ARYZ6S41TSV4RRFFQ69G5FA-",
            "01ARYZ6S41TSV4RRFFQ69G5FÄ", // 26 characters, 27 bytes
        ] {
            assert!(!is_ulid(bad), "{bad:?}");
        }
    }

    #[test]
    fn a_test_id_is_a_ulid_and_keeps_the_order_of_the_names() {
        assert_eq!(test_id("n1"), "06E31000000000000000000000");
        assert_eq!(test_id("alice"), "0616C696365000000000000000");
        for name in ["a", "n1", "alice", "abcdefghijkl"] {
            assert!(is_ulid(&test_id(name)), "{name}");
        }
        let mut names = ["n10", "n2", "n1", "alice", "bob", "a", "n"];
        names.sort_unstable();
        let ids: Vec<String> = names.iter().map(|name| test_id(name)).collect();
        let mut sorted = ids.clone();
        sorted.sort_unstable();
        assert_eq!(ids, sorted);
    }

    #[test]
    #[should_panic(expected = "at most 12 bytes")]
    fn a_test_id_refuses_a_long_name() {
        let _id = test_id("abcdefghijklm");
    }

    #[test]
    #[should_panic(expected = "1 to at most 12 bytes")]
    fn a_test_id_refuses_an_empty_name() {
        let _id = test_id("");
    }
}
