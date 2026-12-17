//! Writes a [`ProjectModel`] as a schema-version 3 project.
//!
//! The output loads through the v3 loader into a model equal to the input, up to
//! [`ProjectModel::normalized`]: `Twoliter.toml`, `Twoliter.override.toml` for the overrides,
//! `edo.lock.json` for the lock, and a `package.toml`, `kit.toml`, or `variant.toml` per item.
//! Every other file of the item directories, and the sources directory, is copied, since builds
//! and input sets read them; `Cargo.toml` is not, as v3 rejects build metadata next to an item
//! file.

use crate::load::TWOLITER_TOML;
use crate::load::legacy::cargo::CARGO_TOML;
use crate::load::overrides::OVERRIDE_FILE;
use crate::load::v3::{EDO_LOCK, KIT_TOML, PACKAGE_TOML, VARIANT_TOML};
use crate::model::{Layout, Lock, ProjectModel};
use edo::context::{Addr, Element};
use serde::Serialize;
use serde_json::{Value, json};
use snafu::{ResultExt, Snafu};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Snafu)]
#[snafu(visibility(pub(crate)))]
pub enum Error {
    #[snafu(display(
        "release-version `{version}` is not semver, which schema-version 3 requires: {source}"
    ))]
    ReleaseVersion {
        version: String,
        source: semver::Error,
    },

    #[snafu(display("failed to serialize {}: {message}", path.display()))]
    Serialize { path: PathBuf, message: String },

    #[snafu(display("failed to write {}: {source}", path.display()))]
    Write {
        path: PathBuf,
        source: std::io::Error,
    },

    #[snafu(display("failed to compute the requirements digest of {}: {message}", path.display()))]
    Digest { path: PathBuf, message: String },

    #[snafu(display("failed to copy {} to {}: {source}", from.display(), to.display()))]
    Copy {
        from: PathBuf,
        to: PathBuf,
        source: std::io::Error,
    },
}

pub type Result<T> = std::result::Result<T, Error>;

/// `value` as a TOML table. TOML has no null, so unset fields are dropped.
fn table(path: &Path, value: &impl Serialize) -> Result<toml::Table> {
    let mut value = serde_json::to_value(value).map_err(|e| Error::Serialize {
        path: path.to_path_buf(),
        message: e.to_string(),
    })?;
    strip_nulls(&mut value);
    toml::Table::try_from(value).map_err(|e| Error::Serialize {
        path: path.to_path_buf(),
        message: e.to_string(),
    })
}

fn strip_nulls(value: &mut Value) {
    match value {
        Value::Object(map) => {
            map.retain(|_, v| !v.is_null());
            map.values_mut().for_each(strip_nulls);
        }
        Value::Array(items) => items.iter_mut().for_each(strip_nulls),
        _ => {}
    }
}

fn write(path: &Path, body: impl AsRef<[u8]>) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).context(WriteSnafu { path: parent })?;
    }
    std::fs::write(path, body).context(WriteSnafu { path })
}

fn write_toml(path: &Path, table: &toml::Table) -> Result<()> {
    let body = toml::to_string_pretty(table).map_err(|e| Error::Serialize {
        path: path.to_path_buf(),
        message: e.to_string(),
    })?;
    write(path, body)
}

/// Copies `from` into `to`, recursively, except a top-level `Cargo.toml`. Symlinks are
/// recreated with the same target.
fn copy_item_dir(from: &Path, to: &Path, top: bool) -> Result<()> {
    if !from.is_dir() {
        return Ok(());
    }
    std::fs::create_dir_all(to).context(WriteSnafu { path: to })?;
    let entries = std::fs::read_dir(from).context(CopySnafu { from, to })?;
    for entry in entries {
        let entry = entry.context(CopySnafu { from, to })?;
        let (src, dst) = (entry.path(), to.join(entry.file_name()));
        let kind = entry.file_type().context(CopySnafu {
            from: &src,
            to: &dst,
        })?;
        if top && entry.file_name() == CARGO_TOML {
            continue;
        }
        if kind.is_dir() {
            copy_item_dir(&src, &dst, false)?;
        } else if kind.is_symlink() {
            // Kept as a link, so a relative target still resolves in the copied tree.
            let target = std::fs::read_link(&src).context(CopySnafu {
                from: &src,
                to: &dst,
            })?;
            std::os::unix::fs::symlink(&target, &dst).context(CopySnafu {
                from: &src,
                to: &dst,
            })?;
        } else if kind.is_file() {
            std::fs::copy(&src, &dst).context(CopySnafu {
                from: &src,
                to: &dst,
            })?;
        }
    }
    Ok(())
}

/// Writes `model` as a schema-version 3 project in `dir`.
pub fn write_v3(model: &ProjectModel, dir: &Path) -> Result<()> {
    let release = semver::Version::parse(&model.release_version).context(ReleaseVersionSnafu {
        version: &model.release_version,
    })?;
    let path = dir.join(TWOLITER_TOML);
    let mut twoliter = table(
        &path,
        &json!({
            "schema-version": 3,
            "release-version": release.to_string(),
            "project-vendor": model.project_vendor,
            "sdk": model.sdk,
            "vendor": model.vendors,
            "kit": model.external_kits,
            "lookaside": model.storage.lookaside,
            "storage": {
                "build-cache": model.storage.build_cache,
                "output-cache": model.storage.output_cache,
            },
        }),
    )?;
    if model.layout != Layout::default() {
        twoliter.insert(
            "layout".into(),
            toml::Value::Table(table(&path, &model.layout)?),
        );
    }
    write_toml(&path, &twoliter)?;

    if !model.overrides.is_empty() {
        let path = dir.join(OVERRIDE_FILE);
        write_toml(&path, &table(&path, &model.overrides)?)?;
    }

    if let Some(lock) = &model.lock {
        write_lock(dir, lock, &lock.digest)?;
    }

    for pkg in model.packages.values() {
        let item = dir.join(&pkg.dir);
        copy_item_dir(&model.path(&pkg.dir), &item, true)?;
        let dir_name = pkg
            .dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned());
        let path = item.join(PACKAGE_TOML);
        let body = json!({
            "name": (dir_name.as_deref() != Some(pkg.name.as_str())).then_some(&pkg.name),
            "rpm-name": (pkg.rpm_name != pkg.name).then_some(&pkg.rpm_name),
            "spec": (pkg.spec != Path::new(&format!("{}.spec", pkg.rpm_name)))
                .then_some(&pkg.spec),
            "depends": pkg.depends,
            "kits": pkg.kits,
            "source-groups": pkg.source_groups,
            "variant-sensitive": pkg.variant_sensitive,
            "package-features": pkg.package_features,
            "module-signing": pkg.module_signing,
            "releases-url": pkg.releases_url,
            "external-files": pkg.external_files,
        });
        let mut file = toml::Table::new();
        file.insert("package".into(), toml::Value::Table(table(&path, &body)?));
        write_toml(&path, &file)?;
    }

    for kit in model.kits.values() {
        let item = dir.join(&kit.dir);
        copy_item_dir(&model.path(&kit.dir), &item, true)?;
        let dir_name = kit
            .dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned());
        let path = item.join(KIT_TOML);
        let body = json!({
            "name": (dir_name.as_deref() != Some(kit.name.as_str())).then_some(&kit.name),
            "vendor": kit.vendor,
            "packages": kit.packages,
            "kits": kit.kits,
        });
        let mut file = toml::Table::new();
        file.insert("kit".into(), toml::Value::Table(table(&path, &body)?));
        write_toml(&path, &file)?;
    }

    for variant in model.variants.values() {
        let item = dir.join(&variant.dir);
        copy_item_dir(&model.path(&variant.dir), &item, true)?;
        let path = item.join(VARIANT_TOML);
        let mut body = table(&path, &variant.manifest)?;
        body.insert(
            "local-packages".into(),
            toml::Value::try_from(&variant.local_packages).map_err(|e| Error::Serialize {
                path: path.clone(),
                message: e.to_string(),
            })?,
        );
        body.insert(
            "kits".into(),
            toml::Value::try_from(&variant.kits).map_err(|e| Error::Serialize {
                path: path.clone(),
                message: e.to_string(),
            })?,
        );
        let mut file = toml::Table::new();
        file.insert("variant".into(), toml::Value::Table(body));
        write_toml(&path, &file)?;
    }

    let sources = model.path(&model.layout.sources);
    copy_item_dir(&sources, &dir.join(&model.layout.sources), false)?;

    // A legacy lock's digest is that of Twoliter.lock, but a v3 build checks edo.lock.json
    // against the requirements digest, so restamp the lock with the written project's.
    if let Some(lock) = &model.lock {
        write_lock(dir, lock, &requirements_digest(dir)?)?;
    }
    Ok(())
}

/// Writes `lock` to `dir/edo.lock.json` in edo's representation, stamped with `digest`.
pub(super) fn write_lock(dir: &Path, lock: &Lock, digest: &str) -> Result<()> {
    let path = dir.join(EDO_LOCK);
    let serialize = |message: String| Error::Serialize {
        path: path.clone(),
        message,
    };
    let mut edo_lock = edo::context::Lock::new(digest.to_string());
    for (addr, image) in &lock.images {
        let addr = Addr::parse(addr).map_err(|e| serialize(e.to_string()))?;
        let element = Element::builder()
            .addr(addr.clone())
            .kind(image.kind.clone())
            .config(BTreeMap::from([
                ("uri".to_string(), json!(image.uri)),
                ("ref".to_string(), json!(image.digest)),
            ]))
            .build();
        edo_lock.content_mut().insert(addr, element);
    }
    let body = serde_json::to_string_pretty(&edo_lock).map_err(|e| serialize(e.to_string()))?;
    write(&path, body)
}

/// The edo requirements digest of the schema-version 3 project in `dir`, as a build computes it.
pub(super) fn requirements_digest(dir: &Path) -> Result<String> {
    let digest_err = |message: String| Error::Digest {
        path: dir.to_path_buf(),
        message,
    };
    let project =
        crate::load::load(dir, &Default::default()).map_err(|e| digest_err(e.to_string()))?;
    let mut schema = crate::lower::to_edo(&project.model).map_err(|e| digest_err(e.to_string()))?;
    schema.merge(&project.overlay);
    schema.propagate();
    let mut edo_project = edo::context::Project::new(dir);
    edo_project.schema_mut().merge(&schema);
    edo_project
        .requirements_digest()
        .map_err(|e| digest_err(e.to_string()))
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn non_semver_release_versions_are_refused() {
        let (_dir, root) = crate::test_util::project_copy("local-kit");
        let mut model = crate::load::load(&root, &Default::default()).unwrap().model;
        model.release_version = "2024.1".into();
        let out = tempfile::tempdir().unwrap();
        let msg = write_v3(&model, out.path()).unwrap_err().to_string();
        assert!(msg.contains("not semver"), "{msg}");
    }

    #[test]
    fn item_files_replace_cargo_manifests() {
        let (_dir, root) = crate::test_util::project_copy("local-kit");
        let model = crate::load::load(&root, &Default::default()).unwrap().model;
        let out = tempfile::tempdir().unwrap();
        write_v3(&model, out.path()).unwrap();
        let pkg = out.path().join("packages/pkg-g");
        assert!(pkg.join(PACKAGE_TOML).is_file());
        assert!(pkg.join("pkg-g.spec").is_file());
        assert!(!pkg.join(CARGO_TOML).exists());
        assert!(out.path().join("kits/core-kit").join(KIT_TOML).is_file());
        assert!(out.path().join(OVERRIDE_FILE).is_file());
        assert!(out.path().join(EDO_LOCK).is_file());
    }

    #[test]
    fn symlinks_are_kept() {
        let (_dir, root) = crate::test_util::project_copy("local-kit");
        std::os::unix::fs::symlink("pkg-g.spec", root.join("packages/pkg-g/link.spec")).unwrap();
        let model = crate::load::load(&root, &Default::default()).unwrap().model;
        let out = tempfile::tempdir().unwrap();
        write_v3(&model, out.path()).unwrap();
        let link = out.path().join("packages/pkg-g/link.spec");
        assert_eq!(std::fs::read_link(&link).unwrap(), Path::new("pkg-g.spec"));
        assert!(link.is_file());
    }
}
