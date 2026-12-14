//! Task 3 of part 1e-6: the manifest, the set id and the registry of parts.
//!
//! Test rules: no sleep, no random input (a set id has a random part: the tests check its form, never its value).

use ferrobase_backup::BackupError;
use ferrobase_backup::manifest::{Kind, Manifest, PartEntry, SetId, part_name_is_valid, seal_text};
use ferrobase_backup::parts::{BackupParts, BackupSource};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;

const HASH_A: &str = "b94d27b9934d3e08a52e52d7da7dabfac484efe37a5380ee9088f7ace2efcde9";

fn id_text() -> &'static str {
    "20251214T030000Z-scheduled-0a1b2c3d"
}

fn part(name: &str, count: Option<u64>) -> PartEntry {
    PartEntry { name: name.to_string(), bytes: 12, sha256: HASH_A.to_string(), count }
}

fn manifest() -> Manifest {
    Manifest {
        id: SetId::parse(id_text()).unwrap(),
        kind: Kind::Scheduled,
        at: 1_765_681_200_000,
        binary: "0.1.0".to_string(),
        schema_version: Some("6".to_string()),
        database_id: "0102030405060708".to_string(),
        owner: "00112233445566778899aabbccddeeff".to_string(),
        encrypted: true,
        key_check: Some("00112233445566778899aabbccddeeff".to_string()),
        parts: vec![part("db.sqlite", None), part("blobs.txt", Some(2)), part("parts/probe", None)],
        blob_bytes: 42,
    }
}

fn as_json(manifest: &Manifest) -> Value {
    serde_json::from_slice(&manifest.to_bytes()).unwrap()
}

/// M1: each member comes back, and the members are in the order of ruling 10.
#[test]
fn a_manifest_round_trips() {
    let original = manifest();
    let bytes = original.to_bytes();
    assert_eq!(Manifest::parse(&bytes).unwrap(), original);

    let text = String::from_utf8(bytes).unwrap();
    let order = [
        "\"format\"",
        "\"id\"",
        "\"kind\"",
        "\"at\"",
        "\"binary\"",
        "\"schemaVersion\"",
        "\"databaseId\"",
        "\"owner\"",
        "\"encrypted\"",
        "\"keyCheck\"",
        "\"parts\"",
        "\"blobBytes\"",
    ];
    let places: Vec<usize> = order.iter().map(|name| text.find(name).unwrap()).collect();
    assert!(places.windows(2).all(|pair| pair[0] < pair[1]), "member order: {places:?}");
    assert!(original.part("blobs.txt").is_some_and(|entry| entry.count == Some(2)));
    assert!(original.part("nothing").is_none());

    let plain = Manifest { encrypted: false, key_check: None, schema_version: None, ..manifest() };
    assert_eq!(Manifest::parse(&plain.to_bytes()).unwrap(), plain);
}

/// M2: each fault of one member is `BadManifest`; the unchanged base is accepted (the twin).
#[test]
fn each_fault_is_refused() {
    assert!(Manifest::parse(&manifest().to_bytes()).is_ok());
    // The twin of the time rows: another millisecond of the same second is accepted.
    assert!(Manifest::parse(&Manifest { at: 1_765_681_200_999, ..manifest() }.to_bytes()).is_ok());
    let parts_with = |names: Vec<String>| -> Value {
        let entries: Vec<Value> = names
            .iter()
            .map(|name| {
                let mut entry = json!({"name": name, "bytes": 1, "sha256": HASH_A});
                if name == "blobs.txt" {
                    entry["count"] = json!(0);
                }
                entry
            })
            .collect();
        Value::Array(entries)
    };
    let base_names = || vec!["db.sqlite".to_string(), "blobs.txt".to_string()];
    let with_extra = |extra: &str| {
        let mut names = base_names();
        names.push(extra.to_string());
        parts_with(names)
    };
    let many: Vec<String> = base_names().into_iter().chain((0..63).map(|n| format!("parts/p{n}"))).collect();

    let changes: Vec<(&str, &str, Option<Value>)> = vec![
        ("format 2", "format", Some(json!(2))),
        ("missing parts", "parts", None),
        ("id with a path", "id", Some(json!("../x"))),
        ("id of another kind", "id", Some(json!("20251214T030000Z-manual-0a1b2c3d"))),
        ("database id of 15 hex", "databaseId", Some(json!("010203040506070"))),
        ("database id with upper case", "databaseId", Some(json!("010203040506070A"))),
        ("owner of 16 hex", "owner", Some(json!("0102030405060708"))),
        ("owner with upper case", "owner", Some(json!("00112233445566778899AABBCCDDEEFF"))),
        ("missing owner", "owner", None),
        ("key check of 31 hex", "keyCheck", Some(json!("00112233445566778899aabbccddeef"))),
        ("a part that leaves", "parts", Some(with_extra("parts/../../secret.key"))),
        ("a part with upper case", "parts", Some(with_extra("parts/Up"))),
        ("an absolute part", "parts", Some(with_extra("/etc/passwd"))),
        ("a part with a separator", "parts", Some(with_extra("parts/a/b"))),
        ("a repeat part", "parts", Some(with_extra("db.sqlite"))),
        ("65 parts", "parts", Some(parts_with(many.into_iter().chain(["parts/last".to_string()]).collect()))),
        ("no db.sqlite", "parts", Some(parts_with(vec!["blobs.txt".to_string()]))),
        ("no blobs.txt", "parts", Some(parts_with(vec!["db.sqlite".to_string()]))),
        ("no part", "parts", Some(json!([]))),
        (
            "a hash with upper case",
            "parts",
            Some(json!([
                {"name": "db.sqlite", "bytes": 1, "sha256": HASH_A.to_uppercase()},
                {"name": "blobs.txt", "bytes": 1, "sha256": HASH_A, "count": 0},
            ])),
        ),
        (
            "a count on db.sqlite",
            "parts",
            Some(json!([
                {"name": "db.sqlite", "bytes": 1, "sha256": HASH_A, "count": 1},
                {"name": "blobs.txt", "bytes": 1, "sha256": HASH_A, "count": 0},
            ])),
        ),
        (
            "blobs.txt with no count",
            "parts",
            Some(json!([
                {"name": "db.sqlite", "bytes": 1, "sha256": HASH_A},
                {"name": "blobs.txt", "bytes": 1, "sha256": HASH_A},
            ])),
        ),
        ("a negative time", "at", Some(json!(-5))),
        ("a time of another second than the id", "at", Some(json!(1_765_681_201_000_i64))),
        ("a time of an earlier second than the id", "at", Some(json!(1_765_681_199_999_i64))),
        ("a kind that is not one", "kind", Some(json!("other"))),
        ("missing schema version", "schemaVersion", None),
        ("an id of the wrong type", "id", Some(json!(5))),
    ];
    for (what, member, value) in changes {
        let mut document = as_json(&manifest());
        let object = document.as_object_mut().unwrap();
        match value {
            Some(value) => {
                object.insert(member.to_string(), value);
            }
            None => {
                object.shift_remove(member);
            }
        }
        let bytes = serde_json::to_vec(&document).unwrap();
        assert!(matches!(Manifest::parse(&bytes), Err(BackupError::BadManifest)), "{what}");
    }

    // A key check with `encrypted` false, and none with `encrypted` true.
    let plain_with_check = Manifest { encrypted: false, ..manifest() };
    assert!(matches!(Manifest::parse(&plain_with_check.to_bytes()), Err(BackupError::BadManifest)));
    let sealed_without_check = Manifest { key_check: None, ..manifest() };
    assert!(matches!(Manifest::parse(&sealed_without_check.to_bytes()), Err(BackupError::BadManifest)));

    // An unknown member, an unknown member of a part, text that is not JSON, and a text over 64 KiB.
    let mut document = as_json(&manifest());
    document.as_object_mut().unwrap().insert("extra".to_string(), json!(1));
    assert!(matches!(Manifest::parse(&serde_json::to_vec(&document).unwrap()), Err(BackupError::BadManifest)));
    let mut document = as_json(&manifest());
    document["parts"][0].as_object_mut().unwrap().insert("extra".to_string(), json!(1));
    assert!(matches!(Manifest::parse(&serde_json::to_vec(&document).unwrap()), Err(BackupError::BadManifest)));
    assert!(matches!(Manifest::parse(b"not json"), Err(BackupError::BadManifest)));
    let mut long = manifest().to_bytes();
    long.resize(64 * 1024 + 1, b' ');
    assert!(matches!(Manifest::parse(&long), Err(BackupError::BadManifest)));
}

#[test]
fn part_names_and_seals() {
    for good in ["db.sqlite", "blobs.txt", "parts/yjs", "parts/a-b_c9", "parts/a"] {
        assert!(part_name_is_valid(good), "{good}");
    }
    let long = format!("parts/a{}", "b".repeat(32));
    for bad in ["", "manifest.json", "seal", "parts/", "parts/Up", "parts/9a", "parts/a/b", "parts/..", "/etc/passwd", "parts/a.b", &long] {
        assert!(!part_name_is_valid(bad), "{bad}");
    }
    let one = seal_text(b"abc");
    assert_eq!(one, "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad\n");
    assert_ne!(one, seal_text(b"abd"));
}

/// M3: the form of a set id.
#[test]
fn set_ids() {
    let first = SetId::new(1_765_681_200_000, Kind::Scheduled).unwrap();
    let second = SetId::new(1_765_681_200_000, Kind::Scheduled).unwrap();
    let prefix = "20251214T030000Z-scheduled-";
    assert!(first.as_str().starts_with(prefix), "{}", first.as_str());
    let tail = &first.as_str()[prefix.len()..];
    assert_eq!(tail.len(), 8);
    assert!(tail.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)));
    assert_ne!(first, second);
    assert_eq!(first.kind(), Kind::Scheduled);
    assert_eq!(SetId::parse(first.as_str()), Some(first.clone()));
    assert_eq!(SetId::new(0, Kind::PreMigration).unwrap().kind(), Kind::PreMigration);
    assert!(SetId::new(0, Kind::Manual).unwrap().as_str().starts_with("19700101T000000Z-manual-"));
    assert!(SetId::new(-1, Kind::Manual).is_err());

    for bad in [
        "20251214T030000Z-other-00000000",
        "x",
        "",
        "20251214T030000Z-scheduled-0000000",
        "20251214T030000Z-scheduled-000000000",
        "20251214T030000Z-scheduled-0000000G",
        "20251214T030000Z-scheduled-0000000A",
        "20251214T030000Z-scheduled-/0000000",
        "20251214T030000Z-scheduled-00000000/x",
        "../20251214T030000Z-scheduled-00000000",
        "20251214T0300Z-scheduled-00000000",
        "2025121AT030000Z-scheduled-00000000",
        "20251214T030000Z-scheduled-00000000\n",
    ] {
        assert!(SetId::parse(bad).is_none(), "{bad:?}");
    }
}

struct Probe(&'static str);

impl BackupSource for Probe {
    fn place(&self) -> &Path {
        Path::new(self.0)
    }

    fn snapshot(&self, _out: &mut std::fs::File) -> std::io::Result<()> {
        Ok(())
    }
}

fn probe(place: &'static str) -> Arc<dyn BackupSource> {
    Arc::new(Probe(place))
}

/// M4: a part name or a place that leaves its place is refused.
#[test]
fn part_registration() {
    let mut parts = BackupParts::default();
    assert!(parts.is_empty());
    parts.register("yjs", probe("yjs/store.bin")).unwrap();
    assert!(!parts.is_empty());
    assert_eq!(parts.iter().map(|(name, _)| name).collect::<Vec<_>>(), vec!["yjs"]);

    let too_long = "x".repeat(33);
    for name in ["Yjs", "a/b", "", "9a", "a.b", too_long.as_str()] {
        assert!(matches!(parts.register(name, probe("ok/place")), Err(BackupError::BadName)), "{name:?}");
    }
    let long_ok = "x".repeat(32);
    let long_place: &'static str = Box::leak(format!("{long_ok}/long").into_boxed_str());
    parts.register(&long_ok, probe(long_place)).unwrap();

    // Allow list: the first segment of the place is the part name, or the name and a dot and an extension, in
    // lower case. Each other place is refused, so these probes (and the reserved places) cannot be named.
    for (name, place) in [
        ("other", "../x"),
        ("other", "other/../x"),
        ("other", "/abs"),
        ("other", "elsewhere/x"),
        ("other", "other2/x"),
        ("other", "OTHER/x"),
        ("other", "other/X"),
        ("db", "db/x"),
        ("db", "DB/x"),
        ("db", "db"),
        ("files", "files/x"),
        ("files", "Files/x"),
        ("lock", "lock"),
        ("lock", "Lock"),
        ("secret", "secret.key"),
        ("secret", "SECRET.KEY"),
        ("secret", "secret.key.new"),
        ("secret", "secret.key.to-env"),
        ("ferrobase", "ferrobase.toml"),
        ("captured-mail", "captured-mail.jsonl"),
        ("env", ".env"),
        ("env", ".ENV"),
        ("other", ".env"),
        ("build", "build/x"),
        ("cache", "cache/x"),
        ("backups", "backups/x"),
        ("restore", "restore/x"),
        ("replaced", "replaced/x"),
        ("update", "update/x"),
        ("ota", "ota/x"),
        ("reloads", "reloads/x"),
        ("native", "native/x"),
        ("hermes", "hermes/x"),
        ("data", "data.sqlite"),
        ("other", ""),
        ("other", "."),
        ("other", "other/./b"),
        ("other", "other//b"),
        ("other", "other/a b"),
        ("other", "other/\u{e9}"),
    ] {
        assert!(matches!(parts.register(name, probe(place)), Err(BackupError::BadName)), "{name} {place:?}");
    }
    parts.register("other", probe("other.bin")).unwrap();
    parts.register("third", probe("third/a/b.bin")).unwrap();
    assert!(matches!(parts.register("yjs", probe("yjs/second.bin")), Err(BackupError::BadName)));
    // The names stay in order, and the refused ones were not kept.
    parts.register("abc", probe("abc.bin")).unwrap();
    let names: Vec<&str> = parts.iter().map(|(name, _)| name).collect();
    assert_eq!(names, vec!["abc", "other", "third", "xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx", "yjs"]);
}
