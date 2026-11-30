use anyhow as _;
use axum as _;
use rolldown as _;
use rquickjs as _;
use rusqlite as _;
use tokio as _;

fn main() {
    println!("ferrobase {}", env!("CARGO_PKG_VERSION"));
}

#[cfg(test)]
mod tests {
    /// The native parts (SQLite with the preupdate hook, QuickJS, Rolldown) must build and run on each target.
    #[test]
    fn native_dependencies_work() {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        let options: Vec<String> = db
            .prepare("PRAGMA compile_options")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert!(
            options.iter().any(|o| o == "ENABLE_PREUPDATE_HOOK"),
            "SQLite has no preupdate hook: {options:?}"
        );

        let runtime = rquickjs::Runtime::new().unwrap();
        let context = rquickjs::Context::full(&runtime).unwrap();
        let sum: i32 = context.with(|ctx| ctx.eval("1 + 2").unwrap());
        assert_eq!(sum, 3);

        // Rolldown: the type must link; a build runs in Task 8.
        let _ = rolldown::BundlerOptions::default();
    }
}
