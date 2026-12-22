## S4 part `yrs-runs-123`

- Started: 2026-12-22T03:55:02Z
- Commit: afac05fbab829de5824c16d9693e160554c31da6 + the uncommitted spike changes of this commit
- Command (the binary and its arguments): `/Volumes/builds/cargo/ferrobase-2d-3/target/release/yjs-2d3 s4 yrs`
- Mac model: Mac16,7
- CPU: Apple M4 Pro (14 cores)
- Memory: 48 GiB
- OS: macOS 27.2.1
- Disk of the databases (/dev/disk3s5): APPLE SSD AP1024Z (store disk0s2) / solid state: Yes / protocol: Apple Fabric / file system: apfs
- Load at the start: 21:55  up 4 days, 26 mins, 1 user, load averages: 8.26 14.76 37.35

100 rooms typing (20ms per batch per room), rows each 5ms, search rows each 20ms, 17 MB room 17001915 bytes, 10 s warm-up, 120 s measured.

#### run 1

- Appends: count 600000, p50 4.936 ms, p99 15.358 ms, p99.9 21.255 ms, max 70.588 ms, mean 5.126 ms (sent 650000, mean update 189 bytes)
- Yjs writer: 154049 transactions, 650020 batches, largest transaction 100 batches, failed transactions 0; longest append transaction 18.1 ms, transactions over 50 ms 0
- Row writes (`Database::write`, plain collection, row about 301 bytes): sent 26000; count 24000, p50 1.755 ms, p99 10.122 ms, p99.9 14.244 ms, max 57.120 ms, mean 2.024 ms
- Search writes (collection with a search index, row about 1033 bytes): sent 6500; count 6000, p50 4.884 ms, p99 13.867 ms, p99.9 20.564 ms, max 62.051 ms, mean 4.924 ms
- Compaction of the 17 MB room: state 17002109 bytes; encode 3.5 ms; commit 57.4 ms; pruned 20 rows; log rows after 0
- WAL largest 19.15 MiB ; each second (MiB): 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 19.2 19.2 19.2 19.2 19.2 19.2 19.2 19.2 19.2 19.2 19.2 19.2 19.2 19.2 19.2 19.2 19.2 19.2 19.2 19.2 19.2 19.2 19.2 19.2 19.2 19.2 19.2 19.2 19.2 19.2 19.2 19.2 19.2 19.2 19.2 19.2 19.2 19.2 19.2 19.2 19.2 19.2 19.2 19.2 19.2 19.2 19.2 19.2 19.2 19.2 19.2 19.2 19.2 19.2 19.2 19.2 19.2 19.2 19.2 19.2
- Resident memory, database open, 0 rooms: 64.19 MiB
- Resident memory, 100 rooms, empty documents: 64.34 MiB
- Resident memory, 100 rooms + the 17 MB room: 140.44 MiB
- Resident memory, 100 rooms after the load: 121.91 MiB
- PRAGMA synchronous at the open: 1
- PRAGMA synchronous after the load: 1

VERDICT	S4 p99 / max append latency per run (mac)	yrs	not valid (R5: other builds ran); numbers, information only: run 1: 15.358 ms / 70.588 ms (from the tick)
#### run 2

- Appends: count 600000, p50 5.485 ms, p99 67.463 ms, p99.9 140.391 ms, max 180.902 ms, mean 7.568 ms (sent 650000, mean update 189 bytes)
- Yjs writer: 128681 transactions, 650020 batches, largest transaction 100 batches, failed transactions 0; longest append transaction 166.6 ms, transactions over 50 ms 22
- Row writes (`Database::write`, plain collection, row about 301 bytes): sent 26000; count 24000, p50 1.837 ms, p99 81.072 ms, p99.9 156.354 ms, max 212.338 ms, mean 4.784 ms
- Search writes (collection with a search index, row about 1033 bytes): sent 6500; count 6000, p50 5.482 ms, p99 51.466 ms, p99.9 123.719 ms, max 160.568 ms, mean 6.736 ms
- Compaction of the 17 MB room: state 17002109 bytes; encode 6.3 ms; commit 144.2 ms; pruned 20 rows; log rows after 0
- WAL largest 17.81 MiB ; each second (MiB): 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8
- Resident memory, database open, 0 rooms: 117.56 MiB
- Resident memory, 100 rooms, empty documents: 117.59 MiB
- Resident memory, 100 rooms + the 17 MB room: 171.28 MiB
- Resident memory, 100 rooms after the load: 133.88 MiB
- PRAGMA synchronous at the open: 1
- PRAGMA synchronous after the load: 1

VERDICT	S4 p99 / max append latency per run (mac)	yrs	not valid (R5: other builds ran); numbers, information only: run 2: 67.463 ms / 180.902 ms (from the tick)
#### run 3

- Appends: count 600000, p50 5.035 ms, p99 18.423 ms, p99.9 52.865 ms, max 84.431 ms, mean 5.356 ms (sent 650000, mean update 189 bytes)
- Yjs writer: 148042 transactions, 650020 batches, largest transaction 100 batches, failed transactions 0; longest append transaction 61.8 ms, transactions over 50 ms 1
- Row writes (`Database::write`, plain collection, row about 301 bytes): sent 26000; count 24000, p50 1.757 ms, p99 13.070 ms, p99.9 53.647 ms, max 76.901 ms, mean 2.228 ms
- Search writes (collection with a search index, row about 1033 bytes): sent 6500; count 6000, p50 4.960 ms, p99 15.780 ms, p99.9 36.254 ms, max 62.513 ms, mean 5.037 ms
- Compaction of the 17 MB room: state 17002109 bytes; encode 2.7 ms; commit 51.4 ms; pruned 20 rows; log rows after 0
- WAL largest 20.14 MiB ; each second (MiB): 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 20.1 20.1 20.1 20.1 20.1 20.1 20.1 20.1 20.1 20.1 20.1 20.1 20.1 20.1 20.1 20.1 20.1 20.1 20.1 20.1 20.1 20.1 20.1 20.1 20.1 20.1 20.1 20.1 20.1 20.1 20.1 20.1 20.1 20.1 20.1 20.1 20.1 20.1 20.1 20.1 20.1 20.1 20.1 20.1 20.1 20.1 20.1 20.1 20.1 20.1 20.1 20.1 20.1 20.1 20.1 20.1 20.1 20.1 20.1 20.1
- Resident memory, database open, 0 rooms: 170.88 MiB
- Resident memory, 100 rooms, empty documents: 170.88 MiB
- Resident memory, 100 rooms + the 17 MB room: 187.16 MiB
- Resident memory, 100 rooms after the load: 151.08 MiB
- PRAGMA synchronous at the open: 1
- PRAGMA synchronous after the load: 1

VERDICT	S4 p99 / max append latency per run (mac)	yrs	not valid (R5: other builds ran); numbers, information only: run 3: 18.423 ms / 84.431 ms (from the tick)

Marked by hand in fix round 1 (controller ruling): these runs are not valid under R5 (other lanes built on the Mac), and they measured the latency from the scheduled tick. The verdict below replaces "pass: worst p99 67.463 ms <= 100 ms; WAL max 20.14 MiB < 256 MiB". The three "S4 p99 / max append latency per run (mac)" rows above (one after each run) were also changed by hand: each got "not valid (R5: other builds ran); numbers, information only: " at the start and " (from the tick)" at the end. Their old values were "run 1: 15.358 ms / 70.588 ms", "run 2: 67.463 ms / 180.902 ms" and "run 3: 18.423 ms / 84.431 ms"; the numbers are unchanged. No other row was changed.

VERDICT	S4 worst p99 <= 100 ms and WAL < 256 MiB (mac)	yrs	not valid (R5: other builds ran); numbers, information only: worst p99 67.463 ms (from the tick); WAL max 20.14 MiB

- Load at the end: 22:01  up 4 days, 32 mins, 1 user, load averages: 14.61 22.43 32.77
