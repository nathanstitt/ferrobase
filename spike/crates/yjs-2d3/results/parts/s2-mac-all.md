## S2 part `all`

- Started: 2026-12-22T03:39:37Z
- Commit: afac05fbab829de5824c16d9693e160554c31da6 + the uncommitted spike changes of this commit
- Command (the binary and its arguments): `/Volumes/builds/cargo/ferrobase-2d-3/target/release/yjs-2d3 s2`
- Mac model: Mac16,7
- CPU: Apple M4 Pro (14 cores)
- Memory: 48 GiB
- OS: macOS 27.2.1
- Disk of the databases (/dev/disk3s5): APPLE SSD AP1024Z (store disk0s2) / solid state: Yes / protocol: Apple Fabric / file system: apfs
- Load at the start: 21:39  up 4 days, 10 mins, 1 user, load averages: 33.35 52.27 74.04

Base state: 24000 cells, 8147915 bytes (7.77 MiB).

### Engine `yrs`

- Online copy (`copy_database`, `SystemPacer`): 62.1 ms, 9400320 bytes (8.96 MiB), 6 steps, 4 restarts; 1547 appends acknowledged during the copy; 22574 appends in all from the four tasks
  - the server edit `server-lost` (SERVER_CLIENT_ID) committed at seq 22575; each client applied it
- Restore: `replace_database_id` on the copy (old id != new id: true), then `Database::open` (not the `restore` command). Source seq at the end 22595
- Case 1 (restore, clients with newer state): restored seq 11015, so 11580 acknowledged batches are lost; integrity_check ok; server load 14.1 ms
  - client 201: diff 118734 bytes, server apply 0.9 ms, own keys 5653, missing in the merged document 0
  - client 202: diff 118748 bytes, server apply 1.2 ms, own keys 5654, missing in the merged document 0
  - client 203: diff 118748 bytes, server apply 1.0 ms, own keys 5654, missing in the merged document 0
  - client 204: diff 118748 bytes, server apply 1.0 ms, own keys 5653, missing in the merged document 0
  - client 201: map `m` equal to the server's after the exchange
  - client 202: map `m` equal to the server's after the exchange
  - client 203: map `m` equal to the server's after the exchange
  - client 204: map `m` equal to the server's after the exchange
  - server has a pending update after the exchange: false
  - the merged document reloaded from the database equals the server's in memory: true
- Case 2 (restore, the lost history holds a server edit that the clients hold): restored seq 11015; the server edits `server-new` with SERVER_CLIENT_ID before the clients reconnect (seq 11016)
  - client 201: diff 118707 bytes, server apply 0.9 ms, own keys 5653, missing in the merged document 0
  - client 202: diff 118748 bytes, server apply 1.1 ms, own keys 5654, missing in the merged document 0
  - client 203: diff 118748 bytes, server apply 0.8 ms, own keys 5654, missing in the merged document 0
  - client 204: diff 118748 bytes, server apply 0.9 ms, own keys 5653, missing in the merged document 0
  - client 201: map `m` DIFFERS from the server's after the exchange (2 keys): `server-lost`: server absent / client "L"; `server-new`: server "N" / client absent
  - client 202: map `m` DIFFERS from the server's after the exchange (2 keys): `server-lost`: server absent / client "L"; `server-new`: server "N" / client absent
  - client 203: map `m` DIFFERS from the server's after the exchange (2 keys): `server-lost`: server absent / client "L"; `server-new`: server "N" / client absent
  - client 204: map `m` DIFFERS from the server's after the exchange (2 keys): `server-lost`: server absent / client "L"; `server-new`: server "N" / client absent
  - server has a pending update after the exchange: false
- Control of case 2: the same restored file; the server's new edit uses client id 0x7fff0001 (an id that changed at the restore)
  - client 201: diff 118734 bytes, server apply 0.9 ms, own keys 5653, missing in the merged document 0
  - client 202: diff 118748 bytes, server apply 1.0 ms, own keys 5654, missing in the merged document 0
  - client 203: diff 118748 bytes, server apply 0.9 ms, own keys 5654, missing in the merged document 0
  - client 204: diff 118748 bytes, server apply 1.0 ms, own keys 5653, missing in the merged document 0
  - client 201: map `m` equal to the server's after the exchange
  - client 202: map `m` equal to the server's after the exchange
  - client 203: map `m` equal to the server's after the exchange
  - client 204: map `m` equal to the server's after the exchange
  - server has a pending update after the exchange: false
- Case 3 (power loss): image of `data.sqlite` + `data.sqlite-wal` (18138704 bytes, WAL 8709712 bytes) at seq 11555; 11555 appends before it; then:
  - the server edit `server-lost` (SERVER_CLIENT_ID) committed at seq 11556; each client applied it
  - after the "power loss" the image opens at seq 11555: 21 acknowledged batches lost; integrity_check ok
  - the server edits `server-new` with SERVER_CLIENT_ID before the clients reconnect (seq 11556)
  - client 201: diff 257 bytes, server apply 0.0 ms, own keys 2899, missing in the merged document 0
  - client 202: diff 257 bytes, server apply 0.0 ms, own keys 2898, missing in the merged document 0
  - client 203: diff 257 bytes, server apply 0.0 ms, own keys 2899, missing in the merged document 0
  - client 204: diff 257 bytes, server apply 0.0 ms, own keys 2899, missing in the merged document 0
  - client 201: map `m` DIFFERS from the server's after the exchange (2 keys): `server-lost`: server absent / client "L"; `server-new`: server "N" / client absent
  - client 202: map `m` DIFFERS from the server's after the exchange (2 keys): `server-lost`: server absent / client "L"; `server-new`: server "N" / client absent
  - client 203: map `m` DIFFERS from the server's after the exchange (2 keys): `server-lost`: server absent / client "L"; `server-new`: server "N" / client absent
  - client 204: map `m` DIFFERS from the server's after the exchange (2 keys): `server-lost`: server absent / client "L"; `server-new`: server "N" / client absent
  - server has a pending update after the exchange: false

VERDICT	S2 case 1: restore, clients merge their newer state (mac)	yrs	pass (0 client edits lost; 11580 batches lost by the restore came back from the clients; maps differ after exchange: 0)
VERDICT	S2 case 2: restore, a lost server edit, new server edit (fixed id) (mac)	yrs	FAIL ruling 9: 4 of 4 clients diverge from the server; 0 client edits missing
VERDICT	S2 case 3: power loss (lost WAL tail), new server edit (fixed id) (mac)	yrs	FAIL ruling 9: 4 of 4 clients diverge from the server; 0 client edits missing; integrity ok
VERDICT	S2 control of case 2 (not a spec row): a new server client id after the restore (mac)	yrs	converge (a new server client id after the restore)
VERDICT	S2 copy time / size / steps / restarts (mac)	yrs	62.1 ms / 8.96 MiB / 6 / 4

### Engine `octo`

- Online copy (`copy_database`, `SystemPacer`): 58.6 ms, 9244672 bytes (8.82 MiB), 6 steps, 4 restarts; 1364 appends acknowledged during the copy; 20140 appends in all from the four tasks
  - the server edit `server-lost` (SERVER_CLIENT_ID) committed at seq 20141; each client applied it
- Restore: `replace_database_id` on the copy (old id != new id: true), then `Database::open` (not the `restore` command). Source seq at the end 20161
- Case 1 (restore, clients with newer state): restored seq 9406, so 10755 acknowledged batches are lost; integrity_check ok; server load 8.1 ms
  - client 201: diff 110944 bytes, server apply 0.8 ms, own keys 5064, missing in the merged document 0
  - client 202: diff 109564 bytes, server apply 0.8 ms, own keys 5034, missing in the merged document 0
  - client 203: diff 109687 bytes, server apply 0.6 ms, own keys 5031, missing in the merged document 0
  - client 204: diff 110958 bytes, server apply 0.6 ms, own keys 5051, missing in the merged document 0
  - client 201: map `m` equal to the server's after the exchange
  - client 202: map `m` equal to the server's after the exchange
  - client 203: map `m` equal to the server's after the exchange
  - client 204: map `m` equal to the server's after the exchange
  - server has a pending update after the exchange: false
  - the merged document reloaded from the database equals the server's in memory: true
- Case 2 (restore, the lost history holds a server edit that the clients hold): restored seq 9406; the server edits `server-new` with SERVER_CLIENT_ID before the clients reconnect (seq 9407)
  - client 201: diff 110917 bytes, server apply 0.6 ms, own keys 5064, missing in the merged document 0
  - client 202: diff 109564 bytes, server apply 0.7 ms, own keys 5034, missing in the merged document 0
  - client 203: diff 109687 bytes, server apply 0.5 ms, own keys 5031, missing in the merged document 0
  - client 204: diff 110958 bytes, server apply 0.5 ms, own keys 5051, missing in the merged document 0
  - client 201: map `m` DIFFERS from the server's after the exchange (2 keys): `server-lost`: server absent / client "L"; `server-new`: server "N" / client absent
  - client 202: map `m` DIFFERS from the server's after the exchange (2 keys): `server-lost`: server absent / client "L"; `server-new`: server "N" / client absent
  - client 203: map `m` DIFFERS from the server's after the exchange (2 keys): `server-lost`: server absent / client "L"; `server-new`: server "N" / client absent
  - client 204: map `m` DIFFERS from the server's after the exchange (2 keys): `server-lost`: server absent / client "L"; `server-new`: server "N" / client absent
  - server has a pending update after the exchange: false
- Control of case 2: the same restored file; the server's new edit uses client id 0x7fff0001 (an id that changed at the restore)
  - client 201: diff 110944 bytes, server apply 0.8 ms, own keys 5064, missing in the merged document 0
  - client 202: diff 109564 bytes, server apply 0.6 ms, own keys 5034, missing in the merged document 0
  - client 203: diff 109687 bytes, server apply 0.5 ms, own keys 5031, missing in the merged document 0
  - client 204: diff 110958 bytes, server apply 0.5 ms, own keys 5051, missing in the merged document 0
  - client 201: map `m` equal to the server's after the exchange
  - client 202: map `m` equal to the server's after the exchange
  - client 203: map `m` equal to the server's after the exchange
  - client 204: map `m` equal to the server's after the exchange
  - server has a pending update after the exchange: false
- Case 3 (power loss): image of `data.sqlite` + `data.sqlite-wal` (18060880 bytes, WAL 8709712 bytes) at seq 10630; 10630 appends before it; then:
  - the server edit `server-lost` (SERVER_CLIENT_ID) committed at seq 10631; each client applied it
  - after the "power loss" the image opens at seq 10630: 21 acknowledged batches lost; integrity_check ok
  - the server edits `server-new` with SERVER_CLIENT_ID before the clients reconnect (seq 10631)
  - client 201: diff 257 bytes, server apply 0.0 ms, own keys 2669, missing in the merged document 0
  - client 202: diff 257 bytes, server apply 0.0 ms, own keys 2667, missing in the merged document 0
  - client 203: diff 257 bytes, server apply 0.0 ms, own keys 2668, missing in the merged document 0
  - client 204: diff 257 bytes, server apply 0.0 ms, own keys 2666, missing in the merged document 0
  - client 201: map `m` DIFFERS from the server's after the exchange (2 keys): `server-lost`: server absent / client "L"; `server-new`: server "N" / client absent
  - client 202: map `m` DIFFERS from the server's after the exchange (2 keys): `server-lost`: server absent / client "L"; `server-new`: server "N" / client absent
  - client 203: map `m` DIFFERS from the server's after the exchange (2 keys): `server-lost`: server absent / client "L"; `server-new`: server "N" / client absent
  - client 204: map `m` DIFFERS from the server's after the exchange (2 keys): `server-lost`: server absent / client "L"; `server-new`: server "N" / client absent
  - server has a pending update after the exchange: false

VERDICT	S2 case 1: restore, clients merge their newer state (mac)	octo	pass (0 client edits lost; 10755 batches lost by the restore came back from the clients; maps differ after exchange: 0)
VERDICT	S2 case 2: restore, a lost server edit, new server edit (fixed id) (mac)	octo	FAIL ruling 9: 4 of 4 clients diverge from the server; 0 client edits missing
VERDICT	S2 case 3: power loss (lost WAL tail), new server edit (fixed id) (mac)	octo	FAIL ruling 9: 4 of 4 clients diverge from the server; 0 client edits missing; integrity ok
VERDICT	S2 control of case 2 (not a spec row): a new server client id after the restore (mac)	octo	converge (a new server client id after the restore)
VERDICT	S2 copy time / size / steps / restarts (mac)	octo	58.6 ms / 8.82 MiB / 6 / 4


- Load at the end: 21:39  up 4 days, 11 mins, 1 user, load averages: 31.48 51.57 73.66
