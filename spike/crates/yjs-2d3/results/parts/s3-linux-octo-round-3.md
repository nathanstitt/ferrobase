## S3 part `octo-round-3`

- Started: 2026-12-22T09:24:28Z
- Commit: 113375df5b7c8d1c7ddc7e78ae07f86f54590515
- Command (the binary and its arguments): `spike/target/release/yjs-2d3 s3 octo --round 3`
- Host: brokkr
- CPU: Intel(R) Xeon(R) CPU E5-2680 v4 @ 2.40GHz (24 cores)
- Memory: 81 GiB
- OS: Linux 6.12.121+deb13-amd64
- File system of the databases: /dev/sda7 ext4 rw,relatime
- Disks: sda 1 QEMU HARDDISK  400G; sr0 1 QEMU DVD-ROM   755M
- Load at the start: 03:24:28 up 12 days,  4:44,  5 users,  load average: 0.69, 0.89, 2.83

State: 50000 cells of 320 characters, 17001915 bytes (16.21 MiB); import update 4919883 bytes (4.69 MiB); twin 4933628 bytes. Made in 395.8 ms.

Latency from the arrival at the queue (the call of `Room::send`) to the commit return; "tick max" is from the scheduled tick (it also holds the late wake-up of the thread); "commit" is the time of each writer transaction.

| run | appends measured | p50 | p99 | max | tick max | commit p50 / p99 / max | sent | errors | writer transactions / batches / largest | over 50 ms | room load | machine load |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| baseline-3 | 30000 | 0.259 ms | 0.409 ms | 5.031 ms | 5.209 ms | 0.189 ms / 0.318 ms / 4.620 ms | 32500 | 0 | 32497 / 32500 / 2 | 0 | 48.2 ms | valid |
| import-3 | 30000 | 0.257 ms | 0.392 ms | 74.029 ms | 74.115 ms | 0.193 ms / 0.310 ms / 21.357 ms | 32500 | 0 | 32449 / 32502 / 10 | 0 | 45.4 ms | valid |

- baseline-3: mean typing update 200 bytes
- import-3: lock wait 0.0 ms, state read (encode) 30.1 ms (17004065 bytes), 5 MB apply 19.5 ms, lock held 49.7 ms, commit after the lock 21.5 ms, result Committed(12502); stale twin Stale(12512) in 5.0 ms
- import-3: mean typing update 200 bytes
- round 3: import max 74.029 ms <= its baseline max 5.031 ms + 70 ms
- the stricter bound: import max 74.029 ms against the smallest baseline max 5.031 ms + 70 ms

- baseline-3: Machine load (65 samples, 1 a second): load average max 0.7 (limit 12.0 = 24 cores / 2); other build processes max 0 {}; valid. Load average each second: 0.7 0.7 0.6 0.6 0.6 0.6 0.6 0.6 0.6 0.6 0.6 0.6 0.5 0.5 0.5 0.5 0.5 0.5 0.5 0.5 0.5 0.5 0.5 0.5 0.5 0.5 0.5 0.4 0.4 0.4 0.4 0.4 0.4 0.4 0.4 0.4 0.4 0.4 0.4 0.4 0.4 0.4 0.4 0.4 0.4 0.4 0.4 0.4 0.4 0.4 0.4 0.4 0.4 0.4 0.4 0.4 0.4 0.4 0.4 0.4 0.4 0.3 0.3 0.3 0.3
- import-3: Machine load (65 samples, 1 a second): load average max 0.3 (limit 12.0 = 24 cores / 2); other build processes max 0 {}; valid. Load average each second: 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1

Checks: none failed

Wall time 132 s.

S3RUN	linux	octo	3	5031	74029	30000	30000	1	0
VERDICT	S3 rounds 3: import max vs baseline max + 70 ms (linux)	octo	pass: max 74.029 ms <= baseline max 5.031 ms + 70 ms
VERDICT	S3 stale expectSeq refused atomically (a result check, not timed) (linux)	octo	pass (1 of 1)

- Load at the end: 03:26:40 up 12 days,  4:47,  5 users,  load average: 0.12, 0.60, 2.46
- Source (a note added at the copy, not output of the run): the text above is copied unchanged from the brokkr.sh log 4c-s3-octo-3.log of Task 4c (commit 113375df, patched engines; the local copy in .superpowers/sdd/2026-12-18-sync-2d-3-yjs/linux-logs/ is not in git).
