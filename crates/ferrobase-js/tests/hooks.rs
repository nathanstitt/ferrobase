use std::time::{Duration, Instant};

use ferrobase_data::{HookError, Hooks, Row, Scalar};
use ferrobase_js::HookRuntime;

const BUNDLE: &str = r#"
globalThis.__ferrobaseHooks = {
    notes: {
        beforeCreate(row) {
            const title = row.title.trim()
            if (!title) throw new Error('A note needs a title')
            return { ...row, title }
        },
        beforeUpdate(row, old) {
            return { ...row, title: row.title + ' (was ' + old.title + ')' }
        },
    },
    loops: {
        beforeCreate(row) {
            for (;;) {}
        },
    },
    broken: {
        beforeCreate(row) {
            return 5
        },
    },
}
"#;

fn row(title: &str) -> Row {
    [
        ("id".to_string(), Scalar::Text("n1".into())),
        ("title".to_string(), Scalar::Text(title.into())),
        ("private".to_string(), Scalar::Bool(true)),
        ("count".to_string(), Scalar::Int(3)),
        ("score".to_string(), Scalar::Real(1.5)),
        ("nothing".to_string(), Scalar::Null),
    ]
    .into()
}

fn runtime() -> HookRuntime {
    HookRuntime::new(BUNDLE, Duration::from_millis(100)).unwrap()
}

#[test]
fn a_hook_changes_the_row_and_each_value_type_survives() {
    let result = runtime().before_create("notes", row("  hello  ")).unwrap();
    assert_eq!(result["title"], Scalar::Text("hello".into()));
    assert_eq!(result["private"], Scalar::Bool(true));
    assert_eq!(result["count"], Scalar::Int(3));
    assert_eq!(result["score"], Scalar::Real(1.5));
    assert_eq!(result["nothing"], Scalar::Null);
}

#[test]
fn a_thrown_error_rejects_with_its_message() {
    let error = runtime().before_create("notes", row("   ")).unwrap_err();
    assert!(matches!(error, HookError::Rejected(message) if message == "A note needs a title"));
}

#[test]
fn before_update_gets_the_new_and_the_old_row() {
    let result = runtime().before_update("notes", row("new"), &row("old")).unwrap();
    assert_eq!(result["title"], Scalar::Text("new (was old)".into()));
}

#[test]
fn a_collection_with_no_hook_returns_the_row_unchanged() {
    assert_eq!(runtime().before_create("other", row("x")).unwrap(), row("x"));
}

/// Review Focus 2.
#[test]
fn an_endless_hook_stops_at_the_time_limit_and_the_runtime_still_works() {
    let mut runtime = runtime();
    let started = Instant::now();
    let error = runtime.before_create("loops", row("x")).unwrap_err();
    assert!(matches!(error, HookError::Timeout));
    assert!(started.elapsed() < Duration::from_millis(1000), "{:?}", started.elapsed());
    assert_eq!(runtime.before_create("notes", row(" ok ")).unwrap()["title"], Scalar::Text("ok".into()));
}

#[test]
fn a_hook_that_returns_a_non_object_is_rejected_with_a_clear_message() {
    let error = runtime().before_create("broken", row("x")).unwrap_err();
    assert!(matches!(error, HookError::Rejected(message) if message.contains("must return the row")));
}

#[test]
fn a_bundle_with_a_syntax_error_fails_at_load() {
    assert!(HookRuntime::new("this is not javascript", Duration::from_millis(100)).is_err());
}

#[test]
#[ignore]
fn empty_hook_cost() {
    let mut runtime = runtime();
    let started = Instant::now();
    for _ in 0..10_000 {
        runtime.before_create("other", row("x")).unwrap();
    }
    println!("mean empty hook call: {:?}", started.elapsed() / 10_000);
}

#[test]
fn a_bundle_that_loops_at_load_stops_at_the_time_limit() {
    assert!(HookRuntime::new("for (;;) {}", Duration::from_millis(100)).is_err());
}

#[test]
fn a_whole_real_survives_a_collection_with_no_hook_but_not_a_hook() {
    let mut runtime = runtime();
    let mut input = row("x");
    input.insert("score".into(), Scalar::Real(2.0));
    assert_eq!(runtime.before_create("other", input.clone()).unwrap()["score"], Scalar::Real(2.0));
    // JavaScript has one number type: JSON.stringify writes 2.0 as 2.
    assert_eq!(runtime.before_create("notes", input).unwrap()["score"], Scalar::Int(2));
}
