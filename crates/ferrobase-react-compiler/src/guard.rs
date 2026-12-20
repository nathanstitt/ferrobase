//! A panic of the compiler must not end the build and must not print on stderr.
//!
//! Only a panic hook sees the place of a panic (the payload holds the message only), and the hook is one for
//! the whole process. The first [`guard`] installs a hook that wraps the hook before it, once (`Once`, so
//! parallel first calls install it one time). It is quiet and keeps the place only on a thread that is in a
//! guard (a thread-local flag), so parallel compiles do not mix their places. If other code sets a hook after
//! that, the guard's hook is gone, and it cannot be put back safely (a hook cannot be compared, and a
//! second wrap on each call would race with that code). Then a caught panic is still an error with its
//! message, with no place, and the new hook sees it. The child-process test shows both behaviours.
use std::{
    cell::{Cell, RefCell},
    panic::UnwindSafe,
    sync::Once,
};

thread_local! {
    /// Set while this thread runs the compiler: the panic hook then prints nothing.
    pub(crate) static QUIET: Cell<bool> = const { Cell::new(false) };
    /// The place of the last quiet panic of this thread, as `file:line`.
    static PLACE: RefCell<Option<String>> = const { RefCell::new(None) };
}
static HOOK: Once = Once::new();

/// Runs `work`. A panic in it becomes `Err` with the panic's message and place (`message (at file:line)`),
/// and prints nothing.
pub(crate) fn guard<T>(work: impl FnOnce() -> T + UnwindSafe) -> Result<T, String> {
    HOOK.call_once(|| {
        let before = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if QUIET.with(Cell::get) {
                let place = info.location().map(|at| relative_place(at.file(), at.line()));
                PLACE.with(|cell| cell.replace(place));
            } else {
                before(info);
            }
        }));
    });
    QUIET.with(|quiet| quiet.set(true));
    PLACE.with(|cell| cell.replace(None));
    let result = std::panic::catch_unwind(work);
    QUIET.with(|quiet| quiet.set(false));
    result.map_err(|payload| {
        let message = payload
            .downcast_ref::<&str>()
            .map(ToString::to_string)
            .or_else(|| payload.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "a panic with no message".to_string());
        match PLACE.with(RefCell::take) {
            Some(place) => format!("{message} (at {place})"),
            None => message,
        }
    })
}

/// `file:line` with no absolute path: a file of a dependency starts at its crate's directory
/// (`oxc_parser-0.158.0/src/lib.rs`), another absolute file is only its name, and a relative file (a crate of
/// this workspace, or the vendored compiler: `vendor/oxc_react_compiler/src/…`) stays as it is.
pub(crate) fn relative_place(file: &str, line: u32) -> String {
    let file = file.replace('\\', "/");
    let relative = if let Some((_, rest)) = file.split_once("/registry/src/") {
        // `rest` is `<index>/<crate>-<version>/...`.
        rest.split_once('/').map_or(rest, |(_, in_crate)| in_crate)
    } else if file.starts_with('/') || file.get(1..2) == Some(":") {
        file.rsplit('/').next().unwrap_or(&file)
    } else {
        &file
    };
    format!("{relative}:{line}")
}

#[cfg(test)]
mod tests {
    use super::{guard, relative_place};

    #[test]
    fn a_panic_is_an_error_with_its_message_and_place_and_the_next_call_works() {
        let line = line!() + 1;
        let failed = guard(|| -> u32 { panic!("the compiler broke") });
        assert_eq!(failed, Err(format!("the compiler broke (at crates/ferrobase-react-compiler/src/guard.rs:{line})")));
        assert_eq!(guard(|| 7), Ok(7));
    }

    #[test]
    fn the_place_of_a_panic_in_a_dependency_holds_no_absolute_path() {
        let file = "/home/ci/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/oxc_parser-0.158.0/src/lib.rs";
        assert_eq!(relative_place(file, 9), "oxc_parser-0.158.0/src/lib.rs:9");
        assert_eq!(relative_place("/somewhere/else/x.rs", 3), "x.rs:3");
        assert_eq!(relative_place("crates/a/src/b.rs", 4), "crates/a/src/b.rs:4");
        // Cargo gives the vendored compiler's files as paths from the workspace root.
        let vendored = "vendor/oxc_react_compiler/src/react_compiler/entrypoint/program.rs";
        assert_eq!(relative_place(vendored, 5), format!("{vendored}:5"));
    }

    #[test]
    fn a_panic_outside_the_guard_still_reaches_the_hook_of_the_process() {
        // The guard is quiet only for its own closure: after it, the flag is off again.
        let _ = guard(|| -> u32 { panic!("quiet") });
        assert!(!super::QUIET.with(std::cell::Cell::get));
    }

    /// The child mode of [`the_hook_of_the_process_in_a_child`]; a panic hook is for the whole process, so each
    /// mode runs in a process of its own.
    const CHILD: &str = "FERROBASE_RC_GUARD_CHILD";
    const NAME: &str = "guard::tests::the_hook_of_the_process_in_a_child";

    fn child(mode: &str) -> (bool, String) {
        let exe = std::env::current_exe().unwrap_or_else(|e| panic!("{e}"));
        let output = std::process::Command::new(exe)
            .args(["--exact", NAME, "--nocapture", "--test-threads=1"])
            .env(CHILD, mode)
            .output()
            .unwrap_or_else(|e| panic!("{e}"));
        (output.status.success(), String::from_utf8_lossy(&output.stderr).into_owned())
    }

    #[test]
    fn the_hook_of_the_process_in_a_child() {
        match std::env::var(CHILD).as_deref() {
            // After the guard installs its hook, a panic outside the guard prints the default message.
            Ok("outside") => {
                let _ = guard(|| -> u32 { panic!("inside the guard") });
                let outside = ferrobase_spawn::spawn_thread(|| panic!("outside the guard")).join();
                assert!(outside.is_err());
            }
            // The limit: a hook set after the first guard replaces the guard's hook. A panic in the guard is
            // still an error with its message, but it has no place, and the new hook sees it.
            Ok("replaced") => {
                let _ = guard(|| 0);
                std::panic::set_hook(Box::new(|_| eprintln!("the other hook")));
                assert_eq!(guard(|| -> u32 { panic!("inside the guard") }), Err("inside the guard".to_string()));
            }
            Ok(other) => panic!("no child mode {other}"),
            Err(_) => {
                let (ok, stderr) = child("outside");
                assert!(ok, "{stderr}");
                assert!(stderr.contains("panicked at") && stderr.contains("outside the guard"), "{stderr}");
                assert!(!stderr.contains("inside the guard"), "{stderr}");
                let (ok, stderr) = child("replaced");
                assert!(ok, "{stderr}");
                assert!(stderr.contains("the other hook"), "{stderr}");
            }
        }
    }
}
