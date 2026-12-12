//! What an executable says about itself.

use std::path::Path;

use crate::os;

/// The product an executable belongs to, as its own metadata states it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExecutableInfo {
    /// Product name, such as `Example Game`. Only Windows executables carry one.
    pub product_name: Option<String>,
    /// Product or file version, such as `1.2.3.4`.
    pub version: Option<String>,
}

/// Reads the product name and version of the executable at `path`. A file that is missing, not
/// an executable or without metadata yields an empty result; callers fall back to the file name.
#[must_use]
pub fn executable_info(path: &Path) -> ExecutableInfo {
    os::executable_info(path)
}
