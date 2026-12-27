## S6 part `octo`

- Started: 2026-12-22T05:32:59Z
- Commit: 11de84185d419ef280e9dd3b619e85fdd84ddd62
- Command (the binary and its arguments): `spike/target/release/yjs-2d3 s6 octo`
- Host: brokkr
- CPU: Intel(R) Xeon(R) CPU E5-2680 v4 @ 2.40GHz (24 cores)
- Memory: 81 GiB
- OS: Linux 6.12.121+deb13-amd64
- File system of the databases: /dev/sda7 ext4 rw,relatime
- Disks: sda 1 QEMU HARDDISK  400G; sr0 1 QEMU DVD-ROM   755M
- Load at the start: 23:32:59 up 12 days, 53 min,  3 users,  load average: 1.52, 1.17, 1.71

The S4 typing load alone (100 rooms, a batch each 20 ms each), 10 s warm-up, 60 s measured; NORMAL then FULL, twice. On macOS SQLite's FULL calls fsync, which does not flush the disk's cache (F_FULLFSYNC does), so the Mac number is not the cost of power-loss safety.

#### NORMAL round 1

- Appends, from the arrival at the queue: count 300000, p50 0.173 ms, p99 6.879 ms, p99.9 7.823 ms, max 9.891 ms, mean 0.645 ms (sent 350000, mean update 200 bytes)
- Appends, from the scheduled tick (also the late wake-up of the thread): count 300000, p50 0.244 ms, p99 6.952 ms, p99.9 7.892 ms, max 9.960 ms, mean 0.717 ms
- Writer append transaction (commit) time: count 308716, p50 0.130 ms, p99 0.258 ms, p99.9 6.474 ms, max 9.010 ms, mean 0.159 ms
- Machine load (70 samples, 1 a second): load average max 1.5 (limit 12.0 = 24 cores / 2); other build processes max 0 {}; valid. Load average each second: 1.5 1.4 1.4 1.4 1.4 1.4 1.4 1.4 1.4 1.4 1.4 1.2 1.2 1.2 1.2 1.3 1.3 1.3 1.3 1.3 1.3 1.3 1.3 1.3 1.3 1.3 1.3 1.3 1.3 1.3 1.2 1.2 1.2 1.2 1.2 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0
- Yjs writer: 308716 transactions, 350000 batches, largest transaction 45 batches, failed transactions 0; longest append transaction 9.0 ms, transactions over 50 ms 0
- WAL largest 3.98 MiB ; each second (MiB): 1.5 3.9 3.9 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0
- Resident memory, database open, 0 rooms: 8.73 MiB
- Resident memory, 100 rooms, empty documents: 9.13 MiB
- Resident memory, 100 rooms after the load: 32.51 MiB
- PRAGMA synchronous at the open: 1
- PRAGMA synchronous after the load: 1

#### FULL round 1

- Appends, from the arrival at the queue: count 300000, p50 0.586 ms, p99 5.110 ms, p99.9 5.910 ms, max 8.607 ms, mean 0.811 ms (sent 350000, mean update 200 bytes)
- Appends, from the scheduled tick (also the late wake-up of the thread): count 300000, p50 0.659 ms, p99 5.182 ms, p99.9 5.984 ms, max 8.692 ms, mean 0.884 ms
- Writer append transaction (commit) time: count 177263, p50 0.334 ms, p99 1.155 ms, p99.9 4.660 ms, max 6.223 ms, mean 0.385 ms
- Machine load (70 samples, 1 a second): load average max 1.6 (limit 12.0 = 24 cores / 2); other build processes max 0 {}; valid. Load average each second: 0.9 0.9 0.9 0.9 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.1 1.1 1.1 1.1 1.1 1.2 1.2 1.2 1.2 1.2 1.4 1.4 1.4 1.4 1.4 1.3 1.3 1.3 1.3 1.3 1.5 1.5 1.5 1.5 1.5 1.4 1.4 1.4 1.4 1.4 1.6 1.6 1.6 1.6 1.6 1.6 1.6 1.6 1.6 1.6 1.5 1.5 1.5 1.5 1.5 1.5 1.5 1.5 1.5 1.5 1.5
- Yjs writer: 177263 transactions, 350000 batches, largest transaction 32 batches, failed transactions 0; longest append transaction 6.2 ms, transactions over 50 ms 0
- WAL largest 4.00 MiB ; each second (MiB): 1.5 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0
- Resident memory, database open, 0 rooms: 26.23 MiB
- Resident memory, 100 rooms, empty documents: 26.23 MiB
- Resident memory, 100 rooms after the load: 36.31 MiB
- PRAGMA synchronous at the open: 1
- PRAGMA synchronous after `PRAGMA synchronous = FULL` (same closure): 2
- PRAGMA synchronous before the load: 2
- PRAGMA synchronous after the load: 2

#### NORMAL round 2

- Appends, from the arrival at the queue: count 300000, p50 0.176 ms, p99 6.549 ms, p99.9 7.356 ms, max 11.495 ms, mean 0.607 ms (sent 350000, mean update 200 bytes)
- Appends, from the scheduled tick (also the late wake-up of the thread): count 300000, p50 0.248 ms, p99 6.622 ms, p99.9 7.429 ms, max 11.566 ms, mean 0.680 ms
- Writer append transaction (commit) time: count 310973, p50 0.133 ms, p99 0.261 ms, p99.9 6.178 ms, max 10.262 ms, mean 0.159 ms
- Machine load (70 samples, 1 a second): load average max 1.5 (limit 12.0 = 24 cores / 2); other build processes max 0 {}; valid. Load average each second: 1.5 1.5 1.5 1.4 1.4 1.4 1.4 1.4 1.3 1.3 1.3 1.3 1.3 1.4 1.4 1.4 1.4 1.4 1.3 1.3 1.3 1.3 1.3 1.3 1.3 1.3 1.3 1.3 1.3 1.3 1.3 1.3 1.3 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0
- Yjs writer: 310973 transactions, 350000 batches, largest transaction 51 batches, failed transactions 0; longest append transaction 10.3 ms, transactions over 50 ms 0
- WAL largest 3.98 MiB ; each second (MiB): 1.5 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0
- Resident memory, database open, 0 rooms: 27.78 MiB
- Resident memory, 100 rooms, empty documents: 27.78 MiB
- Resident memory, 100 rooms after the load: 40.93 MiB
- PRAGMA synchronous at the open: 1
- PRAGMA synchronous after the load: 1

#### FULL round 2

- Appends, from the arrival at the queue: count 300000, p50 0.594 ms, p99 5.071 ms, p99.9 6.165 ms, max 76.347 ms, mean 0.850 ms (sent 350000, mean update 200 bytes)
- Appends, from the scheduled tick (also the late wake-up of the thread): count 300000, p50 0.665 ms, p99 5.239 ms, p99.9 39.240 ms, max 76.418 ms, mean 0.963 ms
- Writer append transaction (commit) time: count 174438, p50 0.340 ms, p99 1.148 ms, p99.9 4.600 ms, max 72.014 ms, mean 0.390 ms
- Machine load (70 samples, 1 a second): load average max 1.2 (limit 12.0 = 24 cores / 2); other build processes max 0 {}; valid. Load average each second: 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2
- Yjs writer: 174438 transactions, 350000 batches, largest transaction 98 batches, failed transactions 0; longest append transaction 72.0 ms, transactions over 50 ms 2
- WAL largest 4.00 MiB ; each second (MiB): 1.5 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0 4.0
- Resident memory, database open, 0 rooms: 31.85 MiB
- Resident memory, 100 rooms, empty documents: 31.85 MiB
- Resident memory, 100 rooms after the load: 40.96 MiB
- PRAGMA synchronous at the open: 1
- PRAGMA synchronous after `PRAGMA synchronous = FULL` (same closure): 2
- PRAGMA synchronous before the load: 2
- PRAGMA synchronous after the load: 2

Writer transaction (commit) time FULL/NORMAL: p50 x2.56, p99 x4.44, mean x2.43, max x4.06 (means of the runs: NORMAL p50 0.131 ms p99 0.259 ms; FULL p50 0.337 ms p99 1.151 ms)

Append latency from the arrival FULL/NORMAL: p50 x3.38, p99 x0.76, mean x1.33, max x3.97 (means of the runs: NORMAL p50 0.174 ms p99 6.714 ms; FULL p50 0.590 ms p99 5.090 ms)

VERDICT	S6 synchronous=FULL cost on the append path (linux)	octo	Writer transaction (commit) time FULL/NORMAL: p50 x2.56, p99 x4.44, mean x2.43, max x4.06 (means of the runs: NORMAL p50 0.131 ms p99 0.259 ms; FULL p50 0.337 ms p99 1.151 ms); Append latency from the arrival FULL/NORMAL: p50 x3.38, p99 x0.76, mean x1.33, max x3.97 (means of the runs: NORMAL p50 0.174 ms p99 6.714 ms; FULL p50 0.590 ms p99 5.090 ms) (a number for the owner)

- Load at the end: 23:37:45 up 12 days, 58 min,  3 users,  load average: 1.23, 1.17, 1.56
- Source (a note added at the copy, not output of the run): the text above is copied unchanged from the buri-run job log ferrobase-2d-3-20261221-233258-73059.log of brokkr (/srv/ferrobase/jobs/ on brokkr; the local copy in .superpowers/sdd/2026-12-18-sync-2d-3-yjs/linux-logs/ is not in git).
