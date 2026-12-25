//! `DATA`, `BDAT`, the spool, the loop check and the header limit (plan mail-3, Task 6; spec 12.1; rulings 7, 8, 13, 28;
//! owner answers Q1, Q4; security C20, C22, C29, C36, C37, C45, C49).
//!
//! Each test uses the fixture of tests/smtp_session.rs: a `MailHarness` (host name `mx.example.test`) with the domain
//! `a.test` and a catch-all to a shared mailbox, and one plain listener with `InboundHandler`. The end of the data in
//! this part stores nothing and answers `250 2.0.0 Ok <id>`; the instance keeps the spool bytes of each message
//! (`smtp_messages`) and the path of each spool file (`spool_paths`).
//!
//! Test rules: no sleep, no poll, no random input. The one time bound is `HANG_GUARD` (60 s, also in `SmtpClient`), on a
//! failure path only. Each "refused" case has a twin that passes.
use std::os::unix::fs::PermissionsExt as _;
use std::time::Duration;

use ferrobase_pkg_mailproto::smtp::session::{DATA_PLACE_WAIT, MAX_PARALLEL_DATA};
use ferrobase_pkg_mailproto::store::parse::{MAX_HEADER_BLOCK_BYTES, ParseLimits, parse_message};
use ferrobase_pkg_mailproto::store::trace::count_received;
use ferrobase_pkg_mailproto::test_support::SmtpClient;
use tokio::sync::watch;

use crate::smtp_session::{Fx, ask, codes, fixture};

const HOUR: Duration = Duration::from_secs(3600);

/// The limit of a wait that must end: it fires only on a failure of the test.
const HANG_GUARD: Duration = Duration::from_secs(60);

/// A `Received` field of 60 bytes with its CRLF.
const RECEIVED: &str = "Received: from h.test by mx.b.test; 1 Jan 2026 00:00 +0000\r\n";

/// A client in a transaction from `x@b.test` to `u@a.test`.
async fn in_transaction(fx: &Fx) -> SmtpClient {
    let mut client = fx.greeted().await;
    open_transaction(&mut client).await;
    client
}

/// `MAIL FROM` and `RCPT TO` on `client`.
async fn open_transaction(client: &mut SmtpClient) {
    assert_eq!(codes(&ask(client, "MAIL FROM:<x@b.test>\r\n").await), (250, "2.1.0"));
    assert_eq!(codes(&ask(client, "RCPT TO:<u@a.test>\r\n").await), (250, "2.1.5"));
}

/// `DATA`, then `message` and the end mark; the reply to the end of the data.
async fn send_data(client: &mut SmtpClient, message: &[u8]) -> (u16, String) {
    assert_eq!(ask(client, "DATA\r\n").await.0, 354, "DATA");
    client.send(&[message, b".\r\n"].concat()).await;
    client.reply().await
}

/// Asserts that `reply` is `250 2.0.0 Ok <id>` with a ULID of 26 characters.
fn assert_accepted(reply: &(u16, String)) {
    let id = reply.1.strip_prefix("2.0.0 Ok ").unwrap_or_else(|| panic!("not an accepted message: {reply:?}"));
    assert_eq!(reply.0, 250, "{reply:?}");
    assert_eq!(id.len(), 26, "the transaction id: {id:?}");
    assert!(id.bytes().all(|byte| byte.is_ascii_digit() || byte.is_ascii_uppercase()), "a ULID: {id:?}");
}

/// The spool bytes of each message of the instance so far.
fn messages(fx: &Fx) -> Vec<Vec<u8>> {
    fx.inst.smtp_messages().borrow().clone()
}

/// The path of the last spool file of the instance.
fn last_spool(fx: &Fx) -> std::path::PathBuf {
    fx.inst.spool_paths().borrow().last().cloned().expect("a spool file was made")
}

/// Header fields of `X-F` that fill exactly `bytes` bytes.
fn filler(bytes: usize) -> String {
    let mut out = String::new();
    let mut left = bytes;
    while left > 0 {
        let mut line = left.min(1000);
        if (1..8).contains(&(left - line)) {
            line = left - 8;
        }
        out.push_str(&format!("X-F: {}\r\n", "f".repeat(line - 7)));
        left -= line;
    }
    assert_eq!(out.len(), bytes);
    out
}

/// T1 (RFC 5321 4.5.2): a line `..x` is `.x` in the spool, a line `...` is `..`; the end mark ends the data, and the
/// reply names the transaction id. The ids of two transactions differ.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn data_is_unstuffed_and_ends_at_the_dot() {
    let fx = fixture(&[]).await;
    let mut client = in_transaction(&fx).await;
    let first = send_data(&mut client, b"Subject: x\r\n\r\n..x\r\n...\r\nend\r\n").await;
    assert_accepted(&first);
    assert_eq!(messages(&fx), [b"Subject: x\r\n\r\n.x\r\n..\r\nend\r\n".to_vec()]);
    open_transaction(&mut client).await;
    let second = send_data(&mut client, b"Subject: y\r\n\r\nbody\r\n").await;
    assert_accepted(&second);
    assert_ne!(first.1, second.1, "each transaction has its own id");
}

/// T2 (ruling 8, RFC 3030): two chunks make one spool of 8 bytes and get one `250` each; `DATA` after a `BDAT` is
/// `503 5.5.1`, and `BDAT 0 LAST` after a chunk ends the message.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bdat_chunks() {
    let fx = fixture(&[]).await;
    let mut client = in_transaction(&fx).await;
    client.send(b"BDAT 5\r\nX: 1\r").await;
    assert_eq!(codes(&client.reply().await), (250, "2.0.0"), "the first chunk");
    client.send(b"BDAT 3 LAST\r\n\n\r\n").await;
    assert_accepted(&client.reply().await);
    assert_eq!(messages(&fx), [b"X: 1\r\n\r\n".to_vec()], "one spool of 8 bytes");
    assert_eq!(codes(&ask(&mut client, "RCPT TO:<u@a.test>\r\n").await), (503, "5.5.1"), "LAST ended the transaction");

    open_transaction(&mut client).await;
    client.send(b"BDAT 2\r\nab").await;
    assert_eq!(codes(&client.reply().await), (250, "2.0.0"));
    assert_eq!(codes(&ask(&mut client, "DATA\r\n").await), (503, "5.5.1"), "DATA after a BDAT");
    assert_accepted(&ask(&mut client, "BDAT 0 LAST\r\n").await);
    assert_eq!(messages(&fx)[1], b"ab", "the chunks after the refused DATA");
}

/// T4 (C20, M4 of the Task 2 review): with `maxMessageBytes = 100`, 101 bytes give `552 5.3.4` after the end mark, the
/// spool file is gone, and `RSET` then a new transaction passes; 100 bytes pass. `BDAT` counts the same: chunks of 60 and
/// 41 bytes give `552 5.3.4` and end the transaction (60 and 40 pass), and one chunk of 101 bytes is not read: `552 5.3.4`
/// and the close.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn too_large_is_552_and_dropped() {
    let fx = fixture(&[("maxMessageBytes", "100")]).await;
    let message = |len: usize| format!("Subject: x\r\n\r\n{}\r\n", "a".repeat(len - 16)).into_bytes();
    assert_eq!(message(101).len(), 101);
    let mut client = in_transaction(&fx).await;
    assert_eq!(send_data(&mut client, &message(101)).await, (552, "5.3.4 Message size exceeds the limit".to_string()));
    assert!(!last_spool(&fx).exists(), "the spool file is gone");
    assert!(messages(&fx).is_empty(), "no spool was read");
    assert_eq!(codes(&ask(&mut client, "RSET\r\n").await), (250, "2.0.0"));
    open_transaction(&mut client).await;
    assert_accepted(&send_data(&mut client, &message(100)).await);
    assert_eq!(messages(&fx), [message(100)], "twin: the limit itself passes");

    open_transaction(&mut client).await;
    client.send(&[&b"BDAT 60\r\n"[..], &[b'a'; 60]].concat()).await;
    assert_eq!(codes(&client.reply().await), (250, "2.0.0"));
    client.send(&[&b"BDAT 41 LAST\r\n"[..], &[b'a'; 41]].concat()).await;
    assert_eq!(codes(&client.reply().await), (552, "5.3.4"), "the chunks are over the limit");
    assert_eq!(codes(&ask(&mut client, "BDAT 0 LAST\r\n").await), (503, "5.5.1"), "the 552 ended the transaction");
    open_transaction(&mut client).await;
    client.send(&[&b"BDAT 60\r\n"[..], &[b'a'; 60]].concat()).await;
    assert_eq!(codes(&client.reply().await), (250, "2.0.0"));
    client.send(&[&b"BDAT 40 LAST\r\n"[..], &[b'a'; 40]].concat()).await;
    assert_accepted(&client.reply().await);

    open_transaction(&mut client).await;
    assert_eq!(codes(&ask(&mut client, "BDAT 101 LAST\r\n").await), (552, "5.3.4"), "a chunk above the limit alone");
    assert_eq!(client.rest().await, b"", "the session closes: it does not read the chunk");

    // M1 of the final review: the bytes of the chunk that came with the command are read before the close, so the
    // close does not reset the connection, and the client reads the reply and the end of the stream. The chunk is
    // 16 KiB, more than one read of the connection (4 KiB), so bytes stay in the socket after the command line. Known
    // limit: on Linux loopback the session sends its FIN before the reset, so the client reads the reply and a clean
    // end also with no drain. This test does not fail when `discard_ready` is removed (final fix round 2, item 4).
    let mut client = in_transaction(&fx).await;
    client.send(&[&b"BDAT 16384 LAST\r\n"[..], &[b'a'; 16384]].concat()).await;
    assert_eq!(codes(&client.reply().await), (552, "5.3.4"), "a chunk above the limit, with its bytes");
    assert_eq!(client.rest_or_reset().await, Ok(Vec::new()), "a clean end of the stream, not a reset");
}

/// T5 (C22, ruling 13): with `maxReceivedHeaders = 3`, 4 `Received` fields are `554 5.4.6`; 3 pass.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_loop_is_554() {
    let fx = fixture(&[("maxReceivedHeaders", "3")]).await;
    let message = |count: usize| format!("{}Subject: x\r\n\r\nbody\r\n", RECEIVED.repeat(count)).into_bytes();
    let mut client = in_transaction(&fx).await;
    assert_eq!(send_data(&mut client, &message(4)).await, (554, "5.4.6 Too many Received header fields (mail loop)".to_string()));
    open_transaction(&mut client).await;
    assert_accepted(&send_data(&mut client, &message(3)).await);
}

/// T5b (C22, ruling 13, pre-flight F4): 4 `Received` fields after 260 KiB of other fields. The parse does not read them
/// (its `received_count` is 0), and the raw count is 4: `554 5.4.6`. Twin with 3: not `554` (the header block is over the
/// limit, so the answer of Q4).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_large_header_block_does_not_hide_a_loop() {
    let fx = fixture(&[("maxReceivedHeaders", "3")]).await;
    let message = |count: usize| format!("{}{}Subject: x\r\n\r\nbody\r\n", filler(260 * 1024), RECEIVED.repeat(count)).into_bytes();
    let limits = ParseLimits { max_parts: 256, max_text_bytes: 1 << 20, max_message_bytes: 26_214_400 };
    assert_eq!(parse_message(&message(4), &limits).received_count, 0, "the parse does not see the Received fields");
    assert_eq!(count_received(&message(4)), 4, "the raw count sees them");
    let mut client = in_transaction(&fx).await;
    assert_eq!(codes(&send_data(&mut client, &message(4)).await), (554, "5.4.6"));
    open_transaction(&mut client).await;
    let twin = send_data(&mut client, &message(3)).await;
    assert_ne!(twin.0, 554, "{twin:?}");
    assert_eq!(twin, (552, "5.3.4 Header section too large".to_string()));
}

/// Q4 (C49): a header block whose last field ends after `MAX_HEADER_BLOCK_BYTES` is `552 5.3.4 Header section too
/// large`; a block of exactly the limit passes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_header_block_over_the_limit_is_552() {
    let fx = fixture(&[]).await;
    let last = "Subject: x\r\n";
    let message = |len: usize| format!("{}{last}\r\nbody\r\n", filler(len - last.len())).into_bytes();
    let mut client = in_transaction(&fx).await;
    assert_eq!(send_data(&mut client, &message(MAX_HEADER_BLOCK_BYTES + 1)).await, (552, "5.3.4 Header section too large".to_string()));
    open_transaction(&mut client).await;
    assert_accepted(&send_data(&mut client, &message(MAX_HEADER_BLOCK_BYTES)).await);
}

/// T5c (C45, ruling 28, pre-flight F10): a message of only our own `Authentication-Results` is empty after the strip:
/// `554 5.6.0`. Twin with one more field: not `554`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_empty_message_after_the_strip() {
    let fx = fixture(&[]).await;
    let ours = "Authentication-Results: mx.example.test; dmarc=pass\r\n";
    let mut client = in_transaction(&fx).await;
    assert_eq!(send_data(&mut client, ours.as_bytes()).await, (554, "5.6.0 Message is empty".to_string()));
    open_transaction(&mut client).await;
    let twin = send_data(&mut client, format!("{ours}X: 1\r\n").as_bytes()).await;
    assert_ne!(twin.0, 554, "{twin:?}");
    assert_accepted(&twin);
}

/// T6 (C36, C37): while a DATA is open, the spool file is in the temp area of the files root and has mode 0600; after
/// the reply it is gone. Twin of the early close: the client closes in the middle of the data; the spool file is gone
/// when the session ends, and the listener's `open` count is 0.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_spool_is_private() {
    let fx = fixture(&[]).await;
    let mut client = in_transaction(&fx).await;
    assert_eq!(ask(&mut client, "DATA\r\n").await.0, 354);
    client.send(b"Subject: x\r\n\r\npart").await;
    let path = last_spool(&fx);
    assert_eq!(path.parent(), Some(fx.h.files_root().join("tmp").as_path()), "the temp area of the files root");
    let mode = std::fs::metadata(&path).expect("the spool file exists while the data is open").permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "the mode of the spool file");
    client.send(b"\r\n.\r\n").await;
    assert_accepted(&client.reply().await);
    assert!(!path.exists(), "the spool file is gone after the reply");

    let mut early = in_transaction(&fx).await;
    assert_eq!(ask(&mut early, "DATA\r\n").await.0, 354);
    early.send(b"Subject: x\r\n\r\npart").await;
    let path = last_spool(&fx);
    assert!(path.exists(), "the spool of the second session");
    drop(early);
    let mut ends = fx.inst.smtp_ends();
    tokio::time::timeout(HANG_GUARD, ends.wait_for(|ends| ends.contains(&"client_closed")))
        .await
        .expect("the session ends in the hang guard")
        .expect("the instance is alive");
    assert!(!path.exists(), "the spool file is gone after an early close");

    // A-I2 of the final review: a close in the middle of a `BDAT` chunk removes its spool too.
    let mut chunk = in_transaction(&fx).await;
    let made = fx.inst.spool_paths().borrow().len();
    chunk.send(b"BDAT 100\r\nX: 1\r\n").await;
    let mut paths = fx.inst.spool_paths();
    tokio::time::timeout(HANG_GUARD, paths.wait_for(|paths| paths.len() > made))
        .await
        .expect("the chunk has a spool in the hang guard")
        .expect("the instance is alive");
    let path = last_spool(&fx);
    drop(chunk);
    tokio::time::timeout(HANG_GUARD, ends.wait_for(|ends| ends.iter().filter(|end| **end == "client_closed").count() == 2))
        .await
        .expect("the session ends in the hang guard")
        .expect("the instance is alive");
    assert!(!path.exists(), "the spool file is gone after a close in a chunk");
    // Each close removed its file on a blocking thread before the end line, never in the drop of the spool.
    assert_eq!(*fx.inst.spool_budget.sync_drops().borrow(), 0, "no spool was dropped with its file");
    assert_eq!(*fx.inst.spool_budget.used().borrow(), 0, "each spool gave its bytes back");
    assert_eq!(codes(&ask(&mut client, "QUIT\r\n").await), (221, "2.0.0"));
    let Fx { listener, .. } = fx;
    let counts = tokio::time::timeout(HANG_GUARD, listener.stop(HOUR)).await.expect("the stop ends before the hang guard");
    assert_eq!(counts.open, 0, "no socket of a session stays open");
    assert_eq!(counts.closed_stop, 0, "each session ended before the stop");
}

/// T7 (C29, ruling 7): `MAX_PARALLEL_DATA` places. A gate holds the end-of-data work of the sessions that have a place;
/// five sessions end their data, so one waits for a place. When the gate opens, each of the five gets `250`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn places_bound_the_parallel_ends() {
    assert_eq!(MAX_PARALLEL_DATA, 4);
    let fx = fixture(&[]).await;
    let (open, gate) = watch::channel(false);
    fx.inst.set_data_gate(gate);
    let mut clients = Vec::new();
    for _ in 0..=MAX_PARALLEL_DATA {
        let mut client = in_transaction(&fx).await;
        assert_eq!(ask(&mut client, "DATA\r\n").await.0, 354);
        client.send(b"Subject: x\r\n\r\nbody\r\n.\r\n").await;
        clients.push(client);
    }
    let mut waiting = fx.inst.data_places_waiting();
    tokio::time::timeout(HANG_GUARD, waiting.wait_for(|waiting| *waiting == 1))
        .await
        .expect("one end of data waits in the hang guard")
        .expect("the instance is alive");
    open.send_replace(true);
    for client in &mut clients {
        assert_accepted(&client.reply().await);
    }
    assert_eq!(*fx.inst.data_places_waiting().borrow(), 0, "no end of data waits");
    assert_eq!(messages(&fx).len(), MAX_PARALLEL_DATA + 1);
}

/// Each place of `MAX_PARALLEL_DATA` held by a session whose end of data waits at the closed gate, and the senders of
/// those sessions, which read no reply yet. The fifth session is in a transaction.
async fn full_places(fx: &Fx) -> (watch::Sender<bool>, Vec<SmtpClient>) {
    let (open, gate) = watch::channel(false);
    fx.inst.set_data_gate(gate);
    let mut holders = Vec::new();
    for _ in 0..MAX_PARALLEL_DATA {
        let mut client = in_transaction(fx).await;
        assert_eq!(ask(&mut client, "DATA\r\n").await.0, 354);
        client.send(b"Subject: x\r\n\r\nbody\r\n.\r\n").await;
        holders.push(client);
    }
    let mut held = fx.inst.data_places_held();
    tokio::time::timeout(HANG_GUARD, held.wait_for(|held| *held == MAX_PARALLEL_DATA))
        .await
        .expect("each place is held in the hang guard")
        .expect("the instance is alive");
    (open, holders)
}

/// T7b (fix round 1, RFC 5321 4.5.3.2.6): the wait for a place has the bound `DATA_PLACE_WAIT` (5 min, half of the
/// 10 min of the client; M3 of the final review). With a bound of zero and each place held, the end of data answers
/// `451 4.3.0` at once, and the transaction is gone. Twin: with a bound of one hour the same end of data waits, and gets
/// `250` when the gate opens.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_place_wait_has_a_bound() {
    assert_eq!(DATA_PLACE_WAIT, Duration::from_secs(300));
    let fx = fixture(&[]).await;
    let (open, mut holders) = full_places(&fx).await;
    fx.inst.set_data_place_wait(Duration::ZERO);
    let mut late = in_transaction(&fx).await;
    assert_eq!(
        send_data(&mut late, b"Subject: y\r\n\r\nbody\r\n").await,
        (451, "4.3.0 Temporary local problem, try again later".to_string())
    );
    assert_eq!(codes(&ask(&mut late, "DATA\r\n").await), (503, "5.5.1"), "the transaction is gone");

    fx.inst.set_data_place_wait(HOUR);
    let mut twin = in_transaction(&fx).await;
    assert_eq!(ask(&mut twin, "DATA\r\n").await.0, 354);
    twin.send(b"Subject: z\r\n\r\nbody\r\n.\r\n").await;
    let mut waiting = fx.inst.data_places_waiting();
    tokio::time::timeout(HANG_GUARD, waiting.wait_for(|waiting| *waiting == 1))
        .await
        .expect("the twin waits in the hang guard")
        .expect("the instance is alive");
    open.send_replace(true);
    assert_accepted(&twin.reply().await);
    for holder in &mut holders {
        assert_accepted(&holder.reply().await);
    }
}

/// T7c (fix round 1, ruling 26): a stop of the listener while an end of data waits for a place ends the wait: the client
/// reads `421 4.3.2` and the end of the stream. The bound is one hour, so only the stop can end the wait. Twin: the
/// sessions that hold a place answer their data with `250`, then `421`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_stop_ends_the_place_wait() {
    let fx = fixture(&[]).await;
    fx.inst.set_data_place_wait(HOUR);
    let (open, mut holders) = full_places(&fx).await;
    let mut late = in_transaction(&fx).await;
    assert_eq!(ask(&mut late, "DATA\r\n").await.0, 354);
    late.send(b"Subject: y\r\n\r\nbody\r\n.\r\n").await;
    let mut waiting = fx.inst.data_places_waiting();
    tokio::time::timeout(HANG_GUARD, waiting.wait_for(|waiting| *waiting == 1))
        .await
        .expect("the end of data waits in the hang guard")
        .expect("the instance is alive");
    let stop = ferrobase_spawn::spawn(fx.listener.stop(HOUR));
    assert_eq!(late.reply().await, (421, "4.3.2 Service shutting down".to_string()));
    assert_eq!(late.rest().await, b"", "the connection closes after the reply");
    open.send_replace(true);
    for holder in &mut holders {
        assert_accepted(&holder.reply().await);
        assert_eq!(codes(&holder.reply().await), (421, "4.3.2"), "twin: a holder ends its data first");
    }
    let counts = tokio::time::timeout(HANG_GUARD, stop).await.expect("the stop ends before the hang guard").expect("the stop task");
    assert_eq!(counts.closed_stop, 0, "each session ended before the grace");
}

/// T9 (M2 of the final review; RFC 5321 4.1.1.11, RFC 3030 2): `HELO` offers no extension. After it, `MAIL FROM` with
/// `SIZE`, `BODY` or `SMTPUTF8` is `555 5.5.4`, and `BDAT` is `503 5.5.1` with its bytes read (the next command gets its
/// own reply). Twins: `MAIL FROM` with no parameter and `DATA` pass after `HELO`; after `EHLO` the parameters and `BDAT`
/// pass.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn helo_offers_no_extension() {
    let fx = fixture(&[]).await;
    let mut client = fx.client().await;
    assert_eq!(ask(&mut client, "HELO c.test\r\n").await.0, 250);
    for line in ["MAIL FROM:<x@b.test> SIZE=10\r\n", "MAIL FROM:<x@b.test> BODY=8BITMIME\r\n", "MAIL FROM:<x@b.test> SMTPUTF8\r\n"] {
        assert_eq!(codes(&ask(&mut client, line).await), (555, "5.5.4"), "{line}");
    }
    open_transaction(&mut client).await;
    client.send(b"BDAT 4 LAST\r\nab\r\n").await;
    assert_eq!(codes(&client.reply().await), (503, "5.5.1"), "BDAT after HELO");
    assert_eq!(codes(&ask(&mut client, "NOOP\r\n").await), (250, "2.0.0"), "the chunk bytes were read");
    assert_accepted(&send_data(&mut client, b"Subject: x\r\n\r\nbody\r\n").await);

    assert_eq!(ask(&mut client, "EHLO c.test\r\n").await.0, 250);
    assert_eq!(codes(&ask(&mut client, "MAIL FROM:<x@b.test> SIZE=10 BODY=8BITMIME\r\n").await), (250, "2.1.0"), "twin");
    assert_eq!(codes(&ask(&mut client, "RCPT TO:<u@a.test>\r\n").await), (250, "2.1.5"));
    client.send(b"BDAT 4 LAST\r\nab\r\n").await;
    assert_accepted(&client.reply().await);
}

/// Waits until the spool files of the instance hold `bytes` bytes.
async fn spool_used(fx: &Fx, bytes: u64) {
    let mut used = fx.inst.spool_budget.used();
    tokio::time::timeout(HANG_GUARD, used.wait_for(|used| *used == bytes))
        .await
        .unwrap_or_else(|_| panic!("the spools hold {bytes} bytes in the hang guard"))
        .expect("the instance is alive");
}

/// A message of `len` bytes (`len` is at least 16).
fn sized(len: usize) -> Vec<u8> {
    format!("Subject: x\r\n\r\n{}\r\n", "a".repeat(len - 16)).into_bytes()
}

/// T8 (A-I1 of the final review): the spool files of all sessions share `spoolBudget`. With a budget of 150 bytes and
/// `maxMessageBytes = 100`: a session holds 100 bytes; the data of a second session that does not fit in the last 50
/// gets `452 4.3.1` at the end, and its bytes go back. With 150 bytes held, `DATA` gets `452 4.3.1` before `354` (the
/// transaction stays), and a first `BDAT` chunk gets `452 4.3.1` and ends the transaction. Twins: when the first session
/// ends its data, its bytes go back, and the same `DATA` and `BDAT` get `250`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_spool_budget_bounds_the_spools() {
    let fx = fixture(&[("maxMessageBytes", "100"), ("spoolBudget", "150")]).await;
    let mut first = in_transaction(&fx).await;
    assert_eq!(ask(&mut first, "DATA\r\n").await.0, 354);
    first.send(&sized(100)).await;
    spool_used(&fx, 100).await;

    let mut over = in_transaction(&fx).await;
    assert_eq!(send_data(&mut over, &sized(60)).await, (452, "4.3.1 Insufficient system storage".to_string()));
    assert!(!last_spool(&fx).exists(), "the spool over the budget is gone");
    spool_used(&fx, 100).await;

    let mut second = in_transaction(&fx).await;
    assert_eq!(ask(&mut second, "DATA\r\n").await.0, 354);
    second.send(&sized(50)).await;
    spool_used(&fx, 150).await;

    let mut late = in_transaction(&fx).await;
    let spools = fx.inst.spool_paths().borrow().len();
    assert_eq!(ask(&mut late, "DATA\r\n").await, (452, "4.3.1 Insufficient system storage".to_string()), "no 354");
    // Minor 6 of the final re-review: a used-up budget refuses before the spool file is made.
    assert_eq!(fx.inst.spool_paths().borrow().len(), spools, "the refused DATA made no spool");
    late.send(&[&b"BDAT 10 LAST\r\n"[..], &[b'a'; 10]].concat()).await;
    assert_eq!(late.reply().await, (452, "4.3.1 Insufficient system storage".to_string()), "a first chunk");
    assert_eq!(fx.inst.spool_paths().borrow().len(), spools, "the refused chunk made no spool");
    assert_eq!(codes(&ask(&mut late, "BDAT 0 LAST\r\n").await), (503, "5.5.1"), "the 452 of a chunk ended the transaction");

    first.send(b".\r\n").await;
    assert_accepted(&first.reply().await);
    spool_used(&fx, 50).await;
    open_transaction(&mut late).await;
    assert_accepted(&send_data(&mut late, &sized(40)).await);
    open_transaction(&mut late).await;
    late.send(&[&b"BDAT 10 LAST\r\n"[..], &[b'a'; 10]].concat()).await;
    assert_accepted(&late.reply().await);
    second.send(b".\r\n").await;
    assert_accepted(&second.reply().await);
    spool_used(&fx, 0).await;
}

/// T8b (A-I1 of the final review): with less free space on the disk of the files root than `spoolFreeMargin`, `DATA`
/// gets `452 4.3.1` before `354`, and a first `BDAT` chunk gets `452 4.3.1`. Twin: with free space of exactly the
/// margin, both pass.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_full_disk_refuses_the_spool() {
    let fx = fixture(&[("spoolFreeMargin", "1000")]).await;
    fx.inst.set_free_space(Some(999));
    let mut client = in_transaction(&fx).await;
    assert_eq!(ask(&mut client, "DATA\r\n").await, (452, "4.3.1 Insufficient system storage".to_string()));
    assert!(!last_spool(&fx).exists(), "the refused spool is gone");
    client.send(&[&b"BDAT 10 LAST\r\n"[..], &[b'a'; 10]].concat()).await;
    assert_eq!(client.reply().await, (452, "4.3.1 Insufficient system storage".to_string()), "a first chunk");

    fx.inst.set_free_space(Some(1000));
    open_transaction(&mut client).await;
    assert_accepted(&send_data(&mut client, &sized(40)).await);
    open_transaction(&mut client).await;
    client.send(&[&b"BDAT 10 LAST\r\n"[..], &[b'a'; 10]].concat()).await;
    assert_accepted(&client.reply().await);
    assert_eq!(messages(&fx).len(), 2, "twin: the two messages pass");
}
