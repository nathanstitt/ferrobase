//! A stack overflow in the port or in Oxc ends the process: `compile` cannot catch it. This test finds the depth
//! of nested JSX at which `compile` overflows a thread with the default stack of a spawned Rust thread (2 MiB).
//! Each try runs in a child process (this program, with `FERROBASE_RC_STACK_DEPTH` set), so the overflow ends
//! only the child. The test asserts only that the parent survives each child; it prints the depth.
//!
//! The depth depends on the build profile and the target; it is a fact for the caller's thread stack size, not
//! a limit that the test asserts.
use std::process::{Command, Stdio};

use ferrobase_react_compiler::{Input, Options, Outlining, compile};

const DEPTH_VARIABLE: &str = "FERROBASE_RC_STACK_DEPTH";
const STACK: usize = 2 * 1024 * 1024;
const MAX_DEPTH: usize = 20_000;

/// A component whose JSX nests `depth` elements.
fn nested(depth: usize) -> String {
    format!("export function Deep() {{\n    return {}x{}\n}}\n", "<div>".repeat(depth), "</div>".repeat(depth))
}

/// The child: compile at `depth` on a thread with the default stack, and exit 0 when it returns.
fn child(depth: usize) {
    let source = nested(depth);
    let worker = ferrobase_spawn::thread("stack").stack_size(STACK).spawn(move || {
        let options = Options { jsx_in_js: true, outlining: Outlining::On };
        let _ = compile(&Input { name: "app/deep.tsx", source: &source, map: false, options });
    });
    match worker.map(std::thread::JoinHandle::join) {
        Ok(Ok(())) => std::process::exit(0),
        _ => std::process::exit(3),
    }
}

/// Whether a child compiles at `depth` and returns.
fn survives(depth: usize) -> bool {
    let exe = std::env::current_exe().unwrap_or_else(|e| panic!("the test program: {e}"));
    let status = Command::new(exe)
        .env(DEPTH_VARIABLE, depth.to_string())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap_or_else(|e| panic!("cannot start the child: {e}"));
    status.success()
}

fn main() {
    if let Ok(depth) = std::env::var(DEPTH_VARIABLE) {
        child(depth.parse().unwrap_or_else(|e| panic!("{DEPTH_VARIABLE}: {e}")));
        return;
    }
    // The list protocol of libtest, which cargo-nextest uses (`--list --format terse`, and with `--ignored` for the
    // ignored tests): one test, `stack`, not ignored. Any other call runs the test.
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--list") {
        if !args.iter().any(|a| a == "--ignored") {
            println!("stack: test");
        }
        return;
    }
    // The parent goes on after each child, also after one that overflowed: that is the assertion.
    if survives(MAX_DEPTH) {
        println!("stack: no overflow up to {MAX_DEPTH} nested JSX elements on a {STACK}-byte thread");
        return;
    }
    let (mut low, mut high) = (1, MAX_DEPTH);
    while high - low > 1 {
        let middle = low + (high - low) / 2;
        if survives(middle) {
            low = middle;
        } else {
            high = middle;
        }
    }
    println!("stack: {low} nested JSX elements compile on a {STACK}-byte thread; {high} overflow it");
}
