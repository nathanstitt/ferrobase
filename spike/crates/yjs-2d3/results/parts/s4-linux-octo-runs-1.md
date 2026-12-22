## S4 part `octo-runs-1`

- Started: 2026-12-22T05:21:14Z
- Commit: 11de84185d419ef280e9dd3b619e85fdd84ddd62
- Command (the binary and its arguments): `spike/target/release/yjs-2d3 s4 octo --run 1`
- Host: brokkr
- CPU: Intel(R) Xeon(R) CPU E5-2680 v4 @ 2.40GHz (24 cores)
- Memory: 81 GiB
- OS: Linux 6.12.121+deb13-amd64
- File system of the databases: /dev/sda7 ext4 rw,relatime
- Disks: sda 1 QEMU HARDDISK  400G; sr0 1 QEMU DVD-ROM   755M
- Load at the start: 23:21:14 up 12 days, 41 min,  3 users,  load average: 0.95, 0.95, 2.40

100 rooms typing (20ms per batch per room), rows each 5ms, search rows each 20ms, 17 MB room 17001915 bytes, 10s warm-up, 120s measured. Latency from the arrival at the queue to the commit return.

#### run 1

- Appends, from the arrival at the queue: count 600000, p50 0.199 ms, p99 7.505 ms, p99.9 9.389 ms, max 148.971 ms, mean 0.844 ms (sent 650000, mean update 200 bytes)
- Appends, from the scheduled tick (also the late wake-up of the thread): count 600000, p50 0.273 ms, p99 7.640 ms, p99.9 52.227 ms, max 149.037 ms, mean 1.003 ms
- Writer append transaction (commit) time: count 538588, p50 0.140 ms, p99 0.753 ms, p99.9 6.719 ms, max 21.946 ms, mean 0.189 ms
- Machine load (129 samples, 1 a second): load average max 1.2 (limit 12.0 = 24 cores / 2); other build processes max 0 {}; valid. Load average each second: 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.1 1.1 1.1 1.1 1.1 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.2 1.2 1.2 1.2 1.2 1.1
- Yjs writer: 538588 transactions, 650020 batches, largest transaction 100 batches, failed transactions 0; longest append transaction 21.9 ms, transactions over 50 ms 0
- Row writes (`Database::write`, plain collection, row about 301 bytes): sent 26000; count 24000, p50 0.265 ms, p99 6.641 ms, p99.9 7.636 ms, max 115.837 ms, mean 0.733 ms
- Search writes (collection with a search index, row about 1033 bytes): sent 6500; count 6000, p50 0.552 ms, p99 7.150 ms, p99.9 9.758 ms, max 106.242 ms, mean 1.098 ms
- Compaction of the 17 MB room: state 17002120 bytes; encode 24.4 ms; commit 119.9 ms; pruned 20 rows; log rows after 0
- WAL largest 19.69 MiB ; each second (MiB): 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 19.7 19.7 19.7 19.7 19.7 19.7 19.7 19.7 19.7 19.7 19.7 19.7 19.7 19.7 19.7 19.7 19.7 19.7 19.7 19.7 19.7 19.7 19.7 19.7 19.7 19.7 19.7 19.7 19.7 19.7 19.7 19.7 19.7 19.7 19.7 19.7 19.7 19.7 19.7 19.7 19.7 19.7 19.7 19.7 19.7 19.7 19.7 19.7 19.7 19.7 19.7 19.7 19.7 19.7 19.7 19.7 19.7 19.7 19.7 19.7
- Resident memory, database open, 0 rooms: 31.28 MiB
- Resident memory, 100 rooms, empty documents: 31.62 MiB
- Resident memory, 100 rooms + the 17 MB room: 67.44 MiB
- Resident memory, 100 rooms after the load: 131.62 MiB
- PRAGMA synchronous at the open: 1
- PRAGMA synchronous after the load: 1

VERDICT	S4 p99 / max append latency per run (linux)	octo	run 1: 7.505 ms / 148.971 ms (commit p99 0.753 ms)
VERDICT	S4 worst p99 <= 100 ms and WAL < 256 MiB (linux)	octo	pass: worst p99 7.505 ms <= 100 ms; WAL max 19.69 MiB < 256 MiB

- Load at the end: 23:23:26 up 12 days, 43 min,  3 users,  load average: 1.14, 1.02, 2.22
- Source (a note added at the copy, not output of the run): the text above is copied unchanged from the buri-run job log ferrobase-2d-3-20261221-232113-55722.log of brokkr (/srv/ferrobase/jobs/ on brokkr; the local copy in .superpowers/sdd/2026-12-18-sync-2d-3-yjs/linux-logs/ is not in git).
