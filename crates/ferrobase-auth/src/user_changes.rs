//! Each `users` commit reaches auth (rulings R-c and R-f; spec 9.4, 29a; plan Task 15). The triggers of `users` write
//! `_auth_changes`; the writer drains it after each write path and gives the rows to `Options::on_user_changes` on the
//! writer thread. That callback must not wait, and the effects need the writer, so [`UserChanges`] puts the rows on a
//! channel, and one worker thread gives them to [`Auth::users_changed`].
//!
//! The database is opened before the auth service (`Auth::open` needs it), so the callback is made first and the
//! service is attached after: [`UserChanges::attach`] does the rows that came before (rows that a stop left, given at
//! `install`) on the caller's thread, before the server listens, and then starts the worker.
use std::sync::{
    Arc, Mutex, PoisonError, Weak,
    mpsc::{Receiver, Sender, channel},
};

use ferrobase_data::{UserChange, UserId, WriteError};

use crate::{
    AuthError, AuthResult,
    service::{Actor, Auth},
    sessions::{Which, storage},
};

/// The cell between `Options::on_user_changes` and the auth service.
pub struct UserChanges {
    sender: Mutex<Sender<Vec<UserChange>>>,
    receiver: Mutex<Option<Receiver<Vec<UserChange>>>>,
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
        Arc::new(UserChanges { sender: Mutex::new(sender), receiver: Mutex::new(Some(receiver)) })
    }

    /// The callback for `Options::on_user_changes`. It never waits: it puts the rows on the channel.
    #[must_use = "the callback does nothing until it is put in the database options"]
    pub fn callback(&self) -> Box<dyn Fn(Vec<UserChange>) + Send> {
        let sender = self.sender.lock().unwrap_or_else(PoisonError::into_inner).clone();
        Box::new(move |changes| {
            if sender.send(changes).is_err() {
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
        while let Ok(changes) = receiver.try_recv() {
            auth.users_changed(changes);
        }
        let service: Weak<Auth> = Arc::downgrade(auth);
        std::thread::Builder::new()
            .name("ferrobase-auth-user-changes".into())
            .spawn(move || {
                while let Ok(changes) = receiver.recv() {
                    // A service that has stopped needs no change: its sessions and sockets are gone with it.
                    if let Some(auth) = service.upgrade() {
                        auth.users_changed(changes);
                    }
                }
            })
            .map_err(|error| AuthError::storage(format!("the thread of the user changes does not start: {error}")))?;
        Ok(())
    }
}

impl Auth {
    /// The effect of spec 29a for each `users` change, whoever wrote it (rulings R-c and R-f; decisions P11 and P13). A
    /// delete or a disable ends each session of the user (the rows, the ended-session set, the pending steps, and the
    /// impersonation sessions on and by the user) and closes each socket of the user with 4003, API tokens included.
    /// `superuser` false ends the impersonation sessions that the user started. A change of `role` closes the user's
    /// sockets with 4004 and keeps the sessions. An end that an auth function did already is a no-op.
    ///
    /// It waits for the writer: never call it on the writer thread ([`UserChanges`] calls it on its worker).
    pub fn users_changed(&self, changes: Vec<UserChange>) {
        for change in changes {
            let user = UserId::from(change.user.clone());
            let done = match change.kind.as_str() {
                kind @ ("deleted" | "disabled") => self.end_user_sessions(&user, kind).map(|_| self.sockets.end_user(&user)),
                "superuser_removed" => {
                    self.end_sessions(Which::ImpersonationBy(&user), "superuser_removed", &Actor::System, None).map(|_| ())
                }
                "role" => {
                    self.sockets.refresh_user(&user);
                    Ok(())
                }
                other => {
                    tracing::error!(kind = other, "a user change of an unknown kind");
                    Ok(())
                }
            };
            if let Err(error) = done {
                tracing::error!(kind = %change.kind, code = error.code, message = %error.message, "a user change was not applied");
                // The sockets close all the same: a socket must not outlive a user that is gone or disabled.
                if matches!(change.kind.as_str(), "deleted" | "disabled") {
                    self.sockets.end_user(&user);
                }
            }
        }
    }

    /// Ends each session of `user` and each session that one of them started, the impersonation sessions that the user
    /// started, and the pending steps, with `reason`.
    fn end_user_sessions(&self, user: &UserId, reason: &str) -> AuthResult<usize> {
        let auth = self.arc()?;
        let now = self.timer.now_ms();
        let (user, reason) = (user.clone(), reason.to_string());
        let (_, ended) = self
            .db
            .system_write(Vec::new(), move |tx| -> Result<_, WriteError> {
                let mut ended = auth.end_all_in(tx, &user, &reason, now)?;
                ended.extend(auth.ended_in(tx, Which::ImpersonationBy(&user), &reason, now)?);
                Ok(ended)
            })
            .map_err(storage)?;
        let count = ended.len();
        self.after_end(ended);
        Ok(count)
    }
}
