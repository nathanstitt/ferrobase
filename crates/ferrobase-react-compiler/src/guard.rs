//! A panic of the compiler must not end the build and must not print on stderr.
use std::{cell::Cell, panic::UnwindSafe, sync::Once};

thread_local! {
    /// Set while this thread runs the compiler: the panic hook then prints nothing.
    pub(crate) static QUIET: Cell<bool> = const { Cell::new(false) };
}
static HOOK: Once = Once::new();

/// Runs `work`. A panic in it becomes `Err` with the panic's message, and prints nothing.
pub(crate) fn guard<T>(work: impl FnOnce() -> T + UnwindSafe) -> Result<T, String> {
    HOOK.call_once(|| {
        let before = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if !QUIET.with(Cell::get) {
                before(info);
            }
        }));
    });
    QUIET.with(|quiet| quiet.set(true));
    let result = std::panic::catch_unwind(work);
    QUIET.with(|quiet| quiet.set(false));
    result.map_err(|payload| {
        payload
            .downcast_ref::<&str>()
            .map(ToString::to_string)
            .or_else(|| payload.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "a panic with no message".to_string())
    })
}

#[cfg(test)]
mod tests {
    use super::guard;

    #[test]
    fn a_panic_is_an_error_with_its_message_and_the_next_call_works() {
        let failed = guard(|| -> u32 { panic!("the compiler broke") });
        assert_eq!(failed, Err("the compiler broke".to_string()));
        assert_eq!(guard(|| 7), Ok(7));
    }

    #[test]
    fn a_panic_outside_the_guard_still_reaches_the_hook_of_the_process() {
        // The guard is quiet only for its own closure: after it, the flag is off again.
        let _ = guard(|| -> u32 { panic!("quiet") });
        assert!(!super::QUIET.with(std::cell::Cell::get));
    }
}
