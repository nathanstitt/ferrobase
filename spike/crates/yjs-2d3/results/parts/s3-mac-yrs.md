## S3 part `yrs`

- Started: 2026-12-22T03:39:46Z
- Commit: afac05fbab829de5824c16d9693e160554c31da6 + the uncommitted spike changes of this commit
- Command (the binary and its arguments): `/Volumes/builds/cargo/ferrobase-2d-3/target/release/yjs-2d3 s3 yrs`
- Mac model: Mac16,7
- CPU: Apple M4 Pro (14 cores)
- Memory: 48 GiB
- OS: macOS 27.2.1
- Disk of the databases (/dev/disk3s5): APPLE SSD AP1024Z (store disk0s2) / solid state: Yes / protocol: Apple Fabric / file system: apfs
- Load at the start: 21:39  up 4 days, 11 mins, 1 user, load averages: 32.72 51.49 73.51

State: 50000 cells of 320 characters, 17001915 bytes (16.21 MiB); import update 4919883 bytes (4.69 MiB); twin 4933628 bytes. Made in 594.9 ms.

| run | appends measured | p50 | p99 | max | sent | errors | writer transactions / batches / largest | longest transaction / over 50 ms | room load |
|---|---|---|---|---|---|---|---|---|---|
| baseline-1 | 30000 | 4.891 ms | 19.032 ms | 127.444 ms | 32500 | 0 | 28575 / 32500 / 9 | 119.7 ms / 2 | 20.5 ms |
| import-1 | 30000 | 4.962 ms | 9.949 ms | 29.271 ms | 32500 | 0 | 30283 / 32502 / 10 | 12.7 ms / 0 | 23.4 ms |
| baseline-2 | 30000 | 5.464 ms | 9.984 ms | 33.923 ms | 32500 | 0 | 28524 / 32500 / 9 | 23.3 ms / 0 | 16.9 ms |
| import-2 | 30000 | 5.501 ms | 12.435 ms | 37.375 ms | 32500 | 0 | 27797 / 32502 / 10 | 17.8 ms / 0 | 23.4 ms |
| baseline-3 | 30000 | 5.476 ms | 9.974 ms | 25.747 ms | 32500 | 0 | 28646 / 32500 / 9 | 12.5 ms / 0 | 13.2 ms |
| import-3 | 30000 | 5.539 ms | 10.078 ms | 43.917 ms | 32500 | 0 | 28648 / 32502 / 10 | 21.4 ms / 0 | 13.4 ms |

- baseline-1: mean typing update 189 bytes
- import-1: lock wait 0.0 ms, state read (encode) 3.0 ms (17003955 bytes), 5 MB apply 5.8 ms, lock held 8.8 ms, commit after the lock 12.8 ms, result Committed(12504); stale twin Stale(12514) in 3.8 ms
- import-1: mean typing update 189 bytes
- baseline-2: mean typing update 189 bytes
- import-2: lock wait 0.0 ms, state read (encode) 2.9 ms (17003955 bytes), 5 MB apply 6.5 ms, lock held 9.4 ms, commit after the lock 15.0 ms, result Committed(12503); stale twin Stale(12513) in 3.6 ms
- import-2: mean typing update 189 bytes
- baseline-3: mean typing update 189 bytes
- import-3: lock wait 0.0 ms, state read (encode) 4.4 ms (17003955 bytes), 5 MB apply 5.3 ms, lock held 9.7 ms, commit after the lock 13.3 ms, result Committed(12499); stale twin Stale(12509) in 1.7 ms
- import-3: mean typing update 189 bytes

Checks: none failed

Wall time 393 s.

Marked by hand in fix round 1 (controller ruling): this run is not valid under R5 (other lanes built on the Mac), and it measured the latency from the scheduled tick. The verdict below replaces "pass: max 43.917 ms <= baseline max 127.444 ms + 70 ms". The label of the stale-twin row below was also changed by hand, from "S3 stale expectSeq refused atomically (mac)" to "S3 stale expectSeq refused atomically (a result check, not timed) (mac)"; its value "pass (3 of 3)" is unchanged. No other row was changed.

VERDICT	S3 largest append latency, import runs vs baseline + 70 ms (mac)	yrs	not valid (R5: other builds ran); numbers, information only: import max 43.917 ms, baseline max 127.444 ms (from the tick)
VERDICT	S3 stale expectSeq refused atomically (a result check, not timed) (mac)	yrs	pass (3 of 3)

- Load at the end: 21:46  up 4 days, 17 mins, 1 user, load averages: 12.14 33.03 58.40
