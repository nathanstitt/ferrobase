# Patched: `rolldown-notify` 11.0.1

This directory is the crates.io package `rolldown-notify` 11.0.1 (Rolldown's fork of `notify`, which
`rolldown_fs_watcher` 1.3.2 uses), with one local fix in two parts (a new directory, and a directory made again). The workspace uses it in place of the crates.io package
through `[patch.crates-io]` in the root `Cargo.toml`. Do not edit it otherwise.

## Source

- Package: `rolldown-notify` 11.0.1 from crates.io (checksum `36b5c1ce2e2b2b5856adddcfd8854c42bad23fc6de5feb9e3ea178dad8304818`,
  the line of `Cargo.lock` before the patch).
- Its `.cargo_vcs_info.json`: commit `9e44ad065e30593c7d5203d62bbc66e48fedc17a`, directory `notify`.
- Licence: CC0-1.0, in `LICENSE-CC0`.
- Copied: every file of the extracted package but `.cargo-ok` (a marker of Cargo's extraction), on 2026-12-10.

## The fix

`LOCAL-CHANGES.patch` is the whole change (`patch -R -p1` in a copy of this directory, then the removal of the
patch file and of this file, gives the package byte for byte). It changes two files:

- `src/inotify.rs`: the fix below, in its two parts.
- `Cargo.toml`: `[lints.rust] warnings = "allow"`. Cargo caps the lints of a crates.io dependency but not of a path
  dependency, and the workspace builds with `CARGO_BUILD_WARNINGS=deny`: rustc 1.100 warns on this package's macOS
  code (a deprecated `fetch_update`, unused `upgrade_with`/`upgraded_with`). The table does for the copy what Cargo
  does for the package; no code changes for a tool (the rule of `vendor/oxc_react_compiler/VENDORED.md`).

The package's own `.gitignore` names `/Cargo.lock`; the copy's `Cargo.lock` is added to git all the same (`git add
-f`), so that the copy is the whole package. `third-party/.rustfmt.toml` keeps rustfmt off the copy.

A `[patch.crates-io]` entry gives this source the version 11.0.1 in `Cargo.lock` (no checksum, a path source), the
version of the package that has the race.

The race (Linux, inotify): `handle_inotify` reads every event that waits, gives each to the handler at once, and
adds the watch of each new directory (a `CREATE` or `MOVED_TO` with `ISDIR`) only after the loop. The handler of
`rolldown_fs_watcher` walks a new directory when it maps the event (its debounce runs on another thread). When the
walk runs before a file in the new directory exists, and the watch is added after the file was written, no event
ever names the file. `ferrobase dev` then does not build a file of a new directory (a generator, `mkdir -p` and a
write, a `git checkout`) until it is written again.

The fix adds the watch of a new directory at once, in the branch of its event, before the event goes to the
handler (`watch_new_directory`). The deferred list stays for files. For that, the loop borrows `self.inotify` for
each read only. Each changed place has a comment that starts with "ferrobase patch (race of a new directory)".

Proof: `a_file_in_each_of_many_new_directories_is_named` (`crates/ferrobase/tests/dev_watcher.rs`). On Linux, without
the patch, each of 3 runs failed (8 rounds of 4000 files each: 337, 63 and 141 files missed, 0.56 %); with the patch,
5 runs missed 0 of 160,000 files.

### A directory made again (second fix, review of Task 13)

The first form of the fix caused a regression. A directory that is removed (or moved away) and made again at the same
path (`rm -rf gen && mkdir gen`, a `git checkout`) still had the watch of the old directory when its `CREATE` came:
the removal of that watch waits in `remove_watches` (or `remove_watches_no_syscall`) for the end of the loop. So
`watch_new_directory` added no watch (the path had one), and the removal at the end of the loop took the path's
watch away. No later write in the directory ever gave an event.

The fix: `watch_new_directory` first runs each removal that waits for its path or a path below it, and takes it off
its list. The removal is one function, `remove_deferred_watch`, which the end of the loop runs too. Each changed
place has a comment that starts with "ferrobase patch (a directory made again)".

Proof: `w1_a_directory_removed_and_made_again_is_watched` and `w2_a_directory_renamed_away_and_made_again_is_watched`
(`crates/ferrobase/tests/dev_watcher.rs`; 300 directories each, a first file, then a second file in each). On Linux
before this fix, each missed all 300 second files; after it, none.

The empty context lines of `LOCAL-CHANGES.patch` have no leading space (the editor of the change keeps no trailing
space). GNU and BSD `patch` read such a line as an empty context line, so `patch -R -p1` still gives the package.

## When to remove it

When a release of `rolldown_fs_watcher` depends on a `rolldown-notify` (or `notify`) with this fix: remove this
directory, the `[patch.crates-io]` entry and `third-party` from the `exclude` list, and keep the test.
