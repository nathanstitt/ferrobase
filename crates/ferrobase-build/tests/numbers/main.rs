//! The measurements of `ferrobase-build` that CI runs in the release profile, in a test binary of their own: a
//! release build of them does not compile the integration tests (`tests/main.rs`).
mod dev_numbers;

#[path = "../support/generate_app.rs"]
mod generate_app;
