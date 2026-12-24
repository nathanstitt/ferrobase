//! The integration tests of `ferrobase-js`, in one test binary: each former file of `tests/` is a module, and the
//! helper modules are declared once here.
mod after;
mod audit_actor;
mod audit_registry;
mod auth_delete;
mod auth_events;
mod capabilities;
mod channels;
mod convert;
mod cron;
mod engine;
mod engine_kept;
mod facts_3b;
mod fetch;
mod files;
mod hook_cpu;
mod job_keys;
mod jobs;
mod js_bytes;
mod kv;
mod limits;
mod listeners_call;
mod listeners_load;
mod load;
mod logging;
mod mail;
mod migration_step;
mod native_loops;
mod offboard;
mod package_config;
mod packages_load;
mod packages_primitives;
mod packages_table;
mod pages_call;
mod pool;
mod pool_model;
mod primitives;
mod pure;
mod push;
mod quickjs_facts;
mod reads_of_a_user;
mod registries_call;
mod registries_catalogue;
mod registries_load;
mod route_calls;
mod route_table;
mod rpc;
mod seat;
mod seed_call;
mod seed_clock;
mod seed_put;
mod seed_runtime;
mod server_sessions;
mod settle;
mod shared_abandon;
mod shared_kept;
mod shared_pool;
mod shared_threads;
mod side_requests;
mod stored_step;
mod subtle;
mod swap;
mod test_timer;
mod timers;
mod tokens;
mod user_read_api;
mod web_bodies;
mod web_globals;

#[path = "../../ferrobase-data/tests/support/mod.rs"]
mod data_support;
#[path = "../../ferrobase-data/tests/support/events.rs"]
mod events;
#[path = "support/native_rows.rs"]
mod native_rows;
#[allow(dead_code, reason = "the tests use a part of the support module")]
mod support;
