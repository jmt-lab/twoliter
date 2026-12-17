//! The schema-version 1 and 2 front-end (docs/pint/06).
//!
//! `Twoliter.toml` and `Twoliter.override` are read through `twoliter-project`, exactly as
//! twoliter reads them; packages, kits, and variants come from the Cargo workspace
//! ([`cargo`]); `Twoliter.lock` is checked and translated by [`lock`]. Nothing in the project is
//! written except pint's own state under `build/pint/`.

pub mod cargo;
pub mod lock;
pub mod makefile;

use super::{LoadOptions, Project, TWOLITER_TOML, overrides};
use crate::model::{
    ImageOverride, ImageRef, Kit, Layout, Lookaside, Origin, Overrides, Package, ProjectModel,
    StorageConfig, Variant, Vendor,
};
use cargo::{Item, Workspace};
use edo::context::Schema;
use semver::{Version, VersionReq};
use snafu::{ResultExt, Snafu};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use twoliter_project::{ImageView, LockFile, ProjectView};

/// pint's state directory in a legacy project, relative to its root: edo storage, the event log,
/// and the `cargo metadata` output. twoliter's own `build/` directories are left alone (D12).
pub const STATE_DIR: &str = "build/pint";

/// The twoliter variable that names the HTTP lookaside cache.
const LOOKASIDE_VAR: &str = "BUILDSYS_LOOKASIDE_CACHE";

#[derive(Debug, Snafu)]
#[snafu(visibility(pub(crate)))]
pub enum Error {
    #[snafu(display("{}: {message}", path.display()))]
    ProjectFile { path: PathBuf, message: String },

    #[snafu(display("{}: {message}", path.display()))]
    LockFile { path: PathBuf, message: String },

    #[snafu(display("failed to read {}: {source}", path.display()))]
    ReadLock {
        path: PathBuf,
        source: std::io::Error,
    },

    #[snafu(display("{} is out of date: {reason}; run `pint update`", path.display()))]
    StaleLock { path: PathBuf, reason: String },

    #[snafu(display(
        "{} declares no SDK and there is no Twoliter.lock to take it from the kits; run \
         `pint update`",
        path.display()
    ))]
    NoSdk { path: PathBuf },

    #[snafu(display("{} and {} both declare {what} `{name}`", first.display(), second.display()))]
    Duplicate {
        what: String,
        name: String,
        first: PathBuf,
        second: PathBuf,
    },

    #[snafu(transparent)]
    Cargo { source: cargo::Error },

    #[snafu(transparent)]
    Overrides { source: overrides::Error },
}

pub type Result<T> = std::result::Result<T, Error>;

/// The items of a project, keyed by name, with the directory that declared each.
#[derive(Default)]
pub(crate) struct Items {
    pub packages: BTreeMap<String, (PathBuf, Package)>,
    pub kits: BTreeMap<String, (PathBuf, Kit)>,
    pub variants: BTreeMap<String, (PathBuf, Variant)>,
}

impl Items {
    /// Adds `item`, declared in `dir`, failing on a name declared before.
    pub fn insert(&mut self, dir: &Path, item: Item) -> Result<()> {
        fn add<T>(
            map: &mut BTreeMap<String, (PathBuf, T)>,
            what: &str,
            name: String,
            dir: &Path,
            item: T,
        ) -> Result<()> {
            if let Some((first, _)) = map.get(&name) {
                return DuplicateSnafu {
                    what,
                    name,
                    first: first.clone(),
                    second: dir,
                }
                .fail();
            }
            map.insert(name, (dir.to_path_buf(), item));
            Ok(())
        }
        match item {
            Item::Package(p) => add(&mut self.packages, "package", p.name.clone(), dir, p),
            Item::Kit(k) => add(&mut self.kits, "kit", k.name.clone(), dir, k),
            Item::Variant(v) => add(&mut self.variants, "variant", v.name.clone(), dir, v),
        }
    }
}

/// The sorted subdirectories of `dir`; none when it does not exist.
pub(crate) fn subdirs(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut dirs = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            dirs.push(path);
        }
    }
    dirs.sort();
    Ok(dirs)
}

fn image_ref(image: &ImageView) -> ImageRef {
    ImageRef {
        name: image.name.clone(),
        vendor: image.vendor.clone(),
        version: exact(&image.version),
    }
}

/// Legacy versions are exact.
fn exact(version: &Version) -> VersionReq {
    VersionReq::parse(&format!("={version}")).expect("`=<semver>` is a valid requirement")
}

/// Loads the legacy project at the absolute `root`.
pub fn load(root: &Path, options: &LoadOptions) -> Result<Project> {
    let toml_path = root.join(TWOLITER_TOML);
    let view = ProjectView::read(&toml_path).map_err(|e| Error::ProjectFile {
        path: toml_path.clone(),
        message: format!("{e:#}"),
    })?;

    let lock_path = root.join(super::v3::TWOLITER_LOCK);
    let lock_file = if lock::exists(root) {
        let lock = LockFile::read(&lock_path).map_err(|e| Error::LockFile {
            path: lock_path.clone(),
            message: format!("{e:#}"),
        })?;
        if let Some(reason) = lock::check(&view, &lock) {
            return StaleLockSnafu {
                path: lock_path,
                reason,
            }
            .fail();
        }
        let body = std::fs::read(&lock_path).context(ReadLockSnafu { path: &lock_path })?;
        Some((lock, lock::file_digest(&body)))
    } else {
        None
    };

    let sdk = match (&view.sdk, &lock_file) {
        (Some(sdk), _) => image_ref(sdk),
        (None, Some((lock, _))) => ImageRef {
            name: lock.sdk.name.clone(),
            vendor: lock.sdk.vendor.clone(),
            version: exact(&lock.sdk.version),
        },
        (None, None) => return NoSdkSnafu { path: toml_path }.fail(),
    };
    // twoliter fetches every locked kit, so the kits only the lock names (dependencies of the
    // declared ones) are available to the build too.
    let mut external_kits: Vec<ImageRef> = view.kits.iter().map(image_ref).collect();
    if let Some((lock, _)) = &lock_file {
        for kit in &lock.kits {
            if !external_kits
                .iter()
                .any(|k| k.name == kit.name && k.vendor == kit.vendor)
            {
                external_kits.push(ImageRef {
                    name: kit.name.clone(),
                    vendor: kit.vendor.clone(),
                    version: exact(&kit.version),
                });
            }
        }
    }

    let mut merged = Overrides {
        image: view
            .overrides
            .iter()
            .map(|(vendor, images)| {
                let images = images
                    .iter()
                    .map(|(image, o)| {
                        let o = ImageOverride {
                            registry: o.registry.clone(),
                            name: o.name.clone(),
                        };
                        (image.clone(), o)
                    })
                    .collect();
                (vendor.clone(), images)
            })
            .collect(),
        ..Default::default()
    };
    overrides::merge(
        &mut merged,
        overrides::collect(root, &options.overrides, &options.vendors)?,
    );

    let layout = Layout::default();
    let mut workspace = Workspace::new(root, &layout.sources);
    if options.read_only {
        workspace = workspace.read_only();
    }
    let mut items = Items::default();
    for (dir, in_packages) in [
        (&layout.packages, true),
        (&layout.kits, false),
        (&layout.variants, false),
    ] {
        let dir = root.join(dir);
        for sub in subdirs(&dir).context(cargo::ReadSnafu { path: &dir })? {
            if let Some(item) = workspace.item(&sub, in_packages)? {
                items.insert(&sub, item)?;
            }
        }
    }

    let mut model = ProjectModel {
        root: root.to_path_buf(),
        origin: Origin::Legacy {
            schema_version: view.schema_version,
        },
        release_version: view.release_version,
        project_vendor: view.project_vendor,
        sdk,
        vendors: view
            .vendors
            .into_iter()
            .map(|(name, registry)| (name, Vendor { registry }))
            .collect(),
        external_kits,
        packages: items
            .packages
            .into_iter()
            .map(|(k, (_, v))| (k, v))
            .collect(),
        kits: items.kits.into_iter().map(|(k, (_, v))| (k, v)).collect(),
        variants: items
            .variants
            .into_iter()
            .map(|(k, (_, v))| (k, v))
            .collect(),
        lock: None,
        overrides: merged,
        storage: StorageConfig {
            lookaside: makefile::env(LOOKASIDE_VAR, root).map(|url| Lookaside::Http { url }),
            build_cache: None,
            output_cache: None,
        },
        layout,
    };
    model.lock = lock_file.map(|(lock, digest)| lock::translate(&model, &lock, digest));
    Ok(Project {
        model,
        overlay: Schema::default(),
        warnings: Vec::new(),
    })
}

#[cfg(test)]
mod test {
    use super::*;
    use crate::model::ValidateOptions;
    use crate::test_util::project_copy;

    fn load_copy(name: &str) -> (tempfile::TempDir, Result<Project>) {
        let (dir, root) = project_copy(name);
        let project = load(&root, &LoadOptions::default());
        (dir, project)
    }

    #[test]
    fn loads_the_reference_projects() {
        for name in ["project1", "local-kit", "external-kit", "guest-images-kit"] {
            let (_dir, project) = load_copy(name);
            let model = project.unwrap_or_else(|e| panic!("{name}: {e}")).model;
            model
                .validate(ValidateOptions {
                    require_lock: false,
                })
                .unwrap_or_else(|e| panic!("{name}: {e}"));
            assert!(matches!(model.origin, Origin::Legacy { schema_version: 1 }));
        }
        // A buildsys fixture: its variant names are not valid variants, so it loads but does
        // not validate.
        let (_dir, project) = load_copy("guest-images-graph");
        let model = project.unwrap().model;
        assert_eq!(model.variants["host"].local_packages.len(), 0);
        assert!(model.kits.contains_key("middle-kit"));
    }

    #[test]
    fn local_kit_matches_its_v3_rendition() {
        let (_dir, legacy) = load_copy("local-kit");
        let legacy = legacy.unwrap().model;
        let v3 = super::super::load(
            &crate::test_util::project("v3-local-kit"),
            &LoadOptions::default(),
        )
        .unwrap()
        .model;
        assert_eq!(legacy.kits, v3.kits);
        for (name, pkg) in &v3.packages {
            let ours = &legacy.packages[name];
            assert_eq!(ours.depends, pkg.depends, "{name}");
            assert_eq!(ours.kits, pkg.kits, "{name}");
            assert_eq!(ours.rpm_name, pkg.rpm_name, "{name}");
        }
        assert_eq!(
            legacy.variants["hello-ootb"].kits,
            v3.variants["hello-ootb"].kits
        );
    }

    #[test]
    fn lock_is_translated_to_the_effective_location() {
        let (_dir, project) = load_copy("local-kit");
        let model = project.unwrap().model;
        // Twoliter.override redirects the SDK; Twoliter.lock keeps the original source.
        let sdk = &model.lock.as_ref().unwrap().images["//bottlerocket-sdk"];
        assert_eq!(sdk.kind, "twoliter-image");
        assert_eq!(
            sdk.uri,
            "public.ecr.aws/bottlerocket/bottlerocket-sdk:v0.66.0"
        );
        assert!(sdk.digest.starts_with("twoliter:"), "{}", sdk.digest);
        model.validate(ValidateOptions::default()).unwrap();
    }

    #[test]
    fn lock_only_kits_are_external_kits() {
        let (_dir, root) = project_copy("external-kit");
        let lock = root.join(super::super::v3::TWOLITER_LOCK);
        let body = std::fs::read_to_string(&lock).unwrap();
        std::fs::write(
            &lock,
            body + "\n[[kit]]\nname = \"base-kit\"\nversion = \"2.0.0\"\nvendor = \
                    \"custom-vendor\"\nsource = \"definitely-wont-resolve/base-kit:v2.0.0\"\n\
                    digest = \"AA==\"\n",
        )
        .unwrap();
        let model = load(&root, &LoadOptions::default()).unwrap().model;
        assert!(model.external_kit("custom-vendor", "base-kit").is_some());
        assert_eq!(model.sdk.name, "bottlerocket-sdk");
        assert!(
            model
                .lock
                .unwrap()
                .images
                .contains_key("//kits/custom-vendor/base-kit")
        );
    }

    #[test]
    fn stale_lock_asks_for_pint_update() {
        let (_dir, root) = project_copy("local-kit");
        let lock = root.join(super::super::v3::TWOLITER_LOCK);
        let body = std::fs::read_to_string(&lock).unwrap();
        std::fs::write(&lock, body.replace("0.66.0", "0.65.0")).unwrap();
        let msg = load(&root, &LoadOptions::default())
            .unwrap_err()
            .to_string();
        assert!(msg.contains("out of date"), "{msg}");
        assert!(msg.contains("run `pint update`"), "{msg}");

        let (_dir, root) = project_copy("external-kit");
        let lock = root.join(super::super::v3::TWOLITER_LOCK);
        let body = std::fs::read_to_string(&lock).unwrap();
        std::fs::write(&lock, body.replace("core-kit", "other-kit")).unwrap();
        let msg = load(&root, &LoadOptions::default())
            .unwrap_err()
            .to_string();
        assert!(msg.contains("does not lock kit core-kit-1.0.0"), "{msg}");

        // A kit removed from Twoliter.toml but still locked.
        let (_dir, root) = project_copy("external-kit");
        let toml = root.join(TWOLITER_TOML);
        let body = std::fs::read_to_string(&toml).unwrap();
        let (declared, _) = body.split_once("[[kit]]").unwrap();
        std::fs::write(&toml, declared).unwrap();
        let msg = load(&root, &LoadOptions::default())
            .unwrap_err()
            .to_string();
        assert!(msg.contains("declares no kits"), "{msg}");
        assert!(msg.contains("run `pint update`"), "{msg}");
    }

    #[test]
    fn missing_sdk_needs_a_lock() {
        let (_dir, root) = project_copy("external-kit");
        std::fs::remove_file(root.join(super::super::v3::TWOLITER_LOCK)).unwrap();
        let msg = load(&root, &LoadOptions::default())
            .unwrap_err()
            .to_string();
        assert!(msg.contains("declares no SDK"), "{msg}");
    }

    #[test]
    fn unlocked_project_validation_names_twoliter_lock() {
        let (_dir, root) = project_copy("project1");
        let model = load(&root, &LoadOptions::default()).unwrap().model;
        let msg = model
            .validate(ValidateOptions::default())
            .unwrap_err()
            .to_string();
        assert!(msg.contains("not in Twoliter.lock"), "{msg}");
    }

    #[tokio::test]
    async fn lock_store_is_frozen() {
        let (_dir, root) = project_copy("local-kit");
        let model = load(&root, &LoadOptions::default()).unwrap().model;
        let store = lock::TwoliterLockStore::new(&model, "requirements".into());
        let edo_lock = edo::context::LockStore::load(&store)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(edo_lock.digest(), "requirements");
        let sdk = &edo_lock.content()[&edo::context::Addr::parse("//bottlerocket-sdk").unwrap()];
        assert_eq!(sdk.kind, "twoliter-image");
        let msg = edo::context::LockStore::store(&store, &edo_lock)
            .await
            .unwrap_err()
            .to_string();
        assert!(msg.contains("pint update"), "{msg}");
    }
}
