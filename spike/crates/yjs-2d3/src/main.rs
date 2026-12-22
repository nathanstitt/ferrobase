//! Spike 2d-3 (Yjs): the engine checks (S7, task 1b) of two Yjs engines, yrs and y-octo, behind one trait.
//!
//!   yjs-2d3 engines [--node-modules <tinycld node_modules>] [--node <node binary>] [--out <result file>]
//!   yjs-2d3 child <engine> <case>      (a child process of `engines`: one decode, its time and peak memory)
#![forbid(unsafe_code)]
mod apifit;
mod builders;
mod canon;
mod checks;
mod child;
mod engine;
mod peer;

use std::path::PathBuf;
use std::process::ExitCode;

fn usage() -> ExitCode {
    eprintln!("usage: yjs-2d3 engines [--node-modules <dir>] [--node <path>] [--out <file>] | yjs-2d3 child <engine> <case>");
    ExitCode::from(2)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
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
        Some("child") => match (args.get(1), args.get(2)) {
            (Some(engine), Some(case)) => child::run(engine, case),
            _ => usage(),
        },
        _ => usage(),
    }
}
