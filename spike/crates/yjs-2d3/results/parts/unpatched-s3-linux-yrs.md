## S3 part `yrs`

- Started: 2026-12-22T05:00:45Z
- Commit: 11de84185d419ef280e9dd3b619e85fdd84ddd62
- Command (the binary and its arguments): `spike/target/release/yjs-2d3 s3 yrs`
- Host: brokkr
- CPU: Intel(R) Xeon(R) CPU E5-2680 v4 @ 2.40GHz (24 cores)
- Memory: 81 GiB
- OS: Linux 6.12.121+deb13-amd64
- File system of the databases: /dev/sda7 ext4 rw,relatime
- Disks: sda 1 QEMU HARDDISK  400G; sr0 1 QEMU DVD-ROM   755M
- Load at the start: 23:00:45 up 12 days, 21 min,  4 users,  load average: 0.02, 4.48, 7.28

State: 50000 cells of 320 characters, 17001915 bytes (16.21 MiB); import update 4919883 bytes (4.69 MiB); twin 4933628 bytes. Made in 453.8 ms.

Latency from the arrival at the queue (the call of `Room::send`) to the commit return; "tick max" is from the scheduled tick (it also holds the late wake-up of the thread); "commit" is the time of each writer transaction.

| run | appends measured | p50 | p99 | max | tick max | commit p50 / p99 / max | sent | errors | writer transactions / batches / largest | over 50 ms | room load | machine load |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| baseline-1 | 30000 | 0.255 ms | 0.423 ms | 4.146 ms | 4.241 ms | 0.188 ms / 0.336 ms / 4.066 ms | 32500 | 0 | 32496 / 32500 / 2 | 0 | 73.9 ms | valid |
| import-1 | 30000 | 0.281 ms | 0.464 ms | 77.593 ms | 77.672 ms | 0.209 ms / 0.324 ms / 26.950 ms | 32500 | 0 | 32433 / 32502 / 10 | 0 | 71.0 ms | valid |
| baseline-2 | 30000 | 0.265 ms | 0.455 ms | 4.720 ms | 4.792 ms | 0.189 ms / 0.363 ms / 4.655 ms | 32500 | 0 | 32489 / 32500 / 2 | 0 | 67.7 ms | valid |
| import-2 | 30000 | 0.278 ms | 0.474 ms | 64.699 ms | 64.799 ms | 0.208 ms / 0.361 ms / 23.006 ms | 32500 | 0 | 32456 / 32502 / 10 | 0 | 68.8 ms | valid |
| baseline-3 | 30000 | 0.260 ms | 0.440 ms | 4.745 ms | 4.830 ms | 0.181 ms / 0.346 ms / 4.649 ms | 32500 | 0 | 32490 / 32500 / 2 | 0 | 67.2 ms | valid |
| import-3 | 30000 | 0.260 ms | 0.481 ms | 62.636 ms | 62.710 ms | 0.191 ms / 0.351 ms / 20.616 ms | 32500 | 0 | 32457 / 32502 / 10 | 0 | 67.3 ms | valid |

- baseline-1: mean typing update 200 bytes
- import-1: lock wait 0.0 ms, state read (encode) 25.7 ms (17004065 bytes), 5 MB apply 21.6 ms, lock held 47.4 ms, commit after the lock 27.0 ms, result Committed(12502); stale twin Stale(12512) in 5.3 ms
- import-1: mean typing update 200 bytes
- baseline-2: mean typing update 200 bytes
- import-2: lock wait 0.0 ms, state read (encode) 17.0 ms (17004065 bytes), 5 MB apply 21.4 ms, lock held 38.4 ms, commit after the lock 23.1 ms, result Committed(12502); stale twin Stale(12512) in 5.3 ms
- import-2: mean typing update 200 bytes
- baseline-3: mean typing update 200 bytes
- import-3: lock wait 0.0 ms, state read (encode) 16.7 ms (17004065 bytes), 5 MB apply 22.2 ms, lock held 39.0 ms, commit after the lock 20.7 ms, result Committed(12502); stale twin Stale(12512) in 5.2 ms
- import-3: mean typing update 200 bytes
- round 1: import max 77.593 ms > its baseline max 4.146 ms + 70 ms
- round 2: import max 64.699 ms <= its baseline max 4.720 ms + 70 ms
- round 3: import max 62.636 ms <= its baseline max 4.745 ms + 70 ms
- the stricter bound: import max 77.593 ms against the smallest baseline max 4.146 ms + 70 ms

- baseline-1: Machine load (65 samples, 1 a second): load average max 0.1 (limit 12.0 = 24 cores / 2); other build processes max 0 {}; valid. Load average each second: 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0
- import-1: Machine load (65 samples, 1 a second): load average max 0.1 (limit 12.0 = 24 cores / 2); other build processes max 0 {}; valid. Load average each second: 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1
- baseline-2: Machine load (65 samples, 1 a second): load average max 0.1 (limit 12.0 = 24 cores / 2); other build processes max 0 {}; valid. Load average each second: 0.1 0.1 0.1 0.1 0.1 0.1 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1
- import-2: Machine load (65 samples, 1 a second): load average max 0.1 (limit 12.0 = 24 cores / 2); other build processes max 0 {}; valid. Load average each second: 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1
- baseline-3: Machine load (65 samples, 1 a second): load average max 0.3 (limit 12.0 = 24 cores / 2); other build processes max 0 {}; valid. Load average each second: 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.2
- import-3: Machine load (65 samples, 1 a second): load average max 1.1 (limit 12.0 = 24 cores / 2); other build processes max 0 {}; valid. Load average each second: 0.2 0.2 0.2 0.2 0.3 0.3 0.3 0.3 0.3 0.4 0.4 0.4 0.4 0.4 0.6 0.6 0.6 0.6 0.6 0.6 0.6 0.6 0.6 0.6 0.7 0.7 0.7 0.7 0.7 0.7 0.7 0.7 0.7 0.7 0.8 0.8 0.8 0.8 0.8 0.9 0.9 0.9 0.9 0.9 0.9 0.9 0.9 0.9 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.1 1.1

Checks: none failed

Wall time 395 s.

VERDICT	S3 largest append latency, import runs vs baseline + 70 ms (linux)	yrs	FAIL: max 77.593 ms > baseline max 4.745 ms + 70 ms
VERDICT	S3 stale expectSeq refused atomically (a result check, not timed) (linux)	yrs	pass (3 of 3)

- Load at the end: 23:07:20 up 12 days, 27 min,  3 users,  load average: 1.05, 1.56, 4.88
- Source (a note added at the copy, not output of the run): the text above is copied unchanged from the buri-run job log ferrobase-2d-3-20261221-230044-83135.log of brokkr (/srv/ferrobase/jobs/ on brokkr; the local copy in .superpowers/sdd/2026-12-18-sync-2d-3-yjs/linux-logs/ is not in git).
