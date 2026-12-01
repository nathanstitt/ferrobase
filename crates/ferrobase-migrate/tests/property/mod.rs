//! Support of the generator property test (`tests/generate_property.rs`): random schemas, random
//! edits of a schema, random rows, an independent model of the values after a migration, the runner
//! of statements, and a renderer of hand-written DDL.
//!
//! The module is apart from `tests/support`, which other test files share: its items are used only
//! by the property test.
pub mod db;
pub mod hand;
pub mod model;
pub mod pick;
pub mod rows;
pub mod schemas;
