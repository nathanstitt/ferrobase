## S4 part `yrs-runs-1`

- Started: 2026-12-22T05:14:16Z
- Commit: 11de84185d419ef280e9dd3b619e85fdd84ddd62
- Command (the binary and its arguments): `spike/target/release/yjs-2d3 s4 yrs --run 1`
- Host: brokkr
- CPU: Intel(R) Xeon(R) CPU E5-2680 v4 @ 2.40GHz (24 cores)
- Memory: 81 GiB
- OS: Linux 6.12.121+deb13-amd64
- File system of the databases: /dev/sda7 ext4 rw,relatime
- Disks: sda 1 QEMU HARDDISK  400G; sr0 1 QEMU DVD-ROM   755M
- Load at the start: 23:14:16 up 12 days, 34 min,  3 users,  load average: 0.00, 0.42, 3.13

100 rooms typing (20ms per batch per room), rows each 5ms, search rows each 20ms, 17 MB room 17001915 bytes, 10s warm-up, 120s measured. Latency from the arrival at the queue to the commit return.

#### run 1

- Appends, from the arrival at the queue: count 600000, p50 0.216 ms, p99 8.533 ms, p99.9 10.609 ms, max 330.688 ms, mean 1.039 ms (sent 650000, mean update 200 bytes)
- Appends, from the scheduled tick (also the late wake-up of the thread): count 600000, p50 0.293 ms, p99 8.824 ms, p99.9 235.979 ms, max 330.756 ms, mean 1.634 ms
- Writer append transaction (commit) time: count 523726, p50 0.149 ms, p99 0.745 ms, p99.9 7.610 ms, max 16.239 ms, mean 0.203 ms
- Machine load (129 samples, 1 a second): load average max 1.1 (limit 12.0 = 24 cores / 2); other build processes max 0 {}; valid. Load average each second: 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.1 0.1 0.1 0.1 0.1 0.3 0.3 0.3 0.3 0.3 0.5 0.5 0.5 0.5 0.5 0.4 0.4 0.4 0.4 0.4 0.5 0.5 0.5 0.5 0.5 0.6 0.6 0.6 0.6 0.6 0.5 0.5 0.5 0.5 0.5 0.7 0.7 0.7 0.7 0.7 0.6 0.6 0.6 0.6 0.6 0.6 0.6 0.6 0.6 0.6 0.7 0.7 0.7 0.7 0.8 0.8 0.8 0.8 0.8 0.9 0.9 0.9 0.9 0.9 0.9 0.9 0.9 0.9 0.9 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.1 1.1 1.1 1.1 1.1 1.0 1.0 1.0 1.0 1.0 0.9 0.9 0.9 0.9 0.9 0.9 0.9 0.9 0.9 0.9 1.0 1.0 1.0 1.0 1.0 0.9 0.9 0.9 0.9 0.9 1.1 1.1 1.1 1.1 1.0 1.0 1.0 1.0
- Yjs writer: 523726 transactions, 650020 batches, largest transaction 100 batches, failed transactions 0; longest append transaction 16.2 ms, transactions over 50 ms 0
- Row writes (`Database::write`, plain collection, row about 301 bytes): sent 26000; count 24000, p50 0.286 ms, p99 7.514 ms, p99.9 8.876 ms, max 297.064 ms, mean 0.851 ms
- Search writes (collection with a search index, row about 1033 bytes): sent 6500; count 6000, p50 0.564 ms, p99 7.923 ms, p99.9 10.480 ms, max 287.665 ms, mean 1.227 ms
- Compaction of the 17 MB room: state 17002120 bytes; encode 26.3 ms; commit 298.9 ms; pruned 20 rows; log rows after 0
- WAL largest 17.81 MiB ; each second (MiB): 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8 17.8
- Resident memory, database open, 0 rooms: 31.22 MiB
- Resident memory, 100 rooms, empty documents: 31.38 MiB
- Resident memory, 100 rooms + the 17 MB room: 68.20 MiB
- Resident memory, 100 rooms after the load: 111.30 MiB
- PRAGMA synchronous at the open: 1
- PRAGMA synchronous after the load: 1

VERDICT	S4 p99 / max append latency per run (linux)	yrs	run 1: 8.533 ms / 330.688 ms (commit p99 0.745 ms)
VERDICT	S4 worst p99 <= 100 ms and WAL < 256 MiB (linux)	yrs	pass: worst p99 8.533 ms <= 100 ms; WAL max 17.81 MiB < 256 MiB

- Load at the end: 23:16:29 up 12 days, 36 min,  3 users,  load average: 1.02, 0.70, 2.86
- Source (a note added at the copy, not output of the run): the text above is copied unchanged from the buri-run job log ferrobase-2d-3-20261221-231415-39979.log of brokkr (/srv/ferrobase/jobs/ on brokkr; the local copy in .superpowers/sdd/2026-12-18-sync-2d-3-yjs/linux-logs/ is not in git).
