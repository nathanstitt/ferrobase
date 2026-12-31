//! Package install from git sources: the grammar of a git spec, the ref advertisement of a smart-HTTP host, the pick of
//! one commit from it, and the forge of a repo (its URLs and the scope of its token). The first three read hostile input.
//! No part of these does I/O.

mod forge;
mod pick;
mod pktline;
mod spec;

pub use forge::{ForgeKind, GitRepo, GitRequest, GitSettings, Trust};
pub use pick::{Picked, PickedKind, pick};
pub use pktline::{Advertisement, MAX_REFS, MAX_REFS_BYTES, parse_advertisement};
pub use spec::{Committish, ForgeForm, GitSpec, Selector, Sha40, SubPath};
