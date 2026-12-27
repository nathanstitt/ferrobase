//! Spike 2d-3 (Yjs): the engine checks (S7, task 1b) of two Yjs engines, yrs and y-octo, behind one trait; the
//! tinycld checkpoints (S5, task 3); the storage spikes S1-S4 and S6 (task 2).
//!
//!   yjs-2d3 engines [--node-modules <tinycld node_modules>] [--node <node binary>] [--out <result file>]
//!   yjs-2d3 child <engine> <case>      (a child process of `engines`: one decode, its time and peak memory)
//!   yjs-2d3 edits                      (only the honest-edit table of `engines`, to stdout)
//!   yjs-2d3 s5 <tinycld pb_data> [--out <result file>]   (S5, task 3: the tinycld checkpoints in both engines)
//!   yjs-2d3 s1 <append|compact|apply|version|notified>   (S1: crash recovery of one operation)
//!   yjs-2d3 s1 compact-split                             (S1 mutation check: a deliberate split compaction)
//!   yjs-2d3 s1-child <op> <db dir> <k>                   (a child process of `s1`)
//!   yjs-2d3 s2                                           (S2: backup copy, restore and power loss, both engines)
//!   yjs-2d3 s3 <yrs|octo> [--round <1|2|3>] [--smoke]    (S3: a 5 MB import into a 17 MB document under typing)
//!   yjs-2d3 s3-slices octo-prod --round <1|2|3>         (Task 4g: S3 with the import in smaller slices; one round)
//!   yjs-2d3 s3-slices octo-prod --smoke                  (one short round that proves the code paths; not a result)
//!   yjs-2d3 s4 <yrs|octo> [--run <1|2|3>] [--smoke]      (S4: mixed load on the writer, with the stall analysis)
//!   yjs-2d3 s4-checkpoint octo-prod --run <1|2|3>        (Task 4h: S4 with a controlled WAL checkpoint; three arms)
//!   yjs-2d3 s4-checkpoint octo-prod --smoke              (one short run of the three arms that proves the code paths)
//!   yjs-2d3 s6 <yrs|octo> [--smoke]                      (S6: synchronous=NORMAL against FULL)
//!   yjs-2d3 report <s1|s2|s3|s3-slices|s4|s4-checkpoint|s6>   (joins the part files into results/<spike>.md)
//!
//! `--smoke`: short windows that only prove that the code paths work; no part file is written.
//! `YJS_2D3_REQUIRE_IDLE=1`: a timed part (s3, s4, s6) prints `busy` and stops when another build process runs. A timed
//! s3-slices round or s4-checkpoint run always has the start gate (no other build, load average at most 12.0; with or
//! without the variable), and is refused on a machine that is not Linux.
#![forbid(unsafe_code)]
mod apifit;
mod backup;
mod builders;
mod canon;
mod checkpoint;
mod checks;
mod child;
mod client;
mod crash;
mod engine;
mod load;
mod machine_load;
mod peer;
mod report;
mod room;
mod scratch;
mod slices;
mod stalls;
mod store;
mod tinycld;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

fn usage() -> ExitCode {
    eprintln!(
        "usage: yjs-2d3 engines [--node-modules <dir>] [--node <path>] [--out <file>] | yjs-2d3 child <engine> <case> | yjs-2d3 s5 <pb_data> [--out <file>]\n\
         | yjs-2d3 s1 <append|compact|apply|version|notified|compact-split> | yjs-2d3 s2 | yjs-2d3 s3 <yrs|octo> [--round <n>] [--smoke]\n\
         | yjs-2d3 s3-slices octo-prod (--round <n> | --smoke)\n\
         | yjs-2d3 s4 <yrs|octo> [--run <n>] [--smoke] | yjs-2d3 s4-checkpoint octo-prod (--run <n> | --smoke)\n\
         | yjs-2d3 s6 <yrs|octo> [--smoke] | yjs-2d3 report <s1|s2|s3|s3-slices|s4|s4-checkpoint|s6>"
    );
    ExitCode::from(2)
}

/// The runs of `s3 <engine> [--round <n>]` and `s4 <engine> [--run <n>]`: one (1, 2 or 3) with the flag, all three
/// without it (one in a smoke run).
fn runs_of(args: &[String], flag: &str) -> Option<Vec<u32>> {
    match &args[1..] {
        [_] if report::smoke() => Some(vec![1]),
        [_] => Some(vec![1, 2, 3]),
        [_, given, n] if given == flag => n.parse().ok().filter(|n| (1..=3).contains(n)).map(|n| vec![n]),
        _ => None,
    }
}

fn main() -> ExitCode {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    // `--smoke` (s3, s4, s6): short windows that prove the code paths work; no part file.
    if matches!(args.first().map(String::as_str), Some("s3" | "s3-slices" | "s4" | "s4-checkpoint" | "s6"))
        && args.iter().any(|a| a == "--smoke")
    {
        args.retain(|a| a != "--smoke");
        report::set_smoke();
    }
    let arg = |i: usize| args.get(i).map(String::as_str);
    match arg(0) {
        Some("engines") => {
            let mut options = checks::Options {
                node_modules: None,
                node: PathBuf::from("node"),
                out: PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("results/s7-engines.md"),
            };
            let mut rest = args[1..].iter();
            while let Some(flag) = rest.next() {
                let Some(value) = rest.next() else { return usage() };
                match flag.as_str() {
                    "--node-modules" => options.node_modules = Some(PathBuf::from(value)),
                    "--node" => options.node = PathBuf::from(value),
                    "--out" => options.out = PathBuf::from(value),
                    _ => return usage(),
                }
            }
            checks::run(&options)
        }
        Some("s5") => {
            let Some(pb_data) = args.get(1) else { return usage() };
            let mut out = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("results/s5.md");
            match &args[2..] {
                [] => {}
                [flag, value] if flag == "--out" => out = PathBuf::from(value),
                _ => return usage(),
            }
            tinycld::run(&PathBuf::from(pb_data), &out)
        }
        Some("edits") if args.len() == 1 => {
            // Only the honest-edit table of `engines` (Task 4d fix round 3), to stdout: no other case runs again.
            let mut out = String::new();
            checks::honest_edits_table(&mut out);
            print!("{out}");
            ExitCode::SUCCESS
        }
        Some("child") => match (args.get(1), args.get(2)) {
            (Some(engine), Some(case)) => child::run(engine, case),
            _ => usage(),
        },
        Some("s1") => match arg(1) {
            Some(op) if args.len() == 2 => crash::run(op),
            _ => usage(),
        },
        Some("s1-child") => match (arg(1), arg(2), arg(3).and_then(|k| k.parse().ok())) {
            (Some(op), Some(dir), Some(k)) if args.len() == 4 => crash::child(op, Path::new(dir), k),
            _ => usage(),
        },
        Some("s2") if args.len() == 1 => backup::run(),
        Some("s3") => match (arg(1), runs_of(&args, "--round")) {
            (Some(engine), Some(rounds)) => load::run_s3(engine, &rounds),
            _ => usage(),
        },
        // Task 4g: each timed round is its own process with its own baseline, so a timed run names one round.
        Some("s3-slices") => match (arg(1), runs_of(&args, "--round")) {
            (Some(engine), Some(rounds)) if rounds.len() == 1 => slices::run(engine, &rounds),
            _ => usage(),
        },
        Some("s4") => match (arg(1), runs_of(&args, "--run")) {
            (Some(engine), Some(runs)) => load::run_s4(engine, &runs),
            _ => usage(),
        },
        // Task 4h: each timed run is its own process with one run of each arm, so a timed run names one run.
        Some("s4-checkpoint") => match (arg(1), runs_of(&args, "--run")) {
            (Some(engine), Some(runs)) if runs.len() == 1 => checkpoint::run(engine, runs[0]),
            _ => usage(),
        },
        Some("s6") => match arg(1) {
            Some(engine) if args.len() == 2 => load::run_s6(engine),
            _ => usage(),
        },
        Some("report") => match arg(1) {
            Some(spike) if args.len() == 2 => load::report(spike),
            _ => usage(),
        },
        _ => usage(),
    }
}

#[cfg(test)]
mod tests {
    use super::runs_of;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|a| (*a).to_string()).collect()
    }

    #[test]
    fn a_named_run_is_1_2_or_3() {
        for n in ["1", "2", "3"] {
            assert_eq!(runs_of(&args(&["s4-checkpoint", "octo-prod", "--run", n]), "--run").map(|r| r.len()), Some(1));
        }
        for n in ["0", "4", "-1", "x", ""] {
            assert_eq!(runs_of(&args(&["s4-checkpoint", "octo-prod", "--run", n]), "--run"), None, "--run {n}");
        }
        assert_eq!(runs_of(&args(&["s4-checkpoint", "octo-prod", "--round", "1"]), "--run"), None);
    }
}
