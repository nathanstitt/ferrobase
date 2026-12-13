//! The key file of tokens and codes: its first creation by many starts at once, and a file that is cut short.
#![cfg(unix)]

use std::io::ErrorKind;
use std::os::unix::fs::PermissionsExt;
use std::sync::{Arc, Barrier};

use ferrobase_js::{FileTokenKey, TokenKey};

const PARTS: &[&[u8]] = &[b"form", b"app", b"payload"];

/// Review m2: starts that race for the first key file all succeed and all hold the same key (the loser reads the file of
/// the winner, which is whole when it is visible).
#[test]
fn concurrent_first_starts_all_end_with_one_key_and_no_failure() {
    const THREADS: usize = 8;
    for _round in 0..40 {
        let dir = tempfile::tempdir().unwrap();
        let data = Arc::new(dir.path().join("data"));
        let barrier = Arc::new(Barrier::new(THREADS));
        let starts: Vec<_> = (0..THREADS)
            .map(|_| {
                let (data, barrier) = (data.clone(), barrier.clone());
                std::thread::spawn(move || {
                    barrier.wait();
                    FileTokenKey::open_or_create(&data).map(|key| (key.token_mac(PARTS), key.code_mac(PARTS)))
                })
            })
            .collect();
        let macs: Vec<_> = starts.into_iter().map(|start| start.join().unwrap().expect("a first start must not fail")).collect();
        assert!(macs.windows(2).all(|pair| pair[0] == pair[1]), "the starts hold two keys");
        let key_file = data.join("server-code.key");
        assert_eq!(std::fs::metadata(&key_file).unwrap().len(), 32);
        assert_eq!(std::fs::metadata(&key_file).unwrap().permissions().mode() & 0o777, 0o600);
        // The temporary files of the losers are gone: the directory holds the key file only.
        let names: Vec<_> = std::fs::read_dir(&*data).unwrap().map(|entry| entry.unwrap().file_name()).collect();
        assert_eq!(names, vec![std::ffi::OsString::from("server-code.key")]);
    }
}

/// Review m2: a key file that a crash cut short stops the start with a message that names the file.
#[test]
fn a_truncated_key_file_stops_the_start_and_names_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let key_file = dir.path().join("server-code.key");
    std::fs::write(&key_file, [7_u8; 10]).unwrap();
    std::fs::set_permissions(&key_file, std::fs::Permissions::from_mode(0o600)).unwrap();
    let Err(error) = FileTokenKey::open_or_create(dir.path()) else { panic!("a short key file must stop the start") };
    assert_eq!(error.kind(), ErrorKind::InvalidData);
    let message = error.to_string();
    assert!(message.contains(&key_file.display().to_string()) && message.contains("32 bytes"), "{message}");
    assert_eq!(std::fs::read(&key_file).unwrap(), vec![7_u8; 10], "the file is not replaced");
}
