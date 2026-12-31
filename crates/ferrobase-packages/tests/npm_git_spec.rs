//! Tests of the grammar of a git spec (lane git, Task 2).

use ferrobase_packages::npm::git::{Committish, ForgeForm, GitSpec, Selector, Sha40, SubPath};

const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

/// A spec as one tuple of texts: form, repo parts, selector, subdirectory.
fn seen(spec: &GitSpec) -> (String, String, String, Option<String>) {
    let form = match &spec.form {
        ForgeForm::Github => "github".to_owned(),
        ForgeForm::Gitlab => "gitlab".to_owned(),
        ForgeForm::Bitbucket => "bitbucket".to_owned(),
        ForgeForm::Url { http, host, port } => format!("{} {host} {port:?}", if *http { "http" } else { "https" }),
    };
    let selector = match &spec.committish.selector {
        Selector::Default => "default".to_owned(),
        Selector::Ref(name) => format!("ref {name}"),
        Selector::Sha(sha) => format!("sha {}", sha.as_str()),
        Selector::Semver(range) => format!("semver {}", range.as_str()),
    };
    (form, spec.parts.join("/"), selector, spec.committish.path.as_ref().map(SubPath::as_text))
}

#[test]
fn every_accepted_form_parses() {
    let with_sha = format!("github:a/b#{SHA}");
    let sha_selector = format!("sha {SHA}");
    let deep = format!("gitlab:{}repo", "g/".repeat(20));
    let deep_parts = format!("{}repo", "g/".repeat(20));
    let long = "p".repeat(100);
    let long_text = format!("github:a/{long}.git");
    let long_parts = format!("a/{long}");
    let table: [(&str, &str, &str, &str, Option<&str>); 23] = [
        ("github:Acme/CRM.GIT", "github", "Acme/CRM", "default", None),
        // An empty committish is the default branch, as for npm.
        ("github:a/b#", "github", "a/b", "default", None),
        ("git+https://h.example/a/b.Git", "https h.example None", "a/b", "default", None),
        ("github:acme/crm", "github", "acme/crm", "default", None),
        ("GitHub:Acme/CRM.git", "github", "Acme/CRM", "default", None),
        ("gitlab:group/sub/repo", "gitlab", "group/sub/repo", "default", None),
        ("BITBUCKET:acme/crm", "bitbucket", "acme/crm", "default", None),
        ("github:a/b#main", "github", "a/b", "ref main", None),
        (&with_sha, "github", "a/b", &sha_selector, None),
        ("github:a/b#semver:^1.2", "github", "a/b", "semver ^1.2", None),
        ("github:a/b#v1::path:packages/a", "github", "a/b", "ref v1", Some("packages/a")),
        ("github:a/b#path:a", "github", "a/b", "default", Some("a")),
        ("github:a/b#refs/tags/v1", "github", "a/b", "ref refs/tags/v1", None),
        ("github:a/b#feature/x_y-z.1", "github", "a/b", "ref feature/x_y-z.1", None),
        ("github:a/b#abcdef", "github", "a/b", "ref abcdef", None),
        (&deep, "gitlab", &deep_parts, "default", None),
        (&long_text, "github", &long_parts, "default", None),
        ("git+https://Example.COM/a/b.git#main", "https example.com None", "a/b", "ref main", None),
        // A port that is written stays in the form, also the default one: a built-in host refuses it.
        ("GIT+HTTPS://h.example:443/a/b", "https h.example Some(443)", "a/b", "default", None),
        ("git+https://h.example:8443/g/s/r", "https h.example Some(8443)", "g/s/r", "default", None),
        ("git+http://127.0.0.1:4000/a/b", "http 127.0.0.1 Some(4000)", "a/b", "default", None),
        ("git+http://[::1]:4000/a/b", "http [::1] Some(4000)", "a/b", "default", None),
        ("git+http://localhost/a/b#semver:1", "http localhost None", "a/b", "semver 1", None),
    ];
    for (text, form, parts, selector, path) in table {
        let parsed = GitSpec::parse_top(text);
        let got = parsed.as_ref().ok().and_then(Option::as_ref).map(seen);
        let want = (form.to_owned(), parts.to_owned(), selector.to_owned(), path.map(str::to_owned));
        assert_eq!(got, Some(want), "{text}: {:?}", parsed.as_ref().err());
        let Ok(Some(spec)) = parsed else { continue };
        assert_eq!(spec.text(), text);
        assert_eq!(spec.without_committish(), text.split('#').next().unwrap_or_default(), "{text}");
    }
}

#[test]
fn a_committish_has_one_stored_text() {
    let both = "v1::path:packages/a";
    let table =
        [("main", "main"), (SHA, SHA), ("semver:^1.2", "semver:^1.2"), (both, both), ("path:a::v1", "v1::path:a"), ("path:a", "path:a")];
    for (text, want) in table {
        assert_eq!(Committish::parse(text).ok().and_then(|parsed| parsed.text()), Some(want.to_owned()), "{text}");
    }
    let none = GitSpec::parse_top("github:a/b").ok().flatten().map(|spec| spec.committish.text());
    assert_eq!(none, Some(None), "the default branch with no path has no text");
    assert_eq!(Committish::parse("").ok().map(|parsed| parsed.text()), Some(None), "an empty committish has no text");
}

#[test]
fn a_sha40_is_forty_lower_hex() {
    assert_eq!(Sha40::parse(SHA).ok().map(|sha| sha.as_str().to_owned()), Some(SHA.to_owned()));
    for bad in ["", "abc1234", &SHA[1..], &format!("{SHA}0"), &SHA.to_uppercase(), &"g".repeat(40)] {
        assert_eq!(Sha40::parse(bad).err().map(|error| error.code), Some("git_spec"), "{bad}");
    }
}

#[test]
fn a_subpath_has_limits() {
    let parts = |count: usize| vec!["a"; count].join("/");
    assert_eq!(SubPath::parse(&parts(64)).ok().map(|path| path.parts().len()), Some(64));
    assert!(SubPath::parse(&"a".repeat(1024)).is_ok());
    for bad in ["", "/a", "a/", "a//b", ".", "a/..", "a\\b", "a b", &parts(65), &"a".repeat(1025)] {
        assert_eq!(SubPath::parse(bad).err().map(|error| error.code), Some("git_spec"), "{bad}");
    }
}

#[test]
fn every_refused_form_has_its_code() {
    let long_ref = format!("github:a/b#{}", "r".repeat(256));
    let long_part = format!("github:a/{}", "p".repeat(101));
    let groups = format!("gitlab:{}repo", "g/".repeat(21));
    let short_39 = format!("github:a/b#{}", &SHA[1..]);
    let table: Vec<(&str, &str)> = vec![
        ("git+ssh://h/r", "git_spec_unsupported"),
        ("ssh://h/r", "git_spec_unsupported"),
        ("git@h:r", "git_spec_unsupported"),
        ("git://h/r", "git_spec_unsupported"),
        ("GIT://h/r", "git_spec_unsupported"),
        ("git:h/r", "git_spec_unsupported"),
        ("git+rsync://h/a/b", "git_spec_unsupported"),
        ("gist:x", "git_spec_unsupported"),
        ("git+file:/x", "git_spec_unsupported"),
        ("git+http://example.com/a/b", "git_spec_unsupported"),
        ("git+https://u:p@h/a/b", "git_url_credentials"),
        ("git+https://token@h/a/b", "git_url_credentials"),
        ("git+https://h/a/b?x=1", "git_spec"),
        ("git+https://h/a%2Fb/c", "git_spec"),
        ("git+https://h%41/a/b", "git_spec"),
        ("git+https://h/a/../b/c", "git_spec"),
        ("git+https://h/a/./b", "git_spec"),
        ("git+https://h/a\\b/c", "git_spec"),
        ("git+https://h/a/b\t", "git_spec"),
        ("git+https://h/a/b/", "git_spec"),
        ("git+https://h/a", "git_spec"),
        ("git+https://h", "git_spec"),
        ("git+https:///a/b", "git_spec"),
        ("git+https://h_x/a/b", "git_spec"),
        ("git+https://h:0/a/b", "git_spec"),
        ("git+https://h:99999/a/b", "git_spec"),
        ("git+https://h:/a/b", "git_spec"),
        ("git+https://h./a/b", "git_spec"),
        ("git+https://h.example.:8443/a/b", "git_spec"),
        ("git+https://h..example/a/b", "git_spec"),
        ("git+http://localhost./a/b", "git_spec"),
        ("github:a", "git_spec"),
        ("github:a/b/c", "git_spec"),
        ("bitbucket:a/b/c", "git_spec"),
        ("gitlab:a", "git_spec"),
        (&groups, "git_spec"),
        ("github:a/b/", "git_spec"),
        ("github:../b", "git_spec"),
        ("github:a/..", "git_spec"),
        ("github:a/...git", "git_spec"),
        ("github:a/.git", "git_spec"),
        ("github:a/.GIT", "git_spec"),
        (&long_part, "git_spec"),
        ("github:a/b#main::", "git_spec"),
        ("github:a/b#abc1234", "git_spec"),
        (&short_39, "git_spec"),
        ("github:a/b#main::semver:^1", "git_spec"),
        ("github:a/b#main::dev", "git_spec"),
        ("github:a/b#path:a::path:b", "git_spec"),
        ("github:a/b#semver:", "git_spec"),
        ("github:a/b#semver:nope", "git_spec"),
        ("github:a/b#path:../x", "git_spec"),
        ("github:a/b#path:", "git_spec"),
        ("github:a/b#a..b", "git_spec"),
        ("github:a/b#a//b", "git_spec"),
        ("github:a/b#-x", "git_spec"),
        ("github:a/b#/x", "git_spec"),
        ("github:a/b#x.lock", "git_spec"),
        ("github:a/b#x^{}", "git_spec"),
        ("github:a/b#x#y", "git_spec"),
        (&long_ref, "git_spec"),
        ("github:a/b#refs/pull/1/head", "git_spec_unsupported"),
        ("github:a/b#refs/merge-requests/1/head", "git_spec_unsupported"),
        ("github:a/b#refs/remotes/origin/main", "git_spec_unsupported"),
        ("github:a/b#x::depth:1", "git_spec_unsupported"),
    ];
    for (text, code) in table {
        assert_eq!(GitSpec::parse_top(text).err().map(|error| error.code), Some(code), "{text}");
    }
}

#[test]
fn a_refusal_holds_no_text_of_the_spec() {
    for text in [
        "git+https://user:s3cret@h/a/b",
        "git+ssh://user:s3cret@h/a/b",
        "git@s3cret:r",
        "git+https://h/a/b?token=s3cret",
        "github:s3cret@h/b",
        "github:a/b#s3cret::depth:1",
        "github:a/b#semver:s3cret",
    ] {
        let message = GitSpec::parse_top(text).err().map(|error| error.message);
        assert!(message.as_deref().is_some_and(|message| !message.contains("s3cret")), "{text}: {message:?}");
    }
}

#[test]
fn a_text_with_no_git_prefix_is_not_a_top_level_git_spec() {
    for text in ["crm", "npm:crm", "@acme/crm", "a/b", "./a/b", "git", "git@1.0.0", "git@latest", "gitfoo@^1", "https://h/a/b"] {
        assert!(matches!(GitSpec::parse_top(text), Ok(None)), "{text}");
    }
}

#[test]
fn owner_repo_is_github_in_a_dependency_only() {
    let got = GitSpec::parse_dep("a/b").ok().flatten().map(|spec| seen(&spec));
    assert_eq!(got, Some(("github".to_owned(), "a/b".to_owned(), "default".to_owned(), None)));
    let got = GitSpec::parse_dep("Acme/.github#feature/x").ok().flatten().map(|spec| seen(&spec));
    assert_eq!(got, Some(("github".to_owned(), "Acme/.github".to_owned(), "ref feature/x".to_owned(), None)));
    assert!(matches!(GitSpec::parse_top("a/b"), Ok(None)));
    let prefixed = GitSpec::parse_dep("gitlab:a/b").ok().flatten().map(|spec| spec.form);
    assert_eq!(prefixed, Some(ForgeForm::Gitlab));
    for other in [
        "^1.2.0",
        "latest",
        "npm:a/b",
        "@scope/name",
        "./a",
        "../a",
        "/a",
        "~/a",
        ".a/b",
        "a/b/c",
        "file:a/b",
        "workspace:a/b",
        "https://h/a",
        "a#b/c",
    ] {
        assert!(matches!(GitSpec::parse_dep(other), Ok(None)), "{other}");
    }
    let refused = [("a b/c", "git_spec"), ("a/..", "git_spec"), ("a/b#abc1234", "git_spec"), ("git+ssh://h/a/b", "git_spec_unsupported")];
    for (text, code) in refused {
        assert_eq!(GitSpec::parse_dep(text).err().map(|error| error.code), Some(code), "{text}");
    }
}
