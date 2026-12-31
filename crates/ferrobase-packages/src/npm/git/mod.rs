//! Package install from git sources: the grammar of a git spec, the ref advertisement of a smart-HTTP host and the
//! pick of one commit from it. All three read hostile input and do no I/O.

mod pick;
mod pktline;
mod spec;

pub use pick::{Picked, PickedKind, pick};
pub use pktline::{Advertisement, MAX_REFS, MAX_REFS_BYTES, parse_advertisement};
pub use spec::{Committish, ForgeForm, GitSpec, Selector, Sha40, SubPath};
