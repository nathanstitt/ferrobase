# S3 with the import in smaller slices (plan Task 4g, ruling 29; spec 20 row S3)

The workload is S3's (a 17 MB state, 10 typing tasks, one 5 MB import, one document behind one lock; the latency from the arrival at the queue to the return of the commit), on y-octo with the production limits (`octo-prod`). The import is made as k Yjs transactions of the same content (slices); each slice is its own append (the apply under the room lock, the commit after the lock); the full-state read stays one encode under the lock of the first slice; the first slice has `expectSeq`, the later ones none. A sliced import is no longer one atomic append: an import that fails after its first slice leaves a part of it in the document.

Arms in turn in each round, after its baseline: the control (the import as one update, as S3), slices of 1 MiB, slices of 256 KiB, in a rotated order (round 1 control, 1mib, 256kib; round 2 1mib, 256kib, control; round 3 256kib, control, 1mib), so that the warm process does not help the same arm in each round; each part gives its order and the slice-1 encode time of each arm. Timed rounds run only on Linux. Each round is one process with its own baseline run. Bound of today: baseline + 70 ms (the batch window 20 ms plus 50 ms). Two rules (spec 26, block S3): the own-baseline rule (each round's import max against the same round's baseline max + 70 ms) and the all-runs rule (the largest import max of the three rounds against the largest baseline max + 70 ms). R5: a run with another build process or a load average over half the cores is not valid; a timed round starts only with no other build and a load average of at most 12.0.

## Summary (a column per engine)

| | octo-prod |
|---|---|
| S3 slices, arm 1mib, round 1: import max vs its baseline max + 70 ms (linux) | pass: import max 23.326 ms, baseline max 4.783 ms + 70 ms |
| S3 slices, arm 1mib, round 2: import max vs its baseline max + 70 ms (linux) | pass: import max 26.840 ms, baseline max 4.262 ms + 70 ms |
| S3 slices, arm 1mib, round 3: import max vs its baseline max + 70 ms (linux) | pass: import max 22.235 ms, baseline max 4.213 ms + 70 ms |
| S3 slices, arm 1mib: import max vs baseline max + 70 ms (linux, all parts) | pass, both rules (rounds 1,2,3: import max 26.840 ms, baseline max 4.783 ms; own-baseline fails in rounds []; slices 6; largest lock held 10.811 ms to 26.046 ms; largest commit of one slice 14.967 ms to 19.255 ms; total import time 55.898 ms to 67.374 ms; slice-1 encode 6.618 ms to 21.871 ms) |
| S3 slices, arm 256kib, round 1: import max vs its baseline max + 70 ms (linux) | pass: import max 12.001 ms, baseline max 4.783 ms + 70 ms |
| S3 slices, arm 256kib, round 2: import max vs its baseline max + 70 ms (linux) | pass: import max 12.981 ms, baseline max 4.262 ms + 70 ms |
| S3 slices, arm 256kib, round 3: import max vs its baseline max + 70 ms (linux) | pass: import max 22.130 ms, baseline max 4.213 ms + 70 ms |
| S3 slices, arm 256kib: import max vs baseline max + 70 ms (linux, all parts) | pass, both rules (rounds 1,2,3: import max 22.130 ms, baseline max 4.783 ms; own-baseline fails in rounds []; slices 21; largest lock held 10.934 ms to 22.792 ms; largest commit of one slice 10.213 ms to 11.548 ms; total import time 56.466 ms to 65.731 ms; slice-1 encode 9.958 ms to 21.732 ms) |
| S3 slices, arm control, round 1: import max vs its baseline max + 70 ms (linux) | pass: import max 70.484 ms, baseline max 4.783 ms + 70 ms |
| S3 slices, arm control, round 2: import max vs its baseline max + 70 ms (linux) | pass: import max 49.361 ms, baseline max 4.262 ms + 70 ms |
| S3 slices, arm control, round 3: import max vs its baseline max + 70 ms (linux) | pass: import max 53.631 ms, baseline max 4.213 ms + 70 ms |
| S3 slices, arm control: import max vs baseline max + 70 ms (linux, all parts) | pass, both rules (rounds 1,2,3: import max 70.484 ms, baseline max 4.783 ms; own-baseline fails in rounds []; slices 1; largest lock held 27.066 ms to 44.071 ms; largest commit of one slice 22.615 ms to 23.853 ms; total import time 50.637 ms to 67.274 ms; slice-1 encode 7.692 ms to 24.402 ms) |

# Parts (raw output of each run)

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

- Load at the end: 06:48:33 up 12 days,  8:08,  4 users,  load average: 0.19, 4.20, 6.59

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

- Load at the end: 06:52:57 up 12 days,  8:13,  4 users,  load average: 0.18, 1.80, 4.97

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

- Load at the end: 06:57:21 up 12 days,  8:17,  3 users,  load average: 0.28, 0.90, 3.79

