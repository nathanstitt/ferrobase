## S3 part `octo-round-2`

- Started: 2026-12-22T09:17:42Z
- Commit: 113375df5b7c8d1c7ddc7e78ae07f86f54590515
- Command (the binary and its arguments): `spike/target/release/yjs-2d3 s3 octo --round 2`
- Host: brokkr
- CPU: Intel(R) Xeon(R) CPU E5-2680 v4 @ 2.40GHz (24 cores)
- Memory: 81 GiB
- OS: Linux 6.12.121+deb13-amd64
- File system of the databases: /dev/sda7 ext4 rw,relatime
- Disks: sda 1 QEMU HARDDISK  400G; sr0 1 QEMU DVD-ROM   755M
- Load at the start: 03:17:42 up 12 days,  4:38,  5 users,  load average: 1.43, 1.31, 3.95

State: 50000 cells of 320 characters, 17001915 bytes (16.21 MiB); import update 4919883 bytes (4.69 MiB); twin 4933628 bytes. Made in 420.7 ms.

Latency from the arrival at the queue (the call of `Room::send`) to the commit return; "tick max" is from the scheduled tick (it also holds the late wake-up of the thread); "commit" is the time of each writer transaction.

| run | appends measured | p50 | p99 | max | tick max | commit p50 / p99 / max | sent | errors | writer transactions / batches / largest | over 50 ms | room load | machine load |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| baseline-2 | 30000 | 0.268 ms | 0.410 ms | 4.653 ms | 4.741 ms | 0.199 ms / 0.330 ms / 4.560 ms | 32500 | 0 | 32494 / 32500 / 2 | 0 | 45.6 ms | valid |
| import-2 | 30000 | 0.282 ms | 0.417 ms | 73.065 ms | 73.146 ms | 0.216 ms / 0.312 ms / 21.118 ms | 32500 | 0 | 32453 / 32502 / 10 | 0 | 44.7 ms | valid |

- baseline-2: mean typing update 200 bytes
- import-2: lock wait 0.0 ms, state read (encode) 29.8 ms (17004065 bytes), 5 MB apply 19.0 ms, lock held 48.9 ms, commit after the lock 21.2 ms, result Committed(12502); stale twin Stale(12512) in 5.1 ms
- import-2: mean typing update 200 bytes
- round 2: import max 73.065 ms <= its baseline max 4.653 ms + 70 ms
- the stricter bound: import max 73.065 ms against the smallest baseline max 4.653 ms + 70 ms

- baseline-2: Machine load (65 samples, 1 a second): load average max 1.4 (limit 12.0 = 24 cores / 2); other build processes max 0 {}; valid. Load average each second: 1.4 1.4 1.4 1.3 1.3 1.3 1.3 1.3 1.2 1.2 1.2 1.2 1.2 1.1 1.1 1.1 1.1 1.1 1.0 1.0 1.0 1.0 1.0 0.9 0.9 0.9 0.9 0.9 0.9 0.9 0.9 0.9 0.9 0.8 0.8 0.8 0.8 0.8 0.7 0.7 0.7 0.7 0.7 0.7 0.7 0.7 0.7 0.7 0.6 0.6 0.6 0.6 0.6 0.6 0.6 0.6 0.6 0.6 0.7 0.7 0.7 0.7 0.6 0.6 0.6
- import-2: Machine load (65 samples, 1 a second): load average max 0.6 (limit 12.0 = 24 cores / 2); other build processes max 0 {}; valid. Load average each second: 0.6 0.6 0.6 0.6 0.6 0.6 0.6 0.6 0.5 0.5 0.5 0.5 0.5 0.5 0.5 0.5 0.5 0.5 0.5 0.5 0.5 0.5 0.5 0.4 0.4 0.4 0.4 0.4 0.4 0.4 0.4 0.4 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2

Checks: none failed

Wall time 132 s.

S3RUN	linux	octo	2	4653	73065	30000	30000	1	0
VERDICT	S3 rounds 2: import max vs baseline max + 70 ms (linux)	octo	pass: max 73.065 ms <= baseline max 4.653 ms + 70 ms
VERDICT	S3 stale expectSeq refused atomically (a result check, not timed) (linux)	octo	pass (1 of 1)

- Load at the end: 03:19:53 up 12 days,  4:40,  5 users,  load average: 0.21, 0.87, 3.44
- Source (a note added at the copy, not output of the run): the text above is copied unchanged from the brokkr.sh log 4c-s3-octo-2.log of Task 4c (commit 113375df, patched engines; the local copy in .superpowers/sdd/2026-12-18-sync-2d-3-yjs/linux-logs/ is not in git).
