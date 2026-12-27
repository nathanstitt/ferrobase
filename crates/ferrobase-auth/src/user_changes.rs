//! Each `users` commit reaches auth (rulings R-c and R-f; spec 9.4, 29a; plan Task 15). The triggers of `users` write
//! `_auth_changes`; the writer gives the new rows to `Options::on_user_changes` on the writer thread, after each write
//! path. That callback must not wait, and the effects need the writer, so [`UserChanges`] puts the rows on a channel,
//! and one worker thread gives them to [`Auth::users_changed`].
//!
//! A row leaves `_auth_changes` only in the transaction that does its effect (review 15, item 1). So a stop between a
//! commit and its effect, or an effect that fails, loses no change: the next open gives each row that is left, and a
//! failed effect asks the writer to give the rows again at its next write path.
//!
//! The database is opened before the auth service (`Auth::open` needs it), so the callback is made first and the
//! service is attached after: [`UserChanges::attach`] does the rows that came before (each row that is left, given at
//! `install`) on the caller's thread, before the server listens, and then starts the worker.
use std::sync::{
    Arc, Mutex, PoisonError, Weak,
    atomic::{AtomicU64, Ordering},
    mpsc::{Receiver, Sender, channel},
};

use ferrobase_data::{UserChange, UserId, WriteError};
use rusqlite::{OptionalExtension as _, params};
use serde_json::json;

use crate::{
    AuthError, AuthResult,
    events::{EventFields, Source, record_in},
    schema::DISABLE_REVOKED,
    service::{Actor, Auth},
    sessions::{Ended, Which, storage},
};

/// The batches that the callback sent and the worker handled, for a test that waits until each is handled.
#[derive(Default)]
struct Counts {
    sent: AtomicU64,
    handled: AtomicU64,
    changed: tokio::sync::Notify,
}

/// The cell between `Options::on_user_changes` and the auth service.
pub struct UserChanges {
    sender: Mutex<Sender<Vec<UserChange>>>,
    receiver: Mutex<Option<Receiver<Vec<UserChange>>>>,
    counts: Arc<Counts>,
}

impl std::fmt::Debug for UserChanges {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UserChanges").finish_non_exhaustive()
    }
}

impl UserChanges {
    /// A cell with no service yet: the rows wait on its channel.
    #[must_use]
    pub fn new() -> Arc<UserChanges> {
        let (sender, receiver) = channel();
        Arc::new(UserChanges { sender: Mutex::new(sender), receiver: Mutex::new(Some(receiver)), counts: Arc::default() })
    }

    /// The callback for `Options::on_user_changes`. It never waits: it puts the rows on the channel.
    #[must_use = "the callback does nothing until it is put in the database options"]
    pub fn callback(&self) -> Box<dyn Fn(Vec<UserChange>) + Send> {
        let sender = self.sender.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let counts = self.counts.clone();
        Box::new(move |changes| {
            counts.sent.fetch_add(1, Ordering::SeqCst);
            if sender.send(changes).is_err() {
                // The rows stay in the table: the next open gives them.
                tracing::error!("the user changes have no receiver: the auth service is gone");
            }
        })
    }

    /// Gives the rows to `auth`: first the rows that wait now, on this thread (call it before the server listens), then
    /// each later row on a worker thread. The worker holds the service weakly; it ends when the database closes.
    ///
    /// # Errors
    ///
    /// `storage` on a second call, or when the worker thread cannot start.
    pub fn attach(&self, auth: &Arc<Auth>) -> AuthResult<()> {
        let receiver = self
            .receiver
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
            .ok_or_else(|| AuthError::storage("the user changes are attached already"))?;
        let counts = self.counts.clone();
        let skipped = self.counts.clone();
        let handle = move |auth: &Auth, changes: Vec<UserChange>| {
            auth.users_changed(changes);
            counts.handled.fetch_add(1, Ordering::SeqCst);
            counts.changed.notify_waiters();
        };
        while let Ok(changes) = receiver.try_recv() {
            handle(auth, changes);
        }
        let service: Weak<Auth> = Arc::downgrade(auth);
        ferrobase_spawn::thread("ferrobase-auth-user-changes")
            .spawn(move || {
                while let Ok(changes) = receiver.recv() {
                    // A service that has stopped does nothing: the rows stay in the table for the next open. The batch
                    // counts as handled, so that `settled` of a stop does not wait for it.
                    match service.upgrade() {
                        Some(auth) => handle(&auth, changes),
                        None => {
                            skipped.handled.fetch_add(1, Ordering::SeqCst);
                            skipped.changed.notify_waiters();
                        }
                    }
                }
            })
            .map_err(|error| AuthError::storage(format!("the thread of the user changes does not start: {error}")))?;
        Ok(())
    }

    /// Ends when each batch that the callback sent so far is handled. The stop of a backend and the close of an instance
    /// wait for it before the database stops, so that no effect writes while the writer stops. It waits for an event.
    pub async fn settled(&self) {
        loop {
            let changed = self.counts.changed.notified();
            tokio::pin!(changed);
            // Registered before the counts are read, so a change between the read and the wait is not lost.
            changed.as_mut().enable();
            if self.counts.handled.load(Ordering::SeqCst) >= self.counts.sent.load(Ordering::SeqCst) {
                return;
            }
            changed.await;
        }
    }
}

impl Auth {
    /// The effect of spec 29a for each `users` change, whoever wrote it (rulings R-c and R-f; decisions P11 and P13). A
    /// delete or a disable closes each socket of the user with 4003 (API tokens included) at once, then ends each
    /// session of the user (the rows, the ended-session set, the pending steps, and the impersonation sessions on and
    /// by the user). `superuser` false ends the impersonation sessions that the user started. A change of `role` closes
    /// the user's sockets with 4004 and keeps the sessions.
    ///
    /// Each change row leaves `_auth_changes` in the transaction of its effect (review 15, item 1). A row that is gone
    /// was done already (a change can come two times), and is skipped. A failed effect keeps its row and asks the
    /// writer to give the rows again at its next write path.
    ///
    /// It waits for the writer: never call it on the writer thread ([`UserChanges`] calls it on its worker).
    pub fn users_changed(&self, changes: Vec<UserChange>) {
        for change in changes {
            match self.user_change_is_open(&change) {
                Ok(true) => {}
                Ok(false) => continue,
                Err(error) => {
                    tracing::error!(code = error.code, message = %error.message, "a user change cannot be read");
                    self.db.user_changes_again();
                    continue;
                }
            }
            if let Err(error) = self.apply_user_change(&change) {
                tracing::error!(
                    kind = %change.kind,
                    code = error.code,
                    message = %error.message,
                    "a user change was not applied; it is tried again at the next commit"
                );
                self.db.user_changes_again();
            }
        }
    }

    /// True while the row of `change` is in `_auth_changes`.
    fn user_change_is_open(&self, change: &UserChange) -> AuthResult<bool> {
        let (n, user, kind) = (change.n, change.user.clone(), change.kind.clone());
        let found = self
            .db
            .auth_read(move |conn| {
                conn.query_row("SELECT 1 FROM _auth_changes WHERE n = ?1 AND user = ?2 AND kind = ?3", params![n, user, kind], |_| Ok(()))
                    .optional()
            })
            .map_err(storage)?;
        Ok(found.is_some())
    }

    /// The effect of one change, and the delete of its row in the same transaction.
    fn apply_user_change(&self, change: &UserChange) -> AuthResult<()> {
        let user = UserId::from(change.user.clone());
        match change.kind.as_str() {
            "deleted" | "disabled" => {
                // A disable that is applied after a re-enable (its first effect failed) must not end the sessions
                // that the user made after the re-enable (review 16, item 6): with the user enabled now, it ends only
                // the sessions that existed at the disable (`upto`), and their sockets only.
                let stale = change.kind == "disabled" && self.user_enabled_now(&user)?;
                if !stale {
                    // The row says it already: the sockets close first (review 15, item 2).
                    self.sockets.end_user(&user);
                }
                #[cfg(feature = "test-support")]
                if let Some(step) = self.take_user_change_hold() {
                    step.wait();
                }
                let reason = if change.kind == "deleted" { "deleted" } else { "disabled" };
                // The trigger revoked the API tokens of the user (review 28, item 2). Their sockets close also when
                // the user is enabled again by now, as the sockets of the old sessions do.
                // On the stale path the token sockets also close by user (review 29): a row that a trim or another
                // path removed first cannot leave a socket of a revoked token open. The sessions' sockets stay.
                if stale {
                    self.sockets.end_user_api_tokens(&user);
                }
                for id in self.disable_revoked_tokens(&user)? {
                    self.sockets.end_api_token(&id);
                }
                self.end_with_row(change, move |auth, tx, now, upto| {
                    // The trigger has no clock: the time of this run becomes the time of the revoke. An app password
                    // secret that the trigger marked gets its time and its event from the revoke of its row (the kind
                    // `app_password_revoked`), so that it has one event, `app_password.revoked`.
                    tx.execute(
                        "UPDATE _api_tokens SET revoked_at = ?1 WHERE user = ?2 AND kind = 'personal' AND revoked_at = ?3",
                        params![now, user.as_str(), DISABLE_REVOKED],
                    )?;
                    // A device that a revoked token registered ends with the token.
                    tx.execute(
                        "DELETE FROM _push_devices WHERE user = ?1 AND session IN \
                         (SELECT id FROM _api_tokens WHERE user = ?1 AND revoked_at IS NOT NULL)",
                        [user.as_str()],
                    )?;
                    let enabled: Option<bool> = tx
                        .query_row("SELECT \"disabled\" = 0 FROM \"users\" WHERE \"id\" = ?1", [user.as_str()], |row| row.get(0))
                        .optional()?;
                    // A disable deletes the user's app passwords (plan dav-1a, ruling 14): the delete is the revoke of
                    // each row, a change that the clients see, and the path that writes the time of each secret that
                    // the disable trigger marked. When the user is enabled again by now, only the rows whose secret is
                    // revoked go: an app password made after the enable stays live, as a session made then does
                    // (review 16, item 6). The test is "revoked", not "marked": the change of an app password delete
                    // that ran first wrote the time of each marked secret of the user, also of those that the disable
                    // marked, and their rows must not stay. A delete of the user took the rows already by the cascade.
                    if enabled == Some(true) {
                        tx.execute(
                            "DELETE FROM app_passwords WHERE user = ?1 AND id IN \
                             (SELECT id FROM _api_tokens WHERE user = ?1 AND kind = 'app_password' AND revoked_at IS NOT NULL)",
                            [user.as_str()],
                        )?;
                    } else {
                        tx.execute("DELETE FROM app_passwords WHERE user = ?1", [user.as_str()])?;
                    }
                    if reason == "disabled"
                        && enabled == Some(true)
                        && let Some(upto) = upto
                    {
                        return auth.end_older_in(tx, &user, upto, reason, now);
                    }
                    let mut ended = auth.end_all_in(tx, &user, reason, now)?;
                    ended.extend(auth.ended_in(tx, Which::ImpersonationBy(&user), reason, now)?);
                    Ok(ended)
                })
            }
            // A change of role and the loss of `superuser` change the trust in the account: their triggers deleted each
            // open mail token and the live OTP code of the user in the commit of the change, on each path (review 23,
            // item 1; final review of 1c, item 5), so that a caller reads the effect after its own write.
            "superuser_removed" => {
                #[cfg(feature = "test-support")]
                if let Some(step) = self.take_user_change_hold() {
                    step.wait();
                }
                self.end_with_row(change, move |auth, tx, now, _| {
                    Ok(auth.ended_in(tx, Which::ImpersonationBy(&user), "superuser_removed", now)?)
                })
            }
            "role" => {
                self.sockets.refresh_user(&user);
                #[cfg(feature = "test-support")]
                if let Some(step) = self.take_user_change_hold() {
                    step.wait();
                }
                self.end_with_row(change, |_, _, _, _| Ok(Vec::new()))
            }
            // The trigger `app_passwords_revoke` marked the secret of a deleted row of `app_passwords` (plan dav-1a,
            // ruling 11): the secret is refused from the commit of the delete, and this run writes its time and the
            // event. It writes each marked secret of the user, so a change that comes two times writes nothing again.
            "app_password_revoked" => {
                #[cfg(feature = "test-support")]
                if let Some(step) = self.take_user_change_hold() {
                    step.wait();
                }
                self.end_with_row(change, move |_, tx, now, _| {
                    app_passwords_revoked_in(tx, user.as_str(), now)?;
                    Ok(Vec::new())
                })
            }
            other => {
                tracing::error!(kind = other, "a user change of an unknown kind; its row goes");
                self.end_with_row(change, |_, _, _, _| Ok(Vec::new()))
            }
        }
    }

    /// The ids of the API tokens (the kind `personal`) of `user` that the disable trigger revoked and whose time is not
    /// written yet.
    fn disable_revoked_tokens(&self, user: &UserId) -> AuthResult<Vec<String>> {
        let id = user.as_str().to_string();
        self.db
            .auth_read(move |conn| {
                conn.prepare("SELECT id FROM _api_tokens WHERE user = ?1 AND kind = 'personal' AND revoked_at = ?2")?
                    .query_map(params![id, DISABLE_REVOKED], |row| row.get(0))?
                    .collect()
            })
            .map_err(storage)
    }

    /// True when the users row of `user` exists and is not disabled.
    fn user_enabled_now(&self, user: &UserId) -> AuthResult<bool> {
        let id = user.as_str().to_string();
        let enabled: Option<bool> = self
            .db
            .auth_read(move |conn| {
                conn.query_row("SELECT \"disabled\" = 0 FROM \"users\" WHERE \"id\" = ?1", [id], |row| row.get(0)).optional()
            })
            .map_err(storage)?;
        Ok(enabled == Some(true))
    }

    /// One system write: the ends of `end` (which gets the row's `upto`: the last number of the session sequence at a
    /// disable) and the delete of the row of `change`; then the ended-session set and the sockets.
    fn end_with_row(
        &self,
        change: &UserChange,
        end: impl FnOnce(&Auth, &rusqlite::Transaction<'_>, i64, Option<i64>) -> Result<Ended, WriteError> + Send + 'static,
    ) -> AuthResult<()> {
        #[cfg(feature = "test-support")]
        if self.take_user_change_failure() {
            return Err(AuthError::storage("a failure that a test asked for"));
        }
        let auth = self.arc()?;
        let now = self.timer.now_ms();
        let (n, user, kind) = (change.n, change.user.clone(), change.kind.clone());
        let (_, ended) = self
            .db
            .system_write(Vec::new(), move |tx| -> Result<Ended, WriteError> {
                let upto: Option<Option<i64>> = tx
                    .query_row("SELECT upto FROM _auth_changes WHERE n = ?1 AND user = ?2 AND kind = ?3", params![n, user, kind], |row| {
                        row.get(0)
                    })
                    .optional()?;
                // Gone: another delivery of the same row did it.
                let Some(upto) = upto else {
                    return Ok(Vec::new());
                };
                // The effect runs before the delete of the row: an effect can add a change row (the delete of the app
                // passwords at a disable sets off their trigger). `n` has no AUTOINCREMENT, so after a delete of the
                // last row a new row takes its `n` again, and the writer, which gives the rows above the last `n` before
                // this write, would not give it.
                let ended = end(&auth, tx, now, upto)?;
                tx.execute("DELETE FROM _auth_changes WHERE n = ?1 AND user = ?2 AND kind = ?3", params![n, user, kind])?;
                Ok(ended)
            })
            .map_err(storage)?;
        self.after_end(ended);
        Ok(())
    }
}

/// Writes in `tx` the time `now` to each app password secret of `user` that a trigger marked (`DISABLE_REVOKED`), with
/// one event `app_password.revoked` for each (plan dav-1a, ruling 11). The event names the id only: no secret.
///
/// # Errors
///
/// The error of a statement or of the event.
fn app_passwords_revoked_in(tx: &rusqlite::Transaction<'_>, user: &str, now: i64) -> Result<(), WriteError> {
    let marked: Vec<String> = tx
        .prepare("SELECT id FROM _api_tokens WHERE user = ?1 AND kind = 'app_password' AND revoked_at = ?2 ORDER BY id")?
        .query_map(params![user, DISABLE_REVOKED], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let source = Source::default();
    for id in marked {
        tx.execute("UPDATE _api_tokens SET revoked_at = ?1 WHERE id = ?2", params![now, id])?;
        let fields = EventFields {
            at: now,
            user: Some(user),
            actor: Some(&Actor::System),
            session: None,
            api_token: None,
            source: &source,
            detail: json!({"appPasswordId": id}),
        };
        record_in(tx, "app_password.revoked", fields)?;
    }
    Ok(())
}
