//! The npm settings (plan 4g, Task 11, ruling 14): the keys, their checks, the scopes and the tokens of each host. No
//! network, no sleep, no process env: the env layer is given as a map.
use std::{
    collections::BTreeMap,
    io::Write as _,
    os::unix::fs::PermissionsExt as _,
    path::Path,
    process::{Output, Stdio},
};

use crate::common;

use ferrobase::{
    AuthStart,
    npm_settings::{DEFAULT_MAX_UNPACKED_MB, DEFAULT_REGISTRY, NpmSecrets, NpmSettings},
    npm_source::npm_secrets,
    serve_settings,
};
use ferrobase_config::{EnvValues, Layers, Registry};
use ferrobase_data::package_lock::GitIdentity;
use ferrobase_packages::npm::{
    NpmName,
    git::{ForgeKind, GitRepo, GitSettings, Trust},
};
use zeroize::Zeroizing;

/// The layers of a start with `env` as its env and `toml` as `ferrobase.toml` (no file when it is empty).
fn layers(env: &[(&str, &str)], toml: &str, package_json: serde_json::Value) -> Layers {
    let dir = ferrobase_testlog::private_tempdir();
    if !toml.is_empty() {
        let path = dir.path().join("ferrobase.toml");
        std::fs::write(&path, toml).expect("write");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("mode");
    }
    let start = AuthStart { flags: vec![("http.publicUrl".into(), "https://a.example".into())], ..AuthStart::default() };
    let mut layers = serve_settings::layers(dir.path(), None, None, &start).expect("layers");
    let map: BTreeMap<String, String> = env.iter().map(|(name, value)| ((*name).to_string(), (*value).to_string())).collect();
    layers.env = EnvValues::new(map, BTreeMap::new());
    layers.package_json = package_json;
    layers
}

fn registry() -> Registry {
    serve_settings::registry().expect("registry")
}

fn secrets(default_token: Option<&str>, hosts: &[&str]) -> NpmSecrets {
    NpmSecrets {
        default_token: default_token.map(|token| Zeroizing::new(token.to_string())),
        host_tokens: hosts.iter().map(|item| Zeroizing::new((*item).to_string())).collect(),
        git_tokens: Vec::new(),
    }
}

fn resolve(layers: &Layers, secrets: NpmSecrets) -> anyhow::Result<NpmSettings> {
    NpmSettings::resolve(layers, &registry(), secrets, Vec::new())
}

fn message(result: anyhow::Result<NpmSettings>) -> String {
    format!("{:#}", result.expect_err("a refusal"))
}

fn url(text: &str) -> url::Url {
    url::Url::parse(text).expect("url")
}

/// Q4: the keys of `packages` leave the list of the base set in `package.json` alone.
#[test]
fn the_packages_keys_leave_the_list_alone() {
    let layers = layers(&[], "", serde_json::json!({"ferrobase": {"packages": ["@acme/crm"]}}));
    serve_settings::check(&layers, &registry()).expect("the list is not a key");
    let settings = resolve(&layers, secrets(None, &[])).expect("resolves");
    assert_eq!(settings.registry.registry_of(&NpmName::parse("left-pad").expect("name")).as_str(), DEFAULT_REGISTRY);
}

/// BS3
#[test]
fn the_settings_resolve() {
    let none = layers(&[], "", serde_json::Value::Null);
    let settings = resolve(&none, secrets(None, &[])).expect("defaults");
    let name = NpmName::parse("left-pad").expect("name");
    assert_eq!(settings.registry.registry_of(&name).as_str(), "https://registry.npmjs.org/");
    assert_eq!(DEFAULT_MAX_UNPACKED_MB, 256);
    assert_eq!(settings.limits.max_bytes, 256 * 1024 * 1024);
    assert_eq!(settings.limits.max_entries, 100_000);

    let env = layers(&[("FERROBASE_PACKAGES_NPM_REGISTRY", "https://npm.mirror.test")], "", serde_json::Value::Null);
    let settings = resolve(&env, secrets(None, &[])).expect("a mirror");
    assert_eq!(settings.registry.registry_of(&name).as_str(), "https://npm.mirror.test/");

    let plain = layers(&[("FERROBASE_PACKAGES_NPM_REGISTRY", "http://example.test/")], "", serde_json::Value::Null);
    let text = message(resolve(&plain, secrets(None, &[])));
    assert!(text.contains("npm_registry_not_tls") && text.contains("packages.npmRegistry"), "{text}");
    // The twin: http on a loopback host is allowed.
    let loopback = layers(&[("FERROBASE_PACKAGES_NPM_REGISTRY", "http://127.0.0.1:9/")], "", serde_json::Value::Null);
    assert!(resolve(&loopback, secrets(None, &[])).is_ok());

    for bad in ["0", "4097", "\"many\""] {
        let file = layers(&[], &format!("[packages]\nmaxUnpackedMb = {bad}\n"), serde_json::Value::Null);
        let text = message(resolve(&file, secrets(None, &[])));
        assert!(text.contains("invalid_config") && text.contains("packages.maxUnpackedMb"), "{bad}: {text}");
    }
    let top = layers(&[], "[packages]\nmaxUnpackedMb = 4096\n", serde_json::Value::Null);
    assert_eq!(resolve(&top, secrets(None, &[])).expect("the largest").limits.max_bytes, 4096 * 1024 * 1024);

    // The tokens are secrets: the file refuses them.
    for key in ["npmToken", "npmTokens"] {
        let file = layers(&[], &format!("[packages]\n{key} = \"t0k\"\n"), serde_json::Value::Null);
        let text = format!("{:#}", serve_settings::check(&file, &registry()).expect_err("a secret in the file"));
        assert!(text.contains(&format!("packages.{key}")) && text.contains("is a secret") && !text.contains("t0k"), "{text}");
    }

    // A deployment key is not a `package.json` key (B4).
    let package = layers(&[], "", serde_json::json!({"ferrobase": {"packages": {"npmRegistry": "https://x.test/"}}}));
    let text = format!("{:#}", serve_settings::check(&package, &registry()).expect_err("a deployment key in package.json"));
    assert!(text.contains("packages.npmRegistry") && text.contains("must not be set in package.json"), "{text}");

    // A registry with a user, a query or a fragment is a bad item, not a TLS refusal.
    for bad in ["https://u:p@x.test/", "https://x.test/?a=1", "https://x.test/#f", "not a url"] {
        let env = layers(&[("FERROBASE_PACKAGES_NPM_REGISTRY", bad)], "", serde_json::Value::Null);
        let text = message(resolve(&env, secrets(None, &[])));
        assert!(text.contains("invalid_config") && text.contains("packages.npmRegistry") && !text.contains("u:p"), "{bad}: {text}");
    }
}

/// BS5
#[test]
fn scopes_and_host_tokens_resolve() {
    let scopes = "@acme=https://npm.acme.test/,@corp=http://127.0.0.1:9/";
    let layers_of = |scopes: &str| layers(&[("FERROBASE_PACKAGES_NPM_SCOPES", scopes)], "", serde_json::Value::Null);
    let settings = resolve(&layers_of(scopes), secrets(Some("root"), &["npm.acme.test=t1", "127.0.0.1:9=t2"])).expect("resolves");
    let registry_of = |text: &str| settings.registry.registry_of(&NpmName::parse(text).expect("name")).to_string();
    assert_eq!(registry_of("@acme/x"), "https://npm.acme.test/");
    assert_eq!(registry_of("@corp/y"), "http://127.0.0.1:9/");
    assert_eq!(registry_of("plain"), DEFAULT_REGISTRY);
    let token = |text: &str| settings.registry.token_for(&url(text)).map(|token| token.as_str().to_string());
    assert_eq!(token("https://npm.acme.test/x"), Some("t1".to_string()));
    assert_eq!(token("https://NPM.acme.test:443/x"), Some("t1".to_string()));
    assert_eq!(token("http://127.0.0.1:9/y"), Some("t2".to_string()));
    assert_eq!(token("https://registry.npmjs.org/x"), Some("root".to_string()));
    assert_eq!(token("https://other.test/x"), None);
    // The twin: with no default token, the default registry has none.
    let bare = resolve(&layers_of(scopes), secrets(None, &["npm.acme.test=t1"])).expect("resolves");
    assert!(bare.registry.token_for(&url("https://registry.npmjs.org/x")).is_none());

    let text = message(resolve(&layers_of("@acme=http://npm.acme.test/"), secrets(None, &[])));
    assert!(text.contains("npm_registry_not_tls"), "{text}");
    let text = message(resolve(&layers_of("@acme=https://a.test/,@acme=https://b.test/"), secrets(None, &[])));
    assert!(text.contains("invalid_config") && text.contains("acme"), "{text}");
    for bad in [
        "acme=https://a.test/",
        "@acme",
        "@=https://a.test/",
        "@Bad Scope=https://a.test/",
        "@acme=https://u:p@a.test/",
        "@acme=https://a.test/?a=1",
        "@acme=https://a.test/#f",
    ] {
        let text = message(resolve(&layers_of(bad), secrets(None, &[])));
        assert!(text.contains("invalid_config") && text.contains("packages.npmScopes") && !text.contains("u:p"), "{bad}: {text}");
    }

    let text = message(resolve(&layers_of(scopes), secrets(None, &["npm.acme.test=t1", "NPM.acme.test:443=t9"])));
    assert!(text.contains("invalid_config") && text.contains("npm.acme.test") && !text.contains("t1") && !text.contains("t9"), "{text}");
    // An item with no `=` can be a bare token: it is never printed.
    let text = message(resolve(&layers_of(scopes), secrets(None, &["bare-token-value"])));
    assert!(text.contains("invalid_config") && text.contains("packages.npmTokens") && !text.contains("bare-token"), "{text}");
    // The comma that splits an env value is named, and the part after it is never printed.
    let text = message(resolve(&layers_of(scopes), secrets(None, &["npm.acme.test=tok-part1", "part2-secret"])));
    assert!(text.contains("invalid_config") && text.contains("comma") && !text.contains("part2-secret"), "{text}");
    let text = message(resolve(&layers_of(scopes), secrets(None, &["npm.acme.test="])));
    assert!(text.contains("invalid_config") && text.contains("npm.acme.test"), "{text}");
    // A control character in a token is refused with the host only.
    for bad in ["npm.acme.test=t1\nx", "npm.acme.test=t1\rx", "npm.acme.test=t1\0x"] {
        let text = message(resolve(&layers_of(scopes), secrets(None, &[bad])));
        assert!(
            text.contains("invalid_config") && text.contains("control") && text.contains("npm.acme.test") && !text.contains("t1"),
            "{text}"
        );
    }
    // `h:80` and `h:443` are one host for the secret store, so they are one host here.
    let text = message(resolve(&layers_of(scopes), secrets(None, &["h.test:80=t1", "H.test:443=t9"])));
    assert!(text.contains("invalid_config") && text.contains("h.test") && !text.contains("t9"), "{text}");
    // Each item is checked and taken in turn: the first bad item gives the message.
    let text = message(resolve(&layers_of(scopes), secrets(None, &["not a host=t1", "bare-token-value"])));
    assert!(text.contains("\"not a host\" in packages.npmTokens is not a host") && !text.contains("bare-token"), "{text}");
    // A host text that is not a host is named as it is, not by its place.
    let text = message(resolve(&layers_of(scopes), secrets(None, &["not a host="])));
    assert!(text.contains("packages.npmTokens: the item of \"not a host\" has no token"), "{text}");
    let text = message(resolve(&layers_of(scopes), secrets(None, &["not a host=t1\nx"])));
    assert!(text.contains("packages.npmTokens: the token of \"not a host\" holds a control character"), "{text}");

    // The file refuses a scope list that is not a list of items, and takes a list of items.
    let file = layers(&[], "[packages]\nnpmScopes = [\"@acme=https://npm.acme.test/\"]\n", serde_json::Value::Null);
    let settings = resolve(&file, secrets(None, &[])).expect("a list in the file");
    assert_eq!(settings.registry.registry_of(&NpmName::parse("@acme/x").expect("name")).as_str(), "https://npm.acme.test/");
}

/// A token never shows in the `Debug` text of the settings or the secrets.
#[test]
fn a_token_never_shows_in_debug() {
    let given = secrets(Some("root-token-value"), &["npm.acme.test=host-token-value"]);
    assert!(!format!("{given:?}").contains("token-value"));
    let settings = resolve(&layers(&[], "", serde_json::Value::Null), given).expect("resolves");
    assert!(!format!("{settings:?}").contains("token-value"));
}

/// `ferrobase config secret <args>` on `data` with `stdin` as its input.
fn secret(data: &Path, args: &[&str], stdin: &str) -> Output {
    secret_with_env(data, args, stdin, &[])
}

/// [`secret`] with `env` in the environment of the command.
fn secret_with_env(data: &Path, args: &[&str], stdin: &str, env: &[(&str, &str)]) -> Output {
    let mut command = common::ferrobase(&["config", "secret"]);
    command.args(args).args(["--public-url", "https://a.example", "--json", "--data", data.to_str().expect("path")]);
    command.envs(env.iter().copied());
    let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().expect("spawn");
    child.stdin.take().expect("stdin").write_all(stdin.as_bytes()).expect("write");
    child.wait_with_output().expect("output")
}

fn stored_items(data: &Path) -> Vec<String> {
    let text = ferrobase_auth::config_secrets::stored_value_for_tests(data, "packages.npmTokens");
    text.split('\n').map(str::to_string).collect()
}

/// Q10: a repeated secret key holds items: `config secret set` stores one item for each call, `remove <key> <host>`
/// takes one, and the stored items resolve as the tokens of the hosts.
#[test]
fn a_repeated_secret_key_holds_items() {
    let data = ferrobase_testlog::private_tempdir();
    for item in ["npm.acme.test=t1\n", "127.0.0.1:9=t2\n"] {
        let set = secret(data.path(), &["set", "packages.npmTokens", "--value-stdin"], item);
        assert_eq!(set.status.code(), Some(0), "{}", String::from_utf8_lossy(&set.stdout));
    }
    assert_eq!(stored_items(data.path()), ["npm.acme.test=t1", "127.0.0.1:9=t2"]);
    let replaced = secret(data.path(), &["set", "packages.npmTokens", "--value-stdin"], "NPM.acme.test=t3\n");
    assert_eq!(replaced.status.code(), Some(0));
    let items = stored_items(data.path());
    assert_eq!(items, ["NPM.acme.test=t3", "127.0.0.1:9=t2"]);

    // The stored items are the tokens of their hosts.
    let layers = layers(&[("FERROBASE_PACKAGES_NPM_SCOPES", "@acme=https://npm.acme.test/")], "", serde_json::Value::Null);
    let given = NpmSecrets { default_token: None, host_tokens: items.into_iter().map(Zeroizing::new).collect(), git_tokens: Vec::new() };
    let settings = resolve(&layers, given).expect("resolves");
    assert_eq!(
        settings.registry.token_for(&url("https://npm.acme.test/x")).map(|token| token.as_str().to_string()),
        Some("t3".to_string())
    );

    let listed = secret(data.path(), &["list"], "");
    let entries = serde_json::from_slice::<serde_json::Value>(&listed.stdout).expect("JSON")["result"]["secrets"].clone();
    let one = entries.as_array().expect("a list").iter().filter(|entry| entry["key"] == "packages.npmTokens").count();
    assert_eq!(one, 1, "{entries}");
    assert!(!String::from_utf8_lossy(&listed.stdout).contains("t3"));

    let removed = secret(data.path(), &["remove", "packages.npmTokens", "npm.acme.test"], "");
    assert_eq!(removed.status.code(), Some(0));
    assert_eq!(stored_items(data.path()), ["127.0.0.1:9=t2"]);
    // The twin: a host with no item removes nothing, and no host removes the whole list.
    let none = secret(data.path(), &["remove", "packages.npmTokens", "other.test"], "");
    assert_eq!(serde_json::from_slice::<serde_json::Value>(&none.stdout).expect("JSON")["result"]["removed"], false);
    assert_eq!(stored_items(data.path()), ["127.0.0.1:9=t2"]);
    let all = secret(data.path(), &["remove", "packages.npmTokens"], "");
    assert_eq!(serde_json::from_slice::<serde_json::Value>(&all.stdout).expect("JSON")["result"]["removed"], true);

    // One host, one item: `h` and `h:443` are the same host for `set` and for `remove`.
    for item in ["x.test=1\n", "X.TEST:443=2\n"] {
        assert_eq!(secret(data.path(), &["set", "packages.npmTokens", "--value-stdin"], item).status.code(), Some(0));
    }
    assert_eq!(stored_items(data.path()), ["X.TEST:443=2"]);
    let by_default_port = secret(data.path(), &["remove", "packages.npmTokens", "x.test:80"], "");
    assert_eq!(serde_json::from_slice::<serde_json::Value>(&by_default_port.stdout).expect("JSON")["result"]["removed"], true);
    let not_a_host = secret(data.path(), &["set", "packages.npmTokens", "--value-stdin"], "https://x.test=tkn9\n");
    assert_eq!(not_a_host.status.code(), Some(1));
    assert!(!String::from_utf8_lossy(&not_a_host.stdout).contains("tkn9"));

    // A bare token is refused, and a plain key takes no host.
    let bare = secret(data.path(), &["set", "packages.npmTokens", "--value-stdin"], "bare-token-q10\n");
    assert_eq!(bare.status.code(), Some(1));
    assert!(!String::from_utf8_lossy(&bare.stdout).contains("bare-token-q10"));
    let plain = secret(data.path(), &["remove", "packages.npmToken", "a.test"], "");
    assert_eq!(plain.status.code(), Some(1));
}

/// The kind of `host` and the token that a trusted read of its refs sends.
fn git_host(git: &GitSettings, host: &str) -> (ForgeKind, Option<String>) {
    let identity = GitIdentity::new(host, "a/b", None, &"0".repeat(40)).expect("an identity");
    let repo = GitRepo::of_identity(&identity, git).expect("a known host");
    let token = repo.token_for_hop(git, &repo.refs_url(), Trust::Trusted).map(|token| token.to_string());
    (repo.kind(), token)
}

#[test]
fn git_settings_read_from_env_and_store() {
    let data = ferrobase_testlog::private_tempdir();
    let hosts = ("FERROBASE_PACKAGES_GIT_HOSTS", "127.0.0.1:1=gitea,git.example=gitlab");
    let read = |env: &[(&str, &str)]| {
        let layers = layers(env, "", serde_json::Value::Null);
        let secrets = npm_secrets(data.path(), &layers, &layers.env).expect("secrets");
        resolve(&layers, secrets).expect("resolves").git
    };

    let env = read(&[hosts, ("FERROBASE_PACKAGES_GIT_TOKENS", "127.0.0.1:1=t1")]);
    assert_eq!(git_host(&env, "127.0.0.1:1"), (ForgeKind::Gitea, Some("t1".to_string())));
    assert_eq!(git_host(&env, "git.example"), (ForgeKind::Gitlab, None));
    assert_eq!(git_host(&env, "github.com"), (ForgeKind::Github, None));

    for item in ["127.0.0.1:1=s1\n", "github.com=s2\n"] {
        let set = secret_with_env(data.path(), &["set", "packages.gitTokens", "--value-stdin"], item, &[hosts]);
        assert_eq!(set.status.code(), Some(0), "{}", String::from_utf8_lossy(&set.stdout));
    }
    let stored = read(&[hosts]);
    assert_eq!(git_host(&stored, "127.0.0.1:1").1.as_deref(), Some("s1"));
    assert_eq!(git_host(&stored, "github.com").1.as_deref(), Some("s2"));
    assert_eq!(git_host(&stored, "git.example").1, None);
    // The env hides the stored list.
    let hidden = read(&[hosts, ("FERROBASE_PACKAGES_GIT_TOKENS", "git.example=t3")]);
    assert_eq!(git_host(&hidden, "git.example").1.as_deref(), Some("t3"));
    assert_eq!(git_host(&hidden, "github.com").1, None);

    let removed = secret(data.path(), &["remove", "packages.gitTokens", "127.0.0.1:1"], "");
    assert_eq!(removed.status.code(), Some(0));
    let left = read(&[hosts]);
    assert_eq!(git_host(&left, "127.0.0.1:1").1, None);
    assert_eq!(git_host(&left, "github.com").1.as_deref(), Some("s2"));

    // The file takes the hosts, which are no secret, and refuses the tokens.
    let file = layers(&[], "[packages]\ngitHosts = [\"git.example=gitea\"]\n", serde_json::Value::Null);
    let settings = resolve(&file, secrets(None, &[])).expect("a list in the file");
    assert_eq!(git_host(&settings.git, "git.example").0, ForgeKind::Gitea);
    let file = layers(&[], "[packages]\ngitTokens = \"t0k\"\n", serde_json::Value::Null);
    let text = format!("{:#}", serve_settings::check(&file, &registry()).expect_err("a secret in the file"));
    assert!(text.contains("packages.gitTokens") && text.contains("is a secret") && !text.contains("t0k"), "{text}");
}

#[test]
fn bad_git_items_are_invalid_config() {
    let refused = |hosts: &str, tokens: &[&str]| {
        let layers = layers(&[("FERROBASE_PACKAGES_GIT_HOSTS", hosts)], "", serde_json::Value::Null);
        let mut given = secrets(None, &[]);
        given.git_tokens = tokens.iter().map(|item| Zeroizing::new((*item).to_string())).collect();
        message(resolve(&layers, given))
    };
    // (hosts, a text of the message)
    for (hosts, named) in [
        ("github.com=gitea", "github.com"),
        ("gitlab.com:443=gitlab", "gitlab.com"),
        ("git.example=gitea,GIT.example:443=gitlab", "git.example"),
        ("git.example=github", "git.example"),
        ("git.example=sourcehut", "git.example"),
        ("git.example", "item 1"),
        ("a.test=gitea,bare-secret-value", "item 2"),
        ("https://u:secret-value@git.example=gitea", "item 1"),
    ] {
        let text = refused(hosts, &[]);
        assert!(text.contains("invalid_config") && text.contains("packages.gitHosts") && text.contains(named), "{hosts}: {text}");
        assert!(!text.contains("secret-value"), "{hosts}: {text}");
    }
    // Each host of these items has an item of packages.gitHosts, so only the refusal under test can fire.
    let cases: [(&[&str], &str); 8] = [
        (&["git.example=secret-a", "GIT.example:443=secret-b"], "\"git.example\" is given twice"),
        (&["git.example:443=secret-a", "git.example=secret-b"], "\"git.example\" is given twice"),
        (&["bare-secret-value"], "item 1"),
        (&["a.test=x", "secret-part-two"], "item 2"),
        (&["git.example="], "git.example"),
        (&["git.example=secret\nvalue"], "git.example"),
        (&["https://u:secret-value@git.example=secret-c"], "item 1"),
        (&["other.example=secret-d"], "the host other.example of packages.gitTokens is not built in and has no item of packages.gitHosts"),
    ];
    for (tokens, named) in cases {
        let text = refused("git.example=gitea,a.test=gitea", tokens);
        assert!(text.contains("invalid_config") && text.contains("packages.gitTokens") && text.contains(named), "{named}: {text}");
        assert!(!text.contains("secret-"), "{text}");
    }
    // Twins: `h:80` is not `h` (the default port of `h` is 443), and a built-in host takes a token with no host item.
    let hosts = "git.example=gitea,git.example:80=gitea";
    let mut given = secrets(None, &[]);
    given.git_tokens = ["git.example:80=t80", "git.example=t443", "github.com=thub"].map(|item| Zeroizing::new(item.to_string())).into();
    let twins = resolve(&layers(&[("FERROBASE_PACKAGES_GIT_HOSTS", hosts)], "", serde_json::Value::Null), given).expect("twins");
    assert_eq!(git_host(&twins.git, "git.example:80").1.as_deref(), Some("t80"));
    assert_eq!(git_host(&twins.git, "git.example").1.as_deref(), Some("t443"));
    assert_eq!(git_host(&twins.git, "github.com").1.as_deref(), Some("thub"));

    let mut given = secrets(None, &[]);
    given.git_tokens = vec![Zeroizing::new("github.com=token-value".to_string())];
    assert!(format!("{given:?}").contains("git_tokens: 1"), "{given:?}");
    assert!(!format!("{given:?}").contains("token-value"));
    let settings = resolve(&layers(&[], "", serde_json::Value::Null), given).expect("resolves");
    assert!(!format!("{settings:?}").contains("token-value"));
}
