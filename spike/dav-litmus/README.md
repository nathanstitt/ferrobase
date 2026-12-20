# dav-litmus: the spike that decides the WebDAV base layer

This crate is the spike of dav-2, task 1 (spec 13.1). It is outside the workspace and CI does not build it.
It serves `dav-server` 0.12.0 (`default-features = false`, `proppatch`) with a `GuardedFileSystem<String>` over an
in-memory map (the credentials are the user name of the Basic header) and `FakeLs`, on `127.0.0.1:0`. It prints its port.

- `/files/...` goes to `dav-server` (`strip_prefix("/files")`).
- `/cal/...` goes to `src/cal.rs`, code outside `dav-server` (test c).
- `/_stats` prints the counters of tests (b) and (d).

Run: `cargo run` in this directory, then use `curl -u alice:x`.

## Decision

`dav-server` is **not used**. Test (c) fails. Tests (b) and (d) hold with a note, and test (a) is in the table below.
`dav` writes its own RFC 4918 layer on `quick-xml`.

## Evidence

### (a) litmus, five groups

litmus 0.13 (built from its source tarball on macOS with `CFLAGS="-Wno-implicit-function-declaration -Wno-int-conversion"`,
run with `-k` against `http://127.0.0.1:<port>/files/lt/`, user `alice`):

| Lock system | basic | copymove | props | locks | http |
|---|---|---|---|---|---|
| `MemLs` (`LOCKS=mem`) | 16/16 | 13/13 | 30/30 | 41/41 | 4/4 |
| `FakeLs` (default) | 16/16 | 13/13 | 30/30 | 28/39 (11 fail: a fake lock system cannot refuse a write to a locked resource) | 4/4 |

With `MemLs` test (a) passes in the five groups. litmus also warns "DELETE removed collection resource with Request-URI
including fragment" in `basic` (test 9, a warning and not a failure).

### (b) A PUT streams with no full copy: holds, chunk bound not met by the handler

A PUT of 8 MiB (`curl -T`) reached `DavFile::write_bytes` in 24 calls: `bytes=8388608`, `max_chunk=516096`, `buf_writes=0`.
The handler does not hold the body: it gives each frame to `write_bytes` and waits for it. The chunk size is the frame size
of hyper (up to 504 KiB), which the handler does not change. The limit of 64 KiB is therefore not met by the handler. An
own layer, or a split of each chunk inside `write_bytes`, can meet it. A `write_bytes` also has no result of its own for
the whole file: the `PackageFiles::put` result must come from `flush`, which makes the file code a state machine with a
spawned `put` task.

### (c) A PROPFIND of `/cal/x/` goes outside `dav-server`, with one property module: fails

- Code path 1 (works): `route` in `main.rs` sends `/cal/` to `cal::answer` before `dav-server` sees the request. The
  answer is a multistatus with `resourcetype` `collection` and `calendar`.
- Code path 2 (what "one property module" needs): there is none. `PropWriter` and `handle_propfind` of `dav-server`
  are `pub(crate)`. Its live properties are fixed (`getetag` from the modified time, `resourcetype`, `supportedlock`, ...),
  and the trait gives only dead properties (`get_props`, `patch_props`) and `DavMetaData`. `is_calendar` and
  `is_addressbook` exist only under the features `caldav` and `carddav`, which bring `icalendar` and `calcard` code that
  has its own property and precondition code. So the two layers have two property modules (`xmltree` in `dav-server`,
  `quick-xml` in `dav`), and a PROPFIND of `/files/` with Depth 1 cannot list a child that the other layer owns.
- The Depth 1 claim comes from code reading, not from a run.
- `REPORT` `sync-collection` (RFC 6578) for the folders answers 501 (`dav-server` has `REPORT` only for CalDAV and
  CardDAV queries). The sync token of the files layer needs the own layer in any case.

### (d) The credentials reach `metadata` and `open`: holds

After a MKCOL, a PUT and a GET by `alice` and a GET by `bob`, `/_stats` showed `create_dir:alice=1`, `open:alice=1`,
`metadata:alice=5`, `metadata:bob=1`, `open:bob=1`, `read_dir:alice=2`, `get_props:alice=4`, `have_props:alice=4`. Each
call has the user of its own request (`handle_guarded(request, principal, credentials)`).
