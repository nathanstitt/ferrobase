//! The rule of `login` for the old token when the login stops after the new token was made (plan remote-cli-1, Task 8,
//! fix round 1, I1): an old token that `login` made is revoked when its local copy can be gone, because no later
//! `logout` can reach it.

use ferrobase_remote::commands::login::{PutEnd, old_copy_lost};

/// K13. The put of the same key: a refused put keeps the old copy; a stored put (and then a failed save of the
/// contexts file) replaced it; a put with no known end can have replaced it. A put of another key leaves the old copy
/// unless the login deleted it.
#[test]
fn the_old_copy_is_lost_when_the_put_can_have_replaced_it() {
    let cases = [
        (true, false, PutEnd::Refused, false),
        (true, false, PutEnd::Stored, true),
        (true, false, PutEnd::Unknown, true),
        (false, false, PutEnd::Refused, false),
        (false, false, PutEnd::Stored, false),
        (false, false, PutEnd::Unknown, false),
        (false, true, PutEnd::Refused, true),
        (false, true, PutEnd::Stored, true),
        (false, true, PutEnd::Unknown, true),
    ];
    for (same_key, old_deleted, put, lost) in cases {
        assert_eq!(old_copy_lost(same_key, old_deleted, put), lost, "same key {same_key}, old deleted {old_deleted}, put {put:?}");
    }
}
