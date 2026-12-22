## S1 part `compact`

- Started: 2026-12-22T03:37:33Z
- Commit: afac05fbab829de5824c16d9693e160554c31da6 + the uncommitted spike changes of this commit
- Command (the binary and its arguments): `/Volumes/builds/cargo/ferrobase-2d-3/target/release/yjs-2d3 s1 compact`
- Mac model: Mac16,7
- CPU: Apple M4 Pro (14 cores)
- Memory: 48 GiB
- OS: macOS 27.2.1
- Disk of the databases (/dev/disk3s5): APPLE SSD AP1024Z (store disk0s2) / solid state: Yes / protocol: Apple Fabric / file system: apfs
- Load at the start: 21:37  up 4 days, 8 mins, 1 user, load averages: 14.52 58.67 79.42

Operation `compact`. Wall time 22.7 s.

| kind | runs counted | ended by SIGKILL | runs with a failure | not counted (ended before the kill point) |
|---|---|---|---|---|
| self-kill at step k = 1..=1000 | 1000 | 1000 | 0 | 0 |
| parent kill after ack j = 1..=200 | 200 | 200 | 0 | 0 |

self-kill: no failure.
parent kill: no failure.

States that the runs left (the recovery paths that the kill points reached):

- self-kill: a checkpoint and log rows after it: 732 runs
- self-kill: a compaction committed but was not acknowledged: 40 runs
- self-kill: an append committed but its ack was not printed (kill between COMMIT and the ack): 125 runs
- self-kill: every committed append was acknowledged: 875 runs
- self-kill: no checkpoint yet: 22 runs
- self-kill: the last checkpoint was acknowledged: 938 runs
- parent kill: a checkpoint and log rows after it: 147 runs
- parent kill: every committed append was acknowledged: 200 runs
- parent kill: no checkpoint yet: 3 runs
- parent kill: the last checkpoint was acknowledged: 197 runs

VERDICT	S1 compact (mac)	yrs + y-octo (reload in both)	pass (1200 runs, 1200 by SIGKILL, 0 failures)

- Load at the end: 21:37  up 4 days, 9 mins, 1 user, load averages: 13.27 54.82 77.43
