//! The one read of the bytes of a JS buffer.
use rquickjs::{ArrayBuffer, Value};

/// Copies the bytes of an `ArrayBuffer`, or of the window (`byteOffset`, `byteLength`) of a typed array or `DataView`,
/// into a `Vec`. Gives `None` for another value, for a detached buffer, and for a window that is out of its buffer.
///
/// Why it needs `unsafe`: rquickjs 0.15 has no safe path to read the bytes of a buffer (`as_bytes` and `as_slice` are
/// `unsafe fn`), and the other paths cost an extra copy or a JS number for each byte (`Array.from(view)`, a binary
/// string).
///
/// Why it is sound: the slice of `as_bytes` aliases memory that the JS engine owns, and JS could write to it, detach it
/// or move it. Here the slice lives for one expression, `to_vec` copies it at once, and no JS runs in that time: the
/// calls that read the window (`buffer`, `byteOffset`, `byteLength`) end before the slice exists. The thread that
/// calls this function holds the context (the `Value` is bound to it), and QuickJS is single-threaded, so no other
/// thread touches the buffer.
///
/// Unsafe approved by the project owner on 2026-12-12; any other unsafe needs a new owner approval.
#[allow(unsafe_code)]
pub fn js_bytes_to_vec<'js>(value: &Value<'js>) -> Option<Vec<u8>> {
    let (buffer, offset, length): (ArrayBuffer<'js>, usize, Option<usize>) = match ArrayBuffer::from_value(value.clone()) {
        Some(buffer) => (buffer, 0, None),
        None => {
            let object = value.as_object()?;
            let buffer = ArrayBuffer::from_value(object.get("buffer").ok()?)?;
            (buffer, object.get("byteOffset").ok()?, Some(object.get::<_, usize>("byteLength").ok()?))
        }
    };
    // SAFETY: see above. The slice is copied in this expression, and no JS runs while it lives.
    unsafe { buffer.as_bytes() }.and_then(|all| all.get(offset..offset.checked_add(length.unwrap_or(all.len()))?)).map(<[u8]>::to_vec)
}
