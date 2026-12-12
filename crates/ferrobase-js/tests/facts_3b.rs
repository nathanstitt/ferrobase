//! Facts of part 3b that its tasks depend on (docs/plans/2026-12-12-js-runtime-3b-facts.md, section 6).
//! An upgrade that changes one of them fails here.
use rquickjs::{ArrayBuffer, AsyncContext, AsyncRuntime, Ctx, Function};

fn on_one_thread<T>(work: impl std::future::Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap().block_on(work)
}

/// The routes by which a native function of safe Rust (the workspace forbids `unsafe_code`) can read the bytes of a
/// view: a JS array of numbers (`Array.from(view)`) and a binary string (one char for each byte).
/// Both give the bytes of the view only, not of its whole buffer.
#[test]
fn bytes_cross_a_native_function_in_safe_rust() {
    on_one_thread(async {
        let runtime = AsyncRuntime::new().unwrap();
        let context = AsyncContext::full(&runtime).await.unwrap();
        let (from_array, from_string) = context
            .with(|ctx| {
                let by_array = Function::new(ctx.clone(), |bytes: Vec<u8>| bytes).unwrap();
                let by_string = Function::new(ctx.clone(), |text: String| {
                    text.chars().map(|c| u8::try_from(u32::from(c)).unwrap_or(u8::MAX)).collect::<Vec<u8>>()
                })
                .unwrap();
                ctx.globals().set("by_array", by_array).unwrap();
                ctx.globals().set("by_string", by_string).unwrap();
                ctx.eval::<(), _>(
                    "globalThis.whole = new Uint8Array([0, 1, 2, 255, 128, 7, 8, 9]);
                     globalThis.view = new Uint8Array(whole.buffer, 3, 3);",
                )
                .unwrap();
                let from_array: Vec<u8> = ctx.eval("by_array(Array.from(view))").unwrap();
                let from_string: Vec<u8> = ctx.eval("by_string(String.fromCharCode(...view))").unwrap();
                (from_array, from_string)
            })
            .await;
        assert_eq!(from_array, [255, 128, 7]);
        assert_eq!(from_string, [255, 128, 7]);
    });
}

/// The bytes that Rust gives to JS: `ArrayBuffer::new_copy` allocates through QuickJS and counts against the memory
/// limit of the runtime; `ArrayBuffer::new(Vec)` takes the memory of the Vec, which QuickJS does not count.
#[test]
fn a_buffer_from_rust_counts_against_the_limit_when_it_is_a_copy() {
    const MIB: usize = 1 << 20;
    fn make<'js>(ctx: &Ctx<'js>, copy: bool, size: usize) -> rquickjs::Result<ArrayBuffer<'js>> {
        if copy { ArrayBuffer::new_copy(ctx.clone(), vec![7u8; size]) } else { ArrayBuffer::new(ctx.clone(), vec![7u8; size]) }
    }
    for copy in [true, false] {
        on_one_thread(async move {
            let runtime = AsyncRuntime::new().unwrap();
            runtime.set_memory_limit(16 * MIB).await;
            let context = AsyncContext::full(&runtime).await.unwrap();
            let second_fits = context
                .with(|ctx| {
                    let first = make(&ctx, copy, 10 * MIB).unwrap();
                    ctx.globals().set("first", first).unwrap();
                    let second = make(&ctx, copy, 10 * MIB);
                    if second.is_err() {
                        let _ = ctx.catch();
                    }
                    second.is_ok()
                })
                .await;
            assert_eq!(second_fits, !copy, "copy = {copy}: two 10 MiB buffers under a limit of 16 MiB");
        });
    }
}
