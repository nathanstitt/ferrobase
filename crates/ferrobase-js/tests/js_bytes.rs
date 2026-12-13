//! `js_bytes_to_vec` (ruling 38, fact F48): the bytes of a JS buffer or view, copied into a `Vec`.
use ferrobase_js::{DataViewGetters, js_bytes_to_vec};
use rquickjs::{Context, Runtime, Value};

/// The bytes of the value of `script`, with the getters taken before the script ran, as the runtime takes them.
fn bytes_of(script: &str) -> Option<Vec<u8>> {
    bytes_and_pending(script).0
}

/// As `bytes_of`, and whether an exception is pending in the context after the call.
fn bytes_and_pending(script: &str) -> (Option<Vec<u8>>, bool) {
    let runtime = Runtime::new().unwrap();
    let context = Context::full(&runtime).unwrap();
    context.with(|ctx| {
        let views = DataViewGetters::capture(&ctx).unwrap();
        let value: Value = ctx.eval(script).unwrap();
        let bytes = js_bytes_to_vec(&value, &views);
        (bytes, ctx.has_exception())
    })
}

#[test]
fn no_exception_stays_pending_after_a_copy() {
    let whole = "const whole = new Uint8Array([0, 1, 2, 3, 4, 5, 6, 7]);";
    for script in [
        format!("{whole} whole"),
        format!("{whole} whole.buffer"),
        format!("{whole} new DataView(whole.buffer, 5, 2)"),
        "({})".to_string(),
        "'text'".to_string(),
        "const v = new Uint8Array([1, 2]); v.buffer.transfer(); v".to_string(),
        "const b = new ArrayBuffer(8, { maxByteLength: 8 }); const v = new Uint8Array(b, 2, 4); b.resize(3); v".to_string(),
        "const b = new ArrayBuffer(2); new DataView(b); b.transfer(); new DataView(new ArrayBuffer(1))".to_string(),
    ] {
        assert!(!bytes_and_pending(&script).1, "an exception is pending after {script}");
    }
}

#[test]
fn a_view_out_of_bounds_on_a_shrunk_resizable_buffer_gives_none() {
    let script = "const b = new ArrayBuffer(8, { maxByteLength: 8 }); const v = new Uint8Array(b, 2, 4); b.resize(3); v";
    assert_eq!(bytes_of(script), None);
}

#[test]
fn replaced_intrinsics_change_no_window_and_make_no_bytes_of_a_plain_object() {
    let whole = "const whole = new Uint8Array([0, 1, 2, 3, 4, 5, 6, 7]);";
    let getter = "Object.defineProperty(DataView.prototype, 'byteOffset', { get() { return 0 } });";
    assert_eq!(bytes_of(&format!("{whole} {getter} new DataView(whole.buffer, 5, 2)")), Some(vec![5, 6]));
    let reflect = "Reflect.get = (target, key) => (key === 'buffer' ? whole.buffer : key === 'byteOffset' ? 1 : 3);";
    assert_eq!(bytes_of(&format!("{whole} {reflect} new DataView(whole.buffer, 5, 2)")), Some(vec![5, 6]));
    assert_eq!(bytes_of(&format!("{whole} {reflect} ({{}})")), None);
    let global = "globalThis.DataView = { prototype: { get buffer() { return whole.buffer }, get byteOffset() { return 6 }, get byteLength() { return 2 } } };";
    assert_eq!(bytes_of(&format!("{whole} {global} ({{}})")), None);
    assert_eq!(bytes_of(&format!("{whole} const view = new DataView(whole.buffer, 5, 2); {global} view")), Some(vec![5, 6]));
}

#[test]
fn a_plain_buffer_gives_all_its_bytes() {
    assert_eq!(bytes_of("new Uint8Array([1, 2, 3, 255]).buffer"), Some(vec![1, 2, 3, 255]));
    assert_eq!(bytes_of("new ArrayBuffer(0)"), Some(Vec::new()));
}

#[test]
fn a_view_gives_its_window_and_not_its_buffer() {
    let whole = "const whole = new Uint8Array([0, 1, 2, 3, 4, 5, 6, 7]);";
    assert_eq!(bytes_of(&format!("{whole} new Uint8Array(whole.buffer, 2, 3)")), Some(vec![2, 3, 4]));
    assert_eq!(bytes_of(&format!("{whole} new DataView(whole.buffer, 5, 2)")), Some(vec![5, 6]));
    // The length of a typed array is in elements: 2 elements of 2 bytes from offset 2.
    assert_eq!(bytes_of(&format!("{whole} new Uint16Array(whole.buffer, 2, 2)")), Some(vec![2, 3, 4, 5]));
    assert_eq!(bytes_of(&format!("{whole} whole.subarray(6)")), Some(vec![6, 7]));
}

#[test]
fn another_value_gives_none() {
    assert_eq!(bytes_of("({ buffer: 1 })"), None);
    assert_eq!(bytes_of("'text'"), None);
    assert_eq!(bytes_of("[1, 2]"), None);
}

#[test]
fn a_detached_buffer_gives_none() {
    assert_eq!(bytes_of("const b = new Uint8Array([1, 2]).buffer; b.transfer(); b"), None);
    assert_eq!(bytes_of("const v = new Uint8Array([1, 2]); v.buffer.transfer(); v"), None);
}

#[test]
fn a_view_with_shadowed_properties_still_gives_its_real_window() {
    let shadow = "const shadow = (v) => { for (const key of ['buffer', 'byteOffset', 'byteLength', 'length']) { \
                  Object.defineProperty(v, key, { value: key === 'buffer' ? new ArrayBuffer(100) : 50 }); } return v; };\
                  const whole = new Uint8Array([0, 1, 2, 3, 4, 5, 6, 7]);";
    assert_eq!(bytes_of(&format!("{shadow} shadow(new Uint8Array(whole.buffer, 2, 3))")), Some(vec![2, 3, 4]));
    assert_eq!(bytes_of(&format!("{shadow} shadow(new Uint16Array(whole.buffer, 2, 2))")), Some(vec![2, 3, 4, 5]));
    assert_eq!(bytes_of(&format!("{shadow} shadow(new Float64Array(whole.buffer, 0, 1))")), Some(vec![0, 1, 2, 3, 4, 5, 6, 7]));
    assert_eq!(bytes_of(&format!("{shadow} shadow(new DataView(whole.buffer, 5, 2))")), Some(vec![5, 6]));
}

#[test]
fn a_resizable_buffer_gives_its_size_after_a_resize() {
    let make = "const b = new ArrayBuffer(2, { maxByteLength: 8 }); new Uint8Array(b).set([1, 2]);";
    assert_eq!(bytes_of(&format!("{make} b.resize(5); b")), Some(vec![1, 2, 0, 0, 0]));
    // A view with no fixed length follows the buffer.
    assert_eq!(bytes_of(&format!("{make} const v = new Uint8Array(b); b.resize(4); v")), Some(vec![1, 2, 0, 0]));
    assert_eq!(bytes_of(&format!("{make} b.resize(1); b")), Some(vec![1]));
}
