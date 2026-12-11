//! Computes `FINGERPRINT`, a sha256 over every shipped script and asset.
//!
//! The digest covers, for each file under `scripts/`, `assets/`, and `legacy/` (excluding
//! `scripts/tests/`), sorted by repository-relative path: the path, a NUL, the octal permission
//! bits, a NUL, the content length as a little-endian u64, and the content.
//!
//! It also emits the sha256 of each file's content, for consumers that fingerprint a subset.
//!
//! The permission bits are normalized the way git stores them (0o755 when any execute bit is
//! set, else 0o644), so the digest does not depend on the umask of the checkout.

// The performance cost of this is infinitesimal, and we get a better panic stack with `expect`.
#![allow(clippy::expect_fun_call)]

use sha2::{Digest, Sha256};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::{env, fs};

const ROOTS: &[&str] = &["scripts", "assets", "legacy"];
const EXCLUDED: &str = "scripts/tests";

fn main() {
    let manifest_dir = PathBuf::from(
        env::var("CARGO_MANIFEST_DIR").expect("The cargo variable 'CARGO_MANIFEST_DIR' is missing"),
    );
    let out_dir =
        PathBuf::from(env::var("OUT_DIR").expect("The cargo variable 'OUT_DIR' is missing"));

    let mut files = Vec::new();
    for root in ROOTS {
        println!("cargo:rerun-if-changed={root}");
        collect(&manifest_dir, Path::new(root), &mut files);
    }
    files.sort();

    let mut hasher = Sha256::new();
    let mut per_file = Vec::new();
    for rel in &files {
        let path = manifest_dir.join(rel);
        let mode = normalize_mode(
            fs::metadata(&path)
                .expect(&format!("Unable to stat '{}'", path.display()))
                .permissions()
                .mode(),
        );
        let bytes = fs::read(&path).expect(&format!("Unable to read '{}'", path.display()));
        hasher.update(rel.as_bytes());
        hasher.update([0]);
        hasher.update(format!("{mode:o}").as_bytes());
        hasher.update([0]);
        hasher.update((bytes.len() as u64).to_le_bytes());
        hasher.update(&bytes);
        // Scripts are named by their path below the top-level directory.
        let name = rel.split_once('/').map(|(_, name)| name).unwrap_or(rel);
        per_file.push((name.to_string(), hex::encode(Sha256::digest(&bytes))));
    }
    let table: String = per_file
        .iter()
        .map(|(name, sha)| format!("    (\"{name}\", \"{sha}\"),\n"))
        .collect();
    let fingerprint = hex::encode(hasher.finalize());

    let dest = out_dir.join("fingerprint.rs");
    fs::write(
        &dest,
        format!(
            "pub const FINGERPRINT: &str = \"{fingerprint}\";\n\
             static SHA256: &[(&str, &str)] = &[\n{table}];\n"
        ),
    )
    .expect(&format!("Unable to write '{}'", dest.display()));
}

/// Maps on-disk permission bits to the mode git records, which is also the mode the scripts are
/// declared with in `src/lib.rs`.
fn normalize_mode(mode: u32) -> u32 {
    if mode & 0o111 != 0 {
        0o755
    } else {
        0o644
    }
}

/// Collects the `/`-separated relative paths of every regular file under `rel`.
fn collect(base: &Path, rel: &Path, files: &mut Vec<String>) {
    let rel_str = rel.to_str().expect("non-UTF-8 path").to_string();
    if rel_str == EXCLUDED {
        return;
    }
    let dir = base.join(rel);
    let entries = fs::read_dir(&dir).expect(&format!("Unable to read '{}'", dir.display()));
    for entry in entries {
        let entry = entry.expect(&format!("Unable to read entry in '{}'", dir.display()));
        let child = rel.join(entry.file_name());
        let file_type = entry.file_type().expect("Unable to read file type");
        if file_type.is_dir() {
            collect(base, &child, files);
        } else if file_type.is_file() {
            files.push(child.to_str().expect("non-UTF-8 path").to_string());
        }
    }
}
