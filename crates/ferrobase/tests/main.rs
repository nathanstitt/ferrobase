//! The integration tests of `ferrobase`: one test binary, with one module for each test file. Run one file with
//! `cargo test -p ferrobase --test integration <file>::` or `cargo nextest run -p ferrobase -E 'test(/^<file>::/)'`.
//! The numbers of the release builds are the other binary, `numbers` (`tests/numbers/main.rs`).

// The helpers that the test files share.
mod common;
mod dav_support;
#[path = "common/dev.rs"]
#[allow(dead_code, reason = "no test of this binary reads `RecordingWatch::calls`; the dev tests use the rest of the harness")]
mod dev;
#[path = "common/dev_server.rs"]
mod dev_server;
#[path = "common/files_scene.rs"]
mod files_scene;
#[cfg(target_os = "linux")]
#[path = "common/fonts.rs"]
mod fonts;
#[path = "../../ferrobase-build/tests/support/generate_app.rs"]
mod generate_app;
#[path = "common/key_routes.rs"]
mod key_routes;
mod log_lines;
#[path = "common/mailproto_server.rs"]
mod mailproto_server;
#[path = "../../ferrobase-build/tests/support/native_app.rs"]
#[allow(dead_code, reason = "this binary uses a part of the native app helpers")]
mod native_app;
#[path = "../../ferrobase-js/tests/support/native_rows.rs"]
mod native_rows;
#[path = "common/ota.rs"]
mod ota_support;
mod own_process;
mod proof_support;
#[allow(dead_code, reason = "the remote tests of steps 2 and 3 use the rest of the harness")]
mod remote_support;
#[path = "common/server_code.rs"]
mod server_code;
#[path = "common/tls.rs"]
mod tls;

// The test files.
mod audit;
mod audit_trim;
mod auth_api_token_cli;
mod auth_cli;
mod auth_events_call;
mod authority_property;
mod backup_cli;
mod backup_keys;
mod backup_pre_migration;
mod backup_service;
mod base_set;
mod boards;
mod build_command;
mod build_data;
mod build_native;
mod channels;
mod client_packages;
mod config_cli;
mod config_secret_cli;
mod convert;
mod convert_settings;
mod convert_worker;
mod core;
mod data_new_id;
mod data_reindex;
mod data_step;
mod dav_copymove;
mod dav_example;
mod dav_files;
mod dav_locks;
mod dav_props;
mod dav_signin;
mod dav_sync_files;
mod dev_auth;
mod dev_auth_paths;
mod dev_backend;
mod dev_command;
mod dev_lan;
mod dev_native;
mod dev_native_socket;
mod dev_session;
mod dev_shell;
mod dev_socket;
mod dev_symbolicate;
mod dev_tls;
mod dev_watcher;
mod engine_seam;
mod example_slots;
mod facts_3b;
mod faults;
mod file_keys;
mod files_download;
mod files_migrate_cli;
mod files_s3_download;
mod files_s3_serve;
mod files_serve;
mod files_sign;
mod files_thumbs;
mod files_upload;
mod files_v1;
mod grants_app;
mod grants_commands;
mod grants_ops;
mod help_values;
mod instance;
mod jobs_property;
mod js_listeners;
mod late_body;
mod log_serve;
mod logs_cli;
mod mail_app;
mod mail_serve;
mod mail_smtp;
mod mailproto;
mod mailproto_extract;
mod mailproto_migration;
mod mailproto_reads;
mod mailproto_search;
mod mailproto_seed;
mod memory_check;
mod migrate;
mod migrate_peers;
mod migration_pins;
mod npm_base_set;
mod npm_build;
mod npm_live;
mod npm_ops;
mod npm_real_build;
mod npm_settings;
mod operation_direct;
mod operation_live;
mod operation_native;
mod operation_ota;
mod operation_start;
mod org_logs;
mod ota_command;
mod ota_http;
mod ota_patch;
mod ota_serve;
mod ota_store;
mod ota_store_review11;
mod package_command;
mod package_routes;
mod process_state;
mod push_cli;
mod push_keys;
mod push_routes;
mod push_send;
mod push_serve;
mod read_only;
mod readme;
mod reload;
mod remote_call;
mod remote_core_collection;
mod remote_dry_run;
mod remote_env;
mod remote_files;
mod remote_idempotent;
mod remote_json;
mod remote_login_again;
mod remote_logout;
mod remote_mounts;
mod remote_ndjson;
mod remote_pages;
mod remote_pages_masked;
mod remote_plain_http;
mod remote_records;
mod remote_redirect;
mod remote_same_rules;
mod remote_scopes;
mod remote_token_current;
mod remote_token_never_printed;
mod remote_write_answer_rules;
mod reserved_names;
mod route_keys;
mod route_settings;
mod routes_auth;
mod routes_http;
mod rpc;
mod rpc_auth;
mod rust_basic;
mod rust_channels;
mod rust_client;
mod rust_data;
mod rust_follow;
mod rust_groups;
mod rust_handles;
mod rust_listen_tls;
mod rust_listeners;
mod rust_packages;
mod rust_push;
mod rust_routes;
mod rust_routing;
mod rust_rpc;
mod rust_sealed;
mod rust_users;
mod rust_yjs;
mod seat_rule;
mod seed_command;
mod seed_run;
mod seed_rust;
mod seed_settings;
mod seed_snapshot;
mod serve;
mod serve_plain_http;
mod serve_settings;
mod server_filters;
mod server_runtime;
mod server_sql;
mod settings;
mod shard_close;
mod shard_control;
mod shard_convert;
mod shard_http;
mod shard_isolation;
mod shard_listen;
mod shard_measure;
mod shard_open;
mod shard_settings;
mod stack_traces;
mod static_files;
mod test_log_dispatch;
mod test_server;
mod text_log;
mod tls_keys;
mod tls_serve;
mod two_apps;
mod types_command;
mod types_packages;
mod user_fields;
mod utc_zone;
mod yjs_api;
mod yjs_durability;
mod yjs_settings;
mod yjs_test_server;
mod yjs_trigger;
