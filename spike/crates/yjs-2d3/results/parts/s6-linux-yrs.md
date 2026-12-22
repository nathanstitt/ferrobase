## S6 part `yrs`

- Started: 2026-12-22T05:28:06Z
- Commit: 11de84185d419ef280e9dd3b619e85fdd84ddd62
- Command (the binary and its arguments): `spike/target/release/yjs-2d3 s6 yrs`
- Host: brokkr
- CPU: Intel(R) Xeon(R) CPU E5-2680 v4 @ 2.40GHz (24 cores)
- Memory: 81 GiB
- OS: Linux 6.12.121+deb13-amd64
- File system of the databases: /dev/sda7 ext4 rw,relatime
- Disks: sda 1 QEMU HARDDISK  400G; sr0 1 QEMU DVD-ROM   755M
- Load at the start: 23:28:06 up 12 days, 48 min,  3 users,  load average: 1.00, 1.02, 1.90

The S4 typing load alone (100 rooms, a batch each 20 ms each), 10 s warm-up, 60 s measured; NORMAL then FULL, twice. On macOS SQLite's FULL calls fsync, which does not flush the disk's cache (F_FULLFSYNC does), so the Mac number is not the cost of power-loss safety.

#### NORMAL round 1

- Appends, from the arrival at the queue: count 300000, p50 0.192 ms, p99 7.252 ms, p99.9 8.339 ms, max 11.235 ms, mean 0.711 ms (sent 350000, mean update 200 bytes)
- Appends, from the scheduled tick (also the late wake-up of the thread): count 300000, p50 0.268 ms, p99 7.327 ms, p99.9 8.425 ms, max 11.319 ms, mean 0.786 ms
- Writer append transaction (commit) time: count 306390, p50 0.138 ms, p99 0.305 ms, p99.9 6.825 ms, max 9.810 ms, mean 0.171 ms
- Machine load (70 samples, 1 a second): load average max 1.0 (limit 12.0 = 24 cores / 2); other build processes max 0 {}; valid. Load average each second: 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0
- Yjs writer: 306390 transactions, 350000 batches, largest transaction 49 batches, failed transactions 0; longest append transaction 9.8 ms, transactions over 50 ms 0
- WAL largest 3.97 MiB ; each second (MiB): 1.5 3.9 3.9 3.9 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0
- Resident memory, database open, 0 rooms: 8.76 MiB
- Resident memory, 100 rooms, empty documents: 9.11 MiB
- Resident memory, 100 rooms after the load: 32.59 MiB
- PRAGMA synchronous at the open: 1
- PRAGMA synchronous after the load: 1

#### FULL round 1

- Appends, from the arrival at the queue: count 300000, p50 0.614 ms, p99 5.552 ms, p99.9 6.660 ms, max 11.354 ms, mean 0.877 ms (sent 350000, mean update 200 bytes)
- Appends, from the scheduled tick (also the late wake-up of the thread): count 300000, p50 0.689 ms, p99 5.627 ms, p99.9 6.736 ms, max 11.427 ms, mean 0.952 ms
- Writer append transaction (commit) time: count 167850, p50 0.349 ms, p99 1.239 ms, p99.9 5.100 ms, max 7.536 ms, mean 0.405 ms
- Machine load (70 samples, 1 a second): load average max 1.2 (limit 12.0 = 24 cores / 2); other build processes max 0 {}; valid. Load average each second: 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2
- Yjs writer: 167850 transactions, 350000 batches, largest transaction 38 batches, failed transactions 0; longest append transaction 7.5 ms, transactions over 50 ms 0
- WAL largest 4.03 MiB ; each second (MiB): 1.5 3.9 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0
- Resident memory, database open, 0 rooms: 26.70 MiB
- Resident memory, 100 rooms, empty documents: 26.70 MiB
- Resident memory, 100 rooms after the load: 36.20 MiB
- PRAGMA synchronous at the open: 1
- PRAGMA synchronous after `PRAGMA synchronous = FULL` (same closure): 2
- PRAGMA synchronous before the load: 2
- PRAGMA synchronous after the load: 2

#### NORMAL round 2

- Appends, from the arrival at the queue: count 300000, p50 0.176 ms, p99 6.560 ms, p99.9 7.514 ms, max 12.201 ms, mean 0.612 ms (sent 350000, mean update 200 bytes)
- Appends, from the scheduled tick (also the late wake-up of the thread): count 300000, p50 0.249 ms, p99 6.634 ms, p99.9 7.591 ms, max 12.267 ms, mean 0.685 ms
- Writer append transaction (commit) time: count 310562, p50 0.133 ms, p99 0.281 ms, p99.9 6.142 ms, max 9.218 ms, mean 0.161 ms
- Machine load (70 samples, 1 a second): load average max 1.2 (limit 12.0 = 24 cores / 2); other build processes max 0 {}; valid. Load average each second: 1.2 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.2 1.2 1.2 1.2 1.2 1.1 1.1 1.1 1.1 1.1 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 0.9 0.9 0.9 0.9 0.9 0.9 0.9 0.9 0.9 0.9 0.9 0.9 0.9 0.9 0.9 0.9 0.9 0.9 0.9 0.9
- Yjs writer: 310562 transactions, 350000 batches, largest transaction 46 batches, failed transactions 0; longest append transaction 9.2 ms, transactions over 50 ms 0
- WAL largest 3.98 MiB ; each second (MiB): 1.5 3.9 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0
- Resident memory, database open, 0 rooms: 27.14 MiB
- Resident memory, 100 rooms, empty documents: 27.14 MiB
- Resident memory, 100 rooms after the load: 40.52 MiB
- PRAGMA synchronous at the open: 1
- PRAGMA synchronous after the load: 1

#### FULL round 2

- Appends, from the arrival at the queue: count 300000, p50 0.594 ms, p99 5.136 ms, p99.9 7.504 ms, max 82.628 ms, mean 0.857 ms (sent 350000, mean update 200 bytes)
- Appends, from the scheduled tick (also the late wake-up of the thread): count 300000, p50 0.666 ms, p99 5.283 ms, p99.9 32.109 ms, max 82.700 ms, mean 0.971 ms
- Writer append transaction (commit) time: count 174947, p50 0.337 ms, p99 1.180 ms, p99.9 4.603 ms, max 78.435 ms, mean 0.390 ms
- Machine load (70 samples, 1 a second): load average max 1.7 (limit 12.0 = 24 cores / 2); other build processes max 0 {}; valid. Load average each second: 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.3 1.3 1.3 1.3 1.3 1.4 1.4 1.4 1.4 1.4 1.4 1.4 1.4 1.4 1.4 1.4 1.4 1.4 1.4 1.4 1.4 1.4 1.4 1.4 1.7 1.7 1.7 1.7 1.7 1.6 1.6
- Yjs writer: 174947 transactions, 350000 batches, largest transaction 98 batches, failed transactions 0; longest append transaction 78.4 ms, transactions over 50 ms 1
- WAL largest 4.00 MiB ; each second (MiB): 1.5 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0
- Resident memory, database open, 0 rooms: 31.47 MiB
- Resident memory, 100 rooms, empty documents: 31.47 MiB
- Resident memory, 100 rooms after the load: 40.65 MiB
- PRAGMA synchronous at the open: 1
- PRAGMA synchronous after `PRAGMA synchronous = FULL` (same closure): 2
- PRAGMA synchronous before the load: 2
- PRAGMA synchronous after the load: 2

Writer transaction (commit) time FULL/NORMAL: p50 x2.53, p99 x4.13, mean x2.39, max x4.52 (means of the runs: NORMAL p50 0.135 ms p99 0.293 ms; FULL p50 0.343 ms p99 1.209 ms)

Append latency from the arrival FULL/NORMAL: p50 x3.28, p99 x0.77, mean x1.31, max x4.01 (means of the runs: NORMAL p50 0.184 ms p99 6.906 ms; FULL p50 0.604 ms p99 5.344 ms)

VERDICT	S6 synchronous=FULL cost on the append path (linux)	yrs	Writer transaction (commit) time FULL/NORMAL: p50 x2.53, p99 x4.13, mean x2.39, max x4.52 (means of the runs: NORMAL p50 0.135 ms p99 0.293 ms; FULL p50 0.343 ms p99 1.209 ms); Append latency from the arrival FULL/NORMAL: p50 x3.28, p99 x0.77, mean x1.31, max x4.01 (means of the runs: NORMAL p50 0.184 ms p99 6.906 ms; FULL p50 0.604 ms p99 5.344 ms) (a number for the owner)

- Load at the end: 23:32:52 up 12 days, 53 min,  3 users,  load average: 1.65, 1.19, 1.72
- Source (a note added at the copy, not output of the run): the text above is copied unchanged from the buri-run job log ferrobase-2d-3-20261221-232805-68090.log of brokkr (/srv/ferrobase/jobs/ on brokkr; the local copy in .superpowers/sdd/2026-12-18-sync-2d-3-yjs/linux-logs/ is not in git).
