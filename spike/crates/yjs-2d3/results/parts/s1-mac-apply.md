## S1 part `apply`

- Started: 2026-12-22T03:37:56Z
- Commit: afac05fbab829de5824c16d9693e160554c31da6 + the uncommitted spike changes of this commit
- Command (the binary and its arguments): `/Volumes/builds/cargo/ferrobase-2d-3/target/release/yjs-2d3 s1 apply`
- Mac model: Mac16,7
- CPU: Apple M4 Pro (14 cores)
- Memory: 48 GiB
- OS: macOS 27.2.1
- Disk of the databases (/dev/disk3s5): APPLE SSD AP1024Z (store disk0s2) / solid state: Yes / protocol: Apple Fabric / file system: apfs
- Load at the start: 21:37  up 4 days, 9 mins, 1 user, load averages: 13.27 54.82 77.43

Operation `apply`. Wall time 33.3 s.

| kind | runs counted | ended by SIGKILL | runs with a failure | not counted (ended before the kill point) |
|---|---|---|---|---|
| self-kill at step k = 1..=1000 | 1000 | 1000 | 0 | 0 |
| parent kill after ack j = 1..=200 | 197 | 197 | 0 | 3 |

self-kill: no failure.
parent kill: no failure.

States that the runs left (the recovery paths that the kill points reached):

- self-kill: an append committed but its ack was not printed (kill between COMMIT and the ack): 111 runs
- self-kill: every committed append was acknowledged: 889 runs
- parent kill: an append committed but its ack was not printed (kill between COMMIT and the ack): 20 runs
- parent kill: every committed append was acknowledged: 177 runs

VERDICT	S1 apply (mac)	yrs + y-octo (reload in both)	pass (1197 runs, 1197 by SIGKILL, 0 failures)

- Load at the end: 21:38  up 4 days, 9 mins, 1 user, load averages: 37.03 55.30 76.64
