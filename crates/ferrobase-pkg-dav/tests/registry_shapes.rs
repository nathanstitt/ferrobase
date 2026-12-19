//! The JSON shape checks of the four registries (plan dav-2, Task 3; spec 9.2 to 9.5). Each fixture is one file in
//! `tests/fixtures/entries/`.
//!
//! Test rules: no sleep, no poll, no time bound, no random input.
use ferrobase_js::{RegistryDecl, ValueFault};
use ferrobase_pkg_dav::{ADDRESSBOOKS, CALENDARS, FILES, HOOKS};
use serde_json::{Value, json};

fn fixture(name: &str) -> Value {
    let path = format!("{}/tests/fixtures/entries/{name}.json", env!("CARGO_MANIFEST_DIR"));
    let text = std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{path}: {error}"));
    serde_json::from_str(&text).unwrap_or_else(|error| panic!("{path}: {error}"))
}

fn check(registry: &RegistryDecl, name: &str) -> Result<(), ValueFault> {
    (registry.check)(&fixture(name))
}

/// One change of an example: the value at `pointer` is removed (`bad` is `None`) or replaced.
struct Case {
    registry: &'static RegistryDecl,
    example: &'static str,
    pointer: &'static str,
    bad: Option<Value>,
    path: &'static str,
    /// The value that makes the case pass; `None` keeps the example as it is (the twin of a removal).
    twin: Option<Value>,
}

fn case(
    registry: &'static RegistryDecl,
    example: &'static str,
    pointer: &'static str,
    bad: Option<Value>,
    path: &'static str,
    twin: Option<Value>,
) -> Case {
    Case { registry, example, pointer, bad, path, twin }
}

/// The example with the value at `pointer` replaced by `put`, or removed for `None`.
fn edited(example: &str, pointer: &str, put: Option<&Value>) -> Value {
    let mut value = fixture(example);
    let (parent, key) = pointer.rsplit_once('/').expect("a pointer with a key");
    let holder = value.pointer_mut(parent).and_then(Value::as_object_mut).expect(pointer);
    match put {
        Some(new) => holder.insert(key.to_string(), new.clone()),
        None => holder.remove(key),
    };
    value
}

/// R3: a required key that is missing, a part that is not an object, and each other refusal of a check are refused with the
/// path of the key; the twin of each (the example, or the same key with a good value) passes.
#[test]
fn each_edit_of_an_example_is_refused_with_its_key() {
    let long_reason = "a".repeat(201);
    let cases = vec![
        // A required key is missing.
        case(&CALENDARS, "calendar-example", "/name", None, "$.name", None),
        case(&CALENDARS, "calendar-example", "/parent", None, "$.parent", None),
        case(&CALENDARS, "calendar-example", "/parent/collection", None, "$.parent.collection", None),
        case(&CALENDARS, "calendar-example", "/parent/owner", None, "$.parent.owner", None),
        case(&CALENDARS, "calendar-example", "/objects", None, "$.objects", None),
        case(&CALENDARS, "calendar-example", "/objects/raw", None, "$.objects.raw", None),
        case(&CALENDARS, "calendar-example", "/objects/mark", None, "$.objects.mark", None),
        case(&CALENDARS, "calendar-example", "/objects/href", None, "$.objects.href", None),
        case(&CALENDARS, "calendar-example", "/objects/index", None, "$.objects.index", None),
        case(&CALENDARS, "calendar-example", "/objects/index/uid", None, "$.objects.index.uid", None),
        case(&CALENDARS, "calendar-example", "/objects/index/component", None, "$.objects.index.component", None),
        case(&CALENDARS, "calendar-example", "/objects/index/start", None, "$.objects.index.start", None),
        case(&CALENDARS, "calendar-example", "/objects/index/end", None, "$.objects.index.end", None),
        case(&CALENDARS, "calendar-example", "/objects/index/allDay", None, "$.objects.index.allDay", None),
        case(&CALENDARS, "calendar-example", "/objects/index/recurrenceEnd", None, "$.objects.index.recurrenceEnd", None),
        case(&CALENDARS, "calendar-example", "/components", None, "$.components", None),
        case(&CALENDARS, "calendar-example", "/parent/members/user", None, "$.parent.members.user", None),
        case(&ADDRESSBOOKS, "addressbook-example", "/objects/index/uid", None, "$.objects.index.uid", None),
        case(&ADDRESSBOOKS, "addressbook-example", "/parent/owner", None, "$.parent.owner", None),
        case(&FILES, "files-example", "/name", None, "$.name", None),
        case(&FILES, "files-example", "/items", None, "$.items", None),
        case(&FILES, "files-example", "/items/parent", None, "$.items.parent", None),
        case(&FILES, "files-example", "/items/file", None, "$.items.file", None),
        case(&FILES, "files-example", "/items/owner", None, "$.items.owner", None),
        case(&HOOKS, "hook-ok", "/ok", None, "$.ok", None),
        case(&HOOKS, "hook-refuse", "/refuse/status", None, "$.refuse.status", None),
        case(&HOOKS, "hook-refuse", "/refuse/reason", None, "$.refuse.reason", None),
        // A part is not an object, a list or a text.
        case(&CALENDARS, "calendar-example", "/parent", Some(json!("x")), "$.parent", None),
        case(&CALENDARS, "calendar-example", "/objects/index", Some(json!([])), "$.objects.index", None),
        case(&CALENDARS, "calendar-example", "/aliases", Some(json!("/calendar")), "$.aliases", None),
        case(&CALENDARS, "calendar-example", "/name", Some(json!(7)), "$.name", None),
        case(&HOOKS, "hook-ok-set-index", "/set", Some(json!("x")), "$.set", None),
        case(&HOOKS, "hook-ok-set-index", "/index", Some(json!([])), "$.index", None),
        // Each other refusal, with a good value for the twin.
        case(&CALENDARS, "calendar-example", "/name", Some(json!("outbox")), "$.name", Some(json!("outbox2"))),
        case(&CALENDARS, "calendar-example", "/name", Some(json!("a".repeat(33))), "$.name", Some(json!("a".repeat(32)))),
        case(&CALENDARS, "calendar-example", "/name", Some(json!("")), "$.name", Some(json!("a"))),
        case(&CALENDARS, "calendar-example", "/name", Some(json!("1a")), "$.name", Some(json!("a1"))),
        case(&CALENDARS, "calendar-example", "/name", Some(json!("a_b")), "$.name", Some(json!("a-b"))),
        case(
            &CALENDARS,
            "calendar-example",
            "/aliases",
            Some(json!(["/aa", "/bb", "/cc", "/dd", "/ee"])),
            "$.aliases",
            Some(json!(["/aa", "/bb", "/cc", "/dd"])),
        ),
        case(&CALENDARS, "calendar-example", "/aliases", Some(json!(["/a"])), "$.aliases[0]", Some(json!(["/ab"]))),
        case(&CALENDARS, "calendar-example", "/aliases", Some(json!(["/ab", "cc"])), "$.aliases[1]", Some(json!(["/ab", "/cc"]))),
        case(
            &CALENDARS,
            "calendar-example",
            "/aliases",
            Some(json!([format!("/{}", "a".repeat(33))])),
            "$.aliases[0]",
            Some(json!([format!("/{}", "a".repeat(32))])),
        ),
        case(&CALENDARS, "calendar-example", "/aliases", Some(json!(["/Ab"])), "$.aliases[0]", Some(json!(["/ab"]))),
        case(&CALENDARS, "calendar-example", "/components", Some(json!([])), "$.components", Some(json!(["VTODO"]))),
        case(&CALENDARS, "calendar-example", "/components", Some(json!(["VEVENT", "VJOURNAL"])), "$.components", Some(json!(["VEVENT"]))),
        case(&CALENDARS, "calendar-example", "/schedulingDefault", Some(json!("yes")), "$.schedulingDefault", Some(json!(false))),
        case(&CALENDARS, "calendar-example", "/objects/raw", Some(json!("")), "$.objects.raw", Some(json!("ics"))),
        case(&CALENDARS, "calendar-example", "/objects/raw", Some(json!(7)), "$.objects.raw", Some(json!("ics"))),
        case(&CALENDARS, "calendar-example", "/objects/collection", Some(json!("a/b/c")), "$.objects.collection", Some(json!("a/b"))),
        case(&CALENDARS, "calendar-example", "/objects/collection", Some(json!("users")), "$.objects.collection", Some(json!("x/users"))),
        case(&ADDRESSBOOKS, "addressbook-example", "/versions", Some(json!([])), "$.versions", Some(json!(["4.0"]))),
        case(&ADDRESSBOOKS, "addressbook-example", "/parent/color", Some(json!("color")), "$.parent.color", None),
        case(&FILES, "files-example", "/items/members/extra", Some(json!("x")), "$.items.members.extra", None),
        // A files entry has aliases too (spec 10.3 and 22: the alias `/drive`).
        case(&FILES, "files-example", "/aliases", Some(json!(["/dav"])), "$.aliases[0]", Some(json!(["/drive"]))),
        case(&HOOKS, "hook-ok", "/ok", Some(json!(false)), "$.ok", Some(json!(true))),
        case(&HOOKS, "hook-ok", "/ok", Some(json!("true")), "$.ok", Some(json!(true))),
        case(&HOOKS, "hook-ok", "/extra", Some(json!(1)), "$.extra", None),
        case(&HOOKS, "hook-refuse", "/refuse/reason", Some(json!("")), "$.refuse.reason", Some(json!("x"))),
        case(&HOOKS, "hook-refuse", "/refuse/reason", Some(json!(long_reason)), "$.refuse.reason", Some(json!("a".repeat(200)))),
        case(&HOOKS, "hook-refuse", "/refuse/status", Some(json!("403")), "$.refuse.status", Some(json!(507))),
        case(&HOOKS, "hook-refuse", "/refuse/extra", Some(json!(1)), "$.refuse.extra", None),
        case(&HOOKS, "hook-refuse", "/ok", Some(json!(true)), "$.ok", None),
    ];
    for case in cases {
        let bad = edited(case.example, case.pointer, case.bad.as_ref());
        let fault = (case.registry.check)(&bad).expect_err(case.pointer);
        assert_eq!(fault.path, case.path, "the key of {} at {}: {}", case.example, case.pointer, fault.why);
        let twin = match &case.twin {
            Some(put) => edited(case.example, case.pointer, Some(put)),
            None => fixture(case.example),
        };
        assert_eq!((case.registry.check)(&twin), Ok(()), "the twin of {} at {}", case.example, case.pointer);
    }
}

/// A value that is not an object is refused at the root.
#[test]
fn a_value_that_is_not_an_object_is_refused_at_the_root() {
    for registry in [&CALENDARS, &ADDRESSBOOKS, &FILES, &HOOKS] {
        for value in [json!([]), json!("x"), json!(null), json!(1)] {
            let fault = (registry.check)(&value).expect_err(registry.name);
            assert_eq!(fault.path, "$", "{}: {}", registry.name, fault.why);
        }
    }
}

/// R1: the examples of spec 9.2 to 9.5 pass (one object for each entry, ruling 5), and the results of a hook.
#[test]
fn the_spec_examples_pass() {
    assert_eq!(check(&CALENDARS, "calendar-example"), Ok(()));
    assert_eq!(check(&ADDRESSBOOKS, "addressbook-example"), Ok(()));
    assert_eq!(check(&FILES, "files-example"), Ok(()));
    assert_eq!(check(&HOOKS, "hook-ok"), Ok(()));
    assert_eq!(check(&HOOKS, "hook-ok-set-index"), Ok(()));
    assert_eq!(check(&HOOKS, "hook-refuse"), Ok(()));
}

/// R2: each wrong shape is refused with the path of its key, and its twin (one change) passes.
#[test]
fn each_bad_shape_is_refused_with_its_key() {
    let cases: [(&RegistryDecl, &str, &str); 10] = [
        (&CALENDARS, "name-upper", "$.name"),
        (&CALENDARS, "name-inbox", "$.name"),
        (&CALENDARS, "collection-no-slash", "$.parent.collection"),
        (&CALENDARS, "components-journal", "$.components"),
        (&ADDRESSBOOKS, "versions-old", "$.versions"),
        (&CALENDARS, "alias-dav", "$.aliases[0]"),
        (&CALENDARS, "alias-two-segments", "$.aliases[0]"),
        (&CALENDARS, "unknown-key", "$.extra"),
        (&CALENDARS, "field-long", "$.objects.raw"),
        (&HOOKS, "hook-status", "$.refuse.status"),
    ];
    for (registry, case, path) in cases {
        let fault = check(registry, &format!("bad-{case}")).expect_err(case);
        assert_eq!(fault.path, path, "the key of {case}: {}", fault.why);
        assert_eq!(check(registry, &format!("twin-{case}")), Ok(()), "the twin of {case}");
    }
}
