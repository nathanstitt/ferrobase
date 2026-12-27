## S1 part `compact-split`

- Started: 2026-12-22T04:34:14Z
- Commit: 4d39059557d3c21202a6cde13c2d0786ca4deaa2 + the uncommitted spike changes of this commit
- Command (the binary and its arguments): `/Volumes/builds/cargo/ferrobase-2d-3/target/release/yjs-2d3 s1 compact-split`
- Mac model: Mac16,7
- CPU: Apple M4 Pro (14 cores)
- Memory: 48 GiB
- OS: macOS 27.2.1
- Disk of the databases (/dev/disk3s5): APPLE SSD AP1024Z (store disk0s2) / solid state: Yes / protocol: Apple Fabric / file system: apfs
- Load at the start: 22:34  up 4 days,  1:05, 1 user, load averages: 30.26 78.57 131.73

Operation `compact-split`. Wall time 24.1 s.

| kind | runs counted | ended by SIGKILL | runs with a failure | not counted (ended before the kill point) |
|---|---|---|---|---|
| self-kill at step k = 1..=1000 | 1000 | 1000 | 120 | 0 |
| parent kill after ack j = 1..=200 | 200 | 200 | 0 | 0 |

self-kill: FAILURE `checkpoint row seq # but checkpoint_seq #` in 9 runs; the first: k=21: checkpoint row seq 3 but checkpoint_seq 0
self-kill: FAILURE `checkpoint row seq ## but checkpoint_seq #` in 3 runs; the first: k=96: checkpoint row seq 12 but checkpoint_seq 9
self-kill: FAILURE `checkpoint row seq ## but checkpoint_seq ##` in 87 runs; the first: k=121: checkpoint row seq 15 but checkpoint_seq 12
self-kill: FAILURE `checkpoint row seq ### but checkpoint_seq ##` in 3 runs; the first: k=846: checkpoint row seq 102 but checkpoint_seq 99
self-kill: FAILURE `checkpoint row seq ### but checkpoint_seq ###` in 18 runs; the first: k=871: checkpoint row seq 105 but checkpoint_seq 102
parent kill: no failure.

States that the runs left (the recovery paths that the kill points reached):

- self-kill: a checkpoint and log rows after it: 744 runs
- self-kill: a compaction committed but was not acknowledged: 39 runs
- self-kill: an append committed but its ack was not printed (kill between COMMIT and the ack): 120 runs
- self-kill: every committed append was acknowledged: 880 runs
- self-kill: no checkpoint yet: 20 runs
- self-kill: the last checkpoint was acknowledged: 941 runs
- parent kill: a checkpoint and log rows after it: 148 runs
- parent kill: an append committed but its ack was not printed (kill between COMMIT and the ack): 2 runs
- parent kill: every committed append was acknowledged: 198 runs
- parent kill: no checkpoint yet: 3 runs
- parent kill: the last checkpoint was acknowledged: 197 runs

VERDICT	S1 mutation check: compaction split into two transactions (must be detected) (mac)	yrs + y-octo (reload in both)	detected: 120 of 1200 runs fail (the deliberate split compaction is found)

- Load at the end: 22:34  up 4 days,  1:05, 1 user, load averages: 37.01 76.33 129.39
