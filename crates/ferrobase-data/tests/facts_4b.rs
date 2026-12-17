//! Fact B1 of docs/plans/2026-12-15-packages-4b.md.

use std::sync::{Arc, Mutex};

use rusqlite::hooks::{AuthAction, AuthContext, Authorization};

/// The action, the table and the trigger that runs it, if any.
type Seen = (String, Option<String>);

fn label(action: &AuthAction<'_>) -> Option<String> {
    match action {
        AuthAction::Insert { table_name } => Some(format!("insert:{table_name}")),
        _ => None,
    }
}

#[test]
fn the_accessor_names_the_trigger() {
    let conn = ferrobase_data::connection::open_in_memory().expect("open");
    conn.execute_batch(
        "CREATE TABLE a(id INTEGER PRIMARY KEY); CREATE TABLE b(id INTEGER PRIMARY KEY); \
         CREATE TRIGGER a_t AFTER INSERT ON a BEGIN INSERT INTO b(id) VALUES (NEW.id); END;",
    )
    .expect("schema");
    let seen: Arc<Mutex<Vec<Seen>>> = Arc::new(Mutex::new(Vec::new()));
    let record = seen.clone();
    conn.authorizer(Some(move |context: AuthContext<'_>| {
        if let Some(text) = label(&context.action) {
            record.lock().expect("lock").push((text, context.accessor.map(str::to_string)));
        }
        Authorization::Allow
    }));
    conn.execute("INSERT INTO a(id) VALUES (1)", []).expect("insert");
    let seen = seen.lock().expect("lock").clone();
    assert_eq!(seen, [("insert:a".to_string(), None), ("insert:b".to_string(), Some("a_t".to_string()))]);
}
