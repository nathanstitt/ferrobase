## S3 part `yrs-round-3`

- Started: 2026-12-22T09:20:15Z
- Commit: 113375df5b7c8d1c7ddc7e78ae07f86f54590515
- Command (the binary and its arguments): `spike/target/release/yjs-2d3 s3 yrs --round 3`
- Host: brokkr
- CPU: Intel(R) Xeon(R) CPU E5-2680 v4 @ 2.40GHz (24 cores)
- Memory: 81 GiB
- OS: Linux 6.12.121+deb13-amd64
- File system of the databases: /dev/sda7 ext4 rw,relatime
- Disks: sda 1 QEMU HARDDISK  400G; sr0 1 QEMU DVD-ROM   755M
- Load at the start: 03:20:16 up 12 days,  4:40,  5 users,  load average: 2.79, 1.46, 3.57

State: 50000 cells of 320 characters, 17001915 bytes (16.21 MiB); import update 4919883 bytes (4.69 MiB); twin 4933628 bytes. Made in 438.5 ms.

Latency from the arrival at the queue (the call of `Room::send`) to the commit return; "tick max" is from the scheduled tick (it also holds the late wake-up of the thread); "commit" is the time of each writer transaction.

| run | appends measured | p50 | p99 | max | tick max | commit p50 / p99 / max | sent | errors | writer transactions / batches / largest | over 50 ms | room load | machine load |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| baseline-3 | 30000 | 0.279 ms | 0.478 ms | 31.150 ms | 31.237 ms | 0.212 ms / 0.371 ms / 31.081 ms | 32500 | 0 | 32476 / 32500 / 9 | 0 | 73.4 ms | valid |
| import-3 | 30000 | 0.260 ms | 0.751 ms | 81.962 ms | 82.041 ms | 0.180 ms / 0.371 ms / 26.523 ms | 32500 | 0 | 32420 / 32502 / 10 | 0 | 69.0 ms | valid |

- baseline-3: mean typing update 200 bytes
- import-3: lock wait 0.0 ms, state read (encode) 29.5 ms (17004065 bytes), 5 MB apply 21.9 ms, lock held 51.5 ms, commit after the lock 26.6 ms, result Committed(12502); stale twin Stale(12512) in 6.0 ms
- import-3: mean typing update 200 bytes
- round 3: import max 81.962 ms <= its baseline max 31.150 ms + 70 ms
- the stricter bound: import max 81.962 ms against the smallest baseline max 31.150 ms + 70 ms

- baseline-3: Machine load (65 samples, 1 a second): load average max 2.8 (limit 12.0 = 24 cores / 2); other build processes max 0 {}; valid. Load average each second: 2.8 2.8 2.8 2.8 2.8 2.6 2.6 2.6 2.6 2.6 2.5 2.5 2.5 2.5 2.5 2.4 2.4 2.4 2.4 2.3 2.3 2.3 2.3 2.3 2.2 2.2 2.2 2.2 2.2 2.1 2.1 2.1 2.1 2.1 2.0 2.0 2.0 2.0 2.0 1.9 1.9 1.9 1.9 1.9 1.8 1.8 1.8 1.8 1.8 1.8 1.8 1.8 1.8 1.8 1.7 1.7 1.7 1.7 1.7 1.7 1.7 1.7 1.7 1.7 1.6
- import-3: Machine load (65 samples, 1 a second): load average max 1.6 (limit 12.0 = 24 cores / 2); other build processes max 0 {}; valid. Load average each second: 1.6 1.6 1.6 1.6 1.5 1.5 1.5 1.5 1.5 1.4 1.4 1.4 1.4 1.4 1.2 1.2 1.2 1.2 1.2 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 0.9 0.9 0.9 0.9 0.9 0.8 0.8 0.8 0.8 0.8 0.8 0.8 0.8 0.8 0.8 0.8 0.8 0.8 0.8 0.7 0.7 0.7 0.7 0.7 0.6 0.6

Checks: none failed

Wall time 132 s.

S3RUN	linux	yrs	3	31150	81962	30000	30000	1	0
VERDICT	S3 rounds 3: import max vs baseline max + 70 ms (linux)	yrs	pass: max 81.962 ms <= baseline max 31.150 ms + 70 ms
VERDICT	S3 stale expectSeq refused atomically (a result check, not timed) (linux)	yrs	pass (1 of 1)

- Load at the end: 03:22:28 up 12 days,  4:42,  5 users,  load average: 0.64, 1.13, 3.17
- Source (a note added at the copy, not output of the run): the text above is copied unchanged from the brokkr.sh log 4c-s3-yrs-3.log of Task 4c (commit 113375df, patched engines; the local copy in .superpowers/sdd/2026-12-18-sync-2d-3-yjs/linux-logs/ is not in git).
