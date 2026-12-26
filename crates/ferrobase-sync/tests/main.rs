//! The integration tests of the sync server, in one test binary: each former test file is a module. The shared helpers
//! (of this crate and of the data core) are modules of the crate root, once.

#[path = "../../ferrobase-data/tests/support/aggregate_model.rs"]
mod aggregate_model;
#[path = "../../ferrobase-data/tests/support/events.rs"]
#[allow(dead_code, reason = "this binary uses a part of the log capture of the data core")]
mod events;
#[path = "support/notes_strategies.rs"]
mod notes_strategies;

mod aggregates;
mod aggregates_property;
mod audit;
mod auth;
mod calls;
mod channels;
mod client_helper;
mod client_write;
mod dependent;
mod dependent_peers;
mod dependent_property;
mod dependent_stress;
mod envelope;
mod existence;
mod expand;
mod expand_property;
mod field_read;
mod generation;
mod guard_race;
mod head_timeout;
mod hooks;
mod http1_only;
mod keys;
mod keys_property;
mod limits;
mod logging;
mod new_database_id;
mod null_rules;
mod ordered;
mod protocol;
mod reconnect;
mod reconnect_property;
mod restart_in_process;
mod search;
mod search_property;
mod search_security;
mod session_rules;
mod signals;
mod sub_queries;
mod time;
mod write_keys;
mod yjs_access;
mod yjs_awareness;
mod yjs_rooms;
mod yjs_schema;
mod yjs_share;
mod yjs_text;
mod yjs_wire;
mod yjs_write;
