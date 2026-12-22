# Seed dates Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development. Steps use checkbox (`- [ ]`) syntax.

**Goal:** Generic seed dates, so that the seed data of each app stays fresh. A seed writes a moment as a short interval from the midnight of one anchor day (`ctx.clock.at('-1d')`, `+1d10m`, `+2h30m`) and a day-only value as an offset from the anchor day (`ctx.clock.dayAt({ months: -3, day: 1 })`). A test in Node computes the same value with the same code (`at('+1d10m', server.seed)` from `@ferrobase/client/seed`). TinyCld then deletes its own `lib/seed/seed-dates.ts` and `seed-anchor.ts`.

**Architecture:** One implementation: the plain ES module `client/src/seed-clock.js` (with `seed-clock.d.ts`). Node and the seed bundle import it through `@ferrobase/client/seed`. The engine embeds the same file (`include_str!`) as the internal module `ferrobase:seed-clock`, which only the runtime module `ferrobase:runtime` may import; `runSeed` builds `ctx.clock` from it. The anchor day is the UTC day of the start of the seed clock (`seed.clock`, PR #108). The new start-time setting `seed.utcOffsetMinutes` (-840..840, default 0) moves "midnight": midnight = UTC midnight of the anchor day minus the offset. The offset goes into `SeedOnStart`, `SeedRun`, `SeedRunInfo`, the snapshot key and the ready line (`"seed": {"day","startMs","utcOffsetMinutes"}`).

**Tech Stack:** Rust (edition 2024), QuickJS (rquickjs), TypeScript/JavaScript (`client/`, vitest, tsc).

**Base:** origin/main after PR #108 (seed-clock-day) merges. Written from #108's branch `seed-clock-day` (8b9fab43) and origin/main edffd40e (js-utc #109 merged: the engine is always UTC). Line numbers: the fact pass (below) fills them in against the base.

**Spec:** `docs/specs/2026-12-14-packages-4-design.md` section 15.6 (added by this plan's first commit).

## Requirements (owner, binding)

1. Most seeded dates are relative to one anchor day; fixed dates stay allowed.
2. The anchor is the UTC date of the seed clock.
3. A seeded MOMENT is a short interval from the anchor day's midnight: `-1d`, `+10m`, `+1d10m`, `+2h30m`. A sign is required, then `<n>d`, `<n>h`, `<n>m` in that order, each at most once. A day is 24 h. Round the result to the nearest minute. Refuse any other text with a clear error.
4. "Midnight" = UTC midnight of the anchor day minus `seed.utcOffsetMinutes` (integer, -840..840, default 0), given by the same input paths as `seed.clock`. It is part of the snapshot key and of the ready line `seed: { day, startMs, utcOffsetMinutes }`.
5. Day-only values: `ctx.clock.dayAt({ days | months | years, day })` gives `YYYY-MM-DD`; clamp month ends; handle 29 February. No local-time `Date` use anywhere.
6. A later run with a later clock rewrites the dated rows (`ctx.put`). Verify and test.
7. A Node test computes the same value with no private import: pure functions exported from a public module of `@ferrobase/client`, taking the ready line's `seed` object.

## Rulings (what — why — cost if wrong)

1. **One implementation in a plain JS file.** `client/src/seed-clock.js` (ES module, JSDoc) and `client/src/seed-clock.d.ts`. `client/src/seed.ts` re-exports it. The engine embeds the same file with `include_str!("../../../client/src/seed-clock.js")` as the module `ferrobase:seed-clock`. — Node and QuickJS can never disagree; no copy, no drift test. — A crate build that has no `client/` directory fails (nothing builds the crate outside the repository today; the fact pass checks).
2. **Public module: `@ferrobase/client/seed`.** Exports `at(interval, anchor)` and `dayAt(spec, anchor)`, and the types `SeedAnchor`, `DaySpec`, `SeedInterval`. — `/seed` has no Node import, so a seed bundle, a browser e2e spec and a Node test can all load it; `/testing` imports `node:child_process`. — A rename in TinyCld only.
3. **The anchor argument** is `{ day: string; utcOffsetMinutes: number }` (`SeedAnchor`). The ready line's `seed` object (`{day, startMs, utcOffsetMinutes}`) and `ctx.clock` both fit it. Each call checks it: `day` a real `YYYY-MM-DD` from 1970-01-01 to 9999-12-31 (the rule of `day_of_text`), the offset an integer from -840 to 840. — a test passes `server.seed` as is. — none.
4. **Interval grammar.** At most 32 characters. `^[+-](\d{1,6}d)?(\d{1,6}h)?(\d{1,6}m)?$` with at least one part; leading zeros allowed; no space; hours above 23 and minutes above 59 allowed (it is an interval, not a clock time). The result is `Date.UTC(anchor day) - utcOffsetMinutes*60000 + sign*(d*86400000 + h*3600000 + m*60000)` in integer ms, the value form of a `date` field. Each part is a whole number of minutes, so the result is always a whole minute: the "round to the nearest minute" of requirement 3 holds by construction, and a test asserts `result % 60000 === 0`. Error text names the text and the grammar, for example `seed date: "+1h2d" is not an interval: a sign, then <n>d, <n>h, <n>m in this order, each at most once (example "+1d10m")`. — six digits keep every product exact in a double; 999,999 days is 2,738 years. — a seed that needs more digits writes a fixed date.
5. **`dayAt` forms** (requirement 5). Exactly one of:
   - `{ days }`: the anchor day plus `days` (integer, |days| ≤ 3,660,000).
   - `{ months, day? }`: the month `months` (integer, |months| ≤ 120,000) after the anchor's month; `day` is 1..31 or `'end'`, default the anchor's day; a day above the month's last day becomes the last day (31 → 30 April, 29/30/31 → 28 or 29 February).
   - `{ years, month?, day? }`: the year `years` (integer, |years| ≤ 10,000) after the anchor's year; `month` 1..12, default the anchor's month; `day` as above, default the anchor's day, clamped (29 February in a common year becomes 28 February).
   A result year outside 1..9999 is an error. Another field, a mix of forms, a non-integer or an out-of-range value is an error that names the field. — the owner asked for clamping (TinyCld refused day 29-31); `month` in the years form gives "15 August two years ago". — an extra optional field to remove if unwanted.
6. **Arithmetic** is integer only (H. Hinnant's days-from-civil and civil-from-days, as `ferrobase-data/src/seed.rs`), with no `Date` at all in `seed-clock.js`. — no time zone can enter; the same algorithm as the Rust parser. — none.
7. **Tamper-proof at call time.** `seed-clock.js` reads no global and no prototype method when a function runs: only operators, `typeof`, string indexing, `.length`, `for...in` over the spec, and `RangeError`/`TypeError` captured at module load. A test replaces `Math`, `Number`, `String.prototype.*`, `Object.keys`, `RegExp.prototype.exec` after the import and gets the same results. — the server runtime keeps this rule for its own helpers (`prelude.js` captures intrinsics); seed code runs in the same realm. — none.
8. **Errors.** `seed-clock.js` throws `RangeError` (bad value) or `TypeError` (wrong type). `ctx.clock` turns each into `FerrobaseError('invalid_seed_date', message)`, so a failed seed has a stable code. — Node callers get plain JS errors. — a second code to rename.
9. **`ctx.clock`** is a frozen object: `day` (the anchor, `YYYY-MM-DD`), `utcOffsetMinutes`, `at(interval, day?)` (the optional `day` replaces the anchor day, the offset stays: "10:00 on the first of last month" is `ctx.clock.at('+10h', ctx.clock.dayAt({ months: -1, day: 1 }))`), `dayAt(spec)`. It is the same for the whole run: it does not tick with `Date`. For `seed.clock = fixed` the day is `2026-01-01`. — one anchor for all packages of a run. — none.
10. **The anchor travels in `SeedRunInfo`** as `clock: SeedClockInfo { day: String, utc_offset_minutes: i16 }`; `pool.run_seed` adds `"clock": {"day","utcOffsetMinutes"}` to the call input. The Rust `SeedContext` (`ferrobase-packages/src/rust_package.rs`) gets `clock_day()` and `utc_offset_minutes()`; Rust packages get no `at`/`dayAt` (no Rust package seeds dated rows today). — one carrier, no new state. — a Rust package that needs dated rows adds a Rust helper and runs the shared case table against it.
11. **The module `ferrobase:seed-clock`.** The resolver permits it only when the importer is `ferrobase:runtime`; the loader declares it from the embedded text. An entry, a chunk or an instance module that imports it is refused like any other unknown name. — no new surface for server code (it imports `@ferrobase/client/seed`, which bundles its own copy). — none.
12. **`seed.utcOffsetMinutes`.** A `KeySpec` beside `seed.clock` (`Place::Start`, `Level::Org`), so it has exactly the paths of `seed.clock` (env `FERROBASE_SEED_UTC_OFFSET_MINUTES`, `.env`, `[seed] utcOffsetMinutes`, `ferrobase.seed.utcOffsetMinutes`, and whatever flag path `seed.clock` has). Parse: optional `-`/`+`, then digits, -840..840; else `invalid_config` that names the key and its source. Default 0. — the owner's "same input paths". — none.
13. **The snapshot key** gets the offset as its own input (with a separator, like the other inputs), so offsets 0 and 60 give two keys. — a restored snapshot must have the dates that the offset gives. — none.
14. **The ready line** always has `utcOffsetMinutes` in `seed` when it has `seed`. `@ferrobase/client/testing` `SeedStart` gets `utcOffsetMinutes: number` (required) and refuses a line where it is missing or not an integer in range. — a test passes `server.seed` to `at`. — none (nothing is live).
15. **Rerun.** A later in-place run (`ferrobase seed` or the dev reseed path the fact pass names) with a later clock gives new values; `ctx.put` updates owned rows whose fields changed (`sameFields`), and a run with the same clock changes nothing. No new code is expected; Task 4 proves it. — requirement 6. — if a path keeps an old anchor, Task 4 fails and the fix goes into this plan.
16. **Client version pairing.** The runtime uses the binary's copy; a seed bundle and a Node test use the app's installed `@ferrobase/client`. They agree when the versions match, as for `formatVersion`. — one file, no protocol. — an app with a mismatched client could see a different grammar; release notes mention a grammar change.
17. **No backward compatibility** (nothing is live): `SeedStart` of the testing module changes shape in place.

## Security checklist (every implementer brief carries it; every review checks it)

- Threads and races: no new process-wide state; `seed-clock.js` has no module state; `ctx.clock` is built per call and frozen.
- Scope and authority: `ferrobase:seed-clock` importable only by `ferrobase:runtime` (resolver test); `ctx.clock` exists only in a seed call; the anchor comes from Rust (`SeedRunInfo`), never from JS.
- Limits: interval ≤ 32 characters and ≤ 6 digits a part; `dayAt` bounds per ruling 5; result year 1..9999; offset -840..840; ready line values checked by the client.
- Fail closed: a bad setting stops the start (`invalid_config`, key and source named, no value echoed); a bad interval or spec throws, the seed fails, and its transaction rolls back.
- Durability: the offset is in the snapshot key; an in-place rerun rewrites dated rows only through `ctx.put` (owned rows only).
- Descriptors and temp files: tests use `private_tempdir` (0700); no new file in production code.
- No `unsafe`, no unwrap/expect on production paths, no SQL text from a variable, no raw spawn.
- Call-time tamper: ruling 7 test.

## Facts to check (the fact pass fills this in on the base commit)

- [ ] `client/src/seed.ts` is bundled into server code by the build (a seed that imports `defineSeed` gets its code); a runtime import from `./seed-clock.js` bundles too.
- [ ] `client/tsconfig.json` resolves `./seed-clock.js` types from `seed-clock.d.ts` (no `allowJs`); `vitest` imports the `.js`.
- [ ] Nothing builds `ferrobase-js` without `client/` (Docker context, `cargo package`, vendored copy).
- [ ] The engine's declare order and the loader: where the runtime module is declared, and how a second internal module is declared/loaded (`resolver.rs`, `engine.rs`/`runtime.rs`).
- [ ] Where `SeedRunInfo` is built (`seed_run.rs` ~407, `rust_package.rs`, tests `seed_call.rs` 245, `seed_put.rs` 146) and every place `start_ms` of a seed flows (`seed_snapshot.rs` `on_start_of`, `key_of`/`snapshot_key`, `seed_run.rs` ~1066, `dev/mod.rs`, `instance.rs` ready line, `test_server.rs`).
- [ ] The flag path of `seed.clock`, if any, and the env name rule for `seed.utcOffsetMinutes` (camelCase to `FERROBASE_SEED_UTC_OFFSET_MINUTES`?).
- [ ] The in-place rerun paths (requirement 6): `ferrobase seed` on a seeded dir (`database_not_empty`?), `ferrobase dev --seed`, the dev reseed on a seed change. Which one reruns seeds on existing rows.
- [ ] The test harness for a real seed in QuickJS (`crates/ferrobase-js/tests/seed_call.rs`, `seed_put.rs`) and for a real end-to-end seed (`crates/ferrobase/tests/seed_command.rs`, `seed_run.rs`, `test_server.rs`, `client/tests/testing.test.ts` with a real binary?).
- [ ] README lines of the seed clock (~1575) and the seed context list (~1587); `client/README.md` seed part.

## Task 1: the shared clock module (Node)

**Files:** create `client/src/seed-clock.js`, `client/src/seed-clock.d.ts`, `client/tests/seed-clock.test.ts`, `client/tests/fixtures/seed-clock-cases.json`; modify `client/src/seed.ts`.

- [ ] Write `client/tests/fixtures/seed-clock-cases.json`: `{ "at": [{ "anchor": {"day","utcOffsetMinutes"}, "interval", "ms" }], "dayAt": [{ "anchor", "spec", "day" }], "atErrors": [{ "interval", "match" }], "dayAtErrors": [{ "spec", "match" }] }`. Hand-computed expected values (each checked against `Date.UTC` once while writing). At least: `+0m`, `-1d`, `+10m`, `+1d10m`, `+2h30m`, `+90m`, `-0d`, `+999999d`, offsets 0, 60, -300, 330, 345, 840, -840 (midnight moves to the day before for a positive offset); `dayAt` for each form across 2027-01-31 (→ Feb 28), 2028-01-31 (→ Feb 29), 2028-02-29 `{years:1}` (→ 2029-02-28), `{years:-4}` (→ 2024-02-29), `{months:-1, day:'end'}` from 2027-03-31, `{months:-13, day:31}` from 2027-01-15, `{months:1, day:1}` from 2027-12-31, `{years:-2, month:8, day:15}`, `{days:-1}` from 2028-03-01, `{days:0}`, year-end and 1970/9999 edges. Errors: `1d` (no sign), `+`, `+1h2d`, `+1d1d`, `+1d 2h`, `+1.5h`, `+1234567m`, `+1D`, `+1w`, `""`, a 33-character text, a number in place of text; specs `{}`, `{days:1, months:1}`, `{days:1.5}`, `{days:NaN}`, `{months:1, day:0}`, `{months:1, day:32}`, `{years:1, month:13}`, `{years:1, other:1}`, `{days: 3_660_001}`, a result year 10000; bad anchors `2027-02-30`, `27-01-15`, offset 841, offset 1.5.
- [ ] Red: `client/tests/seed-clock.test.ts` runs the table with `at`/`dayAt` imported from `@ferrobase/client/seed`, inside `describe.each` of 8 zones (`UTC`, `Pacific/Auckland`, `America/Los_Angeles`, `Asia/Kolkata`, `Pacific/Chatham`, `America/St_Johns`, `Pacific/Kiritimati`, `Pacific/Pago_Pago`); each zone block first asserts that `process.env.TZ` applies (January/July `getTimezoneOffset` values), then runs the table, then a sweep: every anchor day of 2023-01-01..2029-12-31 × offsets {0, 60, -480} × ~16 intervals and ~30 `dayAt` specs, compared with an independent reference written in the test with `Date.UTC`/`getUTC*` (≈127k cases); every `at` result is a whole minute. Plus the tamper test of ruling 7. Run: it fails (no module).
- [ ] Implement `seed-clock.js` per rulings 3-8; `.d.ts` with `SeedAnchor`, `DaySpec` (union of the three forms), `SeedInterval` (`` `${'+' | '-'}${string}` ``); re-export from `seed.ts`.
- [ ] Green under the default zone; also run `TZ=Pacific/Chatham pnpm vitest run tests/seed-clock.test.ts` once.
- [ ] Mutation checks (each must fail a test, then revert): no clamp in `months`; `+` in place of `-` for the offset; local `Date` in place of the integer day count (`new Date(y, m, d)`); accept `h` before `d`; drop the 29-February clamp of `years`.
- [ ] `pnpm typecheck` in `client/`; commit.

## Task 2: `seed.utcOffsetMinutes`, the key and the ready line

**Files:** `crates/ferrobase/src/seed_settings.rs`, `seed_snapshot.rs`, `seed_run.rs`, `instance.rs`, `test_server.rs`, `dev/mod.rs` (as the fact pass finds), `client/src/testing.ts`; tests `crates/ferrobase/tests/seed_settings.rs`, the `seed_snapshot.rs` unit tests, a test-server ready-line test, `client/tests/testing.test.ts`.

- [ ] Red: settings parse 0 (default), -840, 840, `+60`, from env and from `package.json`; refuse 841, -841, `1.5`, `abc`, empty, with `invalid_config` naming `seed.utcOffsetMinutes` and its source. Key: offsets 0 and 60 give two keys, the same offset the same key. Ready line of a seeded test-server with `FERROBASE_SEED_UTC_OFFSET_MINUTES=-300` has `seed.utcOffsetMinutes == -300`; with none, `0`. Client: `ready_line_seed_is_read` gets `utcOffsetMinutes`; a line without it, or with 900 or 1.5, is refused.
- [ ] Implement (rulings 12-14): `seed_utc_offset_of`; `SeedOnStart.utc_offset_minutes`; `SeedRun` gets it; key input; ready line.
- [ ] Mutation: drop the offset from the key → key test fails; drop the range check → refuse tests fail.
- [ ] fmt, clippy on `ferrobase`; client typecheck; commit.

## Task 3: `ctx.clock` in the seed runtime

**Files:** `crates/ferrobase-js/src/seed.rs` (`SeedRunInfo`, `SeedClockInfo`), `pool.rs` (input JSON), `resolver.rs` and the engine declare/load site, a new `crates/ferrobase-js/src/seed_clock.rs` (the `include_str!` and the module name), `server_module.js` (`runSeed`), `crates/ferrobase/src/seed_run.rs` (build the info), `crates/ferrobase-packages/src/rust_package.rs` (accessors), `client/src/seed.ts` (`SeedContext.clock`), tests in `crates/ferrobase-js/tests/seed_call.rs` (or a new `seed_clock.rs` test file in the existing test binary), resolver unit tests.

- [ ] Red: a QuickJS seed test runs every row of `client/tests/fixtures/seed-clock-cases.json` (embedded in the test with `include_str!`) through `ctx.clock` for the table's own anchors (`ctx.clock.at(interval, day)` covers other days; the offset comes from `SeedClockInfo`, so the test groups rows by offset and runs one seed per offset) and through the error rows; it compares results and `invalid_seed_date` codes with the table. A second test: `ctx.clock.day`/`utcOffsetMinutes` equal the info; `ctx.clock` is frozen; `ctx.clock` does not change after `Date.now()` reads. Resolver tests: `ferrobase:runtime` may import `ferrobase:seed-clock`; an entry, a chunk and an instance may not. Rust `SeedContext::clock_day()` test in the fbtest package path.
- [ ] Implement rulings 9-11.
- [ ] Mutation: let any base import `ferrobase:seed-clock` → resolver test fails; pass `utcOffsetMinutes` 0 always → table test fails.
- [ ] fmt, clippy on `ferrobase-js`, `ferrobase-packages`, `ferrobase`; commit.

## Task 4: a later clock rewrites the dated rows; end to end with Node

**Files:** tests in `crates/ferrobase/tests/` (the seed command / seed run harness the fact pass names) and one real-binary client test.

- [ ] Red: an app fixture whose seed puts a row with `due: ctx.clock.at('+1d10m')`, `start: ctx.clock.dayAt({ months: -3, day: 1 })` and `anchor: ctx.clock.day`. Run 1 with `seed.clock=2026-03-15`, offset 60; run 2 in place with `2026-04-02`, offset 60: the row has the new values and a new `_version`; run 3 with the same clock as run 2: no new `_version`. A run with offset -300 moves `due` by 6 h and leaves the day fields. Each expected value comes from `at`/`dayAt` semantics written as literal numbers in the test.
- [ ] Red: a real-binary test (test-server of a fixture app with `FERROBASE_SEED_CLOCK=2027-02-28`, offset 330) reads the seeded row and asserts `row.due === at('+1d10m', server.seed)` and `row.start === dayAt({ months: -3, day: 1 }, server.seed)`, with `at`/`dayAt` from `@ferrobase/client/seed`.
- [ ] Fix whatever the red tests find (expected: nothing beyond Tasks 1-3; ruling 15).
- [ ] Mutation: make `runSeed` read the anchor from the first run only (cache) → rerun test fails.
- [ ] Commit.

## Task 5: docs

- [ ] README: the seed clock paragraph (requirement text, the setting, the ready line field) and the seed context list (`ctx.clock`); an example seed with `ctx.clock.at` and `dayAt`; the Node use (`at('+1d10m', server.seed)`).
- [ ] `client/README.md` if it lists `@ferrobase/client/seed` exports.
- [ ] Spec 15.6 already in place (first commit); update it if a ruling changed during work.
- [ ] Commit.

## SDD ledger

| Item | State | Commits | Notes |
|---|---|---|---|
| Plan + spec 15.6 | done | | |
| Fact pass | | | |
| Task 1 | | | |
| Task 2 | | | |
| Task 3 | | | |
| Task 4 | | | |
| Task 5 | | | |
| Final review | | | |
| PR | | | |
