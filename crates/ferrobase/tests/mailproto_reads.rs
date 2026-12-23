//! The part, raw and HTML reads of a message in a server (plan mail-2, Task 10; spec 10.3, 10.5): each request goes
//! through the core route `/api/{*rest}` to the router of the package, so the `Path` extractors of the routes get only
//! the parameters of their own route. The read rule of `mailproto/messages` decides (a non-member gets the 404 of a
//! message that does not exist), a `virus` verdict blocks each read, and each answer has its CSP and `nosniff`.
//!
//! Each test starts `ferrobase-test serve` with `mailproto` and delivers fixture messages with the loopback test route
//! `POST /api/mailproto/_test/deliver/{user}`.
//!
//! Test rules: no sleep, no poll, no random input. The one time bound is `HANG_GUARD`, on a failure path only. Each
//! "refused" case has a twin that passes.
use crate::mailproto_server::{Answer, MailServer, MailServerOptions, Session};

/// The CSP of a part and of a raw blob.
const SANDBOX_CSP: &str = "sandbox; default-src 'none'";
/// The CSP of the HTML of a message.
const HTML_CSP: &str = "sandbox; default-src 'none'; img-src 'self' data:; style-src 'unsafe-inline'";

/// A server with the manager `mgr`, the members `bob` and `dan`, each with a personal mailbox (the reconcile route made
/// them), and the guest `gus` (no mailbox), and the session of each.
struct Scene {
    server: MailServer,
    mgr: Session,
    bob: String,
    bob_session: Session,
    dan_id: String,
    dan: Session,
    gus_id: String,
    gus: Session,
}

fn scene() -> Scene {
    let server = MailServer::start(MailServerOptions::default());
    let mgr = server.make_user("mgr", "admin");
    let bob = server.make_user("bob", "member");
    let dan_id = server.make_user("dan", "member");
    let gus_id = server.make_user("gus", "guest");
    let mgr = server.sign_in(&mgr);
    let answer = server.call("POST", "/api/mailproto/reconcile", &[("Authorization", &mgr.bearer())], "");
    assert_eq!(answer.status, 200, "{}", answer.body);
    let bob_session = server.sign_in(&bob);
    let dan = server.sign_in(&dan_id);
    let gus = server.sign_in(&gus_id);
    Scene { server, mgr, bob, bob_session, dan_id, dan, gus_id, gus }
}

impl Scene {
    fn get(&self, path: &str, session: &Session) -> Answer {
        self.server.call("GET", path, &[("Authorization", &session.bearer())], "")
    }
}

/// The three reads of the message `id`, each with the CSP of its answers.
fn reads(id: &str) -> [(String, &'static str); 3] {
    [
        (format!("/api/mailproto/messages/{id}/parts/2"), SANDBOX_CSP),
        (format!("/api/mailproto/messages/{id}/raw"), SANDBOX_CSP),
        (format!("/api/mailproto/messages/{id}/html"), HTML_CSP),
    ]
}

/// The CSP and `nosniff` of `answer`.
fn assert_secure(answer: &Answer, csp: &str, what: &str) {
    assert_eq!(answer.csp, csp, "{what}");
    assert_eq!(answer.content_type_options, "nosniff", "{what}");
}

/// S1: bob, the recipient, reads the part, the raw message and the HTML (the `cid:` image is a part URL of the same
/// message); each answer has its CSP and `nosniff`. dan, who is no member of bob's mailbox, gets for each read the same
/// 404 as for a message that does not exist, with the same headers; the twin of each refusal is bob's 200.
#[test]
fn reads_follow_the_read_rule() {
    let s = scene();
    let id = s.server.deliver_fixture(&s.bob, "related.eml");
    let missing = s.get("/api/mailproto/messages/nosuchmessage1/raw", &s.bob_session);
    assert_eq!(missing.status, 404, "{}", missing.body);

    for (path, csp) in reads(&id) {
        let answer = s.get(&path, &s.bob_session);
        assert_eq!(answer.status, 200, "bob: {path}: {}", answer.body);
        assert_secure(&answer, csp, &path);
        let refused = s.get(&path, &s.dan);
        assert_eq!((refused.status, &refused.body), (missing.status, &missing.body), "dan: {path}");
        assert_secure(&refused, csp, &path);
    }

    let part = s.get(&format!("/api/mailproto/messages/{id}/parts/2"), &s.bob_session);
    assert_eq!(part.content_type, "image/png");
    let raw = s.get(&format!("/api/mailproto/messages/{id}/raw"), &s.bob_session);
    assert_eq!(raw.content_type, "message/rfc822");
    assert!(raw.body.contains("Subject: A picture in the text"), "{}", raw.body);
    let html = s.get(&format!("/api/mailproto/messages/{id}/html"), &s.bob_session);
    assert!(html.body.contains(&format!("<img src=\"/api/mailproto/messages/{id}/parts/2\">")), "{}", html.body);
    drop(s.server.stop());
}

/// HS1 and HS3 (shared-state plan S8; spec 11.3): `dan`, a `member` of bob's mailbox, gets for each read of bob's draft
/// the 404 of a message that does not exist; `gus`, a guest with a `member` row, gets it for each read of each message of
/// the mailbox. The twins: bob reads his draft, and dan reads the received message.
#[test]
fn a_draft_and_a_guest_member_read_nothing() {
    let s = scene();
    let mailboxes = s.server.rows(&s.bob_session, "mailproto/mailboxes");
    assert_eq!(mailboxes.len(), 1, "bob reads his personal mailbox only: {mailboxes:?}");
    let bob_box = mailboxes[0]["id"].as_str().unwrap().to_string();
    s.server.add_member(&s.mgr, "member-dan", &bob_box, &s.dan_id, "member");
    s.server.add_member(&s.mgr, "member-gus", &bob_box, &s.gus_id, "member");
    let received = s.server.deliver_fixture(&s.bob, "alternative.eml");
    let draft = s.server.draft_fixture(&s.bob, "related.eml");
    assert_ne!(received, draft);
    let missing = s.get("/api/mailproto/messages/nosuchmessage1/raw", &s.bob_session);
    assert_eq!(missing.status, 404, "{}", missing.body);

    for (path, csp) in reads(&draft) {
        for (name, session) in [("dan, another member", &s.dan), ("gus, a guest", &s.gus)] {
            let refused = s.get(&path, session);
            assert_eq!((refused.status, &refused.body), (missing.status, &missing.body), "{name}: {path}");
            assert_secure(&refused, csp, &path);
        }
        let answer = s.get(&path, &s.bob_session);
        assert_eq!(answer.status, 200, "bob, the author: {path}: {}", answer.body);
    }
    for (path, _) in reads(&received) {
        let refused = s.get(&path, &s.gus);
        assert_eq!((refused.status, &refused.body), (missing.status, &missing.body), "gus, a guest: {path}");
        let answer = s.get(&path, &s.dan);
        assert_eq!(answer.status, 200, "dan, a member: {path}: {}", answer.body);
    }
    drop(s.server.stop());
}

/// S2: a message with the verdict `virus` gives 403 `mail_part_blocked` for each read, with its CSP and `nosniff`. The
/// twin: a message with the verdict `accept` in the same mailbox gives 200.
#[test]
fn a_virus_blocks_each_read() {
    let s = scene();
    let virus = s.server.deliver_fixture_as(&s.bob, "related.eml", "virus");
    let clean = s.server.deliver_fixture(&s.bob, "alternative.eml");
    assert_ne!(virus, clean);
    for ((path, csp), (clean_path, _)) in reads(&virus).into_iter().zip(reads(&clean)) {
        let answer = s.get(&path, &s.bob_session);
        assert_eq!((answer.status, answer.json()["error"]["code"].as_str()), (403, Some("mail_part_blocked")), "{path}");
        assert_secure(&answer, csp, &path);
        let answer = s.get(&clean_path, &s.bob_session);
        assert_eq!(answer.status, 200, "{clean_path}: {}", answer.body);
    }
    drop(s.server.stop());
}
