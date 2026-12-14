//! Helpers shared by the unit tests.

use std::path::{Path, PathBuf};

/// The repository's `tests/projects/<name>`.
pub fn project(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../tests/projects")
        .join(name)
}

/// Copies the directory `from` to `to`, skipping `target/`.
pub fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let dest = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            if entry.file_name() != "target" {
                copy_dir(&entry.path(), &dest);
            }
        } else if entry.file_type().unwrap().is_file() {
            std::fs::copy(entry.path(), dest).unwrap();
        }
    }
}

/// A copy of `tests/projects/<name>` in a temporary directory, with the files from
/// `pint/tests/fixtures/<name>` added. Returns the directory and the project root in it.
pub fn project_copy(name: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join(name);
    copy_dir(&project(name), &root);
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name);
    if fixtures.is_dir() {
        copy_dir(&fixtures, &root);
    }
    (dir, root)
}
