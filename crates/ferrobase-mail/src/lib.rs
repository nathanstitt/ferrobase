//! Mail for Ferrobase (part 1e-3): the templates of mail, the message builder, the SMTP sender and, with the feature
//! `test-support`, an SMTP sink. This crate depends on no other crate of the workspace.

pub mod templates;

// The message builder and the sender (Tasks 2 to 4 of part 1e-3) use these. They are named here so that the manifest has no
// unused dependency until then.
use getrandom as _;
use lettre as _;
use tokio as _;
use tracing as _;
use zeroize as _;
