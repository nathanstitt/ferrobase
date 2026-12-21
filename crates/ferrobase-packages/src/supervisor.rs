//! The seam between a package and the supervisor of its server (plan 9-1, ruling 22). A server of its own (`serve`) has
//! no supervisor, and each event goes nowhere. An org of a shard sends each event to its supervisor: the supervisor
//! reads the events of the org with the long poll `/org/events` of the shard.
//!
//! A package sends a `Claim` when it verifies a name that the supervisor must route to it while the org is closed (a
//! mail domain), and a `Release` when it gives the name up.

/// An event that an org sends to its supervisor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SupervisorEvent {
    /// The org now owns the name `value` of the kind `kind` (for example `mail-domain` or `hostname`).
    Claim {
        /// The kind of the name.
        kind: String,
        /// The name.
        value: String,
    },
    /// The org no longer owns the name `value` of the kind `kind`.
    Release {
        /// The kind of the name.
        kind: String,
        /// The name.
        value: String,
    },
}

/// The supervisor of a server, as a package sees it.
pub trait Supervisor: Send + Sync {
    /// Sends `event` to the supervisor. It does not wait: the event is queued, or dropped when there is no supervisor.
    fn send(&self, event: SupervisorEvent);
}

/// The supervisor of a server that has none (`serve`): each event goes nowhere.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoSupervisor;

impl Supervisor for NoSupervisor {
    fn send(&self, _event: SupervisorEvent) {}
}
