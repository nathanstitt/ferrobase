//! The sync token of spec 17.1 and its check of spec 17.2 (plan dav-2, Task 11, B7: the horizon case of Y3 is a test of
//! the pure check, because the binary of the DAV tests has no route that moves the clock of the trim).

use ferrobase_pkg_dav::sync::SyncToken;

fn token(seq: u64) -> SyncToken {
    SyncToken { database: 7, entry: "drive".to_string(), scope: "01JABCDEFGHJKMNPQRSTVWXYZ9".to_string(), seq }
}

/// The form of spec 17.1 parses back; each other form is `None`.
#[test]
fn the_token_parses_back() {
    let text = token(42).to_uri();
    assert_eq!(text, "urn:ferrobase:dav:sync:7:drive:01JABCDEFGHJKMNPQRSTVWXYZ9:42");
    assert_eq!(SyncToken::parse(&text), Some(token(42)));
    let named = SyncToken { entry: "a:b".to_string(), ..token(3) };
    assert_eq!(SyncToken::parse(&named.to_uri()), Some(named), "an entry name with a colon");
    for bad in [
        "",
        "urn:ferrobase:dav:sync:",
        "urn:ferrobase:dav:sync:7:drive:01JABCDEFGHJKMNPQRSTVWXYZ9",
        "urn:ferrobase:dav:sync:x:drive:01JABCDEFGHJKMNPQRSTVWXYZ9:42",
        "urn:ferrobase:dav:sync:7:drive:01JABCDEFGHJKMNPQRSTVWXYZ9:-1",
        "urn:ferrobase:dav:sync:7::01JABCDEFGHJKMNPQRSTVWXYZ9:42",
        "urn:ferrobase:dav:sync:7:drive::42",
        "urn:other:7:drive:01JABCDEFGHJKMNPQRSTVWXYZ9:42",
        "http://example.test/sync/42",
    ] {
        assert_eq!(SyncToken::parse(bad), None, "{bad}");
    }
}

/// The check of spec 17.2 (fix round 1, I1): the same database, entry and scope, and a `seq` at or above the horizon.
/// The horizon is the highest number whose history can be missing: each departure above it is kept, so a token at the
/// horizon misses nothing. A token below it is refused, and so is each token when the watch has no horizon (no live
/// watch: no departure is written).
#[test]
fn the_check_needs_the_same_scope_at_or_above_the_horizon() {
    let scope = "01JABCDEFGHJKMNPQRSTVWXYZ9";
    assert!(token(42).valid_for(7, "drive", scope, Some(41)));
    assert!(token(42).valid_for(7, "drive", scope, Some(42)), "at the horizon");
    assert!(!token(42).valid_for(7, "drive", scope, Some(43)), "below the horizon");
    assert!(!token(42).valid_for(7, "drive", scope, None), "no live watch");
    assert!(!token(42).valid_for(8, "drive", scope, Some(1)), "another database");
    assert!(!token(42).valid_for(7, "photos", scope, Some(1)), "another entry");
    assert!(!token(42).valid_for(7, "drive", "01JABCDEFGHJKMNPQRSTVWXYZ8", Some(1)), "another scope");
}
