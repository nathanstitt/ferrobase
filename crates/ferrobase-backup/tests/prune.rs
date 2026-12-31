//! Task 6 of part 1e-6: the prune (N1 to N7, and the checks of the review).
//!
//! Test rules: no sleep, no poll with a deadline, no bound on elapsed time (`HANG_GUARD` is a wait that only a failure
//! reaches); no random input (a set id has a random part: the tests check only what does not depend on it); the test S3
//! server binds `127.0.0.1:0` and its clock is a `TestClock`; each local directory is a 0700 tempdir.
//!
//! A target belongs to ONE database and the prune runs under the writer lock of the caller, so no test lets a writer and a
//! prune run at the same time except the ones that check the defenses (a set that appears, a set of another database).
//!
//! Each set of these tests is made by hand on the target (the files of a set, a manifest, a seal), so a test names the
//! exact blobs of each set. Each test of `both!` runs on the local target and on the S3 target.

use ferrobase_backup::manifest::{Kind, Manifest, PartEntry, SetId, seal_text};
use ferrobase_backup::prune::{PruneReport, prune, read_sealed_manifest};
use ferrobase_backup::target::{FileSum, LocalTarget, Target, TargetFuture, claim_owner};
use ferrobase_backup::{BackupError, BackupKey, S3Target};
use ferrobase_data::TestClock;
use ferrobase_s3::test_server::S3Server;
use ferrobase_s3::{S3Config, S3Error, S3Secret};
use ferrobase_testlog::Capturing;
use sha2::{Digest as _, Sha256};
use std::collections::BTreeSet;
use std::future::Future;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use zeroize::Zeroizing;

/// The one wait that a failure reaches.
const HANG_GUARD: Duration = Duration::from_secs(60);
const ACCESS_KEY: &str = "AKIATESTBACKUP";
const SECRET: &str = "mk-secret-p6";
const REGION: &str = "eu-test-1";
const BUCKET: &str = "test-bucket";
const PREFIX: &str = "bk";
const AT_MS: i64 = 1_765_681_200_000;
/// The time of a set that no test prune is older than.
const LATER: i64 = AT_MS + 3 * 86_400_000;
/// The backup owner ids of this deployment and of another one.
const OWN: &str = "00112233445566ff00112233445566ff";
const FOREIGN: &str = "ffeeddccbbaa9988ffeeddccbbaa9988";
/// The database id that each hand-made set names (information only: the prune never reads it).
const DATABASE_ID: &str = "0102030405060708";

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

fn key(n: u8) -> Arc<BackupKey> {
    Arc::new(BackupKey::parse(&data_encoding::BASE64URL_NOPAD.encode(&[n; 32])).unwrap())
}

fn sha_hex(bytes: &[u8]) -> String {
    data_encoding::HEXLOWER.encode(&Sha256::digest(bytes))
}

fn s3_target(server: &S3Server, clock: &TestClock, key: &Arc<BackupKey>, work: &Path) -> S3Target {
    let config = S3Config::new(&server.endpoint(), REGION, BUCKET, PREFIX, true, ACCESS_KEY).unwrap();
    S3Target::new(config, Arc::new(FixedSecret), Arc::new(clock.clone()), key.clone(), work).unwrap()
}

/// The time of the nth set of a test.
fn at(n: i64) -> i64 {
    AT_MS + n * 60_000
}

/// Makes a set by hand: the pool blobs are put by the caller; this writes the files of the set, and the seal when
/// `seal` is true. `list` is the text of `blobs.txt` and `count` the count that the manifest names.
async fn write_set_files(target: &dyn Target, work: &Path, at_ms: i64, owner: &str, list: &[u8], count: u64, seal: bool) -> SetId {
    let set = SetId::new(at_ms, Kind::Manual).unwrap();
    write_set_as(target, work, set, at_ms, owner, list, count, seal).await
}

/// The id of a manual set at `at_ms` with the chosen random part, so a test chooses the order of the ids of one second.
fn id_at(at_ms: i64, random: &str) -> SetId {
    let made = SetId::new(at_ms, Kind::Manual).unwrap();
    let (stamp_and_kind, _) = made.as_str().rsplit_once('-').unwrap();
    SetId::parse(&format!("{stamp_and_kind}-{random}")).unwrap()
}

/// [`write_set_files`] with a given id.
#[allow(clippy::too_many_arguments)]
async fn write_set_as(target: &dyn Target, work: &Path, set: SetId, at_ms: i64, owner: &str, list: &[u8], count: u64, seal: bool) -> SetId {
    let db = b"database bytes";
    let put = |name: &'static str, bytes: Vec<u8>| {
        let path = work.join(format!("{}.{}", set.as_str(), name.replace('/', "_")));
        std::fs::write(&path, &bytes).unwrap();
        (name, path, FileSum { sha256: sha_hex(&bytes), bytes: bytes.len() as u64 })
    };
    let files = [put("db.sqlite", db.to_vec()), put("blobs.txt", list.to_vec())];
    for (name, path, sum) in &files {
        guard(target.put_set_file(&set, name, path, sum)).await.unwrap();
    }
    let manifest = Manifest {
        id: set.clone(),
        kind: Kind::Manual,
        at: at_ms,
        binary: "0.1.0-test".into(),
        schema_version: None,
        database_id: DATABASE_ID.to_string(),
        owner: owner.to_string(),
        encrypted: target.encrypted(),
        key_check: target.key_check(),
        parts: vec![
            PartEntry { name: "db.sqlite".into(), bytes: files[0].2.bytes, sha256: files[0].2.sha256.clone(), count: None },
            PartEntry { name: "blobs.txt".into(), bytes: files[1].2.bytes, sha256: files[1].2.sha256.clone(), count: Some(count) },
        ],
        blob_bytes: 0,
    };
    let (_, path, sum) = put("manifest.json", manifest.to_bytes());
    guard(target.put_set_file(&set, "manifest.json", &path, &sum)).await.unwrap();
    if seal {
        let stored = guard(target.get_manifest_stored(&set)).await.unwrap();
        guard(target.put_seal(&set, &seal_text(&stored))).await.unwrap();
    }
    set
}

async fn put_blob_on(target: &dyn Target, work: &Path, bytes: &[u8]) -> String {
    let hash = sha_hex(bytes);
    let path = work.join(format!("blob-{hash}"));
    std::fs::write(&path, bytes).unwrap();
    guard(target.pool_put(&hash, &path, &Arc::new(AtomicBool::new(false)))).await.unwrap();
    std::fs::remove_file(path).unwrap();
    hash
}

fn list_of(hashes: &[String]) -> (Vec<u8>, u64) {
    let sorted: BTreeSet<&String> = hashes.iter().collect();
    let text: String = sorted.iter().map(|hash| format!("{hash}\n")).collect();
    (text.into_bytes(), sorted.len() as u64)
}

enum Backend {
    Local { root: PathBuf },
    S3 { server: S3Server, clock: TestClock, key: Arc<BackupKey>, work: PathBuf },
}

struct Env {
    _dir: tempfile::TempDir,
    work: PathBuf,
    target: Box<dyn Target>,
    backend: Backend,
}

impl Env {
    fn local() -> Env {
        let dir = ferrobase_testlog::private_tempdir();
        let root = dir.path().join("target");
        let work = dir.path().join("test-work");
        std::fs::create_dir(&work).unwrap();
        let target: Box<dyn Target> = Box::new(LocalTarget::open(&root).unwrap());
        Env { _dir: dir, work, target, backend: Backend::Local { root } }
    }

    async fn s3() -> Env {
        let dir = ferrobase_testlog::private_tempdir();
        let work = dir.path().join("test-work");
        std::fs::create_dir(&work).unwrap();
        let clock = TestClock::at(AT_MS);
        let server = S3Server::start(Arc::new(clock.clone()), BUCKET, REGION, ACCESS_KEY, SECRET).await;
        let key = key(3);
        let target_work = dir.path().join("work");
        let target: Box<dyn Target> = Box::new(s3_target(&server, &clock, &key, &target_work));
        Env { _dir: dir, work, target, backend: Backend::S3 { server, clock, key, work: target_work } }
    }

    fn key(&self) -> Option<&BackupKey> {
        match &self.backend {
            Backend::Local { .. } => None,
            Backend::S3 { key, .. } => Some(key),
        }
    }

    async fn blob(&self, bytes: &[u8]) -> String {
        put_blob_on(&*self.target, &self.work, bytes).await
    }

    /// A pool object for a test that needs many of them: a local target gets the file in its layout with no fsync (the
    /// put of a blob is not under test there); an S3 target gets a real put.
    async fn bulk_blob(&self, bytes: &[u8]) -> String {
        let Backend::Local { root } = &self.backend else {
            return self.blob(bytes).await;
        };
        let hash = sha_hex(bytes);
        let dir = root.join("blobs/sha256").join(&hash[0..2]).join(&hash[2..4]);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(&hash), bytes).unwrap();
        hash
    }

    /// A sealed set of this deployment that names `blobs` (put in the pool first).
    async fn add(&self, at_ms: i64, blobs: &[&[u8]]) -> SetId {
        self.add_for(at_ms, OWN, blobs).await
    }

    async fn add_for(&self, at_ms: i64, owner: &str, blobs: &[&[u8]]) -> SetId {
        let mut hashes = Vec::new();
        for bytes in blobs {
            hashes.push(self.blob(bytes).await);
        }
        self.add_hashes(at_ms, owner, &hashes, true).await
    }

    async fn add_hashes(&self, at_ms: i64, owner: &str, hashes: &[String], seal: bool) -> SetId {
        let (list, count) = list_of(hashes);
        write_set_files(&*self.target, &self.work, at_ms, owner, &list, count, seal).await
    }

    async fn prune(&self, keep: usize, current: Option<&SetId>) -> Result<PruneReport, BackupError> {
        guard(prune(&*self.target, keep, current, self.key(), OWN)).await
    }

    async fn sets(&self) -> Vec<(SetId, bool)> {
        guard(self.target.sets()).await.unwrap()
    }

    async fn ids(&self) -> Vec<SetId> {
        self.sets().await.into_iter().map(|(id, _)| id).collect()
    }

    /// Each pool name, in the order of the pages.
    async fn pool(&self) -> Vec<String> {
        let mut names = Vec::new();
        let mut after: Option<String> = None;
        loop {
            let page = guard(self.target.pool_page(after.as_deref())).await.unwrap();
            let Some(last) = page.last().cloned() else { break };
            names.extend(page);
            after = Some(last);
        }
        names
    }

    /// The sorted pool names of these blobs.
    fn names(&self, blobs: &[&[u8]]) -> Vec<String> {
        let mut names: Vec<String> = blobs.iter().map(|bytes| self.target.pool_name_of(&sha_hex(bytes)).unwrap()).collect();
        names.sort();
        names
    }

    /// Changes one byte of a stored file of a set.
    fn tamper(&self, set: &SetId, file: &str) {
        match &self.backend {
            Backend::Local { root } => {
                let path = root.join("sets").join(set.as_str()).join(file);
                let mut bytes = std::fs::read(&path).unwrap();
                assert!(!bytes.is_empty());
                bytes[0] ^= 1;
                std::fs::write(path, bytes).unwrap();
            }
            Backend::S3 { server, .. } => {
                let object = format!("{PREFIX}/sets/{}/{file}", set.as_str());
                let mut bytes = server.object(&object).expect("the object exists").to_vec();
                assert!(!bytes.is_empty());
                let last = bytes.len() - 1;
                bytes[last] ^= 1;
                server.insert(&object, bytes.into());
            }
        }
    }
}

/// Runs the body of a test on the local target and on the S3 target.
macro_rules! both {
    ($local:ident, $s3:ident, $body:ident) => {
        #[tokio::test]
        async fn $local() {
            $body(&Env::local()).await;
        }

        #[tokio::test]
        async fn $s3() {
            $body(&Env::s3().await).await;
        }
    };
}

/// N1: the newest sets stay, the blob of a kept set stays, the blob of no kept set goes.
async fn keep_the_newest(env: &Env) {
    let (a, b, c, d) = (b"blob-a".as_slice(), b"blob-b".as_slice(), b"blob-c".as_slice(), b"blob-d".as_slice());
    let first = env.add(at(1), &[a]).await;
    let second = env.add(at(2), &[a, b]).await;
    let third = env.add(at(3), &[b, c]).await;
    let fourth = env.add(at(4), &[c, d]).await;
    assert_eq!(env.pool().await, env.names(&[a, b, c, d]));

    let report = env.prune(2, None).await.unwrap();
    assert_eq!(report, PruneReport { sets_deleted: 2, unsealed_deleted: 0, blobs_deleted: 1, pool_skipped: false });
    assert_eq!(env.sets().await, vec![(third, true), (fourth, true)]);
    assert!(!env.ids().await.contains(&first) && !env.ids().await.contains(&second));
    assert_eq!(env.pool().await, env.names(&[b, c, d]));
}
both!(keep_the_newest_local, keep_the_newest_s3, keep_the_newest);

/// Three sets of one second, the oldest first, whose ids sort in the opposite order (the random part of an id is not a
/// time).
async fn three_in_one_second(env: &Env) -> [SetId; 3] {
    let mut made = Vec::new();
    for (ms, random) in [(1, "cccccccc"), (2, "bbbbbbbb"), (3, "aaaaaaaa")] {
        let (list, count) = list_of(&[env.blob(random.as_bytes()).await]);
        let id = id_at(AT_MS + ms, random);
        made.push(write_set_as(&*env.target, &env.work, id, AT_MS + ms, OWN, &list, count, true).await);
    }
    made.try_into().unwrap()
}

/// The newest set is the one with the newest time, not the last id: within one second the ids sort by their random part.
async fn keep_the_newest_of_one_second(env: &Env) {
    let [_first, second, third] = three_in_one_second(env).await;
    let report = env.prune(2, None).await.unwrap();
    assert_eq!(report.sets_deleted, 1);
    assert_eq!(env.ids().await, vec![third, second]);
}
both!(keep_the_newest_of_one_second_local, keep_the_newest_of_one_second_s3, keep_the_newest_of_one_second);

/// The set of this run is one of the `keep` sets also when its id sorts first, as `backup now` prunes.
async fn the_current_set_counts_in_one_second(env: &Env) {
    let [_first, second, third] = three_in_one_second(env).await;
    let report = env.prune(2, Some(&third)).await.unwrap();
    assert_eq!(report.sets_deleted, 1);
    assert_eq!(env.ids().await, vec![third, second]);
}
both!(the_current_set_counts_in_one_second_local, the_current_set_counts_in_one_second_s3, the_current_set_counts_in_one_second);

/// A clock that went back gives the set of this run an older time than the sets before it: it stays, and `keep` holds.
async fn the_current_set_stays_after_a_clock_that_went_back(env: &Env) {
    let current = env.add(at(1), &[b"blob-a"]).await;
    let _older = env.add(at(2), &[b"blob-b"]).await;
    let newest = env.add(at(3), &[b"blob-c"]).await;
    let report = env.prune(2, Some(&current)).await.unwrap();
    assert_eq!(report.sets_deleted, 1);
    assert_eq!(env.ids().await, vec![current, newest]);
}
both!(
    the_current_set_stays_after_a_clock_that_went_back_local,
    the_current_set_stays_after_a_clock_that_went_back_s3,
    the_current_set_stays_after_a_clock_that_went_back
);

/// N2: the twin of N1 with keep 3: a blob of a kept set is never deleted.
async fn a_blob_of_a_kept_set_stays(env: &Env) {
    let (a, b, c, d) = (b"blob-a".as_slice(), b"blob-b".as_slice(), b"blob-c".as_slice(), b"blob-d".as_slice());
    env.add(at(1), &[a]).await;
    env.add(at(2), &[a, b]).await;
    env.add(at(3), &[b, c]).await;
    env.add(at(4), &[c, d]).await;

    let report = env.prune(3, None).await.unwrap();
    assert_eq!(report, PruneReport { sets_deleted: 1, unsealed_deleted: 0, blobs_deleted: 0, pool_skipped: false });
    assert_eq!(env.ids().await.len(), 3);
    assert_eq!(env.pool().await, env.names(&[a, b, c, d]));
}
both!(a_blob_of_a_kept_set_stays_local, a_blob_of_a_kept_set_stays_s3, a_blob_of_a_kept_set_stays);

/// N3: a leftover with no manifest goes when it is old; the set of this run stays; neither one counts as kept.
async fn unsealed_sets_go(env: &Env) {
    let a = b"blob-a".as_slice();
    let sealed = env.add(at(1), &[a]).await;
    let hash = sha_hex(b"blob-x");
    let current = env.add_hashes(at(3), OWN, &[hash], false).await;
    // A crash after the database file: no manifest, no seal.
    let leftover = SetId::new(at(2), Kind::Manual).unwrap();
    let db = env.work.join("leftover-db");
    std::fs::write(&db, b"half a set").unwrap();
    let sum = FileSum { sha256: sha_hex(b"half a set"), bytes: 10 };
    guard(env.target.put_set_file(&leftover, "db.sqlite", &db, &sum)).await.unwrap();
    assert_eq!(env.sets().await, vec![(sealed.clone(), true), (leftover.clone(), false), (current.clone(), false)]);

    let report = env.prune(5, Some(&current)).await.unwrap();
    assert_eq!(report.unsealed_deleted, 1);
    assert_eq!(report.sets_deleted, 0);
    assert_eq!(env.sets().await, vec![(sealed, true), (current, false)]);
    // The set of this run has no seal: the pool is not pruned while it may be written.
    assert!(report.pool_skipped);
}
both!(unsealed_sets_go_local, unsealed_sets_go_s3, unsealed_sets_go);

/// The prune runs under the writer lock of the caller, so a set with no seal of this database is dead whatever its age: it
/// goes with its blobs, and the pool is pruned.
async fn an_unsealed_set_of_this_database_is_dead(env: &Env) {
    let (a, b, x, y) = (b"blob-a".as_slice(), b"blob-b".as_slice(), b"blob-x".as_slice(), b"blob-y".as_slice());
    env.add(at(1), &[a, x]).await;
    let second = env.add(at(2), &[a, b]).await;
    // A set that was cut: its blob is in the pool, its seal is not.
    let hash_y = env.blob(y).await;
    env.add_hashes(at(3), OWN, &[hash_y], false).await;

    let report = env.prune(1, None).await.unwrap();
    assert_eq!(report, PruneReport { sets_deleted: 1, unsealed_deleted: 1, blobs_deleted: 2, pool_skipped: false });
    assert_eq!(env.ids().await, vec![second]);
    assert_eq!(env.pool().await, env.names(&[a, b]));
}
both!(
    an_unsealed_set_of_this_database_is_dead_local,
    an_unsealed_set_of_this_database_is_dead_s3,
    an_unsealed_set_of_this_database_is_dead
);

/// A target belongs to one database: another id is refused on a claim (what each writer does first) and on a prune, and
/// nothing changes. The twin: the owner is accepted.
async fn a_target_belongs_to_one_database(env: &Env) {
    let a = b"blob-a".as_slice();
    let first = env.add(at(1), &[a]).await;
    let second = env.add(at(2), &[a]).await;
    assert!(guard(env.target.get_owner()).await.unwrap().is_none());
    guard(claim_owner(&*env.target, OWN)).await.unwrap();
    guard(claim_owner(&*env.target, OWN)).await.unwrap();
    assert_eq!(guard(env.target.get_owner()).await.unwrap().as_deref(), Some(OWN));

    let error = guard(claim_owner(&*env.target, FOREIGN)).await.unwrap_err();
    assert!(matches!(error, BackupError::OtherOwner), "{error:?}");
    let error = guard(prune(&*env.target, 1, None, env.key(), FOREIGN)).await.unwrap_err();
    assert!(matches!(error, BackupError::OtherOwner), "{error:?}");
    assert_eq!(guard(env.target.get_owner()).await.unwrap().as_deref(), Some(OWN));
    assert_eq!(env.ids().await, vec![first.clone(), second.clone()]);
    assert_eq!(env.pool().await, env.names(&[a]));

    let report = env.prune(1, None).await.unwrap();
    assert_eq!(report.sets_deleted, 1);
    assert_eq!(env.ids().await, vec![second]);
}
both!(a_target_belongs_to_one_database_local, a_target_belongs_to_one_database_s3, a_target_belongs_to_one_database);

/// A prune of a target that has no owner claims it for its database.
async fn a_prune_claims_a_target_with_no_owner(env: &Env) {
    env.add(at(1), &[b"blob-a"]).await;
    env.prune(1, None).await.unwrap();
    assert_eq!(guard(env.target.get_owner()).await.unwrap().as_deref(), Some(OWN));
}
both!(a_prune_claims_a_target_with_no_owner_local, a_prune_claims_a_target_with_no_owner_s3, a_prune_claims_a_target_with_no_owner);

/// An owner that was sealed with another key does not open: the prune refuses with `OtherKey` (a new key needs a new
/// prefix) and changes nothing.
#[tokio::test]
async fn an_owner_of_another_key_refuses() {
    let env = Env::s3().await;
    let Backend::S3 { server, clock, work, .. } = &env.backend else { unreachable!() };
    let first = env.add(at(1), &[b"blob-a"]).await;
    env.add(at(2), &[b"blob-b"]).await;
    let other = s3_target(server, clock, &key(4), work);
    guard(claim_owner(&other, OWN)).await.unwrap();

    let error = env.prune(1, None).await.unwrap_err();
    assert!(matches!(error, BackupError::OtherKey), "{error:?}");
    assert!(env.ids().await.contains(&first));
    assert_eq!(env.pool().await.len(), 2);
}

/// An unsealed set of another deployment is never deleted, also when it is old.
async fn an_unsealed_foreign_set_stays(env: &Env) {
    let a = b"blob-a".as_slice();
    env.add(at(1), &[a]).await;
    let foreign = env.add_hashes(at(2), FOREIGN, &[sha_hex(b"blob-f")], false).await;

    let report = env.prune(5, None).await.unwrap();
    assert_eq!(report.unsealed_deleted, 0);
    assert!(env.ids().await.contains(&foreign));
    assert!(report.pool_skipped);
}
both!(an_unsealed_foreign_set_stays_local, an_unsealed_foreign_set_stays_s3, an_unsealed_foreign_set_stays);

/// N4 (local): a delete that fails after the seal. The seal goes first, so the half-deleted set never counts.
#[tokio::test]
async fn a_seal_goes_first() {
    // A root user can remove a directory that has mode 0500, so the delete would not fail.
    if nix::unistd::geteuid().is_root() {
        eprintln!("a_seal_goes_first: skipped, the test runs as root and a mode cannot stop a root user");
        return;
    }
    let env = Env::local();
    let Backend::Local { root } = &env.backend else { unreachable!() };
    let (a, b) = (b"blob-a".as_slice(), b"blob-b".as_slice());
    let first = env.add(at(1), &[a]).await;
    let second = env.add(at(2), &[b]).await;
    let third = env.add(at(3), &[b]).await;

    // The second set cannot be removed: its `db.sqlite` is a directory that holds a file and cannot be changed.
    let stuck = root.join("sets").join(second.as_str()).join("db.sqlite");
    std::fs::remove_file(&stuck).unwrap();
    std::fs::create_dir(&stuck).unwrap();
    std::fs::write(stuck.join("inner"), b"x").unwrap();
    std::fs::set_permissions(&stuck, std::fs::Permissions::from_mode(0o500)).unwrap();

    let error = env.prune(1, None).await.unwrap_err();
    assert!(matches!(error, BackupError::Io(_)), "{error:?}");
    assert_eq!(env.sets().await, vec![(second, false), (third, true)]);
    assert!(!env.ids().await.contains(&first));
    // No pool object went: the prune stopped before the pool part.
    assert_eq!(env.pool().await, env.names(&[a, b]));
    std::fs::set_permissions(&stuck, std::fs::Permissions::from_mode(0o700)).unwrap();
}

/// N5: a kept list that does not check stops each pool delete.
async fn a_bad_kept_list_skips_the_pool(env: &Env) {
    let (a, b, c, d) = (b"blob-a".as_slice(), b"blob-b".as_slice(), b"blob-c".as_slice(), b"blob-d".as_slice());
    env.add(at(1), &[a]).await;
    env.add(at(2), &[a, b]).await;
    env.add(at(3), &[b, c]).await;
    let fourth = env.add(at(4), &[c, d]).await;
    env.tamper(&fourth, "blobs.txt");

    let report = env.prune(2, None).await.unwrap();
    assert_eq!(report, PruneReport { sets_deleted: 2, unsealed_deleted: 0, blobs_deleted: 0, pool_skipped: true });
    assert_eq!(env.pool().await, env.names(&[a, b, c, d]));
}
both!(a_bad_kept_list_skips_the_pool_local, a_bad_kept_list_skips_the_pool_s3, a_bad_kept_list_skips_the_pool);

/// A list that is not in order, with a manifest and a seal that match it: the list is bad. The warn line has a code and no
/// name of a blob.
async fn an_unsorted_kept_list_skips_the_pool(env: &Env) {
    ferrobase_testlog::keep_call_sites_open();
    let log = Capturing::start();
    let (a, b, c) = (b"blob-a".as_slice(), b"blob-b".as_slice(), b"blob-c".as_slice());
    env.add(at(1), &[a]).await;
    let hashes = [env.blob(b).await, env.blob(c).await];
    let mut lines = [hashes[0].clone(), hashes[1].clone()];
    lines.sort();
    lines.reverse();
    let list: String = lines.iter().map(|hash| format!("{hash}\n")).collect();
    write_set_files(&*env.target, &env.work, at(2), OWN, list.as_bytes(), 2, true).await;

    let report = env.prune(1, None).await.unwrap();
    assert_eq!(report, PruneReport { sets_deleted: 1, unsealed_deleted: 0, blobs_deleted: 0, pool_skipped: true });
    assert_eq!(env.pool().await, env.names(&[a, b, c]));

    let skipped: Vec<_> = log.all().into_iter().filter(|event| event.field("event") == Some("backup_prune_skipped")).collect();
    assert_eq!(skipped.len(), 1);
    assert!(skipped[0].field("code").is_some());
    for event in log.all() {
        let text = format!("{event:?}");
        for hash in lines.iter().chain([&sha_hex(a)]) {
            assert!(!text.contains(hash.as_str()), "a log line names a blob: {text}");
        }
    }
}
both!(an_unsorted_kept_list_skips_the_pool_local, an_unsorted_kept_list_skips_the_pool_s3, an_unsorted_kept_list_skips_the_pool);

/// A list whose count is not the count of its manifest is bad.
async fn a_list_with_another_count_skips_the_pool(env: &Env) {
    let (a, b) = (b"blob-a".as_slice(), b"blob-b".as_slice());
    let hash_a = env.blob(a).await;
    env.blob(b).await;
    let (list, _) = list_of(&[hash_a]);
    write_set_files(&*env.target, &env.work, at(1), OWN, &list, 2, true).await;

    let report = env.prune(1, None).await.unwrap();
    assert_eq!(report, PruneReport { sets_deleted: 0, unsealed_deleted: 0, blobs_deleted: 0, pool_skipped: true });
    assert_eq!(env.pool().await, env.names(&[a, b]));
}
both!(
    a_list_with_another_count_skips_the_pool_local,
    a_list_with_another_count_skips_the_pool_s3,
    a_list_with_another_count_skips_the_pool
);

/// N6: a manifest with one changed byte is not a set. `prune` keeps the set and skips the pool.
async fn a_changed_manifest_is_not_a_set(env: &Env) {
    let (a, b, c) = (b"blob-a".as_slice(), b"blob-b".as_slice(), b"blob-c".as_slice());
    let first = env.add(at(1), &[a]).await;
    let second = env.add(at(2), &[b]).await;
    let third = env.add(at(3), &[c]).await;
    // The twin: a set that checks reads back with its id.
    let read = guard(read_sealed_manifest(&*env.target, &first, env.key())).await.unwrap();
    assert_eq!((read.id.clone(), read.owner.as_str()), (first.clone(), OWN));

    env.tamper(&third, "manifest.json");
    let error = guard(read_sealed_manifest(&*env.target, &third, env.key())).await.unwrap_err();
    assert!(matches!(error, BackupError::Tampered), "{error:?}");

    let report = env.prune(1, None).await.unwrap();
    assert_eq!(report, PruneReport { sets_deleted: 1, unsealed_deleted: 0, blobs_deleted: 0, pool_skipped: true });
    assert_eq!(env.sets().await, vec![(second, true), (third, true)]);
    assert_eq!(env.pool().await, env.names(&[a, b, c]));
}
both!(a_changed_manifest_is_not_a_set_local, a_changed_manifest_is_not_a_set_s3, a_changed_manifest_is_not_a_set);

/// A set with no seal is not a sealed set.
async fn read_sealed_manifest_refuses(env: &Env) {
    let open = env.add_hashes(at(1), OWN, &[], false).await;
    let error = guard(read_sealed_manifest(&*env.target, &open, env.key())).await.unwrap_err();
    assert!(matches!(error, BackupError::NotSealed), "{error:?}");
}
both!(read_sealed_manifest_refuses_local, read_sealed_manifest_refuses_s3, read_sealed_manifest_refuses);

/// N7: the pool walk spans three pages; exactly the named blobs stay.
async fn pages_of_the_pool(env: &Env) {
    let mut all = Vec::new();
    let mut named = Vec::new();
    for index in 0..2_001_u32 {
        let bytes = format!("blob-{index}").into_bytes();
        let hash = env.bulk_blob(&bytes).await;
        all.push(hash.clone());
        if index % 2 == 0 {
            named.push(hash);
        }
    }
    env.add_hashes(at(1), OWN, &named, true).await;
    assert_eq!(env.pool().await.len(), 2_001);

    let report = env.prune(1, None).await.unwrap();
    assert_eq!(report, PruneReport { sets_deleted: 0, unsealed_deleted: 0, blobs_deleted: 1_000, pool_skipped: false });
    let mut expected: Vec<String> = named.iter().map(|hash| env.target.pool_name_of(hash).unwrap()).collect();
    expected.sort();
    assert_eq!(env.pool().await, expected);
}
both!(pages_of_the_pool_local, pages_of_the_pool_s3, pages_of_the_pool);

/// A set of another deployment is never deleted, does not count for `keep`, and its blobs stay.
async fn a_foreign_set_and_its_blobs_stay(env: &Env) {
    let (a, d, f, b, c) = (b"blob-a".as_slice(), b"blob-d".as_slice(), b"blob-f".as_slice(), b"blob-b".as_slice(), b"blob-c".as_slice());
    let own_first = env.add(at(1), &[a, d]).await;
    let foreign = env.add_for(at(2), FOREIGN, &[a, f]).await;
    let own_second = env.add(at(3), &[b]).await;
    let own_third = env.add(at(4), &[b, c]).await;
    // The foreign set is the newest: if it counted for `keep`, the newest set of this deployment would go.
    let foreign_new = env.add_for(at(5), FOREIGN, &[f]).await;

    let report = env.prune(1, None).await.unwrap();
    assert_eq!(report, PruneReport { sets_deleted: 2, unsealed_deleted: 0, blobs_deleted: 1, pool_skipped: false });
    assert_eq!(env.sets().await, vec![(foreign, true), (own_third, true), (foreign_new, true)]);
    assert!(!env.ids().await.contains(&own_first) && !env.ids().await.contains(&own_second));
    // `a` is named by the foreign set, `d` by no kept set.
    assert_eq!(env.pool().await, env.names(&[a, f, b, c]));
}
both!(a_foreign_set_and_its_blobs_stay_local, a_foreign_set_and_its_blobs_stay_s3, a_foreign_set_and_its_blobs_stay);

/// Zero keeps one.
async fn keep_zero_is_one(env: &Env) {
    env.add(at(1), &[b"blob-a"]).await;
    let second = env.add(at(2), &[b"blob-b"]).await;
    let report = env.prune(0, None).await.unwrap();
    assert_eq!(report.sets_deleted, 1);
    assert_eq!(env.ids().await, vec![second]);
}
both!(keep_zero_is_one_local, keep_zero_is_one_s3, keep_zero_is_one);

/// A target with no sealed set that can be read gives no pool delete at all.
async fn no_kept_set_no_pool_delete(env: &Env) {
    let a = b"blob-a".as_slice();
    env.blob(a).await;
    let report = env.prune(1, None).await.unwrap();
    assert_eq!(report, PruneReport { sets_deleted: 0, unsealed_deleted: 0, blobs_deleted: 0, pool_skipped: true });
    assert_eq!(env.pool().await, env.names(&[a]));
}
both!(no_kept_set_no_pool_delete_local, no_kept_set_no_pool_delete_s3, no_kept_set_no_pool_delete);

/// A set of another key (S3): its manifest does not open, so it names every pool object and no pool object goes.
#[tokio::test]
async fn a_set_of_another_key_blocks_the_pool() {
    let env = Env::s3().await;
    let Backend::S3 { server, clock, work, .. } = &env.backend else { unreachable!() };
    let (a, b, f) = (b"blob-a".as_slice(), b"blob-b".as_slice(), b"blob-f".as_slice());
    let first = env.add(at(1), &[a]).await;
    let second = env.add(at(2), &[b]).await;
    let other_key = key(4);
    let other = s3_target(server, clock, &other_key, work);
    let other_work = ferrobase_testlog::private_tempdir();
    put_blob_on(&other, other_work.path(), f).await;
    let (list, count) = list_of(&[sha_hex(f)]);
    let foreign = write_set_files(&other, other_work.path(), at(3), FOREIGN, &list, count, true).await;
    let error = guard(read_sealed_manifest(&*env.target, &foreign, env.key())).await.unwrap_err();
    assert!(matches!(error, BackupError::WrongKey), "{error:?}");

    let report = env.prune(1, None).await.unwrap();
    assert_eq!(report, PruneReport { sets_deleted: 1, unsealed_deleted: 0, blobs_deleted: 0, pool_skipped: true });
    let ids = env.ids().await;
    assert!(ids.contains(&foreign) && ids.contains(&second) && !ids.contains(&first));
    // Nothing of the pool went: it holds the blobs of this key and the blob of the other key.
    assert_eq!(env.pool().await.len(), 3);
}

/// A target that lets a writer start after the prune read its lists (the set files appear when the first list is read).
struct Interfering<'a> {
    inner: &'a dyn Target,
    hook: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// Runs once, after the first pool delete.
    delete_hook: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// Runs once, after the first set delete (before the pool part).
    set_hook: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl std::fmt::Debug for Interfering<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Interfering")
    }
}

impl Target for Interfering<'_> {
    fn describe(&self) -> String {
        self.inner.describe()
    }

    fn encrypted(&self) -> bool {
        self.inner.encrypted()
    }

    fn put_set_file<'a>(&'a self, set: &'a SetId, name: &'a str, from: &'a Path, expect: &'a FileSum) -> TargetFuture<'a, ()> {
        self.inner.put_set_file(set, name, from, expect)
    }

    fn put_seal<'a>(&'a self, set: &'a SetId, text: &'a str) -> TargetFuture<'a, ()> {
        self.inner.put_seal(set, text)
    }

    fn get_set_file<'a>(&'a self, set: &'a SetId, name: &'a str, to: &'a Path, max_bytes: u64) -> TargetFuture<'a, (String, u64)> {
        Box::pin(async move {
            let done = self.inner.get_set_file(set, name, to, max_bytes).await;
            if let Some(hook) = self.hook.lock().unwrap().take() {
                hook();
            }
            done
        })
    }

    fn get_seal<'a>(&'a self, set: &'a SetId) -> TargetFuture<'a, Option<String>> {
        self.inner.get_seal(set)
    }

    fn get_manifest_stored<'a>(&'a self, set: &'a SetId) -> TargetFuture<'a, Vec<u8>> {
        self.inner.get_manifest_stored(set)
    }

    fn sets<'a>(&'a self) -> TargetFuture<'a, Vec<(SetId, bool)>> {
        self.inner.sets()
    }

    fn delete_set<'a>(&'a self, set: &'a SetId) -> TargetFuture<'a, ()> {
        Box::pin(async move {
            let done = self.inner.delete_set(set).await;
            if let Some(hook) = self.set_hook.lock().unwrap().take() {
                hook();
            }
            done
        })
    }

    fn pool_has<'a>(&'a self, hash: &'a str) -> TargetFuture<'a, bool> {
        self.inner.pool_has(hash)
    }

    fn pool_put<'a>(&'a self, hash: &'a str, from: &'a Path, cancel: &'a Arc<AtomicBool>) -> TargetFuture<'a, ()> {
        self.inner.pool_put(hash, from, cancel)
    }

    fn pool_get<'a>(&'a self, hash: &'a str, to: &'a Path, max_bytes: u64) -> TargetFuture<'a, (String, u64)> {
        self.inner.pool_get(hash, to, max_bytes)
    }

    fn pool_page<'a>(&'a self, after: Option<&'a str>) -> TargetFuture<'a, Vec<String>> {
        self.inner.pool_page(after)
    }

    fn pool_delete<'a>(&'a self, name: &'a str) -> TargetFuture<'a, ()> {
        Box::pin(async move {
            let done = self.inner.pool_delete(name).await;
            if let Some(hook) = self.delete_hook.lock().unwrap().take() {
                hook();
            }
            done
        })
    }

    fn get_owner<'a>(&'a self) -> TargetFuture<'a, Option<String>> {
        self.inner.get_owner()
    }

    fn put_owner<'a>(&'a self, owner: &'a str) -> TargetFuture<'a, ()> {
        self.inner.put_owner(owner)
    }

    fn pool_name_of(&self, hash: &str) -> Result<String, BackupError> {
        self.inner.pool_name_of(hash)
    }

    fn pool_namer(&self) -> ferrobase_backup::target::PoolNamer {
        self.inner.pool_namer()
    }

    fn work_dir(&self) -> &Path {
        self.inner.work_dir()
    }

    fn key_check(&self) -> Option<String> {
        self.inner.key_check()
    }
}

/// A writer that starts while the prune reads the kept lists: its set appears, so the pool part stops before any delete.
#[tokio::test]
async fn a_writer_that_starts_stops_the_pool_part() {
    let env = Env::local();
    let Backend::Local { root } = &env.backend else { unreachable!() };
    let (a, b) = (b"blob-a".as_slice(), b"blob-b".as_slice());
    env.add(at(1), &[a]).await;
    env.add(at(2), &[b]).await;
    let new_set = SetId::new(LATER, Kind::Manual).unwrap();
    let dir = root.join("sets").join(new_set.as_str());
    let hook: Box<dyn FnOnce() + Send> = Box::new(move || {
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("db.sqlite"), b"new").unwrap();
    });
    let view = Interfering { inner: &*env.target, hook: Mutex::new(Some(hook)), delete_hook: Mutex::new(None), set_hook: Mutex::new(None) };

    let report = guard(prune(&view, 1, None, None, OWN)).await.unwrap();
    assert_eq!(report, PruneReport { sets_deleted: 1, unsealed_deleted: 0, blobs_deleted: 0, pool_skipped: true });
    assert!(env.ids().await.contains(&new_set));
    assert_eq!(env.pool().await, env.names(&[a, b]));
}

/// A writer that starts during the walk stops it at the next page. The warn text then says that the prune stopped, not
/// that the pool was not pruned: blobs were deleted already.
#[tokio::test]
async fn a_stop_after_deletes_says_so() {
    ferrobase_testlog::keep_call_sites_open();
    let log = Capturing::start();
    let env = Env::local();
    let Backend::Local { root } = &env.backend else { unreachable!() };
    let kept = env.add(at(1), &[b"blob-0"]).await;
    for index in 1..1_001_u32 {
        env.bulk_blob(format!("blob-{index}").as_bytes()).await;
    }
    assert_eq!(env.pool().await.len(), 1_001);
    let dir = root.join("sets").join(SetId::new(LATER, Kind::Manual).unwrap().as_str());
    let hook: Box<dyn FnOnce() + Send> = Box::new(move || {
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("db.sqlite"), b"new").unwrap();
    });
    let view = Interfering { inner: &*env.target, hook: Mutex::new(None), delete_hook: Mutex::new(Some(hook)), set_hook: Mutex::new(None) };

    let report = guard(prune(&view, 1, None, None, OWN)).await.unwrap();
    assert!(report.pool_skipped);
    assert!((1..=1_000).contains(&report.blobs_deleted), "{report:?}");
    assert!(env.ids().await.contains(&kept));
    let lines: Vec<String> =
        log.all().into_iter().filter(|event| event.field("event") == Some("backup_prune_skipped")).map(|event| event.message).collect();
    assert_eq!(lines.len(), 1);
    assert!(lines[0].contains("stopped") && !lines[0].contains("was not pruned"), "{lines:?}");
}

/// A fault of the local work directory is an error, not a skip that hides a full or broken disk.
#[tokio::test]
async fn a_work_dir_fault_is_an_error() {
    if nix::unistd::geteuid().is_root() {
        eprintln!("a_work_dir_fault_is_an_error: skipped, the test runs as root and a mode cannot stop a root user");
        return;
    }
    let env = Env::local();
    let Backend::Local { root } = &env.backend else { unreachable!() };
    let a = b"blob-a".as_slice();
    env.add(at(1), &[a]).await;
    guard(claim_owner(&*env.target, OWN)).await.unwrap();
    std::fs::set_permissions(root.join("work"), std::fs::Permissions::from_mode(0o500)).unwrap();

    let error = env.prune(1, None).await.unwrap_err();
    std::fs::set_permissions(root.join("work"), std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(matches!(error, BackupError::Io(_)), "{error:?}");
    assert_eq!(env.pool().await, env.names(&[a]));
    // The twin: with a work directory that works, the same prune runs.
    assert!(!env.prune(1, None).await.unwrap().pool_skipped);
}

/// The owner is checked again before the pool part: a target that another database took while the prune read the kept
/// lists loses no pool object.
#[tokio::test]
async fn the_owner_is_checked_again_before_the_pool_part() {
    let env = Env::local();
    let Backend::Local { root } = &env.backend else { unreachable!() };
    let (a, b) = (b"blob-a".as_slice(), b"blob-b".as_slice());
    env.add(at(1), &[a]).await;
    env.add(at(2), &[b]).await;
    guard(claim_owner(&*env.target, OWN)).await.unwrap();
    let owner = root.join("owner");
    let hook: Box<dyn FnOnce() + Send> = Box::new(move || std::fs::write(owner, FOREIGN).unwrap());
    let view = Interfering { inner: &*env.target, hook: Mutex::new(None), delete_hook: Mutex::new(None), set_hook: Mutex::new(Some(hook)) };

    let error = guard(prune(&view, 1, None, None, OWN)).await.unwrap_err();
    assert!(matches!(error, BackupError::OtherOwner), "{error:?}");
    // The blob `a` is named by no kept set, and it is still there.
    assert_eq!(env.pool().await, env.names(&[a, b]));
}

/// Two databases claim an empty S3 prefix at the same moment (each has read "no owner", and each PUT is held): exactly
/// one wins, the other is refused, and the owner is the winner.
#[tokio::test]
async fn two_databases_claim_an_empty_prefix_at_once() {
    let env = Env::s3().await;
    let Backend::S3 { server, clock, key, .. } = &env.backend else { unreachable!() };
    let (dir_a, dir_b) = (ferrobase_testlog::private_tempdir(), ferrobase_testlog::private_tempdir());
    let first = Arc::new(s3_target(server, clock, key, dir_a.path()));
    let second = Arc::new(s3_target(server, clock, key, dir_b.path()));
    let (hold_a, hold_b) = (server.hold("PUT"), server.hold("PUT"));
    let task_a = ferrobase_spawn::spawn({
        let target = first.clone();
        async move { claim_owner(&*target, OWN).await }
    });
    guard(hold_a.reached()).await;
    let task_b = ferrobase_spawn::spawn({
        let target = second.clone();
        async move { claim_owner(&*target, FOREIGN).await }
    });
    guard(hold_b.reached()).await;
    // The first PUT and its read-back end before the second PUT goes: with a plain PUT the second would replace the owner
    // and read itself back, and both claims would pass.
    hold_a.release();
    let result_a = guard(task_a).await.unwrap();
    hold_b.release();
    let result_b = guard(task_b).await.unwrap();

    let winner = match (&result_a, &result_b) {
        (Ok(()), Err(BackupError::OtherOwner)) => OWN,
        (Err(BackupError::OtherOwner), Ok(())) => FOREIGN,
        other => panic!("exactly one claim must win: {other:?}"),
    };
    assert_eq!(guard(first.get_owner()).await.unwrap().as_deref(), Some(winner));
}

/// The blocking form of the local target does what the async form does.
#[test]
fn the_blocking_form_prunes() {
    let dir = ferrobase_testlog::private_tempdir();
    let root = dir.path().join("target");
    let target = LocalTarget::open(&root).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let work = dir.path().join("test-work");
    std::fs::create_dir(&work).unwrap();
    let (a, b) = (b"blob-a".as_slice(), b"blob-b".as_slice());
    let (first, second) = runtime.block_on(async {
        let hash_a = put_blob_on(&target, &work, a).await;
        let hash_b = put_blob_on(&target, &work, b).await;
        let (list_a, count_a) = list_of(&[hash_a]);
        let (list_b, count_b) = list_of(&[hash_b]);
        let first = write_set_files(&target, &work, at(1), OWN, &list_a, count_a, true).await;
        let second = write_set_files(&target, &work, at(2), OWN, &list_b, count_b, true).await;
        (first, second)
    });
    drop(runtime);

    // No runtime exists here: the blocking form needs none.
    let report = target.prune_blocking(1, None, OWN).unwrap();
    assert_eq!(report, PruneReport { sets_deleted: 1, unsealed_deleted: 0, blobs_deleted: 1, pool_skipped: false });
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let sets = runtime.block_on(target.sets()).unwrap();
    assert_eq!(sets, vec![(second, true)]);
    assert!(!sets.iter().any(|(id, _)| *id == first));
    assert!(!root.join("blobs/sha256").join(&sha_hex(a)[0..2]).join(&sha_hex(a)[2..4]).join(sha_hex(a)).exists());
}
