//! The cost of the `JSON.stringify` and `JSON.parse` wrappers of `server_module.js` (G137). Not a test: it measures,
//! and no test asserts its numbers.
//!
//! The app cannot reach the native functions in a Ferrobase runtime, so this runs both in one plain QuickJS runtime
//! with an interrupt handler. The wrapper is the text of `server_module.js` itself; `native.budget` is a function of
//! Rust that does nothing (the real check takes one lock of the runtime's own, twice for each call of a wrapper).
//!
//! Run it in a release build: `cargo run --release -p ferrobase-js --features test-support --example
//! json_stringify_cost`. It prints one line `RESULT` for each row: the median of 15 runs through the native and through
//! the wrapper, in milliseconds, and their ratio.
use std::time::Instant;

use rquickjs::{Context, Function, Object, Runtime};

const MODULE: &str = include_str!("../src/server_module.js");

/// The runs of each row.
const RUNS: usize = 15;

/// The values that the rows use: a batch of 500 records, 100,000 small objects, 1,000,000 integers, and object-heavy
/// JSON texts of 1 MiB and of 2.4 MB.
const VALUES: &str = "
    globalThis.batch = Array.from({ length: 500 }, (_, i) => ({
        id: '01J000000000000000000' + String(i).padStart(5, '0'), title: 'a title of a row ' + i, body: 'x'.repeat(200),
        count: i, price: i * 1.25, done: i % 2 === 0, tags: ['a', 'b'], meta: { by: 'someone', at: 1700000000000 + i },
    }))
    globalThis.objects = Array.from({ length: 100000 }, (_, i) => ({ a: i, b: 'x' }))
    globalThis.ints = Array.from({ length: 1000000 }, (_, i) => i)
    const textOf = (bytes) => {
        const rows = []
        let size = 2
        for (let i = 0; size < bytes; i++) {
            const row = { id: i, name: 'row ' + i, ok: true, list: [1, 2, 3], sub: { a: null } }
            size += NativeStringify(row).length + 1
            rows.push(row)
        }
        return NativeStringify(rows)
    }
    globalThis.mib = textOf(1 << 20)
    globalThis.big = textOf(2400000)
";

fn main() -> rquickjs::Result<()> {
    let wrapper = MODULE
        .split_once("function identity(key, value)")
        .and_then(|(_, rest)| rest.split_once("const JSONStringify = "))
        .map(|(body, _)| format!("function identity(key, value){body}"));
    let Some(wrapper) = wrapper else {
        eprintln!("server_module.js has no wrapper block");
        std::process::exit(1);
    };
    let runtime = Runtime::new()?;
    runtime.set_interrupt_handler(Some(Box::new(|| false)));
    let context = Context::full(&runtime)?;
    context.with(|ctx| {
        let native = Object::new(ctx.clone())?;
        native.set("budget", Function::new(ctx.clone(), || {})?)?;
        ctx.globals().set("native", native)?;
        ctx.eval::<(), _>(
            "globalThis.ReflectApply = Reflect.apply
             globalThis.ArrayIsArray = Array.isArray
             globalThis.NativeStringify = JSON.stringify
             globalThis.NativeParse = JSON.parse",
        )?;
        ctx.eval::<(), _>(format!("{wrapper}\nglobalThis.wrappers = jsonWrappers"))?;
        ctx.eval::<(), _>(VALUES)?;
        let rows = [
            ("stringify, batch of 500 rows", "NativeStringify(batch)", "wrappers.stringify(batch)"),
            ("stringify, 100,000 small objects", "NativeStringify(objects)", "wrappers.stringify(objects)"),
            ("stringify, 1,000,000 integers", "NativeStringify(ints)", "wrappers.stringify(ints)"),
            ("parse, 1 MiB", "NativeParse(mib)", "wrappers.parse(mib)"),
            ("parse, 2.4 MB", "NativeParse(big)", "wrappers.parse(big)"),
        ];
        for (name, native, wrapped) in rows {
            let median = |script: &str| -> rquickjs::Result<f64> {
                let run: Function = ctx.eval(format!("() => {{ {script} }}"))?;
                let mut times = Vec::with_capacity(RUNS);
                for _ in 0..RUNS {
                    let start = Instant::now();
                    run.call::<_, ()>(())?;
                    times.push(start.elapsed().as_secs_f64() * 1000.0);
                }
                times.sort_by(f64::total_cmp);
                Ok(times[RUNS / 2])
            };
            let (native, wrapped) = (median(native)?, median(wrapped)?);
            println!("RESULT {name}: native {native:.3} ms, wrapper {wrapped:.3} ms, ratio {:.2}", wrapped / native);
        }
        Ok(())
    })
}
