# Patched: `rolldown-notify` 11.0.1

This directory is the crates.io package `rolldown-notify` 11.0.1 (Rolldown's fork of `notify`, which
`rolldown_fs_watcher` 1.3.2 uses), with six local fixes: the inotify race in two parts (a new directory, and a directory
made again), the watches after an inotify queue overflow, the order of a late FSEvents removal (macOS), two fixes of the
poll watcher (a file that goes during a scan, a removed path of no track), and a false error at the stop of an FSEvents
stream (macOS). The workspace uses it in place of the crates.io package
through `[patch.crates-io]` in the root `Cargo.toml`. Do not edit it otherwise.

## Source

- Package: `rolldown-notify` 11.0.1 from crates.io (checksum `36b5c1ce2e2b2b5856adddcfd8854c42bad23fc6de5feb9e3ea178dad8304818`,
  the line of `Cargo.lock` before the patch).
- Its `.cargo_vcs_info.json`: commit `9e44ad065e30593c7d5203d62bbc66e48fedc17a`, directory `notify`.
- Licence: CC0-1.0, in `LICENSE-CC0`.
- Copied: every file of the extracted package but `.cargo-ok` (a marker of Cargo's extraction), on 2026-12-10.

## The fix

`LOCAL-CHANGES.patch` is the whole change (`patch -R -p1` in a copy of this directory, then the removal of the
patch file and of this file, gives the package byte for byte). It changes four files:

- `src/inotify.rs`: the fix below, in its two parts, and the fix of an overflow ("A queue overflow", below).
- `src/fsevent.rs`: the fix of a late removal ("A removal of a path that exists", below) and of the purge at a stop
  ("The purge at the stop of a stream", below).
- `src/poll.rs`: the fix of a hash that cannot be read ("A file that goes during a scan", below) and of a removed path
  of no track ("A removed path of no track", below).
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

### A queue overflow (Linux, inotify)

When the inotify thread reads slower than events come (a burst on a slow machine; the queue holds
`/proc/sys/fs/inotify/max_queued_events` events, 16384 by default), the kernel drops the events after the limit and
queues one `Q_OVERFLOW`. Upstream gives a rescan event with no path and changes no watch. So a directory whose `CREATE`
was dropped never gets a watch: a file written in it later gives no event. And `rolldown_fs_watcher` dropped a rescan
with no path (its `PATCHED.md`, "a rescan with no path"), so the files of the lost events were never named either. CI
on Linux missed 93 and 696 files of `a_file_in_each_of_many_new_directories_is_named` (8 rounds of 4000 files).

The fix (`watch_again_after_overflow`): at the overflow, each directory below a recursive watch that has no watch gets
one, before the rescan goes to the handler; the rescan names the watched paths. A walk of the handler after the rescan,
and each change after that walk, are then seen. The changed places have a comment that starts with "ferrobase patch
(lost events)".

Proof: `inotify::tests::a_directory_made_during_an_overflow_is_watched_after_the_rescan`. The handler holds the loop
at its first event while the test writes more events than the queue holds, then makes a directory, then lets the loop
go. Before the fix: the rescan had no path (`left: [] right: [<root>]`), and no event named a file written in the
directory after the rescan. On a Linux machine with the default limit the overflow came in each run.

### A removal of a path that exists (macOS, FSEvents)

FSEvents repeats the earlier flags of a path, and can give them late. After `rm -rf d && mkdir d` and a write in the
new `d`, an event of `d` with the flags `ITEM_CREATED | ITEM_REMOVED` can come after the events of the files in `d`.
Upstream translates the two flags to `Create`, then `Remove`. The debouncer (`rolldown-notify-debouncer-full` 0.8.1,
`event_queues.rs`, `push_remove_event`) then keeps only the `Remove` of `d`, and drops the events that wait below `d`.
So no walk of `d` comes (the `Create` of a directory makes `rolldown_fs_watcher` walk it), no event names a file that
was written in `d` just before, and no rescan comes (FSEvents dropped nothing). The watcher of `ferrobase dev` also
gets a `Delete` of a directory that exists.

The fix: for an event with `ITEM_REMOVED` whose path exists now (`symlink_metadata`), the removal is older than the
path. `Remove` goes first, then `Create` (also when the event has no `ITEM_CREATED`). The debouncer then gives
`Remove`, then `Create`, and the walk of the directory names each file in it. A path that does not exist keeps the
upstream order. Each changed place has a comment that starts with "ferrobase patch (a removal of a path that exists)".

Evidence (macOS, 2026-12-10, a log of the raw FSEvents flags and of the debounced events, under load): in one run of
`dev_watcher`, 190 of the 300 directories of w1 got a second event with `ITEM_CREATED | ITEM_REMOVED` after their
first files were named (`d100` among them). Before the fix, such an event gave the debounced `Remove(Folder)` alone
for a directory that existed; after it, `Remove(Folder)` and then `Create(Folder)`, and the handler got each file of
the directory again.

Proof: `fsevent::tests::a_removal_of_a_path_that_exists_is_followed_by_a_create` (run it in this directory with
`cargo test --manifest-path Cargo.toml --lib fsevent` and a scratch `CARGO_TARGET_DIR`: the copy is not a member of
the workspace), and `w1_a_directory_removed_and_made_again_is_watched` (`crates/ferrobase/tests/dev_watcher.rs`).

The two flags can also be flushed by the debouncer in two batches (`Remove` in one, `Create` in the next). The
debouncer is not patched for that: the watcher of `ferrobase dev` checks the path of each `Delete`, and for a path that
exists it gives the differences with the files that it knows below it (review of Task 24, `crates/ferrobase/src/dev/
watcher.rs`, `a_delete_of_a_path_that_exists_again_gives_the_differences_below_it`).

### A file that goes during a scan (the poll watcher)

With `compare_contents`, a scan of the poll watcher reads the metadata of each file in its walk, and then reads its
bytes for a hash. A file that is renamed or removed between the two reads has no hash (`None`), and upstream compares
that with the old hash: `Modify(Data(Any))` for a file that is gone. The test `poll::tests::rename_file` of the package
failed on macOS in this way (one run of the suite, 2026-12-10: `Modify(Data(Any))` of `entry` in place of its
`Remove`). The fix: a hash of `None` is no change of the data; the next scan gives the removal. A file that was not
readable and is now readable still gives the change. The changed place has a comment that starts with "ferrobase patch
(a hash that cannot be read)". `ferrobase dev` (`--watch-poll`) does not turn `compare_contents` on, but the fix is in
the copy so that the package's own tests pass.

Proof: `poll::data::hash_tests::a_hash_that_cannot_be_read_is_no_change_of_the_data` (red before the fix:
`left: Some(Modify(Data(Any))) right: None`).

### A removed path of no track (the poll watcher)

A watch with `TargetMode::NoTrack` must not follow its path after the path goes (the inotify watch of a removed file
goes with it). The poll watcher kept the watch, so a scan after the path was made again gave a `Create`. The package's
test `poll::tests::delete_self_file_no_track` failed in this way on a loaded Linux machine (2026-12-11: `Create(File)`
of `entry`): a `Poll` that its waits had queued ran a scan after the write. The fix: a scan that finds a watched path of
no track gone removes the watch. The changed place has a comment that starts with "ferrobase patch (a removed path of
no track)".

Proof: `poll::tests::a_removed_path_of_no_track_gives_no_event_at_a_later_scan`, which runs a scan after the write
(red before the fix: `Unexpected event was received: ... Create(File)`).

### The purge at the stop of a stream (macOS, FSEvents)

At the stop of a stream, upstream purges the events of the stream's device up to the current event id, and logs an
error when the purge fails. The stream is made with `FSEventStreamCreate`, not with
`FSEventStreamCreateRelativeToDevice`, so `FSEventStreamGetDeviceBeingWatched` gives 0, and the purge of device 0 always
fails. So each stop of the watcher (each exit of `ferrobase dev` on macOS) logged `ERROR notify::fsevent:
FSEventsPurgeEventsForDeviceUpToEventId failed for device 0` (review of Task 25; once for each stop, not a double stop
or a stop after the device went). The fix: no purge for device 0. The behaviour does not change (the purge did nothing),
and the false error goes. The changed place has a comment that starts with "ferrobase patch (purge of no device)".

Proof: `sigterm_stops_the_server_in_order` and `sigint_stops_the_server_in_order` (`crates/ferrobase/tests/
dev_command.rs`) find no such line on stderr after an orderly stop (red before the fix: the line `... failed for device
0, event id ...`).

`LOCAL-CHANGES.patch` is the output of `diff -ruN a b`, with `a` the files of the crates.io package and `b` the files
of this copy (without the two files of the patch, and without `.cargo-ok` in `a`). After the fix of the purge it was
made again in this way and copied into place: an editor drops the space at the start of an empty context line.
`patch -R -p1` gives the package byte for byte.

## When to remove it

When a release of `rolldown_fs_watcher` depends on a `rolldown-notify` (or `notify`) with these fixes: remove this
directory, the `[patch.crates-io]` entry and `third-party` from the `exclude` list, and keep the tests.
