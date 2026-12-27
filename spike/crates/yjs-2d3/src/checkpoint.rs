//! Task 4h (ruling 30): S4 again, with a controlled WAL checkpoint, on y-octo with the production limits (`octo-prod`).
//!
//! The workload and the stall analysis are S4's (`load.rs`, `stalls.rs`): 100 rooms typing, row writes each 5 ms,
//! search writes each 20 ms, one compaction of the 17 MB room at 60 s; 10 s warm-up, 120 s measured.
//!
//! Three arms:
//! - `control`: SQLite's auto-checkpoint of 1,000 frames in the commit of the one writer, as S4;
//! - `controlled-passive`: the writer connection has `PRAGMA wal_autocheckpoint = 0` (read back before and after the
//!   load), so no commit of the writer runs a checkpoint; a checkpoint task with its own connection runs
//!   `PRAGMA wal_checkpoint(PASSIVE)` after a commit that leaves at least 1,000 frames in the WAL (the WAL hook gives
//!   the count and asks with a `try_send`, which never waits). A PASSIVE checkpoint takes no write lock, so the writer
//!   never waits for it; but SQLite resets the WAL only when a write starts after all frames are copied, which a
//!   writer that never pauses does not give (the smoke runs of step 1);
//! - `controlled-restart` (fix round 1): as `controlled-passive`, and when the WAL has at least [`RESTART_FRAMES`]
//!   frames the task runs `PRAGMA wal_checkpoint(RESTART)`, so that the next write resets the WAL. The writer waits for
//!   it: each RESTART is listed with the blocked BEGIN, the latency of the appends that arrived in it, and whether it
//!   waited for a write that ran at its start (fix round 2).
//!
//! One run (`--run n`) is one process with one run of each arm. The arm order turns with the run (run 1: control,
//! passive, restart; run 2: passive, restart, control; run 3: restart, control, passive), because a warm process helps
//! the later arms. A timed run is refused on a machine that is not Linux, and starts only with no other build and a
//! load average of at most 12.0.
use std::process::ExitCode;
use std::time::Duration;

use crate::engine::{Engine, OctoProd};
use crate::load::{
    BATCH_INTERVAL, CONTROLLED_FRAMES, LoadConfig, LoadRun, RESTART_FRAMES, ROOMS, ROW_INTERVAL, SEARCH_INTERVAL, WORKBOOK_CELLS, describe,
    finish, load_run, part_name, workbook_state,
};
use crate::machine_load;
use crate::report::{self, mib, ms};
use crate::room::RoomEngine;
use crate::scratch::Scratch;

/// The largest 1-minute load average at the start of a timed run (Task 4g rules, ruling 6).
const START_LOAD_MAX: f64 = 12.0;
/// The WAL ceiling of `ferrobase-data` (the stop round, fact B1; also `journal_size_limit`).
const CEILING: u64 = ferrobase_data::DEFAULT_WAL_CEILING;
/// The prefix of the line that gives the numbers of one arm of one run to `report s4-checkpoint`:
/// `S4CPRUN\t<machine>\t<engine>\t<arm>\t<run>\t<position in the run>\t<p50>\t<p99>\t<max>\t<commit p99>\t
/// <WAL file max bytes>\t<WAL max bytes by frames>\t<checkpoints>\t<RESTART checkpoints>\t<largest append latency of
/// the appends that arrived during a RESTART>\t<valid>\t<ended early>\t<failed checks>` (microseconds; valid and ended
/// early 0 or 1).
const CP_RUN: &str = "S4CPRUN\t";
/// The count of numbers after the machine, the engine and the arm.
const CP_NUMBERS: usize = 14;

/// The limits of this measurement, one line each, in each part (controller, fix rounds 1 and 2).
const LIMITS: &str = "Limits of this measurement:\n\
- The channel from the WAL hook to the checkpoint task is a static (`CHECKPOINT_SIGNAL`), because the WAL hook of rusqlite 0.37 takes a `fn` pointer with no data; accepted for the spike only, and Task 6 must not copy it (no process-wide state).\n\
- The proof that the writer runs no checkpoint rests on a rule of SQLite: `sqlite3_wal_hook` replaces the hook of `sqlite3_wal_autocheckpoint` (the auto-checkpoint is itself a WAL hook), and the last call wins. So each arm sets `wal_autocheckpoint` before the spike's hook goes on; with the hook on, only the hook can checkpoint in a commit, and it counts each one: the check is that the writer's commits ran 0. SQLite reads `wal_autocheckpoint` as 0 while the spike's hook is on, so the read-back after the load is 0 in every arm and proves nothing alone.\n\
- A run with more than 3,000 checkpoints lists one line per second and the 20 longest, not each checkpoint; each RESTART is listed in full.\n\
- The stop round of the WAL ceiling (fact B1) is read from the WAL file size, not seen: a round can start only after a commit that finds the file above the ceiling.\n\
- The load ends early when the WAL file passes 1 GiB (the 2 GiB probe rule); such a run has a shorter window, no compaction if the cut came first, and its WAL row fails. Its arm row says \"ended early\", and its latencies are kept out of the ranges over the runs.\n\
- At a RESTART from s to e: (a) the blocked BEGIN is the largest `began - called` of a Yjs append transaction called before e that began after s; the BEGIN of a row write is inside `Database::write` and is not timed. (b) is the largest latency, from the arrival, of the appends that arrived in [s, e]; it holds the queue behind the writer too, not only the RESTART. (c) says whether a write ran at s; then the RESTART first waited for it (busy handler), and its time holds that wait. None of these is a wait measured inside SQLite. The S4CPRUN number and the range over the runs are (b), of each RESTART of the run, the warm-up too.\n\n";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Arm {
    Control,
    Passive,
    Restart,
}

const ARMS: [Arm; 3] = [Arm::Control, Arm::Passive, Arm::Restart];

impl Arm {
    fn name(self) -> &'static str {
        match self {
            Arm::Control => "control",
            Arm::Passive => "controlled-passive",
            Arm::Restart => "controlled-restart",
        }
    }
}

/// The arms of run `run`, in order: the list turns by one with each run.
fn order(run: u32) -> [Arm; 3] {
    let shift = usize::try_from(run.saturating_sub(1)).unwrap_or(0) % ARMS.len();
    std::array::from_fn(|i| ARMS[(i + shift) % ARMS.len()])
}

/// The stop round of the WAL ceiling (fact B1) in one run, from the WAL file size: `WalCeiling::after_commit` starts
/// a round only after a commit that finds the file above the ceiling.
fn stop_round(wal_max: u64) -> String {
    if wal_max <= CEILING {
        format!(
            "no stop round could start: the WAL file stayed at or below the ceiling (largest {} <= {}), so no commit, Yjs-only or not, started one",
            mib(wal_max),
            mib(CEILING)
        )
    } else {
        format!(
            "the WAL file went above the ceiling (largest {} > {}): a commit with a sequence (a row write) can have started a round; a Yjs-only commit does not call `after_commit` (B1, read in the code), which the spike does not observe",
            mib(wal_max),
            mib(CEILING)
        )
    }
}

fn arm_text(arm: Arm, position: usize, run: &LoadRun) -> String {
    let mut text = describe(&format!("{} (position {position} of the run)", arm.name()), run);
    for (when, value) in &run.autocheckpoint {
        text.push_str(&format!("- PRAGMA wal_autocheckpoint of the writer, {when}: {value}\n"));
    }
    text.push_str(&format!(
        "- Checkpoints: {} by the writer's commits, {} by the checkpoint task ({} RESTART). Largest WAL after a commit: {} frames, {} ({} bytes; the ceiling is {}). Largest WAL file: {}.\n",
        run.writer_checkpoints,
        run.task_checkpoints,
        run.restart_lines.len(),
        run.wal_frames_max,
        mib(run.wal_frames_bytes),
        run.wal_frames_bytes,
        mib(CEILING),
        mib(run.wal_max)
    ));
    text.push_str(&format!("- Stop round of the WAL ceiling (fact B1): {}\n", stop_round(run.wal_max)));
    if arm == Arm::Restart {
        text.push_str(&format!(
            "- Each RESTART checkpoint (s from the window start), {} in all; the largest (b), append latency of an append that arrived during a RESTART, {}:\n",
            run.restart_lines.len(),
            ms(run.restart_append_max)
        ));
        for line in &run.restart_lines {
            text.push_str(&format!("  - {line}\n"));
        }
    }
    text.push_str(&format!("- The checkpoints (s from the window start), {} in all:\n", run.writer_checkpoints + run.task_checkpoints));
    for line in &run.checkpoint_lines {
        text.push_str(&format!("  - {line}\n"));
    }
    text.push('\n');
    text
}

fn s4_checkpoint<E: RoomEngine>(run: u32) -> Result<(), String> {
    let part = part_name(E::NAME, "run", &[run]);
    if !report::smoke() {
        if report::machine_kind() != "linux" {
            return Err(format!("refused: a timed run of s4-checkpoint {part} runs only on Linux (use --smoke here)"));
        }
        machine_load::require_start(&format!("s4-checkpoint {part}"), START_LOAD_MAX)?;
    }
    let scratch = Scratch::new(&format!("s4-checkpoint-{part}"))?;
    let mut text = report::part_header("S4 checkpoint", &part, scratch.path());
    let big = workbook_state(WORKBOOK_CELLS);
    let (warm, window) =
        (report::window(Duration::from_secs(10), Duration::from_secs(1)), report::window(Duration::from_secs(120), Duration::from_secs(4)));
    let arms = order(run);
    text.push_str(&format!(
        "Engine {} (the production `ReadLimits`). {ROOMS} rooms typing ({BATCH_INTERVAL:?} per batch per room), rows each {ROW_INTERVAL:?}, search rows each {SEARCH_INTERVAL:?}, 17 MB room {} bytes, {warm:?} warm-up, {window:?} measured. Latency from the arrival at the queue to the commit return. The controlled arms: a PASSIVE checkpoint on the task's own connection after a commit that leaves at least {CONTROLLED_FRAMES} frames; `controlled-restart` also runs a RESTART checkpoint at {RESTART_FRAMES} frames.\n\nArm order of this run: {}.\n\n{LIMITS}",
        E::NAME,
        big.len(),
        arms.iter().map(|a| a.name()).collect::<Vec<_>>().join(", ")
    ));
    let mut tail = String::new();
    for (index, arm) in arms.into_iter().enumerate() {
        let dir = scratch.fresh(&format!("{}-{run}", arm.name()))?.join("db");
        let config = LoadConfig {
            warm,
            window,
            rows: true,
            big: Some(big.clone()),
            full: false,
            controlled: arm != Arm::Control,
            restart_frames: (arm == Arm::Restart).then_some(RESTART_FRAMES),
        };
        let result = load_run::<E>(&dir, &config)?;
        text.push_str(&arm_text(arm, index + 1, &result));
        let failed = result.checks.len() + result.errors.len() + usize::from(result.appends.count == 0);
        let valid = result.record.not_valid().is_none() && report::machine_kind() == "linux";
        let numbers = format!(
            "run {run}: p50 {} / p99 {} / max {} (commit p99 {}); WAL file max {}, by frames {}; RESTART {} (largest append latency of an append that arrived during a RESTART {}){}",
            ms(result.appends.p50),
            ms(result.appends.p99),
            ms(result.appends.max),
            ms(result.commits.p99),
            mib(result.wal_max),
            mib(result.wal_frames_bytes),
            result.restart_lines.len(),
            ms(result.restart_append_max),
            result.cut.as_ref().map_or_else(String::new, |cut| format!("; LOAD ENDED EARLY: {cut}"))
        );
        let value = if failed > 0 {
            format!("FAIL (checks or errors: {failed}); {numbers}")
        } else if result.cut.is_some() {
            // The WAL went past the cut, so far past the ceiling: the S4 rule fails, whatever the latencies.
            format!("FAIL (ended early: the WAL file passed the cut); {numbers}")
        } else if !valid {
            format!("not valid (not Linux, or R5); numbers, information only: {numbers}")
        } else {
            machine_load::gate(&[&result.record], &numbers, &numbers)
        };
        tail.push_str(&format!(
            "{CP_RUN}{}\t{}\t{}\t{run}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{failed}\n",
            report::machine_kind(),
            E::NAME,
            arm.name(),
            index + 1,
            result.appends.p50,
            result.appends.p99,
            result.appends.max,
            result.commits.p99,
            result.wal_max,
            result.wal_frames_bytes,
            result.writer_checkpoints + result.task_checkpoints,
            result.restart_lines.len(),
            result.restart_append_max,
            u8::from(valid),
            u8::from(result.cut.is_some())
        ));
        tail.push_str(&report::verdict(
            &format!("S4 checkpoint, arm {}: p50 / p99 / max append latency per run", arm.name()),
            E::NAME,
            &value,
        ));
    }
    // The rows over all the runs of all the parts are made by `yjs-2d3 report s4-checkpoint`.
    text.push_str(&tail);
    report::write_part("s4-checkpoint", &part, &text)?;
    Ok(())
}

pub fn run(engine: &str, run: u32) -> ExitCode {
    // Ruling 30: y-octo with the production limits only; yrs does not run.
    let result = if !(1..=3).contains(&run) {
        Err(format!("run {run}: a run is 1, 2 or 3"))
    } else if engine == OctoProd::NAME {
        s4_checkpoint::<OctoProd>(run)
    } else {
        Err(format!("unknown engine {engine}: s4-checkpoint runs only {}", OctoProd::NAME))
    };
    finish("s4-checkpoint", result)
}

/// The introduction of `results/s4-checkpoint.md`; the frame counts come from the constants of the arms.
pub fn intro() -> String {
    format!(
        "# S4 with a controlled WAL checkpoint (plan Task 4h, ruling 30; spec 20 row S4)\n\nThe workload and the stall analysis are S4's (100 rooms typing, row writes each 5 ms, search writes each 20 ms, one compaction of a 17 MB room at 60 s; 10 s warm-up, 120 s measured), on y-octo with the production limits (`octo-prod`). Three arms: `control` (SQLite's auto-checkpoint of 1,000 frames in the commit of the one writer, as S4); `controlled-passive` (the writer connection has `PRAGMA wal_autocheckpoint = 0`, read back before and after the load; a checkpoint task with its own connection runs `PRAGMA wal_checkpoint(PASSIVE)` after a commit that leaves at least {CONTROLLED_FRAMES} frames in the WAL, asked by the WAL hook with a send that never waits); `controlled-restart` (the same, and `PRAGMA wal_checkpoint(RESTART)` when the WAL has at least {RESTART_FRAMES} frames, so that the next write resets the WAL; the writer waits for each RESTART, the controlled stall). `controlled-passive` is kept as the evidence that PASSIVE alone does not hold the ceiling (controller, fix round 1).\n\nEach run is one process with one run of each arm; the arm order turns (run 1: control, passive, restart; run 2: passive, restart, control; run 3: restart, control, passive). A timed run is refused on a machine that is not Linux and starts only with no other build and a load average of at most {START_LOAD_MAX:.1}; R5 marks a run not valid when another build runs or the load average goes over half the cores. Each part gives the limits of the measurement, one line each.\n\nNo bound for the max exists yet: the controller sets it from these numbers (plan Task 4h, Step 5)."
    )
}

/// The rows over all the parts (`S4CPRUN` lines): for each arm the latencies, the WAL and the row S4 rule of today
/// (p99 <= 100 ms, WAL < 256 MiB); for each controlled arm its WAL against the control; the stop round of each arm. A
/// row gives a verdict only when runs 1, 2 and 3 of the arm are each there once and valid; a failed check makes it
/// FAIL.
pub fn overall(texts: &[String]) -> Vec<String> {
    use std::collections::BTreeMap;
    /// Arm -> the numbers of each line.
    type Arms = BTreeMap<String, Vec<Vec<u64>>>;
    // (machine, engine) -> the arms.
    let mut groups: BTreeMap<(String, String), Arms> = BTreeMap::new();
    for line in texts.iter().flat_map(|t| t.lines()) {
        let Some(rest) = line.strip_prefix(CP_RUN) else { continue };
        let fields: Vec<&str> = rest.split('\t').collect();
        let numbers: Option<Vec<u64>> = fields.iter().skip(3).map(|f| f.parse().ok()).collect();
        if let (Some(machine), Some(engine), Some(arm), Some(numbers)) = (fields.first(), fields.get(1), fields.get(2), numbers)
            && numbers.len() == CP_NUMBERS
        {
            groups.entry(((*machine).to_string(), (*engine).to_string())).or_default().entry((*arm).to_string()).or_default().push(numbers);
        }
    }
    // [run, position, p50, p99, max, commit p99, WAL file, WAL frames bytes, checkpoints, restarts, append latency in a
    // RESTART, valid, ended early, checks]
    const VALID: usize = 11;
    const CUT: usize = 12;
    const CHECKS: usize = 13;
    // The WAL file size: the value that the stop round reads, and the S4 rule of today.
    let wal_of = |runs: &[Vec<u64>]| runs.iter().map(|r| r[6]).max().unwrap_or(0);
    let frames_of = |runs: &[Vec<u64>]| runs.iter().map(|r| r[7]).max().unwrap_or(0);
    let mut rows = Vec::new();
    for ((machine, engine), arms) in groups {
        // (complete and valid, failed checks) of each arm.
        let mut state: BTreeMap<&str, (bool, u64)> = BTreeMap::new();
        for (arm, runs) in &arms {
            let mut ids: Vec<u64> = runs.iter().map(|r| r[0]).collect();
            ids.sort_unstable();
            let ids_text = ids.iter().map(u64::to_string).collect::<Vec<_>>().join(",");
            let invalid = runs.iter().filter(|r| r[VALID] == 0).count();
            let checks: u64 = runs.iter().map(|r| r[CHECKS]).sum();
            // A run that ended early has a shorter window: its latencies stay out of the ranges.
            let early: Vec<String> = runs.iter().filter(|r| r[CUT] != 0).map(|r| r[0].to_string()).collect();
            let full: Vec<&Vec<u64>> = runs.iter().filter(|r| r[CUT] == 0).collect();
            let range = |i: usize| match (full.iter().map(|r| r[i]).min(), full.iter().map(|r| r[i]).max()) {
                (Some(low), Some(high)) => format!("{} to {}", ms(low), ms(high)),
                _ => "none (each run ended early)".to_string(),
            };
            let p99 = full.iter().map(|r| r[3]).max().unwrap_or(0);
            let wal = wal_of(runs);
            let early_text = if early.is_empty() {
                String::new()
            } else {
                format!("ENDED EARLY: runs {} (the WAL file passed the cut; their latencies are not in the ranges); ", early.join(","))
            };
            let numbers = format!(
                "{early_text}runs {ids_text}: p50 {}; p99 {} (worst {}); max {}; commit p99 {}; WAL max {} (by frames {}); checkpoints per run {}; RESTART per run {}, largest append latency of an append that arrived during a RESTART {}",
                range(2),
                range(3),
                ms(p99),
                range(4),
                range(5),
                mib(wal),
                mib(frames_of(runs)),
                runs.iter().map(|r| r[8].to_string()).collect::<Vec<_>>().join(", "),
                runs.iter().map(|r| r[9].to_string()).collect::<Vec<_>>().join(", "),
                range(10)
            );
            let verdict = if early.is_empty() && p99 <= 100_000 && wal < CEILING {
                format!("pass ({numbers}; p99 <= 100 ms, WAL < 256 MiB; the max has no bound yet)")
            } else {
                format!("FAIL ({numbers})")
            };
            let complete = ids == [1, 2, 3];
            state.insert(arm, (complete && invalid == 0, checks));
            let value = if checks > 0 {
                format!("FAIL (failed checks or errors: {checks}); {numbers}")
            } else if !complete {
                format!("no data (incomplete: need 1,2,3 once each, have {ids_text}); numbers, information only: {numbers}")
            } else if invalid > 0 {
                format!("not valid (not Linux, or R5: {invalid} of {} runs); numbers, information only: {numbers}", runs.len())
            } else {
                verdict
            };
            rows.push(format!(
                "VERDICT\tS4 checkpoint, arm {arm}: p50 / p99 / max, commit p99, WAL ({machine}, all parts)\t{engine}\t{value}"
            ));
        }
        let gate = |names: &[&str], text: String| {
            let checks: u64 = names.iter().filter_map(|n| state.get(n)).map(|s| s.1).sum();
            if checks > 0 {
                format!("FAIL (failed checks or errors: {checks}); {text}")
            } else if !names.iter().all(|n| state.get(n).is_some_and(|s| s.0)) {
                format!("no data or not valid (each arm needs valid runs 1,2,3); information only: {text}")
            } else {
                text
            }
        };
        for arm in [Arm::Passive, Arm::Restart].map(Arm::name) {
            let row = format!("S4 checkpoint: WAL of arm {arm} against the control ({machine}, all parts)");
            let (Some(control), Some(controlled)) = (arms.get("control"), arms.get(arm)) else {
                rows.push(format!("VERDICT\t{row}\t{engine}\tno data (an arm has no run)"));
                continue;
            };
            let (base, own) = (frames_of(control), frames_of(controlled));
            let grew = format!(
                "{}: largest WAL by frames, {arm} {} against control {}; WAL file max, {arm} {} against control {}",
                if own > base { "grew more than in the control" } else { "did not grow more than in the control" },
                mib(own),
                mib(base),
                mib(wal_of(controlled)),
                mib(wal_of(control))
            );
            rows.push(format!("VERDICT\t{row}\t{engine}\t{}", gate(&["control", arm], grew)));
        }
        let names: Vec<&str> = arms.keys().map(String::as_str).collect();
        let rounds: Vec<String> = arms.iter().map(|(arm, runs)| format!("{arm}: {}", stop_round(wal_of(runs)))).collect();
        rows.push(format!(
            "VERDICT\tS4 checkpoint: a Yjs-only commit started the stop round of the WAL ceiling (fact B1) ({machine}, all parts)\t{engine}\t{}",
            gate(&names, rounds.join("; "))
        ));
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::{Arm, order, overall};

    fn line(arm: &str, run: u32, p99: u64, wal_frames: u64, valid: u8, checks: u64) -> String {
        cut_line(arm, run, p99, wal_frames, valid, 0, checks)
    }

    fn cut_line(arm: &str, run: u32, p99: u64, wal_frames: u64, valid: u8, cut: u8, checks: u64) -> String {
        format!(
            "x\nS4CPRUN\tlinux\tocto-prod\t{arm}\t{run}\t1\t3000\t{p99}\t300000\t2000\t20000000\t{wal_frames}\t40\t5\t12000\t{valid}\t{cut}\t{checks}\n"
        )
    }

    #[test]
    fn a_run_that_ended_early_is_marked_and_kept_out_of_the_ranges() {
        let texts = [
            line("controlled-passive", 1, 30_000, 4_000_000, 1, 0),
            line("controlled-passive", 2, 50_000, 4_000_000, 1, 0),
            cut_line("controlled-passive", 3, 900_000, 4_000_000, 1, 1, 0),
        ];
        let rows = overall(&texts);
        assert!(rows[0].contains("\tFAIL (ENDED EARLY: runs 3 "), "{rows:?}");
        assert!(rows[0].contains("p99 30.000 ms to 50.000 ms (worst 50.000 ms)"), "{rows:?}");
        let all = overall(&[1, 2, 3].map(|r| cut_line("controlled-passive", r, 30_000, 4_000_000, 1, 1, 0)));
        assert!(all[0].contains("p99 none (each run ended early)"), "{all:?}");
    }

    #[test]
    fn the_arm_order_turns_with_the_run() {
        assert_eq!(order(1), [Arm::Control, Arm::Passive, Arm::Restart]);
        assert_eq!(order(2), [Arm::Passive, Arm::Restart, Arm::Control]);
        assert_eq!(order(3), [Arm::Restart, Arm::Control, Arm::Passive]);
    }

    #[test]
    fn overall_gives_each_arm_and_compares_the_wal() {
        let texts: Vec<String> = [1, 2, 3]
            .iter()
            .flat_map(|&r| {
                [
                    line("control", r, 40_000, 4_000_000, 1, 0),
                    line("controlled-passive", r, 30_000, 9_000_000, 1, 0),
                    line("controlled-restart", r, 30_000, 3_000_000, 1, 0),
                ]
            })
            .collect();
        let rows = overall(&texts);
        assert_eq!(rows.len(), 6, "{rows:?}");
        assert!(rows[0].contains("arm control:") && rows[0].contains("\tocto-prod\tpass"), "{rows:?}");
        assert!(rows[1].contains("arm controlled-passive:") && rows[1].contains("\tocto-prod\tpass"), "{rows:?}");
        assert!(
            rows[2].contains("arm controlled-restart:") && rows[2].contains("arrived during a RESTART 12.000 ms to 12.000 ms"),
            "{rows:?}"
        );
        assert!(rows[3].contains("arm controlled-passive against") && rows[3].contains("\tgrew more than in the control"), "{rows:?}");
        assert!(rows[4].contains("arm controlled-restart against") && rows[4].contains("\tdid not grow more"), "{rows:?}");
        assert!(rows[5].contains("no stop round could start"), "{rows:?}");
    }

    #[test]
    fn incomplete_invalid_and_failed_runs_give_no_pass() {
        let one = overall(&[line("control", 1, 40_000, 4_000_000, 1, 0)]);
        assert!(one[0].contains("no data (incomplete"), "{one:?}");
        assert!(one[1].contains("no data (an arm has no run)"), "{one:?}");
        let invalid = overall(&[1, 2, 3].map(|r| line("control", r, 40_000, 4_000_000, u8::from(r != 3), 0)));
        assert!(invalid[0].contains("not valid (not Linux, or R5: 1 of 3 runs)"), "{invalid:?}");
        let failed = overall(&[line("controlled-restart", 1, 40_000, 4_000_000, 1, 2)]);
        assert!(failed[0].contains("FAIL (failed checks or errors: 2)"), "{failed:?}");
        let slow = overall(&[1, 2, 3].map(|r| line("controlled-passive", r, 140_000, 4_000_000, 1, 0)));
        assert!(slow[0].contains("\tFAIL (runs 1,2,3"), "{slow:?}");
    }
}
