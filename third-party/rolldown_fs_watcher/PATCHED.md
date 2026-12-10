# Patched: `rolldown_fs_watcher` 1.3.2

This directory is the crates.io package `rolldown_fs_watcher` 1.3.2 (the file watcher of Rolldown, which
`ferrobase dev` uses), with one local change. The workspace uses it in place of the crates.io package through
`[patch.crates-io]` in the root `Cargo.toml`. Do not edit it otherwise.

## Source

- Package: `rolldown_fs_watcher` 1.3.2 from crates.io (checksum in `Cargo.lock` before the patch).
- Its `.cargo_vcs_info.json`: commit `67e2203c42de55b525c532922830b5df791a84a4`, directory `crates/rolldown_fs_watcher`
  of `https://github.com/rolldown/rolldown`.
- Licence: MIT (the `license` field of its manifest). The package has no licence file, so this copy has none either;
  the text of the licence is the `LICENSE` file of the Rolldown repository at that commit.
- Copied: every file of the extracted package but `.cargo-ok`, on 2026-12-10.

## The change

`LOCAL-CHANGES.patch` is the whole change (`patch -R -p1` in a copy of this directory, then the removal of the
patch file and of this file, gives the package byte for byte). It changes two files; each changed place has a
comment that starts with "ferrobase patch (lost events)".

- `src/event.rs`: `FsEventHandler` gets `handle_rescan(&mut self, paths: Vec<PathBuf>)`, with a default that does
  nothing (as upstream: a handler that does not want it changes nothing).
- `src/notify/mod.rs`: `NotifyEventHandlerAdapter::deliver` gives each event with the flag `Rescan` to
  `handle_rescan`, in order with the events around it (the events before it go out first).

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
