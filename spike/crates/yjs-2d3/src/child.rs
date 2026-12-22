//! The child process of `engines`: one decode of one case by one engine, on a thread with a 2 MiB stack (the default
//! stack of a spawned Rust thread and of a tokio blocking thread). A stack overflow or an abort kills only this
//! process; the parent reads its exit status and signal. On a normal end it prints one line:
//!   child result=<ok|code> micros=<decode time> peak_kib_before=<peak before> peak_kib=<peak after> depth_read=<n|->
use std::process::ExitCode;
use std::time::Instant;

use crate::builders::{item_update, k11_case, nested_arrays};
use crate::engine::{Engine, OctoLimited, OctoPlain, Yrs};

const CHILD_STACK: usize = 2 * 1024 * 1024;

/// The peak memory of this process in KiB (`ru_maxrss` is in bytes on macOS, in KiB on Linux). `None` when
/// getrusage fails.
pub fn peak_kib(who: nix::sys::resource::UsageWho) -> Option<u64> {
    let usage = nix::sys::resource::getrusage(who).ok()?;
    let raw = u64::try_from(usage.max_rss()).ok()?;
    Some(if cfg!(target_os = "macos") { raw / 1024 } else { raw })
}

fn show(value: Option<u64>) -> String {
    value.map_or_else(|| "-".to_string(), |v| v.to_string())
}

/// The bytes of a case: `depth:<n>` (an `Any` of n nested arrays at `m.k`) or `k11:<name>`.
pub fn bytes_of(case: &str) -> Option<Vec<u8>> {
    if let Some(depth) = case.strip_prefix("depth:") {
        let depth: usize = depth.parse().ok()?;
        return Some(item_update(5, 8, 1, &nested_arrays(depth)));
    }
    k11_case(case.strip_prefix("k11:")?)
}

fn decode<E: Engine>(bytes: &[u8], read_depth: bool) -> String {
    let before = peak_kib(nix::sys::resource::UsageWho::RUSAGE_SELF);
    let start = Instant::now();
    let doc = E::new_server_doc();
    let result = doc.apply(bytes);
    let micros = start.elapsed().as_micros();
    let peak = peak_kib(nix::sys::resource::UsageWho::RUSAGE_SELF);
    // The depth that a read of `m` gives back: the number of `[` of its canonical JSON (the values hold no text).
    let depth_read = match (&result, read_depth) {
        (Ok(()), true) => doc.map_text_of("m").map_or_else(|e| e.code().to_string(), |text| text.matches('[').count().to_string()),
        _ => "-".to_string(),
    };
    let result = result.map_or_else(|e| e.code().to_string(), |()| "ok".to_string());
    format!("child result={result} micros={micros} peak_kib_before={} peak_kib={} depth_read={depth_read}", show(before), show(peak))
}

pub fn run(engine: &str, case: &str) -> ExitCode {
    let Some(bytes) = bytes_of(case) else {
        eprintln!("child: no case {case}");
        return ExitCode::from(2);
    };
    let read_depth = case.starts_with("depth:");
    let engine = engine.to_string();
    let worker = ferrobase_spawn::thread("decode").stack_size(CHILD_STACK).spawn(move || match engine.as_str() {
        "yrs" => Some(decode::<Yrs>(&bytes, read_depth)),
        "octo" => Some(decode::<OctoLimited>(&bytes, read_depth)),
        "octo-plain" => Some(decode::<OctoPlain>(&bytes, read_depth)),
        _ => None,
    });
    match worker.map(|handle| handle.join()) {
        Ok(Ok(Some(line))) => {
            println!("{line} bytes={}", bytes_of(case).map_or(0, |b| b.len()));
            ExitCode::SUCCESS
        }
        Ok(Ok(None)) => {
            eprintln!("child: no engine");
            ExitCode::from(2)
        }
        _ => {
            eprintln!("child: the decode thread failed");
            ExitCode::from(3)
        }
    }
}
