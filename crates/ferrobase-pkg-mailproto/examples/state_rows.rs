//! The measurement of state rows in a large shared mailbox (plan mail-2, Task 15, ruling 35; spec 32, risk 9). Not a
//! test: it measures, and no test asserts its numbers.
//!
//! It starts a `MailHarness` with its database on disk (a private directory, mode 0700), makes one shared mailbox with
//! N members, delivers the fixture `plain.eml` M times through `store_copy` (each with its own `Message-ID` and subject),
//! then adds one new member and runs `backfill_mailbox`. It prints one line of JSON: the machine, N, M, the state rows
//! before and after the backfill, the median and the 99th percentile of one delivery, the time of the backfill and of
//! each of its pages, and the bytes of the database.
//!
//! Run it in a release build: `cargo run --release -p ferrobase-pkg-mailproto --features test-support --example
//! state_rows -- --members 100 --messages 100000` (these are the defaults).
use ferrobase_pkg_mailproto::test_support::state_rows::run;

/// The members of the shared mailbox when `--members` is not given.
const DEFAULT_MEMBERS: usize = 100;

/// The deliveries when `--messages` is not given.
const DEFAULT_MESSAGES: usize = 100_000;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let (members, messages) = arguments(std::env::args().skip(1))?;
    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    let report = runtime.block_on(run(members, messages))?;
    println!("{}", report.json(&machine()));
    Ok(())
}

/// The values of `--members N` and `--messages M`.
fn arguments(mut args: impl Iterator<Item = String>) -> Result<(usize, usize), String> {
    let (mut members, mut messages) = (DEFAULT_MEMBERS, DEFAULT_MESSAGES);
    while let Some(name) = args.next() {
        let value = args.next().ok_or_else(|| format!("{name} needs a value"))?;
        let number = value.parse::<usize>().map_err(|error| format!("{name} {value}: {error}"))?;
        match name.as_str() {
            "--members" => members = number,
            "--messages" => messages = number,
            _ => return Err(format!("unknown argument {name}; use --members N --messages M")),
        }
    }
    Ok((members, messages))
}

/// The name of the machine: the model, the CPU and the memory (from `sysctl` on macOS), the system and the CPU count.
fn machine() -> String {
    let sysctl = |name: &str| {
        std::process::Command::new("sysctl")
            .args(["-n", name])
            .output()
            .ok()
            .filter(|output| output.status.success())
            .and_then(|output| String::from_utf8(output.stdout).ok())
            .map(|text| text.trim().to_string())
            .filter(|text| !text.is_empty())
    };
    let memory = sysctl("hw.memsize").and_then(|bytes| bytes.parse::<u64>().ok()).map(|bytes| format!("{} GiB", bytes >> 30));
    let cpus = std::thread::available_parallelism().map_or_else(|_| "unknown".to_string(), |count| count.to_string());
    let parts = [sysctl("hw.model"), sysctl("machdep.cpu.brand_string"), memory];
    let mut name: Vec<String> = parts.into_iter().flatten().collect();
    name.push(format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH));
    name.push(format!("{cpus} cpus"));
    name.join(", ")
}
