//! The HTTP fetcher of git and the fake forge (lane git, Task 4): the URLs of each kind, the token of each hop, the
//! confused deputy (R6), the hop rule, the redirects, the statuses, the caps, the errors and the permits.

use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use ferrobase_packages::npm::fake::{FakePackage, FakeRegistry, FakeVersion, HoldGate};
use ferrobase_packages::npm::git::fake::{FakeComment, FakeCommit, FakeForge, FakeGitRequest, FakeKind, FakeRepo};
use ferrobase_packages::npm::git::{Forge, GitRepo, GitSettings, GitSpec, HttpForge, MAX_REFS_BYTES, Sha40, Trust};
use ferrobase_packages::npm::{FetchError, HttpRegistry, NpmName, Registry, RegistrySettings};
use tokio::sync::Semaphore;
use zeroize::Zeroizing;

const HANG_GUARD: Duration = Duration::from_secs(60);
const LIMIT: u64 = 1024 * 1024;
const MAIN: &str = "1111111111111111111111111111111111111111";
const TAGGED: &str = "2222222222222222222222222222222222222222";
/// The object of the annotated tag `v1.0.0`; its commit is `TAGGED`.
const TAG_OBJECT: &str = "3333333333333333333333333333333333333333";
const TOKEN: &str = "forge-token-text";
const OTHER_TOKEN: &str = "other-forge-token";
const SIGNED: &str = "signed-secret-x";
const ADVERTISEMENT: &str = "application/x-git-upload-pack-advertisement";

fn commit(sha: &str) -> FakeCommit {
    FakeCommit {
        sha: sha.to_string(),
        files: vec![
            ("package.json".to_string(), format!("{{\"name\":\"crm\",\"version\":\"1.0.0\",\"sha\":\"{sha}\"}}").into_bytes()),
            ("lib/index.js".to_string(), b"module.exports = 1\n".to_vec()),
        ],
        comment: FakeComment::Sha,
    }
}

fn fake_repo(parts: &[&str]) -> FakeRepo {
    FakeRepo {
        parts: parts.iter().map(|part| (*part).to_string()).collect(),
        refs: vec![("refs/heads/main".to_string(), MAIN.to_string()), ("refs/tags/v1.0.0".to_string(), TAG_OBJECT.to_string())],
        peeled: vec![("refs/tags/v1.0.0".to_string(), TAGGED.to_string())],
        head: Some("refs/heads/main".to_string()),
        commits: vec![commit(MAIN), commit(TAGGED)],
    }
}

fn sha(text: &str) -> Sha40 {
    Sha40::parse(text).unwrap()
}

/// The settings that name each fake of `fakes` in `packages.gitHosts`, with the archive limit `limit`.
fn settings(fakes: &[&FakeForge], limit: u64) -> GitSettings {
    fakes.iter().fold(GitSettings::new(limit), |settings, fake| settings.with_host(&fake.host_item(), fake.kind().setting()).unwrap())
}

fn with_token(settings: GitSettings, fake: &FakeForge, token: &str) -> GitSettings {
    settings.with_token(&fake.host_item(), Zeroizing::new(token.to_string())).unwrap()
}

fn forge(settings: GitSettings) -> HttpForge {
    HttpForge::new(settings, Arc::new(Semaphore::new(2))).unwrap()
}

/// The repo `parts` of `fake`.
fn repo(fake: &FakeForge, parts: &[&str], forge: &HttpForge) -> GitRepo {
    let spec = GitSpec::parse_top(&format!("git+http://{}/{}", fake.host_item(), parts.join("/"))).unwrap().unwrap();
    GitRepo::of_spec(&spec, forge.settings()).unwrap()
}

fn refs_path(parts: &[&str]) -> String {
    format!("/{}.git/info/refs", parts.join("/"))
}

fn archive_path(kind: FakeKind, parts: &[&str], sha: &str) -> String {
    let joined = parts.join("/");
    match kind {
        FakeKind::GithubEnterprise => format!("/api/v3/repos/{joined}/tarball/{sha}"),
        FakeKind::Gitlab => format!("/api/v4/projects/{}/repository/archive.tar.gz", parts.join("%2F")),
        FakeKind::Gitea => format!("/api/v1/repos/{joined}/archive/{sha}.tar.gz"),
    }
}

fn codeload_path(parts: &[&str], sha: &str) -> String {
    format!("/codeload/{}/tar.gz/{sha}", parts.join("/"))
}

fn request(path: &str, authorized: bool, any_authorization: bool) -> FakeGitRequest {
    FakeGitRequest { path: path.to_string(), authorized, any_authorization }
}

fn code<T>(result: &Result<T, FetchError>) -> Option<&'static str> {
    result.as_ref().err().map(|error| error.code)
}

/// The `comment` of the pax global header of a gzip tar.
fn pax_comment(bytes: &[u8]) -> Option<String> {
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(bytes));
    let mut entries = archive.entries().unwrap();
    let mut first = entries.next()?.unwrap();
    let extensions = first.pax_extensions().unwrap()?;
    let comment = extensions.map(Result::unwrap).find(|extension| extension.key() == Ok("comment"))?;
    Some(comment.value().unwrap().to_string())
}

/// The paths of the entries of a gzip tar, but the pax global header.
fn entry_paths(bytes: &[u8]) -> Vec<String> {
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(bytes));
    archive
        .entries()
        .unwrap()
        .map(|entry| entry.unwrap())
        .filter(|entry| entry.header().entry_type() != tar::EntryType::XGlobalHeader)
        .map(|entry| String::from_utf8(entry.path_bytes().into_owned()).unwrap())
        .collect()
}

/// Each message of `errors` holds no token, no signed query and no hop path.
fn assert_clean(errors: &[FetchError]) {
    assert!(!errors.is_empty());
    for error in errors {
        for secret in [TOKEN, OTHER_TOKEN, SIGNED, "codeload", "?"] {
            assert!(!error.message.contains(secret), "{error}");
        }
    }
}

#[tokio::test]
async fn refs_and_an_archive_of_each_kind() {
    for (kind, parts) in [
        (FakeKind::GithubEnterprise, vec!["acme", "crm"]),
        (FakeKind::Gitlab, vec!["acme", "tools", "crm"]),
        (FakeKind::Gitea, vec!["acme", "crm"]),
    ] {
        let fake = FakeForge::start(kind, vec![fake_repo(&parts)]).await;
        let forge = forge(settings(&[&fake], LIMIT));
        let repo = repo(&fake, &parts, &forge);
        let refs = forge.refs(&repo, Trust::Trusted).await.unwrap();
        assert_eq!(refs.head.as_deref(), Some("refs/heads/main"), "{kind:?}");
        let listed: Vec<(&str, &str)> = refs.refs.iter().map(|(name, sha)| (name.as_str(), sha.as_str())).collect();
        assert_eq!(listed, [("HEAD", MAIN), ("refs/heads/main", MAIN), ("refs/tags/v1.0.0", TAG_OBJECT)], "{kind:?}");
        let peeled: Vec<(&str, &str)> = refs.peeled.iter().map(|(name, sha)| (name.as_str(), sha.as_str())).collect();
        assert_eq!(peeled, [("refs/tags/v1.0.0", TAGGED)], "{kind:?}");

        for commit in [MAIN, TAGGED] {
            let bytes = forge.archive(&repo, &sha(commit), Trust::Trusted).await.unwrap();
            assert_eq!(Some(&bytes), fake.archive_of(commit).as_ref(), "{kind:?}");
            assert_eq!(pax_comment(&bytes).as_deref(), Some(commit), "{kind:?}");
            let top = format!("crm-{commit}");
            assert_eq!(
                entry_paths(&bytes),
                [format!("{top}/"), format!("{top}/package.json"), format!("{top}/lib/"), format!("{top}/lib/index.js")]
            );
        }
        let expected = [
            request(&refs_path(&parts), false, false),
            request(&archive_path(kind, &parts, MAIN), false, false),
            request(&archive_path(kind, &parts, TAGGED), false, false),
        ];
        assert_eq!(fake.requests(), expected, "{kind:?}");
    }
}

#[tokio::test]
async fn a_private_repo_gets_its_token_on_its_own_origin_only() {
    let parts = ["acme", "crm"];
    let first = FakeForge::start_private(FakeKind::GithubEnterprise, vec![fake_repo(&parts)], TOKEN).await;
    let second = FakeForge::start(FakeKind::Gitea, vec![fake_repo(&parts)]).await;
    second.serve_codeload();
    first.redirect_archives(&second.url(), &format!("token={SIGNED}"));
    // The second forge is configured and has a token of its own: a redirect of the first still carries nothing.
    let settings = with_token(with_token(settings(&[&first, &second], LIMIT), &first, TOKEN), &second, OTHER_TOKEN);
    let forge = forge(settings);
    let repo = repo(&first, &parts, &forge);

    forge.refs(&repo, Trust::Trusted).await.unwrap();
    let bytes = forge.archive(&repo, &sha(MAIN), Trust::Trusted).await.unwrap();
    assert_eq!(Some(bytes), second.archive_of(MAIN));
    assert_eq!(
        first.requests(),
        [request(&refs_path(&parts), true, true), request(&archive_path(FakeKind::GithubEnterprise, &parts, MAIN), true, true)]
    );
    assert_eq!(second.requests(), [request(&codeload_path(&parts, MAIN), false, false)]);

    // The twin: with no token, the private forge refuses.
    let bare = HttpForge::new(self::settings(&[&first, &second], LIMIT), Arc::new(Semaphore::new(2))).unwrap();
    let result = bare.refs(&self::repo(&first, &parts, &bare), Trust::Trusted).await;
    assert_eq!(code(&result), Some("git_auth"));
    assert_eq!(first.requests()[2], request(&refs_path(&parts), false, false));
}

#[tokio::test]
async fn an_untrusted_fetch_sends_no_token_and_reaches_no_private_origin() {
    let parts = ["acme", "crm"];
    let fake = FakeForge::start_private(FakeKind::Gitlab, vec![fake_repo(&parts)], TOKEN).await;
    let forge = forge(with_token(settings(&[&fake], LIMIT), &fake, TOKEN));
    let repo = repo(&fake, &parts, &forge);
    forge.refs(&repo, Trust::Trusted).await.unwrap();
    forge.archive(&repo, &sha(MAIN), Trust::Trusted).await.unwrap();
    let trusted = [request(&refs_path(&parts), true, true), request(&archive_path(FakeKind::Gitlab, &parts, MAIN), true, true)];
    assert_eq!(fake.requests(), trusted);

    let mut errors = Vec::new();
    let refs = forge.refs(&repo, Trust::Untrusted).await.map(|_| ());
    let archive = forge.archive(&repo, &sha(MAIN), Trust::Untrusted).await.map(|_| ());
    for result in [refs, archive] {
        assert_eq!(code(&result), Some("git_host_unknown"));
        let error = result.unwrap_err();
        assert!(error.message.contains("a git dependency of a registry package may not reach a private host"), "{error}");
        errors.push(error);
    }
    assert_eq!(fake.requests(), trusted);
    assert_clean(&errors);

    // An origin of `packages.gitHosts` stays closed to an untrusted fetch also when `fetch.allowCidr` covers its address:
    // that setting is for all fetches, not a consent for a registry package (D7).
    let open = self::forge(with_token(settings(&[&fake], LIMIT), &fake, TOKEN).with_allow(vec!["127.0.0.0/8".parse().unwrap()]));
    let open_repo = self::repo(&fake, &parts, &open);
    let refs = open.refs(&open_repo, Trust::Untrusted).await.map(|_| ());
    let archive = open.archive(&open_repo, &sha(MAIN), Trust::Untrusted).await.map(|_| ());
    for result in [refs, archive] {
        assert_eq!(code(&result), Some("git_host_unknown"));
        let error = result.unwrap_err();
        assert!(error.message.contains("a git dependency of a registry package may not reach a private host"), "{error}");
    }
    assert_eq!(fake.requests(), trusted);
}

#[tokio::test]
async fn a_redirect_to_http_or_a_private_address_is_refused() {
    let parts = ["acme", "crm"];
    let fake = FakeForge::start(FakeKind::Gitea, vec![fake_repo(&parts)]).await;
    let other = FakeForge::start(FakeKind::Gitea, vec![fake_repo(&parts)]).await;
    other.serve_codeload();
    let public: IpAddr = "93.184.215.14".parse().unwrap();
    let forge = forge(settings(&[&fake], LIMIT).with_test_hosts(vec![("example.test".to_string(), public)]));
    let repo = repo(&fake, &parts, &forge);
    let mut errors = Vec::new();

    // https to a loopback port that `packages.gitHosts` does not name: not public.
    fake.redirect_archives(&format!("https://127.0.0.1:{}", other.port()), "q=1");
    let result = forge.archive(&repo, &sha(MAIN), Trust::Trusted).await;
    assert_eq!(code(&result), Some("git_fetch_failed"));
    let error = result.unwrap_err();
    assert!(error.message.contains("not public"), "{error}");
    errors.push(error);

    // http to it, and http to a public host: not TLS.
    for to in [other.url(), "http://example.test".to_string()] {
        fake.redirect_archives(&to, "q=1");
        let result = forge.archive(&repo, &sha(MAIN), Trust::Trusted).await;
        assert_eq!(code(&result), Some("git_not_tls"), "{to}");
        errors.extend(result.err());
    }
    // A hop with a user.
    fake.redirect_archives(&format!("http://user@127.0.0.1:{}", fake.port()), "q=1");
    let result = forge.archive(&repo, &sha(MAIN), Trust::Trusted).await;
    assert_eq!(code(&result), Some("git_url_credentials"));
    errors.extend(result.err());
    // A hop host with a `.` at the end (the host of DNS, but another origin text) or an empty label, before each other
    // rule of the hop. The untrusted twin of this rule is the unit test of `check_hop`: no untrusted fetch can start on
    // a fake forge, which serves no TLS.
    for to in [format!("http://localhost.:{}", other.port()), format!("https://git..example.test:{}", other.port())] {
        fake.redirect_archives(&to, "q=1");
        let result = forge.archive(&repo, &sha(MAIN), Trust::Trusted).await;
        assert_eq!(code(&result), Some("git_fetch_failed"), "{to}");
        let error = result.unwrap_err();
        assert!(error.message.contains("a hop host with an empty label or a '.' at the end is refused"), "{error}");
        errors.push(error);
    }
    assert!(other.requests().is_empty());
    assert_clean(&errors);

    // The twin: the same redirect to a configured origin is followed.
    let open = self::forge(settings(&[&fake, &other], LIMIT));
    fake.redirect_archives(&other.url(), "q=1");
    let bytes = open.archive(&self::repo(&fake, &parts, &open), &sha(MAIN), Trust::Trusted).await.unwrap();
    assert_eq!(Some(bytes), other.archive_of(MAIN));
}

#[tokio::test]
async fn six_redirects_are_too_many() {
    let parts = ["acme", "crm"];
    let fake = FakeForge::start(FakeKind::Gitea, vec![fake_repo(&parts)]).await;
    fake.serve_codeload();
    let forge = forge(settings(&[&fake], LIMIT));
    let repo = repo(&fake, &parts, &forge);
    // Each chain: the archive path, then `count - 1` more paths, then the codeload path.
    for (commit, count, prefix) in [(MAIN, 5, "/five"), (TAGGED, 6, "/six")] {
        let mut from = archive_path(FakeKind::Gitea, &parts, commit);
        for step in 1..count {
            let to = format!("{prefix}/{step}");
            fake.redirect(&from, &to);
            from = to;
        }
        fake.redirect(&from, &codeload_path(&parts, commit));
    }
    let bytes = forge.archive(&repo, &sha(MAIN), Trust::Trusted).await.unwrap();
    assert_eq!(Some(bytes), fake.archive_of(MAIN));
    let result = forge.archive(&repo, &sha(TAGGED), Trust::Trusted).await;
    assert_eq!(code(&result), Some("git_fetch_failed"));
    let error = result.unwrap_err();
    assert!(error.message.contains("too many redirects"), "{error}");
    assert_clean(&[error]);
}

#[tokio::test]
async fn the_status_codes() {
    let parts = ["acme", "crm"];
    let fake = FakeForge::start(FakeKind::Gitea, vec![fake_repo(&parts)]).await;
    let forge = forge(settings(&[&fake], LIMIT));
    let repo = repo(&fake, &parts, &forge);
    let mut errors = Vec::new();
    for (status, expected) in [(401, "git_auth"), (403, "git_auth"), (404, "git_not_found"), (500, "git_fetch_failed")] {
        fake.answer(&refs_path(&parts), status);
        fake.answer(&archive_path(FakeKind::Gitea, &parts, MAIN), status);
        let refs = forge.refs(&repo, Trust::Trusted).await.map(|_| ());
        let archive = forge.archive(&repo, &sha(MAIN), Trust::Trusted).await.map(|_| ());
        for (result, what) in [(refs, "the refs of"), (archive, "the archive of")] {
            assert_eq!(code(&result), Some(expected), "{status}");
            let error = result.unwrap_err();
            assert!(error.message.starts_with(&format!("{what} {}/acme/crm", fake.host_item())), "{error}");
            errors.push(error);
        }
    }
    assert!(errors[4].message.ends_with("no such repo or commit, or it is private: set packages.gitTokens"), "{}", errors[4]);
    assert_clean(&errors);
}

#[tokio::test]
async fn the_caps() {
    let parts = ["acme", "crm"];
    let fake = FakeForge::start(FakeKind::Gitea, vec![fake_repo(&parts)]).await;
    let forge = forge(settings(&[&fake], 4096));
    let repo = repo(&fake, &parts, &forge);
    let cap = usize::try_from(MAX_REFS_BYTES).unwrap();

    fake.refs_body(vec![b'0'; cap + 1], ADVERTISEMENT);
    assert_eq!(code(&forge.refs(&repo, Trust::Trusted).await), Some("git_too_large"));
    // The twin: a body of the cap is read, and then refused as a bad advertisement.
    fake.refs_body(vec![b'0'; cap], ADVERTISEMENT);
    assert_eq!(code(&forge.refs(&repo, Trust::Trusted).await), Some("git_refs"));
    fake.refs_body(b"001e# service=git-upload-pack\n00000000".to_vec(), "text/plain");
    assert_eq!(code(&forge.refs(&repo, Trust::Trusted).await), Some("git_refs"));
    fake.refs_body(b"001e# service=git-upload-pack\n00000000".to_vec(), ADVERTISEMENT);
    assert!(forge.refs(&repo, Trust::Trusted).await.unwrap().refs.is_empty());

    fake.replace_archive(MAIN, vec![7; 4097]);
    assert_eq!(code(&forge.archive(&repo, &sha(MAIN), Trust::Trusted).await), Some("git_too_large"));
    fake.replace_archive(MAIN, vec![7; 4096]);
    assert_eq!(forge.archive(&repo, &sha(MAIN), Trust::Trusted).await.unwrap(), vec![7; 4096]);
}

#[tokio::test]
async fn an_error_never_holds_the_signed_query() {
    let parts = ["acme", "crm"];
    let first = FakeForge::start(FakeKind::GithubEnterprise, vec![fake_repo(&parts)]).await;
    let second = FakeForge::start(FakeKind::Gitea, vec![fake_repo(&parts)]).await;
    second.serve_codeload();
    second.answer(&codeload_path(&parts, MAIN), 500);
    first.redirect_archives(&second.url(), &format!("token={SIGNED}"));
    let forge = forge(settings(&[&first, &second], LIMIT));
    let result = forge.archive(&repo(&first, &parts, &forge), &sha(MAIN), Trust::Trusted).await;
    assert_eq!(code(&result), Some("git_fetch_failed"));
    assert_eq!(second.requests(), [request(&codeload_path(&parts, MAIN), false, false)]);
    let error = result.unwrap_err();
    assert!(!format!("{error:?}").contains(SIGNED), "{error:?}");
    assert_clean(&[error]);
}

/// The token and the signed query are in no log event, also at `trace`, and in no `Debug` text.
#[tokio::test]
async fn the_token_and_the_signed_query_are_in_no_log() {
    let parts = ["acme", "crm"];
    let first = FakeForge::start_private(FakeKind::GithubEnterprise, vec![fake_repo(&parts)], TOKEN).await;
    let second = FakeForge::start(FakeKind::Gitea, vec![fake_repo(&parts)]).await;
    second.serve_codeload();
    first.redirect_archives(&second.url(), &format!("token={SIGNED}"));
    let forge = forge(with_token(settings(&[&first, &second], LIMIT), &first, TOKEN));
    let repo = repo(&first, &parts, &forge);
    let (captured, ()) = ferrobase_testlog::capture_async(async {
        forge.refs(&repo, Trust::Trusted).await.unwrap();
        forge.archive(&repo, &sha(MAIN), Trust::Trusted).await.unwrap();
        second.answer(&codeload_path(&parts, MAIN), 500);
        assert!(forge.archive(&repo, &sha(MAIN), Trust::Trusted).await.is_err());
    })
    .await;
    let fetches = captured.events_named("git_fetch");
    assert_eq!(fetches.len(), 2);
    assert_eq!(fetches[0].field("repo"), Some(repo.label().as_str()));
    let texts = captured
        .events
        .iter()
        .flat_map(|event| {
            std::iter::once(&event.message).chain(event.fields.values()).chain(event.spans.iter().flat_map(|(_, fields)| fields.values()))
        })
        .chain(captured.spans.iter().flat_map(|span| span.fields.values()));
    for text in texts {
        assert!(!text.contains(TOKEN) && !text.contains(SIGNED), "{text}");
    }
    for text in [format!("{forge:?}"), format!("{:?}", forge.settings()), format!("{repo:?}")] {
        assert!(!text.contains(TOKEN), "{text}");
    }
}

/// Waits until a request of each of `gates` has come.
async fn reached(gates: &[HoldGate]) {
    for gate in gates {
        tokio::time::timeout(HANG_GUARD, gate.reached()).await.expect("a held request did not come");
    }
}

#[tokio::test]
async fn the_permits() {
    let names: Vec<String> = (0..5).map(|index| format!("r{index}")).collect();
    let parts: Vec<[&str; 2]> = names.iter().map(|name| ["acme", name.as_str()]).collect();
    let fake = FakeForge::start(FakeKind::Gitea, parts.iter().map(|parts| fake_repo(parts)).collect()).await;
    let forge = Arc::new(forge(settings(&[&fake], LIMIT)));
    let mut gates: Vec<HoldGate> = parts.iter().map(|parts| fake.hold(&refs_path(parts))).collect();
    let spawn_refs = |parts: &[&str]| {
        let (forge, repo) = (forge.clone(), repo(&fake, parts, &forge));
        ferrobase_spawn::spawn(async move { forge.refs(&repo, Trust::Trusted).await.map(|_| ()) })
    };
    let mut tasks: Vec<_> = parts[..4].iter().map(|parts| spawn_refs(parts)).collect();
    reached(&gates[..4]).await;
    // Four held fetches hold each refs permit: a fifth waits for one of them.
    assert_eq!(forge.refs_permits_available(), 0);
    tasks.push(spawn_refs(&parts[4]));
    gates.remove(0).release();
    reached(&gates[3..]).await;
    assert_eq!(fake.requests().len(), 5);
    for gate in gates {
        gate.release();
    }
    for task in tasks {
        assert_eq!(task.await.unwrap(), Ok(()));
    }

    // The archives take the two tarball permits of the npm client.
    let version =
        FakeVersion { version: "1.0.0".to_string(), files: vec![("package.json".to_string(), b"{}".to_vec())], ..FakeVersion::default() };
    let registry_fake =
        FakeRegistry::start(vec![FakePackage { name: "debug".to_string(), versions: vec![version], ..FakePackage::default() }]).await;
    let registry = Arc::new(HttpRegistry::new(RegistrySettings::new(&registry_fake.url(), None, LIMIT).unwrap()).unwrap());
    let forge = Arc::new(HttpForge::new(settings(&[&fake], LIMIT), registry.tarball_permits()).unwrap());
    let repo = repo(&fake, &parts[0], &forge);
    let tarball_path = "/-/t/debug/1.0.0.tgz";
    let mut gates = vec![
        registry_fake.hold(tarball_path),
        fake.hold(&archive_path(FakeKind::Gitea, &parts[0], MAIN)),
        fake.hold(&archive_path(FakeKind::Gitea, &parts[0], TAGGED)),
    ];
    let tarball_url = format!("{}{}", registry_fake.url().trim_end_matches('/'), tarball_path);
    let tarball = {
        let registry = registry.clone();
        ferrobase_spawn::spawn(async move { registry.tarball(&NpmName::parse("debug").unwrap(), &tarball_url).await.map(|_| ()) })
    };
    let spawn_archive = |commit: &'static str| {
        let (forge, repo) = (forge.clone(), repo.clone());
        ferrobase_spawn::spawn(async move { forge.archive(&repo, &sha(commit), Trust::Trusted).await.map(|_| ()) })
    };
    let mut archives = vec![spawn_archive(MAIN)];
    reached(&gates[..2]).await;
    // One tarball and one archive hold both permits of the npm client.
    assert_eq!(registry.tarball_permits().available_permits(), 0);
    archives.push(spawn_archive(TAGGED));
    gates.remove(0).release();
    reached(&gates[1..]).await;
    for gate in gates {
        gate.release();
    }
    assert_eq!(tarball.await.unwrap(), Ok(()));
    for task in archives {
        assert_eq!(task.await.unwrap(), Ok(()));
    }
}
