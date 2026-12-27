## S3 part `octo`

- Started: 2026-12-22T05:07:32Z
- Commit: 11de84185d419ef280e9dd3b619e85fdd84ddd62
- Command (the binary and its arguments): `spike/target/release/yjs-2d3 s3 octo`
- Host: brokkr
- CPU: Intel(R) Xeon(R) CPU E5-2680 v4 @ 2.40GHz (24 cores)
- Memory: 81 GiB
- OS: Linux 6.12.121+deb13-amd64
- File system of the databases: /dev/sda7 ext4 rw,relatime
- Disks: sda 1 QEMU HARDDISK  400G; sr0 1 QEMU DVD-ROM   755M
- Load at the start: 23:07:32 up 12 days, 27 min,  3 users,  load average: 0.89, 1.51, 4.83

State: 50000 cells of 320 characters, 17001915 bytes (16.21 MiB); import update 4919883 bytes (4.69 MiB); twin 4933628 bytes. Made in 410.9 ms.

Latency from the arrival at the queue (the call of `Room::send`) to the commit return; "tick max" is from the scheduled tick (it also holds the late wake-up of the thread); "commit" is the time of each writer transaction.

| run | appends measured | p50 | p99 | max | tick max | commit p50 / p99 / max | sent | errors | writer transactions / batches / largest | over 50 ms | room load | machine load |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| baseline-1 | 30000 | 0.274 ms | 0.443 ms | 4.359 ms | 4.539 ms | 0.202 ms / 0.353 ms / 4.297 ms | 32500 | 0 | 32493 / 32500 / 2 | 0 | 48.7 ms | valid |
| import-1 | 30000 | 0.248 ms | 0.537 ms | 67.284 ms | 67.354 ms | 0.181 ms / 0.333 ms / 21.704 ms | 32500 | 0 | 32442 / 32502 / 10 | 0 | 45.4 ms | valid |
| baseline-2 | 30000 | 0.244 ms | 0.431 ms | 4.675 ms | 4.789 ms | 0.177 ms / 0.335 ms / 4.587 ms | 32500 | 0 | 32476 / 32500 / 2 | 0 | 50.1 ms | valid |
| import-2 | 30000 | 0.288 ms | 0.475 ms | 55.598 ms | 55.683 ms | 0.212 ms / 0.350 ms / 21.839 ms | 32500 | 0 | 32459 / 32502 / 10 | 0 | 47.2 ms | valid |
| baseline-3 | 30000 | 0.251 ms | 0.426 ms | 4.297 ms | 4.407 ms | 0.182 ms / 0.332 ms / 4.200 ms | 32500 | 0 | 32493 / 32500 / 2 | 0 | 48.5 ms | valid |
| import-3 | 30000 | 0.250 ms | 0.458 ms | 51.391 ms | 51.470 ms | 0.181 ms / 0.337 ms / 21.660 ms | 32500 | 0 | 32465 / 32502 / 10 | 0 | 46.5 ms | valid |

- baseline-1: mean typing update 200 bytes
- import-1: lock wait 0.0 ms, state read (encode) 23.3 ms (17004065 bytes), 5 MB apply 19.1 ms, lock held 42.4 ms, commit after the lock 21.8 ms, result Committed(12502); stale twin Stale(12512) in 5.4 ms
- import-1: mean typing update 200 bytes
- baseline-2: mean typing update 200 bytes
- import-2: lock wait 0.0 ms, state read (encode) 8.7 ms (17004065 bytes), 5 MB apply 22.0 ms, lock held 30.7 ms, commit after the lock 21.9 ms, result Committed(12502); stale twin Stale(12512) in 5.1 ms
- import-2: mean typing update 200 bytes
- baseline-3: mean typing update 200 bytes
- import-3: lock wait 0.0 ms, state read (encode) 6.9 ms (17004065 bytes), 5 MB apply 19.8 ms, lock held 26.8 ms, commit after the lock 21.7 ms, result Committed(12502); stale twin Stale(12512) in 5.0 ms
- import-3: mean typing update 200 bytes
- round 1: import max 67.284 ms <= its baseline max 4.359 ms + 70 ms
- round 2: import max 55.598 ms <= its baseline max 4.675 ms + 70 ms
- round 3: import max 51.391 ms <= its baseline max 4.297 ms + 70 ms
- the stricter bound: import max 67.284 ms against the smallest baseline max 4.297 ms + 70 ms

- baseline-1: Machine load (65 samples, 1 a second): load average max 0.9 (limit 12.0 = 24 cores / 2); other build processes max 0 {}; valid. Load average each second: 0.9 0.8 0.8 0.8 0.8 0.8 0.8 0.8 0.8 0.8 0.8 0.7 0.7 0.7 0.7 0.7 0.6 0.6 0.6 0.6 0.6 0.6 0.6 0.6 0.6 0.6 0.5 0.5 0.5 0.5 0.5 0.5 0.5 0.5 0.5 0.5 0.5 0.5 0.5 0.5 0.5 0.4 0.4 0.4 0.4 0.4 0.4 0.4 0.4 0.4 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3
- import-1: Machine load (65 samples, 1 a second): load average max 0.3 (limit 12.0 = 24 cores / 2); other build processes max 0 {}; valid. Load average each second: 0.3 0.3 0.3 0.3 0.3 0.3 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3
- baseline-2: Machine load (65 samples, 1 a second): load average max 0.4 (limit 12.0 = 24 cores / 2); other build processes max 0 {}; valid. Load average each second: 0.4 0.4 0.4 0.4 0.4 0.4 0.4 0.4 0.4 0.4 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.2 0.2 0.2 0.2 0.2 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2
- import-2: Machine load (64 samples, 1 a second): load average max 0.2 (limit 12.0 = 24 cores / 2); other build processes max 0 {}; valid. Load average each second: 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1
- baseline-3: Machine load (65 samples, 1 a second): load average max 0.1 (limit 12.0 = 24 cores / 2); other build processes max 0 {}; valid. Load average each second: 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0
- import-3: Machine load (65 samples, 1 a second): load average max 0.0 (limit 12.0 = 24 cores / 2); other build processes max 0 {}; valid. Load average each second: 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0

Checks: none failed

Wall time 394 s.

VERDICT	S3 largest append latency, import runs vs baseline + 70 ms (linux)	octo	pass: max 67.284 ms <= baseline max 4.675 ms + 70 ms
VERDICT	S3 stale expectSeq refused atomically (a result check, not timed) (linux)	octo	pass (3 of 3)

- Load at the end: 23:14:06 up 12 days, 34 min,  3 users,  load average: 0.00, 0.43, 3.16
- Source (a note added at the copy, not output of the run): the text above is copied unchanged from the buri-run job log ferrobase-2d-3-20261221-230731-9262.log of brokkr (/srv/ferrobase/jobs/ on brokkr; the local copy in .superpowers/sdd/2026-12-18-sync-2d-3-yjs/linux-logs/ is not in git).
