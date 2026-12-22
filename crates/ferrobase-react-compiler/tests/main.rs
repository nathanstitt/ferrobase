//! The integration tests of `ferrobase-react-compiler`, in one test binary: each former file of `tests/` is a module.
//! The stack test (`tests/stack.rs`) has its own `main`, so it stays a binary of its own.
mod babel_reference;
mod bounds;
mod catch_capture;
mod columns;
mod deep_nesting;
mod dependencies;
mod file_opt_out;
mod no_new_unresolved_name;
mod no_stale_catch_value;
mod outlining;
mod parallel;
mod support;
mod vendored;
mod wrapper_version;
