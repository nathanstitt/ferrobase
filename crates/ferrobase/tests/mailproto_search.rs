//! The search of messages through sync (plan mail-2, Task 13; spec 10.6, spec ruling 27): the words of the subject, of
//! the from name and of the attachments are found; a search finds words, not parts of words; the read rule of
//! `mailproto/messages` applies to a search as to each read.
//!
//! Each test starts `ferrobase-test serve` with `mailproto`, delivers fixture messages with the loopback test route
//! `POST /api/mailproto/_test/deliver/{user}`, waits for the extraction job with `GET /api/mailproto/_test/extracted/
//! {count}` (the real convert worker of the binary reads the DOCX), then searches with a sync subscription.
//!
//! Test rules: no sleep, no poll, no random input. The one time bound is `HANG_GUARD`, on a failure path only. Each
//! "refused" case has a twin that passes.
use ferrobase_data::test_id;
use serde_json::json;

use crate::mailproto_server::{MailServer, MailServerOptions, Session};

const MESSAGES: &str = "mailproto/messages";

/// A server with the manager `mgr` and the members `bob`, `carol` and `dan`, each with a personal mailbox (the reconcile
/// route made them), and the session of each.
struct Scene {
    server: MailServer,
    mgr: Session,
    bob: String,
    bob_session: Session,
    carol: Session,
    dan: Session,
}

fn scene() -> Scene {
    let server = MailServer::start(MailServerOptions::default());
    let mgr = server.make_user("mgr", "admin");
    let bob = server.make_user("bob", "member");
    let carol = server.make_user("carol", "member");
    let dan = server.make_user("dan", "member");
    let mgr = server.sign_in(&mgr);
    let answer = server.call("POST", "/api/mailproto/reconcile", &[("Authorization", &mgr.bearer())], "");
    assert_eq!(answer.status, 200, "{}", answer.body);
    let bob_session = server.sign_in(&bob);
    let carol = server.sign_in(&carol);
    let dan = server.sign_in(&dan);
    Scene { server, mgr, bob, bob_session, carol, dan }
}

/// Q1: the word of a DOCX attachment (`quarterly`, read by the convert worker) and of a text attachment (`zebra`) are
/// found after the extraction; a search of `quarter` with no prefix finds nothing (words, not substrings: spec ruling
/// 27). The twin: the same text as a prefix finds the DOCX message.
#[test]
fn words_of_attachments_are_found() {
    let s = scene();
    let docx = s.server.deliver_fixture(&s.bob, "search-docx.eml");
    let text = s.server.deliver_fixture(&s.bob, "text-parts.eml");
    assert_ne!(docx, text);
    assert!(s.server.extracted(2) >= 2);

    assert_eq!(s.server.search(&s.bob_session, MESSAGES, "quarterly", false), std::slice::from_ref(&docx));
    assert_eq!(s.server.search(&s.bob_session, MESSAGES, "zebra", false), [text]);
    assert_eq!(s.server.search(&s.bob_session, MESSAGES, "quarter", false), Vec::<String>::new(), "a part of a word");
    assert_eq!(s.server.search(&s.bob_session, MESSAGES, "quarter", true), [docx], "the twin: a prefix");
    drop(s.server.stop());
}

/// Q2: a search follows the read rule of `messages`. `dan`, who is no member of bob's mailbox, finds no row; `carol`,
/// a member of the group `team`, which is a member of bob's mailbox, finds the message (the twin).
#[test]
fn search_follows_the_read_rule() {
    let s = scene();
    let mailboxes = s.server.rows(&s.bob_session, "mailproto/mailboxes");
    assert_eq!(mailboxes.len(), 1, "bob reads his personal mailbox only: {mailboxes:?}");
    let bob_box = mailboxes[0]["id"].as_str().unwrap().to_string();
    let written = s.server.sync_write(
        &s.mgr,
        json!([
            { "op": "insert", "collection": "user_groups", "row": { "id": test_id("team"), "name": "team" } },
            {
                "op": "insert",
                "collection": "group_members",
                "row": { "id": test_id("team-carol"), "group_id": test_id("team"), "user": test_id("carol") },
            },
            {
                "op": "insert",
                "collection": "mailproto/members",
                "row": { "id": test_id("box-team"), "mailbox": bob_box, "group_id": test_id("team"), "role": "member" },
            },
        ]),
    );
    assert!(written["error"].is_null(), "{written}");
    let docx = s.server.deliver_fixture(&s.bob, "search-docx.eml");
    assert!(s.server.extracted(1) >= 1);

    assert_eq!(s.server.search(&s.dan, MESSAGES, "quarterly", false), Vec::<String>::new(), "dan is no member");
    assert_eq!(s.server.search(&s.carol, MESSAGES, "quarterly", false), std::slice::from_ref(&docx), "carol is a member by the group");
    assert_eq!(s.server.search(&s.bob_session, MESSAGES, "quarterly", false), [docx]);
    drop(s.server.stop());
}

/// HS2 and HS3 (shared-state plan S8; spec 11.3; owner decision: a draft is shared): `gus`, a guest with a `member` row,
/// finds no message of the mailbox, the draft too (not the subject word `budget`, not the attachment word `quarterly`).
/// The twins: `dan`, a `member` of bob's mailbox, and bob, the author, find the draft, and dan finds the received
/// message (`plan`).
#[test]
fn a_member_finds_the_draft_and_a_guest_finds_nothing() {
    let s = scene();
    let mailboxes = s.server.rows(&s.bob_session, "mailproto/mailboxes");
    assert_eq!(mailboxes.len(), 1, "bob reads his personal mailbox only: {mailboxes:?}");
    let bob_box = mailboxes[0]["id"].as_str().unwrap().to_string();
    let gus_id = s.server.make_user("gus", "guest");
    let gus = s.server.sign_in(&gus_id);
    s.server.add_member(&s.mgr, "member-dan", &bob_box, &test_id("dan"), "member");
    s.server.add_member(&s.mgr, "member-gus", &bob_box, &gus_id, "member");
    let received = s.server.deliver_fixture(&s.bob, "alternative.eml");
    let draft = s.server.draft_fixture(&s.bob, "search-docx.eml");
    assert!(s.server.extracted(2) >= 2);

    for word in ["budget", "quarterly"] {
        assert_eq!(s.server.search(&s.dan, MESSAGES, word, false), std::slice::from_ref(&draft), "dan, another member: {word}");
        assert_eq!(s.server.search(&gus, MESSAGES, word, false), Vec::<String>::new(), "gus, a guest: {word}");
        assert_eq!(s.server.search(&s.bob_session, MESSAGES, word, false), std::slice::from_ref(&draft), "bob, the author: {word}");
    }
    assert_eq!(s.server.search(&gus, MESSAGES, "plan", false), Vec::<String>::new(), "gus, a guest: the received message");
    assert_eq!(s.server.search(&s.dan, MESSAGES, "plan", false), [received], "dan, a member: the received message");
    drop(s.server.stop());
}

/// Q3: a word of the subject (`budget`) and a word of the from name (`wilhelmina`) find the message; neither word is
/// in another field of it.
#[test]
fn subject_and_from_are_indexed() {
    let s = scene();
    let docx = s.server.deliver_fixture(&s.bob, "search-docx.eml");
    assert_eq!(s.server.search(&s.bob_session, MESSAGES, "budget", false), std::slice::from_ref(&docx));
    assert_eq!(s.server.search(&s.bob_session, MESSAGES, "wilhelmina", false), [docx]);
    drop(s.server.stop());
}
