//! The contexts file and the order of choice of a context and its credential (spec 2b; Task 6, K1, K2, K5-K7).

use ferrobase_remote::{
    Env, Exit,
    contexts::{Choice, ContextEntry, ContextsFile, Source, check_name, choose, resolve},
    env::{ENV_CONTEXT, ENV_TOKEN, ENV_URL},
    output::ErrorDoc,
    store::{Credential, CredentialStore, FileStore, MemoryStore, StoreKind},
};
use ferrobase_testlog::private_tempdir;

/// A context entry for `url`.
fn entry(url: &str) -> ContextEntry {
    ContextEntry { url: url.to_owned(), user: Some("ann@example.com".to_owned()), made_by_login: true, token_store: StoreKind::File }
}

/// Three stored contexts `a`, `b` and `c` (current), each with its own URL and credential.
fn three_contexts() -> (ContextsFile, MemoryStore) {
    let mut file = ContextsFile { current: Some("c".to_owned()), ..ContextsFile::default() };
    let store = MemoryStore::new();
    for name in ["a", "b", "c"] {
        let url = format!("https://{name}.example");
        file.contexts.insert(name.to_owned(), entry(&url));
        store.put(name, &url, &Credential::new(format!("token-{name}"))).unwrap();
    }
    (file, store)
}

/// One case of K1: the inputs, and the source, origin and credential that win.
struct Case {
    flag: Option<&'static str>,
    pairs: Vec<(&'static str, &'static str)>,
    source: Source,
    origin: &'static str,
    credential: &'static str,
}

/// K1: each of the four sources wins over the later ones.
#[test]
fn the_order_of_choice() {
    let (file, store) = three_contexts();
    let (url, token, context) = ((ENV_URL, "https://env.example"), (ENV_TOKEN, "token-env"), (ENV_CONTEXT, "b"));
    let cases = [
        Case {
            flag: Some("a"),
            pairs: vec![url, token, context],
            source: Source::Flag,
            origin: "https://a.example",
            credential: "token-a",
        },
        Case { flag: None, pairs: vec![url, token, context], source: Source::Env, origin: "https://env.example", credential: "token-env" },
        Case { flag: None, pairs: vec![context], source: Source::EnvContext, origin: "https://b.example", credential: "token-b" },
        Case { flag: None, pairs: vec![], source: Source::Current, origin: "https://c.example", credential: "token-c" },
    ];
    for Case { flag, pairs, source, origin, credential } in cases {
        let resolved = resolve(&file, &Env::from_pairs(&pairs), flag, &store).unwrap();
        assert_eq!(resolved.source, source, "flag {flag:?}, env {:?}", pairs.iter().map(|(name, _)| name).collect::<Vec<_>>());
        assert_eq!(resolved.origin, origin, "source {source:?}");
        assert!(resolved.credential.expose() == credential, "source {source:?}: not the credential of {origin}");
    }
}

/// K2: after `save`, with a credential in the store of the same directory, the file has no part of the credential.
#[test]
fn a_context_file_never_holds_a_secret() {
    let home = private_tempdir();
    let config = home.path().join("ferrobase");
    let secret = "fbt_6Jq2v9Xr0Lw4sTz8YbN1kC3mHd5pGe7a";
    let mut file = ContextsFile { current: Some("work".to_owned()), ..ContextsFile::default() };
    file.contexts.insert("work".to_owned(), entry("https://work.example"));
    FileStore::new(&config).put("work", "https://work.example", &Credential::new(secret)).unwrap();
    file.save(&config).unwrap();

    let text = std::fs::read_to_string(config.join("contexts.toml")).unwrap();
    assert!(text.contains("https://work.example"), "the file has the context:\n{text}");
    let parts: Vec<&str> = (0..=secret.len() - 6).map(|start| &secret[start..start + 6]).collect();
    let found: Vec<&&str> = parts.iter().filter(|part| text.contains(**part)).collect();
    assert!(found.is_empty(), "the contexts file holds {} parts of the credential", found.len());
    assert_eq!(ContextsFile::load(&config).unwrap(), file, "the file reads back the same");
}

/// The 6-character parts of `secret` that are in `text`.
fn parts_in(secret: &str, text: &str) -> usize {
    (0..=secret.len() - 6).filter(|start| text.contains(&secret[*start..start + 6])).count()
}

/// K10: a `contexts.toml` that does not parse gives `token_store` with its line and column, and never a part of the
/// file text: a pasted `token = "…"` line, or a secret in a field of the wrong type, does not reach the message, the
/// hint or the JSON error document. Twin: the same file with no such line loads.
#[test]
fn a_parse_error_holds_no_source_text() {
    let home = private_tempdir();
    let config = home.path().join("ferrobase");
    let secret = "fbt_Q7mZ2xW9kL4pR8vN3cT6yH1jB5dF0gS";
    let valid = "current = \"work\"\n\n[contexts.work]\nurl = \"https://work.example\"\ntoken_store = \"file\"\n";
    let pasted = format!("{valid}token = \"{secret}\"\n");
    let wrong_type = format!("{valid}made_by_login = \"{secret}\"\n");
    for (what, text) in [("a pasted token line", pasted), ("a secret in a boolean field", wrong_type)] {
        let mut file = ContextsFile::default();
        file.contexts.insert("work".to_owned(), entry("https://work.example"));
        file.save(&config).unwrap();
        std::fs::write(config.join("contexts.toml"), text).unwrap();
        match ContextsFile::load(&config) {
            Err(error) => {
                assert_eq!((error.code.as_str(), error.exit), ("token_store", Exit::Failure), "{what}");
                assert!(error.message.contains("line 6"), "{what}: the message names the line");
                let document = ErrorDoc::of(&error).to_string();
                let shown = format!("{} {} {document}", error.message, error.hint.unwrap_or_default());
                assert_eq!(parts_in(secret, &shown), 0, "{what}: the error holds parts of the secret");
            }
            Ok(_) => panic!("{what}: the file loaded"),
        }
    }
    std::fs::write(config.join("contexts.toml"), valid).unwrap();
    assert!(ContextsFile::load(&config).unwrap().contexts.contains_key("work"), "twin: the valid file loads");
}

/// K5: `--context work` with `FERROBASE_REMOTE_TOKEN` set gives the stored credential and a note, never the env token.
#[test]
fn context_flag_ignores_the_env_token() {
    let mut file = ContextsFile::default();
    file.contexts.insert("work".to_owned(), entry("https://work.example"));
    let store = MemoryStore::new();
    store.put("work", "https://work.example", &Credential::new("token-stored")).unwrap();
    let env = Env::from_pairs(&[(ENV_URL, "https://evil.example"), (ENV_TOKEN, "token-env-secret")]);

    let resolved = resolve(&file, &env, Some("work"), &store).unwrap();
    assert_eq!(resolved.source, Source::Flag);
    assert_eq!(resolved.origin, "https://work.example");
    assert!(resolved.credential.expose() == "token-stored", "the credential is the stored one");
    assert_eq!(resolved.notes.len(), 1, "one note: {:?}", resolved.notes);
    assert!(resolved.notes[0].contains(ENV_TOKEN), "the note names the variable: {:?}", resolved.notes);
    assert!(!resolved.notes[0].contains("token-env-secret"), "a note never holds the token");

    // Twin: with no env token, no note.
    let resolved = resolve(&file, &Env::from_pairs(&[]), Some("work"), &store).unwrap();
    assert!(resolved.notes.is_empty(), "no note: {:?}", resolved.notes);
}

/// K6: a context with no stored credential is `not_signed_in` (exit 4), as is no context at all; twin: a stored
/// credential passes.
#[test]
fn a_context_with_no_credential() {
    let mut file = ContextsFile { current: Some("work".to_owned()), ..ContextsFile::default() };
    file.contexts.insert("work".to_owned(), entry("https://work.example"));
    let store = MemoryStore::new();
    let env = Env::from_pairs(&[]);

    let error = resolve(&file, &env, None, &store).unwrap_err();
    assert_eq!((error.code.as_str(), error.exit), ("not_signed_in", Exit::SignIn), "{error}");
    let error = resolve(&ContextsFile::default(), &env, None, &store).unwrap_err();
    assert_eq!((error.code.as_str(), error.exit), ("not_signed_in", Exit::SignIn), "{error}");
    let error = resolve(&file, &env, Some("other"), &store).unwrap_err();
    assert_eq!((error.code.as_str(), error.exit), ("not_signed_in", Exit::SignIn), "{error}");

    // A credential of another origin is not the credential of this context.
    store.put("work", "https://other.example", &Credential::new("token-other")).unwrap();
    let error = resolve(&file, &env, None, &store).unwrap_err();
    assert_eq!(error.code, "not_signed_in", "{error}");

    store.put("work", "https://work.example", &Credential::new("token-work")).unwrap();
    let resolved = resolve(&file, &env, None, &store).unwrap();
    assert_eq!((resolved.source, resolved.name.as_deref()), (Source::Current, Some("work")));
}

/// K7: `FERROBASE_REMOTE_URL` without `FERROBASE_REMOTE_TOKEN`, or the reverse, is `usage` (exit 2), also when a
/// context is chosen by a variable or the file; twin: both set give `Source::Env`.
#[test]
fn url_without_token() {
    let (file, store) = three_contexts();
    let halves = [
        vec![(ENV_URL, "https://env.example")],
        vec![(ENV_TOKEN, "token-env")],
        vec![(ENV_URL, "https://env.example"), (ENV_CONTEXT, "b")],
    ];
    for pairs in halves {
        let names: Vec<&str> = pairs.iter().map(|(name, _)| *name).collect();
        match resolve(&file, &Env::from_pairs(&pairs), None, &store) {
            Err(error) => {
                assert_eq!((error.code.as_str(), error.exit), ("usage", Exit::Usage), "{names:?}: {error}");
                assert!(!error.message.contains("token-env"), "the error never holds the token");
            }
            Ok(resolved) => panic!("{names:?}: a half pair is not refused; it gave the source {:?}", resolved.source),
        }
    }

    let env = Env::from_pairs(&[(ENV_URL, "https://env.example"), (ENV_TOKEN, "token-env")]);
    let resolved = resolve(&file, &env, None, &store).unwrap();
    assert_eq!((resolved.source, resolved.name.as_deref()), (Source::Env, None));
    assert_eq!(resolved.origin, "https://env.example");
    assert!(resolved.credential.expose() == "token-env", "the env token");
    assert!(!format!("{resolved:?}").contains("token-env"), "Debug never shows the credential");
}

/// K11: a context name with `.tmp-` is `usage`: the temp files of the file store of a context `<name>` are
/// `.<name>.tmp-*`, so the temp file of `work.tmp-x` would match the clean-up of `work`. Twin: names without it pass.
#[test]
fn a_name_with_the_temp_mark_is_refused() {
    for name in ["work.tmp-x", "a.tmp-", "x.tmp-.tmp-y"] {
        match check_name(name) {
            Err(error) => assert_eq!((error.code.as_str(), error.exit), ("usage", Exit::Usage), "{name}: {error}"),
            Ok(()) => panic!("{name}: a name with `.tmp-` is not refused"),
        }
    }
    for name in ["work", "work.tmp", "work-tmp-x", "tmp-x", "a.b"] {
        assert!(check_name(name).is_ok(), "twin: {name} passes");
    }
}

/// K12: `choose` gives the context of the order of choice before any store is read, so that the caller opens the store
/// of that context (`token_store`).
#[test]
fn choose_names_the_context_before_the_store() {
    let (file, _) = three_contexts();
    let (url, token, context) = ((ENV_URL, "https://env.example"), (ENV_TOKEN, "token-env"), (ENV_CONTEXT, "b"));
    let stored = |name: &str, source| Choice::Stored { name: name.to_owned(), source };
    let cases = [
        (Some("a"), vec![url, token, context], stored("a", Source::Flag)),
        (None, vec![url, token, context], Choice::Env),
        (None, vec![context], stored("b", Source::EnvContext)),
        (None, vec![], stored("c", Source::Current)),
    ];
    for (flag, pairs, expected) in cases {
        assert_eq!(choose(&file, &Env::from_pairs(&pairs), flag).unwrap(), expected, "flag {flag:?}");
    }
    let error = choose(&ContextsFile::default(), &Env::from_pairs(&[]), None).unwrap_err();
    assert_eq!((error.code.as_str(), error.exit), ("not_signed_in", Exit::SignIn), "{error}");
    let error = choose(&file, &Env::from_pairs(&[url]), None).unwrap_err();
    assert_eq!((error.code.as_str(), error.exit), ("usage", Exit::Usage), "{error}");
}
