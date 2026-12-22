//! The schema version: a hash of what decides the shape and the rules of the data. A client that holds
//! data of another schema version must not take a delta from this server (see the session fingerprint
//! in `ferrobase_sync::server`).
use sha2::{Digest, Sha256};

/// The text that starts the input of the hash; a change of the input's layout is a new tag.
const TAG: &[u8] = b"ferrobase-schema-1";

/// A length as 8 bytes, big endian.
fn length(count: usize) -> [u8; 8] {
    u64::try_from(count).unwrap_or(u64::MAX).to_be_bytes()
}

fn text(hash: &mut Sha256, value: &str) {
    hash.update(length(value.len()));
    hash.update(value.as_bytes());
}

/// The schema version: the first 16 bytes, as 32 lower-case hex characters, of SHA-256 over
/// the tag `"ferrobase-schema-1"`; then the count of `compiled` entries and each entry `(package, compiled
/// schema JSON)` in package-name order (the built-in `ferrobase` is one of them); then the count of `ledger` rows and each row
/// `(package, file name, checksum)` in order of package and file name. Each text is hashed as its length
/// (8 bytes, big endian) and its UTF-8 bytes, so that no two inputs make one byte string. The order of
/// the arguments does not matter: they are sorted first.
///
/// A change of a rule (rules are not in the database) changes a compiled schema; a migration, also one
/// that changes data only, adds a ledger row. Both give a new version.
#[must_use]
pub fn schema_version(compiled: &[(String, String)], ledger: &[(String, String, String)]) -> String {
    let mut compiled: Vec<&(String, String)> = compiled.iter().collect();
    compiled.sort();
    let mut ledger: Vec<&(String, String, String)> = ledger.iter().collect();
    ledger.sort();
    let mut hash = Sha256::new();
    hash.update(TAG);
    hash.update(length(compiled.len()));
    for (package, json) in compiled {
        text(&mut hash, package);
        text(&mut hash, json);
    }
    hash.update(length(ledger.len()));
    for (package, file, checksum) in ledger {
        text(&mut hash, package);
        text(&mut hash, file);
        text(&mut hash, checksum);
    }
    hash.finalize().iter().take(16).fold(String::with_capacity(32), |mut out, byte| {
        out.push_str(&format!("{byte:02x}"));
        out
    })
}

#[cfg(test)]
mod tests {
    use super::schema_version;

    fn compiled() -> Vec<(String, String)> {
        vec![("core".into(), r#"{"a":1}"#.into()), ("notes".into(), r#"{"b":2}"#.into())]
    }

    fn ledger() -> Vec<(String, String, String)> {
        vec![
            ("core".into(), "0001_users.sql".into(), "aa".into()),
            ("core".into(), "0002_role.sql".into(), "bb".into()),
            ("notes".into(), "0001_init.sql".into(), "cc".into()),
        ]
    }

    #[test]
    fn the_same_inputs_give_the_same_32_hex_characters() {
        let version = schema_version(&compiled(), &ledger());
        assert_eq!(version.len(), 32);
        assert!(version.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)), "{version}");
        assert_eq!(version, schema_version(&compiled(), &ledger()));
    }

    #[test]
    fn the_order_of_the_inputs_does_not_matter() {
        let (mut compiled, mut ledger) = (compiled(), ledger());
        let expected = schema_version(&compiled, &ledger);
        compiled.reverse();
        ledger.reverse();
        assert_eq!(schema_version(&compiled, &ledger), expected);
    }

    #[test]
    fn a_hash_of_a_known_input_is_fixed() {
        // Guards the layout: a change of the encoding changes every session of every client. The value
        // comes from an independent computation of the layout in the doc comment (Python's hashlib).
        assert_eq!(schema_version(&compiled(), &ledger()), "2783c55293cdd72da608eb8d05ddb307");
    }

    #[test]
    fn one_byte_of_a_compiled_schema_changes_it() {
        let base = schema_version(&compiled(), &ledger());
        let mut changed = compiled();
        changed[1].1 = r#"{"b":3}"#.into();
        assert_ne!(schema_version(&changed, &ledger()), base);
        let mut renamed = compiled();
        renamed[1].0 = "notez".into();
        assert_ne!(schema_version(&renamed, &ledger()), base);
        assert_ne!(schema_version(&compiled()[..1], &ledger()), base);
    }

    #[test]
    fn one_ledger_row_changes_it() {
        let base = schema_version(&compiled(), &ledger());
        let mut more = ledger();
        more.push(("notes".into(), "0002_seq.sql".into(), "dd".into()));
        assert_ne!(schema_version(&compiled(), &more), base);
        let mut checksum = ledger();
        checksum[0].2 = "ab".into();
        assert_ne!(schema_version(&compiled(), &checksum), base);
        assert_ne!(schema_version(&compiled(), &ledger()[..2]), base);
    }

    #[test]
    fn a_text_cannot_move_across_a_boundary() {
        let a = schema_version(&[("ab".into(), "c".into())], &[]);
        let b = schema_version(&[("a".into(), "bc".into())], &[]);
        assert_ne!(a, b);
    }
}
