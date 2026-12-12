//! Product name and version of Windows executables.

mod ffi;

use std::path::Path;

use crate::executable::ExecutableInfo;
use crate::versioninfo;

/// Reads the version resource of the executable.
pub(crate) fn executable_info(path: &Path) -> ExecutableInfo {
    ffi::block(path)
        .map(|block| versioninfo::parse(&block))
        .unwrap_or_default()
}
