//! `PRAGMA optimize` at the start of `serve` (design 9 and ruling 15 of plan user-sql-read): the start runs it after the
//! migrations committed. The real binary runs on its own copy of the example app and its own private data directory; the
//! order comes from the stderr lines of the child, never from time.
use crate::backup_pre_migration::{add_migration, index_of, start_and_stop};
use crate::common::example_copy;

#[test]
fn open_runs_optimize_after_migrations() {
    let app = example_copy();
    let data = ferrobase_testlog::private_tempdir();
    start_and_stop(app.path(), data.path());
    add_migration(app.path(), data.path(), "0006_o.sql", "mk_o");
    let log = start_and_stop(app.path(), data.path());
    let applied = index_of(&log, &["migrations applied"]);
    let optimized = index_of(&log, &["sql_optimize"]);
    assert!(applied < optimized, "the optimize runs after the migrations:\n{}", log.join("\n"));
}
