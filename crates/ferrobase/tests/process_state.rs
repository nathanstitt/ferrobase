//! The scan of process-wide state (plan 9-0, Task 1).
//!
//! The test reads the source text of `crates/*/src/**/*.rs`, removes comments and string literals, and finds the items
//! that are shared by each org of one process: a `static`, a `thread_local!`, a panic hook, a global tracing
//! subscriber, a `umask`, an env change. Each finding must be on `ALLOWED` with a class and a reason. This is a scan
//! of our own source only: a `static` that a macro of a dependency makes is not seen.
use std::path::{Path, PathBuf};

/// Why an item is permitted.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Class {
    /// Process-wide by nature: it holds no org data, or it guards a resource of the process.
    Nature,
    /// Only a test build has it (`#[cfg(test)]` or `#[cfg(feature = "test-support")]`).
    TestOnly,
}

/// One process-wide item that is permitted, and why.
struct Allowed {
    /// The path below the repository root, for example `crates/ferrobase-js/src/egress.rs`.
    path: &'static str,
    /// The name of the item (`REFUSED_RANGES`), or the call (`set_hook`, `umask`, `set_global_default`, `init`).
    item: &'static str,
    class: Class,
    /// One sentence: why the item holds no org state, or the owner question that it waits for.
    reason: &'static str,
}

/// Each process-wide item of `crates/*/src`, with its class and its reason. The list is sorted by path.
const ALLOWED: &[Allowed] = &[
    Allowed {
        path: "crates/ferrobase-auth/src/http/mod.rs",
        item: "ROUTES",
        class: Class::Nature,
        reason: "A const-like table of the routes: it is immutable and holds no org data.",
    },
    Allowed {
        path: "crates/ferrobase-auth/src/password.rs",
        item: "COMMON_ZLIB",
        class: Class::Nature,
        reason: "The compressed common-password list: immutable bytes.",
    },
    Allowed {
        path: "crates/ferrobase-auth/src/password.rs",
        item: "COMMON_TEXT",
        class: Class::Nature,
        reason: "The common-password list after it is unpacked once: immutable.",
    },
    Allowed {
        path: "crates/ferrobase-auth/src/password.rs",
        item: "COMMON",
        class: Class::Nature,
        reason: "The common-password words: immutable and the same for each org.",
    },
    Allowed {
        path: "crates/ferrobase-auth/src/secrets.rs",
        item: "WRAPPED",
        class: Class::Nature,
        reason: "A const-like table of the wrapped secret names: immutable.",
    },
    Allowed {
        path: "crates/ferrobase-auth/src/test_support.rs",
        item: "HOME",
        class: Class::TestOnly,
        reason: "The shared test home of the auth tests: only a test build has it.",
    },
    Allowed {
        path: "crates/ferrobase-backup/src/target.rs",
        item: "HELD_ROOTS",
        class: Class::Nature,
        reason: "An fcntl record lock is per process, so two orgs that name one backup root must exclude each other here.",
    },
    Allowed {
        path: "crates/ferrobase-build/src/compiler_bounds.rs",
        item: "ZERO",
        class: Class::TestOnly,
        reason: "A test switch of the compiler bounds: only a test build has it.",
    },
    Allowed {
        path: "crates/ferrobase-build/src/fixture_lock.rs",
        item: "HOLDERS",
        class: Class::TestOnly,
        reason: "The lock of the shared test fixtures: only a test build has it.",
    },
    Allowed {
        path: "crates/ferrobase-build/src/module_order.rs",
        item: "ORDER",
        class: Class::TestOnly,
        reason: "A test seam for the order of module work: only a test build has it.",
    },
    Allowed {
        path: "crates/ferrobase-build/src/module_order.rs",
        item: "PARK_HOOK",
        class: Class::TestOnly,
        reason: "A test seam for the order of module work: only a test build has it.",
    },
    Allowed {
        path: "crates/ferrobase-build/src/module_order.rs",
        item: "GATES",
        class: Class::TestOnly,
        reason: "A test seam for the order of module work: only a test build has it.",
    },
    Allowed {
        path: "crates/ferrobase-build/src/output.rs",
        item: "COUNTER",
        class: Class::Nature,
        reason: "It names the temp directories of a build and holds no org data.",
    },
    Allowed {
        path: "crates/ferrobase-convert/src/worker.rs",
        item: "set_global_default",
        class: Class::Nature,
        reason: "The worker is a separate process for one conversion that then exits; no org shares it.",
    },
    Allowed {
        path: "crates/ferrobase-data/src/audit.rs",
        item: "PASSES",
        class: Class::Nature,
        reason: "A thread local count of the audit passes that the core holds around its own statements: it holds no org data and ends with the statement.",
    },
    Allowed {
        path: "crates/ferrobase-data/src/audit.rs",
        item: "REFUSED",
        class: Class::Nature,
        reason: "A thread local flag of a refused write of the audit log, cleared when a write transaction begins: it holds no org data.",
    },
    Allowed {
        path: "crates/ferrobase-data/src/authorizer.rs",
        item: "STATEMENT_LAYERS",
        class: Class::Nature,
        reason: "A thread local stack of the authorizer: it holds no org data and ends with the statement.",
    },
    Allowed {
        path: "crates/ferrobase-data/src/authorizer.rs",
        item: "NEXT_PUSH",
        class: Class::Nature,
        reason: "A thread local counter of the authorizer stack: it holds no org data.",
    },
    Allowed {
        path: "crates/ferrobase-data/src/authorizer.rs",
        item: "LAST_REFUSAL",
        class: Class::Nature,
        reason: "A thread local text of the last refusal of one statement: it holds no org data.",
    },
    Allowed {
        path: "crates/ferrobase-data/src/checkpoint.rs",
        item: "WAL_FRAMES",
        class: Class::Nature,
        reason: "A frame count that the WAL hook of the writer connection writes and the same writer thread reads after the same \
                 commit: it holds no org data, and each Database has its own writer thread.",
    },
    Allowed {
        path: "crates/ferrobase-data/src/checkpoint.rs",
        item: "BUSY_HOOK",
        class: Class::Nature,
        reason: "The test-support busy handler of one checkpoint thread (rusqlite takes a bare fn): it holds no org data, and \
                 each Database has its own checkpoint thread.",
    },
    Allowed {
        path: "crates/ferrobase-data/src/database.rs",
        item: "TRACED",
        class: Class::TestOnly,
        reason: "A thread local list of traced statements: only a test build has it.",
    },
    Allowed {
        path: "crates/ferrobase-js/src/egress.rs",
        item: "REFUSED_RANGES",
        class: Class::Nature,
        reason: "The refused address ranges: immutable and the same for each org.",
    },
    Allowed {
        path: "crates/ferrobase-js/src/runtime.rs",
        item: "FLAGS",
        class: Class::TestOnly,
        reason: "A set of flags that a test records: only a test build has it.",
    },
    Allowed {
        path: "crates/ferrobase-js/src/runtime.rs",
        item: "LEAKED",
        class: Class::TestOnly,
        reason: "A thread local list of leaked test objects: only a test build has it.",
    },
    Allowed {
        path: "crates/ferrobase-js/src/shared.rs",
        item: "HOLDER",
        class: Class::Nature,
        reason: "A tokio task local: each task has its own value, set only while `Place::run` polls, so no task and no org reads that of another.",
    },
    Allowed {
        path: "crates/ferrobase-log/src/layer.rs",
        item: "IN_SENTRY",
        class: Class::Nature,
        reason: "A thread local re-entrancy flag: it holds no org data.",
    },
    Allowed {
        path: "crates/ferrobase-log/src/layer.rs",
        item: "IN_WRITER",
        class: Class::Nature,
        reason: "A thread local re-entrancy flag: it holds no org data.",
    },
    Allowed {
        path: "crates/ferrobase-log/src/sentry.rs",
        item: "INSTALLED",
        class: Class::Nature,
        reason: "Plan 9-1, ruling 17: the one panic hook of the process holds no org; it logs each panic in the span scope of the thread that panics, and the routing layer gives it to the org of the nearest org span, else to the process.",
    },
    Allowed {
        path: "crates/ferrobase-log/src/sentry.rs",
        item: "set_hook",
        class: Class::Nature,
        reason: "Plan 9-1, ruling 17: the one panic hook of the process holds no org; it logs each panic in the span scope of the thread that panics, and the routing layer gives it to the org of the nearest org span, else to the process.",
    },
    Allowed {
        path: "crates/ferrobase-migrate/src/sql.rs",
        item: "CONN",
        class: Class::Nature,
        reason: "A thread local in-memory parser connection: it holds no org data.",
    },
    Allowed {
        path: "crates/ferrobase-react-compiler/src/guard.rs",
        item: "QUIET",
        class: Class::Nature,
        reason: "A thread local flag of a build tool: it holds no org data.",
    },
    Allowed {
        path: "crates/ferrobase-react-compiler/src/guard.rs",
        item: "PLACE",
        class: Class::Nature,
        reason: "A thread local place name of a build tool: it holds no org data.",
    },
    Allowed {
        path: "crates/ferrobase-react-compiler/src/guard.rs",
        item: "HOOK",
        class: Class::Nature,
        reason: "It installs the panic hook of a build tool once: a build tool holds no org data.",
    },
    Allowed {
        path: "crates/ferrobase-react-compiler/src/guard.rs",
        item: "set_hook",
        class: Class::Nature,
        reason: "The panic hook of a build tool: a build tool holds no org data.",
    },
    Allowed {
        path: "crates/ferrobase-router/src/helper/mod.rs",
        item: "umask",
        class: Class::Nature,
        reason: "Plan 9-2, ruling 35: the root helper is its own process and sets its umask to 077 at its start, in its real mode only; it holds no org data.",
    },
    Allowed {
        path: "crates/ferrobase-router/src/main.rs",
        item: "umask",
        class: Class::Nature,
        reason: "Plan 9-2, ruling 3: the router binary is its own process and sets its umask to 077 first, so each file that it makes is of its own uid only; it holds no org data.",
    },
    Allowed {
        path: "crates/ferrobase-router/src/main.rs",
        item: "init",
        class: Class::Nature,
        reason: "Plan 9-2, ruling 35: the root helper process has one stderr subscriber (journald), set once at its start; it holds no org data.",
    },
    Allowed {
        path: "crates/ferrobase-sync/src/test_support.rs",
        item: "NEXT",
        class: Class::TestOnly,
        reason: "A counter of test names: only a test build has it.",
    },
    Allowed {
        path: "crates/ferrobase-testlog/src/lib.rs",
        item: "NONE",
        class: Class::Nature,
        reason: "The dispatcher of a test helper crate that records nothing: it holds no data of any org.",
    },
    Allowed {
        path: "crates/ferrobase/src/dev/site.rs",
        item: "SECRET",
        class: Class::TestOnly,
        reason: "A session secret of the dev site tests: only a test build has it.",
    },
    Allowed {
        path: "crates/ferrobase/src/lib.rs",
        item: "umask",
        class: Class::Nature,
        reason: "The umask is per process: secure_data_dir_as and lock_data_dir_checked set it (077) for the process.",
    },
    Allowed { path: "crates/ferrobase/src/lib.rs", item: "EARLY_HANGUPS", class: Class::Nature, reason: "Signals are per process." },
    Allowed {
        path: "crates/ferrobase/src/main.rs",
        item: "init",
        class: Class::Nature,
        reason: "Plan 9-1, ruling 16 (Task 4a): the process has one subscriber; in a shard its routing layer gives each line to the org of its nearest org span, and its table of orgs is a field of a value.",
    },
    Allowed {
        path: "crates/ferrobase/src/main.rs",
        item: "set_global_default",
        class: Class::TestOnly,
        reason: "A unit test sets the global subscriber in its own child process: only a test build has it.",
    },
    Allowed {
        path: "crates/ferrobase/src/ota/http.rs",
        item: "LOAD_HOLD",
        class: Class::TestOnly,
        reason: "A test seam that holds a load: only a test build has it.",
    },
    Allowed {
        path: "crates/ferrobase/src/ota/store.rs",
        item: "STOP_AFTER",
        class: Class::TestOnly,
        reason: "A test fault seam: only a test build has it.",
    },
    Allowed {
        path: "crates/ferrobase/src/ota/store.rs",
        item: "STOPPED",
        class: Class::TestOnly,
        reason: "A test fault seam: only a test build has it.",
    },
    Allowed {
        path: "crates/ferrobase/src/ota/store.rs",
        item: "FAIL_AFTER",
        class: Class::TestOnly,
        reason: "A test fault seam: only a test build has it.",
    },
    Allowed {
        path: "crates/ferrobase/src/ota/store.rs",
        item: "SYNCED",
        class: Class::TestOnly,
        reason: "A test fault seam: only a test build has it.",
    },
    Allowed {
        path: "crates/ferrobase/src/ota/store.rs",
        item: "FAIL_SYNC",
        class: Class::TestOnly,
        reason: "A test fault seam: only a test build has it.",
    },
    Allowed {
        path: "crates/ferrobase/src/ota/store.rs",
        item: "READ_HOLD",
        class: Class::TestOnly,
        reason: "A test seam that holds a read: only a test build has it.",
    },
    Allowed {
        path: "crates/ferrobase/src/ota/store.rs",
        item: "LOCK_WAIT",
        class: Class::TestOnly,
        reason: "A test seam that waits for a lock: only a test build has it.",
    },
    Allowed {
        path: "crates/ferrobase/src/rust_runtime.rs",
        item: "SHADOW",
        class: Class::TestOnly,
        reason: "Immutable package declarations of a unit test: only a test build has them.",
    },
    Allowed {
        path: "crates/ferrobase/src/rust_runtime.rs",
        item: "NEAR_APP",
        class: Class::TestOnly,
        reason: "An immutable package declaration of a unit test: only a test build has it.",
    },
    Allowed {
        path: "crates/ferrobase/src/serve_settings.rs",
        item: "READS",
        class: Class::TestOnly,
        reason: "A test record of file reads: only a test build has it.",
    },
    Allowed {
        path: "crates/ferrobase/src/test_hooks.rs",
        item: "READS",
        class: Class::TestOnly,
        reason: "A test record of file reads: only a test build has it.",
    },
    Allowed {
        path: "crates/ferrobase/src/test_log.rs",
        item: "CURRENT",
        class: Class::TestOnly,
        reason: "The test log of the current test: only a test build has it.",
    },
    Allowed {
        path: "crates/ferrobase/src/test_log.rs",
        item: "INSTALLED",
        class: Class::TestOnly,
        reason: "It installs the test log subscriber once: only a test build has it.",
    },
    Allowed {
        path: "crates/ferrobase/src/test_log.rs",
        item: "set_global_default",
        class: Class::TestOnly,
        reason: "It installs the test log subscriber: only a test build has it.",
    },
    Allowed {
        path: "crates/ferrobase/src/test_main.rs",
        item: "init",
        class: Class::Nature,
        reason: "Plan 9-1, ruling 16 (Task 4a): the test binary has one subscriber; the routing of lines to orgs is in the routing layer, whose table of orgs is a field of a value.",
    },
];

/// One process-wide item that the scan found in a file.
#[derive(Clone, PartialEq, Eq, Debug)]
struct Finding {
    path: String,
    item: String,
    /// True when each place of the item is under a test gate.
    gated: bool,
}

/// What the scan of one file gives.
#[derive(Default)]
struct Scan {
    findings: Vec<Finding>,
    /// The names of the `mod name;` lines of the file that are under a test gate.
    gated_mods: Vec<String>,
    /// The file has an inner `#![cfg(test)]`-style gate.
    file_gated: bool,
}

fn is_ident(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Copies an attribute (`#[...]` or `#![...]`) that starts at `start`, with its strings, to `out`. Returns the index
/// after it, or `None` when `start` is not the start of an attribute.
fn copy_attribute(chars: &[char], start: usize, out: &mut String) -> Option<usize> {
    let open = if chars.get(start + 1) == Some(&'!') { start + 2 } else { start + 1 };
    if chars.get(open) != Some(&'[') {
        return None;
    }
    let mut depth = 0usize;
    let mut i = start;
    let mut in_string = false;
    while i < chars.len() {
        let c = chars[i];
        out.push(c);
        i += 1;
        if in_string {
            if c == '\\' && i < chars.len() {
                out.push(chars[i]);
                i += 1;
            } else if c == '"' {
                in_string = false;
            }
        } else if c == '"' {
            in_string = true;
        } else if c == '[' {
            depth += 1;
        } else if c == ']' {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                break;
            }
        }
    }
    Some(i)
}
/// The end of a raw string that starts at `start` (`r"`, `r#"`, `br"`, `cr#"`), or `None` when none starts there.
fn raw_string_end(chars: &[char], start: usize) -> Option<usize> {
    let mut i = start;
    if matches!(chars[i], 'b' | 'c') {
        i += 1;
    }
    if chars.get(i) != Some(&'r') {
        return None;
    }
    i += 1;
    let mut hashes = 0;
    while chars.get(i) == Some(&'#') {
        hashes += 1;
        i += 1;
    }
    if chars.get(i) != Some(&'"') {
        return None;
    }
    i += 1;
    while i < chars.len() {
        if chars[i] == '"' && (0..hashes).all(|k| chars.get(i + 1 + k) == Some(&'#')) {
            return Some(i + 1 + hashes);
        }
        i += 1;
    }
    Some(chars.len())
}

/// The text with each comment and the text of each string and char literal removed. Newlines stay, so the lines of
/// the result are the lines of the file. The text of an attribute stays, because a gate names a feature in a string.
fn strip(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        let after_ident = i > 0 && is_ident(chars[i - 1]);
        if c == '/' && next == Some('/') {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
        } else if c == '/' && next == Some('*') {
            let mut depth = 1;
            i += 2;
            while i < chars.len() && depth > 0 {
                if chars[i] == '/' && chars.get(i + 1) == Some(&'*') {
                    depth += 1;
                    i += 2;
                } else if chars[i] == '*' && chars.get(i + 1) == Some(&'/') {
                    depth -= 1;
                    i += 2;
                } else {
                    if chars[i] == '\n' {
                        out.push('\n');
                    }
                    i += 1;
                }
            }
            out.push(' ');
        } else if c == '#'
            && let Some(end) = copy_attribute(&chars, i, &mut out)
        {
            i = end;
        } else if c == '"' {
            i += 1;
            while i < chars.len() && chars[i] != '"' {
                if chars[i] == '\\' {
                    i += 1;
                }
                if chars.get(i) == Some(&'\n') {
                    out.push('\n');
                }
                i += 1;
            }
            i += 1;
            out.push_str("\"\"");
        } else if matches!(c, 'r' | 'b' | 'c')
            && !after_ident
            && let Some(end) = raw_string_end(&chars, i)
        {
            out.extend(chars[i..end.min(chars.len())].iter().filter(|c| **c == '\n'));
            i = end;
            out.push_str("\"\"");
        } else if c == '\'' {
            // A char literal is `'x'` or `'\...'`; anything else is a lifetime.
            if next == Some('\\') {
                i += 3;
                while i < chars.len() && chars[i] != '\'' {
                    i += 1;
                }
                i += 1;
                out.push_str("' '");
            } else if chars.get(i + 2) == Some(&'\'') {
                i += 3;
                out.push_str("' '");
            } else {
                out.push(c);
                i += 1;
            }
        } else {
            out.push(c);
            i += 1;
        }
    }
    out
}

/// True when the attribute (`#[...]` text without spaces) restricts its item to a test build.
fn is_test_gate(attribute: &str) -> bool {
    let inner = attribute.trim_start_matches("#!").trim_start_matches('#');
    matches!(
        inner,
        "[cfg(test)]"
            | "[cfg(feature=\"test-support\")]"
            | "[cfg(any(test,feature=\"test-support\"))]"
            | "[cfg(all(test,feature=\"test-support\"))]"
    ) || inner.starts_with("[cfg(all(test,")
}

fn word_at(chars: &[char], start: usize) -> String {
    chars[start..].iter().take_while(|c| is_ident(**c)).collect()
}

fn next_non_space(chars: &[char], from: usize) -> usize {
    let mut i = from;
    while i < chars.len() && chars[i].is_whitespace() {
        i += 1;
    }
    i
}

/// True when the text before `static` on its line is empty or a visibility (`pub`, `pub(crate)`).
fn is_item_prefix(prefix: &str) -> bool {
    let prefix = prefix.trim();
    prefix.is_empty() || prefix == "pub" || (prefix.starts_with("pub(") && prefix.ends_with(')'))
}

const CALLS: &[&str] = &["set_hook", "set_global_default", "umask", "set_var", "remove_var"];

/// Finds the process-wide items of one file.
fn scan_text(path: &str, text: &str) -> Scan {
    let stripped = strip(text);
    let chars: Vec<char> = stripped.chars().collect();
    let names_subscriber = stripped.contains("tracing_subscriber");
    let mut scan = Scan::default();
    let mut found: Vec<(String, bool)> = Vec::new();
    // `blocks` holds the gate of each open `{`; `pending` is a gate attribute that waits for its item.
    let mut blocks: Vec<bool> = Vec::new();
    let mut pending = false;
    let mut thread_local_next = false;
    let mut thread_local_depth: Option<usize> = None;
    let mut line_start = 0;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let gated = pending || blocks.iter().any(|gate| *gate);
        if c == '\n' {
            line_start = i + 1;
        } else if c == '#' && chars.get(i + 1).is_some_and(|n| matches!(n, '[' | '!')) {
            let mut copy = String::new();
            let end = copy_attribute(&chars, i, &mut copy).unwrap_or(i + 1);
            let attribute: String = chars[i..end].iter().filter(|c| !c.is_whitespace()).collect();
            if is_test_gate(&attribute) {
                if attribute.starts_with("#!") {
                    scan.file_gated = true;
                } else {
                    pending = true;
                }
            }
            i = end;
            continue;
        } else if c == '{' {
            blocks.push(pending);
            pending = false;
            if thread_local_next {
                thread_local_depth = Some(blocks.len());
                thread_local_next = false;
            }
        } else if c == '}' {
            if thread_local_depth == Some(blocks.len()) {
                thread_local_depth = None;
            }
            blocks.pop();
        } else if c == ';' {
            pending = false;
        } else if is_ident(c) && (i == 0 || (!is_ident(chars[i - 1]) && chars[i - 1] != '\'')) {
            let word = word_at(&chars, i);
            let after = next_non_space(&chars, i + word.len());
            let prefix: String = chars[line_start..i].iter().collect();
            if word == "thread_local" && chars.get(after) == Some(&'!') {
                thread_local_next = true;
            } else if word == "static" && (thread_local_depth.is_some() || is_item_prefix(&prefix)) {
                let mut at = after;
                if word_at(&chars, at) == "mut" {
                    at = next_non_space(&chars, at + 3);
                }
                let name = word_at(&chars, at);
                if !name.is_empty() {
                    found.push((name, gated));
                }
            } else if CALLS.contains(&word.as_str()) && chars.get(after) == Some(&'(') && !prefix.trim_end().ends_with("fn") {
                found.push((word.clone(), gated));
            } else if word == "init" && names_subscriber && chars.get(after) == Some(&'(') {
                let before = chars[..i].iter().rposition(|c| !c.is_whitespace());
                if before.is_some_and(|b| chars[b] == '.') {
                    found.push((word.clone(), gated));
                }
            } else if word == "mod" && gated {
                let name_at = after;
                let name = word_at(&chars, name_at);
                if !name.is_empty() && chars.get(next_non_space(&chars, name_at + name.len())) == Some(&';') {
                    scan.gated_mods.push(name);
                }
            }
            i += word.len();
            continue;
        }
        i += 1;
    }
    for (item, gated) in found {
        match scan.findings.iter_mut().find(|finding| finding.item == item) {
            Some(known) => known.gated &= gated,
            None => scan.findings.push(Finding { path: path.to_string(), item, gated }),
        }
    }
    scan
}

/// The problems of a list of findings against an allowlist, one line each.
fn check(findings: &[Finding], allowed: &[Allowed]) -> Vec<String> {
    let mut problems = Vec::new();
    for finding in findings {
        let entry = allowed.iter().find(|entry| entry.path == finding.path && entry.item == finding.item);
        match entry {
            None => problems.push(format!(
                "process-wide state: {} {}: put it on the app object, or add an entry with its reason",
                finding.path, finding.item
            )),
            Some(entry) if entry.class == Class::TestOnly && !finding.gated => {
                problems.push(format!("not gated: {} {}", finding.path, finding.item));
            }
            Some(entry) if entry.reason.trim().is_empty() => problems.push(format!("no reason: {} {}", entry.path, entry.item)),
            Some(_) => {}
        }
    }
    for entry in allowed {
        if !findings.iter().any(|finding| finding.path == entry.path && finding.item == entry.item) {
            problems.push(format!("stale entry: {} {}", entry.path, entry.item));
        }
    }
    problems
}

fn collect(dir: &Path, files: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect(&path, files);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            files.push(path);
        }
    }
}

/// The `crates/*/src/**/*.rs` files below `root`, sorted by path.
fn source_files(root: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let Ok(crates) = std::fs::read_dir(root.join("crates")) else { return files };
    for krate in crates.flatten() {
        collect(&krate.path().join("src"), &mut files);
    }
    files.sort_by_key(|file| relative(root, file));
    files
}

fn relative(root: &Path, file: &Path) -> String {
    file.strip_prefix(root).unwrap().components().map(|part| part.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/")
}

/// The files that a gated `mod name;` of another file declares, and the directories under them.
fn gated_files(scans: &[(String, Scan)]) -> (Vec<String>, Vec<String>) {
    let mut files = Vec::new();
    let mut dirs = Vec::new();
    for (path, scan) in scans {
        let (parent, file) = path.rsplit_once('/').unwrap();
        let base = match file {
            "lib.rs" | "main.rs" | "mod.rs" => parent.to_string(),
            other => format!("{parent}/{}", other.trim_end_matches(".rs")),
        };
        for name in &scan.gated_mods {
            files.push(format!("{base}/{name}.rs"));
            files.push(format!("{base}/{name}/mod.rs"));
            dirs.push(format!("{base}/{name}/"));
        }
    }
    (files, dirs)
}

fn scan_tree(root: &Path) -> Vec<Finding> {
    let scans: Vec<(String, Scan)> = source_files(root)
        .iter()
        .map(|file| (relative(root, file), scan_text(&relative(root, file), &std::fs::read_to_string(file).unwrap())))
        .collect();
    let (files, dirs) = gated_files(&scans);
    let mut findings = Vec::new();
    for (path, scan) in scans {
        let gated_file = scan.file_gated || files.contains(&path) || dirs.iter().any(|dir| path.starts_with(dir));
        for mut finding in scan.findings {
            finding.gated |= gated_file;
            findings.push(finding);
        }
    }
    findings
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2).unwrap().to_path_buf()
}

fn names(findings: &[Finding]) -> Vec<&str> {
    findings.iter().map(|finding| finding.item.as_str()).collect()
}

fn entry(path: &'static str, item: &'static str, class: Class) -> Allowed {
    Allowed { path, item, class, reason: "a reason" }
}

#[test]
fn the_source_has_no_unlisted_process_state() {
    let root = root();
    assert!(!source_files(&root).is_empty(), "the scan found no source file below {}", root.display());
    let findings = scan_tree(&root);
    assert!(!findings.is_empty(), "the scan found no process-wide item: the scan does not run");
    let problems = check(&findings, ALLOWED);
    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
    assert!(!ALLOWED.is_empty());
}

#[test]
fn a_new_static_is_found() {
    let found = scan_text("crates/a/src/lib.rs", "pub static X: AtomicU64 = AtomicU64::new(0);");
    assert_eq!(names(&found.findings), ["X"]);
    assert_eq!(found.findings[0].path, "crates/a/src/lib.rs");
    // The twins: a doc comment, a string literal, a raw string and a block comment are not findings.
    for text in [
        "/// pub static X",
        "let s = \"static X\";",
        "let s = r#\"\nstatic X: u8 = 0;\n\"#;",
        "/* a\nstatic X: u8 = 0;\n/* nested */ */",
        "fn f<T: 'static>() {}\nlet c = '{';",
    ] {
        assert!(scan_text("crates/a/src/lib.rs", text).findings.is_empty(), "{text}");
    }
    // The other forms: a visibility, `mut`, and the calls.
    let forms = "pub(crate) static mut Y: u8 = 0;\nfn f() {\n    std::panic::set_hook(h);\n    umask(m);\n}\n";
    assert_eq!(names(&scan_text("crates/a/src/lib.rs", forms).findings), ["Y", "set_hook", "umask"]);
    // A definition is not a call.
    assert!(scan_text("crates/a/src/lib.rs", "fn umask(m: u32) {}").findings.is_empty());
}

#[test]
fn an_init_is_found_only_in_a_file_with_a_tracing_subscriber() {
    let with = "use tracing_subscriber::fmt;\nfn f() {\n    fmt().with_ansi(false)\n        .init();\n}\n";
    assert_eq!(names(&scan_text("crates/a/src/main.rs", with).findings), ["init"]);
    let without = "fn f() {\n    builder.init();\n}\n";
    assert!(scan_text("crates/a/src/main.rs", without).findings.is_empty());
}

#[test]
fn a_stale_entry_is_reported() {
    let allowed = [entry("crates/a/src/lib.rs", "GONE", Class::Nature)];
    let problems = check(&[], &allowed);
    assert_eq!(problems, ["stale entry: crates/a/src/lib.rs GONE"]);
    // The twin: an entry that a finding matches is not stale, and a finding with no entry is reported.
    let found = scan_text("crates/a/src/lib.rs", "static GONE: u8 = 0;\nstatic NEW: u8 = 0;").findings;
    let problems = check(&found, &allowed);
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(problems[0].starts_with("process-wide state: crates/a/src/lib.rs NEW: put it on the app object"), "{problems:?}");
}

#[test]
fn a_test_only_entry_must_be_gated() {
    let allowed = [entry("crates/a/src/lib.rs", "X", Class::TestOnly)];
    let gated = "#[cfg(test)]\nmod tests {\n    static X: u8 = 0;\n}\n";
    assert!(check(&scan_text("crates/a/src/lib.rs", gated).findings, &allowed).is_empty());
    let feature = "#[cfg(feature = \"test-support\")]\nstatic X: u8 = 0;\n";
    assert!(check(&scan_text("crates/a/src/lib.rs", feature).findings, &allowed).is_empty());
    let any = "#[cfg(any(test, feature = \"test-support\"))]\nmod support {\n    static X: u8 = 0;\n}\n";
    assert!(check(&scan_text("crates/a/src/lib.rs", any).findings, &allowed).is_empty());
    let bare = "mod tests {\n    static X: u8 = 0;\n}\n";
    assert_eq!(check(&scan_text("crates/a/src/lib.rs", bare).findings, &allowed), ["not gated: crates/a/src/lib.rs X"]);
    // The gate of a block ends with the block, and a gate that excludes tests is no gate.
    let after = "#[cfg(test)]\nmod tests {}\nstatic X: u8 = 0;\n";
    assert_eq!(check(&scan_text("crates/a/src/lib.rs", after).findings, &allowed), ["not gated: crates/a/src/lib.rs X"]);
    let negated = "#[cfg(not(test))]\nstatic X: u8 = 0;\n";
    assert_eq!(check(&scan_text("crates/a/src/lib.rs", negated).findings, &allowed), ["not gated: crates/a/src/lib.rs X"]);
    // One ungated place makes the item not gated.
    let mixed = "#[cfg(test)]\nmod tests {\n    static X: u8 = 0;\n}\nfn f() {\n    static X: u8 = 1;\n}\n";
    assert_eq!(check(&scan_text("crates/a/src/lib.rs", mixed).findings, &allowed), ["not gated: crates/a/src/lib.rs X"]);
}

#[test]
fn a_gate_on_a_module_file_and_an_inner_gate_are_seen() {
    let parent = "#[cfg(test)]\nmod test_log;\nmod plain;\n";
    assert_eq!(scan_text("crates/a/src/lib.rs", parent).gated_mods, ["test_log"]);
    assert!(scan_text("crates/a/src/lib.rs", "#![cfg(test)]\nstatic X: u8 = 0;\n").file_gated);
    assert!(!scan_text("crates/a/src/lib.rs", "static X: u8 = 0;\n").file_gated);
}

#[test]
fn thread_local_items_are_named() {
    let text = "thread_local! {\n    /// A.\n    static A: Cell<u8> = const { Cell::new(0) };\n    pub(crate) static B: RefCell<u8> = RefCell::new(0);\n}\n";
    assert_eq!(names(&scan_text("crates/a/src/lib.rs", text).findings), ["A", "B"]);
    // The items of one line are named too, and a `'static` inside the block is not an item.
    let line = "thread_local! { static A: Cell<&'static str> = Cell::new(\"\"); static B: u8 = 0; }";
    assert_eq!(names(&scan_text("crates/a/src/lib.rs", line).findings), ["A", "B"]);
}

#[test]
fn the_findings_of_a_tree_are_sorted_by_path() {
    let paths: Vec<String> = scan_tree(&root()).into_iter().map(|finding| finding.path).collect();
    assert!(!paths.is_empty());
    let mut sorted = paths.clone();
    sorted.sort();
    assert_eq!(paths, sorted);
}
