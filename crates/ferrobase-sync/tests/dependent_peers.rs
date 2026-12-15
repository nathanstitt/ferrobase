//! A read rule of one package that reads a table of a required peer is recomputed when a row of that table changes.
use ferrobase_data::{PackageName, Peers};
use ferrobase_sync::test_support::{Client, Held, start_with_schemas, test_id};
use serde_json::{Value, json};

const NOTES: &str = r#"{"formatVersion":6,"collections":{"notes":{"fields":{"private":{"type":"bool","required":true,"default":false}},"indexes":[],"rules":{"read":{},"create":null,"update":null,"delete":null}}}}"#;

/// `deals` of `crm`: a deal is readable while its note is not private.
const CRM: &str = r#"{"formatVersion":6,"collections":{"deals":{"fields":{"note":{"type":"relation","target":"notes/notes","onDelete":"restrict","required":false}},"indexes":[],"rules":{"read":{"_exists":{"_collection":"notes/notes","_on":{"id":{"_field":"note"},"private":false}}},"create":null,"update":null,"delete":null}}}}"#;

/// The `change` frames among `frames` as (sub, event, id), after the `commit` frame of `seq`.
fn events(frames: &[Value], seq: u64) -> Vec<(String, String, String)> {
    frames
        .iter()
        .filter(|frame| frame["t"] == "change")
        .map(|frame| {
            assert_eq!(frame["seq"], seq, "{frame}");
            let id = if frame["event"] == "delete" { &frame["id"] } else { &frame["row"]["id"] };
            (frame["sub"].as_str().unwrap().into(), frame["event"].as_str().unwrap().into(), id.as_str().unwrap().into())
        })
        .collect()
}

#[tokio::test]
async fn a_rule_that_reads_a_peer_table_is_recomputed() {
    let notes = Peers::default();
    let crm = Peers { required: [PackageName::parse("notes").unwrap()].into(), ..Peers::default() };
    let server = start_with_schemas(&[("notes", NOTES, notes), ("crm", CRM, crm)]).await;
    let (note, deal) = (test_id("note"), test_id("deal"));
    server
        .write_full(json!([
            {"op": "insert", "collection": "notes/notes", "row": {"id": note, "private": false}},
            {"op": "insert", "collection": "crm/deals", "row": {"id": deal, "note": note}}
        ]))
        .unwrap();

    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let mut held = Held::default();
    client.send(json!({"t": "sub", "id": "s", "collection": "crm/deals", "where": null})).await;
    let snapshot = loop {
        let message = client.next().await;
        held.apply(&message);
        if (message["t"] == "snapshot" && message["sub"] == "s") || (message["t"] == "error" && message["id"] == "s") {
            break message;
        }
    };
    assert_eq!(snapshot["rows"].as_array().unwrap().len(), 1, "the deal of a note that is not private is readable: {snapshot}");

    let hidden = server.write_full(json!([{"op": "update", "collection": "notes/notes", "id": note, "set": {"private": true}}])).unwrap();
    let frames = client.apply_until_commit(&mut held, hidden).await;
    assert_eq!(events(&frames, hidden), [("s".to_string(), "delete".to_string(), deal.clone())]);
    assert_eq!(held.subs["s"].len(), 0);

    // The twin: the note is not private again, and the deal comes back.
    let shown = server.write_full(json!([{"op": "update", "collection": "notes/notes", "id": note, "set": {"private": false}}])).unwrap();
    let frames = client.apply_until_commit(&mut held, shown).await;
    assert_eq!(events(&frames, shown), [("s".to_string(), "insert".to_string(), deal)]);
    assert_eq!(held.subs["s"].len(), 1);
}
