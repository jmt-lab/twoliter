//! Packages, kits, and variants described by `[package.metadata.build-*]` in Cargo manifests,
//! read with buildsys's own manifest code over one `cargo metadata` run (docs/pint/06).

use crate::model::{InputSet, Kit, Package, Variant};
use buildsys::BuildType;
use buildsys::inputs::package_inputs;
use buildsys::manifest::{CargoGraph, Manifest};
use guppy::MetadataCommand;
use snafu::{OptionExt, ResultExt, Snafu, ensure};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

pub const CARGO_TOML: &str = "Cargo.toml";
const CARGO_LOCK: &str = "Cargo.lock";
/// The workspace manifest that twoliter still accepts when the project has no `Cargo.toml`.
const DEPRECATED_WORKSPACE: &str = "variants/Cargo.toml";
/// The `cargo metadata` output, in pint's state directory ([`super::STATE_DIR`]).
pub const CARGO_METADATA: &str = "cargo-metadata.json";

/// The `[package.metadata]` tables that describe a build.
const BUILD_TABLES: [(&str, BuildType); 3] = [
    ("build-package", BuildType::Package),
    ("build-kit", BuildType::Kit),
    ("build-variant", BuildType::Variant),
];

#[derive(Debug, Snafu)]
#[snafu(visibility(pub(crate)))]
pub enum Error {
    #[snafu(display("failed to read {}: {source}", path.display()))]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },

    #[snafu(display("failed to parse {}: {source}", path.display()))]
    Parse {
        path: PathBuf,
        source: toml::de::Error,
    },

    #[snafu(display(
        "{}: unknown build metadata `[package.metadata.{key}]`; expected one of build-package, \
         build-kit, or build-variant",
        path.display()
    ))]
    UnknownMetadata { path: PathBuf, key: String },

    #[snafu(display("{}: `[package.metadata]` mixes {}", path.display(), tables.join(" and ")))]
    ConflictingMetadata { path: PathBuf, tables: Vec<String> },

    #[snafu(display("failed to run `cargo metadata` for {}: {source}", path.display()))]
    MetadataRun {
        path: PathBuf,
        source: std::io::Error,
    },

    #[snafu(display(
        "`cargo metadata` failed for {}: {stderr}\n(pint does not modify the project's \
         Cargo.lock; if it is out of date, update it with `cargo update --workspace --offline`)",
        path.display()
    ))]
    MetadataFailed { path: PathBuf, stderr: String },

    #[snafu(display("failed to write {}: {source}", path.display()))]
    Write {
        path: PathBuf,
        source: std::io::Error,
    },

    #[snafu(display("{} is not a workspace member: {source}", path.display()))]
    Manifest {
        path: PathBuf,
        source: Box<buildsys::manifest::Error>,
    },

    #[snafu(display("{} has no workspace {CARGO_TOML}", root.display()))]
    NoWorkspace { root: PathBuf },

    #[snafu(display(
        "{} has two workspaces, {CARGO_TOML} and {DEPRECATED_WORKSPACE}; remove {DEPRECATED_WORKSPACE}",
        root.display()
    ))]
    TwoWorkspaces { root: PathBuf },

    #[snafu(display("failed to compute the inputs of package `{package}`: {source}"))]
    Inputs {
        package: String,
        source: Box<buildsys::inputs::Error>,
    },
}

pub type Result<T> = std::result::Result<T, Error>;

/// One project item read from a Cargo manifest.
#[derive(Debug, Clone)]
pub enum Item {
    Package(Package),
    Kit(Kit),
    Variant(Variant),
}

/// The build type that the `[package.metadata.build-*]` table of `dir/Cargo.toml` declares, or
/// `None` when there is no `Cargo.toml` or it has no build metadata. Unknown `build-*` tables and
/// manifests with more than one are errors.
pub fn build_type(dir: &Path) -> Result<Option<BuildType>> {
    let path = dir.join(CARGO_TOML);
    if !path.is_file() {
        return Ok(None);
    }
    let body = std::fs::read_to_string(&path).context(ReadSnafu { path: &path })?;
    let table: toml::Table = toml::from_str(&body).context(ParseSnafu { path: &path })?;
    let Some(metadata) = table
        .get("package")
        .and_then(|p| p.get("metadata"))
        .and_then(toml::Value::as_table)
    else {
        return Ok(None);
    };
    let mut found = Vec::new();
    for key in metadata.keys().filter(|k| k.starts_with("build-")) {
        let build_type = BUILD_TABLES
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, t)| *t)
            .context(UnknownMetadataSnafu { path: &path, key })?;
        found.push((key.clone(), build_type));
    }
    ensure!(
        found.len() <= 1,
        ConflictingMetadataSnafu {
            path: &path,
            tables: found.iter().map(|(k, _)| k.clone()).collect::<Vec<_>>(),
        }
    );
    Ok(found.pop().map(|(_, t)| t))
}

/// The project's Cargo workspace. `cargo metadata` runs once, on first use.
pub struct Workspace {
    root: PathBuf,
    sources: PathBuf,
    graph: Option<CargoGraph>,
    /// Whether to keep a copy of the `cargo metadata` output for inspection.
    keep_metadata: bool,
}

impl Workspace {
    /// The workspace at the absolute `root`, whose source groups are under `root/sources`.
    pub fn new(root: &Path, sources: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
            sources: root.join(sources),
            graph: None,
            keep_metadata: true,
        }
    }

    /// This workspace, keeping no copy of the `cargo metadata` output in the project.
    pub fn read_only(self) -> Self {
        Self {
            keep_metadata: false,
            ..self
        }
    }

    /// The workspace manifest, chosen as twoliter's `cargo-metadata` task does: `Cargo.toml`,
    /// else the deprecated `variants/Cargo.toml`, but not both.
    fn manifest(&self) -> Result<PathBuf> {
        let present = |p: &Path| std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.len() > 0);
        let current = self.root.join(CARGO_TOML);
        let deprecated = self.root.join(DEPRECATED_WORKSPACE);
        match (present(&current), present(&deprecated)) {
            (true, true) => TwoWorkspacesSnafu { root: &self.root }.fail(),
            (true, false) => Ok(current),
            (false, true) => {
                tracing::warn!(
                    "found deprecated project workspace {}; please relocate it to {}",
                    deprecated.display(),
                    current.display()
                );
                Ok(deprecated)
            }
            (false, false) => NoWorkspaceSnafu { root: &self.root }.fail(),
        }
    }

    fn graph(&mut self) -> Result<&CargoGraph> {
        if self.graph.is_none() {
            let manifest = self.manifest()?;
            // pint leaves the project's files alone (D12), so an existing Cargo.lock is used
            // `--locked`, and one that cargo has to create is removed again.
            let lock = manifest.with_file_name(CARGO_LOCK);
            let had_lock = lock.exists();
            // The same flags as twoliter's `Makefile.toml`; guppy adds `--all-features`.
            let options: &[&str] = if had_lock {
                &["--offline", "--locked"]
            } else {
                &["--offline"]
            };
            let output = MetadataCommand::new()
                .manifest_path(&manifest)
                .current_dir(&self.root)
                .other_options(options.iter().copied())
                .cargo_command()
                .output()
                .context(MetadataRunSnafu { path: &manifest })?;
            if !had_lock {
                match std::fs::remove_file(&lock) {
                    Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                        return Err(e).context(WriteSnafu { path: &lock });
                    }
                    _ => {}
                }
            }
            ensure!(
                output.status.success(),
                MetadataFailedSnafu {
                    path: &manifest,
                    stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
                }
            );
            let path = self.root.join(super::STATE_DIR).join(CARGO_METADATA);
            let json = String::from_utf8_lossy(&output.stdout).into_owned();
            let graph = CargoGraph::parse(json, &path)
                .map_err(Box::new)
                .context(ManifestSnafu { path: &path })?;
            // A copy for inspection, replaced whole so a concurrent load never reads part of it.
            if self.keep_metadata {
                let parent = path.parent().expect("under the state directory");
                std::fs::create_dir_all(parent).context(WriteSnafu { path: parent })?;
                let mut tmp =
                    tempfile::NamedTempFile::new_in(parent).context(WriteSnafu { path: parent })?;
                std::io::Write::write_all(&mut tmp, &output.stdout)
                    .context(WriteSnafu { path: tmp.path() })?;
                tmp.persist(&path)
                    .map_err(|e| e.error)
                    .context(WriteSnafu { path: &path })?;
            }
            self.graph = Some(graph);
        }
        Ok(self.graph.as_ref().expect("loaded above"))
    }

    /// Reads the item in `dir`, if its `Cargo.toml` has build metadata. A `Cargo.toml` without
    /// any under the packages directory is a package, as buildsys assumes (`in_packages`).
    pub fn item(&mut self, dir: &Path, in_packages: bool) -> Result<Option<Item>> {
        let build_type = match build_type(dir)? {
            Some(t) => t,
            None if in_packages && dir.join(CARGO_TOML).is_file() => BuildType::Package,
            None => return Ok(None),
        };
        let path = dir.join(CARGO_TOML);
        let root = self.root.clone();
        let sources = self.sources.clone();
        let manifest = Manifest::with_graph(&path, self.graph()?)
            .map_err(Box::new)
            .context(ManifestSnafu { path: &path })?;
        let deps = manifest
            .direct_dependencies()
            .map_err(Box::new)
            .context(ManifestSnafu { path: &path })?;
        let select = |build_type: BuildType, build_only: bool| -> BTreeSet<String> {
            deps.iter()
                .filter(|d| d.build_type == build_type && (d.build || !build_only))
                .map(|d| d.name.clone())
                .collect()
        };
        let info = manifest.info();
        let rel_dir = relative(&root, dir);
        Ok(Some(match build_type {
            BuildType::Kit => Item::Kit(Kit {
                name: info.kit_name().to_string(),
                vendor: info
                    .kit_vendor()
                    .map_err(Box::new)
                    .context(ManifestSnafu { path: &path })?,
                dir: rel_dir,
                packages: select(BuildType::Package, true),
                kits: select(BuildType::Kit, false),
            }),
            BuildType::Variant => Item::Variant(Variant {
                name: dir_name(dir),
                dir: rel_dir,
                manifest: info.build_variant().cloned().unwrap_or_default(),
                local_packages: select(BuildType::Package, true),
                kits: select(BuildType::Kit, false),
            }),
            _ => {
                let name = info.package_name().to_string();
                let spec = PathBuf::from(format!("{name}.spec"));
                let build_package = info.build_package();
                let mut files = vec![relative(&root, &path)];
                if dir.join(&spec).is_file() {
                    let inputs = package_inputs(&manifest, dir, &root, &sources)
                        .map_err(Box::new)
                        .context(InputsSnafu { package: &name })?;
                    let in_dir = std::iter::once(&inputs.spec)
                        .chain(&inputs.bundle_outputs)
                        .chain(&inputs.spec_sources)
                        .chain(&inputs.spec_patches);
                    files.extend(in_dir.map(|f| relative(&root, &dir.join(f))));
                    files.extend(inputs.source_group_files.iter().map(|f| relative(&root, f)));
                } else {
                    // The spec is an external file; its sources are known once it is fetched.
                    files.push(relative(&root, &dir.join(&spec)));
                }
                files.sort();
                files.dedup();
                Item::Package(Package {
                    rpm_name: name.clone(),
                    name,
                    dir: rel_dir,
                    spec,
                    // `[dependencies]` are RPM `Requires`; kits and variants that include the
                    // package ship them too, so they are dependencies of the package here.
                    depends: select(BuildType::Package, false),
                    kits: select(BuildType::Kit, false),
                    external_files: info.external_files().cloned().unwrap_or_default(),
                    source_groups: info.source_groups().cloned().unwrap_or_default(),
                    variant_sensitive: info.variant_sensitive().cloned(),
                    package_features: build_package
                        .and_then(|b| b.package_features.clone())
                        .unwrap_or_default(),
                    module_signing: info.module_signing(),
                    releases_url: build_package.and_then(|b| b.releases_url.clone()),
                    inputs: InputSet { files },
                })
            }
        }))
    }
}

fn dir_name(dir: &Path) -> String {
    dir.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn relative(root: &Path, path: &Path) -> PathBuf {
    path.strip_prefix(root).unwrap_or(path).to_path_buf()
}

#[cfg(test)]
mod test {
    use super::*;

    fn manifest(body: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(CARGO_TOML), body).unwrap();
        dir
    }

    #[test]
    fn build_type_reads_the_metadata_table() {
        let dir =
            manifest("[package]\nname = \"k\"\n[package.metadata.build-kit]\nvendor = \"v\"\n");
        assert_eq!(build_type(dir.path()).unwrap(), Some(BuildType::Kit));
        let dir = manifest("[package]\nname = \"p\"\n");
        assert_eq!(build_type(dir.path()).unwrap(), None);
        let empty = tempfile::tempdir().unwrap();
        assert_eq!(build_type(empty.path()).unwrap(), None);
    }

    #[test]
    fn unknown_and_mixed_metadata_are_errors() {
        let dir = manifest("[package]\nname = \"p\"\n[package.metadata.build-pacakge]\n");
        let msg = build_type(dir.path()).unwrap_err().to_string();
        assert!(msg.contains("build-pacakge"), "{msg}");
        let dir = manifest(
            "[package]\nname = \"p\"\n[package.metadata.build-package]\n\
             [package.metadata.build-kit]\nvendor = \"v\"\n",
        );
        assert!(matches!(
            build_type(dir.path()).unwrap_err(),
            Error::ConflictingMetadata { .. }
        ));
    }

    #[test]
    fn workspace_manifest_falls_back_to_variants() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let workspace = Workspace::new(root, Path::new("sources"));
        assert!(matches!(
            workspace.manifest().unwrap_err(),
            Error::NoWorkspace { .. }
        ));
        std::fs::create_dir(root.join("variants")).unwrap();
        std::fs::write(root.join(DEPRECATED_WORKSPACE), "[workspace]\n").unwrap();
        assert_eq!(
            workspace.manifest().unwrap(),
            root.join(DEPRECATED_WORKSPACE)
        );
        std::fs::write(root.join(CARGO_TOML), "[workspace]\n").unwrap();
        assert!(matches!(
            workspace.manifest().unwrap_err(),
            Error::TwoWorkspaces { .. }
        ));
    }
}
