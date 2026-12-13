//! The files of the data core (part 1e-2, spec 6): the private tables `_files`, `_file_refs` and `_file_trash`, and the
//! writer ops on them.
pub(crate) mod refs;
mod rows;

pub(crate) use rows::{FILES_DDL, apply_on, forget};
pub use rows::{FilePlace, FileRecord, FilesAnswer, FilesOp, NewFile};
