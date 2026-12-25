# mail-3 security checklist

Plan: `docs/plans/2026-12-18-mail-3.md`. Checked against `origin/main` `09f3e8a6` on 2026-12-23.

Each item names the task that builds it and the test that proves it. A reviewer marks an item done only when the test exists, fails with the guard removed (mutation check), and passes with it.

## Threads and races

| Id | Item | Task | Test |
|----|------|------|------|
| C1 | Pipelined commands get their replies in order. A reply never goes to the wrong command. | 2, 4 | P1, R6 |
| C2 | A command pipelined after `STARTTLS` is dropped before the handshake. It never reaches the session after TLS. `dropped_before_tls` is 22. | 3 | S2 |
| C3 | A second `STARTTLS` is `503 5.5.1`. | 3 | S3 |
| C4 | Two copies of one message in one DATA do not race on the blob: the first copy takes the blob, each later copy uses `files.duplicate`. | 11 | D1 |
| C5 | A retry after a failure of the second copy does not double a copy, a state row or the quota count: all copies are in one transaction, so the failure rolls back every copy and the retry stores each copy one time (no dedupe is needed). | 11 | D4 |
| C6 | The after-commit runner and the push drain start in `start_tasks` and end in `MailInstance::stop`. No task outlives the instance. | 12 | N7, N8, N10 |
| C7 | A stop while a session waits gives `421` and closes. The stop does not wait for an idle session longer than the grace. | 2 | P8 |
| C8 | A lock is never held across an `.await`. A poisoned lock is handled by the workspace rule (`PoisonError::into_inner` only where the data stays valid, with a comment). | 2-12 | review |

## Scope and authority

| Id | Item | Task | Test |
|----|------|------|------|
| C9 | No relay: a domain that is not ours, or ours with `inbound = false`, is `550 5.7.1 Relay access denied`. | 4 | R1 |
| C10 | A bare `RCPT TO:<x>` with no domain is relay, except `<Postmaster>` in any case. | 4 | R9 |
| C11 | `postmaster@` and `abuse@` with no row go to the personal mailboxes of the admins (`cx.users().admins()`). No admin, or no admin with a personal mailbox, is `550 5.1.1`. | 4 | R7, R8 |
| C12 | A mailbox is a target only through `route::resolve` and `route::targets`. `targets` gets only the verdicts `Accept`, `Junk`, `Virus`; never `Reject`, `Discard`, `Tempfail`. | 11 | D1, D3, D5 |
| C13 | Each `store_copy` runs with `system()` and no actor. The audit kind is `system`. The site has a comment that says why no user acts. | 11 | D1 (audit history) |
| C14 | One shared state row for each message. A read or move by one member changes the state that each member sees. A guest gets no push. | 11, 12 | D1b, N2b |
| C15 | A filter cannot turn a virus into `accept`. | 10 | G5 |
| C16 | A forged `Authentication-Results` of our host is stripped before the trace block. The stored blob holds only our real result. | 6, 11 | T3, D10 |
| C17 | The From of DMARC is the From of the index (one parse). A From hidden after 256 KiB of padding, two From fields, or no From is DMARC `permerror`; `sender_verified` is false. | 7 | A9 |
| C18 | The `mailproto.filters` result is checked: verdict set, score a number, reason form and not empty, `smtpCode` only with `reject` or `tempfail` and of the same class. | 10 | G1 |

## Limits

| Id | Item | Task | Test |
|----|------|------|------|
| C19 | Line limit 4096 bytes with the CRLF. A longer line is `500 5.5.2` and the connection closes. | 2 | P5 |
| C20 | Message limit `maxMessageBytes` at DATA (`552 5.3.4`), and `SIZE` above it at MAIL. The put limit adds only the length of our trace block. | 2, 6, 11 | P6, T4, D11 |
| C21 | Recipient limit `maxRecipients`: the next `RCPT` is `452 4.5.3`. | 4 | R3 |
| C22 | Loop limit `maxReceivedHeaders`: `554 5.4.6`. When the parse fails (header block above 256 KiB), the raw count with no size limit is used. | 6 | T5, T5b |
| C23 | DNS lookups of SPF: at most 10 (RFC 7208 4.6.4). | 7 | A1 |
| C24 | DKIM: at most 10 signatures are checked. | 7 | A2 |
| C25 | DNSBL: all zones together wait at most 10 s. | 5 | L6 |
| C26 | Filter input caps: 64 KiB of headers and of text for a registry entry; ClamAV chunks of at most 64 KiB. | 9, 10 | V2, G6 |
| C27 | Push batch: at most 100 entries with text for each user; more entries count only. | 12 | N12 |
| C28 | After-commit runner: at most 100 rows for each read. A retry stops at 24 h with one `warn` line. | 12 | N9 |
| C29 | `MAX_PARALLEL_DATA` holds the memory of open DATA bodies (about 3 copies of `maxMessageBytes` each, ruling 7). | 6 | T4, review (no test of memory) |
| C30 | Idle limit `smtpIdle` closes a silent client. A limit of time is tested at zero with a one-hour twin. | 2 | P7 |

## Durability

| Id | Item | Task | Test |
|----|------|------|------|
| C31 | The after-commit rows are written in the transaction of the copy, never after it. | 12 | N7 |
| C32 | A crash between the commit and the run loses no `mailproto.delivered` call, no hook call and no push. Each runs at least once after a restart. | 12 | N7, N10 |
| C33 | `Busy` keeps the row; a `delivered` call with one `Busy` entry calls each entry again. A JS entry must accept a repeat (README). | 12, 14 | N9 |
| C34 | A failed delete of a row leaves the row (it runs again). | 12 | N9 |
| C35 | A row whose message is gone is deleted with no call. | 12 | N9 |

## Descriptors and temp files

| Id | Item | Task | Test |
|----|------|------|------|
| C36 | The DATA spool file has mode 0600, in the place of the answer to Q1. | 6 | T6 |
| C37 | The spool file is removed on drop: after the reply, after an early close in the middle of DATA, and after a panic of the session. No descriptor leaks; the `open` count goes back to 0. | 6 | T6 (twin) |
| C38 | Tests make each temp directory with `ferrobase_testlog::private_tempdir()`. | all | review |
| C39 | A socket of a closed session is closed (the `open` count of the listener). | 2, 13 | P8, E4 |

## Fail-closed defaults

| Id | Item | Task | Test |
|----|------|------|------|
| C40 | A lookup failure of routing or of the admins is `451 4.3.0`, never `550`. | 4 | R5 |
| C41 | A DNS time-out, a server failure, or a DNSSEC `bogus` gives `temperror` for SPF, DKIM, DMARC and iprev. A DMARC `temperror` of the From domain with `p=reject` or `p=quarantine`, or with a policy that is not known (its `_dmarc` lookup failed), gets `451 4.7.1` on port 25 and is stored as `junk` (reason `dmarc_temperror`) on the webhook path. The sender controls its own DNS, so an accept would be a bypass. A trusted ARC pass clears it. A `temperror` with `p=none` or with no record has no DMARC action. (Changed in the mail-3 final fix round.) | 1, 7, 8 | K5, A8, B3 |
| C42 | DNSBL is fail-open (spec 12.3): a failure is "not listed" with one `debug` line. This is the one fail-open check, and it is by the spec. | 5 | L4, L6 |
| C43 | `filterFailure` decides for a filter that throws or times out (`accept` or `tempfail`). A `RegistryError` follows the same setting; no pool (an app with no server code) changes nothing (F5). | 10 | G3, `a_registry_error_follows_filter_failure` |
| C44 | clamd or rspamd down follows `onError`. | 9 | V3, V5 |
| C45 | A storage failure is `451 4.3.0`. A message that is empty after the strip is `554 5.6.0`. | 6, 11 | T5c, D4 |
| C46 | An unknown after-commit kind (no hook of that kind) is kept and retried, then dropped at 24 h with one `warn` line. | 12 | N9 |
| C47 | `notifyBatch = "0s"` makes no `tokio::time::interval` (an interval of zero panics). | 12 | N11 |
| C48 | A push refusal is one `warn` line and the rows are deleted. No device is not an error. | 12 | N3 (no device); the refusal by review |
| C49 | A header block above 256 KiB: the reply follows the answer to Q4. Until then DMARC is `permerror` (C17). | 6, 7 | A9, Q4 |

## Log privacy

| Id | Item | Task | Test |
|----|------|------|------|
| C50 | No log line holds an address, a subject or a body. A log line names a message by its id. | 2-12 | review (no test scans the log text) |
| C51 | The peer address is in `debug` lines only. | 2, 5 | review |
| C52 | A DNSBL line names the zone, not the client. | 5 | L4 |
| C53 | The `rspamd.password` secret is never logged and never in an error text. | 9 | V6 (sent only when set), review |
