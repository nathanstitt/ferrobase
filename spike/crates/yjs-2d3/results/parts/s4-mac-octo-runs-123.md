## S4 part `octo-runs-123`

- Started: 2026-12-22T04:02:10Z
- Commit: afac05fbab829de5824c16d9693e160554c31da6 + the uncommitted spike changes of this commit
- Command (the binary and its arguments): `/Volumes/builds/cargo/ferrobase-2d-3/target/release/yjs-2d3 s4 octo`
- Mac model: Mac16,7
- CPU: Apple M4 Pro (14 cores)
- Memory: 48 GiB
- OS: macOS 27.2.1
- Disk of the databases (/dev/disk3s5): APPLE SSD AP1024Z (store disk0s2) / solid state: Yes / protocol: Apple Fabric / file system: apfs
- Load at the start: 22:02  up 4 days, 33 mins, 1 user, load averages: 9.40 20.27 31.56

100 rooms typing (20ms per batch per room), rows each 5ms, search rows each 20ms, 17 MB room 17001915 bytes, 10 s warm-up, 120 s measured.

#### run 1

- Appends: count 600000, p50 4.972 ms, p99 23.366 ms, p99.9 128.666 ms, max 195.810 ms, mean 5.587 ms (sent 650000, mean update 189 bytes)
- Yjs writer: 155637 transactions, 650020 batches, largest transaction 100 batches, failed transactions 0; longest append transaction 187.5 ms, transactions over 50 ms 4
- Row writes (`Database::write`, plain collection, row about 301 bytes): sent 26000; count 24000, p50 1.746 ms, p99 22.355 ms, p99.9 129.326 ms, max 183.787 ms, mean 2.580 ms
- Search writes (collection with a search index, row about 1033 bytes): sent 6500; count 6000, p50 4.939 ms, p99 15.580 ms, p99.9 115.655 ms, max 192.162 ms, mean 5.296 ms
- Compaction of the 17 MB room: state 17002109 bytes; encode 2.1 ms; commit 45.7 ms; pruned 20 rows; log rows after 0
- WAL largest 19.79 MiB ; each second (MiB): 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 19.8 19.8 19.8 19.8 19.8 19.8 19.8 19.8 19.8 19.8 19.8 19.8 19.8 19.8 19.8 19.8 19.8 19.8 19.8 19.8 19.8 19.8 19.8 19.8 19.8 19.8 19.8 19.8 19.8 19.8 19.8 19.8 19.8 19.8 19.8 19.8 19.8 19.8 19.8 19.8 19.8 19.8 19.8 19.8 19.8 19.8 19.8 19.8 19.8 19.8 19.8 19.8 19.8 19.8 19.8 19.8 19.8 19.8 19.8 19.8
- Resident memory, database open, 0 rooms: 64.23 MiB
- Resident memory, 100 rooms, empty documents: 64.58 MiB
- Resident memory, 100 rooms + the 17 MB room: 151.59 MiB
- Resident memory, 100 rooms after the load: 161.27 MiB
- PRAGMA synchronous at the open: 1
- PRAGMA synchronous after the load: 1

VERDICT	S4 p99 / max append latency per run (mac)	octo	not valid (R5: other builds ran); numbers, information only: run 1: 23.366 ms / 195.810 ms (from the tick)
#### run 2

- Appends: count 600000, p50 5.141 ms, p99 19.749 ms, p99.9 45.168 ms, max 83.942 ms, mean 5.527 ms (sent 650000, mean update 189 bytes)
- Yjs writer: 144074 transactions, 650020 batches, largest transaction 100 batches, failed transactions 0; longest append transaction 78.8 ms, transactions over 50 ms 1
- Row writes (`Database::write`, plain collection, row about 301 bytes): sent 26000; count 24000, p50 1.763 ms, p99 15.454 ms, p99.9 50.705 ms, max 75.186 ms, mean 2.385 ms
- Search writes (collection with a search index, row about 1033 bytes): sent 6500; count 6000, p50 5.098 ms, p99 15.187 ms, p99.9 34.778 ms, max 75.335 ms, mean 5.176 ms
- Compaction of the 17 MB room: state 17002109 bytes; encode 2.3 ms; commit 45.7 ms; pruned 20 rows; log rows after 0
- WAL largest 19.45 MiB ; each second (MiB): 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4
- Resident memory, database open, 0 rooms: 122.31 MiB
- Resident memory, 100 rooms, empty documents: 122.31 MiB
- Resident memory, 100 rooms + the 17 MB room: 182.31 MiB
- Resident memory, 100 rooms after the load: 135.38 MiB
- PRAGMA synchronous at the open: 1
- PRAGMA synchronous after the load: 1

VERDICT	S4 p99 / max append latency per run (mac)	octo	not valid (R5: other builds ran); numbers, information only: run 2: 19.749 ms / 83.942 ms (from the tick)
#### run 3

- Appends: count 600000, p50 5.153 ms, p99 78.101 ms, p99.9 191.108 ms, max 248.058 ms, mean 7.426 ms (sent 650000, mean update 189 bytes)
- Yjs writer: 147706 transactions, 650020 batches, largest transaction 100 batches, failed transactions 0; longest append transaction 182.8 ms, transactions over 50 ms 14
- Row writes (`Database::write`, plain collection, row about 301 bytes): sent 26000; count 24000, p50 1.763 ms, p99 105.809 ms, p99.9 327.869 ms, max 375.446 ms, mean 5.432 ms
- Search writes (collection with a search index, row about 1033 bytes): sent 6500; count 6000, p50 5.071 ms, p99 49.545 ms, p99.9 143.053 ms, max 175.803 ms, mean 6.273 ms
- Compaction of the 17 MB room: state 17002109 bytes; encode 2.3 ms; commit 42.7 ms; pruned 20 rows; log rows after 0
- WAL largest 17.81 MiB ; each second (MiB): 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8
- Resident memory, database open, 0 rooms: 172.33 MiB
- Resident memory, 100 rooms, empty documents: 172.33 MiB
- Resident memory, 100 rooms + the 17 MB room: 194.78 MiB
- Resident memory, 100 rooms after the load: 140.36 MiB
- PRAGMA synchronous at the open: 1
- PRAGMA synchronous after the load: 1

VERDICT	S4 p99 / max append latency per run (mac)	octo	not valid (R5: other builds ran); numbers, information only: run 3: 78.101 ms / 248.058 ms (from the tick)

Marked by hand in fix round 1 (controller ruling): these runs are not valid under R5 (other lanes built on the Mac), and they measured the latency from the scheduled tick. The verdict below replaces "pass: worst p99 78.101 ms <= 100 ms; WAL max 19.79 MiB < 256 MiB". The three "S4 p99 / max append latency per run (mac)" rows above (one after each run) were also changed by hand: each got "not valid (R5: other builds ran); numbers, information only: " at the start and " (from the tick)" at the end. Their old values were "run 1: 23.366 ms / 195.810 ms", "run 2: 19.749 ms / 83.942 ms" and "run 3: 78.101 ms / 248.058 ms"; the numbers are unchanged. No other row was changed.

VERDICT	S4 worst p99 <= 100 ms and WAL < 256 MiB (mac)	octo	not valid (R5: other builds ran); numbers, information only: worst p99 78.101 ms (from the tick); WAL max 19.79 MiB

- Load at the end: 22:08  up 4 days, 40 mins, 1 user, load averages: 11.32 14.48 24.37
