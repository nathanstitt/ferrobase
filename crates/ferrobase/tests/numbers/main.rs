//! The numbers of the release builds: ignored tests that print numbers, which CI compiles and runs in release only.
//! Run one file with `cargo test --release -p ferrobase --test numbers -- --ignored --nocapture <file>::`.
//! The other integration tests are the binary `integration` (`tests/main.rs`).

#[path = "../../../ferrobase-build/tests/support/generate_app.rs"]
mod generate_app;

#[path = "../build_numbers.rs"]
mod build_numbers;
#[path = "../dev_numbers.rs"]
mod dev_numbers;
#[path = "../fixture_numbers.rs"]
mod fixture_numbers;
#[path = "../native_numbers.rs"]
mod native_numbers;
