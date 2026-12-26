## S3 slices part `octo-prod-round-1`

- Started: 2026-12-22T12:44:09Z
- Commit: 899ab882acd4ecc546f7350e9bed038b67425e44
- Command (the binary and its arguments): `spike/target/release/yjs-2d3 s3-slices octo-prod --round 1`
- Host: brokkr
- CPU: Intel(R) Xeon(R) CPU E5-2680 v4 @ 2.40GHz (24 cores)
- Memory: 81 GiB
- OS: Linux 6.12.121+deb13-amd64
- File system of the databases: /dev/sda7 ext4 rw,relatime
- Disks: sda 1 QEMU HARDDISK  400G; sr0 1 QEMU DVD-ROM   755M
- Load at the start: 06:44:09 up 12 days,  8:04,  4 users,  load average: 9.35, 9.87, 8.69

Engine octo-prod (the production `ReadLimits`). State: 17001915 bytes (16.21 MiB); import 15000 cells, as one update 4919883 bytes (4.69 MiB); twin 4933628 bytes.
- arm control: 1 slices, largest 4919883 bytes, smallest 4919883 bytes, total 4919883 bytes
- arm 1mib: 6 slices, largest 943669 bytes, smallest 201733 bytes, total 4919948 bytes
- arm 256kib: 21 slices, largest 235845 bytes, smallest 203373 bytes, total 4920143 bytes
Made in 672.3 ms.

A sliced import is no longer one atomic append: an import that fails after its first slice leaves the slices before the failure in the document.

Latency from the arrival at the queue (the call of `Room::send`) to the commit return; "tick max" is from the scheduled tick; "commit" is the time of each writer transaction.

| run | appends measured | p50 | p99 | max | tick max | commit p50 / p99 / max | sent | errors | writer transactions / batches / largest | over 50 ms | machine load |
|---|---|---|---|---|---|---|---|---|---|---|---|
| baseline-1 | 30000 | 0.265 ms | 0.441 ms | 4.783 ms | 4.870 ms | 0.194 ms / 0.352 ms / 4.717 ms | 32500 | 0 | 32481 / 32500 / 2 | 0 | valid |
| control-1 | 30000 | 0.309 ms | 1.317 ms | 70.484 ms | 70.572 ms | 0.241 ms / 0.658 ms / 23.130 ms | 32500 | 0 | 32447 / 32502 / 10 | 0 | valid |
| 1mib-1 | 30000 | 0.301 ms | 0.489 ms | 23.326 ms | 23.398 ms | 0.235 ms / 0.349 ms / 14.917 ms | 32500 | 0 | 32469 / 32507 / 9 | 0 | valid |
| 256kib-1 | 30000 | 0.269 ms | 0.453 ms | 12.001 ms | 12.072 ms | 0.200 ms / 0.352 ms / 11.513 ms | 32500 | 0 | 32481 / 32522 / 6 | 0 | valid |

- round 1: arm order control, 1mib, 256kib (after baseline-1); slice-1 state read (encode) under the lock: control 24.4 ms, 1mib 8.0 ms, 256kib 10.0 ms
- control-1: slices 1 (largest 4919883 bytes); slice 1: lock wait 0.0 ms, state read (encode) 24.4 ms (17004065 bytes), apply 19.6 ms; largest lock held 44.071 ms; largest apply 19.632 ms; largest lock wait 0.003 ms; largest commit of one slice 23.195 ms; total import time (first arrival to last commit) 67.3 ms; results all committed; stale twin Stale(12512) in 5.4 ms
- 1mib-1: slices 6 (largest 943669 bytes); slice 1: lock wait 0.0 ms, state read (encode) 8.0 ms (17004065 bytes), apply 3.9 ms; largest lock held 11.879 ms; largest apply 3.853 ms; largest lock wait 0.003 ms; largest commit of one slice 14.967 ms; total import time (first arrival to last commit) 56.3 ms; results all committed; stale twin Stale(12535) in 0.3 ms
- 256kib-1: slices 21 (largest 235845 bytes); slice 1: lock wait 0.0 ms, state read (encode) 10.0 ms (17004065 bytes), apply 1.0 ms; largest lock held 10.934 ms; largest apply 1.024 ms; largest lock wait 0.019 ms; largest commit of one slice 11.548 ms; total import time (first arrival to last commit) 56.5 ms; results all committed; stale twin Stale(12550) in 0.4 ms
- round 1, arm control: import max 70.484 ms <= its baseline max 4.783 ms + 70 ms
- round 1, arm 1mib: import max 23.326 ms <= its baseline max 4.783 ms + 70 ms
- round 1, arm 256kib: import max 12.001 ms <= its baseline max 4.783 ms + 70 ms

- baseline-1: Machine load (65 samples, 1 a second): load average max 8.7 (limit 12.0 = 24 cores / 2); other build processes max 0 {}; valid. Load average each second: 8.7 8.7 8.7 8.7 8.7 8.0 8.0 8.0 8.0 8.0 7.3 7.3 7.3 7.3 7.3 6.8 6.8 6.8 6.8 6.8 6.2 6.2 6.2 6.2 6.2 5.7 5.7 5.7 5.7 5.7 5.3 5.3 5.3 5.3 5.3 4.8 4.8 4.8 4.8 4.8 4.5 4.5 4.5 4.5 4.5 4.1 4.1 4.1 4.1 4.1 3.8 3.8 3.8 3.8 3.8 3.5 3.5 3.5 3.5 3.2 3.2 3.2 3.2 3.2 2.9
- control-1: Machine load (65 samples, 1 a second): load average max 2.9 (limit 12.0 = 24 cores / 2); other build processes max 0 {}; valid. Load average each second: 2.9 2.9 2.9 2.9 2.9 2.8 2.8 2.8 2.8 2.8 2.6 2.6 2.6 2.6 2.6 2.5 2.5 2.5 2.5 2.5 2.4 2.4 2.4 2.4 2.4 2.3 2.3 2.3 2.3 2.3 2.2 2.2 2.2 2.2 2.1 2.1 2.1 2.1 2.1 2.1 2.1 2.1 2.1 2.1 2.0 2.0 2.0 2.0 2.0 1.9 1.9 1.9 1.9 1.9 1.8 1.8 1.8 1.8 1.8 1.8 1.8 1.8 1.8 1.8 1.7
- 1mib-1: Machine load (65 samples, 1 a second): load average max 1.7 (limit 12.0 = 24 cores / 2); other build processes max 0 {}; valid. Load average each second: 1.7 1.7 1.7 1.7 1.6 1.6 1.6 1.6 1.6 1.4 1.4 1.4 1.4 1.4 1.3 1.3 1.3 1.3 1.3 1.2 1.2 1.2 1.2 1.2 1.1 1.1 1.1 1.1 1.1 1.0 1.0 1.0 1.0 1.0 0.9 0.9 0.9 0.9 0.9 0.9 0.9 0.9 0.9 0.8 0.8 0.8 0.8 0.8 0.7 0.7 0.7 0.7 0.7 0.7 0.7 0.7 0.7 0.7 0.6 0.6 0.6 0.6 0.6 0.6 0.6
- 256kib-1: Machine load (65 samples, 1 a second): load average max 0.6 (limit 12.0 = 24 cores / 2); other build processes max 0 {}; valid. Load average each second: 0.6 0.6 0.6 0.5 0.5 0.5 0.5 0.5 0.5 0.5 0.5 0.5 0.5 0.4 0.4 0.4 0.4 0.4 0.4 0.4 0.4 0.4 0.4 0.4 0.4 0.4 0.4 0.4 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2

Checks: none failed

Wall time 264 s.

S3SLICESRUN	linux	octo-prod	control	1	4783	70484	30000	30000	1	44071	23195	67274	24402	1	0	0
S3SLICESRUN	linux	octo-prod	1mib	1	4783	23326	30000	30000	6	11879	14967	56270	8003	1	0	0
S3SLICESRUN	linux	octo-prod	256kib	1	4783	12001	30000	30000	21	10934	11548	56466	9958	1	0	0
VERDICT	S3 slices, arm control, round 1: import max vs its baseline max + 70 ms (linux)	octo-prod	pass: import max 70.484 ms, baseline max 4.783 ms + 70 ms
VERDICT	S3 slices, arm 1mib, round 1: import max vs its baseline max + 70 ms (linux)	octo-prod	pass: import max 23.326 ms, baseline max 4.783 ms + 70 ms
VERDICT	S3 slices, arm 256kib, round 1: import max vs its baseline max + 70 ms (linux)	octo-prod	pass: import max 12.001 ms, baseline max 4.783 ms + 70 ms

- Load at the end: 06:48:33 up 12 days,  8:08,  4 users,  load average: 0.19, 4.20, 6.59
