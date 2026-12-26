//! `ctx.clock` of a seed (plan seed dates, rulings 9 to 11): the anchor of the run from `SeedRunInfo`, and `at` and
//! `dayAt` of the module `ferrobase:seed-clock`, which the engine embeds from `client/src/seed-clock.js`. The cases are
//! the shared case table of the client, so QuickJS and Node run the same rows.
//!
//! Test rules: no sleep, no poll, no time bound, no random input.
use crate::data_support;
use crate::seed_put::NoServices;
use crate::support;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use ferrobase_data::seed::{SEED_EPOCH_MS, SeedSource, seed_row_id};
use ferrobase_data::{Authority, CollectionName, Database, Durability, Options, PackageAccess, PackageName, RowId, Schema, Value};
use ferrobase_js::seed::{SeedClockInfo, SeedEnv, SeedRunInfo};
use ferrobase_js::{Bundle, BundleModule, BundlePackage, CallError, Pool, PoolSettings};
use serde_json::Value as Json;
use support::{HANG_GUARD, TestTimer, collect_events, shared_settings, tokio_runtime_with};

/// The case table of `client/src/seed-clock.js`.
const CASES: &str = include_str!("../../../client/tests/fixtures/seed-clock-cases.json");

const SCHEMA: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "notes": {
            "fields": { "title": { "type": "text", "required": false } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

fn name(text: &str) -> PackageName {
    PackageName::parse(text).unwrap()
}

/// A seed pool of the package `demo`, whose seed is `seed_body`.
struct Seeded {
    _dir: tempfile::TempDir,
    runtime: tokio::runtime::Runtime,
    db: Arc<Database>,
    pool: Arc<Pool>,
    run: std::cell::Cell<i64>,
}

fn seeded(seed_body: &str) -> Seeded {
    let events = collect_events();
    let timer = TestTimer::held();
    let source = Arc::new(SeedSource::new(SEED_EPOCH_MS, "test"));
    let settings = PoolSettings { seed: Some(source.clone()), ..shared_settings(1, 4) };
    let schema = Schema::from_compiled(&name("demo"), SCHEMA).unwrap();
    // The seed of a test is in the entry: its loader gives it at once.
    let code = format!(
        "import {{ __registerSeed as registerLoader }} from 'ferrobase:server'
const __registerSeed = (run) => registerLoader(async () => ({{ default: run }}))
{seed_body}"
    );
    let bundle = Bundle {
        modules: vec![BundleModule { name: "server/demo.js".to_string(), code, map: None }],
        packages: vec![BundlePackage { package: name("demo"), entry: "server/demo.js".to_string() }],
        access: PackageAccess::new([(name("demo"), ferrobase_data::Peers::default())].into_iter().collect()),
        grants: ferrobase_data::PackageGrants::app_code([name("demo")]),
        build_id: "seed".to_string(),
        build: ferrobase_data::BuildIdentity::unknown(),
        step_modules: Default::default(),
        route_memory: Default::default(),
    };
    let pool = match Pool::start_with_timer(bundle, Arc::new(schema.clone()), settings, timer.clone()) {
        Ok(pool) => pool,
        Err(error) => panic!("the pool did not start: {error}"),
    };
    let dir = ferrobase_testlog::private_tempdir();
    let options =
        Options { durability: Durability::Off, hook_timer: timer, clock: source.clock(), seed: Some(source), ..Options::default() };
    let db = Database::open(&dir.path().join("data"), schema.clone(), options).unwrap();
    let ddl = data_support::ddl(&schema);
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    let db = Arc::new(db);
    pool.attach(db.clone());
    pool.attach_seed(Arc::new(NoServices));
    let runtime = tokio_runtime_with(&events);
    Seeded { _dir: dir, runtime, db, pool, run: std::cell::Cell::new(0) }
}

impl Seeded {
    /// Runs the seed of `demo` (a new run) with the anchor `clock`; a wait past `HANG_GUARD` fails the test.
    fn run(&self, clock: SeedClockInfo) -> Result<(), CallError> {
        self.run.set(self.run.get() + 1);
        let info = SeedRunInfo { env: SeedEnv::parse("test").unwrap(), run: self.run.get(), clock };
        let package = name("demo");
        let call = self.pool.run_seed(&package, info, Duration::from_secs(3600));
        match self.runtime.block_on(async { tokio::time::timeout(HANG_GUARD, call).await }) {
            Ok(result) => result,
            Err(_) => panic!("the seed did not end in {HANG_GUARD:?}; counts {:?}", self.pool.counts()),
        }
    }

    /// The JSON in the title of the row `ctx.id(key)` that the seed wrote.
    fn written(&self, key: &str) -> Json {
        let id = seed_row_id("demo", "test", key).unwrap();
        let collection = CollectionName::parse("demo/notes").unwrap();
        let row = self.db.get_record(&Authority::Full, &collection, &RowId::from(id)).unwrap();
        match row.and_then(|row| row.get("title").cloned()) {
            Some(Value::Text(text)) => serde_json::from_str(&text).unwrap(),
            other => panic!("the seed wrote no row {key}: {other:?}"),
        }
    }
}

/// The anchor of a row of the table as `SeedRunInfo` can hold it: a text day and an integer offset of `i16`. `None` for
/// an anchor that only a JS caller can give (no object, a day that is no text, an offset that is no integer).
fn info_of(anchor: &Json) -> Option<SeedClockInfo> {
    let day = anchor.get("day")?.as_str()?.to_string();
    let offset = i16::try_from(anchor.get("utcOffsetMinutes")?.as_i64()?).ok()?;
    Some(SeedClockInfo { day, utc_offset_minutes: offset })
}

/// The seed of the table test. For each row whose anchor is the anchor of the run it calls `ctx.clock.at(interval)` or
/// `ctx.clock.dayAt(spec)` (form `at`, `dayAt`); for each row of `at` and `atErrors` whose offset is the offset of the run
/// it calls `ctx.clock.at(interval, anchor.day)` (form `atDay`). It writes each result, or the name, code and message of
/// each throw, to the row `out` (a put: each run writes it again).
fn table_seed() -> String {
    let cases = serde_json::to_string(CASES).unwrap();
    format!(
        "const CASES = JSON.parse({cases}, (key, value) =>
    value !== null && typeof value === 'object' && value.$number === 'NaN' ? NaN : value)
__registerSeed(async (ctx) => {{
    const clock = ctx.clock
    const out = []
    const run = (list, index, form, work) => {{
        try {{
            out.push({{ list, index, form, value: work() }})
        }} catch (error) {{
            out.push({{ list, index, form, name: error.name, code: error.code ?? null, message: String(error.message) }})
        }}
    }}
    const offsetOf = (anchor) => anchor !== null && anchor.utcOffsetMinutes === clock.utcOffsetMinutes
    const anchorOf = (anchor) => offsetOf(anchor) && anchor.day === clock.day
    for (const list of ['at', 'atErrors']) {{
        CASES[list].forEach((row, index) => {{
            if (anchorOf(row.anchor)) run(list, index, 'at', () => clock.at(row.interval))
            if (offsetOf(row.anchor)) run(list, index, 'atDay', () => clock.at(row.interval, row.anchor.day))
        }})
    }}
    for (const list of ['dayAt', 'dayAtErrors']) {{
        CASES[list].forEach((row, index) => {{
            if (anchorOf(row.anchor)) run(list, index, 'dayAt', () => clock.dayAt(row.spec))
        }})
    }}
    await ctx.put('demo/notes', {{ id: ctx.id('out'), title: JSON.stringify(out) }})
}})
"
    )
}

/// The calls that the seed of the table test must make for the anchor `info`: (list, index, form).
fn expected_calls(cases: &Json, info: &SeedClockInfo) -> BTreeSet<(String, usize, String)> {
    let mut calls = BTreeSet::new();
    for list in ["at", "atErrors", "dayAt", "dayAtErrors"] {
        for (index, row) in cases[list].as_array().unwrap().iter().enumerate() {
            let offset = row["anchor"]["utcOffsetMinutes"].as_i64();
            let same_offset = offset == Some(i64::from(info.utc_offset_minutes));
            let same_anchor = info_of(&row["anchor"]).as_ref() == Some(info);
            let at_form = if list.starts_with("dayAt") { "dayAt" } else { "at" };
            if same_anchor {
                calls.insert((list.to_string(), index, at_form.to_string()));
            }
            if same_offset && !list.starts_with("dayAt") {
                calls.insert((list.to_string(), index, "atDay".to_string()));
            }
        }
    }
    calls
}

/// T1: each row of the case table gives through `ctx.clock` the value of the table, or `invalid_seed_date` with the text
/// of the table. The anchors of the table go to the seed as `SeedRunInfo`, one run for each anchor.
#[test]
fn ctx_clock_gives_the_values_of_the_case_table() {
    let cases: Json = serde_json::from_str(CASES).unwrap();
    let mut anchors = BTreeMap::new();
    for list in ["at", "atErrors", "dayAt", "dayAtErrors"] {
        for row in cases[list].as_array().unwrap() {
            if let Some(info) = info_of(&row["anchor"]) {
                anchors.insert((info.day.clone(), info.utc_offset_minutes), info);
            }
        }
    }
    let server = seeded(&table_seed());
    let mut checked = BTreeSet::new();
    for info in anchors.values() {
        let result = server.run(info.clone());
        assert!(result.is_ok(), "the seed of {info:?} failed: {result:?}");
        let results = server.written("out");
        let mut calls = BTreeSet::new();
        for result in results.as_array().unwrap() {
            let index = usize::try_from(result["index"].as_u64().unwrap()).unwrap();
            let (list, form) = (result["list"].as_str().unwrap(), result["form"].as_str().unwrap());
            let row = &cases[list][index];
            let what = format!("{list}[{index}] {form} with {info:?}: {row} gave {result}");
            match list {
                "at" => {
                    let ms = result["value"].as_i64().unwrap_or_else(|| panic!("{what}"));
                    assert_eq!(Some(ms), row["ms"].as_i64(), "{what}");
                    assert_eq!(ms % 60_000, 0, "{what}");
                }
                "dayAt" => assert_eq!(result["value"], row["day"], "{what}"),
                _ => {
                    assert_eq!(result["name"], "FerrobaseError", "{what}");
                    assert_eq!(result["code"], "invalid_seed_date", "{what}");
                    let message = result["message"].as_str().unwrap_or_default();
                    assert!(message.contains(row["match"].as_str().unwrap()), "{what}");
                }
            }
            calls.insert((list.to_string(), index, form.to_string()));
            checked.insert((list.to_string(), index));
        }
        assert_eq!(calls, expected_calls(&cases, info), "the seed made each call of the anchor {info:?} once");
    }
    // Each row is checked but these, whose anchor no `SeedRunInfo` can give (it is no object, or its offset is no integer):
    // the client test covers them.
    let mut not_checked = BTreeSet::new();
    for list in ["at", "atErrors", "dayAt", "dayAtErrors"] {
        for (index, row) in cases[list].as_array().unwrap().iter().enumerate() {
            if !checked.contains(&(list.to_string(), index)) {
                not_checked.insert((list.to_string(), row["match"].as_str().unwrap_or_default().to_string()));
            }
        }
    }
    let wanted: BTreeSet<(String, String)> = [
        ("atErrors", "not 1.5"),
        ("atErrors", "the anchor utcOffsetMinutes must be a number, not string"),
        ("atErrors", "the anchor must be an object"),
        ("dayAtErrors", "not 1.5"),
    ]
    .into_iter()
    .map(|(list, text)| (list.to_string(), text.to_string()))
    .collect();
    assert_eq!(not_checked, wanted);
}

/// The seed of T2: what `ctx.clock` shows, before and after reads of `Date`, an assignment and an error of the caller.
const SHAPE_SEED: &str = "__registerSeed(async (ctx) => {
    const clock = ctx.clock
    const first = { day: clock.day, utcOffsetMinutes: clock.utcOffsetMinutes }
    Date.now()
    new Date()
    Date.now()
    const thrown = (work) => {
        try { work(); return null } catch (error) { return { name: error.name, code: error.code ?? null, message: String(error.message) } }
    }
    const report = {
        first,
        day: ctx.clock.day,
        utcOffsetMinutes: ctx.clock.utcOffsetMinutes,
        same: ctx.clock === clock,
        frozen: Object.isFrozen(clock),
        keys: Object.keys(clock).sort(),
        setDay: thrown(() => { clock.day = '2000-01-01' }),
        addField: thrown(() => { clock.extra = 1 }),
        midnight: clock.at('+0m'),
        firstOfLastMonth: clock.at('+10h', clock.dayAt({ months: -1, day: 1 })),
        // An error that is not of the module (a getter of the caller throws it) is not changed.
        other: thrown(() => clock.dayAt({ get days() { throw new Error('mine') } })),
    }
    await ctx.db.create('demo/notes', { id: ctx.id('shape ' + clock.day), title: JSON.stringify(report) })
})
";

/// T2: `ctx.clock` is the anchor of `SeedRunInfo`, it is frozen, it does not move when `Date` moves the seed clock, and an
/// error that is not of the module passes through.
#[test]
fn ctx_clock_is_the_frozen_anchor_of_the_run() {
    let server = seeded(SHAPE_SEED);
    // (day, offset, `at('+0m')`, 10:00 of the first day of the month before)
    let runs =
        [("2026-01-01", -300_i16, 1_767_243_600_000_i64, 1_764_601_200_000_i64), ("2027-06-30", 60, 1_814_310_000_000, 1_809_162_000_000)];
    for (day, offset, midnight, first_of_last_month) in runs {
        let result = server.run(SeedClockInfo { day: day.to_string(), utc_offset_minutes: offset });
        assert!(result.is_ok(), "the seed of {day} failed: {result:?}");
        let report = server.written(&format!("shape {day}"));
        let first = serde_json::json!({ "day": day, "utcOffsetMinutes": offset });
        assert_eq!(report["first"], first, "{report}");
        assert_eq!((&report["day"], &report["utcOffsetMinutes"]), (&first["day"], &first["utcOffsetMinutes"]), "{report}");
        assert_eq!(report["same"], true, "{report}");
        assert_eq!(report["frozen"], true, "{report}");
        assert_eq!(report["keys"], serde_json::json!(["at", "day", "dayAt", "utcOffsetMinutes"]), "{report}");
        assert_eq!(report["setDay"]["name"], "TypeError", "{report}");
        assert_eq!(report["addField"]["name"], "TypeError", "{report}");
        assert_eq!(report["midnight"], midnight, "{report}");
        assert_eq!(report["firstOfLastMonth"], first_of_last_month, "{report}");
        assert_eq!(report["other"], serde_json::json!({ "name": "Error", "code": null, "message": "mine" }), "{report}");
    }
}
