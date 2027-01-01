//! Tests of the ref advertisement and the ref pick (lane git, Task 2).

use std::collections::BTreeMap;

use ferrobase_packages::npm::git::{
    Advertisement, Committish, MAX_REFS, MAX_REFS_BYTES, Picked, PickedKind, Selector, Sha40, parse_advertisement, pick,
};

const TYPE: &str = "application/x-git-upload-pack-advertisement";
const ZERO: &str = "0000000000000000000000000000000000000000";
const CAPS: &str = "multi_ack thin-pack symref=HEAD:refs/heads/main agent=git/github";

fn sha(digit: char) -> String {
    digit.to_string().repeat(40)
}

fn pkt(payload: &str) -> String {
    format!("{:04x}{payload}", payload.len() + 4)
}

/// A body of the service line, a flush, the ref lines (`<sha> <name>`) with `caps` on the first one, and a flush.
fn body(caps: &str, lines: &[(&str, &str)]) -> Vec<u8> {
    let mut text = pkt("# service=git-upload-pack\n") + "0000";
    for (index, (id, name)) in lines.iter().enumerate() {
        let caps = if index == 0 { format!("\0{caps}") } else { String::new() };
        text += &pkt(&format!("{id} {name}{caps}\n"));
    }
    (text + "0000").into_bytes()
}

fn read(body: &[u8]) -> Advertisement {
    let parsed = parse_advertisement(body, Some(TYPE));
    assert!(parsed.is_ok(), "{parsed:?}");
    parsed.unwrap_or_else(|_| Advertisement { head: None, refs: BTreeMap::new(), peeled: BTreeMap::new() })
}

fn code_of(body: &[u8], content_type: Option<&str>) -> Option<&'static str> {
    parse_advertisement(body, content_type).err().map(|error| error.code)
}

fn picked(adv: &Advertisement, committish: &str) -> Result<Picked, &'static str> {
    let committish = Committish::parse(committish).map_err(|error| error.code)?;
    pick(adv, &committish).map_err(|error| error.code)
}

fn found(adv: &Advertisement, committish: &str) -> Result<(String, PickedKind), &'static str> {
    picked(adv, committish).map(|picked| (picked.sha.as_str().to_owned(), picked.kind))
}

/// The pick of the default branch: a committish with a path only.
fn default_pick(adv: &Advertisement) -> Result<(String, PickedKind), &'static str> {
    found(adv, "path:a")
}

#[test]
fn a_github_advertisement_reads() {
    let (a, b, c) = (sha('a'), sha('b'), sha('c'));
    let bytes = body(CAPS, &[(&a, "HEAD"), (&a, "refs/heads/main"), (&b, "refs/tags/v1.0.0"), (&c, "refs/tags/v1.0.0^{}")]);
    for content_type in [TYPE.to_owned(), format!("{TYPE}; charset=utf-8"), TYPE.to_uppercase()] {
        assert_eq!(code_of(&bytes, Some(&content_type)), None, "{content_type}");
    }
    let adv = read(&bytes);
    assert_eq!(adv.head.as_deref(), Some("refs/heads/main"));
    let refs: Vec<(&str, &str)> = adv.refs.iter().map(|(name, id)| (name.as_str(), id.as_str())).collect();
    assert_eq!(refs, [("HEAD", a.as_str()), ("refs/heads/main", a.as_str()), ("refs/tags/v1.0.0", b.as_str())]);
    let peeled: Vec<(&str, &str)> = adv.peeled.iter().map(|(name, id)| (name.as_str(), id.as_str())).collect();
    assert_eq!(peeled, [("refs/tags/v1.0.0", c.as_str())]);
}

/// Each body is refused with `git_refs` and a message that holds no advertised ref name.
#[test]
fn each_r9_refusal_is_git_refs() {
    let a = sha('a');
    let secret = "refs/heads/secret-name";
    let good = body(CAPS, &[(&a, "HEAD"), (&a, "refs/heads/main"), (&a, secret)]);
    assert_eq!(code_of(&good, Some(TYPE)), None, "the base body is good");
    let text = String::from_utf8(good.clone()).unwrap_or_default();
    let head = pkt("# service=git-upload-pack\n") + "0000";
    let raw = |rest: &str| format!("{head}{rest}").into_bytes();
    let first = |payload: &str| raw(&format!("{}0000", pkt(payload)));
    let lines = |lines: &[(&str, &str)]| body("agent=x", lines);
    let two_symrefs = format!("symref=HEAD:{secret} symref=HEAD:{secret}");
    let cases: Vec<(&str, Vec<u8>)> = vec![
        ("empty", Vec::new()),
        ("length 0001", raw(&format!("0001{secret}0000"))),
        ("length 0002", raw(&format!("0002{secret}0000"))),
        ("length 0003", raw(&format!("0003{secret}0000"))),
        ("empty line", raw("00040000")),
        ("non-hex length", raw(&format!("00zz{secret}"))),
        ("signed length", raw(&format!("+040{a} {secret}\n0000"))),
        ("length past the body", raw(&format!("0100{a} {secret}\n0000"))),
        ("cut length", raw("00")),
        ("no last flush", good[..good.len() - 4].to_vec()),
        ("data after the last flush", [good.as_slice(), pkt(&format!("{a} {secret}2\n")).as_bytes()].concat()),
        ("non-hex sha", first(&format!("{} {secret}\n", "g".repeat(40)))),
        ("upper-case sha", first(&format!("{} {secret}\n", sha('A')))),
        ("short sha", first(&format!("{} {secret}\n", &a[1..]))),
        ("no space", first(&format!("{a}{secret}\n"))),
        ("a ref twice", lines(&[(&a, secret), (&a, secret)])),
        ("two shas for one ref", lines(&[(&a, secret), (&sha('b'), secret)])),
        ("peeled with no line before", lines(&[(&a, "refs/tags/v1^{}")])),
        ("peeled after another tag", lines(&[(&a, "refs/tags/v1"), (&a, "refs/tags/secret-name^{}")])),
        ("peeled of a branch", lines(&[(&a, secret), (&a, "refs/heads/secret-name^{}")])),
        ("peeled twice", lines(&[(&a, "refs/tags/v1"), (&a, "refs/tags/v1^{}"), (&a, "refs/tags/v1^{}")])),
        ("two symrefs", body(&two_symrefs, &[(&a, "HEAD"), (&a, secret)])),
        ("symref to a ref not listed", body(&format!("symref=HEAD:{secret}"), &[(&a, "HEAD")])),
        ("another service", text.replacen("git-upload-pack", "git-receive-pak", 1).into_bytes()),
        ("no flush after the service", text.replacen("\n0000", "\n", 1).into_bytes()),
        ("zero sha on a ref", lines(&[(ZERO, secret)])),
        ("capabilities with a sha", lines(&[(&a, "capabilities^{}")])),
        ("capabilities beside a ref", lines(&[(ZERO, "capabilities^{}"), (&a, secret)])),
        ("an empty name", lines(&[(&a, "")])),
        ("a name with a space", lines(&[(&a, "refs/heads/secret name")])),
        ("a second NUL", lines(&[(&a, "HEAD"), (&a, "refs/heads/secret-name\0x")])),
        ("a long name", lines(&[(&a, &format!("refs/heads/{}", "n".repeat(245)))])),
        ("not utf-8", [raw(&format!("0035{a} ")), b"refs/x\xff\n0000".to_vec()].concat()),
    ];
    for (what, bytes) in cases {
        let error = parse_advertisement(&bytes, Some(TYPE)).err();
        assert_eq!(error.as_ref().map(|error| error.code), Some("git_refs"), "{what}");
        let message = error.map_or_default(|error| error.message);
        assert!(!message.contains("secret") && !message.contains("refs/"), "{what}: {message}");
    }
    for content_type in [None, Some("text/plain"), Some("application/x-git-upload-pack-result")] {
        assert_eq!(code_of(&good, content_type), Some("git_refs"), "{content_type:?}");
    }
}

#[test]
fn an_empty_repo_has_no_default_branch() {
    for bytes in [body("agent=x", &[(ZERO, "capabilities^{}")]), body("", &[])] {
        let adv = read(&bytes);
        assert!(adv.refs.is_empty() && adv.peeled.is_empty() && adv.head.is_none());
        assert_eq!(default_pick(&adv).err(), Some("git_ref_not_found"));
    }
}

#[test]
fn a_symref_to_a_missing_ref_is_git_refs() {
    let a = sha('a');
    assert_eq!(code_of(&body(CAPS, &[(&a, "HEAD"), (&a, "refs/heads/other")]), Some(TYPE)), Some("git_refs"));
    assert_eq!(code_of(&body(CAPS, &[(ZERO, "capabilities^{}")]), Some(TYPE)), Some("git_refs"));
}

#[test]
fn the_pick_rules() {
    let [a, b, c, d, e, f] = ['a', 'b', 'c', 'd', 'e', 'f'].map(sha);
    let adv = read(&body(
        CAPS,
        &[
            (&a, "HEAD"),
            (&a, "refs/heads/main"),
            (&b, "refs/heads/dev"),
            (&c, "refs/heads/both"),
            (&d, "refs/pull/1/head"),
            (&sha('7'), "refs/merge-requests/1/head"),
            (&sha('8'), "refs/remotes/origin/x"),
            (&sha('6'), "refs/pull-requests/1/from"),
            (&sha('5'), "refs/notes/commits"),
            (&c, "refs/tags/both"),
            (&e, "refs/tags/ann"),
            (&f, "refs/tags/ann^{}"),
        ],
    ));
    assert_eq!(default_pick(&adv), Ok((a.clone(), PickedKind::Default("main".to_owned()))));
    assert_eq!(found(&adv, "dev"), Ok((b.clone(), PickedKind::Branch("dev".to_owned()))));
    assert_eq!(found(&adv, "refs/heads/both"), Ok((c.clone(), PickedKind::Branch("both".to_owned()))));
    assert_eq!(found(&adv, "ann"), Ok((f.clone(), PickedKind::Tag("ann".to_owned()))));
    assert_eq!(found(&adv, "refs/tags/ann"), Ok((f.clone(), PickedKind::Tag("ann".to_owned()))));
    assert_eq!(found(&adv, "both").err(), Some("git_ref_ambiguous"));
    for missing in ["nope", "HEAD", "refs/heads/nope", "heads/main"] {
        assert_eq!(found(&adv, missing).err(), Some("git_ref_not_found"), "{missing}");
    }
    for tip in [&a, &b, &c, &f] {
        let got = picked(&adv, tip);
        let seen = got.as_ref().map(|picked| (picked.sha.as_str(), picked.warnings.len(), picked.kind.clone()));
        assert_eq!(seen, Ok((tip.as_str(), 0, PickedKind::Sha)), "{tip}");
    }
    // A commit of no branch or tag: of no ref, of the refs that a forge fills with the commits of other people, of a
    // note ref, and the SHA of a tag object (no commit).
    for stranger in [&sha('9'), &d, &sha('7'), &sha('8'), &sha('6'), &sha('5'), &e] {
        let warnings = picked(&adv, stranger).map_or_default(|picked| picked.warnings);
        assert_eq!(warnings.len(), 1, "{stranger}");
        assert!(warnings.iter().all(|warning| warning.starts_with("git_sha_unadvertised: ")), "{warnings:?}");
    }
    // The reader takes a peeled line only after its tag; an advertisement that is built in code can have another, and
    // only the peeled commit of a tag counts.
    let mut built = read(&body(CAPS, &[(&a, "HEAD"), (&a, "refs/heads/main"), (&d, "refs/pull/1/head")]));
    for (name, digit) in [("refs/pull/1/head", '4'), ("refs/heads/main", '3')] {
        built.peeled.extend(Sha40::parse(&sha(digit)).ok().map(|peeled| (name.to_owned(), peeled)));
    }
    assert_eq!(built.peeled.len(), 2);
    for stranger in [sha('4'), sha('3')] {
        assert_eq!(picked(&built, &stranger).map_or_default(|picked| picked.warnings).len(), 1, "{stranger}");
    }
    // The branch keeps its own commit: a peeled entry replaces only the SHA of a tag.
    assert_eq!(picked(&built, &a).map(|picked| picked.warnings), Ok(Vec::new()));

    // A committish that was not parsed cannot reach a stranger ref either.
    for name in ["refs/pull/1/head", "refs/merge-requests/1/head", "refs/remotes/origin/x", "refs/pull-requests/1/from"] {
        let committish = Committish { selector: Selector::Ref(name.to_owned()), path: None };
        assert_eq!(pick(&adv, &committish).err().map(|error| error.code), Some("git_spec_unsupported"), "{name}");
    }

    // No symref: the `HEAD` line.
    let bare = read(&body("agent=x", &[(&b, "HEAD")]));
    assert_eq!(default_pick(&bare), Ok((b, PickedKind::Default("HEAD".to_owned()))));
}

/// The SHA, the tag and the version text of a `semver:` pick.
fn semver(adv: &Advertisement, range: &str) -> Result<(String, String, String), &'static str> {
    found(adv, &format!("semver:{range}")).map(|(id, kind)| match kind {
        PickedKind::Semver { tag, version } => (id, tag, version.as_str().to_owned()),
        other => (id, format!("{other:?}"), String::new()),
    })
}

#[test]
fn the_semver_pick() {
    let [a, b, c, d, e] = ['a', 'b', 'c', 'd', 'e'].map(sha);
    let adv = read(&body(
        "agent=x",
        &[
            (&a, "refs/heads/v9.0.0"),
            (&a, "refs/tags/v1.0.0"),
            (&b, "refs/tags/1.2.0"),
            (&c, "refs/tags/v1.3.0"),
            (&d, "refs/tags/v1.3.0^{}"),
            (&e, "refs/tags/v2.0.0-rc.1"),
            (&a, "refs/tags/vv3.0.0"),
            (&a, "refs/tags/=4.0.0"),
            (&a, "refs/tags/nightly"),
        ],
    ));
    let want = |id: &str, tag: &str, version: &str| Ok((id.to_owned(), tag.to_owned(), version.to_owned()));
    assert_eq!(semver(&adv, "^1.0"), want(&d, "v1.3.0", "1.3.0"));
    assert_eq!(semver(&adv, "~1.2"), want(&b, "1.2.0", "1.2.0"));
    assert_eq!(semver(&adv, "*"), want(&d, "v1.3.0", "1.3.0"), "no pre-release unless the range names it");
    assert_eq!(semver(&adv, ">=2.0.0-rc.0"), want(&e, "v2.0.0-rc.1", "2.0.0-rc.1"));
    assert_eq!(semver(&adv, "^3").err(), Some("git_no_version"));
    assert_eq!(semver(&adv, "^4").err(), Some("git_no_version"));

    let two = read(&body("agent=x", &[(&a, "refs/tags/1.0.0"), (&b, "refs/tags/v1.0.0")]));
    assert_eq!(semver(&two, "^1").err(), Some("git_ref_ambiguous"));
    let builds = read(&body("agent=x", &[(&a, "refs/tags/1.0.0+a"), (&b, "refs/tags/v1.0.0+b")]));
    assert_eq!(semver(&builds, "^1").err(), Some("git_ref_ambiguous"));
    // The message names the range of the spec, and no text of a tag.
    let marked = read(&body("agent=x", &[(&a, "refs/tags/1.0.0+secretmark"), (&b, "refs/tags/v1.0.0+secretmark")]));
    let message = Committish::parse("semver:^1").ok().and_then(|asked| pick(&marked, &asked).err()).map(|error| error.message);
    assert!(
        message.as_deref().is_some_and(|text| text.contains("^1") && !text.contains("secretmark") && !text.contains("1.0.0")),
        "{message:?}"
    );
    let same = read(&body("agent=x", &[(&a, "refs/tags/1.0.0"), (&a, "refs/tags/v1.0.0")]));
    assert_eq!(semver(&same, "^1"), want(&a, "1.0.0", "1.0.0"));
    // Two SHAs of a lower version do not matter.
    let lower = read(&body("agent=x", &[(&a, "refs/tags/1.0.0"), (&b, "refs/tags/v1.0.0"), (&c, "refs/tags/v1.1.0")]));
    assert_eq!(semver(&lower, "^1"), want(&c, "v1.1.0", "1.1.0"));
}

/// An advertisement of `count` branches.
fn branches(count: usize) -> Vec<u8> {
    let a = sha('a');
    let names: Vec<String> = (0..count).map(|index| format!("refs/heads/r{index:06}")).collect();
    let lines: Vec<(&str, &str)> = names.iter().map(|name| (a.as_str(), name.as_str())).collect();
    body("agent=x", &lines)
}

#[test]
fn the_limits() {
    assert_eq!((MAX_REFS, MAX_REFS_BYTES), (200_000, 16_777_216));
    assert_eq!(read(&branches(MAX_REFS)).refs.len(), MAX_REFS);
    assert_eq!(code_of(&branches(MAX_REFS + 1), Some(TYPE)), Some("git_refs"));
    let a = sha('a');
    let name = format!("refs/heads/{}", "n".repeat(244));
    assert_eq!(name.len(), 255);
    assert_eq!(read(&body("agent=x", &[(&a, &name)])).refs.len(), 1);
    assert_eq!(code_of(&body("agent=x", &[(&a, &format!("{name}n"))]), Some(TYPE)), Some("git_refs"));
    let big = vec![b'0'; usize::try_from(MAX_REFS_BYTES).unwrap_or_default() + 1];
    let error = parse_advertisement(&big, Some(TYPE)).err();
    assert!(error.as_ref().is_some_and(|error| error.code == "git_refs" && error.message.contains("16 MiB")), "{error:?}");
}
