//! The XML layer of the DAV package: the names, the reader with limits and the multistatus writer (spec 20, 21).

pub mod names;
pub mod read;
pub(crate) mod text;
pub mod write;

pub use names::PropName;
pub use read::{PatchOp, PropRequest, RequestBody, XmlLimits, XmlValue, read_body};
pub use write::{MsResponse, Multistatus, PropStat, PropValue};
