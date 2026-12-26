//! The child process of `engines`: one decode of one case by one engine, on a thread with a 2 MiB stack (the default
//! stack of a spawned Rust thread and of a tokio blocking thread). A stack overflow or an abort kills only this
//! process; the parent reads its exit status and signal. On a normal end it prints one line:
//!   child result=<ok|code> micros=<decode time> peak_kib_before=<peak before> peak_kib=<peak after> depth_read=<n|->
//!   bytes=<input size> refused_by=<y-octo limit|integration|decode|->
//! `refused_by` is set for a refused big case of a y-octo engine: the limit name of a second decode with the same
//! limits; when that decode passes, `integration:<limit>` (a second apply on a new document gave that resource limit)
//! or `integration` (another integration error); `decode` for another decode error.
use std::process::ExitCode;
use std::time::Instant;

use crate::builders::{big_case, counted_case, honest_edits, item_update, k11_case, nested_arrays};
use crate::engine::{Engine, OCTO_DEFAULT, OCTO_PROD, OctoLimited, OctoPlain, OctoProd, Yrs, octo_limits};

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

/// The bytes of a case: `depth:<n>` (an `Any` of n nested arrays at `m.k`), `k11:<name>`, `big:<shape>:<MiB>`, or
/// `count:<shape>:<n>`, or `file:<path>` (the bytes of a file that the parent wrote, so that the child's peak holds
/// the input once and no build buffer).
pub fn bytes_of(case: &str) -> Option<Vec<u8>> {
    if let Some(depth) = case.strip_prefix("depth:") {
        let depth: usize = depth.parse().ok()?;
        return Some(item_update(5, 8, 1, &nested_arrays(depth)));
    }
    if let Some(big) = case.strip_prefix("big:") {
        let (shape, mib) = big.rsplit_once(':')?;
        return big_case(shape, mib.parse::<usize>().ok()?.checked_mul(1024 * 1024)?);
    }
    if let Some(path) = case.strip_prefix("file:") {
        return std::fs::read(path).ok();
    }
    if let Some(counted) = case.strip_prefix("count:") {
        let (shape, n) = counted.rsplit_once(':')?;
        return counted_case(shape, n.parse().ok()?);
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

/// `edits:<chars>:<edits>`: the base state of [`honest_edits`] is applied first (not measured), then the client update
/// (measured: the peak before is the peak after the base).
fn edits<E: Engine>(base: &[u8], update: &[u8]) -> String {
    let doc = E::new_server_doc();
    let base_result = doc.apply(base).map_or_else(|e| e.code().to_string(), |()| "ok".to_string());
    let before = peak_kib(nix::sys::resource::UsageWho::RUSAGE_SELF);
    let result = doc.apply(update).map_or_else(|e| e.code().to_string(), |()| "ok".to_string());
    let peak = peak_kib(nix::sys::resource::UsageWho::RUSAGE_SELF);
    format!("child result={result} base={base_result} peak_kib_before={} peak_kib={}", show(before), show(peak))
}

/// The y-octo resource limit that refused the update of an `edits:` case: the base and the update applied again on a
/// new document with the same limits (after the peak is read; not measured).
fn edits_refused_by(limits: &y_octo::ReadLimits, base: &[u8], update: &[u8]) -> String {
    let doc = y_octo::Doc::default();
    if doc.apply_update_from_binary_v1_with_origin_and_limits(base, None::<y_octo::Origin>, limits).is_err() {
        return "base".to_string();
    }
    match doc.apply_update_from_binary_v1_with_origin_and_limits(update, None::<y_octo::Origin>, limits) {
        Ok(()) => "-".to_string(),
        Err(y_octo::ReadError::ResourceLimit(name)) => name.replace(' ', "_"),
        Err(_) => "other".to_string(),
    }
}

fn run_edits(engine: &str, spec: &str) -> ExitCode {
    let parsed = spec.split_once(':').and_then(|(c, e)| Some((c.parse::<usize>().ok()?, e.parse::<usize>().ok()?)));
    let Some((base, update)) = parsed.and_then(|(chars, count)| honest_edits(chars, count)) else {
        eprintln!("child: no case edits:{spec}");
        return ExitCode::from(2);
    };
    let limits = match engine {
        "octo" => octo_limits(OCTO_DEFAULT),
        "octo-prod" => octo_limits(OCTO_PROD),
        _ => None,
    };
    let name = engine.to_string();
    let (b, u) = (base.clone(), update.clone());
    let worker = ferrobase_spawn::thread("decode").stack_size(CHILD_STACK).spawn(move || match name.as_str() {
        "yrs" => Some(edits::<Yrs>(&b, &u)),
        "octo" => Some(edits::<OctoLimited>(&b, &u)),
        "octo-prod" => Some(edits::<OctoProd>(&b, &u)),
        _ => None,
    });
    match worker.map(|handle| handle.join()) {
        Ok(Ok(Some(line))) => {
            let refused_by = match (&limits, line.contains("result=ok ")) {
                (Some(limits), false) => edits_refused_by(limits, &base, &update),
                _ => "-".to_string(),
            };
            println!("{line} bytes={} base_bytes={} refused_by={refused_by}", update.len(), base.len());
            ExitCode::SUCCESS
        }
        _ => {
            eprintln!("child: the decode thread failed or no engine");
            ExitCode::from(3)
        }
    }
}

pub fn run(engine: &str, case: &str) -> ExitCode {
    if let Some(spec) = case.strip_prefix("edits:") {
        return run_edits(engine, spec);
    }
    let Some(bytes) = bytes_of(case) else {
        eprintln!("child: no case {case}");
        return ExitCode::from(2);
    };
    let read_depth = case.starts_with("depth:");
    let limits = match engine {
        "octo" => octo_limits(OCTO_DEFAULT),
        "octo-prod" => octo_limits(OCTO_PROD),
        _ => None,
    };
    let engine = engine.to_string();
    let len = bytes.len();
    let worker = ferrobase_spawn::thread("decode").stack_size(CHILD_STACK).spawn(move || match engine.as_str() {
        "yrs" => Some(decode::<Yrs>(&bytes, read_depth)),
        "octo" => Some(decode::<OctoLimited>(&bytes, read_depth)),
        "octo-prod" => Some(decode::<OctoProd>(&bytes, read_depth)),
        "octo-plain" => Some(decode::<OctoPlain>(&bytes, read_depth)),
        _ => None,
    });
    match worker.map(|handle| handle.join()) {
        Ok(Ok(Some(line))) => {
            // After the peak is read: which limit of y-octo refused the input (a second decode, not measured).
            let big = ["big:", "count:", "file:"].iter().any(|prefix| case.starts_with(prefix));
            let refused_by = match (big && !line.contains("result=ok "), limits) {
                (true, Some(limits)) => bytes_of(case).map_or_else(
                    || "-".to_string(),
                    |b| match y_octo::Update::decode_v1_with_limits(&b, &limits) {
                        // The decode passes: apply again on a new document to name the integration error.
                        Ok(_) => match y_octo::Doc::default().apply_update_from_binary_v1_with_origin_and_limits(
                            &b,
                            None::<y_octo::Origin>,
                            &limits,
                        ) {
                            Err(y_octo::ReadError::ResourceLimit(name)) => format!("integration:{}", name.replace(' ', "_")),
                            _ => "integration".to_string(),
                        },
                        Err(y_octo::ReadError::ResourceLimit(name)) => name.replace(' ', "_"),
                        Err(_) => "decode".to_string(),
                    },
                ),
                _ => "-".to_string(),
            };
            println!("{line} bytes={len} refused_by={refused_by}");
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
