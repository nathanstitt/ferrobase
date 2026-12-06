//! The npm form of the Lightning CSS AST: the JSON that uniwind's native style compiler gets from `__parseCss`.
//!
//! uniwind's `compileNativeCSS` reads the AST that its own `lightningcss` npm package gives a JS visitor. The
//! build parses with the Lightning CSS crate, whose serde form differs; `css_ast_npm_form_for_tests` is the build's
//! conversion. The reference is the npm package's AST of the corpus in `tests/fixture-css-ast/`, made by
//! `tools/regenerate-css-ast-expected.mjs` (Node; a developer runs it, never a test). The corpus is the CSS that the
//! `tailwind` crate compiles from the Q6 screen's entry for more than 4,000 class names (with variants, `!` and
//! arbitrary properties), that entry itself, and `shapes.css`: one rule for each shape of Lightning CSS 1.0.0-alpha.72
//! that 1.30.1 gives in another form. `errors.json` has the shapes that the build refuses, `skipped.json` the rules
//! that uniwind's native processor skips (the build gives them without their content), and `versions.json` the
//! install that the tool read.
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

use serde_json::Value;

fn dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixture-css-ast")
}

fn read(name: &str) -> String {
    std::fs::read_to_string(dir().join(name)).unwrap_or_else(|e| panic!("{name}: {e}; run `node tools/regenerate-css-ast-expected.mjs`"))
}

/// The uniwind fixture, whose `tailwindcss` the corpus compiles with.
fn uniwind_fixture() -> PathBuf {
    let app = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixture-uniwind");
    assert!(app.join("node_modules/uniwind").is_dir(), "run `pnpm install --frozen-lockfile` in {}", app.display());
    app.canonicalize().unwrap()
}

/// The CSS that the `tailwind` crate compiles from the corpus's entry (`global.css`) for the class names of
/// `classes.txt`, as the Tailwind version of uniwind's native path. `@import 'tailwindcss'` is the fixture's
/// package and `@import 'uniwind'` the corpus's `uniwind.css`.
fn compile_corpus() -> String {
    let app = uniwind_fixture();
    let version = ferrobase_build::uniwind_native_tailwind_version_for_tests(&app).unwrap().expect("the fixture lists uniwind");
    let version = tailwind::Version::parse(&version).unwrap();
    let tailwind_dir = app.join("node_modules/tailwindcss");
    let loader = |id: &str, from: &str| -> Result<tailwind::Stylesheet, tailwind::Error> {
        let path = match id {
            "tailwindcss" => tailwind_dir.join("index.css"),
            "uniwind" => dir().join("uniwind.css"),
            relative => {
                let path = Path::new(from).join(relative);
                if path.extension().is_some() { path } else { path.with_extension("css") }
            }
        };
        let content = std::fs::read_to_string(&path).map_err(|e| tailwind::Error::new(format!("{}: {e}", path.display())))?;
        Ok(tailwind::Stylesheet { base: path.parent().unwrap().display().to_string(), path: path.display().to_string(), content })
    };
    let options = tailwind::CompileOptions {
        base: dir().display().to_string(),
        load_stylesheet: Some(&loader),
        version: Some(version),
        ..tailwind::CompileOptions::default()
    };
    let mut compiler = tailwind::compile(&read("global.css"), options).unwrap_or_else(|e| panic!("{}", e.message));
    let classes: Vec<String> = read("classes.txt").lines().map(String::from).collect();
    assert!(classes.len() >= 2000, "{} class names", classes.len());
    compiler.build(&classes)
}

#[test]
fn corpus_css_is_the_tailwind_crates_output() {
    let compiled = compile_corpus();
    if std::env::var_os("FERROBASE_WRITE_CSS_AST_CORPUS").is_some() {
        std::fs::write(dir().join("corpus.css"), &compiled).unwrap();
    }
    assert!(compiled == read("corpus.css"), "the tailwind crate's output changed: run `node tools/regenerate-css-ast-expected.mjs`");
}

/// One difference: where, and the two values as JSON.
struct Difference {
    rule: String,
    path: String,
    expected: String,
    actual: String,
}

/// Whether two JSON numbers are the same double (as `JSON.parse` reads them: `2` and `2.0` are equal, `1e999` is
/// infinity).
fn same_number(a: &serde_json::Number, b: &serde_json::Number) -> bool {
    let parse = |n: &serde_json::Number| n.to_string().parse::<f64>().unwrap_or(f64::NAN);
    let (a, b) = (parse(a), parse(b));
    a == b || (a.is_nan() && b.is_nan())
}

fn short(value: Option<&Value>) -> String {
    let text = value.map_or_else(|| "(none)".to_string(), Value::to_string);
    if text.chars().count() > 300 { format!("{}...", text.chars().take(300).collect::<String>()) } else { text }
}

/// The first place where `actual` differs from `expected`, as a JSON path below `path`.
fn first_difference(expected: Option<&Value>, actual: Option<&Value>, path: &str) -> Option<(String, String, String)> {
    let differ = || Some((path.to_string(), short(expected), short(actual)));
    match (expected, actual) {
        (Some(Value::Number(e)), Some(Value::Number(a))) => (!same_number(e, a)).then(differ).flatten(),
        (Some(Value::Array(e)), Some(Value::Array(a))) => {
            if e.len() != a.len() {
                // The first item that differs says more than the lengths.
                return (0..e.len().max(a.len()))
                    .find_map(|i| first_difference(e.get(i), a.get(i), &format!("{path}[{i}]")))
                    .or_else(differ);
            }
            e.iter().zip(a).enumerate().find_map(|(i, (e, a))| first_difference(Some(e), Some(a), &format!("{path}[{i}]")))
        }
        (Some(Value::Object(e)), Some(Value::Object(a))) => {
            let keys: BTreeSet<&String> = e.keys().chain(a.keys()).collect();
            keys.into_iter().find_map(|k| first_difference(e.get(k), a.get(k), &format!("{path}.{k}"))).or_else(|| {
                // The same keys in another order: a visitor that walks `Object.entries` would see another order.
                let order = |o: &serde_json::Map<String, Value>| o.keys().cloned().collect::<Vec<_>>().join(",");
                (order(e) != order(a)).then(|| (format!("{path} (key order)"), order(e), order(a)))
            })
        }
        (Some(e), Some(a)) if e == a => None,
        (None, None) => None,
        _ => differ(),
    }
}

/// The rule's place in the corpus, for a report: its line and the text of that line up to `{`.
fn rule_label(case: &str, code: &str, rule: &Value) -> String {
    let kind = rule.get("type").and_then(Value::as_str).unwrap_or("?");
    let line = rule.pointer("/value/loc/line").and_then(Value::as_u64);
    match line.and_then(|l| code.lines().nth(usize::try_from(l).ok()?).map(|text| (l, text))) {
        Some((l, text)) => format!("{case}:{} {kind} `{}`", l + 1, text.split('{').next().unwrap_or(text).trim()),
        None => format!("{case} {kind}"),
    }
}

/// Compares two rule lists rule by rule; a rule with child rules is compared without them, then each child.
/// Returns the number of rules that differ.
fn compare_rules(case: &str, code: &str, expected: &[Value], actual: &[Value], path: &str, out: &mut Vec<Difference>) -> usize {
    let mut count = 0;
    if expected.len() != actual.len() {
        count += 1;
        out.push(Difference {
            rule: format!("{case} rule list"),
            path: path.to_string(),
            expected: format!("{} rules", expected.len()),
            actual: format!("{} rules", actual.len()),
        });
    }
    for (i, (e, a)) in expected.iter().zip(actual).enumerate() {
        let here = format!("{path}[{i}]");
        let children = |rule: &Value| rule.pointer("/value/rules").and_then(Value::as_array).cloned();
        let own = |rule: &Value| {
            let mut rule = rule.clone();
            if let Some(value) = rule.get_mut("value").and_then(Value::as_object_mut) {
                value.remove("rules");
            }
            rule
        };
        let (e_children, a_children) = (children(e), children(a));
        let (e_own, a_own) = if e_children.is_some() && a_children.is_some() { (own(e), own(a)) } else { (e.clone(), a.clone()) };
        if let Some((at, expected, actual)) = first_difference(Some(&e_own), Some(&a_own), &here) {
            count += 1;
            out.push(Difference { rule: rule_label(case, code, e), path: at, expected, actual });
        }
        if let (Some(e), Some(a)) = (e_children, a_children) {
            count += compare_rules(case, code, &e, &a, &format!("{here}.value.rules"), out);
        }
    }
    count
}

/// Compares the AST `actual` of the case with the npm package's `expected`: the number of rules (and stylesheet
/// fields) that differ, and the differences.
fn compare(case: &str, code: &str, expected: &Value, actual: &Value) -> (usize, Vec<Difference>) {
    let mut out = Vec::new();
    let mut count = 0;
    let (Some(e), Some(a)) = (expected.as_object(), actual.as_object()) else { panic!("{case}: an AST is no object") };
    let keys: BTreeSet<&String> = e.keys().chain(a.keys()).filter(|k| *k != "rules").collect();
    for key in keys {
        if let Some((path, expected, actual)) = first_difference(e.get(key), a.get(key), &format!("$.{key}")) {
            count += 1;
            out.push(Difference { rule: format!("{case} stylesheet"), path, expected, actual });
        }
    }
    let rules = |v: &Value| v.get("rules").and_then(Value::as_array).cloned().unwrap_or_default();
    count += compare_rules(case, code, &rules(expected), &rules(actual), "$.rules", &mut out);
    (count, out)
}

fn report(differences: &[Difference]) -> String {
    differences
        .iter()
        .take(10)
        .map(|d| format!("- {} at {}\n    npm:   {}\n    build: {}", d.rule, d.path, d.expected, d.actual))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn npm_form_equals_the_npm_package_on_the_corpus() {
    let expected: Value = serde_json::from_str(&read("expected.json")).unwrap();
    let cases = expected.as_object().unwrap();
    assert_eq!(cases.keys().collect::<Vec<_>>(), ["corpus.css", "global.css", "shapes.css"]);
    let mut failures = Vec::new();
    for (case, reference) in cases {
        let code = read(case);
        let rules = reference["rules"].as_array().map_or(0, Vec::len);
        assert!(rules > 0, "{case}: the reference has no rules");
        let actual: Value = serde_json::from_str(&ferrobase_build::css_ast_npm_form_for_tests(&code).unwrap()).unwrap();
        let (count, differences) = compare(case, &code, reference, &actual);
        if count > 0 {
            failures.push(format!("{case}: {count} rules differ; the first 10:\n{}", report(&differences)));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

fn npm_form(code: &str) -> Value {
    serde_json::from_str(&ferrobase_build::css_ast_npm_form_for_tests(code).unwrap()).unwrap()
}

/// The value list of the custom property of the first declaration of the first rule.
fn custom_value(ast: &Value) -> Vec<Value> {
    ast.pointer("/rules/0/value/declarations/declarations/0/value/value").and_then(Value::as_array).cloned().unwrap()
}

#[test]
fn f32_is_widened() {
    // The npm package gives the f32 to JS as a double; the corpus's `--tracking-tight`.
    let text = ferrobase_build::css_ast_npm_form_for_tests(".a { --tracking-tight: -0.025em; letter-spacing: -0.025em }").unwrap();
    assert_eq!(text.matches("-0.02500000037252903").count(), 2, "{text}");
    assert!(!text.contains("-0.025,") && !text.contains("-0.025}"), "{text}");
}

#[test]
fn infinity_survives() {
    // `rounded-full`: an infinite f32, which `JSON.parse` must read as Infinity (serde_json writes `null`).
    let text = ferrobase_build::css_ast_npm_form_for_tests(".a { border-radius: calc(infinity * 1px) }").unwrap();
    assert_eq!(text.matches(r#""unit":"px","value":1e+999"#).count(), 8, "{text}");
    assert!(!text.contains(r#""value":null"#), "{text}");
}

#[test]
fn nan_survives() {
    // A colour component `none` is a NaN: JSON writes `null`; the build writes the mark that the shim reads as NaN.
    let text = ferrobase_build::css_ast_npm_form_for_tests(".a { color: oklch(50% 0.1 none) }").unwrap();
    assert!(text.contains(r#""h":"\u0000NaN""#), "{text}");
}

/// A token list in a short form: `n:1`, `d:/`, `,`, `_` (white space), `i:a`, `s:c`, `var(--x)`, `calc(...)`.
fn tokens(list: &[Value]) -> Vec<String> {
    list.iter()
        .map(|item| {
            let value = &item["value"];
            match item["type"].as_str().unwrap() {
                "token" => match value["type"].as_str().unwrap() {
                    "number" => format!("n:{}", value["value"].as_f64().unwrap()),
                    "delim" => format!("d:{}", value["value"].as_str().unwrap()),
                    "comma" => ",".into(),
                    "white-space" => {
                        assert_eq!(value["value"], " ", "alpha.67 writes all white space as one space");
                        "_".into()
                    }
                    "ident" => format!("i:{}", value["value"].as_str().unwrap()),
                    "string" => format!("s:{}", value["value"].as_str().unwrap()),
                    other => panic!("{other}"),
                },
                "var" => format!("var({})", value["name"]["ident"].as_str().unwrap()),
                "function" => {
                    let inner = tokens(value["arguments"].as_array().unwrap());
                    format!("{}({})", value["name"].as_str().unwrap(), inner.join(" "))
                }
                other => panic!("{other}"),
            }
        })
        .collect()
}

#[test]
fn whitespace_rule_matches_alpha_67() {
    // The three cases of Q6's table. No white space around a delimiter: uniwind joins tokens with its own spaces.
    let ast = npm_form(".a { --text-xs--line-height: calc(1 / 0.75) }");
    assert_eq!(tokens(&custom_value(&ast)), ["calc(n:1 d:/ n:0.75)"]);
    // A value over several lines: no white space after a comma.
    let ast = npm_form(".a { --font-sans: ui-sans-serif, system-ui,\n        sans-serif, \"Apple Color Emoji\" }");
    assert_eq!(tokens(&custom_value(&ast)), ["i:ui-sans-serif", ",", "i:system-ui", ",", "i:sans-serif", ",", "s:Apple Color Emoji"]);
    // No white space after `var()`, nor before or after a delimiter.
    let ast = npm_form(".a { --x: calc(var(--spacing) * 2) }");
    assert_eq!(tokens(&custom_value(&ast)), ["calc(var(--spacing) d:* n:2)"]);
    // Other white space and each comment is one " "; a selector's raw arguments keep theirs.
    let ast = npm_form(".a { --y: a    /* c */\n  b }");
    assert_eq!(tokens(&custom_value(&ast)), ["i:a", "_", "_", "_", "i:b"]);
}

#[test]
fn a_stylesheet_that_the_npm_package_rejects_is_an_error() {
    // The npm package throws "@import rules must precede all rules ..." for this text.
    let error = ferrobase_build::css_ast_npm_form_for_tests(".a { color: red }\n@import \"b.css\";").unwrap_err();
    assert!(error.contains("@import"), "{error}");
}

/// The stylesheets of `errors.json`: the npm package rejects them, so uniwind with Metro fails on them too. The build
/// must fail for each, with an error that names the rule; a shape that the conversion refuses also says what to do.
#[test]
fn the_build_refuses_each_case_of_errors_json() {
    let cases: Vec<Value> = serde_json::from_str(&read("errors.json")).unwrap();
    assert!(cases.len() >= 5, "{} cases", cases.len());
    let mut shapes = 0;
    for case in &cases {
        let (css, names, npm) = (case["css"].as_str().unwrap(), case["names"].as_str().unwrap(), case["npm"].as_str().unwrap());
        assert_ne!(npm, "accepted", "{css}: the npm package accepts it, so the build must not refuse it");
        let error = ferrobase_build::css_ast_npm_form_for_tests(css).map(|_| ()).expect_err(css);
        assert!(error.contains(names), "{css}: the error does not name {names:?}: {error}");
        if error.contains("1.30.1") {
            shapes += 1;
            assert!(error.contains("CSS file that only the web build loads"), "{css}: the error gives no advice: {error}");
        }
    }
    // The shapes of alpha.72 that 1.30.1 rejects: @property <string>, @container without a condition, scroll-state().
    assert_eq!(shapes, 3);
}

/// A refused shape inside a style rule names the rule's selector.
#[test]
fn a_refused_shape_names_its_rule() {
    let css = ".card .title { color: red }\n.stuck { @container sidebar { color: red } }";
    let error = ferrobase_build::css_ast_npm_form_for_tests(css).unwrap_err();
    assert!(error.contains("@container") && error.contains(".stuck"), "{error}");
}

/// The rules of `skipped.json`: a kind that uniwind's native processor skips (`@position-try`). The npm package gives
/// its content as source tokens, which the crate's AST no longer holds; the build gives the rule with its kind, name,
/// prelude and place, and an empty block. Everything else equals the npm package.
#[test]
fn a_rule_kind_that_uniwinds_native_processor_skips_keeps_all_but_its_content() {
    fn empty_blocks(value: &mut Value) {
        match value {
            Value::Object(object) => {
                if object.get("name").and_then(Value::as_str) == Some("position-try") && object.contains_key("block") {
                    object.insert("block".into(), Value::Array(Vec::new()));
                }
                object.values_mut().for_each(empty_blocks);
            }
            Value::Array(items) => items.iter_mut().for_each(empty_blocks),
            _ => {}
        }
    }
    let cases: Vec<Value> = serde_json::from_str(&read("skipped.json")).unwrap();
    assert!(cases.len() >= 2, "{} cases", cases.len());
    for case in &cases {
        let css = case["css"].as_str().unwrap();
        let mut expected = case["npm"].clone();
        assert!(expected.to_string().contains("\"block\":[{"), "{css}: the npm package's rule has no content");
        empty_blocks(&mut expected);
        let actual = npm_form(css);
        let difference = first_difference(Some(&expected), actual.get("rules"), "rules");
        assert!(difference.is_none(), "{css}: {difference:?}");
    }
}

/// The fixture install is the one that the reference was made with.
#[test]
fn versions_json_is_the_fixture_install() {
    use sha2::Digest as _;
    let versions: Value = serde_json::from_str(&read("versions.json")).unwrap();
    let uniwind = uniwind_fixture().join("node_modules/uniwind");
    let version = |dir: &Path| -> Value {
        let manifest: Value = serde_json::from_str(&std::fs::read_to_string(dir.join("package.json")).unwrap()).unwrap();
        manifest["version"].clone()
    };
    let rerun = "run `node tools/regenerate-css-ast-expected.mjs`";
    assert_eq!(versions["uniwind"], version(&uniwind), "the fixture's uniwind changed: {rerun}");
    // uniwind's own packages: in its node_modules, else beside it (the package manager decides).
    let own = |name: &str| {
        [uniwind.join("node_modules").join(name), uniwind.join("..").join(name)]
            .into_iter()
            .find(|dir| dir.join("package.json").is_file())
            .unwrap_or_else(|| panic!("uniwind's {name} is not installed"))
    };
    assert_eq!(versions["lightningcss"], version(&own("lightningcss")), "uniwind's lightningcss changed: {rerun}");
    let node: Value = serde_json::from_str(&std::fs::read_to_string(own("@tailwindcss/node").join("package.json")).unwrap()).unwrap();
    assert_eq!(versions["tailwindcss (of uniwind's @tailwindcss/node)"], node["dependencies"]["tailwindcss"], "{rerun}");
    let tailwind = uniwind_fixture().join("node_modules/tailwindcss");
    assert_eq!(versions["tailwindcss (theme.css of the class list)"], version(&tailwind), "{rerun}");
    assert_eq!(versions["classes"], read("classes.txt").lines().count(), "{rerun}");
    let inputs = versions["inputs"].as_object().unwrap();
    assert_eq!(inputs.keys().collect::<Vec<_>>(), ["global.css", "q6.tsx", "shapes.css"]);
    for (name, sha) in inputs {
        let actual = sha2::Sha256::digest(std::fs::read(dir().join(name)).unwrap()).iter().map(|b| format!("{b:02x}")).collect::<String>();
        assert_eq!(sha.as_str(), Some(actual.as_str()), "{name} changed: {rerun}");
    }
}
