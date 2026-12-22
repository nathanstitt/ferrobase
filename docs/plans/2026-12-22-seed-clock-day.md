# seed.clock day value Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development. Steps use checkbox (`- [ ]`) syntax.

**Goal:** `seed.clock` takes `fixed`, `today`, or a day `YYYY-MM-DD`. A day and `today` start the seed clock at 12:00:00.000 UTC of that day (not midnight). `fixed` stays `2026-01-01T00:00:00.000Z`. `ferrobase test-server` puts the seed clock's day and start in its ready line, so a test has its anchor day. TinyCld's seed work depends on it.

**Base:** origin/main 9ac16922. Spec: `docs/specs/2026-12-14-packages-4-design.md` (ruling 4 text at ~line 924, seed clock bullet ~563, ruling 30 ~762).

## Facts (checked on 9ac16922)
- `SeedStart` is `ferrobase-data/src/seed.rs:44-60`: `Fixed` | `Today`; `start_ms(system_now_ms)`: `Today` = UTC midnight (`div_euclid(DAY_MS) * DAY_MS`).
- `seed_start_of` (`crates/ferrobase/src/seed_settings.rs:31-38`) parses `fixed`/`today`, else `invalid_config` naming `seed.clock` and its source.
- `start_ms` is in the snapshot key (`seed_snapshot.rs` `snapshot_key`), so a different start makes a different key with no new code.
- `seed_snapshot::on_start_of` (:58-71) computes `start_ms` with `now_ms()` (system time).
- test-server's ready line: `test_server.rs:116-125` (`url`, `buildId`, `listeners`). `@ferrobase/client/testing` reads it (`client/src/testing.ts`, `launch`, `isReady`).
- Existing tests: `crates/ferrobase-data/tests/seed_source.rs:159` (Today = midnight), `crates/ferrobase/tests/seed_settings.rs:41-46`, `crates/ferrobase/tests/seed_run.rs:122` (R5: today = midnight).
- Docs: `README.md:1572`, `:1653`.

## Rulings (what — why — cost if wrong)
1. `SeedStart::Day(days)` where `days` is the count of days since 1970-01-01 (i64); `Today` and `Day` give `days * DAY_MS + NOON_MS` (`NOON_MS = 43_200_000`). — at UTC noon the date is the same calendar day from UTC−11 to UTC+11; no time zone in the key — a test in UTC±12 or more sees another local day.
2. Parse `YYYY-MM-DD` strictly: exactly 4-2-2 ASCII digits, month 1-12, day valid for the month with Gregorian leap years, year 1970-9999. Own code (no new crate; days-from-civil algorithm). A bad value is `invalid_config` that names `seed.clock` and its source, at start. — no date crate in `ferrobase-data` today — none.
3. The ready line of test-server gets `"seed": {"day": "YYYY-MM-DD", "startMs": <ms>}` only when the start seeds (the app has a seed); `day` is the UTC day of `startMs` (for `fixed`: `2026-01-01`). Field names: `seed.day`, `seed.startMs`. Plan test-e2e Task 3 adds `seed.env` and `seed.key` to the same object. `@ferrobase/client/testing`: `TestServer.seed?: { day: string; startMs: number }` (undefined when no seed). — the anchor of a spec is one read — none.
4. No compatibility path for the old `today` midnight (nothing is live).
5. Docs: README (1572, 1653), packages-4 spec ruling 4 text, seed clock bullet, ruling 30 note.

## Task 1: day value, noon, ready line
- [ ] Red tests first (each must fail on an assertion before the code changes):
  - `ferrobase-data` (`tests/seed_source.rs`): `SeedStart::Today.start_ms(t)` = UTC noon of t's UTC day (for t just after midnight and just before the next midnight); `SeedStart::Day(..)` for `2026-03-15` = `2026-03-15T12:00:00.000Z` ms; `Fixed` unchanged.
  - `crates/ferrobase/tests/seed_settings.rs`: `seed.clock=2026-03-15` parses to the day; `2024-02-29` accepted; bad values `2026-13-01`, `2026-02-30`, `2025-02-29`, `15-03-2026`, `2026-3-15`, `2026-03-15T00:00`, `noon`, `` (empty) refused with `invalid_config` and the text `seed.clock`.
  - Key change: two different day values give two different snapshot keys, the same value the same key (use the existing key test helpers in `seed_snapshot.rs` tests or `crates/ferrobase/tests/`).
  - `crates/ferrobase/tests/seed_run.rs` R5: update to noon.
  - test-server ready line: for the example app (has a seed) with `FERROBASE_SEED_CLOCK=2026-03-15`, the ready line has `seed.day == "2026-03-15"` and `seed.startMs == <that noon>`; a bad value makes the start exit non-zero with `seed.clock` in stderr. Use the existing test-server tests for the pattern (grep `test-server` in `crates/ferrobase/tests` and `client/tests/testing.test.ts`; pick the cheaper side, and say which in the report).
- [ ] Implement rulings 1-3.
- [ ] Mutation check: midnight in place of noon → the `today` and day tests fail; drop the day branch of the parser → day tests fail.
- [ ] Docs (ruling 5).
- [ ] fmt, one clippy on changed crates; commit.
