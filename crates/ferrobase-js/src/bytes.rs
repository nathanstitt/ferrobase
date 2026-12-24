//! The one read of the bytes of a JS buffer.
use rquickjs::function::This;
use rquickjs::{ArrayBuffer, Ctx, Function, Object, Persistent, TypedArray, U8Clamped, Value};

/// The original getters of `buffer`, `byteOffset` and `byteLength` of `DataView.prototype`. The engine has no accessor
/// for the window of a `DataView`, so [`js_bytes_to_vec`] calls these. They are taken before any script of the app runs
/// (`capture`; the runtime gets them from `server_module.js`), because a script can replace the getters, `Reflect`, and the global `DataView`.
pub struct DataViewGetters<'js> {
    buffer: Function<'js>,
    offset: Function<'js>,
    length: Function<'js>,
}

/// [`DataViewGetters`] kept across turns of a runtime.
pub(crate) struct SavedGetters([Persistent<Function<'static>>; 3]);

impl<'js> DataViewGetters<'js> {
    /// The getters that `buffer`, `offset` and `length` are: the original ones of `DataView.prototype`.
    pub(crate) fn new(buffer: Function<'js>, offset: Function<'js>, length: Function<'js>) -> DataViewGetters<'js> {
        DataViewGetters { buffer, offset, length }
    }

    /// Takes the getters from `DataView.prototype` as it is now. Call it before any script of the app runs in `ctx`.
    ///
    /// # Errors
    ///
    /// The engine has no `DataView`.
    pub fn capture(ctx: &Ctx<'js>) -> rquickjs::Result<DataViewGetters<'js>> {
        let globals = ctx.globals();
        let describe: Function<'js> = globals.get::<_, Object>("Object")?.get("getOwnPropertyDescriptor")?;
        let prototype: Object<'js> = globals.get::<_, Object>("DataView")?.get("prototype")?;
        let getter =
            |key: &str| -> rquickjs::Result<Function<'js>> { describe.call::<_, Object<'js>>((prototype.clone(), key))?.get("get") };
        Ok(DataViewGetters { buffer: getter("buffer")?, offset: getter("byteOffset")?, length: getter("byteLength")? })
    }

    /// Keeps the getters for later turns of the runtime.
    pub(crate) fn save(&self, ctx: &Ctx<'js>) -> SavedGetters {
        SavedGetters([&self.buffer, &self.offset, &self.length].map(|getter| Persistent::save(ctx, getter.clone())))
    }
}

impl SavedGetters {
    /// The getters in the turn of `ctx`.
    pub(crate) fn restore<'js>(&self, ctx: &Ctx<'js>) -> Option<DataViewGetters<'js>> {
        let [buffer, offset, length] = self.0.clone();
        Some(DataViewGetters { buffer: buffer.restore(ctx).ok()?, offset: offset.restore(ctx).ok()?, length: length.restore(ctx).ok()? })
    }
}

/// Calls the macro `$each` with every element type of a typed array of the engine. [`js_bytes_to_vec`] and
/// [`js_bytes_len`] both use this one list, so the two cannot read different classes.
macro_rules! each_typed_array {
    ($each:ident) => {
        $each!(u8, i8, U8Clamped, u16, i16, u32, i32, u64, i64, f32, f64)
    };
}

/// Copies the bytes of an `ArrayBuffer`, or of the window of a typed array or `DataView`, into a `Vec`. Gives `None`
/// for another value, for a detached buffer, and for a window that is out of its buffer. It leaves no exception pending
/// in the context.
///
/// The window of a typed array comes from the engine's own view (`TypedArray::as_bytes`), not from JS properties. The
/// engine has no such accessor for a `DataView`: its window comes from `views`, the original getters of
/// `DataView.prototype`, called on the view itself. A script cannot change either: not with an own property of the view,
/// and not by replacing the getters, `Reflect` or the global `DataView` (`views` was taken before any script ran). A
/// `DataView` is the only case that runs JS (those getters).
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
pub fn js_bytes_to_vec<'js>(value: &Value<'js>, views: &DataViewGetters<'js>) -> Option<Vec<u8>> {
    let ctx = value.ctx();
    let object = value.as_object()?;
    // Each element type is a class of the engine; the one that matches gives the window of the view. The class test
    // throws nothing.
    macro_rules! typed_array {
        ($($item:ty),*) => {$(
            if let Ok(array) = TypedArray::<$item>::from_object(object.clone()) {
                // SAFETY: see above. The slice is copied in this expression, and no JS runs while it lives.
                let copied = unsafe { array.as_bytes() }.map(<[u8]>::to_vec);
                clear_exception(ctx);
                return copied;
            }
        )*};
    }
    each_typed_array!(typed_array);
    // `from_value` throws for a value that is not an `ArrayBuffer`, and a getter throws for a value that is not a
    // `DataView`: the exception is dropped before the next call into the engine.
    let copied = if let Some(buffer) = ArrayBuffer::from_value(value.clone()) {
        // SAFETY: see above. The slice is copied in this expression, and no JS runs while it lives.
        unsafe { buffer.as_bytes() }.map(<[u8]>::to_vec)
    } else {
        clear_exception(ctx);
        data_view_window(value, views).and_then(|(buffer, offset, length)| {
            // SAFETY: see above. The getters ended; the slice is copied in this expression.
            unsafe { buffer.as_bytes() }.and_then(|all| all.get(offset..offset.checked_add(length)?)).map(<[u8]>::to_vec)
        })
    };
    clear_exception(ctx);
    copied
}

/// The number of bytes that [`js_bytes_to_vec`] would copy from `value`, with no copy and no `unsafe`: the length of the
/// engine's own memory of an `ArrayBuffer` or a typed array (`as_raw`), or the window of a `DataView` from the original
/// getters (`views`). Gives `None` where [`js_bytes_to_vec`] gives `None`. No code of the app runs, and it leaves no
/// exception pending in the context.
pub(crate) fn js_bytes_len<'js>(value: &Value<'js>, views: &DataViewGetters<'js>) -> Option<usize> {
    let ctx = value.ctx();
    let object = value.as_object()?;
    macro_rules! typed_array {
        ($($item:ty),*) => {$(
            if let Ok(array) = TypedArray::<$item>::from_object(object.clone()) {
                clear_exception(ctx);
                return array.as_raw().map(std::ptr::NonNull::len);
            }
        )*};
    }
    each_typed_array!(typed_array);
    let length = if let Some(buffer) = ArrayBuffer::from_value(value.clone()) {
        buffer.as_raw().map(std::ptr::NonNull::len)
    } else {
        clear_exception(ctx);
        data_view_window(value, views).and_then(|(buffer, offset, length)| {
            let all = buffer.as_raw()?.len();
            offset.checked_add(length).filter(|end| *end <= all).map(|_| length)
        })
    };
    clear_exception(ctx);
    length
}

/// Drops the exception that a failed call of the engine left pending; no JS caller is there to see it.
fn clear_exception(ctx: &Ctx<'_>) {
    if ctx.has_exception() {
        let _ = ctx.catch();
    }
}

/// The buffer, the offset and the length of a `DataView`, from its original getters. Gives `None` for a value that is
/// not a `DataView` (the getters throw).
fn data_view_window<'js>(value: &Value<'js>, views: &DataViewGetters<'js>) -> Option<(ArrayBuffer<'js>, usize, usize)> {
    let buffer: Value<'js> = views.buffer.call((This(value.clone()),)).ok()?;
    let offset = views.offset.call((This(value.clone()),)).ok()?;
    let length = views.length.call((This(value.clone()),)).ok()?;
    ArrayBuffer::from_value(buffer).map(|buffer| (buffer, offset, length))
}
