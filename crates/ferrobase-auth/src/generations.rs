//! The generations of a session's pairs (G114): the state of an open refresh anchor, the rules of a verified refresh
//! token, and the confirmation of a candidate.
//!
//! An **anchor** is the refresh token that the last rotation used. The **candidates** are the pairs made from it:
//! generations `anchor_low ..= high_generation`. The first candidate that the server sees wins; the others are **dead**.
use ferrobase_data::WriteError;
use rusqlite::{OptionalExtension as _, Transaction, params};
use serde_json::json;
use std::ops::RangeInclusive;

use crate::{
    events::{EventFields, Source, record_in},
    service::Auth,
    sessions::{Channel, Ended, Which},
};

/// The reissues from one anchor (G114 R9 and R11): one more need is reuse.
pub(crate) const REISSUE_LIMIT: i64 = 3;

/// The dead rows of a session whose access tokens can still live (G114 section 10): one more ends the session.
pub(crate) const LIVE_DEAD_ROWS_LIMIT: i64 = 8;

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
            return Ok(if late.until.is_some_and(|until| now < until) { Step::Superseded { slot } } else { Step::Reuse("after_confirm") });
        }
    }
    // R16.
    Ok(Step::Reuse("old"))
}

/// A confirmation that closed an open anchor.
pub(crate) struct Confirmed {
    /// The session.
    #[expect(dead_code, reason = "the confirmation by an access token reads it after the commit (G114 R2)")]
    pub(crate) session: String,
    /// The generations that are dead now.
    #[expect(dead_code, reason = "the confirmation by an access token reads it after the commit (G114 R2)")]
    pub(crate) dead: Vec<RangeInclusive<i64>>,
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
            dead.push(low..=k - 1);
        }
        if k < high {
            dead.push(k + 1..=high);
        }
        let until = tokens_until.max(now.saturating_add(access_ms));
        for range in &dead {
            tx.execute(
                "INSERT INTO _session_dead_pairs (session, low, high, until) VALUES (?1, ?2, ?3, ?4)",
                params![session, range.start(), range.end(), until],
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
        Ok(Some(Confirmed { session: session.to_string(), dead, ended }))
    }
}
