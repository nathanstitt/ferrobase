//! The keys `backup.*` and the backup key of the env (plan 1e-6, Task 8, a security task): the values and their refusals,
//! the one env name `FERROBASE_BACKUP_KEY`, and the two secrets that never reach a message or a `Debug` text.
//!
//! Test rules: no sleep, no poll, no bound on elapsed time, no random input.
use std::{collections::BTreeMap, os::unix::fs::PermissionsExt as _, path::Path, process::Command};

use ferrobase::{
    AuthStart,
    backup_settings::{BackupSettings, BackupTargetChoice, EnvS3Secret, backup_key},
    serve_settings,
};
use ferrobase_config::EnvValues;
use ferrobase_s3::S3Secret as _;

/// A start whose data directory holds `ferrobase.toml` with `text`.
fn config(dir: &Path, text: &str) -> AuthStart {
    let path = dir.join("ferrobase.toml");
    std::fs::write(&path, text).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    AuthStart { flags: vec![("http.publicUrl".into(), "https://a.example".into())], env_file: None, config: None, ..Default::default() }
}

fn resolve(data: &Path, text: &str) -> anyhow::Result<BackupSettings> {
    let registry = serve_settings::registry().unwrap();
    let layers = serve_settings::layers(data, None, None, &config(data, text))?;
    layers.check(&registry)?;
    BackupSettings::resolve(&layers, &registry, data)
}

fn env(process: &[(&str, &str)], file: &[(&str, &str)]) -> EnvValues {
    let map = |pairs: &[(&str, &str)]| pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect::<BTreeMap<_, _>>();
    EnvValues::new(map(process), map(file))
}

const S3_KEYS: &str =
    "[backup]\ntarget = \"s3\"\n[backup.s3]\nendpoint = \"https://s3.example\"\nbucket = \"b-g2\"\naccessKeyId = \"AKIAG2\"\n";

/// G1: with no key the backups have no schedule, a local target below the data directory, and keep 7.
#[test]
fn the_defaults() {
    let dir = ferrobase_testlog::private_tempdir();
    let settings = resolve(dir.path(), "").unwrap();
    assert_eq!(settings.schedule, None);
    assert_eq!(settings.target, BackupTargetChoice::Local { dir: dir.path().join("backups/local") });
    assert_eq!(settings.keep, 7);
    assert!(!settings.s3_keys_unused);
    assert!(settings.cron().is_none());
}

/// G2: each rule refuses with the key and its source, and a value of a text key is never printed.
#[test]
fn each_rule() {
    let dir = ferrobase_testlog::private_tempdir();
    let data = dir.path();
    let below = |part: &str| format!("[backup]\ndir = {:?}\n", data.join(part).display().to_string());
    let refused: Vec<(String, &str)> = vec![
        ("[backup]\nschedule = \"61 * * * *\"\n".into(), "backup.schedule"),
        ("[backup]\nschedule = \"0 0 30 2 *\"\n".into(), "backup.schedule"),
        ("[backup]\ntarget = \"mk-g2-ftp\"\n".into(), "backup.target"),
        ("[backup]\ndir = \"mk-g2-rel/x\"\n".into(), "backup.dir"),
        (below("db/x"), "backup.dir"),
        // A `..` is refused, also when the folded path would be fine: the kernel resolves it after a link.
        (below("sub/../db/y"), "backup.dir"),
        (below("sub/../ok"), "backup.dir"),
        // The roots of the pre-migration sets and of the work files.
        (below("backups/pre-migration"), "backup.dir"),
        (below("backups/pre-migration/x"), "backup.dir"),
        (below("backups/work"), "backup.dir"),
        (below("backups/work/x"), "backup.dir"),
        (below("db"), "backup.dir"),
        (below("files/x"), "backup.dir"),
        (below(""), "backup.dir"),
        ("[backup]\nkeep = 0\n".into(), "backup.keep"),
        ("[backup]\nkeep = 1001\n".into(), "backup.keep"),
        ("[backup]\ntarget = \"s3\"\n".into(), "backup.s3.endpoint"),
        (S3_KEYS.replace("https://s3.example", "http://mk-g2.example"), "backup.s3.endpoint"),
        (S3_KEYS.replace("b-g2", "MK_G2"), "backup.s3.bucket"),
        (format!("{S3_KEYS}prefix = \"/mk-g2\"\n"), "backup.s3.prefix"),
        ("[backup]\ntarget = \"s3\"\nschedule = [\"0 0 * * *\"]\n".into(), "backup.schedule"),
    ];
    for (text, key) in &refused {
        let error = format!("{:#}", resolve(data, text).expect_err(text));
        assert!(error.contains(key), "{key}: {error}");
        assert!(error.contains("ferrobase.toml") || error.contains("when backup.target is s3"), "the source of {key}: {error}");
        assert!(!error.contains("mk-g2"), "a value in the message of {key}: {error}");
    }
    let schedule = format!("{:#}", resolve(data, "[backup]\nschedule = \"61 * * * *\"\n").unwrap_err());
    assert!(schedule.contains("minute"), "the field of the schedule: {schedule}");
    // The twins: the same keys with a good value.
    let ok = resolve(data, "[backup]\nschedule = \"30 2 * * *\"\nkeep = 1000\n").unwrap();
    assert_eq!((ok.schedule.as_deref(), ok.keep, ok.cron().is_some()), (Some("30 2 * * *"), 1000, true));
    let elsewhere = resolve(data, &format!("[backup]\ndir = {:?}\n", dir.path().join("elsewhere").display().to_string())).unwrap();
    assert_eq!(elsewhere.target, BackupTargetChoice::Local { dir: data.join("elsewhere") });

    let s3 = resolve(data, &format!("{S3_KEYS}prefix = \"deploy/one\"\nregion = \"eu-west-1\"\n")).unwrap();
    let BackupTargetChoice::S3(config) = &s3.target else { panic!("not s3: {:?}", s3.target) };
    assert_eq!((config.bucket(), config.prefix(), config.region()), ("b-g2", "deploy/one", "eu-west-1"));
    assert_eq!(config.endpoint().as_str(), "https://s3.example/");
    assert!(!s3.s3_keys_unused);
    let unused = resolve(data, "[backup.s3]\nbucket = \"b-g2\"\n").unwrap();
    assert!(unused.s3_keys_unused, "a backup.s3 key with the local target is noted");
}

/// G7: `backup.dir` never overlaps the live data: not a parent of the data directory, not inside `restore` or `replaced`,
/// and a link to a live place is followed; `<data>/backups/...` stays allowed.
#[test]
fn the_dir_does_not_overlap_the_live_data() {
    let dir = ferrobase_testlog::private_tempdir();
    let data = dir.path().join("data");
    std::fs::create_dir_all(data.join("db")).unwrap();
    std::os::unix::fs::symlink(data.join("db"), dir.path().join("link-to-db")).unwrap();
    std::os::unix::fs::symlink(&data, dir.path().join("link-to-data")).unwrap();
    let dir_of = |path: &Path| format!("[backup]\ndir = {:?}\n", path.display().to_string());
    let refused = [
        dir.path().to_path_buf(),
        dir.path().join("data/../data/x/.."),
        data.join("restore"),
        data.join("restore/x/y"),
        data.join("replaced/2026"),
        dir.path().join("link-to-db/inside"),
        dir.path().join("link-to-data"),
        dir.path().join("link-to-data/files/x"),
    ];
    for path in &refused {
        let error = format!("{:#}", resolve(&data, &dir_of(path)).expect_err(&path.display().to_string()));
        assert!(error.contains("backup.dir"), "{}: {error}", path.display());
    }
    for allowed in [data.join("backups/x"), data.join("backups/local"), dir.path().join("elsewhere"), dir.path().join("data-other")] {
        resolve(&data, &dir_of(&allowed)).unwrap_or_else(|error| panic!("{}: {error:#}", allowed.display()));
    }
}

/// G3: only the exact env name of the key passes the section check, and the value is not in the output.
#[test]
fn the_env_name_of_the_key() {
    let dir = ferrobase_testlog::private_tempdir();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let show = |name: &str| {
        Command::new(env!("CARGO_BIN_EXE_ferrobase"))
            .args(["config", "show", "--data"])
            .arg(&data)
            .args(["--public-url", "https://a.example"])
            .env(name, "mk-g3-value")
            .output()
            .unwrap()
    };
    let output = show("FERROBASE_BACKUP_KEY");
    assert_eq!(output.status.code(), Some(0), "{}", String::from_utf8_lossy(&output.stderr));
    assert!(!String::from_utf8_lossy(&output.stdout).contains("mk-g3") && !String::from_utf8_lossy(&output.stderr).contains("mk-g3"));
    let output = show("FERROBASE_BACKUP_KEYS");
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("FERROBASE_BACKUP_KEYS") && !stderr.contains("mk-g3"), "{stderr}");
}

/// G4: a bad key text is an error that names the env name and the place, never the text; a good key prints no text.
#[test]
fn a_bad_key_text_is_not_printed() {
    let error = backup_key(&env(&[("FERROBASE_BACKUP_KEY", "mk-g4-not-a-key")], &[])).expect_err("a bad key");
    let text = format!("{error:#} {error:?}");
    assert!(text.contains("FERROBASE_BACKUP_KEY") && text.contains("process environment") && !text.contains("mk-g4"), "{text}");
    let error = backup_key(&env(&[], &[("FERROBASE_BACKUP_KEY", "mk-g4-not-a-key")])).expect_err("a bad key in the file");
    let text = format!("{error:#} {error:?}");
    assert!(text.contains("FERROBASE_BACKUP_KEY") && text.contains(".env file") && !text.contains("mk-g4"), "{text}");
    const GOOD: &str = "MDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3ODlhYmNkZWY";
    let key = backup_key(&env(&[("FERROBASE_BACKUP_KEY", GOOD)], &[])).unwrap();
    assert!(key.is_some());
    assert!(!format!("{key:?}").contains(GOOD) && !format!("{key:?}").contains(&GOOD[..8]));
    assert!(backup_key(&env(&[], &[])).unwrap().is_none(), "no key is no error");
}

/// G6: a start with the S3 target and a schedule needs the backup key; the local target and an S3 target with no schedule
/// need none; a bad key stops with no text of it.
#[test]
fn the_start_needs_the_key_for_a_scheduled_s3_target() {
    const GOOD: &str = "MDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3ODlhYmNkZWY";
    let dir = ferrobase_testlog::private_tempdir();
    let scheduled = resolve(dir.path(), &S3_KEYS.replacen("[backup]\n", "[backup]\nschedule = \"0 3 * * *\"\n", 1)).unwrap();
    let error = format!("{:#}", scheduled.start_key(&env(&[], &[])).expect_err("no key"));
    assert!(error.contains("FERROBASE_BACKUP_KEY") && error.contains("backup new-key") && error.contains("backup.target"), "{error}");
    assert!(scheduled.start_key(&env(&[("FERROBASE_BACKUP_KEY", GOOD)], &[])).unwrap().is_some());
    let error = format!("{:#}", scheduled.start_key(&env(&[("FERROBASE_BACKUP_KEY", "mk-g6")], &[])).expect_err("bad key"));
    assert!(error.contains("FERROBASE_BACKUP_KEY") && !error.contains("mk-g6"), "{error}");
    let unscheduled = resolve(dir.path(), S3_KEYS).unwrap();
    assert!(unscheduled.start_key(&env(&[], &[])).unwrap().is_none(), "the twin: no schedule needs no key");
    let local = resolve(dir.path(), "[backup]\nschedule = \"0 3 * * *\"\n").unwrap();
    assert!(local.start_key(&env(&[], &[])).unwrap().is_none(), "the twin: a local target needs no key");
}

/// G5: the S3 secret of the backups comes from the env, and its `Debug` holds no value.
#[test]
fn the_s3_secret_of_the_env() {
    let secret = EnvS3Secret::of(&env(&[("FERROBASE_BACKUP_S3_SECRET_ACCESS_KEY", "mk-g5")], &[]));
    assert_eq!(secret.secret().unwrap().as_deref().map(String::as_str), Some("mk-g5"));
    assert!(!format!("{secret:?}").contains("mk-g5"));
    let from_file = EnvS3Secret::of(&env(&[], &[("FERROBASE_BACKUP_S3_SECRET_ACCESS_KEY", "mk-g5")]));
    assert_eq!(from_file.secret().unwrap().as_deref().map(String::as_str), Some("mk-g5"));
    let none = EnvS3Secret::of(&env(&[], &[]));
    assert!(none.secret().unwrap().is_none());
    assert_eq!(secret.generation(), 0);
}
