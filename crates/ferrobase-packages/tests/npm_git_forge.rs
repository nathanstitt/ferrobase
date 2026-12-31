//! Tests of the forge kinds, the URLs of a repo and the scope of a token (lane git, Task 3). The header values are tested
//! in `npm/git/forge.rs`: their builder is not public.

use std::collections::BTreeSet;

use ferrobase_packages::npm::git::{ForgeKind, GitRepo, GitSettings, GitSpec, Sha40, SubPath, Trust};
use url::Url;
use zeroize::Zeroizing;

const SHA: &str = "0123456789abcdef0123456789abcdef01234567";
const TOKEN: &str = "s3cr3t-token-text";
/// The configured hosts of these tests, one for each kind and each scheme.
const HOSTS: [(&str, &str); 5] = [
    ("ghe.example", "github-enterprise"),
    ("lab.example:8443", "gitlab"),
    ("git.example", "gitea"),
    ("127.0.0.1:4000", "gitea"),
    ("[::1]:4000", "gitlab"),
];

fn sha() -> Sha40 {
    Sha40::parse(SHA).unwrap()
}

fn settings() -> GitSettings {
    HOSTS.iter().fold(GitSettings::new(1024), |settings, (host, kind)| settings.with_host(host, kind).unwrap())
}

/// The settings of [`settings`] with one token, of its own text, for each host of `hosts`.
fn with_tokens(hosts: &[&str]) -> GitSettings {
    hosts.iter().fold(settings(), |settings, host| settings.with_token(host, Zeroizing::new(format!("token of {host}"))).unwrap())
}

fn spec(text: &str) -> GitSpec {
    GitSpec::parse_top(text).unwrap().unwrap()
}

fn repo(text: &str) -> GitRepo {
    GitRepo::of_spec(&spec(text), &settings()).unwrap()
}

fn url(text: &str) -> Url {
    Url::parse(text).unwrap()
}

/// Refs URL, archive URL with no token, archive URL with a token.
fn urls(repo: &GitRepo) -> [String; 3] {
    [repo.refs_url(), repo.archive_url(&sha(), false), repo.archive_url(&sha(), true)].map(String::from)
}

#[test]
fn the_urls_of_each_kind() {
    let refs = "info/refs?service=git-upload-pack";
    let table: [(&str, &str, String); 7] = [
        ("github:Acme/CRM", "https://github.com/acme/crm.git", "github".to_owned()),
        (
            "git+https://ghe.example/Acme/CRM",
            "https://ghe.example/Acme/CRM.git",
            format!("https://ghe.example/api/v3/repos/Acme/CRM/tarball/{SHA}"),
        ),
        (
            "git+https://lab.example:8443/a/b/c",
            "https://lab.example:8443/a/b/c.git",
            format!("https://lab.example:8443/api/v4/projects/a%2Fb%2Fc/repository/archive.tar.gz?sha={SHA}"),
        ),
        (
            "gitlab:a/b",
            "https://gitlab.com/a/b.git",
            format!("https://gitlab.com/api/v4/projects/a%2Fb/repository/archive.tar.gz?sha={SHA}"),
        ),
        ("bitbucket:Acme/CRM", "https://bitbucket.org/acme/crm.git", format!("https://bitbucket.org/acme/crm/get/{SHA}.tar.gz")),
        (
            "git+https://git.example/Acme/CRM.git",
            "https://git.example/Acme/CRM.git",
            format!("https://git.example/api/v1/repos/Acme/CRM/archive/{SHA}.tar.gz"),
        ),
        (
            "git+http://127.0.0.1:4000/a/b",
            "http://127.0.0.1:4000/a/b.git",
            format!("http://127.0.0.1:4000/api/v1/repos/a/b/archive/{SHA}.tar.gz"),
        ),
    ];
    for (text, base, archive) in table {
        let [seen_refs, plain, with_token] = urls(&repo(text));
        assert_eq!(seen_refs, format!("{base}/{refs}"), "{text}");
        let expected = if archive == "github" {
            [format!("https://codeload.github.com/acme/crm/tar.gz/{SHA}"), format!("https://api.github.com/repos/acme/crm/tarball/{SHA}")]
        } else {
            [archive.clone(), archive]
        };
        assert_eq!([plain, with_token], expected, "{text}");
    }
    // RL7: a loopback host of the settings uses http, whatever the spec says.
    assert_eq!(repo("git+https://[::1]:4000/a/b").refs_url().as_str(), format!("http://[::1]:4000/a/b.git/{refs}"));
}

#[test]
fn one_repo_has_one_identity() {
    let identity = |text: &str| repo(text).identity(&sha(), None).unwrap().text();
    let texts: BTreeSet<String> = ["github:Acme/CRM", "git+https://github.com/acme/crm.git", "git+https://GitHub.com/ACME/Crm.GIT"]
        .into_iter()
        .map(identity)
        .chain([GitRepo::of_spec(&GitSpec::parse_dep("acme/crm").unwrap().unwrap(), &settings())
            .unwrap()
            .identity(&sha(), None)
            .unwrap()
            .text()])
        .collect();
    assert_eq!(texts, BTreeSet::from([format!("github.com/acme/crm#{SHA}")]));
    assert_eq!(identity("bitbucket:Acme/CRM"), format!("bitbucket.org/acme/crm#{SHA}"));
    assert_eq!(identity("gitlab:Group/Sub/Repo"), format!("gitlab.com/Group/Sub/Repo#{SHA}"));
    assert_eq!(identity("git+https://ghe.example/Acme/CRM"), format!("ghe.example/Acme/CRM#{SHA}"));
    assert_eq!(identity("git+https://git.example/Acme/CRM"), format!("git.example/Acme/CRM#{SHA}"));

    let path = SubPath::parse("packages/a").unwrap();
    let made = repo("git+https://lab.example:8443/A/b").identity(&sha(), Some(&path)).unwrap();
    assert_eq!(made.text(), format!("lab.example:8443/A/b#{SHA}::path:packages/a"));
    // R1: the fetch of a lock row is built again from its identity and the settings in force.
    let again = GitRepo::of_identity(&made, &settings()).unwrap();
    assert_eq!(again.label(), "lab.example:8443/A/b");
    assert_eq!(urls(&again), urls(&repo("git+https://lab.example:8443/A/b")));
    let gone = GitRepo::of_identity(&made, &GitSettings::new(1024));
    assert_eq!(gone.err().map(|error| error.code), Some("git_host_unknown"));
}

#[test]
fn the_host_check_runs_first() {
    let code = |text: &str| GitRepo::of_spec(&spec(text), &settings()).err().map(|error| error.code);
    for text in [
        "git+https://github.com:8443/a/b",
        // The default port too: a built-in host takes no explicit port.
        "git+https://github.com:443/a/b",
        "git+https://GitHub.com:443/ACME/Crm.GIT",
        "git+https://gitlab.com:80/a/b",
        "git+https://bitbucket.org:444/a/b",
        // A wrong port is told before a wrong part count.
        "git+https://github.com:8443/a/b/c",
        "git+https://unknown.example/a/b",
        "git+https://unknown.example/a/b/c",
        "git+https://git.example:8443/a/b",
        "git+https://lab.example/a/b",
        "git+http://127.0.0.1:9/a/b",
        "git+https://api.github.com/a/b",
    ] {
        assert_eq!(code(text), Some("git_host_unknown"), "{text}");
    }
    for text in ["git+https://github.com/a/b/c", "git+https://git.example/a/b/c", "git+https://ghe.example/a/b/c"] {
        assert_eq!(code(text), Some("git_spec"), "{text}");
    }
    assert_eq!(code(&format!("git+https://lab.example:8443/{}r", "g/".repeat(20))), None);
    // RL7: `git+http` to a host that is not loopback is refused by the parse, before any host check.
    let settings = GitSettings::new(1).with_host("git.example", "gitea").unwrap();
    assert!(GitRepo::of_spec(&spec("git+https://git.example/a/b"), &settings).is_ok());
    assert_eq!(GitSpec::parse_top("git+http://git.example/a/b").err().map(|error| error.code), Some("git_spec_unsupported"));
}

/// The token of one hop of `repo`, as text.
fn hop<'a>(repo: &GitRepo, settings: &'a GitSettings, to: &str, trust: Trust) -> Option<&'a str> {
    repo.token_for_hop(settings, &url(to), trust).map(|token| token.as_str())
}

#[test]
fn the_token_goes_only_to_its_forge() {
    // `api.github.com` and `codeload.github.com` cannot have a token item: they are no git host.
    let settings = with_tokens(&["github.com", "ghe.example", "git.example", "127.0.0.1:4000"]);
    for host in ["api.github.com", "codeload.github.com"] {
        assert!(settings.clone().with_token(host, Zeroizing::new("t".to_owned())).is_err(), "{host}");
    }
    let github = repo("github:a/b");
    let own = Some("token of github.com");
    for to in ["https://github.com/a/b.git/info/refs", "https://api.github.com/repos/a/b/tarball/x", "https://API.github.com:443/"] {
        assert_eq!(hop(&github, &settings, to, Trust::Trusted), own, "{to}");
        assert_eq!(hop(&github, &settings, to, Trust::Untrusted), None, "{to}");
    }
    for to in [
        "https://codeload.github.com/a/b/tar.gz/x?token=y",
        "http://github.com/a/b",
        "http://api.github.com/a/b",
        "http://github.com:443/a/b",
        "https://github.com:8443/a/b",
        "https://api.github.com:8443/a/b",
        "https://github.com./a/b",
        "https://api.github.com.evil.example/a/b",
        "https://ghe.example/a/b",
        "https://git.example/a/b",
    ] {
        assert_eq!(hop(&github, &settings, to, Trust::Trusted), None, "{to}");
    }

    // The pair is of the built-in host only, and goes one way.
    let enterprise = repo("git+https://ghe.example/a/b");
    assert_eq!(hop(&enterprise, &settings, "https://ghe.example/api/v3/x", Trust::Trusted), Some("token of ghe.example"));
    for to in ["https://github.com/a/b", "https://api.github.com/a/b", "https://codeload.ghe.example/a/b", "http://ghe.example/a/b"] {
        assert_eq!(hop(&enterprise, &settings, to, Trust::Trusted), None, "{to}");
    }

    let gitea = repo("git+https://git.example/a/b");
    assert_eq!(hop(&gitea, &settings, "https://git.example/x", Trust::Trusted), Some("token of git.example"));
    assert_eq!(hop(&gitea, &settings, "https://ghe.example/x", Trust::Trusted), None);

    let local = repo("git+http://127.0.0.1:4000/a/b");
    assert_eq!(hop(&local, &settings, "http://127.0.0.1:4000/x", Trust::Trusted), Some("token of 127.0.0.1:4000"));
    for to in ["https://127.0.0.1:4000/x", "http://127.0.0.1:4001/x", "http://localhost:4000/x", "http://[::1]:4000/x"] {
        assert_eq!(hop(&local, &settings, to, Trust::Trusted), None, "{to}");
    }

    // A forge with no token of its own host gets none, also not the token of another host.
    assert_eq!(hop(&repo("gitlab:a/b"), &settings, "https://gitlab.com/x", Trust::Trusted), None);

    let origins = |repo: &GitRepo| repo.origins().into_iter().collect::<BTreeSet<_>>();
    assert_eq!(origins(&github), BTreeSet::from([("https", "api.github.com".to_owned(), 443), ("https", "github.com".to_owned(), 443)]));
    assert_eq!(origins(&local), BTreeSet::from([("http", "127.0.0.1".to_owned(), 4000)]));
}

#[test]
fn a_port_that_is_the_default_is_no_part_of_a_host() {
    let settings = GitSettings::new(1)
        .with_host("Git.Example:443", "gitea")
        .and_then(|settings| settings.with_host("localhost:80", "gitea"))
        .and_then(|settings| settings.with_token("git.example", Zeroizing::new("t".to_owned())))
        .unwrap();
    let remote = GitRepo::of_spec(&spec("git+https://git.example/a/b"), &settings).unwrap();
    assert_eq!(remote.label(), "git.example/a/b");
    assert_eq!(hop(&remote, &settings, "https://git.example/x", Trust::Trusted), Some("t"));
    assert_eq!(
        GitRepo::of_spec(&spec("git+http://localhost/a/b"), &settings).unwrap().refs_url().as_str(),
        "http://localhost/a/b.git/info/refs?service=git-upload-pack"
    );
}

#[test]
fn only_a_configured_origin_is_open() {
    let settings = settings();
    let repo = repo("github:a/b");
    for to in ["https://ghe.example/x", "https://lab.example:8443/x", "http://127.0.0.1:4000/x", "http://[::1]:4000/x"] {
        assert!(repo.is_open_origin(&settings, &url(to)), "{to}");
    }
    for to in [
        "https://github.com/x",
        "http://ghe.example/x",
        "https://ghe.example:8443/x",
        "https://lab.example/x",
        "https://127.0.0.1:4000/x",
        "http://127.0.0.1:4001/x",
        "https://codeload.ghe.example/x",
    ] {
        assert!(!repo.is_open_origin(&settings, &url(to)), "{to}");
    }
}

#[test]
fn the_kinds() {
    use ForgeKind::{Bitbucket, Gitea, Github, GithubEnterprise, Gitlab};
    assert_eq!(
        ["github-enterprise", "gitlab", "gitea", "github", "bitbucket", "GitLab", ""].map(ForgeKind::parse_configured),
        [Some(GithubEnterprise), Some(Gitlab), Some(Gitea), None, None, None, None]
    );
    let all = [Github, GithubEnterprise, Gitlab, Bitbucket, Gitea];
    assert_eq!(all.map(ForgeKind::requires_pax_comment), [true, true, true, false, true]);
    assert_eq!(all.map(ForgeKind::folds_case), [true, false, false, true, false]);
}

#[test]
fn settings_refuse_bad_items() {
    let refused = |result: Result<GitSettings, ferrobase_packages::npm::NpmError>, what: &str| {
        let error = result.err();
        assert_eq!(error.as_ref().map(|error| error.code), Some("invalid_config"), "{what}");
        assert!(!format!("{error:?}").contains(TOKEN), "{what}");
    };
    let host = |item: &str, kind: &str| GitSettings::new(1).with_host(item, kind);
    for built_in in ["github.com", "GitHub.com", "gitlab.com:8443", "bitbucket.org:443"] {
        refused(host(built_in, "gitea"), built_in);
    }
    for kind in ["github", "bitbucket", "Gitea", "", TOKEN] {
        refused(host("git.example", kind), kind);
    }
    let token_in_url = format!("u:{TOKEN}@git.example");
    for bad in [
        "",
        "a/b",
        "https://git.example",
        "git.example:0",
        "git.example:99999",
        "a_b.example",
        "[::ffff:127.0.0.1]",
        &token_in_url,
        "git.example.",
        "git.example.:8443",
        "git..example",
    ] {
        refused(host(bad, "gitea"), bad);
    }
    refused(host("git.example", "gitea").and_then(|settings| settings.with_host("GIT.example:443", "gitlab")), "a host twice");

    let token = || Zeroizing::new(TOKEN.to_owned());
    for bad in ["", "a/b", "git.example:0", &token_in_url, "git.example."] {
        refused(GitSettings::new(1).with_token(bad, token()), bad);
    }
    refused(
        GitSettings::new(1).with_token("github.com", token()).and_then(|settings| settings.with_token("GitHub.com:443", token())),
        "a token twice",
    );
    // A token of a host that is not built in and has no item of `packages.gitHosts` is never used: it is refused.
    for unknown in ["gitub.com", "github.com:8443", "other.example", "git.example:8443"] {
        refused(host("git.example", "gitea").and_then(|settings| settings.with_token(unknown, token())), unknown);
    }
    assert!(host("git.example:443", "gitea").and_then(|settings| settings.with_token("GIT.example", token())).is_ok());
}

/// The secret store keys an item of `packages.gitTokens` as the settings do: a loopback host has the default port 80, any
/// other host 443, so `localhost:443` and `localhost` are two hosts, and `h.example:80` and `h.example` too.
#[test]
fn a_token_item_has_the_key_of_its_host() {
    use ferrobase_packages::npm::git::git_token_key;
    let table = [
        ("GitHub.com", Some("github.com")),
        ("github.com:443", Some("github.com")),
        ("h.example:80", Some("h.example:80")),
        ("h.example:8443", Some("h.example:8443")),
        ("localhost", Some("localhost")),
        ("localhost:80", Some("localhost")),
        ("localhost:443", Some("localhost:443")),
        ("127.0.0.1:4000", Some("127.0.0.1:4000")),
        ("h.example.", None),
        ("a/b", None),
    ];
    for (item, key) in table {
        assert_eq!(git_token_key(item).as_deref(), key, "{item}");
    }
}

#[test]
fn debug_shows_no_token() {
    let settings = settings().with_token("git.example", Zeroizing::new(TOKEN.to_owned())).unwrap();
    let text = format!("{settings:?}");
    assert!(text.contains("git.example") && text.contains("Gitea"), "{text}");
    assert!(!text.contains(TOKEN), "{text}");
    let repo = GitRepo::of_spec(&spec("git+https://git.example/a/b"), &settings).unwrap();
    assert!(!format!("{repo:?}").contains(TOKEN));
}
