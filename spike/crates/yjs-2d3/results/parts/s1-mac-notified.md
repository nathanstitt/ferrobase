## S1 part `notified`

- Started: 2026-12-22T03:39:07Z
- Commit: afac05fbab829de5824c16d9693e160554c31da6 + the uncommitted spike changes of this commit
- Command (the binary and its arguments): `/Volumes/builds/cargo/ferrobase-2d-3/target/release/yjs-2d3 s1 notified`
- Mac model: Mac16,7
- CPU: Apple M4 Pro (14 cores)
- Memory: 48 GiB
- OS: macOS 27.2.1
- Disk of the databases (/dev/disk3s5): APPLE SSD AP1024Z (store disk0s2) / solid state: Yes / protocol: Apple Fabric / file system: apfs
- Load at the start: 21:39  up 4 days, 10 mins, 1 user, load averages: 48.94 56.78 76.35

Operation `notified`. Wall time 22.2 s.

| kind | runs counted | ended by SIGKILL | runs with a failure | not counted (ended before the kill point) |
|---|---|---|---|---|
| self-kill at step k = 1..=1000 | 1000 | 1000 | 0 | 0 |
| parent kill after ack j = 1..=200 | 200 | 200 | 0 | 0 |

self-kill: no failure.
parent kill: no failure.

States that the runs left (the recovery paths that the kill points reached):

- self-kill: an append committed but its ack was not printed (kill between COMMIT and the ack): 100 runs
- self-kill: every committed append was acknowledged: 900 runs
- self-kill: notified_seq = seq: the trigger update is complete: 600 runs
- self-kill: seq > notified_seq: the document is in the list of pending triggers: 400 runs
- parent kill: every committed append was acknowledged: 200 runs
- parent kill: notified_seq = seq: the trigger update is complete: 165 runs
- parent kill: seq > notified_seq: the document is in the list of pending triggers: 35 runs

VERDICT	S1 notified (mac)	yrs + y-octo (reload in both)	pass (1200 runs, 1200 by SIGKILL, 0 failures)

- Load at the end: 21:39  up 4 days, 10 mins, 1 user, load averages: 35.47 53.00 74.42
