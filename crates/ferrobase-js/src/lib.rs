//! Runs package server code in QuickJS. A row crosses the boundary as JSON text only, so no value is ever part of
//! script text. Server code sees each value as JavaScript: a `json` field as the object, array or plain value it
//! holds, a `bool` as a boolean and a `date` as a number.
//!
//! `evaluate_pure` runs one script (a package's schema bundle) in a context with no clock, no random
//! source and no I/O, and returns its result as JSON text.
//!
//! `RuntimeThread` runs the server bundle (`server/index.js`, an ES module) on its own thread, with the
//! module `ferrobase:server`, and gives its registration table (`Registrations`). The thread runs calls (`CallStart`),
//! one at a time: a write thread (`RuntimeKind::Write`) has one runtime for its calls, and a shared thread
//! (`RuntimeKind::Shared`) gives each call a runtime of its own.
//!
//! `Pool` holds the runtimes of an app's server code and implements `ferrobase_data::ServerCode`: a client batch that
//! can need a hook takes a write runtime (`Lease`) from one queue in arrival order, runs its guards before the
//! transaction, and runs its hooks on that runtime inside the transaction.
//!
//! `Jobs` runs the jobs of `_jobs`: it claims a due job, runs it on a place of a shared thread, and retries or fails it.
//!
//! A known open class: the engine does not poll the interrupt handler in some of its native loops (`join`, `sort`, a
//! spread and others on a sparse array or an array-like with a length of 2^32 or more; `tests/native_loops.rs` lists
//! them). A load that reaches one ends with `LoadError::Timeout` after the wall backstop of its limit (two times the
//! limit) plus `THREAD_GRACE`, and its thread is abandoned. A bounded native call that runs longer than that is
//! abandoned though it would end; such a thread ends later by itself and frees its runtime. A call in an endless
//! native loop holds one core and its memory until the process ends. Only a patch of the engine or a runtime in a
//! separate process closes the class; the owner decides.

mod after;
pub mod audit;
mod audit_log;
pub mod auth_delete;
pub mod auth_events;
mod build_hook;
mod bundle;
mod bytes;
mod call;
pub mod channels;
mod compress;
pub mod convert;
mod cron;
mod egress;
mod engine;
mod error;
mod fetch;
mod files;
mod heap;
mod jobs;
mod lease;
pub mod listener_call;
pub mod listeners;
pub mod mail;
mod migration_step;
mod package_config;
pub mod package_sessions;
pub mod pages;
mod pool;
mod primitives;
mod pure;
pub mod push;
mod queue;
pub mod registries;
mod resolver;
mod route_call;
mod routes;
pub mod rpc;
mod runtime;
pub mod seed;
mod seed_clock;
mod shared;
mod side;
mod stack;
mod table;
mod tokens;
mod trace;
mod user_reads;
mod watchdog;
mod web;
mod web_crypto;
mod web_natives;
mod yjs;
pub use yjs::{
    AppYjs, NativeTrigger, NativeTriggerFailure, NativeTriggerRun, RestoreCopy, ShareRequest, TriggerRun, YjsCallError, YjsCaller,
    YjsErrorCode, YjsFuture, log_other_package, share_token,
};

pub use bundle::{Bundle, BundleModule, BundlePackage, instance_of, module_of};
pub use bytes::{DataViewGetters, js_bytes_to_vec};
pub use call::{CallEnd, CallEvent, CallStart, CallTarget, EventSink, RuntimeKind, ThreadGone, TimeoutOf};
pub use cron::{Cron, CronRefusal, CronWaits};
pub use egress::{EgressGuard, EgressLookupError, EgressRefused, EgressSettings};
pub use engine::load_backstop;
pub use error::{LoadError, RegistryRefusal};
// The schedule is in `ferrobase-config`, so that the router of plan 9-2 has it with no JS engine (prep R-6).
pub use ferrobase_config::{CronError, CronSpec};
pub use files::{AppThumb, AppThumbFuture, AppThumbRefusal, AppThumbs};
pub use jobs::{JobSettings, Jobs, JobsPoolSource, RunnerKind, UnendedRun};
pub use lease::Lease;
pub use listener_call::{
    ConnIdentity, ListenerAnswer, ListenerAuth, ListenerAuthError, ListenerCallFailure, ListenerCallInput, ListenerOutput, ListenerSlot,
    NextFrame, OutputGone,
};
pub use listeners::{ListenerEntry, ListenerOptions};
pub use migration_step::PoolDataSteps;
pub use package_config::{PackageConfig, PackageSecretError, PackageSecrets};
pub use pages::FrameAncestors;
#[cfg(feature = "test-support")]
pub use pool::OutgoingEvent;
pub use pool::{
    AFTER_RUNS_PER_THREAD, DEFAULT_IDLE_RUNTIMES, DEFAULT_STREAM_CALLS, Pool, PoolCounts, PoolError, PoolId, PoolKey, PoolSettings,
    RouteHold, SeedTimers, SessionFor, StreamFit, WAIT_GUARD, default_after_calls, default_server_sessions, place_bytes, places_at,
    places_in, route_cap_of, stream_cap_of,
};
pub use pure::{MAX_RESULT_BYTES, evaluate_pure};
pub use queue::QUEUE_FULL_LOG_PERIOD;
pub use registries::{
    Cardinality, Catalogue, CatalogueError, EntryOutcome, RegistryAnswer, RegistryDecl, RegistryError, RegistryForm, RegistryValue,
    ValueCheck, ValueFault,
};
pub use route_call::{
    ADDRESS_HEADERS, BodyEnd, CallerCheck, CallerGone, ClientAddress, READ_ONLY_RETRY_AFTER_SECONDS, Recheck, RouteBody, RouteChannels,
    RouteIdentity, RouteLimits, RouteRequest, RouteResponse, RouteResponseBody, RouteScopes, ScopeNeed, answer_of,
};
pub use routes::{MAX_ROUTE_PATH_BYTES, MAX_ROUTE_SEGMENTS, RouteEntry, RouteLookup, RouteMatch, RouteMethod, RoutePattern, RouteTable};
#[cfg(feature = "test-support")]
pub use runtime::time_interrupts_off_for_tests;
pub use runtime::{EngineCounts, LOG_BUDGET_BYTES, MAX_KEPT_RUNTIMES, MAX_LOG_TEXT_BYTES, RuntimeSettings, RuntimeThread, THREAD_GRACE};
#[cfg(feature = "test-support")]
pub use shared::LIMIT_HELD_AFTER_WAKE;
#[cfg(feature = "test-support")]
pub use shared::SharedTestCounts;
pub use shared::{CallError, Class, Place, TopCall, TopTarget, call_backstop};
pub use side::CHUNK_BYTES;
pub use stack::{MAX_MAP_BYTES, StackMap};
pub use table::{
    CronEntry, MAX_ADDRESS_BYTES, MAX_CRON_SPEC_BYTES, MAX_JOB_ATTEMPTS, MAX_JOB_NAME_BYTES, MAX_OPERATION_BYTES, MAX_POSITION_BYTES,
    MAX_REGISTRATIONS, MIN_TRIGGER_DELAY_MS, RESERVED_PAGE_SEGMENTS, RawRegistration, Registration, RegistrationKind, Registrations,
    RegistryEntry, after_fingerprint, job_name_ok, yjs_field_of,
};
pub use tokens::{ByteSource, TokenKey, Verified, claimed_subject, digit_of, make_code, verify};
pub use trace::TraceContext;
#[cfg(feature = "test-support")]
pub use watchdog::WatchdogPauses;

use std::time::Duration;

/// The time that loading a script may take: a schema bundle in `evaluate_pure`. Loading runs once, at start; a short
/// limit would make the start fail on a loaded machine.
pub const LOAD_LIMIT: Duration = Duration::from_secs(5);
