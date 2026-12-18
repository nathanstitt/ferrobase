//! The comparison of native module lists (plan 4e, Task 10, ruling 15).

use ferrobase_packages::native::added_native_modules;

fn names(list: &[&str]) -> Vec<String> {
    list.iter().map(ToString::to_string).collect()
}

/// N0.
#[test]
fn added_modules() {
    assert_eq!(added_native_modules(&names(&["a", "b"]), &names(&["b", "c", "c", "a"])), names(&["c"]));
    assert_eq!(added_native_modules(&names(&["a", "b"]), &names(&["b", "a"])), Vec::<String>::new());
    assert_eq!(added_native_modules(&[], &names(&["z", "m", "z", "a"])), names(&["a", "m", "z"]));
    assert_eq!(added_native_modules(&names(&["a"]), &[]), Vec::<String>::new());
}
