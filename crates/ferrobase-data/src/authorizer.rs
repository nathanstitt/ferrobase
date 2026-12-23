//! The one SQLite authorizer of each connection: a chain of layers. Each connection that [`crate::connection`] opens
//! gets the chain, so no code sets or clears the authorizer of a connection after its open.
//!
//! The chain asks two kinds of layers, and an action is allowed only when each layer allows it:
//!
//! - **The layers of the connection**, given at [`install`] and kept while the connection lives (the guard of the auth
//!   tables of part 1c is one).
//! - **The layers of a statement**, on a stack of the thread ([`push`]): the fence of a raw statement of server code
//!   pushes its layer while the statement is prepared and runs, and its drop takes that layer, and only that layer, off
//!   the stack. SQLite calls the authorizer on the thread that prepares the statement, and a raw statement is prepared
//!   and runs on one thread (its `Statement` cannot leave the thread), so the layer is on the stack for exactly that
//!   time. While it is there it applies to each statement that the thread prepares; no statement of the server is
//!   prepared on that thread in that time (`raw_sql`).
//!
//! Each layer sees each action, also after another layer refused it, so that a layer can count the actions. The first
//! refusal of an action is kept on the thread as the last refusal ([`take_last_refusal`]): the text of the error of a
//! refused statement (SQLite's own text, `not authorized`, names nothing).
//!
//! The authorizer stays the same closure for the life of the connection. SQLite expires each prepared statement of the
//! connection when the authorizer is set (`sqlite3_set_authorizer`), so a layer that comes and goes costs no prepare of
//! the server's cached statements.
use std::cell::{Cell, RefCell};

use rusqlite::{
    Connection,
    hooks::{AuthContext, Authorization},
};

/// One layer of the chain: `Ok` allows the action, `Err` refuses it with a message that names what it refused and no
/// value of the statement.
pub type Layer = Box<dyn FnMut(&AuthContext<'_>) -> Result<(), String> + Send>;

thread_local! {
    /// The layers of the statements that this thread prepares now, with the number of each push.
    static STATEMENT_LAYERS: RefCell<Vec<(u64, Layer)>> = const { RefCell::new(Vec::new()) };
    /// The number of the next push.
    static NEXT_PUSH: Cell<u64> = const { Cell::new(0) };
    /// The message of the last refused action on this thread.
    static LAST_REFUSAL: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// Sets the chain as the authorizer of `conn`, with the layers `layers` for the life of the connection. The open of a
/// connection installs it with no layer; a later call replaces the layers of the connection (each of them), never the
/// layers of a statement. Each chain has, first, the layer that keeps the audit log read-only
/// ([`crate::audit::read_only_layer`], design 4.4): no call can install a chain without it, and its refusal is the
/// message of a refused write of `audit`.
pub fn install(conn: &Connection, given: Vec<Layer>) {
    let mut layers = Vec::with_capacity(given.len() + 1);
    layers.push(crate::audit::read_only_layer());
    layers.extend(given);
    conn.authorizer(Some(move |context: AuthContext<'_>| decide(&mut layers, &context)));
}

/// The answer of the chain to one action.
fn decide(layers: &mut [Layer], context: &AuthContext<'_>) -> Authorization {
    let mut refusal = None;
    for layer in layers.iter_mut() {
        if let Err(message) = layer(context) {
            refusal.get_or_insert(message);
        }
    }
    let stacked = STATEMENT_LAYERS.with(|stack| match stack.try_borrow_mut() {
        Ok(mut stack) => {
            for (_, layer) in stack.iter_mut() {
                if let Err(message) = layer(context) {
                    refusal.get_or_insert(message);
                }
            }
            Ok(())
        }
        // A prepare from inside a layer: no layer can answer it, so it is refused.
        Err(_) => Err("the authorizer was asked again while one of its layers ran".to_string()),
    });
    if let Err(message) = stacked {
        refusal.get_or_insert(message);
    }
    match refusal {
        None => Authorization::Allow,
        Some(message) => {
            LAST_REFUSAL.with(|last| *last.borrow_mut() = Some(message));
            Authorization::Deny
        }
    }
}

/// Puts `layer` on the stack of this thread until the drop of the returned value. The drop takes this layer off, and
/// no other, also when the layers are not dropped in the reverse order of their push.
#[must_use = "the layer is taken off the stack when this value is dropped"]
pub fn push(layer: Layer) -> Pushed {
    let id = NEXT_PUSH.with(|next| {
        let id = next.get();
        next.set(id.wrapping_add(1));
        id
    });
    STATEMENT_LAYERS.with(|stack| stack.borrow_mut().push((id, layer)));
    Pushed { id, _thread: std::marker::PhantomData }
}

/// A layer on the stack of this thread; its drop takes the layer off. It cannot leave the thread.
pub struct Pushed {
    id: u64,
    // The stack is of this thread: the value must be dropped on it.
    _thread: std::marker::PhantomData<*const ()>,
}

impl Drop for Pushed {
    fn drop(&mut self) {
        STATEMENT_LAYERS.with(|stack| stack.borrow_mut().retain(|(id, _)| *id != self.id));
    }
}

/// Takes the message of the last action that the chain refused on this thread. A caller reads it right after the error
/// of a refused statement, on the thread that prepared the statement.
pub fn take_last_refusal() -> Option<String> {
    LAST_REFUSAL.with(|last| last.borrow_mut().take())
}

/// Clears the last refusal of this thread, before a prepare whose refusal the caller reads.
pub fn clear_last_refusal() {
    LAST_REFUSAL.with(|last| *last.borrow_mut() = None);
}

#[cfg(test)]
mod tests {
    use rusqlite::hooks::AuthAction;

    use super::*;

    /// A layer that refuses each new table whose name is `name`.
    fn refuse_table(name: &'static str) -> Layer {
        Box::new(move |context: &AuthContext<'_>| match context.action {
            AuthAction::CreateTable { table_name } if table_name == name => Err(format!("no {name}")),
            _ => Ok(()),
        })
    }

    fn create(conn: &Connection, name: &str) -> Result<(), Option<String>> {
        conn.execute_batch(&format!("CREATE TABLE {name} (a)")).map_err(|_| take_last_refusal())
    }

    /// The drop of a pushed layer takes off that layer only, also out of the order of the pushes; the layers of the
    /// connection stay; each refusal is the last refusal of the thread.
    #[test]
    fn a_pushed_layer_leaves_alone_and_the_connection_layers_stay() {
        let conn = crate::connection::open_in_memory().unwrap();
        install(&conn, vec![refuse_table("c")]);
        let first = push(refuse_table("a"));
        let second = push(refuse_table("b"));
        assert_eq!(create(&conn, "a"), Err(Some("no a".to_string())));
        assert_eq!(create(&conn, "b"), Err(Some("no b".to_string())));
        drop(first);
        assert_eq!(create(&conn, "a"), Ok(()));
        assert_eq!(create(&conn, "b"), Err(Some("no b".to_string())), "the second layer is still on");
        drop(second);
        assert_eq!(create(&conn, "b"), Ok(()));
        assert_eq!(create(&conn, "c"), Err(Some("no c".to_string())), "the layer of the connection stays");
    }

    /// Each layer sees each action, also after another layer refused it; the first refusal is the message.
    #[test]
    fn each_layer_sees_each_action_and_the_first_refusal_is_kept() {
        let conn = crate::connection::open_in_memory().unwrap();
        let seen = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = seen.clone();
        install(&conn, vec![refuse_table("t")]);
        let _counting = push(Box::new(move |context: &AuthContext<'_>| {
            counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            match context.action {
                AuthAction::CreateTable { .. } => Err("the counting layer refuses too".to_string()),
                _ => Ok(()),
            }
        }));
        assert_eq!(create(&conn, "t"), Err(Some("no t".to_string())));
        assert!(seen.load(std::sync::atomic::Ordering::SeqCst) > 0);
    }
}
