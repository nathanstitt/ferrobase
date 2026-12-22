## S3 part `octo`

- Started: 2026-12-22T03:47:54Z
- Commit: afac05fbab829de5824c16d9693e160554c31da6 + the uncommitted spike changes of this commit
- Command (the binary and its arguments): `/Volumes/builds/cargo/ferrobase-2d-3/target/release/yjs-2d3 s3 octo`
- Mac model: Mac16,7
- CPU: Apple M4 Pro (14 cores)
- Memory: 48 GiB
- OS: macOS 27.2.1
- Disk of the databases (/dev/disk3s5): APPLE SSD AP1024Z (store disk0s2) / solid state: Yes / protocol: Apple Fabric / file system: apfs
- Load at the start: 21:47  up 4 days, 19 mins, 1 user, load averages: 33.24 32.67 55.46

State: 50000 cells of 320 characters, 17001915 bytes (16.21 MiB); import update 4919883 bytes (4.69 MiB); twin 4933628 bytes. Made in 97.1 ms.

| run | appends measured | p50 | p99 | max | sent | errors | writer transactions / batches / largest | longest transaction / over 50 ms | room load |
|---|---|---|---|---|---|---|---|---|---|
| baseline-1 | 30000 | 5.504 ms | 9.830 ms | 19.246 ms | 32500 | 0 | 28673 / 32500 / 6 | 7.5 ms / 0 | 11.1 ms |
| import-1 | 30000 | 5.433 ms | 9.912 ms | 30.787 ms | 32500 | 0 | 28895 / 32502 / 10 | 14.6 ms / 0 | 10.2 ms |
| baseline-2 | 30000 | 5.463 ms | 9.880 ms | 67.751 ms | 32500 | 0 | 28944 / 32500 / 10 | 54.5 ms / 1 | 10.6 ms |
| import-2 | 30000 | 5.489 ms | 9.870 ms | 64.288 ms | 32500 | 0 | 28877 / 32502 / 10 | 20.2 ms / 0 | 9.1 ms |
| baseline-3 | 30000 | 5.415 ms | 9.857 ms | 56.892 ms | 32500 | 0 | 28922 / 32500 / 10 | 7.7 ms / 0 | 8.8 ms |
| import-3 | 30000 | 5.485 ms | 9.849 ms | 34.223 ms | 32500 | 0 | 28973 / 32502 / 10 | 21.1 ms / 0 | 9.2 ms |

- baseline-1: mean typing update 189 bytes
- import-1: lock wait 0.0 ms, state read (encode) 2.7 ms (17003955 bytes), 5 MB apply 5.7 ms, lock held 8.4 ms, commit after the lock 14.6 ms, result Committed(12503); stale twin Stale(12513) in 3.5 ms
- import-1: mean typing update 189 bytes
- baseline-2: mean typing update 189 bytes
- import-2: lock wait 0.0 ms, state read (encode) 14.0 ms (17003955 bytes), 5 MB apply 16.9 ms, lock held 30.8 ms, commit after the lock 20.3 ms, result Committed(12502); stale twin Stale(12512) in 5.3 ms
- import-2: mean typing update 189 bytes
- baseline-3: mean typing update 189 bytes
- import-3: lock wait 0.0 ms, state read (encode) 4.1 ms (17003955 bytes), 5 MB apply 4.7 ms, lock held 8.8 ms, commit after the lock 13.6 ms, result Committed(12502); stale twin Stale(12512) in 3.9 ms
- import-3: mean typing update 189 bytes

Checks: none failed

Wall time 392 s.

Marked by hand in fix round 1 (controller ruling): this run is not valid under R5 (other lanes built on the Mac), and it measured the latency from the scheduled tick. The verdict below replaces "pass: max 64.288 ms <= baseline max 67.751 ms + 70 ms". The label of the stale-twin row below was also changed by hand, from "S3 stale expectSeq refused atomically (mac)" to "S3 stale expectSeq refused atomically (a result check, not timed) (mac)"; its value "pass (3 of 3)" is unchanged. No other row was changed.

VERDICT	S3 largest append latency, import runs vs baseline + 70 ms (mac)	octo	not valid (R5: other builds ran); numbers, information only: import max 64.288 ms, baseline max 67.751 ms (from the tick)
VERDICT	S3 stale expectSeq refused atomically (a result check, not timed) (mac)	octo	pass (3 of 3)

- Load at the end: 21:54  up 4 days, 25 mins, 1 user, load averages: 7.73 15.48 38.55
