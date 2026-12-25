//! Fallback supervision backend for targets other than Unix/Windows.
//! Not expected to be used by supported platforms.

use crate::supervisor::{ExitInfo, ProcessSpec, SupervisorError};

pub(crate) struct PlatformChild;

impl PlatformChild {
    pub(crate) fn wait(self) -> Result<ExitInfo, SupervisorError> {
        Err(SupervisorError::Io("unsupported platform".into()))
    }
}

#[derive(Clone)]
pub(crate) struct TreeHandle;

impl TreeHandle {
    pub(crate) fn terminate(&self, _force: bool) -> Result<(), SupervisorError> {
        Ok(())
    }
}

pub(crate) fn spawn(
    _spec: &ProcessSpec,
    _id: &str,
) -> Result<(PlatformChild, TreeHandle, u32, Option<String>), SupervisorError> {
    Err(SupervisorError::Io("unsupported platform".into()))
}
