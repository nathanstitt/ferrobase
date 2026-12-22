//! The tests that need root (plan 9-2, Global Constraints, "Tests that need root"). Each test of this file has
//! `#[ignore = "needs root: see the header of tests/root_uid.rs"]`: an agent never runs them with sudo, and CI does not
//! run ignored tests. Each has a twin of its logic that runs without root in another file.
//!
//! The owner runs them on brokkr with these two commands:
//!
//! ```sh
//! /Users/nas/code/vendor/bin/buri-run /Users/nas/code/ferrobase-shards-9-2 -- env CARGO_BUILD_JOBS=16 sh -c 'cargo build -p ferrobase --features test-support && cargo test -p ferrobase-router --test integration --no-run 2>&1 | tee /dev/stderr | sed -n "s|.*Executable tests/main.rs (\(.*\))|\1|p" > target/router-root-tests.path'
//! ssh -t nas@brokkr 'cd /srv/ferrobase/wt/ferrobase-shards-9-2 && sudo "$(cat target/router-root-tests.path)" --ignored root_uid::'
//! ```
//!
//! The tests come with the tasks that need them (RU1-RU6, RH1-RH4); this file has none yet.
