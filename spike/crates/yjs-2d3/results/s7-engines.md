# S7 engines: yrs (vendored 0.28.2 + local changes 1-4) and y-octo 0.5.0 (spike copy with patches (a) and (b), spike/vendor/README.md)

Made by `cargo run --release --manifest-path spike/Cargo.toml -p yjs-2d3 -- engines` (release build, macos). Each row is `pass`, `FAIL: <reason>` or `not run`. Commit: 2f919c47eda979eea2138b6ce01c9cd515134588 + the uncommitted spike changes of this commit.

## K1-K10 (record_tests.rs ported), fixed client ids

Columns: the server engine with peers of the same engine, then across (server of one engine, peers of the other). K7 reads the delta with a reader peer of the column's peer engine. K10 uses awareness bytes of y-protocols written by hand (join clock 1, stale leave clock 0, leave clock 2).

| Case | yrs | octo | yrs server, octo peers | octo server, yrs peers |
| --- | --- | --- | --- | --- |
| K1 reconnect after GC and a full state | pass | pass | pass | pass |
| K2 a full state keeps pending updates | pass | pass | pass | pass |
| K3 a duplicate delivery is harmless | pass | pass | pass | pass |
| K4 a reseed duplicates the base (twin: same document) | pass | pass | pass | pass |
| K5 the merge of a batch equals its parts | pass | pass | pass | pass |
| K6 a bad update is invalid_update and changes nothing | pass | pass | pass | pass |
| K9 the restore prototype converges on two peers | pass | pass | pass | pass |
| K9 order equals JavaScript Yjs (XABC; the restore is made by the peer engine) | FAIL: order (JavaScript Yjs gives XABC): got "ABCX", want "XABC" | pass | pass | FAIL: order (JavaScript Yjs gives XABC): got "ABCX", want "XABC" |
| K7 a number in a format and an embed stays a number (JS bytes) | pass | pass | pass | pass |
| K10 an awareness leave removes the state; a stale leave does not | pass | pass | n/a | n/a |
| UTF-16: insert, format and remove at offsets after 😀 (2 units); the other engine reads the same | pass | pass | pass | pass |
| Cross: yrs and octo peers converge; two servers in other orders agree; each full state loads in the other | pass | pass | - | - |

## K8: nested arrays in one map value, in a child process (2 MiB stack)

Want: 32 and 128 levels apply and read back at the same depth; 129 and 100,000 are `invalid_update`. No signal.

| Case | Engine | Child exit | Result | Depth read | Decode µs | Verdict |
| --- | --- | --- | --- | --- | --- | --- |
| depth:100000 | yrs | exit 0 | invalid_update | - | 25 | pass |
| depth:100000 | octo | exit 0 | invalid_update | - | 54 | pass |
| depth:32 | yrs | exit 0 | ok | 32 | 44 | pass |
| depth:32 | octo | exit 0 | ok | 32 | 48 | pass |
| depth:128 | yrs | exit 0 | ok | 128 | 47 | pass |
| depth:128 | octo | exit 0 | ok | 128 | 53 | pass |
| depth:129 | yrs | exit 0 | invalid_update | - | 25 | pass |
| depth:129 | octo | exit 0 | invalid_update | - | 50 | pass |

## K11: a small update with a huge count, in a child process

Want: `invalid_update` (twin: ok) and a peak below 64 MiB. `octo` applies with the default `ReadLimits` and `max_input_bytes` = 128 MiB; `octo-plain` with the plain `apply_update_from_binary_v1`. Peak: the child's own `getrusage(RUSAGE_SELF).ru_maxrss` before and after the decode. "Children max" is the parent's `RUSAGE_CHILDREN` after the wait (a running maximum over all children so far).

| Case | Engine | Bytes | Child exit | Result | Decode µs | Peak before KiB | Peak KiB | Children max KiB | Parent ms | Verdict |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| any_map_2_26 | yrs | 17 | exit 0 | invalid_update | 19 | 6256 | 6496 | 10176 | 3 | pass |
| any_map_2_26 | octo | 17 | exit 0 | invalid_update | 29 | 6256 | 6608 | 10176 | 3 | pass |
| any_map_2_26 | octo-plain | 17 | exit 0 | invalid_update | 40 | 6256 | 6656 | 10176 | 3 | pass |
| any_array_2_31 | yrs | 18 | exit 0 | invalid_update | 19 | 6272 | 6512 | 10176 | 3 | pass |
| any_array_2_31 | octo | 18 | exit 0 | invalid_update | 30 | 6272 | 6608 | 10176 | 3 | pass |
| any_array_2_31 | octo-plain | 18 | exit 0 | invalid_update | 25 | 6272 | 6656 | 10176 | 3 | pass |
| any_nested_maps_4x2_26 | yrs | 41 | exit 0 | invalid_update | 22 | 6272 | 6528 | 10176 | 3 | pass |
| any_nested_maps_4x2_26 | octo | 41 | exit 0 | invalid_update | 26 | 6272 | 6608 | 10176 | 3 | pass |
| any_nested_maps_4x2_26 | octo-plain | 41 | exit 0 | invalid_update | 26 | 6272 | 6656 | 10176 | 3 | pass |
| any_nested_maps_128x2_26_at_size_limit | yrs | 262144 | exit 0 | invalid_update | 2871 | 7088 | 44288 | 44288 | 6 | pass |
| any_nested_maps_128x2_26_at_size_limit | octo | 262144 | exit 0 | invalid_update | 24 | 7088 | 7408 | 44288 | 3 | pass |
| any_nested_maps_128x2_26_at_size_limit | octo-plain | 262144 | exit 0 | invalid_update | 28 | 7088 | 7456 | 44288 | 3 | pass |
| content_any_2_31 | yrs | 16 | exit 0 | invalid_update | 19 | 6256 | 6496 | 44288 | 3 | pass |
| content_any_2_31 | octo | 16 | exit 0 | invalid_update | 30 | 6256 | 6608 | 44288 | 3 | pass |
| content_any_2_31 | octo-plain | 16 | exit 0 | invalid_update | 27 | 6256 | 6656 | 44288 | 3 | pass |
| content_json_2_30 | yrs | 16 | exit 0 | invalid_update | 16 | 6256 | 6464 | 44288 | 3 | pass |
| content_json_2_30 | octo | 16 | exit 0 | invalid_update | 26 | 6256 | 6608 | 44288 | 3 | pass |
| content_json_2_30 | octo-plain | 16 | exit 0 | invalid_update | 31 | 6256 | 6656 | 44288 | 3 | pass |
| update_clients_2_26 | yrs | 4 | exit 0 | invalid_update | 10 | 6240 | 6384 | 44288 | 3 | pass |
| update_clients_2_26 | octo | 4 | exit 0 | invalid_update | 24 | 6240 | 6560 | 44288 | 3 | pass |
| update_clients_2_26 | octo-plain | 4 | exit 0 | invalid_update | 26 | 6240 | 6640 | 44288 | 3 | pass |
| update_blocks_2_31 | yrs | 8 | exit 0 | invalid_update | 14 | 6240 | 6416 | 44288 | 3 | pass |
| update_blocks_2_31 | octo | 8 | exit 0 | invalid_update | 29 | 6240 | 6560 | 44288 | 3 | pass |
| update_blocks_2_31 | octo-plain | 8 | exit 0 | invalid_update | 27 | 6240 | 6640 | 44288 | 3 | pass |
| twin_map_3 | yrs | 23 | exit 0 | ok | 42 | 6272 | 6704 | 44288 | 3 | pass |
| twin_map_3 | octo | 23 | exit 0 | ok | 45 | 6272 | 6848 | 44288 | 3 | pass |
| twin_map_3 | octo-plain | 23 | exit 0 | ok | 40 | 6272 | 6864 | 44288 | 3 | pass |

## K11 at the transfer and state sizes (64 MiB, 128 MiB), in a child process

Information rows (no pass or fail; the budget is an owner item). Each input is valid lib0 v1: the same bytes go to each engine. The parent writes the bytes to a file and the child reads them, so the child's peak before the decode holds the input once. Growth: the peak after the decode less the peak before (`getrusage` `ru_maxrss`, the high-water mark of the child). `octo`: the default `ReadLimits` (`max_input_bytes` 128 MiB, `max_structs` 2,000,000, `max_clients` 100,000, `max_collection_entries` 10,000,000, `max_any_depth` 128, `max_content_bytes` 1 GiB). `octo-prod`: the candidate production limits (`max_input_bytes` 128 MiB, `max_structs` 1000000, `max_clients` 10000, `max_collection_entries` 2000000, `max_any_depth` 128, `max_content_bytes` 128 MiB). y-octo checks a declared count against these limits before it reads the entries, so a refused input costs no memory. Times are not recorded (the Mac is loaded).

Shapes: `nested_maps_8`: 8 nested `Any` maps that each declare 2^26 entries and hold one, around a string that fills the input (the Task 4b probe of 724 MiB). `nested_maps_8_honest`: the same content with a count of 1 at each level (no false count). `any_array_nulls`: one `Any` array of `null`s (1 byte each). `content_any_nulls`: one item whose content is a list of `null`s (1 byte each). `struct_chain`: one client, many items of one `null`, each to the right of the one before (about 7 bytes each). `text_chain`: the same with a one-character string in each item (a text typed one character at a time, sent with no merge).

| Case | Engine | Bytes | Child exit | Result | y-octo refused by | Peak before MiB | Peak MiB | Growth MiB | Growth / input |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| nested_maps_8, 64 MiB | yrs | 67108864 | exit 0 | invalid_update | - | 70.1 | 646.7 | 576.6 | 9.0 |
| nested_maps_8, 64 MiB | octo | 67108864 | exit 0 | invalid_update | collection_entries | 70.1 | 70.5 | 0.3 | 0.0 |
| nested_maps_8, 64 MiB | octo-prod | 67108864 | exit 0 | invalid_update | collection_entries | 70.1 | 70.5 | 0.3 | 0.0 |
| nested_maps_8, 128 MiB | yrs | 134217728 | exit 0 | invalid_update | - | 134.1 | 1286.7 | 1152.6 | 9.0 |
| nested_maps_8, 128 MiB | octo | 134217728 | exit 0 | invalid_update | collection_entries | 134.1 | 134.5 | 0.3 | 0.0 |
| nested_maps_8, 128 MiB | octo-prod | 134217728 | exit 0 | invalid_update | collection_entries | 134.1 | 134.5 | 0.3 | 0.0 |
| nested_maps_8_honest, 64 MiB | yrs | 67108864 | exit 0 | ok | - | 70.1 | 134.6 | 64.4 | 1.0 |
| nested_maps_8_honest, 64 MiB | octo | 67108864 | exit 0 | ok | - | 70.1 | 134.7 | 64.6 | 1.0 |
| nested_maps_8_honest, 64 MiB | octo-prod | 67108864 | exit 0 | ok | - | 70.1 | 134.7 | 64.6 | 1.0 |
| nested_maps_8_honest, 128 MiB | yrs | 134217728 | exit 0 | ok | - | 134.1 | 262.5 | 128.4 | 1.0 |
| nested_maps_8_honest, 128 MiB | octo | 134217728 | exit 0 | ok | - | 134.1 | 262.7 | 128.6 | 1.0 |
| nested_maps_8_honest, 128 MiB | octo-prod | 134217728 | exit 0 | ok | - | 134.1 | 262.7 | 128.6 | 1.0 |
| any_array_nulls, 64 MiB | yrs | 67108864 | exit 0 | ok | - | 70.1 | 3142.6 | 3072.5 | 48.0 |
| any_array_nulls, 64 MiB | octo | 67108864 | exit 0 | invalid_update | collection_entries | 70.1 | 70.5 | 0.3 | 0.0 |
| any_array_nulls, 64 MiB | octo-prod | 67108864 | exit 0 | invalid_update | collection_entries | 70.1 | 70.5 | 0.3 | 0.0 |
| any_array_nulls, 128 MiB | yrs | 134217728 | exit 0 | ok | - | 134.1 | 6278.6 | 6144.5 | 48.0 |
| any_array_nulls, 128 MiB | octo | 134217728 | exit 0 | invalid_update | collection_entries | 134.1 | 134.5 | 0.3 | 0.0 |
| any_array_nulls, 128 MiB | octo-prod | 134217728 | exit 0 | invalid_update | collection_entries | 134.1 | 134.5 | 0.3 | 0.0 |
| content_any_nulls, 64 MiB | yrs | 67108864 | exit 0 | ok | - | 70.1 | 1606.6 | 1536.5 | 24.0 |
| content_any_nulls, 64 MiB | octo | 67108864 | exit 0 | invalid_update | collection_entries | 70.1 | 70.5 | 0.3 | 0.0 |
| content_any_nulls, 64 MiB | octo-prod | 67108864 | exit 0 | invalid_update | collection_entries | 70.1 | 70.5 | 0.3 | 0.0 |
| content_any_nulls, 128 MiB | yrs | 134217728 | exit 0 | ok | - | 134.1 | 3206.6 | 3072.4 | 24.0 |
| content_any_nulls, 128 MiB | octo | 134217728 | exit 0 | invalid_update | collection_entries | 134.1 | 134.5 | 0.3 | 0.0 |
| content_any_nulls, 128 MiB | octo-prod | 134217728 | exit 0 | invalid_update | collection_entries | 134.1 | 134.5 | 0.3 | 0.0 |
| struct_chain, 64 MiB | yrs | 67108862 | not run | - | - | - | - | - | not run: about 9.6 million items (64 MiB) or 19 million (128 MiB); yrs memory grows with the square of the items (counted rows); a manual 64 MiB probe ended with no result at a peak of about 26 GiB |
| struct_chain, 64 MiB | octo | 67108862 | exit 0 | invalid_update | structs | 70.1 | 70.4 | 0.3 | 0.0 |
| struct_chain, 64 MiB | octo-prod | 67108862 | exit 0 | invalid_update | structs | 70.1 | 70.4 | 0.3 | 0.0 |
| struct_chain, 128 MiB | yrs | 134217726 | not run | - | - | - | - | - | not run: about 9.6 million items (64 MiB) or 19 million (128 MiB); yrs memory grows with the square of the items (counted rows); a manual 64 MiB probe ended with no result at a peak of about 26 GiB |
| struct_chain, 128 MiB | octo | 134217726 | exit 0 | invalid_update | structs | 134.1 | 134.4 | 0.3 | 0.0 |
| struct_chain, 128 MiB | octo-prod | 134217726 | exit 0 | invalid_update | structs | 134.1 | 134.4 | 0.3 | 0.0 |

### Counted cases: just under a y-octo limit, and yrs chains that fit in memory

The child builds the bytes (no file), so the peak before holds the input and its build buffer. A chain item takes about 7 input bytes and an entry 1 byte. The split cases: `split_by_deletes` n is one string item of 2n+1 characters and a delete set of n ranges of length 1 inside it (the document gets about 2n structs); `split_by_origins` n is the same item and n one-character items of another client whose left origins are inside it (the document gets about 3n structs). y-octo charges these splits to its integration step budget (32 x `max_structs`), not to `max_structs`; `integration:integration_steps` in the refused column is a refusal by that budget after the decode passed, and the memory of the row is what the apply used before it.

| Case | Engine | Bytes | Child exit | Result | y-octo refused by | Peak before MiB | Peak MiB | Growth MiB | Growth / input |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| text_chain, 10000 | yrs | 59878 | exit 0 | ok | - | 6.3 | 80.0 | 73.7 | 1290.7 |
| text_chain, 10000 | octo | 59878 | exit 0 | ok | - | 6.3 | 11.0 | 4.7 | 82.4 |
| text_chain, 10000 | octo-prod | 59878 | exit 0 | ok | - | 6.3 | 11.0 | 4.7 | 82.4 |
| text_chain, 20000 | yrs | 123494 | exit 0 | ok | - | 6.5 | 295.8 | 289.3 | 2456.3 |
| text_chain, 20000 | octo | 123494 | exit 0 | ok | - | 6.5 | 14.4 | 7.9 | 66.9 |
| text_chain, 20000 | octo-prod | 123494 | exit 0 | ok | - | 6.5 | 14.3 | 7.9 | 66.7 |
| text_chain, 39800 | yrs | 262094 | exit 0 | ok | - | 6.7 | 1031.1 | 1024.4 | 4098.3 |
| text_chain, 39800 | octo | 262094 | exit 0 | ok | - | 6.7 | 21.0 | 14.2 | 57.0 |
| text_chain, 39800 | octo-prod | 262094 | exit 0 | ok | - | 6.7 | 21.0 | 14.3 | 57.1 |
| text_chain, 999999 | yrs | 6983487 | not run | - | - | - | - | - | not run: by the square rule of the rows above, about 650 GiB |
| text_chain, 999999 | octo | 6983487 | exit 0 | ok | - | 21.6 | 364.5 | 342.9 | 51.5 |
| text_chain, 999999 | octo-prod | 6983487 | exit 0 | ok | - | 21.6 | 364.5 | 342.9 | 51.5 |
| struct_chain, 10000 | yrs | 59878 | exit 0 | ok | - | 6.3 | 1231.7 | 1225.4 | 21458.3 |
| struct_chain, 10000 | octo | 59878 | exit 0 | ok | - | 6.3 | 11.3 | 5.0 | 86.7 |
| struct_chain, 10000 | octo-prod | 59878 | exit 0 | ok | - | 6.3 | 11.3 | 4.9 | 86.5 |
| struct_chain, 20000 | yrs | 123494 | exit 0 | ok | - | 6.5 | 4765.9 | 4759.4 | 40411.8 |
| struct_chain, 20000 | octo | 123494 | exit 0 | ok | - | 6.5 | 14.8 | 8.3 | 70.6 |
| struct_chain, 20000 | octo-prod | 123494 | exit 0 | ok | - | 6.5 | 14.8 | 8.3 | 70.6 |
| struct_chain, 39800 | yrs | 262094 | not run | - | - | - | - | - | not run: by the square rule, about 18 GiB (a manual probe of 40,000 items, 263,494 bytes: a peak of 18.3 GiB) |
| struct_chain, 39800 | octo | 262094 | exit 0 | ok | - | 6.7 | 21.9 | 15.2 | 60.8 |
| struct_chain, 39800 | octo-prod | 262094 | exit 0 | ok | - | 6.7 | 21.9 | 15.2 | 60.7 |
| struct_chain, 999999 | yrs | 6983487 | not run | - | - | - | - | - | not run: by the square rule of the rows above, about 11 TiB |
| struct_chain, 999999 | octo | 6983487 | exit 0 | ok | - | 21.6 | 384.1 | 362.5 | 54.4 |
| struct_chain, 999999 | octo-prod | 6983487 | exit 0 | ok | - | 21.6 | 384.0 | 362.4 | 54.4 |
| struct_chain, 1999999 | yrs | 13983487 | not run | - | - | - | - | - | not run: by the square rule of the rows above, about 45 TiB |
| struct_chain, 1999999 | octo | 13983487 | exit 0 | ok | - | 34.9 | 756.9 | 721.9 | 54.1 |
| struct_chain, 1999999 | octo-prod | 13983487 | exit 0 | invalid_update | structs | 34.9 | 35.2 | 0.3 | 0.0 |
| content_any_nulls, 999990 | yrs | 1000004 | exit 0 | ok | - | 8.1 | 31.4 | 23.3 | 24.5 |
| content_any_nulls, 999990 | octo | 1000004 | exit 0 | ok | - | 8.1 | 42.2 | 34.2 | 35.8 |
| content_any_nulls, 999990 | octo-prod | 1000004 | exit 0 | ok | - | 8.1 | 42.2 | 34.2 | 35.8 |
| content_any_nulls, 1999990 | yrs | 2000004 | exit 0 | ok | - | 11.9 | 58.1 | 46.2 | 24.2 |
| content_any_nulls, 1999990 | octo | 2000004 | exit 0 | ok | - | 11.9 | 73.6 | 61.7 | 32.3 |
| content_any_nulls, 1999990 | octo-prod | 2000004 | exit 0 | ok | - | 11.9 | 73.6 | 61.7 | 32.3 |
| content_any_nulls, 9999990 | yrs | 10000005 | exit 0 | ok | - | 25.2 | 254.5 | 229.3 | 24.0 |
| content_any_nulls, 9999990 | octo | 10000005 | exit 0 | ok | - | 25.2 | 333.0 | 307.8 | 32.3 |
| content_any_nulls, 9999990 | octo-prod | 10000005 | exit 0 | invalid_update | collection_entries | 25.2 | 25.6 | 0.3 | 0.0 |
| any_array_nulls, 999990 | yrs | 1000006 | exit 0 | ok | - | 8.1 | 54.3 | 46.2 | 48.5 |
| any_array_nulls, 999990 | octo | 1000006 | exit 0 | ok | - | 8.1 | 42.2 | 34.2 | 35.8 |
| any_array_nulls, 999990 | octo-prod | 1000006 | exit 0 | ok | - | 8.1 | 42.2 | 34.2 | 35.8 |
| any_array_nulls, 1999990 | yrs | 2000006 | exit 0 | ok | - | 11.9 | 103.9 | 92.0 | 48.2 |
| any_array_nulls, 1999990 | octo | 2000006 | exit 0 | ok | - | 11.9 | 73.6 | 61.7 | 32.3 |
| any_array_nulls, 1999990 | octo-prod | 2000006 | exit 0 | ok | - | 11.9 | 73.6 | 61.7 | 32.3 |
| any_array_nulls, 9999990 | yrs | 10000007 | exit 0 | ok | - | 25.2 | 483.5 | 458.2 | 48.0 |
| any_array_nulls, 9999990 | octo | 10000007 | exit 0 | ok | - | 25.2 | 333.0 | 307.8 | 32.3 |
| any_array_nulls, 9999990 | octo-prod | 10000007 | exit 0 | invalid_update | collection_entries | 25.2 | 25.6 | 0.3 | 0.0 |
| split_by_deletes, 10000 | yrs | 51760 | exit 0 | ok | - | 6.3 | 11.9 | 5.6 | 113.0 |
| split_by_deletes, 10000 | octo | 51760 | exit 0 | ok | - | 6.3 | 11.2 | 5.0 | 100.3 |
| split_by_deletes, 10000 | octo-prod | 51760 | exit 0 | ok | - | 6.3 | 11.2 | 5.0 | 100.3 |
| split_by_deletes, 100000 | yrs | 591761 | exit 0 | ok | - | 6.9 | 51.6 | 44.6 | 79.1 |
| split_by_deletes, 100000 | octo | 591761 | exit 0 | ok | - | 6.9 | 48.2 | 41.2 | 73.1 |
| split_by_deletes, 100000 | octo-prod | 591761 | exit 0 | ok | - | 6.9 | 48.2 | 41.3 | 73.1 |
| split_by_deletes, 150000 | yrs | 891761 | exit 0 | ok | - | 7.3 | 73.4 | 66.1 | 77.7 |
| split_by_deletes, 150000 | octo | 891761 | exit 0 | ok | - | 7.3 | 72.8 | 65.5 | 77.0 |
| split_by_deletes, 150000 | octo-prod | 891761 | exit 0 | invalid_update | integration:integration_steps | 7.3 | 42.4 | 35.1 | 41.2 |
| split_by_origins, 10000 | yrs | 81761 | exit 0 | ok | - | 6.3 | 153.9 | 147.6 | 1892.5 |
| split_by_origins, 10000 | octo | 81761 | exit 0 | ok | - | 6.3 | 14.4 | 8.1 | 103.8 |
| split_by_origins, 10000 | octo-prod | 81761 | exit 0 | ok | - | 6.3 | 14.4 | 8.1 | 103.6 |
| split_by_origins, 30000 | yrs | 261762 | exit 0 | ok | - | 6.5 | 1087.8 | 1081.2 | 4331.3 |
| split_by_origins, 30000 | octo | 261762 | exit 0 | ok | - | 6.5 | 28.8 | 22.3 | 89.3 |
| split_by_origins, 30000 | octo-prod | 261762 | exit 0 | ok | - | 6.5 | 29.2 | 22.6 | 90.6 |
| split_by_origins, 150000 | yrs | 1341762 | not run | - | - | - | - | - | not run: upper estimate by the square rule, about 27 GiB (the rows above grow about with the square: x7.3 for x3 items, an exponent of about 1.8) |
| split_by_origins, 150000 | octo | 1341762 | exit 0 | ok | - | 8.8 | 100.0 | 91.2 | 71.3 |
| split_by_origins, 150000 | octo-prod | 1341762 | exit 0 | ok | - | 8.8 | 99.9 | 91.0 | 71.2 |
| split_by_origins, 999998 | yrs | 8991744 | not run | - | - | - | - | - | not run: upper estimate by the square rule, about 1.2 TiB (measured growth: x7.3 for x3 items) |
| split_by_origins, 999998 | octo | 8991744 | exit 0 | invalid_update | integration:integration_steps | 16.8 | 476.7 | 459.8 | 53.6 |
| split_by_origins, 999998 | octo-prod | 8991744 | exit 0 | invalid_update | integration:integration_steps | 16.8 | 471.0 | 454.1 | 53.0 |

### Honest edits inside one long text item (the integration step budget)

Run note (Task 4d fix round 3): `yjs-2d3 edits` made this table alone, and it was put in this file. The other tables of this file are from the earlier run of `engines` (fix round 2); they were not run again.

The child applies a base state first (not measured): one string item of n characters (a long pasted text). Then it applies one client update of another client with k one-character inserts, spread evenly in the item from its start, each with a left origin inside it (a client that typed at k places, then sent its diff in one update). The inserts have left origins only; a Yjs client also sends a right origin, and from the code the step cost is the same. Bytes: the update only. Peak before: after the base. y-octo charges each split to its integration step budget (32 x `max_structs`: 32,000,000 for `octo-prod`, 64,000,000 for `octo`) at about 1 step for each KiB of the part that it splits, so in this order (from the start of the item to its end, the worst measured order) the cost of the update is about n x k / 2,048 steps and does not depend on its size. From the code, the reverse order costs about 2 x n / 1,024 steps (not measured). `integration_steps` in the refused column: a refusal by that budget.

| Case | Engine | Bytes | Child exit | Result | y-octo refused by | Peak before MiB | Peak MiB | Growth MiB | Growth / input |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 1000000 characters, 1000 edits | yrs | 6990 | exit 0 | ok | - | 9.6 | 13.0 | 3.4 | 508.6 |
| 1000000 characters, 1000 edits | octo | 6990 | exit 0 | ok | - | 9.7 | 11.8 | 2.1 | 314.1 |
| 1000000 characters, 1000 edits | octo-prod | 6990 | exit 0 | ok | - | 9.7 | 12.2 | 2.5 | 375.0 |
| 1000000 characters, 3000 edits | yrs | 20957 | exit 0 | ok | - | 9.7 | 13.4 | 3.7 | 183.7 |
| 1000000 characters, 3000 edits | octo | 20957 | exit 0 | ok | - | 9.8 | 13.1 | 3.3 | 165.7 |
| 1000000 characters, 3000 edits | octo-prod | 20957 | exit 0 | ok | - | 9.8 | 12.8 | 3.0 | 151.7 |
| 1000000 characters, 10000 edits | yrs | 69841 | exit 0 | ok | - | 10.7 | 17.6 | 6.9 | 103.7 |
| 1000000 characters, 10000 edits | octo | 69841 | exit 0 | ok | - | 10.8 | 16.1 | 5.3 | 80.0 |
| 1000000 characters, 10000 edits | octo-prod | 69841 | exit 0 | ok | - | 10.8 | 16.1 | 5.4 | 80.5 |
| 1000000 characters, 50000 edits | yrs | 349182 | exit 0 | ok | - | 10.7 | 35.8 | 25.2 | 75.5 |
| 1000000 characters, 50000 edits | octo | 349182 | exit 0 | ok | - | 10.7 | 37.4 | 26.7 | 80.3 |
| 1000000 characters, 50000 edits | octo-prod | 349182 | exit 0 | ok | - | 10.7 | 37.4 | 26.7 | 80.2 |
| 1000000 characters, 70000 edits | yrs | 488828 | exit 0 | ok | - | 10.7 | 44.5 | 33.9 | 72.7 |
| 1000000 characters, 70000 edits | octo | 488828 | exit 0 | ok | - | 10.7 | 48.6 | 37.9 | 81.2 |
| 1000000 characters, 70000 edits | octo-prod | 488828 | exit 0 | invalid_update | integration_steps | 10.7 | 57.4 | 46.7 | 100.1 |
| 10000000 characters, 1000 edits | yrs | 7794 | exit 0 | ok | - | 35.4 | 74.3 | 38.9 | 5234.3 |
| 10000000 characters, 1000 edits | octo | 7794 | exit 0 | ok | - | 35.4 | 55.6 | 20.2 | 2713.8 |
| 10000000 characters, 1000 edits | octo-prod | 7794 | exit 0 | ok | - | 35.4 | 55.6 | 20.2 | 2713.8 |
| 10000000 characters, 3000 edits | yrs | 23372 | exit 0 | ok | - | 35.5 | 78.8 | 43.3 | 1941.8 |
| 10000000 characters, 3000 edits | octo | 23372 | exit 0 | ok | - | 35.5 | 58.7 | 23.2 | 1040.3 |
| 10000000 characters, 3000 edits | octo-prod | 23372 | exit 0 | ok | - | 35.5 | 58.7 | 23.2 | 1040.3 |
| 10000000 characters, 6000 edits | yrs | 46737 | exit 0 | ok | - | 35.5 | 78.7 | 43.2 | 968.6 |
| 10000000 characters, 6000 edits | octo | 46737 | exit 0 | ok | - | 35.6 | 58.5 | 23.0 | 515.0 |
| 10000000 characters, 6000 edits | octo-prod | 46737 | exit 0 | ok | - | 35.6 | 58.5 | 22.9 | 514.6 |
| 10000000 characters, 7000 edits | yrs | 54526 | exit 0 | ok | - | 35.6 | 77.7 | 42.1 | 810.1 |
| 10000000 characters, 7000 edits | octo | 54526 | exit 0 | ok | - | 35.6 | 59.9 | 24.3 | 467.2 |
| 10000000 characters, 7000 edits | octo-prod | 54526 | exit 0 | invalid_update | integration_steps | 35.6 | 53.5 | 17.9 | 343.7 |
| 10000000 characters, 10000 edits | yrs | 77893 | exit 0 | ok | - | 35.6 | 79.6 | 44.0 | 591.9 |
| 10000000 characters, 10000 edits | octo | 77893 | exit 0 | ok | - | 35.7 | 60.1 | 24.4 | 328.8 |
| 10000000 characters, 10000 edits | octo-prod | 77893 | exit 0 | invalid_update | integration_steps | 35.7 | 45.6 | 10.0 | 134.2 |
| 100000000 characters, 300 edits | yrs | 2400 | exit 0 | ok | - | 292.9 | 669.7 | 376.9 | 164652.4 |
| 100000000 characters, 300 edits | octo | 2400 | exit 0 | ok | - | 292.9 | 484.7 | 191.8 | 83776.9 |
| 100000000 characters, 300 edits | octo-prod | 2400 | exit 0 | ok | - | 292.9 | 484.7 | 191.8 | 83776.9 |
| 100000000 characters, 600 edits | yrs | 4793 | exit 0 | ok | - | 292.9 | 678.2 | 385.3 | 84288.9 |
| 100000000 characters, 600 edits | octo | 4793 | exit 0 | ok | - | 292.9 | 490.5 | 197.6 | 43221.2 |
| 100000000 characters, 600 edits | octo-prod | 4793 | exit 0 | ok | - | 292.9 | 490.3 | 197.4 | 43180.2 |
| 100000000 characters, 1000 edits | yrs | 7985 | exit 0 | ok | - | 292.9 | 685.4 | 392.5 | 51542.4 |
| 100000000 characters, 1000 edits | octo | 7985 | exit 0 | ok | - | 292.9 | 497.1 | 204.1 | 26807.4 |
| 100000000 characters, 1000 edits | octo-prod | 7985 | exit 0 | invalid_update | integration_steps | 292.9 | 339.0 | 46.1 | 6052.9 |

### Real data with the candidate production limits (`octo-prod`)

Each struct and each entry takes at least 1 input byte, so an input under 1000000 bytes (the 256 KiB update limit included) can never be over `max_structs` or `max_collection_entries` of `octo-prod`. The S5 rows are at most 72,692 bytes. The integration step budget is a second refusal path that these rows do not test: its cost comes from the length of the items that an update splits, not from the size of the update (the honest edit table above).

| Input | octo-prod apply |
| --- | --- |
| S3/S4 workbook state (50000 cells, 17001915 bytes) | pass |
| fixture text: each update, then the full state | pass |
| fixture calc: each update, then the full state | pass |
| fixture boards: each update, then the full state | pass |

## tinycld client updates (fixtures/, JavaScript yjs 13.6.33 and @tiptap/y-tiptap 3.0.9)

Each fixture holds the updates of each local transaction of two clients (V1, `doc.on('update')`), the full state (`Y.encodeStateAsUpdate`) and what JavaScript reads. A read compares the canonical form of js/canon.cjs: the XML tree (tags, attributes, text with formats), the map JSON, and the state vector.

| Case | Engine | Result |
| --- | --- | --- |
| text client updates one by one | yrs | pass |
| text client full state (encodeStateAsUpdate) | yrs | pass |
| text merge of the client updates | yrs | pass |
| text encode, then load again in the same engine | yrs | pass |
| text encode, then load in octo | yrs | pass |
| text XML string equals Yjs toString() (info) | yrs | FAIL: differs for prosemirror at char 9: got `<heading textAlign="center" level="2">Quarterly plan ✓ 😀</he` want `<heading level="2" textAlign="center">Quarterly plan ✓ 😀</he` |
| text client updates one by one | octo | pass |
| text client full state (encodeStateAsUpdate) | octo | pass |
| text merge of the client updates | octo | pass |
| text encode, then load again in the same engine | octo | pass |
| text encode, then load in yrs | octo | pass |
| text XML string equals Yjs toString() (info) | octo | pass |
| calc client updates one by one | yrs | pass |
| calc client full state (encodeStateAsUpdate) | yrs | pass |
| calc merge of the client updates | yrs | pass |
| calc encode, then load again in the same engine | yrs | pass |
| calc encode, then load in octo | yrs | pass |
| calc XML string equals Yjs toString() (info) | yrs | pass |
| calc client updates one by one | octo | pass |
| calc client full state (encodeStateAsUpdate) | octo | pass |
| calc merge of the client updates | octo | pass |
| calc encode, then load again in the same engine | octo | pass |
| calc encode, then load in yrs | octo | pass |
| calc XML string equals Yjs toString() (info) | octo | pass |
| boards client updates one by one | yrs | pass |
| boards client full state (encodeStateAsUpdate) | yrs | pass |
| boards merge of the client updates | yrs | pass |
| boards encode, then load again in the same engine | yrs | pass |
| boards encode, then load in octo | yrs | pass |
| boards XML string equals Yjs toString() (info) | yrs | pass |
| boards client updates one by one | octo | pass |
| boards client full state (encodeStateAsUpdate) | octo | pass |
| boards merge of the client updates | octo | pass |
| boards encode, then load again in the same engine | octo | pass |
| boards encode, then load in yrs | octo | pass |
| boards XML string equals Yjs toString() (info) | octo | pass |
| text V2 state (encodeStateAsUpdateV2) is refused, not misread | yrs | FAIL: the V2 bytes (633 bytes) applied as V1 with no error: state vector {}, pending true, full state 27 bytes, prosemirror read 2 chars |
| text V2 state (encodeStateAsUpdateV2) is refused, not misread | octo | pass |
| an `Any` integer of 2^40 (tag 125, a 41-bit varInt) in a map value applies and reads back | yrs | pass |
| an `Any` integer of 2^40 (tag 125, a 41-bit varInt) in a map value applies and reads back | octo | pass |
| an `Any` float32 of 2^40 (tag 124: JavaScript Yjs writes 2^40 so) in a map value reads back | yrs | pass |
| an `Any` float32 of 2^40 (tag 124: JavaScript Yjs writes 2^40 so) in a map value reads back | octo | FAIL: map m: got "{\"k\":1099511600000}", want "{\"k\":1099511627776}" |
| an update whose item has a value (not a type) as its parent: applied in full as Yjs does, or refused with no partial change | yrs | FAIL: refused (invalid_update), but the document keeps a part of the update |
| an update whose item has a value (not a type) as its parent: applied in full as Yjs does, or refused with no partial change | octo | pass |
| an update whose last item has its two origins in two different lists: refused with no partial change (or applied) | yrs | pass |
| an update whose last item has its two origins in two different lists: refused with no partial change (or applied) | octo | pass |
| boards awareness join then leave (JS y-protocols bytes) | yrs | pass |
| boards awareness join then leave (JS y-protocols bytes) | octo | pass |

## JavaScript yjs reads each engine's encoded state

| Fixture | Engine | JS result | Roots that differ | State vector | Pending in JS | Verdict |
| --- | --- | --- | --- | --- | --- | --- |
| boards | octo | ok | - | equal | no | pass |
| calc | octo | ok | - | equal | no | pass |
| text | octo | ok | - | equal | no | pass |
| boards | yrs | ok | - | equal | no | pass |
| calc | yrs | ok | - | equal | no | pass |
| text | yrs | ok | - | equal | no | pass |

## Summary

5 rows fail, by cause:

- 2 row(s): K9: the restore made by a yrs peer gives the order ABCX; JavaScript gives XABC (both converge). Rows: K9 order equals JavaScript Yjs (XABC; the restore is made by the peer engine) (yrs); K9 order equals JavaScript Yjs (XABC; the restore is made by the peer engine) (octo server, yrs peers).
- 1 row(s): V2 bytes apply as V1 with no error (kept as pending), not refused. Rows: text V2 state (encodeStateAsUpdateV2) is refused, not misread (yrs).
- 1 row(s): y-octo's `Serialize` of `Any::Float32` writes the shortest float32 text, so a large float32 (2^40 as Yjs writes it) reads back rounded through serde (the encoded bytes keep the value). Rows: an `Any` float32 of 2^40 (tag 124: JavaScript Yjs writes 2^40 so) in a map value reads back (octo).
- 1 row(s): an update that decodes but fails during integration: refused, and a part of it stays in the document. Rows: an update whose item has a value (not a type) as its parent: applied in full as Yjs does, or refused with no partial change (yrs).

1 information rows are not `pass` (search reads the canonical tree, not the XML string; yrs `get_string` differs from Yjs `toString()` in two ways: it keeps the case of a tag name where Yjs writes it in lower case, `bulletList` against `bulletlist`, and it writes the attributes in the order of a `HashMap`, which changes from run to run, so the first difference moves between runs): text XML string equals Yjs toString() (info) (yrs).

## API fit: the plan's server needs against each engine's public API

Each engine is graded by its own public API. The column "Wrapper work" lists what a server crate must add on top:
for yrs, a change to `ferrobase-yjs` (`crates/ferrobase-yjs/src/doc.rs`, which today gives apply, encode, state
vector, pending, load and merge only); for y-octo, a new wrapper crate with the same functions (the spike's `Octo`
in `engine.rs` is a prototype of it). Paths: yrs = `vendor/yrs/src/` (0.28.2 + local changes); y-octo =
`y-octo-0.5.0/src/` (crates.io 0.5.0, with `y-octo-core` 0.2.0; the spike builds the copies of `spike/vendor/` with
the spike patches (a) and (b), `spike/vendor/README.md`). "run" = exercised by the checks above. In the
spike both engines read through a copy of the full state (`Yrs::reader`, `Octo::reader` in `engine.rs`), so a read
never types a root of the server document.

| Need | yrs | y-octo | Wrapper work |
| --- | --- | --- | --- |
| Apply update V1 | yes: `Update::decode_v1` + `TransactionMut::apply_update`, through `YDoc::apply` (doc.rs:110), run | yes: `Doc::apply_update_from_binary_v1_with_origin_and_limits` (doc/document/mod.rs:594) with `ReadLimits`, run. On an integration error the structs already applied stay committed (doc comment of `apply_update_from_binary_v1`, doc/document/mod.rs:538-542); K6 (decode errors) changed nothing. The spike's `Octo::apply` poisons the document when the update decodes but the apply fails (the split-origins row), so a partial apply is never read; no cost on success. yrs: `TransactionMut::apply_update` also keeps a part of an update that it refuses (the value-parent row, which JavaScript and y-octo apply in full); `YDoc` poisons only on a panic | yrs: `YDoc::apply` needs the same poison on an error after the decode. y-octo: new wrapper (size check, limits, catch and poison, poison after an integration error, error codes) |
| State vector | yes: `ReadTxn::state_vector`, through `YDoc::state_vector` (doc.rs:142), run | yes: `Doc::get_state_vector` (doc/document/mod.rs:1615) + `StateVector::encode_v1`, run | yrs: none. y-octo: new wrapper |
| Diff from a state vector, pending kept | yes: `encode_state_as_update_v1(&sv)`, through `YDoc::encode_diff` (doc.rs:131), run (K1, K9) | yes: `Doc::encode_state_as_update_v1` (doc/document/mod.rs:1533), run (K1, K9); K2 shows the full state keeps the pending update (same function, empty state vector) | yrs: none. y-octo: new wrapper |
| Full-state encode | yes, through `YDoc::encode_state`, run | yes: `Doc::encode_update_v1` (doc/document/mod.rs:1529), run | yrs: none. y-octo: new wrapper |
| Merge updates | yes: `merge_updates_v1` (alt.rs:15), through `ferrobase_yjs::merge_updates`, run (K5, fixtures) | yes: `merge_updates_v1_with_limits` (doc/utils.rs:50) then `Update::encode_v1`, run (K5, fixtures) | yrs: none. y-octo: new wrapper |
| Read Text / XmlFragment / Map (search text) | yes: `Doc::get_or_insert_text` / `_xml_fragment` / `_map` (doc.rs:230, :293, :251), `GetString`, `XmlFragment::children` (types/xml.rs:1064), `Xml::attributes` (types/xml.rs:1039), `Text::diff` (types/text.rs:420), `ToJson` (types/mod.rs:1054), run. `get_string` of an element does not match Yjs `toString()` (attribute order of a HashMap; see the fixture rows); the canonical tree matches | yes: `Doc::get_or_create_text` + `Text::to_string`, `get_or_create_xml_fragment` + `XMLFragment::iter`, `XMLElement::attributes` (doc/types/xml.rs:595, sorted), `XMLText::to_delta`, `Map` `Serialize` (doc/types/map.rs:229), `to_xml_string` (doc/types/xml.rs:484, Yjs `toString()` form), run. The read-only `ReadDoc` (doc/read/mod.rs:376) reads text, map and array of a full update but no XML | yrs: `ferrobase-yjs` gives no read and re-exports no yrs type; add read functions (a reader copy, as the spike does, or a read transaction). y-octo: the same read functions in the new wrapper |
| Observe changed root names (spec 11.2 step 3) | yes: `Doc::observe_after_transaction` (doc.rs:329, by the `define_doc_observer` macro, :73) gives the `TransactionMut`; `TransactionMut::changed_parent_types` (transaction.rs:628) lists the changed types; `Branch::id` (branch.rs:245) gives `BranchID::Root(name)` for a root. A nested type needs a walk to its root (not checked). Not run | yes: `Doc::subscribe` (doc/document/mod.rs:1172) gives a `CommitEvent` whose `changed: Vec<ChangedType>` holds `TypeIdentity::Root(name)` or an item id, with `ancestors` up to the root (doc/transaction/mod.rs:297-331); delivered after the document unlocks. Not run | yrs: `YDoc` owns its `yrs::Doc` and exposes no observer; add one (or return the changed roots from `apply`). y-octo: the same in the new wrapper |
| Set the client id | yes: `Options::client_id` (`ClientID::new`; a release build masks ids >= 2^53, task-1 report), run | yes: `DocOptions::from_identity(client_id, guid)` (doc/document/mod.rs:123), run | yrs: none (`SERVER_CLIENT_ID`). y-octo: new wrapper |
| GC on | yes: `skip_gc: false`, run (K1: the deleted content is gone) | yes: `DocOptions::auto_gc(true)` (doc/document/mod.rs:141; the default), `Doc::gc` (:1626), run (K1) | none |
| UTF-16 offsets | yes: `OffsetKind::Utf16`, run (UTF-16 row: insert, format and remove at offsets after `😀`) | yes: offsets are UTF-16 units (README "Editor integration"), run (UTF-16 row) | none (the server does not edit text) |
| Awareness | yes: `yrs::sync::Awareness` (`apply_update`, `state`), run (K10, JS bytes) | yes: `Awareness` (doc/awareness.rs:145 `apply_update_v1`, `get_states`, `encode_update`), run (K10, JS bytes). Remote states for the local id are never stored (doc/awareness.rs doc); the server has no local state | none in the document wrapper (awareness is not part of `YDoc`) |
| Snapshots | not needed: the spec stores a full encoded state, never a `yrs::Snapshot` (docs/specs/2026-12-17-sync-2d-design.md:410, ruling 22 at :982) | not needed; y-octo has `revert_update_v1` (doc/document/mod.rs:1775), not a Yjs snapshot | none |
| Update V2 | has V2 (`decode_v2`, `merge_updates_v2`); not needed (tinycld sends V1). The V1 decode accepts V2 bytes with no error (fixture row): it does not fail closed | V1 only ("Update V2 encoding and decoding" is in development, README); refuses V2 bytes, run | yrs: a V2 refusal, if wanted, is new wrapper code. y-octo: none |
| Bounds on decode (counts, depth, sizes) | depth (local change 2 of vendor/yrs) and a count reservation capped by the remaining input (local change 4; K11 green, at most 44 MiB at the 262,144-byte update limit; it grows with the input size and the depth) | `ReadLimits` (doc/read/limits.rs: input bytes, structs, clients, entries, depth 128, content bytes) and an integration step budget; preallocation capped by `HASHMAP_SAFE_CAPACITY` (doc/codec/update.rs:452-597); also on the plain apply path | yrs: done in `vendor/yrs` (change 4); the caller keeps its size limit on each input. y-octo: pass `ReadLimits` |
| Numbers in formats and embeds (JSON text) with the workspace's `serde_json/arbitrary_precision` | yes after local change 1 of vendor/yrs (K7) | yes after spike patch (b) (`visit_map` of `Any`'s `Deserialize`, doc/codec/any.rs); unpatched 0.5.0 keeps the private number map and writes it back (K7, text fixture, JS check: red before the patch). Unpatched, without the feature, `visit_i64` gives `Any::BigInt64` (tag 122, a JavaScript BigInt) for a negative integer (from source, not run) | yrs: none. y-octo: patch (b) in the vendored copy |
| `Any` integers above 32 bits (lib0 tag 125, 53 bits) | yes (i64) | yes after spike patch (a) (y-octo-core `decode_any_scalar`, y-octo `Any::read`): `Any::Float64`, written back as tag 123; unpatched 0.5.0 refuses them (`varint_too_large`, S5 row 3) | y-octo: patch (a) in the vendored copies |
| A large `Any` float32 (tag 124) read through serde | yes (yrs reads a float32 into an f64) | no: `Serialize` of `Any::Float32` (doc/codec/any.rs, `serialize_f32`) writes the shortest float32 text, so 2^40 reads back as 1099511600000 (float32 row). The encoded bytes keep the value | y-octo: a third change (serialize a float32 as an f64), or no serde read of values |
| Panic boundary | `YDoc` catches and poisons (`crates/ferrobase-yjs/src/doc.rs`) | y-octo marks a document poisoned after a panic inside `transact_mut` (doc/document/mod.rs:1109); the spike's `Octo` catches and poisons (engine.rs) | yrs: none. y-octo: new wrapper |
| Unsafe | 72 lines with `unsafe` in `vendor/yrs/src` (VENDORED.md) | `#![forbid(unsafe_code)]` in y-octo (lib.rs:1) and y-octo-core (lib.rs:2); 0 lines with `unsafe` | none |

## Open items for the owner (Task 4b review)

1. y-octo patch (a) writes an integer above 32 bits back as a float64 (tag 123). JavaScript reads the same number,
   but the bytes differ from Yjs (a float32 when it is exact, else a float64) and from the Go server (a varInt). A
   byte check (a fingerprint) of a re-encoded wide integer would differ.
2. y-octo `Serialize` of `Any::Float32` rounds a large float32 in a serde read: 2^40 from a JavaScript client reads
   back as 1099511600000 (the float32 row). If y-octo is chosen, a third y-octo change is needed; it is not approved.
3. yrs change 4 does not bound the decode memory of the 64 MiB transfer and the 128 MiB state inputs (section "K11 at
   the transfer and state sizes"): 8 nested maps with false counts grow it by 9 times the input; honest dense content
   by 24 times (`content_any_nulls`) or 48 times (`any_array_nulls`) the input. yrs has no count limit. y-octo refuses
   each of these inputs before it allocates (`ReadLimits`), but its default limits permit about 722 MiB for 2 million
   structs and 308 MiB for 10 million entries in an input of 10 to 14 MB. A production `ReadLimits` with smaller
   counts is necessary (candidate `octo-prod`).
8. yrs grows its memory with the square of the number of items in one chain of one client (counted rows:
   `struct_chain` 10,000 items, 59,878 bytes: about 1.2 GiB; 20,000 items: about 4.7 GiB; `text_chain` 39,800 items,
   262,094 bytes, under the update limit: 1,024 MiB). From the code: at the commit, `ClientBlockList::squash_left`
   (vendor/yrs/src/block_store.rs:222) merges the chain from right to left; each step appends a clone of the merged
   content on its right (`ItemContent::try_squash`, block.rs:2124-2139), and the merged blocks are dropped only after
   the loop. The input of this case is under the 256 KiB update limit, so the limit does not stop it. y-octo grows
   linearly (about 380 bytes for each struct). If yrs is chosen, a vendored change to the squash is necessary.
4. yrs refuses a Yjs-valid update (an item whose parent is a value; JavaScript Yjs 13.6.33 and y-octo apply it) and
   keeps a part of it (the value-parent row). If yrs is chosen, `YDoc::apply` needs a poison on any error after the
   decode.
5. The S4 writer connection has a WAL hook that replaces SQLite's auto-checkpoint with a timed copy of the same work
   (a PASSIVE checkpoint at `wal_autocheckpoint` frames). `ferrobase-data` has no WAL hook of its own.
6. The spike's `Octo` re-checks a failed apply with the public decoder; y-octo's apply uses the same decoder with
   another sink (`decode_batch_v1_with_limits`, not public). A production wrapper must close that gap (a public batch
   decode, or a poison on every error after the size check).
7. Four sites of yrs change 4 (2: the blocks of a client; 4: an `Any` array; 5: the JSON content; 6: the `Any`
   content) are `Vec` reservations. K11 measures resident memory, which does not count an unwritten reservation, so
   with one of these caps removed K11 stays green. These four sites rest on code reading only: an open proof gap. A
   test needs a counting global allocator, which is `unsafe` code; no `unsafe` is allowed without the owner's approval.

## Update format of tinycld (read from source, no V2)

tinycld sends and stores Yjs Update V1 only:
- Client sync (core): `tinycld/core/lib/realtime/client.ts:123` `doc.on('update')` (the V1 event; the V2 event is
  `'updateV2'`), `:291` and `:363` `Y.applyUpdate`, `:271` `writeSyncStep1`, `:326`/`:359` `readSyncMessage`,
  `:376-378` `Y.encodeStateVectorFromUpdate`, `Y.encodeStateAsUpdate`, `Y.decodeUpdate`.
- y-protocols 1.0.7 sync: `node_modules/y-protocols/sync.js:50` `Y.encodeStateVector`, `:61` `Y.encodeStateAsUpdate`,
  `:84` `Y.applyUpdate` (V1).
- Editors: `text/tinycld/text/webview-editor/source/Editor.tsx:330` `doc.on('update')`, `:338`/`:476` `Y.applyUpdate`;
  `tinycld/core/lib/editor/rich/yjs-webview-host.ts:59` `doc.on('update')`, `:70` `Y.encodeStateAsUpdate`, `:92`
  `Y.applyUpdate`; `tinycld/core/lib/editor/rich/webview/source/Editor.tsx:407`/`:463` `Y.applyUpdate`, `:448`
  `doc.on('update')`.
- Go server: `tinycld/core/server/yjsdoc/runtime.go:200` `ycrdt.ApplyUpdate`, `:222` `ycrdt.EncodeStateAsUpdate`
  (skyterra/y-crdt `merge.go:514` `ApplyUpdate` and `:557` `EncodeStateAsUpdate`; even its `...V2` functions,
  `:506`/`:528`, take `UpdateDecoderV1`/`UpdateEncoderV1`); `tinycld/core/server/realtime/room.go:450`
  `ApplyUpdate`, `:490` `EncodeStateAsUpdate`.
- `rg` for `UpdateV2|updateV2|StateAsUpdateV2|mergeUpdatesV2|EncoderV2|DecoderV2` over tinycld (no node_modules,
  dist, server builds, test releases, embedded assets, docs) finds only the bundled yjs library inside the two
  generated `webview-editor/build/editorHtml.ts` / `webview/build/editorHtml.ts` bundles.
