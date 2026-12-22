## S4 part `yrs-runs-3`

- Started: 2026-12-22T05:18:50Z
- Commit: 11de84185d419ef280e9dd3b619e85fdd84ddd62
- Command (the binary and its arguments): `spike/target/release/yjs-2d3 s4 yrs --run 3`
- Host: brokkr
- CPU: Intel(R) Xeon(R) CPU E5-2680 v4 @ 2.40GHz (24 cores)
- Memory: 81 GiB
- OS: Linux 6.12.121+deb13-amd64
- File system of the databases: /dev/sda7 ext4 rw,relatime
- Disks: sda 1 QEMU HARDDISK  400G; sr0 1 QEMU DVD-ROM   755M
- Load at the start: 23:18:50 up 12 days, 39 min,  3 users,  load average: 1.28, 0.92, 2.63

100 rooms typing (20ms per batch per room), rows each 5ms, search rows each 20ms, 17 MB room 17001915 bytes, 10s warm-up, 120s measured. Latency from the arrival at the queue to the commit return.

#### run 3

- Appends, from the arrival at the queue: count 600000, p50 0.189 ms, p99 8.417 ms, p99.9 13.100 ms, max 649.394 ms, mean 1.092 ms (sent 650000, mean update 200 bytes)
- Appends, from the scheduled tick (also the late wake-up of the thread): count 600000, p50 0.261 ms, p99 10.227 ms, p99.9 552.410 ms, max 649.471 ms, mean 3.371 ms
- Writer append transaction (commit) time: count 526881, p50 0.137 ms, p99 0.710 ms, p99.9 7.350 ms, max 647.177 ms, mean 0.190 ms
- Machine load (129 samples, 1 a second): load average max 1.3 (limit 12.0 = 24 cores / 2); other build processes max 0 {}; valid. Load average each second: 1.3 1.3 1.3 1.3 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.3 1.3 1.3 1.3 1.3 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.0 1.0
- Yjs writer: 526881 transactions, 650020 batches, largest transaction 100 batches, failed transactions 0; longest append transaction 647.2 ms, transactions over 50 ms 2
- Row writes (`Database::write`, plain collection, row about 301 bytes): sent 26000; count 24000, p50 0.273 ms, p99 7.411 ms, p99.9 9.380 ms, max 646.678 ms, mean 0.859 ms
- Search writes (collection with a search index, row about 1033 bytes): sent 6500; count 6000, p50 0.524 ms, p99 7.841 ms, p99.9 10.251 ms, max 627.611 ms, mean 1.259 ms
- Compaction of the 17 MB room: state 17002120 bytes; encode 26.6 ms; commit 117.0 ms; pruned 20 rows; log rows after 0
- WAL largest 17.81 MiB ; each second (MiB): 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8
- Resident memory, database open, 0 rooms: 33.05 MiB
- Resident memory, 100 rooms, empty documents: 33.14 MiB
- Resident memory, 100 rooms + the 17 MB room: 69.97 MiB
- Resident memory, 100 rooms after the load: 134.35 MiB
- PRAGMA synchronous at the open: 1
- PRAGMA synchronous after the load: 1

VERDICT	S4 p99 / max append latency per run (linux)	yrs	run 3: 8.417 ms / 649.394 ms (commit p99 0.710 ms)
VERDICT	S4 worst p99 <= 100 ms and WAL < 256 MiB (linux)	yrs	pass: worst p99 8.417 ms <= 100 ms; WAL max 17.81 MiB < 256 MiB

- Load at the end: 23:21:03 up 12 days, 41 min,  3 users,  load average: 1.04, 0.97, 2.42
- Source (a note added at the copy, not output of the run): the text above is copied unchanged from the buri-run job log ferrobase-2d-3-20261221-231849-52440.log of brokkr (/srv/ferrobase/jobs/ on brokkr; the local copy in .superpowers/sdd/2026-12-18-sync-2d-3-yjs/linux-logs/ is not in git).
