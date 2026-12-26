## S3 slices part `octo-prod-round-2`

- Started: 2026-12-22T12:48:33Z
- Commit: 899ab882acd4ecc546f7350e9bed038b67425e44
- Command (the binary and its arguments): `spike/target/release/yjs-2d3 s3-slices octo-prod --round 2`
- Host: brokkr
- CPU: Intel(R) Xeon(R) CPU E5-2680 v4 @ 2.40GHz (24 cores)
- Memory: 81 GiB
- OS: Linux 6.12.121+deb13-amd64
- File system of the databases: /dev/sda7 ext4 rw,relatime
- Disks: sda 1 QEMU HARDDISK  400G; sr0 1 QEMU DVD-ROM   755M
- Load at the start: 06:48:33 up 12 days,  8:09,  4 users,  load average: 0.19, 4.20, 6.59

Engine octo-prod (the production `ReadLimits`). State: 17001915 bytes (16.21 MiB); import 15000 cells, as one update 4919883 bytes (4.69 MiB); twin 4933628 bytes.
- arm control: 1 slices, largest 4919883 bytes, smallest 4919883 bytes, total 4919883 bytes
- arm 1mib: 6 slices, largest 943669 bytes, smallest 201733 bytes, total 4919948 bytes
- arm 256kib: 21 slices, largest 235845 bytes, smallest 203373 bytes, total 4920143 bytes
Made in 635.1 ms.

A sliced import is no longer one atomic append: an import that fails after its first slice leaves the slices before the failure in the document.

Latency from the arrival at the queue (the call of `Room::send`) to the commit return; "tick max" is from the scheduled tick; "commit" is the time of each writer transaction.

| run | appends measured | p50 | p99 | max | tick max | commit p50 / p99 / max | sent | errors | writer transactions / batches / largest | over 50 ms | machine load |
|---|---|---|---|---|---|---|---|---|---|---|---|
| baseline-2 | 30000 | 0.243 ms | 0.385 ms | 4.262 ms | 4.475 ms | 0.180 ms / 0.302 ms / 4.080 ms | 32500 | 0 | 32498 / 32500 / 2 | 0 | valid |
| 1mib-2 | 30000 | 0.284 ms | 0.432 ms | 26.840 ms | 26.947 ms | 0.219 ms / 0.336 ms / 16.295 ms | 32500 | 0 | 32480 / 32507 / 10 | 0 | valid |
| 256kib-2 | 30000 | 0.263 ms | 0.820 ms | 12.981 ms | 13.051 ms | 0.200 ms / 0.510 ms / 10.817 ms | 32500 | 0 | 32506 / 32522 / 7 | 0 | valid |
| control-2 | 30000 | 0.242 ms | 0.412 ms | 49.361 ms | 49.437 ms | 0.175 ms / 0.316 ms / 23.759 ms | 32500 | 0 | 32464 / 32502 / 9 | 0 | valid |

- round 2: arm order 1mib, 256kib, control (after baseline-2); slice-1 state read (encode) under the lock: 1mib 21.9 ms, 256kib 12.8 ms, control 7.7 ms
- 1mib-2: slices 6 (largest 943669 bytes); slice 1: lock wait 0.0 ms, state read (encode) 21.9 ms (17004065 bytes), apply 4.1 ms; largest lock held 26.046 ms; largest apply 4.182 ms; largest lock wait 0.000 ms; largest commit of one slice 16.340 ms; total import time (first arrival to last commit) 67.4 ms; results all committed; stale twin Stale(12540) in 0.2 ms
- 256kib-2: slices 21 (largest 235845 bytes); slice 1: lock wait 0.0 ms, state read (encode) 12.8 ms (17004065 bytes), apply 1.0 ms; largest lock held 13.840 ms; largest apply 1.001 ms; largest lock wait 0.000 ms; largest commit of one slice 10.851 ms; total import time (first arrival to last commit) 56.9 ms; results all committed; stale twin Stale(12550) in 0.5 ms
- control-2: slices 1 (largest 4919883 bytes); slice 1: lock wait 0.0 ms, state read (encode) 7.7 ms (17004065 bytes), apply 19.4 ms; largest lock held 27.066 ms; largest apply 19.350 ms; largest lock wait 0.000 ms; largest commit of one slice 23.853 ms; total import time (first arrival to last commit) 50.9 ms; results all committed; stale twin Stale(12512) in 2.6 ms
- round 2, arm 1mib: import max 26.840 ms <= its baseline max 4.262 ms + 70 ms
- round 2, arm 256kib: import max 12.981 ms <= its baseline max 4.262 ms + 70 ms
- round 2, arm control: import max 49.361 ms <= its baseline max 4.262 ms + 70 ms

- baseline-2: Machine load (65 samples, 1 a second): load average max 0.2 (limit 12.0 = 24 cores / 2); other build processes max 0 {}; valid. Load average each second: 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1
- 1mib-2: Machine load (65 samples, 1 a second): load average max 0.1 (limit 12.0 = 24 cores / 2); other build processes max 0 {}; valid. Load average each second: 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0
- 256kib-2: Machine load (65 samples, 1 a second): load average max 0.1 (limit 12.0 = 24 cores / 2); other build processes max 0 {}; valid. Load average each second: 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1
- control-2: Machine load (65 samples, 1 a second): load average max 0.3 (limit 12.0 = 24 cores / 2); other build processes max 0 {}; valid. Load average each second: 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.1 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.3 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.3 0.3 0.3 0.3 0.3 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2 0.2

Checks: none failed

Wall time 264 s.

S3SLICESRUN	linux	octo-prod	1mib	2	4262	26840	30000	30000	6	26046	16340	67374	21871	1	0	0
S3SLICESRUN	linux	octo-prod	256kib	2	4262	12981	30000	30000	21	13840	10851	56876	12807	1	0	0
S3SLICESRUN	linux	octo-prod	control	2	4262	49361	30000	30000	1	27066	23853	50924	7692	1	0	0
VERDICT	S3 slices, arm 1mib, round 2: import max vs its baseline max + 70 ms (linux)	octo-prod	pass: import max 26.840 ms, baseline max 4.262 ms + 70 ms
VERDICT	S3 slices, arm 256kib, round 2: import max vs its baseline max + 70 ms (linux)	octo-prod	pass: import max 12.981 ms, baseline max 4.262 ms + 70 ms
VERDICT	S3 slices, arm control, round 2: import max vs its baseline max + 70 ms (linux)	octo-prod	pass: import max 49.361 ms, baseline max 4.262 ms + 70 ms

- Load at the end: 06:52:57 up 12 days,  8:13,  4 users,  load average: 0.18, 1.80, 4.97
