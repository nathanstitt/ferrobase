//! The one read of the bytes of a JS buffer.
use rquickjs::{ArrayBuffer, Function, Object, TypedArray, U8Clamped, Value};

/// Copies the bytes of an `ArrayBuffer`, or of the window of a typed array or `DataView`, into a `Vec`. Gives `None`
/// for another value, for a detached buffer, and for a window that is out of its buffer.
///
/// The window of a typed array comes from the engine's own view (`TypedArray::as_bytes`), not from JS properties, so a
/// script cannot change it with `Object.defineProperty(view, 'byteOffset', ...)`. The engine has no such accessor for a
/// `DataView`: its window comes from the getters of `DataView.prototype`, called on the view itself (`Reflect.get`), so
/// an own property of the view does not shadow them. A `DataView` is the only case that runs JS (those getters).
///
/// Why it needs `unsafe`: rquickjs 0.15 has no safe path to read the bytes of a buffer (`as_bytes` and `as_slice` are
/// `unsafe fn`), and the other paths cost an extra copy or a JS number for each byte (`Array.from(view)`, a binary
/// string).
///
/// Why it is sound: the slice of `as_bytes` aliases memory that the JS engine owns, and JS could write to it, detach it
/// or move it. Here the slice lives for one expression, `to_vec` copies it at once, and no JS runs in that time: the
/// calls that read the window (the `DataView` getters) end before the slice exists. The thread that calls this function
/// holds the context (the `Value` is bound to it), and QuickJS is single-threaded, so no other thread touches the
/// buffer.
///
/// Unsafe approved by the project owner on 2026-12-12; any other unsafe needs a new owner approval.
#[allow(unsafe_code)]
pub fn js_bytes_to_vec<'js>(value: &Value<'js>) -> Option<Vec<u8>> {
    if let Some(buffer) = ArrayBuffer::from_value(value.clone()) {
        // SAFETY: see above. The slice is copied in this expression, and no JS runs while it lives.
        return unsafe { buffer.as_bytes() }.map(<[u8]>::to_vec);
    }
    let object = value.as_object()?;
    // Each element type is a class of the engine; the one that matches gives the window of the view.
    macro_rules! typed_array {
        ($($item:ty),*) => {$(
            if let Ok(array) = TypedArray::<$item>::from_object(object.clone()) {
                // SAFETY: see above. The slice is copied in this expression, and no JS runs while it lives.
                return unsafe { array.as_bytes() }.map(<[u8]>::to_vec);
            }
        )*};
    }
    typed_array!(u8, i8, U8Clamped, u16, i16, u32, i32, u64, i64, f32, f64);
    let (buffer, offset, length) = data_view_window(value)?;
    // SAFETY: see above. The slice is copied in this expression, and no JS runs while it lives.
    unsafe { buffer.as_bytes() }.and_then(|all| all.get(offset..offset.checked_add(length)?)).map(<[u8]>::to_vec)
}

/// The buffer, the offset and the length of a `DataView`, from the getters of `DataView.prototype`. Gives `None` for a
/// value that is not a `DataView` (the getters throw).
fn data_view_window<'js>(value: &Value<'js>) -> Option<(ArrayBuffer<'js>, usize, usize)> {
    let ctx = value.ctx();
    let read = || -> rquickjs::Result<Option<(ArrayBuffer<'js>, usize, usize)>> {
        let reflect_get: Function = ctx.globals().get::<_, Object>("Reflect")?.get("get")?;
        let prototype: Object = ctx.globals().get::<_, Object>("DataView")?.get("prototype")?;
        let buffer: Value = reflect_get.call((prototype.clone(), "buffer", value.clone()))?;
        let offset = reflect_get.call((prototype.clone(), "byteOffset", value.clone()))?;
        let length = reflect_get.call((prototype, "byteLength", value.clone()))?;
        Ok(ArrayBuffer::from_value(buffer).map(|buffer| (buffer, offset, length)))
    };
    match read() {
        Ok(window) => window,
        Err(_) => {
            // The getter threw: drop the pending exception, as no JS caller is there to see it.
            let _ = ctx.catch();
            None
        }
    }
}
