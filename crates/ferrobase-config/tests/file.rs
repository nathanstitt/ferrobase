//! The configuration file: its entries, and the owner, mode, type and size checks (Task 3 of part 1e-1).

use std::{os::unix::fs::PermissionsExt as _, path::Path};

use ferrobase_config::{ConfigFile, FileRule, FileValue, read_checked_file};

fn write(path: &Path, text: &str, mode: u32) {
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

fn euid() -> u32 {
    nix::unistd::geteuid().as_raw()
}

#[test]
fn c1_leaves_become_dotted_keys() {
    let dir = ferrobase_testlog::private_tempdir();
    let path = dir.path().join("ferrobase.toml");
    write(
        &path,
        "[serverCode]\nwriteRuntimes = 4\n[http]\nsourceMaps = true\nallowOrigin = [\"https://b.example\"]\nauth.roles = [\"owner\"]\n",
        0o644,
    );
    let file = ConfigFile::read(&path).unwrap();
    let entries = file.entries();
    assert_eq!(entries["serverCode.writeRuntimes"], FileValue::Text("4".into()));
    assert_eq!(entries["http.sourceMaps"], FileValue::Text("true".into()));
    assert_eq!(entries["http.allowOrigin"], FileValue::List(vec!["https://b.example".into()]));
    assert_eq!(entries["http.auth.roles"], FileValue::List(vec!["owner".into()]));
    assert_eq!(entries["serverCode"], FileValue::Table);
    assert_eq!(entries.values().filter(|value| **value != FileValue::Table).count(), 4);
    assert_eq!(file.path(), path.as_path());
}

#[test]
fn c2_other_types_are_refused_with_the_key() {
    let dir = ferrobase_testlog::private_tempdir();
    for (text, key) in [("a.b = inf\n", "a.b"), ("a.b = 1979-05-27\n", "a.b"), ("a.b = [1, 2]\n", "a.b"), ("[[a.b]]\nc = 1\n", "a.b")] {
        let path = dir.path().join("f.toml");
        write(&path, text, 0o600);
        let error = ConfigFile::read(&path).err().unwrap();
        assert!(error.message.contains(key) && error.message.contains("f.toml"), "{text}: {}", error.message);
    }
}

#[test]
fn c3_a_file_that_others_can_write_is_refused() {
    let dir = ferrobase_testlog::private_tempdir();
    let path = dir.path().join("ferrobase.toml");
    for mode in [0o664, 0o646, 0o666] {
        write(&path, "a.b = 1\n", mode);
        let error = ConfigFile::read(&path).err().unwrap();
        assert!(error.message.contains("ferrobase.toml") && error.message.contains("write"), "{mode:o}: {}", error.message);
    }
    write(&path, "a.b = 1\n", 0o644);
    assert!(ConfigFile::read(&path).is_ok(), "the twin: a file that only its owner writes is read");
}

#[test]
fn c4_owner_and_link_checks() {
    let dir = ferrobase_testlog::private_tempdir();
    let path = dir.path().join("real.toml");
    write(&path, "a.b = 1\n", 0o644);
    let other = euid().wrapping_add(1).max(1);
    let error = ConfigFile::read_as(&path, other).err().unwrap();
    assert!(error.message.contains("owner"), "{}", error.message);
    let link = dir.path().join("ferrobase.toml");
    std::os::unix::fs::symlink(&path, &link).unwrap();
    let file = ConfigFile::read(&link).unwrap();
    assert_eq!(file.path(), link.as_path(), "the twin: one link to a good file is read, and named as given");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666)).unwrap();
    assert!(ConfigFile::read(&link).is_err(), "the checks are on the target of a link");
}

#[test]
fn c5_size_limit_and_no_text_in_messages() {
    let dir = ferrobase_testlog::private_tempdir();
    let path = dir.path().join("big.toml");
    let mut text = String::from("a.b = \"");
    text.push_str(&"x".repeat(1024 * 1024));
    text.push_str("\"\n");
    write(&path, &text, 0o600);
    let error = ConfigFile::read(&path).err().unwrap();
    assert!(error.message.contains("1 MiB") && error.message.contains("big.toml"), "{}", error.message);
    write(&path, "a.b = \"fb-marker-file-text-7c20\nbroken", 0o600);
    let error = ConfigFile::read(&path).err().unwrap();
    assert!(!error.message.contains("fb-marker-file-text-7c20"), "{}", error.message);
    write(&path, "a.b = \"fb-marker-file-text-7c20\"\n", 0o600);
    let file = ConfigFile::read(&path).unwrap();
    assert!(!format!("{file:?}").contains("fb-marker-file-text-7c20"), "Debug prints keys only");
}

#[test]
fn c6_find_reads_the_default_or_the_given_file() {
    let dir = ferrobase_testlog::private_tempdir();
    assert!(ConfigFile::find(dir.path(), None).unwrap().is_none());
    write(&dir.path().join("ferrobase.toml"), "a.b = 1\n", 0o600);
    // The table `a` has an entry of its own beside its leaf `a.b`.
    assert_eq!(ConfigFile::find(dir.path(), None).unwrap().unwrap().entries().len(), 2);
    let missing = dir.path().join("none.toml");
    assert!(ConfigFile::find(dir.path(), Some(&missing)).err().unwrap().message.contains("none.toml"));
}

#[test]
fn c7_a_fifo_and_a_link_to_a_link_are_refused_with_no_wait() {
    let dir = ferrobase_testlog::private_tempdir();
    let fifo = dir.path().join("fifo.toml");
    nix::unistd::mkfifo(&fifo, nix::sys::stat::Mode::from_bits_truncate(0o600)).unwrap();
    let error = ConfigFile::read(&fifo).err().unwrap();
    assert!(error.message.contains("fifo.toml") && error.message.contains("not a file"), "{}", error.message);
    let real = dir.path().join("real.toml");
    write(&real, "a.b = 1\n", 0o600);
    let first = dir.path().join("first.toml");
    let second = dir.path().join("second.toml");
    std::os::unix::fs::symlink(&real, &first).unwrap();
    std::os::unix::fs::symlink(&first, &second).unwrap();
    let error = ConfigFile::read(&second).err().unwrap();
    assert!(error.message.contains("second.toml") && error.message.contains("link"), "{}", error.message);
}

#[test]
fn c8_a_quoted_dot_key_and_a_table_key_do_not_merge() {
    let dir = ferrobase_testlog::private_tempdir();
    let path = dir.path().join("ferrobase.toml");
    write(&path, "\"a.b\" = 1\n[a]\nb = 2\n", 0o600);
    let error = ConfigFile::read(&path).err().unwrap();
    assert!(error.message.contains("a.b") && error.message.contains("two times"), "{}", error.message);
}

/// Final review M2: the messages of the reader do not print a name that is not of the form of a key.
#[test]
fn c10_a_name_that_is_not_a_key_is_not_printed_by_the_reader() {
    let dir = ferrobase_testlog::private_tempdir();
    let path = dir.path().join("ferrobase.toml");
    let marker = "sk_live_MARKER_7c55";
    for (text, what) in [
        (format!("\"{marker}\" = 1979-05-27\n"), "a date"),
        (format!("\"{marker}\" = [1, 2]\n"), "an array"),
        (format!("\"{marker}.x\" = 1\n[\"{marker}\"]\nx = 2\n"), "two times"),
    ] {
        write(&path, &text, 0o600);
        let error = ConfigFile::read(&path).err().unwrap();
        assert!(!error.message.contains(marker), "{what}: {}", error.message);
        assert!(error.message.contains("ferrobase.toml"), "{what}: {}", error.message);
    }
    // The twin: a name of the form of a key is named.
    write(&path, "a.b = 1979-05-27\n", 0o600);
    assert!(ConfigFile::read(&path).err().unwrap().message.contains("a.b"));
}

#[test]
fn c12_a_float_is_read_as_its_text() {
    let dir = ferrobase_testlog::private_tempdir();
    let path = dir.path().join("ferrobase.toml");
    write(&path, "[probe]\nhost = 0.25\n", 0o600);
    let file = ConfigFile::read(&path).unwrap();
    assert_eq!(file.entries()["probe.host"], FileValue::Text("0.25".into()));
    // A float stays a float in its text, so an integer key refuses it.
    for (given, text) in [("1.0", "1.0"), ("1e3", "1000.0"), ("3e1", "30.0")] {
        write(&path, &format!("[probe]\nhost = {given}\n"), 0o600);
        assert_eq!(ConfigFile::read(&path).unwrap().entries()["probe.host"], FileValue::Text(text.into()), "{given}");
    }
    for given in ["nan", "inf", "-inf"] {
        write(&path, &format!("[probe]\nhost = {given}\n"), 0o600);
        let error = ConfigFile::read(&path).err().unwrap();
        assert!(error.message.contains("a float that is not finite") && error.message.contains("probe.host"), "{given}: {}", error.message);
    }
}

/// G1: a file of the operator that is read with a rule: a key has no bit for the group or others, and the limit is the
/// limit of the rule, named in the message.
#[test]
fn g1_a_checked_file_with_a_rule() {
    let dir = ferrobase_testlog::private_tempdir();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let key = FileRule { max_bytes: 100, private: true };
    let path = dir.path().join("key.pem");

    write(&path, "secret", 0o600);
    let bytes = read_checked_file(&path, "TLS key file", key).unwrap();
    assert_eq!(bytes.as_slice(), b"secret", "the twin: a file of mode 0600 is read");
    for mode in [0o640, 0o604, 0o660, 0o606] {
        write(&path, "secret", mode);
        let error = read_checked_file(&path, "TLS key file", key).err().unwrap();
        assert!(
            error.message.starts_with("the TLS key file ")
                && error.message.contains("key.pem")
                && error.message.contains("the group and others must have no access"),
            "{mode:o}: {}",
            error.message
        );
        assert!(!error.message.contains("secret"), "no file text in a message");
    }

    write(&path, &"x".repeat(101), 0o600);
    let error = read_checked_file(&path, "TLS key file", key).err().unwrap();
    assert!(error.message.contains("larger than 100 bytes") && error.message.contains("key.pem"), "{}", error.message);
    write(&path, &"x".repeat(100), 0o600);
    assert_eq!(read_checked_file(&path, "TLS key file", key).unwrap().len(), 100, "the twin: the limit itself passes");

    let real = dir.path().join("real.pem");
    write(&real, "secret", 0o600);
    let first = dir.path().join("first.pem");
    let second = dir.path().join("second.pem");
    std::os::unix::fs::symlink(&real, &first).unwrap();
    std::os::unix::fs::symlink(&first, &second).unwrap();
    let error = read_checked_file(&second, "TLS key file", key).err().unwrap();
    assert!(error.message.contains("second.pem") && error.message.contains("link to a link"), "{}", error.message);
    assert_eq!(read_checked_file(&first, "TLS key file", key).unwrap().as_slice(), b"secret", "the twin: one link is followed");

    let fifo = dir.path().join("fifo.pem");
    nix::unistd::mkfifo(&fifo, nix::sys::stat::Mode::from_bits_truncate(0o600)).unwrap();
    let error = read_checked_file(&fifo, "TLS key file", key).err().unwrap();
    assert!(error.message.contains("fifo.pem") && error.message.contains("not a file"), "{}", error.message);
    let error = read_checked_file(dir.path(), "TLS key file", key).err().unwrap();
    assert!(error.message.contains("not a file"), "a directory: {}", error.message);

    // A certificate: the group and others may read it, and may not write it.
    let cert = FileRule { max_bytes: 100, private: false };
    write(&path, "chain", 0o644);
    assert_eq!(read_checked_file(&path, "TLS certificate file", cert).unwrap().as_slice(), b"chain");
    for mode in [0o664, 0o646, 0o666] {
        write(&path, "chain", mode);
        let error = read_checked_file(&path, "TLS certificate file", cert).err().unwrap();
        assert!(
            error.message.starts_with("the TLS certificate file ") && error.message.contains("must not write it"),
            "{mode:o}: {}",
            error.message
        );
    }
}

#[test]
fn c9_a_dangling_link_is_not_called_a_link_to_a_link() {
    let dir = ferrobase_testlog::private_tempdir();
    let link = dir.path().join("ferrobase.toml");
    std::os::unix::fs::symlink(dir.path().join("gone.toml"), &link).unwrap();
    let error = ConfigFile::read(&link).err().unwrap();
    assert!(error.message.contains("ferrobase.toml") && !error.message.contains("link to a link"), "{}", error.message);
}
