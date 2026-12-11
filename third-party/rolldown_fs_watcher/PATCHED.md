# Patched: `rolldown_fs_watcher` 1.3.2

This directory is the crates.io package `rolldown_fs_watcher` 1.3.2 (the file watcher of Rolldown, which
`ferrobase dev` uses), with one local change. The workspace uses it in place of the crates.io package through
`[patch.crates-io]` in the root `Cargo.toml`. Do not edit it otherwise.

## Source

- Package: `rolldown_fs_watcher` 1.3.2 from crates.io (checksum in `Cargo.lock` before the patch).
- Its `.cargo_vcs_info.json`: commit `67e2203c42de55b525c532922830b5df791a84a4`, directory `crates/rolldown_fs_watcher`
  of `https://github.com/rolldown/rolldown`.
- Licence: MIT (the `license` field of its manifest). The package has no licence file. `LICENSE` in this directory is
  the `LICENSE` file of the Rolldown repository at that commit
  (`https://raw.githubusercontent.com/rolldown/rolldown/67e2203c42de55b525c532922830b5df791a84a4/LICENSE`, SHA-256
  `23ecfff35a5a2e80d92142f75228912c3b1abc4b5a8337a821ff4397e2f9f734`), added on 2026-12-10.
- Copied: every file of the extracted package but `.cargo-ok`, on 2026-12-10.

## The change

`LOCAL-CHANGES.patch` is the whole change (`patch -R -p1` in a copy of this directory, then the removal of the
patch file, of this file and of `LICENSE`, gives the package byte for byte). It changes two files; each changed
place has a comment that starts with "ferrobase patch (lost events)", "ferrobase patch (rescan last)" or "ferrobase
patch (a rescan with no path)".

- `src/event.rs`: `FsEventHandler` gets `handle_rescan(&mut self, paths: Vec<PathBuf>)`, with a default that does
  nothing (as upstream: a handler that does not want it changes nothing).
- `src/notify/mod.rs`: `NotifyEventHandlerAdapter::deliver` gives the paths of each event with the flag `Rescan` of
  a batch to `handle_rescan`, in one call, after the other events of the batch went to `handle_events`. The debouncer
  (`rolldown-notify-debouncer-full` 0.8.1, `event_queues.rs`, `debounced_events`) puts a rescan first in its batch,
  also when the other events of the batch happened before it; the handler's walk must see the state after them (review
  of Task 13). The test `ferrobase_tests::a_rescan_goes_to_the_handler_after_the_events_of_its_batch` is in the same
  file; run it with `cargo test -p rolldown_fs_watcher --lib` (CI's part `rest` runs it). A rescan with no path
  goes to `handle_rescan` too (with no path): inotify gives the overflow of its queue so (`third-party/rolldown-notify/
  PATCHED.md`, "A queue overflow"). The first form of the patch called `handle_rescan` only when a path came, and so
  dropped each overflow; the test `ferrobase_tests::a_rescan_with_no_path_goes_to_the_handler` was red then.

Why: in a burst, FSEvents drops events and says so with one event with `MustScanSubDirs` and `UserDropped` (or
`KernelDropped`); `notify` gives it as `EventKind::Other` with the flag `Rescan`. Upstream,
`map_notify_event` (`src/notify/event_map.rs:53`, its last arm `_ => {}`) drops it, so the handler never learns that
changes were lost. Evidence (a probe of the raw events on the Mac, 8 threads × 500 new directories, then a file in
each): 1 or 2 rescan events ("rescan: user dropped") came 200 to 500 ms after the last write, and 3,544 to 4,000 of
the 4,000 files got no event. `ferrobase dev`'s watcher walks its roots on `handle_rescan` and gives the
differences with the files that it knows (`crates/ferrobase/src/dev/watcher.rs`).

## When to remove it

When a release of `rolldown_fs_watcher` gives a rescan to its handler: remove this directory and its
`[patch.crates-io]` entry, and implement the upstream form in the watcher; keep the tests.
