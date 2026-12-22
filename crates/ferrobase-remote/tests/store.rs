//! The credential store and the private files (spec 2b "Storage", rulings 10 and 14; Task 6, K3, K4, K8). No test
//! uses the keychain of the system: the file store, the memory store, and a test keychain through `open_store_with`.

use std::{collections::BTreeSet, os::unix::fs::PermissionsExt as _, path::Path};

use ferrobase_remote::{
    Exit, RemoteError,
    store::{Credential, CredentialStore, FileStore, KeychainStore, MemoryStore, StoreKind, keychain_available, open_store_with},
};
use ferrobase_testlog::private_tempdir;

const ORIGIN: &str = "https://work.example";

/// The mode bits of `path`, with no link followed.
fn mode(path: &Path) -> u32 {
    std::fs::symlink_metadata(path).unwrap().permissions().mode() & 0o777
}

/// Sets the mode of `path`.
fn set_mode(path: &Path, mode: u32) {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

/// The names in the directory `dir`.
fn names(dir: &Path) -> BTreeSet<String> {
    std::fs::read_dir(dir).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect()
}

/// The text of the credential that `get` gives, or `None`. The test never prints a credential.
fn got(store: &dyn CredentialStore, context: &str, origin: &str) -> Result<Option<String>, RemoteError> {
    store.get(context, origin).map(|credential| credential.map(|credential| credential.expose().to_owned()))
}

/// Asserts that `result` is the `token_store` refusal (exit 1) and that its text holds no credential.
fn assert_refused(result: Result<Option<String>, RemoteError>, what: &str) {
    match result {
        Err(error) => {
            assert_eq!((error.code.as_str(), error.exit), ("token_store", Exit::Failure), "{what}: {error}");
            assert!(!error.message.contains("token-"), "{what}: the error holds no credential");
        }
        Ok(value) => panic!("{what}: not refused; a value came back: {}", value.is_some()),
    }
}

/// K3: after `put`, the configuration and credential directories are 0700 and the file 0600; no temp file stays; a
/// temp file that a crash left does not change the read value. The origin is kept with the credential.
#[test]
fn the_file_store_is_private() {
    let home = private_tempdir();
    let config = home.path().join("ferrobase");
    let store = FileStore::new(&config);
    store.put("work", ORIGIN, &Credential::new("token-one")).unwrap();
    store.put("work", ORIGIN, &Credential::new("token-two")).unwrap();

    let dir = config.join("credentials");
    assert_eq!((mode(&config), mode(&dir), mode(&dir.join("work"))), (0o700, 0o700, 0o600));
    assert_eq!(names(&dir), BTreeSet::from(["work".to_owned()]), "no temp file stays");

    // A crash between the write of the temp file and the rename leaves the temp file only. This makes that state by
    // hand: it checks the read, not the temp + rename of the write (a direct write would pass it too).
    let left = dir.join(".work.tmp-01JFCRASH0000000000000000");
    std::fs::write(&left, br#"{"origin":"https://work.example","token":"token-crash"}"#).unwrap();
    set_mode(&left, 0o600);
    assert!(got(&store, "work", ORIGIN).unwrap().as_deref() == Some("token-two"), "the read value is the last put");

    // The credential goes only to the origin that it was stored for.
    assert!(got(&store, "work", "https://other.example").unwrap().is_none(), "another origin gets nothing");
    assert!(store.delete("work", ORIGIN).unwrap(), "the delete removed a credential");
    assert!(got(&store, "work", ORIGIN).unwrap().is_none(), "deleted");
}

/// K11: a put or a delete with another origin than the stored one leaves no old secret: the put replaces the
/// credential of the context, and the delete removes it and says so. Twin: a delete with nothing stored says that
/// nothing was removed. For the file store and the memory store.
#[test]
fn another_origin_leaves_no_old_secret() {
    let home = private_tempdir();
    let config = home.path().join("ferrobase");
    let stores: [(&str, Box<dyn CredentialStore>); 2] =
        [("file", Box::new(FileStore::new(&config))), ("memory", Box::new(MemoryStore::new()))];
    let other = "https://moved.example";
    for (what, store) in stores {
        store.put("work", ORIGIN, &Credential::new("token-old")).unwrap();
        store.put("work", other, &Credential::new("token-new")).unwrap();
        assert!(got(store.as_ref(), "work", ORIGIN).unwrap().is_none(), "{what}: the put replaced the old origin");
        assert!(got(store.as_ref(), "work", other).unwrap().as_deref() == Some("token-new"), "{what}: the new one");

        assert!(store.delete("work", ORIGIN).unwrap(), "{what}: a delete with the old origin removes the credential");
        assert!(got(store.as_ref(), "work", other).unwrap().is_none(), "{what}: nothing stays after the delete");
        assert!(!store.delete("work", ORIGIN).unwrap(), "{what}: twin: nothing stored, nothing removed");
    }
    assert_eq!(names(&config.join("credentials")), BTreeSet::new(), "no file stays");
}

/// K12: a write removes the temp files of an earlier crashed write of the same name, and no other file.
#[test]
fn a_write_removes_crashed_temp_files() {
    let home = private_tempdir();
    let config = home.path().join("ferrobase");
    let store = FileStore::new(&config);
    store.put("work", ORIGIN, &Credential::new("token-one")).unwrap();
    let dir = config.join("credentials");
    for name in [".work.tmp-01JFCRASH0000000000000000", ".home.tmp-01JFCRASH0000000000000000", "home"] {
        std::fs::write(dir.join(name), b"{}").unwrap();
        set_mode(&dir.join(name), 0o600);
    }

    store.put("work", ORIGIN, &Credential::new("token-two")).unwrap();
    let left = BTreeSet::from([".home.tmp-01JFCRASH0000000000000000", "home", "work"].map(str::to_owned));
    assert_eq!(names(&dir), left, "the crashed temp file of work went; the files of home stay");
}

/// K13: on a system with no native keychain store, `keyring` gives a store in memory that keeps nothing after the
/// process; the keychain store refuses there with `token_store` before any keychain call. Twin: the systems with a
/// native store.
#[test]
fn no_native_keychain_is_refused() {
    for os in ["linux", "macos", "ios", "freebsd", "openbsd"] {
        assert!(keychain_available(os), "{os} has a native store");
    }
    for os in ["windows", "android", "netbsd", "illumos"] {
        assert!(!keychain_available(os), "{os} has no native store");
        let store = KeychainStore::for_os(os);
        let results = [
            ("probe", store.probe().map(|()| None)),
            ("get", got(&store, "work", ORIGIN)),
            ("put", store.put("work", ORIGIN, &Credential::new("token-work")).map(|()| None)),
            ("delete", store.delete("work", ORIGIN).map(|_| None)),
        ];
        for (call, result) in results {
            assert_refused(result, &format!("{call} on {os}"));
        }
    }
}

/// K4: a credential file or directory with a group or other bit, or a symbolic link, is refused with `token_store`
/// and no value comes back; twin: mode 0600 in a 0700 directory passes.
#[test]
fn a_loose_file_is_refused() {
    let home = private_tempdir();
    let config = home.path().join("ferrobase");
    let store = FileStore::new(&config);
    store.put("work", ORIGIN, &Credential::new("token-work")).unwrap();
    let dir = config.join("credentials");
    let file = dir.join("work");

    set_mode(&file, 0o644);
    assert_refused(got(&store, "work", ORIGIN), "a file with mode 0644");
    set_mode(&file, 0o640);
    assert_refused(got(&store, "work", ORIGIN), "a file with mode 0640");
    set_mode(&file, 0o600);
    assert!(got(&store, "work", ORIGIN).unwrap().as_deref() == Some("token-work"), "twin: mode 0600 passes");

    set_mode(&dir, 0o755);
    assert_refused(got(&store, "work", ORIGIN), "a directory with mode 0755");
    set_mode(&dir, 0o700);
    assert!(got(&store, "work", ORIGIN).unwrap().is_some(), "twin: a directory with mode 0700 passes");

    // A link to a private file with a valid credential: only the link makes it a refusal.
    let target = home.path().join("elsewhere");
    std::fs::copy(&file, &target).unwrap();
    set_mode(&target, 0o600);
    std::os::unix::fs::symlink(&target, dir.join("linked")).unwrap();
    assert_refused(got(&store, "linked", ORIGIN), "a symbolic link");
    std::fs::rename(&target, dir.join("linked-twin")).unwrap();
    assert!(got(&store, "linked-twin", ORIGIN).unwrap().is_some(), "twin: the same file with no link passes");

    // A link in place of the directory.
    let moved = home.path().join("moved");
    std::fs::rename(&dir, &moved).unwrap();
    std::os::unix::fs::symlink(&moved, &dir).unwrap();
    assert_refused(got(&store, "work", ORIGIN), "a linked directory");
}

/// K8: the memory store keeps a credential for its context and origin, and deletes it.
#[test]
fn memory_store_round_trip() {
    let store = MemoryStore::new();
    assert!(got(&store, "work", ORIGIN).unwrap().is_none(), "empty");
    store.put("work", ORIGIN, &Credential::new("token-work")).unwrap();
    assert!(got(&store, "work", ORIGIN).unwrap().as_deref() == Some("token-work"), "put, then get");
    assert!(got(&store, "work", "https://other.example").unwrap().is_none(), "another origin gets nothing");
    assert!(got(&store, "home", ORIGIN).unwrap().is_none(), "another context gets nothing");
    assert!(store.delete("work", ORIGIN).unwrap(), "the delete removed a credential");
    assert!(got(&store, "work", ORIGIN).unwrap().is_none(), "deleted");
}

/// K9: with no `--token-store`, a failed keychain gives the file store and one warning that names its path;
/// `--token-store keychain` gives the error; `--token-store file` does not open the keychain.
#[test]
fn open_store_falls_back_to_the_file() {
    let home = private_tempdir();
    let config = home.path().join("ferrobase");
    let failing =
        || -> Result<Box<dyn CredentialStore>, RemoteError> { Err(RemoteError::new("token_store", "no session bus", Exit::Failure)) };
    let working = || -> Result<Box<dyn CredentialStore>, RemoteError> { Ok(Box::new(MemoryStore::new())) };
    let refused = || -> Result<Box<dyn CredentialStore>, RemoteError> { panic!("the keychain was opened") };

    let opened = match open_store_with(None, &config, &failing) {
        Ok(opened) => opened,
        Err(error) => panic!("a failed keychain with no --token-store gives an error, not the file store: {error}"),
    };
    assert_eq!(opened.kind, StoreKind::File);
    let path = config.join("credentials");
    let warning = opened.warning.unwrap_or_default();
    assert!(warning.contains(&path.display().to_string()), "the warning names the path: {warning}");
    opened.store.put("work", ORIGIN, &Credential::new("token-work")).unwrap();
    assert!(path.join("work").exists(), "the credential is in the file store");

    let opened = open_store_with(None, &config, &working).unwrap();
    assert_eq!((opened.kind, opened.warning), (StoreKind::Keychain, None), "twin: a working keychain, no warning");

    match open_store_with(Some(StoreKind::Keychain), &config, &failing) {
        Err(error) => assert_eq!((error.code.as_str(), error.exit), ("token_store", Exit::Failure)),
        Ok(opened) => panic!("--token-store keychain with a failed keychain gave the store {:?}", opened.kind),
    }

    let opened = open_store_with(Some(StoreKind::File), &config, &refused).unwrap();
    assert_eq!((opened.kind, opened.warning), (StoreKind::File, None));
}
