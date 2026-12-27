## S3 part `yrs-round-1`

- Started: 2026-12-22T09:08:04Z
- Commit: 113375df5b7c8d1c7ddc7e78ae07f86f54590515
- Command (the binary and its arguments): `spike/target/release/yjs-2d3 s3 yrs --round 1`
- Host: brokkr
- CPU: Intel(R) Xeon(R) CPU E5-2680 v4 @ 2.40GHz (24 cores)
- Memory: 81 GiB
- OS: Linux 6.12.121+deb13-amd64
- File system of the databases: /dev/sda7 ext4 rw,relatime
- Disks: sda 1 QEMU HARDDISK  400G; sr0 1 QEMU DVD-ROM   755M
- Load at the start: 03:08:04 up 12 days,  4:28,  5 users,  load average: 3.37, 3.01, 6.57

State: 50000 cells of 320 characters, 17001915 bytes (16.21 MiB); import update 4919883 bytes (4.69 MiB); twin 4933628 bytes. Made in 405.9 ms.

Latency from the arrival at the queue (the call of `Room::send`) to the commit return; "tick max" is from the scheduled tick (it also holds the late wake-up of the thread); "commit" is the time of each writer transaction.

| run | appends measured | p50 | p99 | max | tick max | commit p50 / p99 / max | sent | errors | writer transactions / batches / largest | over 50 ms | room load | machine load |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| baseline-1 | 30000 | 0.284 ms | 0.445 ms | 3.987 ms | 4.064 ms | 0.205 ms / 0.356 ms / 3.914 ms | 32500 | 0 | 32500 / 32500 / 1 | 0 | 77.4 ms | valid |
| import-1 | 30000 | 0.278 ms | 0.556 ms | 72.385 ms | 72.455 ms | 0.201 ms / 0.354 ms / 22.944 ms | 32500 | 0 | 32442 / 32502 / 10 | 0 | 63.7 ms | valid |

- baseline-1: mean typing update 200 bytes
- import-1: lock wait 0.0 ms, state read (encode) 25.3 ms (17004065 bytes), 5 MB apply 20.7 ms, lock held 46.0 ms, commit after the lock 23.0 ms, result Committed(12502); stale twin Stale(12512) in 5.6 ms
- import-1: mean typing update 200 bytes
- round 1: import max 72.385 ms <= its baseline max 3.987 ms + 70 ms
- the stricter bound: import max 72.385 ms against the smallest baseline max 3.987 ms + 70 ms

- baseline-1: Machine load (65 samples, 1 a second): load average max 3.4 (limit 12.0 = 24 cores / 2); other build processes max 0 {}; valid. Load average each second: 3.4 3.1 3.1 3.1 3.1 3.1 2.9 2.9 2.9 2.9 2.9 2.6 2.6 2.6 2.6 2.6 2.4 2.4 2.4 2.4 2.4 2.2 2.2 2.2 2.2 2.2 2.0 2.0 2.0 2.0 2.0 1.9 1.9 1.9 1.9 1.9 1.7 1.7 1.7 1.7 1.6 1.6 1.6 1.6 1.6 1.5 1.5 1.5 1.5 1.5 1.3 1.3 1.3 1.3 1.3 1.2 1.2 1.2 1.2 1.2 1.1 1.1 1.1 1.1 1.1
- import-1: Machine load (65 samples, 1 a second): load average max 1.1 (limit 12.0 = 24 cores / 2); other build processes max 0 {}; valid. Load average each second: 1.1 1.1 1.1 1.1 1.1 1.1 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 0.9 0.9 0.9 0.9 0.9 0.8 0.8 0.8 0.8 0.8 0.8 0.8 0.8 0.8 0.8 0.7 0.7 0.7 0.7 0.7 0.6 0.6 0.6 0.6 0.6 0.6 0.6 0.6 0.6 0.6 0.5 0.5 0.5 0.5 0.5 0.5 0.5 0.5 0.5 0.5 0.5 0.5 0.5 0.5 0.5 0.4 0.4 0.4 0.4 0.4

Checks: none failed

Wall time 132 s.

S3RUN	linux	yrs	1	3987	72385	30000	30000	1	0
VERDICT	S3 rounds 1: import max vs baseline max + 70 ms (linux)	yrs	pass: max 72.385 ms <= baseline max 3.987 ms + 70 ms
VERDICT	S3 stale expectSeq refused atomically (a result check, not timed) (linux)	yrs	pass (1 of 1)

- Load at the end: 03:10:16 up 12 days,  4:30,  5 users,  load average: 0.38, 1.92, 5.68
- Source (a note added at the copy, not output of the run): the text above is copied unchanged from the brokkr.sh log 4c-s3-yrs-1.log of Task 4c (commit 113375df, patched engines; the local copy in .superpowers/sdd/2026-12-18-sync-2d-3-yjs/linux-logs/ is not in git).
