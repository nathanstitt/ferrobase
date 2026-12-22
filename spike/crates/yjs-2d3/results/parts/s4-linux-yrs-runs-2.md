## S4 part `yrs-runs-2`

- Started: 2026-12-22T05:16:33Z
- Commit: 11de84185d419ef280e9dd3b619e85fdd84ddd62
- Command (the binary and its arguments): `spike/target/release/yjs-2d3 s4 yrs --run 2`
- Host: brokkr
- CPU: Intel(R) Xeon(R) CPU E5-2680 v4 @ 2.40GHz (24 cores)
- Memory: 81 GiB
- OS: Linux 6.12.121+deb13-amd64
- File system of the databases: /dev/sda7 ext4 rw,relatime
- Disks: sda 1 QEMU HARDDISK  400G; sr0 1 QEMU DVD-ROM   755M
- Load at the start: 23:16:33 up 12 days, 37 min,  3 users,  load average: 1.02, 0.70, 2.86

100 rooms typing (20ms per batch per room), rows each 5ms, search rows each 20ms, 17 MB room 17001915 bytes, 10s warm-up, 120s measured. Latency from the arrival at the queue to the commit return.

#### run 2

- Appends, from the arrival at the queue: count 600000, p50 0.194 ms, p99 8.247 ms, p99.9 10.098 ms, max 155.072 ms, mean 0.949 ms (sent 650000, mean update 200 bytes)
- Appends, from the scheduled tick (also the late wake-up of the thread): count 600000, p50 0.269 ms, p99 8.391 ms, p99.9 59.048 ms, max 155.142 ms, mean 1.117 ms
- Writer append transaction (commit) time: count 532068, p50 0.138 ms, p99 0.714 ms, p99.9 7.397 ms, max 22.953 ms, mean 0.190 ms
- Machine load (129 samples, 1 a second): load average max 1.4 (limit 12.0 = 24 cores / 2); other build processes max 0 {}; valid. Load average each second: 1.0 0.9 0.9 0.9 0.9 0.9 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.2 1.2 1.2 1.2 1.2 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.3 1.3 1.3 1.3 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.2 1.4 1.4 1.4 1.4 1.4 1.3 1.3 1.3 1.3 1.3 1.2 1.2 1.2 1.2 1.2 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.3 1.3 1.3 1.3 1.3 1.2 1.2 1.2 1.2 1.2 1.1 1.1 1.1 1.1 1.1
- Yjs writer: 532068 transactions, 650020 batches, largest transaction 100 batches, failed transactions 0; longest append transaction 23.0 ms, transactions over 50 ms 0
- Row writes (`Database::write`, plain collection, row about 301 bytes): sent 26000; count 24000, p50 0.279 ms, p99 7.380 ms, p99.9 8.508 ms, max 116.902 ms, mean 0.820 ms
- Search writes (collection with a search index, row about 1033 bytes): sent 6500; count 6000, p50 0.529 ms, p99 7.857 ms, p99.9 10.085 ms, max 112.299 ms, mean 1.136 ms
- Compaction of the 17 MB room: state 17002120 bytes; encode 29.7 ms; commit 119.2 ms; pruned 20 rows; log rows after 0
- WAL largest 18.64 MiB ; each second (MiB): 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 18.6 18.6 18.6 18.6 18.6 18.6 18.6 18.6 18.6 18.6 18.6 18.6 18.6 18.6 18.6 18.6 18.6 18.6 18.6 18.6 18.6 18.6 18.6 18.6 18.6 18.6 18.6 18.6 18.6 18.6 18.6 18.6 18.6 18.6 18.6 18.6 18.6 18.6 18.6 18.6 18.6 18.6 18.6 18.6 18.6 18.6 18.6 18.6 18.6 18.6 18.6 18.6 18.6 18.6 18.6 18.6 18.6 18.6 18.6 18.6
- Resident memory, database open, 0 rooms: 31.10 MiB
- Resident memory, 100 rooms, empty documents: 31.19 MiB
- Resident memory, 100 rooms + the 17 MB room: 68.01 MiB
- Resident memory, 100 rooms after the load: 134.16 MiB
- PRAGMA synchronous at the open: 1
- PRAGMA synchronous after the load: 1

VERDICT	S4 p99 / max append latency per run (linux)	yrs	run 2: 8.247 ms / 155.072 ms (commit p99 0.714 ms)
VERDICT	S4 worst p99 <= 100 ms and WAL < 256 MiB (linux)	yrs	pass: worst p99 8.247 ms <= 100 ms; WAL max 18.64 MiB < 256 MiB

- Load at the end: 23:18:46 up 12 days, 39 min,  3 users,  load average: 1.21, 0.90, 2.64
- Source (a note added at the copy, not output of the run): the text above is copied unchanged from the buri-run job log ferrobase-2d-3-20261221-231632-45931.log of brokkr (/srv/ferrobase/jobs/ on brokkr; the local copy in .superpowers/sdd/2026-12-18-sync-2d-3-yjs/linux-logs/ is not in git).
