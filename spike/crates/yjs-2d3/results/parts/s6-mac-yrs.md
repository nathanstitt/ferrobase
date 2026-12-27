## S6 part `yrs`

- Started: 2026-12-22T04:09:13Z
- Commit: afac05fbab829de5824c16d9693e160554c31da6 + the uncommitted spike changes of this commit
- Command (the binary and its arguments): `/Volumes/builds/cargo/ferrobase-2d-3/target/release/yjs-2d3 s6 yrs`
- Mac model: Mac16,7
- CPU: Apple M4 Pro (14 cores)
- Memory: 48 GiB
- OS: macOS 27.2.1
- Disk of the databases (/dev/disk3s5): APPLE SSD AP1024Z (store disk0s2) / solid state: Yes / protocol: Apple Fabric / file system: apfs
- Load at the start: 22:09  up 4 days, 40 mins, 1 user, load averages: 8.94 13.62 23.72

The S4 typing load alone (100 rooms, a batch each 20 ms each), 10 s warm-up, 60 s measured; NORMAL then FULL, twice. On macOS SQLite's FULL calls fsync, which does not flush the disk's cache (F_FULLFSYNC does), so the Mac number is not the cost of power-loss safety.

#### NORMAL round 1

- Appends: count 300000, p50 4.929 ms, p99 12.254 ms, p99.9 29.963 ms, max 53.575 ms, mean 4.966 ms (sent 350000, mean update 189 bytes)
- Yjs writer: 89074 transactions, 350000 batches, largest transaction 95 batches, failed transactions 0; longest append transaction 20.5 ms, transactions over 50 ms 0
- WAL largest 4.43 MiB ; each second (MiB): 1.5 4.0 4.0 4.1 4.1 4.1 4.1 4.1 4.1 4.1 4.1 4.1 4.1 4.1 4.1 4.1 4.1 4.4 4.4 4.4 4.4 4.4 4.4 4.4 4.4 4.4 4.4 4.4 4.4 4.4 4.4 4.4 4.4 4.4 4.4 4.4 4.4 4.4 4.4 4.4 4.4 4.4 4.4 4.4 4.4 4.4 4.4 4.4 4.4 4.4 4.4 4.4 4.4 4.4 4.4 4.4 4.4 4.4 4.4 4.4 4.4 4.4 4.4 4.4 4.4 4.4 4.4 4.4 4.4 4.4
- Resident memory, database open, 0 rooms: 10.66 MiB
- Resident memory, 100 rooms, empty documents: 10.98 MiB
- Resident memory, 100 rooms after the load: 37.89 MiB
- PRAGMA synchronous at the open: 1
- PRAGMA synchronous after the load: 1

#### FULL round 1

- Appends: count 300000, p50 4.951 ms, p99 11.819 ms, p99.9 84.290 ms, max 111.710 ms, mean 5.125 ms (sent 350000, mean update 189 bytes)
- Yjs writer: 88077 transactions, 350000 batches, largest transaction 97 batches, failed transactions 0; longest append transaction 87.8 ms, transactions over 50 ms 1
- WAL largest 4.71 MiB ; each second (MiB): 1.5 4.0 4.0 4.0 4.0 4.0 4.1 4.1 4.1 4.1 4.1 4.1 4.1 4.1 4.2 4.2 4.2 4.2 4.2 4.2 4.2 4.2 4.2 4.2 4.2 4.2 4.2 4.2 4.2 4.2 4.2 4.2 4.2 4.2 4.2 4.2 4.2 4.2 4.2 4.2 4.2 4.2 4.2 4.2 4.2 4.2 4.2 4.2 4.2 4.2 4.2 4.2 4.2 4.2 4.2 4.2 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7
- Resident memory, database open, 0 rooms: 40.55 MiB
- Resident memory, 100 rooms, empty documents: 40.56 MiB
- Resident memory, 100 rooms after the load: 40.05 MiB
- PRAGMA synchronous at the open: 1
- PRAGMA synchronous after `PRAGMA synchronous = FULL` (same closure): 2
- PRAGMA synchronous before the load: 2
- PRAGMA synchronous after the load: 2

#### NORMAL round 2

- Appends: count 300000, p50 5.964 ms, p99 158.756 ms, p99.9 225.637 ms, max 246.104 ms, mean 14.342 ms (sent 350000, mean update 189 bytes)
- Yjs writer: 62188 transactions, 350000 batches, largest transaction 100 batches, failed transactions 0; longest append transaction 171.2 ms, transactions over 50 ms 44
- WAL largest 4.72 MiB ; each second (MiB): 1.5 4.0 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.5 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7
- Resident memory, database open, 0 rooms: 42.34 MiB
- Resident memory, 100 rooms, empty documents: 42.34 MiB
- Resident memory, 100 rooms after the load: 43.95 MiB
- PRAGMA synchronous at the open: 1
- PRAGMA synchronous after the load: 1

#### FULL round 2

- Appends: count 300000, p50 5.451 ms, p99 59.686 ms, p99.9 213.374 ms, max 256.011 ms, mean 7.383 ms (sent 350000, mean update 189 bytes)
- Yjs writer: 71993 transactions, 350000 batches, largest transaction 100 batches, failed transactions 0; longest append transaction 241.4 ms, transactions over 50 ms 13
- WAL largest 4.77 MiB ; each second (MiB): 1.5 4.0 4.0 4.3 4.3 4.3 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.7 4.8 4.8 4.8 4.8 4.8 4.8 4.8 4.8 4.8 4.8 4.8 4.8 4.8 4.8 4.8 4.8 4.8 4.8 4.8 4.8 4.8 4.8 4.8 4.8 4.8 4.8
- Resident memory, database open, 0 rooms: 43.92 MiB
- Resident memory, 100 rooms, empty documents: 43.92 MiB
- Resident memory, 100 rooms after the load: 48.03 MiB
- PRAGMA synchronous at the open: 1
- PRAGMA synchronous after `PRAGMA synchronous = FULL` (same closure): 2
- PRAGMA synchronous before the load: 2
- PRAGMA synchronous after the load: 2

Marked by hand in fix round 1 (controller ruling): these runs are not valid under R5 (other lanes built on the Mac), and they measured only the latency from the scheduled tick, which hides the commit time. The FULL/NORMAL ratio line and the verdict "(a number for the owner)" are removed; no ratio comes from these runs. The removed ratio line was "FULL/NORMAL: p50 x0.95, p99 x0.42, mean x0.65, max x1.23 (means of the 2 runs: NORMAL p50 5.446 ms p99 85.505 ms; FULL p50 5.201 ms p99 35.752 ms)"; the verdict value below replaces that same text followed by " (a number for the owner)". No other row was changed.

VERDICT	S6 synchronous=FULL cost on the append path (mac)	yrs	not valid (R5: other builds ran); numbers, information only: latency from the tick p50 NORMAL 5.446 ms FULL 5.201 ms

- Load at the end: 22:13  up 4 days, 45 mins, 1 user, load averages: 112.12 49.32 34.75
