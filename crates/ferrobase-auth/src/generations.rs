//! The generations of a session's pairs (G114): the state of an open refresh anchor, the rules of a verified refresh
//! token, and the confirmation of a candidate.
//!
//! An **anchor** is the refresh token that the last rotation used. The **candidates** are the pairs made from it:
//! generations `anchor_low ..= high_generation`. The first candidate that the server sees wins; the others are **dead**.
use ferrobase_data::WriteError;
use ferrobase_sync::auth::AuthRefusal;
use rusqlite::{OptionalExtension as _, Transaction, params};
use serde_json::json;
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, MutexGuard, PoisonError},
};

use crate::{
    AuthError, AuthResult,
    events::{EventFields, Source, record_in},
    secrets::WrapLabel,
    service::Auth,
    sessions::{Channel, Ended, SESSIONS, Which, new_refresh},
};

/// The reissues from one anchor (G114 R9 and R11): one more need is reuse.
pub(crate) const REISSUE_LIMIT: i64 = 3;

/// The dead rows of a session whose access tokens can still live (G114 section 10): one more ends the session.
pub(crate) const LIVE_DEAD_ROWS_LIMIT: i64 = 8;

/// What a check of the `gen` of an access token needs of its session ([`Auth::check_generation`]).
pub(crate) struct GenerationState {
    /// The first and the last generation of the candidates of the open anchor.
    pub(crate) candidates: Option<(i64, i64)>,
    /// The dead ranges, as (low, high).
    pub(crate) dead: Vec<(i64, i64)>,
}

/// What [`Auth::bearer`] knows of the generations of each session, as it reads no session row (G114 4.4).
#[derive(Default)]
pub(crate) struct GenerationMap {
    sessions: HashMap<String, Known>,
}

#[derive(Default)]
struct Known {
    /// The highest generation that a change told of.
    high: i64,
    /// The first candidate of the open anchor.
    low: Option<i64>,
    /// The dead ranges, as (low, high, until).
    dead: Vec<(i64, i64, i64)>,
}

impl GenerationMap {
    /// Sets the candidates of `session`: `low..=high`, or none with `low` null. Two changes can get here out of the order
    /// of their commits. A mint raises `high` and a confirmation closes the anchor at the same `high`, so an older change
    /// is the one with the lower pair (`high`, closed), and it changes nothing.
    fn set_candidates(&mut self, session: &str, high: i64, low: Option<i64>) {
        let known = self.sessions.entry(session.to_string()).or_default();
        if (high, low.is_none()) >= (known.high, known.low.is_none()) {
            (known.high, known.low) = (high, low);
        }
    }

    fn add_dead(&mut self, session: &str, dead: &[(i64, i64)], until: i64) {
        if !dead.is_empty() {
            let known = self.sessions.entry(session.to_string()).or_default();
            known.dead.extend(dead.iter().map(|&(low, high)| (low, high, until)));
        }
    }

    pub(crate) fn forget(&mut self, session: &str) {
        self.sessions.remove(session);
    }

    /// Forgets the dead ranges whose access tokens all expired, and each session that then has nothing to check.
    pub(crate) fn drop_expired(&mut self, now: i64) {
        self.sessions.retain(|_, known| {
            known.dead.retain(|&(_, _, until)| until > now);
            known.low.is_some() || !known.dead.is_empty()
        });
    }

    fn state(&self, session: &str) -> Option<GenerationState> {
        self.sessions.get(session).map(|known| GenerationState {
            candidates: known.low.map(|low| (low, known.high)),
            dead: known.dead.iter().map(|&(low, high, _)| (low, high)).collect(),
        })
    }
}

/// The entry of a confirmation that is pending. It goes when its write ends, also with an error (M7), and also when the
/// task panics or never runs.
struct Pending {
    auth: Arc<Auth>,
    key: (String, i64),
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.auth.pending().remove(&self.key);
        #[cfg(feature = "test-support")]
        self.auth.confirmation_attempts.send_modify(|count| *count += 1);
    }
}

#[cfg(test)]
mod map_tests {
    use super::GenerationMap;

    #[test]
    fn a_session_with_nothing_to_check_leaves_the_map() {
        let mut map = GenerationMap::default();
        map.set_candidates("confirmed", 1, Some(1));
        map.set_candidates("confirmed", 1, None);
        map.set_candidates("open", 1, Some(1));
        map.add_dead("dead", &[(2, 2)], 10);
        map.add_dead("expired", &[(2, 2)], 9);
        map.drop_expired(9);
        let mut left: Vec<&str> = map.sessions.keys().map(String::as_str).collect();
        left.sort_unstable();
        assert_eq!(left, ["dead", "open"]);
    }
}

/// A committed change of the generations of a session.
pub(crate) struct Change {
    pub(crate) session: String,
    /// The highest generation ever minted.
    pub(crate) high: i64,
    /// The first candidate of the open anchor; `None` after a confirmation.
    pub(crate) low: Option<i64>,
    /// The ranges that are dead now, as (low, high).
    pub(crate) dead: Vec<(i64, i64)>,
    /// Until when an access token of a dead range can live.
    pub(crate) until: i64,
}

impl Auth {
    /// The only check of the `gen` of an access token (G114 R1), with the state that the caller read from the database,
    /// or with `None` the state of the map. A dead generation is refused. A candidate is confirmed, and the caller does
    /// not wait for that write (R4). Each other generation passes and confirms nothing (R3).
    ///
    /// # Errors
    ///
    /// [`AuthRefusal::InvalidToken`] for a dead generation.
    pub(crate) fn check_generation(&self, sid: &str, generation: i64, state: Option<&GenerationState>) -> Result<(), AuthRefusal> {
        let mapped;
        let state = match state {
            Some(state) => Some(state),
            None => {
                mapped = self.generation_map().state(sid);
                mapped.as_ref()
            }
        };
        let Some(state) = state else { return Ok(()) };
        if state.dead.iter().any(|&(low, high)| (low..=high).contains(&generation)) {
            return Err(AuthRefusal::InvalidToken);
        }
        if state.candidates.is_some_and(|(low, high)| (low..=high).contains(&generation)) {
            self.confirm_soon(sid, generation);
        }
        Ok(())
    }

    /// Asks for the confirmation of candidate `k` in a write of its own, at most one pending for each (session, k)
    /// (G114 R4). Not inline: the caller can hold the writer.
    fn confirm_soon(&self, session: &str, k: i64) {
        let key = (session.to_string(), k);
        if !self.pending().insert(key.clone()) {
            return;
        }
        let Ok(auth) = self.arc() else {
            self.pending().remove(&key);
            tracing::warn!("a candidate was not confirmed: the auth service has stopped");
            return;
        };
        let pending = Pending { auth, key };
        drop(ferrobase_spawn::spawn_blocking_on(&self.runtime, move || pending.auth.write_confirmation(&pending.key)));
    }

    fn write_confirmation(self: &Arc<Self>, key: &(String, i64)) {
        #[cfg(feature = "test-support")]
        if let Some(step) = self.take_confirmation_hold() {
            step.wait();
        }
        #[cfg(feature = "test-support")]
        let fail = self.take_confirmation_failure();
        #[cfg(not(feature = "test-support"))]
        let fail = false;
        #[cfg(feature = "test-support")]
        self.panic_a_confirmation();
        let now = self.timer.now_ms();
        let (auth, id, k) = (self.clone(), key.0.clone(), key.1);
        let written = self.db.system_write(Vec::new(), move |tx| {
            if fail {
                return Err(WriteError::Storage("a test failed the confirmation".into()));
            }
            auth.confirm_candidate_in(tx, &id, k, now, &Source::default())
        });
        match written {
            Ok((_, Some(confirmed))) => {
                self.after_change(confirmed.change);
                self.after_end(confirmed.ended);
            }
            Ok((_, None)) => {}
            Err(error) => tracing::warn!(%error, "a confirmation of a candidate was not written; the next use tries again"),
        }
    }

    /// The generations of `session` whose confirmation is pending.
    pub(crate) fn pending_confirmations_of(&self, session: &str) -> Vec<i64> {
        self.pending().iter().filter(|(id, _)| id == session).map(|&(_, k)| k).collect()
    }

    fn pending(&self) -> MutexGuard<'_, HashSet<(String, i64)>> {
        self.pending_confirmations.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn generation_map(&self) -> MutexGuard<'_, GenerationMap> {
        self.generations.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// After the commit of a change: the map, then the sockets of the dead ranges (G114 R2).
    pub(crate) fn after_change(&self, change: Change) {
        {
            let mut map = self.generation_map();
            map.set_candidates(&change.session, change.high, change.low);
            map.add_dead(&change.session, &change.dead, change.until);
        }
        if !change.dead.is_empty() {
            let dead: Vec<_> = change.dead.iter().map(|&(low, high)| (change.session.clone(), low, high)).collect();
            self.sockets.refuse_generations(&dead);
        }
    }

    /// Fills the map from the database at the start (G114 4.4 and 11).
    pub(crate) fn fill_generations(&self) -> AuthResult<()> {
        type Open = (String, i64, i64);
        type Dead = (String, i64, i64, i64);
        // Each dead row, also one past its `until`: only the trim decides that a row is over (a clock that jumped).
        let (open, dead): (Vec<Open>, Vec<Dead>) = self
            .db
            .auth_read(|conn| {
                let open = conn
                    .prepare(
                        "SELECT id, anchor_low, high_generation FROM _sessions \
                         WHERE anchor_generation IS NOT NULL AND ended_at IS NULL",
                    )?
                    .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
                    .collect::<rusqlite::Result<_>>()?;
                let dead = conn
                    .prepare("SELECT session, low, high, until FROM _session_dead_pairs")?
                    .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))?
                    .collect::<rusqlite::Result<_>>()?;
                Ok((open, dead))
            })
            .map_err(|error| AuthError::storage(format!("the generations of the sessions cannot be read: {error}")))?;
        let mut map = self.generation_map();
        for (session, low, high) in open {
            map.set_candidates(&session, high, Some(low));
        }
        for (session, low, high, until) in dead {
            map.add_dead(&session, &[(low, high)], until);
        }
        Ok(())
    }

    /// [`Auth::confirm_in`] with the refresh token hash of candidate `k`, made from the session's family key. `Ok(None)`
    /// also for an ended session.
    pub(crate) fn confirm_candidate_in(
        &self,
        tx: &Transaction<'_>,
        session: &str,
        k: i64,
        now: i64,
        source: &Source,
    ) -> Result<Option<Confirmed>, WriteError> {
        let family_key: Option<Option<Vec<u8>>> =
            tx.query_row("SELECT family_key FROM _sessions WHERE id = ?1 AND ended_at IS NULL", [session], |row| row.get(0)).optional()?;
        let Some(family_key) = family_key.flatten() else { return Ok(None) };
        let sealing = |error: AuthError| WriteError::Storage(error.message);
        // Read on the writer, where a master key rotation swaps it (spec 10).
        let family = self.master().wrap_key(WrapLabel::RefreshFamily).open(SESSIONS, session.as_bytes(), &family_key).map_err(sealing)?;
        let (_, hash) = new_refresh(&family, session, k).map_err(sealing)?;
        self.confirm_in(tx, session, k, &hash, now, source)
    }
}

/// The open anchor of a session (G114 spec 4.2).
pub(crate) struct Anchor {
    /// The generation of the anchor.
    pub(crate) generation: i64,
    /// The first generation minted from it.
    pub(crate) low: i64,
    /// The time of the rotation from it; the cap counts from here.
    pub(crate) rotated_at: i64,
}

/// A late slot (G114 R6 and M1): an anchor that a confirmation closed.
pub(crate) struct LateSlot {
    pub(crate) generation: Option<i64>,
    pub(crate) until: Option<i64>,
    pub(crate) seen: i64,
}

/// The columns of a session row that the rules of a refresh token read.
pub(crate) struct Generations {
    /// The latest candidate, or the confirmed current generation.
    pub(crate) current: i64,
    /// The highest generation ever minted.
    pub(crate) high: i64,
    pub(crate) anchor: Option<Anchor>,
    pub(crate) prev_until: Option<i64>,
    pub(crate) grace_pair: Option<Vec<u8>>,
    pub(crate) grace_replays: i64,
    pub(crate) reissues: i64,
    pub(crate) late: [LateSlot; 2],
}

/// The times of the settings that the rules use, in milliseconds.
#[derive(Clone, Copy)]
pub(crate) struct Windows {
    /// `auth.refreshGraceSeconds`.
    pub(crate) grace_ms: i64,
    /// `auth.refreshPreviousMaxSeconds`.
    pub(crate) previous_max_ms: i64,
}

impl Windows {
    /// The cap of an open anchor from its rotation (G114 section 6): 0 with no grace time, else never below it.
    fn cap_ms(self) -> i64 {
        if self.grace_ms == 0 { 0 } else { self.previous_max_ms.max(self.grace_ms) }
    }
}

/// What a verified refresh token of a live session gets.
pub(crate) enum Step {
    /// Theft or an old copy: the session ends, with this cause of `session.reuse`.
    Reuse(&'static str),
    /// R7: the current token, with no open anchor, rotates.
    Rotate,
    /// R5: a candidate is confirmed, then rotates.
    ConfirmAndRotate,
    /// R8: the sealed latest candidate again.
    Replay(Vec<u8>),
    /// R9 and R10: a new candidate from the anchor, with this cause of `session.reissue`.
    Reissue(&'static str),
    /// R14: a late copy of an anchor that a confirmation closed. `slot` is 0 or 1.
    Superseded { slot: usize },
}

/// The rule for the verified refresh token of generation `x` (G114 sections 5.2 to 5.4), in the order of the rules.
pub(crate) fn step(
    tx: &Transaction<'_>,
    session: &str,
    state: &mut Generations,
    x: i64,
    channel: Channel,
    now: i64,
    windows: Windows,
) -> rusqlite::Result<Step> {
    // R13, before the candidate check (P1).
    let dead: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM _session_dead_pairs WHERE session = ?1 AND ?2 BETWEEN low AND high)",
        params![session, x],
        |row| row.get(0),
    )?;
    if dead {
        return Ok(Step::Reuse("dead_pair"));
    }
    match &state.anchor {
        // R5.
        Some(anchor) if (anchor.low..=state.high).contains(&x) => return Ok(Step::ConfirmAndRotate),
        // R8 to R12.
        Some(anchor) if x == anchor.generation => {
            // A clock that went back after the rotation is inside the cap (R12).
            let within = now < anchor.rotated_at.saturating_add(windows.cap_ms());
            // The window of the latest candidate runs from its making to `prev_until`: a clock that went back does
            // not stretch it (review 10, item 4).
            let replay_left = within
                && state.prev_until.is_some_and(|until| now < until && now >= until.saturating_sub(windows.grace_ms))
                && state.grace_replays < channel.grace_replays();
            if replay_left && let Some(sealed) = state.grace_pair.take() {
                return Ok(Step::Replay(sealed));
            }
            // With no grace time there is no reissue (M4), also when the clock went back; with cap 0 neither (M5).
            if within && windows.grace_ms > 0 && windows.previous_max_ms > 0 {
                return Ok(if state.reissues < REISSUE_LIMIT {
                    // A replay was left and the sealed pair is gone: a master key rotation erased it (R10, M9).
                    Step::Reissue(if replay_left { "master_rotation" } else { "anchor_after_window" })
                } else {
                    Step::Reuse("reissue_limit")
                });
            }
            return Ok(Step::Reuse("after_cap"));
        }
        None if x == state.current => return Ok(Step::Rotate),
        _ => {}
    }
    // R14 and R15.
    for (slot, late) in state.late.iter().enumerate() {
        if late.generation == Some(x) {
            // As R8: a clock that went back does not stretch the window.
            let open = late.until.is_some_and(|until| now < until && now >= until.saturating_sub(windows.grace_ms));
            return Ok(if open { Step::Superseded { slot } } else { Step::Reuse("after_confirm") });
        }
    }
    // R16.
    Ok(Step::Reuse("old"))
}

/// A confirmation that closed an open anchor.
pub(crate) struct Confirmed {
    /// What the confirmation changed, for [`Auth::after_change`].
    pub(crate) change: Change,
    /// The sessions that the limit of the dead rows ended; the caller calls `Auth::after_end` after the commit.
    pub(crate) ended: Ended,
}

impl Auth {
    /// Confirms candidate `k` of the session (G114 R6): the other candidates are dead, `k` is the current generation
    /// with the refresh token hash `refresh_hash`, and the anchor moves to a late slot. `Ok(None)`, with no change,
    /// when no anchor is open or `k` is not a candidate. More than [`LIVE_DEAD_ROWS_LIMIT`] live dead rows end the
    /// session.
    pub(crate) fn confirm_in(
        &self,
        tx: &Transaction<'_>,
        session: &str,
        k: i64,
        refresh_hash: &[u8; 32],
        now: i64,
        source: &Source,
    ) -> Result<Option<Confirmed>, WriteError> {
        let grace_ms = i64::from(self.settings.refresh_grace_seconds) * 1000;
        let access_ms = i64::from(self.settings.access_token_seconds) * 1000;
        type Found = (String, i64, i64, i64, Option<i64>, Option<i64>);
        let found: Option<Found> = tx
            .query_row(
                "SELECT user, anchor_low, high_generation, tokens_until, late1_until, late2_until FROM _sessions \
                 WHERE id = ?1 AND ended_at IS NULL AND anchor_generation IS NOT NULL AND ?2 BETWEEN anchor_low AND high_generation",
                params![session, k],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?)),
            )
            .optional()?;
        let Some((user, low, high, tokens_until, late1_until, late2_until)) = found else { return Ok(None) };
        // The slot whose window ended, else the slot with the earlier end (M1).
        let free = |until: Option<i64>| until.is_none_or(|until| until <= now);
        let first_slot = free(late1_until) || (!free(late2_until) && late1_until <= late2_until);
        tx.execute(
            "UPDATE _sessions SET generation = ?2, refresh_hash = ?3, prev_hash = NULL, anchor_generation = NULL, \
             anchor_low = NULL, grace_pair = NULL, reissues = 0, \
             late1_generation = iif(?4, anchor_generation, late1_generation), late1_until = iif(?4, ?5, late1_until), \
             late1_seen = iif(?4, 0, late1_seen), \
             late2_generation = iif(?4, late2_generation, anchor_generation), late2_until = iif(?4, late2_until, ?5), \
             late2_seen = iif(?4, late2_seen, 0) \
             WHERE id = ?1 AND ended_at IS NULL AND anchor_generation IS NOT NULL AND ?2 BETWEEN anchor_low AND high_generation",
            params![session, k, refresh_hash.as_slice(), first_slot, now.saturating_add(grace_ms)],
        )?;
        let mut dead = Vec::new();
        if k > low {
            dead.push((low, k - 1));
        }
        if k < high {
            dead.push((k + 1, high));
        }
        let until = tokens_until.max(now.saturating_add(access_ms));
        for (from, to) in &dead {
            tx.execute(
                "INSERT INTO _session_dead_pairs (session, low, high, until) VALUES (?1, ?2, ?3, ?4)",
                params![session, from, to, until],
            )?;
        }
        let live: i64 =
            tx.query_row("SELECT count(*) FROM _session_dead_pairs WHERE session = ?1 AND until > ?2", params![session, now], |row| {
                row.get(0)
            })?;
        let mut ended = Vec::new();
        if live > LIVE_DEAD_ROWS_LIMIT {
            ended = self.ended_in(tx, Which::One(session), "reuse", now)?;
            let fields = EventFields {
                at: now,
                user: Some(&user),
                actor: None,
                session: Some(session),
                api_token: None,
                source,
                detail: json!({"session": session, "cause": "dead_rows_limit"}),
            };
            record_in(tx, "session.reuse", fields)?;
        }
        Ok(Some(Confirmed { change: Change { session: session.to_string(), high, low: None, dead, until }, ended }))
    }
}
