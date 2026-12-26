//! The released migration files never change. An installed database holds the checksum of each file
//! that it applied, and the start-up guard refuses a changed file, so one edit would stop every
//! installed database from starting. A new migration is a new file, and a new pin here.
use std::{collections::BTreeMap, fs, path::Path};

use sha2::{Digest, Sha256};

const CORE: [(&str, &str); 10] = [
    ("0001_users.sql", "7278373422e0b100ece70c13a1c8a6c2da50f2f9d249f9699b5f5b38b160b1d3"),
    ("0002_role.sql", "85a0b6612393a73413088a60c6ad216cd6a155d655933d97a1f64bb3279d9727"),
    ("0003_seq.sql", "902da430241e81e650cb5fa294eb1d3e174a9be67d5b69435dd52dc3c4e86a2f"),
    ("0004_users_auth.sql", "4050153bccec6dcbde3947b2737bd9897130ea32ed2db421485dc1c4505df8aa"),
    // core-groups: the core collections user_groups and group_members.
    ("0005_groups.sql", "ad8cfa49536e8b885c5a5bc0ddea4a2ee69a40ac88d09757b4118a96c9673c95"),
    // dav-1a: the core collection app_passwords.
    ("0006_app_passwords.sql", "ee3b894c3cd02bd24bae4a3ba7806b53c3b0c8f603d65d082e2660532de47f70"),
    // user-deleted-state: the column users.deleted (spec 1c, section 6a).
    ("0007_users_deleted.sql", "dd74bf08ca92ef2140873b68588e257eaeaf9d0a8ef97feb42528786f075e14d"),
    // audit-core: the core collection audit. audit-read edited it in place (ruling R-S1: the op `event`, the columns
    // `kind`, `detail` and `package`, a null `collection`, `record` and `changes`, and the (`at`, `_seq`) indexes; then,
    // in Task 3, the index (`kind`, `at`, `_seq`) of the read API, `collection` after `_seq` in the indexes of the time
    // and of the actor, `id` after `_seq` in the index of the collection, and `op` last in the indexes of the time and
    // of the collection). 0008 is not released yet, so this pin can change; a dev database that applied the old 0008
    // must be made again.
    ("0008_audit.sql", "f793b59eebfca4b874ff3be73d54d2656be382266112d61621776304b455298b"),
    // package-sessions: the column users.demo_package (the demo marker, R10).
    ("0009_users_demo_package.sql", "4c3225ecf414a263add0b392c483fb69f3ffdc0e8f1b749a51d949fb6b6ff54e"),
    // small-fixes-7: the index users(role, id), for a read of one role in pages.
    ("0010_users_role_id.sql", "bf4f80f99e0129c978344183ba5482121159b058aa0c008c4f5dd8bc46e36b95"),
];

const EXAMPLE: [(&str, &str); 5] = [
    ("0001_init.sql", "1187cd10ee56bb3d86558effd4a613543ba901293b3bd6fb5e01a5a5accc890b"),
    ("0002_seq.sql", "549bada1a6ea93ffba3c33fb4825e1cef7eea3e14e4c6beff6a9f728607fba81"),
    ("0003_authors.sql", "152c8a2f6a74eb06c73935daf69ba4b05efc9973a87bae45c571d234ec5b7ee6"),
    ("0004_search.sql", "a268a8e5647c96d8299a59dc0a9dca09a688323d58e6d9fd255b7ba66d2263c3"),
    // Plan 2 of part 3a, Task 8: the note count of an author (after 1d's search, which was released first).
    ("0005_author_note_count.sql", "81cb2374cccddc36a1256a0d79b94c60f4d8985e4020961b9fe79ee7e552bebf"),
];

fn hashes(dir: &Path) -> BTreeMap<String, String> {
    fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", dir.display()))
        .map(|entry| {
            let path = entry.unwrap().path();
            let digest = Sha256::digest(fs::read(&path).unwrap());
            let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
            (path.file_name().unwrap().to_string_lossy().into_owned(), hex)
        })
        .collect()
}

fn pinned(files: &[(&str, &str)]) -> BTreeMap<String, String> {
    files.iter().map(|(name, hash)| ((*name).to_string(), (*hash).to_string())).collect()
}

#[test]
fn the_released_migration_files_of_core_have_their_pinned_checksums() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("core/migrations");
    assert_eq!(hashes(&dir), pinned(&CORE));
}

#[test]
fn the_released_migration_files_of_the_example_have_their_pinned_checksums() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../example/packages/notes/migrations");
    assert_eq!(hashes(&dir), pinned(&EXAMPLE));
}
