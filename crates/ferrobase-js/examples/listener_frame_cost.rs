//! The cost of one frame of a JS listener (docs/specs/2026-12-14-js-3c-registries-listeners-design.md, section 14, item 3
//! and risk 1; plan 3c-2, Task 9, Step 1 and fact B6). Not a test: it measures, and no test asserts its numbers.
//!
//! It defines the listener `notes.hello` of the example app (the same `onConnect` and `onFrame`), starts a pool with one
//! shared thread of one place, and runs 1,000 frames through `Pool::listener_call`, one after the other, with
//! `idle_runtimes` 0 and then 1. Each frame is `PING`, which the listener answers with `ERR`. The time of one frame runs
//! from the call of `listener_call` to its answer. It prints one line `RESULT` with the load average of the machine and,
//! for each setting, the median and the 99th percentile of the microseconds of one frame.
//!
//! Run it in a release build: `cargo run --release -p ferrobase-js --features test-support --example
//! listener_frame_cost`.
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use ferrobase_data::{Grants, PackageName, Schema};
use ferrobase_js::listener_call::{AuthFuture, WriteFuture};
use ferrobase_js::{
    Bundle, ConnIdentity, ListenerAuth, ListenerCallInput, ListenerOutput, ListenerSlot, OutputGone, Pool, PoolSettings, RuntimeSettings,
};
use ferrobase_listen::framed::{ByteBudget, Recorder, Writer};
use zeroize::Zeroizing;

/// The count of frames of each run.
const FRAMES: usize = 1000;

/// The memory limit of the runtime of one call: 16 MiB.
const CALL_MEMORY: usize = 16 * 1024 * 1024;

/// The listener of the example app (`example/packages/notes/server/hello-listener.ts`), as plain JavaScript.
const CODE: &str = r#"import { listeners } from 'ferrobase:server'
listeners.define('notes.hello', {
    port: 7000,
    closeReply: 'BYE\r\n',
    async onConnect(ctx) {
        await ctx.write('HELLO\r\n')
        return { state: { greeted: true } }
    },
    async onFrame(frame, ctx) {
        const line = new TextDecoder().decode(frame)
        if (line === 'QUIT') {
            await ctx.write('BYE\r\n')
            return { close: true }
        }
        await ctx.write('ERR\r\n')
    },
})
"#;

/// A schema with one collection: the pool needs a schema, and the listener does not read it.
const SCHEMA: &str = r#"{
    "formatVersion": 7,
    "collections": {
        "notes": {
            "fields": { "title": { "type": "text", "required": false } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

/// The output of the connection over a recording `Writer`.
struct Out(Writer);

impl ListenerOutput for Out {
    fn write<'a>(&'a self, bytes: &'a [u8]) -> WriteFuture<'a> {
        Box::pin(async move { self.0.write(bytes).await.map_err(|_| OutputGone) })
    }
}

/// A bearer check that knows no token: the frames of the measurement do not sign in.
struct NoTokens;

impl ListenerAuth for NoTokens {
    fn authenticate(&self, _token: Zeroizing<String>, _peer: std::net::IpAddr) -> AuthFuture {
        Box::pin(async { Err::<ConnIdentity, _>(ferrobase_js::ListenerAuthError::Invalid) })
    }

    fn refused(&self, _peer: std::net::IpAddr) {}
}

fn die(message: &str) -> ! {
    eprintln!("{message}");
    std::process::exit(1)
}

fn main() {
    let load_start = load_average();
    let (median_0, p99_0) = frames(0);
    let (median_1, p99_1) = frames(1);
    let load_end = load_average();
    println!(
        "RESULT frames={FRAMES} load_start={load_start} load_end={load_end} median_0={median_0} p99_0={p99_0} median_1={median_1} \
         p99_1={p99_1}"
    );
}

/// The median and the 99th percentile, in microseconds, of one frame of `notes.hello` through `Pool::listener_call`, with
/// `idle_runtimes` idle runtimes.
fn frames(idle_runtimes: usize) -> (u128, u128) {
    let package = PackageName::parse("notes").unwrap_or_else(|error| die(&format!("the package name is wrong: {error}")));
    let schema = Schema::from_compiled(&package, SCHEMA).unwrap_or_else(|error| die(&format!("the schema does not parse: {error}")));
    let settings = PoolSettings {
        write_runtimes: 2,
        server_sessions: 1,
        shared_threads: 1,
        runtime: RuntimeSettings::default(),
        shared_call_memory_bytes: CALL_MEMORY,
        shared_thread_memory_bytes: CALL_MEMORY,
        turn_limit: Duration::from_secs(3600),
        idle_runtimes,
        listener_calls: 1,
        ..PoolSettings::default()
    };
    let mut bundle = Bundle::single(package.clone(), CODE, None, "listener-frame-cost");
    bundle.grants.set(package, Grants { listen: vec!["hello".to_string()], ..Grants::app_code() });
    let pool = Pool::start(bundle, Arc::new(schema), settings).unwrap_or_else(|error| die(&format!("the pool did not start: {error}")));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap_or_else(|error| die(&format!("the tokio runtime did not start: {error}")));
    let Some((hold, entry)) = pool.hold_listener("notes.hello") else { die("the bundle does not define notes.hello") };
    let (writer, recorder): (Writer, Recorder) = Writer::recording(ByteBudget::new(16 * 1024 * 1024));
    let slot = Arc::new(ListenerSlot::new(Arc::new(Out(writer)), Arc::new(NoTokens)));
    let limit = Duration::from_secs(60);
    let mut times = Vec::with_capacity(FRAMES);
    let mut state = None;
    runtime.block_on(async {
        for index in 0..=FRAMES {
            // The first call is `onConnect`; it is not timed. The others are frames.
            let frame = (index > 0).then(|| Bytes::from_static(b"PING"));
            let input = ListenerCallInput {
                listener: "notes.hello".to_string(),
                connection: "cost-1".to_string(),
                peer: "127.0.0.1:5000".to_string(),
                state: state.clone(),
                frame,
            };
            let started = Instant::now();
            let answer = pool.listener_call(&hold, &entry, input, slot.clone(), limit, limit).await;
            let elapsed = started.elapsed().as_micros();
            match answer {
                Ok(answer) => state = answer.state.or(state.take()),
                Err(failure) => die(&format!("a listener call failed: {failure:?}")),
            }
            let written = recorder.take();
            let expected: &[u8] = if index == 0 { b"HELLO\r\n" } else { b"ERR\r\n" };
            if written != expected {
                die("a call wrote other bytes than the listener writes");
            }
            if index > 0 {
                times.push(elapsed);
            }
        }
    });
    times.sort_unstable();
    (times[times.len() / 2], times[times.len() * 99 / 100])
}

/// The load average of the machine, as text.
fn load_average() -> String {
    std::process::Command::new("uptime")
        .output()
        .ok()
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .and_then(|text| text.split("load average").nth(1).map(|rest| rest.trim_start_matches([':', 's', ' ']).trim().replace(' ', "/")))
        .unwrap_or_else(|| "unknown".to_string())
}
