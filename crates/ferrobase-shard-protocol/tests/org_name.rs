//! N1: the org name rule of the shard (plan 9-2, ruling 24).

use ferrobase_shard_protocol::{MAX_ORG_NAME, is_org_name};

#[test]
fn n1_is_org_name_takes_a_dns_label_of_lower_case_letters_digits_and_hyphens() {
    let longest = "a".repeat(MAX_ORG_NAME);
    for text in ["a", "a-1", "0", "9a", "a-", "a--b", longest.as_str()] {
        assert!(is_org_name(text), "{text:?} must be an org name");
    }
}

#[test]
fn n1_is_org_name_refuses_each_other_text() {
    let too_long = "a".repeat(MAX_ORG_NAME + 1);
    for text in ["", "-a", "-", "A", "aB", "a_b", "_a", "a.b", "a b", "é", too_long.as_str()] {
        assert!(!is_org_name(text), "{text:?} must not be an org name");
    }
}

#[test]
fn n1_max_org_name_is_63() {
    assert_eq!(MAX_ORG_NAME, 63);
}
