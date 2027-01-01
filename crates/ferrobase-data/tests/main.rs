//! The integration tests of the data core, in one test binary: each former test file is a module. The shared helpers
//! of `support/` are modules of the crate root, once.

#[path = "support/aggregate_model.rs"]
mod aggregate_model;
#[path = "support/audit_fixture.rs"]
mod audit_fixture;
#[path = "support/auth_fixture.rs"]
mod auth_fixture;
#[path = "support/before.rs"]
mod before;
#[path = "support/events.rs"]
mod events;
#[path = "support/expand_fixture.rs"]
mod expand_fixture;
#[path = "support/fts_fixture.rs"]
mod fts_fixture;
#[path = "support/scan.rs"]
mod scan;
#[path = "support/scripted.rs"]
mod scripted;
#[path = "support/search_fixture.rs"]
mod search_fixture;
#[path = "support/search_model.rs"]
mod search_model;
mod support;
#[path = "support/timer.rs"]
mod timer;
#[path = "support/two_valued.rs"]
mod two_valued;

mod after_rows;
mod aggregate;
mod aggregate_differential;
mod audit;
mod audit_drop;
mod audit_event;
mod audit_guard;
mod audit_log;
mod audit_read;
mod audit_redact;
mod audit_registration;
mod audit_uninstall;
mod auth_scope;
mod authority;
mod before_commit;
mod blob_store;
mod change_cap;
mod check;
mod commit_wake;
mod cron_table;
mod database;
mod delta;
mod departures;
mod dependent;
mod drain;
mod dry_run;
mod durability;
mod existence;
mod exists;
mod expand_differential;
mod expand_paths;
mod expand_query;
mod expr_differential;
mod facts_1e2;
mod facts_4b;
mod field_read;
mod field_write;
mod file_duplicate;
mod file_field;
mod file_migrate;
mod file_refs;
mod file_rows;
mod file_service;
mod file_thumbs;
mod file_thumbs_rows;
mod follow;
mod fts_facts;
mod fts_measure;
mod grants;
mod hook_session;
mod horizons;
mod job_write_records;
mod jobs_package;
mod jobs_table;
mod key_differential;
mod key_facts;
mod keys;
mod kv;
mod masked_query;
mod max_bytes;
mod offboard;
mod operation_hold;
mod operator_runs;
mod operator_upgrades;
mod optimize_plans;
mod order;
mod order_differential;
mod package_lock;
mod package_ops;
mod package_scope;
mod packages_sql;
mod packages_table;
mod page_read;
mod projection;
mod raw_sql;
mod read_barrier;
mod read_fields;
mod read_fragment;
mod read_layer;
mod read_only;
mod read_plans;
mod read_scan;
mod route_codes;
mod scalar_json;
mod schema;
mod schema_peers;
mod scope_reads;
mod search_differential;
mod search_engine;
mod search_index;
mod search_query;
mod search_raw_sql;
mod search_rules;
mod search_text;
mod search_write;
mod seat;
mod seed_source;
mod seeded;
mod seq;
mod server_read;
mod sqlite_facts;
mod store_limit;
mod strict_quotes;
mod system_write;
mod test_id_literals;
mod text_keys;
mod text_limit;
mod thread_cpu;
mod transaction;
mod uninstall;
mod user_read;
mod version_check;
mod wal_ceiling;
mod wal_checkpoint;
mod wire;
mod write_keys;
mod writer_end;
mod yjs_schema;
mod yjs_store;
