## S3 slices part `octo-prod-round-3`

- Started: 2026-12-22T12:52:57Z
- Commit: 899ab882acd4ecc546f7350e9bed038b67425e44
- Command (the binary and its arguments): `spike/target/release/yjs-2d3 s3-slices octo-prod --round 3`
- Host: brokkr
- CPU: Intel(R) Xeon(R) CPU E5-2680 v4 @ 2.40GHz (24 cores)
- Memory: 81 GiB
- OS: Linux 6.12.121+deb13-amd64
- File system of the databases: /dev/sda7 ext4 rw,relatime
- Disks: sda 1 QEMU HARDDISK  400G; sr0 1 QEMU DVD-ROM   755M
- Load at the start: 06:52:57 up 12 days,  8:13,  4 users,  load average: 0.18, 1.80, 4.97

Engine octo-prod (the production `ReadLimits`). State: 17001915 bytes (16.21 MiB); import 15000 cells, as one update 4919883 bytes (4.69 MiB); twin 4933628 bytes.
- arm control: 1 slices, largest 4919883 bytes, smallest 4919883 bytes, total 4919883 bytes
- arm 1mib: 6 slices, largest 943669 bytes, smallest 201733 bytes, total 4919948 bytes
- arm 256kib: 21 slices, largest 235845 bytes, smallest 203373 bytes, total 4920143 bytes
Made in 624.3 ms.

A sliced import is no longer one atomic append: an import that fails after its first slice leaves the slices before the failure in the document.

Latency from the arrival at the queue (the call of `Room::send`) to the commit return; "tick max" is from the scheduled tick; "commit" is the time of each writer transaction.

| run | appends measured | p50 | p99 | max | tick max | commit p50 / p99 / max | sent | errors | writer transactions / batches / largest | over 50 ms | machine load |
|---|---|---|---|---|---|---|---|---|---|---|---|
| baseline-3 | 30000 | 0.256 ms | 0.412 ms | 4.213 ms | 4.298 ms | 0.188 ms / 0.333 ms / 4.149 ms | 32500 | 0 | 32497 / 32500 / 2 | 0 | valid |
| 256kib-3 | 30000 | 0.276 ms | 0.461 ms | 22.130 ms | 22.205 ms | 0.211 ms / 0.369 ms / 10.178 ms | 32500 | 0 | 32503 / 32522 / 10 | 0 | valid |
| control-3 | 30000 | 0.291 ms | 0.489 ms | 53.631 ms | 53.705 ms | 0.225 ms / 0.397 ms / 22.565 ms | 32500 | 0 | 32464 / 32502 / 10 | 0 | valid |
| 1mib-3 | 30000 | 0.245 ms | 0.484 ms | 22.235 ms | 22.309 ms | 0.174 ms / 0.341 ms / 13.183 ms | 32500 | 0 | 32452 / 32507 / 8 | 0 | valid |

- round 3: arm order 256kib, control, 1mib (after baseline-3); slice-1 state read (encode) under the lock: 256kib 21.7 ms, control 8.9 ms, 1mib 6.6 ms
- 256kib-3: slices 21 (largest 235845 bytes); slice 1: lock wait 0.1 ms, state read (encode) 21.7 ms (17004065 bytes), apply 1.0 ms; largest lock held 22.792 ms; largest apply 1.030 ms; largest lock wait 0.058 ms; largest commit of one slice 10.213 ms; total import time (first arrival to last commit) 65.7 ms; results all committed; stale twin Stale(12554) in 0.1 ms
- control-3: slices 1 (largest 4919883 bytes); slice 1: lock wait 0.0 ms, state read (encode) 8.9 ms (17004065 bytes), apply 19.1 ms; largest lock held 28.017 ms; largest apply 19.125 ms; largest lock wait 0.000 ms; largest commit of one slice 22.615 ms; total import time (first arrival to last commit) 50.6 ms; results all committed; stale twin Stale(12512) in 5.1 ms
- 1mib-3: slices 6 (largest 943669 bytes); slice 1: lock wait 0.0 ms, state read (encode) 6.6 ms (17004065 bytes), apply 4.2 ms; largest lock held 10.811 ms; largest apply 4.155 ms; largest lock wait 0.006 ms; largest commit of one slice 19.255 ms; total import time (first arrival to last commit) 55.9 ms; results all committed; stale twin Stale(12534) in 0.4 ms
- round 3, arm 256kib: import max 22.130 ms <= its baseline max 4.213 ms + 70 ms
- round 3, arm control: import max 53.631 ms <= its baseline max 4.213 ms + 70 ms
- round 3, arm 1mib: import max 22.235 ms <= its baseline max 4.213 ms + 70 ms

- baseline-3: Machine load (65 samples, 1 a second): load average max 0.2 (limit 12.0 = 24 cores / 2); other build processes max 0 {}; valid. Load average each second: 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1
- 256kib-3: Machine load (65 samples, 1 a second): load average max 0.1 (limit 12.0 = 24 cores / 2); other build processes max 0 {}; valid. Load average each second: 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0
- control-3: Machine load (65 samples, 1 a second): load average max 0.6 (limit 12.0 = 24 cores / 2); other build processes max 0 {}; valid. Load average each second: 0.0 0.0 0.1 0.1 0.1 0.1 0.1 0.2 0.2 0.2 0.2 0.2 0.3 0.3 0.3 0.3 0.4 0.4 0.4 0.4 0.4 0.4 0.4 0.4 0.4 0.4 0.5 0.5 0.5 0.5 0.5 0.5 0.5 0.5 0.5 0.5 0.6 0.6 0.6 0.6 0.6 0.6 0.6 0.6 0.6 0.6 0.5 0.5 0.5 0.5 0.5 0.6 0.6 0.6 0.6 0.6 0.6 0.6 0.6 0.6 0.6 0.6 0.6 0.6 0.6
- 1mib-3: Machine load (65 samples, 1 a second): load average max 0.6 (limit 12.0 = 24 cores / 2); other build processes max 0 {}; valid. Load average each second: 0.6 0.6 0.6 0.6 0.6 0.6 0.5 0.5 0.5 0.5 0.5 0.5 0.5 0.5 0.5 0.5 0.5 0.5 0.5 0.5 0.5 0.4 0.4 0.4 0.4 0.4 0.4 0.4 0.4 0.4 0.4 0.4 0.4 0.4 0.4 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2

Checks: none failed

Wall time 263 s.

S3SLICESRUN	linux	octo-prod	256kib	3	4213	22130	30000	30000	21	22792	10213	65731	21732	1	0	0
S3SLICESRUN	linux	octo-prod	control	3	4213	53631	30000	30000	1	28017	22615	50637	8861	1	0	0
S3SLICESRUN	linux	octo-prod	1mib	3	4213	22235	30000	30000	6	10811	19255	55898	6618	1	0	0
VERDICT	S3 slices, arm 256kib, round 3: import max vs its baseline max + 70 ms (linux)	octo-prod	pass: import max 22.130 ms, baseline max 4.213 ms + 70 ms
VERDICT	S3 slices, arm control, round 3: import max vs its baseline max + 70 ms (linux)	octo-prod	pass: import max 53.631 ms, baseline max 4.213 ms + 70 ms
VERDICT	S3 slices, arm 1mib, round 3: import max vs its baseline max + 70 ms (linux)	octo-prod	pass: import max 22.235 ms, baseline max 4.213 ms + 70 ms

- Load at the end: 06:57:21 up 12 days,  8:17,  3 users,  load average: 0.28, 0.90, 3.79
