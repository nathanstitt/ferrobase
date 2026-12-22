//! The store of a message (spec 10): the parse into the index fields and the part list ([`parse`]), and the trace
//! headers of the raw blob ([`trace`]), and the targets of the copies ([`deliver`]).

pub mod deliver;
pub mod parse;
pub mod trace;
