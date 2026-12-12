//! Measures one Argon2id hash with the parameters of the spec (`m = 19456` KiB, `t = 2`, `p = 1`, 32 bytes of
//! output): it hashes a fixed text 20 times and prints the median time and the peak resident memory of the
//! process (the line `VmHWM` of `/proc/self/status`, Linux only). Run it with a release build:
//! `cargo run --release -p ferrobase-auth --example hash_cost`. The numbers go into the facts file (fact B4).
use std::time::{Duration, Instant};

use argon2::{Algorithm, Argon2, Params, Version};

/// The number of hashes; the median of their times is printed.
const RUNS: usize = 20;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let params = Params::new(19456, 2, 1, Some(32)).map_err(|error| format!("the parameters are not valid: {error}"))?;
    let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let password = b"correct horse battery staple";
    // 16 bytes, the salt length of the spec.
    let salt = b"fixed-salt-16-by";
    let mut output = [0_u8; 32];
    let mut times: Vec<Duration> = Vec::with_capacity(RUNS);
    for _ in 0..RUNS {
        let started = Instant::now();
        argon2.hash_password_into(password, salt, &mut output).map_err(|error| format!("the hash failed: {error}"))?;
        times.push(started.elapsed());
    }
    times.sort();
    let median = times[RUNS / 2];
    let (fastest, slowest) = (times[0], times[RUNS - 1]);
    println!("argon2id m=19456 t=2 p=1: {RUNS} hashes; median {median:?}, fastest {fastest:?}, slowest {slowest:?}");
    match std::fs::read_to_string("/proc/self/status") {
        Ok(status) => {
            let peak = status.lines().find(|line| line.starts_with("VmHWM")).unwrap_or("VmHWM: not in /proc/self/status");
            println!("{peak}");
        }
        Err(_) => println!("VmHWM: not available (no /proc/self/status on this system)"),
    }
    Ok(())
}
