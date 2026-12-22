## S4 part `octo-runs-3`

- Started: 2026-12-22T05:25:47Z
- Commit: 11de84185d419ef280e9dd3b619e85fdd84ddd62
- Command (the binary and its arguments): `spike/target/release/yjs-2d3 s4 octo --run 3`
- Host: brokkr
- CPU: Intel(R) Xeon(R) CPU E5-2680 v4 @ 2.40GHz (24 cores)
- Memory: 81 GiB
- OS: Linux 6.12.121+deb13-amd64
- File system of the databases: /dev/sda7 ext4 rw,relatime
- Disks: sda 1 QEMU HARDDISK  400G; sr0 1 QEMU DVD-ROM   755M
- Load at the start: 23:25:47 up 12 days, 46 min,  3 users,  load average: 1.05, 1.01, 2.04

100 rooms typing (20ms per batch per room), rows each 5ms, search rows each 20ms, 17 MB room 17001915 bytes, 10s warm-up, 120s measured. Latency from the arrival at the queue to the commit return.

#### run 3

- Appends, from the arrival at the queue: count 600000, p50 0.203 ms, p99 7.912 ms, p99.9 9.494 ms, max 149.262 ms, mean 0.902 ms (sent 650000, mean update 200 bytes)
- Appends, from the scheduled tick (also the late wake-up of the thread): count 600000, p50 0.281 ms, p99 8.062 ms, p99.9 55.855 ms, max 149.329 ms, mean 1.066 ms
- Writer append transaction (commit) time: count 536375, p50 0.143 ms, p99 0.727 ms, p99.9 7.142 ms, max 12.686 ms, mean 0.193 ms
- Machine load (129 samples, 1 a second): load average max 1.1 (limit 12.0 = 24 cores / 2); other build processes max 0 {}; valid. Load average each second: 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1
- Yjs writer: 536375 transactions, 650020 batches, largest transaction 100 batches, failed transactions 0; longest append transaction 12.7 ms, transactions over 50 ms 0
- Row writes (`Database::write`, plain collection, row about 301 bytes): sent 26000; count 24000, p50 0.277 ms, p99 7.001 ms, p99.9 8.169 ms, max 116.042 ms, mean 0.783 ms
- Search writes (collection with a search index, row about 1033 bytes): sent 6500; count 6000, p50 0.545 ms, p99 7.418 ms, p99.9 9.153 ms, max 106.477 ms, mean 1.078 ms
- Compaction of the 17 MB room: state 17002120 bytes; encode 24.7 ms; commit 119.8 ms; pruned 20 rows; log rows after 0
- WAL largest 18.07 MiB ; each second (MiB): 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 18.1 18.1 18.1 18.1 18.1 18.1 18.1 18.1 18.1 18.1 18.1 18.1 18.1 18.1 18.1 18.1 18.1 18.1 18.1 18.1 18.1 18.1 18.1 18.1 18.1 18.1 18.1 18.1 18.1 18.1 18.1 18.1 18.1 18.1 18.1 18.1 18.1 18.1 18.1 18.1 18.1 18.1 18.1 18.1 18.1 18.1 18.1 18.1 18.1 18.1 18.1 18.1 18.1 18.1 18.1 18.1 18.1 18.1 18.1 18.1
- Resident memory, database open, 0 rooms: 31.20 MiB
- Resident memory, 100 rooms, empty documents: 31.47 MiB
- Resident memory, 100 rooms + the 17 MB room: 67.70 MiB
- Resident memory, 100 rooms after the load: 164.02 MiB
- PRAGMA synchronous at the open: 1
- PRAGMA synchronous after the load: 1

VERDICT	S4 p99 / max append latency per run (linux)	octo	run 3: 7.912 ms / 149.262 ms (commit p99 0.727 ms)
VERDICT	S4 worst p99 <= 100 ms and WAL < 256 MiB (linux)	octo	pass: worst p99 7.912 ms <= 100 ms; WAL max 18.07 MiB < 256 MiB

- Load at the end: 23:28:00 up 12 days, 48 min,  3 users,  load average: 1.08, 1.03, 1.91
- Source (a note added at the copy, not output of the run): the text above is copied unchanged from the buri-run job log ferrobase-2d-3-20261221-232546-65534.log of brokkr (/srv/ferrobase/jobs/ on brokkr; the local copy in .superpowers/sdd/2026-12-18-sync-2d-3-yjs/linux-logs/ is not in git).
