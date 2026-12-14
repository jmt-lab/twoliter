//! A read-only, synchronous view of `Twoliter.toml` and `Twoliter.override`, for tools that read
//! a project without resolving it (pint's legacy loader).

use crate::migrate::{self, parser::detect_schema_version};
use crate::{parse_overrides, TWOLITER_OVERRIDES};
use anyhow::{Context, Result};
use path_absolutize::Absolutize;
use semver::Version;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// `Twoliter.toml` (schema-version 1 or 2, migrated in memory) plus `Twoliter.override`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectView {
    /// The project directory.
    pub project_dir: PathBuf,
    /// The schema-version the file declares, before migration.
    pub schema_version: u32,
    pub release_version: String,
    pub project_vendor: String,
    pub sdk: Option<ImageView>,
    /// Registries by vendor name.
    pub vendors: BTreeMap<String, String>,
    pub kits: Vec<ImageView>,
    /// `Twoliter.override`: by vendor name, then by image name.
    pub overrides: BTreeMap<String, BTreeMap<String, OverrideView>>,
}

/// An SDK or kit dependency in `Twoliter.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageView {
    pub name: String,
    pub vendor: String,
    pub version: Version,
}

/// One `[<vendor>.<image>]` entry of `Twoliter.override`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct OverrideView {
    /// The repository name to use instead of the image name.
    pub name: Option<String>,
    /// The registry to use instead of the vendor's.
    pub registry: Option<String>,
}

impl ProjectView {
    /// Reads the `Twoliter.toml` at `path` and the `Twoliter.override` next to it, with the same
    /// parsing, migration, and checks as [`crate::Project::load`].
    pub fn read(path: impl AsRef<Path>) -> Result<Self> {
        let path = path
            .as_ref()
            .absolutize()
            .with_context(|| format!("Unable to canonicalize '{}'", path.as_ref().display()))?
            .to_path_buf();
        let data = std::fs::read_to_string(&path)
            .with_context(|| format!("Unable to read project file '{}'", path.display()))?;
        let schema_version =
            detect_schema_version(&data).context("Failed to detect schema version")?;
        let project =
            migrate::migrate_project_content(&data).context("Failed to migrate project content")?;
        let project_dir = path
            .parent()
            .with_context(|| {
                format!(
                    "Unable to find the parent directory of '{}'",
                    path.display()
                )
            })?
            .to_path_buf();

        project.check_vendor_availability()?;
        let release_toml = project_dir.join("Release.toml");
        if release_toml.is_file() {
            let content = std::fs::read_to_string(&release_toml).with_context(|| {
                format!(
                    "Error while checking Release.toml file at '{}'",
                    release_toml.display()
                )
            })?;
            project.check_release_toml_content(&content)?;
        }
        let overrides_path = project_dir.join(TWOLITER_OVERRIDES);
        let overrides = if overrides_path.exists() {
            let content = std::fs::read_to_string(&overrides_path)
                .context("failed to read overrides file")?;
            parse_overrides(&content)?
        } else {
            BTreeMap::new()
        };

        let image = |image: &crate::Image| ImageView {
            name: image.name.to_string(),
            vendor: image.vendor.to_string(),
            version: image.version.clone(),
        };
        Ok(Self {
            project_dir,
            schema_version,
            release_version: project.release_version.clone(),
            project_vendor: project.project_vendor.clone(),
            sdk: project.sdk.as_ref().map(image),
            vendors: project
                .vendor
                .iter()
                .flatten()
                .map(|(name, vendor)| (name.to_string(), vendor.registry.clone()))
                .collect(),
            kits: project.kit.iter().flatten().map(image).collect(),
            overrides: overrides
                .into_iter()
                .map(|(vendor, images)| {
                    let images = images
                        .into_iter()
                        .map(|(image, o)| {
                            let view = OverrideView {
                                name: o.name,
                                registry: o.registry,
                            };
                            (image, view)
                        })
                        .collect();
                    (vendor, images)
                })
                .collect(),
        })
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use crate::test_data::projects_dir;

    #[test]
    fn reads_v1_with_overrides() {
        let view = ProjectView::read(projects_dir().join("local-kit/Twoliter.toml")).unwrap();
        assert_eq!(view.schema_version, 1);
        assert_eq!(view.release_version, "1.0.0");
        // v1 has no project-vendor; migration supplies the default.
        assert_eq!(view.project_vendor, "Bottlerocket");
        assert_eq!(
            view.sdk,
            Some(ImageView {
                name: "bottlerocket-sdk".into(),
                vendor: "bottlerocket".into(),
                version: Version::new(0, 66, 0),
            })
        );
        assert_eq!(
            view.vendors["bottlerocket"],
            "this-definitely-wont-resolve/bottlerocket"
        );
        assert_eq!(
            view.overrides["bottlerocket"]["bottlerocket-sdk"],
            OverrideView {
                name: None,
                registry: Some("public.ecr.aws/bottlerocket".into()),
            }
        );
    }

    #[test]
    fn reads_kits_without_sdk() {
        let view = ProjectView::read(projects_dir().join("external-kit/Twoliter.toml")).unwrap();
        assert_eq!(view.sdk, None);
        assert_eq!(view.kits.len(), 1);
        assert_eq!(view.kits[0].name, "core-kit");
        assert_eq!(view.kits[0].vendor, "custom-vendor");
        assert!(view.overrides.is_empty());
    }

    #[test]
    fn rejects_undeclared_vendor() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Twoliter.toml");
        std::fs::write(
            &path,
            "schema-version = 2\nrelease-version = \"1.0.0\"\nproject-vendor = \"v\"\n\
             [sdk]\nname = \"sdk\"\nversion = \"1.0.0\"\nvendor = \"missing\"\n",
        )
        .unwrap();
        let err = format!("{:#}", ProjectView::read(&path).unwrap_err());
        assert!(err.contains("vendor that is not specified"), "{err}");
    }
}
