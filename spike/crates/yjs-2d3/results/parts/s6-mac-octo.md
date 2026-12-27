## S6 part `octo`

- Started: 2026-12-22T04:14:19Z
- Commit: afac05fbab829de5824c16d9693e160554c31da6 + the uncommitted spike changes of this commit
- Command (the binary and its arguments): `/Volumes/builds/cargo/ferrobase-2d-3/target/release/yjs-2d3 s6 octo`
- Mac model: Mac16,7
- CPU: Apple M4 Pro (14 cores)
- Memory: 48 GiB
- OS: macOS 27.2.1
- Disk of the databases (/dev/disk3s5): APPLE SSD AP1024Z (store disk0s2) / solid state: Yes / protocol: Apple Fabric / file system: apfs
- Load at the start: 22:14  up 4 days, 45 mins, 1 user, load averages: 115.68 55.23 37.30

The S4 typing load alone (100 rooms, a batch each 20 ms each), 10 s warm-up, 60 s measured; NORMAL then FULL, twice. On macOS SQLite's FULL calls fsync, which does not flush the disk's cache (F_FULLFSYNC does), so the Mac number is not the cost of power-loss safety.

#### NORMAL round 1

- Appends: count 300000, p50 6.336 ms, p99 2340.225 ms, p99.9 3375.930 ms, max 3500.317 ms, mean 170.556 ms (sent 350000, mean update 189 bytes)
- Yjs writer: 59262 transactions, 350000 batches, largest transaction 100 batches, failed transactions 0; longest append transaction 417.7 ms, transactions over 50 ms 64
- WAL largest 4.74 MiB ; each second (MiB): 1.5 4.0 4.1 4.1 4.1 4.1 4.1 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.6 4.6 4.6 4.6 4.6 4.6 4.6 4.6 4.6 4.6 4.6 4.6 4.6 4.6 4.6 4.6 4.6 4.6 4.6 4.6 4.6 4.6 4.6 4.6 4.6 4.6 4.6 4.6 4.6 4.6 4.6 4.6 4.6 4.6 4.6 4.6 4.6 4.6 4.6 4.7 4.7 4.7 4.7
- Resident memory, database open, 0 rooms: 10.61 MiB
- Resident memory, 100 rooms, empty documents: 11.00 MiB
- Resident memory, 100 rooms after the load: 29.94 MiB
- PRAGMA synchronous at the open: 1
- PRAGMA synchronous after the load: 1

#### FULL round 1

- Appends: count 300000, p50 5.231 ms, p99 45.614 ms, p99.9 82.738 ms, max 105.162 ms, mean 6.439 ms (sent 350000, mean update 189 bytes)
- Yjs writer: 71720 transactions, 350000 batches, largest transaction 100 batches, failed transactions 0; longest append transaction 101.4 ms, transactions over 50 ms 7
- WAL largest 4.53 MiB ; each second (MiB): 1.5 4.2 4.2 4.2 4.2 4.2 4.2 4.2 4.4 4.4 4.4 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5
- Resident memory, database open, 0 rooms: 30.78 MiB
- Resident memory, 100 rooms, empty documents: 30.84 MiB
- Resident memory, 100 rooms after the load: 33.38 MiB
- PRAGMA synchronous at the open: 1
- PRAGMA synchronous after `PRAGMA synchronous = FULL` (same closure): 2
- PRAGMA synchronous before the load: 2
- PRAGMA synchronous after the load: 2

#### NORMAL round 2

- Appends: count 300000, p50 5.005 ms, p99 33.427 ms, p99.9 94.771 ms, max 125.385 ms, mean 5.827 ms (sent 350000, mean update 189 bytes)
- Yjs writer: 84506 transactions, 350000 batches, largest transaction 100 batches, failed transactions 0; longest append transaction 87.5 ms, transactions over 50 ms 6
- WAL largest 4.51 MiB ; each second (MiB): 1.5 4.0 4.0 4.0 4.0 4.0 4.4 4.4 4.4 4.4 4.4 4.4 4.4 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5
- Resident memory, database open, 0 rooms: 36.38 MiB
- Resident memory, 100 rooms, empty documents: 36.44 MiB
- Resident memory, 100 rooms after the load: 32.98 MiB
- PRAGMA synchronous at the open: 1
- PRAGMA synchronous after the load: 1

#### FULL round 2

- Appends: count 300000, p50 5.312 ms, p99 41.210 ms, p99.9 118.611 ms, max 139.729 ms, mean 6.616 ms (sent 350000, mean update 189 bytes)
- Yjs writer: 81795 transactions, 350000 batches, largest transaction 100 batches, failed transactions 0; longest append transaction 132.2 ms, transactions over 50 ms 3
- WAL largest 4.54 MiB ; each second (MiB): 1.5 4.0 4.0 4.0 4.0 4.0 4.1 4.1 4.1 4.1 4.1 4.1 4.1 4.1 4.1 4.1 4.3 4.3 4.3 4.3 4.3 4.3 4.3 4.3 4.3 4.3 4.3 4.3 4.3 4.3 4.3 4.3 4.4 4.4 4.4 4.4 4.4 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5
- Resident memory, database open, 0 rooms: 36.80 MiB
- Resident memory, 100 rooms, empty documents: 36.86 MiB
- Resident memory, 100 rooms after the load: 36.17 MiB
- PRAGMA synchronous at the open: 1
- PRAGMA synchronous after `PRAGMA synchronous = FULL` (same closure): 2
- PRAGMA synchronous before the load: 2
- PRAGMA synchronous after the load: 2

Marked by hand in fix round 1 (controller ruling): these runs are not valid under R5 (other lanes built on the Mac), and they measured only the latency from the scheduled tick, which hides the commit time. The FULL/NORMAL ratio line and the verdict "(a number for the owner)" are removed; no ratio comes from these runs. The removed ratio line was "FULL/NORMAL: p50 x0.93, p99 x0.04, mean x0.07, max x0.07 (means of the 2 runs: NORMAL p50 5.670 ms p99 1186.826 ms; FULL p50 5.271 ms p99 43.412 ms)"; the verdict value below replaces that same text followed by " (a number for the owner)". No other row was changed.

VERDICT	S6 synchronous=FULL cost on the append path (mac)	octo	not valid (R5: other builds ran); numbers, information only: latency from the tick p50 NORMAL 5.670 ms FULL 5.271 ms

- Load at the end: 22:19  up 4 days, 50 mins, 1 user, load averages: 511.00 301.22 150.18
