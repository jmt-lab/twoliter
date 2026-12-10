//! Locations of test data, for `cfg(test)` only.

// Test data is located by real path, so these helpers resolve symlinks on purpose.
#![allow(clippy::disallowed_methods)]

use std::path::PathBuf;

/// Return the canonical path to the directory where we store test data.
pub(crate) fn data_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("data")
        .canonicalize()
        .unwrap()
}

/// Return the canonical path to the repository's `tests/projects` directory.
pub(crate) fn projects_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/projects")
        .canonicalize()
        .unwrap()
}
