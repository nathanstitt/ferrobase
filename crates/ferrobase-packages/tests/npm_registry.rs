//! The npm registry client and the fake registry (plan 4g, Task 4): the fact B9 (Q9) and RG1-RG7.

use std::net::IpAddr;
use std::sync::Arc;

use ferrobase_packages::npm::fake::{FakePackage, FakeRegistry, FakeRequest, FakeVersion, tgz};
use ferrobase_packages::npm::{FetchError, HttpRegistry, Integrity, NpmName, Registry, RegistrySettings};
use zeroize::Zeroizing;

const LIMIT: u64 = 1024 * 1024;

fn name(text: &str) -> NpmName {
    NpmName::parse(text).unwrap()
}

fn token(text: &str) -> Zeroizing<String> {
    Zeroizing::new(text.to_string())
}

fn files(package: &str, version: &str) -> Vec<(String, Vec<u8>)> {
    vec![
        ("package.json".to_string(), format!("{{\"name\":\"{package}\",\"version\":\"{version}\"}}").into_bytes()),
        ("index.js".to_string(), b"module.exports = 1\n".to_vec()),
    ]
}

fn version(package: &str, version: &str) -> FakeVersion {
    FakeVersion { version: version.to_string(), files: files(package, version), ..FakeVersion::default() }
}

fn package(package: &str, versions: &[&str]) -> FakePackage {
    FakePackage {
        name: package.to_string(),
        versions: versions.iter().map(|text| version(package, text)).collect(),
        ..FakePackage::default()
    }
}

/// The settings of a registry at `url` with the token `test-token`.
fn settings_for(url: &str) -> RegistrySettings {
    RegistrySettings::new(url, Some(token("test-token")), LIMIT).unwrap()
}

fn client(settings: RegistrySettings) -> HttpRegistry {
    HttpRegistry::new(settings).unwrap()
}

async fn packument(registry: &HttpRegistry, text: &str) -> serde_json::Value {
    serde_json::from_slice(&registry.packument(&name(text)).await.unwrap()).unwrap()
}

fn tarball_url(packument: &serde_json::Value, version: &str) -> String {
    packument["versions"][version]["dist"]["tarball"].as_str().unwrap().to_string()
}

fn paths(fake: &FakeRegistry) -> Vec<String> {
    fake.requests().into_iter().map(|request| request.path).collect()
}

/// The URL of the redirect route of `fake` to `to`.
fn redirect_url(fake: &FakeRegistry, to: &str) -> String {
    let encoded: String = url::form_urlencoded::byte_serialize(to.as_bytes()).collect();
    format!("{}-/redirect?to={encoded}", fake.url())
}

/// `count` redirects of `fake` in a row, then `end` (a path of `fake`).
fn redirect_chain(fake: &FakeRegistry, count: usize, end: &str) -> String {
    let mut target = end.to_string();
    for _ in 0..count {
        let encoded: String = url::form_urlencoded::byte_serialize(target.as_bytes()).collect();
        target = format!("/-/redirect?to={encoded}");
    }
    format!("{}{}", fake.url(), target.trim_start_matches('/'))
}

fn request(path: &str, authorized: bool, any_authorization: bool) -> FakeRequest {
    FakeRequest { path: path.to_string(), authorized, any_authorization }
}

/// Each message of `errors` holds no token and no query.
fn assert_clean(errors: &[FetchError]) {
    assert!(!errors.is_empty());
    for error in errors {
        for secret in ["test-token", "acme-token", "public-token", "hidden-signature"] {
            assert!(!error.message.contains(secret), "{error}");
        }
        assert!(!error.message.contains('?'), "{error}");
    }
}

/// `result` is the guard's refusal: `npm_fetch_failed`, "not public".
fn assert_not_public(result: Result<(), FetchError>) {
    let refusal = result.err().map(|error| (error.code, error.message.contains("not public")));
    assert_eq!(refusal, Some(("npm_fetch_failed", true)));
}

/// B9: a client with no redirect policy sees the 302 of the redirect route and its `Location`.
#[tokio::test]
async fn a_redirect_is_seen_by_the_client() {
    let fake = FakeRegistry::start(Vec::new()).await;
    let builder = reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none());
    let client = ferrobase_client_tls::ring_tls(builder, &ferrobase_client_tls::Roots::System, ferrobase_client_tls::Alpn::Http1)
        .unwrap()
        .build()
        .unwrap();
    let response = client.get(redirect_url(&fake, "/debug")).send().await.unwrap();
    assert_eq!(response.status().as_u16(), 302);
    assert_eq!(response.headers().get("location").unwrap().to_str().unwrap(), "/debug");
    assert_eq!(paths(&fake), ["/-/redirect"]);
}

#[tokio::test]
async fn a_packument_and_a_tarball_come_back() {
    let fake = FakeRegistry::start(vec![package("@acme/crm", &["1.0.0"])]).await;
    let registry = client(settings_for(&fake.url()));
    let json = packument(&registry, "@acme/crm").await;
    let bytes = tgz(&files("@acme/crm", "1.0.0"));
    assert_eq!(tgz(&files("@acme/crm", "1.0.0")), bytes);
    assert_eq!(json["versions"]["1.0.0"]["dist"]["integrity"], Integrity::of_bytes(&bytes).to_sri());
    let tarball = registry.tarball(&name("@acme/crm"), &tarball_url(&json, "1.0.0")).await.unwrap();
    assert_eq!(tarball, bytes);
    assert_eq!(paths(&fake), ["/@acme%2fcrm", "/-/t/@acme/crm/1.0.0.tgz"]);

    fake.publish(package("@acme/crm", &["1.1.0"]));
    let json = packument(&registry, "@acme/crm").await;
    assert!(json["versions"]["1.0.0"].is_object());
    assert!(json["versions"]["1.1.0"].is_object());
}

/// The fetches of RG2: the token goes to the registry, not to the tarball host, not over a redirect to another origin.
async fn token_fetches() {
    let second = FakeRegistry::start(vec![package("@acme/crm", &["1.0.0"])]).await;
    let mut crm = package("@acme/crm", &["1.0.0"]);
    crm.tarball_base = Some(second.url());
    let first = FakeRegistry::start(vec![crm]).await;
    // The second fake is another origin on the loopback host: only `fetch.allowCidr` opens it.
    let registry = client(settings_for(&first.url()).with_allow(vec!["127.0.0.0/8".parse().unwrap()]));
    let crm = name("@acme/crm");
    let bytes = tgz(&files("@acme/crm", "1.0.0"));

    let json = packument(&registry, "@acme/crm").await;
    assert_eq!(registry.tarball(&crm, &tarball_url(&json, "1.0.0")).await.unwrap(), bytes);
    assert_eq!(first.requests(), [request("/@acme%2fcrm", true, true)]);
    assert_eq!(second.requests(), [request("/-/t/@acme/crm/1.0.0.tgz", false, false)]);

    // A redirect of the registry to another origin: the hop gets no token.
    let to = format!("{}-/t/@acme/crm/1.0.0.tgz", second.url());
    assert_eq!(registry.tarball(&crm, &redirect_url(&first, &to)).await.unwrap(), bytes);
    assert_eq!(first.requests()[1], request("/-/redirect", true, true));
    assert_eq!(second.requests()[1], request("/-/t/@acme/crm/1.0.0.tgz", false, false));

    // A redirect to a path of the registry itself keeps it.
    assert_eq!(registry.tarball(&crm, &redirect_url(&first, "/-/t/@acme/crm/1.0.0.tgz")).await.unwrap(), bytes);
    assert_eq!(first.requests()[2..], [request("/-/redirect", true, true), request("/-/t/@acme/crm/1.0.0.tgz", true, true)]);
    assert_eq!(second.requests().len(), 2);
}

#[tokio::test]
async fn the_token_goes_only_to_the_registry() {
    token_fetches().await;
}

/// The fetches of RG3: the codes of the statuses, the redirect count, the limit and the held path.
async fn status_fetches() {
    let fake = FakeRegistry::start(vec![package("@acme/crm", &["1.0.0"]), package("debug", &["4.4.0"])]).await;
    let registry = Arc::new(client(settings_for(&fake.url())));
    let crm = name("@acme/crm");
    let bytes = tgz(&files("@acme/crm", "1.0.0"));
    let mut errors = Vec::new();

    for (path, status, code) in
        [("a404", 404, "npm_not_found"), ("a401", 401, "npm_auth"), ("a403", 403, "npm_auth"), ("a500", 500, "npm_fetch_failed")]
    {
        fake.answer(&format!("/{path}"), status);
        let error = registry.packument(&name(path)).await.unwrap_err();
        assert_eq!(error.code, code, "{error}");
        assert!(error.message.contains(path), "{error}");
        errors.push(error);
    }
    // The status of a tarball URL with a query: the message has no query.
    fake.answer("/-/t/@acme/crm/9.9.9.tgz", 401);
    let url = format!("{}-/t/@acme/crm/9.9.9.tgz?sig=hidden-signature", fake.url());
    let error = registry.tarball(&crm, &url).await.unwrap_err();
    assert_eq!(error.code, "npm_auth");
    errors.push(error);

    // Five redirects are followed; six are not.
    let end = "/-/t/@acme/crm/1.0.0.tgz";
    assert_eq!(registry.tarball(&crm, &redirect_chain(&fake, 5, end)).await.unwrap(), bytes);
    let error = registry.tarball(&crm, &redirect_chain(&fake, 6, end)).await.unwrap_err();
    assert_eq!(error.code, "npm_fetch_failed");
    assert!(error.message.contains("too many redirects"), "{error}");
    errors.push(error);

    // The tarball limit: the exact size passes, one byte less is `npm_too_large`.
    let exact = client(RegistrySettings::new(&fake.url(), Some(token("test-token")), bytes.len() as u64).unwrap());
    let url = format!("{}-/t/@acme/crm/1.0.0.tgz?sig=hidden-signature", fake.url());
    assert_eq!(exact.tarball(&crm, &url).await.unwrap(), bytes);
    let small = client(RegistrySettings::new(&fake.url(), Some(token("test-token")), bytes.len() as u64 - 1).unwrap());
    let result = small.tarball(&crm, &url).await;
    assert_eq!(result.as_ref().err().map(|error| error.code), Some("npm_too_large"));
    errors.extend(result.err());
    assert_clean(&errors);

    // A held path answers only after the release.
    let gate = fake.hold("/debug");
    let held = registry.clone();
    let task = ferrobase_spawn::spawn(async move { held.packument(&name("debug")).await });
    gate.reached().await;
    assert!(!task.is_finished());
    gate.release();
    let json: serde_json::Value = serde_json::from_slice(&task.await.unwrap().unwrap()).unwrap();
    assert!(json["versions"]["4.4.0"].is_object());
}

#[tokio::test]
async fn status_codes_map_to_codes() {
    status_fetches().await;
}

#[tokio::test]
async fn tls_and_the_guard() {
    let refused = RegistrySettings::new("http://registry.example.test/", None, LIMIT).unwrap_err();
    assert_eq!(refused.code, "npm_registry_not_tls");
    for url in ["http://127.0.0.1:1/", "http://[::1]:1/", "http://localhost:1/", "https://registry.example.test/"] {
        assert!(RegistrySettings::new(url, None, LIMIT).is_ok(), "{url}");
    }

    // A loopback registry whose tarball URL is http on another host: refused, and no request leaves.
    let mut crm = package("@acme/crm", &["1.0.0"]);
    crm.tarball_base = Some("http://registry.example.test/".to_string());
    let fake = FakeRegistry::start(vec![crm]).await;
    let registry = client(settings_for(&fake.url()));
    let json = packument(&registry, "@acme/crm").await;
    let crm = name("@acme/crm");
    let error = registry.tarball(&crm, &tarball_url(&json, "1.0.0")).await.unwrap_err();
    assert_eq!(error.code, "npm_tarball_url", "{error}");
    assert_eq!(paths(&fake), ["/@acme%2fcrm"]);

    // A registry that is not loopback: a hop to http on the loopback host is refused, and https there is not public.
    let private: IpAddr = "10.0.0.1".parse().unwrap();
    let remote = || {
        RegistrySettings::new("https://registry.example.test/", None, LIMIT)
            .unwrap()
            .with_test_hosts(vec![("private.example.test".to_string(), private)])
    };
    let registry = client(remote());
    let error = registry.check_hop_for_tests(&crm, &format!("http://127.0.0.1:{}/x", fake.port())).await.unwrap_err();
    assert_eq!(error.code, "npm_tarball_url", "{error}");
    let loopback = format!("https://127.0.0.1:{}/x", fake.port());
    assert_not_public(registry.check_hop_for_tests(&crm, &loopback).await);
    assert!(registry.check_hop_for_tests(&crm, "https://registry.example.test/x.tgz").await.is_ok());

    // A tarball URL on a private address: refused before any connection.
    for url in ["https://private.example.test/x.tgz", "https://10.0.0.1/x.tgz"] {
        assert_not_public(registry.check_hop_for_tests(&crm, url).await);
        assert_not_public(registry.tarball(&crm, url).await.map(|_| ()));
    }
    // The twin: with the range in `fetch.allowCidr`, the hop passes.
    let open = client(remote().with_allow(vec!["10.0.0.0/8".parse().unwrap()]));
    for url in ["https://private.example.test/x.tgz", "https://10.0.0.1/x.tgz"] {
        assert!(open.check_hop_for_tests(&crm, url).await.is_ok(), "{url}");
    }
    assert_eq!(paths(&fake), ["/@acme%2fcrm"]);

    // Only the origin of a registry is open, not its host: another port of the loopback host is refused, directly and
    // by a redirect of the registry, and gets no request.
    let loopback_registry = client(settings_for(&fake.url()));
    let other = FakeRegistry::start(vec![package("@acme/crm", &["1.0.0"])]).await;
    let to = format!("{}-/t/@acme/crm/1.0.0.tgz", other.url());
    assert_not_public(loopback_registry.tarball(&crm, &to).await.map(|_| ()));
    assert_not_public(loopback_registry.tarball(&crm, &redirect_url(&fake, &to)).await.map(|_| ()));
    assert!(other.requests().is_empty());
    // The twin: the registry's own origin passes.
    let own = format!("{}-/t/@acme/crm/1.0.0.tgz", fake.url());
    assert_eq!(loopback_registry.tarball(&crm, &own).await.unwrap(), tgz(&files("@acme/crm", "1.0.0")));
    assert_eq!(paths(&fake), ["/@acme%2fcrm", "/-/redirect", "/-/t/@acme/crm/1.0.0.tgz"]);

    // A third-party scoped registry on a private address: its origin is open; another port of its host, or a metadata
    // address, is not (the hops of a redirect).
    let vendor_address: IpAddr = "10.0.0.5".parse().unwrap();
    let vendor = client(
        RegistrySettings::new("https://registry.example.test/", None, LIMIT)
            .unwrap()
            .with_scope("@vendor", "https://npm.vendor.test/")
            .unwrap()
            .with_test_hosts(vec![("npm.vendor.test".to_string(), vendor_address)]),
    );
    let tool = name("@vendor/tool");
    for url in ["https://npm.vendor.test/x.tgz", "https://npm.vendor.test:443/x.tgz"] {
        assert!(vendor.check_hop_for_tests(&tool, url).await.is_ok(), "{url}");
    }
    for url in ["https://npm.vendor.test:8443/x.tgz", "https://169.254.169.254/latest", "https://10.0.0.5:22/x"] {
        assert_not_public(vendor.check_hop_for_tests(&tool, url).await);
    }
}

/// The fetches of RG6: a scope with its own registry and token.
async fn scope_fetches() {
    let public = FakeRegistry::start_with_token(vec![package("debug", &["4.4.0"]), package("@acme/crm", &["1.0.0"])], "public-token").await;
    let mut crm = package("@acme/crm", &["1.0.0"]);
    crm.tarball_base = Some(public.url());
    let acme = FakeRegistry::start_with_token(vec![crm], "acme-token").await;
    let settings = RegistrySettings::new(&public.url(), Some(token("public-token")), LIMIT)
        .unwrap()
        .with_scope("@acme", &acme.url())
        .unwrap()
        .with_host_token(&format!("127.0.0.1:{}", acme.port()), token("acme-token"))
        .unwrap();
    let registry = client(settings);

    let json = packument(&registry, "@acme/crm").await;
    assert_eq!(acme.requests(), [request("/@acme%2fcrm", true, true)]);
    packument(&registry, "debug").await;
    assert_eq!(public.requests(), [request("/debug", true, true)]);
    // The tarball of `@acme/crm` on the public registry gets the public token, not the token of the scope.
    registry.tarball(&name("@acme/crm"), &tarball_url(&json, "1.0.0")).await.unwrap();
    assert_eq!(public.requests()[1], request("/-/t/@acme/crm/1.0.0.tgz", true, true));
    for request in acme.requests().into_iter().chain(public.requests()) {
        assert_eq!(request.any_authorization, request.authorized, "{request:?}");
    }

    // With no host token for the scope's registry, its requests carry no header, and its 401 is `npm_auth`.
    let bare =
        client(RegistrySettings::new(&public.url(), Some(token("public-token")), LIMIT).unwrap().with_scope("@acme", &acme.url()).unwrap());
    acme.answer("/@acme%2fcrm", 401);
    let error = bare.packument(&name("@acme/crm")).await.unwrap_err();
    assert_eq!(error.code, "npm_auth", "{error}");
    assert!(error.message.contains("@acme/crm"), "{error}");
    assert_eq!(acme.requests()[1], request("/@acme%2fcrm", false, false));
    assert_clean(&[error]);
}

#[tokio::test]
async fn a_scope_has_its_own_registry_and_token() {
    scope_fetches().await;
}

#[tokio::test]
async fn the_token_is_in_no_log_and_no_debug() {
    let (captured, ()) = ferrobase_testlog::capture_async(async {
        token_fetches().await;
        status_fetches().await;
        scope_fetches().await;
    })
    .await;
    let fetches = captured.events_named("npm_fetch");
    assert!(!fetches.is_empty());
    for event in &captured.events {
        let texts =
            std::iter::once(&event.message).chain(event.fields.values()).chain(event.spans.iter().flat_map(|(_, fields)| fields.values()));
        for text in texts {
            for secret in ["test-token", "acme-token", "public-token"] {
                assert!(!text.contains(secret), "{event:?}");
            }
        }
    }
    for span in &captured.spans {
        for text in span.fields.values() {
            for secret in ["test-token", "acme-token", "public-token"] {
                assert!(!text.contains(secret), "{span:?}");
            }
        }
    }

    let settings = RegistrySettings::new("https://registry.example.test/", Some(token("public-token")), LIMIT)
        .unwrap()
        .with_scope("@acme", "https://npm.acme.test/")
        .unwrap()
        .with_host_token("npm.acme.test", token("acme-token"))
        .unwrap()
        .with_host_token("127.0.0.1:4873", token("test-token"))
        .unwrap();
    let text = format!("{settings:?}");
    for host in ["npm.acme.test", "127.0.0.1:4873", "default", "https://registry.example.test/", "@acme"] {
        assert!(text.contains(host), "{text}");
    }
    for secret in ["test-token", "acme-token", "public-token"] {
        assert!(!text.contains(secret), "{text}");
    }
    let text = format!("{:?}", client(settings));
    for secret in ["test-token", "acme-token", "public-token"] {
        assert!(!text.contains(secret), "{text}");
    }
}

#[test]
fn scope_settings_are_checked() {
    let base = || RegistrySettings::new("https://registry.example.test/", None, LIMIT).unwrap();
    assert_eq!(base().with_scope("acme", "https://npm.acme.test/").unwrap_err().code, "npm_name");
    assert_eq!(base().with_scope("@acme", "http://example.test/").unwrap_err().code, "npm_registry_not_tls");
    assert!(base().with_scope("@acme", "https://npm.acme.test/").is_ok());
    let twice = base().with_scope("@acme", "https://npm.acme.test/").unwrap().with_scope("@acme", "https://other.test/");
    assert_eq!(twice.unwrap_err().code, "invalid_config");
    let twice = base().with_host_token("NPM.acme.test", token("a")).unwrap().with_host_token("npm.acme.test:443", token("b"));
    assert_eq!(twice.unwrap_err().code, "invalid_config");
    for bad in ["", "npm.acme.test/x", "user@npm.acme.test", "npm.acme.test:x"] {
        assert_eq!(base().with_host_token(bad, token("a")).unwrap_err().code, "invalid_config", "{bad}");
    }

    let target = url::Url::parse("https://npm.acme.test/x").unwrap();
    let plain = base().with_host_token("npm.acme.test", token("t")).unwrap();
    assert_eq!(plain.token_for(&target).map(|token| token.as_str()), Some("t"));
    let ported = base().with_host_token("npm.acme.test:8443", token("t")).unwrap();
    assert_eq!(ported.token_for(&target), None);
    assert_eq!(ported.token_for(&url::Url::parse("https://npm.acme.test:8443/x").unwrap()).map(|token| token.as_str()), Some("t"));
    // An explicit default port matches the URL with and with no port; it keeps its port for another scheme.
    let explicit = base().with_host_token("npm.acme.test:443", token("t")).unwrap();
    for url in ["https://npm.acme.test/x", "https://npm.acme.test:443/x"] {
        assert_eq!(explicit.token_for(&url::Url::parse(url).unwrap()).map(|token| token.as_str()), Some("t"), "{url}");
    }
    let http_443 = base().with_host_token("127.0.0.1:443", token("t")).unwrap();
    assert_eq!(http_443.token_for(&url::Url::parse("http://127.0.0.1:443/x").unwrap()).map(|token| token.as_str()), Some("t"));
    assert_eq!(http_443.token_for(&url::Url::parse("http://127.0.0.1/x").unwrap()), None);
    let twice = base().with_host_token("127.0.0.1", token("a")).unwrap().with_host_token("127.0.0.1:80", token("b"));
    assert_eq!(twice.unwrap_err().code, "invalid_config");
    let six = base().with_host_token("[::1]:4873", token("t")).unwrap();
    assert_eq!(six.token_for(&url::Url::parse("http://[::1]:4873/x").unwrap()).map(|token| token.as_str()), Some("t"));
    assert_eq!(six.token_for(&url::Url::parse("http://[::1]:4874/x").unwrap()), None);

    // The default token goes to the origin of the default registry only.
    let default = RegistrySettings::new("https://registry.example.test/", Some(token("d")), LIMIT).unwrap();
    assert_eq!(default.token_for(&url::Url::parse("https://registry.example.test/debug").unwrap()).map(|token| token.as_str()), Some("d"));
    assert_eq!(default.token_for(&url::Url::parse("https://registry.example.test:8443/debug").unwrap()), None);
    assert_eq!(default.token_for(&url::Url::parse("http://registry.example.test/debug").unwrap()), None);
    assert_eq!(default.token_for(&url::Url::parse("https://cdn.example.test/debug").unwrap()), None);

    let scoped = base().with_scope("@acme", "https://npm.acme.test/").unwrap();
    assert_eq!(scoped.registry_of(&name("@other/x")).as_str(), "https://registry.example.test/");
    assert_eq!(scoped.registry_of(&name("debug")).as_str(), "https://registry.example.test/");
    assert_eq!(scoped.registry_of(&name("@acme/crm")).as_str(), "https://npm.acme.test/");
}

/// One key for each host of `packages.npmTokens`: case, a default port and a bad host (ruling 14).
#[test]
fn a_token_host_has_one_key() {
    use ferrobase_packages::npm::host_token_key;
    assert_eq!(host_token_key("NPM.Acme.test").as_deref(), Some("npm.acme.test"));
    assert_eq!(host_token_key("npm.acme.test:443").as_deref(), Some("npm.acme.test"));
    assert_eq!(host_token_key("npm.acme.test:80").as_deref(), Some("npm.acme.test"));
    assert_eq!(host_token_key("npm.acme.test:8443").as_deref(), Some("npm.acme.test:8443"));
    assert_eq!(host_token_key("[::1]:443").as_deref(), Some("[::1]"));
    for bad in ["", "https://x", "a b", "//host/:_authToken", "x@y", "h:99999"] {
        assert_eq!(host_token_key(bad), None, "{bad}");
    }
}

/// A real abbreviated packument can be several MB (`use-sync-external-store` has 2 400 versions, 2.4 MB): the client
/// reads it whole (the limit is 64 MiB), and the packument parses.
#[tokio::test]
async fn a_packument_of_three_megabytes_comes_back() {
    let note = "x".repeat(1000);
    let versions: Vec<FakeVersion> =
        (0..3000).map(|patch| FakeVersion { deprecated: Some(note.clone()), ..version("big", &format!("1.0.{patch}")) }).collect();
    let fake = FakeRegistry::start(vec![FakePackage { name: "big".to_string(), versions, ..FakePackage::default() }]).await;
    let registry = client(settings_for(&fake.url()));
    let bytes = registry.packument(&name("big")).await.unwrap();
    assert!(bytes.len() > 3_000_000, "{} bytes", bytes.len());
    let packument = ferrobase_packages::npm::Packument::parse(&bytes, &name("big")).unwrap();
    assert_eq!(packument.versions.len(), 3000);
}
