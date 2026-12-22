//! The store of a message (spec 10): the raw blob ([`blob`]), the parse into the index fields and the part list
//! ([`parse`]), the trace headers of the raw blob ([`trace`]), the copies in one transaction ([`deliver`]) with the
//! pending rows of their after-commit work ([`pending`]), the keywords of a state row ([`states`]), and the Sent copy of
//! a submission ([`sent`]).

pub mod blob;
pub mod deliver;
pub mod parse;
pub mod pending;
pub mod sent;
pub mod states;
pub mod trace;
