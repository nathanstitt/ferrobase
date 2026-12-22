//! Task 1 of part 1e-3: the sandbox of the mail templates (tests T1 to T10).

use std::path::{Path, PathBuf};

use ferrobase_mail::templates::{Fixed, MAX_TEMPLATE_BYTES, RenderFault, Rendered, TemplateError, Templates};
use serde_json::json;

/// A temporary app with a `mail/` directory that holds `files`. The `TempDir` keeps the files alive.
fn app(files: &[(&str, &str)]) -> (tempfile::TempDir, PathBuf) {
    let root = ferrobase_testlog::private_tempdir();
    let dir = root.path().join("mail");
    std::fs::create_dir(&dir).unwrap();
    for (name, text) in files {
        std::fs::write(dir.join(name), text).unwrap();
    }
    (root, dir)
}

fn load(files: &[(&str, &str)]) -> Result<Templates, TemplateError> {
    let (_root, dir) = app(files);
    Templates::load(Some(&dir), &[])
}

/// The text of `welcome.txt` with a fixed subject.
fn welcome(body: &str) -> String {
    format!("Subject: s\n\n{body}")
}

fn render_body(body: &str, values: &serde_json::Value) -> Result<Rendered, TemplateError> {
    let templates = load(&[("welcome.txt", &welcome(body))]).unwrap();
    templates.render("welcome", values)
}

fn fault_of(result: Result<Rendered, TemplateError>) -> RenderFault {
    match result {
        Err(TemplateError::Render { fault, .. }) => fault,
        other => panic!("expected a render fault, got {other:?}"),
    }
}

fn file_error_ends_with(error: TemplateError, file: &str) {
    match error {
        TemplateError::File { path, .. } => assert!(path.ends_with(file), "{} does not end with {file}", path.display()),
        other => panic!("expected a file error, got {other:?}"),
    }
}

#[test]
fn t1_text_and_subject() {
    let templates = load(&[("welcome.txt", "Subject: Hi {{ name }}\n\nHello {{ name }}")]).unwrap();
    let rendered = templates.render("welcome", &json!({"name": "Ann"})).unwrap();
    assert_eq!(rendered, Rendered { subject: "Hi Ann".into(), text: "Hello Ann".into(), html: None });
    assert!(templates.has("welcome"));
    assert!(!templates.is_fixed("welcome"));
    assert!(!templates.has("other"));
}

#[test]
fn t2_html_is_escaped_and_text_is_not() {
    let templates = load(&[("welcome.txt", "Subject: Hi\n\nHello {{ name }}"), ("welcome.html", "<p>{{ name }}</p>")]).unwrap();
    let rendered = templates.render("welcome", &json!({"name": "<b>&"})).unwrap();
    assert_eq!(rendered.html.as_deref(), Some("<p>&lt;b&gt;&amp;</p>"));
    assert_eq!(rendered.text, "Hello <b>&");
}

#[test]
fn t3_no_include_extends_import_block_or_macro() {
    let bodies =
        ["{% include 'x' %}", "{% extends 'x' %}", "{% import 'x' as y %}", "{% block b %}{% endblock %}", "{% macro m() %}{% endmacro %}"];
    for body in bodies {
        match load(&[("welcome.txt", &welcome(body))]) {
            Err(TemplateError::Syntax { name, .. }) => assert_eq!(name, "welcome.txt", "{body}"),
            other => panic!("{body}: expected a syntax error, got {other:?}"),
        }
    }
    // The twin: a plain template loads.
    assert!(load(&[("welcome.txt", &welcome("plain"))]).is_ok());
}

#[test]
fn t4_fuel_stops_a_loop() {
    let looped = render_body("{% for i in range(100000) %}{% for j in range(100000) %}x{% endfor %}{% endfor %}", &json!({}));
    assert_eq!(fault_of(looped), RenderFault::OutOfFuel);
    let twin = render_body("{% for i in range(3) %}x{% endfor %}", &json!({})).unwrap();
    assert_eq!(twin.text, "xxx");
}

#[test]
fn t5_strict_undefined() {
    assert_eq!(fault_of(render_body("{{ nothere }}", &json!({}))), RenderFault::Undefined);
    let twin = render_body("{% if nothere is defined %}a{% else %}b{% endif %}", &json!({})).unwrap();
    assert_eq!(twin.text, "b");
}

#[test]
fn t6_file_rules() {
    let good = "Subject: s\n\nbody";
    file_error_ends_with(load(&[("welcome.html", "<p>x</p>")]).unwrap_err(), "welcome.html");
    file_error_ends_with(load(&[("welcome.txt", "Hello\n\nbody")]).unwrap_err(), "welcome.txt");
    file_error_ends_with(load(&[("welcome.txt", "Subject: s\nbody")]).unwrap_err(), "welcome.txt");
    file_error_ends_with(load(&[("notes.md", "x")]).unwrap_err(), "notes.md");
    file_error_ends_with(load(&[("Bad.txt", good)]).unwrap_err(), "Bad.txt");
    let big = format!("Subject: s\n\n{}", "x".repeat(usize::try_from(MAX_TEMPLATE_BYTES).unwrap()));
    assert!(big.len() as u64 > MAX_TEMPLATE_BYTES);
    file_error_ends_with(load(&[("welcome.txt", &big)]).unwrap_err(), "welcome.txt");

    let (_root, dir) = app(&[]);
    std::fs::create_dir(dir.join("welcome.txt")).unwrap();
    file_error_ends_with(Templates::load(Some(&dir), &[]).unwrap_err(), "welcome.txt");

    // The twins: the good file loads, and a missing `mail/` directory loads with the fixed templates only.
    assert!(load(&[("welcome.txt", good)]).is_ok());
    let fixed = [Fixed { name: "reset", text: "Subject: R\n\n{{ link }}", sample: || json!({"link": "x"}) }];
    let missing = Templates::load(Some(Path::new("/nonexistent-ferrobase-mail-dir/mail")), &fixed).unwrap();
    assert!(missing.is_fixed("reset"));
    assert!(Templates::load(None, &fixed).unwrap().has("reset"));
}

#[cfg(unix)]
#[test]
fn t6_a_symbolic_link_is_refused() {
    let (root, dir) = app(&[]);
    std::fs::write(root.path().join("target.txt"), "Subject: s\n\nbody").unwrap();
    std::os::unix::fs::symlink(root.path().join("target.txt"), dir.join("welcome.txt")).unwrap();
    file_error_ends_with(Templates::load(Some(&dir), &[]).unwrap_err(), "welcome.txt");
}

#[test]
fn t6_crlf_has_its_own_message() {
    match load(&[("welcome.txt", "Subject: s\r\n\r\nbody")]).unwrap_err() {
        TemplateError::File { message, .. } => assert!(message.contains("CRLF"), "{message}"),
        other => panic!("expected a file error, got {other:?}"),
    }
}

#[test]
fn t6_stray_files_are_skipped() {
    let strays = [".DS_Store", ".welcome.txt.swp", ".x.swo", "welcome.txt~", ".hidden"];
    let mut files = vec![("welcome.txt", "Subject: s\n\nbody")];
    files.extend(strays.iter().map(|name| (*name, "junk")));
    let templates = load(&files).unwrap();
    assert!(templates.has("welcome"));
    // The twin: a visible file of another kind still stops the load.
    file_error_ends_with(load(&[("notes.md", "x")]).unwrap_err(), "notes.md");
}

fn syntax_at(files: &[(&str, &str)]) -> (String, usize) {
    match load(files).unwrap_err() {
        TemplateError::Syntax { name, line, .. } => (name, line),
        other => panic!("expected a syntax error, got {other:?}"),
    }
}

#[test]
fn t3_a_syntax_error_names_the_line_of_the_file() {
    assert_eq!(syntax_at(&[("w.txt", "Subject: {{ x \n\nbody")]), ("w.subject".to_owned(), 1));
    assert_eq!(syntax_at(&[("w.txt", "Subject: s\n\n{{ x")]), ("w.txt".to_owned(), 3));
    assert_eq!(syntax_at(&[("w.txt", "Subject: s\n\nline\n{{ x")]), ("w.txt".to_owned(), 4));
    assert_eq!(syntax_at(&[("w.txt", "Subject: s\n\nb"), ("w.html", "<p>\n{{ x")]), ("w.html".to_owned(), 2));
}

#[test]
fn t4_allocation_fuel_stops_a_large_text() {
    for body in [
        "{{ 'x' * 100000000 }}",
        "{% set ns = namespace(s='xxxxxxxx') %}{% for i in range(40) %}{% set ns.s = ns.s ~ ns.s %}{% endfor %}{{ ns.s }}",
    ] {
        let fault = fault_of(render_body(body, &json!({})));
        assert!(matches!(fault, RenderFault::OutOfFuel | RenderFault::Other), "{body}: {fault}");
        assert_ne!(fault, RenderFault::Undefined);
    }
    // The twin: a small repeat renders.
    assert_eq!(render_body("{{ 'x' * 5 }}", &json!({})).unwrap().text, "xxxxx");
}

#[test]
fn t7_a_fixed_template_is_replaced_and_checked() {
    let fixed = [Fixed { name: "reset", text: "Subject: R\n\n{{ link }}", sample: || json!({"link": "x"}) }];
    let values = json!({"link": "L"});

    let (_root, dir) = app(&[]);
    let templates = Templates::load(Some(&dir), &fixed).unwrap();
    assert_eq!(templates.render("reset", &values).unwrap().text, "L");
    assert!(templates.is_fixed("reset"));

    let (_root, dir) = app(&[("reset.txt", "Subject: S\n\nnew {{ link }}")]);
    let templates = Templates::load(Some(&dir), &fixed).unwrap();
    let rendered = templates.render("reset", &values).unwrap();
    assert_eq!((rendered.subject.as_str(), rendered.text.as_str()), ("S", "new L"));

    let (_root, dir) = app(&[("reset.txt", "Subject: S\n\n{{ lnk }}")]);
    match Templates::load(Some(&dir), &fixed) {
        Err(TemplateError::Render { name, fault }) => assert_eq!((name.as_str(), fault), ("reset", RenderFault::Undefined)),
        other => panic!("expected a render error, got {other:?}"),
    }
}

#[test]
fn t8_subject_and_size_rules() {
    let templates = load(&[("welcome.txt", "Subject: {{ s }}\n\n{{ big }}")]).unwrap();
    let with = |s: &str, big: &str| templates.render("welcome", &json!({"s": s, "big": big}));
    for bad in [
        "a\r\nBcc: x@y.example",
        "a\nb",
        "a\tb",
        "",
        " ",
        " \u{a0} ",
        "a\u{2028}b",
        "a\u{2029}b",
        "a\u{200b}b",
        "a\u{200c}b",
        "a\u{200d}b",
        "a\u{feff}b",
        &"a".repeat(513),
    ] {
        assert_eq!(fault_of(with(bad, "")), RenderFault::Subject, "{bad:?}");
    }
    assert_eq!(fault_of(with("ok", &"x".repeat(1024 * 1024 + 1))), RenderFault::TooLarge);
    // The twins: a subject of 512 bytes and a body of 1 MiB pass.
    let rendered = with(&"a".repeat(512), &"x".repeat(1024 * 1024)).unwrap();
    assert_eq!((rendered.subject.len(), rendered.text.len()), (512, 1024 * 1024));
}

#[test]
fn t9_numbers_keep_their_value() {
    let values = json!({"n": 5, "f": 1.5, "big": 18446744073709551615u64, "neg": -3});
    let rendered = render_body("{{ n }} {{ f }} {{ big }} {{ neg }}", &values).unwrap();
    assert_eq!(rendered.text, "5 1.5 18446744073709551615 -3");
}

#[test]
fn t10_no_value_in_an_error() {
    let templates = load(&[("welcome.txt", "Subject: {{ s }}\n\nbody {{ s }}")]).unwrap();
    let error = templates.render("welcome", &json!({"s": "marker-7f3a@b.example\r\n"})).unwrap_err();
    assert!(matches!(error, TemplateError::Render { fault: RenderFault::Subject, .. }));
    let shown = format!("{error} {error:?}");
    assert!(!shown.contains("marker-7f3a"), "{shown}");
    let other = templates.render("welcome", &json!({"s": "marker-7f3a@b.example"})).unwrap();
    let shown = format!("{templates:?} {other:?}");
    assert!(!shown.contains("marker-7f3a"), "{shown}");
    assert!(other.subject.contains("marker-7f3a"));
}
