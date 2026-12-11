//! The schema-version 3 front-end (docs/pint/07).
//!
//! Each directory under the packages, kits, and variants directories describes one item with
//! `package.toml`, `kit.toml`, or `variant.toml`. An `edo.toml` next to `Twoliter.toml` or next
//! to an item file is merged over the lowered schema.

mod files;

use super::{LoadOptions, Project, overrides};
use crate::model::{
    InputSet, Kit, Lock, LockedImage, Origin, Package, ProjectModel, StorageConfig, Variant,
};
use buildsys::inputs::{CommonInputs, PackageInputSpec, package_inputs_for};
use edo::context::{Addr, Schema};
use files::{KitToml, PackageToml, TwoliterToml, VariantToml};
use serde::de::DeserializeOwned;
use snafu::{ResultExt, Snafu, ensure};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub const PACKAGE_TOML: &str = "package.toml";
pub const KIT_TOML: &str = "kit.toml";
pub const VARIANT_TOML: &str = "variant.toml";
pub const EDO_TOML: &str = "edo.toml";
pub const EDO_LOCK: &str = "edo.lock.json";
pub const TWOLITER_LOCK: &str = "Twoliter.lock";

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

    #[snafu(display("failed to parse {}: {source}", path.display()))]
    ParseLock {
        path: PathBuf,
        source: serde_json::Error,
    },

    #[snafu(display(
        "{} has legacy `[package.metadata.build-*]` metadata and no {expected}; legacy metadata \
         in a v3 project lands in phase 2",
        path.display()
    ))]
    LegacyMetadata { path: PathBuf, expected: String },

    #[snafu(display(
        "{} has `[package.metadata.build-*]` metadata, but {expected} next to it already \
         describes this directory; remove the Cargo metadata",
        path.display()
    ))]
    MixedMetadata { path: PathBuf, expected: String },

    #[snafu(display("{} and {} both declare {what} `{name}`", first.display(), second.display()))]
    Duplicate {
        what: String,
        name: String,
        first: PathBuf,
        second: PathBuf,
    },

    #[snafu(display("failed to compute the inputs of package `{package}`: {source}"))]
    Inputs {
        package: String,
        source: Box<buildsys::inputs::Error>,
    },

    #[snafu(display("invalid namespace for {}: {source}", path.display()))]
    Namespace {
        path: PathBuf,
        source: Box<edo::context::ContextError>,
    },

    #[snafu(transparent)]
    Overrides { source: overrides::Error },
}

pub type Result<T> = std::result::Result<T, Error>;

fn read_toml<T: DeserializeOwned>(path: &Path) -> Result<T> {
    let body = std::fs::read_to_string(path).context(ReadSnafu { path })?;
    toml::from_str(&body).context(ParseSnafu { path })
}

/// Whether the `Cargo.toml` in `dir` carries `[package.metadata.build-*]` tables.
fn has_build_metadata(dir: &Path) -> Result<bool> {
    let path = dir.join("Cargo.toml");
    if !path.is_file() {
        return Ok(false);
    }
    let table: toml::Table = read_toml(&path)?;
    Ok(table
        .get("package")
        .and_then(|p| p.get("metadata"))
        .and_then(|m| m.as_table())
        .is_some_and(|m| m.keys().any(|k| k.starts_with("build-"))))
}

/// The item directories under `dir`, sorted, with the item file each must contain. Applies the
/// mixed-mode rules: the pint file is authoritative, a `Cargo.toml` without build metadata may
/// sit next to it, and Cargo metadata alone is not supported yet.
fn item_dirs(dir: &Path, file: &str) -> Result<Vec<PathBuf>> {
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut dirs = Vec::new();
    for entry in std::fs::read_dir(dir).context(ReadSnafu { path: dir })? {
        let path = entry.context(ReadSnafu { path: dir })?.path();
        if !path.is_dir() {
            continue;
        }
        let has_file = path.join(file).is_file();
        let legacy = has_build_metadata(&path)?;
        ensure!(
            !(has_file && legacy),
            MixedMetadataSnafu {
                path: path.join("Cargo.toml"),
                expected: file,
            }
        );
        ensure!(
            !legacy,
            LegacyMetadataSnafu {
                path: path.join("Cargo.toml"),
                expected: file,
            }
        );
        if has_file {
            dirs.push(path);
        }
    }
    dirs.sort();
    Ok(dirs)
}

fn dir_name(dir: &Path) -> String {
    dir.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn relative(root: &Path, path: &Path) -> PathBuf {
    path.strip_prefix(root).unwrap_or(path).to_path_buf()
}

/// Loads the v3 project at the absolute `root`.
pub fn load(root: &Path, options: &LoadOptions) -> Result<Project> {
    let twoliter: TwoliterToml = read_toml(&root.join(super::TWOLITER_TOML))?;
    let layout = twoliter.layout.clone();

    let mut warnings = Vec::new();
    if root.join(TWOLITER_LOCK).exists() {
        warnings.push(format!(
            "{TWOLITER_LOCK} is ignored in schema-version 3 projects; pint uses {EDO_LOCK}"
        ));
    }

    let mut overlay = Schema::default();
    merge_edo_toml(root, None, &mut overlay)?;

    let mut packages: BTreeMap<String, (PathBuf, Package)> = BTreeMap::new();
    for dir in item_dirs(&root.join(&layout.packages), PACKAGE_TOML)? {
        let pkg = load_package(root, &layout.sources, &dir)?;
        if let Some((first, _)) = packages.get(&pkg.name) {
            return DuplicateSnafu {
                what: "package",
                name: &pkg.name,
                first: first.clone(),
                second: dir,
            }
            .fail();
        }
        merge_edo_toml(&dir, Some("//packages"), &mut overlay)?;
        packages.insert(pkg.name.clone(), (dir, pkg));
    }

    let mut kits: BTreeMap<String, (PathBuf, Kit)> = BTreeMap::new();
    for dir in item_dirs(&root.join(&layout.kits), KIT_TOML)? {
        let toml: KitToml = read_toml(&dir.join(KIT_TOML))?;
        let kit = Kit {
            name: toml.kit.name.unwrap_or_else(|| dir_name(&dir)),
            vendor: toml
                .kit
                .vendor
                .unwrap_or_else(|| twoliter.project_vendor.clone()),
            dir: relative(root, &dir),
            packages: toml.kit.packages,
            kits: toml.kit.kits,
        };
        if let Some((first, _)) = kits.get(&kit.name) {
            return DuplicateSnafu {
                what: "kit",
                name: &kit.name,
                first: first.clone(),
                second: dir,
            }
            .fail();
        }
        merge_edo_toml(&dir, Some(&format!("//kits/{}", kit.vendor)), &mut overlay)?;
        kits.insert(kit.name.clone(), (dir, kit));
    }

    let mut variants = BTreeMap::new();
    for dir in item_dirs(&root.join(&layout.variants), VARIANT_TOML)? {
        let toml: VariantToml = read_toml(&dir.join(VARIANT_TOML))?;
        let variant = Variant {
            name: dir_name(&dir),
            dir: relative(root, &dir),
            manifest: toml.variant.manifest,
            local_packages: toml.variant.local_packages,
            kits: toml.variant.kits,
        };
        merge_edo_toml(&dir, Some("//variants"), &mut overlay)?;
        variants.insert(variant.name.clone(), variant);
    }

    let model = ProjectModel {
        root: root.to_path_buf(),
        origin: Origin::V3,
        release_version: twoliter.release_version.to_string(),
        project_vendor: twoliter.project_vendor,
        sdk: twoliter.sdk,
        vendors: twoliter.vendor,
        external_kits: twoliter.kit,
        packages: packages.into_iter().map(|(k, (_, v))| (k, v)).collect(),
        kits: kits.into_iter().map(|(k, (_, v))| (k, v)).collect(),
        variants,
        lock: read_lock(&root.join(EDO_LOCK))?,
        overrides: overrides::collect(root, &options.overrides, &options.vendors)?,
        storage: StorageConfig {
            lookaside: twoliter.lookaside,
            build_cache: twoliter.storage.build_cache,
            output_cache: twoliter.storage.output_cache,
        },
        layout,
    };
    Ok(Project {
        model,
        overlay,
        warnings,
    })
}

fn load_package(root: &Path, sources: &Path, dir: &Path) -> Result<Package> {
    let table = read_toml::<PackageToml>(&dir.join(PACKAGE_TOML))?.package;
    let name = table.name.unwrap_or_else(|| dir_name(dir));
    let rpm_name = table.rpm_name.unwrap_or_else(|| name.clone());
    let spec = table
        .spec
        .unwrap_or_else(|| PathBuf::from(format!("{rpm_name}.spec")));
    let mut external_files = table.external_files;
    external_files.extend(table.source.into_iter().map(|alias| alias.0));

    let mut files = vec![relative(root, &dir.join(PACKAGE_TOML))];
    if dir.join(&spec).is_file() {
        let inputs = package_inputs_for(
            &PackageInputSpec {
                package_name: &rpm_name,
                spec_file: Some(&spec),
                module_signing: table.module_signing,
                external_files: &external_files,
                source_groups: Some(&table.source_groups),
            },
            CommonInputs {
                manifest: PathBuf::from(PACKAGE_TOML),
                external_kit_metadata: root.join(EDO_LOCK),
                env: Vec::new(),
            },
            dir,
            &root.join(sources),
        )
        .map_err(Box::new)
        .context(InputsSnafu { package: &name })?;
        let in_dir = std::iter::once(&inputs.spec)
            .chain(&inputs.bundle_outputs)
            .chain(&inputs.spec_sources)
            .chain(&inputs.spec_patches);
        files.extend(in_dir.map(|f| relative(root, &dir.join(f))));
        files.extend(inputs.source_group_files.iter().map(|f| relative(root, f)));
    } else {
        // The spec is an external file; its sources are known once it is fetched.
        files.push(relative(root, &dir.join(&spec)));
    }
    files.sort();
    files.dedup();

    Ok(Package {
        name,
        rpm_name,
        dir: relative(root, dir),
        spec,
        depends: table.depends,
        kits: table.kits,
        external_files,
        source_groups: table.source_groups,
        variant_sensitive: table.variant_sensitive,
        package_features: table.package_features,
        module_signing: table.module_signing,
        releases_url: table.releases_url,
        inputs: InputSet { files },
    })
}

/// Merges `dir/edo.toml`, if present, into `overlay`, rooted at `namespace`.
fn merge_edo_toml(dir: &Path, namespace: Option<&str>, overlay: &mut Schema) -> Result<()> {
    let path = dir.join(EDO_TOML);
    if !path.is_file() {
        return Ok(());
    }
    let mut schema: Schema = read_toml(&path)?;
    schema.propagate();
    if let Some(namespace) = namespace {
        let ns = Addr::parse(namespace)
            .map_err(Box::new)
            .context(NamespaceSnafu { path: &path })?;
        schema.with_namespace(&ns);
    }
    overlay.merge(&schema);
    Ok(())
}

/// The lock edo writes: a digest of the requirements, and the element each resolved to.
#[derive(serde::Deserialize)]
struct EdoLock {
    digest: String,
    #[serde(default)]
    refs: BTreeMap<String, serde_json::Map<String, serde_json::Value>>,
}

fn read_lock(path: &Path) -> Result<Option<Lock>> {
    if !path.is_file() {
        return Ok(None);
    }
    let body = std::fs::read_to_string(path).context(ReadSnafu { path })?;
    let lock: EdoLock = serde_json::from_str(&body).context(ParseLockSnafu { path })?;
    let field = |element: &serde_json::Map<String, serde_json::Value>, key: &str| {
        element
            .get(key)
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string()
    };
    Ok(Some(Lock {
        digest: lock.digest,
        images: lock
            .refs
            .into_iter()
            .map(|(addr, element)| {
                let image = LockedImage {
                    kind: field(&element, "kind"),
                    uri: field(&element, "uri"),
                    digest: field(&element, "ref"),
                };
                (addr, image)
            })
            .collect(),
    }))
}
