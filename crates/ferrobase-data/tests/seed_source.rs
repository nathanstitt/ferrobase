//! The seed source (plan 4d, Task 1): the clock, the streams and the ids of a seed run, and the writer ids of a seeded
//! database.
//!
//! Test rules: no sleep, no poll, no bound on elapsed time (`HANG_GUARD` is a wait that only a failure reaches). Each
//! value is fixed; the random source under test is a seeded ChaCha20.
use std::{
    future::Future,
    io,
    path::Path,
    pin::Pin,
    sync::Arc,
    task::{Context, Waker},
    time::Duration,
};

use bytes::Bytes;
use chacha20::{
    ChaCha20,
    cipher::{KeyIvInit, StreamCipher},
};
use ferrobase_data::{
    Clock, Database, DbError, Durability, NewJob, Options, Origin, PackageName, Schema, SystemClock,
    files::{FileLimits, FileUrlKey, Files, PutFile},
    is_ulid,
    seed::{
        SEED_EPOCH_MS, SeedClock, SeedRealTimers, SeedSource, SeedStart, day_of_text, day_text, seed_row_id, seed_user_id, stream_seed,
    },
};
use tokio::sync::mpsc;

const HANG_GUARD: Duration = Duration::from_secs(60);

/// The first 10 characters of an id made at `SEED_EPOCH_MS + n`, for n = 0.
const TIME_00: &str = "01KDVDNA00";

fn pending<F: Future + ?Sized>(future: &mut Pin<Box<F>>) -> bool {
    future.as_mut().poll(&mut Context::from_waker(Waker::noop())).is_pending()
}

/// Everything that one source gives in a fixed order of calls.
#[derive(Debug, PartialEq)]
struct Values {
    first: String,
    second: String,
    number: u64,
    extra: [u8; 16],
    writer: String,
    tick: i64,
}

fn run(source: &SeedSource) -> Values {
    let first = source.new_id("demo");
    let second = source.new_id("demo");
    let number = source.next_f64("demo").to_bits();
    let mut extra = [0_u8; 16];
    source.fill("extra", &mut extra);
    let writer = source.writer_id();
    let tick = source.clock().tick();
    Values { first, second, number, extra, writer, tick }
}

fn bytes_of(source: &SeedSource, stream: &str) -> [u8; 16] {
    let mut bytes = [0_u8; 16];
    source.fill(stream, &mut bytes);
    bytes
}

/// Q1 (B1): the first 16 bytes of a stream are the first 16 bytes of the ChaCha20 keystream of its seed.
#[test]
fn the_stream_is_the_chacha20_keystream() {
    let source = SeedSource::new(SEED_EPOCH_MS, "test");
    let mut expected = [0_u8; 16];
    let mut cipher = ChaCha20::new(&stream_seed("test", "notes").into(), &[0_u8; 12].into());
    cipher.apply_keystream(&mut expected);
    assert_ne!(expected, [0_u8; 16], "the keystream is not zero");
    assert_eq!(bytes_of(&source, "notes"), expected);
}

/// The writer stream is the built-in name `ferrobase`, which no package can have; `core` is a package name now.
#[test]
fn the_writer_stream_is_the_builtin_name() {
    let random = |id: &str| id[id.len() - 16..].to_string();
    let a = SeedSource::new(SEED_EPOCH_MS, "e");
    let b = SeedSource::new(SEED_EPOCH_MS, "e");
    let c = SeedSource::new(SEED_EPOCH_MS, "e");
    let writer = random(&a.writer_id());
    assert_eq!(writer, random(&b.new_id("ferrobase")));
    assert_ne!(writer, random(&c.new_id("core")));
}

/// D0: two environments give two streams of the same name; the twin is D1.
#[test]
fn two_envs_give_two_streams() {
    let test = SeedSource::new(SEED_EPOCH_MS, "test");
    let demo = SeedSource::new(SEED_EPOCH_MS, "demo");
    let (a, b) = (test.new_id("demo"), demo.new_id("demo"));
    assert!(a.starts_with("01KDVDNA01") && b.starts_with("01KDVDNA01"), "{a} {b}");
    assert_ne!(a[10..], b[10..], "the random parts differ");
    assert_ne!(stream_seed("test", "demo"), stream_seed("demo", "demo"));
    assert_eq!(test.env(), "test");
}

/// D1: the same source gives the same values; the twin: two streams give two byte strings.
#[test]
fn two_sources_give_the_same_values() {
    let one = run(&SeedSource::new(SEED_EPOCH_MS, "test"));
    let two = run(&SeedSource::new(SEED_EPOCH_MS, "test"));
    assert_eq!(one, two);
    assert!(one.first.starts_with("01KDVDNA01"), "{}", one.first);
    assert!(one.second.starts_with("01KDVDNA02"), "{}", one.second);
    assert!(one.writer.starts_with("01KDVDNA02"), "{}", one.writer);
    assert_eq!(one.tick, SEED_EPOCH_MS + 3);
    assert!(is_ulid(&one.first) && is_ulid(&one.writer));

    let source = SeedSource::new(SEED_EPOCH_MS, "test");
    assert_ne!(bytes_of(&source, "demo"), bytes_of(&source, "extra"));
}

/// D2: a read of one stream does not move another.
#[test]
fn streams_do_not_depend_on_each_other() {
    let a = SeedSource::new(SEED_EPOCH_MS, "test");
    for _ in 0..5 {
        let number = a.next_f64("extra");
        assert!((0.0..1.0).contains(&number), "{number}");
    }
    let after_extra = bytes_of(&a, "demo");
    let b = SeedSource::new(SEED_EPOCH_MS, "test");
    assert_eq!(after_extra, bytes_of(&b, "demo"));
}

/// D3: a read of the machinery gives no tick; a jump moves the clock forward only and ends the sleeps that it reaches.
#[tokio::test]
async fn the_machinery_does_not_tick() {
    let clock = SeedClock::new(SEED_EPOCH_MS);
    for _ in 0..10 {
        assert_eq!(clock.now_ms(), SEED_EPOCH_MS);
    }
    assert_eq!(clock.id_time_ms(), SEED_EPOCH_MS);
    assert!(clock.drives_date());
    assert_eq!(clock.start_ms(), SEED_EPOCH_MS);

    clock.jump_to(SEED_EPOCH_MS + 5000);
    assert_eq!(clock.now_ms(), SEED_EPOCH_MS + 5000);
    assert_eq!(clock.id_time_ms(), SEED_EPOCH_MS + 5000);
    clock.jump_to(SEED_EPOCH_MS);
    assert_eq!(clock.now_ms(), SEED_EPOCH_MS + 5000, "a jump to the past moves nothing");

    let mut past = clock.sleep_until(SEED_EPOCH_MS + 5000);
    assert!(!pending(&mut past), "a time that has come ends at once");
    let mut sleep = clock.sleep_until(SEED_EPOCH_MS + 6000);
    assert!(pending(&mut sleep), "a time in the future waits");
    clock.jump_to(SEED_EPOCH_MS + 6000);
    tokio::time::timeout(HANG_GUARD, sleep).await.expect("the jump ends the sleep that it reaches");
}

/// D4: `today` moves `Date`, not the ids. It starts at UTC noon of the UTC day of the system time, from just after its
/// midnight to just before the next one.
#[test]
fn today_moves_dates_and_not_ids() {
    let midnight = 1_798_934_400_000;
    let noon = 1_798_977_600_000;
    assert_eq!(SeedStart::Today.start_ms(1_799_000_123_456), noon);
    assert_eq!(SeedStart::Today.start_ms(midnight), noon);
    assert_eq!(SeedStart::Today.start_ms(midnight + 1), noon);
    assert_eq!(SeedStart::Today.start_ms(midnight + 86_400_000 - 1), noon);
    assert_eq!(SeedStart::Today.start_ms(midnight + 86_400_000), noon + 86_400_000);
    assert_eq!(SeedStart::Fixed.start_ms(1_799_000_123_456), SEED_EPOCH_MS);
    let source = SeedSource::new(noon, "test");
    assert_eq!(source.clock().tick(), noon + 1);
    assert!(source.new_id("demo").starts_with("01KDVDNA02"));
    assert_eq!(source.clock().id_time_ms(), SEED_EPOCH_MS + 2);
}

/// D4b: a day (`seed.clock = 2026-03-15`) starts at UTC noon of that day, whatever the system time; its text is the UTC day
/// of a time.
#[test]
fn a_day_starts_at_its_noon() {
    let noon = 1_773_576_000_000; // 2026-03-15T12:00:00.000Z
    let day = day_of_text("2026-03-15").unwrap();
    assert_eq!(SeedStart::Day(day).start_ms(0), noon);
    assert_eq!(SeedStart::Day(day).start_ms(1_799_000_123_456), noon, "the system time does not move a day");
    assert_eq!(SeedStart::Day(day_of_text("1970-01-01").unwrap()).start_ms(0), 43_200_000);
    assert_eq!(SeedStart::Day(day_of_text("2024-02-29").unwrap()).start_ms(0), 1_709_208_000_000);
    assert_eq!(SeedStart::Day(day_of_text("2024-03-01").unwrap()).start_ms(0), 1_709_208_000_000 + 86_400_000);
    assert_eq!(day_text(noon), "2026-03-15");
    assert_eq!(day_text(noon - 43_200_000), "2026-03-15", "midnight is the same day");
    assert_eq!(day_text(noon + 43_199_999), "2026-03-15");
    assert_eq!(day_text(SEED_EPOCH_MS), "2026-01-01");
    assert_eq!(day_text(1_709_208_000_000), "2024-02-29");
    assert_eq!(day_text(0), "1970-01-01");
    for text in [
        "2026-13-01",
        "2026-02-30",
        "2025-02-29",
        "1900-02-29",
        "15-03-2026",
        "2026-3-15",
        "2026-03-15T00:00",
        "noon",
        "",
        "1969-12-31",
        "+026-03-15",
        "2026-00-10",
        "2026-01-00",
        "２026-03-15",
    ] {
        assert_eq!(day_of_text(text), None, "{text}");
    }
    assert!(day_of_text("2000-02-29").is_some(), "2000 is a leap year");
    assert!(day_of_text("9999-12-31").is_some());
}

/// D5: the ids that do not depend on the order.
#[test]
fn seeded_ids() {
    let user = seed_user_id("Ann@Example.test");
    assert_eq!(user, seed_user_id("ann@example.test"));
    assert!(user.starts_with(TIME_00) && is_ulid(&user), "{user}");
    assert_ne!(user, seed_user_id("bob@example.test"));

    let row = seed_row_id("demo", "test", "note-1").unwrap();
    assert!(row.starts_with(TIME_00) && is_ulid(&row), "{row}");
    assert_eq!(Some(row.clone()), seed_row_id("demo", "test", "note-1"));
    assert_ne!(Some(row.clone()), seed_row_id("demo", "demo", "note-1"));
    assert_ne!(Some(row), seed_row_id("extra", "test", "note-1"));
    assert_eq!(seed_row_id("demo", "test", ""), None);
    assert_eq!(seed_row_id("demo", "test", &"k".repeat(201)), None);
    assert_eq!(seed_row_id("demo", "test", "a\nb"), None);
    assert!(seed_row_id("demo", "test", &"k".repeat(200)).is_some(), "200 bytes is the limit");
}

struct Key;

impl FileUrlKey for Key {
    fn file_url_mac(&self, _parts: &[&[u8]]) -> Result<[u8; 32], DbError> {
        Ok([7; 32])
    }
}

fn open(dir: &Path, seed: Option<Arc<SeedSource>>) -> Arc<Database> {
    let clock: Arc<dyn Clock> = match &seed {
        Some(source) => source.clock(),
        None => Arc::new(SystemClock),
    };
    let schema = Schema::from_compiled(&PackageName::parse("demo").unwrap(), r#"{"formatVersion": 6, "collections": {}}"#).unwrap();
    let options = Options { seed, clock, durability: Durability::Off, ..Options::default() };
    Arc::new(Database::open(&dir.join("data"), schema, options).unwrap())
}

/// The id of a job and the id of a file of a database that holds `seed`.
async fn writer_ids(seed: Option<Arc<SeedSource>>) -> (String, String) {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path(), seed);
    let origin = Origin { request_id: "r".into(), caller: None, depth: 0, chain: Vec::new(), mark: None };
    let job = NewJob { package: "app".into(), name: "j".into(), payload: "{}".into(), key: None, delay_ms: 0 };
    let job_id = db.enqueue_job(&origin, job, None).unwrap();
    let limits = FileLimits { max_upload_bytes: 1024, url_life: Duration::from_secs(3600), unattached: Duration::from_secs(86_400) };
    let files = Files::open(&dir.path().join("files"), db.clone(), Arc::new(Key), limits, "https://a.example".into()).unwrap();
    let (sender, receiver) = mpsc::channel::<Result<Bytes, io::Error>>(2);
    sender.send(Ok(Bytes::from_static(b"hello world"))).await.unwrap();
    drop(sender);
    let put = PutFile { owner: None, name: "a.txt", claimed_type: Some("text/plain") };
    let record = files.put(put, receiver).await.unwrap();
    (job_id, record.id)
}

/// D6: a seeded database takes the ids of its writer from the seed; a database with no seed keeps its random ids.
#[tokio::test]
async fn the_writer_ids_of_a_seeded_database() {
    let (job, file) = writer_ids(Some(Arc::new(SeedSource::new(SEED_EPOCH_MS, "test")))).await;
    assert!(job.starts_with(TIME_00) && file.starts_with(TIME_00), "{job} {file}");
    assert_ne!(job, file, "two ids of one stream differ");
    let again = writer_ids(Some(Arc::new(SeedSource::new(SEED_EPOCH_MS, "test")))).await;
    assert_eq!((job, file), again);

    let (unseeded_job, unseeded_file) = writer_ids(None).await;
    assert!(!unseeded_job.starts_with("01KDVDNA"), "{unseeded_job}");
    assert!(!unseeded_file.starts_with("01KDVDNA"), "{unseeded_file}");
}

/// D6: a seed with another clock does not open.
#[test]
fn a_seeded_database_needs_the_clock_of_its_seed() {
    let dir = ferrobase_testlog::private_tempdir();
    let schema = Schema::from_compiled(&PackageName::parse("demo").unwrap(), r#"{"formatVersion": 6, "collections": {}}"#).unwrap();
    let seed = Some(Arc::new(SeedSource::new(SEED_EPOCH_MS, "test")));
    let options = Options { seed, clock: Arc::new(SystemClock), durability: Durability::Off, ..Options::default() };
    let Err(error) = Database::open(&dir.path().join("data"), schema, options) else {
        panic!("a database with a seed and another clock opened")
    };
    assert!(error.to_string().starts_with("seed_clock_mismatch"), "{error}");
}

/// The label texts are part of the stored and tested ids (rulings 3, 5, 31, 34): fixed values, computed apart from the code.
#[test]
fn the_label_texts_are_pinned() {
    let hex: String = stream_seed("test", "demo").iter().map(|byte| format!("{byte:02x}")).collect();
    assert_eq!(hex, "339f18143550b4a69d89a88788b15ebf3cd631c086145f212564a570c078ff58");
    assert_eq!(seed_user_id("ann@example.test"), "01KDVDNA00527K54JCP4WRWPY3");
    assert_eq!(seed_row_id("demo", "test", "note-1").as_deref(), Some("01KDVDNA007WAVXSDVEFFFQYV0"));
}

/// A tick moves `Date`, so it ends a sleep that the new time reaches and not one that it does not.
#[tokio::test]
async fn a_tick_ends_the_sleeps_that_it_reaches() {
    let clock = SeedClock::new(SEED_EPOCH_MS);
    let mut near = clock.sleep_until(SEED_EPOCH_MS + 2);
    let mut far = clock.sleep_until(SEED_EPOCH_MS + 3);
    assert!(pending(&mut near));
    assert_eq!(clock.tick(), SEED_EPOCH_MS + 1);
    assert!(pending(&mut near), "one tick falls short");
    assert_eq!(clock.tick(), SEED_EPOCH_MS + 2);
    tokio::time::timeout(HANG_GUARD, near).await.expect("the tick ends the sleep that it reaches");
    assert!(pending(&mut far), "the tick did not reach the later sleep");
}

/// Ruling 33 (plan 4d, Task 4): the clock knows the times of its pending waits. A wait counts from the call of
/// `sleep_until`, not from its first poll, and leaves when it ends or is dropped; a time that has come is no pending wait.
#[tokio::test]
async fn the_clock_knows_its_earliest_sleep() {
    let clock = SeedClock::new(SEED_EPOCH_MS);
    assert_eq!(clock.earliest_sleep(), None, "no wait yet");
    let far = clock.sleep_until(SEED_EPOCH_MS + 9000);
    let near = clock.sleep_until(SEED_EPOCH_MS + 4000);
    assert_eq!(clock.earliest_sleep(), Some(SEED_EPOCH_MS + 4000), "the wait counts before its first poll");
    clock.jump_to(SEED_EPOCH_MS + 4000);
    assert_eq!(clock.earliest_sleep(), Some(SEED_EPOCH_MS + 9000), "a time that has come is no pending wait");
    tokio::time::timeout(HANG_GUARD, near).await.expect("the jump ends the sleep that it reaches");
    assert_eq!(clock.earliest_sleep(), Some(SEED_EPOCH_MS + 9000), "the later wait stays");
    drop(far);
    assert_eq!(clock.earliest_sleep(), None, "a dropped wait is gone");
}

/// The clock of the timers of an in-place seed run (plan 4d, Task 6): `Date` reads the seed clock, and a wait of `n` ms of
/// seed time ends when `n` ms have passed on the inner (system) clock, not at once and not when only the seed clock moves.
#[tokio::test]
async fn real_timers_wait_in_inner_time_on_seed_dates() {
    let seed = Arc::new(SeedClock::new(SEED_EPOCH_MS));
    let inner = ferrobase_data::TestClock::at(5_000_000);
    let clock = SeedRealTimers::new(seed.clone(), Arc::new(inner.clone()));
    assert_eq!(clock.now_ms(), SEED_EPOCH_MS, "the time is the seed time");
    let mut ended = clock.sleep_until(SEED_EPOCH_MS);
    tokio::time::timeout(HANG_GUARD, &mut ended).await.expect("a time that has come ends at once");
    let mut wait = clock.sleep_until(SEED_EPOCH_MS + 60_000);
    assert!(pending(&mut wait), "a wait of 60 s of seed time is not over at once");
    inner.advance(Duration::from_millis(59_999));
    assert!(pending(&mut wait), "59,999 ms of inner time fall short");
    inner.advance(Duration::from_millis(1));
    assert_eq!(clock.now_ms(), SEED_EPOCH_MS, "a wait that is not over did not move the seed clock");
    tokio::time::timeout(HANG_GUARD, wait).await.expect("60 s of inner time end the wait");
    assert_eq!(seed.tick(), SEED_EPOCH_MS + 60_001, "the end of the wait moved the seed clock to its time; a read of code adds one");
    assert!(clock.drives_date());
}
