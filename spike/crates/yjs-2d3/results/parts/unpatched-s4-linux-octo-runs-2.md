## S4 part `octo-runs-2`

- Started: 2026-12-22T05:23:30Z
- Commit: 11de84185d419ef280e9dd3b619e85fdd84ddd62
- Command (the binary and its arguments): `spike/target/release/yjs-2d3 s4 octo --run 2`
- Host: brokkr
- CPU: Intel(R) Xeon(R) CPU E5-2680 v4 @ 2.40GHz (24 cores)
- Memory: 81 GiB
- OS: Linux 6.12.121+deb13-amd64
- File system of the databases: /dev/sda7 ext4 rw,relatime
- Disks: sda 1 QEMU HARDDISK  400G; sr0 1 QEMU DVD-ROM   755M
- Load at the start: 23:23:30 up 12 days, 43 min,  3 users,  load average: 1.05, 1.00, 2.21

100 rooms typing (20ms per batch per room), rows each 5ms, search rows each 20ms, 17 MB room 17001915 bytes, 10s warm-up, 120s measured. Latency from the arrival at the queue to the commit return.

#### run 2

- Appends, from the arrival at the queue: count 600000, p50 0.204 ms, p99 7.917 ms, p99.9 9.665 ms, max 152.146 ms, mean 0.902 ms (sent 650000, mean update 200 bytes)
- Appends, from the scheduled tick (also the late wake-up of the thread): count 600000, p50 0.281 ms, p99 8.067 ms, p99.9 55.895 ms, max 152.217 ms, mean 1.068 ms
- Writer append transaction (commit) time: count 536560, p50 0.140 ms, p99 0.715 ms, p99.9 7.135 ms, max 23.734 ms, mean 0.190 ms
- Machine load (129 samples, 1 a second): load average max 1.1 (limit 12.0 = 24 cores / 2); other build processes max 0 {}; valid. Load average each second: 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1
- Yjs writer: 536560 transactions, 650020 batches, largest transaction 100 batches, failed transactions 0; longest append transaction 23.7 ms, transactions over 50 ms 0
- Row writes (`Database::write`, plain collection, row about 301 bytes): sent 26000; count 24000, p50 0.270 ms, p99 7.009 ms, p99.9 8.089 ms, max 118.890 ms, mean 0.771 ms
- Search writes (collection with a search index, row about 1033 bytes): sent 6500; count 6000, p50 0.552 ms, p99 7.587 ms, p99.9 9.934 ms, max 109.278 ms, mean 1.125 ms
- Compaction of the 17 MB room: state 17002120 bytes; encode 25.0 ms; commit 122.3 ms; pruned 20 rows; log rows after 0
- WAL largest 19.39 MiB ; each second (MiB): 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4 19.4
- Resident memory, database open, 0 rooms: 31.34 MiB
- Resident memory, 100 rooms, empty documents: 31.74 MiB
- Resident memory, 100 rooms + the 17 MB room: 68.73 MiB
- Resident memory, 100 rooms after the load: 130.65 MiB
- PRAGMA synchronous at the open: 1
- PRAGMA synchronous after the load: 1

VERDICT	S4 p99 / max append latency per run (linux)	octo	run 2: 7.917 ms / 152.146 ms (commit p99 0.715 ms)
VERDICT	S4 worst p99 <= 100 ms and WAL < 256 MiB (linux)	octo	pass: worst p99 7.917 ms <= 100 ms; WAL max 19.39 MiB < 256 MiB

- Load at the end: 23:25:43 up 12 days, 46 min,  3 users,  load average: 1.14, 1.03, 2.05
- Source (a note added at the copy, not output of the run): the text above is copied unchanged from the buri-run job log ferrobase-2d-3-20261221-232330-60717.log of brokkr (/srv/ferrobase/jobs/ on brokkr; the local copy in .superpowers/sdd/2026-12-18-sync-2d-3-yjs/linux-logs/ is not in git).
