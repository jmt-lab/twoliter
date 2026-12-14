//! A legacy project keeps pint's state under `build/pint/` and is otherwise untouched (D12).

mod common;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Every file under `root` with its contents.
fn snapshot(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if entry.file_type().unwrap().is_dir() {
                walk(root, &path, out);
            } else {
                let rel = path.strip_prefix(root).unwrap().to_path_buf();
                out.insert(rel, std::fs::read(&path).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

/// Runs `pint <args>` against a copy of local-kit and checks that only `build/pint/**` changed.
fn assert_isolated(args: &[&str]) {
    assert_isolated_after(args, |_| {});
}

/// [`assert_isolated`], with `prepare` run on the copy first.
fn assert_isolated_after(args: &[&str], prepare: impl FnOnce(&Path)) {
    let (_dir, root) = common::project_copy("local-kit");
    prepare(&root);
    let before = snapshot(&root);
    let out = Command::new(env!("CARGO_BIN_EXE_pint"))
        .arg("--project")
        .arg(&root)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "pint {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let after = snapshot(&root);
    let state = Path::new("build/pint");
    let outside = |files: &BTreeMap<PathBuf, Vec<u8>>| -> BTreeMap<PathBuf, Vec<u8>> {
        files
            .iter()
            .filter(|(path, _)| !path.starts_with(state))
            .map(|(p, c)| (p.clone(), c.clone()))
            .collect()
    };
    let (before, after_outside) = (outside(&before), outside(&after));
    let changed: Vec<&PathBuf> = before
        .keys()
        .chain(after_outside.keys())
        .filter(|path| before.get(*path) != after_outside.get(*path))
        .collect();
    assert!(changed.is_empty(), "pint {args:?} changed {changed:?}");
    assert!(after.contains_key(&state.join("cargo-metadata.json")));
    assert!(!root.join("edo.lock.json").exists());
}

#[test]
fn debug_schema_only_writes_build_pint() {
    assert_isolated(&["debug", "schema"]);
}

/// `cargo metadata` creates a missing Cargo.lock; pint removes it again.
#[test]
fn missing_cargo_lock_is_not_created() {
    assert_isolated_after(&["debug", "schema"], |root| {
        std::fs::remove_file(root.join("Cargo.lock")).unwrap();
    });
}

/// Needs the network and the lookaside cache.
#[test]
#[ignore]
fn fetch_only_writes_build_pint() {
    assert_isolated(&["fetch", "//packages/pkg-a-1.27"]);
}
