## S3 part `octo-round-1`

- Started: 2026-12-22T09:11:15Z
- Commit: 113375df5b7c8d1c7ddc7e78ae07f86f54590515
- Command (the binary and its arguments): `spike/target/release/yjs-2d3 s3 octo --round 1`
- Host: brokkr
- CPU: Intel(R) Xeon(R) CPU E5-2680 v4 @ 2.40GHz (24 cores)
- Memory: 81 GiB
- OS: Linux 6.12.121+deb13-amd64
- File system of the databases: /dev/sda7 ext4 rw,relatime
- Disks: sda 1 QEMU HARDDISK  400G; sr0 1 QEMU DVD-ROM   755M
- Load at the start: 03:11:15 up 12 days,  4:31,  5 users,  load average: 2.29, 2.11, 5.50

State: 50000 cells of 320 characters, 17001915 bytes (16.21 MiB); import update 4919883 bytes (4.69 MiB); twin 4933628 bytes. Made in 414.8 ms.

Latency from the arrival at the queue (the call of `Room::send`) to the commit return; "tick max" is from the scheduled tick (it also holds the late wake-up of the thread); "commit" is the time of each writer transaction.

| run | appends measured | p50 | p99 | max | tick max | commit p50 / p99 / max | sent | errors | writer transactions / batches / largest | over 50 ms | room load | machine load |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| baseline-1 | 30000 | 0.292 ms | 0.434 ms | 4.079 ms | 4.182 ms | 0.221 ms / 0.356 ms / 3.993 ms | 32500 | 0 | 32499 / 32500 / 2 | 0 | 47.4 ms | valid |
| import-1 | 30000 | 0.290 ms | 0.417 ms | 75.198 ms | 75.287 ms | 0.219 ms / 0.316 ms / 20.453 ms | 32500 | 0 | 32445 / 32502 / 10 | 0 | 44.0 ms | valid |

- baseline-1: mean typing update 200 bytes
- import-1: lock wait 0.0 ms, state read (encode) 32.4 ms (17004065 bytes), 5 MB apply 19.2 ms, lock held 51.6 ms, commit after the lock 20.5 ms, result Committed(12502); stale twin Stale(12512) in 5.0 ms
- import-1: mean typing update 200 bytes
- round 1: import max 75.198 ms > its baseline max 4.079 ms + 70 ms
- the stricter bound: import max 75.198 ms against the smallest baseline max 4.079 ms + 70 ms

- baseline-1: Machine load (65 samples, 1 a second): load average max 2.3 (limit 12.0 = 24 cores / 2); other build processes max 0 {}; valid. Load average each second: 2.3 2.3 2.3 2.3 2.3 2.1 2.1 2.1 2.1 2.1 1.9 1.9 1.9 1.9 1.8 1.8 1.8 1.8 1.8 1.6 1.6 1.6 1.6 1.6 1.6 1.6 1.6 1.6 1.6 1.5 1.5 1.5 1.5 1.5 1.3 1.3 1.3 1.3 1.3 1.2 1.2 1.2 1.2 1.2 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.1 1.0 1.0 1.0 1.0 1.0 0.9 0.9 0.9 0.9 0.9 0.8
- import-1: Machine load (65 samples, 1 a second): load average max 0.8 (limit 12.0 = 24 cores / 2); other build processes max 0 {}; valid. Load average each second: 0.8 0.8 0.8 0.8 0.8 0.8 0.8 0.8 0.8 0.7 0.7 0.7 0.7 0.7 0.6 0.6 0.6 0.6 0.6 0.6 0.6 0.6 0.6 0.6 0.5 0.5 0.5 0.5 0.5 0.5 0.5 0.5 0.5 0.5 0.5 0.5 0.5 0.5 0.5 0.4 0.4 0.4 0.4 0.4 0.4 0.4 0.4 0.4 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3

Checks: none failed

Wall time 132 s.

S3RUN	linux	octo	1	4079	75198	30000	30000	1	0
VERDICT	S3 rounds 1: import max vs baseline max + 70 ms (linux)	octo	FAIL: max 75.198 ms > baseline max 4.079 ms + 70 ms
VERDICT	S3 stale expectSeq refused atomically (a result check, not timed) (linux)	octo	pass (1 of 1)

- Load at the end: 03:13:27 up 12 days,  4:33,  5 users,  load average: 0.27, 1.37, 4.78
- Source (a note added at the copy, not output of the run): the text above is copied unchanged from the brokkr.sh log 4c-s3-octo-1.log of Task 4c (commit 113375df, patched engines; the local copy in .superpowers/sdd/2026-12-18-sync-2d-3-yjs/linux-logs/ is not in git).
