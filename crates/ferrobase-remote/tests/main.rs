//! The integration tests of `ferrobase-remote`: one test binary, with one module for each test file. Run one file with
//! `cargo test -p ferrobase-remote --test integration <file>::`.

mod support;

mod deps;
mod output;
mod usage;
