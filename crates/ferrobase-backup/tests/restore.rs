//! Task 7 of part 1e-6: the restore (R1 to R8, and the checks of the security review).
//!
//! Test rules: no sleep, no poll with a deadline, no bound on elapsed time (`HANG_GUARD` is a wait that only a failure
//! reaches); no random input (a set id and a nonce are random by design); the test S3 server binds `127.0.0.1:0` and its
//! clock is a `TestClock`; each local directory is a 0700 tempdir.

use bytes::Bytes;
use ferrobase_backup::copy::{Pacer, open_source};
use ferrobase_backup::manifest::{Kind, Manifest, SetId, seal_text};
use ferrobase_backup::parts::{BackupParts, BackupSource};
use ferrobase_backup::restore::{RestoreArgs, RestoreReport, SWITCH_MARKER, SwitchFault, SwitchHooks, restore, restore_with_hooks};
use ferrobase_backup::sealed::{open_file, seal_file};
use ferrobase_backup::target::{LocalTarget, Target, claim_owner};
use ferrobase_backup::writer::{SetSource, write_set};
use ferrobase_backup::{BackupError, BackupKey, S3Target};
use ferrobase_data::files::{FileLimits, FileRecord, FileUrlKey, Files, PutFile};
use ferrobase_data::{Database, DbError, Durability, Options, PackageName, Schema, TestClock, database_file};
use ferrobase_s3::test_server::S3Server;
use ferrobase_s3::{S3Config, S3Error, S3Secret};
use sha2::{Digest as _, Sha256};
use std::future::Future;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;
use tokio::sync::mpsc;
use zeroize::Zeroizing;

/// The one wait that a failure reaches.
const HANG_GUARD: Duration = Duration::from_secs(60);
const SCHEMA: &str = r#"{"formatVersion": 6, "collections": {}}"#;
const ACCESS_KEY: &str = "AKIATESTBACKUP";
const SECRET: &str = "mk-secret-r7";
const REGION: &str = "eu-test-1";
const BUCKET: &str = "test-bucket";
const PREFIX: &str = "bk";
const AT_MS: i64 = 1_765_681_200_000;
const RESTORE_MS: i64 = AT_MS + 10_000;
/// The name of the `replaced/` directory of a restore at `RESTORE_MS`.
const RESTORE_STAMP: &str = "20251214T030010Z";
/// The backup owner id of another deployment.
const FOREIGN: &str = "ffeeddccbbaa99887766554433221100";

async fn guard<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(HANG_GUARD, future).await.expect("the wait of the test passed HANG_GUARD")
}

struct FixedSecret;

impl S3Secret for FixedSecret {
    fn generation(&self) -> u64 {
        0
    }

    fn secret(&self) -> Result<Option<Zeroizing<String>>, S3Error> {
        Ok(Some(Zeroizing::new(SECRET.to_string())))
    }
}

/// A part that writes `probe-bytes`.
struct Probe;

impl BackupSource for Probe {
    fn place(&self) -> &Path {
        Path::new("probe/store.bin")
    }

    fn snapshot(&self, out: &mut std::fs::File) -> std::io::Result<()> {
        use std::io::Write as _;
        out.write_all(b"probe-bytes")
    }
}

fn probe_parts() -> BackupParts {
    let mut parts = BackupParts::default();
    parts.register("probe", Arc::new(Probe)).unwrap();
    parts
}

struct UrlKey;

impl FileUrlKey for UrlKey {
    fn file_url_mac(&self, _parts: &[&[u8]]) -> Result<[u8; 32], DbError> {
        Ok([7; 32])
    }
}

fn private_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

fn private_subdir(path: &Path) {
    std::fs::create_dir_all(path).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
}

fn key_text(n: u8) -> String {
    data_encoding::BASE64URL_NOPAD.encode(&[n; 32])
}

fn key(n: u8) -> Arc<BackupKey> {
    Arc::new(BackupKey::parse(&key_text(n)).unwrap())
}

fn sha_hex(bytes: &[u8]) -> String {
    data_encoding::HEXLOWER.encode(&Sha256::digest(bytes))
}

fn raw_hash(hex: &str) -> [u8; 32] {
    data_encoding::HEXLOWER.decode(hex.as_bytes()).unwrap().try_into().unwrap()
}

const UPLOADS: [&[u8]; 3] = [b"blob one", b"blob two, a little longer", b"blob three"];

/// The source deployment: a database with three uploads and a `_file_store` row.
struct Origin {
    dir: tempfile::TempDir,
    data: PathBuf,
    files: Arc<Files>,
    /// The hashes of the uploads, sorted: the order of `blobs.txt`.
    hashes: Vec<String>,
    old_id: String,
    /// The backup owner id of the deployment.
    owner: String,
}

impl Origin {
    async fn new(uploads: &[&[u8]]) -> Origin {
        let dir = private_dir();
        let data = dir.path().join("data");
        let db_dir = data.join("db");
        private_subdir(&db_dir);
        let schema = Schema::from_compiled(&PackageName::parse("demo").unwrap(), SCHEMA).unwrap();
        let options = Options { durability: Durability::Off, ..Options::default() };
        let db = Arc::new(Database::open(&db_dir, schema, options).unwrap());
        let limits = FileLimits { max_upload_bytes: 1024, url_life: Duration::from_secs(60), unattached: Duration::from_secs(60) };
        let files = Arc::new(Files::open(&data.join("files"), db.clone(), Arc::new(UrlKey), limits, "https://a.example".into()).unwrap());
        let mut hashes = Vec::new();
        for bytes in uploads {
            let (sender, receiver) = mpsc::channel(2);
            sender.try_send(Ok(Bytes::copy_from_slice(bytes))).unwrap();
            drop(sender);
            let put = PutFile { owner: None, name: "a.txt", claimed_type: Some("text/plain") };
            let record: FileRecord = files.put(put, receiver).await.unwrap();
            hashes.push(record.hash);
        }
        hashes.sort();
        db.with_writer(|conn| conn.execute("INSERT INTO _file_store (id, identity, at) VALUES (1, 'local-test', 0)", [])).unwrap().unwrap();
        let id: i64 = db
            .with_writer(|conn| conn.query_row("SELECT value FROM _meta WHERE key = 'database_id'", [], |row| row.get(0)))
            .unwrap()
            .unwrap();
        // The first backup of a deployment makes its backup owner id, as the server does.
        let owner = db.with_writer(|conn| ferrobase_data::ensure_backup_owner_id(conn).unwrap()).unwrap();
        Origin { dir, data, files, hashes, old_id: format!("{:016x}", id.cast_unsigned()), owner }
    }

    fn source<'a>(&'a self, parts: &'a BackupParts, db_only: bool) -> SetSource<'a> {
        let database = open_source(&database_file(&self.data.join("db"))).unwrap();
        SetSource {
            database,
            files: if db_only { None } else { Some(&self.files) },
            parts,
            kind: if db_only { Kind::PreMigration } else { Kind::Manual },
            at_ms: AT_MS,
            binary: "0.1.0-test",
            schema_version: Some("6"),
            key_check: None,
            owner: &self.owner,
        }
    }
}

enum Place {
    Local { root: PathBuf, target: LocalTarget },
    S3 { server: S3Server, clock: TestClock, key: Arc<BackupKey>, target: S3Target },
}

/// A written set on a local or an S3 target.
struct World {
    origin: Origin,
    place: Place,
    set: SetId,
}

fn s3_target(server: &S3Server, clock: &TestClock, key: &Arc<BackupKey>, work: &Path) -> S3Target {
    let config = S3Config::new(&server.endpoint(), REGION, BUCKET, PREFIX, true, ACCESS_KEY).unwrap();
    S3Target::new(config, Arc::new(FixedSecret), Arc::new(clock.clone()), key.clone(), work).unwrap()
}

impl World {
    async fn local(uploads: &[&[u8]], db_only: bool) -> World {
        let origin = Origin::new(uploads).await;
        let root = origin.dir.path().join("target");
        let target = LocalTarget::open(&root).unwrap();
        let parts = if db_only { BackupParts::default() } else { probe_parts() };
        let cancel = Arc::new(AtomicBool::new(false));
        let report = write_set(&target, origin.source(&parts, db_only), &cancel).await.unwrap();
        World { origin, place: Place::Local { root, target }, set: report.set }
    }

    async fn s3(uploads: &[&[u8]], db_only: bool) -> World {
        let origin = Origin::new(uploads).await;
        let clock = TestClock::at(AT_MS);
        let server = S3Server::start(Arc::new(clock.clone()), BUCKET, REGION, ACCESS_KEY, SECRET).await;
        let key = key(3);
        let target = s3_target(&server, &clock, &key, &origin.dir.path().join("work"));
        let parts = if db_only { BackupParts::default() } else { probe_parts() };
        let cancel = Arc::new(AtomicBool::new(false));
        let report = write_set(&target, origin.source(&parts, db_only), &cancel).await.unwrap();
        World { origin, place: Place::S3 { server, clock, key, target }, set: report.set }
    }

    /// One world of each target.
    async fn both(uploads: &[&[u8]]) -> Vec<World> {
        vec![World::local(uploads, false).await, World::s3(uploads, false).await]
    }

    fn is_s3(&self) -> bool {
        matches!(self.place, Place::S3 { .. })
    }

    fn target(&self) -> &dyn Target {
        match &self.place {
            Place::Local { target, .. } => target,
            Place::S3 { target, .. } => target,
        }
    }

    fn key(&self) -> Option<&BackupKey> {
        match &self.place {
            Place::Local { .. } => None,
            Place::S3 { key, .. } => Some(key),
        }
    }

    /// An empty data directory (0700) with the name `name` in the directory of the origin.
    fn fresh_data(&self, name: &str) -> PathBuf {
        let data = self.origin.dir.path().join(name);
        private_subdir(&data);
        data
    }

    async fn restore_with(
        &self,
        target: &dyn Target,
        key: Option<&BackupKey>,
        data: &Path,
        replace: bool,
    ) -> Result<RestoreReport, BackupError> {
        let parts = probe_parts();
        let args =
            RestoreArgs { target, set: self.set.clone(), data, replace, pre_migration: false, key, parts: &parts, at_ms: RESTORE_MS };
        guard(restore(args)).await
    }

    async fn restore_to(&self, data: &Path, replace: bool) -> Result<RestoreReport, BackupError> {
        self.restore_with(self.target(), self.key(), data, replace).await
    }

    async fn restore_hooked(&self, data: &Path, replace: bool, hooks: Option<Arc<dyn SwitchHooks>>) -> Result<RestoreReport, BackupError> {
        let parts = probe_parts();
        let args = RestoreArgs {
            target: self.target(),
            set: self.set.clone(),
            data,
            replace,
            pre_migration: false,
            key: self.key(),
            parts: &parts,
            at_ms: RESTORE_MS,
        };
        guard(restore_with_hooks(args, hooks)).await
    }

    fn set_path(&self, name: &str) -> PathBuf {
        match &self.place {
            Place::Local { root, .. } => root.join("sets").join(self.set.as_str()).join(name),
            Place::S3 { .. } => unreachable!("a set file of S3 is an object"),
        }
    }

    fn set_object(&self, name: &str) -> String {
        format!("{PREFIX}/sets/{}/{name}", self.set.as_str())
    }

    fn pool_path(&self, hash: &str) -> PathBuf {
        match &self.place {
            Place::Local { root, .. } => root.join("blobs/sha256").join(&hash[0..2]).join(&hash[2..4]).join(hash),
            Place::S3 { .. } => unreachable!("a pool blob of S3 is an object"),
        }
    }

    fn pool_object(&self, hash: &str) -> String {
        match &self.place {
            Place::S3 { key, .. } => {
                let name = key.pool_name(&raw_hash(hash));
                format!("{PREFIX}/blobs/sha256/{}/{}/{name}", &name[0..2], &name[2..4])
            }
            Place::Local { .. } => unreachable!("a local pool blob is a file"),
        }
    }

    /// Changes the last byte of a stored object: a second call changes it back.
    fn flip_stored(&self, name: &str, pool_hash: Option<&str>) {
        match &self.place {
            Place::Local { .. } => {
                let path = pool_hash.map_or_else(|| self.set_path(name), |hash| self.pool_path(hash));
                let mut bytes = std::fs::read(&path).unwrap();
                *bytes.last_mut().unwrap() ^= 1;
                std::fs::write(&path, bytes).unwrap();
            }
            Place::S3 { server, .. } => {
                let object = pool_hash.map_or_else(|| self.set_object(name), |hash| self.pool_object(hash));
                let mut bytes = server.object(&object).unwrap().to_vec();
                *bytes.last_mut().unwrap() ^= 1;
                server.insert(&object, Bytes::from(bytes));
            }
        }
    }

    /// The plain bytes of a set file.
    fn read_plain(&self, name: &str) -> Vec<u8> {
        match &self.place {
            Place::Local { .. } => std::fs::read(self.set_path(name)).unwrap(),
            Place::S3 { server, key, .. } => {
                let work = private_dir();
                let (sealed, plain) = (work.path().join("sealed"), work.path().join("plain"));
                std::fs::write(&sealed, server.object(&self.set_object(name)).unwrap()).unwrap();
                open_file(key, &format!("{}/{name}", self.set.as_str()), &sealed, &plain, 1 << 20).unwrap();
                std::fs::read(&plain).unwrap()
            }
        }
    }

    /// Replaces a set file (sealed again on S3).
    fn replace_plain(&self, name: &str, bytes: &[u8]) {
        match &self.place {
            Place::Local { .. } => std::fs::write(self.set_path(name), bytes).unwrap(),
            Place::S3 { server, key, .. } => {
                let work = private_dir();
                let (sealed, plain) = (work.path().join("sealed"), work.path().join("plain"));
                std::fs::write(&plain, bytes).unwrap();
                seal_file(key, &format!("{}/{name}", self.set.as_str()), &plain, &sealed).unwrap();
                server.insert(&self.set_object(name), Bytes::from(std::fs::read(&sealed).unwrap()));
            }
        }
    }

    /// Writes the seal of the stored manifest again, so that a changed manifest still matches its seal.
    fn reseal(&self) {
        match &self.place {
            Place::Local { .. } => {
                let stored = std::fs::read(self.set_path("manifest.json")).unwrap();
                std::fs::write(self.set_path("seal"), seal_text(&stored)).unwrap();
            }
            Place::S3 { server, .. } => {
                let stored = server.object(&self.set_object("manifest.json")).unwrap();
                server.insert(&self.set_object("seal"), Bytes::from(seal_text(&stored)));
            }
        }
    }

    /// The number of requests (S3) or a stamp of the files (local) that a read-only restore must not change.
    fn target_stamp(&self) -> Vec<String> {
        match &self.place {
            Place::Local { root, .. } => files_below(root)
                .into_iter()
                .map(|path| {
                    let meta = std::fs::symlink_metadata(&path).unwrap();
                    format!("{} {} {:?}", path.display(), meta.len(), meta.modified().unwrap())
                })
                .collect(),
            Place::S3 { server, .. } => {
                let mut stamp = server.keys();
                stamp.push(format!("PUT {} DELETE {} POST {}", server.count("PUT"), server.count("DELETE"), server.count("POST")));
                stamp
            }
        }
    }
}

/// Each file or link below `root`, absolute, sorted.
fn files_below(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if std::fs::symlink_metadata(&path).unwrap().is_dir() {
                stack.push(path);
            } else {
                out.push(path);
            }
        }
    }
    out.sort();
    out
}

/// Each file of `data` that is not below `restore/` or `files/`, relative.
fn files_outside(data: &Path) -> Vec<String> {
    files_below(data)
        .into_iter()
        .map(|path| path.strip_prefix(data).unwrap().to_string_lossy().into_owned())
        .filter(|relative| !relative.starts_with("restore/") && !relative.starts_with("files/"))
        .collect()
}

fn count_files(data: &Path, hash: &str) -> Option<Vec<u8>> {
    std::fs::read(data.join("files/sha256").join(&hash[0..2]).join(&hash[2..4]).join(hash)).ok()
}

fn open_restored(data: &Path) -> rusqlite::Connection {
    ferrobase_data::connection::open_unchanged(&data.join("db/data.sqlite"), false).unwrap()
}

fn assert_no_secret(what: &str, error: &BackupError) {
    for text in [error.to_string(), format!("{error:?}")] {
        for forbidden in [SECRET, key_text(3).as_str(), key_text(4).as_str(), ACCESS_KEY, "X-Amz-"] {
            assert!(!text.contains(forbidden), "{what} holds {forbidden}: {text}");
        }
    }
}

/// R1: the restore gives the database, the blobs and the parts, and a new database id.
#[tokio::test]
async fn a_restore_gives_the_data_and_a_new_id() {
    for world in World::both(&UPLOADS).await {
        let data = world.fresh_data("restored");
        let stamp = world.target_stamp();
        let report = world.restore_to(&data, false).await.unwrap();
        assert_eq!(world.target_stamp(), stamp, "the restore changed the target (s3: {})", world.is_s3());

        assert_eq!(report.set, world.set);
        assert_eq!(report.kind, Kind::Manual);
        assert_eq!(report.old_database_id, world.origin.old_id);
        assert_ne!(report.new_database_id, report.old_database_id);
        assert_eq!((report.blobs, report.blobs_restored, report.blobs_present), (3, 3, 0));
        assert_eq!(report.replaced, None);

        let conn = open_restored(&data);
        let rows: i64 = conn.query_row("SELECT count(*) FROM _files", [], |row| row.get(0)).unwrap();
        assert_eq!(rows, 3);
        let id: i64 = conn.query_row("SELECT value FROM _meta WHERE key = 'database_id'", [], |row| row.get(0)).unwrap();
        assert_eq!(format!("{:016x}", id.cast_unsigned()), report.new_database_id);
        let stores: i64 = conn.query_row("SELECT count(*) FROM _file_store", [], |row| row.get(0)).unwrap();
        assert_eq!(stores, 0, "_file_store keeps no row");
        let mode: String = conn.query_row("PRAGMA journal_mode", [], |row| row.get(0)).unwrap();
        assert_eq!(mode, "delete");
        // Ruling 1 of the final review: the restored deployment has a new backup owner id, so the old target refuses it.
        let restored_owner = ferrobase_data::backup_owner_id_of(&conn).unwrap().expect("the restored database has a backup owner id");
        assert_ne!(restored_owner, world.origin.owner);
        drop(conn);
        let refused = guard(claim_owner(world.target(), &restored_owner)).await.unwrap_err();
        assert!(matches!(refused, BackupError::OtherOwner), "{refused:?}");
        assert_eq!(world.target_stamp(), stamp, "the refused claim changed the target (s3: {})", world.is_s3());

        assert_eq!(world.origin.hashes.len(), 3);
        for (hash, bytes) in world.origin.hashes.iter().zip(sorted_uploads()) {
            assert_eq!(count_files(&data, hash).as_deref(), Some(bytes.as_slice()), "blob {hash}");
        }
        assert_eq!(std::fs::read(data.join("probe/store.bin")).unwrap(), b"probe-bytes");
        assert!(!data.join("restore").exists(), "the staging directory is gone");
        assert!(!data.join("replaced").exists());
        let mut outside = files_outside(&data);
        outside.sort();
        assert_eq!(outside, vec!["db/data.sqlite".to_string(), "probe/store.bin".to_string()]);
    }
}

/// The uploads in the order of their hashes.
fn sorted_uploads() -> Vec<Vec<u8>> {
    let mut pairs: Vec<(String, Vec<u8>)> = UPLOADS.iter().map(|bytes| (sha_hex(bytes), bytes.to_vec())).collect();
    pairs.sort();
    pairs.into_iter().map(|(_, bytes)| bytes).collect()
}

/// R2: one changed byte of any object of the set stops the restore before anything moves.
#[tokio::test]
async fn a_changed_byte_fails_before_anything_moves() {
    for world in World::both(&UPLOADS).await {
        let s3 = world.is_s3();
        let secret = world.origin.dir.path().join("sentinel");
        std::fs::write(&secret, b"keep").unwrap();
        let hash = world.origin.hashes[1].clone();
        let cases: Vec<(&str, Option<&str>)> = vec![
            ("db.sqlite", None),
            ("blobs.txt", None),
            ("parts/probe", None),
            ("manifest.json", None),
            ("seal", None),
            ("pool", Some(hash.as_str())),
        ];
        for (index, (name, pool)) in cases.iter().enumerate() {
            world.flip_stored(name, *pool);
            let data = world.fresh_data(&format!("data-{index}"));
            let error = world.restore_to(&data, false).await.expect_err(name);
            let expected = if pool.is_some() && !s3 {
                matches!(error, BackupError::BlobCorrupt { .. })
            } else {
                matches!(error, BackupError::Tampered)
            };
            assert!(expected, "{name} (s3: {s3}): {error:?}");
            assert_no_secret(name, &error);
            assert!(!data.join("db").exists(), "{name}: a database was put in place");
            assert_eq!(files_outside(&data), Vec::<String>::new(), "{name}: a file was made outside restore/ and files/");
            assert!(count_files(&data, &hash).is_none(), "{name}: the changed blob is in the store");
            world.flip_stored(name, *pool);
        }
        // The twin: the set, as it was, restores.
        let data = world.fresh_data("data-twin");
        let report = world.restore_to(&data, false).await.unwrap();
        assert_eq!(report.blobs_restored, 3);
        assert_eq!(std::fs::read(&secret).unwrap(), b"keep");
    }
}

/// R3: another backup key stops at the check value, with no plain byte on disk.
#[tokio::test]
async fn another_key_fails() {
    let world = World::s3(&UPLOADS, false).await;
    let Place::S3 { server, clock, .. } = &world.place else { unreachable!() };
    let other = key(4);
    let other_target = s3_target(server, clock, &other, &world.origin.dir.path().join("other-work"));
    let data = world.fresh_data("data-r3");
    let error = world.restore_with(&other_target, Some(&other), &data, false).await.unwrap_err();
    assert!(matches!(error, BackupError::WrongKey), "{error:?}");
    assert_no_secret("the wrong key", &error);
    assert!(!data.join("db").exists());
    assert_eq!(files_outside(&data), Vec::<String>::new());
    assert!(files_below(&data).is_empty(), "the staging directory holds no file: {:?}", files_below(&data));
    // No key at all.
    let error = world.restore_with(world.target(), None, &data, false).await.unwrap_err();
    assert!(matches!(error, BackupError::NoKey), "{error:?}");
    // The twin: the right key restores.
    world.restore_to(&data, false).await.unwrap();
}

/// R4: an existing database moves aside only with `replace`, and nothing is deleted.
#[tokio::test]
async fn an_existing_database_needs_replace() {
    for world in World::both(&UPLOADS).await {
        let data = world.fresh_data("data-r4");
        private_subdir(&data.join("db"));
        let old = ferrobase_data::connection::open(data.join("db/data.sqlite")).unwrap();
        old.execute_batch("CREATE TABLE marker (v TEXT); INSERT INTO marker VALUES ('mk-r4')").unwrap();
        drop(old);
        std::fs::write(data.join("db/logs.sqlite"), b"logs").unwrap();
        std::fs::write(data.join("secret.key"), [9_u8; 32]).unwrap();
        let before = files_below(&data);

        let requests = match &world.place {
            Place::S3 { server, .. } => Some(server.seen().len()),
            Place::Local { .. } => None,
        };
        let error = world.restore_to(&data, false).await.unwrap_err();
        assert!(matches!(error, BackupError::Exists), "{error:?}");
        assert_eq!(files_below(&data), before, "a refused restore changed the data directory");
        if let (Place::S3 { server, .. }, Some(requests)) = (&world.place, requests) {
            assert_eq!(server.seen().len(), requests, "the refusal made a request");
        }

        let report = world.restore_to(&data, true).await.unwrap();
        let replaced = report.replaced.clone().expect("the old database went to replaced/");
        assert_eq!(replaced.parent().unwrap(), data.join("replaced"));
        let name = replaced.file_name().unwrap().to_str().unwrap().to_string();
        assert!(name.len() == 16 && name.ends_with('Z') && name.as_bytes()[8] == b'T', "{name}");
        let marker: String = ferrobase_data::connection::open(replaced.join("db/data.sqlite"))
            .unwrap()
            .query_row("SELECT v FROM marker", [], |row| row.get(0))
            .unwrap();
        assert_eq!(marker, "mk-r4");
        assert_eq!(std::fs::read(replaced.join("db/logs.sqlite")).unwrap(), b"logs");
        assert_eq!(std::fs::read(data.join("secret.key")).unwrap(), [9_u8; 32]);
        let rows: i64 = open_restored(&data).query_row("SELECT count(*) FROM _files", [], |row| row.get(0)).unwrap();
        assert_eq!(rows, 3);
        assert!(!data.join("db/logs.sqlite").exists());

        // A second restore of the same second keeps the first `replaced` directory and uses `-2`.
        let again = world.restore_to(&data, true).await.unwrap();
        let second = again.replaced.expect("the database of the first restore went aside");
        assert_eq!(second, data.join("replaced").join(format!("{name}-2")));
        assert!(replaced.join("db/data.sqlite").exists());
        assert!(second.join("db/data.sqlite").exists());
        assert_eq!(again.old_database_id, world.origin.old_id);
    }
}

fn manifest_of(world: &World) -> Manifest {
    Manifest::parse(&world.read_plain("manifest.json")).unwrap()
}

/// R5: no path comes from a manifest or a list.
#[tokio::test]
async fn a_bad_name_never_becomes_a_path() {
    for world in World::both(&UPLOADS).await {
        let data = world.fresh_data("data-r5");
        std::fs::write(data.join("secret.key"), b"unchanged").unwrap();
        let original = world.read_plain("manifest.json");

        let evil = String::from_utf8(original.clone()).unwrap().replace("parts/probe", "parts/../../secret.key");
        assert!(evil.contains("../../secret.key"));
        world.replace_plain("manifest.json", evil.as_bytes());
        world.reseal();
        let error = world.restore_to(&data, true).await.unwrap_err();
        assert!(matches!(error, BackupError::BadManifest), "{error:?}");
        assert_eq!(std::fs::read(data.join("secret.key")).unwrap(), b"unchanged");
        assert_eq!(files_outside(&data), vec!["secret.key".to_string()]);

        // A line of blobs.txt that is a path of 64 bytes, with a matching hash in the manifest.
        world.replace_plain("manifest.json", &original);
        world.reseal();
        let list = format!("{:/<64}\n", "../../../etc/passwd");
        assert_eq!(list.len(), 65);
        let mut manifest = manifest_of(&world);
        let entry = manifest.parts.iter_mut().find(|part| part.name == "blobs.txt").unwrap();
        (entry.bytes, entry.sha256, entry.count) = (list.len() as u64, sha_hex(list.as_bytes()), Some(1));
        world.replace_plain("blobs.txt", list.as_bytes());
        world.replace_plain("manifest.json", &manifest.to_bytes());
        world.reseal();
        let error = world.restore_to(&data, true).await.unwrap_err();
        assert!(matches!(error, BackupError::BadManifest), "{error:?}");
        assert_eq!(files_outside(&data), vec!["secret.key".to_string()]);
        assert!(!data.join("files/sha256").read_dir().is_ok_and(|mut entries| entries.next().is_some()));

        // A list that is not in order, and a count that is not the count of the lines.
        let hashes = &world.origin.hashes;
        for (list, count) in [(format!("{}\n{}\n", hashes[1], hashes[0]), 2), (format!("{}\n{}\n", hashes[0], hashes[1]), 3)] {
            let mut manifest = manifest_of(&world);
            let entry = manifest.parts.iter_mut().find(|part| part.name == "blobs.txt").unwrap();
            (entry.bytes, entry.sha256, entry.count) = (list.len() as u64, sha_hex(list.as_bytes()), Some(count));
            world.replace_plain("blobs.txt", list.as_bytes());
            world.replace_plain("manifest.json", &manifest.to_bytes());
            world.reseal();
            let error = world.restore_to(&data, true).await.unwrap_err();
            assert!(matches!(error, BackupError::BadManifest), "{error:?}");
            assert_eq!(files_outside(&data), vec!["secret.key".to_string()]);
        }
    }
}

/// R6: a cut restore resumes from its staging directory and its checked blobs.
#[tokio::test]
async fn a_cut_restore_resumes() {
    // Local: the second blob cannot be read.
    let world = World::local(&UPLOADS, false).await;
    let second = world.pool_path(&world.origin.hashes[1]);
    std::fs::set_permissions(&second, std::fs::Permissions::from_mode(0o000)).unwrap();
    let data = world.fresh_data("data-r6");
    let error = world.restore_to(&data, false).await.unwrap_err();
    assert!(matches!(error, BackupError::Io(_)), "{error:?}");
    assert!(!data.join("db").exists());
    let staging = data.join("restore").join(world.set.as_str());
    for name in ["db.sqlite", "blobs.txt", "part-probe"] {
        assert!(staging.join(name).is_file(), "{name} stays for the next run");
    }
    assert!(count_files(&data, &world.origin.hashes[0]).is_some(), "the first blob is kept");
    assert!(count_files(&data, &world.origin.hashes[1]).is_none());

    // The next run: a staged file that changed is fetched again, a hot journal of the staged database is not used.
    let staged_part = staging.join("part-probe");
    let mut bytes = std::fs::read(&staged_part).unwrap();
    bytes[0] ^= 1;
    std::fs::write(&staged_part, bytes).unwrap();
    std::fs::write(staging.join("db.sqlite-journal"), b"stale journal").unwrap();
    std::fs::set_permissions(&second, std::fs::Permissions::from_mode(0o600)).unwrap();
    let report = world.restore_to(&data, false).await.unwrap();
    assert_eq!((report.blobs, report.blobs_restored, report.blobs_present), (3, 2, 1));
    assert_eq!(std::fs::read(data.join("probe/store.bin")).unwrap(), b"probe-bytes");
    let rows: i64 = open_restored(&data).query_row("SELECT count(*) FROM _files", [], |row| row.get(0)).unwrap();
    assert_eq!(rows, 3);
    assert!(!data.join("restore").exists());
    assert!(!data.join("db/data.sqlite-journal").exists());
}

/// R6, S3: the second blob is not there for the first run. The second run gets no staged file again.
#[tokio::test]
async fn a_cut_s3_restore_resumes_without_a_new_download() {
    let world = World::s3(&UPLOADS, false).await;
    let Place::S3 { server, .. } = &world.place else { unreachable!() };
    let data = world.fresh_data("data-r6-s3");
    // The GETs of a restore: the seal, the manifest, `db.sqlite`, `blobs.txt`, the part, and then a blob each. The set
    // GETs and the first blob pass; the second blob answers 500.
    let holds: Vec<_> = (0..7).map(|_| server.hold("GET")).collect();
    let restoring = world.restore_to(&data, false);
    tokio::pin!(restoring);
    for (index, hold) in holds.into_iter().enumerate() {
        tokio::select! {
            () = guard(hold.reached()) => {}
            ended = &mut restoring => panic!("the restore ended before its GET {index}: {ended:?}"),
        }
        if index == 6 {
            server.fail_next("GET", 500, 1, "mk-r6");
        }
        hold.release();
    }
    let error = guard(&mut restoring).await.unwrap_err();
    assert!(matches!(error, BackupError::S3 { code: "status", status: Some(500) }), "{error:?}");
    assert_no_secret("the cut restore", &error);
    assert!(!data.join("db").exists());
    assert!(count_files(&data, &world.origin.hashes[0]).is_some(), "the first blob is kept");

    let gets = server.count("GET");
    let report = world.restore_to(&data, false).await.unwrap();
    assert_eq!((report.blobs_restored, report.blobs_present), (2, 1));
    // The seal, the manifest and two blobs: no staged file is read again.
    assert_eq!(server.count("GET") - gets, 4);
}

/// R7: a blob that the pool lost stops the restore.
#[tokio::test]
async fn a_missing_blob() {
    for world in World::both(&UPLOADS).await {
        let name = world.target().pool_name_of(&world.origin.hashes[2]).unwrap();
        world.target().pool_delete(&name).await.unwrap();
        let data = world.fresh_data("data-r7");
        let error = world.restore_to(&data, false).await.unwrap_err();
        assert!(matches!(&error, BackupError::BlobMissing { hash12 } if *hash12 == world.origin.hashes[2][..12]), "{error:?}");
        assert!(!data.join("db").exists());
        assert_eq!(files_outside(&data), Vec::<String>::new());
    }
}

/// R8: a database-only set restores the database and adds no blob.
#[tokio::test]
async fn a_db_only_set() {
    for world in [World::local(&UPLOADS, true).await, World::s3(&UPLOADS, true).await] {
        let data = world.fresh_data("data-r8");
        let report = world.restore_to(&data, false).await.unwrap();
        assert_eq!((report.kind, report.blobs, report.blobs_restored, report.blobs_present), (Kind::PreMigration, 0, 0, 0));
        let rows: i64 = open_restored(&data).query_row("SELECT count(*) FROM _files", [], |row| row.get(0)).unwrap();
        assert_eq!(rows, 3, "the rows are in the database, and the blobs are not in the set");
        assert!(files_below(&data.join("files")).is_empty(), "no blob was added");
        assert!(!data.join("probe").exists());
    }
}

/// A link in the data directory or in the staging directory is never followed.
#[tokio::test]
async fn links_are_not_followed() {
    let world = World::local(&UPLOADS, false).await;
    let elsewhere = world.origin.dir.path().join("elsewhere");
    private_subdir(&elsewhere);

    for (case, make_link) in [("restore", "restore"), ("files", "files"), ("db", "db")] {
        let data = world.fresh_data(&format!("data-links-{case}"));
        std::os::unix::fs::symlink(&elsewhere, data.join(make_link)).unwrap();
        let error = world.restore_to(&data, true).await.unwrap_err();
        assert!(matches!(error, BackupError::UnsafeData { .. }), "{case}: {error:?}");
        assert!(files_below(&elsewhere).is_empty(), "{case}: a file was made behind the link");
        assert!(!data.join("db").join("data.sqlite").exists());
    }

    // A linked staging directory for the set.
    let data = world.fresh_data("data-links-staging");
    private_subdir(&data.join("restore"));
    std::os::unix::fs::symlink(&elsewhere, data.join("restore").join(world.set.as_str())).unwrap();
    let error = world.restore_to(&data, false).await.unwrap_err();
    assert!(matches!(error, BackupError::UnsafeData { .. }), "{error:?}");
    assert!(files_below(&elsewhere).is_empty());

    // A linked directory below `files/`.
    let data = world.fresh_data("data-links-pool");
    private_subdir(&data.join("files"));
    let hash = &world.origin.hashes[0];
    private_subdir(&data.join("files/sha256"));
    std::os::unix::fs::symlink(&elsewhere, data.join("files/sha256").join(&hash[0..2])).unwrap();
    let error = world.restore_to(&data, false).await.unwrap_err();
    assert!(matches!(error, BackupError::UnsafeData { .. }), "{error:?}");
    assert!(files_below(&elsewhere).is_empty());

    // A staged file that is a link: the link goes, the file behind it stays, and the restore works.
    let data = world.fresh_data("data-links-file");
    let staging = data.join("restore").join(world.set.as_str());
    private_subdir(&data.join("restore"));
    private_subdir(&staging);
    let victim = elsewhere.join("victim");
    std::fs::write(&victim, b"victim").unwrap();
    std::os::unix::fs::symlink(&victim, staging.join("db.sqlite")).unwrap();
    world.restore_to(&data, false).await.unwrap();
    assert_eq!(std::fs::read(&victim).unwrap(), b"victim");
    assert!(data.join("db/data.sqlite").is_file());
}

struct NoPause;

impl Pacer for NoPause {
    fn busy_wait(&self) {}
}

/// A hook that gives one fault at one step.
struct FaultAt(u32, SwitchFault);

impl SwitchHooks for FaultAt {
    fn after_step(&self, step: u32) -> Option<SwitchFault> {
        (step == self.0).then_some(self.1)
    }
}

fn fault_at(step: u32, fault: SwitchFault) -> Option<Arc<dyn SwitchHooks>> {
    Some(Arc::new(FaultAt(step, fault)))
}

/// A data directory with an old deployment: a database with a marker row, a log, an old part file, and an old backup
/// target with an owner record.
fn old_deployment(world: &World, name: &str) -> PathBuf {
    let data = world.fresh_data(name);
    private_subdir(&data.join("db"));
    let old = ferrobase_data::connection::open(data.join("db/data.sqlite")).unwrap();
    old.execute_batch("CREATE TABLE marker (v TEXT); INSERT INTO marker VALUES ('mk-old')").unwrap();
    drop(old);
    std::fs::write(data.join("db/logs.sqlite"), b"logs").unwrap();
    private_subdir(&data.join("probe"));
    std::fs::write(data.join("probe/store.bin"), b"old-part").unwrap();
    private_subdir(&data.join("backups/pre-migration"));
    std::fs::write(data.join("backups/pre-migration/owner"), FOREIGN.as_bytes()).unwrap();
    std::fs::write(data.join("secret.key"), [9_u8; 32]).unwrap();
    data
}

/// Each file of `data` that is not below `restore/` or `files/`, with its bytes.
fn state_of(data: &Path) -> Vec<(String, Vec<u8>)> {
    let bytes_of = |path: &Path| match std::fs::read_link(path) {
        Ok(target) => target.to_string_lossy().into_owned().into_bytes(),
        Err(_) => std::fs::read(path).unwrap(),
    };
    files_outside(data).into_iter().map(|relative| (bytes_of(&data.join(&relative)), relative)).map(|(bytes, name)| (name, bytes)).collect()
}

/// C1: a link in a part's directory stops the restore before the first rename, and nothing outside the data directory
/// moves.
#[tokio::test]
async fn a_linked_part_directory_stops_the_switch_before_any_rename() {
    let world = World::local(&UPLOADS, false).await;
    let data = old_deployment(&world, "data-c1");
    let outside = world.origin.dir.path().join("outside");
    private_subdir(&outside);
    std::fs::write(outside.join("store.bin"), b"outside").unwrap();
    std::fs::remove_dir_all(data.join("probe")).unwrap();
    std::os::unix::fs::symlink(&outside, data.join("probe")).unwrap();
    let before = state_of(&data);

    let error = world.restore_to(&data, true).await.unwrap_err();
    assert!(matches!(error, BackupError::UnsafeData { .. }), "{error:?}");
    assert_eq!(std::fs::read(outside.join("store.bin")).unwrap(), b"outside");
    assert_eq!(files_below(&outside).len(), 1);
    assert!(data.join("db/data.sqlite").is_file(), "the old database is in place");
    assert!(!data.join("replaced").exists(), "nothing moved");
    assert!(!data.join(SWITCH_MARKER).exists());
    assert_eq!(state_of(&data), before);
}

/// C1: an error after any rename of the switch puts the old state back.
#[tokio::test]
async fn an_error_in_the_switch_rolls_back() {
    let world = World::local(&UPLOADS, false).await;
    // The renames: the old `db/`, `backups/`, the old part file, the new part file, the new `db/`.
    // `SyncFail`: the rename is done and the sync of its directories fails (N1): that rename must go back too.
    for fault in [SwitchFault::Fail, SwitchFault::SyncFail] {
        for step in 1..=5 {
            let data = old_deployment(&world, &format!("data-rollback-{fault:?}-{step}"));
            let before = state_of(&data);
            let error = world.restore_hooked(&data, true, fault_at(step, fault)).await.unwrap_err();
            assert!(matches!(error, BackupError::Io(_)), "{fault:?} step {step}: {error:?}");
            assert_eq!(state_of(&data), before, "{fault:?} step {step}: the old state is not back");
            assert!(!data.join(SWITCH_MARKER).exists(), "{fault:?} step {step}: the marker stays after a roll back");
            let marker: String = open_restored(&data).query_row("SELECT v FROM marker", [], |row| row.get(0)).unwrap();
            assert_eq!(marker, "mk-old");
        }
    }
    // The twin: with no fault the same data directory is switched.
    let data = old_deployment(&world, "data-rollback-twin");
    let report = world.restore_hooked(&data, true, None).await.unwrap();
    assert!(report.backups_moved);
    assert_eq!(std::fs::read(data.join("probe/store.bin")).unwrap(), b"probe-bytes");
}

/// C2: a cut switch leaves a marker, and a rerun finishes the switch and removes it.
#[tokio::test]
async fn a_cut_switch_leaves_a_marker_and_a_rerun_finishes_it() {
    let world = World::local(&UPLOADS, false).await;
    let data = old_deployment(&world, "data-c2");
    let error = world.restore_hooked(&data, true, fault_at(1, SwitchFault::Crash)).await.unwrap_err();
    assert!(matches!(error, BackupError::Io(_)), "{error:?}");
    let marker = data.join(SWITCH_MARKER);
    let meta = std::fs::symlink_metadata(&marker).expect("the marker stays");
    assert_eq!(meta.permissions().mode() & 0o777, 0o600);
    assert_eq!(
        std::fs::read_to_string(&marker).unwrap(),
        format!("{}\nreplace=true\nfrom=target\naside={RESTORE_STAMP}\n", world.set.as_str())
    );
    assert!(!data.join("db").exists(), "the crash left no database: the marker is what stops a start");

    let report = world.restore_to(&data, true).await.unwrap();
    assert!(!marker.exists(), "the rerun removes the marker");
    assert!(!data.join("restore").exists());
    let rows: i64 = open_restored(&data).query_row("SELECT count(*) FROM _files", [], |row| row.get(0)).unwrap();
    assert_eq!(rows, 3);
    assert_eq!(report.blobs, 3);
    assert_eq!(std::fs::read(data.join("probe/store.bin")).unwrap(), b"probe-bytes");
}

/// C2, at each step: a rerun of a cut switch finishes it, also when every rename is done and only the marker is left.
#[tokio::test]
async fn a_rerun_finishes_a_switch_cut_at_each_step() {
    let world = World::local(&UPLOADS, false).await;
    for step in 1..=5 {
        let data = old_deployment(&world, &format!("data-c2-step-{step}"));
        world.restore_hooked(&data, true, fault_at(step, SwitchFault::Crash)).await.unwrap_err();
        assert!(data.join(SWITCH_MARKER).exists(), "step {step}");
        let report = world.restore_to(&data, true).await.unwrap();
        assert!(!data.join(SWITCH_MARKER).exists(), "step {step}: the rerun removes the marker");
        assert!(!data.join("restore").exists(), "step {step}");
        assert_eq!(std::fs::read(data.join("probe/store.bin")).unwrap(), b"probe-bytes", "step {step}");
        assert_eq!(report.old_database_id, world.origin.old_id, "step {step}");
        let rows: i64 = open_restored(&data).query_row("SELECT count(*) FROM _files", [], |row| row.get(0)).unwrap();
        assert_eq!(rows, 3, "step {step}");
        assert!(!data.join("backups").exists(), "step {step}: the old backups went aside");
    }
}

/// Ruling 5 of the final review: a rerun of a cut `--replace` restore (at a later time) moves the rest of the old files
/// into the `replaced/` directory of the first run, and reports that directory, where the old database is.
#[tokio::test]
async fn a_rerun_reports_the_replaced_directory_of_the_first_run() {
    let world = World::local(&UPLOADS, false).await;
    let data = old_deployment(&world, "data-r5");
    // Step 1 moved the old `db/` into `replaced/<first>/db`; `backups/` and the old part are still in place.
    world.restore_hooked(&data, true, fault_at(1, SwitchFault::Crash)).await.unwrap_err();
    let first = data.join("replaced").join(RESTORE_STAMP);
    assert!(first.join("db/data.sqlite").is_file());

    let parts = probe_parts();
    let later = RestoreArgs {
        target: world.target(),
        set: world.set.clone(),
        data: &data,
        replace: true,
        pre_migration: false,
        key: None,
        parts: &parts,
        at_ms: RESTORE_MS + 3_600_000,
    };
    let report = guard(restore(later)).await.unwrap();
    assert_eq!(report.replaced.as_deref(), Some(first.as_path()), "the rerun names the directory of the first run");
    assert!(report.backups_moved);
    let marker: String = open_restored(&first).query_row("SELECT v FROM marker", [], |row| row.get(0)).unwrap();
    assert_eq!(marker, "mk-old", "the old database is where the report says");
    assert!(first.join("backups/pre-migration/owner").is_file(), "the old backups went to the same directory");
    assert_eq!(std::fs::read(first.join("probe/store.bin")).unwrap(), b"old-part");
    let asides: Vec<_> = std::fs::read_dir(data.join("replaced")).unwrap().map(|entry| entry.unwrap().file_name()).collect();
    assert_eq!(asides, vec![std::ffi::OsString::from(RESTORE_STAMP)], "one replaced directory");
}

/// N3: a rerun of a cut restore must give the same set and the same `--replace` flag; else it refuses, names the set of
/// the marker, and changes nothing (a rerun with no `--replace` would leave the old `backups/` in place).
#[tokio::test]
async fn a_rerun_must_match_the_cut_restore() {
    let world = World::local(&UPLOADS, false).await;
    let data = old_deployment(&world, "data-n3");
    world.restore_hooked(&data, true, fault_at(1, SwitchFault::Crash)).await.unwrap_err();
    let before = state_of(&data);

    let error = world.restore_to(&data, false).await.unwrap_err();
    match &error {
        BackupError::CutRestore { set, replace, pre_migration } => {
            assert_eq!((set.as_str(), *replace, *pre_migration), (world.set.as_str(), true, false));
        }
        other => panic!("another flag: {other:?}"),
    }
    assert!(error.to_string().contains(world.set.as_str()) && error.to_string().contains("--replace"), "{error}");

    // Another set: a second origin makes a second set id.
    let other = World::local(&UPLOADS, false).await;
    assert_ne!(other.set.as_str(), world.set.as_str());
    let error = other.restore_to(&data, true).await.unwrap_err();
    assert!(matches!(&error, BackupError::CutRestore { set, .. } if set == world.set.as_str()), "{error:?}");
    assert_eq!(state_of(&data), before, "a refused rerun changed the data directory");
    assert!(data.join(SWITCH_MARKER).exists());

    // The same set and the same flag finish it.
    world.restore_to(&data, true).await.unwrap();
    assert!(!data.join(SWITCH_MARKER).exists());
    assert!(!data.join("backups").exists(), "the old backups went aside");
}

fn restore_args<'a>(target: &'a dyn Target, set: &SetId, data: &'a Path, parts: &'a BackupParts, pre_migration: bool) -> RestoreArgs<'a> {
    RestoreArgs { target, set: set.clone(), data, replace: true, pre_migration, key: None, parts, at_ms: RESTORE_MS }
}

/// A cut restore of a source that lies inside `<data>/backups` (`--from pre-migration`): step 2 of the switch moves the
/// source aside. The rerun finishes from the staged copy, with no read of the target (here an empty read-only view of the
/// place where the source was), and removes the marker.
#[tokio::test]
async fn a_cut_restore_from_inside_backups_finishes_from_its_stage() {
    let origin = Origin::new(&UPLOADS).await;
    let data = origin.dir.path().join("data-pre");
    private_subdir(&data.join("db"));
    let old = ferrobase_data::connection::open(data.join("db/data.sqlite")).unwrap();
    old.execute_batch("CREATE TABLE marker (v TEXT); INSERT INTO marker VALUES ('mk-old')").unwrap();
    drop(old);
    private_subdir(&data.join("probe"));
    std::fs::write(data.join("probe/store.bin"), b"old-part").unwrap();
    let root = data.join("backups/pre-migration");
    private_subdir(&data.join("backups"));
    private_subdir(&root);
    let target = LocalTarget::open(&root).unwrap();
    let parts = probe_parts();
    let cancel = Arc::new(AtomicBool::new(false));
    let report = write_set(&target, origin.source(&parts, false), &cancel).await.unwrap();
    let world = World { origin, place: Place::Local { root: root.clone(), target }, set: report.set };

    let args = |target, pre_migration| restore_args(target, &world.set, &data, &parts, pre_migration);
    guard(restore_with_hooks(args(world.target(), true), fault_at(2, SwitchFault::Crash))).await.unwrap_err();
    assert!(data.join(SWITCH_MARKER).exists());
    assert!(!root.exists(), "step 2 moved the source aside");

    let view = LocalTarget::open_read_only(&root).unwrap();
    // The twin: the marker has the flag of the first run, and a rerun without it is refused with the text that has it.
    let error = guard(restore(args(&view, false))).await.unwrap_err();
    assert!(matches!(&error, BackupError::CutRestore { pre_migration: true, .. }), "{error:?}");
    assert!(error.to_string().contains("--from pre-migration"), "{error}");
    guard(restore(args(&view, true))).await.unwrap();
    assert!(!data.join(SWITCH_MARKER).exists(), "the rerun removes the marker");
    assert!(!data.join("restore").exists());
    let rows: i64 = open_restored(&data).query_row("SELECT count(*) FROM _files", [], |row| row.get(0)).unwrap();
    assert_eq!(rows, 3);
    assert_eq!(std::fs::read(data.join("probe/store.bin")).unwrap(), b"probe-bytes");
}

/// N4: the error for a place that is a link or on another device names the place.
#[tokio::test]
async fn an_unsafe_place_is_named() {
    let world = World::local(&UPLOADS, false).await;
    let data = old_deployment(&world, "data-n4");
    let outside = world.origin.dir.path().join("outside-backups");
    private_subdir(&outside);
    std::fs::remove_dir_all(data.join("backups")).unwrap();
    std::os::unix::fs::symlink(&outside, data.join("backups")).unwrap();
    let error = world.restore_to(&data, true).await.unwrap_err();
    match &error {
        BackupError::UnsafeData { place } => assert!(place.ends_with("backups"), "{place}"),
        other => panic!("another error: {other:?}"),
    }
    assert!(error.to_string().contains("backups"), "{error}");
}

/// I1: a `--replace` restore moves the old backups aside, so the next pre-migration set claims a fresh owner.
#[tokio::test]
async fn the_old_backups_go_aside_and_the_next_pre_migration_set_writes() {
    let world = World::local(&UPLOADS, false).await;
    let data = world.fresh_data("data-i1");
    private_subdir(&data.join("db"));
    let old = ferrobase_data::connection::open(data.join("db/data.sqlite")).unwrap();
    old.execute_batch("CREATE TABLE marker (v TEXT)").unwrap();
    drop(old);
    let pre_migration = data.join("backups/pre-migration");
    {
        let target = LocalTarget::open(&pre_migration).unwrap();
        claim_owner(&target, FOREIGN).await.unwrap();
    }
    let report = world.restore_to(&data, true).await.unwrap();
    assert!(report.backups_moved);
    let replaced = report.replaced.unwrap();
    assert!(replaced.join("backups/pre-migration/owner").is_file(), "the old owner record is kept");
    assert!(!data.join("backups").exists());

    let target = LocalTarget::open(&pre_migration).unwrap();
    let source = open_source(&data.join("db/data.sqlite")).unwrap();
    let owner = ferrobase_data::backup_owner_id_of(&source).unwrap().expect("the restored database has a backup owner id");
    let cancel = AtomicBool::new(false);
    target.write_db_only_set_blocking(&source, &owner, AT_MS, Kind::PreMigration, "0.1.0-test", &cancel, &NoPause).unwrap();
}

/// Ruling 3 of the final review: a restore WITHOUT `--replace` (no database in the data directory) also moves an old
/// `backups/` aside, so its owner records do not refuse the restored deployment.
#[tokio::test]
async fn the_old_backups_go_aside_without_replace() {
    let world = World::local(&UPLOADS, false).await;
    let data = world.fresh_data("data-i1-no-replace");
    let pre_migration = data.join("backups/pre-migration");
    {
        let target = LocalTarget::open(&pre_migration).unwrap();
        claim_owner(&target, FOREIGN).await.unwrap();
    }
    let report = world.restore_to(&data, false).await.unwrap();
    assert!(report.backups_moved);
    let replaced = report.replaced.expect("the old backups went to a replaced directory");
    assert!(replaced.join("backups/pre-migration/owner").is_file(), "the old owner record is kept");
    assert!(!data.join("backups").exists());
    assert!(!replaced.join("db").exists(), "no old database moved");

    let target = LocalTarget::open(&pre_migration).unwrap();
    let source = open_source(&data.join("db/data.sqlite")).unwrap();
    let owner = ferrobase_data::backup_owner_id_of(&source).unwrap().expect("the restored database has a backup owner id");
    let cancel = AtomicBool::new(false);
    target.write_db_only_set_blocking(&source, &owner, AT_MS, Kind::PreMigration, "0.1.0-test", &cancel, &NoPause).unwrap();
    // The twin: with no `backups/` nothing goes aside.
    let other = world.fresh_data("data-i1-twin");
    let report = world.restore_to(&other, false).await.unwrap();
    assert!(!report.backups_moved);
    assert_eq!(report.replaced, None);
}

/// M2: a registered part that the set does not hold has its old file moved aside by `--replace`.
#[tokio::test]
async fn a_part_that_the_set_lacks_goes_aside_with_replace() {
    let world = World::local(&UPLOADS, true).await;
    let data = old_deployment(&world, "data-m2");
    let report = world.restore_to(&data, true).await.unwrap();
    let replaced = report.replaced.unwrap();
    assert!(!data.join("probe/store.bin").exists(), "no stale part beside the restored database");
    assert_eq!(std::fs::read(replaced.join("probe/store.bin")).unwrap(), b"old-part");
}

/// M1: the database id is read before any blob is fetched, and a database with no id row is `BadManifest`.
#[tokio::test]
async fn a_database_with_no_id_is_refused_before_any_blob() {
    let world = World::local(&UPLOADS, false).await;
    let work = private_dir();
    let original = world.read_plain("manifest.json");
    for (case, sql) in [
        ("no _meta table", "CREATE TABLE t (v TEXT)"),
        ("no database_id row", "CREATE TABLE _meta (key TEXT PRIMARY KEY, value)"),
        ("another id", "CREATE TABLE _meta (key TEXT PRIMARY KEY, value); INSERT INTO _meta VALUES ('database_id', 5)"),
    ] {
        let file = work.path().join(format!("{}.sqlite", case.replace(' ', "-")));
        let conn = ferrobase_data::connection::open(&file).unwrap();
        conn.execute_batch(sql).unwrap();
        drop(conn);
        let bytes = std::fs::read(&file).unwrap();
        let mut manifest = manifest_of(&world);
        let entry = manifest.parts.iter_mut().find(|part| part.name == "db.sqlite").unwrap();
        (entry.bytes, entry.sha256) = (bytes.len() as u64, sha_hex(&bytes));
        world.replace_plain("db.sqlite", &bytes);
        world.replace_plain("manifest.json", &manifest.to_bytes());
        world.reseal();
        let data = world.fresh_data(&format!("data-m1-{}", case.replace(' ', "-")));
        let error = world.restore_to(&data, false).await.unwrap_err();
        assert!(matches!(error, BackupError::BadManifest), "{case}: {error:?}");
        assert!(!data.join("files").exists(), "{case}: the blob phase started");
        assert!(!data.join("db").exists());
    }
    world.replace_plain("manifest.json", &original);
}
