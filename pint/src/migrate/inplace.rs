//! `pint migrate`: rewrites a legacy project as schema-version 3 in place (docs/pint/07).
//!
//! The migration is planned as file operations: the v3 files [`write_v3`] produces, the
//! `[package.metadata.build-*]` tables removed from `Cargo.toml` files that build Rust code, the
//! `Cargo.toml` and `build.rs` stubs that only carried buildsys metadata removed, and the
//! workspace members updated. The operations are applied to a staging copy of the project
//! first, which must load as v3 into the same model (up to [`ProjectModel::normalized`]);
//! only then are they applied to the project, and undone if the project then does not load.
//!
//! With `--keep-cargo`, no `Cargo.toml` is touched: the directories they describe stay in
//! mixed mode, read through their Cargo metadata.

use super::write::{self, requirements_digest, write_lock, write_v3};
use crate::load::legacy::cargo::CARGO_TOML;
use crate::load::overrides::OVERRIDE_FILE;
use crate::load::v3::{EDO_LOCK, KIT_TOML, PACKAGE_TOML, TWOLITER_LOCK, VARIANT_TOML};
use crate::load::{LoadOptions, TWOLITER_TOML, load};
use crate::model::{Origin, ProjectModel, ValidateOptions};
use snafu::Snafu;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// twoliter's override file, which `Twoliter.override.toml` replaces.
const LEGACY_OVERRIDE: &str = "Twoliter.override";
/// What the staging copy leaves out: build outputs, storage, and VCS metadata.
const SKIP: &[&str] = &["build", ".edo", "target", ".git", ".jj", ".gomodcache"];

#[derive(Debug, Snafu)]
#[snafu(visibility(pub(crate)))]
pub enum Error {
    #[snafu(display("failed to load {}: {message}", path.display()))]
    Load { path: PathBuf, message: String },

    #[snafu(display("{} is already a schema-version 3 project with nothing to migrate", path.display()))]
    Migrated { path: PathBuf },

    #[snafu(transparent)]
    Write { source: write::Error },

    #[snafu(display("{}: {source}", path.display()))]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },

    #[snafu(display("failed to edit {}: {message}", path.display()))]
    Cargo { path: PathBuf, message: String },

    #[snafu(display(
        "the migrated project does not load into the same model; nothing was changed:\n{diff}"
    ))]
    Mismatch { diff: String },

    #[snafu(display("refusing to change {}, which is outside the project", path.display()))]
    OutsideProject { path: PathBuf },

    #[snafu(display(
        "{error}\nundoing the migration failed, so the project is partly migrated:\n{}",
        paths.join("\n")
    ))]
    RollbackFailed { error: String, paths: Vec<String> },
}

pub type Result<T> = std::result::Result<T, Error>;

/// The part of the project to migrate.
#[derive(clap::ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum Only {
    Packages,
    Kits,
    Variants,
    /// `Twoliter.toml`, the overrides, and the lock.
    Project,
}

#[derive(Debug, Clone, Default)]
pub struct Options {
    /// Plan and check the migration, but change nothing.
    pub dry_run: bool,
    /// Migrate only this part; the rest stays legacy, in mixed mode.
    pub only: Option<Only>,
    /// Leave every `Cargo.toml` as it is.
    pub keep_cargo: bool,
}

/// One change to a file, by its path relative to the project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Op {
    Write { path: PathBuf, body: Vec<u8> },
    Remove { path: PathBuf },
}

impl Op {
    pub fn path(&self) -> &Path {
        match self {
            Op::Write { path, .. } | Op::Remove { path } => path,
        }
    }
}

/// The migration's changes, and the directories kept in mixed mode.
#[derive(Debug, Clone, Default)]
pub struct Plan {
    pub ops: Vec<Op>,
    pub mixed: Vec<PathBuf>,
    /// What each written file held before, if it existed.
    before: BTreeMap<PathBuf, Vec<u8>>,
}

impl Plan {
    /// The plan as `pint migrate` prints it: one line per change, and the diff of each edit.
    pub fn describe(&self) -> String {
        let mut out = String::new();
        for op in &self.ops {
            match op {
                Op::Write { path, body } => match self.before.get(path) {
                    Some(before) => {
                        out.push_str(&format!("edit   {}\n", path.display()));
                        out.push_str(&diff(
                            &String::from_utf8_lossy(before),
                            &String::from_utf8_lossy(body),
                        ));
                    }
                    None => out.push_str(&format!("create {}\n", path.display())),
                },
                Op::Remove { path } => out.push_str(&format!("remove {}\n", path.display())),
            }
        }
        for dir in &self.mixed {
            out.push_str(&format!(
                "keep   {} (its Cargo.toml metadata, in mixed mode)\n",
                dir.display()
            ));
        }
        out
    }
}

/// A line diff of `a` and `b`: `-`, `+`, and two lines of context around each change.
pub fn diff(a: &str, b: &str) -> String {
    let (a, b): (Vec<&str>, Vec<&str>) = (a.lines().collect(), b.lines().collect());
    // Longest common subsequence, from the end.
    let mut lcs = vec![vec![0usize; b.len() + 1]; a.len() + 1];
    for i in (0..a.len()).rev() {
        for j in (0..b.len()).rev() {
            lcs[i][j] = if a[i] == b[j] {
                lcs[i + 1][j + 1] + 1
            } else {
                lcs[i + 1][j].max(lcs[i][j + 1])
            };
        }
    }
    let mut lines: Vec<(char, &str)> = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < a.len() || j < b.len() {
        if i < a.len() && j < b.len() && a[i] == b[j] {
            lines.push((' ', a[i]));
            i += 1;
            j += 1;
        } else if j < b.len() && (i == a.len() || lcs[i][j + 1] >= lcs[i + 1][j]) {
            lines.push(('+', b[j]));
            j += 1;
        } else {
            lines.push(('-', a[i]));
            i += 1;
        }
    }
    let changed: Vec<usize> = (0..lines.len()).filter(|&k| lines[k].0 != ' ').collect();
    let near = |k: usize| changed.iter().any(|&c| c.abs_diff(k) <= 2);
    let mut out = String::new();
    let mut gap = false;
    for (k, (sign, line)) in lines.iter().enumerate() {
        if near(k) {
            out.push_str(&format!("    {sign} {line}\n"));
            gap = false;
        } else if !gap {
            out.push_str("    ...\n");
            gap = true;
        }
    }
    out
}

fn io(path: &Path) -> impl FnOnce(std::io::Error) -> Error + '_ {
    move |source| Error::Io {
        path: path.to_path_buf(),
        source,
    }
}

/// The model of the project at `root`, loaded without writing into it, so a dry run changes
/// nothing.
fn loaded(root: &Path) -> Result<ProjectModel> {
    let options = LoadOptions {
        read_only: true,
        ..Default::default()
    };
    let project = load(root, &options).map_err(|e| Error::Load {
        path: root.to_path_buf(),
        message: e.to_string(),
    })?;
    Ok(project.model)
}

/// The model as the migration must preserve it: the lock is restamped with the v3 digest.
fn comparable(model: &ProjectModel) -> ProjectModel {
    let mut model = model.normalized();
    if let Some(lock) = &mut model.lock {
        lock.digest.clear();
    }
    model
}

fn model_json(model: &ProjectModel) -> String {
    serde_json::to_string_pretty(model).unwrap_or_else(|e| format!("<{e}>"))
}

/// The Rust-target-free `Cargo.toml` a buildsys package, kit, or variant carries: no `src/`, no
/// binaries, examples, tests, or benches, and a library and build script, if any, outside the
/// directory (the shared `../packages.rs` and `../build.rs`) or a build script that only runs
/// buildsys.
fn is_stub(dir: &Path, doc: &toml_edit::DocumentMut) -> bool {
    if dir.join("src").exists() {
        return false;
    }
    if ["bin", "example", "test", "bench"]
        .iter()
        .any(|k| doc.get(k).is_some())
    {
        return false;
    }
    let outside = |p: &str| p.starts_with("../");
    if let Some(lib) = doc.get("lib")
        && !lib
            .get("path")
            .and_then(|p| p.as_str())
            .is_some_and(outside)
    {
        return false;
    }
    // With no `build` key, Cargo runs a `build.rs` in the directory; `build = false` runs none.
    let build = match doc.get("package").and_then(|p| p.get("build")) {
        None => dir.join("build.rs").is_file().then_some("build.rs"),
        Some(b) => b
            .as_str()
            .or((b.as_bool() == Some(true)).then_some("build.rs")),
    };
    if let Some(build) = build
        && !outside(build)
        && !std::fs::read_to_string(dir.join(build)).is_ok_and(|b| b.contains("buildsys"))
    {
        return false;
    }
    true
}

fn has_build_metadata(doc: &toml_edit::DocumentMut) -> bool {
    doc.get("package")
        .and_then(|p| p.get("metadata"))
        .and_then(|m| m.as_table_like())
        .is_some_and(|m| m.iter().any(|(k, _)| k.starts_with("build-")))
}

fn parse_cargo(path: &Path) -> Result<Option<toml_edit::DocumentMut>> {
    match std::fs::read_to_string(path) {
        Ok(body) => body
            .parse()
            .map(Some)
            .map_err(|e: toml_edit::TomlError| Error::Cargo {
                path: path.to_path_buf(),
                message: e.to_string(),
            }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io(path)(e)),
    }
}

/// Removes the `build-*` metadata of a kept `Cargo.toml`, and its dependencies on removed
/// stubs. Returns whether anything changed.
fn strip(doc: &mut toml_edit::DocumentMut, dir: &Path, removed: &BTreeSet<PathBuf>) -> bool {
    let mut changed = false;
    if let Some(metadata) = doc
        .get_mut("package")
        .and_then(|p| p.get_mut("metadata"))
        .and_then(|m| m.as_table_like_mut())
    {
        let keys: Vec<String> = (metadata.iter())
            .map(|(k, _)| k.to_string())
            .filter(|k| k.starts_with("build-"))
            .collect();
        for key in &keys {
            metadata.remove(key);
        }
        changed |= !keys.is_empty();
        if metadata.is_empty()
            && let Some(package) = doc.get_mut("package").and_then(|p| p.as_table_like_mut())
        {
            package.remove("metadata");
        }
    }
    for section in ["dependencies", "build-dependencies", "dev-dependencies"] {
        let Some(deps) = doc.get_mut(section).and_then(|d| d.as_table_like_mut()) else {
            continue;
        };
        let gone: Vec<String> = (deps.iter())
            .filter(|(_, dep)| {
                dep.get("path")
                    .and_then(|p| p.as_str())
                    .is_some_and(|p| removed.contains(&normalize(&dir.join(p))))
            })
            .map(|(k, _)| k.to_string())
            .collect();
        for key in &gone {
            deps.remove(key);
        }
        changed |= !gone.is_empty();
    }
    changed
}

/// The directories the path dependencies of the manifest `doc`, in `dir`, name.
fn path_deps(doc: &toml_edit::DocumentMut, dir: &Path) -> Vec<PathBuf> {
    let mut deps = Vec::new();
    for section in ["dependencies", "build-dependencies", "dev-dependencies"] {
        let Some(table) = doc.get(section).and_then(|d| d.as_table_like()) else {
            continue;
        };
        for (_, dep) in table.iter() {
            if let Some(path) = dep.get("path").and_then(|p| p.as_str()) {
                deps.push(normalize(&dir.join(path)));
            }
        }
    }
    deps
}

/// `path` with `.` and `..` resolved lexically.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

/// The items `opts` migrates: (directory, v3 file) of each package, kit, and variant that has
/// no v3 file yet.
fn items(model: &ProjectModel, opts: &Options) -> Vec<(PathBuf, &'static str)> {
    let wants = |class: Only| opts.only.is_none_or(|only| only == class);
    let mut items = Vec::new();
    if wants(Only::Packages) {
        items.extend(
            model
                .packages
                .values()
                .map(|p| (p.dir.clone(), PACKAGE_TOML)),
        );
    }
    if wants(Only::Kits) {
        items.extend(model.kits.values().map(|k| (k.dir.clone(), KIT_TOML)));
    }
    if wants(Only::Variants) {
        items.extend(
            model
                .variants
                .values()
                .map(|v| (v.dir.clone(), VARIANT_TOML)),
        );
    }
    items.retain(|(dir, file)| !model.path(dir).join(file).exists());
    items
}

fn rel(root: &Path, path: &Path) -> PathBuf {
    path.strip_prefix(root).unwrap_or(path).to_path_buf()
}

/// The workspace manifests that list item directories as members.
const WORKSPACES: &[&str] = &["", "packages", "kits", "variants"];
/// The stub library each class of item points its `[lib]` at.
const STUB_LIBS: &[(&str, &str)] = &[
    ("packages", "packages.rs"),
    ("kits", "kit.rs"),
    ("variants", "variants.rs"),
];

/// The names of the directories in `parent` whose manifests stay: those a `parent/*` workspace
/// glob matches that have a `Cargo.toml` and are not in `stubs`, in order.
fn glob_members(parent: &Path, stubs: &BTreeSet<PathBuf>) -> Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in std::fs::read_dir(parent).map_err(io(parent))? {
        let path = normalize(&entry.map_err(io(parent))?.path());
        if path.join(CARGO_TOML).is_file()
            && !stubs.contains(&path)
            && let Some(name) = path.file_name()
        {
            names.push(name.to_string_lossy().into_owned());
        }
    }
    names.sort();
    Ok(names)
}

/// The operations that remove the stubs in `stubs`, update the workspaces that list them, and
/// remove the shared stub files no remaining manifest uses.
fn cargo_ops(
    root: &Path,
    stubs: &BTreeSet<PathBuf>,
    kept: &BTreeSet<PathBuf>,
    ops: &mut Vec<Op>,
) -> Result<()> {
    for dir in stubs {
        ops.push(Op::Remove {
            path: rel(root, &dir.join(CARGO_TOML)),
        });
        let build = dir.join("build.rs");
        if std::fs::read_to_string(&build).is_ok_and(|b| b.contains("buildsys")) {
            ops.push(Op::Remove {
                path: rel(root, &build),
            });
        }
    }
    for ws in WORKSPACES {
        let ws_dir = root.join(ws);
        let manifest = ws_dir.join(CARGO_TOML);
        let Some(mut doc) = parse_cargo(&manifest)? else {
            continue;
        };
        let Some(members) = doc
            .get_mut("workspace")
            .and_then(|w| w.get_mut("members"))
            .and_then(|m| m.as_array_mut())
        else {
            continue;
        };
        let mut changed = false;
        let mut updated = Vec::new();
        for m in members.iter() {
            let Some(member) = m.as_str() else {
                updated.push(m.clone());
                continue;
            };
            if let Some(prefix) = member.strip_suffix("/*") {
                let parent = normalize(&ws_dir.join(prefix));
                if !stubs.iter().any(|s| s.parent() == Some(&parent)) {
                    updated.push(m.clone());
                    continue;
                }
                // Cargo fails on a directory the glob matches with no manifest, which every
                // removed stub leaves, so the glob becomes the manifests that stay.
                changed = true;
                for name in glob_members(&parent, stubs)? {
                    let mut value = toml_edit::Value::from(format!("{prefix}/{name}"));
                    *value.decor_mut() = m.decor().clone();
                    updated.push(value);
                }
                continue;
            }
            if stubs.contains(&normalize(&ws_dir.join(member))) {
                changed = true;
            } else {
                updated.push(m.clone());
            }
        }
        if !changed {
            continue;
        }
        members.clear();
        for value in updated {
            members.push_formatted(value);
        }
        let empty = members.is_empty();
        if empty && doc.get("package").is_none() {
            ops.push(Op::Remove {
                path: rel(root, &manifest),
            });
            let lock = ws_dir.join("Cargo.lock");
            if lock.exists() {
                ops.push(Op::Remove {
                    path: rel(root, &lock),
                });
            }
        } else {
            ops.push(Op::Write {
                path: rel(root, &manifest),
                body: doc.to_string().into_bytes(),
            });
        }
    }
    for (class, lib) in STUB_LIBS {
        let class_dir = root.join(class);
        let in_use = kept.iter().any(|k| k.parent() == Some(class_dir.as_path()));
        if in_use
            || !stubs
                .iter()
                .any(|s| s.parent() == Some(class_dir.as_path()))
        {
            continue;
        }
        for file in [*lib, "build.rs"] {
            let path = class_dir.join(file);
            let stub = file != "build.rs"
                || std::fs::read_to_string(&path).is_ok_and(|b| b.contains("buildsys"));
            if path.is_file() && stub {
                ops.push(Op::Remove {
                    path: rel(root, &path),
                });
            }
        }
    }
    Ok(())
}

/// Plans the migration of `model` (at `root`), whose v3 form [`write_v3`] wrote into `v3`.
fn plan(root: &Path, model: &ProjectModel, v3: &Path, opts: &Options) -> Result<Plan> {
    let mut plan = Plan::default();
    let read = |path: &Path| std::fs::read(path).map_err(io(path));
    if matches!(model.origin, Origin::Legacy { .. }) {
        for file in [TWOLITER_TOML, OVERRIDE_FILE, EDO_LOCK] {
            let written = v3.join(file);
            if written.exists() {
                plan.ops.push(Op::Write {
                    path: file.into(),
                    body: read(&written)?,
                });
            }
        }
        for replaced in [TWOLITER_LOCK, LEGACY_OVERRIDE] {
            if root.join(replaced).exists() {
                plan.ops.push(Op::Remove {
                    path: replaced.into(),
                });
            }
        }
    }

    let (mut stubs, mut kept) = (BTreeSet::new(), BTreeSet::new());
    let mut migrated = BTreeMap::new();
    let mut edits = Vec::new();
    for (dir, file) in items(model, opts) {
        let abs = normalize(&model.path(&dir));
        migrated.insert(abs.clone(), file);
        let doc = parse_cargo(&abs.join(CARGO_TOML))?;
        if opts.keep_cargo
            && let Some(doc) = &doc
            && has_build_metadata(doc)
        {
            plan.mixed.push(dir);
            continue;
        }
        plan.ops.push(Op::Write {
            path: dir.join(file),
            body: read(&v3.join(&dir).join(file))?,
        });
        match doc {
            Some(doc) if !opts.keep_cargo => {
                if is_stub(&abs, &doc) {
                    stubs.insert(abs);
                } else {
                    edits.push((abs.clone(), doc));
                    kept.insert(abs);
                }
            }
            _ => {}
        }
    }
    if opts.keep_cargo {
        return Ok(plan);
    }
    // Manifests of items not migrated stay. The legacy reader names their dependencies (a
    // kit's packages) through the dependencies' own build metadata, so every migrated item
    // they depend on, transitively, stays legacy too, in mixed mode.
    let mut legacy: Vec<PathBuf> = Vec::new();
    for class in ["packages", "kits", "variants"] {
        for entry in std::fs::read_dir(root.join(class))
            .into_iter()
            .flatten()
            .flatten()
        {
            let dir = normalize(&entry.path());
            if dir.join(CARGO_TOML).is_file() && !migrated.contains_key(&dir) {
                legacy.push(dir);
            }
        }
    }
    let mut seen = BTreeSet::new();
    while let Some(dir) = legacy.pop() {
        if !seen.insert(dir.clone()) {
            continue;
        }
        kept.insert(dir.clone());
        let Some(doc) = parse_cargo(&dir.join(CARGO_TOML))? else {
            continue;
        };
        for dep in path_deps(&doc, &dir) {
            let Some(file) = migrated.remove(&dep) else {
                continue;
            };
            let item = rel(root, &dep);
            plan.ops.retain(|op| op.path() != item.join(file));
            stubs.remove(&dep);
            edits.retain(|(d, _)| d != &dep);
            plan.mixed.push(item);
            legacy.push(dep);
        }
    }
    for (dir, mut doc) in edits {
        if strip(&mut doc, &dir, &stubs) {
            plan.ops.push(Op::Write {
                path: rel(root, &dir.join(CARGO_TOML)),
                body: doc.to_string().into_bytes(),
            });
        }
    }
    cargo_ops(&normalize(root), &stubs, &kept, &mut plan.ops)?;
    Ok(plan)
}

/// Copies the project at `from` into `to`, without build outputs, storage, or VCS metadata.
///
/// Symlinks are followed, so the copy holds none: writing to the copy never reaches outside it.
/// A dangling symlink is left out, as a project read does not see it either, and a directory
/// already copied (a symlink loop) is copied once.
fn copy_tree(from: &Path, to: &Path) -> Result<()> {
    copy_tree_in(from, to, &mut BTreeSet::new())
}

fn copy_tree_in(from: &Path, to: &Path, seen: &mut BTreeSet<(u64, u64)>) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    let dir = std::fs::metadata(from).map_err(io(from))?;
    if !seen.insert((dir.dev(), dir.ino())) {
        return Ok(());
    }
    std::fs::create_dir_all(to).map_err(io(to))?;
    for entry in std::fs::read_dir(from).map_err(io(from))? {
        let entry = entry.map_err(io(from))?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if SKIP.contains(&name_str.as_ref()) || name_str.starts_with(".pint-publish-") {
            continue;
        }
        let (src, dst) = (entry.path(), to.join(&name));
        let kind = match std::fs::metadata(&src) {
            Ok(metadata) => metadata.file_type(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(io(&src)(e)),
        };
        if kind.is_dir() {
            copy_tree_in(&src, &dst, seen)?;
        } else if kind.is_file() {
            std::fs::copy(&src, &dst).map_err(io(&src))?;
        }
    }
    Ok(())
}

/// Applies `ops` to the project at `root`. Their paths must be relative and stay in it.
fn apply(root: &Path, ops: &[Op]) -> Result<()> {
    for op in ops {
        let path = op.path();
        if path.as_os_str().is_empty()
            || !(path.components()).all(|c| matches!(c, std::path::Component::Normal(_)))
        {
            return OutsideProjectSnafu { path }.fail();
        }
    }
    for op in ops {
        let path = root.join(op.path());
        match op {
            Op::Write { body, .. } => {
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent).map_err(io(parent))?;
                }
                std::fs::write(&path, body).map_err(io(&path))?;
            }
            Op::Remove { .. } => match std::fs::remove_file(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(io(&path)(e)),
            },
        }
    }
    Ok(())
}

/// Checks that the project at `dir` loads as v3 into `expected`.
fn check(dir: &Path, expected: &ProjectModel) -> Result<()> {
    let migrated = loaded(dir)?;
    let (want, got) = (comparable(expected), comparable(&migrated));
    if migrated.origin != Origin::V3 || want != got {
        return MismatchSnafu {
            diff: diff(&model_json(&want), &model_json(&got)),
        }
        .fail();
    }
    Ok(())
}

/// Migrates the project at `root` as `opts` says, returning what it changed (or, with
/// `dry_run`, would change).
pub fn migrate(root: &Path, opts: &Options) -> Result<Plan> {
    migrate_with(root, opts, |_| {})
}

/// [`migrate`], with `tamper` run on the staging copy before it is checked.
fn migrate_with(root: &Path, opts: &Options, tamper: impl FnOnce(&Path)) -> Result<Plan> {
    // The model's paths are absolute, so the root must be too for the operations' paths to be
    // relative to it.
    let root = &normalize(&std::path::absolute(root).map_err(io(root))?);
    let model = loaded(root)?;
    model
        .validate(ValidateOptions {
            require_lock: false,
        })
        .map_err(|e| Error::Load {
            path: root.to_path_buf(),
            message: e.to_string(),
        })?;
    let v3 = tempfile::tempdir().map_err(io(root))?;
    write_v3(&model, v3.path())?;
    let mut plan = plan(root, &model, v3.path(), opts)?;
    if plan.ops.is_empty() {
        return MigratedSnafu { path: root }.fail();
    }
    for op in &plan.ops {
        if let Op::Write { path, .. } = op
            && let Ok(body) = std::fs::read(root.join(path))
        {
            plan.before.insert(path.clone(), body);
        }
    }

    let staging = tempfile::tempdir().map_err(io(root))?;
    copy_tree(root, staging.path())?;
    apply(staging.path(), &plan.ops)?;
    // Restamp the lock with the digest of the project as migrated, which differs from the
    // fully-v3 one when some of it stays in mixed mode.
    if let Some(lock) = &model.lock
        && let Some(Op::Write { body, .. }) =
            (plan.ops.iter_mut()).find(|op| op.path() == Path::new(EDO_LOCK))
    {
        let digest = requirements_digest(staging.path())?;
        write_lock(staging.path(), lock, &digest)?;
        let path = staging.path().join(EDO_LOCK);
        *body = std::fs::read(&path).map_err(io(&path))?;
    }
    tamper(staging.path());
    check(staging.path(), &model)?;
    if opts.dry_run {
        return Ok(plan);
    }

    // Keep what each operation replaces, and the directories it creates, to undo the migration
    // if the project does not load.
    let mut backup: BTreeMap<PathBuf, Option<Vec<u8>>> = BTreeMap::new();
    let mut created = BTreeSet::new();
    for op in &plan.ops {
        let path = root.join(op.path());
        if backup.contains_key(&path) {
            continue;
        }
        let before = match std::fs::read(&path) {
            Ok(body) => Some(body),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(io(&path)(e)),
        };
        backup.insert(path.clone(), before);
        if matches!(op, Op::Write { .. }) {
            let new_dirs = (path.ancestors().skip(1))
                .take_while(|dir| *dir != root.as_path() && !dir.exists());
            created.extend(new_dirs.map(Path::to_path_buf));
        }
    }
    let Err(error) = apply(root, &plan.ops).and_then(|()| check(root, &model)) else {
        return Ok(plan);
    };
    let mut failed = Vec::new();
    for (path, before) in &backup {
        let restored = match before {
            Some(body) => std::fs::write(path, body),
            None => match std::fs::remove_file(path) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                other => other,
            },
        };
        if let Err(e) = restored {
            failed.push(format!("{}: {e}", path.display()));
        }
    }
    // Deepest first, so each is empty once the files in it are gone.
    for dir in created.iter().rev() {
        match std::fs::remove_dir(dir) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                failed.push(format!("{}: {e}", dir.display()));
            }
            _ => {}
        }
    }
    if failed.is_empty() {
        return Err(error);
    }
    RollbackFailedSnafu {
        error: error.to_string(),
        paths: failed,
    }
    .fail()
}

#[cfg(test)]
mod test {
    use super::*;

    /// Every file under `root`, with its content.
    fn tree(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
        let mut files = BTreeMap::new();
        let mut stack = vec![root.to_path_buf()];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).unwrap().flatten() {
                let path = entry.path();
                // Build outputs, such as the legacy loader's cargo metadata cache, may change.
                if path == root.join("build") {
                    continue;
                }
                if path.is_dir() {
                    stack.push(path);
                } else {
                    files.insert(rel(root, &path), std::fs::read(&path).unwrap_or_default());
                }
            }
        }
        files
    }

    /// Asserts `root` holds `before`, naming the files that differ.
    #[track_caller]
    fn assert_unchanged(root: &Path, before: &BTreeMap<PathBuf, Vec<u8>>) {
        let after = tree(root);
        let changed: Vec<&PathBuf> = (before.keys().chain(after.keys()))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .filter(|p| before.get(*p) != after.get(*p))
            .collect();
        assert!(changed.is_empty(), "changed: {changed:?}");
    }

    fn migrated(name: &str, opts: &Options) -> (tempfile::TempDir, PathBuf, Plan) {
        let (dir, root) = crate::test_util::project_copy(name);
        let plan = migrate(&root, opts).unwrap_or_else(|e| panic!("{name}: {e}"));
        (dir, root, plan)
    }

    /// The round trip of `tests/legacy_loader.rs`, in place: the project loads as v3 into the
    /// same model, its stubs are gone, and a second migration has nothing to do.
    #[test]
    fn migrates_in_place() {
        for name in ["local-kit", "external-kit", "project1"] {
            let (_dir, root) = crate::test_util::project_copy(name);
            let locked = root.join(TWOLITER_LOCK).exists();
            migrate(&root, &Options::default()).unwrap_or_else(|e| panic!("{name}: {e}"));
            let model = loaded(&root).unwrap();
            assert_eq!(model.origin, Origin::V3, "{name}");
            assert!(!root.join(TWOLITER_LOCK).exists(), "{name}");
            assert_eq!(root.join(EDO_LOCK).exists(), locked, "{name}");
            for pkg in model.packages.values() {
                let dir = model.path(&pkg.dir);
                assert!(dir.join(PACKAGE_TOML).is_file(), "{name}: {}", pkg.name);
                // Only packages that also build Rust code keep a Cargo.toml.
                assert_eq!(
                    dir.join(CARGO_TOML).exists(),
                    dir.join("src").exists(),
                    "{name}: {}",
                    pkg.name
                );
            }
            assert!(
                matches!(
                    migrate(&root, &Options::default()),
                    Err(Error::Migrated { .. })
                ),
                "{name}"
            );
        }
        let (_dir, root, _) = migrated("local-kit", &Options::default());
        // Every item was a stub, so the buildsys workspace and its shared files went with them.
        for gone in [
            "Cargo.toml",
            "Cargo.lock",
            "packages/build.rs",
            "packages/packages.rs",
        ] {
            assert!(!root.join(gone).exists(), "{gone}");
        }
        // The `sources/` workspace is not buildsys's.
        assert!(root.join("sources/Cargo.toml").is_file());
    }

    #[test]
    fn dry_runs_change_nothing() {
        let (_dir, root) = crate::test_util::project_copy("local-kit");
        // The checkout's `build/` may hold the state of earlier runs.
        let _ = std::fs::remove_dir_all(root.join("build"));
        let before = tree(&root);
        let plan = migrate(
            &root,
            &Options {
                dry_run: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_unchanged(&root, &before);
        // Not even the legacy loader's cargo metadata copy is written.
        assert!(!root.join("build/pint").exists());
        let described = plan.describe();
        assert!(
            described.contains("create packages/pkg-g/package.toml"),
            "{described}"
        );
        assert!(
            described.contains("remove packages/pkg-g/Cargo.toml"),
            "{described}"
        );
        assert!(described.contains("edit   Twoliter.toml"), "{described}");
    }

    /// A staging copy that does not load into the same model stops the migration before the
    /// project is touched.
    #[test]
    fn mismatches_roll_back() {
        let (_dir, root) = crate::test_util::project_copy("local-kit");
        let before = tree(&root);
        let err = migrate_with(&root, &Options::default(), |staging| {
            let spec = staging.join("packages/pkg-g/package.toml");
            let body = std::fs::read_to_string(&spec).unwrap();
            std::fs::write(&spec, format!("{body}\ndepends = [\"pkg-a-1.27\"]\n")).unwrap();
        })
        .unwrap_err();
        assert!(
            matches!(err, Error::Mismatch { .. } | Error::Load { .. }),
            "{err}"
        );
        assert_unchanged(&root, &before);
    }

    #[test]
    fn keep_cargo_touches_no_cargo_toml() {
        let (_dir, root) = crate::test_util::project_copy("local-kit");
        let cargo = |root: &Path| -> BTreeMap<PathBuf, Vec<u8>> {
            tree(root)
                .into_iter()
                .filter(|(p, _)| p.file_name() == Some(std::ffi::OsStr::new(CARGO_TOML)))
                .collect()
        };
        let before = cargo(&root);
        let plan = migrate(
            &root,
            &Options {
                keep_cargo: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(cargo(&root), before);
        assert!(!plan.mixed.is_empty());
        assert_eq!(loaded(&root).unwrap().origin, Origin::V3);
    }

    #[test]
    fn only_packages_leaves_the_rest_mixed() {
        let (_dir, root, _) = migrated(
            "local-kit",
            &Options {
                only: Some(Only::Packages),
                ..Default::default()
            },
        );
        assert!(!root.join("kits/core-kit").join(KIT_TOML).exists());
        assert!(root.join("kits/core-kit").join(CARGO_TOML).is_file());
        // The kits stay legacy, and so do the packages they name; the rest is migrated.
        let pkg_a = root.join("packages/pkg-a-1.27");
        assert!(!pkg_a.join(PACKAGE_TOML).exists());
        assert!(pkg_a.join(CARGO_TOML).is_file());
        assert!(root.join(CARGO_TOML).is_file());
        assert_eq!(loaded(&root).unwrap().origin, Origin::V3);
    }

    /// A `Cargo.toml` that builds Rust code stays, without its buildsys metadata or its
    /// dependencies on removed stubs.
    #[test]
    fn real_crates_keep_their_manifest() {
        let (_dir, root) = crate::test_util::project_copy("local-kit");
        let pkg = root.join("packages/pkg-g");
        std::fs::create_dir_all(pkg.join("src")).unwrap();
        std::fs::write(pkg.join("src/main.rs"), "fn main() {}\n").unwrap();
        migrate(&root, &Options::default()).unwrap();
        let manifest = std::fs::read_to_string(pkg.join(CARGO_TOML)).unwrap();
        assert!(!manifest.contains("build-package"), "{manifest}");
        assert!(!manifest.contains("pkg-f"), "{manifest}");
        assert!(
            manifest.contains("# RPM Requires"),
            "comments are kept: {manifest}"
        );
        assert!(pkg.join(PACKAGE_TOML).is_file());
        let workspace = std::fs::read_to_string(root.join(CARGO_TOML)).unwrap();
        assert!(workspace.contains("\"packages/pkg-g\""), "{workspace}");
        assert!(!workspace.contains("\"packages/pkg-f\""), "{workspace}");
    }

    /// A relative project path plans relative operations and, dry run, changes nothing.
    #[test]
    fn relative_roots_change_nothing_on_dry_runs() {
        let (_dir, root) = crate::test_util::project_copy("local-kit");
        let before = tree(&root);
        let cwd = std::env::current_dir().unwrap();
        let relative: PathBuf = (cwd.components().skip(1).map(|_| Path::new("..")))
            .chain([root.strip_prefix("/").unwrap()])
            .collect();
        assert!(relative.is_relative());
        let plan = migrate(
            &relative,
            &Options {
                dry_run: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_unchanged(&root, &before);
        assert!(plan.ops.iter().all(|op| op.path().is_relative()));
        assert!(
            plan.describe().contains("remove packages/pkg-g/Cargo.toml"),
            "{}",
            plan.describe()
        );
    }

    #[test]
    fn apply_stays_in_the_project() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let victim = outside.path().join("victim");
        std::fs::write(&victim, "keep").unwrap();
        for path in [victim.clone(), PathBuf::from("../victim"), PathBuf::new()] {
            let ops = [Op::Remove { path: path.clone() }];
            let err = apply(dir.path(), &ops).unwrap_err();
            assert!(
                matches!(err, Error::OutsideProject { .. }),
                "{path:?}: {err}"
            );
        }
        assert!(victim.exists());
    }

    /// The staging copy holds no symlinks, so staged writes never reach their targets.
    #[test]
    fn staging_does_not_write_through_symlinks() {
        let (_dir, root) = crate::test_util::project_copy("local-kit");
        let outside = tempfile::tempdir().unwrap();
        let twoliter = outside.path().join(TWOLITER_TOML);
        std::fs::rename(root.join(TWOLITER_TOML), &twoliter).unwrap();
        std::os::unix::fs::symlink(&twoliter, root.join(TWOLITER_TOML)).unwrap();
        let pkg = outside.path().join("pkg-g");
        std::fs::rename(root.join("packages/pkg-g"), &pkg).unwrap();
        std::os::unix::fs::symlink(&pkg, root.join("packages/pkg-g")).unwrap();
        std::os::unix::fs::symlink("missing", root.join("dangling")).unwrap();
        std::os::unix::fs::symlink("..", root.join("sbkeys/loop")).unwrap();
        let before = tree(outside.path());
        migrate(
            &root,
            &Options {
                dry_run: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_unchanged(outside.path(), &before);
    }

    #[test]
    fn custom_build_scripts_are_rust_targets() {
        let dir = tempfile::tempdir().unwrap();
        let stub = |manifest: &str, build: Option<&str>| {
            let _ = std::fs::remove_file(dir.path().join("build.rs"));
            if let Some(body) = build {
                std::fs::write(dir.path().join("build.rs"), body).unwrap();
            }
            is_stub(dir.path(), &manifest.parse().unwrap())
        };
        let lib = "[package]\nname = \"p\"\n[lib]\npath = \"../packages.rs\"\n";
        // Cargo runs an in-directory build.rs with no `build` key.
        assert!(!stub(lib, Some("fn main() { codegen() }")));
        assert!(stub(lib, Some("fn main() { buildsys::build() }")));
        assert!(stub(lib, None));
        let no_build = "[package]\nname = \"p\"\nbuild = false\n[lib]\npath = \"../packages.rs\"\n";
        assert!(stub(no_build, Some("fn main() { codegen() }")));
        let shared = "[package]\nname = \"p\"\nbuild = \"../build.rs\"\n";
        assert!(stub(shared, Some("fn main() { codegen() }")));
    }

    /// A workspace glob matching both stubs and real crates becomes the real crates: Cargo
    /// fails on a directory it matches without a manifest.
    #[test]
    fn workspace_globs_drop_removed_stubs() {
        let (_dir, root) = crate::test_util::project_copy("local-kit");
        let workspace = root.join(CARGO_TOML);
        let body = std::fs::read_to_string(&workspace).unwrap();
        let (head, tail) = body.split_once("members = [").unwrap();
        let tail = tail.split_once(']').unwrap().1;
        std::fs::write(
            &workspace,
            format!("{head}members = [\n    \"kits/*\",\n    \"packages/*\",\n    \"variants/*\",\n]{tail}"),
        )
        .unwrap();
        let pkg = root.join("packages/pkg-g");
        std::fs::create_dir_all(pkg.join("src")).unwrap();
        std::fs::write(pkg.join("src/main.rs"), "fn main() {}\n").unwrap();
        migrate(&root, &Options::default()).unwrap();
        let body = std::fs::read_to_string(&workspace).unwrap();
        let members: toml::Table = toml::from_str(&body).unwrap();
        assert_eq!(
            members["workspace"]["members"],
            toml::Value::Array(vec!["packages/pkg-g".into()]),
            "{body}"
        );
        let metadata = std::process::Command::new(env!("CARGO"))
            .args(["metadata", "--offline", "--no-deps", "--format-version=1"])
            .arg("--manifest-path")
            .arg(&workspace)
            .output()
            .unwrap();
        assert!(
            metadata.status.success(),
            "{}",
            String::from_utf8_lossy(&metadata.stderr)
        );
    }

    #[test]
    fn diffs_lines() {
        let d = diff("a\nb\nc\n", "a\nx\nc\n");
        assert!(d.contains("- b") && d.contains("+ x"), "{d}");
    }
}
