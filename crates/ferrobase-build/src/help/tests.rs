//! Unit tests of the parts of `help.rs` that read no file (plan 4e, Task 6: H1 to H3 and H8 to H11).
use super::*;

const FULL: &str = "---\ntitle: Getting started\nsummary: \"How to: begin\"\ntags: [notes, \"a, b\"]\norder: 2\n---\nBody # text\n";

fn front(lines: &str) -> String {
    format!("---\n{lines}---\nBody\n")
}

fn topic(id: &str, body: &str) -> HelpTopic {
    HelpTopic {
        topic: id.into(),
        file: format!("packages/notes/docs/{id}.md"),
        title: "T".into(),
        summary: "S".into(),
        tags: Vec::new(),
        order: None,
        body: body.into(),
        images: Vec::new(),
        hidden_when: None,
    }
}

fn package(name: &str, tokens: &[(&str, &str)], bools: &[&str]) -> ClientPackage {
    ClientPackage {
        name: name.into(),
        version: "1.0.0".into(),
        dir: std::path::PathBuf::from(format!("packages/{name}")),
        companion: None,
        companion_missing: None,
        routes: None,
        public_routes: None,
        nav: None,
        settings: Vec::new(),
        help: Some("help".into()),
        native_modules: Vec::new(),
        schema: None,
        required_peers: Vec::new(),
        optional_peers: Vec::new(),
        absent_optional_peers: Vec::new(),
        slot_types: std::collections::BTreeMap::new(),
        slots: Vec::new(),
        help_tokens: tokens.iter().map(|(token, key)| ((*token).to_string(), (*key).to_string())).collect(),
        config_bools: bools.iter().map(|key| (*key).to_string()).collect(),
    }
}

fn set(entries: Vec<(&str, Vec<HelpTopic>)>) -> BTreeMap<String, Vec<HelpTopic>> {
    entries.into_iter().map(|(package, topics)| (package.to_string(), topics)).collect()
}

#[test]
fn a_topic_has_its_front_matter() {
    let found = parse_topic("getting-started", FULL).unwrap();
    assert_eq!(found.topic, "getting-started");
    assert_eq!(found.title, "Getting started");
    assert_eq!(found.summary, "How to: begin");
    assert_eq!(found.tags, ["notes", "a, b"]);
    assert_eq!(found.order, Some(2));
    assert_eq!(found.body, "Body # text\n");
    assert_eq!(found.hidden_when, None);
    assert!(found.images.is_empty());
}

#[test]
fn an_unquoted_value_is_text_with_its_hash_and_a_quoted_value_ends_at_its_quote() {
    let text = front("title: Notes # not a comment\nsummary: 'single: quoted'  \n");
    let found = parse_topic("a", &text).unwrap();
    assert_eq!(found.title, "Notes # not a comment");
    assert_eq!(found.summary, "single: quoted");
    let skipped = front("# a comment\n\ntitle: A\nsummary: B\n");
    assert_eq!(parse_topic("a", &skipped).unwrap().title, "A");
}

#[test]
fn the_body_keeps_its_first_empty_line() {
    let found = parse_topic("a", "---\ntitle: A\nsummary: B\n---\n\nText\n").unwrap();
    assert_eq!(found.body, "\nText\n");
    let none = parse_topic("a", "---\ntitle: A\nsummary: B\n---").unwrap();
    assert_eq!(none.body, "");
}

#[test]
fn crlf_and_bom_are_read() {
    let crlf = format!("\u{feff}{}", FULL.replace('\n', "\r\n"));
    assert_eq!(parse_topic("getting-started", &crlf).unwrap(), parse_topic("getting-started", FULL).unwrap());
}

#[test]
fn each_wrong_front_matter_is_an_error() {
    let long_title = "x".repeat(121);
    let tags17 = (0..17).map(|n| format!("t{n}")).collect::<Vec<_>>().join(", ");
    let cases: Vec<(String, usize, String)> = vec![
        ("title: A\nsummary: B\n---\nx\n".into(), 1, "---\ntitle: A\nsummary: B\n---\nx\n".into()),
        ("---\ntitle: A\nsummary: B\n".into(), 3, "---\ntitle: A\nsummary: B\n---\n".into()),
        ("---\ntitle: A\nsummary: B\nsummry: C\n---\n".into(), 4, "---\ntitle: A\nsummary: B\n---\n".into()),
        ("---\ntitle: A\nsummary: B\ntitle: C\n---\n".into(), 4, "---\ntitle: A\nsummary: B\n---\n".into()),
        ("---\nsummary: B\n---\n".into(), 3, "---\ntitle: A\nsummary: B\n---\n".into()),
        ("---\ntitle: A\nsummary: \"\"\n---\n".into(), 3, "---\ntitle: A\nsummary: B\n---\n".into()),
        ("---\ntitle: A\nsummary: B\norder: 1.5\n---\n".into(), 4, "---\ntitle: A\nsummary: B\norder: 1\n---\n".into()),
        ("---\ntitle: A\nsummary: B\norder: 2000000\n---\n".into(), 4, "---\ntitle: A\nsummary: B\norder: 1000000\n---\n".into()),
        (format!("---\ntitle: {long_title}\nsummary: B\n---\n"), 2, format!("---\ntitle: {}\nsummary: B\n---\n", "x".repeat(120))),
        (format!("---\ntitle: A\nsummary: B\ntags: [{tags17}]\n---\n"), 4, "---\ntitle: A\nsummary: B\ntags: [a, b]\n---\n".into()),
        ("---\ntitle: A\nsummary: B\ntags: [a,,b]\n---\n".into(), 4, "---\ntitle: A\nsummary: B\ntags: [a, b]\n---\n".into()),
        ("---\ntitle: \"A\nsummary: B\n---\n".into(), 2, "---\ntitle: \"A\"\nsummary: B\n---\n".into()),
    ];
    for (bad, line, good) in cases {
        let reason = parse_topic("a", &bad).expect_err(&bad);
        assert!(reason.starts_with(&format!("line {line}: ")), "{reason} for {bad:?}");
        parse_topic("a", &good).unwrap_or_else(|reason| panic!("{reason} for {good:?}"));
    }
}

#[test]
fn the_unknown_key_is_named_with_the_keys_that_exist() {
    let reason = parse_topic("a", "---\ntitle: A\nsummary: B\nsummry: C\n---\n").unwrap_err();
    assert_eq!(reason, "line 4: the key \"summry\" is not a help key (title, summary, tags, order, hiddenWhen)");
}

#[test]
fn text_after_a_closing_quote_is_an_error() {
    let reason = parse_topic("a", "---\ntitle: \"A\" b\nsummary: B\n---\n").unwrap_err();
    assert!(reason.starts_with("line 2: "), "{reason}");
}

#[test]
fn hidden_when_has_one_form_only() {
    let good = front("title: A\nsummary: B\nhiddenWhen: '!pkg.mail.hideImap'\n");
    assert_eq!(parse_topic("a", &good).unwrap().hidden_when.as_deref(), Some("!pkg.mail.hideImap"));
    let plain = front("title: A\nsummary: B\nhiddenWhen: pkg.mail.hideImap\n");
    assert_eq!(parse_topic("a", &plain).unwrap().hidden_when.as_deref(), Some("pkg.mail.hideImap"));
    for bad in ["hideImap", "pkg.mail", "pkg..x", "mail.hideImap.x", "!!pkg.mail.x", "pkg.Mail.x", "pkg.mail."] {
        let text = front(&format!("title: A\nsummary: B\nhiddenWhen: {bad}\n"));
        let reason = parse_topic("a", &text).unwrap_err();
        assert!(reason.starts_with("line 4: "), "{bad}: {reason}");
    }
}

/// Ruling 2 of plan mail-2: `hiddenWhen` takes a dotted key. Each refused form has a twin that passes.
#[test]
fn hidden_when_takes_a_dotted_key() {
    let cases = [
        ("pkg.mailproto.a..b", "pkg.mailproto.a.b"),
        ("pkg.mailproto.relay.", "pkg.mailproto.relay"),
        ("pkg.mailproto.a.b.c.d", "!pkg.mailproto.a.b.c"),
        ("pkg.mailproto.relay.Host", "pkg.mailproto.relay.host"),
    ];
    assert!(!cases.is_empty());
    for (bad, good) in cases {
        let text = front(&format!("title: A\nsummary: B\nhiddenWhen: '{good}'\n"));
        let parsed = parse_topic("a", &text).unwrap_or_else(|reason| panic!("{good}: {reason}"));
        assert_eq!(parsed.hidden_when.as_deref(), Some(good));
        let text = front(&format!("title: A\nsummary: B\nhiddenWhen: '{bad}'\n"));
        let reason = parse_topic("a", &text).unwrap_err();
        assert!(reason.contains("hiddenWhen must be"), "{bad}: {reason}");
    }
}

#[test]
fn links_outside_code_are_found_in_text_order() {
    let body = "[b](help://notes:b) and `[x](help://notes:in-span)`\n```\n[y](help://notes:in-fence)\n```\n[c](help://other:c) [web](https://x.test)\n";
    assert_eq!(help_links(body), ["help://notes:b", "help://other:c"]);
}

#[test]
fn relative_image_refs_outside_code_are_found_as_written() {
    let body = "![n](images/note.png) ![m](./images/note.png \"title\") ![a](<a b.png>) `![c](images/code.png)`\n```\n![d](images/fence.png)\n```\n![w](https://x.test/a.png) ![r](/a.png)\n";
    assert_eq!(image_refs(body), ["images/note.png", "./images/note.png", "a"]);
}

#[test]
fn links_outside_code_are_checked() {
    let body = "[b](help://notes:b)\n`help://notes:nope`\n```\n[x](help://notes:nope)\n```\n";
    let ok = set(vec![("notes", vec![topic("a", body), topic("b", "")])]);
    check_help_links(&ok).unwrap();
    let missing = set(vec![("notes", vec![topic("a", "[c](help://notes:c)\n"), topic("b", "")])]);
    let error = check_help_links(&missing).unwrap_err();
    assert_eq!(error.code(), "help_link_unknown");
    assert!(error.to_string().contains("packages/notes/docs/a.md") && error.to_string().contains("notes:c"), "{error}");
    let other = set(vec![("notes", vec![topic("a", "[x](help://other:b)\n"), topic("b", "")])]);
    assert_eq!(check_help_links(&other).unwrap_err().code(), "help_link_unknown");
}

#[test]
fn tokens_are_found_in_the_whole_body() {
    let body = "{{server-host}} `{{notes-host}}` {{Mail Host}} {{9x}} {{{a}}} {{ a }} {{a-1}}";
    assert_eq!(help_tokens_of(body), ["server-host", "notes-host", "a", "a-1"]);
    let long = format!("{{{{{}}}}} {{{{{}}}}}", "a".repeat(32), "a".repeat(33));
    assert_eq!(help_tokens_of(&long), ["a".repeat(32)]);
}

#[test]
fn tokens_must_be_declared() {
    let packages =
        vec![package("notes", &[("notes-host", "pkg.notes.host")], &[]), package("mail", &[("mail-host", "pkg.mail.imapHost")], &[])];
    let body = "{{server-host}} {{mail-host}} `{{notes-host}}` {{Mail Host}}\n";
    check_help_tokens(&packages, &set(vec![("notes", vec![topic("a", body)])])).unwrap();
    for bad in ["{{unknown}}\n", "```\n{{unknown}}\n```\n"] {
        let error = check_help_tokens(&packages, &set(vec![("notes", vec![topic("a", bad)])])).unwrap_err();
        assert_eq!(error.code(), "help_token_unknown");
        assert!(error.to_string().contains("packages/notes/docs/a.md") && error.to_string().contains("unknown"), "{error}");
    }
    let twice = vec![packages[0].clone(), packages[1].clone(), package("other", &[("mail-host", "pkg.other.host")], &[])];
    let error = check_help_tokens(&twice, &BTreeMap::new()).unwrap_err();
    assert_eq!(error.code(), "help_token_taken");
    assert!(error.to_string().contains("mail") && error.to_string().contains("other"), "{error}");
}

#[test]
fn hidden_when_names_a_bool_setting() {
    // `notes` holding a key of `mail` is wrong data, and the check must still refuse it: a topic names its own package only.
    let packages = vec![package("mail", &[], &["pkg.mail.hideImap"]), package("notes", &[], &["pkg.mail.hideImap"])];
    let hidden = |when: &str| {
        let text = front(&format!("title: A\nsummary: B\nhiddenWhen: '{when}'\n"));
        parse_topic("a", &text).unwrap()
    };
    let plain = hidden("pkg.mail.hideImap");
    let negated = hidden("!pkg.mail.hideImap");
    assert_eq!(plain.hidden_when.as_deref(), Some("pkg.mail.hideImap"));
    assert_eq!(negated.hidden_when.as_deref(), Some("!pkg.mail.hideImap"));
    check_help_conditions(&packages, &set(vec![("mail", vec![plain.clone(), negated])])).unwrap();
    for (owner, when) in
        [("mail", "pkg.mail.imapHost"), ("mail", "pkg.none.x"), ("notes", "pkg.mail.hideImap"), ("none", "pkg.mail.hideImap")]
    {
        let error = check_help_conditions(&packages, &set(vec![(owner, vec![hidden(when)])])).unwrap_err();
        assert_eq!(error.code(), "help_condition_unknown", "{owner} {when}");
        assert!(error.to_string().contains(when), "{error}");
    }
    let named = HelpTopic { hidden_when: Some("pkg.notes.none".into()), ..topic("a", "") };
    let error = check_help_conditions(&packages, &set(vec![("notes", vec![named])])).unwrap_err();
    assert!(error.to_string().contains("packages/notes/docs/a.md"), "{error}");
}

/// A link with a title ends at the first white space: the title is no part of the topic id.
#[test]
fn a_link_with_a_title_ends_at_white_space() {
    assert_eq!(help_links("[a](help://notes:b \"Title\") [c](help://notes:c\t'T')\n"), ["help://notes:b", "help://notes:c"]);
    assert_eq!(help_links("[a](help://notes:b)\n"), ["help://notes:b"]);
    let titled = set(vec![("notes", vec![topic("a", "[a](help://notes:b \"Title\")\n"), topic("b", "")])]);
    check_help_links(&titled).unwrap();
    let unknown = set(vec![("notes", vec![topic("a", "[a](help://notes:x \"Title\")\n"), topic("b", "")])]);
    assert_eq!(check_help_links(&unknown).unwrap_err().code(), "help_link_unknown");
}

/// tinycld reads an empty `tags:` as no tag and an empty `order:` as no order.
#[test]
fn empty_tags_and_order_are_no_tags_and_no_order() {
    let found = parse_topic("a", &front("title: A\nsummary: B\ntags:\norder:   \n")).unwrap();
    assert!(found.tags.is_empty());
    assert_eq!(found.order, None);
    let given = parse_topic("a", &front("title: A\nsummary: B\ntags: [x]\norder: 3\n")).unwrap();
    assert_eq!((given.tags, given.order), (vec!["x".to_string()], Some(3)));
}

/// A key starts its line, as tinycld's `^(\w+):` reads it: an indented key or a space before the colon is no key.
#[test]
fn a_key_starts_its_line() {
    for bad in ["  title: A\nsummary: B\n", "title: A\n\tsummary: B\n", "title : A\nsummary: B\n"] {
        let reason = parse_topic("a", &front(bad)).unwrap_err();
        assert!(reason.contains("is not a help key"), "{bad:?}: {reason}");
    }
    parse_topic("a", &front("title: A\nsummary: B\n")).unwrap();
}

#[test]
fn a_single_quoted_tag_keeps_its_comma() {
    let found = parse_topic("a", &front("title: A\nsummary: B\ntags: ['a, b', c, \"d\"]\n")).unwrap();
    assert_eq!(found.tags, ["a, b", "c", "d"]);
}

/// `server-host` is built in (ruling 23): no package may declare it.
#[test]
fn a_package_cannot_declare_server_host() {
    let packages = vec![package("notes", &[("server-host", "pkg.notes.host")], &[])];
    let error = check_help_tokens(&packages, &BTreeMap::new()).unwrap_err();
    assert_eq!(error.code(), "help_token_taken");
    assert!(error.to_string().contains("server-host") && error.to_string().contains("notes"), "{error}");
    check_help_tokens(&[package("notes", &[("notes-host", "pkg.notes.host")], &[])], &BTreeMap::new()).unwrap();
}
