//! The offboard source of an instance (plan offboard, F6, F7): where the steps of a user delete come from. Each backend
//! sets it on its auth service, so that `serve`, `dev` and the seed runs delete users; the CLI with no server sets none.
//! It has no step yet: a user delete runs the core reassign of the declared fields only.
use ferrobase_data::{Busy, OffboardPlan, OffboardSource};

/// The offboard source of an instance.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct InstanceOffboard;

impl OffboardSource for InstanceOffboard {
    fn plan(&self) -> Result<OffboardPlan, Busy> {
        Ok(OffboardPlan::default())
    }
}
