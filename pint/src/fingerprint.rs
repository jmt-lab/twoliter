//! Computes `TOOLS_FINGERPRINT`, the cache key of the tools pint runs inside build containers.
//!
//! This module is compiled twice: by `build.rs`, which emits the constant, and into the library,
//! so tests can recompute it over modified trees. It may only use `std`, `sha2` (0.11), `hex`, and
//! `toml`.
//!
//! The digest covers, in order:
//! 1. the `build-scripts` fingerprint;
//! 2. the sections of the workspace `Cargo.toml` that tool crates inherit or build with
//!    ([`WORKSPACE_SECTIONS`]);
//! 3. every package in the transitive dependency closure of [`TOOL_CRATES`], taken from
//!    `Cargo.lock` and sorted by name and version. A registry or git package contributes its
//!    name, version, source, and checksum. A path package that lives under `tools/` contributes
//!    its `Cargo.toml`, `build.rs`, and every file under `src/`.

use sha2_0_11::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// The crates registered in `pint::tools`, whose code runs inside build containers.
pub const TOOL_CRATES: &[&str] = &["ukisys", "eif-builder", "pcrsys"];

/// The workspace `Cargo.toml` sections that change how the tool crates build: inherited
/// dependency features and package fields, lints, profiles, and patches.
pub const WORKSPACE_SECTIONS: &[&[&str]] = &[
    &["workspace", "package"],
    &["workspace", "dependencies"],
    &["workspace", "lints"],
    &["profile"],
    &["patch"],
];

/// The result of [`compute`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fingerprint {
    /// Lowercase hex sha256.
    pub digest: String,
    /// Every file and directory the digest was computed from.
    pub watched: Vec<PathBuf>,
}

#[derive(Debug, Clone)]
struct LockPackage {
    name: String,
    version: String,
    source: Option<String>,
    checksum: Option<String>,
    dependencies: Vec<String>,
}

fn invalid(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.into())
}

fn parse_lock(text: &str) -> io::Result<Vec<LockPackage>> {
    let table: toml::Table = toml::from_str(text).map_err(|e| invalid(e.to_string()))?;
    let packages = table
        .get("package")
        .and_then(|v| v.as_array())
        .ok_or_else(|| invalid("Cargo.lock has no [[package]] entries"))?;
    let str_field =
        |pkg: &toml::Value, key: &str| pkg.get(key).and_then(|v| v.as_str()).map(String::from);
    packages
        .iter()
        .map(|pkg| {
            Ok(LockPackage {
                name: str_field(pkg, "name").ok_or_else(|| invalid("package without name"))?,
                version: str_field(pkg, "version")
                    .ok_or_else(|| invalid("package without version"))?,
                source: str_field(pkg, "source"),
                checksum: str_field(pkg, "checksum"),
                dependencies: pkg
                    .get("dependencies")
                    .and_then(|v| v.as_array())
                    .map(|deps| {
                        deps.iter()
                            .filter_map(|d| d.as_str().map(String::from))
                            .collect()
                    })
                    .unwrap_or_default(),
            })
        })
        .collect()
}

/// Resolves a `Cargo.lock` dependency string (`name`, `name version`, or
/// `name version (source)`) to a package index.
fn resolve(packages: &[LockPackage], dep: &str) -> Option<usize> {
    let mut parts = dep.split_whitespace();
    let name = parts.next()?;
    let version = parts.next();
    packages
        .iter()
        .position(|p| p.name == name && version.is_none_or(|v| p.version == v))
}

/// Maps the package name of every crate under `tools_dir` (one or two levels deep) to its
/// directory.
fn local_crates(tools_dir: &Path) -> io::Result<BTreeMap<String, PathBuf>> {
    let mut crates = BTreeMap::new();
    let mut dirs = Vec::new();
    for entry in fs::read_dir(tools_dir)? {
        let path = entry?.path();
        if path.is_dir() {
            if let Ok(children) = fs::read_dir(&path) {
                for child in children {
                    let child = child?.path();
                    if child.is_dir() && child.file_name() != Some("target".as_ref()) {
                        dirs.push(child);
                    }
                }
            }
            dirs.push(path);
        }
    }
    for dir in dirs {
        let manifest = dir.join("Cargo.toml");
        let Ok(text) = fs::read_to_string(&manifest) else {
            continue;
        };
        let table: toml::Table = toml::from_str(&text).map_err(|e| invalid(e.to_string()))?;
        if let Some(name) = table
            .get("package")
            .and_then(|p| p.get("name"))
            .and_then(|n| n.as_str())
        {
            crates.insert(name.to_string(), dir);
        }
    }
    Ok(crates)
}

fn collect_files(dir: &Path, out: &mut Vec<PathBuf>) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            collect_files(&path, out)?;
        } else if file_type.is_file() {
            out.push(path);
        }
    }
    Ok(())
}

fn hash_file(hasher: &mut Sha256, rel: &str, path: &Path) -> io::Result<()> {
    let bytes = fs::read(path)?;
    hasher.update(rel.as_bytes());
    hasher.update([0]);
    hasher.update((bytes.len() as u64).to_le_bytes());
    hasher.update(&bytes);
    Ok(())
}

/// Computes the fingerprint of `roots` over the `tools_dir` tree, `cargo_lock`, and the
/// workspace manifest `cargo_toml`.
pub fn compute(
    tools_dir: &Path,
    cargo_lock: &Path,
    cargo_toml: &Path,
    scripts_fingerprint: &str,
    roots: &[&str],
) -> io::Result<Fingerprint> {
    let packages = parse_lock(&fs::read_to_string(cargo_lock)?)?;
    let local = local_crates(tools_dir)?;

    let mut closure = BTreeSet::new();
    let mut queue = Vec::new();
    for root in roots {
        let idx = packages
            .iter()
            .position(|p| p.name == *root && p.source.is_none())
            .ok_or_else(|| invalid(format!("tool crate '{root}' is not in Cargo.lock")))?;
        queue.push(idx);
    }
    while let Some(idx) = queue.pop() {
        if !closure.insert(idx) {
            continue;
        }
        for dep in &packages[idx].dependencies {
            let dep_idx =
                resolve(&packages, dep).ok_or_else(|| invalid(format!("unresolved '{dep}'")))?;
            queue.push(dep_idx);
        }
    }
    let mut ordered: Vec<&LockPackage> = closure.iter().map(|&i| &packages[i]).collect();
    ordered.sort_by(|a, b| (&a.name, &a.version).cmp(&(&b.name, &b.version)));

    let mut hasher = Sha256::new();
    let mut watched = vec![cargo_lock.to_path_buf(), cargo_toml.to_path_buf()];
    hasher.update(b"build-scripts\0");
    hasher.update(scripts_fingerprint.as_bytes());
    hasher.update([0]);

    let manifest: toml::Table =
        toml::from_str(&fs::read_to_string(cargo_toml)?).map_err(|e| invalid(e.to_string()))?;
    for path in WORKSPACE_SECTIONS {
        let mut value = Some(&manifest);
        for key in *path {
            value = value.and_then(|t| t.get(*key)).and_then(|v| v.as_table());
        }
        hasher.update(path.join(".").as_bytes());
        hasher.update([0]);
        if let Some(section) = value {
            let text = toml::to_string(section).map_err(|e| invalid(e.to_string()))?;
            hasher.update((text.len() as u64).to_le_bytes());
            hasher.update(text.as_bytes());
        }
        hasher.update([0]);
    }

    for pkg in ordered {
        hasher.update(pkg.name.as_bytes());
        hasher.update([0]);
        hasher.update(pkg.version.as_bytes());
        hasher.update([0]);
        match (&pkg.source, local.get(&pkg.name)) {
            (None, Some(dir)) => {
                hasher.update(b"path\0");
                let mut files = Vec::new();
                for name in ["Cargo.toml", "build.rs"] {
                    let path = dir.join(name);
                    if path.is_file() {
                        files.push(path);
                    }
                }
                let src = dir.join("src");
                if src.is_dir() {
                    collect_files(&src, &mut files)?;
                    watched.push(src);
                }
                files.sort();
                for file in &files {
                    let rel = file
                        .strip_prefix(dir)
                        .unwrap_or(file)
                        .to_string_lossy()
                        .replace('\\', "/");
                    hash_file(&mut hasher, &rel, file)?;
                }
                watched.extend(files);
            }
            (source, _) => {
                hasher.update(source.as_deref().unwrap_or("").as_bytes());
                hasher.update([0]);
                hasher.update(pkg.checksum.as_deref().unwrap_or("").as_bytes());
                hasher.update([0]);
            }
        }
    }

    Ok(Fingerprint {
        digest: hex::encode(hasher.finalize()),
        watched,
    })
}
